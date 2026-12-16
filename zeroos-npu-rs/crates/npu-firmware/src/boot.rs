//! AN7581 8-Hart boot assembly (`crt0_boot.S`) and machine-mode trap/CSR helpers.

use npu_hal_iface::{regs, MmioOps};

use npu_plic_timer::{timer_by_irq, An7581Plic, An7581Timer};

/// Number of RV32IMC harts on AN7581.
pub const HART_COUNT: u8 = regs::MAX_CORE_NUM;
/// Per-hart stack stride (`__stack0 + hart * 0x4000`), matching `link.ld`.
pub const HART_STACK_STRIDE: u32 = 0x4000;
/// Non-zero initial value of `NPU_BSS_READY` in `.data` (loaded fresh from `npu_data.bin`
/// on every boot, eliminating stale-SRAM cold-boot race with NOLOAD `.bss`).
pub const NPU_BSS_READY_INIT: u32 = 0x0000_BEEF;
/// BSS-ready synchronization magic written by Hart 0 after clearing `.bss`.
pub const NPU_BSS_READY_MAGIC: u32 = 0xB007_D00E;
/// Warm-boot sentinel register (`crt0.S`: `NPU_MIB0 = 0x1EC0C140`).
pub const NPU_MIB0_ADDR: u32 = regs::npu_mib(0);
/// Warm-boot sentinel value (`-1` / `0xFFFF_FFFF` skips BSS zeroing).
pub const WARM_BOOT_SENTINEL: u32 = 0xFFFF_FFFF;
/// Lower bound of Data SRAM (`.data` + `.bss` window).
pub const DATA_SRAM_BASE: u32 = regs::DATA_SRAM_BASE;
/// Upper bound of `.data` + `.bss` before `OP_SCRATCH_BASE (0x3E90_4000)`.
pub const DATA_SRAM_BSS_LIMIT: u32 = regs::OP_SCRATCH_BASE;
/// Machine External Interrupt Enable bit in `mie` (`MEIE`, bit 11).
pub const MIE_MEIE_BIT: u32 = 0x0800;
/// Machine Interrupt Enable bit in `mstatus` (`MIE`, bit 3).
pub const MSTATUS_MIE_BIT: u32 = 0x0008;
/// Direct-mode `mtvec` alignment mask (4-byte aligned, mode bits `[1:0] == 0`).
pub const MTVEC_ALIGN_MASK: u32 = 0x3;

/// Cross-hart BSS barrier flag placed in `.data` (non-zero init `NPU_BSS_READY_INIT`)
/// so host `npu_data.bin` always initializes it before reset release.
#[link_section = ".data"]
#[no_mangle]
pub static mut NPU_BSS_READY: u32 = NPU_BSS_READY_INIT;

#[cfg(target_arch = "riscv32")]
core::arch::global_asm!(include_str!("../asm/crt0_boot.S"));

/// Compute per-hart stack top: `__stack0 + hart * 0x4000`.
#[inline(always)]
pub const fn hart_stack_top(stack0: u32, hart_id: u8) -> Option<u32> {
    if hart_id >= HART_COUNT || (stack0 & 0xF) != 0 {
        return None;
    }
    stack0.checked_add((hart_id as u32) * HART_STACK_STRIDE)
}

/// Verify `.data` read-only pre-loaded window and `.bss` bounds inside Data SRAM.
///
/// Host loads `en7581_MT7996_npu_data.bin` directly into SRAM `.data` before
/// releasing reset; `crt0` must never overwrite `[data_start, data_end)` and
/// `.bss` must sit cleanly in `[data_end, 0x3E90_4000)`.
#[inline(always)]
pub const fn validate_data_readonly_window(
    data_start: u32,
    data_end: u32,
    bss_start: u32,
    bss_end: u32,
) -> bool {
    if (data_start & 3) != 0 || (data_end & 3) != 0 || (bss_start & 3) != 0 || (bss_end & 3) != 0 {
        return false;
    }
    data_start >= DATA_SRAM_BASE
        && data_start <= data_end
        && data_end <= bss_start
        && bss_start <= bss_end
        && bss_end <= DATA_SRAM_BSS_LIMIT
}

/// Returns true iff this hart should clear `.bss` (Hart 0 on cold boot).
#[inline(always)]
pub const fn should_clear_bss(hart_id: u8, mib0_val: u32) -> bool {
    hart_id == 0 && mib0_val != WARM_BOOT_SENTINEL
}

/// Validate a direct-mode `mtvec` address (non-zero, 4-byte aligned).
#[inline(always)]
pub const fn validate_mtvec_direct(addr: u32) -> bool {
    addr != 0 && (addr & MTVEC_ALIGN_MASK) == 0
}

/// Determine RISC-V instruction length (4 bytes for standard, 2 bytes for RVC).
#[inline(always)]
pub const fn trap_insn_step(halfword: u16) -> u32 {
    if (halfword & 0x3) == 0x3 { 4 } else { 2 }
}

/// Write `mtvec` in direct mode (forces 4-byte alignment).
#[inline(always)]
pub fn write_mtvec(addr: u32) {
    let aligned = addr & !MTVEC_ALIGN_MASK;
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrw mtvec, {v}", v = in(reg) aligned, options(nomem, nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = aligned;
}

/// Read `mtvec` CSR.
#[inline(always)]
pub fn read_mtvec() -> u32 {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        let v: u32;
        core::arch::asm!("csrr {v}, mtvec", v = out(reg) v, options(nomem, nostack, preserves_flags));
        v
    }
    #[cfg(not(target_arch = "riscv32"))]
    { 0 }
}

/// Write `mscratch` CSR.
#[inline(always)]
pub fn write_mscratch(val: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrw mscratch, {v}", v = in(reg) val, options(nomem, nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = val;
}

/// Write `mie` CSR.
#[inline(always)]
pub fn write_mie(val: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrw mie, {v}", v = in(reg) val, options(nomem, nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = val;
}

/// Enable machine external interrupts (`mie = 0x800`, `mstatus.MIE = 1`).
#[inline(always)]
pub fn enable_machine_external_irq() {
    write_mie(MIE_MEIE_BIT);
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrsi mstatus, 8", options(nomem, nostack, preserves_flags));
    }
}

/// Unified external-IRQ dispatch helper (host-testable & used by `npu_trap_dispatch`):
/// 1. Claims pending source from `PLIC_CLAIM_REG`.
/// 2. If the source is one of AN7581's 4 hardware timers (18..=21), clears the
///    timer interrupt latch in `NPU_TIMER0_BASE` BEFORE completing PLIC claim so
///    level-triggered timer IRQs cannot re-fire in an interrupt storm.
/// 3. Invokes optional custom ISR hook `custom_isr(src)`.
/// 4. Unconditionally completes the claim on `PLIC_CLAIM_REG`.
#[inline(always)]
pub fn dispatch_unified_ext_irq<M: MmioOps, F: FnOnce(u32)>(
    mmio: &M,
    custom_isr: Option<F>,
) -> Option<u32> {
    let plic = An7581Plic::new();
    let timer = An7581Timer::new();
    plic.dispatch_claimed(mmio, |src| {
        if timer_by_irq(src).is_some() {
            let _ = timer.ack_irq(mmio, src);
            an7581_npu_hal::fence_rw();
        }
        if let Some(f) = custom_isr {
            f(src);
        }
    })
}

/// Optional platform ISR hook invoked by `npu_trap_dispatch` after device-level ack.
#[cfg(target_arch = "riscv32")]
static mut EXT_IRQ_HOOK: Option<fn(u32)> = None;

/// Register an optional external-IRQ handler for the unified machine trap vector.
#[cfg(target_arch = "riscv32")]
#[allow(dead_code)]
pub fn register_ext_irq_hook(hook: Option<fn(u32)>) {
    let saved = an7581_npu_hal::irq_save();
    unsafe {
        EXT_IRQ_HOOK = hook;
    }
    an7581_npu_hal::fence_rw();
    an7581_npu_hal::irq_restore(saved);
}

#[cfg(target_arch = "riscv32")]
struct RawTrapMmio;

#[cfg(target_arch = "riscv32")]
impl MmioOps for RawTrapMmio {
    #[inline(always)]
    fn read32(&self, addr: u32) -> u32 {
        unsafe { core::ptr::read_volatile(addr as *const u32) }
    }
    #[inline(always)]
    fn write32(&self, addr: u32, val: u32) {
        unsafe { core::ptr::write_volatile(addr as *mut u32, val) }
    }
}

/// Unified machine-mode trap dispatcher invoked by `npu_trap_vector`.
#[cfg(target_arch = "riscv32")]
#[no_mangle]
pub extern "C" fn npu_trap_dispatch(mcause: u32, mepc: u32, _sp: u32, _ra: u32) -> u32 {
    if mcause == regs::MCAUSE_MACHINE_EXT_IRQ {
        let hook = unsafe { EXT_IRQ_HOOK };
        let _ = dispatch_unified_ext_irq(&RawTrapMmio, hook);
        return mepc;
    }
    let mut mtval: u32 = 0;
    unsafe {
        core::arch::asm!("csrr {v}, mtval", v = out(reg) mtval, options(nomem, nostack, preserves_flags));
    }
    let hart = an7581_npu_hal::read_mhartid() as u8;
    let _ = npu_mbox_sram::ndbg::NdbgWindow::new()
        .record_trap(&RawTrapMmio, hart, mcause, mepc, mtval, _ra, _sp);
    let step = if (regs::DRAM_WINDOW_BASE..regs::DRAM_WINDOW_END).contains(&mepc) && (mepc & 1) == 0 {
        let hw = unsafe { core::ptr::read_volatile(mepc as *const u16) };
        trap_insn_step(hw)
    } else {
        4
    };
    mepc.wrapping_add(step)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    use super::*;
    use npu_plic_timer::{NPU_TIMER0_BASE, NPU_TIMER_CTRL_KEEP, PLIC_CLAIM_REG};

    struct TraceMmio {
        regs: RefCell<BTreeMap<u32, u32>>,
        writes: RefCell<Vec<(u32, u32)>>,
    }

    impl TraceMmio {
        fn new() -> Self {
            Self {
                regs: RefCell::new(BTreeMap::new()),
                writes: RefCell::new(Vec::new()),
            }
        }
        fn set(&self, addr: u32, val: u32) {
            self.regs.borrow_mut().insert(addr, val);
        }
    }

    impl MmioOps for TraceMmio {
        fn read32(&self, addr: u32) -> u32 {
            *self.regs.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.regs.borrow_mut().insert(addr, val);
            self.writes.borrow_mut().push((addr, val));
        }
    }

    #[test]
    fn hart_stacks_and_bss_guards() {
        assert_ne!(NPU_BSS_READY_INIT, NPU_BSS_READY_MAGIC);
        let stack0 = 0x8401_4000;
        for h in 0..8u8 {
            assert_eq!(hart_stack_top(stack0, h), Some(stack0 + (h as u32) * 0x4000));
        }
        assert_eq!(hart_stack_top(stack0, 8), None);
        assert_eq!(hart_stack_top(0x8401_4004, 0), None);

        assert!(should_clear_bss(0, 0));
        assert!(!should_clear_bss(0, WARM_BOOT_SENTINEL));
        assert!(!should_clear_bss(1, 0));

        assert!(validate_data_readonly_window(0x3E90_0000, 0x3E90_1000, 0x3E90_1000, 0x3E90_3F00));
        assert!(!validate_data_readonly_window(0x3E90_0000, 0x3E90_1004, 0x3E90_1000, 0x3E90_2000));
        assert!(!validate_data_readonly_window(0x3E90_0000, 0x3E90_1000, 0x3E90_1000, 0x3E90_4004));
        assert!(!validate_data_readonly_window(0x3E8F_FFF0, 0x3E90_0000, 0x3E90_0000, 0x3E90_0100));

        assert!(validate_mtvec_direct(0x8400_0100));
        assert!(!validate_mtvec_direct(0x8400_0102));
        assert!(!validate_mtvec_direct(0));

        assert_eq!(trap_insn_step(0x0013), 4);
        assert_eq!(trap_insn_step(0x0001), 2);
    }

    #[test]
    fn unified_ext_irq_acks_timer_before_plic_complete() {
        let mmio = TraceMmio::new();
        // Timer 0 IRQ = 18 -> PLIC HW claim value = 19
        mmio.set(PLIC_CLAIM_REG, 19);
        mmio.set(NPU_TIMER0_BASE, 0x1);
        let mut saw_src = None;
        let dispatched = dispatch_unified_ext_irq(&mmio, Some(|s| saw_src = Some(s)));
        assert_eq!(dispatched, Some(18));
        assert_eq!(saw_src, Some(18));
        let writes = mmio.writes.borrow();
        assert_eq!(writes.len(), 2);
        // 1st write: clear Timer 0 bit (clr_bit=16) in NPU_TIMER0_BASE
        assert_eq!(writes[0], (NPU_TIMER0_BASE, (0x1 & NPU_TIMER_CTRL_KEEP) | (1u32 << 16)));
        // 2nd write: complete PLIC claim 19
        assert_eq!(writes[1], (PLIC_CLAIM_REG, 19));
    }
}
