//! Host software bus simulator (`SimBus` / `SimHal`) and deterministic differential /
//! boundary stress tests for Stage N1 (`npu-hal-iface`, `npu-qos-aqm`, `npu-eagle-wifi`).

#![forbid(unsafe_code)]

pub mod chaos_n1;
pub mod chaos_wave9_m4;
pub mod cycle_model;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use npu_hal_iface::{
    CacheOps, CycleCounter, DmaRingOps, HartInfo, HwMutexGuard, HwMutexOps, MmioOps, HW_MUTEX_COUNT,
};

const PAGE_SHIFT: u32 = 12;
const PAGE_SIZE: usize = 1 << PAGE_SHIFT;
const PAGE_MASK: u32 = (PAGE_SIZE as u32) - 1;
const DCACHE_LINE_MASK: u32 = !63u32;

/// Classification of non-coherent D-Cache coherency violations on AN7581 silicon.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DcacheViolationKind {
    /// Cached DRAM line written by `writer_hart` without `0xFC0` writeback before DMA / uncached / peer read.
    DirtyLineMissingWriteback0xFc0 {
        writer_hart: u8,
        reader_hart: Option<u8>,
    },
    /// Cached DRAM line modified externally (DMA / uncached write) and read by `reader_hart` without `0xFC2` invalidate.
    StaleLineMissingInvalidate0xFc2 { reader_hart: u8 },
    /// Dirty cached DRAM line invalidated via `0xFC2` without prior `0xFC0` writeback (silent data loss on silicon).
    DirtyLineInvalidatedWithoutWriteback { hart_id: u8 },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DcacheViolation {
    pub line_addr: u32,
    pub kind: DcacheViolationKind,
}

#[derive(Copy, Clone, Debug, Default)]
struct DcacheLineState {
    valid: bool,
    dirty: bool,
    /// Per-byte staleness mask within the 64-byte cache line (bit `i` = byte `i` modified
    /// in DRAM via DMA/uncached write since this hart filled the line).
    stale_mask: u64,
}

#[inline]
const fn line_byte_mask(addr: u32, width: u32) -> u64 {
    let off = addr & 63;
    let max_w = 64 - off;
    let clamped = if width == 0 {
        1
    } else if width > max_w {
        max_w
    } else {
        width
    };
    let bits = if clamped >= 64 {
        u64::MAX
    } else {
        (1u64 << clamped) - 1
    };
    bits << off
}

#[inline]
const fn is_cached_dram(addr: u32) -> bool {
    addr >= 0x8000_0000 && addr < 0xC000_0000
}

#[inline]
const fn is_uncached_dram(addr: u32) -> bool {
    addr >= 0x4000_0000 && addr < 0x8000_0000
}

#[inline]
const fn canonical_dram_addr(addr: u32) -> u32 {
    if is_uncached_dram(addr) {
        addr.wrapping_add(0x4000_0000)
    } else {
        addr
    }
}

/// Telemetry counters recorded by `SimBus` for strict MMIO / cache / lock assertions.
#[derive(Clone, Debug, Default)]
pub struct BusStats {
    pub read32_counts: BTreeMap<u32, u32>,
    pub write32_counts: BTreeMap<u32, u32>,
    pub fences: u32,
    pub rmbs: u32,
    pub wmbs: u32,
    pub dcache_inv_lines: Vec<u32>,
    pub dcache_wb_inv_lines: Vec<u32>,
    pub mutex_acquires: u32,
    pub mutex_releases: u32,
    pub mutex_oob_rejects: u32,
    pub mutex_port_alias_collisions: u32,
    pub dcache_violations: Vec<DcacheViolation>,
}

struct BusInner {
    pages: BTreeMap<u32, [u8; PAGE_SIZE]>,
    mcycle: u32,
    mutex_owner_port: [Option<u8>; HW_MUTEX_COUNT as usize],
    mutex_owner_hart: [Option<u8>; HW_MUTEX_COUNT as usize],
    dcache_coherency_enabled: bool,
    dcache_panic_on_violation: bool,
    dcache_lines: BTreeMap<(u8, u32), DcacheLineState>,
    stats: BusStats,
}

impl Default for BusInner {
    fn default() -> Self {
        Self {
            pages: BTreeMap::new(),
            mcycle: 0,
            mutex_owner_port: [None; HW_MUTEX_COUNT as usize],
            mutex_owner_hart: [None; HW_MUTEX_COUNT as usize],
            // Wave 6 F-03: D-Cache coherency auditing is enabled & strict by default.
            dcache_coherency_enabled: true,
            dcache_panic_on_violation: true,
            dcache_lines: BTreeMap::new(),
            stats: BusStats::default(),
        }
    }
}

impl BusInner {
    fn backing_addr(&self, addr: u32) -> u32 {
        if self.dcache_coherency_enabled {
            canonical_dram_addr(addr)
        } else {
            addr
        }
    }

    fn read_byte(&self, addr: u32) -> u8 {
        let ba = self.backing_addr(addr);
        let page = ba >> PAGE_SHIFT;
        let off = (ba & PAGE_MASK) as usize;
        self.pages.get(&page).map_or(0, |p| p[off])
    }

    fn write_byte(&mut self, addr: u32, val: u8) {
        let ba = self.backing_addr(addr);
        let page = ba >> PAGE_SHIFT;
        let off = (ba & PAGE_MASK) as usize;
        let buf = self.pages.entry(page).or_insert([0u8; PAGE_SIZE]);
        buf[off] = val;
    }

    fn record_dcache_violation(&mut self, v: DcacheViolation) {
        let should_panic = self.dcache_panic_on_violation;
        self.stats.dcache_violations.push(v.clone());
        if should_panic {
            panic!("SimBus D-Cache coherency violation: {:?}", v);
        }
    }

    fn for_each_line_segment(addr: u32, width: u32, mut f: impl FnMut(u32, u64)) {
        let mut rem = width.max(1);
        let mut cur = addr;
        while rem > 0 {
            let line = cur & DCACHE_LINE_MASK;
            let off = cur & 63;
            let take = rem.min(64 - off);
            let mask = line_byte_mask(cur, take);
            f(line, mask);
            cur = cur.wrapping_add(take);
            rem -= take;
        }
    }

    fn on_hart_read(&mut self, hart_id: u8, addr: u32, width: u32) {
        if !self.dcache_coherency_enabled {
            return;
        }
        if is_cached_dram(addr) {
            Self::for_each_line_segment(addr, width, |line, mask| {
                let dirty_peer = self
                    .dcache_lines
                    .iter()
                    .find(|(&(h, l), st)| h != hart_id && l == line && st.dirty)
                    .map(|(&(h, _), _)| h);
                if let Some(writer_hart) = dirty_peer {
                    self.record_dcache_violation(DcacheViolation {
                        line_addr: line,
                        kind: DcacheViolationKind::DirtyLineMissingWriteback0xFc0 {
                            writer_hart,
                            reader_hart: Some(hart_id),
                        },
                    });
                }
                let is_stale = self
                    .dcache_lines
                    .get(&(hart_id, line))
                    .is_some_and(|st| st.valid && (st.stale_mask & mask) != 0);
                if is_stale {
                    self.record_dcache_violation(DcacheViolation {
                        line_addr: line,
                        kind: DcacheViolationKind::StaleLineMissingInvalidate0xFc2 {
                            reader_hart: hart_id,
                        },
                    });
                }
                let entry = self.dcache_lines.entry((hart_id, line)).or_default();
                entry.valid = true;
            });
        } else if is_uncached_dram(addr) {
            let canon = canonical_dram_addr(addr);
            Self::for_each_line_segment(canon, width, |line, _mask| {
                let dirty_any = self
                    .dcache_lines
                    .iter()
                    .find(|(&(_, l), st)| l == line && st.dirty)
                    .map(|(&(h, _), _)| h);
                if let Some(writer_hart) = dirty_any {
                    self.record_dcache_violation(DcacheViolation {
                        line_addr: line,
                        kind: DcacheViolationKind::DirtyLineMissingWriteback0xFc0 {
                            writer_hart,
                            reader_hart: Some(hart_id),
                        },
                    });
                }
            });
        }
    }

    fn on_hart_write(&mut self, hart_id: u8, addr: u32, width: u32) {
        if !self.dcache_coherency_enabled {
            return;
        }
        if is_cached_dram(addr) {
            Self::for_each_line_segment(addr, width, |line, mask| {
                let dirty_peer = self
                    .dcache_lines
                    .iter()
                    .find(|(&(h, l), st)| h != hart_id && l == line && st.dirty)
                    .map(|(&(h, _), _)| h);
                if let Some(writer_hart) = dirty_peer {
                    self.record_dcache_violation(DcacheViolation {
                        line_addr: line,
                        kind: DcacheViolationKind::DirtyLineMissingWriteback0xFc0 {
                            writer_hart,
                            reader_hart: Some(hart_id),
                        },
                    });
                }
                let is_stale = self
                    .dcache_lines
                    .get(&(hart_id, line))
                    .is_some_and(|st| st.valid && (st.stale_mask & mask) != 0);
                if is_stale {
                    self.record_dcache_violation(DcacheViolation {
                        line_addr: line,
                        kind: DcacheViolationKind::StaleLineMissingInvalidate0xFc2 {
                            reader_hart: hart_id,
                        },
                    });
                }
                let entry = self.dcache_lines.entry((hart_id, line)).or_default();
                entry.valid = true;
                entry.dirty = true;
                entry.stale_mask &= !mask;
            });
        } else if is_uncached_dram(addr) {
            let canon = canonical_dram_addr(addr);
            Self::for_each_line_segment(canon, width, |line, mask| {
                for (&(_, l), st) in self.dcache_lines.iter_mut() {
                    if l == line && st.valid {
                        st.stale_mask |= mask;
                    }
                }
            });
        }
    }

    fn on_dcache_inv(&mut self, hart_id: u8, addr: u32) {
        if !self.dcache_coherency_enabled {
            return;
        }
        let line = canonical_dram_addr(addr) & DCACHE_LINE_MASK;
        let is_dirty = self
            .dcache_lines
            .get(&(hart_id, line))
            .is_some_and(|st| st.valid && st.dirty);
        if is_dirty {
            self.record_dcache_violation(DcacheViolation {
                line_addr: line,
                kind: DcacheViolationKind::DirtyLineInvalidatedWithoutWriteback { hart_id },
            });
        }
        self.dcache_lines.remove(&(hart_id, line));
    }

    fn on_dcache_wb_inv(&mut self, hart_id: u8, addr: u32) {
        let line = canonical_dram_addr(addr) & DCACHE_LINE_MASK;
        self.dcache_lines.remove(&(hart_id, line));
    }
}

/// Shared software-simulated Ring / DRAM / SRAM / MMIO bus.
#[derive(Clone, Default)]
pub struct SimBus {
    inner: Rc<RefCell<BusInner>>,
}

impl SimBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn hal<const HART_ID: u8>(&self) -> SimHal<HART_ID> {
        SimHal { bus: self.clone() }
    }

    pub fn set_mcycle(&self, cycles: u32) {
        self.inner.borrow_mut().mcycle = cycles;
    }

    pub fn advance_mcycle(&self, delta: u32) {
        let mut inner = self.inner.borrow_mut();
        inner.mcycle = inner.mcycle.wrapping_add(delta);
    }

    pub fn write_bytes(&self, addr: u32, data: &[u8]) {
        let mut inner = self.inner.borrow_mut();
        for (i, &b) in data.iter().enumerate() {
            inner.write_byte(addr.wrapping_add(i as u32), b);
        }
    }

    pub fn read_bytes(&self, addr: u32, len: usize) -> Vec<u8> {
        let inner = self.inner.borrow();
        (0..len)
            .map(|i| inner.read_byte(addr.wrapping_add(i as u32)))
            .collect()
    }

    pub fn enable_dcache_coherency(&self, panic_on_violation: bool) {
        let mut inner = self.inner.borrow_mut();
        inner.dcache_coherency_enabled = true;
        inner.dcache_panic_on_violation = panic_on_violation;
        inner.dcache_lines.clear();
        inner.stats.dcache_violations.clear();
    }

    /// Explicit opt-out for pure logic stub tests that do not model DRAM cache lines.
    pub fn disable_dcache_coherency_for_test(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.dcache_coherency_enabled = false;
        inner.dcache_panic_on_violation = false;
        inner.dcache_lines.clear();
        inner.stats.dcache_violations.clear();
    }

    pub fn dcache_violations(&self) -> Vec<DcacheViolation> {
        self.inner.borrow().stats.dcache_violations.clone()
    }

    /// Simulate external Host/NIC DMA writing to DRAM; marks any valid cached line as stale
    /// so subsequent hart reads without `0xFC2` invalidate are caught.
    pub fn dma_write_bytes(&self, phys_addr: u32, data: &[u8]) {
        let mut inner = self.inner.borrow_mut();
        let canonical = canonical_dram_addr(phys_addr);
        for (i, &b) in data.iter().enumerate() {
            let a = canonical.wrapping_add(i as u32);
            inner.write_byte(a, b);
            if inner.dcache_coherency_enabled {
                let line = a & DCACHE_LINE_MASK;
                let bit = 1u64 << (a & 63);
                for (&(_, l), st) in inner.dcache_lines.iter_mut() {
                    if l == line && st.valid {
                        st.stale_mask |= bit;
                    }
                }
            }
        }
    }

    pub fn dma_write32(&self, phys_addr: u32, val: u32) {
        self.dma_write_bytes(phys_addr, &val.to_le_bytes());
    }

    /// Simulate external Host/NIC DMA reading DRAM; flags any hart holding a dirty line
    /// without `0xFC0` writeback.
    pub fn dma_read_bytes(&self, phys_addr: u32, len: usize) -> Vec<u8> {
        let mut inner = self.inner.borrow_mut();
        let canonical = canonical_dram_addr(phys_addr);
        if inner.dcache_coherency_enabled && len > 0 {
            let start_line = canonical & DCACHE_LINE_MASK;
            let end_line = canonical.wrapping_add((len as u32).saturating_sub(1)) & DCACHE_LINE_MASK;
            let mut line = start_line;
            loop {
                let dirty_writer = inner
                    .dcache_lines
                    .iter()
                    .find(|(&(_, l), st)| l == line && st.dirty)
                    .map(|(&(h, _), _)| h);
                if let Some(writer_hart) = dirty_writer {
                    inner.record_dcache_violation(DcacheViolation {
                        line_addr: line,
                        kind: DcacheViolationKind::DirtyLineMissingWriteback0xFc0 {
                            writer_hart,
                            reader_hart: None,
                        },
                    });
                }
                if line == end_line {
                    break;
                }
                line = line.wrapping_add(64);
            }
        }
        (0..len)
            .map(|i| inner.read_byte(canonical.wrapping_add(i as u32)))
            .collect()
    }

    pub fn dma_read32(&self, phys_addr: u32) -> u32 {
        let b = self.dma_read_bytes(phys_addr, 4);
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    pub fn stats(&self) -> BusStats {
        self.inner.borrow().stats.clone()
    }

    pub fn reset_stats(&self) {
        self.inner.borrow_mut().stats = BusStats::default();
    }

    pub fn any_mutex_held(&self) -> bool {
        self.inner.borrow().mutex_owner_port.iter().any(|p| p.is_some())
    }
}

/// Zero-unsafe host HAL implementation backed by `SimBus`.
#[derive(Clone)]
pub struct SimHal<const HART_ID: u8> {
    bus: SimBus,
}

pub struct SimMutexGuard {
    bus: SimBus,
    id: u8,
    port: u8,
}

impl HwMutexGuard for SimMutexGuard {
    fn mutex_id(&self) -> u8 {
        self.id
    }
}

impl Drop for SimMutexGuard {
    fn drop(&mut self) {
        let mut inner = self.bus.inner.borrow_mut();
        let idx = self.id as usize;
        if idx < HW_MUTEX_COUNT as usize && inner.mutex_owner_port[idx] == Some(self.port) {
            inner.mutex_owner_port[idx] = None;
            inner.mutex_owner_hart[idx] = None;
            inner.stats.mutex_releases += 1;
        }
    }
}

impl<const HART_ID: u8> MmioOps for SimHal<HART_ID> {
    fn read32(&self, addr: u32) -> u32 {
        let mut inner = self.bus.inner.borrow_mut();
        inner.on_hart_read(HART_ID, addr, 4);
        *inner.stats.read32_counts.entry(addr).or_insert(0) += 1;
        let b0 = inner.read_byte(addr) as u32;
        let b1 = inner.read_byte(addr.wrapping_add(1)) as u32;
        let b2 = inner.read_byte(addr.wrapping_add(2)) as u32;
        let b3 = inner.read_byte(addr.wrapping_add(3)) as u32;
        b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
    }

    fn write32(&self, addr: u32, val: u32) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.on_hart_write(HART_ID, addr, 4);
        *inner.stats.write32_counts.entry(addr).or_insert(0) += 1;
        inner.write_byte(addr, (val & 0xFF) as u8);
        inner.write_byte(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
        inner.write_byte(addr.wrapping_add(2), ((val >> 16) & 0xFF) as u8);
        inner.write_byte(addr.wrapping_add(3), ((val >> 24) & 0xFF) as u8);
    }

    fn read16(&self, addr: u32) -> u16 {
        let mut inner = self.bus.inner.borrow_mut();
        inner.on_hart_read(HART_ID, addr, 2);
        let b0 = inner.read_byte(addr) as u16;
        let b1 = inner.read_byte(addr.wrapping_add(1)) as u16;
        b0 | (b1 << 8)
    }

    fn write16(&self, addr: u32, val: u16) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.on_hart_write(HART_ID, addr, 2);
        inner.write_byte(addr, (val & 0xFF) as u8);
        inner.write_byte(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
    }

    fn read8(&self, addr: u32) -> u8 {
        let mut inner = self.bus.inner.borrow_mut();
        inner.on_hart_read(HART_ID, addr, 1);
        inner.read_byte(addr)
    }

    fn write8(&self, addr: u32, val: u8) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.on_hart_write(HART_ID, addr, 1);
        inner.write_byte(addr, val);
    }
}

impl<const HART_ID: u8> CacheOps for SimHal<HART_ID> {
    fn fence_rw(&self) {
        self.bus.inner.borrow_mut().stats.fences += 1;
    }

    fn rmb(&self) {
        self.bus.inner.borrow_mut().stats.rmbs += 1;
    }

    fn wmb(&self) {
        self.bus.inner.borrow_mut().stats.wmbs += 1;
    }

    fn dcache_inv_line_0xfc2(&self, addr: u32) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.stats.dcache_inv_lines.push(addr);
        inner.on_dcache_inv(HART_ID, addr);
    }

    fn dcache_wb_inv_line_0xfc0(&self, addr: u32) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.stats.dcache_wb_inv_lines.push(addr);
        inner.on_dcache_wb_inv(HART_ID, addr);
    }
}

impl<const HART_ID: u8> CycleCounter for SimHal<HART_ID> {
    fn mcycle(&self) -> u32 {
        self.bus.inner.borrow().mcycle
    }
}

impl<const HART_ID: u8> HartInfo for SimHal<HART_ID> {
    fn hart_id(&self) -> u8 {
        HART_ID
    }
}

impl<const HART_ID: u8> HwMutexOps for SimHal<HART_ID> {
    type Guard<'a> = SimMutexGuard where Self: 'a;

    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        let mut inner = self.bus.inner.borrow_mut();
        if (id as usize) >= (HW_MUTEX_COUNT as usize) {
            inner.stats.mutex_oob_rejects += 1;
            return None;
        }
        let idx = id as usize;
        let port = HART_ID % 4;
        if let Some(owner_port) = inner.mutex_owner_port[idx] {
            if owner_port == port && inner.mutex_owner_hart[idx] != Some(HART_ID) {
                inner.stats.mutex_port_alias_collisions += 1;
            }
            return None;
        }
        inner.mutex_owner_port[idx] = Some(port);
        inner.mutex_owner_hart[idx] = Some(HART_ID);
        inner.stats.mutex_acquires += 1;
        Some(SimMutexGuard {
            bus: self.bus.clone(),
            id,
            port,
        })
    }
}

impl<const HART_ID: u8> DmaRingOps for SimHal<HART_ID> {
    fn ring_read_didx(&self, base: u32) -> u32 {
        self.read32(base.wrapping_add(0x0C))
    }

    fn ring_read_cidx(&self, base: u32) -> u32 {
        self.read32(base.wrapping_add(0x08))
    }

    fn ring_write_cidx(&self, base: u32, cidx: u32) {
        self.wmb();
        self.write32(base.wrapping_add(0x08), cidx);
    }

    fn ring_kick_reg(&self, kick_reg: u32, idx: u32) {
        self.wmb();
        self.write32(kick_reg, idx);
    }

    fn dma_copy(&self, _ch: u32, src: u32, dst: u32, len: u32) -> bool {
        if len == 0 {
            return false;
        }
        let mut inner = self.bus.inner.borrow_mut();
        let mut i = 0u32;
        while i < len {
            let b = inner.read_byte(src.wrapping_add(i));
            inner.write_byte(dst.wrapping_add(i), b);
            i += 1;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use npu_eagle_wifi::emlsr::{emlsr_flags, emlsr_fw_flags, entry_off};
    use npu_eagle_wifi::hart1_erxd::{MSDU_PG_OWNER_BIT, MSDU_PG_OWNER_OFF, RXD1_MSEG_BIT};
    use npu_eagle_wifi::hart3_ec3l::{TXDONE_HDR_TYPE_24, TXDONE_HDR_TYPE_6};
    use npu_eagle_wifi::{
        gate_dma_addr_ok, gate_ring_allowed, gate_validate_hif_base, Ec3lConfig, Ec3lState,
        EmlsrTable, ErflConfig, ErflState, ErxdConfig, ErxdState, EtxfConfig, EtxfState,
        MsduPgPool, NpuTxMode, RxBufIdPool, TxTokenPool, EAGLE_PG_DESC_CTRL, EAGLE_TXD_BYTES,
        EAGLE_TXD_WORDS, EAGLE_TX_DESC_CTRL, EAGLE_TX_RING0_SIZE,
        EAGLE_TX_RING1_SIZE, EMLSR_TABLE_BASE, IND_CMD_RING_SIZE, RING_MASK_RX_TXDONE_HW,
        RING_MASK_SET_PCIE_ADDR, RING_MASK_TX_RING_PCIE, TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1,
        TX_JUMBO_FIRST, TX_TOKEN_COUNT, TX_TOKEN_HOST_SW, TX_TOKEN_TERM,
        WCID_SLOT_BASE, WCID_SLOT_INVALID,
    };
    use npu_hal_iface::{
        regs, HifMmioBase, EAGLE_HIF0_HI, EAGLE_HIF0_LO, EAGLE_HIF1_HI, EAGLE_HIF1_LO,
        EAGLE_NPU_ADDR_LIMIT,
    };
    use npu_qos_aqm::l4s::port_off;
    use npu_qos_aqm::mib::encode_aqm_ctl;
    use npu_qos_aqm::{
        aqm_flags, classify_ecn, parse_aqm_ctl, read_aqm_ctl, EcnCodepoint, L4sAction, L4sEngine,
        StaQCfg, StaQDecision, StaQEngine, StaQMode, L4S_STATE_BASE, L4S_STATE_MAGIC, NPU_MIB_AQM,
        STA_Q41_TOTAL_SIZE, TX_BUF_WCID_INVALID, TX_BUF_WCID_SHIFT,
    };

    const STA_Q41_BASE: u32 = 0x4420_0000;
    const BUF_STATE_BASE: u32 = 0x4421_0000;
    const TX_TOKEN_POOL_BASE: u32 = 0x4422_0000;
    const TX_JUMBO_STACK_BASE: u32 = 0x4422_8000;
    const RX_BUFID_POOL_BASE: u32 = 0x4423_0000;
    const MSDU_BITMAP_BASE: u32 = 0x4424_0000;
    const MSDU_PAGES_BASE: u32 = 0x4430_0000;
    const TX_RING0_DESC_BASE: u32 = 0x4440_0000;
    const TX_RING1_DESC_BASE: u32 = 0x4441_0000;
    const TDMA_RX0_DESC_BASE: u32 = 0x4442_0000;
    const TDMA_RX1_DESC_BASE: u32 = 0x4443_0000;
    const HOST_STAGED_BASE: u32 = 0x4444_0000;
    const TXDONE_DESC_BASE: u32 = 0x4445_0000;
    const TXDONE_IDS_BASE: u32 = 0x4445_4000;
    const TXDONE_BUF_BASE: u32 = 0x4446_0000;
    const IND_CMD_RING_BASE: u32 = 0x4447_0000;
    const SESSION_TBL_BASE: u32 = 0x4448_0000;
    const ADDR_ELEM_BASE: u32 = 0x4449_0000;
    const TXQ_BASE: u32 = 0x444A_0000;
    const MSEG_BASE: u32 = 0x444B_0000;
    const HOST_IN_BASE: u32 = 0x444C_0000;
    const HOST_OUT_BASE: u32 = 0x444C_8000;
    const RX_RING0_DESC_BASE: u32 = 0x444D_0000;
    const PG_RING0_DESC_BASE: u32 = 0x444E_0000;
    const PKT_MEM_BASE: u32 = 0x4450_0000;
    const TXD_POOL_BASE: u32 = 0x4460_0000;
    const TXD_POOL_BASE_BAND1: u32 = 0x4464_0000;
    const TXD_HOST_POOL_BASE: u32 = 0x4468_0000;

    fn ipv4_checksum(hdr: &[u8; 20]) -> u16 {
        let mut sum = 0u32;
        for i in (0..20).step_by(2) {
            if i == 10 {
                continue;
            }
            sum += ((hdr[i] as u32) << 8) | (hdr[i + 1] as u32);
        }
        while (sum >> 16) != 0 {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
        (!sum & 0xFFFF) as u16
    }

    fn build_eth_ipv4(tos: u8, vlan_tags: usize, pppoe: bool, payload_len: usize) -> Vec<u8> {
        let mut pkt = vec![0u8; 12];
        for i in 0..vlan_tags {
            let tpid: u16 = if i == 0 && vlan_tags > 1 { 0x88A8 } else { 0x8100 };
            pkt.extend_from_slice(&tpid.to_be_bytes());
            pkt.extend_from_slice(&[0x00, 0x64]);
        }
        if pppoe {
            pkt.extend_from_slice(&[0x88, 0x64]); // PPPoE Session
            pkt.extend_from_slice(&[0x11, 0x00, 0x00, 0x01, 0x00, 0x2E]); // 6 B PPPoE hdr
            pkt.extend_from_slice(&[0x00, 0x21]); // PPP IPv4
        } else {
            pkt.extend_from_slice(&[0x08, 0x00]);
        }
        let mut ip = [0u8; 20];
        ip[0] = 0x45;
        ip[1] = tos;
        let tot = (20 + payload_len) as u16;
        ip[2] = (tot >> 8) as u8;
        ip[3] = (tot & 0xFF) as u8;
        ip[8] = 64;
        ip[9] = 6;
        ip[12..16].copy_from_slice(&[192, 168, 1, 10]);
        ip[16..20].copy_from_slice(&[192, 168, 1, 20]);
        let csum = ipv4_checksum(&ip);
        ip[10] = (csum >> 8) as u8;
        ip[11] = (csum & 0xFF) as u8;
        pkt.extend_from_slice(&ip);
        pkt.extend_from_slice(&vec![0u8; payload_len]);
        pkt
    }

    fn build_eth_ipv6(ecn_bits: u8, pppoe: bool) -> Vec<u8> {
        let mut pkt = vec![0u8; 12];
        if pppoe {
            pkt.extend_from_slice(&[0x88, 0x64, 0x11, 0x00, 0x00, 0x01, 0x00, 0x30, 0x00, 0x57]);
        } else {
            pkt.extend_from_slice(&[0x86, 0xDD]);
        }
        let mut ip6 = [0u8; 40];
        ip6[0] = 0x60;
        ip6[1] = (ecn_bits & 0x03) << 4;
        pkt.extend_from_slice(&ip6);
        pkt
    }

    fn init_wcid_slots_invalid(hal: &SimHal<2>) {
        for w in 0..1024u32 {
            hal.write8(WCID_SLOT_BASE + w, WCID_SLOT_INVALID);
        }
    }

    fn init_buf_state_invalid(hal: &SimHal<2>, count: u32) {
        let invalid = TX_BUF_WCID_INVALID << TX_BUF_WCID_SHIFT;
        for t in 0..count {
            hal.write16(BUF_STATE_BASE + (t << 1), invalid);
        }
    }

    fn make_etxf_cfg(mode: NpuTxMode, aqm_mode: StaQMode) -> EtxfConfig {
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x1000).unwrap();
        EtxfConfig {
            mode,
            hif_base,
            tx_ring_reg_off: [0x0100, 0x0110],
            tx_ring_desc_base: [TX_RING0_DESC_BASE, TX_RING1_DESC_BASE],
            tx_buf_space_pg: [TXD_POOL_BASE, TXD_POOL_BASE_BAND1],
            txd_space: [TXD_POOL_BASE, TXD_POOL_BASE_BAND1],
            tdma_rx_desc_base: [TDMA_RX0_DESC_BASE, TDMA_RX1_DESC_BASE],
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            tx_stage_base: [HOST_STAGED_BASE, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: STA_Q41_BASE,
            buf_state_base: BUF_STATE_BASE,
            aqm_mode,
            emlsr: EmlsrTable::default_hw(),
            token_pool: TxTokenPool::new(TX_TOKEN_POOL_BASE, 2048, TX_JUMBO_STACK_BASE),
        }
    }

    /// Exact C 32 B TDMA RX descriptor layout:
    /// +4: w1 (bit 31 DDONE | [15:0] pkt_len)
    /// +8: buf (packet DMA address)
    /// +16: w0 (bit 25 band | [24:14] wcid)
    /// +24: w2 (TXD metadata)
    fn push_tdma_desc(
        hal: &SimHal<2>,
        ring_base: u32,
        slot: u32,
        pkt_addr: u32,
        pkt_len: u32,
        band: u32,
        wcid: u16,
    ) {
        let td = ring_base + ((slot & 0x3FF) << 5);
        hal.write32(td + 4, (1 << 31) | (pkt_len & 0xFFFF));
        hal.write32(td + 8, pkt_addr);
        hal.write32(td + 16, ((band & 1) << 25) | (((wcid as u32) & 0x7FF) << 14));
        hal.write32(td + 24, 0x0000_0055);
    }

    #[test]
    fn test_illegal_hif_base_rejection() {
        assert!(gate_validate_hif_base(0, EAGLE_HIF0_LO).is_some());
        assert!(gate_validate_hif_base(0, EAGLE_HIF0_HI - 12).is_some());
        assert!(gate_validate_hif_base(1, EAGLE_HIF1_LO).is_some());
        assert!(gate_validate_hif_base(1, EAGLE_HIF1_HI - 12).is_some());

        assert!(gate_validate_hif_base(0, 0).is_none());
        assert!(gate_validate_hif_base(0, EAGLE_HIF0_LO + 1).is_none());
        assert!(gate_validate_hif_base(0, EAGLE_HIF0_LO + 2).is_none());
        assert!(gate_validate_hif_base(0, EAGLE_HIF0_LO - 4).is_none());
        assert!(gate_validate_hif_base(0, EAGLE_HIF0_HI - 8).is_none());
        assert!(gate_validate_hif_base(0, EAGLE_HIF1_LO).is_none());
        assert!(gate_validate_hif_base(1, EAGLE_HIF0_LO).is_none());
        assert!(gate_validate_hif_base(1, EAGLE_HIF1_HI - 8).is_none());
        assert!(gate_validate_hif_base(2, EAGLE_HIF0_LO).is_none());
        assert!(gate_validate_hif_base(0, 0xFFFF_FFF8).is_none());

        // Exact C `eagle_addr_in_range`: addr != 0 && addr < 0xC000_0000 && addr <= 0xFFFF_FFF7
        assert!(gate_dma_addr_ok(0x441A_5000));
        assert!(gate_dma_addr_ok(0x441A_5001));
        assert!(!gate_dma_addr_ok(0));
        assert!(!gate_dma_addr_ok(EAGLE_NPU_ADDR_LIMIT));

        assert!(gate_ring_allowed(0, RING_MASK_SET_PCIE_ADDR));
        assert!(gate_ring_allowed(15, RING_MASK_SET_PCIE_ADDR));
        assert!(!gate_ring_allowed(3, RING_MASK_SET_PCIE_ADDR));
        assert!(gate_ring_allowed(3, RING_MASK_TX_RING_PCIE));
        assert!(!gate_ring_allowed(4, RING_MASK_TX_RING_PCIE));
        assert!(gate_ring_allowed(5, RING_MASK_RX_TXDONE_HW));
        assert!(!gate_ring_allowed(16, RING_MASK_RX_TXDONE_HW));
    }

    #[test]
    fn test_nputx0_rx_only_mode_zero_tx_push() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();
        init_wcid_slots_invalid(&hal);

        let cfg = make_etxf_cfg(NpuTxMode::RxOnly, StaQMode::Hybrid);
        cfg.token_pool.init(&hal, 128);

        hal.write32(HOST_STAGED_BASE, 0);
        hal.write32(HOST_STAGED_BASE + 4, 2);
        push_tdma_desc(&hal, TDMA_RX0_DESC_BASE, 0, PKT_MEM_BASE + 0x1000, 100, 0, 7);

        bus.reset_stats();
        let mut st = EtxfState::new(1);
        let sent = st.poll_batch(&hal, &cfg, 0, 32);

        // C6: NPUTX=0 (-DEAGLE_NO_TX_PUSH) must NEVER push to Wi-Fi TX ring or kick.
        assert_eq!(sent, 0);
        assert_eq!(st.stats.host_tx_sent, 0);
        assert_eq!(st.stats.tdma_tx_sent, 0);
        assert_eq!(st.stats.kicks, 0);
        assert_eq!(st.tx_cidx[0], 0);
        assert_ne!(hal.read32(TDMA_RX0_DESC_BASE + 4) & (1 << 31), 0);
        assert_eq!(
            bus.stats().read32_counts.get(&NPU_MIB_AQM).copied().unwrap_or(0),
            0
        );
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_nputx1_full_offload_two_layer_txd_and_single_status_read() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();
        init_wcid_slots_invalid(&hal);
        init_buf_state_invalid(&hal, 256);

        let cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::Hybrid);
        cfg.token_pool.init(&hal, 256);
        hal.write32(
            NPU_MIB_AQM,
            encode_aqm_ctl(1, aqm_flags::EN | aqm_flags::STA_DROP),
        );

        for i in 0..16u32 {
            push_tdma_desc(
                &hal,
                TDMA_RX0_DESC_BASE,
                i,
                PKT_MEM_BASE + i * 256,
                300 + i,
                0,
                12,
            );
        }

        bus.reset_stats();
        let mut st = EtxfState::new(0x1234);
        let sent = st.poll_batch(&hal, &cfg, 0, 32);

        assert_eq!(sent, 16);
        assert_eq!(st.stats.tdma_tx_sent, 16);
        assert_eq!(st.tx_cidx[0], 16);
        // Single double-read snapshot of MIB13 per batch (2 read32 calls for 16 frames).
        assert_eq!(
            bus.stats().read32_counts.get(&NPU_MIB_AQM).copied().unwrap_or(0),
            2
        );
        assert_eq!(st.stats.didx_refreshes, 0);
        // Exact C batch-8 doorbell cadence (`npu_wifi_eagle_dp.c:328-335`): 16 frames -> 2 kicks.
        assert_eq!(st.stats.kicks, 2);

        // Verify exact C `eagle_tx_ring_fill_fast` two-layer 256 B TXD + 16 B TX ring descriptor
        // for slot 0 (cpu = 0, tok = 0, wcid = 12, w2 = 0x55 -> (w2 >> 24) & 0x7F = 0).
        let txd0 = TXD_POOL_BASE;
        let phys0 = (txd0 & 0x3FFF_FFFF) | 0x8000_0000;
        assert_eq!(hal.read32(TX_RING0_DESC_BASE), phys0);
        assert_eq!(hal.read32(TX_RING0_DESC_BASE + 4), EAGLE_TX_DESC_CTRL);
        assert_eq!(hal.read32(TX_RING0_DESC_BASE + 8), PKT_MEM_BASE);
        assert_eq!(hal.read32(TX_RING0_DESC_BASE + 12), 0);
        assert_eq!(hal.read32(txd0 + 32), (0u32 << 16) | 0x80);
        assert_eq!(hal.read32(txd0 + 36), (12u32 << 8) | 0x0100_0000);
        assert_eq!(hal.read32(txd0 + 40), PKT_MEM_BASE);
        assert_eq!(hal.read32(txd0 + 64), 300);
        assert_eq!(StaQEngine::inflight(&hal, STA_Q41_BASE, 12), 16);
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_tx_ring_wrap_around_and_reclaim_stress() {
        let bus = SimBus::new();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        init_wcid_slots_invalid(&hal2);
        init_buf_state_invalid(&hal2, 2048);

        let etxf_cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::FrameLimit);
        etxf_cfg.token_pool.init(&hal2, 1024);

        let ec3l_cfg = Ec3lConfig {
            hif_base: etxf_cfg.hif_base,
            txdone_reg_off: 0x0200,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            sta_q41_base: STA_Q41_BASE,
            buf_state_base: BUF_STATE_BASE,
            emlsr: EmlsrTable::default_hw(),
            token_pool: etxf_cfg.token_pool,
            rx_bufid_pool: RxBufIdPool::new(RX_BUFID_POOL_BASE, 64),
            txq_base: [0, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };

        let mut etxf = EtxfState::new(7);
        let mut ec3l = Ec3lState::new();
        let mut total_sent = 0u32;
        let mut total_reclaimed = 0u32;

        // 1024-entry rings (Wave 8 M3) need >1024 frames per band before the
        // cached DIDX is exhausted and a hardware refresh is forced.
        for batch in 0..160u32 {
            let band = batch & 1;
            let base_slot = (batch * 16) & 0x3FF;
            for i in 0..16u32 {
                push_tdma_desc(
                    &hal2,
                    TDMA_RX0_DESC_BASE,
                    base_slot + i,
                    PKT_MEM_BASE + i * 64,
                    300,
                    band,
                    5,
                );
            }
            let sent = etxf.poll_batch(&hal2, &etxf_cfg, 0, 16);
            assert_eq!(sent, 16, "batch {batch} failed to send all 16 frames");
            total_sent += sent;

            let reg_b = etxf_cfg
                .hif_base
                .offset(etxf_cfg.tx_ring_reg_off[band as usize])
                .unwrap();
            hal2.write32(reg_b + 0x0C, etxf.tx_cidx[band as usize]);

            // Build exact C TXDONE report: hdr at +0, 15-bit packed tokens starting at +12.
            let txdone_slot = ec3l.txdone_idx;
            let report_addr = TXDONE_BUF_BASE + ((txdone_slot & 0x3F) << 7);
            let report_len = 12 + 8 * 4;
            hal3.write32(
                report_addr,
                (TXDONE_HDR_TYPE_6 << 27) | (16 << 16) | report_len,
            );
            let ring_mask = if band == 0 {
                EAGLE_TX_RING0_SIZE - 1
            } else {
                EAGLE_TX_RING1_SIZE - 1
            };
            let start_cidx = etxf.tx_cidx[band as usize].wrapping_sub(16) & ring_mask;
            for p in 0..8u32 {
                let s0 = (start_cidx + p * 2) & ring_mask;
                let s1 = (start_cidx + p * 2 + 1) & ring_mask;
                let d0 = etxf_cfg.tx_ring_desc_base[band as usize] + (s0 << 4);
                let d1 = etxf_cfg.tx_ring_desc_base[band as usize] + (s1 << 4);
                let txd0 = etxf_cfg.tx_buf_space_pg[band as usize] + (s0 << 8);
                let txd1 = etxf_cfg.tx_buf_space_pg[band as usize] + (s1 << 8);
                assert_eq!(hal2.read32(d0), (txd0 & 0x3FFF_FFFF) | 0x8000_0000);
                assert_eq!(hal2.read32(d1), (txd1 & 0x3FFF_FFFF) | 0x8000_0000);
                let t0 = (hal2.read32(txd0 + 32) >> 16) & 0x7FFF;
                let t1 = (hal2.read32(txd1 + 32) >> 16) & 0x7FFF;
                hal3.write32(report_addr + 12 + (p << 2), t0 | (t1 << 15));
            }
            hal3.write32(TXDONE_DESC_BASE + ((txdone_slot & 0x1FF) << 4), report_addr);
            let td_desc = TXDONE_DESC_BASE + ((txdone_slot & 0x1FF) << 4);
            hal3.write32(td_desc + 4, 1 << 31);

            let rep = ec3l.poll_txdone(&hal3, &ec3l_cfg, 4);
            assert_eq!(rep, 1);
            total_reclaimed = ec3l.stats.tokens_reclaimed;
        }

        assert_eq!(total_sent, 2560);
        assert_eq!(total_reclaimed, 2560);
        assert_eq!(StaQEngine::inflight(&hal2, STA_Q41_BASE, 5), 0);
        assert!(etxf.stats.didx_refreshes > 0);
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_emlsr_pause_reroute_and_stall_detect() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();
        init_wcid_slots_invalid(&hal);
        init_buf_state_invalid(&hal, 128);

        let cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::Hybrid);
        cfg.token_pool.init(&hal, 128);

        cfg.emlsr.bind_wcid(&hal, 42, 3);
        let slot3 = cfg.emlsr.slot_addr(3);
        assert_eq!(slot3, EMLSR_TABLE_BASE + 3 * 32);

        hal.write32(
            slot3 + entry_off::HOST_CTL,
            emlsr_flags::ARMED | emlsr_flags::EMLSR | emlsr_flags::EXPECT_PAUSE,
        );
        push_tdma_desc(&hal, TDMA_RX0_DESC_BASE, 0, PKT_MEM_BASE, 300, 0, 42);
        let mut st = EtxfState::new(3);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 8), 0);
        assert_eq!(st.stats.emlsr_paused, 1);
        assert_eq!(st.tx_cidx[0], 0);

        // M5: target_band is encoded in host_meta[17:16].
        hal.write32(
            slot3 + entry_off::HOST_CTL,
            emlsr_flags::ARMED | emlsr_flags::EMLSR | emlsr_flags::REQUEST_REROUTE,
        );
        hal.write32(slot3 + entry_off::HOST_META, 1 << 16);
        push_tdma_desc(&hal, TDMA_RX0_DESC_BASE, 1, PKT_MEM_BASE + 128, 300, 0, 42);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 8), 1);
        assert_eq!(st.stats.emlsr_rerouted, 1);
        assert_eq!(st.tx_cidx[0], 0);
        assert_eq!(st.tx_cidx[1], 1);
        assert_eq!(cfg.emlsr.read_entry(&hal, 3).fw_sent, 1);

        // M5: BA stall requires PENDING (in HOST_CTL) + (ba_state >> 16) >= 1 + unchanged ba_epoch.
        hal.write32(
            slot3 + entry_off::HOST_CTL,
            emlsr_flags::ARMED | emlsr_flags::EMLSR | emlsr_flags::ACTIVE | emlsr_flags::PENDING,
        );
        hal.write32(slot3 + entry_off::FW_SENT, 10);
        hal.write32(slot3 + entry_off::FW_DONE, 2);
        hal.write32(slot3 + entry_off::FW_PROGRESS, 2 << 16);
        hal.write32(slot3 + entry_off::HOST_BA_STATE, 1 << 16);
        hal.write32(slot3 + entry_off::HOST_BA_EPOCH, 2);
        hal.write32(slot3 + entry_off::FW_STATE, 0);

        let mut prev_done = 2u32;
        for tick in 1..=10 {
            let stalled = cfg.emlsr.tick_stall_detect(&hal, 3, &mut prev_done);
            let fw_st = cfg.emlsr.read_entry(&hal, 3).fw_state;
            if tick < 4 {
                assert!(!stalled);
            } else {
                assert!(stalled);
                assert_ne!(fw_st & emlsr_fw_flags::TX_STALL, 0);
            }
            if tick == 10 {
                assert_ne!(fw_st & emlsr_fw_flags::BA_STALL, 0);
            }
        }

        // Disarming clears stale FW state.
        hal.write32(slot3 + entry_off::HOST_CTL, 0);
        assert!(!cfg.emlsr.tick_stall_detect(&hal, 3, &mut prev_done));
        assert_eq!(cfg.emlsr.read_entry(&hal, 3).fw_state, 0);
    }

    #[test]
    fn test_aqm_mib13_frame_limit_and_delay_limit_drops() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();
        init_buf_state_invalid(&hal, 128);
        assert_eq!(STA_Q41_TOTAL_SIZE, 24_576);

        // M2: invalid magic or missing EN bit -> disabled.
        hal.write32(NPU_MIB_AQM, 0x5A01_00FF);
        assert!(!read_aqm_ctl(&hal).enabled());
        assert!(!parse_aqm_ctl(0x0000_0001).enabled());
        assert!(!parse_aqm_ctl(encode_aqm_ctl(1, aqm_flags::STA_DROP)).enabled());

        hal.write32(
            NPU_MIB_AQM,
            encode_aqm_ctl(2, aqm_flags::EN | aqm_flags::STA_DROP | aqm_flags::STA_ECN),
        );
        let ctl = read_aqm_ctl(&hal);
        assert!(ctl.enabled() && ctl.sta_drop() && ctl.sta_ecn() && ctl.epoch == 2);

        let mut engine = StaQEngine::new(0x99);
        StaQEngine::reset_sta(&hal, STA_Q41_BASE, 9);

        let mut fcfg = StaQCfg::new(STA_Q41_BASE, BUF_STATE_BASE, ctl, StaQMode::FrameLimit);
        fcfg.frame_limit = 4;
        for tok in 0..4u16 {
            assert_eq!(engine.check_enqueue(&hal, &fcfg, 9, 0, 512), StaQDecision::Pass);
            StaQEngine::record_sent(&hal, STA_Q41_BASE, BUF_STATE_BASE, 9, tok);
        }
        assert_eq!(
            engine.check_enqueue(&hal, &fcfg, 9, 0, 512),
            StaQDecision::DropFrameLimit
        );
        assert_eq!(engine.drops_frame, 1);

        StaQEngine::reset_sta(&hal, STA_Q41_BASE, 10);
        bus.set_mcycle(100 << 16);
        StaQEngine::record_sent(&hal, STA_Q41_BASE, BUF_STATE_BASE, 10, 20);
        bus.set_mcycle(300 << 16);
        assert_eq!(
            StaQEngine::record_done_tok(&hal, STA_Q41_BASE, BUF_STATE_BASE, 20),
            Some(10)
        );
        assert_eq!(StaQEngine::delay_ticks(&hal, STA_Q41_BASE, 10), 200);

        StaQEngine::record_sent(&hal, STA_Q41_BASE, BUF_STATE_BASE, 10, 21);
        let mut dcfg = StaQCfg::new(STA_Q41_BASE, BUF_STATE_BASE, ctl, StaQMode::DelayLimit);
        dcfg.min_q = 1;
        dcfg.delay_max_ticks = 110;

        // First observation above delay_max_ticks arms CoDel standing-queue timer (`above`).
        let small_ack = build_eth_ipv4(0x00, 0, false, 40);
        bus.write_bytes(PKT_MEM_BASE + 1024, &small_ack);
        assert_eq!(
            engine.check_enqueue(&hal, &dcfg, 10, PKT_MEM_BASE + 1024, small_ack.len() as u32),
            StaQDecision::Pass
        );

        // Advance past CoDel standing-queue interval: small frame (<= 256 B) still protected,
        // while normal non-ECN frame (> 256 B) triggers DropDelayLimit.
        bus.advance_mcycle((dcfg.interval_ticks as u32) << 16);
        assert_eq!(
            engine.check_enqueue(&hal, &dcfg, 10, PKT_MEM_BASE + 1024, small_ack.len() as u32),
            StaQDecision::Pass
        );

        let non_ecn = build_eth_ipv4(0x00, 0, false, 300);
        bus.write_bytes(PKT_MEM_BASE, &non_ecn);
        assert_eq!(
            engine.check_enqueue(&hal, &dcfg, 10, PKT_MEM_BASE, non_ecn.len() as u32),
            StaQDecision::DropDelayLimit
        );

        let ect1 = build_eth_ipv4(0x01, 0, false, 300);
        bus.write_bytes(PKT_MEM_BASE + 512, &ect1);
        assert_eq!(
            engine.check_enqueue(&hal, &dcfg, 10, PKT_MEM_BASE + 512, ect1.len() as u32),
            StaQDecision::MarkedEcn
        );
        assert_eq!(
            classify_ecn(&hal, PKT_MEM_BASE + 512, ect1.len() as u32),
            Some(EcnCodepoint::Ce)
        );
        // Already CE must pass (not drop).
        assert_eq!(
            engine.check_enqueue(&hal, &dcfg, 10, PKT_MEM_BASE + 512, ect1.len() as u32),
            StaQDecision::Pass
        );
    }

    #[test]
    fn test_l4s_ecn_marking_not_ect_drop_and_512b_window() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();

        let mut l4s = L4sEngine::new(L4S_STATE_BASE, 4, 0xCAFE);
        l4s.reset_window(&hal);
        assert_eq!(hal.read32(L4S_STATE_BASE), L4S_STATE_MAGIC);
        assert_eq!(hal.read32(L4S_STATE_BASE + 0xE0), L4S_STATE_MAGIC);

        let mut prob = 0u16;
        for _ in 0..70 {
            prob = l4s.update_qlen(&hal, 0, 1, 65_536);
        }
        assert_eq!(prob, 65_535);

        let ctl = parse_aqm_ctl(encode_aqm_ctl(
            1,
            aqm_flags::EN | aqm_flags::BRIDGE_L4S | aqm_flags::CLASSIC_ECN,
        ));

        let v4_ect1 = build_eth_ipv4(0x21, 0, false, 20);
        bus.write_bytes(PKT_MEM_BASE, &v4_ect1);
        assert_eq!(
            l4s.process_packet(&hal, ctl, 0, 1, PKT_MEM_BASE, v4_ect1.len() as u32),
            L4sAction::MarkedL4s
        );
        let after = bus.read_bytes(PKT_MEM_BASE, v4_ect1.len());
        assert_eq!(after[15], 0x23);
        let mut hdr = [0u8; 20];
        hdr.copy_from_slice(&after[14..34]);
        let expected_csum = ipv4_checksum(&hdr);
        let actual_csum = ((hdr[10] as u16) << 8) | (hdr[11] as u16);
        assert_eq!(actual_csum, expected_csum);

        let vlan_ect0 = build_eth_ipv4(0x02, 1, false, 20);
        bus.write_bytes(PKT_MEM_BASE + 256, &vlan_ect0);
        assert_eq!(
            l4s.process_packet(&hal, ctl, 0, 1, PKT_MEM_BASE + 256, vlan_ect0.len() as u32),
            L4sAction::MarkedClassic
        );
        assert_eq!(
            classify_ecn(&hal, PKT_MEM_BASE + 256, vlan_ect0.len() as u32),
            Some(EcnCodepoint::Ce)
        );

        let v6_ect1 = build_eth_ipv6(0x01, false);
        bus.write_bytes(PKT_MEM_BASE + 512, &v6_ect1);
        assert_eq!(
            l4s.process_packet(&hal, ctl, 0, 1, PKT_MEM_BASE + 512, v6_ect1.len() as u32),
            L4sAction::MarkedL4s
        );

        // M3: Not-ECT drops at prob == 65535 and increments not_ect_drops (+0x38).
        let not_ect = build_eth_ipv4(0x00, 0, false, 20);
        bus.write_bytes(PKT_MEM_BASE + 768, &not_ect);
        assert_eq!(
            l4s.process_packet(&hal, ctl, 0, 1, PKT_MEM_BASE + 768, not_ect.len() as u32),
            L4sAction::Drop
        );

        let pstats = l4s.read_port_stats(&hal, 0);
        assert_eq!(pstats.pkts, 4);
        assert_eq!(pstats.marks, 3);
        assert_eq!(pstats.l4s_marks, 2);
        assert_eq!(pstats.classic_marks, 1);
        assert_eq!(pstats.drops, 1);
        assert_eq!(pstats.not_ect_drops, 1);

        // m4: init_window preserves existing stats when magic already matches.
        l4s.init_window(&hal);
        assert_eq!(l4s.read_port_stats(&hal, 0).pkts, 4);
    }

    #[test]
    fn test_hart1_erxd_rro_and_hart3_adaptor() {
        let bus = SimBus::new();
        let hal1 = bus.hal::<1>();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();

        hal1.write32(SESSION_TBL_BASE + 5 * 8, ADDR_ELEM_BASE);
        hal1.write32(SESSION_TBL_BASE + 5 * 8 + 4, 0x0F);

        // C5: 24 B RXD: +0 buf_addr, +4 rxd1 (len in [29:16], bit 31 = mseg), +16 rxd4 (buf_id).
        hal1.write32(MSDU_PAGES_BASE, PKT_MEM_BASE);
        hal1.write32(MSDU_PAGES_BASE + 4, 128u32 << 16);
        hal1.write32(MSDU_PAGES_BASE + 16, 44);
        hal1.write32(MSDU_PAGES_BASE + 24, PKT_MEM_BASE + 512);
        hal1.write32(MSDU_PAGES_BASE + 28, RXD1_MSEG_BIT | (512u32 << 16));
        hal1.write32(MSDU_PAGES_BASE + 40, 45);
        // C5: owner bit 31 == 0 means HW finished DMA (valid/ready for CPU).
        hal1.write32(MSDU_PAGES_BASE + MSDU_PG_OWNER_OFF, 0);

        // C4: 8 B addr_elem: +0 page_addr, +4 edata (rxd_count = (edata >> 4) & 0x7FF).
        hal1.write32(ADDR_ELEM_BASE, MSDU_PAGES_BASE);
        hal1.write32(ADDR_ELEM_BASE + 4, 2u32 << 4);

        // C3/C4: initial expected_gen = 0; data0 = seq_id[11:0] | start_seq[27:16] | reason[31:28].
        for i in 0..5u32 {
            let e = IND_CMD_RING_BASE + (i << 3);
            let data0 = 5 | ((i & 0x0FFF) << 16);
            let data1 = (0u32 << 29) | 1;
            hal1.write32(e, data0);
            hal1.write32(e + 4, data1);
        }
        // Slot 5 has different gen (1) to stop polling.
        hal1.write32(IND_CMD_RING_BASE + 5 * 8 + 4, 1u32 << 29);

        let erxd_cfg = ErxdConfig {
            hif_base,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            ind_cmd_ring_base: IND_CMD_RING_BASE,
            session_tbl_base: SESSION_TBL_BASE,
            txq_base: [0, TXQ_BASE],
            mseg_base: [0, MSEG_BASE],
            rx_pkt_buf_base: 0,
        };
        let mut erxd = ErxdState::new();
        assert_eq!(erxd.expected_gen, 0);
        assert_eq!(erxd.poll_batch(&hal1, &erxd_cfg, 16), 5);
        assert_eq!(erxd.stats.rxds_processed, 2);
        assert_eq!(erxd.stats.single_seg_enqueued, 1);
        assert_eq!(erxd.stats.multi_seg_enqueued, 1);
        assert_eq!(erxd.stats.ack_sn_writes, 2);
        assert_eq!(erxd.stats.kicks, 1);
        // Page owner bit 31 returned to HW.
        assert_ne!(
            hal1.read32(MSDU_PAGES_BASE + MSDU_PG_OWNER_OFF) & MSDU_PG_OWNER_BIT,
            0
        );
        // Verify exact C ack_sn = (last_seq << 16) | seq_id for cmd 4 (start_seq=4, count=1 -> last=4).
        let ack_reg = hif_base.offset(0x0020).unwrap();
        assert_eq!(hal1.read32(ack_reg), (4u32 << 16) | 5);

        // M7 & C9: HostAdaptor IN 208 B entry + OUT delivery into HostAdaptor OUT ring.
        let pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 64, TX_JUMBO_STACK_BASE);
        pool.init(&hal3, 64);
        let rx_pool = RxBufIdPool::new(RX_BUFID_POOL_BASE, 64);
        rx_pool.init(&hal3, 64);

        hal3.write32(regs::HOSTADPT_TX_DMA_PTR, HOST_OUT_BASE);
        hal3.write32(regs::HOSTADPT_RX_DMA_PTR, HOST_OUT_BASE + 0x4000);
        hal3.write32(regs::hostadpt_in_base_ptr(1), HOST_IN_BASE);
        hal3.write32(regs::hostadpt_in_max_cnt(1), 64);
        hal3.write32(host_stage_addr_0(), TXD_HOST_POOL_BASE);
        hal3.write32(HOST_IN_BASE, (256u32 << 18) | 1); // w0: len=256, bit 0 owner
        hal3.write32(HOST_IN_BASE + 4, PKT_MEM_BASE + 0x2000);
        hal3.write32(HOST_IN_BASE + 16, 0xDEAD_BEEF); // TXD payload word 0 (+16)
        hal3.write32(HOST_STAGED_BASE, TXD_HOST_POOL_BASE);

        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x0400_0000,
            tx_pkt_buf_base: 0x0500_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0, TXQ_BASE],
            mseg_base: [0, MSEG_BASE],
            tx_stage_base: [0, HOST_STAGED_BASE],
        };
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);
        assert_eq!(ec3l.drain_out_queues(&hal3, &ec3l_cfg), 2);
        assert_eq!(hal3.read32(regs::hostadpt_rx_dma_idx(1)), 2);

        assert_eq!(ec3l.drain_host_in(&hal3, &ec3l_cfg, 8), 1);
        // Owner bit cleared, TXD payload copied to stage slot 0, CPU_IDX advanced to 1.
        assert_eq!(hal3.read32(HOST_IN_BASE) & 1, 0);
        assert_eq!(hal3.read32(regs::hostadpt_in_cpu_idx(1)), 1);
        assert_eq!(hal3.read32(TXD_HOST_POOL_BASE), 0xDEAD_BEEF);
        assert!(!bus.any_mutex_held());
    }

    const fn host_stage_addr_0() -> u32 {
        HOST_STAGED_BASE
    }

    #[test]
    fn test_hart3_txdone_0xfc2_clamp_jumbo_and_passthrough() {
        let bus = SimBus::new();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();

        let pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 128, TX_JUMBO_STACK_BASE);
        pool.init(&hal3, 0);
        pool.init_jumbo(&hal3);
        // Jumbo stack is retired with TX_TOKEN_COUNT == 8192; the old jumbo id
        // 13,056 is now in the Host SW token space and must be forwarded.
        assert_eq!(pool.jumbo_available(&hal3), 0);
        assert_eq!(pool.alloc_jumbo(&hal3), None);
        let jtok = TX_JUMBO_FIRST;

        let cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            rx_bufid_pool: RxBufIdPool::new(RX_BUFID_POOL_BASE, 64),
            txq_base: [0, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };

        // C7: hdr at +0 with oversized len (4096 -> clamped to 1844); metadata word with bit 31
        // at +12 skipped; tokens at +16 and +20 packed in [14:0] and [29:15].
        hal3.write32(TXDONE_BUF_BASE, (TXDONE_HDR_TYPE_24 << 27) | (3 << 16) | 4096);
        hal3.write32(TXDONE_BUF_BASE + 12, 0x8000_1234); // metadata word skipped
        hal3.write32(
            TXDONE_BUF_BASE + 16,
            (10u32) | ((TX_TOKEN_HOST_SW as u32) << 15),
        );
        hal3.write32(
            TXDONE_BUF_BASE + 20,
            (jtok as u32) | ((TX_TOKEN_TERM as u32) << 15),
        );
        hal3.write32(TXDONE_DESC_BASE, TXDONE_BUF_BASE);
        hal3.write32(TXDONE_DESC_BASE + 4, 1 << 31);

        bus.reset_stats();
        let mut ec3l = Ec3lState::new();
        assert_eq!(ec3l.poll_txdone(&hal3, &cfg, 4), 1);
        assert_eq!(ec3l.stats.tokens_reclaimed, 1);
        assert_eq!(ec3l.stats.host_sw_tokens, 2);
        assert_eq!(ec3l.stats.jumbo_tokens, 0);
        // C2: normal ring gets only tok 10; the 8192+ id is Host SW.
        assert_eq!(pool.available(&hal3), 1);
        assert_eq!(pool.jumbo_available(&hal3), 0);
    }

    #[test]
    fn test_hart4_erfl_rx_gen_wrap_and_pg_rings() {
        let bus = SimBus::new();
        let hal4 = bus.hal::<4>();
        let hif_base = HifMmioBase::new(1, EAGLE_HIF1_LO + 0x1000).unwrap();

        let rx_pool = RxBufIdPool::new(RX_BUFID_POOL_BASE, 512);
        rx_pool.init(&hal4, 512);
        let pg_pool = MsduPgPool::new(MSDU_BITMAP_BASE, MSDU_PAGES_BASE, 8);
        pg_pool.init(&hal4);

        let cfg = ErflConfig {
            hif_base,
            rx_ring_reg_off: [0x0100, 0x0110],
            rx_ring_desc_base: [RX_RING0_DESC_BASE, 0],
            rx_ring_mask: [255, 0],
            rx_buf_base: PKT_MEM_BASE,
            pg_ring_reg_off: [0x0200, 0x0210, 0x0220],
            pg_ring_desc_base: [PG_RING0_DESC_BASE, 0, 0],
            pg_ring_mask: [255, 511, 1023],
            rx_bufid_pool: rx_pool,
            msdu_pg_pool: pg_pool,
        };

        let mut erfl = ErflState::new();
        erfl.rx_cidx[0] = 240;
        let rx_reg = hif_base.offset(0x0100).unwrap();
        hal4.write32(rx_reg + 0x0C, 20);

        let n = erfl.refill_rx_ring(&hal4, &cfg, 0, 64);
        assert_eq!(n, 36);
        assert_eq!(erfl.rx_cidx[0], 20);
        assert_eq!(erfl.stats.rx_gen_wraps, 1);
        assert_eq!(erfl.rx_gen[0], 2);

        // C8: RX desc at slot 240 (bid=0): no +192 headroom, bid<<16 at +8, gen<<28 at +12.
        let d240 = RX_RING0_DESC_BASE + (240 << 4);
        assert_eq!(hal4.read32(d240), PKT_MEM_BASE);
        assert_eq!(hal4.read32(d240 + 8), 0);
        assert_eq!(hal4.read32(d240 + 12), 1u32 << 28);

        // C8: PG ring wrap & exact control word 0x0080_0100.
        erfl.pg_cidx[0] = 250;
        let pg_reg = hif_base.offset(0x0200).unwrap();
        hal4.write32(pg_reg + 0x0C, 14);
        let pg_n = erfl.refill_pg_ring(&hal4, &cfg, 0, 64);
        assert_eq!(pg_n, 20);
        assert_eq!(erfl.stats.pg_kicks, 2);
        assert_eq!(erfl.stats.pg_gen_wraps, 1);
        assert_eq!(erfl.pg_gen[0], 2);
        let pg_d250 = PG_RING0_DESC_BASE + (250 << 4);
        assert_eq!(hal4.read32(pg_d250 + 4), EAGLE_PG_DESC_CTRL);
        assert_eq!(hal4.read32(pg_d250 + 12), 1u32 << 28);
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_pool_full_capacity_exhaustion_jumbo_isolation_and_double_free() {
        let bus = SimBus::new();
        let hal = bus.hal::<4>();

        // C1: Lock-free ring capacity 16 holds 15 usable IDs with zero OOB & zero COUNT_OFF race.
        let rx_pool = RxBufIdPool::new(RX_BUFID_POOL_BASE, 16);
        let sentinel_addr = RX_BUFID_POOL_BASE + RxBufIdPool::ENTRIES_OFF + 16 * 2;
        hal.write32(sentinel_addr, 0xCAFE_BABE);
        rx_pool.init(&hal, 16);
        assert_eq!(hal.read32(sentinel_addr), 0xCAFE_BABE);
        assert_eq!(rx_pool.available(&hal), 15);

        let mut ids = [0u16; 20];
        assert_eq!(rx_pool.alloc_batch(&hal, &mut ids), 15);
        assert_eq!(rx_pool.available(&hal), 0);
        assert_eq!(rx_pool.alloc_batch(&hal, &mut ids[..4]), 0);
        for i in 0..15 {
            assert_eq!(ids[i], i as u16);
        }
        assert_eq!(rx_pool.free_batch(&hal, &ids[..15]), 15);
        assert_eq!(rx_pool.free_batch(&hal, &[99]), 0); // full
        assert_eq!(hal.read32(sentinel_addr), 0xCAFE_BABE);

        // C2: Jumbo tokens rejected from normal TX ring free_batch.
        let tx_pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 16, TX_JUMBO_STACK_BASE);
        tx_pool.init(&hal, 0);
        tx_pool.init_jumbo(&hal);
        assert_eq!(
            tx_pool.free_batch(&hal, &[TX_JUMBO_FIRST, TX_TOKEN_HOST_SW, TX_TOKEN_TERM]),
            0
        );
        assert_eq!(tx_pool.available(&hal), 0);
        assert_eq!(tx_pool.alloc_jumbo(&hal), None);
        assert!(!tx_pool.free_jumbo(&hal, TX_JUMBO_FIRST));
        assert!(!tx_pool.free_jumbo(&hal, 5)); // non-jumbo rejected

        // m6: MsduPgPool double-free returns false.
        let pg_pool = MsduPgPool::new(MSDU_BITMAP_BASE, MSDU_PAGES_BASE, 2);
        pg_pool.init(&hal);
        let mut cursor = 0u32;
        let id = pg_pool.alloc_one(&hal, &mut cursor).unwrap();
        assert!(pg_pool.free_one(&hal, id));
        assert!(!pg_pool.free_one(&hal, id));
    }

    #[test]
    fn test_ecn_stacked_vlan_pppoe_and_signed_inflight_underflow() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();

        // M4: QinQ stacked VLAN + PPPoE IPv4 & IPv6 classification.
        let qinq_pppoe_v4 = build_eth_ipv4(0x01, 2, true, 20);
        bus.write_bytes(PKT_MEM_BASE, &qinq_pppoe_v4);
        assert_eq!(
            classify_ecn(&hal, PKT_MEM_BASE, qinq_pppoe_v4.len() as u32),
            Some(EcnCodepoint::Ect1)
        );

        let pppoe_v6 = build_eth_ipv6(0x02, true);
        bus.write_bytes(PKT_MEM_BASE + 256, &pppoe_v6);
        assert_eq!(
            classify_ecn(&hal, PKT_MEM_BASE + 256, pppoe_v6.len() as u32),
            Some(EcnCodepoint::Ect0)
        );

        // M1: Signed inflight diff underflow (done > sent) clamps to 0.
        StaQEngine::reset_sta(&hal, STA_Q41_BASE, 20);
        hal.write16(STA_Q41_BASE + (20 << 4) + 2, 5); // done = 5, sent = 0
        assert_eq!(StaQEngine::inflight(&hal, STA_Q41_BASE, 20), 0);
    }

    #[test]
    fn test_hostadpt_sw_token_passthrough_and_txdone_forward() {
        let bus = SimBus::new();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();

        let pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 64, TX_JUMBO_STACK_BASE);
        pool.init(&hal3, 64);
        let rx_pool = RxBufIdPool::new(RX_BUFID_POOL_BASE, 64);
        rx_pool.init(&hal3, 64);

        // HostAdaptor IN ring 0 has 1 frame with host SW token 8192 (>= npu_token_limit 8192)
        hal3.write32(regs::hostadpt_in_base_ptr(0), HOST_IN_BASE);
        hal3.write32(regs::hostadpt_in_max_cnt(0), 64);
        hal3.write32(HOST_STAGED_BASE, TXD_HOST_POOL_BASE);
        hal3.write32(HOST_IN_BASE, (128u32 << 18) | 1);
        hal3.write32(HOST_IN_BASE + 4, PKT_MEM_BASE + 0x3000);
        hal3.write32(HOST_IN_BASE + 16, 0x1122_3344);
        hal3.write16(HOST_IN_BASE + 50, 8192);

        hal3.write32(TXDONE_IDS_BASE, 10);
        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ring_size: 512,
            txdone_ids_base: TXDONE_IDS_BASE,
            npu_token_limit: 8192,
            rx_pkt_buf_base: 0x0400_0000,
            tx_pkt_buf_base: 0x0500_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            rx_bufid_pool: rx_pool,
            txq_base: [TXQ_BASE, 0],
            mseg_base: [0, 0],
            tx_stage_base: [HOST_STAGED_BASE, 0],
        };
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);
        assert_eq!(ec3l.drain_host_in(&hal3, &ec3l_cfg, 4), 1);
        assert_eq!(pool.available(&hal3), 63); // SW token did NOT consume an NPU token!
        assert_eq!(hal3.read32(HOST_STAGED_BASE + 8) & 0xFFFF, TX_TOKEN_HOST_SW as u32);

        // Hart 2 pushes 0x7FFE frame without overwriting TXP token 8192
        let mut etxf_cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::Hybrid);
        etxf_cfg.tx_stage_base = [HOST_STAGED_BASE, 0];
        hal2.write32(TX_RING0_DESC_BASE + 4, 0x8000_0000);
        hal2.write32(TX_RING0_DESC_BASE + 16 + 4, 0x8000_0000);
        let mut etxf = EtxfState::new(1);
        assert_eq!(etxf.poll_batch(&hal2, &etxf_cfg, 0, 0), 1);
        assert_eq!(hal2.read16(TXD_POOL_BASE + 34), 8192);
        assert_eq!(hal2.read32(TX_RING0_DESC_BASE + 8), PKT_MEM_BASE + 0x3000);

        // TXDONE report carrying host SW token 8192 must forward to txq[0] and swap buf_id
        let buf10 = 0x0400_0000u32 + (10u32 << 11);
        hal3.write32(buf10 + 192, (TXDONE_HDR_TYPE_6 << 27) | (1 << 16) | 16);
        hal3.write32(buf10 + 192 + 12, 8192);
        hal3.write32(TXDONE_DESC_BASE + 4, (1u32 << 31) | (64u32 << 16));
        assert_eq!(ec3l.poll_txdone(&hal3, &ec3l_cfg, 4), 1);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 1);
        assert_eq!(hal3.read16(TXDONE_IDS_BASE), 0); // swapped to fresh buf_id 0
        assert_eq!(hal3.read32(TXQ_BASE), 10); // old buf_id 10 queued in txq[0]
        assert_eq!(hal3.read32(buf10), (64u32 << 3) | 0x0800_0000);
    }

    /// C-ABI Golden Vector 1: Hart2 `eagle_tx_ring_fill_fast` 256 B TXD + 16 B TX ring desc
    /// (`npu_wifi_eagle_dp.c:194-205`).
    #[test]
    fn test_c_abi_hart2_tx_ring_fill_fast_256b_txd_and_phys_fence() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();
        let cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::Hybrid);

        let mut st = EtxfState::new(1);
        // Band 0 at slot 511 (verifies non-zero `cpu << 8` indexing and wrap 511 -> 0).
        st.tx_cidx[0] = EAGLE_TX_RING0_SIZE - 1;
        st.tx_dma_cached[0] = 10;
        // Band 1 at slot 255 (verifies band 1 base and wrap 255 -> 0).
        st.tx_cidx[1] = EAGLE_TX_RING1_SIZE - 1;
        st.tx_dma_cached[1] = 10;

        bus.reset_stats();
        let wcid0: u32 = 0x03AB; // 11-bit WCID
        let w0_b0: u32 = wcid0 << 14;
        let w2_b0: u32 = 0xDA00_1234; // (w2 >> 24) & 0x7F = 0x5A (bit 31 masked out)
        let tok0: u16 = 0x1234;
        let buf0: u32 = 0x4451_2340;
        let len0: u32 = 1514;
        assert!(st.tx_ring_fill_fast(&hal, &cfg, 0, buf0, len0, w0_b0, w2_b0, tok0));
        assert_eq!(st.tx_cidx[0], 0);
        assert_eq!(bus.stats().fences, 1);

        let txd0 = TXD_POOL_BASE + ((EAGLE_TX_RING0_SIZE - 1) << 8);
        let phys0 = (txd0 & 0x3FFF_FFFF) | 0x8000_0000;
        let desc0 = TX_RING0_DESC_BASE + ((EAGLE_TX_RING0_SIZE - 1) << 4);
        assert_eq!(hal.read32(txd0 + 32), ((tok0 as u32) << 16) | 0x80);
        assert_eq!(
            hal.read32(txd0 + 36),
            (wcid0 << 8) | 0x5A | 0x0100_0000
        );
        assert_eq!(hal.read32(txd0 + 40), buf0);
        assert_eq!(hal.read32(txd0 + 64), len0);
        assert_eq!(hal.read32(desc0), phys0);
        assert_eq!(hal.read32(desc0 + 4), EAGLE_TX_DESC_CTRL);
        assert_eq!(hal.read32(desc0 + 8), buf0);

        // Band 1 golden vector
        let wcid1: u32 = 0x07FF;
        let w0_b1: u32 = (1 << 25) | (wcid1 << 14);
        let w2_b1: u32 = 0x7F00_0000;
        let tok1: u16 = 0x32FF;
        let buf1: u32 = 0x4452_0080;
        let len1: u32 = 64;
        assert!(st.tx_ring_fill_fast(&hal, &cfg, 1, buf1, len1, w0_b1, w2_b1, tok1));
        assert_eq!(st.tx_cidx[1], 0);
        assert_eq!(bus.stats().fences, 2);

        let txd1 = TXD_POOL_BASE_BAND1 + ((EAGLE_TX_RING1_SIZE - 1) << 8);
        let phys1 = (txd1 & 0x3FFF_FFFF) | 0x8000_0000;
        let desc1 = TX_RING1_DESC_BASE + ((EAGLE_TX_RING1_SIZE - 1) << 4);
        assert_eq!(hal.read32(txd1 + 32), ((tok1 as u32) << 16) | 0x80);
        assert_eq!(
            hal.read32(txd1 + 36),
            (wcid1 << 8) | 0x7F | 0x0100_0000
        );
        assert_eq!(hal.read32(txd1 + 40), buf1);
        assert_eq!(hal.read32(txd1 + 64), len1);
        assert_eq!(hal.read32(desc1), phys1);
        assert_eq!(hal.read32(desc1 + 4), EAGLE_TX_DESC_CTRL);
        assert_eq!(hal.read32(desc1 + 8), buf1);
    }

    /// C-ABI Golden Vector 2: Hart3 `drain_host_in` strict 76 B (`EAGLE_TXD_BYTES`, 19 `u32` words)
    /// TXD copy with boundary sentinel at +76 (`npu_wifi_eagle_dp.c`).
    #[test]
    fn test_c_abi_hart3_drain_host_in_76b_exact_copy() {
        assert_eq!(EAGLE_TXD_BYTES, 76);
        assert_eq!(EAGLE_TXD_WORDS, 19);

        let bus = SimBus::new();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();

        let pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 64, TX_JUMBO_STACK_BASE);
        pool.init(&hal3, 64);

        // Populate Host IN slot 0 with 19 distinct golden TXD words (+16..+92) and a 20th word
        // at +92 that must NOT be copied.
        hal3.write32(regs::hostadpt_in_base_ptr(1), HOST_IN_BASE);
        hal3.write32(regs::hostadpt_in_max_cnt(1), 64);
        hal3.write32(HOST_STAGED_BASE, TXD_HOST_POOL_BASE);
        let entry = HOST_IN_BASE;
        hal3.write32(entry, (512u32 << 18) | 1); // len=512, owner bit 0 = 1
        hal3.write32(entry + 4, PKT_MEM_BASE + 0x2000);
        for w in 0..EAGLE_TXD_WORDS {
            hal3.write32(entry + 16 + (w << 2), 0xA500_0000 | w);
        }
        hal3.write32(entry + 16 + EAGLE_TXD_BYTES, 0xBAD0_0020);

        // Place sentinel at destination +76 (word 19) for slot 0.
        let dst = TXD_HOST_POOL_BASE;
        hal3.write32(dst + EAGLE_TXD_BYTES, 0xCAFE_F00D);

        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0x0500_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            rx_bufid_pool: RxBufIdPool::new(RX_BUFID_POOL_BASE, 64),
            txq_base: [0, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, HOST_STAGED_BASE],
        };
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);
        assert_eq!(ec3l.drain_host_in(&hal3, &ec3l_cfg, 8), 1);

        // Verify all 19 words (0..76 B) copied verbatim and +76 sentinel untouched.
        for w in 0..EAGLE_TXD_WORDS {
            assert_eq!(
                hal3.read32(dst + (w << 2)),
                0xA500_0000 | w,
                "TXD word {w} mismatch"
            );
        }
        assert_eq!(hal3.read32(dst + EAGLE_TXD_BYTES), 0xCAFE_F00D);
        // Host IN CPU_IDX advanced to 1.
        assert_eq!(hal3.read32(regs::hostadpt_in_cpu_idx(1)), 1);

        // End-to-end: Hart2 `drain_host_staged` -> `tx_ring_push_host_txd` preserves the 76 B host
        // TXD into `txd_space[1]` (band 1) and patches only token/buf/len (`npu_wifi_eagle_dp.c:1715-1730`).
        let hal2 = bus.hal::<2>();
        init_wcid_slots_invalid(&hal2);
        init_buf_state_invalid(&hal2, 64);
        hal2.write32(TX_RING1_DESC_BASE + 4, 0x8000_0000);
        hal2.write32(TX_RING1_DESC_BASE + 16 + 4, 0x8000_0000);
        let mut etxf_cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::Hybrid);
        etxf_cfg.tx_stage_base = [0, HOST_STAGED_BASE];
        let mut etxf = EtxfState::new(1);
        assert_eq!(etxf.poll_batch(&hal2, &etxf_cfg, 0, 0), 1);
        assert_eq!(etxf.stats.host_tx_sent, 1);
        let ring_txd = TXD_POOL_BASE_BAND1;
        // Host TXD words outside patched token/buf/len (e.g. word 0, 7, 9, 11, 18) must be preserved.
        assert_eq!(hal2.read32(ring_txd), 0xA500_0000);
        assert_eq!(hal2.read32(ring_txd + 28), 0xA500_0007);
        assert_eq!(hal2.read32(ring_txd + 36), 0xA500_0009);
        assert_eq!(hal2.read32(ring_txd + 72), 0xA500_0012);
        // Patched buf (+40), token (+34 u16), len (+64 u16) since word 7 bit 27 == 0.
        assert_eq!(hal2.read32(ring_txd + 40), 0x0500_0000);
        assert_eq!(hal2.read16(ring_txd + 34), 0);
        assert_eq!(hal2.read16(ring_txd + 64), 512);
    }

    /// C-ABI Golden Vector 3: All 6 rings' doorbell (`CIDX` / `kick`) semantics — verifying
    /// `next index` (Wi-Fi TX) vs `last-processed index` (TDMA RX, RRO ind_cmd, TXDONE,
    /// RX Data Refill, MSDU PG Refill) including exact wrap-to-0 boundary values.
    #[test]
    fn test_c_abi_all_rings_doorbell_next_vs_last_processed_wrap() {
        let bus = SimBus::new();
        let hal1 = bus.hal::<1>();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hal4 = bus.hal::<4>();

        // 1. Wi-Fi TX ring (Band 0): next index (`cpu_idx` after increment); wrap 511 -> 0 kicks 0.
        // 2. TDMA RX ring (Ring 0): last-processed index; wrap 1023 -> 0 kicks 1023.
        init_wcid_slots_invalid(&hal2);
        init_buf_state_invalid(&hal2, 64);
        let etxf_cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::Hybrid);
        etxf_cfg.token_pool.init(&hal2, 64);
        let mut etxf = EtxfState::new(1);
        etxf.tx_cidx[0] = EAGLE_TX_RING0_SIZE - 1;
        etxf.tx_dma_cached[0] = 10;
        etxf.tdma_idx[0] = 1023;
        push_tdma_desc(&hal2, TDMA_RX0_DESC_BASE, 1023, PKT_MEM_BASE, 200, 0, 5);
        assert_eq!(etxf.poll_batch(&hal2, &etxf_cfg, 0, 1), 1);
        let tx_reg0 = etxf_cfg.hif_base.offset(etxf_cfg.tx_ring_reg_off[0]).unwrap();
        // Wi-Fi TX CIDX = next index (0 after wrapping from 511).
        assert_eq!(hal2.read32(tx_reg0 + 0x08), 0);
        // TDMA RX CIDX = last-processed index (1023 after wrapping tdma_idx 1023 -> 0).
        assert_eq!(hal2.read32(TDMA_RX_BASE_PTR0 + 0x08), 1023);

        // 3. RRO v3 `ind_cmd` ring (Hart1): last-processed index; wrap 1535 -> 0 kicks 1535.
        let hif1 = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();
        let erxd_cfg = ErxdConfig {
            hif_base: hif1,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            ind_cmd_ring_base: IND_CMD_RING_BASE,
            session_tbl_base: SESSION_TBL_BASE,
            txq_base: [0, TXQ_BASE],
            mseg_base: [0, MSEG_BASE],
            rx_pkt_buf_base: 0,
        };
        let mut erxd = ErxdState::new();
        erxd.ind_idx = IND_CMD_RING_SIZE - 1; // 1535
        let e_last = IND_CMD_RING_BASE + ((IND_CMD_RING_SIZE - 1) << 3);
        hal1.write32(e_last, 0); // seq_id=0, start_seq=0
        hal1.write32(e_last + 4, 0); // gen=0 matches expected_gen=0, count=0
        hal1.write32(IND_CMD_RING_BASE + 4, 0); // slot 0 has gen=0 != flipped expected_gen=1
        assert_eq!(erxd.poll_batch(&hal1, &erxd_cfg, 4), 1);
        assert_eq!(erxd.ind_idx, 0);
        assert_eq!(erxd.expected_gen, 1);
        let ind_kick_reg = hif1.offset(0x0010).unwrap();
        assert_eq!(hal1.read32(ind_kick_reg), IND_CMD_RING_SIZE - 1);

        // 4. TXDONE ring (Hart3): last-processed index; wrap 511 -> 0 kicks 511.
        let ec3l_cfg = Ec3lConfig {
            hif_base: hif1,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: etxf_cfg.token_pool,
            rx_bufid_pool: RxBufIdPool::new(RX_BUFID_POOL_BASE, 64),
            txq_base: [0, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };
        let mut ec3l = Ec3lState::new();
        ec3l.txdone_idx = 511;
        hal3.write32(TXDONE_BUF_BASE, (TXDONE_HDR_TYPE_6 << 27) | 12);
        let td511 = TXDONE_DESC_BASE + (511 << 4);
        hal3.write32(td511, TXDONE_BUF_BASE);
        hal3.write32(td511 + 4, 1 << 31);
        assert_eq!(ec3l.poll_txdone(&hal3, &ec3l_cfg, 1), 1);
        assert_eq!(ec3l.txdone_idx, 0);
        let txdone_reg = hif1.offset(0x0100).unwrap();
        assert_eq!(hal3.read32(txdone_reg + 0x08), 511);

        // 5. RX Data Refill & 6. MSDU PG Refill (Hart4): last-refilled index; wrap 255 -> 0 kicks 255.
        let hif4 = HifMmioBase::new(1, EAGLE_HIF1_LO + 0x1000).unwrap();
        let rx_pool = RxBufIdPool::new(RX_BUFID_POOL_BASE, 512);
        rx_pool.init(&hal4, 512);
        let pg_pool = MsduPgPool::new(MSDU_BITMAP_BASE, MSDU_PAGES_BASE, 8);
        pg_pool.init(&hal4);
        let erfl_cfg = ErflConfig {
            hif_base: hif4,
            rx_ring_reg_off: [0x0100, 0x0110],
            rx_ring_desc_base: [RX_RING0_DESC_BASE, 0],
            rx_ring_mask: [255, 0],
            rx_buf_base: PKT_MEM_BASE,
            pg_ring_reg_off: [0x0200, 0x0210, 0x0220],
            pg_ring_desc_base: [PG_RING0_DESC_BASE, 0, 0],
            pg_ring_mask: [255, 511, 1023],
            rx_bufid_pool: rx_pool,
            msdu_pg_pool: pg_pool,
        };
        let mut erfl = ErflState::new();
        erfl.rx_cidx[0] = 255;
        let rx_reg = hif4.offset(0x0100).unwrap();
        hal4.write32(rx_reg + 0x0C, 0); // didx = 0 -> 1 slot (255) available, wraps to 0
        assert_eq!(erfl.refill_rx_ring(&hal4, &erfl_cfg, 0, 4), 1);
        assert_eq!(erfl.rx_cidx[0], 0);
        assert_eq!(hal4.read32(rx_reg + 0x08), 255);

        erfl.pg_cidx[0] = 255;
        let pg_reg = hif4.offset(0x0200).unwrap();
        hal4.write32(pg_reg + 0x0C, 0);
        assert_eq!(erfl.refill_pg_ring(&hal4, &erfl_cfg, 0, 4), 1);
        assert_eq!(erfl.pg_cidx[0], 0);
        assert_eq!(hal4.read32(pg_reg + 0x08), 255);
    }

    /// C-ABI Golden Vector 4: L4S 512 B shared window offsets `0x2C / 0x30 / 0x34`
    /// (`log_phase / win_pkts / win_marks`) + `last_qlen` (`0x3C`) + `AlreadyCe` semantics
    /// (`npu_aqm.h:74-92`, `npu_l4s.c:126-127, 280-313`).
    #[test]
    fn test_c_abi_l4s_512b_window_offsets_2c_30_34_and_log_rotation() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();

        let mut l4s = L4sEngine::new(L4S_STATE_BASE, 4, 0xCAFE);
        l4s.reset_window(&hal);

        // Verify `update_qlen` saves previous `qlen` into +0x3C (`last_qlen`).
        l4s.update_qlen(&hal, 1, 0, 10);
        let p1 = L4S_STATE_BASE + 0x00E0;
        assert_eq!(hal.read32(p1 + port_off::QLEN), 10);
        assert_eq!(hal.read32(p1 + port_off::LAST_QLEN), 0);
        l4s.update_qlen(&hal, 1, 0, 25);
        assert_eq!(hal.read32(p1 + port_off::QLEN), 25);
        assert_eq!(hal.read32(p1 + port_off::LAST_QLEN), 10);

        // Process 1 ECT(1) (marked -> win_pkts=1, win_marks=1) and 1 already-CE (win_pkts=2, win_marks=1).
        let ctl = parse_aqm_ctl(encode_aqm_ctl(
            7,
            aqm_flags::EN | aqm_flags::BRIDGE_L4S | aqm_flags::CLASSIC_ECN,
        ));
        let ect1 = build_eth_ipv4(0x01, 0, false, 20);
        bus.write_bytes(PKT_MEM_BASE, &ect1);
        assert_eq!(
            l4s.process_packet(&hal, ctl, 1, 0, PKT_MEM_BASE, ect1.len() as u32),
            L4sAction::MarkedL4s
        );
        // Same buffer is now CE: must return AlreadyCe without incrementing +0x34 (`win_marks`).
        assert_eq!(
            l4s.process_packet(&hal, ctl, 1, 0, PKT_MEM_BASE, ect1.len() as u32),
            L4sAction::AlreadyCe
        );

        // Verify exact raw offsets on Port 1 (`+0x00E0`):
        // +0x2C = log_phase (0, NOT ctl.flags), +0x30 = win_pkts (2, NOT ctl.epoch=7), +0x34 = win_marks (1).
        assert_eq!(hal.read32(p1 + 0x2C), 0);
        assert_eq!(hal.read32(p1 + 0x30), 2);
        assert_eq!(hal.read32(p1 + 0x34), 1);

        let st1 = l4s.read_port_stats(&hal, 1);
        assert_eq!(st1.pkts, 2);
        assert_eq!(st1.marks, 1);
        assert_eq!(st1.log_phase, 0);
        assert_eq!(st1.win_pkts, 2);
        assert_eq!(st1.win_marks, 1);
        assert_eq!(st1.qlen, 25);
        assert_eq!(st1.last_qlen, 10);

        // 10s log-window rotation: boundary emits (2, 1), sets log_phase=1, resets win_pkts/win_marks to 0.
        assert_eq!(l4s.tick_log_window(&hal, 1, true), Some((2, 1)));
        assert_eq!(hal.read32(p1 + 0x2C), 1);
        assert_eq!(hal.read32(p1 + 0x30), 0);
        assert_eq!(hal.read32(p1 + 0x34), 0);
        // Repeated boundary call while log_phase==1 is suppressed.
        assert_eq!(l4s.tick_log_window(&hal, 1, true), None);
        // Non-boundary tick clears log_phase back to 0.
        assert_eq!(l4s.tick_log_window(&hal, 1, false), None);
        assert_eq!(hal.read32(p1 + 0x2C), 0);
    }

    #[test]
    fn test_hart3_txdone_multigroup_0x7fff_padding_and_10bit_cnt() {
        let bus = SimBus::new();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();

        let pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 512, TX_JUMBO_STACK_BASE);
        pool.init(&hal3, 0);
        let rx_pool = RxBufIdPool::new(RX_BUFID_POOL_BASE, 64);
        rx_pool.init(&hal3, 64);
        hal3.write16(TXDONE_IDS_BASE, 7);

        let cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ring_size: 512,
            txdone_ids_base: TXDONE_IDS_BASE,
            npu_token_limit: 8192,
            rx_pkt_buf_base: 0x0400_0000,
            tx_pkt_buf_base: 0x0500_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            rx_bufid_pool: rx_pool,
            txq_base: [TXQ_BASE, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };

        // Report 0: Multi-group MT7996 TXFREE v7 with odd group sizes (0x7FFF padding in tok1).
        // Group 1: tok0=10, tok1=0x7FFF; Group 2: tok0=8192 (Host SW), tok1=0x7FFF; Group 3: tok0=11, tok1=0x7FFF.
        let buf7 = 0x0400_0000u32 + (7u32 << 11) + 192;
        let report_len = 12 + 6 * 4;
        hal3.write32(buf7, (TXDONE_HDR_TYPE_24 << 27) | (3 << 16) | report_len);
        hal3.write32(buf7 + 12, 0xC000_0001); // group 1 PAIR/HEADER
        hal3.write32(buf7 + 16, 10u32 | ((TX_TOKEN_TERM as u32) << 15));
        hal3.write32(buf7 + 20, 0xC000_0002); // group 2 PAIR/HEADER
        hal3.write32(buf7 + 24, 8192u32 | ((TX_TOKEN_TERM as u32) << 15));
        hal3.write32(buf7 + 28, 0xC000_0003); // group 3 PAIR/HEADER
        hal3.write32(buf7 + 32, 11u32 | ((TX_TOKEN_TERM as u32) << 15));
        hal3.write32(TXDONE_DESC_BASE + 4, (1u32 << 31) | (64u32 << 16));

        let mut ec3l = Ec3lState::new();
        assert_eq!(ec3l.poll_txdone(&hal3, &cfg, 4), 1);
        assert_eq!(ec3l.stats.tokens_reclaimed, 2);
        assert_eq!(ec3l.stats.host_sw_tokens, 1);
        assert_eq!(ec3l.stats.txdone_host_forwarded, 1);
        assert_eq!(pool.available(&hal3), 2);
        assert_eq!(hal3.read16(TXDONE_IDS_BASE), 0);

        // Report 1: `tok_count` is an 8-bit field (`(hdr >> 16) & 0xFF`, matching
        // ClankerNPU): 260 & 0xFF == 4 reclaims exactly the first 4 tokens.
        let cur_bid = hal3.read16(TXDONE_IDS_BASE + 2) as u32;
        let buf_r1 = 0x0400_0000u32 + (cur_bid << 11) + 192;
        let len_r1 = 12 + 130 * 4;
        hal3.write32(buf_r1, (TXDONE_HDR_TYPE_6 << 27) | (260 << 16) | len_r1);
        for w in 0..130u32 {
            let t0 = (w * 2 + 20) & 0x7FFF;
            let t1 = (w * 2 + 21) & 0x7FFF;
            hal3.write32(buf_r1 + 12 + (w << 2), t0 | (t1 << 15));
        }
        let d1 = TXDONE_DESC_BASE + 16;
        hal3.write32(d1 + 4, (1u32 << 31) | (64u32 << 16));
        assert_eq!(ec3l.poll_txdone(&hal3, &cfg, 4), 1);
        assert_eq!(ec3l.stats.tokens_reclaimed, 6);
        assert_eq!(pool.available(&hal3), 6);
    }

    #[test]
    fn test_hart3_mseg_two_phase_waits_without_corrupting_partial_frame() {
        let bus = SimBus::new();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();

        let pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 64, TX_JUMBO_STACK_BASE);
        pool.init(&hal3, 64);
        let rx_pool = RxBufIdPool::new(RX_BUFID_POOL_BASE, 64);
        rx_pool.init(&hal3, 64);
        let mut init_ids = [0u16; 2];
        assert_eq!(rx_pool.alloc_batch(&hal3, &mut init_ids), 2);
        let avail_before = rx_pool.available(&hal3);

        hal3.write32(regs::HOSTADPT_TX_DMA_PTR, HOST_OUT_BASE);
        hal3.write32(regs::HOSTADPT_RX_DMA_PTR, HOST_OUT_BASE + 0x4000);

        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0x0400_0000,
            tx_pkt_buf_base: 0x0500_0000,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0, 0],
            mseg_base: [0, MSEG_BASE],
            tx_stage_base: [0, 0],
        };
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);

        // Only segment 0 is written (count=2, idx=1, last=0, valid=1); segment 1 still has valid=0.
        let flags0: u8 = (2 << 5) | (1 << 2) | 1;
        hal3.write32(MSEG_BASE, init_ids[0] as u32);
        hal3.write32(MSEG_BASE + 4, (512u32 << 16) | 1024);
        hal3.write32(MSEG_BASE + 8, flags0 as u32);
        hal3.write32(MSEG_BASE + 12 + 8, 0);

        assert_eq!(ec3l.drain_out_queues(&hal3, &ec3l_cfg), 0);
        assert_eq!(ec3l.mseg_ridx[1], 0);
        assert_eq!(hal3.read32(MSEG_BASE + 8), flags0 as u32);
        assert_eq!(rx_pool.available(&hal3), avail_before);

        // Segment 1 arrives (count=2, idx=2, last=1, valid=1): full frame drains cleanly.
        let flags1: u8 = (2 << 5) | (2 << 2) | 2 | 1;
        hal3.write32(MSEG_BASE + 12, init_ids[1] as u32);
        hal3.write32(MSEG_BASE + 12 + 4, (512u32 << 16) | 1024);
        hal3.write32(MSEG_BASE + 12 + 8, flags1 as u32);

        assert_eq!(ec3l.drain_out_queues(&hal3, &ec3l_cfg), 2);
        assert_eq!(ec3l.mseg_ridx[1], 2);
        assert_eq!(hal3.read32(regs::hostadpt_rx_dma_idx(1)), 2);
        assert_eq!(rx_pool.available(&hal3), avail_before + 2);
    }

    #[test]
    fn test_tdma_rx_token_swap_and_uncached_ecn_marking() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();
        init_wcid_slots_invalid(&hal);
        init_buf_state_invalid(&hal, 1024);

        let mut cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::DelayLimit);
        let tx_pkt_base_phys = 0x8CC0_0000u32;
        cfg.tx_pkt_buf_base = tx_pkt_base_phys;
        // Initialize token pool, then drain 0..500 so next allocated replacement token is 500.
        cfg.token_pool.init(&hal, 600);
        for _ in 0..500 {
            assert!(cfg.token_pool.alloc_one_unlocked(&hal).is_some());
        }

        // Enable AQM delay-limit + ECN marking and pre-arm standing queue for wcid=7.
        hal.write32(
            NPU_MIB_AQM,
            encode_aqm_ctl(1, aqm_flags::EN | aqm_flags::STA_ECN | aqm_flags::STA_DROP),
        );
        StaQEngine::reset_sta(&hal, STA_Q41_BASE, 7);
        bus.set_mcycle(100 << 16);
        StaQEngine::record_sent(&hal, STA_Q41_BASE, BUF_STATE_BASE, 7, 10);
        bus.set_mcycle(350 << 16);
        assert_eq!(
            StaQEngine::record_done_tok(&hal, STA_Q41_BASE, BUF_STATE_BASE, 10),
            Some(7)
        );
        // Keep >= 64 (min_q default) inflight frames and arm standing-queue interval.
        for t in 100..170u16 {
            StaQEngine::record_sent(&hal, STA_Q41_BASE, BUF_STATE_BASE, 7, t);
        }

        let frame_tok = 42u32;
        let frame_phys = tx_pkt_base_phys + (frame_tok << 11);
        let frame_uncached = (frame_phys & 0x3FFF_FFFF) | 0x4000_0000;
        let ect1 = build_eth_ipv4(0x01, 0, false, 300);
        bus.write_bytes(frame_uncached, &ect1);

        let mut st = EtxfState::new(0x55);
        // First pass arms CoDel standing-queue timer; advance past 100ms interval for second pass.
        push_tdma_desc(
            &hal,
            TDMA_RX0_DESC_BASE,
            0,
            frame_phys,
            ect1.len() as u32,
            0,
            7,
        );
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 1), 1);

        // Second pass on slot 1 with token 43 triggers ECN CE marking at uncached alias!
        let frame2_tok = 43u32;
        let frame2_phys = tx_pkt_base_phys + (frame2_tok << 11);
        let frame2_uncached = (frame2_phys & 0x3FFF_FFFF) | 0x4000_0000;
        bus.write_bytes(frame2_uncached, &ect1);
        bus.advance_mcycle(2_000 << 16);
        push_tdma_desc(
            &hal,
            TDMA_RX0_DESC_BASE,
            1,
            frame2_phys,
            ect1.len() as u32,
            0,
            7,
        );
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 1), 1);

        // Verify TXD slot 0 carries frame_tok=42 (NOT replacement token 500),
        // TDMA slot 0+8 was swapped to replacement buffer for token 500, and slot 0+4 re-armed.
        assert_eq!(hal.read32(TXD_POOL_BASE + 32), (42u32 << 16) | 0x80);
        assert_eq!(hal.read32(TDMA_RX0_DESC_BASE + 8), tx_pkt_base_phys + (500 << 11));
        assert_eq!(hal.read32(TDMA_RX0_DESC_BASE + 4), 0x800);
        assert_eq!(
            StaQEngine::record_done_tok(&hal, STA_Q41_BASE, BUF_STATE_BASE, 42),
            Some(7)
        );

        // Verify TXD slot 1 carries frame2_tok=43, TDMA slot 1+8 swapped to token 508
        // (pass 1 allocated 500..508, used 500, and freed 501..508 back to tail),
        // and ECN CE was marked at UNCACHED address 0x4CC0_xxxx (visible directly to DMA
        // without dirtying cached 0x8CC0_xxxx or triggering any D-Cache coherency violation).
        assert_eq!(hal.read32(TXD_POOL_BASE + 256 + 32), (43u32 << 16) | 0x80);
        assert_eq!(hal.read32(TDMA_RX0_DESC_BASE + 32 + 8), tx_pkt_base_phys + (508 << 11));
        assert_eq!(st.stats.aqm_ecn_marked, 2);
        assert_eq!(
            classify_ecn(&hal, frame2_uncached, ect1.len() as u32),
            Some(EcnCodepoint::Ce)
        );
        // External DMA read at physical address must observe CE (0x03) with zero dirty-line violations.
        assert_eq!(bus.dma_read_bytes(frame2_phys, 20)[15] & 0x03, 0x03);
        assert!(bus.dcache_violations().is_empty());
    }

    #[test]
    fn test_wave5_simbus_dcache_coherency_0xfc0_0xfc2_and_hw_mutex_ports() {
        // 1. HW_MUTEX: id >= 32 OOB rejection + hart % 4 port ownership & alias tracking
        let bus = SimBus::new();
        let h0 = bus.hal::<0>();
        let h1 = bus.hal::<1>();
        let h4 = bus.hal::<4>(); // shares hardware port 0 with Hart 0 (4 % 4 == 0)

        assert!(h0.try_lock(HW_MUTEX_COUNT).is_none(), "id == 32 must be rejected");
        assert!(h0.try_lock(255).is_none(), "id == 255 must be rejected");
        assert_eq!(bus.stats().mutex_oob_rejects, 2);

        {
            let _g0 = h0.try_lock(5).expect("Hart 0 acquires mutex 5");
            assert!(bus.any_mutex_held());
            // Hart 1 (port 1) blocked on mutex 5 (normal contention, not port alias)
            assert!(h1.try_lock(5).is_none());
            assert_eq!(bus.stats().mutex_port_alias_collisions, 0);
            // Hart 4 (port 0 == Hart 0 port 0) triggers hardware port-alias collision
            assert!(h4.try_lock(5).is_none());
            assert_eq!(bus.stats().mutex_port_alias_collisions, 1);
        }
        assert!(!bus.any_mutex_held());
        // Once released, Hart 4 can acquire mutex 5 cleanly
        {
            let _g4 = h4.try_lock(5).expect("Hart 4 acquires mutex 5 after release");
            assert!(bus.any_mutex_held());
        }
        assert!(!bus.any_mutex_held());

        // 2. D-Cache Coherency Tracker: missing 0xFC0 writeback caught on DMA & peer read
        bus.enable_dcache_coherency(false);
        let h6 = bus.hal::<6>();
        let cached_addr: u32 = 0x841A_0040;
        let uncached_addr: u32 = 0x441A_0040;

        // Hart 6 writes cached DRAM without 0xFC0 -> DMA read must flag missing writeback
        h6.write32(cached_addr, 0x1234_5678);
        let dma_val = bus.dma_read32(cached_addr);
        assert_eq!(dma_val, 0x1234_5678);
        assert_eq!(
            bus.dcache_violations(),
            vec![DcacheViolation {
                line_addr: cached_addr & !63,
                kind: DcacheViolationKind::DirtyLineMissingWriteback0xFc0 {
                    writer_hart: 6,
                    reader_hart: None,
                },
            }]
        );

        // Hart 6 flushes with 0xFC0 -> subsequent DMA & uncached reads have zero new violations
        h6.dcache_wb_inv_line_0xfc0(cached_addr);
        assert_eq!(bus.stats().dcache_wb_inv_lines, vec![cached_addr]);
        let prev_v = bus.dcache_violations().len();
        assert_eq!(bus.dma_read32(cached_addr), 0x1234_5678);
        assert_eq!(h0.read32(uncached_addr), 0x1234_5678);
        assert_eq!(bus.dcache_violations().len(), prev_v);

        // 3. D-Cache Coherency Tracker: missing 0xFC2 invalidate caught after DMA write
        let h2 = bus.hal::<2>();
        let rx_line: u32 = 0x8450_0100;
        let _ = h2.read32(rx_line); // Hart 2 caches line (valid=true)
        bus.dma_write32(rx_line, 0xDEAD_BEEF); // External DMA updates DRAM -> line stale for Hart 2
        let _ = h2.read32(rx_line); // Missing 0xFC2 -> must record StaleLineMissingInvalidate0xFc2
        assert_eq!(
            bus.dcache_violations().last(),
            Some(&DcacheViolation {
                line_addr: rx_line & !63,
                kind: DcacheViolationKind::StaleLineMissingInvalidate0xFc2 { reader_hart: 2 },
            })
        );

        // After 0xFC2 invalidate, Hart 2 reads cleanly with zero new violations
        bus.dma_write32(rx_line, 0xCAFE_BABE);
        h2.dcache_inv_line_0xfc2(rx_line);
        let v_before = bus.dcache_violations().len();
        assert_eq!(h2.read32(rx_line), 0xCAFE_BABE);
        assert_eq!(bus.dcache_violations().len(), v_before);
    }

    #[test]
    #[should_panic(expected = "SimBus D-Cache coherency violation")]
    fn test_wave5_simbus_dcache_strict_mode_panics_on_missing_0xfc0() {
        let bus = SimBus::new();
        // Default SimBus now has D-Cache coherency enabled & strict without calling enable_dcache_coherency
        let h6 = bus.hal::<6>();
        h6.write32(0x841A_0000, 0xAABB_CCDD);
        let _ = bus.dma_read32(0x841A_0000);
    }

    #[test]
    #[should_panic(expected = "DirtyLineInvalidatedWithoutWriteback")]
    fn test_wave6_simbus_dirty_line_0xfc2_panics_by_default() {
        let bus = SimBus::new();
        let h2 = bus.hal::<2>();
        let addr = 0x8450_0200;
        h2.write32(addr, 0x1122_3344);
        // Invalidating a dirty line with 0xFC2 (instead of 0xFC0 writeback) must fail hard
        h2.dcache_inv_line_0xfc2(addr);
    }

    #[test]
    fn test_wave6_simbus_dirty_line_0xfc2_records_violation_and_opt_out_works() {
        let bus = SimBus::new();
        bus.enable_dcache_coherency(false);
        let h3 = bus.hal::<3>();
        let addr = 0x8450_0300;
        h3.write32(addr, 0x5566_7788);
        h3.dcache_inv_line_0xfc2(addr);
        assert_eq!(
            bus.dcache_violations(),
            vec![DcacheViolation {
                line_addr: addr & !63,
                kind: DcacheViolationKind::DirtyLineInvalidatedWithoutWriteback { hart_id: 3 },
            }]
        );

        // Explicit opt-out for pure logic stubs
        let stub_bus = SimBus::new();
        stub_bus.disable_dcache_coherency_for_test();
        let h0 = stub_bus.hal::<0>();
        h0.write32(0x8450_0400, 0xDEAD_BEEF);
        h0.dcache_inv_line_0xfc2(0x8450_0400);
        assert!(stub_bus.dcache_violations().is_empty());
    }

    #[test]
    fn test_wave6_simbus_cross_line_boundary_audit() {
        let bus = SimBus::new();
        bus.enable_dcache_coherency(false);
        let h1 = bus.hal::<1>();
        let line0 = 0x8450_0800;
        let line1 = line0 + 64;

        // Hart 1 caches both line0 and line1
        let _ = h1.read32(line0);
        let _ = h1.read32(line1);

        // DMA writes to byte 0 of line1 (making line1[0..4) stale in Hart 1)
        bus.dma_write_bytes(line1, &[0x11, 0x22, 0x33, 0x44]);

        // Unaligned 4-byte read spanning line0[62..64) and line1[0..2) MUST detect stale line1
        let _ = h1.read32(line0 + 62);
        assert!(
            bus.dcache_violations().iter().any(|v| v.line_addr == line1
                && v.kind == DcacheViolationKind::StaleLineMissingInvalidate0xFc2 { reader_hart: 1 }),
            "Cross-64B-line read must catch stale bytes in the second cache line"
        );

        // Cross-line cached write by Hart 2 must mark BOTH line0 and line1 dirty
        let bus2 = SimBus::new();
        bus2.enable_dcache_coherency(false);
        let h1b = bus2.hal::<1>();
        let h2b = bus2.hal::<2>();
        h2b.write32(line0 + 62, 0xAABB_CCDD);
        // Uncached read of line1 by Hart 1 must catch Hart 2's dirty line1
        let _ = h1b.read32(line1 - 0x4000_0000);
        assert!(
            bus2.dcache_violations().iter().any(|v| v.line_addr == line1
                && v.kind
                    == DcacheViolationKind::DirtyLineMissingWriteback0xFc0 {
                        writer_hart: 2,
                        reader_hart: Some(1),
                    }),
            "Cross-64B-line cached write must mark second cache line dirty"
        );
    }

    /// Helper: stage one RRO v3 `ind_cmd` + `addr_elem` + 128 B MSDU page containing 1..=5 RXDs.
    #[allow(clippy::too_many_arguments)]
    fn stage_rro_v3_cmd(
        hal: &SimHal<1>,
        ind_ring_base: u32,
        ind_idx: u32,
        gen: u8,
        session_tbl_base: u32,
        seq_num: u32,
        ind_reason: u32,
        page_phys: u32,
        rxds: &[(u16, u16, u32, u32, bool)], // (buf_id, pkt_len, rxd2, rxd3, is_last_seg)
        hdr_trans: bool,
        hdr_off_words: u32,
    ) {
        let page_u = (page_phys & 0x3FFF_FFFF) | 0x4000_0000;
        hal.write32(page_u + 120, 0); // next_page = 0
        hal.write32(page_u + 124, 0); // owner bit 31 = 0 (SW ready)
        for (i, &(buf_id, pkt_len, rxd2, rxd3, is_last)) in rxds.iter().enumerate() {
            let rxd_addr = page_u + (i as u32) * 24;
            let mut rxd1 = ((pkt_len as u32) << 16) | ((hdr_off_words & 0x7F) << 4);
            if is_last {
                rxd1 |= 1 << 30; // LS0 = 1 (last segment)
            }
            if hdr_trans {
                rxd1 |= 1 << 14; // 802.3 header translated
            }
            hal.write32(rxd_addr, 0x8200_0000);
            hal.write32(rxd_addr + 4, rxd1);
            hal.write32(rxd_addr + 8, rxd2);
            hal.write32(rxd_addr + 12, rxd3);
            hal.write32(rxd_addr + 16, buf_id as u32);
        }
        // Session table entry for `seq_id == RRO_SESSION_COUNT (1024)`.
        let elem = session_tbl_base + ((seq_num & 0x03FF) << 3);
        let sig = (seq_num >> 10) & 0xFF;
        let edata = (sig << 24) | ((rxds.len() as u32) << 4);
        hal.write32(elem, page_phys);
        hal.write32(elem + 4, edata);

        // `ind_cmd` entry at `ind_idx`.
        let cmd_addr = ind_ring_base + (ind_idx << 3);
        let data0 = (ind_reason << 28) | ((seq_num & 0x0FFF) << 16) | 1024;
        let data1 = ((gen as u32) << 29) | 1;
        hal.write32(cmd_addr, data0);
        hal.write32(cmd_addr + 4, data1);
    }

    /// Test-only HAL wrapper over `SimHal<3>` that models AN7581's hardware-popping
    /// `PPE_WIFI_BUF_CNT` / `PPE_WIFI_BUF_ID` / `PPE_WIFI_BUF_INFO` FIFO register semantics.
    struct PpeFifoHal<'a> {
        inner: &'a SimHal<3>,
        fifo: RefCell<std::collections::VecDeque<(u32, u32)>>,
    }

    impl<'a> PpeFifoHal<'a> {
        fn new(inner: &'a SimHal<3>) -> Self {
            Self {
                inner,
                fifo: RefCell::new(std::collections::VecDeque::new()),
            }
        }
        fn push(&self, id_word: u32, info_word: u32) {
            self.fifo.borrow_mut().push_back((id_word, info_word));
        }
    }

    impl<'a> MmioOps for PpeFifoHal<'a> {
        fn read8(&self, addr: u32) -> u8 { self.inner.read8(addr) }
        fn read16(&self, addr: u32) -> u16 { self.inner.read16(addr) }
        fn read32(&self, addr: u32) -> u32 {
            use npu_hal_iface::regs;
            if addr == regs::PPE_WIFI_BUF_CNT {
                return self.fifo.borrow().len() as u32;
            }
            if addr == regs::PPE_WIFI_BUF_ID {
                return self.fifo.borrow().front().map(|e| e.0).unwrap_or(0x8000_0000);
            }
            if addr == regs::PPE_WIFI_BUF_INFO {
                return self.fifo.borrow().front().map(|e| e.1).unwrap_or(0);
            }
            self.inner.read32(addr)
        }
        fn write8(&self, addr: u32, val: u8) { self.inner.write8(addr, val) }
        fn write16(&self, addr: u32, val: u16) { self.inner.write16(addr, val) }
        fn write32(&self, addr: u32, val: u32) {
            use npu_hal_iface::regs;
            if addr == regs::PPE_WIFI_BUF_ID && (val & regs::PPE_WIFI_BUF_POP) != 0 {
                self.fifo.borrow_mut().pop_front();
                return;
            }
            self.inner.write32(addr, val);
        }
    }

    impl<'a> CacheOps for PpeFifoHal<'a> {
        fn dcache_wb_inv_line_0xfc0(&self, addr: u32) { self.inner.dcache_wb_inv_line_0xfc0(addr) }
        fn dcache_inv_line_0xfc2(&self, addr: u32) { self.inner.dcache_inv_line_0xfc2(addr) }
        fn fence_rw(&self) { self.inner.fence_rw() }
        fn rmb(&self) { self.inner.rmb() }
        fn wmb(&self) { self.inner.wmb() }
    }

    impl<'a> CycleCounter for PpeFifoHal<'a> {
        fn mcycle(&self) -> u32 { self.inner.mcycle() }
    }

    impl<'a> HwMutexOps for PpeFifoHal<'a> {
        type Guard<'b> = SimMutexGuard where Self: 'b;
        fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
            self.inner.try_lock(id)
        }
    }

    impl<'a> DmaRingOps for PpeFifoHal<'a> {
        fn ring_read_didx(&self, base: u32) -> u32 { self.inner.ring_read_didx(base) }
        fn ring_read_cidx(&self, base: u32) -> u32 { self.inner.ring_read_cidx(base) }
        fn ring_write_cidx(&self, base: u32, cidx: u32) { self.inner.ring_write_cidx(base, cidx) }
        fn ring_kick_reg(&self, reg_addr: u32, idx: u32) { self.inner.ring_kick_reg(reg_addr, idx) }
        fn dma_copy(&self, ch: u32, src: u32, dst: u32, len: u32) -> bool {
            self.inner.dma_copy(ch, src, dst, len)
        }
    }

    #[test]
    fn test_wave8_m1_wifi_rx_ppe_hit_zero_cpu_direct_path() {
        use npu_eagle_wifi::bufid::{MsduPgPool, RxBufIdPool};
        use npu_eagle_wifi::hart1_erxd::{
            ErxdConfig, ErxdState, TDMA_TX_CIDX0_REG, TDMA_TX_DESC_BUF_OWNER_BIT,
            TDMA_TX_DESC_DDONE_BIT, TDMA_TX_DIDX0_REG,
        };
        use npu_eagle_wifi::hart3_ec3l::{Ec3lConfig, Ec3lState};
        use npu_hal_iface::{regs, HifMmioBase, EAGLE_HIF0_LO};

        let bus = SimBus::new();
        bus.disable_dcache_coherency_for_test();
        let h1 = bus.hal::<1>();
        let h3 = bus.hal::<3>();

        let ind_ring_base = 0x4500_0000;
        let session_tbl_base = 0x4501_0000;
        let rx_pkt_buf_base = 0x8510_0000;
        let txq0_base = 0x4502_0000;
        let txq1_base = 0x4502_8000;
        let mseg1_base = 0x4503_0000;
        let tdma_tx_ring_base = 0x4504_0000;
        let host_out0_base = 0x4505_0000;
        let page_phys = 0x8506_0000;
        let rx_pool = RxBufIdPool::new(0x4507_0000, 64);
        rx_pool.init(&h1, 16);
        let pg_pool = MsduPgPool::new(0x4507_4000, 0x8506_0000, 32);
        pg_pool.init(&h1);

        // Pre-initialize TDMA_TX_RING0 slot 0: DDONE = 1, desc[5] = 0x7F40_87FF.
        h1.write32(tdma_tx_ring_base + 4, TDMA_TX_DESC_DDONE_BIT);
        h1.write32(tdma_tx_ring_base + 20, 0x7F40_87FF);
        h1.write32(TDMA_TX_DIDX0_REG, 0);
        h1.write32(TDMA_TX_CIDX0_REG, 0);

        // Stage one 802.3 single-seg Wi-Fi RX frame (buf_id = 5, raw_len = 128, hdr_off = 4).
        // Mark next ind_cmd slot with gen = 7 (!= expected_gen 0) to terminate the batch cleanly.
        let buf_id = 5u16;
        stage_rro_v3_cmd(
            &h1,
            ind_ring_base,
            0,
            0,
            session_tbl_base,
            10,
            0,
            page_phys,
            &[(buf_id, 128, 0, 0, true)],
            true,
            2, // hdr_off = 2 * 2 = 4 B
        );
        h1.write32(ind_ring_base + 8 + 4, 7 << 29);

        let erxd_cfg = ErxdConfig {
            hif_base: HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap(),
            ind_cmd_ring_base: ind_ring_base,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            session_tbl_base,
            txq_base: [txq0_base, txq1_base],
            mseg_base: [0, mseg1_base],
            rx_pkt_buf_base,
        };
        let mut erxd = ErxdState::new();
        erxd.set_tdma_tx_ring_base(tdma_tx_ring_base);
        let addr_elem_bases = [0u32; 128];

        let cmds = erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 8);
        assert_eq!(cmds, 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 1);
        assert_eq!(erxd.stats.ppe_tx_kicks, 1);
        assert_eq!(erxd.stats.ppe_fallback_txq, 0);
        assert_eq!(erxd.stats.single_seg_enqueued, 0);

        // Verify TDMA_TX_RING0 descriptor & CIDX kick using canonical `RX_PKT_DATA_OFF == EAGLE_PKT_HEADROOM (192)`.
        assert_eq!(
            npu_eagle_wifi::hart1_erxd::RX_PKT_DATA_OFF,
            npu_eagle_wifi::EAGLE_PKT_HEADROOM
        );
        let expected_pkt_phys = ((rx_pkt_buf_base
            + (buf_id as u32) * 2048
            + npu_eagle_wifi::hart1_erxd::RX_PKT_DATA_OFF
            + 4)
            & 0x3FFF_FFFF)
            | 0x8000_0000;
        assert_eq!(h1.read32(tdma_tx_ring_base + 16), TDMA_TX_DESC_BUF_OWNER_BIT | ((buf_id as u32) << 14));
        assert_eq!(h1.read32(tdma_tx_ring_base + 8), expected_pkt_phys);
        assert_eq!(h1.read32(tdma_tx_ring_base + 4), 124); // 128 - 4 = 124 B, DDONE cleared
        assert_eq!(h1.read32(tdma_tx_ring_base + 20), 0x7F40_87FF); // desc[5] preserved
        assert_eq!(h1.read32(TDMA_TX_CIDX0_REG), 1);

        // Simulated PPE HIT: PPE hardware forwards packet directly to wire and returns
        // `buf_id | PPE_WIFI_BUF_FREE` in `PPE_WIFI_BUF_ID` (zero CPU path).
        let avail_before = rx_pool.available(&h3);
        let h3_ppe = PpeFifoHal::new(&h3);
        h3_ppe.push(regs::PPE_WIFI_BUF_FREE | (buf_id as u32), 0);

        let ec3l_cfg = Ec3lConfig {
            hif_base: HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap(),
            txdone_reg_off: 0,
            txdone_desc_base: 0,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: 0,
            rx_pkt_buf_base,
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: npu_eagle_wifi::emlsr::EmlsrTable::new(0, 0),
            token_pool: npu_eagle_wifi::bufid::TxTokenPool::new(0, 0, 0),
            rx_bufid_pool: rx_pool,
            txq_base: [txq0_base, txq1_base],
            mseg_base: [0, mseg1_base],
            tx_stage_base: [0, 0],
        };

        let mut ec3l = Ec3lState::new();
        ec3l.hostadpt_out_ready = true;
        ec3l.out_ring_base = [host_out0_base, 0];
        let drained = ec3l.drain_out_queues(&h3_ppe, &ec3l_cfg);
        assert_eq!(drained, 1);
        // BufID freed directly back to rx_bufid_pool; ZERO Host-Out submissions / ZERO host IRQ!
        assert_eq!(rx_pool.available(&h3), avail_before + 1);
        assert_eq!(ec3l.stats.out_txq_drained, 0);
        assert_eq!(h3.read32(txq0_base + 8), 0);
    }

    #[test]
    fn test_wave8_m1_wifi_rx_ppe_miss_forwards_foe_id_and_crsn_to_host_out() {
        use npu_eagle_wifi::bufid::{MsduPgPool, RxBufIdPool};
        use npu_eagle_wifi::hart1_erxd::{
            ErxdConfig, ErxdState, TDMA_TX_DESC_DDONE_BIT, TDMA_TX_DIDX0_REG,
        };
        use npu_eagle_wifi::hart3_ec3l::{Ec3lConfig, Ec3lState};
        use npu_hal_iface::{regs, HifMmioBase, EAGLE_HIF0_LO};

        let bus = SimBus::new();
        bus.disable_dcache_coherency_for_test();
        let h1 = bus.hal::<1>();
        let h3 = bus.hal::<3>();

        let ind_ring_base = 0x4510_0000;
        let session_tbl_base = 0x4511_0000;
        let rx_pkt_buf_base = 0x8520_0000;
        let txq0_base = 0x4512_0000;
        let txq1_base = 0x4512_8000;
        let tdma_tx_ring_base = 0x4514_0000;
        let host_out0_base = 0x4515_0000;
        let page_phys = 0x8516_0000;
        let rx_pool = RxBufIdPool::new(0x4517_0000, 64);
        rx_pool.init(&h1, 16);
        let pg_pool = MsduPgPool::new(0x4517_4000, 0x8516_0000, 32);
        pg_pool.init(&h1);

        h1.write32(tdma_tx_ring_base + 4, TDMA_TX_DESC_DDONE_BIT);
        h1.write32(tdma_tx_ring_base + 20, 0x7F40_87FF);
        h1.write32(TDMA_TX_DIDX0_REG, 0);

        let buf_id = 7u16;
        stage_rro_v3_cmd(
            &h1,
            ind_ring_base,
            0,
            0,
            session_tbl_base,
            20,
            0,
            page_phys,
            &[(buf_id, 200, 0, 0, true)],
            true,
            0,
        );
        h1.write32(ind_ring_base + 8 + 4, 7 << 29);

        let erxd_cfg = ErxdConfig {
            hif_base: HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap(),
            ind_cmd_ring_base: ind_ring_base,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            session_tbl_base,
            txq_base: [txq0_base, txq1_base],
            mseg_base: [0, 0],
            rx_pkt_buf_base,
        };
        let mut erxd = ErxdState::new();
        erxd.set_tdma_tx_ring_base(tdma_tx_ring_base);
        let addr_elem_bases = [0u32; 128];
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 8), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 1);

        // Simulated PPE MISS: returns `buf_id` (without FREE bit) + `PPE_WIFI_BUF_INFO` with foe_id & crsn.
        let foe_id = 0x1234u32;
        let crsn = 0x15u32; // 5-bit CRSN
        let h3_ppe = PpeFifoHal::new(&h3);
        h3_ppe.push(buf_id as u32, (crsn << 16) | foe_id);

        // Prepare HostAdaptor OUT ring 0 slot 0 (owned by NPU: done = 0, dst_buf at +12).
        h3.write32(regs::hostadpt_rx_dma_idx(0), 0);
        h3.write32(host_out0_base, 0);
        h3.write32(host_out0_base + 4, 0);
        h3.write32(host_out0_base + 12, 0x8530_0000); // host RX buffer DMA addr

        let ec3l_cfg = Ec3lConfig {
            hif_base: HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap(),
            txdone_reg_off: 0,
            txdone_desc_base: 0,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: 0,
            rx_pkt_buf_base,
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: npu_eagle_wifi::emlsr::EmlsrTable::new(0, 0),
            token_pool: npu_eagle_wifi::bufid::TxTokenPool::new(0, 0, 0),
            rx_bufid_pool: rx_pool,
            txq_base: [txq0_base, txq1_base],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };

        let mut ec3l = Ec3lState::new();
        ec3l.hostadpt_out_ready = true;
        ec3l.out_ring_base = [host_out0_base, 0];
        let drained = ec3l.drain_out_queues(&h3_ppe, &ec3l_cfg);
        assert_eq!(drained, 2);
        assert_eq!(ec3l.stats.out_txq_drained, 1);

        // Verify Host-Out descriptor w1 carries exact `foe_id` + `crsn` + `fwd_type = 0` (Wi-Fi RX).
        let w1 = h3.read32(host_out0_base + 4);
        assert_eq!(w1 & 0xFFFF, foe_id);
        assert_eq!((w1 >> 16) & 0x1F, crsn);
        assert_eq!((w1 >> 26) & 0x3F, 0);
    }

    #[test]
    fn test_wave8_m1_wifi_rx_ppe_short_pad_fallbacks_and_mib30_bypass() {
        use npu_eagle_wifi::bufid::{MsduPgPool, RxBufIdPool};
        use npu_eagle_wifi::hart1_erxd::{
            ErxdConfig, ErxdState, MIB30_FLAG_WIFI_RX_PPE_BYPASS, MIB30_V2_MAGIC,
            NPU_MIB_V2_EXT_REG, TDMA_TX_DESC_DDONE_BIT, TDMA_TX_DIDX0_REG,
        };
        use npu_hal_iface::{HifMmioBase, EAGLE_HIF0_LO};

        let bus = SimBus::new();
        bus.disable_dcache_coherency_for_test();
        let h1 = bus.hal::<1>();

        let ind_ring_base = 0x4520_0000;
        let session_tbl_base = 0x4521_0000;
        let rx_pkt_buf_base = 0x8540_0000;
        let txq1_base = 0x4522_8000;
        let mseg1_base = 0x4523_0000;
        let tdma_tx_ring_base = 0x4524_0000;
        let page_phys = 0x8526_0000;
        let rx_pool = RxBufIdPool::new(0x4527_0000, 64);
        rx_pool.init(&h1, 32);
        let pg_pool = MsduPgPool::new(0x4527_4000, 0x8526_0000, 32);
        pg_pool.init(&h1);

        // Pre-init 16 TDMA_TX_RING0 descriptors with DDONE = 1 and desc[5] = 0x7F40_87FF.
        for s in 0..16u32 {
            h1.write32(tdma_tx_ring_base + (s << 5) + 4, TDMA_TX_DESC_DDONE_BIT);
            h1.write32(tdma_tx_ring_base + (s << 5) + 20, 0x7F40_87FF);
        }
        h1.write32(TDMA_TX_DIDX0_REG, 0);

        let erxd_cfg = ErxdConfig {
            hif_base: HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap(),
            ind_cmd_ring_base: ind_ring_base,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            session_tbl_base,
            txq_base: [0, txq1_base],
            mseg_base: [0, mseg1_base],
            rx_pkt_buf_base,
        };
        let mut erxd = ErxdState::new();
        erxd.set_tdma_tx_ring_base(tdma_tx_ring_base);
        let addr_elem_bases = [0u32; 128];

        // 1. Short frame (< 60 B): eth_len = 42, hdr_off = 4 (raw_len = 46).
        // Pre-fill tail bytes [42..60] at `RX_PKT_DATA_OFF (192) + hdr_off` with 0xAA to verify zero-padding.
        let data_off = npu_eagle_wifi::hart1_erxd::RX_PKT_DATA_OFF;
        assert_eq!(data_off, npu_eagle_wifi::EAGLE_PKT_HEADROOM);
        let pkt0_u = ((rx_pkt_buf_base + 1 * 2048) & 0x3FFF_FFFF) | 0x4000_0000;
        for b in 42..60u32 {
            h1.write8(pkt0_u + data_off + 4 + b, 0xAA);
        }
        stage_rro_v3_cmd(&h1, ind_ring_base, 0, 0, session_tbl_base, 0, 0, page_phys, &[(1, 46, 0, 0, true)], true, 2);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 1);
        assert_eq!(h1.read32(tdma_tx_ring_base + 4), 60); // padded to 60 B
        for b in 42..60u32 {
            assert_eq!(h1.read8(pkt0_u + data_off + 4 + b), 0, "short frame tail byte {b} must be zero-padded");
        }

        // 2. Non-802.3 (hdr_trans = false) -> fallback to txq[1].
        stage_rro_v3_cmd(&h1, ind_ring_base, 1, 0, session_tbl_base, 1, 0, page_phys, &[(2, 128, 0, 0, true)], false, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 1);
        assert_eq!(erxd.stats.ppe_fallback_txq, 1);
        assert_eq!(erxd.stats.single_seg_enqueued, 1);

        // 3. Multi-segment (LS0 = 0 then LS0 = 1) -> mseg[1], never PPE.
        stage_rro_v3_cmd(&h1, ind_ring_base, 2, 0, session_tbl_base, 2, 0, page_phys, &[(3, 100, 0, 0, false), (4, 100, 0, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 1);
        assert_eq!(erxd.stats.multi_seg_enqueued, 2);

        // 4. RXD3 error bit 25 -> fallback to txq[1]; RRO v3 data2 has no legacy
        //    RXDMAD `dw2` force/error semantics (reference `eagle_ind_cmd_v3_handle`
        //    never reads data2), so an arbitrary data2 value (0x80) must NOT fall back.
        stage_rro_v3_cmd(&h1, ind_ring_base, 3, 0, session_tbl_base, 3, 0, page_phys, &[(5, 128, 0, 1 << 25, true), (6, 128, 0x80, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 2);
        assert_eq!(erxd.stats.ppe_fallback_txq, 2);

        // 5. `force_to_cpu = true` (local) AND lock-free runtime `set_wifi_force_to_cpu(true)` -> fallback; `false` resumes PPE.
        erxd.set_force_to_cpu(true);
        stage_rro_v3_cmd(&h1, ind_ring_base, 4, 0, session_tbl_base, 4, 0, page_phys, &[(7, 128, 0, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 2);
        assert_eq!(erxd.stats.ppe_fallback_txq, 3);
        erxd.set_force_to_cpu(false);

        npu_eagle_wifi::set_wifi_force_to_cpu(true);
        stage_rro_v3_cmd(&h1, ind_ring_base, 5, 0, session_tbl_base, 5, 0, page_phys, &[(8, 128, 0, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 2);
        assert_eq!(erxd.stats.ppe_fallback_txq, 4);
        npu_eagle_wifi::set_wifi_force_to_cpu(false);

        // 6. Runtime MIB30 bit 2 one-click bypass ON -> fallback; OFF -> resumes PPE!
        h1.write32(NPU_MIB_V2_EXT_REG, (MIB30_V2_MAGIC << 16) | MIB30_FLAG_WIFI_RX_PPE_BYPASS);
        stage_rro_v3_cmd(&h1, ind_ring_base, 6, 0, session_tbl_base, 6, 0, page_phys, &[(9, 128, 0, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 2);
        assert_eq!(erxd.stats.ppe_fallback_txq, 5);

        h1.write32(NPU_MIB_V2_EXT_REG, MIB30_V2_MAGIC << 16);
        stage_rro_v3_cmd(&h1, ind_ring_base, 7, 0, session_tbl_base, 7, 0, page_phys, &[(10, 128, 0, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 3);

        // 7. Exact `free_slots == 10` succeeds, while `free_slots == 9` safely falls back to `txq[1]` (0 drops).
        // `tdma_tx_widx` is now 3 (steps 1, 4(second RXD respected as PPE-eligible), 6-off):
        // set `DIDX = 14` => `free_slots = (14 - 3 - 1) & 0x7FF = 10` (PASS).
        h1.write32(TDMA_TX_DIDX0_REG, 14);
        stage_rro_v3_cmd(&h1, ind_ring_base, 8, 0, session_tbl_base, 8, 0, page_phys, &[(11, 128, 0, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 4);

        // `tdma_tx_widx` is now 4: `DIDX = 14` => `free_slots = (14 - 4 - 1) & 0x7FF = 9` (FALLBACK).
        stage_rro_v3_cmd(&h1, ind_ring_base, 9, 0, session_tbl_base, 9, 0, page_phys, &[(12, 128, 0, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 4);
        assert_eq!(erxd.stats.ppe_fallback_txq, 6);

        // 8. `desc[1]` `DDONE == 0` (HW still owns slot 4) -> safe fallback to `txq[1]` (0 drops).
        h1.write32(TDMA_TX_DIDX0_REG, 0);
        h1.write32(tdma_tx_ring_base + (4 << 5) + 4, 0); // DDONE = 0
        stage_rro_v3_cmd(&h1, ind_ring_base, 10, 0, session_tbl_base, 10, 0, page_phys, &[(13, 128, 0, 0, true)], true, 0);
        assert_eq!(erxd.poll_batch_rro_v3(&h1, &erxd_cfg, &addr_elem_bases, &pg_pool, &rx_pool, 1), 1);
        assert_eq!(erxd.stats.ppe_tx_enqueued, 4);
        assert_eq!(erxd.stats.ppe_fallback_txq, 7);
        assert_eq!(erxd.stats.txq_full_drops, 0);
    }
}
