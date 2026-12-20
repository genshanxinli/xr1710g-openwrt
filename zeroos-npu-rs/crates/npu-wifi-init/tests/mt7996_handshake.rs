//! Faithful host integration tests for `npu-wifi-init`:
//! - Exact Linux 7.4 `mt7996/npu.c` boot handshake (3-word GETs, `words[3]` INODE_TXRX,
//!   `+8` CIDX writes, 29-bit masked RXDESC & PCIe windows, TX buf/stage clear, 4-Hart configs)
//! - Exhaustive coverage of all 34 `WlanSetCmd` and 11 `WlanGetCmd` commands
//! - Atomic rejection of invalid rings/addresses/parameters (zero state & MMIO pollution)
//! - TX token pool / jumbo stack / ICV table disjointness proof
//! - Runtime controls: stop/resume, `WaitDelSta` (ICV + eMLSR + BA), BA/BAR, APM/AQM, PCIe port types

use std::cell::RefCell;
use std::collections::BTreeMap;

use npu_abi_spec::wifi::{NpuOpType, WlanGetCmd, WlanMboxHeader, WlanSetCmd};
use npu_eagle_wifi::{
    emlsr::WCID_SLOT_INVALID, NpuTxMode, TxTokenElasticPool, EAGLE_TX_RING0_SIZE,
    EAGLE_TX_RING1_SIZE, TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1,
};
use npu_hal_iface::{CacheOps, HwMutexGuard, HwMutexOps, MmioOps};
use npu_mbox_abi::{encode_wifi_v1, DecodedWifiMsg, MboxError, MboxState};
use npu_qos_aqm::{StaQMode, NPU_MIB_AQM};

use npu_wifi_init::{
    eagle_ring_desc_base, RuntimeCounters, WifiMboxController, EAGLE_BUS_ADDR_MASK,
    EAGLE_NPU_SUPPORT_MAP, EAGLE_NPU_VERSION, EAGLE_RING_ALL, EAGLE_RING_IND_CMD0,
    EAGLE_RING_MSDU_PG0, EAGLE_RING_MSDU_PG1, EAGLE_RING_MSDU_PG2, EAGLE_RING_RX0,
    EAGLE_RING_RX2, EAGLE_RING_TXDONE0, EAGLE_RX0_WIN, EAGLE_RX1_WIN, EAGLE_TX_BUF_CLEAR_BYTES,
    EAGLE_TX_BUF_SLOT, EAGLE_TX_TOKEN_SRAM_SLOTS, PCIE0_WIN_BASE, PCIE0_WIN_END,
    PCIE1_WIN_BASE, PCIE1_WIN_END, PCIE2_WIN_BASE, PCIE2_WIN_END, RX_BUFID_SRAM_CAPACITY,
    TDMA_FC_CFG0, TDMA_FC_CFG2,
    TDMA_GLB_CFG, TDMA_RX_CFG, TDMA_RX_RING_DESCS, TDMA_TX_RING0_BASE, TDMA_TX_RING0_CFG,
    TDMA_TX_RING0_IDX, TDMA_WIFI_BUF_CFG,
};
use npu_wifi_init::{EAGLE_TX_RING_ENTRIES, TDMA_TX_RING0_DESCS};

struct MockHal {
    mem: RefCell<BTreeMap<u32, u8>>,
    writes: RefCell<u64>,
}

impl MockHal {
    fn new() -> Self {
        Self {
            mem: RefCell::new(BTreeMap::new()),
            writes: RefCell::new(0),
        }
    }

    fn write_count(&self) -> u64 {
        *self.writes.borrow()
    }
}

impl MmioOps for MockHal {
    fn read32(&self, addr: u32) -> u32 {
        let m = self.mem.borrow();
        let b0 = *m.get(&addr).unwrap_or(&0) as u32;
        let b1 = *m.get(&addr.wrapping_add(1)).unwrap_or(&0) as u32;
        let b2 = *m.get(&addr.wrapping_add(2)).unwrap_or(&0) as u32;
        let b3 = *m.get(&addr.wrapping_add(3)).unwrap_or(&0) as u32;
        b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
    }

    fn write32(&self, addr: u32, val: u32) {
        let mut m = self.mem.borrow_mut();
        m.insert(addr, (val & 0xFF) as u8);
        m.insert(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
        m.insert(addr.wrapping_add(2), ((val >> 16) & 0xFF) as u8);
        m.insert(addr.wrapping_add(3), ((val >> 24) & 0xFF) as u8);
        *self.writes.borrow_mut() += 1;
    }

    fn read16(&self, addr: u32) -> u16 {
        let m = self.mem.borrow();
        let b0 = *m.get(&addr).unwrap_or(&0) as u16;
        let b1 = *m.get(&addr.wrapping_add(1)).unwrap_or(&0) as u16;
        b0 | (b1 << 8)
    }

    fn write16(&self, addr: u32, val: u16) {
        let mut m = self.mem.borrow_mut();
        m.insert(addr, (val & 0xFF) as u8);
        m.insert(addr.wrapping_add(1), ((val >> 8) & 0xFF) as u8);
        *self.writes.borrow_mut() += 1;
    }

    fn read8(&self, addr: u32) -> u8 {
        *self.mem.borrow().get(&addr).unwrap_or(&0)
    }

    fn write8(&self, addr: u32, val: u8) {
        self.mem.borrow_mut().insert(addr, val);
        *self.writes.borrow_mut() += 1;
    }
}

struct MockGuard(u8);
impl HwMutexGuard for MockGuard {
    fn mutex_id(&self) -> u8 {
        self.0
    }
}

impl HwMutexOps for MockHal {
    type Guard<'a> = MockGuard;
    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        Some(MockGuard(id))
    }
}

impl CacheOps for MockHal {
    fn fence_rw(&self) {}
    fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
}

impl npu_hal_iface::CycleCounter for MockHal {
    fn mcycle(&self) -> u32 {
        0
    }
}

fn send_set(
    ctrl: &mut WifiMboxController,
    hal: &MockHal,
    ifindex: u8,
    cmd: WlanSetCmd,
    arg0: u32,
) -> Result<u16, MboxError> {
    send_set2(ctrl, hal, ifindex, cmd, arg0, 0)
}

fn send_set2(
    ctrl: &mut WifiMboxController,
    hal: &MockHal,
    ifindex: u8,
    cmd: WlanSetCmd,
    arg0: u32,
    arg1: u32,
) -> Result<u16, MboxError> {
    let mut words = encode_wifi_v1(DecodedWifiMsg::SetWait {
        ifindex,
        cmd,
        arg0,
        arg1,
    });
    ctrl.dispatch(hal, &mut words)
}

/// Real Linux 12-byte (3-word) single-u32 GET request (`airoha_npu.c:1422`).
fn send_get3(
    ctrl: &mut WifiMboxController,
    hal: &MockHal,
    ifindex: u8,
    cmd: WlanGetCmd,
    arg0: u32,
) -> Result<(u16, [u32; 3]), MboxError> {
    let h = WlanMboxHeader::new(ifindex, NpuOpType::Get, cmd as u32);
    let mut words = [h.if_and_type, h.func_id, arg0];
    let rc = ctrl.dispatch(hal, &mut words)?;
    Ok((rc, words))
}

fn send_get4(
    ctrl: &mut WifiMboxController,
    hal: &MockHal,
    ifindex: u8,
    cmd: WlanGetCmd,
    arg0: u32,
) -> Result<(u16, [u32; 4]), MboxError> {
    let mut words = encode_wifi_v1(DecodedWifiMsg::GetWait {
        ifindex,
        cmd,
        arg0,
        arg1: 0,
    });
    let rc = ctrl.dispatch(hal, &mut words)?;
    Ok((rc, words))
}

#[test]
fn test_mt7996_linux74_boot_handshake_and_hart_configs() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    assert_eq!(ctrl.state(), MboxState::Reset);

    // Plant sentinel in ICV error table word 0 to prove TX token + jumbo pool init never overflows.
    hal.write32(ctrl.ctx.sram.icv_err_table, 0xA5A5_5A5A);

    // 1. WaitNpuVersion via real 3-word GET
    let (_, w3) = send_get3(&mut ctrl, &hal, 0, WlanGetCmd::WaitNpuVersion, 0).unwrap();
    assert_eq!(w3[2], EAGLE_NPU_VERSION);

    // 2. WaitPciePortType (0 = PCIE0 [rx0, rx1_end])
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 0), Ok(1));
    assert_eq!(ctrl.state(), MboxState::Configuring);

    // 3. mt7996_npu_txrx_offload_init
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 1024), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX2, WlanSetCmd::WaitDesc, 1024), Ok(1));

    for (ring, cnt, reg) in [
        (EAGLE_RING_MSDU_PG0, 256u32, 0x200D_4600u32),
        (EAGLE_RING_MSDU_PG1, 512, 0x200D_4610),
        (EAGLE_RING_MSDU_PG2, 1024, 0x200D_4620),
        (EAGLE_RING_IND_CMD0, 1536, 0x200D_4700),
    ] {
        assert_eq!(send_set(&mut ctrl, &hal, ring, WlanSetCmd::WaitPcieAddr, reg), Ok(1));
        assert_eq!(send_set(&mut ctrl, &hal, ring, WlanSetCmd::WaitDesc, cnt), Ok(1));
    }

    // TX rings: ring 3 = MT_RRO_ACK_SN_CTRL (0x200D_4710), ring 0 = TX0, ring 2 = TX1
    // Ring 0/2 also publish AN7581 PCIe inbound window (29-bit masked).
    assert_eq!(send_set(&mut ctrl, &hal, 3, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4710), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4320), Ok(1));

    let rx0_bus = ctrl.ctx.sram.pcie_desc_base & EAGLE_BUS_ADDR_MASK;
    assert_eq!(hal.read32(PCIE0_WIN_BASE), rx0_bus);
    assert_eq!(hal.read32(PCIE0_WIN_END), rx0_bus + EAGLE_RX0_WIN + EAGLE_RX1_WIN);

    // 4. WaitTokenIdSize
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 0x2000), Ok(1));

    // 5. mt7996_npu_rxd_init & txd_init: verify EXACT 29-bit masked GET_WAIT_RXDESC_BASE addresses!
    let base = ctrl.ctx.sram.pcie_desc_base;
    let expected_rxdesc: &[(u8, u32)] = &[
        (0, eagle_ring_desc_base(base, 1) & EAGLE_BUS_ADDR_MASK),
        (2, eagle_ring_desc_base(base, 2) & EAGLE_BUS_ADDR_MASK),
        (5, eagle_ring_desc_base(base, 3) & EAGLE_BUS_ADDR_MASK),
        (7, eagle_ring_desc_base(base, 4) & EAGLE_BUS_ADDR_MASK),
        (8, eagle_ring_desc_base(base, 6) & EAGLE_BUS_ADDR_MASK),
        (10, eagle_ring_desc_base(base, 7) & EAGLE_BUS_ADDR_MASK),
        (11, eagle_ring_desc_base(base, 8) & EAGLE_BUS_ADDR_MASK),
        (12, eagle_ring_desc_base(base, 9) & EAGLE_BUS_ADDR_MASK),
    ];
    for &(ring, exp) in expected_rxdesc {
        let (_, gw) = send_get3(&mut ctrl, &hal, ring, WlanGetCmd::WaitRxdescBase, 0).unwrap();
        assert_eq!(gw[2], exp, "ring {ring} GET_WAIT_RXDESC_BASE mismatch");
    }

    // WaitTxBufSpaceHwBase: ring 0/2 = TXD space (not cleared), ring 5/7 = band buf (512/1024x144B cleared),
    // ring 10/12 = staging ring (SRAM tx_stage_base[0/1] initialized with 512x16B DRAM phys ptrs).
    let txd_space0 = 0x4500_0000u32;
    let band0_buf = 0x4520_0000u32;
    let stage0_buf = 0x4540_0000u32;
    hal.write32(txd_space0, 0x1111_2222);
    hal.write32(band0_buf, 0xDEAD_BEEF);
    hal.write32(band0_buf + 511 * EAGLE_TX_BUF_SLOT + EAGLE_TX_BUF_CLEAR_BYTES - 4, 0xCAFE_BABE);

    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufSpaceHwBase, txd_space0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitTxBufSpaceHwBase, band0_buf), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 10, WlanSetCmd::WaitTxBufSpaceHwBase, stage0_buf), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4560_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4580_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 12, WlanSetCmd::WaitTxBufSpaceHwBase, 0x45A0_0000), Ok(1));

    // Verify ring 0 untouched, ring 5 first+last slot cleared, ring 10 SRAM stage ring populated.
    assert_eq!(hal.read32(txd_space0), 0x1111_2222);
    assert_eq!(hal.read32(band0_buf), 0);
    assert_eq!(hal.read32(band0_buf + 511 * EAGLE_TX_BUF_SLOT + EAGLE_TX_BUF_CLEAR_BYTES - 4), 0);
    assert_eq!(hal.read32(ctrl.ctx.sram.tx_stage_base[0]), 0x8540_0000);
    assert_eq!(hal.read32(ctrl.ctx.sram.tx_stage_base[0] + 16), 0x8540_0100);
    assert_eq!(hal.read32(ctrl.ctx.sram.tx_stage_base[1]), 0x85A0_0000);

    // 6. mt7996_npu_rx_event_init
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitRxRingForTxdoneHwBase, 0x4600_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_TXDONE0, WlanSetCmd::WaitDesc, 512), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_TXDONE0, WlanSetCmd::WaitPcieAddr, 0x200D_4800), Ok(1));

    // Packet buffers + exact Linux `WaitInodeTxrxRegAddr` words[3] ABI
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPktBufAddr, 0x4700_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxPktBufAddr, 0x4800_0000), Ok(1));
    // Re-run TXDONE desc init with pkt_buf_base set to verify u16[512] shadow table population
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_TXDONE0, WlanSetCmd::WaitDesc, 512), Ok(1));
    assert_eq!(hal.read16(ctrl.ctx.sram.txdone_ids_base), 0);
    assert_eq!(hal.read16(ctrl.ctx.sram.txdone_ids_base + 2), 1);
    // id=0: words[2]=index(0), words[3]=addr_elem_phys
    assert_eq!(send_set2(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x4900_0000), Ok(1));
    // id=1: words[2]=0, words[3]=session_tbl_phys
    assert_eq!(send_set2(&mut ctrl, &hal, 1, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x4910_0000), Ok(1));
    // id=3: words[2]=particular_session_id(1024), words[3]=0
    assert_eq!(send_set2(&mut ctrl, &hal, 3, WlanSetCmd::WaitInodeTxrxRegAddr, 1024, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 8, WlanSetCmd::WaitInodeTxrxRegAddr, 0x4A00_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 9, WlanSetCmd::WaitInodeTxrxRegAddr, 0x4B00_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 10, WlanSetCmd::WaitInodeTxrxRegAddr, 0x4B10_0000), Ok(1));

    // 7. mt7996_npu_set_pcie_addr (rings 0, 2 -> immediate +8 CIDX writes)
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitPcieAddr, 0x200D_4500), Ok(1));
    assert_eq!(hal.read32(0x200D_4508), 0x05FF);
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX2, WlanSetCmd::WaitPcieAddr, 0x200D_4520), Ok(1));
    assert_eq!(hal.read32(0x200D_4528), 0x03FF);

    // 8. mt7996_npu_tx_done_init: ring 15 sentinel (+8 CIDX batch) -> id=2 (arg0=0!) -> id=7
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_ALL, WlanSetCmd::WaitPcieAddr, 0), Ok(1));
    assert_eq!(hal.read32(0x200D_4608), 0x00FF);
    assert_eq!(hal.read32(0x200D_4618), 0x01FF);
    assert_eq!(hal.read32(0x200D_4628), 0x03FF);
    assert_eq!(hal.read32(0x200D_4708), 0x05FF);
    assert_eq!(hal.read32(0x200D_4808), 0x01FF);

    // Verify elastic TX token pool magic + tail (last 6 H3_CENTRAL entries) and ICV word 0 BEFORE sub_id=2!
    assert_eq!(hal.read32(ctrl.ctx.sram.icv_err_table), 0xA5A5_5A5A);
    assert!(ctrl.ctx.tx_token_elastic.is_elastic(&hal));
    let central_base = ctrl.ctx.sram.tx_token_pool_base + TxTokenElasticPool::H3_CENTRAL_DATA_OFF;
    for i in (npu_eagle_wifi::TX_CENTRAL_SLOTS - 6)..npu_eagle_wifi::TX_CENTRAL_SLOTS {
        assert_eq!(hal.read16(central_base + (i << 1)), (1024 + i) as u16);
    }

    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    // ClankerNPU/npu_wifi_eagle.c:348-349: sub_id=2 zeroes icv_err_table (4104 B = 1026 words).
    assert_eq!(hal.read32(ctrl.ctx.sram.icv_err_table), 0);
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert!(ctrl.ctx.pools_initialized);
    assert!(ctrl.ctx.init_done);

    // Linux 7.4 finishes here WITHOUT WaitNpuInitDone; verify all 4 Hart configs build accurately!
    let cfgs = ctrl.ctx.build_all_hart_configs().expect("all 4 hart configs must build");
    assert_eq!(cfgs.erxd.ind_cmd_kick_off, 0x000D_4708); // ind_base + 8!
    assert_eq!(cfgs.erxd.ack_sn_off, 0x000D_4710); // from WaitTxRingPcieAddr ring 3!
    assert_eq!(cfgs.erxd.session_tbl_base, 0x4910_0000); // from INODE_TXRX id 1 words[3]!
    assert_eq!(cfgs.etxf.txd_space, [txd_space0, 0x4560_0000]); // from WaitTxBufSpaceHwBase ring 0/2!
    assert_eq!(cfgs.ec3l.txdone_ids_base, ctrl.ctx.sram.txdone_ids_base);
    assert_eq!(cfgs.ec3l.txdone_desc_base, 0x4600_0000);
    assert_eq!(cfgs.erfl.rx_buf_base, 0x8700_00C0);
    assert_eq!(cfgs.erfl.rx_ring_mask, [1023, 1023]);
    // Verify sub_id == 7 did NOT clobber tx_stage_base[0]
    assert_eq!(hal.read32(ctrl.ctx.sram.tx_stage_base[0]), 0x8540_0000);

    // Verify IND_CMD0 sentinel (gen=7) and TX ring 5 armed word1=0x8000_0000
    assert_eq!(hal.read32(eagle_ring_desc_base(base, 6) + 4), 0xE000_0000);
    assert_eq!(hal.read32(eagle_ring_desc_base(base, 3) + 4), 0x8000_0000);

    // Verify hardware pools are live (lock-free ring usable capacity = capacity - 1)
    assert_eq!(cfgs.erfl.rx_bufid_pool.available(&hal), RX_BUFID_SRAM_CAPACITY - 1 - 512);
    let elastic = TxTokenElasticPool::from_legacy(cfgs.etxf.token_pool);
    assert_eq!(elastic.available_total(&hal), EAGLE_TX_TOKEN_SRAM_SLOTS);
    assert_eq!(cfgs.etxf.token_pool.jumbo_available(&hal), 0);
    assert_eq!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 8192),
        Err(MboxError::BadHifAddr(8192))
    );
    assert_eq!(elastic.available_total(&hal), EAGLE_TX_TOKEN_SRAM_SLOTS);
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeStopAction, 1), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 8192), Ok(1));
    assert_eq!(elastic.available_total(&hal), 8192);
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeStopAction, 0), Ok(1));
    let mut cursor = 0u32;
    assert_eq!(cfgs.erfl.msdu_pg_pool.alloc_one(&hal, &mut cursor), Some(0));

    // Verify WaitDramBaNodeAddr populates msdu_pg_pages_base (DMA phys) and WaitDesc populates real descriptors
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitDramBaNodeAddr, 0x90C0_7000), Ok(1));
    assert_eq!(ctrl.ctx.msdu_pg_pages_base, 0x90C0_7000);
    assert_eq!(ctrl.ctx.msdu_pg_pool.pages_base, 0x90C0_7000);
    assert_eq!(
        send_set(&mut ctrl, &hal, EAGLE_RING_MSDU_PG0, WlanSetCmd::WaitDesc, 4),
        Err(MboxError::BadRing(EAGLE_RING_MSDU_PG0 as u32))
    );
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeStopAction, 1), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_MSDU_PG0, WlanSetCmd::WaitDesc, 4), Ok(1));
    assert_eq!(hal.read32(eagle_ring_desc_base(base, 7) + 4), 0x0080_0100);
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 4), Ok(1));
    assert_eq!(hal.read32(eagle_ring_desc_base(base, 1) + 4), 0x0700_0100);
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeStopAction, 0), Ok(1));
}

#[test]
fn test_exhaustive_all_34_set_and_11_get_commands() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    ctrl.ctx.set_runtime_counters(RuntimeCounters {
        rx_pkts: [100, 200, 300],
        tx_pkts: [400, 500, 600],
        drop_pkts: [1, 2, 3],
        last_rate: [11, 22, 33],
        dbg_word: [0xA1, 0xB2, 0xC3],
        wcid_dbg_word: 0x55AA,
    });

    // Execute every single one of the 34 SET commands (0..=33)
    let set_seq: &[(u8, WlanSetCmd, u32, u32)] = &[
        (EAGLE_RING_RX0, WlanSetCmd::WaitPcieAddr, 0x200D_4500, 0),
        (EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 1024, 0),
        (0, WlanSetCmd::WaitTranToCpu, 1, 0),
        (0, WlanSetCmd::WaitBaWinSize, (100 << 20) | (64 << 11) | (5 << 3) | 2, 0),
        (0, WlanSetCmd::WaitDriverModel, 2, 0),
        (0, WlanSetCmd::WaitDelSta, 5, 0),
        (0, WlanSetCmd::WaitDramBaNodeAddr, 0x4100_0000, 0),
        (0, WlanSetCmd::WaitPktBufAddr, 0x4200_0000, 0),
        (0, WlanSetCmd::WaitIsTestNoba, 0, 0),
        (0, WlanSetCmd::WaitFlushoneTimeout, 50, 0),
        (0, WlanSetCmd::WaitFlushallTimeout, 200, 0),
        (0, WlanSetCmd::WaitIsForceToCpu, 0, 0),
        (0, WlanSetCmd::WaitPcieState, 1, 0),
        (0, WlanSetCmd::WaitPciePortType, 1, 0),
        (0, WlanSetCmd::WaitErrorRetryTimes, 3, 0),
        (0, WlanSetCmd::WaitBarInfo, (250 << 11) | (6 << 3) | 1, 0),
        (0, WlanSetCmd::WaitFastFlag, 1, 0),
        (0, WlanSetCmd::WaitNpuBand0Oncpu, 0, 0),
        (0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310, 0),
        (0, WlanSetCmd::WaitTxDescHwBase, 0x4300_0000, 0),
        (0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000, 0),
        (0, WlanSetCmd::WaitRxRingForTxdoneHwBase, 0x4500_0000, 0),
        (0, WlanSetCmd::WaitTxPktBufAddr, 0x4600_0000, 0),
        (0, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x4700_0000),
        (0, WlanSetCmd::WaitInodeDebugFlag, 0x12, 0),
        (0, WlanSetCmd::WaitInodeHwCfgInfo, 0x8000_0007, 0),
        (0, WlanSetCmd::WaitInodeStopAction, 0, 0),
        (0, WlanSetCmd::WaitInodePcieSwap, 1, 0),
        (0, WlanSetCmd::WaitHwnatInit, 1, 0),
        (0, WlanSetCmd::WaitArhtChipInfo, 0x7996, 0),
        (0, WlanSetCmd::WaitTxBufCheckAddr, 0x4800_0000, 0),
        (0, WlanSetCmd::WaitTokenIdSize, 0x2000, 0),
        (0, WlanSetCmd::WaitNpuInitDone, 1, 0),
    ];
    for &(ifidx, cmd, arg0, arg1) in set_seq {
        assert_eq!(send_set2(&mut ctrl, &hal, ifidx, cmd, arg0, arg1), Ok(1), "SET {cmd:?}");
        assert!(ctrl.dispatcher.set_count(cmd) >= 1);
    }

    // 34th SET command: WaitRatelimitCtrl with stock 5-word layout [hdr, func, band, bssid, ctrl]
    let h = WlanMboxHeader::new(0, NpuOpType::Set, WlanSetCmd::WaitRatelimitCtrl as u32);
    let mut rl_words = [h.if_and_type, h.func_id, 1, 2, 0x00FF_0010];
    assert_eq!(ctrl.dispatch(&hal, &mut rl_words), Ok(1));
    assert!(ctrl.dispatcher.set_count(WlanSetCmd::WaitRatelimitCtrl) >= 1);
    assert_eq!(ctrl.ctx.apm.get_ratelimit(1, 2).unwrap().ctrl, 0x00FF_0010);
    assert_eq!(ctrl.state(), MboxState::Ready);

    // Execute every single one of the 11 GET commands (0..=10)
    let get_cmds: &[(u8, WlanGetCmd, u32)] = &[
        (0, WlanGetCmd::WaitNpuInfo, 0),
        (1, WlanGetCmd::WaitLastRate, 0),
        (2, WlanGetCmd::WaitCounter, 0),
        (0, WlanGetCmd::WaitDbgCounter, 0),
        (0, WlanGetCmd::WaitRxdescBase, 0),
        (0, WlanGetCmd::WaitWcidDbgCounter, 7),
        (0, WlanGetCmd::WaitDmaAddr, 0),
        (0, WlanGetCmd::WaitRingSize, 0),
        (0, WlanGetCmd::WaitNpuSupportMap, 0),
        (0, WlanGetCmd::WaitMdcLockAddress, 0),
        (0, WlanGetCmd::WaitNpuVersion, 0),
    ];
    assert_eq!(get_cmds.len(), 11);
    for &(ifidx, cmd, arg0) in get_cmds {
        let (rc, w) = send_get4(&mut ctrl, &hal, ifidx, cmd, arg0).unwrap();
        assert_eq!(rc, 1, "GET {cmd:?}");
        assert!(ctrl.dispatcher.get_count(cmd) >= 1);
        if cmd == WlanGetCmd::WaitNpuSupportMap {
            assert_eq!(w[2], EAGLE_NPU_SUPPORT_MAP);
        } else if cmd == WlanGetCmd::WaitCounter {
            assert_eq!(w[2], 300);
            assert_eq!(w[3], 600);
        } else if cmd == WlanGetCmd::WaitLastRate {
            assert_eq!(w[2], 22);
        }
    }
}

#[test]
fn test_atomic_rejection_no_state_or_mmio_pollution() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    let w_before = hal.write_count();

    // Invalid ring indices across all 6 EagleGateOp masks
    assert!(matches!(send_set(&mut ctrl, &hal, 3, WlanSetCmd::WaitPcieAddr, 0x200D_4500), Err(MboxError::BadRing(3))));
    assert!(matches!(send_set(&mut ctrl, &hal, 4, WlanSetCmd::WaitDesc, 512), Err(MboxError::BadRing(4))));
    assert!(matches!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitRxdescBase, 0), Err(MboxError::BadRing(3))));
    assert!(matches!(send_set(&mut ctrl, &hal, 4, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4300), Err(MboxError::BadRing(4))));
    assert!(matches!(send_set(&mut ctrl, &hal, 3, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000), Err(MboxError::BadRing(3))));
    assert!(matches!(send_set(&mut ctrl, &hal, 1, WlanSetCmd::WaitRxRingForTxdoneHwBase, 0x4600_0000), Err(MboxError::BadRing(1))));

    // Invalid HIF addresses
    for bad_hif in [0u32, 0x1FFF_FFFC, 0x2400_0000, 0x2000_0001, 0x2C00_0000] {
        assert!(matches!(
            send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitPcieAddr, bad_hif),
            Err(MboxError::BadHifAddr(_))
        ));
    }

    // Invalid DMA addresses
    for bad_dma in [0u32, 0xC000_0000, 0x4000_0001, 0xFFFF_FFFC] {
        assert!(matches!(
            send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPktBufAddr, bad_dma),
            Err(MboxError::BadHifAddr(_))
        ));
        assert!(matches!(
            send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitTxBufSpaceHwBase, bad_dma),
            Err(MboxError::BadHifAddr(_))
        ));
        assert!(matches!(
            send_set2(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeTxrxRegAddr, 0, bad_dma),
            Err(MboxError::BadHifAddr(_))
        ));
    }

    // Premature Ring 15 publish (missing rx0/rx2/ind/txdone)
    assert!(matches!(
        send_set(&mut ctrl, &hal, EAGLE_RING_ALL, WlanSetCmd::WaitPcieAddr, 0),
        Err(MboxError::BadHifAddr(_))
    ));

    // Invalid TokenIdSize, ArhtChipInfo, RRO 3.1 case 5, WaitDesc overflow, WaitDelSta bad tid, short RatelimitCtrl
    assert!(matches!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 0x100), Err(MboxError::BadHifAddr(_))));
    assert!(matches!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 0x8000), Err(MboxError::BadHifAddr(_))));
    assert!(matches!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitArhtChipInfo, 0), Err(MboxError::BadHifAddr(0))));
    assert!(matches!(send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitInodeTxrxRegAddr, 0x4100_0000), Err(MboxError::BadRing(5))));
    assert!(matches!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 9999), Err(MboxError::BadHifAddr(9999))));
    assert!(matches!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitDelSta, (9 << 11) | 5), Err(MboxError::BadHifAddr(_))));
    assert!(matches!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitRatelimitCtrl, 0), Err(MboxError::TooShort)));

    // Zero MMIO writes and zero state pollution!
    assert_eq!(hal.write_count(), w_before);
    assert_eq!(ctrl.ctx.pcie_rx_reg, [0; 3]);
    assert_eq!(ctrl.ctx.rx_pkt_buf_base, 0);
    assert!(!ctrl.ctx.pcie_window_published);
    assert_eq!(ctrl.ctx.tx_buf_space_hw_base[5], 0);
}

#[test]
fn test_runtime_controls_stop_del_sta_ba_emlsr_apm_and_pcie_port_types() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();

    // Setup eMLSR + ICV + BA entry for WCID 42, TID 3
    let wcid = 42u16;
    assert!(ctrl.ctx.update_emlsr_slot(&hal, wcid, 4, 0x0001_0001, 0x1122, 0x3344, 0x5566));
    assert_eq!(ctrl.ctx.emlsr.lookup_slot(&hal, wcid), 4);
    let icv_addr = ctrl.ctx.sram.icv_err_table + ((wcid as u32) << 2);
    hal.write32(icv_addr, 77);

    let ba_packed = (128u32 << 20) | (64 << 11) | ((wcid as u32) << 3) | 3;
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitBaWinSize, ba_packed), Ok(1));
    assert_eq!(ctrl.ctx.ba_table.get(wcid, 3).unwrap().win_size, 64);

    let bar_packed = (300u32 << 11) | ((wcid as u32) << 3) | 3;
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitBarInfo, bar_packed), Ok(1));
    assert_eq!(ctrl.ctx.ba_table.get(wcid, 3).unwrap().ssn, 300);

    // WaitWcidDbgCounter via 3-word GET reads real ICV word before deletion
    let (_, w) = send_get3(&mut ctrl, &hal, 0, WlanGetCmd::WaitWcidDbgCounter, wcid as u32).unwrap();
    assert_eq!(w[2], 77);

    // WaitDelSta clears ICV word, disarms eMLSR, and clears BA entry (also allows wcid == 0)
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitDelSta, (3 << 11) | (wcid as u32)), Ok(1));
    assert_eq!(hal.read32(icv_addr), 0);
    assert_eq!(ctrl.ctx.emlsr.lookup_slot(&hal, wcid), WCID_SLOT_INVALID);
    assert!(ctrl.ctx.ba_table.get(wcid, 3).is_none());
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitDelSta, 0), Ok(1));

    // APM / AQM + TxMode
    ctrl.ctx.set_tx_mode(NpuTxMode::RxOnly);
    ctrl.ctx.update_apm_aqm(&hal, 0x0000_000F, StaQMode::DelayLimit, true);
    assert_eq!(hal.read32(NPU_MIB_AQM), 0x0000_000F);
    assert_eq!(ctrl.ctx.apm.aqm_mode, StaQMode::DelayLimit);

    // Stop / L1 SER handshake (`mt7996_npu_hw_stop`: sub_id=4 -> poll WaitNpuInfo(3)==0 -> sub_id=6)
    // followed by `__mt7996_npu_hw_init` reactivation (`sub_id=2` + `sub_id=7`).
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(hal.read32(TDMA_FC_CFG2), 3);
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 1);
    // While datapath_busy_mask != 0, WaitNpuInfo(3) must still report 1 even after sub_id=4.
    ctrl.ctx.datapath_busy_mask = 0x03;
    assert_eq!(send_set(&mut ctrl, &hal, 4, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(hal.read32(TDMA_FC_CFG2), 0, "sub_id=4 must disable TDMA flow control");
    assert_eq!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 1);
    ctrl.ctx.datapath_busy_mask = 0;
    assert_eq!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 0);
    // sub_id=6 is called at the end of mt7996_npu_hw_stop BEFORE MT7996 chip reset:
    // it must reset pools & counters while KEEPING hw_stopped=true and init_done=false!
    ctrl.ctx.counters.rx_pkts[0] = 999;
    assert_eq!(send_set(&mut ctrl, &hal, 6, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert!(ctrl.ctx.hw_stopped, "sub_id=6 must keep hw_stopped=true during L1 SER");
    assert!(!ctrl.ctx.init_done, "sub_id=6 must keep init_done=false during L1 SER");
    assert_eq!(ctrl.ctx.counters.rx_pkts[0], 0, "sub_id=6 must reset counters");
    assert_eq!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 0);
    // Reactivate via sub_id=2 + sub_id=7 (matches __mt7996_npu_hw_init)
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(hal.read32(TDMA_FC_CFG2), 3);
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 1);

    // Dynamic RRO table updates increment rro_tbl_gen
    let gen_before = ctrl.ctx.rro_tbl_gen;
    assert_eq!(send_set2(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x8420_0000), Ok(1));
    assert_eq!(send_set2(&mut ctrl, &hal, 1, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x8422_0000), Ok(1));
    assert_eq!(ctrl.ctx.rro_tbl_gen, gen_before + 2);

    // WaitDelSta resets StaQEngine inflight counter for the removed WCID
    npu_qos_aqm::StaQEngine::record_sent(&hal, ctrl.ctx.sram.sta_q41_base, ctrl.ctx.sram.tx_buf_state_base, 17, 5);
    assert_eq!(npu_qos_aqm::StaQEngine::inflight(&hal, ctrl.ctx.sram.sta_q41_base, 17), 1);
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitDelSta, 17), Ok(1));
    assert_eq!(npu_qos_aqm::StaQEngine::inflight(&hal, ctrl.ctx.sram.sta_q41_base, 17), 0);

    // Verify all 4 AN7581 PCIe port types publish exact 29-bit masked window registers!
    let rx0 = ctrl.ctx.sram.pcie_desc_base & EAGLE_BUS_ADDR_MASK;
    let rx1 = rx0 + EAGLE_RX0_WIN;
    let rx1_end = rx1 + EAGLE_RX1_WIN;

    // port 0: PCIE0 = [rx0, rx1_end]
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310), Ok(1));
    assert_eq!((hal.read32(PCIE0_WIN_BASE), hal.read32(PCIE0_WIN_END)), (rx0, rx1_end));

    // port 1: PCIE1 = [rx0, rx1_end]
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 1), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310), Ok(1));
    assert_eq!((hal.read32(PCIE1_WIN_BASE), hal.read32(PCIE1_WIN_END)), (rx0, rx1_end));

    // port 2: PCIE0 = [rx0, rx1], PCIE2 = [rx1, rx1_end]
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 2), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310), Ok(1));
    assert_eq!((hal.read32(PCIE0_WIN_BASE), hal.read32(PCIE0_WIN_END)), (rx0, rx1));
    assert_eq!((hal.read32(PCIE2_WIN_BASE), hal.read32(PCIE2_WIN_END)), (rx1, rx1_end));

    // port 3: PCIE1 = [rx0, rx1], PCIE0 = [rx1, rx1_end]
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 3), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310), Ok(1));
    assert_eq!((hal.read32(PCIE1_WIN_BASE), hal.read32(PCIE1_WIN_END)), (rx0, rx1));
    assert_eq!((hal.read32(PCIE0_WIN_BASE), hal.read32(PCIE0_WIN_END)), (rx1, rx1_end));
}

#[test]
fn test_linux74_tdma_rx_auto_init_and_l1_ser_token_preservation() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();

    // Realistic Linux 7.4 handshake WITHOUT synthetic sub_id=9/10.
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 1024), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX2, WlanSetCmd::WaitDesc, 1024), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_IND_CMD0, WlanSetCmd::WaitPcieAddr, 0x200D_4700), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_IND_CMD0, WlanSetCmd::WaitDesc, 1536), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 3, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4710), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4320), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 8192), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4560_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitRxRingForTxdoneHwBase, 0x4600_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_TXDONE0, WlanSetCmd::WaitDesc, 512), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_TXDONE0, WlanSetCmd::WaitPcieAddr, 0x200D_4800), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPktBufAddr, 0x4700_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxPktBufAddr, 0x8CC0_0000), Ok(1));
    assert_eq!(send_set2(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x4900_0000), Ok(1));
    assert_eq!(send_set2(&mut ctrl, &hal, 1, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x4910_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitPcieAddr, 0x200D_4500), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX2, WlanSetCmd::WaitPcieAddr, 0x200D_4520), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_ALL, WlanSetCmd::WaitPcieAddr, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));

    let sram = ctrl.ctx.sram;
    assert!(ctrl.ctx.tdma_rx_initialized);
    assert_eq!(ctrl.ctx.tdma_rx_gen, 1);
    assert_eq!(hal.read32(TDMA_TX_RING0_BASE), sram.tdma_tx_ring_base & EAGLE_BUS_ADDR_MASK);
    assert_eq!(hal.read32(TDMA_TX_RING0_CFG), 0x800);
    assert_eq!(hal.read32(TDMA_FC_CFG2), 3);
    assert_eq!(hal.read32(TDMA_FC_CFG0), 0xC004_C004);
    assert_eq!(hal.read32(TDMA_GLB_CFG) & 0x75, 0x75);
    assert_ne!(hal.read32(TDMA_RX_CFG) & 0x8000_0000, 0);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR0), sram.tdma_rx_ring_base & EAGLE_BUS_ADDR_MASK);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR1), (sram.tdma_rx_ring_base + 0x8000) & EAGLE_BUS_ADDR_MASK);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR0 + 4) & 0x1FFF, TDMA_RX_RING_DESCS);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR0 + 8), TDMA_RX_RING_DESCS - 1);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR1 + 4) & 0x1FFF, TDMA_RX_RING_DESCS);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR1 + 8), TDMA_RX_RING_DESCS - 1);

    let cfgs = ctrl.ctx.build_all_hart_configs().expect("configs must build");
    let elastic = TxTokenElasticPool::from_legacy(cfgs.etxf.token_pool);
    assert_eq!(cfgs.etxf.tdma_rx_desc_base, [sram.tdma_rx_ring_base, sram.tdma_rx_ring_base + 0x8000]);
    assert_eq!(elastic.available_total(&hal), 8192 - 2048);
    assert_eq!(elastic.available_band(&hal, 0), 512);
    assert_eq!(elastic.available_band(&hal, 1), 512);
    assert_eq!(elastic.central_len(&hal), 5120);

    assert_eq!(hal.read32(sram.tdma_rx_ring_base + 8), 0x8CC0_0000 + (8191 << 11));
    assert_eq!(hal.read32(sram.tdma_rx_ring_base + 4), 0x800);
    assert_eq!(hal.read32(sram.tdma_rx_ring_base + 0x8000 + 8), 0x8CC0_0000 + (7167 << 11));
    assert_eq!(hal.read32(sram.tdma_rx_ring_base + 0x8000 + 4), 0x800);

    hal.write32(sram.tdma_rx_ring_base + 8, 0x8CC0_0000 + (5000 << 11));

    assert_eq!(send_set(&mut ctrl, &hal, 4, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 6, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 8192), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));

    assert_eq!(ctrl.ctx.tdma_rx_gen, 1, "L1 SER must not re-init TDMA HW");
    assert_eq!(elastic.available_total(&hal), 6144);

    let mut seen_8191 = false;
    let mut seen_5000 = false;
    let mut total_drained = 0u32;
    let mut batch = [0u16; 64];
    loop {
        let n0 = elastic.alloc_band_spsc(&hal, 0, &mut batch);
        for &tok in &batch[..n0] {
            total_drained += 1;
            if tok == 8191 { seen_8191 = true; }
            if tok == 5000 { seen_5000 = true; }
        }
        let n1 = elastic.alloc_band_spsc(&hal, 1, &mut batch);
        for &tok in &batch[..n1] {
            total_drained += 1;
            if tok == 8191 { seen_8191 = true; }
            if tok == 5000 { seen_5000 = true; }
        }
        let moved = elastic.h3_refill_spsc_queues(&hal);
        if n0 == 0 && n1 == 0 && moved == 0 {
            break;
        }
    }
    assert_eq!(total_drained, 6144);
    assert!(seen_8191, "token 8191 left TDMA RX and must be back in free pool");
    assert!(!seen_5000, "token 5000 is parked in TDMA RX and must NOT be in free pool");
}

#[test]
fn test_wave3_dual_hif_and_abi_hardening() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();

    // Dual-HIF MT7996E: RX0 & IND_CMD0 on HIF0 (0x200D_xxxx), RX2 & MSDU_PG2 on HIF1 (0x280D_xxxx).
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 2), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitPcieAddr, 0x200D_4500), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX2, WlanSetCmd::WaitPcieAddr, 0x280D_4520), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_MSDU_PG0, WlanSetCmd::WaitPcieAddr, 0x200D_4600), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_MSDU_PG2, WlanSetCmd::WaitPcieAddr, 0x280D_4620), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_IND_CMD0, WlanSetCmd::WaitPcieAddr, 0x200D_4700), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxRingPcieAddr, 0x280D_4320), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4560_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 3, WlanSetCmd::WaitTxRingPcieAddr, 0x280D_4710), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPktBufAddr, 0x8700_0000), Ok(1));
    assert_eq!(send_set2(&mut ctrl, &hal, 1, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x4910_0000), Ok(1));

    let erfl_cfg = ctrl.ctx.build_erfl_config().expect("dual-HIF erfl config must build");
    assert_eq!(erfl_cfg.rx_ring_reg_off[0], 0x000D_4500);
    assert_eq!(erfl_cfg.rx_ring_reg_off[1], 0x280D_4520, "HIF1 rx1 reg must preserve absolute HIF1 addr");
    assert_eq!(erfl_cfg.pg_ring_reg_off[0], 0x000D_4600);
    assert_eq!(erfl_cfg.pg_ring_reg_off[2], 0x280D_4620, "HIF1 pg2 reg must preserve absolute HIF1 addr");

    let erxd_cfg = ctrl.ctx.build_erxd_config().expect("dual-HIF erxd config must build");
    assert_eq!(erxd_cfg.ack_sn_off, 0x280D_4710, "HIF1 ack_sn reg must preserve absolute HIF1 addr");

    let etxf_cfg = ctrl.ctx.build_etxf_config().expect("dual-HIF etxf config must build");
    assert_eq!(etxf_cfg.tx_ring_reg_off[0], 0x000D_4310);
    assert_eq!(etxf_cfg.tx_ring_reg_off[1], 0x280D_4320, "HIF1 tx1 reg must preserve absolute HIF1 addr");

    // Live WaitDesc must be rejected while active; once stopped (`WaitInodeStopAction(1)`), WaitDesc bumps cfg_gen.
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(
        send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 1024),
        Err(MboxError::BadRing(EAGLE_RING_RX0 as u32))
    );
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeStopAction, 1), Ok(1));
    let gen_before = ctrl.ctx.cfg_gen;
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 1024), Ok(1));
    assert_eq!(ctrl.ctx.cfg_gen, gen_before.wrapping_add(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeStopAction, 0), Ok(1));

    // WaitTxBufCheckAddr & WaitInodeTxrxRegAddr(2, 0, arg1) must map to uncached DRAM alias.
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufCheckAddr, 0x8800_1000), Ok(1));
    assert_eq!(ctrl.ctx.tx_buf_check_addr, 0x4800_1000);
    assert_eq!(send_set2(&mut ctrl, &hal, 2, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x8920_0000), Ok(1));
    assert_eq!(ctrl.ctx.rro_particular_addr, 0x4920_0000);

    // WaitDbgCounter must return 29-bit bus-masked SRAM address (`& 0x1FFF_FFFF`).
    let (_, w) = send_get3(&mut ctrl, &hal, 0, WlanGetCmd::WaitDbgCounter, 0).unwrap();
    assert_eq!(w[2], ctrl.ctx.sram.dbg_cnt_2g & EAGLE_BUS_ADDR_MASK);
}

#[test]
fn test_wave4_dual_hif_etxf_and_l1_ser_repeated_idempotency() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();

    // 1. Reversed Dual-HIF (pcie_port_type == 3: Band 0 on HIF1, Band 1/2 on HIF0) + 2-band [1]/[6] fallback.
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 3), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x280D_4310), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 1, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4320), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 1, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4510_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4520_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 6, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4530_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 10, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4540_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 12, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4550_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxPktBufAddr, 0x8600_0000), Ok(1));

    let targets = ctrl.ctx.etxf_band_hif_targets().expect("dual-HIF band targets must resolve");
    assert_eq!(targets[0].0.hif(), 1);
    assert_eq!(targets[0].1, 0x000D_4310);
    assert_eq!(targets[1].0.hif(), 0);
    assert_eq!(targets[1].1, 0x000D_4320);

    let etxf_cfg = ctrl.ctx.build_etxf_config().expect("reversed dual-HIF etxf config must build");
    assert_eq!(etxf_cfg.hif_base.hif(), 1);
    assert_eq!(etxf_cfg.tx_ring_reg_off, [0x000D_4310, 0x200D_4320]);
    assert_eq!(etxf_cfg.txd_space, [0x4500_0000, 0x4510_0000]);
    assert_eq!(etxf_cfg.tx_buf_space_pg, [0x4520_0000, 0x4530_0000]);

    // 2. Activate datapath (sub_id = 7) and initialize TDMA RX.
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert!(ctrl.ctx.init_done);
    assert!(!ctrl.ctx.hw_stopped);
    assert!(ctrl.ctx.tdma_rx_initialized);

    // Dirty shared SRAM queues (bands 0 & 1, txq & mseg), TX staging metadata (bands 0 & 1),
    // tx_buf_state (head & tail), and inject invalid (0) + misaligned TDMA RX ptrs.
    let txq0 = ctrl.ctx.sram.txq_base[0];
    let txq1 = ctrl.ctx.sram.txq_base[1];
    let mseg1 = ctrl.ctx.sram.mseg_base[1];
    let stage0 = ctrl.ctx.sram.tx_stage_base[0];
    let stage1 = ctrl.ctx.sram.tx_stage_base[1];
    let stage0_txd_ptr = hal.read32(stage0);
    let stage1_txd_ptr = hal.read32(stage1);
    assert_eq!(stage0_txd_ptr, 0x8540_0000);
    assert_eq!(stage1_txd_ptr, 0x8550_0000);
    hal.write32(txq0, 42);
    hal.write32(txq0 + 8, 0x0003_0040);
    hal.write32(txq1, 43);
    hal.write32(txq1 + 8, 0x0003_0040);
    hal.write32(mseg1, 44);
    hal.write32(mseg1 + 8, 1);
    hal.write32(stage0 + 4, 0x8600_0800);
    hal.write32(stage0 + 8, (128 << 16) | 7);
    hal.write32(stage0 + 12, 1);
    hal.write32(stage1 + 4, 0x8600_1000);
    hal.write32(stage1 + 8, (128 << 16) | 8);
    hal.write32(stage1 + 12, 1);
    hal.write32(ctrl.ctx.sram.tx_buf_state_base, 0x1234_5678);
    let buf_state_tail = ctrl.ctx.sram.tx_buf_state_base + (EAGLE_TX_TOKEN_SRAM_SLOTS * 2 - 4);
    hal.write32(buf_state_tail, 0xDEAD_BEEF);
    // Corrupt TDMA RX desc 0 ptr to 0 and desc 1 ptr to misaligned +0x100 (neither should exclude a token!).
    hal.write32(ctrl.ctx.tdma_rx_desc_base[0] + 8, 0);
    let misaligned_ptr = hal.read32(ctrl.ctx.tdma_rx_desc_base[0] + 32 + 8).wrapping_add(0x100);
    hal.write32(ctrl.ctx.tdma_rx_desc_base[0] + 32 + 8, misaligned_ptr);

    // 3. Repeated L1 SER cycle (sub_id = 4 -> 6 -> 2 -> 7) x 2 rounds: idempotent state zeroing!
    for _round in 0..2 {
        assert_eq!(send_set(&mut ctrl, &hal, 4, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
        assert!(ctrl.ctx.hw_stopped);
        assert_eq!(send_set(&mut ctrl, &hal, 6, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
        assert!(ctrl.ctx.hw_stopped);
        assert!(!ctrl.ctx.init_done);
        // Verify SRAM queues (bands 0/1), staging metadata (+4/+8/+12, preserving +0), and tx_buf_state cleared!
        assert_eq!(hal.read32(txq0), 0xFFFF_FFFF);
        assert_eq!(hal.read32(txq0 + 8), 0);
        assert_eq!(hal.read32(txq1), 0xFFFF_FFFF);
        assert_eq!(hal.read32(txq1 + 8), 0);
        assert_eq!(hal.read32(mseg1), 0xFFFF_FFFF);
        assert_eq!(hal.read32(mseg1 + 8), 0);
        assert_eq!(hal.read32(stage0), stage0_txd_ptr);
        assert_eq!(hal.read32(stage0 + 4), 0);
        assert_eq!(hal.read32(stage0 + 8), 0);
        assert_eq!(hal.read32(stage0 + 12), 0);
        assert_eq!(hal.read32(stage1), stage1_txd_ptr);
        assert_eq!(hal.read32(stage1 + 4), 0);
        assert_eq!(hal.read32(stage1 + 8), 0);
        assert_eq!(hal.read32(stage1 + 12), 0);
        assert_eq!(hal.read32(ctrl.ctx.sram.tx_buf_state_base), 0);
        assert_eq!(hal.read32(buf_state_tail), 0);
        // Type-31 jumbo stack is retired; normal pool excludes only 2046 valid aligned TDMA RX tokens.
        assert_eq!(ctrl.ctx.tx_token_pool.jumbo_available(&hal), 0);
        assert_eq!(
            ctrl.ctx.tx_token_elastic.available_total(&hal),
            EAGLE_TX_TOKEN_SRAM_SLOTS - (TDMA_RX_RING_DESCS * 2 - 2)
        );

        let gen_before_resume = ctrl.ctx.cfg_gen;
        assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
        assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
        assert!(ctrl.ctx.init_done);
        assert!(!ctrl.ctx.hw_stopped);
        assert_eq!(ctrl.ctx.cfg_gen, gen_before_resume.wrapping_add(1));
    }

    // 4. WaitInodeStopAction(1 -> 0) while init_done == true must bump cfg_gen on resume
    //    WITHOUT bumping reinit_gen (pause/resume preserves ring cidx/didx/expected_gen).
    let gen_stop = ctrl.ctx.cfg_gen;
    let reinit_stop = ctrl.ctx.reinit_gen;
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeStopAction, 1), Ok(1));
    assert!(ctrl.ctx.hw_stopped);
    assert_eq!(ctrl.ctx.cfg_gen, gen_stop);
    assert_eq!(ctrl.ctx.reinit_gen, reinit_stop);
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeStopAction, 0), Ok(1));
    assert!(!ctrl.ctx.hw_stopped);
    assert_eq!(ctrl.ctx.cfg_gen, gen_stop.wrapping_add(1));
    assert_eq!(ctrl.ctx.reinit_gen, reinit_stop);
}

#[test]
fn test_wave5_p0_dma_whitelist_ring11_sta_q41_reinit_gen_and_abi_alignment() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    let w_before = hal.write_count();

    // 1. [P0] Adversarial DMA addresses (NPU private DRAM, SRAM, MMIO, cross-window spillover)
    for bad in [0x8400_0000u32, 0x4400_0000, 0x3E90_0000, 0x3E80_0000, 0x1FA0_0000] {
        assert!(matches!(
            send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitTxBufSpaceHwBase, bad),
            Err(MboxError::BadHifAddr(_))
        ));
        assert!(matches!(
            send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitRxRingForTxdoneHwBase, bad),
            Err(MboxError::BadHifAddr(_))
        ));
        assert!(matches!(
            send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPktBufAddr, bad),
            Err(MboxError::BadHifAddr(_))
        ));
        assert!(matches!(
            send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxPktBufAddr, bad),
            Err(MboxError::BadHifAddr(_))
        ));
        assert!(matches!(
            send_set2(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeTxrxRegAddr, 0, bad),
            Err(MboxError::BadHifAddr(_))
        ));
        assert!(matches!(
            send_set(&mut ctrl, &hal, 9, WlanSetCmd::WaitInodeTxrxRegAddr, bad),
            Err(MboxError::BadHifAddr(_))
        ));
    }
    // Boundary spillovers into NPU private DRAM [0x4400_0000, 0x4420_0000) / [0x8400_0000, 0x8420_0000)
    assert!(matches!(
        send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitTxBufSpaceHwBase, 0x43FF_0000),
        Err(MboxError::BadHifAddr(0x43FF_0000))
    ));
    assert!(matches!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitRxRingForTxdoneHwBase, 0x43FF_F000),
        Err(MboxError::BadHifAddr(0x43FF_F000))
    ));
    assert!(matches!(
        send_set2(&mut ctrl, &hal, 0, WlanSetCmd::WaitInodeTxrxRegAddr, 0, 0x83FF_8000),
        Err(MboxError::BadHifAddr(0x83FF_8000))
    ));
    assert!(matches!(
        send_set(&mut ctrl, &hal, 9, WlanSetCmd::WaitInodeTxrxRegAddr, 0x43FF_C000),
        Err(MboxError::BadHifAddr(0x43FF_C000))
    ));
    // Full-pool DMA spillover tests (valid base but full pool crosses into NPU private DRAM 0x8400_0000 / 0x4400_0000)
    assert!(matches!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPktBufAddr, 0x83FF_F800),
        Err(MboxError::BadHifAddr(0x83FF_F800))
    ));
    assert!(matches!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxPktBufAddr, 0x83FF_F800),
        Err(MboxError::BadHifAddr(0x83FF_F800))
    ));
    assert!(matches!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitDramBaNodeAddr, 0x83FF_FF80),
        Err(MboxError::BadHifAddr(0x83FF_FF80))
    ));
    assert!(matches!(
        send_set(&mut ctrl, &hal, 8, WlanSetCmd::WaitInodeTxrxRegAddr, 0x83FF_FF80),
        Err(MboxError::BadHifAddr(0x83FF_FF80))
    ));
    assert!(matches!(
        send_set(&mut ctrl, &hal, 1, WlanSetCmd::WaitTxDescHwBase, 0x43FF_E000),
        Err(MboxError::BadHifAddr(0x43FF_E000))
    ));
    assert_eq!(hal.write_count(), w_before, "rejected DMA addrs must not write MMIO");

    // 2. [P1] sub_id 9/10 tdma_rx_desc_base uncached normalization (0x8xxx -> 0x4xxx)
    assert_eq!(
        send_set(&mut ctrl, &hal, 9, WlanSetCmd::WaitInodeTxrxRegAddr, 0x8520_0000),
        Ok(1)
    );
    assert_eq!(
        send_set(&mut ctrl, &hal, 10, WlanSetCmd::WaitInodeTxrxRegAddr, 0x4530_0000),
        Ok(1)
    );
    assert_eq!(ctrl.ctx.tdma_rx_desc_base, [0x4520_0000, 0x4530_0000]);

    // 3. [P1] Ring 11 (EAGLE_RING_TXDONE1, MT7992 Band 1) initializes tx_stage_base[1]
    assert_eq!(
        send_set(&mut ctrl, &hal, 11, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4560_0000),
        Ok(1)
    );
    let stage1 = ctrl.ctx.sram.tx_stage_base[1];
    assert_eq!(hal.read32(stage1), 0x8560_0000);
    assert_eq!(hal.read32(stage1 + 16), 0x8560_0100);
    assert_eq!(hal.read32(stage1 + 511 * 16), 0x8560_0000 + 511 * 256);

    // 4. [P1] sta_q41 (24 KiB Buffer SRAM type 41) full init on cold boot & sub_id=6 reset
    let q41 = ctrl.ctx.sram.sta_q41_base;
    hal.write32(q41, 0x1122_3344);
    hal.write32(q41 + npu_qos_aqm::STA_Q41_PROBE_OFF, 0x0001_0002);
    hal.write32(q41 + npu_qos_aqm::STA_Q41_TOTAL_SIZE - 8, 0x5555_6666);
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitNpuInitDone, 1), Ok(1));
    assert_eq!(hal.read32(q41), 0);
    assert_eq!(
        hal.read32(q41 + npu_qos_aqm::STA_Q41_PROBE_OFF),
        npu_qos_aqm::STA_Q_NONE as u32
    );
    assert_eq!(
        hal.read32(q41 + npu_qos_aqm::STA_Q41_TOTAL_SIZE - 8),
        npu_qos_aqm::STA_Q_NONE as u32
    );

    // 5. [P1] Pause/resume (sub_id=4 -> sub_id=2 without sub_id=6) bumps cfg_gen ONLY, not reinit_gen
    let cfg_before = ctrl.ctx.cfg_gen;
    let reinit_before = ctrl.ctx.reinit_gen;
    assert_eq!(send_set(&mut ctrl, &hal, 4, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(ctrl.ctx.cfg_gen, cfg_before.wrapping_add(1));
    assert_eq!(ctrl.ctx.reinit_gen, reinit_before);

    // Full L1 SER reset (sub_id=6) re-initializes sta_q41 and bumps reinit_gen
    hal.write32(q41 + npu_qos_aqm::STA_Q41_PROBE_OFF + 8, 0x9999_8888);
    assert_eq!(send_set(&mut ctrl, &hal, 6, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(ctrl.ctx.reinit_gen, reinit_before.wrapping_add(1));
    assert_eq!(
        hal.read32(q41 + npu_qos_aqm::STA_Q41_PROBE_OFF + 8),
        npu_qos_aqm::STA_Q_NONE as u32
    );

    // 6. [P2] WaitNpuInfo(0/1/2/3) & WaitArhtChipInfo 10-word ABI alignment
    ctrl.ctx.tx_ring_cpu_idx = [0x123, 0x456];
    assert_eq!(send_get3(&mut ctrl, &hal, 0, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 0x123);
    assert_eq!(send_get3(&mut ctrl, &hal, 1, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 0x456);
    assert_eq!(send_get3(&mut ctrl, &hal, 2, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 0x456);
    assert_eq!(send_get3(&mut ctrl, &hal, 9, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 0);

    let h_arht = WlanMboxHeader::new(0, NpuOpType::Set, WlanSetCmd::WaitArhtChipInfo as u32);
    let mut bad_arht = [h_arht.if_and_type, h_arht.func_id, 1, 2, 3, 4, 5, 6, 0, 0xFFFF_FFFF];
    assert_eq!(
        ctrl.dispatch(&hal, &mut bad_arht),
        Err(MboxError::BadHifAddr(0xFFFF_FFFF))
    );
    assert!(!ctrl.ctx.arht_valid);

    let mut good_arht = [
        h_arht.if_and_type,
        h_arht.func_id,
        0x7996,
        0x1111,
        0x2222,
        0x3333,
        0x4444,
        0x5555,
        0,
        0x0000_002A,
    ];
    assert_eq!(ctrl.dispatch(&hal, &mut good_arht), Ok(1));
    assert!(ctrl.ctx.arht_valid);
    assert_eq!(ctrl.ctx.arht_chip_info, 0x7996);
    assert_eq!(ctrl.ctx.arht_chip_info_words, [0x7996, 0x1111, 0x2222, 0x3333, 0x4444, 0x5555]);
    assert_eq!(ctrl.ctx.arht_phy_tx_gpio, 0x2A);
}


#[test]
fn test_nputx0_init_tdma_tx_hw_runs_and_jumbo_stack_retired() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    ctrl.ctx.set_tx_mode(NpuTxMode::RxOnly);
    let sram = ctrl.ctx.sram;

    // Seed TDMA_WIFI_BUF_CFG to verify the AN7581 0xFFF300FF field mask on new fields.
    hal.write32(TDMA_WIFI_BUF_CFG, 0xFFFF_FFFF);

    // nputx0: TX packet buffer is never configured, yet WaitNpuInitDone must arm TDMA TX.
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitNpuInitDone, 1), Ok(1));
    assert_eq!(
        hal.read32(TDMA_TX_RING0_BASE),
        sram.tdma_tx_ring_base & EAGLE_BUS_ADDR_MASK
    );
    assert_eq!(hal.read32(TDMA_TX_RING0_CFG), 0x800);
    assert_eq!(hal.read32(TDMA_TX_RING0_IDX), 0);
    assert_eq!(hal.read32(TDMA_FC_CFG2), 3);
    assert_eq!(hal.read32(TDMA_FC_CFG0), 0xC004_C004);
    assert_eq!(
        hal.read32(TDMA_WIFI_BUF_CFG),
        (0xFFFF_FFFFu32 & 0xFFF3_00FF) | 0x0019_0100
    );
    // TX ring descriptor 0 and last descriptor were initialized.
    assert_eq!(hal.read32(sram.tdma_tx_ring_base + 20), 0x7F40_87FF);
    assert_eq!(
        hal.read32(sram.tdma_tx_ring_base + (TDMA_TX_RING0_DESCS - 1) * 32 + 20),
        0x7F40_87FF
    );
    assert_eq!(hal.read8(sram.tdma_tx_ring_base + 7) & 0x80, 0x80);
    // nputx0 must NOT initialize TDMA RX rings.
    assert!(!ctrl.ctx.tdma_rx_initialized);
    assert_eq!(ctrl.ctx.tdma_rx_gen, 0);
    assert_eq!(hal.read32(TDMA_RX_CFG) & 0x8000_0000, 0);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR0), 0);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR1), 0);

    // `sub_id = 7` follows the same TX-only path in nputx0.
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert!(!ctrl.ctx.tdma_rx_initialized);
    assert_eq!(hal.read32(TDMA_RX_BASE_PTR0), 0);
    assert_eq!(
        hal.read32(TDMA_WIFI_BUF_CFG),
        (0xFFFF_FFFFu32 & 0xFFF3_00FF) | 0x0019_0100
    );

    // Type-31 jumbo stack is retired: no SRAM block, so it can never be armed.
    // WaitTokenIdSize accepts only the 8,192 NPU hardware tokens (MT7996_HW_TOKEN_SIZE).
    let hal2 = MockHal::new();
    let mut ctrl2 = WifiMboxController::new();
    assert_eq!(ctrl2.ctx.sram.tx_jumbo_stack_base, 0);
    assert_eq!(send_set(&mut ctrl2, &hal2, 0, WlanSetCmd::WaitTokenIdSize, 8192), Ok(1));
    assert_eq!(ctrl2.ctx.tx_token_elastic.available_total(&hal2), EAGLE_TX_TOKEN_SRAM_SLOTS);
    assert_eq!(ctrl2.ctx.tx_token_pool.jumbo_available(&hal2), 0);
    assert_eq!(
        send_set(&mut ctrl2, &hal2, 0, WlanSetCmd::WaitTokenIdSize, 13312),
        Err(MboxError::BadHifAddr(13312))
    );
    assert_eq!(ctrl2.ctx.tx_token_elastic.available_total(&hal2), EAGLE_TX_TOKEN_SRAM_SLOTS);
    assert_eq!(ctrl2.ctx.tx_token_pool.jumbo_available(&hal2), 0);
}

#[test]
fn test_wait_rxdesc_base_tx_rings_clear_descriptors() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    let base_desc = ctrl.ctx.sram.pcie_desc_base;
    for (ifindex, desc_id, entries) in [
        (5u8, 3u32, EAGLE_TX_RING_ENTRIES[0]),
        (6u8, 4u32, EAGLE_TX_RING_ENTRIES[1]),
        (7u8, 4u32, EAGLE_TX_RING_ENTRIES[1]),
    ] {
        let ring_base = eagle_ring_desc_base(base_desc, desc_id);
        assert_ne!(ring_base, 0);
        let first = ring_base;
        let last = ring_base + (entries - 1) * 16;
        for d in [first, last] {
            hal.write32(d, 0xDEAD_BEEF);
            hal.write32(d + 4, 0x1234_5678);
            hal.write32(d + 8, 0xCAFE_BABE);
            hal.write32(d + 12, 0x0BAD_F00D);
        }
        let (rc, words) = send_get3(&mut ctrl, &hal, ifindex, WlanGetCmd::WaitRxdescBase, 0).unwrap();
        assert_eq!(rc, 1);
        assert_eq!(words[2], ring_base & EAGLE_BUS_ADDR_MASK);
        for d in [first, last] {
            assert_eq!(hal.read32(d), 0);
            assert_eq!(hal.read32(d + 4), 0x8000_0000);
            assert_eq!(hal.read32(d + 8), 0);
            assert_eq!(hal.read32(d + 12), 0);
        }
    }
}

#[test]
fn test_wave8_plan2_pcie_window_and_ring_layout() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    let base = ctrl.ctx.sram.pcie_desc_base;

    // Plan 2: PCIe0 owns rx0, tx0, tx1, pg0..2, ind; PCIe2 owns only rx1.
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPciePortType, 2), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310), Ok(1));
    let rx0 = base & EAGLE_BUS_ADDR_MASK;
    let rx1 = rx0 + EAGLE_RX0_WIN;
    assert_eq!(hal.read32(PCIE0_WIN_BASE), rx0);
    assert_eq!(hal.read32(PCIE0_WIN_END), rx1);
    assert_eq!(hal.read32(PCIE2_WIN_BASE), rx1);
    assert_eq!(hal.read32(PCIE2_WIN_END), rx0 + EAGLE_RX0_WIN + EAGLE_RX1_WIN);

    // Descriptor ids: 1=rx0, 2=rx1, 3=tx0, 4=tx1, 5=pg0 alias, 6=ind, 7=pg0, 8=pg1, 9=pg2.
    for desc_id in [1u32, 3, 4, 5, 6, 7, 8, 9] {
        let p = eagle_ring_desc_base(base, desc_id) & EAGLE_BUS_ADDR_MASK;
        assert!(p >= rx0 && p < rx1, "desc {desc_id} must be inside PCIe0 window");
    }
    assert_eq!(eagle_ring_desc_base(base, 2) & EAGLE_BUS_ADDR_MASK, rx1, "rx1 must start the PCIe2 window");
    assert_eq!(rx0 + EAGLE_RX0_WIN + EAGLE_RX1_WIN, rx0 + 0x1F040);
    assert_eq!(EAGLE_RX0_WIN + EAGLE_RX1_WIN, 0x1F040);

    // TX0/TX1 both 1024 entries in NPU and firmware.
    assert_eq!(EAGLE_TX_RING_ENTRIES, [1_024, 1_024]);
    assert_eq!(EAGLE_TX_RING0_SIZE, EAGLE_TX_RING_ENTRIES[0]);
    assert_eq!(EAGLE_TX_RING1_SIZE, EAGLE_TX_RING_ENTRIES[1]);

    // Buffer SRAM reclamation: type 18 = 0x4020, type 28 = 0x4000, type 31 retired.
    let sram = ctrl.ctx.sram;
    assert_eq!(EAGLE_TX_TOKEN_SRAM_SLOTS, 8_192);
    assert_eq!(sram.tx_jumbo_stack_base, 0);
    assert!(sram.tx_token_pool_base + 0x4020 <= sram.icv_err_table);
    assert!(sram.tx_buf_state_base + EAGLE_TX_TOKEN_SRAM_SLOTS * 2 <= sram.msdu_pg_bitmap_base);
}

#[test]
fn test_wave8_fix2_token_size_bounds_and_txbuf_space_span() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();

    // M1: NPU SRAM-backed token boundary is exactly 8192 (MT7996_HW_TOKEN_SIZE).
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 8192), Ok(1));
    assert_eq!(ctrl.ctx.token_id_size, 8192);
    assert_eq!(ctrl.ctx.tx_token_elastic.available_total(&hal), 8192);
    assert_eq!(ctrl.ctx.tx_token_pool.jumbo_available(&hal), 0);
    assert_eq!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 8193),
        Err(MboxError::BadHifAddr(8193))
    );
    assert_eq!(ctrl.ctx.token_id_size, 8192);
    assert_eq!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 13312),
        Err(MboxError::BadHifAddr(13312))
    );
    assert_eq!(ctrl.ctx.token_id_size, 8192);

    // M2: WaitTxBufSpaceHwBase ring 0/5 span must be 1024 * 256 = 0x40000,
    // not the stale 512 * 256. The last 4-byte-aligned base that fits below
    // the NPU-reserved window [0x4400_0000, ...) is 0x43FC_0000.
    assert_eq!(
        send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitTxBufSpaceHwBase, 0x43FE_0000),
        Err(MboxError::BadHifAddr(0x43FE_0000))
    );
    assert_eq!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x43FE_0000),
        Err(MboxError::BadHifAddr(0x43FE_0000))
    );
    assert_eq!(
        send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitTxBufSpaceHwBase, 0x43FC_0000),
        Ok(1)
    );
    assert_eq!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x43FC_0000),
        Ok(1)
    );
    // Ring 10/11/12 keep the 512-entry staging span (0x20000).
    assert_eq!(
        send_set(&mut ctrl, &hal, 10, WlanSetCmd::WaitTxBufSpaceHwBase, 0x43FE_0000),
        Ok(1)
    );
}

#[test]
fn test_wave9_p0_tdma_tx_didx0_readback_sync_on_hot_reload() {
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    hal.write32(npu_wifi_init::sram_layout::TDMA_TX_RING0_DIDX, 0xABCD_0357);
    ctrl.ctx.init_tdma_tx_hw(&hal);
    assert_eq!(ctrl.ctx.tdma_tx_init_idx, 0x357);
    assert_eq!(hal.read32(TDMA_TX_RING0_IDX), 0x357);
    let gen_after_init = ctrl.ctx.tdma_tx_init_gen;
    assert!(gen_after_init > 0);

    hal.write32(npu_wifi_init::sram_layout::TDMA_TX_RING0_DIDX, 0xFFFF_FFFF);
    ctrl.ctx.init_tdma_tx_hw(&hal);
    assert_eq!(ctrl.ctx.tdma_tx_init_idx, 0);
    assert_eq!(hal.read32(TDMA_TX_RING0_IDX), 0);
    assert_eq!(ctrl.ctx.tdma_tx_init_gen, gen_after_init.wrapping_add(1));

    // Reset/re-sync path reads hardware PRODUCER CIDX (0x0808), not consumer DIDX (0x080C).
    hal.write32(npu_wifi_init::sram_layout::TDMA_TX_RING0_IDX, 0x2AA);
    hal.write32(npu_wifi_init::sram_layout::TDMA_TX_RING0_DIDX, 0x111);
    assert_eq!(ctrl.ctx.refresh_tdma_tx_init_idx(&hal), 0x2AA);
    assert_eq!(ctrl.ctx.tdma_tx_init_idx, 0x2AA);
    assert_eq!(
        ctrl.ctx.tdma_tx_init_gen,
        gen_after_init.wrapping_add(2)
    );
}

#[test]
fn test_etxf_config_rejects_txd_alias_and_missing_ring0_in_both_modes() {
    // Dual-band host: ring 0 and ring 2 programmed -> distinct TXD spaces.
    let hal = MockHal::new();
    let mut ctrl = WifiMboxController::new();
    assert_eq!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310),
        Ok(1)
    );
    assert_eq!(
        send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4314),
        Ok(1)
    );
    assert_eq!(
        send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000),
        Ok(1)
    );
    assert_eq!(
        send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4510_0000),
        Ok(1)
    );
    ctrl.ctx.set_tx_mode(NpuTxMode::RxOnly);
    let cfg = ctrl.ctx.build_etxf_config().expect("dual-band etxf config");
    assert_eq!(cfg.txd_space, [0x4500_0000, 0x4510_0000]);

    // Aliasing ring 1 as both band TXD spaces must be rejected in RxOnly too:
    // the RX-only firmware disables TX at runtime, so sharing a TXD buffer is
    // never a valid fallback.
    let hal1 = MockHal::new();
    let mut ctrl1 = WifiMboxController::new();
    assert_eq!(
        send_set(&mut ctrl1, &hal1, 0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310),
        Ok(1)
    );
    assert_eq!(
        send_set(&mut ctrl1, &hal1, 1, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4314),
        Ok(1)
    );
    assert_eq!(
        send_set(&mut ctrl1, &hal1, 1, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000),
        Ok(1)
    );
    ctrl1.ctx.set_tx_mode(NpuTxMode::RxOnly);
    assert!(ctrl1.ctx.build_etxf_config().is_none());

    // Single-band host that only programs ring 1 (no ring 0): no ETXF config
    // is produced instead of aliasing band 0 onto ring 1's TXD space.
    let hal2 = MockHal::new();
    let mut ctrl2 = WifiMboxController::new();
    assert_eq!(
        send_set(&mut ctrl2, &hal2, 1, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4314),
        Ok(1)
    );
    assert_eq!(
        send_set(&mut ctrl2, &hal2, 1, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000),
        Ok(1)
    );
    ctrl2.ctx.set_tx_mode(NpuTxMode::RxOnly);
    assert!(ctrl2.ctx.build_etxf_config().is_none());
}
