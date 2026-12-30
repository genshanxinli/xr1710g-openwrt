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

/// Hardware mutex offset mask (AN7581: 32 hardware mutexes, 4 bytes each).
pub const HW_MUTEX_OFF_MASK: u32 = 0x7C;

/// Hardware mutex status held bit (`HW_MUTEX_HELD`).
pub const HW_MUTEX_HELD: u32 = 0x0001_0000;

/// Maximum number of hardware mutexes on AN7581 (`HW_MUTEX_OFF_MASK = 0x7C`).
pub const HW_MUTEX_COUNT: u8 = 32;

/// Pure-safe Rust reference models for every surgical RV32IMC assembly microkernel
/// in `an7581-npu-hal`, used for bit-exact host unit testing and equivalence auditing.
pub mod ref_model {
    use super::{DCACHE_LINE_BYTES, HW_MUTEX_BASE, HW_MUTEX_OFF_MASK};

    #[inline(always)]
    pub const fn hw_mutex_hart_off(hart: u8) -> u32 {
        ((hart as u32) & 3) << 10
    }
    #[inline(always)]
    pub const fn hw_mutex_off(id: u8) -> u32 {
        ((id as u32) << 2) & HW_MUTEX_OFF_MASK
    }
    #[inline(always)]
    pub const fn hw_mutex_status_addr(hart: u8, id: u8) -> u32 {
        HW_MUTEX_BASE + hw_mutex_hart_off(hart) + hw_mutex_off(id)
    }
    #[inline(always)]
    pub const fn hw_mutex_acq_addr(id: u8) -> u32 {
        HW_MUTEX_BASE + 0x180 + hw_mutex_off(id)
    }
    #[inline(always)]
    pub const fn hw_mutex_rel_addr(hart: u8, id: u8) -> u32 {
        HW_MUTEX_BASE + 0x200 + hw_mutex_hart_off(hart) + hw_mutex_off(id)
    }
    #[inline(always)]
    pub const fn hw_mutex_acq_val(hart: u8) -> u32 {
        (((hart & 7) as u32) << 8) | 0x40
    }
    #[inline(always)]
    pub const fn hw_mutex_rel_val(hart: u8) -> u32 {
        ((hart & 7) as u32) << 8
    }
    #[inline(always)]
    pub const fn hw_mutex_status_owned(sts: u32, hart: u8) -> bool {
        ((sts >> 8) & 0x1FF) == (0x100 | ((hart & 7) as u32))
    }
    /// Exact line-address sequence visited by `npu_dcache_{inv,wb_inv}_range_*`.
    pub fn dcache_range_lines<F: FnMut(u32)>(addr: u32, len: u32, mut emit: F) -> bool {
        if len == 0 {
            return false;
        }
        let end = addr.saturating_add(len);
        let mut cur = addr & !(DCACHE_LINE_BYTES - 1);
        loop {
            emit(cur);
            match cur.checked_add(DCACHE_LINE_BYTES) {
                Some(next) if next < end => cur = next,
                _ => break,
            }
        }
        true
    }
    #[inline(always)]
    pub fn desc_copy_8w_ref(dst: &mut [u32; 8], src: &[u32; 8]) {
        dst.copy_from_slice(src);
    }
    #[inline(always)]
    pub fn desc_zero_8w_ref(dst: &mut [u32; 8]) {
        *dst = [0u32; 8];
    }
}

/// Pure-safe address-window and argument validation helpers shared with `an7581-npu-hal`.
pub mod bounds {
    use super::{DCACHE_LINE_BYTES, EAGLE_HIF0_HI, EAGLE_HIF0_LO, EAGLE_HIF1_HI, EAGLE_HIF1_LO};

    #[inline(always)]
    pub const fn hif_window(hif: u8) -> (u32, u32) {
        if hif == 0 {
            (EAGLE_HIF0_LO, EAGLE_HIF0_HI)
        } else {
            (EAGLE_HIF1_LO, EAGLE_HIF1_HI)
        }
    }

    #[inline(always)]
    pub const fn validate_hif_base(hif: u8, addr: u32) -> bool {
        if hif >= 2 || addr == 0 || (addr & 3) != 0 || addr > 0xFFFF_FFF7 {
            return false;
        }
        let (lo, hi) = hif_window(hif);
        addr >= lo && addr + 8 < hi
    }

    #[inline(always)]
    pub const fn validate_hif_reg(hif: u8, base: u32, offset: u32) -> Option<u32> {
        if hif >= 2 || (offset & 3) != 0 {
            return None;
        }
        let (_, hi) = hif_window(hif);
        let Some(target) = base.checked_add(offset) else {
            return None;
        };
        let Some(end) = target.checked_add(4) else {
            return None;
        };
        if end > hi {
            return None;
        }
        Some(target)
    }

    #[inline(always)]
    pub const fn validate_uncached_dma_slice(base: u32, words: usize, lo: u32, hi: u32) -> bool {
        if words == 0 || words > (u32::MAX as usize) / 4 || (base & 3) != 0 {
            return false;
        }
        let Some(byte_len) = (words as u32).checked_mul(4) else {
            return false;
        };
        let Some(end) = base.checked_add(byte_len) else {
            return false;
        };
        base >= lo && end <= hi
    }

    #[inline(always)]
    pub const fn validate_cached_dma_slot(base: u32, bytes: usize, lo: u32, hi: u32) -> bool {
        if bytes == 0 || bytes > u32::MAX as usize || (base & (DCACHE_LINE_BYTES - 1)) != 0 {
            return false;
        }
        let Some(end) = base.checked_add(bytes as u32) else {
            return false;
        };
        base >= lo && end <= hi
    }

    #[inline(always)]
    pub const fn validate_dma_copy_args(ch: u32, len: u32) -> bool {
        ch < 8 && len != 0 && len <= 0xFFFF
    }

    /// Validate a 4-byte aligned Eagle PCIe HIF0/HIF1 doorbell MMIO register address.
    #[inline(always)]
    pub const fn validate_doorbell_reg(addr: u32) -> bool {
        if addr == 0 || (addr & 3) != 0 {
            return false;
        }
        let Some(end) = addr.checked_add(4) else {
            return false;
        };
        (addr >= EAGLE_HIF0_LO && end <= EAGLE_HIF0_HI)
            || (addr >= EAGLE_HIF1_LO && end <= EAGLE_HIF1_HI)
    }
}

/// Well-known hardware mutex IDs used by Eagle Wi-Fi datapath (`npu_mutex.c` / `npu_wifi_eagle.c`).
pub mod hw_mutex_id {
    pub const TX_TOKEN_ALLOC: u8 = 3;
    pub const TX_TOKEN_FREE: u8 = 4;
    pub const EAGLE_TXQ: u8 = 10;
    pub const RX_BUFID_ALLOC: u8 = 12;
    pub const RX_BUFID_FREE: u8 = 13;
    pub const MSDU_PG_BITMAP: u8 = 19;
}

/// Dedicated AN7581 DMA copy engine channels (0..7), strictly 1 channel per hart/path
/// so concurrent harts never collide on channel registers or `DMA_COPY_STATUS` W1C bits.
pub mod dma_copy_ch {
    pub const HOST_IN: u32 = 0;
    pub const TX_BAND0: u32 = 1;
    pub const TX_BAND1: u32 = 2;
    pub const HOST_OUT: u32 = 3;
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
    /// Bounded poll limit for GDMA copy completion (65,536 ~= 82 us at 800 MHz).
    pub const DMA_COPY_POLL_LIMIT: u32 = 65_536;

    // PPE -> Wi-Fi returned RX buffer FIFO (PLIC 95 on AN7581)
    pub const PPE_WIFI_BUF_INFO: u32 = 0x1FB5_0FDC;
    pub const PPE_WIFI_BUF_ID: u32 = 0x1FB5_0FE0;
    pub const PPE_WIFI_BUF_CNT: u32 = 0x1FB5_0FE4;
    pub const PPE_WIFI_BUF_WCID: u32 = 0xFFFF;
    pub const PPE_WIFI_BUF_FREE: u32 = 0x0001_0000;
    pub const PPE_WIFI_BUF_POP: u32 = 0x4000_0000;

    // Host adaptor
    pub const NPU_HOSTADPT_BASE: u32 = 0x1EC0_D100;
    pub const HOSTADPT_TX_DMA_PTR: u32 = 0x1EC0_D180;
    pub const HOSTADPT_RX_DMA_PTR: u32 = 0x1EC0_D190;
    #[inline(always)]
    pub const fn hostadpt_rx_dma_idx(r: u32) -> u32 {
        NPU_HOSTADPT_BASE + 0x088 + (r * 0x10)
    }
    #[inline(always)]
    pub const fn hostadpt_in_base_ptr(r: u32) -> u32 {
        NPU_HOSTADPT_BASE - 0x060 + (r * 0x10)
    }
    #[inline(always)]
    pub const fn hostadpt_in_max_cnt(r: u32) -> u32 {
        NPU_HOSTADPT_BASE - 0x05C + (r * 0x10)
    }
    #[inline(always)]
    pub const fn hostadpt_in_cpu_idx(r: u32) -> u32 {
        NPU_HOSTADPT_BASE - 0x054 + (r * 0x10)
    }

    // Buffer SRAM (Wi-Fi TX/RX queue & packet buffer region)
    pub const NPU_BUFFER_SRAM_BASE: u32 = 0x3E80_0000;
    pub const NPU_BUFFER_SRAM_SIZE: u32 = 0x78000;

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
    /// Start of private `.dram_bss` (`CLUSTER_STORAGE`) in 2 MiB DRAM tail.
    pub const NPU_PRIV_DRAM_BSS_BASE: u32 = 0x841B_0000;
    /// Safe cached DMA window inside 2 MiB NPU DRAM: strictly excludes `.text`/`.rodata`/8x16 KiB
    /// stacks (`[0x8400_0000, 0x8404_0000)`) and private `.dram_bss` (`[0x841B_0000, 0x8420_0000)`).
    pub const DMA_SAFE_DRAM_LO: u32 = DP_ARENA_BASE;
    pub const DMA_SAFE_DRAM_HI: u32 = NPU_PRIV_DRAM_BSS_BASE;
    /// Safe uncached DMA alias window (`[0x4404_0000, 0x441B_0000)`).
    pub const DMA_SAFE_UNCACHED_LO: u32 = DMA_SAFE_DRAM_LO - NPU_ADDR_MASK;
    pub const DMA_SAFE_UNCACHED_HI: u32 = DMA_SAFE_DRAM_HI - NPU_ADDR_MASK;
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

    /// Write back dirty D-cache line and invalidate (`0xFC0`, Andes `cctl`).
    ///
    /// Default fence-only fallback is for host simulation / non-RV32 adapters;
    /// bare-metal RV32 HALs (`an7581-npu-hal`, `DynHartHal`) must override this.
    #[inline]
    fn dcache_wb_inv_line_0xfc0(&self, addr: u32) {
        let _ = addr;
        self.fence_rw();
    }

    #[inline]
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

    #[inline]
    fn dcache_wb_inv_range(&self, addr: u32, len: u32) {
        if len == 0 {
            return;
        }
        let mut cur = addr & !(DCACHE_LINE_BYTES - 1);
        let end = addr.saturating_add(len);
        while cur < end {
            self.dcache_wb_inv_line_0xfc0(cur);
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

    /// Returns `true` iff the hardware mutex slot was actually acquired.
    /// Fail-closed callers MUST check `is_locked()` before touching shared state.
    #[inline(always)]
    fn is_locked(&self) -> bool {
        true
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

    #[inline]
    fn lock(&self, id: u8) -> Self::Guard<'_> {
        loop {
            if let Some(g) = self.try_lock(id) {
                return g;
            }
            core::hint::spin_loop();
        }
    }
}

/// Validated 4-byte aligned Eagle PCIe HIF0/HIF1 doorbell register handle.
///
/// Restricts `DmaSliceOps::doorbell` to 4B-aligned addresses inside the MT7996E HIF0/HIF1
/// PCIe BAR windows (`EAGLE_HIF0_LO..HI` / `EAGLE_HIF1_LO..HI`), preventing safe callers from
/// writing to SRAM, DRAM, PLIC, SCU, MIB, or HW_MUTEX MMIO addresses.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HifDoorbellReg {
    addr: u32,
}

impl HifDoorbellReg {
    #[inline(always)]
    pub const fn try_new(addr: u32) -> Option<Self> {
        if bounds::validate_doorbell_reg(addr) {
            Some(Self { addr })
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn from_hif(base: HifMmioBase, offset: u32) -> Option<Self> {
        match base.offset(offset) {
            Some(addr) => Self::try_new(addr),
            None => None,
        }
    }

    #[inline(always)]
    pub const fn addr(self) -> u32 {
        self.addr
    }
}

/// Zero-overhead abstraction over fixed-length uncached DMA descriptor slices.
pub trait DmaSliceOps {
    fn ring_len(&self) -> usize;
    fn read_word(&self, index: usize) -> Option<u32>;
    fn write_word(&mut self, index: usize, val: u32) -> bool;
    fn doorbell(&mut self, reg: HifDoorbellReg, idx: u32);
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
    /// Pipelined 8-word (32 B) descriptor copy. Bare-metal HALs override this with
    /// the zero-spill `npu_desc_copy_8w` RV32IMC microkernel.
    ///
    /// Contract (consistent with `ring_read_word`/`ring_write_word`): callers must
    /// pass valid, 4-byte aligned, non-overlapping 32-byte DMA/SRAM addresses.
    #[inline]
    fn ring_copy_8w(&self, dst: u32, src: u32) {
        let mut i = 0u32;
        while i < 8 {
            let off = i << 2;
            let w = self.ring_read_word(src.wrapping_add(off));
            self.ring_write_word(dst.wrapping_add(off), w);
            i += 1;
        }
    }
    /// Posted 8-word (32 B) descriptor zero-fill. Bare-metal HALs override this with
    /// the zero-spill `npu_desc_zero_8w` RV32IMC microkernel.
    ///
    /// Contract (consistent with `ring_write_word`): callers must pass a valid,
    /// 4-byte aligned 32-byte DMA/SRAM address.
    #[inline]
    fn ring_zero_8w(&self, dst: u32) {
        let mut i = 0u32;
        while i < 8 {
            self.ring_write_word(dst.wrapping_add(i << 2), 0);
            i += 1;
        }
    }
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

    #[test]
    fn bounds_and_default_ring_8w_ops_work() {
        use core::cell::RefCell;
        assert!(bounds::validate_hif_base(0, 0x2000_1000));
        assert!(!bounds::validate_hif_base(0, 0x2000_1002));
        assert!(!bounds::validate_hif_base(2, 0x2000_1000));
        assert_eq!(bounds::validate_hif_reg(0, 0x2000_1000, 0x04), Some(0x2000_1004));
        assert_eq!(bounds::validate_hif_reg(0, 0x2000_1000, 0x02), None);
        assert!(bounds::validate_dma_copy_args(0, 64));
        assert!(!bounds::validate_dma_copy_args(8, 64));
        assert!(!bounds::validate_dma_copy_args(0, 0));

        // Validated HIF0/HIF1 doorbell handle rejects arbitrary MMIO / SRAM / DRAM / unaligned addrs
        assert!(HifDoorbellReg::try_new(0).is_none());
        assert!(HifDoorbellReg::try_new(0x1EC0_C000).is_none());
        assert!(HifDoorbellReg::try_new(0x3E90_0000).is_none());
        assert!(HifDoorbellReg::try_new(0x8400_0000).is_none());
        assert!(HifDoorbellReg::try_new(0x2000_0002).is_none());
        let db0 = HifDoorbellReg::try_new(0x2000_1004).unwrap();
        assert_eq!(db0.addr(), 0x2000_1004);
        let hif1 = HifMmioBase::new(1, 0x2800_0000).unwrap();
        let db1 = HifDoorbellReg::from_hif(hif1, 0x10).unwrap();
        assert_eq!(db1.addr(), 0x2800_0010);
        assert!(HifDoorbellReg::from_hif(hif1, 0x02).is_none());

        // Safe DMA windows strictly exclude firmware/stacks (< 0x8404_0000) and .dram_bss (>= 0x841B_0000)
        assert_eq!(regs::DMA_SAFE_DRAM_LO, 0x8404_0000);
        assert_eq!(regs::DMA_SAFE_DRAM_HI, 0x841B_0000);
        assert_eq!(regs::DMA_SAFE_UNCACHED_LO, 0x4404_0000);
        assert_eq!(regs::DMA_SAFE_UNCACHED_HI, 0x441B_0000);
        assert_eq!(regs::DMA_COPY_POLL_LIMIT, 65_536);
        assert_eq!(regs::NPU_BUFFER_SRAM_BASE, 0x3E80_0000);
        assert_eq!(regs::NPU_BUFFER_SRAM_SIZE, 0x78000);
        assert_eq!(regs::PPE_WIFI_BUF_ID, 0x1FB5_0FE0);
        assert_eq!(regs::PPE_WIFI_BUF_FREE, 0x0001_0000);
        assert_eq!(regs::PPE_WIFI_BUF_POP, 0x4000_0000);

        struct MemRing(RefCell<[u32; 16]>);
        impl DmaRingOps for MemRing {
            fn ring_read_word(&self, addr: u32) -> u32 {
                self.0.borrow()[(addr >> 2) as usize]
            }
            fn ring_write_word(&self, addr: u32, val: u32) {
                self.0.borrow_mut()[(addr >> 2) as usize] = val;
            }
        }
        let ring = MemRing(RefCell::new([
            1, 2, 3, 4, 5, 6, 7, 8, 99, 99, 99, 99, 99, 99, 99, 99,
        ]));
        ring.ring_copy_8w(32, 0);
        assert_eq!(&ring.0.borrow()[8..16], &[1, 2, 3, 4, 5, 6, 7, 8]);
        ring.ring_zero_8w(32);
        assert_eq!(&ring.0.borrow()[8..16], &[0; 8]);
    }
}
