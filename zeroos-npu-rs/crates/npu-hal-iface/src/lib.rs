#![no_std]
#![forbid(unsafe_code)]

//! Unified zero-cost HAL trait contract for ZeroOS-NPU-rs (AN7581 8-Hart NPU).
//!
//! Converged from Wave 1 (Neon 2 / Neon 4 / Neon 5) so `an7581-npu-hal`,
//! `npu-qos-aqm`, `npu-eagle-wifi`, `npu-ppe-bridge`, `npu-tunnel-acl`,
//! `npu-supervisor`, `npu-runtime`, and host simulation tests share one
//! canonical `#![no_std]` + `#![forbid(unsafe_code)]` interface.

use core::ops::{Deref, DerefMut};

/// Cache line size on AN7581 Andes N25F / RV32IMC cores (bytes).
pub const DCACHE_LINE_BYTES: u32 = 64;

/// Eagle PCIe HIF0 MMIO window `[EAGLE_HIF0_LO, EAGLE_HIF0_HI)`.
pub const EAGLE_HIF0_LO: u32 = 0x2000_0000;
pub const EAGLE_HIF0_HI: u32 = 0x2400_0000;

/// Eagle PCIe HIF1 MMIO window `[EAGLE_HIF1_LO, EAGLE_HIF1_HI)`.
pub const EAGLE_HIF1_LO: u32 = 0x2800_0000;
pub const EAGLE_HIF1_HI: u32 = 0x2C00_0000;

/// Upper physical address limit for NPU DMA/descriptor pointers.
pub const EAGLE_NPU_ADDR_LIMIT: u32 = 0xC000_0000;

/// Hardware mutex register block base (`npu_regs.h`: `HW_MUTEX_BASE`).
pub const HW_MUTEX_BASE: u32 = 0x1EC0_3000;

/// Maximum number of hardware mutexes on AN7581 (`HW_MUTEX_OFF_MASK = 0x7C`).
pub const HW_MUTEX_COUNT: u8 = 32;

/// Well-known hardware mutex IDs used by Eagle Wi-Fi datapath (`npu_mutex.c` / `npu_wifi_eagle.c`).
pub mod hw_mutex_id {
    pub const TX_TOKEN_ALLOC: u8 = 3;
    pub const TX_TOKEN_FREE: u8 = 4;
    pub const EAGLE_TXQ: u8 = 10;
    pub const RX_BUFID_ALLOC: u8 = 12;
    pub const RX_BUFID_FREE: u8 = 13;
    pub const MSDU_PG_BITMAP: u8 = 19;
}

/// AN7581 hardware register and fixed memory window constants (verified against `npu_regs.h`).
pub mod regs {
    pub const MAX_CORE_NUM: u8 = 8;

    // SoC identification
    pub const CHIP_ID_REG: u32 = 0x1FB0_0064;
    pub const CHIP_VARIANT_REG: u32 = 0x1FB0_0284;

    // NPU MIB registers (0x1EC0C140 + n * 4)
    pub const NPU_MIB_BASE: u32 = 0x1EC0_C000;
    #[inline(always)]
    pub const fn npu_mib(n: u32) -> u32 {
        NPU_MIB_BASE + 0x140 + (n << 2)
    }

    pub const NPU_MIB_AQM: u32 = npu_mib(13);
    pub const NPU_MIB_FAULT_INJECT: u32 = npu_mib(14);
    pub const NPU_MIB_W3_SELFHEAL_CTL: u32 = npu_mib(15);
    pub const NPU_MIB_W3_SELFHEAL_STATUS: u32 = npu_mib(16);
    pub const NPU_MIB_FT_CAP: u32 = npu_mib(17);
    pub const NPU_MIB_FT_CMD_PHYS: u32 = npu_mib(18);
    pub const NPU_MIB_FT_DOORBELL: u32 = npu_mib(19);
    pub const NPU_MIB_FT_ACK: u32 = npu_mib(20);
    pub const NPU_MIB_TUN_CMD: u32 = npu_mib(22);
    // MIB23 is stock reserved — NEVER read or write.
    pub const NPU_MIB_TUN_CAP: u32 = npu_mib(24);
    pub const NPU_MIB_TUN_ACK5: u32 = npu_mib(25);
    pub const NPU_MIB_TUN_ACK7: u32 = npu_mib(26);
    pub const NPU_MIB_TUN_ACK0: u32 = npu_mib(27);
    pub const NPU_MIB_FT_STATE: u32 = npu_mib(28);
    pub const NPU_MIB_FT_COUNTERS: u32 = npu_mib(29);
    /// ABI v2 reserved control register (DP_Arena / extended features).
    pub const NPU_MIB_V2_EXT: u32 = npu_mib(30);

    // NPU Debug CSR (live PC/SP/RA per core)
    pub const NPU_DEBUG_BASE: u32 = 0x1EC0_5000;
    #[inline(always)]
    pub const fn npu_csr_pc(core: u8) -> u32 {
        NPU_DEBUG_BASE + ((core as u32) * 0x100)
    }
    #[inline(always)]
    pub const fn npu_csr_sp(core: u8) -> u32 {
        NPU_DEBUG_BASE + ((core as u32) * 0x100) + 0x04
    }
    #[inline(always)]
    pub const fn npu_csr_ra(core: u8) -> u32 {
        NPU_DEBUG_BASE + ((core as u32) * 0x100) + 0x08
    }

    // Mailbox queues
    pub const NPU_MBOX_BASE: u32 = 0x1EC0_C000;
    #[inline(always)]
    pub const fn mbq_ctrl0(q: u32) -> u32 {
        NPU_MBOX_BASE + 0x030 + (q * 0x10)
    }
    #[inline(always)]
    pub const fn mbq_ctrl1(q: u32) -> u32 {
        NPU_MBOX_BASE + 0x034 + (q * 0x10)
    }
    #[inline(always)]
    pub const fn mbq_ctrl2(q: u32) -> u32 {
        NPU_MBOX_BASE + 0x038 + (q * 0x10)
    }
    #[inline(always)]
    pub const fn mbq_ctrl3(q: u32) -> u32 {
        NPU_MBOX_BASE + 0x03C + (q * 0x10)
    }
    pub const MBQ_FASTTAB: u32 = 5;
    pub const MBQ_OPERATOR: u32 = 6;
    pub const MBQ_NOTIFY: u32 = 8;
    pub const MFUNC_NOTIFY: u32 = 2;

    // PLIC
    pub const PLIC_CLAIM_REG: u32 = 0x0C20_0004;
    pub const PLIC_MAX_SOURCE: u32 = 192;
    pub const MCAUSE_MACHINE_EXT_IRQ: u32 = 0x8000_000B;

    // Bridge registers (8 channels on AN7581)
    pub const BRIDGE_BASE_PKT_BUF: u32 = 0x1EC1_2008;
    pub const BRIDGE_CFG_REG: u32 = 0x1EC1_2010;
    pub const BRIDGE_INIT_TRIG: u32 = 0x1EC1_2018;
    pub const BRIDGE_CH_CREDIT_BASE: u32 = 0x1EC1_2050;
    pub const BRIDGE_CH_EGRESS_BASE: u32 = 0x1EC1_2100;
    pub const BRIDGE_CH_STATUS_BASE: u32 = 0x1EC1_2210;
    pub const BRIDGE_DBG_RESET: u32 = 0x1EC1_2370;

    // DMA copy engine
    pub const DMA_COPY_BASE: u32 = 0x1FB3_0000;
    #[inline(always)]
    pub const fn dma_copy_src(ch: u32) -> u32 {
        DMA_COPY_BASE + ch * 16
    }
    #[inline(always)]
    pub const fn dma_copy_dst(ch: u32) -> u32 {
        DMA_COPY_BASE + ch * 16 + 4
    }
    #[inline(always)]
    pub const fn dma_copy_ctrl(ch: u32) -> u32 {
        DMA_COPY_BASE + ch * 16 + 8
    }
    pub const DMA_COPY_STATUS: u32 = DMA_COPY_BASE + 0x204;

    // Host adaptor
    pub const NPU_HOSTADPT_BASE: u32 = 0x1EC0_D100;
    pub const HOSTADPT_TX_DMA_PTR: u32 = 0x1EC0_D180;
    pub const HOSTADPT_RX_DMA_PTR: u32 = 0x1EC0_D190;
    #[inline(always)]
    pub const fn hostadpt_rx_dma_idx(r: u32) -> u32 {
        NPU_HOSTADPT_BASE + 0x088 + (r * 0x10)
    }

    // Fixed Data SRAM windows (strictly < 0x3E908000)
    pub const DATA_SRAM_BASE: u32 = 0x3E90_0000;
    pub const DATA_SRAM_SIZE: u32 = 0x8000;
    pub const OP_SCRATCH_BASE: u32 = 0x3E90_4000;
    pub const OP_SCRATCH_END: u32 = 0x3E90_6000;
    pub const SRAM_GUARD1_BASE: u32 = 0x3E90_6000;
    pub const SRAM_GUARD1_SIZE: u32 = 0x0800;
    pub const SRAM_GUARD_CANARY: u32 = 0xA5A5_A5A5;
    pub const NDBG_BASE_FIXED: u32 = 0x3E90_6800;
    pub const W3_BASE: u32 = 0x3E90_7800;
    pub const W3_SIZE: u32 = 0x0800;
    pub const DATA_SRAM_ALIAS_BASE: u32 = 0x3E90_8000;

    // Fixed DRAM windows (physical & uncached alias = phys - 0x40000000)
    pub const DRAM_WINDOW_BASE: u32 = 0x8400_0000;
    pub const DRAM_WINDOW_END: u32 = 0x8420_0000;
    pub const DP_ARENA_BASE: u32 = 0x8404_0000;
    pub const DP_ARENA_END: u32 = 0x8414_0000;
    pub const DP_ARENA_SIZE: u32 = DP_ARENA_END - DP_ARENA_BASE;
    pub const OP_SLOT_BASE: u32 = 0x8418_0000;
    pub const OP_SLOT_SIZE: u32 = 0x8000;
    pub const OP_SLOT_COUNT: usize = 4;
    pub const OP_SLOT_END: u32 = 0x841A_0000;
    pub const TLM_RING_BASE: u32 = 0x841A_0000;
    pub const TLM_RING_SIZE: u32 = 0x4000;
    pub const TLM_RING_END: u32 = 0x841A_4000;
    pub const TR471_BASE: u32 = 0x841A_4000;
    pub const TR471_SIZE: u32 = 0x1000;
    pub const TR471_END: u32 = 0x841A_5000;
    pub const FASTTAB_PHYS: u32 = 0x841A_7400;
    pub const FASTTAB_BASE: u32 = 0x441A_7400;
    pub const FASTTAB_SIZE: u32 = 0x4000;
    pub const TLM_CTL_PHYS: u32 = 0x841A_B400;
    pub const TLM_CTL_BASE: u32 = 0x441A_B400;
    pub const TLM_LANE_PHYS: u32 = 0x841A_B800;
    pub const TLM_LANE_BASE: u32 = 0x441A_B800;
    pub const NPU_ADDR_MASK: u32 = 0x4000_0000;
}

const _: () = {
    assert!(regs::W3_BASE + regs::W3_SIZE == regs::DATA_SRAM_ALIAS_BASE);
    assert!(regs::DP_ARENA_BASE >= regs::DRAM_WINDOW_BASE);
    assert!(regs::DP_ARENA_END <= regs::OP_SLOT_BASE);
    assert!(
        regs::OP_SLOT_BASE + (regs::OP_SLOT_COUNT as u32) * regs::OP_SLOT_SIZE
            == regs::OP_SLOT_END
    );
    assert!(regs::OP_SLOT_END == regs::TLM_RING_BASE);
    assert!(regs::TLM_RING_END == regs::TR471_BASE);
    assert!(regs::TR471_END <= regs::DRAM_WINDOW_END);
};

/// Validated Eagle PCIe HIF MMIO base address (`npu_eagle_gate.h`: `eagle_gate_addr_ok`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HifMmioBase {
    hif: u8,
    addr: u32,
}

impl HifMmioBase {
    #[inline(always)]
    pub const fn new(hif: u8, addr: u32) -> Option<Self> {
        let (lo, hi) = match hif {
            0 => (EAGLE_HIF0_LO, EAGLE_HIF0_HI),
            1 => (EAGLE_HIF1_LO, EAGLE_HIF1_HI),
            _ => return None,
        };
        if addr == 0 || (addr & 3) != 0 || addr > 0xFFFF_FFF7 {
            return None;
        }
        if addr < lo || addr + 8 >= hi {
            return None;
        }
        Some(Self { hif, addr })
    }

    #[inline(always)]
    pub const fn hif(self) -> u8 {
        self.hif
    }

    #[inline(always)]
    pub const fn addr(self) -> u32 {
        self.addr
    }

    #[inline(always)]
    pub const fn offset(self, off: u32) -> Option<u32> {
        if (off & 3) != 0 {
            return None;
        }
        let hi = if self.hif == 0 {
            EAGLE_HIF0_HI
        } else {
            EAGLE_HIF1_HI
        };
        match self.addr.checked_add(off) {
            Some(a) if a <= 0xFFFF_FFFB && a + 4 <= hi => Some(a),
            _ => None,
        }
    }
}

/// 32-bit MMIO register access abstraction.
pub trait MmioOps {
    fn read32(&self, addr: u32) -> u32;
    fn write32(&self, addr: u32, val: u32);

    #[inline(always)]
    fn read16(&self, addr: u32) -> u16 {
        let aligned = addr & !3u32;
        let shift = (addr & 2u32) << 3;
        ((self.read32(aligned) >> shift) & 0xFFFF) as u16
    }

    #[inline(always)]
    fn write16(&self, addr: u32, val: u16) {
        let aligned = addr & !3u32;
        let shift = (addr & 2u32) << 3;
        let cur = self.read32(aligned) & !(0xFFFFu32 << shift);
        self.write32(aligned, cur | ((val as u32) << shift));
    }

    #[inline(always)]
    fn read8(&self, addr: u32) -> u8 {
        let aligned = addr & !3u32;
        let shift = (addr & 3u32) << 3;
        ((self.read32(aligned) >> shift) & 0xFF) as u8
    }

    #[inline(always)]
    fn write8(&self, addr: u32, val: u8) {
        let aligned = addr & !3u32;
        let shift = (addr & 3u32) << 3;
        let cur = self.read32(aligned) & !(0xFFu32 << shift);
        self.write32(aligned, cur | ((val as u32) << shift));
    }

    #[inline(always)]
    fn rmw32(&self, addr: u32, clear_mask: u32, set_mask: u32) -> u32 {
        let next = (self.read32(addr) & !clear_mask) | set_mask;
        self.write32(addr, next);
        next
    }
}

/// Memory ordering and AN7581 vendor D-cache maintenance operations (`0xFC2`).
pub trait CacheOps {
    fn fence_rw(&self);

    #[inline(always)]
    fn fence_r(&self) {
        self.fence_rw();
    }

    #[inline(always)]
    fn rmb(&self) {
        self.fence_r();
    }

    #[inline(always)]
    fn wmb(&self) {
        self.fence_rw();
    }

    fn dcache_inv_line_0xfc2(&self, addr: u32);

    #[inline(always)]
    fn dcache_inv_range(&self, addr: u32, len: u32) {
        if len == 0 {
            return;
        }
        let mut cur = addr & !(DCACHE_LINE_BYTES - 1);
        let end = addr.saturating_add(len);
        while cur < end {
            self.dcache_inv_line_0xfc2(cur);
            match cur.checked_add(DCACHE_LINE_BYTES) {
                Some(next) => cur = next,
                None => break,
            }
        }
        self.fence_rw();
    }
}

/// 32-bit cycle counter (`mcycle` CSR on RV32).
pub trait CycleCounter {
    fn mcycle(&self) -> u32;

    #[inline(always)]
    fn cpu_clock_mhz(&self) -> u32 {
        800
    }
}

/// Hart identity and cluster topology provider (`mhartid` CSR).
pub trait HartInfo {
    fn hart_id(&self) -> u8;

    #[inline(always)]
    fn max_cores(&self) -> u8 {
        regs::MAX_CORE_NUM
    }
}

/// Statically-bound compile-time hart identity.
pub trait StaticHartInfo: HartInfo {
    const HART_ID: u8;
}

/// Typed RAII guard for a hardware mutex protecting inner state `T` (`HwMutex<ID, HART_MASK, T>`).
pub trait TypedHwMutexGuard<T>: Deref<Target = T> + DerefMut {
    fn release(self);
}

/// RAII guard returned by `HwMutexOps`. Dropping the guard releases the hardware mutex.
pub trait HwMutexGuard {
    fn mutex_id(&self) -> u8;

    #[inline(always)]
    fn owner_hart(&self) -> u8 {
        0
    }

    #[inline(always)]
    fn unlock(self)
    where
        Self: Sized,
    {
        drop(self);
    }
}

/// Hardware mutex operations (`HW_MUTEX_BASE = 0x1EC0_3000`).
pub trait HwMutexOps {
    type Guard<'a>: HwMutexGuard
    where
        Self: 'a;

    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>>;

    #[inline(always)]
    fn lock(&self, id: u8) -> Self::Guard<'_> {
        loop {
            if let Some(g) = self.try_lock(id) {
                return g;
            }
            core::hint::spin_loop();
        }
    }
}

/// Zero-overhead abstraction over fixed-length uncached DMA descriptor slices.
pub trait DmaSliceOps {
    fn ring_len(&self) -> usize;
    fn read_word(&self, index: usize) -> Option<u32>;
    fn write_word(&mut self, index: usize, val: u32) -> bool;
    fn doorbell(&mut self, reg_addr: u32, idx: u32);
}

/// Unified DMA descriptor ring, doorbell, and copy engine operations (Eagle + HostAdaptor).
pub trait DmaRingOps {
    fn ring_read_didx(&self, _base: u32) -> u32 {
        0
    }
    fn ring_read_cidx(&self, _base: u32) -> u32 {
        0
    }
    fn ring_write_cidx(&self, _base: u32, _cidx: u32) {}
    fn ring_kick_reg(&self, _kick_reg: u32, _idx: u32) {}
    fn ring_read_word(&self, _addr: u32) -> u32 {
        0
    }
    fn ring_write_word(&self, _addr: u32, _val: u32) {}
    fn dma_copy(&self, _channel: u32, _src: u32, _dst: u32, _len: u32) -> bool {
        false
    }
}

/// Convenience supertrait bundling all NPU HAL capabilities required by ZeroOS-NPU-rs crates.
pub trait NpuHal: MmioOps + CacheOps + CycleCounter + HartInfo + HwMutexOps + DmaRingOps {}

impl<T> NpuHal for T where
    T: MmioOps + CacheOps + CycleCounter + HartInfo + HwMutexOps + DmaRingOps
{
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockHart;
    impl HartInfo for MockHart {
        fn hart_id(&self) -> u8 {
            Self::HART_ID
        }
    }
    impl StaticHartInfo for MockHart {
        const HART_ID: u8 = 2;
    }

    #[test]
    fn hart_info_default_matches_const() {
        let h = MockHart;
        assert_eq!(h.hart_id(), 2);
        assert_eq!(MockHart::HART_ID, 2);
        assert_eq!(h.max_cores(), 8);
    }
}
