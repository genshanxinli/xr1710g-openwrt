//! All 34 `WlanSetCmd` mailbox handlers with strict atomic gate validation.
//!
//! Every handler validates ring indices, HIF MMIO addresses, and DMA ranges
//! *before* mutating any field or issuing any MMIO write.

use npu_abi_spec::wifi::WlanSetCmd;
use npu_hal_iface::{CacheOps, MmioOps};
use npu_mbox_abi::{
    eagle_dma_addr_in_range, eagle_dma_addr_range_ok, eagle_gate_addr_ok, eagle_gate_ring_ok,
    EagleGateOp, MboxError,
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
    EAGLE_TX_BUF_CLEAR_BYTES, EAGLE_TX_BUF_SLOT, EAGLE_TX_RING_ENTRIES,
    EAGLE_TX_TOKEN_SRAM_SLOTS, PCIE0_WIN_BASE, PCIE0_WIN_END, PCIE1_WIN_BASE, PCIE1_WIN_END,
    PCIE2_WIN_BASE, PCIE2_WIN_END, TDMA_FC_CFG2, TDMA_RX_RING_DESCS,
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
    ///
    /// Preserves the `H: MmioOps` signature for existing callers (`WifiInitMboxAdapter`),
    /// while issuing a full `SeqCst` hardware memory fence (RV32I `fence rw, rw`, zero RV32A)
    /// after zeroing RRO tables before bumping `rro_tbl_gen`. Callers holding `CacheOps`
    /// can invoke [`Self::handle_set_with_cache`] to route the fence through `hal.fence_rw()`.
    pub fn handle_set<H: MmioOps>(
        &mut self,
        hal: &H,
        ifindex: u8,
        cmd: WlanSetCmd,
        words: &mut [u32],
    ) -> Result<u16, MboxError> {
        self.handle_set_inner(hal, ifindex, cmd, words, || {
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        })
    }

    /// Dispatch a single `WlanSetCmd` (`0..=33`) with explicit `CacheOps::fence_rw()` ordering
    /// after RRO address-element / session table initialization.
    pub fn handle_set_with_cache<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        ifindex: u8,
        cmd: WlanSetCmd,
        words: &mut [u32],
    ) -> Result<u16, MboxError> {
        self.handle_set_inner(hal, ifindex, cmd, words, || hal.fence_rw())
    }

    fn handle_set_inner<H: MmioOps, F: FnOnce()>(
        &mut self,
        hal: &H,
        ifindex: u8,
        cmd: WlanSetCmd,
        words: &mut [u32],
        fence_rw: F,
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
                self.init_tdma_tx_hw(hal);
                if self.tx_mode == npu_eagle_wifi::NpuTxMode::FullOffload
                    && self.tx_pkt_buf_base != 0
                    && !self.tdma_rx_initialized
                    && self.tdma_rx_desc_base[0] == 0
                {
                    self.init_tdma_rx_hw(hal);
                }
                self.hw_stopped = false;
                self.init_done = true;
                self.cfg_gen = self.cfg_gen.wrapping_add(1);
                self.reinit_gen = self.reinit_gen.wrapping_add(1);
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
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.driver_model = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
                Ok(1)
            }
            WlanSetCmd::WaitDelSta => self.handle_del_sta(hal, arg0),
            WlanSetCmd::WaitDramBaNodeAddr => {
                if !eagle_dma_addr_range_ok(arg0, npu_eagle_wifi::MSDU_PG_COUNT * 128) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                let phys = if arg0 >= 0x4000_0000 {
                    to_dma_phys(arg0)
                } else {
                    arg0
                };
                self.dram_ba_node_addr = phys;
                self.msdu_pg_pages_base = phys;
                self.msdu_pg_pool.pages_base = phys;
                Ok(1)
            }
            WlanSetCmd::WaitPktBufAddr => {
                if !eagle_dma_addr_range_ok(arg0, npu_eagle_wifi::RX_BUFID_COUNT * 2048) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.rx_pkt_buf_base = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitIsTestNoba => {
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.test_noba = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
                Ok(1)
            }
            WlanSetCmd::WaitFlushoneTimeout => {
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.flushone_timeout = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
                Ok(1)
            }
            WlanSetCmd::WaitFlushallTimeout => {
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.flushall_timeout = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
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
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.error_retry_times = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
                Ok(1)
            }
            WlanSetCmd::WaitBarInfo => match self.ba_table.apply_bar_info(ifindex, arg0) {
                Some(_) => Ok(1),
                None => Err(MboxError::BadHifAddr(arg0)),
            },
            WlanSetCmd::WaitFastFlag => {
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.fast_flag = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
                Ok(1)
            }
            WlanSetCmd::WaitNpuBand0Oncpu => {
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.band0_on_cpu = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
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
                let span = EAGLE_TX_RING_ENTRIES[if idx == 0 { 0 } else { 1 }] * 16;
                if !eagle_dma_addr_range_ok(arg0, span) {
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
                if !eagle_dma_addr_range_ok(arg0, EAGLE_TX_TOKEN_SRAM_SLOTS * 2048) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.tx_pkt_buf_base = arg0;
                Ok(1)
            }
            WlanSetCmd::WaitInodeTxrxRegAddr => {
                self.handle_inode_txrx_reg(hal, ifindex, arg0, arg1, fence_rw)
            }
            WlanSetCmd::WaitInodeDebugFlag => {
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.inode_debug_flag = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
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
                let was_stopped = self.hw_stopped;
                self.inode_stop_action = arg0;
                self.hw_stopped = arg0 != 0;
                if was_stopped && !self.hw_stopped && self.init_done {
                    self.cfg_gen = self.cfg_gen.wrapping_add(1);
                }
                Ok(1)
            }
            WlanSetCmd::WaitInodePcieSwap => {
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.pcie_swap = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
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
                // Handshake-compatibility no-op: recorded for diagnostics, no datapath consumer.
                self.hwnat_init = arg0;
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
                Ok(1)
            }
            WlanSetCmd::WaitArhtChipInfo => {
                // Mirror `ClankerNPU/npu_wifi_eagle.c:1334-1347`:
                // Full 10-word payload carries `phy_tx_gpio` in `words[9]` (0xFFFF_FFFF rejected)
                // and 6 chip-info words in `words[2..8]`. Short legacy messages (< 10 words)
                // validate `arg0 != 0` and populate available words.
                if words.len() >= 10 {
                    let gpio = words[9];
                    if gpio == 0xFFFF_FFFF {
                        return Err(MboxError::BadHifAddr(gpio));
                    }
                    self.arht_phy_tx_gpio = gpio;
                    let mut i = 0usize;
                    while i < 6 {
                        self.arht_chip_info_words[i] = words[2 + i];
                        i += 1;
                    }
                    self.arht_chip_info = words[2];
                    self.arht_valid = true;
                } else {
                    if arg0 == 0 {
                        return Err(MboxError::BadHifAddr(0));
                    }
                    self.arht_chip_info = arg0;
                    self.arht_chip_info_words = [0; 6];
                    let mut i = 0usize;
                    while i < 6 && (2 + i) < words.len() {
                        self.arht_chip_info_words[i] = words[2 + i];
                        i += 1;
                    }
                    self.arht_valid = true;
                }
                Ok(1)
            }
            WlanSetCmd::WaitTxBufCheckAddr => {
                // Handshake-compatibility no-op after DMA range validation (no datapath consumer).
                if !eagle_dma_addr_in_range(arg0) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.tx_buf_check_addr = to_uncached(arg0);
                self.ignored_compat_set_cmds = self.ignored_compat_set_cmds.wrapping_add(1);
                Ok(1)
            }
            WlanSetCmd::WaitTokenIdSize => {
                // Reject live re-sizing while datapath is active (prevents rebuilding
                // `tx_token_pool` underneath Hart 2 / Hart 3 in-flight TX tokens).
                if !self.hw_stopped && self.init_done {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                if arg0 < EAGLE_TOKEN_ID_MIN
                    || arg0 > EAGLE_TOKEN_ID_MAX
                    || arg0 > EAGLE_TX_TOKEN_SRAM_SLOTS
                {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.token_id_size = arg0;
                let normal_tokens = arg0;
                if self.tdma_rx_initialized && self.tx_pkt_buf_base != 0 {
                    let _ = self.rebuild_tx_token_pool_excluding_tdma_rx(hal, normal_tokens);
                } else {
                    let _ = self.tx_token_elastic.init_elastic(hal, normal_tokens);
                }
                self.init_tx_jumbo(hal);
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
        // Reject live ring descriptor reconfiguration while datapath is active
        // (prevents zeroing txq/mseg/RX/TXDONE descriptors underneath active Harts).
        if !self.hw_stopped && self.init_done {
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
                self.init_eagle_queues(hal, 0);
                self.init_rx_ring_descs(hal, 1, count);
            }
            EAGLE_RING_RX1 => {
                if count > EAGLE_RX1_MAX_ENTRIES {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.rx_desc_cnt[1] = count;
                self.init_eagle_queues(hal, 1);
                self.init_rx_ring_descs(hal, 2, count);
            }
            EAGLE_RING_RX2 => {
                if count > EAGLE_RX1_MAX_ENTRIES {
                    return Err(MboxError::BadHifAddr(count));
                }
                self.rx_desc_cnt[2] = count;
                self.init_eagle_queues(hal, 1);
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
        self.reinit_gen = self.reinit_gen.wrapping_add(1);
        if self.init_done {
            self.cfg_gen = self.cfg_gen.wrapping_add(1);
        }
        Ok(1)
    }

    fn init_eagle_queues<H: MmioOps>(&self, hal: &H, band: usize) {
        let b = band & 1;
        let txq = self.sram.txq_base[b];
        if txq != 0 {
            let mut i = 0u32;
            while i < npu_eagle_wifi::TXQ_RING_SIZE {
                let e = txq.wrapping_add((i << 3).wrapping_add(i << 2));
                hal.write32(e, 0xFFFF_FFFF);
                hal.write32(e.wrapping_add(4), 0);
                hal.write32(e.wrapping_add(8), 0);
                i += 1;
            }
        }
        let mseg = self.sram.mseg_base[b];
        if mseg != 0 {
            let mut i = 0u32;
            while i < npu_eagle_wifi::hart1_erxd::MSEG_RING_SIZE {
                let e = mseg.wrapping_add((i << 3).wrapping_add(i << 2));
                hal.write32(e, 0xFFFF_FFFF);
                hal.write32(e.wrapping_add(4), 0);
                hal.write32(e.wrapping_add(8), 0);
                i += 1;
            }
        }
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
            hal.write32(d.wrapping_add(4), 0);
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
            // Cold-boot WFDMA0 may prefetch TXDONE descriptors and write TXFREE events
            // into these buffers before we arm them. Stamp the `0xFFFF_FFFF` sentinel
            // into the 192-B headroom header so any prefetched slot MT7996E did NOT DMA
            // into deterministically reads `hdr == 0xFFFF_FFFF` (safely skipped and
            // rearmed by Hart3) even after previous RX traffic left stale tokens in the
            // buffer. Fence the stamp before arming `d+4` so MT7996E can never race the
            // write and have a real report header overwritten.
            hal.write32(
                to_uncached(self.rx_pkt_buf_base)
                    .wrapping_add(bid << 11)
                    .wrapping_add(192),
                0xFFFF_FFFF,
            );
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            hal.write32(d.wrapping_add(4), 0);
            hal.write32(d, pkt);
            hal.write32(d.wrapping_add(8), 0);
            hal.write32(d.wrapping_add(12), 0);
            hal.write32(d.wrapping_add(4), 0x0700_0100);
            if self.sram.txdone_ids_base != 0 {
                hal.write16(self.sram.txdone_ids_base.wrapping_add(i << 1), bid as u16);
            }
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
        if ring == 0 || ring == 1 || ring == 2 {
            self.tx_ring_cpu_idx[if ring == 0 { 0 } else { 1 }] = 0;
            npu_eagle_wifi::reset_live_tx_cidx();
            // Hart 2's authoritative `etxf.tx_cidx` must reset on ring base reprogramming.
            self.reinit_gen = self.reinit_gen.wrapping_add(1);
            if self.init_done {
                self.cfg_gen = self.cfg_gen.wrapping_add(1);
            }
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
        let span = match ring {
            0 | 5 => EAGLE_TX_RING_ENTRIES[0] * EAGLE_TX_BUF_SLOT,
            1 | 2 | 6 | 7 => EAGLE_TX_RING_ENTRIES[1] * EAGLE_TX_BUF_SLOT,
            // Rings 10/11/12 use the fixed 512-entry SRAM TX staging rings.
            10 | 11 | 12 => 512 * EAGLE_TX_BUF_SLOT,
            _ => 4,
        };
        if !eagle_dma_addr_range_ok(addr, span) {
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
            // Ring 10 / 11 / 12: initialize SRAM 512 x 16 B TX staging descriptor ring
            // (`ClankerNPU/npu_wifi_eagle.c:494-506`: Ring 10 = band 0, Ring 11/12 = band 1,
            // supporting both MT7992 Band 1 Ring 11 and MT7996 Band 2 Ring 12).
            10 | 11 | 12 => {
                let band = if ring == 10 { 0usize } else { 1usize };
                let desc = self.sram.tx_stage_base[band];
                if desc != 0 {
                    let mut buf = if addr >= 0x4000_0000 {
                        to_dma_phys(addr)
                    } else {
                        addr
                    };
                    let mut i = 0u32;
                    while i < 512 {
                        let e = desc.wrapping_add(i << 4);
                        hal.write32(e, buf);
                        hal.write32(e.wrapping_add(4), 0);
                        hal.write32(e.wrapping_add(8), 0);
                        hal.write32(e.wrapping_add(12), 0);
                        buf = buf.wrapping_add(EAGLE_TX_BUF_SLOT);
                        i += 1;
                    }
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
        if !eagle_dma_addr_range_ok(addr, EAGLE_TXDONE_MAX_ENTRIES * 16) {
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
        if self.sram.sta_q41_base != 0 {
            npu_qos_aqm::StaQEngine::reset_sta(hal, self.sram.sta_q41_base, wcid);
        }
        self.del_sta_count = self.del_sta_count.wrapping_add(1);
        Ok(1)
    }

    fn handle_inode_txrx_reg<H: MmioOps, F: FnOnce()>(
        &mut self,
        hal: &H,
        sub_id: u8,
        arg0: u32,
        arg1: u32,
        fence_rw: F,
    ) -> Result<u16, MboxError> {
        match sub_id {
            // id 0: direction/index in words[2], addr_elem_phys in words[3].
            0 => {
                if !eagle_dma_addr_range_ok(arg1, 0x2000 * 8) {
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
                fence_rw();
                self.rro_tbl_gen = self.rro_tbl_gen.wrapping_add(1);
                Ok(1)
            }
            // id 1: RRO session table phys in words[3].
            1 => {
                if !eagle_dma_addr_range_ok(arg1, 0x400 * 8) {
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
                fence_rw();
                self.rro_tbl_gen = self.rro_tbl_gen.wrapping_add(1);
                Ok(1)
            }
            // id 2: Linux `mt7996_npu_tx_done_init` sends arg0=0 (optionally HIF ack_sn or arg1).
            // ClankerNPU `npu_wifi_eagle.c:342-350`: enable TDMA flow control & clear icv_err_table.
            2 => {
                if arg0 != 0 {
                    if !hif_addr_valid(arg0) {
                        return Err(MboxError::BadHifAddr(arg0));
                    }
                    self.pcie_ack_sn_reg = arg0;
                }
                if arg1 != 0 {
                    if !eagle_dma_addr_range_ok(arg1, 0x400 * 8) {
                        return Err(MboxError::BadHifAddr(arg1));
                    }
                    self.rro_particular_addr = to_uncached(arg1);
                }
                let was_stopped = self.hw_stopped;
                hal.write32(TDMA_FC_CFG2, 3);
                self.hw_stopped = false;
                if was_stopped && self.init_done {
                    self.cfg_gen = self.cfg_gen.wrapping_add(1);
                }
                if self.sram.icv_err_table != 0 {
                    let mut i = 0u32;
                    while i < EAGLE_ICV_ERR_WORDS {
                        hal.write32(self.sram.icv_err_table.wrapping_add(i << 2), 0);
                        i += 1;
                    }
                }
                Ok(1)
            }
            // id 3: particular session_id in words[2], optional phys addr in words[3].
            3 => {
                if arg0 > EAGLE_RRO_PARTICULAR_SESSION {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                if arg1 != 0 {
                    if !eagle_dma_addr_range_ok(arg1, 0x400 * 8) {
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
            // id 4: `mt7996_npu_hw_stop` stop hardware path (`npu_wifi_eagle.c:368-376`).
            4 => {
                self.hw_stopped = true;
                hal.write32(TDMA_FC_CFG2, 0);
                Ok(1)
            }
            // id 5: RRO 3.1 explicitly unsupported on Eagle NPU (atomic reject).
            5 => Err(MboxError::BadRing(5)),
            // id 6: `mt7996_npu_hw_stop` post-drain pool & counter reset (`npu_wifi_eagle.c:385-399`).
            // MUST keep `hw_stopped = true` and `init_done = false` so datapath Harts stay quiet
            // while MT7996 performs L1 SER chip reset; subsequent `__mt7996_npu_hw_init` (id 2/7)
            // reactivates the datapath. Idempotently clears shared SRAM queues (`txq`/`mseg`),
            // TX staging metadata (preserving `+0` DRAM TXD ptrs), and `tx_buf_state` (type 28).
            6 => {
                self.hw_stopped = true;
                self.init_done = false;
                self.counters = crate::context::RuntimeCounters::default();
                self.init_eagle_queues(hal, 0);
                self.init_eagle_queues(hal, 1);
                let mut band = 0usize;
                while band < 2 {
                    let stage = self.sram.tx_stage_base[band];
                    if stage != 0 {
                        let mut i = 0u32;
                        while i < 512 {
                            let e = stage.wrapping_add(i << 4);
                            hal.write32(e.wrapping_add(4), 0);
                            hal.write32(e.wrapping_add(8), 0);
                            hal.write32(e.wrapping_add(12), 0);
                            i += 1;
                        }
                    }
                    band += 1;
                }
                if self.sram.tx_buf_state_base != 0 {
                    let words = EAGLE_TX_TOKEN_SRAM_SLOTS >> 1;
                    let mut i = 0u32;
                    while i < words {
                        hal.write32(self.sram.tx_buf_state_base.wrapping_add(i << 2), 0);
                        i += 1;
                    }
                }
                self.pools_initialized = false;
                self.init_hardware_pools(hal);
                self.reinit_gen = self.reinit_gen.wrapping_add(1);
                Ok(1)
            }
            // id 7: finalize TX/RX datapath active state (preserve initialized SRAM staging/txq rings).
            7 => {
                if !self.pools_initialized {
                    self.init_hardware_pools(hal);
                }
                self.init_tdma_tx_hw(hal);
                if self.tx_mode == npu_eagle_wifi::NpuTxMode::FullOffload
                    && self.tx_pkt_buf_base != 0
                    && !self.tdma_rx_initialized
                    && self.tdma_rx_desc_base[0] == 0
                {
                    self.init_tdma_rx_hw(hal);
                }
                self.hw_stopped = false;
                self.init_done = true;
                self.cfg_gen = self.cfg_gen.wrapping_add(1);
                self.reinit_gen = self.reinit_gen.wrapping_add(1);
                Ok(1)
            }
            // Extended host-config hooks (8=MSDU PG pages, 9/10=TDMA RX desc bases).
            8 => {
                if !eagle_dma_addr_range_ok(arg0, npu_eagle_wifi::MSDU_PG_COUNT * 128) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                let phys = to_dma_phys(arg0);
                self.msdu_pg_pages_base = phys;
                self.msdu_pg_pool.pages_base = phys;
                Ok(1)
            }
            9 => {
                if !eagle_dma_addr_range_ok(arg0, TDMA_RX_RING_DESCS * 32) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.tdma_rx_desc_base[0] = (arg0 & 0x3FFF_FFFF) | 0x4000_0000;
                Ok(1)
            }
            10 => {
                if !eagle_dma_addr_range_ok(arg0, TDMA_RX_RING_DESCS * 32) {
                    return Err(MboxError::BadHifAddr(arg0));
                }
                self.tdma_rx_desc_base[1] = (arg0 & 0x3FFF_FFFF) | 0x4000_0000;
                Ok(1)
            }
            _ => Err(MboxError::BadRing(sub_id as u32)),
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use core::cell::Cell;
    use std::collections::BTreeMap;

    struct CountingCacheHal {
        writes: Cell<u32>,
        fences: Cell<u32>,
        writes_at_last_fence: Cell<u32>,
    }

    impl CountingCacheHal {
        const fn new() -> Self {
            Self {
                writes: Cell::new(0),
                fences: Cell::new(0),
                writes_at_last_fence: Cell::new(0),
            }
        }
    }

    struct MemHal {
        mem: core::cell::RefCell<BTreeMap<u32, u8>>,
    }

    impl MemHal {
        fn new() -> Self {
            Self {
                mem: core::cell::RefCell::new(BTreeMap::new()),
            }
        }
    }

    impl MmioOps for MemHal {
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
        }
    }

    impl MmioOps for CountingCacheHal {
        fn read32(&self, _addr: u32) -> u32 {
            0
        }
        fn write32(&self, _addr: u32, _val: u32) {
            self.writes.set(self.writes.get().wrapping_add(1));
        }
    }

    impl CacheOps for CountingCacheHal {
        fn fence_rw(&self) {
            self.fences.set(self.fences.get().wrapping_add(1));
            self.writes_at_last_fence.set(self.writes.get());
        }
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    #[test]
    fn handle_set_desc_rejects_when_active_and_allows_when_stopped() {
        let hal = CountingCacheHal::new();
        let mut ctx = WifiInitContext::new();
        let mut w_desc = [0, 0, 512, 0];

        // Allowed before init_done.
        assert_eq!(ctx.handle_set(&hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, &mut w_desc), Ok(1));
        assert_eq!(ctx.rx_desc_cnt[0], 512);

        // Activate datapath (init_done = true, hw_stopped = false).
        let mut w_init = [0, 0, 0, 0];
        assert_eq!(ctx.handle_set(&hal, 7, WlanSetCmd::WaitInodeTxrxRegAddr, &mut w_init), Ok(1));
        assert!(ctx.init_done && !ctx.hw_stopped);

        // Live WaitDesc while active must be rejected without mutating rx_desc_cnt or cfg_gen.
        let gen_before = ctx.cfg_gen;
        let reinit_before = ctx.reinit_gen;
        let mut w_desc_new = [0, 0, 1024, 0];
        assert_eq!(
            ctx.handle_set(&hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, &mut w_desc_new),
            Err(MboxError::BadRing(EAGLE_RING_RX0 as u32))
        );
        assert_eq!(ctx.rx_desc_cnt[0], 512);
        assert_eq!(ctx.cfg_gen, gen_before);
        assert_eq!(ctx.reinit_gen, reinit_before);

        // Stop datapath (sub_id = 4) -> WaitDesc is now allowed and bumps cfg_gen/reinit_gen.
        assert_eq!(ctx.handle_set(&hal, 4, WlanSetCmd::WaitInodeTxrxRegAddr, &mut w_init), Ok(1));
        assert!(ctx.hw_stopped);
        assert_eq!(
            ctx.handle_set(&hal, EAGLE_RING_RX0, WlanSetCmd::WaitDesc, &mut w_desc_new),
            Ok(1)
        );
        assert_eq!(ctx.rx_desc_cnt[0], 1024);
        assert_eq!(ctx.cfg_gen, gen_before.wrapping_add(1));
        assert_eq!(ctx.reinit_gen, reinit_before.wrapping_add(1));
    }

    #[test]
    fn sub_id_8_normalizes_msdu_pg_pages_base_to_dma_phys() {
        let hal = CountingCacheHal::new();
        let mut ctx = WifiInitContext::new();

        // Uncached host DRAM alias (0x4500_0000) -> normalized to 0x8500_0000.
        let mut w_uncached = [0, 0, 0x4500_0000, 0];
        assert_eq!(
            ctx.handle_set(&hal, 8, WlanSetCmd::WaitInodeTxrxRegAddr, &mut w_uncached),
            Ok(1)
        );
        assert_eq!(ctx.msdu_pg_pages_base, 0x8500_0000);
        assert_eq!(ctx.msdu_pg_pool.pages_base, 0x8500_0000);

        // Cached host DRAM phys (0x8600_0000) -> stays 0x8600_0000.
        let mut w_cached = [0, 0, 0x8600_0000, 0];
        assert_eq!(
            ctx.handle_set(&hal, 8, WlanSetCmd::WaitInodeTxrxRegAddr, &mut w_cached),
            Ok(1)
        );
        assert_eq!(ctx.msdu_pg_pages_base, 0x8600_0000);
        assert_eq!(ctx.msdu_pg_pool.pages_base, 0x8600_0000);
    }

    #[test]
    fn rro_addr_elem_and_session_tbl_clear_issues_fence_rw_after_all_writes() {
        let hal = CountingCacheHal::new();
        let mut ctx = WifiInitContext::new();

        let mut w_elem = [0, 0, 0, 0x8500_0000];
        assert_eq!(
            ctx.handle_set_with_cache(&hal, 0, WlanSetCmd::WaitInodeTxrxRegAddr, &mut w_elem),
            Ok(1)
        );
        assert_eq!(hal.fences.get(), 1);
        assert_eq!(hal.writes.get(), 0x2000 * 2);
        assert_eq!(hal.writes_at_last_fence.get(), 0x2000 * 2);
        assert_eq!(ctx.rro_tbl_gen, 1);

        let mut w_sess = [0, 0, 0, 0x8510_0000];
        assert_eq!(
            ctx.handle_set_with_cache(&hal, 1, WlanSetCmd::WaitInodeTxrxRegAddr, &mut w_sess),
            Ok(1)
        );
        assert_eq!(hal.fences.get(), 2);
        assert_eq!(hal.writes.get(), (0x2000 + 0x400) * 2);
        assert_eq!(hal.writes_at_last_fence.get(), (0x2000 + 0x400) * 2);
        assert_eq!(ctx.rro_tbl_gen, 2);
    }

    #[test]
    fn init_txdone_ring_descs_stamps_ffff_sentinel_into_unwritten_slots() {
        let hal = MemHal::new();
        let mut ctx = WifiInitContext::new();

        let mut w = [0, 0, 0x4600_0000, 0];
        assert_eq!(
            ctx.handle_set(&hal, 0, WlanSetCmd::WaitRxRingForTxdoneHwBase, &mut w),
            Ok(1)
        );
        // Cached host DRAM base exercises `to_uncached` alias mapping; uncached base
        // (real Linux handshake value) must map to the same sentinel address.
        let mut next_bid = 0u32;
        for base in [0x8700_0000u32, 0x4700_0000] {
            let mut w_pkt = [0, 0, base, 0];
            assert_eq!(
                ctx.handle_set(&hal, 0, WlanSetCmd::WaitPktBufAddr, &mut w_pkt),
                Ok(1)
            );
            let mut w_desc = [0, 0, 4, 0];
            assert_eq!(
                ctx.handle_set(
                    &hal,
                    EAGLE_RING_TXDONE0,
                    WlanSetCmd::WaitDesc,
                    &mut w_desc
                ),
                Ok(1)
            );
            // Every initialized slot header must read the sentinel at the uncached
            // alias, and the descriptor must point at the same 192-B headroom.
            for i in 0..4u32 {
                let bid = next_bid + i; // rx_bufid_pool allocates 0..8 in order
                let hdr = to_uncached(base)
                    .wrapping_add(bid << 11)
                    .wrapping_add(192);
                assert_eq!(hal.read32(hdr), 0xFFFF_FFFF, "slot {bid} sentinel");
                let d = 0x4600_0000u32 + (i << 4);
                let pkt = to_dma_phys(base.wrapping_add(bid << 11)).wrapping_add(192);
                assert_eq!(hal.read32(d), pkt);
                assert_eq!(hal.read32(d + 4), 0x0700_0100);
                assert_eq!(
                    hal.read16(ctx.sram.txdone_ids_base + (i << 1)),
                    bid as u16
                );
            }
            next_bid += 4;
        }
    }

    #[test]
    fn ignored_compat_set_cmds_is_observable_via_wait_npu_info() {
        let hal = CountingCacheHal::new();
        let mut ctx = WifiInitContext::new();
        let mut set_words = [0u32; 4];
        let _ = ctx.handle_set(&hal, 0, WlanSetCmd::WaitDriverModel, &mut set_words);
        let _ = ctx.handle_set(&hal, 0, WlanSetCmd::WaitFastFlag, &mut set_words);
        assert_eq!(ctx.ignored_compat_set_cmds, 2);

        let mut get_words = [0u32; 4];
        let ret = ctx
            .handle_get(&hal, 4, npu_abi_spec::wifi::WlanGetCmd::WaitNpuInfo, &mut get_words)
            .unwrap();
        assert_eq!(ret, 1);
        assert_eq!(get_words[2], 2);
    }
}
