//! Hart 0 W3 50ms Self-Heal Monitor, T6 8-Hart Blackbox Snapshot, & ABI v2 Q8 Event Aggregation.
//!
//! Reference: `ClankerNPU/npu_w3.h` & `npu_w3.c`.
//! - `.sram_priv` window: `0x3E907800..0x3E908000` (`W3_SIZE = 0x800`).
//! - `MIB15` (`W3_SELFHEAL_CTL`, magic `0x5733`) & `MIB16` (`W3_SELFHEAL_STATUS`).
//! - ABI v2 Q8 aggregation (`MIB30` negotiated): flushes when `pending >= 64` OR `elapsed >= 10 ms`,
//!   with mandatory **urgent bypass** for WDT/guard/trap/stall faults so fault recovery is never
//!   delayed by 10 ms, and 100% ABI v1 immediate posting when unnegotiated.

use npu_hal_iface::{regs, CacheOps, CycleCounter, HwMutexOps, MmioOps};

use crate::dp_arena::{mib30_parse_flags, MIB30_FLAG_Q8_COALESCE_EN};

/// Hardware mutex protecting Q8 `MBQ_NOTIFY` (`CTRL0..3`) concurrent producers
/// (matches `ClankerNPU/npu_w3.c:198` & `npu-mbox-sram::mbox_hw::MBOX_NOTIFY_MUTEX_ID`).
pub const MBOX_NOTIFY_MUTEX_ID: u8 = 30;

pub const W3_MAGIC: u32 = 0x5733_4831; // "W3H1" (Linux airoha_npu.c NPU_W3_MAGIC)
pub const W3_VERSION: u32 = 1;
pub const W3_MIB_MAGIC: u32 = 0x5733;
pub const W3_NOTIFY_MAGIC: u32 = 0x5733_4E4F; // "W3NO"
pub const W3_NOTIFY_REC_LEN: u32 = 64;
pub const W3_TICK_MS: u32 = 50;
pub const W3_SYNTH_MCAUSE: u32 = 0xFFFF_0001;

// `.sram_priv` layout offsets matching `ClankerNPU/npu_w3.h::struct w3_sh`
pub const W3_SH_HART_BASE_OFF: u32 = 0x040;
pub const W3_SH_HART_STRIDE: u32 = 0x040;
pub const W3_SH_RING_CTL_OFF: u32 = 0x240;

// ABI v2 Q8 aggregation thresholds (master blueprint §3.4)
pub const W3_Q8_COALESCE_COUNT: u32 = 64;
pub const W3_Q8_COALESCE_MS: u32 = 10;
pub const W3_EVENT_RING_CAP: usize = 64;

// MIB15 control flags
pub const W3_MIB_FLAG_ARM: u32 = 1 << 0;
pub const W3_MIB_FLAG_CLEAR_EVENTS: u32 = 1 << 1;
pub const W3_MIB_FLAG_STRICT_LOSSLESS: u32 = 1 << 2;
pub const W3_MIB_FLAG_ARM_INJECT: u32 = 1 << 3;
/// Optional ABI v2 flag to enable Q8 aggregation (`>= 64` or `>= 10 ms`).
pub const W3_MIB_FLAG_Q8_COALESCE_V2: u32 = 1 << 4;
/// Explicit flag to disarm `W3_F_INJECT` without requiring a full supervisor re-init.
pub const W3_MIB_FLAG_CLEAR_INJECT: u32 = 1 << 5;
/// `IDEA-NPU-20` thermal feedforward pause flag for non-critical Hart 6/7 operators (`bit 6`).
pub const W3_MIB_FLAG_THERMAL_PAUSE_NONCRIT: u32 = 1 << 6;
/// Explicit opt-in flag enabling control-hart (`Harts 0/6/7`) `PLIC x wfi` (`bit 7`, cold-boot `0`).
pub const W3_MIB_FLAG_CTRL_WFI_EN: u32 = 1 << 7;
/// Explicit opt-in flag enabling Hart 3 `PLIC src=95` + Timer 0 timeout WFI (`bit 8`, cold-boot `0`).
pub const W3_MIB_FLAG_HART3_SRC95_WFI_EN: u32 = 1 << 8;
/// Bitmask of all defined MIB15 control flags (`0x01FF`, aligned 1:1 with `npu_abi_spec::mib::MIB15_VALID_FLAGS_MASK`).
/// Any bit outside this mask is fail-closed rejected.
pub const W3_MIB_VALID_FLAGS: u32 = W3_MIB_FLAG_ARM
    | W3_MIB_FLAG_CLEAR_EVENTS
    | W3_MIB_FLAG_STRICT_LOSSLESS
    | W3_MIB_FLAG_ARM_INJECT
    | W3_MIB_FLAG_Q8_COALESCE_V2
    | W3_MIB_FLAG_CLEAR_INJECT
    | W3_MIB_FLAG_THERMAL_PAUSE_NONCRIT
    | W3_MIB_FLAG_CTRL_WFI_EN
    | W3_MIB_FLAG_HART3_SRC95_WFI_EN;

const _: () = {
    assert!(W3_MIB_VALID_FLAGS == 0x01FF);
    assert!(W3_MIB_FLAG_THERMAL_PAUSE_NONCRIT == (1 << 6));
    assert!(W3_MIB_FLAG_CTRL_WFI_EN == (1 << 7));
    assert!(W3_MIB_FLAG_HART3_SRC95_WFI_EN == (1 << 8));
};

// Header flags (low byte reflected in MIB16)
pub const W3_F_ENABLED: u32 = 1 << 0;
pub const W3_F_SELFHEAL: u32 = 1 << 1;
pub const W3_F_P1: u32 = 1 << 2;
pub const W3_F_INJECT: u32 = 1 << 3;
pub const W3_F_STRICT_LOSSLESS: u32 = 1 << 4;
pub const W3_F_GUARD_FAULT: u32 = 1 << 5;
pub const W3_F_Q8_COALESCE_V2: u32 = 1 << 6;

// Event types
pub const W3_EVT_HART: u32 = 0;
pub const W3_EVT_EMLSR: u32 = 1;
pub const W3_EVT_CLEAR: u32 = 2;

// Hart event flags (matching `ClankerNPU/npu_w3.h` + urgent bypass bit 7)
pub const W3_HF_TRAP_VALID: u32 = 1 << 0;
pub const W3_HF_SYNTHETIC_STALL: u32 = 1 << 1;
pub const W3_HF_NONBYPASSABLE: u32 = 1 << 2;
pub const W3_HF_BYPASS: u32 = 1 << 3;
pub const W3_HF_FAULT: u32 = 1 << 4;
pub const W3_HF_STALL: u32 = 1 << 5;
pub const W3_HF_STRICT: u32 = 1 << 6;
/// Urgent bypass flag: forces immediate Q8 doorbell flush even when ABI v2 coalescing is active.
pub const W3_HF_URGENT: u32 = 1 << 7;

// T6 Blackbox trigger reason codes & host-visible `.sram_priv` summary block (`0x3E90_7F00`)
pub const T6_BLACKBOX_MAGIC: u32 = 0x5436_4242; // "T6BB"
pub const W3_SH_BLACKBOX_OFF: u32 = 0x700;
pub const W3_NOTIFY_RING_ID: u32 = 0;
pub const W3_NOTIFY_RING_SLOTS: u32 = 12;
pub const W3_SH_HOST_ACK_SEQ_OFF: u32 = 0x28;
pub const W3_SH_PROD_SEQ_OFF: u32 = 0x2C;
pub const W3_SH_REC_BASE_OFF: u32 = 0x260;

pub const T6_TRIGGER_NONE: u32 = 0;
pub const T6_TRIGGER_GUARD_FAULT: u32 = 1;
pub const T6_TRIGGER_HART_BYPASS: u32 = 2;
pub const T6_TRIGGER_NONBYPASSABLE: u32 = 3;
pub const T6_TRIGGER_MANUAL: u32 = 4;
pub const T6_TRIGGER_OPERATOR_FAULT: u32 = 5;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u32)]
pub enum W3HartState {
    Absent = 0,
    Alive = 1,
    Suspect = 2,
    Stalled = 3,
    Quiesce = 4,
    Bypass = 5,
    NonBypassable = 6,
    BeforeLoop = 7,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct W3HartMonitor {
    pub state: W3HartState,
    pub last_beat: u32,
    pub miss: u32,
    pub safe_point: bool,
    pub bypass_seq: u32,
}

impl W3HartMonitor {
    pub const INIT: Self = Self {
        state: W3HartState::BeforeLoop,
        last_beat: 0,
        miss: 0,
        safe_point: false,
        bypass_seq: 0,
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct W3Event {
    pub evt_type: u32,
    pub seq: u32,
    pub tick: u32,
    pub hart: u32,
    pub flags: u32,
}

impl W3Event {
    pub const EMPTY: Self = Self {
        evt_type: 0,
        seq: 0,
        tick: 0,
        hart: 0,
        flags: 0,
    };
}

/// Per-hart CSR & state record captured by T6 Blackbox on critical fault.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BlackboxHartEntry {
    pub state: W3HartState,
    pub last_beat: u32,
    pub miss: u32,
    pub safe_point: bool,
    pub live_pc: u32,
    pub live_sp: u32,
    pub live_ra: u32,
}

impl BlackboxHartEntry {
    pub const EMPTY: Self = Self {
        state: W3HartState::BeforeLoop,
        last_beat: 0,
        miss: 0,
        safe_point: false,
        live_pc: 0,
        live_sp: 0,
        live_ra: 0,
    };
}

/// T6 Blackbox snapshot capturing all 8 harts' CSRs and TLM telemetry totals on trigger.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BlackboxSnapshot {
    pub valid: bool,
    pub snapshot_seq: u32,
    pub trigger_reason: u32,
    pub trigger_tick: u32,
    pub bypass_mask: u32,
    pub stall_mask: u32,
    pub tlm_total_pkts: u64,
    pub tlm_total_bytes: u64,
    pub tlm_epoch: u32,
    pub harts: [BlackboxHartEntry; 8],
}

impl BlackboxSnapshot {
    pub const EMPTY: Self = Self {
        valid: false,
        snapshot_seq: 0,
        trigger_reason: T6_TRIGGER_NONE,
        trigger_tick: 0,
        bypass_mask: 0,
        stall_mask: 0,
        tlm_total_pkts: 0,
        tlm_total_bytes: 0,
        tlm_epoch: 0,
        harts: [BlackboxHartEntry::EMPTY; 8],
    };
}

/// Hart 0 W3 50ms Self-Heal Supervisor with ABI v1/v2 Q8 Event Aggregation & T6 Blackbox.
pub struct W3Supervisor {
    pub flags: u32,
    pub wd_beat: u32,
    pub next_tick_cycle: u32,
    pub bypass_mask: u32,
    pub stall_mask: u32,
    pub prod_seq: u32,
    pub harts: [W3HartMonitor; 8],
    /// Latest heartbeat recorded via `record_hart_beat`, kept separate from `harts[h].last_beat`
    /// (the 50ms watchdog baseline owned by `hart0_poll_with_tlm`) so recording beats never
    /// pre-consumes `last_beat` and causes false `Suspect(miss=1)` transitions.
    recorded_beats: [u32; 8],
    pub abi_v2_q8_coalesce: bool,

    // Q8 event aggregation ring & counters
    ring: [W3Event; W3_EVENT_RING_CAP],
    ring_head: usize,
    pending_q8: u32,
    first_pending_cycle: u32,
    pub q8_posts: u32,
    pub q8_coalesced_batches: u32,
    pub q8_urgent_flushes: u32,
    pub q8_events_flushed: u32,
    pub q8_drops: u32,
    pub q8_mutex_busy: u32,
    pub mib15_rejected: u32,
    pub guard_faults: u32,
    pub overrun_count: u32,
    q8_ring_slot: u32,

    // T6 Blackbox 8-hart CSR/TLM snapshot
    pub blackbox: BlackboxSnapshot,
    pub last_tick_critical_trigger: u32,

    // Level-latched MIB15 runtime control switches (cold-boot all false = 100% Fail-Open).
    thermal_pause_noncrit: bool,
    ctrl_wfi_en: bool,
    hart3_src95_wfi_en: bool,
}

impl W3Supervisor {
    pub const fn new(abi_v2_q8_coalesce: bool) -> Self {
        Self {
            flags: if abi_v2_q8_coalesce {
                W3_F_ENABLED | W3_F_SELFHEAL | W3_F_Q8_COALESCE_V2
            } else {
                W3_F_ENABLED | W3_F_SELFHEAL
            },
            wd_beat: 0,
            next_tick_cycle: 0,
            bypass_mask: 0,
            stall_mask: 0,
            prod_seq: 0,
            harts: [W3HartMonitor::INIT; 8],
            recorded_beats: [0; 8],
            abi_v2_q8_coalesce,
            ring: [W3Event::EMPTY; W3_EVENT_RING_CAP],
            ring_head: 0,
            pending_q8: 0,
            first_pending_cycle: 0,
            q8_posts: 0,
            q8_coalesced_batches: 0,
            q8_urgent_flushes: 0,
            q8_events_flushed: 0,
            q8_drops: 0,
            q8_mutex_busy: 0,
            mib15_rejected: 0,
            guard_faults: 0,
            overrun_count: 0,
            q8_ring_slot: 0,
            blackbox: BlackboxSnapshot::EMPTY,
            last_tick_critical_trigger: T6_TRIGGER_NONE,
            thermal_pause_noncrit: false,
            ctrl_wfi_en: false,
            hart3_src95_wfi_en: false,
        }
    }

    /// Latched `IDEA-NPU-20` thermal pause flag for non-critical Hart 6/7 operators.
    #[inline(always)]
    pub const fn thermal_pause_noncrit(&self) -> bool {
        self.thermal_pause_noncrit
    }

    /// Latched control-hart (`Harts 0/6/7`) `PLIC x wfi` opt-in flag (cold-boot `false`).
    #[inline(always)]
    pub const fn ctrl_wfi_en(&self) -> bool {
        self.ctrl_wfi_en
    }

    /// Latched Hart 3 `PLIC src=95` WFI opt-in flag (cold-boot `false`).
    #[inline(always)]
    pub const fn hart3_src95_wfi_en(&self) -> bool {
        self.hart3_src95_wfi_en
    }

    /// Reconstruct a valid `MIB15` thermal pause word (`0x5733_0040` or `0`) from the
    /// latched `thermal_pause_noncrit` state for Hart 6 `ThermalFeedforwardGuard`.
    #[inline(always)]
    pub const fn latched_mib15_thermal_word(&self) -> u32 {
        if self.thermal_pause_noncrit {
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_THERMAL_PAUSE_NONCRIT
        } else {
            0
        }
    }

    /// Initialize `.sram_priv` header (`0x3E907800`), SRAM guard canaries (`0x3E906000`), and `MIB16`.
    /// Explicitly clears `self.harts`, `self.bypass_mask`, `self.stall_mask`, and queued event state
    /// so re-init never carries stale bypass/fault state across SER/reset cycles (`#A5-02`).
    pub fn init<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) {
        self.flags = if self.abi_v2_q8_coalesce {
            W3_F_ENABLED | W3_F_SELFHEAL | W3_F_Q8_COALESCE_V2
        } else {
            W3_F_ENABLED | W3_F_SELFHEAL
        };
        self.wd_beat = 0;
        self.bypass_mask = 0;
        self.stall_mask = 0;
        self.prod_seq = 0;
        self.harts = [W3HartMonitor::INIT; 8];
        self.recorded_beats = [0; 8];
        self.ring = [W3Event::EMPTY; W3_EVENT_RING_CAP];
        self.ring_head = 0;
        self.pending_q8 = 0;
        self.first_pending_cycle = 0;
        self.q8_ring_slot = 0;
        self.blackbox = BlackboxSnapshot::EMPTY;
        self.last_tick_critical_trigger = T6_TRIGGER_NONE;
        self.thermal_pause_noncrit = false;
        self.ctrl_wfi_en = false;
        self.hart3_src95_wfi_en = false;

        // Fill Data SRAM guard window with 0xA5A5A5A5 canaries
        let mut off = 0u32;
        while off < regs::SRAM_GUARD1_SIZE {
            hal.write32(regs::SRAM_GUARD1_BASE + off, regs::SRAM_GUARD_CANARY);
            off += 4;
        }
        // Clear magic first + fence_rw so concurrent host readers never observe a partial header.
        hal.write32(regs::W3_BASE + 0x00, 0);
        hal.fence_rw();
        // Clear stale W3 window before writing header (0x3E907804..0x3E908000)
        let mut woff = 4u32;
        while woff < regs::W3_SIZE {
            hal.write32(regs::W3_BASE + woff, 0);
            woff += 4;
        }
        // Write W3 header metadata first, fence_rw(), then publish W3_MAGIC last.
        hal.write32(regs::W3_BASE + 0x04, W3_VERSION);
        hal.write32(regs::W3_BASE + 0x08, regs::W3_SIZE);
        hal.write32(regs::W3_BASE + 0x0C, self.flags);
        hal.write32(regs::W3_BASE + 0x10, W3_TICK_MS);
        hal.fence_rw();
        hal.write32(regs::W3_BASE + 0x00, W3_MAGIC);

        let now = hal.mcycle();
        self.next_tick_cycle = now.wrapping_add(self.tick_cycles(hal));
        self.update_mib16(hal);
        hal.fence_rw();
    }

    /// Synchronize ABI v2 Q8 coalescing mode with `MIB30` (`NPU_MIB_V2_EXT`).
    /// `MIB30` is the sole runtime authority once polled:
    /// - `val == 0` or malformed non-zero `val`: fails closed, flushes buffered events,
    ///   and reverts cleanly to ABI v1 immediate posting.
    pub fn sync_mib30_v2<H: MmioOps + CacheOps + HwMutexOps>(&mut self, hal: &H) -> bool {
        let val = hal.read32(regs::NPU_MIB_V2_EXT);
        match mib30_parse_flags(val) {
            Some(v2_flags) => {
                let en = (v2_flags & MIB30_FLAG_Q8_COALESCE_EN) != 0;
                if !en && self.abi_v2_q8_coalesce && self.pending_q8 > 0 {
                    self.flush_q8_batch(hal);
                }
                self.abi_v2_q8_coalesce = en;
                if en {
                    self.flags |= W3_F_Q8_COALESCE_V2;
                } else {
                    self.flags &= !W3_F_Q8_COALESCE_V2;
                }
                hal.write32(regs::W3_BASE + 0x0C, self.flags);
                self.update_mib16(hal);
                hal.fence_rw();
            }
            None => {
                if self.pending_q8 > 0 {
                    self.flush_q8_batch(hal);
                }
                if self.abi_v2_q8_coalesce || (self.flags & W3_F_Q8_COALESCE_V2) != 0 {
                    self.abi_v2_q8_coalesce = false;
                    self.flags &= !W3_F_Q8_COALESCE_V2;
                    hal.write32(regs::W3_BASE + 0x0C, self.flags);
                    self.update_mib16(hal);
                    hal.fence_rw();
                }
            }
        }
        self.abi_v2_q8_coalesce
    }

    #[inline]
    pub fn pending_q8(&self) -> u32 {
        self.pending_q8
    }

    /// Record a heartbeat from hart `h` (0..7) and whether it is currently at a safe point.
    ///
    /// Keeps `recorded_beats[h]` separate from `harts[h].last_beat` (the 50ms watchdog baseline
    /// consumed by `hart0_poll_with_tlm`) so recording a beat never pre-consumes `last_beat`
    /// and never causes healthy harts to be misclassified as `Suspect(miss=1)` at the 50ms tick.
    pub fn record_hart_beat(&mut self, hart: u8, beat: u32, safe_point: bool) {
        let idx = hart as usize;
        if let Some(m) = self.harts.get_mut(idx) {
            if beat != self.recorded_beats[idx] {
                self.recorded_beats[idx] = beat;
                m.miss = 0;
                if m.state != W3HartState::Bypass {
                    m.state = W3HartState::Alive;
                    self.stall_mask &= !(1u32 << hart);
                }
            }
            m.safe_point = safe_point;
        }
    }

    /// Enqueue an urgent WDT/exception/fault event that MUST bypass ABI v2 10ms coalescing
    /// and flush Q8 immediately.
    pub fn enqueue_urgent_event<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        evt_type: u32,
        hart: u32,
        flags: u32,
    ) -> bool {
        self.enqueue_event(hal, evt_type, hart, flags | W3_HF_URGENT)
    }

    /// Enqueue a W3 event.
    /// - In ABI v1 mode (`!abi_v2_q8_coalesce`): posts immediately to Q8.
    /// - In ABI v2 mode (`abi_v2_q8_coalesce`): buffers and flushes once `pending >= 64`
    ///   (or when `hart0_poll()` sees `elapsed >= 10 ms`), EXCEPT when `W3_HF_URGENT` is set,
    ///   which triggers an immediate urgent bypass flush.
    pub fn enqueue_event<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        evt_type: u32,
        hart: u32,
        flags: u32,
    ) -> bool {
        let now = hal.mcycle();
        if self.pending_q8 >= W3_EVENT_RING_CAP as u32 {
            if self.abi_v2_q8_coalesce {
                if self.flush_q8_batch(hal) == 0 {
                    self.q8_drops = self.q8_drops.wrapping_add(1);
                    return false;
                }
            } else {
                self.q8_drops = self.q8_drops.wrapping_add(1);
                return false;
            }
        }

        self.prod_seq = self.prod_seq.wrapping_add(1);
        let idx = self.ring_head & (W3_EVENT_RING_CAP - 1);
        self.ring[idx] = W3Event {
            evt_type,
            seq: self.prod_seq,
            tick: self.wd_beat,
            hart,
            flags,
        };
        self.ring_head = (self.ring_head + 1) & (W3_EVENT_RING_CAP - 1);
        if self.pending_q8 == 0 {
            self.first_pending_cycle = now;
        }
        self.pending_q8 = self.pending_q8.wrapping_add(1);

        let is_urgent = (flags & W3_HF_URGENT) != 0;
        if !self.abi_v2_q8_coalesce {
            self.flush_q8_batch(hal);
        } else if is_urgent {
            self.q8_urgent_flushes = self.q8_urgent_flushes.wrapping_add(1);
            self.flush_q8_batch(hal);
        } else if self.pending_q8 >= W3_Q8_COALESCE_COUNT {
            self.flush_q8_batch(hal);
        }
        true
    }

    /// Capture a T6 Blackbox snapshot of all 8 harts' live CSRs (`PC`, `SP`, `RA`), W3 states,
    /// and TLM telemetry totals (`(total_pkts, total_bytes, epoch)`), mirroring `struct w3_hart`
    /// into `.sram_priv` (`0x3E90_7840 + h * 0x40`).
    pub fn capture_blackbox<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        trigger_reason: u32,
        tlm_summary: (u64, u64, u32),
    ) {
        let mut h = 0usize;
        while h < 8 {
            let pc = hal.read32(regs::npu_csr_pc(h as u8));
            let sp = hal.read32(regs::npu_csr_sp(h as u8));
            let ra = hal.read32(regs::npu_csr_ra(h as u8));
            let mon = self.harts[h];
            self.blackbox.harts[h] = BlackboxHartEntry {
                state: mon.state,
                last_beat: mon.last_beat,
                miss: mon.miss,
                safe_point: mon.safe_point,
                live_pc: pc,
                live_sp: sp,
                live_ra: ra,
            };
            // Mirror live CSR snapshot into `.sram_priv` struct w3_hart[h]
            let hs_base = regs::W3_BASE + W3_SH_HART_BASE_OFF + (h as u32) * W3_SH_HART_STRIDE;
            hal.write32(hs_base + 0x00, mon.state as u32);
            hal.write32(hs_base + 0x08, mon.last_beat);
            hal.write32(hs_base + 0x10, pc);
            hal.write32(hs_base + 0x14, sp);
            hal.write32(hs_base + 0x18, ra);
            hal.write32(hs_base + 0x1C, if mon.safe_point { 1 } else { 0 });
            if hal.read32(hs_base + 0x20) == 0 {
                hal.write32(hs_base + 0x04, trigger_reason);
                hal.write32(hs_base + 0x0C, pc);
                hal.write32(hs_base + 0x24, W3_SYNTH_MCAUSE);
                hal.write32(hs_base + 0x28, pc);
                hal.write32(hs_base + 0x2C, 0);
                hal.write32(hs_base + 0x30, ra);
                hal.write32(hs_base + 0x34, sp);
            }
            hal.write32(hs_base + 0x38, mon.bypass_seq);
            hal.write32(hs_base + 0x3C, mon.miss);
            h += 1;
        }
        self.blackbox.valid = true;
        self.blackbox.snapshot_seq = self.blackbox.snapshot_seq.wrapping_add(1);
        self.blackbox.trigger_reason = trigger_reason;
        self.blackbox.trigger_tick = self.wd_beat;
        self.blackbox.bypass_mask = self.bypass_mask;
        self.blackbox.stall_mask = self.stall_mask;
        self.blackbox.tlm_total_pkts = tlm_summary.0;
        self.blackbox.tlm_total_bytes = tlm_summary.1;
        self.blackbox.tlm_epoch = tlm_summary.2;

        // Persist host-visible T6 Blackbox summary block into `.sram_priv` (`0x3E90_7F00..0x3E90_7F2C`).
        // Clear magic first + fence_rw, write full payload, fence_rw, then publish magic last
        // so concurrent host readers never observe torn snapshots under a valid T6BB magic.
        let bb = regs::W3_BASE + W3_SH_BLACKBOX_OFF;
        hal.write32(bb + 0x00, 0);
        hal.fence_rw();
        hal.write32(bb + 0x04, self.blackbox.snapshot_seq);
        hal.write32(bb + 0x08, trigger_reason);
        hal.write32(bb + 0x0C, self.wd_beat);
        hal.write32(bb + 0x10, self.bypass_mask);
        hal.write32(bb + 0x14, self.stall_mask);
        hal.write32(bb + 0x18, tlm_summary.0 as u32);
        hal.write32(bb + 0x1C, (tlm_summary.0 >> 32) as u32);
        hal.write32(bb + 0x20, tlm_summary.1 as u32);
        hal.write32(bb + 0x24, (tlm_summary.1 >> 32) as u32);
        hal.write32(bb + 0x28, tlm_summary.2);
        hal.fence_rw();
        hal.write32(bb + 0x00, T6_BLACKBOX_MAGIC);
        hal.fence_rw();
    }

    /// Mirror all 8 harts' live W3 state, beat, CSRs (`PC`/`SP`/`RA`), safe-point flag,
    /// `bypass_seq`, and `miss` into `.sram_priv` (`0x3E90_7840 + h * 0x40`) so
    /// `/sys/kernel/debug/airoha_npu/selfheal` reports real-time per-hart liveness.
    #[inline(never)]
    fn mirror_harts_to_sram<H: MmioOps>(&self, hal: &H) {
        let mut h = 0usize;
        while h < 8 {
            let hs_base = regs::W3_BASE + W3_SH_HART_BASE_OFF + (h as u32) * W3_SH_HART_STRIDE;
            let pc = hal.read32(regs::npu_csr_pc(h as u8));
            let sp = hal.read32(regs::npu_csr_sp(h as u8));
            let ra = hal.read32(regs::npu_csr_ra(h as u8));
            let mon = self.harts[h];
            hal.write32(hs_base + 0x00, mon.state as u32);
            hal.write32(hs_base + 0x08, mon.last_beat);
            if mon.miss == 0 {
                hal.write32(hs_base + 0x0C, pc);
            }
            hal.write32(hs_base + 0x10, pc);
            hal.write32(hs_base + 0x14, sp);
            hal.write32(hs_base + 0x18, ra);
            hal.write32(hs_base + 0x1C, if mon.safe_point { 1 } else { 0 });
            hal.write32(hs_base + 0x38, mon.bypass_seq);
            hal.write32(hs_base + 0x3C, mon.miss);
            h += 1;
        }
    }

    /// Hart 0 periodic poll (backwards-compatible wrapper passing `(0, 0, 0)` TLM summary).
    pub fn hart0_poll<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        live_beats: &[u32; 8],
        safe_points: &[bool; 8],
    ) -> bool {
        self.hart0_poll_with_tlm(hal, live_beats, safe_points, (0, 0, 0))
    }

    /// Hart 0 periodic poll with live TLM totals for host-visible T6 Blackbox snapshots.
    /// Processes MIB15, checks ABI v2 10ms Q8 flush timer, handles >5x tick overrun baseline reset
    /// (matching `ClankerNPU/npu_w3.c::w3_hart0_poll`), and runs the 50ms watchdog tick.
    pub fn hart0_poll_with_tlm<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        live_beats: &[u32; 8],
        safe_points: &[bool; 8],
        tlm_summary: (u64, u64, u32),
    ) -> bool {
        self.handle_mib15(hal);
        self.last_tick_critical_trigger = T6_TRIGGER_NONE;

        let now = hal.mcycle();

        // Check ABI v2 Q8 10ms coalescing timeout
        if self.abi_v2_q8_coalesce && self.pending_q8 > 0 {
            let coalesce_cycles = self.coalesce_timeout_cycles(hal);
            if now.wrapping_sub(self.first_pending_cycle) >= coalesce_cycles {
                self.flush_q8_batch(hal);
            }
        }

        // Check 50ms watchdog tick
        let elapsed = now.wrapping_sub(self.next_tick_cycle);
        if (elapsed as i32) < 0 {
            return false;
        }

        let tc = self.tick_cycles(hal);
        self.next_tick_cycle = now.wrapping_add(tc);
        self.wd_beat = self.wd_beat.wrapping_add(1);
        self.harts[0].state = W3HartState::Alive;
        self.harts[0].last_beat = live_beats[0];
        self.recorded_beats[0] = live_beats[0];
        self.harts[0].miss = 0;
        self.harts[0].safe_point = safe_points[0];

        // Oracle elapsed-overrun guard (`ClankerNPU/npu_w3.c::w3_hart0_poll`):
        // If Hart 0 itself was delayed > 5 ticks (> 250 ms), resync all hart baselines
        // without accumulating false misses or triggering spurious BYPASS.
        if elapsed > tc.saturating_mul(5) {
            self.overrun_count = self.overrun_count.wrapping_add(1);
            let mut h = 1usize;
            while h < 8 {
                if self.harts[h].state != W3HartState::Bypass {
                    self.harts[h].last_beat = live_beats[h];
                    self.recorded_beats[h] = live_beats[h];
                    self.harts[h].miss = 0;
                    self.harts[h].state = W3HartState::Alive;
                    self.stall_mask &= !(1u32 << h);
                }
                h += 1;
            }
            hal.write32(regs::W3_BASE + 0x14, self.next_tick_cycle);
            hal.write32(regs::W3_BASE + 0x20, self.wd_beat);
            hal.write32(regs::W3_BASE + 0x24, self.overrun_count);
            self.mirror_harts_to_sram(hal);
            self.update_mib16(hal);
            hal.fence_rw();
            return true;
        }

        // 1. Check Data SRAM guard canaries (urgent bypass on corruption)
        if !self.check_sram_guard(hal) {
            self.flags |= W3_F_GUARD_FAULT;
            self.guard_faults = self.guard_faults.wrapping_add(1);
            self.last_tick_critical_trigger = T6_TRIGGER_GUARD_FAULT;
            self.enqueue_urgent_event(hal, W3_EVT_HART, 0, W3_HF_FAULT);
        }

        // 2. Scan Harts 1..7 liveness
        let mut h = 1usize;
        while h < 8 {
            let live = live_beats[h];
            let rec = self.recorded_beats[h];
            let beat = if live != self.harts[h].last_beat {
                live
            } else if rec != self.harts[h].last_beat {
                rec
            } else {
                live
            };
            let safe = safe_points[h];
            let prev_state = self.harts[h].state;
            self.harts[h].safe_point = safe;

            if prev_state == W3HartState::Bypass {
                h += 1;
                continue;
            }

            if beat != self.harts[h].last_beat {
                self.harts[h].last_beat = beat;
                self.recorded_beats[h] = beat;
                self.harts[h].miss = 0;
                self.harts[h].state = W3HartState::Alive;
                self.stall_mask &= !(1u32 << h);
            } else {
                self.harts[h].miss = self.harts[h].miss.saturating_add(1);
                let miss = self.harts[h].miss;
                // AN7581 BYPASS whitelist is Hart 6 only (whitepaper C11)
                let is_bypass_candidate = h == 6;
                let threshold = if is_bypass_candidate { 2 } else { 3 };

                if miss < threshold {
                    self.harts[h].state = W3HartState::Suspect;
                } else if is_bypass_candidate && safe && prev_state != W3HartState::NonBypassable {
                    self.harts[h].state = W3HartState::Bypass;
                    self.harts[h].bypass_seq = self.harts[h].bypass_seq.wrapping_add(1);
                    self.bypass_mask |= 1u32 << h;
                    self.stall_mask |= 1u32 << h;
                    self.last_tick_critical_trigger = T6_TRIGGER_HART_BYPASS;
                    self.enqueue_urgent_event(
                        hal,
                        W3_EVT_HART,
                        h as u32,
                        W3_HF_STALL | W3_HF_BYPASS,
                    );
                } else {
                    self.harts[h].state = W3HartState::NonBypassable;
                    self.stall_mask |= 1u32 << h;
                    if prev_state != W3HartState::NonBypassable {
                        self.last_tick_critical_trigger = T6_TRIGGER_NONBYPASSABLE;
                        self.enqueue_urgent_event(
                            hal,
                            W3_EVT_HART,
                            h as u32,
                            W3_HF_STALL | W3_HF_NONBYPASSABLE,
                        );
                    }
                }
            }
            h += 1;
        }

        // Auto-capture T6 Blackbox CSR + live TLM totals into `.sram_priv` on any critical trigger.
        if self.last_tick_critical_trigger != T6_TRIGGER_NONE {
            self.capture_blackbox(hal, self.last_tick_critical_trigger, tlm_summary);
        }

        // Mirror updated header state and live per-hart status to .sram_priv and MIB16
        hal.write32(regs::W3_BASE + 0x0C, self.flags);
        hal.write32(regs::W3_BASE + 0x14, self.next_tick_cycle);
        hal.write32(regs::W3_BASE + 0x18, self.bypass_mask);
        hal.write32(regs::W3_BASE + 0x1C, self.stall_mask);
        hal.write32(regs::W3_BASE + 0x20, self.wd_beat);
        hal.write32(regs::W3_BASE + 0x24, self.overrun_count);
        hal.write32(regs::W3_BASE + 0x2C, self.prod_seq);
        self.mirror_harts_to_sram(hal);
        self.update_mib16(hal);
        hal.fence_rw();
        true
    }

    /// Flush all pending events as a single ABI-compliant Q8 notification post (`MBQ_NOTIFY`).
    /// Writes the record into `.sram_priv` `w3_sh.rec[slot]` (12 x 64 B at `+0x260`), acquires
    /// `MBOX_NOTIFY_MUTEX_ID` (hardware mutex 30) via `try_lock`, and posts `ring_id = 0`
    /// (`W3_NOTIFY_RING_ID`) with `(slot << 16) | 64` in `CTRL1` and `fence_rw()` around `CTRL2`.
    pub fn flush_q8_batch<H: MmioOps + CacheOps + HwMutexOps>(&mut self, hal: &H) -> u32 {
        let count = self.pending_q8;
        if count == 0 {
            return 0;
        }
        // AN7581 HW_MUTEX client ports are only 2 bits (`hart & 3`); Hart 0 and
        // Hart 4 share Port 0 and concurrent acquisition can latch the bus
        // (RELEASE-BENCH-CERT-REPORT erratum).  Q8 notifications are produced
        // exclusively by Hart 0 (W3 supervisor + Hart-0 mailbox ISR), so
        // mutual exclusion with other firmware harts reduces to the
        // `PrevUnacked` DONE handshake in MBQ_NOTIFY_CTRL3, which is checked
        // below; do NOT acquire HW mutex 30 here.
        let _ = MBOX_NOTIFY_MUTEX_ID;
        let slot = if self.q8_ring_slot < W3_NOTIFY_RING_SLOTS {
            self.q8_ring_slot
        } else {
            0
        };
        let last_idx = self.ring_head.wrapping_sub(1) & (W3_EVENT_RING_CAP - 1);
        let ev = self.ring[last_idx];

        // Populate 64-byte `W3Notify` (`struct w3_notify`) in `.sram_priv` `w3_sh.rec[slot]`
        // Exact ABI offsets (`npu-abi-spec::w3::W3Notify` / `ClankerNPU/npu_w3.h`):
        //   0x00: type, 0x04: seq, 0x08: tick, 0x0C: hart,
        //   0x10..0x1C: a, b, c, d,
        //   0x20..0x30: mcause, mepc, mtval, ra, sp,
        //   0x34: magic (W3_NOTIFY_MAGIC), 0x38: flags, 0x3C: rsv.
        let rec_base = regs::W3_BASE + W3_SH_REC_BASE_OFF + slot * W3_NOTIFY_REC_LEN;
        let (mcause, mepc, mtval, ra, sp) = if ev.hart < 8 {
            let hs = regs::W3_BASE + W3_SH_HART_BASE_OFF + ev.hart * W3_SH_HART_STRIDE;
            (
                hal.read32(hs + 0x24),
                hal.read32(hs + 0x28),
                hal.read32(hs + 0x2C),
                hal.read32(hs + 0x30),
                hal.read32(hs + 0x34),
            )
        } else {
            (0, 0, 0, 0, 0)
        };
        hal.write32(rec_base + 0x00, ev.evt_type);
        hal.write32(rec_base + 0x04, ev.seq);
        hal.write32(rec_base + 0x08, ev.tick);
        hal.write32(rec_base + 0x0C, ev.hart);
        hal.write32(rec_base + 0x10, ev.flags);
        hal.write32(rec_base + 0x14, count);
        hal.write32(rec_base + 0x18, self.bypass_mask);
        hal.write32(rec_base + 0x1C, self.stall_mask);
        hal.write32(rec_base + 0x20, mcause);
        hal.write32(rec_base + 0x24, mepc);
        hal.write32(rec_base + 0x28, mtval);
        hal.write32(rec_base + 0x2C, ra);
        hal.write32(rec_base + 0x30, sp);
        hal.write32(rec_base + 0x34, W3_NOTIFY_MAGIC);
        hal.write32(rec_base + 0x38, ev.flags);
        hal.write32(rec_base + 0x3C, 0);
        // Mirror `header.prod_seq` (`+0x2C`) before doorbell so host's `rec.seq <= prod_seq` holds.
        hal.write32(regs::W3_BASE + 0x2C, self.prod_seq);
        hal.fence_rw();

        let ctrl0 = (W3_MIB_MAGIC << 16) | ((W3_NOTIFY_RING_ID & 0xFF) << 8);
        let ctrl1 = ((slot & 0xFFFF) << 16) | (W3_NOTIFY_REC_LEN & 0xFFFF);
        let ctrl3 = ((regs::MFUNC_NOTIFY & 0xF) << 11) | (1u32 << 10);

        let sts = hal.read32(regs::mbq_ctrl3(regs::MBQ_NOTIFY)) & 0xFFFF;
        if sts != 0 && (sts & (1u32 << 1)) == 0 {
            // Previous Q8 record still unacknowledged by the host: defer.
            self.q8_mutex_busy = self.q8_mutex_busy.wrapping_add(1);
            return 0;
        }
        hal.write32(regs::mbq_ctrl0(regs::MBQ_NOTIFY), ctrl0);
        hal.write32(regs::mbq_ctrl1(regs::MBQ_NOTIFY), ctrl1);
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), ctrl3);
        hal.fence_rw();
        let next_db = hal.read32(regs::mbq_ctrl2(regs::MBQ_NOTIFY)).wrapping_add(1);
        hal.write32(regs::mbq_ctrl2(regs::MBQ_NOTIFY), next_db);
        hal.fence_rw();

        self.q8_ring_slot = if slot + 1 >= W3_NOTIFY_RING_SLOTS {
            0
        } else {
            slot + 1
        };
        self.q8_posts = self.q8_posts.wrapping_add(1);
        self.q8_events_flushed = self.q8_events_flushed.wrapping_add(count);
        if self.abi_v2_q8_coalesce && count > 1 {
            self.q8_coalesced_batches = self.q8_coalesced_batches.wrapping_add(1);
        }
        self.pending_q8 = 0;

        // Mirror ring control counters to `.sram_priv` (`struct w3_ring_ctl` at +0x240);
        // leave `tail` (+0x04) untouched for host-acked tail tracking.
        hal.write32(regs::W3_BASE + W3_SH_RING_CTL_OFF + 0x00, self.q8_ring_slot);
        hal.write32(regs::W3_BASE + W3_SH_RING_CTL_OFF + 0x08, self.q8_posts);
        hal.write32(regs::W3_BASE + W3_SH_RING_CTL_OFF + 0x0C, self.q8_drops);
        hal.write32(regs::W3_BASE + W3_SH_RING_CTL_OFF + 0x10, self.q8_coalesced_batches);
        hal.fence_rw();
        count
    }

    pub fn handle_mib15<H: MmioOps + CacheOps>(&mut self, hal: &H) -> bool {
        let val = hal.read32(regs::NPU_MIB_W3_SELFHEAL_CTL);
        if (val >> 16) != W3_MIB_MAGIC {
            return false;
        }
        let flags = val & 0xFFFF;
        // Fail-closed: reject any unknown/reserved bits or conflicting ARM_INJECT + CLEAR_INJECT.
        let conflicting_inject =
            (flags & W3_MIB_FLAG_ARM_INJECT) != 0 && (flags & W3_MIB_FLAG_CLEAR_INJECT) != 0;
        if (flags & !W3_MIB_VALID_FLAGS) != 0 || conflicting_inject {
            self.mib15_rejected = self.mib15_rejected.wrapping_add(1);
            // Fail-closed on malformed MIB15: conservatively revert WFI switches to Fail-Open.
            self.ctrl_wfi_en = false;
            self.hart3_src95_wfi_en = false;
            hal.write32(regs::NPU_MIB_W3_SELFHEAL_CTL, 0);
            hal.fence_rw();
            return false;
        }
        // Level-latch runtime control switches (`0x5733_0000` idempotently resets all three to false).
        self.thermal_pause_noncrit = (flags & W3_MIB_FLAG_THERMAL_PAUSE_NONCRIT) != 0;
        self.ctrl_wfi_en = (flags & W3_MIB_FLAG_CTRL_WFI_EN) != 0;
        self.hart3_src95_wfi_en = (flags & W3_MIB_FLAG_HART3_SRC95_WFI_EN) != 0;
        if (flags & W3_MIB_FLAG_ARM) != 0 {
            self.flags |= W3_F_ENABLED | W3_F_SELFHEAL;
        }
        if (flags & W3_MIB_FLAG_ARM_INJECT) != 0 {
            self.flags |= W3_F_ENABLED | W3_F_SELFHEAL | W3_F_INJECT;
        }
        if (flags & W3_MIB_FLAG_CLEAR_INJECT) != 0 {
            self.flags &= !W3_F_INJECT;
        }
        if (flags & W3_MIB_FLAG_STRICT_LOSSLESS) != 0 {
            self.flags |= W3_F_STRICT_LOSSLESS;
        }
        // Note: ABI v2 Q8 coalescing is governed strictly by `MIB30` (`sync_mib30_v2`);
        // `MIB15` bit 4 cannot bypass `MIB30` gating.
        if (flags & W3_MIB_FLAG_CLEAR_EVENTS) != 0 {
            self.pending_q8 = 0;
            self.ring_head = 0;
            self.q8_ring_slot = 0;
            hal.write32(regs::W3_BASE + W3_SH_RING_CTL_OFF + 0x00, 0);
            hal.write32(regs::W3_BASE + W3_SH_RING_CTL_OFF + 0x04, 0);
            let mut s = 0u32;
            while s < W3_NOTIFY_RING_SLOTS {
                let rec = regs::W3_BASE + W3_SH_REC_BASE_OFF + s * W3_NOTIFY_REC_LEN;
                hal.write32(rec + 0x34, 0);
                s += 1;
            }
        }
        hal.write32(regs::W3_BASE + 0x0C, self.flags);
        hal.write32(regs::NPU_MIB_W3_SELFHEAL_CTL, 0);
        self.update_mib16(hal);
        hal.fence_rw();
        true
    }

    fn check_sram_guard<H: MmioOps>(&self, hal: &H) -> bool {
        let mut off = 0u32;
        while off < regs::SRAM_GUARD1_SIZE {
            if hal.read32(regs::SRAM_GUARD1_BASE + off) != regs::SRAM_GUARD_CANARY {
                return false;
            }
            off += 4;
        }
        true
    }

    fn update_mib16<H: MmioOps>(&self, hal: &H) {
        let st = (self.bypass_mask & 0xFF)
            | ((self.flags & 0xFF) << 8)
            | (W3_VERSION << 16);
        hal.write32(regs::NPU_MIB_W3_SELFHEAL_STATUS, st);
    }

    #[inline]
    fn tick_cycles<H: CycleCounter>(&self, hal: &H) -> u32 {
        let mhz = hal.cpu_clock_mhz();
        let tc = W3_TICK_MS.saturating_mul(mhz).saturating_mul(1000);
        if tc == 0 { 1 } else { tc }
    }

    #[inline]
    fn coalesce_timeout_cycles<H: CycleCounter>(&self, hal: &H) -> u32 {
        let mhz = hal.cpu_clock_mhz();
        let tc = W3_Q8_COALESCE_MS.saturating_mul(mhz).saturating_mul(1000);
        if tc == 0 { 1 } else { tc }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use npu_hal_iface::HwMutexGuard;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum HalOp {
        Write(u32, u32),
        Fence,
    }

    struct RecordingHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        ops: RefCell<Vec<HalOp>>,
        cycles: RefCell<u32>,
    }

    impl RecordingHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                ops: RefCell::new(Vec::new()),
                cycles: RefCell::new(0),
            }
        }

        fn advance_ms(&self, ms: u32) {
            let mut c = self.cycles.borrow_mut();
            // 1 MHz clock => 1000 cycles/ms
            *c = c.wrapping_add(ms.wrapping_mul(1000));
        }

        fn init_guard_canary(&self) {
            let mut off = 0u32;
            while off < regs::SRAM_GUARD1_SIZE {
                self.write32(regs::SRAM_GUARD1_BASE + off, regs::SRAM_GUARD_CANARY);
                off += 4;
            }
        }
    }

    impl MmioOps for RecordingHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.mem.borrow_mut().insert(addr, val);
            self.ops.borrow_mut().push(HalOp::Write(addr, val));
        }
    }

    impl CycleCounter for RecordingHal {
        fn mcycle(&self) -> u32 {
            *self.cycles.borrow()
        }
        fn cpu_clock_mhz(&self) -> u32 {
            1
        }
    }

    impl CacheOps for RecordingHal {
        fn fence_rw(&self) {
            self.ops.borrow_mut().push(HalOp::Fence);
        }
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        fn dcache_wb_inv_line_0xfc0(&self, _addr: u32) {}
        fn dcache_inv_range(&self, _addr: u32, _len: u32) {}
        fn dcache_wb_inv_range(&self, _addr: u32, _len: u32) {}
    }

    struct DummyMutexGuard(u8);
    impl HwMutexGuard for DummyMutexGuard {
        fn mutex_id(&self) -> u8 {
            self.0
        }
    }
    impl HwMutexOps for RecordingHal {
        type Guard<'a> = DummyMutexGuard;
        fn try_lock(&self, mutex_id: u8) -> Option<Self::Guard<'_>> {
            Some(DummyMutexGuard(mutex_id))
        }
    }

    #[test]
    fn test_w3_init_publishes_magic_last() {
        let hal = RecordingHal::new();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);

        let ops = hal.ops.borrow();
        let magic_pos = ops
            .iter()
            .rposition(|op| *op == HalOp::Write(regs::W3_BASE + 0x00, W3_MAGIC))
            .expect("W3_MAGIC must be published during init");
        let ver_pos = ops
            .iter()
            .position(|op| *op == HalOp::Write(regs::W3_BASE + 0x04, W3_VERSION))
            .expect("W3_VERSION must be written");
        let size_pos = ops
            .iter()
            .position(|op| *op == HalOp::Write(regs::W3_BASE + 0x08, regs::W3_SIZE))
            .expect("W3_SIZE must be written");
        let flags_pos = ops
            .iter()
            .position(|op| *op == HalOp::Write(regs::W3_BASE + 0x0C, W3_F_ENABLED | W3_F_SELFHEAL))
            .expect("W3 flags must be written");
        let tick_pos = ops
            .iter()
            .position(|op| *op == HalOp::Write(regs::W3_BASE + 0x10, W3_TICK_MS))
            .expect("W3_TICK_MS must be written");

        assert!(ver_pos < magic_pos, "version must precede W3_MAGIC");
        assert!(size_pos < magic_pos, "size must precede W3_MAGIC");
        assert!(flags_pos < magic_pos, "flags must precede W3_MAGIC");
        assert!(tick_pos < magic_pos, "tick_ms must precede W3_MAGIC");

        let has_fence_before_magic = ops[tick_pos..magic_pos]
            .iter()
            .any(|op| *op == HalOp::Fence);
        assert!(
            has_fence_before_magic,
            "fence_rw() must separate header fields from W3_MAGIC publish"
        );
        assert_eq!(hal.read32(regs::W3_BASE + 0x00), W3_MAGIC);
    }

    #[test]
    fn test_w3_record_hart_beat_no_preconsume_and_stall_mask_recovery() {
        let hal = RecordingHal::new();
        hal.init_guard_canary();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);

        let mut beats = [0u32; 8];
        let safe_points = [true; 8];

        // 1) Healthy phase: all worker harts 1..7 beat every 50 ms tick via `record_hart_beat`.
        // Previously, record_hart_beat pre-consumed `last_beat`, causing every healthy
        // hart to be falsely marked Suspect(miss=1) on every poll.
        for _tick in 0..5 {
            for h in 1..8usize {
                beats[h] = beats[h].wrapping_add(1);
                w3.record_hart_beat(h as u8, beats[h], true);
            }
            hal.advance_ms(W3_TICK_MS);
            w3.hart0_poll_with_tlm(&hal, &beats, &safe_points, (0, 0, 0));

            assert_eq!(w3.stall_mask, 0, "healthy harts must never set stall_mask");
            for h in 1..8usize {
                assert_eq!(
                    w3.harts[h].state,
                    W3HartState::Alive,
                    "healthy hart {h} must stay Alive, not Suspect"
                );
                assert_eq!(w3.harts[h].miss, 0, "healthy hart {h} must have miss == 0");
            }
        }

        // 2) Stall phase: hart 3 stops beating for 3 ticks (threshold=3 for non-Hart-6).
        for _tick in 0..3 {
            for h in [1usize, 2, 4, 5, 6, 7] {
                beats[h] = beats[h].wrapping_add(1);
                w3.record_hart_beat(h as u8, beats[h], true);
            }
            hal.advance_ms(W3_TICK_MS);
            w3.hart0_poll_with_tlm(&hal, &beats, &safe_points, (0, 0, 0));
        }
        assert_ne!(
            w3.stall_mask & (1 << 3),
            0,
            "stalled hart 3 must set bit 3 in stall_mask"
        );
        assert_eq!(hal.read32(regs::W3_BASE + 0x1C), 1 << 3);
        assert_eq!(w3.harts[3].state, W3HartState::NonBypassable);
        for h in [1usize, 2, 4, 5, 6, 7] {
            assert_eq!(w3.harts[h].state, W3HartState::Alive);
            assert_eq!(w3.harts[h].miss, 0);
        }

        // 3) Recovery phase: hart 3 resumes beating.
        for h in 1..8usize {
            beats[h] = beats[h].wrapping_add(1);
            w3.record_hart_beat(h as u8, beats[h], true);
        }
        hal.advance_ms(W3_TICK_MS);
        w3.hart0_poll_with_tlm(&hal, &beats, &safe_points, (0, 0, 0));

        assert_eq!(
            w3.stall_mask, 0,
            "stall_mask must clear cleanly once stalled hart recovers"
        );
        assert_eq!(w3.harts[3].state, W3HartState::Alive);
        assert_eq!(w3.harts[3].miss, 0);
        assert_eq!(hal.read32(regs::W3_BASE + 0x1C), 0);
    }

    #[test]
    fn test_w3_mirrors_live_per_hart_status_to_sram_priv() {
        let hal = RecordingHal::new();
        hal.init_guard_canary();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);

        for h in 0..8u8 {
            hal.write32(regs::npu_csr_pc(h), 0x8400_1000 + (h as u32) * 0x10);
            hal.write32(regs::npu_csr_sp(h), 0x8403_FF00 - (h as u32) * 0x100);
            hal.write32(regs::npu_csr_ra(h), 0x8400_2000 + (h as u32) * 0x10);
        }

        let beats = [10u32, 20, 30, 40, 50, 60, 70, 80];
        let safe_points = [true; 8];
        hal.advance_ms(W3_TICK_MS);
        assert!(w3.hart0_poll_with_tlm(&hal, &beats, &safe_points, (0, 0, 0)));

        assert_ne!(hal.read32(regs::W3_BASE + 0x14), 0);
        for h in 0..8u32 {
            let hs = regs::W3_BASE + W3_SH_HART_BASE_OFF + h * W3_SH_HART_STRIDE;
            assert_eq!(hal.read32(hs + 0x00), W3HartState::Alive as u32);
            assert_eq!(hal.read32(hs + 0x08), beats[h as usize]);
            assert_eq!(hal.read32(hs + 0x0C), 0x8400_1000 + h * 0x10);
            assert_eq!(hal.read32(hs + 0x10), 0x8400_1000 + h * 0x10);
            assert_eq!(hal.read32(hs + 0x14), 0x8403_FF00 - h * 0x100);
            assert_eq!(hal.read32(hs + 0x18), 0x8400_2000 + h * 0x10);
            assert_eq!(hal.read32(hs + 0x1C), 1);
            assert_eq!(hal.read32(hs + 0x3C), 0);
        }
    }

    #[test]
    fn test_w3_mib15_unified_control_plane_latch_reset_and_reject() {
        let hal = RecordingHal::new();
        hal.init_guard_canary();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);

        // Cold-boot defaults: all 3 switches strictly false (100% Fail-Open).
        assert!(!w3.thermal_pause_noncrit());
        assert!(!w3.ctrl_wfi_en());
        assert!(!w3.hart3_src95_wfi_en());
        assert_eq!(w3.latched_mib15_thermal_word(), 0);

        // Host writes bit 6 (thermal pause): accepted with mib15_rejected == 0 and latched even after MIB15 cleared.
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_THERMAL_PAUSE_NONCRIT,
        );
        assert!(w3.handle_mib15(&hal));
        assert_eq!(w3.mib15_rejected, 0);
        assert_eq!(hal.read32(regs::NPU_MIB_W3_SELFHEAL_CTL), 0);
        assert!(w3.thermal_pause_noncrit());
        assert!(!w3.ctrl_wfi_en());
        assert!(!w3.hart3_src95_wfi_en());
        assert_eq!(w3.latched_mib15_thermal_word(), 0x5733_0040);

        // Host enables all three bits (6 | 7 | 8 = 0x01C0).
        hal.write32(regs::NPU_MIB_W3_SELFHEAL_CTL, 0x5733_01C0);
        assert!(w3.handle_mib15(&hal));
        assert_eq!(w3.mib15_rejected, 0);
        assert!(w3.thermal_pause_noncrit());
        assert!(w3.ctrl_wfi_en());
        assert!(w3.hart3_src95_wfi_en());

        // Malformed reserved bit 9 (0x5733_0200): fail-closed reject + conservatively disarm WFI.
        hal.write32(regs::NPU_MIB_W3_SELFHEAL_CTL, 0x5733_0200);
        assert!(!w3.handle_mib15(&hal));
        assert_eq!(w3.mib15_rejected, 1);
        assert_eq!(hal.read32(regs::NPU_MIB_W3_SELFHEAL_CTL), 0);
        assert!(!w3.ctrl_wfi_en());
        assert!(!w3.hart3_src95_wfi_en());

        // Valid 0x5733_0000 idempotently resets all three switches to false.
        hal.write32(regs::NPU_MIB_W3_SELFHEAL_CTL, 0x5733_0000);
        assert!(w3.handle_mib15(&hal));
        assert_eq!(w3.mib15_rejected, 1);
        assert!(!w3.thermal_pause_noncrit());
        assert!(!w3.ctrl_wfi_en());
        assert!(!w3.hart3_src95_wfi_en());
        assert_eq!(w3.latched_mib15_thermal_word(), 0);
    }
}
