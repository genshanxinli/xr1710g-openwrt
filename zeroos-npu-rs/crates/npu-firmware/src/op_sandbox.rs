//! Hart 6 AOT Operator Sandbox Hook (`OperatorSandboxHook`) and `OP_SAVE` ABI.
//!
//! Strictly aligned with ClankerNPU `npu_op_entry.S` and `npu_op.c`:
//! - `OP_SAVE_BASE      = 0x3E90_4300` (256 bytes, callee-saved + mcycle + trap state)
//! - `OP_CTX_ADDR       = 0x3E90_4100`
//! - `OP_TRAP_STACK_TOP = 0x3E90_5000` (mscratch recovery stack)
//! - `OP_SANDBOX_STACK  = 0x3E90_5400` (isolated AOT operator stack)
//! - Full Hart 6 lifecycle: OP_SAVE zeroing, `mscratch`/`mtvec`/`mie.MEIE` setup,
//!   PLIC mailbox (src 14) isolation, Timer 1 (src 19) watchdog arm/stop-clear.

use core::mem::{offset_of, size_of};

use npu_hal_iface::regs;
use npu_supervisor::operator::{OperatorFault, OperatorSandboxHook, OP_MAX_CYCLES};

use crate::boot::{trap_insn_step, write_mie, write_mscratch, write_mtvec, MIE_MEIE_BIT};

pub const OP_SAVE_BASE: u32 = 0x3E90_4300;
pub const OP_SAVE_SIZE: usize = 256;
pub const OP_CTX_ADDR: u32 = 0x3E90_4100;
pub const OP_TRAP_STACK_TOP: u32 = 0x3E90_5000;
pub const OP_SANDBOX_STACK: u32 = 0x3E90_5400;
pub const OP_TRAP_FRAME_SIZE: usize = 128;

pub const OP_PLIC_SRC_MBOX: u32 = 14;
pub const OP_PLIC_SRC_TIMER1: u32 = 19;
pub const OP_TIMER_WD_RESERVE: u32 = 64;
/// Default AN7581 ratio: `cpu_clock (800 MHz) / timer_clk (200 MHz) = 4 cycles/tick`.
pub const OP_DEFAULT_CYCLES_PER_TICK_SHIFT: u32 = 2;

pub const OP_ABORT_TIMEOUT: u32 = 1;
pub const OP_ABORT_FAULT: u32 = 2;
pub const OP_ACTION_FALLBACK_TIMEOUT: u32 = 0xF000_0000 | OP_ABORT_TIMEOUT;
pub const OP_ACTION_FALLBACK_FAULT: u32 = 0xF000_0000 | OP_ABORT_FAULT;

// Exact byte offsets inside OP_SAVE (0x3E90_4300), matching `asm/op_entry.S` & `npu_op.c`.
pub const SAVE_SP: usize = 0x00;
pub const SAVE_RA: usize = 0x04;
pub const SAVE_S0: usize = 0x08;
pub const SAVE_S1: usize = 0x0C;
pub const SAVE_S2: usize = 0x10;
pub const SAVE_S3: usize = 0x14;
pub const SAVE_S4: usize = 0x18;
pub const SAVE_S5: usize = 0x1C;
pub const SAVE_S6: usize = 0x20;
pub const SAVE_S7: usize = 0x24;
pub const SAVE_S8: usize = 0x28;
pub const SAVE_S9: usize = 0x2C;
pub const SAVE_S10: usize = 0x30;
pub const SAVE_S11: usize = 0x34;
pub const SAVE_GP: usize = 0x38;
pub const SAVE_TP: usize = 0x3C;
pub const SAVE_ENTRY: usize = 0x40;
pub const SAVE_START: usize = 0x44;
pub const SAVE_END: usize = 0x48;
pub const SAVE_ACTIVE: usize = 0x4C;
pub const SAVE_RET: usize = 0x50;
pub const SAVE_ABORTED: usize = 0x54;
pub const SAVE_CAUSE: usize = 0x58;
pub const SAVE_MEPC: usize = 0x5C;
pub const SAVE_MTVAL: usize = 0x60;
pub const SAVE_TIMER_STATE: usize = 0x80;

/// Exact C-ABI overlay for `OP_SAVE_BASE (0x3E90_4300, 256 bytes)`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct OpSaveState {
    pub sp: u32,                // 0x00
    pub ra: u32,                // 0x04
    pub s: [u32; 12],           // 0x08..0x34
    pub gp: u32,                // 0x38
    pub tp: u32,                // 0x3C
    pub entry: u32,             // 0x40
    pub start: u32,             // 0x44
    pub end: u32,               // 0x48
    pub active: u32,            // 0x4C
    pub ret: u32,               // 0x50
    pub aborted: u32,           // 0x54
    pub cause: u32,             // 0x58
    pub mepc: u32,              // 0x5C
    pub mtval: u32,             // 0x60
    pub rsv0: [u32; 7],         // 0x64..0x7C
    pub timer_state: u32,       // 0x80
    pub timer_cycles_tick: u32, // 0x84
    pub timer_cal_ticks: u32,   // 0x88
    pub timer_cal_start: u32,   // 0x8C
    pub timer_cal_cycles: u32,  // 0x90
    pub evt_idx: u32,           // 0x94
    pub rsv1: [u32; 26],        // 0x98..0xFF
}

const _: () = {
    assert!(size_of::<OpSaveState>() == OP_SAVE_SIZE);
    assert!(offset_of!(OpSaveState, sp) == SAVE_SP);
    assert!(offset_of!(OpSaveState, ra) == SAVE_RA);
    assert!(offset_of!(OpSaveState, s) == SAVE_S0);
    assert!(offset_of!(OpSaveState, gp) == SAVE_GP);
    assert!(offset_of!(OpSaveState, tp) == SAVE_TP);
    assert!(offset_of!(OpSaveState, entry) == SAVE_ENTRY);
    assert!(offset_of!(OpSaveState, start) == SAVE_START);
    assert!(offset_of!(OpSaveState, end) == SAVE_END);
    assert!(offset_of!(OpSaveState, active) == SAVE_ACTIVE);
    assert!(offset_of!(OpSaveState, ret) == SAVE_RET);
    assert!(offset_of!(OpSaveState, aborted) == SAVE_ABORTED);
    assert!(offset_of!(OpSaveState, cause) == SAVE_CAUSE);
    assert!(offset_of!(OpSaveState, mepc) == SAVE_MEPC);
    assert!(offset_of!(OpSaveState, mtval) == SAVE_MTVAL);
    assert!(offset_of!(OpSaveState, timer_state) == SAVE_TIMER_STATE);
    assert!(OP_TRAP_STACK_TOP < OP_SANDBOX_STACK);
    assert!(OP_SANDBOX_STACK <= regs::OP_SCRATCH_END);
};

#[cfg(target_arch = "riscv32")]
core::arch::global_asm!(include_str!("../asm/op_entry.S"));

#[cfg(target_arch = "riscv32")]
extern "C" {
    fn op_enter(entry: u32) -> u32;
    fn op_abort_leave();
    fn op_trap_vector();
}

/// Compute Timer 1 watchdog reload ticks from cycle budget (zero runtime `div`).
///
/// On AN7581 `timer_clk = cpu_clock / 4` (`shift = 2`). Always clamped `>= 1`.
#[inline(always)]
pub const fn compute_watchdog_ticks(max_cycles: u32, cpt_shift: u32) -> u32 {
    let shift = if cpt_shift > 16 { 16 } else { cpt_shift };
    let base = max_cycles >> shift;
    let ticks = base.saturating_add(OP_TIMER_WD_RESERVE);
    if ticks == 0 { 1 } else { ticks }
}

/// Pure decision result for `op_trap_dispatch`, testable on host.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct OpTrapDecision {
    pub resume_pc: u32,
    pub aborted: bool,
    pub abort_ret: u32,
    pub complete_claim: Option<u32>,
    pub stop_timer1: bool,
}

/// Deterministic trap routing logic matching `ClankerNPU/npu_op.c:op_trap_dispatch`.
#[inline(always)]
pub const fn decide_op_trap(
    mcause: u32,
    mepc: u32,
    active: bool,
    abort_pc: u32,
    claim_raw: u32,
    insn_hw: u16,
) -> OpTrapDecision {
    if mcause == regs::MCAUSE_MACHINE_EXT_IRQ {
        let claim = claim_raw & 0x3FF;
        if claim == 0 {
            return OpTrapDecision {
                resume_pc: if active { abort_pc } else { mepc },
                aborted: active,
                abort_ret: OP_ACTION_FALLBACK_FAULT,
                complete_claim: None,
                stop_timer1: false,
            };
        }
        let src = claim - 1;
        let stop_timer1 = src == OP_PLIC_SRC_TIMER1;
        let abort_ret = if stop_timer1 {
            OP_ACTION_FALLBACK_TIMEOUT
        } else {
            OP_ACTION_FALLBACK_FAULT
        };
        return OpTrapDecision {
            resume_pc: if active { abort_pc } else { mepc },
            aborted: active,
            abort_ret,
            complete_claim: Some(claim),
            stop_timer1,
        };
    }

    if active {
        OpTrapDecision {
            resume_pc: abort_pc,
            aborted: true,
            abort_ret: OP_ACTION_FALLBACK_FAULT,
            complete_claim: None,
            stop_timer1: false,
        }
    } else {
        let step = if mepc >= regs::DRAM_WINDOW_BASE && mepc < regs::DRAM_WINDOW_END && (mepc & 1) == 0 {
            trap_insn_step(insn_hw)
        } else {
            4
        };
        OpTrapDecision {
            resume_pc: mepc.wrapping_add(step),
            aborted: false,
            abort_ret: 0,
            complete_claim: None,
            stop_timer1: false,
        }
    }
}

#[cfg(target_arch = "riscv32")]
struct Hart6RawMmio;

#[cfg(target_arch = "riscv32")]
impl npu_hal_iface::MmioOps for Hart6RawMmio {
    #[inline(always)]
    fn read32(&self, addr: u32) -> u32 {
        unsafe { core::ptr::read_volatile(addr as *const u32) }
    }
    #[inline(always)]
    fn write32(&self, addr: u32, val: u32) {
        unsafe { core::ptr::write_volatile(addr as *mut u32, val) }
    }
}

/// Zero the 256-byte `OP_SAVE` area in Data SRAM (`active = 0` guaranteed before enabling traps).
#[inline(always)]
pub fn zero_op_save_state() {
    #[cfg(target_arch = "riscv32")]
    {
        let mut off = 0u32;
        while off < (OP_SAVE_SIZE as u32) {
            unsafe {
                core::ptr::write_volatile((OP_SAVE_BASE + off) as *mut u32, 0);
            }
            off += 4;
        }
        an7581_npu_hal::fence_rw();
    }
}

/// Machine-mode Hart 6 trap dispatcher invoked from `asm/op_entry.S:op_trap_vector`.
#[cfg(target_arch = "riscv32")]
#[no_mangle]
pub extern "C" fn op_trap_dispatch(
    mcause: u32,
    mepc: u32,
    mtval: u32,
    _frame: *mut u32,
) -> u32 {
    let save = OP_SAVE_BASE as *mut OpSaveState;
    let active = unsafe { core::ptr::read_volatile(&(*save).active) } != 0;
    let abort_pc = op_abort_leave as *const () as usize as u32;
    let claim_raw = if mcause == regs::MCAUSE_MACHINE_EXT_IRQ {
        unsafe { core::ptr::read_volatile(regs::PLIC_CLAIM_REG as *const u32) }
    } else {
        0
    };
    let insn_hw = if !active
        && mcause != regs::MCAUSE_MACHINE_EXT_IRQ
        && (regs::DRAM_WINDOW_BASE..regs::DRAM_WINDOW_END).contains(&mepc)
        && (mepc & 1) == 0
    {
        unsafe { core::ptr::read_volatile(mepc as *const u16) }
    } else {
        0x0013
    };

    let dec = decide_op_trap(mcause, mepc, active, abort_pc, claim_raw, insn_hw);

    if dec.stop_timer1 {
        let timer = npu_plic_timer::An7581Timer::new();
        let _ = timer.stop_clear(&Hart6RawMmio, 1);
        an7581_npu_hal::fence_rw();
    }
    if let Some(claim) = dec.complete_claim {
        unsafe {
            core::ptr::write_volatile(regs::PLIC_CLAIM_REG as *mut u32, claim);
        }
        an7581_npu_hal::fence_rw();
    }
    if dec.aborted {
        unsafe {
            core::ptr::write_volatile(&mut (*save).cause, mcause);
            core::ptr::write_volatile(&mut (*save).mepc, mepc);
            core::ptr::write_volatile(&mut (*save).mtval, mtval);
            core::ptr::write_volatile(&mut (*save).ret, dec.abort_ret);
        }
    }
    dec.resume_pc
}

/// Host-only mock behavior for deterministic `OperatorSandboxHook` unit testing.
#[cfg(not(target_arch = "riscv32"))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HostMockOutcome {
    Normal { cycles: u32, ret: u32 },
    Trapped { cause: u32, mepc: u32, mtval: u32, cycles: u32 },
    WatchdogTimeout { cycles: u32 },
}

/// Hart 6 AOT operator sandbox hook implementing `npu_supervisor::operator::OperatorSandboxHook`.
pub struct Hart6SandboxHook {
    pub trap_installed: bool,
    pub cycles_per_tick_shift: u32,
    pub last_cycles: u32,
    pub last_ret: u32,
    pub last_cause: u32,
    pub last_mepc: u32,
    pub last_mtval: u32,
    #[cfg(not(target_arch = "riscv32"))]
    mock: HostMockOutcome,
}

impl Hart6SandboxHook {
    pub const fn new() -> Self {
        Self {
            trap_installed: false,
            cycles_per_tick_shift: OP_DEFAULT_CYCLES_PER_TICK_SHIFT,
            last_cycles: 0,
            last_ret: 0,
            last_cause: 0,
            last_mepc: 0,
            last_mtval: 0,
            #[cfg(not(target_arch = "riscv32"))]
            mock: HostMockOutcome::Normal { cycles: 128, ret: 0 },
        }
    }

    #[cfg(not(target_arch = "riscv32"))]
    pub const fn with_mock(mock: HostMockOutcome) -> Self {
        Self {
            trap_installed: false,
            cycles_per_tick_shift: OP_DEFAULT_CYCLES_PER_TICK_SHIFT,
            last_cycles: 0,
            last_ret: 0,
            last_cause: 0,
            last_mepc: 0,
            last_mtval: 0,
            mock,
        }
    }

    #[cfg(not(target_arch = "riscv32"))]
    pub fn set_mock(&mut self, mock: HostMockOutcome) {
        self.mock = mock;
    }

    /// Initialize Hart 6 sandbox state safely (`npu_op.c:npu_op_init`):
    /// 1. Zeroes `OP_SAVE_BASE` (`active = 0`) so stale SRAM cannot corrupt trap recovery.
    /// 2. Installs `mscratch = OP_TRAP_STACK_TOP`, `mtvec = op_trap_vector`, `mie = MIE_MEIE_BIT`.
    /// 3. Enables PLIC source 19 (Timer 1 watchdog) on Hart 6.
    pub fn install_trap_vector(&mut self) {
        let saved_irq = an7581_npu_hal::irq_save();
        zero_op_save_state();
        write_mscratch(OP_TRAP_STACK_TOP);
        #[cfg(target_arch = "riscv32")]
        {
            write_mtvec(op_trap_vector as *const () as usize as u32);
            let plic = npu_plic_timer::An7581Plic::new();
            plic.set_threshold(&Hart6RawMmio, 0);
            let _ = plic.set_priority(
                &Hart6RawMmio,
                OP_PLIC_SRC_TIMER1,
                npu_plic_timer::PLIC_DEFAULT_PRIORITY,
            );
            let _ = plic.disable(&Hart6RawMmio, OP_PLIC_SRC_MBOX);
            let _ = plic.enable(&Hart6RawMmio, OP_PLIC_SRC_TIMER1);
        }
        #[cfg(not(target_arch = "riscv32"))]
        write_mtvec(0);
        write_mie(MIE_MEIE_BIT);
        self.trap_installed = true;
        an7581_npu_hal::irq_restore(saved_irq);
    }

    /// Validate that `slot_id < 4` and `entry_addr` is 4-byte aligned inside that slot's 32 KiB window.
    #[inline(always)]
    pub const fn validate_slot_entry(slot_id: u8, entry_addr: u32) -> bool {
        if (slot_id as usize) >= regs::OP_SLOT_COUNT || (entry_addr & 3) != 0 {
            return false;
        }
        let slot_base = regs::OP_SLOT_BASE + (slot_id as u32) * regs::OP_SLOT_SIZE;
        let slot_end = slot_base + regs::OP_SLOT_SIZE;
        entry_addr >= slot_base && entry_addr < slot_end
    }
}

impl Default for Hart6SandboxHook {
    fn default() -> Self {
        Self::new()
    }
}

impl OperatorSandboxHook for Hart6SandboxHook {
    fn run_sandbox(
        &mut self,
        slot_id: u8,
        entry_addr: u32,
        max_cycles: u32,
    ) -> Result<u32, OperatorFault> {
        if (slot_id as usize) >= regs::OP_SLOT_COUNT {
            return Err(OperatorFault::InvalidSlot);
        }
        if !Self::validate_slot_entry(slot_id, entry_addr) {
            return Err(OperatorFault::EntryOutOfBounds);
        }
        if max_cycles == 0 || max_cycles > OP_MAX_CYCLES {
            return Err(OperatorFault::BudgetTooLarge);
        }

        if !self.trap_installed {
            self.install_trap_vector();
        }

        #[cfg(target_arch = "riscv32")]
        {
            let plic = npu_plic_timer::An7581Plic::new();
            let timer = npu_plic_timer::An7581Timer::new();

            let saved_irq = an7581_npu_hal::irq_save();
            // Isolate Hart 6 during AOT execution: mask mailbox IRQ 14, keep only Timer 1 watchdog IRQ 19.
            let _ = plic.disable(&Hart6RawMmio, OP_PLIC_SRC_MBOX);
            let _ = plic.enable(&Hart6RawMmio, OP_PLIC_SRC_TIMER1);
            write_mie(MIE_MEIE_BIT);
            write_mscratch(OP_TRAP_STACK_TOP);

            let wd_ticks = compute_watchdog_ticks(max_cycles, self.cycles_per_tick_shift);
            let _ = timer.arm_raw(&Hart6RawMmio, 1, wd_ticks);

            // Populate deterministic op_pkt_ctx header at OP_CTX_ADDR (0x3E90_4100)
            // and flush I-cache so Hart 6 fetches newly loaded slot instructions coherently.
            unsafe {
                let ctx = OP_CTX_ADDR as *mut u32;
                core::ptr::write_volatile(ctx.add(0), 64); // pkt_len
                core::ptr::write_volatile(ctx.add(1), 64); // cap_len
                core::ptr::write_volatile(ctx.add(2), 1);  // ingress
                core::ptr::write_volatile(ctx.add(3), 0);  // reason
                core::ptr::write_volatile(ctx.add(4), 0);  // mark
                core::ptr::write_volatile(ctx.add(5), 0);  // flags
                core::ptr::write_volatile(ctx.add(6), 1);  // ifindex
                core::ptr::write_volatile(ctx.add(7), 0);  // queue
            }
            an7581_npu_hal::fence_rw();
            an7581_npu_hal::fence_i();

            let ret = unsafe { op_enter(entry_addr) };

            let _ = timer.stop_clear(&Hart6RawMmio, 1);
            an7581_npu_hal::fence_rw();

            let save = OP_SAVE_BASE as *const OpSaveState;
            let (start, end, aborted, cause, mepc, mtval) = unsafe {
                (
                    core::ptr::read_volatile(&(*save).start),
                    core::ptr::read_volatile(&(*save).end),
                    core::ptr::read_volatile(&(*save).aborted),
                    core::ptr::read_volatile(&(*save).cause),
                    core::ptr::read_volatile(&(*save).mepc),
                    core::ptr::read_volatile(&(*save).mtval),
                )
            };
            an7581_npu_hal::irq_restore(saved_irq);

            let cycles = end.wrapping_sub(start);
            self.last_cycles = cycles;
            self.last_ret = ret;
            self.last_cause = cause;
            self.last_mepc = mepc;
            self.last_mtval = mtval;

            if aborted != 0 {
                if ret == OP_ACTION_FALLBACK_TIMEOUT {
                    return Err(OperatorFault::CycleOverrun);
                }
                return Err(OperatorFault::SandboxTrapped);
            }
            if cycles > max_cycles {
                return Err(OperatorFault::CycleOverrun);
            }
            Ok(cycles)
        }

        #[cfg(not(target_arch = "riscv32"))]
        {
            match self.mock {
                HostMockOutcome::Normal { cycles, ret } => {
                    self.last_cycles = cycles;
                    self.last_ret = ret;
                    self.last_cause = 0;
                    self.last_mepc = 0;
                    self.last_mtval = 0;
                    if cycles > max_cycles {
                        Err(OperatorFault::CycleOverrun)
                    } else {
                        Ok(cycles)
                    }
                }
                HostMockOutcome::Trapped {
                    cause,
                    mepc,
                    mtval,
                    cycles,
                } => {
                    self.last_cycles = cycles;
                    self.last_ret = OP_ACTION_FALLBACK_FAULT;
                    self.last_cause = cause;
                    self.last_mepc = mepc;
                    self.last_mtval = mtval;
                    Err(OperatorFault::SandboxTrapped)
                }
                HostMockOutcome::WatchdogTimeout { cycles } => {
                    self.last_cycles = cycles;
                    self.last_ret = OP_ACTION_FALLBACK_TIMEOUT;
                    self.last_cause = regs::MCAUSE_MACHINE_EXT_IRQ;
                    self.last_mepc = entry_addr;
                    self.last_mtval = 0;
                    Err(OperatorFault::CycleOverrun)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_save_offsets_and_constants_match_clankernpu() {
        assert_eq!(OP_SAVE_BASE, 0x3E90_4300);
        assert_eq!(OP_CTX_ADDR, 0x3E90_4100);
        assert_eq!(OP_TRAP_STACK_TOP, 0x3E90_5000);
        assert_eq!(OP_SANDBOX_STACK, 0x3E90_5400);
        assert_eq!(size_of::<OpSaveState>(), 256);

        assert_eq!(offset_of!(OpSaveState, sp), 0x00);
        assert_eq!(offset_of!(OpSaveState, ra), 0x04);
        assert_eq!(offset_of!(OpSaveState, s), 0x08);
        assert_eq!(offset_of!(OpSaveState, gp), 0x38);
        assert_eq!(offset_of!(OpSaveState, tp), 0x3C);
        assert_eq!(offset_of!(OpSaveState, entry), 0x40);
        assert_eq!(offset_of!(OpSaveState, start), 0x44);
        assert_eq!(offset_of!(OpSaveState, end), 0x48);
        assert_eq!(offset_of!(OpSaveState, active), 0x4C);
        assert_eq!(offset_of!(OpSaveState, ret), 0x50);
        assert_eq!(offset_of!(OpSaveState, aborted), 0x54);
        assert_eq!(offset_of!(OpSaveState, cause), 0x58);
        assert_eq!(offset_of!(OpSaveState, mepc), 0x5C);
        assert_eq!(offset_of!(OpSaveState, mtval), 0x60);
        assert_eq!(offset_of!(OpSaveState, timer_state), 0x80);
    }

    #[test]
    fn trap_decision_watchdog_and_sandbox_hook_paths() {
        assert_eq!(compute_watchdog_ticks(120_000, 2), 30_064);
        assert!(compute_watchdog_ticks(0, 2) >= 1);

        let abort_pc = 0x8400_1200;
        // Active sync exception -> aborts to op_abort_leave with FAULT reason
        let d_sync = decide_op_trap(2, 0x8418_0040, true, abort_pc, 0, 0x0013);
        assert_eq!(d_sync.resume_pc, abort_pc);
        assert!(d_sync.aborted);
        assert_eq!(d_sync.abort_ret, OP_ACTION_FALLBACK_FAULT);
        assert_eq!(d_sync.complete_claim, None);

        // Active Timer1 watchdog IRQ (src=19 -> hw claim=20) -> stops timer1, completes claim, aborts with TIMEOUT
        let d_wdt = decide_op_trap(
            regs::MCAUSE_MACHINE_EXT_IRQ,
            0x8418_0080,
            true,
            abort_pc,
            20,
            0,
        );
        assert_eq!(d_wdt.resume_pc, abort_pc);
        assert!(d_wdt.aborted);
        assert_eq!(d_wdt.abort_ret, OP_ACTION_FALLBACK_TIMEOUT);
        assert!(d_wdt.stop_timer1);
        assert_eq!(d_wdt.complete_claim, Some(20));

        // Idle sync exception on 16-bit compressed insn -> steps +2
        let d_idle = decide_op_trap(2, 0x8400_0200, false, abort_pc, 0, 0x0001);
        assert_eq!(d_idle.resume_pc, 0x8400_0202);
        assert!(!d_idle.aborted);

        // OperatorSandboxHook behavior
        let mut hook = Hart6SandboxHook::with_mock(HostMockOutcome::Normal { cycles: 500, ret: 1 });
        assert!(!hook.trap_installed);
        assert!(hook.run_sandbox(0, 0x8418_0040, 1000) == Ok(500));
        assert!(hook.trap_installed);
        assert!(hook.run_sandbox(0, 0x8418_0040, 200) == Err(OperatorFault::CycleOverrun));
        assert!(hook.run_sandbox(0, 0x8418_0040, 0) == Err(OperatorFault::BudgetTooLarge));
        assert!(hook.run_sandbox(0, 0x8418_0040, OP_MAX_CYCLES + 1) == Err(OperatorFault::BudgetTooLarge));
        assert!(hook.run_sandbox(4, 0x8418_0040, 1000) == Err(OperatorFault::InvalidSlot));
        assert!(hook.run_sandbox(0, 0x8418_8040, 1000) == Err(OperatorFault::EntryOutOfBounds));
        assert!(hook.run_sandbox(0, 0x8418_0042, 1000) == Err(OperatorFault::EntryOutOfBounds));

        hook.set_mock(HostMockOutcome::Trapped {
            cause: 5,
            mepc: 0x8418_0100,
            mtval: 0xDEAD_0000,
            cycles: 320,
        });
        assert!(hook.run_sandbox(0, 0x8418_0040, 1000) == Err(OperatorFault::SandboxTrapped));
        assert_eq!(hook.last_cause, 5);
        assert_eq!(hook.last_mepc, 0x8418_0100);
        assert_eq!(hook.last_mtval, 0xDEAD_0000);

        hook.set_mock(HostMockOutcome::WatchdogTimeout { cycles: 1005 });
        assert!(hook.run_sandbox(0, 0x8418_0040, 1000) == Err(OperatorFault::CycleOverrun));
        assert_eq!(hook.last_ret, OP_ACTION_FALLBACK_TIMEOUT);
    }
}
