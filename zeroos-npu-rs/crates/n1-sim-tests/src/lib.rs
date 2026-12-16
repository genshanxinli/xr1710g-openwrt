//! Host software bus simulator (`SimBus` / `SimHal`) and deterministic differential /
//! boundary stress tests for Stage N1 (`npu-hal-iface`, `npu-qos-aqm`, `npu-eagle-wifi`).

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use npu_hal_iface::{
    CacheOps, CycleCounter, DmaRingOps, HartInfo, HwMutexGuard, HwMutexOps, MmioOps, HW_MUTEX_COUNT,
};

const PAGE_SHIFT: u32 = 12;
const PAGE_SIZE: usize = 1 << PAGE_SHIFT;
const PAGE_MASK: u32 = (PAGE_SIZE as u32) - 1;

/// Telemetry counters recorded by `SimBus` for strict MMIO / cache / lock assertions.
#[derive(Clone, Debug, Default)]
pub struct BusStats {
    pub read32_counts: BTreeMap<u32, u32>,
    pub write32_counts: BTreeMap<u32, u32>,
    pub fences: u32,
    pub rmbs: u32,
    pub wmbs: u32,
    pub dcache_inv_lines: Vec<u32>,
    pub mutex_acquires: u32,
    pub mutex_releases: u32,
}

#[derive(Default)]
struct BusInner {
    pages: BTreeMap<u32, [u8; PAGE_SIZE]>,
    mcycle: u32,
    mutex_held: [bool; HW_MUTEX_COUNT as usize],
    stats: BusStats,
}

impl BusInner {
    fn read_byte(&self, addr: u32) -> u8 {
        let page = addr >> PAGE_SHIFT;
        let off = (addr & PAGE_MASK) as usize;
        self.pages.get(&page).map_or(0, |p| p[off])
    }

    fn write_byte(&mut self, addr: u32, val: u8) {
        let page = addr >> PAGE_SHIFT;
        let off = (addr & PAGE_MASK) as usize;
        let buf = self.pages.entry(page).or_insert([0u8; PAGE_SIZE]);
        buf[off] = val;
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

    pub fn stats(&self) -> BusStats {
        self.inner.borrow().stats.clone()
    }

    pub fn reset_stats(&self) {
        self.inner.borrow_mut().stats = BusStats::default();
    }

    pub fn any_mutex_held(&self) -> bool {
        self.inner.borrow().mutex_held.iter().any(|&h| h)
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
}

impl HwMutexGuard for SimMutexGuard {
    fn mutex_id(&self) -> u8 {
        self.id
    }
}

impl Drop for SimMutexGuard {
    fn drop(&mut self) {
        let mut inner = self.bus.inner.borrow_mut();
        let idx = (self.id as usize) % (HW_MUTEX_COUNT as usize);
        inner.mutex_held[idx] = false;
        inner.stats.mutex_releases += 1;
    }
}

impl<const HART_ID: u8> MmioOps for SimHal<HART_ID> {
    fn read32(&self, addr: u32) -> u32 {
        let mut inner = self.bus.inner.borrow_mut();
        *inner.stats.read32_counts.entry(addr).or_insert(0) += 1;
        let b0 = inner.read_byte(addr) as u32;
        let b1 = inner.read_byte(addr.wrapping_add(1)) as u32;
        let b2 = inner.read_byte(addr.wrapping_add(2)) as u32;
        let b3 = inner.read_byte(addr.wrapping_add(3)) as u32;
        b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
    }

    fn write32(&self, addr: u32, val: u32) {
        let mut inner = self.bus.inner.borrow_mut();
        *inner.stats.write32_counts.entry(addr).or_insert(0) += 1;
        inner.write_byte(addr, (val & 0xFF) as u8);
        inner.write_byte(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
        inner.write_byte(addr.wrapping_add(2), ((val >> 16) & 0xFF) as u8);
        inner.write_byte(addr.wrapping_add(3), ((val >> 24) & 0xFF) as u8);
    }

    fn read16(&self, addr: u32) -> u16 {
        let inner = self.bus.inner.borrow();
        let b0 = inner.read_byte(addr) as u16;
        let b1 = inner.read_byte(addr.wrapping_add(1)) as u16;
        b0 | (b1 << 8)
    }

    fn write16(&self, addr: u32, val: u16) {
        let mut inner = self.bus.inner.borrow_mut();
        inner.write_byte(addr, (val & 0xFF) as u8);
        inner.write_byte(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
    }

    fn read8(&self, addr: u32) -> u8 {
        self.bus.inner.borrow().read_byte(addr)
    }

    fn write8(&self, addr: u32, val: u8) {
        self.bus.inner.borrow_mut().write_byte(addr, val);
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
        self.bus.inner.borrow_mut().stats.dcache_inv_lines.push(addr);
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
        let idx = (id as usize) % (HW_MUTEX_COUNT as usize);
        if inner.mutex_held[idx] {
            return None;
        }
        inner.mutex_held[idx] = true;
        inner.stats.mutex_acquires += 1;
        Some(SimMutexGuard {
            bus: self.bus.clone(),
            id,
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
        EAGLE_TXD_WORDS, EAGLE_TXDONE_REPORT_MAX, EAGLE_TX_DESC_CTRL, EAGLE_TX_RING0_SIZE,
        EAGLE_TX_RING1_SIZE, EMLSR_TABLE_BASE, IND_CMD_RING_SIZE, RING_MASK_RX_TXDONE_HW,
        RING_MASK_SET_PCIE_ADDR, RING_MASK_TX_RING_PCIE, TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1,
        TX_JUMBO_COUNT, TX_JUMBO_FIRST, TX_TOKEN_COUNT, TX_TOKEN_HOST_SW, TX_TOKEN_TERM,
        WCID_SLOT_BASE, WCID_SLOT_INVALID,
    };
    use npu_hal_iface::{
        HifMmioBase, EAGLE_HIF0_HI, EAGLE_HIF0_LO, EAGLE_HIF1_HI, EAGLE_HIF1_LO,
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
            txd_pool_base: TXD_HOST_POOL_BASE,
            tdma_rx_desc_base: [TDMA_RX0_DESC_BASE, TDMA_RX1_DESC_BASE],
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            host_staged_base: HOST_STAGED_BASE,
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
            txdone_ids_base: TXDONE_IDS_BASE,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            txd_pool_base: TXD_POOL_BASE,
            sta_q41_base: STA_Q41_BASE,
            buf_state_base: BUF_STATE_BASE,
            emlsr: EmlsrTable::default_hw(),
            token_pool: etxf_cfg.token_pool,
            txq_base: 0,
            mseg_base: 0,
            host_in_base: 0,
            host_out_base: 0,
            host_staged_base: 0,
        };

        let mut etxf = EtxfState::new(7);
        let mut ec3l = Ec3lState::new();
        let mut total_sent = 0u32;
        let mut total_reclaimed = 0u32;

        for batch in 0..80u32 {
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
            hal3.write32(TXDONE_IDS_BASE + ((txdone_slot & 0x1FF) << 2), report_addr);
            let td_desc = TXDONE_DESC_BASE + ((txdone_slot & 0x1FF) << 4);
            hal3.write32(td_desc, 0);
            hal3.write32(td_desc + 4, 1 << 31);

            let rep = ec3l.poll_txdone(&hal3, &ec3l_cfg, 4);
            assert_eq!(rep, 1);
            total_reclaimed = ec3l.stats.tokens_reclaimed;
        }

        assert_eq!(total_sent, 1280);
        assert_eq!(total_reclaimed, 1280);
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
            txq_base: TXQ_BASE,
            mseg_base: MSEG_BASE,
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

        // M7 & C9: Host IN 208 B entry with owner bit 0 + TXD payload, and OUT delivery into host_out.
        let pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 64, TX_JUMBO_STACK_BASE);
        pool.init(&hal3, 64);

        hal3.write32(HOST_IN_BASE, 0);
        hal3.write32(HOST_IN_BASE + 4, 1);
        hal3.write32(HOST_IN_BASE + 8, 1); // flags bit 0 = owner
        hal3.write32(HOST_IN_BASE + 12, PKT_MEM_BASE + 0x2000);
        hal3.write32(HOST_IN_BASE + 16, (7u32 << 20) | (1u32 << 16) | 256);
        hal3.write32(HOST_IN_BASE + 24, 0xDEAD_BEEF); // TXD payload word 0 (+16)

        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            txd_pool_base: TXD_POOL_BASE,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            txq_base: TXQ_BASE,
            mseg_base: MSEG_BASE,
            host_in_base: HOST_IN_BASE,
            host_out_base: HOST_OUT_BASE,
            host_staged_base: HOST_STAGED_BASE,
        };
        let mut ec3l = Ec3lState::new();
        assert_eq!(ec3l.drain_out_queues(&hal3, &ec3l_cfg), 2);
        // C9: Verify 2 entries actually delivered into host_out ring.
        assert_eq!(hal3.read32(HOST_OUT_BASE + 4), 2);
        assert_eq!(hal3.read32(HOST_OUT_BASE + 8), PKT_MEM_BASE);
        assert_eq!(hal3.read32(HOST_OUT_BASE + 12), (128u32 << 16) | 44);
        assert_eq!(hal3.read32(HOST_OUT_BASE + 20), 1); // single-seg owner flag
        assert_eq!(hal3.read32(HOST_OUT_BASE + 36), 3); // multi-seg owner flag

        assert_eq!(ec3l.drain_host_in(&hal3, &ec3l_cfg, 8), 1);
        // Owner bit cleared, TXD payload copied to slot 0 (tok = 0).
        assert_eq!(hal3.read32(HOST_IN_BASE + 8) & 1, 0);
        assert_eq!(hal3.read32(TXD_POOL_BASE), 0xDEAD_BEEF);
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_hart3_txdone_0xfc2_clamp_jumbo_and_passthrough() {
        let bus = SimBus::new();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x3000).unwrap();

        let pool = TxTokenPool::new(TX_TOKEN_POOL_BASE, 128, TX_JUMBO_STACK_BASE);
        pool.init(&hal3, 0);
        pool.init_jumbo(&hal3);
        let jtok = pool.alloc_jumbo(&hal3).unwrap();
        assert!(TxTokenPool::is_jumbo(jtok));
        assert_eq!(pool.jumbo_available(&hal3), TX_JUMBO_COUNT - 1);

        let cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ids_base: TXDONE_IDS_BASE,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            txd_pool_base: TXD_POOL_BASE,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            txq_base: 0,
            mseg_base: 0,
            host_in_base: 0,
            host_out_base: 0,
            host_staged_base: 0,
        };

        // C7: hdr at +0 with oversized len (4096 -> clamped to 1844); metadata word with bit 31
        // at +12 skipped; tokens at +16 and +20 packed in [14:0] and [29:15].
        hal3.write32(TXDONE_BUF_BASE, (TXDONE_HDR_TYPE_24 << 27) | 4096);
        hal3.write32(TXDONE_BUF_BASE + 12, 0x8000_1234); // metadata word skipped
        hal3.write32(
            TXDONE_BUF_BASE + 16,
            (10u32) | ((TX_TOKEN_HOST_SW as u32) << 15),
        );
        hal3.write32(
            TXDONE_BUF_BASE + 20,
            (jtok as u32) | ((TX_TOKEN_TERM as u32) << 15),
        );
        hal3.write32(TXDONE_IDS_BASE, TXDONE_BUF_BASE);
        hal3.write32(TXDONE_DESC_BASE, 0);
        hal3.write32(TXDONE_DESC_BASE + 4, 1 << 31);

        bus.reset_stats();
        let mut ec3l = Ec3lState::new();
        assert_eq!(ec3l.poll_txdone(&hal3, &cfg, 4), 1);
        assert_eq!(ec3l.stats.tokens_reclaimed, 2);
        assert_eq!(ec3l.stats.host_sw_tokens, 1);
        assert_eq!(ec3l.stats.jumbo_tokens, 1);
        // C2: normal ring got only tok 10; jumbo token returned to isolated jumbo stack.
        assert_eq!(pool.available(&hal3), 1);
        assert_eq!(pool.jumbo_available(&hal3), TX_JUMBO_COUNT);
        let expected_lines = (EAGLE_TXDONE_REPORT_MAX + 63) / 64;
        assert_eq!(bus.stats().dcache_inv_lines.len() as u32, expected_lines);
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

        // C1: Full capacity init(16) on cap=16 must issue all 16 unique IDs with zero OOB.
        let rx_pool = RxBufIdPool::new(RX_BUFID_POOL_BASE, 16);
        let sentinel_addr = RX_BUFID_POOL_BASE + RxBufIdPool::ENTRIES_OFF + 16 * 2;
        hal.write32(sentinel_addr, 0xCAFE_BABE);
        rx_pool.init(&hal, 16);
        assert_eq!(hal.read32(sentinel_addr), 0xCAFE_BABE);
        assert_eq!(rx_pool.available(&hal), 16);

        let mut ids = [0u16; 20];
        assert_eq!(rx_pool.alloc_batch(&hal, &mut ids), 16);
        assert_eq!(rx_pool.available(&hal), 0);
        assert_eq!(rx_pool.alloc_batch(&hal, &mut ids[..4]), 0);
        for i in 0..16 {
            assert_eq!(ids[i], i as u16);
        }
        assert_eq!(rx_pool.free_batch(&hal, &ids[..16]), 16);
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
        let j = tx_pool.alloc_jumbo(&hal).unwrap();
        assert!(TxTokenPool::is_jumbo(j));
        assert!(tx_pool.free_jumbo(&hal, j));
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
    fn test_host_staged_applies_emlsr_and_aqm_with_token_reclaim() {
        let bus = SimBus::new();
        let hal = bus.hal::<2>();
        init_wcid_slots_invalid(&hal);
        init_buf_state_invalid(&hal, 128);

        let cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::FrameLimit);
        cfg.token_pool.init(&hal, 16);
        let mut tok = [0u16; 1];
        assert_eq!(cfg.token_pool.alloc_batch(&hal, &mut tok), 1);
        assert_eq!(cfg.token_pool.available(&hal), 15);

        // Pause WCID 7 via eMLSR -> host-staged frame must be paused and its token returned.
        cfg.emlsr.bind_wcid(&hal, 7, 1);
        let slot1 = cfg.emlsr.slot_addr(1);
        hal.write32(
            slot1 + entry_off::HOST_CTL,
            emlsr_flags::ARMED | emlsr_flags::EMLSR | emlsr_flags::EXPECT_PAUSE,
        );

        hal.write32(HOST_STAGED_BASE, 0);
        hal.write32(HOST_STAGED_BASE + 4, 1);
        hal.write32(HOST_STAGED_BASE + 8, PKT_MEM_BASE);
        hal.write32(HOST_STAGED_BASE + 12, 512);
        hal.write32(HOST_STAGED_BASE + 16, tok[0] as u32);
        hal.write32(HOST_STAGED_BASE + 20, 7);

        let mut st = EtxfState::new(1);
        assert_eq!(st.poll_batch(&hal, &cfg, 0, 8), 0);
        assert_eq!(st.stats.emlsr_paused, 1);
        assert_eq!(cfg.token_pool.available(&hal), 16);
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
        hal3.write32(HOST_IN_BASE, 0); // ridx
        hal3.write32(HOST_IN_BASE + 4, 1); // widx
        let entry = HOST_IN_BASE + 8;
        hal3.write32(entry, 1); // flags bit 0 = owner
        hal3.write32(entry + 4, PKT_MEM_BASE + 0x2000);
        hal3.write32(entry + 8, (15u32 << 20) | (1u32 << 16) | 512);
        for w in 0..EAGLE_TXD_WORDS {
            hal3.write32(entry + 16 + (w << 2), 0xA500_0000 | w);
        }
        hal3.write32(entry + 16 + EAGLE_TXD_BYTES, 0xBAD0_0020);

        // Place sentinel at destination +76 (word 19) for tok 0.
        let dst = TXD_HOST_POOL_BASE;
        hal3.write32(dst + EAGLE_TXD_BYTES, 0xCAFE_F00D);

        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0100,
            txdone_desc_base: TXDONE_DESC_BASE,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            txd_pool_base: TXD_HOST_POOL_BASE,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: pool,
            txq_base: 0,
            mseg_base: 0,
            host_in_base: HOST_IN_BASE,
            host_out_base: 0,
            host_staged_base: HOST_STAGED_BASE,
        };
        let mut ec3l = Ec3lState::new();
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
        // Host IN ridx (next index) advanced to 1.
        assert_eq!(hal3.read32(HOST_IN_BASE), 1);

        // End-to-end: Hart2 `drain_host_staged` -> `tx_ring_push_host_txd` preserves the 76 B host
        // TXD into `tx_buf_space_pg[1]` (band 1) and patches only token/buf/len (`npu_wifi_eagle_dp.c:1715-1730`).
        let hal2 = bus.hal::<2>();
        init_wcid_slots_invalid(&hal2);
        init_buf_state_invalid(&hal2, 64);
        let etxf_cfg = make_etxf_cfg(NpuTxMode::FullOffload, StaQMode::Hybrid);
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
        assert_eq!(hal2.read32(ring_txd + 40), PKT_MEM_BASE + 0x2000);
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
            txq_base: TXQ_BASE,
            mseg_base: MSEG_BASE,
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
            txdone_ids_base: TXDONE_IDS_BASE,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            txd_pool_base: TXD_POOL_BASE,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr: EmlsrTable::default_hw(),
            token_pool: etxf_cfg.token_pool,
            txq_base: 0,
            mseg_base: 0,
            host_in_base: 0,
            host_out_base: 0,
            host_staged_base: 0,
        };
        let mut ec3l = Ec3lState::new();
        ec3l.txdone_idx = 511;
        hal3.write32(TXDONE_BUF_BASE, (TXDONE_HDR_TYPE_6 << 27) | 12);
        hal3.write32(TXDONE_IDS_BASE + (511 << 2), TXDONE_BUF_BASE);
        let td511 = TXDONE_DESC_BASE + (511 << 4);
        hal3.write32(td511, 0);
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
}
