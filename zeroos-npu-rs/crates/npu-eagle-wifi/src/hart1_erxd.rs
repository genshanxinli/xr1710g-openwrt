//! Hart1 `ERXD`: Eagle RRO v3 RX descriptor / MSDU page processing & bridge delivery.
//!
//! Mirrors `ClankerNPU`: `npu_wifi_eagle_dp.c` (`eagle_erxd_*`).
//! - 8 B `ind_cmd` ring (`1536` entries, 3-bit `gen` in `data1[31:29]`, initial `expected_gen = 0`):
//!   - `data0[11:0]` = `seq_id` (session index `seq_id & 0x3FF`)
//!   - `data0[27:16]` = `start_seq`
//!   - `data0[31:28]` = `ind_reason`
//!   - `data1[12:0]` = `ind_count`
//! - `session_tbl` (`1024` sessions) -> `addr_elem` 8 B ring (`+0 page_addr`, `+4 edata`
//!   with `rxd_count = (edata >> 4) & 0x7FF` clamped to `5` per page)
//! - 128 B MSDU page: 5 × 24 B RXDs + `next_page` (+120) + `owner` (+124, **HW clears bit 31**
//!   when ready, so `(owner & (1<<31)) == 0` is valid/ready)
//! - 24 B RXD: `+0` `buf_addr`, `+4` `rxd1` (`len = (rxd1 >> 16) & 0x3FFF`, bit 31 = multi-seg),
//!   `+16` `rxd4` (`buf_id = rxd4 & 0xFFFF`)
//! - `ack_sn = ((last_seq & 0xFFF) << 16) | (seq_id & 0xFFF)` written every 4 commands + tail;
//!   doorbell kick every 16 + tail
//! - Single-seg `txq` (`512` × 12 B, mask `0x1FF`, HW mutex 10) + multi-seg `mseg` (`128` × 12 B)

#[cfg(any(test, not(target_arch = "riscv32")))]
use npu_hal_iface::{hw_mutex_id, HwMutexGuard};
use npu_hal_iface::{
    CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexOps, MmioOps,
};

/// RRO v3 `ind_cmd` ring capacity (`npu_wifi_eagle_dp.c`).
pub const IND_CMD_RING_SIZE: u32 = 1_536;
pub const IND_CMD_ENTRY_SIZE: u32 = 8;

/// RRO session table capacity (`1024`, power-of-2 mask `0x3FF`).
pub const RRO_SESSION_COUNT: u32 = 1_024;
pub const RRO_SESSION_MASK: u32 = RRO_SESSION_COUNT - 1;

/// 128 B MSDU page layout: 5 × 24 B RXDs + `next_page` (+120) + `owner` (+124).
pub const MSDU_PG_MAX_RXD: u32 = 5;
pub const MSDU_PG_RXD_SIZE: u32 = 24;
pub const MSDU_PG_NEXT_OFF: u32 = 120;
pub const MSDU_PG_OWNER_OFF: u32 = 124;
/// Hardware clears bit 31 when DMA completes (0 = ready for CPU, 1 = owned by HW).
pub const MSDU_PG_OWNER_BIT: u32 = 1 << 31;

/// 24 B RXD bit definitions (`LS0` = bit 30; `LS0 == 0` means more segments follow).
pub const RXD1_LS0_BIT: u32 = 1 << 30;
pub const RXD1_MSEG_BIT: u32 = RXD1_LS0_BIT;

/// Single-seg bridge `txq` (`512` × 12 B) and multi-seg `mseg` (`128` × 12 B, max 7 segs).
pub const TXQ_RING_SIZE: u32 = 512;
pub const TXQ_RING_MASK: u32 = TXQ_RING_SIZE - 1;
pub const TXQ_ENTRY_SIZE: u32 = 12;

pub const MSEG_RING_SIZE: u32 = 128;
pub const MSEG_RING_MASK: u32 = MSEG_RING_SIZE - 1;
pub const MSEG_ENTRY_SIZE: u32 = 12;
pub const MSEG_MAX_SEGS: u8 = 7;

/// `ack_sn` and doorbell cadence.
pub const ERXD_ACK_SN_BATCH: u32 = 4;
pub const ERXD_KICK_BATCH: u32 = 16;

/// AN7581 `TDMA_TX_RING0` (`0x1FB5_0800`): Hart 1 Wi-Fi RX -> PPE zero-CPU direct offload.
///
/// Mirrors `ClankerNPU/npu_wifi_eagle_dp.c` M1 direct uplink path:
/// - 2048 × 32 B descriptors in Buffer SRAM (`type 132`, `tdma_tx_ring_base`).
/// - Pre-initialized `desc[5] (+0x14) = 0x7F40_87FF` (PSE/PPE port routing) MUST be preserved.
/// - Write order: `desc[4] (+0x10)` -> `desc[2] (+0x08)` -> `fence_rw()` -> `desc[1] (+0x04)`
///   (clears bit 31 `DDONE`) -> `fence_rw()` -> batch kick `TDMA_TX_CIDX0 (0x1FB5_0808)`.
pub const TDMA_TX_RING0_BASE: u32 = 0x1FB5_0800;
pub const TDMA_TX_CIDX0_REG: u32 = 0x1FB5_0808;
pub const TDMA_TX_DIDX0_REG: u32 = 0x1FB5_080C;
pub const TDMA_TX_RING_SIZE: u32 = 2_048;
pub const TDMA_TX_RING_MASK: u32 = TDMA_TX_RING_SIZE - 1;
/// Minimum free slots required before pushing: `(didx - cidx - 1) & 0x7FF > 9`.
pub const TDMA_TX_MIN_FREE_SLOTS: u32 = 10;
pub const TDMA_TX_DESC_DDONE_BIT: u32 = 1 << 31;
pub const TDMA_TX_DESC_BUF_OWNER_BIT: u32 = 1 << 31;
pub const TDMA_TX_KICK_BATCH: u32 = 8;
/// Data start offset inside each 2 KiB RX packet buffer: MUST match `EAGLE_PKT_HEADROOM` (`192 B`)
/// used by `eagle_buf_phys`, `npu-wifi-init` RX refill, `hart3_ec3l` Host-Out, and `ClankerNPU`.
pub const RX_PKT_DATA_OFF: u32 = crate::EAGLE_PKT_HEADROOM;
pub const RX_PKT_BUF_STRIDE: u32 = 2_048;
pub const ETH_MIN_FRAME_LEN: u32 = 60;

const _: () = {
    assert!(RX_PKT_DATA_OFF == crate::EAGLE_PKT_HEADROOM);
    assert!(RX_PKT_DATA_OFF == 192);
    assert!(RX_PKT_BUF_STRIDE > RX_PKT_DATA_OFF + ETH_MIN_FRAME_LEN);
};

/// Runtime one-click MIB30 (`0x1EC0_C1B8`) bypass bit for Wi-Fi RX -> PPE direct offload.
pub const NPU_MIB_V2_EXT_REG: u32 = 0x1EC0_C1B8;
pub const MIB30_V2_MAGIC: u32 = 0x5632;
pub const MIB30_FLAG_WIFI_RX_PPE_BYPASS: u32 = 1 << 2;

/// Hard safety budgets for a single `process_rro_v3_cmd` invocation (anti-cycle / anti-WDT).
///
/// `RRO_V3_MAX_IND_WALK = 8192` and `RRO_V3_MAX_PAGE_HOPS = 1024` (MT7996 max `msdu_pg_cnt`)
/// cover full valid hardware chains/commands. `RRO_V3_MAX_RXD_PER_CMD = 65536` covers the
/// full 13-bit `ind_count` (max 8191) with typical RXD counts. Hitting either the page-hop
/// or RXD budget is strictly an anti-infinite-loop / corrupted-ring safety abort: remaining
/// HW-owned pages are preserved (never freed back to `msdu_pg_pool`) and the corrupt
/// `IND_CMD` entry is still retired (`ack_sn` tail) so the RRO ring can never stall forever.
pub const RRO_V3_MAX_IND_WALK: u32 = 8_192;
pub const RRO_V3_MAX_PAGE_HOPS: u32 = 1_024;
pub const RRO_V3_MAX_RXD_PER_CMD: u32 = 65_536;

/// Hart1 `ERXD` hardware ring & shared queue addresses (validated HIF base).
#[derive(Copy, Clone, Debug)]
pub struct ErxdConfig {
    /// Validated PCIe HIF MMIO base for `ind_cmd` doorbell / `ack_sn`.
    pub hif_base: HifMmioBase,
    /// Offset from `hif_base` to `ind_cmd` kick register.
    pub ind_cmd_kick_off: u32,
    /// Offset from `hif_base` to `ack_sn` control register.
    pub ack_sn_off: u32,
    /// DRAM base of `ind_cmd` ring (`1536 × 8 B`).
    pub ind_cmd_ring_base: u32,
    /// DRAM base of RRO session table (`1024 × 8 B`: `[addr_elem_base, win_mask]`).
    pub session_tbl_base: u32,
    /// Shared single-seg `txq` bases (`[band0, band1]`, each `512 × 12 B`, owner bit in `w2[16]`).
    pub txq_base: [u32; 2],
    /// Shared multi-seg `mseg` bases (`[band0, band1]`, each `128 × 12 B`, owner bit in `w2[0]`).
    pub mseg_base: [u32; 2],
    /// Base address of RX packet buffer pool (`rx_pkt_buf_base`, 2 KiB stride per `buf_id`).
    pub rx_pkt_buf_base: u32,
}

/// Cumulative counters for Hart1 `ERXD`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ErxdStats {
    pub ind_cmds: u32,
    pub rxds_processed: u32,
    pub single_seg_enqueued: u32,
    pub multi_seg_enqueued: u32,
    pub txq_full_drops: u32,
    pub ack_sn_writes: u32,
    pub kicks: u32,
    pub pg_owner_timeouts: u32,
    pub dma_addr_rejects: u32,
    pub invalid_bufid_drops: u32,
    pub rro_budget_breaks: u32,
    pub ppe_tx_enqueued: u32,
    pub ppe_tx_kicks: u32,
    pub ppe_fallback_txq: u32,
}

/// Hart1 `ERXD` runtime state.
#[derive(Copy, Clone, Debug)]
pub struct ErxdState {
    pub ind_idx: u32,
    pub expected_gen: u8,
    pub txq_widx: [u32; 2],
    pub mseg_widx: [u32; 2],
    pub chaining: bool,
    pub mseg_abort: bool,
    pub mseg_segs: u8,
    pub mseg_seglen: u16,
    pub seg_bufid: [u16; MSEG_MAX_SEGS as usize],
    pub seg_len: [u16; MSEG_MAX_SEGS as usize],
    v3_txq_buf: [u16; 8],
    v3_txq_len: [u16; 8],
    v3_txq_cnt: u8,
    /// Local 16-page MSDU PG recycle buffer flushed in a batch at command end / full.
    msdu_free_buf: [u16; 16],
    msdu_free_cnt: u8,
    /// `TDMA_TX_RING0` descriptor ring base in Buffer SRAM (`type 132`, 2048 × 32 B; 0 = disabled).
    pub tdma_tx_ring_base: u32,
    /// Producer index (`CIDX`) for `TDMA_TX_RING0` (`0..2047`).
    pub tdma_tx_widx: u32,
    /// Cached `TDMA_TX_DIDX0` (`0..2047`, `u32::MAX` = uninitialized/stale).
    pub tdma_tx_didx_cached: u32,
    tdma_tx_pending: u32,
    /// Master enable for Wi-Fi RX -> `TDMA_TX_RING0` -> PPE direct offload (default: `true`).
    pub ppe_offload_enabled: bool,
    /// Mirrors `wifi_init.force_to_cpu != 0`: bypasses PPE direct offload when set.
    pub force_to_cpu: bool,
    /// Per-batch snapshot of `MIB30` bit 2 (`MIB30_FLAG_WIFI_RX_PPE_BYPASS`).
    mib30_ppe_bypass: bool,
    /// Host-only opt-in to read MSDU page RXDs via cached `cur_phys` (`0x8xxx_xxxx`)
    /// for cache-coherency simulation tests; on `riscv32`, `dcache-rro-0xfc2` always
    /// reads via `cur_phys` after `2×0xFC2 + rmb()`.
    #[cfg(not(target_arch = "riscv32"))]
    pub host_use_cached_rro_addr: bool,
    /// Test-only override for the page-hop safety bound (0 = use `RRO_V3_MAX_PAGE_HOPS`).
    #[cfg(test)]
    page_hop_limit_override: u32,
    pub stats: ErxdStats,
}

impl ErxdState {
    /// Local MSDU PG recycle batch capacity (matches `Erfl` 16-page cadence).
    const MSDU_PG_FREE_BATCH: usize = 16;

    /// Matches C `eagle_rxdmad_gen = 0` initial generation.
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            ind_idx: 0,
            expected_gen: 0,
            txq_widx: [0, 0],
            mseg_widx: [0, 0],
            chaining: false,
            mseg_abort: false,
            mseg_segs: 0,
            mseg_seglen: 0,
            seg_bufid: [0; MSEG_MAX_SEGS as usize],
            seg_len: [0; MSEG_MAX_SEGS as usize],
            v3_txq_buf: [0; 8],
            v3_txq_len: [0; 8],
            v3_txq_cnt: 0,
            msdu_free_buf: [0; 16],
            msdu_free_cnt: 0,
            tdma_tx_ring_base: 0,
            tdma_tx_widx: 0,
            tdma_tx_didx_cached: u32::MAX,
            tdma_tx_pending: 0,
            ppe_offload_enabled: true,
            force_to_cpu: false,
            mib30_ppe_bypass: false,
            #[cfg(not(target_arch = "riscv32"))]
            host_use_cached_rro_addr: false,
            #[cfg(test)]
            page_hop_limit_override: 0,
            stats: ErxdStats {
                ind_cmds: 0,
                rxds_processed: 0,
                single_seg_enqueued: 0,
                multi_seg_enqueued: 0,
                txq_full_drops: 0,
                ack_sn_writes: 0,
                kicks: 0,
                pg_owner_timeouts: 0,
                dma_addr_rejects: 0,
                invalid_bufid_drops: 0,
                rro_budget_breaks: 0,
                ppe_tx_enqueued: 0,
                ppe_tx_kicks: 0,
                ppe_fallback_txq: 0,
            },
        }
    }

    /// Configure `TDMA_TX_RING0` Buffer SRAM descriptor base (`type 132`, 2048 × 32 B).
    /// Setting a new base resets the local `tdma_tx_widx` producer cursor and cached `DIDX`.
    #[inline]
    pub fn set_tdma_tx_ring_base(&mut self, base: u32) {
        if self.tdma_tx_ring_base != base {
            self.tdma_tx_ring_base = base;
            self.tdma_tx_widx = 0;
            self.tdma_tx_didx_cached = u32::MAX;
            self.tdma_tx_pending = 0;
        }
    }

    /// Configure `TDMA_TX_RING0` base and initial producer index (`init_idx`), resetting
    /// the cached `DIDX` so the next submission refreshes from `TDMA_TX_DIDX0_REG`.
    #[inline]
    pub fn set_tdma_tx_ring(&mut self, base: u32, init_idx: u32) {
        self.tdma_tx_ring_base = base;
        self.tdma_tx_widx = init_idx & TDMA_TX_RING_MASK;
        self.tdma_tx_didx_cached = u32::MAX;
        self.tdma_tx_pending = 0;
    }

    /// Enable or disable Wi-Fi RX -> `TDMA_TX_RING0` -> PPE direct offload (default: enabled).
    #[inline]
    pub fn set_ppe_offload_enabled(&mut self, enabled: bool) {
        self.ppe_offload_enabled = enabled;
    }

    /// Sync `wifi_init.force_to_cpu != 0` flag to bypass PPE direct offload.
    #[inline]
    pub fn set_force_to_cpu(&mut self, force: bool) {
        self.force_to_cpu = force;
    }

    /// Snapshot `MIB30` (`0x1EC0_C1B8`) bit 2 once per poll batch (zero per-frame MMIO).
    #[inline(always)]
    fn read_mib30_ppe_bypass<H: MmioOps>(hal: &H) -> bool {
        let v = hal.read32(NPU_MIB_V2_EXT_REG);
        (v >> 16) == MIB30_V2_MAGIC && (v & MIB30_FLAG_WIFI_RX_PPE_BYPASS) != 0
    }

    /// Batch-kick `TDMA_TX_CIDX0` (`0x1FB5_0808`) after writing one or more `TDMA_TX_RING0` descriptors.
    #[inline(never)]
    fn kick_tdma_tx_ring0<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        if self.tdma_tx_pending == 0 {
            return;
        }
        hal.fence_rw();
        hal.write32(TDMA_TX_CIDX0_REG, self.tdma_tx_widx & TDMA_TX_RING_MASK);
        self.tdma_tx_pending = 0;
        self.stats.ppe_tx_kicks = self.stats.ppe_tx_kicks.wrapping_add(1);
    }

    /// Attempt M1 zero-CPU Wi-Fi Uplink -> `TDMA_TX_RING0 (0x1FB5_0800)` -> PPE submission for a
    /// single-segment 802.3 RXD frame. Returns `true` if submitted to PPE, or `false` to safely
    /// fall back to `txq[1]` -> Hart 3 -> Host-Out without dropping or stalling.
    #[inline(never)]
    fn try_push_tdma_tx_ppe<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        buf_id: u16,
        info: u32,
        ppe_eligible: bool,
    ) -> bool {
        if !ppe_eligible
            || !self.ppe_offload_enabled
            || self.mib30_ppe_bypass
            || self.force_to_cpu
            || crate::wifi_is_force_to_cpu()
            || self.tdma_tx_ring_base == 0
            || cfg.rx_pkt_buf_base == 0
        {
            return false;
        }
        // Require single-seg (`info & 1 == 0`), 802.3 header-translated (`info & 2 != 0`),
        // no RXD error (`info & 4 == 0`), and normal `ind_reason == 0` (`info >> 28 == 0`).
        if (info & 0xF000_0007) != 2 {
            return false;
        }

        let raw_len = (info >> 3) & 0x3FFF;
        let hdr_off = (info >> 16) & 0xFE;
        if raw_len <= hdr_off {
            return false;
        }
        let eth_len = raw_len - hdr_off;
        let tx_len = if eth_len < ETH_MIN_FRAME_LEN {
            ETH_MIN_FRAME_LEN
        } else {
            eth_len
        };
        if hdr_off.wrapping_add(tx_len) > RX_PKT_BUF_STRIDE - RX_PKT_DATA_OFF {
            return false;
        }

        let cidx = self.tdma_tx_widx & TDMA_TX_RING_MASK;
        let mut didx = self.tdma_tx_didx_cached;
        let mut free_slots = if didx <= TDMA_TX_RING_MASK {
            didx.wrapping_sub(cidx).wrapping_sub(1) & TDMA_TX_RING_MASK
        } else {
            0
        };
        if free_slots < TDMA_TX_MIN_FREE_SLOTS {
            let raw = hal.read32(TDMA_TX_DIDX0_REG);
            if raw == u32::MAX {
                self.tdma_tx_didx_cached = u32::MAX;
                return false;
            }
            didx = raw & TDMA_TX_RING_MASK;
            self.tdma_tx_didx_cached = didx;
            free_slots = didx.wrapping_sub(cidx).wrapping_sub(1) & TDMA_TX_RING_MASK;
            if free_slots < TDMA_TX_MIN_FREE_SLOTS {
                return false;
            }
        }

        let desc = self.tdma_tx_ring_base.wrapping_add(cidx << 5);
        let desc_w1 = hal.read32(desc.wrapping_add(4));
        if desc_w1 == u32::MAX || (desc_w1 & TDMA_TX_DESC_DDONE_BIT) == 0 {
            return false;
        }

        let pkt_addr = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, buf_id as u32)
            .wrapping_add(RX_PKT_DATA_OFF)
            .wrapping_add(hdr_off);
        if eth_len < ETH_MIN_FRAME_LEN {
            let mut pad = eth_len;
            while pad < ETH_MIN_FRAME_LEN {
                hal.write8(pkt_addr.wrapping_add(pad), 0);
                pad += 1;
            }
        }

        // Strict descriptor publish order (preserving pre-initialized `desc[5] = 0x7F40_87FF`):
        // 1. `desc[4] (+0x10)` = owner bit + `buf_id << 14`
        // 2. `desc[2] (+0x08)` = physical DMA address (`(pkt_addr & 0x3FFF_FFFF) | 0x8000_0000`)
        // 3. `fence_rw()`
        // 4. `desc[1] (+0x04)` = `tx_len & 0xFFFF` (clears bit 31 `DDONE` to hand off to HW)
        hal.write32(
            desc.wrapping_add(16),
            TDMA_TX_DESC_BUF_OWNER_BIT | ((buf_id as u32) << 14),
        );
        hal.write32(
            desc.wrapping_add(8),
            (pkt_addr & 0x3FFF_FFFF) | 0x8000_0000,
        );
        hal.fence_rw();
        hal.write32(desc.wrapping_add(4), tx_len & 0xFFFF);

        self.tdma_tx_widx = cidx.wrapping_add(1) & TDMA_TX_RING_MASK;
        self.tdma_tx_pending = self.tdma_tx_pending.wrapping_add(1);
        self.stats.ppe_tx_enqueued = self.stats.ppe_tx_enqueued.wrapping_add(1);
        if self.tdma_tx_pending >= TDMA_TX_KICK_BATCH {
            self.kick_tdma_tx_ring0(hal);
        }
        true
    }

    /// Flush up to `ERXD_BRIDGE_BATCH` (8) single-segment RRO v3 frames into `txq[1]`
    /// under a single `EAGLE_TXQ` HW-mutex acquisition and a single `fence_rw()` before
    /// publishing owner bits (`+8`), returning any dropped `buf_id`s after unlocking.
    #[inline(never)]
    fn flush_v3_txq_batch<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
    ) {
        let n = (self.v3_txq_cnt as usize).min(Self::ERXD_BRIDGE_BATCH);
        if n == 0 {
            return;
        }
        self.v3_txq_cnt = 0;

        let txq_base = cfg.txq_base[1];
        if txq_base == 0 {
            self.stats.txq_full_drops = self.stats.txq_full_drops.wrapping_add(n as u32);
            if let Some(slice) = self.v3_txq_buf.get(..n) {
                let _ = rx_bufid_pool.free_batch_fenced_checked(
                    hal,
                    slice,
                    &mut self.stats.invalid_bufid_drops,
                );
            }
            return;
        }

        let mut drop_buf = [0u16; Self::ERXD_BRIDGE_BATCH];
        let mut drop_cnt = 0usize;
        {
            // SPSC ring (`txq[1]`, single producer Hart 1 -> single consumer Hart 3):
            // synchronized via `fence_rw()` + owner-bit (`+8` bit 16) without HW_MUTEX 10.
            let start_idx = self.txq_widx[1] & TXQ_RING_MASK;
            let mut staged = 0usize;
            let mut i = 0usize;
            while i < n {
                let slot = i & (Self::ERXD_BRIDGE_BATCH - 1);
                let buf_id = self.v3_txq_buf[slot];
                let seg_len = self.v3_txq_len[slot];
                let idx = start_idx.wrapping_add(staged as u32) & TXQ_RING_MASK;
                let e = txq_base.wrapping_add((idx << 3).wrapping_add(idx << 2));
                if (hal.read32(e.wrapping_add(8)) & 0x0001_0000) != 0 {
                    self.stats.txq_full_drops = self.stats.txq_full_drops.wrapping_add(1);
                    drop_buf[drop_cnt & (Self::ERXD_BRIDGE_BATCH - 1)] = buf_id;
                    drop_cnt += 1;
                } else {
                    hal.write32(e, buf_id as u32);
                    hal.write32(e.wrapping_add(4), (seg_len as u32) << 16);
                    // Reuse `v3_txq_len[staged]` to remember `seg_len` for tail owner write.
                    self.v3_txq_len[staged & (Self::ERXD_BRIDGE_BATCH - 1)] = seg_len;
                    staged += 1;
                }
                i += 1;
            }
            if staged > 0 {
                hal.fence_rw();
                let mut k = 0usize;
                while k < staged {
                    let idx = start_idx.wrapping_add(k as u32) & TXQ_RING_MASK;
                    let e = txq_base.wrapping_add((idx << 3).wrapping_add(idx << 2));
                    let seg_len = self.v3_txq_len[k & (Self::ERXD_BRIDGE_BATCH - 1)] as u32;
                    hal.write32(e.wrapping_add(8), (3u32 << 16) | seg_len);
                    k += 1;
                }
                self.txq_widx[1] = start_idx.wrapping_add(staged as u32) & TXQ_RING_MASK;
                self.stats.single_seg_enqueued =
                    self.stats.single_seg_enqueued.wrapping_add(staged as u32);
            }
        }
        if drop_cnt > 0 {
            if let Some(slice) = drop_buf.get(..drop_cnt) {
                let _ = rx_bufid_pool.free_batch_fenced_checked(
                    hal,
                    slice,
                    &mut self.stats.invalid_bufid_drops,
                );
            }
        }
    }

    /// Atomically enqueue all `count` segments of a multi-segment RX frame into `mseg[band]`
    /// using SPSC owner-bit handoff (`fence_rw()` before publishing `+8` owner bits).
    ///
    /// Pre-checks that all `count` consecutive slots are free before writing any slot,
    /// eliminating partial/orphan segments without `last_bit` that would permanently stall Hart 3.
    #[cold]
    #[inline(never)]
    fn push_mseg_chain<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        mseg_base: u32,
        band: usize,
        count: usize,
    ) -> bool {
        if mseg_base == 0 || count == 0 || count > MSEG_MAX_SEGS as usize {
            self.stats.txq_full_drops = self.stats.txq_full_drops.wrapping_add(1);
            return false;
        }
        let b = band & 1;
        let start_idx = self.mseg_widx[b] & MSEG_RING_MASK;

        // Phase 1: atomic pre-check that all `count` consecutive slots are free.
        let mut k = 0usize;
        while k < count {
            let idx = start_idx.wrapping_add(k as u32) & MSEG_RING_MASK;
            let e = mseg_base.wrapping_add((idx << 3).wrapping_add(idx << 2));
            if (hal.read32(e.wrapping_add(8)) & 1) != 0 {
                self.stats.txq_full_drops = self.stats.txq_full_drops.wrapping_add(1);
                return false;
            }
            k += 1;
        }

        // Phase 2: write payload words (+0 buf_id, +4 seg_len|frame_len) for all slots.
        k = 0;
        while k < count {
            let idx = start_idx.wrapping_add(k as u32) & MSEG_RING_MASK;
            let e = mseg_base.wrapping_add((idx << 3).wrapping_add(idx << 2));
            hal.write32(e, self.seg_bufid[k] as u32);
            hal.write32(
                e.wrapping_add(4),
                ((self.seg_len[k] as u32) << 16) | (self.mseg_seglen as u32),
            );
            k += 1;
        }

        // Order all payload stores before publishing any owner bit.
        hal.fence_rw();

        // Phase 3: publish owner + flags (+8) for all `count` slots.
        k = 0;
        while k < count {
            let idx = start_idx.wrapping_add(k as u32) & MSEG_RING_MASK;
            let e = mseg_base.wrapping_add((idx << 3).wrapping_add(idx << 2));
            let last_bit = if k + 1 == count { 1u8 } else { 0u8 };
            let flags = (last_bit << 1) | ((count as u8) << 5) | (((k as u8) + 1) << 2);
            hal.write32(e.wrapping_add(8), (flags | 1) as u32);
            k += 1;
        }

        self.mseg_widx[b] = start_idx.wrapping_add(count as u32) & MSEG_RING_MASK;
        self.stats.multi_seg_enqueued = self.stats.multi_seg_enqueued.wrapping_add(count as u32);
        true
    }

    /// Abort an in-progress multi-segment chain, returning all already-staged `seg_bufid`s
    /// back to `rx_bufid_pool` without leaking.
    #[inline(never)]
    fn abort_mseg_chain<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
        more_segs: bool,
    ) {
        if self.chaining {
            if !self.mseg_abort {
                let staged = (self.mseg_segs as usize).min(MSEG_MAX_SEGS as usize);
                if staged > 0 {
                    if let Some(slice) = self.seg_bufid.get(..staged) {
                        let _ = rx_bufid_pool.free_batch_fenced_checked(
                            hal,
                            slice,
                            &mut self.stats.invalid_bufid_drops,
                        );
                    }
                }
            }
            self.mseg_segs = 0;
            self.mseg_seglen = 0;
            if more_segs {
                self.mseg_abort = true;
            } else {
                self.chaining = false;
                self.mseg_abort = false;
            }
        }
    }

    /// Feed one RRO v3 RXD into `TDMA_TX_RING0` -> PPE (M1 zero-CPU fast path) or fall back
    /// to `txq[1]` (single-seg) / `mseg[1]` (multi-seg chain), mirroring
    /// `ClankerNPU/npu_wifi_eagle_dp.c:1074-1144` (`eagle_v3_rxd_frame`).
    #[inline(never)]
    fn v3_rxd_frame<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
        buf_id: u16,
        seg_len: u16,
        info: u32,
        ppe_eligible: bool,
    ) {
        if (info & 1) == 0 && !self.chaining {
            // Always stamp `+0` metadata header in the 128 B headroom before PPE/txq handoff
            // so Hart 3 `drain_ppe_wifi_buf` recovers `seg_len` and `info` on PPE miss.
            if cfg.rx_pkt_buf_base != 0 {
                hal.write32(crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, buf_id as u32), info);
            }
            if self.try_push_tdma_tx_ppe(hal, cfg, buf_id, info, ppe_eligible) {
                return;
            }
            if self.tdma_tx_ring_base != 0 {
                self.stats.ppe_fallback_txq = self.stats.ppe_fallback_txq.wrapping_add(1);
            }
            let pos = (self.v3_txq_cnt as usize) & (Self::ERXD_BRIDGE_BATCH - 1);
            self.v3_txq_buf[pos] = buf_id;
            self.v3_txq_len[pos] = seg_len;
            self.v3_txq_cnt = self.v3_txq_cnt.wrapping_add(1);
            if self.v3_txq_cnt as usize >= Self::ERXD_BRIDGE_BATCH {
                self.flush_v3_txq_batch(hal, cfg, rx_bufid_pool);
            }
            return;
        }

        self.v3_rxd_mseg_slow(hal, cfg, rx_bufid_pool, buf_id, seg_len, info);
    }

    /// Cold multi-segment chain assembly for RRO v3 RXDs, split out of `v3_rxd_frame`
    /// to keep the single-segment fast path compact inside Hart 1's 8 KiB I-Cache.
    #[cold]
    #[inline(never)]
    fn v3_rxd_mseg_slow<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
        buf_id: u16,
        seg_len: u16,
        info: u32,
    ) {
        if self.chaining && self.mseg_abort {
            let _ = rx_bufid_pool.free_batch_fenced_checked(
                hal,
                &[buf_id],
                &mut self.stats.invalid_bufid_drops,
            );
            if (info & 1) == 0 {
                self.chaining = false;
                self.mseg_abort = false;
                self.mseg_segs = 0;
                self.mseg_seglen = 0;
            }
            return;
        }

        if !self.chaining {
            self.mseg_abort = false;
            self.mseg_segs = 0;
            self.mseg_seglen = 0;
            self.chaining = true;
            if cfg.rx_pkt_buf_base != 0 {
                hal.write32(crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, buf_id as u32), info);
            }
        }

        let sidx = (self.mseg_segs as usize).min((MSEG_MAX_SEGS as usize) - 1);
        self.seg_len[sidx] = seg_len;
        self.seg_bufid[sidx] = buf_id;
        self.mseg_seglen = self.mseg_seglen.wrapping_add(seg_len);
        self.mseg_segs = self.mseg_segs.wrapping_add(1);

        if (info & 1) != 0 {
            if self.mseg_segs > MSEG_MAX_SEGS - 1 {
                self.mseg_abort = true;
                let _ = rx_bufid_pool.free_batch_fenced_checked(
                    hal,
                    &self.seg_bufid,
                    &mut self.stats.invalid_bufid_drops,
                );
                self.mseg_segs = 0;
                self.mseg_seglen = 0;
            }
            return;
        }

        let count = self.mseg_segs.min(MSEG_MAX_SEGS) as usize;
        if cfg.rx_pkt_buf_base != 0 && count > 0 {
            let head_addr =
                crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, self.seg_bufid[0] as u32);
            let old = hal.read32(head_addr);
            hal.write32(
                head_addr,
                (old & 0xFFFE_0007) | (((self.mseg_seglen as u32) & 0x3FFF) << 3),
            );
        }
        if self.v3_txq_cnt > 0 {
            self.flush_v3_txq_batch(hal, cfg, rx_bufid_pool);
        }
        if !self.push_mseg_chain(hal, cfg.mseg_base[1], 1, count) {
            if let Some(slice) = self.seg_bufid.get(..count) {
                let _ = rx_bufid_pool.free_batch_fenced_checked(
                    hal,
                    slice,
                    &mut self.stats.invalid_bufid_drops,
                );
            }
        }
        self.chaining = false;
        self.mseg_segs = 0;
        self.mseg_seglen = 0;
    }

    /// Batch size for amortized `EAGLE_TXQ` HW-mutex bridge enqueue in `poll_batch` (v3.0).
    const ERXD_BRIDGE_BATCH: usize = 8;

    /// Flush batched single-seg (`txq[1]`) and multi-seg (`mseg[1]`) bridge entries under
    /// a single `EAGLE_TXQ` HW-mutex acquisition and a single `fence_rw()` before publishing
    /// owner bits, preserving exact FIFO order.
    /// Legacy v3.0 helper (excluded from RV32 firmware builds; retained for host unit/sim tests).
    #[cfg(any(test, not(target_arch = "riscv32")))]
    #[inline(never)]
    fn flush_bridge_batch<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        entries: &[(u16, u16, bool); Self::ERXD_BRIDGE_BATCH],
        len: usize,
    ) {
        let txq_base = cfg.txq_base[1];
        let mseg_base = cfg.mseg_base[1];
        if len == 0 || (txq_base == 0 && mseg_base == 0) {
            return;
        }
        let g = hal.lock(hw_mutex_id::EAGLE_TXQ);
        if !g.is_locked() {
            return;
        }
        let mut owner_addrs = [0u32; Self::ERXD_BRIDGE_BATCH];
        let mut owner_vals = [0u32; Self::ERXD_BRIDGE_BATCH];
        let mut staged = 0usize;

        let mut i = 0usize;
        let n = len.min(Self::ERXD_BRIDGE_BATCH);
        while i < n {
            let (buf_id, pkt_len, is_mseg) = entries[i & (Self::ERXD_BRIDGE_BATCH - 1)];
            if !is_mseg {
                if txq_base != 0 {
                    let idx = self.txq_widx[1] & TXQ_RING_MASK;
                    let off = (idx << 3).wrapping_add(idx << 2);
                    let e = txq_base.wrapping_add(off);
                    if (hal.read32(e.wrapping_add(8)) & 0x0001_0000) != 0 {
                        self.stats.txq_full_drops = self.stats.txq_full_drops.wrapping_add(1);
                    } else {
                        hal.write32(e, buf_id as u32);
                        hal.write32(e.wrapping_add(4), (pkt_len as u32) << 16);
                        let slot = staged & (Self::ERXD_BRIDGE_BATCH - 1);
                        owner_addrs[slot] = e.wrapping_add(8);
                        owner_vals[slot] = ((2u32 | 1u32) << 16) | (pkt_len as u32);
                        staged += 1;
                        self.txq_widx[1] = idx.wrapping_add(1) & TXQ_RING_MASK;
                        self.stats.single_seg_enqueued =
                            self.stats.single_seg_enqueued.wrapping_add(1);
                    }
                }
            } else if mseg_base != 0 {
                let idx = self.mseg_widx[1] & MSEG_RING_MASK;
                let off = (idx << 3).wrapping_add(idx << 2);
                let e = mseg_base.wrapping_add(off);
                if (hal.read32(e.wrapping_add(8)) & 1) != 0 {
                    self.stats.txq_full_drops = self.stats.txq_full_drops.wrapping_add(1);
                } else {
                    hal.write32(e, buf_id as u32);
                    hal.write32(
                        e.wrapping_add(4),
                        ((pkt_len as u32) << 16) | (pkt_len as u32),
                    );
                    let slot = staged & (Self::ERXD_BRIDGE_BATCH - 1);
                    owner_addrs[slot] = e.wrapping_add(8);
                    owner_vals[slot] = (0x26u32) | 1u32;
                    staged += 1;
                    self.mseg_widx[1] = idx.wrapping_add(1) & MSEG_RING_MASK;
                    self.stats.multi_seg_enqueued =
                        self.stats.multi_seg_enqueued.wrapping_add(1);
                }
            }
            i += 1;
        }

        if staged > 0 {
            hal.fence_rw();
            let mut k = 0usize;
            while k < staged {
                let slot = k & (Self::ERXD_BRIDGE_BATCH - 1);
                hal.write32(owner_addrs[slot], owner_vals[slot]);
                k += 1;
            }
        }
    }

    /// Process one 128 B MSDU page chain (up to 5 × 24 B RXDs per page, bounded to `MSEG_MAX_SEGS`).
    ///
    /// Matches C RRO v3 semantics:
    /// - Page is valid/ready when `(owner & MSDU_PG_OWNER_BIT) == 0` (HW clears bit 31).
    /// - `elem_rxd_count` comes from `addr_elem.edata[14:4]` (clamped to `MSDU_PG_MAX_RXD = 5`
    ///   per page, decrementing across chained pages).
    /// - 24 B RXD: `+0` `buf_addr`, `+4` `rxd1` (`len = (rxd1 >> 16) & 0x3FFF`, bit 30 = LS0),
    ///   `+16` `rxd4` (`buf_id = rxd4 & 0xFFFF`).
    #[cfg(any(test, not(target_arch = "riscv32")))]
    #[inline(always)]
    fn process_msdu_page<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        mut page_addr: u32,
        mut remaining_rxds: u32,
        batch_buf: &mut [(u16, u16, bool); Self::ERXD_BRIDGE_BATCH],
        batch_len: &mut usize,
    ) -> u32 {
        let mut delivered = 0u32;
        let mut hops = 0u8;
        while page_addr != 0 && remaining_rxds > 0 && hops < MSEG_MAX_SEGS {
            if !crate::gate::gate_dma_range_ok(
                page_addr,
                crate::bufid::MSDU_PG_SIZE,
                crate::bufid::MSDU_PG_SIZE,
            ) {
                self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                break;
            }
            let page_u = crate::to_uncached_addr(page_addr);
            let owner = hal.read32(page_u.wrapping_add(MSDU_PG_OWNER_OFF));
            if owner == u32::MAX || (owner & MSDU_PG_OWNER_BIT) != 0 {
                break;
            }
            hal.rmb();
            let page_count = remaining_rxds.min(MSDU_PG_MAX_RXD);
            let mut i = 0u32;
            while i < page_count {
                let rxd_addr = page_u.wrapping_add((i << 4).wrapping_add(i << 3));
                let buf_addr = hal.read32(rxd_addr);
                if buf_addr != 0 {
                    let rxd1 = hal.read32(rxd_addr.wrapping_add(4));
                    let rxd4 = hal.read32(rxd_addr.wrapping_add(16));
                    let pkt_len = ((rxd1 >> 16) & 0x3FFF) as u16;
                    let is_mseg = (rxd1 & RXD1_LS0_BIT) == 0;
                    let buf_id = (rxd4 & 0xFFFF) as u16;
                    if (buf_id as u32) < crate::bufid::RX_BUFID_COUNT {
                        let slot = *batch_len & (Self::ERXD_BRIDGE_BATCH - 1);
                        batch_buf[slot] = (buf_id, pkt_len, is_mseg);
                        *batch_len += 1;
                        if *batch_len >= Self::ERXD_BRIDGE_BATCH {
                            self.flush_bridge_batch(hal, cfg, batch_buf, *batch_len);
                            *batch_len = 0;
                        }
                        delivered += 1;
                        self.stats.rxds_processed = self.stats.rxds_processed.wrapping_add(1);
                    } else {
                        self.stats.invalid_bufid_drops =
                            self.stats.invalid_bufid_drops.wrapping_add(1);
                    }
                }
                i += 1;
            }
            remaining_rxds = remaining_rxds.saturating_sub(page_count);
            let next_page = if remaining_rxds > 0 && hops + 1 < MSEG_MAX_SEGS {
                let np = hal.read32(page_u.wrapping_add(MSDU_PG_NEXT_OFF));
                if np == page_addr {
                    self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                    0
                } else {
                    np
                }
            } else {
                0
            };
            hal.fence_rw();
            hal.write32(
                page_u.wrapping_add(MSDU_PG_OWNER_OFF),
                owner | MSDU_PG_OWNER_BIT,
            );
            page_addr = next_page;
            hops += 1;
        }
        delivered
    }

    /// S0 hot path: poll up to `budget` RRO v3 `ind_cmd` entries, walk 8 B `addr_elem` slots
    /// and 128 B MSDU pages, enqueue to `txq`/`mseg`, update `ack_sn` every 4 + tail, and kick
    /// every 16 + tail.
    /// Legacy v3.0 `poll_batch` (excluded from RV32 firmware builds; retained for host unit/sim
    /// tests — production Hart 1 exclusively calls `poll_batch_rro_v3`).
    #[cfg(any(test, not(target_arch = "riscv32")))]
    #[inline(always)]
    pub fn poll_batch<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        budget: u32,
    ) -> u32 {
        let mut processed = 0u32;
        let mut pending_ack = 0u32;
        let mut pending_kick = 0u32;
        let mut last_ack_word = 0u32;
        let mut batch_buf = [(0u16, 0u16, false); Self::ERXD_BRIDGE_BATCH];
        let mut batch_len = 0usize;

        let ack_reg = crate::resolve_hif_reg(cfg.hif_base, cfg.ack_sn_off);
        let kick_reg = crate::resolve_hif_reg(cfg.hif_base, cfg.ind_cmd_kick_off);

        while processed < budget {
            let entry_addr = cfg.ind_cmd_ring_base.wrapping_add(self.ind_idx << 3);
            let data1 = hal.read32(entry_addr.wrapping_add(4));
            if data1 == u32::MAX {
                break;
            }
            let gen = ((data1 >> 29) & 0x07) as u8;
            if gen != self.expected_gen {
                break;
            }
            hal.rmb();
            let data0 = hal.read32(entry_addr);

            let seq_id = data0 & 0x0FFF;
            let session_id = seq_id & RRO_SESSION_MASK;
            let start_seq = (data0 >> 16) & 0x0FFF;
            let ind_count = data1 & 0x1FFF;
            let walk_count = ind_count.min(RRO_V3_MAX_IND_WALK);

            // Always read session_tbl fresh per ind_cmd so concurrent host session
            // teardown/reconfiguration never exposes a stale elem_base.
            let sess_addr = cfg.session_tbl_base.wrapping_add(session_id << 3);
            let elem_base = hal.read32(sess_addr);
            let win_mask = hal.read32(sess_addr.wrapping_add(4));

            if elem_base != 0 {
                if !crate::gate::gate_dma_range_ok(elem_base, 8, 4) {
                    self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                } else {
                    let mut k = 0u32;
                    while k < walk_count {
                        let seq_slot = start_seq.wrapping_add(k) & win_mask;
                        let elem_addr = elem_base.wrapping_add(seq_slot << 3);
                        if !crate::gate::gate_dma_range_ok(elem_addr, 8, 4) {
                            self.stats.dma_addr_rejects =
                                self.stats.dma_addr_rejects.wrapping_add(1);
                            break;
                        }
                        let page_addr = hal.read32(elem_addr);
                        let edata = hal.read32(elem_addr.wrapping_add(4));
                        let rxd_count = (edata >> 4) & 0x07FF;
                        if page_addr != 0 && rxd_count > 0 {
                            self.process_msdu_page(
                                hal,
                                cfg,
                                page_addr,
                                rxd_count,
                                &mut batch_buf,
                                &mut batch_len,
                            );
                            hal.write32(elem_addr, 0);
                            hal.write32(elem_addr.wrapping_add(4), 0);
                        }
                        k += 1;
                    }
                }
            }

            // Exact C `ack_sn = ((last_seq & 0xFFF) << 16) | (seq_id & 0xFFF)`
            let last_seq = start_seq.wrapping_add(ind_count.saturating_sub(1)) & 0x0FFF;
            last_ack_word = (last_seq << 16) | seq_id;

            // Advance ind_idx with conditional wrap (zero divide!).
            self.ind_idx += 1;
            if self.ind_idx >= IND_CMD_RING_SIZE {
                self.ind_idx = 0;
                self.expected_gen = self.expected_gen.wrapping_add(1) & 0x07;
            }

            processed += 1;
            pending_ack += 1;
            pending_kick += 1;
            self.stats.ind_cmds = self.stats.ind_cmds.wrapping_add(1);

            if pending_ack >= ERXD_ACK_SN_BATCH {
                // Flush pending bridge entries strictly before advancing ack_sn.
                if batch_len > 0 {
                    self.flush_bridge_batch(hal, cfg, &batch_buf, batch_len);
                    batch_len = 0;
                }
                if let Some(reg) = ack_reg {
                    hal.wmb();
                    hal.write32(reg, last_ack_word);
                    self.stats.ack_sn_writes = self.stats.ack_sn_writes.wrapping_add(1);
                }
                pending_ack = 0;
            }

            if pending_kick >= ERXD_KICK_BATCH {
                if let Some(reg) = kick_reg {
                    // Exact C `npu_wifi_eagle_dp.c:1275-1276`: write last-processed slot
                    // (`next ? next - 1 : EAGLE_RX_RING_MAX_IDX`).
                    let last_idx = if self.ind_idx == 0 {
                        IND_CMD_RING_SIZE - 1
                    } else {
                        self.ind_idx - 1
                    };
                    hal.ring_kick_reg(reg, last_idx);
                    self.stats.kicks = self.stats.kicks.wrapping_add(1);
                }
                pending_kick = 0;
            }
        }

        if batch_len > 0 {
            self.flush_bridge_batch(hal, cfg, &batch_buf, batch_len);
        }

        // Flush tail ack_sn and doorbell kick.
        if pending_ack > 0 {
            if let Some(reg) = ack_reg {
                hal.wmb();
                hal.write32(reg, last_ack_word);
                self.stats.ack_sn_writes = self.stats.ack_sn_writes.wrapping_add(1);
            }
        }
        if pending_kick > 0 {
            if let Some(reg) = kick_reg {
                let last_idx = if self.ind_idx == 0 {
                    IND_CMD_RING_SIZE - 1
                } else {
                    self.ind_idx - 1
                };
                hal.ring_kick_reg(reg, last_idx);
                self.stats.kicks = self.stats.kicks.wrapping_add(1);
            }
        }

        processed
    }

    #[inline(never)]
    fn write_ack_sn<H: MmioOps + CacheOps>(&mut self, hal: &H, cfg: &ErxdConfig, seq_id: u32, seq_num: u32) {
        if let Some(ack_reg) = crate::resolve_hif_reg(cfg.hif_base, cfg.ack_sn_off) {
            hal.wmb();
            hal.write32(ack_reg, ((seq_num & 0x0FFF) << 16) | (seq_id & 0x0FFF));
            self.stats.ack_sn_writes = self.stats.ack_sn_writes.wrapping_add(1);
        }
    }

    #[inline(never)]
    fn delay_cycles<H: CycleCounter>(hal: &H, cycles: u32) {
        let start = hal.mcycle();
        let mut spins = 0u32;
        while hal.mcycle().wrapping_sub(start) < cycles && spins < cycles {
            core::hint::spin_loop();
            spins += 1;
        }
    }

    /// Wait up to `100 × 400` cycles (`50 us` at 800 MHz) for HW to clear the MSDU page
    /// owner bit. Returns `0` = ready; any nonzero result (`1` = timed out with the owner
    /// bit still set, `2` = bus fault `owner == 0xFFFF_FFFF`) makes the caller record
    /// `pg_owner_timeouts`, abort the page walk, and only attempt owner-checked reclamation
    /// via `try_free_msdu_page(..., true)` so HW-owned pages are never returned to the pool.
    #[inline(always)]
    fn msdu_pg_owner_wait<H: MmioOps + CacheOps + CycleCounter>(hal: &H, page: u32) -> u8 {
        let mut tries = 100u32;
        loop {
            let owner = hal.read32(page.wrapping_add(MSDU_PG_OWNER_OFF));
            if owner == u32::MAX {
                return 2;
            }
            if (owner & MSDU_PG_OWNER_BIT) == 0 {
                hal.rmb();
                return 0;
            }
            if tries == 0 {
                return 1;
            }
            tries -= 1;
            Self::delay_cycles(hal, 400);
        }
    }

    /// Safely return a SW-owned 128 B MSDU page to `msdu_pg_pool`.
    ///
    /// When `require_sw_owner_check` is true (e.g., abnormal abort before `msdu_pg_owner_wait`
    /// succeeded on this page), validates the DMA range and checks that HW has already cleared
    /// `MSDU_PG_OWNER_BIT` so HW-owned pages are never freed back to the SW pool.
    #[inline(never)]
    fn try_free_msdu_page<H: MmioOps + CacheOps + HwMutexOps>(
        hal: &H,
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        cur_phys: u32,
        require_sw_owner_check: bool,
    ) -> bool {
        if msdu_pg_pool.pages_base == 0 || cur_phys == 0 {
            return false;
        }
        let delta = cur_phys.wrapping_sub(msdu_pg_pool.pages_base) & 0x3FFF_FFFF;
        let pg_id = delta >> 7;
        if (delta & 0x7F) != 0 || pg_id >= crate::bufid::MSDU_PG_COUNT {
            return false;
        }
        if require_sw_owner_check {
            if !crate::gate::gate_dma_range_ok(
                cur_phys,
                crate::bufid::MSDU_PG_SIZE,
                crate::bufid::MSDU_PG_SIZE,
            ) {
                return false;
            }
            let owner =
                hal.read32(crate::to_uncached_addr(cur_phys).wrapping_add(MSDU_PG_OWNER_OFF));
            if owner == u32::MAX || (owner & MSDU_PG_OWNER_BIT) != 0 {
                return false;
            }
        }
        msdu_pg_pool.free_one(hal, pg_id as u16)
    }

    /// Cold helper: return a linked MSDU page chain to `msdu_pg_pool` when a safety
    /// break abandons the walk so no pages leak back to HW ownership.
    #[cold]
    #[inline(never)]
    fn free_msdu_page_chain<H: MmioOps + CacheOps + HwMutexOps>(
        hal: &H,
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        mut cur_phys: u32,
    ) {
        let mut left = 4_096u32;
        while cur_phys != 0 && left > 0 {
            if !crate::gate::gate_dma_range_ok(
                cur_phys,
                crate::bufid::MSDU_PG_SIZE,
                crate::bufid::MSDU_PG_SIZE,
            ) {
                break;
            }
            let cur_page = crate::to_uncached_addr(cur_phys);
            // Never return a HW-owned page (or a 0xFFFF_FFFF bus-fault owner) to the SW pool.
            let owner = hal.read32(cur_page.wrapping_add(MSDU_PG_OWNER_OFF));
            if owner == u32::MAX || (owner & MSDU_PG_OWNER_BIT) != 0 {
                break;
            }
            hal.rmb();
            // Read the chain link before freeing this page.
            let next = hal.read32(cur_page.wrapping_add(MSDU_PG_NEXT_OFF));
            let next_phys = if next == cur_phys { 0 } else { next };
            if !Self::try_free_msdu_page(hal, msdu_pg_pool, cur_phys, true) {
                // Already freed / cyclic chain / out-of-range: stop immediately.
                break;
            }
            cur_phys = next_phys;
            left -= 1;
        }
    }

    /// Flush up to 16 locally buffered MSDU page IDs back to `msdu_pg_pool`
    /// in a single `HW_MUTEX 19` acquisition via Agent 1's `MsduPgPool::free_batch`.
    #[inline(never)]
    fn flush_msdu_pg_free_batch<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        msdu_pg_pool: &crate::bufid::MsduPgPool,
    ) {
        let n = (self.msdu_free_cnt as usize).min(Self::MSDU_PG_FREE_BATCH);
        if n == 0 {
            return;
        }
        self.msdu_free_cnt = 0;
        if let Some(ids) = self.msdu_free_buf.get(..n) {
            let _ = msdu_pg_pool.free_batch(hal, ids);
        }
    }

    /// Queue a SW-owned 128 B MSDU page for batched recycling back to `msdu_pg_pool`.
    #[inline(always)]
    fn queue_free_msdu_page<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        cur_phys: u32,
    ) {
        if msdu_pg_pool.pages_base == 0 || cur_phys == 0 {
            return;
        }
        let delta = cur_phys.wrapping_sub(msdu_pg_pool.pages_base) & 0x3FFF_FFFF;
        let pg_id = delta >> 7;
        if (delta & 0x7F) != 0 || pg_id >= crate::bufid::MSDU_PG_COUNT {
            return;
        }
        let pos = (self.msdu_free_cnt as usize) & (Self::MSDU_PG_FREE_BATCH - 1);
        self.msdu_free_buf[pos] = pg_id as u16;
        self.msdu_free_cnt = self.msdu_free_cnt.wrapping_add(1);
        if (self.msdu_free_cnt as usize) >= Self::MSDU_PG_FREE_BATCH {
            self.flush_msdu_pg_free_batch(hal, msdu_pg_pool);
        }
    }

    /// Cold helper: retry `0xFF` addr_elem signature once and invalidate on mismatch.
    #[cold]
    #[inline(never)]
    fn rro_elem_sig_retry_slow<H: MmioOps + CacheOps + CycleCounter>(
        hal: &H,
        elem: u32,
        seq_num: u32,
        mut edata: u32,
    ) -> Option<u32> {
        if (edata >> 24) == 0xFF {
            Self::delay_cycles(hal, 200);
            edata = hal.read32(elem.wrapping_add(4));
        }
        if (edata >> 24) != (seq_num >> 10) {
            hal.fence_rw();
            hal.write8(elem.wrapping_add(7), 0xFF);
            return None;
        }
        Some(edata)
    }

    /// Cold helper: abort `process_rro_v3_elem` when `total_rxds_budget == 0`.
    #[cold]
    #[inline(never)]
    fn rro_elem_abort_budget_slow<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
        cur_phys: u32,
        slot_in_page: u32,
    ) {
        self.stats.rro_budget_breaks = self.stats.rro_budget_breaks.wrapping_add(1);
        self.abort_mseg_chain(hal, rx_bufid_pool, false);
        self.flush_msdu_pg_free_batch(hal, msdu_pg_pool);
        if slot_in_page == 0 {
            Self::free_msdu_page_chain(hal, msdu_pg_pool, cur_phys);
        } else {
            let cur_page = crate::to_uncached_addr(cur_phys);
            let next = hal.read32(cur_page.wrapping_add(MSDU_PG_NEXT_OFF));
            let next_phys = if next == cur_phys { 0 } else { next };
            let _ = Self::try_free_msdu_page(hal, msdu_pg_pool, cur_phys, false);
            Self::free_msdu_page_chain(hal, msdu_pg_pool, next_phys);
        }
    }

    /// Cold helper: handle page-hop limit, DMA whitelist rejection, or owner timeout.
    #[cold]
    #[inline(never)]
    fn rro_elem_abort_page_slow<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
        cur_phys: u32,
        reason: u8,
    ) {
        self.abort_mseg_chain(hal, rx_bufid_pool, false);
        self.flush_msdu_pg_free_batch(hal, msdu_pg_pool);
        match reason {
            0 => {
                self.stats.rro_budget_breaks = self.stats.rro_budget_breaks.wrapping_add(1);
                Self::free_msdu_page_chain(hal, msdu_pg_pool, cur_phys);
            }
            1 => {
                self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
            }
            _ => {
                self.stats.pg_owner_timeouts = self.stats.pg_owner_timeouts.wrapping_add(1);
                let _ = Self::try_free_msdu_page(hal, msdu_pg_pool, cur_phys, true);
            }
        }
    }

    /// Process one RRO v3 `addr_elem` entry: validate signature and walk its chained
    /// 128 B MSDU pages, enqueueing frames and recycling pages. Returns `true` when the
    /// entry signature is still invalid after the 0xFF retry (caller skips/acks it).
    #[inline(never)]
    fn process_rro_v3_elem<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
        elem: u32,
        packed_seq_reason: u32,
        total_rxds_budget: &mut u32,
    ) -> bool {
        let seq_num = packed_seq_reason & 0x0FFF;
        let ind_reason = (packed_seq_reason >> 16) & 0x0F;
        let mut edata = hal.read32(elem.wrapping_add(4));
        if (edata >> 24) != (seq_num >> 10) {
            match Self::rro_elem_sig_retry_slow(hal, elem, seq_num, edata) {
                Some(v) => edata = v,
                None => return true,
            }
        }

        let rxd_count = (edata >> 4) & 0x07FF;
        let mut cur_phys = hal.read32(elem);
        let mut j = 0u32;
        let mut slot_in_page = 0u32;
        let mut cur_page_u = 0u32;
        let mut cur_page_rxd = 0u32;
        let mut page_hops = 0u32;

        while j < rxd_count && cur_phys != 0 {
            if *total_rxds_budget == 0 {
                self.rro_elem_abort_budget_slow(
                    hal,
                    msdu_pg_pool,
                    rx_bufid_pool,
                    cur_phys,
                    slot_in_page,
                );
                break;
            }
            if slot_in_page == 0 {
                #[cfg(test)]
                let max_page_hops = if self.page_hop_limit_override != 0 {
                    self.page_hop_limit_override
                } else {
                    RRO_V3_MAX_PAGE_HOPS
                };
                #[cfg(not(test))]
                let max_page_hops = RRO_V3_MAX_PAGE_HOPS;
                if page_hops >= max_page_hops {
                    self.rro_elem_abort_page_slow(hal, msdu_pg_pool, rx_bufid_pool, cur_phys, 0);
                    break;
                }
                if !crate::gate::gate_dma_range_ok(
                    cur_phys,
                    crate::bufid::MSDU_PG_SIZE,
                    crate::bufid::MSDU_PG_SIZE,
                ) {
                    self.rro_elem_abort_page_slow(hal, msdu_pg_pool, rx_bufid_pool, cur_phys, 1);
                    break;
                }
                cur_page_u = crate::to_uncached_addr(cur_phys);
                if Self::msdu_pg_owner_wait(hal, cur_page_u) != 0 {
                    self.rro_elem_abort_page_slow(hal, msdu_pg_pool, rx_bufid_pool, cur_phys, 2);
                    break;
                }
                // Coherency order: uncached owner wait + rmb() (above) -> 2x 0xFC2 invalidate
                // on both 64 B lines of the 128 B page -> rmb() -> read-only cached RXD loads.
                // `MSDU_PG_NEXT_OFF` and `MSDU_PG_OWNER_OFF` always stay uncached (`cur_page_u`).
                #[cfg(feature = "dcache-rro-0xfc2")]
                {
                    if (cur_phys & 0xC000_0000) == 0x8000_0000 {
                        hal.dcache_inv_line_0xfc2(cur_phys);
                        hal.dcache_inv_line_0xfc2(cur_phys.wrapping_add(64));
                        hal.rmb();
                        #[cfg(target_arch = "riscv32")]
                        {
                            cur_page_rxd = cur_phys;
                        }
                        #[cfg(not(target_arch = "riscv32"))]
                        {
                            cur_page_rxd = if self.host_use_cached_rro_addr {
                                cur_phys
                            } else {
                                cur_page_u
                            };
                        }
                    } else {
                        cur_page_rxd = cur_page_u;
                    }
                }
                #[cfg(not(feature = "dcache-rro-0xfc2"))]
                {
                    cur_page_rxd = cur_page_u;
                }
                page_hops += 1;
            }

            let rxd_addr =
                cur_page_rxd.wrapping_add((slot_in_page << 4).wrapping_add(slot_in_page << 3));
            let rxd1 = hal.read32(rxd_addr.wrapping_add(4));
            let rxd3 = hal.read32(rxd_addr.wrapping_add(12));
            let rxd4 = hal.read32(rxd_addr.wrapping_add(16));

            let buf_id = rxd4 & 0xFFFF;
            let pkt_len = (rxd1 >> 16) & 0x3FFF;
            let mut info = (((rxd1 >> 30) & 1) ^ 1) | (pkt_len << 3);
            let rxd3_err = ((rxd3 >> 25) & 1) != 0;
            if rxd3_err {
                info |= 4;
            }
            if ((rxd1 >> 14) & 3) == 1 {
                info |= 2;
                info = (info & 0xFF01_FFFF) | (((rxd1 >> 4) & 0x7F) << 17);
            }
            if ind_reason == 1 || ind_reason == 2 {
                info = (info & 0x0FFF_FFFF) | (ind_reason << 28);
            }
            // The RRO v3 24 B MSDU-page RXD has no legacy RXDMAD `dw2` force/error
            // semantics (mt76 `struct mt7996_rro_hif` uses only data1/data4; reference
            // `eagle_ind_cmd_v3_handle()` never reads data2).  Reject PPE offload only on
            // `rxd3` error or non-zero `ind_reason` (exception/flush), plus the explicit
            // `force_to_cpu` / MIB30 bit2 controls in `try_push_tdma_tx_ppe`.
            let ppe_eligible = !rxd3_err && ind_reason == 0;

            if buf_id < crate::bufid::RX_BUFID_COUNT {
                self.v3_rxd_frame(
                    hal,
                    cfg,
                    rx_bufid_pool,
                    buf_id as u16,
                    pkt_len as u16,
                    info,
                    ppe_eligible,
                );
                self.stats.rxds_processed = self.stats.rxds_processed.wrapping_add(1);
            } else {
                self.stats.invalid_bufid_drops =
                    self.stats.invalid_bufid_drops.wrapping_add(1);
                self.abort_mseg_chain(hal, rx_bufid_pool, (info & 1) != 0);
            }
            *total_rxds_budget -= 1;

            let at_page_end = slot_in_page == MSDU_PG_MAX_RXD - 1;
            let at_last_rxd = j + 1 == rxd_count;
            let next_phys = if at_page_end && !at_last_rxd {
                let np = hal.read32(cur_page_u.wrapping_add(MSDU_PG_NEXT_OFF));
                if np == cur_phys {
                    self.stats.dma_addr_rejects =
                        self.stats.dma_addr_rejects.wrapping_add(1);
                    0
                } else {
                    np
                }
            } else {
                0
            };
            if at_page_end || at_last_rxd {
                self.queue_free_msdu_page(hal, msdu_pg_pool, cur_phys);
                cur_phys = next_phys;
                slot_in_page = 0;
            } else {
                slot_in_page += 1;
            }
            j += 1;
        }
        hal.fence_rw();
        hal.write8(elem.wrapping_add(7), 0xFF);
        false
    }

    /// Cold helper for real MT7996E RRO v3 `ind_cmd` processing (`ClankerNPU/npu_wifi_eagle_dp.c:1165-1281`).
    /// Kept `#[inline(never)]` so `.text.hot` stays well under the 8 KiB I-Cache budget.
    #[inline(never)]
    fn process_rro_v3_cmd<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        addr_elem_bases: &[u32; 128],
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
        seq_id: u32,
        start_seq: u32,
        ind_reason: u32,
        ind_count: u32,
    ) {
        if seq_id > RRO_SESSION_COUNT {
            if ind_count > 0 {
                let last_seq = start_seq.wrapping_add(ind_count - 1) & 0x0FFF;
                self.write_ack_sn(hal, cfg, seq_id, last_seq);
            }
            return;
        }

        let walk_ind = if ind_count > RRO_V3_MAX_IND_WALK {
            self.stats.rro_budget_breaks = self.stats.rro_budget_breaks.wrapping_add(1);
            RRO_V3_MAX_IND_WALK
        } else {
            ind_count
        };
        let mut total_rxds_budget = RRO_V3_MAX_RXD_PER_CMD;

        self.mib30_ppe_bypass = Self::read_mib30_ppe_bypass(hal);

        let mut i = 0u32;
        while i < walk_ind {
            if crate::wifi_is_stopping() {
                break;
            }
            if total_rxds_budget == 0 {
                break;
            }
            let seq_num = start_seq.wrapping_add(i) & 0x0FFF;
            let elem = if seq_id == RRO_SESSION_COUNT {
                if cfg.session_tbl_base == 0 {
                    0
                } else {
                    cfg.session_tbl_base.wrapping_add((seq_num & 0x03FF) << 3)
                }
            } else {
                let grp = (seq_id >> 3) as usize;
                let base = addr_elem_bases[grp];
                if base == 0 {
                    0
                } else {
                    let idx = ((seq_id & 7) << 10) | (seq_num & 0x03FF);
                    base.wrapping_add(idx << 3)
                }
            };

            if elem != 0 {
                let packed = (ind_reason << 16) | seq_num;
                let _ = self.process_rro_v3_elem(
                    hal,
                    cfg,
                    msdu_pg_pool,
                    rx_bufid_pool,
                    elem,
                    packed,
                    &mut total_rxds_budget,
                );
            }

            if ((i.wrapping_add(1)) & 3) == 0 {
                if self.v3_txq_cnt > 0 {
                    self.flush_v3_txq_batch(hal, cfg, rx_bufid_pool);
                }
                self.write_ack_sn(hal, cfg, seq_id, seq_num);
            }
            i += 1;
            if total_rxds_budget == 0 {
                break;
            }
        }

        if self.tdma_tx_pending > 0 {
            self.kick_tdma_tx_ring0(hal);
        }
        if self.v3_txq_cnt > 0 {
            self.flush_v3_txq_batch(hal, cfg, rx_bufid_pool);
        }
        if self.msdu_free_cnt > 0 {
            self.flush_msdu_pg_free_batch(hal, msdu_pg_pool);
        }
        if ind_count > 0 {
            // The in-loop ack already covers the final sequence only when the full walk
            // completed and `ind_count % 4 == 0`; any other case (including a safety-budget
            // break) MUST still ack `start_seq + ind_count - 1`.
            if !(i == ind_count && (ind_count & 3) == 0) {
                let last_seq = start_seq.wrapping_add(ind_count - 1) & 0x0FFF;
                self.write_ack_sn(hal, cfg, seq_id, last_seq);
            }
        }
    }

    /// Real MT7996E RRO v3 `ind_cmd` polling path (used by `npu-firmware` Hart 1).
    #[inline(always)]
    pub fn poll_batch_rro_v3<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        addr_elem_bases: &[u32; 128],
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        rx_bufid_pool: &crate::bufid::RxBufIdPool,
        budget: u32,
    ) -> u32 {
        let mut processed = 0u32;
        let mut pending_kick = 0u32;
        let ring_base = cfg.ind_cmd_ring_base;
        let kick_reg = crate::resolve_hif_reg(cfg.hif_base, cfg.ind_cmd_kick_off);
        self.tdma_tx_didx_cached = u32::MAX;

        while processed < budget {
            if crate::wifi_is_stopping() {
                break;
            }
            let entry_addr = ring_base.wrapping_add(self.ind_idx << 3);
            let data1 = hal.read32(entry_addr.wrapping_add(4));
            if data1 == u32::MAX {
                break;
            }
            let gen = ((data1 >> 29) & 0x07) as u8;
            if gen != self.expected_gen {
                break;
            }
            hal.rmb();
            let data0 = hal.read32(entry_addr);

            let seq_id = data0 & 0x0FFF;
            let start_seq = (data0 >> 16) & 0x0FFF;
            let ind_reason = (data0 >> 28) & 0x0F;
            let ind_count = data1 & 0x1FFF;

            self.process_rro_v3_cmd(
                hal,
                cfg,
                addr_elem_bases,
                msdu_pg_pool,
                rx_bufid_pool,
                seq_id,
                start_seq,
                ind_reason,
                ind_count,
            );

            self.ind_idx += 1;
            if self.ind_idx >= IND_CMD_RING_SIZE {
                self.ind_idx = 0;
                self.expected_gen = self.expected_gen.wrapping_add(1) & 0x07;
            }

            processed += 1;
            pending_kick += 1;
            self.stats.ind_cmds = self.stats.ind_cmds.wrapping_add(1);

            if pending_kick >= ERXD_KICK_BATCH {
                if let Some(reg) = kick_reg {
                    let last_idx = if self.ind_idx == 0 {
                        IND_CMD_RING_SIZE - 1
                    } else {
                        self.ind_idx - 1
                    };
                    hal.ring_kick_reg(reg, last_idx);
                    self.stats.kicks = self.stats.kicks.wrapping_add(1);
                }
                pending_kick = 0;
            }
        }

        if pending_kick > 0 {
            if let Some(reg) = kick_reg {
                let last_idx = if self.ind_idx == 0 {
                    IND_CMD_RING_SIZE - 1
                } else {
                    self.ind_idx - 1
                };
                hal.ring_kick_reg(reg, last_idx);
                self.stats.kicks = self.stats.kicks.wrapping_add(1);
            }
        }

        processed
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use npu_hal_iface::EAGLE_HIF0_LO;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    struct MockGuard;
    impl npu_hal_iface::HwMutexGuard for MockGuard {
        fn mutex_id(&self) -> u8 {
            0
        }
    }
    struct MockHal {
        mem: RefCell<BTreeMap<u32, u8>>,
        cycles: Cell<u32>,
        txq_locks: Cell<u32>,
    }
    impl MockHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(0),
                txq_locks: Cell::new(0),
            }
        }
    }
    impl MmioOps for MockHal {
        fn read8(&self, addr: u32) -> u8 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write8(&self, addr: u32, val: u8) {
            self.mem.borrow_mut().insert(addr, val);
        }
        fn read32(&self, addr: u32) -> u32 {
            let b0 = self.read8(addr) as u32;
            let b1 = self.read8(addr + 1) as u32;
            let b2 = self.read8(addr + 2) as u32;
            let b3 = self.read8(addr + 3) as u32;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.write8(addr, val as u8);
            self.write8(addr + 1, (val >> 8) as u8);
            self.write8(addr + 2, (val >> 16) as u8);
            self.write8(addr + 3, (val >> 24) as u8);
        }
    }
    impl CacheOps for MockHal {
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        fn fence_rw(&self) {}
        fn rmb(&self) {}
        fn wmb(&self) {}
    }
    impl CycleCounter for MockHal {
        fn mcycle(&self) -> u32 {
            let c = self.cycles.get().wrapping_add(100);
            self.cycles.set(c);
            c
        }
    }
    impl HwMutexOps for MockHal {
        type Guard<'a> = MockGuard;
        fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
            Some(self.lock(id))
        }
        fn lock(&self, id: u8) -> Self::Guard<'_> {
            if id == hw_mutex_id::EAGLE_TXQ {
                self.txq_locks.set(self.txq_locks.get() + 1);
            }
            MockGuard
        }
    }
    impl DmaRingOps for MockHal {
        fn ring_write_cidx(&self, ring_reg_base: u32, cidx: u32) {
            self.write32(ring_reg_base.wrapping_add(0x08), cidx);
        }
        fn ring_read_didx(&self, ring_reg_base: u32) -> u32 {
            self.read32(ring_reg_base.wrapping_add(0x0C))
        }
    }

    #[test]
    fn test_hart1_rro_v3_batch_txq_page_hop_recycle_and_legacy_elem_whitelist() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
        let pg_pages_phys = 0x8430_0000u32;
        let pg_pages_u = 0x4430_0000u32;
        let pg_pool = crate::bufid::MsduPgPool::new(0x4420_0000, pg_pages_phys, 4);
        pg_pool.init(&hal);
        let rx_pool = crate::bufid::RxBufIdPool::new(0x4421_0000, 32);
        rx_pool.init(&hal, 16);

        // 1. Legacy poll_batch rejects `elem_base = 0x8414_0000` (FT_CMD_WIN) via gate_dma_range_ok.
        let ind_ring = 0x4422_0000u32;
        let sess_tbl = 0x4423_0000u32;
        hal.write32(sess_tbl, 0x8414_0000); // forbidden NPU private DRAM
        hal.write32(sess_tbl + 4, 0x3F);
        hal.write32(ind_ring, 0); // seq_id=0, start_seq=0
        hal.write32(ind_ring + 4, 1); // gen=0, ind_count=1
        hal.write32(ind_ring + 8 + 4, 1u32 << 29); // stop
        let cfg = ErxdConfig {
            hif_base: hif,
            ind_cmd_kick_off: 0x0508,
            ack_sn_off: 0x0510,
            ind_cmd_ring_base: ind_ring,
            session_tbl_base: sess_tbl,
            txq_base: [0, 0x4424_0000],
            mseg_base: [0, 0x4425_0000],
            rx_pkt_buf_base: 0,
        };
        let mut st = ErxdState::new();
        assert_eq!(st.poll_batch(&hal, &cfg, 4), 1);
        assert_eq!(st.stats.dma_addr_rejects, 1);
        assert_eq!(st.stats.single_seg_enqueued, 0);

        // 2. RRO v3 batch submission: 4 single-seg RXDs in 1 page -> 1 EAGLE_TXQ lock total!
        let mut st3 = ErxdState::new();
        let addr_elem = 0x4426_0000u32;
        let mut bases = [0u32; 128];
        bases[0] = addr_elem;
        // Allocate page 0 from pool so we can verify exact recycling.
        let mut pg_ids = [0u16; 1];
        let mut pg_cursor = 0u32;
        assert_eq!(pg_pool.alloc_batch(&hal, &mut pg_cursor, &mut pg_ids), 1);
        let pid0 = pg_ids[0] as u32;
        let p0_phys = pg_pages_phys + (pid0 << 7);
        let p0_u = pg_pages_u + (pid0 << 7);
        for s in 0..4u32 {
            let rxd = p0_u + s * 24;
            hal.write32(rxd + 4, (1u32 << 30) | (100u32 << 16)); // LS0=1 (single-seg)
            hal.write32(rxd + 16, 10 + s); // buf_id
        }
        hal.write32(p0_u + MSDU_PG_OWNER_OFF, 0); // SW-owned
        hal.write32(addr_elem, p0_phys);
        hal.write32(addr_elem + 4, 4u32 << 4); // rxd_count=4, signature=0
        hal.write32(ind_ring, 0);
        hal.write32(ind_ring + 4, 1);
        hal.write32(ind_ring + 8 + 4, 1u32 << 29);

        hal.txq_locks.set(0);
        assert_eq!(st3.poll_batch_rro_v3(&hal, &cfg, &bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(st3.stats.single_seg_enqueued, 4);
        assert_eq!(
            hal.txq_locks.get(),
            0,
            "SPSC v3 txq[1] owner-bit handoff must use 0 EAGLE_TXQ HW mutex locks"
        );
    }
    #[test]
    fn test_hart1_rro_v3_ind_count_gt_256_and_walk_break_ack_full_count() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
        let pg_pool = crate::bufid::MsduPgPool::new(0x4420_0000, 0x8430_0000, 4);
        pg_pool.init(&hal);
        let rx_pool = crate::bufid::RxBufIdPool::new(0x4421_0000, 32);
        rx_pool.init(&hal, 16);
        let cfg = ErxdConfig {
            hif_base: hif,
            ind_cmd_kick_off: 0x0508,
            ack_sn_off: 0x0510,
            ind_cmd_ring_base: 0x4422_0000,
            session_tbl_base: 0,
            txq_base: [0, 0],
            mseg_base: [0, 0],
            rx_pkt_buf_base: 0,
        };
        let bases = [0u32; 128];
        let ack_addr = EAGLE_HIF0_LO + 0x0510;

        // 1. ind_count = 300 (> old 256 cap, multiple of 4): walks all 300 and acks start+299.
        let mut st = ErxdState::new();
        hal.write32(cfg.ind_cmd_ring_base, 7 | (0x10u32 << 16));
        hal.write32(cfg.ind_cmd_ring_base + 4, 300);
        hal.write32(cfg.ind_cmd_ring_base + 12, 1 << 29); // entry 1 gen != 0 -> stop
        assert_eq!(
            st.poll_batch_rro_v3(&hal, &cfg, &bases, &pg_pool, &rx_pool, 1),
            1
        );
        assert_eq!(hal.read32(ack_addr), (((0x10u32 + 299) & 0x0FFF) << 16) | 7);

        // 2. ind_count = 4100 now completes the full walk (RRO_V3_MAX_IND_WALK = 8192)
        //    and acknowledges start+4099 with no budget break.
        let mut st2 = ErxdState::new();
        hal.write32(cfg.ind_cmd_ring_base, 7 | (0x10u32 << 16));
        hal.write32(cfg.ind_cmd_ring_base + 4, 4100);
        hal.write32(ack_addr, 0);
        assert_eq!(
            st2.poll_batch_rro_v3(&hal, &cfg, &bases, &pg_pool, &rx_pool, 1),
            1
        );
        assert_eq!(hal.read32(ack_addr), (((0x10u32 + 4099) & 0x0FFF) << 16) | 7);
        assert_eq!(st2.stats.rro_budget_breaks, 0);

        // 3. Full 13-bit maximum ind_count = 8191 with sequence wrap: walks all 8191
        //    entries and acks `start_seq + 8190`.
        let mut st3 = ErxdState::new();
        hal.write32(cfg.ind_cmd_ring_base, 7 | (0x0FF0u32 << 16));
        hal.write32(cfg.ind_cmd_ring_base + 4, 8191);
        hal.write32(ack_addr, 0);
        assert_eq!(
            st3.poll_batch_rro_v3(&hal, &cfg, &bases, &pg_pool, &rx_pool, 1),
            1
        );
        assert_eq!(
            hal.read32(ack_addr),
            (((0x0FF0u32.wrapping_add(8190) & 0x0FFF) << 16) | 7)
        );
        assert_eq!(st3.stats.rro_budget_breaks, 0);
    }

    #[test]
    fn test_hart1_rro_v3_page_hop_safety_break_frees_remaining_chain() {
        // A test override (4 hops) exercises the safety break deterministically and fast;
        // the production bound is 1024 pages, above the 11-bit rxd_count max (2047 RXDs /
        // 410 pages per element). Case 2 leaves an unvisited chain page HW-owned: pages
        // before it are freed but the HW-owned page and everything after it are preserved.
        for (page5_owner, expect_rest_freed) in [(0u32, true), (MSDU_PG_OWNER_BIT, false)] {
            let hal = MockHal::new();
            let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
            let pg_pool = crate::bufid::MsduPgPool::new(0x4420_0000, 0x8430_0000, 1);
            pg_pool.init(&hal);
            let rx_pool = crate::bufid::RxBufIdPool::new(0x4421_0000, 32);
            rx_pool.init(&hal, 16);
            let elem = 0x4426_0000u32;
            let mut bases = [0u32; 128];
            bases[0] = elem;
            const N_PAGES: usize = 6;
            let mut ids = [0u16; N_PAGES];
            let mut cursor = 0u32;
            assert_eq!(pg_pool.alloc_batch(&hal, &mut cursor, &mut ids), N_PAGES);
            let rxd_count = (N_PAGES as u32) * MSDU_PG_MAX_RXD;
            hal.write32(elem, pg_pool.page_addr(ids[0]));
            hal.write32(elem + 4, rxd_count << 4);
            for k in 0..N_PAGES {
                let u = pg_pool.page_addr(ids[k]) - 0x4000_0000;
                for slot in 0..MSDU_PG_MAX_RXD {
                    let rxd = u + slot * 24;
                    hal.write32(rxd + 4, (1u32 << 30) | (64u32 << 16));
                    hal.write32(rxd + 16, 0xFFFF);
                }
                let owner = if k == 4 { page5_owner } else { 0 };
                hal.write32(u + MSDU_PG_OWNER_OFF, owner);
                let next = if k + 1 < N_PAGES {
                    pg_pool.page_addr(ids[k + 1])
                } else {
                    0
                };
                hal.write32(u + MSDU_PG_NEXT_OFF, next);
            }
            let cfg = ErxdConfig {
                hif_base: hif,
                ind_cmd_kick_off: 0x0508,
                ack_sn_off: 0x0510,
                ind_cmd_ring_base: 0x4422_0000,
                session_tbl_base: 0,
                txq_base: [0, 0],
                mseg_base: [0, 0],
                rx_pkt_buf_base: 0,
            };
            hal.write32(cfg.ind_cmd_ring_base, 0);
            hal.write32(cfg.ind_cmd_ring_base + 4, 1);
            hal.write32(cfg.ind_cmd_ring_base + 12, 1 << 29);
            let mut st = ErxdState::new();
            st.page_hop_limit_override = 4;
            assert_eq!(
                st.poll_batch_rro_v3(&hal, &cfg, &bases, &pg_pool, &rx_pool, 1),
                1
            );
            assert_eq!(st.stats.rro_budget_breaks, 1);
            for (k, &id) in ids.iter().enumerate() {
                let word = hal.read32(pg_pool.bitmap_base + (((id as u32) >> 5) << 2));
                let freed = (word & (1u32 << (id & 31))) != 0;
                if k < 4 || expect_rest_freed {
                    assert!(freed, "page-hop safety break leaked SW page {k}");
                } else {
                    assert!(
                        !freed,
                        "page-hop safety break freed HW-owned page {k}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_hart1_free_msdu_page_chain_preserves_hw_owned_and_bus_fault_pages() {
        for (fault_owner, label) in [
            (MSDU_PG_OWNER_BIT, "HW-owned"),
            (u32::MAX, "bus-fault"),
        ] {
            let hal = MockHal::new();
            let pg_pool = crate::bufid::MsduPgPool::new(0x4420_0000, 0x8430_0000, 1);
            pg_pool.init(&hal);
            let mut cursor = 0u32;
            let mut ids = [0u16; 3];
            assert_eq!(pg_pool.alloc_batch(&hal, &mut cursor, &mut ids), 3);
            let a = pg_pool.page_addr(ids[0]);
            let b = pg_pool.page_addr(ids[1]);
            let c = pg_pool.page_addr(ids[2]);
            for (id, next, owner) in [
                (ids[0], b, 0u32),
                (ids[1], c, fault_owner),
                (ids[2], 0u32, 0u32),
            ] {
                let u = pg_pool.page_addr(id) - 0x4000_0000;
                hal.write32(u + MSDU_PG_OWNER_OFF, owner);
                hal.write32(u + MSDU_PG_NEXT_OFF, next);
            }
            ErxdState::free_msdu_page_chain(&hal, &pg_pool, a);
            let freed = |id: u16| -> bool {
                let w = hal.read32(pg_pool.bitmap_base + (((id as u32) >> 5) << 2));
                (w & (1u32 << (id & 31))) != 0
            };
            assert!(freed(ids[0]), "{label}: first SW-owned page must be freed");
            assert!(!freed(ids[1]), "{label}: HW-owned/bus-fault page must NOT be freed");
            assert!(!freed(ids[2]), "{label}: page after HW-owned page must NOT be freed");
        }

        // Cyclic SW-owned chain terminates without looping or double-freeing.
        let hal = MockHal::new();
        let pg_pool = crate::bufid::MsduPgPool::new(0x4420_0000, 0x8430_0000, 1);
        pg_pool.init(&hal);
        let mut cursor = 0u32;
        let mut ids = [0u16; 2];
        assert_eq!(pg_pool.alloc_batch(&hal, &mut cursor, &mut ids), 2);
        let a = pg_pool.page_addr(ids[0]);
        let b = pg_pool.page_addr(ids[1]);
        let ua = a - 0x4000_0000;
        let ub = b - 0x4000_0000;
        hal.write32(ua + MSDU_PG_OWNER_OFF, 0);
        hal.write32(ua + MSDU_PG_NEXT_OFF, b);
        hal.write32(ub + MSDU_PG_OWNER_OFF, 0);
        hal.write32(ub + MSDU_PG_NEXT_OFF, a);
        ErxdState::free_msdu_page_chain(&hal, &pg_pool, a);
        for &id in ids.iter() {
            let w = hal.read32(pg_pool.bitmap_base + (((id as u32) >> 5) << 2));
            assert_ne!(w & (1u32 << (id & 31)), 0, "cyclic chain pages freed once");
        }
    }

    #[test]
    fn test_hart1_rro_v3_rxd_budget_midpage_frees_linked_next_page() {
        // Case A: mid-page budget exhaustion frees current page and SW-owned next page.
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
        let pg_pool = crate::bufid::MsduPgPool::new(0x4420_0000, 0x8430_0000, 1);
        pg_pool.init(&hal);
        let rx_pool = crate::bufid::RxBufIdPool::new(0x4421_0000, 32);
        rx_pool.init(&hal, 16);
        let mut cursor = 0u32;
        let mut ids = [0u16; 2];
        assert_eq!(pg_pool.alloc_batch(&hal, &mut cursor, &mut ids), 2);
        let elem = 0x4426_0000u32;
        let p1 = pg_pool.page_addr(ids[0]);
        let p2 = pg_pool.page_addr(ids[1]);
        let p1_u = p1 - 0x4000_0000;
        let p2_u = p2 - 0x4000_0000;
        hal.write32(elem, p1);
        hal.write32(elem + 4, 3u32 << 4); // rxd_count=3, signature=0
        hal.write32(p1_u + 4, (1u32 << 30) | (64u32 << 16));
        hal.write32(p1_u + 16, 0xFFFF);
        hal.write32(p1_u + MSDU_PG_OWNER_OFF, 0);
        hal.write32(p1_u + MSDU_PG_NEXT_OFF, p2);
        hal.write32(p2_u + MSDU_PG_OWNER_OFF, 0);
        hal.write32(p2_u + MSDU_PG_NEXT_OFF, 0);
        let cfg = ErxdConfig {
            hif_base: hif,
            ind_cmd_kick_off: 0x0508,
            ack_sn_off: 0x0510,
            ind_cmd_ring_base: 0x4422_0000,
            session_tbl_base: 0,
            txq_base: [0, 0],
            mseg_base: [0, 0],
            rx_pkt_buf_base: 0,
        };
        let mut st = ErxdState::new();
        let mut budget = 1u32;
        assert!(!st.process_rro_v3_elem(
            &hal, &cfg, &pg_pool, &rx_pool, elem, 0, &mut budget
        ));
        assert_eq!(budget, 0);
        assert_eq!(st.stats.rro_budget_breaks, 1);
        let freed_a = |id: u16| -> bool {
            let w = hal.read32(pg_pool.bitmap_base + (((id as u32) >> 5) << 2));
            (w & (1u32 << (id & 31))) != 0
        };
        assert!(freed_a(ids[0]), "current mid-page page must be freed");
        assert!(freed_a(ids[1]), "SW-owned linked next page must be freed");

        // Case B: linked next page still HW-owned must NOT be freed.
        let hal_b = MockHal::new();
        let pg_pool_b = crate::bufid::MsduPgPool::new(0x4420_0000, 0x8430_0000, 1);
        pg_pool_b.init(&hal_b);
        let rx_pool_b = crate::bufid::RxBufIdPool::new(0x4421_0000, 32);
        rx_pool_b.init(&hal_b, 16);
        let mut cursor_b = 0u32;
        let mut ids_b = [0u16; 2];
        assert_eq!(pg_pool_b.alloc_batch(&hal_b, &mut cursor_b, &mut ids_b), 2);
        let p1b = pg_pool_b.page_addr(ids_b[0]);
        let p2b = pg_pool_b.page_addr(ids_b[1]);
        let p1b_u = p1b - 0x4000_0000;
        let p2b_u = p2b - 0x4000_0000;
        hal_b.write32(elem, p1b);
        hal_b.write32(elem + 4, 3u32 << 4);
        hal_b.write32(p1b_u + 4, (1u32 << 30) | (64u32 << 16));
        hal_b.write32(p1b_u + 16, 0xFFFF);
        hal_b.write32(p1b_u + MSDU_PG_OWNER_OFF, 0);
        hal_b.write32(p1b_u + MSDU_PG_NEXT_OFF, p2b);
        hal_b.write32(p2b_u + MSDU_PG_OWNER_OFF, MSDU_PG_OWNER_BIT);
        hal_b.write32(p2b_u + MSDU_PG_NEXT_OFF, 0);
        let mut st_b = ErxdState::new();
        let mut budget_b = 1u32;
        assert!(!st_b.process_rro_v3_elem(
            &hal_b,
            &cfg,
            &pg_pool_b,
            &rx_pool_b,
            elem,
            0,
            &mut budget_b
        ));
        assert_eq!(budget_b, 0);
        let freed_b = |id: u16| -> bool {
            let w = hal_b.read32(pg_pool_b.bitmap_base + (((id as u32) >> 5) << 2));
            (w & (1u32 << (id & 31))) != 0
        };
        assert!(freed_b(ids_b[0]), "current mid-page page must be freed");
        assert!(
            !freed_b(ids_b[1]),
            "HW-owned linked next page must NOT be freed"
        );
    }

    #[test]
    fn test_hart1_rro_v3_owner_bus_fault_and_timeout_preserve_hw_page() {
        for (owner_word, label) in [(u32::MAX, "bus-fault"), (MSDU_PG_OWNER_BIT, "timeout")] {
            let hal = MockHal::new();
            let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
            let pg_pool = crate::bufid::MsduPgPool::new(0x4420_0000, 0x8430_0000, 4);
            pg_pool.init(&hal);
            let rx_pool = crate::bufid::RxBufIdPool::new(0x4421_0000, 32);
            rx_pool.init(&hal, 16);
            let mut cursor = 0u32;
            let pg_id = pg_pool.alloc_one(&hal, &mut cursor).unwrap();
            let page_phys = pg_pool.page_addr(pg_id);
            let page_u = page_phys - 0x4000_0000;
            hal.write32(page_u + MSDU_PG_OWNER_OFF, owner_word);
            let elem = 0x4426_0000u32;
            let mut bases = [0u32; 128];
            bases[0] = elem;
            hal.write32(elem, page_phys);
            hal.write32(elem + 4, 1u32 << 4);
            let cfg = ErxdConfig {
                hif_base: hif,
                ind_cmd_kick_off: 0x0508,
                ack_sn_off: 0x0510,
                ind_cmd_ring_base: 0x4422_0000,
                session_tbl_base: 0,
                txq_base: [0, 0],
                mseg_base: [0, 0],
                rx_pkt_buf_base: 0,
            };
            hal.write32(cfg.ind_cmd_ring_base, 0);
            hal.write32(cfg.ind_cmd_ring_base + 4, 1);
            hal.write32(cfg.ind_cmd_ring_base + 12, 1 << 29);
            let mut st = ErxdState::new();
            assert_eq!(
                st.poll_batch_rro_v3(&hal, &cfg, &bases, &pg_pool, &rx_pool, 1),
                1
            );
            assert_eq!(st.stats.pg_owner_timeouts, 1, "{label}");
            assert_eq!(st.stats.rxds_processed, 0, "{label}");
            let w = hal.read32(pg_pool.bitmap_base);
            assert_eq!(
                w & (1u32 << (pg_id & 31)),
                0,
                "{label}: HW-owned page must stay allocated"
            );
        }
    }

    #[test]
    fn test_hart1_tdma_tx_didx_cached_skips_redundant_mmio() {
        struct DidxCountingHal {
            inner: MockHal,
            didx_reads: Cell<u32>,
        }
        impl MmioOps for DidxCountingHal {
            fn read8(&self, addr: u32) -> u8 {
                self.inner.read8(addr)
            }
            fn write8(&self, addr: u32, val: u8) {
                self.inner.write8(addr, val);
            }
            fn read32(&self, addr: u32) -> u32 {
                if addr == TDMA_TX_DIDX0_REG {
                    self.didx_reads.set(self.didx_reads.get() + 1);
                }
                self.inner.read32(addr)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.inner.write32(addr, val);
            }
        }
        impl CacheOps for DidxCountingHal {
            fn dcache_inv_line_0xfc2(&self, addr: u32) {
                self.inner.dcache_inv_line_0xfc2(addr);
            }
            fn fence_rw(&self) {
                self.inner.fence_rw();
            }
            fn rmb(&self) {
                self.inner.rmb();
            }
            fn wmb(&self) {
                self.inner.wmb();
            }
        }

        let hal = DidxCountingHal {
            inner: MockHal::new(),
            didx_reads: Cell::new(0),
        };
        let ring_base = 0x4428_0000u32;
        // Pre-mark 64 descriptors as DDONE=1 and set DIDX=0 (2047 free slots).
        for i in 0..64u32 {
            hal.write32(ring_base + (i << 5) + 4, TDMA_TX_DESC_DDONE_BIT);
        }
        hal.write32(TDMA_TX_DIDX0_REG, 0);

        let cfg = ErxdConfig {
            hif_base: HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap(),
            ind_cmd_kick_off: 0x0508,
            ack_sn_off: 0x0510,
            ind_cmd_ring_base: 0x4422_0000,
            session_tbl_base: 0,
            txq_base: [0, 0x4424_0000],
            mseg_base: [0, 0x4425_0000],
            rx_pkt_buf_base: 0x8450_0000,
        };
        let mut st = ErxdState::new();
        st.set_tdma_tx_ring(ring_base, 0);
        assert_eq!(st.tdma_tx_didx_cached, u32::MAX);

        // Enqueue 32 eligible 802.3 frames (info: single-seg=0, 802.3=2, len=128<<3).
        let info = 2u32 | (128u32 << 3);
        for i in 0..32u16 {
            assert!(st.try_push_tdma_tx_ppe(&hal, &cfg, i, info, true));
        }
        assert_eq!(st.stats.ppe_tx_enqueued, 32);
        // Only 1 DIDX MMIO read on the very first frame; the next 31 reuse `tdma_tx_didx_cached`!
        assert_eq!(
            hal.didx_reads.get(),
            1,
            "cached DIDX must eliminate redundant TDMA_TX_DIDX0 MMIO reads"
        );
    }

    #[cfg(feature = "dcache-rro-0xfc2")]
    #[test]
    fn test_hart1_rro_v3_dcache_0xfc2_coherency_and_reuse() {
        extern crate std;
        use std::vec::Vec;

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Ev {
            ReadU(u32),
            ReadC(u32),
            WriteC(u32),
            Inv(u32),
            Rmb,
        }

        // Cache-coherent SimBus model:
        // - Backing DRAM indexed by physical offset (0x8xxx_xxxx and 0x4xxx_xxxx alias).
        // - 64 B D-Cache lines for cached `0x8xxx_xxxx` reads; `0xFC2` invalidates a 64 B line.
        struct SimCacheHal {
            dram: RefCell<BTreeMap<u32, u32>>,
            dcache: RefCell<BTreeMap<u32, [u32; 16]>>,
            events: RefCell<Vec<Ev>>,
            cycles: Cell<u32>,
        }
        impl SimCacheHal {
            fn new() -> Self {
                Self {
                    dram: RefCell::new(BTreeMap::new()),
                    dcache: RefCell::new(BTreeMap::new()),
                    events: RefCell::new(Vec::new()),
                    cycles: Cell::new(0),
                }
            }
            fn phys_key(addr: u32) -> u32 {
                if (addr & 0xC000_0000) == 0x4000_0000 {
                    addr | 0x8000_0000 & !0x4000_0000
                } else {
                    addr
                }
            }
            fn dma_write32(&self, phys: u32, val: u32) {
                // DMA writes directly to backing DRAM without invalidating CPU D-Cache!
                self.dram.borrow_mut().insert(Self::phys_key(phys), val);
            }
            fn prime_stale_line(&self, phys_line: u32, fill: u32) {
                self.dcache.borrow_mut().insert(phys_line & !0x3F, [fill; 16]);
            }
        }
        impl MmioOps for SimCacheHal {
            fn read8(&self, addr: u32) -> u8 {
                let w = self.read32(addr & !3);
                ((w >> ((addr & 3) * 8)) & 0xFF) as u8
            }
            fn write8(&self, addr: u32, val: u8) {
                let a = addr & !3;
                let shift = (addr & 3) * 8;
                let k = Self::phys_key(a);
                let mut m = self.dram.borrow_mut();
                let cur = *m.get(&k).unwrap_or(&0);
                m.insert(k, (cur & !(0xFF << shift)) | ((val as u32) << shift));
            }
            fn read32(&self, addr: u32) -> u32 {
                if (addr & 0xC000_0000) == 0x8000_0000 {
                    self.events.borrow_mut().push(Ev::ReadC(addr));
                    let line_base = addr & !0x3F;
                    let word_idx = ((addr & 0x3F) >> 2) as usize;
                    let mut dc = self.dcache.borrow_mut();
                    let line = dc.entry(line_base).or_insert_with(|| {
                        let m = self.dram.borrow();
                        let mut arr = [0u32; 16];
                        for i in 0..16u32 {
                            arr[i as usize] = *m.get(&(line_base + i * 4)).unwrap_or(&0);
                        }
                        arr
                    });
                    line[word_idx]
                } else {
                    self.events.borrow_mut().push(Ev::ReadU(addr));
                    *self.dram.borrow().get(&Self::phys_key(addr)).unwrap_or(&0)
                }
            }
            fn write32(&self, addr: u32, val: u32) {
                if (addr & 0xC000_0000) == 0x8000_0000 {
                    self.events.borrow_mut().push(Ev::WriteC(addr));
                }
                self.dram.borrow_mut().insert(Self::phys_key(addr), val);
            }
        }
        impl CacheOps for SimCacheHal {
            fn dcache_inv_line_0xfc2(&self, addr: u32) {
                self.events.borrow_mut().push(Ev::Inv(addr & !0x3F));
                self.dcache.borrow_mut().remove(&(addr & !0x3F));
            }
            fn fence_rw(&self) {}
            fn rmb(&self) {
                self.events.borrow_mut().push(Ev::Rmb);
            }
            fn wmb(&self) {}
        }
        impl CycleCounter for SimCacheHal {
            fn mcycle(&self) -> u32 {
                let c = self.cycles.get().wrapping_add(10);
                self.cycles.set(c);
                c
            }
        }
        impl HwMutexOps for SimCacheHal {
            type Guard<'a> = MockGuard;
            fn try_lock(&self, _id: u8) -> Option<Self::Guard<'_>> {
                Some(MockGuard)
            }
            fn lock(&self, _id: u8) -> Self::Guard<'_> {
                MockGuard
            }
        }
        impl DmaRingOps for SimCacheHal {
            fn ring_write_cidx(&self, reg: u32, cidx: u32) {
                self.write32(reg.wrapping_add(0x08), cidx);
            }
            fn ring_read_didx(&self, reg: u32) -> u32 {
                self.read32(reg.wrapping_add(0x0C))
            }
        }

        let hal = SimCacheHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
        let pg_pool = crate::bufid::MsduPgPool::new(0x4420_0000, 0x8430_0000, 4);
        pg_pool.init(&hal);
        let rx_pool = crate::bufid::RxBufIdPool::new(0x4421_0000, 32);
        rx_pool.init(&hal, 16);
        let elem = 0x4426_0000u32;
        let mut bases = [0u32; 128];
        bases[0] = elem;
        let cfg = ErxdConfig {
            hif_base: hif,
            ind_cmd_kick_off: 0x0508,
            ack_sn_off: 0x0510,
            ind_cmd_ring_base: 0x4422_0000,
            session_tbl_base: 0,
            txq_base: [0, 0x4424_0000],
            mseg_base: [0, 0x4425_0000],
            rx_pkt_buf_base: 0,
        };

        let mut st = ErxdState::new();
        st.host_use_cached_rro_addr = true;

        // Run TWO rounds reusing the EXACT SAME 128 B page `p0_phys = 0x8430_0000`
        // with different DMA-written buf_ids while stale data sits in D-Cache!
        let p0_phys = 0x8430_0000u32;
        let p0_u = 0x4430_0000u32;
        for round in 0..2u32 {
            let mut cursor = 0u32;
            let pid = pg_pool.alloc_one(&hal, &mut cursor).unwrap();
            assert_eq!(pid, 0);
            // Poison both 64 B D-Cache lines with stale garbage.
            hal.prime_stale_line(p0_phys, 0xDEAD_BEEF);
            hal.prime_stale_line(p0_phys + 64, 0xDEAD_BEEF);
            // DMA writes fresh RXD for 5 frames across both 64 B lines (bytes 0..120).
            for s in 0..5u32 {
                let rxd = p0_phys + s * 24;
                hal.dma_write32(rxd + 4, (1u32 << 30) | ((100 + round * 10) << 16));
                hal.dma_write32(rxd + 8, 0);
                hal.dma_write32(rxd + 12, 0);
                hal.dma_write32(rxd + 16, round * 10 + s);
            }
            hal.dma_write32(p0_phys + MSDU_PG_NEXT_OFF, 0);
            hal.dma_write32(p0_phys + MSDU_PG_OWNER_OFF, 0);
            hal.write32(elem, p0_phys);
            hal.write32(elem + 4, 5u32 << 4);
            hal.write32(cfg.ind_cmd_ring_base + (round << 3), 0);
            hal.write32(cfg.ind_cmd_ring_base + (round << 3) + 4, 1);
            hal.write32(cfg.ind_cmd_ring_base + ((round + 1) << 3) + 4, 1u32 << 29);

            hal.events.borrow_mut().clear();
            assert_eq!(
                st.poll_batch_rro_v3(&hal, &cfg, &bases, &pg_pool, &rx_pool, 1),
                1
            );
            let evs = hal.events.borrow().clone();
            // Zero cached writes permitted!
            assert!(
                !evs.iter().any(|e| matches!(e, Ev::WriteC(_))),
                "round {round}: must never issue cached writes to MSDU page"
            );
            // Verify exact order: ReadU(owner) < Rmb < Inv(p0) < Inv(p0+64) < Rmb < ReadC(rxd).
            let pos_owner = evs
                .iter()
                .position(|&e| e == Ev::ReadU(p0_u + MSDU_PG_OWNER_OFF))
                .expect("must read owner uncached");
            let pos_inv0 = evs
                .iter()
                .position(|&e| e == Ev::Inv(p0_phys))
                .expect("must 0xFC2 invalidate line 0");
            let pos_inv1 = evs
                .iter()
                .position(|&e| e == Ev::Inv(p0_phys + 64))
                .expect("must 0xFC2 invalidate line 1");
            let pos_rxd = evs
                .iter()
                .position(|&e| e == Ev::ReadC(p0_phys + 4))
                .expect("must read RXD via cached address");
            assert!(
                pos_owner < pos_inv0 && pos_inv0 < pos_inv1 && pos_inv1 < pos_rxd,
                "round {round}: invalid 0xFC2 coherency ordering: owner={pos_owner}, inv0={pos_inv0}, inv1={pos_inv1}, rxd={pos_rxd}"
            );
        }
        assert_eq!(st.stats.single_seg_enqueued, 10);
    }

    #[test]
    fn test_flush_bridge_batch_fail_closed_when_hw_mutex_not_locked() {
        struct UnlockedGuard(u8);
        impl HwMutexGuard for UnlockedGuard {
            fn mutex_id(&self) -> u8 {
                self.0
            }
            fn is_locked(&self) -> bool {
                false
            }
        }
        struct FailClosedHal {
            inner: MockHal,
        }
        impl MmioOps for FailClosedHal {
            fn read32(&self, addr: u32) -> u32 {
                self.inner.read32(addr)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.inner.write32(addr, val)
            }
        }
        impl CacheOps for FailClosedHal {
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
            fn fence_rw(&self) {}
            fn rmb(&self) {}
            fn wmb(&self) {}
        }
        impl HwMutexOps for FailClosedHal {
            type Guard<'a> = UnlockedGuard;
            fn try_lock(&self, _id: u8) -> Option<Self::Guard<'_>> {
                None
            }
            fn lock(&self, id: u8) -> Self::Guard<'_> {
                if id == hw_mutex_id::EAGLE_TXQ {
                    self.inner.txq_locks.set(self.inner.txq_locks.get() + 1);
                }
                UnlockedGuard(id)
            }
        }

        let hal = FailClosedHal { inner: MockHal::new() };
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
        let cfg = ErxdConfig {
            hif_base: hif,
            ind_cmd_kick_off: 0x0508,
            ack_sn_off: 0x0510,
            ind_cmd_ring_base: 0x4422_0000,
            session_tbl_base: 0,
            txq_base: [0, 0x4424_0000],
            mseg_base: [0, 0x4425_0000],
            rx_pkt_buf_base: 0,
        };
        let mut st = ErxdState::new();
        let entries = [
            (10u16, 128u16, false),
            (11, 256, true),
            (0, 0, false),
            (0, 0, false),
            (0, 0, false),
            (0, 0, false),
            (0, 0, false),
            (0, 0, false),
        ];
        let mem_before = hal.inner.mem.borrow().clone();
        st.flush_bridge_batch(&hal, &cfg, &entries, 2);
        assert_eq!(hal.inner.txq_locks.get(), 1);
        assert_eq!(*hal.inner.mem.borrow(), mem_before, "shared TXQ/MSEG memory must not mutate when unlocked");
        assert_eq!(st.txq_widx[1], 0);
        assert_eq!(st.mseg_widx[1], 0);
        assert_eq!(st.stats.single_seg_enqueued, 0);
        assert_eq!(st.stats.multi_seg_enqueued, 0);
        assert_eq!(st.stats.txq_full_drops, 0);
    }
}
