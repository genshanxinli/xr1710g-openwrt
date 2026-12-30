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
/// Preserved high control bits (`[28:25] = 0x1E00_0000`, including `WDT_EN = BIT(25)`)
/// inside `NPU_TIMER0_BASE` (`REG_WDT_TIMER_CTRL(0)`). Must be preserved verbatim when
/// set in hardware and NEVER forced on when clear (`W2-T07 M1`).
pub const NPU_TIMER_CTRL_HIGH_KEEP: u32 = NPU_TIMER_CTRL_KEEP & 0xFFFF_0000;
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

    /// Read the configured reload register of one of the 4 AN7581 timers.
    #[inline(always)]
    pub fn read_reload<M: MmioOps>(&self, mmio: &M, id: u8) -> Option<u32> {
        let desc = timer_desc(id)?;
        Some(mmio.read32(desc.reload_reg))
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

// ============================================================================
// W3-10 (CANON-077): Hart 3 x PLIC src=95 PPE->Wi-Fi RX Buf Event Wakeup Gate
// ============================================================================

/// PLIC 0-indexed source ID for `PPE->Wi-Fi` RX Buf FIFO wakeup on Hart 3 (`CANON-077`).
pub const PLIC_SRC_PPE_WIFI_BUF: u32 = 95;
/// Elevated PLIC priority for `PPE->Wi-Fi` RX Buf FIFO (`17 > PLIC_DEFAULT_PRIORITY = 16`).
pub const PLIC_PRIO_PPE_WIFI_BUF: u8 = PLIC_SRC95_PRIORITY;
/// Cold-boot default for Hart 3 `src=95` WFI gating: conservative Fail-Open polling.
pub const HART3_SRC95_DEFAULT_ENABLED: bool = false;

/// Outcome of one `Hart3PlicSrc95Gate::step_src95_wait_or_poll` decision step.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Hart3Src95Decision {
    /// `PPE_WIFI_BUF_CNT & 0xFFFF != 0`: drain immediately with zero WFI latency.
    DrainNow,
    /// Gate is disarmed or PLIC readback verification has not passed: 100% Fail-Open polling.
    FallbackPoll,
    /// Woke from WFI and claimed `PLIC_SRC_PPE_WIFI_BUF` (`src = 95`).
    WokeOnSrc95,
    /// Woke from WFI via Hart 0 periodic `Timer 0` (`src = 18`) timeout fallback (anti-hang).
    WokeTimeout,
    /// Woke from WFI without claiming `src = 95` or `src = 18` (spurious or unrelated interrupt).
    WokeSpurious,
}

/// Pure-safe Hart 3 `PLIC src=95` event wakeup gate (`CANON-077` / `IDEA-NPU-12` / `W3-M10`).
///
/// Cold-path only (`#[cold] #[inline(never)]`) so Hart 3's `H3_hot` steady-state
/// L1 I-Cache working set stays strictly untouched. Requires PLIC enable readback
/// verification (`src=95` and `Timer 0 irq=18` enabled, `Timer 1 irq=19` disabled)
/// before allowing WFI, and NEVER writes `NPU_TIMER0_BASE`.
#[derive(Copy, Clone, Debug, Default)]
pub struct Hart3PlicSrc95Gate {
    configured_verified: bool,
}

impl Hart3PlicSrc95Gate {
    pub const fn new() -> Self {
        Self {
            configured_verified: false,
        }
    }

    #[inline(always)]
    pub const fn is_configured_verified(&self) -> bool {
        self.configured_verified
    }

    /// Configure Hart 3's PLIC for `src=95 (prio 17)` and `Timer 0 irq=18 (prio 16)` timeout
    /// fallback while explicitly disabling Hart 6's reserved AOT watchdog `Timer 1 (src=19)`.
    /// Performs mandatory PLIC enable register readback verification (`W3-M10`); returns
    /// `true` ONLY when readback confirms `src=95` & `src=18` set and `src=19` clear.
    #[cold]
    #[inline(never)]
    pub fn configure_hart3_src95<M: MmioOps>(
        &mut self,
        plic: &An7581Plic,
        mmio: &M,
        threshold: u8,
    ) -> bool {
        self.configured_verified = false;
        plic.set_threshold(mmio, threshold);
        let t0_irq = AN7581_TIMERS[CTRL_HART0_TIMER_ID as usize].irq;
        let t1_irq = AN7581_TIMERS[AOT_SANDBOX_TIMER_ID as usize].irq;

        let t1_off = plic.disable(mmio, t1_irq);
        let prio95_ok = plic.set_priority(mmio, PLIC_SRC_PPE_WIFI_BUF, PLIC_PRIO_PPE_WIFI_BUF);
        let en95_ok = plic.enable(mmio, PLIC_SRC_PPE_WIFI_BUF);
        let prio18_ok = plic.set_priority(mmio, t0_irq, PLIC_DEFAULT_PRIORITY);
        let en18_ok = plic.enable(mmio, t0_irq);

        if !(t1_off && prio95_ok && en95_ok && prio18_ok && en18_ok) {
            return false;
        }

        // Mandatory PLIC enable readback verification: src=95 & src=18 set, src=19 clear.
        let (Some((w95, b95)), Some((w18, b18)), Some((w19, b19))) = (
            plic_word_and_bit(PLIC_SRC_PPE_WIFI_BUF),
            plic_word_and_bit(t0_irq),
            plic_word_and_bit(t1_irq),
        ) else {
            return false;
        };
        let en95_rb = (mmio.read32(plic_enable_reg(w95)) & b95) != 0;
        let en18_rb = (mmio.read32(plic_enable_reg(w18)) & b18) != 0;
        let en19_clear_rb = (mmio.read32(plic_enable_reg(w19)) & b19) == 0;
        let verified = en95_rb && en18_rb && en19_clear_rb;
        self.configured_verified = verified;
        verified
    }

    /// Execute one Hart 3 `src=95` event-wakeup or Fail-Open poll step:
    /// 1. `buf_cnt & 0xFFFF != 0` -> immediate `DrainNow` (zero WFI latency).
    /// 2. `!armed || !self.configured_verified` -> immediate `FallbackPoll` (100% Fail-Open).
    /// 3. `armed && self.configured_verified && (buf_cnt & 0xFFFF) == 0` -> `wait_fn()`,
    ///    `hal.fence_rw()`, then bounded (`<= CTRL_WFI_MAX_DRAIN_CLAIMS`) `plic.claim()` +
    ///    `plic.complete()` without ever touching `NPU_TIMER0_BASE` (never acks `Timer 1 irq=19`).
    #[cold]
    #[inline(never)]
    pub fn step_src95_wait_or_poll<H, FWait>(
        &self,
        plic: &An7581Plic,
        hal: &H,
        armed: bool,
        buf_cnt: u32,
        wait_fn: FWait,
    ) -> Hart3Src95Decision
    where
        H: MmioOps + npu_hal_iface::CacheOps,
        FWait: FnOnce(),
    {
        if (buf_cnt & 0xFFFF) != 0 {
            return Hart3Src95Decision::DrainNow;
        }
        if !armed || !self.configured_verified {
            return Hart3Src95Decision::FallbackPoll;
        }
        wait_fn();
        hal.fence_rw();

        let t0_irq = AN7581_TIMERS[CTRL_HART0_TIMER_ID as usize].irq;
        let mut saw_src95 = false;
        let mut saw_timeout = false;
        let mut drained = 0u32;
        while drained < CTRL_WFI_MAX_DRAIN_CLAIMS {
            let Some(src) = plic.claim(hal) else {
                break;
            };
            if src == PLIC_SRC_PPE_WIFI_BUF {
                saw_src95 = true;
            } else if src == t0_irq {
                saw_timeout = true;
            }
            // Never write `NPU_TIMER0_BASE` from Hart 3 (preserves Timer 0/1 race-free isolation).
            hal.fence_rw();
            let _ = plic.complete(hal, src);
            drained += 1;
        }
        if saw_src95 {
            Hart3Src95Decision::WokeOnSrc95
        } else if saw_timeout {
            Hart3Src95Decision::WokeTimeout
        } else {
            Hart3Src95Decision::WokeSpurious
        }
    }
}

// ============================================================================
// W3-12 (CANON-020): Bank A Timer 0/2/3 Primitives, MBQ8 Monitor & IDEA-EDGE-24
// ============================================================================

/// Nominal AN7581 Bank A timer bus clock (`800 MHz / 4 = 200 MHz`, `5 ns/tick`).
pub const BANK_A_TIMER_NOMINAL_MHZ: u32 = 200;
/// Nanoseconds per Bank A timer tick at nominal `200 MHz`.
pub const BANK_A_TIMER_NS_PER_TICK: u32 = 5;
/// `MBQ8` Host ack stale window (`> 3,000 ms` escalates to L3 diagnostic alert only).
pub const MBQ8_STALE_TIMEOUT_MS: u32 = 3_000;

/// Strict dual-lock default for experimental `IDEA-EDGE-24` micro-orchestrator:
/// permanently OFF on trunk (`GRILL-05 B` + `GRILL-07 B`, zero CSI, zero `DP_Arena`).
pub const IDEA_EDGE_24_MICRO_ORCH_DEFAULT: bool = false;

/// Compile-time/runtime dual-lock gate for `IDEA-EDGE-24`: permanently returns `false`
/// on trunk regardless of caller flags.
#[inline(always)]
pub const fn micro_orchestrator_allowed(_cfg_flag: bool, _csi_enabled: bool) -> bool {
    false
}

/// Canonical Bank A 4-Timer ownership allocation (`CANON-020` / `S305-F05`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BankATimerAllocation {
    /// Timer 0 (`irq=18`): Hart 0 heterogeneous heartbeat & MBQ8 liveness monitor.
    Hart0HeartbeatTimer0,
    /// Timer 1 (`irq=19`): Hart 6 AOT sandbox watchdog (PERMANENTLY RESERVED).
    AotSandboxWatchdogTimer1Reserved,
    /// Timer 2 (`irq=20`): Hart 7 `TR-471` sub-µs pacing & idle wakeup.
    Hart7Tr471PacingTimer2,
    /// Timer 3 (`irq=21`): Hart 6 idle wakeup (only while `!hart6_op_active`).
    Hart6IdleTimer3,
}

impl BankATimerAllocation {
    #[inline(always)]
    pub const fn timer_id(self) -> u8 {
        match self {
            Self::Hart0HeartbeatTimer0 => CTRL_HART0_TIMER_ID,
            Self::AotSandboxWatchdogTimer1Reserved => AOT_SANDBOX_TIMER_ID,
            Self::Hart7Tr471PacingTimer2 => CTRL_HART7_TIMER_ID,
            Self::Hart6IdleTimer3 => CTRL_HART6_IDLE_TIMER_ID,
        }
    }

    #[inline(always)]
    pub const fn desc(self) -> &'static HwTimerDesc {
        &AN7581_TIMERS[self.timer_id() as usize]
    }

    #[inline(always)]
    pub const fn is_reserved_aot(self) -> bool {
        matches!(self, Self::AotSandboxWatchdogTimer1Reserved)
    }

    #[inline(always)]
    pub const fn from_timer_id(id: u8) -> Option<Self> {
        match id {
            CTRL_HART0_TIMER_ID => Some(Self::Hart0HeartbeatTimer0),
            AOT_SANDBOX_TIMER_ID => Some(Self::AotSandboxWatchdogTimer1Reserved),
            CTRL_HART7_TIMER_ID => Some(Self::Hart7Tr471PacingTimer2),
            CTRL_HART6_IDLE_TIMER_ID => Some(Self::Hart6IdleTimer3),
            _ => None,
        }
    }
}

/// Zero-division millisecond-to-tick conversion (`clk_div4_mhz * 1000 * period_ms`, saturating).
#[inline(always)]
pub const fn timer_ticks_for_ms(clk_div4_mhz: u32, period_ms: u32) -> u32 {
    clk_div4_mhz.saturating_mul(1_000).saturating_mul(period_ms)
}

/// Zero-division microsecond-to-tick conversion for `Timer 2` Hart 7 `TR-471` pacing
/// (`clk_div4_mhz * period_us`, saturating, clamped `>= 1`).
#[inline(always)]
pub const fn timer_ticks_for_us(clk_div4_mhz: u32, period_us: u32) -> u32 {
    let ticks = clk_div4_mhz.saturating_mul(period_us);
    if ticks == 0 {
        1
    } else {
        ticks
    }
}

/// Liveness state reported by `Mbq8HeartbeatMonitor` (`CANON-020` / `IDEA-OPS-11`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Mbq8LivenessState {
    /// Host ack is within `MBQ8_STALE_TIMEOUT_MS` (or cold-boot grace window).
    Healthy,
    /// Host ack exceeded `MBQ8_STALE_TIMEOUT_MS`: L3 diagnostic alert raised,
    /// strictly Fail-Open (never triggers a hardware reset).
    L3CheckEscalated,
}

/// Pure-safe Hart 0 heterogeneous heartbeat & `MBQ8` stale-link monitor (`CANON-020`).
///
/// Uses `Timer 0` (`CTRL_HART0_TIMER_ID = 0`, `irq = 18`) as Hart 0's independent
/// hardware heartbeat source with zero `HW_MUTEX` and zero `Timer 1` contact.
/// Accumulates elapsed ticks with saturating `u32` arithmetic so 32-bit counter
/// wraparound can never clear an active stale-link condition.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Mbq8HeartbeatMonitor {
    pub heartbeat_seq: u32,
    pub last_ack_ticks: u32,
    pub miss_streak: u16,
    pub l3_alert_raised: bool,
    last_poll_ticks: u32,
    stale_elapsed_ticks: u32,
    stale_threshold_ticks: u32,
    timer0_last_cnt: u32,
    timer0_reload: u32,
    timer0_accum_ticks: u32,
    timer0_sampled: bool,
}

impl Mbq8HeartbeatMonitor {
    /// Create a monitor anchored at `initial_ticks` with tick clock `tick_mhz`
    /// (falls back to `BANK_A_TIMER_NOMINAL_MHZ = 200` if `tick_mhz == 0`).
    #[inline(always)]
    pub const fn new(tick_mhz: u32, initial_ticks: u32) -> Self {
        let eff_mhz = if tick_mhz == 0 {
            BANK_A_TIMER_NOMINAL_MHZ
        } else {
            tick_mhz
        };
        Self {
            heartbeat_seq: 0,
            last_ack_ticks: initial_ticks,
            miss_streak: 0,
            l3_alert_raised: false,
            last_poll_ticks: initial_ticks,
            stale_elapsed_ticks: 0,
            stale_threshold_ticks: timer_ticks_for_ms(eff_mhz, MBQ8_STALE_TIMEOUT_MS),
            timer0_last_cnt: 0,
            timer0_reload: 0,
            timer0_accum_ticks: initial_ticks,
            timer0_sampled: false,
        }
    }

    /// Hardware timer ID owned by Hart 0 (`CTRL_HART0_TIMER_ID = 0`, never `Timer 1`).
    #[inline(always)]
    pub const fn timer_id(&self) -> u8 {
        CTRL_HART0_TIMER_ID
    }

    /// Configured stale timeout threshold in ticks.
    #[inline(always)]
    pub const fn stale_threshold_ticks(&self) -> u32 {
        self.stale_threshold_ticks
    }

    /// Arm Hart 0's dedicated `Timer 0` (`irq = 18`) with `period_ms` at `clk_div4_mhz`.
    /// Strictly touches `Timer 0` only (zero `HW_MUTEX`, zero `Timer 1`).
    #[cold]
    #[inline(never)]
    pub fn arm_hart0_timer0<M: MmioOps>(
        &self,
        timer: &An7581Timer,
        mmio: &M,
        clk_div4_mhz: u32,
        period_ms: u32,
    ) -> bool {
        let ticks = timer_ticks_for_ms(clk_div4_mhz, period_ms);
        timer.arm_raw(mmio, CTRL_HART0_TIMER_ID, ticks)
    }

    /// Record a valid Host ack at `now_ticks`, clearing any L3 alert (100% self-healing).
    #[inline(always)]
    pub fn record_host_ack(&mut self, now_ticks: u32) {
        self.last_ack_ticks = now_ticks;
        self.last_poll_ticks = now_ticks;
        self.stale_elapsed_ticks = 0;
        self.miss_streak = 0;
        self.l3_alert_raised = false;
    }

    /// Sample Bank A `Timer 0` (`CTRL_HART0_TIMER_ID = 0`) countdown counter and accumulate
    /// monotonic elapsed ticks across reload wraparounds (`W3-M10` / `W3-M2`, replaces `mcycle`).
    /// Safely degrades to zero delta if `Timer 0` is un-armed (`counter == 0 && reload == 0`).
    #[inline(always)]
    pub fn sample_timer0_ticks<M: MmioOps>(&mut self, timer: &An7581Timer, mmio: &M) -> u32 {
        let cur = timer.read_counter(mmio, CTRL_HART0_TIMER_ID).unwrap_or(0);
        let reload = timer.read_reload(mmio, CTRL_HART0_TIMER_ID).unwrap_or(0);
        if cur == 0 && reload == 0 {
            return self.timer0_accum_ticks;
        }
        if !self.timer0_sampled {
            self.timer0_sampled = true;
            self.timer0_last_cnt = cur;
            self.timer0_reload = reload;
            return self.timer0_accum_ticks;
        }
        let delta = if self.timer0_last_cnt >= cur {
            self.timer0_last_cnt - cur
        } else {
            let r = if reload > 0 { reload } else { self.timer0_reload };
            self.timer0_last_cnt.saturating_add(r.saturating_sub(cur))
        };
        self.timer0_last_cnt = cur;
        if reload > 0 {
            self.timer0_reload = reload;
        }
        self.timer0_accum_ticks = self.timer0_accum_ticks.wrapping_add(delta);
        self.timer0_accum_ticks
    }

    /// Advance Hart 0's monotonic heartbeat using real hardware `Timer 0` ticks (never `mcycle`).
    #[inline(always)]
    pub fn poll_heartbeat_timer0<M: MmioOps>(
        &mut self,
        timer: &An7581Timer,
        mmio: &M,
        host_acked: bool,
    ) -> Mbq8LivenessState {
        let now_ticks = self.sample_timer0_ticks(timer, mmio);
        self.poll_heartbeat(now_ticks, host_acked)
    }

    /// Advance Hart 0's monotonic heartbeat and evaluate `MBQ8` liveness at `now_ticks`.
    /// Never triggers a hardware reset; strictly returns `L3CheckEscalated` when stale.
    #[inline(always)]
    pub fn poll_heartbeat(&mut self, now_ticks: u32, host_acked: bool) -> Mbq8LivenessState {
        self.heartbeat_seq = self.heartbeat_seq.wrapping_add(1);
        if host_acked {
            self.record_host_ack(now_ticks);
            return Mbq8LivenessState::Healthy;
        }
        let delta = now_ticks.wrapping_sub(self.last_poll_ticks);
        self.last_poll_ticks = now_ticks;
        self.stale_elapsed_ticks = self.stale_elapsed_ticks.saturating_add(delta);
        if self.stale_elapsed_ticks > self.stale_threshold_ticks {
            self.miss_streak = self.miss_streak.saturating_add(1);
            self.l3_alert_raised = true;
            Mbq8LivenessState::L3CheckEscalated
        } else {
            Mbq8LivenessState::Healthy
        }
    }
}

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
    assert!(NPU_TIMER_CTRL_HIGH_KEEP == 0x1E00_0000);
    assert!((NPU_TIMER_CTRL_HIGH_KEEP & (1u32 << 25)) != 0);
    assert!(
        (NPU_TIMER_CTRL_HIGH_KEEP
            & ((1u32 << t0.clr_bit)
                | (1u32 << t1.clr_bit)
                | (1u32 << t2.clr_bit)
                | (1u32 << t3.clr_bit)))
            == 0
    );
    // W3-10 (CANON-077): PLIC src=95 bounds, timer IRQ orthogonality, priority & cold-boot default
    assert!(PLIC_SRC_PPE_WIFI_BUF < PLIC_MAX_SOURCE);
    assert!(PLIC_SRC_PPE_WIFI_BUF != t0.irq);
    assert!(PLIC_SRC_PPE_WIFI_BUF != t1.irq);
    assert!(PLIC_SRC_PPE_WIFI_BUF != t2.irq);
    assert!(PLIC_SRC_PPE_WIFI_BUF != t3.irq);
    assert!(PLIC_PRIO_PPE_WIFI_BUF > PLIC_DEFAULT_PRIORITY);
    assert!(PLIC_PRIO_PPE_WIFI_BUF <= PLIC_PRIORITY_MASK);
    assert!(!HART3_SRC95_DEFAULT_ENABLED);
    // W3-12 (CANON-020): 200 MHz / 5 ns arithmetic & IDEA-EDGE-24 strict dual-lock OFF
    assert!(BANK_A_TIMER_NOMINAL_MHZ * BANK_A_TIMER_NS_PER_TICK == 1_000);
    assert!(timer_ticks_for_ms(BANK_A_TIMER_NOMINAL_MHZ, 1) == 200_000);
    assert!(timer_ticks_for_us(BANK_A_TIMER_NOMINAL_MHZ, 1) == 200);
    assert!(timer_ticks_for_us(BANK_A_TIMER_NOMINAL_MHZ, 0) == 1);
    assert!(!IDEA_EDGE_24_MICRO_ORCH_DEFAULT);
    assert!(!micro_orchestrator_allowed(false, false));
    assert!(!micro_orchestrator_allowed(true, false));
    assert!(!micro_orchestrator_allowed(false, true));
    assert!(!micro_orchestrator_allowed(true, true));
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

/// Configure a control hart's (`0`, `6`, `7`) own PLIC context for `PLIC x wfi` wakeup
/// on its dedicated Bank A timer (`0 -> irq=18`, `6 -> irq=21`, `7 -> irq=20`) while
/// explicitly disabling Hart 6's reserved AOT watchdog (`Timer 1 irq=19`).
///
/// Performs mandatory PLIC enable register readback verification (`W2-F04`):
/// returns `true` ONLY when readback confirms own timer IRQ is enabled AND `irq=19` is clear.
#[cold]
#[inline(never)]
pub fn configure_ctrl_hart_wfi_timer<M: MmioOps>(
    plic: &An7581Plic,
    mmio: &M,
    hart_id: u8,
    hart6_op_active: bool,
    threshold: u8,
) -> bool {
    let Some(own_timer) = ctrl_hart_idle_timer(hart_id, hart6_op_active) else {
        return false;
    };
    let t1_irq = AN7581_TIMERS[AOT_SANDBOX_TIMER_ID as usize].irq;
    plic.set_threshold(mmio, threshold);
    let t1_off = plic.disable(mmio, t1_irq);
    let prio_ok = plic.set_priority(mmio, own_timer.irq, PLIC_DEFAULT_PRIORITY);
    let en_ok = plic.enable(mmio, own_timer.irq);
    if !(t1_off && prio_ok && en_ok) {
        return false;
    }
    let (Some((w_own, b_own)), Some((w19, b19))) = (
        plic_word_and_bit(own_timer.irq),
        plic_word_and_bit(t1_irq),
    ) else {
        return false;
    };
    let own_rb = (mmio.read32(plic_enable_reg(w_own)) & b_own) != 0;
    let t1_clear_rb = (mmio.read32(plic_enable_reg(w19)) & b19) == 0;
    own_rb && t1_clear_rb
}

/// Snapshot preserved high control bits (`[28:25] = 0x1E00_0000`, including
/// `WDT_EN = BIT(25)`) from `NPU_TIMER0_BASE` and merge them with `base_keep`
/// (`W2-T07 M1`).
///
/// Low timer enable bits (`[15:0]`) come strictly from the caller's deterministic
/// `base_keep` (preventing concurrent RMW races on Timer 0/1/2/3 enables), while
/// high bits (`[28:25]`) track live hardware state (preserving active `WDT_EN`
/// without spuriously arming it when hardware has it disabled). Bus-fault sentinel
/// `u32::MAX` safely degrades to `0` for high bits.
#[inline(always)]
pub fn merge_timer_ctrl_high_keep<M: MmioOps>(mmio: &M, base_keep: u32) -> u32 {
    let raw = mmio.read32(NPU_TIMER0_BASE);
    let hw_high = if raw == u32::MAX {
        0
    } else {
        raw & NPU_TIMER_CTRL_HIGH_KEEP
    };
    (base_keep & NPU_TIMER_CTRL_KEEP) | hw_high
}

/// Stateless W1C acknowledge of Bank A `Timer 0` (`irq = 18`) performed solely by Hart 0
/// (`W3-M10`). Prevents level-interrupt storms when Hart 3 uses `Timer 0` as a read-only
/// WFI timeout fallback while keeping Hart 3 strictly off `NPU_TIMER0_BASE`.
///
/// Preserves live hardware high control bits (`NPU_TIMER_CTRL_HIGH_KEEP = 0x1E00_0000`,
/// including `WDT_EN = BIT(25)`) while keeping low timer enable bits strictly deterministic
/// (`W2-T07 M1`).
#[inline(always)]
pub fn ack_timer0_irq_stateless<H: MmioOps + npu_hal_iface::CacheOps>(
    timer: &An7581Timer,
    hal: &H,
    ctrl_keep: u32,
    is_aot_timer1_armed: bool,
) -> bool {
    let t0_irq = AN7581_TIMERS[CTRL_HART0_TIMER_ID as usize].irq;
    let t1_enable_bit = 1u32 << AN7581_TIMERS[AOT_SANDBOX_TIMER_ID as usize].enable_bit;
    let base_keep = if is_aot_timer1_armed {
        ctrl_keep | t1_enable_bit
    } else {
        ctrl_keep
    };
    let effective_keep = merge_timer_ctrl_high_keep(hal, base_keep);
    let ok = timer.ack_irq_stateless(hal, effective_keep, t0_irq);
    hal.fence_rw();
    ok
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
            // W2-T07 M2 defense-in-depth: idle WFI never writes NPU_TIMER0_BASE for
            // reserved AOT Timer 1 (irq=19), so disable src=19 on this hart's own PLIC
            // context before completing to prevent a permanent level-IRQ busy-spin.
            let _ = plic.disable(hal, src);
            hal.fence_rw();
            let _ = plic.complete(hal, src);
        } else {
            let base_keep = if is_aot_active() {
                ctrl_keep | t1_enable_bit
            } else {
                ctrl_keep
            };
            let effective_keep = merge_timer_ctrl_high_keep(hal, base_keep);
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

    #[test]
    fn w3_t06_hart3_plic_src95_gate_drain_wakeup_spurious_fail_open_and_timer1_isolation() {
        let hal = FencedTraceMmio::new();
        let plic = An7581Plic::new();
        let mut gate = Hart3PlicSrc95Gate::new();

        // 0a. Before configure_hart3_src95 readback verification: even armed=true MUST FallbackPoll!
        assert!(!gate.is_configured_verified());
        let mut pre_wait = false;
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, true, 0, || pre_wait = true),
            Hart3Src95Decision::FallbackPoll
        );
        assert!(!pre_wait);

        // 0b. Configure Hart 3 PLIC for src=95 (prio 17) + Timer 0 src=18 (prio 16), Timer 1 src=19 disabled
        assert!(!HART3_SRC95_DEFAULT_ENABLED);
        assert!(gate.configure_hart3_src95(&plic, &hal, 0));
        assert!(gate.is_configured_verified());
        assert_eq!(plic.get_priority(&hal, PLIC_SRC_PPE_WIFI_BUF), Some(17));
        assert_eq!(plic.get_priority(&hal, 18), Some(PLIC_DEFAULT_PRIORITY));
        let (w95, b95) = plic_word_and_bit(PLIC_SRC_PPE_WIFI_BUF).unwrap();
        assert_eq!(hal.read32(plic_enable_reg(w95)) & b95, b95);
        assert_eq!(hal.read32(plic_mask_reg(w95)) & b95, 0);
        let (w18, b18) = plic_word_and_bit(18).unwrap();
        assert_eq!(hal.read32(plic_enable_reg(w18)) & b18, b18);
        assert_eq!(hal.read32(plic_mask_reg(w18)) & b18, 0);
        let (w19, b19) = plic_word_and_bit(19).unwrap();
        assert_eq!(hal.read32(plic_enable_reg(w19)) & b19, 0);
        assert_eq!(hal.read32(plic_mask_reg(w19)) & b19, b19);

        // 1. buf_cnt > 0 -> immediate DrainNow, zero WFI call
        let mut waited = false;
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, true, 3, || waited = true),
            Hart3Src95Decision::DrainNow
        );
        assert!(!waited);
        // Upper 16 bits ignored (only & 0xFFFF counts as pending)
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, false, 0x0001_0000, || waited = true),
            Hart3Src95Decision::FallbackPoll
        );
        assert!(!waited);

        // 2. Disarmed cold-boot default -> Fail-Open FallbackPoll, zero WFI call
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, HART3_SRC95_DEFAULT_ENABLED, 0, || waited = true),
            Hart3Src95Decision::FallbackPoll
        );
        assert!(!waited);

        // 3. Armed + empty FIFO + HW claim 96 (SW src=95) -> WokeOnSrc95, zero NPU_TIMER0_BASE writes
        hal.ops.borrow_mut().clear();
        hal.push_claims(&[96, 0]);
        let mut woke_called = false;
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, true, 0, || woke_called = true),
            Hart3Src95Decision::WokeOnSrc95
        );
        assert!(woke_called);
        assert!(hal.ops.borrow().contains(&TraceOp::Write(PLIC_CLAIM_REG, 96)));
        assert!(!hal
            .ops
            .borrow()
            .iter()
            .any(|op| matches!(op, TraceOp::Write(NPU_TIMER0_BASE, _))));

        // 4. Armed + spurious wakeup (claim=0) -> WokeSpurious
        hal.ops.borrow_mut().clear();
        hal.push_claims(&[0]);
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, true, 0, || {}),
            Hart3Src95Decision::WokeSpurious
        );

        // 5. Armed + stray Timer 1 (hw=20 -> sw=19) -> WokeSpurious, NEVER writes NPU_TIMER0_BASE
        hal.ops.borrow_mut().clear();
        hal.push_claims(&[20, 0]);
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, true, 0, || {}),
            Hart3Src95Decision::WokeSpurious
        );
        assert!(hal.ops.borrow().contains(&TraceOp::Write(PLIC_CLAIM_REG, 20)));
        assert!(!hal
            .ops
            .borrow()
            .iter()
            .any(|op| matches!(op, TraceOp::Write(NPU_TIMER0_BASE, _))));

        // 5b. Armed + Timer 0 timeout fallback (hw=19 -> sw=18) -> WokeTimeout, NEVER writes NPU_TIMER0_BASE
        hal.ops.borrow_mut().clear();
        hal.push_claims(&[19, 0]);
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, true, 0, || {}),
            Hart3Src95Decision::WokeTimeout
        );
        assert!(hal.ops.borrow().contains(&TraceOp::Write(PLIC_CLAIM_REG, 19)));
        assert!(!hal
            .ops
            .borrow()
            .iter()
            .any(|op| matches!(op, TraceOp::Write(NPU_TIMER0_BASE, _))));

        // 6. Claim storm bounded by CTRL_WFI_MAX_DRAIN_CLAIMS
        hal.ops.borrow_mut().clear();
        hal.push_claims(&[96, 96, 96, 96, 96, 96]);
        assert_eq!(
            gate.step_src95_wait_or_poll(&plic, &hal, true, 0, || {}),
            Hart3Src95Decision::WokeOnSrc95
        );
        let completes = hal
            .ops
            .borrow()
            .iter()
            .filter(|op| matches!(op, TraceOp::Write(PLIC_CLAIM_REG, _)))
            .count();
        assert_eq!(completes, CTRL_WFI_MAX_DRAIN_CLAIMS as usize);
    }

    #[test]
    fn w3_t06_bank_a_timer_ticks_mbq8_monitor_and_idea_edge_24_lock() {
        // 1. Bank A 200 MHz (5 ns/tick) zero-division helpers
        assert_eq!(timer_ticks_for_ms(200, 0), 0);
        assert_eq!(timer_ticks_for_ms(200, 1), 200_000);
        assert_eq!(timer_ticks_for_ms(200, MBQ8_STALE_TIMEOUT_MS), 600_000_000);
        assert_eq!(timer_ticks_for_ms(u32::MAX, 10), u32::MAX);
        assert_eq!(timer_ticks_for_us(200, 0), 1);
        assert_eq!(timer_ticks_for_us(0, 50), 1);
        assert_eq!(timer_ticks_for_us(200, 1), 200);
        assert_eq!(timer_ticks_for_us(200, 10), 2_000);
        assert_eq!(timer_ticks_for_us(u32::MAX, 10), u32::MAX);

        // 2. Bank A timer ownership table
        assert_eq!(BankATimerAllocation::Hart0HeartbeatTimer0.timer_id(), 0);
        assert!(!BankATimerAllocation::Hart0HeartbeatTimer0.is_reserved_aot());
        assert_eq!(BankATimerAllocation::AotSandboxWatchdogTimer1Reserved.timer_id(), 1);
        assert!(BankATimerAllocation::AotSandboxWatchdogTimer1Reserved.is_reserved_aot());
        assert_eq!(BankATimerAllocation::Hart7Tr471PacingTimer2.timer_id(), 2);
        assert_eq!(BankATimerAllocation::Hart6IdleTimer3.timer_id(), 3);
        assert_eq!(BankATimerAllocation::from_timer_id(4), None);

        // 3. Mbq8HeartbeatMonitor: healthy -> >3s L3 alert (no hard reset) -> self-heal on ack
        let mut mon = Mbq8HeartbeatMonitor::new(200, 1_000);
        assert_eq!(mon.timer_id(), CTRL_HART0_TIMER_ID);
        assert_eq!(mon.stale_threshold_ticks(), 600_000_000);
        // At exactly 3,000 ms (600,000,000 ticks): still healthy (strictly > 3 s escalates)
        assert_eq!(mon.poll_heartbeat(600_001_000, false), Mbq8LivenessState::Healthy);
        assert!(!mon.l3_alert_raised);
        assert_eq!(mon.miss_streak, 0);
        // 1 tick past 3,000 ms -> L3CheckEscalated (diagnostic only)
        assert_eq!(
            mon.poll_heartbeat(600_001_001, false),
            Mbq8LivenessState::L3CheckEscalated
        );
        assert!(mon.l3_alert_raised);
        assert_eq!(mon.miss_streak, 1);
        assert_eq!(mon.heartbeat_seq, 2);

        // Wraparound immunity: advance across u32::MAX without ack -> stays L3CheckEscalated
        assert_eq!(
            mon.poll_heartbeat(u32::MAX, false),
            Mbq8LivenessState::L3CheckEscalated
        );
        assert_eq!(mon.poll_heartbeat(500, false), Mbq8LivenessState::L3CheckEscalated);
        assert!(mon.l3_alert_raised);
        assert_eq!(mon.miss_streak, 3);

        // Self-healing when Host ack arrives
        assert_eq!(mon.poll_heartbeat(1_500, true), Mbq8LivenessState::Healthy);
        assert!(!mon.l3_alert_raised);
        assert_eq!(mon.miss_streak, 0);
        assert_eq!(mon.last_ack_ticks, 1_500);

        // arm_hart0_timer0 strictly programs Timer 0 reload_reg (0x1EC1_0104), never Timer 1
        let mmio = MockMmio::new();
        let timer = An7581Timer::new();
        assert!(mon.arm_hart0_timer0(&timer, &mmio, 200, 10));
        assert_eq!(mmio.get(0x1EC1_0104), 2_000_000);
        assert_eq!(mmio.get(NPU_TIMER0_BASE) & (1 << 0), 1 << 0);
        assert_eq!(mmio.get(NPU_TIMER0_BASE) & (1 << 1), 0);

        // 4. IDEA-EDGE-24 strict dual-lock default OFF
        assert!(!IDEA_EDGE_24_MICRO_ORCH_DEFAULT);
        assert!(!micro_orchestrator_allowed(false, false));
        assert!(!micro_orchestrator_allowed(true, false));
        assert!(!micro_orchestrator_allowed(false, true));
        assert!(!micro_orchestrator_allowed(true, true));
    }

    #[test]
    fn ctrl_hart_wfi_plic_readback_and_stateless_timer0_ack() {
        let mmio = MockMmio::new();
        let plic = An7581Plic::new();
        let timer = An7581Timer::new();

        // Data-plane hart & Hart 6 when AOT active are strictly rejected.
        assert!(!configure_ctrl_hart_wfi_timer(&plic, &mmio, 1, false, 0));
        assert!(!configure_ctrl_hart_wfi_timer(&plic, &mmio, 6, true, 0));

        // Hart 0 (irq=18), Hart 6 idle (irq=21), Hart 7 (irq=20) configure & verify readback
        // while keeping Timer 1 (irq=19) explicitly disabled.
        assert!(configure_ctrl_hart_wfi_timer(&plic, &mmio, 0, false, 0));
        assert!(configure_ctrl_hart_wfi_timer(&plic, &mmio, 6, false, 0));
        assert!(configure_ctrl_hart_wfi_timer(&plic, &mmio, 7, false, 0));
        let (w19, b19) = plic_word_and_bit(19).unwrap();
        assert_eq!(mmio.get(plic_enable_reg(w19)) & b19, 0);
        for irq in [18u32, 20, 21] {
            let (w, b) = plic_word_and_bit(irq).unwrap();
            assert_ne!(mmio.get(plic_enable_reg(w)) & b, 0);
        }

        // Verify stateless Timer 0 W1C ack clears clr_bit=16 while preserving Timer 1 enable_bit=1
        // whenever AOT is active.
        struct Hal(MockMmio);
        impl MmioOps for Hal {
            fn read32(&self, addr: u32) -> u32 {
                self.0.read32(addr)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.0.write32(addr, val)
            }
        }
        impl npu_hal_iface::CacheOps for Hal {
            fn fence_rw(&self) {}
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        }
        let hal = Hal(mmio);
        assert!(ack_timer0_irq_stateless(
            &timer,
            &hal,
            CTRL_TIMER_ENABLE_MASK_NO_AOT,
            true
        ));
        let wrote = hal.0.get(NPU_TIMER0_BASE);
        assert_ne!(wrote & (1 << 16), 0); // Timer 0 W1C clr_bit set
        assert_ne!(wrote & (1 << 1), 0); // Timer 1 enable_bit preserved
        assert_eq!(wrote & (1 << 17), 0); // Timer 1 clr_bit NOT touched
    }

    #[test]
    fn timer0_sampling_unarmed_wraparound_and_phase_boundary() {
        let mmio = MockMmio::new();
        let timer = An7581Timer::new();
        let mut mon = Mbq8HeartbeatMonitor::new(1, 0);
        let desc = timer_desc(CTRL_HART0_TIMER_ID).unwrap();
        let cnt_reg = desc.counter_reg;
        let rel_reg = desc.reload_reg;
        let thresh = mon.stale_threshold_ticks();
        let half = thresh / 2;

        // Unarmed Timer 0 (counter == 0 && reload == 0): safely degrades to 0 delta.
        mmio.write32(cnt_reg, 0);
        mmio.write32(rel_reg, 0);
        assert_eq!(mon.sample_timer0_ticks(&timer, &mmio), 0);
        assert_eq!(
            mon.poll_heartbeat_timer0(&timer, &mmio, false),
            Mbq8LivenessState::Healthy
        );

        // First armed sample seeds baseline without jumping.
        mmio.write32(rel_reg, thresh);
        mmio.write32(cnt_reg, thresh - 100);
        assert_eq!(mon.sample_timer0_ticks(&timer, &mmio), 0);

        // Monotonic countdown within same period: delta = half.
        mmio.write32(cnt_reg, (thresh - 100) - half);
        assert_eq!(mon.sample_timer0_ticks(&timer, &mmio), half);

        // Countdown wraparound across reload pushes total > thresh -> L3CheckEscalated.
        mmio.write32(cnt_reg, thresh - 200);
        // Wait: (half - 100) + 200 = half + 100 -> total = thresh + 100 > thresh.
        assert_eq!(
            mon.poll_heartbeat_timer0(&timer, &mmio, false),
            Mbq8LivenessState::L3CheckEscalated
        );

        // Host ack clears L3 alert cleanly at current phase.
        assert_eq!(
            mon.poll_heartbeat_timer0(&timer, &mmio, true),
            Mbq8LivenessState::Healthy
        );
    }

    #[test]
    fn w2_t07_m1_stateless_ack_preserves_hw_high_keep_and_wdt_en_without_forcing() {
        let hal = FencedTraceMmio::new();
        let plic = An7581Plic::new();
        let timer = An7581Timer::new();

        // 1. Hardware has all high preserved bits [28:25] (0x1E00_0000, incl. WDT_EN BIT(25)) set:
        //    ack_timer0_irq_stateless with production CTRL_TIMER_ENABLE_MASK_NO_AOT MUST preserve them!
        hal.regs.borrow_mut().insert(NPU_TIMER0_BASE, 0x1E00_0025);
        assert!(ack_timer0_irq_stateless(
            &timer,
            &hal,
            CTRL_TIMER_ENABLE_MASK_NO_AOT,
            true
        ));
        assert_eq!(
            *hal.regs.borrow().get(&NPU_TIMER0_BASE).unwrap(),
            0x1E01_0027
        );

        // 2. Hardware has ONLY WDT_EN (BIT(25) = 0x0200_0000) set:
        //    ctrl_hart_wfi_cycle preserves BIT(25) verbatim without turning on bits 26..28.
        hal.regs.borrow_mut().insert(NPU_TIMER0_BASE, 0x0200_0025);
        hal.ops.borrow_mut().clear();
        hal.push_claims(&[21, 0]); // HW claim 21 -> SW irq 20 (Hart 7 Timer 2, clr_bit=18)
        let got = ctrl_hart_wfi_cycle(
            &plic,
            &timer,
            &hal,
            7,
            false,
            CTRL_TIMER_ENABLE_MASK_NO_AOT,
            || {},
            || false,
        );
        assert_eq!(got, Some(20));
        assert_eq!(
            *hal.regs.borrow().get(&NPU_TIMER0_BASE).unwrap(),
            0x0204_0025
        );

        // 3. Hardware has WDT_EN = 0 (0x0000_0025): MUST NOT spuriously force BIT(25) on!
        hal.regs.borrow_mut().insert(NPU_TIMER0_BASE, 0x0000_0025);
        assert!(ack_timer0_irq_stateless(
            &timer,
            &hal,
            CTRL_TIMER_ENABLE_MASK_NO_AOT,
            false
        ));
        assert_eq!(
            *hal.regs.borrow().get(&NPU_TIMER0_BASE).unwrap(),
            0x0001_0025
        );

        // 4. Bus-fault sentinel (0xFFFF_FFFF) degrades safely (zero leaked high/W1C bits).
        hal.regs.borrow_mut().insert(NPU_TIMER0_BASE, u32::MAX);
        assert!(ack_timer0_irq_stateless(
            &timer,
            &hal,
            CTRL_TIMER_ENABLE_MASK_NO_AOT,
            false
        ));
        assert_eq!(
            *hal.regs.borrow().get(&NPU_TIMER0_BASE).unwrap(),
            0x0001_0025
        );
    }

    #[test]
    fn w2_t07_m2_stale_timer1_level_irq_is_masked_on_first_wfi_cycle_no_busy_spin() {
        // Stateful level-triggered PLIC + W1C Timer1 model reproducing DSH M2 probe:
        // status17 remains latched high in hardware while Hart 6 enters idle WFI.
        // Layer 3 in ctrl_hart_wfi_cycle MUST mask src=19 on Hart 6's PLIC context
        // without ever touching NPU_TIMER0_BASE, so subsequent WFI cycles return None!
        struct LevelPlicHal {
            regs: RefCell<BTreeMap<u32, u32>>,
            timer1_status17: core::cell::Cell<bool>,
            timer0_writes: core::cell::Cell<u32>,
        }
        impl LevelPlicHal {
            fn new() -> Self {
                let mut map = BTreeMap::new();
                // Simulate stale state where Hart 6 PLIC still had src=19 enabled.
                let (w19, b19) = plic_word_and_bit(19).unwrap();
                map.insert(plic_enable_reg(w19), b19);
                map.insert(plic_mask_reg(w19), 0);
                Self {
                    regs: RefCell::new(map),
                    timer1_status17: core::cell::Cell::new(true),
                    timer0_writes: core::cell::Cell::new(0),
                }
            }
        }
        impl MmioOps for LevelPlicHal {
            fn read32(&self, addr: u32) -> u32 {
                if addr == PLIC_CLAIM_REG {
                    let (w19, b19) = plic_word_and_bit(19).unwrap();
                    let en = *self.regs.borrow().get(&plic_enable_reg(w19)).unwrap_or(&0);
                    let mask = *self.regs.borrow().get(&plic_mask_reg(w19)).unwrap_or(&0);
                    if self.timer1_status17.get() && (en & b19) != 0 && (mask & b19) == 0 {
                        return 20; // HW claim 20 -> SW src=19
                    }
                    return 0;
                }
                *self.regs.borrow().get(&addr).unwrap_or(&0)
            }
            fn write32(&self, addr: u32, val: u32) {
                if addr == NPU_TIMER0_BASE {
                    self.timer0_writes.set(self.timer0_writes.get() + 1);
                    if (val & (1u32 << 17)) != 0 {
                        self.timer1_status17.set(false);
                    }
                }
                self.regs.borrow_mut().insert(addr, val);
            }
        }
        impl npu_hal_iface::CacheOps for LevelPlicHal {
            fn fence_rw(&self) {}
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        }

        let hal = LevelPlicHal::new();
        let plic = An7581Plic::new();
        let timer = An7581Timer::new();

        // Cycle 1 drains and disables stale src=19 on Hart 6 PLIC (0 NPU_TIMER0_BASE writes).
        let c1 = ctrl_hart_wfi_cycle(
            &plic,
            &timer,
            &hal,
            6,
            false,
            CTRL_TIMER_ENABLE_MASK_NO_AOT,
            || {},
            || false,
        );
        assert_eq!(c1, Some(19));
        assert_eq!(hal.timer0_writes.get(), 0);
        let (w19, b19) = plic_word_and_bit(19).unwrap();
        assert_eq!(*hal.regs.borrow().get(&plic_enable_reg(w19)).unwrap() & b19, 0);
        assert_ne!(*hal.regs.borrow().get(&plic_mask_reg(w19)).unwrap() & b19, 0);

        // Cycles 2..=5 NEVER re-trigger src=19 (no permanent busy-spin!).
        for _ in 0..4 {
            let cn = ctrl_hart_wfi_cycle(
                &plic,
                &timer,
                &hal,
                6,
                false,
                CTRL_TIMER_ENABLE_MASK_NO_AOT,
                || {},
                || false,
            );
            assert_eq!(cn, None);
        }
        assert_eq!(hal.timer0_writes.get(), 0);
    }
}
