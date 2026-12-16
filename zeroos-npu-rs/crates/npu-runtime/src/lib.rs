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

use npu_hal_iface::{regs, CacheOps, CycleCounter, HartInfo, MmioOps};
use npu_ppe_bridge::bridge::Bridge8Ch;
use npu_ppe_bridge::hostadpt::HostAdaptor;
use npu_ppe_bridge::tdma::TdmaScheduler;
use npu_supervisor::dp_arena::DpArena;
use npu_supervisor::operator::{OperatorGovernance, OperatorSandboxHook};
use npu_supervisor::tlm::{
    TlmRing, LANE_RX_ENET, LANE_TR471, LANE_TUNNEL_H5, LANE_TUNNEL_H7, LANE_W3_SELFHEAL,
};
use npu_supervisor::w3::W3Supervisor;
use npu_tunnel_acl::fasttab::FastTable;
use npu_tunnel_acl::tr471::Tr471Engine;
use npu_tunnel_acl::tunnel::TunnelEngine;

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
    pub fn init_control_plane<H: MmioOps + CacheOps + CycleCounter + HartInfo>(
        &mut self,
        hal: &H,
        bridge_pkt_buf: u32,
    ) {
        self.w3.init(hal);
        let _ = self.bridge.init_core0(hal, bridge_pkt_buf);
        self.tdma.init_all(hal);
        let _ = self.hostadpt.try_init(hal);
        self.tunnel_h5.publish_cap(hal);
        self.fasttab.init(hal, hal);
        self.tlm.init(hal, hal);
        self.operator.init(hal, hal);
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
        H: MmioOps + CacheOps + CycleCounter + HartInfo,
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
                let ticked = self.w3.hart0_poll(hal, &self.heartbeats, &self.safe_points);
                let _ = self.dp_arena.poll_mib30(hal);
                if ticked {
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
                if self.tunnel_h5.poll_mib_cmd(hal, 5) {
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
                    Err(_) => 0,
                }
            }
            HartRole::TunnelTr471 => {
                let mut work = 0u32;
                if self.tunnel_h7.poll_mib_cmd(hal, 7) {
                    work = work.saturating_add(1);
                    let _ = self.tlm.tlm_sample(hal, hal, hal, LANE_TUNNEL_H7, 64);
                }
                let tr_tx = self.tr471.poll(hal);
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
