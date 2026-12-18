#![no_std]
#![forbid(unsafe_code)]

//! Real 8-Hart Eagle Wi-Fi `Neon4WifiHooks` binding for `npu-runtime`.
//!
//! Bridges `npu_runtime::Neon4WifiHooks` (Harts 1–4) directly to `npu-eagle-wifi`:
//! - Hart 1 (`ERXD`): `ErxdState::poll_batch_rro_v3` (RRO v3 RX descriptor / MSDU page processing)
//! - Hart 2 (`ETXF`): `EtxfState::poll_batch` (`nputx0` = `-DEAGLE_NO_TX_PUSH` vs `nputx1`)
//! - Hart 3 (`EC3L`): `Ec3lState::{poll_txdone, drain_host_in, drain_out_queues}`
//! - Hart 4 (`ERFL`): `ErflState::{refill_rx_ring, refill_pg_ring}`
//!
//! Hot-path entry shims carry `#[cfg_attr(target_arch = "riscv32", link_section = ".text.hot")]`
//! so the linker places S0 Eagle Wi-Fi hot paths inside the 8 KiB I-Cache budget.

#[cfg(all(feature = "nputx0", feature = "nputx1"))]
compile_error!(
    "Features `nputx0` and `nputx1` are mutually exclusive; build nputx0 with `--no-default-features --features nputx0`."
);

#[cfg(not(any(feature = "nputx0", feature = "nputx1")))]
compile_error!("Exactly one of `nputx0` or `nputx1` must be enabled.");

pub use npu_eagle_wifi;

use npu_eagle_wifi::{
    Ec3lConfig, Ec3lState, EmlsrTable, ErflConfig, ErflState, ErxdConfig, ErxdState, EtxfConfig,
    EtxfState, MsduPgPool, NpuTxMode, RxBufIdPool, TxTokenPool, EAGLE_TX_HOST_BUDGET,
    MSDU_PG_COUNT, RX_BUFID_COUNT, TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1, TX_TOKEN_COUNT,
};
use npu_hal_iface::{
    regs, CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexGuard, HwMutexOps, MmioOps,
    EAGLE_HIF0_LO, HW_MUTEX_BASE,
};
use npu_qos_aqm::StaQMode;
use npu_runtime::Neon4WifiHooks;

/// Compile-time TX offload mode selected by Cargo features (`nputx0` vs default `nputx1`).
#[cfg(feature = "nputx0")]
pub const BUILD_NPU_TX_MODE: NpuTxMode = NpuTxMode::RxOnly;

/// Compile-time TX offload mode selected by Cargo features (`nputx0` vs default `nputx1`).
#[cfg(feature = "nputx1")]
pub const BUILD_NPU_TX_MODE: NpuTxMode = NpuTxMode::FullOffload;

/// Numeric build mode tag stored in `.data` (`0` = `nputx0` / `-DEAGLE_NO_TX_PUSH`, `1` = `nputx1`).
#[cfg(feature = "nputx0")]
pub const BUILD_MODE_ID: u32 = 0;

/// Numeric build mode tag stored in `.data` (`0` = `nputx0` / `-DEAGLE_NO_TX_PUSH`, `1` = `nputx1`).
#[cfg(feature = "nputx1")]
pub const BUILD_MODE_ID: u32 = 1;

const HW_MUTEX_OFF_MASK: u32 = 0x7C;
#[cfg(target_arch = "riscv32")]
const HW_MUTEX_HELD: u32 = 0x0001_0000;

#[inline(always)]
const fn hw_mutex_hart_off(hart: u8) -> u32 {
    ((hart as u32) << 10) & 0xC00
}

#[cfg(target_arch = "riscv32")]
#[inline(always)]
const fn hw_mutex_status_addr(hart: u8, off: u32) -> u32 {
    HW_MUTEX_BASE + hw_mutex_hart_off(hart) + off
}

#[cfg(target_arch = "riscv32")]
#[inline(always)]
const fn hw_mutex_acq_addr(off: u32) -> u32 {
    HW_MUTEX_BASE + 0x180 + off
}

#[inline(always)]
const fn hw_mutex_rel_addr(hart: u8, off: u32) -> u32 {
    HW_MUTEX_BASE + 0x200 + hw_mutex_hart_off(hart) + off
}

/// Safe RAII hardware mutex guard backed by `MmioOps + CacheOps` (zero `unsafe`).
pub struct MmioHwMutexGuard<'a, H: MmioOps + CacheOps> {
    hal: &'a H,
    hart_id: u8,
    id: u8,
}

impl<H: MmioOps + CacheOps> HwMutexGuard for MmioHwMutexGuard<'_, H> {
    #[inline(always)]
    fn mutex_id(&self) -> u8 {
        self.id
    }

    #[inline(always)]
    fn owner_hart(&self) -> u8 {
        self.hart_id
    }
}

impl<H: MmioOps + CacheOps> Drop for MmioHwMutexGuard<'_, H> {
    #[inline(always)]
    fn drop(&mut self) {
        self.hal.fence_rw();
        let off = ((self.id as u32) << 2) & HW_MUTEX_OFF_MASK;
        #[cfg(target_arch = "riscv32")]
        self.hal
            .write32(hw_mutex_rel_addr(self.hart_id, off), (self.hart_id as u32) << 8);
        #[cfg(not(target_arch = "riscv32"))]
        let _ = (hw_mutex_rel_addr(self.hart_id, off), off);
    }
}

/// Zero-cost adapter lifting `&H` (`MmioOps + CacheOps + CycleCounter`) from
/// `npu_runtime::Neon4WifiHooks` into full `HwMutexOps + DmaRingOps` for `npu-eagle-wifi`.
pub struct MmioEagleHal<'a, H: MmioOps + CacheOps + CycleCounter> {
    hal: &'a H,
    hart_id: u8,
}

impl<'a, H: MmioOps + CacheOps + CycleCounter> MmioEagleHal<'a, H> {
    #[inline(always)]
    pub const fn new(hal: &'a H, hart_id: u8) -> Self {
        Self { hal, hart_id }
    }
}

impl<H: MmioOps + CacheOps + CycleCounter> MmioOps for MmioEagleHal<'_, H> {
    #[inline(always)]
    fn read32(&self, addr: u32) -> u32 {
        self.hal.read32(addr)
    }

    #[inline(always)]
    fn write32(&self, addr: u32, val: u32) {
        self.hal.write32(addr, val)
    }

    #[inline(always)]
    fn read16(&self, addr: u32) -> u16 {
        self.hal.read16(addr)
    }

    #[inline(always)]
    fn write16(&self, addr: u32, val: u16) {
        self.hal.write16(addr, val)
    }

    #[inline(always)]
    fn read8(&self, addr: u32) -> u8 {
        self.hal.read8(addr)
    }

    #[inline(always)]
    fn write8(&self, addr: u32, val: u8) {
        self.hal.write8(addr, val)
    }
}

impl<H: MmioOps + CacheOps + CycleCounter> CacheOps for MmioEagleHal<'_, H> {
    #[inline(always)]
    fn fence_rw(&self) {
        self.hal.fence_rw()
    }

    #[inline(always)]
    fn fence_r(&self) {
        self.hal.fence_r()
    }

    #[inline(always)]
    fn rmb(&self) {
        self.hal.rmb()
    }

    #[inline(always)]
    fn wmb(&self) {
        self.hal.wmb()
    }

    #[inline(always)]
    fn dcache_inv_line_0xfc2(&self, addr: u32) {
        self.hal.dcache_inv_line_0xfc2(addr)
    }

    #[inline(always)]
    fn dcache_wb_inv_line_0xfc0(&self, addr: u32) {
        self.hal.dcache_wb_inv_line_0xfc0(addr)
    }
}

impl<H: MmioOps + CacheOps + CycleCounter> CycleCounter for MmioEagleHal<'_, H> {
    #[inline(always)]
    fn mcycle(&self) -> u32 {
        self.hal.mcycle()
    }

    #[inline(always)]
    fn cpu_clock_mhz(&self) -> u32 {
        self.hal.cpu_clock_mhz()
    }
}

impl<H: MmioOps + CacheOps + CycleCounter> HwMutexOps for MmioEagleHal<'_, H> {
    type Guard<'g>
        = MmioHwMutexGuard<'g, H>
    where
        Self: 'g;

    #[inline(always)]
    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        if id >= 32 {
            return None;
        }
        let off = ((id as u32) << 2) & HW_MUTEX_OFF_MASK;
        #[cfg(target_arch = "riscv32")]
        {
            self.hal
                .write32(hw_mutex_acq_addr(off), ((self.hart_id as u32) << 8) | 0x40);
            let sts = self.hal.read32(hw_mutex_status_addr(self.hart_id, off));
            if (sts & HW_MUTEX_HELD) == 0 || ((sts >> 8) & 0xFF) != (self.hart_id as u32) {
                return None;
            }
        }
        #[cfg(not(target_arch = "riscv32"))]
        let _ = off;
        self.hal.fence_rw();
        Some(MmioHwMutexGuard {
            hal: self.hal,
            hart_id: self.hart_id,
            id,
        })
    }
}

/// Maximum bounded spin iterations waiting for hardware DMA copy completion.
pub const DMA_COPY_POLL_TIMEOUT_SPINS: u32 = regs::DMA_COPY_POLL_LIMIT;

impl<'a, H: MmioOps + CacheOps + CycleCounter> MmioEagleHal<'a, H> {
    /// Bounded completion poll for hardware DMA copy status register.
    /// Returns `false` on bus error (`0xFFFF_FFFF`) or if `max_spins` elapses.
    #[inline(always)]
    pub fn poll_dma_copy_done(&self, mask: u32, max_spins: u32) -> bool {
        let mut spins = 0u32;
        while spins < max_spins {
            let sts = self.hal.read32(regs::DMA_COPY_STATUS);
            if sts == u32::MAX {
                return false;
            }
            if (sts & mask) != 0 {
                self.hal.fence_rw();
                self.hal.write32(regs::DMA_COPY_STATUS, mask);
                self.hal.fence_rw();
                return true;
            }
            core::hint::spin_loop();
            spins += 1;
        }
        false
    }
}

impl<H: MmioOps + CacheOps + CycleCounter> DmaRingOps for MmioEagleHal<'_, H> {
    #[inline(always)]
    fn ring_read_didx(&self, base: u32) -> u32 {
        self.hal.read32(base.wrapping_add(0x0C))
    }

    #[inline(always)]
    fn ring_read_cidx(&self, base: u32) -> u32 {
        self.hal.read32(base.wrapping_add(0x08))
    }

    #[inline(always)]
    fn ring_write_cidx(&self, base: u32, cidx: u32) {
        self.hal.fence_rw();
        self.hal.write32(base.wrapping_add(0x08), cidx);
    }

    #[inline(always)]
    fn ring_kick_reg(&self, kick_reg: u32, idx: u32) {
        self.hal.fence_rw();
        self.hal.write32(kick_reg, idx);
    }

    #[inline(always)]
    fn ring_read_word(&self, addr: u32) -> u32 {
        self.hal.read32(addr)
    }

    #[inline(always)]
    fn ring_write_word(&self, addr: u32, val: u32) {
        self.hal.write32(addr, val);
    }

    #[inline(always)]
    fn dma_copy(&self, ch: u32, src: u32, dst: u32, len: u32) -> bool {
        if ch >= 8
            || len == 0
            || len > 0xFFFF
            || src == 0
            || dst == 0
            || src == u32::MAX
            || dst == u32::MAX
        {
            return false;
        }
        let mask = 1u32 << ch;
        self.hal.write32(regs::DMA_COPY_STATUS, mask);
        self.hal.fence_rw();
        self.hal.write32(regs::dma_copy_src(ch), src);
        self.hal.write32(regs::dma_copy_dst(ch), dst);
        self.hal.write32(regs::dma_copy_ctrl(ch), (len << 16) | 0x23);
        self.hal.fence_rw();
        #[cfg(target_arch = "riscv32")]
        {
            self.poll_dma_copy_done(mask, regs::DMA_COPY_POLL_LIMIT)
        }
        #[cfg(not(target_arch = "riscv32"))]
        {
            let sts = self.hal.read32(regs::DMA_COPY_STATUS);
            if sts == u32::MAX {
                return false;
            }
            if (sts & mask) != 0 {
                self.hal.write32(regs::DMA_COPY_STATUS, mask);
            }
            true
        }
    }
}

/// Complete Hart 1–5 Eagle Wi-Fi runtime hooks wired into `npu_runtime::NpuRuntime`
/// (Hart 2 = 6G Band 0 `etxf`, Hart 5 = 5G Band 1 `etxf1`, zero `CrossBandTxQueue`).
pub struct EagleWifiHooks {
    pub erxd_cfg: ErxdConfig,
    pub erxd: ErxdState,
    pub etxf_cfg: EtxfConfig,
    pub etxf: EtxfState,
    pub etxf1: EtxfState,
    pub ec3l_cfg: Ec3lConfig,
    pub ec3l: Ec3lState,
    pub erfl_cfg: ErflConfig,
    pub erfl: ErflState,
    pub erxd_budget: u32,
    pub etxf_budget: u32,
    pub ec3l_budget: u32,
    pub erfl_budget: u32,
    /// RRO v3 address-element table bases (128 groups × 8 sessions, populated from `WifiInitContext`).
    pub rro_addr_elem_bases: [u32; 128],
}

impl EagleWifiHooks {
    /// Construct from explicit Hart 1–5 configs (used by host tests & mailbox-configured init).
    pub const fn from_configs(
        erxd_cfg: ErxdConfig,
        etxf_cfg: EtxfConfig,
        ec3l_cfg: Ec3lConfig,
        erfl_cfg: ErflConfig,
        rng_seed: u32,
    ) -> Self {
        #[cfg(feature = "nputx0")]
        let etxf_cfg = {
            let mut cfg = etxf_cfg;
            cfg.mode = NpuTxMode::RxOnly;
            cfg
        };
        Self {
            erxd_cfg,
            erxd: ErxdState::new(),
            etxf_cfg,
            etxf: EtxfState::new(rng_seed),
            etxf1: EtxfState::new(rng_seed ^ 0x5A5A_5A5A),
            ec3l_cfg,
            ec3l: Ec3lState::new(),
            erfl_cfg,
            erfl: ErflState::new(),
            erxd_budget: 32,
            etxf_budget: EAGLE_TX_HOST_BUDGET,
            ec3l_budget: 32,
            erfl_budget: 64,
            rro_addr_elem_bases: [0; 128],
        }
    }

    /// AN7581 + MT7996 default boot configuration (ring bases populated by Wi-Fi mailbox init).
    pub const fn new_an7581_default() -> Self {
        let hif_base = match HifMmioBase::new(0, EAGLE_HIF0_LO) {
            Some(b) => b,
            None => unreachable!(),
        };
        let emlsr = EmlsrTable::default_hw();
        let token_pool = TxTokenPool::new(0, TX_TOKEN_COUNT, 0);
        let rx_bufid_pool = RxBufIdPool::new(0, RX_BUFID_COUNT);
        let msdu_pg_pool = MsduPgPool::new(0, 0, MSDU_PG_COUNT >> 5);

        let erxd_cfg = ErxdConfig {
            hif_base,
            ind_cmd_kick_off: 0x0000_0508,
            ack_sn_off: 0x0000_050C,
            ind_cmd_ring_base: 0,
            session_tbl_base: 0,
            txq_base: [0, 0],
            mseg_base: [0, 0],
            rx_pkt_buf_base: 0,
        };
        let etxf_cfg = EtxfConfig {
            mode: BUILD_NPU_TX_MODE,
            hif_base,
            tx_ring_reg_off: [0x0000_0300, 0x0000_0310],
            tx_ring_desc_base: [0, 0],
            tx_buf_space_pg: [0, 0],
            txd_space: [0, 0],
            tdma_rx_desc_base: [0, 0],
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            aqm_mode: StaQMode::Hybrid,
            emlsr,
            token_pool,
        };
        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0000_0400,
            txdone_desc_base: 0,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            sta_q41_base: 0,
            buf_state_base: 0,
            emlsr,
            token_pool,
            rx_bufid_pool,
            txq_base: [0, 0],
            mseg_base: [0, 0],
            tx_stage_base: [0, 0],
        };
        let erfl_cfg = ErflConfig {
            hif_base,
            rx_ring_reg_off: [0x0000_0510, 0x0000_0520],
            rx_ring_desc_base: [0, 0],
            rx_ring_mask: [1023, 1023],
            rx_buf_base: 0,
            pg_ring_reg_off: [0x0000_0530, 0x0000_0540, 0x0000_0550],
            pg_ring_desc_base: [0, 0, 0],
            pg_ring_mask: [255, 511, 1023],
            rx_bufid_pool,
            msdu_pg_pool,
        };

        Self::from_configs(erxd_cfg, etxf_cfg, ec3l_cfg, erfl_cfg, 0xA5A5_1710)
    }

    #[inline(always)]
    pub const fn tx_mode(&self) -> NpuTxMode {
        self.etxf_cfg.mode
    }

    /// Reset all 5-Hart datapath state machines when applying a fresh firmware/host config.
    /// Explicitly flushes both Hart 2 (`etxf`) and Hart 5 (`etxf1`) private token caches.
    pub fn reset_states(&mut self, rng_seed: u32) {
        self.etxf.clear_tok_cache();
        self.etxf1.clear_tok_cache();
        self.erxd = ErxdState::new();
        self.etxf = EtxfState::new(rng_seed);
        self.etxf1 = EtxfState::new(rng_seed ^ 0x5A5A_5A5A);
        self.ec3l = Ec3lState::new();
        self.erfl = ErflState::new();
        npu_eagle_wifi::reset_live_tx_cidx();
    }

    /// S0 hot-path body for Hart 1 (`ERXD`), inlined into `.text.hot` entry shim by `npu-firmware`.
    /// Unified with `npu-firmware` to execute the real MT7996E RRO v3 path (`poll_batch_rro_v3`).
    #[inline(always)]
    pub fn hot_hart1_erxd<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if self.erxd_cfg.ind_cmd_ring_base == 0 {
            return 0;
        }
        let eagle_hal = MmioEagleHal::new(hal, 1);
        self.erxd.poll_batch_rro_v3(
            &eagle_hal,
            &self.erxd_cfg,
            &self.rro_addr_elem_bases,
            &self.erfl_cfg.msdu_pg_pool,
            &self.ec3l_cfg.rx_bufid_pool,
            self.erxd_budget,
        )
    }

    /// S0 hot-path body for Hart 2 (`ETXF`, Band 0 / 6G, DMA ch 1).
    /// Under `feature = "nputx0"` (`-DEAGLE_NO_TX_PUSH`), compiles to a strict no-push stub.
    #[inline(always)]
    pub fn hot_hart2_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        #[cfg(feature = "nputx0")]
        {
            let _ = hal;
            0
        }
        #[cfg(feature = "nputx1")]
        {
            if self.etxf_cfg.txd_space[0] == 0 || self.etxf_cfg.tx_ring_desc_base[0] == 0 {
                return 0;
            }
            let eagle_hal = MmioEagleHal::new(hal, 2);
            let total = self.etxf.poll_band_batch(
                &eagle_hal,
                &self.etxf_cfg,
                0,
                npu_hal_iface::dma_copy_ch::TX_BAND0,
                self.etxf_budget,
            );
            npu_eagle_wifi::mirror_live_tx_cidx_band(0, self.etxf.tx_cidx[0]);
            total
        }
    }

    /// S0 hot-path body for Hart 5 (`ETX1`, Band 1 / 5G, DMA ch 2).
    /// Under `feature = "nputx0"` (`-DEAGLE_NO_TX_PUSH`), compiles to a strict no-push stub.
    #[inline(always)]
    pub fn hot_hart5_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        #[cfg(feature = "nputx0")]
        {
            let _ = hal;
            0
        }
        #[cfg(feature = "nputx1")]
        {
            if self.etxf_cfg.txd_space[1] == 0 || self.etxf_cfg.tx_ring_desc_base[1] == 0 {
                return 0;
            }
            let eagle_hal = MmioEagleHal::new(hal, 5);
            let total = self.etxf1.poll_band_batch(
                &eagle_hal,
                &self.etxf_cfg,
                1,
                npu_hal_iface::dma_copy_ch::TX_BAND1,
                self.etxf_budget,
            );
            npu_eagle_wifi::mirror_live_tx_cidx_band(1, self.etxf1.tx_cidx[1]);
            total
        }
    }

    /// Cold/secondary Hart 3 host-adaptor queues (kept out of 8 KiB `.text.hot` I-Cache window).
    #[inline(never)]
    fn cold_ec3l_host_queues<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        let eagle_hal = MmioEagleHal::new(hal, 3);
        self.ec3l.try_init_hostadpt(&eagle_hal);
        #[cfg(feature = "nputx1")]
        let host_in = self
            .ec3l
            .drain_host_in(&eagle_hal, &self.ec3l_cfg, self.ec3l_budget);
        #[cfg(feature = "nputx0")]
        let host_in = 0u32;
        let out = self.ec3l.drain_out_queues(&eagle_hal, &self.ec3l_cfg);
        host_in.wrapping_add(out)
    }

    /// S0 hot-path body for Hart 3 (`EC3L`), inlined into `.text.hot` entry shim by `npu-firmware`.
    #[inline(always)]
    pub fn hot_hart3_ec3l<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if self.ec3l_cfg.txdone_desc_base == 0 && self.ec3l_cfg.txq_base[1] == 0 {
            return 0;
        }
        let eagle_hal = MmioEagleHal::new(hal, 3);
        let txdone = self
            .ec3l
            .poll_txdone(&eagle_hal, &self.ec3l_cfg, self.ec3l_budget);
        txdone.wrapping_add(self.cold_ec3l_host_queues(hal))
    }

    /// Cold/secondary Hart 4 MSDU PG ring refill (kept out of 8 KiB `.text.hot` I-Cache window).
    #[inline(never)]
    fn cold_erfl_pg_rings<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        let eagle_hal = MmioEagleHal::new(hal, 4);
        let mut total = 0u32;
        let mut r = 0u8;
        while r < 3 {
            total = total.wrapping_add(self.erfl.refill_pg_ring(
                &eagle_hal,
                &self.erfl_cfg,
                r,
                self.erfl_budget,
            ));
            r += 1;
        }
        total
    }

    /// S0 hot-path body for Hart 4 (`ERFL`), inlined into `.text.hot` entry shim by `npu-firmware`.
    #[inline(always)]
    pub fn hot_hart4_erfl<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if self.erfl_cfg.rx_buf_base == 0 || self.erfl_cfg.rx_ring_desc_base[0] == 0 {
            return 0;
        }
        let eagle_hal = MmioEagleHal::new(hal, 4);
        let mut total = 0u32;
        let mut r = 0u8;
        while r < 2 {
            total = total.wrapping_add(self.erfl.refill_rx_ring(
                &eagle_hal,
                &self.erfl_cfg,
                r,
                self.erfl_budget,
            ));
            r += 1;
        }
        total.wrapping_add(self.cold_erfl_pg_rings(hal))
    }
}

impl Neon4WifiHooks for EagleWifiHooks {
    #[inline(always)]
    fn poll_hart1_erxd<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        self.hot_hart1_erxd(hal)
    }

    #[inline(always)]
    fn poll_hart2_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        self.hot_hart2_etxf(hal)
    }

    #[inline(always)]
    fn poll_hart3_ec3l<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        self.hot_hart3_ec3l(hal)
    }

    #[inline(always)]
    fn poll_hart4_erfl<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        self.hot_hart4_erfl(hal)
    }

    #[inline(always)]
    fn poll_hart5_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        self.hot_hart5_etxf(hal)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;
    use npu_hal_iface::HartInfo;
    use npu_runtime::{HartRole, NpuRuntime};
    use npu_supervisor::operator::NullSandboxHook;

    struct MockHal {
        hart: u8,
        mem: RefCell<BTreeMap<u32, u32>>,
        cycles: RefCell<u32>,
        wb_inv_addrs: RefCell<std::vec::Vec<u32>>,
    }

    impl MockHal {
        fn new(hart: u8) -> Self {
            Self {
                hart,
                mem: RefCell::new(BTreeMap::new()),
                cycles: RefCell::new(100),
                wb_inv_addrs: RefCell::new(std::vec::Vec::new()),
            }
        }
        fn set(&self, addr: u32, val: u32) {
            self.mem.borrow_mut().insert(addr, val);
        }
        fn get(&self, addr: u32) -> u32 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
    }

    impl MmioOps for MockHal {
        fn read32(&self, addr: u32) -> u32 {
            self.get(addr)
        }
        fn write32(&self, addr: u32, val: u32) {
            // Bus-error status is sticky: the W1C DMA pre-clear write is ignored while
            // the register reads back as 0xFFFF_FFFF.
            if addr == regs::DMA_COPY_STATUS && self.get(addr) == u32::MAX {
                return;
            }
            self.set(addr, val);
        }
    }

    impl CacheOps for MockHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        fn dcache_wb_inv_line_0xfc0(&self, addr: u32) {
            self.wb_inv_addrs.borrow_mut().push(addr);
        }
    }

    impl CycleCounter for MockHal {
        fn mcycle(&self) -> u32 {
            let mut c = self.cycles.borrow_mut();
            *c = c.wrapping_add(10);
            *c
        }
    }

    impl HartInfo for MockHal {
        fn hart_id(&self) -> u8 {
            self.hart
        }
    }

    struct NoopMockGuard(u8);
    impl npu_hal_iface::HwMutexGuard for NoopMockGuard {
        fn mutex_id(&self) -> u8 {
            self.0
        }
    }
    impl HwMutexOps for MockHal {
        type Guard<'g>
            = NoopMockGuard
        where
            Self: 'g;
        fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
            (id < 32).then_some(NoopMockGuard(id))
        }
    }

    #[test]
    fn all_8_harts_step_through_runtime() {
        let mut rt = NpuRuntime::new(true, true, 0x8410_0000, 0x8411_0000, 10_000, 3);
        let mut wifi = EagleWifiHooks::new_an7581_default();
        let mut sandbox = NullSandboxHook;

        let hal0 = MockHal::new(0);
        rt.init_control_plane(&hal0, 0x8412_0000);
        let hal7 = MockHal::new(7);
        assert!(rt.init_hart7_tr471(&hal7));

        let expected_roles = [
            HartRole::SupervisorW3,
            HartRole::Erxd,
            HartRole::Etxf,
            HartRole::Ec3l,
            HartRole::Erfl,
            HartRole::TunnelAcl,
            HartRole::GovernanceTlmBypass,
            HartRole::TunnelTr471,
        ];

        for (h, &expected_role) in expected_roles.iter().enumerate() {
            let hal = MockHal::new(h as u8);
            let rep = rt
                .step_current_hart(&hal, &mut wifi, &mut sandbox)
                .expect("hart must step");
            assert_eq!(rep.hart_id, h as u8);
            assert!(rep.role == expected_role);
            assert_eq!(rep.heartbeat, 1);
        }
        assert_eq!(rt.total_ticks(), 8);
    }

    #[test]
    fn hart2_etxf_respects_nputx_build_feature() {
        let mut rt = NpuRuntime::new(true, false, 0x8410_0000, 0x8411_0000, 10_000, 3);
        let mut wifi = EagleWifiHooks::new_an7581_default();
        let mut sandbox = NullSandboxHook;
        let hal2 = MockHal::new(2);

        let tx_stage0 = 0x4401_0000;
        let tx_ring0 = 0x4402_0000;
        let txd_space0 = 0x4404_0000;
        let stage_txd = 0x4405_0000;
        wifi.etxf_cfg.tx_stage_base = [tx_stage0, 0];
        wifi.etxf_cfg.tx_ring_desc_base[0] = tx_ring0;
        wifi.etxf_cfg.txd_space = [txd_space0, txd_space0];

        hal2.set(tx_ring0 + 4, 0x8000_0000);
        hal2.set(tx_ring0 + 16 + 4, 0x8000_0000);
        hal2.set(tx_stage0, stage_txd);
        hal2.set(tx_stage0 + 4, 0x4408_0000);
        hal2.set(tx_stage0 + 8, (128 << 16) | 5);
        hal2.set(tx_stage0 + 12, 1);

        let rep = rt
            .step_current_hart(&hal2, &mut wifi, &mut sandbox)
            .expect("hart 2 step");

        let band0_cidx_reg = EAGLE_HIF0_LO + wifi.etxf_cfg.tx_ring_reg_off[0] + 0x08;
        #[cfg(feature = "nputx0")]
        {
            assert_eq!(BUILD_MODE_ID, 0);
            assert_eq!(wifi.tx_mode(), NpuTxMode::RxOnly);
            assert_eq!(rep.work_units, 0);
            assert_eq!(wifi.etxf.stats.host_tx_sent, 0);
            assert_eq!(wifi.etxf.stats.kicks, 0);
            assert_eq!(hal2.get(band0_cidx_reg), 0);
            assert_eq!(hal2.get(tx_ring0), 0);
        }

        #[cfg(feature = "nputx1")]
        {
            assert_eq!(BUILD_MODE_ID, 1);
            assert_eq!(wifi.tx_mode(), NpuTxMode::FullOffload);
            assert_eq!(rep.work_units, 1);
            assert_eq!(wifi.etxf.stats.host_tx_sent, 1);
            assert_eq!(wifi.etxf.stats.kicks, 1);
            assert_eq!(hal2.get(band0_cidx_reg), 1);
            assert_eq!(hal2.get(tx_ring0), (txd_space0 & 0x3FFF_FFFF) | 0x8000_0000);
        }
    }

    #[test]
    fn hart1_erxd_and_hart3_ec3l_bridge_flow() {
        let mut rt = NpuRuntime::new(true, false, 0x8410_0000, 0x8411_0000, 10_000, 3);
        let mut wifi = EagleWifiHooks::new_an7581_default();
        let mut sandbox = NullSandboxHook;
        let hal = MockHal::new(1);

        let ind_ring = 0x4505_0000;
        let sess_tbl = 0x4506_0000;
        let elem_ring = 0x4507_0000;
        let msdu_pg = 0x4508_0000;
        let txq1 = 0x4509_0000;
        let host_out0 = 0x450A_0000;
        let host_out1 = 0x450B_0000;
        let rx_pkt_buf = 0x0400_0000;

        wifi.erxd_cfg.ind_cmd_ring_base = ind_ring;
        wifi.erxd_cfg.session_tbl_base = sess_tbl;
        wifi.erxd_cfg.txq_base = [0, txq1];
        wifi.erxd_cfg.rx_pkt_buf_base = rx_pkt_buf;
        wifi.rro_addr_elem_bases[0] = elem_ring;
        wifi.ec3l_cfg.txq_base = [0, txq1];
        wifi.ec3l_cfg.rx_pkt_buf_base = rx_pkt_buf;
        wifi.ec3l_cfg.rx_bufid_pool = RxBufIdPool::new(0x450C_0000, 64);
        wifi.ec3l_cfg.rx_bufid_pool.init(&hal, 32);

        hal.set(regs::HOSTADPT_TX_DMA_PTR, host_out0);
        hal.set(regs::HOSTADPT_RX_DMA_PTR, host_out1);
        // RRO v3 ind_cmd[0]: seq_id=0, start_seq=0, ind_reason=0, ind_count=1, gen=0.
        hal.set(ind_ring, 0);
        hal.set(ind_ring + 4, 1);
        // Mark entry[1] with gen=1 (!= expected_gen=0) so poll_batch_rro_v3 stops after 1 command.
        hal.set(ind_ring + 12, 1 << 29);
        // addr_elem[0]: cur_phys = msdu_pg, rxd_count = 1 (bits 14:4), signature = 0 (bits 31:24).
        hal.set(elem_ring, msdu_pg);
        hal.set(elem_ring + 4, 1 << 4);
        hal.set(msdu_pg, 0x450E_0000);
        // LS0 = bit 30 = 1 (single-seg), pkt_len = 512
        hal.set(msdu_pg + 4, (1 << 31) | (1 << 30) | (512 << 16));
        hal.set(msdu_pg + 16, 7);
        hal.set(msdu_pg + 124, 0);

        let r1 = rt
            .step_current_hart(&hal, &mut wifi, &mut sandbox)
            .expect("hart 1 step");
        assert_eq!(r1.work_units, 1);
        assert_eq!(wifi.erxd.stats.single_seg_enqueued, 1);

        let hal3 = MockHal::new(3);
        *hal3.mem.borrow_mut() = hal.mem.borrow().clone();
        let r3 = rt
            .step_current_hart(&hal3, &mut wifi, &mut sandbox)
            .expect("hart 3 step");
        assert_eq!(r3.work_units, 1);
        assert_eq!(wifi.ec3l.stats.out_txq_drained, 1);
        assert_eq!(hal3.get(regs::hostadpt_rx_dma_idx(1)), 1);
        assert_eq!(hal3.get(host_out1) & 1, 1);
    }

    #[test]
    fn mmio_eagle_hal_forwards_0xfc0_and_guards_dma_copy() {
        let hal = MockHal::new(1);
        let eagle_hal = MmioEagleHal::new(&hal, 1);

        // 1. Verify dcache_wb_inv_line_0xfc0 forwards to inner HAL (not silent no-op).
        eagle_hal.dcache_wb_inv_line_0xfc0(0x8500_0040);
        assert_eq!(*hal.wb_inv_addrs.borrow(), std::vec![0x8500_0040]);

        // 2. Verify invalid dma_copy args (zero / u32::MAX src/dst, bad ch, len=0) fail cleanly.
        assert!(!eagle_hal.dma_copy(8, 0x8500_0000, 0x8501_0000, 64));
        assert!(!eagle_hal.dma_copy(0, 0x8500_0000, 0x8501_0000, 0));
        assert!(!eagle_hal.dma_copy(0, 0, 0x8501_0000, 64));
        assert!(!eagle_hal.dma_copy(0, 0x8500_0000, 0, 64));
        assert!(!eagle_hal.dma_copy(0, u32::MAX, 0x8501_0000, 64));
        assert!(!eagle_hal.dma_copy(0, 0x8500_0000, u32::MAX, 64));

        // 3. Verify bus-error status (0xFFFF_FFFF) fails both dma_copy and poll_dma_copy_done.
        hal.set(regs::DMA_COPY_STATUS, u32::MAX);
        assert!(!eagle_hal.dma_copy(0, 0x8500_0000, 0x8501_0000, 64));
        assert!(!eagle_hal.poll_dma_copy_done(1, 16));

        // 4. Verify bounded timeout returns false when status bit never asserts, and true when set.
        hal.set(regs::DMA_COPY_STATUS, 0);
        assert!(!eagle_hal.poll_dma_copy_done(1, 16));
        hal.set(regs::DMA_COPY_STATUS, 1);
        assert!(eagle_hal.poll_dma_copy_done(1, 16));
    }
}
