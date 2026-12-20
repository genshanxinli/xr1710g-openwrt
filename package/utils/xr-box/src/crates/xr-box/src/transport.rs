//! Transport abstraction for `/dev/airoha-npu-ctl` + `airoha-npu-evt` multicast
//! using fixed `#[repr(C)]` N0 ioctl frames (`CtlMibReq`, `CtlSendMsgReq`,
//! `CtlDramReq`, `CtlInfoRsp`), plus an in-memory `MockTransport` for host tests.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;

use crate::abi::{
    check_mib_read_abi, check_mib_write_abi, clamp_abi_version, CtlHeader, NpuEvent, NpuInfo,
    RoDramWindow, WrDramWindow, CTL_ABI_VERSION_V1, CTL_ABI_VERSION_V2, IOCTL_DRAM_READ,
    IOCTL_DRAM_WRITE, IOCTL_GET_INFO, IOCTL_GET_MIB, IOCTL_SEND_MSG, IOCTL_SET_MIB,
    MAX_MBOX_PAYLOAD, MIB30_MASK, MIB_READ_MASK, MIB_READ_MASK_V2, MIB_WRITE_MASK,
    MIB_WRITE_MASK_V2, NPU_CTL_DEVICE,
};

pub trait NpuTransport {
    fn get_info(&mut self) -> Result<NpuInfo, String>;
    fn get_mib(&mut self, idx: u32) -> Result<u32, String>;
    fn set_mib(&mut self, idx: u32, val: u32) -> Result<(), String>;
    fn send_msg(&mut self, func_id: u32, payload: &[u8]) -> Result<Vec<u8>, String>;
    fn dram_read(&mut self, win: RoDramWindow, off: u32, len: usize) -> Result<Vec<u8>, String>;
    fn dram_write(&mut self, win: WrDramWindow, off: u32, data: &[u8]) -> Result<(), String>;
    fn poll_event(&mut self) -> Result<Option<NpuEvent>, String>;
}

/// Real Linux device transport backed by fixed-size `xr_sys::ioctl_mut` frames
/// and a persistent `xr_sys::NetlinkSocket` + cached `/dev/airoha-npu-ctl` fd.
pub struct DeviceTransport {
    dev_path: String,
    ctl_file: Option<File>,
    generation: u32,
    mcast_group_id: u32,
    netlink: Option<xr_sys::NetlinkSocket>,
    abi_version: u16,
    negotiated: bool,
}

const ERRNO_EBADF: i32 = 9;
const ERRNO_ENODEV: i32 = 19;

fn should_reopen_ctl_fd(raw_errno: Option<i32>) -> bool {
    matches!(raw_errno, Some(ERRNO_EBADF) | Some(ERRNO_ENODEV))
}

impl DeviceTransport {
    pub fn new(dev_path: Option<&str>, mcast_group_id: u32) -> Self {
        Self {
            dev_path: dev_path.unwrap_or(NPU_CTL_DEVICE).to_string(),
            ctl_file: None,
            generation: 1,
            mcast_group_id,
            netlink: None,
            abi_version: CTL_ABI_VERSION_V1,
            negotiated: false,
        }
    }

    fn open_ctl_fd(&mut self) -> Result<std::os::fd::RawFd, String> {
        if self.ctl_file.is_none() {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.dev_path)
                .map_err(|e| format!("open {} failed: {e}", self.dev_path))?;
            self.ctl_file = Some(file);
        }
        Ok(self.ctl_file.as_ref().unwrap().as_raw_fd())
    }

    fn exec_fixed_ioctl(
        &mut self,
        req_code: usize,
        buf: &mut [u8],
        crc_end: usize,
        validate_rsp_hdr: bool,
    ) -> Result<Option<CtlHeader>, String> {
        self.generation = self.generation.wrapping_add(1);
        let payload = &buf[CtlHeader::SIZE..crc_end];
        let hdr = CtlHeader::new_versioned(self.abi_version, 0, self.generation, payload);
        buf[..CtlHeader::SIZE].copy_from_slice(&hdr.to_le_bytes());

        let fd = self.open_ctl_fd()?;
        if let Err(e) = xr_sys::ioctl_mut(fd, req_code, buf) {
            if should_reopen_ctl_fd(e.raw_os_error()) {
                self.ctl_file = None;
                let retry_fd = self.open_ctl_fd()?;
                xr_sys::ioctl_mut(retry_fd, req_code, buf)
                    .map_err(|e2| format!("ioctl(0x{req_code:08x}) retry failed: {e2}"))?;
            } else {
                return Err(format!("ioctl(0x{req_code:08x}) failed: {e}"));
            }
        }

        if !validate_rsp_hdr {
            return Ok(None);
        }
        let rsp_hdr = CtlHeader::from_le_bytes(buf)?;
        let plen = rsp_hdr.payload_len as usize;
        if CtlHeader::SIZE + plen > buf.len() {
            return Err(format!(
                "invalid ioctl response payload_len={plen} > {}",
                buf.len() - CtlHeader::SIZE
            ));
        }
        rsp_hdr.validate(&buf[CtlHeader::SIZE..CtlHeader::SIZE + plen])?;
        Ok(Some(rsp_hdr))
    }

    fn fetch_info(&mut self) -> Result<NpuInfo, String> {
        // Fixed 36-byte CtlInfoRsp; probe with ABI v1 header so v1-only kernels
        // never reject discovery, then latch the negotiated ABI version.
        let saved_abi = self.abi_version;
        self.abi_version = CTL_ABI_VERSION_V1;
        let mut buf = [0u8; 36];
        let res = self.exec_fixed_ioctl(IOCTL_GET_INFO, &mut buf, 36, true);
        let hdr = match res {
            Ok(Some(h)) => h,
            Ok(None) => {
                self.abi_version = saved_abi;
                return Err("missing GET_INFO response header".to_string());
            }
            Err(e) => {
                self.abi_version = saved_abi;
                return Err(e);
            }
        };
        let p = &buf[CtlHeader::SIZE..];
        let abi_version = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
        let capabilities = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
        let mib_read_mask = u32::from_le_bytes([p[8], p[9], p[10], p[11]]);
        let mib_write_mask = u32::from_le_bytes([p[12], p[13], p[14], p[15]]);
        // Negotiate v2 only when the kernel advertises abi >= 2 AND exposes
        // MIB30 in both masks; any mismatch falls back safely to ABI v1.
        let v2 = abi_version >= CTL_ABI_VERSION_V2 as u32
            && (mib_read_mask & MIB30_MASK) != 0
            && (mib_write_mask & MIB30_MASK) != 0;
        self.abi_version = if v2 {
            CTL_ABI_VERSION_V2
        } else {
            CTL_ABI_VERSION_V1
        };
        self.negotiated = true;
        Ok(NpuInfo {
            abi_version: self.abi_version as u32,
            capabilities,
            mib_read_mask,
            mib_write_mask,
            generation: hdr.generation,
            healthy: (mib_read_mask & (1 << 13)) != 0,
        })
    }

    /// One-time ABI negotiation against the kernel control plane.
    fn ensure_negotiated(&mut self) -> Result<(), String> {
        if !self.negotiated {
            let _ = self.fetch_info()?;
        }
        Ok(())
    }

}

fn build_send_msg_frame(generation: u32, func_id: u32, payload: &[u8]) -> Result<[u8; 288], String> {
    if payload.is_empty() || payload.len() > MAX_MBOX_PAYLOAD {
        return Err(format!(
            "invalid mailbox payload len {} (expected 1..={})",
            payload.len(),
            MAX_MBOX_PAYLOAD
        ));
    }
    let mut buf = [0u8; 288];
    buf[20..24].copy_from_slice(&func_id.to_le_bytes());
    buf[24..28].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    buf[28..32].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    buf[32..32 + payload.len()].copy_from_slice(payload);
    let end = 32 + payload.len();
    let hdr = CtlHeader::new(0, generation, &buf[CtlHeader::SIZE..end]);
    buf[..CtlHeader::SIZE].copy_from_slice(&hdr.to_le_bytes());
    Ok(buf)
}

fn build_dram_read_frame(generation: u32, win: RoDramWindow, off: u32, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; 36 + len];
    buf[20..24].copy_from_slice(&(win as u32).to_le_bytes());
    buf[24..28].copy_from_slice(&off.to_le_bytes());
    buf[28..32].copy_from_slice(&(len as u32).to_le_bytes());
    buf[32..36].copy_from_slice(&0u32.to_le_bytes());
    let hdr = CtlHeader::new(0, generation, &buf[CtlHeader::SIZE..36]);
    buf[..CtlHeader::SIZE].copy_from_slice(&hdr.to_le_bytes());
    buf
}

fn build_dram_write_frame(generation: u32, win: WrDramWindow, off: u32, data: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; 36 + data.len()];
    buf[20..24].copy_from_slice(&(win as u32).to_le_bytes());
    buf[24..28].copy_from_slice(&off.to_le_bytes());
    buf[28..32].copy_from_slice(&(data.len() as u32).to_le_bytes());
    buf[32..36].copy_from_slice(&0u32.to_le_bytes());
    buf[36..36 + data.len()].copy_from_slice(data);
    let hdr = CtlHeader::new(0, generation, &buf[CtlHeader::SIZE..]);
    buf[..CtlHeader::SIZE].copy_from_slice(&hdr.to_le_bytes());
    buf
}

impl NpuTransport for DeviceTransport {
    fn get_info(&mut self) -> Result<NpuInfo, String> {
        self.fetch_info()
    }

    fn get_mib(&mut self, idx: u32) -> Result<u32, String> {
        self.ensure_negotiated()?;
        check_mib_read_abi(idx, self.abi_version)?;
        // Fixed 28-byte CtlMibReq
        let mut buf = [0u8; 28];
        buf[20..24].copy_from_slice(&idx.to_le_bytes());
        let _ = self.exec_fixed_ioctl(IOCTL_GET_MIB, &mut buf, 28, true)?;
        Ok(u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]))
    }

    fn set_mib(&mut self, idx: u32, val: u32) -> Result<(), String> {
        self.ensure_negotiated()?;
        check_mib_write_abi(idx, val, self.abi_version)?;
        // Fixed 28-byte CtlMibReq
        let mut buf = [0u8; 28];
        buf[20..24].copy_from_slice(&idx.to_le_bytes());
        buf[24..28].copy_from_slice(&val.to_le_bytes());
        let _ = self.exec_fixed_ioctl(IOCTL_SET_MIB, &mut buf, 28, false)?;
        Ok(())
    }

    fn send_msg(&mut self, func_id: u32, payload: &[u8]) -> Result<Vec<u8>, String> {
        self.ensure_negotiated()?;
        let mut buf = build_send_msg_frame(self.generation.wrapping_add(1), func_id, payload)?;
        let crc_end = 32 + payload.len();
        let _ = self.exec_fixed_ioctl(IOCTL_SEND_MSG, &mut buf, crc_end, true)?;
        let rsp_len = u32::from_le_bytes([buf[28], buf[29], buf[30], buf[31]]) as usize;
        let clamped = rsp_len.min(MAX_MBOX_PAYLOAD);
        Ok(buf[32..32 + clamped].to_vec())
    }

    fn dram_read(&mut self, win: RoDramWindow, off: u32, len: usize) -> Result<Vec<u8>, String> {
        self.ensure_negotiated()?;
        win.validate_range(off, len)?;
        let mut buf = build_dram_read_frame(self.generation.wrapping_add(1), win, off, len);
        let _ = self.exec_fixed_ioctl(IOCTL_DRAM_READ, &mut buf, 36, false)?;
        Ok(buf[36..36 + len].to_vec())
    }

    fn dram_write(&mut self, win: WrDramWindow, off: u32, data: &[u8]) -> Result<(), String> {
        self.ensure_negotiated()?;
        win.validate_write(off, data.len(), self.abi_version >= CTL_ABI_VERSION_V2)?;
        let mut buf = build_dram_write_frame(self.generation.wrapping_add(1), win, off, data);
        let crc_end = buf.len();
        let _ = self.exec_fixed_ioctl(IOCTL_DRAM_WRITE, &mut buf, crc_end, false)?;
        Ok(())
    }

    fn poll_event(&mut self) -> Result<Option<NpuEvent>, String> {
        if self.netlink.is_none() {
            let sock = xr_sys::NetlinkSocket::open_multicast(self.mcast_group_id)
                .map_err(|e| format!("open AF_NETLINK multicast failed: {e}"))?;
            self.netlink = Some(sock);
        }
        let sock = self.netlink.as_ref().unwrap();
        let mut buf = [0u8; 1024];
        let n = sock
            .recv_msg(&mut buf)
            .map_err(|e| format!("netlink recv failed: {e}"))?;
        if n == 0 {
            return Ok(None);
        }
        // Parse 16-byte Linux nlmsghdr: len(u32), type(u16), flags(u16), seq(u32), pid(u32)
        if n < 16 {
            return Err(format!("truncated netlink message: {n} < 16"));
        }
        let seq = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let nlmsg_type = u16::from_le_bytes([buf[4], buf[5]]);
        let body = &buf[16..n];
        let detail = format!(
            "nlmsg_type=0x{nlmsg_type:04x} body_len={} body_hex={}",
            body.len(),
            body.iter()
                .take(32)
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        Ok(Some(NpuEvent {
            seq,
            kind: "netlink_evt".to_string(),
            mib13: 0,
            mib15: 0,
            detail,
        }))
    }
}

/// Deterministic in-memory mock transport for `--mock-transport` & host tests.
pub struct MockTransport {
    pub info: NpuInfo,
    pub mibs: BTreeMap<u32, u32>,
    pub ro_dram: BTreeMap<u32, Vec<u8>>,
    pub wr_dram: BTreeMap<u32, Vec<u8>>,
    pub events: VecDeque<NpuEvent>,
    pub fail_next_health_probe: bool,
    pub fail_next_health_probe_err: bool,
    pub abi_v2: bool,
}

impl MockTransport {
    pub fn new() -> Self {
        let mut mibs = BTreeMap::new();
        mibs.insert(13, 0xA501_0001);
        mibs.insert(15, 0x0000_0001);
        mibs.insert(16, 0x0000_0000);
        mibs.insert(17, 0x0000_0000);
        mibs.insert(18, 0x0000_0000);
        mibs.insert(19, 0x0000_0000);
        mibs.insert(20, 0x0000_0008);
        mibs.insert(22, 0x0000_0000);
        // MIB24 = NPU_MIB_TUN_CAP (tunnel capability word, NOT a queue depth).
        // Real AN7581 firmware publishes 0xE401_FF10 (3,825,336,080).
        mibs.insert(24, 0xE401_FF10);
        mibs.insert(25, 0x0000_0000);
        mibs.insert(26, 0x0000_0000);
        mibs.insert(27, 0x0000_0001);
        mibs.insert(28, 0x0000_0000);
        mibs.insert(29, 0x0000_0000);

        let mut ro_dram = BTreeMap::new();
        ro_dram.insert(RoDramWindow::TlmRing as u32, vec![0x5Au8; 256]);
        ro_dram.insert(RoDramWindow::Tr471Page as u32, vec![0x00u8; 256]);
        ro_dram.insert(RoDramWindow::SharedState as u32, vec![0xA5u8; 256]);
        ro_dram.insert(RoDramWindow::NdbgRo as u32, b"NDBG_OK_XR1710G\0".to_vec());

        let mut events = VecDeque::new();
        events.push_back(NpuEvent {
            seq: 1,
            kind: "w3_selfheal_ok".to_string(),
            mib13: 0xA501_0001,
            mib15: 1,
            detail: "hart0 heartbeat ok; wdt=0; aer=0".to_string(),
        });

        Self {
            info: NpuInfo {
                abi_version: 1,
                capabilities: 0x0000_000F,
                mib_read_mask: MIB_READ_MASK,
                mib_write_mask: MIB_WRITE_MASK,
                generation: 1,
                healthy: true,
            },
            mibs,
            ro_dram,
            wr_dram: BTreeMap::new(),
            events,
            fail_next_health_probe: false,
            fail_next_health_probe_err: false,
            abi_v2: false,
        }
    }

    /// Mock a kernel/firmware pair that negotiated ABI v2 (MIB30 + DP_Arena).
    #[allow(dead_code)]
    pub fn with_abi_v2() -> Self {
        let mut m = Self::new();
        m.abi_v2 = true;
        m.info.abi_version = CTL_ABI_VERSION_V2 as u32;
        m.info.mib_read_mask = MIB_READ_MASK_V2;
        m.info.mib_write_mask = MIB_WRITE_MASK_V2;
        m.mibs.insert(30, 0x5632_0001);
        m
    }
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl NpuTransport for MockTransport {
    fn get_info(&mut self) -> Result<NpuInfo, String> {
        if self.fail_next_health_probe_err {
            self.fail_next_health_probe_err = false;
            return Err("simulated ioctl EIO during health probe".to_string());
        }
        let mut info = self.info.clone();
        if self.fail_next_health_probe {
            self.fail_next_health_probe = false;
            info.healthy = false;
        }
        Ok(info)
    }

    fn get_mib(&mut self, idx: u32) -> Result<u32, String> {
        check_mib_read_abi(idx, clamp_abi_version(self.info.abi_version))?;
        Ok(*self.mibs.get(&idx).unwrap_or(&0))
    }

    fn set_mib(&mut self, idx: u32, val: u32) -> Result<(), String> {
        check_mib_write_abi(idx, val, clamp_abi_version(self.info.abi_version))?;
        self.mibs.insert(idx, val);
        self.info.generation = self.info.generation.wrapping_add(1);
        Ok(())
    }

    fn send_msg(&mut self, func_id: u32, payload: &[u8]) -> Result<Vec<u8>, String> {
        if payload.len() > MAX_MBOX_PAYLOAD {
            return Err(format!(
                "mailbox payload {} > {}",
                payload.len(),
                MAX_MBOX_PAYLOAD
            ));
        }
        let mut rsp = Vec::with_capacity(4 + payload.len());
        rsp.extend_from_slice(&func_id.to_le_bytes());
        rsp.extend_from_slice(payload);
        Ok(rsp)
    }

    fn dram_read(&mut self, win: RoDramWindow, off: u32, len: usize) -> Result<Vec<u8>, String> {
        win.validate_range(off, len)?;
        let buf = self.ro_dram.get(&(win as u32));
        let mut out = vec![0u8; len];
        if let Some(src) = buf {
            let start = off as usize;
            if start < src.len() {
                let copy_n = (src.len() - start).min(len);
                out[..copy_n].copy_from_slice(&src[start..start + copy_n]);
            }
        }
        Ok(out)
    }

    fn dram_write(&mut self, win: WrDramWindow, off: u32, data: &[u8]) -> Result<(), String> {
        let abi_v2 = self.abi_v2 || self.info.abi_version >= CTL_ABI_VERSION_V2 as u32;
        win.validate_write(off, data.len(), abi_v2)?;
        let entry = self.wr_dram.entry(win as u32).or_default();
        let end = off as usize + data.len();
        if entry.len() < end {
            entry.resize(end, 0);
        }
        entry[off as usize..end].copy_from_slice(data);
        self.info.generation = self.info.generation.wrapping_add(1);
        Ok(())
    }

    fn poll_event(&mut self) -> Result<Option<NpuEvent>, String> {
        Ok(self.events.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn k2_wire_frames_match_kernel_protocol() {
        // SendMsg: payload_len = 12 + req_len, rsp_len <= req_len
        let msg = build_send_msg_frame(5, 2, &[0xAA, 0xBB, 0xCC, 0xDD]).unwrap();
        let hdr = CtlHeader::from_le_bytes(&msg[..20]).unwrap();
        assert_eq!(hdr.payload_len, 16);
        assert!(hdr.validate(&msg[20..36]).is_ok());
        assert_eq!(u32::from_le_bytes(msg[24..28].try_into().unwrap()), 4);
        assert_eq!(u32::from_le_bytes(msg[28..32].try_into().unwrap()), 4);
        assert!(build_send_msg_frame(5, 2, &[]).is_err());

        // DramRead: 36 B descriptor + len B trailing buffer, CRC over 16 B meta
        let rframe = build_dram_read_frame(9, RoDramWindow::TlmRing, 64, 128);
        assert_eq!(rframe.len(), 36 + 128);
        let rhdr = CtlHeader::from_le_bytes(&rframe[..20]).unwrap();
        assert_eq!(rhdr.payload_len, 16);
        assert!(rhdr.validate(&rframe[20..36]).is_ok());

        // DramWrite: 36 B descriptor + data, CRC over 16 B meta + data
        let data = [0x5Au8; 64];
        let wframe = build_dram_write_frame(11, WrDramWindow::FastTableCmdSlot, 0, &data);
        assert_eq!(wframe.len(), 36 + 64);
        let whdr = CtlHeader::from_le_bytes(&wframe[..20]).unwrap();
        assert_eq!(whdr.payload_len, 16 + 64);
        assert!(whdr.validate(&wframe[20..]).is_ok());
    }

    #[test]
    fn mock_abi_v1_v2_negotiation_mib30_and_dp_arena() {
        // ABI v1 mock: MIB30 and DP_Arena stay rejected.
        let mut v1 = MockTransport::new();
        let info = v1.get_info().unwrap();
        assert_eq!(info.abi_version, 1);
        assert_eq!(info.mib_read_mask, MIB_READ_MASK);
        assert!(v1.get_mib(30).is_err());
        assert!(v1.set_mib(30, 0x5632_0001).is_err());
        assert!(v1
            .dram_write(WrDramWindow::DpArena, 0, &[0u8; 64])
            .is_err());

        // ABI v2 mock: MIB30 is open with magic/flag checks; DP_Arena accepts
        // aligned in-range writes and rejects out-of-range / misaligned ones.
        let mut v2 = MockTransport::with_abi_v2();
        let info = v2.get_info().unwrap();
        assert_eq!(info.abi_version, 2);
        assert_eq!(info.mib_read_mask & MIB30_MASK, MIB30_MASK);
        assert_eq!(info.mib_write_mask & MIB30_MASK, MIB30_MASK);
        assert_eq!(v2.get_mib(30).unwrap(), 0x5632_0001);
        v2.set_mib(30, 0x5632_0003).unwrap();
        assert_eq!(v2.get_mib(30).unwrap(), 0x5632_0003);
        v2.set_mib(30, 0x5632_0004).unwrap();
        assert_eq!(v2.get_mib(30).unwrap(), 0x5632_0004);
        v2.set_mib(30, 0x5632_0007).unwrap();
        assert_eq!(v2.get_mib(30).unwrap(), 0x5632_0007);
        assert!(v2.set_mib(30, 0xDEAD_0001).is_err());
        assert!(v2.set_mib(30, 0x5632_0008).is_ok());
        assert!(v2.set_mib(30, 0x5632_0010).is_err());
        assert!(v2.set_mib(30, 0).is_ok()); // explicit revoke to v1
        // Blacklist and other MIBs stay denied under v2.
        assert!(v2.get_mib(0).is_err());
        assert!(v2.get_mib(14).is_err());
        assert!(v2.get_mib(23).is_err());
        assert!(v2.get_mib(31).is_err());
        assert!(v2.set_mib(0, 0).is_err());
        // DP_Arena 0x8404_0000..0x8414_0000, 64 B aligned.
        assert!(v2
            .dram_write(WrDramWindow::DpArena, 0, &[0u8; 64])
            .is_ok());
        assert!(v2
            .dram_write(WrDramWindow::DpArena, 0x10_0000 - 64, &[0u8; 64])
            .is_ok());
        assert!(v2
            .dram_write(WrDramWindow::DpArena, 0x10_0000, &[0u8; 64])
            .is_err());
        assert!(v2
            .dram_write(WrDramWindow::DpArena, 8, &[0u8; 64])
            .is_err());
        assert!(v2
            .dram_write(WrDramWindow::DpArena, 0, &[0u8; 32])
            .is_err());
        assert!(v2
            .dram_write(WrDramWindow::DpArena, 0, &[0u8; 4096 + 64])
            .is_err());
    }

    #[test]
    fn device_transport_reopen_errno_policy_and_fd_cache() {
        assert!(should_reopen_ctl_fd(Some(ERRNO_EBADF)));
        assert!(should_reopen_ctl_fd(Some(ERRNO_ENODEV)));
        assert!(!should_reopen_ctl_fd(Some(22))); // EINVAL
        assert!(!should_reopen_ctl_fd(None));

        let tmp = std::env::temp_dir().join(format!("xr-ctl-fd-{}", std::process::id()));
        std::fs::write(&tmp, b"ok").unwrap();
        let mut t = DeviceTransport::new(Some(tmp.to_str().unwrap()), 1);
        let fd1 = t.open_ctl_fd().unwrap();
        let fd2 = t.open_ctl_fd().unwrap();
        assert_eq!(fd1, fd2, "ctl_file fd must be cached across calls");
        let _ = std::fs::remove_file(&tmp);
    }
}
