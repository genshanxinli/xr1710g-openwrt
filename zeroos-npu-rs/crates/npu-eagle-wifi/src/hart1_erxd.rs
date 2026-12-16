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

use npu_hal_iface::{hw_mutex_id, CacheOps, DmaRingOps, HifMmioBase, HwMutexOps, MmioOps};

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

/// 24 B RXD bit definitions.
pub const RXD1_MSEG_BIT: u32 = 1 << 31;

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
    /// Shared single-seg `txq` base (`+0 head`, `+4 tail`, `+8 entries[512 × 12 B]`).
    pub txq_base: u32,
    /// Shared multi-seg `mseg` base (`+0 head`, `+4 tail`, `+8 entries[128 × 12 B]`).
    pub mseg_base: u32,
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
}

/// Hart1 `ERXD` runtime state.
#[derive(Copy, Clone, Debug)]
pub struct ErxdState {
    pub ind_idx: u32,
    pub expected_gen: u8,
    pub stats: ErxdStats,
}

impl ErxdState {
    /// Matches C `eagle_rxdmad_gen = 0` initial generation.
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            ind_idx: 0,
            expected_gen: 0,
            stats: ErxdStats {
                ind_cmds: 0,
                rxds_processed: 0,
                single_seg_enqueued: 0,
                multi_seg_enqueued: 0,
                txq_full_drops: 0,
                ack_sn_writes: 0,
                kicks: 0,
            },
        }
    }

    #[inline(always)]
    fn push_txq<H: MmioOps + HwMutexOps>(
        &mut self,
        hal: &H,
        txq_base: u32,
        buf_addr: u32,
        len_bufid: u32,
        meta: u32,
    ) -> bool {
        if txq_base == 0 {
            return false;
        }
        let _g = hal.lock(hw_mutex_id::EAGLE_TXQ);
        let head = hal.read32(txq_base) & TXQ_RING_MASK;
        let tail = hal.read32(txq_base.wrapping_add(4)) & TXQ_RING_MASK;
        let next_tail = tail.wrapping_add(1) & TXQ_RING_MASK;
        if next_tail == head {
            self.stats.txq_full_drops = self.stats.txq_full_drops.wrapping_add(1);
            return false;
        }
        // tail * 12 = (tail << 3) + (tail << 2), zero multiply!
        let off = (tail << 3).wrapping_add(tail << 2);
        let e = txq_base.wrapping_add(8).wrapping_add(off);
        hal.write32(e, buf_addr);
        hal.write32(e.wrapping_add(4), len_bufid);
        hal.write32(e.wrapping_add(8), meta);
        hal.write32(txq_base.wrapping_add(4), next_tail);
        self.stats.single_seg_enqueued = self.stats.single_seg_enqueued.wrapping_add(1);
        true
    }

    #[inline(always)]
    fn push_mseg<H: MmioOps + HwMutexOps>(
        &mut self,
        hal: &H,
        mseg_base: u32,
        buf_addr: u32,
        len_bufid: u32,
        seg_info: u32,
    ) -> bool {
        if mseg_base == 0 {
            return false;
        }
        let _g = hal.lock(hw_mutex_id::EAGLE_TXQ);
        let head = hal.read32(mseg_base) & MSEG_RING_MASK;
        let tail = hal.read32(mseg_base.wrapping_add(4)) & MSEG_RING_MASK;
        let next_tail = tail.wrapping_add(1) & MSEG_RING_MASK;
        if next_tail == head {
            self.stats.txq_full_drops = self.stats.txq_full_drops.wrapping_add(1);
            return false;
        }
        let off = (tail << 3).wrapping_add(tail << 2);
        let e = mseg_base.wrapping_add(8).wrapping_add(off);
        hal.write32(e, buf_addr);
        hal.write32(e.wrapping_add(4), len_bufid);
        hal.write32(e.wrapping_add(8), seg_info);
        hal.write32(mseg_base.wrapping_add(4), next_tail);
        self.stats.multi_seg_enqueued = self.stats.multi_seg_enqueued.wrapping_add(1);
        true
    }

    /// Process one 128 B MSDU page chain (up to 5 × 24 B RXDs per page, bounded to `MSEG_MAX_SEGS`).
    ///
    /// Matches C RRO v3 semantics:
    /// - Page is valid/ready when `(owner & MSDU_PG_OWNER_BIT) == 0` (HW clears bit 31).
    /// - `elem_rxd_count` comes from `addr_elem.edata[14:4]` (clamped to `MSDU_PG_MAX_RXD = 5`
    ///   per page, decrementing across chained pages).
    /// - 24 B RXD: `+0` `buf_addr`, `+4` `rxd1` (`len = (rxd1 >> 16) & 0x3FFF`, bit 31 = multi-seg),
    ///   `+16` `rxd4` (`buf_id = rxd4 & 0xFFFF`).
    #[inline(always)]
    fn process_msdu_page<H: MmioOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        mut page_addr: u32,
        mut remaining_rxds: u32,
        meta: u32,
    ) -> u32 {
        let mut delivered = 0u32;
        let mut hops = 0u8;
        while page_addr != 0 && remaining_rxds > 0 && hops < MSEG_MAX_SEGS {
            let owner = hal.read32(page_addr.wrapping_add(MSDU_PG_OWNER_OFF));
            // HW clears bit 31 when DMA is complete; bit 31 == 1 means still owned by HW.
            if (owner & MSDU_PG_OWNER_BIT) != 0 {
                break;
            }
            let page_count = remaining_rxds.min(MSDU_PG_MAX_RXD);
            let mut i = 0u32;
            while i < page_count {
                // i * 24 = (i << 4) + (i << 3), zero multiply!
                let rxd_addr = page_addr.wrapping_add((i << 4).wrapping_add(i << 3));
                let buf_addr = hal.read32(rxd_addr);
                let rxd1 = hal.read32(rxd_addr.wrapping_add(4));
                let rxd4 = hal.read32(rxd_addr.wrapping_add(16));
                let pkt_len = (rxd1 >> 16) & 0x3FFF;
                let is_mseg = (rxd1 & RXD1_MSEG_BIT) != 0;
                let buf_id = rxd4 & 0xFFFF;
                let len_bufid = (pkt_len << 16) | buf_id;
                if buf_addr != 0 {
                    if !is_mseg {
                        self.push_txq(hal, cfg.txq_base, buf_addr, len_bufid, meta);
                    } else {
                        self.push_mseg(hal, cfg.mseg_base, buf_addr, len_bufid, meta);
                    }
                    delivered += 1;
                    self.stats.rxds_processed = self.stats.rxds_processed.wrapping_add(1);
                }
                i += 1;
            }
            remaining_rxds = remaining_rxds.saturating_sub(page_count);
            // Return page ownership bit 31 back to HW.
            hal.write32(
                page_addr.wrapping_add(MSDU_PG_OWNER_OFF),
                owner | MSDU_PG_OWNER_BIT,
            );
            page_addr = hal.read32(page_addr.wrapping_add(MSDU_PG_NEXT_OFF));
            hops += 1;
        }
        delivered
    }

    /// S0 hot path: poll up to `budget` RRO v3 `ind_cmd` entries, walk 8 B `addr_elem` slots
    /// and 128 B MSDU pages, enqueue to `txq`/`mseg`, update `ack_sn` every 4 + tail, and kick
    /// every 16 + tail.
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

        while processed < budget {
            let entry_addr = cfg.ind_cmd_ring_base.wrapping_add(self.ind_idx << 3);
            let data0 = hal.read32(entry_addr);
            let data1 = hal.read32(entry_addr.wrapping_add(4));
            let gen = ((data1 >> 29) & 0x07) as u8;
            if gen != self.expected_gen {
                break;
            }
            hal.rmb();

            // Exact C `ind_cmd` bitfield layout:
            // data0[11:0]  = seq_id (session_id = seq_id & 0x3FF)
            // data0[27:16] = start_seq
            // data0[31:28] = ind_reason
            // data1[12:0]  = ind_count
            let seq_id = data0 & 0x0FFF;
            let session_id = seq_id & RRO_SESSION_MASK;
            let start_seq = (data0 >> 16) & 0x0FFF;
            let ind_reason = (data0 >> 28) & 0x0F;
            let ind_count = data1 & 0x1FFF;
            let walk_count = ind_count.min(64);
            let meta = (ind_reason << 16) | seq_id;

            // Look up session's 8 B `addr_elem` ring base and window mask (power-of-2 mask).
            let sess_addr = cfg.session_tbl_base.wrapping_add(session_id << 3);
            let elem_base = hal.read32(sess_addr);
            let win_mask = hal.read32(sess_addr.wrapping_add(4));

            if elem_base != 0 {
                let mut k = 0u32;
                while k < walk_count {
                    let seq_slot = start_seq.wrapping_add(k) & win_mask;
                    // 8 B addr_elem: +0 page_addr, +4 edata (rxd_count = (edata >> 4) & 0x7FF)
                    let elem_addr = elem_base.wrapping_add(seq_slot << 3);
                    let page_addr = hal.read32(elem_addr);
                    let edata = hal.read32(elem_addr.wrapping_add(4));
                    let rxd_count = (edata >> 4) & 0x07FF;
                    if page_addr != 0 && rxd_count > 0 {
                        self.process_msdu_page(hal, cfg, page_addr, rxd_count, meta);
                        hal.write32(elem_addr, 0);
                        hal.write32(elem_addr.wrapping_add(4), 0);
                    }
                    k += 1;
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
                if let Some(ack_reg) = cfg.hif_base.offset(cfg.ack_sn_off) {
                    hal.wmb();
                    hal.write32(ack_reg, last_ack_word);
                    self.stats.ack_sn_writes = self.stats.ack_sn_writes.wrapping_add(1);
                }
                pending_ack = 0;
            }

            if pending_kick >= ERXD_KICK_BATCH {
                if let Some(kick_reg) = cfg.hif_base.offset(cfg.ind_cmd_kick_off) {
                    // Exact C `npu_wifi_eagle_dp.c:1275-1276`: write last-processed slot
                    // (`next ? next - 1 : EAGLE_RX_RING_MAX_IDX`).
                    let last_idx = if self.ind_idx == 0 {
                        IND_CMD_RING_SIZE - 1
                    } else {
                        self.ind_idx - 1
                    };
                    hal.ring_kick_reg(kick_reg, last_idx);
                    self.stats.kicks = self.stats.kicks.wrapping_add(1);
                }
                pending_kick = 0;
            }
        }

        // Flush tail ack_sn and doorbell kick.
        if pending_ack > 0 {
            if let Some(ack_reg) = cfg.hif_base.offset(cfg.ack_sn_off) {
                hal.wmb();
                hal.write32(ack_reg, last_ack_word);
                self.stats.ack_sn_writes = self.stats.ack_sn_writes.wrapping_add(1);
            }
        }
        if pending_kick > 0 {
            if let Some(kick_reg) = cfg.hif_base.offset(cfg.ind_cmd_kick_off) {
                let last_idx = if self.ind_idx == 0 {
                    IND_CMD_RING_SIZE - 1
                } else {
                    self.ind_idx - 1
                };
                hal.ring_kick_reg(kick_reg, last_idx);
                self.stats.kicks = self.stats.kicks.wrapping_add(1);
            }
        }

        processed
    }

    /// Cold helper for real MT7996E RRO v3 `ind_cmd` processing (`ClankerNPU/npu_wifi_eagle_dp.c:1165-1281`).
    /// Kept `#[inline(never)]` so `.text.hot` stays well under the 8 KiB I-Cache budget.
    #[inline(never)]
    fn process_rro_v3_cmd<H: MmioOps + HwMutexOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        addr_elem_bases: &[u32; 128],
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        seq_id: u32,
        start_seq: u32,
        ind_reason: u32,
        ind_count: u32,
    ) {
        let meta = (ind_reason << 16) | seq_id;
        let walk_count = ind_count.min(64);
        let mut i = 0u32;
        while i < walk_count {
            let seq_num = start_seq.wrapping_add(i) & 0x0FFF;
            let elem = if seq_id == RRO_SESSION_COUNT {
                if cfg.session_tbl_base == 0 {
                    0
                } else {
                    cfg.session_tbl_base.wrapping_add((seq_num & 0x03FF) << 3)
                }
            } else if seq_id < RRO_SESSION_COUNT {
                let grp = (seq_id >> 3) as usize;
                let base = addr_elem_bases[grp];
                if base == 0 {
                    0
                } else {
                    let idx = ((seq_id & 7) << 10) | (seq_num & 0x03FF);
                    base.wrapping_add(idx << 3)
                }
            } else {
                0
            };

            if elem != 0 {
                let edata = hal.read32(elem.wrapping_add(4));
                if (edata >> 24) == (seq_num >> 10) {
                    let rxd_count = (edata >> 4) & 0x07FF;
                    let page_phys = hal.read32(elem);
                    if page_phys != 0 && rxd_count > 0 {
                        let mut cur_phys = page_phys;
                        let mut rem = rxd_count;
                        let mut hops = 0u8;
                        while cur_phys != 0 && rem > 0 && hops < MSEG_MAX_SEGS {
                            let page = if cur_phys >= 0x8000_0000 {
                                (cur_phys & 0x3FFF_FFFF) | 0x4000_0000
                            } else {
                                cur_phys
                            };
                            let page_cnt = rem.min(MSDU_PG_MAX_RXD);
                            let mut j = 0u32;
                            while j < page_cnt {
                                let rxd_addr = page.wrapping_add((j << 4).wrapping_add(j << 3));
                                let buf_addr = hal.read32(rxd_addr);
                                let rxd1 = hal.read32(rxd_addr.wrapping_add(4));
                                let rxd4 = hal.read32(rxd_addr.wrapping_add(16));
                                let pkt_len = (rxd1 >> 16) & 0x3FFF;
                                let is_mseg = (rxd1 & RXD1_MSEG_BIT) != 0;
                                let buf_id = rxd4 & 0xFFFF;
                                let len_bufid = (pkt_len << 16) | buf_id;
                                if buf_addr != 0 {
                                    if !is_mseg {
                                        self.push_txq(hal, cfg.txq_base, buf_addr, len_bufid, meta);
                                    } else {
                                        self.push_mseg(hal, cfg.mseg_base, buf_addr, len_bufid, meta);
                                    }
                                    self.stats.rxds_processed =
                                        self.stats.rxds_processed.wrapping_add(1);
                                }
                                j += 1;
                            }
                            let next_phys = if rem > page_cnt {
                                hal.read32(page.wrapping_add(MSDU_PG_NEXT_OFF))
                            } else {
                                0
                            };
                            if msdu_pg_pool.pages_base != 0 {
                                let delta = (cur_phys.wrapping_sub(msdu_pg_pool.pages_base))
                                    & 0x3FFF_FFFF;
                                let pg_id = (delta >> 7) as u16;
                                let _ = msdu_pg_pool.free_one(hal, pg_id);
                            }
                            rem = rem.saturating_sub(page_cnt);
                            cur_phys = next_phys;
                            hops += 1;
                        }
                    }
                    hal.write8(elem.wrapping_add(7), 0xFF);
                } else {
                    hal.write8(elem.wrapping_add(7), 0xFF);
                }
            }
            i += 1;
        }
    }

    /// Real MT7996E RRO v3 `ind_cmd` polling path (used by `npu-firmware` Hart 1).
    #[inline(always)]
    pub fn poll_batch_rro_v3<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &ErxdConfig,
        addr_elem_bases: &[u32; 128],
        msdu_pg_pool: &crate::bufid::MsduPgPool,
        budget: u32,
    ) -> u32 {
        let mut processed = 0u32;
        let mut pending_ack = 0u32;
        let mut pending_kick = 0u32;
        let mut last_ack_word = 0u32;

        while processed < budget {
            let entry_addr = cfg.ind_cmd_ring_base.wrapping_add(self.ind_idx << 3);
            let data0 = hal.read32(entry_addr);
            let data1 = hal.read32(entry_addr.wrapping_add(4));
            let gen = ((data1 >> 29) & 0x07) as u8;
            if gen != self.expected_gen {
                break;
            }
            hal.rmb();

            let seq_id = data0 & 0x0FFF;
            let start_seq = (data0 >> 16) & 0x0FFF;
            let ind_reason = (data0 >> 28) & 0x0F;
            let ind_count = data1 & 0x1FFF;

            if ind_count > 0 {
                self.process_rro_v3_cmd(
                    hal,
                    cfg,
                    addr_elem_bases,
                    msdu_pg_pool,
                    seq_id,
                    start_seq,
                    ind_reason,
                    ind_count,
                );
            }

            let last_seq = start_seq.wrapping_add(ind_count.saturating_sub(1)) & 0x0FFF;
            last_ack_word = (last_seq << 16) | seq_id;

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
                if let Some(ack_reg) = cfg.hif_base.offset(cfg.ack_sn_off) {
                    hal.wmb();
                    hal.write32(ack_reg, last_ack_word);
                    self.stats.ack_sn_writes = self.stats.ack_sn_writes.wrapping_add(1);
                }
                pending_ack = 0;
            }

            if pending_kick >= ERXD_KICK_BATCH {
                if let Some(kick_reg) = cfg.hif_base.offset(cfg.ind_cmd_kick_off) {
                    let last_idx = if self.ind_idx == 0 {
                        IND_CMD_RING_SIZE - 1
                    } else {
                        self.ind_idx - 1
                    };
                    hal.ring_kick_reg(kick_reg, last_idx);
                    self.stats.kicks = self.stats.kicks.wrapping_add(1);
                }
                pending_kick = 0;
            }
        }

        if pending_ack > 0 {
            if let Some(ack_reg) = cfg.hif_base.offset(cfg.ack_sn_off) {
                hal.wmb();
                hal.write32(ack_reg, last_ack_word);
                self.stats.ack_sn_writes = self.stats.ack_sn_writes.wrapping_add(1);
            }
        }
        if pending_kick > 0 {
            if let Some(kick_reg) = cfg.hif_base.offset(cfg.ind_cmd_kick_off) {
                let last_idx = if self.ind_idx == 0 {
                    IND_CMD_RING_SIZE - 1
                } else {
                    self.ind_idx - 1
                };
                hal.ring_kick_reg(kick_reg, last_idx);
                self.stats.kicks = self.stats.kicks.wrapping_add(1);
            }
        }

        processed
    }
}
