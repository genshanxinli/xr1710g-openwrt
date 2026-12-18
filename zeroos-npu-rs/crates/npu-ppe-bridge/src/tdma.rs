//! TDMA descriptor ring scheduler and DMA copy engine (`0x1FB30000`).
//!
//! Reference: `ClankerNPU/npu_tdma.c`.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const TDMA_BASE: u32 = 0x1FB5_0000;
pub const TDMA_RING_COUNT: usize = 2;
pub const TDMA_DESC_BYTES: u32 = 32; // AN7581 32-byte TX descriptors
pub const TDMA_RING_ENTRIES: u32 = 1024;
pub const TDMA_RING_MASK: u32 = TDMA_RING_ENTRIES - 1;
pub const TDMA_DMA_POLL_LIMIT: u32 = regs::DMA_COPY_POLL_LIMIT;

#[inline]
pub const fn tdma_tx_base_ptr(ring: u32) -> u32 {
    TDMA_BASE + 0x800 + ring * 0x10
}

#[inline]
pub const fn tdma_tx_dma_idx(ring: u32) -> u32 {
    TDMA_BASE + 0x80C + ring * 0x10
}

#[inline]
pub const fn tdma_tx_cpu_idx(ring: u32) -> u32 {
    TDMA_BASE + 0x808 + ring * 0x10
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TdmaError {
    InvalidRing,
    InvalidLen,
    RingFull,
    DmaTimeout,
    BusFault,
}

/// Hardware DMA copy engine (`0x1FB30000`) with bounded polling and `0xFFFF_FFFF` bus-fault guard.
pub fn bridge_dma_copy<H: MmioOps + CacheOps>(
    hal: &H,
    channel: u32,
    src: u32,
    dst: u32,
    len: u32,
) -> Result<(), TdmaError> {
    if len == 0 || len > 0xFFFF {
        return Err(TdmaError::InvalidLen);
    }
    let ch = channel & 7;
    let mask = 1u32 << ch;
    // W1C pre-clear any stale completion bit before arming this transfer.
    hal.write32(regs::DMA_COPY_STATUS, mask);
    hal.fence_rw();
    hal.write32(regs::dma_copy_src(ch), src);
    hal.write32(regs::dma_copy_dst(ch), dst);
    hal.write32(regs::dma_copy_ctrl(ch), (len << 16) | 0x23);
    hal.fence_rw();

    let mut spins = 0u32;
    loop {
        let status = hal.read32(regs::DMA_COPY_STATUS);
        if status == u32::MAX {
            return Err(TdmaError::BusFault);
        }
        if (status & mask) != 0 {
            break;
        }
        spins = spins.wrapping_add(1);
        if spins >= TDMA_DMA_POLL_LIMIT {
            return Err(TdmaError::DmaTimeout);
        }
    }
    hal.fence_rw();
    hal.write32(regs::DMA_COPY_STATUS, mask);
    hal.fence_rw();
    Ok(())
}

/// Per-ring TDMA TX scheduler state.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TdmaTxRing {
    pub ring_id: u8,
    pub base_addr: u32,
    pub sw_idx: u32,
    pub submitted: u32,
    pub full_drops: u32,
}

impl TdmaTxRing {
    pub const fn new(ring_id: u8, base_addr: u32) -> Self {
        Self {
            ring_id,
            base_addr,
            sw_idx: 0,
            submitted: 0,
            full_drops: 0,
        }
    }

    pub fn init<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        self.sw_idx = 0;
        hal.write32(
            tdma_tx_base_ptr(self.ring_id as u32),
            self.base_addr & 0x1FFF_FFFF,
        );
        hal.write32(tdma_tx_cpu_idx(self.ring_id as u32), 0);
        hal.fence_rw();
    }

    /// Enqueue one 32-byte TX descriptor if ring has free space.
    pub fn submit<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        buf_addr: u32,
        pkt_len: u16,
        fport: u8,
    ) -> Result<u32, TdmaError> {
        if self.base_addr == 0 {
            return Err(TdmaError::InvalidRing);
        }
        let raw_dma_idx = hal.read32(tdma_tx_dma_idx(self.ring_id as u32));
        if raw_dma_idx == u32::MAX {
            return Err(TdmaError::InvalidRing);
        }
        let dma_idx = raw_dma_idx & TDMA_RING_MASK;
        let next = (self.sw_idx.wrapping_add(1)) & TDMA_RING_MASK;
        if next == dma_idx {
            self.full_drops = self.full_drops.wrapping_add(1);
            return Err(TdmaError::RingFull);
        }

        let desc_addr = self.base_addr.wrapping_add(self.sw_idx * TDMA_DESC_BYTES);
        hal.write32(desc_addr + 0x04, buf_addr & 0x3FFF_FFFF);
        hal.write32(desc_addr + 0x08, (fport as u32) & 0x0F);
        hal.wmb();
        hal.write32(
            desc_addr + 0x00,
            ((pkt_len as u32) & 0x3FFF) | 0x4000_0000, // ready/owner bit
        );
        hal.fence_rw();
        self.sw_idx = next;
        hal.write32(tdma_tx_cpu_idx(self.ring_id as u32), next);
        self.submitted = self.submitted.wrapping_add(1);
        Ok(next)
    }

    /// Check whether hardware DMA index has caught up with software index.
    /// Returns `false` on bus-hang sentinel (`u32::MAX`).
    #[inline]
    pub fn is_idle<H: MmioOps>(&self, hal: &H) -> bool {
        let raw_dma_idx = hal.read32(tdma_tx_dma_idx(self.ring_id as u32));
        if raw_dma_idx == u32::MAX {
            return false;
        }
        (raw_dma_idx & TDMA_RING_MASK) == self.sw_idx
    }
}

/// Dual-ring TDMA scheduler.
pub struct TdmaScheduler {
    pub rings: [TdmaTxRing; TDMA_RING_COUNT],
}

impl TdmaScheduler {
    pub const fn new(ring0_base: u32, ring1_base: u32) -> Self {
        Self {
            rings: [
                TdmaTxRing::new(0, ring0_base),
                TdmaTxRing::new(1, ring1_base),
            ],
        }
    }

    pub fn init_all<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        self.rings[0].init(hal);
        self.rings[1].init(hal);
    }

    pub fn submit<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        ring: usize,
        buf_addr: u32,
        pkt_len: u16,
        fport: u8,
    ) -> Result<u32, TdmaError> {
        match self.rings.get_mut(ring) {
            Some(r) => r.submit(hal, buf_addr, pkt_len, fport),
            None => Err(TdmaError::InvalidRing),
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::RefCell;
    use std::collections::BTreeMap;

    struct MockTdmaHal {
        regs: RefCell<BTreeMap<u32, u32>>,
        auto_done: bool,
    }
    impl MockTdmaHal {
        fn new(auto_done: bool) -> Self {
            Self {
                regs: RefCell::new(BTreeMap::new()),
                auto_done,
            }
        }
    }
    impl MmioOps for MockTdmaHal {
        fn read32(&self, addr: u32) -> u32 {
            if addr == regs::DMA_COPY_STATUS && self.auto_done {
                return 0xFF;
            }
            *self.regs.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            if addr == regs::DMA_COPY_STATUS {
                let mut m = self.regs.borrow_mut();
                let old = *m.get(&addr).unwrap_or(&0);
                // Bus-fault sentinel is sticky; otherwise W1C semantics.
                let new = if old == u32::MAX { old } else { old & !val };
                m.insert(addr, new);
                return;
            }
            self.regs.borrow_mut().insert(addr, val);
        }
    }
    impl CacheOps for MockTdmaHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    #[test]
    fn tdma_dma_copy_bounds_and_ring_submit() {
        let hal = MockTdmaHal::new(true);
        assert_eq!(bridge_dma_copy(&hal, 3, 0x4000, 0x5000, 0), Err(TdmaError::InvalidLen));
        assert_eq!(
            bridge_dma_copy(&hal, 3, 0x4000, 0x5000, 0x1_0000),
            Err(TdmaError::InvalidLen)
        );
        assert_eq!(bridge_dma_copy(&hal, 3, 0x4000, 0x5000, 256), Ok(()));

        let hal_to = MockTdmaHal::new(false);
        assert_eq!(
            bridge_dma_copy(&hal_to, 3, 0x4000, 0x5000, 64),
            Err(TdmaError::DmaTimeout)
        );

        let mut zero_ring = TdmaTxRing::new(0, 0);
        assert_eq!(zero_ring.submit(&hal, 0x4400_0000, 64, 1), Err(TdmaError::InvalidRing));

        let mut sched = TdmaScheduler::new(0x3E82_0000, 0x3E83_0000);
        sched.init_all(&hal);
        assert_eq!(sched.submit(&hal, 0, 0x4400_1000, 128, 2), Ok(1));
        assert_eq!(hal.read32(0x3E82_0000), 128 | 0x4000_0000);
        assert_eq!(hal.read32(tdma_tx_cpu_idx(0)), 1);

        // Bus-hang sentinel (u32::MAX) on tdma_tx_dma_idx must return InvalidRing without advancing sw_idx.
        hal.write32(tdma_tx_dma_idx(0), u32::MAX);
        assert!(!sched.rings[0].is_idle(&hal));
        assert_eq!(sched.submit(&hal, 0, 0x4400_1000, 128, 2), Err(TdmaError::InvalidRing));
        assert_eq!(sched.rings[0].sw_idx, 1);

        // Bus-hang sentinel (u32::MAX) on DMA_COPY_STATUS must return BusFault instead of false Ok(()).
        let hal_fault = MockTdmaHal::new(false);
        hal_fault
            .regs
            .borrow_mut()
            .insert(regs::DMA_COPY_STATUS, u32::MAX);
        assert_eq!(
            bridge_dma_copy(&hal_fault, 3, 0x4000, 0x5000, 64),
            Err(TdmaError::BusFault)
        );
    }
}
