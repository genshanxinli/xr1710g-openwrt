//! All 34 `WlanSetCmd` mailbox handlers with strict atomic gate validation.
//!
//! Every handler validates ring indices, HIF MMIO addresses, and DMA ranges
//! *before* mutating any field or issuing any MMIO write.

use npu_abi_spec::wifi::WlanSetCmd;
use npu_hal_iface::MmioOps;
use npu_mbox_abi::{
    eagle_dma_addr_in_range, eagle_gate_addr_ok, eagle_gate_ring_ok, EagleGateOp, MboxError,
};

use crate::context::WifiInitContext;
use crate::runtime_tables::emlsr_disarm_wcid;
use crate::sram_layout::{
    eagle_ring_desc_base, EAGLE_BUS_ADDR_MASK, EAGLE_ICV_ERR_WORDS, EAGLE_MSDU_PG_MAX_SIZES,
    EAGLE_RING_ALL,
    EAGLE_RING_IND_CMD0, EAGLE_RING_IND_CMD1, EAGLE_RING_MSDU_PG0, EAGLE_RING_MSDU_PG1,
    EAGLE_RING_MSDU_PG2, EAGLE_RING_RX0, EAGLE_RING_RX1, EAGLE_RING_RX2, EAGLE_RING_TXDONE0,
    EAGLE_RRO_PARTICULAR_SESSION, EAGLE_RX0_MAX_ENTRIES, EAGLE_RX0_WIN, EAGLE_RX1_MAX_ENTRIES,
    EAGLE_RX1_WIN, EAGLE_TOKEN_ID_MAX, EAGLE_TOKEN_ID_MIN, EAGLE_TXDONE_MAX_ENTRIES,
    EAGLE_TX_BUF_CLEAR_BYTES, EAGLE_TX_BUF_SLOT, EAGLE_TX_RING_ENTRIES, PCIE0_WIN_BASE,
    PCIE0_WIN_END, PCIE1_WIN_BASE, PCIE1_WIN_END, PCIE2_WIN_BASE, PCIE2_WIN_END,
};

#[inline]
pub(crate) fn to_uncached(addr: u32) -> u32 {
    if addr >= 0x8000_0000 {
        (addr & 0x3FFF_FFFF) | 0x4000_0000
    } else {
        addr
    }
}

#[inline]
fn to_dma_phys(addr: u32) -> u32 {
    (addr & 0x3FFF_FFFF) | 0x8000_0000
}

#[inline]
fn hif_addr_valid(addr: u32) -> bool {
    eagle_gate_addr_ok(0, addr) || eagle_gate_addr_ok(1, addr)
}

impl WifiInitContext {
    /// Dispatch a single `WlanSetCmd` (`0..=33`) with atomic validation.
    pub fn handle_set<H: MmioOps>(
        &mut self,
        hal: &H,
        ifindex: u8,
        cmd: WlanSetCmd,
        words: &mut [u32],
    ) -> Result<u16, MboxError> {
        let arg0 = match words.get(2) {
            Some(&v) => v,
            None => return Err(MboxError::TooShort),
        };
        let arg1 = words.get(3).copied().unwrap_or(0);

        match cmd {
            WlanSetCmd::WaitPcieAddr => self.handle_set_pcie_addr(hal, ifindex, arg0),
            WlanSetCmd::WaitDesc => self.handle_set_desc(hal, ifindex, arg0),
            WlanSetCmd::WaitNpuInitDone => {
                if !self.pools_initialized {
                    self.init_hardware_pools(hal);
                }
                self.hw_stopped = false;
                self.init_done = true;
                Ok(1)
            }
            WlanSetCmd::WaitTranToCpu => {
                self.tran_to_cpu = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitBaWinSize => match self.ba_table.apply_ba_win(ifindex, arg0) {
                Some(_) => Ok(1),
                None => Err(MboxError::BadHifAddr(arg0)),
            },
            WlanSetCmd::WaitDriverModel => {
                self.driver_model = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitDelSta => self.handle_del_sta(hal, arg0),
            WlanSetCmd::WaitDramBaNodeAddr => {
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.dram_ba_node_addr = arg0;
                self.msdu_pg_pages_base = arg0;
                self.msdu_pg_pool.pages_base = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitPktBufAddr => {
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.rx_pkt_buf_base = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitIsTestNoba => {
                self.test_noba = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitFlushoneTimeout => {
                self.flushone_timeout = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitFlushallTimeout => {
                self.flushall_timeout = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitIsForceToCpu => {
                self.force_to_cpu = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitPcieState => {
                let idx = ifindex as usize;
                let slot = match self.pcie_state.get_mut(idx) {
                    Some(s) => s,
                    None => return Err(MboxError::BadRing(ifindex as u32)),
                };
                *slot = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitPciePortType => {
                if arg0 > 3 {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.pcie_port_type = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitErrorRetryTimes => {
                self.error_retry_times = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitBarInfo => match self.ba_table.apply_bar_info(ifindex, arg0) {
                Some(_) => Ok(1),
                None => Err(MboxError::BadHifAddr(arg0)),
            },
            WlanSetCmd::WaitFastFlag => {
                self.fast_flag = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitNpuBand0Oncpu => {
                self.band0_on_cpu = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitTxRingPcieAddr => {
                self.handle_set_tx_ring_pcie_addr(hal, ifindex, arg0)
            }
            WlanSetCmd::WaitTxDescHwBase => {
                let idx = ifindex as usize;
                if idx >= self.tx_desc_hw_base.len() {
                    return Err(MboxError::BadRing(ifindex as u32));
                }
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                let masked = (arg0 & 0x3FFF_FFFF) | 0x4000_0000;
                if let Some(slot) = self.tx_desc_hw_base.get_mut(idx) {
                    *slot = masked;
                }
                Ok(1)
            }
            WlanSetCmd::WaitTxBufSpaceHwBase => {
                self.handle_set_tx_buf_space_hw_base(hal, ifindex, arg0)
            }
            WlanSetCmd::WaitRxRingForTxdoneHwBase => {
                self.handle_set_rx_ring_for_txdone_hw_base(ifindex, arg0)
            }
            WlanSetCmd::WaitTxPktBufAddr => {
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.tx_pkt_buf_base = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitInodeTxrxRegAddr => {
                self.handle_inode_txrx_reg(hal, ifindex, arg0, arg1)
            }
            WlanSetCmd::WaitInodeDebugFlag => {
                self.inode_debug_flag = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitInodeHwCfgInfo => {
                self.apm.hw_cfg_info = arg0;
                if (arg0 & 0x8000_0000) != 0 {
                    let mode = self.apm.aqm_mode;
                    self.apm
                        .apply_aqm_ctl(hal, arg0 & 0x7FFF_FFFF, mode, false);
                }
                Ok(1)
            }
            WlanSetCmd::WaitInodeStopAction => {
                self.inode_stop_action = arg0;
                self.hw_stopped = arg0 != 0;
                Ok(1)
            }
            WlanSetCmd::WaitInodePcieSwap => {
                self.pcie_swap = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitRatelimitCtrl => {
                // Stock R04 slot 29 ABI: words[2]=band, words[3]=bssid, words[4]=ctrl.
                let ctrl = match words.get(4) {
                    Some(&v) => v,
                    None => return Err(MboxError::TooShort),
                };
                let band = (arg0 & 0x0F) as u8;
                let bssid = (arg1 & 0x0F) as u8;
                self.apm.set_ratelimit(band, bssid, ctrl);
                Ok(1)
            }
            WlanSetCmd::WaitHwnatInit => {
                self.hwnat_init = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitArhtChipInfo => {
                if arg0 == 0 {
                    return Err(MboxError::BadHifAddr(0));
                }
                self.arht_chip_info = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitTxBufCheckAddr => {
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.tx_buf_check_addr = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitTokenIdSize => {
                if arg0 < EAGLE_TOKEN_ID_MIN || arg0 > EAGLE_TOKEN_ID_MAX {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.token_id_size = arg0;
                Ok(1)
            }
        }
    }

    fn handle_set_pcie_addr<H: MmioOps>(
        &mut self,
        hal: &H,
        ring: u8,
        addr: u32,
    ) -> Result<u16, MboxError> {
        if !eagle_gate_ring_ok(EagleGateOp::SetPcieAddr, ring as u32) {
            return Err(MboxError::BadRing(ring as u32));
        }
        if ring == EAGLE_RING_ALL {
            return self.pcie_cidx_batch_publish(hal, addr);
        }
        if !hif_addr_valid(addr) {
            return Err(MboxError::BadHifAddr(addr));
        }
        match ring {
            EAGLE_RING_RX0 => {
                self.pcie_rx_reg[0] = addr;
                // Stock R03/R13: program RX0 CIDX immediately (`*(addr + 8) = 0x5FF`).
                hal.write32(addr.wrapping_add(8), 0x05FF);
            }
            EAGLE_RING_RX1 => self.pcie_rx_reg[1] = addr,
            EAGLE_RING_RX2 => {
                self.pcie_rx_reg[2] = addr;
                // Stock R03/R13: program RX2 CIDX immediately (`*(addr + 8) = 0x3FF`).
                hal.write32(addr.wrapping_add(8), 0x03FF);
            }
            EAGLE_RING_MSDU_PG0 => self.pcie_msdu_pg_reg[0] = addr,
            EAGLE_RING_MSDU_PG1 => self.pcie_msdu_pg_reg[1] = addr,
            EAGLE_RING_MSDU_PG2 => self.pcie_msdu_pg_reg[2] = addr,
            EAGLE_RING_IND_CMD0 => self.pcie_ind_cmd_reg[0] = addr,
            EAGLE_RING_IND_CMD1 => self.pcie_ind_cmd_reg[1] = addr,
            EAGLE_RING_TXDONE0 => self.pcie_txdone_reg[0] = addr,
            _ => return Err(MboxError::BadRing(ring as u32)),
        }
        Ok(1)
    }

    /// Stock R03/R13 ring 15 (`EAGLE_RING_ALL`) sentinel:
    /// atomically verifies `rx0`, `rx1/2`, `ind_cmd0`, `txdone0` are configured, then
    /// batch-writes `+8` CIDX registers for rings 5/6/7/8/10.
    fn pcie_cidx_batch_publish<H: MmioOps>(
        &mut self,
        hal: &H,
        arg0: u32,
    ) -> Result<u16, MboxError> {
        let rx0 = self.pcie_rx_reg[0];
        let rx1 = if self.pcie_rx_reg[2] != 0 {
            self.pcie_rx_reg[2]
        } else {
            self.pcie_rx_reg[1]
        };
        let ind0 = self.pcie_ind_cmd_reg[0];
        let txdone0 = self.pcie_txdone_reg[0];
        if rx0 == 0 || rx1 == 0 || ind0 == 0 || txdone0 == 0 {
            return Err(MboxError::BadHifAddr(arg0));
        }

        if self.pcie_msdu_pg_reg[0] != 0 {
            hal.write32(self.pcie_msdu_pg_reg[0].wrapping_add(8), 0x00FF);
        }
        if self.pcie_msdu_pg_reg[1] != 0 {
            hal.write32(self.pcie_msdu_pg_reg[1].wrapping_add(8), 0x01FF);
        }
        if self.pcie_msdu_pg_reg[2] != 0 {
            hal.write32(self.pcie_msdu_pg_reg[2].wrapping_add(8), 0x03FF);
        }
        hal.write32(ind0.wrapping_add(8), 0x05FF);
        let txdone_cidx = if self.txdone_desc_cnt[0] > 0 {
            self.txdone_desc_cnt[0] - 1
        } else {
            0x01FF
        };
        hal.write32(txdone0.wrapping_add(8), txdone_cidx);
        self.pcie_window_published = true;
        Ok(1)
    }

    /// Publish AN7581 PCIe 0/1/2 inbound windows using 29-bit masked SRAM bus addresses,
    /// mirroring stock R04 slot 19 (`SET_WAIT_TX_RING_PCIE_ADDR` ring 0 / 2).
    fn publish_pcie_inbound_windows<H: MmioOps>(&mut self, hal: &H) {
        let rx0 = self.sram.pcie_desc_base & EAGLE_BUS_ADDR_MASK;
        let rx1 = rx0.wrapping_add(EAGLE_RX0_WIN);
        let rx1_end = rx1.wrapping_add(EAGLE_RX1_WIN);

        match self.pcie_port_type {
            // port 0: PCIE0 = [rx0, rx1_end]
            0 => {
                hal.write32(PCIE0_WIN_BASE, rx0);
                hal.write32(PCIE0_WIN_END, rx1_end);
            }
            // port 1: PCIE1 = [rx0, rx1_end]
            1 => {
                hal.write32(PCIE1_WIN_BASE, rx0);
                hal.write32(PCIE1_WIN_END, rx1_end);
            }
            // port 2: band0 PCIE0=[rx0, rx1], band1 PCIE2=[rx1, rx1_end]
            2 => {
                hal.write32(PCIE0_WIN_BASE, rx0);
                hal.write32(PCIE0_WIN_END, rx1);
                hal.write32(PCIE2_WIN_BASE, rx1);
                hal.write32(PCIE2_WIN_END, rx1_end);
            }
            // port 3: band0 PCIE1=[rx0, rx1], band1 PCIE0=[rx1, rx1_end]
            _ => {
                hal.write32(PCIE1_WIN_BASE, rx0);
                hal.write32(PCIE1_WIN_END, rx1);
                hal.write32(PCIE0_WIN_BASE, rx1);
                hal.write32(PCIE0_WIN_END, rx1_end);
            }
        }
    }

    fn handle_set_desc<H: MmioOps>(
        &mut self,
        hal: &H,
        ring: u8,
        count: u32,
    ) -> Result<u16, MboxError> {
        if !eagle_gate_ring_ok(EagleGateOp::SetDesc, ring as u32) {
            return Err(MboxError::BadRing(ring as u32));
        }
        if count == 0 {
            return Err(MboxError::BadHifAddr(0));
        }
        match ring {
            EAGLE_RING_RX0 => {
                if count > EAGLE_RX0_MAX_ENTRIES {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.rx_desc_cnt[0] = count;
                self.init_rx_ring_descs(hal, 1, count);
            }
            EAGLE_RING_RX1 => {
                if count > EAGLE_RX1_MAX_ENTRIES {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.rx_desc_cnt[1] = count;
                self.init_rx_ring_descs(hal, 2, count);
            }
            EAGLE_RING_RX2 => {
                if count > EAGLE_RX1_MAX_ENTRIES {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.rx_desc_cnt[2] = count;
                self.init_rx_ring_descs(hal, 2, count);
            }
            EAGLE_RING_MSDU_PG0 => {
                if count > EAGLE_MSDU_PG_MAX_SIZES[0] {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.msdu_pg_desc_cnt[0] = count;
                self.init_msdu_pg_ring_descs(hal, 7, count);
            }
            EAGLE_RING_MSDU_PG1 => {
                if count > EAGLE_MSDU_PG_MAX_SIZES[1] {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.msdu_pg_desc_cnt[1] = count;
                self.init_msdu_pg_ring_descs(hal, 8, count);
            }
            EAGLE_RING_MSDU_PG2 => {
                if count > EAGLE_MSDU_PG_MAX_SIZES[2] {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.msdu_pg_desc_cnt[2] = count;
                self.init_msdu_pg_ring_descs(hal, 9, count);
            }
            EAGLE_RING_IND_CMD0 => {
                if count > EAGLE_RX0_MAX_ENTRIES {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.ind_cmd_desc_cnt[0] = count;
                let desc_base = eagle_ring_desc_base(self.sram.pcie_desc_base, 6);
                if desc_base != 0 {
                    let mut i = 0u32;
                    while i < count {
                        let d = desc_base.wrapping_add(i << 3);
                        hal.write32(d, 0);
                        hal.write32(d.wrapping_add(4), 0xE000_0000);
                        i += 1;
                    }
                }
            }
            EAGLE_RING_IND_CMD1 => {
                if count > EAGLE_RX0_MAX_ENTRIES {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.ind_cmd_desc_cnt[1] = count;
                let desc_base = eagle_ring_desc_base(self.sram.pcie_desc_base, 6);
                if desc_base != 0 {
                    let mut i = 0u32;
                    while i < count {
                        let d = desc_base.wrapping_add(i << 4);
                        hal.write32(d.wrapping_add(12), 0xF000_0000);
                        i += 1;
                    }
                }
            }
            EAGLE_RING_TXDONE0 => {
                if count > EAGLE_TXDONE_MAX_ENTRIES {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.txdone_desc_cnt[0] = count;
                self.init_txdone_ring_descs(hal, count);
            }
            _ => return Err(MboxError::BadRing(ring as u32)),
        }
        Ok(1)
    }

    fn init_rx_ring_descs<H: MmioOps>(&mut self, hal: &H, desc_id: u32, count: u32) {
        let desc_base = eagle_ring_desc_base(self.sram.pcie_desc_base, desc_id);
        if desc_base == 0 || self.rx_pkt_buf_base == 0 {
            return;
        }
        if !self.pools_initialized {
            self.init_hardware_pools(hal);
        }
        let mut i = 0u32;
        while i < count {
            let bid = match self.rx_bufid_pool.alloc_one_unlocked(hal) {
                Some(b) => b as u32,
                None => break,
            };
            let d = desc_base.wrapping_add(i << 4);
            let pkt = to_dma_phys(self.rx_pkt_buf_base.wrapping_add(bid << 11)).wrapping_add(192);
            hal.write32(d, pkt);
            hal.write32(d.wrapping_add(8), bid << 16);
            hal.write32(d.wrapping_add(12), 0);
            hal.write32(d.wrapping_add(4), 0x0700_0100);
            i += 1;
        }
    }

    fn init_msdu_pg_ring_descs<H: MmioOps>(&mut self, hal: &H, desc_id: u32, count: u32) {
        let desc_base = eagle_ring_desc_base(self.sram.pcie_desc_base, desc_id);
        let pg_base = if self.msdu_pg_pages_base != 0 {
            self.msdu_pg_pages_base
        } else {
            self.dram_ba_node_addr
        };
        if desc_base == 0 || pg_base == 0 {
            return;
        }
        if !self.pools_initialized {
            self.init_hardware_pools(hal);
        }
        let mut cursor = 0u32;
        let mut i = 0u32;
        while i < count {
            let pg_id = match self.msdu_pg_pool.alloc_one_unlocked(hal, &mut cursor) {
                Some(p) => p as u32,
                None => break,
            };
            let d = desc_base.wrapping_add(i << 4);
            let page_phys = to_dma_phys(pg_base.wrapping_add(pg_id << 7));
            hal.write32(d.wrapping_add(4), 0);
            hal.write32(d, page_phys);
            hal.write32(d.wrapping_add(8), pg_id << 16);
            hal.write32(d.wrapping_add(12), 0);
            hal.write32(d.wrapping_add(4), 0x0080_0100);
            i += 1;
        }
    }

    fn init_txdone_ring_descs<H: MmioOps>(&mut self, hal: &H, count: u32) {
        let desc_base = self.rx_ring_for_txdone_hw_base[0];
        if desc_base == 0 || self.rx_pkt_buf_base == 0 {
            return;
        }
        if !self.pools_initialized {
            self.init_hardware_pools(hal);
        }
        let mut i = 0u32;
        while i < count {
            let bid = match self.rx_bufid_pool.alloc_one_unlocked(hal) {
                Some(b) => b as u32,
                None => break,
            };
            let d = desc_base.wrapping_add(i << 4);
            let pkt = to_dma_phys(self.rx_pkt_buf_base.wrapping_add(bid << 11)).wrapping_add(192);
            hal.write32(d.wrapping_add(4), 0);
            hal.write32(d, pkt);
            hal.write32(d.wrapping_add(8), 0);
            hal.write32(d.wrapping_add(12), 0);
            hal.write32(d.wrapping_add(4), 0x0700_0100);
            i += 1;
        }
    }

    fn handle_set_tx_ring_pcie_addr<H: MmioOps>(
        &mut self,
        hal: &H,
        ring: u8,
        addr: u32,
    ) -> Result<u16, MboxError> {
        if !eagle_gate_ring_ok(EagleGateOp::TxRingPcie, ring as u32) {
            return Err(MboxError::BadRing(ring as u32));
        }
        if !hif_addr_valid(addr) {
            return Err(MboxError::BadHifAddr(addr));
        }
        if let Some(slot) = self.pcie_tx_ring_reg.get_mut(ring as usize) {
            *slot = addr;
        }
        if ring == 0 || ring == 2 {
            self.publish_pcie_inbound_windows(hal);
        }
        Ok(1)
    }

    fn handle_set_tx_buf_space_hw_base<H: MmioOps>(
        &mut self,
        hal: &H,
        ring: u8,
        addr: u32,
    ) -> Result<u16, MboxError> {
        if !eagle_gate_ring_ok(EagleGateOp::TxBufHw, ring as u32) {
            return Err(MboxError::BadRing(ring as u32));
        }
        if !eagle_dma_addr_in_range(addr) {
            return Err(MboxError::BadHifAddr(addr));
        }
        if let Some(slot) = self.tx_buf_space_hw_base.get_mut(ring as usize) {
            *slot = addr;
        }
        match ring {
            // Ring 0 / 2: TXD space base only (no destructive clear).
            0 | 2 => {}
            // Ring 5 / 6 / 7: clear 144 B header in every 256 B slot of band TX buffer space.
            5 | 6 | 7 => {
                let alias = (addr & 0x3FFF_FFFF) | 0x4000_0000;
                let slots = if ring == 5 {
                    EAGLE_TX_RING_ENTRIES[0]
                } else {
                    EAGLE_TX_RING_ENTRIES[1]
                };
                let words_per_slot = EAGLE_TX_BUF_CLEAR_BYTES >> 2;
                let mut s = 0u32;
                while s < slots {
                    let slot_base = alias.wrapping_add(s.wrapping_mul(EAGLE_TX_BUF_SLOT));
                    let mut w = 0u32;
                    while w < words_per_slot {
                        hal.write32(slot_base.wrapping_add(w << 2), 0);
                        w += 1;
                    }
                    s += 1;
                }
            }
            // Ring 10 / 12: initialize 512 x 16 B (0x2000 B) TX staging descriptor ring.
            10 | 12 => {
                let alias = (addr & 0x3FFF_FFFF) | 0x4000_0000;
                let total_words = 512u32 * 4;
                let mut w = 0u32;
                while w < total_words {
                    hal.write32(alias.wrapping_add(w << 2), 0);
                    w += 1;
                }
            }
            _ => {}
        }
        Ok(1)
    }

    fn handle_set_rx_ring_for_txdone_hw_base(
        &mut self,
        ring: u8,
        addr: u32,
    ) -> Result<u16, MboxError> {
        if !eagle_gate_ring_ok(EagleGateOp::RxTxdoneHw, ring as u32) {
            return Err(MboxError::BadRing(ring as u32));
        }
        if !eagle_dma_addr_in_range(addr) {
            return Err(MboxError::BadHifAddr(addr));
        }
        if let Some(slot) = self.rx_ring_for_txdone_hw_base.get_mut(ring as usize) {
            *slot = to_uncached(addr);
        }
        Ok(1)
    }

    fn handle_del_sta<H: MmioOps>(&mut self, hal: &H, arg0: u32) -> Result<u16, MboxError> {
        // Stock rule: `wcid = arg0 & 0x7FF`, `tid = (arg0 >> 11) & 0xF`,
        // reject `wcid >= 0x402 || tid > 8`.
        let wcid = (arg0 & 0x07FF) as u16;
        let tid = ((arg0 >> 11) & 0x0F) as u8;
        if (wcid as u32) >= EAGLE_ICV_ERR_WORDS || tid > 8 {
            return Err(MboxError::BadHifAddr(arg0));
        }
        let icv_addr = self.sram.icv_err_table.wrapping_add((wcid as u32) << 2);
        hal.write32(icv_addr, 0);
        let _ = emlsr_disarm_wcid(hal, &self.emlsr, wcid);
        self.ba_table.clear_wcid(wcid);
        self.del_sta_count = self.del_sta_count.wrapping_add(1);
        Ok(1)
    }

    fn handle_inode_txrx_reg<H: MmioOps>(
        &mut self,
        hal: &H,
        sub_id: u8,
        arg0: u32,
        arg1: u32,
    ) -> Result<u16, MboxError> {
        match sub_id {
            // id 0: direction/index in words[2], addr_elem_phys in words[3].
            0 => {
                if !eagle_dma_addr_in_range(arg1) {
                    return Err(MboxError::BadHifAddr(arg1));
                }
                let idx = arg0 as usize;
                let base = to_uncached(arg1);
                let slot = match self.rro_addr_elem_bases.get_mut(idx) {
                    Some(s) => s,
                    None => return Err(MboxError::BadHifAddr(arg0)),
                };
                *slot = base;
                let next_cnt = arg0.wrapping_add(1);
                if next_cnt > self.rro_addr_elem_count {
                    self.rro_addr_elem_count = next_cnt;
                }
                let mut i = 0u32;
                while i < 0x2000 {
                    let p = base.wrapping_add(i << 3);
                    hal.write32(p, 0);
                    hal.write32(p.wrapping_add(4), 0xFF00_0000);
                    i += 1;
                }
                Ok(1)
            }
            // id 1: RRO session table phys in words[3].
            1 => {
                if !eagle_dma_addr_in_range(arg1) {
                    return Err(MboxError::BadHifAddr(arg1));
                }
                let base = to_uncached(arg1);
                self.rro_session_tbl_base = base;
                let mut i = 0u32;
                while i < 0x400 {
                    let p = base.wrapping_add(i << 3);
                    hal.write32(p, 0);
                    hal.write32(p.wrapping_add(4), 0xFF00_0000);
                    i += 1;
                }
                Ok(1)
            }
            // id 2: Linux `mt7996_npu_tx_done_init` sends arg0=0 (optionally HIF ack_sn or arg1).
            2 => {
                if arg0 != 0 {
                    if !hif_addr_valid(arg0) {
                        return Err(MboxError::BadHifAddr(arg0));
                    }
                    self.pcie_ack_sn_reg = arg0;
                }
                if arg1 != 0 {
                    if !eagle_dma_addr_in_range(arg1) {
                        return Err(MboxError::BadHifAddr(arg1));
                    }
                    self.rro_particular_addr = arg1;
                }
                Ok(1)
            }
            // id 3: particular session_id in words[2], optional phys addr in words[3].
            3 => {
                if arg0 > EAGLE_RRO_PARTICULAR_SESSION {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                if arg1 != 0 {
                    if !eagle_dma_addr_in_range(arg1) {
                        return Err(MboxError::BadHifAddr(arg1));
                    }
                    self.rro_particular_addr = to_uncached(arg1);
                }
                self.rro_particular_session_id = arg0;
                let (base, off) = if arg0 == EAGLE_RRO_PARTICULAR_SESSION {
                    (self.rro_session_tbl_base, 0u32)
                } else {
                    let grp = (arg0 >> 3) as usize;
                    let b = self.rro_addr_elem_bases.get(grp).copied().unwrap_or(0);
                    (b, ((arg0 & 7) << 10) << 3)
                };
                if base != 0 {
                    let start = base.wrapping_add(off);
                    let mut i = 0u32;
                    while i < 0x400 {
                        hal.write8(start.wrapping_add(i << 3).wrapping_add(7), 0xFF);
                        i += 1;
                    }
                }
                Ok(1)
            }
            // id 4: `__mt7996_npu_hw_stop` stop hardware path.
            4 => {
                self.hw_stopped = true;
                Ok(1)
            }
            // id 5: RRO 3.1 explicitly unsupported on Eagle NPU (atomic reject).
            5 => Err(MboxError::BadRing(5)),
            // id 6: `__mt7996_npu_hw_stop` resume / reset stop state & reinit pools.
            6 => {
                self.hw_stopped = false;
                self.pools_initialized = false;
                self.init_hardware_pools(hal);
                Ok(1)
            }
            // id 7: finalize TX stage & bridge queue headers in SRAM and bootstrap pools.
            7 => {
                for qbase in [
                    self.sram.tx_stage_base[0],
                    self.sram.tx_stage_base[1],
                    self.sram.txq_base,
                    self.sram.mseg_base,
                    self.sram.host_in_base,
                    self.sram.host_out_base,
                ] {
                    if qbase != 0 {
                        hal.write32(qbase, 0);
                        hal.write32(qbase.wrapping_add(4), 0);
                    }
                }
                if !self.pools_initialized {
                    self.init_hardware_pools(hal);
                }
                self.hw_stopped = false;
                self.init_done = true;
                Ok(1)
            }
            // Extended host-config hooks (8=MSDU PG pages, 9/10=TDMA RX desc bases).
            8 => {
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.msdu_pg_pages_base = arg0;
                self.msdu_pg_pool.pages_base = arg0;
                Ok(1)
            }
            9 => {
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.tdma_rx_desc_base[0] = arg0;
                Ok(1)
            }
            10 => {
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.tdma_rx_desc_base[1] = arg0;
                Ok(1)
            }
            _ => Err(MboxError::BadRing(sub_id as u32)),
        }
    }
}
