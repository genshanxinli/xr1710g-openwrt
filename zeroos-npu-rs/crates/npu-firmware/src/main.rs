#![no_std]
#![no_main]
#![allow(dead_code)]

//! Full 8-Hart ZeroOS-NPU-rs RV32IMC+Zicsr+Zifencei firmware for AN7581 + MT7996.
//!
//! Wires `npu_runtime::NpuRuntime::step_current_hart` across all 8 harts (0..=7)
//! with `npu_wifi_hooks::EagleWifiHooks` implementing `Neon4WifiHooks` (Harts 1–4)
//! and supports dual Cargo feature modes:
//! - default `nputx1`: full NPU Wi-Fi TX + RX offload
//! - `--no-default-features --features nputx0`: `-DEAGLE_NO_TX_PUSH` RX-only mode
//!
//! Architecture & hardware invariants:
//! - Single shared `FirmwareCluster` lives in `.dram_bss` (`0x841B0000..0x84200000`),
//!   the host-inaccessible private DRAM tail strictly after `SHARED_END` (`0x841ACA00`)
//!   and outside `FT_CMD_WIN` (`0x84140000..0x84180000`), keeping Data SRAM tiny.
//! - True lock-free 8-Hart static ownership partitioning (matching ClankerNPU and
//!   Blueprint §3.1): each hart exclusively owns its own state slice with zero global
//!   cluster mutex, eliminating AN7581 2-bit `hart % 4` HW_MUTEX port-aliasing stalls
//!   and maximizing 8-core 800 MHz parallelism (0 RV32A instructions).
//! - Single `DynHartHal` type prevents 8x monomorphization bloat in `.text.hot`.

use core::mem::MaybeUninit;
use core::ptr::{read_volatile, write_volatile};

mod boot;
mod op_sandbox;

use an7581_npu_hal::{
    dcache_inv_line_0xfc2, fence_i, fence_r, fence_rw, read_mcycle, read_mhartid,
};
use npu_abi_spec::ppe::PpeFuncId;
use npu_hal_iface::{
    regs, CacheOps, CycleCounter, HartInfo, HwMutexGuard, HwMutexOps, MmioOps, HW_MUTEX_BASE,
};
use npu_mbox_abi::MboxError;
use npu_mbox_sram::{
    mbox_hw::{MboxAuxHandler, MboxHw, MBOX_INT_STS},
    ndbg::{loop_tag, NdbgCounter, NdbgWindow},
};
use npu_runtime::{Neon4WifiHooks, NpuRuntime};
use npu_wifi_hooks::{npu_eagle_wifi, EagleWifiHooks, BUILD_MODE_ID, BUILD_NPU_TX_MODE};
use npu_wifi_init::{sram_layout::sram_block_addr, WifiInitContext, WifiInitMboxAdapter};
use op_sandbox::Hart6SandboxHook;

const NPU_CTRL_READY_INIT: u32 = 0x0000_C712;
const NPU_CTRL_READY_MAGIC: u32 = 0xC712_D00E;
const NPU_SCU_RSTCTRL1: u32 = 0x1EC1_1834;
const NPU_SCU_RST_ALL: u32 = 0x1000_1788;
const NPU_THREAD_ENABLE: u32 = 0x1EC0_0F00;
const TDMA_RING0_BASE: u32 = 0x8410_0000;
const TDMA_RING1_BASE: u32 = 0x8411_0000;
const FRAG_TIMEOUT_TICKS: u32 = 800_000_000;
const OPERATOR_FAULT_THRESHOLD: u32 = 3;

#[cfg(feature = "nputx1")]
const NPU_FW_VERSION_STR: &[u8] = b"ZeroOS-NPU-rs 0.1.0 nputx1";
#[cfg(feature = "nputx0")]
const NPU_FW_VERSION_STR: &[u8] = b"ZeroOS-NPU-rs 0.1.0 nputx0";

/// Initialized Data SRAM image (`en7581_MT7996_npu_data.bin` at `0x3E900000`).
/// Mirrors `ClankerNPU/npu_globals.c` AN7581 4-timer tables + ZeroOS build mode header.
#[repr(C, align(4))]
pub struct NpuBootData {
    pub npu_max_frame_size: u32,
    pub fw_magic: u32,
    pub build_mode: u32,
    pub abi_version: u32,
    pub timer_irq_map: [u32; 4],
    pub timer_clr_bit: [u32; 4],
    pub timer_bit_map: [u32; 4],
    pub timer_counter_reg: [u32; 4],
    pub timer_reload_reg: [u32; 4],
}

#[used]
#[no_mangle]
#[link_section = ".data.npu_boot"]
pub static mut NPU_BOOT_DATA: NpuBootData = NpuBootData {
    npu_max_frame_size: 1500,
    fw_magic: 0x5A4F_5334, // "ZOS4"
    build_mode: BUILD_MODE_ID,
    abi_version: 2,
    timer_irq_map: [18, 19, 20, 21],
    timer_clr_bit: [16, 17, 18, 21],
    timer_bit_map: [0, 1, 2, 5],
    timer_counter_reg: [0x1EC1_0108, 0x1EC1_0110, 0x1EC1_0118, 0x1EC1_0130],
    timer_reload_reg: [0x1EC1_0104, 0x1EC1_010C, 0x1EC1_0114, 0x1EC1_012C],
};

#[link_section = ".data"]
#[no_mangle]
static mut NPU_CTRL_READY: u32 = NPU_CTRL_READY_INIT;

/// Per-hart monotonic beat counters and safe-point flags in SRAM `.bss` (each slot written
/// exclusively by its owning hart `0..=7`, read by Hart 0 W3 supervisor).
static mut HART_BEATS: [u32; 8] = [0; 8];
static mut HART_SAFE: [u32; 8] = [0; 8];
/// Release/acquire flag published by Hart 0 (`1` = Wi-Fi datapath active, `0` = quiescent).
static mut WIFI_ACTIVE: u32 = 0;

/// Single concrete HAL type shared by all 8 harts to avoid 8x monomorphization bloat.
struct DynHartHal {
    hart_id: u8,
}

impl HartInfo for DynHartHal {
    #[inline(always)]
    fn hart_id(&self) -> u8 {
        self.hart_id
    }
}

impl CycleCounter for DynHartHal {
    #[inline(always)]
    fn mcycle(&self) -> u32 {
        read_mcycle()
    }
}

impl CacheOps for DynHartHal {
    #[inline(always)]
    fn fence_rw(&self) {
        fence_rw();
    }

    #[inline(always)]
    fn fence_r(&self) {
        fence_r();
    }

    #[inline(always)]
    fn dcache_inv_line_0xfc2(&self, addr: u32) {
        dcache_inv_line_0xfc2(addr);
    }
}

impl MmioOps for DynHartHal {
    #[inline(always)]
    fn read32(&self, addr: u32) -> u32 {
        #[cfg(target_arch = "riscv32")]
        unsafe {
            read_volatile(addr as *const u32)
        }
        #[cfg(not(target_arch = "riscv32"))]
        {
            let _ = addr;
            0
        }
    }

    #[inline(always)]
    fn write32(&self, addr: u32, val: u32) {
        #[cfg(target_arch = "riscv32")]
        unsafe {
            write_volatile(addr as *mut u32, val);
        }
        #[cfg(not(target_arch = "riscv32"))]
        let _ = (addr, val);
    }
}

const HW_MUTEX_OFF_MASK: u32 = 0x7C;
#[cfg(target_arch = "riscv32")]
const HW_MUTEX_HELD: u32 = 0x0001_0000;

#[inline(always)]
const fn dyn_hw_mutex_hart_off(hart: u8) -> u32 {
    ((hart as u32) << 10) & 0xC00
}

#[cfg(target_arch = "riscv32")]
#[inline(always)]
const fn dyn_hw_mutex_status_addr(hart: u8, off: u32) -> u32 {
    HW_MUTEX_BASE + dyn_hw_mutex_hart_off(hart) + off
}

#[cfg(target_arch = "riscv32")]
#[inline(always)]
const fn dyn_hw_mutex_acq_addr(off: u32) -> u32 {
    HW_MUTEX_BASE + 0x180 + off
}

#[inline(always)]
const fn dyn_hw_mutex_rel_addr(hart: u8, off: u32) -> u32 {
    HW_MUTEX_BASE + 0x200 + dyn_hw_mutex_hart_off(hart) + off
}

struct DynHwMutexGuard<'a> {
    hal: &'a DynHartHal,
    id: u8,
}

impl HwMutexGuard for DynHwMutexGuard<'_> {
    #[inline(always)]
    fn mutex_id(&self) -> u8 {
        self.id
    }

    #[inline(always)]
    fn owner_hart(&self) -> u8 {
        self.hal.hart_id
    }
}

impl Drop for DynHwMutexGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.hal.fence_rw();
        let off = ((self.id as u32) << 2) & HW_MUTEX_OFF_MASK;
        #[cfg(target_arch = "riscv32")]
        self.hal.write32(
            dyn_hw_mutex_rel_addr(self.hal.hart_id, off),
            (self.hal.hart_id as u32) << 8,
        );
        #[cfg(not(target_arch = "riscv32"))]
        let _ = (dyn_hw_mutex_rel_addr(self.hal.hart_id, off), off);
    }
}

impl HwMutexOps for DynHartHal {
    type Guard<'a>
        = DynHwMutexGuard<'a>
    where
        Self: 'a;

    #[inline(always)]
    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        if id >= 32 {
            return None;
        }
        let off = ((id as u32) << 2) & HW_MUTEX_OFF_MASK;
        #[cfg(target_arch = "riscv32")]
        {
            self.write32(
                dyn_hw_mutex_acq_addr(off),
                ((self.hart_id as u32) << 8) | 0x40,
            );
            let sts = self.read32(dyn_hw_mutex_status_addr(self.hart_id, off));
            if (sts & HW_MUTEX_HELD) == 0 || ((sts >> 8) & 0xFF) != (self.hart_id as u32) {
                return None;
            }
        }
        #[cfg(not(target_arch = "riscv32"))]
        let _ = off;
        self.fence_rw();
        Some(DynHwMutexGuard { hal: self, id })
    }
}

struct PpeAuxHandler<'a, H: MmioOps> {
    ndbg: &'a NdbgWindow,
    hal: &'a H,
}

impl<H: MmioOps> MboxAuxHandler for PpeAuxHandler<'_, H> {
    fn on_ppe(&mut self, func: PpeFuncId, _words: &mut [u32]) -> Result<u16, MboxError> {
        self.ndbg.inc_counter(self.hal, NdbgCounter::PpeMails);
        self.ndbg
            .set_counter(self.hal, NdbgCounter::PpeLast, func as u32);
        match func {
            PpeFuncId::SetWait
            | PpeFuncId::HwnatInit
            | PpeFuncId::HwnatDeinit
            | PpeFuncId::Api => Ok(1),
            PpeFuncId::FlowStatsSetup => Ok(0),
        }
    }

    fn on_aux(
        &mut self,
        _mbox_idx: u32,
        _func_idx: u32,
        _base_ptr: u32,
        _max_cnt: u32,
        _words: &mut [u32],
    ) -> u32 {
        1
    }
}

/// Thin `.text.hot` wrapper around `EagleWifiHooks` so `npu-eagle-wifi` S0 hot paths
/// are placed inside `[__text_hot_start, __text_hot_end)` while `npu-wifi-hooks` stays
/// strictly `#![forbid(unsafe_code)]`.
struct HotEagleWifiHooks {
    inner: EagleWifiHooks,
    active: bool,
    rro_addr_elem_bases: [u32; 128],
}

impl HotEagleWifiHooks {
    const fn new_an7581_default() -> Self {
        Self {
            inner: EagleWifiHooks::new_an7581_default(),
            active: false,
            rro_addr_elem_bases: [0; 128],
        }
    }
    // Keep HotEagleWifiHooks `Neon4WifiHooks` impl intact for trait compliance, while
    // bare-metal 8-hart loops below take strictly disjoint per-hart `&mut` field refs.
    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart1_erxd_disjoint<H: MmioOps + CacheOps + CycleCounter>(
        erxd: &mut npu_eagle_wifi::ErxdState,
        erxd_cfg: &npu_eagle_wifi::ErxdConfig,
        rro_addr_elem_bases: &[u32; 128],
        msdu_pg_pool: &npu_eagle_wifi::MsduPgPool,
        budget: u32,
        hal: &H,
    ) -> u32 {
        if erxd_cfg.ind_cmd_ring_base == 0 {
            return 0;
        }
        let eagle_hal = npu_wifi_hooks::MmioEagleHal::new(hal, 1);
        erxd.poll_batch_rro_v3(&eagle_hal, erxd_cfg, rro_addr_elem_bases, msdu_pg_pool, budget)
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart2_etxf_disjoint<H: MmioOps + CacheOps + CycleCounter>(
        etxf: &mut npu_eagle_wifi::EtxfState,
        etxf_cfg: &npu_eagle_wifi::EtxfConfig,
        tdma_rr: &mut u8,
        budget: u32,
        hal: &H,
    ) -> u32 {
        #[cfg(feature = "nputx0")]
        {
            let _ = (etxf, etxf_cfg, tdma_rr, budget, hal);
            0
        }
        #[cfg(feature = "nputx1")]
        {
            if etxf_cfg.txd_pool_base == 0 || etxf_cfg.tx_ring_desc_base[0] == 0 {
                return 0;
            }
            let eagle_hal = npu_wifi_hooks::MmioEagleHal::new(hal, 2);
            let ring = *tdma_rr & 1;
            *tdma_rr = tdma_rr.wrapping_add(1);
            etxf.poll_batch(&eagle_hal, etxf_cfg, ring, budget)
        }
    }

    #[inline(never)]
    fn cold_hart3_host_queues<H: MmioOps + CacheOps + CycleCounter>(
        ec3l: &mut npu_eagle_wifi::Ec3lState,
        ec3l_cfg: &npu_eagle_wifi::Ec3lConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        let eagle_hal = npu_wifi_hooks::MmioEagleHal::new(hal, 3);
        let host_in = ec3l.drain_host_in(&eagle_hal, ec3l_cfg, budget);
        let out = ec3l.drain_out_queues(&eagle_hal, ec3l_cfg);
        host_in.wrapping_add(out)
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart3_ec3l_disjoint<H: MmioOps + CacheOps + CycleCounter>(
        ec3l: &mut npu_eagle_wifi::Ec3lState,
        ec3l_cfg: &npu_eagle_wifi::Ec3lConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        if ec3l_cfg.txdone_desc_base == 0 && ec3l_cfg.txq_base == 0 {
            return 0;
        }
        let eagle_hal = npu_wifi_hooks::MmioEagleHal::new(hal, 3);
        let txdone = ec3l.poll_txdone(&eagle_hal, ec3l_cfg, budget);
        txdone.wrapping_add(Self::cold_hart3_host_queues(ec3l, ec3l_cfg, budget, hal))
    }

    #[inline(never)]
    fn cold_hart4_pg_rings<H: MmioOps + CacheOps + CycleCounter>(
        erfl: &mut npu_eagle_wifi::ErflState,
        erfl_cfg: &npu_eagle_wifi::ErflConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        let eagle_hal = npu_wifi_hooks::MmioEagleHal::new(hal, 4);
        let mut total = 0u32;
        let mut pg = 0u8;
        while pg < 3 {
            total = total.wrapping_add(erfl.refill_pg_ring(&eagle_hal, erfl_cfg, pg, budget));
            pg += 1;
        }
        total
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart4_erfl_disjoint<H: MmioOps + CacheOps + CycleCounter>(
        erfl: &mut npu_eagle_wifi::ErflState,
        erfl_cfg: &npu_eagle_wifi::ErflConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        if erfl_cfg.rx_buf_base == 0 || erfl_cfg.rx_ring_desc_base[0] == 0 {
            return 0;
        }
        let eagle_hal = npu_wifi_hooks::MmioEagleHal::new(hal, 4);
        let mut total = 0u32;
        let mut r = 0u8;
        while r < 2 {
            total = total.wrapping_add(erfl.refill_rx_ring(&eagle_hal, erfl_cfg, r, budget));
            r += 1;
        }
        total.wrapping_add(Self::cold_hart4_pg_rings(erfl, erfl_cfg, budget, hal))
    }
}

impl Neon4WifiHooks for HotEagleWifiHooks {
    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart1_erxd<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active || self.inner.erxd_cfg.ind_cmd_ring_base == 0 {
            return 0;
        }
        let eagle_hal = npu_wifi_hooks::MmioEagleHal::new(hal, 1);
        self.inner.erxd.poll_batch_rro_v3(
            &eagle_hal,
            &self.inner.erxd_cfg,
            &self.rro_addr_elem_bases,
            &self.inner.erfl_cfg.msdu_pg_pool,
            self.inner.erxd_budget,
        )
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart2_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active {
            return 0;
        }
        self.inner.hot_hart2_etxf(hal)
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart3_ec3l<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active {
            return 0;
        }
        self.inner.hot_hart3_ec3l(hal)
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart4_erfl<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active {
            return 0;
        }
        self.inner.hot_hart4_erfl(hal)
    }
}

struct FirmwareCluster {
    rt: NpuRuntime,
    wifi: HotEagleWifiHooks,
    sandbox: Hart6SandboxHook,
    mbox: MboxHw,
    ndbg: NdbgWindow,
    wifi_init: WifiInitContext,
    wifi_cfg_applied: bool,
}

impl FirmwareCluster {
    const fn new() -> Self {
        Self {
            rt: NpuRuntime::new(
                true,
                true,
                TDMA_RING0_BASE,
                TDMA_RING1_BASE,
                FRAG_TIMEOUT_TICKS,
                OPERATOR_FAULT_THRESHOLD,
            ),
            wifi: HotEagleWifiHooks::new_an7581_default(),
            sandbox: Hart6SandboxHook::new(),
            mbox: MboxHw::new(),
            ndbg: NdbgWindow::new(),
            wifi_init: WifiInitContext::new(),
            wifi_cfg_applied: false,
        }
    }
}

/// Single 8-Hart shared cluster state placed in private DRAM tail `.dram_bss`
/// (`0x841B0000..0x84200000`, strictly outside `FT_CMD_WIN` and all ABI windows).
/// Accessed through its uncached DRAM alias (`-0x4000_0000` -> `0x441B0000`) on RV32
/// so all 8 harts observe coherent shared state without D-cache snoop assumptions.
#[link_section = ".dram_bss"]
static mut CLUSTER_STORAGE: MaybeUninit<FirmwareCluster> = MaybeUninit::uninit();

/// Compile-time template in `.rodata` copied word-by-word into `CLUSTER_STORAGE` by Hart 0
/// with O(1) stack usage (eliminates 40 KiB stack frame in `rust_npu_main`).
static CLUSTER_INIT_TEMPLATE: FirmwareCluster = FirmwareCluster::new();

const DRAM_UNCACHED_DELTA: usize = 0x4000_0000;

#[inline(always)]
unsafe fn cluster_uncached_ptr() -> *mut FirmwareCluster {
    let raw = (&raw mut CLUSTER_STORAGE) as usize;
    #[cfg(target_arch = "riscv32")]
    {
        (raw - DRAM_UNCACHED_DELTA) as *mut FirmwareCluster
    }
    #[cfg(not(target_arch = "riscv32"))]
    {
        raw as *mut FirmwareCluster
    }
}

#[inline(never)]
unsafe fn init_cluster_in_place() {
    let src = (&raw const CLUSTER_INIT_TEMPLATE) as *const u32;
    let dst = cluster_uncached_ptr() as *mut u32;
    let words = core::mem::size_of::<FirmwareCluster>() / core::mem::size_of::<u32>();
    let mut i = 0usize;
    while i < words {
        write_volatile(dst.add(i), read_volatile(src.add(i)));
        i += 1;
    }
    fence_rw();
}

#[inline(always)]
fn wifi_is_active() -> bool {
    let v = unsafe { read_volatile(&raw const WIFI_ACTIVE) };
    if v != 0 {
        fence_r();
        true
    } else {
        false
    }
}

#[inline(always)]
fn set_wifi_active(active: bool) {
    fence_rw();
    unsafe {
        write_volatile(&raw mut WIFI_ACTIVE, if active { 1 } else { 0 });
    }
    fence_rw();
}

#[inline(always)]
fn record_local_beat(hart_id: u8, beat: u32, safe: bool) {
    let idx = (hart_id & 7) as usize;
    unsafe {
        let bp = (&raw mut HART_BEATS) as *mut u32;
        let sp = (&raw mut HART_SAFE) as *mut u32;
        write_volatile(bp.add(idx), beat);
        write_volatile(sp.add(idx), if safe { 1 } else { 0 });
    }
}

#[inline(always)]
fn wait_ctrl_ready() {
    loop {
        let ready = unsafe { read_volatile(&raw const NPU_CTRL_READY) };
        if ready == NPU_CTRL_READY_MAGIC {
            fence_r();
            return;
        }
        core::hint::spin_loop();
    }
}

#[inline(never)]
fn service_hart0_mbox_and_ndbg(cluster: *mut FirmwareCluster, hal: &DynHartHal) -> bool {
    unsafe {
        let _ = (*cluster).ndbg.poll_and_service(hal, 0, hal.mcycle());
        let pending = hal.read32(MBOX_INT_STS) & 0xFF;
        if pending != 0 {
            let mut q = 0u8;
            while q < 8 {
                if (pending & (1u32 << q)) != 0 {
                    let qhal = DynHartHal { hart_id: q };
                    let mut wifi_adapter =
                        WifiInitMboxAdapter::new(&mut (*cluster).wifi_init, &qhal);
                    let mut aux = PpeAuxHandler {
                        ndbg: &(*cluster).ndbg,
                        hal: &qhal,
                    };
                    let _ = (*cluster).mbox.mbox_isr(
                        &qhal,
                        8 + (q as u32),
                        &mut wifi_adapter,
                        &mut aux,
                        Some(&(*cluster).ndbg),
                    );
                }
                q += 1;
            }
            if (*cluster).wifi_init.hw_stopped {
                set_wifi_active(false);
                (*cluster).wifi.active = false;
                (*cluster).wifi_cfg_applied = false;
                delay_cycles(hal, 8_000);
            }
            if (*cluster).wifi_init.init_done
                && !(*cluster).wifi_init.hw_stopped
                && !(*cluster).wifi_cfg_applied
            {
                set_wifi_active(false);
                delay_cycles(hal, 8_000);
                if let Some(cfgs) = (*cluster).wifi_init.build_all_hart_configs() {
                    (*cluster).wifi.inner.erxd_cfg = cfgs.erxd;
                    (*cluster).wifi.inner.etxf_cfg = cfgs.etxf;
                    (*cluster).wifi.inner.etxf_cfg.mode = BUILD_NPU_TX_MODE;
                    (*cluster).wifi.inner.ec3l_cfg = cfgs.ec3l;
                    (*cluster).wifi.inner.erfl_cfg = cfgs.erfl;
                    (*cluster).wifi.rro_addr_elem_bases =
                        (*cluster).wifi_init.rro_addr_elem_bases;
                    (*cluster).wifi.inner.reset_states(0xA5A5_1710);
                    (*cluster).wifi.active = true;
                    (*cluster).wifi_cfg_applied = true;
                    set_wifi_active(true);
                }
            }
            true
        } else {
            false
        }
    }
}

#[inline(always)]
fn delay_cycles(hal: &DynHartHal, cycles: u32) {
    let start = hal.mcycle();
    let mut spins = 0u32;
    while hal.mcycle().wrapping_sub(start) < cycles && spins < cycles {
        core::hint::spin_loop();
        spins += 1;
    }
}

#[inline(never)]
fn delay_ms_mcycle(hal: &DynHartHal, ms: u32) {
    let mut i = 0u32;
    while i < ms {
        delay_cycles(hal, 800_000);
        i += 1;
    }
}

#[inline(never)]
fn run_hart0(cluster: *mut FirmwareCluster) -> ! {
    let hal = DynHartHal { hart_id: 0 };
    let mut beat = 0u32;
    let mut beats = [0u32; 8];
    let mut safe = [false; 8];
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(0, beat, false);
        let _ = unsafe { (*cluster).ndbg.beat(&hal, 0) };
        let had_mail = service_hart0_mbox_and_ndbg(cluster, &hal);

        if !had_mail {
            let mut h = 0usize;
            while h < 8 {
                unsafe {
                    let bp = (&raw const HART_BEATS) as *const u32;
                    let sp = (&raw const HART_SAFE) as *const u32;
                    beats[h] = read_volatile(bp.add(h));
                    safe[h] = read_volatile(sp.add(h)) != 0;
                    (*cluster)
                        .rt
                        .w3
                        .record_hart_beat(h as u8, beats[h], safe[h]);
                }
                h += 1;
            }
            let _ = unsafe { (*cluster).rt.w3.hart0_poll(&hal, &beats, &safe) };
            record_local_beat(0, beat, true);
            delay_cycles(&hal, 8_000);
        } else {
            record_local_beat(0, beat, true);
        }
    }
}

#[inline(never)]
fn run_hart1_erxd(wifi: *mut HotEagleWifiHooks) -> ! {
    let hal = DynHartHal { hart_id: 1 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_work_cyc = 0u32;
    let mut acc_frames = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(1, beat, false);
        let _ = ndbg.beat(&hal, 1);
        if !wifi_is_active() {
            let now = hal.mcycle();
            acc_total = acc_total.wrapping_add(now.wrapping_sub(last_cyc));
            last_cyc = now;
            acc_iters = acc_iters.wrapping_add(1);
            if acc_iters >= 16 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H1TotalCycles, acc_total);
                acc_total = 0;
                acc_iters = 0;
            }
            record_local_beat(1, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            HotEagleWifiHooks::poll_hart1_erxd_disjoint(
                &mut (*wifi).inner.erxd,
                &(*wifi).inner.erxd_cfg,
                &(*wifi).rro_addr_elem_bases,
                &(*wifi).inner.erfl_cfg.msdu_pg_pool,
                (*wifi).inner.erxd_budget,
                &hal,
            )
        };
        let p1 = hal.mcycle();
        let dt = p1.wrapping_sub(p0);
        let loop_dt = p1.wrapping_sub(last_cyc);
        last_cyc = p1;
        acc_busy = acc_busy.wrapping_add(dt);
        acc_total = acc_total.wrapping_add(loop_dt);
        if work > 0 {
            acc_work_cyc = acc_work_cyc.wrapping_add(dt);
            acc_frames = acc_frames.wrapping_add(work);
        }
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 || work > 0 {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H1BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H1TotalCycles, acc_total);
            if acc_frames > 0 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H1WorkCycles, acc_work_cyc);
                let _ = ndbg.add_counter(&hal, NdbgCounter::H1WorkFrames, acc_frames);
                let _ = ndbg.add_counter(&hal, NdbgCounter::WifiRxPkts, acc_frames);
                acc_work_cyc = 0;
                acc_frames = 0;
            }
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(1, beat, true);
        if work == 0 {
            delay_cycles(&hal, 8_000);
        }
    }
}

#[inline(never)]
fn run_hart2_etxf(wifi: *mut HotEagleWifiHooks) -> ! {
    let hal = DynHartHal { hart_id: 2 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut tdma_rr = 0u8;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_work_cyc = 0u32;
    let mut acc_frames = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(2, beat, false);
        let _ = ndbg.beat(&hal, 2);
        if !wifi_is_active() {
            let now = hal.mcycle();
            acc_total = acc_total.wrapping_add(now.wrapping_sub(last_cyc));
            last_cyc = now;
            acc_iters = acc_iters.wrapping_add(1);
            if acc_iters >= 16 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H2TotalCycles, acc_total);
                acc_total = 0;
                acc_iters = 0;
            }
            record_local_beat(2, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            HotEagleWifiHooks::poll_hart2_etxf_disjoint(
                &mut (*wifi).inner.etxf,
                &(*wifi).inner.etxf_cfg,
                &mut tdma_rr,
                (*wifi).inner.etxf_budget,
                &hal,
            )
        };
        let p1 = hal.mcycle();
        let dt = p1.wrapping_sub(p0);
        let loop_dt = p1.wrapping_sub(last_cyc);
        last_cyc = p1;
        acc_busy = acc_busy.wrapping_add(dt);
        acc_total = acc_total.wrapping_add(loop_dt);
        if work > 0 {
            acc_work_cyc = acc_work_cyc.wrapping_add(dt);
            acc_frames = acc_frames.wrapping_add(work);
        }
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 || work > 0 {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H2BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H2TotalCycles, acc_total);
            if acc_frames > 0 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H2WorkCycles, acc_work_cyc);
                let _ = ndbg.add_counter(&hal, NdbgCounter::H2WorkFrames, acc_frames);
                let _ = ndbg.add_counter(&hal, NdbgCounter::WifiTxPkts, acc_frames);
                acc_work_cyc = 0;
                acc_frames = 0;
            }
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(2, beat, true);
        if work == 0 {
            delay_cycles(&hal, 12_000);
        }
    }
}

#[inline(never)]
fn run_hart3_ec3l(wifi: *mut HotEagleWifiHooks) -> ! {
    let hal = DynHartHal { hart_id: 3 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(3, beat, false);
        let _ = ndbg.beat(&hal, 3);
        if !wifi_is_active() {
            let now = hal.mcycle();
            acc_total = acc_total.wrapping_add(now.wrapping_sub(last_cyc));
            last_cyc = now;
            acc_iters = acc_iters.wrapping_add(1);
            if acc_iters >= 16 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H3TotalCycles, acc_total);
                acc_total = 0;
                acc_iters = 0;
            }
            record_local_beat(3, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            HotEagleWifiHooks::poll_hart3_ec3l_disjoint(
                &mut (*wifi).inner.ec3l,
                &(*wifi).inner.ec3l_cfg,
                (*wifi).inner.ec3l_budget,
                &hal,
            )
        };
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 || work > 0 {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H3BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H3TotalCycles, acc_total);
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(3, beat, true);
        if work == 0 {
            delay_cycles(&hal, 16_000);
        }
    }
}

#[inline(never)]
fn run_hart4_erfl(wifi: *mut HotEagleWifiHooks) -> ! {
    let hal = DynHartHal { hart_id: 4 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(4, beat, false);
        let _ = ndbg.beat(&hal, 4);
        if !wifi_is_active() {
            let now = hal.mcycle();
            acc_total = acc_total.wrapping_add(now.wrapping_sub(last_cyc));
            last_cyc = now;
            acc_iters = acc_iters.wrapping_add(1);
            if acc_iters >= 16 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H4TotalCycles, acc_total);
                acc_total = 0;
                acc_iters = 0;
            }
            record_local_beat(4, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            HotEagleWifiHooks::poll_hart4_erfl_disjoint(
                &mut (*wifi).inner.erfl,
                &(*wifi).inner.erfl_cfg,
                (*wifi).inner.erfl_budget,
                &hal,
            )
        };
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 || work > 0 {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H4BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H4TotalCycles, acc_total);
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(4, beat, true);
        if work == 0 {
            delay_cycles(&hal, 16_000);
        }
    }
}

#[inline(never)]
fn run_hart5_tunnel_acl(rt: *mut NpuRuntime) -> ! {
    let hal = DynHartHal { hart_id: 5 };
    let mut beat = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(5, beat, false);
        let _ = NdbgWindow::new().beat(&hal, 5);
        unsafe {
            let _ = (*rt).tunnel_h5.poll_mib_cmd(&hal, 5);
            let _ = (*rt).fasttab.poll_mib(&hal, &hal);
            let _ = (*rt).tunnel_h5.frag.sweep_timeouts(hal.mcycle());
        }
        record_local_beat(5, beat, true);
        delay_cycles(&hal, 16_000);
    }
}

#[inline(never)]
fn run_hart6_governance(rt: *mut NpuRuntime, sandbox: *mut Hart6SandboxHook) -> ! {
    let hal = DynHartHal { hart_id: 6 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut seen_sig: [(u32, u32, u32); 4] = [(0, 0, 0); 4];
    let mut scan_div: u32 = 0;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(6, beat, false);
        let _ = ndbg.beat(&hal, 6);
        scan_div = scan_div.wrapping_add(1);
        if scan_div >= 64 {
            scan_div = 0;
            let mut s = 0usize;
            while s < regs::OP_SLOT_COUNT {
                let cached_base = regs::OP_SLOT_BASE + (s as u32) * regs::OP_SLOT_SIZE;
                #[cfg(target_arch = "riscv32")]
                let read_base = cached_base.wrapping_sub(DRAM_UNCACHED_DELTA as u32);
                #[cfg(not(target_arch = "riscv32"))]
                let read_base = cached_base;

                let magic = hal.read32(read_base);
                let gen = hal.read32(read_base + 0x10);
                let crc = hal.read32(read_base + 0x7C);
                if (magic, gen, crc) != seen_sig[s] {
                    seen_sig[s] = (magic, gen, crc);
                    unsafe {
                        if magic == 0 {
                            (*rt).operator.unload_slot(s as u8);
                            let _ = (*rt).operator.try_recover(&hal);
                            ndbg.set_counter(
                                &hal,
                                NdbgCounter::AotLoadedMask,
                                (*rt).operator.loaded_mask(),
                            );
                            ndbg.set_counter(
                                &hal,
                                NdbgCounter::AotBypassState,
                                (*rt).operator.bypass_stats().state as u32,
                            );
                        } else if magic == npu_supervisor::operator::OP_SLOT_MAGIC {
                            match (*rt)
                                .operator
                                .load_and_verify_opa2_slot(&hal, &hal, s as u8, read_base)
                            {
                                Ok(meta) => {
                                    fence_i();
                                    ndbg.set_counter(
                                        &hal,
                                        NdbgCounter::AotLoadedMask,
                                        (*rt).operator.loaded_mask(),
                                    );
                                    ndbg.set_counter(
                                        &hal,
                                        NdbgCounter::AotLastSlotGen,
                                        ((s as u32) << 24) | (meta.generation & 0x00FF_FFFF),
                                    );
                                    ndbg.set_counter(
                                        &hal,
                                        NdbgCounter::AotBypassState,
                                        (*rt).operator.bypass_stats().state as u32,
                                    );
                                }
                                Err(fault) => {
                                    (*rt).operator.unload_slot(s as u8);
                                    let _ = ndbg.inc_counter(&hal, NdbgCounter::AotFaultCount);
                                    ndbg.set_counter(
                                        &hal,
                                        NdbgCounter::AotLastFault,
                                        0x8000_0000 | (fault as u32),
                                    );
                                    ndbg.set_counter(
                                        &hal,
                                        NdbgCounter::AotLoadedMask,
                                        (*rt).operator.loaded_mask(),
                                    );
                                }
                            }
                        }
                    }
                }
                s += 1;
            }
        }
        let is_bypass = unsafe {
            let _ = (*rt).dp_arena.poll_mib30(&hal);
            match (*rt)
                .operator
                .poll_tick(&hal, &hal, &hal, &mut (*rt).tlm, &mut *sandbox)
            {
                Ok(Some((_slot_id, cycles))) => {
                    let _ = ndbg.inc_counter(&hal, NdbgCounter::AotExecCount);
                    ndbg.set_counter(&hal, NdbgCounter::AotLastCycles, cycles);
                    ndbg.set_counter(&hal, NdbgCounter::AotLastRet, (*sandbox).last_ret);
                    ndbg.set_counter(
                        &hal,
                        NdbgCounter::AotBypassState,
                        (*rt).operator.bypass_stats().state as u32,
                    );
                }
                Ok(None) => {}
                Err(fault) => {
                    if fault != npu_supervisor::operator::OperatorFault::Bypassed {
                        let _ = ndbg.inc_counter(&hal, NdbgCounter::AotFaultCount);
                        ndbg.set_counter(&hal, NdbgCounter::AotLastCycles, (*sandbox).last_cycles);
                        ndbg.set_counter(&hal, NdbgCounter::AotLastRet, (*sandbox).last_ret);
                        ndbg.set_counter(
                            &hal,
                            NdbgCounter::AotLastFault,
                            ((fault as u32) << 16) | ((*sandbox).last_cause & 0xFFFF),
                        );
                        ndbg.set_counter(
                            &hal,
                            NdbgCounter::AotBypassState,
                            (*rt).operator.bypass_stats().state as u32,
                        );
                    }
                }
            }
            (*rt).operator.is_bypass()
        };
        record_local_beat(6, beat, !is_bypass);
        delay_cycles(&hal, 16_000);
    }
}

#[inline(never)]
fn run_hart7_tr471(rt: *mut NpuRuntime) -> ! {
    let hal = DynHartHal { hart_id: 7 };
    unsafe {
        let _ = (*rt).tr471.init_page(&hal);
    }
    let mut beat = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(7, beat, false);
        let _ = NdbgWindow::new().beat(&hal, 7);
        unsafe {
            let _ = (*rt).tunnel_h7.poll_mib_cmd(&hal, 7);
            let _ = (*rt).tr471.poll(&hal);
            let _ = (*rt).tunnel_h7.frag.sweep_timeouts(hal.mcycle());
        }
        record_local_beat(7, beat, true);
        delay_cycles(&hal, 16_000);
    }
}

#[inline(never)]
fn init_hart0_subsystems(c: &mut FirmwareCluster, hal0: &DynHartHal) {
    c.ndbg.init(hal0, NPU_FW_VERSION_STR);
    let _ = c.ndbg.set_hart_loop(hal0, 0, npu_mbox_sram::ndbg::ndbg_tag(b'W', b'3', b'H', b'0'));
    let _ = c.ndbg.set_hart_loop(hal0, 1, loop_tag::ERXD);
    #[cfg(feature = "nputx1")]
    let _ = c.ndbg.set_hart_loop(hal0, 2, loop_tag::ETXF);
    #[cfg(feature = "nputx0")]
    let _ = c.ndbg.set_hart_loop(hal0, 2, npu_mbox_sram::ndbg::ndbg_tag(b'E', b'T', b'X', b'0'));
    let _ = c.ndbg.set_hart_loop(hal0, 3, loop_tag::EC3L);
    let _ = c.ndbg.set_hart_loop(hal0, 4, loop_tag::ERFL);
    let _ = c.ndbg.set_hart_loop(hal0, 5, npu_mbox_sram::ndbg::ndbg_tag(b'H', b'A', b'R', b'5'));
    let _ = c.ndbg.set_hart_loop(hal0, 6, npu_mbox_sram::ndbg::ndbg_tag(b'O', b'P', b'R', b'6'));
    let _ = c.ndbg.set_hart_loop(hal0, 7, loop_tag::TUNL);

    c.mbox.init(hal0);
    c.wifi_init.set_tx_mode(BUILD_NPU_TX_MODE);

    // Safe AN7581 control-plane subsystems (do NOT call tdma.init_all on Eagle: no TDMA TX path).
    c.rt.w3.init(hal0);
    let bridge_sram = sram_block_addr(129);
    if bridge_sram != 0 {
        let _ = c.rt.bridge.init_core0(hal0, bridge_sram);
    }
    c.rt.tunnel_h5.publish_cap(hal0);
    c.rt.fasttab.init(hal0, hal0);
    c.rt.tlm.init(hal0, hal0);
    c.rt.operator.init(hal0, hal0);
    let _ = c.rt.dp_arena.poll_mib30(hal0);
    let _ = c.rt.hostadpt.try_init(hal0);
    hal0.write32(regs::npu_mib(31), 0xCCCC_CCCC);
}

#[no_mangle]
pub extern "C" fn rust_npu_main() -> ! {
    fence_i();
    let boot_mode = unsafe { read_volatile(&raw const NPU_BOOT_DATA.build_mode) };
    core::hint::black_box(boot_mode);

    match read_mhartid() {
        0 => {
            let hal0 = DynHartHal { hart_id: 0 };
            hal0.write32(NPU_SCU_RSTCTRL1, NPU_SCU_RST_ALL);
            delay_ms_mcycle(&hal0, 1);
            hal0.write32(NPU_SCU_RSTCTRL1, 0);
            delay_ms_mcycle(&hal0, 1);
            hal0.write32(NPU_THREAD_ENABLE, 4);
            hal0.write32(NPU_THREAD_ENABLE, 1);
            delay_ms_mcycle(&hal0, 1);
            unsafe {
                let bp = (&raw mut HART_BEATS) as *mut u32;
                let sp = (&raw mut HART_SAFE) as *mut u32;
                let mut h = 0usize;
                while h < 8 {
                    write_volatile(bp.add(h), 0);
                    write_volatile(sp.add(h), 0);
                    h += 1;
                }
                write_volatile(&raw mut WIFI_ACTIVE, 0);
                init_cluster_in_place();
                init_hart0_subsystems(&mut *cluster_uncached_ptr(), &hal0);
            }
            fence_rw();
            unsafe {
                write_volatile(&raw mut NPU_CTRL_READY, NPU_CTRL_READY_MAGIC);
            }
            fence_rw();
            run_hart0(unsafe { cluster_uncached_ptr() })
        }
        1 => {
            wait_ctrl_ready();
            run_hart1_erxd(unsafe { &raw mut (*cluster_uncached_ptr()).wifi })
        }
        2 => {
            wait_ctrl_ready();
            run_hart2_etxf(unsafe { &raw mut (*cluster_uncached_ptr()).wifi })
        }
        3 => {
            wait_ctrl_ready();
            run_hart3_ec3l(unsafe { &raw mut (*cluster_uncached_ptr()).wifi })
        }
        4 => {
            wait_ctrl_ready();
            run_hart4_erfl(unsafe { &raw mut (*cluster_uncached_ptr()).wifi })
        }
        5 => {
            wait_ctrl_ready();
            run_hart5_tunnel_acl(unsafe { &raw mut (*cluster_uncached_ptr()).rt })
        }
        6 => {
            wait_ctrl_ready();
            let c = unsafe { cluster_uncached_ptr() };
            run_hart6_governance(unsafe { &raw mut (*c).rt }, unsafe { &raw mut (*c).sandbox })
        }
        7 => {
            wait_ctrl_ready();
            run_hart7_tr471(unsafe { &raw mut (*cluster_uncached_ptr()).rt })
        }
        _ => loop {
            fence_rw();
        },
    }
}
