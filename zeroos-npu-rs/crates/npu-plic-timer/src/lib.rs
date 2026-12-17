#![no_std]
#![forbid(unsafe_code)]

//! Pure-safe (`0 unsafe`) AN7581 PLIC & 4-Timer driver.
//!
//! Strictly aligned with ClankerNPU `npu_plic.c`, `npu_timer.c`, `npu_globals.c`,
//! and `npu_regs.h`. Built exclusively on `npu_hal_iface::MmioOps` so it adds
//! zero `unsafe` blocks to the HAL TCB.

use npu_hal_iface::{regs, MmioOps};

// ============================================================================
// PLIC (192 interrupt sources: SW 0..=191 <-> HW 1..=192)
// ============================================================================

pub const PLIC_BASE: u32 = 0x0C00_0000;
pub const PLIC_PRIORITY_BASE: u32 = 0x0C00_0004;
pub const PLIC_ENABLE_BASE: u32 = 0x0C00_2000;
pub const PLIC_MASK_BASE: u32 = 0x0C00_3000;
pub const PLIC_THRESHOLD_REG: u32 = 0x0C20_0000;
pub const PLIC_CLAIM_REG: u32 = regs::PLIC_CLAIM_REG; // 0x0C20_0004
pub const PLIC_MAX_SOURCE: u32 = regs::PLIC_MAX_SOURCE; // 192
pub const PLIC_PRIORITY_MASK: u8 = 0x1F;
pub const PLIC_DEFAULT_PRIORITY: u8 = 16;
pub const PLIC_SRC95_PRIORITY: u8 = 17;

#[inline(always)]
pub const fn plic_priority_reg(src: u32) -> Option<u32> {
    if src < PLIC_MAX_SOURCE {
        Some(PLIC_PRIORITY_BASE + src * 4)
    } else {
        None
    }
}

#[inline(always)]
pub const fn plic_enable_reg(word_idx: u32) -> u32 {
    PLIC_ENABLE_BASE + word_idx * 4
}

#[inline(always)]
pub const fn plic_mask_reg(word_idx: u32) -> u32 {
    PLIC_MASK_BASE + word_idx * 4
}

#[inline(always)]
pub const fn plic_word_and_bit(src: u32) -> Option<(u32, u32)> {
    if src < PLIC_MAX_SOURCE {
        let hw_id = src + 1;
        Some((hw_id >> 5, 1u32 << (hw_id & 0x1F)))
    } else {
        None
    }
}

/// Zero-size stateless AN7581 PLIC driver operating over `MmioOps`.
#[derive(Copy, Clone, Debug, Default)]
pub struct An7581Plic;

impl An7581Plic {
    pub const fn new() -> Self {
        Self
    }

    /// Set this hart's PLIC priority threshold (`0..=31`).
    #[inline(always)]
    pub fn set_threshold<M: MmioOps>(&self, mmio: &M, threshold: u8) {
        mmio.write32(PLIC_THRESHOLD_REG, (threshold & PLIC_PRIORITY_MASK) as u32);
    }

    /// Set priority (`0..=31`) for 0-indexed interrupt source `src` (`0..192`).
    #[inline(always)]
    pub fn set_priority<M: MmioOps>(&self, mmio: &M, src: u32, prio: u8) -> bool {
        let Some(reg) = plic_priority_reg(src) else {
            return false;
        };
        mmio.write32(reg, (prio & PLIC_PRIORITY_MASK) as u32);
        true
    }

    /// Read priority (`0..=31`) for 0-indexed interrupt source `src` (`0..192`).
    #[inline(always)]
    pub fn get_priority<M: MmioOps>(&self, mmio: &M, src: u32) -> Option<u8> {
        let reg = plic_priority_reg(src)?;
        Some((mmio.read32(reg) & (PLIC_PRIORITY_MASK as u32)) as u8)
    }

    /// Enable 0-indexed interrupt source `src` (`0..192`) on the current hart.
    /// Clears mask bit in `PLIC_MASK_REG` then sets enable bit in `PLIC_ENABLE_REG`.
    #[inline(always)]
    pub fn enable<M: MmioOps>(&self, mmio: &M, src: u32) -> bool {
        let Some((word, bit)) = plic_word_and_bit(src) else {
            return false;
        };
        mmio.rmw32(plic_mask_reg(word), bit, 0);
        mmio.rmw32(plic_enable_reg(word), 0, bit);
        true
    }

    /// Disable 0-indexed interrupt source `src` (`0..192`) on the current hart.
    /// Sets mask bit in `PLIC_MASK_REG` then clears enable bit in `PLIC_ENABLE_REG`.
    #[inline(always)]
    pub fn disable<M: MmioOps>(&self, mmio: &M, src: u32) -> bool {
        let Some((word, bit)) = plic_word_and_bit(src) else {
            return false;
        };
        mmio.rmw32(plic_mask_reg(word), 0, bit);
        mmio.rmw32(plic_enable_reg(word), bit, 0);
        true
    }

    /// Per-hart PLIC initialization matching `npu_plic.c:plic_init`.
    pub fn init_hart<M: MmioOps>(&self, mmio: &M, threshold: u8) {
        self.set_threshold(mmio, threshold);
        let mut src = 0u32;
        while src < PLIC_MAX_SOURCE {
            self.disable(mmio, src);
            let prio = if src == 95 {
                PLIC_SRC95_PRIORITY
            } else {
                PLIC_DEFAULT_PRIORITY
            };
            let _ = self.set_priority(mmio, src, prio);
            src += 1;
        }
    }

    /// Claim the highest-priority pending interrupt; returns 0-indexed source (`0..192`).
    #[inline(always)]
    pub fn claim<M: MmioOps>(&self, mmio: &M) -> Option<u32> {
        let raw = mmio.read32(PLIC_CLAIM_REG) & 0x3FF;
        if raw == 0 || raw > PLIC_MAX_SOURCE {
            None
        } else {
            Some(raw - 1)
        }
    }

    /// Complete a previously claimed 0-indexed interrupt source (`0..192`).
    #[inline(always)]
    pub fn complete<M: MmioOps>(&self, mmio: &M, src: u32) -> bool {
        if src >= PLIC_MAX_SOURCE {
            return false;
        }
        mmio.write32(PLIC_CLAIM_REG, src + 1);
        true
    }

    /// Claim, invoke `handler(src)`, and unconditionally complete on `PLIC_CLAIM_REG`.
    #[inline(always)]
    pub fn dispatch_claimed<M: MmioOps, F: FnOnce(u32)>(&self, mmio: &M, handler: F) -> Option<u32> {
        let src = self.claim(mmio)?;
        handler(src);
        let _ = self.complete(mmio, src);
        Some(src)
    }
}

// ============================================================================
// AN7581 Hardware Timers (strictly 4 timers from npu_globals.c)
// ============================================================================

pub const NPU_TIMER0_BASE: u32 = 0x1EC1_0100;
pub const NPU_TIMER_CTRL_KEEP: u32 = 0x1E00_01EF;
pub const AN7581_TIMER_COUNT: usize = 4;

pub const PLL_CFG_REG: u32 = 0x1FA2_01FC;
pub const PLL_SEL_SHIFT: u32 = 8;

/// Precomputed `PLL_FREQ_TABLE[sel] / (div + 1)` for `sel in 0..4`, `div in 0..8`
/// (`PLL_FREQ_TABLE = {800, 750, 720, 600}` from `npu_timer.c`). Zero runtime `div`.
const PLL_CLK_LUT: [[u32; 8]; 4] = [
    [800, 400, 266, 200, 160, 133, 114, 100],
    [750, 375, 250, 187, 150, 125, 107, 93],
    [720, 360, 240, 180, 144, 120, 102, 90],
    [600, 300, 200, 150, 120, 100, 85, 75],
];

/// Descriptor for one AN7581 hardware timer (`npu_globals.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HwTimerDesc {
    pub id: u8,
    pub irq: u32,
    pub clr_bit: u8,
    pub enable_bit: u8,
    pub counter_reg: u32,
    pub reload_reg: u32,
}

/// Exact 4-timer hardware table on AN7581 (`npu_globals.c` under `#if defined(AN7581)`).
pub const AN7581_TIMERS: [HwTimerDesc; AN7581_TIMER_COUNT] = [
    HwTimerDesc {
        id: 0,
        irq: 18,
        clr_bit: 16,
        enable_bit: 0,
        counter_reg: 0x1EC1_0108,
        reload_reg: 0x1EC1_0104,
    },
    HwTimerDesc {
        id: 1,
        irq: 19,
        clr_bit: 17,
        enable_bit: 1,
        counter_reg: 0x1EC1_0110,
        reload_reg: 0x1EC1_010C,
    },
    HwTimerDesc {
        id: 2,
        irq: 20,
        clr_bit: 18,
        enable_bit: 2,
        counter_reg: 0x1EC1_0118,
        reload_reg: 0x1EC1_0114,
    },
    HwTimerDesc {
        id: 3,
        irq: 21,
        clr_bit: 21,
        enable_bit: 5,
        counter_reg: 0x1EC1_0130,
        reload_reg: 0x1EC1_012C,
    },
];

#[inline(always)]
pub const fn timer_desc(id: u8) -> Option<&'static HwTimerDesc> {
    match id {
        0 => Some(&AN7581_TIMERS[0]),
        1 => Some(&AN7581_TIMERS[1]),
        2 => Some(&AN7581_TIMERS[2]),
        3 => Some(&AN7581_TIMERS[3]),
        _ => None,
    }
}

#[inline(always)]
pub const fn timer_by_irq(irq: u32) -> Option<&'static HwTimerDesc> {
    match irq {
        18 => Some(&AN7581_TIMERS[0]),
        19 => Some(&AN7581_TIMERS[1]),
        20 => Some(&AN7581_TIMERS[2]),
        21 => Some(&AN7581_TIMERS[3]),
        _ => None,
    }
}

#[inline(always)]
pub const fn timer_clr_bit_by_irq(irq: u32) -> Option<u8> {
    match timer_by_irq(irq) {
        Some(t) => Some(t.clr_bit),
        None => None,
    }
}

/// Zero-size stateless AN7581 4-Timer driver operating over `MmioOps`.
#[derive(Copy, Clone, Debug, Default)]
pub struct An7581Timer;

impl An7581Timer {
    pub const fn new() -> Self {
        Self
    }

    /// Read CPU clock in MHz (`npu_timer.c:cpu_clock_get`, zero runtime `div`).
    #[inline(always)]
    pub fn cpu_clock_mhz<M: MmioOps>(&self, mmio: &M, sim_mode: bool) -> u32 {
        if sim_mode {
            return 100;
        }
        let cfg = mmio.read32(PLL_CFG_REG);
        let sel = ((cfg >> PLL_SEL_SHIFT) & 3) as usize;
        let div = (cfg & 7) as usize;
        PLL_CLK_LUT[sel][div]
    }

    /// Read timer bus clock (`cpu_clock_get() >> 2`, or 25 MHz in sim mode).
    #[inline(always)]
    pub fn cpu_clock_div4_mhz<M: MmioOps>(&self, mmio: &M, sim_mode: bool) -> u32 {
        if sim_mode {
            25
        } else {
            self.cpu_clock_mhz(mmio, false) >> 2
        }
    }

    /// Initialize or disable one of the 4 AN7581 timers (`npu_timer.c:timer_init`).
    ///
    /// On AN7581, reload = `period * cpu_clock_div4 * 1000 / 100 == period * cpu_clock_div4 * 10`.
    pub fn init<M: MmioOps>(&self, mmio: &M, id: u8, enable: bool, period: u32, sim_mode: bool) -> bool {
        let Some(desc) = timer_desc(id) else {
            return false;
        };
        let en_mask = 1u32 << desc.enable_bit;
        if !enable {
            mmio.rmw32(NPU_TIMER0_BASE, en_mask, 0);
            return true;
        }
        let reload = period
            .wrapping_mul(self.cpu_clock_div4_mhz(mmio, sim_mode))
            .wrapping_mul(10);
        mmio.write32(desc.reload_reg, reload);
        mmio.rmw32(NPU_TIMER0_BASE, 0, en_mask);
        true
    }

    /// Arm a timer with an exact raw reload tick count (clamped `>= 1`, e.g. Hart 6 Timer 1 watchdog).
    pub fn arm_raw<M: MmioOps>(&self, mmio: &M, id: u8, reload_ticks: u32) -> bool {
        let Some(desc) = timer_desc(id) else {
            return false;
        };
        let ticks = if reload_ticks == 0 { 1 } else { reload_ticks };
        let en_mask = 1u32 << desc.enable_bit;
        let clr_mask = 1u32 << desc.clr_bit;
        let prev = mmio.read32(NPU_TIMER0_BASE);
        mmio.write32(NPU_TIMER0_BASE, (prev & NPU_TIMER_CTRL_KEEP & !en_mask) | clr_mask);
        mmio.write32(desc.reload_reg, ticks);
        let cur = mmio.read32(NPU_TIMER0_BASE);
        mmio.write32(NPU_TIMER0_BASE, (cur & NPU_TIMER_CTRL_KEEP) | en_mask);
        true
    }

    /// Arm a timer with explicit MMIO ordering fences between reload and enable
    /// (matches `ClankerNPU/npu_op.c:op_timer1_arm`).
    pub fn arm_raw_fenced<H: MmioOps + npu_hal_iface::CacheOps>(
        &self,
        hal: &H,
        id: u8,
        reload_ticks: u32,
    ) -> bool {
        let Some(desc) = timer_desc(id) else {
            return false;
        };
        let ticks = if reload_ticks == 0 { 1 } else { reload_ticks };
        let en_mask = 1u32 << desc.enable_bit;
        let clr_mask = 1u32 << desc.clr_bit;
        let prev = hal.read32(NPU_TIMER0_BASE);
        hal.write32(NPU_TIMER0_BASE, (prev & NPU_TIMER_CTRL_KEEP & !en_mask) | clr_mask);
        hal.write32(desc.reload_reg, ticks);
        hal.fence_rw();
        let cur = hal.read32(NPU_TIMER0_BASE);
        hal.write32(NPU_TIMER0_BASE, (cur & NPU_TIMER_CTRL_KEEP) | en_mask);
        hal.fence_rw();
        true
    }

    /// Stop a timer and clear any pending interrupt bit.
    pub fn stop_clear<M: MmioOps>(&self, mmio: &M, id: u8) -> bool {
        let Some(desc) = timer_desc(id) else {
            return false;
        };
        let en_mask = 1u32 << desc.enable_bit;
        let clr_mask = 1u32 << desc.clr_bit;
        let prev = mmio.read32(NPU_TIMER0_BASE);
        mmio.write32(NPU_TIMER0_BASE, (prev & NPU_TIMER_CTRL_KEEP & !en_mask) | clr_mask);
        true
    }

    /// Acknowledge a timer IRQ in `NPU_TIMER0_BASE` (`npu_timer.c:timer_isr`).
    #[inline(always)]
    pub fn ack_irq<M: MmioOps>(&self, mmio: &M, irq: u32) -> bool {
        let Some(clr_bit) = timer_clr_bit_by_irq(irq) else {
            return false;
        };
        let prev = mmio.read32(NPU_TIMER0_BASE);
        mmio.write32(NPU_TIMER0_BASE, (prev & NPU_TIMER_CTRL_KEEP) | (1u32 << clr_bit));
        true
    }

    /// Read the live counter register of one of the 4 AN7581 timers.
    #[inline(always)]
    pub fn read_counter<M: MmioOps>(&self, mmio: &M, id: u8) -> Option<u32> {
        let desc = timer_desc(id)?;
        Some(mmio.read32(desc.counter_reg))
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    use super::*;

    struct MockMmio {
        regs: RefCell<BTreeMap<u32, u32>>,
        writes: RefCell<Vec<(u32, u32)>>,
    }

    impl MockMmio {
        fn new() -> Self {
            Self {
                regs: RefCell::new(BTreeMap::new()),
                writes: RefCell::new(Vec::new()),
            }
        }
        fn set(&self, addr: u32, val: u32) {
            self.regs.borrow_mut().insert(addr, val);
        }
        fn get(&self, addr: u32) -> u32 {
            *self.regs.borrow().get(&addr).unwrap_or(&0)
        }
    }

    impl MmioOps for MockMmio {
        fn read32(&self, addr: u32) -> u32 {
            self.get(addr)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.regs.borrow_mut().insert(addr, val);
            self.writes.borrow_mut().push((addr, val));
        }
    }

    #[test]
    fn an7581_four_timer_table_exact_match() {
        assert_eq!(AN7581_TIMERS.len(), 4);
        let expected_irq = [18u32, 19, 20, 21];
        let expected_clr = [16u8, 17, 18, 21];
        let expected_bit = [0u8, 1, 2, 5];
        let expected_cnt = [0x1EC1_0108u32, 0x1EC1_0110, 0x1EC1_0118, 0x1EC1_0130];
        let expected_rld = [0x1EC1_0104u32, 0x1EC1_010C, 0x1EC1_0114, 0x1EC1_012C];

        for i in 0..4 {
            let t = timer_desc(i as u8).unwrap();
            assert_eq!(t.irq, expected_irq[i]);
            assert_eq!(t.clr_bit, expected_clr[i]);
            assert_eq!(t.enable_bit, expected_bit[i]);
            assert_eq!(t.counter_reg, expected_cnt[i]);
            assert_eq!(t.reload_reg, expected_rld[i]);
            assert_eq!(timer_clr_bit_by_irq(expected_irq[i]), Some(expected_clr[i]));
        }
        assert!(timer_desc(4).is_none());
        assert!(timer_by_irq(52).is_none());
        assert!(timer_by_irq(24).is_none());
    }

    #[test]
    fn plic_enable_priority_claim_complete_sim() {
        let mmio = MockMmio::new();
        let plic = An7581Plic::new();

        plic.init_hart(&mmio, 3);
        assert_eq!(mmio.get(PLIC_THRESHOLD_REG), 3);
        assert_eq!(plic.get_priority(&mmio, 95), Some(17));
        assert_eq!(plic.get_priority(&mmio, 19), Some(16));
        assert_eq!(plic.get_priority(&mmio, 192), None);

        // Enable src 19 (Timer 1): hw_id = 20 -> word 0, bit 20
        assert!(plic.enable(&mmio, 19));
        assert_eq!(mmio.get(plic_enable_reg(0)) & (1 << 20), 1 << 20);
        assert_eq!(mmio.get(plic_mask_reg(0)) & (1 << 20), 0);

        // Disable src 19
        assert!(plic.disable(&mmio, 19));
        assert_eq!(mmio.get(plic_enable_reg(0)) & (1 << 20), 0);
        assert_eq!(mmio.get(plic_mask_reg(0)) & (1 << 20), 1 << 20);

        // Out-of-range source rejected
        assert!(!plic.enable(&mmio, 192));
        assert!(!plic.set_priority(&mmio, 192, 5));
        assert!(!plic.complete(&mmio, 192));

        // Claim & complete roundtrip (HW claims src+1 = 20 -> SW src 19)
        mmio.set(PLIC_CLAIM_REG, 20);
        let mut seen = None;
        let dispatched = plic.dispatch_claimed(&mmio, |src| seen = Some(src));
        assert_eq!(dispatched, Some(19));
        assert_eq!(seen, Some(19));
        assert_eq!(mmio.writes.borrow().last().copied(), Some((PLIC_CLAIM_REG, 20)));

        // Spurious claim 0 returns None without completing
        mmio.set(PLIC_CLAIM_REG, 0);
        assert_eq!(plic.claim(&mmio), None);
    }

    #[test]
    fn timer_init_ack_and_pll_clock_sim() {
        let mmio = MockMmio::new();
        let timer = An7581Timer::new();

        // PLL sel=0 (800 MHz), div=0 (/1) -> 800 MHz, div4 = 200 MHz
        mmio.set(PLL_CFG_REG, 0);
        assert_eq!(timer.cpu_clock_mhz(&mmio, false), 800);
        assert_eq!(timer.cpu_clock_div4_mhz(&mmio, false), 200);
        assert_eq!(timer.cpu_clock_div4_mhz(&mmio, true), 25);

        // Timer 0 init with period=10 -> reload = 10 * 200 * 10 = 20000, bit 0 set
        assert!(timer.init(&mmio, 0, true, 10, false));
        assert_eq!(mmio.get(0x1EC1_0104), 20_000);
        assert_eq!(mmio.get(NPU_TIMER0_BASE) & 1, 1);

        // Ack Timer 3 (irq 21 -> clr_bit 21) preserves NPU_TIMER_CTRL_KEEP bits
        mmio.set(NPU_TIMER0_BASE, 0xFFFF_FFFF);
        assert!(timer.ack_irq(&mmio, 21));
        assert_eq!(mmio.get(NPU_TIMER0_BASE), NPU_TIMER_CTRL_KEEP | (1u32 << 21));
        assert!(!timer.ack_irq(&mmio, 52));

        // Counter read
        mmio.set(0x1EC1_0130, 0xDEAD_BEEF);
        assert_eq!(timer.read_counter(&mmio, 3), Some(0xDEAD_BEEF));
        assert_eq!(timer.read_counter(&mmio, 4), None);
    }

    #[test]
    fn timer_arm_raw_fenced_orders_reload_before_enable() {
        struct FencedMmio {
            inner: MockMmio,
            ops: core::cell::RefCell<Vec<(u32, u32)>>,
        }
        impl MmioOps for FencedMmio {
            fn read32(&self, addr: u32) -> u32 {
                self.inner.read32(addr)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.inner.write32(addr, val);
                self.ops.borrow_mut().push((addr, val));
            }
        }
        impl npu_hal_iface::CacheOps for FencedMmio {
            fn fence_rw(&self) {
                self.ops.borrow_mut().push((0xFFFF_FFFF, 0));
            }
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        }

        let hal = FencedMmio {
            inner: MockMmio::new(),
            ops: core::cell::RefCell::new(Vec::new()),
        };
        let timer = An7581Timer::new();
        assert!(timer.arm_raw_fenced(&hal, 1, 0));
        let ops = hal.ops.borrow();
        // Expect: stop/clear ctrl -> reload(1) -> fence -> enable ctrl -> fence
        assert_eq!(ops.len(), 5);
        assert_eq!(ops[0].0, NPU_TIMER0_BASE);
        assert_eq!(ops[1], (0x1EC1_010C, 1));
        assert_eq!(ops[2], (0xFFFF_FFFF, 0));
        assert_eq!(ops[3].0, NPU_TIMER0_BASE);
        assert_ne!(ops[3].1 & (1 << 1), 0);
        assert_eq!(ops[4], (0xFFFF_FFFF, 0));
        assert!(!timer.arm_raw_fenced(&hal, 4, 100));
    }
}
