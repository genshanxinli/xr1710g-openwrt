//! AN7581 Compact 24 KiB STA-QLimit / AQM (`type 41`) engine.
//!
//! Mirrors `ClankerNPU`: `npu_sta_q.c` (`0x6000 = 24,576 B` layout) and `type 28`
//! token-to-WCID overlay (`13,312 × u16`).
//!
//! Memory map relative to `sta_q41_base`:
//! - `0x0000..0x0800`: `sent[1024]` (`u16`, 2,048 B)
//! - `0x0800..0x1000`: `done[1024]` (`u16`, 2,048 B)
//! - `0x1000..0x4000`: `aqm[1024]` (`12 B` each, 12,288 B):
//!     `+0 above:u16`, `+2 next:u16`, `+4 count:u16`, `+6 last:u8`, `+7 flags:u8`,
//!     `+8 prob:u16`, `+10 last_err:i16`
//! - `0x4000..0x6000`: `probe[1024]` (`8 B` each, 8,192 B):
//!     `+0 tokts:u32` (`tok[15:0] | tick[31:16]`), `+4 delay:u16`, `+6 pad:u16`

use npu_hal_iface::{CacheOps, CycleCounter, MmioOps};

use crate::ecn::{try_mark_ce, EcnResult};
use crate::mib::{aqm_pi2_step, aqm_rand16, read_aqm_ctl, AqmCtl};

/// Number of STA WCID slots (`1024`, validated strictly `< STA_Q_STAS`).
pub const STA_Q_STAS: u32 = 1024;
pub const STA_Q_WCID_MASK: u32 = STA_Q_STAS - 1;

/// Maximum Eagle TX tokens tracked in type 28 overlay.
pub const STA_Q_TOKENS: u32 = 13_312;

/// Sentinel value indicating no active delay probe token.
pub const STA_Q_NONE: u16 = 0xFFFF;

/// Right-shift on `mcycle` to obtain STA-Q tick (`mcycle >> 16`, ~91 us @ 720 MHz).
pub const STA_Q_TICK_SHIFT: u32 = 16;

/// Probe timeout in ticks (~1.0 s @ 91 us/tick) before declaring probe lost.
pub const STA_Q_PROBE_LOST: u16 = 11_000;

/// Compact 24 KiB (`type 41`) section offsets.
pub const STA_Q41_SENT_OFF: u32 = 0x0000;
pub const STA_Q41_DONE_OFF: u32 = 0x0800;
pub const STA_Q41_AQM_OFF: u32 = 0x1000;
pub const STA_Q41_PROBE_OFF: u32 = 0x4000;
pub const STA_Q41_TOTAL_SIZE: u32 = 0x6000;

/// Per-STA AQM record size (12 B) and field offsets.
pub const STA_Q_AQM_STRIDE: u32 = 12;
pub const STA_Q_AQM_ABOVE_OFF: u32 = 0;
pub const STA_Q_AQM_NEXT_OFF: u32 = 2;
pub const STA_Q_AQM_COUNT_OFF: u32 = 4;
pub const STA_Q_AQM_LAST_OFF: u32 = 6;
pub const STA_Q_AQM_FLAGS_OFF: u32 = 7;
pub const STA_Q_AQM_PROB_OFF: u32 = 8;
pub const STA_Q_AQM_LAST_ERR_OFF: u32 = 10;

/// `aqm.flags` bits (`npu_sta_q.c`).
pub const STA_Q_FLAG_ABOVE: u8 = 1 << 0;
pub const STA_Q_FLAG_DROPPING: u8 = 1 << 1;

/// Per-STA delay probe record size (8 B) and field offsets.
pub const STA_Q_PROBE_STRIDE: u32 = 8;
pub const STA_Q_PROBE_TOKTS_OFF: u32 = 0;
pub const STA_Q_PROBE_DELAY_OFF: u32 = 4;

/// Type 28 `tx_buf_state` overlay bitfields (`13,312 × u16`).
pub const TX_BUF_STATE_MASK: u16 = 0x0003;
pub const TX_BUF_WCID_SHIFT: u32 = 2;
pub const TX_BUF_WCID_MASK: u16 = 0x3FFF;
pub const TX_BUF_WCID_INVALID: u16 = 0x3FFF;

/// Default tuning constants matching `npu_sta_q.c`.
pub const STA_Q_DEFAULT_LIMIT: u16 = 8192;
pub const STA_Q_DEFAULT_MIN_Q: u16 = 64;
pub const STA_Q_DEFAULT_SMALL: u32 = 256;
/// ~10 ms in 91 us ticks (`10 ms / 91 us ≈ 110`).
pub const STA_Q_DEFAULT_DELAY_TICKS: u16 = 110;
/// ~100 ms CoDel standing-queue interval (`100 ms / 91 us ≈ 1100`).
pub const STA_Q_DEFAULT_INTERVAL_TICKS: u16 = 1100;
/// ~1 ms L4S step in 91 us ticks (`1 ms / 91 us ≈ 11`).
pub const STA_Q_DEFAULT_L4S_STEP_TICKS: u16 = 11;

const _: () = {
    assert!(STA_Q_STAS.is_power_of_two());
    assert!(STA_Q41_SENT_OFF == 0x0000);
    assert!(STA_Q41_DONE_OFF == STA_Q41_SENT_OFF + STA_Q_STAS * 2);
    assert!(STA_Q41_AQM_OFF == STA_Q41_DONE_OFF + STA_Q_STAS * 2);
    assert!(STA_Q41_PROBE_OFF == STA_Q41_AQM_OFF + STA_Q_STAS * STA_Q_AQM_STRIDE);
    assert!(STA_Q41_TOTAL_SIZE == STA_Q41_PROBE_OFF + STA_Q_STAS * STA_Q_PROBE_STRIDE);
    assert!(STA_Q41_TOTAL_SIZE == 24_576);
};

/// Operating mode for STA-QLimit / AQM enforcement.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StaQMode {
    /// Enforce per-STA inflight frame-count ceiling only.
    FrameLimit,
    /// Enforce per-STA measured sojourn delay ceiling + standing-queue CoDel/PI2 ECN/drop.
    DelayLimit,
    /// Enforce both frame-count ceiling and delay-based AQM (default).
    Hybrid,
}

/// Batch-scoped AQM configuration snapshot.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StaQCfg {
    pub sta_q41_base: u32,
    pub buf_state_base: u32,
    pub ctl: AqmCtl,
    pub mode: StaQMode,
    pub frame_limit: u16,
    pub delay_target_ticks: u16,
    pub delay_max_ticks: u16,
    pub interval_ticks: u16,
    pub min_q: u16,
    pub small_len: u32,
}

impl StaQCfg {
    #[inline(always)]
    pub const fn new(
        sta_q41_base: u32,
        buf_state_base: u32,
        ctl: AqmCtl,
        mode: StaQMode,
    ) -> Self {
        Self {
            sta_q41_base,
            buf_state_base,
            ctl,
            mode,
            frame_limit: STA_Q_DEFAULT_LIMIT,
            delay_target_ticks: STA_Q_DEFAULT_L4S_STEP_TICKS,
            delay_max_ticks: STA_Q_DEFAULT_DELAY_TICKS,
            interval_ticks: STA_Q_DEFAULT_INTERVAL_TICKS,
            min_q: STA_Q_DEFAULT_MIN_Q,
            small_len: STA_Q_DEFAULT_SMALL,
        }
    }
}

/// Per-frame enqueue decision returned by `StaQEngine::check_enqueue`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StaQDecision {
    Pass,
    MarkedEcn,
    DropFrameLimit,
    DropDelayLimit,
    DropAqmProb,
}

impl StaQDecision {
    #[inline(always)]
    pub const fn is_drop(self) -> bool {
        matches!(
            self,
            Self::DropFrameLimit | Self::DropDelayLimit | Self::DropAqmProb
        )
    }
}

/// Stateful per-Hart STA-QLimit / AQM engine.
#[derive(Copy, Clone, Debug)]
pub struct StaQEngine {
    pub rng_state: u32,
    pub drops_frame: u32,
    pub drops_delay: u32,
    pub drops_aqm: u32,
    pub marks_ecn: u32,
}

impl StaQEngine {
    #[inline(always)]
    pub const fn new(seed: u32) -> Self {
        Self {
            rng_state: seed,
            drops_frame: 0,
            drops_delay: 0,
            drops_aqm: 0,
            marks_ecn: 0,
        }
    }

    /// Snapshot `MIB13` once at batch entry (zero per-frame MMIO).
    #[inline(always)]
    pub fn snapshot_cfg<H: MmioOps + CacheOps>(
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        mode: StaQMode,
    ) -> StaQCfg {
        let ctl = read_aqm_ctl(hal);
        StaQCfg::new(sta_q41_base, buf_state_base, ctl, mode)
    }

    #[inline(always)]
    const fn sent_addr(base: u32, wcid: u16) -> u32 {
        let idx = (wcid as u32) & STA_Q_WCID_MASK;
        base.wrapping_add(STA_Q41_SENT_OFF).wrapping_add(idx << 1)
    }

    #[inline(always)]
    const fn done_addr(base: u32, wcid: u16) -> u32 {
        let idx = (wcid as u32) & STA_Q_WCID_MASK;
        base.wrapping_add(STA_Q41_DONE_OFF).wrapping_add(idx << 1)
    }

    #[inline(always)]
    const fn aqm_addr(base: u32, wcid: u16) -> u32 {
        let idx = (wcid as u32) & STA_Q_WCID_MASK;
        let off = (idx << 3).wrapping_add(idx << 2);
        base.wrapping_add(STA_Q41_AQM_OFF).wrapping_add(off)
    }

    #[inline(always)]
    const fn probe_addr(base: u32, wcid: u16) -> u32 {
        let idx = (wcid as u32) & STA_Q_WCID_MASK;
        base.wrapping_add(STA_Q41_PROBE_OFF).wrapping_add(idx << 3)
    }

    /// Read current inflight count for `wcid` (`npu_sta_q.c`: signed `i16` diff clamped `>= 0`).
    /// Returns `0` for out-of-range `wcid >= 1024` or when `done > sent`.
    #[inline(always)]
    pub fn inflight<H: MmioOps>(hal: &H, base: u32, wcid: u16) -> u16 {
        if base == 0 || (wcid as u32) >= STA_Q_STAS {
            return 0;
        }
        let sent = hal.read16(Self::sent_addr(base, wcid));
        let done = hal.read16(Self::done_addr(base, wcid));
        let diff = sent.wrapping_sub(done) as i16;
        if diff <= 0 {
            0
        } else {
            diff as u16
        }
    }

    /// Read effective sojourn delay in ticks (~91 us/tick): `max(last_delay, active_probe_age)`.
    #[inline(always)]
    pub fn delay_ticks<H: MmioOps + CycleCounter>(hal: &H, base: u32, wcid: u16) -> u16 {
        if base == 0 || (wcid as u32) >= STA_Q_STAS {
            return 0;
        }
        let p_addr = Self::probe_addr(base, wcid);
        let last_delay = hal.read16(p_addr.wrapping_add(STA_Q_PROBE_DELAY_OFF));
        let tokts = hal.read32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF));
        let cur_tok = (tokts & 0xFFFF) as u16;
        if cur_tok == STA_Q_NONE {
            return last_delay;
        }
        let now_tick = (hal.mcycle() >> STA_Q_TICK_SHIFT) as u16;
        let sent_tick = (tokts >> 16) as u16;
        let age = now_tick.wrapping_sub(sent_tick);
        if age >= STA_Q_PROBE_LOST {
            last_delay
        } else if age > last_delay {
            age
        } else {
            last_delay
        }
    }

    /// Evaluate per-frame STA-QLimit / AQM decision (`npu_sta_q.c`: `sta_q_decide`).
    ///
    /// - Rejects out-of-range `wcid >= 1024` safely (Pass).
    /// - Protects small control/ACK frames (`pkt_len <= small_len`) from standing-queue drops.
    /// - Tracks `above` / `next` / `count` standing-queue CoDel pacing + PI2 probability.
    /// - `EcnResult::AlreadyCe` returns `Pass` without double-counting `marks_ecn`.
    #[inline]
    pub fn check_enqueue<H: MmioOps + CycleCounter>(
        &mut self,
        hal: &H,
        cfg: &StaQCfg,
        wcid: u16,
        pkt_addr: u32,
        pkt_len: u32,
    ) -> StaQDecision {
        if !cfg.ctl.enabled() || cfg.sta_q41_base == 0 || (wcid as u32) >= STA_Q_STAS {
            return StaQDecision::Pass;
        }

        let inflight = Self::inflight(hal, cfg.sta_q41_base, wcid);

        // 1. Hard frame-count ceiling (`FrameLimit` or `Hybrid`).
        if matches!(cfg.mode, StaQMode::FrameLimit | StaQMode::Hybrid)
            && cfg.ctl.sta_drop()
            && inflight >= cfg.frame_limit
        {
            self.drops_frame = self.drops_frame.wrapping_add(1);
            return StaQDecision::DropFrameLimit;
        }

        // 2. Delay limit & CoDel/PI2 ECN/drop (`DelayLimit` or `Hybrid`).
        if matches!(cfg.mode, StaQMode::DelayLimit | StaQMode::Hybrid) && inflight >= cfg.min_q {
            let delay = Self::delay_ticks(hal, cfg.sta_q41_base, wcid);
            let now_tick = (hal.mcycle() >> STA_Q_TICK_SHIFT) as u16;
            let aqm_base = Self::aqm_addr(cfg.sta_q41_base, wcid);

            // Update per-STA PI2 state (clamped i16 error, shift-only).
            let old_prob = hal.read16(aqm_base.wrapping_add(STA_Q_AQM_PROB_OFF));
            let prev_err = hal.read16(aqm_base.wrapping_add(STA_Q_AQM_LAST_ERR_OFF)) as i16;
            let err = (delay as i32).wrapping_sub(cfg.delay_target_ticks as i32);
            let (new_prob, clamped_err) = aqm_pi2_step(old_prob, err, prev_err);
            hal.write16(aqm_base.wrapping_add(STA_Q_AQM_PROB_OFF), new_prob);
            hal.write16(
                aqm_base.wrapping_add(STA_Q_AQM_LAST_ERR_OFF),
                clamped_err as u16,
            );

            // Standing-queue tracking (`above`, `next`, `count`, `flags`).
            let mut flags = hal.read8(aqm_base.wrapping_add(STA_Q_AQM_FLAGS_OFF));
            if delay >= cfg.delay_max_ticks {
                if (flags & STA_Q_FLAG_ABOVE) == 0 {
                    flags |= STA_Q_FLAG_ABOVE;
                    hal.write16(
                        aqm_base.wrapping_add(STA_Q_AQM_ABOVE_OFF),
                        now_tick.wrapping_add(cfg.interval_ticks),
                    );
                    hal.write8(aqm_base.wrapping_add(STA_Q_AQM_FLAGS_OFF), flags);
                }
                // L4S / ECN marking applies immediately once delay >= delay_max_ticks.
                if cfg.ctl.sta_ecn() {
                    match try_mark_ce(hal, pkt_addr, pkt_len, cfg.ctl.classic_ecn()) {
                        EcnResult::MarkedL4s | EcnResult::MarkedClassic => {
                            self.marks_ecn = self.marks_ecn.wrapping_add(1);
                            return StaQDecision::MarkedEcn;
                        }
                        EcnResult::AlreadyCe => return StaQDecision::Pass,
                        EcnResult::NotEligible => {}
                    }
                }
                // Protect small control/ACK frames (`pkt_len <= small_len`) from delay drop.
                if cfg.ctl.sta_drop() && pkt_len > cfg.small_len {
                    let above_ts = hal.read16(aqm_base.wrapping_add(STA_Q_AQM_ABOVE_OFF));
                    let standing = (now_tick.wrapping_sub(above_ts) as i16) >= 0
                        || cfg.interval_ticks == 0;
                    if standing {
                        let cnt = hal
                            .read16(aqm_base.wrapping_add(STA_Q_AQM_COUNT_OFF))
                            .saturating_add(1);
                        hal.write16(aqm_base.wrapping_add(STA_Q_AQM_COUNT_OFF), cnt);
                        hal.write8(
                            aqm_base.wrapping_add(STA_Q_AQM_FLAGS_OFF),
                            flags | STA_Q_FLAG_DROPPING,
                        );
                        self.drops_delay = self.drops_delay.wrapping_add(1);
                        return StaQDecision::DropDelayLimit;
                    }
                }
            } else if (flags & (STA_Q_FLAG_ABOVE | STA_Q_FLAG_DROPPING)) != 0 {
                hal.write8(aqm_base.wrapping_add(STA_Q_AQM_FLAGS_OFF), 0);
                hal.write16(aqm_base.wrapping_add(STA_Q_AQM_COUNT_OFF), 0);
            }

            // Probabilistic PI2 ECN / drop (respecting small-frame protection for drops).
            if new_prob > 0 {
                let r = aqm_rand16(&mut self.rng_state);
                if r < new_prob {
                    if cfg.ctl.sta_ecn() {
                        match try_mark_ce(hal, pkt_addr, pkt_len, cfg.ctl.classic_ecn()) {
                            EcnResult::MarkedL4s | EcnResult::MarkedClassic => {
                                self.marks_ecn = self.marks_ecn.wrapping_add(1);
                                return StaQDecision::MarkedEcn;
                            }
                            EcnResult::AlreadyCe => return StaQDecision::Pass,
                            EcnResult::NotEligible => {}
                        }
                    }
                    if cfg.ctl.sta_drop() && pkt_len > cfg.small_len {
                        self.drops_aqm = self.drops_aqm.wrapping_add(1);
                        return StaQDecision::DropAqmProb;
                    }
                }
            }
        }

        StaQDecision::Pass
    }

    /// Record a transmitted NPU token for `wcid`, bind `tok -> wcid` in type 28 overlay,
    /// and arm a sojourn-time probe if idle/timed out.
    ///
    /// Strictly validates `wcid < 1024` and `tok < 13312` BEFORE incrementing `sent`
    /// so invalid or host-SW tokens never leak inflight counts.
    #[inline(always)]
    pub fn record_sent<H: MmioOps + CycleCounter>(
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        wcid: u16,
        tok: u16,
    ) {
        if sta_q41_base == 0
            || buf_state_base == 0
            || (wcid as u32) >= STA_Q_STAS
            || (tok as u32) >= STA_Q_TOKENS
        {
            return;
        }
        let s_addr = Self::sent_addr(sta_q41_base, wcid);
        let sent = hal.read16(s_addr);
        hal.write16(s_addr, sent.wrapping_add(1));

        let b_addr = buf_state_base.wrapping_add((tok as u32) << 1);
        let cur = hal.read16(b_addr) & TX_BUF_STATE_MASK;
        let packed =
            cur | (((wcid & TX_BUF_WCID_MASK) << TX_BUF_WCID_SHIFT) & !TX_BUF_STATE_MASK);
        hal.write16(b_addr, packed);

        let p_addr = Self::probe_addr(sta_q41_base, wcid);
        let tokts = hal.read32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF));
        let cur_tok = (tokts & 0xFFFF) as u16;
        let now_tick = (hal.mcycle() >> STA_Q_TICK_SHIFT) as u16;
        let armed = if cur_tok == STA_Q_NONE {
            false
        } else {
            let old_tick = (tokts >> 16) as u16;
            now_tick.wrapping_sub(old_tick) < STA_Q_PROBE_LOST
        };
        if !armed {
            let new_tokts = (tok as u32) | ((now_tick as u32) << 16);
            hal.write32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF), new_tokts);
        }
    }

    /// Record completion of TX token `tok` (called on Hart3 TXDONE path).
    #[inline(always)]
    pub fn record_done_tok<H: MmioOps + CycleCounter>(
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        tok: u16,
    ) -> Option<u16> {
        if sta_q41_base == 0 || buf_state_base == 0 || (tok as u32) >= STA_Q_TOKENS {
            return None;
        }
        let b_addr = buf_state_base.wrapping_add((tok as u32) << 1);
        let entry = hal.read16(b_addr);
        let wcid = (entry >> TX_BUF_WCID_SHIFT) & TX_BUF_WCID_MASK;
        if wcid == TX_BUF_WCID_INVALID || (wcid as u32) >= STA_Q_STAS {
            return None;
        }

        let cleared = (entry & TX_BUF_STATE_MASK)
            | ((TX_BUF_WCID_INVALID << TX_BUF_WCID_SHIFT) & !TX_BUF_STATE_MASK);
        hal.write16(b_addr, cleared);

        let d_addr = Self::done_addr(sta_q41_base, wcid);
        let done = hal.read16(d_addr);
        hal.write16(d_addr, done.wrapping_add(1));

        let p_addr = Self::probe_addr(sta_q41_base, wcid);
        let tokts = hal.read32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF));
        if (tokts & 0xFFFF) as u16 == tok {
            let now_tick = (hal.mcycle() >> STA_Q_TICK_SHIFT) as u16;
            let sent_tick = (tokts >> 16) as u16;
            let delay = now_tick.wrapping_sub(sent_tick);
            hal.write16(p_addr.wrapping_add(STA_Q_PROBE_DELAY_OFF), delay);
            hal.write32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF), STA_Q_NONE as u32);
        }

        Some(wcid)
    }

    /// Initialize a STA's probe entry to `STA_Q_NONE` (`0xFFFF`) and zero counters.
    pub fn reset_sta<H: MmioOps>(hal: &H, sta_q41_base: u32, wcid: u16) {
        if sta_q41_base == 0 || (wcid as u32) >= STA_Q_STAS {
            return;
        }
        hal.write16(Self::sent_addr(sta_q41_base, wcid), 0);
        hal.write16(Self::done_addr(sta_q41_base, wcid), 0);
        let aqm_base = Self::aqm_addr(sta_q41_base, wcid);
        hal.write32(aqm_base, 0);
        hal.write32(aqm_base.wrapping_add(4), 0);
        hal.write32(aqm_base.wrapping_add(8), 0);
        let p_addr = Self::probe_addr(sta_q41_base, wcid);
        hal.write32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF), STA_Q_NONE as u32);
        hal.write32(p_addr.wrapping_add(STA_Q_PROBE_DELAY_OFF), 0);
    }
}
