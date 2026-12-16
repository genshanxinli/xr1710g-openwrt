//! Hart2 `ETXF`: S0 Eagle Wi-Fi TX Fast Path (`NPUTX=0` / `NPUTX=1` dual mode).
//!
//! Mirrors `ClankerNPU`: `npu_wifi_eagle_dp.c` (`eagle_etxf_*`, `tx_ring_fill_fast`,
//! `tx_ring_push_n`, `tdma_to_wifi`).
//!
//! Strict S0 invariants:
//! - `#![no_std]`, `#![forbid(unsafe_code)]`, **zero panics**, **zero mul/div**.
//! - Power-of-2 ring masks (`0x1FF` Band 0 / `0x3FF` Band 1 / `0x3FF` TDMA RX) eliminate
//!   all out-of-bounds branches.
//! - Dual mode:
//!   - `NpuTxMode::RxOnly` (`NPUTX=0`, `-DEAGLE_NO_TX_PUSH`): **never** pushes to Wi-Fi TX
//!     ring or kicks TX doorbells (returns `0`; stages only).
//!   - `NpuTxMode::FullOffload` (`NPUTX=1`): runs both host-staged TX and TDMA->Wi-Fi
//!     fast path through eMLSR + STA-QLimit/AQM + two-layer 256 B TXD + 16 B TX ring.
//! - **1 status read per batch, 0 added per-frame MMIO**: `MIB13` `StaQCfg` is snapshotted
//!   once per batch and `DIDX` is cached in `dma_idx[band]`, only refreshed when cached
//!   ring room drops below `EAGLE_TX_RING_ROOM`.

use npu_hal_iface::{CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexOps, MmioOps};
use npu_qos_aqm::{StaQCfg, StaQEngine, StaQMode};

use crate::bufid::TxTokenPool;
use crate::emlsr::{emlsr_lookup_fast, EmlsrRoute, EmlsrTable};

/// MT7996 TX ring sizes (power of 2) and masks.
pub const EAGLE_TX_RING0_SIZE: u32 = 512;
pub const EAGLE_TX_RING0_MASK: u32 = EAGLE_TX_RING0_SIZE - 1; // 0x1FF
pub const EAGLE_TX_RING1_SIZE: u32 = 1_024;
pub const EAGLE_TX_RING1_MASK: u32 = EAGLE_TX_RING1_SIZE - 1; // 0x3FF

/// Minimum free descriptors kept as safety margin (`npu_wifi_eagle_dp.c`).
pub const EAGLE_TX_RING_ROOM: u32 = 5;

/// Host-staged TX batch budget and TXD control word.
pub const EAGLE_TX_HOST_BUDGET: u32 = 32;
pub const EAGLE_TX_DESC_CTRL: u32 = 0x004C_4048;

/// Packet buffer geometry (`192 B` headroom, `2048 B` stride) and TXD slot stride (`256 B`).
pub const EAGLE_PKT_HEADROOM: u32 = 192;
pub const EAGLE_PKT_BUF_SHIFT: u32 = 11;
pub const EAGLE_TXD_SLOT_SHIFT: u32 = 8; // 256 B per token slot

/// TDMA RX ring registers and size (`2 × 1024 × 32 B`).
pub const TDMA_RX_BASE_PTR0: u32 = 0x1FB5_0900;
pub const TDMA_RX_BASE_PTR1: u32 = 0x1FB5_0910;
pub const TDMA_RX_RING_SIZE: u32 = 1_024;
pub const TDMA_RX_RING_MASK: u32 = TDMA_RX_RING_SIZE - 1; // 0x3FF
pub const TDMA_DESC_REARM_WORD1: u32 = 0x0000_0800;

/// Host staged TX ring (`512 × 16 B`).
pub const HOST_STAGED_RING_SIZE: u32 = 512;
pub const HOST_STAGED_RING_MASK: u32 = HOST_STAGED_RING_SIZE - 1;

/// Token batch size per TDMA->Wi-Fi kick (`npu_wifi_eagle_dp.c`).
pub const TDMA_TX_TOKEN_BATCH: usize = 8;

const _: () = {
    assert!(EAGLE_TX_RING0_SIZE.is_power_of_two());
    assert!(EAGLE_TX_RING1_SIZE.is_power_of_two());
    assert!(TDMA_RX_RING_SIZE.is_power_of_two());
    assert!(HOST_STAGED_RING_SIZE.is_power_of_two());
};

/// Eagle TX datapath operating mode (`NPUTX=0` vs `NPUTX=1`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NpuTxMode {
    /// `NPUTX=0` (`-DEAGLE_NO_TX_PUSH`): never pushes to Wi-Fi TX rings or kicks TX doorbells.
    RxOnly,
    /// `NPUTX=1`: Full NPU TX offload (host-staged + TDMA->Wi-Fi fast path).
    FullOffload,
}

/// Hardware configuration for Hart2 `ETXF`.
#[derive(Copy, Clone, Debug)]
pub struct EtxfConfig {
    pub mode: NpuTxMode,
    /// Validated PCIe HIF MMIO base for Band 0 & Band 1 TX ring doorbells.
    pub hif_base: HifMmioBase,
    /// Offsets from `hif_base` to Band 0 / Band 1 TX ring register blocks (`+0x08 CIDX`, `+0x0C DIDX`).
    pub tx_ring_reg_off: [u32; 2],
    /// DRAM bases of Band 0 (`512 × 16 B`) & Band 1 (`1024 × 16 B`) TX descriptor rings.
    pub tx_ring_desc_base: [u32; 2],
    /// DRAM bases of Band 0 (`512 × 256 B`) & Band 1 (`1024 × 256 B`) fast-path TXD spaces
    /// (`npu_wifi_eagle_dp.c`: `eagle_tx_buf_space_pg[band]`, indexed by `cpu << 8`).
    pub tx_buf_space_pg: [u32; 2],
    /// DRAM base of Hart3 host-in TXD staging pool (`13312 × 256 B`, indexed by `tok << 8`,
    /// holding the 76 B host TXD copied by Hart3 `drain_host_in`; `0` skips copy).
    pub txd_pool_base: u32,
    /// DRAM bases of TDMA RX descriptor rings 0 & 1 (`1024 × 32 B` each).
    pub tdma_rx_desc_base: [u32; 2],
    /// MMIO bases of TDMA RX ring registers (`TDMA_RX_BASE_PTR0`, `TDMA_RX_BASE_PTR1`).
    pub tdma_rx_reg_base: [u32; 2],
    /// Host-staged TX queue (`+0 head`, `+4 tail`, `+8 entries[512 × 16 B]`).
    pub host_staged_base: u32,
    /// Compact 24 KiB STA-QLimit / AQM (`type 41`) base (`0` disables).
    pub sta_q41_base: u32,
    /// Type 28 token-to-WCID overlay base (`13312 × u16`).
    pub buf_state_base: u32,
    /// AQM operating mode (`FrameLimit`, `DelayLimit`, `Hybrid`).
    pub aqm_mode: StaQMode,
    /// Shared eMLSR lookup table (`0x441A_5000` / `0x441A_7000`).
    pub emlsr: EmlsrTable,
    /// TX token pool (`13,312` tokens).
    pub token_pool: TxTokenPool,
}

/// Cumulative counters for Hart2 `ETXF`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EtxfStats {
    pub host_tx_sent: u32,
    pub tdma_tx_sent: u32,
    pub tx_ring_full: u32,
    pub token_empty: u32,
    pub emlsr_paused: u32,
    pub emlsr_rerouted: u32,
    pub aqm_dropped: u32,
    pub aqm_ecn_marked: u32,
    pub didx_refreshes: u32,
    pub kicks: u32,
}

/// Runtime state of Hart2 `ETXF` (fits cleanly in registers / local SRAM).
#[derive(Copy, Clone, Debug)]
pub struct EtxfState {
    /// Software producer index (`CIDX`) for Band 0 & Band 1 TX rings.
    pub tx_cidx: [u32; 2],
    /// Cached hardware consumer index (`DIDX`) for Band 0 & Band 1 TX rings.
    pub tx_dma_cached: [u32; 2],
    /// Software consumer index for TDMA RX rings 0 & 1.
    pub tdma_idx: [u32; 2],
    /// Per-Hart STA-QLimit / AQM engine.
    pub sta_q: StaQEngine,
    /// Cumulative statistics.
    pub stats: EtxfStats,
}

impl EtxfState {
    #[inline(always)]
    pub const fn new(rng_seed: u32) -> Self {
        Self {
            tx_cidx: [0, 0],
            tx_dma_cached: [0, 0],
            tdma_idx: [0, 0],
            sta_q: StaQEngine::new(rng_seed),
            stats: EtxfStats {
                host_tx_sent: 0,
                tdma_tx_sent: 0,
                tx_ring_full: 0,
                token_empty: 0,
                emlsr_paused: 0,
                emlsr_rerouted: 0,
                aqm_dropped: 0,
                aqm_ecn_marked: 0,
                didx_refreshes: 0,
                kicks: 0,
            },
        }
    }

    #[inline(always)]
    const fn band_mask(band: usize) -> u32 {
        if (band & 1) == 0 {
            EAGLE_TX_RING0_MASK
        } else {
            EAGLE_TX_RING1_MASK
        }
    }

    /// Compute cached free room in `band` TX ring using power-of-2 mask (zero branches, zero MMIO).
    #[inline(always)]
    fn cached_room(&self, band: usize) -> u32 {
        let b = band & 1;
        let mask = Self::band_mask(b);
        let used = self.tx_cidx[b].wrapping_sub(self.tx_dma_cached[b]) & mask;
        mask.wrapping_sub(used)
    }

    /// Ensure at least `needed + EAGLE_TX_RING_ROOM` slots exist in `band` TX ring.
    /// Reads hardware `DIDX` ONLY if cached room is insufficient (zero added per-frame MMIO).
    #[inline(always)]
    fn ensure_tx_room<H: DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        band: usize,
        needed: u32,
    ) -> bool {
        let b = band & 1;
        let want = needed.wrapping_add(EAGLE_TX_RING_ROOM);
        if self.cached_room(b) >= want {
            return true;
        }
        if let Some(reg_base) = cfg.hif_base.offset(cfg.tx_ring_reg_off[b]) {
            let mask = Self::band_mask(b);
            self.tx_dma_cached[b] = hal.ring_read_didx(reg_base) & mask;
            self.stats.didx_refreshes = self.stats.didx_refreshes.wrapping_add(1);
        }
        self.cached_room(b) >= want
    }

    /// Two-layer MT7996 TX fill (`npu_wifi_eagle_dp.c:194-205`, `eagle_tx_ring_fill_fast`):
    /// 1. Populate 256 B TXD slot at `tx_buf_space_pg[band] + (cpu << 8)`:
    ///    - `txd + 32` (`+0x20`) = `((tok as u32) << 16) | 0x80`
    ///    - `txd + 36` (`+0x24`) = `(((w0 >> 14) & 0x7FF) << 8) | ((w2 >> 24) & 0x7F) | 0x0100_0000`
    ///    - `txd + 40` (`+0x28`) = `pkt_buf`
    ///    - `txd + 64` (`+0x40`) = `pkt_len`
    /// 2. Write 16 B TX ring descriptor at `tx_ring_desc_base[band] + (cpu << 4)`:
    ///    - `desc + 0` = `(txd & 0x3FFF_FFFF) | 0x8000_0000`
    ///    - `desc + 8` = `pkt_buf`
    ///    - `fence_rw()` (`npu_fence()`)
    ///    - `desc + 4` = `EAGLE_TX_DESC_CTRL` (`0x004C_4048`)
    #[inline(always)]
    pub fn tx_ring_fill_fast<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        band: usize,
        pkt_buf: u32,
        pkt_len: u32,
        w0: u32,
        w2: u32,
        tok: u16,
    ) -> bool {
        let b = band & 1;
        let ring = cfg.tx_ring_desc_base[b];
        let txd_base = cfg.tx_buf_space_pg[b];
        if ring == 0 || txd_base == 0 {
            return false;
        }
        let mask = Self::band_mask(b);
        let cpu = self.tx_cidx[b] & mask;
        let desc = ring.wrapping_add(cpu << 4);
        let txd = txd_base.wrapping_add(cpu << EAGLE_TXD_SLOT_SHIFT);

        hal.write32(txd.wrapping_add(32), ((tok as u32) << 16) | 0x80);
        hal.write32(
            txd.wrapping_add(36),
            (((w0 >> 14) & 0x7FF) << 8) | ((w2 >> 24) & 0x7F) | 0x0100_0000,
        );
        hal.write32(txd.wrapping_add(40), pkt_buf);
        hal.write32(txd.wrapping_add(64), pkt_len);

        let phys = (txd & 0x3FFF_FFFF) | 0x8000_0000;
        hal.write32(desc, phys);
        hal.write32(desc.wrapping_add(8), pkt_buf);
        hal.fence_rw();
        hal.write32(desc.wrapping_add(4), EAGLE_TX_DESC_CTRL);

        self.tx_cidx[b] = cpu.wrapping_add(1) & mask;
        true
    }

    /// Push a host-staged frame preserving its 76 B (`EAGLE_TXD_BYTES`) host-built TXD
    /// (`npu_wifi_eagle_dp.c:1714-1745`: `eagle_tx_ring_push`).
    ///
    /// Copies all 19 `u32` words (`76 B`) from `cfg.txd_pool_base + (tok << 8)` into
    /// `txd = cfg.tx_buf_space_pg[b] + (cpu << 8)`, patches only token/buf/len per C
    /// lines 1720-1730 (preserving TXP version/BSS/rate/flags in offsets 0..31, 36..39,
    /// 44..63, 68..75), then writes `desc+0 = phys`, `desc+8 = pkt_buf`, `desc+12 = 0`,
    /// `fence_rw()`, `desc+4 = EAGLE_TX_DESC_CTRL`.
    #[inline(never)]
    pub fn tx_ring_push_host_txd<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        band: usize,
        pkt_buf: u32,
        pkt_len: u32,
        tok: u16,
    ) -> bool {
        let b = band & 1;
        let ring = cfg.tx_ring_desc_base[b];
        let txd_base = cfg.tx_buf_space_pg[b];
        if ring == 0 || txd_base == 0 {
            return false;
        }
        let mask = Self::band_mask(b);
        let cpu = self.tx_cidx[b] & mask;
        let desc = ring.wrapping_add(cpu << 4);
        let txd = txd_base.wrapping_add(cpu << EAGLE_TXD_SLOT_SHIFT);

        if cfg.txd_pool_base != 0 {
            let src = cfg.txd_pool_base.wrapping_add((tok as u32) << EAGLE_TXD_SLOT_SHIFT);
            let mut w = 0u32;
            while w < crate::hart3_ec3l::EAGLE_TXD_WORDS {
                let off = w << 2;
                let v = hal.read32(src.wrapping_add(off));
                hal.write32(txd.wrapping_add(off), v);
                w += 1;
            }
        }

        // Exact C `eagle_tx_ring_push` token/buf/len patch (`npu_wifi_eagle_dp.c:1720-1730`).
        if (hal.read32(txd.wrapping_add(28)) & (1u32 << 27)) != 0 {
            hal.write32(txd.wrapping_add(32), (tok as u32) | 0x8000);
            hal.write32(txd.wrapping_add(40), pkt_buf);
        } else {
            hal.write32(txd.wrapping_add(40), pkt_buf);
            hal.write16(txd.wrapping_add(34), tok);
            hal.write16(txd.wrapping_add(64), pkt_len as u16);
        }

        let phys = (txd & 0x3FFF_FFFF) | 0x8000_0000;
        hal.write32(desc, phys);
        hal.write32(desc.wrapping_add(8), pkt_buf);
        hal.write32(desc.wrapping_add(12), 0);
        hal.fence_rw();
        hal.write32(desc.wrapping_add(4), EAGLE_TX_DESC_CTRL);

        self.tx_cidx[b] = cpu.wrapping_add(1) & mask;
        true
    }

    /// Kick `band` TX ring doorbell once for the batch.
    #[inline(always)]
    fn kick_tx_band<H: DmaRingOps>(&mut self, hal: &H, cfg: &EtxfConfig, band: usize) {
        let b = band & 1;
        if let Some(reg_base) = cfg.hif_base.offset(cfg.tx_ring_reg_off[b]) {
            hal.ring_write_cidx(reg_base, self.tx_cidx[b]);
            self.stats.kicks = self.stats.kicks.wrapping_add(1);
        }
    }

    /// Drain host-staged TX ring (`512 × 16 B`) up to `EAGLE_TX_HOST_BUDGET` (`NPUTX=1`).
    /// Applies eMLSR lookup, batch-snapshotted STA-QLimit/AQM, `record_sent`, and `on_tx_sent`.
    #[inline(never)]
    fn drain_host_staged<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        sta_cfg: &StaQCfg,
    ) -> u32 {
        if cfg.host_staged_base == 0 {
            return 0;
        }
        let mut head = hal.read32(cfg.host_staged_base) & HOST_STAGED_RING_MASK;
        let tail = hal.read32(cfg.host_staged_base.wrapping_add(4)) & HOST_STAGED_RING_MASK;
        if head == tail {
            return 0;
        }
        hal.rmb();

        let mut consumed = 0u32;
        let mut pushed = 0u32;
        let mut touched = [false; 2];

        while head != tail && consumed < EAGLE_TX_HOST_BUDGET {
            let e = cfg.host_staged_base.wrapping_add(8).wrapping_add(head << 4);
            let pkt_addr = hal.read32(e);
            let pkt_len = hal.read32(e.wrapping_add(4)) & 0xFFFF;
            let tok = (hal.read32(e.wrapping_add(8)) & 0xFFFF) as u16;
            let meta = hal.read32(e.wrapping_add(12));
            let wcid = (meta & 0x07FF) as u16;
            let mut band = ((meta >> 16) & 1) as usize;

            // 1. eMLSR O(1) lookup (`0x441A_5000`).
            match emlsr_lookup_fast(hal, &cfg.emlsr, wcid) {
                EmlsrRoute::Pass => {}
                EmlsrRoute::Pause { .. } => {
                    self.stats.emlsr_paused = self.stats.emlsr_paused.wrapping_add(1);
                    let _ = cfg.token_pool.free_batch(hal, &[tok]);
                    head = head.wrapping_add(1) & HOST_STAGED_RING_MASK;
                    consumed += 1;
                    continue;
                }
                EmlsrRoute::Reroute { target_band, .. } => {
                    band = (target_band & 1) as usize;
                    self.stats.emlsr_rerouted = self.stats.emlsr_rerouted.wrapping_add(1);
                }
            }

            // 2. STA-QLimit / AQM check (uses batch-snapshotted `sta_cfg`).
            let decision = self
                .sta_q
                .check_enqueue(hal, sta_cfg, wcid, pkt_addr, pkt_len);
            if decision.is_drop() {
                self.stats.aqm_dropped = self.stats.aqm_dropped.wrapping_add(1);
                let _ = cfg.token_pool.free_batch(hal, &[tok]);
                head = head.wrapping_add(1) & HOST_STAGED_RING_MASK;
                consumed += 1;
                continue;
            }
            if decision == npu_qos_aqm::StaQDecision::MarkedEcn {
                self.stats.aqm_ecn_marked = self.stats.aqm_ecn_marked.wrapping_add(1);
            }

            if !self.ensure_tx_room(hal, cfg, band, 1) {
                self.stats.tx_ring_full = self.stats.tx_ring_full.wrapping_add(1);
                break;
            }

            if !self.tx_ring_push_host_txd(hal, cfg, band, pkt_addr, pkt_len, tok) {
                self.stats.tx_ring_full = self.stats.tx_ring_full.wrapping_add(1);
                let _ = cfg.token_pool.free_batch(hal, &[tok]);
                break;
            }
            StaQEngine::record_sent(hal, cfg.sta_q41_base, cfg.buf_state_base, wcid, tok);
            cfg.emlsr.on_tx_sent(hal, wcid);

            touched[band] = true;
            head = head.wrapping_add(1) & HOST_STAGED_RING_MASK;
            consumed += 1;
            pushed += 1;
            self.stats.host_tx_sent = self.stats.host_tx_sent.wrapping_add(1);
        }

        if consumed > 0 {
            hal.write32(cfg.host_staged_base, head);
            if touched[0] {
                self.kick_tx_band(hal, cfg, 0);
            }
            if touched[1] {
                self.kick_tx_band(hal, cfg, 1);
            }
        }
        pushed
    }

    /// S0 hot path: poll one Hart2 `ETXF` batch.
    ///
    /// - When `cfg.mode == NpuTxMode::RxOnly` (`NPUTX=0`, `-DEAGLE_NO_TX_PUSH`): returns `0`
    ///   immediately without touching Wi-Fi TX rings or kicking TX doorbells.
    /// - When `cfg.mode == NpuTxMode::FullOffload` (`NPUTX=1`): snapshots `MIB13` **once**
    ///   for the entire batch, drains host-staged TX, then polls TDMA RX ring `tdma_ring & 1`,
    ///   evaluates eMLSR + STA-QLimit/AQM, allocates TX tokens in batches of 8, fills 256 B TXD
    ///   + 16 B TX ring descriptors, and kicks once per touched band.
    #[inline(always)]
    pub fn poll_batch<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        tdma_ring: u8,
        budget: u32,
    ) -> u32 {
        // `NPUTX=0` (`-DEAGLE_NO_TX_PUSH`): strictly zero Wi-Fi TX ring push & zero TX kick.
        if cfg.mode == NpuTxMode::RxOnly {
            return 0;
        }

        // Single status read per batch (`MIB13` snapshot -> 0 added per-frame MMIO).
        let sta_cfg =
            StaQEngine::snapshot_cfg(hal, cfg.sta_q41_base, cfg.buf_state_base, cfg.aqm_mode);

        let mut total_sent = self.drain_host_staged(hal, cfg, &sta_cfg);

        let r = (tdma_ring & 1) as usize;
        let desc_base = cfg.tdma_rx_desc_base[r];
        if desc_base == 0 || budget == 0 {
            return total_sent;
        }

        let mut tokens = [0u16; TDMA_TX_TOKEN_BATCH];
        let mut tok_avail = 0usize;
        let mut tok_pos = 0usize;
        let mut touched = [false; 2];
        let mut tdma_consumed = 0u32;
        let mut batch_cnt = 0u32;

        while tdma_consumed < budget {
            let idx = self.tdma_idx[r] & TDMA_RX_RING_MASK;
            let td = desc_base.wrapping_add(idx << 5); // 32 B TDMA descriptor
            let w1 = hal.read32(td.wrapping_add(4));
            // Bit 31 (DDONE) indicates hardware delivered a frame.
            if (w1 & (1 << 31)) == 0 {
                break;
            }
            hal.rmb();

            // Exact C 32 B TDMA RX descriptor layout:
            // +4: w1 (bit 31 DDONE, [15:0] pkt_len)
            // +8: buf (packet DMA address)
            // +16: w0 (bit 25 = band, [24:14] = wcid)
            // +24: w2 (TXD metadata word)
            let pkt_len = w1 & 0xFFFF;
            let pkt_buf = hal.read32(td.wrapping_add(8));
            let w0 = hal.read32(td.wrapping_add(16));
            let w2 = hal.read32(td.wrapping_add(24));
            let mut band = ((w0 >> 25) & 1) as usize;
            let wcid = ((w0 >> 14) & 0x07FF) as u16;

            // 1. eMLSR O(1) lookup (`0x441A_5000`).
            let mut consumed_frame = false;
            match emlsr_lookup_fast(hal, &cfg.emlsr, wcid) {
                EmlsrRoute::Pass => {}
                EmlsrRoute::Pause { .. } => {
                    self.stats.emlsr_paused = self.stats.emlsr_paused.wrapping_add(1);
                    hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
                    consumed_frame = true;
                }
                EmlsrRoute::Reroute { target_band, .. } => {
                    band = (target_band & 1) as usize;
                    self.stats.emlsr_rerouted = self.stats.emlsr_rerouted.wrapping_add(1);
                }
            }

            if !consumed_frame {
                // 2. STA-QLimit / AQM check (uses batch-snapshotted `sta_cfg`, zero per-frame MMIO).
                let decision = self
                    .sta_q
                    .check_enqueue(hal, &sta_cfg, wcid, pkt_buf, pkt_len);
                if decision.is_drop() {
                    self.stats.aqm_dropped = self.stats.aqm_dropped.wrapping_add(1);
                    hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
                } else {
                    if decision == npu_qos_aqm::StaQDecision::MarkedEcn {
                        self.stats.aqm_ecn_marked = self.stats.aqm_ecn_marked.wrapping_add(1);
                    }

                    // 3. Ensure TX ring room (cached DIDX; MMIO read only on cache miss).
                    if !self.ensure_tx_room(hal, cfg, band, 1) {
                        self.stats.tx_ring_full = self.stats.tx_ring_full.wrapping_add(1);
                        break;
                    }

                    // 4. Batch-allocate TX tokens (8 at a time).
                    if tok_pos >= tok_avail {
                        tok_avail = cfg.token_pool.alloc_batch(hal, &mut tokens);
                        tok_pos = 0;
                        if tok_avail == 0 {
                            self.stats.token_empty = self.stats.token_empty.wrapping_add(1);
                            break;
                        }
                    }
                    let tok = tokens[tok_pos & (TDMA_TX_TOKEN_BATCH - 1)];
                    tok_pos += 1;

                    // 5. Fill 256 B TXD + 16 B TX ring desc, record STA-Q + eMLSR sent, rearm TDMA.
                    if !self.tx_ring_fill_fast(hal, cfg, band, pkt_buf, pkt_len, w0, w2, tok) {
                        self.stats.tx_ring_full = self.stats.tx_ring_full.wrapping_add(1);
                        tok_pos -= 1;
                        break;
                    }
                    StaQEngine::record_sent(hal, cfg.sta_q41_base, cfg.buf_state_base, wcid, tok);
                    cfg.emlsr.on_tx_sent(hal, wcid);

                    hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
                    touched[band] = true;
                    total_sent += 1;
                    self.stats.tdma_tx_sent = self.stats.tdma_tx_sent.wrapping_add(1);
                }
            }

            self.tdma_idx[r] = idx.wrapping_add(1) & TDMA_RX_RING_MASK;
            tdma_consumed += 1;
            batch_cnt += 1;

            // Exact C batch-8 doorbell cadence (`npu_wifi_eagle_dp.c:328-335`):
            // kick TDMA RX (last-processed `idx`) and publish touched Wi-Fi TX bands every 8 frames.
            if batch_cnt == 8 {
                hal.fence_rw();
                if cfg.tdma_rx_reg_base[r] != 0 {
                    hal.ring_write_cidx(cfg.tdma_rx_reg_base[r], idx);
                }
                if touched[0] {
                    self.kick_tx_band(hal, cfg, 0);
                }
                if touched[1] {
                    self.kick_tx_band(hal, cfg, 1);
                }
                batch_cnt = 0;
                touched = [false; 2];
            }
        }

        // Return any unused tokens from the batch back to pool (zero-panic slice get).
        if let Some(rem) = tokens.get(tok_pos..tok_avail) {
            if !rem.is_empty() {
                cfg.token_pool.free_batch(hal, rem);
            }
        }

        // Tail doorbell kick for remaining < 8 frames (`npu_wifi_eagle_dp.c:341-346`):
        // TDMA RX writes last-processed `(tdma_idx - 1) & mask`, Wi-Fi TX writes next index.
        if batch_cnt > 0 {
            hal.fence_rw();
            if cfg.tdma_rx_reg_base[r] != 0 {
                let last_tdma = self.tdma_idx[r].wrapping_sub(1) & TDMA_RX_RING_MASK;
                hal.ring_write_cidx(cfg.tdma_rx_reg_base[r], last_tdma);
            }
            if touched[0] {
                self.kick_tx_band(hal, cfg, 0);
            }
            if touched[1] {
                self.kick_tx_band(hal, cfg, 1);
            }
        }

        total_sent
    }
}
