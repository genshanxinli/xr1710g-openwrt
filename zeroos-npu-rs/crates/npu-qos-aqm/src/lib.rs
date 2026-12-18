//! AN7581 Compact 24 KiB STA-QLimit / AQM (`type 41`) and L4S ECN engine.
//!
//! Strictly `#![no_std]`, `#![forbid(unsafe_code)]`, zero external dependencies,
//! and zero per-frame divide/modulo instructions (hardware `mul` only).

#![no_std]
#![forbid(unsafe_code)]

pub mod ecn;
pub mod l4s;
pub mod mib;
pub mod sta_q;

pub use ecn::{classify_ecn, try_mark_ce, EcnCodepoint, EcnResult};
pub use l4s::{
    L4sAction, L4sEngine, L4sPortStats, L4sQSample, L4S_PASS_BUDGET, L4S_PORT_COUNT,
    L4S_PORT_STATE_SIZE, L4S_QSTATE_OFF, L4S_SAMPLE_PERIOD, L4S_STATE_BASE, L4S_STATE_MAGIC,
    L4S_STATE_PHYS, L4S_STATE_SIZE,
};
pub use mib::{
    aqm_flags, aqm_pi2_step, aqm_rand16, parse_aqm_ctl, read_aqm_ctl, AqmCtl, AQM_MAGIC,
    NPU_MIB_AQM,
};
pub use sta_q::{
    StaQCfg, StaQDecision, StaQEngine, StaQMode, STA_Q41_AQM_OFF, STA_Q41_DONE_OFF,
    STA_Q41_PROBE_OFF, STA_Q41_SENT_OFF, STA_Q41_TOTAL_SIZE, STA_Q_NONE, STA_Q_PROBE_LOST,
    STA_Q_STAS, STA_Q_TICK_SHIFT, STA_Q_TOKENS, TX_BUF_STATE_MASK, TX_BUF_WCID_INVALID,
    TX_BUF_WCID_MASK, TX_BUF_WCID_SHIFT,
};

#[cfg(test)]
mod tests {
    extern crate std;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use npu_hal_iface::{CacheOps, CycleCounter, MmioOps};

    use super::*;

    struct MockHal {
        mem: RefCell<BTreeMap<u32, u8>>,
        cycles: Cell<u32>,
    }

    impl MockHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(0),
            }
        }
    }

    impl MmioOps for MockHal {
        fn read8(&self, addr: u32) -> u8 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write8(&self, addr: u32, val: u8) {
            self.mem.borrow_mut().insert(addr, val);
        }
        fn read16(&self, addr: u32) -> u16 {
            let lo = self.read8(addr) as u16;
            let hi = self.read8(addr.wrapping_add(1)) as u16;
            lo | (hi << 8)
        }
        fn write16(&self, addr: u32, val: u16) {
            self.write8(addr, val as u8);
            self.write8(addr.wrapping_add(1), (val >> 8) as u8);
        }
        fn read32(&self, addr: u32) -> u32 {
            let b0 = self.read8(addr) as u32;
            let b1 = self.read8(addr.wrapping_add(1)) as u32;
            let b2 = self.read8(addr.wrapping_add(2)) as u32;
            let b3 = self.read8(addr.wrapping_add(3)) as u32;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.write8(addr, val as u8);
            self.write8(addr.wrapping_add(1), (val >> 8) as u8);
            self.write8(addr.wrapping_add(2), (val >> 16) as u8);
            self.write8(addr.wrapping_add(3), (val >> 24) as u8);
        }
    }

    impl CacheOps for MockHal {
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        fn fence_rw(&self) {}
        fn rmb(&self) {}
        fn wmb(&self) {}
    }

    impl CycleCounter for MockHal {
        fn mcycle(&self) -> u32 {
            self.cycles.get()
        }
    }

    fn write_ipv4_pkt(hal: &MockHal, base: u32, tos: u8, csum: u16) {
        // 14 B Ethernet header (EtherType 0x0800) + 20 B IPv4 header.
        hal.write8(base + 12, 0x08);
        hal.write8(base + 13, 0x00);
        hal.write8(base + 14, 0x45); // v4, ihl=5
        hal.write8(base + 15, tos);
        hal.write8(base + 24, (csum >> 8) as u8);
        hal.write8(base + 25, (csum & 0xFF) as u8);
    }

    fn ipv4_header_ones_comp_sum(hal: &MockHal, base: u32) -> u16 {
        let mut sum = 0u32;
        for i in 0..10u32 {
            let hi = hal.read8(base + 14 + i * 2) as u32;
            let lo = hal.read8(base + 14 + i * 2 + 1) as u32;
            sum += (hi << 8) | lo;
        }
        while (sum >> 16) != 0 {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
        !(sum as u16)
    }

    /// Exhaustively verify RFC 1624 incremental IPv4 checksum update across all 65,536
    /// possible `old_csum` values for both ECT(1) (delta=2) and ECT(0) (delta=1).
    #[test]
    fn test_rfc1624_ipv4_checksum_exhaustive_all_65536() {
        let hal = MockHal::new();
        let pkt = 0x1000;
        for (tos_in, expected_res) in [
            (0x01u8, EcnResult::MarkedL4s),
            (0x02u8, EcnResult::MarkedClassic),
        ] {
            let delta = (0x03u32) - (tos_in as u32);
            for old_csum in 0u32..=0xFFFFu32 {
                write_ipv4_pkt(&hal, pkt, tos_in, old_csum as u16);
                let res = try_mark_ce(&hal, pkt, 64, true);
                assert_eq!(res, expected_res);
                assert_eq!(hal.read8(pkt + 15), 0x03);
                let got = ((hal.read8(pkt + 24) as u16) << 8) | (hal.read8(pkt + 25) as u16);

                // Exact RFC 1624 Eq. (3) / ClankerNPU npu_aqm.c:171-178 reference:
                let mut s = (!old_csum & 0xFFFF) + delta;
                s = (s & 0xFFFF) + (s >> 16);
                let expected = (!s & 0xFFFF) as u16;
                assert_eq!(got, expected, "tos={tos_in:#x} old_csum={old_csum:#06x}");
            }
        }
        // Also verify full 20-byte IPv4 header checksum validates to 0 after marking.
        for tos_in in [0x01u8, 0x02u8, 0x29u8, 0xB8u8 | 0x01, 0xFCu8 | 0x02] {
            write_ipv4_pkt(&hal, pkt, tos_in, 0);
            let orig_csum = ipv4_header_ones_comp_sum(&hal, pkt);
            write_ipv4_pkt(&hal, pkt, tos_in, orig_csum);
            assert_eq!(ipv4_header_ones_comp_sum(&hal, pkt), 0);
            let res = try_mark_ce(&hal, pkt, 64, true);
            assert!(matches!(res, EcnResult::MarkedL4s | EcnResult::MarkedClassic));
            assert_eq!(ipv4_header_ones_comp_sum(&hal, pkt), 0);
        }
    }

    #[test]
    fn test_type41_24kib_layout_and_oob_safety() {
        assert_eq!(STA_Q41_TOTAL_SIZE, 24_576);
        assert!(STA_Q41_SENT_OFF + STA_Q_STAS * 2 <= STA_Q41_DONE_OFF);
        assert!(STA_Q41_DONE_OFF + STA_Q_STAS * 2 <= STA_Q41_AQM_OFF);
        assert!(STA_Q41_AQM_OFF + STA_Q_STAS * 12 <= STA_Q41_PROBE_OFF);
        assert_eq!(STA_Q41_PROBE_OFF + STA_Q_STAS * 8, STA_Q41_TOTAL_SIZE);

        let hal = MockHal::new();
        assert_eq!(StaQEngine::inflight(&hal, 0, 5), 0);
        assert_eq!(StaQEngine::inflight(&hal, 0x2000, 1024), 0);
        assert_eq!(StaQEngine::delay_ticks(&hal, 0, 5), 0);
        assert_eq!(StaQEngine::delay_ticks(&hal, 0x2000, 1024), 0);
        assert_eq!(StaQEngine::record_done_tok(&hal, 0x2000, 0x8000, 13_312), None);
    }

    #[test]
    fn test_l4s_step_ecn_below_min_q_and_lost_probe_clear() {
        let hal = MockHal::new();
        let q41 = 0x10_0000;
        let bstate = 0x20_0000;
        let pkt = 0x30_0000;
        let wcid = 7u16;

        // 1. Send 1 packet (inflight = 1, well below min_q = 64) at cycle 0.
        hal.cycles.set(0);
        StaQEngine::record_sent(&hal, q41, bstate, wcid, 10);
        assert_eq!(StaQEngine::inflight(&hal, q41, wcid), 1);

        // Advance time past delay_target (5ms ~= 55 ticks; 60 ticks = 60 << 16 cycles).
        hal.cycles.set(60u32 << STA_Q_TICK_SHIFT);
        assert_eq!(StaQEngine::delay_ticks(&hal, q41, wcid), 60);

        let mut eng = StaQEngine::new(0x1234_5678);
        let ctl = AqmCtl {
            valid: true,
            epoch: 1,
            flags: aqm_flags::EN | aqm_flags::STA_ECN | aqm_flags::STA_DROP,
        };
        let cfg = StaQCfg::new(q41, bstate, ctl, StaQMode::Hybrid);

        // ECT(1) packet MUST be step-marked CE even though inflight=1 < min_q=64.
        write_ipv4_pkt(&hal, pkt, 0x01, 0);
        let csum = ipv4_header_ones_comp_sum(&hal, pkt);
        write_ipv4_pkt(&hal, pkt, 0x01, csum);
        let dec = eng.check_enqueue(&hal, &cfg, wcid, pkt, 64);
        assert_eq!(dec, StaQDecision::MarkedEcn);
        assert_eq!(hal.read8(pkt + 15), 0x03);
        assert_eq!(ipv4_header_ones_comp_sum(&hal, pkt), 0);

        // 2. Advance past STA_Q_PROBE_LOST (5000 ticks): delay_ticks must clear lost probe.
        hal.cycles.set((STA_Q_PROBE_LOST as u32 + 10) << STA_Q_TICK_SHIFT);
        assert_eq!(StaQEngine::delay_ticks(&hal, q41, wcid), 0);
        let probe_tok = hal.read16(q41 + STA_Q41_PROBE_OFF + (wcid as u32) * 8);
        assert_eq!(probe_tok, STA_Q_NONE);
    }

    #[test]
    fn test_codel_pacing_next_last_and_pi2_10ms_target() {
        let hal = MockHal::new();
        let q41 = 0x10_0000;
        let bstate = 0x20_0000;
        let pkt = 0x30_0000;
        let wcid = 12u16;

        let ctl = AqmCtl {
            valid: true,
            epoch: 1,
            flags: aqm_flags::EN | aqm_flags::STA_ECN | aqm_flags::STA_DROP,
        };
        let mut cfg = StaQCfg::new(q41, bstate, ctl, StaQMode::Hybrid);
        cfg.min_q = 4;
        assert_eq!(cfg.frame_limit, 512);
        assert_eq!(cfg.delay_target_ticks, 12);
        assert_eq!(cfg.pi2_target_ticks, 122);
        assert_eq!(cfg.interval_ticks, 1220);

        // Enqueue 4 packets (inflight == min_q == 4) at tick 0.
        hal.cycles.set(0);
        for t in 0..4u16 {
            StaQEngine::record_sent(&hal, q41, bstate, wcid, t);
        }

        // At delay = 20 ticks (~1.64 ms @ 800 MHz: >= 1 ms L4S step, < 10 ms PI2 target):
        // ECT(1) MUST be step-marked CE, while PI2 err = 20 - 122 < 0 keeps prob == 0.
        hal.cycles.set(20u32 << STA_Q_TICK_SHIFT);
        let mut eng = StaQEngine::new(0xBEEF);
        write_ipv4_pkt(&hal, pkt, 0x01, 0);
        let csum = ipv4_header_ones_comp_sum(&hal, pkt);
        write_ipv4_pkt(&hal, pkt, 0x01, csum);
        assert_eq!(eng.check_enqueue(&hal, &cfg, wcid, pkt, 512), StaQDecision::MarkedEcn);
        let prob = hal.read16(q41 + STA_Q41_AQM_OFF + (wcid as u32) * 12);
        assert_eq!(prob, 0);

        // At delay = 150 ticks (>= 10 ms delay_max_ticks):
        // 1st Not-ECT arms ABOVE; after interval_ticks, 1st large Not-ECT drops and sets NEXT,
        // and immediate 2nd large Not-ECT before NEXT MUST pass (CoDel pacing, no burst drop).
        write_ipv4_pkt(&hal, pkt, 0x00, 0);
        hal.cycles.set(150u32 << STA_Q_TICK_SHIFT);
        assert_eq!(eng.check_enqueue(&hal, &cfg, wcid, pkt, 512), StaQDecision::Pass);
        hal.cycles.set((150u32 + cfg.interval_ticks as u32) << STA_Q_TICK_SHIFT);
        assert_eq!(
            eng.check_enqueue(&hal, &cfg, wcid, pkt, 512),
            StaQDecision::DropDelayLimit
        );
        // Immediately next packet (same tick < next_ts) must Pass under CoDel pacing.
        assert_eq!(eng.check_enqueue(&hal, &cfg, wcid, pkt, 512), StaQDecision::Pass);
    }

    #[test]
    fn test_snapshot_ctl_and_check_enqueue_with_ctl_equivalence_and_codel_boundaries() {
        use crate::sta_q::*;
        let hal = MockHal::new();
        let q41 = 0x10_0000;
        let bstate = 0x20_0000;
        let pkt = 0x30_0000;
        let wcid = 9u16;

        // 1. snapshot_ctl matches snapshot_cfg.ctl verbatim across disabled/enabled MIB13 states.
        let ctl_disabled = StaQEngine::snapshot_ctl(&hal);
        let cfg_disabled = StaQEngine::snapshot_cfg(&hal, q41, bstate, StaQMode::Hybrid);
        assert_eq!(ctl_disabled, cfg_disabled.ctl);
        assert!(!ctl_disabled.valid);

        let mib13 = crate::NPU_MIB_AQM;
        let raw_en = (aqm_flags::EN | aqm_flags::STA_DROP) as u32
            | (3u32 << 8)
            | (0xA5u32 << 24);
        hal.write32(mib13, raw_en);
        let ctl_en = StaQEngine::snapshot_ctl(&hal);
        let cfg_en = StaQEngine::snapshot_cfg(&hal, q41, bstate, StaQMode::Hybrid);
        assert_eq!(ctl_en, cfg_en.ctl);
        assert!(ctl_en.valid);
        assert!(ctl_en.enabled());

        // 2. check_enqueue_with_ctl skips delay_ticks when ECN disabled & inflight < min_q,
        //    matching check_enqueue decision without touching mcycle unnecessarily.
        let mut eng = StaQEngine::new(0x55AA);
        hal.cycles.set(0);
        StaQEngine::record_sent(&hal, q41, bstate, wcid, 1);
        let dec = eng.check_enqueue_with_ctl(&hal, q41, bstate, ctl_en, StaQMode::Hybrid, wcid, pkt, 512);
        assert_eq!(dec, StaQDecision::Pass);

        // 3. CoDel cnt < last_count underflow guard (must saturate to 0, never wrap to u16::MAX).
        let aqm_entry = q41 + STA_Q41_AQM_OFF + (wcid as u32) * STA_Q_AQM_STRIDE;
        hal.write8(aqm_entry + STA_Q_AQM_FLAGS_OFF, STA_Q_FLAG_ABOVE);
        hal.write8(aqm_entry + STA_Q_AQM_LAST_OFF, 5); // last_count = 5 (> count)
        hal.write16(aqm_entry + STA_Q_AQM_COUNT_OFF, 1); // count = 1
        hal.write16(aqm_entry + STA_Q_AQM_ABOVE_OFF, 100); // above_ts = 100 (<= now_tick 200)
        hal.write16(aqm_entry + STA_Q_AQM_NEXT_OFF, 150); // next_ts = 150 (recent)
        // Set inflight >= min_q (64) and delay >= delay_max_ticks (110).
        hal.write16(q41 + (wcid as u32) * 2, 64);
        hal.write32(q41 + STA_Q41_PROBE_OFF + (wcid as u32) * STA_Q_PROBE_STRIDE, 1); // tok=1, ts=0
        hal.cycles.set(200u32 << STA_Q_TICK_SHIFT);
        let dec2 = eng.check_enqueue_with_ctl(&hal, q41, bstate, ctl_en, StaQMode::Hybrid, wcid, pkt, 512);
        assert_eq!(dec2, StaQDecision::DropDelayLimit);
        let new_cnt = hal.read16(aqm_entry + STA_Q_AQM_COUNT_OFF);
        assert_eq!(new_cnt, 1, "CoDel count must saturate at 1, never wrap to u16::MAX");

        // 4. codel_control_law boundary sweep (zero overflow / zero panic).
        for &interval in &[0u16, 1, 110, 1100, u16::MAX] {
            for &count in &[0u16, 1, 2, 3, 4, 16, 255, 256, 1024, u16::MAX] {
                let d = StaQEngine::codel_control_law(interval, count);
                assert!(d <= interval.max(1));
            }
        }
    }

    #[test]
    fn sta_q41_init_all_zeroes_counters_and_arms_probe_none() {
        let hal = MockHal::new();
        let q41 = 0x3E86_8000;
        // Dirty head/tail of sent, done, aqm, and probe regions before init_all.
        hal.write32(q41 + STA_Q41_SENT_OFF, 0x1234_5678);
        hal.write32(q41 + STA_Q41_DONE_OFF + 0x7FC, 0xDEAD_BEEF);
        hal.write32(q41 + STA_Q41_AQM_OFF + 0x100, 0xCAFE_BABE);
        hal.write32(q41 + STA_Q41_PROBE_OFF, 0x0001_0002);
        hal.write32(q41 + STA_Q41_PROBE_OFF + 4, 0x0003_0004);
        hal.write32(q41 + STA_Q41_TOTAL_SIZE - 8, 0x5555_6666);
        hal.write32(q41 + STA_Q41_TOTAL_SIZE - 4, 0x7777_8888);

        StaQEngine::init_all(&hal, q41);

        assert_eq!(hal.read32(q41 + STA_Q41_SENT_OFF), 0);
        assert_eq!(hal.read32(q41 + STA_Q41_DONE_OFF + 0x7FC), 0);
        assert_eq!(hal.read32(q41 + STA_Q41_AQM_OFF + 0x100), 0);
        for wcid in [0u32, 1, 511, 1023] {
            let p = q41 + STA_Q41_PROBE_OFF + wcid * 8;
            assert_eq!(hal.read32(p), STA_Q_NONE as u32, "probe[{wcid}].tokts");
            assert_eq!(
                hal.read32(p + 4),
                (STA_Q_NONE as u32) << 16,
                "probe[{wcid}].delay/done_id"
            );
        }
    }

    #[test]
    fn sta_q_probe_single_writer_split_slot_and_same_token_aba_free() {
        let hal = MockHal::new();
        let q41 = 0x3E86_8000;
        let bstate = 0x3E87_0000;
        let wcid = 9u16;
        StaQEngine::init_all(&hal, q41);

        // Round 1: Hart 2 arms tok=42 at tick 10.
        hal.cycles.set(10u32 << STA_Q_TICK_SHIFT);
        StaQEngine::record_sent(&hal, q41, bstate, wcid, 42);
        let p = q41 + STA_Q41_PROBE_OFF + (wcid as u32) * 8;
        let tokts1 = hal.read32(p);
        assert_eq!((tokts1 & 0x3FFF) as u16, 42);

        // Hart 3 completes tok=42 at tick 25 -> delay=15; MUST NOT touch +0 (tokts).
        hal.cycles.set(25u32 << STA_Q_TICK_SHIFT);
        assert_eq!(StaQEngine::record_done_tok(&hal, q41, bstate, 42), Some(wcid));
        assert_eq!(hal.read32(p), tokts1, "Hart 3 must never write +0 (tokts)");
        assert_eq!(hal.read16(p + 4), 15);
        assert_eq!(hal.read16(p + 6), (tokts1 & 0x7FFF) as u16);
        assert_eq!(StaQEngine::delay_ticks(&hal, q41, wcid), 15);

        // Round 2: Hart 2 immediately reuses the SAME tok=42 at tick 30 -> bit 14 toggles,
        // preventing ABA collision with done_id so the new probe stays active.
        hal.cycles.set(30u32 << STA_Q_TICK_SHIFT);
        StaQEngine::record_sent(&hal, q41, bstate, wcid, 42);
        let tokts2 = hal.read32(p);
        assert_ne!(tokts2 & 0x7FFF, tokts1 & 0x7FFF, "generation bit must toggle");
        assert_eq!((tokts2 & 0x3FFF) as u16, 42);

        // While in-flight at tick 60, active probe age = 30 > last_delay (15).
        hal.cycles.set(60u32 << STA_Q_TICK_SHIFT);
        assert_eq!(StaQEngine::delay_ticks(&hal, q41, wcid), 30);

        // Hart 3 completes tok=42 at tick 65 -> delay=35.
        hal.cycles.set(65u32 << STA_Q_TICK_SHIFT);
        assert_eq!(StaQEngine::record_done_tok(&hal, q41, bstate, 42), Some(wcid));
        assert_eq!(hal.read16(p + 4), 35);
        assert_eq!(StaQEngine::delay_ticks(&hal, q41, wcid), 35);
    }

    #[test]
    fn aqm_default_mib13_enables_sta_and_classic_ecn_without_bridge_l4s() {
        let ctl = mib::parse_aqm_ctl(mib::AQM_DEFAULT_MIB13);
        assert!(ctl.enabled());
        assert!(ctl.sta_ecn());
        assert!(ctl.classic_ecn());
        assert!(!ctl.bridge_l4s(), "fake BRIDGE_L4S must stay cleared");
        assert!(!ctl.sta_drop(), "STA_DROP remains opt-in");
    }
}
