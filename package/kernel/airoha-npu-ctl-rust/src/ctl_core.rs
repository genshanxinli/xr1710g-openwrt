// SPDX-License-Identifier: GPL-2.0-only
//! Pure `#![forbid(unsafe_code)]` validation engine built directly on top of
//! the frozen `npu-abi-spec` modules (`crate::{crc32, ctl, mib}`).

#![forbid(unsafe_code)]
#![allow(dead_code)]

use crate::ctl::{
    CtlCmd, CtlDramReq, CtlError, CtlHeader, CtlInfoRsp, CtlMibReq, CtlSendMsgReq, RoWindow,
    WrWindow, CTL_ABI_VERSION_MAX, CTL_DRAM_MAX_CHUNK, CTL_MBOX_MAX_PAYLOAD,
};
use crate::mib::{check_mib_read_abi, check_mib_write_abi, MibError};

pub const FW_FORBIDDEN_END: u32 = 0x8404_0000;
pub const CTL_HDR_SIZE: usize = 20;
pub const CTL_MIB_REQ_SIZE: usize = 28;
pub const CTL_DRAM_REQ_SIZE: usize = 36;
pub const CTL_INFO_RSP_SIZE: usize = 36;
pub const CTL_SEND_MSG_META_SIZE: usize = 12;
pub const CTL_SEND_MSG_REQ_SIZE: usize = 288;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CoreError {
    InvalidArg,
    PermissionDenied,
    AccessDenied,
    OutOfRange,
    NotSupported,
    BadCrc,
    InvalidIoctl,
    PayloadTooLarge,
}

impl From<CtlError> for CoreError {
    fn from(e: CtlError) -> Self {
        match e {
            CtlError::BadMagic | CtlError::PayloadLenMismatch | CtlError::InvalidWindow
            | CtlError::Unaligned => Self::InvalidArg,
            CtlError::UnsupportedVersion | CtlError::AbiV2Required => Self::NotSupported,
            CtlError::PayloadTooLarge => Self::PayloadTooLarge,
            CtlError::BadCrc32 => Self::BadCrc,
            CtlError::InvalidCmd => Self::InvalidIoctl,
            CtlError::OutOfBounds => Self::OutOfRange,
        }
    }
}

impl From<MibError> for CoreError {
    fn from(e: MibError) -> Self {
        match e {
            MibError::OutOfRange | MibError::Blacklisted | MibError::NotReadable
            | MibError::NotWritable => Self::AccessDenied,
            MibError::AbiV2Reserved => Self::NotSupported,
            MibError::BadMib13Magic | MibError::BadMib13ReservedBits | MibError::BadMib30Magic
            | MibError::BadMib30ReservedBits => Self::InvalidArg,
        }
    }
}

pub const fn is_write_cmd(cmd: CtlCmd) -> bool {
    matches!(cmd, CtlCmd::SetMib | CtlCmd::SendMsg | CtlCmd::DramWrite)
}

pub fn validate_ioctl_nr(nr: u32) -> Result<CtlCmd, CoreError> {
    CtlCmd::from_u32(nr).ok_or(CoreError::InvalidIoctl)
}

pub fn validate_header(
    hdr: &CtlHeader,
    payload: &[u8],
    max_payload: usize,
) -> Result<(), CoreError> {
    // Frozen ABI v1 framing check (kept for v1 callers/models).
    hdr.validate(payload, max_payload).map_err(CoreError::from)
}

/// Validate framing and require the request's ABI version to be within the
/// negotiated ceiling (`1` or `2`). A v2 request is rejected with
/// `NotSupported` while the firmware only negotiated ABI v1; v1 requests stay
/// valid after negotiating v2 (backward compatibility).
pub fn validate_header_abi(
    hdr: &CtlHeader,
    payload: &[u8],
    max_payload: usize,
    negotiated_abi: u16,
) -> Result<(), CoreError> {
    if negotiated_abi == 0
        || negotiated_abi > CTL_ABI_VERSION_MAX
        || hdr.version > negotiated_abi
    {
        return Err(CoreError::NotSupported);
    }
    hdr.validate_abi(payload, max_payload, hdr.version)
        .map_err(CoreError::from)
}

pub fn validate_mib_read(mib_idx: u32) -> Result<(), CoreError> {
    validate_mib_read_abi(mib_idx, false)
}

pub fn validate_mib_write(mib_idx: u32, value: u32) -> Result<(), CoreError> {
    validate_mib_write_abi(mib_idx, value, false)
}

/// Validate a MIB read for the request's ABI version (`MIB30` only under v2).
pub fn validate_mib_read_abi(mib_idx: u32, abi_v2: bool) -> Result<(), CoreError> {
    check_mib_read_abi(mib_idx, abi_v2).map_err(CoreError::from)
}

/// Validate a MIB write for the request's ABI version (`MIB30` only under v2,
/// including its magic / reserved-flag checks).
pub fn validate_mib_write_abi(mib_idx: u32, value: u32, abi_v2: bool) -> Result<(), CoreError> {
    check_mib_write_abi(mib_idx, value, abi_v2).map_err(CoreError::from)
}

pub fn validate_mbox_req(req_len: u32, rsp_len: u32) -> Result<(), CoreError> {
    if req_len == 0 {
        return Err(CoreError::InvalidArg);
    }
    if (req_len as usize) > CTL_MBOX_MAX_PAYLOAD {
        return Err(CoreError::PayloadTooLarge);
    }
    if rsp_len > req_len {
        return Err(CoreError::InvalidArg);
    }
    Ok(())
}

pub fn validate_dram_read(win_id: u32, offset: u32, len: u32) -> Result<RoWindow, CoreError> {
    let win = RoWindow::from_u32(win_id).ok_or(CoreError::InvalidArg)?;
    if len == 0 {
        return Err(CoreError::InvalidArg);
    }
    if (len as usize) > CTL_DRAM_MAX_CHUNK {
        return Err(CoreError::PayloadTooLarge);
    }
    if !win.check_range(offset, len) {
        return Err(CoreError::OutOfRange);
    }
    Ok(win)
}

pub fn validate_dram_write(
    win_id: u32,
    offset: u32,
    len: u32,
    abi_v2: bool,
) -> Result<WrWindow, CoreError> {
    let win = WrWindow::from_u32(win_id).ok_or(CoreError::InvalidArg)?;
    if matches!(win, WrWindow::DpArenaV2) && !abi_v2 {
        return Err(CoreError::NotSupported);
    }
    if len == 0 {
        return Err(CoreError::InvalidArg);
    }
    if (len as usize) > CTL_DRAM_MAX_CHUNK {
        return Err(CoreError::PayloadTooLarge);
    }
    let (base, size, align) = win.bounds();
    if (offset & (align - 1)) != 0 || (len & (align - 1)) != 0 {
        return Err(CoreError::InvalidArg);
    }
    let end = offset.checked_add(len).ok_or(CoreError::OutOfRange)?;
    if end > size || !win.check_range(offset, len, abi_v2) {
        return Err(CoreError::OutOfRange);
    }
    let phys_start = base.checked_add(offset).ok_or(CoreError::OutOfRange)?;
    if phys_start < FW_FORBIDDEN_END {
        return Err(CoreError::AccessDenied);
    }
    Ok(win)
}

pub fn decode_header(b: &[u8; CTL_HDR_SIZE]) -> CtlHeader {
    CtlHeader {
        magic: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        version: u16::from_le_bytes([b[4], b[5]]),
        flags: u16::from_le_bytes([b[6], b[7]]),
        generation: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        payload_len: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        crc32: u32::from_le_bytes([b[16], b[17], b[18], b[19]]),
    }
}

pub fn encode_header(h: &CtlHeader) -> [u8; CTL_HDR_SIZE] {
    let mut out = [0u8; CTL_HDR_SIZE];
    out[0..16].copy_from_slice(&h.header_prefix_le());
    out[16..20].copy_from_slice(&h.crc32.to_le_bytes());
    out
}

pub fn decode_mib_req(b: &[u8; CTL_MIB_REQ_SIZE]) -> CtlMibReq {
    let mut h = [0u8; CTL_HDR_SIZE];
    h.copy_from_slice(&b[0..CTL_HDR_SIZE]);
    CtlMibReq {
        hdr: decode_header(&h),
        mib_idx: u32::from_le_bytes([b[20], b[21], b[22], b[23]]),
        value: u32::from_le_bytes([b[24], b[25], b[26], b[27]]),
    }
}

pub fn encode_mib_req(r: &CtlMibReq) -> [u8; CTL_MIB_REQ_SIZE] {
    let mut out = [0u8; CTL_MIB_REQ_SIZE];
    out[0..20].copy_from_slice(&encode_header(&r.hdr));
    out[20..24].copy_from_slice(&r.mib_idx.to_le_bytes());
    out[24..28].copy_from_slice(&r.value.to_le_bytes());
    out
}

pub fn decode_dram_req(b: &[u8; CTL_DRAM_REQ_SIZE]) -> CtlDramReq {
    let mut h = [0u8; CTL_HDR_SIZE];
    h.copy_from_slice(&b[0..CTL_HDR_SIZE]);
    CtlDramReq {
        hdr: decode_header(&h),
        window: u32::from_le_bytes([b[20], b[21], b[22], b[23]]),
        offset: u32::from_le_bytes([b[24], b[25], b[26], b[27]]),
        len: u32::from_le_bytes([b[28], b[29], b[30], b[31]]),
        reserved: u32::from_le_bytes([b[32], b[33], b[34], b[35]]),
    }
}

pub fn encode_info_rsp(r: &CtlInfoRsp) -> [u8; CTL_INFO_RSP_SIZE] {
    let mut out = [0u8; CTL_INFO_RSP_SIZE];
    out[0..20].copy_from_slice(&encode_header(&r.hdr));
    out[20..24].copy_from_slice(&r.abi_version.to_le_bytes());
    out[24..28].copy_from_slice(&r.capabilities.to_le_bytes());
    out[28..32].copy_from_slice(&r.mib_read_mask.to_le_bytes());
    out[32..36].copy_from_slice(&r.mib_write_mask.to_le_bytes());
    out
}

const _: () = {
    assert!(core::mem::size_of::<CtlHeader>() == CTL_HDR_SIZE);
    assert!(core::mem::size_of::<CtlMibReq>() == CTL_MIB_REQ_SIZE);
    assert!(core::mem::size_of::<CtlDramReq>() == CTL_DRAM_REQ_SIZE);
    assert!(core::mem::size_of::<CtlInfoRsp>() == CTL_INFO_RSP_SIZE);
    assert!(core::mem::size_of::<CtlSendMsgReq>() == CTL_SEND_MSG_REQ_SIZE);
};
