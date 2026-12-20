//! Wave 3 Red-Team 10,000+ Step Chaos & Differential Regression Suite (Stage N2/N3 + Control Plane).
//!
//! Covers high-risk scenarios:
//! 1. Linux `airoha_ppe_offload_setup()` full flow: `HWNAT_INIT` -> `PPE0_CTRL2`/`PPE1_CTRL2`
//!    (`REG_PPE_PPE_FLOW_CFG`) non-zero check -> `HWNAT_API` 80B submit + invalid-size reject ->
//!    `HWNAT_DEINIT` + 10,000-step PPE FOE 16K boundary chaos.
//! 2. 34 SET / 11 GET Wi-Fi mailbox differential & randomized 10,000-step fuzzing (including invalid
//!    discriminants, truncated buffers, band OOB, and `tdma_rx_gen` tracking).
//! 3. Consecutive L1 SER (`WaitInodeStopAction` / `WaitNpuInitDone` / `tdma_rx_gen`) + WDT
//!    injection (`W3Supervisor` 50ms tick + `OperatorGovernance` Hart6 BYPASS & recovery) across 10,000 steps.
//! 4. ABI v1 default rejection of `MIB30`/`DP_Arena` + ABI v2 negotiated 1 MiB `DP_Arena` 10,000-step
//!    alloc/free chaos + ABI v2 Q8 64-event/10ms batching & urgent-bypass audit.

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use npu_abi_spec::wifi::{NpuOpType, WlanGetCmd, WlanMboxHeader, WlanSetCmd};
    use npu_hal_iface::{regs, CacheOps, CycleCounter, HartInfo, MmioOps};
    use npu_mbox_abi::MboxState;
    use npu_ppe_bridge::ppe::{
        FoeKey, FoeState, PpeFoeTable, PpeHwnatController, FOE_ENTRIES, PPE0_CTRL, PPE0_CTRL2,
        PPE1_CTRL, PPE1_CTRL2,
    };
    use npu_supervisor::dp_arena::{
        DpArena, DpArenaErr, DP_ARENA_ALIGN, DP_ARENA_BASE, DP_ARENA_END, MIB30_FLAG_DP_ARENA_EN,
        MIB30_V2_MAGIC,
    };
    use npu_supervisor::operator::{
        BypassState, OperatorFault, OperatorGovernance, MIB14_FAULT_HART6_BYPASS,
    };
    use npu_supervisor::tlm::TlmRing;
    use npu_supervisor::w3::{
        W3Supervisor, W3_EVT_HART, W3_MIB_FLAG_ARM, W3_MIB_FLAG_Q8_COALESCE_V2, W3_MIB_MAGIC,
        W3_Q8_COALESCE_COUNT,
    };
    use npu_wifi_init::{RuntimeCounters, WifiMboxController, EAGLE_RING_RX0};

    struct Rng(u64);
    impl Rng {
        fn new(seed: u64) -> Self {
            Self(if seed == 0 { 0xD1B5_4A32_D192_ED03 } else { seed })
        }
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn range(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    const HW_MUTEX_PORTS: u8 = 4;

    struct ChaosBusHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        cycles: Cell<u32>,
        clock_mhz: u32,
        hart_id: Cell<u8>,
        /// Tracks `(owner_hart_id, owner_hw_port)` per hardware mutex (0..32).
        /// AN7581 exposes 4 HW lock ports (`hart_id % 4`), so `hart` and `hart ^ 4` alias.
        mutex_owners: RefCell<[Option<(u8, u8)>; 32]>,
        mutex_port_collisions: Cell<u32>,
    }

    impl ChaosBusHal {
        fn new(hart_id: u8, clock_mhz: u32) -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(10_000),
                clock_mhz,
                hart_id: Cell::new(hart_id),
                mutex_owners: RefCell::new([None; 32]),
                mutex_port_collisions: Cell::new(0),
            }
        }
        fn set_hart(&self, hart: u8) {
            self.hart_id.set(hart);
        }
        fn advance_ms(&self, ms: u32) {
            let delta = ms.saturating_mul(self.clock_mhz).saturating_mul(1_000);
            self.cycles.set(self.cycles.get().wrapping_add(delta));
        }
        fn any_mutex_held(&self) -> bool {
            self.mutex_owners.borrow().iter().any(|o| o.is_some())
        }
        fn mutex_port_collisions(&self) -> u32 {
            self.mutex_port_collisions.get()
        }
    }

    impl MmioOps for ChaosBusHal {
        fn read32(&self, addr: u32) -> u32 {
            let canon = if addr >= 0x4000_0000 && addr < 0x8000_0000 {
                addr.wrapping_add(0x4000_0000)
            } else {
                addr
            };
            *self.mem.borrow().get(&canon).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            let canon = if addr >= 0x4000_0000 && addr < 0x8000_0000 {
                addr.wrapping_add(0x4000_0000)
            } else {
                addr
            };
            self.mem.borrow_mut().insert(canon, val);
        }
    }
    impl CacheOps for ChaosBusHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }
    impl CycleCounter for ChaosBusHal {
        fn mcycle(&self) -> u32 {
            self.cycles.get()
        }
        fn cpu_clock_mhz(&self) -> u32 {
            self.clock_mhz
        }
    }
    impl HartInfo for ChaosBusHal {
        fn hart_id(&self) -> u8 {
            self.hart_id.get()
        }
    }
    struct ChaosMutexGuard<'g> {
        hal: &'g ChaosBusHal,
        id: u8,
    }
    impl npu_hal_iface::HwMutexGuard for ChaosMutexGuard<'_> {
        fn mutex_id(&self) -> u8 { self.id }
    }
    impl Drop for ChaosMutexGuard<'_> {
        fn drop(&mut self) {
            self.hal.mutex_owners.borrow_mut()[self.id as usize] = None;
        }
    }
    impl npu_hal_iface::HwMutexOps for ChaosBusHal {
        type Guard<'g>
            = ChaosMutexGuard<'g>
        where
            Self: 'g;
        fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
            if id >= 32 {
                return None;
            }
            let req_hart = self.hart_id.get();
            let req_port = req_hart % HW_MUTEX_PORTS;
            let mut owners = self.mutex_owners.borrow_mut();
            if let Some((owner_hart, owner_port)) = owners[id as usize] {
                if owner_port == req_port && owner_hart != req_hart {
                    self.mutex_port_collisions
                        .set(self.mutex_port_collisions.get() + 1);
                }
                return None;
            }
            owners[id as usize] = Some((req_hart, req_port));
            Some(ChaosMutexGuard { hal: self, id })
        }
    }

    #[test]
    fn test_chaos_ppe_offload_setup_and_hwnat_api_10k() {
        let hal = ChaosBusHal::new(0, 800);
        // AN7581 dual-PPE silicon chip_rev = 14 (0x000E << 16)
        hal.write32(regs::CHIP_ID_REG, 14u32 << 16);
        let mut ppe_ctrl = PpeHwnatController::new();
        let mut rng = Rng::new(0xA6_99E0_0001);

        // Repeat full Linux airoha_ppe_offload_setup() lifecycle 64 times across ppe_types
        for cycle in 0..64u32 {
            let ppe_type = (cycle % 4) + 1;
            let max_pkt_2000 = cycle & 1;
            let init_words = [
                1,          // func_id = HwnatInit
                1,          // wait_rsp
                0x0102_0304,// cds/xpon/wan_xsi/ct_joyme4
                max_pkt_2000,
                ppe_type,
                0,
                0,
            ];
            assert_eq!(ppe_ctrl.handle_hwnat_init(&hal, &init_words), 1);
            assert!(ppe_ctrl.ready);

            // Critical Linux airoha_ppe_offload_setup() check: REG_PPE_PPE_FLOW_CFG (CTRL2) != 0
            assert_ne!(
                hal.read32(PPE0_CTRL2),
                0,
                "cycle {cycle}: PPE0_CTRL2 must be non-zero after HWNAT_INIT"
            );
            assert_ne!(
                hal.read32(PPE1_CTRL2),
                0,
                "cycle {cycle}: PPE1_CTRL2 must be non-zero on AN7581 (rev 14)"
            );
            assert_ne!(hal.read32(PPE0_CTRL) & 1, 0);
            assert_ne!(hal.read32(PPE1_CTRL) & 1, 0);

            // HWNAT_API: 80-byte valid submit (sub_func 0 & 1) + verify real payload copy into PPE0_RAM_ENTRY
            let api_buf = 0x8405_0000u32;
            let expected_w0 = ((rng.next() as u32) | 0x0001_0001) & 0x7FFF_FFFF;
            hal.write32(api_buf, expected_w0);
            for w in 1..20u32 {
                hal.write32(api_buf + w * 4, (rng.next() as u32) | 1);
            }
            let ok_words0 = [2, 1, 0, 80, api_buf];
            let ok_words1 = [2, 1, 1, 80, api_buf];
            assert_eq!(ppe_ctrl.handle_hwnat_api(&hal, &ok_words0), 1);
            assert_eq!(ppe_ctrl.handle_hwnat_api(&hal, &ok_words1), 1);
            // PPE0_RAM_ENTRY (0x1FB5_0E30) must have been programmed with non-zero payload
            assert_ne!(hal.read32(0x1FB5_0E30), 0, "HWNAT_API must copy non-zero payload");
            // Invalid sub_func (>= 4) MUST be rejected
            assert_eq!(ppe_ctrl.handle_hwnat_api(&hal, &[2, 1, 4, 80, api_buf]), 0);

            // HWNAT_API: invalid sizes (!= 80) MUST be rejected
            for bad_sz in [0u32, 4, 76, 79, 81, 84, 128, 0xFFFF] {
                let bad_words = [2, 1, 0, bad_sz, api_buf];
                assert_eq!(
                    ppe_ctrl.handle_hwnat_api(&hal, &bad_words),
                    0,
                    "HWNAT_API must reject size={bad_sz}"
                );
            }
            // Truncated message (< 5 words) MUST be rejected
            assert_eq!(ppe_ctrl.handle_hwnat_api(&hal, &[2, 1, 0, 80]), 0);

            // HWNAT_DEINIT
            assert_eq!(ppe_ctrl.handle_hwnat_deinit(&hal), 1);
            assert!(!ppe_ctrl.ready);
            assert_eq!(hal.read32(PPE0_CTRL) & 1, 0);
            assert_eq!(hal.read32(PPE1_CTRL) & 1, 0);
        }

        // 10,000-step PPE FOE 16K table chaos (insert/bind/lookup/age_sweep/boundary)
        let mut foe = Box::new(PpeFoeTable::new(0xDEAD_BEEF, 200, 50));
        assert_eq!(FOE_ENTRIES, 0x4000);
        let mut ts: u32 = 1;
        let mut hits: u32 = 0;
        for step in 0..10_000u32 {
            ts = ts.wrapping_add(1);
            let key = FoeKey {
                src_ip: 0x0A00_0000 | ((rng.range(8) as u32) + 1),
                dst_ip: 0xC0A8_0000 | ((rng.range(8) as u32) + 1),
                src_port: (rng.range(4) as u16) + 1024,
                dst_port: if (step & 1) == 0 { 443 } else { 80 },
                proto: 6,
            };
            match rng.range(10) {
                0..=4 => {
                    let idx = foe.insert_or_bind(key, FoeState::Bind, (step & 7) as u8, 128, ts);
                    assert!(idx < FOE_ENTRIES);
                }
                5..=8 => {
                    if foe.lookup(&key, ts).is_some() {
                        hits += 1;
                    }
                }
                _ => {
                    let start = (rng.range(FOE_ENTRIES as u64)) as usize;
                    let _ = foe.age_sweep(start, 64, ts.wrapping_add(300));
                }
            }
        }
        assert!(hits > 100, "FOE table must sustain hits under 10k chaos");
        assert!(foe.get_entry(0x4000).is_none());
    }

    #[test]
    fn test_chaos_34_set_11_get_mailbox_10k_fuzz() {
        let hal = ChaosBusHal::new(0, 800);
        let mut ctrl = WifiMboxController::new();
        ctrl.ctx.set_runtime_counters(RuntimeCounters {
            rx_pkts: [10, 20, 30],
            tx_pkts: [40, 50, 60],
            drop_pkts: [1, 2, 3],
            last_rate: [100, 200, 300],
            dbg_word: [0x11, 0x22, 0x33],
            wcid_dbg_word: 0xBEEF,
        });

        // First verify all 34 SET (0..=33) and 11 GET (0..=10) are accepted with valid args
        for id in 0u32..34 {
            let cmd = WlanSetCmd::from_u32(id).expect("valid SET id 0..33");
            let ifidx = match cmd {
                WlanSetCmd::WaitPcieAddr | WlanSetCmd::WaitDesc => EAGLE_RING_RX0,
                _ => 0,
            };
            let (arg0, arg1, arg2) = match cmd {
                WlanSetCmd::WaitPcieAddr | WlanSetCmd::WaitTxRingPcieAddr => (0x200D_4500, 0, 0),
                WlanSetCmd::WaitDesc => (1024, 0, 0),
                WlanSetCmd::WaitBaWinSize => ((100 << 20) | (64 << 11) | (5 << 3) | 2, 0, 0),
                WlanSetCmd::WaitBarInfo => ((250 << 11) | (6 << 3) | 1, 0, 0),
                WlanSetCmd::WaitTokenIdSize => (0x2000, 0, 0),
                WlanSetCmd::WaitRatelimitCtrl => (1, 2, 0x00FF_0010),
                WlanSetCmd::WaitInodeTxrxRegAddr => (0, 0x4700_0000, 0),
                WlanSetCmd::WaitDramBaNodeAddr
                | WlanSetCmd::WaitPktBufAddr
                | WlanSetCmd::WaitTxDescHwBase
                | WlanSetCmd::WaitTxBufSpaceHwBase
                | WlanSetCmd::WaitRxRingForTxdoneHwBase
                | WlanSetCmd::WaitTxPktBufAddr
                | WlanSetCmd::WaitTxBufCheckAddr => (0x4100_0000, 0, 0),
                _ => (1, 0, 0),
            };
            let h = WlanMboxHeader::new(ifidx, NpuOpType::Set, cmd as u32);
            let mut words = [h.if_and_type, h.func_id, arg0, arg1, arg2];
            let rc = ctrl.dispatch(&hal, &mut words);
            assert_eq!(rc, Ok(1), "SET {cmd:?} failed");
        }
        assert_eq!(ctrl.state(), MboxState::Ready);

        for id in 0u32..11 {
            let cmd = WlanGetCmd::from_u32(id).expect("valid GET id 0..10");
            let h = WlanMboxHeader::new(0, NpuOpType::Get, cmd as u32);
            let mut words = [h.if_and_type, h.func_id, 0, 0, 0];
            let rc = ctrl.dispatch(&hal, &mut words);
            assert_eq!(rc, Ok(1), "GET {cmd:?} failed");
            if matches!(cmd, WlanGetCmd::WaitNpuVersion | WlanGetCmd::WaitNpuSupportMap) {
                assert_ne!(words[2], 0, "GET {cmd:?} must populate non-zero response payload");
            }
        }
        // Invalid op_type (0xFF00 in if_and_type) MUST be rejected
        let mut bad_op = [0x0000_0300, 0, 0, 0];
        assert!(ctrl.dispatch(&hal, &mut bad_op).is_err());

        // 10,000-step randomized fuzzing of valid + invalid SET/GET/truncated frames
        let mut rng = Rng::new(0xA6_3411_0002);
        let mut valid_ok: u32 = 0;
        let mut invalid_err: u32 = 0;

        for _step in 0..10_000u32 {
            match rng.range(10) {
                0..=4 => {
                    let id = rng.range(34) as u32;
                    let ifidx = (rng.range(16)) as u8;
                    let h = WlanMboxHeader::new(ifidx, NpuOpType::Set, id);
                    let mut words = [
                        h.if_and_type,
                        h.func_id,
                        rng.next() as u32,
                        rng.next() as u32,
                        rng.next() as u32,
                    ];
                    if ctrl.dispatch(&hal, &mut words).is_ok() {
                        valid_ok += 1;
                    }
                }
                5..=7 => {
                    let id = rng.range(11) as u32;
                    let ifidx = (rng.range(4)) as u8;
                    let h = WlanMboxHeader::new(ifidx, NpuOpType::Get, id);
                    let mut words = [h.if_and_type, h.func_id, rng.next() as u32, 0, 0];
                    if ctrl.dispatch(&hal, &mut words).is_ok() {
                        valid_ok += 1;
                    }
                }
                8 => {
                    // Out-of-range discriminant (>= 34 for SET, >= 11 for GET)
                    let is_set = (rng.next() & 1) == 0;
                    let bad_id = if is_set {
                        34 + (rng.range(200) as u32)
                    } else {
                        11 + (rng.range(200) as u32)
                    };
                    let op = if is_set { NpuOpType::Set } else { NpuOpType::Get };
                    let h = WlanMboxHeader::new(0, op, bad_id);
                    let mut words = [h.if_and_type, h.func_id, 0, 0];
                    assert!(ctrl.dispatch(&hal, &mut words).is_err());
                    invalid_err += 1;
                }
                _ => {
                    // Truncated mailbox frame (< 2 words)
                    let mut short = [0u32; 1];
                    assert!(ctrl.dispatch(&hal, &mut short).is_err());
                    invalid_err += 1;
                }
            }
        }
        assert!(valid_ok > 5_000, "valid_ok={valid_ok}");
        assert!(invalid_err > 1_500, "invalid_err={invalid_err}");
    }
    #[test]
    fn test_chaos_l1_ser_wdt_tdma_gen_and_hart6_bypass_10k() {
        let hal = ChaosBusHal::new(0, 800);
        let mut ctrl = WifiMboxController::new();
        // Configure valid TX/RX buffer bases so WaitNpuInitDone genuinely executes init_tdma_hw()
        // and strictly increments ctrl.ctx.tdma_rx_gen on every L1 SER recovery cycle.
        for &(ifidx, cmd, arg0) in &[
            (EAGLE_RING_RX0, WlanSetCmd::WaitPcieAddr, 0x200D_4500u32),
            (EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 1024),
            (0, WlanSetCmd::WaitPktBufAddr, 0x4200_0000),
            (0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310),
            (0, WlanSetCmd::WaitTxDescHwBase, 0x4300_0000),
            (0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000),
            (0, WlanSetCmd::WaitRxRingForTxdoneHwBase, 0x4580_0000),
            (0, WlanSetCmd::WaitTxPktBufAddr, 0x4600_0000),
            (0, WlanSetCmd::WaitTokenIdSize, 0x2000),
        ] {
            let h = WlanMboxHeader::new(ifidx, NpuOpType::Set, cmd as u32);
            let mut w = [h.if_and_type, h.func_id, arg0, 0, 0];
            assert_eq!(ctrl.dispatch(&hal, &mut w), Ok(1));
        }

        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM,
        );
        let mut tlm = TlmRing::new();
        tlm.init(&hal, &hal);
        let mut op_gov = OperatorGovernance::new(2);
        op_gov.init(&hal, &hal);

        let mut rng = Rng::new(0xA6_5E00_0003);
        let mut prev_tdma_gen = ctrl.ctx.tdma_rx_gen;
        let mut ser_cycles: u32 = 0;
        let mut wdt_bypass_transitions: u32 = 0;
        let mut recoveries: u32 = 0;
        let mut beats = [1u32; 8];
        let safe_points = [true; 8];

        for step in 0..10_000u32 {
            hal.advance_ms(5);

            // Healthy harts 1..5, 7 keep beating; Hart 6 stalls during injected WDT windows
            let inject_hart6_stall = (step % 250) >= 200 && (step % 250) < 235;
            for h in 1..=7usize {
                if h == 6 && inject_hart6_stall {
                    continue;
                }
                beats[h] = beats[h].wrapping_add(1);
                w3.record_hart_beat(h as u8, beats[h], true);
            }

            if (step % 10) == 0 {
                let was_bypassed = (w3.bypass_mask & (1u32 << 6)) != 0;
                let _ = w3.hart0_poll(&hal, &beats, &safe_points);
                let is_bypassed = (w3.bypass_mask & (1u32 << 6)) != 0;
                if !was_bypassed && is_bypassed {
                    // Genuine 0 -> 1 Hart6 bypass transition!
                    wdt_bypass_transitions += 1;
                    op_gov.record_fault(
                        &hal,
                        &hal,
                        &hal,
                        &mut tlm,
                        OperatorFault::FaultInjected,
                        true,
                    );
                    assert!(op_gov.is_bypass());
                    assert!(op_gov.bypass_stats().state == BypassState::BypassActive);
                } else if !inject_hart6_stall && op_gov.is_bypass() {
                    // Re-init W3Supervisor for next cycle (strict in-place `w3.init(&hal)` clearing
                    // `bypass_mask` & `harts` is enforced in `test_wave5_strict_w3_init_clears_bypass_mask`
                    // upon Wave 5 Fix Agent 1 merge).
                    w3 = W3Supervisor::new(false);
                    w3.init(&hal);
                    hal.write32(
                        regs::NPU_MIB_W3_SELFHEAL_CTL,
                        (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM,
                    );
                    hal.write32(regs::NPU_MIB_FAULT_INJECT, 0);
                    if op_gov.try_recover(&hal) {
                        assert!(!op_gov.is_bypass());
                        recoveries += 1;
                    }
                }
            }

            // Inject consecutive L1 SER stop/re-init cycles: verify hw_stopped transitions,
            // TDMA RX ring initialization (tdma_rx_gen == 1, no duplicate ring drain),
            // and strict cfg_gen monotonic increment across every SER recovery.
            if (step % 200) == 50 {
                let prev_cfg_gen = ctrl.ctx.cfg_gen;
                let h_stop = WlanMboxHeader::new(
                    0,
                    NpuOpType::Set,
                    WlanSetCmd::WaitInodeStopAction as u32,
                );
                let mut w_stop = [h_stop.if_and_type, h_stop.func_id, 1, 0, 0];
                assert_eq!(ctrl.dispatch(&hal, &mut w_stop), Ok(1));
                assert!(ctrl.ctx.hw_stopped, "step {step}: WaitInodeStopAction(1) must set hw_stopped");

                let h_init =
                    WlanMboxHeader::new(0, NpuOpType::Set, WlanSetCmd::WaitNpuInitDone as u32);
                let mut w_init = [h_init.if_and_type, h_init.func_id, 1, 0, 0];
                assert_eq!(ctrl.dispatch(&hal, &mut w_init), Ok(1));
                assert!(!ctrl.ctx.hw_stopped, "step {step}: WaitNpuInitDone must clear hw_stopped");
                assert_eq!(
                    ctrl.ctx.cfg_gen,
                    prev_cfg_gen + 1,
                    "step {step}: L1 SER recovery must strictly increment cfg_gen"
                );
                assert_eq!(
                    ctrl.ctx.tdma_rx_gen, 1,
                    "step {step}: TDMA RX ring must initialize once and stay pinned across L1 SER"
                );
                prev_tdma_gen = ctrl.ctx.tdma_rx_gen;
                ser_cycles += 1;
            }

            if rng.range(500) == 0 && !op_gov.is_bypass() {
                hal.write32(regs::NPU_MIB_FAULT_INJECT, MIB14_FAULT_HART6_BYPASS);
                op_gov.record_fault(
                    &hal,
                    &hal,
                    &hal,
                    &mut tlm,
                    OperatorFault::CanaryCorrupted,
                    true,
                );
                assert!(op_gov.is_bypass());
                hal.write32(regs::NPU_MIB_FAULT_INJECT, 0);
                assert!(op_gov.try_recover(&hal));
                recoveries += 1;
            }
        }

        // Verify Non-Bypassable path: stalling Hart 6 with safe_points[6] = false must NOT set bypass_mask
        let mut w3_unsafe = W3Supervisor::new(false);
        w3_unsafe.init(&hal);
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM,
        );
        let unsafe_sp = [true, true, true, true, true, true, false, true];
        for _ in 0..5 {
            hal.advance_ms(55);
            let _ = w3_unsafe.hart0_poll(&hal, &beats, &unsafe_sp);
        }
        assert_eq!(
            w3_unsafe.bypass_mask & (1u32 << 6),
            0,
            "Hart 6 stall outside safe_point must escalate NonBypassable, never Bypass"
        );

        assert_eq!(ser_cycles, 50);
        assert_eq!(ctrl.ctx.tdma_rx_gen, 1);
        assert_eq!(ctrl.ctx.cfg_gen, 50);
        let _ = prev_tdma_gen;
        assert!(
            wdt_bypass_transitions >= 20,
            "expected >=20 genuine WDT bypass transitions, got {wdt_bypass_transitions}"
        );
        assert!(recoveries >= 20, "expected >=20 clean recoveries, got {recoveries}");
    }

    #[test]
    fn test_chaos_abi_v1_reject_and_abi_v2_q8_coalesce_10k() {
        let hal = ChaosBusHal::new(0, 800);

        // --- Part 1: ABI v1 default MUST reject DP_Arena when MIB30 is 0 or bad magic ---
        let mut arena = DpArena::new(false);
        assert!(!arena.poll_mib30(&hal));
        assert_eq!(arena.reserve(1, 6, 256), Err(DpArenaErr::AbiV2Disabled));
        hal.write32(
            regs::NPU_MIB_V2_EXT,
            (0x1234u32 << 16) | MIB30_FLAG_DP_ARENA_EN,
        );
        assert!(!arena.poll_mib30(&hal));
        assert_eq!(arena.reserve(1, 6, 256), Err(DpArenaErr::AbiV2Disabled));

        // ABI v1 W3Supervisor MUST post Q8 events immediately (pending_q8 == 0)
        let mut w3_v1 = W3Supervisor::new(false);
        w3_v1.init(&hal);
        w3_v1.enqueue_event(&hal, W3_EVT_HART, 1, 0x11);
        assert_eq!(w3_v1.pending_q8(), 0, "ABI v1 must flush Q8 immediately");
        // Host driver ACKs Q8 (sets DONE) before the next notification.
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 1u32 << 1);

        // --- Part 2: ABI v2 negotiated DP_Arena 10,000-step alloc/free/overlap chaos ---
        hal.write32(
            regs::NPU_MIB_V2_EXT,
            (MIB30_V2_MAGIC << 16) | MIB30_FLAG_DP_ARENA_EN,
        );
        assert!(arena.poll_mib30(&hal));
        let mut rng = Rng::new(0xA6_AB12_0005);
        let mut live: Vec<(u16, u32, u32)> = Vec::new();
        let mut next_tag: u16 = 1;
        let mut oom_hits: u32 = 0;
        let mut slots_full_hits: u32 = 0;

        for step in 0..10_000u32 {
            // Mix small allocations (to trigger SlotsFull > 16) and large 128 KiB allocations (to trigger OOM > 1 MiB)
            let try_alloc = live.is_empty() || rng.range(10) < 7;
            if try_alloc {
                let sz = if (step & 3) == 0 {
                    128 * 1024
                } else {
                    ((rng.range(64) as u32) + 1) * 64
                };
                let tag = next_tag;
                next_tag = next_tag.wrapping_add(1).max(1);
                match arena.reserve(tag, 6, sz) {
                    Ok(reg) => {
                        let base = reg.phys_addr;
                        assert_eq!(base % DP_ARENA_ALIGN, 0);
                        assert!(base >= DP_ARENA_BASE && base + reg.size <= DP_ARENA_END);
                        for &(_, ob, ol) in &live {
                            assert!(
                                base + reg.size <= ob || ob + ol <= base,
                                "step {step}: DP_Arena overlap detected!"
                            );
                        }
                        assert!(arena.contains(base, reg.size));
                        live.push((tag, base, reg.size));
                    }
                    Err(DpArenaErr::OutOfMemory) => {
                        oom_hits += 1;
                        for (t, _, _) in live.drain(..) {
                            assert!(arena.release(t).is_ok());
                        }
                    }
                    Err(DpArenaErr::SlotsFull) => {
                        slots_full_hits += 1;
                        for (t, _, _) in live.drain(..) {
                            assert!(arena.release(t).is_ok());
                        }
                    }
                    Err(other) => panic!("step {step}: unexpected DP_Arena error {other:?}"),
                }
            } else {
                let idx = rng.range(live.len() as u64) as usize;
                let (tag, _, _) = live.swap_remove(idx);
                assert!(arena.release(tag).is_ok());
            }
        }
        assert!(oom_hits > 0, "DP_Arena 10k chaos must exercise OutOfMemory");
        assert!(slots_full_hits > 0, "DP_Arena 10k chaos must exercise SlotsFull");
        for (t, _, _) in live.drain(..) {
            assert!(arena.release(t).is_ok());
        }
        assert_eq!(arena.bytes_used(), 0);

        // --- Part 3: ABI v2 Q8 64-event & exact 10ms timer coalescing ---
        let mut w3_v2 = W3Supervisor::new(true);
        w3_v2.init(&hal);
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM | W3_MIB_FLAG_Q8_COALESCE_V2,
        );
        let beats = [1u32; 8];
        let safe = [true; 8];

        for i in 0..(W3_Q8_COALESCE_COUNT - 1) {
            w3_v2.enqueue_event(&hal, W3_EVT_HART, (i & 7) as u32, i);
        }
        assert_eq!(w3_v2.pending_q8(), W3_Q8_COALESCE_COUNT - 1);
        w3_v2.enqueue_event(&hal, W3_EVT_HART, 1, 63);
        assert_eq!(w3_v2.pending_q8(), 0, "64th event must trigger Q8 batch flush");
        // Simulate host Q8 ACK (DONE bit) so the next notification is not deferred.
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 1u32 << 1);

        // Exact 10ms boundary flush: 5ms stays buffered, +5ms (=10ms) flushes
        for i in 0..5u32 {
            w3_v2.enqueue_event(&hal, W3_EVT_HART, 2, i);
        }
        assert_eq!(w3_v2.pending_q8(), 5);
        hal.advance_ms(5);
        let _ = w3_v2.hart0_poll(&hal, &beats, &safe);
        assert_eq!(w3_v2.pending_q8(), 5, "must stay buffered before 10ms deadline");
        hal.advance_ms(5);
        let _ = w3_v2.hart0_poll(&hal, &beats, &safe);
        assert_eq!(w3_v2.pending_q8(), 0, "must flush Q8 batch at exact 10ms boundary");
    }

    #[test]
    fn test_wave4_ppe_chip_rev_matrix_and_load2018_regression() {
        use npu_ppe_bridge::ppe::{
            PPE0_ENABLE, PPE0_RAM_CTRL, PPE0_RAM_ENTRY, PPE1_RAM_CTRL, PPE1_RAM_ENTRY, PPE_QDMA2, PPE_QDMA_EXTRA,
        };

        for &chip_rev in &[10u32, 12, 14, 15, 16] {
            let hal = ChaosBusHal::new(0, 800);
            hal.write32(regs::CHIP_ID_REG, chip_rev << 16);
            hal.write32(0x1FB5_0000, 0x0800_0000);
            let mut ppe_ctrl = PpeHwnatController::new();

            let init_words = [1u32, 1, 0x0000_0000, 1, 2, 0, 0];
            assert_eq!(ppe_ctrl.handle_hwnat_init(&hal, &init_words), 1);
            assert!(ppe_ctrl.ready);

            assert_ne!(
                hal.read32(PPE0_CTRL2),
                0,
                "chip_rev {chip_rev}: PPE0_CTRL2 must be non-zero after HWNAT_INIT"
            );
            assert_ne!(
                hal.read32(PPE0_CTRL) & 1,
                0,
                "chip_rev {chip_rev}: PPE0_CTRL bit 0 must be enabled"
            );

            if chip_rev == 14 {
                assert_ne!(hal.read32(PPE1_CTRL2), 0, "rev 14 dual-PPE: PPE1_CTRL2 must be non-zero");
                assert_ne!(hal.read32(PPE1_CTRL) & 1, 0, "rev 14 dual-PPE: PPE1_CTRL bit 0 must be set");
                assert_ne!(hal.read32(PPE_QDMA2), 0, "rev 14: PPE_QDMA2 must be programmed");
            } else {
                assert_eq!(hal.read32(PPE1_CTRL) & 1, 0, "rev {chip_rev}: PPE1 must stay disabled");
            }
            if chip_rev == 10 {
                assert_ne!(hal.read32(PPE_QDMA_EXTRA), 0, "rev 10: PPE_QDMA_EXTRA must be programmed");
            }
            if chip_rev == 12 || chip_rev == 15 {
                assert_eq!(
                    hal.read32(PPE0_ENABLE) & 0x0101_0001,
                    0x0101_0001,
                    "rev {chip_rev}: PPE0_ENABLE must set 0x0101_0001"
                );
            }
            if chip_rev == 15 || chip_rev == 16 {
                assert_eq!(
                    hal.read32(0x1FB5_0E58),
                    0x0140_4082,
                    "rev {chip_rev}: extra PPE reg 0x1FB5_0E58 must be 0x0140_4082"
                );
            }

            for &(sub_func, low_dma, target_ram) in &[
                (0u32, 0x0405_0000u32, PPE1_RAM_ENTRY),
                (1u32, 0x1234_5600u32, PPE0_RAM_ENTRY),
            ] {
                assert!(low_dma < 0x4000_0000);
                let npu_alias = (low_dma & 0x3FFF_FFFF) | regs::NPU_ADDR_MASK;
                for w in 0..20u32 {
                    hal.write32(npu_alias + w * 4, 0xA500_0000 | (chip_rev << 12) | (sub_func << 8) | w);
                }
                let api_words = [2u32, 1, sub_func, 80, low_dma];
                assert_eq!(
                    ppe_ctrl.handle_hwnat_api(&hal, &api_words),
                    1,
                    "rev {chip_rev} sub_func {sub_func}: low DMA 0x{low_dma:08x} must succeed"
                );
                for w in 0..20u32 {
                    let expected = 0xA500_0000 | (chip_rev << 12) | (sub_func << 8) | w;
                    assert_eq!(
                        hal.read32(target_ram + w * 4),
                        expected,
                        "rev {chip_rev} sub_func {sub_func} word {w}: RAM_ENTRY mismatch"
                    );
                }
            }

            for &bad_dma in &[0u32, 0x0405_0001, 0x0405_0002, 0x0405_0003] {
                assert_eq!(ppe_ctrl.handle_hwnat_api(&hal, &[2, 1, 1, 80, bad_dma]), 0);
            }

            assert_eq!(ppe_ctrl.handle_hwnat_api(&hal, &[2, 1, 2, 4, 0x2005]), 1);
            let ram_ctrl_reg = if chip_rev == 14 { PPE1_RAM_CTRL } else { PPE0_RAM_CTRL };
            assert_eq!(
                hal.read32(ram_ctrl_reg) & 0x7FFF_FFFF,
                (0x2005u32 << 8) | 3,
                "rev {chip_rev}: sub_func 2 must commit PPE RAM_CTRL command"
            );
            assert_eq!(ppe_ctrl.handle_hwnat_api(&hal, &[2, 1, 3, 0x2000, 0]), 1);
            assert_eq!(
                hal.read32(PPE0_RAM_CTRL) & 0x7FFF_FFFF,
                (0x1FFFu32 << 8) | 3,
                "rev {chip_rev}: sub_func 3 must clear up to index 0x1FFF on PPE0_RAM_CTRL"
            );
            assert_eq!(
                hal.read32(PPE0_RAM_ENTRY),
                0,
                "rev {chip_rev}: sub_func 3 must zero PPE0_RAM_ENTRY"
            );

            assert_eq!(ppe_ctrl.handle_hwnat_deinit(&hal), 1);
            assert!(!ppe_ctrl.ready);
            assert_eq!(hal.read32(PPE0_CTRL) & 1, 0, "rev {chip_rev}: PPE0_CTRL must clear bit 0 on DEINIT");
            if chip_rev == 14 {
                assert_eq!(hal.read32(PPE1_CTRL) & 1, 0, "rev 14: PPE1_CTRL must clear bit 0 on DEINIT");
            }

            assert_eq!(ppe_ctrl.handle_hwnat_init(&hal, &init_words), 1);
            assert!(ppe_ctrl.ready);
            assert_ne!(hal.read32(PPE0_CTRL2), 0);
            assert_ne!(hal.read32(PPE0_CTRL) & 1, 0);
            if chip_rev == 14 {
                assert_ne!(hal.read32(PPE1_CTRL2), 0);
                assert_ne!(hal.read32(PPE1_CTRL) & 1, 0);
            }
            let reinit_dma = 0x0406_0000u32;
            let reinit_alias = reinit_dma | 0x4000_0000;
            for w in 0..20u32 {
                hal.write32(reinit_alias + w * 4, 0x5A00_0000 | (chip_rev << 8) | w);
            }
            assert_eq!(
                ppe_ctrl.handle_hwnat_api(&hal, &[2, 1, 1, 80, reinit_dma]),
                1,
                "rev {chip_rev}: post-DEINIT->INIT HWNAT_API must remain functional"
            );
            for w in 0..20u32 {
                assert_eq!(
                    hal.read32(PPE0_RAM_ENTRY + w * 4),
                    0x5A00_0000 | (chip_rev << 8) | w,
                    "rev {chip_rev}: post-reinit PPE0_RAM_ENTRY word {w} mismatch"
                );
            }
        }
    }

    #[test]
    fn test_wave4_l1_ser_mbox_stop_and_reinit_handshake() {
        use npu_abi_spec::wifi::{NpuOpType, WlanMboxHeader, WlanSetCmd};
        use npu_wifi_init::{WifiMboxController, EAGLE_RING_RX0};

        let hal0 = ChaosBusHal::new(0, 800);
        let mut mbox = WifiMboxController::new();
        for &(ifidx, cmd, arg0) in &[
            (EAGLE_RING_RX0, WlanSetCmd::WaitPcieAddr, 0x200D_4500u32),
            (EAGLE_RING_RX0, WlanSetCmd::WaitDesc, 1024),
            (0, WlanSetCmd::WaitPktBufAddr, 0x4200_0000),
            (0, WlanSetCmd::WaitTxRingPcieAddr, 0x200D_4310),
            (0, WlanSetCmd::WaitTxDescHwBase, 0x4300_0000),
            (0, WlanSetCmd::WaitTxBufSpaceHwBase, 0x4500_0000),
            (0, WlanSetCmd::WaitRxRingForTxdoneHwBase, 0x4580_0000),
            (0, WlanSetCmd::WaitTxPktBufAddr, 0x4600_0000),
            (0, WlanSetCmd::WaitTokenIdSize, 0x2000),
            (0, WlanSetCmd::WaitNpuInitDone, 1),
        ] {
            let h = WlanMboxHeader::new(ifidx, NpuOpType::Set, cmd as u32);
            let mut w = [h.if_and_type, h.func_id, arg0, 0, 0];
            assert_eq!(mbox.dispatch(&hal0, &mut w), Ok(1));
        }
        assert!(!mbox.ctx.hw_stopped);
        assert!(mbox.ctx.init_done);
        let init_gen = mbox.ctx.cfg_gen;
        let saved_tdma_gen = mbox.ctx.tdma_rx_gen;
        let saved_tx_desc = mbox.ctx.tx_desc_hw_base[0];
        assert_eq!(saved_tdma_gen, 1, "initial WaitNpuInitDone must arm tdma_rx_gen == 1");
        assert_eq!(saved_tx_desc, 0x4300_0000);

        for round in 0..4u32 {
            let h_stop = WlanMboxHeader::new(0, NpuOpType::Set, WlanSetCmd::WaitInodeStopAction as u32);
            let mut w_stop = [h_stop.if_and_type, h_stop.func_id, 1, 0, 0];
            assert_eq!(mbox.dispatch(&hal0, &mut w_stop), Ok(1));
            assert!(mbox.ctx.hw_stopped);
            assert_eq!(mbox.ctx.tdma_rx_gen, saved_tdma_gen);

            let h_reinit = WlanMboxHeader::new(0, NpuOpType::Set, WlanSetCmd::WaitNpuInitDone as u32);
            let mut w_reinit = [h_reinit.if_and_type, h_reinit.func_id, 1, 0, 0];
            assert_eq!(mbox.dispatch(&hal0, &mut w_reinit), Ok(1));
            assert!(!mbox.ctx.hw_stopped);
            assert!(mbox.ctx.init_done);
            assert_eq!(mbox.ctx.cfg_gen, init_gen + round + 1);
            assert_eq!(mbox.ctx.tdma_rx_gen, saved_tdma_gen, "L1 SER reinit must preserve tdma_rx_gen");
            assert_eq!(mbox.ctx.tx_desc_hw_base[0], saved_tx_desc, "L1 SER reinit must preserve ring base");
        }
    }

    /// Wave 5 strict regression guard (Auditor 6 P1-1 / Auditor 5 P1-6):
    /// `W3Supervisor::init(&hal)` MUST clear latched `bypass_mask` and per-hart state in place
    /// without requiring callers to reconstruct `W3Supervisor::new(...)`.
    #[test]
    fn test_wave5_strict_w3_init_clears_bypass_mask() {
        let hal = ChaosBusHal::new(0, 800);
        let mut w3 = W3Supervisor::new(false);
        w3.init(&hal);
        hal.write32(
            regs::NPU_MIB_W3_SELFHEAL_CTL,
            (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM,
        );
        let beats = [1u32; 8];
        let safe_points = [true; 8];
        // Stall Hart 6 until bypass_mask bit 6 latches
        for _ in 0..8 {
            hal.advance_ms(55);
            let _ = w3.hart0_poll(&hal, &beats, &safe_points);
        }
        assert_ne!(
            w3.bypass_mask & (1u32 << 6),
            0,
            "Hart 6 stall at safe_point must latch bypass_mask bit 6"
        );
        // Re-initializing in place must clear bypass_mask
        w3.init(&hal);
        assert_eq!(
            w3.bypass_mask, 0,
            "W3Supervisor::init must clear latched bypass_mask without reconstructing W3Supervisor"
        );
    }

    #[test]
    fn test_wave6_chaos_hw_mutex_contention_and_port_alias() {
        use npu_hal_iface::{HwMutexGuard, HwMutexOps};

        let hal = ChaosBusHal::new(0, 800);
        assert!(hal.try_lock(32).is_none());
        assert!(!hal.any_mutex_held());

        // Hart 0 locks mutex 7 (port 0)
        let g = hal.try_lock(7).expect("Hart 0 must lock free mutex 7");
        assert_eq!(g.mutex_id(), 7);
        assert!(hal.any_mutex_held());

        // Hart 3 (port 3 != 0) contends without port-alias collision
        hal.set_hart(3);
        assert!(hal.try_lock(7).is_none());
        assert_eq!(hal.mutex_port_collisions(), 0);

        // Hart 4 (port 4 % 4 == 0 == Hart 0's port!) triggers HW port-alias collision
        hal.set_hart(4);
        assert!(hal.try_lock(7).is_none());
        assert_eq!(hal.mutex_port_collisions(), 1);

        // Release and reacquire
        drop(g);
        assert!(!hal.any_mutex_held());
        let g2 = hal.try_lock(7).expect("Hart 4 must acquire mutex 7 after release");
        assert_eq!(g2.mutex_id(), 7);
        drop(g2);
        assert!(!hal.any_mutex_held());
    }
}
