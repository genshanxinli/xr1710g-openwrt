#![no_std]
#![forbid(unsafe_code)]

//! AN7581 8-Hart Deterministic Static Main Loop & PLIC Interrupt Dispatcher.
//!
//! Exact Hart mapping (aligned with `ClankerNPU/npu_main.c` and Master Blueprint §3):
//! - Hart 0: Supervisor / W3 50ms self-heal + Q8 aggregation + Bridge/TDMA/HostAdaptor control
//! - Hart 1: ERXD (Neon 4 placeholder trait hook)
//! - Hart 2: ETXF (Neon 4 placeholder trait hook)
//! - Hart 3: EC3L (Neon 4 placeholder trait hook)
//! - Hart 4: ERFL (Neon 4 placeholder trait hook)
//! - Hart 5: Tunnel Offload + FastTable 16 KiB SipHash ACL + TLM producer sampling
//! - Hart 6: Governance Core (Operator scheduler, BYPASS circuit breaker, TLM ring, DP_Arena)
//! - Hart 7: Tunnel Offload + TR-471 / RFC2544 test engine (`core7_main()` -> `npu_tr471_poll()`)
//!
//! Strictly `#![no_std]`, `#![forbid(unsafe_code)]`, 0 external dependencies, 0 runtime AI.

use npu_hal_iface::{regs, CacheOps, CycleCounter, HartInfo, HwMutexOps, MmioOps};
use npu_ppe_bridge::bridge::Bridge8Ch;
use npu_ppe_bridge::hostadpt::HostAdaptor;
use npu_ppe_bridge::tdma::TdmaScheduler;
use npu_supervisor::dp_arena::DpArena;
use npu_supervisor::emlsr::EmlsrMonitor;
use npu_supervisor::operator::{OperatorFault, OperatorGovernance, OperatorSandboxHook};
use npu_supervisor::tlm::{
    TlmRing, LANE_RX_ENET, LANE_TR471, LANE_TUNNEL_H5, LANE_TUNNEL_H7, LANE_W3_SELFHEAL,
};
use npu_supervisor::w3::{
    W3Supervisor, T6_TRIGGER_OPERATOR_FAULT, W3_EVT_HART,
};
use npu_tunnel_acl::fasttab::FastTable;
use npu_tunnel_acl::tr471::Tr471Engine;
use npu_tunnel_acl::tunnel::{TunnelEngine, TUN_CLANKER_FEAT_ALL};

#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum HartRole {
    SupervisorW3 = 0,
    Erxd = 1,
    Etxf = 2,
    Ec3l = 3,
    Erfl = 4,
    TunnelAcl = 5,
    GovernanceTlmBypass = 6,
    TunnelTr471 = 7,
}

impl HartRole {
    #[inline]
    pub const fn from_hart_id(hart_id: u8) -> Option<Self> {
        match hart_id {
            0 => Some(Self::SupervisorW3),
            1 => Some(Self::Erxd),
            2 => Some(Self::Etxf),
            3 => Some(Self::Ec3l),
            4 => Some(Self::Erfl),
            5 => Some(Self::TunnelAcl),
            6 => Some(Self::GovernanceTlmBypass),
            7 => Some(Self::TunnelTr471),
            _ => None,
        }
    }
}

/// Placeholder trait hooks for Neon 4 (`npu-eagle-wifi` / `npu-qos-aqm`) Hart 1–4 loops.
/// Returns the number of work items/bytes processed on this tick (used for deterministic telemetry).
pub trait Neon4WifiHooks {
    fn poll_hart1_erxd<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32;
    fn poll_hart2_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32;
    fn poll_hart3_ec3l<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32;
    fn poll_hart4_erfl<H: MmioOps + CacheOps + CycleCounter>(&mut self, hal: &H) -> u32;
    #[inline]
    fn poll_hart5_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 {
        0
    }
}

/// Default no-op Neon 4 hooks when running Stage N2/N3 standalone before Neon 4 merge.
pub struct NullNeon4Hooks;

impl Neon4WifiHooks for NullNeon4Hooks {
    #[inline]
    fn poll_hart1_erxd<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 0 }
    #[inline]
    fn poll_hart2_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 0 }
    #[inline]
    fn poll_hart3_ec3l<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 0 }
    #[inline]
    fn poll_hart4_erfl<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 0 }
    #[inline]
    fn poll_hart5_etxf<H: MmioOps + CacheOps + CycleCounter>(&mut self, _hal: &H) -> u32 { 0 }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct Hart7TickResult {
    pub tun5_acked: bool,
    pub ft_processed: bool,
    pub frag5_reclaimed: u32,
    pub tun7_acked: bool,
    pub tr471_tx: u32,
    pub frag7_reclaimed: u32,
}

impl Hart7TickResult {
    #[inline(always)]
    pub const fn had_event(&self) -> bool {
        self.tun5_acked
            || self.ft_processed
            || self.frag5_reclaimed != 0
            || self.tun7_acked
            || self.tr471_tx != 0
            || self.frag7_reclaimed != 0
    }
}

/// Shared consolidated Hart 7 control-plane tick body reused verbatim by both
/// `npu-firmware::run_hart7_tr471` and `n23-sim-tests::chaos_wave9_h7`.
///
/// Trait bounds intentionally omit `HwMutexOps` so Hart 7 (`7 % 4 == 3`) is statically
/// prevented from acquiring any hardware mutex.
#[inline(always)]
pub fn poll_hart7_consolidated_tick<H: MmioOps + CacheOps + CycleCounter + HartInfo>(
    tunnel_h5: &mut TunnelEngine,
    fasttab: &mut FastTable,
    tunnel_h7: &mut TunnelEngine,
    tr471: &mut Tr471Engine,
    hal: &H,
) -> Hart7TickResult {
    let now_cyc = hal.mcycle();
    let tun5_acked = tunnel_h5.poll_mib_cmd_clanker_v1(hal, 5, TUN_CLANKER_FEAT_ALL);
    let ft_processed = fasttab.poll_mib(hal, hal).is_some();
    let frag5_reclaimed = tunnel_h5.frag.sweep_timeouts(now_cyc);
    let tun7_acked = tunnel_h7.poll_mib_cmd_clanker_v1(hal, 7, TUN_CLANKER_FEAT_ALL);
    let tr471_tx = tr471.poll_bridge_egress(hal);
    let frag7_reclaimed = tunnel_h7.frag.sweep_timeouts(now_cyc);
    Hart7TickResult {
        tun5_acked,
        ft_processed,
        frag5_reclaimed,
        tun7_acked,
        tr471_tx,
        frag7_reclaimed,
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum PlicDispatchOutcome {
    NotExternalIrq,
    SpuriousZero,
    OutOfRange(u32),
    Handled { hart_id: u8, irq_id: u32 },
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct HartStepReport {
    pub hart_id: u8,
    pub role: HartRole,
    pub work_units: u32,
    pub heartbeat: u32,
}

pub struct NpuRuntime {
    pub w3: W3Supervisor,
    pub emlsr: EmlsrMonitor,
    pub bridge: Bridge8Ch,
    pub tdma: TdmaScheduler,
    pub hostadpt: HostAdaptor,
    pub tunnel_h5: TunnelEngine,
    pub fasttab: FastTable,
    pub tlm: TlmRing,
    pub operator: OperatorGovernance,
    pub dp_arena: DpArena,
    pub tunnel_h7: TunnelEngine,
    pub tr471: Tr471Engine,
    heartbeats: [u32; regs::MAX_CORE_NUM as usize],
    safe_points: [bool; regs::MAX_CORE_NUM as usize],
    irq_counts: [u32; regs::MAX_CORE_NUM as usize],
    total_ticks: u64,
}

impl NpuRuntime {
    pub const fn new(
        abi_v2_q8_coalesce: bool,
        dp_arena_v2_enabled: bool,
        tdma_ring0_base: u32,
        tdma_ring1_base: u32,
        frag_timeout_ticks: u32,
        operator_fault_threshold: u32,
    ) -> Self {
        Self {
            w3: W3Supervisor::new(abi_v2_q8_coalesce),
            emlsr: EmlsrMonitor::new(),
            bridge: Bridge8Ch::new(),
            tdma: TdmaScheduler::new(tdma_ring0_base, tdma_ring1_base),
            hostadpt: HostAdaptor::new(),
            tunnel_h5: TunnelEngine::new(frag_timeout_ticks),
            fasttab: FastTable::new(),
            tlm: TlmRing::new(),
            operator: OperatorGovernance::new(operator_fault_threshold),
            dp_arena: DpArena::new(dp_arena_v2_enabled),
            tunnel_h7: TunnelEngine::new(frag_timeout_ticks),
            tr471: Tr471Engine::new(),
            heartbeats: [0; regs::MAX_CORE_NUM as usize],
            safe_points: [false; regs::MAX_CORE_NUM as usize],
            irq_counts: [0; regs::MAX_CORE_NUM as usize],
            total_ticks: 0,
        }
    }

    /// Initializes shared control-plane subsystems (Hart 0 + Hart 5 + Hart 6).
    /// Note: `tr471.init_page(hal)` is strictly invoked when `hal.hart_id() == 7`.
    pub fn init_control_plane<H: MmioOps + CacheOps + CycleCounter + HartInfo + HwMutexOps>(
        &mut self,
        hal: &H,
        bridge_pkt_buf: u32,
    ) {
        self.w3.init(hal);
        self.emlsr.init(hal);
        let _ = self.bridge.init_core0(hal, bridge_pkt_buf);
        self.tdma.init_all(hal);
        let _ = self.hostadpt.try_init(hal);
        self.tunnel_h5.publish_cap(hal);
        self.fasttab.init(hal, hal);
        self.tlm.init(hal, hal);
        self.operator.init(hal, hal);
        let _ = self.w3.sync_mib30_v2(hal);
        let _ = self.dp_arena.poll_mib30(hal);
    }

    /// Initializes Hart 7 strictly-owned TR-471 control page (`0x841A4000..0x841A5000`).
    pub fn init_hart7_tr471<H: MmioOps + CacheOps + HartInfo>(&mut self, hal: &H) -> bool {
        self.tr471.init_page(hal)
    }

    /// Deterministic PLIC claim/dispatch/complete handler (`0x0C200004`).
    pub fn dispatch_plic_irq<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        hart_id: u8,
        mcause: u32,
    ) -> PlicDispatchOutcome {
        if mcause != regs::MCAUSE_MACHINE_EXT_IRQ {
            return PlicDispatchOutcome::NotExternalIrq;
        }
        let irq_id = hal.read32(regs::PLIC_CLAIM_REG);
        if irq_id == 0 {
            return PlicDispatchOutcome::SpuriousZero;
        }
        if irq_id >= regs::PLIC_MAX_SOURCE {
            // Complete out-of-range claim to prevent PLIC interrupt storm.
            hal.write32(regs::PLIC_CLAIM_REG, irq_id);
            hal.fence_rw();
            return PlicDispatchOutcome::OutOfRange(irq_id);
        }
        if let Some(cnt) = self.irq_counts.get_mut(hart_id as usize) {
            *cnt = cnt.wrapping_add(1);
        }
        hal.write32(regs::PLIC_CLAIM_REG, irq_id);
        hal.fence_rw();
        PlicDispatchOutcome::Handled { hart_id, irq_id }
    }

    #[inline]
    pub fn set_hart_safe_point(&mut self, hart_id: u8, safe: bool) {
        if let Some(sp) = self.safe_points.get_mut(hart_id as usize) {
            *sp = safe;
        }
    }

    /// Executes exactly one deterministic main-loop iteration for `hal.hart_id()`.
    pub fn step_current_hart<
        H: MmioOps + CacheOps + CycleCounter + HartInfo + HwMutexOps,
        W: Neon4WifiHooks,
        S: OperatorSandboxHook,
    >(
        &mut self,
        hal: &H,
        wifi: &mut W,
        sandbox: &mut S,
    ) -> Option<HartStepReport> {
        let hart_id = hal.hart_id();
        let role = HartRole::from_hart_id(hart_id)?;

        let beat = match self.heartbeats.get_mut(hart_id as usize) {
            Some(b) => {
                *b = b.wrapping_add(1);
                *b
            }
            None => return None,
        };
        // Entering active dispatch: hart is not at an idle safe-point until work completes.
        self.set_hart_safe_point(hart_id, false);
        self.w3.record_hart_beat(hart_id, beat, false);

        let work_units = match role {
            HartRole::SupervisorW3 => {
                let _ = self.w3.sync_mib30_v2(hal);
                let tlm_summary = TlmRing::read_summary_from_uncached_ctl(hal).as_tuple();
                let ticked = self.w3.hart0_poll_with_tlm(
                    hal,
                    &self.heartbeats,
                    &self.safe_points,
                    tlm_summary,
                );
                let _ = self.dp_arena.poll_mib30(hal);
                if ticked {
                    let _ = self.emlsr.scan_tick(hal, &mut self.w3);
                    let _ = self.tlm.tlm_sample(hal, hal, hal, LANE_W3_SELFHEAL, 1);
                    1
                } else {
                    0
                }
            }
            HartRole::Erxd => {
                let bytes = wifi.poll_hart1_erxd(hal);
                if bytes > 0 {
                    let _ = self.tlm.tlm_sample(hal, hal, hal, LANE_RX_ENET, bytes);
                }
                bytes
            }
            HartRole::Etxf => wifi.poll_hart2_etxf(hal),
            HartRole::Ec3l => wifi.poll_hart3_ec3l(hal),
            HartRole::Erfl => wifi.poll_hart4_erfl(hal),
            HartRole::TunnelAcl => {
                let mut work = 0u32;
                if self.tunnel_h5.poll_mib_cmd_clanker_v1(hal, 5, TUN_CLANKER_FEAT_ALL) {
                    work = work.saturating_add(1);
                    let _ = self.tlm.tlm_sample(hal, hal, hal, LANE_TUNNEL_H5, 64);
                }
                if self.fasttab.poll_mib(hal, hal).is_some() {
                    work = work.saturating_add(1);
                }
                let swept = self.tunnel_h5.frag.sweep_timeouts(hal.mcycle());
                work.saturating_add(swept)
            }
            HartRole::GovernanceTlmBypass => {
                let _ = self.dp_arena.poll_mib30(hal);
                match self.operator.poll_tick(hal, hal, hal, &mut self.tlm, sandbox) {
                    Ok(Some((_slot, cycles))) => cycles.max(1),
                    Ok(None) => 0,
                    Err(fault) => {
                        if matches!(
                            fault,
                            OperatorFault::CanaryCorrupted
                                | OperatorFault::FaultInjected
                                | OperatorFault::SandboxTrapped
                        ) {
                            let _ = self.w3.enqueue_urgent_event(hal, W3_EVT_HART, 6, 0x01);
                            self.w3.capture_blackbox(
                                hal,
                                T6_TRIGGER_OPERATOR_FAULT,
                                self.tlm.summary_totals(),
                            );
                        }
                        0
                    }
                }
            }
            HartRole::TunnelTr471 => {
                let mut work = 0u32;
                if self.tunnel_h7.poll_mib_cmd_clanker_v1(hal, 7, TUN_CLANKER_FEAT_ALL) {
                    work = work.saturating_add(1);
                    let _ = self.tlm.tlm_sample(hal, hal, hal, LANE_TUNNEL_H7, 64);
                }
                let tr_tx = self.tr471.poll_bridge_egress(hal);
                if tr_tx > 0 {
                    work = work.saturating_add(tr_tx);
                    let _ = self.tlm.tlm_sample(hal, hal, hal, LANE_TR471, tr_tx);
                }
                let swept = self.tunnel_h7.frag.sweep_timeouts(hal.mcycle());
                work.saturating_add(swept)
            }
        };

        // Returned cleanly to loop boundary: mark hart at safe-point (unless Hart6 is in bypass fault).
        let at_safe_point = !(hart_id == 6 && self.operator.is_bypass());
        self.set_hart_safe_point(hart_id, at_safe_point);
        self.w3.record_hart_beat(hart_id, beat, at_safe_point);

        self.total_ticks = self.total_ticks.wrapping_add(1);
        Some(HartStepReport {
            hart_id,
            role,
            work_units,
            heartbeat: beat,
        })
    }

    #[inline]
    pub fn heartbeat(&self, hart_id: u8) -> u32 {
        match self.heartbeats.get(hart_id as usize) {
            Some(&b) => b,
            None => 0,
        }
    }

    #[inline]
    pub fn irq_count(&self, hart_id: u8) -> u32 {
        match self.irq_counts.get(hart_id as usize) {
            Some(&c) => c,
            None => 0,
        }
    }

    #[inline]
    pub const fn total_ticks(&self) -> u64 {
        self.total_ticks
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use core::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use npu_hal_iface::{regs, CacheOps, CycleCounter, HartInfo, HwMutexGuard, HwMutexOps, MmioOps};
    use npu_supervisor::dp_arena::{
        MIB30_FLAG_DP_ARENA_EN, MIB30_FLAG_Q8_COALESCE_EN, MIB30_V2_MAGIC,
    };
    use npu_supervisor::operator::{NullSandboxHook, MIB14_FAULT_HART6_BYPASS};
    use npu_supervisor::w3::T6_TRIGGER_OPERATOR_FAULT;
    use npu_tunnel_acl::tunnel::{
        TUN_CLANKER_FEAT_CH3_FRAG, TUN_CLANKER_FEAT_EXT_EN, TUN_CLANKER_OP_APPLY,
        TUN_CLANKER_OP_FLUSH, TUN_MIB_ACK_MAGIC, TUN_MIB_CMD_MAGIC, TUN_MIB_VERSION,
    };

    use crate::{NpuRuntime, NullNeon4Hooks};

    struct SimHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        hart: Cell<u8>,
        cycles: Cell<u32>,
    }
    impl SimHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                hart: Cell::new(0),
                cycles: Cell::new(0),
            }
        }
    }
    impl MmioOps for SimHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.mem.borrow_mut().insert(addr, val);
        }
    }
    impl CacheOps for SimHal {
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        fn dcache_inv_range(&self, _addr: u32, _len: u32) {}
        fn fence_rw(&self) {}
    }
    impl CycleCounter for SimHal {
        fn mcycle(&self) -> u32 {
            self.cycles.get()
        }
        fn cpu_clock_mhz(&self) -> u32 {
            1
        }
    }
    impl HartInfo for SimHal {
        fn hart_id(&self) -> u8 {
            self.hart.get()
        }
    }
    struct SimMutexGuard(u8);
    impl HwMutexGuard for SimMutexGuard {
        fn mutex_id(&self) -> u8 {
            self.0
        }
    }
    impl HwMutexOps for SimHal {
        type Guard<'a> = SimMutexGuard;
        fn try_lock(&self, mutex_id: u8) -> Option<Self::Guard<'_>> {
            Some(SimMutexGuard(mutex_id))
        }
    }

    #[test]
    fn test_runtime_hart0_v2_sync_and_hart6_urgent_bypass_blackbox() {
        let hal = SimHal::new();
        let mib30_v2 = (MIB30_V2_MAGIC << 16)
            | MIB30_FLAG_DP_ARENA_EN
            | MIB30_FLAG_Q8_COALESCE_EN;
        hal.write32(regs::NPU_MIB_V2_EXT, mib30_v2);
        hal.write32(regs::npu_csr_pc(6), 0x8400_6660);

        let mut rt = NpuRuntime::new(false, false, 0x8404_0000, 0x8404_1000, 100, 2);
        rt.init_control_plane(&hal, 0x8404_2000);
        assert!(rt.w3.abi_v2_q8_coalesce);
        assert!(rt.dp_arena.v2_enabled);

        // Inject Hart 6 BYPASS fault and step Hart 6 -> urgent Q8 bypass + T6 Blackbox capture.
        hal.write32(regs::NPU_MIB_FAULT_INJECT, MIB14_FAULT_HART6_BYPASS);
        hal.hart.set(6);
        let mut wifi = NullNeon4Hooks;
        let mut sb = NullSandboxHook;
        let _ = rt.step_current_hart(&hal, &mut wifi, &mut sb);

        assert!(rt.operator.is_bypass());
        assert_eq!(rt.w3.q8_urgent_flushes, 1);
        assert_eq!(rt.w3.q8_posts, 1);
        assert!(rt.w3.blackbox.valid);
        assert_eq!(rt.w3.blackbox.trigger_reason, T6_TRIGGER_OPERATOR_FAULT);
        assert_eq!(rt.w3.blackbox.harts[6].live_pc, 0x8400_6660);
    }

    #[test]
    fn test_runtime_hart5_and_hart7_use_clanker_v1_tunnel_protocol() {
        let hal = SimHal::new();
        let mut rt = NpuRuntime::new(false, false, 0x8404_0000, 0x8404_1000, 100, 2);
        rt.init_control_plane(&hal, 0x8404_2000);
        let mut wifi = NullNeon4Hooks;
        let mut sb = NullSandboxHook;

        // ClankerNPU v1 APPLY command: magic=0xA5, gen=1, ver=1, op=0 (APPLY), req=EXT_EN|CH3_FRAG
        let req = TUN_CLANKER_FEAT_EXT_EN | TUN_CLANKER_FEAT_CH3_FRAG;
        let cmd_apply = (TUN_MIB_CMD_MAGIC << 24)
            | (1u32 << 16)
            | (TUN_MIB_VERSION << 12)
            | (TUN_CLANKER_OP_APPLY << 8)
            | req;
        hal.write32(regs::NPU_MIB_TUN_CMD, cmd_apply);

        hal.hart.set(5);
        let rep5 = rt.step_current_hart(&hal, &mut wifi, &mut sb).unwrap();
        assert_eq!(rep5.work_units, 1);
        let ack5 = hal.read32(regs::NPU_MIB_TUN_ACK5);
        assert_eq!(ack5 >> 24, TUN_MIB_ACK_MAGIC);
        assert_eq!((ack5 >> 16) & 0xFF, 1);
        assert_eq!((ack5 >> 12) & 0x0F, 1); // state = ON
        assert_eq!((ack5 >> 8) & 0x0F, 0);  // err = OK
        assert_eq!(ack5 & 0xFF, req);

        hal.hart.set(7);
        let rep7 = rt.step_current_hart(&hal, &mut wifi, &mut sb).unwrap();
        assert_eq!(rep7.work_units, 1);
        let ack7 = hal.read32(regs::NPU_MIB_TUN_ACK7);
        assert_eq!(ack7, ack5);

        // ClankerNPU v1 FLUSH preserves features (unlike legacy v0 which zeroed features).
        let cmd_flush = (TUN_MIB_CMD_MAGIC << 24)
            | (2u32 << 16)
            | (TUN_MIB_VERSION << 12)
            | (TUN_CLANKER_OP_FLUSH << 8);
        hal.write32(regs::NPU_MIB_TUN_CMD, cmd_flush);
        hal.hart.set(5);
        let _ = rt.step_current_hart(&hal, &mut wifi, &mut sb).unwrap();
        let ack5_flush = hal.read32(regs::NPU_MIB_TUN_ACK5);
        assert_eq!((ack5_flush >> 16) & 0xFF, 2);
        assert_eq!((ack5_flush >> 12) & 0x0F, 1); // still ON
        assert_eq!((ack5_flush >> 8) & 0x0F, 0);
        assert_eq!(ack5_flush & 0xFF, req);

        // Invalid op=3 returns state=2 (err), err=1 (badop) under ClankerNPU v1.
        let cmd_badop = (TUN_MIB_CMD_MAGIC << 24)
            | (3u32 << 16)
            | (TUN_MIB_VERSION << 12)
            | (3u32 << 8);
        hal.write32(regs::NPU_MIB_TUN_CMD, cmd_badop);
        hal.hart.set(7);
        let _ = rt.step_current_hart(&hal, &mut wifi, &mut sb).unwrap();
        let ack7_bad = hal.read32(regs::NPU_MIB_TUN_ACK7);
        assert_eq!((ack7_bad >> 12) & 0x0F, 2); // state = ERR
        assert_eq!((ack7_bad >> 8) & 0x0F, 1);  // err = BADOP
    }

    #[test]
    fn test_runtime_hart7_tr471_uses_bridge_egress_and_healthy_harts_never_suspect() {
        use npu_supervisor::w3::W3HartState;
        use npu_tunnel_acl::tr471::{Tr471Cmd, Tr471Config, Tr471Err, Tr471State};

        let hal = SimHal::new();
        let mut rt = NpuRuntime::new(false, false, 0x8404_0000, 0x8404_1000, 100, 2);
        rt.init_control_plane(&hal, 0x8404_2000);
        hal.hart.set(7);
        assert!(rt.init_hart7_tr471(&hal));

        // Arm a TR-471 RFC2544 test on Hart 7 with zero Bridge credit -> poll_bridge_egress must NOT transmit!
        let mut cfg = Tr471Config::DEFAULT_RFC2544;
        cfg.channel = 0;
        cfg.count = 8;
        cfg.burst = 2;
        cfg.rate_pps = 1_000_000;
        let err = rt.tr471.handle_command(&hal, 1, Tr471Cmd::Start, Some(cfg));
        assert_eq!(err, Tr471Err::None);
        assert_eq!(rt.tr471.state, Tr471State::Running);

        let mut wifi = NullNeon4Hooks;
        let mut sb = NullSandboxHook;
        hal.cycles.set(100_000);
        hal.hart.set(7);
        let rep_no_credit = rt.step_current_hart(&hal, &mut wifi, &mut sb).unwrap();
        assert_eq!(rep_no_credit.work_units, 0, "zero bridge credit must block TR-471 TX");
        assert_eq!(rt.tr471.results.tx_submitted, 0);
        assert!(rt.tr471.results.tx_backpressure > 0);
        assert_eq!(hal.read32(regs::BRIDGE_CH_EGRESS_BASE), 0);

        // Grant Bridge Ch0 credit -> poll_bridge_egress must transmit and write BRIDGE_CH_EGRESS_BASE!
        hal.write32(regs::BRIDGE_CH_CREDIT_BASE, 0x0000_0400);
        hal.cycles.set(200_000);
        hal.hart.set(7);
        let rep_with_credit = rt.step_current_hart(&hal, &mut wifi, &mut sb).unwrap();
        assert!(rep_with_credit.work_units > 0, "bridge credit must enable TR-471 egress TX");
        assert!(rt.tr471.results.tx_submitted > 0);
        assert_ne!(hal.read32(regs::BRIDGE_CH_EGRESS_BASE), 0);

        // Healthy Harts 1..7 stepping before 50ms Hart 0 tick must stay Alive (miss == 0, never Suspect).
        let mut cyc = 1_000_000u32;
        for _tick in 1..=3u32 {
            for h in 1..=7u8 {
                hal.hart.set(h);
                let _ = rt.step_current_hart(&hal, &mut wifi, &mut sb);
            }
            cyc = cyc.wrapping_add(50 * 800 * 1000);
            hal.cycles.set(cyc);
            hal.hart.set(0);
            let _ = rt.step_current_hart(&hal, &mut wifi, &mut sb);
            for h in 1..=7usize {
                assert_eq!(rt.w3.harts[h].state, W3HartState::Alive);
                assert_eq!(rt.w3.harts[h].miss, 0);
            }
            assert_eq!(rt.w3.stall_mask, 0);
        }
    }
}
