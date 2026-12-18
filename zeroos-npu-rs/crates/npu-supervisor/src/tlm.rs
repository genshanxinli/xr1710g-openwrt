//! TLM Telemetry Ring (`0x441A0000..0x441A4000` uncached alias of `0x841A0000..0x841A4000`)
//! and Explicit `tlm_sample(lane, bytes)` / `tlm_event(lane, meta, a, b)` Producer.
//!
//! Aligned with `ClankerNPU/npu_tlm.h`, `npu_tlm.c`, and Linux `airoha_npu.c:2411-2429`:
//! - All DRAM writes target uncached aliases (`TLM_CTL_BASE = 0x441AB400`,
//!   `TLM_LANE_BASE = 0x441AB800`, `TLM_RING_UNCACHED_BASE = 0x441A0000`) with `fence_rw()`
//!   so ARM64 host readers observe coherent data without requiring Andes N25F `0xFC0` writeback.
//! - 4-word Ring Record layout (`struct tlm_rec`):
//!   `{ ts_cycle, (lane << 24) | (meta & 0x00FF_FFFF), a, b }` with SPSC `head`/`tail`/`lost`.
//! - Strictly `#![no_std]`, `#![forbid(unsafe_code)]`, zero heap, zero panics.

use npu_hal_iface::{regs, CacheOps, CycleCounter, MmioOps};

pub const TLM_MAGIC: u32 = 0x4E54_454C; // "NTEL"
pub const TLM_VERSION: u32 = 1;
pub const TLM_LAYOUT_VERSION: u32 = 1;
pub const TLM_CTL_SIZE: u32 = 0x0400; // 1 KiB control block at 0x441AB400 (phys 0x841AB400)
pub const TLM_REGION_SIZE: u32 = 0x6400; // 25 KiB total TLM region (ClankerNPU/npu_tlm.h)
pub const TLM_RING_UNCACHED_BASE: u32 = regs::TLM_RING_BASE - regs::NPU_ADDR_MASK; // 0x441A0000
pub const TLM_HARTS: u32 = 8;
pub const TLM_LANES: usize = 16;
pub const TLM_BUCKETS: u32 = 16;
pub const TLM_DROP_SLOTS: u32 = 24;
/// Default AN7581 NPU core clock frequency (800 MHz, matching `CycleCounter::cpu_clock_mhz()`).
pub const TLM_DEFAULT_CLOCK_HZ: u32 = 800_000_000;
pub const TLM_F_ENABLED: u32 = 1 << 0;
pub const TLM_F_HIST_ENABLED: u32 = 1 << 1;
pub const TLM_SLOTS_PER_LANE: usize = 64;
pub const TLM_REC_BYTES: u32 = 16;
pub const TLM_LANE_STRIDE: u32 = (TLM_SLOTS_PER_LANE as u32) * TLM_REC_BYTES; // 1024 B
pub const TLM_LANE_DESC_STRIDE: u32 = 256;
pub const TLM_LANE_SPAN: u32 = (TLM_LANES as u32) * TLM_LANE_DESC_STRIDE; // 0x1000

// ClankerNPU `struct tlm_ctl` Layout 1 offsets (`TLM_CTL_BASE = 0x441AB400`)
pub const TLM_CTL_OFF_MAGIC: u32 = 0x000;
pub const TLM_CTL_OFF_LAYOUT: u32 = 0x004;
pub const TLM_CTL_OFF_SIZE: u32 = 0x008;
pub const TLM_CTL_OFF_REGION_SIZE: u32 = 0x00C;
pub const TLM_CTL_OFF_HARTS: u32 = 0x010;
pub const TLM_CTL_OFF_LANES: u32 = 0x014;
pub const TLM_CTL_OFF_BUCKETS: u32 = 0x018;
pub const TLM_CTL_OFF_DROP_SLOTS: u32 = 0x01C;
pub const TLM_CTL_OFF_CLOCK_HZ: u32 = 0x020;
pub const TLM_CTL_OFF_HIST_SHIFT: u32 = 0x024;
pub const TLM_CTL_OFF_FLAGS: u32 = 0x028;
pub const TLM_CTL_OFF_AGG_EPOCH: u32 = 0x02C;
pub const TLM_CTL_OFF_HEARTBEAT: u32 = 0x030;
pub const TLM_CTL_OFF_RING_LOST_LO: u32 = 0x034;
pub const TLM_CTL_OFF_RING_LOST_HI: u32 = 0x038;
pub const TLM_CTL_OFF_RX_PKTS_LO: u32 = 0x040;
pub const TLM_CTL_OFF_RX_PKTS_HI: u32 = 0x044;
pub const TLM_CTL_OFF_RX_BYTES_LO: u32 = 0x048;
pub const TLM_CTL_OFF_RX_BYTES_HI: u32 = 0x04C;
pub const TLM_CTL_OFF_TX_PKTS_LO: u32 = 0x050;
pub const TLM_CTL_OFF_TX_PKTS_HI: u32 = 0x054;
pub const TLM_CTL_OFF_TX_BYTES_LO: u32 = 0x058;
pub const TLM_CTL_OFF_TX_BYTES_HI: u32 = 0x05C;
pub const TLM_CTL_OFF_AGG_DROP: u32 = 0x060; // 24 x u64 (0x60..0x11F)
pub const TLM_CTL_OFF_AGG_HIST: u32 = 0x120; // 16 x u64 (0x120..0x19F)
pub const TLM_CTL_OFF_WM: u32 = 0x1A0; // 8 x u32 (0x1A0..0x1BF)
pub const TLM_CTL_OFF_RING_DESC_BASE: u32 = 0x200; // 16 x 16 B (`head`, `tail`, `lost`, `rsv`)

// ClankerNPU `struct tlm_ring_desc` field offsets (`+0x200 + lane * 16`)
pub const TLM_RING_DESC_OFF_HEAD: u32 = 0x00;
pub const TLM_RING_DESC_OFF_TAIL: u32 = 0x04;
pub const TLM_RING_DESC_OFF_LOST: u32 = 0x08;
pub const TLM_RING_DESC_OFF_RSV: u32 = 0x0C;

// ClankerNPU `struct tlm_lane` offsets (`TLM_LANE_BASE = 0x441AB800 + lane * 256`)
pub const TLM_LANE_OFF_PKTS: u32 = 0xA0;
pub const TLM_LANE_OFF_BYTES: u32 = 0xA4;
pub const TLM_LANE_OFF_SAMPLES: u32 = 0xA8;
pub const TLM_LANE_OFF_ERRORS: u32 = 0xAC;
pub const TLM_LANE_OFF_TX_PKTS: u32 = 0xB0;
pub const TLM_LANE_OFF_TX_BYTES: u32 = 0xB4;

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

// Compile-time invariants matching `ClankerNPU/npu_tlm.c:20-28`
const _: () = {
    assert!((TLM_LANES as u32) * TLM_LANE_STRIDE == regs::TLM_RING_SIZE);
    assert!(TLM_RING_UNCACHED_BASE == 0x441A_0000);
    assert!(regs::TLM_CTL_BASE == regs::TLM_CTL_PHYS - regs::NPU_ADDR_MASK);
    assert!(regs::TLM_LANE_BASE == regs::TLM_LANE_PHYS - regs::NPU_ADDR_MASK);
    assert!(regs::TLM_CTL_BASE + TLM_CTL_SIZE == regs::TLM_LANE_BASE);
};

/// Maximum bounded seqlock retry iterations for `TlmRing::read_summary_from_uncached_ctl`.
pub const TLM_SEQLOCK_MAX_RETRIES: u32 = 8;

/// Consistent aggregate telemetry snapshot read lock-free from uncached `TLM_CTL_BASE`
/// (`0x441A_B400`) via the odd/even `agg_epoch` seqlock, without forming `&TlmRing`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct TlmSummary {
    pub total_pkts: u64,
    pub total_bytes: u64,
    pub epoch: u32,
    pub rx_pkts: u64,
    pub rx_bytes: u64,
    pub tx_pkts: u64,
    pub tx_bytes: u64,
    pub ring_lost: u64,
    pub consistent: bool,
}

impl TlmSummary {
    pub const EMPTY: Self = Self {
        total_pkts: 0,
        total_bytes: 0,
        epoch: 0,
        rx_pkts: 0,
        rx_bytes: 0,
        tx_pkts: 0,
        tx_bytes: 0,
        ring_lost: 0,
        consistent: false,
    };

    #[inline]
    pub const fn as_tuple(self) -> (u64, u64, u32) {
        (self.total_pkts, self.total_bytes, self.epoch)
    }
}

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
    ring_lost: [u32; TLM_LANES],
}

impl TlmRing {
    pub const fn new() -> Self {
        Self {
            enabled: false,
            epoch: 1,
            dropped_invalid_lane: 0,
            lanes: [TlmLaneSnapshot::empty(); TLM_LANES],
            ring_lost: [0; TLM_LANES],
        }
    }

    #[inline]
    const fn ring_desc_addr(lane: u8) -> u32 {
        regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_DESC_BASE + (lane as u32) * 16
    }

    #[inline]
    const fn ring_rec_addr(lane: u8, slot: u32) -> u32 {
        TLM_RING_UNCACHED_BASE + (lane as u32) * TLM_LANE_STRIDE + slot * TLM_REC_BYTES
    }

    /// Initializes the uncached DRAM TLM control header (`0x441AB400`, ClankerNPU Layout 1),
    /// per-lane descriptors (`0x441AB800`, 16 x 256 B), and the 16 KiB SPSC ring (`0x441A0000`),
    /// clearing all three regions before publishing `TLM_MAGIC` last.
    pub fn init<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) {
        self.enabled = true;
        self.epoch = 0;
        self.dropped_invalid_lane = 0;

        // Clear magic first so re-init also obeys the "magic last" publication barrier.
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_MAGIC, 0);
        cache.fence_rw();

        // Zero the full 0x400 control page (matches `npu_tlm.c:219`).
        let mut off = 4u32;
        while off < TLM_CTL_SIZE {
            mmio.write32(regs::TLM_CTL_BASE + off, 0);
            off += 4;
        }

        // Zero the full 0x1000 lane descriptor span (matches `npu_tlm.c:220`).
        let mut loff = 0u32;
        while loff < TLM_LANE_SPAN {
            mmio.write32(regs::TLM_LANE_BASE + loff, 0);
            loff += 4;
        }

        // Zero the full 0x4000 DRAM SPSC ring window (matches `npu_tlm.c:221`).
        let mut roff = 0u32;
        while roff < regs::TLM_RING_SIZE {
            mmio.write32(TLM_RING_UNCACHED_BASE + roff, 0);
            roff += 4;
        }

        let mut i = 0usize;
        while i < TLM_LANES {
            if let Some(lane) = self.lanes.get_mut(i) {
                *lane = TlmLaneSnapshot::empty();
            }
            self.ring_lost[i] = 0;
            i += 1;
        }

        // Write ClankerNPU `struct tlm_ctl` Layout 1 header (`npu_tlm.c:230-245`).
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_LAYOUT, TLM_LAYOUT_VERSION);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_SIZE, TLM_CTL_SIZE);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_REGION_SIZE, TLM_REGION_SIZE);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HARTS, TLM_HARTS);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_LANES, TLM_LANES as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_BUCKETS, TLM_BUCKETS);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_DROP_SLOTS, TLM_DROP_SLOTS);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_CLOCK_HZ, TLM_DEFAULT_CLOCK_HZ);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HIST_SHIFT, 0);
        mmio.write32(
            regs::TLM_CTL_BASE + TLM_CTL_OFF_FLAGS,
            TLM_F_ENABLED | TLM_F_HIST_ENABLED,
        );
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH, 0);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HEARTBEAT, 0);
        cache.fence_rw();
        // Publish magic last so host readers observe a complete Layout 1 control page.
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_MAGIC, TLM_MAGIC);
        cache.fence_rw();
    }

    #[inline]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Low-level SPSC ring event producer aligned with `ClankerNPU/npu_tlm.c:78-102`
    /// and Linux `airoha_npu.c:2411-2429`:
    /// writes `{ ts_cycle, (lane << 24) | (meta & 0x00FF_FFFF), a, b }` to uncached
    /// `TLM_RING_UNCACHED_BASE` (`0x441A0000`) when `head - tail < 64`, otherwise
    /// increments `ring[lane].lost` without overwriting unread slots.
    pub fn tlm_event<M: MmioOps, C: CacheOps, T: CycleCounter>(
        &mut self,
        mmio: &M,
        cache: &C,
        clock: &T,
        lane: u8,
        meta: u32,
        a: u32,
        b: u32,
    ) -> bool {
        if !self.enabled {
            return false;
        }
        let lane_idx = lane as usize;
        if lane_idx >= TLM_LANES {
            self.dropped_invalid_lane = self.dropped_invalid_lane.saturating_add(1);
            return false;
        }
        let ts = clock.mcycle();
        self.push_ring_record(mmio, cache, lane, ts, meta, a, b)
    }

    /// Internal SPSC ring push matching `ClankerNPU/npu_tlm.c::tlm_event`.
    fn push_ring_record<M: MmioOps, C: CacheOps>(
        &mut self,
        mmio: &M,
        cache: &C,
        lane: u8,
        ts: u32,
        meta: u32,
        a: u32,
        b: u32,
    ) -> bool {
        let lane_idx = lane as usize;
        let rdesc = Self::ring_desc_addr(lane);
        let head = mmio.read32(rdesc + TLM_RING_DESC_OFF_HEAD);
        let tail = mmio.read32(rdesc + TLM_RING_DESC_OFF_TAIL);
        if head.wrapping_sub(tail) >= TLM_SLOTS_PER_LANE as u32 {
            let lost = mmio.read32(rdesc + TLM_RING_DESC_OFF_LOST).wrapping_add(1);
            mmio.write32(rdesc + TLM_RING_DESC_OFF_LOST, lost);
            self.ring_lost[lane_idx] = lost;
            cache.fence_rw();
            return false;
        }
        let slot = head & ((TLM_SLOTS_PER_LANE as u32) - 1);
        let rec_addr = Self::ring_rec_addr(lane, slot);
        let packed_meta = ((lane as u32) << 24) | (meta & 0x00FF_FFFF);

        mmio.write32(rec_addr, ts);
        mmio.write32(rec_addr + 4, packed_meta);
        mmio.write32(rec_addr + 8, a);
        mmio.write32(rec_addr + 12, b);
        cache.fence_rw();

        let next_head = head.wrapping_add(1);
        mmio.write32(rdesc + TLM_RING_DESC_OFF_HEAD, next_head);
        cache.fence_rw();
        self.lanes[lane_idx].head = next_head;
        true
    }

    /// Advances `ring[lane].tail` by up to `budget` records (bounded consumer drain
    /// matching `ClankerNPU/npu_tlm.c:153-172`). Returns the number of drained records.
    pub fn advance_ring_tail<M: MmioOps, C: CacheOps>(
        &mut self,
        mmio: &M,
        cache: &C,
        lane: u8,
        budget: u32,
    ) -> u32 {
        if !self.enabled || (lane as usize) >= TLM_LANES || budget == 0 {
            return 0;
        }
        let rdesc = Self::ring_desc_addr(lane);
        let head = mmio.read32(rdesc + TLM_RING_DESC_OFF_HEAD);
        let tail = mmio.read32(rdesc + TLM_RING_DESC_OFF_TAIL);
        let avail = head.wrapping_sub(tail);
        let drain = if avail > budget { budget } else { avail };
        if drain > 0 {
            mmio.write32(rdesc + TLM_RING_DESC_OFF_TAIL, tail.wrapping_add(drain));
            cache.fence_rw();
        }
        drain
    }

    /// Explicit producer path: records a `(lane, bytes)` telemetry sample into the
    /// uncached `0x441A0000..0x441A4000` DRAM ring (`{ts_cycle, (lane<<24)|meta, bytes, pkts}`),
    /// updates the per-lane summary descriptor (`0x441AB800`), and publishes the
    /// aggregate counters under the odd/even `agg_epoch` seqlock at `0x441AB400`.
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
        if lane_idx >= TLM_LANES {
            self.dropped_invalid_lane = self.dropped_invalid_lane.saturating_add(1);
            return false;
        }

        let ts = clock.mcycle();
        let (pkts_lo, bytes_lo) = {
            let state = &mut self.lanes[lane_idx];
            state.total_pkts = state.total_pkts.saturating_add(1);
            state.total_bytes = state.total_bytes.saturating_add(bytes as u64);
            state.last_ts_cycles = ts;
            (state.total_pkts as u32, state.total_bytes as u32)
        };

        // Push 4-word ClankerNPU `tlm_rec`: {ts_cycle, (lane<<24)|(epoch&0xFFFFFF), bytes, pkts_lo}
        let meta = self.epoch & 0x00FF_FFFF;
        let _ = self.push_ring_record(mmio, cache, lane, ts, meta, bytes, pkts_lo);

        let desc = regs::TLM_LANE_BASE + (lane as u32) * TLM_LANE_DESC_STRIDE;
        if lane == LANE_TX_ENET {
            mmio.write32(desc + TLM_LANE_OFF_TX_PKTS, pkts_lo);
            mmio.write32(desc + TLM_LANE_OFF_TX_BYTES, bytes_lo);
        } else {
            mmio.write32(desc + TLM_LANE_OFF_PKTS, pkts_lo);
            mmio.write32(desc + TLM_LANE_OFF_BYTES, bytes_lo);
        }
        mmio.write32(desc + TLM_LANE_OFF_SAMPLES, pkts_lo);

        // Sum aggregate rx/tx totals and ring_lost across all 16 lanes (matches `npu_tlm.c:135-197`)
        self.publish_ctl_aggregates(mmio, cache);
        true
    }

    fn publish_ctl_aggregates<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) {
        let mut rx_pkts = 0u64;
        let mut rx_bytes = 0u64;
        let mut tx_pkts = 0u64;
        let mut tx_bytes = 0u64;
        let mut total_lost = 0u64;
        let mut idx = 0usize;
        while idx < TLM_LANES {
            if idx == LANE_TX_ENET as usize {
                tx_pkts = tx_pkts.saturating_add(self.lanes[idx].total_pkts);
                tx_bytes = tx_bytes.saturating_add(self.lanes[idx].total_bytes);
            } else {
                rx_pkts = rx_pkts.saturating_add(self.lanes[idx].total_pkts);
                rx_bytes = rx_bytes.saturating_add(self.lanes[idx].total_bytes);
            }
            total_lost = total_lost.saturating_add(self.ring_lost[idx] as u64);
            idx += 1;
        }
        let odd_epoch = self.epoch.wrapping_add(1) | 1u32;
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH, odd_epoch);
        cache.fence_rw();
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_LOST_LO, total_lost as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_LOST_HI, (total_lost >> 32) as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_PKTS_LO, rx_pkts as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_PKTS_HI, (rx_pkts >> 32) as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_BYTES_LO, rx_bytes as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_BYTES_HI, (rx_bytes >> 32) as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_PKTS_LO, tx_pkts as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_PKTS_HI, (tx_pkts >> 32) as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_BYTES_LO, tx_bytes as u32);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_BYTES_HI, (tx_bytes >> 32) as u32);
        let hb = mmio.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HEARTBEAT).wrapping_add(1);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HEARTBEAT, hb);
        cache.fence_rw();
        self.epoch = odd_epoch.wrapping_add(1);
        mmio.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH, self.epoch);
        cache.fence_rw();
    }

    /// Reads the current snapshot for a lane without panicking.
    #[inline]
    pub fn lane_snapshot(&self, lane: u8) -> Option<TlmLaneSnapshot> {
        self.lanes.get(lane as usize).copied()
    }

    #[inline]
    pub fn lane_ring_lost(&self, lane: u8) -> u32 {
        match self.ring_lost.get(lane as usize) {
            Some(&v) => v,
            None => 0,
        }
    }

    #[inline]
    pub const fn dropped_invalid_lane(&self) -> u32 {
        self.dropped_invalid_lane
    }

    #[inline]
    pub const fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Publish an Eagle datapath X-ray snapshot into the uncached `TLM_CTL_BASE`
    /// (`0x441A_B400`) aggregate block under the odd/even `agg_epoch` seqlock.
    ///
    /// Byte offsets match Linux `airoha_npu.c` `NPU_TLM_CTL_*`:
    /// `heartbeat=0x30`, `rx_pkts=0x40/0x44`, `tx_pkts=0x50/0x54`,
    /// `rro_drop[0..23]=0x60+8*i` (u64, high word 0), `wm[0..7]=0x1A0+4*i`.
    /// Diagnostic slot mapping (Hart 0 cold tick):
    /// `rro_drop[0..23]` = host_in_drained, host_tx_sent, tx_ring_full,
    /// live_tx_cidx[0], live_tx_cidx[1], tx_kicks, txdone_reports, host_sw_tokens,
    /// txdone_host_forwarded, txdone_fwd_drops, out_txq_drained, out_mseg_drained,
    /// host_out_full, dma_addr_rejects, dma_copy_timeouts, bus_faults,
    /// ind_cmds, rxds_processed, pg_owner_timeouts, rro_budget_breaks,
    /// rx_refilled, pg_refilled, host_in_non_sw_frames,
    /// `(in_ring_size[0] << 16) | in_ring_size[1]`;
    /// `wm[0..7]` = in_ring_base[0], in_ring_base[1], out_ring_base[0],
    /// out_ring_base[1], txd_space[0], txdone_desc_base,
    /// last_host_in_pkt_phys, last_rejected_addr.
    #[cold]
    #[inline(never)]
    pub fn publish_eagle_snapshot<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        rx_pkts: u64,
        tx_pkts: u64,
        heartbeat: u32,
        diag_24: &[u32; 24],
        wm_8: &[u32; 8],
    ) {
        let ctl = regs::TLM_CTL_BASE;
        let cur = hal.read32(ctl + TLM_CTL_OFF_AGG_EPOCH);
        let odd = cur.wrapping_add(1) | 1;
        // Hart 6 is the single writer of TLM_CTL: preserve its existing byte-transfer and
        // ring-loss counters while refreshing the packet/diagnostic fields.
        let ring_lost_lo = hal.read32(ctl + TLM_CTL_OFF_RING_LOST_LO);
        let ring_lost_hi = hal.read32(ctl + TLM_CTL_OFF_RING_LOST_HI);
        let rx_bytes_lo = hal.read32(ctl + TLM_CTL_OFF_RX_BYTES_LO);
        let rx_bytes_hi = hal.read32(ctl + TLM_CTL_OFF_RX_BYTES_HI);
        let tx_bytes_lo = hal.read32(ctl + TLM_CTL_OFF_TX_BYTES_LO);
        let tx_bytes_hi = hal.read32(ctl + TLM_CTL_OFF_TX_BYTES_HI);

        hal.write32(ctl + TLM_CTL_OFF_AGG_EPOCH, odd);
        hal.fence_rw();

        hal.write32(ctl + TLM_CTL_OFF_HEARTBEAT, heartbeat);
        hal.write32(ctl + TLM_CTL_OFF_RING_LOST_LO, ring_lost_lo);
        hal.write32(ctl + TLM_CTL_OFF_RING_LOST_HI, ring_lost_hi);
        hal.write32(ctl + TLM_CTL_OFF_RX_PKTS_LO, rx_pkts as u32);
        hal.write32(ctl + TLM_CTL_OFF_RX_PKTS_HI, (rx_pkts >> 32) as u32);
        hal.write32(ctl + TLM_CTL_OFF_RX_BYTES_LO, rx_bytes_lo);
        hal.write32(ctl + TLM_CTL_OFF_RX_BYTES_HI, rx_bytes_hi);
        hal.write32(ctl + TLM_CTL_OFF_TX_PKTS_LO, tx_pkts as u32);
        hal.write32(ctl + TLM_CTL_OFF_TX_PKTS_HI, (tx_pkts >> 32) as u32);
        hal.write32(ctl + TLM_CTL_OFF_TX_BYTES_LO, tx_bytes_lo);
        hal.write32(ctl + TLM_CTL_OFF_TX_BYTES_HI, tx_bytes_hi);

        let mut i = 0u32;
        while i < TLM_DROP_SLOTS {
            let v = match diag_24.get(i as usize) {
                Some(&d) => d,
                None => 0,
            };
            let off = TLM_CTL_OFF_AGG_DROP + i * 8;
            hal.write32(ctl + off, v);
            hal.write32(ctl + off + 4, 0);
            i += 1;
        }
        let mut w = 0u32;
        while w < 8 {
            let v = match wm_8.get(w as usize) {
                Some(&v) => v,
                None => 0,
            };
            hal.write32(ctl + TLM_CTL_OFF_WM + w * 4, v);
            w += 1;
        }
        hal.fence_rw();

        let even = odd.wrapping_add(1);
        self.epoch = even;
        hal.write32(ctl + TLM_CTL_OFF_AGG_EPOCH, even);
        hal.fence_rw();
    }

    /// Aggregate `(total_pkts, total_bytes, epoch)` across all 16 telemetry lanes for T6 Blackbox snapshots.
    pub fn summary_totals(&self) -> (u64, u64, u32) {
        let mut pkts = 0u64;
        let mut bytes = 0u64;
        let mut i = 0usize;
        while i < TLM_LANES {
            pkts = pkts.saturating_add(self.lanes[i].total_pkts);
            bytes = bytes.saturating_add(self.lanes[i].total_bytes);
            i += 1;
        }
        (pkts, bytes, self.epoch)
    }

    /// Lock-free, alias-free seqlock reader for aggregate telemetry counters in uncached
    /// `TLM_CTL_BASE` (`0x441A_B400`).
    ///
    /// Uses the odd/even `agg_epoch` (`+0x2C`) seqlock protocol with explicit `fence_rw()`
    /// ordering barriers on RV32 so Hart 0 (or any non-Hart-6 reader) can read consistent
    /// 64-bit counters without forming `&TlmRing` concurrently with Hart 6's `&mut TlmRing`
    /// and without RV32 64-bit torn reads.
    pub fn read_summary_from_uncached_ctl<H: MmioOps + CacheOps>(hal: &H) -> TlmSummary {
        if hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_MAGIC) != TLM_MAGIC {
            return TlmSummary::EMPTY;
        }
        let mut attempt = 0u32;
        while attempt < TLM_SEQLOCK_MAX_RETRIES {
            let ep1 = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH);
            if (ep1 & 1) != 0 {
                attempt += 1;
                continue;
            }
            // Acquire-side ordering barrier: ensure payload reads occur strictly after `ep1`.
            hal.fence_rw();
            let ring_lost_lo = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_LOST_LO);
            let ring_lost_hi = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_LOST_HI);
            let rx_pkts_lo = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_PKTS_LO);
            let rx_pkts_hi = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_PKTS_HI);
            let rx_bytes_lo = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_BYTES_LO);
            let rx_bytes_hi = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_BYTES_HI);
            let tx_pkts_lo = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_PKTS_LO);
            let tx_pkts_hi = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_PKTS_HI);
            let tx_bytes_lo = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_BYTES_LO);
            let tx_bytes_hi = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_BYTES_HI);
            // Release-side read barrier: ensure all payload reads complete before re-reading `ep2`.
            hal.fence_rw();
            let ep2 = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH);
            if ep1 == ep2 {
                let rx_pkts = (rx_pkts_lo as u64) | ((rx_pkts_hi as u64) << 32);
                let rx_bytes = (rx_bytes_lo as u64) | ((rx_bytes_hi as u64) << 32);
                let tx_pkts = (tx_pkts_lo as u64) | ((tx_pkts_hi as u64) << 32);
                let tx_bytes = (tx_bytes_lo as u64) | ((tx_bytes_hi as u64) << 32);
                let ring_lost = (ring_lost_lo as u64) | ((ring_lost_hi as u64) << 32);
                return TlmSummary {
                    total_pkts: rx_pkts.saturating_add(tx_pkts),
                    total_bytes: rx_bytes.saturating_add(tx_bytes),
                    epoch: ep1,
                    rx_pkts,
                    rx_bytes,
                    tx_pkts,
                    tx_bytes,
                    ring_lost,
                    consistent: true,
                };
            }
            attempt += 1;
        }
        TlmSummary::EMPTY
    }

    /// Alias-free per-lane SPSC ring event producer for non-Hart-6 cores (Hart 0/1/5/7).
    ///
    /// Operates strictly on the caller's dedicated SPSC lane in uncached `TLM_CTL_BASE`
    /// and `TLM_RING_UNCACHED_BASE` without borrowing `&mut TlmRing`.
    pub fn push_event_uncached<M: MmioOps, C: CacheOps, T: CycleCounter>(
        mmio: &M,
        cache: &C,
        clock: &T,
        lane: u8,
        meta: u32,
        a: u32,
        b: u32,
    ) -> bool {
        if (lane as usize) >= TLM_LANES {
            return false;
        }
        if mmio.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_MAGIC) != TLM_MAGIC {
            return false;
        }
        let rdesc = Self::ring_desc_addr(lane);
        let head = mmio.read32(rdesc + TLM_RING_DESC_OFF_HEAD);
        let tail = mmio.read32(rdesc + TLM_RING_DESC_OFF_TAIL);
        if head.wrapping_sub(tail) >= TLM_SLOTS_PER_LANE as u32 {
            let lost = mmio.read32(rdesc + TLM_RING_DESC_OFF_LOST).wrapping_add(1);
            mmio.write32(rdesc + TLM_RING_DESC_OFF_LOST, lost);
            cache.fence_rw();
            return false;
        }
        let ts = clock.mcycle();
        let slot = head & ((TLM_SLOTS_PER_LANE as u32) - 1);
        let rec_addr = Self::ring_rec_addr(lane, slot);
        let packed_meta = ((lane as u32) << 24) | (meta & 0x00FF_FFFF);

        mmio.write32(rec_addr, ts);
        mmio.write32(rec_addr + 4, packed_meta);
        mmio.write32(rec_addr + 8, a);
        mmio.write32(rec_addr + 12, b);
        cache.fence_rw();

        mmio.write32(rdesc + TLM_RING_DESC_OFF_HEAD, head.wrapping_add(1));
        cache.fence_rw();
        true
    }

    /// Alias-free per-lane telemetry sampler for non-Hart-6 cores (Hart 0/1/5/7).
    ///
    /// Updates only the caller's dedicated SPSC lane descriptor (`TLM_LANE_BASE + lane * 256`)
    /// and ring buffer (`TLM_RING_UNCACHED_BASE`) without forming `&mut TlmRing`.
    pub fn sample_lane_uncached<M: MmioOps, C: CacheOps, T: CycleCounter>(
        mmio: &M,
        cache: &C,
        clock: &T,
        lane: u8,
        bytes: u32,
    ) -> bool {
        if (lane as usize) >= TLM_LANES {
            return false;
        }
        if mmio.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_MAGIC) != TLM_MAGIC {
            return false;
        }
        let desc = regs::TLM_LANE_BASE + (lane as u32) * TLM_LANE_DESC_STRIDE;
        let (pkts_off, bytes_off) = if lane == LANE_TX_ENET {
            (TLM_LANE_OFF_TX_PKTS, TLM_LANE_OFF_TX_BYTES)
        } else {
            (TLM_LANE_OFF_PKTS, TLM_LANE_OFF_BYTES)
        };
        let next_pkts = mmio.read32(desc + pkts_off).wrapping_add(1);
        let next_bytes = mmio.read32(desc + bytes_off).wrapping_add(bytes);
        let _ = Self::push_event_uncached(mmio, cache, clock, lane, 0, bytes, next_pkts);
        mmio.write32(desc + pkts_off, next_pkts);
        mmio.write32(desc + bytes_off, next_bytes);
        mmio.write32(desc + TLM_LANE_OFF_SAMPLES, next_pkts);
        cache.fence_rw();
        true
    }

    /// Hart 6 single-writer aggregator: reads all 7 uncached per-lane SPSC descriptors
    /// (populated by non-Hart-6 `sample_lane_uncached` producers) and publishes the
    /// combined 64-bit aggregate totals into `TLM_CTL_BASE` under Hart 6's exclusive
    /// odd/even `agg_epoch` seqlock.
    pub fn sync_ctl_from_uncached_lanes<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) {
        if mmio.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_MAGIC) != TLM_MAGIC {
            return;
        }
        cache.fence_rw();
        let mut i = 0usize;
        while i < TLM_LANES {
            let desc = regs::TLM_LANE_BASE + (i as u32) * TLM_LANE_DESC_STRIDE;
            let (pkts_off, bytes_off) = if i as u8 == LANE_TX_ENET {
                (TLM_LANE_OFF_TX_PKTS, TLM_LANE_OFF_TX_BYTES)
            } else {
                (TLM_LANE_OFF_PKTS, TLM_LANE_OFF_BYTES)
            };
            let cur_pkts_lo = mmio.read32(desc + pkts_off);
            let cur_bytes_lo = mmio.read32(desc + bytes_off);
            let delta_pkts = cur_pkts_lo.wrapping_sub(self.lanes[i].total_pkts as u32) as u64;
            let delta_bytes = cur_bytes_lo.wrapping_sub(self.lanes[i].total_bytes as u32) as u64;
            self.lanes[i].total_pkts = self.lanes[i].total_pkts.saturating_add(delta_pkts);
            self.lanes[i].total_bytes = self.lanes[i].total_bytes.saturating_add(delta_bytes);
            let rdesc = Self::ring_desc_addr(i as u8);
            self.ring_lost[i] = mmio.read32(rdesc + TLM_RING_DESC_OFF_LOST);
            i += 1;
        }
        self.publish_ctl_aggregates(mmio, cache);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use core::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use npu_hal_iface::{regs, CacheOps, CycleCounter, MmioOps};

    use super::*;

    struct TestHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        cycles: Cell<u32>,
    }

    impl TestHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(0),
            }
        }
    }

    impl MmioOps for TestHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.mem.borrow_mut().insert(addr, val);
        }
    }

    impl CacheOps for TestHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    impl CycleCounter for TestHal {
        fn mcycle(&self) -> u32 {
            self.cycles.get()
        }
    }

    #[test]
    fn test_read_summary_from_uncached_ctl_seqlock_and_64bit_consistency() {
        let hal = TestHal::new();
        // Uninitialized ctl page -> empty & inconsistent.
        assert!(!TlmRing::read_summary_from_uncached_ctl(&hal).consistent);

        let mut tlm = TlmRing::new();
        tlm.init(&hal, &hal);
        assert!(tlm.tlm_sample(&hal, &hal, &hal, LANE_RX_ENET, 1500));
        assert!(tlm.tlm_sample(&hal, &hal, &hal, LANE_TX_ENET, 512));

        let snap = TlmRing::read_summary_from_uncached_ctl(&hal);
        assert!(snap.consistent);
        assert_eq!(snap.rx_pkts, 1);
        assert_eq!(snap.rx_bytes, 1500);
        assert_eq!(snap.tx_pkts, 1);
        assert_eq!(snap.tx_bytes, 512);
        assert_eq!(snap.total_pkts, 2);
        assert_eq!(snap.total_bytes, 2012);
        assert_eq!(snap.epoch, 4);
        assert_eq!(snap.as_tuple(), tlm.summary_totals());

        // Simulate 64-bit high-word values to confirm full 64-bit reassembly.
        hal.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_BYTES_HI, 0x0000_0002);
        hal.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_BYTES_LO, 0x0000_0010);
        let snap64 = TlmRing::read_summary_from_uncached_ctl(&hal);
        assert!(snap64.consistent);
        assert_eq!(snap64.rx_bytes, (2u64 << 32) | 0x10);

        // Simulate writer in-progress (odd agg_epoch) -> bounded retry returns EMPTY (consistent=false).
        hal.write32(regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH, 5);
        let odd_snap = TlmRing::read_summary_from_uncached_ctl(&hal);
        assert!(!odd_snap.consistent);
        assert_eq!(odd_snap, TlmSummary::EMPTY);

        // Simulate torn read where agg_epoch changes mid-read -> retries until stable.
        struct TornHal {
            inner: TestHal,
            epoch_reads: Cell<u32>,
        }
        impl MmioOps for TornHal {
            fn read32(&self, addr: u32) -> u32 {
                if addr == regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH {
                    let n = self.epoch_reads.get();
                    self.epoch_reads.set(n + 1);
                    return match n {
                        0 => 6, // ep1 attempt 0
                        1 => 8, // ep2 attempt 0 -> mismatch (torn!)
                        _ => 8, // attempt 1 stable
                    };
                }
                self.inner.read32(addr)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.inner.write32(addr, val);
            }
        }
        impl CacheOps for TornHal {
            fn fence_rw(&self) {}
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        }
        let torn = TornHal {
            inner: hal,
            epoch_reads: Cell::new(0),
        };
        let recovered = TlmRing::read_summary_from_uncached_ctl(&torn);
        assert!(recovered.consistent);
        assert_eq!(recovered.epoch, 8);
        assert_eq!(torn.epoch_reads.get(), 4);
    }

    #[test]
    fn test_sample_lane_uncached_alias_free_producer() {
        let hal = TestHal::new();
        let mut tlm = TlmRing::new();
        tlm.init(&hal, &hal);
        hal.cycles.set(4242);

        assert!(TlmRing::sample_lane_uncached(&hal, &hal, &hal, LANE_TUNNEL_H5, 256));
        assert!(TlmRing::sample_lane_uncached(&hal, &hal, &hal, LANE_TUNNEL_H5, 128));
        assert!(TlmRing::sample_lane_uncached(&hal, &hal, &hal, LANE_TX_ENET, 512));
        assert!(!TlmRing::sample_lane_uncached(&hal, &hal, &hal, 99, 64));

        let desc = regs::TLM_LANE_BASE + (LANE_TUNNEL_H5 as u32) * TLM_LANE_DESC_STRIDE;
        assert_eq!(hal.read32(desc + TLM_LANE_OFF_PKTS), 2);
        assert_eq!(hal.read32(desc + TLM_LANE_OFF_BYTES), 384);
        assert_eq!(hal.read32(desc + TLM_LANE_OFF_SAMPLES), 2);
        let rdesc = regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_DESC_BASE + (LANE_TUNNEL_H5 as u32) * 16;
        assert_eq!(hal.read32(rdesc + TLM_RING_DESC_OFF_HEAD), 2);

        // Hart 6 single-writer rolls up uncached per-lane SPSC descriptors into TLM_CTL seqlock,
        // and Hart 0 reads the exact aggregated 64-bit summary without aliasing `&TlmRing`.
        tlm.sync_ctl_from_uncached_lanes(&hal, &hal);
        let snap = TlmRing::read_summary_from_uncached_ctl(&hal);
        assert!(snap.consistent);
        assert_eq!(snap.rx_pkts, 2);
        assert_eq!(snap.rx_bytes, 384);
        assert_eq!(snap.tx_pkts, 1);
        assert_eq!(snap.tx_bytes, 512);
        assert_eq!(snap.total_pkts, 3);
        assert_eq!(snap.total_bytes, 896);
    }

    #[test]
    fn test_publish_eagle_snapshot_exact_offsets_and_even_epoch() {
        let hal = TestHal::new();
        let mut tlm = TlmRing::new();
        tlm.init(&hal, &hal);
        let mut diag = [0u32; 24];
        let mut i = 0usize;
        while i < 24 {
            diag[i] = 0x1000 + i as u32;
            i += 1;
        }
        let mut wm = [0u32; 8];
        let mut w = 0usize;
        while w < 8 {
            wm[w] = 0x2000 + w as u32;
            w += 1;
        }
        let ctl = regs::TLM_CTL_BASE;
        // Preserve Hart 6's existing byte/ring-loss counters across the publish.
        hal.write32(ctl + TLM_CTL_OFF_RX_BYTES_LO, 0x1122_3344);
        hal.write32(ctl + TLM_CTL_OFF_RX_BYTES_HI, 0x5);
        hal.write32(ctl + TLM_CTL_OFF_TX_BYTES_LO, 0x5566_7788);
        hal.write32(ctl + TLM_CTL_OFF_TX_BYTES_HI, 0x6);
        hal.write32(ctl + TLM_CTL_OFF_RING_LOST_LO, 0x99);
        hal.write32(ctl + TLM_CTL_OFF_RING_LOST_HI, 0);
        tlm.publish_eagle_snapshot(&hal, 0x1_0000_0002, 0x3, 0x42, &diag, &wm);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_AGG_EPOCH) & 1, 0);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_AGG_EPOCH), 2);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_HEARTBEAT), 0x42);
        assert_eq!(hal.read32(ctl + 0x40), 2);
        assert_eq!(hal.read32(ctl + 0x44), 1);
        assert_eq!(hal.read32(ctl + 0x50), 3);
        assert_eq!(hal.read32(ctl + 0x54), 0);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_RX_BYTES_LO), 0x1122_3344);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_RX_BYTES_HI), 0x5);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_TX_BYTES_LO), 0x5566_7788);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_TX_BYTES_HI), 0x6);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_RING_LOST_LO), 0x99);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_RING_LOST_HI), 0);
        let mut i = 0u32;
        while i < 24 {
            assert_eq!(hal.read32(ctl + 0x60 + i * 8), diag[i as usize]);
            assert_eq!(hal.read32(ctl + 0x60 + i * 8 + 4), 0);
            i += 1;
        }
        let mut w = 0u32;
        while w < 8 {
            assert_eq!(hal.read32(ctl + 0x1a0 + w * 4), wm[w as usize]);
            w += 1;
        }
        let snap = TlmRing::read_summary_from_uncached_ctl(&hal);
        assert!(snap.consistent);
        assert_eq!(snap.rx_pkts, 0x1_0000_0002);
        assert_eq!(snap.tx_pkts, 3);
        assert_eq!(snap.epoch, 2);
        assert_eq!(snap.rx_bytes, (0x5u64 << 32) | 0x1122_3344);
        assert_eq!(snap.tx_bytes, (0x6u64 << 32) | 0x5566_7788);
        assert_eq!(snap.ring_lost, 0x99);

        // A second publish advances the even epoch by two and updates counters.
        tlm.publish_eagle_snapshot(&hal, 7, 9, 0x43, &diag, &wm);
        assert_eq!(hal.read32(ctl + TLM_CTL_OFF_AGG_EPOCH), 4);
        assert_eq!(hal.read32(ctl + 0x40), 7);
        assert_eq!(hal.read32(ctl + 0x50), 9);
    }

}
