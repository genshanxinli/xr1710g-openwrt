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
    emlsr::WCID_SLOT_INVALID, NpuTxMode, TxTokenPool, TX_JUMBO_COUNT, TX_JUMBO_FIRST,
};
use npu_hal_iface::{HwMutexGuard, HwMutexOps, MmioOps};
use npu_mbox_abi::{encode_wifi_v1, DecodedWifiMsg, MboxError, MboxState};
use npu_qos_aqm::{StaQMode, NPU_MIB_AQM};

use npu_wifi_init::{
    eagle_ring_desc_base, RuntimeCounters, WifiMboxController, EAGLE_BUS_ADDR_MASK,
    EAGLE_NPU_SUPPORT_MAP, EAGLE_NPU_VERSION, EAGLE_RING_ALL, EAGLE_RING_IND_CMD0,
    EAGLE_RING_MSDU_PG0, EAGLE_RING_MSDU_PG1, EAGLE_RING_MSDU_PG2, EAGLE_RING_RX0,
    EAGLE_RING_RX2, EAGLE_RING_TXDONE0, EAGLE_RX0_WIN, EAGLE_RX1_WIN, EAGLE_TX_BUF_CLEAR_BYTES,
    EAGLE_TX_BUF_SLOT, PCIE0_WIN_BASE, PCIE0_WIN_END, PCIE1_WIN_BASE, PCIE1_WIN_END,
    PCIE2_WIN_BASE, PCIE2_WIN_END, RX_BUFID_SRAM_CAPACITY,
};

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
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTokenIdSize, 0x3400), Ok(1));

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
    // ring 10/12 = staging ring (512x16B cleared).
    let txd_space0 = 0x4500_0000u32;
    let band0_buf = 0x4520_0000u32;
    let stage0_buf = 0x4540_0000u32;
    hal.write32(txd_space0, 0x1111_2222);
    hal.write32(band0_buf, 0xDEAD_BEEF);
    hal.write32(band0_buf + 511 * EAGLE_TX_BUF_SLOT + EAGLE_TX_BUF_CLEAR_BYTES - 4, 0xCAFE_BABE);
    hal.write32(stage0_buf + 511 * 16 + 12, 0xBEEF_CAFE);

    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxBufSpaceHwBase, txd_space0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 5, WlanSetCmd::WaitTxBufSpaceHwBase, band0_buf), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 10, WlanSetCmd::WaitTxBufSpaceHwBase, stage0_buf), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4560_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4580_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 12, WlanSetCmd::WaitTxBufSpaceHwBase, 0x45A0_0000), Ok(1));

    // Verify ring 0 untouched, ring 5 first+last slot cleared, ring 10 staging ring cleared.
    assert_eq!(hal.read32(txd_space0), 0x1111_2222);
    assert_eq!(hal.read32(band0_buf), 0);
    assert_eq!(hal.read32(band0_buf + 511 * EAGLE_TX_BUF_SLOT + EAGLE_TX_BUF_CLEAR_BYTES - 4), 0);
    assert_eq!(hal.read32(stage0_buf + 511 * 16 + 12), 0);

    // 6. mt7996_npu_rx_event_init
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitRxRingForTxdoneHwBase, 0x4600_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_TXDONE0, WlanSetCmd::WaitDesc, 512), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_TXDONE0, WlanSetCmd::WaitPcieAddr, 0x200D_4800), Ok(1));

    // Packet buffers + exact Linux `WaitInodeTxrxRegAddr` words[3] ABI
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitPktBufAddr, 0x4700_0000), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitTxPktBufAddr, 0x4800_0000), Ok(1));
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

    assert_eq!(send_set(&mut ctrl, &hal, 2, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert!(ctrl.ctx.pools_initialized);
    assert!(ctrl.ctx.init_done);

    // Linux 7.4 finishes here WITHOUT WaitNpuInitDone; verify all 4 Hart configs build accurately!
    let cfgs = ctrl.ctx.build_all_hart_configs().expect("all 4 hart configs must build");
    assert_eq!(cfgs.erxd.ind_cmd_kick_off, 0x000D_4708); // ind_base + 8!
    assert_eq!(cfgs.erxd.ack_sn_off, 0x000D_4710); // from WaitTxRingPcieAddr ring 3!
    assert_eq!(cfgs.erxd.session_tbl_base, 0x4910_0000); // from INODE_TXRX id 1 words[3]!
    assert_eq!(cfgs.etxf.txd_pool_base, txd_space0); // from WaitTxBufSpaceHwBase ring 0!
    assert_eq!(cfgs.ec3l.txd_pool_base, txd_space0);
    assert_eq!(cfgs.ec3l.txdone_desc_base, 0x4600_0000);
    assert_eq!(cfgs.erfl.rx_buf_base, 0x4700_0000);
    assert_eq!(cfgs.erfl.rx_ring_mask, [1023, 1023]);

    // Verify TX token pool tail (last 6 normal entries) and ICV word 0 are completely untouched!
    assert_eq!(hal.read32(ctrl.ctx.sram.icv_err_table), 0xA5A5_5A5A);
    let entries_base = ctrl.ctx.sram.tx_token_pool_base + TxTokenPool::ENTRIES_OFF;
    for i in (TX_JUMBO_FIRST as u32 - 6)..(TX_JUMBO_FIRST as u32) {
        assert_eq!(hal.read16(entries_base + (i << 1)), i as u16);
    }

    // Verify IND_CMD0 sentinel (gen=7) and TX ring 5 armed word1=0x8000_0000
    assert_eq!(hal.read32(eagle_ring_desc_base(base, 6) + 4), 0xE000_0000);
    assert_eq!(hal.read32(eagle_ring_desc_base(base, 3) + 4), 0x8000_0000);

    // Verify hardware pools are live
    assert_eq!(cfgs.erfl.rx_bufid_pool.available(&hal), RX_BUFID_SRAM_CAPACITY);
    assert_eq!(cfgs.etxf.token_pool.available(&hal), TX_JUMBO_FIRST as u32);
    assert_eq!(cfgs.etxf.token_pool.jumbo_available(&hal), TX_JUMBO_COUNT);
    let mut cursor = 0u32;
    assert_eq!(cfgs.erfl.msdu_pg_pool.alloc_one(&hal, &mut cursor), Some(0));

    // Verify WaitDramBaNodeAddr populates msdu_pg_pages_base and WaitDesc populates real descriptors
    assert_eq!(send_set(&mut ctrl, &hal, 0, WlanSetCmd::WaitDramBaNodeAddr, 0x90C0_7000), Ok(1));
    assert_eq!(ctrl.ctx.msdu_pg_pages_base, 0x90C0_7000);
    assert_eq!(ctrl.ctx.msdu_pg_pool.pages_base, 0x90C0_7000);
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_MSDU_PG0, WlanSetCmd::WaitDesc, 4), Ok(1));
    assert_eq!(hal.read32(eagle_ring_desc_base(base, 7) + 4), 0x0080_0100);
    assert_eq!(send_set(&mut ctrl, &hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 4), Ok(1));
    assert_eq!(hal.read32(eagle_ring_desc_base(base, 1) + 4), 0x0700_0100);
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
        (0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4400_0000, 0),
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
        (0, WlanSetCmd::WaitTokenIdSize, 0x3400, 0),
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

    // Stop / Resume handshake (`__mt7996_npu_hw_stop` with 3-word GET WaitNpuInfo id=3)
    assert_eq!(send_set(&mut ctrl, &hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 1);
    assert_eq!(send_set(&mut ctrl, &hal, 4, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 0);
    assert_eq!(send_set(&mut ctrl, &hal, 6, WlanSetCmd::WaitInodeTxrxRegAddr, 0), Ok(1));
    assert_eq!(send_get3(&mut ctrl, &hal, 3, WlanGetCmd::WaitNpuInfo, 0).unwrap().1[2], 1);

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
