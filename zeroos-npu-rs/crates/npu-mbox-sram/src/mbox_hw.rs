//! AN7581 Hardware Mailbox ISR, queue initialization, and host notification.
//! Aligned with `ClankerNPU/npu_mbox.c` and `npu-mbox-abi`.

use npu_abi_spec::ctl::CTL_MBOX_MAX_PAYLOAD;
use npu_abi_spec::ppe::{MboxFuncId, PpeFuncId};
use npu_abi_spec::wifi::{
    WlanGetCmd, WlanSetCmd, WLAN_GET_CMD_COUNT, WLAN_SET_CMD_COUNT,
};
use npu_hal_iface::{regs, CacheOps, CycleCounter, HartInfo, HwMutexOps, MmioOps};
use npu_mbox_abi::{
    decode_ppe_v1, decode_wifi_v1, eagle_dma_addr_range_ok, eagle_gate_addr_ok,
    eagle_gate_ring_ok, DecodedWifiMsg, EagleGateOp, MboxCtrl3, MboxError, MboxState,
    WifiMboxHandler,
};

use crate::ndbg::{NdbgCounter, NdbgSubsys, NdbgWindow};

pub const NPU_MBOX_BASE: u32 = regs::NPU_MBOX_BASE;
pub const NPU_HOST_DRAM_ALIAS_MASK: u32 = 0x3FFF_FFFF;
pub const NPU_HOST_DRAM_ALIAS_BASE: u32 = 0x4000_0000;

/// Convert a host coherent DMA physical address (written to `MBQ_CTRL0` by K2)
/// into the NPU DRAM alias window (`0x4000_0000..0x7FFF_FFFF`), matching
/// `ClankerNPU/npu_wifi.c:67`, `npu_ppe.c:944`, `npu_dba.c:494`, and `hostadpt.rs:58`.
#[inline(always)]
pub const fn host_dma_to_npu_alias(dma_addr: u32) -> u32 {
    (dma_addr & NPU_HOST_DRAM_ALIAS_MASK) | NPU_HOST_DRAM_ALIAS_BASE
}
pub const MBOX_INT_STS: u32 = NPU_MBOX_BASE;
#[inline(always)]
pub const fn mbox_int_mask(n: u32) -> u32 {
    NPU_MBOX_BASE + 0x004 + (n * 4)
}
pub const MBOX_INT_MASK0: u32 = mbox_int_mask(0);
pub const MBQ_NOTIFY: u32 = regs::MBQ_NOTIFY;
pub const MFUNC_NOTIFY: u32 = regs::MFUNC_NOTIFY;
pub const MBOX_NOTIFY_MUTEX_ID: u8 = 30;
pub const MBOX_IRQ_BASE: u32 = 8;
pub const MBOX_MAX_CORES: usize = regs::MAX_CORE_NUM as usize;
pub const MBOX_CB_SLOTS: usize = 8;
pub const MBOX_RAW_SLOTS: usize = 16;
pub const MBOX_NOTIFY_EXT_BIT: u32 = 1 << 10;
pub const MBOX_NOTIFY_TIMEOUT_MS: u32 = 30;
pub const MBOX_MAX_WORDS: usize = CTL_MBOX_MAX_PAYLOAD / 4;
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MboxIsrError {
    InvalidIrqSource(u32),
    CoreMismatch { core: u32, mbox_idx: u32 },
    IntClearFailed { status: u32, mbox_idx: u32 },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MboxNotifyError {
    MutexBusy,
    PrevUnacked(u32),
    Timeout { core_id: u32, func_id: u32 },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MboxIsrOutcome {
    RawStored {
        mbox_idx: u32,
        func_idx: u32,
        base_ptr: u32,
        max_cnt: u16,
    },
    RepliedBlocking {
        mbox_idx: u32,
        func_idx: u32,
        status: u32,
        ctrl3: u32,
    },
    NotifiedHost {
        mbox_idx: u32,
        func_idx: u32,
        status: u32,
        notify_rc: Result<u32, MboxNotifyError>,
    },
}

/// Callback interface for non-Wi-Fi/PPE mailbox slots (`Tunnel`, `Dba`, `Tr471`, `FasttabOperator`).
pub trait MboxAuxHandler {
    fn on_ppe(&mut self, func: PpeFuncId, words: &mut [u32]) -> Result<u16, MboxError> {
        let _ = (func, words);
        Ok(0)
    }

    fn on_aux(
        &mut self,
        mbox_idx: u32,
        func_idx: u32,
        base_ptr: u32,
        max_cnt: u32,
        words: &mut [u32],
    ) -> u32 {
        let _ = (mbox_idx, func_idx, base_ptr, max_cnt, words);
        0
    }
}

pub struct NoopAuxHandler;
impl MboxAuxHandler for NoopAuxHandler {}

/// Panic-free Wi-Fi v1 mailbox dispatcher mirroring `npu_mbox_abi::WifiHwDispatcher`
/// (`decode_wifi_v1` + Eagle safety gates + `MboxState`), using `.get()`/`.get_mut()`
/// so zero `panic_bounds_check` symbols are emitted on RV32IMC even with `lto=false`.
pub struct WifiHwDispatcher {
    state: MboxState,
    set_counts: [u32; WLAN_SET_CMD_COUNT],
    get_counts: [u32; WLAN_GET_CMD_COUNT],
    rejected: u32,
}

impl Default for WifiHwDispatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl WifiHwDispatcher {
    pub const fn new() -> Self {
        Self {
            state: MboxState::Reset,
            set_counts: [0; WLAN_SET_CMD_COUNT],
            get_counts: [0; WLAN_GET_CMD_COUNT],
            rejected: 0,
        }
    }

    pub const fn state(&self) -> MboxState { self.state }
    pub const fn rejected_count(&self) -> u32 { self.rejected }

    pub fn set_count(&self, cmd: WlanSetCmd) -> u32 {
        self.set_counts.get(cmd as usize).copied().unwrap_or(0)
    }

    pub fn get_count(&self, cmd: WlanGetCmd) -> u32 {
        self.get_counts.get(cmd as usize).copied().unwrap_or(0)
    }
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
                if let Some(slot) = self.set_counts.get_mut(cmd as usize) {
                    *slot = slot.saturating_add(1);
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
                if let Some(slot) = self.get_counts.get_mut(cmd as usize) {
                    *slot = slot.saturating_add(1);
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
                let span = match ring {
                    0 | 5 | 10 | 11 | 12 => 512 * 256,
                    1 | 2 | 6 | 7 => 1024 * 256,
                    _ => 4,
                };
                if !eagle_dma_addr_range_ok(arg0, span) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
            }
            WlanSetCmd::WaitRxRingForTxdoneHwBase => {
                if !eagle_gate_ring_ok(EagleGateOp::RxTxdoneHw, ring) {
                    return Err(MboxError::BadRing(ring));
                }
                if !eagle_dma_addr_range_ok(arg0, 512 * 16) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
            }
            _ => {}
        }
        Ok(())
    }
}
const _: () = {
    assert!(MBOX_INT_STS == 0x1EC0_C000);
    assert!(MBOX_INT_MASK0 == 0x1EC0_C004);
    assert!(mbox_int_mask(1) == 0x1EC0_C008);
    assert!(mbox_int_mask(8) == 0x1EC0_C024);
    assert!(regs::mbq_ctrl0(0) == 0x1EC0_C030);
    assert!(regs::mbq_ctrl3(0) == 0x1EC0_C03C);
    assert!(regs::mbq_ctrl0(MBQ_NOTIFY) == 0x1EC0_C0B0);
    assert!(regs::mbq_ctrl3(MBQ_NOTIFY) == 0x1EC0_C0BC);
    assert!(MFUNC_NOTIFY == 2);
};

/// Hardware mailbox controller state (`mbox_dispatch` raw slots + Wi-Fi ABI dispatcher).
pub struct MboxHw {
    raw_data: [[u32; MBOX_RAW_SLOTS]; MBOX_MAX_CORES],
    raw_cnt: [[u16; MBOX_RAW_SLOTS]; MBOX_MAX_CORES],
    wifi_dispatcher: WifiHwDispatcher,
    isr_count: u32,
    error_count: u32,
}

impl Default for MboxHw {
    fn default() -> Self {
        Self::new()
    }
}

impl MboxHw {
    pub const fn new() -> Self {
        Self {
            raw_data: [[0; MBOX_RAW_SLOTS]; MBOX_MAX_CORES],
            raw_cnt: [[0; MBOX_RAW_SLOTS]; MBOX_MAX_CORES],
            wifi_dispatcher: WifiHwDispatcher::new(),
            isr_count: 0,
            error_count: 0,
        }
    }

    #[inline(always)]
    pub const fn wifi_dispatcher(&self) -> &WifiHwDispatcher {
        &self.wifi_dispatcher
    }

    #[inline(always)]
    pub const fn isr_count(&self) -> u32 {
        self.isr_count
    }

    #[inline(always)]
    pub const fn error_count(&self) -> u32 {
        self.error_count
    }

    pub fn raw_slot(&self, core: usize, func_idx: usize) -> Option<(u32, u16)> {
        let data = *self.raw_data.get(core)?.get(func_idx)?;
        let cnt = *self.raw_cnt.get(core)?.get(func_idx)?;
        Some((data, cnt))
    }
    /// Zero hardware queue registers `MBQ_CTRL0..3(q)` for `q <= MBQ_NOTIFY`.
    pub fn init_queue<H: MmioOps + CacheOps>(&self, hal: &H, q: u32) -> bool {
        if q > MBQ_NOTIFY {
            return false;
        }
        hal.write32(regs::mbq_ctrl0(q), 0);
        hal.write32(regs::mbq_ctrl1(q), 0);
        hal.write32(regs::mbq_ctrl2(q), 0);
        hal.write32(regs::mbq_ctrl3(q), 0);
        hal.wmb();
        true
    }

    /// Initialize mailbox routing masks and hardware queues (`npu_mbox.c:102-124`).
    pub fn init<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        let mut i = 0u32;
        while (i as usize) < MBOX_MAX_CORES {
            hal.write32(mbox_int_mask(i + 1), 1u32 << i);
            let _ = self.init_queue(hal, i);
            i += 1;
        }
        hal.write32(MBOX_INT_MASK0, 1u32 << MBQ_NOTIFY);
        let _ = self.init_queue(hal, MBQ_NOTIFY);
        self.raw_data = [[0; MBOX_RAW_SLOTS]; MBOX_MAX_CORES];
        self.raw_cnt = [[0; MBOX_RAW_SLOTS]; MBOX_MAX_CORES];
        self.wifi_dispatcher = WifiHwDispatcher::new();
        self.isr_count = 0;
        self.error_count = 0;
        hal.fence_rw();
    }
    fn read_payload_words<H: MmioOps + CacheOps>(
        hal: &H,
        base_ptr: u32,
        max_cnt: u32,
        buf: &mut [u32; MBOX_MAX_WORDS],
    ) -> Result<usize, MboxError> {
        if base_ptr == 0 || (base_ptr & 3) != 0 || max_cnt == 0 {
            return Err(MboxError::BadHifAddr(base_ptr));
        }
        // Round up to cover non-4-byte-aligned mailbox payloads (e.g. 8B header + 2B data).
        let mut count = (max_cnt.saturating_add(3) >> 2) as usize;
        if count > MBOX_MAX_WORDS {
            count = MBOX_MAX_WORDS;
        }
        let Some(byte_len) = (count as u32).checked_mul(4) else {
            return Err(MboxError::BadHifAddr(base_ptr));
        };
        if !eagle_dma_addr_range_ok(base_ptr, byte_len) {
            return Err(MboxError::BadHifAddr(base_ptr));
        }
        let alias_base = host_dma_to_npu_alias(base_ptr);
        hal.rmb();
        let mut i = 0usize;
        while i < count {
            let Some(addr) = alias_base.checked_add((i as u32) << 2) else {
                return Err(MboxError::BadHifAddr(base_ptr));
            };
            if let Some(slot) = buf.get_mut(i) {
                *slot = hal.read32(addr);
            }
            i += 1;
        }
        Ok(count)
    }

    fn write_modified_payload_words<H: MmioOps + CacheOps>(
        hal: &H,
        base_ptr: u32,
        orig: &[u32],
        updated: &[u32],
    ) -> Result<(), MboxError> {
        if updated.is_empty() {
            return Ok(());
        }
        if base_ptr == 0 || (base_ptr & 3) != 0 {
            return Err(MboxError::BadHifAddr(base_ptr));
        }
        let Some(words_u32) = u32::try_from(updated.len()).ok() else {
            return Err(MboxError::BadHifAddr(base_ptr));
        };
        let Some(byte_len) = words_u32.checked_mul(4) else {
            return Err(MboxError::BadHifAddr(base_ptr));
        };
        if !eagle_dma_addr_range_ok(base_ptr, byte_len) {
            return Err(MboxError::BadHifAddr(base_ptr));
        }
        let alias_base = host_dma_to_npu_alias(base_ptr);
        let mut wrote_any = false;
        let mut i = 0usize;
        while i < updated.len() {
            let Some(addr) = alias_base.checked_add((i as u32) << 2) else {
                return Err(MboxError::BadHifAddr(base_ptr));
            };
            if let (Some(&old_w), Some(&new_w)) = (orig.get(i), updated.get(i)) {
                if new_w != old_w {
                    hal.write32(addr, new_w);
                    wrote_any = true;
                }
            }
            i += 1;
        }
        if wrote_any {
            hal.wmb();
        }
        Ok(())
    }
    /// Hardware mailbox ISR (`ClankerNPU/npu_mbox.c:30-100`).
    ///
    /// Reads `MBQ_CTRL0/1/3(mbox_idx)`, clears `MBOX_INT_STS` (W1C) and verifies
    /// clear, handles raw/static buffer storage (`STATIC_BUF_BIT`) or routes
    /// payload words to `npu-mbox-abi` (`WifiHwDispatcher` / `decode_ppe_v1`)
    /// and aux handlers, writes back response words, sets `DONE_BIT`/`STATUS`
    /// (blocking) or calls `mbox_notify_host` (non-blocking).
    #[allow(clippy::too_many_arguments)]
    pub fn mbox_isr<H, W, A>(
        &mut self,
        hal: &H,
        src: u32,
        wifi_handler: &mut W,
        aux_handler: &mut A,
        ndbg: Option<&NdbgWindow>,
    ) -> Result<MboxIsrOutcome, MboxIsrError>
    where
        H: MmioOps + CacheOps + CycleCounter + HartInfo + HwMutexOps,
        W: WifiMboxHandler,
        A: MboxAuxHandler,
    {
        if src < MBOX_IRQ_BASE {
            self.error_count = self.error_count.wrapping_add(1);
            if let Some(dbg) = ndbg {
                dbg.inc_counter(hal, NdbgCounter::MboxErrs);
            }
            return Err(MboxIsrError::InvalidIrqSource(src));
        }
        let mbox_idx = (src - MBOX_IRQ_BASE) & 0xFF;
        let core = hal.hart_id() as u32;
        if mbox_idx != core || (mbox_idx as usize) >= MBOX_MAX_CORES {
            self.error_count = self.error_count.wrapping_add(1);
            if let Some(dbg) = ndbg {
                dbg.inc_counter(hal, NdbgCounter::MboxErrs);
            }
            return Err(MboxIsrError::CoreMismatch { core, mbox_idx });
        }

        // Write-1-to-clear interrupt status with fence and bounded verification (`npu_mbox.c:43-50`).
        // Fence drains the posted MMIO store before reading back MBOX_INT_STS under AXI load.
        let bit = 1u32 << mbox_idx;
        let mut sts_after = bit;
        let mut tries = 0u32;
        while tries < 4 {
            hal.write32(MBOX_INT_STS, bit);
            hal.fence_rw();
            sts_after = hal.read32(MBOX_INT_STS);
            if ((sts_after >> mbox_idx) & 1) == 0 {
                break;
            }
            tries += 1;
        }
        if ((sts_after >> mbox_idx) & 1) != 0 {
            self.error_count = self.error_count.wrapping_add(1);
            if let Some(dbg) = ndbg {
                dbg.inc_counter(hal, NdbgCounter::MboxErrs);
            }
            return Err(MboxIsrError::IntClearFailed {
                status: sts_after,
                mbox_idx,
            });
        }
        let base_ptr = hal.read32(regs::mbq_ctrl0(mbox_idx));
        let max_cnt = hal.read32(regs::mbq_ctrl1(mbox_idx)) & 0xFFFF;
        let mut rptr = hal.read32(regs::mbq_ctrl3(mbox_idx)) & 0xFFFF;

        // Non-blocking early response status mark (`npu_mbox.c:58-61`).
        if (rptr & MboxCtrl3::WAIT_RSP_BIT) == 0 {
            rptr = ((rptr & 0xFF00) | (rptr & 0xE1) | 0x6) & 0xFFFF;
            hal.write32(regs::mbq_ctrl3(mbox_idx), rptr);
        }

        let func_idx = (rptr >> MboxCtrl3::FUNC_ID_SHIFT) & 0xF;
        self.isr_count = self.isr_count.wrapping_add(1);

        // Raw / static buffer path (`npu_mbox.c:65-71`).
        if (rptr & MboxCtrl3::STATIC_BUF_BIT) != 0 {
            if let Some(row) = self.raw_data.get_mut(mbox_idx as usize) {
                if let Some(slot) = row.get_mut(func_idx as usize) {
                    *slot = base_ptr;
                }
            }
            if let Some(row) = self.raw_cnt.get_mut(mbox_idx as usize) {
                if let Some(slot) = row.get_mut(func_idx as usize) {
                    *slot = max_cnt as u16;
                }
            }
            return Ok(MboxIsrOutcome::RawStored {
                mbox_idx,
                func_idx,
                base_ptr,
                max_cnt: max_cnt as u16,
            });
        }
        // Callback / ABI dispatch path (`npu_mbox.c:72-99`).
        let ret: u32 = if (func_idx as usize) < MBOX_CB_SLOTS {
            let mut payload = [0u32; MBOX_MAX_WORDS];
            match Self::read_payload_words(hal, base_ptr, max_cnt, &mut payload) {
                Ok(nwords) => {
                    let orig_payload = payload;
                    let slice = payload.get_mut(..nwords).unwrap_or(&mut []);
                    let rc: u32 = match MboxFuncId::from_u32(func_idx) {
                        Some(MboxFuncId::Wifi) => {
                            match self.wifi_dispatcher.dispatch(slice, wifi_handler) {
                                Ok(v) => (v as u32) & 0x7,
                                Err(_) => {
                                    self.error_count = self.error_count.wrapping_add(1);
                                    if let Some(dbg) = ndbg {
                                        dbg.inc_counter(hal, NdbgCounter::MboxErrs);
                                    }
                                    0
                                }
                            }
                        }
                        Some(MboxFuncId::PpeHwnat) => match decode_ppe_v1(slice) {
                            Ok(ppe_fn) => match aux_handler.on_ppe(ppe_fn, slice) {
                                Ok(v) => (v as u32) & 0x7,
                                Err(_) => {
                                    self.error_count = self.error_count.wrapping_add(1);
                                    if let Some(dbg) = ndbg {
                                        dbg.inc_counter(hal, NdbgCounter::MboxErrs);
                                    }
                                    0
                                }
                            },
                            Err(_) => {
                                self.error_count = self.error_count.wrapping_add(1);
                                if let Some(dbg) = ndbg {
                                    dbg.inc_counter(hal, NdbgCounter::MboxErrs);
                                }
                                0
                            }
                        },
                        _ => aux_handler.on_aux(mbox_idx, func_idx, base_ptr, max_cnt, slice) & 0x7,
                    };
                    let orig_slice = orig_payload.get(..nwords).unwrap_or(&[]);
                    if Self::write_modified_payload_words(hal, base_ptr, orig_slice, slice).is_err()
                    {
                        self.error_count = self.error_count.wrapping_add(1);
                        if let Some(dbg) = ndbg {
                            dbg.inc_counter(hal, NdbgCounter::MboxErrs);
                        }
                        0
                    } else {
                        rc
                    }
                }
                Err(_) => {
                    self.error_count = self.error_count.wrapping_add(1);
                    if let Some(dbg) = ndbg {
                        dbg.inc_counter(hal, NdbgCounter::MboxErrs);
                    }
                    0
                }
            }
        } else {
            // 4-bit function IDs >= 8 exceed the 8-entry callback table (`npu_mbox.c:83-87`).
            1
        };
        rptr = MboxCtrl3(rptr).with_result(ret, false).0;

        if let Some(dbg) = ndbg {
            let _ = dbg.record_mail(hal, core as u8, func_idx, base_ptr, ret);
            let _ = dbg.trace(
                hal,
                core as u8,
                NdbgSubsys::Mbox,
                (mbox_idx << 8) | func_idx,
                base_ptr,
                ret,
                hal.mcycle(),
            );
        }

        // Blocking: set DONE_BIT in MBQ_CTRL3; else notify host via Queue 8 (`npu_mbox.c:94-98`).
        if (rptr & MboxCtrl3::WAIT_RSP_BIT) != 0 {
            let final_ctrl3 = (rptr | MboxCtrl3::DONE_BIT) & 0xFFFF;
            hal.write32(regs::mbq_ctrl3(mbox_idx), final_ctrl3);
            hal.wmb();
            Ok(MboxIsrOutcome::RepliedBlocking {
                mbox_idx,
                func_idx,
                status: ret,
                ctrl3: final_ctrl3,
            })
        } else {
            let notify_rc = Self::mbox_notify_host(hal, core, func_idx, ret);
            Ok(MboxIsrOutcome::NotifiedHost {
                mbox_idx,
                func_idx,
                status: ret,
                notify_rc,
            })
        }
    }
    /// Non-blocking Q8 extended notification (`npu_mbox.c:164-190`, Level 1).
    /// Sets `MBOX_NOTIFY_EXT_BIT` (bit 10) in `MBQ_CTRL3(8)`.
    pub fn mbox_notify_try<H: MmioOps + CacheOps + HwMutexOps>(
        hal: &H,
        ctrl0: u32,
        func_id: u32,
        len: u32,
    ) -> Result<(), MboxNotifyError> {
        // Single-producer Hart 0 path: do NOT take HW mutex 30 (Hart 0 shares
        // AN7581 HW_MUTEX Port 0 with Hart 4 -> bus deadlock erratum).  Host
        // acknowledgment is serialized by the MBQ_NOTIFY DONE/PrevUnacked check.
        let _ = MBOX_NOTIFY_MUTEX_ID;
        let sts = hal.read32(regs::mbq_ctrl3(MBQ_NOTIFY)) & 0xFFFF;
        if sts != 0 && (sts & MboxCtrl3::DONE_BIT) == 0 {
            return Err(MboxNotifyError::PrevUnacked(sts));
        }

        let ctrl3 = ((func_id & 0xF) << MboxCtrl3::FUNC_ID_SHIFT) | MBOX_NOTIFY_EXT_BIT;
        hal.write32(regs::mbq_ctrl0(MBQ_NOTIFY), ctrl0);
        hal.write32(regs::mbq_ctrl1(MBQ_NOTIFY), len & 0xFFFF);
        hal.write32(regs::mbq_ctrl3(MBQ_NOTIFY), ctrl3);
        hal.fence_rw();
        let next_db = hal.read32(regs::mbq_ctrl2(MBQ_NOTIFY)).wrapping_add(1);
        hal.write32(regs::mbq_ctrl2(MBQ_NOTIFY), next_db);
        hal.fence_rw();
        Ok(())
    }

    /// Convenience Level-1 extended notification bound to `MFUNC_NOTIFY` (`2`).
    #[inline(always)]
    pub fn mbox_notify_try_mfunc<H: MmioOps + CacheOps + HwMutexOps>(
        hal: &H,
        ctrl0: u32,
        len: u32,
    ) -> Result<(), MboxNotifyError> {
        Self::mbox_notify_try(hal, ctrl0, MFUNC_NOTIFY, len)
    }

    fn delay_1ms_bounded<H: CycleCounter>(hal: &H, max_spins: u32) {
        let target_cycles = hal.cpu_clock_mhz().saturating_mul(1000);
        let start = hal.mcycle();
        let mut spins = 0u32;
        while spins < max_spins {
            if hal.mcycle().wrapping_sub(start) >= target_cycles {
                break;
            }
            core::hint::spin_loop();
            spins += 1;
        }
    }
    /// Blocking Q8 notification to host (`npu_mbox.c:193-218`, Level 2) with timeout protection.
    pub fn mbox_notify_host_with_timeout<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        hal: &H,
        core_id: u32,
        func_id: u32,
        len: u32,
        timeout_ms: u32,
        max_spins_per_ms: u32,
    ) -> Result<u32, MboxNotifyError> {
        // Single-producer Hart 0 path: avoid HW mutex 30 (Port-0 alias with Hart 4).
        let _ = MBOX_NOTIFY_MUTEX_ID;
        hal.write32(regs::mbq_ctrl0(MBQ_NOTIFY), core_id & 0xF);
        hal.write32(regs::mbq_ctrl1(MBQ_NOTIFY), len & 0xFFFF);
        hal.write32(
            regs::mbq_ctrl3(MBQ_NOTIFY),
            (func_id & 0xF) << MboxCtrl3::FUNC_ID_SHIFT,
        );
        hal.fence_rw();
        let next_db = hal.read32(regs::mbq_ctrl2(MBQ_NOTIFY)).wrapping_add(1);
        hal.write32(regs::mbq_ctrl2(MBQ_NOTIFY), next_db);
        hal.fence_rw();

        let mut sts = hal.read32(regs::mbq_ctrl3(MBQ_NOTIFY)) & 0xFFFF;
        let mut remaining = timeout_ms;
        while (sts & MboxCtrl3::DONE_BIT) == 0 && remaining > 0 {
            remaining -= 1;
            Self::delay_1ms_bounded(hal, max_spins_per_ms);
            sts = hal.read32(regs::mbq_ctrl3(MBQ_NOTIFY)) & 0xFFFF;
        }

        if (sts & MboxCtrl3::DONE_BIT) != 0 {
            Ok((sts & MboxCtrl3::STATUS_MASK) >> MboxCtrl3::STATUS_SHIFT)
        } else {
            Err(MboxNotifyError::Timeout { core_id, func_id })
        }
    }

    /// Blocking Q8 notification using default 30 ms timeout (`npu_mbox.c:195`).
    #[inline(always)]
    pub fn mbox_notify_host<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        hal: &H,
        core_id: u32,
        func_id: u32,
        len: u32,
    ) -> Result<u32, MboxNotifyError> {
        Self::mbox_notify_host_with_timeout(
            hal,
            core_id,
            func_id,
            len,
            MBOX_NOTIFY_TIMEOUT_MS,
            100_000,
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::{Cell, RefCell};
    use npu_abi_spec::wifi::{WlanGetCmd, WlanSetCmd};
    use npu_hal_iface::HwMutexGuard;
    use npu_mbox_abi::{encode_wifi_v1, DecodedWifiMsg};

    const TEST_HOST_DMA_BASE: u32 = 0x8500_0000;
    const TEST_HOST_DMA_UNCACHED: u32 = 0x4500_0000;
    const TEST_BUF_BASE: u32 = 0x4500_0000;
    const TEST_BUF_WORDS: usize = 64;

    struct MockGuard<'a> {
        id: u8,
        locked: &'a Cell<u32>,
    }
    impl<'a> HwMutexGuard for MockGuard<'a> {
        fn mutex_id(&self) -> u8 { self.id }
    }
    impl<'a> Drop for MockGuard<'a> {
        fn drop(&mut self) {
            self.locked.set(self.locked.get() & !(1u32 << self.id));
        }
    }

    struct MockMboxHal {
        hart: u8,
        int_sts: Cell<u32>,
        sticky_int_sts: Cell<bool>,
        int_masks: RefCell<[u32; 9]>,
        mbq: RefCell<[[u32; 4]; 9]>,
        dma_buf: RefCell<[u32; TEST_BUF_WORDS]>,
        ndbg_mem: RefCell<[u32; crate::ndbg::NDBG_WORDS]>,
        mutex_mask: Cell<u32>,
        cycles: Cell<u32>,
        auto_ack_q8: Cell<Option<u32>>,
    }
    impl MockMboxHal {
        fn new(hart: u8) -> Self {
            Self {
                hart,
                int_sts: Cell::new(0),
                sticky_int_sts: Cell::new(false),
                int_masks: RefCell::new([0; 9]),
                mbq: RefCell::new([[0; 4]; 9]),
                dma_buf: RefCell::new([0; TEST_BUF_WORDS]),
                ndbg_mem: RefCell::new([0; crate::ndbg::NDBG_WORDS]),
                mutex_mask: Cell::new(0),
                cycles: Cell::new(100),
                auto_ack_q8: Cell::new(None),
            }
        }
        fn set_buf_words(&self, words: &[u32]) {
            let mut b = self.dma_buf.borrow_mut();
            for (i, &w) in words.iter().enumerate() {
                b[i] = w;
            }
        }
        fn get_buf_word(&self, idx: usize) -> u32 {
            self.dma_buf.borrow()[idx]
        }
    }

    impl MmioOps for MockMboxHal {
        fn read32(&self, addr: u32) -> u32 {
            if addr == MBOX_INT_STS {
                return self.int_sts.get();
            }
            if addr >= MBOX_INT_MASK0 && addr <= mbox_int_mask(8) {
                return self.int_masks.borrow()[((addr - MBOX_INT_MASK0) / 4) as usize];
            }
            if addr >= regs::mbq_ctrl0(0) && addr <= regs::mbq_ctrl3(MBQ_NOTIFY) {
                let off = addr - regs::mbq_ctrl0(0);
                return self.mbq.borrow()[(off / 0x10) as usize][((off % 0x10) / 4) as usize];
            }
            if addr >= TEST_BUF_BASE && addr < TEST_BUF_BASE + (TEST_BUF_WORDS as u32 * 4) {
                return self.dma_buf.borrow()[((addr - TEST_BUF_BASE) / 4) as usize];
            }
            if addr >= crate::ndbg::NDBG_BASE_FIXED
                && addr < crate::ndbg::NDBG_BASE_FIXED + crate::ndbg::NDBG_WINDOW_SIZE
            {
                return self.ndbg_mem.borrow()[((addr - crate::ndbg::NDBG_BASE_FIXED) / 4) as usize];
            }
            0
        }
        fn write32(&self, addr: u32, val: u32) {
            if addr == MBOX_INT_STS {
                if !self.sticky_int_sts.get() {
                    self.int_sts.set(self.int_sts.get() & !val);
                }
                return;
            }
            if addr >= MBOX_INT_MASK0 && addr <= mbox_int_mask(8) {
                self.int_masks.borrow_mut()[((addr - MBOX_INT_MASK0) / 4) as usize] = val;
                return;
            }
            if addr >= regs::mbq_ctrl0(0) && addr <= regs::mbq_ctrl3(MBQ_NOTIFY) {
                let off = addr - regs::mbq_ctrl0(0);
                let q = (off / 0x10) as usize;
                let reg = ((off % 0x10) / 4) as usize;
                self.mbq.borrow_mut()[q][reg] = val;
                if q == MBQ_NOTIFY as usize && reg == 2 {
                    if let Some(status) = self.auto_ack_q8.get() {
                        let cur = self.mbq.borrow()[q][3];
                        self.mbq.borrow_mut()[q][3] =
                            MboxCtrl3(cur).with_result(status, true).0;
                    }
                }
                return;
            }
            if addr >= TEST_BUF_BASE && addr < TEST_BUF_BASE + (TEST_BUF_WORDS as u32 * 4) {
                self.dma_buf.borrow_mut()[((addr - TEST_BUF_BASE) / 4) as usize] = val;
                return;
            }
            if addr >= crate::ndbg::NDBG_BASE_FIXED
                && addr < crate::ndbg::NDBG_BASE_FIXED + crate::ndbg::NDBG_WINDOW_SIZE
            {
                self.ndbg_mem.borrow_mut()[((addr - crate::ndbg::NDBG_BASE_FIXED) / 4) as usize] =
                    val;
            }
        }
    }
    impl CacheOps for MockMboxHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }
    impl CycleCounter for MockMboxHal {
        fn mcycle(&self) -> u32 {
            let next = self.cycles.get().wrapping_add(1000);
            self.cycles.set(next);
            next
        }
        fn cpu_clock_mhz(&self) -> u32 { 1 }
    }
    impl HartInfo for MockMboxHal {
        fn hart_id(&self) -> u8 { self.hart }
    }
    impl HwMutexOps for MockMboxHal {
        type Guard<'a> = MockGuard<'a>;
        fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
            if id >= 32 || id == MBOX_NOTIFY_MUTEX_ID {
                return None;
            }
            let bit = 1u32 << id;
            if (self.mutex_mask.get() & bit) != 0 {
                return None;
            }
            self.mutex_mask.set(self.mutex_mask.get() | bit);
            Some(MockGuard { id, locked: &self.mutex_mask })
        }
        fn lock(&self, id: u8) -> Self::Guard<'_> {
            assert!(
                id < 32 && id != MBOX_NOTIFY_MUTEX_ID,
                "MockMboxHal: invalid or banned HW_MUTEX id {id}"
            );
            self.try_lock(id).expect("MockMboxHal: HW_MUTEX already held")
        }
    }

    struct EchoWifiHandler;
    impl WifiMboxHandler for EchoWifiHandler {
        fn on_set(&mut self, _ifindex: u8, cmd: WlanSetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
            if words.len() >= 4 {
                words[3] = 0xA000_0000 | (cmd as u32);
            }
            Ok(1)
        }
        fn on_get(&mut self, _ifindex: u8, cmd: WlanGetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
            if words.len() >= 3 {
                words[2] = 0xB000_0000 | (cmd as u32);
            }
            Ok(2)
        }
    }
    #[test]
    fn mbox_init_and_full_duplex_wifi_blocking_loopback() {
        let hal = MockMboxHal::new(0);
        let ndbg = NdbgWindow::new();
        ndbg.init(&hal, b"v2");
        ndbg.set_trace_mask(&hal, NdbgSubsys::Mbox.mask_bit());

        let mut hw = MboxHw::new();
        hw.init(&hal);
        assert_eq!(hal.read32(MBOX_INT_MASK0), 256);
        for i in 0..8u32 {
            assert_eq!(hal.read32(mbox_int_mask(i + 1)), 1u32 << i);
        }

        // Host sends Wi-Fi SET WaitPcieAddr (blocking, WAIT_RSP_BIT=1)
        let req = encode_wifi_v1(DecodedWifiMsg::SetWait {
            ifindex: 0,
            cmd: WlanSetCmd::WaitPcieAddr,
            arg0: 0x2000_0100,
            arg1: 0,
        });
        assert_eq!(host_dma_to_npu_alias(TEST_HOST_DMA_BASE), TEST_BUF_BASE);
        assert_eq!(host_dma_to_npu_alias(TEST_HOST_DMA_UNCACHED), TEST_BUF_BASE);
        assert_eq!(host_dma_to_npu_alias(TEST_BUF_BASE), TEST_BUF_BASE);
        hal.set_buf_words(&req);
        hal.int_sts.set(1 << 0);
        hal.write32(regs::mbq_ctrl0(0), TEST_HOST_DMA_BASE);
        hal.write32(regs::mbq_ctrl1(0), 16);
        hal.write32(regs::mbq_ctrl3(0), MboxCtrl3::encode(MboxFuncId::Wifi, true, false).0);

        let mut wifi = EchoWifiHandler;
        let mut aux = NoopAuxHandler;
        let out = hw.mbox_isr(&hal, MBOX_IRQ_BASE, &mut wifi, &mut aux, Some(&ndbg)).unwrap();
        match out {
            MboxIsrOutcome::RepliedBlocking { mbox_idx, func_idx, status, ctrl3 } => {
                assert_eq!(mbox_idx, 0);
                assert_eq!(func_idx, MboxFuncId::Wifi as u32);
                assert_eq!(status, 1);
                assert!(MboxCtrl3(ctrl3).is_done());
                assert_eq!(MboxCtrl3(ctrl3).status(), 1);
            }
            _ => panic!("expected RepliedBlocking"),
        }
        assert_eq!(hal.read32(MBOX_INT_STS), 0);
        assert_eq!(hal.get_buf_word(3), 0xA000_0000);
        assert_eq!(hw.wifi_dispatcher().set_count(WlanSetCmd::WaitPcieAddr), 1);
        assert_eq!(ndbg.read_hart(&hal, 0).unwrap().mails, 1);
    }
    #[test]
    fn mbox_isr_raw_static_buf_and_nonblocking_notify() {
        let hal = MockMboxHal::new(0);
        let mut hw = MboxHw::new();
        hw.init(&hal);
        let mut wifi = EchoWifiHandler;
        let mut aux = NoopAuxHandler;

        // Raw static buffer path (STATIC_BUF_BIT = 0x20)
        hal.int_sts.set(1 << 0);
        hal.write32(regs::mbq_ctrl0(0), 0x3E80_1000);
        hal.write32(regs::mbq_ctrl1(0), 128);
        hal.write32(regs::mbq_ctrl3(0), MboxCtrl3::encode(MboxFuncId::Tunnel, false, true).0);
        let out = hw.mbox_isr(&hal, MBOX_IRQ_BASE, &mut wifi, &mut aux, None).unwrap();
        assert_eq!(
            out,
            MboxIsrOutcome::RawStored {
                mbox_idx: 0,
                func_idx: MboxFuncId::Tunnel as u32,
                base_ptr: 0x3E80_1000,
                max_cnt: 128,
            }
        );
        assert_eq!(hw.raw_slot(0, MboxFuncId::Tunnel as usize), Some((0x3E80_1000, 128)));

        // Non-blocking Wi-Fi GET -> triggers Q8 mbox_notify_host
        let req = encode_wifi_v1(DecodedWifiMsg::GetWait {
            ifindex: 0,
            cmd: WlanGetCmd::WaitNpuVersion,
            arg0: 0,
            arg1: 0,
        });
        hal.set_buf_words(&req);
        hal.int_sts.set(1 << 0);
        hal.auto_ack_q8.set(Some(5));
        hal.write32(regs::mbq_ctrl0(0), TEST_HOST_DMA_UNCACHED);
        hal.write32(regs::mbq_ctrl1(0), 16);
        hal.write32(regs::mbq_ctrl3(0), MboxCtrl3::encode(MboxFuncId::Wifi, false, false).0);
        let out2 = hw.mbox_isr(&hal, MBOX_IRQ_BASE, &mut wifi, &mut aux, None).unwrap();
        assert_eq!(
            out2,
            MboxIsrOutcome::NotifiedHost {
                mbox_idx: 0,
                func_idx: MboxFuncId::Wifi as u32,
                status: 2,
                notify_rc: Ok(5),
            }
        );
        assert_eq!(hal.get_buf_word(2), 0xB000_0000 | (WlanGetCmd::WaitNpuVersion as u32));
    }
    #[test]
    fn mbox_notify_levels_timeout_and_isr_errors() {
        let hal = MockMboxHal::new(2);
        let mut hw = MboxHw::new();
        hw.init(&hal);

        // Level 1: mbox_notify_try_mfunc (MFUNC_NOTIFY = 2, bit 10 set)
        assert_eq!(MboxHw::mbox_notify_try_mfunc(&hal, 0xCAFE_0001, 64), Ok(()));
        let q8_ctrl3 = hal.read32(regs::mbq_ctrl3(MBQ_NOTIFY));
        assert_eq!(q8_ctrl3, (MFUNC_NOTIFY << 11) | MBOX_NOTIFY_EXT_BIT);
        assert_eq!(hal.read32(regs::mbq_ctrl2(MBQ_NOTIFY)), 1);

        // Second try while previous record is unacked must return PrevUnacked
        assert_eq!(
            MboxHw::mbox_notify_try_mfunc(&hal, 0xCAFE_0002, 64),
            Err(MboxNotifyError::PrevUnacked(q8_ctrl3))
        );

        // The notify path must never acquire HW mutex 30 (Port-0 alias erratum),
        // and slot 30 plus wraparound/OOB ids must be rejected without panicking.
        assert!(hal.try_lock(MBOX_NOTIFY_MUTEX_ID).is_none());
        assert!(hal.try_lock(62).is_none());
        assert_eq!(
            MboxHw::mbox_notify_try_mfunc(&hal, 0, 0),
            Err(MboxNotifyError::PrevUnacked(q8_ctrl3))
        );

        // Level 2: mbox_notify_host timeout protection when host never ACKs
        assert_eq!(
            MboxHw::mbox_notify_host_with_timeout(&hal, 2, MFUNC_NOTIFY, 12, 3, 10),
            Err(MboxNotifyError::Timeout { core_id: 2, func_id: MFUNC_NOTIFY })
        );

        // ISR error guards: invalid IRQ, core mismatch, sticky W1C failure
        let mut wifi = EchoWifiHandler;
        let mut aux = NoopAuxHandler;
        assert_eq!(
            hw.mbox_isr(&hal, 7, &mut wifi, &mut aux, None),
            Err(MboxIsrError::InvalidIrqSource(7))
        );
        assert_eq!(
            hw.mbox_isr(&hal, MBOX_IRQ_BASE + 1, &mut wifi, &mut aux, None),
            Err(MboxIsrError::CoreMismatch { core: 2, mbox_idx: 1 })
        );
        hal.int_sts.set(1 << 2);
        hal.sticky_int_sts.set(true);
        assert_eq!(
            hw.mbox_isr(&hal, MBOX_IRQ_BASE + 2, &mut wifi, &mut aux, None),
            Err(MboxIsrError::IntClearFailed { status: 1 << 2, mbox_idx: 2 })
        );
    }

    #[test]
    fn mbox_non_4b_aligned_payload_and_diff_writeback() {
        let hal = MockMboxHal::new(0);
        let mut hw = MboxHw::new();
        hw.init(&hal);

        // 10-byte payload (8B header + 2B data) must round up to 3 words, not truncate to 2.
        let mut req = [0u32; 4];
        let hdr = npu_abi_spec::wifi::WlanMboxHeader::new(
            0,
            npu_abi_spec::wifi::NpuOpType::Get,
            WlanGetCmd::WaitNpuVersion as u32,
        );
        req[0] = hdr.if_and_type;
        req[1] = hdr.func_id;
        req[2] = 0x0000_1234;
        req[3] = 0xDEAD_BEEF; // trailing word beyond 10B must remain untouched
        hal.set_buf_words(&req);
        hal.int_sts.set(1 << 0);
        hal.write32(regs::mbq_ctrl0(0), TEST_HOST_DMA_UNCACHED);
        hal.write32(regs::mbq_ctrl1(0), 10);
        hal.write32(regs::mbq_ctrl3(0), MboxCtrl3::encode(MboxFuncId::Wifi, true, false).0);

        let mut wifi = EchoWifiHandler;
        let mut aux = NoopAuxHandler;
        let out = hw.mbox_isr(&hal, MBOX_IRQ_BASE, &mut wifi, &mut aux, None).unwrap();
        match out {
            MboxIsrOutcome::RepliedBlocking { status, .. } => assert_eq!(status, 2),
            _ => panic!("expected RepliedBlocking"),
        }
        assert_eq!(hal.get_buf_word(2), 0xB000_0000 | (WlanGetCmd::WaitNpuVersion as u32));
        assert_eq!(hal.get_buf_word(3), 0xDEAD_BEEF);
    }

    struct PpeAuxStub {
        handled: u32,
    }
    impl MboxAuxHandler for PpeAuxStub {
        fn on_ppe(&mut self, func: PpeFuncId, words: &mut [u32]) -> Result<u16, MboxError> {
            self.handled = self.handled.wrapping_add(1);
            match func {
                PpeFuncId::SetWait => Ok(0),
                PpeFuncId::HwnatInit | PpeFuncId::HwnatDeinit | PpeFuncId::L4sSetup => Ok(1),
                PpeFuncId::Api => {
                    let sz = words.get(3).copied().unwrap_or(0);
                    Ok(if sz == 80 || sz == 4 || sz == 0x4000 { 1 } else { 0 })
                }
                PpeFuncId::FlowStatsSetup => Ok(0),
            }
        }
    }

    #[test]
    fn mbox_isr_ppe_hwnat_zero_blocking_high_pressure_stress() {
        let hal = MockMboxHal::new(0);
        let mut hw = MboxHw::new();
        hw.init(&hal);
        let mut wifi = EchoWifiHandler;
        let mut ppe_aux = PpeAuxStub { handled: 0 };

        // 64 consecutive blocking PPE mailbox requests spanning INIT, API (low/high DMA & bad args),
        // FlowStatsSetup, L4sSetup, DEINIT, and unknown func_ids: DONE_BIT must ALWAYS be set.
        let patterns: &[(u32, [u32; 5], u32)] = &[
            (TEST_HOST_DMA_BASE, [1, 1, 0, 0, 2], 1),               // HWNAT_INIT (cached host DRAM)
            (TEST_HOST_DMA_UNCACHED, [1, 3, 1, 80, 0x0410_0000], 1), // HWNAT_API (uncached host DRAM)
            (TEST_HOST_DMA_BASE, [1, 3, 1, 76, 0x8410_0000], 0),     // HWNAT_API (bad size -> status 0, DONE=1)
            (TEST_HOST_DMA_UNCACHED, [1, 4, 0, 0, 0], 0),            // FlowStatsSetup
            (TEST_HOST_DMA_BASE, [1, 5, 0, 0, 0], 1),                // L4sSetup
            (TEST_HOST_DMA_UNCACHED, [1, 99, 0, 0, 0], 0),           // Unknown func_id
            (TEST_HOST_DMA_BASE, [1, 2, 0, 0, 0], 1),                // HWNAT_DEINIT
        ];

        let mut expected_handled = 0u32;
        for iter in 0..64usize {
            let (dma_ptr, words, expected_status) = patterns[iter % patterns.len()];
            if words[1] <= 5 {
                expected_handled += 1;
            }
            hal.set_buf_words(&words);
            hal.int_sts.set(1 << 0);
            hal.write32(regs::mbq_ctrl0(0), dma_ptr);
            hal.write32(regs::mbq_ctrl1(0), 20);
            hal.write32(regs::mbq_ctrl3(0), MboxCtrl3::encode(MboxFuncId::PpeHwnat, true, false).0);

            let out = hw.mbox_isr(&hal, MBOX_IRQ_BASE, &mut wifi, &mut ppe_aux, None).unwrap();
            match out {
                MboxIsrOutcome::RepliedBlocking { mbox_idx, func_idx, status, ctrl3 } => {
                    assert_eq!(mbox_idx, 0);
                    assert_eq!(func_idx, MboxFuncId::PpeHwnat as u32);
                    assert_eq!(status, expected_status);
                    assert!(MboxCtrl3(ctrl3).is_done(), "iter {iter}: DONE_BIT must be set");
                    assert!(
                        MboxCtrl3(hal.read32(regs::mbq_ctrl3(0))).is_done(),
                        "iter {iter}: hardware CTRL3 DONE_BIT must be latched"
                    );
                }
                _ => panic!("iter {iter}: expected RepliedBlocking"),
            }
            assert_eq!(hal.read32(MBOX_INT_STS), 0, "iter {iter}: INT_STS must be cleared");
        }
        assert_eq!(ppe_aux.handled, expected_handled);
    }

    struct PanicIfCalledWifiHandler;
    impl WifiMboxHandler for PanicIfCalledWifiHandler {
        fn on_set(&mut self, _ifindex: u8, _cmd: WlanSetCmd, _words: &mut [u32]) -> Result<u16, MboxError> {
            panic!("handler must not be invoked on rejected MBQ_CTRL0 payload address");
        }
        fn on_get(&mut self, _ifindex: u8, _cmd: WlanGetCmd, _words: &mut [u32]) -> Result<u16, MboxError> {
            panic!("handler must not be invoked on rejected MBQ_CTRL0 payload address");
        }
    }

    #[test]
    fn mbox_payload_dma_whitelist_rejects_npu_private_dram_low_and_alias_wrap() {
        let hal = MockMboxHal::new(0);
        let ndbg = NdbgWindow::new();
        ndbg.init(&hal, b"v2");
        let mut hw = MboxHw::new();
        hw.init(&hal);

        let mut buf = [0u32; MBOX_MAX_WORDS];
        let orig = [0u32; 4];
        let updated = [1u32, 2, 3, 4];

        let bad_addrs = [
            0x0000_0000u32, // null
            0x0400_0000,    // < 0x4000_0000 (low phys alias of NPU firmware)
            0x0418_0000,    // < 0x4000_0000 (low phys alias of AOT/control)
            0x3E80_0000,    // Buffer SRAM
            0x3E90_0000,    // Data SRAM
            0x4400_0000,    // Uncached NPU private firmware/stacks
            0x4414_0000,    // Uncached FT_CMD_WIN
            0x4418_0000,    // Uncached NPU private AOT/control/BSS
            0x8400_0000,    // Cached NPU private firmware/stacks
            0x8414_0000,    // Cached FT_CMD_WIN
            0x8418_0000,    // Cached NPU private AOT/control/BSS
            0x43FF_FFF8,    // Spills across 0x4400_0000 into NPU private DRAM
            0x7FFF_FFF8,    // Crosses 0x8000_0000 alias boundary
            0x83FF_FFF8,    // Spills across 0x8400_0000 into NPU private DRAM
            0xBFFF_FFF8,    // Crosses 0xC000_0000 upper DRAM limit
            0xC000_0000,    // Above DRAM aperture
            0x4500_0002,    // Unaligned
        ];

        let mut wifi = PanicIfCalledWifiHandler;
        let mut aux = NoopAuxHandler;
        for (idx, &bad_ptr) in bad_addrs.iter().enumerate() {
            assert_eq!(
                MboxHw::read_payload_words(&hal, bad_ptr, 16, &mut buf),
                Err(MboxError::BadHifAddr(bad_ptr)),
                "read_payload_words must reject {bad_ptr:#010x}"
            );
            assert_eq!(
                MboxHw::write_modified_payload_words(&hal, bad_ptr, &orig, &updated),
                Err(MboxError::BadHifAddr(bad_ptr)),
                "write_modified_payload_words must reject {bad_ptr:#010x}"
            );

            // End-to-end mbox_isr with malicious MBQ_CTRL0 must reject without invoking handler,
            // increment error_count, and still latch DONE_BIT with status=0 so host never hangs.
            hal.int_sts.set(1 << 0);
            hal.write32(regs::mbq_ctrl0(0), bad_ptr);
            hal.write32(regs::mbq_ctrl1(0), 16);
            hal.write32(regs::mbq_ctrl3(0), MboxCtrl3::encode(MboxFuncId::Wifi, true, false).0);

            let out = hw.mbox_isr(&hal, MBOX_IRQ_BASE, &mut wifi, &mut aux, Some(&ndbg)).unwrap();
            match out {
                MboxIsrOutcome::RepliedBlocking { status, ctrl3, .. } => {
                    assert_eq!(status, 0, "malicious {bad_ptr:#010x} must reply status=0");
                    assert!(MboxCtrl3(ctrl3).is_done(), "DONE_BIT must still be latched");
                }
                _ => panic!("expected RepliedBlocking"),
            }
            assert_eq!(hw.error_count(), (idx + 1) as u32);
        }
    }

    #[test]
    fn wifi_hw_dispatcher_enforces_full_span_for_txbuf_and_txdone_rings() {
        let mut disp = WifiHwDispatcher::new();
        let mut wifi = EchoWifiHandler;

        // Ring 0 WaitTxBufSpaceHwBase requires 512 * 256 = 0x2_0000 bytes:
        // 0x43FF_0000 starts in valid DRAM but spills into NPU reserved 0x4400_0000 -> must reject.
        let mut spill_txbuf = encode_wifi_v1(DecodedWifiMsg::SetWait {
            ifindex: 0,
            cmd: WlanSetCmd::WaitTxBufSpaceHwBase,
            arg0: 0x43FF_0000,
            arg1: 0,
        });
        assert_eq!(
            disp.dispatch(&mut spill_txbuf, &mut wifi),
            Err(MboxError::BadHifAddr(0x43FF_0000))
        );

        // Ring 1 WaitTxBufSpaceHwBase requires 1024 * 256 = 0x4_0000 bytes:
        // 0x43FD_0000 spills into 0x4400_0000 -> must reject; 0x43FC_0000 fits exactly -> must pass.
        let mut spill_txbuf1 = encode_wifi_v1(DecodedWifiMsg::SetWait {
            ifindex: 1,
            cmd: WlanSetCmd::WaitTxBufSpaceHwBase,
            arg0: 0x43FD_0000,
            arg1: 0,
        });
        assert_eq!(
            disp.dispatch(&mut spill_txbuf1, &mut wifi),
            Err(MboxError::BadHifAddr(0x43FD_0000))
        );
        let mut ok_txbuf1 = encode_wifi_v1(DecodedWifiMsg::SetWait {
            ifindex: 1,
            cmd: WlanSetCmd::WaitTxBufSpaceHwBase,
            arg0: 0x43FC_0000,
            arg1: 0,
        });
        assert_eq!(disp.dispatch(&mut ok_txbuf1, &mut wifi), Ok(1));

        // WaitRxRingForTxdoneHwBase requires 512 * 16 = 0x2000 bytes:
        // 0x43FF_F000 spills into 0x4400_0000 -> must reject; 0x43FF_E000 fits -> must pass.
        let mut spill_txdone = encode_wifi_v1(DecodedWifiMsg::SetWait {
            ifindex: 0,
            cmd: WlanSetCmd::WaitRxRingForTxdoneHwBase,
            arg0: 0x43FF_F000,
            arg1: 0,
        });
        assert_eq!(
            disp.dispatch(&mut spill_txdone, &mut wifi),
            Err(MboxError::BadHifAddr(0x43FF_F000))
        );
        let mut ok_txdone = encode_wifi_v1(DecodedWifiMsg::SetWait {
            ifindex: 0,
            cmd: WlanSetCmd::WaitRxRingForTxdoneHwBase,
            arg0: 0x43FF_E000,
            arg1: 0,
        });
        assert_eq!(disp.dispatch(&mut ok_txdone, &mut wifi), Ok(1));
    }
}
