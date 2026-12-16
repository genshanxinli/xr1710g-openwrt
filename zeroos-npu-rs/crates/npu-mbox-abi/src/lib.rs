#![no_std]
#![forbid(unsafe_code)]

//! Mailbox v1 wire encoder/decoder and 34 SET / 11 GET Wi-Fi + PPE HWNAT
//! dispatch state machine (`#![no_std]`, `#![forbid(unsafe_code)]`).

use npu_abi_spec::ppe::{MboxFuncId, PpeFuncId};
use npu_abi_spec::wifi::{
    NpuOpType, WlanGetCmd, WlanMboxHeader, WlanSetCmd, EAGLE_HIF0_HI, EAGLE_HIF0_LO, EAGLE_HIF1_HI,
    EAGLE_HIF1_LO,
};

/// `MBQ_CTRL3` bitfield layout matching `ClankerNPU/npu_mbox.c` and `airoha_npu.c`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MboxCtrl3(pub u32);

impl MboxCtrl3 {
    pub const WAIT_RSP_BIT: u32 = 1 << 0;
    pub const DONE_BIT: u32 = 1 << 1;
    pub const STATUS_SHIFT: u32 = 2;
    pub const STATUS_MASK: u32 = 0x7 << Self::STATUS_SHIFT;
    pub const STATIC_BUF_BIT: u32 = 1 << 5;
    pub const FUNC_ID_SHIFT: u32 = 11;
    pub const FUNC_ID_MASK: u32 = 0xF << Self::FUNC_ID_SHIFT;

    #[inline]
    pub const fn encode(func_id: MboxFuncId, wait_rsp: bool, static_buf: bool) -> Self {
        let mut v = ((func_id as u32) & 0xF) << Self::FUNC_ID_SHIFT;
        if wait_rsp {
            v |= Self::WAIT_RSP_BIT;
        }
        if static_buf {
            v |= Self::STATIC_BUF_BIT;
        }
        Self(v)
    }

    #[inline]
    pub const fn func_id(self) -> Option<MboxFuncId> {
        MboxFuncId::from_u32((self.0 >> Self::FUNC_ID_SHIFT) & 0xF)
    }

    #[inline]
    pub const fn wait_rsp(self) -> bool {
        (self.0 & Self::WAIT_RSP_BIT) != 0
    }

    #[inline]
    pub const fn is_done(self) -> bool {
        (self.0 & Self::DONE_BIT) != 0
    }

    #[inline]
    pub const fn is_static_buf(self) -> bool {
        (self.0 & Self::STATIC_BUF_BIT) != 0
    }

    #[inline]
    pub const fn status(self) -> u32 {
        (self.0 & Self::STATUS_MASK) >> Self::STATUS_SHIFT
    }

    #[inline]
    pub const fn with_result(self, status: u32, done: bool) -> Self {
        let mut v = (self.0 & !Self::STATUS_MASK) | ((status & 0x7) << Self::STATUS_SHIFT);
        if done {
            v |= Self::DONE_BIT;
        }
        Self(v & 0xFFFF)
    }
}

/// Eagle safety gate operations matching `ClankerNPU/npu_eagle_gate.h`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum EagleGateOp {
    SetPcieAddr = 0,
    SetDesc = 1,
    GetRxDesc = 2,
    TxRingPcie = 3,
    TxBufHw = 4,
    RxTxdoneHw = 5,
}

#[inline]
pub const fn eagle_gate_ring_ok(op: EagleGateOp, ring: u32) -> bool {
    if ring >= 32 {
        return false;
    }
    let mask: u32 = match op {
        EagleGateOp::SetPcieAddr => 0x87E7,
        EagleGateOp::SetDesc => 0x07E7,
        EagleGateOp::GetRxDesc => 0x1FE7,
        EagleGateOp::TxRingPcie => 0x000F,
        EagleGateOp::TxBufHw => 0x1CE7,
        EagleGateOp::RxTxdoneHw => 0x00E1,
    };
    ((mask >> ring) & 1) != 0
}

#[inline]
pub const fn eagle_gate_addr_ok(hif: u8, addr: u32) -> bool {
    let (lo, hi) = match hif {
        0 => (EAGLE_HIF0_LO, EAGLE_HIF0_HI),
        1 => (EAGLE_HIF1_LO, EAGLE_HIF1_HI),
        _ => return false,
    };
    if addr == 0 || (addr & 3) != 0 || addr > 0xFFFF_FFF7 {
        return false;
    }
    addr >= lo && (addr + 8) < hi
}

/// Mirror of `eagle_addr_in_range` in `ClankerNPU/npu_wifi_eagle.c` for DMA base addresses
/// passed by `WaitTxBufSpaceHwBase` and `WaitRxRingForTxdoneHwBase` (host DMA, not HIF MMIO).
pub const fn eagle_dma_addr_in_range(addr: u32) -> bool {
    addr != 0 && (addr & 3) == 0 && addr < 0xC000_0000
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DecodedWifiMsg {
    SetWait { ifindex: u8, cmd: WlanSetCmd, arg0: u32, arg1: u32 },
    GetWait { ifindex: u8, cmd: WlanGetCmd, arg0: u32, arg1: u32 },
    SetNoWait { ifindex: u8 },
    GetNoWait { ifindex: u8 },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MboxError {
    TooShort,
    UnknownOpType(u32),
    InvalidSetCmd(u32),
    InvalidGetCmd(u32),
    InvalidPpeFunc(u32),
    BadRing(u32),
    BadHifAddr(u32),
    NotInitialized,
}

pub fn decode_wifi_v1(words: &[u32]) -> Result<DecodedWifiMsg, MboxError> {
    if words.len() < 2 {
        return Err(MboxError::TooShort);
    }
    let hdr = WlanMboxHeader {
        if_and_type: words[0],
        func_id: words[1],
    };
    let ifindex = hdr.ifindex();
    let arg0 = words.get(2).copied().unwrap_or(0);
    let arg1 = words.get(3).copied().unwrap_or(0);
    let raw_op = (hdr.if_and_type >> 4) & 0xF;
    let op = hdr.op_type().ok_or(MboxError::UnknownOpType(raw_op))?;
    match op {
        NpuOpType::Set => {
            let cmd = WlanSetCmd::from_u32(hdr.func_id)
                .ok_or(MboxError::InvalidSetCmd(hdr.func_id))?;
            Ok(DecodedWifiMsg::SetWait { ifindex, cmd, arg0, arg1 })
        }
        NpuOpType::Get => {
            let cmd = WlanGetCmd::from_u32(hdr.func_id)
                .ok_or(MboxError::InvalidGetCmd(hdr.func_id))?;
            Ok(DecodedWifiMsg::GetWait { ifindex, cmd, arg0, arg1 })
        }
        NpuOpType::SetNoWait => {
            if hdr.func_id != 0 {
                return Err(MboxError::InvalidSetCmd(hdr.func_id));
            }
            Ok(DecodedWifiMsg::SetNoWait { ifindex })
        }
        NpuOpType::GetNoWait => {
            if hdr.func_id != 0 {
                return Err(MboxError::InvalidGetCmd(hdr.func_id));
            }
            Ok(DecodedWifiMsg::GetNoWait { ifindex })
        }
    }
}

pub fn encode_wifi_v1(msg: DecodedWifiMsg) -> [u32; 4] {
    match msg {
        DecodedWifiMsg::SetWait { ifindex, cmd, arg0, arg1 } => {
            let h = WlanMboxHeader::new(ifindex, NpuOpType::Set, cmd as u32);
            [h.if_and_type, h.func_id, arg0, arg1]
        }
        DecodedWifiMsg::GetWait { ifindex, cmd, arg0, arg1 } => {
            let h = WlanMboxHeader::new(ifindex, NpuOpType::Get, cmd as u32);
            [h.if_and_type, h.func_id, arg0, arg1]
        }
        DecodedWifiMsg::SetNoWait { ifindex } => {
            let h = WlanMboxHeader::new(ifindex, NpuOpType::SetNoWait, 0);
            [h.if_and_type, h.func_id, 0, 0]
        }
        DecodedWifiMsg::GetNoWait { ifindex } => {
            let h = WlanMboxHeader::new(ifindex, NpuOpType::GetNoWait, 0);
            [h.if_and_type, h.func_id, 0, 0]
        }
    }
}

pub trait WifiMboxHandler {
    fn on_set(&mut self, ifindex: u8, cmd: WlanSetCmd, words: &mut [u32]) -> Result<u16, MboxError>;
    fn on_get(&mut self, ifindex: u8, cmd: WlanGetCmd, words: &mut [u32]) -> Result<u16, MboxError>;
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MboxState {
    Reset,
    Configuring,
    Ready,
}

pub struct WifiMboxDispatcher {
    state: MboxState,
    set_counts: [u32; 34],
    get_counts: [u32; 11],
    rejected: u32,
}

impl WifiMboxDispatcher {
    pub const fn new() -> Self {
        Self {
            state: MboxState::Reset,
            set_counts: [0; 34],
            get_counts: [0; 11],
            rejected: 0,
        }
    }

    pub const fn state(&self) -> MboxState { self.state }
    pub const fn set_count(&self, cmd: WlanSetCmd) -> u32 { self.set_counts[cmd as usize] }
    pub const fn get_count(&self, cmd: WlanGetCmd) -> u32 { self.get_counts[cmd as usize] }
    pub const fn rejected_count(&self) -> u32 { self.rejected }

    pub fn dispatch<H: WifiMboxHandler>(
        &mut self,
        words: &mut [u32],
        handler: &mut H,
    ) -> Result<u16, MboxError> {
        let decoded = match decode_wifi_v1(words) {
            Ok(d) => d,
            Err(e) => {
                self.rejected = self.rejected.saturating_add(1);
                return Err(e);
            }
        };

        match decoded {
            DecodedWifiMsg::SetWait { ifindex, cmd, arg0, .. } => {
                if let Err(e) = Self::check_set_gates(ifindex, cmd, arg0) {
                    self.rejected = self.rejected.saturating_add(1);
                    return Err(e);
                }
                if self.state == MboxState::Reset {
                    self.state = MboxState::Configuring;
                }
                let rc = match handler.on_set(ifindex, cmd, words) {
                    Ok(v) => v,
                    Err(e) => {
                        self.rejected = self.rejected.saturating_add(1);
                        return Err(e);
                    }
                };
                if let Some(c) = self.set_counts.get_mut(cmd as usize) {
                    *c = c.saturating_add(1);
                }
                if cmd == WlanSetCmd::WaitNpuInitDone && rc != 0 {
                    self.state = MboxState::Ready;
                }
                Ok(rc)
            }
            DecodedWifiMsg::GetWait { ifindex, cmd, .. } => {
                if cmd == WlanGetCmd::WaitRxdescBase
                    && !eagle_gate_ring_ok(EagleGateOp::GetRxDesc, ifindex as u32)
                {
                    self.rejected = self.rejected.saturating_add(1);
                    return Err(MboxError::BadRing(ifindex as u32));
                }
                let rc = match handler.on_get(ifindex, cmd, words) {
                    Ok(v) => v,
                    Err(e) => {
                        self.rejected = self.rejected.saturating_add(1);
                        return Err(e);
                    }
                };
                if let Some(c) = self.get_counts.get_mut(cmd as usize) {
                    *c = c.saturating_add(1);
                }
                Ok(rc)
            }
            DecodedWifiMsg::SetNoWait { .. } | DecodedWifiMsg::GetNoWait { .. } => Ok(0),
        }
    }

    fn check_set_gates(ifindex: u8, cmd: WlanSetCmd, arg0: u32) -> Result<(), MboxError> {
        let ring = ifindex as u32;
        match cmd {
            WlanSetCmd::WaitPcieAddr => {
                if !eagle_gate_ring_ok(EagleGateOp::SetPcieAddr, ring) {
                    return Err(MboxError::BadRing(ring));
                }
                if ring != 15 && !eagle_gate_addr_ok(0, arg0) && !eagle_gate_addr_ok(1, arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
            }
            WlanSetCmd::WaitDesc => {
                if !eagle_gate_ring_ok(EagleGateOp::SetDesc, ring) {
                    return Err(MboxError::BadRing(ring));
                }
            }
            WlanSetCmd::WaitTxRingPcieAddr => {
                if !eagle_gate_ring_ok(EagleGateOp::TxRingPcie, ring) {
                    return Err(MboxError::BadRing(ring));
                }
                if !eagle_gate_addr_ok(0, arg0) && !eagle_gate_addr_ok(1, arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
            }
            WlanSetCmd::WaitTxBufSpaceHwBase => {
                if !eagle_gate_ring_ok(EagleGateOp::TxBufHw, ring) {
                    return Err(MboxError::BadRing(ring));
                }
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
            }
            WlanSetCmd::WaitRxRingForTxdoneHwBase => {
                if !eagle_gate_ring_ok(EagleGateOp::RxTxdoneHw, ring) {
                    return Err(MboxError::BadRing(ring));
                }
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn decode_ppe_v1(words: &[u32]) -> Result<PpeFuncId, MboxError> {
    if words.len() < 2 {
        return Err(MboxError::TooShort);
    }
    if words[0] != NpuOpType::Set as u32 {
        return Err(MboxError::UnknownOpType(words[0]));
    }
    PpeFuncId::from_u32(words[1]).ok_or(MboxError::InvalidPpeFunc(words[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingHandler;
    impl WifiMboxHandler for RecordingHandler {
        fn on_set(&mut self, _ifindex: u8, cmd: WlanSetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
            if words.len() >= 3 {
                words[2] = cmd as u32;
            }
            Ok(1)
        }
        fn on_get(&mut self, _ifindex: u8, cmd: WlanGetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
            if words.len() >= 3 {
                words[2] = 0x1000 + cmd as u32;
            }
            Ok(1)
        }
    }

    #[test]
    fn ctrl3_bitfield_roundtrip() {
        let c = MboxCtrl3::encode(MboxFuncId::Wifi, true, false);
        assert_eq!(c.func_id(), Some(MboxFuncId::Wifi));
        assert!(c.wait_rsp());
        assert!(!c.is_done());
        let done = c.with_result(1, true);
        assert!(done.is_done());
        assert_eq!(done.status(), 1);
    }

    #[test]
    fn dispatch_all_34_set_and_11_get_commands() {
        let mut disp = WifiMboxDispatcher::new();
        let mut h = RecordingHandler;
        assert_eq!(disp.state(), MboxState::Reset);

        for i in 0..34u32 {
            let cmd = WlanSetCmd::from_u32(i).unwrap();
            let arg0 = match cmd {
                WlanSetCmd::WaitPcieAddr | WlanSetCmd::WaitTxRingPcieAddr => 0x2000_0100,
                WlanSetCmd::WaitTxBufSpaceHwBase | WlanSetCmd::WaitRxRingForTxdoneHwBase => {
                    0x441A_0000
                }
                _ => 0,
            };
            let mut buf = encode_wifi_v1(DecodedWifiMsg::SetWait {
                ifindex: 0,
                cmd,
                arg0,
                arg1: 0,
            });
            assert_eq!(disp.dispatch(&mut buf, &mut h), Ok(1));
            assert_eq!(disp.set_count(cmd), 1);
        }
        assert_eq!(disp.state(), MboxState::Ready);

        for i in 0..11u32 {
            let cmd = WlanGetCmd::from_u32(i).unwrap();
            let mut buf = encode_wifi_v1(DecodedWifiMsg::GetWait {
                ifindex: 0,
                cmd,
                arg0: 0,
                arg1: 0,
            });
            assert_eq!(disp.dispatch(&mut buf, &mut h), Ok(1));
            assert_eq!(buf[2], 0x1000 + i);
            assert_eq!(disp.get_count(cmd), 1);
        }
        assert_eq!(disp.rejected_count(), 0);
    }

    #[test]
    fn reject_invalid_opcodes_rings_and_hif_addrs() {
        let mut disp = WifiMboxDispatcher::new();
        let mut h = RecordingHandler;

        let mut bad_set = [(1u32 << 4), 34, 0, 0];
        assert_eq!(disp.dispatch(&mut bad_set, &mut h), Err(MboxError::InvalidSetCmd(34)));

        let mut bad_get = [(3u32 << 4), 11, 0, 0];
        assert_eq!(disp.dispatch(&mut bad_get, &mut h), Err(MboxError::InvalidGetCmd(11)));

        let mut bad_hif = encode_wifi_v1(DecodedWifiMsg::SetWait {
            ifindex: 0,
            cmd: WlanSetCmd::WaitPcieAddr,
            arg0: 0x1FC0_0000,
            arg1: 0,
        });
        assert_eq!(disp.dispatch(&mut bad_hif, &mut h), Err(MboxError::BadHifAddr(0x1FC0_0000)));

        let mut bad_ring = encode_wifi_v1(DecodedWifiMsg::SetWait {
            ifindex: 3,
            cmd: WlanSetCmd::WaitDesc,
            arg0: 0,
            arg1: 0,
        });
        assert_eq!(disp.dispatch(&mut bad_ring, &mut h), Err(MboxError::BadRing(3)));
        assert_eq!(disp.rejected_count(), 4);
    }

    #[test]
    fn ppe_v1_decode() {
        assert_eq!(decode_ppe_v1(&[1, 1]), Ok(PpeFuncId::HwnatInit));
        assert_eq!(decode_ppe_v1(&[1, 3]), Ok(PpeFuncId::Api));
        assert_eq!(decode_ppe_v1(&[2, 1]), Err(MboxError::UnknownOpType(2)));
        assert_eq!(decode_ppe_v1(&[1, 9]), Err(MboxError::InvalidPpeFunc(9)));
    }
}
