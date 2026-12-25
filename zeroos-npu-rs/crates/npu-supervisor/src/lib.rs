#![no_std]
#![forbid(unsafe_code)]

//! AN7581 Stage N2/N3 Supervisor & Governance Core:
//! - Hart 0: W3 50ms self-heal monitor (`MIB15/16`, `.sram_priv 0x3E907800..0x3E908000`,
//!   T6 8-Hart CSR/TLM blackbox snapshot, eMLSR 256-slot stall detector,
//!   and ABI v2 Q8 event aggregation `>= 64` events or `>= 10 ms` with urgent bypass & v1 compat).
//! - Hart 6: Operator scheduler, BYPASS fault circuit breaker, TLM telemetry ring
//!   (`0x441A0000..0x441A4000` uncached alias) with explicit `tlm_sample(lane, bytes)` producer path,
//!   AOT 4x32 KiB slot loader/verifier & sandbox trigger (`0x84180000..0x841A0000`),
//!   and `DP_Arena` (`0x84040000..0x84140000`) controlled reservation interface.
//!
//! 0 `unsafe`, 0 external dependencies, 0 runtime AI/inference code.

pub mod dp_arena;
pub mod emlsr;
pub mod operator;
pub mod tlm;
pub mod w3;

#[cfg(test)]
mod tests {
    extern crate std;
    use core::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::vec::Vec;

    use npu_hal_iface::{regs, CacheOps, CycleCounter, HwMutexGuard, HwMutexOps, MmioOps};

    use crate::dp_arena::{
        mib30_parse_flags, DpArena, DpArenaErr, DpArenaSlot, DP_ARENA_MAX_ACTIVE_BYTES,
        DP_ARENA_S0_SIZE, DP_ARENA_S1_SIZE, DP_ARENA_S2_BASE, DP_ARENA_S3_BASE, DP_ARENA_S4_BASE,
        DP_ARENA_S5_BASE, MIB30_FLAG_DP_ARENA_EN, MIB30_FLAG_Q8_COALESCE_EN,
        MIB30_V2_MAGIC,
    };
    use crate::emlsr::{
        EmlsrMonitor, EMLSR_SLOT_SIZE, EMLSR_TABLE_BASE, EM_OFF_FW_DONE, EM_OFF_FW_SENT,
        EM_OFF_HOST_BA_EPOCH, EM_OFF_HOST_BA_STATE, EM_OFF_HOST_CTL, WCID_SLOT_BASE,
        WCID_SLOT_INVALID, W3_ACTIVE_MASK_OFF, W3_EM_ACTIVE, W3_EM_ARMED, W3_EM_EMLSR,
        W3_EM_PENDING, W3_P1_BA_STALL_TICKS, W3_P1_TX_STALL_TICKS,
    };
    use crate::operator::{
        OperatorFault, OperatorGovernance, OP_OPA2_ABI_MAJOR, OP_OPA2_ABI_MINOR, OP_OPA2_CODE_OFF,
        OP_OPA2_HDR_BYTES, OP_OPA2_RODATA_OFF, OP_OPA2_VERIFIER_PROFILE, OP_SLOT_HEADER_BYTES,
        OP_SLOT_MAGIC, OP_VERIFY_MAGIC,
    };
    use crate::tlm::{
        TlmRing, LANE_RX_ENET, LANE_TUNNEL_H5, LANE_TX_ENET, LANE_W3_SELFHEAL, TLM_BUCKETS,
        TLM_CTL_OFF_AGG_EPOCH, TLM_CTL_OFF_BUCKETS, TLM_CTL_OFF_CLOCK_HZ, TLM_CTL_OFF_DROP_SLOTS,
        TLM_CTL_OFF_FLAGS, TLM_CTL_OFF_HARTS, TLM_CTL_OFF_HEARTBEAT, TLM_CTL_OFF_HIST_SHIFT,
        TLM_CTL_OFF_LANES, TLM_CTL_OFF_LAYOUT, TLM_CTL_OFF_MAGIC, TLM_CTL_OFF_REGION_SIZE,
        TLM_CTL_OFF_RING_DESC_BASE, TLM_CTL_OFF_RING_LOST_LO, TLM_CTL_OFF_RX_BYTES_LO,
        TLM_CTL_OFF_RX_PKTS_LO, TLM_CTL_OFF_SIZE, TLM_CTL_OFF_TX_BYTES_LO, TLM_CTL_OFF_TX_PKTS_LO,
        TLM_CTL_SIZE, TLM_DEFAULT_CLOCK_HZ, TLM_DROP_SLOTS, TLM_F_ENABLED, TLM_F_HIST_ENABLED,
        TLM_HARTS, TLM_LANES, TLM_LANE_DESC_STRIDE, TLM_LANE_OFF_BYTES, TLM_LANE_OFF_PKTS,
        TLM_LANE_OFF_SAMPLES, TLM_LANE_OFF_TX_BYTES, TLM_LANE_OFF_TX_PKTS, TLM_LAYOUT_VERSION,
        TLM_MAGIC, TLM_REC_BYTES, TLM_REGION_SIZE, TLM_RING_UNCACHED_BASE, TLM_SLOTS_PER_LANE,
    };
    use crate::w3::{
        W3HartState, W3Supervisor, MBOX_NOTIFY_MUTEX_ID, T6_BLACKBOX_MAGIC, T6_TRIGGER_HART_BYPASS,
        W3_EVT_HART, W3_F_INJECT, W3_MIB_FLAG_ARM, W3_MIB_FLAG_ARM_INJECT,
        W3_MIB_FLAG_CLEAR_INJECT, W3_MIB_MAGIC, W3_NOTIFY_MAGIC, W3_SH_BLACKBOX_OFF,
        W3_SH_HART_BASE_OFF, W3_SH_HART_STRIDE, W3_SH_REC_BASE_OFF,
    };

    const RV32_NOP: u32 = 0x0000_0013; // addi x0, x0, 0
    const RV32_RET: u32 = 0x0000_8067; // jalr x0, 0(x1)

    struct MockHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        cycles: Cell<u32>,
        busy_mutex_mask: Cell<u32>,
        mutex_acquires: Cell<u32>,
        mutex_releases: Cell<u32>,
        write_log: RefCell<Vec<(u32, u32)>>,
        record_writes: Cell<bool>,
    }

    impl MockHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(0),
                busy_mutex_mask: Cell::new(0),
                mutex_acquires: Cell::new(0),
                mutex_releases: Cell::new(0),
                write_log: RefCell::new(Vec::new()),
                record_writes: Cell::new(false),
            }
        }
        fn set_cycles(&self, c: u32) {
            self.cycles.set(c);
        }
        #[allow(dead_code)]
        fn set_mutex_busy(&self, mutex_id: u8, busy: bool) {
            let bit = 1u32 << (mutex_id & 31);
            let cur = self.busy_mutex_mask.get();
            self.busy_mutex_mask
                .set(if busy { cur | bit } else { cur & !bit });
        }
        fn enable_write_log(&self, en: bool) {
            self.record_writes.set(en);
            if en {
                self.write_log.borrow_mut().clear();
            }
        }
    }

    impl MmioOps for MockHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            if self.record_writes.get() {
                self.write_log.borrow_mut().push((addr, val));
            }
            self.mem.borrow_mut().insert(addr, val);
        }
    }

    impl CacheOps for MockHal {
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        fn dcache_inv_range(&self, _addr: u32, _len: u32) {}
        fn fence_rw(&self) {}
    }

    impl CycleCounter for MockHal {
        fn mcycle(&self) -> u32 {
            self.cycles.get()
        }
        fn cpu_clock_mhz(&self) -> u32 {
            1 // 1 MHz => 50ms = 50_000 cycles, 10ms = 10_000 cycles
        }
    }

    struct MockMutexGuard<'a> {
        hal: &'a MockHal,
        id: u8,
    }
    impl<'a> HwMutexGuard for MockMutexGuard<'a> {
        fn mutex_id(&self) -> u8 {
            self.id
        }
    }
    impl<'a> Drop for MockMutexGuard<'a> {
        fn drop(&mut self) {
            self.hal
                .mutex_releases
                .set(self.hal.mutex_releases.get() + 1);
        }
    }

    impl HwMutexOps for MockHal {
        type Guard<'a> = MockMutexGuard<'a>;
        fn try_lock(&self, mutex_id: u8) -> Option<Self::Guard<'_>> {
            let bit = 1u32 << (mutex_id & 31);
            if (self.busy_mutex_mask.get() & bit) != 0 {
                return None;
            }
            self.mutex_acquires.set(self.mutex_acquires.get() + 1);
            Some(MockMutexGuard {
                hal: self,
                id: mutex_id,
            })
        }
    }

    fn write_opa2_image(hal: &MockHal, base: u32, code_words: &[u32]) {
        let code_size = (code_words.len() as u32) * 4;
        hal.write32(base + 0x00, OP_SLOT_MAGIC);
        hal.write32(base + 0x04, 1 | (OP_OPA2_HDR_BYTES << 16));
        hal.write32(
            base + 0x08,
            (OP_OPA2_ABI_MAJOR as u32) | ((OP_OPA2_ABI_MINOR as u32) << 16),
        );
        hal.write32(base + 0x18, OP_OPA2_CODE_OFF);
        hal.write32(base + 0x1C, code_size);
        hal.write32(base + 0x20, OP_OPA2_RODATA_OFF);
        hal.write32(base + 0x24, 0);
        hal.write32(base + 0x28, OP_OPA2_CODE_OFF);
        hal.write32(base + 0x2C, 1000);
        hal.write32(base + 0x30, 128);
        hal.write32(base + 0x34, OP_OPA2_VERIFIER_PROFILE);
        let cert = base + 0x80;
        hal.write32(cert + 0x00, OP_VERIFY_MAGIC);
        hal.write32(cert + 0x04, OP_OPA2_VERIFIER_PROFILE);
        hal.write32(cert + 0x08, code_words.len() as u32);
        hal.write32(cert + 0x0C, 1);
        hal.write32(cert + 0x10, 64);
        hal.write32(cert + 0x14, 128);
        hal.write32(cert + 0x18, 1000);
        hal.write32(cert + 0x1C, code_size);
        for (i, &w) in code_words.iter().enumerate() {
            hal.write32(base + OP_OPA2_CODE_OFF + (i as u32) * 4, w);
        }
        let mut crc = 0u32;
        let mut off = 0u32;
        while off < 0x7C {
            crc = OperatorGovernance::crc32_word(crc, hal.read32(base + off));
            off += 4;
        }
        off = 0x80;
        while off < regs::OP_SLOT_SIZE {
            crc = OperatorGovernance::crc32_word(crc, hal.read32(base + off));
            off += 4;
        }
        hal.write32(base + 0x7C, crc);
    }

    #[test]
    fn test_dp_arena_mib30_gating_revocation_bounds_and_alias() {
        let hal = MockHal::new();
        let mut arena = DpArena::new(false);

        // ABI v1 default: MIB30 == 0 rejects all v2 operations.
        assert!(!arena.poll_mib30(&hal));
        assert_eq!(arena.reserve(1, 1, 64), Err(DpArenaErr::AbiV2Disabled));
        assert_eq!(arena.release(1), Err(DpArenaErr::AbiV2Disabled));
        assert!(!arena.contains(regs::DP_ARENA_BASE, 64));

        // Bad magic or reserved flag bits rejected.
        assert_eq!(mib30_parse_flags(0xDEAD_0001), None);
        assert_eq!(mib30_parse_flags((MIB30_V2_MAGIC << 16) | 0x0008), Some(0x0008));
        assert_eq!(mib30_parse_flags((MIB30_V2_MAGIC << 16) | 0x0010), None);
        hal.write32(regs::NPU_MIB_V2_EXT, (MIB30_V2_MAGIC << 16) | 0x0080);
        assert!(!arena.poll_mib30(&hal));

        // Valid MIB30 negotiation enables DP_Arena.
        let valid_v2 = (MIB30_V2_MAGIC << 16) | MIB30_FLAG_DP_ARENA_EN;
        hal.write32(regs::NPU_MIB_V2_EXT, valid_v2);
        assert!(arena.poll_mib30(&hal));

        let r = arena.reserve(100, 5, 100).expect("reserve should succeed");
        assert_eq!(r.phys_addr & 63, 0);
        assert_eq!(r.size, 128); // 64B aligned
        assert_eq!(r.try_uncached_alias(), Some(r.phys_addr - 0x4000_0000));
        assert!(arena.contains(r.phys_addr, r.size));
        assert!(!arena.contains(r.phys_addr, 0)); // zero-length rejected
        assert_eq!(arena.reserve(100, 5, 64), Err(DpArenaErr::DuplicateTag));
        assert_eq!(arena.reserve(101, 8, 64), Err(DpArenaErr::InvalidHart));

        // Revoking MIB30 to 0 degrades back to ABI v1 and rejects further v2 access.
        hal.write32(regs::NPU_MIB_V2_EXT, 0);
        assert!(!arena.poll_mib30(&hal));
        assert_eq!(arena.reserve(102, 5, 64), Err(DpArenaErr::AbiV2Disabled));
        assert_eq!(arena.release(100), Err(DpArenaErr::AbiV2Disabled));
        assert!(!arena.contains(r.phys_addr, r.size));
    }

    #[test]
    fn test_w3_q8_coalesce_urgent_bypass_and_mib30_revocation() {
        let hal = MockHal::new();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);

        // Negotiate ABI v2 Q8 coalescing via MIB30.
        let mib30_v2 = (MIB30_V2_MAGIC << 16) | MIB30_FLAG_Q8_COALESCE_EN;
        hal.write32(regs::NPU_MIB_V2_EXT, mib30_v2);
        assert!(w3.sync_mib30_v2(&hal));

        // 63 normal events buffer without posting Q8.
        for i in 0..63u32 {
            assert!(w3.enqueue_event(&hal, W3_EVT_HART, 5, i & 0x3F));
        }
        assert_eq!(w3.q8_posts, 0);
        assert_eq!(w3.pending_q8(), 63);

        // 64th triggers coalesced batch flush.
        assert!(w3.enqueue_event(&hal, W3_EVT_HART, 5, 1));
        assert_eq!(w3.q8_posts, 1);
        assert_eq!(w3.q8_coalesced_batches, 1);
        assert_eq!(w3.pending_q8(), 0);
        // Q8 notify must NOT acquire HW mutex 30 (Hart0/Hart4 Port-0 alias erratum).
        assert_eq!(hal.mutex_acquires.get(), 0);
        assert_eq!(hal.mutex_releases.get(), 0);

        // Host ACK sets MBQ_NOTIFY_CTRL3 DONE (bit 1) before the next notification.
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 1u32 << 1);

        // Urgent event bypasses coalescing immediately even with only 1 pending event.
        assert!(w3.enqueue_urgent_event(&hal, W3_EVT_HART, 6, 0x01));
        assert_eq!(w3.q8_posts, 2);
        assert_eq!(w3.q8_urgent_flushes, 1);
        assert_eq!(w3.pending_q8(), 0);
        // Verify Q8 ABI compliance (`W3Notify` / `struct w3_notify`):
        assert_eq!((hal.read32(regs::mbq_ctrl0(regs::MBQ_NOTIFY)) >> 8) & 0xFF, 0);
        let ctrl1 = hal.read32(regs::mbq_ctrl1(regs::MBQ_NOTIFY));
        let slot = ctrl1 >> 16;
        assert!(slot < 12);
        assert_eq!(ctrl1 & 0xFFFF, 64);
        let rec = regs::W3_BASE + W3_SH_REC_BASE_OFF + slot * 64;
        assert_eq!(hal.read32(rec + 0x00), W3_EVT_HART);
        let rec_seq = hal.read32(rec + 0x04);
        let hdr_prod_seq = hal.read32(regs::W3_BASE + 0x2C);
        assert!(rec_seq > 0 && rec_seq <= hdr_prod_seq);
        assert_eq!(hal.read32(rec + 0x0C), 6);
        assert_eq!(hal.read32(rec + 0x34), W3_NOTIFY_MAGIC);
        assert_eq!(hal.read32(rec + 0x38) & 0x01, 0x01);

        // Buffer 5 events, then revoke MIB30 -> flushes buffered events and restores ABI v1 immediate mode.
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 1u32 << 1);
        for _ in 0..5 {
            assert!(w3.enqueue_event(&hal, W3_EVT_HART, 5, 0));
        }
        assert_eq!(w3.pending_q8(), 5);
        hal.write32(regs::NPU_MIB_V2_EXT, 0);
        assert!(!w3.sync_mib30_v2(&hal));
        assert_eq!(w3.pending_q8(), 0);
        assert_eq!(w3.q8_posts, 3);

        // In ABI v1 mode, single normal event posts immediately.
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 1u32 << 1);
        assert!(w3.enqueue_event(&hal, W3_EVT_HART, 5, 0));
        assert_eq!(w3.q8_posts, 4);
    }

    #[test]
    fn test_w3_hart6_bypass_stall_recovery_and_t6_blackbox() {
        let hal = MockHal::new();
        let mut w3 = W3Supervisor::new(true);
        let mut tlm = TlmRing::new();
        w3.init(&hal);
        tlm.init(&hal, &hal);
        let _ = tlm.tlm_sample(&hal, &hal, &hal, LANE_W3_SELFHEAL, 512);

        // Populate live CSRs for all 8 harts.
        for h in 0..8u8 {
            hal.write32(regs::npu_csr_pc(h), 0x8400_1000 + (h as u32) * 0x10);
            hal.write32(regs::npu_csr_sp(h), 0x8402_0000 + (h as u32) * 0x100);
            hal.write32(regs::npu_csr_ra(h), 0x8400_2000 + (h as u32) * 0x10);
        }

        // Baseline beats for all harts.
        let mut beats = [1u32; 8];
        let mut safe_points = [true; 8];
        safe_points[6] = true; // Hart 6 at safe point => bypassable
        hal.set_cycles(50_000);
        assert!(w3.hart0_poll(&hal, &beats, &safe_points));

        // Stall Hart 6 and Hart 1 for 4 ticks (miss=1..4 => Bypass triggers on tick 5) while others advance.
        let mut saw_bypass_trigger = false;
        for tick in 2..=6u32 {
            for h in 0..8usize {
                if h != 6 && h != 1 {
                    beats[h] = tick;
                }
            }
            hal.set_cycles(tick * 50_000);
            assert!(w3.hart0_poll(&hal, &beats, &safe_points));
            if w3.last_tick_critical_trigger == T6_TRIGGER_HART_BYPASS {
                saw_bypass_trigger = true;
            }
        }

        assert_eq!(w3.harts[6].state, W3HartState::Bypass);
        assert_ne!(w3.bypass_mask & (1 << 6), 0);
        assert!(saw_bypass_trigger);
        // Urgent Q8 bypass fired despite ABI v2 coalescing enabled.
        assert!(w3.q8_urgent_flushes >= 1);

        // Capture T6 Blackbox and verify CSR + TLM + `.sram_priv` mirror (including host-visible T6BB block).
        w3.capture_blackbox(&hal, T6_TRIGGER_HART_BYPASS, tlm.summary_totals());
        assert!(w3.blackbox.valid);
        assert_eq!(w3.blackbox.tlm_total_pkts, 1);
        assert_eq!(w3.blackbox.tlm_total_bytes, 512);
        assert_eq!(w3.blackbox.harts[6].live_pc, 0x8400_1060);
        let h6_sram = regs::W3_BASE + W3_SH_HART_BASE_OFF + 6 * W3_SH_HART_STRIDE;
        assert_eq!(hal.read32(h6_sram + 0x10), 0x8400_1060);
        assert_eq!(hal.read32(h6_sram + 0x14), 0x8402_0600);
        let bb = regs::W3_BASE + W3_SH_BLACKBOX_OFF;
        assert_eq!(hal.read32(bb + 0x00), T6_BLACKBOX_MAGIC);
        assert_eq!(hal.read32(bb + 0x18), 1);   // tlm_total_pkts_lo
        assert_eq!(hal.read32(bb + 0x20), 512); // tlm_total_bytes_lo

        // Hart 1 was marked stalled/non-bypassable; advancing its beat must clear stall_mask bit 1.
        assert_ne!(w3.stall_mask & (1 << 1), 0);
        beats[1] = 100;
        hal.set_cycles(7 * 50_000);
        assert!(w3.hart0_poll(&hal, &beats, &safe_points));
        assert_eq!(w3.stall_mask & (1 << 1), 0);

        // Elapsed-overrun guard (> 5 ticks = > 250 ms gap) must reset baselines without false stalls.
        hal.set_cycles(20 * 50_000);
        assert!(w3.hart0_poll(&hal, &beats, &safe_points));
        assert_eq!(w3.overrun_count, 1);
        assert_eq!(w3.harts[2].miss, 0);
        assert_eq!(w3.harts[2].state, W3HartState::Alive);
    }

    #[test]
    fn test_w3_mutex30_contention_init_clear_blackbox_order_and_mib15_fail_closed() {
        let hal = MockHal::new();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);

        // 1. Previous Q8 record unacked by the host (CTRL3 DONE bit clear) -> event is enqueued
        //    locally, flush_q8_batch defers safely and increments q8_mutex_busy (no HW mutex 30
        //    acquisition; avoids AN7581 Hart0/Hart4 Port-0 alias). Once the host posts DONE, flush succeeds.
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 0x1);
        assert!(w3.enqueue_event(&hal, W3_EVT_HART, 5, 0));
        assert_eq!(w3.q8_posts, 0);
        assert_eq!(w3.q8_mutex_busy, 1);
        assert_eq!(w3.pending_q8(), 1);
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 0x2);
        assert_eq!(w3.flush_q8_batch(&hal), 1);
        assert_eq!(w3.q8_posts, 1);
        assert_eq!(w3.pending_q8(), 0);
        let _ = MBOX_NOTIFY_MUTEX_ID;

        // 2. W3Supervisor::init() must clear stale harts and bypass_mask (#A5-02).
        w3.bypass_mask = 1 << 6;
        w3.stall_mask = 1 << 1;
        w3.harts[6].state = W3HartState::Bypass;
        w3.harts[6].miss = 9;
        w3.init(&hal);
        assert_eq!(w3.bypass_mask, 0);
        assert_eq!(w3.stall_mask, 0);
        assert_eq!(w3.harts[6].state, W3HartState::BeforeLoop);
        assert_eq!(w3.harts[6].miss, 0);

        // 3. capture_blackbox() must zero magic first, write payload, then write T6_BLACKBOX_MAGIC last.
        hal.enable_write_log(true);
        w3.capture_blackbox(&hal, T6_TRIGGER_HART_BYPASS, (42, 4096, 3));
        hal.enable_write_log(false);
        let bb_magic_addr = regs::W3_BASE + W3_SH_BLACKBOX_OFF;
        let log = hal.write_log.borrow();
        let bb_writes: Vec<(u32, u32)> = log
            .iter()
            .copied()
            .filter(|(a, _)| *a >= bb_magic_addr && *a < bb_magic_addr + 0x2C)
            .collect();
        assert!(bb_writes.len() >= 10);
        assert_eq!(bb_writes[0], (bb_magic_addr, 0), "magic must be cleared first");
        assert_eq!(
            *bb_writes.last().unwrap(),
            (bb_magic_addr, T6_BLACKBOX_MAGIC),
            "magic must be published last"
        );

        // 4. handle_mib15() fail-closed on unknown/reserved bits and explicit W3_F_INJECT clear.
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM | W3_MIB_FLAG_ARM_INJECT,
        );
        assert!(w3.handle_mib15(&hal));
        assert_ne!(w3.flags & W3_F_INJECT, 0);

        // Unknown reserved bit (bit 12) must be rejected fail-closed without mutating flags.
        let prev_flags = w3.flags;
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM | (1 << 12),
        );
        assert!(!w3.handle_mib15(&hal));
        assert_eq!(w3.flags, prev_flags);
        assert_eq!(w3.mib15_rejected, 1);

        // Conflicting ARM_INJECT | CLEAR_INJECT must be rejected fail-closed.
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM | W3_MIB_FLAG_ARM_INJECT | W3_MIB_FLAG_CLEAR_INJECT,
        );
        assert!(!w3.handle_mib15(&hal));
        assert_eq!(w3.flags, prev_flags);
        assert_eq!(w3.mib15_rejected, 2);

        // Explicit CLEAR_INJECT clears W3_F_INJECT.
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM | W3_MIB_FLAG_CLEAR_INJECT,
        );
        assert!(w3.handle_mib15(&hal));
        assert_eq!(w3.flags & W3_F_INJECT, 0);
    }

    #[test]
    fn test_emlsr_tx_ba_stall_thresholds() {
        let hal = MockHal::new();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);
        let mut em = EmlsrMonitor::new();

        // Enable WCID 0 and WCID 1 in `.sram_priv` active_mask, and map WCID 0->slot 0, WCID 1->slot 1.
        hal.write32(regs::W3_BASE + W3_ACTIVE_MASK_OFF, 0x0000_0003);
        hal.write32(WCID_SLOT_BASE, 0x0000_0100); // byte 0 = 0 (slot 0), byte 1 = 1 (slot 1)

        // Slot 0: TX stall scenario (inflight = 8 >= 4, tx_done frozen for 4 ticks)
        let s0 = EMLSR_TABLE_BASE;
        hal.write32(s0 + EM_OFF_HOST_CTL, W3_EM_ARMED | W3_EM_EMLSR | W3_EM_ACTIVE | (1 << 8));
        hal.write32(s0 + EM_OFF_FW_SENT, 12);
        hal.write32(s0 + EM_OFF_FW_DONE, 4);

        // Slot 1: BA stall scenario (tx_done advancing, W3_EM_PENDING set, ba_win = 2 >= 1 in hi16, ba_epoch frozen for 10 ticks)
        let s1 = EMLSR_TABLE_BASE + EMLSR_SLOT_SIZE;
        hal.write32(
            s1 + EM_OFF_HOST_CTL,
            W3_EM_ARMED | W3_EM_EMLSR | W3_EM_ACTIVE | W3_EM_PENDING | (1 << 8),
        );
        hal.write32(s1 + EM_OFF_HOST_BA_EPOCH, 7);
        hal.write32(s1 + EM_OFF_HOST_BA_STATE, 2 << 16); // ba_win = 2 in [31:16]
        hal.write32(s1 + EM_OFF_FW_SENT, 10);
        hal.write32(s1 + EM_OFF_FW_DONE, 10);

        // Tick 1..=(TX_STALL_TICKS+1) establishes baselines and triggers TX stall on WCID 0.
        for t in 1..=(W3_P1_TX_STALL_TICKS + 1) {
            w3.wd_beat = t;
            hal.write32(s1 + EM_OFF_FW_SENT, 10 + t);
            hal.write32(s1 + EM_OFF_FW_DONE, 10 + t);
            em.scan_tick(&hal, &mut w3);
        }
        assert_eq!(em.stats.tx_stalls, 1);
        assert_eq!(em.stats.ba_stalls, 0);
        assert!(EmlsrMonitor::is_paused(&hal, 0));

        for t in 1..=W3_P1_BA_STALL_TICKS {
            w3.wd_beat = (W3_P1_TX_STALL_TICKS + 1) + t;
            hal.write32(s1 + EM_OFF_FW_SENT, 100 + t);
            hal.write32(s1 + EM_OFF_FW_DONE, 100 + t);
            em.scan_tick(&hal, &mut w3);
        }
        assert_eq!(em.stats.ba_stalls, 1);
        assert!(EmlsrMonitor::is_paused(&hal, 1));
        assert!(em.stats.events_emitted >= 2);
    }

    #[test]
    fn test_emlsr_wcid_slot_0xff_sentinel_never_aliases_slot_255() {
        let hal = MockHal::new();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);
        let mut em = EmlsrMonitor::new();

        // Mark WCID 0 active, but its wcid->slot mapping is WCID_SLOT_INVALID (0xFF).
        hal.write32(regs::W3_BASE + W3_ACTIVE_MASK_OFF, 0x0000_0001);
        hal.write32(WCID_SLOT_BASE, WCID_SLOT_INVALID as u32);

        // Populate slot 255 with an armed + stalled TX state; sentinel 0xFF must NEVER alias slot 255.
        let s255 = EMLSR_TABLE_BASE + 255 * EMLSR_SLOT_SIZE;
        hal.write32(s255 + EM_OFF_HOST_CTL, W3_EM_ARMED | W3_EM_EMLSR | W3_EM_ACTIVE | (1 << 8));
        hal.write32(s255 + EM_OFF_FW_SENT, 20);
        hal.write32(s255 + EM_OFF_FW_DONE, 4);

        for t in 1..=(W3_P1_TX_STALL_TICKS + 4) {
            w3.wd_beat = t;
            em.scan_tick(&hal, &mut w3);
        }
        assert_eq!(em.stats.tx_stalls, 0);
        assert_eq!(em.stats.events_emitted, 0);
        assert!(!EmlsrMonitor::is_paused(&hal, 255));
    }

    #[test]
    fn test_operator_opa2_bad_base_bounds_and_guard_canary() {
        let hal = MockHal::new();
        let mut gov = OperatorGovernance::new(2);
        gov.init(&hal, &hal);
        assert!(gov.check_canary(&hal));

        // Corrupt middle of 2 KiB SRAM guard window -> must be detected!
        hal.write32(regs::SRAM_GUARD1_BASE + (regs::SRAM_GUARD1_SIZE >> 1), 0xDEAD_BEEF);
        assert!(!gov.check_canary(&hal));
        gov.init(&hal, &hal);
        assert!(gov.check_canary(&hal));

        // Reject arbitrary read_base outside {cached_base, uncached_base}.
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, 0x8400_0000),
            Err(OperatorFault::InvalidSlot)
        );

        // Build valid OPA2 image at uncached alias for slot 0 with valid RV32IMC code.
        let uncached_s0 = regs::OP_SLOT_BASE - regs::NPU_ADDR_MASK;
        write_opa2_image(&hal, uncached_s0, &[RV32_NOP, RV32_NOP, RV32_NOP, RV32_RET]);

        // OPVF cert with impossible insn_count = 10 (> 16/2 = 8) must be rejected.
        hal.write32(uncached_s0 + 0x80 + 0x08, 10);
        assert_eq!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, uncached_s0),
            Err(OperatorFault::BadVerifyMagic)
        );

        // Restore valid image -> loads cleanly from uncached alias.
        write_opa2_image(&hal, uncached_s0, &[RV32_NOP, RV32_NOP, RV32_NOP, RV32_RET]);
        let Ok(meta) = gov.load_and_verify_opa2_slot(&hal, &hal, 0, uncached_s0) else {
            panic!("valid OPA2 image at uncached alias should load");
        };
        assert!(meta.verified);
        assert_eq!(meta.code_size, 16);
    }

    #[test]
    fn test_operator_legacy_rodata_tamper_and_rv32imc_whitelist() {
        let hal = MockHal::new();
        let mut gov = OperatorGovernance::new(2);

        // 1. Legacy load_and_verify_slot must cover rodata in checksum.
        let base = regs::OP_SLOT_BASE;
        let code_size = 8u32;
        let rodata_size = 4u32;
        let entry_off = OP_SLOT_HEADER_BYTES;
        let max_cycles = 1000u32;
        let max_stack = 128u32;
        let rodata_word = 0x1234_5678u32;
        let sum = OP_SLOT_MAGIC
            ^ OP_VERIFY_MAGIC
            ^ code_size
            ^ rodata_size
            ^ entry_off
            ^ max_cycles
            ^ max_stack
            ^ RV32_NOP
            ^ RV32_RET
            ^ rodata_word;
        hal.write32(base + 0, OP_SLOT_MAGIC);
        hal.write32(base + 4, OP_VERIFY_MAGIC);
        hal.write32(base + 8, code_size);
        hal.write32(base + 12, rodata_size);
        hal.write32(base + 16, entry_off);
        hal.write32(base + 20, max_cycles);
        hal.write32(base + 24, max_stack);
        hal.write32(base + 28, sum);
        hal.write32(base + OP_SLOT_HEADER_BYTES, RV32_NOP);
        hal.write32(base + OP_SLOT_HEADER_BYTES + 4, RV32_RET);
        hal.write32(base + OP_SLOT_HEADER_BYTES + 8, rodata_word);
        assert!(gov.load_and_verify_slot(&hal, &hal, 0).is_ok());

        // Tamper rodata word -> must fail with ChecksumMismatch!
        hal.write32(base + OP_SLOT_HEADER_BYTES + 8, rodata_word ^ 0x0000_0001);
        assert_eq!(
            gov.load_and_verify_slot(&hal, &hal, 0),
            Err(OperatorFault::ChecksumMismatch)
        );

        // 2. OPA2 static RV32IMC whitelist must reject privileged/CSR/custom/unsafe instructions.
        let uncached_s1 = regs::OP_SLOT_BASE + regs::OP_SLOT_SIZE - regs::NPU_ADDR_MASK;
        let forbidden_programs: &[(&str, &[u32])] = &[
            ("ecall", &[0x0000_0073, RV32_RET]),
            ("ebreak", &[0x0010_0073, RV32_RET]),
            ("mret", &[0x3020_0073, RV32_RET]),
            ("wfi", &[0x1050_0073, RV32_RET]),
            ("csrrs mstatus", &[0x3000_22F3, RV32_RET]),
            ("custom-0 cctl", &[0x0000_000B, RV32_RET]),
            ("c.ebreak + c.nop", &[0x0001_9002, RV32_RET]),
            ("arbitrary jalr x0, 0(x5)", &[0x0002_8067, RV32_RET]),
            ("oob jal +64", &[0x0400_006F, RV32_RET]),
            // lui x5, 0x1E000; sw x0, 0(x5) -> MMIO write attempt
            ("hardcoded MMIO store", &[0x1E00_02B7, 0x0002_A023, RV32_RET]),
            // lw x5, 0(x0) -> zero-base NULL load
            ("zero-base load", &[0x0000_2283, RV32_RET]),
        ];
        for (name, prog) in forbidden_programs {
            write_opa2_image(&hal, uncached_s1, prog);
            assert_eq!(
                gov.load_and_verify_opa2_slot(&hal, &hal, 1, uncached_s1),
                Err(OperatorFault::IllegalInstruction),
                "forbidden program `{name}` must be rejected"
            );
        }
    }

    #[test]
    fn test_operator_opa2_toctou_staging_isolation() {
        // Custom HAL simulating a malicious host mutating code in shared DRAM right after first read.
        struct ToctouHal {
            inner: MockHal,
            target_addr: u32,
            reads: Cell<u32>,
        }
        impl MmioOps for ToctouHal {
            fn read32(&self, addr: u32) -> u32 {
                let v = self.inner.read32(addr);
                if addr == self.target_addr {
                    let n = self.reads.get() + 1;
                    self.reads.set(n);
                    if n == 1 {
                        // Host attempts TOCTOU overwrite with `ecall` immediately after first read!
                        self.inner.write32(addr, 0x0000_0073);
                    }
                }
                v
            }
            fn write32(&self, addr: u32, val: u32) {
                self.inner.write32(addr, val);
            }
        }
        impl CacheOps for ToctouHal {
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
            fn dcache_inv_range(&self, _addr: u32, _len: u32) {}
            fn fence_rw(&self) {}
        }

        let base_hal = MockHal::new();
        let uncached_s0 = regs::OP_SLOT_BASE - regs::NPU_ADDR_MASK;
        write_opa2_image(&base_hal, uncached_s0, &[RV32_NOP, RV32_RET]);

        let toctou_hal = ToctouHal {
            inner: base_hal,
            target_addr: uncached_s0 + OP_OPA2_CODE_OFF,
            reads: Cell::new(0),
        };
        let mut gov = OperatorGovernance::new(2);
        let res = gov.load_and_verify_opa2_slot(&toctou_hal, &toctou_hal, 0, uncached_s0);
        assert!(res.is_ok(), "staged verification must succeed against TOCTOU");
        // Shared DRAM word was read strictly ONCE (copied into private staging), NEVER written back to shared
        // OP_SLOT_BASE (remains host-tampered 0x0000_0073), and published strictly to NPU-private OP_EXEC_PRIVATE_BASE.
        assert_eq!(toctou_hal.reads.get(), 1);
        assert_eq!(toctou_hal.inner.read32(uncached_s0 + OP_OPA2_CODE_OFF), 0x0000_0073);
        let priv_uncached_s0 = OperatorGovernance::exec_slot_uncached_base(0).unwrap();
        assert_eq!(toctou_hal.inner.read32(priv_uncached_s0 + OP_OPA2_CODE_OFF), RV32_NOP);
        let (staged_slot, staging) = gov.verified_staging();
        assert_eq!(staged_slot, Some(0));
        assert_eq!(staging[(OP_OPA2_CODE_OFF / 4) as usize], RV32_NOP);
    }

    #[test]
    fn test_tlm_layout1_clanker_alignment_and_seqlock() {
        let hal = MockHal::new();
        // Seed stale words in uncached control page, lane span, and ring buffer to prove full zero-clear on init.
        hal.write32(regs::TLM_CTL_BASE + 0x100, 0xDEAD_BEEF);
        hal.write32(regs::TLM_LANE_BASE + 0x1FC, 0xCAFE_BABE);
        hal.write32(TLM_RING_UNCACHED_BASE + 0x10, 0xBAD0_CAFE);

        let mut tlm = TlmRing::new();
        tlm.init(&hal, &hal);

        // Verify cached physical addresses were NEVER written (strictly uncached aliases only).
        assert_eq!(hal.read32(regs::TLM_CTL_PHYS + TLM_CTL_OFF_MAGIC), 0);
        assert_eq!(hal.read32(regs::TLM_LANE_PHYS + TLM_LANE_OFF_PKTS), 0);

        // Verify ClankerNPU `struct tlm_ctl` Layout 1 header fields & full zero-clear at uncached aliases.
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + 0x100), 0);
        assert_eq!(hal.read32(regs::TLM_LANE_BASE + 0x1FC), 0);
        assert_eq!(hal.read32(TLM_RING_UNCACHED_BASE + 0x10), 0);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_MAGIC), TLM_MAGIC);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_LAYOUT), TLM_LAYOUT_VERSION);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_SIZE), TLM_CTL_SIZE);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_REGION_SIZE), TLM_REGION_SIZE);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HARTS), TLM_HARTS);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_LANES), TLM_LANES as u32);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_BUCKETS), TLM_BUCKETS);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_DROP_SLOTS), TLM_DROP_SLOTS);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_CLOCK_HZ), TLM_DEFAULT_CLOCK_HZ);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HIST_SHIFT), 0);
        assert_eq!(
            hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_FLAGS),
            TLM_F_ENABLED | TLM_F_HIST_ENABLED
        );
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH), 0);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HEARTBEAT), 0);

        // Sample RX, Tunnel H5, and TX lanes and verify multi-lane aggregate summing
        hal.set_cycles(1000);
        assert!(tlm.tlm_sample(&hal, &hal, &hal, LANE_RX_ENET, 1500));
        hal.set_cycles(1500);
        assert!(tlm.tlm_sample(&hal, &hal, &hal, LANE_TUNNEL_H5, 600));
        hal.set_cycles(2000);
        assert!(tlm.tlm_sample(&hal, &hal, &hal, LANE_TX_ENET, 512));

        let post_epoch = hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_AGG_EPOCH);
        assert_eq!(post_epoch & 1, 0);
        assert_eq!(post_epoch, 6);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_HEARTBEAT), 3);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_PKTS_LO), 2);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RX_BYTES_LO), 2100);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_PKTS_LO), 1);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_TX_BYTES_LO), 512);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_DESC_BASE), 1);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_DESC_BASE + 16), 1);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_DESC_BASE + 32), 1);

        // Verify ClankerNPU 4-word `tlm_rec` at uncached ring base for lane 0 slot 0:
        // { ts_cycle=1000, (lane=0 << 24) | meta=0, a=1500, b=1 (pkts_lo) }
        assert_eq!(hal.read32(TLM_RING_UNCACHED_BASE + 0x00), 1000);
        assert_eq!(hal.read32(TLM_RING_UNCACHED_BASE + 0x04), 0);
        assert_eq!(hal.read32(TLM_RING_UNCACHED_BASE + 0x08), 1500);
        assert_eq!(hal.read32(TLM_RING_UNCACHED_BASE + 0x0C), 1);

        let rx_desc = regs::TLM_LANE_BASE;
        assert_eq!(hal.read32(rx_desc + TLM_LANE_OFF_PKTS), 1);
        assert_eq!(hal.read32(rx_desc + TLM_LANE_OFF_BYTES), 1500);
        assert_eq!(hal.read32(rx_desc + TLM_LANE_OFF_SAMPLES), 1);

        let tx_desc = regs::TLM_LANE_BASE + TLM_LANE_DESC_STRIDE;
        assert_eq!(hal.read32(tx_desc + TLM_LANE_OFF_TX_PKTS), 1);
        assert_eq!(hal.read32(tx_desc + TLM_LANE_OFF_TX_BYTES), 512);
        assert_eq!(hal.read32(tx_desc + TLM_LANE_OFF_SAMPLES), 1);
    }

    #[test]
    fn test_tlm_uncached_ring_overflow_head_tail_and_ring_lost() {
        let hal = MockHal::new();
        let mut tlm = TlmRing::new();
        tlm.init(&hal, &hal);

        let depth = TLM_SLOTS_PER_LANE as u32;
        // Fill lane 2 (`LANE_TUNNEL_H5`) ring to capacity (64) -> all succeed.
        for i in 0..depth {
            hal.set_cycles(100 + i);
            assert!(tlm.tlm_event(&hal, &hal, &hal, LANE_TUNNEL_H5, 0x00AB_CDEF, i, i * 2));
        }
        // Next 5 records overflow without clobbering unconsumed entries -> return false and increment lost.
        for i in depth..(depth + 5) {
            hal.set_cycles(100 + i);
            assert!(!tlm.tlm_event(&hal, &hal, &hal, LANE_TUNNEL_H5, 0x00AB_CDEF, i, i * 2));
        }
        assert_eq!(tlm.lane_ring_lost(LANE_TUNNEL_H5), 5);
        let desc2 = regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_DESC_BASE + (LANE_TUNNEL_H5 as u32) * 16;
        assert_eq!(hal.read32(desc2 + 0), depth); // head stays at 64
        assert_eq!(hal.read32(desc2 + 4), 0);     // tail stays at 0 (consumer has not drained)
        assert_eq!(hal.read32(desc2 + 8), 5);     // ring[2].lost == 5

        // Verify record in ring slot 4 has exact ClankerNPU 4-word layout (not clobbered by overflow).
        let lane2_base = TLM_RING_UNCACHED_BASE + (LANE_TUNNEL_H5 as u32) * depth * TLM_REC_BYTES;
        let rec4 = lane2_base + 4 * TLM_REC_BYTES;
        assert_eq!(hal.read32(rec4 + 0x00), 104);
        assert_eq!(hal.read32(rec4 + 0x04), ((LANE_TUNNEL_H5 as u32) << 24) | 0x00AB_CDEF);
        assert_eq!(hal.read32(rec4 + 0x08), 4);
        assert_eq!(hal.read32(rec4 + 0x0C), 8);

        // Drain all 64 records via advance_ring_tail -> subsequent tlm_event succeeds and tlm_sample publishes ring_lost.
        assert_eq!(tlm.advance_ring_tail(&hal, &hal, LANE_TUNNEL_H5, depth), depth);
        assert_eq!(hal.read32(desc2 + 4), depth);
        assert!(tlm.tlm_event(&hal, &hal, &hal, LANE_TUNNEL_H5, 1, 7, 8));
        assert_eq!(hal.read32(desc2 + 0), depth + 1);
        assert_eq!(tlm.lane_ring_lost(LANE_TUNNEL_H5), 5);
        assert!(tlm.tlm_sample(&hal, &hal, &hal, LANE_TUNNEL_H5, 128));
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + TLM_CTL_OFF_RING_LOST_LO), 5);
    }

    #[test]
    fn test_w3_mib30_partial_revocation_sram_header_sync_and_trap_preserve() {
        use crate::w3::W3_F_Q8_COALESCE_V2;

        let hal = MockHal::new();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);

        // Enable both Q8_COALESCE_EN and DP_ARENA_EN via MIB30 (0x5632_0003)
        hal.write32(
            regs::NPU_MIB_V2_EXT,
            (MIB30_V2_MAGIC << 16) | MIB30_FLAG_Q8_COALESCE_EN | MIB30_FLAG_DP_ARENA_EN,
        );
        assert!(w3.sync_mib30_v2(&hal));
        assert_ne!(hal.read32(regs::W3_BASE + 0x0C) & W3_F_Q8_COALESCE_V2, 0);

        // Buffer 3 events, then partially revoke Q8_COALESCE_EN while keeping DP_ARENA_EN (0x5632_0002)
        for _ in 0..3 {
            assert!(w3.enqueue_event(&hal, W3_EVT_HART, 5, 0));
        }
        assert_eq!(w3.pending_q8(), 3);
        hal.write32(
            regs::NPU_MIB_V2_EXT,
            (MIB30_V2_MAGIC << 16) | MIB30_FLAG_DP_ARENA_EN,
        );
        assert!(!w3.sync_mib30_v2(&hal));
        assert_eq!(w3.pending_q8(), 0);
        assert_eq!(w3.q8_posts, 1);
        // `.sram_priv` header +0x0C must reflect flag clearing immediately (no lag behind MIB16).
        assert_eq!(hal.read32(regs::W3_BASE + 0x0C) & W3_F_Q8_COALESCE_V2, 0);

        // T6 Blackbox must preserve real hardware trap CSRs when trap_valid (+0x20) != 0.
        let h6_sram = regs::W3_BASE + W3_SH_HART_BASE_OFF + 6 * W3_SH_HART_STRIDE;
        hal.write32(h6_sram + 0x20, 1); // trap_valid = 1
        hal.write32(h6_sram + 0x24, 0x0000_0002); // real illegal-instruction mcause
        hal.write32(h6_sram + 0x28, 0x8400_ABCD); // real mepc
        hal.write32(regs::npu_csr_pc(6), 0x8400_9999);
        w3.capture_blackbox(&hal, T6_TRIGGER_HART_BYPASS, (10, 2048, 2));
        assert_eq!(hal.read32(h6_sram + 0x24), 0x0000_0002, "real mcause preserved");
        assert_eq!(hal.read32(h6_sram + 0x28), 0x8400_ABCD, "real mepc preserved");
        assert_eq!(hal.read32(h6_sram + 0x10), 0x8400_9999, "live_pc still recorded");
    }

    #[test]
    fn test_emlsr_ba_win_zero_resets_and_never_mutates_fw_done() {
        let hal = MockHal::new();
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);
        let mut em = EmlsrMonitor::new();

        hal.write32(regs::W3_BASE + W3_ACTIVE_MASK_OFF, 0x0000_0001);
        hal.write32(WCID_SLOT_BASE, 0);
        let s0 = EMLSR_TABLE_BASE;
        hal.write32(
            s0 + EM_OFF_HOST_CTL,
            W3_EM_ARMED | W3_EM_EMLSR | W3_EM_ACTIVE | W3_EM_PENDING | (1 << 8),
        );
        hal.write32(s0 + EM_OFF_HOST_BA_EPOCH, 42);
        hal.write32(s0 + EM_OFF_HOST_BA_STATE, 0); // ba_win == 0 => must not trigger BA stall
        hal.write32(s0 + EM_OFF_FW_SENT, 20);
        hal.write32(s0 + EM_OFF_FW_DONE, 20);

        for t in 1..=(W3_P1_BA_STALL_TICKS + 4) {
            w3.wd_beat = t;
            em.scan_tick(&hal, &mut w3);
        }
        assert_eq!(em.stats.ba_stalls, 0);
        assert!(!EmlsrMonitor::is_paused(&hal, 0));
        // EmlsrMonitor is strictly read-only on fw_done (never mutates data-plane counter).
        assert_eq!(hal.read32(s0 + EM_OFF_FW_DONE), 20);
    }

    #[test]
    fn test_operator_rv32imc_hardening_ra_fallthrough_cfg_and_legacy_uncached() {
        let hal = MockHal::new();
        let mut gov = OperatorGovernance::new(2);
        let uncached_s1 = regs::OP_SLOT_BASE + regs::OP_SLOT_SIZE - regs::NPU_ADDR_MASK;

        let hardened_rejects: &[(&str, &[u32])] = &[
            // P0-1: overwriting x1 (ra) before ret / c.jr x1
            ("lui x1, 0x84188; ret", &[0x8418_80B7, RV32_RET]),
            ("addi x1, x1, 4; ret", &[0x0040_8093, RV32_RET]),
            ("jal x1, 0; ret", &[0x0000_00EF, RV32_RET]),
            // c.jal +2 (0x2005) + c.jr x1 (0x8082)
            ("c.jal + c.jr x1", &[0x8082_2005]),
            // lw x5, 0(x1); ret (dereferencing ra)
            ("lw x5, 0(x1); ret", &[0x0000_A283, RV32_RET]),
            // P0-2: fall-through past code_size (no terminating ret/c.jr x1/jal x0/c.j)
            ("fall-through nop", &[RV32_NOP]),
            ("fall-through c.nop + c.nop", &[0x0001_0001]),
            // P1-1: CFG bypass of linear constant tracking & DP_Arena/MMIO upper prefix
            (
                "cfg branch bypass MMIO",
                &[0x1E00_02B7, 0x0080_006F, 0x8500_02B7, 0x0002_A023, RV32_RET],
            ),
            (
                "add alias MMIO",
                &[0x1E00_02B7, 0x0002_8333, 0x0003_2023, RV32_RET],
            ),
            ("DP_Arena LUI store", &[0x8410_02B7, 0x0002_A023, RV32_RET]),
            ("AUIPC escaping slot", &[0x1000_0297, RV32_RET]),
            // Round 3 P1/P2: constant laundering (non-forbidden LUI -> shift/add -> forbidden DRAM/PLIC),
            // stack-form compressed c.swsp/c.lwsp on known sp, and PCIe HIF0/HIF1 windows.
            (
                "shift launder DRAM store (lui 0x42000; slli x5, x6, 1; sw)",
                &[0x4200_0337, 0x0013_1293, 0x0072_A023, RV32_RET],
            ),
            (
                "add launder PLIC store (lui 0x06000; add x5, x6, x6; sw)",
                &[0x0600_0337, 0x0063_02B3, 0x0002_A023, RV32_RET],
            ),
            (
                "auipc sp + c.swsp self-modify",
                &[0x0000_0117, 0x8082_C816],
            ),
            (
                "auipc sp + c.lwsp code read",
                &[0x0000_0117, 0x8082_4282],
            ),
            ("HIF0 MMIO LUI store", &[0x2000_02B7, 0x0002_A023, RV32_RET]),
            ("HIF1 MMIO LUI store", &[0x2800_02B7, 0x0002_A023, RV32_RET]),
        ];

        for (name, prog) in hardened_rejects {
            write_opa2_image(&hal, uncached_s1, prog);
            assert_eq!(
                gov.load_and_verify_opa2_slot(&hal, &hal, 1, uncached_s1),
                Err(OperatorFault::IllegalInstruction),
                "hardened verifier must reject `{name}`"
            );
        }

        // Valid program using c.nop + c.jr x1 (0x8082_0001) must be accepted.
        write_opa2_image(&hal, uncached_s1, &[0x8082_0001]);
        assert!(gov.load_and_verify_opa2_slot(&hal, &hal, 1, uncached_s1).is_ok());

        // P2-2: Legacy load_and_verify_slot must publish verified image to uncached DRAM alias.
        let base = regs::OP_SLOT_BASE;
        let uncached_s0 = base.wrapping_sub(regs::NPU_ADDR_MASK);
        let code_size = 8u32;
        let rodata_size = 4u32;
        let entry_off = OP_SLOT_HEADER_BYTES;
        let max_cycles = 1000u32;
        let max_stack = 128u32;
        let rodata_word = 0xCAFE_BABEu32;
        let sum = OP_SLOT_MAGIC
            ^ OP_VERIFY_MAGIC
            ^ code_size
            ^ rodata_size
            ^ entry_off
            ^ max_cycles
            ^ max_stack
            ^ RV32_NOP
            ^ RV32_RET
            ^ rodata_word;
        hal.write32(base + 0, OP_SLOT_MAGIC);
        hal.write32(base + 4, OP_VERIFY_MAGIC);
        hal.write32(base + 8, code_size);
        hal.write32(base + 12, rodata_size);
        hal.write32(base + 16, entry_off);
        hal.write32(base + 20, max_cycles);
        hal.write32(base + 24, max_stack);
        hal.write32(base + 28, sum);
        hal.write32(base + OP_SLOT_HEADER_BYTES, RV32_NOP);
        hal.write32(base + OP_SLOT_HEADER_BYTES + 4, RV32_RET);
        hal.write32(base + OP_SLOT_HEADER_BYTES + 8, rodata_word);

        assert!(gov.load_and_verify_slot(&hal, &hal, 0).is_ok());
        let priv_uncached_s0 = OperatorGovernance::exec_slot_uncached_base(0).unwrap();
        assert_eq!(hal.read32(priv_uncached_s0 + 0), OP_SLOT_MAGIC);
        assert_eq!(hal.read32(priv_uncached_s0 + OP_SLOT_HEADER_BYTES), RV32_NOP);
        assert_eq!(hal.read32(priv_uncached_s0 + OP_SLOT_HEADER_BYTES + 4), RV32_RET);
        assert_eq!(hal.read32(priv_uncached_s0 + OP_SLOT_HEADER_BYTES + 8), rodata_word);
        // Shared OP_SLOT_BASE uncached alias must NOT be written back.
        assert_eq!(hal.read32(uncached_s0 + 0), 0);
    }

    #[test]
    fn test_dp_arena_6slot_mutex_guardband_zero_and_mib30_saturation() {
        let hal = MockHal::new();
        let mut arena = DpArena::new(false);
        assert!(!arena.s4_experimental_enabled);

        // Negotiate ABI v2.
        let valid_v2 = (MIB30_V2_MAGIC << 16) | MIB30_FLAG_DP_ARENA_EN;
        hal.write32(regs::NPU_MIB_V2_EXT, valid_v2);
        assert!(arena.poll_mib30(&hal));

        // 1. S5 guardband is permanently forbidden for reserve_slot/release_slot/zero_and_release_slot.
        assert_eq!(
            arena.reserve_slot(DpArenaSlot::S5, 0),
            Err(DpArenaErr::GuardBandForbidden)
        );
        assert_eq!(
            arena.release_slot(DpArenaSlot::S5),
            Err(DpArenaErr::GuardBandForbidden)
        );
        assert_eq!(
            arena.zero_and_release_slot(&hal, DpArenaSlot::S5),
            Err(DpArenaErr::GuardBandForbidden)
        );
        assert!(arena.verify_s5_guardband_zero(&hal));
        // Polluting one word in S5 causes guardband check to fail.
        hal.write32(DpArenaSlot::S5.uncached_base() + 64, 0xDEAD_BEEF);
        assert!(!arena.verify_s5_guardband_zero(&hal));
        hal.write32(DpArenaSlot::S5.uncached_base() + 64, 0);
        assert!(arena.verify_s5_guardband_zero(&hal));

        // Bump reserve() and contains() must respect 768 KiB ceiling, exclude S4 when disabled,
        // and never enter S5 [0x8412_0000, 0x8414_0000).
        let max_bump = DP_ARENA_MAX_ACTIVE_BYTES;
        let big = arena.reserve(900, 0, max_bump).expect("768 KiB ceiling fits");
        assert_eq!(big.phys_addr + big.size, DP_ARENA_S4_BASE);
        assert_eq!(arena.reserve(901, 0, 64), Err(DpArenaErr::OutOfMemory));
        assert!(!arena.contains(DP_ARENA_S4_BASE, 64));
        assert!(!arena.contains(DP_ARENA_S5_BASE, 64));
        // Fixed slot reservation conflicts with active bump region.
        assert_eq!(
            arena.reserve_slot(DpArenaSlot::S0, 0),
            Err(DpArenaErr::SlotConflict)
        );
        arena.release(900).unwrap();

        // 2. S0+S1 resident + 100x S2/S3 reserve/release cycles with zero OOM/leak.
        let r0 = arena.reserve_slot(DpArenaSlot::S0, 0).unwrap();
        // Bump reservation conflicts with active fixed slot.
        assert_eq!(arena.reserve(902, 1, 64), Err(DpArenaErr::SlotConflict));
        let r1 = arena.reserve_slot(DpArenaSlot::S1, 1).unwrap();
        assert_eq!(r0.size, DP_ARENA_S0_SIZE);
        assert_eq!(r1.size, DP_ARENA_S1_SIZE);
        assert_eq!(arena.active_slot_bytes(), 512 * 1024);
        assert!(arena.contains(r0.phys_addr, 64));
        assert!(arena.contains(r1.phys_addr, 64));

        // S4 default disabled even with valid ABI v2.
        assert_eq!(
            arena.reserve_slot(DpArenaSlot::S4, 6),
            Err(DpArenaErr::ExperimentalDisabled)
        );

        for _ in 0..100 {
            let r2 = arena.reserve_slot(DpArenaSlot::S2, 7).unwrap();
            let r3 = arena.reserve_slot(DpArenaSlot::S3, 7).unwrap();
            assert_eq!(r2.phys_addr, DP_ARENA_S2_BASE);
            assert_eq!(r3.phys_addr, DP_ARENA_S3_BASE);
            assert_eq!(arena.active_slot_bytes(), DP_ARENA_MAX_ACTIVE_BYTES);
            arena.release_slot(DpArenaSlot::S2).unwrap();
            arena.release_slot(DpArenaSlot::S3).unwrap();
            assert_eq!(arena.active_slot_bytes(), 512 * 1024);
        }

        // 3. Explicit S4 strictly mutually exclusive with S2 and S3.
        arena.s4_experimental_enabled = true;
        let _r2 = arena.reserve_slot(DpArenaSlot::S2, 7).unwrap();
        assert_eq!(
            arena.reserve_slot(DpArenaSlot::S4, 6),
            Err(DpArenaErr::SlotConflict)
        );
        arena.release_slot(DpArenaSlot::S2).unwrap();

        let _r3 = arena.reserve_slot(DpArenaSlot::S3, 7).unwrap();
        assert_eq!(
            arena.reserve_slot(DpArenaSlot::S4, 6),
            Err(DpArenaErr::SlotConflict)
        );
        arena.release_slot(DpArenaSlot::S3).unwrap();

        let r4 = arena.reserve_slot(DpArenaSlot::S4, 6).unwrap();
        assert_eq!(r4.phys_addr, DP_ARENA_S4_BASE);
        assert_eq!(arena.active_slot_bytes(), 640 * 1024);
        assert_eq!(
            arena.reserve_slot(DpArenaSlot::S2, 7),
            Err(DpArenaErr::SlotConflict)
        );
        assert_eq!(
            arena.reserve_slot(DpArenaSlot::S3, 7),
            Err(DpArenaErr::SlotConflict)
        );

        // 4. 4-step zero_and_release_slot zeroes DRAM and releases ownership.
        hal.write32(DpArenaSlot::S4.uncached_base() + 0, 0x1234_5678);
        hal.write32(DpArenaSlot::S4.uncached_base() + 128, 0xCAFE_BABE);
        arena.zero_and_release_slot(&hal, DpArenaSlot::S4).unwrap();
        assert!(!arena.slot_active(DpArenaSlot::S4));
        assert_eq!(hal.read32(DpArenaSlot::S4.uncached_base() + 0), 0);
        assert_eq!(hal.read32(DpArenaSlot::S4.uncached_base() + 128), 0);

        // 5. Revoking MIB30 to 0 clears all slots and resets s4_experimental_enabled.
        let _ = arena.reserve_slot(DpArenaSlot::S4, 6).unwrap();
        hal.write32(regs::NPU_MIB_V2_EXT, 0);
        assert!(!arena.poll_mib30(&hal));
        assert!(!arena.s4_experimental_enabled);
        assert_eq!(arena.active_slot_bytes(), 0);
        assert!(!arena.slot_active(DpArenaSlot::S0));
        assert!(!arena.slot_active(DpArenaSlot::S1));
        assert!(!arena.slot_active(DpArenaSlot::S4));

        // 6. R5-m01 / R1-m01: Valid MIB30 without DP_ARENA_EN resets orphaned s4_experimental_enabled.
        arena.s4_experimental_enabled = true;
        hal.write32(
            regs::NPU_MIB_V2_EXT,
            (MIB30_V2_MAGIC << 16) | MIB30_FLAG_Q8_COALESCE_EN,
        );
        assert!(!arena.poll_mib30(&hal));
        assert!(!arena.s4_experimental_enabled);

        // 7. R5-m02: zero_and_release_slot returns VerifyZeroFailed on non-zero readback and preserves owner.
        struct StickyZeroHal {
            stuck_addr: u32,
        }
        impl MmioOps for StickyZeroHal {
            fn read32(&self, addr: u32) -> u32 {
                if addr == self.stuck_addr {
                    0xDEAD_0001
                } else {
                    0
                }
            }
            fn write32(&self, _addr: u32, _val: u32) {}
        }
        impl CacheOps for StickyZeroHal {
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
            fn dcache_inv_range(&self, _addr: u32, _len: u32) {}
            fn fence_rw(&self) {}
        }
        hal.write32(regs::NPU_MIB_V2_EXT, valid_v2);
        assert!(arena.poll_mib30(&hal));
        let _ = arena.reserve_slot(DpArenaSlot::S2, 7).unwrap();
        let sticky = StickyZeroHal {
            stuck_addr: DpArenaSlot::S2.uncached_base() + 128,
        };
        assert_eq!(
            arena.zero_and_release_slot(&sticky, DpArenaSlot::S2),
            Err(DpArenaErr::VerifyZeroFailed)
        );
        assert!(arena.slot_active(DpArenaSlot::S2));
        arena.zero_and_release_slot(&hal, DpArenaSlot::S2).unwrap();
        assert!(!arena.slot_active(DpArenaSlot::S2));

        // 8. R5-m04: mib30_rejects saturates at u32::MAX instead of wrapping to 0.
        arena.mib30_rejects = u32::MAX;
        hal.write32(regs::NPU_MIB_V2_EXT, 0xBAD0_0001);
        assert!(!arena.poll_mib30(&hal));
        assert_eq!(arena.mib30_rejects, u32::MAX);
    }
}
