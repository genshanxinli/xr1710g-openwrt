//! Core Eagle Wi-Fi initialization context, hardware pool bootstrap,
//! 4-Hart configuration builders, and `WifiMboxHandler` adapter.

use npu_abi_spec::wifi::{WlanGetCmd, WlanSetCmd};
use npu_eagle_wifi::{
    Ec3lConfig, EmlsrTable, ErflConfig, ErxdConfig, EtxfConfig, MsduPgPool, NpuTxMode,
    RxBufIdPool, TxTokenPool, MSDU_PG_COUNT, TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1,
    TX_JUMBO_FIRST, TX_TOKEN_COUNT,
};
use npu_hal_iface::{HifMmioBase, MmioOps};
use npu_mbox_abi::{MboxError, MboxState, WifiMboxDispatcher, WifiMboxHandler};
use npu_qos_aqm::{AqmCtl, StaQMode};

use crate::handlers_set::to_uncached;
use crate::runtime_tables::{emlsr_update_slot, ApmControlState, BaWinTable};
use crate::sram_layout::{
    eagle_ring_desc_base, EagleSramMap, EAGLE_NPU_VERSION, EAGLE_RRO_ADDR_ELEM_SLOTS,
    EAGLE_RRO_MAX_SESSION, EAGLE_RRO_PARTICULAR_SESSION, EAGLE_TOKEN_ID_MAX,
    RX_BUFID_SRAM_CAPACITY,
};

pub const HIF0_MMIO_BASE: u32 = 0x2000_0000;
pub const HIF1_MMIO_BASE: u32 = 0x2800_0000;
/// `MT_RRO_ACK_SN_CTRL` (`MT_RRO_TOP(0x50)`) minus `MT_RRO_IND_CMD_RING` (`MT_RRO_TOP(0x40)`).
pub const DEFAULT_ACK_SN_DELTA: u32 = 0x0010;
pub const MSDU_PG_BITMAP_WORDS: u32 = MSDU_PG_COUNT >> 5;
pub const EAGLE_NPU_SUPPORT_MAP: u32 = 0x0000_001F;

#[derive(Copy, Clone, Debug)]
pub struct EagleHartConfigs {
    pub erxd: ErxdConfig,
    pub etxf: EtxfConfig,
    pub ec3l: Ec3lConfig,
    pub erfl: ErflConfig,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeCounters {
    pub rx_pkts: [u32; 3],
    pub tx_pkts: [u32; 3],
    pub drop_pkts: [u32; 3],
    pub last_rate: [u32; 3],
    pub dbg_word: [u32; 3],
    pub wcid_dbg_word: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct WifiInitContext {
    pub sram: EagleSramMap,
    pub tx_mode: NpuTxMode,
    pub emlsr: EmlsrTable,
    pub ba_table: BaWinTable,
    pub apm: ApmControlState,
    pub counters: RuntimeCounters,

    pub pcie_rx_reg: [u32; 3],
    pub pcie_msdu_pg_reg: [u32; 3],
    pub pcie_ind_cmd_reg: [u32; 2],
    pub pcie_txdone_reg: [u32; 2],
    pub pcie_tx_ring_reg: [u32; 4],
    pub pcie_ack_sn_reg: u32,
    pub pcie_port_type: u32,
    pub pcie_state: [u32; 3],
    pub pcie_swap: u32,
    pub pcie_window_published: bool,

    pub rx_desc_cnt: [u32; 3],
    pub msdu_pg_desc_cnt: [u32; 3],
    pub ind_cmd_desc_cnt: [u32; 2],
    pub txdone_desc_cnt: [u32; 2],
    pub tx_ring_desc_cnt: [u32; 4],

    pub rx_pkt_buf_base: u32,
    pub tx_pkt_buf_base: u32,
    pub tx_buf_space_hw_base: [u32; 16],
    pub rx_ring_for_txdone_hw_base: [u32; 8],
    pub tx_desc_hw_base: [u32; 4],
    pub dram_ba_node_addr: u32,
    pub rro_session_tbl_base: u32,
    pub rro_particular_addr: u32,
    pub rro_particular_session_id: u32,
    pub rro_addr_elem_bases: [u32; EAGLE_RRO_ADDR_ELEM_SLOTS],
    pub rro_addr_elem_count: u32,
    pub msdu_pg_pages_base: u32,
    pub tdma_rx_desc_base: [u32; 2],
    pub tx_buf_check_addr: u32,
    pub mdc_lock_addr: u32,

    pub npu_version: u32,
    pub token_id_size: u32,
    pub arht_chip_info: u32,
    pub driver_model: u32,
    pub fast_flag: u32,
    pub band0_on_cpu: u32,
    pub tran_to_cpu: u32,
    pub force_to_cpu: u32,
    pub test_noba: u32,
    pub flushone_timeout: u32,
    pub flushall_timeout: u32,
    pub error_retry_times: u32,
    pub inode_debug_flag: u32,
    pub inode_stop_action: u32,
    pub hwnat_init: u32,
    pub hw_stopped: bool,
    pub init_done: bool,
    pub pools_initialized: bool,
    pub del_sta_count: u32,

    pub rx_bufid_pool: RxBufIdPool,
    pub tx_token_pool: TxTokenPool,
    pub msdu_pg_pool: MsduPgPool,
}

impl WifiInitContext {
    pub const fn new() -> Self {
        Self::with_sram_map(EagleSramMap::default_an7581())
    }

    pub const fn with_sram_map(sram: EagleSramMap) -> Self {
        Self {
            sram,
            tx_mode: NpuTxMode::FullOffload,
            emlsr: EmlsrTable::default_hw(),
            ba_table: BaWinTable::new(),
            apm: ApmControlState::new(),
            counters: RuntimeCounters {
                rx_pkts: [0; 3],
                tx_pkts: [0; 3],
                drop_pkts: [0; 3],
                last_rate: [0; 3],
                dbg_word: [0; 3],
                wcid_dbg_word: 0,
            },
            pcie_rx_reg: [0; 3],
            pcie_msdu_pg_reg: [0; 3],
            pcie_ind_cmd_reg: [0; 2],
            pcie_txdone_reg: [0; 2],
            pcie_tx_ring_reg: [0; 4],
            pcie_ack_sn_reg: 0,
            pcie_port_type: 0,
            pcie_state: [0; 3],
            pcie_swap: 0,
            pcie_window_published: false,
            rx_desc_cnt: [0; 3],
            msdu_pg_desc_cnt: [0; 3],
            ind_cmd_desc_cnt: [0; 2],
            txdone_desc_cnt: [0; 2],
            tx_ring_desc_cnt: [0; 4],
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            tx_buf_space_hw_base: [0; 16],
            rx_ring_for_txdone_hw_base: [0; 8],
            tx_desc_hw_base: [0; 4],
            dram_ba_node_addr: 0,
            rro_session_tbl_base: 0,
            rro_particular_addr: 0,
            rro_particular_session_id: 0,
            rro_addr_elem_bases: [0; EAGLE_RRO_ADDR_ELEM_SLOTS],
            rro_addr_elem_count: 0,
            msdu_pg_pages_base: 0,
            tdma_rx_desc_base: [0; 2],
            tx_buf_check_addr: 0,
            mdc_lock_addr: 0,
            npu_version: EAGLE_NPU_VERSION,
            token_id_size: TX_TOKEN_COUNT,
            arht_chip_info: 0,
            driver_model: 0,
            fast_flag: 0,
            band0_on_cpu: 0,
            tran_to_cpu: 0,
            force_to_cpu: 0,
            test_noba: 0,
            flushone_timeout: 0,
            flushall_timeout: 0,
            error_retry_times: 0,
            inode_debug_flag: 0,
            inode_stop_action: 0,
            hwnat_init: 0,
            hw_stopped: false,
            init_done: false,
            pools_initialized: false,
            del_sta_count: 0,
            rx_bufid_pool: RxBufIdPool::new(sram.rx_bufid_pool_base, RX_BUFID_SRAM_CAPACITY),
            tx_token_pool: TxTokenPool::new(
                sram.tx_token_pool_base,
                TX_JUMBO_FIRST as u32,
                sram.tx_jumbo_stack_base,
            ),
            msdu_pg_pool: MsduPgPool::new(sram.msdu_pg_bitmap_base, 0, MSDU_PG_BITMAP_WORDS),
        }
    }

    pub fn set_tx_mode(&mut self, mode: NpuTxMode) {
        self.tx_mode = mode;
    }

    pub fn set_runtime_counters(&mut self, counters: RuntimeCounters) {
        self.counters = counters;
    }

    pub fn init_hardware_pools<H: MmioOps>(&mut self, hal: &H) {
        let normal_tokens = if self.token_id_size > (TX_JUMBO_FIRST as u32) || self.token_id_size == 0
        {
            TX_JUMBO_FIRST as u32
        } else {
            self.token_id_size
        };
        self.rx_bufid_pool.init(hal, RX_BUFID_SRAM_CAPACITY);
        self.tx_token_pool.init(hal, normal_tokens);
        self.tx_token_pool.init_jumbo(hal);
        self.msdu_pg_pool.pages_base = self.msdu_pg_pages_base;
        self.msdu_pg_pool.init(hal);
        self.pools_initialized = true;
    }

    pub fn update_emlsr_slot<H: MmioOps>(
        &mut self,
        hal: &H,
        wcid: u16,
        slot: u8,
        host_ctl: u32,
        host_meta: u32,
        host_ba_epoch: u32,
        host_ba_state: u32,
    ) -> bool {
        emlsr_update_slot(
            hal,
            &self.emlsr,
            wcid,
            slot,
            host_ctl,
            host_meta,
            host_ba_epoch,
            host_ba_state,
        )
    }

    pub fn update_apm_aqm<H: MmioOps>(
        &mut self,
        hal: &H,
        raw_ctl: u32,
        mode: StaQMode,
        write_mib: bool,
    ) -> AqmCtl {
        self.apm.apply_aqm_ctl(hal, raw_ctl, mode, write_mib)
    }

    #[inline]
    pub(crate) fn hif_base_for(addr: u32) -> Option<(HifMmioBase, u32)> {
        if addr >= HIF1_MMIO_BASE {
            let base = HifMmioBase::new(1, HIF1_MMIO_BASE)?;
            Some((base, addr.wrapping_sub(HIF1_MMIO_BASE)))
        } else {
            let base = HifMmioBase::new(0, HIF0_MMIO_BASE)?;
            Some((base, addr.wrapping_sub(HIF0_MMIO_BASE)))
        }
    }

    pub fn build_erxd_config(&self) -> Option<ErxdConfig> {
        let ind_reg = self.pcie_ind_cmd_reg[0];
        if ind_reg == 0 || self.rro_session_tbl_base == 0 {
            return None;
        }
        let (hif_base, ind_off) = Self::hif_base_for(ind_reg)?;
        // Host provides `MT_RRO_ACK_SN_CTRL` via `WaitTxRingPcieAddr` ring 3.
        let ack_reg = if self.pcie_tx_ring_reg[3] != 0 {
            self.pcie_tx_ring_reg[3]
        } else if self.pcie_ack_sn_reg != 0 {
            self.pcie_ack_sn_reg
        } else {
            ind_reg.wrapping_add(DEFAULT_ACK_SN_DELTA)
        };
        Some(ErxdConfig {
            hif_base,
            // Hart1 kicks `ind_cmd` CIDX doorbell at `ind_base + 8`.
            ind_cmd_kick_off: ind_off.wrapping_add(8),
            ack_sn_off: ack_reg.wrapping_sub(hif_base.addr()),
            ind_cmd_ring_base: eagle_ring_desc_base(self.sram.pcie_desc_base, 6),
            session_tbl_base: to_uncached(self.rro_session_tbl_base),
            txq_base: self.sram.txq_base,
            mseg_base: self.sram.mseg_base,
        })
    }

    pub fn build_etxf_config(&self) -> Option<EtxfConfig> {
        let tx0_reg = self.pcie_tx_ring_reg[0];
        let tx1_reg = if self.pcie_tx_ring_reg[2] != 0 {
            self.pcie_tx_ring_reg[2]
        } else {
            self.pcie_tx_ring_reg[1]
        };
        if tx0_reg == 0 || tx1_reg == 0 {
            return None;
        }
        let (hif_base, tx0_off) = Self::hif_base_for(tx0_reg)?;
        // `eagle_txd_space` originates from `WaitTxBufSpaceHwBase` ring 0 (or ring 2),
        // NOT `WaitTxPktBufAddr` (which is the packet buffer pool).
        let txd_pool = if self.tx_buf_space_hw_base[0] != 0 {
            to_uncached(self.tx_buf_space_hw_base[0])
        } else {
            to_uncached(self.tx_buf_space_hw_base[2])
        };
        if txd_pool == 0 {
            return None;
        }
        let buf_pg0 = if self.tx_buf_space_hw_base[5] != 0 {
            to_uncached(self.tx_buf_space_hw_base[5])
        } else {
            txd_pool
        };
        let buf_pg1 = if self.tx_buf_space_hw_base[7] != 0 {
            to_uncached(self.tx_buf_space_hw_base[7])
        } else if self.tx_buf_space_hw_base[2] != 0 {
            to_uncached(self.tx_buf_space_hw_base[2])
        } else {
            txd_pool
        };
        let tx1_off = tx1_reg.checked_sub(hif_base.addr()).unwrap_or(u32::MAX);
        Some(EtxfConfig {
            mode: self.tx_mode,
            hif_base,
            tx_ring_reg_off: [tx0_off, tx1_off],
            tx_ring_desc_base: [
                eagle_ring_desc_base(self.sram.pcie_desc_base, 3),
                eagle_ring_desc_base(self.sram.pcie_desc_base, 4),
            ],
            tx_buf_space_pg: [buf_pg0, buf_pg1],
            txd_pool_base: txd_pool,
            tdma_rx_desc_base: self.tdma_rx_desc_base,
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            host_staged_base: self.sram.tx_stage_base[0],
            sta_q41_base: self.sram.sta_q41_base,
            buf_state_base: self.sram.tx_buf_state_base,
            aqm_mode: self.apm.aqm_mode,
            emlsr: self.emlsr,
            token_pool: self.tx_token_pool,
        })
    }

    pub fn build_ec3l_config(&self) -> Option<Ec3lConfig> {
        let txdone_reg = self.pcie_txdone_reg[0];
        if txdone_reg == 0 {
            return None;
        }
        let (hif_base, txdone_off) = Self::hif_base_for(txdone_reg)?;
        let txdone_desc = self.rx_ring_for_txdone_hw_base[0];
        if txdone_desc == 0 {
            return None;
        }
        let limit = if self.token_id_size > TX_TOKEN_COUNT {
            TX_TOKEN_COUNT as u16
        } else {
            self.token_id_size as u16
        };
        let txd_pool = if self.tx_buf_space_hw_base[0] != 0 {
            to_uncached(self.tx_buf_space_hw_base[0])
        } else {
            to_uncached(self.tx_buf_space_hw_base[2])
        };
        Some(Ec3lConfig {
            hif_base,
            txdone_reg_off: txdone_off,
            txdone_desc_base: to_uncached(txdone_desc),
            txdone_ids_base: 0,
            npu_token_limit: limit,
            txd_pool_base: txd_pool,
            sta_q41_base: self.sram.sta_q41_base,
            buf_state_base: self.sram.tx_buf_state_base,
            emlsr: self.emlsr,
            token_pool: self.tx_token_pool,
            txq_base: self.sram.txq_base,
            mseg_base: self.sram.mseg_base,
            host_in_base: 0,
            host_out_base: 0,
            host_staged_base: self.sram.tx_stage_base[0],
        })
    }

    pub fn build_erfl_config(&self) -> Option<ErflConfig> {
        let rx0_reg = self.pcie_rx_reg[0];
        let rx1_reg = if self.pcie_rx_reg[2] != 0 {
            self.pcie_rx_reg[2]
        } else {
            self.pcie_rx_reg[1]
        };
        if rx0_reg == 0 || rx1_reg == 0 || self.rx_pkt_buf_base == 0 {
            return None;
        }
        let (hif_base, rx0_off) = Self::hif_base_for(rx0_reg)?;
        let rx1_off = rx1_reg.checked_sub(hif_base.addr()).unwrap_or(u32::MAX);
        let pg_off = |reg: u32| -> u32 {
            if reg >= hif_base.addr() {
                reg - hif_base.addr()
            } else {
                u32::MAX
            }
        };
        let pg0_off = pg_off(self.pcie_msdu_pg_reg[0]);
        let pg1_off = pg_off(self.pcie_msdu_pg_reg[1]);
        let pg2_off = pg_off(self.pcie_msdu_pg_reg[2]);
        let rx1_cnt = if self.rx_desc_cnt[2] != 0 {
            self.rx_desc_cnt[2]
        } else {
            self.rx_desc_cnt[1]
        };
        let rx0_mask = if self.rx_desc_cnt[0] >= 2 {
            self.rx_desc_cnt[0] - 1
        } else {
            1023
        };
        let rx1_mask = if rx1_cnt >= 2 { rx1_cnt - 1 } else { 1023 };
        let rx_buf_base = if self.rx_pkt_buf_base >= 0x8000_0000 {
            self.rx_pkt_buf_base.wrapping_add(192)
        } else {
            self.rx_pkt_buf_base
        };
        Some(ErflConfig {
            hif_base,
            rx_ring_reg_off: [rx0_off, rx1_off],
            rx_ring_desc_base: [
                eagle_ring_desc_base(self.sram.pcie_desc_base, 1),
                eagle_ring_desc_base(self.sram.pcie_desc_base, 2),
            ],
            rx_ring_mask: [rx0_mask, rx1_mask],
            rx_buf_base,
            pg_ring_reg_off: [pg0_off, pg1_off, pg2_off],
            pg_ring_desc_base: [
                eagle_ring_desc_base(self.sram.pcie_desc_base, 7),
                eagle_ring_desc_base(self.sram.pcie_desc_base, 8),
                eagle_ring_desc_base(self.sram.pcie_desc_base, 9),
            ],
            rx_bufid_pool: self.rx_bufid_pool,
            msdu_pg_pool: self.msdu_pg_pool,
        })
    }

    pub fn build_all_hart_configs(&self) -> Option<EagleHartConfigs> {
        Some(EagleHartConfigs {
            erxd: self.build_erxd_config()?,
            etxf: self.build_etxf_config()?,
            ec3l: self.build_ec3l_config()?,
            erfl: self.build_erfl_config()?,
        })
    }

    #[inline]
    pub const fn max_rro_sessions() -> u32 {
        EAGLE_RRO_MAX_SESSION
    }

    #[inline]
    pub const fn particular_session_id() -> u32 {
        EAGLE_RRO_PARTICULAR_SESSION
    }

    #[inline]
    pub const fn max_token_id_size() -> u32 {
        EAGLE_TOKEN_ID_MAX
    }
}

pub struct WifiInitMboxAdapter<'a, H: MmioOps> {
    pub ctx: &'a mut WifiInitContext,
    pub hal: &'a H,
}

impl<'a, H: MmioOps> WifiInitMboxAdapter<'a, H> {
    #[inline]
    pub fn new(ctx: &'a mut WifiInitContext, hal: &'a H) -> Self {
        Self { ctx, hal }
    }
}

impl<'a, H: MmioOps> WifiMboxHandler for WifiInitMboxAdapter<'a, H> {
    #[inline]
    fn on_set(&mut self, ifindex: u8, cmd: WlanSetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
        self.ctx.handle_set(self.hal, ifindex, cmd, words)
    }

    #[inline]
    fn on_get(&mut self, ifindex: u8, cmd: WlanGetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
        self.ctx.handle_get(self.hal, ifindex, cmd, words)
    }
}

pub struct WifiMboxController {
    pub dispatcher: WifiMboxDispatcher,
    pub ctx: WifiInitContext,
}

impl WifiMboxController {
    pub const fn new() -> Self {
        Self {
            dispatcher: WifiMboxDispatcher::new(),
            ctx: WifiInitContext::new(),
        }
    }

    pub const fn with_sram_map(sram: EagleSramMap) -> Self {
        Self {
            dispatcher: WifiMboxDispatcher::new(),
            ctx: WifiInitContext::with_sram_map(sram),
        }
    }

    #[inline]
    pub const fn state(&self) -> MboxState {
        self.dispatcher.state()
    }

    #[inline]
    pub fn dispatch<H: MmioOps>(&mut self, hal: &H, words: &mut [u32]) -> Result<u16, MboxError> {
        let mut adapter = WifiInitMboxAdapter::new(&mut self.ctx, hal);
        self.dispatcher.dispatch(words, &mut adapter)
    }
}
