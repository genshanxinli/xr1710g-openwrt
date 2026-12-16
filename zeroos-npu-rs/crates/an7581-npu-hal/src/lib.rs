#![no_std]

//! Frozen Rust Trusted Computing Base (TCB) for AN7581 8x RV32IMC NPU.
//! Hard budget: <= 650 LOC, <= 55 `unsafe` occurrences.
//! Enforces all 6 Soundness Iron Laws (Blueprint §3.3).

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
#[cfg(target_arch = "riscv32")]
use core::ptr::{read_volatile, write_volatile};

use npu_abi_spec::wifi::{EAGLE_HIF0_HI, EAGLE_HIF0_LO, EAGLE_HIF1_HI, EAGLE_HIF1_LO};
use npu_hal_iface::{
    regs, CacheOps, CycleCounter, DmaRingOps, DmaSliceOps, HartInfo, HwMutexGuard, HwMutexOps,
    MmioOps, StaticHartInfo, TypedHwMutexGuard,
};
use npu_sram::{DRAM_BASE, DRAM_END, DRAM_UNCACHED_DELTA};

const HW_MUTEX_BASE: u32 = 0x1EC0_3000;
const HW_MUTEX_OFF_MASK: u32 = 0x7C; // AN7581: 32 hardware mutexes
#[cfg(target_arch = "riscv32")]
const HW_MUTEX_HELD: u32 = 0x0001_0000;
pub const NPU_DCACHE_LINE: usize = 64;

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

#[inline(always)]
pub fn fence_rw() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence iorw, iorw", options(nostack, preserves_flags));
    }
}
#[inline(always)]
pub fn fence_r() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence r, r", options(nostack, preserves_flags));
    }
}
#[inline(always)]
pub fn fence_i() {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("fence.i", options(nostack, preserves_flags));
    }
}
#[inline(always)]
pub fn dcache_inv_line_0xfc2(addr: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!(".insn i 0x73, 0, x0, {addr}, -62", addr = in(reg) addr, options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "riscv32"))]
    let _ = addr;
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
        core::arch::asm!("csrrci {prev}, mstatus, 8", prev = out(reg) prev, options(nomem, nostack, preserves_flags));
        prev
    }
    #[cfg(not(target_arch = "riscv32"))]
    { 0 }
}
#[inline(always)]
pub fn irq_restore(mstatus: u32) {
    #[cfg(target_arch = "riscv32")]
    unsafe {
        core::arch::asm!("csrw mstatus, {m}", m = in(reg) mstatus, options(nomem, nostack, preserves_flags));
    }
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
pub struct HartLockToken<const H: u8> {
    _private: PhantomData<*mut ()>,
}

/// Compile-time partitioned context for hart `H` (`0..8`).
pub struct HartContext<const H: u8> {
    pub lock_token: HartLockToken<H>,
}

impl<const H: u8> HartContext<H> {
    const _VALID_HART: () = assert!(H < 8, "AN7581 has exactly 8 harts (0..8)");

    #[inline(always)]
    pub unsafe fn new_unchecked() -> Self {
        let _ = Self::_VALID_HART;
        Self { lock_token: HartLockToken { _private: PhantomData } }
    }
}

impl<const H: u8> HartInfo for HartContext<H> {
    #[inline(always)]
    fn hart_id(&self) -> u8 { H }
}
impl<const H: u8> StaticHartInfo for HartContext<H> {
    const HART_ID: u8 = H;
}
impl<const H: u8> CycleCounter for HartContext<H> {
    #[inline(always)]
    fn mcycle(&self) -> u32 { read_mcycle() }
}
impl<const H: u8> CacheOps for HartContext<H> {
    #[inline(always)]
    fn fence_rw(&self) { fence_rw(); }
    #[inline(always)]
    fn fence_r(&self) { fence_r(); }
    #[inline(always)]
    fn dcache_inv_line_0xfc2(&self, addr: u32) { dcache_inv_line_0xfc2(addr); }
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
    fn dma_copy(&self, ch: u32, src: u32, dst: u32, len: u32) -> bool {
        if ch >= 8 || len == 0 { return false; }
        self.write32(regs::dma_copy_src(ch), src);
        self.write32(regs::dma_copy_dst(ch), dst);
        fence_rw();
        self.write32(regs::dma_copy_ctrl(ch), (len & 0xFFFF) | (1u32 << 31));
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
}

impl<const H: u8> Drop for RawHwMutexGuard<'_, H> {
    #[inline(always)]
    fn drop(&mut self) {
        fence_rw();
        let off = ((self.id as u32) * 4) & HW_MUTEX_OFF_MASK;
        unsafe { raw_mmio_write32(hw_mutex_rel_addr(H, off), (H as u32) << 8); }
        irq_restore(self.saved_irq);
    }
}

impl<const H: u8> HwMutexOps for HartContext<H> {
    type Guard<'a> = RawHwMutexGuard<'a, H> where Self: 'a;

    #[inline(always)]
    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        if id >= 32 { return None; }
        let saved_irq = irq_save();
        let off = ((id as u32) * 4) & HW_MUTEX_OFF_MASK;
        #[cfg(target_arch = "riscv32")]
        unsafe {
            raw_mmio_write32(hw_mutex_acq_addr(off), ((H as u32) << 8) | 0x40);
            let sts = raw_mmio_read32(hw_mutex_status_addr(H, off));
            if (sts & HW_MUTEX_HELD) == 0 || ((sts >> 8) & 0xFF) != (H as u32) {
                irq_restore(saved_irq);
                return None;
            }
        }
        #[cfg(not(target_arch = "riscv32"))]
        let _ = off;
        fence_rw();
        Some(RawHwMutexGuard { id, saved_irq, _marker: PhantomData })
    }
}

pub struct HwMutex<const ID: u8, const HART_MASK: u8, T> {
    inner: UnsafeCell<T>,
}

unsafe impl<const ID: u8, const HART_MASK: u8, T: Send> Sync for HwMutex<ID, HART_MASK, T> {}

impl<const ID: u8, const HART_MASK: u8, T> HwMutex<ID, HART_MASK, T> {
    const _VALID_MUTEX: () = {
        assert!(ID < 32, "AN7581 supports HW mutex IDs 0..31");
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
        &'a self,
        _token: &'a mut HartLockToken<H>,
    ) -> HwMutexLockGuard<'a, ID, H, T> {
        const {
            assert!(H < 8, "invalid hart ID");
            assert!((HART_MASK & (1u8 << H)) != 0, "hart H not allowed by HART_MASK");
        }
        let saved_irq = irq_save();
        let off = ((ID as u32) * 4) & HW_MUTEX_OFF_MASK;
        #[cfg(target_arch = "riscv32")]
        {
            let owner_val = ((H as u32) << 8) | 0x40;
            loop {
                unsafe {
                    raw_mmio_write32(hw_mutex_acq_addr(off), owner_val);
                    let sts = raw_mmio_read32(hw_mutex_status_addr(H, off));
                    if (sts & HW_MUTEX_HELD) != 0 && ((sts >> 8) & 0xFF) == (H as u32) {
                        break;
                    }
                }
            }
        }
        #[cfg(not(target_arch = "riscv32"))]
        let _ = off;
        fence_rw();
        HwMutexLockGuard { data: &self.inner, saved_irq }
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
    fn drop(&mut self) {
        fence_rw();
        let off = ((ID as u32) * 4) & HW_MUTEX_OFF_MASK;
        unsafe { raw_mmio_write32(hw_mutex_rel_addr(H, off), (H as u32) << 8); }
        irq_restore(self.saved_irq);
    }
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

    pub const fn window() -> (u32, u32) {
        if HIF == 0 { (EAGLE_HIF0_LO, EAGLE_HIF0_HI) } else { (EAGLE_HIF1_LO, EAGLE_HIF1_HI) }
    }

    pub const fn try_new(addr: u32) -> Option<Self> {
        let _ = Self::_VALID_HIF;
        let (lo, hi) = Self::window();
        if addr == 0 || (addr & 3) != 0 || addr > 0xFFFF_FFF7 || addr < lo || addr + 8 >= hi {
            return None;
        }
        Some(Self { base: addr })
    }

    #[inline(always)]
    pub const fn addr(self) -> u32 { self.base }

    #[inline(always)]
    pub fn read_reg(self, offset: u32) -> Option<u32> {
        let (_, hi) = Self::window();
        if (offset & 3) != 0 { return None; }
        let target = self.base.checked_add(offset)?;
        if target.checked_add(4)? > hi { return None; }
        Some(unsafe { raw_mmio_read32(target) })
    }

    #[inline(always)]
    pub fn write_reg(self, offset: u32, val: u32) -> bool {
        let (_, hi) = Self::window();
        if (offset & 3) != 0 { return false; }
        let Some(target) = self.base.checked_add(offset) else { return false; };
        let Some(end) = target.checked_add(4) else { return false; };
        if end > hi { return false; }
        unsafe { raw_mmio_write32(target, val); }
        true
    }
}

const UNCACHED_DRAM_LO: u32 = DRAM_BASE - DRAM_UNCACHED_DELTA;
const UNCACHED_DRAM_HI: u32 = DRAM_END - DRAM_UNCACHED_DELTA;

pub struct UncachedDmaSlice<const WORDS: usize> {
    base: u32,
}

impl<const WORDS: usize> UncachedDmaSlice<WORDS> {
    const _WORDS_BOUND: () = assert!(WORDS <= (u32::MAX as usize) / 4, "UncachedDmaSlice WORDS overflows u32 bytes");

    pub const fn try_new(base: u32) -> Option<Self> {
        let _ = Self::_WORDS_BOUND;
        if WORDS == 0 || (base & 3) != 0 { return None; }
        let Some(byte_len) = (WORDS as u32).checked_mul(4) else { return None; };
        let Some(end) = base.checked_add(byte_len) else { return None; };
        if base < UNCACHED_DRAM_LO || end > UNCACHED_DRAM_HI { return None; }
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
    fn doorbell(&mut self, reg_addr: u32, idx: u32) {
        fence_rw();
        unsafe { raw_mmio_write32(reg_addr, idx); }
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
        if (base & (NPU_DCACHE_LINE as u32 - 1)) != 0 { return None; }
        let Some(end) = base.checked_add(N as u32) else { return None; };
        if base < DRAM_BASE || end > DRAM_END { return None; }
        Some(Self { base })
    }

    #[inline(always)]
    pub fn invalidate_and_read(&self) -> [u8; N] {
        let mut off = 0usize;
        while off < N {
            dcache_inv_line_0xfc2(self.base + off as u32);
            off += NPU_DCACHE_LINE;
        }
        fence_rw();
        #[cfg_attr(not(target_arch = "riscv32"), allow(unused_mut))]
        let mut out = [0u8; N];
        #[cfg(target_arch = "riscv32")]
        {
            let mut i = 0usize;
            while i < N {
                out[i] = unsafe { read_volatile((self.base + i as u32) as *const u8) };
                i += 1;
            }
        }
        out
    }
}

#[cfg(all(target_arch = "riscv32", feature = "panic-trap"))]
#[panic_handler]
fn panic_trap(_info: &core::panic::PanicInfo) -> ! {
    unsafe {
        core::arch::asm!("ebreak", "1: j 1b", options(noreturn, nostack));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hw_mutex_non_aliasing_and_guard() {
        static TEST_MTX: HwMutex<18, 0b1000_0111, u32> = HwMutex::new(41);
        let mut h0 = unsafe { HartContext::<0>::new_unchecked() };
        assert_eq!(h0.hart_id(), 0);
        {
            let mut g = TEST_MTX.lock(&mut h0.lock_token);
            *g += 1;
            assert_eq!(*g, 42);
        }
        let g_raw = h0.try_lock(18).unwrap();
        assert_eq!(g_raw.mutex_id(), 18);
        assert_eq!(g_raw.owner_hart(), 0);
        g_raw.unlock();

        let mut h7 = unsafe { HartContext::<7>::new_unchecked() };
        let g7 = TEST_MTX.lock(&mut h7.lock_token);
        assert_eq!(*g7, 42);
        g7.release();
    }

    #[test]
    fn hif_mmio_and_dma_bounds() {
        assert!(HifMmioBase::<0>::try_new(0).is_none());
        assert!(HifMmioBase::<0>::try_new(0x2000_0002).is_none());
        assert!(HifMmioBase::<0>::try_new(0x2800_0000).is_none());
        let hif0 = HifMmioBase::<0>::try_new(0x2000_1000).unwrap();
        assert_eq!(hif0.addr(), 0x2000_1000);
        assert!(hif0.read_reg(0x04).is_some());
        assert!(hif0.read_reg(0x02).is_none());

        assert!(UncachedDmaSlice::<16>::try_new(0x841A_0000).is_none());
        let mut ring = UncachedDmaSlice::<16>::try_new(0x441A_0000).unwrap();
        assert_eq!(ring.ring_len(), 16);
        assert!(ring.write_word(0, 0xCAFE));
        assert!(!ring.write_word(16, 0));

        assert!(CachedDmaSlot::<64>::try_new(0x8418_0020).is_none());
        let slot = CachedDmaSlot::<64>::try_new(0x8418_0040).unwrap();
        assert_eq!(slot.invalidate_and_read(), [0u8; 64]);
    }
}
