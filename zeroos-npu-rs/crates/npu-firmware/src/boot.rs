//! AN7581 8-Hart boot assembly (`crt0_boot.S`) and machine-mode trap/CSR helpers.

use npu_hal_iface::regs;
#[cfg(any(target_arch = "riscv32", test))]
use npu_hal_iface::MmioOps;

#[cfg(test)]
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

/// Write `mie` CSR (acts as a compiler barrier).
#[inline(always)]
pub fn write_mie(val: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrw mie, {v}", v = in(reg) val, options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = val;
}

/// Clear specific interrupt enable bits in `mie` CSR (`csrc mie, bits`).
#[inline(always)]
pub fn clear_mie_bits(bits: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrc mie, {v}", v = in(reg) bits, options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = bits;
}

/// Enter RISC-V `wfi` low-power wait while keeping `mstatus.MIE == 0` and
/// temporarily enabling `mie.MEIE == 1` (`CANON-075` / `S305-F05`).
///
/// Per the RISC-V privileged ISA, `wfi` wakes on any pending interrupt enabled
/// in `mie` even with `mstatus.MIE == 0`, resuming linearly at the next
/// instruction without trapping into `mtvec` (`npu_trap_vector` / `op_trap_vector`).
/// Clears `mie.MEIE` immediately on wakeup so no asynchronous interrupt tail remains.
#[inline(always)]
pub fn cpu_wfi_meie_masked() {
    write_mie(MIE_MEIE_BIT);
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("wfi", options(nostack, preserves_flags));
    }
    clear_mie_bits(MIE_MEIE_BIT);
}

/// Pure host-testable trap routing decision for `npu_trap_dispatch`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct NpuTrapDecision {
    pub resume_pc: u32,
    pub is_ext_irq: bool,
    pub clear_mie_bit: Option<u32>,
    pub record_sync_trap: bool,
}

/// Deterministic machine-mode trap classification for `npu_trap_dispatch`.
///
/// Pure-polling harts (Harts 0..=5 and 7) boot with `mstatus.MIE = 0` and `mie = 0`;
/// Hart 6 installs its dedicated `op_trap_vector` for AOT Timer 1 watchdog IRQs.
/// Consequently, any asynchronous interrupt reaching `npu_trap_dispatch`—including
/// `MCAUSE_MACHINE_EXT_IRQ` (MEI)—is unexpected: return `mepc` unchanged (never step
/// instructions on an async interrupt) and mask the offending `mie` bit instead of
/// silently claiming and discarding a PLIC source.
#[inline(always)]
pub const fn decide_npu_trap(mcause: u32, mepc: u32, insn_hw: u16) -> NpuTrapDecision {
    if (mcause & 0x8000_0000) != 0 {
        if mcause == regs::MCAUSE_MACHINE_EXT_IRQ {
            return NpuTrapDecision {
                resume_pc: mepc,
                is_ext_irq: true,
                clear_mie_bit: Some(MIE_MEIE_BIT),
                record_sync_trap: false,
            };
        }
        let code = mcause & 0x7FFF_FFFF;
        let clear_mie_bit = if code < 32 {
            Some(1u32 << code)
        } else {
            Some(!MIE_MEIE_BIT)
        };
        return NpuTrapDecision {
            resume_pc: mepc,
            is_ext_irq: false,
            clear_mie_bit,
            record_sync_trap: false,
        };
    }

    let step = if mepc >= regs::DRAM_WINDOW_BASE && mepc < regs::DRAM_WINDOW_END && (mepc & 1) == 0 {
        trap_insn_step(insn_hw)
    } else {
        4
    };
    NpuTrapDecision {
        resume_pc: mepc.wrapping_add(step),
        is_ext_irq: false,
        clear_mie_bit: None,
        record_sync_trap: true,
    }
}

/// Host-testable PLIC + Timer ack-before-complete ordering helper.
///
/// Production harts 0..=5 and 7 are pure-polling (`crt0_boot.S` masks `mstatus.MIE`
/// and clears `mie = 0`); Hart 6 handles Timer 1 watchdog IRQs exclusively through
/// `op_sandbox.rs::op_trap_dispatch`.
#[cfg(test)]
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
    let insn_hw = if (mcause & 0x8000_0000) == 0
        && (regs::DRAM_WINDOW_BASE..regs::DRAM_WINDOW_END).contains(&mepc)
        && (mepc & 1) == 0
    {
        unsafe { core::ptr::read_volatile(mepc as *const u16) }
    } else {
        0x0013
    };
    let dec = decide_npu_trap(mcause, mepc, insn_hw);
    if let Some(bit) = dec.clear_mie_bit {
        clear_mie_bits(bit);
        if dec.is_ext_irq {
            // Unexpected MEI on a pure-polling hart: mask MEIE and record in NDBG
            // rather than silently claiming and dropping a PLIC interrupt source.
            let hart = an7581_npu_hal::read_mhartid() as u8;
            let _ = npu_mbox_sram::ndbg::NdbgWindow::new()
                .record_trap(&RawTrapMmio, hart, mcause, mepc, 0, _ra, _sp);
        }
        return dec.resume_pc;
    }
    if dec.record_sync_trap {
        let mut mtval: u32 = 0;
        unsafe {
            core::arch::asm!("csrr {v}, mtval", v = out(reg) mtval, options(nomem, nostack, preserves_flags));
        }
        let hart = an7581_npu_hal::read_mhartid() as u8;
        let _ = npu_mbox_sram::ndbg::NdbgWindow::new()
            .record_trap(&RawTrapMmio, hart, mcause, mepc, mtval, _ra, _sp);
    }
    dec.resume_pc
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

    #[test]
    fn decide_npu_trap_handles_non_mei_async_irqs_without_stepping_mepc() {
        // MEI (0x8000_000B) on pure-polling trap vector: unexpected, mask MEIE without stepping mepc
        let mei = decide_npu_trap(regs::MCAUSE_MACHINE_EXT_IRQ, 0x8400_0400, 0x0013);
        assert!(mei.is_ext_irq);
        assert_eq!(mei.resume_pc, 0x8400_0400);
        assert_eq!(mei.clear_mie_bit, Some(MIE_MEIE_BIT));
        assert!(!mei.record_sync_trap);

        // MTI (0x8000_0007): must NOT step mepc, must mask mie bit 7
        let mti = decide_npu_trap(0x8000_0007, 0x8400_0400, 0x0013);
        assert!(!mti.is_ext_irq);
        assert_eq!(mti.resume_pc, 0x8400_0400);
        assert_eq!(mti.clear_mie_bit, Some(1u32 << 7));
        assert!(!mti.record_sync_trap);

        // MSI (0x8000_0003): must NOT step mepc, must mask mie bit 3
        let msi = decide_npu_trap(0x8000_0003, 0x8400_0402, 0x0001);
        assert!(!msi.is_ext_irq);
        assert_eq!(msi.resume_pc, 0x8400_0402);
        assert_eq!(msi.clear_mie_bit, Some(1u32 << 3));
        assert!(!msi.record_sync_trap);

        // Custom async interrupt code >= 32: must NOT step mepc, masks all non-MEI mie bits
        let custom = decide_npu_trap(0x8000_0025, 0x8400_0404, 0x0013);
        assert!(!custom.is_ext_irq);
        assert_eq!(custom.resume_pc, 0x8400_0404);
        assert_eq!(custom.clear_mie_bit, Some(!MIE_MEIE_BIT));
        assert!(!custom.record_sync_trap);

        // Synchronous illegal instruction (mcause=2) on 16-bit RVC insn -> steps +2
        let sync_c = decide_npu_trap(2, 0x8400_0402, 0x0001);
        assert!(!sync_c.is_ext_irq);
        assert_eq!(sync_c.resume_pc, 0x8400_0404);
        assert_eq!(sync_c.clear_mie_bit, None);
        assert!(sync_c.record_sync_trap);

        // Synchronous load access fault (mcause=5) on 32-bit insn -> steps +4
        let sync_32 = decide_npu_trap(5, 0x8400_0400, 0x0013);
        assert_eq!(sync_32.resume_pc, 0x8400_0404);
        assert!(sync_32.record_sync_trap);
    }

    #[test]
    fn cpu_wfi_meie_masked_host_safe_and_bit_constants() {
        assert_eq!(MIE_MEIE_BIT, 1u32 << 11);
        assert_eq!(MSTATUS_MIE_BIT, 1u32 << 3);
        // Host build executes no-op cleanly without trapping
        cpu_wfi_meie_masked();
    }
}
