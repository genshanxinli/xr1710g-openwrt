//! AN7581 eMLSR Compact Stall Detector (256 slots x 32 B in fixed DRAM window).
//!
//! Reference: `ClankerNPU/npu_w3.h` & `npu_w3.c::w3_p1_scan`.
//! - Zero Buffer SRAM consumption: operates strictly over DRAM shared windows
//!   `EMLSR_TABLE_BASE = 0x441A_5000` (256 × 32 B) and `WCID_SLOT_BASE = 0x441A_7000` (1024 × 1 B)
//!   plus `.sram_priv` `active_mask` (`0x3E90_7800 + 0x560`) and `pause_mask` (`0x3E90_7800 + 0x680`).
//! - Exact thresholds (50 ms W3 ticks):
//!   - `W3_P1_MIN_INFLIGHT = 4`
//!   - `W3_P1_TX_STALL_TICKS = 4` (200 ms)
//!   - `W3_P1_BA_STALL_TICKS = 10` (500 ms)
//!   - `W3_P1_BA_MIN_WIN = 1`

use npu_hal_iface::{regs, CacheOps, CycleCounter, HwMutexOps, MmioOps};

use crate::w3::{W3Supervisor, W3_EVT_CLEAR, W3_EVT_EMLSR};

pub const EMLSR_SLOTS: usize = 256;
pub const WCID_SLOT_INVALID: usize = 0xFF;
pub const EMLSR_WCID_COUNT: usize = 1024;
pub const EMLSR_SLOT_SIZE: u32 = 32;
pub const EMLSR_TABLE_BASE: u32 = 0x441A_5000; // uncached alias of 0x841A_5000
pub const WCID_SLOT_BASE: u32 = 0x441A_7000; // uncached alias of 0x841A_7000

pub const W3_ACTIVE_MASK_OFF: u32 = 0x560;
pub const W3_PAUSE_MASK_OFF: u32 = 0x680;

// eMLSR host_ctl bits (host-owned)
pub const W3_EM_ARMED: u32 = 1 << 0;
pub const W3_EM_EMLSR: u32 = 1 << 1;
pub const W3_EM_ACTIVE: u32 = 1 << 2;
pub const W3_EM_PENDING: u32 = 1 << 3;
pub const W3_EM_EXPECT_PAUSE: u32 = 1 << 4;
pub const W3_EM_REQUEST_REROUTE: u32 = 1 << 5;
pub const W3_EM_NO_BA_OBSERVER: u32 = 1 << 6;
pub const W3_EM_GEN_SHIFT: u32 = 8;
pub const W3_EM_GEN_MASK: u32 = 0xFFFF;

// eMLSR firmware fw_state low-byte flags
pub const W3_EMF_TX_STALL: u32 = 1 << 0;
pub const W3_EMF_BA_STALL: u32 = 1 << 1;
pub const W3_EMF_THROTTLED: u32 = 1 << 2;
pub const W3_EMF_STALL_NOTIFIED: u32 = 1 << 3;
pub const W3_EMF_CLEAR_PENDING: u32 = 1 << 4;
pub const W3_EMF_NO_BA_OBSERVER: u32 = 1 << 5;

// eMLSR event flags
pub const W3_EF_TX_STALL: u32 = 1 << 0;
pub const W3_EF_BA_STALL: u32 = 1 << 1;
pub const W3_EF_THROTTLED: u32 = 1 << 2;
pub const W3_EF_REROUTE_REQ: u32 = 1 << 3;
pub const W3_EF_CLEAR: u32 = 1 << 4;
pub const W3_EF_NO_BA_OBSERVER: u32 = 1 << 5;

// eMLSR reason codes
pub const W3_EMR_TX_DONE_NO_PROGRESS: u32 = 1;
pub const W3_EMR_BA_WINDOW_NO_PROGRESS: u32 = 2;
pub const W3_EMR_INACTIVE: u32 = 5;
pub const W3_EMR_EXPECT_PAUSE: u32 = 6;
pub const W3_EMR_RECOVERED: u32 = 7;

// Detection thresholds (50 ms ticks, matching ClankerNPU/npu_w3.h)
pub const W3_P1_MIN_INFLIGHT: u32 = 4;
pub const W3_P1_TX_STALL_TICKS: u32 = 4;
pub const W3_P1_BA_STALL_TICKS: u32 = 10;
pub const W3_P1_BA_MIN_WIN: u32 = 1;

/// Planned `CANON-078` slot ledger reservation for EMLSR link scoring (`23`).
///
/// **AN7581 `HW_MUTEX` 2-bit Port Aliasing Erratum & Gate 6a (`audit_hart067_no_hw_mutex`)**:
/// AN7581 hardware mutexes expose only 2-bit client ports (`hart & 3`): Hart 0<->4 (Port 0),
/// Hart 6<->2 (Port 2), and Hart 7<->3 (Port 3) alias on the bus, so concurrent acquisition
/// can latch the SoC bus. Therefore, runtime cross-hart reads/writes of `EmlsrLinkScorer`
/// MUST NOT invoke physical `HW_MUTEX` from Hart 0/6/7; instead, they use a lockless
/// single-writer + even `seq_gen` double-read consistency protocol.
pub const EMLSR_SCORE_LOCK_MUTEX_ID: u8 = 23;
/// Permanently forbidden `HW_MUTEX` slot (slot 30, aliased with Hart 0/4 Q8 notify erratum).
pub const EMLSR_FORBIDDEN_MUTEX_ID: u8 = 30;

/// Fixed-point EMLSR/MLO link switch scoring thresholds and anti-ping-pong dwell cooldown.
pub const EMLSR_SCORE_SWITCH_THRESHOLD: u8 = 65;
pub const EMLSR_SCORE_RECOVER_THRESHOLD: u8 = 35;
/// Minimum dwell cooldown (`6 * 50 ms = 300 ms`) between link-switch state transitions.
pub const EMLSR_SWITCH_MIN_DWELL_TICKS: u8 = 6;

/// Reason flag bitmask carried in `EmlsrLinkDecision::RecommendReroute`.
pub const EMLSR_REASON_TX_STALL: u8 = 1 << 0;
pub const EMLSR_REASON_BA_STALL: u8 = 1 << 1;
pub const EMLSR_REASON_INFLIGHT_HIGH: u8 = 1 << 2;
pub const EMLSR_REASON_FASTTAB_PRESSURE: u8 = 1 << 3;
pub const EMLSR_REASON_THERMAL_PAUSED: u8 = 1 << 4;

// Field offsets within 32-byte `struct w3_emlsr_entry`
pub const EM_OFF_HOST_CTL: u32 = 0x00;
pub const EM_OFF_HOST_META: u32 = 0x04;
pub const EM_OFF_HOST_BA_EPOCH: u32 = 0x08;
pub const EM_OFF_HOST_BA_STATE: u32 = 0x0C;
pub const EM_OFF_FW_SENT: u32 = 0x10;
pub const EM_OFF_FW_DONE: u32 = 0x14;
pub const EM_OFF_FW_STATE: u32 = 0x18;
pub const EM_OFF_FW_PROGRESS: u32 = 0x1C;

const _: () = {
    assert!((EMLSR_SLOTS as u32) * EMLSR_SLOT_SIZE == 0x2000);
    assert!(EMLSR_TABLE_BASE + (EMLSR_SLOTS as u32) * EMLSR_SLOT_SIZE == WCID_SLOT_BASE);
    assert!(WCID_SLOT_BASE + (EMLSR_WCID_COUNT as u32) == regs::FASTTAB_BASE);
    // CANON-078 slot ledger compile-time orthogonality proofs (slot 23 < 32, != 30, disjoint from Wi-Fi mutexes).
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID < npu_hal_iface::HW_MUTEX_COUNT);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != EMLSR_FORBIDDEN_MUTEX_ID);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::TX_TOKEN_ALLOC);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::TX_TOKEN_FREE);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::EAGLE_TXQ);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::RX_BUFID_ALLOC);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::RX_BUFID_FREE);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::MSDU_PG_BITMAP);
    assert!(EMLSR_SCORE_RECOVER_THRESHOLD < EMLSR_SCORE_SWITCH_THRESHOLD);
    assert!(EMLSR_SCORE_SWITCH_THRESHOLD <= 100);
    assert!(EMLSR_SWITCH_MIN_DWELL_TICKS == 6);
};

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct EmlsrStats {
    pub active_entries: u32,
    pub tx_stalls: u32,
    pub ba_stalls: u32,
    pub events_emitted: u32,
    pub clears_emitted: u32,
    pub race_skips: u32,
}

/// Zero-Buffer-SRAM-overhead eMLSR stall detector driven by Hart 0's 50 ms W3 tick.
/// Holds per-slot `prev_done` and `ba_seen` baselines in DRAM `.dram_bss` so the shared
/// 32-bit `fw_done` ABI counter is never mutated or corrupted.
pub struct EmlsrMonitor {
    pub stats: EmlsrStats,
    prev_done: [u16; EMLSR_SLOTS],
    ba_seen: [u16; EMLSR_SLOTS],
}

impl EmlsrMonitor {
    pub const fn new() -> Self {
        Self {
            stats: EmlsrStats {
                active_entries: 0,
                tx_stalls: 0,
                ba_stalls: 0,
                events_emitted: 0,
                clears_emitted: 0,
                race_skips: 0,
            },
            prev_done: [0; EMLSR_SLOTS],
            ba_seen: [0; EMLSR_SLOTS],
        }
    }

    /// Initialize eMLSR DRAM table (`EMLSR_TABLE_BASE`, 8 KiB) to zero and `WCID_SLOT_BASE`
    /// (1 KiB) to `0xFF` (unmapped), matching `ClankerNPU/npu_w3.c::w3_init`.
    pub fn init<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        let mut off = 0u32;
        let table_bytes = (EMLSR_SLOTS as u32) * EMLSR_SLOT_SIZE;
        while off < table_bytes {
            hal.write32(EMLSR_TABLE_BASE + off, 0);
            off += 4;
        }
        let mut woff = 0u32;
        while woff < (EMLSR_WCID_COUNT as u32) {
            hal.write32(WCID_SLOT_BASE + woff, 0xFFFF_FFFF);
            woff += 4;
        }
        self.prev_done = [0; EMLSR_SLOTS];
        self.ba_seen = [0; EMLSR_SLOTS];
        hal.fence_rw();
    }

    /// Check whether `wcid` (0..1023) is currently paused in `.sram_priv` pause bitmap.
    #[inline]
    pub fn is_paused<M: MmioOps>(mmio: &M, wcid: u32) -> bool {
        if (wcid as usize) >= EMLSR_WCID_COUNT {
            return false;
        }
        let word = mmio.read32(regs::W3_BASE + W3_PAUSE_MASK_OFF + ((wcid >> 5) << 2));
        (word & (1u32 << (wcid & 31))) != 0
    }

    #[inline]
    fn set_pause_bit<M: MmioOps>(mmio: &M, wcid: u32, paused: bool) {
        let addr = regs::W3_BASE + W3_PAUSE_MASK_OFF + ((wcid >> 5) << 2);
        let bit = 1u32 << (wcid & 31);
        let cur = mmio.read32(addr);
        let next = if paused { cur | bit } else { cur & !bit };
        if next != cur {
            mmio.write32(addr, next);
        }
    }

    /// Scan all active WCIDs in `w3_sh.active_mask[32]` against `EMLSR_TABLE_BASE`.
    /// `sent` and `done` counters are read from `fw_sent`/`fw_done` updated by the Wi-Fi datapath.
    pub fn scan_tick<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        w3: &mut W3Supervisor,
    ) -> u32 {
        let tick = w3.wd_beat & 0xFFFF;
        let mut active = 0u32;
        let mut emitted = 0u32;

        let mut wi = 0u32;
        while wi < 32 {
            let mut m = hal.read32(regs::W3_BASE + W3_ACTIVE_MASK_OFF + (wi << 2));
            while m != 0 {
                let bit = m.trailing_zeros();
                m &= m - 1;
                let wcid = (wi << 5) + bit;
                let slot = hal.read8(WCID_SLOT_BASE + wcid) as usize;
                if slot == WCID_SLOT_INVALID || slot >= EMLSR_SLOTS {
                    Self::set_pause_bit(hal, wcid, false);
                    continue;
                }
                let entry_base = EMLSR_TABLE_BASE + (slot as u32) * EMLSR_SLOT_SIZE;
                let ctl = hal.read32(entry_base + EM_OFF_HOST_CTL);

                if (ctl & W3_EM_ARMED) == 0 {
                    if hal.read32(entry_base + EM_OFF_FW_STATE) != 0
                        || hal.read32(entry_base + EM_OFF_FW_PROGRESS) != 0
                    {
                        hal.write32(entry_base + EM_OFF_FW_SENT, 0);
                        hal.write32(entry_base + EM_OFF_FW_DONE, 0);
                        hal.write32(entry_base + EM_OFF_FW_STATE, 0);
                        hal.write32(entry_base + EM_OFF_FW_PROGRESS, 0);
                        hal.fence_rw();
                    }
                    self.prev_done[slot] = 0;
                    self.ba_seen[slot] = 0;
                    Self::set_pause_bit(hal, wcid, false);
                    continue;
                }

                active = active.saturating_add(1);
                let ba_epoch = hal.read32(entry_base + EM_OFF_HOST_BA_EPOCH);
                let ba_state = hal.read32(entry_base + EM_OFF_HOST_BA_STATE);
                let old_fw = hal.read32(entry_base + EM_OFF_FW_STATE);
                let old_flags = old_fw & 0xFF;

                // Inactive or non-eMLSR link: clear throttle if previously set
                if (ctl & W3_EM_EMLSR) == 0 || (ctl & W3_EM_ACTIVE) == 0 {
                    if (old_flags & W3_EMF_THROTTLED) != 0 {
                        w3.enqueue_event(hal, W3_EVT_CLEAR, wcid, W3_EF_CLEAR);
                        self.stats.clears_emitted = self.stats.clears_emitted.wrapping_add(1);
                        emitted = emitted.wrapping_add(1);
                    }
                    let next_fw = if (ctl & W3_EM_NO_BA_OBSERVER) != 0 {
                        W3_EMF_NO_BA_OBSERVER
                    } else {
                        0
                    };
                    hal.write32(entry_base + EM_OFF_FW_SENT, 0);
                    hal.write32(entry_base + EM_OFF_FW_DONE, 0);
                    hal.write32(entry_base + EM_OFF_FW_STATE, next_fw);
                    hal.write32(entry_base + EM_OFF_FW_PROGRESS, 0);
                    self.prev_done[slot] = 0;
                    self.ba_seen[slot] = 0;
                    hal.fence_rw();
                    Self::set_pause_bit(hal, wcid, false);
                    continue;
                }

                // Expected pause (e.g. host-planned eMLSR switch): clear throttle without fault
                if (ctl & W3_EM_EXPECT_PAUSE) != 0 {
                    if (old_flags & W3_EMF_THROTTLED) != 0 {
                        w3.enqueue_event(hal, W3_EVT_CLEAR, wcid, W3_EF_CLEAR);
                        self.stats.clears_emitted = self.stats.clears_emitted.wrapping_add(1);
                        emitted = emitted.wrapping_add(1);
                    }
                    let next_fw = if (ctl & W3_EM_NO_BA_OBSERVER) != 0 {
                        W3_EMF_NO_BA_OBSERVER
                    } else {
                        0
                    };
                    hal.write32(entry_base + EM_OFF_FW_SENT, 0);
                    hal.write32(entry_base + EM_OFF_FW_DONE, 0);
                    hal.write32(entry_base + EM_OFF_FW_STATE, next_fw);
                    hal.write32(
                        entry_base + EM_OFF_FW_PROGRESS,
                        tick | ((ba_epoch & 0xFFFF) << 16),
                    );
                    self.prev_done[slot] = 0;
                    self.ba_seen[slot] = (ba_epoch & 0xFFFF) as u16;
                    hal.fence_rw();
                    Self::set_pause_bit(hal, wcid, false);
                    continue;
                }

                // Read raw 32-bit TX counters (compare low 16 bits against monitor-owned baseline).
                let sent = hal.read32(entry_base + EM_OFF_FW_SENT) & 0xFFFF;
                let done = hal.read32(entry_base + EM_OFF_FW_DONE) & 0xFFFF;
                let prev_done = self.prev_done[slot] as u32;
                let inflight = sent.wrapping_sub(done) & 0xFFFF;
                let tx_progress = done != prev_done;

                let ba_now = ba_epoch & 0xFFFF;
                let mut ba_seen = self.ba_seen[slot] as u32;
                let ba_progress = ba_now != ba_seen;

                let mut flags = old_flags & !(W3_EMF_TX_STALL | W3_EMF_BA_STALL);
                let mut reason = (old_fw >> 8) & 0xFF;
                let mut tx_ticks = (old_fw >> 16) & 0xFF;
                let mut ba_ticks = (old_fw >> 24) & 0xFF;

                if tx_progress {
                    tx_ticks = 0;
                }
                if ba_progress {
                    ba_ticks = 0;
                    ba_seen = ba_now;
                }

                if inflight >= W3_P1_MIN_INFLIGHT && !tx_progress {
                    if tx_ticks < 0xFF {
                        tx_ticks += 1;
                    }
                    if tx_ticks >= W3_P1_TX_STALL_TICKS {
                        flags |= W3_EMF_TX_STALL;
                        reason = W3_EMR_TX_DONE_NO_PROGRESS;
                    }
                } else if inflight < W3_P1_MIN_INFLIGHT {
                    tx_ticks = 0;
                }

                if (ctl & W3_EM_NO_BA_OBSERVER) == 0
                    && (ctl & W3_EM_PENDING) != 0
                    && (ba_state >> 16) >= W3_P1_BA_MIN_WIN
                    && !ba_progress
                {
                    if ba_ticks < 0xFF {
                        ba_ticks += 1;
                    }
                    if ba_ticks >= W3_P1_BA_STALL_TICKS {
                        flags |= W3_EMF_BA_STALL;
                        reason = W3_EMR_BA_WINDOW_NO_PROGRESS;
                    }
                } else if (ctl & W3_EM_PENDING) == 0
                    || (ctl & W3_EM_NO_BA_OBSERVER) != 0
                    || (ba_state >> 16) < W3_P1_BA_MIN_WIN
                {
                    ba_ticks = 0;
                }

                if (ctl & W3_EM_NO_BA_OBSERVER) != 0 {
                    flags |= W3_EMF_NO_BA_OBSERVER;
                } else {
                    flags &= !W3_EMF_NO_BA_OBSERVER;
                }

                // Race-free double-read of host_ctl (matches ClankerNPU/npu_w3.c:849)
                let ctl2 = hal.read32(entry_base + EM_OFF_HOST_CTL);
                if ctl != ctl2 {
                    self.stats.race_skips = self.stats.race_skips.wrapping_add(1);
                    continue;
                }

                let old_stall = old_flags & (W3_EMF_TX_STALL | W3_EMF_BA_STALL);
                let new_stall = flags & (W3_EMF_TX_STALL | W3_EMF_BA_STALL);

                if new_stall != 0 {
                    if (flags & W3_EMF_THROTTLED) == 0 || new_stall != old_stall {
                        flags |= W3_EMF_THROTTLED | W3_EMF_STALL_NOTIFIED;
                        Self::set_pause_bit(hal, wcid, true);
                        let mut evf = W3_EF_THROTTLED;
                        if (flags & W3_EMF_TX_STALL) != 0 {
                            evf |= W3_EF_TX_STALL;
                            if (old_stall & W3_EMF_TX_STALL) == 0 {
                                self.stats.tx_stalls = self.stats.tx_stalls.wrapping_add(1);
                            }
                        }
                        if (flags & W3_EMF_BA_STALL) != 0 {
                            evf |= W3_EF_BA_STALL;
                            if (old_stall & W3_EMF_BA_STALL) == 0 {
                                self.stats.ba_stalls = self.stats.ba_stalls.wrapping_add(1);
                            }
                        }
                        if (ctl & W3_EM_REQUEST_REROUTE) != 0 {
                            evf |= W3_EF_REROUTE_REQ;
                        }
                        if (flags & W3_EMF_NO_BA_OBSERVER) != 0 {
                            evf |= W3_EF_NO_BA_OBSERVER;
                        }
                        w3.enqueue_event(hal, W3_EVT_EMLSR, wcid, evf);
                        self.stats.events_emitted = self.stats.events_emitted.wrapping_add(1);
                        emitted = emitted.wrapping_add(1);
                    }
                } else if (flags & W3_EMF_THROTTLED) != 0 {
                    // Recovered from stall
                    flags &= !(W3_EMF_THROTTLED | W3_EMF_STALL_NOTIFIED);
                    reason = W3_EMR_RECOVERED;
                    Self::set_pause_bit(hal, wcid, false);
                    w3.enqueue_event(hal, W3_EVT_CLEAR, wcid, W3_EF_CLEAR);
                    self.stats.clears_emitted = self.stats.clears_emitted.wrapping_add(1);
                    emitted = emitted.wrapping_add(1);
                }

                let packed_fw = (flags & 0xFF)
                    | ((reason & 0xFF) << 8)
                    | ((tx_ticks & 0xFF) << 16)
                    | ((ba_ticks & 0xFF) << 24);
                self.prev_done[slot] = done as u16;
                self.ba_seen[slot] = ba_seen as u16;
                hal.write32(entry_base + EM_OFF_FW_STATE, packed_fw);
                hal.write32(entry_base + EM_OFF_FW_PROGRESS, tick | (ba_seen << 16));
                hal.fence_rw();
            }
            wi += 1;
        }

        self.stats.active_entries = active;
        emitted
    }
}

/// Inputs for pure-safe fixed-point EMLSR/MLO link switch scoring (`W3-26` / `CANON-078`).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct EmlsrScoreInput {
    pub wcid: u16,
    pub host_ctl: u32,
    pub tx_stalled: bool,
    pub ba_stalled: bool,
    pub inflight: u16,
    /// Bounded `0..=100` congestion pressure from `FastTabPressureSnapshot::pressure_score`.
    pub fasttab_pressure: u8,
    /// Whether `ThermalFeedforwardGuard` is currently in `PausedNonCritical`.
    pub thermal_paused: bool,
}

/// Advisory EMLSR/MLO link decision emitted to Host (`MT7996E` control plane retains sovereignty).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum EmlsrLinkDecision {
    Hold,
    RecommendReroute { score: u8, reason_flags: u8 },
    ClearReroute { score: u8 },
}

/// Division-free fixed-point EMLSR link switch score (`0..=100`).
///
/// Returns `0` immediately when the link is not armed/eMLSR/active or when Host has set
/// `W3_EM_EXPECT_PAUSE`. Otherwise sums saturating weights:
/// - `tx_stalled`: `+45`
/// - `ba_stalled`: `+35`
/// - `inflight >= 16`: `+10` (else `>= 4`: `+5`)
/// - `fasttab_pressure.min(100) >> 2`: `+0..=25`
/// - `thermal_paused`: `+10`
/// Clamped strictly to `0..=100`.
#[inline]
pub const fn compute_emlsr_switch_score(input: &EmlsrScoreInput) -> u8 {
    let required = W3_EM_ARMED | W3_EM_EMLSR | W3_EM_ACTIVE;
    if (input.host_ctl & required) != required || (input.host_ctl & W3_EM_EXPECT_PAUSE) != 0 {
        return 0;
    }
    let mut score: u16 = 0;
    if input.tx_stalled {
        score += 45;
    }
    if input.ba_stalled {
        score += 35;
    }
    if input.inflight >= 16 {
        score += 10;
    } else if input.inflight >= 4 {
        score += 5;
    }
    let clamped_pressure = if input.fasttab_pressure > 100 {
        100
    } else {
        input.fasttab_pressure
    };
    score += (clamped_pressure >> 2) as u16;
    if input.thermal_paused {
        score += 10;
    }
    if score > 100 {
        100
    } else {
        score as u8
    }
}

#[inline]
const fn compute_emlsr_reason_flags(input: &EmlsrScoreInput) -> u8 {
    let mut flags = 0u8;
    if input.tx_stalled {
        flags |= EMLSR_REASON_TX_STALL;
    }
    if input.ba_stalled {
        flags |= EMLSR_REASON_BA_STALL;
    }
    if input.inflight >= 4 {
        flags |= EMLSR_REASON_INFLIGHT_HIGH;
    }
    if input.fasttab_pressure >= 4 {
        flags |= EMLSR_REASON_FASTTAB_PRESSURE;
    }
    if input.thermal_paused {
        flags |= EMLSR_REASON_THERMAL_PAUSED;
    }
    flags
}

/// Per-slot score & hysteresis state with lockless `seq_gen` double-read generation counter.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct EmlsrSlotScore {
    /// Even = consistent snapshot; odd = single-writer update in progress.
    pub seq_gen: u32,
    pub wcid: u16,
    pub last_score: u8,
    pub reason_flags: u8,
    pub reroute_recommended: bool,
    pub dwell_ticks: u8,
}

impl EmlsrSlotScore {
    pub const EMPTY: Self = Self {
        seq_gen: 0,
        wcid: u16::MAX,
        last_score: 0,
        reason_flags: 0,
        reroute_recommended: false,
        dwell_ticks: EMLSR_SWITCH_MIN_DWELL_TICKS,
    };
}

/// Lockless single-writer + `seq_gen` double-read EMLSR/MLO intelligent link-switch scorer.
///
/// Zero `HW_MUTEX` calls (strictly compliant with Gate 6a `audit_hart067_no_hw_mutex` and
/// AN7581 2-bit port aliasing erratum). Emits advisory `RecommendReroute` ONLY when Host
/// explicitly arms `W3_EM_REQUEST_REROUTE`.
pub struct EmlsrLinkScorer {
    slots: [EmlsrSlotScore; EMLSR_SLOTS],
}

impl EmlsrLinkScorer {
    pub const fn new() -> Self {
        Self {
            slots: [EmlsrSlotScore::EMPTY; EMLSR_SLOTS],
        }
    }

    /// Evaluate one eMLSR slot and update its lockless score state machine.
    ///
    /// Out-of-bounds `slot >= EMLSR_SLOTS` or `wcid >= EMLSR_WCID_COUNT` fails safe with `Hold`.
    pub fn evaluate_slot(&mut self, slot: usize, input: &EmlsrScoreInput) -> EmlsrLinkDecision {
        if (input.wcid as usize) >= EMLSR_WCID_COUNT {
            return EmlsrLinkDecision::Hold;
        }
        let Some(entry) = self.slots.get_mut(slot) else {
            return EmlsrLinkDecision::Hold;
        };

        let score = compute_emlsr_switch_score(input);
        let reason_flags = if score > 0 {
            compute_emlsr_reason_flags(input)
        } else {
            0
        };
        let host_allows_reroute = (input.host_ctl & W3_EM_REQUEST_REROUTE) != 0;

        // Seqlock begin: advance to next odd generation with RV32I Release fence (0 RV32A, 0 unsafe).
        let gen_odd = entry.seq_gen.wrapping_add(1) | 1;
        entry.seq_gen = gen_odd;
        core::sync::atomic::fence(core::sync::atomic::Ordering::Release);

        if entry.wcid != input.wcid {
            entry.wcid = input.wcid;
            entry.reroute_recommended = false;
            entry.dwell_ticks = EMLSR_SWITCH_MIN_DWELL_TICKS;
        }

        let next_dwell = entry.dwell_ticks.saturating_add(1);
        let decision = if !entry.reroute_recommended {
            if host_allows_reroute
                && score >= EMLSR_SCORE_SWITCH_THRESHOLD
                && next_dwell >= EMLSR_SWITCH_MIN_DWELL_TICKS
            {
                entry.reroute_recommended = true;
                entry.dwell_ticks = 0;
                EmlsrLinkDecision::RecommendReroute {
                    score,
                    reason_flags,
                }
            } else {
                entry.dwell_ticks = next_dwell;
                EmlsrLinkDecision::Hold
            }
        } else if !host_allows_reroute
            || (score <= EMLSR_SCORE_RECOVER_THRESHOLD
                && next_dwell >= EMLSR_SWITCH_MIN_DWELL_TICKS)
        {
            entry.reroute_recommended = false;
            entry.dwell_ticks = 0;
            EmlsrLinkDecision::ClearReroute { score }
        } else {
            entry.dwell_ticks = next_dwell;
            EmlsrLinkDecision::Hold
        };

        entry.last_score = score;
        entry.reason_flags = reason_flags;
        // Seqlock end: Release fence before committing non-zero even generation.
        core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
        let raw_even = gen_odd.wrapping_add(1);
        entry.seq_gen = if raw_even == 0 { 2 } else { raw_even };

        decision
    }

    /// Lockless double-read consistency snapshot for `slot` with RV32I Acquire fences.
    /// Returns `None` if `slot` is out of range or a concurrent write is observed (odd/changed `seq_gen`).
    #[inline]
    pub fn read_slot_snapshot(&self, slot: usize) -> Option<EmlsrSlotScore> {
        let entry = self.slots.get(slot)?;
        let g1 = entry.seq_gen;
        if (g1 & 1) != 0 {
            return None;
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
        let snap = *entry;
        core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
        let g2 = entry.seq_gen;
        if g1 != g2 {
            return None;
        }
        Some(snap)
    }

    /// Reset a single slot's scoring state while monotonically advancing `seq_gen` to a non-zero even value.
    pub fn reset_slot(&mut self, slot: usize) {
        if let Some(entry) = self.slots.get_mut(slot) {
            let gen_odd = entry.seq_gen.wrapping_add(1) | 1;
            entry.seq_gen = gen_odd;
            core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
            entry.wcid = u16::MAX;
            entry.last_score = 0;
            entry.reason_flags = 0;
            entry.reroute_recommended = false;
            entry.dwell_ticks = EMLSR_SWITCH_MIN_DWELL_TICKS;
            core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
            let raw_even = gen_odd.wrapping_add(1);
            entry.seq_gen = if raw_even == 0 { 2 } else { raw_even };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed_ctl(request_reroute: bool) -> u32 {
        let base = W3_EM_ARMED | W3_EM_EMLSR | W3_EM_ACTIVE;
        if request_reroute {
            base | W3_EM_REQUEST_REROUTE
        } else {
            base
        }
    }

    #[test]
    fn canon078_mutex_ledger_and_score_bounds() {
        assert_eq!(EMLSR_SCORE_LOCK_MUTEX_ID, 23);
        assert_ne!(EMLSR_SCORE_LOCK_MUTEX_ID, EMLSR_FORBIDDEN_MUTEX_ID);
        assert!(EMLSR_SCORE_LOCK_MUTEX_ID < npu_hal_iface::HW_MUTEX_COUNT);

        // Inactive / non-eMLSR / expect-pause -> strictly 0.
        for bad_ctl in [
            0u32,
            W3_EM_ARMED | W3_EM_EMLSR,
            W3_EM_ARMED | W3_EM_ACTIVE,
            W3_EM_EMLSR | W3_EM_ACTIVE,
            armed_ctl(true) | W3_EM_EXPECT_PAUSE,
        ] {
            let inp = EmlsrScoreInput {
                wcid: 7,
                host_ctl: bad_ctl,
                tx_stalled: true,
                ba_stalled: true,
                inflight: 64,
                fasttab_pressure: 100,
                thermal_paused: true,
            };
            assert_eq!(compute_emlsr_switch_score(&inp), 0);
        }

        // Full pressure clamps strictly to 100 (even if fasttab_pressure > 100).
        let max_inp = EmlsrScoreInput {
            wcid: 7,
            host_ctl: armed_ctl(true),
            tx_stalled: true,
            ba_stalled: true,
            inflight: 32,
            fasttab_pressure: 255,
            thermal_paused: true,
        };
        assert_eq!(compute_emlsr_switch_score(&max_inp), 100);

        // Exact additive weights: tx(45) + inflight>=4(5) + pressure(60>>2=15) = 65.
        let exact_thresh = EmlsrScoreInput {
            wcid: 7,
            host_ctl: armed_ctl(true),
            tx_stalled: true,
            ba_stalled: false,
            inflight: 4,
            fasttab_pressure: 60,
            thermal_paused: false,
        };
        assert_eq!(compute_emlsr_switch_score(&exact_thresh), 65);
    }

    #[test]
    fn scorer_hysteresis_dwell_host_sovereignty_and_oob_failsafe() {
        let mut scorer = EmlsrLinkScorer::new();

        // Out-of-bounds slot and WCID fail-safe with Hold.
        let oob_wcid = EmlsrScoreInput {
            wcid: EMLSR_WCID_COUNT as u16,
            host_ctl: armed_ctl(true),
            tx_stalled: true,
            ba_stalled: true,
            inflight: 32,
            fasttab_pressure: 100,
            thermal_paused: true,
        };
        assert_eq!(scorer.evaluate_slot(0, &oob_wcid), EmlsrLinkDecision::Hold);
        assert_eq!(
            scorer.evaluate_slot(EMLSR_SLOTS, &EmlsrScoreInput { wcid: 1, ..oob_wcid }),
            EmlsrLinkDecision::Hold
        );
        assert!(scorer.read_slot_snapshot(EMLSR_SLOTS).is_none());

        // Host has NOT set W3_EM_REQUEST_REROUTE -> must NEVER emit RecommendReroute.
        let high_no_req = EmlsrScoreInput {
            wcid: 42,
            host_ctl: armed_ctl(false),
            tx_stalled: true,
            ba_stalled: true,
            inflight: 20,
            fasttab_pressure: 80,
            thermal_paused: true,
        };
        assert_eq!(scorer.evaluate_slot(3, &high_no_req), EmlsrLinkDecision::Hold);
        let snap0 = scorer.read_slot_snapshot(3).expect("even seq_gen snapshot");
        assert_eq!(snap0.seq_gen & 1, 0);
        assert!(!snap0.reroute_recommended);

        // Host sets W3_EM_REQUEST_REROUTE -> triggers RecommendReroute immediately (dwell satisfied).
        let high_req = EmlsrScoreInput {
            host_ctl: armed_ctl(true),
            ..high_no_req
        };
        match scorer.evaluate_slot(3, &high_req) {
            EmlsrLinkDecision::RecommendReroute { score, reason_flags } => {
                assert_eq!(score, 100);
                assert_ne!(reason_flags & EMLSR_REASON_TX_STALL, 0);
                assert_ne!(reason_flags & EMLSR_REASON_BA_STALL, 0);
                assert_ne!(reason_flags & EMLSR_REASON_FASTTAB_PRESSURE, 0);
                assert_ne!(reason_flags & EMLSR_REASON_THERMAL_PAUSED, 0);
            }
            other => panic!("expected RecommendReroute, got {:?}", other),
        }

        // Cool-down dwell: even if score drops to 0, holds for ticks 1..5 (250 ms) and clears on tick 6 (300 ms).
        let calm = EmlsrScoreInput {
            wcid: 42,
            host_ctl: armed_ctl(true),
            tx_stalled: false,
            ba_stalled: false,
            inflight: 0,
            fasttab_pressure: 0,
            thermal_paused: false,
        };
        for _ in 1..EMLSR_SWITCH_MIN_DWELL_TICKS {
            assert_eq!(scorer.evaluate_slot(3, &calm), EmlsrLinkDecision::Hold);
        }
        assert_eq!(
            scorer.evaluate_slot(3, &calm),
            EmlsrLinkDecision::ClearReroute { score: 0 }
        );

        // Anti-ping-pong: immediate spike back to 100 holds for ticks 1..5 and re-recommends on tick 6 (300 ms).
        for _ in 1..EMLSR_SWITCH_MIN_DWELL_TICKS {
            assert_eq!(scorer.evaluate_slot(3, &high_req), EmlsrLinkDecision::Hold);
        }
        assert!(matches!(
            scorer.evaluate_slot(3, &high_req),
            EmlsrLinkDecision::RecommendReroute { score: 100, .. }
        ));

        // Hysteresis deadband (score = 50 in 36..64) holds even after dwell expires.
        let mid_band = EmlsrScoreInput {
            wcid: 42,
            host_ctl: armed_ctl(true),
            tx_stalled: true, // +45
            ba_stalled: false,
            inflight: 4, // +5 -> 50
            fasttab_pressure: 0,
            thermal_paused: false,
        };
        for _ in 0..(EMLSR_SWITCH_MIN_DWELL_TICKS + 2) {
            assert_eq!(scorer.evaluate_slot(3, &mid_band), EmlsrLinkDecision::Hold);
        }

        // Reset preserves monotonic even seq_gen and clears recommendation state.
        let gen_before = scorer.read_slot_snapshot(3).unwrap().seq_gen;
        scorer.reset_slot(3);
        let after_reset = scorer.read_slot_snapshot(3).unwrap();
        assert_eq!(after_reset.seq_gen & 1, 0);
        assert!(after_reset.seq_gen > gen_before);
        assert!(!after_reset.reroute_recommended);
    }

    #[test]
    fn closed_loop_fasttab_pressure_plus_thermal_ff_drives_emlsr_reroute() {
        // End-to-end contract loop: FastTable pressure_score (e.g. 60 -> +15) + ThermalFeedforwardGuard
        // pause (+10) + TX stall (+45) = 70 >= 65 -> RecommendReroute; when FastTable pressure and
        // thermal pause clear and TX recovers -> ClearReroute after 300ms dwell.
        let mut scorer = EmlsrLinkScorer::new();
        let combined = EmlsrScoreInput {
            wcid: 19,
            host_ctl: armed_ctl(true),
            tx_stalled: true,       // +45
            ba_stalled: false,      // +0
            inflight: 0,            // +0
            fasttab_pressure: 60,   // +15
            thermal_paused: true,   // +10 -> total 70
        };
        assert_eq!(
            scorer.evaluate_slot(5, &combined),
            EmlsrLinkDecision::RecommendReroute {
                score: 70,
                reason_flags: EMLSR_REASON_TX_STALL
                    | EMLSR_REASON_FASTTAB_PRESSURE
                    | EMLSR_REASON_THERMAL_PAUSED,
            }
        );

        let recovered = EmlsrScoreInput {
            wcid: 19,
            host_ctl: armed_ctl(true),
            tx_stalled: false,
            ba_stalled: false,
            inflight: 2,
            fasttab_pressure: 12, // +3 -> total 3 <= 35
            thermal_paused: false,
        };
        for _ in 1..EMLSR_SWITCH_MIN_DWELL_TICKS {
            assert_eq!(scorer.evaluate_slot(5, &recovered), EmlsrLinkDecision::Hold);
        }
        assert_eq!(
            scorer.evaluate_slot(5, &recovered),
            EmlsrLinkDecision::ClearReroute { score: 3 }
        );
    }
}
