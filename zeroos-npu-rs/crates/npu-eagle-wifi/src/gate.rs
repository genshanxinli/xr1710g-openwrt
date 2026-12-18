//! Eagle PCIe HIF gate & ring-mask validation (`npu_eagle_gate.h`, `npu_wifi_eagle.c`).

use npu_hal_iface::{HifMmioBase, EAGLE_NPU_ADDR_LIMIT};

/// Allowed ring bitmasks from `npu_eagle_gate.h`.
pub const RING_MASK_SET_PCIE_ADDR: u16 = 0x87E7; // {0,1,2,5,6,7,8,9,10,15}
pub const RING_MASK_SET_DESC: u16 = 0x07E7;
pub const RING_MASK_GET_RXDESC: u16 = 0x1FE7;
pub const RING_MASK_TX_RING_PCIE: u16 = 0x000F; // {0,1,2,3}
pub const RING_MASK_TX_BUF_HW: u16 = 0x1CE7;
pub const RING_MASK_RX_TXDONE_HW: u16 = 0x00E1; // {0,5,6,7}

/// Validate a ring index (`0..16`) against an allowed ring bitmask.
#[inline(always)]
pub const fn gate_ring_allowed(ring_id: u8, mask: u16) -> bool {
    if ring_id >= 16 {
        return false;
    }
    (mask & (1u16 << ring_id)) != 0
}

/// Validate an Eagle PCIe HIF MMIO base address (`hif` in `0..=1`).
#[inline(always)]
pub const fn gate_validate_hif_base(hif: u8, addr: u32) -> Option<HifMmioBase> {
    HifMmioBase::new(hif, addr)
}

/// Validate an NPU DMA / buffer address matching C `eagle_addr_in_range`
/// (`npu_wifi_eagle.c:27-30`: non-zero, `< 0xC000_0000`, `<= 0xFFFF_FFF7`).
#[inline(always)]
pub const fn gate_dma_addr_ok(addr: u32) -> bool {
    addr != 0 && addr < EAGLE_NPU_ADDR_LIMIT && addr <= 0xFFFF_FFF7
}

/// Strict DMA address + length whitelist for Eagle data-plane dereferences and `dma_copy`.
///
/// Rejects:
/// - `addr == 0`, `addr == u32::MAX`, `len == 0`
/// - Misalignment (`align > 1 && (addr & (align - 1)) != 0`)
/// - Arithmetic overflow or exceeding `EAGLE_NPU_ADDR_LIMIT` (`0xC000_0000`)
/// - Non-DRAM low space / AN7581 SoC MMIO / PCIe HIF0/HIF1 / Buffer SRAM / Data SRAM
///   (`< 0x4000_0000`)
/// - Crossing the uncached/cached DRAM alias boundary (`0x8000_0000`)
/// - Overlap with NPU private DRAM firmware & stacks (`0x8400_0000..0x8404_0000` and uncached
///   alias `0x4400_0000..0x4404_0000`)
/// - Overlap with NPU control/AOT/TLM/TR471/tables/`.dram_bss` (`0x8414_0000..0x8420_0000` and
///   uncached alias `0x4414_0000..0x4420_0000`)
///
/// Shared host/NPU DRAM (including `DP_ARENA` `0x8404_0000..0x8414_0000` and its uncached alias
/// `0x4404_0000..0x4414_0000`, as well as general host DRAM `0x8000_0000..0xC000_0000` /
/// `0x4000_0000..0x8000_0000` outside the excluded NPU private windows) is permitted.
#[inline(never)]
pub const fn gate_dma_range_ok(addr: u32, len: u32, align: u32) -> bool {
    if addr < 0x4000_0000 || addr == u32::MAX || len == 0 {
        return false;
    }
    if align > 1 && (addr & (align - 1)) != 0 {
        return false;
    }
    let end = match addr.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    if end > EAGLE_NPU_ADDR_LIMIT {
        return false;
    }
    // Reject crossing between uncached DRAM alias (0x4000_0000..0x8000_0000) and cached DRAM (0x8000_0000..0xC000_0000).
    if addr < 0x8000_0000 && end > 0x8000_0000 {
        return false;
    }
    // Reject NPU private firmware & stacks (0x8400_0000..0x8404_0000 and uncached alias).
    if (addr < 0x8404_0000 && end > 0x8400_0000) || (addr < 0x4404_0000 && end > 0x4400_0000) {
        return false;
    }
    // Reject NPU control/AOT/TLM/TR471/tables/.dram_bss (0x8414_0000..0x8420_0000 and uncached alias).
    if (addr < 0x8420_0000 && end > 0x8414_0000) || (addr < 0x4420_0000 && end > 0x4414_0000) {
        return false;
    }
    true
}

/// Bus-mastering DMA range whitelist for AN7581 GDMA (`0x1FB3_0000`) and MT7996E PCIe WFDMA
/// streaming packet buffers (`pkt_phys` / `dst_buf`) on 2 GiB systems (`0x8000_0000..0xFFFF_FFFF`).
///
/// Unlike [`gate_dma_range_ok`] (which caps RV32 CPU-dereferenced pointers at `< 0xC000_0000`),
/// GDMA and PCIe WFDMA address the full 32-bit physical DRAM space. Still rejects `< 0x4000_0000`
/// (MMIO/SRAM), `u32::MAX`, `len == 0`, misalignment, `u32` wraparound, crossing `0x8000_0000`,
/// and any overlap with NPU private DRAM (`0x8400_0000..0x8404_0000`, `0x8414_0000..0x8420_0000`
/// and their `0x44xx_xxxx` uncached aliases) without masking off bit 30 (`0xC4xx_xxxx` is valid).
#[inline(never)]
pub const fn gate_host_bus_dma_range_ok(addr: u32, len: u32, align: u32) -> bool {
    if addr < 0x4000_0000 || addr == u32::MAX || len == 0 {
        return false;
    }
    if align > 1 && (addr & (align - 1)) != 0 {
        return false;
    }
    let end = match addr.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    if addr < 0x8000_0000 && end > 0x8000_0000 {
        return false;
    }
    if (addr < 0x8404_0000 && end > 0x8400_0000) || (addr < 0x4404_0000 && end > 0x4400_0000) {
        return false;
    }
    if (addr < 0x8420_0000 && end > 0x8414_0000) || (addr < 0x4420_0000 && end > 0x4414_0000) {
        return false;
    }
    true
}

/// Strict DMA range check for NPU packet buffer pool pointers (`rx_pkt_buf_base` / `tx_pkt_buf_base`
/// + `id << 11`).
///
/// On `riscv32` (production NPU firmware), this is identical to [`gate_dma_range_ok`].
/// On host targets (`not(riscv32)`), it enforces the exact same alignment, overflow, upper bound,
/// MMIO (`0x1FA0_0000..0x2000_0000`), NPU SRAM (`0x3E80_0000..0x3F00_0000`), and NPU private DRAM
/// (`0x8400_0000..0x8404_0000`, `0x8414_0000..0x8420_0000` and their `0x44xx_xxxx` aliases)
/// exclusions while permitting the legacy `0x0400_0000..0x0800_0000` mock pool addresses used by
/// read-only workspace simulation tests.
#[inline(never)]
pub const fn gate_pkt_buf_range_ok(addr: u32, len: u32, align: u32) -> bool {
    #[cfg(target_arch = "riscv32")]
    {
        gate_dma_range_ok(addr, len, align)
    }
    #[cfg(not(target_arch = "riscv32"))]
    {
        if gate_dma_range_ok(addr, len, align) {
            return true;
        }
        if addr < 0x0400_0000 || addr >= 0x0800_0000 || len == 0 {
            return false;
        }
        if align > 1 && (addr & (align - 1)) != 0 {
            return false;
        }
        match addr.checked_add(len) {
            Some(end) => end <= 0x0800_0000,
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gate_dma_range_ok_boundaries() {
        // Basic invalid inputs: NULL, u32::MAX, zero length, low/MMIO/SRAM.
        assert!(!gate_dma_range_ok(0, 64, 4));
        assert!(!gate_dma_range_ok(u32::MAX, 4, 4));
        assert!(!gate_dma_range_ok(0x4408_0000, 0, 4));
        assert!(!gate_dma_range_ok(0x1FA0_0000, 64, 4));
        assert!(!gate_dma_range_ok(0x1FB0_0000, 64, 4));
        assert!(!gate_dma_range_ok(0x3E90_0000, 64, 4));
        assert!(!gate_dma_range_ok(0x3FFF_FFFC, 4, 4));

        // Alignment checks.
        assert!(!gate_dma_range_ok(0x4408_0001, 64, 4));
        assert!(!gate_dma_range_ok(0x4408_0002, 64, 4));
        assert!(!gate_dma_range_ok(0x4408_0040, 128, 128));
        assert!(gate_dma_range_ok(0x4408_0080, 128, 128));

        // Valid uncached and cached host DRAM & shared DP_ARENA.
        assert!(gate_dma_range_ok(0x4000_0000, 64, 4));
        assert!(gate_dma_range_ok(0x4404_0000, 128, 128));
        assert!(gate_dma_range_ok(0x8404_0000, 128, 128));
        assert!(gate_dma_range_ok(0x8413_FF80, 128, 128));
        assert!(gate_dma_range_ok(0x8420_0000, 64, 4));
        assert!(gate_dma_range_ok(0xBFFF_FF00, 256, 4));

        // Upper bound, overflow, and alias-boundary crossing.
        assert!(!gate_dma_range_ok(0xBFFF_FF00, 257, 4));
        assert!(!gate_dma_range_ok(0xC000_0000, 4, 4));
        assert!(!gate_dma_range_ok(0xFFFF_FF00, 512, 4));
        assert!(!gate_dma_range_ok(0x7FFF_FFC0, 128, 4));

        // NPU private firmware & stacks (cached + uncached alias) + partial overlap.
        assert!(!gate_dma_range_ok(0x8400_0000, 64, 4));
        assert!(!gate_dma_range_ok(0x8403_FFC0, 64, 4));
        assert!(!gate_dma_range_ok(0x83FF_FFC0, 128, 4));
        assert!(!gate_dma_range_ok(0x4400_0000, 64, 4));
        assert!(!gate_dma_range_ok(0x4403_FFC0, 64, 4));

        // NPU private control/AOT/TLM/TR471/tables/.dram_bss (cached + uncached alias).
        assert!(!gate_dma_range_ok(0x8414_0000, 64, 4));
        assert!(!gate_dma_range_ok(0x841F_FFC0, 64, 4));
        assert!(!gate_dma_range_ok(0x8413_FFC0, 128, 4));
        assert!(!gate_dma_range_ok(0x4414_0000, 64, 4));
        assert!(!gate_dma_range_ok(0x441F_FFC0, 64, 4));

        // Packet buffer range check still rejects MMIO, SRAM, NPU private DRAM, misalignment, OOB.
        assert!(!gate_pkt_buf_range_ok(0x1FA0_0000, 64, 4));
        assert!(!gate_pkt_buf_range_ok(0x3E90_0000, 64, 4));
        assert!(!gate_pkt_buf_range_ok(0x8400_0000, 64, 4));
        assert!(!gate_pkt_buf_range_ok(0x8414_0000, 64, 4));
        assert!(!gate_pkt_buf_range_ok(0xC000_0000, 64, 4));
        assert!(!gate_pkt_buf_range_ok(0x8404_0002, 64, 4));
        assert!(gate_pkt_buf_range_ok(0x8404_0000, 64, 4));

        // 2 GiB streaming GDMA / PCIe WFDMA whitelist (`gate_host_bus_dma_range_ok`).
        assert!(gate_host_bus_dma_range_ok(0xC000_0000, 4, 4));
        assert!(gate_host_bus_dma_range_ok(0xC400_0000, 128, 4));
        assert!(gate_host_bus_dma_range_ok(0xC414_0000, 128, 4));
        assert!(gate_host_bus_dma_range_ok(0xD5A0_1002, 128, 1));
        assert!(gate_host_bus_dma_range_ok(0xBFFF_FF00, 512, 4));
        assert!(gate_host_bus_dma_range_ok(0xFFFF_F000, 2048, 4));
        assert!(!gate_host_bus_dma_range_ok(0, 64, 4));
        assert!(!gate_host_bus_dma_range_ok(u32::MAX, 4, 4));
        assert!(!gate_host_bus_dma_range_ok(0x1FA0_0000, 64, 4));
        assert!(!gate_host_bus_dma_range_ok(0x3E90_0000, 64, 4));
        assert!(!gate_host_bus_dma_range_ok(0x7FFF_FFC0, 128, 4));
        assert!(!gate_host_bus_dma_range_ok(0x8400_0000, 64, 4));
        assert!(!gate_host_bus_dma_range_ok(0x4400_0000, 64, 4));
        assert!(!gate_host_bus_dma_range_ok(0x8414_0000, 64, 4));
        assert!(!gate_host_bus_dma_range_ok(0x4414_0000, 64, 4));
        assert!(!gate_host_bus_dma_range_ok(0xFFFF_FF00, 512, 4));
    }
}
