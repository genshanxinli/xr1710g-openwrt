//! Core Eagle Wi-Fi initialization context, hardware pool bootstrap,
//! 4-Hart configuration builders, and `WifiMboxHandler` adapter.

use npu_abi_spec::wifi::{WlanGetCmd, WlanSetCmd};
use npu_eagle_wifi::{
    Ec3lConfig, EmlsrTable, ErflConfig, ErxdConfig, EtxfConfig, MsduPgPool, NpuTxMode,
    RxBufIdPool, TxTokenElasticPool, TxTokenPool, MSDU_PG_COUNT, TDMA_RX_BASE_PTR0,
    TDMA_RX_BASE_PTR1,
};
use npu_hal_iface::{HifMmioBase, MmioOps};
use npu_mbox_abi::{MboxError, MboxState, WifiMboxDispatcher, WifiMboxHandler};
use npu_qos_aqm::{AqmCtl, StaQMode};

use crate::handlers_set::to_uncached;
use crate::runtime_tables::{emlsr_update_slot, ApmControlState, BaWinTable};
use crate::sram_layout::{
    eagle_ring_desc_base, EagleSramMap, EAGLE_BUS_ADDR_MASK, EAGLE_NPU_VERSION,
    EAGLE_RRO_ADDR_ELEM_SLOTS, EAGLE_RRO_MAX_SESSION, EAGLE_RRO_PARTICULAR_SESSION,
    EAGLE_TOKEN_ID_MAX, EAGLE_TX_TOKEN_SRAM_SLOTS, RX_BUFID_SRAM_CAPACITY, TDMA_FC_CFG0,
    TDMA_FC_CFG2, TDMA_GLB_CFG, TDMA_INT_CFG0, TDMA_INT_CFG1, TDMA_RX_CFG, TDMA_RX_RINGS,
    TDMA_RX_RING_DESCS, TDMA_TX_RING0_BASE, TDMA_TX_RING0_CFG, TDMA_TX_RING0_DESCS,
    TDMA_TX_RING0_DIDX, TDMA_TX_RING0_IDX, TDMA_WIFI_BUF_CFG,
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
    pub tdma_rx_initialized: bool,
    pub tdma_rx_gen: u32,
    pub tdma_rx_init_idx: [u32; 2],
    /// Hardware `TDMA_TX_DIDX0` (`0x1FB5_080C & 0x7FF`) read back during `init_tdma_tx_hw()`
    /// so Hart 1's `ErxdState::tdma_tx_widx` stays synchronized across hot-reload / L1 SER.
    pub tdma_tx_init_idx: u32,
    /// Freshness generation bumped whenever `tdma_tx_init_idx` is refreshed from hardware
    /// (`init_tdma_tx_hw()` or `refresh_tdma_tx_init_idx()`). Firmware only overwrites
    /// `ErxdState::tdma_tx_widx` when this generation changed (or after a full state reset),
    /// so pure pause/resume paths never clobber a live Hart 1 cursor with a stale value.
    pub tdma_tx_init_gen: u32,
    pub tx_buf_check_addr: u32,
    pub mdc_lock_addr: u32,

    pub npu_version: u32,
    pub token_id_size: u32,
    pub arht_chip_info: u32,
    pub arht_chip_info_words: [u32; 6],
    pub arht_phy_tx_gpio: u32,
    pub arht_valid: bool,
    pub tx_ring_cpu_idx: [u32; 2],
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
    pub cfg_gen: u32,
    /// Monotonic generation bumped ONLY on full init / reinit (`WaitNpuInitDone`,
    /// `WaitDesc` while active, `sub_id=6`, `sub_id=7`). Pause/resume (`WaitInodeStopAction(0)`,
    /// `sub_id=2`) bumps `cfg_gen` without bumping `reinit_gen`, so firmware datapath
    /// Harts preserve ring `cidx`/`didx`/`expected_gen` across pause/resume.
    pub reinit_gen: u32,
    pub rro_tbl_gen: u32,
    pub datapath_busy_mask: u8,
    pub pools_initialized: bool,
    pub del_sta_count: u32,
    /// Count of host-driver handshake-compatibility SET commands accepted with `Ok(1)`
    /// that have no datapath consumer in Eagle ZeroOS firmware.
    pub ignored_compat_set_cmds: u32,

    pub rx_bufid_pool: RxBufIdPool,
    pub tx_token_pool: TxTokenPool,
    pub tx_token_elastic: TxTokenElasticPool,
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
            tdma_rx_initialized: false,
            tdma_rx_gen: 0,
            tdma_rx_init_idx: [0; 2],
            tdma_tx_init_idx: 0,
            tdma_tx_init_gen: 0,
            tx_buf_check_addr: 0,
            mdc_lock_addr: 0,
            npu_version: EAGLE_NPU_VERSION,
            token_id_size: EAGLE_TX_TOKEN_SRAM_SLOTS,
            arht_chip_info: 0,
            arht_chip_info_words: [0; 6],
            arht_phy_tx_gpio: 0,
            arht_valid: false,
            tx_ring_cpu_idx: [0; 2],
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
            cfg_gen: 0,
            reinit_gen: 0,
            rro_tbl_gen: 0,
            datapath_busy_mask: 0,
            pools_initialized: false,
            del_sta_count: 0,
            ignored_compat_set_cmds: 0,
            rx_bufid_pool: RxBufIdPool::new(sram.rx_bufid_pool_base, RX_BUFID_SRAM_CAPACITY),
            tx_token_pool: TxTokenPool::new(
                sram.tx_token_pool_base,
                EAGLE_TX_TOKEN_SRAM_SLOTS,
                sram.tx_jumbo_stack_base,
            ),
            tx_token_elastic: TxTokenElasticPool::new(
                sram.tx_token_pool_base,
                EAGLE_TX_TOKEN_SRAM_SLOTS,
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

    #[inline]
    pub(crate) fn tx_pkt_buf_phys(&self) -> u32 {
        if self.tx_pkt_buf_base >= 0x4000_0000 {
            (self.tx_pkt_buf_base & 0x3FFF_FFFF) | 0x8000_0000
        } else {
            self.tx_pkt_buf_base
        }
    }

    pub fn rebuild_tx_token_pool_excluding_tdma_rx<H: MmioOps>(
        &self,
        hal: &H,
        normal_tokens: u32,
    ) -> u32 {
        let mut in_rx = [0u32; 256];
        let tx_base = self.tx_pkt_buf_phys();
        if tx_base != 0 {
            let mut ring = 0usize;
            while ring < TDMA_RX_RINGS {
                let base = self.tdma_rx_desc_base[ring];
                if base != 0 {
                    let mut i = 0u32;
                    while i < TDMA_RX_RING_DESCS {
                        let ptr = hal.read32(base.wrapping_add(i << 5).wrapping_add(8));
                        if ptr != 0 && ptr != 0xFFFF_FFFF && ptr >= tx_base {
                            let delta = ptr - tx_base;
                            if (delta & 0x7FF) == 0 {
                                let tok = delta >> 11;
                                if tok < EAGLE_TX_TOKEN_SRAM_SLOTS {
                                    let word = (tok >> 5) as usize;
                                    if let Some(slot) = in_rx.get_mut(word) {
                                        *slot |= 1u32 << (tok & 31);
                                    }
                                }
                            }
                        }
                        i += 1;
                    }
                }
                ring += 1;
            }
        }
        self.tx_token_elastic
            .init_elastic_excluding_bitset(hal, normal_tokens, &in_rx)
    }

    pub fn init_hardware_pools<H: MmioOps>(&mut self, hal: &H) {
        // NPU Buffer SRAM only backs the 8,192 hardware tokens
        // (`MT7996_HW_TOKEN_SIZE`). Larger host requests are clamped here as
        // a second line of defence behind the WaitTokenIdSize validation.
        let normal_tokens = if self.token_id_size == 0
            || self.token_id_size > EAGLE_TX_TOKEN_SRAM_SLOTS
        {
            EAGLE_TX_TOKEN_SRAM_SLOTS
        } else {
            self.token_id_size
        };
        self.rx_bufid_pool.init(hal, RX_BUFID_SRAM_CAPACITY);
        if self.tdma_rx_initialized && self.tx_pkt_buf_base != 0 {
            let _ = self.rebuild_tx_token_pool_excluding_tdma_rx(hal, normal_tokens);
        } else {
            let _ = self.tx_token_elastic.init_elastic(hal, normal_tokens);
        }
        self.init_tx_jumbo(hal);
        self.msdu_pg_pool.pages_base = self.msdu_pg_pages_base;
        self.msdu_pg_pool.init(hal);
        if self.sram.sta_q41_base != 0 {
            npu_qos_aqm::StaQEngine::init_all(hal, self.sram.sta_q41_base);
        }
        self.pools_initialized = true;
    }

    /// Arm or clear the isolated jumbo token stack based on `token_id_size`.
    /// With `HW_TOKEN_SIZE = 8,192` the type-31 jumbo block is retired and
    /// `tx_jumbo_stack_base == 0`, so both paths are no-ops and the stack can
    /// never be allocated from.
    pub fn init_tx_jumbo<H: MmioOps>(&self, hal: &H) {
        if self.token_id_size == 0 || self.token_id_size > EAGLE_TX_TOKEN_SRAM_SLOTS {
            self.tx_token_pool.init_jumbo(hal);
            return;
        }
        let base = self.tx_token_pool.jumbo_stack_base;
        if base == 0 {
            return;
        }
        hal.write32(base.wrapping_add(TxTokenPool::JUMBO_TOP_OFF), 0);
        let mut w = 0u32;
        while w < TxTokenPool::JUMBO_BITMAP_WORDS {
            hal.write32(
                base.wrapping_add(TxTokenPool::JUMBO_BITMAP_OFF)
                    .wrapping_add(w << 2),
                0,
            );
            w += 1;
        }
    }

    /// Initialize AN7581 TDMA TX ring 0 and shared TDMA/CDM4 flow control
    /// (`ClankerNPU/npu_tdma.c:358-380`, `tdma_tx_init`). Runs in both `nputx0` and
    /// `nputx1` modes on `WaitNpuInitDone` / `WaitInodeTxrxRegAddr(sub_id = 7)`.
    pub fn init_tdma_tx_hw<H: MmioOps>(&mut self, hal: &H) {
        if self.sram.tdma_tx_ring_base == 0 {
            return;
        }

        // Safely pause TX/RX DMA if already enabled across hot-reload.
        let glb = hal.read32(TDMA_GLB_CFG);
        if (glb & 0x5) != 0 {
            hal.write32(TDMA_GLB_CFG, glb & !0x5);
            let mut spins = 0u32;
            while (hal.read32(TDMA_GLB_CFG) & 0xA) != 0 && spins < 4_096 {
                core::hint::spin_loop();
                spins += 1;
            }
        }

        // TDMA TX ring 0 & shared TDMA/CDM4 flow-control setup (`tdma_tx_init`).
        let tx_ring = self.sram.tdma_tx_ring_base;
        hal.write32(TDMA_TX_RING0_BASE, tx_ring & EAGLE_BUS_ADDR_MASK);
        hal.write32(TDMA_TX_RING0_CFG, 0x800);
        let mut i = 0u32;
        while i < TDMA_TX_RING0_DESCS {
            let d = tx_ring.wrapping_add(i << 5);
            hal.write32(d.wrapping_add(20), 0x7F40_87FF);
            let b7 = hal.read8(d.wrapping_add(7));
            hal.write8(d.wrapping_add(7), (b7 & 0x3F) | 0x80);
            i += 1;
        }
        // P0 M1 hot-reload / L1 SER fix: read back hardware `TDMA_TX_DIDX0` (`0x1FB5_080C`)
        // after pausing `TDMA_GLB_CFG` bit 0 so `TDMA_TX_RING0_IDX` and Hart 1's `tdma_tx_widx`
        // never desync from a non-zero hardware DMA cursor.
        let hw_dtx = Self::read_tdma_tx_didx_hw(hal);
        hal.write32(TDMA_TX_RING0_IDX, hw_dtx);
        self.tdma_tx_init_idx = hw_dtx;
        self.tdma_tx_init_gen = self.tdma_tx_init_gen.wrapping_add(1);
        hal.write32(TDMA_INT_CFG1, 0x0101_0101);
        hal.write32(TDMA_INT_CFG0, 1);
        hal.write32(TDMA_GLB_CFG, hal.read32(TDMA_GLB_CFG) | 0x1);
        hal.write32(TDMA_GLB_CFG, hal.read32(TDMA_GLB_CFG) | 0x40);
        hal.write32(TDMA_GLB_CFG, hal.read32(TDMA_GLB_CFG) | 0x30);
        hal.write32(TDMA_FC_CFG2, 3);
        hal.write32(TDMA_FC_CFG0, 0xC004_C004);
        // AN7581 (`!HAS_BME`) uses the 0xFFF300FF field mask
        // (`ClankerNPU/npu_tdma.c:561-562`); the 0xFFB300FF mask is AN7552-only.
        hal.write32(
            TDMA_WIFI_BUF_CFG,
            (hal.read32(TDMA_WIFI_BUF_CFG) & 0xFFF3_00FF) | 0x0019_0100,
        );
    }

    /// Read hardware `TDMA_TX_DIDX0` (`0x1FB5_080C & 0x7FF`), treating the `0xFFFF_FFFF`
    /// bus-fault sentinel as `0`.
    #[inline(always)]
    pub fn read_tdma_tx_didx_hw<H: MmioOps>(hal: &H) -> u32 {
        let raw_dtx = hal.read32(TDMA_TX_RING0_DIDX);
        if raw_dtx == 0xFFFF_FFFF {
            0
        } else {
            raw_dtx & 0x7FF
        }
    }

    /// Re-read the hardware **producer** register `TDMA_TX_RING0_IDX (0x1FB5_0808) & 0x7FF`
    /// during activation after a state reset (e.g. `WaitDesc` / `WaitTxRingPcieAddr`) so Hart 1
    /// resumes from the real producer cursor instead of the consumer/DIDX or a stale last-init
    /// value. After quiesce, `process_rro_v3_cmd` has already kicked any pending TDMA TX
    /// descriptors (tail `kick_tdma_tx_ring0`), so `tdma_tx_pending == 0` and hardware CIDX ==
    /// software `tdma_tx_widx`; reading producer avoids skipping `[D, P)` in-flight descriptors.
    /// Bumps `tdma_tx_init_gen`.
    pub fn refresh_tdma_tx_init_idx<H: MmioOps>(&mut self, hal: &H) -> u32 {
        let raw_cidx = hal.read32(TDMA_TX_RING0_IDX);
        let hw_cidx = if raw_cidx == 0xFFFF_FFFF {
            0
        } else {
            raw_cidx & 0x7FF
        };
        self.tdma_tx_init_idx = hw_cidx;
        self.tdma_tx_init_gen = self.tdma_tx_init_gen.wrapping_add(1);
        hw_cidx
    }

    /// Initialize AN7581 TDMA RX rings 0 & 1 (2 × 1024 descriptors pre-filled with TX
    /// packet-buffer tokens) (`ClankerNPU/npu_tdma.c:385-563`, `tdma_rx_init`).
    /// Runs only under `nputx1` (`FullOffload`) once `tx_pkt_buf_base != 0`.
    pub fn init_tdma_rx_hw<H: MmioOps>(&mut self, hal: &H) {
        if self.tx_pkt_buf_base == 0 || self.sram.tdma_rx_ring_base == 0 {
            return;
        }
        hal.write32(TDMA_RX_CFG, hal.read32(TDMA_RX_CFG) | 0x8000_0000);
        let rx_base = self.sram.tdma_rx_ring_base;
        let tx_pkt_base_phys = self.tx_pkt_buf_phys();
        let mut ring = 0usize;
        while ring < TDMA_RX_RINGS {
            let ring_base = rx_base.wrapping_add((ring as u32) << 15);
            let reg_base = if ring == 0 {
                TDMA_RX_BASE_PTR0
            } else {
                TDMA_RX_BASE_PTR1
            };
            hal.write32(reg_base, ring_base & EAGLE_BUS_ADDR_MASK);
            hal.write32(
                reg_base.wrapping_add(4),
                (hal.read32(reg_base.wrapping_add(4)) & 0xFFFF_E000) | TDMA_RX_RING_DESCS,
            );
            self.tdma_rx_desc_base[ring] = ring_base;
            let mut j = 0u32;
            while j < TDMA_RX_RING_DESCS {
                let buf_id = match self.tx_token_elastic.pop_init_central(hal) {
                    Some(id) => id as u32,
                    None => break,
                };
                let desc = ring_base.wrapping_add(j << 5);
                let buf_phys =
                    ((buf_id << 11).wrapping_add(tx_pkt_base_phys) & 0x3FFF_FFFF) | 0x8000_0000;
                hal.write32(desc, 0);
                hal.write32(desc.wrapping_add(8), buf_phys);
                hal.write32(desc.wrapping_add(12), 0);
                hal.write32(desc.wrapping_add(16), 0);
                hal.write32(desc.wrapping_add(24), 0);
                hal.write32(
                    desc.wrapping_add(4),
                    (hal.read32(desc.wrapping_add(4)) & 0x7FFF_0000) | 0x0800,
                );
                j += 1;
            }
            hal.write32(reg_base.wrapping_add(8), TDMA_RX_RING_DESCS - 1);
            hal.write32(reg_base.wrapping_add(12), 0);
            let hw_drx = hal.read32(reg_base.wrapping_add(12)) & (TDMA_RX_RING_DESCS - 1);
            if hw_drx != 0 {
                hal.write32(
                    reg_base.wrapping_add(8),
                    hw_drx.wrapping_sub(1) & (TDMA_RX_RING_DESCS - 1),
                );
            }
            self.tdma_rx_init_idx[ring] = hw_drx;
            ring += 1;
        }
        self.tdma_rx_initialized = true;
        self.tdma_rx_gen = self.tdma_rx_gen.wrapping_add(1);
        hal.write32(TDMA_GLB_CFG, hal.read32(TDMA_GLB_CFG) | 0x4);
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

    #[inline]
    fn encode_hif_off(hif_base: HifMmioBase, reg: u32) -> u32 {
        if reg == 0 {
            return u32::MAX;
        }
        if let Some(off) = reg.checked_sub(hif_base.addr()) {
            if hif_base.offset(off).is_some() {
                return off;
            }
        }
        if HifMmioBase::new(0, reg).is_some() || HifMmioBase::new(1, reg).is_some() {
            return reg;
        }
        u32::MAX
    }

    /// Effective force-to-CPU state combining `WaitIsForceToCpu` and `WaitTranToCpu`.
    #[inline(always)]
    pub const fn effective_force_to_cpu(&self) -> bool {
        self.force_to_cpu != 0 || self.tran_to_cpu != 0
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
            ack_sn_off: Self::encode_hif_off(hif_base, ack_reg),
            ind_cmd_ring_base: eagle_ring_desc_base(self.sram.pcie_desc_base, 6),
            session_tbl_base: to_uncached(self.rro_session_tbl_base),
            txq_base: self.sram.txq_base,
            mseg_base: self.sram.mseg_base,
            rx_pkt_buf_base: self.rx_pkt_buf_base,
        })
    }

    /// Resolve validated per-band `(HifMmioBase, offset)` targets for Dual-HIF TX rings
    /// (Band 0 = `pcie_tx_ring_reg[0]`, Band 1/2 = `pcie_tx_ring_reg[2]` or `[1]`),
    /// supporting single-HIF, HIF0+HIF1, and reversed HIF1+HIF0 (`pcie_port_type == 3`).
    pub fn etxf_band_hif_targets(&self) -> Option<[(HifMmioBase, u32); 2]> {
        let tx0_reg = self.pcie_tx_ring_reg[0];
        let tx1_reg = if self.pcie_tx_ring_reg[2] != 0 {
            self.pcie_tx_ring_reg[2]
        } else {
            self.pcie_tx_ring_reg[1]
        };
        if tx0_reg == 0 || tx1_reg == 0 {
            return None;
        }
        let b0 = Self::hif_base_for(tx0_reg)?;
        let b1 = Self::hif_base_for(tx1_reg)?;
        Some([b0, b1])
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
        let tx1_off = Self::encode_hif_off(hif_base, tx1_reg);
        if tx1_off == u32::MAX {
            return None;
        }
        // Plan 2 / dual-HIF: band 0 (6G, Hart 2) TXD at ring 0, band 1 (5G, Hart 5)
        // TXD at ring 2 (or ring 1 on legacy single-HIF).  Never fall back to
        // sharing one TXD space between both harts: Hart 2 and Hart 5 would
        // concurrently write the same TXD slots (RxOnly only skips TX at runtime,
        // the config builder stays identical for both modes).  A host that does
        // not program ring 0 yields no ETXF config.
        let txd0 = if self.tx_buf_space_hw_base[0] != 0 {
            to_uncached(self.tx_buf_space_hw_base[0])
        } else {
            0
        };
        if txd0 == 0 {
            return None;
        }
        let txd1 = if self.tx_buf_space_hw_base[2] != 0 {
            to_uncached(self.tx_buf_space_hw_base[2])
        } else if self.tx_buf_space_hw_base[1] != 0 {
            to_uncached(self.tx_buf_space_hw_base[1])
        } else {
            0
        };
        if txd1 == 0 || txd1 == txd0 {
            return None;
        }
        let buf_pg0 = if self.tx_buf_space_hw_base[5] != 0 {
            to_uncached(self.tx_buf_space_hw_base[5])
        } else {
            txd0
        };
        let buf_pg1 = if self.tx_buf_space_hw_base[7] != 0 {
            to_uncached(self.tx_buf_space_hw_base[7])
        } else if self.tx_buf_space_hw_base[6] != 0 {
            to_uncached(self.tx_buf_space_hw_base[6])
        } else {
            txd1
        };
        let tx_pkt_buf_base = self.tx_pkt_buf_phys();
        Some(EtxfConfig {
            mode: self.tx_mode,
            hif_base,
            tx_ring_reg_off: [tx0_off, tx1_off],
            tx_ring_desc_base: [
                eagle_ring_desc_base(self.sram.pcie_desc_base, 3),
                eagle_ring_desc_base(self.sram.pcie_desc_base, 4),
            ],
            tx_buf_space_pg: [buf_pg0, buf_pg1],
            txd_space: [txd0, txd1],
            tdma_rx_desc_base: self.tdma_rx_desc_base,
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            tx_stage_base: self.sram.tx_stage_base,
            tx_pkt_buf_base,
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
        let limit = if self.token_id_size == 0 || self.token_id_size > EAGLE_TX_TOKEN_SRAM_SLOTS {
            EAGLE_TX_TOKEN_SRAM_SLOTS as u16
        } else {
            self.token_id_size as u16
        };
        Some(Ec3lConfig {
            hif_base,
            txdone_reg_off: txdone_off,
            txdone_desc_base: to_uncached(txdone_desc),
            txdone_ring_size: if self.txdone_desc_cnt[0] != 0 {
                self.txdone_desc_cnt[0]
            } else {
                npu_eagle_wifi::TXDONE_RING_SIZE
            },
            txdone_ids_base: self.sram.txdone_ids_base,
            npu_token_limit: limit,
            rx_pkt_buf_base: self.rx_pkt_buf_base,
            tx_pkt_buf_base: self.tx_pkt_buf_base,
            sta_q41_base: self.sram.sta_q41_base,
            buf_state_base: self.sram.tx_buf_state_base,
            emlsr: self.emlsr,
            token_pool: self.tx_token_pool,
            rx_bufid_pool: self.rx_bufid_pool,
            txq_base: self.sram.txq_base,
            mseg_base: self.sram.mseg_base,
            tx_stage_base: self.sram.tx_stage_base,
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
        let rx1_off = Self::encode_hif_off(hif_base, rx1_reg);
        let pg0_off = Self::encode_hif_off(hif_base, self.pcie_msdu_pg_reg[0]);
        let pg1_off = Self::encode_hif_off(hif_base, self.pcie_msdu_pg_reg[1]);
        let pg2_off = Self::encode_hif_off(hif_base, self.pcie_msdu_pg_reg[2]);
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
        let pg_ring_mask = [
            if self.msdu_pg_desc_cnt[0] >= 2 {
                self.msdu_pg_desc_cnt[0] - 1
            } else {
                npu_eagle_wifi::MSDU_PG_RING0_SIZE - 1
            },
            if self.msdu_pg_desc_cnt[1] >= 2 {
                self.msdu_pg_desc_cnt[1] - 1
            } else {
                npu_eagle_wifi::MSDU_PG_RING1_SIZE - 1
            },
            if self.msdu_pg_desc_cnt[2] >= 2 {
                self.msdu_pg_desc_cnt[2] - 1
            } else {
                npu_eagle_wifi::MSDU_PG_RING2_SIZE - 1
            },
        ];
        let rx_buf_base = if self.rx_pkt_buf_base >= 0x4000_0000 {
            ((self.rx_pkt_buf_base & 0x3FFF_FFFF) | 0x8000_0000).wrapping_add(192)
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
            pg_ring_mask,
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
