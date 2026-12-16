#![forbid(unsafe_code)]
//! Wave 2 Neon 6 — Full-Stack U1 (`xr-box`) <-> K2 (`airoha-npu-ctl-rust/ctl_core`) <->
//! N0 (`npu-abi-spec`) Wire Replay Test Suite.
//!
//! Imports the unmodified production sources from the main repository (read-only):
//! - N0: `zeroos-npu-rs/crates/npu-abi-spec` (Cargo path dep)
//! - K2: `package/kernel/airoha-npu-ctl-rust/src/ctl_core.rs`
//! - U1: `package/utils/xr-box/src/crates/xr-box/{abi.rs,transport.rs}`

// Re-export N0 modules at crate root so K2 `ctl_core.rs` resolves `crate::{ctl, mib}`.
pub use npu_abi_spec::{crc32, ctl, mib};

#[allow(dead_code)]
#[path = "../../../../package/kernel/airoha-npu-ctl-rust/src/ctl_core.rs"]
pub mod ctl_core;

#[allow(dead_code)]
#[path = "../../../../package/utils/xr-box/src/crates/xr-box/src/abi.rs"]
pub mod abi;

#[allow(dead_code)]
#[path = "../../../../package/utils/xr-box/src/crates/xr-box/src/transport.rs"]
pub mod transport;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use crate::ctl::{
    CtlCmd, CtlHeader, CtlInfoRsp, CTL_ABI_VERSION_V1, CTL_DRAM_MAX_CHUNK, CTL_MBOX_MAX_PAYLOAD,
    NPU_CTL_MAGIC,
};
use crate::ctl_core::{
    decode_dram_req, decode_header, decode_mib_req, encode_header, encode_info_rsp, encode_mib_req,
    is_write_cmd, validate_dram_read, validate_dram_write, validate_header, validate_ioctl_nr,
    validate_mbox_req, validate_mib_read, validate_mib_write, CoreError, CTL_DRAM_REQ_SIZE,
    CTL_HDR_SIZE, CTL_INFO_RSP_SIZE, CTL_MIB_REQ_SIZE, CTL_SEND_MSG_META_SIZE,
    CTL_SEND_MSG_REQ_SIZE,
};
use crate::mib::{MIB_READ_MASK, MIB_WRITE_MASK};

/// Mirrors `CTL_CAPABILITIES_V1` in `airoha_npu_ctl_rust.rs`.
pub const CTL_CAPABILITIES_V1: u32 = 0x1F;

/// Decode Linux `_IOWR` fields (`asm-generic/ioctl.h`).
pub const fn ioc_type(cmd: usize) -> u32 {
    ((cmd >> 8) & 0xFF) as u32
}

pub const fn ioc_nr(cmd: usize) -> u32 {
    (cmd & 0xFF) as u32
}

pub const fn ioc_size(cmd: usize) -> usize {
    (cmd >> 16) & 0x3FFF
}

/// Faithful in-memory model of K2 `airoha_npu_ctl_rust.rs` `dispatch_ioctl` + handlers,
/// delegating 100% of framing and policy checks to the real K2 `ctl_core.rs` + N0 `npu-abi-spec`.
pub struct VirtualK2Kernel {
    pub generation: u32,
    pub abi_v2: bool,
    pub mibs: BTreeMap<u32, u32>,
    pub ro_dram: BTreeMap<u32, Vec<u8>>,
    pub wr_dram: BTreeMap<u32, Vec<u8>>,
    pub last_captured_req: Vec<u8>,
    pub last_captured_cmd: usize,
    pub cmd_count: u32,
    pub reject_count: u32,
    /// Optional fault injection: flip a byte at this offset in the K2 response buffer.
    pub corrupt_rsp_byte_at: Option<usize>,
}

impl Default for VirtualK2Kernel {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualK2Kernel {
    pub fn new() -> Self {
        let mut mibs = BTreeMap::new();
        mibs.insert(13, 0xA501_0001);
        mibs.insert(15, 0x0000_0001);
        mibs.insert(16, 0x1111_0010);
        mibs.insert(17, 0x2222_0011);
        mibs.insert(18, 0x8414_0000);
        mibs.insert(19, 0x0000_0000);
        mibs.insert(20, 0x0000_0008);
        mibs.insert(22, 0x0000_0000);
        mibs.insert(24, 0x0000_03E8);
        mibs.insert(25, 0x0000_0019);
        mibs.insert(26, 0x0000_001A);
        mibs.insert(27, 0x0000_0001);
        mibs.insert(28, 0x0000_001C);
        mibs.insert(29, 0x0000_001D);

        let mut ro_dram = BTreeMap::new();
        ro_dram.insert(
            0,
            (0..0x4000u32).map(|i| ((i * 7 + 0x11) & 0xFF) as u8).collect(),
        );
        ro_dram.insert(
            1,
            (0..0x1000u32).map(|i| ((i * 13 + 0x22) & 0xFF) as u8).collect(),
        );
        ro_dram.insert(
            2,
            (0..0x7A00u32).map(|i| ((i * 17 + 0x33) & 0xFF) as u8).collect(),
        );
        let mut ndbg = vec![0u8; 0x1000];
        let tag = b"NDBG_OK_XR1710G\0";
        ndbg[..tag.len()].copy_from_slice(tag);
        ro_dram.insert(3, ndbg);

        Self {
            generation: 1,
            abi_v2: false,
            mibs,
            ro_dram,
            wr_dram: BTreeMap::new(),
            last_captured_req: Vec::new(),
            last_captured_cmd: 0,
            cmd_count: 0,
            reject_count: 0,
            corrupt_rsp_byte_at: None,
        }
    }

    /// Execute one K2 ioctl transaction on raw wire bytes `buf`.
    pub fn dispatch_ioctl(&mut self, cmd: usize, buf: &mut [u8]) -> Result<(), CoreError> {
        self.cmd_count += 1;
        self.last_captured_cmd = cmd;
        self.last_captured_req = buf.to_vec();

        let res = self.dispatch_inner(cmd, buf);
        if res.is_err() {
            self.reject_count += 1;
        } else if let Some(off) = self.corrupt_rsp_byte_at.take() {
            if off < buf.len() {
                buf[off] ^= 0x01;
            }
        }
        res
    }

    fn dispatch_inner(&mut self, cmd: usize, buf: &mut [u8]) -> Result<(), CoreError> {
        if ioc_type(cmd) != NPU_CTL_MAGIC {
            return Err(CoreError::InvalidIoctl);
        }
        let ctl_cmd = validate_ioctl_nr(ioc_nr(cmd))?;
        let _write = is_write_cmd(ctl_cmd);
        match ctl_cmd {
            CtlCmd::GetInfo => self.handle_get_info(cmd, buf),
            CtlCmd::GetMib => self.handle_mib(cmd, buf, false),
            CtlCmd::SetMib => self.handle_mib(cmd, buf, true),
            CtlCmd::SendMsg => self.handle_send_msg(cmd, buf),
            CtlCmd::DramRead => self.handle_dram_read(cmd, buf),
            CtlCmd::DramWrite => self.handle_dram_write(cmd, buf),
        }
    }

    fn handle_get_info(&self, cmd: usize, buf: &mut [u8]) -> Result<(), CoreError> {
        if ioc_size(cmd) != CTL_INFO_RSP_SIZE || buf.len() < CTL_INFO_RSP_SIZE {
            return Err(CoreError::InvalidArg);
        }
        let gen = self.generation;
        let mut info = CtlInfoRsp {
            hdr: CtlHeader {
                magic: 0,
                version: 0,
                flags: 0,
                generation: gen,
                payload_len: 0,
                crc32: 0,
            },
            abi_version: CTL_ABI_VERSION_V1 as u32,
            capabilities: CTL_CAPABILITIES_V1,
            mib_read_mask: MIB_READ_MASK,
            mib_write_mask: MIB_WRITE_MASK,
        };
        let raw = encode_info_rsp(&info);
        info.hdr = CtlHeader::new(0, gen, &raw[CTL_HDR_SIZE..]);
        let out = encode_info_rsp(&info);
        buf[..CTL_INFO_RSP_SIZE].copy_from_slice(&out);
        Ok(())
    }

    fn handle_mib(&mut self, cmd: usize, buf: &mut [u8], write: bool) -> Result<(), CoreError> {
        if ioc_size(cmd) != CTL_MIB_REQ_SIZE || buf.len() < CTL_MIB_REQ_SIZE {
            return Err(CoreError::InvalidArg);
        }
        let mut raw = [0u8; CTL_MIB_REQ_SIZE];
        raw.copy_from_slice(&buf[..CTL_MIB_REQ_SIZE]);
        let mut req = decode_mib_req(&raw);
        validate_header(&req.hdr, &raw[CTL_HDR_SIZE..], CTL_MIB_REQ_SIZE - CTL_HDR_SIZE)?;
        if write {
            validate_mib_write(req.mib_idx, req.value)?;
            self.mibs.insert(req.mib_idx, req.value);
            self.generation = self.generation.wrapping_add(1);
        } else {
            validate_mib_read(req.mib_idx)?;
            req.value = *self.mibs.get(&req.mib_idx).unwrap_or(&0);
            let body = encode_mib_req(&req);
            req.hdr = CtlHeader::new(0, self.generation, &body[CTL_HDR_SIZE..]);
            let out = encode_mib_req(&req);
            buf[..CTL_MIB_REQ_SIZE].copy_from_slice(&out);
        }
        Ok(())
    }

    fn handle_send_msg(&self, cmd: usize, buf: &mut [u8]) -> Result<(), CoreError> {
        if ioc_size(cmd) != CTL_SEND_MSG_REQ_SIZE || buf.len() < CTL_SEND_MSG_REQ_SIZE {
            return Err(CoreError::InvalidArg);
        }
        let mut hdr_bytes = [0u8; CTL_HDR_SIZE];
        hdr_bytes.copy_from_slice(&buf[0..CTL_HDR_SIZE]);
        let hdr = decode_header(&hdr_bytes);
        let func_id = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
        let req_len = u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]);
        let rsp_len = u32::from_le_bytes([buf[28], buf[29], buf[30], buf[31]]);
        validate_mbox_req(req_len, rsp_len)?;
        let req_end = CTL_HDR_SIZE + CTL_SEND_MSG_META_SIZE + (req_len as usize);
        validate_header(
            &hdr,
            &buf[CTL_HDR_SIZE..req_end],
            CTL_SEND_MSG_META_SIZE + CTL_MBOX_MAX_PAYLOAD,
        )?;
        let data_off = CTL_HDR_SIZE + CTL_SEND_MSG_META_SIZE;
        if rsp_len > 0 {
            let xor_key = (func_id & 0xFF) as u8;
            let rsp_end = data_off + (rsp_len as usize);
            for b in &mut buf[data_off..rsp_end] {
                *b ^= xor_key;
            }
            let new_hdr = CtlHeader::new(0, self.generation, &buf[CTL_HDR_SIZE..rsp_end]);
            buf[0..CTL_HDR_SIZE].copy_from_slice(&encode_header(&new_hdr));
        }
        Ok(())
    }

    fn handle_dram_read(&self, cmd: usize, buf: &mut [u8]) -> Result<(), CoreError> {
        if ioc_size(cmd) != CTL_DRAM_REQ_SIZE || buf.len() < CTL_DRAM_REQ_SIZE {
            return Err(CoreError::InvalidArg);
        }
        let mut raw = [0u8; CTL_DRAM_REQ_SIZE];
        raw.copy_from_slice(&buf[..CTL_DRAM_REQ_SIZE]);
        let req = decode_dram_req(&raw);
        validate_header(&req.hdr, &raw[CTL_HDR_SIZE..], CTL_DRAM_REQ_SIZE - CTL_HDR_SIZE)?;
        let win = validate_dram_read(req.window, req.offset, req.len)?;
        let len = req.len as usize;
        if buf.len() < CTL_DRAM_REQ_SIZE + len {
            return Err(CoreError::InvalidArg);
        }
        let src = self
            .ro_dram
            .get(&(win as u32))
            .ok_or(CoreError::OutOfRange)?;
        let start = req.offset as usize;
        let end = start + len;
        if end > src.len() {
            return Err(CoreError::OutOfRange);
        }
        buf[CTL_DRAM_REQ_SIZE..CTL_DRAM_REQ_SIZE + len].copy_from_slice(&src[start..end]);
        Ok(())
    }

    fn handle_dram_write(&mut self, cmd: usize, buf: &mut [u8]) -> Result<(), CoreError> {
        if ioc_size(cmd) != CTL_DRAM_REQ_SIZE || buf.len() < CTL_DRAM_REQ_SIZE {
            return Err(CoreError::InvalidArg);
        }
        let mut raw = [0u8; CTL_DRAM_REQ_SIZE];
        raw.copy_from_slice(&buf[..CTL_DRAM_REQ_SIZE]);
        let req = decode_dram_req(&raw);
        let win = validate_dram_write(req.window, req.offset, req.len, self.abi_v2)?;
        let meta_len = CTL_DRAM_REQ_SIZE - CTL_HDR_SIZE;
        let data_len = req.len as usize;
        if buf.len() < CTL_DRAM_REQ_SIZE + data_len {
            return Err(CoreError::InvalidArg);
        }
        validate_header(
            &req.hdr,
            &buf[CTL_HDR_SIZE..CTL_DRAM_REQ_SIZE + data_len],
            meta_len + CTL_DRAM_MAX_CHUNK,
        )?;
        let entry = self.wr_dram.entry(win as u32).or_default();
        let start = req.offset as usize;
        let end = start + data_len;
        if entry.len() < end {
            entry.resize(end, 0);
        }
        entry[start..end].copy_from_slice(&buf[CTL_DRAM_REQ_SIZE..CTL_DRAM_REQ_SIZE + data_len]);
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }
}
