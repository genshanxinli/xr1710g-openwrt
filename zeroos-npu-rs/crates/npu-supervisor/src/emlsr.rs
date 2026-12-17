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
