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

    /// Lock-free, zero-RMW timer IRQ acknowledge (`S305-F05` race-free single write).
    ///
    /// `NPU_TIMER0_BASE` low bits `[5:0]` are RW enable bits preserved via the caller's
    /// static `ctrl_keep` mask (masked with `NPU_TIMER_CTRL_KEEP`), while high bits
    /// `[21:16]` are W1C interrupt-clear bits (writing 0 is a hardware no-op).
    /// Performs a single `write32` with zero `read32` and zero `HW_MUTEX`, making
    /// concurrent control-hart timer acks 100% commutative and race-free.
    ///
    /// Hard-rejects `Timer 1` (`AOT_SANDBOX_TIMER_ID`, `irq = 19`) so control-hart
    /// stateless acks can never clear or interfere with Hart 6 AOT watchdog interrupts.
    #[inline(always)]
    pub fn ack_irq_stateless<M: MmioOps>(&self, mmio: &M, ctrl_keep: u32, irq: u32) -> bool {
        if irq == AN7581_TIMERS[AOT_SANDBOX_TIMER_ID as usize].irq {
            return false;
        }
        let Some(clr_bit) = timer_clr_bit_by_irq(irq) else {
            return false;
        };
        mmio.write32(NPU_TIMER0_BASE, (ctrl_keep & NPU_TIMER_CTRL_KEEP) | (1u32 << clr_bit));
        true
    }

    /// Read the live counter register of one of the 4 AN7581 timers.
    #[inline(always)]
    pub fn read_counter<M: MmioOps>(&self, mmio: &M, id: u8) -> Option<u32> {
        let desc = timer_desc(id)?;
        Some(mmio.read32(desc.counter_reg))
    }
}

// ============================================================================
// Control-Hart PLIC x wfi Policy & Ownership Table (CANON-075 / S305-F05)
// ============================================================================

/// Control-hart orthogonal timer ownership (`S305-F05` hard isolation):
/// - Hart 0 -> Timer 0 (`irq = 18`, `clr_bit = 16`, `enable_bit = 0`)
/// - AOT Sandbox -> Timer 1 (`irq = 19`, `clr_bit = 17`, `enable_bit = 1`, RESERVED)
/// - Hart 7 -> Timer 2 (`irq = 20`, `clr_bit = 18`, `enable_bit = 2`)
/// - Hart 6 (`!op_active` only) -> Timer 3 (`irq = 21`, `clr_bit = 21`, `enable_bit = 5`)
pub const CTRL_HART0_TIMER_ID: u8 = 0;
pub const AOT_SANDBOX_TIMER_ID: u8 = 1;
pub const CTRL_HART7_TIMER_ID: u8 = 2;
pub const CTRL_HART6_IDLE_TIMER_ID: u8 = 3;

/// Default static control-hart timer enable mask (`Timer 0 | Timer 2 | Timer 3`).
/// Deliberately omits `Timer 1` (`enable_bit = 1`), preserving AOT sandbox isolation.
pub const CTRL_TIMER_ENABLE_MASK_NO_AOT: u32 =
    (1u32 << AN7581_TIMERS[CTRL_HART0_TIMER_ID as usize].enable_bit)
        | (1u32 << AN7581_TIMERS[CTRL_HART7_TIMER_ID as usize].enable_bit)
        | (1u32 << AN7581_TIMERS[CTRL_HART6_IDLE_TIMER_ID as usize].enable_bit);

/// Upper bound on PLIC claims drained per `ctrl_hart_wfi_cycle` wakeup
/// (prevents unbounded spurious-interrupt spin loops).
pub const CTRL_WFI_MAX_DRAIN_CLAIMS: u32 = 4;

const _: () = {
    let t0 = &AN7581_TIMERS[CTRL_HART0_TIMER_ID as usize];
    let t1 = &AN7581_TIMERS[AOT_SANDBOX_TIMER_ID as usize];
    let t2 = &AN7581_TIMERS[CTRL_HART7_TIMER_ID as usize];
    let t3 = &AN7581_TIMERS[CTRL_HART6_IDLE_TIMER_ID as usize];
    assert!(CTRL_HART0_TIMER_ID != AOT_SANDBOX_TIMER_ID);
    assert!(CTRL_HART7_TIMER_ID != AOT_SANDBOX_TIMER_ID);
    assert!(CTRL_HART6_IDLE_TIMER_ID != AOT_SANDBOX_TIMER_ID);
    assert!(t0.irq != t1.irq && t2.irq != t1.irq && t3.irq != t1.irq);
    assert!(t0.clr_bit != t1.clr_bit && t2.clr_bit != t1.clr_bit && t3.clr_bit != t1.clr_bit);
    assert!(
        (NPU_TIMER_CTRL_KEEP
            & ((1u32 << t0.clr_bit)
                | (1u32 << t1.clr_bit)
                | (1u32 << t2.clr_bit)
                | (1u32 << t3.clr_bit)))
            == 0
    );
    assert!((CTRL_TIMER_ENABLE_MASK_NO_AOT & (1u32 << t1.enable_bit)) == 0);
};

/// Return the orthogonal idle-wakeup hardware timer owned by `hart_id`, or `None`
/// if the hart must stay on pure polling (data-plane Harts `1..=5`, invalid harts
/// `>= 8`, or Hart 6 while an AOT operator is active).
///
/// `Timer 1` (`AOT_SANDBOX_TIMER_ID`) is permanently reserved for Hart 6 AOT
/// watchdog isolation and is never returned.
#[inline(always)]
pub const fn ctrl_hart_idle_timer(
    hart_id: u8,
    hart6_op_active: bool,
) -> Option<&'static HwTimerDesc> {
    match hart_id {
        0 => Some(&AN7581_TIMERS[CTRL_HART0_TIMER_ID as usize]),
        7 => Some(&AN7581_TIMERS[CTRL_HART7_TIMER_ID as usize]),
        6 if !hart6_op_active => Some(&AN7581_TIMERS[CTRL_HART6_IDLE_TIMER_ID as usize]),
        _ => None,
    }
}

/// Strict 3-step PLIC + Timer wakeup completion (`S3-16 §2.1` contract):
///
/// 1. If `src` belongs to an AN7581 hardware timer (`irq ∈ {18, 19, 20, 21}`),
///    acknowledge it via `ack_irq_stateless` (when `stateless_ctrl_keep` is `Some`)
///    or `ack_irq` (when `None`).
/// 2. Execute `hal.fence_rw()` so the timer W1C write completes before PLIC release.
/// 3. Complete `src` on `PLIC_CLAIM_REG` via `plic.complete(hal, src)`.
#[inline(always)]
pub fn ack_timer_fence_complete<H: MmioOps + npu_hal_iface::CacheOps>(
    plic: &An7581Plic,
    timer: &An7581Timer,
    hal: &H,
    src: u32,
    stateless_ctrl_keep: Option<u32>,
) -> bool {
    if src >= PLIC_MAX_SOURCE {
        return false;
    }
    if timer_by_irq(src).is_some() {
        match stateless_ctrl_keep {
            Some(ctrl_keep) => {
                let _ = timer.ack_irq_stateless(hal, ctrl_keep, src);
            }
            None => {
                let _ = timer.ack_irq(hal, src);
            }
        }
    }
    hal.fence_rw();
    plic.complete(hal, src)
}

/// Pure-safe control-hart `PLIC x wfi` sleep/wakeup cycle (`CANON-075` / `S305-F05`).
///
/// - Validates `ctrl_hart_idle_timer(hart_id, hart6_op_active)`; returns `None`
///   immediately without calling `wait_fn` if the hart is ineligible.
/// - Invokes `wait_fn()` (on RV32IMC: `boot::cpu_wfi_meie_masked`).
/// - Executes `hal.fence_rw()` on wakeup (acquire barrier paired with Hart 6's release
///   when publishing `HART6_AOT_ACTIVE`) and re-checks `is_aot_active()` before every
///   stateless `NPU_TIMER0_BASE` write: if AOT became active while this control hart
///   was asleep, `effective_keep` ORs in `Timer 1`'s `enable_bit` so the single-write
///   ack never clears Hart 6's AOT watchdog enable bit (closes TOCTOU race with zero
///   RMW, zero `RV32A`, and zero `HW_MUTEX`).
/// - Drains up to `CTRL_WFI_MAX_DRAIN_CLAIMS` (`4`) pending PLIC sources using the
///   strict 3-step `ack_timer_fence_complete` sequence. Never acknowledges `Timer 1`
///   (`irq = 19`) from control-hart idle sleep.
/// - Returns the first claimed interrupt source (`Some(src)`), or `None` on spurious wakeup.
#[inline(always)]
pub fn ctrl_hart_wfi_cycle<H, FWait, FActive>(
    plic: &An7581Plic,
    timer: &An7581Timer,
    hal: &H,
    hart_id: u8,
    hart6_op_active: bool,
    ctrl_keep: u32,
    wait_fn: FWait,
    is_aot_active: FActive,
) -> Option<u32>
where
    H: MmioOps + npu_hal_iface::CacheOps,
    FWait: FnOnce(),
    FActive: Fn() -> bool,
{
    let _idle_timer = ctrl_hart_idle_timer(hart_id, hart6_op_active)?;
    wait_fn();
    // Acquire barrier paired with Hart 6's release fence_rw() after publishing HART6_AOT_ACTIVE.
    hal.fence_rw();

    let t1 = &AN7581_TIMERS[AOT_SANDBOX_TIMER_ID as usize];
    let t1_enable_bit = 1u32 << t1.enable_bit;
    let mut first_src: Option<u32> = None;
    let mut drained = 0u32;
    while drained < CTRL_WFI_MAX_DRAIN_CLAIMS {
        let Some(src) = plic.claim(hal) else {
            break;
        };
        if first_src.is_none() {
            first_src = Some(src);
        }
        if src == t1.irq {
            hal.fence_rw();
            let _ = plic.complete(hal, src);
        } else {
            let effective_keep = if is_aot_active() {
                ctrl_keep | t1_enable_bit
            } else {
                ctrl_keep
            };
            let _ = ack_timer_fence_complete(plic, timer, hal, src, Some(effective_keep));
        }
        drained += 1;
    }
    first_src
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

    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    enum TraceOp {
        Read(u32),
        Write(u32, u32),
        Fence,
    }

    struct FencedTraceMmio {
        regs: RefCell<BTreeMap<u32, u32>>,
        claim_queue: RefCell<Vec<u32>>,
        ops: RefCell<Vec<TraceOp>>,
    }

    impl FencedTraceMmio {
        fn new() -> Self {
            Self {
                regs: RefCell::new(BTreeMap::new()),
                claim_queue: RefCell::new(Vec::new()),
                ops: RefCell::new(Vec::new()),
            }
        }
        fn push_claims(&self, claims: &[u32]) {
            let mut q = self.claim_queue.borrow_mut();
            for &c in claims.iter().rev() {
                q.push(c);
            }
        }
    }

    impl MmioOps for FencedTraceMmio {
        fn read32(&self, addr: u32) -> u32 {
            self.ops.borrow_mut().push(TraceOp::Read(addr));
            if addr == PLIC_CLAIM_REG {
                if let Some(v) = self.claim_queue.borrow_mut().pop() {
                    return v;
                }
            }
            *self.regs.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.ops.borrow_mut().push(TraceOp::Write(addr, val));
            self.regs.borrow_mut().insert(addr, val);
        }
    }

    impl npu_hal_iface::CacheOps for FencedTraceMmio {
        fn fence_rw(&self) {
            self.ops.borrow_mut().push(TraceOp::Fence);
        }
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    #[test]
    fn ack_irq_stateless_zero_read_zero_rmw_and_single_clr_bit() {
        let hal = FencedTraceMmio::new();
        let timer = An7581Timer::new();
        // Dirty ctrl_keep with all W1C bits set: mask must strip them so only clr_bit=16 is written.
        let dirty_keep = 0xFFFF_FFFF;
        assert!(timer.ack_irq_stateless(&hal, dirty_keep, 18));
        let ops = hal.ops.borrow();
        assert_eq!(ops.len(), 1);
        assert_eq!(
            ops[0],
            TraceOp::Write(NPU_TIMER0_BASE, NPU_TIMER_CTRL_KEEP | (1u32 << 16))
        );
        // Zero reads performed
        assert!(!ops.iter().any(|op| matches!(op, TraceOp::Read(_))));
        drop(ops);
        // Reject non-timer IRQ and reserved AOT Timer 1 (irq = 19) without any MMIO
        hal.ops.borrow_mut().clear();
        assert!(!timer.ack_irq_stateless(&hal, CTRL_TIMER_ENABLE_MASK_NO_AOT, 14));
        assert!(!timer.ack_irq_stateless(&hal, CTRL_TIMER_ENABLE_MASK_NO_AOT, 19));
        assert!(hal.ops.borrow().is_empty());
    }

    #[test]
    fn ack_timer_fence_complete_enforces_strict_three_step_order() {
        let hal = FencedTraceMmio::new();
        let plic = An7581Plic::new();
        let timer = An7581Timer::new();
        let keep = CTRL_TIMER_ENABLE_MASK_NO_AOT;

        // Timer 2 (irq = 20, clr_bit = 18): must execute ack_timer -> fence_rw -> plic.complete(21)
        assert!(ack_timer_fence_complete(&plic, &timer, &hal, 20, Some(keep)));
        let ops = hal.ops.borrow();
        assert_eq!(
            ops.as_slice(),
            &[
                TraceOp::Write(NPU_TIMER0_BASE, (keep & NPU_TIMER_CTRL_KEEP) | (1u32 << 18)),
                TraceOp::Fence,
                TraceOp::Write(PLIC_CLAIM_REG, 21),
            ]
        );
        drop(ops);

        // Out-of-range source rejected without touching MMIO
        hal.ops.borrow_mut().clear();
        assert!(!ack_timer_fence_complete(&plic, &timer, &hal, PLIC_MAX_SOURCE, Some(keep)));
        assert!(hal.ops.borrow().is_empty());
    }

    #[test]
    fn ctrl_hart_idle_timer_enforces_s305_f05_orthogonal_isolation() {
        // Control harts own orthogonal timers 0, 2, 3 (never Timer 1)
        assert_eq!(ctrl_hart_idle_timer(0, false).map(|t| (t.id, t.irq)), Some((0, 18)));
        assert_eq!(ctrl_hart_idle_timer(0, true).map(|t| (t.id, t.irq)), Some((0, 18)));
        assert_eq!(ctrl_hart_idle_timer(7, false).map(|t| (t.id, t.irq)), Some((2, 20)));
        assert_eq!(ctrl_hart_idle_timer(7, true).map(|t| (t.id, t.irq)), Some((2, 20)));
        assert_eq!(ctrl_hart_idle_timer(6, false).map(|t| (t.id, t.irq)), Some((3, 21)));
        // Hart 6 while AOT active -> None (fail-open polling, zero Timer 1 interference)
        assert_eq!(ctrl_hart_idle_timer(6, true), None);
        // Data-plane Harts 1..=5 and invalid harts >= 8 -> None
        for h in 1..=5u8 {
            assert_eq!(ctrl_hart_idle_timer(h, false), None);
            assert_eq!(ctrl_hart_idle_timer(h, true), None);
        }
        assert_eq!(ctrl_hart_idle_timer(8, false), None);
        assert_eq!(ctrl_hart_idle_timer(255, false), None);
        // Timer 1 (AOT_SANDBOX_TIMER_ID) is never selected for any hart/state
        for h in 0..=8u8 {
            for active in [false, true] {
                if let Some(t) = ctrl_hart_idle_timer(h, active) {
                    assert_ne!(t.id, AOT_SANDBOX_TIMER_ID);
                }
            }
        }
    }

    #[test]
    fn ctrl_hart_wfi_cycle_drains_bounded_and_protects_aot_timer1() {
        let hal = FencedTraceMmio::new();
        let plic = An7581Plic::new();
        let timer = An7581Timer::new();
        let keep = CTRL_TIMER_ENABLE_MASK_NO_AOT;

        // 1. Ineligible hart (Hart 6 with AOT active or Hart 3 datapath) never calls wait_fn
        let mut waited = false;
        assert_eq!(
            ctrl_hart_wfi_cycle(&plic, &timer, &hal, 6, true, keep, || waited = true, || true),
            None
        );
        assert!(!waited);
        assert_eq!(
            ctrl_hart_wfi_cycle(&plic, &timer, &hal, 3, false, keep, || waited = true, || false),
            None
        );
        assert!(!waited);

        // 2. Hart 0 wakeup with Timer 0 (hw=19 -> src=18) then spurious Timer 1 (hw=20 -> src=19):
        //    Timer 0 gets stateless ack -> fence -> complete; Timer 1 is NEVER acked in NPU_TIMER0_BASE.
        hal.push_claims(&[19, 20, 0]);
        let mut waited_h0 = false;
        let first = ctrl_hart_wfi_cycle(
            &plic,
            &timer,
            &hal,
            0,
            false,
            keep,
            || waited_h0 = true,
            || false,
        );
        assert!(waited_h0);
        assert_eq!(first, Some(18));
        let ops = hal.ops.borrow();
        let t1_clr_mask = 1u32 << AN7581_TIMERS[AOT_SANDBOX_TIMER_ID as usize].clr_bit;
        assert!(!ops.iter().any(|op| matches!(op, TraceOp::Write(NPU_TIMER0_BASE, v) if (v & t1_clr_mask) != 0)));
        assert!(ops.contains(&TraceOp::Write(
            NPU_TIMER0_BASE,
            (keep & NPU_TIMER_CTRL_KEEP) | (1u32 << 16)
        )));
        assert!(ops.contains(&TraceOp::Write(PLIC_CLAIM_REG, 19)));
        assert!(ops.contains(&TraceOp::Write(PLIC_CLAIM_REG, 20)));
        drop(ops);

        // 3. Bounded drain caps at CTRL_WFI_MAX_DRAIN_CLAIMS (4) even under claim storm
        hal.ops.borrow_mut().clear();
        hal.push_claims(&[19, 19, 19, 19, 19, 19]);
        let _ = ctrl_hart_wfi_cycle(&plic, &timer, &hal, 0, false, keep, || {}, || false);
        let completes = hal
            .ops
            .borrow()
            .iter()
            .filter(|op| matches!(op, TraceOp::Write(PLIC_CLAIM_REG, _)))
            .count();
        assert_eq!(completes, CTRL_WFI_MAX_DRAIN_CLAIMS as usize);

        // 4. TOCTOU race regression: Hart 0 enters wfi with hart6_op_active=false,
        //    Hart 6 activates AOT (Timer 1 enable_bit=1) while Hart 0 is asleep.
        //    On wakeup, Hart 0 acks Timer 0 (irq=18) and MUST preserve Timer 1 enable_bit=1
        //    without setting Timer 1 clr_bit=17.
        hal.ops.borrow_mut().clear();
        hal.push_claims(&[19, 0]);
        let aot_live = core::cell::Cell::new(false);
        let got_toctou = ctrl_hart_wfi_cycle(
            &plic,
            &timer,
            &hal,
            0,
            false,
            keep,
            || aot_live.set(true),
            || aot_live.get(),
        );
        assert_eq!(got_toctou, Some(18));
        let t1_en_mask = 1u32 << AN7581_TIMERS[AOT_SANDBOX_TIMER_ID as usize].enable_bit;
        let expected_write = ((keep | t1_en_mask) & NPU_TIMER_CTRL_KEEP) | (1u32 << 16);
        let ops_toctou = hal.ops.borrow();
        assert!(ops_toctou.contains(&TraceOp::Write(NPU_TIMER0_BASE, expected_write)));
        assert_eq!(expected_write & t1_en_mask, t1_en_mask);
        assert_eq!(expected_write & t1_clr_mask, 0);
    }
}
