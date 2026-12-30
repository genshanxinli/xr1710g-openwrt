//! TDMA descriptor ring scheduler and DMA copy engine (`0x1FB30000`).
//!
//! Reference: `ClankerNPU/npu_tdma.c`.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const TDMA_BASE: u32 = 0x1FB5_0000;
pub const TDMA_RING_COUNT: usize = 2;
pub const TDMA_DESC_BYTES: u32 = 32; // AN7581 32-byte TX descriptors
pub const TDMA_RING_ENTRIES: u32 = 1024;
pub const TDMA_RING_MASK: u32 = TDMA_RING_ENTRIES - 1;
pub const TDMA_RING_BYTES: u32 = TDMA_RING_ENTRIES * TDMA_DESC_BYTES; // 32,768 B (0x8000)
pub const TDMA_RING_ALIGN: u32 = 64;
/// 29-bit DMA offset window occupied by `DP_Arena S4/S5` (`[0x0410_0000, 0x0414_0000)`).
pub const TDMA_DP_ARENA_FORBIDDEN_OFF_START: u32 = 0x0410_0000;
pub const TDMA_DP_ARENA_FORBIDDEN_OFF_END: u32 = 0x0414_0000;
pub const TDMA_DMA_POLL_LIMIT: u32 = regs::DMA_COPY_POLL_LIMIT;

/// Defense-in-depth guard (`R5-M01`): ensure a TDMA descriptor ring base is non-zero,
/// 64-byte aligned, free of 32-bit and 29-bit wraparound, and completely disjoint from
/// `DP_Arena S4/S5` (`[0x0410_0000, 0x0414_0000)` across all high-bit aliases).
#[inline]
pub const fn tdma_ring_base_avoids_s4_s5(base_addr: u32) -> bool {
    if base_addr == 0 || (base_addr & (TDMA_RING_ALIGN - 1)) != 0 {
        return false;
    }
    if base_addr.checked_add(TDMA_RING_BYTES).is_none() {
        return false;
    }
    let off = base_addr & 0x1FFF_FFFF;
    let off_end = match off.checked_add(TDMA_RING_BYTES) {
        Some(end) if end <= 0x2000_0000 => end,
        _ => return false,
    };
    off >= TDMA_DP_ARENA_FORBIDDEN_OFF_END || off_end <= TDMA_DP_ARENA_FORBIDDEN_OFF_START
}

const _: () = {
    assert!(TDMA_RING_BYTES == 0x8000);
    assert!(TDMA_DP_ARENA_FORBIDDEN_OFF_END - TDMA_DP_ARENA_FORBIDDEN_OFF_START == 0x0004_0000);
    // Valid S3 rings and SRAM test rings must pass.
    assert!(tdma_ring_base_avoids_s4_s5(0x840E_0000));
    assert!(tdma_ring_base_avoids_s4_s5(0x840F_0000));
    assert!(tdma_ring_base_avoids_s4_s5(0x3E82_0000));
    assert!(tdma_ring_base_avoids_s4_s5(0x3E83_0000));
    // S4/S5 aliases and boundary straddlers must fail closed.
    assert!(!tdma_ring_base_avoids_s4_s5(0));
    assert!(!tdma_ring_base_avoids_s4_s5(0x840E_0020));
    assert!(!tdma_ring_base_avoids_s4_s5(0x840F_C000));
    assert!(!tdma_ring_base_avoids_s4_s5(0x8410_0000));
    assert!(!tdma_ring_base_avoids_s4_s5(0x8411_0000));
    assert!(!tdma_ring_base_avoids_s4_s5(0x4410_0000));
    assert!(!tdma_ring_base_avoids_s4_s5(0x6410_0000));
    assert!(!tdma_ring_base_avoids_s4_s5(0xA410_0000));
    assert!(!tdma_ring_base_avoids_s4_s5(0x8412_0000));
    assert!(!tdma_ring_base_avoids_s4_s5(0x8413_8000));
};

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

    /// Fallible ring initialization with `S4/S5` defense-in-depth validation.
    pub fn try_init<H: MmioOps + CacheOps>(&mut self, hal: &H) -> Result<(), TdmaError> {
        if !tdma_ring_base_avoids_s4_s5(self.base_addr)
            || (self.ring_id as usize) >= TDMA_RING_COUNT
        {
            return Err(TdmaError::InvalidRing);
        }
        self.sw_idx = 0;
        hal.write32(
            tdma_tx_base_ptr(self.ring_id as u32),
            self.base_addr & 0x1FFF_FFFF,
        );
        hal.write32(tdma_tx_cpu_idx(self.ring_id as u32), 0);
        hal.fence_rw();
        Ok(())
    }

    /// Fallible ring initialization (`W1-m14`): propagates `TdmaError::InvalidRing`
    /// instead of silently discarding validation failures.
    #[must_use]
    pub fn init<H: MmioOps + CacheOps>(&mut self, hal: &H) -> Result<(), TdmaError> {
        self.try_init(hal)
    }

    /// Enqueue one 32-byte TX descriptor if ring has free space.
    pub fn submit<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        buf_addr: u32,
        pkt_len: u16,
        fport: u8,
    ) -> Result<u32, TdmaError> {
        if !tdma_ring_base_avoids_s4_s5(self.base_addr)
            || (self.ring_id as usize) >= TDMA_RING_COUNT
            || self.sw_idx >= TDMA_RING_ENTRIES
        {
            return Err(TdmaError::InvalidRing);
        }
        let raw_dma_idx = hal.read32(tdma_tx_dma_idx(self.ring_id as u32));
        if raw_dma_idx == u32::MAX {
            return Err(TdmaError::InvalidRing);
        }
        let dma_idx = raw_dma_idx & TDMA_RING_MASK;
        let slot = self.sw_idx & TDMA_RING_MASK;
        let next = (slot.wrapping_add(1)) & TDMA_RING_MASK;
        if next == dma_idx {
            self.full_drops = self.full_drops.wrapping_add(1);
            return Err(TdmaError::RingFull);
        }

        let desc_addr = self.base_addr.wrapping_add(slot * TDMA_DESC_BYTES);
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
        if (self.ring_id as usize) >= TDMA_RING_COUNT || self.sw_idx >= TDMA_RING_ENTRIES {
            return false;
        }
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

    /// Fallible dual-ring initialization (`W1-m14`): validates both ring bases and IDs
    /// before touching MMIO so a bad ring1 never leaves ring0 half-configured.
    #[must_use]
    pub fn init<H: MmioOps + CacheOps>(&mut self, hal: &H) -> Result<(), TdmaError> {
        if !tdma_ring_base_avoids_s4_s5(self.rings[0].base_addr)
            || !tdma_ring_base_avoids_s4_s5(self.rings[1].base_addr)
            || (self.rings[0].ring_id as usize) >= TDMA_RING_COUNT
            || (self.rings[1].ring_id as usize) >= TDMA_RING_COUNT
        {
            return Err(TdmaError::InvalidRing);
        }
        self.rings[0].init(hal)?;
        self.rings[1].init(hal)?;
        Ok(())
    }

    pub fn init_all<H: MmioOps + CacheOps>(&mut self, hal: &H) {
        let _ = self.init(hal);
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

    #[test]
    fn tdma_s4_s5_guard_and_s3_valid_rings() {
        let hal = MockTdmaHal::new(true);
        // Valid S3 dual-ring bases succeed and program masked 29-bit DMA addresses.
        let mut s3_r0 = TdmaTxRing::new(0, 0x840E_0000);
        let mut s3_r1 = TdmaTxRing::new(1, 0x840F_0000);
        assert_eq!(s3_r0.try_init(&hal), Ok(()));
        assert_eq!(s3_r1.try_init(&hal), Ok(()));
        assert_eq!(hal.read32(tdma_tx_base_ptr(0)), 0x040E_0000);
        assert_eq!(hal.read32(tdma_tx_base_ptr(1)), 0x040F_0000);
        assert_eq!(s3_r0.submit(&hal, 0x4400_2000, 128, 2), Ok(1));
        assert_eq!(s3_r1.submit(&hal, 0x4400_3000, 128, 2), Ok(1));

        // Forbidden / misaligned / straddling / aliased bases fail closed with zero MMIO writes.
        let bad_bases = [
            0u32,
            0x840E_0020, // unaligned (not 64B)
            0x840F_C000, // tail spills into S4 (0x8410_4000)
            0x8410_0000, // S4 cached
            0x8411_0000, // S4 + 64 KiB cached
            0x4410_0000, // S4 uncached alias
            0x6410_0000, // S4 29-bit alias
            0xA410_0000, // S4 29-bit alias
            0x8412_0000, // S5 guardband
            0x8413_8000, // S5 end-aligned
            0xFFFF_C000, // 32-bit overflow
            0x9FFF_C000, // 29-bit boundary straddle
        ];
        for &bad in &bad_bases {
            let hal_bad = MockTdmaHal::new(true);
            let mut ring = TdmaTxRing::new(0, bad);
            assert_eq!(tdma_ring_base_avoids_s4_s5(bad), false, "bad={bad:#x}");
            assert_eq!(ring.try_init(&hal_bad), Err(TdmaError::InvalidRing), "bad={bad:#x}");
            assert_eq!(ring.init(&hal_bad), Err(TdmaError::InvalidRing), "bad={bad:#x}");
            assert_eq!(ring.submit(&hal_bad, 0x4400_2000, 64, 1), Err(TdmaError::InvalidRing), "bad={bad:#x}");
            assert_eq!(ring.sw_idx, 0, "sw_idx mutated for bad={bad:#x}");
            assert!(hal_bad.regs.borrow().is_empty(), "MMIO polluted for bad={bad:#x}");
        }

        // Out-of-range ring_id (>= 2) fails closed with zero MMIO writes.
        let hal_oob = MockTdmaHal::new(true);
        let mut oob_ring = TdmaTxRing::new(2, 0x840E_0000);
        assert_eq!(oob_ring.try_init(&hal_oob), Err(TdmaError::InvalidRing));
        assert_eq!(oob_ring.init(&hal_oob), Err(TdmaError::InvalidRing));
        assert_eq!(oob_ring.submit(&hal_oob, 0x4400_2000, 64, 1), Err(TdmaError::InvalidRing));
        assert!(hal_oob.regs.borrow().is_empty());

        // TdmaScheduler::init atomically rejects bad ring1 without writing ring0 MMIO.
        let hal_sched_bad = MockTdmaHal::new(true);
        let mut sched_bad = TdmaScheduler::new(0x840E_0000, 0x8410_0000);
        assert_eq!(sched_bad.init(&hal_sched_bad), Err(TdmaError::InvalidRing));
        assert!(hal_sched_bad.regs.borrow().is_empty());

        let hal_sched_ok = MockTdmaHal::new(true);
        let mut sched_ok = TdmaScheduler::new(0x840E_0000, 0x840F_0000);
        assert_eq!(sched_ok.init(&hal_sched_ok), Ok(()));
        assert_eq!(hal_sched_ok.read32(tdma_tx_base_ptr(0)), 0x040E_0000);
        assert_eq!(hal_sched_ok.read32(tdma_tx_base_ptr(1)), 0x040F_0000);
    }

    #[test]
    fn tdma_poisoned_sw_idx_fails_closed_without_s4_write() {
        // W1-T12 DSH M1: mutating `pub sw_idx >= TDMA_RING_ENTRIES` on a valid S3 ring
        // (e.g. 0x840F_0000 + 0x1000 * 32 = 0x8411_0000 inside DP_Arena S4) MUST fail
        // closed with InvalidRing and ZERO MMIO writes.
        for &bad_idx in &[
            TDMA_RING_ENTRIES,
            TDMA_RING_ENTRIES + 1,
            0x1000,
            0x1001,
            0x2000,
            u32::MAX,
        ] {
            let hal = MockTdmaHal::new(true);
            let mut ring = TdmaTxRing::new(1, 0x840F_0000);
            ring.sw_idx = bad_idx;
            assert!(!ring.is_idle(&hal), "bad_idx={bad_idx:#x}");
            assert_eq!(
                ring.submit(&hal, 0x4400_2000, 128, 2),
                Err(TdmaError::InvalidRing),
                "bad_idx={bad_idx:#x}"
            );
            assert_eq!(ring.sw_idx, bad_idx, "sw_idx mutated for bad_idx={bad_idx:#x}");
            assert_eq!(ring.submitted, 0);
            assert_eq!(ring.full_drops, 0);
            assert!(hal.regs.borrow().is_empty(), "S4/MMIO written for bad_idx={bad_idx:#x}");
        }

        // Out-of-range ring_id on is_idle & TdmaScheduler::init also fails closed atomically.
        let hal_id = MockTdmaHal::new(true);
        let mut sched = TdmaScheduler::new(0x840E_0000, 0x840F_0000);
        sched.rings[1].ring_id = 2;
        assert!(!sched.rings[1].is_idle(&hal_id));
        assert_eq!(sched.init(&hal_id), Err(TdmaError::InvalidRing));
        assert!(hal_id.regs.borrow().is_empty());
    }
}
