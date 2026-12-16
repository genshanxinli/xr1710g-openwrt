//! Hart3 `EC3L`: Host adaptor IN/OUT drain & TXDONE token completion/reclaim.
//!
//! Mirrors `ClankerNPU`: `npu_wifi_eagle_dp.c` (`eagle_ec3l_*`, `eagle_txdone_poll`).
//! - TXDONE ring: `512` entries (power-of-2 mask `0x1FF`), report address from
//!   `txdone_ids_base[idx]` (fallback to `desc + 0`), D-cache `0xFC2` 64 B line
//!   invalidation clamped to `EAGLE_TXDONE_REPORT_MAX = 1844`.
//! - Header types `6` and `24`:
//!   - `hdr = REG32(report_addr)`, `hdr_type = (hdr >> 27) & 0x1F`,
//!     `report_len = (hdr & 0xFFFF).min(1844)`, `tok_count = (hdr >> 16) & 0xFF`.
//!   - Token words start at `report_addr + 12`; words with `(w & 0xC000_0000) != 0` are
//!     skipped (metadata/status words).
//!   - Two 15-bit tokens packed per word: `tok0 = w & 0x7FFF`, `tok1 = (w >> 15) & 0x7FFF`.
//!   - `0x7FFF` terminator; `0x7FFE` or `tok >= npu_token_limit` host SW passthrough.
//!   - Jumbo tokens (`13,056..13,312`) return strictly to `token_pool.free_jumbo` (never
//!     normal `free_batch`).
//! - Host adaptor IN (`208 B` entries): checks owner bit 0 at `+0`, allocates NPU TX token,
//!   copies exact `EAGLE_TXD_BYTES = 76 B` (19 `u32` words, `+16..+92`) into staged TXD slot,
//!   enqueues to `host_staged`, and clears owner bit 0.
//! - Host adaptor OUT (`512 × 16 B`): drains `txq`/`mseg` entries into `host_out` ring.

use npu_hal_iface::{
    hw_mutex_id, CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexOps, MmioOps,
};
use npu_qos_aqm::StaQEngine;

use crate::bufid::{TxTokenPool, TX_TOKEN_COUNT, TX_TOKEN_HOST_SW, TX_TOKEN_TERM};
use crate::emlsr::EmlsrTable;
use crate::hart1_erxd::{MSEG_RING_MASK, TXQ_RING_MASK};
use crate::hart2_etxf::{EAGLE_TXD_SLOT_SHIFT, HOST_STAGED_RING_MASK};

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
pub const EC3L_KICK_BATCH: u32 = 16;

/// Host adaptor IN entry stride (`208 B`), ring mask (`256` entries), and exact C TXD copy
/// length (`npu_wifi.h:321`: `EAGLE_TXD_BYTES = 76` = 19 `u32` words).
pub const HOST_ADAPTOR_IN_STRIDE: u32 = 208;
pub const HOST_ADAPTOR_RING_MASK: u32 = 255;
pub const EAGLE_TXD_BYTES: u32 = 76;
pub const EAGLE_TXD_WORDS: u32 = EAGLE_TXD_BYTES / 4;

/// Host adaptor OUT ring (`512 × 16 B`).
pub const HOST_OUT_RING_SIZE: u32 = 512;
pub const HOST_OUT_RING_MASK: u32 = HOST_OUT_RING_SIZE - 1;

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
    /// DRAM base of TXDONE report address shadow table (`512 × u32`; `0` falls back to `desc+0`).
    pub txdone_ids_base: u32,
    /// Maximum NPU-owned token ID (`min(token_id_size, 0x3400 = 13_312)`).
    pub npu_token_limit: u16,
    /// DRAM base of 256 B-per-token TXD slot pool for host-in payload staging (`0` skips copy).
    pub txd_pool_base: u32,
    /// Compact 24 KiB STA-QLimit (`type 41`) base (`0` disables).
    pub sta_q41_base: u32,
    /// Type 28 token-to-WCID overlay base.
    pub buf_state_base: u32,
    /// Shared eMLSR lookup table.
    pub emlsr: EmlsrTable,
    /// TX token pool (`13,312` tokens + isolated jumbo stack).
    pub token_pool: TxTokenPool,
    /// Shared `txq` (Hart1 -> Hart3 OUT drain).
    pub txq_base: u32,
    /// Shared `mseg` (Hart1 -> Hart3 OUT drain).
    pub mseg_base: u32,
    /// Host adaptor IN ring (`+0 head`, `+4 tail`, `+8 entries[256 × 208 B]`).
    pub host_in_base: u32,
    /// Host adaptor OUT ring (`+0 head`, `+4 tail`, `+8 entries[512 × 16 B]`).
    pub host_out_base: u32,
    /// Host staged TX ring (Hart3 -> Hart2).
    pub host_staged_base: u32,
}

/// Cumulative counters for Hart3 `EC3L`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Ec3lStats {
    pub txdone_reports: u32,
    pub tokens_reclaimed: u32,
    pub host_sw_tokens: u32,
    pub jumbo_tokens: u32,
    pub host_in_drained: u32,
    pub out_txq_drained: u32,
    pub out_mseg_drained: u32,
    pub kicks: u32,
}

/// Runtime state for Hart3 `EC3L`.
#[derive(Copy, Clone, Debug)]
pub struct Ec3lState {
    pub txdone_idx: u32,
    pub stats: Ec3lStats,
}

impl Ec3lState {
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            txdone_idx: 0,
            stats: Ec3lStats {
                txdone_reports: 0,
                tokens_reclaimed: 0,
                host_sw_tokens: 0,
                jumbo_tokens: 0,
                host_in_drained: 0,
                out_txq_drained: 0,
                out_mseg_drained: 0,
                kicks: 0,
            },
        }
    }

    /// Process a single 15-bit token extracted from a TXDONE report.
    #[inline(always)]
    fn handle_token<H: MmioOps + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        tok: u16,
        npu_limit: u16,
        free_buf: &mut [u16; EC3L_TOKEN_FREE_BATCH],
        free_len: &mut usize,
    ) -> bool {
        if tok == TX_TOKEN_TERM {
            return false;
        }
        if tok == TX_TOKEN_HOST_SW || tok >= npu_limit {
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

        // Normal token: batch-free (flush at 32).
        free_buf[*free_len & (EC3L_TOKEN_FREE_BATCH - 1)] = tok;
        *free_len += 1;
        self.stats.tokens_reclaimed = self.stats.tokens_reclaimed.wrapping_add(1);
        if *free_len >= EC3L_TOKEN_FREE_BATCH {
            cfg.token_pool.free_batch(hal, free_buf);
            *free_len = 0;
        }
        true
    }

    /// S0 hot path: poll TXDONE ring, resolve report address from `txdone_ids_base` (fallback
    /// `desc+0`), invalidate report via Andes `0xFC2` (clamped to 1844 B), parse hdr type 6/24
    /// starting at `+12` (skipping `(w & 0xC000_0000) != 0`), extract two 15-bit tokens
    /// (`[14:0]` and `[29:15]`), update STA-Q/eMLSR, return jumbo tokens to jumbo stack &
    /// batch-free normal tokens, kick every 16 + tail.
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

        let mut free_buf = [0u16; EC3L_TOKEN_FREE_BATCH];
        let mut free_len = 0usize;
        let mut reports = 0u32;
        let mut pending_kick = 0u32;

        while reports < budget {
            let idx = self.txdone_idx & TXDONE_RING_MASK;
            let desc = cfg.txdone_desc_base.wrapping_add(idx << 4);
            let word1 = hal.read32(desc.wrapping_add(4));
            if (word1 & (1 << 31)) == 0 {
                break;
            }
            hal.rmb();

            let mut report_addr = if cfg.txdone_ids_base != 0 {
                hal.read32(cfg.txdone_ids_base.wrapping_add(idx << 2))
            } else {
                0
            };
            if report_addr == 0 {
                report_addr = hal.read32(desc);
            }

            if report_addr != 0 {
                let report_uncached = if report_addr >= 0x8000_0000 {
                    (report_addr & 0x3FFF_FFFF) | 0x4000_0000
                } else {
                    report_addr
                };
                // Read TXFREE header word at +0, clamp report_len to EAGLE_TXDONE_REPORT_MAX.
                let hdr = hal.read32(report_uncached);
                let hdr_type = (hdr >> 27) & 0x1F;
                let report_len = (hdr & 0xFFFF).min(EAGLE_TXDONE_REPORT_MAX);
                let tok_count = (hdr >> 16) & 0xFF;

                if report_len >= 12 {
                    // Mandatory Andes 0xFC2 D-Cache invalidation for DMA TXDONE buffer.
                    hal.dcache_inv_range(report_uncached, report_len);

                    if hdr_type == TXDONE_HDR_TYPE_6 || hdr_type == TXDONE_HDR_TYPE_24 {
                        let word_count = (report_len.wrapping_sub(12)) >> 2;
                        let mut w = 0u32;
                        let mut seen = 0u32;
                        while w < word_count {
                            if tok_count > 0 && seen >= tok_count {
                                break;
                            }
                            let packed =
                                hal.read32(report_uncached.wrapping_add(12).wrapping_add(w << 2));
                            // Skip non-token metadata/status words where bits [31:30] != 0.
                            if (packed & 0xC000_0000) != 0 {
                                w += 1;
                                continue;
                            }
                            let tok0 = (packed & 0x7FFF) as u16;
                            if !self.handle_token(
                                hal,
                                cfg,
                                tok0,
                                npu_limit,
                                &mut free_buf,
                                &mut free_len,
                            ) {
                                break;
                            }
                            seen += 1;
                            if tok_count > 0 && seen >= tok_count {
                                break;
                            }
                            let tok1 = ((packed >> 15) & 0x7FFF) as u16;
                            if !self.handle_token(
                                hal,
                                cfg,
                                tok1,
                                npu_limit,
                                &mut free_buf,
                                &mut free_len,
                            ) {
                                break;
                            }
                            seen += 1;
                            w += 1;
                        }
                    }
                }
            }

            // Rearm TXDONE descriptor (clear DDONE bit 31; restore EAGLE_RX_DESC_CTRL on real descriptors).
            let rearm_ctrl = if (word1 & 0x7FFF_FFFF) == 0 {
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
                if let Some(reg_base) = cfg.hif_base.offset(cfg.txdone_reg_off) {
                    // Exact C `npu_wifi_eagle_dp.c:1926-1929`: write last-processed slot.
                    let last_idx = self.txdone_idx.wrapping_sub(1) & TXDONE_RING_MASK;
                    hal.ring_write_cidx(reg_base, last_idx);
                    self.stats.kicks = self.stats.kicks.wrapping_add(1);
                }
                pending_kick = 0;
            }
        }

        if let Some(rem) = free_buf.get(..free_len) {
            if !rem.is_empty() {
                cfg.token_pool.free_batch(hal, rem);
            }
        }
        if pending_kick > 0 {
            if let Some(reg_base) = cfg.hif_base.offset(cfg.txdone_reg_off) {
                let last_idx = self.txdone_idx.wrapping_sub(1) & TXDONE_RING_MASK;
                hal.ring_write_cidx(reg_base, last_idx);
                self.stats.kicks = self.stats.kicks.wrapping_add(1);
            }
        }

        reports
    }

    /// Drain host adaptor IN ring (`208 B` entries) into Hart2's `host_staged` ring.
    ///
    /// N1 Rust staging entry layout (`208 B` stride; `EAGLE_TXD_BYTES = 76 B` raw C TXD payload
    /// at `+0x10..+0x5C` matches `npu_wifi_eagle_dp.c:1715-1716`; note C `eagle_tx_stage` at
    /// `npu_wifi_eagle_dp.c:1525` encodes length in word 0 `[30:18]` and splits bands across
    /// `hostadpt_in_base[2]`, which will be wired in Wave 3 host-adaptor integration):
    /// - `+0x00`: `flags` (bit 0 = owner; `1` = ready for NPU, cleared to `0` on consume)
    /// - `+0x04`: `pkt_addr` (packet DMA address)
    /// - `+0x08`: `len_meta` (`[13:0]` len, `[16]` band, `[30:20]` wcid)
    /// - `+0x0C`: `w2_meta`
    /// - `+0x10..+0x5C`: `EAGLE_TXD_BYTES = 76 B` (19 `u32` words) TXD payload copied into
    ///   `txd_pool_base + (tok << 8)` for Hart2 `tx_ring_push_host_txd`
    pub fn drain_host_in<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
        budget: u32,
    ) -> u32 {
        if cfg.host_in_base == 0 || cfg.host_staged_base == 0 {
            return 0;
        }
        let mut head = hal.read32(cfg.host_in_base) & HOST_ADAPTOR_RING_MASK;
        let tail = hal.read32(cfg.host_in_base.wrapping_add(4)) & HOST_ADAPTOR_RING_MASK;
        if head == tail {
            return 0;
        }
        hal.rmb();

        let staged_head = hal.read32(cfg.host_staged_base) & HOST_STAGED_RING_MASK;
        let mut staged_tail = hal.read32(cfg.host_staged_base.wrapping_add(4)) & HOST_STAGED_RING_MASK;
        let mut drained = 0u32;

        while head != tail && drained < budget {
            let next_staged = staged_tail.wrapping_add(1) & HOST_STAGED_RING_MASK;
            if next_staged == staged_head {
                break;
            }
            // head * 208 = (head << 7) + (head << 6) + (head << 4), zero multiply!
            let in_off = (head << 7).wrapping_add(head << 6).wrapping_add(head << 4);
            let src = cfg.host_in_base.wrapping_add(8).wrapping_add(in_off);
            let flags = hal.read32(src);
            if (flags & 1) == 0 {
                break;
            }

            let mut tok_arr = [0u16; 1];
            if cfg.token_pool.alloc_batch(hal, &mut tok_arr) == 0 {
                break;
            }
            let tok = tok_arr[0];

            let pkt_addr = hal.read32(src.wrapping_add(4));
            let len_meta = hal.read32(src.wrapping_add(8));
            let pkt_len = len_meta & 0x3FFF;
            let band = (len_meta >> 16) & 1;
            let wcid = (len_meta >> 20) & 0x07FF;

            // Copy exact `EAGLE_TXD_BYTES = 76 B` (19 u32 words, +16..+92) into staged TXD slot.
            if cfg.txd_pool_base != 0 {
                let slot = cfg
                    .txd_pool_base
                    .wrapping_add((tok as u32) << EAGLE_TXD_SLOT_SHIFT);
                let mut off = 0u32;
                while off < EAGLE_TXD_BYTES {
                    let word = hal.read32(src.wrapping_add(16).wrapping_add(off));
                    hal.write32(slot.wrapping_add(off), word);
                    off += 4;
                }
            }

            let dst = cfg
                .host_staged_base
                .wrapping_add(8)
                .wrapping_add(staged_tail << 4);
            hal.write32(dst, pkt_addr);
            hal.write32(dst.wrapping_add(4), pkt_len);
            hal.write32(dst.wrapping_add(8), tok as u32);
            hal.write32(dst.wrapping_add(12), (band << 16) | wcid);

            // Clear owner bit 0 in host_in entry.
            hal.write32(src, flags & !1);

            staged_tail = next_staged;
            head = head.wrapping_add(1) & HOST_ADAPTOR_RING_MASK;
            drained += 1;
            self.stats.host_in_drained = self.stats.host_in_drained.wrapping_add(1);
        }

        if drained > 0 {
            hal.wmb();
            hal.write32(cfg.host_staged_base.wrapping_add(4), staged_tail);
            hal.write32(cfg.host_in_base, head);
        }
        drained
    }

    /// Helper: push one 3-word bridge entry into `host_out` (`512 × 16 B`).
    #[inline(always)]
    fn push_host_out<H: MmioOps>(
        hal: &H,
        host_out_base: u32,
        w0: u32,
        w1: u32,
        w2: u32,
        flags: u32,
    ) -> bool {
        if host_out_base == 0 {
            return true;
        }
        let head = hal.read32(host_out_base) & HOST_OUT_RING_MASK;
        let tail = hal.read32(host_out_base.wrapping_add(4)) & HOST_OUT_RING_MASK;
        let next_tail = tail.wrapping_add(1) & HOST_OUT_RING_MASK;
        if next_tail == head {
            return false;
        }
        let dst = host_out_base.wrapping_add(8).wrapping_add(tail << 4);
        hal.write32(dst, w0);
        hal.write32(dst.wrapping_add(4), w1);
        hal.write32(dst.wrapping_add(8), w2);
        hal.write32(dst.wrapping_add(12), flags);
        hal.write32(host_out_base.wrapping_add(4), next_tail);
        true
    }

    /// Drain Hart1's single-seg `txq` (batch 16) and multi-seg `mseg` into `host_out` ring.
    pub fn drain_out_queues<H: MmioOps + CacheOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &Ec3lConfig,
    ) -> u32 {
        let mut total = 0u32;

        if cfg.txq_base != 0 {
            let _g = hal.lock(hw_mutex_id::EAGLE_TXQ);
            let mut head = hal.read32(cfg.txq_base) & TXQ_RING_MASK;
            let tail = hal.read32(cfg.txq_base.wrapping_add(4)) & TXQ_RING_MASK;
            let mut n = 0u32;
            while head != tail && n < 16 {
                let off = (head << 3).wrapping_add(head << 2);
                let src = cfg.txq_base.wrapping_add(8).wrapping_add(off);
                let w0 = hal.read32(src);
                let w1 = hal.read32(src.wrapping_add(4));
                let w2 = hal.read32(src.wrapping_add(8));
                if !Self::push_host_out(hal, cfg.host_out_base, w0, w1, w2, 1) {
                    break;
                }
                head = head.wrapping_add(1) & TXQ_RING_MASK;
                n += 1;
            }
            if n > 0 {
                hal.wmb();
                hal.write32(cfg.txq_base, head);
                self.stats.out_txq_drained = self.stats.out_txq_drained.wrapping_add(n);
                total += n;
            }
        }

        if cfg.mseg_base != 0 {
            let _g = hal.lock(hw_mutex_id::EAGLE_TXQ);
            let mut head = hal.read32(cfg.mseg_base) & MSEG_RING_MASK;
            let tail = hal.read32(cfg.mseg_base.wrapping_add(4)) & MSEG_RING_MASK;
            let mut n = 0u32;
            while head != tail && n < 16 {
                let off = (head << 3).wrapping_add(head << 2);
                let src = cfg.mseg_base.wrapping_add(8).wrapping_add(off);
                let w0 = hal.read32(src);
                let w1 = hal.read32(src.wrapping_add(4));
                let w2 = hal.read32(src.wrapping_add(8));
                // Bit 0 = owner ready for host, bit 1 = multi-seg marker.
                if !Self::push_host_out(hal, cfg.host_out_base, w0, w1, w2, 3) {
                    break;
                }
                head = head.wrapping_add(1) & MSEG_RING_MASK;
                n += 1;
            }
            if n > 0 {
                hal.wmb();
                hal.write32(cfg.mseg_base, head);
                self.stats.out_mseg_drained = self.stats.out_mseg_drained.wrapping_add(n);
                total += n;
            }
        }

        total
    }
}
