//! Host Adaptor DMA ring state machine (NPU <-> ARM host, 512-entry rings).
//!
//! Reference: `ClankerNPU/npu_hostadpt.c`.

use npu_hal_iface::{regs, CacheOps, DmaRingOps, MmioOps};

pub const HOSTADPT_RING_SIZE: u32 = 512;
pub const HOSTADPT_IN_RING_MAX: u32 = 2_048;
pub const HOSTADPT_BUFFER_LEN: u16 = 1792;
pub const HOSTADPT_DESC_STRIDE: u32 = 24;
pub const HOSTADPT_OUT_RING_BYTES: u32 = HOSTADPT_RING_SIZE * HOSTADPT_DESC_STRIDE;
pub const HOSTADPT_IN_DESC_STRIDE: u32 = 208;

/// NPU private DRAM low slice (firmware + 8x16 KiB stacks): offset `[0x0400_0000, 0x0404_0000)`.
pub const NPU_PRIV_DRAM_LO_START: u32 = 0x0400_0000;
pub const NPU_PRIV_DRAM_LO_END: u32 = 0x0404_0000;
/// NPU private DRAM high slice (`FT_CMD_WIN` `0x0414_0000..0x0418_0000` + AOT/control/BSS `0x0418_0000..0x0420_0000`).
pub const NPU_PRIV_DRAM_HI_START: u32 = 0x0414_0000;
pub const NPU_PRIV_DRAM_HI_END: u32 = 0x0420_0000;

/// Validates a host-programmed RX descriptor destination buffer (`dst_buf`) before GDMA copy:
/// - Non-zero, not bus-hang sentinel (`u32::MAX`), within full 2 GiB physical DRAM
///   (`0x4000_0000..=0xFFFF_FFFF`) without `u32` wraparound or crossing the `0x8000_0000`
///   uncached/cached alias boundary.
/// - Must not overlap NPU private firmware/stacks (`0x8400_0000..0x8404_0000` / `0x4400_0000..0x4404_0000`)
///   or NPU private `FT_CMD_WIN`/AOT/control pages/BSS (`0x8414_0000..0x8420_0000` / `0x4414_0000..0x4420_0000`).
#[inline]
pub const fn hostadpt_dst_buf_ok(dst_buf: u32, len: u32) -> bool {
    if dst_buf == 0 || dst_buf == u32::MAX || len == 0 || dst_buf < 0x4000_0000 {
        return false;
    }
    let Some(end) = dst_buf.checked_add(len) else {
        return false;
    };
    if dst_buf < 0x8000_0000 && end > 0x8000_0000 {
        return false;
    }
    if (dst_buf < 0x8404_0000 && end > 0x8400_0000) || (dst_buf < 0x4404_0000 && end > 0x4400_0000) {
        return false;
    }
    if (dst_buf < 0x8420_0000 && end > 0x8414_0000) || (dst_buf < 0x4420_0000 && end > 0x4414_0000) {
        return false;
    }
    true
}

/// Validates a host-programmed HostAdaptor ring base pointer (low phys `< 0x4000_0000`,
/// uncached `0x4000_0000..0x8000_0000`, or cached `0x8000_0000..0xC000_0000`) across `len` bytes:
/// - Non-zero, not bus-hang sentinel (`u32::MAX`), 4-byte aligned, `< 0xC000_0000`, `len > 0`.
/// - Normalized 1 GiB alias span `[off, off + len)` must not wrap `0x4000_0000` and must not
///   overlap NPU private DRAM (`0x0400_0000..0x0404_0000` or `0x0414_0000..0x0420_0000`).
#[inline]
pub const fn hostadpt_ring_dma_ok(ptr: u32, len: u32) -> bool {
    if ptr == 0 || ptr == u32::MAX || (ptr & 3) != 0 || ptr >= 0xC000_0000 || len == 0 {
        return false;
    }
    let off = ptr & 0x3FFF_FFFF;
    let Some(off_end) = off.checked_add(len) else {
        return false;
    };
    if off_end > 0x4000_0000 {
        return false;
    }
    if off < NPU_PRIV_DRAM_LO_END && off_end > NPU_PRIV_DRAM_LO_START {
        return false;
    }
    if off < NPU_PRIV_DRAM_HI_END && off_end > NPU_PRIV_DRAM_HI_START {
        return false;
    }
    true
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum HostAdptError {
    NotReady,
    InvalidBand,
    RingFull,
    DmaFailed,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct HostFrameMeta {
    pub buf_addr: u32,
    pub pkt_len: u16,
    pub orig_len: u16,
    pub wcid: u16,
    pub amsdu: u8,
    pub fwd_type: u8,
    pub is_last: bool,
    pub info: u32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct HostAdaptor {
    pub tx_ring_base: u32,
    pub rx_ring_base: u32,
    pub ready: bool,
    pub submitted: [u32; 2],
    pub ring_full_drops: [u32; 2],
}

impl HostAdaptor {
    pub const fn new() -> Self {
        Self {
            tx_ring_base: 0,
            rx_ring_base: 0,
            ready: false,
            submitted: [0; 2],
            ring_full_drops: [0; 2],
        }
    }

    /// Non-blocking init step: returns `true` once host programmed valid OUT rings (`512 * 24` B)
    /// and (if configured) valid IN rings (`sz * 208` B). Rejects null, bus-hang (`u32::MAX`),
    /// unaligned pointers, alias wraparound, and overlaps with NPU private DRAM (`0x0400_0000..0x0404_0000`
    /// and `0x0414_0000..0x0420_0000`).
    pub fn try_init<H: MmioOps + CacheOps>(&mut self, hal: &H) -> bool {
        let rx_ptr = hal.read32(regs::HOSTADPT_RX_DMA_PTR);
        let tx_ptr = hal.read32(regs::HOSTADPT_TX_DMA_PTR);
        if !hostadpt_ring_dma_ok(rx_ptr, HOSTADPT_OUT_RING_BYTES)
            || !hostadpt_ring_dma_ok(tx_ptr, HOSTADPT_OUT_RING_BYTES)
        {
            return false;
        }
        let mut r = 0u32;
        while r < 2 {
            let in_base = hal.read32(regs::hostadpt_in_base_ptr(r));
            let in_sz = hal.read32(regs::hostadpt_in_max_cnt(r));
            if in_base == u32::MAX || in_sz == u32::MAX {
                return false;
            }
            if in_base != 0 || in_sz != 0 {
                if in_sz == 0 || in_sz > HOSTADPT_IN_RING_MAX {
                    return false;
                }
                let Some(in_bytes) = in_sz.checked_mul(HOSTADPT_IN_DESC_STRIDE) else {
                    return false;
                };
                if !hostadpt_ring_dma_ok(in_base, in_bytes) {
                    return false;
                }
            }
            r += 1;
        }
        self.tx_ring_base = (tx_ptr & 0x3FFF_FFFF) | regs::NPU_ADDR_MASK;
        self.rx_ring_base = (rx_ptr & 0x3FFF_FFFF) | regs::NPU_ADDR_MASK;
        self.ready = true;
        hal.fence_rw();
        true
    }

    /// Submit one frame to host out ring (band 0 or 1).
    /// Writes descriptor word 0 (carrying ready bit 0) strictly last after `fence_rw`.
    pub fn submit<H: MmioOps + CacheOps + DmaRingOps>(
        &mut self,
        hal: &H,
        band: u32,
        meta: &HostFrameMeta,
    ) -> Result<u32, HostAdptError> {
        if !self.ready {
            return Err(HostAdptError::NotReady);
        }
        if band > 1 {
            return Err(HostAdptError::InvalidBand);
        }
        let ring_base = if band == 0 {
            self.tx_ring_base
        } else {
            self.rx_ring_base
        };
        let dma_idx_reg = regs::hostadpt_rx_dma_idx(band);
        let raw_idx = hal.read32(dma_idx_reg);
        if raw_idx == u32::MAX {
            return Err(HostAdptError::DmaFailed);
        }
        let idx = raw_idx & (HOSTADPT_RING_SIZE - 1);
        let check_idx = (idx + 2) & (HOSTADPT_RING_SIZE - 1);

        let check_off = (check_idx << 4).wrapping_add(check_idx << 3);
        hal.rmb();
        let check_w0 = hal.ring_read_word(ring_base.wrapping_add(check_off));
        if (check_w0 & 1) != 0 {
            let b = band as usize;
            if let Some(c) = self.ring_full_drops.get_mut(b) {
                *c = c.wrapping_add(1);
            }
            // Match C driver kick on full ring (wmb prevents posted-write coalescing)
            let prev = if idx != 0 {
                idx - 1
            } else {
                HOSTADPT_RING_SIZE - 1
            };
            hal.write32(dma_idx_reg, prev);
            hal.wmb();
            hal.write32(dma_idx_reg, idx);
            hal.wmb();
            return Err(HostAdptError::RingFull);
        }

        let desc_off = (idx << 4).wrapping_add(idx << 3);
        let desc_addr = ring_base.wrapping_add(desc_off);
        let dst_buf = hal.ring_read_word(desc_addr + 12);
        let dma_len = if meta.pkt_len <= HOSTADPT_BUFFER_LEN {
            meta.pkt_len as u32
        } else {
            let capped = if meta.orig_len > HOSTADPT_BUFFER_LEN {
                HOSTADPT_BUFFER_LEN
            } else {
                meta.orig_len
            };
            capped as u32
        };

        if meta.buf_addr == 0
            || dma_len == 0
            || !hostadpt_dst_buf_ok(dst_buf, dma_len)
            || !hal.dma_copy(3, meta.buf_addr, dst_buf, dma_len)
        {
            return Err(HostAdptError::DmaFailed);
        }

        let w1 = (meta.wcid as u32)
            | (((meta.amsdu as u32) & 0x1F) << 16)
            | (((meta.fwd_type as u32) & 0x3F) << 26);
        let w0 = 1u32
            | (((meta.orig_len as u32) & 0x3FFF) << 1)
            | (((meta.pkt_len as u32) & 0x3FFF) << 15)
            | ((if meta.is_last { 1u32 } else { 0u32 }) << 29);

        hal.ring_write_word(desc_addr + 8, meta.info);
        hal.ring_write_word(desc_addr + 4, w1);
        hal.fence_rw();
        hal.ring_write_word(desc_addr, w0);
        hal.fence_rw();

        let next = if idx + 1 < HOSTADPT_RING_SIZE {
            idx + 1
        } else {
            0
        };
        hal.write32(dma_idx_reg, next);
        let b = band as usize;
        if let Some(c) = self.submitted.get_mut(b) {
            *c = c.wrapping_add(1);
        }
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::RefCell;
    use std::collections::BTreeMap;

    struct MockHostAdptHal {
        regs: RefCell<BTreeMap<u32, u32>>,
        ring: RefCell<BTreeMap<u32, u32>>,
        dma_calls: RefCell<u32>,
    }
    impl MockHostAdptHal {
        fn new() -> Self {
            Self {
                regs: RefCell::new(BTreeMap::new()),
                ring: RefCell::new(BTreeMap::new()),
                dma_calls: RefCell::new(0),
            }
        }
    }
    impl MmioOps for MockHostAdptHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.regs.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.regs.borrow_mut().insert(addr, val);
        }
    }
    impl CacheOps for MockHostAdptHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }
    impl DmaRingOps for MockHostAdptHal {
        fn ring_read_word(&self, addr: u32) -> u32 {
            *self.ring.borrow().get(&addr).unwrap_or(&0)
        }
        fn ring_write_word(&self, addr: u32, val: u32) {
            self.ring.borrow_mut().insert(addr, val);
        }
        fn dma_copy(&self, _ch: u32, _src: u32, _dst: u32, _len: u32) -> bool {
            *self.dma_calls.borrow_mut() += 1;
            true
        }
    }

    #[test]
    fn hostadpt_try_init_requires_both_ptrs_and_guards_submit() {
        let hal = MockHostAdptHal::new();
        let mut ha = HostAdaptor::new();

        // RX set without TX must not report ready.
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x0500_0000);
        assert!(!ha.try_init(&hal));

        // TX pointing into NPU private DRAM (0x0400_0000 or FT_CMD_WIN 0x0414_0000) must be rejected.
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x0400_0000);
        assert!(!ha.try_init(&hal));
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x0414_0000);
        assert!(!ha.try_init(&hal));

        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x0600_0000);
        assert!(ha.try_init(&hal));
        assert_eq!(ha.tx_ring_base, 0x4600_0000);
        assert_eq!(ha.rx_ring_base, 0x4500_0000);

        let meta = HostFrameMeta {
            buf_addr: 0x3E81_0000,
            pkt_len: 128,
            orig_len: 128,
            wcid: 7,
            amsdu: 0,
            fwd_type: 1,
            is_last: true,
            info: 0x55AA,
        };

        // Zero-length or null-src frame must fail without calling dma_copy.
        let mut zero_meta = meta;
        zero_meta.pkt_len = 0;
        zero_meta.orig_len = 0;
        assert_eq!(ha.submit(&hal, 0, &zero_meta), Err(HostAdptError::DmaFailed));
        let mut null_src = meta;
        null_src.buf_addr = 0;
        assert_eq!(ha.submit(&hal, 0, &null_src), Err(HostAdptError::DmaFailed));
        assert_eq!(*hal.dma_calls.borrow(), 0);

        // Set dst_buf for slot 511 and test wrap-around to 0.
        hal.write32(regs::hostadpt_rx_dma_idx(0), 511);
        let desc_511 = ha.tx_ring_base + 511 * HOSTADPT_DESC_STRIDE;
        hal.ring_write_word(desc_511 + 12, 0x4600_0000);
        assert_eq!(ha.submit(&hal, 0, &meta), Ok(0));
        assert_eq!(hal.read32(regs::hostadpt_rx_dma_idx(0)), 0);
        assert_eq!(*hal.dma_calls.borrow(), 1);
        assert_eq!(hal.ring_read_word(desc_511) & 1, 1);

        // Full ring check (idx=0 -> check_idx=2 has bit 0 set).
        hal.ring_write_word(ha.tx_ring_base + 2 * HOSTADPT_DESC_STRIDE, 1);
        assert_eq!(ha.submit(&hal, 0, &meta), Err(HostAdptError::RingFull));
        assert_eq!(ha.ring_full_drops[0], 1);
        assert_eq!(hal.read32(regs::hostadpt_rx_dma_idx(0)), 0);
    }

    #[test]
    fn hostadpt_bus_hang_alignment_idempotency_and_wrap_stress() {
        let hal = MockHostAdptHal::new();
        let mut ha = HostAdaptor::new();

        // Reject bus-hang (u32::MAX) and unaligned pointers.
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, u32::MAX);
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x0600_0000);
        assert!(!ha.try_init(&hal));
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x0500_0002);
        assert!(!ha.try_init(&hal));

        // Valid pointers succeed and repeated try_init is idempotent.
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x8500_0000);
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x0600_0000);
        assert!(ha.try_init(&hal));
        assert!(ha.try_init(&hal));
        assert_eq!(ha.tx_ring_base, 0x4600_0000);
        assert_eq!(ha.rx_ring_base, 0x4500_0000);

        let meta = HostFrameMeta {
            buf_addr: 0x3E81_0000,
            pkt_len: 256,
            orig_len: 256,
            wcid: 3,
            amsdu: 1,
            fwd_type: 2,
            is_last: true,
            info: 0x1234,
        };

        // Bus-hang DMA index sentinel must fail safely without corrupting ring.
        hal.write32(regs::hostadpt_rx_dma_idx(0), u32::MAX);
        assert_eq!(ha.submit(&hal, 0, &meta), Err(HostAdptError::DmaFailed));
        assert_eq!(*hal.dma_calls.borrow(), 0);

        // Continuous 1024-frame wraparound stress (2 full ring revolutions) with host draining.
        hal.write32(regs::hostadpt_rx_dma_idx(0), 0);
        for i in 0..1024u32 {
            let slot = i & (HOSTADPT_RING_SIZE - 1);
            let check_slot = (slot + 2) & (HOSTADPT_RING_SIZE - 1);
            // Simulate host having consumed check_slot
            hal.ring_write_word(ha.tx_ring_base + check_slot * HOSTADPT_DESC_STRIDE, 0);
            hal.ring_write_word(ha.tx_ring_base + slot * HOSTADPT_DESC_STRIDE + 12, 0x4600_0000 + slot * 4);
            let expected_next = (slot + 1) & (HOSTADPT_RING_SIZE - 1);
            assert_eq!(ha.submit(&hal, 0, &meta), Ok(expected_next));
        }
        assert_eq!(ha.submitted[0], 1024);
        assert_eq!(ha.ring_full_drops[0], 0);

        // Reject invalid / NPU-private / wraparound dst_buf before invoking dma_copy!
        let calls_before = *hal.dma_calls.borrow();
        hal.write32(regs::hostadpt_rx_dma_idx(0), 0);
        hal.ring_write_word(ha.tx_ring_base + 2 * HOSTADPT_DESC_STRIDE, 0);
        for bad_dst in [
            0u32,
            u32::MAX,
            0x1EC1_0000,
            0x3E80_0000,
            0x4400_0000,
            0x8400_1000,
            0x4413_FF80,
            0x4414_0000,
            0x8417_FF00,
            0x4418_0000,
            0x841A_7400,
            0x7FFF_FF80,
            0xFFFF_FF80,
        ] {
            hal.ring_write_word(ha.tx_ring_base + 12, bad_dst);
            assert_eq!(
                ha.submit(&hal, 0, &meta),
                Err(HostAdptError::DmaFailed),
                "bad dst_buf 0x{:08x} must be rejected",
                bad_dst
            );
        }
        assert_eq!(*hal.dma_calls.borrow(), calls_before);

        // 2 GiB streaming `page_pool` dst_bufs (`>= 0xC000_0000`) MUST succeed.
        for good_dst in [0xC000_0000u32, 0xC400_0000, 0xC414_0000, 0xF000_0000] {
            hal.write32(regs::hostadpt_rx_dma_idx(0), 0);
            hal.ring_write_word(ha.tx_ring_base + 12, good_dst);
            assert_eq!(ha.submit(&hal, 0, &meta), Ok(1));
        }
    }

    #[test]
    fn hostadpt_try_init_validates_out_and_in_ring_dma_spans() {
        let hal = MockHostAdptHal::new();
        let mut ha = HostAdaptor::new();

        // Valid OUT rings initially.
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x8500_0000);
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x8600_0000);

        // OUT ring spilling into FT_CMD_WIN (0x0414_0000) across 512 * 24 = 0x3000 bytes -> reject.
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x8413_E000);
        assert!(!ha.try_init(&hal));
        // OUT ring wrapping 1 GiB alias boundary -> reject.
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x7FFF_E000);
        assert!(!ha.try_init(&hal));

        // Restore valid OUT ring, test IN ring 0 (sz * 208 bytes).
        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x8600_0000);
        // IN ring pointing into FT_CMD_WIN -> reject.
        hal.write32(regs::hostadpt_in_base_ptr(0), 0x8414_0000);
        hal.write32(regs::hostadpt_in_max_cnt(0), 512);
        assert!(!ha.try_init(&hal));
        // IN ring spilling into FT_CMD_WIN across 512 * 208 = 0x1_A000 bytes -> reject.
        hal.write32(regs::hostadpt_in_base_ptr(0), 0x8413_0000);
        assert!(!ha.try_init(&hal));
        // IN ring oversized (> HOSTADPT_IN_RING_MAX) -> reject.
        hal.write32(regs::hostadpt_in_base_ptr(0), 0x8700_0000);
        hal.write32(regs::hostadpt_in_max_cnt(0), HOSTADPT_IN_RING_MAX + 1);
        assert!(!ha.try_init(&hal));
        // IN ring bus-hang sentinel -> reject.
        hal.write32(regs::hostadpt_in_max_cnt(0), u32::MAX);
        assert!(!ha.try_init(&hal));

        // Valid IN ring 0 (MT7996E Band 0 uses ndesc = 1024) -> succeed.
        hal.write32(regs::hostadpt_in_base_ptr(0), 0x8700_0000);
        hal.write32(regs::hostadpt_in_max_cnt(0), 1024);
        assert!(ha.try_init(&hal));
    }
}
