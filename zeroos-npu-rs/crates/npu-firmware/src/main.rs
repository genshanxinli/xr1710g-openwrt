#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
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
mod sram_hot;

use an7581_npu_hal::{
    dcache_inv_line_0xfc2, dcache_inv_range_0xfc2, dcache_wb_inv_line_0xfc0,
    dcache_wb_inv_range_0xfc0, desc_copy_8w_ptr, desc_zero_8w_ptr, fence_i, fence_r, fence_rw,
    hw_mutex_lock_raw, hw_mutex_try_lock_raw, hw_mutex_unlock_raw, read_mcycle, read_mhartid,
};
use npu_abi_spec::ppe::PpeFuncId;
use npu_abi_spec::wifi::{WlanGetCmd, WlanSetCmd};
use npu_hal_iface::{
    regs, CacheOps, CycleCounter, DmaRingOps, HartInfo, HwMutexGuard, HwMutexOps, MmioOps, NpuHal,
};
use npu_mbox_abi::{MboxError, WifiMboxHandler};
use npu_mbox_sram::{
    mbox_hw::{MboxAuxHandler, MboxHw, MBOX_INT_STS},
    ndbg::{loop_tag, NdbgCounter, NdbgWindow},
};
use npu_runtime::{Neon4WifiHooks, NpuRuntime};
use npu_wifi_hooks::{npu_eagle_wifi, EagleWifiHooks, BUILD_MODE_ID, BUILD_NPU_TX_MODE};
use npu_wifi_init::{
    sram_layout::{sram_block_addr, BUFFER_SRAM_ALLOC_COUNT, BUFFER_SRAM_USED_BYTES},
    WifiInitContext, WifiInitMboxAdapter,
};
use op_sandbox::Hart6SandboxHook;

const NPU_CTRL_READY_INIT: u32 = 0x0000_C712;
const NPU_CTRL_READY_MAGIC: u32 = 0xC712_D00E;
const NPU_SCU_RSTCTRL1: u32 = 0x1EC1_1834;
const NPU_SCU_RST_ALL: u32 = 0x1000_1788;
const NPU_THREAD_ENABLE: u32 = 0x1EC0_0F00;
const TDMA_RING0_BASE: u32 = 0x840E_0000;
const TDMA_RING1_BASE: u32 = 0x840F_0000;
const TDMA_RING_BYTES: u32 = 0x8000;

// Compile-time S305-F06 / R5-M01 closure: keep TDMA_RING0/1 inside S3 and TR-471 template
// inside S2, strictly disjoint from experimental S4 and permanent 0 B guardband S5.
const _: () = {
    use npu_supervisor::dp_arena::{
        DP_ARENA_S2_BASE, DP_ARENA_S2_SIZE, DP_ARENA_S3_BASE, DP_ARENA_S3_SIZE, DP_ARENA_S4_BASE,
        DP_ARENA_S5_BASE,
    };
    const TR471_TMPL: u32 = npu_tunnel_acl::tr471::TR471_DEFAULT_TMPL_ADDR;
    assert!(TDMA_RING0_BASE >= DP_ARENA_S3_BASE);
    assert!(TDMA_RING0_BASE + TDMA_RING_BYTES <= DP_ARENA_S3_BASE + DP_ARENA_S3_SIZE);
    assert!(TDMA_RING1_BASE >= DP_ARENA_S3_BASE);
    assert!(TDMA_RING1_BASE + TDMA_RING_BYTES <= DP_ARENA_S3_BASE + DP_ARENA_S3_SIZE);
    assert!(TDMA_RING0_BASE + TDMA_RING_BYTES <= TDMA_RING1_BASE);
    assert!(TDMA_RING1_BASE + TDMA_RING_BYTES <= DP_ARENA_S4_BASE);
    assert!(TDMA_RING1_BASE + TDMA_RING_BYTES <= DP_ARENA_S5_BASE);
    assert!(TR471_TMPL >= DP_ARENA_S2_BASE);
    assert!(TR471_TMPL + 256 <= DP_ARENA_S2_BASE + DP_ARENA_S2_SIZE);
    assert!(TR471_TMPL + 256 <= DP_ARENA_S4_BASE);
};
const FRAG_TIMEOUT_TICKS: u32 = 800_000_000;
const DEFAULT_CPU_CLK_MHZ: u32 = 800;
const MIN_VALID_CPU_CLK_MHZ: u32 = 75;
const MAX_VALID_CPU_CLK_MHZ: u32 = 1_000;
const TR471_CLOCK_MHZ_BYTE_OFF: usize = 0x968;
const CTRL_PMU_FLUSH_ITERS: u32 = 16;
const OPERATOR_FAULT_THRESHOLD: u32 = 3;

const CTRL_BEAT_DIV_MASK: u32 = 63; // NdbgWindow::beat once every 64 iterations (well under W3 WDT)

/// Uncached TLM control block base (`npu-supervisor::tlm`, phys 0x841A_B400).
const TLM_CTL_UNCACHED_BASE: u32 = 0x441A_B400;
const TLM_SEQLOCK_MAX_RETRIES: u32 = 8;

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

const NPU_FW_MAGIC: u32 = 0x5A4F_5334; // "ZOS4"
const NPU_ABI_VERSION: u32 = 2;

const _: () = {
    use npu_supervisor::dp_arena::{
        DP_ARENA_MAX_ACTIVE_BYTES, DP_ARENA_S0_SIZE, DP_ARENA_S1_SIZE,
    };
    assert!(core::mem::offset_of!(NpuBootData, fw_magic) == 4);
    assert!(core::mem::offset_of!(NpuBootData, abi_version) == 12);
    assert!(NPU_FW_MAGIC == 0x5A4F_5334);
    assert!(NPU_ABI_VERSION == 2);
    assert!(DP_ARENA_S0_SIZE + DP_ARENA_S1_SIZE == 512 * 1024);
    assert!(DP_ARENA_S0_SIZE + DP_ARENA_S1_SIZE <= DP_ARENA_MAX_ACTIVE_BYTES);
    assert!(BUFFER_SRAM_USED_BYTES <= 480 * 1024);
};

#[used]
#[no_mangle]
#[link_section = ".data.npu_boot"]
pub static mut NPU_BOOT_DATA: NpuBootData = NpuBootData {
    npu_max_frame_size: 1500,
    fw_magic: NPU_FW_MAGIC,
    build_mode: BUILD_MODE_ID,
    abi_version: NPU_ABI_VERSION,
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
/// Per-hart Wi-Fi active-poll busy flags (`1..=5` written by owning hart, read by Hart 0).
static mut HART_WIFI_BUSY: [u32; 8] = [0; 8];
/// Release/acquire flag published by Hart 0 (`1` = Wi-Fi datapath active, `0` = quiescent).
static mut WIFI_ACTIVE: u32 = 0;
/// Boot-detected NPU CPU clock in MHz (read once from `PLL_CFG_REG 0x1FA2_01FC` by Hart 0
/// before `NPU_CTRL_READY`, clamped to `[75, 1000]` MHz with `800 MHz` safe fallback).
/// Zero-initialized in `.bss` so `.data` stays strictly `104 B` (`0x68`).
static mut BOOT_CPU_CLK_MHZ: u32 = 0;
/// Control-hart `PLIC x wfi` enable flag in `.bss` (`0` = Fail-Open `delay_cycles`
/// default on cold boot; non-zero = `ULTRA-IDLE` / control-plane enabled).
static mut CTRL_WFI_ENABLED: u32 = 0;
/// Control-hart static `NPU_TIMER0_BASE` enable mask in `.bss` (excluding AOT Timer 1).
static mut CTRL_WFI_TIMER_KEEP: u32 = 0;
/// Hart 6 AOT active/loaded flag in `.bss` (`0` = inactive, `1` = active/loaded;
/// forces control harts to Fail-Open `delay_cycles` so `op_sandbox` owns Timer 1 exclusively).
static mut HART6_AOT_ACTIVE: u32 = 0;

#[inline(always)]
fn ctrl_wfi_state() -> (bool, bool, u32) {
    unsafe {
        (
            read_volatile(&raw const CTRL_WFI_ENABLED) != 0,
            read_volatile(&raw const HART6_AOT_ACTIVE) != 0,
            read_volatile(&raw const CTRL_WFI_TIMER_KEEP),
        )
    }
}

/// Pure decision predicate for control-hart `PLIC x wfi` entry (`CANON-075` / `S305-F05`).
#[inline(always)]
const fn ctrl_hart_should_wfi(
    wfi_enabled: bool,
    hart_id: u8,
    hart6_op_active: bool,
    idle_delay: u32,
    idle_max: u32,
) -> bool {
    wfi_enabled
        && !hart6_op_active
        && idle_delay >= idle_max
        && npu_plic_timer::ctrl_hart_idle_timer(hart_id, hart6_op_active).is_some()
}

/// Control-hart idle wait: enters `PLIC x wfi` when explicitly enabled and at max
/// idle backoff with AOT inactive; otherwise 100% Fail-Open to `delay_cycles`.
/// Zero `HW_MUTEX`, zero data-plane (`H1..H5`) contact.
#[inline(never)]
fn ctrl_hart_idle_wait(hal: &DynHartHal, hart_id: u8, idle_delay: u32, idle_max: u32) {
    let (wfi_enabled, hart6_op_active, ctrl_keep) = ctrl_wfi_state();
    if ctrl_hart_should_wfi(wfi_enabled, hart_id, hart6_op_active, idle_delay, idle_max) {
        let plic = npu_plic_timer::An7581Plic::new();
        let timer = npu_plic_timer::An7581Timer::new();
        let _ = npu_plic_timer::ctrl_hart_wfi_cycle(
            &plic,
            &timer,
            hal,
            hart_id,
            hart6_op_active,
            ctrl_keep,
            boot::cpu_wfi_meie_masked,
            || ctrl_wfi_state().1,
        );
    } else {
        delay_cycles(hal, idle_delay);
    }
}

#[inline(always)]
const fn sanitize_cpu_clk_mhz(raw_mhz: u32) -> u32 {
    if raw_mhz >= MIN_VALID_CPU_CLK_MHZ && raw_mhz <= MAX_VALID_CPU_CLK_MHZ {
        raw_mhz
    } else {
        DEFAULT_CPU_CLK_MHZ
    }
}

#[inline(always)]
fn detect_boot_cpu_clk_mhz<M: MmioOps>(mmio: &M) -> u32 {
    let raw = npu_plic_timer::An7581Timer::new().cpu_clock_mhz(mmio, false);
    sanitize_cpu_clk_mhz(raw)
}

#[inline(always)]
fn boot_cpu_clk_mhz() -> u32 {
    let cached = unsafe { read_volatile(&raw const BOOT_CPU_CLK_MHZ) };
    sanitize_cpu_clk_mhz(cached)
}

#[inline(always)]
const fn telemetry_period_cycles(clk_mhz: u32) -> u32 {
    sanitize_cpu_clk_mhz(clk_mhz).saturating_mul(50_000)
}

#[inline(always)]
const fn frag_timeout_cycles(clk_mhz: u32) -> u32 {
    sanitize_cpu_clk_mhz(clk_mhz).saturating_mul(1_000_000)
}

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

    #[inline(always)]
    fn cpu_clock_mhz(&self) -> u32 {
        boot_cpu_clk_mhz()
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

    #[inline(always)]
    fn dcache_wb_inv_line_0xfc0(&self, addr: u32) {
        dcache_wb_inv_line_0xfc0(addr);
    }

    #[inline(always)]
    fn dcache_inv_range(&self, addr: u32, len: u32) {
        dcache_inv_range_0xfc2(addr, len);
    }

    #[inline(always)]
    fn dcache_wb_inv_range(&self, addr: u32, len: u32) {
        dcache_wb_inv_range_0xfc0(addr, len);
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

    #[inline(always)]
    fn read16(&self, addr: u32) -> u16 {
        #[cfg(target_arch = "riscv32")]
        unsafe {
            read_volatile(addr as *const u16)
        }
        #[cfg(not(target_arch = "riscv32"))]
        {
            let _ = addr;
            0
        }
    }

    #[inline(always)]
    fn write16(&self, addr: u32, val: u16) {
        #[cfg(target_arch = "riscv32")]
        unsafe {
            write_volatile(addr as *mut u16, val);
        }
        #[cfg(not(target_arch = "riscv32"))]
        let _ = (addr, val);
    }

    #[inline(always)]
    fn read8(&self, addr: u32) -> u8 {
        #[cfg(target_arch = "riscv32")]
        unsafe {
            read_volatile(addr as *const u8)
        }
        #[cfg(not(target_arch = "riscv32"))]
        {
            let _ = addr;
            0
        }
    }

    #[inline(always)]
    fn write8(&self, addr: u32, val: u8) {
        #[cfg(target_arch = "riscv32")]
        unsafe {
            write_volatile(addr as *mut u8, val);
        }
        #[cfg(not(target_arch = "riscv32"))]
        let _ = (addr, val);
    }
}

/// Compact 4-byte RAII hardware mutex guard (fits in a single RV32 register, zero `sret` spills).
/// Bit layout: `[7:0] = mutex_id`, `[15:8] = hart_id`, `[23:16] = saved_mie (mstatus & 8)`.
#[repr(transparent)]
struct DynHwMutexGuard<'a> {
    packed: u32,
    _lt: core::marker::PhantomData<&'a DynHartHal>,
}

impl<'a> DynHwMutexGuard<'a> {
    #[inline(always)]
    const fn new(id: u8, hart_id: u8, saved_mstatus: u32) -> Self {
        let packed = (id as u32) | ((hart_id as u32) << 8) | ((saved_mstatus & 0x8) << 16);
        Self {
            packed,
            _lt: core::marker::PhantomData,
        }
    }
}

impl HwMutexGuard for DynHwMutexGuard<'_> {
    #[inline(always)]
    fn mutex_id(&self) -> u8 {
        (self.packed & 0xFF) as u8
    }

    #[inline(always)]
    fn owner_hart(&self) -> u8 {
        ((self.packed >> 8) & 0xFF) as u8
    }
}

impl Drop for DynHwMutexGuard<'_> {
    #[cfg_attr(target_arch = "riscv32", link_section = ".text.hot")]
    #[inline(never)]
    fn drop(&mut self) {
        let id = (self.packed & 0xFF) as u8;
        let hart_id = ((self.packed >> 8) & 0xFF) as u8;
        let saved_mstatus = (self.packed >> 16) & 0x8;
        hw_mutex_unlock_raw(hart_id, id, saved_mstatus);
    }
}

impl HwMutexOps for DynHartHal {
    type Guard<'a>
        = DynHwMutexGuard<'a>
    where
        Self: 'a;

    #[inline(never)]
    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        let saved_mstatus = hw_mutex_try_lock_raw(self.hart_id, id)?;
        Some(DynHwMutexGuard::new(id, self.hart_id & 7, saved_mstatus))
    }

    #[cfg_attr(target_arch = "riscv32", link_section = ".text.hot")]
    #[inline(never)]
    fn lock(&self, id: u8) -> Self::Guard<'_> {
        let saved_mstatus = hw_mutex_lock_raw(self.hart_id, id);
        DynHwMutexGuard::new(id & 31, self.hart_id & 7, saved_mstatus)
    }
}

impl DmaRingOps for DynHartHal {
    #[inline(always)]
    fn ring_read_didx(&self, base: u32) -> u32 {
        self.read32(base.wrapping_add(0x0C))
    }

    #[inline(always)]
    fn ring_read_cidx(&self, base: u32) -> u32 {
        self.read32(base.wrapping_add(0x08))
    }

    #[inline(always)]
    fn ring_write_cidx(&self, base: u32, cidx: u32) {
        self.fence_rw();
        self.write32(base.wrapping_add(0x08), cidx);
    }

    #[inline(always)]
    fn ring_kick_reg(&self, kick_reg: u32, idx: u32) {
        self.fence_rw();
        self.write32(kick_reg, idx);
    }

    #[inline(always)]
    fn ring_read_word(&self, addr: u32) -> u32 {
        self.read32(addr)
    }

    #[inline(always)]
    fn ring_write_word(&self, addr: u32, val: u32) {
        self.write32(addr, val);
    }

    #[inline(always)]
    fn ring_copy_8w(&self, dst: u32, src: u32) {
        #[cfg(target_arch = "riscv32")]
        if dst != 0 && src != 0 && ((dst | src) & 3) == 0 {
            unsafe {
                desc_copy_8w_ptr(dst as *mut u32, src as *const u32);
            }
            return;
        }
        let mut i = 0u32;
        while i < 8 {
            let off = i << 2;
            self.write32(dst.wrapping_add(off), self.read32(src.wrapping_add(off)));
            i += 1;
        }
    }

    #[inline(always)]
    fn ring_zero_8w(&self, dst: u32) {
        #[cfg(target_arch = "riscv32")]
        if dst != 0 && (dst & 3) == 0 {
            unsafe {
                desc_zero_8w_ptr(dst as *mut u32);
            }
            return;
        }
        let mut i = 0u32;
        while i < 8 {
            self.write32(dst.wrapping_add(i << 2), 0);
            i += 1;
        }
    }

    #[inline(never)]
    fn dma_copy(&self, ch: u32, src: u32, dst: u32, len: u32) -> bool {
        #[cfg(target_arch = "riscv32")]
        {
            dma_copy_with_mmio(self, ch, src, dst, len)
        }
        #[cfg(not(target_arch = "riscv32"))]
        {
            if ch >= 8 || len == 0 || len > 0xFFFF || src == 0 || dst == 0 {
                return false;
            }
            let mask = 1u32 << ch;
            self.write32(regs::dma_copy_src(ch), src);
            self.write32(regs::dma_copy_dst(ch), dst);
            self.write32(regs::dma_copy_ctrl(ch), (len << 16) | 0x23);
            self.fence_rw();
            if (self.read32(regs::DMA_COPY_STATUS) & mask) != 0 {
                self.write32(regs::DMA_COPY_STATUS, mask);
            }
            true
        }
    }
}

/// Bounded GDMA copy helper (host-testable): enforces `DMA_COPY_POLL_LIMIT` timeout and
/// `0xFFFF_FFFF` bus-error abort to prevent deadlocking any hart.
fn dma_copy_with_mmio<M: MmioOps + CacheOps>(
    mmio: &M,
    ch: u32,
    src: u32,
    dst: u32,
    len: u32,
) -> bool {
    if ch >= 8 || len == 0 || len > 0xFFFF || src == 0 || dst == 0 {
        return false;
    }
    let mask = 1u32 << ch;
    // W1C pre-clear any stale completion bit before arming this transfer.
    mmio.write32(regs::DMA_COPY_STATUS, mask);
    mmio.fence_rw();
    mmio.write32(regs::dma_copy_src(ch), src);
    mmio.write32(regs::dma_copy_dst(ch), dst);
    mmio.write32(regs::dma_copy_ctrl(ch), (len << 16) | 0x23);
    mmio.fence_rw();
    let mut polls = 0u32;
    loop {
        let st = mmio.read32(regs::DMA_COPY_STATUS);
        if st == 0xFFFF_FFFF {
            return false;
        }
        if (st & mask) != 0 {
            break;
        }
        polls = polls.wrapping_add(1);
        if polls >= regs::DMA_COPY_POLL_LIMIT {
            return false;
        }
        core::hint::spin_loop();
    }
    mmio.fence_rw();
    mmio.write32(regs::DMA_COPY_STATUS, mask);
    mmio.fence_rw();
    true
}

/// Mailbox queue adapter decoupling `mbox_idx` (0..7) from Hart 0's real `hart_id` (0).
///
/// `MboxHw::mbox_isr` validates `mbox_idx == hal.hart_id()` (owned by Agent 2); this
/// adapter supplies `mbox_idx` via `HartInfo::hart_id()` while delegating `HwMutexOps`
/// strictly to `base` (real `hart_id = 0`), preventing Hart 0 from acquiring HW mutexes
/// under another hart's identity and triggering AN7581 `hart % 4` aliasing corruption.
struct MboxQueueHal<'a> {
    base: &'a DynHartHal,
    mbox_idx: u8,
}

impl HartInfo for MboxQueueHal<'_> {
    #[inline(always)]
    fn hart_id(&self) -> u8 {
        self.mbox_idx
    }
}

impl CycleCounter for MboxQueueHal<'_> {
    #[inline(always)]
    fn mcycle(&self) -> u32 {
        self.base.mcycle()
    }
}

impl CacheOps for MboxQueueHal<'_> {
    #[inline(always)]
    fn fence_rw(&self) {
        self.base.fence_rw();
    }
    #[inline(always)]
    fn fence_r(&self) {
        self.base.fence_r();
    }
    #[inline(always)]
    fn dcache_inv_line_0xfc2(&self, addr: u32) {
        self.base.dcache_inv_line_0xfc2(addr);
    }
    #[inline(always)]
    fn dcache_wb_inv_line_0xfc0(&self, addr: u32) {
        self.base.dcache_wb_inv_line_0xfc0(addr);
    }
    #[inline(always)]
    fn dcache_inv_range(&self, addr: u32, len: u32) {
        self.base.dcache_inv_range(addr, len);
    }
    #[inline(always)]
    fn dcache_wb_inv_range(&self, addr: u32, len: u32) {
        self.base.dcache_wb_inv_range(addr, len);
    }
}

impl MmioOps for MboxQueueHal<'_> {
    #[inline(always)]
    fn read32(&self, addr: u32) -> u32 {
        self.base.read32(addr)
    }
    #[inline(always)]
    fn write32(&self, addr: u32, val: u32) {
        self.base.write32(addr, val);
    }
    #[inline(always)]
    fn read16(&self, addr: u32) -> u16 {
        self.base.read16(addr)
    }
    #[inline(always)]
    fn write16(&self, addr: u32, val: u16) {
        self.base.write16(addr, val);
    }
    #[inline(always)]
    fn read8(&self, addr: u32) -> u8 {
        self.base.read8(addr)
    }
    #[inline(always)]
    fn write8(&self, addr: u32, val: u8) {
        self.base.write8(addr, val);
    }
}

impl HwMutexOps for MboxQueueHal<'_> {
    type Guard<'a>
        = DynHwMutexGuard<'a>
    where
        Self: 'a;

    #[inline(always)]
    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        self.base.try_lock(id)
    }

    #[inline(always)]
    fn lock(&self, id: u8) -> Self::Guard<'_> {
        self.base.lock(id)
    }
}

struct PpeAuxHandler<'a, H: MmioOps + CacheOps> {
    ndbg: &'a NdbgWindow,
    hal: &'a H,
    ppe: &'a mut npu_ppe_bridge::ppe::PpeHwnatController,
}

impl<H: MmioOps + CacheOps> MboxAuxHandler for PpeAuxHandler<'_, H> {
    fn on_ppe(&mut self, func: PpeFuncId, words: &mut [u32]) -> Result<u16, MboxError> {
        self.ndbg.inc_counter(self.hal, NdbgCounter::PpeMails);
        let rc = self.ppe.handle_mbox_func_id(self.hal, func as u32, words);
        self.ndbg.set_counter(
            self.hal,
            NdbgCounter::PpeLast,
            ((func as u32) << 8) | (rc as u32),
        );
        Ok(rc)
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
///
/// The single authoritative `rro_addr_elem_bases: [u32; 128]` lives in `.sram_hot`
/// (`sram_hot::HotDatapathSram::shared`), eliminating the duplicate 512 B `.dram_bss` copy.
struct HotEagleWifiHooks {
    inner: EagleWifiHooks,
    active: bool,
}

impl HotEagleWifiHooks {
    const fn new_an7581_default() -> Self {
        Self {
            inner: EagleWifiHooks::new_an7581_default(),
            active: false,
        }
    }
    // Keep HotEagleWifiHooks `Neon4WifiHooks` impl intact for trait compliance, while
    // bare-metal 8-hart loops below take strictly disjoint per-hart `&mut` field refs
    // and pass `&DynHartHal` (`H: NpuHal`) directly to eliminate `MmioEagleHal`
    // HW_MUTEX/D-cache inlining bloat and enforce IRQ-safe RV32IMC asm mutexes.
    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart1_erxd_disjoint<H: NpuHal>(
        erxd: &mut npu_eagle_wifi::ErxdState,
        erxd_cfg: &npu_eagle_wifi::ErxdConfig,
        rro_addr_elem_bases: &[u32; 128],
        msdu_pg_pool: &npu_eagle_wifi::MsduPgPool,
        rx_bufid_pool: &npu_eagle_wifi::RxBufIdPool,
        budget: u32,
        hal: &H,
    ) -> u32 {
        if erxd_cfg.ind_cmd_ring_base == 0 {
            return 0;
        }
        erxd.poll_batch_rro_v3(
            hal,
            erxd_cfg,
            rro_addr_elem_bases,
            msdu_pg_pool,
            rx_bufid_pool,
            budget,
        )
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart2_etxf_disjoint<H: NpuHal>(
        etxf: &mut npu_eagle_wifi::EtxfState,
        etxf_cfg: &npu_eagle_wifi::EtxfConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        #[cfg(feature = "nputx0")]
        {
            let _ = (etxf, etxf_cfg, budget, hal);
            0
        }
        #[cfg(feature = "nputx1")]
        {
            if etxf_cfg.txd_space[0] == 0 || etxf_cfg.tx_ring_desc_base[0] == 0 {
                return 0;
            }
            let total = etxf.poll_band_batch(
                hal,
                etxf_cfg,
                0,
                npu_hal_iface::dma_copy_ch::TX_BAND0,
                budget,
            );
            npu_eagle_wifi::mirror_live_tx_cidx_band(0, etxf.tx_cidx[0]);
            total
        }
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart5_etxf_disjoint<H: NpuHal>(
        etxf1: &mut npu_eagle_wifi::EtxfState,
        etxf_cfg: &npu_eagle_wifi::EtxfConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        #[cfg(feature = "nputx0")]
        {
            let _ = (etxf1, etxf_cfg, budget, hal);
            0
        }
        #[cfg(feature = "nputx1")]
        {
            if etxf_cfg.txd_space[1] == 0 || etxf_cfg.tx_ring_desc_base[1] == 0 {
                return 0;
            }
            let total = etxf1.poll_band_batch(
                hal,
                etxf_cfg,
                1,
                npu_hal_iface::dma_copy_ch::TX_BAND1,
                budget,
            );
            npu_eagle_wifi::mirror_live_tx_cidx_band(1, etxf1.tx_cidx[1]);
            total
        }
    }

    #[cold]
    #[inline(never)]
    fn cold_hart3_host_queues<H: NpuHal>(
        ec3l: &mut npu_eagle_wifi::Ec3lState,
        ec3l_cfg: &npu_eagle_wifi::Ec3lConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        #[cfg(feature = "nputx1")]
        let host_in = ec3l.drain_host_in(hal, ec3l_cfg, budget);
        #[cfg(feature = "nputx0")]
        let host_in = {
            let _ = budget;
            0u32
        };
        let out = ec3l.drain_out_queues(hal, ec3l_cfg);
        host_in.wrapping_add(out)
    }

    /// Cheap empty-ring fast-skip gate for `cold_hart3_host_queues`: skips touching
    /// cold HostAdaptor IN/OUT & PPE queue code completely when all queues are idle.
    #[inline(always)]
    fn hart3_host_queues_have_work<H: NpuHal>(
        ec3l: &npu_eagle_wifi::Ec3lState,
        ec3l_cfg: &npu_eagle_wifi::Ec3lConfig,
        hal: &H,
    ) -> bool {
        if (hal.read32(regs::PPE_WIFI_BUF_CNT) & 0xFFFF) != 0 {
            return true;
        }
        #[cfg(feature = "nputx1")]
        {
            let mut b = 0usize;
            while b < 2 {
                let in_base = ec3l.in_ring_base[b];
                let in_size = ec3l.in_ring_size[b];
                if in_base != 0 && in_size != 0 && ec3l_cfg.tx_stage_base[b] != 0 {
                    let idx = if ec3l.in_ridx[b] >= in_size {
                        0
                    } else {
                        ec3l.in_ridx[b]
                    };
                    let in_off = (idx << 7).wrapping_add(idx << 6).wrapping_add(idx << 4);
                    let w0 = hal.read32(in_base.wrapping_add(in_off));
                    if w0 != 0xFFFF_FFFF && (w0 & 1) != 0 {
                        return true;
                    }
                }
                b += 1;
            }
        }
        if ec3l.hostadpt_out_ready {
            let mut b = 0usize;
            while b < 2 {
                let txq = ec3l_cfg.txq_base[b];
                if txq != 0 {
                    let idx = ec3l.txq_ridx[b] & 0x1FF;
                    let w2 = hal.read32(
                        txq.wrapping_add((idx << 3).wrapping_add(idx << 2))
                            .wrapping_add(8),
                    );
                    if w2 != 0xFFFF_FFFF && (w2 & 0x0001_0000) != 0 {
                        return true;
                    }
                }
                b += 1;
            }
            let mseg = ec3l_cfg.mseg_base[1];
            if mseg != 0 {
                let idx = ec3l.mseg_ridx[1] & 0x7F;
                let w2 = hal.read32(
                    mseg.wrapping_add((idx << 3).wrapping_add(idx << 2))
                        .wrapping_add(8),
                );
                if w2 != 0xFFFF_FFFF && (w2 & 1) != 0 {
                    return true;
                }
            }
        }
        false
    }

    #[cfg_attr(target_arch = "riscv32", link_section = ".text.hart3")]
    #[inline(never)]
    fn ec3l_poll_txdone_body<H: NpuHal>(
        ec3l: &mut npu_eagle_wifi::Ec3lState,
        ec3l_cfg: &npu_eagle_wifi::Ec3lConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        ec3l.poll_txdone(hal, ec3l_cfg, budget)
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart3_ec3l_disjoint<H: NpuHal>(
        ec3l: &mut npu_eagle_wifi::Ec3lState,
        ec3l_cfg: &npu_eagle_wifi::Ec3lConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        if ec3l_cfg.txdone_desc_base == 0 && ec3l_cfg.txq_base[1] == 0 {
            return 0;
        }
        let txdone = Self::ec3l_poll_txdone_body(ec3l, ec3l_cfg, budget, hal);
        if Self::hart3_host_queues_have_work(ec3l, ec3l_cfg, hal) {
            txdone.wrapping_add(Self::cold_hart3_host_queues(ec3l, ec3l_cfg, budget, hal))
        } else {
            txdone
        }
    }

    #[cold]
    #[inline(never)]
    fn cold_hart4_pg_rings<H: NpuHal>(
        erfl: &mut npu_eagle_wifi::ErflState,
        erfl_cfg: &npu_eagle_wifi::ErflConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        let mut total = 0u32;
        let mut pg = 0u8;
        while pg < 3 {
            total = total.wrapping_add(erfl.refill_pg_ring(hal, erfl_cfg, pg, budget));
            pg += 1;
        }
        total
    }

    #[link_section = ".text.hot"]
    #[inline(never)]
    fn poll_hart4_erfl_disjoint<H: NpuHal>(
        erfl: &mut npu_eagle_wifi::ErflState,
        erfl_cfg: &npu_eagle_wifi::ErflConfig,
        budget: u32,
        hal: &H,
    ) -> u32 {
        if erfl_cfg.rx_buf_base == 0 || erfl_cfg.rx_ring_desc_base[0] == 0 {
            return 0;
        }
        let mut total = 0u32;
        let mut r = 0u8;
        while r < 2 {
            total = total.wrapping_add(erfl.refill_rx_ring(hal, erfl_cfg, r, budget));
            r += 1;
        }
        if erfl.pg_rings_have_work(hal, erfl_cfg) {
            total.wrapping_add(Self::cold_hart4_pg_rings(erfl, erfl_cfg, budget, hal))
        } else {
            total
        }
    }
}

impl Neon4WifiHooks for HotEagleWifiHooks {
    #[inline(never)]
    fn poll_hart1_erxd<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active || self.inner.erxd_cfg.ind_cmd_ring_base == 0 {
            return 0;
        }
        let eagle_hal = npu_wifi_hooks::MmioEagleHal::new(hal, 1);
        let rro_bases = unsafe { &(*sram_hot::sram_hot_ptr()).shared.rro_addr_elem_bases };
        self.inner.erxd.poll_batch_rro_v3(
            &eagle_hal,
            &self.inner.erxd_cfg,
            rro_bases,
            &self.inner.erfl_cfg.msdu_pg_pool,
            &self.inner.erfl_cfg.rx_bufid_pool,
            self.inner.erxd_budget,
        )
    }

    #[inline(never)]
    fn poll_hart2_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active {
            return 0;
        }
        self.inner.hot_hart2_etxf(hal)
    }

    #[inline(never)]
    fn poll_hart3_ec3l<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active {
            return 0;
        }
        self.inner.hot_hart3_ec3l(hal)
    }

    #[inline(never)]
    fn poll_hart4_erfl<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active {
            return 0;
        }
        self.inner.hot_hart4_erfl(hal)
    }

    #[inline(never)]
    fn poll_hart5_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32 {
        if !self.active {
            return 0;
        }
        self.inner.hot_hart5_etxf(hal)
    }
}

struct FirmwareCluster {
    rt: NpuRuntime,
    wifi: HotEagleWifiHooks,
    sandbox: Hart6SandboxHook,
    mbox: MboxHw,
    ndbg: NdbgWindow,
    wifi_init: WifiInitContext,
    ppe_hwnat: npu_ppe_bridge::ppe::PpeHwnatController,
    wifi_cfg_gen: u32,
    wifi_reinit_gen: u32,
    wifi_rro_tbl_gen: u32,
    wifi_tdma_gen: u32,
    /// Last `WifiInitContext::tdma_tx_init_gen` whose TDMA TX producer snapshot was published
    /// to Hart 1's `ErxdState::tdma_tx_widx`. Pure pause/resume (cfg_gen bump
    /// without a fresh `init_tdma_tx_hw` or state reset) must NOT overwrite the live cursor.
    wifi_tdma_tx_gen: u32,
    wifi_epoch: u32,
    boot_cpu_clk_mhz: u32,
    wifi_needs_reset: bool,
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
            ppe_hwnat: npu_ppe_bridge::ppe::PpeHwnatController::new(),
            wifi_cfg_gen: 0,
            wifi_reinit_gen: 0,
            wifi_rro_tbl_gen: 0,
            wifi_tdma_gen: 0,
            wifi_tdma_tx_gen: 0,
            wifi_epoch: 0,
            boot_cpu_clk_mhz: DEFAULT_CPU_CLK_MHZ,
            wifi_needs_reset: true,
        }
    }
}

/// Single 8-Hart shared cluster state placed in private DRAM tail `.dram_bss`
/// (`0x841B0000..0x84200000`, strictly outside `FT_CMD_WIN` and all ABI windows).
/// Accessed through its uncached DRAM alias (`-0x4000_0000` -> `0x441B0000`) on RV32
/// so all 8 harts observe coherent shared state without D-cache snoop assumptions.
#[link_section = ".dram_bss"]
static mut CLUSTER_STORAGE: MaybeUninit<FirmwareCluster> = MaybeUninit::uninit();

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

#[inline(always)]
unsafe fn copy_words_8w(dst: *mut u32, src: *const u32, words: usize) {
    let mut i = 0usize;
    if ((dst as usize) & 3) == 0 && ((src as usize) & 3) == 0 {
        while i + 8 <= words {
            desc_copy_8w_ptr(dst.add(i), src.add(i));
            i += 8;
        }
    }
    while i < words {
        write_volatile(dst.add(i), read_volatile(src.add(i)));
        i += 1;
    }
}

#[inline(always)]
unsafe fn zero_words_8w(dst: *mut u32, words: usize) {
    let mut i = 0usize;
    if ((dst as usize) & 3) == 0 {
        while i + 8 <= words {
            desc_zero_8w_ptr(dst.add(i));
            i += 8;
        }
    }
    while i < words {
        write_volatile(dst.add(i), 0);
        i += 1;
    }
}

const CLUSTER_WORDS: usize = core::mem::size_of::<FirmwareCluster>() / core::mem::size_of::<u32>();

const FRAG_TIMEOUT_BYTE_OFF: usize = 0x0C4C;

// Target-independent field initialization for `W3Supervisor::new(true)` on zeroed DRAM.
// Avoids both the 3,184 B stack frame of `W3Supervisor::new(true)` and any repr(Rust)
// x86_64 vs rv32imc offset mismatch (`ring_head: usize` shifts trailing fields on rv32).

#[inline(never)]
fn init_maybe_wifi_init(dst: &mut core::mem::MaybeUninit<WifiInitContext>) {
    dst.write(WifiInitContext::new());
}

#[inline(never)]
fn init_maybe_ppe(dst: &mut core::mem::MaybeUninit<npu_ppe_bridge::ppe::PpeHwnatController>) {
    dst.write(npu_ppe_bridge::ppe::PpeHwnatController::new());
}

#[inline(never)]
fn init_maybe_wifi(dst: &mut core::mem::MaybeUninit<HotEagleWifiHooks>) {
    dst.write(HotEagleWifiHooks::new_an7581_default());
}

#[inline(never)]
fn init_maybe_emlsr(dst: &mut core::mem::MaybeUninit<npu_supervisor::emlsr::EmlsrMonitor>) {
    dst.write(npu_supervisor::emlsr::EmlsrMonitor::new());
}

#[inline(never)]
fn init_maybe_bridge(dst: &mut core::mem::MaybeUninit<npu_ppe_bridge::bridge::Bridge8Ch>) {
    dst.write(npu_ppe_bridge::bridge::Bridge8Ch::new());
}

#[inline(never)]
fn init_maybe_tdma(dst: &mut core::mem::MaybeUninit<npu_ppe_bridge::tdma::TdmaScheduler>) {
    dst.write(npu_ppe_bridge::tdma::TdmaScheduler::new(TDMA_RING0_BASE, TDMA_RING1_BASE));
}

#[inline(never)]
fn init_maybe_hostadpt(dst: &mut core::mem::MaybeUninit<npu_ppe_bridge::hostadpt::HostAdaptor>) {
    dst.write(npu_ppe_bridge::hostadpt::HostAdaptor::new());
}

#[inline(never)]
fn init_maybe_tlm(dst: &mut core::mem::MaybeUninit<npu_supervisor::tlm::TlmRing>) {
    dst.write(npu_supervisor::tlm::TlmRing::new());
}

#[inline(never)]
fn init_maybe_dp_arena(dst: &mut core::mem::MaybeUninit<npu_supervisor::dp_arena::DpArena>) {
    // S305-F02 closure: consumer is wired via `sync_dp_arena_resident_slots()` on Hart 6,
    // while booting fail-closed (`v2_enabled = false`, `s4_experimental_enabled = false`)
    // until Host negotiates a valid `MIB30` (`0x5632_0001`).
    dst.write(npu_supervisor::dp_arena::DpArena::new(false));
}

/// Synchronize resident `DP_Arena` slots (`S0` core telemetry/MIB13 + `S1` MAINLINE flow state
/// = 512 KiB) with Host `MIB30` negotiation state.
///
/// Cold-path only (Hart 6): zero allocation, zero panic, O(1) steady state, never enables `S4`
/// and never touches permanent `0 B` guardband `S5`.
#[inline(never)]
fn sync_dp_arena_resident_slots(arena: &mut npu_supervisor::dp_arena::DpArena) {
    use npu_supervisor::dp_arena::DpArenaSlot;

    if !arena.v2_enabled {
        return;
    }
    if !arena.slot_active(DpArenaSlot::S0) {
        let _ = arena.reserve_slot(DpArenaSlot::S0, 6);
    }
    if !arena.slot_active(DpArenaSlot::S1) {
        let _ = arena.reserve_slot(DpArenaSlot::S1, 6);
    }
}

// `Tr471Engine::new()` non-zero (byte_offset, u32_value) pairs on zeroed DRAM.
// Avoids emitting `Tr471Engine::new()` (4,368 B stack frame > 2,048 B gate).
const _: () = assert!(core::mem::size_of::<npu_tunnel_acl::tr471::Tr471Engine>() == 2432);
const TR471_NONZERO_WORDS: [(usize, u32); 15] = [
    (0x904, 1),          // cfg.mode = RFC2544
    (0x908, 0x80),       // cfg.frame_len = 128
    (0x90C, 0x40),       // cfg.count = 64
    (0x910, 0x2710),     // cfg.rate_pps = 10_000
    (0x918, 4),          // cfg.burst = 4
    (0x91C, 1),          // cfg.test_id = 1
    (0x924, npu_tunnel_acl::tr471::TR471_DEFAULT_TMPL_ADDR), // cfg.tmpl_addr (S2)
    (0x928, 0x100),      // cfg.tmpl_len = 256
    (0x92C, 0x14),       // cfg.seq_off = 20
    (0x944, 0x64),       // cfg.timeout_ms = 100
    (0x948, 1),          // rt_seq_next = 1
    (0x954, 1),          // rt_gap_cursor = 1
    (0x95C, 1),          // rt_burst_cycles = 1
    (0x964, 1),          // rt_timeout_cycles = 1
    (0x968, 0x320),      // rt_clock_mhz = 800
];


#[inline(never)]
unsafe fn init_cluster_in_place() {
    let cached_base = (&raw mut CLUSTER_STORAGE) as usize as u32;
    let total_bytes = core::mem::size_of::<FirmwareCluster>() as u32;
    // Flush & invalidate any stale cached lines covering CLUSTER_STORAGE before
    // zeroing & initializing non-zero fields via its uncached DRAM alias
    // (avoids 68 KiB .rodata template AND avoids dynamic stack allocation / large frames).
    dcache_wb_inv_range_0xfc0(cached_base, total_bytes);
    let dst = cluster_uncached_ptr() as *mut u32;
    zero_words_8w(dst, CLUSTER_WORDS);
    fence_rw();
    let c = cluster_uncached_ptr();
    let rt = core::ptr::addr_of_mut!((*c).rt);
    let w3 = &mut (*rt).w3;
    // Fail closed at boot: ABI v2 Q8 coalescing is enabled ONLY after
    // `sync_mib30_v2()` observes a valid `MIB30` (0x5632 magic + bit 1) from the host.
    w3.flags = npu_supervisor::w3::W3_F_ENABLED | npu_supervisor::w3::W3_F_SELFHEAL;
    w3.abi_v2_q8_coalesce = false;
    w3.harts = [npu_supervisor::w3::W3HartMonitor::INIT; 8];
    w3.blackbox = npu_supervisor::w3::BlackboxSnapshot::EMPTY;
    init_maybe_emlsr(&mut *(core::ptr::addr_of_mut!((*rt).emlsr) as *mut _));
    init_maybe_bridge(&mut *(core::ptr::addr_of_mut!((*rt).bridge) as *mut _));
    init_maybe_tdma(&mut *(core::ptr::addr_of_mut!((*rt).tdma) as *mut _));
    init_maybe_hostadpt(&mut *(core::ptr::addr_of_mut!((*rt).hostadpt) as *mut _));
    init_maybe_tlm(&mut *(core::ptr::addr_of_mut!((*rt).tlm) as *mut _));
    init_maybe_dp_arena(&mut *(core::ptr::addr_of_mut!((*rt).dp_arena) as *mut _));
    let tr471_base = core::ptr::addr_of_mut!((*rt).tr471) as *mut u8;
    for &(off, val) in &TR471_NONZERO_WORDS {
        write_volatile(tr471_base.add(off) as *mut u32, val);
    }
    // Only `frag.timeout_ticks` (offset 0x0C4C) is non-zero in `TunnelEngine::new`.
    // Writing it directly avoids the 3,184 B stack frame that trips the 2,048 B gate.
    write_volatile(
        (core::ptr::addr_of_mut!((*rt).tunnel_h5) as *mut u8).add(FRAG_TIMEOUT_BYTE_OFF) as *mut u32,
        FRAG_TIMEOUT_TICKS,
    );
    write_volatile(
        (core::ptr::addr_of_mut!((*rt).tunnel_h7) as *mut u8).add(FRAG_TIMEOUT_BYTE_OFF) as *mut u32,
        FRAG_TIMEOUT_TICKS,
    );
    (*rt).operator.init_in_place(OPERATOR_FAULT_THRESHOLD);
    init_maybe_wifi(&mut *(core::ptr::addr_of_mut!((*c).wifi) as *mut _));
    core::ptr::write(core::ptr::addr_of_mut!((*c).sandbox), Hart6SandboxHook::new());
    core::ptr::write(core::ptr::addr_of_mut!((*c).mbox), MboxHw::new());
    core::ptr::write(core::ptr::addr_of_mut!((*c).ndbg), NdbgWindow::new());
    init_maybe_wifi_init(&mut *(core::ptr::addr_of_mut!((*c).wifi_init) as *mut _));
    init_maybe_ppe(&mut *(core::ptr::addr_of_mut!((*c).ppe_hwnat) as *mut _));
    core::ptr::write(core::ptr::addr_of_mut!((*c).wifi_needs_reset), true);
    fence_rw();
}

#[inline(always)]
fn wifi_active_epoch() -> u32 {
    let v = unsafe { read_volatile(&raw const WIFI_ACTIVE) };
    if v != 0 {
        fence_r();
    }
    v
}

#[inline(always)]
fn wifi_is_active() -> bool {
    wifi_active_epoch() != 0
}

#[inline(always)]
fn set_wifi_active_epoch(epoch: u32) {
    fence_rw();
    unsafe {
        write_volatile(&raw mut WIFI_ACTIVE, epoch);
    }
    fence_rw();
}

#[inline(always)]
fn set_wifi_active(active: bool) {
    set_wifi_active_epoch(if active { 1 } else { 0 });
}

#[inline(always)]
fn bump_wifi_epoch(cur: &mut u32) -> u32 {
    let next = cur.wrapping_add(1);
    *cur = if next == 0 { 1 } else { next };
    *cur
}

#[inline(always)]
fn set_hart_wifi_busy(hart_id: u8, busy: bool) {
    let idx = (hart_id & 7) as usize;
    fence_rw();
    unsafe {
        let p = (&raw mut HART_WIFI_BUSY) as *mut u32;
        write_volatile(p.add(idx), if busy { 1 } else { 0 });
    }
    fence_rw();
}

#[inline(always)]
fn read_wifi_busy_mask() -> u8 {
    fence_r();
    let mut mask = 0u8;
    let mut h = 1usize;
    while h <= 5 {
        let v = unsafe {
            let p = (&raw const HART_WIFI_BUSY) as *const u32;
            read_volatile(p.add(h))
        };
        if v != 0 {
            mask |= 1u8 << (h - 1);
        }
        h += 1;
    }
    mask
}

/// Returns `true` iff all Wi-Fi datapath harts (1..=5) reached quiescent state before timeout.
#[inline(never)]
fn wait_wifi_harts_quiescent(hal: &DynHartHal) -> bool {
    let start = hal.mcycle();
    let mut spins = 0u32;
    while read_wifi_busy_mask() != 0
        && hal.mcycle().wrapping_sub(start) < 160_000_000
        && spins < 400_000
    {
        delay_cycles(hal, 400);
        spins += 1;
    }
    read_wifi_busy_mask() == 0
}

/// Distinguish full Wi-Fi reinit (cold boot, `sub_id=6` reinit, or TDMA ring re-sync) from
/// pure L1 SER pause/resume (`WaitInodeStopAction(0)` / `sub_id=2` without `sub_id=6`).
#[inline(always)]
const fn should_reset_wifi_states(
    wifi_needs_reset: bool,
    init_reinit_gen: u32,
    cur_reinit_gen: u32,
    init_tdma_gen: u32,
    cur_tdma_gen: u32,
) -> bool {
    wifi_needs_reset || init_reinit_gen != cur_reinit_gen || init_tdma_gen != cur_tdma_gen
}

/// Publish a fresh TDMA TX producer snapshot into Hart 1's `tdma_tx_widx` only when:
/// - `init_tdma_tx_hw()` / `refresh_tdma_tx_init_idx()` bumped `tdma_tx_init_gen` since the
///   last publication (true full init or explicit re-sync), or
/// - this activation reset `ErxdState` (`reset_states`), in which case the cursor is re-read
///   from hardware producer `TDMA_TX_RING0_IDX (0x1FB5_0808)` (never DIDX or a stale last-init
///   value). Quiesce guarantees Hart 1 already kicked pending TDMA TX descriptors, so
///   `tdma_tx_pending == 0` and hardware CIDX == software `tdma_tx_widx`.
/// Pure pause/resume (`WaitInodeStopAction(0)` / `sub_id=2`) with neither condition leaves the
/// live `tdma_tx_widx` (and `tdma_tx_pending`) untouched.
#[inline(always)]
fn sync_erxd_tdma_tx_cursor<H: MmioOps>(
    wifi_init: &mut WifiInitContext,
    erxd: &mut npu_eagle_wifi::ErxdState,
    synced_gen: &mut u32,
    reset_states: bool,
    hal: &H,
) {
    if wifi_init.tdma_tx_init_gen != *synced_gen {
        erxd.tdma_tx_widx = wifi_init.tdma_tx_init_idx;
        erxd.tdma_tx_didx_cached = u32::MAX;
        *synced_gen = wifi_init.tdma_tx_init_gen;
    } else if reset_states {
        erxd.tdma_tx_widx = wifi_init.refresh_tdma_tx_init_idx(hal);
        erxd.tdma_tx_didx_cached = u32::MAX;
        *synced_gen = wifi_init.tdma_tx_init_gen;
    }
}

#[inline(never)]
unsafe fn record_quiesce_timeout(cluster: *mut FirmwareCluster, hal: &DynHartHal, busy_mask: u8) {
    let _ = (*cluster).ndbg.inc_counter(hal, NdbgCounter::WifiErrs);
    let _ = (*cluster).rt.w3.enqueue_urgent_event(
        hal,
        npu_supervisor::w3::W3_EVT_HART,
        0,
        0x8000_0000 | (busy_mask as u32),
    );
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

struct QuiesceWifiAdapter<
    'a,
    H: MmioOps + CacheOps + CycleCounter + HwMutexOps,
    F: FnMut(&DynHartHal),
> {
    inner: WifiInitMboxAdapter<'a, H>,
    hal: &'a DynHartHal,
    on_quiesced: F,
    quiesce_timed_out: bool,
    timed_out_mask: u8,
}

impl<'a, H: MmioOps + CacheOps + CycleCounter + HwMutexOps, F: FnMut(&DynHartHal)>
    QuiesceWifiAdapter<'a, H, F>
{
    #[inline(always)]
    fn new(
        ctx: &'a mut WifiInitContext,
        hal: &'a DynHartHal,
        hal_inner: &'a H,
        on_quiesced: F,
    ) -> Self {
        Self {
            inner: WifiInitMboxAdapter::new(ctx, hal_inner),
            hal,
            on_quiesced,
            quiesce_timed_out: false,
            timed_out_mask: 0,
        }
    }

    #[inline(always)]
    fn needs_quiesce(ifindex: u8, cmd: WlanSetCmd, words: &[u32]) -> bool {
        match cmd {
            WlanSetCmd::WaitInodeTxrxRegAddr => ifindex == 4 || ifindex == 6,
            WlanSetCmd::WaitInodeStopAction => words.get(2).copied().unwrap_or(0) != 0,
            _ => false,
        }
    }
}

impl<H: MmioOps + CacheOps + CycleCounter + HwMutexOps, F: FnMut(&DynHartHal)> WifiMboxHandler
    for QuiesceWifiAdapter<'_, H, F>
{
    fn on_set(&mut self, ifindex: u8, cmd: WlanSetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
        if Self::needs_quiesce(ifindex, cmd, words) {
            // Synchronously stop Hart 1–5 datapath loops before waiting for quiescence.
            npu_eagle_wifi::set_wifi_stopping(true);
            set_wifi_active(false);
            if !wait_wifi_harts_quiescent(self.hal) {
                self.quiesce_timed_out = true;
                self.timed_out_mask = read_wifi_busy_mask();
                return Err(MboxError::NotInitialized);
            }
            (self.on_quiesced)(self.hal);
        }
        self.inner.on_set(ifindex, cmd, words)
    }

    fn on_get(&mut self, ifindex: u8, cmd: WlanGetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
        self.inner.on_get(ifindex, cmd, words)
    }
}

/// Read aggregated TLM totals via the uncached `TLM_CTL_BASE` (`0x441A_B400`) seqlock
/// so Hart 0 never takes `&(*rt).tlm` aliasing Hart 6's `&mut (*rt).tlm`.
/// Returns `(total_pkts, total_bytes, epoch)`.
#[inline(never)]
fn read_tlm_summary_uncached<H: MmioOps + CacheOps>(hal: &H, base: u32) -> (u64, u64, u32) {
    use npu_supervisor::tlm;
    let mut attempt = 0u32;
    while attempt < TLM_SEQLOCK_MAX_RETRIES {
        let e1 = hal.read32(base + tlm::TLM_CTL_OFF_AGG_EPOCH);
        if (e1 & 1) == 0 {
            hal.fence_rw();
            let rx_p = (hal.read32(base + tlm::TLM_CTL_OFF_RX_PKTS_LO) as u64)
                | ((hal.read32(base + tlm::TLM_CTL_OFF_RX_PKTS_HI) as u64) << 32);
            let rx_b = (hal.read32(base + tlm::TLM_CTL_OFF_RX_BYTES_LO) as u64)
                | ((hal.read32(base + tlm::TLM_CTL_OFF_RX_BYTES_HI) as u64) << 32);
            let tx_p = (hal.read32(base + tlm::TLM_CTL_OFF_TX_PKTS_LO) as u64)
                | ((hal.read32(base + tlm::TLM_CTL_OFF_TX_PKTS_HI) as u64) << 32);
            let tx_b = (hal.read32(base + tlm::TLM_CTL_OFF_TX_BYTES_LO) as u64)
                | ((hal.read32(base + tlm::TLM_CTL_OFF_TX_BYTES_HI) as u64) << 32);
            hal.fence_rw();
            let e2 = hal.read32(base + tlm::TLM_CTL_OFF_AGG_EPOCH);
            if e1 == e2 {
                return (rx_p.wrapping_add(tx_p), rx_b.wrapping_add(tx_b), e2);
            }
        }
        attempt = attempt.wrapping_add(1);
    }
    (0, 0, 0)
}

/// Shift-only exponential idle backoff for control harts (zero mul/div).
#[inline(always)]
const fn idle_backoff_step(cur: u32, max_cycles: u32) -> u32 {
    let next = cur << 1;
    if next > max_cycles || next < cur {
        max_cycles
    } else {
        next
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
                    let qhal = MboxQueueHal {
                        base: hal,
                        mbox_idx: q,
                    };
                    // Publish Hart 2's live TX ring CPU indices so `WaitNpuInfo(0/1/2)` reads
                    // the real `etxf.tx_cidx` without aliasing Hart 2's state.
                    (*cluster).wifi_init.tx_ring_cpu_idx =
                        npu_eagle_wifi::live_tx_cidx();
                    (*cluster).wifi_init.datapath_busy_mask = read_wifi_busy_mask();
                    let hot = sram_hot::sram_hot_ptr();
                    let mut wifi_adapter = QuiesceWifiAdapter::new(
                        &mut (*cluster).wifi_init,
                        hal,
                        hal,
                        move |quiesced_hal: &DynHartHal| {
                            // Return private 8-token caches to the shared pool before clearing
                            // so pause/resume or reset paths never silently lose up to 14 tokens.
                            let pool = (*hot).h2.etxf_cfg.token_pool;
                            let _ = (*hot)
                                .h2
                                .etxf
                                .return_tok_cache_to_pool(quiesced_hal, pool);
                            let _ = (*hot)
                                .h5
                                .etxf1
                                .return_tok_cache_to_pool(quiesced_hal, pool);
                        },
                    );
                    let mut aux = PpeAuxHandler {
                        ndbg: &(*cluster).ndbg,
                        hal,
                        ppe: &mut (*cluster).ppe_hwnat,
                    };
                    let _ = (*cluster).mbox.mbox_isr(
                        &qhal,
                        8 + (q as u32),
                        &mut wifi_adapter,
                        &mut aux,
                        Some(&(*cluster).ndbg),
                    );
                    let q_timed_out = wifi_adapter.quiesce_timed_out;
                    let q_mask = wifi_adapter.timed_out_mask;
                    if q_timed_out {
                        record_quiesce_timeout(cluster, hal, q_mask);
                        // A stop/config quiesce that timed out must look stopped so a later
                        // id=2/id=7 resume bumps cfg_gen and clears WIFI_STOPPING.
                        (*cluster).wifi_init.hw_stopped = true;
                    }
                    if !(*cluster).wifi_init.init_done {
                        (*cluster).wifi_needs_reset = true;
                    }
                    if (*cluster).wifi_init.hw_stopped {
                        npu_eagle_wifi::set_wifi_stopping(true);
                        set_wifi_active(false);
                        (*cluster).wifi.active = false;
                        if !q_timed_out && !wait_wifi_harts_quiescent(hal) {
                            record_quiesce_timeout(cluster, hal, read_wifi_busy_mask());
                        }
                        (*cluster).wifi_init.datapath_busy_mask = read_wifi_busy_mask();
                    }
                    if (*cluster).wifi_init.rro_tbl_gen != (*cluster).wifi_rro_tbl_gen {
                        let was_active = wifi_is_active();
                        if was_active {
                            npu_eagle_wifi::set_wifi_stopping(true);
                            set_wifi_active(false);
                        }
                        if !wait_wifi_harts_quiescent(hal) {
                            (*cluster).wifi.active = false;
                            record_quiesce_timeout(cluster, hal, read_wifi_busy_mask());
                        } else {
                            let rro_words = (*hot)
                                .shared
                                .rro_addr_elem_bases
                                .len()
                                .min((*cluster).wifi_init.rro_addr_elem_bases.len());
                            copy_words_8w(
                                (*hot).shared.rro_addr_elem_bases.as_mut_ptr(),
                                (*cluster).wifi_init.rro_addr_elem_bases.as_ptr(),
                                rro_words,
                            );
                            if (*cluster).wifi_init.rro_session_tbl_base != 0 {
                                (*hot).h1.erxd_cfg.session_tbl_base =
                                    ((*cluster).wifi_init.rro_session_tbl_base & 0x3FFF_FFFF)
                                        | 0x4000_0000;
                            }
                            fence_rw();
                            (*cluster).wifi_rro_tbl_gen = (*cluster).wifi_init.rro_tbl_gen;
                            if was_active && !(*cluster).wifi_init.hw_stopped {
                                let ep = bump_wifi_epoch(&mut (*cluster).wifi_epoch);
                                npu_eagle_wifi::set_wifi_stopping(false);
                                set_wifi_active_epoch(ep);
                            }
                        }
                    }
                }
                q += 1;
            }
            if (*cluster).wifi_init.init_done
                && !(*cluster).wifi_init.hw_stopped
                && (*cluster).wifi_init.cfg_gen != (*cluster).wifi_cfg_gen
            {
                let hot = sram_hot::sram_hot_ptr();
                npu_eagle_wifi::set_wifi_stopping(true);
                set_wifi_active(false);
                if !wait_wifi_harts_quiescent(hal) {
                    (*cluster).wifi.active = false;
                    record_quiesce_timeout(cluster, hal, read_wifi_busy_mask());
                } else if let Some(cfgs) = (*cluster).wifi_init.build_all_hart_configs() {
                    (*hot).h1.erxd_cfg = cfgs.erxd;
                    (*hot).h2.etxf_cfg = cfgs.etxf;
                    (*hot).h2.etxf_cfg.mode = BUILD_NPU_TX_MODE;
                    (*hot).h5.etxf_cfg = (*hot).h2.etxf_cfg;
                    (*hot).h3.ec3l_cfg = cfgs.ec3l;
                    (*hot).h4.erfl_cfg = cfgs.erfl;
                    let rro_words = (*hot)
                        .shared
                        .rro_addr_elem_bases
                        .len()
                        .min((*cluster).wifi_init.rro_addr_elem_bases.len());
                    copy_words_8w(
                        (*hot).shared.rro_addr_elem_bases.as_mut_ptr(),
                        (*cluster).wifi_init.rro_addr_elem_bases.as_ptr(),
                        rro_words,
                    );
                    (*cluster).wifi_rro_tbl_gen = (*cluster).wifi_init.rro_tbl_gen;
                    let mut reset_wifi_states = false;
                    if should_reset_wifi_states(
                        (*cluster).wifi_needs_reset,
                        (*cluster).wifi_init.reinit_gen,
                        (*cluster).wifi_reinit_gen,
                        (*cluster).wifi_init.tdma_rx_gen,
                        (*cluster).wifi_tdma_gen,
                    ) {
                        // Preserve any cached H2/H5 tokens and parked H3 emergency tokens even if
                        // this reset path did not go through `QuiesceWifiAdapter::on_quiesced`.
                        let pool = (*hot).h2.etxf_cfg.token_pool;
                        let _ = (*hot).h2.etxf.return_tok_cache_to_pool(hal, pool);
                        let _ = (*hot).h5.etxf1.return_tok_cache_to_pool(hal, pool);
                        if !(*hot).h2.etxf.unreturned_tok_slice().is_empty() {
                            let _ = (*hot)
                                .h3
                                .ec3l
                                .park_tokens_quiesced((*hot).h2.etxf.unreturned_tok_slice());
                            (*hot).h2.etxf.clear_tok_cache();
                        }
                        if !(*hot).h5.etxf1.unreturned_tok_slice().is_empty() {
                            let _ = (*hot)
                                .h3
                                .ec3l
                                .park_tokens_quiesced((*hot).h5.etxf1.unreturned_tok_slice());
                            (*hot).h5.etxf1.clear_tok_cache();
                        }
                        let _ = (*hot).h3.ec3l.flush_emergency_to_pool(hal, pool);
                        let remaining_parked = (*hot).h3.ec3l.emergency_parked_len();
                        if remaining_parked > 0 {
                            let _ = (*cluster)
                                .ndbg
                                .add_counter(hal, NdbgCounter::WifiErrs, remaining_parked as u32);
                        }
                        let saved_tdma_idx0 = (*hot).h2.etxf.tdma_idx[0];
                        let saved_tdma_idx1 = (*hot).h5.etxf1.tdma_idx[1];
                        (*hot).h1.erxd = npu_eagle_wifi::ErxdState::new();
                        (*hot).h2.etxf = npu_eagle_wifi::EtxfState::new(0xA5A5_1710);
                        (*hot).h5.etxf1 = npu_eagle_wifi::EtxfState::new(0xA5A5_1710 ^ 0x5A5A_0005);
                        (*hot).h3.ec3l.reset_preserving_emergency();
                        (*hot).h4.erfl = npu_eagle_wifi::ErflState::new();
                        npu_eagle_wifi::reset_live_tx_cidx();
                        if (*cluster).wifi_init.tdma_rx_gen != (*cluster).wifi_tdma_gen {
                            (*hot).h2.etxf.tdma_idx = (*cluster).wifi_init.tdma_rx_init_idx;
                            (*hot).h5.etxf1.tdma_idx = (*cluster).wifi_init.tdma_rx_init_idx;
                            (*cluster).wifi_tdma_gen = (*cluster).wifi_init.tdma_rx_gen;
                        } else {
                            (*hot).h2.etxf.tdma_idx[0] = saved_tdma_idx0;
                            (*hot).h5.etxf1.tdma_idx[1] = saved_tdma_idx1;
                        }
                        (*cluster).wifi_reinit_gen = (*cluster).wifi_init.reinit_gen;
                        (*cluster).wifi_needs_reset = false;
                        reset_wifi_states = true;
                    }
                    (*hot)
                        .h1
                        .erxd
                        .set_tdma_tx_ring_base((*cluster).wifi_init.sram.tdma_tx_ring_base);
                    sync_erxd_tdma_tx_cursor(
                        &mut (*cluster).wifi_init,
                        &mut (*hot).h1.erxd,
                        &mut (*cluster).wifi_tdma_tx_gen,
                        reset_wifi_states,
                        hal,
                    );
                    (*hot)
                        .h1
                        .erxd
                        .set_force_to_cpu((*cluster).wifi_init.effective_force_to_cpu());
                    fence_rw();
                    (*cluster).wifi.active = true;
                    (*cluster).wifi_cfg_gen = (*cluster).wifi_init.cfg_gen;
                    let ep = bump_wifi_epoch(&mut (*cluster).wifi_epoch);
                    npu_eagle_wifi::set_wifi_stopping(false);
                    set_wifi_active_epoch(ep);
                }
            }
            // Sync runtime `WaitIsForceToCpu` / `WaitTranToCpu` lock-free on every mailbox dispatch
            // (they mutate `wifi_init` without bumping `cfg_gen`).
            npu_eagle_wifi::set_wifi_force_to_cpu((*cluster).wifi_init.effective_force_to_cpu());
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

/// Publish live X-ray datapath telemetry to `TLM_CTL` (`0x441AB400`) on Hart 6's cold
/// 50 ms tick (`40_000_000` cycles @ 800 MHz, zero `HW_MUTEX`). Sums dual-TX Hart 2 (`etxf`)
/// + Hart 5 (`etxf1`) and distinguishes `tdma_tx_sent` (`diag[22]`) vs `host_tx_sent` (`diag[1]`).
#[inline(never)]
unsafe fn publish_eagle_telemetry(
    wifi: *mut HotEagleWifiHooks,
    tlm: &mut npu_supervisor::tlm::TlmRing,
    ndbg: &NdbgWindow,
    hal: &DynHartHal,
    heartbeat: u32,
    last_anomaly_errs: &mut u32,
) {
    let hot = sram_hot::sram_hot_ptr();
    let _ = wifi;
    let erxd = read_volatile(core::ptr::addr_of!((*hot).h1.erxd.stats));
    let etxf0 = read_volatile(core::ptr::addr_of!((*hot).h2.etxf.stats));
    let etxf1 = read_volatile(core::ptr::addr_of!((*hot).h5.etxf1.stats));
    let ec3l = read_volatile(core::ptr::addr_of!((*hot).h3.ec3l.stats));
    let erfl = read_volatile(core::ptr::addr_of!((*hot).h4.erfl.stats));
    let live = npu_eagle_wifi::live_tx_cidx();
    let in0 = read_volatile(core::ptr::addr_of!((*hot).h3.ec3l.in_ring_size[0]));
    let in1 = read_volatile(core::ptr::addr_of!((*hot).h3.ec3l.in_ring_size[1]));
    let in_base0 = read_volatile(core::ptr::addr_of!((*hot).h3.ec3l.in_ring_base[0]));
    let in_base1 = read_volatile(core::ptr::addr_of!((*hot).h3.ec3l.in_ring_base[1]));
    let out_base0 = read_volatile(core::ptr::addr_of!((*hot).h3.ec3l.out_ring_base[0]));
    let out_base1 = read_volatile(core::ptr::addr_of!((*hot).h3.ec3l.out_ring_base[1]));
    let txd_space0 = read_volatile(core::ptr::addr_of!((*hot).h2.etxf_cfg.txd_space[0]));
    let txdone_desc_base = read_volatile(core::ptr::addr_of!((*hot).h3.ec3l_cfg.txdone_desc_base));

    let total_host_tx = etxf0.host_tx_sent.wrapping_add(etxf1.host_tx_sent);
    let total_tdma_tx = etxf0.tdma_tx_sent.wrapping_add(etxf1.tdma_tx_sent);
    let total_tx_full = etxf0.tx_ring_full.wrapping_add(etxf1.tx_ring_full);
    let total_kicks = etxf0.kicks.wrapping_add(etxf1.kicks);

    let diag = [
        ec3l.host_in_drained,
        total_host_tx,
        total_tx_full,
        live[0],
        live[1],
        total_kicks,
        ec3l.txdone_reports,
        ec3l.host_sw_tokens,
        ec3l.txdone_host_forwarded,
        ec3l.txdone_fwd_drops,
        ec3l.out_txq_drained,
        ec3l.out_mseg_drained,
        ec3l.host_out_full,
        ec3l.dma_addr_rejects,
        ec3l.dma_copy_timeouts,
        ec3l.bus_faults,
        erxd.ind_cmds,
        erxd.rxds_processed,
        erxd.pg_owner_timeouts,
        erxd.rro_budget_breaks,
        erfl.rx_refilled,
        erfl.pg_refilled,
        total_tdma_tx,
        (in0 << 16) | (in1 & 0xFFFF),
    ];
    let wm = [
        in_base0,
        in_base1,
        out_base0,
        out_base1,
        txd_space0,
        txdone_desc_base,
        ec3l.last_host_in_pkt_phys,
        ec3l.last_rejected_addr,
    ];
    let rx_pkts = erxd.rxds_processed as u64;
    let total_tx_u32 = total_tdma_tx.wrapping_add(total_host_tx);
    let tx_pkts = total_tx_u32 as u64;
    let anomaly_errs = ec3l
        .overflow_drops
        .wrapping_add(etxf0.spsc_inverted_events)
        .wrapping_add(etxf1.spsc_inverted_events);
    if anomaly_errs != *last_anomaly_errs {
        let delta = anomaly_errs.wrapping_sub(*last_anomaly_errs);
        if delta < 0x8000_0000 {
            let _ = ndbg.add_counter(hal, NdbgCounter::WifiErrs, delta);
        }
        *last_anomaly_errs = anomaly_errs;
    }
    ndbg.set_counter(hal, NdbgCounter::WifiTxPkts, total_tx_u32);
    tlm.publish_eagle_snapshot(hal, rx_pkts, tx_pkts, heartbeat, &diag, &wm);
}

#[inline(never)]
fn run_hart0(cluster: *mut FirmwareCluster) -> ! {
    const MAX_MBOX_STREAK_BEFORE_W3: u32 = 16;
    const HART0_IDLE_BASE: u32 = 8_000;
    const HART0_IDLE_MAX: u32 = 64_000;
    let hal = DynHartHal { hart_id: 0 };
    let mut beat = 0u32;
    let mut mail_streak = 0u32;
    let mut idle_delay = HART0_IDLE_BASE;
    let mut beats = [0u32; 8];
    let mut safe = [false; 8];
    let mut last_cyc = hal.mcycle();
    let mut mbq8_mon = npu_plic_timer::Mbq8HeartbeatMonitor::new(boot_cpu_clk_mhz(), last_cyc);
    let mut mbq8_l3_alerts = 0u32;
    let mut mbq8_was_alerted = false;
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(0, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = unsafe { (*cluster).ndbg.beat(&hal, 0) };
        }
        let p0 = hal.mcycle();
        let had_mail = service_hart0_mbox_and_ndbg(cluster, &hal);

        if had_mail {
            mail_streak = mail_streak.wrapping_add(1);
            idle_delay = HART0_IDLE_BASE;
            mbq8_mon.record_host_ack(p0);
            mbq8_was_alerted = false;
        } else {
            mail_streak = 0;
        }

        let mut should_sleep = false;
        // Prevent continuous mailbox bursts from starving W3 supervision.
        if !had_mail || mail_streak >= MAX_MBOX_STREAK_BEFORE_W3 {
            mail_streak = 0;
            let mbq8_state = mbq8_mon.poll_heartbeat(p0, had_mail);
            if mbq8_state == npu_plic_timer::Mbq8LivenessState::L3CheckEscalated {
                if !mbq8_was_alerted {
                    mbq8_l3_alerts = mbq8_l3_alerts.wrapping_add(1);
                    mbq8_was_alerted = true;
                }
            } else {
                mbq8_was_alerted = false;
            }
            let mut h = 0usize;
            while h < 8 {
                unsafe {
                    let bp = (&raw const HART_BEATS) as *const u32;
                    let sp = (&raw const HART_SAFE) as *const u32;
                    beats[h] = read_volatile(bp.add(h));
                    safe[h] = read_volatile(sp.add(h)) != 0;
                }
                h += 1;
            }
            let ticked = unsafe {
                let hot = sram_hot::sram_hot_ptr();
                write_volatile(
                    &raw mut (*hot).shared.hot_counters[sram_hot::HOT_CNT_H0_HEARTBEAT],
                    mbq8_mon.heartbeat_seq,
                );
                write_volatile(
                    &raw mut (*hot).shared.hot_counters[sram_hot::HOT_CNT_MBQ8_L3_ALERTS],
                    mbq8_l3_alerts,
                );
                let _ = (*cluster).rt.w3.sync_mib30_v2(&hal);
                let tlm_summary = read_tlm_summary_uncached(&hal, TLM_CTL_UNCACHED_BASE);
                let ticked = (*cluster)
                    .rt
                    .w3
                    .hart0_poll_with_tlm(&hal, &beats, &safe, tlm_summary);
                if ticked {
                    if (*cluster).rt.w3.last_tick_critical_trigger
                        != npu_supervisor::w3::T6_TRIGGER_NONE
                    {
                        (*cluster).ndbg.set_counter(
                            &hal,
                            NdbgCounter::BootCpuClkMhz,
                            boot_cpu_clk_mhz(),
                        );
                        let _ = (*cluster).ndbg.inc_counter(&hal, NdbgCounter::TrapErrs);
                        hal.fence_rw();
                    }
                    (*cluster).rt.emlsr.scan_tick(&hal, &mut (*cluster).rt.w3);
                    npu_eagle_wifi::set_emlsr_armed_count(
                        (*cluster).rt.emlsr.stats.active_entries,
                    );
                }
                ticked
            };
            if !had_mail {
                if ticked {
                    idle_delay = HART0_IDLE_BASE;
                }
                should_sleep = true;
            }
        }
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= CTRL_PMU_FLUSH_ITERS {
            let _ = unsafe { (*cluster).ndbg.add_counter(&hal, NdbgCounter::H0BusyCycles, acc_busy) };
            let _ = unsafe { (*cluster).ndbg.add_counter(&hal, NdbgCounter::H0TotalCycles, acc_total) };
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(0, beat, true);
        if should_sleep {
            ctrl_hart_idle_wait(&hal, 0, idle_delay, HART0_IDLE_MAX);
            idle_delay = idle_backoff_step(idle_delay, HART0_IDLE_MAX);
        }
    }
}

#[inline(never)]
fn run_hart1_erxd(hot: *mut sram_hot::HotDatapathSram) -> ! {
    const H1_IDLE_BASE: u32 = 128;
    const H1_IDLE_MAX: u32 = 1_024;
    let hal = DynHartHal { hart_id: 1 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut idle_delay = H1_IDLE_BASE;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_work_cyc = 0u32;
    let mut acc_frames = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(1, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = ndbg.beat(&hal, 1);
        }
        if !wifi_is_active() {
            idle_delay = H1_IDLE_BASE;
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
        set_hart_wifi_busy(1, true);
        let epoch = wifi_active_epoch();
        if epoch == 0 {
            set_hart_wifi_busy(1, false);
            record_local_beat(1, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        let p0 = hal.mcycle();
        let (work, ppe_enq, ppe_kicks, ppe_fb) = unsafe {
            let work = HotEagleWifiHooks::poll_hart1_erxd_disjoint(
                &mut (*hot).h1.erxd,
                &(*hot).h1.erxd_cfg,
                &(*hot).shared.rro_addr_elem_bases,
                &(*hot).h4.erfl_cfg.msdu_pg_pool,
                &(*hot).h4.erfl_cfg.rx_bufid_pool,
                32,
                &hal,
            );
            let st = (*hot).h1.erxd.stats;
            (work, st.ppe_tx_enqueued, st.ppe_tx_kicks, st.ppe_fallback_txq)
        };
        set_hart_wifi_busy(1, false);
        let p1 = hal.mcycle();
        let dt = p1.wrapping_sub(p0);
        let loop_dt = p1.wrapping_sub(last_cyc);
        last_cyc = p1;
        acc_busy = acc_busy.wrapping_add(dt);
        acc_total = acc_total.wrapping_add(loop_dt);
        if work > 0 {
            acc_work_cyc = acc_work_cyc.wrapping_add(dt);
            acc_frames = acc_frames.wrapping_add(work);
            idle_delay = H1_IDLE_BASE;
        }
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H1BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H1TotalCycles, acc_total);
            ndbg.set_counter(&hal, NdbgCounter::H1PpeTxEnq, ppe_enq);
            ndbg.set_counter(&hal, NdbgCounter::H1PpeTxKicks, ppe_kicks);
            ndbg.set_counter(&hal, NdbgCounter::H1PpeFallbackTxq, ppe_fb);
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
            delay_cycles(&hal, idle_delay);
            idle_delay = idle_backoff_step(idle_delay, H1_IDLE_MAX);
        }
    }
}

#[inline(never)]
fn run_hart2_etxf(hot: *mut sram_hot::HotDatapathSram) -> ! {
    const H2_IDLE_BASE: u32 = 128;
    const H2_IDLE_MAX: u32 = 1_024;
    let hal = DynHartHal { hart_id: 2 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut idle_delay = H2_IDLE_BASE;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_work_cyc = 0u32;
    let mut acc_frames = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(2, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = ndbg.beat(&hal, 2);
        }
        if !wifi_is_active() {
            idle_delay = H2_IDLE_BASE;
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
        set_hart_wifi_busy(2, true);
        let epoch = wifi_active_epoch();
        if epoch == 0 {
            set_hart_wifi_busy(2, false);
            record_local_beat(2, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            HotEagleWifiHooks::poll_hart2_etxf_disjoint(
                &mut (*hot).h2.etxf,
                &(*hot).h2.etxf_cfg,
                npu_eagle_wifi::EAGLE_TX_HOST_BUDGET,
                &hal,
            )
        };
        set_hart_wifi_busy(2, false);
        let p1 = hal.mcycle();
        let dt = p1.wrapping_sub(p0);
        let loop_dt = p1.wrapping_sub(last_cyc);
        last_cyc = p1;
        acc_busy = acc_busy.wrapping_add(dt);
        acc_total = acc_total.wrapping_add(loop_dt);
        if work > 0 {
            acc_work_cyc = acc_work_cyc.wrapping_add(dt);
            acc_frames = acc_frames.wrapping_add(work);
            idle_delay = H2_IDLE_BASE;
        }
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H2BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H2TotalCycles, acc_total);
            if acc_frames > 0 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H2WorkCycles, acc_work_cyc);
                let _ = ndbg.add_counter(&hal, NdbgCounter::H2WorkFrames, acc_frames);
                acc_work_cyc = 0;
                acc_frames = 0;
            }
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(2, beat, true);
        if work == 0 {
            delay_cycles(&hal, idle_delay);
            idle_delay = idle_backoff_step(idle_delay, H2_IDLE_MAX);
        }
    }
}

#[inline(never)]
fn run_hart3_ec3l(hot: *mut sram_hot::HotDatapathSram) -> ! {
    const H3_IDLE_BASE: u32 = 256;
    const H3_IDLE_MAX: u32 = 2_048;
    let hal = DynHartHal { hart_id: 3 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut idle_delay = H3_IDLE_BASE;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_iters = 0u32;
    let mut seen_epoch = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(3, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = ndbg.beat(&hal, 3);
        }
        if !wifi_is_active() {
            seen_epoch = 0;
            idle_delay = H3_IDLE_BASE;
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
        set_hart_wifi_busy(3, true);
        let epoch = wifi_active_epoch();
        if epoch == 0 {
            set_hart_wifi_busy(3, false);
            record_local_beat(3, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        let epoch_changed = epoch != seen_epoch;
        if epoch_changed {
            seen_epoch = epoch;
        }
        let (p0, work) = unsafe {
            if epoch_changed
                || ((*hot).h3.ec3l.hostadpt_needs_init() && (beat & 0xFF) == 0)
            {
                (*hot).h3.ec3l.try_init_hostadpt(&hal);
            }
            let p0 = hal.mcycle();
            let work = HotEagleWifiHooks::poll_hart3_ec3l_disjoint(
                &mut (*hot).h3.ec3l,
                &(*hot).h3.ec3l_cfg,
                32,
                &hal,
            );
            (p0, work)
        };
        set_hart_wifi_busy(3, false);
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
        if work > 0 {
            idle_delay = H3_IDLE_BASE;
        }
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H3BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H3TotalCycles, acc_total);
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(3, beat, true);
        if work == 0 {
            delay_cycles(&hal, idle_delay);
            idle_delay = idle_backoff_step(idle_delay, H3_IDLE_MAX);
        }
    }
}

#[inline(never)]
fn run_hart4_erfl(hot: *mut sram_hot::HotDatapathSram) -> ! {
    const H4_IDLE_BASE: u32 = 256;
    const H4_IDLE_MAX: u32 = 2_048;
    let hal = DynHartHal { hart_id: 4 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut idle_delay = H4_IDLE_BASE;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(4, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = ndbg.beat(&hal, 4);
        }
        if !wifi_is_active() {
            idle_delay = H4_IDLE_BASE;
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
        set_hart_wifi_busy(4, true);
        let epoch = wifi_active_epoch();
        if epoch == 0 {
            set_hart_wifi_busy(4, false);
            record_local_beat(4, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            HotEagleWifiHooks::poll_hart4_erfl_disjoint(
                &mut (*hot).h4.erfl,
                &(*hot).h4.erfl_cfg,
                64,
                &hal,
            )
        };
        set_hart_wifi_busy(4, false);
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
        if work > 0 {
            idle_delay = H4_IDLE_BASE;
        }
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H4BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H4TotalCycles, acc_total);
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(4, beat, true);
        if work == 0 {
            delay_cycles(&hal, idle_delay);
            idle_delay = idle_backoff_step(idle_delay, H4_IDLE_MAX);
        }
    }
}

/// Hart 5 (`ETX1`): Dedicated 5G Band 1 lock-free Wi-Fi TX worker (`nputx1`, DMA ch 2).
/// Under `nputx0`, idles safely without touching TX rings. Never touches `HW_MUTEX 3/4`.
#[inline(never)]
fn run_hart5_etxf1(hot: *mut sram_hot::HotDatapathSram) -> ! {
    const H5_IDLE_BASE: u32 = 128;
    const H5_IDLE_MAX: u32 = 1_024;
    let hal = DynHartHal { hart_id: 5 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut idle_delay = H5_IDLE_BASE;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_work_cyc = 0u32;
    let mut acc_frames = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(5, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = ndbg.beat(&hal, 5);
        }
        #[cfg(feature = "nputx0")]
        {
            let _ = (hot, &mut idle_delay, &mut acc_busy, &mut acc_work_cyc, &mut acc_frames);
            let now = hal.mcycle();
            acc_total = acc_total.wrapping_add(now.wrapping_sub(last_cyc));
            last_cyc = now;
            acc_iters = acc_iters.wrapping_add(1);
            if acc_iters >= 16 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H5TotalCycles, acc_total);
                acc_total = 0;
                acc_iters = 0;
            }
            record_local_beat(5, beat, true);
            delay_cycles(&hal, 40_000);
            continue;
        }
        #[cfg(feature = "nputx1")]
        {
            if !wifi_is_active() {
                idle_delay = H5_IDLE_BASE;
                let now = hal.mcycle();
                acc_total = acc_total.wrapping_add(now.wrapping_sub(last_cyc));
                last_cyc = now;
                acc_iters = acc_iters.wrapping_add(1);
                if acc_iters >= 16 {
                    let _ = ndbg.add_counter(&hal, NdbgCounter::H5TotalCycles, acc_total);
                    acc_total = 0;
                    acc_iters = 0;
                }
                record_local_beat(5, beat, true);
                delay_cycles(&hal, 40_000);
                continue;
            }
            set_hart_wifi_busy(5, true);
            let epoch = wifi_active_epoch();
            if epoch == 0 {
                set_hart_wifi_busy(5, false);
                record_local_beat(5, beat, true);
                delay_cycles(&hal, 40_000);
                continue;
            }
            let p0 = hal.mcycle();
            let work = unsafe {
                HotEagleWifiHooks::poll_hart5_etxf_disjoint(
                    &mut (*hot).h5.etxf1,
                    &(*hot).h5.etxf_cfg,
                    npu_eagle_wifi::EAGLE_TX_HOST_BUDGET,
                    &hal,
                )
            };
            set_hart_wifi_busy(5, false);
            let p1 = hal.mcycle();
            let dt = p1.wrapping_sub(p0);
            let loop_dt = p1.wrapping_sub(last_cyc);
            last_cyc = p1;
            acc_busy = acc_busy.wrapping_add(dt);
            acc_total = acc_total.wrapping_add(loop_dt);
            if work > 0 {
                acc_work_cyc = acc_work_cyc.wrapping_add(dt);
                acc_frames = acc_frames.wrapping_add(work);
                idle_delay = H5_IDLE_BASE;
            }
            acc_iters = acc_iters.wrapping_add(1);
            if acc_iters >= 64 {
                let _ = ndbg.add_counter(&hal, NdbgCounter::H5BusyCycles, acc_busy);
                let _ = ndbg.add_counter(&hal, NdbgCounter::H5TotalCycles, acc_total);
                if acc_frames > 0 {
                    let _ = ndbg.add_counter(&hal, NdbgCounter::H5WorkCycles, acc_work_cyc);
                    let _ = ndbg.add_counter(&hal, NdbgCounter::H5WorkFrames, acc_frames);
                    acc_work_cyc = 0;
                    acc_frames = 0;
                }
                acc_busy = 0;
                acc_total = 0;
                acc_iters = 0;
            }
            record_local_beat(5, beat, true);
            if work == 0 {
                delay_cycles(&hal, idle_delay);
                idle_delay = idle_backoff_step(idle_delay, H5_IDLE_MAX);
            }
        }
    }
}

#[inline(never)]
fn run_hart6_governance(
    rt: *mut NpuRuntime,
    sandbox: *mut Hart6SandboxHook,
    wifi: *mut HotEagleWifiHooks,
) -> ! {
    const HART6_IDLE_BASE: u32 = 16_000;
    const HART6_IDLE_MAX: u32 = 128_000;
    let hal = DynHartHal { hart_id: 6 };
    let ndbg = NdbgWindow::new();
    let mut beat = 0u32;
    let mut idle_delay = HART6_IDLE_BASE;
    let mut seen_sig: [(u32, u32, u32); 4] = [(0, 0, 0); 4];
    let mut scan_div: u32 = 0;
    let mut last_telemetry_cycle = hal.mcycle();
    let telemetry_period = telemetry_period_cycles(boot_cpu_clk_mhz());
    let mut telemetry_heartbeat = 0u32;
    let mut last_anomaly_errs = 0u32;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(6, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = ndbg.beat(&hal, 6);
        }
        let p0 = hal.mcycle();
        let mut had_event = false;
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
                    had_event = true;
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
            sync_dp_arena_resident_slots(&mut (*rt).dp_arena);
            match (*rt)
                .operator
                .poll_tick(&hal, &hal, &hal, &mut (*rt).tlm, &mut *sandbox)
            {
                Ok(Some((_slot_id, cycles))) => {
                    had_event = true;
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
                        had_event = true;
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
            let now = hal.mcycle();
            // Dynamic 50 ms telemetry cadence derived from `PLL_CFG_REG` (`clk_mhz * 50_000`,
            // exact `40,000,000` cycles @ 800 MHz; 0 runtime div, 0 HW_MUTEX on Hart 6).
            if now.wrapping_sub(last_telemetry_cycle) >= telemetry_period {
                had_event = true;
                last_telemetry_cycle = now;
                telemetry_heartbeat = telemetry_heartbeat.wrapping_add(1);
                publish_eagle_telemetry(
                    wifi,
                    &mut (*rt).tlm,
                    &ndbg,
                    &hal,
                    telemetry_heartbeat,
                    &mut last_anomaly_errs,
                );
            }
            let aot_active = (*rt).operator.loaded_mask() != 0;
            write_volatile(&raw mut HART6_AOT_ACTIVE, if aot_active { 1 } else { 0 });
            hal.fence_rw();
            (*rt).operator.is_bypass()
        };
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= CTRL_PMU_FLUSH_ITERS {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H6BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H6TotalCycles, acc_total);
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(6, beat, !is_bypass);
        if had_event {
            idle_delay = HART6_IDLE_BASE;
        }
        ctrl_hart_idle_wait(&hal, 6, idle_delay, HART6_IDLE_MAX);
        if !had_event {
            idle_delay = idle_backoff_step(idle_delay, HART6_IDLE_MAX);
        }
    }
}

#[inline(never)]
fn run_hart7_tr471(rt: *mut NpuRuntime) -> ! {
    const HART7_IDLE_BASE: u32 = 16_000;
    const HART7_IDLE_MAX: u32 = 128_000;
    let hal = DynHartHal { hart_id: 7 };
    let ndbg = NdbgWindow::new();
    unsafe {
        let _ = (*rt).tr471.init_page(&hal);
    }
    let mut beat = 0u32;
    let mut idle_delay = HART7_IDLE_BASE;
    let mut last_cyc = hal.mcycle();
    let mut acc_busy = 0u32;
    let mut acc_total = 0u32;
    let mut acc_iters = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(7, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = ndbg.beat(&hal, 7);
        }
        let p0 = hal.mcycle();
        // Hart 7 takes over all former Hart 5 control-plane tasks (`fasttab` + `tunnel_h5` MIB25
        // + `tunnel_h5.frag`) alongside `tunnel_h7` and `tr471` via the shared tick body
        // (zero Wi-Fi TX, zero HW_MUTEX).
        let had_event = unsafe {
            npu_runtime::poll_hart7_consolidated_tick(
                &mut (*rt).tunnel_h5,
                &mut (*rt).fasttab,
                &mut (*rt).tunnel_h7,
                &mut (*rt).tr471,
                &hal,
            )
            .had_event()
        };
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= CTRL_PMU_FLUSH_ITERS {
            let _ = ndbg.add_counter(&hal, NdbgCounter::H7BusyCycles, acc_busy);
            let _ = ndbg.add_counter(&hal, NdbgCounter::H7TotalCycles, acc_total);
            acc_busy = 0;
            acc_total = 0;
            acc_iters = 0;
        }
        record_local_beat(7, beat, true);
        if had_event {
            idle_delay = HART7_IDLE_BASE;
        }
        ctrl_hart_idle_wait(&hal, 7, idle_delay, HART7_IDLE_MAX);
        if !had_event {
            idle_delay = idle_backoff_step(idle_delay, HART7_IDLE_MAX);
        }
    }
}

#[inline(never)]
fn init_hart0_subsystems(c: &mut FirmwareCluster, hal0: &DynHartHal) {
    c.ndbg.init(hal0, NPU_FW_VERSION_STR);
    // CANON-070 (closes S305-F04): dynamically detect NPU CPU clock from `PLL_CFG_REG`
    // (`0x1FA2_01FC`) via `An7581Timer` (0 unsafe, 0 runtime div), guardrail-clamped to
    // `[75, 1000]` MHz with `800 MHz` fallback, and override cold-start defaults before
    // releasing Harts 1..7 via `NPU_CTRL_READY`.
    let clk_mhz = detect_boot_cpu_clk_mhz(hal0);
    c.boot_cpu_clk_mhz = clk_mhz;
    unsafe {
        write_volatile(&raw mut BOOT_CPU_CLK_MHZ, clk_mhz);
        let tr471_clk =
            (core::ptr::addr_of_mut!(c.rt.tr471) as *mut u8).add(TR471_CLOCK_MHZ_BYTE_OFF)
                as *mut u32;
        write_volatile(tr471_clk, clk_mhz);
        let frag_ticks = frag_timeout_cycles(clk_mhz);
        let tun5_to =
            (core::ptr::addr_of_mut!(c.rt.tunnel_h5) as *mut u8).add(FRAG_TIMEOUT_BYTE_OFF)
                as *mut u32;
        let tun7_to =
            (core::ptr::addr_of_mut!(c.rt.tunnel_h7) as *mut u8).add(FRAG_TIMEOUT_BYTE_OFF)
                as *mut u32;
        write_volatile(tun5_to, frag_ticks);
        write_volatile(tun7_to, frag_ticks);
    }
    c.ndbg.set_counter(hal0, NdbgCounter::BootCpuClkMhz, clk_mhz);
    let _ = c.ndbg.set_hart_loop(hal0, 0, npu_mbox_sram::ndbg::ndbg_tag(b'W', b'3', b'H', b'0'));
    let _ = c.ndbg.set_hart_loop(hal0, 1, loop_tag::ERXD);
    #[cfg(feature = "nputx1")]
    let _ = c.ndbg.set_hart_loop(hal0, 2, loop_tag::ETXF);
    #[cfg(feature = "nputx0")]
    let _ = c.ndbg.set_hart_loop(hal0, 2, npu_mbox_sram::ndbg::ndbg_tag(b'E', b'T', b'X', b'0'));
    let _ = c.ndbg.set_hart_loop(hal0, 3, loop_tag::EC3L);
    let _ = c.ndbg.set_hart_loop(hal0, 4, loop_tag::ERFL);
    #[cfg(feature = "nputx1")]
    let _ = c.ndbg.set_hart_loop(hal0, 5, loop_tag::ETX1);
    #[cfg(feature = "nputx0")]
    let _ = c.ndbg.set_hart_loop(hal0, 5, loop_tag::IDLE);
    let _ = c.ndbg.set_hart_loop(hal0, 6, npu_mbox_sram::ndbg::ndbg_tag(b'O', b'P', b'R', b'6'));
    let _ = c.ndbg.set_hart_loop(hal0, 7, loop_tag::TUNL);
    c.ndbg.set_counter(hal0, NdbgCounter::SramAllocs, BUFFER_SRAM_ALLOC_COUNT);
    c.ndbg.set_counter(hal0, NdbgCounter::SramUsed, BUFFER_SRAM_USED_BYTES);

    c.mbox.init(hal0);
    c.wifi_init.set_tx_mode(BUILD_NPU_TX_MODE);
    // Bridge L4S is intentionally uninitialized until a real datapath consumer is wired;
    // do not write a fake "L4S1" magic/seed window into DRAM.

    // Safe AN7581 control-plane subsystems (do NOT call tdma.init_all on Eagle: no TDMA TX path).
    c.rt.w3.init(hal0);
    c.rt.emlsr.init(hal0);
    npu_eagle_wifi::set_emlsr_armed_count(0);
    let bridge_sram = sram_block_addr(129);
    if bridge_sram != 0 {
        let _ = c.rt.bridge.init_core0_timed(hal0, bridge_sram);
    }
    c.rt.tunnel_h5.publish_cap(hal0);
    c.rt.fasttab.init(hal0, hal0);
    c.rt.tlm.init(hal0, hal0);
    c.rt.operator.init(hal0, hal0);
    let _ = c.rt.dp_arena.poll_mib30(hal0);
    let _ = c.rt.hostadpt.try_init(hal0);
    // Sync default `MIB13` (`0x1EC0_C174`) on cold boot: magic=0xA5, epoch=1,
    // flags = EN(0x01) | STA_ECN(0x08) | CLASSIC_ECN(0x10) = 0x19 (no fake BRIDGE_L4S bit 1).
    if hal0.read32(regs::npu_mib(13)) == 0 {
        hal0.write32(regs::npu_mib(13), 0xA501_0019);
    }
    hal0.write32(regs::npu_mib(31), 0xCCCC_CCCC);
}

#[no_mangle]
pub extern "C" fn rust_npu_main() -> ! {
    fence_i();
    let boot_mode = unsafe { read_volatile(&raw const NPU_BOOT_DATA.build_mode) };
    core::hint::black_box(boot_mode);

    let (cluster, rt_ptr, sb_ptr, wifi_ptr) = unsafe {
        let c = cluster_uncached_ptr();
        (c, &raw mut (*c).rt, &raw mut (*c).sandbox, &raw mut (*c).wifi)
    };
    let hot = sram_hot::sram_hot_ptr();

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
                desc_zero_8w_ptr((&raw mut HART_BEATS) as *mut u32);
                desc_zero_8w_ptr((&raw mut HART_SAFE) as *mut u32);
                desc_zero_8w_ptr((&raw mut HART_WIFI_BUSY) as *mut u32);
                write_volatile(&raw mut WIFI_ACTIVE, 0);
                write_volatile(&raw mut CTRL_WFI_ENABLED, 0);
                write_volatile(
                    &raw mut CTRL_WFI_TIMER_KEEP,
                    npu_plic_timer::CTRL_TIMER_ENABLE_MASK_NO_AOT,
                );
                write_volatile(&raw mut HART6_AOT_ACTIVE, 0);
                // Zero the whole Wi-Fi Buffer SRAM (0x78000 B) before cluster init.
                zero_words_8w(
                    regs::NPU_BUFFER_SRAM_BASE as *mut u32,
                    (regs::NPU_BUFFER_SRAM_SIZE / 4) as usize,
                );
                fence_rw();
                init_cluster_in_place();
                sram_hot::init_sram_hot();
                init_hart0_subsystems(&mut *cluster, &hal0);
            }
            fence_rw();
            unsafe {
                write_volatile(&raw mut NPU_CTRL_READY, NPU_CTRL_READY_MAGIC);
            }
            fence_rw();
            run_hart0(cluster)
        }
        1 => {
            wait_ctrl_ready();
            run_hart1_erxd(hot)
        }
        2 => {
            wait_ctrl_ready();
            run_hart2_etxf(hot)
        }
        3 => {
            wait_ctrl_ready();
            run_hart3_ec3l(hot)
        }
        4 => {
            wait_ctrl_ready();
            run_hart4_erfl(hot)
        }
        5 => {
            wait_ctrl_ready();
            run_hart5_etxf1(hot)
        }
        6 => {
            wait_ctrl_ready();
            run_hart6_governance(rt_ptr, sb_ptr, wifi_ptr)
        }
        7 => {
            wait_ctrl_ready();
            run_hart7_tr471(rt_ptr)
        }
        _ => loop {
            fence_rw();
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    struct MockDmaMmio {
        regs: RefCell<BTreeMap<u32, u32>>,
        status_reads: Cell<u32>,
        status_mode: u8, // 0 = ready on 3rd read, 1 = always 0 (timeout), 2 = 0xFFFF_FFFF bus err
    }

    impl MockDmaMmio {
        fn new(status_mode: u8) -> Self {
            Self {
                regs: RefCell::new(BTreeMap::new()),
                status_reads: Cell::new(0),
                status_mode,
            }
        }
    }

    impl MmioOps for MockDmaMmio {
        fn read32(&self, addr: u32) -> u32 {
            if addr == regs::DMA_COPY_STATUS {
                let n = self.status_reads.get().wrapping_add(1);
                self.status_reads.set(n);
                return match self.status_mode {
                    0 => if n >= 3 { 1u32 << 2 } else { 0 },
                    1 => 0,
                    _ => 0xFFFF_FFFF,
                };
            }
            *self.regs.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.regs.borrow_mut().insert(addr, val);
        }
    }

    impl CacheOps for MockDmaMmio {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    #[test]
    fn mbox_queue_hal_decouples_mbox_idx_from_real_hart0_mutex_owner() {
        let hal0 = DynHartHal { hart_id: 0 };
        for q in 0..8u8 {
            let qhal = MboxQueueHal {
                base: &hal0,
                mbox_idx: q,
            };
            assert_eq!(qhal.hart_id(), q);
            let g_try = qhal.try_lock(10).unwrap();
            assert_eq!(g_try.owner_hart(), 0);
            drop(g_try);
            let g_lock = qhal.lock(12);
            assert_eq!(g_lock.owner_hart(), 0);
            drop(g_lock);
        }
    }

    #[test]
    fn pause_resume_does_not_reset_wifi_states_while_reinit_does() {
        // Cold boot / sub_id=6 reinit -> reset required
        assert!(should_reset_wifi_states(true, 1, 1, 1, 1));
        assert!(should_reset_wifi_states(false, 2, 1, 1, 1));
        // Pure pause/resume (WaitInodeStopAction(0) / sub_id=2 without sub_id=6) -> preserve states
        assert!(!should_reset_wifi_states(false, 1, 1, 1, 1));
        // TDMA ring index resync -> reset required
        assert!(should_reset_wifi_states(false, 1, 1, 2, 1));
    }

    #[test]
    fn tdma_tx_cursor_sync_preserves_pause_resume_and_refreshes_after_init_or_reset() {
        let mmio = MockDmaMmio::new(0);
        let mut ctx = WifiInitContext::new();
        let mut erxd = npu_eagle_wifi::ErxdState::new();
        let mut synced_gen = 0u32;

        // 1. Pure pause/resume (WaitInodeStopAction(0) / sub_id=2): no fresh init gen and
        //    no state reset -> live Hart 1 cursor must remain untouched even if the cached
        //    init snapshot is stale.
        erxd.tdma_tx_widx = 0x123;
        ctx.tdma_tx_init_idx = 0;
        ctx.tdma_tx_init_gen = 0;
        sync_erxd_tdma_tx_cursor(&mut ctx, &mut erxd, &mut synced_gen, false, &mmio);
        assert_eq!(erxd.tdma_tx_widx, 0x123);
        assert_eq!(synced_gen, 0);

        // 2. Real `init_tdma_tx_hw()` bumped the freshness generation -> publish snapshot.
        ctx.tdma_tx_init_idx = 0x355;
        ctx.tdma_tx_init_gen = 1;
        sync_erxd_tdma_tx_cursor(&mut ctx, &mut erxd, &mut synced_gen, false, &mmio);
        assert_eq!(erxd.tdma_tx_widx, 0x355);
        assert_eq!(synced_gen, 1);

        // 3. `reset_states` path without a fresh init (e.g. WaitDesc / WaitTxRingPcieAddr):
        //    Hart 1 state was reset to 0, so re-read hardware **producer** register
        //    `TDMA_TX_RING0_IDX (0x1FB5_0808)` (NOT consumer DIDX `0x080C`). After quiesce
        //    `tdma_tx_pending == 0` and producer CIDX equals software `tdma_tx_widx`.
        erxd.tdma_tx_widx = 0;
        mmio.write32(0x1FB5_0808, 0x222);
        mmio.write32(0x1FB5_080C, 0x111); // consumer differs from producer
        sync_erxd_tdma_tx_cursor(&mut ctx, &mut erxd, &mut synced_gen, true, &mmio);
        assert_eq!(erxd.tdma_tx_widx, 0x222);
        assert_eq!(ctx.tdma_tx_init_idx, 0x222);
        assert_eq!(synced_gen, ctx.tdma_tx_init_gen);

        // 4. A later pure resume must again preserve the live cursor.
        erxd.tdma_tx_widx = 0x444;
        sync_erxd_tdma_tx_cursor(&mut ctx, &mut erxd, &mut synced_gen, false, &mmio);
        assert_eq!(erxd.tdma_tx_widx, 0x444);

        // 5. Bus-fault sentinel `0xFFFF_FFFF` refreshes to 0 on a reset path.
        mmio.write32(0x1FB5_0808, 0xFFFF_FFFF);
        erxd.tdma_tx_widx = 0;
        sync_erxd_tdma_tx_cursor(&mut ctx, &mut erxd, &mut synced_gen, true, &mmio);
        assert_eq!(erxd.tdma_tx_widx, 0);
        assert_eq!(ctx.tdma_tx_init_idx, 0);
    }

    #[test]
    fn dma_copy_enforces_bounds_bus_error_and_poll_limit_timeout() {
        let ok_mmio = MockDmaMmio::new(0);
        assert!(!dma_copy_with_mmio(&ok_mmio, 8, 0x8404_0000, 0x8404_1000, 64));
        assert!(!dma_copy_with_mmio(&ok_mmio, 2, 0x8404_0000, 0x8404_1000, 0));
        assert!(!dma_copy_with_mmio(&ok_mmio, 2, 0, 0x8404_1000, 64));
        assert!(!dma_copy_with_mmio(&ok_mmio, 2, 0x8404_0000, 0, 64));
        assert!(dma_copy_with_mmio(&ok_mmio, 2, 0x8404_0000, 0x8404_1000, 64));
        assert_eq!(ok_mmio.status_reads.get(), 3);
        assert_eq!(
            ok_mmio.regs.borrow().get(&regs::DMA_COPY_STATUS).copied(),
            Some(1u32 << 2)
        );

        let timeout_mmio = MockDmaMmio::new(1);
        assert!(!dma_copy_with_mmio(&timeout_mmio, 2, 0x8404_0000, 0x8404_1000, 64));
        assert_eq!(timeout_mmio.status_reads.get(), regs::DMA_COPY_POLL_LIMIT);

        let bus_err_mmio = MockDmaMmio::new(2);
        assert!(!dma_copy_with_mmio(&bus_err_mmio, 2, 0x8404_0000, 0x8404_1000, 64));
        assert_eq!(bus_err_mmio.status_reads.get(), 1);
    }

    #[test]
    fn wifi_epoch_never_wraps_to_zero_and_roundtrips() {
        let mut ep = u32::MAX - 1;
        assert_eq!(bump_wifi_epoch(&mut ep), u32::MAX);
        assert_eq!(bump_wifi_epoch(&mut ep), 1);
        set_wifi_active_epoch(0);
        assert!(!wifi_is_active());
        assert_eq!(wifi_active_epoch(), 0);
        set_wifi_active_epoch(ep);
        assert!(wifi_is_active());
        assert_eq!(wifi_active_epoch(), 1);
        set_wifi_active(false);
        assert!(!wifi_is_active());
    }

    #[test]
    fn wait_wifi_harts_quiescent_reports_true_when_idle_and_tracks_hart5() {
        let hal0 = DynHartHal { hart_id: 0 };
        for h in 1..=5u8 {
            set_hart_wifi_busy(h, false);
        }
        assert_eq!(read_wifi_busy_mask(), 0);
        assert!(wait_wifi_harts_quiescent(&hal0));
        set_hart_wifi_busy(5, true);
        assert_eq!(read_wifi_busy_mask(), 1u8 << 4);
        set_hart_wifi_busy(5, false);
        assert_eq!(read_wifi_busy_mask(), 0);
    }

    #[test]
    fn quiesce_wifi_adapter_matches_stop_and_reinit_commands() {
        let empty = [0u32; 4];
        assert!(QuiesceWifiAdapter::<DynHartHal, fn(&DynHartHal)>::needs_quiesce(
            4, WlanSetCmd::WaitInodeTxrxRegAddr, &empty
        ));
        assert!(QuiesceWifiAdapter::<DynHartHal, fn(&DynHartHal)>::needs_quiesce(
            6, WlanSetCmd::WaitInodeTxrxRegAddr, &empty
        ));
        assert!(!QuiesceWifiAdapter::<DynHartHal, fn(&DynHartHal)>::needs_quiesce(
            2, WlanSetCmd::WaitInodeTxrxRegAddr, &empty
        ));
        assert!(!QuiesceWifiAdapter::<DynHartHal, fn(&DynHartHal)>::needs_quiesce(
            0, WlanSetCmd::WaitInodeStopAction, &[0, 0, 0, 0]
        ));
        assert!(QuiesceWifiAdapter::<DynHartHal, fn(&DynHartHal)>::needs_quiesce(
            0, WlanSetCmd::WaitInodeStopAction, &[0, 0, 1, 0]
        ));
    }

    #[test]
    fn tlm_uncached_seqlock_reads_consistent_snapshot_and_handles_odd_epoch() {
        use npu_supervisor::tlm;
        let mmio = MockDmaMmio::new(0);
        let base = 0x441A_B400;
        mmio.write32(base + tlm::TLM_CTL_OFF_AGG_EPOCH, 4);
        mmio.write32(base + tlm::TLM_CTL_OFF_RX_PKTS_LO, 10);
        mmio.write32(base + tlm::TLM_CTL_OFF_TX_PKTS_LO, 5);
        mmio.write32(base + tlm::TLM_CTL_OFF_RX_BYTES_LO, 1000);
        mmio.write32(base + tlm::TLM_CTL_OFF_TX_BYTES_LO, 500);
        assert_eq!(read_tlm_summary_uncached(&mmio, base), (15, 1500, 4));
        // Odd epoch -> writer in progress -> bounded retries return zero tuple
        mmio.write32(base + tlm::TLM_CTL_OFF_AGG_EPOCH, 5);
        assert_eq!(read_tlm_summary_uncached(&mmio, base), (0, 0, 0));
    }

    #[test]
    fn init_rt_w3_matches_constructor_fields() {
        let exp_w = npu_supervisor::w3::W3Supervisor::new(true);
        let mut act_w = unsafe {
            core::mem::MaybeUninit::<npu_supervisor::w3::W3Supervisor>::zeroed().assume_init()
        };
        act_w.flags = npu_supervisor::w3::W3_F_ENABLED
            | npu_supervisor::w3::W3_F_SELFHEAL
            | npu_supervisor::w3::W3_F_Q8_COALESCE_V2;
        act_w.abi_v2_q8_coalesce = true;
        act_w.harts = [npu_supervisor::w3::W3HartMonitor::INIT; 8];
        act_w.blackbox = npu_supervisor::w3::BlackboxSnapshot::EMPTY;
        assert_eq!(act_w.flags, exp_w.flags);
        assert_eq!(act_w.abi_v2_q8_coalesce, exp_w.abi_v2_q8_coalesce);
        assert_eq!(act_w.harts, exp_w.harts);
        assert_eq!(act_w.blackbox.trigger_reason, exp_w.blackbox.trigger_reason);
    }

    #[test]
    fn init_rt_tr471_matches_constructor_bytes() {
        let expected = npu_tunnel_acl::tr471::Tr471Engine::new();
        let size = core::mem::size_of::<npu_tunnel_acl::tr471::Tr471Engine>();
        unsafe {
            let mut actual = core::mem::MaybeUninit::<npu_tunnel_acl::tr471::Tr471Engine>::zeroed()
                .assume_init();
            let base = &mut actual as *mut _ as *mut u8;
            for &(off, val) in &TR471_NONZERO_WORDS {
                write_volatile(base.add(off) as *mut u32, val);
            }
            let exp_bytes = core::slice::from_raw_parts(&expected as *const _ as *const u8, size);
            let act_bytes = core::slice::from_raw_parts(&actual as *const _ as *const u8, size);
            assert_eq!(exp_bytes, act_bytes);
        }
    }

    #[test]
    fn init_rt_tunnel_matches_constructor_bytes() {
        let expected = npu_tunnel_acl::tunnel::TunnelEngine::new(FRAG_TIMEOUT_TICKS);
        let size = core::mem::size_of::<npu_tunnel_acl::tunnel::TunnelEngine>();
        unsafe {
            let mut actual = core::mem::MaybeUninit::<npu_tunnel_acl::tunnel::TunnelEngine>::zeroed()
                .assume_init();
            write_volatile(
                (&mut actual as *mut _ as *mut u8).add(FRAG_TIMEOUT_BYTE_OFF) as *mut u32,
                FRAG_TIMEOUT_TICKS,
            );
            let exp_bytes = core::slice::from_raw_parts(&expected as *const _ as *const u8, size);
            let act_bytes = core::slice::from_raw_parts(&actual as *const _ as *const u8, size);
            assert_eq!(exp_bytes, act_bytes);
        }
    }

    #[test]
    fn idle_backoff_is_bounded_and_dp_arena_resident_slots_sync() {
        use npu_supervisor::dp_arena::{DpArena, DpArenaErr, DpArenaSlot};

        // Verify shift-only exponential idle backoff clamps cleanly.
        assert_eq!(idle_backoff_step(8_000, 64_000), 16_000);
        assert_eq!(idle_backoff_step(32_000, 64_000), 64_000);
        assert_eq!(idle_backoff_step(64_000, 64_000), 64_000);
        assert_eq!(idle_backoff_step(0xC000_0000, 128_000), 128_000);

        // Cold boot: consumer_wired=true, v2_enabled=false, s4_experimental_enabled=false.
        let mmio = MockDmaMmio::new(0);
        let mut arena = DpArena::new(false);
        assert!(arena.consumer_wired);
        assert!(!arena.v2_enabled);
        assert!(!arena.s4_experimental_enabled);
        sync_dp_arena_resident_slots(&mut arena);
        assert_eq!(arena.active_slot_bytes(), 0);
        assert_eq!(arena.reserve(1, 6, 64), Err(DpArenaErr::AbiV2Disabled));

        // Valid MIB30 (0x5632_0003 = DP_ARENA_EN | Q8_COALESCE_EN) mounts S0+S1=512 KiB.
        mmio.write32(regs::NPU_MIB_V2_EXT, 0x5632_0003);
        assert!(arena.poll_mib30(&mmio));
        assert!(arena.v2_enabled);
        assert!(arena.q8_coalesce_negotiated);
        sync_dp_arena_resident_slots(&mut arena);
        assert_eq!(arena.active_slot_bytes(), 512 * 1024);
        assert!(arena.slot_active(DpArenaSlot::S0));
        assert!(arena.slot_active(DpArenaSlot::S1));
        assert!(!arena.slot_active(DpArenaSlot::S2));
        assert!(!arena.slot_active(DpArenaSlot::S3));
        assert!(!arena.slot_active(DpArenaSlot::S4));
        assert!(!arena.slot_active(DpArenaSlot::S5));
        assert!(!arena.s4_experimental_enabled);

        // Idempotent on repeated sync ticks.
        sync_dp_arena_resident_slots(&mut arena);
        assert_eq!(arena.active_slot_bytes(), 512 * 1024);

        // Clearing MIB30 revokes v2 and drops all resident slots back to 0 B.
        mmio.write32(regs::NPU_MIB_V2_EXT, 0);
        assert!(!arena.poll_mib30(&mmio));
        sync_dp_arena_resident_slots(&mut arena);
        assert!(!arena.v2_enabled);
        assert_eq!(arena.active_slot_bytes(), 0);

        // Malformed MIB30 increments mib30_rejects and stays fail-closed at 0 B.
        mmio.write32(regs::NPU_MIB_V2_EXT, 0xDEAD_BEEF);
        assert!(!arena.poll_mib30(&mmio));
        assert_eq!(arena.mib30_rejects, 1);
        sync_dp_arena_resident_slots(&mut arena);
        assert_eq!(arena.active_slot_bytes(), 0);
    }

    #[test]
    fn dynamic_pll_clock_detection_guardrails_and_derived_cadences() {
        // Out-of-range clock values fall back safely to 800 MHz (zero divide/hang risk).
        assert_eq!(sanitize_cpu_clk_mhz(0), 800);
        assert_eq!(sanitize_cpu_clk_mhz(74), 800);
        assert_eq!(sanitize_cpu_clk_mhz(75), 75);
        assert_eq!(sanitize_cpu_clk_mhz(600), 600);
        assert_eq!(sanitize_cpu_clk_mhz(800), 800);
        assert_eq!(sanitize_cpu_clk_mhz(1_000), 1_000);
        assert_eq!(sanitize_cpu_clk_mhz(1_001), 800);
        assert_eq!(sanitize_cpu_clk_mhz(u32::MAX), 800);

        // Derived 50 ms telemetry & 1 s frag timeout match exact 800 MHz values & scale dynamically.
        assert_eq!(telemetry_period_cycles(800), 40_000_000);
        assert_eq!(telemetry_period_cycles(600), 30_000_000);
        assert_eq!(telemetry_period_cycles(75), 3_750_000);
        assert_eq!(telemetry_period_cycles(0), 40_000_000);
        assert_eq!(frag_timeout_cycles(800), 800_000_000);
        assert_eq!(frag_timeout_cycles(750), 750_000_000);
        assert_eq!(frag_timeout_cycles(0), 800_000_000);

        // Live PLL_CFG_REG (0x1FA2_01FC) decoding via An7581Timer::cpu_clock_mhz.
        let mmio = MockDmaMmio::new(0);
        mmio.write32(npu_plic_timer::PLL_CFG_REG, 0x000);
        assert_eq!(detect_boot_cpu_clk_mhz(&mmio), 800);
        mmio.write32(npu_plic_timer::PLL_CFG_REG, 0x100);
        assert_eq!(detect_boot_cpu_clk_mhz(&mmio), 750);
        mmio.write32(npu_plic_timer::PLL_CFG_REG, 0x200);
        assert_eq!(detect_boot_cpu_clk_mhz(&mmio), 720);
        mmio.write32(npu_plic_timer::PLL_CFG_REG, 0x300);
        assert_eq!(detect_boot_cpu_clk_mhz(&mmio), 600);
        mmio.write32(npu_plic_timer::PLL_CFG_REG, 0x001);
        assert_eq!(detect_boot_cpu_clk_mhz(&mmio), 400);
        mmio.write32(npu_plic_timer::PLL_CFG_REG, 0x307);
        assert_eq!(detect_boot_cpu_clk_mhz(&mmio), 75);
    }

    #[test]
    fn ctrl_wfi_fail_open_gating_aot_exclusion_and_ack_fence_complete_integration() {
        use npu_plic_timer::{
            An7581Plic, An7581Timer, CTRL_TIMER_ENABLE_MASK_NO_AOT, NPU_TIMER0_BASE,
            NPU_TIMER_CTRL_KEEP, PLIC_CLAIM_REG,
        };

        // 1. Cold-boot default in .bss is Fail-Open (disabled)
        let (enabled, aot_active, _) = ctrl_wfi_state();
        assert!(!enabled);
        assert!(!aot_active);
        assert!(!ctrl_hart_should_wfi(false, 0, false, 64_000, 64_000));
        assert!(!ctrl_hart_should_wfi(false, 6, false, 128_000, 128_000));
        assert!(!ctrl_hart_should_wfi(false, 7, false, 128_000, 128_000));

        // 2. Enabled + max idle backoff + !aot_active -> allowed for Harts 0, 6, 7 only
        assert!(ctrl_hart_should_wfi(true, 0, false, 64_000, 64_000));
        assert!(ctrl_hart_should_wfi(true, 6, false, 128_000, 128_000));
        assert!(ctrl_hart_should_wfi(true, 7, false, 128_000, 128_000));
        // Below max idle backoff -> stays on fast delay_cycles
        assert!(!ctrl_hart_should_wfi(true, 0, false, 8_000, 64_000));
        assert!(!ctrl_hart_should_wfi(true, 6, false, 16_000, 128_000));

        // 3. Hart 6 AOT active -> strictly refuses WFI across control harts (S305-F05)
        assert!(!ctrl_hart_should_wfi(true, 6, true, 128_000, 128_000));
        assert!(!ctrl_hart_should_wfi(true, 0, true, 64_000, 64_000));
        assert!(!ctrl_hart_should_wfi(true, 7, true, 128_000, 128_000));

        // 4. Data-plane Harts 1..=5 never enter control WFI
        for h in 1..=5u8 {
            assert!(!ctrl_hart_should_wfi(true, h, false, 128_000, 128_000));
        }

        // 5. Integration path: ctrl_hart_wfi_cycle + boot::cpu_wfi_meie_masked orders
        //    ack_irq_stateless -> fence_rw -> plic.complete
        struct SeqHal {
            claim_next: Cell<u32>,
            log: RefCell<std::vec::Vec<(u8, u32, u32)>>,
        }
        impl MmioOps for SeqHal {
            fn read32(&self, addr: u32) -> u32 {
                if addr == PLIC_CLAIM_REG {
                    let v = self.claim_next.get();
                    self.claim_next.set(0);
                    v
                } else {
                    0
                }
            }
            fn write32(&self, addr: u32, val: u32) {
                self.log.borrow_mut().push((1, addr, val));
            }
        }
        impl CacheOps for SeqHal {
            fn fence_rw(&self) {
                self.log.borrow_mut().push((2, 0, 0));
            }
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        }

        let seq = SeqHal {
            claim_next: Cell::new(22), // HW claim 22 -> SW IRQ 21 (Timer 3 for Hart 6 idle)
            log: RefCell::new(std::vec::Vec::new()),
        };
        let plic = An7581Plic::new();
        let timer = An7581Timer::new();
        let got = npu_plic_timer::ctrl_hart_wfi_cycle(
            &plic,
            &timer,
            &seq,
            6,
            false,
            CTRL_TIMER_ENABLE_MASK_NO_AOT,
            boot::cpu_wfi_meie_masked,
            || false,
        );
        assert_eq!(got, Some(21));
        assert_eq!(
            seq.log.borrow().as_slice(),
            &[
                (2, 0, 0),
                (
                    1,
                    NPU_TIMER0_BASE,
                    (CTRL_TIMER_ENABLE_MASK_NO_AOT & NPU_TIMER_CTRL_KEEP) | (1u32 << 21)
                ),
                (2, 0, 0),
                (1, PLIC_CLAIM_REG, 22),
            ]
        );
    }

    #[test]
    fn w3_t06_stage1_sram_hot_layout_mbq8_and_hart3_src95_integration() {
        use core::mem::{offset_of, size_of};
        use npu_plic_timer::{
            An7581Plic, Hart3PlicSrc95Gate, Hart3Src95Decision, Mbq8HeartbeatMonitor,
            Mbq8LivenessState, HART3_SRC95_DEFAULT_ENABLED, IDEA_EDGE_24_MICRO_ORCH_DEFAULT,
            PLIC_CLAIM_REG,
        };

        // 1. .sram_hot layout & CANON-071 headroom (100% safe, zero new unsafe)
        let total = size_of::<sram_hot::HotDatapathSram>();
        assert!(total <= sram_hot::SRAM_HOT_BUDGET_BYTES);
        assert_eq!(total as u32, sram_hot::SRAM_HOT_LAYOUT_META[0]);
        assert_eq!(
            (sram_hot::DATA_SRAM_GLOBALS_LIMIT - sram_hot::DATA_SRAM_HOT_MIN_BASE) >=
                total + sram_hot::DATA_SRAM_LOW_FREE_HEADROOM_MIN,
            true
        );
        assert_eq!(offset_of!(sram_hot::SharedHotRo, rro_addr_elem_bases) & 63, 0);
        assert_eq!(offset_of!(sram_hot::SharedHotRo, emlsr_hot_idx) & 63, 0);
        assert_eq!(offset_of!(sram_hot::SharedHotRo, fasttab_hash_heads) & 63, 0);
        assert_eq!(offset_of!(sram_hot::SharedHotRo, hot_counters) & 63, 0);

        // 2. Hart 3 src=95 cold helpers + gate integration
        struct Src95Hal {
            buf_cnt: Cell<u32>,
            claim_val: Cell<u32>,
        }
        impl MmioOps for Src95Hal {
            fn read32(&self, addr: u32) -> u32 {
                if addr == regs::PPE_WIFI_BUF_CNT {
                    self.buf_cnt.get()
                } else if addr == PLIC_CLAIM_REG {
                    let v = self.claim_val.get();
                    self.claim_val.set(0);
                    v
                } else {
                    0
                }
            }
            fn write32(&self, _addr: u32, _val: u32) {}
        }
        impl CacheOps for Src95Hal {
            fn fence_rw(&self) {}
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        }

        let hal = Src95Hal {
            buf_cnt: Cell::new(0),
            claim_val: Cell::new(96), // HW 96 -> SW src=95
        };
        let plic = An7581Plic::new();
        let gate = Hart3PlicSrc95Gate::new();
        let mut ec3l = npu_eagle_wifi::Ec3lState::new();
        assert!(!HART3_SRC95_DEFAULT_ENABLED);
        assert_eq!(npu_eagle_wifi::Ec3lState::ppe_wifi_buf_pending(&hal), 0);
        let dec = gate.step_src95_wait_or_poll(&plic, &hal, true, 0, boot::cpu_wfi_meie_masked);
        assert_eq!(dec, Hart3Src95Decision::WokeOnSrc95);
        ec3l.record_src95_outcome(dec == Hart3Src95Decision::WokeOnSrc95);
        assert_eq!(ec3l.stats.src95_wakeups, 1);
        assert_eq!(ec3l.stats.src95_spurious, 0);

        // 3. MBQ8 heartbeat monitor & IDEA-EDGE-24 lock
        let mut mon = Mbq8HeartbeatMonitor::new(DEFAULT_CPU_CLK_MHZ, 0);
        assert_eq!(mon.poll_heartbeat(1_000, false), Mbq8LivenessState::Healthy);
        assert_eq!(
            mon.poll_heartbeat(2_400_000_001, false),
            Mbq8LivenessState::L3CheckEscalated
        );
        assert_eq!(mon.poll_heartbeat(2_400_000_010, true), Mbq8LivenessState::Healthy);
        assert!(!IDEA_EDGE_24_MICRO_ORCH_DEFAULT);
        assert!(!npu_plic_timer::micro_orchestrator_allowed(true, true));
    }
}
