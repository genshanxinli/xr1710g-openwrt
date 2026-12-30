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

/// Planned `CANON-078` slot ledger reservation for EMLSR link scoring (`24`, strictly
/// disjoint from all active Wi-Fi/MBOX mutexes, GDMA ch4 `[16, 20, 21, 22, 23]`, and banned slot `30`).
///
/// **AN7581 `HW_MUTEX` 2-bit Port Aliasing Erratum & Gate 6a (`audit_hart067_no_hw_mutex`)**:
/// AN7581 hardware mutexes expose only 2-bit client ports (`hart & 3`): Hart 0<->4 (Port 0),
/// Hart 6<->2 (Port 2), and Hart 7<->3 (Port 3) alias on the bus, so concurrent acquisition
/// can latch the SoC bus. Therefore, runtime cross-hart reads/writes of `EmlsrLinkScorer`
/// MUST NOT invoke physical `HW_MUTEX` from Hart 0/6/7; instead, they use a lockless
/// single-writer + `AtomicU32` `seq_gen` double-read seqlock (0 `RV32A`, 0 `unsafe`).
pub const EMLSR_SCORE_LOCK_MUTEX_ID: u8 = 24;
/// Permanently forbidden `HW_MUTEX` slot (slot 30, aliased with Hart 0/4 Q8 notify erratum).
pub const EMLSR_FORBIDDEN_MUTEX_ID: u8 = 30;
/// GDMA ch4 reserved hardware mutex slots (`W3-m6` disjointness check).
pub const HW_MUTEX_GDMA_CH4_SLOTS: [u8; 5] = [16, 20, 21, 22, 23];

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
    // CANON-078 / W3-m6 slot ledger compile-time orthogonality proofs:
    // slot 24 < 32, != 30, disjoint from all active slots & GDMA ch4 [16, 20, 21, 22, 23].
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID == 24);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID < npu_hal_iface::HW_MUTEX_COUNT);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != EMLSR_FORBIDDEN_MUTEX_ID);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::TX_TOKEN_ALLOC);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::TX_TOKEN_FREE);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::EAGLE_TXQ);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::RX_BUFID_ALLOC);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::RX_BUFID_FREE);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != npu_hal_iface::hw_mutex_id::MSDU_PG_BITMAP);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != 17); // BRIDGE_INIT_MUTEX_ID (cross-crate locked in npu-firmware/main.rs)
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != 18); // SRAM_BUF_MUTEX_ID (cross-crate locked in npu-firmware/main.rs)
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != HW_MUTEX_GDMA_CH4_SLOTS[0]);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != HW_MUTEX_GDMA_CH4_SLOTS[1]);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != HW_MUTEX_GDMA_CH4_SLOTS[2]);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != HW_MUTEX_GDMA_CH4_SLOTS[3]);
    assert!(EMLSR_SCORE_LOCK_MUTEX_ID != HW_MUTEX_GDMA_CH4_SLOTS[4]);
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

    /// O(1) lookup of an active eMLSR slot from `.sram_hot::emlsr_hot_idx` (`W3-M3`).
    #[inline(always)]
    pub const fn lookup_hot_slot(hot_idx: &[u16; 256], wcid: u16) -> Option<usize> {
        let w = wcid as usize;
        if w >= 256 {
            return None;
        }
        let s = hot_idx[w] as usize;
        if s < EMLSR_SLOTS {
            Some(s)
        } else {
            None
        }
    }

    /// Build an `EmlsrScoreInput` snapshot for a mapped `(slot, wcid)` from `EMLSR_TABLE_BASE`.
    #[inline]
    pub fn read_score_input<M: MmioOps>(
        &self,
        mmio: &M,
        slot: usize,
        wcid: u16,
        fasttab_pressure: u8,
        thermal_paused: bool,
    ) -> EmlsrScoreInput {
        let entry_base = EMLSR_TABLE_BASE + (slot as u32) * EMLSR_SLOT_SIZE;
        let host_ctl = mmio.read32(entry_base + EM_OFF_HOST_CTL);
        let fw_state = mmio.read32(entry_base + EM_OFF_FW_STATE);
        let sent = mmio.read32(entry_base + EM_OFF_FW_SENT) & 0xFFFF;
        let done = mmio.read32(entry_base + EM_OFF_FW_DONE) & 0xFFFF;
        let inflight = sent.wrapping_sub(done) & 0xFFFF;
        EmlsrScoreInput {
            wcid,
            host_ctl,
            tx_stalled: (fw_state & W3_EMF_TX_STALL) != 0,
            ba_stalled: (fw_state & W3_EMF_BA_STALL) != 0,
            inflight: inflight as u16,
            fasttab_pressure,
            thermal_paused,
        }
    }

    /// Scan all active WCIDs in `w3_sh.active_mask[32]` against `EMLSR_TABLE_BASE`.
    /// `sent` and `done` counters are read from `fw_sent`/`fw_done` updated by the Wi-Fi datapath.
    pub fn scan_tick<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        w3: &mut W3Supervisor,
    ) -> u32 {
        self.scan_tick_inner(hal, w3, None)
    }

    /// Scan all active WCIDs and keep `.sram_hot::emlsr_hot_idx[256]` synchronized (`W3-M3`).
    pub fn scan_tick_with_hot_idx<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        w3: &mut W3Supervisor,
        hot_idx: &mut [u16; 256],
    ) -> u32 {
        self.scan_tick_inner(hal, w3, Some(hot_idx))
    }

    fn scan_tick_inner<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        w3: &mut W3Supervisor,
        mut hot_idx: Option<&mut [u16; 256]>,
    ) -> u32 {
        let tick = w3.wd_beat & 0xFFFF;
        let mut active = 0u32;
        let mut emitted = 0u32;

        let mut wi = 0u32;
        while wi < 32 {
            let m_orig = hal.read32(regs::W3_BASE + W3_ACTIVE_MASK_OFF + (wi << 2));
            // W3-M3: clear stale `.sram_hot::emlsr_hot_idx[256]` entries for any WCID
            // whose `active_mask` bit was cleared by the host (prevents stale slot aliasing).
            if wi < 8 {
                if let Some(ref mut idx) = hot_idx {
                    let mut inactive = !m_orig;
                    while inactive != 0 {
                        let bit = inactive.trailing_zeros();
                        inactive &= inactive - 1;
                        let wcid = ((wi << 5) + bit) as usize;
                        if idx[wcid] != 0xFFFF {
                            idx[wcid] = 0xFFFF;
                        }
                    }
                }
            }
            let mut m = m_orig;
            while m != 0 {
                let bit = m.trailing_zeros();
                m &= m - 1;
                let wcid = (wi << 5) + bit;
                let slot = hal.read8(WCID_SLOT_BASE + wcid) as usize;
                if slot == WCID_SLOT_INVALID || slot >= EMLSR_SLOTS {
                    if let Some(ref mut idx) = hot_idx {
                        if let Some(cell) = idx.get_mut(wcid as usize) {
                            *cell = 0xFFFF;
                        }
                    }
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
                    if let Some(ref mut idx) = hot_idx {
                        if let Some(cell) = idx.get_mut(wcid as usize) {
                            *cell = 0xFFFF;
                        }
                    }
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
                    if let Some(ref mut idx) = hot_idx {
                        if let Some(cell) = idx.get_mut(wcid as usize) {
                            *cell = 0xFFFF;
                        }
                    }
                    Self::set_pause_bit(hal, wcid, false);
                    continue;
                }

                if let Some(ref mut idx) = hot_idx {
                    if let Some(cell) = idx.get_mut(wcid as usize) {
                        *cell = slot as u16;
                    }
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

/// Lockless `AtomicU32` seqlock slot (0 `RV32A`, 0 `unsafe`, naturally `Sync`).
/// Uses ONLY `load(Acquire/Relaxed)` and `store(Release/Relaxed)` + `fence`.
struct AtomicEmlsrSlot {
    seq_gen: core::sync::atomic::AtomicU32,
    /// Packed: `[15:0] = wcid`, `[23:16] = last_score`, `[31:24] = reason_flags`.
    word0: core::sync::atomic::AtomicU32,
    /// Packed: `[0] = reroute_recommended`, `[15:8] = dwell_ticks`.
    word1: core::sync::atomic::AtomicU32,
}

impl AtomicEmlsrSlot {
    const fn new_empty() -> Self {
        Self {
            seq_gen: core::sync::atomic::AtomicU32::new(0),
            word0: core::sync::atomic::AtomicU32::new(u16::MAX as u32),
            word1: core::sync::atomic::AtomicU32::new((EMLSR_SWITCH_MIN_DWELL_TICKS as u32) << 8),
        }
    }

    #[inline(always)]
    const fn pack_w0(wcid: u16, last_score: u8, reason_flags: u8) -> u32 {
        (wcid as u32) | ((last_score as u32) << 16) | ((reason_flags as u32) << 24)
    }

    #[inline(always)]
    const fn pack_w1(reroute_recommended: bool, dwell_ticks: u8) -> u32 {
        (if reroute_recommended { 1u32 } else { 0u32 }) | ((dwell_ticks as u32) << 8)
    }

    #[inline(always)]
    const fn unpack(seq_gen: u32, w0: u32, w1: u32) -> EmlsrSlotScore {
        EmlsrSlotScore {
            seq_gen,
            wcid: (w0 & 0xFFFF) as u16,
            last_score: ((w0 >> 16) & 0xFF) as u8,
            reason_flags: ((w0 >> 24) & 0xFF) as u8,
            reroute_recommended: (w1 & 1) != 0,
            dwell_ticks: ((w1 >> 8) & 0xFF) as u8,
        }
    }
}

/// Lockless single-writer + `AtomicU32` seqlock double-read EMLSR/MLO link-switch scorer (`W3-M9`).
///
/// Zero `HW_MUTEX`, zero `RV32A`, zero `unsafe` (strictly compliant with Gate 6a
/// `audit_hart067_no_hw_mutex` and `#![forbid(unsafe_code)]`). Naturally `Sync` so Hart 0
/// can publish via `evaluate_slot(&self, ...)` while concurrent harts call `read_slot_snapshot(&self, ...)`.
/// Emits advisory `RecommendReroute` ONLY when Host explicitly arms `W3_EM_REQUEST_REROUTE`.
pub struct EmlsrLinkScorer {
    slots: [AtomicEmlsrSlot; EMLSR_SLOTS],
}

impl EmlsrLinkScorer {
    pub const fn new() -> Self {
        Self {
            slots: [const { AtomicEmlsrSlot::new_empty() }; EMLSR_SLOTS],
        }
    }

    /// Evaluate one eMLSR slot and update its lockless `AtomicU32` seqlock state machine.
    ///
    /// Strictly single-writer (Hart 0 only). Out-of-bounds `slot >= EMLSR_SLOTS` or
    /// `wcid >= EMLSR_WCID_COUNT` fails safe with `Hold`.
    pub fn evaluate_slot(&self, slot: usize, input: &EmlsrScoreInput) -> EmlsrLinkDecision {
        use core::sync::atomic::{fence, Ordering};

        if (input.wcid as usize) >= EMLSR_WCID_COUNT {
            return EmlsrLinkDecision::Hold;
        }
        let Some(entry) = self.slots.get(slot) else {
            return EmlsrLinkDecision::Hold;
        };

        // Single-writer reads its own latest committed state.
        let cur_gen = entry.seq_gen.load(Ordering::Relaxed);
        let cur_w0 = entry.word0.load(Ordering::Relaxed);
        let cur_w1 = entry.word1.load(Ordering::Relaxed);
        let mut cur = AtomicEmlsrSlot::unpack(cur_gen, cur_w0, cur_w1);

        let score = compute_emlsr_switch_score(input);
        let reason_flags = if score > 0 {
            compute_emlsr_reason_flags(input)
        } else {
            0
        };
        let host_allows_reroute = (input.host_ctl & W3_EM_REQUEST_REROUTE) != 0;
        let expect_pause = (input.host_ctl & W3_EM_EXPECT_PAUSE) != 0;

        // Seqlock begin: publish odd generation with Release store + fence (0 RV32A).
        let gen_odd = cur_gen.wrapping_add(1) | 1;
        entry.seq_gen.store(gen_odd, Ordering::Release);
        fence(Ordering::Release);

        let decision = if cur.wcid != input.wcid {
            let was_rerouted = cur.reroute_recommended;
            cur.wcid = input.wcid;
            cur.reroute_recommended = false;
            cur.dwell_ticks = EMLSR_SWITCH_MIN_DWELL_TICKS;
            if was_rerouted {
                // W3-M9 corner case 1: WCID change while reroute_recommended -> emit explicit ClearReroute.
                cur.last_score = 0;
                cur.reason_flags = 0;
                EmlsrLinkDecision::ClearReroute { score: 0 }
            } else {
                let next_dwell = cur.dwell_ticks.saturating_add(1);
                let dec = if host_allows_reroute
                    && !expect_pause
                    && score >= EMLSR_SCORE_SWITCH_THRESHOLD
                    && next_dwell >= EMLSR_SWITCH_MIN_DWELL_TICKS
                {
                    cur.reroute_recommended = true;
                    cur.dwell_ticks = 0;
                    EmlsrLinkDecision::RecommendReroute {
                        score,
                        reason_flags,
                    }
                } else {
                    cur.dwell_ticks = next_dwell;
                    EmlsrLinkDecision::Hold
                };
                cur.last_score = score;
                cur.reason_flags = reason_flags;
                dec
            }
        } else if expect_pause && cur.reroute_recommended {
            // W3-M9 corner case 2: W3_EM_EXPECT_PAUSE immediately clears active reroute (no 6-tick linger).
            cur.reroute_recommended = false;
            cur.dwell_ticks = 0;
            cur.last_score = 0;
            cur.reason_flags = 0;
            EmlsrLinkDecision::ClearReroute { score: 0 }
        } else {
            let next_dwell = cur.dwell_ticks.saturating_add(1);
            let dec = if !cur.reroute_recommended {
                if host_allows_reroute
                    && !expect_pause
                    && score >= EMLSR_SCORE_SWITCH_THRESHOLD
                    && next_dwell >= EMLSR_SWITCH_MIN_DWELL_TICKS
                {
                    cur.reroute_recommended = true;
                    cur.dwell_ticks = 0;
                    EmlsrLinkDecision::RecommendReroute {
                        score,
                        reason_flags,
                    }
                } else {
                    cur.dwell_ticks = next_dwell;
                    EmlsrLinkDecision::Hold
                }
            } else if !host_allows_reroute
                || (score <= EMLSR_SCORE_RECOVER_THRESHOLD
                    && next_dwell >= EMLSR_SWITCH_MIN_DWELL_TICKS)
            {
                cur.reroute_recommended = false;
                cur.dwell_ticks = 0;
                EmlsrLinkDecision::ClearReroute { score }
            } else {
                cur.dwell_ticks = next_dwell;
                EmlsrLinkDecision::Hold
            };
            cur.last_score = score;
            cur.reason_flags = reason_flags;
            dec
        };

        entry.word0.store(
            AtomicEmlsrSlot::pack_w0(cur.wcid, cur.last_score, cur.reason_flags),
            Ordering::Relaxed,
        );
        entry.word1.store(
            AtomicEmlsrSlot::pack_w1(cur.reroute_recommended, cur.dwell_ticks),
            Ordering::Relaxed,
        );

        // Seqlock end: Release fence before committing non-zero even generation.
        fence(Ordering::Release);
        let raw_even = gen_odd.wrapping_add(1);
        let gen_even = if raw_even == 0 { 2 } else { raw_even };
        entry.seq_gen.store(gen_even, Ordering::Release);

        decision
    }

    /// Lockless double-read consistency snapshot for `slot` with RV32I `AtomicU32` loads + Acquire fence.
    /// Returns `None` if `slot` is out of range or a concurrent write is observed (odd/changed `seq_gen`).
    #[inline]
    pub fn read_slot_snapshot(&self, slot: usize) -> Option<EmlsrSlotScore> {
        use core::sync::atomic::{fence, Ordering};

        let entry = self.slots.get(slot)?;
        let g1 = entry.seq_gen.load(Ordering::Acquire);
        if (g1 & 1) != 0 {
            return None;
        }
        let w0 = entry.word0.load(Ordering::Relaxed);
        let w1 = entry.word1.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let g2 = entry.seq_gen.load(Ordering::Relaxed);
        if g1 != g2 {
            return None;
        }
        Some(AtomicEmlsrSlot::unpack(g1, w0, w1))
    }

    /// Reset a single slot's scoring state while monotonically advancing `seq_gen` to a non-zero even value.
    pub fn reset_slot(&self, slot: usize) {
        use core::sync::atomic::{fence, Ordering};

        if let Some(entry) = self.slots.get(slot) {
            let cur_gen = entry.seq_gen.load(Ordering::Relaxed);
            let gen_odd = cur_gen.wrapping_add(1) | 1;
            entry.seq_gen.store(gen_odd, Ordering::Release);
            fence(Ordering::Release);
            entry.word0.store(
                AtomicEmlsrSlot::pack_w0(u16::MAX, 0, 0),
                Ordering::Relaxed,
            );
            entry.word1.store(
                AtomicEmlsrSlot::pack_w1(false, EMLSR_SWITCH_MIN_DWELL_TICKS),
                Ordering::Relaxed,
            );
            fence(Ordering::Release);
            let raw_even = gen_odd.wrapping_add(1);
            let gen_even = if raw_even == 0 { 2 } else { raw_even };
            entry.seq_gen.store(gen_even, Ordering::Release);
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
        assert_eq!(EMLSR_SCORE_LOCK_MUTEX_ID, 24);
        assert_ne!(EMLSR_SCORE_LOCK_MUTEX_ID, EMLSR_FORBIDDEN_MUTEX_ID);
        assert!(!HW_MUTEX_GDMA_CH4_SLOTS.contains(&EMLSR_SCORE_LOCK_MUTEX_ID));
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
        let scorer = EmlsrLinkScorer::new();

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
        let scorer = EmlsrLinkScorer::new();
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

    #[test]
    fn w3_m9_corner_cases_wcid_change_and_expect_pause_clear_immediately() {
        let scorer = EmlsrLinkScorer::new();
        let trigger = EmlsrScoreInput {
            wcid: 11,
            host_ctl: armed_ctl(true),
            tx_stalled: true,
            ba_stalled: true,
            inflight: 16,
            fasttab_pressure: 80,
            thermal_paused: false,
        };
        assert!(matches!(
            scorer.evaluate_slot(2, &trigger),
            EmlsrLinkDecision::RecommendReroute { .. }
        ));

        // Corner case 1: WCID change while reroute_recommended == true MUST emit ClearReroute { score: 0 }.
        let new_wcid = EmlsrScoreInput { wcid: 22, ..trigger };
        assert_eq!(
            scorer.evaluate_slot(2, &new_wcid),
            EmlsrLinkDecision::ClearReroute { score: 0 }
        );
        let snap = scorer.read_slot_snapshot(2).unwrap();
        assert_eq!(snap.wcid, 22);
        assert!(!snap.reroute_recommended);

        // Re-trigger on wcid 22, then assert W3_EM_EXPECT_PAUSE clears IMMEDIATELY (0 linger ticks).
        assert!(matches!(
            scorer.evaluate_slot(2, &new_wcid),
            EmlsrLinkDecision::RecommendReroute { .. }
        ));
        let expect_pause_inp = EmlsrScoreInput {
            host_ctl: armed_ctl(true) | W3_EM_EXPECT_PAUSE,
            ..new_wcid
        };
        assert_eq!(
            scorer.evaluate_slot(2, &expect_pause_inp),
            EmlsrLinkDecision::ClearReroute { score: 0 }
        );
        assert!(!scorer.read_slot_snapshot(2).unwrap().reroute_recommended);

        // W3-M3: O(1) hot_idx lookup helper.
        let mut hot_idx = [0xFFFFu16; 256];
        hot_idx[22] = 2;
        assert_eq!(EmlsrMonitor::lookup_hot_slot(&hot_idx, 22), Some(2));
        assert_eq!(EmlsrMonitor::lookup_hot_slot(&hot_idx, 23), None);
        assert_eq!(EmlsrMonitor::lookup_hot_slot(&hot_idx, 256), None);
    }

    #[test]
    fn w3_m9_concurrent_atomic_seqlock_zero_torn_reads() {
        extern crate std;
        use core::sync::atomic::{AtomicBool, Ordering};

        let scorer = EmlsrLinkScorer::new();
        let done = AtomicBool::new(false);

        // Two distinct, self-consistent states alternated at high frequency by the single writer.
        let state_a = EmlsrScoreInput {
            wcid: 0x00A1,
            host_ctl: armed_ctl(true),
            tx_stalled: true,
            ba_stalled: true,
            inflight: 16,
            fasttab_pressure: 80,
            thermal_paused: true,
        };
        let state_b = EmlsrScoreInput {
            wcid: 0x00B2,
            host_ctl: armed_ctl(false),
            tx_stalled: false,
            ba_stalled: false,
            inflight: 0,
            fasttab_pressure: 0,
            thermal_paused: false,
        };

        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                for i in 0..40_000u32 {
                    let inp = if (i & 1) == 0 { &state_a } else { &state_b };
                    let _ = scorer.evaluate_slot(0, inp);
                }
                done.store(true, Ordering::Release);
            });

            let reader = s.spawn(|| {
                let mut valid_reads = 0u32;
                while !done.load(Ordering::Acquire) || valid_reads < 20_000 {
                    if let Some(snap) = scorer.read_slot_snapshot(0) {
                        assert_eq!(snap.seq_gen & 1, 0, "snapshot must have even seq_gen");
                        // Verify zero field tearing between wcid, last_score, reason_flags, and reroute.
                        match snap.wcid {
                            u16::MAX => {
                                assert_eq!(snap.last_score, 0);
                                assert_eq!(snap.reason_flags, 0);
                                assert!(!snap.reroute_recommended);
                            }
                            0x00A1 => {
                                // Either active high-score state or WCID-change ClearReroute (score=0, reroute=false)
                                assert!(
                                    (snap.last_score == 100 && snap.reason_flags != 0)
                                        || (snap.last_score == 0
                                            && snap.reason_flags == 0
                                            && !snap.reroute_recommended),
                                    "torn read for state_a: {:?}",
                                    snap
                                );
                            }
                            0x00B2 => {
                                assert_eq!(snap.last_score, 0, "torn read for state_b: {:?}", snap);
                                assert_eq!(snap.reason_flags, 0, "torn read for state_b: {:?}", snap);
                                assert!(!snap.reroute_recommended, "torn read for state_b: {:?}", snap);
                            }
                            other => panic!("impossible torn wcid: {other:#x}"),
                        }
                        valid_reads = valid_reads.saturating_add(1);
                    }
                    if done.load(Ordering::Acquire) && valid_reads >= 20_000 {
                        break;
                    }
                }
                assert!(valid_reads >= 20_000);
            });

            writer.join().unwrap();
            reader.join().unwrap();
        });
    }

    #[test]
    fn emlsr_hot_idx_clears_stale_on_active_mask_clear() {
        extern crate std;
        use core::cell::RefCell;
        use std::collections::BTreeMap;

        struct MapHal {
            words: RefCell<BTreeMap<u32, u32>>,
            bytes: RefCell<BTreeMap<u32, u8>>,
        }
        impl MmioOps for MapHal {
            fn read32(&self, addr: u32) -> u32 {
                *self.words.borrow().get(&addr).unwrap_or(&0)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.words.borrow_mut().insert(addr, val);
            }
            fn read8(&self, addr: u32) -> u8 {
                *self.bytes.borrow().get(&addr).unwrap_or(&0xFF)
            }
            fn write8(&self, addr: u32, val: u8) {
                self.bytes.borrow_mut().insert(addr, val);
            }
        }
        impl CacheOps for MapHal {
            fn fence_rw(&self) {}
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        }
        impl CycleCounter for MapHal {
            fn mcycle(&self) -> u32 {
                0
            }
        }
        struct DummyGuard;
        impl npu_hal_iface::HwMutexGuard for DummyGuard {
            fn mutex_id(&self) -> u8 {
                0
            }
        }
        impl HwMutexOps for MapHal {
            type Guard<'a> = DummyGuard;
            fn try_lock(&self, _id: u8) -> Option<Self::Guard<'_>> {
                Some(DummyGuard)
            }
        }

        let hal = MapHal {
            words: RefCell::new(BTreeMap::new()),
            bytes: RefCell::new(BTreeMap::new()),
        };
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);
        let mut mon = EmlsrMonitor::new();
        let mut hot_idx = [0xFFFFu16; 256];

        // Activate WCID 5 mapped to slot 3.
        let slot = 3u32;
        let wcid = 5u32;
        hal.write8(WCID_SLOT_BASE + wcid, slot as u8);
        hal.write32(regs::W3_BASE + W3_ACTIVE_MASK_OFF, 1 << wcid);
        let entry = EMLSR_TABLE_BASE + slot * EMLSR_SLOT_SIZE;
        hal.write32(entry + EM_OFF_HOST_CTL, W3_EM_ARMED | W3_EM_EMLSR | W3_EM_ACTIVE);

        mon.scan_tick_with_hot_idx(&hal, &mut w3, &mut hot_idx);
        assert_eq!(EmlsrMonitor::lookup_hot_slot(&hot_idx, wcid as u16), Some(slot as usize));

        // Host clears active_mask bit 5 -> next scan MUST invalidate stale hot_idx[5].
        hal.write32(regs::W3_BASE + W3_ACTIVE_MASK_OFF, 0);
        mon.scan_tick_with_hot_idx(&hal, &mut w3, &mut hot_idx);
        assert_eq!(EmlsrMonitor::lookup_hot_slot(&hot_idx, wcid as u16), None);
    }
}
