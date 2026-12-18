//! Deterministic AN7581 Silicon Cycle-Cost Simulator (`CycleSimBus` / `CycleSimHal`).
//!
//! Models the AN7581 8×RV32IMC @ 800 MHz microarchitecture with measured silicon
//! latency constants:
//! - ALU op: 1 cycle
//! - Taken branch: 5 cycles
//! - D-Cache hit (8 KiB, 64 B line): 7 cycles
//! - D-Cache miss: 50 cycles
//! - On-chip Buffer/Data SRAM (`0x3E80_0000..`, `0x3E90_0000..`): 10 cycles
//! - SoC MMIO (`0x0C00_0000..0x2000_0000`): 40 cycles
//! - Uncached DRAM alias (`0x4000_0000..0x8000_0000`): 80 cycles
//! - PCIe HIF0/HIF1 MMIO read (`0x2000_0000..`, `0x2800_0000..`): 1,460 cycles
//! - PCIe HIF0/HIF1 posted MMIO write: 40 cycles

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use npu_hal_iface::{
    CacheOps, CycleCounter, DmaRingOps, HartInfo, HwMutexGuard, HwMutexOps, MmioOps,
    DCACHE_LINE_BYTES, EAGLE_HIF0_HI, EAGLE_HIF0_LO, EAGLE_HIF1_HI, EAGLE_HIF1_LO, HW_MUTEX_COUNT,
};

pub const AN7581_CPU_FREQ_HZ: u64 = 800_000_000;

pub const CYC_ALU: u64 = 1;
pub const CYC_TAKEN_BRANCH: u64 = 5;
pub const CYC_DCACHE_HIT: u64 = 7;
pub const CYC_DCACHE_MISS: u64 = 50;
pub const CYC_SRAM: u64 = 10;
pub const CYC_MMIO: u64 = 40;
pub const CYC_UNCACHED_DRAM: u64 = 80;
pub const CYC_PCIE_READ: u64 = 1_460;
pub const CYC_PCIE_WRITE: u64 = 40;
pub const CYC_BARRIER: u64 = 12;
pub const CYC_DCACHE_INV: u64 = 10;
/// Realistic AN7581 dirty D-Cache line writeback + invalidate (`0xFC0`) to DRAM (50+ cycles).
pub const CYC_DCACHE_WB_INV: u64 = 56;
/// Realistic AN7581 uncontended HW mutex lock/unlock op (`npu_hw_mutex_lock` / unlock):
/// ~20 RV32IMC instructions + 2 SoC MMIO transactions (2 × 40 cyc) = 100 cycles.
/// Note: This simulator is a deterministic relative regression model (Bus/HAL ops only),
/// not a cycle-exact RV32IMC pipeline or I-Cache simulator.
pub const CYC_HW_MUTEX_OP: u64 = 100;

const PAGE_SHIFT: u32 = 12;
const PAGE_SIZE: usize = 1 << PAGE_SHIFT;
const PAGE_MASK: u32 = (PAGE_SIZE as u32) - 1;

/// 8 KiB direct-mapped D-Cache with 64 B lines (128 sets), private per hart (8 harts).
const DCACHE_SETS: usize = 128;
const HART_COUNT: usize = 8;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum MemRegion {
    Sram,
    Mmio,
    Pcie,
    UncachedDram,
    CachedDram,
}

#[inline]
pub const fn classify_addr(addr: u32) -> MemRegion {
    // Buffer SRAM: 0x3E80_0000..0x3E87_8000 (480 KiB, exact match to npu-sram/src/lib.rs)
    // Data SRAM:   0x3E90_0000..0x3E91_0000 (64 KiB window)
    if (addr >= 0x3E80_0000 && addr < 0x3E87_8000) || (addr >= 0x3E90_0000 && addr < 0x3E91_0000) {
        MemRegion::Sram
    } else if (addr >= EAGLE_HIF0_LO && addr < EAGLE_HIF0_HI)
        || (addr >= EAGLE_HIF1_LO && addr < EAGLE_HIF1_HI)
    {
        MemRegion::Pcie
    } else if addr >= 0x4000_0000 && addr < 0x8000_0000 {
        MemRegion::UncachedDram
    } else if addr >= 0x8000_0000 && addr < 0xC000_0000 {
        MemRegion::CachedDram
    } else {
        MemRegion::Mmio
    }
}

/// Canonical backing-store address so cached DRAM (`0x84xx_xxxx`) and uncached
/// DRAM alias (`0x44xx_xxxx` = `phys - 0x4000_0000`) share coherent physical memory,
/// matching AN7581 silicon.
#[inline]
const fn canonical_backing_addr(addr: u32) -> u32 {
    if addr >= 0x4000_0000 && addr < 0x8000_0000 {
        addr.wrapping_add(0x4000_0000)
    } else {
        addr
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CycleBreakdown {
    pub alu_ops: u64,
    pub taken_branches: u64,
    pub sram_ops: u64,
    pub dram_dcache_hits: u64,
    pub dram_dcache_misses: u64,
    pub dram_uncached_ops: u64,
    pub mmio_ops: u64,
    pub pcie_reads: u64,
    pub pcie_writes: u64,
    pub barriers: u64,
    pub dcache_invs: u64,
    pub dcache_wb_invs: u64,
    pub mutex_ops: u64,
}

impl CycleBreakdown {
    pub const fn compute_cycles(&self) -> u64 {
        self.alu_ops * CYC_ALU + self.taken_branches * CYC_TAKEN_BRANCH
    }

    pub const fn sram_cycles(&self) -> u64 {
        self.sram_ops * CYC_SRAM
    }

    pub const fn dram_cached_cycles(&self) -> u64 {
        self.dram_dcache_hits * CYC_DCACHE_HIT + self.dram_dcache_misses * CYC_DCACHE_MISS
    }

    pub const fn dram_uncached_cycles(&self) -> u64 {
        self.dram_uncached_ops * CYC_UNCACHED_DRAM
    }

    pub const fn dram_total_cycles(&self) -> u64 {
        self.dram_cached_cycles() + self.dram_uncached_cycles()
    }

    pub const fn mmio_cycles(&self) -> u64 {
        self.mmio_ops * CYC_MMIO + self.mutex_ops * CYC_HW_MUTEX_OP
    }

    pub const fn pcie_cycles(&self) -> u64 {
        self.pcie_reads * CYC_PCIE_READ + self.pcie_writes * CYC_PCIE_WRITE
    }

    pub const fn barrier_cache_cycles(&self) -> u64 {
        self.barriers * CYC_BARRIER
            + self.dcache_invs * CYC_DCACHE_INV
            + self.dcache_wb_invs * CYC_DCACHE_WB_INV
    }

    pub const fn total_cycles(&self) -> u64 {
        self.compute_cycles()
            + self.sram_cycles()
            + self.dram_total_cycles()
            + self.mmio_cycles()
            + self.pcie_cycles()
            + self.barrier_cache_cycles()
    }

    pub fn per_frame(&self, frames: u64) -> PerFrameLedger {
        let f = frames.max(1);
        let compute = self.compute_cycles() as f64 / f as f64;
        let sram = self.sram_cycles() as f64 / f as f64;
        let dram = self.dram_total_cycles() as f64 / f as f64;
        let mmio = (self.mmio_cycles() + self.barrier_cache_cycles()) as f64 / f as f64;
        let pcie = self.pcie_cycles() as f64 / f as f64;
        let total = compute + sram + dram + mmio + pcie;
        let max_pps = if total > 0.0 {
            AN7581_CPU_FREQ_HZ as f64 / total
        } else {
            0.0
        };
        let max_gbps_1500b = max_pps * 1500.0 * 8.0 / 1e9;
        PerFrameLedger {
            frames: f,
            compute_cyc: compute,
            sram_cyc: sram,
            dram_cyc: dram,
            mmio_cyc: mmio,
            pcie_cyc: pcie,
            total_cyc: total,
            pcie_reads_per_frame: self.pcie_reads as f64 / f as f64,
            max_pps,
            max_gbps_1500b,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PerFrameLedger {
    pub frames: u64,
    pub compute_cyc: f64,
    pub sram_cyc: f64,
    pub dram_cyc: f64,
    pub mmio_cyc: f64,
    pub pcie_cyc: f64,
    pub total_cyc: f64,
    pub pcie_reads_per_frame: f64,
    pub max_pps: f64,
    pub max_gbps_1500b: f64,
}

struct CycleBusInner {
    pages: BTreeMap<u32, [u8; PAGE_SIZE]>,
    /// Per-hart private 8 KiB direct-mapped D-Cache tags (AN7581 has 8 independent harts).
    dcache_tags: [[Option<u32>; DCACHE_SETS]; HART_COUNT],
    mcycle: u64,
    mutex_held: [bool; HW_MUTEX_COUNT as usize],
    breakdown: CycleBreakdown,
}

impl Default for CycleBusInner {
    fn default() -> Self {
        Self {
            pages: BTreeMap::new(),
            dcache_tags: [[None; DCACHE_SETS]; HART_COUNT],
            mcycle: 0,
            mutex_held: [false; HW_MUTEX_COUNT as usize],
            breakdown: CycleBreakdown::default(),
        }
    }
}

impl CycleBusInner {
    fn read_byte_raw(&self, addr: u32) -> u8 {
        let ca = canonical_backing_addr(addr);
        let page = ca >> PAGE_SHIFT;
        let off = (ca & PAGE_MASK) as usize;
        self.pages.get(&page).map_or(0, |p| p[off])
    }

    fn write_byte_raw(&mut self, addr: u32, val: u8) {
        let ca = canonical_backing_addr(addr);
        let page = ca >> PAGE_SHIFT;
        let off = (ca & PAGE_MASK) as usize;
        let buf = self.pages.entry(page).or_insert([0u8; PAGE_SIZE]);
        buf[off] = val;
    }

    fn charge_mem(&mut self, hart_id: u8, addr: u32, is_read: bool) {
        // Every bus load/store executes at least 1 ALU address-gen op on RV32IMC
        self.breakdown.alu_ops += 1;
        let delta = match classify_addr(addr) {
            MemRegion::Sram => {
                self.breakdown.sram_ops += 1;
                CYC_SRAM
            }
            MemRegion::Mmio => {
                self.breakdown.mmio_ops += 1;
                CYC_MMIO
            }
            MemRegion::Pcie => {
                if is_read {
                    self.breakdown.pcie_reads += 1;
                    CYC_PCIE_READ
                } else {
                    self.breakdown.pcie_writes += 1;
                    CYC_PCIE_WRITE
                }
            }
            MemRegion::UncachedDram => {
                self.breakdown.dram_uncached_ops += 1;
                CYC_UNCACHED_DRAM
            }
            MemRegion::CachedDram => {
                let h = (hart_id as usize) % HART_COUNT;
                let line = addr / DCACHE_LINE_BYTES;
                let set = (line as usize) & (DCACHE_SETS - 1);
                let tag = line >> 7;
                if self.dcache_tags[h][set] == Some(tag) {
                    self.breakdown.dram_dcache_hits += 1;
                    CYC_DCACHE_HIT
                } else {
                    self.dcache_tags[h][set] = Some(tag);
                    self.breakdown.dram_dcache_misses += 1;
                    CYC_DCACHE_MISS
                }
            }
        };
        self.mcycle = self.mcycle.wrapping_add(delta + CYC_ALU);
    }

    fn charge_taken_branches(&mut self, count: u64) {
        self.breakdown.taken_branches += count;
        self.mcycle = self.mcycle.wrapping_add(count * CYC_TAKEN_BRANCH);
    }

    fn invalidate_dcache_line(&mut self, hart_id: u8, addr: u32) {
        let h = (hart_id as usize) % HART_COUNT;
        let phys = canonical_backing_addr(addr);
        let line = phys / DCACHE_LINE_BYTES;
        let set = (line as usize) & (DCACHE_SETS - 1);
        let tag = line >> 7;
        if self.dcache_tags[h][set] == Some(tag) {
            self.dcache_tags[h][set] = None;
        }
        self.breakdown.dcache_invs += 1;
        self.mcycle = self.mcycle.wrapping_add(CYC_DCACHE_INV);
        self.charge_taken_branches(1);
    }

    fn wb_inv_dcache_line(&mut self, hart_id: u8, addr: u32) {
        let h = (hart_id as usize) % HART_COUNT;
        let phys = canonical_backing_addr(addr);
        let line = phys / DCACHE_LINE_BYTES;
        let set = (line as usize) & (DCACHE_SETS - 1);
        let tag = line >> 7;
        if self.dcache_tags[h][set] == Some(tag) {
            self.dcache_tags[h][set] = None;
        }
        self.breakdown.dcache_wb_invs += 1;
        self.mcycle = self.mcycle.wrapping_add(CYC_DCACHE_WB_INV);
        self.charge_taken_branches(1);
    }
}

#[derive(Clone, Default)]
pub struct CycleSimBus {
    inner: Rc<RefCell<CycleBusInner>>,
}

impl CycleSimBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn hal<const HART_ID: u8>(&self) -> CycleSimHal<HART_ID> {
        CycleSimHal { bus: self.clone() }
    }

    /// Record explicit taken control-flow branches into `CycleBreakdown::taken_branches` & `mcycle`.
    pub fn record_taken_branches(&self, count: u64) {
        self.inner.borrow_mut().charge_taken_branches(count);
    }

    pub fn write32_uncounted(&self, addr: u32, val: u32) {
        let mut inner = self.inner.borrow_mut();
        inner.write_byte_raw(addr, (val & 0xFF) as u8);
        inner.write_byte_raw(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
        inner.write_byte_raw(addr.wrapping_add(2), ((val >> 16) & 0xFF) as u8);
        inner.write_byte_raw(addr.wrapping_add(3), ((val >> 24) & 0xFF) as u8);
    }

    pub fn read32_uncounted(&self, addr: u32) -> u32 {
        let inner = self.inner.borrow();
        let b0 = inner.read_byte_raw(addr) as u32;
        let b1 = inner.read_byte_raw(addr.wrapping_add(1)) as u32;
        let b2 = inner.read_byte_raw(addr.wrapping_add(2)) as u32;
        let b3 = inner.read_byte_raw(addr.wrapping_add(3)) as u32;
        b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
    }

    pub fn reset_counters(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.breakdown = CycleBreakdown::default();
        inner.dcache_tags = [[None; DCACHE_SETS]; HART_COUNT];
        inner.mcycle = 0;
    }

    pub fn set_mcycle_uncounted(&self, val: u64) {
        self.inner.borrow_mut().mcycle = val;
    }

    pub fn advance_mcycle_uncounted(&self, delta: u64) {
        let mut inner = self.inner.borrow_mut();
        inner.mcycle = inner.mcycle.wrapping_add(delta);
    }

    pub fn breakdown(&self) -> CycleBreakdown {
        self.inner.borrow().breakdown.clone()
    }

    pub fn any_mutex_held(&self) -> bool {
        self.inner.borrow().mutex_held.iter().any(|&h| h)
    }
}

#[derive(Clone)]
pub struct CycleSimHal<const HART_ID: u8> {
    bus: CycleSimBus,
}

pub struct CycleSimMutexGuard {
    bus: CycleSimBus,
    id: u8,
}

impl HwMutexGuard for CycleSimMutexGuard {
    fn mutex_id(&self) -> u8 {
        self.id
    }
}

impl Drop for CycleSimMutexGuard {
    fn drop(&mut self) {
        let mut inner = self.bus.inner.borrow_mut();
        let idx = (self.id as usize) % (HW_MUTEX_COUNT as usize);
        inner.mutex_held[idx] = false;
        inner.breakdown.mutex_ops += 1;
        inner.mcycle = inner.mcycle.wrapping_add(CYC_HW_MUTEX_OP);
    }
}

impl<const HART_ID: u8> MmioOps for CycleSimHal<HART_ID> {
    fn read32(&self, addr: u32) -> u32 {
        let mut inner = self.bus.inner.borrow_mut();
        inner.charge_mem(HART_ID, addr, true);
        let b0 = inner.read_byte_raw(addr) as u32;
        let b1 = inner.read_byte_raw(addr.wrapping_add(1)) as u32;
        let b2 = inner.read_byte_raw(addr.wrapping_add(2)) as u32;
        let b3 = inner.read_byte_raw(addr.wrapping_add(3)) as u32;
        b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
    }

    fn write32(&self, addr: u32, val: u32) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.charge_mem(HART_ID, addr, false);
        inner.write_byte_raw(addr, (val & 0xFF) as u8);
        inner.write_byte_raw(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
        inner.write_byte_raw(addr.wrapping_add(2), ((val >> 16) & 0xFF) as u8);
        inner.write_byte_raw(addr.wrapping_add(3), ((val >> 24) & 0xFF) as u8);
    }

    fn read16(&self, addr: u32) -> u16 {
        let mut inner = self.bus.inner.borrow_mut();
        inner.charge_mem(HART_ID, addr, true);
        let b0 = inner.read_byte_raw(addr) as u16;
        let b1 = inner.read_byte_raw(addr.wrapping_add(1)) as u16;
        b0 | (b1 << 8)
    }

    fn write16(&self, addr: u32, val: u16) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.charge_mem(HART_ID, addr, false);
        inner.write_byte_raw(addr, (val & 0xFF) as u8);
        inner.write_byte_raw(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
    }

    fn read8(&self, addr: u32) -> u8 {
        let mut inner = self.bus.inner.borrow_mut();
        inner.charge_mem(HART_ID, addr, true);
        inner.read_byte_raw(addr)
    }

    fn write8(&self, addr: u32, val: u8) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.charge_mem(HART_ID, addr, false);
        inner.write_byte_raw(addr, val);
    }
}

impl<const HART_ID: u8> CacheOps for CycleSimHal<HART_ID> {
    fn fence_rw(&self) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.breakdown.barriers += 1;
        inner.mcycle = inner.mcycle.wrapping_add(CYC_BARRIER);
    }

    fn rmb(&self) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.breakdown.barriers += 1;
        inner.mcycle = inner.mcycle.wrapping_add(CYC_BARRIER);
    }

    fn wmb(&self) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.breakdown.barriers += 1;
        inner.mcycle = inner.mcycle.wrapping_add(CYC_BARRIER);
    }

    fn dcache_inv_line_0xfc2(&self, addr: u32) {
        self.bus
            .inner
            .borrow_mut()
            .invalidate_dcache_line(HART_ID, addr);
    }

    fn dcache_wb_inv_line_0xfc0(&self, addr: u32) {
        self.bus
            .inner
            .borrow_mut()
            .wb_inv_dcache_line(HART_ID, addr);
    }
}

impl<const HART_ID: u8> CycleCounter for CycleSimHal<HART_ID> {
    fn mcycle(&self) -> u32 {
        self.bus.inner.borrow().mcycle as u32
    }
}

impl<const HART_ID: u8> HartInfo for CycleSimHal<HART_ID> {
    fn hart_id(&self) -> u8 {
        HART_ID
    }
}

impl<const HART_ID: u8> HwMutexOps for CycleSimHal<HART_ID> {
    type Guard<'a> = CycleSimMutexGuard where Self: 'a;

    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        let mut inner = self.bus.inner.borrow_mut();
        inner.breakdown.mutex_ops += 1;
        inner.mcycle = inner.mcycle.wrapping_add(CYC_HW_MUTEX_OP);
        // Mutex acquisition/contention check branch in RV32IMC `npu_hw_mutex_lock`
        inner.charge_taken_branches(1);
        if (id as usize) >= (HW_MUTEX_COUNT as usize) {
            return None;
        }
        let idx = id as usize;
        if inner.mutex_held[idx] {
            return None;
        }
        inner.mutex_held[idx] = true;
        Some(CycleSimMutexGuard {
            bus: self.bus.clone(),
            id,
        })
    }
}

impl<const HART_ID: u8> DmaRingOps for CycleSimHal<HART_ID> {
    fn ring_read_didx(&self, base: u32) -> u32 {
        self.bus.inner.borrow_mut().charge_taken_branches(1);
        self.read32(base.wrapping_add(0x0C))
    }

    fn ring_read_cidx(&self, base: u32) -> u32 {
        self.read32(base.wrapping_add(0x08))
    }

    fn ring_write_cidx(&self, base: u32, cidx: u32) {
        self.bus.inner.borrow_mut().charge_taken_branches(1);
        self.wmb();
        self.write32(base.wrapping_add(0x08), cidx);
    }

    fn ring_kick_reg(&self, kick_reg: u32, idx: u32) {
        self.bus.inner.borrow_mut().charge_taken_branches(1);
        self.wmb();
        self.write32(kick_reg, idx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use npu_eagle_wifi::hart1_erxd::MSDU_PG_OWNER_OFF;
    use npu_eagle_wifi::{
        Ec3lConfig, Ec3lState, EmlsrTable, ErflConfig, ErflState, ErxdConfig, ErxdState,
        EtxfConfig, EtxfState, MsduPgPool, NpuTxMode, RxBufIdPool, TxTokenPool,
        TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1, TX_TOKEN_COUNT, WCID_SLOT_BASE,
    };
    use npu_hal_iface::{regs, HifMmioBase};
    use npu_qos_aqm::{
        aqm_flags, mib::encode_aqm_ctl, StaQMode, NPU_MIB_AQM, TX_BUF_WCID_INVALID,
        TX_BUF_WCID_SHIFT,
    };

    // Realistic AN7581 silicon addresses:
    // Buffer SRAM (0x3E80_0000..0x3E87_8000): pools, Q41, buf_state, TXQ
    const SRAM_STA_Q41: u32 = 0x3E86_F060;
    const SRAM_BUF_STATE: u32 = 0x3E81_0000;
    const SRAM_TX_TOK_POOL: u32 = 0x3E82_0000;
    const SRAM_TX_JUMBO: u32 = 0x3E82_4000;
    const SRAM_RX_BUFID_POOL: u32 = 0x3E82_8000;
    const SRAM_MSDU_BITMAP: u32 = 0x3E82_C000;
    const SRAM_TXQ: u32 = 0x3E83_0000;
    const SRAM_MSEG: u32 = 0x3E83_4000;
    const SRAM_SESSION_TBL: u32 = 0x3E83_8000;
    const SRAM_ADDR_ELEM: u32 = 0x4530_0000;

    // Uncached DRAM (0x44xx_xxxx) & Cached DRAM (0x84xx_xxxx)
    const DRAM_UNC_TX_RING0: u32 = 0x4440_0000;
    const DRAM_UNC_TX_RING1: u32 = 0x4441_0000;
    const DRAM_UNC_TDMA_RX0: u32 = 0x4442_0000;
    const DRAM_UNC_TDMA_RX1: u32 = 0x4443_0000;
    const DRAM_UNC_TXDONE_DESC: u32 = 0x4445_0000;
    const DRAM_UNC_TXDONE_BUF: u32 = 0x4446_0000;
    const DRAM_UNC_IND_CMD: u32 = 0x4447_0000;
    const DRAM_UNC_HOST_OUT: u32 = 0x444C_8000;
    const DRAM_UNC_RX_RING0: u32 = 0x444D_0000;
    const DRAM_UNC_PG_RING0: u32 = 0x444E_0000;
    const DRAM_UNC_MSDU_PAGES: u32 = 0x4430_0000;
    const DRAM_CACHED_PKT_MEM: u32 = 0x8450_0000;
    const DRAM_UNC_TXD_POOL0: u32 = 0x4460_0000;
    const DRAM_UNC_TXD_POOL1: u32 = 0x4464_0000;

    #[test]
    fn test_cycle_model_region_classification_and_dcache_inv() {
        let bus = CycleSimBus::new();
        let hal = bus.hal::<1>();

        assert_eq!(classify_addr(0x3E80_0100), MemRegion::Sram);
        assert_eq!(classify_addr(0x3E87_7FFC), MemRegion::Sram);
        assert_ne!(classify_addr(0x3E87_8000), MemRegion::Sram);
        assert_eq!(classify_addr(0x3E90_1000), MemRegion::Sram);
        assert_eq!(classify_addr(0x1EC0_C174), MemRegion::Mmio);
        assert_eq!(classify_addr(0x1FB5_0E04), MemRegion::Mmio);
        assert_eq!(classify_addr(0x2000_2010), MemRegion::Pcie);
        assert_eq!(classify_addr(0x2800_1000), MemRegion::Pcie);
        assert_eq!(classify_addr(0x4440_0000), MemRegion::UncachedDram);
        assert_eq!(classify_addr(0x8450_0000), MemRegion::CachedDram);

        // Coherent aliasing between cached (0x8450_0000) and uncached (0x4450_0000)
        bus.write32_uncounted(0x4450_0000, 0xCAFE_BABE);
        bus.reset_counters();

        // 1. First cached DRAM read -> D-cache miss (50 cyc)
        assert_eq!(hal.read32(0x8450_0000), 0xCAFE_BABE);
        assert_eq!(bus.breakdown().dram_dcache_misses, 1);
        assert_eq!(bus.breakdown().dram_dcache_hits, 0);

        // 2. Second read in same 64B line -> D-cache hit (7 cyc)
        let _ = hal.read32(0x8450_0004);
        assert_eq!(bus.breakdown().dram_dcache_hits, 1);

        // 3. Invalidate line with 0xfc2 -> next read is a miss (50 cyc)
        hal.dcache_inv_line_0xfc2(0x8450_0000);
        let _ = hal.read32(0x8450_0000);
        assert_eq!(bus.breakdown().dcache_invs, 1);
        assert_eq!(bus.breakdown().dram_dcache_misses, 2);

        // 3b. Writeback+invalidate with 0xfc0 -> charges CYC_DCACHE_WB_INV (56 cyc >= 50) & evicts line
        let wb_before = bus.breakdown().total_cycles();
        hal.dcache_wb_inv_line_0xfc0(0x8450_0000);
        let b_after_wb = bus.breakdown();
        assert_eq!(b_after_wb.dcache_wb_invs, 1);
        assert_eq!(
            b_after_wb.total_cycles() - wb_before,
            CYC_DCACHE_WB_INV + CYC_TAKEN_BRANCH,
            "dcache_wb_inv_line_0xfc0 must charge full writeback latency (>= 50 cyc), not 12 cyc fence fallback"
        );
        let _ = hal.read32(0x8450_0000);
        assert_eq!(bus.breakdown().dram_dcache_misses, 3);
        assert!(bus.breakdown().taken_branches >= 2);

        // 4. SRAM, MMIO, Uncached DRAM, PCIe read vs write exact latencies
        bus.reset_counters();
        let _ = hal.read32(0x3E80_0000); // SRAM: 10
        let _ = hal.read32(0x1FB5_0E04); // MMIO: 40
        let _ = hal.read32(0x4440_0000); // Uncached DRAM: 80
        let _ = hal.read32(0x2000_2000); // PCIe read: 1460
        hal.write32(0x2000_2004, 1);     // PCIe write: 40
        let b = bus.breakdown();
        assert_eq!(b.sram_cycles(), 10);
        assert_eq!(b.mmio_cycles(), 40);
        assert_eq!(b.dram_uncached_cycles(), 80);
        assert_eq!(b.pcie_reads, 1);
        assert_eq!(b.pcie_writes, 1);
        assert_eq!(b.pcie_cycles(), 1_500);
    }

    #[test]
    fn test_silicon_cycle_ledger_erxd_etxf_ec3l_erfl() {
        let bus = CycleSimBus::new();
        let hal1 = bus.hal::<1>();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hal4 = bus.hal::<4>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();

        // --- 1. Hart 1 ERXD (32 frames) ---
        let batch: u32 = 32;
        bus.write32_uncounted(SRAM_SESSION_TBL + 5 * 8, SRAM_ADDR_ELEM);
        bus.write32_uncounted(SRAM_SESSION_TBL + 5 * 8 + 4, 0x1F);
        for i in 0..batch {
            let pg = DRAM_UNC_MSDU_PAGES + i * 256;
            bus.write32_uncounted(pg, DRAM_CACHED_PKT_MEM + i * 2048);
            bus.write32_uncounted(pg + 4, 1500u32 << 16);
            bus.write32_uncounted(pg + 16, i);
            bus.write32_uncounted(pg + MSDU_PG_OWNER_OFF, 0);

            bus.write32_uncounted(SRAM_ADDR_ELEM + i * 8, pg);
            bus.write32_uncounted(SRAM_ADDR_ELEM + i * 8 + 4, 1u32 << 4);

            let e = DRAM_UNC_IND_CMD + (i << 3);
            bus.write32_uncounted(e, 5 | ((i & 0x0FFF) << 16));
            bus.write32_uncounted(e + 4, (0u32 << 29) | 1);
        }
        bus.write32_uncounted(DRAM_UNC_IND_CMD + (batch << 3) + 4, 1u32 << 29);

        let erxd_cfg = ErxdConfig {
            hif_base,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            ind_cmd_ring_base: DRAM_UNC_IND_CMD,
            session_tbl_base: SRAM_SESSION_TBL,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            rx_pkt_buf_base: 0,
        };
        let mut erxd = ErxdState::new();
        bus.reset_counters();
        let erxd_cmds = erxd.poll_batch(&hal1, &erxd_cfg, batch);
        assert_eq!(erxd_cmds, batch);
        let erxd_b = bus.breakdown();
        let erxd_ledger = erxd_b.per_frame(batch as u64);
        assert_eq!(erxd_b.pcie_reads, 0, "ERXD v3.0 hot loop must perform 0 PCIe reads");

        // --- 1b. Hart 1 ERXD RRO v3.1 (32 frames) ---
        let rx_pool_v31 = RxBufIdPool::new(SRAM_RX_BUFID_POOL, 256);
        rx_pool_v31.init(&hal1, 256);
        let pg_pool_v31 = MsduPgPool::new(SRAM_MSDU_BITMAP, DRAM_UNC_MSDU_PAGES, 8);
        pg_pool_v31.init(&hal1);
        let mut addr_elem_bases = [0u32; 128];
        addr_elem_bases[5] = SRAM_ADDR_ELEM;
        let mut erxd31 = ErxdState::new();
        bus.reset_counters();
        let erxd31_cmds = erxd31.poll_batch_rro_v3(
            &hal1,
            &erxd_cfg,
            &addr_elem_bases,
            &pg_pool_v31,
            &rx_pool_v31,
            batch,
        );
        assert_eq!(erxd31_cmds, batch);
        let erxd31_b = bus.breakdown();
        let erxd31_ledger = erxd31_b.per_frame(batch as u64);
        assert_eq!(erxd31_b.pcie_reads, 0, "ERXD v3.1 hot loop must perform 0 PCIe reads");

        // --- 2. Hart 2 ETXF FullOffload (32 frames) ---
        for wcid in 0..64u32 {
            bus.write32_uncounted(WCID_SLOT_BASE + wcid, 0xFFFF_FFFF);
        }
        let invalid_bs = (TX_BUF_WCID_INVALID as u32) << TX_BUF_WCID_SHIFT;
        for tok in 0..256u32 {
            bus.write32_uncounted(SRAM_BUF_STATE + (tok << 1), invalid_bs | (invalid_bs << 16));
        }
        let token_pool = TxTokenPool::new(SRAM_TX_TOK_POOL, 256, SRAM_TX_JUMBO);
        token_pool.init(&hal2, 256);
        let tok_avail_init = token_pool.available(&hal2);
        bus.write32_uncounted(
            NPU_MIB_AQM,
            encode_aqm_ctl(1, aqm_flags::EN | aqm_flags::STA_DROP),
        );
        for i in 0..batch {
            let td = DRAM_UNC_TDMA_RX0 + ((i & 0x3FF) << 5);
            bus.write32_uncounted(td + 4, (1 << 31) | 1500);
            bus.write32_uncounted(td + 8, DRAM_CACHED_PKT_MEM + i * 2048);
            bus.write32_uncounted(td + 16, 12u32 << 14);
            bus.write32_uncounted(td + 24, 0x0000_0055);
        }
        let etxf_cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base,
            tx_ring_reg_off: [0x0100, 0x0110],
            tx_ring_desc_base: [DRAM_UNC_TX_RING0, DRAM_UNC_TX_RING1],
            tx_buf_space_pg: [DRAM_UNC_TXD_POOL0, DRAM_UNC_TXD_POOL1],
            txd_space: [DRAM_UNC_TXD_POOL0, DRAM_UNC_TXD_POOL1],
            tdma_rx_desc_base: [DRAM_UNC_TDMA_RX0, DRAM_UNC_TDMA_RX1],
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            aqm_mode: StaQMode::Hybrid,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
        };
        let mut etxf = EtxfState::new(0x1234);
        bus.reset_counters();
        let etxf_sent = etxf.poll_batch(&hal2, &etxf_cfg, 0, batch);
        assert_eq!(etxf_sent, batch);
        let etxf_b = bus.breakdown();
        let etxf_ledger = etxf_b.per_frame(batch as u64);
        assert_eq!(etxf_b.pcie_reads, 0, "ETXF FullOffload hot loop must perform 0 PCIe reads");

        // --- 2b. Hart 2 ETXF RxOnly (nputx0: zero TX push, zero PCIe reads) ---
        let mut etxf_rxonly_cfg = etxf_cfg;
        etxf_rxonly_cfg.mode = NpuTxMode::RxOnly;
        let mut etxf_rxonly = EtxfState::new(0x1234);
        bus.reset_counters();
        let rxonly_sent = etxf_rxonly.poll_batch(&hal2, &etxf_rxonly_cfg, 0, batch);
        assert_eq!(rxonly_sent, 0, "nputx0 RxOnly must push 0 TX frames");
        let etxf_rxonly_b = bus.breakdown();
        assert_eq!(etxf_rxonly_b.pcie_reads, 0);
        assert_eq!(etxf_rxonly_b.pcie_writes, 0);

        // --- 3. Hart 3 EC3L (TX Done reclaim of 32 tokens using TXFREE v3 header type 6) ---
        let rx_pool = RxBufIdPool::new(SRAM_RX_BUFID_POOL, 256);
        rx_pool.init(&hal3, 256);
        // Pack 32 token IDs into 2 TXDONE descriptors (16 tokens = 8 packed u32 words per desc)
        for d in 0..2u32 {
            let desc = DRAM_UNC_TXDONE_DESC + d * 16;
            let buf = DRAM_UNC_TXDONE_BUF + d * 128;
            bus.write32_uncounted(desc, buf);
            bus.write32_uncounted(desc + 4, (1u32 << 31) | (44u32 << 16));
            // Free-notify header (TXDONE_HDR_TYPE_6 = 6): [15:0]=len(44), [23:16]=tok_count(16), [31:27]=type(6)
            bus.write32_uncounted(buf, (6u32 << 27) | (16u32 << 16) | 44);
            bus.write32_uncounted(buf + 4, 0);
            bus.write32_uncounted(buf + 8, 0);
            for k in 0..8u32 {
                let t0 = d * 16 + k * 2;
                let t1 = t0 + 1;
                bus.write32_uncounted(buf + 12 + k * 4, (t0 & 0x7FFF) | ((t1 & 0x7FFF) << 15));
            }
        }
        bus.write32_uncounted(DRAM_UNC_TXDONE_DESC + 2 * 16 + 4, 0);
        bus.write32_uncounted(regs::HOSTADPT_TX_DMA_PTR, DRAM_UNC_HOST_OUT);
        bus.write32_uncounted(regs::HOSTADPT_RX_DMA_PTR, DRAM_UNC_HOST_OUT + 0x4000);

        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0200,
            txdone_desc_base: DRAM_UNC_TXDONE_DESC,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            tx_stage_base: [0, 0],
        };
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);
        assert_eq!(token_pool.available(&hal3), tok_avail_init - batch);
        bus.reset_counters();
        let ec3l_reports = ec3l.poll_txdone(&hal3, &ec3l_cfg, 8);
        assert_eq!(ec3l_reports, 2);
        assert_eq!(ec3l.stats.tokens_reclaimed, batch);
        assert_eq!(token_pool.available(&hal3), tok_avail_init);
        let ec3l_b = bus.breakdown();
        let ec3l_ledger = ec3l_b.per_frame(batch as u64);
        assert_eq!(ec3l_b.pcie_reads, 0, "EC3L TXDone hot loop must perform 0 PCIe reads");
        assert!(ec3l_b.sram_ops > 0, "EC3L must touch SRAM token pool on reclaim");

        // --- 4. Hart 4 ERFL (Refill 32 RX descriptors + 32 PG descriptors) ---
        let pg_pool = MsduPgPool::new(SRAM_MSDU_BITMAP, DRAM_UNC_MSDU_PAGES, 8);
        pg_pool.init(&hal4);
        let rx_reg = hif_base.offset(0x0300).unwrap();
        let pg_reg = hif_base.offset(0x0400).unwrap();
        bus.write32_uncounted(rx_reg + 0x0C, batch);
        bus.write32_uncounted(pg_reg + 0x0C, batch);
        let erfl_cfg = ErflConfig {
            hif_base,
            rx_ring_reg_off: [0x0300, 0x0320],
            rx_ring_desc_base: [DRAM_UNC_RX_RING0, 0],
            rx_ring_mask: [255, 0],
            rx_buf_base: DRAM_CACHED_PKT_MEM,
            pg_ring_reg_off: [0x0400, 0x0420, 0x0440],
            pg_ring_desc_base: [DRAM_UNC_PG_RING0, 0, 0],
            pg_ring_mask: [255, 511, 1023],
            rx_bufid_pool: rx_pool,
            msdu_pg_pool: pg_pool,
        };
        let mut erfl = ErflState::new();
        bus.reset_counters();
        let erfl_rx = erfl.refill_rx_ring(&hal4, &erfl_cfg, 0, batch);
        let erfl_pg = erfl.refill_pg_ring(&hal4, &erfl_cfg, 0, batch);
        assert_eq!(erfl_rx, batch);
        assert_eq!(erfl_pg, batch);
        let erfl_b = bus.breakdown();
        let erfl_ledger = erfl_b.per_frame(batch as u64);
        // ERFL reads DIDX once per ring batch (1 RX + 1 PG = exactly 2 PCIe reads amortized over 32 frames)
        assert_eq!(
            erfl_b.pcie_reads, 2,
            "ERFL refill must perform exactly 2 amortized DIDX PCIe reads per batch"
        );

        // Print deterministic hardware-instrumented minimal lower-bound ledger
        println!(
            "\n=== AN7581 Silicon Minimal Lower-Bound Bus/HAL Access Ledger (800 MHz RV32IMC) ===\n\
             [NOTE: Lower-bound bus/HAL model only — excludes RV32IMC instruction CPI & 16 KiB I-Cache misses; see full-feature test below]"
        );
        println!(
            "{:<14} {:>9} {:>9} {:>9} {:>9} {:>9} {:>10} {:>10} {:>11} {:>10}",
            "Pipeline", "ALU/Sync", "SRAM", "DRAM", "MMIO", "PCIe", "PCIeRd/f", "Total/frm", "Max Mpps", "Gbps@1500B"
        );
        for (name, b_raw, l, max_pcie_rd, max_cyc) in [
            ("H1 ERXD v3.0", &erxd_b, &erxd_ledger, 0.0_f64, 1_500.0_f64),
            ("H1 ERXD v3.1", &erxd31_b, &erxd31_ledger, 0.0_f64, 1_500.0_f64),
            ("H2 ETXF tx1", &etxf_b, &etxf_ledger, 0.0_f64, 2_000.0_f64),
            ("H3 EC3L", &ec3l_b, &ec3l_ledger, 0.0_f64, 600.0_f64),
            ("H4 ERFL", &erfl_b, &erfl_ledger, 0.07_f64, 1_500.0_f64),
        ] {
            println!(
                "{:<14} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>10.4} {:>10.1} {:>11.3} {:>10.2}",
                name,
                l.compute_cyc,
                l.sram_cyc,
                l.dram_cyc,
                l.mmio_cyc,
                l.pcie_cyc,
                l.pcie_reads_per_frame,
                l.total_cyc,
                l.max_pps / 1e6,
                l.max_gbps_1500b
            );
            assert!(l.total_cyc > 0.0 && l.total_cyc < max_cyc);
            assert!(l.pcie_reads_per_frame <= max_pcie_rd);
            assert!(
                b_raw.taken_branches > 0,
                "{name}: taken_branches must be actively recorded (not dead 0)"
            );
        }
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_cycle_model_alu_ops_and_mcycle_parity() {
        let bus = CycleSimBus::new();
        let hal = bus.hal::<2>();
        bus.reset_counters();

        // 1 SRAM read, 1 MMIO write, 1 Uncached DRAM read, 1 Cached DRAM miss + 1 hit,
        // 1 fence, 1 0xFC0 writeback, 1 mutex lock+drop
        let _ = hal.read32(0x3E80_0040);
        hal.write32(0x1FB5_0E00, 0x1234);
        let _ = hal.read32(0x4440_0000);
        let _ = hal.read32(0x8450_0000);
        let _ = hal.read32(0x8450_0004);
        hal.fence_rw();
        hal.dcache_wb_inv_line_0xfc0(0x8450_0000);
        {
            let _g = hal.try_lock(3).expect("mutex 3 must be free");
            assert!(bus.any_mutex_held());
        }
        assert!(!bus.any_mutex_held());

        let b = bus.breakdown();
        assert_eq!(b.alu_ops, 5, "5 memory ops must charge exactly 5 ALU address-gen ops");
        assert_eq!(
            b.taken_branches, 2,
            "1 dcache_wb_inv_line_0xfc0 + 1 try_lock must charge 2 taken_branches"
        );
        assert_eq!(b.dcache_wb_invs, 1);
        assert_eq!(b.compute_cycles(), 5 * CYC_ALU + 2 * CYC_TAKEN_BRANCH);
        assert_eq!(b.sram_cycles(), CYC_SRAM);
        assert_eq!(b.mmio_cycles(), CYC_MMIO + 2 * CYC_HW_MUTEX_OP);
        assert_eq!(b.dram_uncached_cycles(), CYC_UNCACHED_DRAM);
        assert_eq!(b.dram_cached_cycles(), CYC_DCACHE_MISS + CYC_DCACHE_HIT);
        assert_eq!(b.barrier_cache_cycles(), CYC_BARRIER + CYC_DCACHE_WB_INV);
        assert_eq!(
            hal.mcycle() as u64,
            b.total_cycles(),
            "CycleCounter::mcycle() must match CycleBreakdown::total_cycles() bit-for-bit"
        );

        let ledger = b.per_frame(4);
        let expected_total = (b.total_cycles() as f64) * 0.25;
        assert!((ledger.total_cyc - expected_total).abs() < 1e-6);
        assert!((ledger.max_pps * expected_total - AN7581_CPU_FREQ_HZ as f64).abs() < 1.0);
    }

    #[test]
    fn test_silicon_cycle_ledger_full_feature_realistic_workload() {
        use npu_eagle_wifi::RXD1_MSEG_BIT;
        use npu_qos_aqm::StaQEngine;

        let bus = CycleSimBus::new();
        let hal1 = bus.hal::<1>();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();
        let batch: u32 = 16;

        const DRAM_UNC_TX_STAGE0: u32 = 0x4448_0000;
        const DRAM_UNC_TXDONE_IDS: u32 = 0x4449_0000;
        const DRAM_CACHED_RX_PKT_POOL: u32 = 0x8470_0000;
        const DRAM_CACHED_TX_PKT_POOL: u32 = 0x8480_0000;

        // --- 1. Hart 1 ERXD with 2-segment chained frames (RXD1_MSEG_BIT -> mseg[1]) ---
        bus.write32_uncounted(SRAM_SESSION_TBL + 5 * 8, SRAM_ADDR_ELEM);
        bus.write32_uncounted(SRAM_SESSION_TBL + 5 * 8 + 4, 0x1F);
        for i in 0..batch {
            let pg = DRAM_UNC_MSDU_PAGES + i * 256;
            // Two chained segments: seg0 (750 B, RXD1_MSEG_BIT=0 -> more segs), seg1 (750 B, RXD1_MSEG_BIT=1 -> last)
            bus.write32_uncounted(pg, DRAM_CACHED_RX_PKT_POOL + (i * 2) * 2048);
            bus.write32_uncounted(pg + 4, 750u32 << 16);
            bus.write32_uncounted(pg + 16, i * 2);
            bus.write32_uncounted(pg + 32, DRAM_CACHED_RX_PKT_POOL + (i * 2 + 1) * 2048);
            bus.write32_uncounted(pg + 36, RXD1_MSEG_BIT | (750u32 << 16));
            bus.write32_uncounted(pg + 48, i * 2 + 1);
            bus.write32_uncounted(pg + MSDU_PG_OWNER_OFF, 0);

            bus.write32_uncounted(SRAM_ADDR_ELEM + i * 8, pg);
            bus.write32_uncounted(SRAM_ADDR_ELEM + i * 8 + 4, 2u32 << 4);

            let e = DRAM_UNC_IND_CMD + (i << 3);
            bus.write32_uncounted(e, 5 | ((i & 0x0FFF) << 16));
            bus.write32_uncounted(e + 4, (0u32 << 29) | 1);
        }
        bus.write32_uncounted(DRAM_UNC_IND_CMD + (batch << 3) + 4, 1u32 << 29);

        let erxd_cfg = ErxdConfig {
            hif_base,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            ind_cmd_ring_base: DRAM_UNC_IND_CMD,
            session_tbl_base: SRAM_SESSION_TBL,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            rx_pkt_buf_base: DRAM_CACHED_RX_PKT_POOL,
        };
        let mut erxd = ErxdState::new();
        bus.reset_counters();
        let erxd_cmds = erxd.poll_batch(&hal1, &erxd_cfg, batch);
        assert_eq!(erxd_cmds, batch);
        let erxd_full_b = bus.breakdown();
        let erxd_full_l = erxd_full_b.per_frame(batch as u64);

        // --- 2. Hart 2 ETXF FullOffload + ECN/L4S marking + tx_pkt_buf_base + uncached DMA ---
        for wcid in 0..64u32 {
            bus.write32_uncounted(WCID_SLOT_BASE + wcid, 0xFFFF_FFFF);
        }
        let invalid_bs = (TX_BUF_WCID_INVALID as u32) << TX_BUF_WCID_SHIFT;
        for tok in 0..512u32 {
            bus.write32_uncounted(SRAM_BUF_STATE + (tok << 1), invalid_bs | (invalid_bs << 16));
        }
        let token_pool = TxTokenPool::new(SRAM_TX_TOK_POOL, 512, SRAM_TX_JUMBO);
        token_pool.init(&hal2, 512);
        // Drain 0..256 so replacement tokens start at 256 (distinct from frame tokens 0..batch)
        for _ in 0..256 {
            assert!(token_pool.alloc_one_unlocked(&hal2).is_some());
        }
        bus.write32_uncounted(
            NPU_MIB_AQM,
            encode_aqm_ctl(1, aqm_flags::EN | aqm_flags::STA_ECN | aqm_flags::STA_DROP),
        );
        // Pre-arm standing queue on wcid=12 with real measured delay (250 ticks > target)
        // so ECN/L4S CE marking path (`try_mark_ce` -> `MarkedEcn`) genuinely executes.
        StaQEngine::reset_sta(&hal2, SRAM_STA_Q41, 12);
        bus.set_mcycle_uncounted(100 << 16);
        StaQEngine::record_sent(&hal2, SRAM_STA_Q41, SRAM_BUF_STATE, 12, 10);
        bus.set_mcycle_uncounted(350 << 16);
        assert_eq!(
            StaQEngine::record_done_tok(&hal2, SRAM_STA_Q41, SRAM_BUF_STATE, 10),
            Some(12)
        );
        for t in 100..170u16 {
            StaQEngine::record_sent(&hal2, SRAM_STA_Q41, SRAM_BUF_STATE, 12, t);
        }

        // Write valid Ethernet (14B) + IPv4 ECT(1) (20B) headers into TX packet pool
        // Slot 0 is warmup (arms CoDel standing-queue timer); slots 1..=batch are measured.
        for i in 0..=batch {
            let pkt_phys = DRAM_CACHED_TX_PKT_POOL + (i << 11);
            // Eth dst(6) + src(6) + EtherType 0x0800 (BE) at bytes 12..14
            bus.write32_uncounted(pkt_phys + 0, 0x1122_3344);
            bus.write32_uncounted(pkt_phys + 4, 0x5566_7788);
            bus.write32_uncounted(pkt_phys + 8, 0x99AA_BBCC);
            // bytes 12..16: EtherType 0x08, 0x00, IPv4 ver/ihl=0x45, DSCP/ECN=0x01 (ECT(1))
            bus.write32_uncounted(pkt_phys + 12, 0x0145_0008);
            // bytes 16..20: total_len=1486, id=0x0001
            bus.write32_uncounted(pkt_phys + 16, 0x0100_CE05);
            // bytes 20..24: flags/frag=0x4000, ttl=64, proto=6 (TCP)
            bus.write32_uncounted(pkt_phys + 20, 0x0640_0040);
            // bytes 24..28: header checksum + src_ip[0..2]
            bus.write32_uncounted(pkt_phys + 24, 0x000A_0000);
            let td = DRAM_UNC_TDMA_RX0 + ((i & 0x3FF) << 5);
            bus.write32_uncounted(td + 4, (1 << 31) | 1500);
            bus.write32_uncounted(td + 8, pkt_phys);
            bus.write32_uncounted(td + 16, 12u32 << 14);
            bus.write32_uncounted(td + 24, 0x0000_0055);
        }

        let etxf_cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base,
            tx_ring_reg_off: [0x0100, 0x0110],
            tx_ring_desc_base: [DRAM_UNC_TX_RING0, DRAM_UNC_TX_RING1],
            tx_buf_space_pg: [DRAM_UNC_TXD_POOL0, DRAM_UNC_TXD_POOL1],
            txd_space: [DRAM_UNC_TXD_POOL0, DRAM_UNC_TXD_POOL1],
            tdma_rx_desc_base: [DRAM_UNC_TDMA_RX0, DRAM_UNC_TDMA_RX1],
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            tx_stage_base: [DRAM_UNC_TX_STAGE0, 0],
            tx_pkt_buf_base: DRAM_CACHED_TX_PKT_POOL,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            aqm_mode: StaQMode::DelayLimit,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
        };
        let mut etxf = EtxfState::new(0x1234);
        // Warmup frame 0 arms CoDel standing-queue timer; then advance past 100ms interval.
        assert_eq!(etxf.poll_batch(&hal2, &etxf_cfg, 0, 1), 1);
        bus.reset_counters();
        bus.set_mcycle_uncounted(2_400 << 16);
        let etxf_sent = etxf.poll_batch(&hal2, &etxf_cfg, 0, batch);
        assert_eq!(etxf_sent, batch);
        assert!(
            etxf.stats.aqm_ecn_marked > 0,
            "Full-feature ETXF workload must genuinely trigger ECN/L4S CE marking (got 0)"
        );
        assert!(
            etxf.sta_q.marks_ecn > 0,
            "StaQEngine must record >= 1 ECN CE mark during full-feature workload"
        );
        // Real `hart2_etxf.rs` writes TX descriptors and ECN CE marks directly via the
        // uncached DRAM alias (`0x4xxx_xxxx`) without issuing `0xFC0` writebacks.
        let etxf_full_b = bus.breakdown();
        let etxf_full_l = etxf_full_b.per_frame(batch as u64);
        assert_eq!(
            etxf_full_b.dcache_wb_invs, 0,
            "Real hart2_etxf uncached DMA path must not emit synthetic 0xFC0 writebacks"
        );
        assert!(
            etxf_full_b.dram_uncached_ops > 0,
            "Real hart2_etxf uncached DMA path must perform uncached DRAM accesses"
        );
        assert_eq!(etxf_full_b.pcie_reads, 0);

        // --- 3. Hart 3 EC3L: TXDONE with txdone_ids_base + drain_out_queues (txq[1] + mseg[1]) ---
        let rx_pool = RxBufIdPool::new(SRAM_RX_BUFID_POOL, 256);
        rx_pool.init(&hal3, 256);
        let txdone_report_base =
            DRAM_CACHED_RX_PKT_POOL + npu_eagle_wifi::hart2_etxf::EAGLE_PKT_HEADROOM;
        bus.write32_uncounted(DRAM_UNC_TXDONE_IDS, 0x0001_0000);
        bus.write32_uncounted(DRAM_UNC_TXDONE_DESC, txdone_report_base);
        bus.write32_uncounted(DRAM_UNC_TXDONE_DESC + 4, (1u32 << 31) | (44u32 << 16));
        bus.write32_uncounted(txdone_report_base, (6u32 << 27) | (16u32 << 16) | 44);
        for k in 0..8u32 {
            let t0 = k * 2;
            let t1 = t0 + 1;
            bus.write32_uncounted(
                txdone_report_base + 12 + k * 4,
                (t0 & 0x7FFF) | ((t1 & 0x7FFF) << 15),
            );
        }
        bus.write32_uncounted(DRAM_UNC_TXDONE_DESC + 16 + 4, 0);
        bus.write32_uncounted(regs::HOSTADPT_TX_DMA_PTR, DRAM_UNC_HOST_OUT);
        bus.write32_uncounted(regs::HOSTADPT_RX_DMA_PTR, DRAM_UNC_HOST_OUT + 0x4000);

        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0200,
            txdone_desc_base: DRAM_UNC_TXDONE_DESC,
            txdone_ring_size: 512,
            txdone_ids_base: DRAM_UNC_TXDONE_IDS,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: DRAM_CACHED_RX_PKT_POOL,
            tx_pkt_buf_base: DRAM_CACHED_TX_PKT_POOL,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            tx_stage_base: [DRAM_UNC_TX_STAGE0, 0],
        };
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);
        bus.reset_counters();
        let reports = ec3l.poll_txdone(&hal3, &ec3l_cfg, 8);
        let drained = ec3l.drain_out_queues(&hal3, &ec3l_cfg);
        assert_eq!(reports, 1);
        assert!(drained > 0, "EC3L drain_out_queues must drain Hart 1 mseg/txq frames to HostAdaptor");
        let ec3l_full_b = bus.breakdown();
        let ec3l_full_l = ec3l_full_b.per_frame(batch as u64);

        println!(
            "\n=== AN7581 Silicon Full-Feature Realistic Workload Ledger (ECN/L4S CE={} + 2-Seg RX + Host Drain + Uncached DMA) ===\n\
             [NOTE: Relative Bus/HAL regression model only — taken_branches is a HAL-op proxy; excludes RV32IMC instruction CPI & 16 KiB I-Cache misses]",
            etxf.stats.aqm_ecn_marked
        );
        println!(
            "{:<18} {:>9} {:>9} {:>9} {:>9} {:>9} {:>10} {:>11} {:>10}",
            "Workload", "ALU/Br", "SRAM", "DRAM", "MMIO", "PCIe", "Total/frm", "Max Mpps", "Gbps@1500B"
        );
        for (name, b_raw, l) in [
            ("H1 ERXD 2-seg", &erxd_full_b, &erxd_full_l),
            ("H2 ETXF ECN+Unc", &etxf_full_b, &etxf_full_l),
            ("H3 EC3L+Drain", &ec3l_full_b, &ec3l_full_l),
        ] {
            println!(
                "{:<18} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>10.1} {:>11.3} {:>10.2}",
                name,
                l.compute_cyc,
                l.sram_cyc,
                l.dram_cyc,
                l.mmio_cyc,
                l.pcie_cyc,
                l.total_cyc,
                l.max_pps / 1e6,
                l.max_gbps_1500b
            );
            assert!(b_raw.taken_branches > 0);
            assert!(l.total_cyc > 0.0);
        }
        assert!(
            erxd_full_l.total_cyc > 730.1,
            "Full-feature 2-seg ERXD must strictly exceed minimal lower bound (730.1 cyc/frm)"
        );
        assert!(
            etxf_full_l.total_cyc > 1039.1,
            "Full-feature ETXF with real ECN/L4S CE + uncached DMA path must strictly exceed minimal lower bound (1039.1 cyc/frm)"
        );
        assert!(
            ec3l_full_l.total_cyc > 197.3,
            "Full-feature EC3L with txdone_ids_base + drain_out_queues must strictly exceed Wave 9 M4 lower bound (197.3 cyc/frm; Wave 9 measured 197.4 after A1 Hart3 lock-free optimization)"
        );
    }

    #[test]
    fn test_wave6_cycle_model_per_hart_dcache_isolation() {
        let bus = CycleSimBus::new();
        let hal1 = bus.hal::<1>();
        let hal2 = bus.hal::<2>();
        let addr = DRAM_CACHED_PKT_MEM + 0x100;
        bus.write32_uncounted(addr, 0xCAFE_BABE);

        // Hart 1 first read: D-Cache miss; second read: D-Cache hit.
        assert_eq!(hal1.read32(addr), 0xCAFE_BABE);
        assert_eq!(hal1.read32(addr), 0xCAFE_BABE);
        let b1 = bus.breakdown();
        assert_eq!(b1.dram_dcache_misses, 1);
        assert_eq!(b1.dram_dcache_hits, 1);

        // Hart 2 has its own private 8 KiB D-Cache: first read of the same address MUST miss.
        assert_eq!(hal2.read32(addr), 0xCAFE_BABE);
        assert_eq!(hal2.read32(addr), 0xCAFE_BABE);
        let b2 = bus.breakdown();
        assert_eq!(
            b2.dram_dcache_misses, 2,
            "Hart 1 fill must not warm Hart 2's private D-Cache"
        );
        assert_eq!(b2.dram_dcache_hits, 2);

        // Hart 1 invalidates its own line (0xFC2): Hart 1 misses again, Hart 2 still hits.
        hal1.dcache_inv_line_0xfc2(addr);
        assert_eq!(hal1.read32(addr), 0xCAFE_BABE);
        assert_eq!(hal2.read32(addr), 0xCAFE_BABE);
        let b3 = bus.breakdown();
        assert_eq!(b3.dram_dcache_misses, 3);
        assert_eq!(b3.dram_dcache_hits, 3);
    }

    #[test]
    fn test_wave6_cycle_model_cluster_storage_uncached_dram_ledger() {
        // `CLUSTER_STORAGE` lives in `.dram_bss` (~0x841B_0000 cached), accessed uncached
        // via `0x441B_0000` (`phys - 0x4000_0000`) for lock-free cross-hart DMA/IPC coherence.
        const CLUSTER_STORAGE_UNCACHED_BASE: u32 = 0x441B_0000;
        assert_eq!(
            classify_addr(CLUSTER_STORAGE_UNCACHED_BASE),
            MemRegion::UncachedDram
        );
        assert_eq!(CYC_HW_MUTEX_OP, 100);

        let bus = CycleSimBus::new();
        let hal1 = bus.hal::<1>();
        let hal2 = bus.hal::<2>();

        // Hart 1 writes 4 words into CLUSTER_STORAGE uncached alias; Hart 2 reads them back.
        for i in 0..4u32 {
            hal1.write32(CLUSTER_STORAGE_UNCACHED_BASE + i * 4, 0xA500_0000 | i);
        }
        for i in 0..4u32 {
            assert_eq!(
                hal2.read32(CLUSTER_STORAGE_UNCACHED_BASE + i * 4),
                0xA500_0000 | i
            );
        }

        let b = bus.breakdown();
        assert_eq!(b.dram_uncached_ops, 8);
        assert_eq!(b.dram_dcache_hits, 0);
        assert_eq!(b.dram_dcache_misses, 0);
        assert_eq!(b.dram_uncached_cycles(), 8 * CYC_UNCACHED_DRAM);
        assert_eq!(b.total_cycles(), 8 * (CYC_UNCACHED_DRAM + CYC_ALU));

        // Verify calibrated HW mutex cost (lock + unlock = 2 * CYC_HW_MUTEX_OP = 200 cyc).
        bus.reset_counters();
        {
            let _g = hal1.try_lock(3).expect("mutex 3 must lock");
        }
        let bm = bus.breakdown();
        assert_eq!(bm.mutex_ops, 2);
        assert_eq!(bm.mmio_cycles(), 2 * CYC_HW_MUTEX_OP);
    }

    #[test]
    fn test_wave9_m4_cycle_model_dual_tx_sram_hot_0xfc2_batch_free_didx_cache_emlsr_bypass() {
        // Wave 9 M4 architectural cycle-cost model comparing Wave 8 baseline vs Wave 9 M4:
        // 1. `.sram_hot` Data SRAM (0x3E90_0100, 10 cyc) vs `.dram_bss` uncached (0x441B_0000, 80 cyc)
        // 2. Dual-core H2 (6G) + H5 (5G) lock-free SPSC token pool (0 HW_MUTEX vs HW_MUTEX 3/4)
        // 3. Hart 1 `tdma_tx_didx_cached` (1 MMIO read / 32 frames vs 32 MMIO reads)
        // 4. Hart 1 `MsduPgPool::free_batch` (1 HW_MUTEX 19 / 16 pages vs 16 HW_MUTEX 19)
        // 5. Hart 1/3 `0xFC2` D-Cache invalidate + cached read (MSDU 128B page & TXDONE report)
        // 6. `EMLSR_ARMED_COUNT == 0` Data SRAM scalar bypass (10 cyc vs 80 cyc uncached WCID lookup)
        const SRAM_HOT_BASE: u32 = 0x3E90_0100;
        const DRAM_BSS_UNCACHED_BASE: u32 = 0x441B_0000;
        const TDMA_TX_DIDX0_REG: u32 = 0x1FB5_080C;
        const MSDU_PG_UNCACHED: u32 = 0x4430_0000;
        const MSDU_PG_CACHED: u32 = 0x8430_0000;
        const TXDONE_UNCACHED: u32 = 0x4446_0000;
        const TXDONE_CACHED: u32 = 0x8446_0000;
        const FRAMES: u64 = 32;

        // --- A. Wave 8 Baseline Per-Frame Access Pattern (32 frames) ---
        let bus_w8 = CycleSimBus::new();
        let h1_w8 = bus_w8.hal::<1>();
        let h2_w8 = bus_w8.hal::<2>();
        let h3_w8 = bus_w8.hal::<3>();
        bus_w8.reset_counters();
        for i in 0..FRAMES as u32 {
            // H1: uncached HotEagleWifiHooks state (4 words), per-frame TDMA_TX_DIDX0 MMIO read,
            // 16-word uncached MSDU page reads, per-page HW_MUTEX 19 free (1 page / 2 frames).
            for w in 0..4u32 {
                let _ = h1_w8.read32(DRAM_BSS_UNCACHED_BASE + w * 4);
            }
            let _ = h1_w8.read32(TDMA_TX_DIDX0_REG);
            for w in 0..20u32 {
                let _ = h1_w8.read32(MSDU_PG_UNCACHED + ((i & 7) * 128) + w * 4);
            }
            if (i & 1) == 0 {
                let _g = h1_w8.try_lock(19).unwrap();
            }
            // H2: uncached state (4 words), HW_MUTEX 3 token alloc (1 per 8 frames), uncached eMLSR lookup.
            for w in 0..4u32 {
                let _ = h2_w8.read32(DRAM_BSS_UNCACHED_BASE + 0x40 + w * 4);
            }
            if (i & 7) == 0 {
                let _g = h2_w8.try_lock(3).unwrap();
            }
            let _ = h2_w8.read32(WCID_SLOT_BASE + (i & 63) * 4);
            // H3: HW_MUTEX 4 token free (1 per 16 frames), uncached TXDONE 12 words, uncached eMLSR lookup.
            if (i & 15) == 0 {
                let _g = h3_w8.try_lock(4).unwrap();
                for w in 0..12u32 {
                    let _ = h3_w8.read32(TXDONE_UNCACHED + w * 4);
                }
            }
            let _ = h3_w8.read32(WCID_SLOT_BASE + (i & 63) * 4);
        }
        let w8_total = bus_w8.breakdown().total_cycles();
        let w8_per_frame = bus_w8.breakdown().per_frame(FRAMES);

        // --- B. Wave 9 M4 Optimized Pattern (H1 + dual H2/H5 + H3, 32 frames) ---
        let bus_w9 = CycleSimBus::new();
        let h1_w9 = bus_w9.hal::<1>();
        let h2_w9 = bus_w9.hal::<2>();
        let h3_w9 = bus_w9.hal::<3>();
        let h5_w9 = bus_w9.hal::<5>();
        bus_w9.reset_counters();

        // H1 cached TDMA_TX_DIDX0: 1 MMIO refresh per 32-frame batch
        let _ = h1_w9.read32(TDMA_TX_DIDX0_REG);
        for i in 0..FRAMES as u32 {
            // H1: .sram_hot state (10 cyc/word), 2x0xFC2 + cached 20-word MSDU page read
            for w in 0..4u32 {
                let _ = h1_w9.read32(SRAM_HOT_BASE + w * 4);
            }
            let pg_c = MSDU_PG_CACHED + (i & 7) * 128;
            let _ = h1_w9.read32(MSDU_PG_UNCACHED + (i & 7) * 128 + MSDU_PG_OWNER_OFF);
            h1_w9.rmb();
            h1_w9.dcache_inv_line_0xfc2(pg_c);
            h1_w9.dcache_inv_line_0xfc2(pg_c + 64);
            for w in 0..20u32 {
                let _ = h1_w9.read32(pg_c + w * 4);
            }
            // Dual-core TX: even frames on Hart 2 (6G), odd frames on Hart 5 (5G)
            // .sram_hot state (10 cyc), lock-free SPSC (0 HW_MUTEX), EMLSR_ARMED_COUNT==0 scalar check (10 cyc)
            if (i & 1) == 0 {
                for w in 0..4u32 {
                    let _ = h2_w9.read32(SRAM_HOT_BASE + 0x40 + w * 4);
                }
                let _ = h2_w9.read32(SRAM_HOT_BASE + 0x100); // EMLSR_ARMED_COUNT == 0
            } else {
                for w in 0..4u32 {
                    let _ = h5_w9.read32(SRAM_HOT_BASE + 0x80 + w * 4);
                }
                let _ = h5_w9.read32(SRAM_HOT_BASE + 0x100); // EMLSR_ARMED_COUNT == 0
            }
            // H3: lock-free elastic SPSC reclaim (0 HW_MUTEX 4), 0xFC2 + cached TXDONE read,
            // EMLSR_ARMED_COUNT == 0 Data SRAM scalar skip (10 cyc).
            if (i & 15) == 0 {
                let _ = h3_w9.read32(TXDONE_UNCACHED); // uncached hdr for raw_len
                h3_w9.dcache_inv_line_0xfc2(TXDONE_CACHED);
                for w in 1..12u32 {
                    let _ = h3_w9.read32(TXDONE_CACHED + w * 4);
                }
            }
            let _ = h3_w9.read32(SRAM_HOT_BASE + 0x100);
        }
        // H1 MsduPgPool::free_batch: 1 single HW_MUTEX 19 for all 16 pages in batch
        {
            let _g = h1_w9.try_lock(19).unwrap();
        }

        let w9_b = bus_w9.breakdown();
        let w9_total = w9_b.total_cycles();
        let w9_per_frame = w9_b.per_frame(FRAMES);

        // Dual-core aggregate TX throughput budget scales 2x (H2 + H5 = 1,600 MHz effective TX clock).
        let dual_tx_effective_hz = AN7581_CPU_FREQ_HZ * 2;
        assert_eq!(dual_tx_effective_hz, 1_600_000_000);
        assert_eq!(w9_b.mutex_ops, 2, "Wave 9 must hold only 1 batched HW_MUTEX 19 (lock+unlock = 2 ops)");
        assert!(
            w9_total * 2 < w8_total,
            "Wave 9 M4 optimizations must cut modeled bus cycles by >50% (w8={w8_total}, w9={w9_total})"
        );
        assert!(
            w9_per_frame.total_cyc < w8_per_frame.total_cyc * 0.45,
            "Wave 9 per-frame cycles ({:.1}) must beat 45% of Wave 8 ({:.1})",
            w9_per_frame.total_cyc,
            w8_per_frame.total_cyc
        );
        println!(
            "\n=== Wave 9 M4 Cycle-Model Projection (32 frames, H2+H5 1600 MHz Dual-TX + .sram_hot + 0xFC2 + free_batch) ===\n\
             Wave 8 Baseline : {:.1} cyc/frm (total={} cyc, mutex_ops={})\n\
             Wave 9 M4       : {:.1} cyc/frm (total={} cyc, mutex_ops={}, speedup={:.2}x)",
            w8_per_frame.total_cyc,
            w8_total,
            bus_w8.breakdown().mutex_ops,
            w9_per_frame.total_cyc,
            w9_total,
            w9_b.mutex_ops,
            w8_per_frame.total_cyc / w9_per_frame.total_cyc
        );
    }
}
