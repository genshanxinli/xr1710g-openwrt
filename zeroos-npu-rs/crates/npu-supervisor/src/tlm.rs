//! TLM Telemetry Ring (`0x841A0000..0x841A4000`) and Explicit `tlm_sample(lane, bytes)` Producer.
//!
//! Aligned with `ClankerNPU/npu_tlm.h`, `npu_tlm.c`, and Master Blueprint §3:
//! - Fixes the legacy `rx=0` disconnect by providing an explicit, zero-unsafe
//!   `tlm_sample(lane, bytes)` producer path invoked directly from data-plane /
//!   governance producers into the 16-lane × 64-record × 16-byte DRAM ring.
//! - Control header at `TLM_CTL_PHYS` (`0x841AB400`, magic `"NTEL"` `0x4E54454C`).
//! - Per-lane summary descriptors at `TLM_LANE_PHYS` (`0x841AB800`, 16 × 256 B).
//! - Strictly `#![no_std]`, `#![forbid(unsafe_code)]`, zero heap, zero panics.

use npu_hal_iface::{regs, CacheOps, CycleCounter, MmioOps};

pub const TLM_MAGIC: u32 = 0x4E54_454C; // "NTEL"
pub const TLM_VERSION: u32 = 1;
pub const TLM_LANES: usize = 16;
pub const TLM_SLOTS_PER_LANE: usize = 64;
pub const TLM_REC_BYTES: u32 = 16;
pub const TLM_LANE_STRIDE: u32 = (TLM_SLOTS_PER_LANE as u32) * TLM_REC_BYTES; // 1024 B
pub const TLM_LANE_DESC_STRIDE: u32 = 256;

// Canonical telemetry lane IDs
pub const LANE_RX_ENET: u8 = 0;
pub const LANE_TX_ENET: u8 = 1;
pub const LANE_TUNNEL_H5: u8 = 2;
pub const LANE_TUNNEL_H7: u8 = 3;
pub const LANE_FASTTAB_HIT: u8 = 4;
pub const LANE_FASTTAB_DROP: u8 = 5;
pub const LANE_TR471: u8 = 6;
pub const LANE_W3_SELFHEAL: u8 = 7;
pub const LANE_OPERATOR: u8 = 8;
pub const LANE_BYPASS: u8 = 9;

// Compile-time check that 16 lanes * 64 slots * 16 B == 16 KiB exact TLM ring window
const _: () = {
    assert!((TLM_LANES as u32) * TLM_LANE_STRIDE == regs::TLM_RING_SIZE);
};

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct TlmLaneSnapshot {
    pub head: u32,
    pub total_pkts: u64,
    pub total_bytes: u64,
    pub last_ts_cycles: u32,
}

impl TlmLaneSnapshot {
    const fn empty() -> Self {
        Self {
            head: 0,
            total_pkts: 0,
            total_bytes: 0,
            last_ts_cycles: 0,
        }
    }
}

pub struct TlmRing {
    enabled: bool,
    epoch: u32,
    dropped_invalid_lane: u32,
    lanes: [TlmLaneSnapshot; TLM_LANES],
}

impl TlmRing {
    pub const fn new() -> Self {
        Self {
            enabled: false,
            epoch: 1,
            dropped_invalid_lane: 0,
            lanes: [TlmLaneSnapshot::empty(); TLM_LANES],
        }
    }

    /// Initializes the DRAM TLM control header (`0x841AB400`) and per-lane descriptors (`0x841AB800`).
    pub fn init<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) {
        self.enabled = true;
        self.epoch = self.epoch.wrapping_add(1);
        self.dropped_invalid_lane = 0;

        let mut i = 0usize;
        while i < TLM_LANES {
            if let Some(lane) = self.lanes.get_mut(i) {
                *lane = TlmLaneSnapshot::empty();
            }
            let desc = regs::TLM_LANE_PHYS + (i as u32) * TLM_LANE_DESC_STRIDE;
            mmio.write32(desc, 0);
            mmio.write32(desc + 4, 0);
            mmio.write32(desc + 8, 0);
            mmio.write32(desc + 12, 0);
            i += 1;
        }

        mmio.write32(regs::TLM_CTL_PHYS, TLM_MAGIC);
        mmio.write32(regs::TLM_CTL_PHYS + 4, TLM_VERSION);
        mmio.write32(
            regs::TLM_CTL_PHYS + 8,
            ((TLM_LANES as u32) << 16) | (TLM_SLOTS_PER_LANE as u32),
        );
        mmio.write32(regs::TLM_CTL_PHYS + 12, self.epoch);
        mmio.write32(regs::TLM_CTL_PHYS + 16, regs::TLM_RING_BASE);
        mmio.write32(regs::TLM_CTL_PHYS + 20, regs::TLM_RING_SIZE);
        cache.fence_rw();
    }

    #[inline]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Explicit producer path: records a `(lane, bytes)` telemetry sample into the
    /// `0x841A0000..0x841A4000` DRAM ring and updates the per-lane summary descriptor.
    ///
    /// Returns `true` if sampled, `false` if disabled or `lane >= 16`.
    pub fn tlm_sample<M: MmioOps, C: CacheOps, T: CycleCounter>(
        &mut self,
        mmio: &M,
        cache: &C,
        clock: &T,
        lane: u8,
        bytes: u32,
    ) -> bool {
        if !self.enabled {
            return false;
        }
        let lane_idx = lane as usize;
        let state = match self.lanes.get_mut(lane_idx) {
            Some(s) => s,
            None => {
                self.dropped_invalid_lane = self.dropped_invalid_lane.saturating_add(1);
                return false;
            }
        };

        let ts = clock.mcycle();
        let slot = state.head & ((TLM_SLOTS_PER_LANE as u32) - 1);
        state.head = state.head.wrapping_add(1);
        state.total_pkts = state.total_pkts.saturating_add(1);
        state.total_bytes = state.total_bytes.saturating_add(bytes as u64);
        state.last_ts_cycles = ts;

        let rec_addr = regs::TLM_RING_BASE
            + (lane as u32) * TLM_LANE_STRIDE
            + slot * TLM_REC_BYTES;
        let flags = (lane as u32) | ((self.epoch & 0xFFFF) << 16);

        mmio.write32(rec_addr, ts);
        mmio.write32(rec_addr + 4, bytes);
        mmio.write32(rec_addr + 8, state.total_pkts as u32);
        mmio.write32(rec_addr + 12, flags);

        let desc = regs::TLM_LANE_PHYS + (lane as u32) * TLM_LANE_DESC_STRIDE;
        mmio.write32(desc, state.head);
        mmio.write32(desc + 4, state.total_pkts as u32);
        mmio.write32(desc + 8, state.total_bytes as u32);
        mmio.write32(desc + 12, ts);

        cache.fence_rw();
        true
    }

    /// Reads the current snapshot for a lane without panicking.
    #[inline]
    pub fn lane_snapshot(&self, lane: u8) -> Option<TlmLaneSnapshot> {
        self.lanes.get(lane as usize).copied()
    }

    #[inline]
    pub const fn dropped_invalid_lane(&self) -> u32 {
        self.dropped_invalid_lane
    }

    #[inline]
    pub const fn epoch(&self) -> u32 {
        self.epoch
    }
}
