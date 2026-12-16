//! Host Adaptor DMA ring state machine (NPU <-> ARM host, 512-entry rings).
//!
//! Reference: `ClankerNPU/npu_hostadpt.c`.

use npu_hal_iface::{regs, CacheOps, DmaRingOps, MmioOps};

pub const HOSTADPT_RING_SIZE: u32 = 512;
pub const HOSTADPT_BUFFER_LEN: u16 = 1792;
pub const HOSTADPT_DESC_STRIDE: u32 = 24;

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

    /// Non-blocking init step: returns `Ok(true)` once host programmed RX DMA pointer.
    pub fn try_init<H: MmioOps + CacheOps>(&mut self, hal: &H) -> bool {
        let rx_ptr = hal.read32(regs::HOSTADPT_RX_DMA_PTR);
        if rx_ptr == 0 {
            return false;
        }
        let tx_ptr = hal.read32(regs::HOSTADPT_TX_DMA_PTR);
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
        let idx = hal.read32(dma_idx_reg) % HOSTADPT_RING_SIZE;
        let check_idx = (idx + 2) % HOSTADPT_RING_SIZE;

        let check_w0 = hal.ring_read_word(ring_base.wrapping_add(check_idx * HOSTADPT_DESC_STRIDE));
        if (check_w0 & 1) != 0 {
            let b = band as usize;
            if let Some(c) = self.ring_full_drops.get_mut(b) {
                *c = c.wrapping_add(1);
            }
            // Match C driver kick on full ring
            let prev = if idx != 0 {
                idx - 1
            } else {
                HOSTADPT_RING_SIZE - 1
            };
            hal.write32(dma_idx_reg, prev);
            hal.write32(dma_idx_reg, idx);
            return Err(HostAdptError::RingFull);
        }

        let desc_addr = ring_base.wrapping_add(idx * HOSTADPT_DESC_STRIDE);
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

        if !hal.dma_copy(3, meta.buf_addr, dst_buf, dma_len) {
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
