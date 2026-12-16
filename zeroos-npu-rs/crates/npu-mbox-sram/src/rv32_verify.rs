//! Concrete monomorphization harness for RV32IMC `--release` disassembly verification.
//! Enabled only via `--features rv32-verify`; strictly `#![forbid(unsafe_code)]`.

use core::cell::Cell;

use npu_abi_spec::wifi::{WlanGetCmd, WlanSetCmd};
use npu_hal_iface::{CacheOps, CycleCounter, HartInfo, HwMutexGuard, HwMutexOps, MmioOps};
use npu_mbox_abi::{MboxError, WifiMboxHandler};

use crate::mbox_hw::{MboxHw, NoopAuxHandler, MBOX_IRQ_BASE};
use crate::ndbg::{loop_tag, NdbgCounter, NdbgSubsys, NdbgWindow};
use crate::sram_alloc::BufferSramAllocator;

struct ProbeGuard(u8);
impl HwMutexGuard for ProbeGuard {
    fn mutex_id(&self) -> u8 { self.0 }
}

struct ProbeHal {
    reg: Cell<u32>,
}
impl MmioOps for ProbeHal {
    fn read32(&self, addr: u32) -> u32 { self.reg.get().wrapping_add(addr) }
    fn write32(&self, _addr: u32, val: u32) { self.reg.set(val); }
}
impl CacheOps for ProbeHal {
    fn fence_rw(&self) {}
    fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
}
impl CycleCounter for ProbeHal {
    fn mcycle(&self) -> u32 { self.reg.get() }
}
impl HartInfo for ProbeHal {
    fn hart_id(&self) -> u8 { 0 }
}
impl HwMutexOps for ProbeHal {
    type Guard<'a> = ProbeGuard;
    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> { Some(ProbeGuard(id)) }
}
struct ProbeWifi;
impl WifiMboxHandler for ProbeWifi {
    fn on_set(&mut self, _ifindex: u8, _cmd: WlanSetCmd, _words: &mut [u32]) -> Result<u16, MboxError> {
        Ok(1)
    }
    fn on_get(&mut self, _ifindex: u8, _cmd: WlanGetCmd, _words: &mut [u32]) -> Result<u16, MboxError> {
        Ok(1)
    }
}

#[inline(never)]
pub fn exercise_all_rv32(seed: u32) -> u32 {
    let hal = ProbeHal { reg: Cell::new(seed) };
    let ndbg = NdbgWindow::new();
    ndbg.init(&hal, b"ZEROOS-NPU-RS-v2");
    let _ = ndbg.set_hart_loop(&hal, 0, loop_tag::ETXF);
    let _ = ndbg.beat(&hal, 0);
    let _ = ndbg.inc_counter(&hal, NdbgCounter::WifiTxPkts);
    let _ = ndbg.record_trap(&hal, 6, 2, 0x8418_0000, 0, 0, 0);
    let _ = ndbg.trace(&hal, 0, NdbgSubsys::Mbox, 1, 2, 3, 4);
    let _ = ndbg.poll_and_service(&hal, 0, hal.mcycle());

    let mut sram = BufferSramAllocator::new();
    let _ = sram.alloc_all();
    let _ = sram.free(41);
    let _ = sram.alloc_locked(&hal, Some(&ndbg), 41);
    let _ = sram.free_locked(&hal, Some(&ndbg), 41);
    let _ = sram.validate_block_access(140, 0, 64);

    let mut mbox = MboxHw::new();
    mbox.init(&hal);
    let mut wifi = ProbeWifi;
    let mut aux = NoopAuxHandler;
    let _ = mbox.mbox_isr(&hal, MBOX_IRQ_BASE, &mut wifi, &mut aux, Some(&ndbg));
    let _ = MboxHw::mbox_notify_try_mfunc(&hal, seed, 16);
    let _ = MboxHw::mbox_notify_host(&hal, 0, 2, 16);
    hal.reg.get().wrapping_add(sram.allocated_bytes()).wrapping_add(mbox.isr_count())
}
