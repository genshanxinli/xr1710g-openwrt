//! Hart4 `ERFL`: Eagle RX data ring & MSDU PG ring buffer refill.
//!
//! Mirrors `ClankerNPU`: `npu_wifi_eagle_dp.c` (`eagle_erfl_*`).
//! - RX data rings 0 & 1: reads `DIDX` at `pcie_base + 0x0C`, batch-allocates 32 RX BufIDs,
//!   writes `desc+0 = rx_buf_base + (bid << 11)` (no headroom offset),
//!   `desc+4 = EAGLE_RX_DESC_CTRL (0x0700_0100)`, `desc+8 = (bid << 16)`,
//!   `desc+12 = ((rx_gen[r] & 0x0F) << 28)`, increments 4-bit `rx_gen` on wrap at slot 0,
//!   and kicks every 128 + tail.
//! - MSDU PG rings 0/1/2 (`256` / `512` / `1024`, power-of-2 masks `0xFF` / `0x1FF` / `0x3FF`),
//!   writes `desc+0 = pg_addr`, `desc+4 = EAGLE_PG_DESC_CTRL (0x0080_0100)`,
//!   `desc+8 = (pg_id << 16)`, `desc+12 = ((pg_gen[r] & 0x0F) << 28)`, increments 4-bit
//!   `pg_gen` on wrap at slot 0, and kicks every 16 + tail.

use npu_hal_iface::{CacheOps, DmaRingOps, HifMmioBase, HwMutexOps, MmioOps};

use crate::bufid::{MsduPgPool, RxBufIdPool};
use crate::hart2_etxf::EAGLE_PKT_BUF_SHIFT;

/// MT7996 RX data descriptor control word (`npu_wifi_eagle_dp.c`).
pub const EAGLE_RX_DESC_CTRL: u32 = 0x0700_0100;

/// MT7996 MSDU PG descriptor control word (`npu_wifi_eagle_dp.c`).
pub const EAGLE_PG_DESC_CTRL: u32 = 0x0080_0100;

/// RX data ring refill batch and kick cadence.
pub const ERFL_BUFID_BATCH: usize = 32;
pub const ERFL_RX_KICK_BATCH: u32 = 128;

/// MSDU PG ring sizes (power of 2) and kick cadence.
pub const MSDU_PG_RING0_SIZE: u32 = 256;
pub const MSDU_PG_RING1_SIZE: u32 = 512;
pub const MSDU_PG_RING2_SIZE: u32 = 1_024;
pub const ERFL_PG_KICK_BATCH: u32 = 16;

const _: () = {
    assert!(MSDU_PG_RING0_SIZE.is_power_of_two());
    assert!(MSDU_PG_RING1_SIZE.is_power_of_two());
    assert!(MSDU_PG_RING2_SIZE.is_power_of_two());
};

/// Hardware configuration for Hart4 `ERFL`.
#[derive(Copy, Clone, Debug)]
pub struct ErflConfig {
    /// Validated PCIe HIF MMIO base for RX data rings & MSDU PG rings.
    pub hif_base: HifMmioBase,
    /// Offsets from `hif_base` to RX data ring 0 & 1 register blocks (`+0x08 CIDX`, `+0x0C DIDX`).
    pub rx_ring_reg_off: [u32; 2],
    /// DRAM bases of RX data descriptor rings 0 & 1 (`16 B` per descriptor).
    pub rx_ring_desc_base: [u32; 2],
    /// Power-of-2 masks (`size - 1`) for RX data rings 0 & 1 (e.g. `1023` or `2047`).
    pub rx_ring_mask: [u32; 2],
    /// Base address of RX packet buffer pool (`buf_addr = rx_buf_base + (bufid << 11)`).
    pub rx_buf_base: u32,
    /// Offsets from `hif_base` to MSDU PG ring 0/1/2 register blocks.
    pub pg_ring_reg_off: [u32; 3],
    /// DRAM bases of MSDU PG descriptor rings 0/1/2 (`16 B` per descriptor).
    pub pg_ring_desc_base: [u32; 3],
    /// RX BufID pool (`12,288` entries).
    pub rx_bufid_pool: RxBufIdPool,
    /// MSDU PG pool (`8,192` × `128 B` pages).
    pub msdu_pg_pool: MsduPgPool,
}

/// Cumulative counters for Hart4 `ERFL`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ErflStats {
    pub rx_refilled: u32,
    pub rx_kicks: u32,
    pub rx_gen_wraps: u32,
    pub pg_refilled: u32,
    pub pg_kicks: u32,
    pub pg_gen_wraps: u32,
    pub pool_empty: u32,
}

/// Runtime state for Hart4 `ERFL`.
#[derive(Copy, Clone, Debug)]
pub struct ErflState {
    pub rx_cidx: [u32; 2],
    pub rx_gen: [u8; 2],
    pub pg_cidx: [u32; 3],
    pub pg_gen: [u8; 3],
    pub pg_alloc_cursor: u32,
    pub stats: ErflStats,
}

impl ErflState {
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            rx_cidx: [0, 0],
            rx_gen: [1, 1],
            pg_cidx: [0, 0, 0],
            pg_gen: [1, 1, 1],
            pg_alloc_cursor: 0,
            stats: ErflStats {
                rx_refilled: 0,
                rx_kicks: 0,
                rx_gen_wraps: 0,
                pg_refilled: 0,
                pg_kicks: 0,
                pg_gen_wraps: 0,
                pool_empty: 0,
            },
        }
    }

    #[inline(always)]
    const fn pg_ring_mask(ring: usize) -> u32 {
        match ring {
            0 => MSDU_PG_RING0_SIZE - 1,
            1 => MSDU_PG_RING1_SIZE - 1,
            _ => MSDU_PG_RING2_SIZE - 1,
        }
    }

    /// S0 hot path: sweep RX data ring `ring & 1` up to hardware `DIDX`,
    /// batch-allocate 32 BufIDs, write exact C RX descriptor (`+0 = rx_buf_base + (bid << 11)`,
    /// `+4 = 0x0700_0100`, `+8 = bid << 16`, `+12 = (rx_gen & 0xF) << 28`),
    /// wrap 4-bit `rx_gen` at slot 0, and kick every 128 + tail.
    #[inline(always)]
    pub fn refill_rx_ring<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &ErflConfig,
        ring: u8,
        budget: u32,
    ) -> u32 {
        let r = (ring & 1) as usize;
        let desc_base = cfg.rx_ring_desc_base[r];
        let mask = cfg.rx_ring_mask[r];
        if desc_base == 0 || mask == 0 || budget == 0 {
            return 0;
        }
        let reg_base = match cfg.hif_base.offset(cfg.rx_ring_reg_off[r]) {
            Some(a) => a,
            None => return 0,
        };

        let size = mask.wrapping_add(1);
        let didx = hal.ring_read_didx(reg_base) & 0xFFFF;
        if didx >= size {
            return 0;
        }
        let mut cidx = self.rx_cidx[r];
        if cidx >= size {
            cidx = 0;
        }
        let mut avail = if didx >= cidx {
            didx - cidx
        } else {
            size - cidx + didx
        };
        if avail > budget {
            avail = budget;
        }
        if avail == 0 {
            return 0;
        }

        let mut bufids = [0u16; ERFL_BUFID_BATCH];
        let mut refilled = 0u32;
        let mut pending_kick = 0u32;

        while refilled < avail {
            let want = (avail - refilled).min(ERFL_BUFID_BATCH as u32) as usize;
            let got = match bufids.get_mut(..want) {
                Some(slice) => cfg.rx_bufid_pool.alloc_batch(hal, slice),
                None => 0,
            };
            if got == 0 {
                self.stats.pool_empty = self.stats.pool_empty.wrapping_add(1);
                break;
            }

            let mut i = 0usize;
            while i < got {
                let bid = bufids[i & (ERFL_BUFID_BATCH - 1)];
                let pkt_addr = cfg
                    .rx_buf_base
                    .wrapping_add((bid as u32) << EAGLE_PKT_BUF_SHIFT);
                let desc = desc_base.wrapping_add(cidx << 4);
                let gen_bits = ((self.rx_gen[r] & 0x0F) as u32) << 28;

                hal.write32(desc, pkt_addr);
                hal.write32(desc.wrapping_add(8), (bid as u32) << 16);
                hal.write32(desc.wrapping_add(12), gen_bits);
                hal.fence_rw();
                hal.write32(desc.wrapping_add(4), EAGLE_RX_DESC_CTRL);

                cidx = cidx.wrapping_add(1);
                if cidx >= size {
                    cidx = 0;
                    self.rx_gen[r] = self.rx_gen[r].wrapping_add(1) & 0x0F;
                    self.stats.rx_gen_wraps = self.stats.rx_gen_wraps.wrapping_add(1);
                }

                refilled += 1;
                pending_kick += 1;
                i += 1;
            }

            if pending_kick >= ERFL_RX_KICK_BATCH {
                // Exact C `npu_wifi_eagle_dp.c:2147-2148,2162-2163`: write last-refilled slot.
                let last_idx = if cidx == 0 { size - 1 } else { cidx - 1 };
                hal.ring_write_cidx(reg_base, last_idx);
                self.stats.rx_kicks = self.stats.rx_kicks.wrapping_add(1);
                pending_kick = 0;
            }
        }

        self.rx_cidx[r] = cidx;
        self.stats.rx_refilled = self.stats.rx_refilled.wrapping_add(refilled);
        if pending_kick > 0 {
            let last_idx = if cidx == 0 { size - 1 } else { cidx - 1 };
            hal.ring_write_cidx(reg_base, last_idx);
            self.stats.rx_kicks = self.stats.rx_kicks.wrapping_add(1);
        }
        refilled
    }

    /// Refill one of the 3 MSDU PG rings (`0`: 256, `1`: 512, `2`: 1024),
    /// write exact C PG descriptor (`+0 = pg_addr`, `+8 = pg_id << 16`, `+12 = (pg_gen & 0xF) << 28`,
    /// `fence_rw()`, `+4 = 0x0080_0100`), wrap 4-bit `pg_gen` at slot 0, and kick last-refilled slot
    /// every 16 + tail.
    pub fn refill_pg_ring<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &ErflConfig,
        ring: u8,
        budget: u32,
    ) -> u32 {
        let r = if ring >= 3 { 2 } else { ring as usize };
        let desc_base = cfg.pg_ring_desc_base[r];
        if desc_base == 0 || budget == 0 {
            return 0;
        }
        let reg_base = match cfg.hif_base.offset(cfg.pg_ring_reg_off[r]) {
            Some(a) => a,
            None => return 0,
        };

        let mask = Self::pg_ring_mask(r);
        let didx_raw = hal.ring_read_didx(reg_base) & 0xFFFF;
        if didx_raw > mask {
            return 0;
        }
        let didx = didx_raw & mask;
        let mut cidx = self.pg_cidx[r] & mask;
        let mut avail = didx.wrapping_sub(cidx) & mask;
        if avail > budget {
            avail = budget;
        }
        if avail == 0 {
            return 0;
        }

        let mut refilled = 0u32;
        let mut pending_kick = 0u32;

        while refilled < avail {
            let pg_id = match cfg
                .msdu_pg_pool
                .alloc_one(hal, &mut self.pg_alloc_cursor)
            {
                Some(id) => id,
                None => {
                    self.stats.pool_empty = self.stats.pool_empty.wrapping_add(1);
                    break;
                }
            };
            let pg_addr = cfg.msdu_pg_pool.page_addr(pg_id);
            let desc = desc_base.wrapping_add(cidx << 4);
            let gen_bits = ((self.pg_gen[r] & 0x0F) as u32) << 28;

            hal.write32(desc, pg_addr);
            hal.write32(desc.wrapping_add(8), (pg_id as u32) << 16);
            hal.write32(desc.wrapping_add(12), gen_bits);
            hal.fence_rw();
            hal.write32(desc.wrapping_add(4), EAGLE_PG_DESC_CTRL);

            cidx = cidx.wrapping_add(1) & mask;
            if cidx == 0 {
                self.pg_gen[r] = self.pg_gen[r].wrapping_add(1) & 0x0F;
                self.stats.pg_gen_wraps = self.stats.pg_gen_wraps.wrapping_add(1);
            }

            refilled += 1;
            pending_kick += 1;

            if pending_kick >= ERFL_PG_KICK_BATCH {
                // Exact C `npu_wifi_eagle_dp.c:1985-1986,2021-2022`: write last-refilled slot.
                let last_idx = cidx.wrapping_sub(1) & mask;
                hal.ring_write_cidx(reg_base, last_idx);
                self.stats.pg_kicks = self.stats.pg_kicks.wrapping_add(1);
                pending_kick = 0;
            }
        }

        self.pg_cidx[r] = cidx;
        self.stats.pg_refilled = self.stats.pg_refilled.wrapping_add(refilled);
        if pending_kick > 0 {
            let last_idx = cidx.wrapping_sub(1) & mask;
            hal.ring_write_cidx(reg_base, last_idx);
            self.stats.pg_kicks = self.stats.pg_kicks.wrapping_add(1);
        }
        refilled
    }
}
