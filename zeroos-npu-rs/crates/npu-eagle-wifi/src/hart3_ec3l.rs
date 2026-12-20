//! Hart3 `EC3L`: Host adaptor IN/OUT drain & TXDONE token completion/reclaim.
//!
//! Mirrors `ClankerNPU`: `npu_wifi_eagle_dp.c` (`eagle_ec3l_*`, `eagle_txdone_poll`).
//! - TXDONE ring: `512` entries (power-of-2 mask `0x1FF`), report address from
//!   `txdone_ids_base[idx]` (fallback to `desc + 0`), read through uncached alias
//!   (`eagle_buf_uncached`, bypassing D-cache so no stale cache line can be observed),
//!   with post-12B-header payload clamped to `EAGLE_TXDONE_REPORT_MAX = 1844` (1856 B total).
//! - Header types `6` and `24`:
//!   - `hdr = REG32(report_addr)`, `hdr_type = (hdr >> 27) & 0x1F`,
//!     `payload_len = (hdr & 0xFFFF).saturating_sub(12).min(1844)`, `tok_count = (hdr >> 16) & 0xFF`.
//!   - Token words start at `report_addr + 12`; words with `(w & 0xC000_0000) != 0` are
//!     skipped (metadata/status words).
//!   - Two 15-bit tokens packed per word: `tok0 = w & 0x7FFF`, `tok1 = (w >> 15) & 0x7FFF`.
//!   - `0x7FFF` terminator; `0x7FFE` or `tok >= npu_token_limit` host SW passthrough.
//!   - Jumbo tokens (`13,056..13,312`) return strictly to `token_pool.free_jumbo` (never
//!     normal `free_batch`).
//! - Host adaptor IN (`208 B` entries): checks owner bit 0 at `+0`, allocates NPU TX token,
//!   copies exact `EAGLE_TXD_BYTES = 76 B` (19 `u32` words, `+16..+92`) into staged TXD slot,
//!   enqueues to `host_staged`, and clears owner bit 0.
//! - Host adaptor OUT (`512 × 24 B`): drains `txq`/`mseg` entries into `host_out` ring.

use npu_hal_iface::{
    dma_copy_ch, regs, CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexOps, MmioOps,
};
use npu_qos_aqm::StaQEngine;

use crate::bufid::{
    RxBufIdPool, TxTokenElasticPool, TxTokenPool, TX_TOKEN_COUNT, TX_TOKEN_HOST_SW, TX_TOKEN_TERM,
};
use crate::emlsr::{entry_off, EmlsrTable, WCID_SLOT_INVALID};
use crate::hart1_erxd::{MSEG_MAX_SEGS, MSEG_RING_MASK, TXQ_RING_MASK, TXQ_RING_SIZE};
use crate::hart2_etxf::{EAGLE_PKT_BUF_SHIFT, HOST_STAGED_RING_MASK};

/// Slots reserved at the tail of `txq[0]` strictly for Host-SW TXFREE forwarding
/// (`forward_txdone_to_host`), preventing PPE-miss RX frames from head-of-line blocking TXFREE.
pub const TXQ0_TXFREE_RESERVE_SLOTS: u32 = 64;

/// TXDONE ring size (`512`, power-of-2 mask `0x1FF`).
pub const TXDONE_RING_SIZE: u32 = 512;
pub const TXDONE_RING_MASK: u32 = TXDONE_RING_SIZE - 1;

/// Maximum TXDONE report byte length invalidated via Andes `0xFC2` (`npu_wifi_eagle_dp.c`).
pub const EAGLE_TXDONE_REPORT_MAX: u32 = 1_844;

/// Supported MT7996 TXDONE header types (`6` = TXFREE v3, `24` = TXFREE v4).
pub const TXDONE_HDR_TYPE_6: u32 = 6;
pub const TXDONE_HDR_TYPE_24: u32 = 24;

/// Batch sizes for token free and doorbell kick.
pub const EC3L_TOKEN_FREE_BATCH: usize = 32;
/// Compact single-pass buffer limit for `process_txdone_report_buffered` (`<= 128 B` RV32 frame).
const EC3L_BUFFERED_TOK_MAX: usize = 16;
pub const EC3L_KICK_BATCH: u32 = 16;

/// Host adaptor IN entry stride (`208 B`), ring max, and exact C TXD copy
/// length (`npu_wifi.h:321`: `EAGLE_TXD_BYTES = 76` = 19 `u32` words).
pub const HOST_ADAPTOR_IN_STRIDE: u32 = 208;
pub const HOST_IN_RING_MAX: u32 = 2_048;
pub const EAGLE_TXD_BYTES: u32 = 76;
pub const EAGLE_TXD_WORDS: u32 = EAGLE_TXD_BYTES / 4;

/// Host adaptor OUT ring (`512 × 24 B`, `1792 B` max DMA payload).
pub const HOST_OUT_RING_SIZE: u32 = 512;
pub const HOST_OUT_RING_MASK: u32 = HOST_OUT_RING_SIZE - 1;
pub const HOST_OUT_BUFFER_LEN: u16 = 1_792;
pub const EAGLE_TX_BUF_BYTES: u32 = 2_048;

const _: () = {
    assert!(TXDONE_RING_SIZE.is_power_of_two());
    assert!(HOST_OUT_RING_SIZE.is_power_of_two());
    assert!(HOST_IN_RING_MAX >= 1024);
    assert!(EAGLE_TXD_BYTES == 76);
    assert!(EAGLE_TXD_BYTES % 4 == 0);
    assert!(EAGLE_TXD_WORDS == 19);
};

/// Hardware configuration for Hart3 `EC3L`.
#[derive(Copy, Clone, Debug)]
pub struct Ec3lConfig {
    /// Validated PCIe HIF MMIO base for TXDONE ring registers.
    pub hif_base: HifMmioBase,
    /// Offset from `hif_base` to TXDONE ring register block (`+0x08 CIDX`, `+0x0C DIDX`).
    pub txdone_reg_off: u32,
    /// DRAM base of TXDONE descriptor ring (`512 × 16 B`).
    pub txdone_desc_base: u32,
    /// TXDONE ring entry count (default `TXDONE_RING_SIZE = 512`, from host `WaitDesc`).
    pub txdone_ring_size: u32,
    /// DRAM base of TXDONE `u16[512]` BufID shadow table (SRAM type 23; `0` falls back to `desc+0`).
    pub txdone_ids_base: u32,
    /// Maximum NPU-owned token ID (`min(token_id_size, 8_192)`).
    pub npu_token_limit: u16,
    /// Base address of RX packet buffer pool (`rx_pkt_buf_base`, 2 KiB stride per `buf_id`).
    pub rx_pkt_buf_base: u32,
    /// Base address of NPU TX packet buffer pool (`tx_pkt_buf_base`, 2 KiB stride per token).
    pub tx_pkt_buf_base: u32,
    /// Compact 24 KiB STA-QLimit (`type 41`) base (`0` disables).
    pub sta_q41_base: u32,
    /// Type 28 token-to-WCID overlay base (`8,192 × u16`).
    pub buf_state_base: u32,
    /// Shared eMLSR lookup table.
    pub emlsr: EmlsrTable,
    /// TX token pool (`8,192` tokens; Wave 9 Buffer SRAM `type 18` elastic SPSC `"TPE2"`).
    pub token_pool: TxTokenPool,
    /// RX BufID pool (`12,282` entries, returned after HostAdaptor OUT copy & swapped on TXDONE).
    pub rx_bufid_pool: RxBufIdPool,
    /// Shared `txq` (`[band0, band1]`, each `512 × 12 B`).
    pub txq_base: [u32; 2],
    /// Shared `mseg` (`[band0, band1]`, each `128 × 12 B`).
    pub mseg_base: [u32; 2],
    /// SRAM TX staging descriptor rings (`[band0, band1]`, each `512 × 16 B`).
    pub tx_stage_base: [u32; 2],
}

/// Cumulative counters for Hart3 `EC3L`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Ec3lStats {
    pub txdone_reports: u32,
    pub tokens_reclaimed: u32,
    pub host_sw_tokens: u32,
    pub jumbo_tokens: u32,
    pub txdone_host_forwarded: u32,
    pub host_in_drained: u32,
    pub out_txq_drained: u32,
    pub out_mseg_drained: u32,
    pub host_out_full: u32,
    pub kicks: u32,
    pub bus_faults: u32,
    pub dma_addr_rejects: u32,
    pub dma_copy_timeouts: u32,
    pub invalid_bufid_drops: u32,
    pub txdone_fwd_drops: u32,
    /// Count of HostAdaptor IN frames classified as non-host-SW (`is_host_sw == false`).
    pub host_in_non_sw_frames: u32,
    /// Last `pkt_phys` observed in `drain_host_in_band` (X-ray diagnostic).
    pub last_host_in_pkt_phys: u32,
    /// Last failing address recorded with `dma_addr_rejects` (X-ray diagnostic).
    pub last_rejected_addr: u32,
    /// Count of valid reclaimed tokens dropped only when Q0+Q1+H3_CENTRAL AND the
    /// 32-slot emergency park buffer are simultaneously full (expected 0 under conservation).
    pub overflow_drops: u32,
}

/// Compact read-only metadata passed by reference to TXDONE report helpers to keep
/// RV32 register pressure low and callee stack frames `<= 128 B`.
#[derive(Copy, Clone)]
struct TxdoneReportMeta {
    idx: u32,
    report_read_base: u32,
    word_count: u32,
    tok_count: u32,
    old_bid: u16,
    pkt_len: u16,
    npu_limit: u16,
}

/// Runtime state for Hart3 `EC3L`.
#[derive(Copy, Clone, Debug)]
pub struct Ec3lState {
    pub txdone_idx: u32,
    pub txq_ridx: [u32; 2],
    pub mseg_ridx: [u32; 2],
    pub txq0_widx: u32,
    pub stage_widx: [u32; 2],
    pub hostadpt_out_ready: bool,
    pub out_ring_base: [u32; 2],
    pub in_ring_base: [u32; 2],
    pub in_ring_size: [u32; 2],
    pub in_ridx: [u32; 2],
    txdone_pending: [u16; EC3L_BUFFERED_TOK_MAX],
    /// Hart 3 private batch scratch buffer reused across `poll_txdone`, `drain_ppe_wifi_buf`,
    /// `drain_out_txq_band`, and `drain_out_mseg` to eliminate stack `[0u16; 16]` `<memset>` calls.
    scratch_ids: [u16; EC3L_BUFFERED_TOK_MAX],
    /// Hart 3 private emergency park buffer for reclaimed elastic tokens when Q0+Q1+H3_CENTRAL
    /// are simultaneously 100% full (zero-drop invariant; drained automatically on next poll).
    emergency_toks: [u16; 32],
    emergency_len: u16,
    pub stats: Ec3lStats,
}

impl Ec3lState {
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            txdone_idx: 0,
            txq_ridx: [0, 0],
            mseg_ridx: [0, 0],
            txq0_widx: 0,
            stage_widx: [0, 0],
            hostadpt_out_ready: false,
            out_ring_base: [0, 0],
            in_ring_base: [0, 0],
            in_ring_size: [0, 0],
            in_ridx: [0, 0],
            txdone_pending: [0; EC3L_BUFFERED_TOK_MAX],
            scratch_ids: [0; EC3L_BUFFERED_TOK_MAX],
            emergency_toks: [0; 32],
            emergency_len: 0,
            stats: Ec3lStats {
                txdone_reports: 0,
                tokens_reclaimed: 0,
                host_sw_tokens: 0,
                jumbo_tokens: 0,
                txdone_host_forwarded: 0,
                host_in_drained: 0,
                out_txq_drained: 0,
                out_mseg_drained: 0,
                host_out_full: 0,
                kicks: 0,
                bus_faults: 0,
                dma_addr_rejects: 0,
                dma_copy_timeouts: 0,
                invalid_bufid_drops: 0,
                txdone_fwd_drops: 0,
                host_in_non_sw_frames: 0,
                last_host_in_pkt_phys: 0,
                last_rejected_addr: 0,
                overflow_drops: 0,
            },
        }
    }

    /// Returns `true` if any HostAdaptor OUT or IN ring still needs discovery.
    #[inline(always)]
    pub const fn hostadpt_needs_init(&self) -> bool {
        !self.hostadpt_out_ready || self.in_ring_size[0] == 0 || self.in_ring_size[1] == 0
    }

    /// Lazily discover AN7581 HostAdaptor IN & OUT rings once `mt7996e` has programmed them.
    #[cold]
    #[inline(never)]
    pub fn try_init_hostadpt<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        if !self.hostadpt_out_ready {
            let tx_ptr = hal.read32(regs::HOSTADPT_TX_DMA_PTR);
            let rx_ptr = hal.read32(regs::HOSTADPT_RX_DMA_PTR);
            let out_bytes = HOST_OUT_RING_SIZE * 24;
            if tx_ptr != 0
                && tx_ptr != 0xFFFF_FFFF
                && rx_ptr != 0
                && rx_ptr != 0xFFFF_FFFF
            {
                if crate::gate::gate_dma_range_ok(tx_ptr, out_bytes, 4)
                    && crate::gate::gate_dma_range_ok(rx_ptr, out_bytes, 4)
                {
                    self.out_ring_base = [
                        crate::to_uncached_addr(tx_ptr),
                        crate::to_uncached_addr(rx_ptr),
                    ];
                    self.hostadpt_out_ready = true;
                    hal.fence_rw();
                } else {
                    self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                    self.stats.last_rejected_addr =
                        if !crate::gate::gate_dma_range_ok(tx_ptr, out_bytes, 4) {
                            tx_ptr
                        } else {
                            rx_ptr
                        };
                }
            }
        }
        let mut r = 0usize;
        while r < 2 {
            if self.in_ring_size[r] == 0 {
                let base = hal.read32(regs::hostadpt_in_base_ptr(r as u32));
                let sz = hal.read32(regs::hostadpt_in_max_cnt(r as u32));
                if base != 0
                    && base != 0xFFFF_FFFF
                    && sz != 0
                    && sz != 0xFFFF_FFFF
                    && sz <= HOST_IN_RING_MAX
                {
                    // `HOST_ADAPTOR_IN_STRIDE = 208 = 128 + 64 + 16` (zero multiply).
                    let in_bytes = (sz << 7).wrapping_add(sz << 6).wrapping_add(sz << 4);
                    if crate::gate::gate_dma_range_ok(base, in_bytes, 4) {
                        self.in_ring_base[r] = crate::to_uncached_addr(base);
                        self.in_ring_size[r] = sz;
                        let cidx = hal.read32(regs::hostadpt_in_cpu_idx(r as u32));
                        self.in_ridx[r] = if cidx < sz { cidx } else { 0 };
                        hal.fence_rw();
                    } else {
                        self.stats.dma_addr_rejects =
                            self.stats.dma_addr_rejects.wrapping_add(1);
                        self.stats.last_rejected_addr = base;
                    }
                }
            }
            r += 1;
        }
    }

    /// Classify whether a non-terminator 15-bit TXDONE token belongs to the host SW range
    /// (`ClankerNPU/npu_wifi_eagle_dp.c:1833-1878`): `tok >= npu_limit` (or the explicit
    /// `TX_TOKEN_HOST_SW` marker) is host-SW. NPU owns `[0, npu_limit)` where `npu_limit` is
    /// clamped to `<= TX_TOKEN_COUNT` (`8192`); tokens `>= 8192` are always host-SW.
    #[inline(always)]
    const fn is_host_sw_token(tok: u16, npu_limit: u16) -> bool {
        tok == TX_TOKEN_HOST_SW || tok >= npu_limit
    }

    /// Number of valid TX tokens currently parked in Hart 3's emergency overflow buffer.
    #[inline(always)]
    pub const fn emergency_parked_len(&self) -> usize {
        self.emergency_len as usize
    }

    /// Quiesced-path flush of any parked `emergency_toks` back into `pool` before
    /// resetting `Ec3lState` (e.g. `should_reset_wifi_states` in Hart 0).
    /// Intentionally does NOT require `HwMutexOps` so Hart 0 stays strictly HW_MUTEX-free.
    pub fn flush_emergency_to_pool<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        pool: TxTokenPool,
    ) -> usize {
        let len = (self.emergency_len as usize).min(self.emergency_toks.len());
        if len == 0 {
            self.emergency_len = 0;
            return 0;
        }
        let elastic = TxTokenElasticPool::from_legacy(pool);
        if elastic.is_elastic(hal) {
            let before = len;
            self.drain_emergency_tokens(hal, elastic);
            before.saturating_sub(self.emergency_len as usize)
        } else if let Some(slice) = self.emergency_toks.get(..len) {
            let pushed = pool.free_batch_quiesced(hal, slice);
            if pushed >= len {
                self.emergency_len = 0;
            } else if pushed > 0 {
                let rem = len - pushed;
                let mut i = 0usize;
                while i < rem {
                    if let Some(val) = self.emergency_toks.get(pushed + i).copied() {
                        if let Some(dst) = self.emergency_toks.get_mut(i) {
                            *dst = val;
                        }
                    }
                    i += 1;
                }
                self.emergency_len = rem as u16;
            }
            pushed
        } else {
            0
        }
    }

    /// Quiesced-path parking of any unreturned H2/H5 `tok_cache` tokens when the token pool
    /// is completely full during reset. Any token that cannot fit in `emergency_toks`
    /// increments `self.stats.overflow_drops` (never silently discarded).
    pub fn park_tokens_quiesced(&mut self, toks: &[u16]) -> usize {
        let mut parked = 0usize;
        let mut len = (self.emergency_len as usize).min(self.emergency_toks.len());
        let mut i = 0usize;
        while i < toks.len() {
            if len < self.emergency_toks.len() {
                if let Some(slot) = self.emergency_toks.get_mut(len) {
                    *slot = toks[i];
                }
                len += 1;
                parked += 1;
            } else {
                self.stats.overflow_drops = self.stats.overflow_drops.wrapping_add(1);
            }
            i += 1;
        }
        self.emergency_len = len as u16;
        parked
    }

    /// Reset `Ec3lState` for a Wi-Fi re-init while strictly preserving any parked
    /// `emergency_toks` (and `stats.overflow_drops`) if the pool was full during flush,
    /// guaranteeing 100% token conservation across resets with zero silent drops.
    pub fn reset_preserving_emergency(&mut self) {
        let len = (self.emergency_len as usize).min(self.emergency_toks.len());
        let saved_drops = self.stats.overflow_drops;
        if len == 0 {
            *self = Self::new();
            self.stats.overflow_drops = saved_drops;
            return;
        }
        let saved_toks = self.emergency_toks;
        *self = Self::new();
        self.emergency_toks = saved_toks;
        self.emergency_len = len as u16;
        self.stats.overflow_drops = saved_drops;
    }

    /// Cold-path drain of `emergency_toks` back into `H3_CENTRAL` once Q0/Q1 consume tokens.
    #[cold]
    #[inline(never)]
    fn drain_emergency_tokens<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        elastic: TxTokenElasticPool,
    ) {
        let len = (self.emergency_len as usize).min(self.emergency_toks.len());
        if len == 0 {
            self.emergency_len = 0;
            return;
        }
        let _ = elastic.h3_refill_spsc_queues(hal);
        if let Some(slice) = self.emergency_toks.get(..len) {
            let pushed = elastic.h3_push_central_batch(hal, slice);
            if pushed >= len {
                self.emergency_len = 0;
            } else if pushed > 0 {
                let rem = len - pushed;
                let mut i = 0usize;
                while i < rem {
                    if let Some(val) = self.emergency_toks.get(pushed + i).copied() {
                        if let Some(dst) = self.emergency_toks.get_mut(i) {
                            *dst = val;
                        }
                    }
                    i += 1;
                }
                self.emergency_len = rem as u16;
            }
        }
    }

    /// Reclaim `toks` into either the Wave 9 elastic pool (with zero-drop emergency parking
    /// if `Q0 + Q1 + H3_CENTRAL` are simultaneously full) or the legacy locked token pool.
    #[inline(never)]
    fn reclaim_tx_tokens<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        is_elastic: bool,
        toks: &[u16],
    ) {
        if toks.is_empty() {
            return;
        }
        if is_elastic {
            let elastic = TxTokenElasticPool::from_legacy(cfg.token_pool);
            let mut park_len = (self.emergency_len as usize).min(self.emergency_toks.len());
            let _ = elastic.h3_push_central_batch_or_park(
                hal,
                toks,
                &mut self.emergency_toks,
                &mut park_len,
                &mut self.stats.overflow_drops,
            );
            self.emergency_len = park_len as u16;
        } else {
            let _ = cfg.token_pool.free_batch_fenced(hal, toks);
        }
    }

    /// Disjoint-field reclaim helper for `self.scratch_ids[..len]`.
    #[inline(always)]
    fn reclaim_scratch_tokens<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        is_elastic: bool,
        len: usize,
    ) {
        let n = len.min(self.scratch_ids.len());
        if n == 0 {
            return;
        }
        if is_elastic {
            let elastic = TxTokenElasticPool::from_legacy(cfg.token_pool);
            let mut park_len = (self.emergency_len as usize).min(self.emergency_toks.len());
            let _ = elastic.h3_push_central_batch_or_park(
                hal,
                &self.scratch_ids[..n],
                &mut self.emergency_toks,
                &mut park_len,
                &mut self.stats.overflow_drops,
            );
            self.emergency_len = park_len as u16;
        } else {
            let _ = cfg.token_pool.free_batch_fenced(hal, &self.scratch_ids[..n]);
        }
    }

    #[cold]
    #[inline(never)]
    fn emlsr_on_tx_done_cached_slow<H: MmioOps>(
        hal: &H,
        emlsr: &EmlsrTable,
        wcid: u16,
        last_non_emlsr_wcid: &mut u16,
    ) {
        if wcid == *last_non_emlsr_wcid {
            return;
        }
        let slot = emlsr.lookup_slot(hal, wcid);
        if slot == WCID_SLOT_INVALID {
            *last_non_emlsr_wcid = wcid;
            return;
        }
        let addr = emlsr.slot_addr(slot).wrapping_add(entry_off::FW_DONE);
        let v = hal.read32(addr);
        hal.write32(addr, v.wrapping_add(1));
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn process_txdone_report<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        meta: &TxdoneReportMeta,
        check_host_fwd: bool,
        is_elastic: bool,
        free_len: &mut usize,
        last_non_emlsr_wcid: &mut u16,
    ) -> Option<u16> {
        let mut pending_len = 0usize;
        let mut host_sw_cnt = 0u32;

        let mut mode: u8 = if !check_host_fwd {
            0
        } else if meta.tok_count <= EC3L_BUFFERED_TOK_MAX as u32 {
            1
        } else {
            2
        };

        let mut cur_bid = meta.old_bid;
        loop {
            let mut has_host_tok = false;
            let mut w = 0u32;
            let mut seen = 0u32;
            'words: while w < meta.word_count && seen < meta.tok_count {
                let packed =
                    hal.read32(meta.report_read_base.wrapping_add(12).wrapping_add(w << 2));
                if packed != 0xFFFF_FFFF && (packed & 0xC000_0000) == 0 {
                    let mut lane = 0u32;
                    while lane < 2 {
                        let tok = if lane == 0 {
                            (packed & 0x7FFF) as u16
                        } else {
                            ((packed >> 15) & 0x7FFF) as u16
                        };
                        if tok != TX_TOKEN_TERM {
                            if seen >= meta.tok_count {
                                break;
                            }
                            if mode == 0 {
                                let _ = self.handle_token(
                                    hal,
                                    cfg,
                                    tok,
                                    meta.npu_limit,
                                    is_elastic,
                                    free_len,
                                    last_non_emlsr_wcid,
                                );
                            } else if Self::is_host_sw_token(tok, meta.npu_limit) {
                                has_host_tok = true;
                                if mode == 2 {
                                    break 'words;
                                }
                                host_sw_cnt = host_sw_cnt.wrapping_add(1);
                            } else if mode == 1 && pending_len < EC3L_BUFFERED_TOK_MAX {
                                self.txdone_pending[pending_len & (EC3L_BUFFERED_TOK_MAX - 1)] =
                                    tok;
                                pending_len += 1;
                            }
                            seen += 1;
                        }
                        lane += 1;
                    }
                }
                w += 1;
            }

            if mode == 0 {
                return Some(cur_bid);
            }

            if has_host_tok {
                match self.forward_txdone_to_host(
                    hal,
                    cfg,
                    meta.idx,
                    meta.old_bid,
                    meta.pkt_len,
                ) {
                    Some(new_bid) => cur_bid = new_bid,
                    None => {
                        self.stats.txdone_fwd_drops =
                            self.stats.txdone_fwd_drops.wrapping_add(1);
                        cur_bid = meta.old_bid;
                    }
                }
            }

            if mode == 1 {
                if host_sw_cnt != 0 {
                    self.stats.host_sw_tokens =
                        self.stats.host_sw_tokens.wrapping_add(host_sw_cnt);
                }
                let mut i = 0usize;
                while i < pending_len {
                    let tok = self.txdone_pending[i & (EC3L_BUFFERED_TOK_MAX - 1)];
                    let _ = self.handle_token(
                        hal,
                        cfg,
                        tok,
                        meta.npu_limit,
                        is_elastic,
                        free_len,
                        last_non_emlsr_wcid,
                    );
                    i += 1;
                }
                return Some(cur_bid);
            }

            mode = 0;
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn handle_token<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        tok: u16,
        npu_limit: u16,
        is_elastic: bool,
        free_len: &mut usize,
        last_non_emlsr_wcid: &mut u16,
    ) -> bool {
        if tok == TX_TOKEN_TERM {
            return false;
        }
        if Self::is_host_sw_token(tok, npu_limit) {
            self.stats.host_sw_tokens = self.stats.host_sw_tokens.wrapping_add(1);
            return true;
        }

        if let Some(wcid) =
            StaQEngine::record_done_tok(hal, cfg.sta_q41_base, cfg.buf_state_base, tok)
        {
            if crate::emlsr_armed_count() != 0 {
                Self::emlsr_on_tx_done_cached_slow(hal, &cfg.emlsr, wcid, last_non_emlsr_wcid);
            }
        }

        if TxTokenPool::is_jumbo(tok) {
            self.stats.jumbo_tokens = self.stats.jumbo_tokens.wrapping_add(1);
            if cfg.token_pool.free_jumbo(hal, tok) {
                self.stats.tokens_reclaimed = self.stats.tokens_reclaimed.wrapping_add(1);
            }
            return true;
        }

        self.scratch_ids[*free_len & 15] = tok;
        *free_len += 1;
        self.stats.tokens_reclaimed = self.stats.tokens_reclaimed.wrapping_add(1);
        if *free_len >= self.scratch_ids.len() {
            self.reclaim_scratch_tokens(hal, cfg, is_elastic, self.scratch_ids.len());
            *free_len = 0;
        }
        true
    }

    #[inline(never)]
    fn kick_txdone<H: DmaRingOps>(&mut self, hal: &H, cfg: &Ec3lConfig) {
        let ring_size = if cfg.txdone_ring_size == 0 {
            TXDONE_RING_SIZE
        } else {
            cfg.txdone_ring_size
        };
        if let Some(reg_base) = crate::resolve_hif_reg(cfg.hif_base, cfg.txdone_reg_off) {
            let last_idx = if self.txdone_idx == 0 {
                ring_size - 1
            } else {
                self.txdone_idx - 1
            };
            hal.ring_write_cidx(reg_base, last_idx);
            self.stats.kicks = self.stats.kicks.wrapping_add(1);
        }
    }

    #[inline(always)]
    fn txq0_free_slots<H: MmioOps>(&self, hal: &H, txq0: u32) -> u32 {
        let used = self.txq0_widx.wrapping_sub(self.txq_ridx[0]) & TXQ_RING_MASK;
        if used == 0 {
            let widx = self.txq0_widx & TXQ_RING_MASK;
            let e = txq0.wrapping_add((widx << 3).wrapping_add(widx << 2));
            if (hal.read8(e.wrapping_add(10)) & 1) != 0 {
                return 0;
            }
            return TXQ_RING_SIZE;
        }
        TXQ_RING_SIZE.wrapping_sub(used)
    }

    #[inline(never)]
    fn ppe_wifi_buf_enqueue<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        id: u16,
        seg_len: u16,
        wcid: u16,
        info_byte: u8,
    ) -> bool {
        let txq0 = cfg.txq_base[0];
        if txq0 == 0 || (id as u32) >= crate::bufid::RX_BUFID_COUNT {
            return false;
        }
        if self.txq0_free_slots(hal, txq0) <= TXQ0_TXFREE_RESERVE_SLOTS {
            return false;
        }
        let widx = self.txq0_widx & TXQ_RING_MASK;
        let e = txq0.wrapping_add((widx << 3).wrapping_add(widx << 2));
        if (hal.read8(e.wrapping_add(10)) & 1) != 0 {
            return false;
        }
        hal.write32(e, id as u32);
        hal.write16(e.wrapping_add(4), wcid);
        hal.write16(e.wrapping_add(6), seg_len);
        hal.write16(e.wrapping_add(8), seg_len);
        hal.write8(e.wrapping_add(11), info_byte);
        hal.fence_rw();
        hal.write8(e.wrapping_add(10), 2 | 1);
        self.txq0_widx = widx.wrapping_add(1) & TXQ_RING_MASK;
        true
    }

    #[inline(never)]
    pub fn drain_ppe_wifi_buf<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
    ) -> u32 {
        let mut done = 0u32;
        let mut nf = 0usize;
        let mut reserve_paused = false;
        loop {
            if crate::wifi_is_stopping() || reserve_paused {
                break;
            }
            let n = hal.read32(regs::PPE_WIFI_BUF_CNT) & 0xFFFF;
            if n == 0 {
                break;
            }
            let mut i = 0u32;
            let mut v = hal.read32(regs::PPE_WIFI_BUF_ID);
            while (v & 0x8000_0000) == 0 {
                let id = (v & 0xFFFF) as u16;
                let mut free_id = (v & regs::PPE_WIFI_BUF_FREE) != 0;
                if !free_id {
                    let txq0 = cfg.txq_base[0];
                    if txq0 != 0
                        && (id as u32) < crate::bufid::RX_BUFID_COUNT
                        && self.txq0_free_slots(hal, txq0) <= TXQ0_TXFREE_RESERVE_SLOTS
                    {
                        reserve_paused = true;
                        break;
                    }
                    let info = hal.read32(regs::PPE_WIFI_BUF_INFO);
                    let mut seg_len = 0u16;
                    if cfg.rx_pkt_buf_base != 0 && (id as u32) < crate::bufid::RX_BUFID_COUNT {
                        let hdr = hal.read32(crate::eagle_buf_uncached(
                            cfg.rx_pkt_buf_base,
                            id as u32,
                        ));
                        seg_len = ((hdr >> 3) & 0x3FFF) as u16;
                    }
                    let wcid = (info & 0xFFFF) as u16;
                    let info_byte = ((info >> 16) & 31) as u8;
                    if !self.ppe_wifi_buf_enqueue(
                        hal, cfg, id, seg_len, wcid, info_byte,
                    ) {
                        free_id = true;
                    }
                }
                if free_id {
                    self.scratch_ids[nf & 15] = id;
                    nf += 1;
                    if nf >= self.scratch_ids.len() {
                        let _ = cfg.rx_bufid_pool.free_batch_fenced_checked(
                            hal,
                            &self.scratch_ids,
                            &mut self.stats.invalid_bufid_drops,
                        );
                        nf = 0;
                    }
                }
                hal.write32(regs::PPE_WIFI_BUF_ID, regs::PPE_WIFI_BUF_POP);
                i += 1;
                if i == n {
                    break;
                }
                v = hal.read32(regs::PPE_WIFI_BUF_ID);
            }
            done = done.wrapping_add(i);
            if i != n || done >= 256 {
                break;
            }
        }
        if nf > 0 {
            if let Some(slice) = self.scratch_ids.get(..nf) {
                let _ = cfg.rx_bufid_pool.free_batch_fenced_checked(
                    hal,
                    slice,
                    &mut self.stats.invalid_bufid_drops,
                );
            }
        }
        done
    }

    #[inline(never)]
    fn forward_txdone_to_host<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        idx: u32,
        old_bid: u16,
        pkt_len: u16,
    ) -> Option<u16> {
        let txq0 = cfg.txq_base[0];
        if txq0 == 0 || (old_bid as u32) >= crate::bufid::RX_BUFID_COUNT {
            return None;
        }
        let mut new_ids = [0u16; 1];
        if cfg.rx_bufid_pool.alloc_batch_fenced(hal, &mut new_ids) == 0 {
            return None;
        }
        let new_bid = new_ids[0];
        let mut enqueued = false;
        {
            let widx = self.txq0_widx & TXQ_RING_MASK;
            let e = txq0.wrapping_add((widx << 3).wrapping_add(widx << 2));
            if (hal.read32(e.wrapping_add(8)) & 0x0001_0000) == 0 {
                hal.write16(cfg.txdone_ids_base.wrapping_add(idx << 1), new_bid);
                if cfg.rx_pkt_buf_base != 0 {
                    hal.write32(
                        crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, old_bid as u32),
                        ((pkt_len as u32) << 3) | 0x0800_0000,
                    );
                }
                hal.write32(e, old_bid as u32);
                hal.write32(e.wrapping_add(4), (pkt_len as u32) << 16);
                hal.fence_rw();
                hal.write32(e.wrapping_add(8), (3u32 << 16) | (pkt_len as u32));
                self.txq0_widx = widx.wrapping_add(1) & TXQ_RING_MASK;
                enqueued = true;
                self.stats.txdone_host_forwarded =
                    self.stats.txdone_host_forwarded.wrapping_add(1);
            }
        }
        if !enqueued {
            let _ = cfg.rx_bufid_pool.free_batch_fenced_checked(
                hal,
                &[new_bid],
                &mut self.stats.invalid_bufid_drops,
            );
            return None;
        }
        Some(new_bid)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn process_txdone_entry<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        idx: u32,
        desc: u32,
        word1: u32,
        npu_limit: u16,
        is_elastic: bool,
        free_len: &mut usize,
        last_non_emlsr_wcid: &mut u16,
    ) -> Option<u16> {
        let old_bid = if cfg.txdone_ids_base != 0 {
            hal.read16(cfg.txdone_ids_base.wrapping_add(idx << 1))
        } else {
            0xFFFF
        };
        let old_bid_valid = (old_bid as u32) < crate::bufid::RX_BUFID_COUNT;
        let pkt_len = ((word1 >> 16) & 0x3FFF) as u16;
        let mut bus_fault = false;
        let report_uncached = if old_bid_valid && cfg.rx_pkt_buf_base != 0 {
            Some(
                crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, old_bid as u32)
                    .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM),
            )
        } else {
            let raw = hal.read32(desc);
            // Invalid shadow BufID: fall back to `desc+0`. If even that pointer is
            // absent/sentinel there is no valid buffer to rearm, so keep `None` (the
            // caller breaks without advancing `txdone_idx`).
            if raw == 0 || raw == 0xFFFF_FFFF {
                bus_fault = true;
                None
            } else if !crate::gate::gate_dma_range_ok(raw, 12 + EAGLE_TXDONE_REPORT_MAX, 4) {
                self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                self.stats.last_rejected_addr = raw;
                return None;
            } else {
                Some(crate::to_uncached_addr(raw))
            }
        };

        let result = if let Some(report_uncached) = report_uncached {
            let hdr = hal.read32(report_uncached);
            if hdr == 0xFFFF_FFFF {
                // Cold-boot WFDMA0 prefetch: MT7996E may have prefetched Linux
                // `page_pool` descriptors before SET_WAIT_DESC armed our TXDONE ring,
                // then written TXFREE events to those prefetched addresses instead of
                // our buffers. The NPU-local buffer header still holds the
                // `0xFFFF_FFFF` sentinel stamped by `init_txdone_ring_descs` (unwritten
                // local DDR4, not a transient bus fault; retrying can never resolve it).
                // Skip token parsing/forwarding so bogus tokens are never freed and
                // garbage is never forwarded to `txq[0]`, then return `Some(old_bid)`
                // so `poll_txdone` rearms the descriptor with `old_bid`, advances
                // `txdone_idx`, and kicks the ring, draining past the prefetched slots
                // so subsequent TXFREE reports land in NPU buffers and flow normally.
                bus_fault = true;
                Some(old_bid)
            } else {
                let hdr_type = (hdr >> 27) & 0x1F;
                let raw_len = hdr & 0xFFFF;
                let tok_count = (hdr >> 16) & 0xFF;

                if hdr_type == TXDONE_HDR_TYPE_6 || hdr_type == TXDONE_HDR_TYPE_24 {
                    // Strict `tok_count == 0` skip (100% aligned with
                    // `ClankerNPU/npu_wifi_eagle_dp.c:1848`): 0 payload reads, 0 frees.
                    if tok_count > 0 && raw_len >= 12 {
                        // `EAGLE_TXDONE_REPORT_MAX` (1844) is the post-12B-header payload
                        // cap (`ClankerNPU/npu_wifi_eagle_dp.c:550, 1838-1842`).
                        let payload_len = raw_len.wrapping_sub(12).min(EAGLE_TXDONE_REPORT_MAX);
                        let word_count = payload_len >> 2;
                        let report_read_base = {
                            #[cfg(feature = "dcache-txdone-0xfc2")]
                            {
                                if old_bid_valid
                                    && cfg.rx_pkt_buf_base != 0
                                    && (cfg.rx_pkt_buf_base & 0x3F) == 0
                                    && report_uncached >= 0x4000_0000
                                    && report_uncached < 0x8000_0000
                                {
                                    let report_cached = crate::to_dma_phys_addr(report_uncached);
                                    let total_len = 12u32.wrapping_add(payload_len);
                                    let mut off = 0u32;
                                    while off < total_len {
                                        hal.dcache_inv_line_0xfc2(report_cached.wrapping_add(off));
                                        off = off.wrapping_add(64);
                                    }
                                    hal.fence_rw();
                                    #[cfg(target_arch = "riscv32")]
                                    {
                                        report_cached
                                    }
                                    #[cfg(not(target_arch = "riscv32"))]
                                    {
                                        if hal.read32(report_cached) == hdr {
                                            report_cached
                                        } else {
                                            report_uncached
                                        }
                                    }
                                } else {
                                    report_uncached
                                }
                            }
                            #[cfg(not(feature = "dcache-txdone-0xfc2"))]
                            {
                                report_uncached
                            }
                        };
                        let check_host_fwd = old_bid_valid;
                        let meta = TxdoneReportMeta {
                            idx,
                            report_read_base,
                            word_count,
                            tok_count,
                            old_bid,
                            pkt_len,
                            npu_limit,
                        };
                        self.process_txdone_report(
                            hal,
                            cfg,
                            &meta,
                            check_host_fwd,
                            is_elastic,
                            free_len,
                            last_non_emlsr_wcid,
                        )
                    } else {
                        Some(old_bid)
                    }
                } else if old_bid_valid {
                    match self.forward_txdone_to_host(hal, cfg, idx, old_bid, pkt_len) {
                        Some(new_bid) => Some(new_bid),
                        None => {
                            self.stats.txdone_fwd_drops =
                                self.stats.txdone_fwd_drops.wrapping_add(1);
                            Some(old_bid)
                        }
                    }
                } else {
                    Some(old_bid)
                }
            }
        } else {
            None
        };
        if bus_fault {
            self.stats.bus_faults = self.stats.bus_faults.wrapping_add(1);
        }
        result
    }

    /// S0 hot path: poll TXDONE ring, resolve report address from `txdone_ids_base` (`u16[512]`,
    /// fallback `desc+0`), parse hdr type 6/24 starting at `+12` (skipping `(w & 0xC000_0000) != 0`),
    /// extract two 15-bit tokens (`[14:0]` and `[29:15]`), reclaim NPU tokens, forward any report
    /// containing host SW tokens (`>= npu_token_limit`) or non-6/24 events to `txq[0]`, and kick
    /// every 16 + tail.
    #[inline(always)]
    pub fn poll_txdone<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        budget: u32,
    ) -> u32 {
        let elastic = TxTokenElasticPool::from_legacy(cfg.token_pool);
        let is_elastic = elastic.is_elastic(hal);
        if cfg.txdone_desc_base == 0 || budget == 0 {
            if is_elastic {
                if self.emergency_len != 0 {
                    self.drain_emergency_tokens(hal, elastic);
                }
                let _ = elastic.h3_refill_spsc_queues(hal);
            }
            return 0;
        }

        let npu_limit = if cfg.npu_token_limit == 0 || (cfg.npu_token_limit as u32) > TX_TOKEN_COUNT
        {
            TX_TOKEN_COUNT as u16
        } else {
            cfg.npu_token_limit
        };

        let mut free_len = 0usize;
        let mut last_non_emlsr_wcid = u16::MAX;
        let mut reports = 0u32;
        let mut pending_kick = 0u32;
        let ring_size = if cfg.txdone_ring_size == 0 {
            TXDONE_RING_SIZE
        } else {
            cfg.txdone_ring_size
        };

        while reports < budget {
            if crate::wifi_is_stopping() {
                break;
            }
            let mut idx = self.txdone_idx;
            if idx >= ring_size {
                idx = 0;
            }
            let desc = cfg.txdone_desc_base.wrapping_add(idx << 4);
            let word1 = hal.read32(desc.wrapping_add(4));
            if word1 == 0xFFFF_FFFF || (word1 & (1 << 31)) == 0 {
                break;
            }
            hal.rmb();

            let Some(cur_bid) = self.process_txdone_entry(
                hal,
                cfg,
                idx,
                desc,
                word1,
                npu_limit,
                is_elastic,
                &mut free_len,
                &mut last_non_emlsr_wcid,
            ) else {
                break;
            };

            if cfg.txdone_ids_base != 0 && cfg.rx_pkt_buf_base != 0 {
                if (cur_bid as u32) < crate::bufid::RX_BUFID_COUNT {
                    hal.write32(
                        desc,
                        crate::eagle_buf_phys(cfg.rx_pkt_buf_base, cur_bid as u32),
                    );
                }
            }
            hal.fence_rw();
            let rearm_ctrl = if (word1 & 0x7FFF_FFFF) == 0 && cfg.txdone_ids_base == 0 {
                word1 & !(1 << 31)
            } else {
                crate::hart4_erfl::EAGLE_RX_DESC_CTRL
            };
            hal.write32(desc.wrapping_add(4), rearm_ctrl);
            let next_idx = idx.wrapping_add(1);
            self.txdone_idx = if next_idx < ring_size { next_idx } else { 0 };
            reports += 1;
            pending_kick += 1;
            self.stats.txdone_reports = self.stats.txdone_reports.wrapping_add(1);

            if pending_kick >= EC3L_KICK_BATCH {
                self.kick_txdone(hal, cfg);
                pending_kick = 0;
            }
        }

        if free_len > 0 {
            self.reclaim_scratch_tokens(hal, cfg, is_elastic, free_len);
        }
        if is_elastic {
            if self.emergency_len != 0 {
                self.drain_emergency_tokens(hal, elastic);
            }
            let _ = elastic.h3_refill_spsc_queues(hal);
        }
        if pending_kick > 0 {
            self.kick_txdone(hal, cfg);
        }

        reports
    }

    #[inline(never)]
    fn copy_host_txd<H: MmioOps + DmaRingOps>(hal: &H, src_txd: u32, stage_txd_dst: u32) {
        if stage_txd_dst == 0 {
            return;
        }
        let txd_src_phys = crate::to_dma_phys_addr(src_txd);
        if !hal.dma_copy(dma_copy_ch::HOST_IN, txd_src_phys, stage_txd_dst, EAGLE_TXD_BYTES) {
            let dst_u = crate::to_uncached_addr(stage_txd_dst);
            let mut w = 0u32;
            while w < EAGLE_TXD_WORDS {
                let off = w << 2;
                hal.write32(
                    dst_u.wrapping_add(off),
                    hal.read32(src_txd.wrapping_add(off)),
                );
                w += 1;
            }
        }
    }

    /// Drain AN7581 HostAdaptor IN rings (`HOSTADPT_IN_BASE_PTR(0/1)`, `208 B` entries) into
    /// SRAM TX staging rings `tx_stage_base[0/1]` (`ClankerNPU:1507-1661`).
    #[inline(never)]
    pub fn drain_host_in<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        budget: u32,
    ) -> u32 {
        let mut total = self.drain_host_in_band(hal, cfg, 0, budget);
        total = total.wrapping_add(self.drain_host_in_band(hal, cfg, 1, budget));
        total
    }

    #[inline(never)]
    fn stage_host_in_payload<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        src: u32,
        stage_txd_dst: u32,
        pkt_phys: u32,
        len: u32,
    ) -> Option<(bool, u16, u32)> {
        let htxd7 = hal.read32(src.wrapping_add(44));
        let htok = if (htxd7 & (1u32 << 27)) != 0 {
            hal.read32(src.wrapping_add(48)) & 0x7FFF
        } else {
            hal.read16(src.wrapping_add(50)) as u32
        };

        let is_host_sw = cfg.npu_token_limit != 0
            && htok >= (cfg.npu_token_limit as u32)
            && htok < (TX_TOKEN_TERM as u32);

        if is_host_sw {
            if len != 0 {
                let txd_src_phys = crate::to_dma_phys_addr(src.wrapping_add(16));
                if !crate::gate::gate_host_bus_dma_range_ok(pkt_phys, len, 1)
                    || !crate::gate::gate_dma_range_ok(stage_txd_dst, EAGLE_TXD_BYTES, 4)
                    || !crate::gate::gate_dma_range_ok(txd_src_phys, EAGLE_TXD_BYTES, 4)
                {
                    self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                    self.stats.last_rejected_addr =
                        if !crate::gate::gate_host_bus_dma_range_ok(pkt_phys, len, 1) {
                            pkt_phys
                        } else if !crate::gate::gate_dma_range_ok(
                            stage_txd_dst,
                            EAGLE_TXD_BYTES,
                            4,
                        ) {
                            stage_txd_dst
                        } else {
                            txd_src_phys
                        };
                    return Some((false, 0xFFFF, 0));
                }
                Self::copy_host_txd(hal, src.wrapping_add(16), stage_txd_dst);
            }
            return Some((true, TX_TOKEN_HOST_SW, pkt_phys));
        }

        self.stats.host_in_non_sw_frames = self.stats.host_in_non_sw_frames.wrapping_add(1);
        if len == 0 || len > EAGLE_TX_BUF_BYTES {
            return Some((false, 0xFFFF, 0));
        }
        let txd_src_phys = crate::to_dma_phys_addr(src.wrapping_add(16));
        if !crate::gate::gate_host_bus_dma_range_ok(pkt_phys, len, 1)
            || !crate::gate::gate_dma_range_ok(stage_txd_dst, EAGLE_TXD_BYTES, 4)
            || !crate::gate::gate_dma_range_ok(txd_src_phys, EAGLE_TXD_BYTES, 4)
        {
            self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
            self.stats.last_rejected_addr =
                if !crate::gate::gate_host_bus_dma_range_ok(pkt_phys, len, 1) {
                    pkt_phys
                } else if !crate::gate::gate_dma_range_ok(stage_txd_dst, EAGLE_TXD_BYTES, 4) {
                    stage_txd_dst
                } else {
                    txd_src_phys
                };
            return Some((false, 0xFFFF, 0));
        }
        if cfg.tx_pkt_buf_base == 0 {
            return None;
        }
        let elastic = TxTokenElasticPool::from_legacy(cfg.token_pool);
        let is_elastic = elastic.is_elastic(hal);
        let t = if is_elastic {
            match elastic.h3_pop_central_one(hal) {
                Some(tok) => tok,
                None => return None,
            }
        } else {
            let mut tok_arr = [0u16; 1];
            if cfg.token_pool.alloc_batch_fenced(hal, &mut tok_arr) == 0 {
                return None;
            }
            tok_arr[0]
        };
        let npu_buf = crate::to_dma_phys_addr(
            cfg.tx_pkt_buf_base.wrapping_add((t as u32) << EAGLE_PKT_BUF_SHIFT),
        );
        if !crate::gate::gate_pkt_buf_range_ok(npu_buf, len, 1) {
            self.reclaim_tx_tokens(hal, cfg, is_elastic, &[t]);
            self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
            self.stats.last_rejected_addr = npu_buf;
            return Some((false, 0xFFFF, 0));
        }
        if !hal.dma_copy(dma_copy_ch::HOST_IN, pkt_phys, npu_buf, len) {
            self.reclaim_tx_tokens(hal, cfg, is_elastic, &[t]);
            self.stats.dma_copy_timeouts = self.stats.dma_copy_timeouts.wrapping_add(1);
            return None;
        }
        Self::copy_host_txd(hal, src.wrapping_add(16), stage_txd_dst);
        Some((true, t, npu_buf))
    }

    #[inline(never)]
    fn drain_host_in_band<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        band: usize,
        budget: u32,
    ) -> u32 {
        let in_base = self.in_ring_base[band];
        let in_size = self.in_ring_size[band];
        let stage_base = cfg.tx_stage_base[band];
        if in_base == 0 || in_size == 0 || stage_base == 0 {
            return 0;
        }
        let mut idx = self.in_ridx[band];
        if idx >= in_size {
            idx = 0;
        }
        let mut widx = self.stage_widx[band] & HOST_STAGED_RING_MASK;
        let mut drained = 0u32;

        while drained < budget {
            if crate::wifi_is_stopping() {
                break;
            }
            let in_off = (idx << 7).wrapping_add(idx << 6).wrapping_add(idx << 4);
            let src = in_base.wrapping_add(in_off);
            let w0 = hal.read32(src);
            if w0 == 0xFFFF_FFFF || (w0 & 1) == 0 {
                break;
            }
            hal.rmb();

            let se = stage_base.wrapping_add(widx << 4);
            if hal.read8(se.wrapping_add(12)) == 1 {
                break;
            }

            let len = (w0 << 1) >> 19;
            let pkt_phys = hal.read32(src.wrapping_add(4));
            self.stats.last_host_in_pkt_phys = pkt_phys;
            let stage_txd_dst = hal.read32(se);
            if pkt_phys == 0xFFFF_FFFF
                || stage_txd_dst == 0
                || stage_txd_dst == 0xFFFF_FFFF
            {
                break;
            }

            let Some((stage_entry, tok, buf)) =
                self.stage_host_in_payload(hal, cfg, src, stage_txd_dst, pkt_phys, len)
            else {
                break;
            };

            if stage_entry {
                hal.write32(se.wrapping_add(4), buf);
                hal.write32(se.wrapping_add(8), ((len & 0xFFFF) << 16) | (tok as u32));
                hal.fence_rw();
                hal.write8(se.wrapping_add(12), 1);
                widx = widx.wrapping_add(1) & HOST_STAGED_RING_MASK;
            }
            hal.write32(src, w0 & !1);

            idx += 1;
            if idx >= in_size {
                idx = 0;
            }
            self.in_ridx[band] = idx;
            hal.fence_rw();
            hal.write32(regs::hostadpt_in_cpu_idx(band as u32), idx);

            drained += 1;
            self.stats.host_in_drained = self.stats.host_in_drained.wrapping_add(1);
        }

        self.stage_widx[band] = widx;
        drained
    }

    /// Submit one frame to AN7581 HostAdaptor OUT ring (`512 × 24 B` entries,
    /// `ClankerNPU/npu_hostadpt.c:63-171`).
    #[inline(never)]
    fn host_ring_submit<H: MmioOps + CacheOps + DmaRingOps>(
        &mut self,
        hal: &H,
        band: usize,
        buf_phys: u32,
        pkt_len: u16,
        wcid: u16,
        amsdu: u8,
        fwd_type: u8,
        orig_len: u16,
        is_last: bool,
        info: u32,
    ) -> bool {
        let b = band & 1;
        let ring_base = self.out_ring_base[b];
        if ring_base == 0 {
            return false;
        }
        let dma_idx_reg = regs::hostadpt_rx_dma_idx(b as u32);
        let raw_idx = hal.read32(dma_idx_reg);
        if raw_idx == 0xFFFF_FFFF {
            return false;
        }
        let idx = raw_idx & HOST_OUT_RING_MASK;
        let check_idx = idx.wrapping_add(2) & HOST_OUT_RING_MASK;
        let check_off = (check_idx << 4).wrapping_add(check_idx << 3);
        if (hal.read32(ring_base.wrapping_add(check_off)) & 1) != 0 {
            self.stats.host_out_full = self.stats.host_out_full.wrapping_add(1);
            let prev = idx.wrapping_sub(1) & HOST_OUT_RING_MASK;
            hal.write32(dma_idx_reg, prev);
            hal.wmb();
            hal.write32(dma_idx_reg, idx);
            return false;
        }

        let desc_addr = ring_base.wrapping_add((idx << 4).wrapping_add(idx << 3));
        let dst_buf = hal.read32(desc_addr.wrapping_add(12));
        let dma_len = if pkt_len <= HOST_OUT_BUFFER_LEN {
            pkt_len as u32
        } else {
            orig_len.min(HOST_OUT_BUFFER_LEN) as u32
        };

        if dma_len != 0 && dst_buf != 0 {
            if !crate::gate::gate_pkt_buf_range_ok(buf_phys, dma_len, 1)
                || !crate::gate::gate_host_bus_dma_range_ok(dst_buf, dma_len, 1)
            {
                self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                self.stats.last_rejected_addr =
                    if !crate::gate::gate_pkt_buf_range_ok(buf_phys, dma_len, 1) {
                        buf_phys
                    } else {
                        dst_buf
                    };
                return false;
            }
            if !hal.dma_copy(dma_copy_ch::HOST_OUT, buf_phys, dst_buf, dma_len) {
                self.stats.dma_copy_timeouts = self.stats.dma_copy_timeouts.wrapping_add(1);
                return false;
            }
        }

        let w1 = (wcid as u32)
            | (((amsdu as u32) & 0x1F) << 16)
            | (((fwd_type as u32) & 0x3F) << 26);
        let w0 = 1u32
            | (((orig_len as u32) & 0x3FFF) << 1)
            | (((pkt_len as u32) & 0x3FFF) << 15)
            | ((if is_last { 1u32 } else { 0u32 }) << 29);

        hal.write32(desc_addr.wrapping_add(8), info);
        hal.write32(desc_addr.wrapping_add(4), w1);
        hal.fence_rw();
        hal.write32(desc_addr, w0);
        hal.fence_rw();

        let next = idx.wrapping_add(1) & HOST_OUT_RING_MASK;
        hal.write32(dma_idx_reg, next);
        true
    }

    /// Submit a chained multi-segment frame directly from `mseg` SRAM into `segs` consecutive
    /// HostAdaptor OUT slots (`ClankerNPU/npu_hostadpt.c:259-297`) without allocating a `112 B`
    /// `[HostSeg; 7]` stack buffer.
    ///
    /// Pre-validates every segment's `buf_id`, `src_phys`, and `dst_buf` against the strict DMA
    /// whitelist before issuing any `dma_copy` or publishing any descriptor.
    #[inline(never)]
    fn host_out_chain_from_mseg<H: MmioOps + CacheOps + DmaRingOps>(
        &mut self,
        hal: &H,
        rx_pkt_buf_base: u32,
        band: usize,
        mseg: u32,
        start_idx: u32,
        segs: usize,
    ) -> bool {
        let b = band & 1;
        let ring_base = self.out_ring_base[b];
        let n = segs as u32;
        if ring_base == 0 || rx_pkt_buf_base == 0 || n == 0 {
            return false;
        }
        let dma_idx_reg = regs::hostadpt_rx_dma_idx(b as u32);
        let raw_idx = hal.read32(dma_idx_reg);
        if raw_idx == 0xFFFF_FFFF {
            return false;
        }
        let idx = raw_idx & HOST_OUT_RING_MASK;
        let check_idx = idx.wrapping_add(n).wrapping_add(1) & HOST_OUT_RING_MASK;
        let check_off = (check_idx << 4).wrapping_add(check_idx << 3);
        if (hal.read32(ring_base.wrapping_add(check_off)) & 1) != 0 {
            self.stats.host_out_full = self.stats.host_out_full.wrapping_add(1);
            return false;
        }

        // Pass 1: validate all segments' `buf_id` and DMA source/destination ranges atomically.
        let mut i = 0u32;
        while i < n {
            let m_idx = start_idx.wrapping_add(i) & MSEG_RING_MASK;
            let e = mseg.wrapping_add((m_idx << 3).wrapping_add(m_idx << 2));
            let buf_id = hal.read32(e);
            if buf_id >= crate::bufid::RX_BUFID_COUNT {
                return false;
            }
            let seg_len =
                ((hal.read32(e.wrapping_add(4)) >> 16) as u16).min(HOST_OUT_BUFFER_LEN) as u32;
            let slot = idx.wrapping_add(i) & HOST_OUT_RING_MASK;
            let d = ring_base.wrapping_add((slot << 4).wrapping_add(slot << 3));
            let dst_buf = hal.read32(d.wrapping_add(12));
            if seg_len != 0 && dst_buf != 0 {
                let src_phys = crate::eagle_buf_phys(rx_pkt_buf_base, buf_id);
                if !crate::gate::gate_pkt_buf_range_ok(src_phys, seg_len, 1)
                    || !crate::gate::gate_host_bus_dma_range_ok(dst_buf, seg_len, 1)
                {
                    self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                    self.stats.last_rejected_addr =
                        if !crate::gate::gate_pkt_buf_range_ok(src_phys, seg_len, 1) {
                            src_phys
                        } else {
                            dst_buf
                        };
                    return false;
                }
            }
            i += 1;
        }

        // Pass 2: DMA copy each segment payload into its validated HostAdaptor OUT buffer.
        let mut slot = idx;
        let mut j = 0u32;
        while j < n {
            let m_idx = start_idx.wrapping_add(j) & MSEG_RING_MASK;
            let e = mseg.wrapping_add((m_idx << 3).wrapping_add(m_idx << 2));
            let buf_id = hal.read32(e);
            let seg_len =
                ((hal.read32(e.wrapping_add(4)) >> 16) as u16).min(HOST_OUT_BUFFER_LEN) as u32;
            let d = ring_base.wrapping_add((slot << 4).wrapping_add(slot << 3));
            let dst_buf = hal.read32(d.wrapping_add(12));
            if seg_len != 0 && dst_buf != 0 {
                let src_phys = crate::eagle_buf_phys(rx_pkt_buf_base, buf_id);
                // Revalidate immediately before DMA: a concurrent host write between
                // Pass 1 and Pass 2 must not bypass the DMA whitelist.
                if !crate::gate::gate_pkt_buf_range_ok(src_phys, seg_len, 1)
                    || !crate::gate::gate_host_bus_dma_range_ok(dst_buf, seg_len, 1)
                {
                    self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                    self.stats.last_rejected_addr =
                        if !crate::gate::gate_pkt_buf_range_ok(src_phys, seg_len, 1) {
                            src_phys
                        } else {
                            dst_buf
                        };
                    return false;
                }
                if !hal.dma_copy(dma_copy_ch::HOST_OUT, src_phys, dst_buf, seg_len) {
                    self.stats.dma_copy_timeouts = self.stats.dma_copy_timeouts.wrapping_add(1);
                    return false;
                }
            }
            slot = slot.wrapping_add(1) & HOST_OUT_RING_MASK;
            j += 1;
        }

        // Pass 3: publish descriptors in reverse order so host observes slot 0 last.
        let mut rev = n;
        while rev > 0 {
            rev -= 1;
            let m_idx = start_idx.wrapping_add(rev) & MSEG_RING_MASK;
            let e = mseg.wrapping_add((m_idx << 3).wrapping_add(m_idx << 2));
            let buf_id = hal.read32(e);
            let w1 = hal.read32(e.wrapping_add(4));
            let flags = (hal.read32(e.wrapping_add(8)) & 0xFF) as u8;
            let info = hal.read32(crate::eagle_buf_uncached(rx_pkt_buf_base, buf_id));
            let frame = (w1 & 0xFFFF) as u32;
            let seg = (w1 >> 16) & 0xFFFF;
            let fwd_type = (flags >> 2) as u32;
            let is_last = (flags & 2) != 0;

            let k = idx.wrapping_add(rev) & HOST_OUT_RING_MASK;
            let d = ring_base.wrapping_add((k << 4).wrapping_add(k << 3));
            hal.write32(d.wrapping_add(8), info);
            hal.write32(d.wrapping_add(4), (fwd_type & 0x3F) << 26);
            hal.fence_rw();
            let w0 = 1u32
                | ((seg & 0x3FFF) << 1)
                | ((frame & 0x3FFF) << 15)
                | ((if is_last { 1u32 } else { 0u32 }) << 29);
            hal.write32(d, w0);
        }
        hal.fence_rw();
        hal.write32(dma_idx_reg, slot);
        true
    }

    /// Out-of-line single-band `txq` drain (`#[inline(never)]`) to keep `drain_out_queues`
    /// and every callee stack frame `<= 128 B`.
    #[inline(never)]
    fn drain_out_txq_band<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        band: usize,
    ) -> u32 {
        let txq = cfg.txq_base[band];
        if txq == 0 {
            return 0;
        }
        let mut idx = self.txq_ridx[band] & TXQ_RING_MASK;
        let mut n_ids = 0usize;
        let mut left = 16u32;
        let mut total = 0u32;

        while left > 0 {
            if crate::wifi_is_stopping() {
                break;
            }
            let e = txq.wrapping_add((idx << 3).wrapping_add(idx << 2));
            let w2 = hal.read32(e.wrapping_add(8));
            if w2 == 0xFFFF_FFFF || (w2 & 0x0001_0000) == 0 {
                break;
            }
            hal.rmb();

            let buf_id = hal.read32(e);
            let w1 = hal.read32(e.wrapping_add(4));
            let wcid = (w1 & 0xFFFF) as u16;
            let seg_len = (w1 >> 16) as u16;
            let orig_len = (w2 & 0xFFFF) as u16;
            let flags = ((w2 >> 16) & 0xFF) as u8;
            let amsdu = (w2 >> 24) as u8;

            let ok = if buf_id < crate::bufid::RX_BUFID_COUNT
                && seg_len != 0
                && cfg.rx_pkt_buf_base != 0
            {
                let src_phys = crate::eagle_buf_phys(cfg.rx_pkt_buf_base, buf_id);
                let info = hal.read32(crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, buf_id));
                let prev_rejects = self.stats.dma_addr_rejects;
                let submitted = self.host_ring_submit(
                    hal,
                    band,
                    src_phys,
                    seg_len,
                    wcid,
                    amsdu,
                    flags >> 2,
                    orig_len,
                    ((flags >> 1) & 1) != 0,
                    info,
                );
                // HostAdaptor OUT full (`host_out_full`) on BOTH bands retains the `txq`
                // entry and retries on the next poll (no silent drop / no early `buf_id`
                // free). DMA address rejects are still safely cleared & freed below.
                if !submitted && self.stats.dma_addr_rejects == prev_rejects {
                    break;
                }
                if n_ids < self.scratch_ids.len() {
                    self.scratch_ids[n_ids] = buf_id as u16;
                    n_ids += 1;
                }
                submitted
            } else {
                true
            };

            hal.write32(e, 0xFFFF_FFFF);
            hal.write32(e.wrapping_add(4), 0);
            hal.write32(e.wrapping_add(8), 0);

            idx = idx.wrapping_add(1) & TXQ_RING_MASK;
            left -= 1;
            self.stats.out_txq_drained = self.stats.out_txq_drained.wrapping_add(1);
            total += 1;
            if !ok {
                break;
            }
        }
        self.txq_ridx[band] = idx;
        if let Some(slice) = self.scratch_ids.get(..n_ids) {
            if !slice.is_empty() {
                let _ = cfg.rx_bufid_pool.free_batch_fenced_checked(
                    hal,
                    slice,
                    &mut self.stats.invalid_bufid_drops,
                );
            }
        }
        total
    }

    /// Out-of-line multi-segment `mseg[1]` drain (`#[inline(never)]`) with `<= 128 B` RV32 frame.
    #[inline(never)]
    fn drain_out_mseg<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
    ) -> u32 {
        // Two-phase scan-then-consume (`ClankerNPU:938-1015`): never wipe partial segments.
        let mseg = cfg.mseg_base[1];
        if mseg == 0 {
            return 0;
        }
        let start_idx = self.mseg_ridx[1] & MSEG_RING_MASK;
        let e0 = mseg.wrapping_add((start_idx << 3).wrapping_add(start_idx << 2));
        let w2_0 = hal.read32(e0.wrapping_add(8));
        if w2_0 == 0xFFFF_FFFF || (w2_0 & 1) == 0 {
            return 0;
        }
        hal.rmb();
        let mut scan_idx = start_idx;
        let mut segs = 0usize;
        let mut waited = 0u32;
        let ok: bool;

        loop {
            let e = mseg.wrapping_add((scan_idx << 3).wrapping_add(scan_idx << 2));
            let w2 = hal.read32(e.wrapping_add(8));
            if w2 == 0xFFFF_FFFF {
                return 0;
            }
            if (w2 & 1) == 0 {
                if waited >= 10 {
                    return 0;
                }
                waited += 1;
                let t0 = hal.mcycle();
                let mut spins = 0u32;
                while hal.mcycle().wrapping_sub(t0) < 10_000 && spins < 10_000 {
                    let poll_w2 = hal.read32(e.wrapping_add(8));
                    if poll_w2 != 0xFFFF_FFFF && (poll_w2 & 1) != 0 {
                        break;
                    }
                    core::hint::spin_loop();
                    spins += 1;
                }
                continue;
            }
            let flags = (w2 & 0xFF) as u8;
            let count = (flags >> 5) as usize;
            let this_idx = ((flags >> 2) & 7) as usize;
            segs += 1;
            if (flags & 2) != 0 {
                ok = count == segs && this_idx == segs;
                break;
            }
            if segs >= count || segs >= MSEG_MAX_SEGS as usize {
                ok = false;
                break;
            }
            scan_idx = scan_idx.wrapping_add(1) & MSEG_RING_MASK;
        }

        if ok && cfg.rx_pkt_buf_base != 0 {
            let _ = self.host_out_chain_from_mseg(hal, cfg.rx_pkt_buf_base, 1, mseg, start_idx, segs);
        }

        let mut n_valid_ids = 0usize;
        let mut idx = start_idx;
        let mut i = 0usize;
        while i < segs {
            let e = mseg.wrapping_add((idx << 3).wrapping_add(idx << 2));
            let buf_id = hal.read32(e);
            if buf_id < crate::bufid::RX_BUFID_COUNT {
                if let Some(slot) = self.scratch_ids.get_mut(n_valid_ids) {
                    *slot = buf_id as u16;
                    n_valid_ids += 1;
                }
            }
            hal.write32(e, 0xFFFF_FFFF);
            hal.write32(e.wrapping_add(4), 0);
            hal.write32(e.wrapping_add(8), 0);
            idx = idx.wrapping_add(1) & MSEG_RING_MASK;
            i += 1;
        }

        if let Some(id_slice) = self.scratch_ids.get(..n_valid_ids) {
            if !id_slice.is_empty() {
                let _ = cfg.rx_bufid_pool.free_batch_fenced_checked(
                    hal,
                    id_slice,
                    &mut self.stats.invalid_bufid_drops,
                );
            }
        }
        self.mseg_ridx[1] = idx;
        self.stats.out_mseg_drained = self.stats.out_mseg_drained.wrapping_add(segs as u32);
        segs as u32
    }

    /// Drain Hart1's `txq[0..2]` and `mseg[1]` into AN7581 HostAdaptor OUT rings (`npu_rx0`/`npu_rx1`)
    /// and batch-return consumed RX `buf_id`s back to `rx_bufid_pool`.
    #[inline(never)]
    pub fn drain_out_queues<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
    ) -> u32 {
        let mut total = self.drain_ppe_wifi_buf(hal, cfg);
        if !self.hostadpt_out_ready {
            return total;
        }
        total = total.wrapping_add(self.drain_out_txq_band(hal, cfg, 0));
        total = total.wrapping_add(self.drain_out_txq_band(hal, cfg, 1));
        total = total.wrapping_add(self.drain_out_mseg(hal, cfg));
        total
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use npu_hal_iface::{
        regs, CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexGuard, HwMutexOps, MmioOps,
        EAGLE_HIF0_LO,
    };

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
        dma_copy_ok: Cell<bool>,
        ppe_ids: RefCell<std::vec::Vec<u32>>,
        ppe_pops: Cell<u32>,
    }

    impl MockHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(0),
                dma_copy_ok: Cell::new(true),
                ppe_ids: RefCell::new(std::vec::Vec::new()),
                ppe_pops: Cell::new(0),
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
            if addr == regs::PPE_WIFI_BUF_ID {
                let mut q = self.ppe_ids.borrow_mut();
                if !q.is_empty() {
                    return q.remove(0);
                }
                // Empty FIFO: entry bit 31 set == invalid.
                return 0x8000_0000;
            }
            let b0 = self.read8(addr) as u32;
            let b1 = self.read8(addr.wrapping_add(1)) as u32;
            let b2 = self.read8(addr.wrapping_add(2)) as u32;
            let b3 = self.read8(addr.wrapping_add(3)) as u32;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        }
        fn write32(&self, addr: u32, val: u32) {
            if addr == regs::PPE_WIFI_BUF_ID && val == regs::PPE_WIFI_BUF_POP {
                self.ppe_pops.set(self.ppe_pops.get().wrapping_add(1));
                return;
            }
            self.write8(addr, val as u8);
            self.write8(addr.wrapping_add(1), (val >> 8) as u8);
            self.write8(addr.wrapping_add(2), (val >> 16) as u8);
            self.write8(addr.wrapping_add(3), (val >> 24) as u8);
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
            self.cycles.get()
        }
    }

    impl HwMutexOps for MockHal {
        type Guard<'a> = MockGuard where Self: 'a;
        fn try_lock(&self, _mutex_id: u8) -> Option<Self::Guard<'_>> {
            Some(MockGuard)
        }
        fn lock(&self, _mutex_id: u8) -> Self::Guard<'_> {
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
        fn dma_copy(&self, _ch: u32, _src_phys: u32, _dst_phys: u32, _len: u32) -> bool {
            self.dma_copy_ok.get()
        }
    }

    #[test]
    fn test_hart3_zero_len_host_in_no_token_leak_and_txq0_retry_on_full() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let tx_pool = TxTokenPool::new(0x30_0000, 32, 0);
        tx_pool.init(&hal, 30);
        let avail_before = tx_pool.available(&hal);

        let rx_pool = RxBufIdPool::new(0x31_0000, 32);
        rx_pool.init(&hal, 30);
        let mut popped = [0u16; 1];
        assert_eq!(rx_pool.alloc_batch(&hal, &mut popped), 1);
        let held_bid = popped[0];
        let rx_avail_before = rx_pool.available(&hal);

        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0100,
            txdone_desc_base: 0,
            txdone_ring_size: TXDONE_RING_SIZE,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x32_0000,
            tx_pkt_buf_base: 0x33_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: tx_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0x34_0000, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0x35_0000, 0],
        };

        let mut ec3l = Ec3lState::new();
        // 1. HostAdaptor IN ring 0 has 1 non-host-SW entry with len == 0.
        ec3l.in_ring_base[0] = 0x36_0000;
        ec3l.in_ring_size[0] = 16;
        hal.write32(0x35_0000, 0x38_0000); // valid stage_txd_dst
        hal.write32(0x36_0000, 1); // owner=1, len=0
        assert_eq!(ec3l.drain_host_in(&hal, &cfg, 4), 1);
        assert_eq!(hal.read32(0x36_0000) & 1, 0);
        assert_eq!(ec3l.in_ridx[0], 1);
        assert_eq!(tx_pool.available(&hal), avail_before);

        // 2. HostAdaptor OUT band 0 is full (check_idx = 2 has owner bit 1 set).
        ec3l.hostadpt_out_ready = true;
        ec3l.out_ring_base[0] = 0x37_0000;
        hal.write32(regs::hostadpt_rx_dma_idx(0), 0);
        hal.write32(0x37_0000 + 2 * 24, 1);
        hal.write32(0x34_0000, held_bid as u32);
        hal.write32(0x34_0000 + 4, 64u32 << 16);
        hal.write32(0x34_0000 + 8, (3u32 << 16) | 64);

        // When OUT is full, txq[0] entry MUST be retained and held_bid MUST NOT be freed.
        assert_eq!(ec3l.drain_out_queues(&hal, &cfg), 0);
        assert_eq!(ec3l.txq_ridx[0], 0);
        assert_eq!(rx_pool.available(&hal), rx_avail_before);
        assert_eq!(hal.read32(0x34_0000 + 8), (3u32 << 16) | 64);

        // Once OUT has room, retry succeeds, advances txq_ridx[0], and returns held_bid.
        hal.write32(0x37_0000 + 2 * 24, 0);
        assert_eq!(ec3l.drain_out_queues(&hal, &cfg), 1);
        assert_eq!(ec3l.txq_ridx[0], 1);
        assert_eq!(rx_pool.available(&hal), rx_avail_before + 1);
    }

    #[test]
    fn test_hart3_txdone_ser_oob_bufid_1856b_payload_and_oversized_host_in() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let tx_pool = TxTokenPool::new(0x40_0000, 64, 0);
        tx_pool.init(&hal, 60);
        let mut popped = [0u16; 2];
        assert_eq!(tx_pool.alloc_batch(&hal, &mut popped), 2);
        let avail_after_pop = tx_pool.available(&hal);

        let rx_pool = RxBufIdPool::new(0x41_0000, 16);
        rx_pool.init(&hal, 10);

        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0100,
            txdone_desc_base: 0x42_0000,
            txdone_ring_size: TXDONE_RING_SIZE,
            txdone_ids_base: 0x43_0000,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x44_0000,
            tx_pkt_buf_base: 0x45_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: tx_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0x46_0000, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0x47_0000, 0],
        };

        let mut ec3l = Ec3lState::new();
        // 1. TXDONE word1 == 0xFFFF_FFFF (SER) breaks without advancing or rearming.
        hal.write32(0x42_0000 + 4, 0xFFFF_FFFF);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 4), 0);
        assert_eq!(ec3l.txdone_idx, 0);

        // 2. Full 1856 B report (12 B header + 1844 B payload): token in final word (+1852)
        //    must be reclaimed (verifying off-by-12 fix).
        let report_addr = 0x4448_0000;
        hal.write16(0x43_0000, 0xFFFF); // invalid shadow BufID -> fallback to desc+0, no OOB rearm
        hal.write32(0x42_0000, report_addr);
        hal.write32(0x42_0000 + 4, 1u32 << 31);
        hal.write32(report_addr, (TXDONE_HDR_TYPE_24 << 27) | (1u32 << 16) | 1856);
        // Fill words 0..460 with metadata (bit 31 set) and put popped[0] at word 460 (+12 + 1840 = +1852).
        for w in 0..460u32 {
            hal.write32(report_addr + 12 + (w << 2), 0x8000_0000);
        }
        hal.write32(
            report_addr + 12 + (460 << 2),
            (popped[0] as u32) | ((TX_TOKEN_TERM as u32) << 15),
        );
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(tx_pool.available(&hal), avail_after_pop + 1);
        // Invalid shadow BufID 0xFFFF must NOT have overwritten desc+0 with OOB eagle_buf_phys.
        assert_eq!(hal.read32(0x42_0000), report_addr);

        // 3. Oversized (> 2048 B) non-host-SW HostAdaptor IN frame dropped without token leak.
        let avail_before_in = tx_pool.available(&hal);
        ec3l.in_ring_base[0] = 0x49_0000;
        ec3l.in_ring_size[0] = 16;
        hal.write32(0x47_0000, 0x4A_0000); // valid stage_txd_dst
        // len = 2500 encoded in w0 bits [30:18]: (2500 << 18) | 1
        hal.write32(0x49_0000, (2500u32 << 18) | 1);
        assert_eq!(ec3l.drain_host_in(&hal, &cfg, 4), 1);
        assert_eq!(tx_pool.available(&hal), avail_before_in);
        assert_eq!(ec3l.stage_widx[0], 0); // NOT staged as truncated frame!
    }

    #[test]
    fn test_hart3_r2_mixed_report_defer_tok_count_zero_and_hostadpt_ser() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let tx_pool = TxTokenPool::new(0x50_0000, 64, 0);
        tx_pool.init(&hal, 60);
        let mut popped = [0u16; 2];
        assert_eq!(tx_pool.alloc_batch(&hal, &mut popped), 2);

        let rx_pool = RxBufIdPool::new(0x51_0000, 16);
        rx_pool.init(&hal, 10);

        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0100,
            txdone_desc_base: 0x52_0000,
            txdone_ring_size: TXDONE_RING_SIZE,
            txdone_ids_base: 0x53_0000,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x54_0000,
            tx_pkt_buf_base: 0x55_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: tx_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0x56_0000, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0x57_0000, 0],
        };

        let mut ec3l = Ec3lState::new();
        // 1. P1-3: try_init_hostadpt rejects 0xFFFF_FFFF, unaligned pointers, and sz > HOST_OUT_RING_SIZE.
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0xFFFF_FFFF);
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0xFFFF_FFFF);
        hal.write32(regs::hostadpt_in_base_ptr(0), 0xFFFF_FFFF);
        hal.write32(regs::hostadpt_in_max_cnt(0), 0xFFFF_FFFF);
        ec3l.try_init_hostadpt(&hal);
        assert!(!ec3l.hostadpt_out_ready);
        assert_eq!(ec3l.in_ring_size[0], 0);

        // Non-sentinel invalid values: unaligned TX/IN base pointers and oversized IN ring count.
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x1002);
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x2000);
        hal.write32(regs::hostadpt_in_base_ptr(0), 0x3002);
        hal.write32(regs::hostadpt_in_max_cnt(0), 64);
        ec3l.try_init_hostadpt(&hal);
        assert!(!ec3l.hostadpt_out_ready);
        assert_eq!(ec3l.in_ring_size[0], 0);

        hal.write32(regs::hostadpt_in_base_ptr(0), 0x3000);
        hal.write32(regs::hostadpt_in_max_cnt(0), HOST_IN_RING_MAX + 1);
        ec3l.try_init_hostadpt(&hal);
        assert_eq!(ec3l.in_ring_size[0], 0);

        // MT7996E Band 0 uses `ndesc = 1024`: must be accepted (`<= HOST_IN_RING_MAX`).
        let mut ec3l_1024 = Ec3lState::new();
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x444A_0000);
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x444B_0000);
        hal.write32(regs::hostadpt_in_base_ptr(0), 0x444D_0000);
        hal.write32(regs::hostadpt_in_max_cnt(0), 1024);
        ec3l_1024.try_init_hostadpt(&hal);
        assert!(ec3l_1024.hostadpt_out_ready);
        assert_eq!(ec3l_1024.in_ring_size[0], 1024);

        // 2. P1-2 SER guard: when payload word is 0xFFFF_FFFF under tok_count == 0, abort
        //    immediately so subsequent words are never spuriously freed.
        let avail_before_zero = tx_pool.available(&hal);
        let rep0 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 1)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base, 1);
        hal.write32(cfg.txdone_desc_base + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep0, (TXDONE_HDR_TYPE_24 << 27) | 128); // tok_count == 0
        hal.write32(rep0 + 12, 0xFFFF_FFFF);
        hal.write32(rep0 + 16, popped[0] as u32);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(tx_pool.available(&hal), avail_before_zero);

        // 3. Mixed report (1 NPU token + 1 host-SW token) while txq[0] is full:
        //    must reclaim the NPU token, count the dropped host forward, rearm the
        //    descriptor with `old_bid`, and advance `txdone_idx` without stalling the ring.
        let idx = ec3l.txdone_idx; // 1
        let rep1 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 2)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base + (idx << 1), 2);
        hal.write32(cfg.txdone_desc_base + (idx << 4) + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep1, (TXDONE_HDR_TYPE_24 << 27) | (2u32 << 16) | 20);
        hal.write32(
            rep1 + 12,
            (popped[1] as u32) | ((TX_TOKEN_HOST_SW as u32) << 15),
        );
        // Mark txq[0] slot 0 as occupied (bit 16 = 0x0001_0000) so forward_txdone_to_host fails.
        hal.write32(cfg.txq_base[0] + 8, 0x0001_0000);
        let avail_before_mixed = tx_pool.available(&hal);
        let host_sw_before = ec3l.stats.host_sw_tokens;
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(ec3l.txdone_idx, idx + 1); // advanced (no ring stall)
        assert_eq!(tx_pool.available(&hal), avail_before_mixed + 1); // NPU token freed
        assert_eq!(ec3l.stats.host_sw_tokens, host_sw_before + 1);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 0);
        assert_eq!(ec3l.stats.txdone_fwd_drops, 1);
        assert_eq!(
            hal.read32(cfg.txdone_desc_base + (idx << 4)),
            crate::eagle_buf_phys(cfg.rx_pkt_buf_base, 2)
        );
        assert_eq!(
            hal.read32(cfg.txdone_desc_base + (idx << 4) + 4),
            crate::hart4_erfl::EAGLE_RX_DESC_CTRL
        );

        // With txq[0] room, the next host-SW report forwards normally.
        hal.write32(cfg.txq_base[0] + 8, 0);
        let idx_fwd = ec3l.txdone_idx;
        let rep_fwd = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 3)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base + (idx_fwd << 1), 3);
        hal.write32(cfg.txdone_desc_base + (idx_fwd << 4) + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep_fwd, (TXDONE_HDR_TYPE_24 << 27) | (1u32 << 16) | 16);
        hal.write32(rep_fwd + 12, (TX_TOKEN_HOST_SW as u32) | ((TX_TOKEN_TERM as u32) << 15));
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(ec3l.txdone_idx, idx_fwd + 1);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 1);
        assert_eq!(hal.read32(cfg.txq_base[0]), 3);
    }

    #[test]
    fn test_hart3_strict_tok_count_zero_skip_term_padding_large_mixed_and_jumbo() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let tx_pool = TxTokenPool::new(0x60_0000, 128, 0x60_8000);
        tx_pool.init(&hal, 100);
        tx_pool.init_jumbo(&hal);
        let mut popped = [0u16; 40];
        assert_eq!(tx_pool.alloc_batch(&hal, &mut popped), 40);
        // Jumbo stack is retired (TX_TOKEN_COUNT == 8192); use one more normal
        // NPU token to keep the mixed tok_count == 4 parsing coverage.
        let extra_tok = tx_pool.alloc_one_unlocked(&hal).unwrap();
        assert!(!TxTokenPool::is_jumbo(extra_tok));

        let rx_pool = RxBufIdPool::new(0x61_0000, 32);
        rx_pool.init(&hal, 24);

        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0100,
            txdone_desc_base: 0x62_0000,
            txdone_ring_size: TXDONE_RING_SIZE,
            txdone_ids_base: 0x63_0000,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x64_0000,
            tx_pkt_buf_base: 0x65_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: tx_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0x66_0000, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0x67_0000, 0],
        };

        let mut ec3l = Ec3lState::new();

        // 1. Strict tok_count == 0 skip: valid NPU + host-SW tokens at +12 must NOT be read,
        //    freed, or forwarded (100% aligned with ClankerNPU/npu_wifi_eagle_dp.c:1848).
        let avail0 = tx_pool.available(&hal);
        let rep0 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 1)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base, 1);
        hal.write32(cfg.txdone_desc_base + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep0, (TXDONE_HDR_TYPE_24 << 27) | 20); // tok_count == 0
        hal.write32(rep0 + 12, (popped[0] as u32) | ((TX_TOKEN_HOST_SW as u32) << 15));
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(tx_pool.available(&hal), avail0);
        assert_eq!(ec3l.stats.tokens_reclaimed, 0);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 0);

        // 2. tok_count == 4 with TX_TOKEN_TERM odd-slot padding + extra NPU token + 0xFFFF_FFFF word skipped (`continue`).
        let idx1 = ec3l.txdone_idx;
        let rep1 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 2)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base + (idx1 << 1), 2);
        hal.write32(cfg.txdone_desc_base + (idx1 << 4) + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep1, (TXDONE_HDR_TYPE_6 << 27) | (4u32 << 16) | 36);
        hal.write32(rep1 + 12, (popped[0] as u32) | ((TX_TOKEN_TERM as u32) << 15));
        hal.write32(rep1 + 16, 0x8000_0000); // metadata word skipped
        hal.write32(rep1 + 20, (extra_tok as u32) | ((popped[1] as u32) << 15));
        hal.write32(rep1 + 24, 0xFFFF_FFFF); // skipped via `continue` (C `npu_wifi_eagle_dp.c:1855`)
        hal.write32(rep1 + 28, (popped[2] as u32) | ((TX_TOKEN_TERM as u32) << 15));
        let jumbo_before = tx_pool.jumbo_available(&hal);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(tx_pool.available(&hal), avail0 + 4);
        assert_eq!(tx_pool.jumbo_available(&hal), jumbo_before);

        // 3. Large mixed report (tok_count = 35 > 16) hits cold two-pass path; when txq[0]
        //    is full the host forward is dropped but NPU tokens are still reclaimed and
        //    `txdone_idx` advances.
        let idx2 = ec3l.txdone_idx;
        let rep2 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 3)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base + (idx2 << 1), 3);
        hal.write32(cfg.txdone_desc_base + (idx2 << 4) + 4, (1u32 << 31) | (128u32 << 16));
        hal.write32(rep2, (TXDONE_HDR_TYPE_24 << 27) | (35u32 << 16) | (12 + 18 * 4));
        for k in 0..17u32 {
            let t0 = popped[(3 + k * 2) as usize] as u32;
            let t1 = popped[(4 + k * 2) as usize] as u32;
            hal.write32(rep2 + 12 + (k << 2), t0 | (t1 << 15));
        }
        // 35th token is host-SW at word 17
        hal.write32(rep2 + 12 + (17 << 2), (TX_TOKEN_HOST_SW as u32) | ((TX_TOKEN_TERM as u32) << 15));
        // Block txq[0] -> drop host forward, still free all 34 NPU tokens and advance.
        hal.write32(cfg.txq_base[0] + 8, 0x0001_0000);
        let avail_before_large = tx_pool.available(&hal);
        let host_sw_before_large = ec3l.stats.host_sw_tokens;
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(ec3l.txdone_idx, idx2 + 1);
        assert_eq!(tx_pool.available(&hal), avail_before_large + 34);
        assert_eq!(ec3l.stats.host_sw_tokens, host_sw_before_large + 1);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 0);
        assert_eq!(ec3l.stats.txdone_fwd_drops, 1);
        assert_eq!(hal.read32(cfg.txq_base[0]), 0);

        // 4. Regression: under Linux 7.4 `WaitTokenIdSize(8192)` (`npu_token_limit = 8192`),
        //    host SW token `13100` (in the jumbo id range) MUST be classified as host-SW and
        //    forwarded to `txq[0]`, never touched as an NPU jumbo token.
        let mut cfg_8k = cfg;
        cfg_8k.npu_token_limit = 8192;
        let jumbo_before_8k = tx_pool.jumbo_available(&hal);
        let host_sw_before_8k = ec3l.stats.host_sw_tokens;
        let fwd_before_8k = ec3l.stats.txdone_host_forwarded;
        let idx3 = ec3l.txdone_idx;
        let rep3 = crate::eagle_buf_uncached(cfg_8k.rx_pkt_buf_base, 4)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg_8k.txdone_ids_base + (idx3 << 1), 4);
        hal.write32(cfg_8k.txdone_desc_base + (idx3 << 4) + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep3, (TXDONE_HDR_TYPE_24 << 27) | (1u32 << 16) | 16);
        hal.write32(rep3 + 12, 13100u32 | ((TX_TOKEN_TERM as u32) << 15));
        hal.write32(cfg_8k.txq_base[0] + 8, 0);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg_8k, 1), 1);
        assert_eq!(tx_pool.jumbo_available(&hal), jumbo_before_8k);
        assert_eq!(ec3l.stats.host_sw_tokens, host_sw_before_8k + 1);
        assert_eq!(ec3l.stats.txdone_host_forwarded, fwd_before_8k + 1);
        assert_eq!(hal.read32(cfg_8k.txq_base[0]), 4);
    }

    #[test]
    fn test_hart3_npu_limit_8192_host_sw_token_13100_forwarded_not_jumbo() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let tx_pool = TxTokenPool::new(0x68_0000, 64, 0x68_8000);
        tx_pool.init(&hal, 16);
        tx_pool.init_jumbo(&hal);
        let jumbo_before = tx_pool.jumbo_available(&hal);
        let rx_pool = RxBufIdPool::new(0x69_0000, 32);
        rx_pool.init(&hal, 16);
        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0100,
            txdone_desc_base: 0x6A_0000,
            txdone_ring_size: TXDONE_RING_SIZE,
            txdone_ids_base: 0x6B_0000,
            npu_token_limit: 8192,
            rx_pkt_buf_base: 0x6C_0000,
            tx_pkt_buf_base: 0x6D_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: tx_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0x6E_0000, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0x6F_0000, 0],
        };
        let mut ec3l = Ec3lState::new();
        let rep = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 1)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base, 1);
        hal.write32(cfg.txdone_desc_base + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep, (TXDONE_HDR_TYPE_24 << 27) | (1u32 << 16) | 16);
        hal.write32(rep + 12, 13100u32 | ((TX_TOKEN_TERM as u32) << 15));
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(tx_pool.available(&hal), 16);
        assert_eq!(tx_pool.jumbo_available(&hal), jumbo_before);
        assert_eq!(ec3l.stats.tokens_reclaimed, 0);
        assert_eq!(ec3l.stats.jumbo_tokens, 0);
        assert_eq!(ec3l.stats.host_sw_tokens, 1);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 1);
        assert_eq!(ec3l.stats.txdone_fwd_drops, 0);
        let e = cfg.txq_base[0];
        assert_eq!(hal.read32(e), 1);
        assert_eq!(hal.read16(e + 6), 64);
        assert_eq!(hal.read8(e + 10), 3);
    }

    #[test]
    fn test_hart3_ppe_wifi_buf_batch_free_and_unbound_host_forward() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let tx_pool = TxTokenPool::new(0x70_0000, 32, 0);
        tx_pool.init(&hal, 8);
        let rx_pool = RxBufIdPool::new(0x71_0000, 64);
        rx_pool.init(&hal, 16);
        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0100,
            txdone_desc_base: 0x72_0000,
            txdone_ring_size: TXDONE_RING_SIZE,
            txdone_ids_base: 0x73_0000,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x74_0000,
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: tx_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0x76_0000, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };
        let mut ec3l = Ec3lState::new();

        // 1. 16 FREE entries: batch-flushed at 16, all popped.
        let avail_before = rx_pool.available(&hal);
        hal.write32(regs::PPE_WIFI_BUF_CNT, 16);
        {
            let mut q = hal.ppe_ids.borrow_mut();
            for i in 0..16u32 {
                q.push(regs::PPE_WIFI_BUF_FREE | (20 + i));
            }
        }
        assert_eq!(ec3l.drain_ppe_wifi_buf(&hal, &cfg), 16);
        assert_eq!(hal.ppe_pops.get(), 16);
        assert_eq!(rx_pool.available(&hal), avail_before + 16);
        assert_eq!(ec3l.txq0_widx, 0);
        assert_eq!(ec3l.stats.invalid_bufid_drops, 0);

        // 2. Unbound entry (FREE clear): forward to txq[0] with wcid/info/seg_len and pop.
        hal.write32(regs::PPE_WIFI_BUF_CNT, 1);
        hal.ppe_ids.borrow_mut().push(5u32);
        hal.write32(regs::PPE_WIFI_BUF_INFO, (7u32 << 16) | 0x1234);
        hal.write32(crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 5), 300u32 << 3);
        let pops_before = hal.ppe_pops.get();
        let avail_before_fwd = rx_pool.available(&hal);
        assert_eq!(ec3l.drain_ppe_wifi_buf(&hal, &cfg), 1);
        assert_eq!(hal.ppe_pops.get(), pops_before + 1);
        assert_eq!(rx_pool.available(&hal), avail_before_fwd);
        assert_eq!(ec3l.txq0_widx, 1);
        let e = cfg.txq_base[0];
        assert_eq!(hal.read32(e), 5);
        assert_eq!(hal.read16(e + 4), 0x1234);
        assert_eq!(hal.read16(e + 6), 300);
        assert_eq!(hal.read16(e + 8), 300);
        assert_eq!(hal.read8(e + 10), 3);
        assert_eq!(hal.read8(e + 11), 7);

        // 3. Unbound entry while txq[0] slot is owned: pop + free id back to rx_bufid_pool.
        let e1 = cfg.txq_base[0].wrapping_add(12);
        hal.write8(e1.wrapping_add(10), 1);
        hal.write32(regs::PPE_WIFI_BUF_CNT, 1);
        hal.ppe_ids.borrow_mut().push(6u32);
        hal.write32(regs::PPE_WIFI_BUF_INFO, 0);
        hal.write32(crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 6), 64u32 << 3);
        let pops_before_full = hal.ppe_pops.get();
        let avail_before_full = rx_pool.available(&hal);
        assert_eq!(ec3l.drain_ppe_wifi_buf(&hal, &cfg), 1);
        assert_eq!(hal.ppe_pops.get(), pops_before_full + 1);
        assert_eq!(rx_pool.available(&hal), avail_before_full + 1);
        assert_eq!(ec3l.txq0_widx, 1);

        // 4. `drain_out_queues` drains PPE FIFO even before HostAdaptor OUT is ready.
        assert!(!ec3l.hostadpt_out_ready);
        let pops_before_notready = hal.ppe_pops.get();
        hal.write32(regs::PPE_WIFI_BUF_CNT, 1);
        hal.ppe_ids.borrow_mut().push(regs::PPE_WIFI_BUF_FREE | 7);
        let avail_before_notready = rx_pool.available(&hal);
        assert_eq!(ec3l.drain_out_queues(&hal, &cfg), 1);
        assert_eq!(hal.ppe_pops.get(), pops_before_notready + 1);
        assert_eq!(rx_pool.available(&hal), avail_before_notready + 1);
    }

    #[test]
    fn test_hart3_wave5_hdr_ffff_skip_rearm_and_dma_whitelist() {
        let hal = MockHal::new();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
        let tx_pool = TxTokenPool::new(0x4440_0000, 32, 0x4441_0000);
        tx_pool.init(&hal, 16);
        let rx_pool = RxBufIdPool::new(0x4442_0000, 32);
        rx_pool.init(&hal, 32);

        let cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x100,
            txdone_desc_base: 0x4443_0000,
            txdone_ring_size: TXDONE_RING_SIZE,
            txdone_ids_base: 0x4444_0000,
            npu_token_limit: 1000,
            rx_pkt_buf_base: 0x4450_0000,
            tx_pkt_buf_base: 0x4460_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: tx_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0x4445_0000, 0x4446_0000],
            mseg_base: [0, 0x4447_0000],
            tx_stage_base: [0x4448_0000, 0],
        };
        let mut ec3l = Ec3lState::new();

        // 1. `hdr == 0xFFFF_FFFF` (cold-boot prefetched TXDONE slot: NPU-local buffer
        //    header sentinel was never overwritten by MT7996E) must be skipped and
        //    rearmed, NOT defer-retried forever: bus_faults += 1, no token parse/free,
        //    no forward to `txq[0]`, descriptor rearmed with `old_bid` and
        //    `EAGLE_RX_DESC_CTRL`, `txdone_idx` advances 0 -> 1, and the ring is kicked.
        //    Slot 1 with a valid Type-24 report must then process cleanly in the same poll.
        let mut popped = [0u16; 2];
        assert_eq!(tx_pool.alloc_batch(&hal, &mut popped), 2);
        let rep0 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 1)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        let rep1 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 2)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base, 1);
        hal.write16(cfg.txdone_ids_base + 2, 2);
        hal.write32(cfg.txdone_desc_base + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(cfg.txdone_desc_base + 16 + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep0, 0xFFFF_FFFF);
        // Valid-looking tokens after the sentinel header must NOT be reclaimed/forwarded.
        hal.write32(rep0 + 12, (popped[1] as u32) | ((TX_TOKEN_TERM as u32) << 15));
        hal.write32(rep1, (TXDONE_HDR_TYPE_24 << 27) | (1u32 << 16) | 16);
        hal.write32(rep1 + 12, (popped[0] as u32) | ((TX_TOKEN_TERM as u32) << 15));
        let kick_reg = crate::resolve_hif_reg(cfg.hif_base, cfg.txdone_reg_off)
            .expect("valid HIF base")
            .wrapping_add(8);
        hal.write32(kick_reg, 0xDEAD_BEEF);
        let avail_before = tx_pool.available(&hal);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 4), 2);
        assert_eq!(ec3l.txdone_idx, 2);
        assert_eq!(ec3l.stats.bus_faults, 1);
        assert_eq!(ec3l.stats.txdone_reports, 2);
        assert_eq!(ec3l.stats.tokens_reclaimed, 1);
        assert_eq!(ec3l.stats.host_sw_tokens, 0);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 0);
        assert_eq!(tx_pool.available(&hal), avail_before + 1);
        // Slot 0 rearmed with `old_bid` (1), DDONE cleared, then slot 1 with bid 2.
        assert_eq!(
            hal.read32(cfg.txdone_desc_base),
            crate::eagle_buf_phys(cfg.rx_pkt_buf_base, 1)
        );
        assert_eq!(
            hal.read32(cfg.txdone_desc_base + 4),
            crate::hart4_erfl::EAGLE_RX_DESC_CTRL
        );
        assert_eq!(
            hal.read32(cfg.txdone_desc_base + 16),
            crate::eagle_buf_phys(cfg.rx_pkt_buf_base, 2)
        );
        assert_eq!(
            hal.read32(cfg.txdone_desc_base + 16 + 4),
            crate::hart4_erfl::EAGLE_RX_DESC_CTRL
        );
        // Tail kick publishes cidx = last processed index (1) to `txdone_reg + 8`.
        assert_eq!(hal.read32(kick_reg), 1);

        // 2. `drain_host_in` rejects invalid `pkt_phys` (MMIO / NPU private FW / .dram_bss / overflow)
        //    without allocating a token or staging an entry.
        let in_base = 0x4449_0000u32;
        hal.write32(regs::hostadpt_in_base_ptr(0), in_base);
        hal.write32(regs::hostadpt_in_max_cnt(0), 16);
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x444A_0000);
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x444B_0000);
        ec3l.try_init_hostadpt(&hal);
        let stage_txd = 0x444C_0000u32;
        hal.write32(cfg.tx_stage_base[0], stage_txd);
        let bad_addrs = [0u32, 0x1F00_0000, 0x8401_0000, 0x841C_0000, 0x7FFF_FF00, 0xFFFF_FF00];
        let tok_avail_before = tx_pool.available(&hal);
        for (i, &bad_addr) in bad_addrs.iter().enumerate() {
            let entry = in_base + (i as u32) * HOST_ADAPTOR_IN_STRIDE;
            hal.write32(entry, (512u32 << 18) | 1);
            hal.write32(entry + 4, bad_addr);
        }
        assert_eq!(ec3l.drain_host_in(&hal, &cfg, 8), bad_addrs.len() as u32);
        assert_eq!(ec3l.stats.dma_addr_rejects, bad_addrs.len() as u32);
        assert_eq!(tx_pool.available(&hal), tok_avail_before);
        assert_eq!(hal.read8(cfg.tx_stage_base[0] + 12), 0);

        // 2b. `drain_host_in` accepts 2 GiB streaming `pkt_phys` (`>= 0xC000_0000`, including
        //     `0xC400_1000` / `0xC414_1000` which are upper-1GiB host RAM, NOT NPU private DRAM).
        let in_idx_ok = ec3l.in_ridx[0];
        let ok_addrs = [0xD400_1002u32, 0xC400_1000, 0xC414_1000];
        for (i, &ok_addr) in ok_addrs.iter().enumerate() {
            let entry = in_base + (in_idx_ok + i as u32) * HOST_ADAPTOR_IN_STRIDE;
            hal.write32(entry, (128u32 << 18) | 1);
            hal.write32(entry + 4, ok_addr);
            hal.write32(cfg.tx_stage_base[0] + ((i as u32) << 4), stage_txd);
        }
        assert_eq!(ec3l.drain_host_in(&hal, &cfg, 4), ok_addrs.len() as u32);
        assert_eq!(ec3l.stats.dma_addr_rejects, bad_addrs.len() as u32);
        assert_eq!(ec3l.stage_widx[0], ok_addrs.len() as u32);
        for i in 0..ok_addrs.len() {
            hal.write8(cfg.tx_stage_base[0] + ((i as u32) << 4) + 12, 0);
        }
        ec3l.stage_widx[0] = 0;

        // 3. `host_ring_submit` rejects invalid `dst_buf` (NPU private DRAM / FT_CMD_WIN / MMIO),
        //    while accepting 2B-aligned payload addresses (`align = 1`, e.g. `NET_IP_ALIGN`)
        //    and 2 GiB streaming `page_pool` buffers (`>= 0xC000_0000`).
        let out_ring1 = 0x444B_0000u32;
        hal.write32(out_ring1 + 12, 0x8400_1000); // NPU private FW DRAM
        assert!(!ec3l.host_ring_submit(&hal, 1, 0x8450_0000, 128, 1, 0, 0, 128, true, 0));
        hal.write32(out_ring1 + 12, 0x8414_0000); // FT_CMD_WIN (NPU private DRAM)
        assert!(!ec3l.host_ring_submit(&hal, 1, 0x8450_0000, 128, 1, 0, 0, 128, true, 0));
        assert_eq!(ec3l.stats.dma_addr_rejects, bad_addrs.len() as u32 + 2);
        assert_eq!(hal.read32(regs::hostadpt_rx_dma_idx(1)), 0);

        // 2B-aligned valid DRAM payload (`0x8450_0002`) is accepted (`align = 1`).
        hal.write32(out_ring1 + 12, 0x8450_0002);
        assert!(ec3l.host_ring_submit(&hal, 1, 0x8450_0002, 128, 1, 0, 0, 128, true, 0));
        assert_eq!(hal.read32(regs::hostadpt_rx_dma_idx(1)), 1);

        // 2 GiB `page_pool` buffers (`0xE800_0040`, `0xC414_0040`) are accepted.
        hal.write32(out_ring1 + 24 + 12, 0xE800_0040);
        assert!(ec3l.host_ring_submit(&hal, 1, 0x8450_0002, 128, 1, 0, 0, 128, true, 0));
        hal.write32(out_ring1 + 48 + 12, 0xC414_0040);
        assert!(ec3l.host_ring_submit(&hal, 1, 0x8450_0002, 128, 1, 0, 0, 128, true, 0));
        hal.write32(out_ring1 + 24, 0);
        hal.write32(out_ring1 + 48, 0);
        hal.write32(regs::hostadpt_rx_dma_idx(1), 1);

        // 4. `dma_copy` failure rolls back without publishing dirty descriptors or leaking tokens.
        hal.dma_copy_ok.set(false);
        let out_ring1_slot1 = out_ring1 + 24;
        hal.write32(out_ring1_slot1 + 12, 0x8450_1002);
        assert!(!ec3l.host_ring_submit(&hal, 1, 0x8450_1000, 128, 1, 0, 0, 128, true, 0));
        assert_eq!(ec3l.stats.dma_copy_timeouts, 1);
        assert_eq!(hal.read32(regs::hostadpt_rx_dma_idx(1)), 1);
        assert_eq!(hal.read32(out_ring1_slot1), 0);

        // HostAdaptor IN `dma_copy` failure recycles allocated TX token & does not stage dirty entry.
        let tok_before_fail = tx_pool.available(&hal);
        let in_entry_idx = ec3l.in_ridx[0];
        let in_entry = in_base + in_entry_idx * HOST_ADAPTOR_IN_STRIDE;
        hal.write32(in_entry, (128u32 << 18) | 1);
        hal.write32(in_entry + 4, 0x8450_2002); // 2B-aligned valid payload
        assert_eq!(ec3l.drain_host_in(&hal, &cfg, 4), 0);
        assert_eq!(ec3l.stats.dma_copy_timeouts, 2);
        assert_eq!(tx_pool.available(&hal), tok_before_fail);
        assert_eq!(ec3l.in_ridx[0], in_entry_idx);
        assert_eq!(hal.read8(cfg.tx_stage_base[0] + 12), 0);
        hal.dma_copy_ok.set(true);

        // 5. `try_init_hostadpt` rejects NPU private DRAM (`FT_CMD_WIN` `0x8414_0000`).
        let mut ec3l_init = Ec3lState::new();
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x8414_0000);
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x444B_0000);
        hal.write32(regs::hostadpt_in_base_ptr(0), 0x8414_0000);
        hal.write32(regs::hostadpt_in_max_cnt(0), 16);
        ec3l_init.try_init_hostadpt(&hal);
        assert!(!ec3l_init.hostadpt_out_ready);
        assert_eq!(ec3l_init.in_ring_size[0], 0);
        assert_eq!(ec3l_init.stats.dma_addr_rejects, 2);
    }

    #[test]
    fn test_wave9_ec3l_zero_txdone_refill_txq0_64_reserve_and_band1_retry() {
        let hal = MockHal::new();
        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let elastic_base = 0x4440_0000u32;
        let elastic = TxTokenElasticPool::new(elastic_base, TX_TOKEN_COUNT);
        assert_eq!(elastic.init_elastic(&hal, 2_048), 2_048);

        let rx_pool = RxBufIdPool::new(0x4442_0000, 128);
        rx_pool.init(&hal, 64);

        let txq0 = 0x4443_0000u32;
        let txq1 = 0x4444_0000u32;
        let out0 = 0x4445_0000u32;
        let out1 = 0x4446_0000u32;
        let rx_pkt_buf = 0x4800_0000u32;

        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0200,
            txdone_desc_base: 0x4447_0000,
            txdone_ring_size: 16,
            txdone_ids_base: 0x4448_0000,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: rx_pkt_buf,
            tx_pkt_buf_base: 0x8CC0_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: TxTokenPool::new(elastic_base, TX_TOKEN_COUNT, 0),
            rx_bufid_pool: rx_pool,
            txq_base: [txq0, txq1],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };

        let mut st = Ec3lState::new();
        st.hostadpt_out_ready = true;
        st.out_ring_base = [out0, out1];

        let mut tmp = [0u16; 8];
        assert_eq!(elastic.alloc_band_spsc(&hal, 0, &mut tmp), 8);
        assert_eq!(elastic.available_band(&hal, 0), 504);
        assert_eq!(st.poll_txdone(&hal, &cfg, 16), 0);
        assert_eq!(elastic.available_band(&hal, 0), 512, "poll_txdone must refill Q0 even with 0 TXDONE reports");

        st.txq_ridx[0] = 0;
        st.txq0_widx = TXQ_RING_SIZE - TXQ0_TXFREE_RESERVE_SLOTS;
        hal.write32(regs::PPE_WIFI_BUF_CNT, 1);
        hal.ppe_ids.borrow_mut().push(7u32);
        assert_eq!(st.drain_ppe_wifi_buf(&hal, &cfg), 0);
        assert_eq!(hal.ppe_pops.get(), 0, "unbound frame must stay in PPE_WIFI_BUF FIFO when free <= 64");
        assert_eq!(st.txq0_widx, 448);
        let new_bid = st.forward_txdone_to_host(&hal, &cfg, 0, 5, 64);
        assert!(new_bid.is_some(), "forward_txdone_to_host must use reserved 64 slots");
        assert_eq!(st.txq0_widx, 449);

        let e1 = txq1;
        hal.write32(e1, 10);
        hal.write32(e1 + 4, (128u32 << 16) | 3);
        hal.write32(e1 + 8, (3u32 << 16) | 128);
        hal.write32(regs::hostadpt_rx_dma_idx(1), 0);
        hal.write32(out1 + 2 * 24, 1);
        let avail_before = rx_pool.available(&hal);
        assert_eq!(st.drain_out_txq_band(&hal, &cfg, 1), 0);
        assert_eq!(st.stats.host_out_full, 1);
        assert_eq!(st.txq_ridx[1], 0, "band 1 must NOT advance txq_ridx on host_out_full");
        assert_eq!(hal.read32(e1), 10, "band 1 must retain entry on host_out_full");
        assert_eq!(rx_pool.available(&hal), avail_before, "band 1 must NOT free buf_id on host_out_full");

        hal.write32(out1 + 2 * 24, 0);
        hal.write32(out1 + 12, 0x8500_0000);
        assert_eq!(st.drain_out_txq_band(&hal, &cfg, 1), 1);
        assert_eq!(st.txq_ridx[1], 1);
        assert_eq!(rx_pool.available(&hal), avail_before + 1);
    }

    #[test]
    fn ec3l_emergency_park_partial_and_full_drain_preserves_every_token() {
        let hal = MockHal::new();
        let pool_base = 0x4480_0000u32;
        let legacy = TxTokenPool::new(pool_base, crate::bufid::TX_TOKEN_COUNT, 0);
        let elastic = TxTokenElasticPool::from_legacy(legacy);
        // Fill all 3 pools completely: Q0=512, Q1=512, H3_CENTRAL=7,168 (total=8,192).
        assert_eq!(elastic.init_elastic(&hal, 8_192), 8_192);
        assert_eq!(elastic.available_total(&hal), 8_192);

        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0200,
            txdone_desc_base: 0x4482_0000,
            txdone_ring_size: 16,
            txdone_ids_base: 0x4483_0000,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x4800_0000,
            tx_pkt_buf_base: 0x8CC0_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: legacy,
            rx_bufid_pool: RxBufIdPool::new(0x4484_0000, 64),
            txq_base: [0, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };

        let mut st = Ec3lState::new();
        let overflow_toks = [101u16, 102, 103, 104, 105];
        st.reclaim_tx_tokens(&hal, &cfg, true, &overflow_toks);
        assert_eq!(st.emergency_parked_len(), 5, "all 5 overflow tokens must park when 3 pools are full");

        // Consume exactly 2 tokens from Q0 -> drain_emergency_tokens must push 2 and compact the remaining 3.
        let mut out2 = [0u16; 2];
        assert_eq!(elastic.alloc_band_spsc(&hal, 0, &mut out2), 2);
        st.drain_emergency_tokens(&hal, elastic);
        assert_eq!(st.emergency_parked_len(), 3, "partial drain must compact remaining 3 tokens");
        assert_eq!(st.emergency_toks[0], 103);
        assert_eq!(st.emergency_toks[1], 104);
        assert_eq!(st.emergency_toks[2], 105);

        // Consume 4 more tokens from Q0 -> drain_emergency_tokens must flush remaining 3 completely.
        let mut out4 = [0u16; 4];
        assert_eq!(elastic.alloc_band_spsc(&hal, 0, &mut out4), 4);
        st.drain_emergency_tokens(&hal, elastic);
        assert_eq!(st.emergency_parked_len(), 0, "all parked tokens must drain to zero");
        assert_eq!(elastic.available_total(&hal), 8_192 - 6 + 5);
    }

    #[test]
    fn ec3l_flush_emergency_to_pool_preserves_tokens_and_counts_overflow_drops() {
        let hal = MockHal::new();
        let pool_base = 0x4490_0000u32;
        let legacy = TxTokenPool::new(pool_base, 8_192, 0);
        let elastic = TxTokenElasticPool::new(pool_base, 8_192);
        assert_eq!(elastic.init_elastic(&hal, 8_192), 8_192);
        assert_eq!(elastic.available_total(&hal), 8_192);

        let hif = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();
        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0200,
            txdone_desc_base: 0x4482_0000,
            txdone_ring_size: 16,
            txdone_ids_base: 0x4483_0000,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x4800_0000,
            tx_pkt_buf_base: 0x8CC0_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::new(0, 0),
            token_pool: legacy,
            rx_bufid_pool: RxBufIdPool::new(0x4484_0000, 64),
            txq_base: [0, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };

        let mut st = Ec3lState::new();
        let extra: [u16; 35] = core::array::from_fn(|i| 200 + i as u16);
        st.reclaim_tx_tokens(&hal, &cfg, true, &extra);
        assert_eq!(st.emergency_parked_len(), 32);
        assert_eq!(st.stats.overflow_drops, 3, "excess beyond 32-slot park must be counted");

        let mut drained = [0u16; 32];
        assert_eq!(elastic.alloc_band_spsc(&hal, 0, &mut drained), 32);
        let flushed = st.flush_emergency_to_pool(&hal, legacy);
        assert_eq!(flushed, 32);
        assert_eq!(st.emergency_parked_len(), 0);
        assert_eq!(elastic.available_total(&hal), 8_192, "100% conservation across reset flush");
    }

    #[test]
    fn quiesced_reset_preserves_emergency_and_etxf_tokens_when_pool_is_full() {
        let hal = MockHal::new();
        let pool_base = 0x4490_0000u32;
        let legacy = TxTokenPool::new(pool_base, 8_192, 0);
        let elastic = TxTokenElasticPool::new(pool_base, 8_192);
        assert_eq!(elastic.init_elastic(&hal, 8_192), 8_192);
        assert_eq!(elastic.available_total(&hal), 8_192);

        // Simulate a full pool + 4 cached tokens in EtxfState + 6 parked tokens in Ec3lState.
        let mut etxf = crate::hart2_etxf::EtxfState::new(0x1234);
        etxf.seed_tok_cache_for_test(&[500, 501, 502, 503]);

        let mut ec3l = Ec3lState::new();
        ec3l.park_tokens_quiesced(&[600, 601, 602, 603, 604, 605]);
        assert_eq!(ec3l.emergency_parked_len(), 6);

        // Step 1: Etxf return_tok_cache_to_pool when pool is completely full -> retains all 4!
        let ret = etxf.return_tok_cache_to_pool(&hal, legacy);
        assert_eq!(ret, 0);
        assert_eq!(etxf.unreturned_tok_slice(), &[500, 501, 502, 503]);

        // Step 2: Park unreturned Etxf tokens into Ec3l and clear Etxf cache.
        let parked = ec3l.park_tokens_quiesced(etxf.unreturned_tok_slice());
        assert_eq!(parked, 4);
        etxf.clear_tok_cache();
        assert_eq!(ec3l.emergency_parked_len(), 10);

        // Step 3: Flush while pool is STILL full -> 0 flushed, reset_preserving_emergency keeps all 10!
        assert_eq!(ec3l.flush_emergency_to_pool(&hal, legacy), 0);
        ec3l.stats.txdone_reports = 777;
        ec3l.reset_preserving_emergency();
        assert_eq!(ec3l.stats.txdone_reports, 0, "regular stats reset");
        assert_eq!(ec3l.emergency_parked_len(), 10, "parked tokens preserved across reset");
        assert_eq!(ec3l.stats.overflow_drops, 0);

        // Step 4: Once Q0 drains 10 slots, flush recovers all 10 with 100% conservation.
        let mut drained = [0u16; 10];
        assert_eq!(elastic.alloc_band_spsc(&hal, 0, &mut drained), 10);
        assert_eq!(ec3l.flush_emergency_to_pool(&hal, legacy), 10);
        assert_eq!(ec3l.emergency_parked_len(), 0);
        assert_eq!(elastic.available_total(&hal), 8_192);
    }
}
