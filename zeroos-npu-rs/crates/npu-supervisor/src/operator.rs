//! Hart 6 Governance Core: Operator Scheduler, BYPASS Fault Circuit Breaker,
//! and AOT 4x32 KiB Slot Loader/Verifier & Sandbox Trigger (`0x84180000..0x841A0000`).
//!
//! Strictly deterministic: 0 runtime AI/inference code, `#![no_std]`, `#![forbid(unsafe_code)]`.

use npu_hal_iface::{regs, CacheOps, CycleCounter, MmioOps};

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
        cache.fence_rw();

        let magic = mmio.read32(read_base);
        if magic != OP_SLOT_MAGIC {
            return Err(OperatorFault::BadMagic);
        }
        let ver_flags_hsz = mmio.read32(read_base + 0x04);
        let hdr_version = (ver_flags_hsz & 0xFF) as u8;
        let flags = ((ver_flags_hsz >> 8) & 0xFF) as u8;
        let hdr_size = (ver_flags_hsz >> 16) as u16;
        if hdr_version != 1 || (flags & !0x03) != 0 || hdr_size != OP_OPA2_HDR_BYTES as u16 {
            return Err(OperatorFault::BadMagic);
        }
        let abi_word = mmio.read32(read_base + 0x08);
        let abi_major = (abi_word & 0xFFFF) as u16;
        let abi_minor = (abi_word >> 16) as u16;
        if abi_major != OP_OPA2_ABI_MAJOR || abi_minor != OP_OPA2_ABI_MINOR {
            return Err(OperatorFault::BadMagic);
        }

        let program_id = mmio.read32(read_base + 0x0C);
        let generation = mmio.read32(read_base + 0x10);
        let code_offset = mmio.read32(read_base + 0x18);
        let code_size = mmio.read32(read_base + 0x1C);
        let rodata_offset = mmio.read32(read_base + 0x20);
        let rodata_size = mmio.read32(read_base + 0x24);
        let entry_offset = mmio.read32(read_base + 0x28);
        let max_cycles = mmio.read32(read_base + 0x2C);
        let max_stack = mmio.read32(read_base + 0x30);
        let verifier_profile = mmio.read32(read_base + 0x34);
        let hdr_crc = mmio.read32(read_base + 0x7C);

        if code_offset != OP_OPA2_CODE_OFF
            || code_size == 0
            || (code_size & 3) != 0
            || code_size > OP_MAX_CODE_SIZE
        {
            return Err(OperatorFault::CodeTooLarge);
        }
        if rodata_offset != OP_OPA2_RODATA_OFF
            || (rodata_size & 3) != 0
            || rodata_size > OP_MAX_RODATA_SIZE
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

        // Verify OPVF cert at 0x80..0xFF
        let cert_base = read_base + 0x80;
        if mmio.read32(cert_base) != OP_VERIFY_MAGIC
            || mmio.read32(cert_base + 0x04) != OP_OPA2_VERIFIER_PROFILE
        {
            return Err(OperatorFault::BadVerifyMagic);
        }
        let insn_count = mmio.read32(cert_base + 0x08);
        let loop_depth = mmio.read32(cert_base + 0x0C);
        let max_pkt_read = mmio.read32(cert_base + 0x10);
        if insn_count == 0
            || insn_count > OP_OPA2_MAX_INSNS
            || loop_depth > OP_OPA2_MAX_LOOP_DEPTH
            || max_pkt_read > OP_OPA2_PKT_CAP
            || mmio.read32(cert_base + 0x14) != max_stack
            || mmio.read32(cert_base + 0x18) != max_cycles
            || mmio.read32(cert_base + 0x1C) != code_size
        {
            return Err(OperatorFault::BadVerifyMagic);
        }

        // Full 32 KiB IEEE CRC32 over [0x00..0x7C) and [0x80..0x8000)
        let mut crc = 0u32;
        let mut off = 0u32;
        while off < 0x7C {
            crc = Self::crc32_word(crc, mmio.read32(read_base + off));
            off = off.saturating_add(4);
        }
        off = 0x80;
        while off < regs::OP_SLOT_SIZE {
            crc = Self::crc32_word(crc, mmio.read32(read_base + off));
            off = off.saturating_add(4);
        }
        if crc != hdr_crc {
            return Err(OperatorFault::ChecksumMismatch);
        }

        // Invalidate cached D-cache lines for this slot so any cached reads are coherent.
        cache.dcache_inv_range(cached_base, regs::OP_SLOT_SIZE);
        cache.fence_rw();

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
