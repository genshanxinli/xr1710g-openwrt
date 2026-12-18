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
use npu_qos_aqm::{AqmCtl, StaQEngine, StaQMode};

use crate::bufid::TxTokenPool;
use crate::emlsr::{
    emlsr_flags, entry_off, EmlsrRoute, EmlsrTable, EMLSR_META_BAND_MASK, EMLSR_META_BAND_SHIFT,
    WCID_SLOT_INVALID,
};

/// MT7996 TX ring sizes (power of 2) and masks.
pub const EAGLE_TX_RING0_SIZE: u32 = 1_024;
pub const EAGLE_TX_RING0_MASK: u32 = EAGLE_TX_RING0_SIZE - 1; // 0x3FF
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
    /// DRAM bases of Band 0 (`512 × 256 B`) & Band 1 (`1024 × 256 B`) host-TX TXD spaces
    /// (`npu_wifi_eagle.c`: `eagle_txd_space[band]`, indexed by `cpu << 8`).
    pub txd_space: [u32; 2],
    /// DRAM bases of TDMA RX descriptor rings 0 & 1 (`1024 × 32 B` each).
    pub tdma_rx_desc_base: [u32; 2],
    /// MMIO bases of TDMA RX ring registers (`TDMA_RX_BASE_PTR0`, `TDMA_RX_BASE_PTR1`).
    pub tdma_rx_reg_base: [u32; 2],
    /// SRAM TX staging descriptor rings (`[band0, band1]`, each `512 × 16 B`).
    pub tx_stage_base: [u32; 2],
    /// Base address of NPU TX packet buffer pool (`npu_tx_pkt_buf_addr`).
    pub tx_pkt_buf_base: u32,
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
    pub dma_addr_rejects: u32,
    pub didx_refreshes: u32,
    pub kicks: u32,
}

/// Compact 28 B per-batch scratchpad keeping `poll_batch` (in `.text.hot`) free of register spills.
#[repr(C)]
struct TdmaBatch {
    tokens: [u16; TDMA_TX_TOKEN_BATCH],
    last_inv_line: u32,
    last_non_emlsr_wcid: u16,
    tok_avail: u8,
    tok_pos: u8,
    /// 0 = probe coherent cached alias on first frame, 1 = coherent cached DRAM (AN7581),
    /// 2 = uncached fallback (non-DRAM or non-aliased host mock).
    td_mode: u8,
    touched_mask: u8,
    batch_cnt: u8,
    _pad: u8,
}

#[derive(Copy, Clone, Eq, PartialEq)]
#[repr(u8)]
enum FrameOutcome {
    Sent = 0,
    Skipped = 1,
    Stop = 2,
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
    /// Software consumer index for `tx_stage_base[band]`.
    pub stage_ridx: [u32; 2],
    /// Per-Hart STA-QLimit / AQM engine.
    pub sta_q: StaQEngine,
    /// Persisted TDMA cached-alias probe state per ring (`0 = unprobed`, `1 = coherent cached DRAM`,
    /// `2 = uncached fallback`), avoiding per-batch re-probing overhead.
    tdma_cached_mode: [u8; 2],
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
            stage_ridx: [0, 0],
            sta_q: StaQEngine::new(rng_seed),
            tdma_cached_mode: [0, 0],
            stats: EtxfStats {
                host_tx_sent: 0,
                tdma_tx_sent: 0,
                tx_ring_full: 0,
                token_empty: 0,
                emlsr_paused: 0,
                emlsr_rerouted: 0,
                aqm_dropped: 0,
                aqm_ecn_marked: 0,
                dma_addr_rejects: 0,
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

    /// Cold path: refresh cached hardware `DIDX` on cache miss.
    /// Rejects `0xFFFF_FFFF` (PCIe bus error / L1 SER) and out-of-range `(raw_didx & 0xFFFF) >= size`
    /// without corrupting `tx_dma_cached`.
    #[inline(never)]
    fn refresh_tx_didx<H: DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        band: usize,
        want: u32,
    ) -> bool {
        let b = band & 1;
        if let Some(reg_base) = crate::resolve_hif_reg(cfg.hif_base, cfg.tx_ring_reg_off[b]) {
            let raw_didx = hal.ring_read_didx(reg_base);
            if raw_didx == 0xFFFF_FFFF {
                return false;
            }
            let mask = Self::band_mask(b);
            let size = mask.wrapping_add(1);
            let hw_didx = raw_didx & 0xFFFF;
            if hw_didx >= size {
                return false;
            }
            self.tx_dma_cached[b] = hw_didx;
            self.stats.didx_refreshes = self.stats.didx_refreshes.wrapping_add(1);
        }
        self.cached_room(b) >= want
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
        self.refresh_tx_didx(hal, cfg, b, want)
    }

    #[cold]
    #[inline(never)]
    fn tx_desc_retry<H: MmioOps + CacheOps + CycleCounter>(
        hal: &H,
        desc: u32,
        phys: u32,
        pkt_buf: u32,
    ) -> bool {
        let mut retries = 4u32;
        while retries > 0 {
            let t0 = hal.mcycle();
            let mut spins = 0u32;
            while hal.mcycle().wrapping_sub(t0) < 2_000 && spins < 2_000 {
                core::hint::spin_loop();
                spins += 1;
            }
            hal.write32(desc, phys);
            hal.write32(desc.wrapping_add(8), pkt_buf);
            hal.write32(desc.wrapping_add(12), 0);
            hal.fence_rw();
            hal.write32(desc.wrapping_add(4), EAGLE_TX_DESC_CTRL);
            let post = hal.read32(desc.wrapping_add(4));
            if post == 0xFFFF_FFFF {
                return false;
            }
            if (post & 0x8000_0000) == 0 {
                return true;
            }
            retries -= 1;
        }
        false
    }

    #[cold]
    #[inline(never)]
    fn emlsr_route_slot_slow<H: MmioOps>(hal: &H, table: &EmlsrTable, slot: u8) -> EmlsrRoute {
        let base = table.slot_addr(slot);
        let ctl = hal.read32(base.wrapping_add(entry_off::HOST_CTL));
        if (ctl & (emlsr_flags::ARMED | emlsr_flags::EMLSR))
            != (emlsr_flags::ARMED | emlsr_flags::EMLSR)
        {
            return EmlsrRoute::Pass;
        }
        if (ctl & emlsr_flags::REQUEST_REROUTE) != 0 {
            let meta = hal.read32(base.wrapping_add(entry_off::HOST_META));
            let target_band = ((meta >> EMLSR_META_BAND_SHIFT) & EMLSR_META_BAND_MASK) as u8;
            return EmlsrRoute::Reroute { slot, target_band };
        }
        if (ctl & (emlsr_flags::EXPECT_PAUSE | emlsr_flags::PENDING)) != 0 {
            return EmlsrRoute::Pause { slot };
        }
        EmlsrRoute::Pass
    }

    #[cold]
    #[inline(never)]
    fn emlsr_inc_sent_slot_slow<H: MmioOps>(hal: &H, table: &EmlsrTable, slot: u8) {
        let addr = table.slot_addr(slot).wrapping_add(entry_off::FW_SENT);
        let v = hal.read32(addr);
        hal.write32(addr, v.wrapping_add(1));
    }

    #[cold]
    #[inline(never)]
    fn on_tx_ring_fill_fail(&mut self, band: usize) {
        let b = band & 1;
        self.stats.tx_ring_full = self.stats.tx_ring_full.wrapping_add(1);
        // Invalidate cached DIDX so `cached_room(band) == 0` and the next
        // `ensure_tx_room()` is forced to re-read hardware DIDX.
        let mask = Self::band_mask(b);
        self.tx_dma_cached[b] = self.tx_cidx[b].wrapping_sub(mask);
    }

    #[cold]
    #[inline(never)]
    fn return_unused_tokens<H: MmioOps + CacheOps + HwMutexOps>(
        hal: &H,
        cfg: &EtxfConfig,
        tokens: &[u16; TDMA_TX_TOKEN_BATCH],
        tok_pos: usize,
        tok_avail: usize,
    ) {
        if let Some(rem) = tokens.get(tok_pos..tok_avail) {
            if !rem.is_empty() {
                cfg.token_pool.free_batch_fenced(hal, rem);
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn derive_frame_tok_slow(
        tx_pkt_buf_base: u32,
        pkt_buf: u32,
        repl_tok: u16,
    ) -> (u16, u32, bool) {
        let p_phys = crate::to_dma_phys_addr(pkt_buf);
        let b_phys = crate::to_dma_phys_addr(tx_pkt_buf_base);
        let derived = p_phys.wrapping_sub(b_phys) >> EAGLE_PKT_BUF_SHIFT;
        if p_phys >= b_phys && derived < crate::bufid::TX_TOKEN_COUNT {
            let rb = crate::to_dma_phys_addr(
                tx_pkt_buf_base.wrapping_add((repl_tok as u32) << EAGLE_PKT_BUF_SHIFT),
            );
            (derived as u16, rb, true)
        } else {
            (0u16, 0u32, false)
        }
    }

    #[cold]
    #[inline(never)]
    fn tdma_probe_or_recheck_w1<H: MmioOps + CacheOps>(
        hal: &H,
        td_c: u32,
        td: u32,
        td_mode: &mut u8,
        fresh_line: bool,
        w1_val: u32,
    ) -> (u32, u32) {
        if *td_mode == 0 {
            let w1_unc = hal.read32(td.wrapping_add(4));
            if w1_val == 0 && w1_unc == 0 {
                return (td_c, 0);
            }
            if w1_val == w1_unc {
                *td_mode = 1;
                return (td_c, w1_val);
            }
            *td_mode = 2;
            return (td, w1_unc);
        }
        if !fresh_line && w1_val != 0xFFFF_FFFF && (w1_val & (1 << 31)) == 0 {
            hal.dcache_inv_line_0xfc2(td_c);
            hal.fence_rw();
            let refreshed = hal.read32(td_c.wrapping_add(4));
            return (td_c, refreshed);
        }
        (td_c, w1_val)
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
    ///    - `desc + 12` = `0`
    ///    - `fence_rw()` (`npu_fence()`)
    ///    - `desc + 4` = `EAGLE_TX_DESC_CTRL` (`0x004C_4048`)
    #[inline(never)]
    pub fn tx_ring_fill_fast<H: MmioOps + CacheOps + CycleCounter>(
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
        hal.write32(desc.wrapping_add(12), 0);
        hal.fence_rw();
        hal.write32(desc.wrapping_add(4), EAGLE_TX_DESC_CTRL);
        let post = hal.read32(desc.wrapping_add(4));
        if post == 0xFFFF_FFFF {
            return false;
        }
        if (post & 0x8000_0000) != 0 && !Self::tx_desc_retry(hal, desc, phys, pkt_buf) {
            return false;
        }

        self.tx_cidx[b] = cpu.wrapping_add(1) & mask;
        true
    }

    /// Push a host-staged frame preserving its 76 B (`EAGLE_TXD_BYTES`) host-built TXD
    /// (`npu_wifi_eagle_dp.c:1668-1756`: `eagle_tx_ring_push`).
    ///
    /// Copies 76 B TXD from `stage_txd_phys` into `txd = cfg.txd_space[band] + (cpu << 8)` via
    /// DMA copy channel 1 (or 19-word MMIO fallback in host mock tests), patches token/buf/len
    /// ONLY when `tok != TX_TOKEN_HOST_SW (0x7FFE)`, then writes `desc+0 = slot_phys`,
    /// `fence_rw()`, `desc+4 = EAGLE_TX_DESC_CTRL` (bounded retry), `desc+8 = pkt_buf`,
    /// `desc+12 = 0`, `fence_rw()` (`ClankerNPU:1733-1743`).
    #[cold]
    #[inline(never)]
    fn wait_tx_desc_ddone<H: MmioOps + CycleCounter>(hal: &H, desc: u32) -> bool {
        let mut tries = 64u32;
        loop {
            if crate::wifi_is_stopping() {
                return false;
            }
            let ctrl = hal.read32(desc.wrapping_add(4));
            if ctrl == 0xFFFF_FFFF {
                return false;
            }
            if (ctrl & 0x8000_0000) != 0 {
                return true;
            }
            if tries == 0 {
                return false;
            }
            tries -= 1;
            let t0 = hal.mcycle();
            let mut spins = 0u32;
            while hal.mcycle().wrapping_sub(t0) < 200 && spins < 200 {
                core::hint::spin_loop();
                spins += 1;
            }
        }
    }

    #[inline(never)]
    pub fn tx_ring_push_host_txd<H: MmioOps + CacheOps + CycleCounter + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        band: usize,
        stage_txd_phys: u32,
        pkt_buf: u32,
        pkt_len: u32,
        tok: u16,
    ) -> bool {
        let b = band & 1;
        let ring = cfg.tx_ring_desc_base[b];
        let txd_base = cfg.txd_space[b];
        if ring == 0 || txd_base == 0 {
            return false;
        }
        let mask = Self::band_mask(b);
        let cpu = self.tx_cidx[b] & mask;
        let desc = ring.wrapping_add(cpu << 4);
        // Bounded DDONE wait on current & next descriptor slots, rejecting L1 SER
        // `0xFFFF_FFFF` immediately (`64 × 200` cycles).
        let next = cpu.wrapping_add(1) & mask;
        let next_desc = ring.wrapping_add(next << 4);
        if !Self::wait_tx_desc_ddone(hal, desc) || !Self::wait_tx_desc_ddone(hal, next_desc) {
            return false;
        }

        let txd = txd_base.wrapping_add(cpu << EAGLE_TXD_SLOT_SHIFT);
        let slot_phys = crate::to_dma_phys_addr(txd);

        if stage_txd_phys != 0 {
            let src_phys = crate::to_dma_phys_addr(stage_txd_phys);
            if !hal.dma_copy(1, src_phys, slot_phys, crate::hart3_ec3l::EAGLE_TXD_BYTES) {
                let src = crate::to_uncached_addr(stage_txd_phys);
                let mut w = 0u32;
                while w < crate::hart3_ec3l::EAGLE_TXD_WORDS {
                    let off = w << 2;
                    let v = hal.read32(src.wrapping_add(off));
                    hal.write32(txd.wrapping_add(off), v);
                    w += 1;
                }
            }
        }

        if tok != crate::bufid::TX_TOKEN_HOST_SW {
            let hw_tok = if cfg.tx_pkt_buf_base != 0 {
                let p_phys = crate::to_dma_phys_addr(pkt_buf);
                let b_phys = crate::to_dma_phys_addr(cfg.tx_pkt_buf_base);
                let derived = p_phys.wrapping_sub(b_phys) >> EAGLE_PKT_BUF_SHIFT;
                if p_phys >= b_phys && derived < crate::bufid::TX_TOKEN_COUNT {
                    derived as u16
                } else {
                    tok
                }
            } else {
                tok
            };
            if (hal.read32(txd.wrapping_add(28)) & (1u32 << 27)) != 0 {
                hal.write32(txd.wrapping_add(32), (hw_tok as u32) | 0x8000);
                hal.write32(txd.wrapping_add(40), pkt_buf);
            } else {
                hal.write32(txd.wrapping_add(40), pkt_buf);
                hal.write16(txd.wrapping_add(34), hw_tok);
                hal.write16(txd.wrapping_add(64), pkt_len as u16);
            }
        }

        // Exact C `ClankerNPU:1733-1743` descriptor publication order:
        // `desc+0 = slot_phys`, `fence_rw()`, `desc+4 = EAGLE_TX_DESC_CTRL` retry,
        // then `desc+8 = pkt_buf`, `desc+12 = 0`, `fence_rw()`.
        let mut wait = 5u32;
        let mut published = false;
        while wait > 0 {
            hal.write32(desc, slot_phys);
            hal.fence_rw();
            hal.write32(desc.wrapping_add(4), EAGLE_TX_DESC_CTRL);
            let post = hal.read32(desc.wrapping_add(4));
            if post == 0xFFFF_FFFF {
                return false;
            }
            if (post & 0x8000_0000) == 0 {
                published = true;
                break;
            }
            let t0 = hal.mcycle();
            let mut spins = 0u32;
            while hal.mcycle().wrapping_sub(t0) < 2_000 && spins < 2_000 {
                core::hint::spin_loop();
                spins += 1;
            }
            wait -= 1;
        }
        if !published {
            return false;
        }
        hal.write32(desc.wrapping_add(8), pkt_buf);
        hal.write32(desc.wrapping_add(12), 0);
        hal.fence_rw();

        self.tx_cidx[b] = next;
        true
    }

    /// Kick `band` TX ring doorbell once for the batch.
    #[inline(never)]
    fn kick_tx_band<H: DmaRingOps>(&mut self, hal: &H, cfg: &EtxfConfig, band: usize) {
        let b = band & 1;
        if let Some(reg_base) = crate::resolve_hif_reg(cfg.hif_base, cfg.tx_ring_reg_off[b]) {
            hal.ring_write_cidx(reg_base, self.tx_cidx[b]);
            self.stats.kicks = self.stats.kicks.wrapping_add(1);
        }
    }

    /// Out-of-line batch/tail doorbell publisher: fence + TDMA RX CIDX + touched Wi-Fi TX bands.
    #[inline(never)]
    fn kick_tdma_and_tx<H: CacheOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        tdma_ring: usize,
        last_tdma: u32,
        touched_mask: u8,
    ) {
        hal.fence_rw();
        if cfg.tdma_rx_reg_base[tdma_ring] != 0 {
            hal.ring_write_cidx(cfg.tdma_rx_reg_base[tdma_ring], last_tdma);
        }
        if (touched_mask & 1) != 0 {
            self.kick_tx_band(hal, cfg, 0);
        }
        if (touched_mask & 2) != 0 {
            self.kick_tx_band(hal, cfg, 1);
        }
    }

    /// Drain SRAM TX staging rings (`tx_stage_base[0..2]`, `512 × 16 B`, owner bit in `e+12`)
    /// up to `EAGLE_TX_HOST_BUDGET` per band (`NPUTX=1`).
    #[inline(never)]
    fn drain_host_staged<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
    ) -> u32 {
        let mut total_pushed = 0u32;
        let mut b = 0usize;
        while b < 2 {
            if crate::wifi_is_stopping() {
                break;
            }
            let stage_base = cfg.tx_stage_base[b];
            if stage_base != 0 && cfg.txd_space[b] != 0 && cfg.tx_ring_desc_base[b] != 0 {
                let mut idx = self.stage_ridx[b] & HOST_STAGED_RING_MASK;
                let mut consumed = 0u32;
                let mut pushed = 0u32;

                while consumed < EAGLE_TX_HOST_BUDGET {
                    if crate::wifi_is_stopping() {
                        break;
                    }
                    let e = stage_base.wrapping_add(idx << 4);
                    if hal.read8(e.wrapping_add(12)) != 1 {
                        break;
                    }
                    hal.rmb();

                    let stage_txd_phys = hal.read32(e);
                    let pkt_buf = hal.read32(e.wrapping_add(4));
                    let tok_len = hal.read32(e.wrapping_add(8));
                    let tok = (tok_len & 0xFFFF) as u16;
                    let pkt_len = (tok_len >> 16) & 0xFFFF;

                    if tok != 0xFFFF && pkt_len != 0 {
                        if !self.ensure_tx_room(hal, cfg, b, 1) {
                            self.stats.tx_ring_full = self.stats.tx_ring_full.wrapping_add(1);
                            break;
                        }
                        if !self.tx_ring_push_host_txd(
                            hal,
                            cfg,
                            b,
                            stage_txd_phys,
                            pkt_buf,
                            pkt_len,
                            tok,
                        ) {
                            self.stats.tx_ring_full = self.stats.tx_ring_full.wrapping_add(1);
                            break;
                        }
                        pushed += 1;
                        self.stats.host_tx_sent = self.stats.host_tx_sent.wrapping_add(1);
                    }

                    hal.write32(e.wrapping_add(4), 0);
                    hal.write32(e.wrapping_add(8), 0xFFFF);
                    hal.fence_rw();
                    hal.write8(e.wrapping_add(12), 0);

                    idx = idx.wrapping_add(1) & HOST_STAGED_RING_MASK;
                    consumed += 1;
                }

                self.stage_ridx[b] = idx;
                if pushed > 0 {
                    self.kick_tx_band(hal, cfg, b);
                    total_pushed = total_pushed.wrapping_add(pushed);
                }
            }
            b += 1;
        }
        total_pushed
    }

    /// Per-frame TDMA->Wi-Fi dispatch (outlined from `.text.hot` to keep `poll_hart2_etxf_disjoint`
    /// stack frame `<= 128 B` and eliminate loop register spills).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn dispatch_tdma_frame<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &EtxfConfig,
        sta_ctl: AqmCtl,
        batch: &mut TdmaBatch,
        td: u32,
        rd_base: u32,
        w1: u32,
    ) -> FrameOutcome {
        // Exact C 32 B TDMA RX descriptor layout:
        // +4: w1 (bit 31 DDONE, [15:0] pkt_len)
        // +8: buf (packet DMA address)
        // +16: w0 (bit 25 = band, [24:14] = wcid)
        // +24: w2 (TXD metadata word)
        let pkt_len = w1 & 0xFFFF;
        let pkt_buf = hal.read32(rd_base.wrapping_add(8));
        let w0 = hal.read32(rd_base.wrapping_add(16));
        let w2 = hal.read32(rd_base.wrapping_add(24));
        let mut band = ((w0 >> 25) & 1) as usize;
        let wcid = ((w0 >> 14) & 0x07FF) as u16;

        // 1. Bounds check, DMA whitelist (`pkt_buf` must be valid DRAM outside NPU private
        //    windows before any AQM/ECN header read or writeback), & eMLSR O(1) lookup (`0x441A_5000`).
        if pkt_len == 0
            || pkt_len > crate::hart3_ec3l::EAGLE_TX_BUF_BYTES
            || (wcid as u32) >= npu_qos_aqm::STA_Q_STAS
        {
            hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
            return FrameOutcome::Skipped;
        }
        if !crate::gate::gate_dma_range_ok(pkt_buf, pkt_len, 1) {
            self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
            hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
            return FrameOutcome::Skipped;
        }

        // Batch-scoped non-eMLSR WCID snapshot (max 32 frames, matching `MIB13` batch
        // snapshot semantics; host eMLSR slot updates take effect at the next batch boundary).
        let mut emlsr_slot = WCID_SLOT_INVALID;
        if wcid != batch.last_non_emlsr_wcid {
            emlsr_slot = cfg.emlsr.lookup_slot(hal, wcid);
            if emlsr_slot == WCID_SLOT_INVALID {
                batch.last_non_emlsr_wcid = wcid;
            }
        }
        if emlsr_slot != WCID_SLOT_INVALID {
            match Self::emlsr_route_slot_slow(hal, &cfg.emlsr, emlsr_slot) {
                EmlsrRoute::Pass => {}
                EmlsrRoute::Pause { .. } => {
                    self.stats.emlsr_paused = self.stats.emlsr_paused.wrapping_add(1);
                    hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
                    return FrameOutcome::Skipped;
                }
                EmlsrRoute::Reroute { target_band, .. } => {
                    band = (target_band & 1) as usize;
                    self.stats.emlsr_rerouted = self.stats.emlsr_rerouted.wrapping_add(1);
                }
            }
        }

        // 2. STA-QLimit / AQM check (uses batch-snapshotted `sta_ctl`, zero per-frame MMIO;
        //    must read/mark packet header via uncached alias on RV32).
        let decision = self.sta_q.check_enqueue_with_ctl(
            hal,
            cfg.sta_q41_base,
            cfg.buf_state_base,
            sta_ctl,
            cfg.aqm_mode,
            wcid,
            crate::to_uncached_addr(pkt_buf),
            pkt_len,
        );
        if decision.is_drop() {
            self.stats.aqm_dropped = self.stats.aqm_dropped.wrapping_add(1);
            hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
            return FrameOutcome::Skipped;
        }
        if decision == npu_qos_aqm::StaQDecision::MarkedEcn {
            self.stats.aqm_ecn_marked = self.stats.aqm_ecn_marked.wrapping_add(1);
        }

        // 3. Ensure TX ring room (cached DIDX; MMIO read only on cache miss).
        if !self.ensure_tx_room(hal, cfg, band, 1) {
            self.stats.tx_ring_full = self.stats.tx_ring_full.wrapping_add(1);
            return FrameOutcome::Stop;
        }

        // 4. Batch-allocate replacement TX tokens (8 at a time).
        if batch.tok_pos >= batch.tok_avail {
            batch.tok_avail = cfg.token_pool.alloc_batch_fenced(hal, &mut batch.tokens) as u8;
            batch.tok_pos = 0;
            if batch.tok_avail == 0 {
                self.stats.token_empty = self.stats.token_empty.wrapping_add(1);
                return FrameOutcome::Stop;
            }
        }
        let repl_tok = batch.tokens[(batch.tok_pos as usize) & (TDMA_TX_TOKEN_BATCH - 1)];
        batch.tok_pos = batch.tok_pos.wrapping_add(1);

        // 5. Derive `frame_tok` from `pkt_buf`, fill 256 B TXD + 16 B TX ring desc,
        //    swap `repl_buf` into `td+8` and re-arm `td+4`.
        let (frame_tok, repl_buf, tok_valid) = if cfg.tx_pkt_buf_base != 0 {
            Self::derive_frame_tok_slow(cfg.tx_pkt_buf_base, pkt_buf, repl_tok)
        } else {
            (repl_tok, 0u32, true)
        };

        if !tok_valid {
            batch.tok_pos = batch.tok_pos.wrapping_sub(1);
            hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
            return FrameOutcome::Skipped;
        }

        if !self.tx_ring_fill_fast(hal, cfg, band, pkt_buf, pkt_len, w0, w2, frame_tok) {
            self.on_tx_ring_fill_fail(band);
            batch.tok_pos = batch.tok_pos.wrapping_sub(1);
            return FrameOutcome::Stop;
        }

        StaQEngine::record_sent(hal, cfg.sta_q41_base, cfg.buf_state_base, wcid, frame_tok);
        if emlsr_slot != WCID_SLOT_INVALID {
            Self::emlsr_inc_sent_slot_slow(hal, &cfg.emlsr, emlsr_slot);
        }
        if repl_buf != 0 {
            hal.write32(td.wrapping_add(8), repl_buf);
            hal.fence_rw();
        }
        hal.write32(td.wrapping_add(4), TDMA_DESC_REARM_WORD1);
        batch.touched_mask |= 1u8 << band;
        self.stats.tdma_tx_sent = self.stats.tdma_tx_sent.wrapping_add(1);
        FrameOutcome::Sent
    }

    /// S0 hot path: poll one Hart2 `ETXF` batch.
    ///
    /// - When `cfg.mode == NpuTxMode::RxOnly` (`NPUTX=0`, `-DEAGLE_NO_TX_PUSH`): returns `0`
    ///   immediately without touching Wi-Fi TX rings or kicking TX doorbells.
    /// - When `cfg.mode == NpuTxMode::FullOffload` (`NPUTX=1`): snapshots `MIB13` **once**
    ///   for the entire batch (register-only 4 B `AqmCtl`), drains host-staged TX once per
    ///   Hart 2 iteration when `(tdma_ring & 1) == 0` (caller invariant: Hart 2 polls both
    ///   TDMA RX rings `0` and `1` each loop; do not add a ring-1-only caller without
    ///   invoking `drain_host_staged` explicitly), then polls TDMA RX ring `tdma_ring & 1` via
    ///   64 B-line-aware cached DRAM reads (`0xfc2` inv), evaluates eMLSR + STA-QLimit/AQM,
    ///   allocates TX tokens in batches of 8, fills 256 B TXD + 16 B TX ring descriptors, and
    ///   kicks once per touched band.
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

        // Single status read per batch (`MIB13` 4 B register snapshot -> 0 stack, 0 per-frame MMIO).
        let sta_ctl = StaQEngine::snapshot_ctl(hal);
        // Drain SRAM host-staged rings once per Hart 2 iteration (on ring 0) rather than
        // scanning both bands twice when polling TDMA RX rings 0 and 1 back-to-back.
        let mut total_sent = if (tdma_ring & 1) == 0 {
            self.drain_host_staged(hal, cfg)
        } else {
            0
        };

        let r = (tdma_ring & 1) as usize;
        let desc_base = cfg.tdma_rx_desc_base[r];
        if desc_base == 0 || budget == 0 {
            return total_sent;
        }

        let mut batch = TdmaBatch {
            tokens: [0u16; TDMA_TX_TOKEN_BATCH],
            last_inv_line: u32::MAX,
            last_non_emlsr_wcid: u16::MAX,
            tok_avail: 0,
            tok_pos: 0,
            td_mode: if desc_base >= 0x4000_0000 && desc_base < 0x8000_0000 {
                self.tdma_cached_mode[r]
            } else {
                2
            },
            touched_mask: 0,
            batch_cnt: 0,
            _pad: 0,
        };
        let mut tdma_consumed = 0u32;

        while tdma_consumed < budget {
            let idx = self.tdma_idx[r] & TDMA_RX_RING_MASK;
            let td = crate::to_uncached_addr(desc_base.wrapping_add(idx << 5)); // 32 B TDMA descriptor (uncached alias)

            let (rd_base, w1) = if batch.td_mode != 2 {
                let td_c = crate::to_dma_phys_addr(td);
                let line = td_c & !63;
                let fresh_line = line != batch.last_inv_line;
                if fresh_line {
                    hal.dcache_inv_line_0xfc2(td_c);
                    hal.fence_rw();
                    batch.last_inv_line = line;
                }
                let w1_val = hal.read32(td_c.wrapping_add(4));
                if batch.td_mode == 1 && (w1_val & (1 << 31)) != 0 {
                    (td_c, w1_val)
                } else {
                    Self::tdma_probe_or_recheck_w1(
                        hal,
                        td_c,
                        td,
                        &mut batch.td_mode,
                        fresh_line,
                        w1_val,
                    )
                }
            } else {
                // `td_mode == 2`: always force uncached alias read for TDMA descriptors.
                (td, hal.read32(td.wrapping_add(4)))
            };

            // Bit 31 (DDONE) indicates hardware delivered a frame; reject bus-fault `0xFFFF_FFFF`.
            if w1 == 0xFFFF_FFFF || (w1 & (1 << 31)) == 0 {
                break;
            }
            hal.rmb();

            match self.dispatch_tdma_frame(hal, cfg, sta_ctl, &mut batch, td, rd_base, w1) {
                FrameOutcome::Sent => total_sent += 1,
                FrameOutcome::Skipped => {}
                FrameOutcome::Stop => break,
            }

            self.tdma_idx[r] = idx.wrapping_add(1) & TDMA_RX_RING_MASK;
            tdma_consumed += 1;
            batch.batch_cnt += 1;

            // Exact C batch-8 doorbell cadence (`npu_wifi_eagle_dp.c:328-335`):
            // kick TDMA RX (last-processed `idx`) and publish touched Wi-Fi TX bands every 8 frames.
            if batch.batch_cnt == 8 {
                self.kick_tdma_and_tx(hal, cfg, r, idx, batch.touched_mask);
                batch.batch_cnt = 0;
                batch.touched_mask = 0;
            }
        }

        if desc_base >= 0x4000_0000 && desc_base < 0x8000_0000 && batch.td_mode != 0 {
            self.tdma_cached_mode[r] = batch.td_mode;
        }

        // Return any unused tokens from the batch back to pool.
        if batch.tok_pos < batch.tok_avail {
            Self::return_unused_tokens(
                hal,
                cfg,
                &batch.tokens,
                batch.tok_pos as usize,
                batch.tok_avail as usize,
            );
        }

        // Tail doorbell kick for remaining < 8 frames (`npu_wifi_eagle_dp.c:341-346`):
        // TDMA RX writes last-processed `(tdma_idx - 1) & mask`, Wi-Fi TX writes next index.
        if batch.batch_cnt > 0 {
            let last_tdma = self.tdma_idx[r].wrapping_sub(1) & TDMA_RX_RING_MASK;
            self.kick_tdma_and_tx(hal, cfg, r, last_tdma, batch.touched_mask);
        }

        total_sent
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::vec::Vec;

    use npu_hal_iface::{
        hw_mutex_id, CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexGuard, HwMutexOps,
        MmioOps, EAGLE_HIF0_LO,
    };
    use npu_qos_aqm::StaQMode;

    use super::*;

    struct MockGuard;
    impl HwMutexGuard for MockGuard {
        fn mutex_id(&self) -> u8 {
            0
        }
    }

    struct MockHal {
        mem: RefCell<BTreeMap<u32, u8>>,
        cycles: Cell<u32>,
        didx_override: Cell<Option<u32>>,
        sticky_desc_ctrl_hi: Cell<bool>,
        fault_desc_ctrl_ffff: Cell<bool>,
        alias_dram_4x_8x: Cell<bool>,
        dcache_inv_addrs: RefCell<Vec<u32>>,
        locked_mutexes: RefCell<Vec<u8>>,
    }

    impl MockHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(0),
                didx_override: Cell::new(None),
                sticky_desc_ctrl_hi: Cell::new(false),
                fault_desc_ctrl_ffff: Cell::new(false),
                alias_dram_4x_8x: Cell::new(false),
                dcache_inv_addrs: RefCell::new(Vec::new()),
                locked_mutexes: RefCell::new(Vec::new()),
            }
        }

        fn canon(&self, addr: u32) -> u32 {
            if self.alias_dram_4x_8x.get() && (0x4000_0000..0xC000_0000).contains(&addr) {
                (addr & 0x3FFF_FFFF) | 0x8000_0000
            } else {
                addr
            }
        }
    }

    impl MmioOps for MockHal {
        fn read8(&self, addr: u32) -> u8 {
            let a = self.canon(addr);
            *self.mem.borrow().get(&a).unwrap_or(&0)
        }
        fn write8(&self, addr: u32, val: u8) {
            let a = self.canon(addr);
            self.mem.borrow_mut().insert(a, val);
        }
        fn read16(&self, addr: u32) -> u16 {
            let lo = self.read8(addr) as u16;
            let hi = self.read8(addr.wrapping_add(1)) as u16;
            lo | (hi << 8)
        }
        fn write16(&self, addr: u32, val: u16) {
            self.write8(addr, val as u8);
            self.write8(addr.wrapping_add(1), (val >> 8) as u8);
        }
        fn read32(&self, addr: u32) -> u32 {
            let b0 = self.read8(addr) as u32;
            let b1 = self.read8(addr.wrapping_add(1)) as u32;
            let b2 = self.read8(addr.wrapping_add(2)) as u32;
            let b3 = self.read8(addr.wrapping_add(3)) as u32;
            let v = b0 | (b1 << 8) | (b2 << 16) | (b3 << 24);
            if self.fault_desc_ctrl_ffff.get() && v == EAGLE_TX_DESC_CTRL {
                0xFFFF_FFFF
            } else if self.sticky_desc_ctrl_hi.get() && v == EAGLE_TX_DESC_CTRL {
                v | 0x8000_0000
            } else {
                v
            }
        }
        fn write32(&self, addr: u32, val: u32) {
            self.write8(addr, val as u8);
            self.write8(addr.wrapping_add(1), (val >> 8) as u8);
            self.write8(addr.wrapping_add(2), (val >> 16) as u8);
            self.write8(addr.wrapping_add(3), (val >> 24) as u8);
        }
    }

    impl CacheOps for MockHal {
        fn dcache_inv_line_0xfc2(&self, addr: u32) {
            self.dcache_inv_addrs.borrow_mut().push(addr & !63);
        }
        fn fence_rw(&self) {}
        fn rmb(&self) {}
        fn wmb(&self) {}
    }

    impl CycleCounter for MockHal {
        fn mcycle(&self) -> u32 {
            let c = self.cycles.get();
            self.cycles.set(c.wrapping_add(2500));
            c
        }
    }

    impl HwMutexOps for MockHal {
        type Guard<'a> = MockGuard where Self: 'a;
        fn try_lock(&self, mutex_id: u8) -> Option<Self::Guard<'_>> {
            self.locked_mutexes.borrow_mut().push(mutex_id);
            Some(MockGuard)
        }
        fn lock(&self, mutex_id: u8) -> Self::Guard<'_> {
            self.locked_mutexes.borrow_mut().push(mutex_id);
            MockGuard
        }
    }

    impl DmaRingOps for MockHal {
        fn ring_write_cidx(&self, ring_reg_base: u32, cidx: u32) {
            self.write32(ring_reg_base.wrapping_add(0x08), cidx);
        }
        fn ring_read_didx(&self, ring_reg_base: u32) -> u32 {
            if let Some(v) = self.didx_override.get() {
                v
            } else {
                self.read32(ring_reg_base.wrapping_add(0x0C))
            }
        }
        fn dma_copy(&self, _ch: u32, _src_phys: u32, _dst_phys: u32, _len: u32) -> bool {
            false
        }
    }

    #[test]
    fn test_jumbo_stack_retired_on_hart2() {
        let hal = MockHal::new();
        let pool = TxTokenPool::new(0x10_0000, 64, 0x11_0000);
        pool.init_jumbo(&hal);
        assert_eq!(pool.jumbo_available(&hal), 0);
        assert_eq!(pool.alloc_jumbo(&hal), None);
        assert!(!pool.free_jumbo(&hal, 0));
        assert!(!pool.free_jumbo(&hal, 8_191));
        let locks = hal.locked_mutexes.borrow();
        assert!(!locks.is_empty());
        assert!(locks.iter().all(|&m| m == hw_mutex_id::TX_TOKEN_ALLOC));
    }

    #[test]
    fn test_hart2_ser_0xffffffff_didx_rejected_and_retry_exhaust_no_advance() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base: hif,
            tx_ring_reg_off: [0x0100, 0x0200],
            tx_ring_desc_base: [0x20_0000, 0x21_0000],
            tx_buf_space_pg: [0x22_0000, 0x23_0000],
            txd_space: [0x24_0000, 0x25_0000],
            tdma_rx_desc_base: [0x26_0000, 0],
            tdma_rx_reg_base: [0, 0],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            aqm_mode: StaQMode::FrameLimit,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: TxTokenPool::new(0x27_0000, 64, 0),
        };
        cfg.token_pool.init(&hal, 0);

        let mut st = EtxfState::new(1);
        st.tx_cidx[0] = EAGLE_TX_RING0_SIZE - 4;
        st.tx_dma_cached[0] = 0;
        hal.didx_override.set(Some(0xFFFF_FFFF));
        hal.write32(0x26_0000 + 4, (1u32 << 31) | 128);
        hal.write32(0x26_0000 + 8, 0x8428_0000);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 4), 0);
        assert_eq!(st.tx_dma_cached[0], 0);
        assert_eq!(st.stats.tx_ring_full, 1);

        st.tx_cidx[0] = 3;
        let desc3 = 0x20_0000 + (3 << 4);
        let desc4 = 0x20_0000 + (4 << 4);
        hal.write32(desc3 + 4, 0x8000_0000);
        hal.write32(desc4 + 4, 0x8000_0000);
        hal.sticky_desc_ctrl_hi.set(true);
        assert!(!st.tx_ring_push_host_txd(&hal, &cfg, 0, 0, 0x28_0000, 128, 5));
        assert_eq!(st.tx_cidx[0], 3);
    }

    #[test]
    fn test_hart2_ser_0xffffffff_tdma_and_oversized_pkt_len_rejected() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base: hif,
            tx_ring_reg_off: [0x0100, 0x0200],
            tx_ring_desc_base: [0x20_0000, 0x21_0000],
            tx_buf_space_pg: [0x22_0000, 0x23_0000],
            txd_space: [0x24_0000, 0x25_0000],
            tdma_rx_desc_base: [0x26_0000, 0],
            tdma_rx_reg_base: [0, 0],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            aqm_mode: StaQMode::FrameLimit,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: TxTokenPool::new(0x27_0000, 64, 0),
        };
        cfg.token_pool.init(&hal, 16);

        let mut st = EtxfState::new(1);
        // 1. TDMA w1 == 0xFFFF_FFFF (bus fault / SER) must break without advancing or rearming.
        hal.write32(0x26_0000 + 4, 0xFFFF_FFFF);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 4), 0);
        assert_eq!(st.tdma_idx[0], 0);
        assert_eq!(hal.read32(0x26_0000 + 4), 0xFFFF_FFFF);

        // 2. Oversized pkt_len (> 2048 B) must be rearmed & skipped, never pushed to TX ring.
        hal.write32(0x26_0000 + 4, (1u32 << 31) | 3000);
        hal.write32(0x26_0000 + 8, 0x8428_0000);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 4), 0);
        assert_eq!(st.tdma_idx[0], 1);
        assert_eq!(st.tx_cidx[0], 0);
        assert_eq!(hal.read32(0x26_0000 + 4), TDMA_DESC_REARM_WORD1);

        // 3. P0-1 regression: when tx_ring_fill_fast fails (sticky desc ctrl bit 31 / SER),
        //    tx_dma_cached must be invalidated so cached_room(0) == 0 and next ensure_tx_room()
        //    forces a hardware DIDX refresh instead of falsely reporting an empty ring.
        st.tx_cidx[0] = 500;
        st.tx_dma_cached[0] = 100; // room = 511 - 400 = 111
        let desc500 = 0x20_0000 + (500 << 4);
        hal.write32(desc500 + 4, 0x8000_0000);
        hal.sticky_desc_ctrl_hi.set(true);
        hal.write32(0x26_0000 + (1 << 5) + 4, (1u32 << 31) | 128);
        hal.write32(0x26_0000 + (1 << 5) + 8, 0x8428_0000);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 4), 0);
        assert_eq!(st.cached_room(0), 0);
        let refreshes_before = st.stats.didx_refreshes;
        hal.didx_override.set(Some(490)); // actual HW DIDX -> room = 511 - 10 = 501
        assert!(st.ensure_tx_room(&hal, &cfg, 0, 1));
        assert_eq!(st.stats.didx_refreshes, refreshes_before + 1);
        assert_eq!(st.tx_dma_cached[0], 490);
    }

    #[test]
    fn test_tdma_cached_64b_line_inv_and_emlsr_mixed_batch() {
        let hal = MockHal::new();
        hal.alias_dram_4x_8x.set(true);
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let tdma_base = 0x4426_0000u32; // uncached DRAM alias (64B aligned -> 2 descs/line)
        let emlsr_base = 0x441A_0000u32;
        let wcid_slot_base = 0x441A_5000u32;
        let cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base: hif,
            tx_ring_reg_off: [0x0100, 0x0200],
            tx_ring_desc_base: [0x4420_0000, 0x4421_0000],
            tx_buf_space_pg: [0x4422_0000, 0x4423_0000],
            txd_space: [0x4424_0000, 0x4425_0000],
            tdma_rx_desc_base: [tdma_base, 0],
            tdma_rx_reg_base: [0, 0],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            aqm_mode: StaQMode::FrameLimit,
            emlsr: EmlsrTable::new(emlsr_base, wcid_slot_base),
            token_pool: TxTokenPool::new(0x4427_0000, 64, 0),
        };
        cfg.token_pool.init(&hal, 32);
        // Mark all WCID slots as invalid (0xFF), then configure 3 real eMLSR slots:
        // - WCID 7 -> slot 0: ARMED | EMLSR | REQUEST_REROUTE | EXPECT_PAUSE, target_band=1 (REROUTE beats PAUSE)
        // - WCID 8 -> slot 1: ARMED | EMLSR | PENDING (must PAUSE)
        // - WCID 9 -> slot 2: ARMED | EXPECT_PAUSE (missing EMLSR bit -> must PASS on band 0)
        for w in 0..16u32 {
            hal.write8(wcid_slot_base + w, WCID_SLOT_INVALID);
        }
        hal.write8(wcid_slot_base + 7, 0);
        hal.write32(
            cfg.emlsr.slot_addr(0) + entry_off::HOST_CTL,
            emlsr_flags::ARMED
                | emlsr_flags::EMLSR
                | emlsr_flags::REQUEST_REROUTE
                | emlsr_flags::EXPECT_PAUSE,
        );
        hal.write32(
            cfg.emlsr.slot_addr(0) + entry_off::HOST_META,
            1u32 << EMLSR_META_BAND_SHIFT,
        );

        hal.write8(wcid_slot_base + 8, 1);
        hal.write32(
            cfg.emlsr.slot_addr(1) + entry_off::HOST_CTL,
            emlsr_flags::ARMED | emlsr_flags::EMLSR | emlsr_flags::PENDING,
        );

        hal.write8(wcid_slot_base + 9, 2);
        hal.write32(
            cfg.emlsr.slot_addr(2) + entry_off::HOST_CTL,
            emlsr_flags::ARMED | emlsr_flags::EXPECT_PAUSE,
        );

        // 4 descriptors (128 B = 2 cache lines): WCID 5 (non-eMLSR), WCID 7 (Reroute->B1),
        // WCID 8 (Pending->Pause), WCID 9 (ARMED only->Pass B0).
        let wcids = [5u32, 7, 8, 9];
        for (i, &wcid) in wcids.iter().enumerate() {
            let td = tdma_base + ((i as u32) << 5);
            hal.write32(td + 4, (1u32 << 31) | 128);
            hal.write32(td + 8, 0x8428_0000 + ((i as u32) << 11));
            hal.write32(td + 16, wcid << 14);
            hal.write32(td + 24, 0);
        }

        let mut st = EtxfState::new(1);
        let sent = st.poll_batch(&hal, &cfg, 0, 4);
        assert_eq!(sent, 3); // WCID 5 (B0), WCID 7 (B1), WCID 9 (B0); WCID 8 paused
        assert_eq!(st.tdma_idx[0], 4);
        assert_eq!(st.tx_cidx[0], 2);
        assert_eq!(st.tx_cidx[1], 1);
        assert_eq!(st.stats.emlsr_rerouted, 1);
        assert_eq!(st.stats.emlsr_paused, 1);
        assert_eq!(hal.read32(cfg.emlsr.slot_addr(0) + entry_off::FW_SENT), 1);
        assert_eq!(hal.read32(cfg.emlsr.slot_addr(1) + entry_off::FW_SENT), 0);
        assert_eq!(hal.read32(cfg.emlsr.slot_addr(2) + entry_off::FW_SENT), 1);
        assert_eq!(st.tdma_cached_mode[0], 1);
        // 4 descriptors (128 B) = exactly 2 cache-line invalidations (0x8426_0000 and 0x8426_0040).
        let invs = hal.dcache_inv_addrs.borrow();
        assert_eq!(invs.as_slice(), &[0x8426_0000, 0x8426_0040]);
    }

    #[test]
    fn test_tx_ring_fill_fast_0xffffffff_post_read_immediate_bailout_no_token_leak() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base: hif,
            tx_ring_reg_off: [0x0100, 0x0200],
            tx_ring_desc_base: [0x20_0000, 0x21_0000],
            tx_buf_space_pg: [0x22_0000, 0x23_0000],
            txd_space: [0x24_0000, 0x25_0000],
            tdma_rx_desc_base: [0x26_0000, 0],
            tdma_rx_reg_base: [0, 0],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            aqm_mode: StaQMode::FrameLimit,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: TxTokenPool::new(0x27_0000, 64, 0),
        };
        cfg.token_pool.init(&hal, 16);

        let mut st = EtxfState::new(1);
        hal.fault_desc_ctrl_ffff.set(true);
        hal.write32(0x26_0000 + 4, (1u32 << 31) | 128);
        hal.write32(0x26_0000 + 8, 0x8428_0000);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 4), 0);
        // Must not advance TX CIDX or TDMA idx, and must return all 8 batch tokens (0 leaked).
        assert_eq!(st.tx_cidx[0], 0);
        assert_eq!(st.tdma_idx[0], 0);
        assert_eq!(st.cached_room(0), 0);
        assert_eq!(cfg.token_pool.available(&hal), 16);
    }

    #[test]
    fn test_nputx0_rx_only_strict_zero_tx_push_and_zero_kick() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let cfg = EtxfConfig {
            mode: NpuTxMode::RxOnly,
            hif_base: hif,
            tx_ring_reg_off: [0x0100, 0x0200],
            tx_ring_desc_base: [0x20_0000, 0x21_0000],
            tx_buf_space_pg: [0x22_0000, 0x23_0000],
            txd_space: [0x24_0000, 0x25_0000],
            tdma_rx_desc_base: [0x26_0000, 0],
            tdma_rx_reg_base: [0, 0],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            aqm_mode: StaQMode::FrameLimit,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: TxTokenPool::new(0x27_0000, 64, 0),
        };
        hal.write32(0x26_0000 + 4, (1u32 << 31) | 128);
        hal.write32(0x26_0000 + 8, 0x8428_0000);
        let mut st = EtxfState::new(1);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 32), 0);
        assert_eq!(st.tx_cidx[0], 0);
        assert_eq!(st.tdma_idx[0], 0);
        assert_eq!(st.stats.kicks, 0);
    }

    #[test]
    fn test_hart2_didx_oob_rejected_and_td_mode2_forces_uncached() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let pool = TxTokenPool::new(0x4430_0000, 64, 0);
        pool.init(&hal, 16);
        // Cached DRAM TDMA desc base (`0x8450_0000`) -> `td_mode = 2` must force uncached alias `0x4450_0000`.
        let tdma_cached_base = 0x8450_0000u32;
        let tdma_uncached_base = 0x4450_0000u32;
        let cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base: hif,
            tx_ring_reg_off: [0x0100, 0x0200],
            tx_ring_desc_base: [0x4431_0000, 0x4432_0000],
            tx_buf_space_pg: [0x4433_0000, 0x4434_0000],
            txd_space: [0x4435_0000, 0x4436_0000],
            tdma_rx_desc_base: [tdma_cached_base, 0],
            tdma_rx_reg_base: [0, 0],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            aqm_mode: StaQMode::FrameLimit,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: pool,
        };

        let mut st = EtxfState::new(1);
        // 1. Out-of-range `(raw_didx & 0xFFFF) >= EAGLE_TX_RING0_SIZE` on band 0 must be rejected.
        st.tx_cidx[0] = EAGLE_TX_RING0_SIZE - 4;
        st.tx_dma_cached[0] = 0;
        hal.didx_override.set(Some(EAGLE_TX_RING0_SIZE));
        assert!(!st.ensure_tx_room(&hal, &cfg, 0, 1));
        assert_eq!(st.tx_dma_cached[0], 0);
        assert_eq!(st.stats.didx_refreshes, 0);

        // 2. Valid 16-bit DIDX with high wrap bits above bit 15 (`0x0001_0010` -> 16 < 1024) succeeds.
        hal.didx_override.set(Some(0x0001_0010));
        assert!(st.ensure_tx_room(&hal, &cfg, 0, 1));
        assert_eq!(st.tx_dma_cached[0], 16);
        assert_eq!(st.stats.didx_refreshes, 1);

        // 3. `td_mode = 2`: put descriptor ONLY at uncached alias `0x4450_0000` (with alias disabled in MockHal)
        //    so reading cached `0x8450_0000` would return 0; must read uncached `0x4450_0000` and send 1 frame!
        hal.alias_dram_4x_8x.set(false);
        hal.write32(tdma_uncached_base + 4, (1u32 << 31) | 128);
        hal.write32(tdma_uncached_base + 8, 0x8460_0000);
        hal.write32(tdma_uncached_base + 16, 1u32 << 14); // wcid = 1, band = 0
        hal.write32(tdma_uncached_base + 24, 0);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 1), 1);
        assert_eq!(st.stats.tdma_tx_sent, 1);
        assert_eq!(hal.read32(tdma_uncached_base + 4), TDMA_DESC_REARM_WORD1);
    }

    #[test]
    fn test_hart2_pkt_buf_dma_whitelist_rejects_mmio_and_npu_private_dram() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let pool = TxTokenPool::new(0x4430_0000, 64, 0);
        pool.init(&hal, 16);
        let tdma_base = 0x4450_0000u32;
        let cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base: hif,
            tx_ring_reg_off: [0x0100, 0x0200],
            tx_ring_desc_base: [0x4431_0000, 0x4432_0000],
            tx_buf_space_pg: [0x4433_0000, 0x4434_0000],
            txd_space: [0x4435_0000, 0x4436_0000],
            tdma_rx_desc_base: [tdma_base, 0],
            tdma_rx_reg_base: [0, 0],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            aqm_mode: StaQMode::FrameLimit,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: pool,
        };

        let mut st = EtxfState::new(1);
        let bad_bufs = [0x1FA0_0000u32, 0x8400_1000, 0x8414_0000];
        for (i, &bad_buf) in bad_bufs.iter().enumerate() {
            let td = tdma_base + ((i as u32) << 5);
            hal.write32(td + 4, (1u32 << 31) | 128);
            hal.write32(td + 8, bad_buf);
            hal.write32(td + 16, 1u32 << 14);
        }
        // Slot 3: valid 1B-unaligned DRAM payload (`0x8428_0001`, `align = 1`) must pass.
        let td3 = tdma_base + (3 << 5);
        hal.write32(td3 + 4, (1u32 << 31) | 128);
        hal.write32(td3 + 8, 0x8428_0001);
        hal.write32(td3 + 16, 1u32 << 14);

        assert_eq!(st.poll_batch(&hal, &cfg, 0, 4), 1);
        assert_eq!(st.stats.dma_addr_rejects, 3);
        assert_eq!(st.stats.tdma_tx_sent, 1);
        for i in 0..4u32 {
            assert_eq!(hal.read32(tdma_base + (i << 5) + 4), TDMA_DESC_REARM_WORD1);
        }
    }
}
