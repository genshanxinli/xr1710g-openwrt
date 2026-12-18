//! `/dev/airoha-npu-ctl` ioctl contract frozen across Neon 2/3/4/5/6.

use core::mem::{offset_of, size_of};

use crate::crc32::crc32_update;

/// ioctl type magic (`'N'`).
pub const NPU_CTL_MAGIC: u32 = b'N' as u32;

/// Unified frame header magic: `"XRNP"` (`0x5852_4E50`).
pub const CTL_HDR_MAGIC: u32 = 0x5852_4E50;

/// Active ABI v1 protocol version.
pub const CTL_ABI_VERSION_V1: u16 = 1;

/// ABI v2 protocol version (backward compatible: v1 requests remain valid).
///
/// v2 opens exactly one additional MIB register (`MIB30` `NPU_MIB_V2_EXT`
/// negotiation) and the 1 MiB `DP_ArenaV2` controlled write window.
pub const CTL_ABI_VERSION_V2: u16 = 2;

/// Highest ABI version implemented by this specification crate.
pub const CTL_ABI_VERSION_MAX: u16 = CTL_ABI_VERSION_V2;

/// Whether `version` is an ABI version known to this specification crate.
pub const fn is_supported_abi_version(version: u16) -> bool {
    version == CTL_ABI_VERSION_V1 || version == CTL_ABI_VERSION_V2
}

/// Maximum ioctl payload size for restricted mailbox commands.
pub const CTL_MBOX_MAX_PAYLOAD: usize = 256;

/// Maximum DRAM read/write chunk per ioctl transaction.
pub const CTL_DRAM_MAX_CHUNK: usize = 4096;

/// ioctl command numbers for `/dev/airoha-npu-ctl`.
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CtlCmd {
    GetMib = 0x01,
    SetMib = 0x02,
    SendMsg = 0x03,
    DramRead = 0x04,
    DramWrite = 0x05,
    GetInfo = 0x06,
}

impl CtlCmd {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0x01 => Some(Self::GetMib),
            0x02 => Some(Self::SetMib),
            0x03 => Some(Self::SendMsg),
            0x04 => Some(Self::DramRead),
            0x05 => Some(Self::DramWrite),
            0x06 => Some(Self::GetInfo),
            _ => None,
        }
    }
}

/// Read-only DRAM windows exposed via `DRAM_READ`.
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RoWindow {
    TlmRing = 0,
    Tr471 = 1,
    SharedState = 2,
    NdbgRo = 3,
}

impl RoWindow {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::TlmRing),
            1 => Some(Self::Tr471),
            2 => Some(Self::SharedState),
            3 => Some(Self::NdbgRo),
            _ => None,
        }
    }

    /// Physical base address and byte length of each RO window (AN7581).
    pub const fn bounds(self) -> (u32, u32) {
        match self {
            Self::TlmRing => (0x841A_0000, 0x4000),
            Self::Tr471 => (0x841A_4000, 0x1000),
            Self::SharedState => (0x841A_5000, 0x7A00),
            Self::NdbgRo => (0x3E90_6800, 0x1000),
        }
    }

    /// Validate `(offset, len)` strictly within the window bounds.
    pub const fn check_range(self, offset: u32, len: u32) -> bool {
        let (_, size) = self.bounds();
        match offset.checked_add(len) {
            Some(end) => len > 0 && end <= size,
            None => false,
        }
    }
}

/// Controlled write DRAM windows exposed via `DRAM_WRITE`.
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WrWindow {
    FastTableCmd = 0,
    AotSlot = 1,
    DpArenaV2 = 2,
}

impl WrWindow {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::FastTableCmd),
            1 => Some(Self::AotSlot),
            2 => Some(Self::DpArenaV2),
            _ => None,
        }
    }

    /// Physical base address, byte length, and required offset alignment.
    pub const fn bounds(self) -> (u32, u32, u32) {
        match self {
            // FastTable 64 B command slots in dedicated DRAM region (strictly above firmware/stacks)
            Self::FastTableCmd => (0x8414_0000, 0x40000, 64),
            // 4 x 32 KiB AOT operator slots: 0x84180000..0x841A0000
            Self::AotSlot => (0x8418_0000, 0x20000, 64),
            // ABI v2 DP_Arena: 0x84040000..0x84140000 (1 MiB, rejected under v1)
            Self::DpArenaV2 => (0x8404_0000, 0x100000, 64),
        }
    }

    /// Validate `(offset, len)` under the active ABI version.
    pub const fn check_range(self, offset: u32, len: u32, abi_v2_enabled: bool) -> bool {
        if matches!(self, Self::DpArenaV2) && !abi_v2_enabled {
            return false;
        }
        let (_, size, align) = self.bounds();
        if (offset & (align - 1)) != 0 || len == 0 {
            return false;
        }
        match offset.checked_add(len) {
            Some(end) => end <= size,
            None => false,
        }
    }
}

/// Unified 20-byte `#[repr(C)]` ioctl frame header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CtlHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub generation: u32,
    pub payload_len: u32,
    pub crc32: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CtlError {
    BadMagic,
    UnsupportedVersion,
    PayloadTooLarge,
    PayloadLenMismatch,
    BadCrc32,
    InvalidCmd,
    InvalidWindow,
    OutOfBounds,
    Unaligned,
    AbiV2Required,
}

impl CtlHeader {
    /// Encode the first 16 bytes of the header (magic..payload_len) in little-endian.
    pub const fn header_prefix_le(&self) -> [u8; 16] {
        let m = self.magic.to_le_bytes();
        let v = self.version.to_le_bytes();
        let f = self.flags.to_le_bytes();
        let g = self.generation.to_le_bytes();
        let l = self.payload_len.to_le_bytes();
        [
            m[0], m[1], m[2], m[3], v[0], v[1], f[0], f[1], g[0], g[1], g[2], g[3], l[0], l[1],
            l[2], l[3],
        ]
    }

    /// Compute IEEE CRC32 over the 16-byte header prefix followed by `payload`
    /// (aligned with K2 kernel and U1 user-space framing).
    pub const fn compute_crc(&self, payload: &[u8]) -> u32 {
        let prefix = self.header_prefix_le();
        let crc = crc32_update(0, &prefix);
        crc32_update(crc, payload)
    }

    /// Construct a valid header with computed CRC32 over 16-byte header + `payload`.
    /// Defaults to ABI v1 so existing v1 clients keep their frozen wire image.
    pub const fn new(flags: u16, generation: u32, payload: &[u8]) -> Self {
        Self::new_versioned(CTL_ABI_VERSION_V1, flags, generation, payload)
    }

    /// Construct a valid header carrying an explicit ABI version.
    /// The version field is part of the CRC32 prefix, so it is fixed here.
    pub const fn new_versioned(
        version: u16,
        flags: u16,
        generation: u32,
        payload: &[u8],
    ) -> Self {
        let mut hdr = Self {
            magic: CTL_HDR_MAGIC,
            version,
            flags,
            generation,
            payload_len: payload.len() as u32,
            crc32: 0,
        };
        hdr.crc32 = hdr.compute_crc(payload);
        hdr
    }

    /// Verify magic, payload length, and CRC32 over 16-byte header + `payload`
    /// for ABI v1 (frozen default; v2 requires `validate_abi`).
    pub const fn validate(&self, payload: &[u8], max_payload: usize) -> Result<(), CtlError> {
        self.validate_abi(payload, max_payload, CTL_ABI_VERSION_V1)
    }

    /// Verify magic, ABI version, payload length, and CRC32 over 16-byte
    /// header + `payload` for the negotiated `abi_version` (1 or 2).
    pub const fn validate_abi(
        &self,
        payload: &[u8],
        max_payload: usize,
        abi_version: u16,
    ) -> Result<(), CtlError> {
        if self.magic != CTL_HDR_MAGIC {
            return Err(CtlError::BadMagic);
        }
        if !is_supported_abi_version(abi_version) || self.version != abi_version {
            return Err(CtlError::UnsupportedVersion);
        }
        if (self.payload_len as usize) > max_payload {
            return Err(CtlError::PayloadTooLarge);
        }
        if (self.payload_len as usize) != payload.len() {
            return Err(CtlError::PayloadLenMismatch);
        }
        if self.crc32 != self.compute_crc(payload) {
            return Err(CtlError::BadCrc32);
        }
        Ok(())
    }
}

/// Request/response payload for `GET_MIB` / `SET_MIB`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CtlMibReq {
    pub hdr: CtlHeader,
    pub mib_idx: u32,
    pub value: u32,
}

/// Request/response payload for `SEND_MSG`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CtlSendMsgReq {
    pub hdr: CtlHeader,
    pub func_id: u32,
    pub req_len: u32,
    pub rsp_len: u32,
    pub data: [u8; CTL_MBOX_MAX_PAYLOAD],
}

/// Request descriptor for `DRAM_READ` / `DRAM_WRITE`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CtlDramReq {
    pub hdr: CtlHeader,
    pub window: u32,
    pub offset: u32,
    pub len: u32,
    pub reserved: u32,
}

/// Response payload for `GET_INFO`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CtlInfoRsp {
    pub hdr: CtlHeader,
    pub abi_version: u32,
    pub capabilities: u32,
    pub mib_read_mask: u32,
    pub mib_write_mask: u32,
}

const _: () = {
    assert!(size_of::<CtlHeader>() == 20);
    assert!(offset_of!(CtlHeader, magic) == 0);
    assert!(offset_of!(CtlHeader, version) == 4);
    assert!(offset_of!(CtlHeader, flags) == 6);
    assert!(offset_of!(CtlHeader, generation) == 8);
    assert!(offset_of!(CtlHeader, payload_len) == 12);
    assert!(offset_of!(CtlHeader, crc32) == 16);
    assert!(size_of::<CtlMibReq>() == 28);
    assert!(size_of::<CtlDramReq>() == 36);
    assert!(size_of::<CtlInfoRsp>() == 36);
    assert!(size_of::<CtlSendMsgReq>() == 288);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctl_header_roundtrip_and_corruption() {
        let payload = [0x11u8, 0x22, 0x33, 0x44];
        let hdr = CtlHeader::new(0, 7, &payload);
        // Independent Python zlib.crc32(hdr_16b_le + payload) golden vector.
        assert_eq!(hdr.crc32, 0x366F_AAC5);
        assert_eq!(hdr.validate(&payload, 64), Ok(()));

        // Tampering with header fields (flags / generation) must fail CRC32.
        let mut bad_gen = hdr;
        bad_gen.generation ^= 1;
        assert_eq!(bad_gen.validate(&payload, 64), Err(CtlError::BadCrc32));

        let mut bad_crc = hdr;
        bad_crc.crc32 ^= 1;
        assert_eq!(bad_crc.validate(&payload, 64), Err(CtlError::BadCrc32));

        let mut bad_magic = hdr;
        bad_magic.magic = 0xDEAD_BEEF;
        assert_eq!(bad_magic.validate(&payload, 64), Err(CtlError::BadMagic));

        // ABI v2 framing is validated only when the caller passes the
        // negotiated version; the frozen v1 `validate` rejects it.
        let v2 = CtlHeader::new_versioned(CTL_ABI_VERSION_V2, 0, 7, &payload);
        assert_eq!(v2.version, 2);
        assert_eq!(
            v2.validate(&payload, 64),
            Err(CtlError::UnsupportedVersion)
        );
        assert_eq!(v2.validate_abi(&payload, 64, CTL_ABI_VERSION_V2), Ok(()));
        assert_eq!(
            v2.validate_abi(&payload, 64, CTL_ABI_VERSION_V1),
            Err(CtlError::UnsupportedVersion)
        );
        assert_ne!(v2.crc32, hdr.crc32);
        // Editing a supported version without recomputing CRC must fail CRC32.
        let mut tampered = v2;
        tampered.version = CTL_ABI_VERSION_V1;
        assert_eq!(
            tampered.validate_abi(&payload, 64, CTL_ABI_VERSION_V1),
            Err(CtlError::BadCrc32)
        );

        let mut bad_ver = hdr;
        bad_ver.version = 3;
        assert_eq!(
            bad_ver.validate(&payload, 64),
            Err(CtlError::UnsupportedVersion)
        );
    }

    #[test]
    fn window_bounds_and_v2_gating() {
        assert!(RoWindow::TlmRing.check_range(0, 0x4000));
        assert!(!RoWindow::TlmRing.check_range(0x3F00, 0x200));
        assert!(WrWindow::FastTableCmd.check_range(0, 64, false));
        assert!(!WrWindow::FastTableCmd.check_range(4, 64, false));
        assert!(!WrWindow::DpArenaV2.check_range(0, 64, false));
        assert!(WrWindow::DpArenaV2.check_range(0, 64, true));
    }
}
