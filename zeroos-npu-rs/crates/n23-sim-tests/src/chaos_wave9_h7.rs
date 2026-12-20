//! Wave 9 M4 Hart 7 Control-Plane Consolidation & Non-Starvation Regression Suite.
//!
//! Verifies that after Hart 5 is repurposed to dedicated 5G Band 1 Wi-Fi TX (`run_hart5_etxf1`),
//! Hart 7 safely consolidates ALL five control-plane workloads without starvation, MIB corruption,
//! or HW_MUTEX collisions (`7 % 4 == 3`, Hart 7 NEVER touches Wi-Fi TX or HW_MUTEX):
//!   1. `tunnel_h7` (MIB25 ClankerNPU v1 ACK7)
//!   2. `tr471` (RFC2544 / TR-471 hardware generator & RX hook)
//!   3. `fasttab` (16 KiB SipHash ACL MIB command doorbell)
//!   4. `tunnel_h5` (migrated MIB25 ClankerNPU v1 ACK5)
//!   5. `frag` (bounded IP fragment reassembly timeout sweep for both `tunnel_h5` and `tunnel_h7`)

#![forbid(unsafe_code)]

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use npu_hal_iface::{
        regs, CacheOps, CycleCounter, HartInfo, HwMutexGuard, HwMutexOps, MmioOps,
    };
    use npu_runtime::poll_hart7_consolidated_tick;
    use npu_tunnel_acl::fasttab::{
        cmd_uncached_addr, FastTabOp, FastTable, FT_CMD_MAGIC, FT_CMD_WIN_BASE, FT_DOM_ACL_SRC,
        FT_VERSION,
    };
    use npu_tunnel_acl::tr471::{Tr471Cmd, Tr471Config, Tr471Engine, Tr471Err, Tr471State};
    use npu_tunnel_acl::tunnel::{
        FragKey, FragResult, TunnelEngine, FRAG_MAX_SLOTS, TUN_MIB_CMD_MAGIC, TUN_MIB_VERSION,
    };

    struct Hart7SimHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        cycles: Cell<u32>,
        clock_mhz: u32,
        hart_id: Cell<u8>,
        fences: Cell<u32>,
    }

    impl Hart7SimHal {
        fn new(hart_id: u8, clock_mhz: u32) -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(10_000),
                clock_mhz,
                hart_id: Cell::new(hart_id),
                fences: Cell::new(0),
            }
        }
        fn advance_cycles(&self, delta: u32) {
            self.cycles.set(self.cycles.get().wrapping_add(delta));
        }
        fn advance_ms(&self, ms: u32) {
            self.advance_cycles(ms.saturating_mul(self.clock_mhz).saturating_mul(1_000));
        }
    }

    impl MmioOps for Hart7SimHal {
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
    impl CacheOps for Hart7SimHal {
        fn fence_rw(&self) {
            self.fences.set(self.fences.get() + 1);
        }
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }
    impl CycleCounter for Hart7SimHal {
        fn mcycle(&self) -> u32 {
            self.cycles.get()
        }
        fn cpu_clock_mhz(&self) -> u32 {
            self.clock_mhz
        }
    }
    impl HartInfo for Hart7SimHal {
        fn hart_id(&self) -> u8 {
            self.hart_id.get()
        }
    }
    struct NeverMutexGuard;
    impl HwMutexGuard for NeverMutexGuard {
        fn mutex_id(&self) -> u8 {
            0
        }
    }
    /// Hard runtime poison: Hart 7 (`7 % 4 == 3`) MUST NEVER touch any HW_MUTEX.
    impl HwMutexOps for Hart7SimHal {
        type Guard<'a> = NeverMutexGuard where Self: 'a;
        fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
            panic!("Hart 7 must never touch HW_MUTEX (try_lock id={id})");
        }
        fn lock(&self, id: u8) -> Self::Guard<'_> {
            panic!("Hart 7 must never touch HW_MUTEX (lock id={id})");
        }
    }

    #[test]
    fn test_wave9_hart7_consolidated_five_subsystems_no_starvation() {
        // AN7581 calibrated clock is 800 MHz; Hart 7 owns all 5 control-plane engines.
        let hal = Hart7SimHal::new(7, 800);
        let mut fasttab = Box::new(FastTable::new());
        let mut tunnel_h5 = TunnelEngine::new(500);
        let mut tunnel_h7 = TunnelEngine::new(500);
        let mut tr471 = Tr471Engine::new();

        // Boot init on Hart 0 / Hart 7
        fasttab.init(&hal, &hal);
        tunnel_h5.publish_cap(&hal);
        assert!(tr471.init_page(&hal), "Hart 7 must own TR-471 page init");

        // Start a continuous TR-471 burst workload so Hart 7 stays busy while servicing all other engines.
        let mut tr_cfg = Tr471Config::DEFAULT_RFC2544;
        tr_cfg.count = 128;
        tr_cfg.burst = 4;
        // Provide non-zero bridge egress credit for real `poll_bridge_egress` hardware path.
        for ch in 0..8u32 {
            hal.write32(regs::BRIDGE_CH_CREDIT_BASE + ch * 4, 0x0400);
        }
        assert!(tr471.handle_command(&hal, 1, Tr471Cmd::Start, Some(tr_cfg)) == Tr471Err::None);
        assert!(tr471.state == Tr471State::Running);

        let cmd_addr = FT_CMD_WIN_BASE + 0x40;
        let cmd_unc = cmd_uncached_addr(cmd_addr);
        hal.write32(regs::NPU_MIB_FT_CMD_PHYS, cmd_addr);

        let mut ft_ok = 0u32;
        let mut tun5_acks = 0u32;
        let mut tun7_acks = 0u32;
        let mut tr_tx_total = 0u32;
        let mut frag5_reclaimed = 0u32;
        let mut frag7_reclaimed = 0u32;

        // Interleave 64 control-plane ticks with concurrent FastTab inserts, MIB25 commands,
        // TR-471 polling + RX hooks, and fragment flood/timeout sweeps across both tunnel engines.
        for tick in 1..=64u32 {
            // 1. Submit a FastTab IPv4 ACL insert every 2 ticks
            if tick % 2 == 1 {
                let seq = ft_ok + 1;
                hal.write32(cmd_unc, FT_CMD_MAGIC);
                hal.write32(
                    cmd_unc + 0x04,
                    ((FastTabOp::Insert as u32) << 16) | (FT_VERSION as u32),
                );
                hal.write32(cmd_unc + 0x08, seq);
                hal.write32(cmd_unc + 0x14, 4);
                hal.write32(cmd_unc + 0x18, 32);
                hal.write32(cmd_unc + 0x1C, FT_DOM_ACL_SRC);
                hal.write32(cmd_unc + 0x20, 0x0A00_0000 | tick);
                hal.write32(regs::NPU_MIB_FT_DOORBELL, seq);
            }

            // 2. Submit a ClankerNPU v1 MIB25 command every 4 ticks (both ACK5 and ACK7 must advance!)
            if tick % 4 == 1 {
                let seq = (tick / 4) + 1;
                let feats = (seq & 0x07) | 1;
                hal.write32(
                    regs::NPU_MIB_TUN_CMD,
                    (TUN_MIB_CMD_MAGIC << 24)
                        | ((seq & 0xFF) << 16)
                        | (TUN_MIB_VERSION << 12)
                        | feats,
                );
            }

            // 3. Inject partial fragments into both tunnel_h5 and tunnel_h7 to verify timeout sweep
            if tick == 8 {
                for s in 0..(FRAG_MAX_SLOTS / 2) {
                    let k5 = FragKey {
                        src_ip: 0x0A05_0000 + s as u32,
                        dst_ip: 0x0A05_FFFF,
                        ip_id: s as u16,
                        proto: 17,
                        family: 4,
                    };
                    let k7 = FragKey {
                        src_ip: 0x0A07_0000 + s as u32,
                        dst_ip: 0x0A07_FFFF,
                        ip_id: s as u16,
                        proto: 17,
                        family: 4,
                    };
                    assert!(
                        tunnel_h5.frag.insert_frag(k5, 0, 32, true, 0x8404_3000, hal.mcycle())
                            == FragResult::Pending
                    );
                    assert!(
                        tunnel_h7.frag.insert_frag(k7, 0, 32, true, 0x8404_4000, hal.mcycle())
                            == FragResult::Pending
                    );
                }
            }

            // Advance 1 ms (800,000 cycles) -> exceeds 500-tick frag timeout on subsequent iterations
            hal.advance_ms(1);

            // Invoke the EXACT shared Hart 7 consolidated tick body used by `run_hart7_tr471`.
            let res = poll_hart7_consolidated_tick(
                &mut tunnel_h5,
                &mut fasttab,
                &mut tunnel_h7,
                &mut tr471,
                &hal,
            );
            if res.tun7_acked {
                tun7_acks += 1;
            }
            if res.tun5_acked {
                tun5_acks += 1;
            }
            if res.ft_processed {
                ft_ok += 1;
            }
            tr_tx_total += res.tr471_tx;
            let _ = tr471.rx_hook(&hal, true, tr_cfg.test_id, tick, tr_cfg.frame_len);
            frag5_reclaimed += res.frag5_reclaimed;
            frag7_reclaimed += res.frag7_reclaimed;
        }

        // Verify every single consolidated subsystem made full forward progress with 0 starvation.
        assert_eq!(ft_ok, 32, "FastTab on Hart 7 must process all 32 ACL inserts");
        assert!(
            fasttab.lookup(FT_DOM_ACL_SRC, 4, &[0x0A00_0001, 0, 0, 0]).is_some(),
            "FastTab rule inserted via Hart 7 must be immediately searchable"
        );
        assert_eq!(tun5_acks, 16, "Migrated tunnel_h5 MIB25 must ACK all 16 commands");
        assert_eq!(tun7_acks, 16, "Native tunnel_h7 MIB25 must ACK all 16 commands");
        assert_eq!(
            hal.read32(regs::NPU_MIB_TUN_ACK5),
            hal.read32(regs::NPU_MIB_TUN_ACK7),
            "ACK5 and ACK7 must remain synchronized on Hart 7"
        );
        assert!(tr_tx_total > 0, "TR-471 must transmit frames without starvation");
        assert_eq!(
            frag5_reclaimed,
            (FRAG_MAX_SLOTS / 2) as u32,
            "Migrated tunnel_h5 frag sweep on Hart 7 must reclaim all timed-out slots"
        );
        assert_eq!(
            frag7_reclaimed,
            (FRAG_MAX_SLOTS / 2) as u32,
            "Native tunnel_h7 frag sweep on Hart 7 must reclaim all timed-out slots"
        );

        // Clean stop transition on TR-471
        assert!(tr471.handle_command(&hal, 2, Tr471Cmd::Stop, None) == Tr471Err::None);
        hal.advance_ms(200);
        let _ = tr471.poll(&hal);
        assert!(tr471.state == Tr471State::Done);
    }
}
