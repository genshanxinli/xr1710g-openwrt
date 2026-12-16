//! Hart 6 Governance Core: Operator Scheduler, BYPASS Fault Circuit Breaker,
//! and AOT 4x32 KiB Slot Loader/Verifier & Sandbox Trigger (`0x84180000..0x841A0000`).
//!
//! Strictly deterministic: 0 runtime AI/inference code, `#![no_std]`, `#![forbid(unsafe_code)]`.

use npu_hal_iface::{regs, CacheOps, CycleCounter, MmioOps};

use crate::tlm::{TlmRing, LANE_BYPASS, LANE_OPERATOR};

pub const OP_SLOT_MAGIC: u32 = 0x3241_504F; // "OPA2"
pub const OP_VERIFY_MAGIC: u32 = 0x4656_504F; // "OPVF"
pub const OP_SLOT_HEADER_BYTES: u32 = 64;
pub const OP_MAX_CODE_SIZE: u32 = 0x6F00;
pub const OP_MAX_RODATA_SIZE: u32 = 0x1000;
pub const OP_MAX_CYCLES: u32 = 120_000;
pub const OP_MAX_STACK: u32 = 512;
pub const OP_SLOT_COUNT: usize = regs::OP_SLOT_COUNT; // 4
pub const MIB14_FAULT_HART6_BYPASS: u32 = 1 << 6;

#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum BypassState {
    Normal = 0,
    Degraded = 1,
    BypassActive = 2,
    Recovering = 3,
}

#[derive(Copy, Clone, PartialEq, Eq)]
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
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct OperatorSlotMeta {
    pub slot_id: u8,
    pub loaded: bool,
    pub verified: bool,
    pub enabled: bool,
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

pub struct OperatorGovernance {
    slots: [OperatorSlotMeta; OP_SLOT_COUNT],
    rr_cursor: usize,
    fault_threshold: u32,
    consecutive_faults: u32,
    total_faults: u32,
    bypass_entries: u32,
    state: BypassState,
    last_fault: Option<OperatorFault>,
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
        }
    }

    pub fn init<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) {
        mmio.write32(regs::SRAM_GUARD1_BASE, regs::SRAM_GUARD_CANARY);
        mmio.write32(regs::SRAM_GUARD1_BASE + regs::SRAM_GUARD1_SIZE - 4, regs::SRAM_GUARD_CANARY);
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

    #[inline]
    pub fn check_canary<M: MmioOps>(&self, mmio: &M) -> bool {
        let head = mmio.read32(regs::SRAM_GUARD1_BASE);
        let tail = mmio.read32(regs::SRAM_GUARD1_BASE + regs::SRAM_GUARD1_SIZE - 4);
        head == regs::SRAM_GUARD_CANARY && tail == regs::SRAM_GUARD_CANARY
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
        cache.dcache_inv_range(base, OP_SLOT_HEADER_BYTES);

        let magic = mmio.read32(base);
        if magic != OP_SLOT_MAGIC { return Err(OperatorFault::BadMagic); }
        let verify_magic = mmio.read32(base + 4);
        if verify_magic != OP_VERIFY_MAGIC { return Err(OperatorFault::BadVerifyMagic); }
        let code_size = mmio.read32(base + 8);
        if code_size == 0 || code_size > OP_MAX_CODE_SIZE || (code_size & 3) != 0 {
            return Err(OperatorFault::CodeTooLarge);
        }
        let rodata_size = mmio.read32(base + 12);
        if rodata_size > OP_MAX_RODATA_SIZE || (rodata_size & 3) != 0 {
            return Err(OperatorFault::RodataTooLarge);
        }
        let entry_offset = mmio.read32(base + 16);
        if entry_offset < OP_SLOT_HEADER_BYTES
            || (entry_offset & 3) != 0
            || entry_offset >= OP_SLOT_HEADER_BYTES.saturating_add(code_size)
        {
            return Err(OperatorFault::EntryOutOfBounds);
        }
        let max_cycles = mmio.read32(base + 20);
        if max_cycles == 0 || max_cycles > OP_MAX_CYCLES {
            return Err(OperatorFault::BudgetTooLarge);
        }
        let max_stack = mmio.read32(base + 24);
        if max_stack == 0 || max_stack > OP_MAX_STACK {
            return Err(OperatorFault::StackTooLarge);
        }
        let expected_sum = mmio.read32(base + 28);
        // Invalidate the entire code + rodata payload before full-body checksum verification.
        cache.dcache_inv_range(base + OP_SLOT_HEADER_BYTES, code_size.saturating_add(rodata_size));
        let mut computed_sum = magic
            ^ verify_magic
            ^ code_size
            ^ rodata_size
            ^ entry_offset
            ^ max_cycles
            ^ max_stack;
        let mut off = 0u32;
        while off < code_size {
            computed_sum ^= mmio.read32(base + OP_SLOT_HEADER_BYTES + off);
            off = off.saturating_add(4);
        }
        if computed_sum != expected_sum {
            return Err(OperatorFault::ChecksumMismatch);
        }

        let meta = OperatorSlotMeta {
            slot_id,
            loaded: true,
            verified: true,
            enabled: true,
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
            Some(s) => (s.slot_id, regs::OP_SLOT_BASE + (s.slot_id as u32) * regs::OP_SLOT_SIZE + s.entry_offset, s.max_cycles),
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
