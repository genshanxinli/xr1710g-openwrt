//! Cross-Agent Frozen ABI Contract aligned with N0 single-source `npu-abi-spec`
//! (`ctl.rs` & `mib.rs`) and Blueprint §2.2/§2.3.

use core::mem::size_of;

pub const NPU_CTL_DEVICE: &str = "/dev/airoha-npu-ctl";
pub const NPU_EVT_MCAST_GROUP: &str = "airoha-npu-evt";

pub const NPU_CTL_MAGIC: u32 = b'N' as u32;
pub const CTL_HEADER_MAGIC: u32 = 0x5852_4E50; // "XRNP"
/// Frozen ABI v1 wire version (default for `CtlHeader::new`).
pub const CTL_ABI_VERSION_V1: u16 = 1;
/// ABI v2 wire version: adds MIB30 negotiation and DP_Arena writes.
pub const CTL_ABI_VERSION_V2: u16 = 2;
/// Highest ABI version supported by xr-box (printed by `--version`).
pub const CTL_ABI_VERSION: u16 = CTL_ABI_VERSION_V2;

/// Clamp a kernel-reported ABI version to the range xr-box can speak.
pub fn clamp_abi_version(version: u32) -> u16 {
    if version >= CTL_ABI_VERSION_V2 as u32 {
        CTL_ABI_VERSION_V2
    } else {
        CTL_ABI_VERSION_V1
    }
}

pub const IOCTL_NR_GET_MIB: u8 = 0x01;
pub const IOCTL_NR_SET_MIB: u8 = 0x02;
pub const IOCTL_NR_SEND_MSG: u8 = 0x03;
pub const IOCTL_NR_DRAM_READ: u8 = 0x04;
pub const IOCTL_NR_DRAM_WRITE: u8 = 0x05;
pub const IOCTL_NR_GET_INFO: u8 = 0x06;

pub const MAX_MBOX_PAYLOAD: usize = 256;
pub const MAX_DRAM_XFER: usize = 4096;

/// Linux `_IOWR(type, nr, size)` encoding (asm-generic/ioctl.h for ARM64/x86_64).
pub const fn iowr(ty: u32, nr: u8, size: usize) -> usize {
    let dir: usize = 3; // _IOC_READ | _IOC_WRITE
    (dir << 30) | ((size & 0x3FFF) << 16) | (((ty as usize) & 0xFF) << 8) | (nr as usize)
}

/// Unified 20-byte `#[repr(C)]` ioctl frame header (N0 `npu-abi-spec/src/ctl.rs`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtlHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub generation: u32,
    pub payload_len: u32,
    pub crc32: u32,
}

impl CtlHeader {
    pub const SIZE: usize = 20;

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
    /// (converged with N0 `npu-abi-spec` and K2 `airoha-npu-ctl-rust`).
    pub fn compute_crc(&self, payload: &[u8]) -> u32 {
        let prefix = self.header_prefix_le();
        let crc = crc32_update(0, &prefix);
        crc32_update(crc, payload)
    }

    /// Construct a valid header with computed CRC32 over 16-byte header + `payload`.
    /// Defaults to ABI v1 so frozen v1 clients keep their wire image.
    pub fn new(flags: u16, generation: u32, payload: &[u8]) -> Self {
        Self::new_versioned(CTL_ABI_VERSION_V1, flags, generation, payload)
    }

    /// Construct a valid header carrying an explicit ABI version (the version
    /// field is covered by CRC32, so it must be fixed before computing it).
    pub fn new_versioned(
        version: u16,
        flags: u16,
        generation: u32,
        payload: &[u8],
    ) -> Self {
        let mut hdr = Self {
            magic: CTL_HEADER_MAGIC,
            version,
            flags,
            generation,
            payload_len: payload.len() as u32,
            crc32: 0,
        };
        hdr.crc32 = hdr.compute_crc(payload);
        hdr
    }

    pub fn to_le_bytes(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..6].copy_from_slice(&self.version.to_le_bytes());
        out[6..8].copy_from_slice(&self.flags.to_le_bytes());
        out[8..12].copy_from_slice(&self.generation.to_le_bytes());
        out[12..16].copy_from_slice(&self.payload_len.to_le_bytes());
        out[16..20].copy_from_slice(&self.crc32.to_le_bytes());
        out
    }

    pub fn from_le_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < Self::SIZE {
            return Err(format!("short CtlHeader: {} < {}", b.len(), Self::SIZE));
        }
        Ok(Self {
            magic: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            version: u16::from_le_bytes([b[4], b[5]]),
            flags: u16::from_le_bytes([b[6], b[7]]),
            generation: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
            payload_len: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
            crc32: u32::from_le_bytes([b[16], b[17], b[18], b[19]]),
        })
    }

    pub fn validate(&self, payload: &[u8]) -> Result<(), String> {
        if self.magic != CTL_HEADER_MAGIC {
            return Err(format!("bad magic 0x{:08x}", self.magic));
        }
        if self.version != CTL_ABI_VERSION_V1 && self.version != CTL_ABI_VERSION_V2 {
            return Err(format!("unsupported version {}", self.version));
        }
        if self.payload_len as usize != payload.len() {
            return Err(format!(
                "payload_len mismatch: header={} actual={}",
                self.payload_len,
                payload.len()
            ));
        }
        let expected = self.compute_crc(payload);
        if self.crc32 != expected {
            return Err(format!(
                "crc32 mismatch: header=0x{:08x} computed=0x{:08x}",
                self.crc32, expected
            ));
        }
        Ok(())
    }
}

/// Fixed 28-byte `#[repr(C)]` request/response for `GET_MIB` / `SET_MIB` (N0 `CtlMibReq`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtlMibReq {
    pub hdr: CtlHeader,
    pub mib_idx: u32,
    pub value: u32,
}

/// Fixed 288-byte `#[repr(C)]` request/response for `SEND_MSG` (N0 `CtlSendMsgReq`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtlSendMsgReq {
    pub hdr: CtlHeader,
    pub func_id: u32,
    pub req_len: u32,
    pub rsp_len: u32,
    pub data: [u8; MAX_MBOX_PAYLOAD],
}

/// Fixed 36-byte `#[repr(C)]` descriptor for `DRAM_READ` / `DRAM_WRITE` (N0 `CtlDramReq`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtlDramReq {
    pub hdr: CtlHeader,
    pub window: u32,
    pub offset: u32,
    pub len: u32,
    pub reserved: u32,
}

/// Fixed 36-byte `#[repr(C)]` response for `GET_INFO` (N0 `CtlInfoRsp`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CtlInfoRsp {
    pub hdr: CtlHeader,
    pub abi_version: u32,
    pub capabilities: u32,
    pub mib_read_mask: u32,
    pub mib_write_mask: u32,
}

/// Compile-time fixed ioctl command numbers (matching N0 `npu-abi-spec` struct sizes).
pub const IOCTL_GET_MIB: usize = iowr(NPU_CTL_MAGIC, IOCTL_NR_GET_MIB, size_of::<CtlMibReq>());
pub const IOCTL_SET_MIB: usize = iowr(NPU_CTL_MAGIC, IOCTL_NR_SET_MIB, size_of::<CtlMibReq>());
pub const IOCTL_SEND_MSG: usize = iowr(NPU_CTL_MAGIC, IOCTL_NR_SEND_MSG, size_of::<CtlSendMsgReq>());
pub const IOCTL_DRAM_READ: usize = iowr(NPU_CTL_MAGIC, IOCTL_NR_DRAM_READ, size_of::<CtlDramReq>());
pub const IOCTL_DRAM_WRITE: usize = iowr(NPU_CTL_MAGIC, IOCTL_NR_DRAM_WRITE, size_of::<CtlDramReq>());
pub const IOCTL_GET_INFO: usize = iowr(NPU_CTL_MAGIC, IOCTL_NR_GET_INFO, size_of::<CtlInfoRsp>());

const _: () = {
    assert!(size_of::<CtlHeader>() == 20);
    assert!(size_of::<CtlMibReq>() == 28);
    assert!(size_of::<CtlDramReq>() == 36);
    assert!(size_of::<CtlInfoRsp>() == 36);
    assert!(size_of::<CtlSendMsgReq>() == 288);
};

/// IEEE 802.3 / zlib CRC32 (reflected polynomial 0xEDB88320).
pub fn crc32_update(seed: u32, data: &[u8]) -> u32 {
    let mut crc = !seed;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[allow(dead_code)]
pub fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

/// MIB access policy aligned with N0 `npu-abi-spec/src/mib.rs`.
pub const MIB_RO_WHITELIST: &[u32] = &[13, 15, 16, 17, 20, 24, 25, 26, 27, 28, 29];
pub const MIB_WR_WHITELIST: &[u32] = &[13, 15, 18, 19, 22];
/// ABI v2 adds exactly MIB30 (`NPU_MIB_V2_EXT` negotiation).
pub const MIB_RO_WHITELIST_V2: &[u32] = &[13, 15, 16, 17, 20, 24, 25, 26, 27, 28, 29, 30];
pub const MIB_WR_WHITELIST_V2: &[u32] = &[13, 15, 18, 19, 22, 30];
#[allow(dead_code)]
pub const MIB_HARD_DENIED: &[u32] = &[0, 8, 9, 10, 11, 12, 14, 21, 23];

pub const MIB_READ_MASK: u32 = (1 << 13)
    | (1 << 15)
    | (1 << 16)
    | (1 << 17)
    | (1 << 20)
    | (1 << 24)
    | (1 << 25)
    | (1 << 26)
    | (1 << 27)
    | (1 << 28)
    | (1 << 29);
pub const MIB_WRITE_MASK: u32 = (1 << 13) | (1 << 15) | (1 << 18) | (1 << 19) | (1 << 22);
pub const MIB30_IDX: u32 = 30;
pub const MIB30_MASK: u32 = 1 << MIB30_IDX;
#[allow(dead_code)]
pub const MIB_READ_MASK_V2: u32 = MIB_READ_MASK | MIB30_MASK;
#[allow(dead_code)]
pub const MIB_WRITE_MASK_V2: u32 = MIB_WRITE_MASK | MIB30_MASK;

/// `MIB30` value layout: `[31:16]` magic `0x5632` ("V2"), `[15:0]` valid flags.
pub const MIB30_V2_MAGIC: u32 = 0x5632;
pub const MIB30_MAGIC_SHIFT: u32 = 16;
pub const MIB30_MAGIC_MASK: u32 = 0xFFFF_0000;
#[allow(dead_code)]
pub const MIB30_FLAG_DP_ARENA_EN: u32 = 1 << 0;
#[allow(dead_code)]
pub const MIB30_FLAG_Q8_COALESCE_EN: u32 = 1 << 1;
#[allow(dead_code)]
pub const MIB30_FLAG_WIFI_RX_PPE_BYPASS: u32 = 1 << 2;
#[allow(dead_code)]
pub const MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK: u32 = 1 << 3;
pub const MIB30_VALID_FLAGS_MASK: u32 = 0x0000_000F;

/// Validate a `MIB30` write value (`0` revokes ABI v2 and is allowed).
pub fn validate_mib30_value(val: u32) -> Result<(), String> {
    if val == 0 {
        return Ok(());
    }
    if (val & MIB30_MAGIC_MASK) != (MIB30_V2_MAGIC << MIB30_MAGIC_SHIFT) {
        return Err(format!(
            "MIB30 write requires 0x5632xxxx magic, got 0x{val:08x}"
        ));
    }
    let reserved = (val & 0x0000_FFFF) & !MIB30_VALID_FLAGS_MASK;
    if reserved != 0 {
        return Err(format!(
            "MIB30 write has reserved flag bits: 0x{reserved:08x}"
        ));
    }
    Ok(())
}

/// `MIB13` (NPU_MIB_AQM) bit layout matching N0 `npu-abi-spec/src/mib.rs`:
///   [31:24] magic = 0xA5
///   [23:16] epoch = u8
///   [15:6]  reserved (MUST be 0)
///   [5:0]   valid flags (EN, BRIDGE_L4S, STA_DROP, STA_ECN, CLASSIC_ECN, DEBUG)
pub const MIB13_MAGIC_MASK: u32 = 0xFF00_0000;
pub const MIB13_MAGIC_VAL: u32 = 0xA500_0000;
pub const AQM_MIB_EPOCH_SHIFT: u32 = 16;
pub const AQM_MIB_EPOCH_MASK: u32 = 0x00FF_0000;
pub const AQM_MIB_RESERVED_MASK: u32 = 0x0000_FFC0;
pub const AQM_MIB_FLAG_EN: u32 = 1 << 0;
pub const AQM_MIB_FLAG_BRIDGE_L4S: u32 = 1 << 1;
pub const AQM_MIB_FLAG_STA_DROP: u32 = 1 << 2;
pub const AQM_MIB_FLAG_STA_ECN: u32 = 1 << 3;
pub const AQM_MIB_FLAG_CLASSIC_ECN: u32 = 1 << 4;
pub const AQM_MIB_FLAG_DEBUG: u32 = 1 << 5;
pub const AQM_MIB_VALID_FLAGS_MASK: u32 = 0x0000_003F;

pub const fn encode_mib13(epoch: u8, flags: u8) -> Result<u32, &'static str> {
    let f = flags as u32;
    if (f & !AQM_MIB_VALID_FLAGS_MASK) != 0 {
        return Err("MIB13 flags contain reserved bits [7:6]");
    }
    Ok(MIB13_MAGIC_VAL | ((epoch as u32) << AQM_MIB_EPOCH_SHIFT) | f)
}

pub const fn decode_mib13_epoch(val: u32) -> u8 {
    ((val & AQM_MIB_EPOCH_MASK) >> AQM_MIB_EPOCH_SHIFT) as u8
}

#[allow(dead_code)]
pub fn check_mib_read(idx: u32) -> Result<(), String> {
    check_mib_read_abi(idx, CTL_ABI_VERSION_V1)
}

#[allow(dead_code)]
pub fn check_mib_write(idx: u32, val: u32) -> Result<(), String> {
    check_mib_write_abi(idx, val, CTL_ABI_VERSION_V1)
}

/// Read check for the negotiated ABI version (`MIB30` only under v2).
pub fn check_mib_read_abi(idx: u32, abi_version: u16) -> Result<(), String> {
    let v2 = abi_version >= CTL_ABI_VERSION_V2;
    let list = if v2 { MIB_RO_WHITELIST_V2 } else { MIB_RO_WHITELIST };
    if list.contains(&idx) {
        Ok(())
    } else {
        Err(format!(
            "MIB{idx} read denied by ABI v{} whitelist",
            if v2 { 2 } else { 1 }
        ))
    }
}

/// Write check for the negotiated ABI version (`MIB30` only under v2).
pub fn check_mib_write_abi(idx: u32, val: u32, abi_version: u16) -> Result<(), String> {
    let v2 = abi_version >= CTL_ABI_VERSION_V2;
    let list = if v2 { MIB_WR_WHITELIST_V2 } else { MIB_WR_WHITELIST };
    if !list.contains(&idx) {
        return Err(format!(
            "MIB{idx} write denied by ABI v{} whitelist",
            if v2 { 2 } else { 1 }
        ));
    }
    if idx == 13 {
        if (val & MIB13_MAGIC_MASK) != MIB13_MAGIC_VAL {
            return Err(format!(
                "MIB13 write requires 0xA5xxxxxx magic, got 0x{val:08x}"
            ));
        }
        let reserved = val & AQM_MIB_RESERVED_MASK;
        if reserved != 0 {
            return Err(format!(
                "MIB13 write has non-zero reserved bits [15:6]: 0x{reserved:08x}"
            ));
        }
    }
    if idx == MIB30_IDX {
        return validate_mib30_value(val);
    }
    Ok(())
}

/// Read-only DRAM windows (N0 `npu-abi-spec/src/ctl.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum RoDramWindow {
    TlmRing = 0,     // 0x841A0000..0x841A4000 (16 KiB)
    Tr471Page = 1,   // 0x841A4000..0x841A5000 (4 KiB)
    SharedState = 2, // 0x841A5000..0x841ACA00 (30.5 KiB)
    NdbgRo = 3,      // 0x3E906800..0x3E907800 (4 KiB)
}

impl RoDramWindow {
    pub fn size_bytes(self) -> u32 {
        match self {
            Self::TlmRing => 0x4000,
            Self::Tr471Page => 0x1000,
            Self::SharedState => 0x7A00,
            Self::NdbgRo => 0x1000,
        }
    }

    pub fn validate_range(self, offset: u32, len: usize) -> Result<(), String> {
        if len == 0 || len > MAX_DRAM_XFER {
            return Err(format!("invalid DRAM read len {len}"));
        }
        let end = offset
            .checked_add(len as u32)
            .ok_or_else(|| "DRAM read offset overflow".to_string())?;
        if end > self.size_bytes() {
            return Err(format!(
                "DRAM RO window {:?} out of bounds: {offset}+{len} > {}",
                self,
                self.size_bytes()
            ));
        }
        Ok(())
    }
}

/// Controlled-write DRAM windows (N0 `npu-abi-spec/src/ctl.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
#[allow(dead_code)]
pub enum WrDramWindow {
    FastTableCmdSlot = 0, // 0x84140000..0x84180000 (256 KiB, 64 B aligned)
    AotSlot = 1,          // 0x84180000..0x841A0000 (4 x 32 KiB = 128 KiB)
    DpArena = 2,          // 0x84040000..0x84140000 (1 MiB, ABI v2 only)
}

impl WrDramWindow {
    pub fn size_bytes(self) -> u32 {
        match self {
            Self::FastTableCmdSlot => 0x4_0000,
            Self::AotSlot => 0x2_0000,
            Self::DpArena => 0x10_0000,
        }
    }

    pub fn validate_write(self, offset: u32, len: usize, abi_v2: bool) -> Result<(), String> {
        if matches!(self, Self::DpArena) && !abi_v2 {
            return Err("DP_Arena write requires ABI v2 negotiation".to_string());
        }
        if len == 0 || len > MAX_DRAM_XFER {
            return Err(format!("invalid DRAM write len {len}"));
        }
        if (offset % 64) != 0 || (len % 64) != 0 {
            return Err(format!(
                "{:?} offset 0x{offset:x} and len {len} must be 64-byte aligned",
                self
            ));
        }
        let end = offset
            .checked_add(len as u32)
            .ok_or_else(|| "DRAM write offset overflow".to_string())?;
        if end > self.size_bytes() {
            return Err(format!(
                "DRAM WR window {:?} out of bounds: {offset}+{len} > {}",
                self,
                self.size_bytes()
            ));
        }
        Ok(())
    }
}

/// Structured info returned by `GET_INFO`, matching N0 `CtlInfoRsp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpuInfo {
    pub abi_version: u32,
    pub capabilities: u32,
    pub mib_read_mask: u32,
    pub mib_write_mask: u32,
    pub generation: u32,
    pub healthy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpuEvent {
    pub seq: u32,
    pub kind: String,
    pub mib13: u32,
    pub mib15: u32,
    pub detail: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctl_header_roundtrip_and_n0_payload_crc() {
        let payload = [0x11u8, 0x22, 0x33, 0x44];
        let hdr = CtlHeader::new(0x0000, 7, &payload);
        assert_eq!(std::mem::size_of::<CtlHeader>(), 20);
        // Converged golden vector matching N0 `npu-abi-spec` & K2 `airoha-npu-ctl-rust`.
        assert_eq!(hdr.crc32, 0x366F_AAC5);
        let raw = hdr.to_le_bytes();
        let dec = CtlHeader::from_le_bytes(&raw).unwrap();
        assert_eq!(hdr, dec);
        assert!(dec.validate(&payload).is_ok());

        let mut bad_gen = dec;
        bad_gen.generation ^= 1;
        assert!(bad_gen.validate(&payload).is_err());

        let mut bad = dec;
        bad.crc32 ^= 1;
        assert!(bad.validate(&payload).is_err());

        // ABI v2 header validates; flipping 2 -> 1 without recomputing CRC fails.
        let mut v2 = CtlHeader::new_versioned(CTL_ABI_VERSION_V2, 0, 7, &payload);
        assert_eq!(v2.version, 2);
        assert!(v2.validate(&payload).is_ok());
        v2.version = CTL_ABI_VERSION_V1;
        assert!(v2.validate(&payload).is_err());
        let mut v3 = CtlHeader::new(0, 7, &payload);
        v3.version = 3;
        assert!(v3.validate(&payload).is_err());
    }

    #[test]
    fn mib_whitelist_and_mib13_frozen_bits() {
        assert!(check_mib_read(13).is_ok());
        assert!(check_mib_read(29).is_ok());
        assert!(check_mib_read(0).is_err());
        assert!(check_mib_read(14).is_err());
        assert!(check_mib_read(23).is_err());
        assert!(check_mib_read(30).is_err());

        let valid = encode_mib13(
            3,
            (AQM_MIB_FLAG_EN | AQM_MIB_FLAG_CLASSIC_ECN | AQM_MIB_FLAG_DEBUG) as u8,
        )
        .unwrap();
        assert_eq!(valid, 0xA503_0031);
        assert!(check_mib_write(13, valid).is_ok());
        assert!(check_mib_write(13, 0x0000_0001).is_err()); // missing 0xA5
        assert!(check_mib_write(13, 0xA500_0040).is_err()); // bit 6 reserved
        assert!(check_mib_write(13, 0xA500_00C0).is_err()); // bits 6..7 reserved
        assert!(check_mib_write(13, 0xA501_0101).is_err()); // bit 8 reserved

        // ABI v2 opens exactly MIB30, with magic / flag validation.
        assert_eq!(MIB_READ_MASK_V2, MIB_READ_MASK | MIB30_MASK);
        assert_eq!(MIB_WRITE_MASK_V2, MIB_WRITE_MASK | MIB30_MASK);
        assert!(check_mib_read_abi(30, CTL_ABI_VERSION_V1).is_err());
        assert!(check_mib_write_abi(30, 0x5632_0001, CTL_ABI_VERSION_V1).is_err());
        assert!(check_mib_read_abi(30, CTL_ABI_VERSION_V2).is_ok());
        assert!(check_mib_write_abi(30, 0, CTL_ABI_VERSION_V2).is_ok());
        assert!(check_mib_write_abi(30, 0x5632_0003, CTL_ABI_VERSION_V2).is_ok());
        assert!(check_mib_write_abi(30, 0x5632_0004, CTL_ABI_VERSION_V2).is_ok());
        assert!(check_mib_write_abi(30, 0x5632_0007, CTL_ABI_VERSION_V2).is_ok());
        assert!(check_mib_write_abi(30, 0xDEAD_0001, CTL_ABI_VERSION_V2).is_err());
        assert!(check_mib_write_abi(30, 0x5632_0008, CTL_ABI_VERSION_V2).is_ok());
        assert!(check_mib_write_abi(30, 0x5632_000F, CTL_ABI_VERSION_V2).is_ok());
        assert!(check_mib_write_abi(30, 0x5632_0010, CTL_ABI_VERSION_V2).is_err());
        for idx in [0u32, 8, 9, 10, 11, 12, 14, 21, 23] {
            assert!(check_mib_read_abi(idx, CTL_ABI_VERSION_V2).is_err());
            assert!(check_mib_write_abi(idx, 0, CTL_ABI_VERSION_V2).is_err());
        }
        for idx in [13u32, 15, 16, 17, 20, 24, 25, 26, 27, 28, 29] {
            assert!(check_mib_read_abi(idx, CTL_ABI_VERSION_V2).is_ok());
        }
    }

    #[test]
    fn dram_window_bounds_and_v2_gating() {
        assert!(RoDramWindow::TlmRing.validate_range(0, 4096).is_ok());
        assert!(RoDramWindow::Tr471Page.validate_range(4096, 4).is_err());
        assert!(WrDramWindow::FastTableCmdSlot
            .validate_write(0x3_FC00, 1024, false)
            .is_ok());
        assert!(WrDramWindow::FastTableCmdSlot
            .validate_write(64, 64, false)
            .is_ok());
        assert!(WrDramWindow::FastTableCmdSlot
            .validate_write(32, 64, false)
            .is_err());
        assert!(WrDramWindow::DpArena.validate_write(0, 64, false).is_err());
        assert!(WrDramWindow::DpArena.validate_write(0, 64, true).is_ok());
    }
}
