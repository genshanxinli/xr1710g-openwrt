//! Host-side 8-Hart Bus Simulator & Stage N2/N3 Verification Suite.
//!
//! Covers all required scenarios (including post-review expanded edge cases):
//! 1. PPE 16K (`0x4000`) boundary, hash, bind/lookup, aging sweep
//! 2. Bridge 8ch / 4-patch rule engine + TDMA scheduler + Host Adaptor state machine
//! 3. FastTable 16 KiB SipHash ACL: `size_of <= 16 KiB`, `FASTTAB_BASE` window sync, v4/v6 hit & drop, bad-alignment/range reject, `MIB17..20/28/29`
//! 4. Tunnel Type 140 + bounded IP fragment reassembly: out-of-order, overlap drop, >8 parts drop, table-full flood drop, timeout reclamation, Hart 5/7 guard
//! 5. Hart 7 TR-471 / RFC2544: strict Hart 7 ownership (`init_page` & `rx_hook`), channel 7 rejection, full `Running -> Stopping -> Done` transition
//! 6. Hart 0 W3 50ms self-heal (`MIB15/16`, `.sram_priv 0x3E907800..0x3E908000`) + ABI v2 Q8 aggregation (`>= 64` or `>= 10ms`) + ABI v1 compat immediate flush
//! 7. Hart 6 `tlm_sample(lane, bytes)` non-zero producer counts & DRAM ring, AOT 4x32 KiB full-body checksum verifier (slot 0 & slot 1 with `entry_offset > 64`), BYPASS switch & recovery, `DP_Arena`
//! 8. 8-Hart deterministic scheduling, safe-point tracking, & PLIC dispatch (valid, spurious 0, out-of-range)

#![forbid(unsafe_code)]

pub mod chaos_wave3;
pub mod chaos_wave9_h7;

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use npu_hal_iface::{regs, CacheOps, CycleCounter, DmaRingOps, HartInfo, MmioOps};
    use npu_ppe_bridge::bridge::{Bridge8Ch, BridgeError, TunnPatch, TunnPlan, TunnSegPlan};
    use npu_ppe_bridge::hostadpt::{HostAdaptor, HostFrameMeta};
    use npu_ppe_bridge::ppe::{FoeEntry, FoeKey, FoeState, PpeFoeTable, FOE_ENTRIES};
    use npu_ppe_bridge::tdma::TdmaScheduler;
    use npu_runtime::{HartRole, Neon4WifiHooks, NpuRuntime, PlicDispatchOutcome};
    use npu_supervisor::dp_arena::{DpArena, DpArenaErr};
    use npu_supervisor::operator::{
        BypassState, NullSandboxHook, OperatorFault, OperatorGovernance, OperatorSandboxHook,
        MIB14_FAULT_HART6_BYPASS, OP_SLOT_MAGIC, OP_VERIFY_MAGIC,
    };
    use npu_supervisor::tlm::{
        TlmRing, LANE_BYPASS, LANE_OPERATOR, LANE_RX_ENET, LANE_TUNNEL_H5, TLM_MAGIC,
    };
    use npu_supervisor::w3::{
        W3Supervisor, W3_EVT_HART, W3_MIB_FLAG_ARM, W3_MIB_FLAG_Q8_COALESCE_V2, W3_MIB_MAGIC,
        W3_Q8_COALESCE_COUNT,
    };
    use npu_tunnel_acl::fasttab::{
        cmd_phys_ok, cmd_uncached_addr, FastTabError, FastTabOp, FastTable, FT_CAP_MAGIC,
        FT_CMD_MAGIC, FT_CMD_WIN_BASE, FT_C_CMD_ERR, FT_DOM_ACL_SRC, FT_DOM_DIRECT, FT_HDR_MAGIC,
        FT_VERSION,
    };
    use npu_tunnel_acl::tr471::{
        Tr471Cmd, Tr471Config, Tr471Engine, Tr471Err, Tr471State, TR471_MAGIC,
    };
    use npu_tunnel_acl::tunnel::{
        FragKey, FragResult, TunExtFlow, TunExtTemplate, TunnelEngine, FRAG_MAX_SLOTS,
        TUN_EXT_FLOW_MAGIC, TUN_EXT_TPL_MAGIC, TUN_MIB_CMD_MAGIC, TUN_MIB_FEAT_EXT_EN,
    };

    const HW_MUTEX_PORTS: u8 = 4;

    struct SimBusHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        cycles: Cell<u32>,
        clock_mhz: u32,
        hart_id: Cell<u8>,
        fences: Cell<u32>,
        dcache_invs: Cell<u32>,
        /// Tracks `(owner_hart_id, owner_hw_port)` per hardware mutex (0..32).
        /// AN7581 exposes 4 HW lock ports (`hart_id % 4`), so `hart` and `hart ^ 4` alias.
        mutex_owners: RefCell<[Option<(u8, u8)>; 32]>,
        mutex_port_collisions: Cell<u32>,
    }

    impl SimBusHal {
        fn new(hart_id: u8, clock_mhz: u32) -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                cycles: Cell::new(1_000),
                clock_mhz,
                hart_id: Cell::new(hart_id),
                fences: Cell::new(0),
                dcache_invs: Cell::new(0),
                mutex_owners: RefCell::new([None; 32]),
                mutex_port_collisions: Cell::new(0),
            }
        }
        fn set_hart(&self, hart: u8) { self.hart_id.set(hart); }
        fn advance_cycles(&self, delta: u32) { self.cycles.set(self.cycles.get().wrapping_add(delta)); }
        fn advance_ms(&self, ms: u32) {
            self.advance_cycles(ms.saturating_mul(self.clock_mhz).saturating_mul(1_000));
        }
        fn any_mutex_held(&self) -> bool {
            self.mutex_owners.borrow().iter().any(|o| o.is_some())
        }
        fn mutex_port_collisions(&self) -> u32 {
            self.mutex_port_collisions.get()
        }
    }

    impl MmioOps for SimBusHal {
        fn read32(&self, addr: u32) -> u32 { *self.mem.borrow().get(&addr).unwrap_or(&0) }
        fn write32(&self, addr: u32, val: u32) { self.mem.borrow_mut().insert(addr, val); }
    }
    impl CacheOps for SimBusHal {
        fn fence_rw(&self) { self.fences.set(self.fences.get() + 1); }
        fn dcache_inv_line_0xfc2(&self, _addr: u32) { self.dcache_invs.set(self.dcache_invs.get() + 1); }
    }
    impl CycleCounter for SimBusHal {
        fn mcycle(&self) -> u32 { self.cycles.get() }
        fn cpu_clock_mhz(&self) -> u32 { self.clock_mhz }
    }
    impl HartInfo for SimBusHal {
        fn hart_id(&self) -> u8 { self.hart_id.get() }
    }
    struct SimMutexGuard<'g> {
        hal: &'g SimBusHal,
        id: u8,
    }
    impl npu_hal_iface::HwMutexGuard for SimMutexGuard<'_> {
        fn mutex_id(&self) -> u8 { self.id }
    }
    impl Drop for SimMutexGuard<'_> {
        fn drop(&mut self) {
            self.hal.mutex_owners.borrow_mut()[self.id as usize] = None;
        }
    }
    impl npu_hal_iface::HwMutexOps for SimBusHal {
        type Guard<'g>
            = SimMutexGuard<'g>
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
            Some(SimMutexGuard { hal: self, id })
        }
    }
    impl DmaRingOps for SimBusHal {
        fn ring_read_word(&self, addr: u32) -> u32 { self.read32(addr) }
        fn ring_write_word(&self, addr: u32, val: u32) { self.write32(addr, val); }
        fn dma_copy(&self, _ch: u32, src: u32, dst: u32, len: u32) -> bool {
            let words = (len + 3) / 4;
            for i in 0..words {
                let v = self.read32(src + i * 4);
                self.write32(dst + i * 4, v);
            }
            true
        }
    }

    #[test]
    fn test_ppe_16k_boundary_hash_and_aging() {
        assert_eq!(FOE_ENTRIES, 0x4000);
        let mut ppe = Box::new(PpeFoeTable::new(0x1234_5678, 100, 20));
        let mut boundary_entry = FoeEntry::EMPTY;
        boundary_entry.state = FoeState::Bind;
        assert!(ppe.write_at(0x3FFF, boundary_entry));
        assert!(!ppe.write_at(0x4000, boundary_entry));
        assert!(ppe.get_entry(0x3FFF).is_some());
        assert!(ppe.get_entry(0x4000).is_none());

        let key = FoeKey { src_ip: 0xC0A8_010A, dst_ip: 0x0808_0808, src_port: 54321, dst_port: 443, proto: 6 };
        let idx = ppe.insert_or_bind(key, FoeState::Bind, 1, 100, 10);
        assert!(idx < FOE_ENTRIES);
        let (hit_idx, hit_entry) = ppe.lookup(&key, 50).expect("must hit");
        assert_eq!(hit_idx, idx);
        assert!(hit_entry.state == FoeState::Bind);
        assert_eq!(hit_entry.hit_count, 1);

        assert_eq!(ppe.age_sweep(idx, 1, 200), 1);
        assert!(ppe.lookup(&key, 201).is_none());
    }

    #[test]
    fn test_bridge_8ch_4patch_tdma_and_hostadpt() {
        let hal = SimBusHal::new(0, 950);
        let mut bridge = Bridge8Ch::new();
        assert!(bridge.init_core0(&hal, 0x8408_0000).is_ok());
        assert!(bridge.channel(7).is_some());
        assert!(bridge.channel(8).is_none());

        let mut seg = TunnSegPlan::EMPTY;
        seg.src = 0x8404_0000;
        seg.len = 128;
        for i in 0..4u16 {
            assert!(seg.add_patch(TunnPatch::new_host(i * 2, 0x1000 + i)).is_ok());
        }
        assert!(seg.add_patch(TunnPatch::new_host(10, 0x9999)) == Err(BridgeError::PatchOverflow));
        let mut plan = TunnPlan::new();
        assert!(plan.add_seg(seg).is_ok());

        let mut tdma = TdmaScheduler::new(0x8405_0000, 0x8406_0000);
        tdma.init_all(&hal);
        assert!(tdma.submit(&hal, 0, 0x8404_0100, 256, 1).is_ok());

        hal.write32(regs::HOSTADPT_TX_DMA_PTR, 0x8407_0000);
        hal.write32(regs::HOSTADPT_RX_DMA_PTR, 0x8407_1000);
        let mut ha = HostAdaptor::new();
        assert!(ha.try_init(&hal));
        // Pre-populate a valid DRAM dst_buf in the OUT ring descriptor (+12) at uncached alias
        hal.ring_write_word(0x4407_0000 + 12, 0x4600_0000);
        let meta = HostFrameMeta {
            buf_addr: 0x8404_0200, pkt_len: 128, orig_len: 128, wcid: 1,
            amsdu: 0, fwd_type: 1, is_last: true, info: 0,
        };
        assert!(ha.submit(&hal, 0, &meta).is_ok());
    }

    #[test]
    fn test_fasttab_16k_window_siphash_v4_v6_and_bad_alignment_reject() {
        assert!(core::mem::size_of::<FastTable>() <= regs::FASTTAB_SIZE as usize);
        let hal = SimBusHal::new(5, 950);
        let mut ft = Box::new(FastTable::new());
        ft.init(&hal, &hal);
        assert_eq!(hal.read32(regs::NPU_MIB_FT_CAP), FT_CAP_MAGIC);
        assert_eq!(hal.read32(regs::FASTTAB_BASE), FT_HDR_MAGIC);

        assert!(!cmd_phys_ok(0x8404_0004));
        assert!(!cmd_phys_ok(0x83FF_FFC0));
        assert!(!cmd_phys_ok(0x8420_0000));

        hal.write32(regs::NPU_MIB_FT_CMD_PHYS, 0x8404_0004);
        hal.write32(regs::NPU_MIB_FT_DOORBELL, 1);
        assert!(ft.poll_mib(&hal, &hal) == Some(Err(FastTabError::BadArg)));
        assert_eq!(hal.read32(regs::NPU_MIB_FT_ACK), 0);
        assert!(ft.counter(FT_C_CMD_ERR) >= 1);

        // Insert Drop rule via 64B aligned MIB command in FT_CMD_WIN -> syncs into FASTTAB_BASE window
        let cmd_addr = FT_CMD_WIN_BASE + 0x40;
        let cmd_unc = cmd_uncached_addr(cmd_addr);
        hal.write32(cmd_unc, FT_CMD_MAGIC);
        hal.write32(cmd_unc + 0x04, ((FastTabOp::Insert as u32) << 16) | (FT_VERSION as u32));
        hal.write32(cmd_unc + 0x08, 2);
        hal.write32(cmd_unc + 0x14, 4); // family = IPv4
        hal.write32(cmd_unc + 0x18, 32); // plen = 32
        hal.write32(cmd_unc + 0x1C, FT_DOM_ACL_SRC); // dom
        hal.write32(cmd_unc + 0x20, 0x0A00_0001); // addr0
        hal.write32(regs::NPU_MIB_FT_CMD_PHYS, cmd_addr);
        hal.write32(regs::NPU_MIB_FT_DOORBELL, 2);
        assert!(ft.poll_mib(&hal, &hal) == Some(Ok(FastTabOp::Insert)));
        assert_eq!(hal.read32(regs::FASTTAB_BASE + 0x28), ft.generation()); // generation in 16KiB window header

        assert!(ft.lookup(FT_DOM_ACL_SRC, 4, &[0x0A00_0001, 0, 0, 0]).is_some());

        // Insert IPv6 Direct rule via 64B command block
        let v6_src = [0x2001_0db8, 0, 0, 1];
        hal.write32(cmd_unc + 0x04, ((FastTabOp::Insert as u32) << 16) | (FT_VERSION as u32));
        hal.write32(cmd_unc + 0x08, 3);
        hal.write32(cmd_unc + 0x14, 6); // family = IPv6
        hal.write32(cmd_unc + 0x18, 128); // plen = 128
        hal.write32(cmd_unc + 0x1C, FT_DOM_DIRECT);
        for i in 0..4 {
            hal.write32(cmd_unc + 0x20 + i * 4, v6_src[i as usize]);
        }
        hal.write32(regs::NPU_MIB_FT_DOORBELL, 3);
        assert!(ft.poll_mib(&hal, &hal) == Some(Ok(FastTabOp::Insert)));
        assert_eq!(hal.read32(regs::FASTTAB_BASE + 0x28), ft.generation()); // generation in 16KiB window header

        assert!(ft.lookup(FT_DOM_DIRECT, 6, &v6_src).is_some());

        ft.sync_mibs(&hal);
        let state = hal.read32(regs::NPU_MIB_FT_STATE);
        assert_eq!(state, (ft.generation() << 8) | (ft.flags() as u32 & 0xFF));
        let counters = hal.read32(regs::NPU_MIB_FT_COUNTERS);
        assert_eq!(counters, 0);

        // Verify non-zero slot words exist in 16 KiB window before Flush
        let window_has_nonzero = |h: &SimBusHal| -> bool {
            let mut off = 0x100u32;
            while off < regs::FASTTAB_SIZE {
                if h.read32(regs::FASTTAB_BASE + off) != 0 {
                    return true;
                }
                off += 4;
            }
            false
        };
        assert!(window_has_nonzero(&hal));

        // Flush via MIB command must zero all 0x100..0x4000 window words (no ghost rules)
        hal.write32(cmd_unc + 0x04, ((FastTabOp::Flush as u32) << 16) | (FT_VERSION as u32));
        hal.write32(cmd_unc + 0x08, 4);
        hal.write32(cmd_unc + 0x14, 0);
        hal.write32(regs::NPU_MIB_FT_DOORBELL, 4);
        assert!(ft.poll_mib(&hal, &hal) == Some(Ok(FastTabOp::Flush)));
        assert!(ft.lookup(FT_DOM_ACL_SRC, 4, &[0x0A00_0001, 0, 0, 0]).is_none());
        assert!(ft.lookup(FT_DOM_DIRECT, 6, &v6_src).is_none());
        assert!(!window_has_nonzero(&hal));

        // Re-insert v4, then SetKey rotates cookie key without flushing existing rules, and scrubs c.key
        hal.write32(cmd_unc + 0x04, ((FastTabOp::Insert as u32) << 16) | (FT_VERSION as u32));
        hal.write32(cmd_unc + 0x08, 5);
        hal.write32(cmd_unc + 0x14, 4);
        hal.write32(cmd_unc + 0x18, 32);
        hal.write32(cmd_unc + 0x1C, FT_DOM_ACL_SRC);
        hal.write32(cmd_unc + 0x20, 0x0A00_0001);
        hal.write32(regs::NPU_MIB_FT_DOORBELL, 5);
        assert!(ft.poll_mib(&hal, &hal) == Some(Ok(FastTabOp::Insert)));
        assert!(window_has_nonzero(&hal));

        hal.write32(cmd_unc + 0x04, ((FastTabOp::SetKey as u32) << 16) | (FT_VERSION as u32));
        hal.write32(cmd_unc + 0x08, 6);
        hal.write32(cmd_unc + 0x20, 0x1122_3344);
        hal.write32(cmd_unc + 0x24, 0x5566_7788);
        hal.write32(cmd_unc + 0x28, 0x99AA_BBCC);
        hal.write32(cmd_unc + 0x2C, 0xDDEE_FF00);
        hal.write32(regs::NPU_MIB_FT_DOORBELL, 6);
        assert!(ft.poll_mib(&hal, &hal) == Some(Ok(FastTabOp::SetKey)));
        assert!(window_has_nonzero(&hal));
        assert!(ft.lookup(FT_DOM_ACL_SRC, 4, &[0x0A00_0001, 0, 0, 0]).is_some());

        // Dirty window slot (including 0x3AC0..0x4000 tail) + re-init must zero full 16 KiB window
        hal.write32(regs::FASTTAB_BASE + 0x100, 0xDEAD_BEEF);
        hal.write32(regs::FASTTAB_BASE + 0x3FFC, 0xCAFE_BABE);
        assert!(window_has_nonzero(&hal));
        ft.init(&hal, &hal);
        assert!(!window_has_nonzero(&hal));
    }

    #[test]
    fn test_tunnel_type140_and_frag_ooo_overlap_flood_timeout() {
        let hal = SimBusHal::new(5, 950);
        let mut tun = TunnelEngine::new(50);

        // Non-5/7 hart must be rejected by poll_mib_cmd
        hal.write32(regs::NPU_MIB_TUN_CMD, (TUN_MIB_CMD_MAGIC << 24) | (1u32 << 12) | TUN_MIB_FEAT_EXT_EN);
        assert!(!tun.poll_mib_cmd(&hal, 3));
        assert!(tun.poll_mib_cmd(&hal, 5));

        let tpl = TunExtTemplate { magic: TUN_EXT_TPL_MAGIC, op: 1, flags: 1, hdr_len: 40, mtu: 1400 };
        assert!(tun.set_template(0, tpl));
        let flow = TunExtFlow { magic: TUN_EXT_FLOW_MAGIC, tpl_idx: 0, op: 1, flags: 1, arg0: 0x55 };
        assert!(tun.set_flow(0, flow));
        assert!(tun.resolve_ext_flow(0).is_some());

        // Out-of-order IP fragment reassembly
        let k1 = FragKey { src_ip: 0x0A01_0001, dst_ip: 0x0A01_0002, ip_id: 0x1122, proto: 17, family: 4 };
        assert!(tun.frag.insert_frag(k1, 64, 32, false, 0x8404_1000, 10) == FragResult::Pending);
        assert!(tun.frag.insert_frag(k1, 32, 32, true, 0x8404_1040, 12) == FragResult::Pending);
        // Overlapping fragment must be dropped cleanly
        assert!(tun.frag.insert_frag(k1, 48, 32, true, 0x8404_1060, 13) == FragResult::Dropped);
        match tun.frag.insert_frag(k1, 0, 32, true, 0x8404_1080, 15) {
            FragResult::Reassembled { total_len, part_count } => {
                assert_eq!(total_len, 96);
                assert_eq!(part_count, 3);
            }
            _ => panic!("expected complete reassembly"),
        }

        // >8 parts drop check
        let k_many = FragKey { src_ip: 0x0A01_0010, dst_ip: 0x0A01_0011, ip_id: 0x2200, proto: 17, family: 4 };
        for i in 0..8u16 {
            assert!(tun.frag.insert_frag(k_many, i * 16, 16, true, 0x8404_2000, 20) == FragResult::Pending);
        }
        assert!(tun.frag.insert_frag(k_many, 128, 16, false, 0x8404_2000, 20) == FragResult::Dropped);

        // Table-full flood safety + timeout reclamation
        for s in 0..FRAG_MAX_SLOTS {
            let kf = FragKey { src_ip: 0x0A02_0000 + s as u32, dst_ip: 0x0A02_FFFF, ip_id: s as u16, proto: 17, family: 4 };
            assert!(tun.frag.insert_frag(kf, 0, 32, true, 0x8404_3000, 30) == FragResult::Pending);
        }
        let k_overflow = FragKey { src_ip: 0x0A09_0001, dst_ip: 0x0A09_0002, ip_id: 999, proto: 17, family: 4 };
        assert!(tun.frag.insert_frag(k_overflow, 0, 32, true, 0x8404_3000, 30) == FragResult::Dropped);
        assert_eq!(tun.frag.sweep_timeouts(70), 0);
        assert_eq!(tun.frag.sweep_timeouts(81), FRAG_MAX_SLOTS as u32);
    }

    #[test]
    fn test_hart7_tr471_ownership_and_state_transitions() {
        let hal = SimBusHal::new(5, 950);
        let mut tr = Tr471Engine::new();
        assert!(!tr.init_page(&hal));

        hal.set_hart(7);
        assert!(tr.init_page(&hal));
        assert_eq!(hal.read32(regs::TR471_BASE - regs::NPU_ADDR_MASK), TR471_MAGIC);

        let mut bad_cfg = Tr471Config::DEFAULT_RFC2544;
        bad_cfg.channel = 7;
        assert!(tr.validate_cfg(&bad_cfg, 950) == Err(Tr471Err::BadChannel));

        let mut cfg = Tr471Config::DEFAULT_RFC2544;
        cfg.count = 4;
        cfg.burst = 2;
        assert!(tr.handle_command(&hal, 1, Tr471Cmd::Start, Some(cfg)) == Tr471Err::None);
        assert!(tr.state == Tr471State::Running);

        hal.advance_ms(1);
        let tx1 = tr.poll(&hal);
        assert!(tx1 > 0);

        // rx_hook must reject non-Hart7 callers
        hal.set_hart(5);
        assert!(!tr.rx_hook(&hal, true, cfg.test_id, 1, cfg.frame_len));
        hal.set_hart(7);
        assert!(tr.rx_hook(&hal, true, cfg.test_id, 1, cfg.frame_len));

        assert!(tr.handle_command(&hal, 2, Tr471Cmd::Stop, None) == Tr471Err::None);
        hal.advance_ms(200);
        let _ = tr.poll(&hal);
        assert!(tr.state == Tr471State::Done);
    }

    #[test]
    fn test_hart0_w3_50ms_trigger_q8_v2_and_v1_compat() {
        let hal = SimBusHal::new(0, 950);
        let mut w3 = W3Supervisor::new(true);
        w3.init(&hal);

        let ctl = (W3_MIB_MAGIC << 16) | W3_MIB_FLAG_ARM | W3_MIB_FLAG_Q8_COALESCE_V2;
        hal.write32(regs::NPU_MIB_W3_SELFHEAL_CTL, ctl);

        let beats = [1u32; 8];
        let safe_pts = [true; 8];
        hal.advance_ms(50);
        let _ = w3.hart0_poll(&hal, &beats, &safe_pts);
        assert!(w3.wd_beat >= 1);
        assert_ne!(hal.read32(regs::NPU_MIB_W3_SELFHEAL_STATUS), 0);

        for i in 0..(W3_Q8_COALESCE_COUNT - 1) {
            w3.enqueue_event(&hal, W3_EVT_HART, 6, i);
        }
        assert_eq!(w3.pending_q8(), W3_Q8_COALESCE_COUNT - 1);
        let posts_before = w3.q8_posts;

        w3.enqueue_event(&hal, W3_EVT_HART, 6, 63);
        assert_eq!(w3.pending_q8(), 0);
        assert_eq!(w3.q8_posts, posts_before + 1);
        assert!(w3.q8_events_flushed >= 64);
        // Simulate host Q8 ACK (sets DONE) before the next post, matching the
        // kernel driver's airoha_npu_mbox_q8_ack() release protocol.
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 1u32 << 1);

        w3.enqueue_event(&hal, W3_EVT_HART, 6, 100);
        assert_eq!(w3.pending_q8(), 1);
        hal.advance_ms(11);
        let _ = w3.hart0_poll(&hal, &beats, &safe_pts);
        assert_eq!(w3.pending_q8(), 0);
        assert!(w3.q8_posts >= posts_before + 2);

        // ABI v1 compatibility mode: immediate flush on every single event
        // (host ACKs the previous Q8 record by setting DONE first).
        hal.write32(regs::mbq_ctrl3(regs::MBQ_NOTIFY), 1u32 << 1);
        let mut w3_v1 = W3Supervisor::new(false);
        w3_v1.init(&hal);
        w3_v1.enqueue_event(&hal, W3_EVT_HART, 6, 1);
        assert_eq!(w3_v1.pending_q8(), 0);
        assert_eq!(w3_v1.q8_posts, 1);
    }

    struct MockSandbox {
        cycles_to_return: u32,
        fail_next: bool,
    }

    impl OperatorSandboxHook for MockSandbox {
        fn run_sandbox(&mut self, _slot_id: u8, _entry_addr: u32, _max_cycles: u32) -> Result<u32, OperatorFault> {
            if self.fail_next { Err(OperatorFault::SandboxTrapped) } else { Ok(self.cycles_to_return) }
        }
    }

    fn write_valid_aot_slot(hal: &SimBusHal, slot_id: u8, code_words: &[u32], entry_off: u32) {
        let base = regs::OP_SLOT_BASE + (slot_id as u32) * regs::OP_SLOT_SIZE;
        let code_size = (code_words.len() as u32) * 4;
        let rodata_size = 64u32;
        let max_cycles = 50_000u32;
        let max_stack = 256u32;
        let mut checksum = OP_SLOT_MAGIC ^ OP_VERIFY_MAGIC ^ code_size ^ rodata_size ^ entry_off ^ max_cycles ^ max_stack;
        for (i, &w) in code_words.iter().enumerate() {
            hal.write32(base + 64 + (i as u32) * 4, w);
            checksum ^= w;
        }
        hal.write32(base, OP_SLOT_MAGIC);
        hal.write32(base + 4, OP_VERIFY_MAGIC);
        hal.write32(base + 8, code_size);
        hal.write32(base + 12, rodata_size);
        hal.write32(base + 16, entry_off);
        hal.write32(base + 20, max_cycles);
        hal.write32(base + 24, max_stack);
        hal.write32(base + 28, checksum);
    }

    #[test]
    fn test_hart6_tlm_sample_aot_full_checksum_bypass_and_dp_arena() {
        let hal = SimBusHal::new(6, 950);
        let mut tlm = TlmRing::new();
        tlm.init(&hal, &hal);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE), TLM_MAGIC);

        assert!(tlm.tlm_sample(&hal, &hal, &hal, LANE_RX_ENET, 1500));
        assert!(tlm.tlm_sample(&hal, &hal, &hal, LANE_RX_ENET, 64));
        let snap = tlm.lane_snapshot(LANE_RX_ENET).expect("lane 0");
        assert_eq!(snap.total_pkts, 2);
        assert_eq!(snap.total_bytes, 1564);
        assert_eq!(hal.read32((regs::TLM_RING_BASE - regs::NPU_ADDR_MASK) + 8), 1500);

        // AOT slot 0 + slot 1 (with entry_offset > 64) + full code-body tamper rejection
        let mut gov = OperatorGovernance::new(2);
        gov.init(&hal, &hal);
        let code = [0x0000_0013u32, 0x0000_0013, 0x0000_0013, 0x0000_8067];
        write_valid_aot_slot(&hal, 0, &code, 64);
        write_valid_aot_slot(&hal, 1, &code, 72); // entry_offset > 64
        assert!(gov.load_and_verify_slot(&hal, &hal, 0).is_ok());
        assert!(gov.load_and_verify_slot(&hal, &hal, 1).is_ok());

        // Tamper last instruction in slot 2 -> full-body checksum must catch it
        write_valid_aot_slot(&hal, 2, &code, 64);
        hal.write32(regs::OP_SLOT_BASE + 2 * regs::OP_SLOT_SIZE + 64 + 12, 0xDEAD_BEEF);
        assert!(gov.load_and_verify_slot(&hal, &hal, 2) == Err(OperatorFault::ChecksumMismatch));

        let mut sb = MockSandbox { cycles_to_return: 1200, fail_next: false };
        assert!(gov.poll_tick(&hal, &hal, &hal, &mut tlm, &mut sb) == Ok(Some((0, 1200))));
        assert!(gov.poll_tick(&hal, &hal, &hal, &mut tlm, &mut sb) == Ok(Some((1, 1200))));
        assert_eq!(tlm.lane_snapshot(LANE_OPERATOR).unwrap().total_pkts, 2);

        hal.write32(regs::NPU_MIB_FAULT_INJECT, MIB14_FAULT_HART6_BYPASS);
        assert!(gov.poll_tick(&hal, &hal, &hal, &mut tlm, &mut sb) == Err(OperatorFault::FaultInjected));
        assert!(gov.is_bypass() && gov.bypass_stats().state == BypassState::BypassActive);
        assert!(tlm.lane_snapshot(LANE_BYPASS).unwrap().total_pkts >= 1);

        hal.write32(regs::NPU_MIB_FAULT_INJECT, 0);
        assert!(gov.try_recover(&hal));
        assert!(gov.poll_tick(&hal, &hal, &hal, &mut tlm, &mut sb) == Ok(Some((0, 1200))));
        assert!(gov.bypass_stats().state == BypassState::Normal);

        let mut arena = DpArena::new(true);
        let r0 = arena.reserve(1, 6, 4096).expect("reserve 4K");
        assert!(arena.contains(r0.phys_addr, r0.size));
        assert!(arena.reserve(2, 6, 0) == Err(DpArenaErr::ZeroSize));
        assert!(arena.release(1).is_ok());
    }

    struct SimNeon4Wifi;
    impl Neon4WifiHooks for SimNeon4Wifi {
        fn poll_hart1_erxd<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 512 }
        fn poll_hart2_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 256 }
        fn poll_hart3_ec3l<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 1 }
        fn poll_hart4_erfl<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 1 }
    }

    #[test]
    fn test_8_hart_scheduling_determinism_and_plic_dispatch() {
        let run_once = || {
            let hal = SimBusHal::new(0, 950);
            let mut rt = Box::new(NpuRuntime::new(true, true, 0x8405_0000, 0x8406_0000, 50, 2));
            rt.init_control_plane(&hal, 0x8408_0000);
            hal.set_hart(7);
            assert!(rt.init_hart7_tr471(&hal));

            let mut wifi = SimNeon4Wifi;
            let mut sb = NullSandboxHook;
            let mut trace = Vec::new();

            for round in 0..4u32 {
                for hart in 0..8u8 {
                    hal.set_hart(hart);
                    hal.advance_cycles(100);
                    let rep = rt.step_current_hart(&hal, &mut wifi, &mut sb).expect("valid hart");
                    assert!(rep.role == HartRole::from_hart_id(hart).unwrap());
                    trace.push((round, rep.hart_id, rep.work_units, rep.heartbeat));
                }
            }

            // PLIC: valid, spurious 0, and out-of-range
            hal.write32(regs::PLIC_CLAIM_REG, 37);
            assert!(rt.dispatch_plic_irq(&hal, 5, regs::MCAUSE_MACHINE_EXT_IRQ) == PlicDispatchOutcome::Handled { hart_id: 5, irq_id: 37 });
            assert_eq!(rt.irq_count(5), 1);

            hal.write32(regs::PLIC_CLAIM_REG, 0);
            assert!(rt.dispatch_plic_irq(&hal, 5, regs::MCAUSE_MACHINE_EXT_IRQ) == PlicDispatchOutcome::SpuriousZero);

            hal.write32(regs::PLIC_CLAIM_REG, 250);
            assert!(rt.dispatch_plic_irq(&hal, 5, regs::MCAUSE_MACHINE_EXT_IRQ) == PlicDispatchOutcome::OutOfRange(250));

            let rx_snap = rt.tlm.lane_snapshot(LANE_RX_ENET).unwrap();
            assert_eq!(rx_snap.total_pkts, 4);
            assert_eq!(rx_snap.total_bytes, 2048);
            assert_eq!(rt.tlm.lane_snapshot(LANE_TUNNEL_H5).unwrap().total_pkts, 0);
            trace
        };

        let run_a = run_once();
        let run_b = run_once();
        assert_eq!(run_a, run_b, "8-hart schedule must be bit-for-bit deterministic");
    }

    fn write_valid_opa2_slot(hal: &SimBusHal, slot_id: u8, code: &[u32], generation: u32) {
        let base = regs::OP_SLOT_BASE + (slot_id as u32) * regs::OP_SLOT_SIZE;
        let mut off = 0u32;
        while off < regs::OP_SLOT_SIZE {
            hal.write32(base + off, 0);
            off += 4;
        }
        let code_size = (code.len() * 4) as u32;
        hal.write32(base + 0x00, OP_SLOT_MAGIC);
        hal.write32(base + 0x04, 1 | (0x03 << 8) | (128 << 16));
        hal.write32(base + 0x08, 2 | (12 << 16));
        hal.write32(base + 0x0C, 7);
        hal.write32(base + 0x10, generation);
        hal.write32(base + 0x18, 0x0100);
        hal.write32(base + 0x1C, code_size);
        hal.write32(base + 0x20, 0x7000);
        hal.write32(base + 0x24, 0);
        hal.write32(base + 0x28, 0x0100);
        hal.write32(base + 0x2C, 8000);
        hal.write32(base + 0x30, 64);
        hal.write32(base + 0x34, 0x0001_0001);

        let cert = base + 0x80;
        hal.write32(cert + 0x00, OP_VERIFY_MAGIC);
        hal.write32(cert + 0x04, 0x0001_0001);
        hal.write32(cert + 0x08, code.len() as u32);
        hal.write32(cert + 0x0C, 0);
        hal.write32(cert + 0x10, 64);
        hal.write32(cert + 0x14, 64);
        hal.write32(cert + 0x18, 8000);
        hal.write32(cert + 0x1C, code_size);

        for (i, &w) in code.iter().enumerate() {
            hal.write32(base + 0x0100 + (i as u32) * 4, w);
        }

        let mut crc = 0u32;
        let mut p = 0u32;
        while p < 0x7C {
            crc = OperatorGovernance::crc32_word(crc, hal.read32(base + p));
            p += 4;
        }
        p = 0x80;
        while p < regs::OP_SLOT_SIZE {
            crc = OperatorGovernance::crc32_word(crc, hal.read32(base + p));
            p += 4;
        }
        hal.write32(base + 0x7C, crc);
    }

    #[test]
    fn test_opa2_slot_load_tamper_and_unload() {
        let hal = SimBusHal::new(6, 100);
        let mut gov = OperatorGovernance::new(3);
        gov.init(&hal, &hal);
        let code = [0x0000_8067u32];
        write_valid_opa2_slot(&hal, 0, &code, 42);
        let Ok(meta) = gov.load_and_verify_opa2_slot(&hal, &hal, 0, regs::OP_SLOT_BASE) else {
            panic!("valid OPA2");
        };
        assert_eq!(meta.generation, 42);
        assert_eq!(meta.program_id, 7);
        assert_eq!(gov.loaded_mask(), 0x1);

        hal.write32(regs::OP_SLOT_BASE + 0x0100, 0x0000_0013);
        assert!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 0, regs::OP_SLOT_BASE)
                == Err(OperatorFault::ChecksumMismatch)
        );

        write_valid_opa2_slot(&hal, 1, &code, 9);
        let s1 = regs::OP_SLOT_BASE + regs::OP_SLOT_SIZE;
        hal.write32(s1 + 0x80, 0xDEAD_BEEF);
        assert!(
            gov.load_and_verify_opa2_slot(&hal, &hal, 1, s1) == Err(OperatorFault::BadVerifyMagic)
        );

        gov.unload_slot(0);
        assert_eq!(gov.loaded_mask(), 0);
    }

    #[test]
    fn test_wave5_clanker_v1_abi_migration_readiness() {
        use core::mem::{offset_of, size_of};
        use npu_abi_spec::w3::{
            FtHdr, TlmCtl, TlmLane, TlmRec, W3Sh, FT_CMD_MAGIC as SPEC_FT_CMD_MAGIC,
            FT_MAGIC as SPEC_FT_MAGIC, TLM_CTL_MAGIC, W3_SIZE,
        };
        use npu_tunnel_acl::tunnel::TUN_MIB_VERSION;

        // 1. Verify ClankerNPU v1 ABI spec invariants (FastTable / TLM Layout 1 / W3Sh)
        assert_eq!(SPEC_FT_MAGIC, 0x4654_3100);
        assert_eq!(SPEC_FT_CMD_MAGIC, 0x4654_4331);
        assert_eq!(TLM_CTL_MAGIC, 0x4E54_454C);
        assert_eq!(size_of::<TlmRec>(), 16);
        assert_eq!(size_of::<W3Sh>(), W3_SIZE);
        assert_eq!(offset_of!(FtHdr, magic), 0);
        assert_eq!(offset_of!(TlmCtl, magic), 0);
        assert_eq!(offset_of!(TlmCtl, layout), 4);
        assert!(size_of::<TlmCtl>() <= 0x1000);
        assert!(size_of::<TlmLane>() <= 0x200);

        // 2. Verify ClankerNPU v1 Tunnel MIB command/ACK state machine on Hart 5 & Hart 7
        let hal = SimBusHal::new(5, 950);
        let mut tun5 = TunnelEngine::new(50);
        let mut tun7 = TunnelEngine::new(50);
        let supported = 0x0Fu32;
        let req_feats = 0x05u32;

        // Non-5/7 hart rejected
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24) | (1u32 << 16) | (TUN_MIB_VERSION << 12) | req_feats,
        );
        assert!(!tun5.poll_mib_cmd_clanker_v1(&hal, 3, supported));

        // Hart 5 & Hart 7 accept valid ClankerNPU v1 command and publish structured ACK
        assert!(tun5.poll_mib_cmd_clanker_v1(&hal, 5, supported));
        assert!(tun7.poll_mib_cmd_clanker_v1(&hal, 7, supported));
        let ack5 = hal.read32(regs::NPU_MIB_TUN_ACK5);
        let ack7 = hal.read32(regs::NPU_MIB_TUN_ACK7);
        assert_eq!(ack5 >> 24, 0xAC);
        assert_eq!((ack5 >> 16) & 0xFF, 1);
        assert_eq!(ack5 & 0xFF, req_feats);
        assert_eq!(ack7, ack5);
    }

    #[test]
    fn test_wave5_strict_fasttab_clanker_v1_header_magic() {
        let hal = SimBusHal::new(5, 950);
        let mut ft = Box::new(FastTable::new());
        ft.init(&hal, &hal);
        assert_eq!(
            hal.read32(regs::FASTTAB_BASE),
            npu_abi_spec::w3::FT_MAGIC,
            "Post-Agent2 merge: FASTTAB_BASE header magic must match ClankerNPU FT_MAGIC (0x46543100)"
        );
    }

    #[test]
    fn test_wave5_strict_tlm_layout1_runtime() {
        let hal = SimBusHal::new(6, 950);
        let mut tlm = TlmRing::new();
        tlm.init(&hal, &hal);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE), npu_abi_spec::w3::TLM_CTL_MAGIC);
        assert_eq!(hal.read32(regs::TLM_CTL_BASE + 4), 1, "ClankerNPU TLM Layout 1 must set layout == 1");
    }

    #[test]
    fn test_wave6_sim_hw_mutex_contention_and_port_alias() {
        use npu_hal_iface::{HwMutexGuard, HwMutexOps};

        let hal = SimBusHal::new(1, 950);
        // OOB mutex ID (>= 32) rejected
        assert!(hal.try_lock(32).is_none());
        assert!(!hal.any_mutex_held());

        // Hart 1 acquires mutex 5 (port = 1 % 4 = 1)
        let g = hal.try_lock(5).expect("Hart 1 must acquire free mutex 5");
        assert_eq!(g.mutex_id(), 5);
        assert!(hal.any_mutex_held());

        // Same hart re-entry is blocked (non-reentrant HW mutex) without port-alias collision
        assert!(hal.try_lock(5).is_none());
        assert_eq!(hal.mutex_port_collisions(), 0);

        // Hart 2 (port 2 != 1) sees contention without port-alias collision
        hal.set_hart(2);
        assert!(hal.try_lock(5).is_none());
        assert_eq!(hal.mutex_port_collisions(), 0);

        // Hart 5 (port 5 % 4 == 1 == Hart 1's port!) triggers HW port-alias collision detection
        hal.set_hart(5);
        assert!(hal.try_lock(5).is_none());
        assert_eq!(hal.mutex_port_collisions(), 1);

        // Dropping guard releases mutex 5 cleanly so Hart 5 can acquire it
        drop(g);
        assert!(!hal.any_mutex_held());
        let g2 = hal.try_lock(5).expect("Hart 5 must acquire mutex 5 after release");
        assert_eq!(g2.mutex_id(), 5);
        drop(g2);
        assert!(!hal.any_mutex_held());
    }
}
