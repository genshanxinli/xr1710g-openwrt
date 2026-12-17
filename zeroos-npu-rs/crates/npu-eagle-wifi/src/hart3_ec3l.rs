//! Hart3 `EC3L`: Host adaptor IN/OUT drain & TXDONE token completion/reclaim.
//!
//! Mirrors `ClankerNPU`: `npu_wifi_eagle_dp.c` (`eagle_ec3l_*`, `eagle_txdone_poll`).
//! - TXDONE ring: `512` entries (power-of-2 mask `0x1FF`), report address from
//!   `txdone_ids_base[idx]` (fallback to `desc + 0`), read through uncached alias
//!   (`eagle_buf_uncached`, bypassing D-cache so no stale cache line can be observed),
//!   with post-12B-header payload clamped to `EAGLE_TXDONE_REPORT_MAX = 1844` (1856 B total).
//! - Header types `6` and `24`:
//!   - `hdr = REG32(report_addr)`, `hdr_type = (hdr >> 27) & 0x1F`,
//!     `payload_len = (hdr & 0xFFFF).saturating_sub(12).min(1844)`, `tok_count = (hdr >> 16) & 0x3FF`.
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
    hw_mutex_id, regs, CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexOps, MmioOps,
};
use npu_qos_aqm::StaQEngine;

use crate::bufid::{RxBufIdPool, TxTokenPool, TX_TOKEN_COUNT, TX_TOKEN_HOST_SW, TX_TOKEN_TERM};
use crate::emlsr::EmlsrTable;
use crate::hart1_erxd::{MSEG_MAX_SEGS, MSEG_RING_MASK, TXQ_RING_MASK};
use crate::hart2_etxf::{EAGLE_PKT_BUF_SHIFT, HOST_STAGED_RING_MASK};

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
    /// DRAM base of TXDONE `u16[512]` BufID shadow table (SRAM type 23; `0` falls back to `desc+0`).
    pub txdone_ids_base: u32,
    /// Maximum NPU-owned token ID (`min(token_id_size, 0x3400 = 13_312)`).
    pub npu_token_limit: u16,
    /// Base address of RX packet buffer pool (`rx_pkt_buf_base`, 2 KiB stride per `buf_id`).
    pub rx_pkt_buf_base: u32,
    /// Base address of NPU TX packet buffer pool (`tx_pkt_buf_base`, 2 KiB stride per token).
    pub tx_pkt_buf_base: u32,
    /// Compact 24 KiB STA-QLimit (`type 41`) base (`0` disables).
    pub sta_q41_base: u32,
    /// Type 28 token-to-WCID overlay base.
    pub buf_state_base: u32,
    /// Shared eMLSR lookup table.
    pub emlsr: EmlsrTable,
    /// TX token pool (`13,312` tokens + isolated jumbo stack).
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
}

/// Compact read-only metadata passed by reference to TXDONE report helpers to keep
/// RV32 register pressure low and callee stack frames `<= 128 B`.
#[derive(Copy, Clone)]
struct TxdoneReportMeta {
    idx: u32,
    report_uncached: u32,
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
            },
        }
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
                    && sz <= HOST_OUT_RING_SIZE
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
                    }
                }
            }
            r += 1;
        }
    }

    /// Classify whether a non-terminator 15-bit TXDONE token belongs to the host SW range.
    /// Jumbo tokens (`13,056..13,312`) are ALWAYS NPU-owned even when `npu_limit < 13,056`
    /// (e.g. Linux 7.4 `WaitTokenIdSize(8192)`), so they must never be misclassified as host-SW.
    #[inline(always)]
    const fn is_host_sw_token(tok: u16, npu_limit: u16) -> bool {
        !TxTokenPool::is_jumbo(tok) && (tok == TX_TOKEN_HOST_SW || tok >= npu_limit)
    }

    /// Unified Type-6/24 TXDONE report processor (merges buffered small-report, large two-pass,
    /// and no-host-forward paths into one parameterized loop without `IntoIter<u16, 2>::next`).
    ///
    /// Preserves exact semantics:
    /// - When `check_host_fwd && meta.tok_count <= EC3L_BUFFERED_TOK_MAX`: single-pass read,
    ///   buffering NPU tokens on stack and forwarding to `txq[0]` before reclaiming any token.
    /// - When `check_host_fwd && meta.tok_count > EC3L_BUFFERED_TOK_MAX`: Pass 1 scans for any
    ///   host-SW token without mutation; forwards to `txq[0]` first; Pass 2 reclaims all tokens.
    /// - When `!check_host_fwd`: single-pass direct token reclaim.
    #[inline(never)]
    fn process_txdone_report<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        meta: &TxdoneReportMeta,
        check_host_fwd: bool,
        free_buf: &mut [u16; 16],
        free_len: &mut usize,
    ) -> Option<u16> {
        let mut pending_len = 0usize;
        let mut host_sw_cnt = 0u32;

        // mode 0 = direct reclaim, 1 = buffered single-pass, 2 = scan-only pass 1 (large report)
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
                    hal.read32(meta.report_uncached.wrapping_add(12).wrapping_add(w << 2));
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
                                    free_buf,
                                    free_len,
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
                cur_bid =
                    self.forward_txdone_to_host(hal, cfg, meta.idx, meta.old_bid, meta.pkt_len)?;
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
                        free_buf,
                        free_len,
                    );
                    i += 1;
                }
                return Some(cur_bid);
            }

            // Large report Pass 1 finished (and forwarded if needed): run Pass 2 direct reclaim.
            mode = 0;
        }
    }

    /// Process a single 15-bit token extracted from a TXDONE report.
    /// Kept out of `.text.hot` (`#[inline(never)]`) so `poll_txdone` stays compact in I-cache.
    #[inline(never)]
    fn handle_token<H: MmioOps + CacheOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        tok: u16,
        npu_limit: u16,
        free_buf: &mut [u16; 16],
        free_len: &mut usize,
    ) -> bool {
        if tok == TX_TOKEN_TERM {
            return false;
        }
        if Self::is_host_sw_token(tok, npu_limit) {
            self.stats.host_sw_tokens = self.stats.host_sw_tokens.wrapping_add(1);
            return true;
        }

        // Complete STA-Q inflight counter + delay probe, and update eMLSR `fw_done`.
        if let Some(wcid) =
            StaQEngine::record_done_tok(hal, cfg.sta_q41_base, cfg.buf_state_base, tok)
        {
            cfg.emlsr.on_tx_done(hal, wcid);
        }

        // Jumbo tokens (13,056..13,312) return strictly to the isolated jumbo stack.
        if TxTokenPool::is_jumbo(tok) {
            self.stats.jumbo_tokens = self.stats.jumbo_tokens.wrapping_add(1);
            if cfg.token_pool.free_jumbo(hal, tok) {
                self.stats.tokens_reclaimed = self.stats.tokens_reclaimed.wrapping_add(1);
            }
            return true;
        }

        // Normal token: batch-free (flush at 16).
        free_buf[*free_len & 15] = tok;
        *free_len += 1;
        self.stats.tokens_reclaimed = self.stats.tokens_reclaimed.wrapping_add(1);
        if *free_len >= free_buf.len() {
            cfg.token_pool.free_batch_fenced(hal, free_buf);
            *free_len = 0;
        }
        true
    }

    #[inline(never)]
    fn kick_txdone<H: DmaRingOps>(&mut self, hal: &H, cfg: &Ec3lConfig) {
        if let Some(reg_base) = crate::resolve_hif_reg(cfg.hif_base, cfg.txdone_reg_off) {
            let last_idx = self.txdone_idx.wrapping_sub(1) & TXDONE_RING_MASK;
            hal.ring_write_cidx(reg_base, last_idx);
            self.stats.kicks = self.stats.kicks.wrapping_add(1);
        }
    }

    /// Forward a TXDONE buffer (host SW token or non-6/24 event) to band 0 `txq[0]` (`npu_rx0`)
    /// and swap a fresh RX BufID into `txdone_ids_base[idx]` (`ClankerNPU:1880-1913`).
    ///
    /// Returns `Some(new_bid)` if enqueued; on `txq[0]` full or `rx_bufid_pool` empty, leaves
    /// `txdone_ids_base[idx]` and `old_bid` untouched and returns `None` so caller can retry.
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
            let _g = hal.lock(hw_mutex_id::EAGLE_TXQ);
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
            // Keep `old_bid` in `txdone_ids_base[idx]` and return the unused `new_bid`.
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
    fn process_txdone_entry<H: MmioOps + CacheOps + CycleCounter + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        idx: u32,
        desc: u32,
        word1: u32,
        npu_limit: u16,
        free_buf: &mut [u16; 16],
        free_len: &mut usize,
    ) -> Option<u16> {
        let old_bid = if cfg.txdone_ids_base != 0 {
            hal.read16(cfg.txdone_ids_base.wrapping_add(idx << 1))
        } else {
            0xFFFF
        };
        let old_bid_valid = (old_bid as u32) < crate::bufid::RX_BUFID_COUNT;
        let report_uncached = if old_bid_valid && cfg.rx_pkt_buf_base != 0 {
            crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, old_bid as u32)
                .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM)
        } else {
            let raw = hal.read32(desc);
            if raw == 0 || raw == 0xFFFF_FFFF {
                self.stats.bus_faults = self.stats.bus_faults.wrapping_add(1);
                return None;
            }
            if !crate::gate::gate_dma_range_ok(raw, 12 + EAGLE_TXDONE_REPORT_MAX, 4) {
                self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                return None;
            }
            crate::to_uncached_addr(raw)
        };

        let hdr = hal.read32(report_uncached);
        if hdr == 0xFFFF_FFFF {
            // PCIe/DRAM bus fault on report header: do not silently advance `txdone_idx`
            // or drop tokens; defer-retry on next poll and record fault.
            self.stats.bus_faults = self.stats.bus_faults.wrapping_add(1);
            return None;
        }

        let hdr_type = (hdr >> 27) & 0x1F;
        let raw_len = hdr & 0xFFFF;
        let tok_count = (hdr >> 16) & 0x3FF;

        if hdr_type == TXDONE_HDR_TYPE_6 || hdr_type == TXDONE_HDR_TYPE_24 {
            // Strict `tok_count == 0` skip (100% aligned with
            // `ClankerNPU/npu_wifi_eagle_dp.c:1848`): 0 payload reads, 0 frees.
            if tok_count > 0 && raw_len >= 12 {
                // `EAGLE_TXDONE_REPORT_MAX` (1844) is the post-12B-header payload cap
                // (`ClankerNPU/npu_wifi_eagle_dp.c:550, 1838-1842`).
                let payload_len = raw_len.wrapping_sub(12).min(EAGLE_TXDONE_REPORT_MAX);
                let word_count = payload_len >> 2;
                let check_host_fwd = old_bid_valid && cfg.txdone_ids_base != 0;
                let meta = TxdoneReportMeta {
                    idx,
                    report_uncached,
                    word_count,
                    tok_count,
                    old_bid,
                    pkt_len: ((word1 >> 16) & 0x3FFF) as u16,
                    npu_limit,
                };
                return self.process_txdone_report(
                    hal,
                    cfg,
                    &meta,
                    check_host_fwd,
                    free_buf,
                    free_len,
                );
            }
            Some(old_bid)
        } else if old_bid_valid && cfg.txdone_ids_base != 0 {
            let pkt_len = ((word1 >> 16) & 0x3FFF) as u16;
            self.forward_txdone_to_host(hal, cfg, idx, old_bid, pkt_len)
        } else {
            Some(old_bid)
        }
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
        if cfg.txdone_desc_base == 0 || budget == 0 {
            return 0;
        }

        let npu_limit = if cfg.npu_token_limit == 0 || (cfg.npu_token_limit as u32) > TX_TOKEN_COUNT
        {
            TX_TOKEN_COUNT as u16
        } else {
            cfg.npu_token_limit
        };

        let mut free_buf = [0u16; 16];
        let mut free_len = 0usize;
        let mut reports = 0u32;
        let mut pending_kick = 0u32;

        while reports < budget {
            let idx = self.txdone_idx & TXDONE_RING_MASK;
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
                &mut free_buf,
                &mut free_len,
            ) else {
                break;
            };

            // Rearm TXDONE descriptor (reuse `cur_bid` without re-reading `txdone_ids_base`).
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
            self.txdone_idx = idx.wrapping_add(1) & TXDONE_RING_MASK;
            reports += 1;
            pending_kick += 1;
            self.stats.txdone_reports = self.stats.txdone_reports.wrapping_add(1);

            if pending_kick >= EC3L_KICK_BATCH {
                self.kick_txdone(hal, cfg);
                pending_kick = 0;
            }
        }

        if let Some(rem) = free_buf.get(..free_len) {
            if !rem.is_empty() {
                cfg.token_pool.free_batch_fenced(hal, rem);
            }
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
        if !hal.dma_copy(0, txd_src_phys, stage_txd_dst, EAGLE_TXD_BYTES) {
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
                if !crate::gate::gate_dma_range_ok(pkt_phys, len, 1)
                    || !crate::gate::gate_dma_range_ok(stage_txd_dst, EAGLE_TXD_BYTES, 4)
                    || !crate::gate::gate_dma_range_ok(txd_src_phys, EAGLE_TXD_BYTES, 4)
                {
                    self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                    return Some((false, 0xFFFF, 0));
                }
                Self::copy_host_txd(hal, src.wrapping_add(16), stage_txd_dst);
            }
            return Some((true, TX_TOKEN_HOST_SW, pkt_phys));
        }

        if len == 0 || len > EAGLE_TX_BUF_BYTES {
            return Some((false, 0xFFFF, 0));
        }
        let txd_src_phys = crate::to_dma_phys_addr(src.wrapping_add(16));
        if !crate::gate::gate_dma_range_ok(pkt_phys, len, 1)
            || !crate::gate::gate_dma_range_ok(stage_txd_dst, EAGLE_TXD_BYTES, 4)
            || !crate::gate::gate_dma_range_ok(txd_src_phys, EAGLE_TXD_BYTES, 4)
        {
            self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
            return Some((false, 0xFFFF, 0));
        }
        if cfg.tx_pkt_buf_base == 0 {
            return None;
        }
        let mut tok_arr = [0u16; 1];
        if cfg.token_pool.alloc_batch_fenced(hal, &mut tok_arr) == 0 {
            return None;
        }
        let t = tok_arr[0];
        let npu_buf = crate::to_dma_phys_addr(
            cfg.tx_pkt_buf_base.wrapping_add((t as u32) << EAGLE_PKT_BUF_SHIFT),
        );
        if !crate::gate::gate_pkt_buf_range_ok(npu_buf, len, 1) {
            cfg.token_pool.free_batch_fenced(hal, &[t]);
            self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
            return Some((false, 0xFFFF, 0));
        }
        if !hal.dma_copy(0, pkt_phys, npu_buf, len) {
            cfg.token_pool.free_batch_fenced(hal, &[t]);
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
                || !crate::gate::gate_dma_range_ok(dst_buf, dma_len, 1)
            {
                self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
                return false;
            }
            if !hal.dma_copy(3, buf_phys, dst_buf, dma_len) {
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
                    || !crate::gate::gate_dma_range_ok(dst_buf, seg_len, 1)
                {
                    self.stats.dma_addr_rejects = self.stats.dma_addr_rejects.wrapping_add(1);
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
                if !hal.dma_copy(3, src_phys, dst_buf, seg_len) {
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
        let mut ids = [0u16; 16];
        let mut n_ids = 0usize;
        let mut left = 16u32;
        let mut total = 0u32;

        while left > 0 {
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
                if !submitted && band == 0 {
                    // `txq[0]` carries forwarded host-SW TXDONE completions:
                    // never drop or free `buf_id` when HostAdaptor OUT is momentarily full;
                    // retain entry and retry on the next poll to prevent mt7996 token stall.
                    break;
                }
                if n_ids < ids.len() {
                    ids[n_ids] = buf_id as u16;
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
        if let Some(slice) = ids.get(..n_ids) {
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

        let mut ids = [0u16; MSEG_MAX_SEGS as usize];
        let mut n_valid_ids = 0usize;
        let mut idx = start_idx;
        let mut i = 0usize;
        while i < segs {
            let e = mseg.wrapping_add((idx << 3).wrapping_add(idx << 2));
            let buf_id = hal.read32(e);
            if buf_id < crate::bufid::RX_BUFID_COUNT {
                if let Some(slot) = ids.get_mut(n_valid_ids) {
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

        if let Some(id_slice) = ids.get(..n_valid_ids) {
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
        if !self.hostadpt_out_ready {
            return 0;
        }
        let mut total = self.drain_out_txq_band(hal, cfg, 0);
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
    }

    impl MockHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(0),
                dma_copy_ok: Cell::new(true),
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
            let b0 = self.read8(addr) as u32;
            let b1 = self.read8(addr.wrapping_add(1)) as u32;
            let b2 = self.read8(addr.wrapping_add(2)) as u32;
            let b3 = self.read8(addr.wrapping_add(3)) as u32;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        }
        fn write32(&self, addr: u32, val: u32) {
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
        hal.write32(regs::hostadpt_in_max_cnt(0), HOST_OUT_RING_SIZE + 1);
        ec3l.try_init_hostadpt(&hal);
        assert_eq!(ec3l.in_ring_size[0], 0);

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

        // 3. P1-1: mixed report (1 NPU token + 1 host-SW token) while txq[0] is full:
        //    must defer_retry without freeing NPU token or advancing txdone_idx;
        //    once txq[0] has room, retry frees NPU token exactly once and forwards host token.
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
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 0);
        assert_eq!(ec3l.txdone_idx, idx); // did NOT advance
        assert_eq!(tx_pool.available(&hal), avail_before_mixed); // NPU token NOT freed yet

        // Free txq[0] slot 0 and retry: succeeds, forwards host report, frees popped[1] once.
        hal.write32(cfg.txq_base[0] + 8, 0);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(ec3l.txdone_idx, idx + 1);
        assert_eq!(tx_pool.available(&hal), avail_before_mixed + 1);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 1);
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
        let jumbo_tok = tx_pool.alloc_jumbo(&hal).unwrap();
        assert!(TxTokenPool::is_jumbo_pair_head(jumbo_tok));

        let rx_pool = RxBufIdPool::new(0x61_0000, 32);
        rx_pool.init(&hal, 24);

        let cfg = Ec3lConfig {
            hif_base: hif,
            txdone_reg_off: 0x0100,
            txdone_desc_base: 0x62_0000,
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

        // 2. tok_count == 4 with TX_TOKEN_TERM odd-slot padding + jumbo even token + 0xFFFF_FFFF word skipped (`continue`).
        let idx1 = ec3l.txdone_idx;
        let rep1 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 2)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base + (idx1 << 1), 2);
        hal.write32(cfg.txdone_desc_base + (idx1 << 4) + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep1, (TXDONE_HDR_TYPE_6 << 27) | (4u32 << 16) | 36);
        hal.write32(rep1 + 12, (popped[0] as u32) | ((TX_TOKEN_TERM as u32) << 15));
        hal.write32(rep1 + 16, 0x8000_0000); // metadata word skipped
        hal.write32(rep1 + 20, (jumbo_tok as u32) | ((popped[1] as u32) << 15));
        hal.write32(rep1 + 24, 0xFFFF_FFFF); // skipped via `continue` (C `npu_wifi_eagle_dp.c:1855`)
        hal.write32(rep1 + 28, (popped[2] as u32) | ((TX_TOKEN_TERM as u32) << 15));
        let jumbo_before = tx_pool.jumbo_available(&hal);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(tx_pool.available(&hal), avail0 + 3);
        assert_eq!(tx_pool.jumbo_available(&hal), jumbo_before + 1);

        // 3. Large mixed report (tok_count = 35 > 16) hits cold two-pass path with defer-retry.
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
        // Block txq[0] -> must defer with 0 NPU tokens freed
        hal.write32(cfg.txq_base[0] + 8, 0x0001_0000);
        let avail_before_large = tx_pool.available(&hal);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 0);
        assert_eq!(ec3l.txdone_idx, idx2);
        assert_eq!(tx_pool.available(&hal), avail_before_large);
        // Unblock txq[0] -> succeeds, forwards once, frees all 34 NPU tokens
        hal.write32(cfg.txq_base[0] + 8, 0);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 1), 1);
        assert_eq!(ec3l.txdone_idx, idx2 + 1);
        assert_eq!(tx_pool.available(&hal), avail_before_large + 34);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 1);

        // 4. P1-1 regression: under Linux 7.4 `WaitTokenIdSize(8192)` (`npu_token_limit = 8192 < TX_JUMBO_FIRST`),
        //    jumbo pair-head token `13056` MUST still be reclaimed via `free_jumbo` and NEVER misclassified
        //    as host-SW or spuriously forwarded to `txq[0]`.
        let mut cfg_8k = cfg;
        cfg_8k.npu_token_limit = 8192;
        let jumbo2 = tx_pool.alloc_jumbo(&hal).unwrap();
        let jumbo_before_8k = tx_pool.jumbo_available(&hal);
        let host_sw_before_8k = ec3l.stats.host_sw_tokens;
        let fwd_before_8k = ec3l.stats.txdone_host_forwarded;
        let idx3 = ec3l.txdone_idx;
        let rep3 = crate::eagle_buf_uncached(cfg_8k.rx_pkt_buf_base, 4)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg_8k.txdone_ids_base + (idx3 << 1), 4);
        hal.write32(cfg_8k.txdone_desc_base + (idx3 << 4) + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep3, (TXDONE_HDR_TYPE_24 << 27) | (1u32 << 16) | 16);
        hal.write32(rep3 + 12, (jumbo2 as u32) | ((TX_TOKEN_TERM as u32) << 15));
        assert_eq!(ec3l.poll_txdone(&hal, &cfg_8k, 1), 1);
        assert_eq!(tx_pool.jumbo_available(&hal), jumbo_before_8k + 1);
        assert_eq!(ec3l.stats.host_sw_tokens, host_sw_before_8k);
        assert_eq!(ec3l.stats.txdone_host_forwarded, fwd_before_8k);
    }

    #[test]
    fn test_hart3_wave5_hdr_ffff_defer_retry_and_dma_whitelist() {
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

        // 1. `hdr == 0xFFFF_FFFF` must defer-retry (no txdone_idx advance, bus_faults += 1).
        let rep0 = crate::eagle_buf_uncached(cfg.rx_pkt_buf_base, 1)
            .wrapping_add(crate::hart2_etxf::EAGLE_PKT_HEADROOM);
        hal.write16(cfg.txdone_ids_base, 1);
        hal.write32(cfg.txdone_desc_base + 4, (1u32 << 31) | (64u32 << 16));
        hal.write32(rep0, 0xFFFF_FFFF);
        assert_eq!(ec3l.poll_txdone(&hal, &cfg, 4), 0);
        assert_eq!(ec3l.txdone_idx, 0);
        assert_eq!(ec3l.stats.bus_faults, 1);
        assert_eq!(hal.read32(cfg.txdone_desc_base + 4) & (1 << 31), 1 << 31);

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
        let bad_addrs = [0u32, 0x1F00_0000, 0x8401_0000, 0x841C_0000, 0xBFFF_FF00];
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

        // 3. `host_ring_submit` rejects invalid `dst_buf` (NPU private DRAM / FT_CMD_WIN / MMIO),
        //    while accepting 2B-aligned payload addresses (`align = 1`, e.g. `NET_IP_ALIGN`).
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
}
