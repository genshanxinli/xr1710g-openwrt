//! Hart 6 Governance Core: Operator Scheduler, BYPASS Fault Circuit Breaker,
//! and AOT 4x32 KiB Slot Loader/Verifier & Sandbox Trigger
//! (host-shared source slots `0x84180000..0x841A0000` -> NPU-private execution slots `0x841D0000..0x841F0000`).
//!
//! Strictly deterministic: 0 runtime AI/inference code, `#![no_std]`, `#![forbid(unsafe_code)]`.

use npu_hal_iface::{regs, CacheOps, CycleCounter, MmioOps};

use crate::dp_arena::{
    DpArena, DpArenaErr, DpArenaSlot, AOT_POOL_SLOT_COUNT, AOT_POOL_SLOT_SIZE,
    AOT_POOL_TOTAL_BYTES, DP_ARENA_END, DP_ARENA_S4_SIZE, NPU_BUFFER_SRAM_BUDGET_BYTES,
    NPU_DATA_SRAM_BUDGET_BYTES,
};
use crate::tlm::{TlmRing, LANE_BYPASS, LANE_OPERATOR};

pub const OP_SLOT_MAGIC: u32 = 0x3241_504F; // "OPA2"
pub const OP_VERIFY_MAGIC: u32 = 0x4656_504F; // "OPVF"
pub const OP_SLOT_HEADER_BYTES: u32 = 64;
pub const OP_OPA2_HDR_BYTES: u32 = 128;
pub const OP_OPA2_CODE_OFF: u32 = 0x0100;
pub const OP_OPA2_RODATA_OFF: u32 = 0x7000;
pub const OP_OPA2_VERIFIER_PROFILE: u32 = 0x0001_0001;
pub const OP_OPA2_ABI_MAJOR: u16 = 2;
pub const OP_OPA2_ABI_MINOR: u16 = 12;
pub const OP_OPA2_MAX_INSNS: u32 = 1024;
pub const OP_OPA2_MAX_LOOP_DEPTH: u32 = 4;
pub const OP_OPA2_PKT_CAP: u32 = 256;
pub const OP_MAX_CODE_SIZE: u32 = 0x6F00;
pub const OP_MAX_RODATA_SIZE: u32 = 0x1000;
pub const OP_MAX_CYCLES: u32 = 120_000;
pub const OP_MAX_STACK: u32 = 512;
pub const OP_SLOT_COUNT: usize = regs::OP_SLOT_COUNT; // 4
pub const OP_SLOT_WORDS: usize = (regs::OP_SLOT_SIZE as usize) / 4; // 8192 words = 32 KiB
pub const MIB14_FAULT_HART6_BYPASS: u32 = 1 << 6;

/// `IDEA-NPU-20` thermal feedforward guard constants (aligned 1:1 with `w3` / `npu-abi-spec::mib`).
///
/// Effective temperature follows `eff_temp = real_temp - 15°C` (`THERMAL_FF_DELTA_MC = 15_000 mC`):
/// - Pause non-critical operators at `eff_temp >= 75,000 mC` (real `90°C`, well below `95°C` passive).
/// - Resume normal scheduling at `eff_temp <= 65,000 mC` (real `80°C`, `10°C` hysteresis band).
/// - NPU clock stays permanently locked at `800 MHz` (`IDEA-NPU-15`/`IDEA-PWR-22` double-locked OFF).
pub const THERMAL_FF_NPU_CLK_LOCKED_MHZ: u32 = 800;
pub const THERMAL_FF_MIB15_MAGIC: u32 = crate::w3::W3_MIB_MAGIC;
pub const THERMAL_FF_MIB15_MAGIC_SHIFT: u32 = 16;
pub const THERMAL_FF_MIB15_FLAG_PAUSE_NONCRIT: u32 = crate::w3::W3_MIB_FLAG_THERMAL_PAUSE_NONCRIT;
pub const THERMAL_FF_DELTA_MC: i32 = 15_000;
pub const THERMAL_FF_PAUSE_EFF_MC: i32 = 75_000;
pub const THERMAL_FF_RESUME_EFF_MC: i32 = 65_000;

/// NPU-private AOT operator execution slots (4 x 32 KiB = `0x841D_0000..0x841F_0000`),
/// strictly isolated from host-writable shared `regs::OP_SLOT_BASE` (`0x8418_0000..0x841A_0000`)
/// to eliminate post-verification TOCTOU.
pub const OP_EXEC_PRIVATE_BASE: u32 = 0x841D_0000;
pub const OP_EXEC_PRIVATE_UNCACHED_BASE: u32 = OP_EXEC_PRIVATE_BASE - regs::NPU_ADDR_MASK; // 0x441D_0000
pub const OP_EXEC_PRIVATE_END: u32 =
    OP_EXEC_PRIVATE_BASE + (OP_SLOT_COUNT as u32) * regs::OP_SLOT_SIZE; // 0x841F_0000

/// Hart 6 AOT sandbox context window (`a0` initial provenance) and relocated `OP_SAVE` boundary.
pub const OP_CTX_ADDR: u32 = 0x3E90_4900;
pub const OP_SAVE_BASE: u32 = 0x3E90_4000;
pub const OP_CTX_SIZE: u32 = 0x200; // 512 bytes: 0x3E90_4900..0x3E90_4B00

// Bitmap words covering all 16-bit halfword offsets in OP_MAX_CODE_SIZE (0x6F00 / 2 = 14208 bits -> 444 u32 words).
const INSN_BITMAP_WORDS: usize = ((OP_MAX_CODE_SIZE as usize / 2) + 31) / 32;

const _: () = {
    assert!(regs::OP_SLOT_SIZE == 0x8000);
    assert!(OP_SLOT_WORDS == 8192);
    assert!(OP_EXEC_PRIVATE_BASE == 0x841D_0000);
    assert!(OP_EXEC_PRIVATE_UNCACHED_BASE == 0x441D_0000);
    assert!(OP_EXEC_PRIVATE_END == 0x841F_0000);
    assert!(OP_SAVE_BASE + 0x800 <= OP_CTX_ADDR);
    assert!(OP_CTX_SIZE == 0x200);
    // CANON-021 / 6C compile-time invariants: 4x32 KiB == S4 (128 KiB), zero overlap with DP_Arena.
    assert!(OP_SLOT_COUNT == AOT_POOL_SLOT_COUNT);
    assert!(regs::OP_SLOT_SIZE == AOT_POOL_SLOT_SIZE);
    assert!((OP_SLOT_COUNT as u32) * regs::OP_SLOT_SIZE == DP_ARENA_S4_SIZE);
    assert!(AOT_POOL_TOTAL_BYTES == DP_ARENA_S4_SIZE);
    assert!(OP_EXEC_PRIVATE_BASE >= DP_ARENA_END);
    assert!(NPU_BUFFER_SRAM_BUDGET_BYTES == 14_240);
    assert!(NPU_DATA_SRAM_BUDGET_BYTES == 14_208);
    // W3-02 (`IDEA-NPU-20`) thermal feedforward & MIB15 alignment invariants.
    assert!(THERMAL_FF_NPU_CLK_LOCKED_MHZ == 800);
    assert!(THERMAL_FF_DELTA_MC == 15_000);
    assert!(THERMAL_FF_PAUSE_EFF_MC == 75_000);
    assert!(THERMAL_FF_RESUME_EFF_MC == 65_000);
    assert!(THERMAL_FF_RESUME_EFF_MC < THERMAL_FF_PAUSE_EFF_MC);
    assert!(THERMAL_FF_PAUSE_EFF_MC - THERMAL_FF_RESUME_EFF_MC == 10_000);
    assert!(THERMAL_FF_MIB15_MAGIC == crate::w3::W3_MIB_MAGIC);
    assert!((THERMAL_FF_MIB15_FLAG_PAUSE_NONCRIT & crate::w3::W3_MIB_VALID_FLAGS) != 0);
};

/// Thermal feedforward state for non-critical Hart 6/7 operators (`IDEA-NPU-20`).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ThermalFeedforwardState {
    Normal = 0,
    PausedNonCritical = 1,
}

/// Pure-safe `IDEA-NPU-20` thermal feedforward guard.
///
/// Pauses only non-critical background operators (AOT micro-operators, TR-471 synthetic bench)
/// when `eff_temp_mc >= 75,000 mC` or Host sets `MIB15` bit 6 (`magic = 0x5733`), and NEVER
/// pauses the Wi-Fi 7 / 10G datapath cores (Harts 1..5). NPU clock remains locked at `800 MHz`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ThermalFeedforwardGuard {
    state: ThermalFeedforwardState,
    pause_entries: u32,
    resume_count: u32,
    host_mib15_paused: bool,
    last_eff_temp_mc: i32,
    npu_clk_mhz: u32,
}

impl ThermalFeedforwardGuard {
    pub const fn new() -> Self {
        Self {
            state: ThermalFeedforwardState::Normal,
            pause_entries: 0,
            resume_count: 0,
            host_mib15_paused: false,
            last_eff_temp_mc: 0,
            npu_clk_mhz: THERMAL_FF_NPU_CLK_LOCKED_MHZ,
        }
    }

    #[inline(always)]
    pub const fn decode_host_mib15_pause(host_mib15_val: u32) -> bool {
        ((host_mib15_val >> THERMAL_FF_MIB15_MAGIC_SHIFT) == THERMAL_FF_MIB15_MAGIC)
            && ((host_mib15_val & THERMAL_FF_MIB15_FLAG_PAUSE_NONCRIT) != 0)
    }

    #[inline]
    pub fn evaluate(&mut self, eff_temp_mc: i32, host_mib15_val: u32) -> ThermalFeedforwardState {
        let host_pause = Self::decode_host_mib15_pause(host_mib15_val);
        self.host_mib15_paused = host_pause;
        self.last_eff_temp_mc = eff_temp_mc;
        self.npu_clk_mhz = THERMAL_FF_NPU_CLK_LOCKED_MHZ;

        match self.state {
            ThermalFeedforwardState::Normal => {
                if host_pause || eff_temp_mc >= THERMAL_FF_PAUSE_EFF_MC {
                    self.state = ThermalFeedforwardState::PausedNonCritical;
                    self.pause_entries = self.pause_entries.saturating_add(1);
                }
            }
            ThermalFeedforwardState::PausedNonCritical => {
                if !host_pause && eff_temp_mc <= THERMAL_FF_RESUME_EFF_MC {
                    self.state = ThermalFeedforwardState::Normal;
                    self.resume_count = self.resume_count.saturating_add(1);
                }
            }
        }
        self.state
    }

    /// Evaluate from raw junction temperature (`real_temp_mc`), applying `eff_temp = real_temp - 15°C`.
    #[inline]
    pub fn evaluate_real_temp(
        &mut self,
        real_temp_mc: i32,
        host_mib15_val: u32,
    ) -> ThermalFeedforwardState {
        let eff_temp_mc = real_temp_mc.saturating_sub(THERMAL_FF_DELTA_MC);
        self.evaluate(eff_temp_mc, host_mib15_val)
    }

    #[inline(always)]
    pub const fn state(&self) -> ThermalFeedforwardState {
        self.state
    }

    #[inline(always)]
    pub const fn pause_entries(&self) -> u32 {
        self.pause_entries
    }

    #[inline(always)]
    pub const fn resume_count(&self) -> u32 {
        self.resume_count
    }

    #[inline(always)]
    pub const fn host_mib15_paused(&self) -> bool {
        self.host_mib15_paused
    }

    #[inline(always)]
    pub const fn last_eff_temp_mc(&self) -> i32 {
        self.last_eff_temp_mc
    }

    #[inline(always)]
    pub const fn npu_clk_mhz(&self) -> u32 {
        self.npu_clk_mhz
    }

    #[inline(always)]
    pub const fn allows_noncritical_aot(&self) -> bool {
        matches!(self.state, ThermalFeedforwardState::Normal)
    }

    #[inline(always)]
    pub const fn allows_tr471_bench(&self) -> bool {
        matches!(self.state, ThermalFeedforwardState::Normal)
    }

    /// Wi-Fi 7 / 10G datapath cores (Harts 1..5) are permanently exempt from thermal pause.
    #[inline(always)]
    pub const fn allows_wifi7_10g_datapath(&self) -> bool {
        true
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum BypassState {
    Normal = 0,
    Degraded = 1,
    BypassActive = 2,
    Recovering = 3,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum OperatorFault {
    InvalidSlot,
    BadMagic,
    BadVerifyMagic,
    CodeTooLarge,
    RodataTooLarge,
    BudgetTooLarge,
    StackTooLarge,
    EntryOutOfBounds,
    ChecksumMismatch,
    CanaryCorrupted,
    CycleOverrun,
    SandboxTrapped,
    FaultInjected,
    Bypassed,
    IllegalInstruction,
    VerifyZeroFailed,
}

/// Combined error for `6C` AOT micro-operator pool operations coordinated with `DP_Arena` `S4`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AotPoolErr {
    Arena(DpArenaErr),
    Operator(OperatorFault),
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct OperatorSlotMeta {
    pub slot_id: u8,
    pub loaded: bool,
    pub verified: bool,
    pub enabled: bool,
    pub program_id: u32,
    pub generation: u32,
    pub code_size: u32,
    pub rodata_size: u32,
    pub entry_offset: u32,
    pub max_cycles: u32,
    pub max_stack: u32,
    pub checksum: u32,
    pub exec_count: u32,
    pub last_cycles: u32,
}

impl OperatorSlotMeta {
    const fn empty(slot_id: u8) -> Self {
        Self {
            slot_id,
            loaded: false,
            verified: false,
            enabled: false,
            program_id: 0,
            generation: 0,
            code_size: 0,
            rodata_size: 0,
            entry_offset: 0,
            max_cycles: 0,
            max_stack: 0,
            checksum: 0,
            exec_count: 0,
            last_cycles: 0,
        }
    }
}

/// Zero-unsafe sandbox execution hook implemented by Neon 2 HAL or simulator.
pub trait OperatorSandboxHook {
    fn run_sandbox(
        &mut self,
        slot_id: u8,
        entry_addr: u32,
        max_cycles: u32,
    ) -> Result<u32, OperatorFault>;
}

pub struct NullSandboxHook;

impl OperatorSandboxHook for NullSandboxHook {
    #[inline]
    fn run_sandbox(&mut self, _slot_id: u8, _entry_addr: u32, _max_cycles: u32) -> Result<u32, OperatorFault> {
        Ok(0)
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct BypassStats {
    pub state: BypassState,
    pub consecutive_faults: u32,
    pub total_faults: u32,
    pub bypass_entries: u32,
    pub last_fault: Option<OperatorFault>,
}

/// Maximum distinct CFG join-point offsets tracked per slot during fixed-point dataflow verification.
const MAX_CFG_JOIN_POINTS: usize = 32;
/// Maximum fixed-point dataflow iterations before fail-closed rejection.
const MAX_CFG_FIXEDPOINT_ITERS: usize = 64;

pub struct OperatorGovernance {
    slots: [OperatorSlotMeta; OP_SLOT_COUNT],
    rr_cursor: usize,
    fault_threshold: u32,
    consecutive_faults: u32,
    total_faults: u32,
    bypass_entries: u32,
    state: BypassState,
    last_fault: Option<OperatorFault>,
    /// NPU-private staging buffer (lives in `.dram_bss`, isolated from host shared slot DRAM)
    /// to eliminate TOCTOU between verification and execution publish.
    staging: [u32; OP_SLOT_WORDS],
    /// Private instruction-start boundary bitmap used by static RV32IMC verification.
    insn_bitmap: [u32; INSN_BITMAP_WORDS],
    /// Private CFG join-point tables (in `.dram_bss`, zero Hart 6 stack growth).
    cfg_target_rel: [u16; MAX_CFG_JOIN_POINTS],
    cfg_target_visited: [bool; MAX_CFG_JOIN_POINTS],
    cfg_target_in: [[RegState; 32]; MAX_CFG_JOIN_POINTS],
    /// Slot ID currently held in `staging` after successful verification.
    staged_slot: Option<u8>,
    /// Number of operator ticks skipped cleanly due to `ThermalFeedforwardGuard::PausedNonCritical`.
    thermal_pause_skips: u32,
}

#[inline]
const fn sign_extend(val: u32, bits: u32) -> i32 {
    let shift = 32 - bits;
    ((val << shift) as i32) >> shift
}

/// Fail-closed static pointer provenance tracked per RV32 register during verification.
///
/// Only explicit, non-aliased pointers into `OP_CTX` (`a0`), `OP_SANDBOX_STACK` (`sp`),
/// or read-only `SlotPtr` (from `AUIPC` into own `rodata`) may be dereferenced.
/// `Unknown` (after branches, loads, or non-affine ALU) and `Const(_)` are strictly rejected
/// as base registers for all `LOAD`/`STORE` instructions.
#[repr(C, u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
enum RegState {
    Unknown = 0,
    Const(u32),
    OpCtx(i32),
    Stack(i32),
    SlotPtr(u32),
}

/// Rejects upper-20-bit constant prefixes (`lui`/`c.lui`) that target SoC MMIO/HIF, SRAM, or NPU DRAM.
#[inline]
const fn is_forbidden_upper_prefix(imm_u: u32) -> bool {
    let page = imm_u & 0xFFFF_F000;
    if page >= 0x0C00_0000 && page < 0x3000_0000 {
        return true;
    }
    if page >= 0x3E90_0000 && page < 0x3E92_0000 {
        return true;
    }
    if (page >= 0x8400_0000 && page < 0x8420_0000) || (page >= 0x4400_0000 && page < 0x4420_0000) {
        return true;
    }
    false
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum InsnFlow {
    Fallthrough,
    /// Conditional branch: falls through AND jumps to relative byte offset `target`.
    Branch(u32),
    /// Unconditional jump: jumps to relative byte offset `target` (no fallthrough).
    Jump(u32),
    /// Return (`ret` / `c.jr x1`): terminates control flow.
    Return,
}

#[inline]
fn join_reg_state(a: RegState, b: RegState) -> RegState {
    if a == b {
        a
    } else {
        RegState::Unknown
    }
}

#[inline]
fn find_cfg_target(targets: &[u16; MAX_CFG_JOIN_POINTS], count: usize, rel: u16) -> Option<usize> {
    let lim = if count < MAX_CFG_JOIN_POINTS {
        count
    } else {
        MAX_CFG_JOIN_POINTS
    };
    let mut i = 0usize;
    while i < lim {
        if let Some(&t) = targets.get(i) {
            if t == rel {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[inline]
fn register_cfg_target(
    targets: &mut [u16; MAX_CFG_JOIN_POINTS],
    count: &mut usize,
    rel: u16,
) -> Result<usize, OperatorFault> {
    if let Some(idx) = find_cfg_target(targets, *count, rel) {
        return Ok(idx);
    }
    if *count >= MAX_CFG_JOIN_POINTS {
        return Err(OperatorFault::IllegalInstruction);
    }
    let idx = *count;
    if let Some(slot) = targets.get_mut(idx) {
        *slot = rel;
        *count += 1;
        Ok(idx)
    } else {
        Err(OperatorFault::IllegalInstruction)
    }
}

#[inline]
fn merge_cfg_state(
    visited: &mut bool,
    dst: &mut [RegState; 32],
    incoming: &[RegState; 32],
) -> bool {
    if !*visited {
        *visited = true;
        *dst = *incoming;
        return true;
    }
    let mut changed = false;
    let mut r = 0usize;
    while r < 32 {
        let joined = join_reg_state(dst[r], incoming[r]);
        if joined != dst[r] {
            dst[r] = joined;
            changed = true;
        }
        r += 1;
    }
    changed
}

/// Evaluates one RV32IMC instruction at relative byte offset `rel` within `code_offset..code_offset+code_size`.
///
/// Enforces the full opcode whitelist (including `rd != 1`, `LUI` forbidden prefixes, `AUIPC` slot bounds,
/// and `JALR == ret` / `c.jr == ra`), updates `reg_state` with fail-closed pointer provenance,
/// validates memory accesses when `check_mem` is true, and returns `(insn_len, InsnFlow)`.
#[allow(clippy::too_many_arguments)]
fn eval_insn_state(
    staging: &[u32; OP_SLOT_WORDS],
    slot_exec_base: u32,
    slot_exec_end: u32,
    code_offset: u32,
    code_size: u32,
    rel: u32,
    reg_state: &mut [RegState; 32],
    check_mem: bool,
    max_stack: u32,
    own_rodata_start: u32,
    own_rodata_end: u32,
) -> Result<(u32, InsnFlow), OperatorFault> {
    let h0 = read_staging_u16(staging, code_offset + rel);
    let low2 = h0 & 0x0003;

    if low2 == 0x0003 {
        // 32-bit instruction (reject >=48-bit encodings where bits [4:0] == 0b11111)
        if (h0 & 0x001F) == 0x001F || rel + 4 > code_size {
            return Err(OperatorFault::IllegalInstruction);
        }
        let h1 = read_staging_u16(staging, code_offset + rel + 2);
        let insn = (h0 as u32) | ((h1 as u32) << 16);
        let opcode = insn & 0x7F;
        let rd = ((insn >> 7) & 0x1F) as usize;
        let funct3 = (insn >> 12) & 0x07;
        let rs1 = ((insn >> 15) & 0x1F) as usize;
        let rs2 = ((insn >> 20) & 0x1F) as usize;
        let funct7 = (insn >> 25) & 0x7F;

        let flow = match opcode {
            0x37 => {
                // LUI: forbid writing x1 (ra) and forbid MMIO/SRAM/NPU-DRAM upper prefixes.
                if rd == 1 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                let imm_u = insn & 0xFFFF_F000;
                if is_forbidden_upper_prefix(imm_u) {
                    return Err(OperatorFault::IllegalInstruction);
                }
                reg_set(reg_state, rd, RegState::Const(imm_u));
                InsnFlow::Fallthrough
            }
            0x17 => {
                // AUIPC: forbid writing x1 (ra) and restrict target to this slot's 32 KiB window.
                if rd == 1 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                let imm_u = insn & 0xFFFF_F000;
                let pc = slot_exec_base.wrapping_add(code_offset).wrapping_add(rel);
                let target = pc.wrapping_add(imm_u);
                if target < slot_exec_base || target >= slot_exec_end {
                    return Err(OperatorFault::IllegalInstruction);
                }
                reg_set(reg_state, rd, RegState::SlotPtr(target));
                InsnFlow::Fallthrough
            }
            0x6F => {
                // JAL: forbid writing x1 (ra); non-zero rd receives link PC (Unknown).
                if rd == 1 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                if rd != 0 {
                    reg_set(reg_state, rd, RegState::Unknown);
                }
                let t = (rel as i32)
                    .checked_add(decode_j_imm(insn))
                    .ok_or(OperatorFault::IllegalInstruction)?;
                if t < 0 || (t as u32) >= code_size || (t & 1) != 0 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                InsnFlow::Jump(t as u32)
            }
            0x67 => {
                // JALR: only canonical `ret` (`jalr x0, 0(x1)` == 0x0000_8067) permitted.
                if insn != 0x0000_8067 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                InsnFlow::Return
            }
            0x63 => {
                // BRANCH: beq(0), bne(1), blt(4), bge(5), bltu(6), bgeu(7)
                if funct3 == 2 || funct3 == 3 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                let t = (rel as i32)
                    .checked_add(decode_b_imm(insn))
                    .ok_or(OperatorFault::IllegalInstruction)?;
                if t < 0 || (t as u32) >= code_size || (t & 1) != 0 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                InsnFlow::Branch(t as u32)
            }
            0x03 => {
                // LOAD: lb(0), lh(1), lw(2), lbu(4), lhu(5) — fail-closed provenance check.
                if rd == 1 || rs1 == 0 || rs1 == 1 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                let access_size = match funct3 {
                    0 | 4 => 1u32,
                    1 | 5 => 2u32,
                    2 => 4u32,
                    _ => return Err(OperatorFault::IllegalInstruction),
                };
                if check_mem {
                    let imm = sign_extend(insn >> 20, 12);
                    check_mem_access(
                        reg_get(reg_state, rs1),
                        imm,
                        access_size,
                        false,
                        max_stack,
                        own_rodata_start,
                        own_rodata_end,
                    )?;
                }
                reg_set(reg_state, rd, RegState::Unknown);
                InsnFlow::Fallthrough
            }
            0x23 => {
                // STORE: sb(0), sh(1), sw(2) — fail-closed provenance check (rodata read-only).
                if rs1 == 0 || rs1 == 1 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                let access_size = match funct3 {
                    0 => 1u32,
                    1 => 2u32,
                    2 => 4u32,
                    _ => return Err(OperatorFault::IllegalInstruction),
                };
                if check_mem {
                    let imm_raw = ((insn >> 25) << 5) | ((insn >> 7) & 0x1F);
                    let imm = sign_extend(imm_raw, 12);
                    check_mem_access(
                        reg_get(reg_state, rs1),
                        imm,
                        access_size,
                        true,
                        max_stack,
                        0,
                        0,
                    )?;
                }
                InsnFlow::Fallthrough
            }
            0x13 => {
                // OP-IMM: affine offset propagation only on ADDI; shifts/bitwise/compare strip pointer provenance.
                if rd == 1 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                let imm_i = sign_extend(insn >> 20, 12);
                let imm = imm_i as u32;
                let shamt = (insn >> 20) & 0x1F;
                let src = reg_get(reg_state, rs1);
                let next = match funct3 {
                    0 => add_imm_state(src, imm_i),
                    1 => {
                        if funct7 != 0 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        match src {
                            RegState::Const(b) => RegState::Const(b.wrapping_shl(shamt)),
                            _ => RegState::Unknown,
                        }
                    }
                    2 => match src {
                        RegState::Const(b) => RegState::Const(u32::from((b as i32) < imm_i)),
                        _ => RegState::Unknown,
                    },
                    3 => match src {
                        RegState::Const(b) => RegState::Const(u32::from(b < imm)),
                        _ => RegState::Unknown,
                    },
                    4 => match src {
                        RegState::Const(b) => RegState::Const(b ^ imm),
                        _ => RegState::Unknown,
                    },
                    5 => {
                        if funct7 == 0x00 {
                            match src {
                                RegState::Const(b) => RegState::Const(b.wrapping_shr(shamt)),
                                _ => RegState::Unknown,
                            }
                        } else if funct7 == 0x20 {
                            match src {
                                RegState::Const(b) => {
                                    RegState::Const(((b as i32).wrapping_shr(shamt)) as u32)
                                }
                                _ => RegState::Unknown,
                            }
                        } else {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                    }
                    6 => match src {
                        RegState::Const(b) => RegState::Const(b | imm),
                        _ => RegState::Unknown,
                    },
                    7 => match src {
                        RegState::Const(b) => RegState::Const(b & imm),
                        _ => RegState::Unknown,
                    },
                    _ => return Err(OperatorFault::IllegalInstruction),
                };
                reg_set(reg_state, rd, next);
                InsnFlow::Fallthrough
            }
            0x33 => {
                // OP (RV32I + RV32M): forbid arithmetic aliasing of pointer regions; only Const+Const
                // or identity `add rd, ptr, x0` preserves provenance.
                if rd == 1 {
                    return Err(OperatorFault::IllegalInstruction);
                }
                let valid_op = match funct7 {
                    0x00 | 0x01 => true,
                    0x20 => funct3 == 0 || funct3 == 5,
                    _ => false,
                };
                if !valid_op {
                    return Err(OperatorFault::IllegalInstruction);
                }
                let next = match (reg_get(reg_state, rs1), reg_get(reg_state, rs2)) {
                    (RegState::Const(a), RegState::Const(b)) => match (funct7, funct3) {
                        (0x00, 0) => RegState::Const(a.wrapping_add(b)),
                        (0x20, 0) => RegState::Const(a.wrapping_sub(b)),
                        (0x00, 1) => RegState::Const(a.wrapping_shl(b & 0x1F)),
                        (0x00, 2) => RegState::Const(u32::from((a as i32) < (b as i32))),
                        (0x00, 3) => RegState::Const(u32::from(a < b)),
                        (0x00, 4) => RegState::Const(a ^ b),
                        (0x00, 5) => RegState::Const(a.wrapping_shr(b & 0x1F)),
                        (0x20, 5) => {
                            RegState::Const(((a as i32).wrapping_shr(b & 0x1F)) as u32)
                        }
                        (0x00, 6) => RegState::Const(a | b),
                        (0x00, 7) => RegState::Const(a & b),
                        (0x01, 0) => RegState::Const(a.wrapping_mul(b)),
                        _ => RegState::Unknown,
                    },
                    (ptr, RegState::Const(0)) | (RegState::Const(0), ptr)
                        if funct7 == 0x00 && funct3 == 0 =>
                    {
                        ptr
                    }
                    _ => RegState::Unknown,
                };
                reg_set(reg_state, rd, next);
                InsnFlow::Fallthrough
            }
            // Reject SYSTEM (0x73: CSR/ecall/ebreak/mret/sret/wfi), MISC-MEM (0x0F),
            // Custom opcodes (0x0B/0x2B/0x5B/0x7B incl. Andes cctl), AMO (0x2F), FP, etc.
            _ => return Err(OperatorFault::IllegalInstruction),
        };
        Ok((4, flow))
    } else {
        // 16-bit RVC compressed instruction
        if h0 == 0x0000 || h0 == 0x9002 {
            // c.illegal / c.ebreak
            return Err(OperatorFault::IllegalInstruction);
        }
        let funct3 = (h0 >> 13) & 0x07;
        let flow = match low2 {
            0b00 => {
                // Quadrant 0: only c.addi4spn(0), c.lw(2), c.sw(6)
                match funct3 {
                    0b000 => {
                        if ((h0 >> 5) & 0xFF) == 0 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        let rd = 8 + (((h0 >> 2) & 0x07) as usize);
                        let nzuimm = decode_c_addi4spn_uimm(h0);
                        let next = match reg_get(reg_state, 2) {
                            RegState::Stack(off) => match off.checked_add(nzuimm as i32) {
                                Some(v) => RegState::Stack(v),
                                None => RegState::Unknown,
                            },
                            _ => RegState::Unknown,
                        };
                        reg_set(reg_state, rd, next);
                        InsnFlow::Fallthrough
                    }
                    0b010 => {
                        let rs1 = 8 + (((h0 >> 7) & 0x07) as usize);
                        let rd = 8 + (((h0 >> 2) & 0x07) as usize);
                        if check_mem {
                            let uimm = (((h0 >> 5) & 1) as u32) << 6
                                | (((h0 >> 10) & 0x7) as u32) << 3
                                | (((h0 >> 6) & 1) as u32) << 2;
                            check_mem_access(
                                reg_get(reg_state, rs1),
                                uimm as i32,
                                4,
                                false,
                                max_stack,
                                own_rodata_start,
                                own_rodata_end,
                            )?;
                        }
                        reg_set(reg_state, rd, RegState::Unknown);
                        InsnFlow::Fallthrough
                    }
                    0b110 => {
                        let rs1 = 8 + (((h0 >> 7) & 0x07) as usize);
                        if check_mem {
                            let uimm = (((h0 >> 5) & 1) as u32) << 6
                                | (((h0 >> 10) & 0x7) as u32) << 3
                                | (((h0 >> 6) & 1) as u32) << 2;
                            check_mem_access(
                                reg_get(reg_state, rs1),
                                uimm as i32,
                                4,
                                true,
                                max_stack,
                                0,
                                0,
                            )?;
                        }
                        InsnFlow::Fallthrough
                    }
                    _ => return Err(OperatorFault::IllegalInstruction),
                }
            }
            0b01 => {
                // Quadrant 1
                let rd = ((h0 >> 7) & 0x1F) as usize;
                match funct3 {
                    0b000 => {
                        if rd == 1 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        if rd != 0 {
                            let imm_raw = ((((h0 >> 12) & 1) as u32) << 5)
                                | (((h0 >> 2) & 0x1F) as u32);
                            let imm_i = sign_extend(imm_raw, 6);
                            let next = add_imm_state(reg_get(reg_state, rd), imm_i);
                            reg_set(reg_state, rd, next);
                        }
                        InsnFlow::Fallthrough
                    }
                    0b001 => {
                        // c.jal implicitly overwrites x1 (ra) -> reject
                        return Err(OperatorFault::IllegalInstruction);
                    }
                    0b010 => {
                        if rd == 1 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        let imm_raw = ((((h0 >> 12) & 1) as u32) << 5)
                            | (((h0 >> 2) & 0x1F) as u32);
                        reg_set(
                            reg_state,
                            rd,
                            RegState::Const(sign_extend(imm_raw, 6) as u32),
                        );
                        InsnFlow::Fallthrough
                    }
                    0b011 => {
                        let nz = ((h0 >> 12) & 1) | ((h0 >> 2) & 0x1F);
                        if rd == 0 || rd == 1 || nz == 0 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        if rd == 2 {
                            let imm_i = decode_c_addi16sp_imm(h0);
                            let next = add_imm_state(reg_get(reg_state, 2), imm_i);
                            reg_set(reg_state, 2, next);
                        } else {
                            let imm_raw = ((((h0 >> 12) & 1) as u32) << 5)
                                | (((h0 >> 2) & 0x1F) as u32);
                            let imm = (sign_extend(imm_raw, 6) as u32) << 12;
                            if is_forbidden_upper_prefix(imm) {
                                return Err(OperatorFault::IllegalInstruction);
                            }
                            reg_set(reg_state, rd, RegState::Const(imm));
                        }
                        InsnFlow::Fallthrough
                    }
                    0b100 => {
                        let sub_op = (h0 >> 10) & 0x03;
                        let bit12 = (h0 >> 12) & 1;
                        if (sub_op == 0 || sub_op == 1 || sub_op == 3) && bit12 != 0 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        let rd_p = 8 + (((h0 >> 7) & 0x07) as usize);
                        let shamt = ((h0 >> 2) & 0x1F) as u32;
                        let next = match sub_op {
                            0 => match reg_get(reg_state, rd_p) {
                                RegState::Const(a) => RegState::Const(a.wrapping_shr(shamt)),
                                _ => RegState::Unknown,
                            },
                            1 => match reg_get(reg_state, rd_p) {
                                RegState::Const(a) => {
                                    RegState::Const(((a as i32).wrapping_shr(shamt)) as u32)
                                }
                                _ => RegState::Unknown,
                            },
                            2 => {
                                let imm_raw = ((bit12 as u32) << 5) | shamt;
                                let imm = sign_extend(imm_raw, 6) as u32;
                                match reg_get(reg_state, rd_p) {
                                    RegState::Const(a) => RegState::Const(a & imm),
                                    _ => RegState::Unknown,
                                }
                            }
                            3 => {
                                let rs2_p = 8 + (((h0 >> 2) & 0x07) as usize);
                                let op2 = (h0 >> 5) & 0x03;
                                match (
                                    reg_get(reg_state, rd_p),
                                    reg_get(reg_state, rs2_p),
                                ) {
                                    (RegState::Const(a), RegState::Const(b)) => match op2 {
                                        0 => RegState::Const(a.wrapping_sub(b)),
                                        1 => RegState::Const(a ^ b),
                                        2 => RegState::Const(a | b),
                                        3 => RegState::Const(a & b),
                                        _ => RegState::Unknown,
                                    },
                                    _ => RegState::Unknown,
                                }
                            }
                            _ => RegState::Unknown,
                        };
                        reg_set(reg_state, rd_p, next);
                        InsnFlow::Fallthrough
                    }
                    0b101 => {
                        let t = (rel as i32)
                            .checked_add(decode_cj_imm(h0))
                            .ok_or(OperatorFault::IllegalInstruction)?;
                        if t < 0 || (t as u32) >= code_size || (t & 1) != 0 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        InsnFlow::Jump(t as u32)
                    }
                    0b110 | 0b111 => {
                        let t = (rel as i32)
                            .checked_add(decode_cb_imm(h0))
                            .ok_or(OperatorFault::IllegalInstruction)?;
                        if t < 0 || (t as u32) >= code_size || (t & 1) != 0 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        InsnFlow::Branch(t as u32)
                    }
                    _ => return Err(OperatorFault::IllegalInstruction),
                }
            }
            0b10 => {
                // Quadrant 2
                let rd = ((h0 >> 7) & 0x1F) as usize;
                let rs2 = ((h0 >> 2) & 0x1F) as usize;
                let bit12 = (h0 >> 12) & 1;
                match funct3 {
                    0b000 => {
                        if bit12 != 0 || rd == 0 || rd == 1 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        let shamt = (rs2 as u32) & 0x1F;
                        let next = match reg_get(reg_state, rd) {
                            RegState::Const(a) => RegState::Const(a.wrapping_shl(shamt)),
                            _ => RegState::Unknown,
                        };
                        reg_set(reg_state, rd, next);
                        InsnFlow::Fallthrough
                    }
                    0b010 => {
                        if rd == 0 || rd == 1 {
                            return Err(OperatorFault::IllegalInstruction);
                        }
                        if check_mem {
                            let uimm = (((h0 >> 12) & 1) as u32) << 5
                                | (((h0 >> 4) & 0x07) as u32) << 2
                                | (((h0 >> 2) & 0x03) as u32) << 6;
                            check_mem_access(
                                reg_get(reg_state, 2),
                                uimm as i32,
                                4,
                                false,
                                max_stack,
                                own_rodata_start,
                                own_rodata_end,
                            )?;
                        }
                        reg_set(reg_state, rd, RegState::Unknown);
                        InsnFlow::Fallthrough
                    }
                    0b110 => {
                        if check_mem {
                            let uimm = (((h0 >> 9) & 0x0F) as u32) << 2
                                | (((h0 >> 7) & 0x03) as u32) << 6;
                            check_mem_access(
                                reg_get(reg_state, 2),
                                uimm as i32,
                                4,
                                true,
                                max_stack,
                                0,
                                0,
                            )?;
                        }
                        InsnFlow::Fallthrough
                    }
                    0b100 => {
                        if rs2 == 0 {
                            if h0 != 0x8082 {
                                return Err(OperatorFault::IllegalInstruction);
                            }
                            InsnFlow::Return
                        } else {
                            if rd == 0 || rd == 1 {
                                return Err(OperatorFault::IllegalInstruction);
                            }
                            if bit12 == 0 {
                                let v = reg_get(reg_state, rs2);
                                reg_set(reg_state, rd, v);
                            } else {
                                let next = match (
                                    reg_get(reg_state, rd),
                                    reg_get(reg_state, rs2),
                                ) {
                                    (RegState::Const(a), RegState::Const(b)) => {
                                        RegState::Const(a.wrapping_add(b))
                                    }
                                    _ => RegState::Unknown,
                                };
                                reg_set(reg_state, rd, next);
                            }
                            InsnFlow::Fallthrough
                        }
                    }
                    _ => return Err(OperatorFault::IllegalInstruction),
                }
            }
            _ => return Err(OperatorFault::IllegalInstruction),
        };
        Ok((2, flow))
    }
}

#[inline]
fn read_staging_u16(staging: &[u32; OP_SLOT_WORDS], abs_byte_off: u32) -> u16 {
    let word = match staging.get((abs_byte_off >> 2) as usize) {
        Some(&w) => w,
        None => return 0,
    };
    if (abs_byte_off & 2) == 0 {
        (word & 0xFFFF) as u16
    } else {
        (word >> 16) as u16
    }
}

#[inline]
fn reg_get(regs_s: &[RegState; 32], idx: usize) -> RegState {
    match regs_s.get(idx) {
        Some(&v) => v,
        None => RegState::Unknown,
    }
}

#[inline]
fn reg_set(regs_s: &mut [RegState; 32], idx: usize, val: RegState) {
    if idx != 0 {
        if let Some(slot) = regs_s.get_mut(idx) {
            *slot = val;
        }
    }
}

#[inline]
fn add_imm_state(base: RegState, imm: i32) -> RegState {
    match base {
        RegState::Const(b) => RegState::Const(b.wrapping_add(imm as u32)),
        RegState::OpCtx(off) => match off.checked_add(imm) {
            Some(next) => RegState::OpCtx(next),
            None => RegState::Unknown,
        },
        RegState::Stack(off) => match off.checked_add(imm) {
            Some(next) => RegState::Stack(next),
            None => RegState::Unknown,
        },
        RegState::SlotPtr(addr) => match addr.checked_add_signed(imm) {
            Some(next) => RegState::SlotPtr(next),
            None => RegState::Unknown,
        },
        RegState::Unknown => RegState::Unknown,
    }
}

#[inline]
fn check_mem_access(
    base: RegState,
    imm: i32,
    access_size: u32,
    is_store: bool,
    max_stack: u32,
    own_rodata_start: u32,
    own_rodata_end: u32,
) -> Result<(), OperatorFault> {
    let align_mask = access_size.saturating_sub(1);
    match base {
        RegState::OpCtx(off) => {
            let eff = match off.checked_add(imm) {
                Some(v) => v,
                None => return Err(OperatorFault::IllegalInstruction),
            };
            let end = match eff.checked_add(access_size as i32) {
                Some(v) => v,
                None => return Err(OperatorFault::IllegalInstruction),
            };
            // Strictly within OP_CTX [0, 0x200), never reaching out of context window.
            if eff < 0 || end > (OP_CTX_SIZE as i32) || ((eff as u32) & align_mask) != 0 {
                return Err(OperatorFault::IllegalInstruction);
            }
            Ok(())
        }
        RegState::Stack(off) => {
            let eff = match off.checked_add(imm) {
                Some(v) => v,
                None => return Err(OperatorFault::IllegalInstruction),
            };
            let end = match eff.checked_add(access_size as i32) {
                Some(v) => v,
                None => return Err(OperatorFault::IllegalInstruction),
            };
            // Strictly within [-max_stack, 0) below OP_SANDBOX_STACK (0x3E90_5C00).
            if eff < -(max_stack as i32) || end > 0 || ((eff as u32) & align_mask) != 0 {
                return Err(OperatorFault::IllegalInstruction);
            }
            Ok(())
        }
        RegState::SlotPtr(addr) if !is_store => {
            let eff = match addr.checked_add_signed(imm) {
                Some(v) => v,
                None => return Err(OperatorFault::IllegalInstruction),
            };
            let end = match eff.checked_add(access_size) {
                Some(v) => v,
                None => return Err(OperatorFault::IllegalInstruction),
            };
            if own_rodata_start >= own_rodata_end
                || eff < own_rodata_start
                || end > own_rodata_end
                || (eff & align_mask) != 0
            {
                return Err(OperatorFault::IllegalInstruction);
            }
            Ok(())
        }
        // Fail-closed: reject Unknown, raw Const(_), and any store to SlotPtr.
        _ => Err(OperatorFault::IllegalInstruction),
    }
}

#[inline]
fn decode_c_addi16sp_imm(h: u16) -> i32 {
    let v = h as u32;
    let b9 = (v >> 12) & 1;
    let b4 = (v >> 6) & 1;
    let b6 = (v >> 5) & 1;
    let b8_7 = (v >> 3) & 0x3;
    let b5 = (v >> 2) & 1;
    let raw = (b9 << 9) | (b8_7 << 7) | (b6 << 6) | (b5 << 5) | (b4 << 4);
    sign_extend(raw, 10)
}

#[inline]
fn decode_c_addi4spn_uimm(h: u16) -> u32 {
    let v = h as u32;
    let b5_4 = (v >> 11) & 0x3;
    let b9_6 = (v >> 7) & 0xF;
    let b2 = (v >> 6) & 1;
    let b3 = (v >> 5) & 1;
    (b9_6 << 6) | (b5_4 << 4) | (b3 << 3) | (b2 << 2)
}

#[inline]
fn decode_b_imm(insn: u32) -> i32 {
    let imm12 = (insn >> 31) & 1;
    let imm10_5 = (insn >> 25) & 0x3F;
    let imm4_1 = (insn >> 8) & 0x0F;
    let imm11 = (insn >> 7) & 1;
    let raw = (imm12 << 12) | (imm11 << 11) | (imm10_5 << 5) | (imm4_1 << 1);
    sign_extend(raw, 13)
}

#[inline]
fn decode_j_imm(insn: u32) -> i32 {
    let imm20 = (insn >> 31) & 1;
    let imm10_1 = (insn >> 21) & 0x3FF;
    let imm11 = (insn >> 20) & 1;
    let imm19_12 = (insn >> 12) & 0xFF;
    let raw = (imm20 << 20) | (imm19_12 << 12) | (imm11 << 11) | (imm10_1 << 1);
    sign_extend(raw, 21)
}

#[inline]
fn decode_cj_imm(h: u16) -> i32 {
    let v = h as u32;
    let b11 = (v >> 12) & 1;
    let b4 = (v >> 11) & 1;
    let b9_8 = (v >> 9) & 0x3;
    let b10 = (v >> 8) & 1;
    let b6 = (v >> 7) & 1;
    let b7 = (v >> 6) & 1;
    let b3_1 = (v >> 3) & 0x7;
    let b5 = (v >> 2) & 1;
    let raw = (b11 << 11)
        | (b10 << 10)
        | (b9_8 << 8)
        | (b7 << 7)
        | (b6 << 6)
        | (b5 << 5)
        | (b4 << 4)
        | (b3_1 << 1);
    sign_extend(raw, 12)
}

#[inline]
fn decode_cb_imm(h: u16) -> i32 {
    let v = h as u32;
    let b8 = (v >> 12) & 1;
    let b4_3 = (v >> 10) & 0x3;
    let b7_6 = (v >> 5) & 0x3;
    let b2_1 = (v >> 3) & 0x3;
    let b5 = (v >> 2) & 1;
    let raw = (b8 << 8) | (b7_6 << 6) | (b5 << 5) | (b4_3 << 3) | (b2_1 << 1);
    sign_extend(raw, 9)
}

#[inline]
fn bitmap_set(bitmap: &mut [u32; INSN_BITMAP_WORDS], rel_byte_off: u32) {
    let bit = (rel_byte_off >> 1) as usize;
    if let Some(slot) = bitmap.get_mut(bit >> 5) {
        *slot |= 1u32 << (bit & 31);
    }
}

#[inline]
fn bitmap_test(bitmap: &[u32; INSN_BITMAP_WORDS], rel_byte_off: u32) -> bool {
    let bit = (rel_byte_off >> 1) as usize;
    match bitmap.get(bit >> 5) {
        Some(&w) => (w & (1u32 << (bit & 31))) != 0,
        None => false,
    }
}

impl OperatorGovernance {
    pub const fn new(fault_threshold: u32) -> Self {
        let thresh = if fault_threshold == 0 { 1 } else { fault_threshold };
        Self {
            slots: [
                OperatorSlotMeta::empty(0),
                OperatorSlotMeta::empty(1),
                OperatorSlotMeta::empty(2),
                OperatorSlotMeta::empty(3),
            ],
            rr_cursor: 0,
            fault_threshold: thresh,
            consecutive_faults: 0,
            total_faults: 0,
            bypass_entries: 0,
            state: BypassState::Normal,
            last_fault: None,
            staging: [0u32; OP_SLOT_WORDS],
            insn_bitmap: [0u32; INSN_BITMAP_WORDS],
            cfg_target_rel: [0u16; MAX_CFG_JOIN_POINTS],
            cfg_target_visited: [false; MAX_CFG_JOIN_POINTS],
            cfg_target_in: [[RegState::Unknown; 32]; MAX_CFG_JOIN_POINTS],
            staged_slot: None,
            thermal_pause_skips: 0,
        }
    }

    /// Initialize an already-zeroed `OperatorGovernance` in `.dram_bss` without allocating a
    /// ~42 KiB value on the caller's stack.
    #[inline(never)]
    pub fn init_in_place(&mut self, fault_threshold: u32) {
        let thresh = if fault_threshold == 0 { 1 } else { fault_threshold };
        self.slots = [
            OperatorSlotMeta::empty(0),
            OperatorSlotMeta::empty(1),
            OperatorSlotMeta::empty(2),
            OperatorSlotMeta::empty(3),
        ];
        self.rr_cursor = 0;
        self.fault_threshold = thresh;
        self.consecutive_faults = 0;
        self.total_faults = 0;
        self.bypass_entries = 0;
        self.state = BypassState::Normal;
        self.last_fault = None;
        self.staged_slot = None;
        self.thermal_pause_skips = 0;
    }

    pub fn init<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) {
        let mut off = 0u32;
        while off < regs::SRAM_GUARD1_SIZE {
            mmio.write32(regs::SRAM_GUARD1_BASE + off, regs::SRAM_GUARD_CANARY);
            off += 4;
        }
        cache.fence_rw();
    }

    #[inline]
    pub const fn slot_base(slot_id: u8) -> Option<u32> {
        if (slot_id as usize) < OP_SLOT_COUNT {
            Some(regs::OP_SLOT_BASE + (slot_id as u32) * regs::OP_SLOT_SIZE)
        } else {
            None
        }
    }

    /// Cached NPU-private execution base for `slot_id` (`0x841D_0000 + slot * 0x8000`).
    #[inline]
    pub const fn exec_slot_base(slot_id: u8) -> Option<u32> {
        if (slot_id as usize) < OP_SLOT_COUNT {
            Some(OP_EXEC_PRIVATE_BASE + (slot_id as u32) * regs::OP_SLOT_SIZE)
        } else {
            None
        }
    }

    /// Uncached NPU-private execution alias for `slot_id` (`0x441D_0000 + slot * 0x8000`).
    #[inline]
    pub const fn exec_slot_uncached_base(slot_id: u8) -> Option<u32> {
        if (slot_id as usize) < OP_SLOT_COUNT {
            Some(OP_EXEC_PRIVATE_UNCACHED_BASE + (slot_id as u32) * regs::OP_SLOT_SIZE)
        } else {
            None
        }
    }

    #[inline]
    pub fn check_canary<M: MmioOps>(&self, mmio: &M) -> bool {
        let mut off = 0u32;
        while off < regs::SRAM_GUARD1_SIZE {
            if mmio.read32(regs::SRAM_GUARD1_BASE + off) != regs::SRAM_GUARD_CANARY {
                return false;
            }
            off += 4;
        }
        true
    }

    /// Expose the NPU-private verified staging buffer (for diagnostics and sandbox hooks).
    #[inline]
    pub fn verified_staging(&self) -> (Option<u8>, &[u32; OP_SLOT_WORDS]) {
        (self.staged_slot, &self.staging)
    }

    /// Fail-closed static RV32IMC instruction whitelist and pointer-provenance verifier over `self.staging`.
    ///
    /// Blocks:
    /// - `SYSTEM` (`0x73`: all CSR ops, `ecall`, `ebreak`, `mret`, `sret`, `wfi`, `sfence.vma`)
    /// - `MISC-MEM` (`0x0F`: `fence`, `fence.i`)
    /// - Custom opcodes (`0x0B`/`0x2B`/`0x5B`/`0x7B`, including Andes `cctl` `0xFC0`/`0xFC2`)
    /// - `AMO` (`0x2F`) and floating-point opcodes
    /// - `c.illegal` (`0x0000`), `c.ebreak` (`0x9002`), and RV64-only RVC encodings
    /// - Arbitrary indirect jumps (`jalr` other than `ret = 0x0000_8067`, `c.jr` other than `c.jr x1 = 0x8082`, `c.jalr`)
    /// - Out-of-bounds or mid-instruction branch/jump targets
    /// - ALL memory accesses whose base register is `Unknown` (including after branches or loads) or `Const(_)`;
    ///   only statically proven constant-offset accesses within `OP_CTX` (`a0`, `[0, 0x200)`),
    ///   `OP_SANDBOX_STACK` (`sp`, `[-max_stack, 0)`), or read-only own `rodata` (`AUIPC`) are allowed.
    fn verify_rv32imc_staged(
        &mut self,
        slot_exec_base: u32,
        code_offset: u32,
        code_size: u32,
        rodata_offset: u32,
        rodata_size: u32,
        entry_offset: u32,
        max_stack: u32,
    ) -> Result<u32, OperatorFault> {
        if code_size == 0 || code_size > OP_MAX_CODE_SIZE || (code_size & 3) != 0 {
            return Err(OperatorFault::CodeTooLarge);
        }
        if entry_offset < code_offset || entry_offset >= code_offset.saturating_add(code_size) {
            return Err(OperatorFault::EntryOutOfBounds);
        }
        if max_stack == 0 || max_stack > OP_MAX_STACK {
            return Err(OperatorFault::StackTooLarge);
        }

        let slot_exec_end = slot_exec_base.saturating_add(regs::OP_SLOT_SIZE);
        let own_rodata_start = slot_exec_base.wrapping_add(rodata_offset);
        let own_rodata_end = own_rodata_start.wrapping_add(rodata_size);
        let entry_rel = entry_offset - code_offset;

        for slot in self.insn_bitmap.iter_mut() {
            *slot = 0;
        }
        for i in 0..MAX_CFG_JOIN_POINTS {
            self.cfg_target_rel[i] = 0;
            self.cfg_target_visited[i] = false;
            self.cfg_target_in[i] = [RegState::Unknown; 32];
        }

        // Pass 1: Structural decode over [0, code_size), build instruction-boundary bitmap,
        // enforce strict RV32IMC opcode whitelist on ALL instructions (including dead code),
        // and verify the final instruction terminates control flow.
        let mut insn_count = 0u32;
        let mut rel = 0u32;
        let mut last_insn_terminates = false;
        let mut dummy_state = [RegState::Unknown; 32];
        dummy_state[0] = RegState::Const(0);

        while rel < code_size {
            bitmap_set(&mut self.insn_bitmap, rel);
            let (insn_len, flow) = eval_insn_state(
                &self.staging,
                slot_exec_base,
                slot_exec_end,
                code_offset,
                code_size,
                rel,
                &mut dummy_state,
                false,
                max_stack,
                own_rodata_start,
                own_rodata_end,
            )?;
            last_insn_terminates = matches!(flow, InsnFlow::Jump(_) | InsnFlow::Return);
            rel += insn_len;
            insn_count = insn_count.saturating_add(1);
            if insn_count > OP_OPA2_MAX_INSNS {
                return Err(OperatorFault::CodeTooLarge);
            }
        }

        // Prevent fall-through past `code_size` into unverified trailing bytes / rodata.
        if !last_insn_terminates {
            return Err(OperatorFault::IllegalInstruction);
        }

        // Entry offset must land on a valid instruction boundary.
        if !bitmap_test(&self.insn_bitmap, entry_rel) {
            return Err(OperatorFault::EntryOutOfBounds);
        }

        // Pass 2: Validate every branch/jump target lands on a valid instruction boundary
        // and register all unique CFG join points (entry_rel + all branch/jump targets).
        let mut num_targets = 0usize;
        let entry_idx = register_cfg_target(&mut self.cfg_target_rel, &mut num_targets, entry_rel as u16)?;

        rel = 0;
        while rel < code_size {
            let (insn_len, flow) = eval_insn_state(
                &self.staging,
                slot_exec_base,
                slot_exec_end,
                code_offset,
                code_size,
                rel,
                &mut dummy_state,
                false,
                max_stack,
                own_rodata_start,
                own_rodata_end,
            )?;
            match flow {
                InsnFlow::Branch(t) | InsnFlow::Jump(t) => {
                    if !bitmap_test(&self.insn_bitmap, t) {
                        return Err(OperatorFault::IllegalInstruction);
                    }
                    let _ = register_cfg_target(&mut self.cfg_target_rel, &mut num_targets, t as u16)?;
                }
                InsnFlow::Fallthrough | InsnFlow::Return => {}
            }
            rel += insn_len;
        }

        // Pass 3: Monotonic CFG fixed-point dataflow over flat provenance lattice.
        // Any register whose provenance differs across incoming paths (e.g. backward loop modifying sp
        // or forward branch skipping AUIPC) joins to `RegState::Unknown` (fail-closed).
        let mut init_state = [RegState::Unknown; 32];
        init_state[0] = RegState::Const(0);
        init_state[2] = RegState::Stack(0);
        init_state[10] = RegState::OpCtx(0);
        *self
            .cfg_target_visited
            .get_mut(entry_idx)
            .ok_or(OperatorFault::IllegalInstruction)? = true;
        *self
            .cfg_target_in
            .get_mut(entry_idx)
            .ok_or(OperatorFault::IllegalInstruction)? = init_state;

        let mut converged = false;
        let mut iter = 0usize;
        while iter < MAX_CFG_FIXEDPOINT_ITERS {
            let mut changed = false;
            let mut reachable = false;
            let mut cur_state = [RegState::Unknown; 32];
            rel = 0;
            while rel < code_size {
                if let Some(idx) = find_cfg_target(&self.cfg_target_rel, num_targets, rel as u16) {
                    let vis = self
                        .cfg_target_visited
                        .get_mut(idx)
                        .ok_or(OperatorFault::IllegalInstruction)?;
                    let tgt_in = self
                        .cfg_target_in
                        .get_mut(idx)
                        .ok_or(OperatorFault::IllegalInstruction)?;
                    if reachable && merge_cfg_state(vis, tgt_in, &cur_state) {
                        changed = true;
                    }
                    if *vis {
                        cur_state = *tgt_in;
                        reachable = true;
                    } else {
                        reachable = false;
                    }
                }

                let h0 = read_staging_u16(&self.staging, code_offset + rel);
                let insn_len = if (h0 & 0x0003) == 0x0003 { 4u32 } else { 2u32 };

                if reachable {
                    let (_, flow) = eval_insn_state(
                        &self.staging,
                        slot_exec_base,
                        slot_exec_end,
                        code_offset,
                        code_size,
                        rel,
                        &mut cur_state,
                        false,
                        max_stack,
                        own_rodata_start,
                        own_rodata_end,
                    )?;
                    match flow {
                        InsnFlow::Fallthrough => {}
                        InsnFlow::Branch(t) => {
                            let tidx = find_cfg_target(&self.cfg_target_rel, num_targets, t as u16)
                                .ok_or(OperatorFault::IllegalInstruction)?;
                            let vis = self
                                .cfg_target_visited
                                .get_mut(tidx)
                                .ok_or(OperatorFault::IllegalInstruction)?;
                            let tgt_in = self
                                .cfg_target_in
                                .get_mut(tidx)
                                .ok_or(OperatorFault::IllegalInstruction)?;
                            if merge_cfg_state(vis, tgt_in, &cur_state) {
                                changed = true;
                            }
                        }
                        InsnFlow::Jump(t) => {
                            let tidx = find_cfg_target(&self.cfg_target_rel, num_targets, t as u16)
                                .ok_or(OperatorFault::IllegalInstruction)?;
                            let vis = self
                                .cfg_target_visited
                                .get_mut(tidx)
                                .ok_or(OperatorFault::IllegalInstruction)?;
                            let tgt_in = self
                                .cfg_target_in
                                .get_mut(tidx)
                                .ok_or(OperatorFault::IllegalInstruction)?;
                            if merge_cfg_state(vis, tgt_in, &cur_state) {
                                changed = true;
                            }
                            reachable = false;
                        }
                        InsnFlow::Return => {
                            reachable = false;
                        }
                    }
                }
                rel += insn_len;
            }
            if !changed {
                converged = true;
                break;
            }
            iter += 1;
        }

        if !converged {
            return Err(OperatorFault::IllegalInstruction);
        }

        // Pass 4: Final fail-closed memory provenance verification on converged fixed-point states.
        let mut reachable = false;
        let mut cur_state = [RegState::Unknown; 32];
        rel = 0;
        while rel < code_size {
            if let Some(idx) = find_cfg_target(&self.cfg_target_rel, num_targets, rel as u16) {
                if *self
                    .cfg_target_visited
                    .get(idx)
                    .ok_or(OperatorFault::IllegalInstruction)?
                {
                    cur_state = *self
                        .cfg_target_in
                        .get(idx)
                        .ok_or(OperatorFault::IllegalInstruction)?;
                    reachable = true;
                } else {
                    reachable = false;
                }
            }
            let h0 = read_staging_u16(&self.staging, code_offset + rel);
            let insn_len = if (h0 & 0x0003) == 0x0003 { 4u32 } else { 2u32 };
            if reachable {
                let (_, flow) = eval_insn_state(
                    &self.staging,
                    slot_exec_base,
                    slot_exec_end,
                    code_offset,
                    code_size,
                    rel,
                    &mut cur_state,
                    true,
                    max_stack,
                    own_rodata_start,
                    own_rodata_end,
                )?;
                if matches!(flow, InsnFlow::Jump(_) | InsnFlow::Return) {
                    reachable = false;
                }
            }
            rel += insn_len;
        }

        Ok(insn_count)
    }
    pub fn load_and_verify_slot<M: MmioOps, C: CacheOps>(
        &mut self,
        mmio: &M,
        cache: &C,
        slot_id: u8,
    ) -> Result<OperatorSlotMeta, OperatorFault> {
        let base = match Self::slot_base(slot_id) {
            Some(b) => b,
            None => return Err(OperatorFault::InvalidSlot),
        };
        // Fail-closed: invalidate any previously verified slot metadata and staging marker before overwriting `self.staging`.
        self.unload_slot(slot_id);
        self.staged_slot = None;
        cache.dcache_inv_range(base, OP_SLOT_HEADER_BYTES);
        cache.fence_rw();

        // Stage header into private buffer first to avoid TOCTOU on header fields.
        let header_words = (OP_SLOT_HEADER_BYTES as usize) / 4;
        for (wi, dst) in self.staging.iter_mut().take(header_words).enumerate() {
            *dst = mmio.read32(base + (wi as u32) * 4);
        }

        let magic = self.staging[0];
        if magic != OP_SLOT_MAGIC { return Err(OperatorFault::BadMagic); }
        let verify_magic = self.staging[1];
        if verify_magic != OP_VERIFY_MAGIC { return Err(OperatorFault::BadVerifyMagic); }
        let code_size = self.staging[2];
        if code_size == 0 || code_size > OP_MAX_CODE_SIZE || (code_size & 3) != 0 {
            return Err(OperatorFault::CodeTooLarge);
        }
        let rodata_size = self.staging[3];
        if rodata_size > OP_MAX_RODATA_SIZE || (rodata_size & 3) != 0 {
            return Err(OperatorFault::RodataTooLarge);
        }
        let slot_used = OP_SLOT_HEADER_BYTES
            .checked_add(code_size)
            .and_then(|s| s.checked_add(rodata_size));
        let total_bytes = match slot_used {
            Some(end) if end <= regs::OP_SLOT_SIZE => end,
            _ => return Err(OperatorFault::RodataTooLarge),
        };
        let entry_offset = self.staging[4];
        if entry_offset < OP_SLOT_HEADER_BYTES
            || (entry_offset & 3) != 0
            || entry_offset >= OP_SLOT_HEADER_BYTES.saturating_add(code_size)
        {
            return Err(OperatorFault::EntryOutOfBounds);
        }
        let max_cycles = self.staging[5];
        if max_cycles == 0 || max_cycles > OP_MAX_CYCLES {
            return Err(OperatorFault::BudgetTooLarge);
        }
        let max_stack = self.staging[6];
        if max_stack == 0 || max_stack > OP_MAX_STACK {
            return Err(OperatorFault::StackTooLarge);
        }
        let expected_sum = self.staging[7];

        // Copy full code + rodata payload into private staging buffer before checksum & static verification.
        let payload_bytes = code_size.saturating_add(rodata_size);
        cache.dcache_inv_range(base + OP_SLOT_HEADER_BYTES, payload_bytes);
        cache.fence_rw();
        let total_words = (total_bytes as usize) / 4;
        for (wi, dst) in self.staging.iter_mut().take(total_words).enumerate().skip(header_words) {
            *dst = mmio.read32(base + (wi as u32) * 4);
        }

        // Full-body checksum over header + code + rodata strictly from private staging.
        let mut computed_sum = magic
            ^ verify_magic
            ^ code_size
            ^ rodata_size
            ^ entry_offset
            ^ max_cycles
            ^ max_stack;
        for &word in self.staging.iter().take(total_words).skip(header_words) {
            computed_sum ^= word;
        }
        if computed_sum != expected_sum {
            return Err(OperatorFault::ChecksumMismatch);
        }

        let exec_cached_base = match Self::exec_slot_base(slot_id) {
            Some(b) => b,
            None => return Err(OperatorFault::InvalidSlot),
        };
        let exec_uncached_base = match Self::exec_slot_uncached_base(slot_id) {
            Some(b) => b,
            None => return Err(OperatorFault::InvalidSlot),
        };

        // Static RV32IMC instruction whitelist + fail-closed provenance verification over staged code section.
        let rodata_offset = OP_SLOT_HEADER_BYTES.saturating_add(code_size);
        let _ = self.verify_rv32imc_staged(
            exec_cached_base,
            OP_SLOT_HEADER_BYTES,
            code_size,
            rodata_offset,
            rodata_size,
            entry_offset,
            max_stack,
        )?;

        // Publish verified image strictly to NPU-private execution slot (`0x441D_0000 + slot * 0x8000`);
        // NEVER write back to host-shared `OP_SLOT_BASE` (`0x4418_xxxx`).
        // Clean+invalidate stale D-cache lines BEFORE uncached writes so no dirty line can later overwrite them.
        cache.dcache_wb_inv_range(exec_cached_base, total_bytes);
        cache.fence_rw();
        for (w, &word) in self.staging.iter().take(total_words).enumerate() {
            mmio.write32(exec_uncached_base + (w as u32) * 4, word);
        }
        cache.fence_rw();
        cache.dcache_inv_range(exec_cached_base, total_bytes);
        cache.fence_rw();
        self.staged_slot = Some(slot_id);

        let meta = OperatorSlotMeta {
            slot_id,
            loaded: true,
            verified: true,
            enabled: true,
            program_id: 0,
            generation: 0,
            code_size,
            rodata_size,
            entry_offset,
            max_cycles,
            max_stack,
            checksum: computed_sum,
            exec_count: 0,
            last_cycles: 0,
        };
        if let Some(slot) = self.slots.get_mut(slot_id as usize) {
            *slot = meta;
        }
        Ok(meta)
    }

    /// Pure-Rust bitwise IEEE 802.3 CRC32 step over one little-endian 32-bit word (zero table, zero div).
    #[inline]
    pub const fn crc32_word(crc: u32, word: u32) -> u32 {
        let mut c = !crc;
        let mut b = 0u32;
        while b < 4 {
            c ^= (word >> (b << 3)) & 0xFF;
            let mut bit = 0u32;
            while bit < 8 {
                let mask = (c & 1).wrapping_neg();
                c = (c >> 1) ^ (0xEDB8_8320 & mask);
                bit += 1;
            }
            b += 1;
        }
        !c
    }

    /// Verify and load a standard 32 KiB `OPA2`/`OPVF` slot image produced by `xoc` / `npu_aot.py`.
    /// `read_base` should point to the uncached DRAM alias on RV32 (`0x4418_0000 + slot * 0x8000`).
    ///
    /// Anti-TOCTOU sequence:
    /// 1. Copy the entire 32 KiB slot image into NPU-private `self.staging` (`.dram_bss`).
    /// 2. Perform all header, OPVF cert, IEEE CRC32, and static RV32IMC whitelist checks strictly on `self.staging`.
    /// 3. Write the verified `self.staging` image to the slot execution region, invalidate D-cache, and `fence_rw()`.
    pub fn load_and_verify_opa2_slot<M: MmioOps, C: CacheOps>(
        &mut self,
        mmio: &M,
        cache: &C,
        slot_id: u8,
        read_base: u32,
    ) -> Result<OperatorSlotMeta, OperatorFault> {
        let cached_base = match Self::slot_base(slot_id) {
            Some(b) => b,
            None => return Err(OperatorFault::InvalidSlot),
        };
        let uncached_base = cached_base.wrapping_sub(regs::NPU_ADDR_MASK);
        if read_base != cached_base && read_base != uncached_base {
            return Err(OperatorFault::InvalidSlot);
        }
        // Fail-closed: invalidate any previously verified slot metadata and staging marker before overwriting `self.staging`.
        self.unload_slot(slot_id);
        self.staged_slot = None;
        if read_base == cached_base {
            cache.dcache_inv_range(cached_base, regs::OP_SLOT_SIZE);
        }
        cache.fence_rw();

        // Step 1: Copy full 32 KiB slot image once into NPU-private staging buffer (eliminates TOCTOU).
        for (wi, dst) in self.staging.iter_mut().enumerate() {
            *dst = mmio.read32(read_base + (wi as u32) * 4);
        }
        cache.fence_rw();

        // Step 2: All parsing & verification operates strictly on `self.staging`.
        let magic = self.staging[0x00 / 4];
        if magic != OP_SLOT_MAGIC {
            return Err(OperatorFault::BadMagic);
        }
        let ver_flags_hsz = self.staging[0x04 / 4];
        let hdr_version = (ver_flags_hsz & 0xFF) as u8;
        let flags = ((ver_flags_hsz >> 8) & 0xFF) as u8;
        let hdr_size = (ver_flags_hsz >> 16) as u16;
        if hdr_version != 1 || (flags & !0x03) != 0 || hdr_size != OP_OPA2_HDR_BYTES as u16 {
            return Err(OperatorFault::BadMagic);
        }
        let abi_word = self.staging[0x08 / 4];
        let abi_major = (abi_word & 0xFFFF) as u16;
        let abi_minor = (abi_word >> 16) as u16;
        if abi_major != OP_OPA2_ABI_MAJOR || abi_minor != OP_OPA2_ABI_MINOR {
            return Err(OperatorFault::BadMagic);
        }

        let program_id = self.staging[0x0C / 4];
        let generation = self.staging[0x10 / 4];
        let code_offset = self.staging[0x18 / 4];
        let code_size = self.staging[0x1C / 4];
        let rodata_offset = self.staging[0x20 / 4];
        let rodata_size = self.staging[0x24 / 4];
        let entry_offset = self.staging[0x28 / 4];
        let max_cycles = self.staging[0x2C / 4];
        let max_stack = self.staging[0x30 / 4];
        let verifier_profile = self.staging[0x34 / 4];
        let hdr_crc = self.staging[0x7C / 4];

        if code_offset != OP_OPA2_CODE_OFF
            || code_size == 0
            || (code_size & 3) != 0
            || code_size > OP_MAX_CODE_SIZE
            || code_offset.checked_add(code_size).map_or(true, |e| e > rodata_offset)
        {
            return Err(OperatorFault::CodeTooLarge);
        }
        if rodata_offset != OP_OPA2_RODATA_OFF
            || (rodata_size & 3) != 0
            || rodata_size > OP_MAX_RODATA_SIZE
            || rodata_offset.checked_add(rodata_size).map_or(true, |e| e > regs::OP_SLOT_SIZE)
        {
            return Err(OperatorFault::RodataTooLarge);
        }
        if entry_offset != OP_OPA2_CODE_OFF
            || (entry_offset & 3) != 0
            || entry_offset >= code_offset.saturating_add(code_size)
        {
            return Err(OperatorFault::EntryOutOfBounds);
        }
        if max_cycles == 0 || max_cycles > OP_MAX_CYCLES {
            return Err(OperatorFault::BudgetTooLarge);
        }
        if max_stack == 0 || max_stack > OP_MAX_STACK {
            return Err(OperatorFault::StackTooLarge);
        }
        if verifier_profile != OP_OPA2_VERIFIER_PROFILE {
            return Err(OperatorFault::BadVerifyMagic);
        }

        // Verify OPVF cert at 0x80..0xFF strictly from `self.staging`.
        let cert_w = 0x80 / 4;
        if self.staging[cert_w] != OP_VERIFY_MAGIC
            || self.staging[cert_w + 1] != OP_OPA2_VERIFIER_PROFILE
        {
            return Err(OperatorFault::BadVerifyMagic);
        }
        let insn_count = self.staging[cert_w + 2];
        let loop_depth = self.staging[cert_w + 3];
        let max_pkt_read = self.staging[cert_w + 4];
        if insn_count == 0
            || insn_count > OP_OPA2_MAX_INSNS
            || insn_count.checked_mul(2).map_or(true, |min_b| min_b > code_size)
            || loop_depth > OP_OPA2_MAX_LOOP_DEPTH
            || max_pkt_read > OP_OPA2_PKT_CAP
            || self.staging[cert_w + 5] != max_stack
            || self.staging[cert_w + 6] != max_cycles
            || self.staging[cert_w + 7] != code_size
        {
            return Err(OperatorFault::BadVerifyMagic);
        }

        // Full 32 KiB IEEE CRC32 over [0x00..0x7C) and [0x80..0x8000) strictly from `self.staging`.
        let mut crc = 0u32;
        for &word in self.staging.iter().take(0x7C / 4) {
            crc = Self::crc32_word(crc, word);
        }
        for &word in self.staging.iter().skip(0x80 / 4) {
            crc = Self::crc32_word(crc, word);
        }
        if crc != hdr_crc {
            return Err(OperatorFault::ChecksumMismatch);
        }

        let exec_cached_base = match Self::exec_slot_base(slot_id) {
            Some(b) => b,
            None => return Err(OperatorFault::InvalidSlot),
        };
        let exec_uncached_base = match Self::exec_slot_uncached_base(slot_id) {
            Some(b) => b,
            None => return Err(OperatorFault::InvalidSlot),
        };

        // Static RV32IMC instruction whitelist + fail-closed provenance verification over staged code section.
        let _ = self.verify_rv32imc_staged(
            exec_cached_base,
            code_offset,
            code_size,
            rodata_offset,
            rodata_size,
            entry_offset,
            max_stack,
        )?;

        // Step 3: Publish verified staged image strictly to NPU-private execution slot
        // (`0x441D_0000 + slot * 0x8000`); NEVER write back to host-shared `OP_SLOT_BASE` (`0x4418_xxxx`).
        // Clean+invalidate stale D-cache lines BEFORE uncached writes so no dirty line can later overwrite them.
        cache.dcache_wb_inv_range(exec_cached_base, regs::OP_SLOT_SIZE);
        cache.fence_rw();
        for (w, &word) in self.staging.iter().enumerate() {
            mmio.write32(exec_uncached_base + (w as u32) * 4, word);
        }
        cache.fence_rw();
        // Invalidate cached alias so subsequent cached/I-cache fetches observe the published private image.
        cache.dcache_inv_range(exec_cached_base, regs::OP_SLOT_SIZE);
        cache.fence_rw();
        self.staged_slot = Some(slot_id);

        let meta = OperatorSlotMeta {
            slot_id,
            loaded: true,
            verified: true,
            enabled: true,
            program_id,
            generation,
            code_size,
            rodata_size,
            entry_offset,
            max_cycles,
            max_stack,
            checksum: hdr_crc,
            exec_count: 0,
            last_cycles: 0,
        };
        if let Some(slot) = self.slots.get_mut(slot_id as usize) {
            *slot = meta;
        }
        Ok(meta)
    }

    pub fn unload_slot(&mut self, slot_id: u8) {
        if let Some(slot) = self.slots.get_mut(slot_id as usize) {
            *slot = OperatorSlotMeta::empty(slot_id);
        }
        if self.staged_slot == Some(slot_id) {
            self.staged_slot = None;
        }
    }

    #[inline]
    pub fn any_slot_loaded(&self) -> bool {
        let mut i = 0usize;
        while i < OP_SLOT_COUNT {
            if self.slots[i].loaded {
                return true;
            }
            i += 1;
        }
        false
    }

    /// 4-step hardware zeroing hot-unload for one 32 KiB private AOT execution slot (`CANON-021`):
    /// 1. Fail-closed clear slot metadata (and private staging buffer if it held `slot_id`),
    ///    clean+invalidate cached alias, then write `0` across all `8192` words of
    ///    `OP_EXEC_PRIVATE_UNCACHED_BASE + slot_id * 0x8000`;
    /// 2. `cache.dcache_inv_range(exec_cached_base, OP_SLOT_SIZE)`;
    /// 3. `cache.fence_rw()`;
    /// 4. Read back all `8192` words and verify strictly `0`; returns `Err(VerifyZeroFailed)` on mismatch.
    pub fn unload_and_zero_slot<M: MmioOps, C: CacheOps>(
        &mut self,
        mmio: &M,
        cache: &C,
        slot_id: u8,
    ) -> Result<(), OperatorFault> {
        let exec_cached_base = match Self::exec_slot_base(slot_id) {
            Some(b) => b,
            None => return Err(OperatorFault::InvalidSlot),
        };
        let exec_uncached_base = match Self::exec_slot_uncached_base(slot_id) {
            Some(b) => b,
            None => return Err(OperatorFault::InvalidSlot),
        };

        let was_staged = self.staged_slot == Some(slot_id);
        self.unload_slot(slot_id);
        if was_staged {
            for word in self.staging.iter_mut() {
                *word = 0;
            }
        }

        // Clean+invalidate any dirty cached lines before uncached zeroing.
        cache.dcache_wb_inv_range(exec_cached_base, regs::OP_SLOT_SIZE);
        cache.fence_rw();

        // Step 1: Zero all 8192 words (32 KiB) via uncached alias.
        let mut w = 0u32;
        while (w as usize) < OP_SLOT_WORDS {
            mmio.write32(exec_uncached_base + w * 4, 0);
            w += 1;
        }
        // Step 2: Invalidate cached alias range.
        cache.dcache_inv_range(exec_cached_base, regs::OP_SLOT_SIZE);
        // Step 3: Memory barrier.
        cache.fence_rw();
        // Step 4: Full-word readback zero verification.
        w = 0;
        while (w as usize) < OP_SLOT_WORDS {
            if mmio.read32(exec_uncached_base + w * 4) != 0 {
                return Err(OperatorFault::VerifyZeroFailed);
            }
            w += 1;
        }
        Ok(())
    }

    /// Load & verify an `OPA2` micro-operator into `slot_id` under `6C` `DP_Arena` `S4` coordination:
    /// - Enforces `arena.v2_enabled && arena.s4_experimental_enabled`, `S4 ⊥ (S2 | S3)`, Hart 6
    ///   ownership, and `active_slot_bytes() <= 768 KiB` before touching the slot;
    /// - Transactionally rolls back and 4-step hardware zeroes a fresh `S4` reservation if
    ///   verification fails and no other slot is loaded (fail-closed error propagation).
    pub fn load_and_verify_opa2_slot_with_s4<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        arena: &mut DpArena,
        slot_id: u8,
        read_base: u32,
    ) -> Result<OperatorSlotMeta, AotPoolErr> {
        if (slot_id as usize) >= OP_SLOT_COUNT {
            return Err(AotPoolErr::Operator(OperatorFault::InvalidSlot));
        }
        let was_s4_active = arena.slot_active(DpArenaSlot::S4);
        let _ = arena
            .ensure_s4_aot_pool_reserved()
            .map_err(AotPoolErr::Arena)?;

        match self.load_and_verify_opa2_slot(hal, hal, slot_id, read_base) {
            Ok(meta) => Ok(meta),
            Err(fault) => {
                if !was_s4_active && !self.any_slot_loaded() {
                    arena
                        .zero_and_release_slot(hal, DpArenaSlot::S4)
                        .map_err(AotPoolErr::Arena)?;
                }
                Err(AotPoolErr::Operator(fault))
            }
        }
    }

    /// Hot-unload & 4-step hardware zero `slot_id`; when no active/loaded slots remain and `S4`
    /// is reserved, triggers `arena.zero_and_release_slot(hal, DpArenaSlot::S4)` so zero residual
    /// code or orphaned `S4` reservation remains. Returns `Ok(true)` iff `S4` was released.
    pub fn unload_and_zero_slot_with_s4<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        arena: &mut DpArena,
        slot_id: u8,
    ) -> Result<bool, AotPoolErr> {
        self.unload_and_zero_slot(hal, hal, slot_id)
            .map_err(AotPoolErr::Operator)?;
        if !self.any_slot_loaded() && arena.slot_active(DpArenaSlot::S4) {
            arena
                .zero_and_release_slot(hal, DpArenaSlot::S4)
                .map_err(AotPoolErr::Arena)?;
            return Ok(true);
        }
        Ok(false)
    }

    #[inline]
    pub fn loaded_mask(&self) -> u32 {
        let mut mask = 0u32;
        let mut i = 0usize;
        while i < OP_SLOT_COUNT {
            if self.slots[i].verified && self.slots[i].enabled {
                mask |= 1u32 << (i as u32);
            }
            i += 1;
        }
        mask
    }

    pub fn set_slot_enabled(&mut self, slot_id: u8, enabled: bool) -> bool {
        if let Some(slot) = self.slots.get_mut(slot_id as usize) {
            if slot.verified {
                slot.enabled = enabled;
                return true;
            }
        }
        false
    }

    pub fn record_fault<M: MmioOps, C: CacheOps, T: CycleCounter>(
        &mut self,
        mmio: &M,
        cache: &C,
        clock: &T,
        tlm: &mut TlmRing,
        fault: OperatorFault,
        immediate_bypass: bool,
    ) {
        self.total_faults = self.total_faults.saturating_add(1);
        self.consecutive_faults = self.consecutive_faults.saturating_add(1);
        self.last_fault = Some(fault);

        if immediate_bypass || self.consecutive_faults >= self.fault_threshold {
            if self.state != BypassState::BypassActive {
                self.bypass_entries = self.bypass_entries.saturating_add(1);
            }
            self.state = BypassState::BypassActive;
            let _ = tlm.tlm_sample(mmio, cache, clock, LANE_BYPASS, 1);
        } else {
            self.state = BypassState::Degraded;
        }
    }

    pub fn try_recover<M: MmioOps>(&mut self, mmio: &M) -> bool {
        if (mmio.read32(regs::NPU_MIB_FAULT_INJECT) & MIB14_FAULT_HART6_BYPASS) != 0 {
            return false;
        }
        if !self.check_canary(mmio) {
            return false;
        }
        self.consecutive_faults = 0;
        self.state = match self.state {
            BypassState::BypassActive => BypassState::Recovering,
            _ => BypassState::Normal,
        };
        true
    }

    pub fn poll_tick<M: MmioOps, C: CacheOps, T: CycleCounter, H: OperatorSandboxHook>(
        &mut self,
        mmio: &M,
        cache: &C,
        clock: &T,
        tlm: &mut TlmRing,
        sandbox: &mut H,
    ) -> Result<Option<(u8, u32)>, OperatorFault> {
        if (mmio.read32(regs::NPU_MIB_FAULT_INJECT) & MIB14_FAULT_HART6_BYPASS) != 0 {
            self.record_fault(mmio, cache, clock, tlm, OperatorFault::FaultInjected, true);
            return Err(OperatorFault::FaultInjected);
        }
        if !self.check_canary(mmio) {
            self.record_fault(mmio, cache, clock, tlm, OperatorFault::CanaryCorrupted, true);
            return Err(OperatorFault::CanaryCorrupted);
        }
        if self.state == BypassState::BypassActive {
            return Err(OperatorFault::Bypassed);
        }

        let mut chosen: Option<usize> = None;
        let mut step = 0usize;
        while step < OP_SLOT_COUNT {
            let idx = (self.rr_cursor + step) & (OP_SLOT_COUNT - 1);
            if let Some(slot) = self.slots.get(idx) {
                if slot.verified && slot.enabled {
                    chosen = Some(idx);
                    self.rr_cursor = (idx + 1) & (OP_SLOT_COUNT - 1);
                    break;
                }
            }
            step += 1;
        }

        let idx = match chosen {
            Some(i) => i,
            None => return Ok(None),
        };
        let (slot_id, entry_addr, max_cycles) = match self.slots.get(idx) {
            Some(s) => (
                s.slot_id,
                OP_EXEC_PRIVATE_BASE + (s.slot_id as u32) * regs::OP_SLOT_SIZE + s.entry_offset,
                s.max_cycles,
            ),
            None => return Ok(None),
        };

        match sandbox.run_sandbox(slot_id, entry_addr, max_cycles) {
            Ok(cycles) => {
                if !self.check_canary(mmio) {
                    self.record_fault(mmio, cache, clock, tlm, OperatorFault::CanaryCorrupted, true);
                    return Err(OperatorFault::CanaryCorrupted);
                }
                if cycles > max_cycles {
                    self.record_fault(mmio, cache, clock, tlm, OperatorFault::CycleOverrun, false);
                    return Err(OperatorFault::CycleOverrun);
                }
                if let Some(s) = self.slots.get_mut(idx) {
                    s.exec_count = s.exec_count.saturating_add(1);
                    s.last_cycles = cycles;
                }
                self.consecutive_faults = 0;
                if self.state == BypassState::Recovering || self.state == BypassState::Degraded {
                    self.state = BypassState::Normal;
                }
                let _ = tlm.tlm_sample(mmio, cache, clock, LANE_OPERATOR, cycles);
                Ok(Some((slot_id, cycles)))
            }
            Err(fault) => {
                self.record_fault(mmio, cache, clock, tlm, fault, false);
                Err(fault)
            }
        }
    }

    /// Poll operator scheduling under `IDEA-NPU-20` thermal feedforward governance.
    ///
    /// When `thermal.evaluate(eff_temp_mc, host_mib15_val)` is `PausedNonCritical`, cleanly
    /// skips non-critical operator execution (`Ok(None)`) without incrementing fault counters,
    /// without tripping the `BYPASS` circuit breaker, and without unloading verified slots.
    #[allow(clippy::too_many_arguments)]
    pub fn poll_tick_with_thermal_guard<
        M: MmioOps,
        C: CacheOps,
        T: CycleCounter,
        H: OperatorSandboxHook,
    >(
        &mut self,
        mmio: &M,
        cache: &C,
        clock: &T,
        tlm: &mut TlmRing,
        sandbox: &mut H,
        thermal: &mut ThermalFeedforwardGuard,
        eff_temp_mc: i32,
        host_mib15_val: u32,
    ) -> Result<Option<(u8, u32)>, OperatorFault> {
        // W3-m7: enforce fault-injection & SRAM canary integrity BEFORE skipping on thermal pause.
        if (mmio.read32(regs::NPU_MIB_FAULT_INJECT) & MIB14_FAULT_HART6_BYPASS) != 0 {
            self.record_fault(mmio, cache, clock, tlm, OperatorFault::FaultInjected, true);
            return Err(OperatorFault::FaultInjected);
        }
        if !self.check_canary(mmio) {
            self.record_fault(mmio, cache, clock, tlm, OperatorFault::CanaryCorrupted, true);
            return Err(OperatorFault::CanaryCorrupted);
        }
        if thermal.evaluate(eff_temp_mc, host_mib15_val)
            == ThermalFeedforwardState::PausedNonCritical
        {
            self.thermal_pause_skips = self.thermal_pause_skips.saturating_add(1);
            return Ok(None);
        }
        self.poll_tick(mmio, cache, clock, tlm, sandbox)
    }

    #[inline]
    pub const fn thermal_pause_skips(&self) -> u32 {
        self.thermal_pause_skips
    }

    #[inline]
    pub fn slot_meta(&self, slot_id: u8) -> Option<OperatorSlotMeta> {
        self.slots.get(slot_id as usize).copied()
    }

    #[inline]
    pub const fn bypass_stats(&self) -> BypassStats {
        BypassStats {
            state: self.state,
            consecutive_faults: self.consecutive_faults,
            total_faults: self.total_faults,
            bypass_entries: self.bypass_entries,
            last_fault: self.last_fault,
        }
    }

    #[inline]
    pub const fn is_bypass(&self) -> bool {
        matches!(self.state, BypassState::BypassActive)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use core::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use npu_hal_iface::{regs, CacheOps, CycleCounter, MmioOps};

    use super::*;
    use crate::tlm::TlmRing;

    const RV32_NOP: u32 = 0x0000_0013;
    const RV32_RET: u32 = 0x0000_8067;

    struct OpTestHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        cycles: Cell<u32>,
        wb_inv_calls: Cell<u32>,
    }

    impl OpTestHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(0),
                wb_inv_calls: Cell::new(0),
            }
        }
    }

    impl MmioOps for OpTestHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.mem.borrow_mut().insert(addr, val);
        }
    }

    impl CacheOps for OpTestHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        fn dcache_wb_inv_line_0xfc0(&self, _addr: u32) {
            self.wb_inv_calls.set(self.wb_inv_calls.get() + 1);
        }
    }

    impl CycleCounter for OpTestHal {
        fn mcycle(&self) -> u32 {
            self.cycles.get()
        }
    }

    fn write_opa2_slot(hal: &OpTestHal, base: u32, code_words: &[u32], max_stack: u32) {
        let code_size = (code_words.len() as u32) * 4;
        for w in 0..(regs::OP_SLOT_SIZE / 4) {
            hal.write32(base + w * 4, 0);
        }
        hal.write32(base + 0x00, OP_SLOT_MAGIC);
        hal.write32(base + 0x04, 1 | (OP_OPA2_HDR_BYTES << 16));
        hal.write32(
            base + 0x08,
            (OP_OPA2_ABI_MAJOR as u32) | ((OP_OPA2_ABI_MINOR as u32) << 16),
        );
        hal.write32(base + 0x18, OP_OPA2_CODE_OFF);
        hal.write32(base + 0x1C, code_size);
        hal.write32(base + 0x20, OP_OPA2_RODATA_OFF);
        hal.write32(base + 0x24, 0);
        hal.write32(base + 0x28, OP_OPA2_CODE_OFF);
        hal.write32(base + 0x2C, 1000);
        hal.write32(base + 0x30, max_stack);
        hal.write32(base + 0x34, OP_OPA2_VERIFIER_PROFILE);
        let cert = base + 0x80;
        hal.write32(cert + 0x00, OP_VERIFY_MAGIC);
        hal.write32(cert + 0x04, OP_OPA2_VERIFIER_PROFILE);
        hal.write32(cert + 0x08, code_words.len() as u32);
        hal.write32(cert + 0x0C, 1);
        hal.write32(cert + 0x10, 64);
        hal.write32(cert + 0x14, max_stack);
        hal.write32(cert + 0x18, 1000);
        hal.write32(cert + 0x1C, code_size);
        for (i, &w) in code_words.iter().enumerate() {
            hal.write32(base + OP_OPA2_CODE_OFF + (i as u32) * 4, w);
        }
        let mut crc = 0u32;
        let mut off = 0u32;
        while off < 0x7C {
            crc = OperatorGovernance::crc32_word(crc, hal.read32(base + off));
            off += 4;
        }
        off = 0x80;
        while off < regs::OP_SLOT_SIZE {
            crc = OperatorGovernance::crc32_word(crc, hal.read32(base + off));
            off += 4;
        }
        hal.write32(base + 0x7C, crc);
    }

    #[test]
    fn test_wave6_fail_closed_rejects_branch_launder_escape_and_op_save_ra_overwrite() {
        let hal = OpTestHal::new();
        let mut gov = OperatorGovernance::new(2);
        let shared_uncached_s0 = regs::OP_SLOT_BASE - regs::NPU_ADDR_MASK;

        // 1. Wave 6 proven 5-instruction escape sequence:
        //    lui x6, 0x42000; beq x0, x0, +4; slli x5, x6, 1; sw x0, 0(x5); ret
        let branch_escape = [
            0x4200_0337, // lui x6, 0x42000
            0x0000_0263, // beq x0, x0, +4 (clears reg provenance)
            0x0013_1293, // slli x5, x6, 1 -> x5 = Unknown
            0x0002_A023, // sw x0, 0(x5) -> MUST be rejected (Unknown base)
            RV32_RET,
        ];
        write_opa2_slot(&hal, shared_uncached_s0, &branch_escape, 128);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached_s0),
            Err(OperatorFault::IllegalInstruction),
            "5-instruction branch-launder escape sequence must be rejected fail-closed"
        );

        // 2. OP_SAVE.ra overwrite via a0 + 0x204 (`0x3E90_4100 + 0x204 = 0x3E90_4304`):
        //    sw t0, 0x204(a0); ret
        let op_save_ra_overwrite = [
            0x2055_2223, // sw x5 (t0), 0x204(x10/a0)
            RV32_RET,
        ];
        write_opa2_slot(&hal, shared_uncached_s0, &op_save_ra_overwrite, 128);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached_s0),
            Err(OperatorFault::IllegalInstruction),
            "sw t0, 0x204(a0) targeting OP_SAVE.ra must be rejected"
        );

        // 3. Dereferencing LOAD-tainted register (Unknown provenance) must be rejected:
        //    lw t1, 0(a0); sw x0, 0(t1); ret
        let load_deref = [
            0x0005_2303, // lw x6 (t1), 0(a0) -> x6 = Unknown
            0x0003_2023, // sw x0, 0(x6) -> MUST be rejected
            RV32_RET,
        ];
        write_opa2_slot(&hal, shared_uncached_s0, &load_deref, 128);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached_s0),
            Err(OperatorFault::IllegalInstruction),
            "dereferencing LOAD-tainted pointer must be rejected"
        );

        // 4. Out-of-bounds stack store at sp+0 (above OP_SANDBOX_STACK) must be rejected:
        //    sw t0, 0(sp); ret
        let stack_oob = [
            0x0051_2023, // sw x5, 0(x2/sp)
            RV32_RET,
        ];
        write_opa2_slot(&hal, shared_uncached_s0, &stack_oob, 128);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached_s0),
            Err(OperatorFault::IllegalInstruction),
            "store at sp+0 above OP_SANDBOX_STACK must be rejected"
        );

        // 5. Legitimate OP_CTX [0, 0x200) and OP_SANDBOX_STACK [-max_stack, 0) accesses must pass:
        //    addi sp, sp, -16; sw a0, 0(sp); lw t0, 0(a0); sw t0, 0x1FC(a0); addi sp, sp, 16; ret
        let valid_ctx_and_stack = [
            0xFF01_0113, // addi sp, sp, -16 -> sp = Stack(-16)
            0x00A1_2023, // sw a0, 0(sp) -> Stack[-16..-12) OK
            0x0005_2283, // lw t0, 0(a0) -> OpCtx[0..4) OK
            0x1E55_2E23, // sw t0, 0x1FC(a0) -> OpCtx[0x1FC..0x200) OK
            0x0101_0113, // addi sp, sp, 16 -> sp = Stack(0)
            RV32_RET,
        ];
        write_opa2_slot(&hal, shared_uncached_s0, &valid_ctx_and_stack, 128);
        assert!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached_s0).is_ok(),
            "valid bounded OP_CTX and OP_SANDBOX_STACK accesses must pass"
        );
    }

    #[test]
    fn test_wave6_private_exec_slot_eliminates_post_verify_toctou() {
        struct RecordingSandbox {
            last_entry_addr: u32,
        }
        impl OperatorSandboxHook for RecordingSandbox {
            fn run_sandbox(
                &mut self,
                _slot_id: u8,
                entry_addr: u32,
                _max_cycles: u32,
            ) -> Result<u32, OperatorFault> {
                self.last_entry_addr = entry_addr;
                Ok(42)
            }
        }

        let hal = OpTestHal::new();
        let mut gov = OperatorGovernance::new(2);
        let mut tlm = TlmRing::new();
        gov.init(&hal, &hal);
        tlm.init(&hal, &hal);

        let slot_id = 2u8;
        let shared_uncached = regs::OP_SLOT_BASE + (slot_id as u32) * regs::OP_SLOT_SIZE - regs::NPU_ADDR_MASK;
        let priv_uncached = OperatorGovernance::exec_slot_uncached_base(slot_id).unwrap();
        let priv_cached = OperatorGovernance::exec_slot_base(slot_id).unwrap();

        write_opa2_slot(&hal, shared_uncached, &[RV32_NOP, RV32_RET], 128);
        let meta = gov
            .load_and_verify_opa2_slot(&hal, &hal, slot_id, shared_uncached)
            .expect("valid OPA2 image should load into private exec slot");
        assert!(meta.verified);
        assert!(hal.wb_inv_calls.get() > 0, "dcache_wb_inv_range must be invoked on publish");

        // Verified instructions live in NPU-private execution slot (`0x441D_0000 + slot * 0x8000`).
        assert_eq!(hal.read32(priv_uncached + OP_OPA2_CODE_OFF), RV32_NOP);
        assert_eq!(hal.read32(priv_uncached + OP_OPA2_CODE_OFF + 4), RV32_RET);

        // Host tampers shared OP_SLOT_BASE after verification with malicious `ecall` (`0x0000_0073`).
        hal.write32(shared_uncached + OP_OPA2_CODE_OFF, 0x0000_0073);
        hal.write32(shared_uncached + OP_OPA2_CODE_OFF + 4, 0x0010_0073);

        // Private execution slot remains completely untouched!
        assert_eq!(hal.read32(priv_uncached + OP_OPA2_CODE_OFF), RV32_NOP);
        assert_eq!(hal.read32(priv_uncached + OP_OPA2_CODE_OFF + 4), RV32_RET);

        // poll_tick must jump to OP_EXEC_PRIVATE_BASE + slot * 0x8000 + entry_offset (NEVER OP_SLOT_BASE).
        let mut sb = RecordingSandbox { last_entry_addr: 0 };
        let res = gov.poll_tick(&hal, &hal, &hal, &mut tlm, &mut sb);
        assert_eq!(res, Ok(Some((slot_id, 42))));
        assert_eq!(sb.last_entry_addr, priv_cached + OP_OPA2_CODE_OFF);
    }

    #[test]
    fn test_wave6_cfg_fixedpoint_rejects_loop_sp_drift_and_forward_branch_skip_auipc() {
        let hal = OpTestHal::new();
        let mut gov = OperatorGovernance::new(2);
        gov.init(&hal, &hal);
        let shared_uncached = regs::OP_SLOT_BASE - regs::NPU_ADDR_MASK;

        // 1) B1 PoC: backward loop drifts `sp` across iterations to overwrite `OP_SAVE.ra` (`0x3E90_4304`).
        //    addi t0, x0, 0x111; addi t1, x0, 2; addi sp, sp, -4;
        //    loop: sw t0, 0(sp); addi sp, sp, -2048; addi sp, sp, -2048; addi sp, sp, -248;
        //          addi t1, t1, -1; bne x0, t1, loop (-20); ret
        let b1_loop_poc = [
            0x1110_0293u32, // addi t0, x0, 0x111
            0x0020_0313u32, // addi t1, x0, 2
            0xFFC1_0113u32, // addi sp, sp, -4
            0x0051_2023u32, // sw t0, 0(sp)
            0x8001_0113u32, // addi sp, sp, -2048
            0x8001_0113u32, // addi sp, sp, -2048
            0xF081_0113u32, // addi sp, sp, -248
            0xFFF3_0313u32, // addi t1, t1, -1
            0xFE60_16E3u32, // bne x0, t1, -20 (loop)
            RV32_RET,
        ];
        write_opa2_slot(&hal, shared_uncached, &b1_loop_poc, 512);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached),
            Err(OperatorFault::IllegalInstruction),
            "backward loop mutating sp must join to Unknown and fail closed"
        );

        // 2) B2 PoC: forward branch skips `auipc x5, 7`, attempting to read arbitrary address in x5.
        //    lui x5, 0x3E8FF; lui x6, 5; addi x6, x6, 0x304; add x5, x5, x6;
        //    beq x0, x0, +8; auipc x5, 7; lw x6, 0(x5); addi a0, x6, 0; ret
        let b2_skip_auipc_poc = [
            0x3E8F_F2B7u32, // lui x5, 0x3E8FF
            0x0000_5337u32, // lui x6, 5
            0x3043_0313u32, // addi x6, x6, 0x304
            0x0062_82B3u32, // add x5, x5, x6
            0x0000_0463u32, // beq x0, x0, +8 (skip auipc)
            0x0000_7297u32, // auipc x5, 7
            0x0002_A303u32, // lw x6, 0(x5)
            0x0003_0513u32, // addi a0, x6, 0
            RV32_RET,
        ];
        write_opa2_slot(&hal, shared_uncached, &b2_skip_auipc_poc, 128);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached),
            Err(OperatorFault::IllegalInstruction),
            "forward branch skipping AUIPC must join x5 to Unknown and fail closed"
        );

        // 3) Exact OP_CTX boundary width checks at 0x1FE / 0x200:
        //    sh t0, 0x1FE(a0) -> [0x1FE, 0x200) VALID
        //    sw t0, 0x1FE(a0) -> [0x1FE, 0x202) REJECTED
        //    sw t0, 0x200(a0) -> [0x200, 0x204) REJECTED
        let sh_1fe_valid = [0x1E55_1F23u32, RV32_RET]; // sh x5, 0x1FE(a0)
        write_opa2_slot(&hal, shared_uncached, &sh_1fe_valid, 128);
        assert!(gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached).is_ok());

        // M6: Reloading slot 0 with an invalid image MUST fail-closed and invalidate prior verified metadata & staged_slot!
        let sw_1fe_oob = [0x1E55_2F23u32, RV32_RET]; // sw x5, 0x1FE(a0)
        write_opa2_slot(&hal, shared_uncached, &sw_1fe_oob, 128);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached),
            Err(OperatorFault::IllegalInstruction)
        );
        assert!(!gov.slot_meta(0).unwrap().verified, "failed reload must clear prior verified bit");
        assert_eq!(gov.verified_staging().0, None, "failed reload must clear staged_slot");

        let sw_200_oob = [0x2055_2023u32, RV32_RET]; // sw x5, 0x200(a0)
        write_opa2_slot(&hal, shared_uncached, &sw_200_oob, 128);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached),
            Err(OperatorFault::IllegalInstruction)
        );
    }

    #[test]
    fn test_canon021_s4_pool_coordination_four_step_zero_and_rollback() {
        struct StickyZeroHal {
            inner: OpTestHal,
            stuck_addr: Cell<Option<u32>>,
        }
        impl MmioOps for StickyZeroHal {
            fn read32(&self, addr: u32) -> u32 {
                if self.stuck_addr.get() == Some(addr) {
                    return 0xDEAD_0001;
                }
                self.inner.read32(addr)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.inner.write32(addr, val);
            }
        }
        impl CacheOps for StickyZeroHal {
            fn fence_rw(&self) {
                self.inner.fence_rw();
            }
            fn dcache_inv_line_0xfc2(&self, addr: u32) {
                self.inner.dcache_inv_line_0xfc2(addr);
            }
            fn dcache_wb_inv_line_0xfc0(&self, addr: u32) {
                self.inner.dcache_wb_inv_line_0xfc0(addr);
            }
        }
        impl CycleCounter for StickyZeroHal {
            fn mcycle(&self) -> u32 {
                self.inner.mcycle()
            }
        }

        let hal = StickyZeroHal {
            inner: OpTestHal::new(),
            stuck_addr: Cell::new(None),
        };
        let mut gov = OperatorGovernance::new(3);
        let mut tlm = TlmRing::new();
        gov.init(&hal, &hal);
        tlm.init(&hal, &hal);

        let mut arena = DpArena::new(false);
        let s0_shared = regs::OP_SLOT_BASE - regs::NPU_ADDR_MASK;
        let s1_shared = regs::OP_SLOT_BASE + regs::OP_SLOT_SIZE - regs::NPU_ADDR_MASK;
        write_opa2_slot(&hal.inner, s0_shared, &[RV32_NOP, RV32_RET], 128);
        write_opa2_slot(&hal.inner, s1_shared, &[RV32_NOP, RV32_RET], 128);

        // 1. v2 disabled -> Arena(AbiV2Disabled)
        assert_eq!(
            gov.load_and_verify_opa2_slot_with_s4(&hal, &mut arena, 0, s0_shared),
            Err(AotPoolErr::Arena(DpArenaErr::AbiV2Disabled))
        );

        // 2. v2 enabled, s4_experimental_enabled default false -> Arena(ExperimentalDisabled)
        arena.v2_enabled = true;
        assert_eq!(
            gov.load_and_verify_opa2_slot_with_s4(&hal, &mut arena, 0, s0_shared),
            Err(AotPoolErr::Arena(DpArenaErr::ExperimentalDisabled))
        );

        // 3. S2 active -> S4 ⊥ S2 conflict
        arena.s4_experimental_enabled = true;
        let _ = arena.reserve_slot(DpArenaSlot::S2, 7).unwrap();
        assert_eq!(
            gov.load_and_verify_opa2_slot_with_s4(&hal, &mut arena, 0, s0_shared),
            Err(AotPoolErr::Arena(DpArenaErr::SlotConflict))
        );
        arena.release_slot(DpArenaSlot::S2).unwrap();

        // 4. Transactional rollback: invalid image must 4-step zero & release S4 (no orphan / residual)
        hal.write32(DpArenaSlot::S4.uncached_base() + 64, 0xBEEF_CAFE);
        let bad_slot = regs::OP_SLOT_BASE + 2 * regs::OP_SLOT_SIZE - regs::NPU_ADDR_MASK;
        write_opa2_slot(&hal.inner, bad_slot, &[0x0000_0073, RV32_RET], 128); // ecall rejected
        assert_eq!(
            gov.load_and_verify_opa2_slot_with_s4(&hal, &mut arena, 2, bad_slot),
            Err(AotPoolErr::Operator(OperatorFault::IllegalInstruction))
        );
        assert!(!arena.slot_active(DpArenaSlot::S4), "S4 must roll back on failed first load");
        assert_eq!(hal.read32(DpArenaSlot::S4.uncached_base() + 64), 0, "S4 must be zeroed on rollback");

        // 5. Load slot 0 & slot 1 with S4 coordination
        gov.load_and_verify_opa2_slot_with_s4(&hal, &mut arena, 0, s0_shared)
            .unwrap();
        assert!(arena.slot_active(DpArenaSlot::S4));
        assert_eq!(arena.slot_owner(DpArenaSlot::S4), Some(6));
        gov.load_and_verify_opa2_slot_with_s4(&hal, &mut arena, 1, s1_shared)
            .unwrap();
        assert_eq!(gov.loaded_mask(), 0b0011);

        // 6. Hot-unload slot 0: private exec slot 0 zeroed, S4 remains active because slot 1 is still loaded
        let priv0 = OperatorGovernance::exec_slot_uncached_base(0).unwrap();
        assert_eq!(hal.read32(priv0 + OP_OPA2_CODE_OFF), RV32_NOP);
        let s4_released = gov.unload_and_zero_slot_with_s4(&hal, &mut arena, 0).unwrap();
        assert!(!s4_released);
        assert!(arena.slot_active(DpArenaSlot::S4));
        assert_eq!(hal.read32(priv0 + OP_OPA2_CODE_OFF), 0);
        assert_eq!(hal.read32(priv0 + OP_OPA2_CODE_OFF + 4), 0);

        // 7. Readback failure on slot 1 must return VerifyZeroFailed and NOT release S4
        let priv1 = OperatorGovernance::exec_slot_uncached_base(1).unwrap();
        hal.stuck_addr.set(Some(priv1 + 64));
        assert_eq!(
            gov.unload_and_zero_slot_with_s4(&hal, &mut arena, 1),
            Err(AotPoolErr::Operator(OperatorFault::VerifyZeroFailed))
        );
        assert!(arena.slot_active(DpArenaSlot::S4));

        // 8. Clear fault and unload slot 1 -> private exec slot 1 zeroed AND S4 zeroed & released
        hal.stuck_addr.set(None);
        hal.write32(DpArenaSlot::S4.uncached_base() + 128, 0xCAFE_BABE);
        let s4_released_last = gov.unload_and_zero_slot_with_s4(&hal, &mut arena, 1).unwrap();
        assert!(s4_released_last);
        assert!(!arena.slot_active(DpArenaSlot::S4));
        assert_eq!(gov.loaded_mask(), 0);
        assert_eq!(hal.read32(priv1 + OP_OPA2_CODE_OFF), 0);
        assert_eq!(hal.read32(DpArenaSlot::S4.uncached_base() + 128), 0);

        // 9. BYPASS circuit breaker triggers on 3 consecutive faults
        gov.record_fault(&hal, &hal, &hal, &mut tlm, OperatorFault::CycleOverrun, false);
        assert!(gov.bypass_stats().state == BypassState::Degraded);
        gov.record_fault(&hal, &hal, &hal, &mut tlm, OperatorFault::CycleOverrun, false);
        assert!(gov.bypass_stats().state == BypassState::Degraded);
        gov.record_fault(&hal, &hal, &hal, &mut tlm, OperatorFault::CycleOverrun, false);
        assert!(gov.bypass_stats().state == BypassState::BypassActive);
        assert!(gov.is_bypass());
    }

    #[test]
    fn test_w3_02_thermal_feedforward_guard_hysteresis_mib15_and_zero_bypass() {
        struct CountingSandbox {
            calls: u32,
        }
        impl OperatorSandboxHook for CountingSandbox {
            fn run_sandbox(
                &mut self,
                _slot_id: u8,
                _entry_addr: u32,
                _max_cycles: u32,
            ) -> Result<u32, OperatorFault> {
                self.calls += 1;
                Ok(50)
            }
        }

        let hal = OpTestHal::new();
        let mut gov = OperatorGovernance::new(2);
        let mut tlm = TlmRing::new();
        gov.init(&hal, &hal);
        tlm.init(&hal, &hal);

        let shared_uncached = regs::OP_SLOT_BASE - regs::NPU_ADDR_MASK;
        write_opa2_slot(&hal, shared_uncached, &[RV32_NOP, RV32_RET], 128);
        gov.load_and_verify_opa2_slot(&hal, &hal, 0, shared_uncached)
            .expect("slot 0 load ok");

        let mut guard = ThermalFeedforwardGuard::new();
        let mut sb = CountingSandbox { calls: 0 };

        // Exact boundary 74,999 mC -> stays Normal, executes slot 0.
        assert_eq!(
            gov.poll_tick_with_thermal_guard(&hal, &hal, &hal, &mut tlm, &mut sb, &mut guard, 74_999, 0),
            Ok(Some((0, 50)))
        );
        assert_eq!(guard.state(), ThermalFeedforwardState::Normal);
        assert!(guard.allows_noncritical_aot());
        assert!(guard.allows_tr471_bench());
        assert!(guard.allows_wifi7_10g_datapath());
        assert_eq!(guard.npu_clk_mhz(), 800);
        assert_eq!(sb.calls, 1);

        // Bad magic with bit 6 set -> ignored (fail-open), stays Normal.
        assert_eq!(
            gov.poll_tick_with_thermal_guard(
                &hal,
                &hal,
                &hal,
                &mut tlm,
                &mut sb,
                &mut guard,
                74_999,
                0xDEAD_0040
            ),
            Ok(Some((0, 50)))
        );
        assert!(!guard.host_mib15_paused());
        assert_eq!(sb.calls, 2);

        // Exact boundary 75,000 mC -> enters PausedNonCritical, returns Ok(None), 0 faults, 0 BYPASS.
        assert_eq!(
            gov.poll_tick_with_thermal_guard(&hal, &hal, &hal, &mut tlm, &mut sb, &mut guard, 75_000, 0),
            Ok(None)
        );
        assert_eq!(guard.state(), ThermalFeedforwardState::PausedNonCritical);
        assert_eq!(guard.pause_entries(), 1);
        assert!(!guard.allows_noncritical_aot());
        assert!(!guard.allows_tr471_bench());
        assert!(guard.allows_wifi7_10g_datapath());
        assert_eq!(guard.npu_clk_mhz(), 800);
        assert_eq!(gov.thermal_pause_skips(), 1);
        assert_eq!(gov.bypass_stats().consecutive_faults, 0);
        assert!(!gov.is_bypass());
        assert!(gov.slot_meta(0).unwrap().verified, "slot must remain verified during pause");

        // Hysteresis boundary 65,001 mC -> remains PausedNonCritical.
        assert_eq!(
            gov.poll_tick_with_thermal_guard(&hal, &hal, &hal, &mut tlm, &mut sb, &mut guard, 65_001, 0),
            Ok(None)
        );
        assert_eq!(guard.state(), ThermalFeedforwardState::PausedNonCritical);
        assert_eq!(guard.pause_entries(), 1);
        assert_eq!(guard.resume_count(), 0);
        assert_eq!(gov.thermal_pause_skips(), 2);

        // Exact resume boundary 65,000 mC -> resumes Normal immediately and executes slot 0.
        assert_eq!(
            gov.poll_tick_with_thermal_guard(&hal, &hal, &hal, &mut tlm, &mut sb, &mut guard, 65_000, 0),
            Ok(Some((0, 50)))
        );
        assert_eq!(guard.state(), ThermalFeedforwardState::Normal);
        assert_eq!(guard.resume_count(), 1);
        assert_eq!(sb.calls, 3);

        // Host MIB15 bit 6 preemption at cool temperature (50,000 mC) -> PausedNonCritical.
        let mib15_pause = (THERMAL_FF_MIB15_MAGIC << THERMAL_FF_MIB15_MAGIC_SHIFT)
            | THERMAL_FF_MIB15_FLAG_PAUSE_NONCRIT;
        assert_eq!(
            gov.poll_tick_with_thermal_guard(
                &hal,
                &hal,
                &hal,
                &mut tlm,
                &mut sb,
                &mut guard,
                50_000,
                mib15_pause
            ),
            Ok(None)
        );
        assert_eq!(guard.state(), ThermalFeedforwardState::PausedNonCritical);
        assert!(guard.host_mib15_paused());
        assert_eq!(guard.pause_entries(), 2);
        assert_eq!(gov.thermal_pause_skips(), 3);
        assert!(guard.allows_wifi7_10g_datapath());
        assert_eq!(guard.npu_clk_mhz(), 800);

        // Clearing Host MIB15 bit 6 while cool (50,000 mC <= 65,000 mC) -> resumes Normal.
        let mib15_clear = THERMAL_FF_MIB15_MAGIC << THERMAL_FF_MIB15_MAGIC_SHIFT;
        assert_eq!(
            gov.poll_tick_with_thermal_guard(
                &hal,
                &hal,
                &hal,
                &mut tlm,
                &mut sb,
                &mut guard,
                50_000,
                mib15_clear
            ),
            Ok(Some((0, 50)))
        );
        assert_eq!(guard.state(), ThermalFeedforwardState::Normal);
        assert!(!guard.host_mib15_paused());
        assert_eq!(guard.resume_count(), 2);
        assert_eq!(sb.calls, 4);
        assert_eq!(gov.bypass_stats().total_faults, 0);
        assert!(!gov.is_bypass());

        // W3-m7: Canary corruption and MIB14 fault injection MUST still be caught during PausedNonCritical!
        hal.write32(regs::SRAM_GUARD1_BASE, 0xDEAD_BEEF);
        assert_eq!(
            gov.poll_tick_with_thermal_guard(
                &hal,
                &hal,
                &hal,
                &mut tlm,
                &mut sb,
                &mut guard,
                80_000,
                mib15_pause
            ),
            Err(OperatorFault::CanaryCorrupted)
        );
        assert!(gov.is_bypass());
        // Restore canary & reset, then verify MIB14 fault injection is caught before thermal skip.
        hal.write32(regs::SRAM_GUARD1_BASE, regs::SRAM_GUARD_CANARY);
        hal.write32(regs::NPU_MIB_FAULT_INJECT, MIB14_FAULT_HART6_BYPASS);
        assert_eq!(
            gov.poll_tick_with_thermal_guard(
                &hal,
                &hal,
                &hal,
                &mut tlm,
                &mut sb,
                &mut guard,
                80_000,
                mib15_pause
            ),
            Err(OperatorFault::FaultInjected)
        );
    }
}
