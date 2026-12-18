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

/// Self-contained L4S uncached DRAM window contract (matches `npu-qos-aqm::l4s`).
/// `npu-qos-aqm` is not yet in `crates/npu-firmware/Cargo.toml`; swap to
/// `npu_qos_aqm::L4sEngine` once Cargo.toml is updated during cross-agent merge.
const L4S_STATE_BASE: u32 = 0x441A_C800;
const L4S_STATE_SIZE: u32 = 0x0200;
const L4S_PORT_STATE_SIZE: u32 = 0x00E0;
const L4S_STATE_MAGIC: u32 = 0x4C34_5331; // "L4S1"
#[cfg(test)]
const L4S_OFF_PKTS: u32 = 0x04;
#[cfg(test)]
const L4S_OFF_QLEN: u32 = 0x18;
const L4S_OFF_RNG: u32 = 0x24;
const CTRL_BEAT_DIV_MASK: u32 = 63; // NdbgWindow::beat once every 64 iterations (well under W3 WDT)
const L4S_SEED0: u32 = 0x9E37_79B9;
const L4S_SEED1: u32 = 0x85EB_CA6B;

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
/// Per-hart Wi-Fi active-poll busy flags (`1..=4` written by owning hart, read by Hart 0).
static mut HART_WIFI_BUSY: [u32; 8] = [0; 8];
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
            if etxf_cfg.txd_space[0] == 0 || etxf_cfg.tx_ring_desc_base[0] == 0 {
                return 0;
            }
            let start = (*tdma_rr & 1) as u8;
            *tdma_rr = tdma_rr.wrapping_add(1);
            let mut total = 0u32;
            let mut n = 0u8;
            while n < 2 {
                let ring = (start + n) & 1;
                total = total.wrapping_add(etxf.poll_batch(hal, etxf_cfg, ring, budget));
                n += 1;
            }
            npu_eagle_wifi::mirror_live_tx_cidx(etxf.tx_cidx);
            total
        }
    }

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
        txdone.wrapping_add(Self::cold_hart3_host_queues(ec3l, ec3l_cfg, budget, hal))
    }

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
        total.wrapping_add(Self::cold_hart4_pg_rings(erfl, erfl_cfg, budget, hal))
    }
}

impl Neon4WifiHooks for HotEagleWifiHooks {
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
    wifi_epoch: u32,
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
            wifi_epoch: 0,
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
    dst.write(npu_supervisor::dp_arena::DpArena::new(true));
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
    (0x924, 0x8410_0000),// cfg.tmpl_addr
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
    w3.flags = npu_supervisor::w3::W3_F_ENABLED
        | npu_supervisor::w3::W3_F_SELFHEAL
        | npu_supervisor::w3::W3_F_Q8_COALESCE_V2;
    w3.abi_v2_q8_coalesce = true;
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
    while h <= 4 {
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

/// Returns `true` iff all Wi-Fi datapath harts (1..=4) reached quiescent state before timeout.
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

struct QuiesceWifiAdapter<'a, H: MmioOps + CacheOps + CycleCounter> {
    inner: WifiInitMboxAdapter<'a, H>,
    hal: &'a DynHartHal,
    quiesce_timed_out: bool,
    timed_out_mask: u8,
}

impl<'a, H: MmioOps + CacheOps + CycleCounter> QuiesceWifiAdapter<'a, H> {
    #[inline(always)]
    fn new(ctx: &'a mut WifiInitContext, hal: &'a DynHartHal, hal_inner: &'a H) -> Self {
        Self {
            inner: WifiInitMboxAdapter::new(ctx, hal_inner),
            hal,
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

impl<H: MmioOps + CacheOps + CycleCounter> WifiMboxHandler for QuiesceWifiAdapter<'_, H> {
    fn on_set(&mut self, ifindex: u8, cmd: WlanSetCmd, words: &mut [u32]) -> Result<u16, MboxError> {
        if Self::needs_quiesce(ifindex, cmd, words) {
            // Synchronously stop Hart 1–4 datapath loops before waiting for quiescence.
            npu_eagle_wifi::set_wifi_stopping(true);
            set_wifi_active(false);
            if !wait_wifi_harts_quiescent(self.hal) {
                self.quiesce_timed_out = true;
                self.timed_out_mask = read_wifi_busy_mask();
                // Return error before mbox_isr writes DONE_BIT so pools/states are not cleared
                // while Wi-Fi datapath harts (1..=4) are still executing.
                return Err(MboxError::NotInitialized);
            }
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

#[inline(never)]
fn l4s_init_window<H: MmioOps + CacheOps>(hal: &H, base: u32) {
    // Initialize `L4S_STATE_BASE` window magic/RNG seeds only; real bridge L4S marking is not
    // yet wired into the datapath and `MIB13` `BRIDGE_L4S` (bit 1) stays cleared by default.
    let p1 = base + L4S_PORT_STATE_SIZE;
    if hal.read32(base) == L4S_STATE_MAGIC && hal.read32(p1) == L4S_STATE_MAGIC {
        return;
    }
    let mut off = 0u32;
    while off < L4S_STATE_SIZE {
        hal.write32(base + off, 0);
        off += 4;
    }
    hal.write32(base, L4S_STATE_MAGIC);
    hal.write32(base + L4S_OFF_RNG, L4S_SEED0);
    hal.write32(p1, L4S_STATE_MAGIC);
    hal.write32(p1 + L4S_OFF_RNG, L4S_SEED1);
    hal.fence_rw();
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
                    let mut wifi_adapter =
                        QuiesceWifiAdapter::new(&mut (*cluster).wifi_init, hal, hal);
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
                            let rro_words = (*cluster)
                                .wifi
                                .rro_addr_elem_bases
                                .len()
                                .min((*cluster).wifi_init.rro_addr_elem_bases.len());
                            copy_words_8w(
                                (*cluster).wifi.rro_addr_elem_bases.as_mut_ptr(),
                                (*cluster).wifi_init.rro_addr_elem_bases.as_ptr(),
                                rro_words,
                            );
                            if (*cluster).wifi_init.rro_session_tbl_base != 0 {
                                (*cluster).wifi.inner.erxd_cfg.session_tbl_base =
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
                npu_eagle_wifi::set_wifi_stopping(true);
                set_wifi_active(false);
                if !wait_wifi_harts_quiescent(hal) {
                    (*cluster).wifi.active = false;
                    record_quiesce_timeout(cluster, hal, read_wifi_busy_mask());
                } else if let Some(cfgs) = (*cluster).wifi_init.build_all_hart_configs() {
                    (*cluster).wifi.inner.erxd_cfg = cfgs.erxd;
                    (*cluster).wifi.inner.etxf_cfg = cfgs.etxf;
                    (*cluster).wifi.inner.etxf_cfg.mode = BUILD_NPU_TX_MODE;
                    (*cluster).wifi.inner.ec3l_cfg = cfgs.ec3l;
                    (*cluster).wifi.inner.erfl_cfg = cfgs.erfl;
                    let rro_words = (*cluster)
                        .wifi
                        .rro_addr_elem_bases
                        .len()
                        .min((*cluster).wifi_init.rro_addr_elem_bases.len());
                    copy_words_8w(
                        (*cluster).wifi.rro_addr_elem_bases.as_mut_ptr(),
                        (*cluster).wifi_init.rro_addr_elem_bases.as_ptr(),
                        rro_words,
                    );
                    (*cluster).wifi_rro_tbl_gen = (*cluster).wifi_init.rro_tbl_gen;
                    if should_reset_wifi_states(
                        (*cluster).wifi_needs_reset,
                        (*cluster).wifi_init.reinit_gen,
                        (*cluster).wifi_reinit_gen,
                        (*cluster).wifi_init.tdma_rx_gen,
                        (*cluster).wifi_tdma_gen,
                    ) {
                        let saved_tdma_idx = (*cluster).wifi.inner.etxf.tdma_idx;
                        (*cluster).wifi.inner.reset_states(0xA5A5_1710);
                        if (*cluster).wifi_init.tdma_rx_gen != (*cluster).wifi_tdma_gen {
                            (*cluster).wifi.inner.etxf.tdma_idx =
                                (*cluster).wifi_init.tdma_rx_init_idx;
                            (*cluster).wifi_tdma_gen = (*cluster).wifi_init.tdma_rx_gen;
                        } else {
                            (*cluster).wifi.inner.etxf.tdma_idx = saved_tdma_idx;
                        }
                        (*cluster).wifi_reinit_gen = (*cluster).wifi_init.reinit_gen;
                        (*cluster).wifi_needs_reset = false;
                    }
                    // M1 Core: wire `TDMA_TX_RING0` (`type 132` Buffer SRAM) and `force_to_cpu`
                    // into Hart 1 `ErxdState` (applied after any `reset_states` so it is preserved).
                    (*cluster)
                        .wifi
                        .inner
                        .erxd
                        .set_tdma_tx_ring_base((*cluster).wifi_init.sram.tdma_tx_ring_base);
                    (*cluster)
                        .wifi
                        .inner
                        .erxd
                        .set_force_to_cpu((*cluster).wifi_init.force_to_cpu != 0);
                    fence_rw();
                    (*cluster).wifi.active = true;
                    (*cluster).wifi_cfg_gen = (*cluster).wifi_init.cfg_gen;
                    let ep = bump_wifi_epoch(&mut (*cluster).wifi_epoch);
                    npu_eagle_wifi::set_wifi_stopping(false);
                    set_wifi_active_epoch(ep);
                }
            }
            // Sync runtime `WlanSetCmd::WaitIsForceToCpu` lock-free on every mailbox dispatch
            // (it mutates `wifi_init.force_to_cpu` without bumping `cfg_gen`).
            npu_eagle_wifi::set_wifi_force_to_cpu((*cluster).wifi_init.force_to_cpu != 0);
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

/// Publish live X-ray datapath telemetry to `TLM_CTL` (`0x441AB400`) on Hart 0's cold
/// 50 ms tick. Reads disjoint `u32` statistics via volatile/raw access (uncached cluster
/// alias) and writes an odd/even `agg_epoch` seqlock snapshot matching Linux
/// `struct airoha_npu_tlm_agg` byte offsets.
///
/// Diagnostic mapping:
/// `rro_drop[0..23]` = host_in_drained, host_tx_sent, tx_ring_full, live_tx_cidx[0],
/// live_tx_cidx[1], etxf_kicks, txdone_reports, host_sw_tokens, txdone_host_forwarded,
/// txdone_fwd_drops, out_txq_drained, out_mseg_drained, host_out_full,
/// dma_addr_rejects, dma_copy_timeouts, bus_faults, ind_cmds, rxds_processed,
/// pg_owner_timeouts, rro_budget_breaks, rx_refilled, pg_refilled,
/// host_in_non_sw_frames, `(in_ring_size[0] << 16) | (in_ring_size[1] & 0xFFFF)`;
/// `wm[0..7]` = in_ring_base[0], in_ring_base[1], out_ring_base[0], out_ring_base[1],
/// txd_space[0], txdone_desc_base, last_host_in_pkt_phys, last_rejected_addr.
#[inline(never)]
unsafe fn publish_eagle_telemetry(
    wifi: *mut HotEagleWifiHooks,
    tlm: &mut npu_supervisor::tlm::TlmRing,
    hal: &DynHartHal,
    heartbeat: u32,
) {
    let erxd = read_volatile(core::ptr::addr_of!((*wifi).inner.erxd.stats));
    let etxf = read_volatile(core::ptr::addr_of!((*wifi).inner.etxf.stats));
    let ec3l = read_volatile(core::ptr::addr_of!((*wifi).inner.ec3l.stats));
    let erfl = read_volatile(core::ptr::addr_of!((*wifi).inner.erfl.stats));
    let live = npu_eagle_wifi::live_tx_cidx();
    let in0 = read_volatile(core::ptr::addr_of!(
        (*wifi).inner.ec3l.in_ring_size[0]
    ));
    let in1 = read_volatile(core::ptr::addr_of!(
        (*wifi).inner.ec3l.in_ring_size[1]
    ));
    let in_base0 = read_volatile(core::ptr::addr_of!(
        (*wifi).inner.ec3l.in_ring_base[0]
    ));
    let in_base1 = read_volatile(core::ptr::addr_of!(
        (*wifi).inner.ec3l.in_ring_base[1]
    ));
    let out_base0 = read_volatile(core::ptr::addr_of!(
        (*wifi).inner.ec3l.out_ring_base[0]
    ));
    let out_base1 = read_volatile(core::ptr::addr_of!(
        (*wifi).inner.ec3l.out_ring_base[1]
    ));
    let txd_space0 = read_volatile(core::ptr::addr_of!(
        (*wifi).inner.etxf_cfg.txd_space[0]
    ));
    let txdone_desc_base = read_volatile(core::ptr::addr_of!(
        (*wifi).inner.ec3l_cfg.txdone_desc_base
    ));

    let diag = [
        ec3l.host_in_drained,
        etxf.host_tx_sent,
        etxf.tx_ring_full,
        live[0],
        live[1],
        etxf.kicks,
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
        ec3l.host_in_non_sw_frames,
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
    let tx_pkts = etxf.tdma_tx_sent.wrapping_add(etxf.host_tx_sent) as u64;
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
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(0, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = unsafe { (*cluster).ndbg.beat(&hal, 0) };
        }
        let had_mail = service_hart0_mbox_and_ndbg(cluster, &hal);

        if had_mail {
            mail_streak = mail_streak.wrapping_add(1);
            idle_delay = HART0_IDLE_BASE;
        } else {
            mail_streak = 0;
        }

        // Prevent continuous mailbox bursts from starving W3 supervision.
        if !had_mail || mail_streak >= MAX_MBOX_STREAK_BEFORE_W3 {
            mail_streak = 0;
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
                let _ = (*cluster).rt.w3.sync_mib30_v2(&hal);
                let tlm_summary = read_tlm_summary_uncached(&hal, TLM_CTL_UNCACHED_BASE);
                let ticked = (*cluster)
                    .rt
                    .w3
                    .hart0_poll_with_tlm(&hal, &beats, &safe, tlm_summary);
                if ticked {
                    (*cluster).rt.emlsr.scan_tick(&hal, &mut (*cluster).rt.w3);
                }
                ticked
            };
            record_local_beat(0, beat, true);
            if !had_mail {
                if ticked {
                    idle_delay = HART0_IDLE_BASE;
                }
                delay_cycles(&hal, idle_delay);
                idle_delay = idle_backoff_step(idle_delay, HART0_IDLE_MAX);
            }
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
    let mut seen_epoch = 0u32;
    let mut cached_erxd: Option<(npu_eagle_wifi::ErxdConfig, u32)> = None;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(1, beat, false);
        let _ = ndbg.beat(&hal, 1);
        if !wifi_is_active() {
            cached_erxd = None;
            seen_epoch = 0;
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
        if epoch != seen_epoch {
            seen_epoch = epoch;
            cached_erxd = None;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            let (cfg, budget) = cached_erxd.get_or_insert_with(|| {
                ((*wifi).inner.erxd_cfg, (*wifi).inner.erxd_budget)
            });
            HotEagleWifiHooks::poll_hart1_erxd_disjoint(
                &mut (*wifi).inner.erxd,
                cfg,
                &(*wifi).rro_addr_elem_bases,
                &(*wifi).inner.erfl_cfg.msdu_pg_pool,
                &(*wifi).inner.erfl_cfg.rx_bufid_pool,
                *budget,
                &hal,
            )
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
        }
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 {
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
    let mut seen_epoch = 0u32;
    let mut cached_etxf: Option<(npu_eagle_wifi::EtxfConfig, u32)> = None;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(2, beat, false);
        let _ = ndbg.beat(&hal, 2);
        if !wifi_is_active() {
            cached_etxf = None;
            seen_epoch = 0;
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
        if epoch != seen_epoch {
            seen_epoch = epoch;
            cached_etxf = None;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            let (cfg, budget) = cached_etxf.get_or_insert_with(|| {
                ((*wifi).inner.etxf_cfg, (*wifi).inner.etxf_budget)
            });
            HotEagleWifiHooks::poll_hart2_etxf_disjoint(
                &mut (*wifi).inner.etxf,
                cfg,
                &mut tdma_rr,
                *budget,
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
        }
        acc_iters = acc_iters.wrapping_add(1);
        if acc_iters >= 64 {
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
    let mut seen_epoch = 0u32;
    let mut cached_ec3l: Option<(npu_eagle_wifi::Ec3lConfig, u32)> = None;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(3, beat, false);
        let _ = ndbg.beat(&hal, 3);
        if !wifi_is_active() {
            seen_epoch = 0;
            cached_ec3l = None;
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
            cached_ec3l = None;
        }
        let (p0, work) = unsafe {
            if epoch_changed
                || ((*wifi).inner.ec3l.hostadpt_needs_init() && (beat & 0xFF) == 0)
            {
                (*wifi).inner.ec3l.try_init_hostadpt(&hal);
            }
            let p0 = hal.mcycle();
            let (cfg, budget) = cached_ec3l.get_or_insert_with(|| {
                ((*wifi).inner.ec3l_cfg, (*wifi).inner.ec3l_budget)
            });
            let work = HotEagleWifiHooks::poll_hart3_ec3l_disjoint(
                &mut (*wifi).inner.ec3l,
                cfg,
                *budget,
                &hal,
            );
            (p0, work)
        };
        set_hart_wifi_busy(3, false);
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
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
    let mut seen_epoch = 0u32;
    let mut cached_erfl: Option<(npu_eagle_wifi::ErflConfig, u32)> = None;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(4, beat, false);
        let _ = ndbg.beat(&hal, 4);
        if !wifi_is_active() {
            cached_erfl = None;
            seen_epoch = 0;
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
        if epoch != seen_epoch {
            seen_epoch = epoch;
            cached_erfl = None;
        }
        let p0 = hal.mcycle();
        let work = unsafe {
            let (cfg, budget) = cached_erfl.get_or_insert_with(|| {
                ((*wifi).inner.erfl_cfg, (*wifi).inner.erfl_budget)
            });
            HotEagleWifiHooks::poll_hart4_erfl_disjoint(
                &mut (*wifi).inner.erfl,
                cfg,
                *budget,
                &hal,
            )
        };
        set_hart_wifi_busy(4, false);
        let p1 = hal.mcycle();
        acc_busy = acc_busy.wrapping_add(p1.wrapping_sub(p0));
        acc_total = acc_total.wrapping_add(p1.wrapping_sub(last_cyc));
        last_cyc = p1;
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
            delay_cycles(&hal, 16_000);
        }
    }
}

#[inline(never)]
fn run_hart5_tunnel_acl(rt: *mut NpuRuntime) -> ! {
    const HART5_IDLE_BASE: u32 = 16_000;
    const HART5_IDLE_MAX: u32 = 128_000;
    let hal = DynHartHal { hart_id: 5 };
    l4s_init_window(&hal, L4S_STATE_BASE);
    let mut beat = 0u32;
    let mut idle_delay = HART5_IDLE_BASE;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(5, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = NdbgWindow::new().beat(&hal, 5);
        }
        let had_event = unsafe {
            let tun_ev = (*rt).tunnel_h5.poll_mib_cmd_clanker_v1(
                &hal,
                5,
                npu_tunnel_acl::tunnel::TUN_CLANKER_FEAT_ALL,
            );
            let ft_ev = (*rt).fasttab.poll_mib(&hal, &hal);
            let frag_ev = (*rt).tunnel_h5.frag.sweep_timeouts(hal.mcycle());
            tun_ev || ft_ev.is_some() || frag_ev != 0
        };
        record_local_beat(5, beat, true);
        if had_event {
            idle_delay = HART5_IDLE_BASE;
        }
        delay_cycles(&hal, idle_delay);
        if !had_event {
            idle_delay = idle_backoff_step(idle_delay, HART5_IDLE_MAX);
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
    let mut telemetry_heartbeat = 0u32;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(6, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = ndbg.beat(&hal, 6);
        }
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
            if now.wrapping_sub(last_telemetry_cycle) >= 50_000_000 {
                had_event = true;
                last_telemetry_cycle = now;
                telemetry_heartbeat = telemetry_heartbeat.wrapping_add(1);
                publish_eagle_telemetry(wifi, &mut (*rt).tlm, &hal, telemetry_heartbeat);
            }
            (*rt).operator.is_bypass()
        };
        record_local_beat(6, beat, !is_bypass);
        if had_event {
            idle_delay = HART6_IDLE_BASE;
        }
        delay_cycles(&hal, idle_delay);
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
    unsafe {
        let _ = (*rt).tr471.init_page(&hal);
    }
    let mut beat = 0u32;
    let mut idle_delay = HART7_IDLE_BASE;
    loop {
        beat = beat.wrapping_add(1);
        record_local_beat(7, beat, false);
        if (beat & CTRL_BEAT_DIV_MASK) == 1 {
            let _ = NdbgWindow::new().beat(&hal, 7);
        }
        let had_event = unsafe {
            let tun_ev = (*rt).tunnel_h7.poll_mib_cmd_clanker_v1(
                &hal,
                7,
                npu_tunnel_acl::tunnel::TUN_CLANKER_FEAT_ALL,
            );
            let tr_ev = (*rt).tr471.poll_bridge_egress(&hal);
            let frag_ev = (*rt).tunnel_h7.frag.sweep_timeouts(hal.mcycle());
            tun_ev || tr_ev != 0 || frag_ev != 0
        };
        record_local_beat(7, beat, true);
        if had_event {
            idle_delay = HART7_IDLE_BASE;
        }
        delay_cycles(&hal, idle_delay);
        if !had_event {
            idle_delay = idle_backoff_step(idle_delay, HART7_IDLE_MAX);
        }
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
    c.rt.emlsr.init(hal0);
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
                // Zero the whole Wi-Fi Buffer SRAM (0x78000 B) before cluster init.
                zero_words_8w(
                    regs::NPU_BUFFER_SRAM_BASE as *mut u32,
                    (regs::NPU_BUFFER_SRAM_SIZE / 4) as usize,
                );
                fence_rw();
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
            let (rt_ptr, sb_ptr, wifi_ptr) = unsafe {
                let c = cluster_uncached_ptr();
                (&raw mut (*c).rt, &raw mut (*c).sandbox, &raw mut (*c).wifi)
            };
            run_hart6_governance(rt_ptr, sb_ptr, wifi_ptr)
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
    fn wait_wifi_harts_quiescent_reports_true_when_idle() {
        let hal0 = DynHartHal { hart_id: 0 };
        for h in 1..=4u8 {
            set_hart_wifi_busy(h, false);
        }
        assert!(wait_wifi_harts_quiescent(&hal0));
    }

    #[test]
    fn quiesce_wifi_adapter_matches_stop_and_reinit_commands() {
        let empty = [0u32; 4];
        assert!(QuiesceWifiAdapter::<DynHartHal>::needs_quiesce(
            4, WlanSetCmd::WaitInodeTxrxRegAddr, &empty
        ));
        assert!(QuiesceWifiAdapter::<DynHartHal>::needs_quiesce(
            6, WlanSetCmd::WaitInodeTxrxRegAddr, &empty
        ));
        assert!(!QuiesceWifiAdapter::<DynHartHal>::needs_quiesce(
            2, WlanSetCmd::WaitInodeTxrxRegAddr, &empty
        ));
        assert!(!QuiesceWifiAdapter::<DynHartHal>::needs_quiesce(
            0, WlanSetCmd::WaitInodeStopAction, &[0, 0, 0, 0]
        ));
        assert!(QuiesceWifiAdapter::<DynHartHal>::needs_quiesce(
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
    fn l4s_init_window_is_idempotent_and_backoff_is_bounded() {
        let mmio = MockDmaMmio::new(0);
        let base = 0x441A_C800;
        l4s_init_window(&mmio, base);
        assert_eq!(mmio.read32(base), L4S_STATE_MAGIC);
        assert_eq!(mmio.read32(base + L4S_PORT_STATE_SIZE), L4S_STATE_MAGIC);
        assert_eq!(mmio.read32(base + L4S_OFF_RNG), L4S_SEED0);
        assert_eq!(mmio.read32(base + L4S_PORT_STATE_SIZE + L4S_OFF_RNG), L4S_SEED1);
        mmio.write32(base + L4S_OFF_QLEN, 20);
        mmio.write32(base + L4S_OFF_PKTS, 99);
        mmio.write32(base + L4S_PORT_STATE_SIZE + L4S_OFF_QLEN, 10);
        // Re-init must preserve existing counters when both ports already have magic.
        l4s_init_window(&mmio, base);
        assert_eq!(mmio.read32(base + L4S_OFF_PKTS), 99);
        assert_eq!(mmio.read32(base + L4S_OFF_QLEN), 20);
        assert_eq!(mmio.read32(base + L4S_PORT_STATE_SIZE + L4S_OFF_QLEN), 10);

        // Verify shift-only exponential idle backoff clamps cleanly.
        assert_eq!(idle_backoff_step(8_000, 64_000), 16_000);
        assert_eq!(idle_backoff_step(32_000, 64_000), 64_000);
        assert_eq!(idle_backoff_step(64_000, 64_000), 64_000);
        assert_eq!(idle_backoff_step(0xC000_0000, 128_000), 128_000);
    }
}
