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
