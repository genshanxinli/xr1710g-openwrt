//! AN7581 Compact 24 KiB STA-QLimit / AQM (`type 41`) engine.
//!
//! Mirrors `ClankerNPU`: `npu_sta_q.c` (`0x6000 = 24,576 B` layout) and `type 28`
//! token-to-WCID overlay (`8,192 × u16`, matching `MT7996_HW_TOKEN_SIZE`).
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

use crate::ecn::EcnResult;
use crate::mib::{aqm_pi2_step, aqm_rand16, read_aqm_ctl, AqmCtl};

/// Number of STA WCID slots (`1024`, validated strictly `< STA_Q_STAS`).
pub const STA_Q_STAS: u32 = 1024;
pub const STA_Q_WCID_MASK: u32 = STA_Q_STAS - 1;

/// Maximum Eagle TX tokens tracked in type 28 overlay (`MT7996_HW_TOKEN_SIZE`).
pub const STA_Q_TOKENS: u32 = 8_192;

/// Sentinel value indicating no active delay probe token.
pub const STA_Q_NONE: u16 = 0xFFFF;

/// Right-shift on `mcycle` to obtain STA-Q tick (`mcycle >> 16`, 81.92 us @ 800 MHz).
pub const STA_Q_TICK_SHIFT: u32 = 16;

/// Probe timeout in ticks (~1.0 s @ 81.92 us/tick) before declaring probe lost.
pub const STA_Q_PROBE_LOST: u16 = 12_207;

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
///
/// Lock-free single-writer split-slot protocol (0 RV32A, 0 `unsafe`):
/// - `+0` (`tokts: u32`): written ONLY by Hart 2 (`probe_id | (sent_tick << 16)`), where
///   `probe_id = (tok & 0x3FFF) | (gen << 14)` (bit 15 is 0 for all valid probes, vs `0xFFFF` = NONE).
/// - `+4` (`delay: u16`): written ONLY by Hart 3 (latest completed sojourn delay in ticks).
/// - `+6` (`done_id: u16`): written ONLY by Hart 3 (`probe_id` echoed after writing `delay`).
pub const STA_Q_PROBE_STRIDE: u32 = 8;
pub const STA_Q_PROBE_TOKTS_OFF: u32 = 0;
pub const STA_Q_PROBE_DELAY_OFF: u32 = 4;
pub const STA_Q_PROBE_DONE_TOK_OFF: u32 = 6;
/// Mask for the 14-bit TX token ID inside `probe_id` (`STA_Q_TOKENS = 8,192 < 16,384`).
pub const STA_Q_PROBE_TOK_MASK: u16 = 0x3FFF;
/// 1-bit generation toggle in `probe_id[14]` to prevent ABA when the same token is immediately reused.
pub const STA_Q_PROBE_GEN_BIT: u16 = 1 << 14;
/// Mask for `probe_id` (token + 1-bit generation, bit 15 = 0).
pub const STA_Q_PROBE_ID_MASK: u16 = 0x7FFF;

/// Type 28 `tx_buf_state` overlay bitfields (`8,192 × u16`).
pub const TX_BUF_STATE_MASK: u16 = 0x0003;
pub const TX_BUF_WCID_SHIFT: u32 = 2;
pub const TX_BUF_WCID_MASK: u16 = 0x3FFF;
pub const TX_BUF_WCID_INVALID: u16 = 0x3FFF;

/// Default tuning constants calibrated for AN7581 800 MHz (`65536 / 800 MHz = 81.92 us/tick`).
pub const STA_Q_DEFAULT_LIMIT: u16 = 512;
pub const STA_Q_DEFAULT_MIN_Q: u16 = 64;
pub const STA_Q_DEFAULT_SMALL: u32 = 256;
/// ~10 ms in 81.92 us ticks (`10 ms / 81.92 us ≈ 122`).
pub const STA_Q_DEFAULT_DELAY_TICKS: u16 = 122;
/// ~100 ms CoDel standing-queue interval (`100 ms / 81.92 us ≈ 1220`).
pub const STA_Q_DEFAULT_INTERVAL_TICKS: u16 = 1220;
/// ~1 ms L4S step in 81.92 us ticks (`1 ms / 81.92 us ≈ 12`).
pub const STA_Q_DEFAULT_L4S_STEP_TICKS: u16 = 12;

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
    /// L4S step marking threshold (~1 ms = 11 ticks; `ClankerNPU`: `l4s_step`).
    pub delay_target_ticks: u16,
    /// Standing-queue delay threshold & PI2 target (~10 ms = 110 ticks; `ClankerNPU`: `delay` / `pi2_target`).
    pub delay_max_ticks: u16,
    pub pi2_target_ticks: u16,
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
            pi2_target_ticks: STA_Q_DEFAULT_DELAY_TICKS,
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
    #[inline(never)]
    pub fn snapshot_cfg<H: MmioOps + CacheOps>(
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        mode: StaQMode,
    ) -> StaQCfg {
        let ctl = read_aqm_ctl(hal);
        StaQCfg::new(sta_q41_base, buf_state_base, ctl, mode)
    }

    /// Lightweight `MIB13` control snapshot (4 B register return, zero stack frame)
    /// for tight S0 hot loops that construct `StaQCfg` only on the active cold path.
    #[inline(never)]
    pub fn snapshot_ctl<H: MmioOps + CacheOps>(hal: &H) -> AqmCtl {
        read_aqm_ctl(hal)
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

    /// Read effective sojourn delay in ticks (81.92 us/tick @ 800 MHz):
    /// `max(last_delay, active_probe_age)`.
    ///
    /// Lock-free single-writer split-slot protocol: Hart 2 owns `+0 (tokts)`,
    /// Hart 3 owns `+4 (delay)` and `+6 (done_id)`.
    #[inline(never)]
    pub fn delay_ticks<H: MmioOps + CycleCounter>(hal: &H, base: u32, wcid: u16) -> u16 {
        if base == 0 || (wcid as u32) >= STA_Q_STAS {
            return 0;
        }
        let p_addr = Self::probe_addr(base, wcid);
        let tokts = hal.read32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF));
        let cur_id = (tokts & 0xFFFF) as u16;
        // Read `done_id` (+6) before `delay` (+4) to pair with Hart 3's `delay` -> `done_id` write order.
        let done_id = hal.read16(p_addr.wrapping_add(STA_Q_PROBE_DONE_TOK_OFF));
        let last_delay = hal.read16(p_addr.wrapping_add(STA_Q_PROBE_DELAY_OFF));
        if cur_id == STA_Q_NONE || cur_id == done_id {
            return last_delay;
        }
        let now_tick = (hal.mcycle() >> STA_Q_TICK_SHIFT) as u16;
        let sent_tick = (tokts >> 16) as u16;
        let age = now_tick.wrapping_sub(sent_tick);
        if age >= STA_Q_PROBE_LOST {
            // Sole writer (Hart 2) clears stale lost probe so subsequent packets do not keep
            // reading mcycle (`ClankerNPU/npu_sta_q.c:338`).
            hal.write32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF), STA_Q_NONE as u32);
            last_delay
        } else if age > last_delay {
            age
        } else {
            last_delay
        }
    }

    /// Evaluate per-frame STA-QLimit / AQM decision (`npu_sta_q.c`: `sta_q_decide`).
    ///
    /// - Fast-path guard stays inline (3 instructions when disabled); active PI2/CoDel/ECN
    ///   logic is `#[inline(never)]` so `.text.hot` remains lean.
    /// - Rejects out-of-range `wcid >= 1024` safely (Pass).
    /// - Protects small control/ACK frames (`pkt_len <= small_len`) from standing-queue drops.
    /// - Tracks `above` / `next` / `count` standing-queue CoDel pacing + PI2 probability.
    /// - `EcnResult::AlreadyCe` returns `Pass` without double-counting `marks_ecn`.
    #[inline(always)]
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
        self.check_enqueue_active(hal, cfg, wcid, pkt_addr, pkt_len)
    }

    /// Register-only fast-path wrapper that avoids materializing `StaQCfg` on the caller's stack.
    #[inline(always)]
    pub fn check_enqueue_with_ctl<H: MmioOps + CycleCounter>(
        &mut self,
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        ctl: AqmCtl,
        mode: StaQMode,
        wcid: u16,
        pkt_addr: u32,
        pkt_len: u32,
    ) -> StaQDecision {
        if !ctl.enabled() || sta_q41_base == 0 || (wcid as u32) >= STA_Q_STAS {
            return StaQDecision::Pass;
        }
        self.check_enqueue_active_with_ctl(
            hal,
            sta_q41_base,
            buf_state_base,
            ctl,
            mode,
            wcid,
            pkt_addr,
            pkt_len,
        )
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn check_enqueue_active_with_ctl<H: MmioOps + CycleCounter>(
        &mut self,
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        ctl: AqmCtl,
        mode: StaQMode,
        wcid: u16,
        pkt_addr: u32,
        pkt_len: u32,
    ) -> StaQDecision {
        let cfg = StaQCfg::new(sta_q41_base, buf_state_base, ctl, mode);
        self.check_enqueue_active(hal, &cfg, wcid, pkt_addr, pkt_len)
    }

    #[inline(never)]
    fn check_enqueue_active<H: MmioOps + CycleCounter>(
        &mut self,
        hal: &H,
        cfg: &StaQCfg,
        wcid: u16,
        pkt_addr: u32,
        pkt_len: u32,
    ) -> StaQDecision {
        let inflight = Self::inflight(hal, cfg.sta_q41_base, wcid);

        // 1. Hard frame-count ceiling (`FrameLimit` or `Hybrid`).
        if matches!(cfg.mode, StaQMode::FrameLimit | StaQMode::Hybrid)
            && cfg.ctl.sta_drop()
            && inflight >= cfg.frame_limit
        {
            self.drops_frame = self.drops_frame.wrapping_add(1);
            return StaQDecision::DropFrameLimit;
        }

        // 2. Delay limit & DualPI2 / CoDel ECN + drop (`DelayLimit` or `Hybrid`),
        //    mirroring `ClankerNPU/npu_sta_q.c:372-463` with zero division.
        let delay_mode = matches!(cfg.mode, StaQMode::DelayLimit | StaQMode::Hybrid);
        if !delay_mode {
            return StaQDecision::Pass;
        }

        let need_delay = cfg.ctl.sta_ecn() || (cfg.delay_max_ticks != 0 && inflight >= cfg.min_q);
        let delay = if need_delay {
            Self::delay_ticks(hal, cfg.sta_q41_base, wcid)
        } else {
            0
        };
        let aqm_base = Self::aqm_addr(cfg.sta_q41_base, wcid);
        let above = cfg.delay_max_ticks != 0 && inflight >= cfg.min_q && delay >= cfg.delay_max_ticks;
        let l4s_step_hit = inflight >= 1 && delay >= cfg.delay_target_ticks;

        if cfg.ctl.sta_ecn() {
            let cur_prob = hal.read16(aqm_base.wrapping_add(STA_Q_AQM_PROB_OFF));
            if above || l4s_step_hit || cur_prob != 0 {
                // Pack (cur_prob[15:0] | delay[31:16]) and (above:bit0 | l4s_step_hit:bit1)
                // so the cold call passes all args in RV32 registers a0..a7 (zero stack spills).
                let prob_delay = (cur_prob as u32) | ((delay as u32) << 16);
                let mode_bits = (above as u8) | ((l4s_step_hit as u8) << 1);
                if let Some(dec) = self.check_enqueue_ecn_slow(
                    hal,
                    cfg,
                    aqm_base,
                    prob_delay,
                    mode_bits,
                    pkt_addr,
                    pkt_len,
                ) {
                    return dec;
                }
            }
        }

        if !cfg.ctl.sta_drop() {
            return StaQDecision::Pass;
        }
        let flags = hal.read8(aqm_base.wrapping_add(STA_Q_AQM_FLAGS_OFF));
        if !above {
            if (flags & (STA_Q_FLAG_ABOVE | STA_Q_FLAG_DROPPING)) != 0 {
                hal.write8(aqm_base.wrapping_add(STA_Q_AQM_FLAGS_OFF), 0);
            }
            return StaQDecision::Pass;
        }
        self.check_enqueue_codel_slow(hal, cfg, aqm_base, flags, pkt_len)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn check_enqueue_ecn_slow<H: MmioOps + CycleCounter>(
        &mut self,
        hal: &H,
        cfg: &StaQCfg,
        aqm_base: u32,
        prob_delay: u32,
        mode_bits: u8,
        pkt_addr: u32,
        pkt_len: u32,
    ) -> Option<StaQDecision> {
        let mut cur_prob = (prob_delay & 0xFFFF) as u16;
        let delay = (prob_delay >> 16) as u16;
        let above = (mode_bits & 1) != 0;
        let l4s_step_hit = (mode_bits & 2) != 0;
        if above || l4s_step_hit {
            let prev_err = hal.read16(aqm_base.wrapping_add(STA_Q_AQM_LAST_ERR_OFF)) as i16;
            let err = (delay as i32).wrapping_sub(cfg.pi2_target_ticks as i32);
            let (new_prob, clamped_err) = aqm_pi2_step(cur_prob, err, prev_err);
            cur_prob = new_prob;
            hal.write16(aqm_base.wrapping_add(STA_Q_AQM_PROB_OFF), cur_prob);
            hal.write16(
                aqm_base.wrapping_add(STA_Q_AQM_LAST_ERR_OFF),
                clamped_err as u16,
            );
        }
        if l4s_step_hit || cur_prob != 0 || (above && cfg.ctl.sta_drop()) {
            let u_pkt_addr = crate::ecn::to_uncached_addr(pkt_addr);
            if let Some((ecn, loc)) = crate::ecn::classify_ecn_loc(hal, u_pkt_addr, pkt_len) {
                match ecn {
                    crate::ecn::EcnCodepoint::Ect1 => {
                        let p2 = ((cur_prob as u32) << 1).min(65_535);
                        if (l4s_step_hit
                            || (p2 != 0 && (aqm_rand16(&mut self.rng_state) as u32) < p2))
                            && crate::ecn::try_mark_ce_at(hal, u_pkt_addr, loc, false)
                                == EcnResult::MarkedL4s
                        {
                            self.marks_ecn = self.marks_ecn.wrapping_add(1);
                            return Some(StaQDecision::MarkedEcn);
                        }
                        return Some(StaQDecision::Pass);
                    }
                    crate::ecn::EcnCodepoint::Ect0 => {
                        if cfg.ctl.classic_ecn() {
                            let p = cur_prob as u32;
                            let sq = (p * p) >> 16;
                            if sq != 0
                                && (aqm_rand16(&mut self.rng_state) as u32) < sq
                                && crate::ecn::try_mark_ce_at(hal, u_pkt_addr, loc, true)
                                    == EcnResult::MarkedClassic
                            {
                                self.marks_ecn = self.marks_ecn.wrapping_add(1);
                                return Some(StaQDecision::MarkedEcn);
                            }
                            return Some(StaQDecision::Pass);
                        }
                        // Classic ECN off: fall through to drop/CoDel path like Not-ECT.
                    }
                    crate::ecn::EcnCodepoint::Ce => return Some(StaQDecision::Pass),
                    crate::ecn::EcnCodepoint::NotEct => {}
                }
            }
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn check_enqueue_codel_slow<H: MmioOps + CycleCounter>(
        &mut self,
        hal: &H,
        cfg: &StaQCfg,
        aqm_base: u32,
        flags: u8,
        pkt_len: u32,
    ) -> StaQDecision {
        let now_tick = (hal.mcycle() >> STA_Q_TICK_SHIFT) as u16;
        if (flags & STA_Q_FLAG_ABOVE) == 0 {
            hal.write8(aqm_base.wrapping_add(STA_Q_AQM_FLAGS_OFF), STA_Q_FLAG_ABOVE);
            hal.write16(
                aqm_base.wrapping_add(STA_Q_AQM_ABOVE_OFF),
                now_tick.wrapping_add(cfg.interval_ticks),
            );
            return StaQDecision::Pass;
        }
        let above_ts = hal.read16(aqm_base.wrapping_add(STA_Q_AQM_ABOVE_OFF));
        if cfg.interval_ticks != 0 && (now_tick.wrapping_sub(above_ts) as i16) < 0 {
            return StaQDecision::Pass;
        }
        // Protect small control/ACK frames (`pkt_len <= small_len`) from standing-queue drop.
        if pkt_len <= cfg.small_len {
            return StaQDecision::Pass;
        }

        // CoDel `next` / `last` / `count` pacing (`ClankerNPU/npu_sta_q.c:445-463`, zero division).
        let mut cnt = hal.read16(aqm_base.wrapping_add(STA_Q_AQM_COUNT_OFF));
        let mut next_ts = hal.read16(aqm_base.wrapping_add(STA_Q_AQM_NEXT_OFF));
        if (flags & STA_Q_FLAG_DROPPING) != 0 {
            if (now_tick.wrapping_sub(next_ts) as i16) < 0 {
                return StaQDecision::Pass;
            }
            cnt = cnt.saturating_add(1);
            if (now_tick.wrapping_sub(next_ts) as i16) as i32 > (cfg.interval_ticks as i32) {
                next_ts = now_tick;
            }
        } else {
            let last = hal.read8(aqm_base.wrapping_add(STA_Q_AQM_LAST_OFF)) as u16;
            let n = cnt.saturating_sub(last);
            let recent = ((now_tick.wrapping_sub(next_ts) as i16) as i32)
                < ((cfg.interval_ticks as i32) << 4);
            cnt = if n > 1 && recent { n } else { 1 };
            let last_u8 = if cnt > 255 { 255u8 } else { cnt as u8 };
            hal.write8(aqm_base.wrapping_add(STA_Q_AQM_LAST_OFF), last_u8);
            hal.write8(
                aqm_base.wrapping_add(STA_Q_AQM_FLAGS_OFF),
                flags | STA_Q_FLAG_DROPPING,
            );
            next_ts = now_tick;
        }
        let delta = Self::codel_control_law(cfg.interval_ticks, cnt);
        hal.write16(aqm_base.wrapping_add(STA_Q_AQM_COUNT_OFF), cnt);
        hal.write16(
            aqm_base.wrapping_add(STA_Q_AQM_NEXT_OFF),
            next_ts.wrapping_add(delta),
        );
        self.drops_delay = self.drops_delay.wrapping_add(1);
        StaQDecision::DropDelayLimit
    }

    /// Zero-division CoDel control-law step `interval / isqrt(count)` (`ClankerNPU:461`).
    /// Computes exact integer `isqrt(count)` via 8-step bit-by-bit root extraction (no `div`/`rem`),
    /// then multiplies by a Q15 reciprocal table.
    #[inline(always)]
    pub(crate) fn codel_control_law(interval: u16, count: u16) -> u16 {
        // RECIP_Q15[s] = round(32768 / s) for s in 1..=16 (index 0 unused).
        const RECIP_Q15: [u16; 17] = [
            32_768, 32_768, 16_384, 10_923, 8_192, 6_554, 5_461, 4_681, 4_096, 3_641, 3_277,
            2_979, 2_731, 2_521, 2_341, 2_185, 2_048,
        ];
        if interval == 0 {
            return 0;
        }
        if count <= 1 {
            return interval;
        }
        // Exact integer square root of u16 `count` (result in 1..=255), zero division.
        let mut rem = count as u32;
        let mut root = 0u32;
        let mut bit = 1u32 << 14;
        while bit != 0 {
            let trial = root + bit;
            if rem >= trial {
                rem -= trial;
                root = (root >> 1) + bit;
            } else {
                root >>= 1;
            }
            bit >>= 2;
        }
        let s = root as usize;
        let step = if s <= 16 {
            ((interval as u32) * (RECIP_Q15[s] as u32)) >> 15
        } else {
            let hi = (s >> 4).min(16);
            ((interval as u32) * (RECIP_Q15[hi] as u32)) >> 19
        };
        if step == 0 {
            1
        } else {
            step as u16
        }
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
        Self::record_sent_inner(hal, sta_q41_base, buf_state_base, wcid, tok);
    }

    #[inline(never)]
    fn record_sent_inner<H: MmioOps + CycleCounter>(
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        wcid: u16,
        tok: u16,
    ) {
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
        let cur_id = (tokts & 0xFFFF) as u16;
        let done_id = hal.read16(p_addr.wrapping_add(STA_Q_PROBE_DONE_TOK_OFF));
        let now_tick = (hal.mcycle() >> STA_Q_TICK_SHIFT) as u16;
        let armed = if cur_id == STA_Q_NONE || cur_id == done_id {
            false
        } else {
            let old_tick = (tokts >> 16) as u16;
            now_tick.wrapping_sub(old_tick) < STA_Q_PROBE_LOST
        };
        if !armed {
            let tok_masked = tok & STA_Q_PROBE_TOK_MASK;
            let gen_bit = if (done_id & STA_Q_PROBE_TOK_MASK) == tok_masked {
                (done_id ^ STA_Q_PROBE_GEN_BIT) & STA_Q_PROBE_GEN_BIT
            } else {
                0
            };
            let probe_id = tok_masked | gen_bit;
            let new_tokts = (probe_id as u32) | ((now_tick as u32) << 16);
            hal.write32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF), new_tokts);
        }
    }

    /// Undo `record_sent()` when the subsequent TX ring publication fails.
    /// Mirrors ClankerNPU `sta_q_unsent_tok()`: clears the type-28 token->WCID
    /// overlay, decrements `sent[wcid]`, and clears a still-pending probe.
    /// Hart 2 is the single writer of `sent`/`tokts`; only the `delay`/`done_id`
    /// split slots remain owned by Hart 3.
    #[inline(always)]
    pub fn record_unsent<H: MmioOps + CycleCounter>(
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
        Self::record_unsent_inner(hal, sta_q41_base, buf_state_base, wcid, tok);
    }

    #[inline(never)]
    fn record_unsent_inner<H: MmioOps + CycleCounter>(
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        wcid: u16,
        tok: u16,
    ) {
        let b_addr = buf_state_base.wrapping_add((tok as u32) << 1);
        let entry = hal.read16(b_addr);
        let mapped = (entry >> TX_BUF_WCID_SHIFT) & TX_BUF_WCID_MASK;
        if mapped == wcid {
            let cleared = (entry & TX_BUF_STATE_MASK)
                | ((TX_BUF_WCID_INVALID << TX_BUF_WCID_SHIFT) & !TX_BUF_STATE_MASK);
            hal.write16(b_addr, cleared);
        }

        let s_addr = Self::sent_addr(sta_q41_base, wcid);
        let sent = hal.read16(s_addr);
        if sent != 0 {
            hal.write16(s_addr, sent.wrapping_sub(1));
        }

        let p_addr = Self::probe_addr(sta_q41_base, wcid);
        let tokts = hal.read32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF));
        let tokts_id = tokts as u16;
        if tokts_id != STA_Q_NONE && (tokts_id & STA_Q_PROBE_TOK_MASK) == (tok & STA_Q_PROBE_TOK_MASK) {
            hal.write32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF), STA_Q_NONE as u32);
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
        Self::record_done_tok_inner(hal, sta_q41_base, buf_state_base, tok)
    }

    #[inline(never)]
    fn record_done_tok_inner<H: MmioOps + CycleCounter>(
        hal: &H,
        sta_q41_base: u32,
        buf_state_base: u32,
        tok: u16,
    ) -> Option<u16> {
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
        let cur_id = (tokts & 0xFFFF) as u16;
        if cur_id != STA_Q_NONE && (cur_id & STA_Q_PROBE_TOK_MASK) == (tok & STA_Q_PROBE_TOK_MASK) {
            let now_tick = (hal.mcycle() >> STA_Q_TICK_SHIFT) as u16;
            let sent_tick = (tokts >> 16) as u16;
            let delay = now_tick.wrapping_sub(sent_tick);
            // Single-writer split-slot: Hart 3 ONLY writes `+4 (delay)` then `+6 (done_id)`,
            // NEVER touching `+0 (tokts)` owned by Hart 2.
            hal.write16(p_addr.wrapping_add(STA_Q_PROBE_DELAY_OFF), delay);
            hal.write16(
                p_addr.wrapping_add(STA_Q_PROBE_DONE_TOK_OFF),
                cur_id & STA_Q_PROBE_ID_MASK,
            );
        }

        Some(wcid)
    }

    /// Initialize the entire 24 KiB (`0x6000` B) `sta_q41` Buffer SRAM table:
    /// zeroes `sent[1024]`, `done[1024]`, and `aqm[1024]` (`0x0000..0x4000`), and
    /// initializes all 1,024 `probe` entries (`0x4000..0x6000`) with
    /// `tokts = STA_Q_NONE (0xFFFF)`, `delay = 0`, and `done_id = STA_Q_NONE (0xFFFF)`.
    pub fn init_all<H: MmioOps>(hal: &H, sta_q41_base: u32) {
        if sta_q41_base == 0 {
            return;
        }
        let zero_words = STA_Q41_PROBE_OFF >> 2;
        let mut i = 0u32;
        while i < zero_words {
            hal.write32(sta_q41_base.wrapping_add(i << 2), 0);
            i += 1;
        }
        let mut wcid = 0u32;
        while wcid < STA_Q_STAS {
            let p_addr = sta_q41_base
                .wrapping_add(STA_Q41_PROBE_OFF)
                .wrapping_add(wcid.wrapping_mul(STA_Q_PROBE_STRIDE));
            hal.write32(p_addr.wrapping_add(STA_Q_PROBE_TOKTS_OFF), STA_Q_NONE as u32);
            hal.write32(
                p_addr.wrapping_add(STA_Q_PROBE_DELAY_OFF),
                (STA_Q_NONE as u32) << 16,
            );
            wcid += 1;
        }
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
        hal.write32(
            p_addr.wrapping_add(STA_Q_PROBE_DELAY_OFF),
            (STA_Q_NONE as u32) << 16,
        );
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    struct CountingHal {
        mem: RefCell<BTreeMap<u32, u8>>,
        pkt_reads: Cell<u32>,
    }
    impl MmioOps for CountingHal {
        fn read8(&self, addr: u32) -> u8 {
            if addr >= 0x4420_0000 && addr < 0x4420_1000 {
                self.pkt_reads.set(self.pkt_reads.get() + 1);
            }
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write8(&self, addr: u32, val: u8) {
            self.mem.borrow_mut().insert(addr, val);
        }
        fn read32(&self, addr: u32) -> u32 {
            let b0 = self.read8(addr) as u32;
            let b1 = self.read8(addr + 1) as u32;
            let b2 = self.read8(addr + 2) as u32;
            let b3 = self.read8(addr + 3) as u32;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.write8(addr, val as u8);
            self.write8(addr + 1, (val >> 8) as u8);
            self.write8(addr + 2, (val >> 16) as u8);
            self.write8(addr + 3, (val >> 24) as u8);
        }
    }
    impl CycleCounter for CountingHal {
        fn mcycle(&self) -> u32 {
            1000
        }
    }

    #[test]
    fn test_sta_q_ecn_fast_path_skips_header_parse_when_healthy() {
        let hal = CountingHal {
            mem: RefCell::new(BTreeMap::new()),
            pkt_reads: Cell::new(0),
        };
        let sta_q41_base = 0x4410_0000u32;
        StaQEngine::init_all(&hal, sta_q41_base);
        let mut eng = StaQEngine::new(1);
        let ctl = AqmCtl {
            valid: true,
            epoch: 1,
            flags: crate::mib::aqm_flags::EN
                | crate::mib::aqm_flags::STA_ECN
                | crate::mib::aqm_flags::STA_DROP,
        };
        // Healthy queue (inflight=0, delay=0, prob=0): must NOT read packet header at all.
        let dec = eng.check_enqueue_with_ctl(
            &hal,
            sta_q41_base,
            0,
            ctl,
            StaQMode::Hybrid,
            1,
            0x8420_0000,
            128,
        );
        assert_eq!(dec, StaQDecision::Pass);
        assert_eq!(hal.pkt_reads.get(), 0);
    }
}
