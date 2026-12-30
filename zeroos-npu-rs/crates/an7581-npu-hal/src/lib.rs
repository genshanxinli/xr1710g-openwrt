#![no_std]

//! Frozen Rust Trusted Computing Base (TCB) for AN7581 8x RV32IMC NPU.
//! Hard budget: <= 600 LOC (Wave 4), <= 38 `unsafe`, <= 148 LOC surgical RV32IMC asm.
//! Enforces all 6 Soundness Iron Laws (Blueprint §3.3).

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
#[cfg(target_arch = "riscv32")]
use core::ptr::{read_volatile, write_volatile};

use npu_hal_iface::{
    bounds, regs, CacheOps, CycleCounter, DmaRingOps, DmaSliceOps, HartInfo, HifDoorbellReg,
    HwMutexGuard, HwMutexOps, MmioOps, StaticHartInfo, TypedHwMutexGuard, DCACHE_LINE_BYTES,
};

pub use npu_hal_iface::{ref_model, HW_MUTEX_BASE, HW_MUTEX_HELD, HW_MUTEX_OFF_MASK};
pub use npu_hal_iface::HifDoorbellReg as DoorbellReg;
pub const NPU_DCACHE_LINE: usize = DCACHE_LINE_BYTES as usize;
/// Bounded spin limit matching `lui a4, 16` (`16 << 12 = 65_536`) in `asm/hot_kernels.S`.
pub const HW_MUTEX_SPIN_LIMIT: u32 = 65_536;
pub const HW_MUTEX_LOCK_ERR_MASK: u32 = 0x8000_0000;
pub const HW_MUTEX_LOCK_ERR_TIMEOUT: u32 = 0x8000_0000;
pub const HW_MUTEX_LOCK_ERR_BUS: u32 = 0x8000_0001;
pub const HW_MUTEX_LOCK_ERR_INVALID: u32 = 0x8000_0002;
/// Permanently banned slot (CNF-007: Port-0 / Hart 4 alias bus deadlock erratum).
pub const HW_MUTEX_BANNED_SLOT: u8 = 30;
pub const HW_MUTEX_MAX_RETRY_ROUNDS: u32 = 16;
pub const HW_MUTEX_GDMA_CH4_SLOTS: [u8; 5] = [16, 20, 21, 22, 23];
#[inline(always)]
pub const fn hw_mutex_id_valid(id: u8) -> bool { id < 32 && id != HW_MUTEX_BANNED_SLOT }
#[inline(always)]
pub const fn hw_mutex_gdma_ch4_allowed(id: u8) -> bool { matches!(id, 16 | 20..=23) }

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum HwMutexLockError { Timeout, BusFault, InvalidId }

#[cfg(target_arch = "riscv32")]
core::arch::global_asm!(include_str!("../asm/hot_kernels.S"));

#[cfg(target_arch = "riscv32")]
extern "C" {
    fn npu_hw_mutex_lock(hart_id: u32, mutex_id: u32) -> u32;
    fn npu_hw_mutex_try_lock(hart_id: u32, mutex_id: u32, saved_irq_out: *mut u32) -> u32;
    fn npu_hw_mutex_unlock(hart_id: u32, mutex_id: u32, saved_irq: u32);
    fn npu_dcache_inv_range_0xfc2(addr: u32, len: u32);
    fn npu_dcache_wb_inv_range_0xfc0(addr: u32, len: u32);
    fn npu_desc_copy_8w(dst: *mut u32, src: *const u32);
    fn npu_desc_zero_8w(dst: *mut u32);
}

#[inline(always)]
pub fn fence_rw() {
    #[cfg(target_arch = "riscv32")]
    unsafe { core::arch::asm!("fence iorw, iorw", options(nostack, preserves_flags)); }
}
#[inline(always)]
pub fn fence_r() {
    #[cfg(target_arch = "riscv32")]
    unsafe { core::arch::asm!("fence r, r", options(nostack, preserves_flags)); }
}
#[inline(always)]
pub fn fence_i() {
    #[cfg(target_arch = "riscv32")]
    unsafe { core::arch::asm!("fence.i", options(nostack, preserves_flags)); }
}
#[inline(always)]
pub fn dcache_inv_line_0xfc2(addr: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe { core::arch::asm!(".insn i 0x73, 0, x0, {addr}, -62", addr = in(reg) addr, options(nostack, preserves_flags)); }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = addr;
}
/// Write back dirty D-cache line and invalidate (`0xFC0`, Andes `cctl`).
#[inline(always)]
pub fn dcache_wb_inv_line_0xfc0(addr: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe { core::arch::asm!(".insn i 0x73, 0, x0, {addr}, -64", addr = in(reg) addr, options(nostack, preserves_flags)); }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = addr;
}
#[inline(always)]
pub fn dcache_inv_range_0xfc2(addr: u32, len: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe { npu_dcache_inv_range_0xfc2(addr, len); }
    #[cfg(not(target_arch = "riscv32"))]
    { let _ = ref_model::dcache_range_lines(addr, len, |_| {}); }
}
#[inline(always)]
pub fn dcache_wb_inv_range_0xfc0(addr: u32, len: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe { npu_dcache_wb_inv_range_0xfc0(addr, len); }
    #[cfg(not(target_arch = "riscv32"))]
    { let _ = ref_model::dcache_range_lines(addr, len, |_| {}); }
}
/// Decode raw bounded `npu_hw_mutex_lock` status into `Ok(saved_mie)` or `Err`.
#[inline(always)]
pub const fn decode_hw_mutex_lock_status(raw: u32) -> Result<u32, HwMutexLockError> {
    if (raw & HW_MUTEX_LOCK_ERR_MASK) == 0 { Ok(raw) }
    else if raw == HW_MUTEX_LOCK_ERR_BUS { Err(HwMutexLockError::BusFault) }
    else if raw == HW_MUTEX_LOCK_ERR_INVALID { Err(HwMutexLockError::InvalidId) }
    else { Err(HwMutexLockError::Timeout) }
}
/// Bounded spin-acquire (returns `Ok(saved_mstatus & 8)` or `Err`; rejects slot 30 & `>=32`).
#[inline(always)]
pub fn hw_mutex_try_lock_bounded_raw(hart_id: u8, id: u8) -> Result<u32, HwMutexLockError> {
    if !hw_mutex_id_valid(id) { return Err(HwMutexLockError::InvalidId); }
    #[cfg(target_arch = "riscv32")]
    { decode_hw_mutex_lock_status(unsafe { npu_hw_mutex_lock((hart_id & 7) as u32, id as u32) }) }
    #[cfg(not(target_arch = "riscv32"))]
    { let _ = hart_id; Ok(0) }
}
/// Bounded IRQ-safe acquire for `HwMutexOps::lock`; panic/trap-free fail-closed sentinel on
/// invalid/banned ID (bit31 set: release is a no-op), bus fault, or retry exhaustion.
#[inline(always)]
pub fn hw_mutex_lock_raw(hart_id: u8, id: u8) -> u32 {
    if !hw_mutex_id_valid(id) { return HW_MUTEX_LOCK_ERR_INVALID; }
    for _ in 0..HW_MUTEX_MAX_RETRY_ROUNDS {
        match hw_mutex_try_lock_bounded_raw(hart_id, id) {
            Ok(saved_mie) => return saved_mie,
            Err(HwMutexLockError::BusFault) => return HW_MUTEX_LOCK_ERR_BUS,
            Err(_) => core::hint::spin_loop(),
        }
    }
    HW_MUTEX_LOCK_ERR_TIMEOUT
}
/// Zero-spill IRQ-safe single-shot try-acquire (rejects slot 30 & `>=32`).
#[inline(always)]
pub fn hw_mutex_try_lock_raw(hart_id: u8, id: u8) -> Option<u32> {
    if !hw_mutex_id_valid(id) { return None; }
    #[cfg(target_arch = "riscv32")]
    {
        let mut saved_irq = 0u32;
        let ok = unsafe { npu_hw_mutex_try_lock((hart_id & 7) as u32, id as u32, &mut saved_irq) };
        if ok != 0 { Some(saved_irq) } else { None }
    }
    #[cfg(not(target_arch = "riscv32"))]
    { let _ = hart_id; Some(0) }
}
/// Zero-spill IRQ-safe release + `mstatus.MIE` restore (no-op on invalid/banned ID or err sentinel).
#[inline(always)]
pub fn hw_mutex_unlock_raw(hart_id: u8, id: u8, saved_irq: u32) {
    if !hw_mutex_id_valid(id) || (saved_irq & HW_MUTEX_LOCK_ERR_MASK) != 0 { return; }
    #[cfg(target_arch = "riscv32")]
    unsafe { npu_hw_mutex_unlock((hart_id & 7) as u32, id as u32, saved_irq); }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = (hart_id, id, saved_irq);
}
/// Pipelined 8-word (32 B) zero-spill descriptor copy (`dst` & `src` must be 4-byte aligned, non-overlapping).
#[inline(always)]
pub unsafe fn desc_copy_8w_ptr(dst: *mut u32, src: *const u32) {
    #[cfg(target_arch = "riscv32")]
    { npu_desc_copy_8w(dst, src); }
    #[cfg(not(target_arch = "riscv32"))]
    { core::ptr::copy_nonoverlapping(src, dst, 8); }
}
/// Pipelined 16-word (64 B) zero-spill descriptor copy.
#[inline(always)]
pub unsafe fn desc_copy_16w_ptr(dst: *mut u32, src: *const u32) {
    desc_copy_8w_ptr(dst, src);
    desc_copy_8w_ptr(dst.add(8), src.add(8));
}
/// Zero-spill 8-word (32 B) posted zero store (`dst` must be 4-byte aligned).
#[inline(always)]
pub unsafe fn desc_zero_8w_ptr(dst: *mut u32) {
    #[cfg(target_arch = "riscv32")]
    { npu_desc_zero_8w(dst); }
    #[cfg(not(target_arch = "riscv32"))]
    { core::ptr::write_bytes(dst, 0, 8); }
}
/// Safe slice wrapper for pipelined 8-word (32 B) descriptor copy.
#[inline(always)]
pub fn desc_copy_8w(dst: &mut [u32; 8], src: &[u32; 8]) {
    unsafe { desc_copy_8w_ptr(dst.as_mut_ptr(), src.as_ptr()); }
}
/// Safe slice wrapper for pipelined 16-word (64 B) descriptor copy.
#[inline(always)]
pub fn desc_copy_16w(dst: &mut [u32; 16], src: &[u32; 16]) {
    unsafe { desc_copy_16w_ptr(dst.as_mut_ptr(), src.as_ptr()); }
}
/// Safe slice wrapper for 8-word (32 B) zero fill.
#[inline(always)]
pub fn desc_zero_8w(dst: &mut [u32; 8]) {
    unsafe { desc_zero_8w_ptr(dst.as_mut_ptr()); }
}

#[inline(always)]
pub fn read_mcycle() -> u32 {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        let v: u32;
        core::arch::asm!("csrr {v}, mcycle", v = out(reg) v, options(nomem, nostack, preserves_flags));
        v
    }
    #[cfg(not(target_arch = "riscv32"))]
    { 0 }
}
#[inline(always)]
pub fn read_mhartid() -> u32 {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        let v: u32;
        core::arch::asm!("csrr {v}, mhartid", v = out(reg) v, options(nomem, nostack, preserves_flags));
        v
    }
    #[cfg(not(target_arch = "riscv32"))]
    { 0 }
}
#[inline(always)]
pub fn read_mstatus() -> u32 {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        let v: u32;
        core::arch::asm!("csrr {v}, mstatus", v = out(reg) v, options(nomem, nostack, preserves_flags));
        v
    }
    #[cfg(not(target_arch = "riscv32"))]
    { 0 }
}
#[inline(always)]
pub fn irq_save() -> u32 {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        let prev: u32;
        core::arch::asm!("csrrci {prev}, mstatus, 8", prev = out(reg) prev, options(nostack, preserves_flags));
        prev
    }
    #[cfg(not(target_arch = "riscv32"))]
    { 0 }
}
#[inline(always)]
pub fn irq_restore(mstatus: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe { core::arch::asm!("csrw mstatus, {m}", m = in(reg) mstatus, options(nostack, preserves_flags)); }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = mstatus;
}

#[inline(always)]
unsafe fn raw_mmio_read32(addr: u32) -> u32 {
    #[cfg(target_arch = "riscv32")]
    { read_volatile(addr as *const u32) }
    #[cfg(not(target_arch = "riscv32"))]
    { let _ = addr; 0 }
}
#[inline(always)]
unsafe fn raw_mmio_write32(addr: u32, val: u32) {
    #[cfg(target_arch = "riscv32")]
    { write_volatile(addr as *mut u32, val); }
    #[cfg(not(target_arch = "riscv32"))]
    { let _ = (addr, val); }
}

/// Non-copyable linear capability proving exclusive ownership of hart `H`'s lock state.
pub struct HartLockToken<const H: u8> { _private: PhantomData<*mut ()> }
/// Compile-time partitioned context for hart `H` (`0..8`).
pub struct HartContext<const H: u8> { pub lock_token: HartLockToken<H> }
impl<const H: u8> HartContext<H> {
    const _VALID_HART: () = assert!(H < 8, "AN7581 has exactly 8 harts (0..8)");
    #[inline(always)]
    pub unsafe fn new_unchecked() -> Self {
        let _ = Self::_VALID_HART;
        Self { lock_token: HartLockToken { _private: PhantomData } }
    }
    #[inline(always)]
    pub fn try_lock_bounded(&self, id: u8) -> Result<RawHwMutexGuard<'_, H>, HwMutexLockError> {
        let saved_irq = hw_mutex_try_lock_bounded_raw(H, id)?;
        Ok(RawHwMutexGuard { id, saved_irq, _marker: PhantomData })
    }
    #[inline(always)]
    pub fn lock_checked(&self, id: u8) -> Result<RawHwMutexGuard<'_, H>, HwMutexLockError> {
        let saved_irq = decode_hw_mutex_lock_status(hw_mutex_lock_raw(H, id))?;
        Ok(RawHwMutexGuard { id, saved_irq, _marker: PhantomData })
    }
}
impl<const H: u8> HartInfo for HartContext<H> { #[inline(always)] fn hart_id(&self) -> u8 { H } }
impl<const H: u8> StaticHartInfo for HartContext<H> { const HART_ID: u8 = H; }
impl<const H: u8> CycleCounter for HartContext<H> { #[inline(always)] fn mcycle(&self) -> u32 { read_mcycle() } }
impl<const H: u8> CacheOps for HartContext<H> {
    #[inline(always)]
    fn fence_rw(&self) { fence_rw(); }
    #[inline(always)]
    fn fence_r(&self) { fence_r(); }
    #[inline(always)]
    fn dcache_inv_line_0xfc2(&self, addr: u32) { dcache_inv_line_0xfc2(addr); }
    #[inline(always)]
    fn dcache_wb_inv_line_0xfc0(&self, addr: u32) { dcache_wb_inv_line_0xfc0(addr); }
    #[inline(always)]
    fn dcache_inv_range(&self, addr: u32, len: u32) { dcache_inv_range_0xfc2(addr, len); }
    #[inline(always)]
    fn dcache_wb_inv_range(&self, addr: u32, len: u32) { dcache_wb_inv_range_0xfc0(addr, len); }
}
impl<const H: u8> MmioOps for HartContext<H> {
    #[inline(always)]
    fn read32(&self, addr: u32) -> u32 { unsafe { raw_mmio_read32(addr) } }
    #[inline(always)]
    fn write32(&self, addr: u32, val: u32) { unsafe { raw_mmio_write32(addr, val) } }
}
impl<const H: u8> DmaRingOps for HartContext<H> {
    #[inline(always)]
    fn ring_read_didx(&self, base: u32) -> u32 { self.read32(base.wrapping_add(0x0C)) }
    #[inline(always)]
    fn ring_read_cidx(&self, base: u32) -> u32 { self.read32(base.wrapping_add(0x08)) }
    #[inline(always)]
    fn ring_write_cidx(&self, base: u32, cidx: u32) {
        fence_rw();
        self.write32(base.wrapping_add(0x08), cidx);
    }
    #[inline(always)]
    fn ring_kick_reg(&self, kick_reg: u32, idx: u32) {
        fence_rw();
        self.write32(kick_reg, idx);
    }
    #[inline(always)]
    fn ring_read_word(&self, addr: u32) -> u32 { self.read32(addr) }
    #[inline(always)]
    fn ring_write_word(&self, addr: u32, val: u32) { self.write32(addr, val); }
    #[inline(always)]
    fn ring_copy_8w(&self, dst: u32, src: u32) {
        #[cfg(target_arch = "riscv32")]
        if dst != 0 && src != 0 && ((dst | src) & 3) == 0 {
            unsafe { desc_copy_8w_ptr(dst as *mut u32, src as *const u32); }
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
            unsafe { desc_zero_8w_ptr(dst as *mut u32); }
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
        if !bounds::validate_dma_copy_args(ch, len) || src == 0 || dst == 0 { return false; }
        let mask = 1u32 << ch;
        self.write32(regs::DMA_COPY_STATUS, mask);
        fence_rw();
        self.write32(regs::dma_copy_src(ch), src);
        self.write32(regs::dma_copy_dst(ch), dst);
        self.write32(regs::dma_copy_ctrl(ch), (len << 16) | 0x23);
        fence_rw();
        #[cfg(target_arch = "riscv32")]
        {
            let mut polls = 0u32;
            loop {
                let st = self.read32(regs::DMA_COPY_STATUS);
                if st == 0xFFFF_FFFF { return false; }
                if (st & mask) != 0 { break; }
                polls = polls.wrapping_add(1);
                if polls >= regs::DMA_COPY_POLL_LIMIT { return false; }
                core::hint::spin_loop();
            }
            fence_rw();
            self.write32(regs::DMA_COPY_STATUS, mask);
            fence_rw();
        }
        #[cfg(not(target_arch = "riscv32"))]
        let _ = mask;
        true
    }
}

pub struct RawHwMutexGuard<'a, const H: u8> {
    id: u8,
    saved_irq: u32,
    _marker: PhantomData<&'a ()>,
}

impl<const H: u8> HwMutexGuard for RawHwMutexGuard<'_, H> {
    #[inline(always)]
    fn mutex_id(&self) -> u8 { self.id }
    #[inline(always)]
    fn owner_hart(&self) -> u8 { H }
    #[inline(always)]
    fn is_locked(&self) -> bool { hw_mutex_id_valid(self.id) && (self.saved_irq & HW_MUTEX_LOCK_ERR_MASK) == 0 }
}

impl<const H: u8> Drop for RawHwMutexGuard<'_, H> {
    #[inline(always)]
    fn drop(&mut self) { if !self.is_locked() { return; } hw_mutex_unlock_raw(H, self.id, self.saved_irq); }
}

impl<const H: u8> HwMutexOps for HartContext<H> {
    type Guard<'a> = RawHwMutexGuard<'a, H> where Self: 'a;

    #[inline(always)]
    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        let saved_irq = hw_mutex_try_lock_raw(H, id)?;
        Some(RawHwMutexGuard { id, saved_irq, _marker: PhantomData })
    }

    #[inline(always)]
    fn lock(&self, id: u8) -> Self::Guard<'_> {
        let saved_irq = hw_mutex_lock_raw(H, id);
        RawHwMutexGuard { id, saved_irq, _marker: PhantomData }
    }
}
/// Compile-time validated hardware mutex (slot `30` is permanently banned).
/// ```compile_fail
/// let _ = an7581_npu_hal::HwMutex::<30, 1, u32>::new(0);
/// ```
pub struct HwMutex<const ID: u8, const HART_MASK: u8, T> { inner: UnsafeCell<T> }
unsafe impl<const ID: u8, const HART_MASK: u8, T: Send> Sync for HwMutex<ID, HART_MASK, T> {}
impl<const ID: u8, const HART_MASK: u8, T> HwMutex<ID, HART_MASK, T> {
    const _VALID_MUTEX: () = {
        assert!(ID < 32, "AN7581 supports HW mutex IDs 0..31");
        assert!(ID != HW_MUTEX_BANNED_SLOT, "AN7581 HW_MUTEX slot 30 is permanently banned (CNF-007)");
        assert!(HART_MASK != 0, "HW mutex must allow at least one hart");
        assert!(
            ((HART_MASK & 0x0F) & ((HART_MASK >> 4) & 0x0F)) == 0,
            "HW mutex HART_MASK violates AN7581 2-bit hart%4 non-aliasing rule"
        );
    };

    pub const fn new(val: T) -> Self {
        let _ = Self::_VALID_MUTEX;
        Self { inner: UnsafeCell::new(val) }
    }

    #[inline(always)]
    pub fn lock<'a, const H: u8>(
        &'a self, _token: &'a mut HartLockToken<H>,
    ) -> Result<HwMutexLockGuard<'a, ID, H, T>, HwMutexLockError> {
        const { assert!(H < 8, "invalid hart ID"); assert!((HART_MASK & (1u8 << H)) != 0, "hart H not allowed by HART_MASK"); }
        let saved_irq = decode_hw_mutex_lock_status(hw_mutex_lock_raw(H, ID))?;
        Ok(HwMutexLockGuard { data: &self.inner, saved_irq })
    }

    #[inline(always)]
    pub fn try_lock_bounded<'a, const H: u8>(
        &'a self, _token: &'a mut HartLockToken<H>,
    ) -> Result<HwMutexLockGuard<'a, ID, H, T>, HwMutexLockError> {
        const { assert!(H < 8, "invalid hart ID"); assert!((HART_MASK & (1u8 << H)) != 0, "hart H not allowed by HART_MASK"); }
        let saved_irq = hw_mutex_try_lock_bounded_raw(H, ID)?;
        Ok(HwMutexLockGuard { data: &self.inner, saved_irq })
    }
}

pub struct HwMutexLockGuard<'a, const ID: u8, const H: u8, T> {
    data: &'a UnsafeCell<T>,
    saved_irq: u32,
}
impl<const ID: u8, const H: u8, T> Deref for HwMutexLockGuard<'_, ID, H, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T { unsafe { &*self.data.get() } }
}
impl<const ID: u8, const H: u8, T> DerefMut for HwMutexLockGuard<'_, ID, H, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T { unsafe { &mut *self.data.get() } }
}
impl<const ID: u8, const H: u8, T> Drop for HwMutexLockGuard<'_, ID, H, T> {
    #[inline(always)]
    fn drop(&mut self) { hw_mutex_unlock_raw(H, ID, self.saved_irq); }
}
impl<const ID: u8, const H: u8, T> TypedHwMutexGuard<T> for HwMutexLockGuard<'_, ID, H, T> {
    #[inline(always)]
    fn release(self) { drop(self); }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HifMmioBase<const HIF: u8> {
    base: u32,
}

impl<const HIF: u8> HifMmioBase<HIF> {
    const _VALID_HIF: () = assert!(HIF < 2, "MT7996E supports HIF0 and HIF1");

    pub const fn window() -> (u32, u32) { bounds::hif_window(HIF) }

    pub const fn try_new(addr: u32) -> Option<Self> {
        let _ = Self::_VALID_HIF;
        if !bounds::validate_hif_base(HIF, addr) { return None; }
        Some(Self { base: addr })
    }

    #[inline(always)]
    pub const fn addr(self) -> u32 { self.base }

    #[inline(always)]
    pub fn read_reg(self, offset: u32) -> Option<u32> {
        let target = bounds::validate_hif_reg(HIF, self.base, offset)?;
        Some(unsafe { raw_mmio_read32(target) })
    }

    #[inline(always)]
    pub fn write_reg(self, offset: u32, val: u32) -> bool {
        let Some(target) = bounds::validate_hif_reg(HIF, self.base, offset) else { return false; };
        unsafe { raw_mmio_write32(target, val); }
        true
    }
}

const UNCACHED_DMA_LO: u32 = regs::DMA_SAFE_UNCACHED_LO;
const UNCACHED_DMA_HI: u32 = regs::DMA_SAFE_UNCACHED_HI;

pub struct UncachedDmaSlice<const WORDS: usize> {
    base: u32,
}

impl<const WORDS: usize> UncachedDmaSlice<WORDS> {
    const _WORDS_BOUND: () = assert!(WORDS <= (u32::MAX as usize) / 4, "UncachedDmaSlice WORDS overflows u32 bytes");

    pub const fn try_new(base: u32) -> Option<Self> {
        let _ = Self::_WORDS_BOUND;
        if !bounds::validate_uncached_dma_slice(base, WORDS, UNCACHED_DMA_LO, UNCACHED_DMA_HI) {
            return None;
        }
        Some(Self { base })
    }
}

impl<const WORDS: usize> DmaSliceOps for UncachedDmaSlice<WORDS> {
    #[inline(always)]
    fn ring_len(&self) -> usize { WORDS }

    #[inline(always)]
    fn read_word(&self, index: usize) -> Option<u32> {
        if index >= WORDS { return None; }
        Some(unsafe { raw_mmio_read32(self.base + ((index as u32) << 2)) })
    }

    #[inline(always)]
    fn write_word(&mut self, index: usize, val: u32) -> bool {
        if index >= WORDS { return false; }
        unsafe { raw_mmio_write32(self.base + ((index as u32) << 2), val); }
        true
    }

    #[inline(always)]
    fn doorbell(&mut self, reg: HifDoorbellReg, idx: u32) {
        fence_rw();
        unsafe { raw_mmio_write32(reg.addr(), idx); }
    }
}

pub struct CachedDmaSlot<const N: usize> {
    base: u32,
}

impl<const N: usize> CachedDmaSlot<N> {
    const _ALIGNED_LEN: () = assert!(
        N > 0 && N <= u32::MAX as usize && (N % NPU_DCACHE_LINE) == 0,
        "CachedDmaSlot N must be 64B multiple fitting in u32"
    );

    pub const fn try_new(base: u32) -> Option<Self> {
        let _ = Self::_ALIGNED_LEN;
        if !bounds::validate_cached_dma_slot(base, N, regs::DMA_SAFE_DRAM_LO, regs::DMA_SAFE_DRAM_HI) {
            return None;
        }
        Some(Self { base })
    }

    #[inline(always)]
    pub fn invalidate_and_read(&self) -> [u8; N] {
        dcache_inv_range_0xfc2(self.base, N as u32);
        #[repr(align(4))]
        struct AlignedBuf<const M: usize>([u8; M]);
        #[cfg_attr(not(target_arch = "riscv32"), allow(unused_mut))]
        let mut out = AlignedBuf([0u8; N]);
        #[cfg(target_arch = "riscv32")]
        {
            let mut off = 0usize;
            while off < N {
                unsafe {
                    desc_copy_8w_ptr(
                        out.0.as_mut_ptr().add(off) as *mut u32,
                        (self.base + off as u32) as *const u32,
                    );
                }
                off += 32;
            }
        }
        out.0
    }
}

#[cfg(all(target_arch = "riscv32", feature = "panic-trap"))]
#[panic_handler]
fn panic_trap(_info: &core::panic::PanicInfo) -> ! {
    unsafe { core::arch::asm!("ebreak", "1: j 1b", options(noreturn, nostack)); }
}
