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
//! - Hierarchical 8-hart mutual exclusion obeys AN7581's 2-bit `hart % 4` HW mutex
//!   non-aliasing rule (`LOWER_GATE` HW mutex 20 for Harts 0..=3, `UPPER_GATE` HW mutex
//!   21 for Harts 4..=7) combined with a 2-party Peterson lock (0 RV32A instructions).
//! - Single `DynHartHal` type prevents 8x monomorphization bloat in `.text.hot`.

use core::mem::MaybeUninit;
use core::ptr::{read_volatile, write_volatile};

mod boot;
mod op_sandbox;

use an7581_npu_hal::{
    dcache_inv_line_0xfc2, fence_i, fence_r, fence_rw, read_mcycle, read_mhartid, HartContext,
    HwMutex,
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
use npu_wifi_hooks::{EagleWifiHooks, BUILD_MODE_ID, BUILD_NPU_TX_MODE};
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

/// 2-party Peterson lock state in SRAM `.bss` (0 RV32A instructions).
static mut CLUSTER_FLAG: [u32; 2] = [0; 2];
static mut CLUSTER_TURN: u32 = 0;

/// Lower 4-Hart HW mutex gate (Harts 0..=3, mask 0x0F -> zero hart%4 aliasing).
static LOWER_GATE: HwMutex<20, 0b0000_1111, ()> = HwMutex::new(());

/// Upper 4-Hart HW mutex gate (Harts 4..=7, mask 0xF0 -> zero hart%4 aliasing).
static UPPER_GATE: HwMutex<21, 0b1111_0000, ()> = HwMutex::new(());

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
unsafe fn peterson_lock(party: usize) {
    let other = party ^ 1;
    let flag_ptr = (&raw mut CLUSTER_FLAG) as *mut u32;
    write_volatile(flag_ptr.add(party), 1);
    write_volatile(&raw mut CLUSTER_TURN, other as u32);
    fence_rw();
    while read_volatile(flag_ptr.add(other)) != 0
        && read_volatile(&raw const CLUSTER_TURN) == other as u32
    {
        core::hint::spin_loop();
    }
    fence_rw();
}

#[inline(always)]
unsafe fn peterson_unlock(party: usize) {
    fence_rw();
    let flag_ptr = (&raw mut CLUSTER_FLAG) as *mut u32;
    write_volatile(flag_ptr.add(party), 0);
    fence_rw();
}

#[inline(always)]
fn with_lower_cluster<const H: u8, R>(
    ctx: &mut HartContext<H>,
    f: impl FnOnce(&mut FirmwareCluster) -> R,
) -> R {
    let _gate = LOWER_GATE.lock(&mut ctx.lock_token);
    unsafe {
        peterson_lock(0);
        let cluster = &mut *cluster_uncached_ptr();
        let res = f(cluster);
        peterson_unlock(0);
        res
    }
}

#[inline(always)]
fn with_upper_cluster<const H: u8, R>(
    ctx: &mut HartContext<H>,
    f: impl FnOnce(&mut FirmwareCluster) -> R,
) -> R {
    let _gate = UPPER_GATE.lock(&mut ctx.lock_token);
    unsafe {
        peterson_lock(1);
        let cluster = &mut *cluster_uncached_ptr();
        let res = f(cluster);
        peterson_unlock(1);
        res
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
fn service_hart0_mbox_and_ndbg(cluster: &mut FirmwareCluster, hal: &DynHartHal) {
    let _ = cluster.ndbg.poll_and_service(hal, 0, hal.mcycle());
    let pending = hal.read32(MBOX_INT_STS) & 0xFF;
    if pending != 0 {
        let mut q = 0u8;
        while q < 8 {
            if (pending & (1u32 << q)) != 0 {
                let qhal = DynHartHal { hart_id: q };
                let mut wifi_adapter = WifiInitMboxAdapter::new(&mut cluster.wifi_init, &qhal);
                let mut aux = PpeAuxHandler {
                    ndbg: &cluster.ndbg,
                    hal: &qhal,
                };
                let _ = cluster.mbox.mbox_isr(
                    &qhal,
                    8 + (q as u32),
                    &mut wifi_adapter,
                    &mut aux,
                    Some(&cluster.ndbg),
                );
            }
            q += 1;
        }
        if cluster.wifi_init.hw_stopped {
            cluster.wifi.active = false;
            cluster.wifi_cfg_applied = false;
        }
        if cluster.wifi_init.init_done && !cluster.wifi_init.hw_stopped && !cluster.wifi_cfg_applied
        {
            if let Some(cfgs) = cluster.wifi_init.build_all_hart_configs() {
                cluster.wifi.inner.erxd_cfg = cfgs.erxd;
                cluster.wifi.inner.etxf_cfg = cfgs.etxf;
                cluster.wifi.inner.etxf_cfg.mode = BUILD_NPU_TX_MODE;
                cluster.wifi.inner.ec3l_cfg = cfgs.ec3l;
                cluster.wifi.inner.erfl_cfg = cfgs.erfl;
                cluster.wifi.rro_addr_elem_bases = cluster.wifi_init.rro_addr_elem_bases;
                cluster.wifi.inner.reset_states(0xA5A5_1710);
                cluster.wifi.active = true;
                cluster.wifi_cfg_applied = true;
            }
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
fn step_cluster_once(cluster: &mut FirmwareCluster, hart_id: u8) {
    let hal = DynHartHal { hart_id };
    if hart_id == 0 {
        let _ = cluster.ndbg.beat(&hal, 0);
        service_hart0_mbox_and_ndbg(cluster, &hal);
    }
    let rep = cluster
        .rt
        .step_current_hart(&hal, &mut cluster.wifi, &mut cluster.sandbox);
    core::hint::black_box(rep);
}

#[inline(never)]
fn run_lower_hart<const H: u8>(mut ctx: HartContext<H>) -> ! {
    let hal = DynHartHal { hart_id: H };
    loop {
        if H != 0 {
            let _ = NdbgWindow::new().beat(&hal, H);
            delay_cycles(&hal, 8_000);
        }
        with_lower_cluster(&mut ctx, |c| step_cluster_once(c, H));
    }
}

#[inline(never)]
fn run_upper_hart<const H: u8>(mut ctx: HartContext<H>) -> ! {
    let hal = DynHartHal { hart_id: H };
    loop {
        let _ = NdbgWindow::new().beat(&hal, H);
        delay_cycles(&hal, 8_000);
        with_upper_cluster(&mut ctx, |c| step_cluster_once(c, H));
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
            let ctx0 = unsafe { HartContext::<0>::new_unchecked() };
            let hal0 = DynHartHal { hart_id: 0 };
            hal0.write32(NPU_SCU_RSTCTRL1, NPU_SCU_RST_ALL);
            delay_ms_mcycle(&hal0, 1);
            hal0.write32(NPU_SCU_RSTCTRL1, 0);
            delay_ms_mcycle(&hal0, 1);
            hal0.write32(NPU_THREAD_ENABLE, 4);
            hal0.write32(NPU_THREAD_ENABLE, 1);
            delay_ms_mcycle(&hal0, 1);
            unsafe {
                let flag_ptr = (&raw mut CLUSTER_FLAG) as *mut u32;
                write_volatile(flag_ptr, 0);
                write_volatile(flag_ptr.add(1), 0);
                write_volatile(&raw mut CLUSTER_TURN, 0);
                init_cluster_in_place();
                init_hart0_subsystems(&mut *cluster_uncached_ptr(), &hal0);
            }
            fence_rw();
            unsafe {
                write_volatile(&raw mut NPU_CTRL_READY, NPU_CTRL_READY_MAGIC);
            }
            fence_rw();
            run_lower_hart(ctx0)
        }
        1 => {
            wait_ctrl_ready();
            let ctx1 = unsafe { HartContext::<1>::new_unchecked() };
            run_lower_hart(ctx1)
        }
        2 => {
            wait_ctrl_ready();
            let ctx2 = unsafe { HartContext::<2>::new_unchecked() };
            run_lower_hart(ctx2)
        }
        3 => {
            wait_ctrl_ready();
            let ctx3 = unsafe { HartContext::<3>::new_unchecked() };
            run_lower_hart(ctx3)
        }
        4 => {
            wait_ctrl_ready();
            let ctx4 = unsafe { HartContext::<4>::new_unchecked() };
            run_upper_hart(ctx4)
        }
        5 => {
            wait_ctrl_ready();
            let ctx5 = unsafe { HartContext::<5>::new_unchecked() };
            run_upper_hart(ctx5)
        }
        6 => {
            wait_ctrl_ready();
            let ctx6 = unsafe { HartContext::<6>::new_unchecked() };
            run_upper_hart(ctx6)
        }
        7 => {
            wait_ctrl_ready();
            let mut ctx7 = unsafe { HartContext::<7>::new_unchecked() };
            let hal7 = DynHartHal { hart_id: 7 };
            with_upper_cluster(&mut ctx7, |c| {
                let _ = c.rt.init_hart7_tr471(&hal7);
            });
            run_upper_hart(ctx7)
        }
        _ => loop {
            fence_rw();
        },
    }
}
