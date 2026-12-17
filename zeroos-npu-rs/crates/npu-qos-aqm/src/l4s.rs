//! L4S ECN marking and 512 B shared state window (`0x441A_C800`).
//!
//! Mirrors `ClankerNPU`: `npu_regs.h`, `npu_aqm.h` (`struct l4s_port_state`), `npu_l4s.c`.
//!
//! Exact 512 B (`0x0200`) layout at `L4S_STATE_BASE = 0x441A_C800`:
//! - `0x0000..0x00E0`: Port 0 `l4s_port_state` (`224 B` = 16 × `u32` fields + `160 B` reserved)
//! - `0x00E0..0x01C0`: Port 1 `l4s_port_state` (`224 B` = 16 × `u32` fields + `160 B` reserved)
//! - `0x01C0..0x0200`: 4 × 16 B `L4sQSample` (`qlen`, `prob`, `marks`, `drops`)

use npu_hal_iface::{CacheOps, MmioOps};

use crate::ecn::{EcnCodepoint, EcnResult};
use crate::mib::{aqm_pi2_step, aqm_rand16, AqmCtl};

/// L4S 512 B shared state window addresses and sizes.
pub const L4S_STATE_PHYS: u32 = 0x841A_C800;
pub const L4S_STATE_BASE: u32 = 0x441A_C800;
pub const L4S_STATE_SIZE: u32 = 0x0200;
pub const L4S_PORT_COUNT: u32 = 2;
pub const L4S_PORT_STATE_SIZE: u32 = 0x00E0;
pub const L4S_QSTATE_OFF: u32 = 0x01C0;
pub const L4S_QSTATE_COUNT: u32 = 4;
pub const L4S_QSTATE_STRIDE: u32 = 16;

/// Magic `"L4S1"` (`0x4C34_5331`).
pub const L4S_STATE_MAGIC: u32 = 0x4C34_5331;

/// Hardware QoS queue-length select/read registers (`npu_l4s.c`).
pub const L4S_CH_REG_BASE: u32 = 0x1EC1_2050;
pub const L4S_CH_RING_BASE: u32 = 0x1EC1_2080;
pub const L4S_CH_CMD_BASE: u32 = 0x1EC1_2100;
pub const L4S_QOS_BAND1_SEL: u32 = 0x1FB5_5100;
pub const L4S_QOS_BAND1_LEN: u32 = 0x1FB5_5104;
pub const L4S_QOS_BAND2_SEL: u32 = 0x1FB5_7100;
pub const L4S_QOS_BAND2_LEN: u32 = 0x1FB5_7104;

/// Default pass budget and queue sampling period.
pub const L4S_PASS_BUDGET: u32 = 32;
pub const L4S_SAMPLE_PERIOD: u32 = 10;

/// Exact C `struct l4s_port_state` field offsets (`npu_aqm.h:74-92`).
pub mod port_off {
    pub const MAGIC: u32 = 0x00;
    pub const PKTS: u32 = 0x04;
    pub const MARKS: u32 = 0x08;
    pub const DROPS: u32 = 0x0C;
    pub const L4S_MARKS: u32 = 0x10;
    pub const CLASSIC_MARKS: u32 = 0x14;
    pub const QLEN: u32 = 0x18;
    pub const PROB: u32 = 0x1C;
    pub const LAST_ERR: u32 = 0x20;
    pub const RNG: u32 = 0x24;
    pub const SAMPLE_CNT: u32 = 0x28;
    pub const LOG_PHASE: u32 = 0x2C;
    pub const WIN_PKTS: u32 = 0x30;
    pub const WIN_MARKS: u32 = 0x34;
    pub const NOT_ECT_DROPS: u32 = 0x38;
    pub const LAST_QLEN: u32 = 0x3C;
}

/// Queue sample field offsets (16 B per `L4sQSample`).
pub mod qsample_off {
    pub const QLEN: u32 = 0x00;
    pub const PROB: u32 = 0x04;
    pub const MARKS: u32 = 0x08;
    pub const DROPS: u32 = 0x0C;
}

const _: () = {
    assert!(L4S_PORT_COUNT * L4S_PORT_STATE_SIZE == L4S_QSTATE_OFF);
    assert!(L4S_QSTATE_OFF + L4S_QSTATE_COUNT * L4S_QSTATE_STRIDE == L4S_STATE_SIZE);
    assert!(L4S_STATE_SIZE == 512);
    assert!(port_off::LOG_PHASE == 0x2C);
    assert!(port_off::WIN_PKTS == 0x30);
    assert!(port_off::WIN_MARKS == 0x34);
    assert!(port_off::NOT_ECT_DROPS == 0x38);
    assert!(port_off::LAST_QLEN == 0x3C);
};

/// Action returned by `L4sEngine::process_packet` (`npu_l4s.c`: `l4s_classify`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum L4sAction {
    Pass,
    MarkedL4s,
    MarkedClassic,
    AlreadyCe,
    Drop,
}

/// Snapshot of a port's L4S counters from the shared window (`npu_aqm.h:74-92`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct L4sPortStats {
    pub pkts: u32,
    pub marks: u32,
    pub drops: u32,
    pub l4s_marks: u32,
    pub classic_marks: u32,
    pub qlen: u32,
    pub prob: u16,
    pub log_phase: u32,
    pub win_pkts: u32,
    pub win_marks: u32,
    pub not_ect_drops: u32,
    pub last_qlen: u32,
}

/// Snapshot of one 16 B `L4sQSample` entry (`0x01C0 + q * 16`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct L4sQSample {
    pub qlen: u32,
    pub prob: u32,
    pub marks: u32,
    pub drops: u32,
}

/// L4S ECN engine operating on the 512 B shared window.
#[derive(Copy, Clone, Debug)]
pub struct L4sEngine {
    pub state_base: u32,
    pub target_q: u32,
    pub rng_state: u32,
}

impl L4sEngine {
    #[inline(always)]
    pub const fn new(state_base: u32, target_q: u32, seed: u32) -> Self {
        Self {
            state_base,
            target_q,
            rng_state: seed,
        }
    }

    #[inline(always)]
    const fn port_base(&self, port: u8) -> u32 {
        let off = if (port & 1) == 0 {
            0
        } else {
            L4S_PORT_STATE_SIZE
        };
        self.state_base.wrapping_add(off)
    }

    #[inline(always)]
    const fn qsample_base(&self, q: u8) -> u32 {
        let idx = (q & 3) as u32;
        self.state_base
            .wrapping_add(L4S_QSTATE_OFF)
            .wrapping_add(idx << 4)
    }

    /// Prepare the 512 B L4S shared window (`npu_l4s.c:84-99`: `l4s_state_prepare`).
    ///
    /// Preserves existing counters if both Port 0 and Port 1 already have `L4S_STATE_MAGIC`.
    pub fn init_window<H: MmioOps + CacheOps>(&self, hal: &H) {
        if hal.read32(self.port_base(0).wrapping_add(port_off::MAGIC)) == L4S_STATE_MAGIC
            && hal.read32(self.port_base(1).wrapping_add(port_off::MAGIC)) == L4S_STATE_MAGIC
        {
            return;
        }
        self.reset_window(hal);
    }

    /// Unconditionally zero and initialize the 512 B L4S shared window.
    ///
    /// Seeds Port 0 with `self.rng_state` and Port 1 with `self.rng_state ^ 0x1BDC_B3D2`
    /// (matching C's `0x9E37_79B9` / `0x85EB_CA6B` when `seed == 0x9E37_79B9`, `npu_l4s.c:93,96`).
    pub fn reset_window<H: MmioOps + CacheOps>(&self, hal: &H) {
        let mut off = 0u32;
        while off < L4S_STATE_SIZE {
            hal.write32(self.state_base.wrapping_add(off), 0);
            off += 4;
        }
        let mut p = 0u8;
        while p < L4S_PORT_COUNT as u8 {
            let pb = self.port_base(p);
            hal.write32(pb.wrapping_add(port_off::MAGIC), L4S_STATE_MAGIC);
            let port_seed = if p == 0 {
                self.rng_state
            } else {
                self.rng_state ^ 0x1BDC_B3D2
            };
            hal.write32(pb.wrapping_add(port_off::RNG), port_seed);
            p += 1;
        }
        hal.wmb();
    }

    /// Update PI2 marking probability from a sampled queue length `qlen` for `(port, q)`.
    /// Clamps `err` to `i16` before PI2 step, saves previous `qlen` to `LAST_QLEN`
    /// (`npu_l4s.c:126-127`), and stores the clamped error back.
    #[inline(always)]
    pub fn update_qlen<H: MmioOps + CacheOps>(&self, hal: &H, port: u8, q: u8, qlen: u32) -> u16 {
        let pb = self.port_base(port);
        let prev_qlen = hal.read32(pb.wrapping_add(port_off::QLEN));
        let old_prob = hal.read32(pb.wrapping_add(port_off::PROB)) as u16;
        let prev_err = hal.read32(pb.wrapping_add(port_off::LAST_ERR)) as i32 as i16;
        let err = (qlen as i32).wrapping_sub(self.target_q as i32);
        let (new_prob, clamped_err) = aqm_pi2_step(old_prob, err, prev_err);

        hal.write32(pb.wrapping_add(port_off::LAST_QLEN), prev_qlen);
        hal.write32(pb.wrapping_add(port_off::QLEN), qlen);
        hal.write32(pb.wrapping_add(port_off::PROB), new_prob as u32);
        hal.write32(pb.wrapping_add(port_off::LAST_ERR), (clamped_err as i32) as u32);
        let sc = hal.read32(pb.wrapping_add(port_off::SAMPLE_CNT));
        hal.write32(pb.wrapping_add(port_off::SAMPLE_CNT), sc.wrapping_add(1));

        let qb = self.qsample_base(q);
        hal.write32(qb.wrapping_add(qsample_off::QLEN), qlen);
        hal.write32(qb.wrapping_add(qsample_off::PROB), new_prob as u32);
        hal.wmb();
        new_prob
    }

    /// Process one Ethernet frame on `(port, q)` matching `npu_l4s.c`: `l4s_classify`:
    /// - Increments `PKTS` (`+0x04`) and `WIN_PKTS` (`+0x30`).
    /// - ECT(1) (L4S): unconditional CE mark when `qlen >= target_q`, else mark with
    ///   `p2 = min(2 * prob, 65535)` (`prob.saturating_add(prob)`, 1 RNG draw, zero mul).
    /// - ECT(0) (Classic): when `classic_ecn` enabled, mark with `p^2` (2 independent draws).
    /// - CE: returns `L4sAction::AlreadyCe` without touching `WIN_MARKS` (`+0x34`).
    /// - Not-ECT: drop when `qlen > 2 * target_q || prob == 65535`, updating `DROPS` & `NOT_ECT_DROPS`.
    #[inline(always)]
    pub fn process_packet<H: MmioOps>(
        &mut self,
        hal: &H,
        ctl: AqmCtl,
        port: u8,
        q: u8,
        pkt_addr: u32,
        pkt_len: u32,
    ) -> L4sAction {
        if !ctl.bridge_l4s() {
            return L4sAction::Pass;
        }
        let pb = self.port_base(port);
        let pkts = hal.read32(pb.wrapping_add(port_off::PKTS));
        hal.write32(pb.wrapping_add(port_off::PKTS), pkts.wrapping_add(1));
        let wp = hal.read32(pb.wrapping_add(port_off::WIN_PKTS));
        hal.write32(pb.wrapping_add(port_off::WIN_PKTS), wp.wrapping_add(1));

        let qlen = hal.read32(pb.wrapping_add(port_off::QLEN));
        let prob = hal.read32(pb.wrapping_add(port_off::PROB)) as u16;
        let pkt_addr = crate::ecn::to_uncached_addr(pkt_addr);
        let (cp, loc) = match crate::ecn::classify_ecn_loc(hal, pkt_addr, pkt_len) {
            Some(v) => v,
            None => return L4sAction::Pass,
        };
        let qb = self.qsample_base(q);

        match cp {
            EcnCodepoint::Ce => L4sAction::AlreadyCe,
            EcnCodepoint::Ect1 => {
                let p2 = prob.saturating_add(prob); // min(2 * prob, 65535), zero multiply
                let should_mark = qlen >= self.target_q
                    || (p2 > 0 && (p2 == 65_535 || aqm_rand16(&mut self.rng_state) < p2));
                if !should_mark {
                    return L4sAction::Pass;
                }
                if crate::ecn::try_mark_ce_at(hal, pkt_addr, loc, false) == EcnResult::MarkedL4s {
                    let m = hal.read32(pb.wrapping_add(port_off::MARKS));
                    hal.write32(pb.wrapping_add(port_off::MARKS), m.wrapping_add(1));
                    let lm = hal.read32(pb.wrapping_add(port_off::L4S_MARKS));
                    hal.write32(pb.wrapping_add(port_off::L4S_MARKS), lm.wrapping_add(1));
                    let wm = hal.read32(pb.wrapping_add(port_off::WIN_MARKS));
                    hal.write32(pb.wrapping_add(port_off::WIN_MARKS), wm.wrapping_add(1));
                    let qm = hal.read32(qb.wrapping_add(qsample_off::MARKS));
                    hal.write32(qb.wrapping_add(qsample_off::MARKS), qm.wrapping_add(1));
                    hal.write32(pb.wrapping_add(port_off::RNG), self.rng_state);
                    return L4sAction::MarkedL4s;
                }
                L4sAction::Pass
            }
            EcnCodepoint::Ect0 => {
                if !ctl.classic_ecn() {
                    if qlen > (self.target_q << 1) || prob == 65_535 {
                        let d = hal.read32(pb.wrapping_add(port_off::DROPS));
                        hal.write32(pb.wrapping_add(port_off::DROPS), d.wrapping_add(1));
                        let nd = hal.read32(pb.wrapping_add(port_off::NOT_ECT_DROPS));
                        hal.write32(pb.wrapping_add(port_off::NOT_ECT_DROPS), nd.wrapping_add(1));
                        let qd = hal.read32(qb.wrapping_add(qsample_off::DROPS));
                        hal.write32(qb.wrapping_add(qsample_off::DROPS), qd.wrapping_add(1));
                        return L4sAction::Drop;
                    }
                    return L4sAction::Pass;
                }
                if prob == 0 {
                    return L4sAction::Pass;
                }
                let hit = prob == 65_535
                    || (aqm_rand16(&mut self.rng_state) < prob
                        && aqm_rand16(&mut self.rng_state) < prob);
                hal.write32(pb.wrapping_add(port_off::RNG), self.rng_state);
                if !hit {
                    return L4sAction::Pass;
                }
                if crate::ecn::try_mark_ce_at(hal, pkt_addr, loc, true) == EcnResult::MarkedClassic
                {
                    let m = hal.read32(pb.wrapping_add(port_off::MARKS));
                    hal.write32(pb.wrapping_add(port_off::MARKS), m.wrapping_add(1));
                    let cm = hal.read32(pb.wrapping_add(port_off::CLASSIC_MARKS));
                    hal.write32(pb.wrapping_add(port_off::CLASSIC_MARKS), cm.wrapping_add(1));
                    let wm = hal.read32(pb.wrapping_add(port_off::WIN_MARKS));
                    hal.write32(pb.wrapping_add(port_off::WIN_MARKS), wm.wrapping_add(1));
                    let qm = hal.read32(qb.wrapping_add(qsample_off::MARKS));
                    hal.write32(qb.wrapping_add(qsample_off::MARKS), qm.wrapping_add(1));
                    return L4sAction::MarkedClassic;
                }
                L4sAction::Pass
            }
            EcnCodepoint::NotEct => {
                if qlen > (self.target_q << 1) || prob == 65_535 {
                    let d = hal.read32(pb.wrapping_add(port_off::DROPS));
                    hal.write32(pb.wrapping_add(port_off::DROPS), d.wrapping_add(1));
                    let nd = hal.read32(pb.wrapping_add(port_off::NOT_ECT_DROPS));
                    hal.write32(pb.wrapping_add(port_off::NOT_ECT_DROPS), nd.wrapping_add(1));
                    let qd = hal.read32(qb.wrapping_add(qsample_off::DROPS));
                    hal.write32(qb.wrapping_add(qsample_off::DROPS), qd.wrapping_add(1));
                    return L4sAction::Drop;
                }
                L4sAction::Pass
            }
        }
    }

    /// Periodic 10-second log-window rotation matching `npu_l4s.c:280-313`
    /// (`log_phase` at `+0x2C`, `win_pkts` at `+0x30`, `win_marks` at `+0x34`).
    ///
    /// Caller passes `at_boundary` (e.g. from a shift/mask or monotonic timer, avoiding `%`).
    /// When `at_boundary` is `false`, clears `log_phase` to `0` and returns `None`.
    /// When `at_boundary` is `true` and `log_phase == 0`, latches `log_phase = 1`, resets
    /// `win_pkts` and `win_marks` to `0`, and returns `Some((win_pkts, win_marks))`.
    #[inline(always)]
    pub fn tick_log_window<H: MmioOps>(
        &self,
        hal: &H,
        port: u8,
        at_boundary: bool,
    ) -> Option<(u32, u32)> {
        let pb = self.port_base(port);
        if !at_boundary {
            hal.write32(pb.wrapping_add(port_off::LOG_PHASE), 0);
            return None;
        }
        if hal.read32(pb.wrapping_add(port_off::LOG_PHASE)) != 0 {
            return None;
        }
        let win_pkts = hal.read32(pb.wrapping_add(port_off::WIN_PKTS));
        let win_marks = hal.read32(pb.wrapping_add(port_off::WIN_MARKS));
        hal.write32(pb.wrapping_add(port_off::LOG_PHASE), 1);
        hal.write32(pb.wrapping_add(port_off::WIN_PKTS), 0);
        hal.write32(pb.wrapping_add(port_off::WIN_MARKS), 0);
        Some((win_pkts, win_marks))
    }

    /// Read back a port's counters from the 512 B shared window.
    pub fn read_port_stats<H: MmioOps>(&self, hal: &H, port: u8) -> L4sPortStats {
        let pb = self.port_base(port);
        L4sPortStats {
            pkts: hal.read32(pb.wrapping_add(port_off::PKTS)),
            marks: hal.read32(pb.wrapping_add(port_off::MARKS)),
            drops: hal.read32(pb.wrapping_add(port_off::DROPS)),
            l4s_marks: hal.read32(pb.wrapping_add(port_off::L4S_MARKS)),
            classic_marks: hal.read32(pb.wrapping_add(port_off::CLASSIC_MARKS)),
            qlen: hal.read32(pb.wrapping_add(port_off::QLEN)),
            prob: hal.read32(pb.wrapping_add(port_off::PROB)) as u16,
            log_phase: hal.read32(pb.wrapping_add(port_off::LOG_PHASE)),
            win_pkts: hal.read32(pb.wrapping_add(port_off::WIN_PKTS)),
            win_marks: hal.read32(pb.wrapping_add(port_off::WIN_MARKS)),
            not_ect_drops: hal.read32(pb.wrapping_add(port_off::NOT_ECT_DROPS)),
            last_qlen: hal.read32(pb.wrapping_add(port_off::LAST_QLEN)),
        }
    }

    /// Read back one 16 B queue sample entry.
    pub fn read_qsample<H: MmioOps>(&self, hal: &H, q: u8) -> L4sQSample {
        let qb = self.qsample_base(q);
        L4sQSample {
            qlen: hal.read32(qb.wrapping_add(qsample_off::QLEN)),
            prob: hal.read32(qb.wrapping_add(qsample_off::PROB)),
            marks: hal.read32(qb.wrapping_add(qsample_off::MARKS)),
            drops: hal.read32(qb.wrapping_add(qsample_off::DROPS)),
        }
    }
}
