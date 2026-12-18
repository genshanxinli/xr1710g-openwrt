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
/// Compact stack chunk size inside `refill_rx_ring_fill` to keep its RV32 callee frame `<= 128 B`.
const ERFL_RX_FILL_CHUNK: usize = 16;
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
    assert!(ERFL_RX_FILL_CHUNK == ERFL_PG_KICK_BATCH as usize);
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
    /// Power-of-2 masks (`size - 1`) for MSDU PG rings 0/1/2 (default `[255, 511, 1023]`).
    pub pg_ring_mask: [u32; 3],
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
    pub rx_didx_cached: [u32; 2],
    pub pg_cidx: [u32; 3],
    pub pg_gen: [u8; 3],
    pub pg_didx_cached: [u32; 3],
    pub pg_alloc_cursor: u32,
    pub stats: ErflStats,
    /// Persistent scratch buffer for RX/PG batch ID allocations; avoids 32 B stack
    /// zero-init (`call <memset>` under `-C opt-level=z`) inside hot fill loops.
    scratch_ids: [u16; ERFL_RX_FILL_CHUNK],
}

impl ErflState {
    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            rx_cidx: [0, 0],
            rx_gen: [1, 1],
            rx_didx_cached: [u32::MAX, u32::MAX],
            pg_cidx: [0, 0, 0],
            pg_gen: [1, 1, 1],
            pg_didx_cached: [u32::MAX, u32::MAX, u32::MAX],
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
            scratch_ids: [0u16; ERFL_RX_FILL_CHUNK],
        }
    }

    /// Out-of-line RX data ring refill body (`#[inline(never)]`) with `<= 128 B` RV32 stack frame
    /// and zero `<memset>` (reuses `self.scratch_ids`).
    #[inline(never)]
    fn refill_rx_ring_fill<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &ErflConfig,
        r: usize,
        reg_base: u32,
        didx: u32,
        avail: u32,
    ) -> u32 {
        let desc_base = cfg.rx_ring_desc_base[r];
        let size = cfg.rx_ring_mask[r].wrapping_add(1);
        let mut cidx = self.rx_cidx[r];
        if cidx >= size {
            cidx = 0;
        }
        let mut refilled = 0u32;
        let mut pending_kick = 0u32;
        let rx_buf_base = cfg.rx_buf_base;
        let mut gen_bits = ((self.rx_gen[r] & 0x0F) as u32) << 28;

        while refilled < avail {
            if crate::wifi_is_stopping() {
                break;
            }
            let want = (avail - refilled).min(ERFL_RX_FILL_CHUNK as u32) as usize;
            let got = match self.scratch_ids.get_mut(..want) {
                Some(slice) => cfg.rx_bufid_pool.alloc_batch_fenced(hal, slice),
                None => 0,
            };
            if got == 0 {
                self.stats.pool_empty = self.stats.pool_empty.wrapping_add(1);
                break;
            }

            // Phase 1: write payload/addr/gen words (+0, +8, +12) for the entire batch.
            let batch_start_cidx = cidx;
            let mut i = 0usize;
            while i < got {
                let bid = self.scratch_ids[i & (ERFL_RX_FILL_CHUNK - 1)];
                let pkt_addr = rx_buf_base.wrapping_add((bid as u32) << EAGLE_PKT_BUF_SHIFT);
                let desc = desc_base.wrapping_add(cidx << 4);

                hal.write32(desc.wrapping_add(4), 0);
                hal.write32(desc, pkt_addr);
                hal.write32(desc.wrapping_add(8), (bid as u32) << 16);
                hal.write32(desc.wrapping_add(12), gen_bits);

                cidx = cidx.wrapping_add(1);
                if cidx >= size {
                    cidx = 0;
                    let next_gen = self.rx_gen[r].wrapping_add(1) & 0x0F;
                    self.rx_gen[r] = next_gen;
                    gen_bits = (next_gen as u32) << 28;
                    self.stats.rx_gen_wraps = self.stats.rx_gen_wraps.wrapping_add(1);
                }

                i += 1;
            }

            // Order all batch payload/addr/gen stores before publishing CTRL (DDONE=0).
            hal.fence_rw();

            // Phase 2: publish CTRL (+4 = EAGLE_RX_DESC_CTRL, clearing DDONE bit 31).
            let mut pub_cidx = batch_start_cidx;
            let mut j = 0usize;
            while j < got {
                let desc = desc_base.wrapping_add(pub_cidx << 4);
                hal.write32(desc.wrapping_add(4), EAGLE_RX_DESC_CTRL);
                pub_cidx = pub_cidx.wrapping_add(1);
                if pub_cidx >= size {
                    pub_cidx = 0;
                }
                j += 1;
            }

            refilled = refilled.wrapping_add(got as u32);
            pending_kick = pending_kick.wrapping_add(got as u32);

            if pending_kick >= ERFL_RX_KICK_BATCH {
                // `DmaRingOps::ring_write_cidx` already issues `fence rw, rw` on riscv32;
                // keep the explicit barrier only on non-riscv32 mock HALs.
                let last_idx = if cidx == 0 { size - 1 } else { cidx - 1 };
                #[cfg(not(target_arch = "riscv32"))]
                hal.fence_rw();
                hal.ring_write_cidx(reg_base, last_idx);
                self.stats.rx_kicks = self.stats.rx_kicks.wrapping_add(1);
                pending_kick = 0;
            }
        }

        self.rx_cidx[r] = cidx;
        if cidx == didx {
            self.rx_didx_cached[r] = u32::MAX;
        }
        self.stats.rx_refilled = self.stats.rx_refilled.wrapping_add(refilled);
        if pending_kick > 0 {
            let last_idx = if cidx == 0 { size - 1 } else { cidx - 1 };
            #[cfg(not(target_arch = "riscv32"))]
            hal.fence_rw();
            hal.ring_write_cidx(reg_base, last_idx);
            self.stats.rx_kicks = self.stats.rx_kicks.wrapping_add(1);
        }
        refilled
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
        let reg_base = match crate::resolve_hif_reg(cfg.hif_base, cfg.rx_ring_reg_off[r]) {
            Some(a) => a,
            None => return 0,
        };

        let size = mask.wrapping_add(1);
        let mut cidx = self.rx_cidx[r];
        if cidx >= size {
            cidx = 0;
        }
        let cached = self.rx_didx_cached[r];
        let didx = if cached < size && cached != cidx {
            cached
        } else {
            let raw_didx = hal.ring_read_didx(reg_base);
            if raw_didx == u32::MAX {
                self.rx_didx_cached[r] = u32::MAX;
                return 0;
            }
            let hw_didx = raw_didx & 0xFFFF;
            if hw_didx >= size {
                self.rx_didx_cached[r] = u32::MAX;
                return 0;
            }
            self.rx_didx_cached[r] = hw_didx;
            hw_didx
        };
        let mut avail = if didx >= cidx {
            didx - cidx
        } else {
            size - cidx + didx
        };
        if avail > budget {
            avail = budget;
        }
        if avail == 0 {
            self.rx_didx_cached[r] = u32::MAX;
            return 0;
        }

        self.refill_rx_ring_fill(hal, cfg, r, reg_base, didx, avail)
    }

    /// Out-of-line MSDU PG ring fill body (`#[inline(never)]`, `<= 128 B` RV32 frame).
    #[inline(never)]
    fn pg_publish_ctrl<H: MmioOps>(
        hal: &H,
        desc_base: u32,
        start_cidx: u32,
        got: usize,
        mask: u32,
    ) {
        let mut pub_cidx = start_cidx;
        let mut j = 0usize;
        while j < got {
            let desc = desc_base.wrapping_add(pub_cidx << 4);
            hal.write32(desc.wrapping_add(4), EAGLE_PG_DESC_CTRL);
            pub_cidx = pub_cidx.wrapping_add(1) & mask;
            j += 1;
        }
    }

    #[inline(never)]
    fn refill_pg_ring_fill<H: MmioOps + CacheOps + HwMutexOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &ErflConfig,
        r: usize,
        reg_base: u32,
        didx: u32,
        avail: u32,
    ) -> u32 {
        let desc_base = cfg.pg_ring_desc_base[r];
        let mask = cfg.pg_ring_mask[r];
        let mut cidx = self.pg_cidx[r] & mask;
        let mut refilled = 0u32;
        let mut pending_kick = 0u32;
        let mut gen_bits = ((self.pg_gen[r] & 0x0F) as u32) << 28;

        while refilled < avail {
            if crate::wifi_is_stopping() {
                break;
            }
            let want = (avail - refilled).min(ERFL_PG_KICK_BATCH) as usize;
            let got = match self.scratch_ids.get_mut(..want) {
                Some(slice) => cfg
                    .msdu_pg_pool
                    .alloc_batch(hal, &mut self.pg_alloc_cursor, slice),
                None => 0,
            };
            if got == 0 {
                self.stats.pool_empty = self.stats.pool_empty.wrapping_add(1);
                break;
            }

            // Phase 1: write payload/addr/gen words (+0, +8, +12) for the entire batch.
            let batch_start_cidx = cidx;
            let mut i = 0usize;
            while i < got {
                let pg_id = self.scratch_ids[i & ((ERFL_PG_KICK_BATCH as usize) - 1)];
                let pg_addr = cfg.msdu_pg_pool.page_addr(pg_id);
                let desc = desc_base.wrapping_add(cidx << 4);

                hal.write32(desc.wrapping_add(4), 0);
                hal.write32(desc, pg_addr);
                hal.write32(desc.wrapping_add(8), (pg_id as u32) << 16);
                hal.write32(desc.wrapping_add(12), gen_bits);

                cidx = cidx.wrapping_add(1) & mask;
                if cidx == 0 {
                    let next_gen = self.pg_gen[r].wrapping_add(1) & 0x0F;
                    self.pg_gen[r] = next_gen;
                    gen_bits = (next_gen as u32) << 28;
                    self.stats.pg_gen_wraps = self.stats.pg_gen_wraps.wrapping_add(1);
                }

                i += 1;
            }

            // Order all batch payload/addr/gen stores before publishing CTRL (DDONE=0).
            hal.fence_rw();

            // Phase 2: publish CTRL (+4 = EAGLE_PG_DESC_CTRL, clearing DDONE bit 31).
            Self::pg_publish_ctrl(hal, desc_base, batch_start_cidx, got, mask);

            refilled = refilled.wrapping_add(got as u32);
            pending_kick = pending_kick.wrapping_add(got as u32);

            if pending_kick >= ERFL_PG_KICK_BATCH {
                // `DmaRingOps::ring_write_cidx` already issues `fence rw, rw` on riscv32;
                // keep the explicit barrier only on non-riscv32 mock HALs.
                let last_idx = cidx.wrapping_sub(1) & mask;
                #[cfg(not(target_arch = "riscv32"))]
                hal.fence_rw();
                hal.ring_write_cidx(reg_base, last_idx);
                self.stats.pg_kicks = self.stats.pg_kicks.wrapping_add(1);
                pending_kick = 0;
            }
        }

        self.pg_cidx[r] = cidx;
        if cidx == didx {
            self.pg_didx_cached[r] = u32::MAX;
        }
        self.stats.pg_refilled = self.stats.pg_refilled.wrapping_add(refilled);
        if pending_kick > 0 {
            let last_idx = cidx.wrapping_sub(1) & mask;
            #[cfg(not(target_arch = "riscv32"))]
            hal.fence_rw();
            hal.ring_write_cidx(reg_base, last_idx);
            self.stats.pg_kicks = self.stats.pg_kicks.wrapping_add(1);
        }
        refilled
    }

    /// Refill one of the 3 MSDU PG rings (`0`: 256, `1`: 512, `2`: 1024),
    /// batch-allocating up to `ERFL_PG_KICK_BATCH` pages per HW mutex 19 acquisition,
    /// writing exact C PG descriptor (`+0 = pg_addr`, `+8 = pg_id << 16`, `+12 = (pg_gen & 0xF) << 28`,
    /// `+4 = 0x0080_0100`), wrapping 4-bit `pg_gen` at slot 0, and kicking
    /// last-refilled slot with `fence_rw()` every 16 + tail.
    #[inline(never)]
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
        let reg_base = match crate::resolve_hif_reg(cfg.hif_base, cfg.pg_ring_reg_off[r]) {
            Some(a) => a,
            None => return 0,
        };

        let mask = cfg.pg_ring_mask[r];
        if mask == 0 {
            return 0;
        }
        let size = mask.wrapping_add(1);
        let cidx = self.pg_cidx[r] & mask;
        let cached = self.pg_didx_cached[r];
        let didx = if cached < size && cached != cidx {
            cached
        } else {
            // Guard against PCIe L1 SER bus-hang (0xFFFF_FFFF) and out-of-range
            // `(raw_didx & 0xFFFF) >= size` before updating cached DIDX.
            let raw_didx = hal.ring_read_didx(reg_base);
            if raw_didx == u32::MAX {
                self.pg_didx_cached[r] = u32::MAX;
                return 0;
            }
            let hw_didx = raw_didx & 0xFFFF;
            if hw_didx >= size {
                self.pg_didx_cached[r] = u32::MAX;
                return 0;
            }
            self.pg_didx_cached[r] = hw_didx;
            hw_didx
        };
        let mut avail = didx.wrapping_sub(cidx) & mask;
        if avail > budget {
            avail = budget;
        }
        if avail == 0 {
            self.pg_didx_cached[r] = u32::MAX;
            return 0;
        }

        self.refill_pg_ring_fill(hal, cfg, r, reg_base, didx, avail)
    }

    /// Cheap empty-ring gate for Hart 4 before entering cold `refill_pg_ring` calls:
    /// checks cached DIDX (or refreshes DIDX once per configured PG ring) and returns
    /// `true` as soon as any of PG rings 0..=2 has `didx != cidx`.
    #[inline(always)]
    pub fn pg_rings_have_work<H: MmioOps + DmaRingOps>(
        &mut self,
        hal: &H,
        cfg: &ErflConfig,
    ) -> bool {
        let mut r = 0usize;
        while r < 3 {
            let desc_base = cfg.pg_ring_desc_base[r];
            let mask = cfg.pg_ring_mask[r];
            if desc_base != 0 && mask != 0 {
                let size = mask.wrapping_add(1);
                let cidx = self.pg_cidx[r] & mask;
                let cached = self.pg_didx_cached[r];
                if cached < size && cached != cidx {
                    return true;
                }
                if let Some(reg_base) = crate::resolve_hif_reg(cfg.hif_base, cfg.pg_ring_reg_off[r])
                {
                    let raw_didx = hal.ring_read_didx(reg_base);
                    if raw_didx != u32::MAX {
                        let hw_didx = raw_didx & 0xFFFF;
                        if hw_didx < size {
                            self.pg_didx_cached[r] = hw_didx;
                            if hw_didx != cidx {
                                return true;
                            }
                        } else {
                            self.pg_didx_cached[r] = u32::MAX;
                        }
                    } else {
                        self.pg_didx_cached[r] = u32::MAX;
                    }
                }
            }
            r += 1;
        }
        false
    }
}
