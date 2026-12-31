//! `xr-box profile` (symlink: `xr-profile`) — pure-Rust zero-`fork` 5-step
//! atomic Profile state machine (`S3-04 §1` + `SUPER-02` / `CANON-012`),
//! `GRILL-01 A/B/C` hysteresis & thermal/fan guard evaluator, read-only
//! sysroot audit, tmpfs transaction log, idempotent reverse rollback,
//! `SIGKILL` orphan recovery, and cgroup v2 `memory.events` `epoll(EPOLLPRI)`
//! zero-polling monitor.

use std::cell::{Cell, RefCell};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use xr_sys::{monotonic_ns, FileLock, MemoryEventsWatcher, O_NOFOLLOW};

use crate::ctl::{
    check_canon042_env_excluded, is_canon042_flag, probe_dp_arena_s5_or_inactive,
    read_aot_loaded_mask, verify_s5_guard_bytes, zero_dp_arena_s2_s3, S5VerificationStatus,
    DP_ARENA_S2_S3_BYTES as CTL_S2_S3_BYTES, DP_ARENA_S2_S3_OFFSET as CTL_S2_S3_OFFSET,
    DP_ARENA_S5_OFFSET as CTL_S5_OFFSET, NPU_CLK_LOCKED_MHZ,
};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

pub const DEFAULT_RUN_DIR: &str = "/run/xr-box";
pub const LOCK_FILENAME: &str = "xr-profile.lock";
pub const TXN_FILENAME: &str = "xr-profile.txn";
pub const DRYRUN_TXN_FILENAME: &str = "xr-profile.dryrun.txn";

// S3-04 §1.3 deterministic timeout budget (ms).
pub const T_QUIESCE_MS: u64 = 3_000;
pub const T_ZERO_MS: u64 = 200;
pub const T_ASSIGN_MS: u64 = 2_000;
pub const T_VERIFY_MS: u64 = 1_000;
pub const T_ARM_MS: u64 = 500;
pub const T_TOTAL_MS: u64 = T_QUIESCE_MS + T_ZERO_MS + T_ASSIGN_MS + T_VERIFY_MS + T_ARM_MS;
pub const ROLLBACK_BACKOFF_MS: [u64; 3] = [200, 500, 1_000];
pub const T_ROLLBACK_BACKOFF_MS: u64 = 200 + 500 + 1_000;
pub const T_WORST_MS: u64 = T_TOTAL_MS + T_ROLLBACK_BACKOFF_MS;

// S3-04 §4.2 + GRILL-04 B exact slice byte budgets (SSOT with xr-cgroup2).
pub const MAINLINE_EDGE_HIGH_BYTES: u64 = 335_544_320; // 320 MiB
pub const MAINLINE_EDGE_MAX_BYTES: u64 = 402_653_184; // 384 MiB
pub const MAINLINE_PROXY_HIGH_BYTES: u64 = 134_217_728; // 128 MiB
pub const MAINLINE_PROXY_MAX_BYTES: u64 = 167_772_160; // 160 MiB
pub const MAINLINE_VPN_HIGH_BYTES: u64 = 100_663_296; // 96 MiB
pub const MAINLINE_VPN_MAX_BYTES: u64 = 134_217_728; // 128 MiB
pub const MAINLINE_DNS_HIGH_BYTES: u64 = 33_554_432; // 32 MiB
pub const MAINLINE_DNS_MAX_BYTES: u64 = 67_108_864; // 64 MiB

pub const VPN_EDGE_HIGH_BYTES: u64 = 436_207_616; // 416 MiB
pub const VPN_EDGE_MAX_BYTES: u64 = 536_870_912; // 512 MiB
pub const VPN_EDGE_PROXY_HIGH_BYTES: u64 = 134_217_728; // 128 MiB
pub const VPN_EDGE_PROXY_MAX_BYTES: u64 = 167_772_160; // 160 MiB
pub const VPN_EDGE_VPN_HIGH_BYTES: u64 = 134_217_728; // 128 MiB
pub const VPN_EDGE_VPN_MAX_BYTES: u64 = 167_772_160; // 160 MiB
pub const VPN_EDGE_DNS_HIGH_BYTES: u64 = 50_331_648; // 48 MiB
pub const VPN_EDGE_DNS_MAX_BYTES: u64 = 67_108_864; // 64 MiB

pub const EDGE_CHILD_MAX_CAP_BYTES: u64 = 167_772_160; // 160 MiB (IDEA-EDGE-17)
pub const EDGE_PARENT_MAX_CAP_BYTES: u64 = 536_870_912; // 512 MiB (GRILL-04 B)

// OOM score adjustments (F-S304-02 / GRILL-04 B / S3-15 §3.1, SSOT with xr-cgroup2).
pub const OOM_CTL_NPUD: i32 = -500;
pub const OOM_EDGE_SVC: i32 = 600;
pub const OOM_EDGE_DNS: i32 = 800;

// Parent app.slice (edge.slice) cpu.max budgets (SSOT with xr-cgroup2).
pub const MAINLINE_APP_CPU_MAX: &str = "160000 100000";
pub const ULTRA_IDLE_APP_CPU_MAX: &str = "80000 100000";

pub const DP_ARENA_S2_S3_BYTES: usize = 262_144; // 256 KiB (0x80000..0xBFFFF)
pub const DP_ARENA_S5_BYTES: usize = 131_072; // 128 KiB (0xE0000..0xFFFFF)

// W2-T16 (SUPER-02 + CANON-012) DP_Arena per-profile budgets & S5 moat.
pub const DP_ARENA_S0_ULTRA_IDLE_BYTES: u32 = 262_144; // 256 KiB (S0 only, S2/S3/S4=0, S5=0 B)
pub const DP_ARENA_MAINLINE_BYTES: u32 = 524_288; // 512 KiB (S0+S1)
pub const DP_ARENA_LAB_BENCH_BYTES: u32 = 786_432; // 768 KiB (S0+S1+S2+S3)
pub const DP_ARENA_S5_GUARD_REQUIRED_BYTES: u32 = 0;

// Thermal offset contract (W0-01 / W2-T01 airoha-fan-monitor / GIC_SPI 23):
// eff_temp = real_temp - 15,000 mC -> eff_temp > 65 C <-> real_temp > 80 C.
pub const THERMAL_DELTA_MC: i32 = 15_000;
pub const ULTRA_IDLE_ENTRY_EFF_TEMP_MC: i32 = 50_000; // real 65 C
pub const ULTRA_IDLE_RETREAT_EFF_TEMP_MC: i32 = 65_000; // real 80 C

// GRILL-01 A/B/C hysteresis, cooldown & threshold contract.
pub const ULTRA_IDLE_HYSTERESIS_MIN_SECS: u64 = 30;
pub const GRILL01_A_IDLE_SUSTAIN_SECS: u64 = 600;
pub const GRILL01_A_ENTRY_MAX_MBPS: u32 = 5;
pub const GRILL01_A_ENTRY_MAX_STA: u32 = 2;
pub const GRILL01_A_EXIT_MBPS: u32 = 25;
pub const GRILL01_A_EXIT_BURST_SECS: u64 = 3;
pub const GRILL01_A_COOLDOWN_SECS: u64 = 120;
pub const GRILL01_C_WINDOW_START_HOUR: u8 = 1; // 01:00 inclusive
pub const GRILL01_C_WINDOW_END_HOUR: u8 = 7; // 07:00 exclusive
pub const GRILL01_C_ENTRY_MAX_MBPS: u32 = 20;
pub const GRILL01_C_EXIT_MBPS: u32 = 100;
pub const GRILL01_C_EXIT_BURST_SECS: u64 = 5;
pub const GRILL01_C_COOLDOWN_SECS: u64 = 300;

// CPUFreq & fan anti-stall hard guards (W2-T01 / W2-T02).
pub const CPUFREQ_IDLE_MIN_KHZ: u32 = 500_000;
pub const CPUFREQ_MAINLINE_MAX_KHZ: u32 = 1_350_000;
pub const PWM1_ENABLE_AUTO_REQUIRED: u32 = 2;

// S4-05 empirical Domain A (us-to-ms) vs Domain B (ms-to-s [ESTIMATE-NEED-BENCH]) wakeup anchors.
pub const WAKEUP_DOMAIN_A_CPUFREQ_P50_US: u32 = 738;
pub const WAKEUP_DOMAIN_A_CPUFREQ_P99_US: u32 = 4_430;
pub const WAKEUP_DOMAIN_A_FUTEX_P50_US: u32 = 30;
pub const WAKEUP_DOMAIN_A_NANOSLEEP_P50_US: u32 = 75;
pub const WAKEUP_DOMAIN_B_CLASS: &str = "ms-to-s [ESTIMATE-NEED-BENCH]";

pub const MAX_BOUNDED_READ_BYTES: usize = 65_536;

// W3-T12 (SUPER-05 / W3-01) PROFILE-LAB-BENCH instrumentation & zero-residue contract.
pub const LAB_BENCH_TIMER2_MHZ: u32 = 200;
pub const LAB_BENCH_TIMER2_NS_PER_TICK: u32 = 5;
pub const LAB_BENCH_S2_S3_OFFSET: u32 = CTL_S2_S3_OFFSET; // 0x80000 (512 KiB)
pub const LAB_BENCH_S2_S3_BYTES: u32 = CTL_S2_S3_BYTES; // 262,144 B (256 KiB)
pub const LAB_BENCH_S5_OFFSET: u32 = CTL_S5_OFFSET; // 0xE0000 (896 KiB)
pub const LAB_BENCH_S5_BYTES: u32 = DP_ARENA_S5_BYTES as u32; // 131,072 B (128 KiB)
pub const LAB_BENCH_MAX_DURATION_SECS: u32 = 60;
pub const LAB_BENCH_MAX_EFF_TEMP_MC: i32 = ULTRA_IDLE_RETREAT_EFF_TEMP_MC; // 65,000 mC (real <= 80 C)

const _: () = {
    assert!(T_TOTAL_MS == 6_700 && T_WORST_MS == 8_400 && T_WORST_MS < 28_000);
    assert!(DP_ARENA_S2_S3_BYTES == 262_144 && DP_ARENA_S5_BYTES == 131_072);
    assert!(DP_ARENA_S0_ULTRA_IDLE_BYTES == 262_144);
    assert!(DP_ARENA_MAINLINE_BYTES == 524_288);
    assert!(DP_ARENA_LAB_BENCH_BYTES == 786_432);
    assert!(DP_ARENA_S5_GUARD_REQUIRED_BYTES == 0);
    assert!(THERMAL_DELTA_MC == 15_000);
    assert!(ULTRA_IDLE_ENTRY_EFF_TEMP_MC == 50_000);
    assert!(ULTRA_IDLE_RETREAT_EFF_TEMP_MC == 65_000);
    assert!(ULTRA_IDLE_RETREAT_EFF_TEMP_MC > ULTRA_IDLE_ENTRY_EFF_TEMP_MC);
    assert!(ULTRA_IDLE_HYSTERESIS_MIN_SECS >= 30);
    assert!(GRILL01_A_COOLDOWN_SECS >= ULTRA_IDLE_HYSTERESIS_MIN_SECS);
    assert!(GRILL01_C_COOLDOWN_SECS >= ULTRA_IDLE_HYSTERESIS_MIN_SECS);
    assert!(CPUFREQ_IDLE_MIN_KHZ == 500_000);
    assert!(CPUFREQ_MAINLINE_MAX_KHZ == 1_350_000);
    assert!(PWM1_ENABLE_AUTO_REQUIRED == 2);
    assert!(LAB_BENCH_TIMER2_MHZ == 200);
    assert!(LAB_BENCH_TIMER2_NS_PER_TICK == 5);
    assert!(1_000 / LAB_BENCH_TIMER2_MHZ == LAB_BENCH_TIMER2_NS_PER_TICK);
    assert!(LAB_BENCH_S2_S3_OFFSET == 0x0008_0000);
    assert!(LAB_BENCH_S2_S3_BYTES == 262_144);
    assert!(LAB_BENCH_S5_OFFSET == 0x000E_0000);
    assert!(LAB_BENCH_S5_BYTES == 131_072);
    assert!(LAB_BENCH_MAX_DURATION_SECS == 60);
    assert!(LAB_BENCH_MAX_EFF_TEMP_MC == 65_000);
    assert!(MAINLINE_EDGE_HIGH_BYTES <= MAINLINE_EDGE_MAX_BYTES);
    assert!(MAINLINE_EDGE_MAX_BYTES <= EDGE_PARENT_MAX_CAP_BYTES);
    assert!(VPN_EDGE_HIGH_BYTES <= VPN_EDGE_MAX_BYTES);
    assert!(VPN_EDGE_MAX_BYTES <= EDGE_PARENT_MAX_CAP_BYTES);
    assert!(MAINLINE_PROXY_HIGH_BYTES <= MAINLINE_PROXY_MAX_BYTES);
    assert!(MAINLINE_PROXY_MAX_BYTES <= EDGE_CHILD_MAX_CAP_BYTES);
    assert!(MAINLINE_VPN_HIGH_BYTES <= MAINLINE_VPN_MAX_BYTES);
    assert!(MAINLINE_VPN_MAX_BYTES <= EDGE_CHILD_MAX_CAP_BYTES);
    assert!(MAINLINE_DNS_HIGH_BYTES <= MAINLINE_DNS_MAX_BYTES);
    assert!(MAINLINE_DNS_MAX_BYTES <= EDGE_CHILD_MAX_CAP_BYTES);
    assert!(VPN_EDGE_PROXY_HIGH_BYTES <= VPN_EDGE_PROXY_MAX_BYTES);
    assert!(VPN_EDGE_PROXY_MAX_BYTES <= EDGE_CHILD_MAX_CAP_BYTES);
    assert!(VPN_EDGE_VPN_HIGH_BYTES <= VPN_EDGE_VPN_MAX_BYTES);
    assert!(VPN_EDGE_VPN_MAX_BYTES <= EDGE_CHILD_MAX_CAP_BYTES);
    assert!(VPN_EDGE_DNS_HIGH_BYTES <= VPN_EDGE_DNS_MAX_BYTES);
    assert!(VPN_EDGE_DNS_MAX_BYTES <= EDGE_CHILD_MAX_CAP_BYTES);
    assert!(OOM_CTL_NPUD == -500 && OOM_EDGE_SVC == 600 && OOM_EDGE_DNS == 800);
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Mainline24x7,
    UltraIdle,
    VpnEdge,
    LabBench,
}

impl Profile {
    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Mainline24x7 => "MAINLINE-24X7",
            Profile::UltraIdle => "ULTRA-IDLE",
            Profile::VpnEdge => "VPN-EDGE",
            Profile::LabBench => "LAB-BENCH",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_uppercase().as_str() {
            "MAINLINE-24X7" | "MAINLINE" => Ok(Profile::Mainline24x7),
            "ULTRA-IDLE" | "IDLE" => Ok(Profile::UltraIdle),
            "VPN-EDGE" | "VPN" => Ok(Profile::VpnEdge),
            "LAB-BENCH" | "LAB" => Ok(Profile::LabBench),
            other => Err(format!(
                "unknown profile '{other}' (expected MAINLINE-24X7 | ULTRA-IDLE | VPN-EDGE | LAB-BENCH)"
            )),
        }
    }

    /// Return `(memory.high, memory.max)` bytes for `app.slice` (`edge.slice`).
    pub fn edge_slice_budget(self) -> (u64, u64) {
        match self {
            Profile::VpnEdge => (VPN_EDGE_HIGH_BYTES, VPN_EDGE_MAX_BYTES),
            Profile::Mainline24x7 | Profile::UltraIdle | Profile::LabBench => {
                (MAINLINE_EDGE_HIGH_BYTES, MAINLINE_EDGE_MAX_BYTES)
            }
        }
    }

    /// Return nested child slice `(name, memory.high, memory.max)` budgets aligned with `xr-cgroup2`.
    pub const fn edge_child_slice_budgets(self) -> [(&'static str, u64, u64); 3] {
        match self {
            Profile::VpnEdge => [
                ("proxy.slice", VPN_EDGE_PROXY_HIGH_BYTES, VPN_EDGE_PROXY_MAX_BYTES),
                ("vpn.slice", VPN_EDGE_VPN_HIGH_BYTES, VPN_EDGE_VPN_MAX_BYTES),
                ("dns.slice", VPN_EDGE_DNS_HIGH_BYTES, VPN_EDGE_DNS_MAX_BYTES),
            ],
            Profile::Mainline24x7 | Profile::UltraIdle | Profile::LabBench => [
                ("proxy.slice", MAINLINE_PROXY_HIGH_BYTES, MAINLINE_PROXY_MAX_BYTES),
                ("vpn.slice", MAINLINE_VPN_HIGH_BYTES, MAINLINE_VPN_MAX_BYTES),
                ("dns.slice", MAINLINE_DNS_HIGH_BYTES, MAINLINE_DNS_MAX_BYTES),
            ],
        }
    }

    /// Return `cpu.max` quota string for `app.slice` (`edge.slice`), aligned with `xr-cgroup2`.
    pub const fn edge_slice_cpu_max(self) -> &'static str {
        match self {
            Profile::UltraIdle => ULTRA_IDLE_APP_CPU_MAX,
            Profile::Mainline24x7 | Profile::VpnEdge | Profile::LabBench => MAINLINE_APP_CPU_MAX,
        }
    }

    /// Canonical lowercase profile token written to `/var/run/xr-box/edge-profile` (`xr-cgroup2` compatible).
    pub const fn canonical_edge_profile(self) -> &'static str {
        match self {
            Profile::Mainline24x7 => "mainline-24x7",
            Profile::VpnEdge => "vpn-edge",
            Profile::UltraIdle => "ultra-idle",
            Profile::LabBench => "lab-bench",
        }
    }

    /// Parse canonical `edge-profile` token written by `xr-profile` or `xr-cgroup2` (case-insensitive).
    /// Strictly rejects unknown tokens (Fail-Closed).
    pub fn parse_edge_token(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "mainline" | "mainline-24x7" => Ok(Profile::Mainline24x7),
            "vpn-edge" => Ok(Profile::VpnEdge),
            "ultra-idle" => Ok(Profile::UltraIdle),
            "lab-bench" => Ok(Profile::LabBench),
            other => Err(format!(
                "EINVAL: unknown edge-profile token '{other}' (expected mainline | mainline-24x7 | vpn-edge | ultra-idle | lab-bench)"
            )),
        }
    }

    /// Return active `DP_Arena` byte budget (`S5 = 0 B` guard moat invariant).
    pub const fn dp_arena_target_bytes(self) -> u32 {
        match self {
            Profile::UltraIdle => DP_ARENA_S0_ULTRA_IDLE_BYTES,
            Profile::Mainline24x7 | Profile::VpnEdge => DP_ARENA_MAINLINE_BYTES,
            Profile::LabBench => DP_ARENA_LAB_BENCH_BYTES,
        }
    }

    /// Return `(scaling_min_freq, scaling_max_freq)` in kHz (aligned with `etc/config/cpufreq`).
    pub const fn cpufreq_target_khz(self) -> (u32, u32) {
        match self {
            Profile::UltraIdle => (CPUFREQ_IDLE_MIN_KHZ, CPUFREQ_MAINLINE_MAX_KHZ),
            Profile::Mainline24x7 | Profile::VpnEdge | Profile::LabBench => {
                (CPUFREQ_MAINLINE_MAX_KHZ, CPUFREQ_MAINLINE_MAX_KHZ)
            }
        }
    }

    /// Return CPUFreq governor aligned with `etc/config/cpufreq`.
    pub const fn cpufreq_governor(self) -> &'static str {
        match self {
            Profile::UltraIdle => "schedutil",
            Profile::Mainline24x7 | Profile::VpnEdge | Profile::LabBench => "performance",
        }
    }

    /// Permanent fan anti-stall guard: `pwm1_enable` MUST always be `2` (never `0` or manual stall).
    pub const fn pwm1_enable_required(self) -> u32 {
        let _ = self;
        PWM1_ENABLE_AUTO_REQUIRED
    }
}

/// Star-topology transition check centered on `MAINLINE-24X7` (6 legal edges).
pub fn is_legal_transition(from: Profile, to: Profile) -> bool {
    if from == to {
        return true;
    }
    matches!(
        (from, to),
        (Profile::Mainline24x7, Profile::UltraIdle)
            | (Profile::UltraIdle, Profile::Mainline24x7)
            | (Profile::Mainline24x7, Profile::VpnEdge)
            | (Profile::VpnEdge, Profile::Mainline24x7)
            | (Profile::Mainline24x7, Profile::LabBench)
            | (Profile::LabBench, Profile::Mainline24x7)
    )
}

/// `GRILL-01` parameterized entry/exit policy for `PROFILE-ULTRA-IDLE` (default: Branch A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Grill01Policy {
    #[default]
    BranchA,
    BranchB,
    BranchC,
}

impl Grill01Policy {
    pub fn as_str(self) -> &'static str {
        match self {
            Grill01Policy::BranchA => "A",
            Grill01Policy::BranchB => "B",
            Grill01Policy::BranchC => "C",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_uppercase().as_str() {
            "A" | "BRANCH-A" | "BRANCH_A" | "AUTO" => Ok(Grill01Policy::BranchA),
            "B" | "BRANCH-B" | "BRANCH_B" | "MANUAL" | "MAINLINE" => Ok(Grill01Policy::BranchB),
            "C" | "BRANCH-C" | "BRANCH_C" | "SCHEDULED" | "NIGHT" => Ok(Grill01Policy::BranchC),
            other => Err(format!(
                "unknown GRILL-01 policy '{other}' (expected A | B | C)"
            )),
        }
    }

    pub const fn cooldown_secs(self) -> u64 {
        match self {
            Grill01Policy::BranchA => GRILL01_A_COOLDOWN_SECS,
            Grill01Policy::BranchB => ULTRA_IDLE_HYSTERESIS_MIN_SECS,
            Grill01Policy::BranchC => GRILL01_C_COOLDOWN_SECS,
        }
    }

    pub const fn effective_cooldown_secs(self) -> u64 {
        let c = self.cooldown_secs();
        if c < ULTRA_IDLE_HYSTERESIS_MIN_SECS {
            ULTRA_IDLE_HYSTERESIS_MIN_SECS
        } else {
            c
        }
    }
}

/// Pure telemetry snapshot fed to `evaluate_ultra_idle_transition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UltraIdleTelemetry {
    pub current_profile: Profile,
    pub throughput_mbps: u32,
    pub wifi_active_sta: u32,
    pub eff_temp_mc: i32,
    pub idle_sustain_secs: u64,
    pub burst_sustain_secs: u64,
    pub cooldown_elapsed_secs: u64,
    pub burst_or_spi23_event: bool,
    pub pwm1_enable: u32,
    pub hour_of_day: u8,
    pub exp_pcie_aspm_night: bool,
    pub exp_night_minimal_mode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetreatReason {
    ThermalRetreat,
    FanGuardViolation,
    ExperimentalGateViolation,
    Spi23OrBurstWakeup,
    SustainedTrafficBurst,
    OutsideNightWindow,
}

impl RetreatReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            RetreatReason::ThermalRetreat => "thermal_retreat",
            RetreatReason::FanGuardViolation => "fan_guard_violation",
            RetreatReason::ExperimentalGateViolation => "experimental_gate_violation",
            RetreatReason::Spi23OrBurstWakeup => "spi23_or_burst_wakeup",
            RetreatReason::SustainedTrafficBurst => "sustained_traffic_burst",
            RetreatReason::OutsideNightWindow => "outside_night_window",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefuseReason {
    NotInMainline,
    ExperimentalGateViolation,
    FanGuardViolation,
}

impl RefuseReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            RefuseReason::NotInMainline => "not_in_mainline",
            RefuseReason::ExperimentalGateViolation => "experimental_gate_violation",
            RefuseReason::FanGuardViolation => "fan_guard_violation",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UltraIdleAction {
    Stay,
    EnterUltraIdle,
    RetreatToMainline(RetreatReason),
    RefuseEntry(RefuseReason),
}

impl UltraIdleAction {
    pub const fn kind_str(self) -> &'static str {
        match self {
            UltraIdleAction::Stay => "stay",
            UltraIdleAction::EnterUltraIdle => "enter_ultra_idle",
            UltraIdleAction::RetreatToMainline(_) => "retreat_to_mainline",
            UltraIdleAction::RefuseEntry(_) => "refuse_entry",
        }
    }

    pub const fn reason_str(self) -> &'static str {
        match self {
            UltraIdleAction::Stay => "none",
            UltraIdleAction::EnterUltraIdle => "idle_criteria_met",
            UltraIdleAction::RetreatToMainline(r) => r.as_str(),
            UltraIdleAction::RefuseEntry(r) => r.as_str(),
        }
    }

    pub const fn target_profile(self, current: Profile) -> Profile {
        match self {
            UltraIdleAction::Stay | UltraIdleAction::RefuseEntry(_) => current,
            UltraIdleAction::EnterUltraIdle => Profile::UltraIdle,
            UltraIdleAction::RetreatToMainline(_) => Profile::Mainline24x7,
        }
    }
}

/// Branch C default nighttime window: `01:00..07:00` (`hour_of_day` in `1..7`).
pub const fn in_night_window(hour_of_day: u8) -> bool {
    hour_of_day >= GRILL01_C_WINDOW_START_HOUR && hour_of_day < GRILL01_C_WINDOW_END_HOUR
}

/// Deterministic `SUPER-02` / `CANON-012` / `GRILL-01 A/B/C` transition evaluator.
///
/// Priority order (100% deterministic):
/// - From `UltraIdle`:
///   1. `eff_temp_mc > 65,000 mC` (real > 80 C) -> unconditional `ThermalRetreat` (bypasses cooldown).
///   2. `pwm1_enable != 2` -> unconditional `FanGuardViolation` (bypasses cooldown).
///   3. `exp_pcie_aspm_night || exp_night_minimal_mode` -> `ExperimentalGateViolation`.
///   4. `burst_or_spi23_event` -> `Spi23OrBurstWakeup`.
///   5. Policy sustained burst / window exit -> `SustainedTrafficBurst` / `OutsideNightWindow`.
/// - From `Mainline24x7`:
///   1. `BranchB` -> `Stay` (manual only).
///   2. Experimental flags enabled -> `RefuseEntry(ExperimentalGateViolation)`.
///   3. `pwm1_enable != 2` -> `RefuseEntry(FanGuardViolation)`.
///   4. `eff_temp_mc > 50,000 mC` -> `Stay`.
///   5. `cooldown_elapsed_secs < max(policy.cooldown_secs(), 30)` -> `Stay`.
///   6. Policy idle criteria -> `EnterUltraIdle` else `Stay`.
/// - From `VpnEdge` or `LabBench`:
///   - Always `RefuseEntry(NotInMainline)` (star topology invariant).
pub fn evaluate_ultra_idle_transition(
    policy: Grill01Policy,
    t: &UltraIdleTelemetry,
) -> UltraIdleAction {
    match t.current_profile {
        Profile::UltraIdle => {
            if t.eff_temp_mc > ULTRA_IDLE_RETREAT_EFF_TEMP_MC {
                return UltraIdleAction::RetreatToMainline(RetreatReason::ThermalRetreat);
            }
            if t.pwm1_enable != PWM1_ENABLE_AUTO_REQUIRED {
                return UltraIdleAction::RetreatToMainline(RetreatReason::FanGuardViolation);
            }
            if t.exp_pcie_aspm_night || t.exp_night_minimal_mode {
                return UltraIdleAction::RetreatToMainline(
                    RetreatReason::ExperimentalGateViolation,
                );
            }
            if t.burst_or_spi23_event {
                return UltraIdleAction::RetreatToMainline(RetreatReason::Spi23OrBurstWakeup);
            }
            match policy {
                Grill01Policy::BranchA => {
                    if t.throughput_mbps > GRILL01_A_EXIT_MBPS
                        && t.burst_sustain_secs >= GRILL01_A_EXIT_BURST_SECS
                    {
                        return UltraIdleAction::RetreatToMainline(
                            RetreatReason::SustainedTrafficBurst,
                        );
                    }
                }
                Grill01Policy::BranchB => {}
                Grill01Policy::BranchC => {
                    if !in_night_window(t.hour_of_day) {
                        return UltraIdleAction::RetreatToMainline(
                            RetreatReason::OutsideNightWindow,
                        );
                    }
                    if t.throughput_mbps > GRILL01_C_EXIT_MBPS
                        && t.burst_sustain_secs >= GRILL01_C_EXIT_BURST_SECS
                    {
                        return UltraIdleAction::RetreatToMainline(
                            RetreatReason::SustainedTrafficBurst,
                        );
                    }
                }
            }
            UltraIdleAction::Stay
        }
        Profile::Mainline24x7 => {
            if policy == Grill01Policy::BranchB {
                return UltraIdleAction::Stay;
            }
            if t.exp_pcie_aspm_night || t.exp_night_minimal_mode {
                return UltraIdleAction::RefuseEntry(RefuseReason::ExperimentalGateViolation);
            }
            if t.pwm1_enable != PWM1_ENABLE_AUTO_REQUIRED {
                return UltraIdleAction::RefuseEntry(RefuseReason::FanGuardViolation);
            }
            if t.eff_temp_mc > ULTRA_IDLE_ENTRY_EFF_TEMP_MC {
                return UltraIdleAction::Stay;
            }
            if t.cooldown_elapsed_secs < policy.effective_cooldown_secs() {
                return UltraIdleAction::Stay;
            }
            match policy {
                Grill01Policy::BranchA => {
                    if t.idle_sustain_secs >= GRILL01_A_IDLE_SUSTAIN_SECS
                        && t.throughput_mbps < GRILL01_A_ENTRY_MAX_MBPS
                        && t.wifi_active_sta <= GRILL01_A_ENTRY_MAX_STA
                        && !t.burst_or_spi23_event
                    {
                        UltraIdleAction::EnterUltraIdle
                    } else {
                        UltraIdleAction::Stay
                    }
                }
                Grill01Policy::BranchC => {
                    if in_night_window(t.hour_of_day)
                        && t.idle_sustain_secs >= ULTRA_IDLE_HYSTERESIS_MIN_SECS
                        && t.throughput_mbps < GRILL01_C_ENTRY_MAX_MBPS
                        && !t.burst_or_spi23_event
                    {
                        UltraIdleAction::EnterUltraIdle
                    } else {
                        UltraIdleAction::Stay
                    }
                }
                Grill01Policy::BranchB => UltraIdleAction::Stay,
            }
        }
        Profile::VpnEdge | Profile::LabBench => {
            UltraIdleAction::RefuseEntry(RefuseReason::NotInMainline)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SafeReadOutcome {
    Ok(String),
    Missing,
    Rejected(String),
}

/// Bounded byte-read helper that rejects symlinks (`O_NOFOLLOW` + `lstat`), non-regular files,
/// TOCTOU swaps, and content exceeding `max_bytes`. Note: does NOT reject based on `lstat.len()`
/// alone because Linux sysfs/procfs pseudo-files report `st_size == 4096` (page size) even for
/// 8-byte values like `"nct7802\n"`; `file.take(max_bytes + 1)` bounds memory strictly to `O(max_bytes)`.
fn read_bytes_bounded_no_symlink(path: &Path, max_bytes: usize) -> Result<Option<Vec<u8>>, String> {
    let lmeta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("lstat failed: {e}")),
    };
    if lmeta.file_type().is_symlink() {
        return Err("symlink rejected".to_string());
    }
    if !lmeta.file_type().is_file() {
        return Err("non-regular file rejected".to_string());
    }

    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("open failed: {e}")),
    };
    let fmeta = match file.metadata() {
        Ok(m) => m,
        Err(e) => return Err(format!("fstat failed: {e}")),
    };
    if !fmeta.file_type().is_file() || fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
        return Err("path changed or non-regular on open".to_string());
    }

    let mut buf = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    if let Err(e) = file.take(limit).read_to_end(&mut buf) {
        return Err(format!("read failed: {e}"));
    }
    if buf.len() > max_bytes {
        return Err(format!("content exceeds {max_bytes} B limit"));
    }
    Ok(Some(buf))
}

/// Bounded UTF-8 read helper that rejects symlinks (`O_NOFOLLOW` + `lstat`), non-regular files,
/// TOCTOU swaps, and content exceeding `max_bytes` (returns `Missing` for `ENOENT`).
pub fn read_file_bounded_no_symlink(path: &Path, max_bytes: usize) -> SafeReadOutcome {
    match read_bytes_bounded_no_symlink(path, max_bytes) {
        Ok(None) => SafeReadOutcome::Missing,
        Err(r) => SafeReadOutcome::Rejected(r),
        Ok(Some(buf)) => match String::from_utf8(buf) {
            Ok(s) => SafeReadOutcome::Ok(s),
            Err(_) => SafeReadOutcome::Rejected("non-UTF8 content rejected".to_string()),
        },
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct XrExpNightFlags {
    pcie_aspm_night: Option<String>,
    night_minimal: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct XrExpNpuFlags {
    micro_orch: Option<String>,
    clk_dvfs: Option<String>,
    therm_dvfs: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct XrExpWifiMuruFlags {
    ul_ofdma: Option<String>,
    ul_mimo: Option<String>,
}

/// Quote-aware UCI line tokenizer: strips `#` comments only outside quotes,
/// supports single-quoted `'...'` and double-quoted `"..."` tokens (with `\"` escapes).
fn tokenize_uci_line(raw_line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw_line.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some('"') => {
                if ch == '\\' {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                } else if ch == '"' {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            Some(_) => unreachable!(),
            None => match ch {
                '#' => break,
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                }
                c => {
                    cur.push(c);
                    in_token = true;
                }
            },
        }
    }
    if in_token {
        tokens.push(cur);
    }
    tokens
}

/// Parse UCI text into `(section_type, option_key, option_value)` tuples with strict section tracking.
fn parse_uci_options(text: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut current_section = String::new();
    for raw_line in text.lines() {
        let toks = tokenize_uci_line(raw_line);
        let Some(kw) = toks.first().map(|s| s.as_str()) else {
            continue;
        };
        match kw {
            "config" => {
                current_section = toks.get(1).cloned().unwrap_or_default();
            }
            "option" => {
                if let (Some(key), Some(val)) = (toks.get(1), toks.get(2)) {
                    out.push((current_section.clone(), key.clone(), val.clone()));
                }
            }
            _ => {}
        }
    }
    out
}

fn parse_xr_exp_night_flags(text: &str) -> XrExpNightFlags {
    let mut flags = XrExpNightFlags::default();
    for (sec, key, val) in parse_uci_options(text) {
        match (sec.as_str(), key.as_str()) {
            ("wifi", "pcie_aspm_night") => flags.pcie_aspm_night = Some(val),
            ("pwr", "night_minimal") => flags.night_minimal = Some(val),
            _ => {}
        }
    }
    flags
}

fn parse_xr_exp_npu_flags(text: &str) -> XrExpNpuFlags {
    let mut flags = XrExpNpuFlags::default();
    for (sec, key, val) in parse_uci_options(text) {
        match (sec.as_str(), key.as_str()) {
            ("npu", "micro_orch") => flags.micro_orch = Some(val),
            ("npu", "clk_dvfs") => flags.clk_dvfs = Some(val),
            ("npu", "therm_dvfs") => flags.therm_dvfs = Some(val),
            _ => {}
        }
    }
    flags
}

fn parse_xr_exp_wifi_muru_flags(text: &str) -> XrExpWifiMuruFlags {
    let mut flags = XrExpWifiMuruFlags::default();
    for (sec, key, val) in parse_uci_options(text) {
        match (sec.as_str(), key.as_str()) {
            ("wifi", "ul_ofdma") => flags.ul_ofdma = Some(val),
            ("wifi", "ul_mimo") => flags.ul_mimo = Some(val),
            _ => {}
        }
    }
    flags
}

/// Returns `true` iff a kernel cmdline / state value explicitly represents OFF (`0`, `00`, `false`, `no`, `off`, `n`).
fn value_is_explicitly_off(v: &str) -> bool {
    let t = v.trim();
    (!t.is_empty() && t.bytes().all(|b| b == b'0'))
        || matches!(t.to_ascii_lowercase().as_str(), "n" | "no" | "false" | "off")
}

/// Evaluate whether a `/proc/cmdline` token matches `key` and is active.
/// Bare flags (`key` without `=`) are treated as active; `key=0` / `key=00` / `key=off` are inactive.
fn cmdline_tok_is_active(tok: &str, key: &str) -> bool {
    if tok == key {
        return true;
    }
    if let Some((k, v)) = tok.split_once('=') {
        if k == key {
            return !value_is_explicitly_off(v);
        }
    }
    false
}

fn parse_cmdline_night_flags(cmdline: &str) -> (bool, bool) {
    let mut aspm_enabled = false;
    let mut night_min_enabled = false;
    for tok in cmdline.split_whitespace() {
        if cmdline_tok_is_active(tok, "xr_exp.pcie_aspm_night") {
            aspm_enabled = true;
        }
        if cmdline_tok_is_active(tok, "xr_exp.night_minimal_mode")
            || cmdline_tok_is_active(tok, "xr_exp.night_minimal")
        {
            night_min_enabled = true;
        }
    }
    (aspm_enabled, night_min_enabled)
}

fn parse_cmdline_npu_flags(cmdline: &str) -> (bool, bool, bool) {
    let mut micro_orch = false;
    let mut clk_dvfs = false;
    let mut therm_dvfs = false;
    for tok in cmdline.split_whitespace() {
        if cmdline_tok_is_active(tok, "xr_exp.npu_micro_orch") {
            micro_orch = true;
        }
        if cmdline_tok_is_active(tok, "xr_exp.npu_clk_dvfs") {
            clk_dvfs = true;
        }
        if cmdline_tok_is_active(tok, "xr_exp.npu_therm_dvfs") {
            therm_dvfs = true;
        }
    }
    (micro_orch, clk_dvfs, therm_dvfs)
}

fn parse_cmdline_muru_flags(cmdline: &str) -> (bool, bool) {
    let mut ul_ofdma = false;
    let mut ul_mimo = false;
    for tok in cmdline.split_whitespace() {
        if cmdline_tok_is_active(tok, "mt7996e.muru_ul_ofdma")
            || cmdline_tok_is_active(tok, "mt7996.muru_ul_ofdma")
        {
            ul_ofdma = true;
        }
        if cmdline_tok_is_active(tok, "mt7996e.muru_ul_mimo")
            || cmdline_tok_is_active(tok, "mt7996.muru_ul_mimo")
        {
            ul_mimo = true;
        }
    }
    (ul_ofdma, ul_mimo)
}

fn check_sysfs_muru_params(sysroot: Option<&Path>) -> Vec<String> {
    let mut findings = Vec::new();
    for module in ["mt7996e", "mt7996"] {
        for param in ["muru_ul_ofdma", "muru_ul_mimo"] {
            let path = resolve_under_sysroot(
                sysroot,
                &format!("/sys/module/{module}/parameters/{param}"),
            );
            match read_file_bounded_no_symlink(&path, MAX_BOUNDED_READ_BYTES) {
                SafeReadOutcome::Missing => {}
                SafeReadOutcome::Rejected(reason) => {
                    findings.push(format!("sysfs_param_untrusted:{module}.{param}:{reason}"));
                }
                SafeReadOutcome::Ok(val) => {
                    let t = val.trim();
                    if !value_is_explicitly_off(t) {
                        findings.push(format!("wf10_muru_enabled_sysfs:{module}.{param}={t}"));
                    }
                }
            }
        }
    }
    findings
}

fn active_aspm_policy(text: &str) -> Option<&str> {
    for tok in text.split_whitespace() {
        if let Some(inner) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            return Some(inner);
        }
    }
    None
}

fn resolve_under_sysroot(sysroot: Option<&Path>, abs_path: &str) -> PathBuf {
    match sysroot {
        Some(sr) => sr.join(abs_path.trim_start_matches('/')),
        None => PathBuf::from(abs_path),
    }
}

/// Discover `pwm1_enable` strictly under the verified `nct7802` hwmon device (`name == "nct7802"`).
const MAX_SYSFS_SCAN_ENTRIES: usize = 256;

/// Returns `None` if no `nct7802` hwmon directory exists (fail-closed; never falls back to unverified `hwmon0`).
pub fn discover_pwm_enable_path(sysroot: Option<&Path>) -> Option<PathBuf> {
    let hwmon_root = resolve_under_sysroot(sysroot, "/sys/class/hwmon");
    let entries = fs::read_dir(&hwmon_root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .take(MAX_SYSFS_SCAN_ENTRIES)
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for dir in dirs {
        let name_p = dir.join("name");
        if let SafeReadOutcome::Ok(name) = read_file_bounded_no_symlink(&name_p, 64) {
            if name.trim() == "nct7802" {
                return Some(dir.join("pwm1_enable"));
            }
        }
    }
    None
}

/// Read the maximum effective temperature (mC) across `/sys/class/thermal/thermal_zone*/temp`
/// and `nct7802` `hwmon*/temp*_input`. Rejects symlinks, oversized (>64 B) files,
/// out-of-range values (`[-40_000, 150_000]` mC), and missing sensors (fail-closed).
pub fn read_max_effective_temp_mc(sysroot: Option<&Path>) -> Result<i32, String> {
    let mut max_mc: Option<i32> = None;

    let mut read_sensor = |p: &Path| -> Result<(), String> {
        match read_file_bounded_no_symlink(p, 64) {
            SafeReadOutcome::Missing => Ok(()),
            SafeReadOutcome::Rejected(r) => Err(format!(
                "EPERM: untrusted thermal sensor {}: {r}",
                p.display()
            )),
            SafeReadOutcome::Ok(s) => {
                let raw = s.trim().parse::<i32>().map_err(|_| {
                    format!(
                        "EIO: unparseable thermal reading '{}' in {}",
                        s.trim(),
                        p.display()
                    )
                })?;
                if !(-40_000..=150_000).contains(&raw) {
                    return Err(format!(
                        "EIO: out-of-range thermal reading {raw} mC in {} (expected -40000..=150000)",
                        p.display()
                    ));
                }
                max_mc = Some(max_mc.map_or(raw, |cur| cur.max(raw)));
                Ok(())
            }
        }
    };

    // 1. Scan /sys/class/thermal/thermal_zone*/temp (sorted, bounded).
    let thermal_root = resolve_under_sysroot(sysroot, "/sys/class/thermal");
    if let Ok(entries) = fs::read_dir(&thermal_root) {
        let mut zones: Vec<PathBuf> = entries
            .take(MAX_SYSFS_SCAN_ENTRIES)
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("thermal_zone"))
            })
            .map(|e| e.path().join("temp"))
            .collect();
        zones.sort();
        for z in zones {
            read_sensor(&z)?;
        }
    }

    // 2. Scan verified nct7802 hwmon temp*_input sensors (sorted, bounded).
    let hwmon_root = resolve_under_sysroot(sysroot, "/sys/class/hwmon");
    if let Ok(entries) = fs::read_dir(&hwmon_root) {
        let mut dirs: Vec<PathBuf> = entries
            .take(MAX_SYSFS_SCAN_ENTRIES)
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for dir in dirs {
            let name_p = dir.join("name");
            if let SafeReadOutcome::Ok(name) = read_file_bounded_no_symlink(&name_p, 64) {
                if name.trim() != "nct7802" {
                    continue;
                }
                if let Ok(files) = fs::read_dir(&dir) {
                    let mut temps: Vec<PathBuf> = files
                        .take(MAX_SYSFS_SCAN_ENTRIES)
                        .filter_map(|e| e.ok())
                        .filter(|e| {
                            e.file_name()
                                .to_str()
                                .is_some_and(|n| n.starts_with("temp") && n.ends_with("_input"))
                        })
                        .map(|e| e.path())
                        .collect();
                    temps.sort();
                    for t in temps {
                        read_sensor(&t)?;
                    }
                }
            }
        }
    }

    max_mc.ok_or_else(|| {
        "EPERM: no readable thermal sensor found under thermal_zone*/temp or nct7802 hwmon"
            .to_string()
    })
}

/// Detect whether CANON-042 (`AF_XDP` / `XSK` / `xdp_flood_shield`) is active in UCI config
/// (`/etc/config/xr1710g-flow-cls[.conf]`) or runtime state (`/var/run/xr1710g-flow-cls.state`,
/// `/run/xr1710g-flow-cls.state`). Fails closed on symlinks or untrusted files.
pub fn detect_canon042_active(sysroot: Option<&Path>) -> Result<bool, String> {
    for rel in [
        "/etc/config/xr1710g-flow-cls",
        "/etc/config/xr1710g-flow-cls.conf",
    ] {
        let p = resolve_under_sysroot(sysroot, rel);
        match read_file_bounded_no_symlink(&p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => {}
            SafeReadOutcome::Rejected(r) => {
                return Err(format!(
                    "EPERM: untrusted CANON-042 config {}: {r}",
                    p.display()
                ));
            }
            SafeReadOutcome::Ok(content) => {
                for (_sec, key, val) in parse_uci_options(&content) {
                    let k = key.to_ascii_lowercase();
                    if matches!(
                        k.as_str(),
                        "xdp_flood_shield" | "af_xdp_xsk" | "af_xdp" | "xsk" | "canon042"
                    ) && !value_is_explicitly_off(&val)
                    {
                        return Ok(true);
                    }
                }
            }
        }
    }

    for rel in [
        "/var/run/xr1710g-flow-cls.state",
        "/run/xr1710g-flow-cls.state",
    ] {
        let p = resolve_under_sysroot(sysroot, rel);
        match read_file_bounded_no_symlink(&p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => {}
            SafeReadOutcome::Rejected(r) => {
                return Err(format!(
                    "EPERM: untrusted CANON-042 state {}: {r}",
                    p.display()
                ));
            }
            SafeReadOutcome::Ok(content) => {
                for line in content.lines() {
                    let trimmed = line.split('#').next().unwrap_or("").trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let toks: Vec<&str> = trimmed.split_whitespace().collect();
                    // Real xr1710g-flow-cls.init record() format: "<dev> <ingress|egress> <prio>"
                    if toks.len() == 3
                        && matches!(toks[1].to_ascii_lowercase().as_str(), "ingress" | "egress")
                        && toks[2].parse::<u32>().is_ok()
                    {
                        return Ok(true);
                    }
                    for tok in toks {
                        if let Some((k_raw, v_raw)) = tok.split_once('=') {
                            let k = k_raw.trim().to_ascii_lowercase();
                            let v = v_raw.trim().trim_matches(|c| c == '\'' || c == '"');
                            if (k.contains("xdp") || k.contains("xsk") || k == "canon042")
                                && !value_is_explicitly_off(v)
                            {
                                return Ok(true);
                            }
                            if k == "mode"
                                && matches!(
                                    v.to_ascii_lowercase().as_str(),
                                    "xdp" | "af_xdp" | "xsk" | "xdp_flood_shield"
                                )
                            {
                                return Ok(true);
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(false)
}

#[derive(Debug, Clone)]
pub struct AuditOptions {
    pub run_dir: PathBuf,
    pub sysroot: Option<PathBuf>,
    pub xr_exp_path: Option<PathBuf>,
    pub cmdline_path: Option<PathBuf>,
    pub aspm_policy_path: Option<PathBuf>,
    pub pwm_enable_path: Option<PathBuf>,
    pub cpufreq_max_path: Option<PathBuf>,
}

impl Default for AuditOptions {
    fn default() -> Self {
        Self {
            run_dir: PathBuf::from(DEFAULT_RUN_DIR),
            sysroot: None,
            xr_exp_path: None,
            cmdline_path: None,
            aspm_policy_path: None,
            pwm_enable_path: None,
            cpufreq_max_path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UltraIdleAuditReport {
    pub status: String,
    pub txn_status: String,
    pub xr_exp_status: String,
    pub cmdline_status: String,
    pub aspm_policy: String,
    pub pwm1_enable: String,
    pub cpufreq_max_khz: String,
    pub findings: Vec<String>,
}

/// Read-only `SUPER-02` / `CANON-012` sysroot audit with symlink/size guards and
/// Fail-Open handling for absent sysfs/procfs nodes.
pub fn run_ultra_idle_audit(opts: &AuditOptions) -> UltraIdleAuditReport {
    let mut findings = Vec::new();
    let sr = opts.sysroot.as_deref();

    // 1. Check tmpfs transaction file integrity.
    let tp = txn_path(&opts.run_dir);
    let txn_status = match read_file_bounded_no_symlink(&tp, MAX_BOUNDED_READ_BYTES) {
        SafeReadOutcome::Missing => "idle".to_string(),
        SafeReadOutcome::Rejected(reason) => {
            findings.push(format!("txn_untrusted_path:{reason}"));
            "untrusted".to_string()
        }
        SafeReadOutcome::Ok(body) => match TxnRecord::parse_kv(&body) {
            Ok(rec) => match rec.state {
                TxnState::Committed | TxnState::RolledBack => {
                    format!("ok:{}:{}", rec.to.as_str(), rec.state.as_str())
                }
                TxnState::Begin | TxnState::RollingBack => {
                    findings.push("orphan_txn".to_string());
                    format!("orphan:step_{}:{}", rec.step, rec.state.as_str())
                }
            },
            Err(_) => {
                findings.push("corrupt_txn".to_string());
                "corrupt".to_string()
            }
        },
    };

    // 2. Check etc/config/xr_exp for IDEA-WIFI-14 & IDEA-PWR-20 == '0'.
    let xr_exp_p = opts
        .xr_exp_path
        .clone()
        .unwrap_or_else(|| resolve_under_sysroot(sr, "/etc/config/xr_exp"));
    let xr_exp_status = match read_file_bounded_no_symlink(&xr_exp_p, MAX_BOUNDED_READ_BYTES) {
        SafeReadOutcome::Missing => "unavailable".to_string(),
        SafeReadOutcome::Rejected(reason) => {
            findings.push(format!("xr_exp_untrusted_path:{reason}"));
            "untrusted".to_string()
        }
        SafeReadOutcome::Ok(content) => {
            let flags = parse_xr_exp_night_flags(&content);
            let npu_flags = parse_xr_exp_npu_flags(&content);
            let muru_flags = parse_xr_exp_wifi_muru_flags(&content);
            let mut ok = true;
            if let Some(v) = flags.pcie_aspm_night.as_deref() {
                if v != "0" {
                    findings.push("idea_wifi_14_enabled_uci".to_string());
                    ok = false;
                }
            }
            if let Some(v) = flags.night_minimal.as_deref() {
                if v != "0" {
                    findings.push("idea_pwr_20_enabled_uci".to_string());
                    ok = false;
                }
            }
            if let Some(v) = npu_flags.micro_orch.as_deref() {
                if v != "0" {
                    findings.push("idea_edge_24_enabled_uci".to_string());
                    ok = false;
                }
            }
            if let Some(v) = npu_flags.clk_dvfs.as_deref() {
                if v != "0" {
                    findings.push("idea_npu_15_enabled_uci".to_string());
                    ok = false;
                }
            }
            if let Some(v) = npu_flags.therm_dvfs.as_deref() {
                if v != "0" {
                    findings.push("idea_pwr_22_enabled_uci".to_string());
                    ok = false;
                }
            }
            if let Some(v) = muru_flags.ul_ofdma.as_deref() {
                if v != "0" {
                    findings.push(format!("xr_exp_nonzero:wifi.ul_ofdma={v}"));
                    ok = false;
                }
            }
            if let Some(v) = muru_flags.ul_mimo.as_deref() {
                if v != "0" {
                    findings.push(format!("xr_exp_nonzero:wifi.ul_mimo={v}"));
                    ok = false;
                }
            }
            if ok {
                "ok".to_string()
            } else {
                "violation".to_string()
            }
        }
    };

    // 3. Check /proc/cmdline for IDEA-WIFI-14, IDEA-PWR-20 & Wave 3 NPU kernel overrides.
    let cmdline_p = opts
        .cmdline_path
        .clone()
        .unwrap_or_else(|| resolve_under_sysroot(sr, "/proc/cmdline"));
    let cmdline_status = match read_file_bounded_no_symlink(&cmdline_p, MAX_BOUNDED_READ_BYTES) {
        SafeReadOutcome::Missing => "unavailable".to_string(),
        SafeReadOutcome::Rejected(reason) => {
            findings.push(format!("cmdline_untrusted_path:{reason}"));
            "untrusted".to_string()
        }
        SafeReadOutcome::Ok(content) => {
            let (aspm_on, night_min_on) = parse_cmdline_night_flags(&content);
            let (micro_orch_on, clk_dvfs_on, therm_dvfs_on) = parse_cmdline_npu_flags(&content);
            let (ul_ofdma_on, ul_mimo_on) = parse_cmdline_muru_flags(&content);
            if aspm_on {
                findings.push("idea_wifi_14_enabled_cmdline".to_string());
            }
            if night_min_on {
                findings.push("idea_pwr_20_enabled_cmdline".to_string());
            }
            if micro_orch_on {
                findings.push("idea_edge_24_enabled_cmdline".to_string());
            }
            if clk_dvfs_on {
                findings.push("idea_npu_15_enabled_cmdline".to_string());
            }
            if therm_dvfs_on {
                findings.push("idea_pwr_22_enabled_cmdline".to_string());
            }
            if ul_ofdma_on {
                findings.push("wf10_ul_ofdma_enabled_cmdline".to_string());
            }
            if ul_mimo_on {
                findings.push("wf10_ul_mimo_enabled_cmdline".to_string());
            }
            if aspm_on
                || night_min_on
                || micro_orch_on
                || clk_dvfs_on
                || therm_dvfs_on
                || ul_ofdma_on
                || ul_mimo_on
            {
                "violation".to_string()
            } else {
                "ok".to_string()
            }
        }
    };

    // 3b. Check /sys/module/mt7996{e,}/parameters/{muru_ul_ofdma,muru_ul_mimo} if present.
    findings.extend(check_sysfs_muru_params(sr));

    // 4. Check /sys/module/pcie_aspm/parameters/policy keeps [performance] active.
    let aspm_p = opts
        .aspm_policy_path
        .clone()
        .unwrap_or_else(|| resolve_under_sysroot(sr, "/sys/module/pcie_aspm/parameters/policy"));
    let aspm_policy = match read_file_bounded_no_symlink(&aspm_p, MAX_BOUNDED_READ_BYTES) {
        SafeReadOutcome::Missing => "unavailable".to_string(),
        SafeReadOutcome::Rejected(reason) => {
            findings.push(format!("aspm_policy_untrusted_path:{reason}"));
            "untrusted".to_string()
        }
        SafeReadOutcome::Ok(content) => match active_aspm_policy(&content) {
            Some("performance") => "performance".to_string(),
            Some(other) => {
                findings.push(format!("aspm_not_performance:{other}"));
                other.to_string()
            }
            None => {
                findings.push("aspm_policy_unparseable".to_string());
                "unparseable".to_string()
            }
        },
    };

    // 5. Check pwm1_enable == 2 (permanent anti-stall guard under verified nct7802 hwmon).
    let pwm1_enable = match opts
        .pwm_enable_path
        .clone()
        .or_else(|| discover_pwm_enable_path(sr))
    {
        None => "unavailable".to_string(),
        Some(pwm_p) => match read_file_bounded_no_symlink(&pwm_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => "unavailable".to_string(),
            SafeReadOutcome::Rejected(reason) => {
                findings.push(format!("pwm_enable_untrusted_path:{reason}"));
                "untrusted".to_string()
            }
            SafeReadOutcome::Ok(content) => match content.trim().parse::<u32>() {
                Ok(PWM1_ENABLE_AUTO_REQUIRED) => "2".to_string(),
                Ok(other) => {
                    findings.push(format!("fan_guard_violation:pwm1_enable={other}"));
                    other.to_string()
                }
                Err(_) => {
                    findings.push("fan_guard_violation:unparseable".to_string());
                    "unparseable".to_string()
                }
            },
        },
    };

    // 6. Check cpufreq/scaling_max_freq <= 1,350,000 kHz.
    let cpufreq_p = opts.cpufreq_max_path.clone().unwrap_or_else(|| {
        resolve_under_sysroot(sr, "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq")
    });
    let cpufreq_max_khz = match read_file_bounded_no_symlink(&cpufreq_p, MAX_BOUNDED_READ_BYTES) {
        SafeReadOutcome::Missing => "unavailable".to_string(),
        SafeReadOutcome::Rejected(reason) => {
            findings.push(format!("cpufreq_max_untrusted_path:{reason}"));
            "untrusted".to_string()
        }
        SafeReadOutcome::Ok(content) => match content.trim().parse::<u32>() {
            Ok(khz) if khz <= CPUFREQ_MAINLINE_MAX_KHZ => khz.to_string(),
            Ok(khz) => {
                findings.push(format!("cpufreq_max_exceeds_1350mhz:{khz}"));
                khz.to_string()
            }
            Err(_) => {
                findings.push("cpufreq_max_unparseable".to_string());
                "unparseable".to_string()
            }
        },
    };

    let status = if findings.is_empty() {
        "OK".to_string()
    } else {
        "WARN".to_string()
    };

    UltraIdleAuditReport {
        status,
        txn_status,
        xr_exp_status,
        cmdline_status,
        aspm_policy,
        pwm1_enable,
        cpufreq_max_khz,
        findings,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnState {
    Begin,
    Committed,
    RollingBack,
    RolledBack,
}

impl TxnState {
    pub fn as_str(self) -> &'static str {
        match self {
            TxnState::Begin => "BEGIN",
            TxnState::Committed => "COMMITTED",
            TxnState::RollingBack => "ROLLING_BACK",
            TxnState::RolledBack => "ROLLED_BACK",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim() {
            "BEGIN" => Ok(TxnState::Begin),
            "COMMITTED" => Ok(TxnState::Committed),
            "ROLLING_BACK" => Ok(TxnState::RollingBack),
            "ROLLED_BACK" => Ok(TxnState::RolledBack),
            other => Err(format!("invalid txn state '{other}'")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxnRecord {
    pub txn_id: u64,
    pub owner_pid: u32,
    pub from: Profile,
    pub to: Profile,
    pub step: u8,
    pub state: TxnState,
    pub ts_ms: u64,
}

impl TxnRecord {
    pub fn format_kv(&self) -> String {
        format!(
            "txn_id={} owner_pid={} from={} to={} step={} state={} ts_ms={}\n",
            self.txn_id,
            self.owner_pid,
            self.from.as_str(),
            self.to.as_str(),
            self.step,
            self.state.as_str(),
            self.ts_ms
        )
    }

    pub fn parse_kv(text: &str) -> Result<Self, String> {
        let mut txn_id = None;
        let mut owner_pid = None;
        let mut from = None;
        let mut to = None;
        let mut step = None;
        let mut state = None;
        let mut ts_ms = None;

        for tok in text.split_whitespace() {
            let (k, v) = tok
                .split_once('=')
                .ok_or_else(|| format!("malformed txn token '{tok}'"))?;
            match k {
                "txn_id" => txn_id = Some(v.parse::<u64>().map_err(|e| format!("txn_id: {e}"))?),
                "owner_pid" => {
                    owner_pid = Some(v.parse::<u32>().map_err(|e| format!("owner_pid: {e}"))?)
                }
                "from" => from = Some(Profile::parse(v)?),
                "to" => to = Some(Profile::parse(v)?),
                "step" => step = Some(v.parse::<u8>().map_err(|e| format!("step: {e}"))?),
                "state" => state = Some(TxnState::parse(v)?),
                "ts_ms" => ts_ms = Some(v.parse::<u64>().map_err(|e| format!("ts_ms: {e}"))?),
                other => return Err(format!("unknown txn field '{other}'")),
            }
        }

        let step = step.ok_or("missing txn field 'step'")?;
        if step > 5 {
            return Err(format!("invalid txn step {step} (expected 0..=5)"));
        }

        Ok(Self {
            txn_id: txn_id.ok_or("missing txn field 'txn_id'")?,
            owner_pid: owner_pid.ok_or("missing txn field 'owner_pid'")?,
            from: from.ok_or("missing txn field 'from'")?,
            to: to.ok_or("missing txn field 'to'")?,
            step,
            state: state.ok_or("missing txn field 'state'")?,
            ts_ms: ts_ms.ok_or("missing txn field 'ts_ms'")?,
        })
    }
}

fn now_ms() -> u64 {
    monotonic_ns().map(|ns| ns / 1_000_000).unwrap_or(0)
}

fn lock_path(run_dir: &Path) -> PathBuf {
    run_dir.join(LOCK_FILENAME)
}

fn txn_filename(dry_run: bool) -> &'static str {
    if dry_run {
        DRYRUN_TXN_FILENAME
    } else {
        TXN_FILENAME
    }
}

fn txn_path(run_dir: &Path) -> PathBuf {
    run_dir.join(TXN_FILENAME)
}

fn read_txn_file(run_dir: &Path, filename: &str) -> Result<Option<TxnRecord>, String> {
    let p = run_dir.join(filename);
    match read_file_bounded_no_symlink(&p, MAX_BOUNDED_READ_BYTES) {
        SafeReadOutcome::Missing => Ok(None),
        SafeReadOutcome::Rejected(reason) => Err(format!("read {}: {reason}", p.display())),
        SafeReadOutcome::Ok(content) => TxnRecord::parse_kv(&content).map(Some),
    }
}

pub fn read_txn(run_dir: &Path) -> Result<Option<TxnRecord>, String> {
    read_txn_file(run_dir, TXN_FILENAME)
}

fn quarantine_corrupt_txn_file(run_dir: &Path, filename: &str) -> Result<Option<PathBuf>, String> {
    static CORRUPT_SEQ: AtomicU64 = AtomicU64::new(0);
    let src = run_dir.join(filename);
    match fs::symlink_metadata(&src) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("lstat {}: {e}", src.display())),
    }
    let seq = CORRUPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let dst = run_dir.join(format!("{filename}.corrupt.{}.{seq}", std::process::id()));
    match fs::rename(&src, &dst) {
        Ok(()) => Ok(Some(dst)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "quarantine corrupt txn {} -> {}: {e}",
            src.display(),
            dst.display()
        )),
    }
}

/// Atomically quarantine a corrupt/truncated/untrusted `<run_dir>/xr-profile.txn` by renaming it out of the way.
#[allow(dead_code)]
pub fn quarantine_corrupt_txn(run_dir: &Path) -> Result<Option<PathBuf>, String> {
    quarantine_corrupt_txn_file(run_dir, TXN_FILENAME)
}

/// Atomically write `body` to `<dir>/<filename>` with `O_CREAT | O_EXCL | O_NOFOLLOW`,
/// mode `0o600`, unique `.tmp.<pid>.<seq>` staging, `sync_all`, and atomic `rename`.
fn write_atomic_private(dir: &Path, filename: &str, body: &str) -> Result<(), String> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let target = dir.join(filename);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{filename}.tmp.{}.{seq}", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| format!("open {}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(body.as_bytes()).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("write/sync {}: {e}", tmp.display()));
    }
    drop(f);
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), target.display())
    })?;
    if let Ok(dir_fd) = OpenOptions::new().read(true).open(dir) {
        let _ = dir_fd.sync_all();
    }
    Ok(())
}

fn write_txn_file_atomic(run_dir: &Path, filename: &str, record: &TxnRecord) -> Result<(), String> {
    let body = record.format_kv();
    write_atomic_private(run_dir, filename, &body)
}

/// Atomically persist `record` to `<run_dir>/xr-profile.txn` via private tmp + `sync_all` + `rename`.
#[allow(dead_code)]
pub fn write_txn_atomic(run_dir: &Path, record: &TxnRecord) -> Result<(), String> {
    write_txn_file_atomic(run_dir, TXN_FILENAME, record)
}

/// Deterministic SSOT effective profile state derived from `xr-profile.txn` + `edge-profile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveProfile {
    pub profile: Profile,
    pub state: String,
    pub txn: Option<TxnRecord>,
}

/// Read `<run_dir>/edge-profile` with `O_NOFOLLOW` symlink refusal and Fail-Closed token parsing.
pub fn read_edge_profile(run_dir: &Path) -> Result<Option<Profile>, String> {
    let p = run_dir.join(EDGE_PROFILE_FILENAME);
    match read_file_bounded_no_symlink(&p, MAX_BOUNDED_READ_BYTES) {
        SafeReadOutcome::Missing => Ok(None),
        SafeReadOutcome::Rejected(reason) => Err(format!("read {}: {reason}", p.display())),
        SafeReadOutcome::Ok(content) => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Profile::parse_edge_token(trimmed).map(Some)
            }
        }
    }
}

/// Pure-logic deterministic SSOT effective profile derivation (zero `mtime` race).
///
/// - When `dry_run == true`, prefers isolated `xr-profile.dryrun.txn` if present, otherwise inherits
///   the current live effective profile as the simulation starting point.
/// - When `dry_run == false`, ignores `xr-profile.dryrun.txn` completely, keeps in-flight `BEGIN` /
///   `ROLLING_BACK` txn states visible for recovery, and reconciles terminal txn state with
///   `edge-profile` so external `xr-cgroup2 set_profile` transitions are always observed (`EXTERNAL_SYNC`).
fn txn_active_profile(t: &TxnRecord) -> Profile {
    match t.state {
        TxnState::Committed => t.to,
        TxnState::RolledBack | TxnState::Begin | TxnState::RollingBack => Profile::Mainline24x7,
    }
}

pub fn resolve_effective_profile(
    run_dir: &Path,
    dry_run: bool,
) -> Result<EffectiveProfile, String> {
    if dry_run {
        if let Some(dtxn) = read_txn_file(run_dir, DRYRUN_TXN_FILENAME)? {
            let profile = txn_active_profile(&dtxn);
            return Ok(EffectiveProfile {
                profile,
                state: dtxn.state.as_str().to_string(),
                txn: Some(dtxn),
            });
        }
    }

    let txn = read_txn(run_dir)?;
    if let Some(ref t) = txn {
        if matches!(t.state, TxnState::Begin | TxnState::RollingBack) {
            return Ok(EffectiveProfile {
                profile: Profile::Mainline24x7,
                state: t.state.as_str().to_string(),
                txn,
            });
        }
    }

    let edge = read_edge_profile(run_dir)?;
    match (txn, edge) {
        (None, None) => Ok(EffectiveProfile {
            profile: Profile::Mainline24x7,
            state: "IDLE".to_string(),
            txn: None,
        }),
        (None, Some(edge_p)) => Ok(EffectiveProfile {
            profile: edge_p,
            state: if edge_p == Profile::Mainline24x7 {
                "IDLE".to_string()
            } else {
                "EXTERNAL_SYNC".to_string()
            },
            txn: None,
        }),
        (Some(t), Some(edge_p)) => {
            let txn_active = txn_active_profile(&t);
            if edge_p != txn_active {
                Ok(EffectiveProfile {
                    profile: edge_p,
                    state: "EXTERNAL_SYNC".to_string(),
                    txn: Some(t),
                })
            } else {
                Ok(EffectiveProfile {
                    profile: txn_active,
                    state: t.state.as_str().to_string(),
                    txn: Some(t),
                })
            }
        }
        (Some(t), None) => {
            let txn_active = txn_active_profile(&t);
            Ok(EffectiveProfile {
                profile: txn_active,
                state: t.state.as_str().to_string(),
                txn: Some(t),
            })
        }
    }
}

fn acquire_profile_lock(run_dir: &Path) -> Result<FileLock, String> {
    fs::create_dir_all(run_dir).map_err(|e| format!("mkdir {}: {e}", run_dir.display()))?;
    let lp = lock_path(run_dir);
    let s = lp
        .to_str()
        .ok_or_else(|| format!("non-UTF8 lock path {}", lp.display()))?;
    match FileLock::try_lock_exclusive(s) {
        Ok(lock) => Ok(lock),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(format!(
            "EBUSY: profile lock {} is already held by another switch",
            lp.display()
        )),
        Err(e) => Err(format!("lock {}: {e}", lp.display())),
    }
}

/// Abstract hardware/sysfs backend for the 5-step atomic switch engine (zero `fork`).
pub trait ProfileBackend {
    fn current_profile(&self) -> Result<Profile, String>;
    fn quiesce(&mut self, timeout_ms: u64) -> Result<(), String>;
    fn release_quiesce(&mut self) -> Result<(), String>;
    fn zero_dp_arena_s2_s3(&mut self, timeout_ms: u64) -> Result<(), String>;
    fn verify_s5_zero(&self) -> Result<(), String>;
    /// Check only debugfs S5 readback nodes (`/sys/kernel/debug/airoha_npu/dp_arena_s5` raw bytes
    /// or legacy `/sys/kernel/debug/xr1710g_dp_arena_s5_bytes`). Returns `Ok(Some(status))` when a
    /// debugfs S5 node exists and is verified zero, `Ok(None)` when absent, or `Err` on corruption.
    fn verify_s5_debugfs_only(&self) -> Result<Option<S5VerificationStatus>, String> {
        self.verify_s5_zero()
            .map(|()| Some(S5VerificationStatus::ByteVerifiedZero))
    }
    fn apply_profile_limits(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn verify_invariants(&self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn arm_watchdog(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn restore_mainline_watchdog(&mut self) -> Result<(), String>;
    /// Release orphan HW_MUTEX slots matching `owner_pid` (MUST never touch slot 30 or 0..7).
    fn release_orphan_hw_mutex(&mut self, owner_pid: u32) -> Result<(), String>;
    fn set_active_profile(&mut self, target: Profile) -> Result<(), String>;
    /// Return `true` if this backend is executing a `--dry-run` simulation (isolates live txn/state).
    fn is_dry_run(&self) -> bool {
        false
    }
}

const QUIESCE_STATE_FILENAME: &str = "xr-profile.quiesce";
const WATCHDOG_STATE_FILENAME: &str = "xr-profile.watchdog";
const RECOVERY_STATE_FILENAME: &str = "xr-profile.recovery";
const EDGE_PROFILE_FILENAME: &str = "edge-profile";

/// Production pure-Rust sysroot / device backend for the 5-step atomic switch engine.
/// Zero `fork`, zero Flash writes (only tmpfs state in `run_dir` + kernel sysfs/cgroup2 + ABI v2 ioctl).
pub struct SysrootProfileBackend {
    run_dir: PathBuf,
    sysroot: Option<PathBuf>,
    dry_run: bool,
    active: Profile,
    init_err: Option<String>,
    quiesce_held: bool,
    transport: RefCell<Option<Box<dyn NpuTransport>>>,
    last_zeroed_bytes: u32,
    last_s5_status: Cell<S5VerificationStatus>,
}

impl SysrootProfileBackend {
    pub fn new(run_dir: &Path, sysroot: Option<PathBuf>, dry_run: bool) -> Self {
        let transport: Option<Box<dyn NpuTransport>> = if dry_run {
            None
        } else {
            Some(Box::new(DeviceTransport::new(None, 0)))
        };
        Self::with_optional_transport(run_dir, sysroot, dry_run, transport)
    }

    pub fn with_transport(
        run_dir: &Path,
        sysroot: Option<PathBuf>,
        dry_run: bool,
        transport: Box<dyn NpuTransport>,
    ) -> Self {
        Self::with_optional_transport(run_dir, sysroot, dry_run, Some(transport))
    }

    pub fn with_optional_transport(
        run_dir: &Path,
        sysroot: Option<PathBuf>,
        dry_run: bool,
        transport: Option<Box<dyn NpuTransport>>,
    ) -> Self {
        let (active, init_err) = match resolve_effective_profile(run_dir, dry_run) {
            Ok(eff) => (eff.profile, None),
            Err(e) => {
                // Corrupt/untrusted txn is quarantined by `recover_orphan_txn()`; however an invalid
                // or symlink `edge-profile` MUST fail closed on `current_profile()`.
                let edge_err = read_edge_profile(run_dir).err();
                (Profile::Mainline24x7, edge_err.or_else(|| {
                    if dry_run {
                        Some(e)
                    } else {
                        None
                    }
                }))
            }
        };
        Self {
            run_dir: run_dir.to_path_buf(),
            sysroot,
            dry_run,
            active,
            init_err,
            quiesce_held: false,
            transport: RefCell::new(transport),
            last_zeroed_bytes: 0,
            last_s5_status: Cell::new(if dry_run {
                S5VerificationStatus::DryRunUnverified
            } else {
                S5VerificationStatus::AbiHealthOnlyNoRoDramWindow
            }),
        }
    }

    pub fn last_zeroed_bytes(&self) -> u32 {
        self.last_zeroed_bytes
    }

    #[allow(dead_code)]
    pub fn last_s5_status(&self) -> S5VerificationStatus {
        self.last_s5_status.get()
    }

    fn effective_root(&self) -> &Path {
        self.sysroot.as_deref().unwrap_or_else(|| Path::new("/"))
    }

    fn resolve_edge_cgroup_dir(&self) -> Option<PathBuf> {
        let root = self.effective_root();
        let edge = resolve_under_sysroot(Some(root), "/sys/fs/cgroup/edge.slice");
        if edge.is_dir() {
            return Some(edge);
        }
        let app = resolve_under_sysroot(Some(root), "/sys/fs/cgroup/app.slice");
        if app.is_dir() {
            return Some(app);
        }
        None
    }

    fn verify_nct7802_pwm_auto(&self) -> Result<(), String> {
        let root = self.effective_root();
        let pwm_p = discover_pwm_enable_path(Some(root)).ok_or_else(|| {
            "EPERM: verified nct7802 hwmon pwm1_enable node not found".to_string()
        })?;
        match read_file_bounded_no_symlink(&pwm_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => Err(format!(
                "EPERM: nct7802 pwm1_enable missing at {}",
                pwm_p.display()
            )),
            SafeReadOutcome::Rejected(r) => Err(format!("pwm1_enable untrusted: {r}")),
            SafeReadOutcome::Ok(s) => match s.trim().parse::<u32>() {
                Ok(PWM1_ENABLE_AUTO_REQUIRED) => Ok(()),
                Ok(v) => Err(format!("EPERM: pwm1_enable={v} != 2")),
                Err(_) => Err("EPERM: pwm1_enable unparseable".to_string()),
            },
        }
    }

    fn write_regular_file(&self, p: &Path, value: &str, required: bool) -> Result<(), String> {
        if self.dry_run {
            return Ok(());
        }
        let lmeta = match fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if required {
                    return Err(format!("ENOENT: required node missing: {}", p.display()));
                }
                return Ok(());
            }
            Err(e) => return Err(format!("lstat {}: {e}", p.display())),
        };
        if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
            return Err(format!("refusing to write non-regular/symlink {}", p.display()));
        }
        let mut f = OpenOptions::new()
            .write(true)
            .custom_flags(O_NOFOLLOW)
            .open(p)
            .map_err(|e| format!("open {}: {e}", p.display()))?;
        let fmeta = f
            .metadata()
            .map_err(|e| format!("fstat {}: {e}", p.display()))?;
        if !fmeta.file_type().is_file() || fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino()
        {
            return Err(format!("path changed on open {}", p.display()));
        }
        if let Err(e) = f.set_len(0) {
            if e.kind() != io::ErrorKind::InvalidInput {
                return Err(format!("truncate {}: {e}", p.display()));
            }
        }
        f.write_all(value.as_bytes())
            .map_err(|e| format!("write {}: {e}", p.display()))
    }

    fn has_child_slices(cg: &Path) -> bool {
        ["proxy.slice", "vpn.slice", "dns.slice"]
            .iter()
            .any(|s| cg.join(s).is_dir())
    }

    fn verify_cgroup_node_eq(&self, p: &Path, expected: &str, required: bool) -> Result<(), String> {
        match read_file_bounded_no_symlink(p, 64) {
            SafeReadOutcome::Ok(s) if s.trim() == expected => Ok(()),
            SafeReadOutcome::Ok(s) => Err(format!(
                "EPERM: cgroup2 {}='{}' != '{expected}' at {}",
                p.file_name().and_then(|n| n.to_str()).unwrap_or("node"),
                s.trim(),
                p.display()
            )),
            SafeReadOutcome::Missing => {
                if required {
                    Err(format!("ENOENT: required cgroup2 node missing at {}", p.display()))
                } else {
                    Ok(())
                }
            }
            SafeReadOutcome::Rejected(r) => {
                Err(format!("EPERM: cgroup2 node untrusted at {}: {r}", p.display()))
            }
        }
    }

    /// Refresh `/proc/<pid>/oom_score_adj` for live PIDs in `slice_dir/cgroup.procs`
    /// using pure-Rust `O_NOFOLLOW` writes (zero `fork`). Transiently exited PIDs
    /// (`NotFound`/`ESRCH`) are skipped; symlinks are strictly rejected.
    fn refresh_slice_oom_scores(&self, slice_dir: &Path, score: i32) -> Result<(), String> {
        if self.dry_run {
            return Ok(());
        }
        let procs_p = slice_dir.join("cgroup.procs");
        let content = match read_file_bounded_no_symlink(&procs_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => return Ok(()),
            SafeReadOutcome::Rejected(r) => {
                return Err(format!("EPERM: cgroup.procs untrusted at {}: {r}", procs_p.display()));
            }
            SafeReadOutcome::Ok(c) => c,
        };
        let root = self.effective_root();
        let val = format!("{score}\n");
        for tok in content.split_whitespace() {
            let Ok(pid) = tok.parse::<u32>() else {
                continue;
            };
            if pid == 0 {
                continue;
            }
            let proc_pid_dir = resolve_under_sysroot(Some(root), &format!("/proc/{pid}"));
            match fs::symlink_metadata(&proc_pid_dir) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(format!(
                        "EPERM: refusing symlink proc dir {}",
                        proc_pid_dir.display()
                    ));
                }
                Ok(m) if !m.file_type().is_dir() => continue,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("lstat {}: {e}", proc_pid_dir.display())),
            }
            let adj_p = proc_pid_dir.join("oom_score_adj");
            let lmeta = match fs::symlink_metadata(&adj_p) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("lstat {}: {e}", adj_p.display())),
            };
            if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
                return Err(format!(
                    "EPERM: refusing to write non-regular/symlink {}",
                    adj_p.display()
                ));
            }
            let mut f = match OpenOptions::new()
                .write(true)
                .custom_flags(O_NOFOLLOW)
                .open(&adj_p)
            {
                Ok(f) => f,
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(3 /* ESRCH */) =>
                {
                    continue
                }
                Err(e) => return Err(format!("open {}: {e}", adj_p.display())),
            };
            let fmeta = match f.metadata() {
                Ok(m) => m,
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(3 /* ESRCH */) =>
                {
                    continue
                }
                Err(e) => return Err(format!("fstat {}: {e}", adj_p.display())),
            };
            if !fmeta.file_type().is_file()
                || fmeta.dev() != lmeta.dev()
                || fmeta.ino() != lmeta.ino()
            {
                return Err(format!("EPERM: path changed on open {}", adj_p.display()));
            }
            if let Err(e) = f.set_len(0) {
                if e.kind() != io::ErrorKind::InvalidInput
                    && e.kind() != io::ErrorKind::NotFound
                    && e.raw_os_error() != Some(3 /* ESRCH */)
                {
                    return Err(format!("truncate {}: {e}", adj_p.display()));
                }
            }
            if let Err(e) = f.write_all(val.as_bytes()) {
                if e.kind() == io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(3 /* ESRCH */)
                {
                    continue;
                }
                return Err(format!("write {}: {e}", adj_p.display()));
            }
        }
        Ok(())
    }
}

impl ProfileBackend for SysrootProfileBackend {
    fn current_profile(&self) -> Result<Profile, String> {
        if let Some(ref err) = self.init_err {
            return Err(err.clone());
        }
        Ok(self.active)
    }

    fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    fn quiesce(&mut self, timeout_ms: u64) -> Result<(), String> {
        if !self.dry_run {
            let Some(cg) = self.resolve_edge_cgroup_dir() else {
                return Err(
                    "ENOENT: required cgroup2 edge.slice/app.slice directory missing; start xr-cgroup2 first"
                        .to_string(),
                );
            };
            let freeze_p = cg.join("cgroup.freeze");
            self.write_regular_file(&freeze_p, "1\n", true)?;
            self.quiesce_held = true;
            let events_p = cg.join("cgroup.events");
            let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
            loop {
                match read_file_bounded_no_symlink(&events_p, MAX_BOUNDED_READ_BYTES) {
                    SafeReadOutcome::Ok(ev) => {
                        let frozen_ok = ev.lines().any(|line| {
                            let mut it = line.split_whitespace();
                            it.next() == Some("frozen") && it.next() == Some("1")
                        });
                        if frozen_ok {
                            break;
                        }
                    }
                    SafeReadOutcome::Missing => {
                        // Mock/minimal sysroot without cgroup.events: verify cgroup.freeze readback == "1".
                        match read_file_bounded_no_symlink(&freeze_p, 64) {
                            SafeReadOutcome::Ok(v) if v.trim() == "1" => break,
                            SafeReadOutcome::Ok(v) => {
                                return Err(format!(
                                    "EIO: cgroup.freeze readback '{}' != '1' at {}",
                                    v.trim(),
                                    freeze_p.display()
                                ));
                            }
                            SafeReadOutcome::Missing => {
                                return Err(format!(
                                    "ENOENT: cgroup.freeze vanished at {}",
                                    freeze_p.display()
                                ));
                            }
                            SafeReadOutcome::Rejected(r) => {
                                return Err(format!("EPERM: cgroup.freeze untrusted: {r}"));
                            }
                        }
                    }
                    SafeReadOutcome::Rejected(r) => {
                        return Err(format!("EPERM: cgroup.events untrusted: {r}"));
                    }
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "ETIMEDOUT: cgroup2 slice {} did not reach frozen=1 within {} ms",
                        cg.display(),
                        timeout_ms
                    ));
                }
                thread::sleep(Duration::from_millis(2));
            }
            let body = format!(
                "held=1 owner_pid={} ts_ms={}\n",
                std::process::id(),
                now_ms()
            );
            write_atomic_private(&self.run_dir, QUIESCE_STATE_FILENAME, &body)?;
        } else {
            self.quiesce_held = true;
        }
        Ok(())
    }

    fn release_quiesce(&mut self) -> Result<(), String> {
        if !self.dry_run {
            let mut first_err: Option<String> = None;
            if let Some(cg) = self.resolve_edge_cgroup_dir() {
                if let Err(e) = self.write_regular_file(&cg.join("cgroup.freeze"), "0\n", true) {
                    first_err = Some(format!("unfreeze {}: {e}", cg.display()));
                }
            }
            let qp = self.run_dir.join(QUIESCE_STATE_FILENAME);
            if let Err(e) = fs::remove_file(&qp) {
                if e.kind() != io::ErrorKind::NotFound && first_err.is_none() {
                    first_err = Some(format!("remove {}: {e}", qp.display()));
                }
            }
            if let Some(e) = first_err {
                return Err(e);
            }
        }
        self.quiesce_held = false;
        Ok(())
    }

    fn zero_dp_arena_s2_s3(&mut self, _timeout_ms: u64) -> Result<(), String> {
        if self.dry_run {
            self.last_zeroed_bytes = 0;
            return Ok(());
        }
        let mut guard = self.transport.borrow_mut();
        let Some(ref mut t) = *guard else {
            self.last_zeroed_bytes = 0;
            return Err(
                "EIO: DP_Arena S2+S3 zero-out requires an active ABI v2 NPU transport".to_string(),
            );
        };
        let n = zero_dp_arena_s2_s3(t.as_mut())?;
        if n != LAB_BENCH_S2_S3_BYTES {
            self.last_zeroed_bytes = n;
            return Err(format!(
                "incomplete DP_Arena S2+S3 zero-out: {n} != {LAB_BENCH_S2_S3_BYTES}"
            ));
        }
        self.last_zeroed_bytes = n;
        Ok(())
    }

    fn verify_s5_debugfs_only(&self) -> Result<Option<S5VerificationStatus>, String> {
        let root = self.effective_root();
        // 1. Prefer real 128 KiB raw S5 byte readback if kernel debugfs exposes it.
        let raw_p = resolve_under_sysroot(Some(root), "/sys/kernel/debug/airoha_npu/dp_arena_s5");
        match read_bytes_bounded_no_symlink(&raw_p, DP_ARENA_S5_BYTES as usize) {
            Ok(Some(bytes)) => {
                let _ = verify_s5_guard_bytes(&bytes)?;
                self.last_s5_status.set(S5VerificationStatus::ByteVerifiedZero);
                return Ok(Some(S5VerificationStatus::ByteVerifiedZero));
            }
            Err(r) => return Err(format!("S5 raw debugfs check rejected: {r}")),
            Ok(None) => {}
        }
        // 2. Legacy decimal counter node MUST NOT masquerade as byte-level S5 verification.
        //    Only reject symlink/untrusted/non-zero/unparseable nodes; otherwise return Ok(None)
        //    so callers truthfully report unverified/ABI-health-only status.
        let p = resolve_under_sysroot(Some(root), "/sys/kernel/debug/xr1710g_dp_arena_s5_bytes");
        match read_file_bounded_no_symlink(&p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => Ok(None),
            SafeReadOutcome::Rejected(r) => Err(format!("S5 check rejected: {r}")),
            SafeReadOutcome::Ok(s) => match s.trim().parse::<u32>() {
                Ok(DP_ARENA_S5_GUARD_REQUIRED_BYTES) => Ok(None),
                Ok(n) => Err(format!("S5 guard band non-zero ({n} B)")),
                Err(_) => Err("S5 guard band unparseable".to_string()),
            },
        }
    }

    fn verify_s5_zero(&self) -> Result<(), String> {
        let debugfs_status = self.verify_s5_debugfs_only()?;

        let mut guard = self.transport.borrow_mut();
        if let Some(ref mut t) = *guard {
            let transport_status = probe_dp_arena_s5_or_inactive(t.as_mut())?;
            self.last_s5_status
                .set(debugfs_status.unwrap_or(transport_status));
            return Ok(());
        }

        if let Some(st) = debugfs_status {
            self.last_s5_status.set(st);
            Ok(())
        } else if self.dry_run {
            self.last_s5_status.set(S5VerificationStatus::DryRunUnverified);
            Ok(())
        } else {
            Err(
                "EIO: S5 guard moat verification failed closed (no debugfs S5 node and no NPU transport)"
                    .to_string(),
            )
        }
    }

    fn apply_profile_limits(&mut self, target: Profile, _timeout_ms: u64) -> Result<(), String> {
        let (min_khz, max_khz) = target.cpufreq_target_khz();
        if max_khz > CPUFREQ_MAINLINE_MAX_KHZ {
            return Err(format!("cpufreq max {max_khz} exceeds 1350000 kHz"));
        }
        // Fail closed on missing cpufreq nodes for live non-Mainline targets.
        let cpufreq_required = !self.dry_run && target != Profile::Mainline24x7;
        let root = self.effective_root().to_path_buf();
        self.write_regular_file(
            &resolve_under_sysroot(
                Some(&root),
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor",
            ),
            &format!("{}\n", target.cpufreq_governor()),
            cpufreq_required,
        )?;
        self.write_regular_file(
            &resolve_under_sysroot(
                Some(&root),
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq",
            ),
            &format!("{min_khz}\n"),
            cpufreq_required,
        )?;
        self.write_regular_file(
            &resolve_under_sysroot(
                Some(&root),
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq",
            ),
            &format!("{max_khz}\n"),
            cpufreq_required,
        )?;
        let (mem_high, mem_max) = target.edge_slice_budget();
        let cpu_max = target.edge_slice_cpu_max();
        let child_budgets = target.edge_child_slice_budgets();
        // M2: Fail closed on missing cgroup2 slice/nodes for ALL live non-Mainline targets
        // (VPN-EDGE, ULTRA-IDLE, LAB-BENCH).
        let cg_required = !self.dry_run && target != Profile::Mainline24x7;
        if let Some(cg) = self.resolve_edge_cgroup_dir() {
            let has_children = Self::has_child_slices(&cg);
            // Safe write ordering prevents transient parent/child cgroup2 quota inversion:
            // - Relaxing (VpnEdge): widen parent (max -> high -> cpu.max) BEFORE children (max -> high).
            // - Tightening (Mainline/UltraIdle/LabBench): tighten children (high -> max) BEFORE parent (high -> max -> cpu.max).
            if target == Profile::VpnEdge {
                self.write_regular_file(&cg.join("memory.max"), &format!("{mem_max}\n"), cg_required)?;
                self.write_regular_file(&cg.join("memory.high"), &format!("{mem_high}\n"), cg_required)?;
                self.write_regular_file(&cg.join("cpu.max"), &format!("{cpu_max}\n"), cg_required)?;
                if has_children {
                    for (child, ch_high, ch_max) in child_budgets {
                        let cdir = cg.join(child);
                        self.write_regular_file(&cdir.join("memory.max"), &format!("{ch_max}\n"), cg_required)?;
                        self.write_regular_file(&cdir.join("memory.high"), &format!("{ch_high}\n"), cg_required)?;
                    }
                }
            } else {
                if has_children {
                    for (child, ch_high, ch_max) in child_budgets {
                        let cdir = cg.join(child);
                        self.write_regular_file(&cdir.join("memory.high"), &format!("{ch_high}\n"), cg_required)?;
                        self.write_regular_file(&cdir.join("memory.max"), &format!("{ch_max}\n"), cg_required)?;
                    }
                }
                self.write_regular_file(&cg.join("memory.high"), &format!("{mem_high}\n"), cg_required)?;
                self.write_regular_file(&cg.join("memory.max"), &format!("{mem_max}\n"), cg_required)?;
                self.write_regular_file(&cg.join("cpu.max"), &format!("{cpu_max}\n"), cg_required)?;
            }
            if !self.dry_run {
                let cg_root = resolve_under_sysroot(Some(&root), "/sys/fs/cgroup");
                self.refresh_slice_oom_scores(&cg_root.join("ctl.slice"), OOM_CTL_NPUD)?;
                if has_children {
                    self.refresh_slice_oom_scores(&cg.join("proxy.slice"), OOM_EDGE_SVC)?;
                    self.refresh_slice_oom_scores(&cg.join("vpn.slice"), OOM_EDGE_SVC)?;
                    self.refresh_slice_oom_scores(&cg.join("dns.slice"), OOM_EDGE_DNS)?;
                }
            }
        } else if cg_required {
            return Err(format!(
                "ENOENT: required cgroup2 edge.slice/app.slice directory missing for {} (start xr-cgroup2 first)",
                target.as_str()
            ));
        }
        if !self.dry_run {
            write_atomic_private(
                &self.run_dir,
                EDGE_PROFILE_FILENAME,
                &format!("{}\n", target.canonical_edge_profile()),
            )?;
        }
        Ok(())
    }

    fn verify_invariants(&self, target: Profile, _timeout_ms: u64) -> Result<(), String> {
        // Mainline24x7 is the safe retreat target: do not block rollback on missing mock/sysfs,
        // but when live cgroup2 memory.max exists, verify parent (and existing children) actually tightened.
        if target == Profile::Mainline24x7 {
            if !self.dry_run {
                if let Some(cg) = self.resolve_edge_cgroup_dir() {
                    let mem_max_p = cg.join("memory.max");
                    if fs::symlink_metadata(&mem_max_p).is_ok() {
                        let (exp_high, exp_max) = target.edge_slice_budget();
                        self.verify_cgroup_node_eq(
                            &cg.join("memory.high"),
                            &exp_high.to_string(),
                            false,
                        )?;
                        self.verify_cgroup_node_eq(&mem_max_p, &exp_max.to_string(), true)?;
                        self.verify_cgroup_node_eq(
                            &cg.join("cpu.max"),
                            target.edge_slice_cpu_max(),
                            false,
                        )?;
                        if Self::has_child_slices(&cg) {
                            for (child, ch_high, ch_max) in target.edge_child_slice_budgets() {
                                let cdir = cg.join(child);
                                if cdir.is_dir() {
                                    self.verify_cgroup_node_eq(
                                        &cdir.join("memory.high"),
                                        &ch_high.to_string(),
                                        false,
                                    )?;
                                    self.verify_cgroup_node_eq(
                                        &cdir.join("memory.max"),
                                        &ch_max.to_string(),
                                        false,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
            return Ok(());
        }
        self.verify_nct7802_pwm_auto()?;
        let root = self.effective_root();
        // Verify cpufreq caps readback on live non-Mainline targets.
        if !self.dry_run {
            let max_p = resolve_under_sysroot(
                Some(root),
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq",
            );
            match read_file_bounded_no_symlink(&max_p, 64) {
                SafeReadOutcome::Missing => {
                    return Err(format!("ENOENT: scaling_max_freq missing at {}", max_p.display()));
                }
                SafeReadOutcome::Rejected(r) => {
                    return Err(format!("EPERM: scaling_max_freq untrusted: {r}"));
                }
                SafeReadOutcome::Ok(s) => match s.trim().parse::<u32>() {
                    Ok(v) if v <= target.cpufreq_target_khz().1 => {}
                    Ok(v) => {
                        return Err(format!(
                            "EPERM: scaling_max_freq={v} > {} kHz",
                            target.cpufreq_target_khz().1
                        ));
                    }
                    Err(_) => return Err("EIO: scaling_max_freq unparseable".to_string()),
                },
            }
            let gov_p = resolve_under_sysroot(
                Some(root),
                "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor",
            );
            match read_file_bounded_no_symlink(&gov_p, 64) {
                SafeReadOutcome::Ok(s) if s.trim() == target.cpufreq_governor() => {}
                SafeReadOutcome::Ok(s) => {
                    return Err(format!(
                        "EPERM: scaling_governor='{}' != '{}'",
                        s.trim(),
                        target.cpufreq_governor()
                    ));
                }
                SafeReadOutcome::Missing => {
                    return Err(format!("ENOENT: scaling_governor missing at {}", gov_p.display()));
                }
                SafeReadOutcome::Rejected(r) => {
                    return Err(format!("EPERM: scaling_governor untrusted: {r}"));
                }
            }
            // M2: Read back cgroup2 parent & nested child slice quotas on live non-Mainline targets.
            let Some(cg) = self.resolve_edge_cgroup_dir() else {
                return Err(format!(
                    "ENOENT: required cgroup2 edge.slice/app.slice directory missing during verify for {}",
                    target.as_str()
                ));
            };
            let (exp_mem_high, exp_mem_max) = target.edge_slice_budget();
            let exp_cpu_max = target.edge_slice_cpu_max();
            self.verify_cgroup_node_eq(&cg.join("memory.high"), &exp_mem_high.to_string(), true)?;
            self.verify_cgroup_node_eq(&cg.join("memory.max"), &exp_mem_max.to_string(), true)?;
            self.verify_cgroup_node_eq(&cg.join("cpu.max"), exp_cpu_max, true)?;
            if Self::has_child_slices(&cg) {
                for (child, ch_high, ch_max) in target.edge_child_slice_budgets() {
                    let cdir = cg.join(child);
                    self.verify_cgroup_node_eq(
                        &cdir.join("memory.high"),
                        &ch_high.to_string(),
                        true,
                    )?;
                    self.verify_cgroup_node_eq(
                        &cdir.join("memory.max"),
                        &ch_max.to_string(),
                        true,
                    )?;
                }
            }
        }
        let aspm_p = resolve_under_sysroot(Some(root), "/sys/module/pcie_aspm/parameters/policy");
        match read_file_bounded_no_symlink(&aspm_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => {}
            SafeReadOutcome::Rejected(r) => return Err(format!("aspm policy untrusted: {r}")),
            SafeReadOutcome::Ok(s) => {
                if active_aspm_policy(&s) != Some("performance") {
                    return Err("pcie_aspm policy is not [performance]".to_string());
                }
            }
        }
        let xr_exp_p = resolve_under_sysroot(Some(root), "/etc/config/xr_exp");
        match read_file_bounded_no_symlink(&xr_exp_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => {}
            SafeReadOutcome::Rejected(r) => return Err(format!("xr_exp untrusted: {r}")),
            SafeReadOutcome::Ok(s) => {
                let (_cnt, non_zero) = check_all_15_xr_exp_options(&s);
                if !non_zero.is_empty() {
                    return Err(format!(
                        "EPERM: xr_exp experimental gate violation: {}",
                        non_zero.join(",")
                    ));
                }
            }
        }
        let cmdline_p = resolve_under_sysroot(Some(root), "/proc/cmdline");
        match read_file_bounded_no_symlink(&cmdline_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => {}
            SafeReadOutcome::Rejected(r) => return Err(format!("cmdline untrusted: {r}")),
            SafeReadOutcome::Ok(s) => {
                let (aspm_on, night_min_on) = parse_cmdline_night_flags(&s);
                let (micro_orch_on, clk_dvfs_on, therm_dvfs_on) = parse_cmdline_npu_flags(&s);
                let (ul_ofdma_on, ul_mimo_on) = parse_cmdline_muru_flags(&s);
                if aspm_on
                    || night_min_on
                    || micro_orch_on
                    || clk_dvfs_on
                    || therm_dvfs_on
                    || ul_ofdma_on
                    || ul_mimo_on
                {
                    return Err("EPERM: /proc/cmdline xr_exp experimental override active".to_string());
                }
            }
        }
        let sysfs_muru_findings = check_sysfs_muru_params(Some(root));
        if !sysfs_muru_findings.is_empty() {
            return Err(format!(
                "EPERM: mt7996e muru sysfs experimental override active: {}",
                sysfs_muru_findings.join(",")
            ));
        }
        Ok(())
    }

    /// Re-verify `nct7802 pwm1_enable == 2` and persist `0600` `xr-profile.watchdog`
    /// in tmpfs for thermal-retreat and monitoring audit (no kernel watchdog ioctl claimed).
    fn arm_watchdog(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String> {
        if !self.dry_run {
            self.verify_nct7802_pwm_auto()?;
            let body = format!(
                "profile={} state=armed pwm1_enable=2 timeout_ms={} ts_ms={}\n",
                target.as_str(),
                timeout_ms,
                now_ms()
            );
            write_atomic_private(&self.run_dir, WATCHDOG_STATE_FILENAME, &body)?;
        }
        Ok(())
    }

    /// Persist `0600` `xr-profile.watchdog` back to `MAINLINE-24X7` state for monitoring audit.
    fn restore_mainline_watchdog(&mut self) -> Result<(), String> {
        if !self.dry_run {
            let body = format!(
                "profile=MAINLINE-24X7 state=mainline ts_ms={}\n",
                now_ms()
            );
            write_atomic_private(&self.run_dir, WATCHDOG_STATE_FILENAME, &body)?;
        }
        Ok(())
    }

    fn release_orphan_hw_mutex(&mut self, owner_pid: u32) -> Result<(), String> {
        if !self.dry_run {
            if let Some(cg) = self.resolve_edge_cgroup_dir() {
                self.write_regular_file(&cg.join("cgroup.freeze"), "0\n", true)?;
            }
            let qp = self.run_dir.join(QUIESCE_STATE_FILENAME);
            if let Err(e) = fs::remove_file(&qp) {
                if e.kind() != io::ErrorKind::NotFound {
                    return Err(format!("remove {}: {e}", qp.display()));
                }
            }
            let body = format!(
                "released_owner_pid={owner_pid} slots_untouched=0..7,30 ts_ms={}\n",
                now_ms()
            );
            write_atomic_private(&self.run_dir, RECOVERY_STATE_FILENAME, &body)?;
        }
        Ok(())
    }

    fn set_active_profile(&mut self, target: Profile) -> Result<(), String> {
        self.active = target;
        self.init_err = None;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchOutcome {
    NoOp(Profile),
    Committed {
        txn_id: u64,
        from: Profile,
        to: Profile,
    },
}

/// Execute idempotent reverse-order rollback back to `MAINLINE-24X7` (`S3-04 §1.4`).
pub fn rollback_to_mainline<F>(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    txn: &mut TxnRecord,
    failed_step: u8,
    mut sleep_fn: F,
) -> Result<(), String>
where
    F: FnMut(Duration),
{
    let dry_run = backend.is_dry_run();
    let txn_file = txn_filename(dry_run);

    // Step 1: Idempotent fast-exit if already rolled back to MAINLINE-24X7.
    if txn.state == TxnState::RolledBack
        && backend.current_profile() == Ok(Profile::Mainline24x7)
    {
        let _ = backend.release_quiesce();
        return Ok(());
    }

    // Step 2: Persist ROLLING_BACK state while preserving `failed_step` for forensics.
    txn.state = TxnState::RollingBack;
    txn.step = failed_step;
    txn.ts_ms = now_ms();
    let _ = write_txn_file_atomic(run_dir, txn_file, txn);

    // If rollback exited before Step 3 (e.g. failed_step == 2 or orphan recovery) while an
    // external non-mainline `edge-profile` already existed, restore MAINLINE cgroup/sysfs limits
    // inside the retry loop so N4 verify_invariants(Mainline24x7) and `edge-profile` stay coherent.
    let external_non_mainline_edge = !dry_run
        && failed_step < 3
        && matches!(read_edge_profile(run_dir), Ok(Some(p)) if p != Profile::Mainline24x7);

    // Steps 3 & 4: Reverse undo with bounded 3-attempt exponential backoff (200/500/1000 ms).
    let mut last_err = None;
    for attempt in 0..=ROLLBACK_BACKOFF_MS.len() {
        let mut errs = Vec::new();
        if failed_step >= 5 {
            if let Err(e) = backend.restore_mainline_watchdog() {
                errs.push(format!("restore_watchdog: {e}"));
            }
        }
        if failed_step >= 3 || external_non_mainline_edge {
            if let Err(e) = backend.apply_profile_limits(Profile::Mainline24x7, T_ASSIGN_MS) {
                errs.push(format!("restore_limits: {e}"));
            }
        }
        // Only repeat DP_Arena S2+S3 zero & S5 verify during rollback when we actually left
        // MAINLINE-24X7 or progressed past Step 2. If Step 2 itself failed while still in
        // MAINLINE-24X7, retrying the same failing Step 2 check would permanently wedge
        // xr-profile.txn in ROLLING_BACK even though no non-Mainline limits were applied.
        if failed_step >= 3 || (failed_step >= 2 && txn.from != Profile::Mainline24x7) {
            if let Err(e) = backend.zero_dp_arena_s2_s3(T_ZERO_MS) {
                errs.push(format!("zero_s2_s3: {e}"));
            }
            if let Err(e) = backend.verify_s5_zero() {
                errs.push(format!("verify_s5: {e}"));
            }
        }
        if failed_step >= 1 {
            if let Err(e) = backend.release_orphan_hw_mutex(txn.owner_pid) {
                errs.push(format!("release_hw_mutex: {e}"));
            }
        }
        if errs.is_empty() {
            if let Err(e) = backend.verify_invariants(Profile::Mainline24x7, T_VERIFY_MS) {
                errs.push(format!("verify_invariants: {e}"));
            }
        }
        if errs.is_empty() {
            if let Err(e) = backend.set_active_profile(Profile::Mainline24x7) {
                errs.push(format!("set_active_profile: {e}"));
            }
        }

        if errs.is_empty() {
            last_err = None;
            break;
        }
        last_err = Some(errs.join("; "));
        if attempt < ROLLBACK_BACKOFF_MS.len() {
            sleep_fn(Duration::from_millis(ROLLBACK_BACKOFF_MS[attempt]));
        }
    }

    // Step 6 (try-finally): Always release QUIESCE gate idempotently.
    let _ = backend.release_quiesce();

    if let Some(err) = last_err {
        return Err(format!(
            "rollback_to_mainline failed after retries (txn_id={}, step={failed_step}): {err}",
            txn.txn_id
        ));
    }

    // Ensure live `edge-profile` is synchronized with rolled-back MAINLINE-24X7 state even for
    // mock backends whose `apply_profile_limits` does not write `edge-profile`.
    if external_non_mainline_edge {
        write_atomic_private(
            run_dir,
            EDGE_PROFILE_FILENAME,
            &format!("{}\n", Profile::Mainline24x7.canonical_edge_profile()),
        )?;
    }

    // Step 5: Persist ROLLED_BACK terminal state.
    txn.state = TxnState::RolledBack;
    txn.ts_ms = now_ms();
    write_txn_file_atomic(run_dir, txn_file, txn)?;
    Ok(())
}

/// Recover an interrupted `BEGIN` or `ROLLING_BACK` orphan transaction (e.g. after `SIGKILL`),
/// or quarantine a corrupt/truncated transaction file and roll back safely to `MAINLINE-24X7`.
pub fn recover_orphan_txn<F>(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    sleep_fn: F,
) -> Result<bool, String>
where
    F: FnMut(Duration),
{
    let txn_file = txn_filename(backend.is_dry_run());
    let mut txn = match read_txn_file(run_dir, txn_file) {
        Ok(Some(t)) => t,
        Ok(None) => return Ok(false),
        Err(parse_err) => {
            let quarantined = quarantine_corrupt_txn_file(run_dir, txn_file)?;
            let q_desc = quarantined
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "missing".to_string());
            eprintln!(
                "xr-profile: quarantined corrupt txn ({parse_err}) -> {q_desc}; rolling back to MAINLINE-24X7"
            );
            let mut synth = TxnRecord {
                txn_id: 0,
                owner_pid: 0,
                from: Profile::Mainline24x7,
                to: Profile::Mainline24x7,
                step: 5,
                state: TxnState::RollingBack,
                ts_ms: now_ms(),
            };
            rollback_to_mainline(run_dir, backend, &mut synth, 5, sleep_fn)?;
            return Ok(true);
        }
    };
    if matches!(txn.state, TxnState::Begin | TxnState::RollingBack) {
        let failed_step = txn.step;
        rollback_to_mainline(run_dir, backend, &mut txn, failed_step, sleep_fn)?;
        return Ok(true);
    }
    Ok(false)
}

fn finish_commit(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    txn: &mut TxnRecord,
) -> Result<(), String> {
    let dry_run = backend.is_dry_run();
    let txn_file = txn_filename(dry_run);
    txn.state = TxnState::Committed;
    txn.ts_ms = now_ms();
    let write_res = write_txn_file_atomic(run_dir, txn_file, txn);
    let release_res = backend.release_quiesce();
    if write_res.is_ok() && !dry_run {
        let _ = fs::remove_file(run_dir.join(DRYRUN_TXN_FILENAME));
    }
    write_res.and(release_res)
}

/// Execute the full 5-step atomic Profile switch with exclusive tmpfs lock & orphan recovery.
pub fn switch_profile(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    target: Profile,
) -> Result<SwitchOutcome, String> {
    switch_profile_with_sleeper(run_dir, backend, target, |d| thread::sleep(d))
}

pub fn switch_profile_with_sleeper<F>(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    target: Profile,
    mut sleep_fn: F,
) -> Result<SwitchOutcome, String>
where
    F: FnMut(Duration),
{
    let _lock = acquire_profile_lock(run_dir)?;
    let txn_file = txn_filename(backend.is_dry_run());

    // Recover any orphan transaction left by a previous SIGKILL before accepting new work.
    let _ = recover_orphan_txn(run_dir, backend, &mut sleep_fn)?;

    let prev_txn_id = read_txn_file(run_dir, txn_file)?.map(|t| t.txn_id).unwrap_or(0);
    let from = backend.current_profile()?;

    if from == target {
        return Ok(SwitchOutcome::NoOp(from));
    }
    if !is_legal_transition(from, target) {
        return Err(format!(
            "EINVAL: illegal direct transition {} -> {} (must route via MAINLINE-24X7)",
            from.as_str(),
            target.as_str()
        ));
    }

    let mut txn = TxnRecord {
        txn_id: prev_txn_id.saturating_add(1),
        owner_pid: std::process::id(),
        from,
        to: target,
        step: 1,
        state: TxnState::Begin,
        ts_ms: now_ms(),
    };
    write_txn_file_atomic(run_dir, txn_file, &txn)?;

    // Step 1: Quiesce (timeout MUST reject with ETIMEDOUT and preserve `from`; preserve explicit errno prefixes).
    if let Err(e) = backend.quiesce(T_QUIESCE_MS) {
        let _ = backend.release_quiesce();
        txn.state = TxnState::RolledBack;
        txn.ts_ms = now_ms();
        let _ = write_txn_file_atomic(run_dir, txn_file, &txn);
        let has_errno_prefix = e.starts_with("ENOENT:")
            || e.starts_with("EPERM:")
            || e.starts_with("EIO:")
            || e.starts_with("ETIMEDOUT:");
        if has_errno_prefix {
            return Err(format!("step 1 quiesce failed: {e}"));
        }
        return Err(format!("ETIMEDOUT: step 1 quiesce failed: {e}"));
    }

    // Step 2: Zero DP_Arena S2/S3 (256 KiB) and verify S5 guard band (128 KiB == 0 B).
    txn.step = 2;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_file_atomic(run_dir, txn_file, &txn)
        .and_then(|()| backend.zero_dp_arena_s2_s3(T_ZERO_MS))
        .and_then(|()| backend.verify_s5_zero())
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 2, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 2 zero-out failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 2 zero-out failed: {e}; {rbe}"),
        });
    }

    // Step 3: Apply cgroup2 parent+child slice quotas, oom_score_adj, CPUFreq policy, and edge-profile persistence
    // (CPU2/CPU3 static affinity is pinned by xr-cgroup2/qdma-irq-affinity; NPU Bank A/B is not rewritten on this path).
    txn.step = 3;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_file_atomic(run_dir, txn_file, &txn)
        .and_then(|()| backend.apply_profile_limits(target, T_ASSIGN_MS))
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 3, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 3 re-assign failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 3 re-assign failed: {e}; {rbe}"),
        });
    }

    // Step 4: Readback verify invariants (pwm1_enable==2, cpufreq caps, parent+child cgroup2 quotas, ASPM/xr_exp/cmdline).
    txn.step = 4;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_file_atomic(run_dir, txn_file, &txn)
        .and_then(|()| backend.verify_invariants(target, T_VERIFY_MS))
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 4, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 4 verify failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 4 verify failed: {e}; {rbe}"),
        });
    }

    // Step 5: Re-verify nct7802 pwm1_enable==2 and persist 0600 xr-profile.watchdog state for thermal-retreat audit.
    txn.step = 5;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_file_atomic(run_dir, txn_file, &txn)
        .and_then(|()| backend.arm_watchdog(target, T_ARM_MS))
        .and_then(|()| backend.set_active_profile(target))
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 5, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 5 arm watchdog failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 5 arm watchdog failed: {e}; {rbe}"),
        });
    }

    // Commit and ALWAYS release QUIESCE gate even if txn write fails; `_lock` drops automatically.
    finish_commit(run_dir, backend, &mut txn)?;
    Ok(SwitchOutcome::Committed {
        txn_id: txn.txn_id,
        from,
        to: target,
    })
}

/// Parsed cgroup v2 `memory.events` counters (no PSI/Swap required).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MemoryEvents {
    pub low: u64,
    pub high: u64,
    pub max: u64,
    pub oom: u64,
    pub oom_kill: u64,
}

pub fn parse_memory_events(text: &str) -> MemoryEvents {
    let mut ev = MemoryEvents::default();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let (Some(k), Some(v_str)) = (it.next(), it.next()) else {
            continue;
        };
        let Ok(v) = v_str.parse::<u64>() else {
            continue;
        };
        match k {
            "low" => ev.low = v,
            "high" => ev.high = v,
            "max" => ev.max = v,
            "oom" => ev.oom = v,
            "oom_kill" => ev.oom_kill = v,
            _ => {}
        }
    }
    ev
}

/// Zero-polling wait for cgroup v2 `memory.events` notification via `epoll(EPOLLPRI)`.
pub fn wait_memory_events(path: &Path, timeout_ms: i32) -> Result<bool, String> {
    let s = path
        .to_str()
        .ok_or_else(|| format!("non-UTF8 memory.events path {}", path.display()))?;
    let watcher = MemoryEventsWatcher::open(s).map_err(|e| format!("watch {s}: {e}"))?;
    watcher
        .wait_event(timeout_ms)
        .map_err(|e| format!("epoll_wait {s}: {e}"))
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_str_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&json_escape(item));
    }
    out.push(']');
    out
}

fn run_status(run_dir: &Path, rest: &[String]) -> Result<(), String> {
    let mut json = false;
    for arg in &rest[1..] {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(format!("unknown status option: {other}")),
        }
    }
    // Validate `edge-profile` Fail-Closed first so invalid/symlink `edge-profile` never falls back to MAINLINE.
    let _ = read_edge_profile(run_dir)?;
    if let Err(e) = read_txn(run_dir) {
        if json {
            println!(
                "{{\"profile\":\"MAINLINE-24X7\",\"state\":\"CORRUPT_TXN\",\"run_dir\":{},\"detail\":{}}}",
                json_escape(&run_dir.display().to_string()),
                json_escape(&e)
            );
        } else {
            println!(
                "profile=MAINLINE-24X7 state=CORRUPT_TXN run_dir={} detail={}",
                run_dir.display(),
                e
            );
        }
        return Ok(());
    }
    let eff = resolve_effective_profile(run_dir, false)?;
    if eff.state != "EXTERNAL_SYNC" {
        if let Some(txn) = eff.txn {
            if json {
                println!(
                    "{{\"profile\":{},\"state\":{},\"txn_id\":{},\"owner_pid\":{},\"from\":{},\"to\":{},\"step\":{},\"ts_ms\":{},\"run_dir\":{}}}",
                    json_escape(eff.profile.as_str()),
                    json_escape(&eff.state),
                    txn.txn_id,
                    txn.owner_pid,
                    json_escape(txn.from.as_str()),
                    json_escape(txn.to.as_str()),
                    txn.step,
                    txn.ts_ms,
                    json_escape(&run_dir.display().to_string()),
                );
            } else {
                print!("{}", txn.format_kv());
            }
            return Ok(());
        }
    }
    if json {
        println!(
            "{{\"profile\":{},\"state\":{},\"run_dir\":{}}}",
            json_escape(eff.profile.as_str()),
            json_escape(&eff.state),
            json_escape(&run_dir.display().to_string())
        );
    } else {
        println!(
            "profile={} state={} run_dir={}",
            eff.profile.as_str(),
            eff.state,
            run_dir.display()
        );
    }
    Ok(())
}

fn run_plan(rest: &[String]) -> Result<(), String> {
    let mut target_arg: Option<&str> = None;
    let mut json = false;
    for arg in &rest[1..] {
        match arg.as_str() {
            "--json" => json = true,
            s if s.starts_with('-') => return Err(format!("unknown plan option: {s}")),
            s => {
                if target_arg.is_some() {
                    return Err(format!("unexpected extra plan argument: {s}"));
                }
                target_arg = Some(s);
            }
        }
    }
    let target = Profile::parse(target_arg.ok_or("plan requires <TARGET>")?)?;
    let (high, max) = target.edge_slice_budget();
    let (cpu_min, cpu_max) = target.cpufreq_target_khz();
    if json {
        println!(
            "{{\"profile\":{},\"edge_high\":{},\"edge_max\":{},\"child_cap\":{},\"t_total_ms\":{},\"t_worst_ms\":{},\"dp_arena_bytes\":{},\"dp_arena_s5_bytes\":{},\"cpufreq_min_khz\":{},\"cpufreq_max_khz\":{},\"cpufreq_governor\":{},\"pwm1_enable_required\":{},\"thermal_delta_mc\":{},\"wakeup_domain_a\":{{\"classification\":\"us-to-ms (S4-05 empirical)\",\"cpufreq_p50_us\":{},\"cpufreq_p99_us\":{},\"futex_p50_us\":{},\"nanosleep_p50_us\":{}}},\"wakeup_domain_b\":{}}}",
            json_escape(target.as_str()),
            high,
            max,
            EDGE_CHILD_MAX_CAP_BYTES,
            T_TOTAL_MS,
            T_WORST_MS,
            target.dp_arena_target_bytes(),
            DP_ARENA_S5_GUARD_REQUIRED_BYTES,
            cpu_min,
            cpu_max,
            json_escape(target.cpufreq_governor()),
            target.pwm1_enable_required(),
            THERMAL_DELTA_MC,
            WAKEUP_DOMAIN_A_CPUFREQ_P50_US,
            WAKEUP_DOMAIN_A_CPUFREQ_P99_US,
            WAKEUP_DOMAIN_A_FUTEX_P50_US,
            WAKEUP_DOMAIN_A_NANOSLEEP_P50_US,
            json_escape(WAKEUP_DOMAIN_B_CLASS),
        );
    } else {
        println!(
            "profile={} edge_high={} edge_max={} child_cap={} t_total_ms={} t_worst_ms={} dp_arena_bytes={} cpufreq_min_khz={} cpufreq_max_khz={} cpufreq_governor={} pwm1_enable_required={}",
            target.as_str(),
            high,
            max,
            EDGE_CHILD_MAX_CAP_BYTES,
            T_TOTAL_MS,
            T_WORST_MS,
            target.dp_arena_target_bytes(),
            cpu_min,
            cpu_max,
            target.cpufreq_governor(),
            target.pwm1_enable_required(),
        );
    }
    Ok(())
}

fn run_ultra_idle_eval(rest: &[String]) -> Result<(), String> {
    let mut policy = Grill01Policy::BranchA;
    let mut state = Profile::Mainline24x7;
    let mut mbps: Option<u32> = None;
    let mut sta: Option<u32> = None;
    let mut eff_temp_mc: Option<i32> = None;
    let mut idle_secs: u64 = 0;
    let mut burst_secs: u64 = 0;
    let mut cooldown_secs: u64 = 0;
    let mut hour: u8 = 3;
    let mut pwm1_enable: u32 = PWM1_ENABLE_AUTO_REQUIRED;
    let mut spi23 = false;
    let mut exp_aspm = false;
    let mut exp_night_min = false;
    let mut json = false;

    let mut idx = 1;
    while idx < rest.len() {
        match rest[idx].as_str() {
            "--policy" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--policy requires A|B|C")?;
                policy = Grill01Policy::parse(v)?;
            }
            "--state" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--state requires a profile")?;
                state = Profile::parse(v)?;
            }
            "--mbps" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--mbps requires a number")?;
                mbps = Some(v.parse::<u32>().map_err(|_| format!("invalid --mbps '{v}'"))?);
            }
            "--sta" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--sta requires a number")?;
                sta = Some(v.parse::<u32>().map_err(|_| format!("invalid --sta '{v}'"))?);
            }
            "--eff-temp-mc" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--eff-temp-mc requires a number")?;
                eff_temp_mc = Some(
                    v.parse::<i32>()
                        .map_err(|_| format!("invalid --eff-temp-mc '{v}'"))?,
                );
            }
            "--idle-secs" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--idle-secs requires a number")?;
                idle_secs = v
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --idle-secs '{v}'"))?;
            }
            "--burst-secs" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--burst-secs requires a number")?;
                burst_secs = v
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --burst-secs '{v}'"))?;
            }
            "--cooldown-secs" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--cooldown-secs requires a number")?;
                cooldown_secs = v
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --cooldown-secs '{v}'"))?;
            }
            "--hour" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--hour requires 0..23")?;
                hour = v.parse::<u8>().map_err(|_| format!("invalid --hour '{v}'"))?;
                if hour > 23 {
                    return Err(format!("invalid --hour '{hour}' (expected 0..=23)"));
                }
            }
            "--pwm1-enable" => {
                idx += 1;
                let v = rest.get(idx).ok_or("--pwm1-enable requires a number")?;
                pwm1_enable = v
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --pwm1-enable '{v}'"))?;
            }
            "--spi23" => spi23 = true,
            "--exp-aspm" => exp_aspm = true,
            "--exp-night-min" => exp_night_min = true,
            "--json" => json = true,
            other => return Err(format!("unknown ultra-idle-eval option: {other}")),
        }
        idx += 1;
    }

    let telemetry = UltraIdleTelemetry {
        current_profile: state,
        throughput_mbps: mbps.ok_or("ultra-idle-eval requires --mbps <N>")?,
        wifi_active_sta: sta.ok_or("ultra-idle-eval requires --sta <N>")?,
        eff_temp_mc: eff_temp_mc.ok_or("ultra-idle-eval requires --eff-temp-mc <N>")?,
        idle_sustain_secs: idle_secs,
        burst_sustain_secs: burst_secs,
        cooldown_elapsed_secs: cooldown_secs,
        burst_or_spi23_event: spi23,
        pwm1_enable,
        hour_of_day: hour,
        exp_pcie_aspm_night: exp_aspm,
        exp_night_minimal_mode: exp_night_min,
    };

    let action = evaluate_ultra_idle_transition(policy, &telemetry);
    let target = action.target_profile(telemetry.current_profile);
    let real_temp_mc = telemetry.eff_temp_mc.saturating_add(THERMAL_DELTA_MC);

    if json {
        println!(
            "{{\"policy\":{},\"current_profile\":{},\"action\":{},\"reason\":{},\"target_profile\":{},\"eff_temp_mc\":{},\"real_temp_mc\":{},\"pwm1_enable\":{},\"min_hysteresis_secs\":{},\"effective_cooldown_secs\":{},\"dp_arena_target_bytes\":{},\"wakeup_domain_b\":{}}}",
            json_escape(policy.as_str()),
            json_escape(telemetry.current_profile.as_str()),
            json_escape(action.kind_str()),
            json_escape(action.reason_str()),
            json_escape(target.as_str()),
            telemetry.eff_temp_mc,
            real_temp_mc,
            telemetry.pwm1_enable,
            ULTRA_IDLE_HYSTERESIS_MIN_SECS,
            policy.effective_cooldown_secs(),
            target.dp_arena_target_bytes(),
            json_escape(WAKEUP_DOMAIN_B_CLASS),
        );
    } else {
        println!(
            "policy={} current_profile={} action={} reason={} target_profile={} eff_temp_mc={} real_temp_mc={} pwm1_enable={}",
            policy.as_str(),
            telemetry.current_profile.as_str(),
            action.kind_str(),
            action.reason_str(),
            target.as_str(),
            telemetry.eff_temp_mc,
            real_temp_mc,
            telemetry.pwm1_enable,
        );
    }
    Ok(())
}

fn run_audit(run_dir: &Path, rest: &[String]) -> Result<(), String> {
    let mut opts = AuditOptions {
        run_dir: run_dir.to_path_buf(),
        ..Default::default()
    };
    let mut json = false;
    let mut idx = 1;
    while idx < rest.len() {
        match rest[idx].as_str() {
            "--sysroot" => {
                idx += 1;
                opts.sysroot = Some(PathBuf::from(
                    rest.get(idx).ok_or("--sysroot requires a path")?,
                ));
            }
            "--xr-exp" => {
                idx += 1;
                opts.xr_exp_path = Some(PathBuf::from(
                    rest.get(idx).ok_or("--xr-exp requires a path")?,
                ));
            }
            "--cmdline" => {
                idx += 1;
                opts.cmdline_path = Some(PathBuf::from(
                    rest.get(idx).ok_or("--cmdline requires a path")?,
                ));
            }
            "--aspm-policy" => {
                idx += 1;
                opts.aspm_policy_path = Some(PathBuf::from(
                    rest.get(idx).ok_or("--aspm-policy requires a path")?,
                ));
            }
            "--pwm-enable" => {
                idx += 1;
                opts.pwm_enable_path = Some(PathBuf::from(
                    rest.get(idx).ok_or("--pwm-enable requires a path")?,
                ));
            }
            "--cpufreq-max" => {
                idx += 1;
                opts.cpufreq_max_path = Some(PathBuf::from(
                    rest.get(idx).ok_or("--cpufreq-max requires a path")?,
                ));
            }
            "--json" => json = true,
            other => return Err(format!("unknown audit option: {other}")),
        }
        idx += 1;
    }

    let report = run_ultra_idle_audit(&opts);
    if json {
        println!(
            "{{\"status\":{},\"txn\":{},\"xr_exp\":{},\"cmdline\":{},\"aspm_policy\":{},\"pwm1_enable\":{},\"cpufreq_max_khz\":{},\"dp_arena_budget\":{{\"ultra_idle_s0_bytes\":{},\"mainline_s0_s1_bytes\":{},\"lab_bench_bytes\":{},\"s5_guard_bytes\":{}}},\"findings\":{}}}",
            json_escape(&report.status),
            json_escape(&report.txn_status),
            json_escape(&report.xr_exp_status),
            json_escape(&report.cmdline_status),
            json_escape(&report.aspm_policy),
            json_escape(&report.pwm1_enable),
            json_escape(&report.cpufreq_max_khz),
            DP_ARENA_S0_ULTRA_IDLE_BYTES,
            DP_ARENA_MAINLINE_BYTES,
            DP_ARENA_LAB_BENCH_BYTES,
            DP_ARENA_S5_GUARD_REQUIRED_BYTES,
            json_str_array(&report.findings),
        );
    } else {
        println!(
            "status={} txn={} xr_exp={} cmdline={} aspm_policy={} pwm1_enable={} cpufreq_max_khz={} findings={}",
            report.status,
            report.txn_status,
            report.xr_exp_status,
            report.cmdline_status,
            report.aspm_policy,
            report.pwm1_enable,
            report.cpufreq_max_khz,
            if report.findings.is_empty() {
                "none".to_string()
            } else {
                report.findings.join(",")
            }
        );
    }

    if report.findings.is_empty() {
        Ok(())
    } else {
        Err(format!("audit detected {}", report.findings.join(",")))
    }
}

fn run_switch(run_dir: &Path, rest: &[String]) -> Result<(), String> {
    let mut target_arg: Option<&str> = None;
    let mut sysroot: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut mock_transport = false;
    let mut json = false;

    let mut idx = 1;
    while idx < rest.len() {
        match rest[idx].as_str() {
            "--sysroot" => {
                idx += 1;
                sysroot = Some(PathBuf::from(
                    rest.get(idx).ok_or("--sysroot requires a path")?,
                ));
            }
            "--dry-run" => dry_run = true,
            "--mock-transport" => mock_transport = true,
            "--json" => json = true,
            s if s.starts_with('-') => return Err(format!("unknown switch option: {s}")),
            s => {
                if target_arg.is_some() {
                    return Err(format!("unexpected extra switch argument: {s}"));
                }
                target_arg = Some(s);
            }
        }
        idx += 1;
    }

    let target = Profile::parse(target_arg.ok_or("switch requires <TARGET>")?)?;
    // R2-B1: Enforce full W3-B2 LAB-BENCH admission gate even when entered via `profile switch LAB-BENCH`.
    if target == Profile::LabBench {
        check_canon042_env_excluded()?;
        let cur_profile = resolve_effective_profile(run_dir, dry_run)?.profile;
        let eff_temp_mc = read_max_effective_temp_mc(sysroot.as_deref())?;
        let pwm_p = discover_pwm_enable_path(sysroot.as_deref()).ok_or_else(|| {
            "EPERM: verified nct7802 hwmon pwm1_enable node not found".to_string()
        })?;
        let pwm1_enable = match read_file_bounded_no_symlink(&pwm_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Ok(s) => s
                .trim()
                .parse::<u32>()
                .map_err(|_| "EPERM: nct7802 pwm1_enable unparseable".to_string())?,
            SafeReadOutcome::Missing => {
                return Err(format!("EPERM: nct7802 pwm1_enable missing at {}", pwm_p.display()));
            }
            SafeReadOutcome::Rejected(r) => {
                return Err(format!("EPERM: nct7802 pwm1_enable untrusted: {r}"));
            }
        };
        let canon042_active = detect_canon042_active(sysroot.as_deref())?;
        let exp_npu_any_enabled = {
            let xr_exp_p = resolve_under_sysroot(sysroot.as_deref(), "/etc/config/xr_exp");
            let uci_on = match read_file_bounded_no_symlink(&xr_exp_p, MAX_BOUNDED_READ_BYTES) {
                SafeReadOutcome::Ok(s) => {
                    let f = parse_xr_exp_npu_flags(&s);
                    [f.micro_orch, f.clk_dvfs, f.therm_dvfs]
                        .into_iter()
                        .flatten()
                        .any(|v| !value_is_explicitly_off(&v))
                }
                SafeReadOutcome::Missing => false,
                SafeReadOutcome::Rejected(r) => {
                    return Err(format!("EPERM: xr_exp untrusted: {r}"));
                }
            };
            let cmdline_p = resolve_under_sysroot(sysroot.as_deref(), "/proc/cmdline");
            let cmd_on = match read_file_bounded_no_symlink(&cmdline_p, MAX_BOUNDED_READ_BYTES) {
                SafeReadOutcome::Ok(s) => {
                    let (a, b, c) = parse_cmdline_npu_flags(&s);
                    a || b || c
                }
                SafeReadOutcome::Missing => false,
                SafeReadOutcome::Rejected(r) => {
                    return Err(format!("EPERM: /proc/cmdline untrusted: {r}"));
                }
            };
            uci_on || cmd_on
        };
        let aot_mask = if dry_run {
            0
        } else if mock_transport {
            let mut mt = MockTransport::with_abi_v2();
            read_aot_loaded_mask(&mut mt)?
        } else {
            let mut dt = DeviceTransport::new(None, 0);
            read_aot_loaded_mask(&mut dt)?
        };
        evaluate_lab_bench_admission(
            cur_profile,
            aot_mask,
            eff_temp_mc,
            pwm1_enable,
            canon042_active,
            exp_npu_any_enabled,
        )?;
    }
    let mut backend = if mock_transport {
        SysrootProfileBackend::with_transport(
            run_dir,
            sysroot,
            dry_run,
            Box::new(MockTransport::with_abi_v2()),
        )
    } else {
        SysrootProfileBackend::new(run_dir, sysroot, dry_run)
    };
    let outcome = switch_profile(run_dir, &mut backend, target)?;

    match outcome {
        SwitchOutcome::NoOp(p) => {
            if json {
                println!(
                    "{{\"outcome\":\"noop\",\"profile\":{},\"dry_run\":{},\"dp_arena_bytes\":{},\"pwm1_enable_required\":{}}}",
                    json_escape(p.as_str()),
                    dry_run,
                    p.dp_arena_target_bytes(),
                    p.pwm1_enable_required(),
                );
            } else {
                println!("outcome=noop profile={} dry_run={dry_run}", p.as_str());
            }
        }
        SwitchOutcome::Committed { txn_id, from, to } => {
            if json {
                println!(
                    "{{\"outcome\":\"committed\",\"txn_id\":{},\"from\":{},\"to\":{},\"dry_run\":{},\"dp_arena_bytes\":{},\"pwm1_enable_required\":{},\"s2_s3_zeroed_bytes\":{}}}",
                    txn_id,
                    json_escape(from.as_str()),
                    json_escape(to.as_str()),
                    dry_run,
                    to.dp_arena_target_bytes(),
                    to.pwm1_enable_required(),
                    backend.last_zeroed_bytes(),
                );
            } else {
                println!(
                    "outcome=committed txn_id={txn_id} from={} to={} dry_run={dry_run} s2_s3_zeroed_bytes={}",
                    from.as_str(),
                    to.as_str(),
                    backend.last_zeroed_bytes(),
                );
            }
        }
    }
    Ok(())
}

/// Pre-admission snapshot for `SUPER-05` `PROFILE-LAB-BENCH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabBenchPrecheck {
    pub current_profile: Profile,
    pub aot_loaded_mask: u32,
    pub eff_temp_mc: i32,
    pub pwm1_enable: u32,
    pub canon042_active: bool,
    pub exp_npu_any_enabled: bool,
}

/// Architecture plan for `SUPER-05` `PROFILE-LAB-BENCH` (production `0 B / 0 CPU` decoupled).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabBenchPlan {
    pub profile: &'static str,
    pub hart7_tr471: bool,
    pub timer2_mhz: u32,
    pub timer2_ns_per_tick: u32,
    pub duration_secs: u32,
    pub dp_arena_total_bytes: u32,
    pub s2_s3_range: &'static str,
    pub s2_s3_offset: u32,
    pub s2_s3_bytes: u32,
    pub s4_mutual_exclusion: bool,
    pub s5_guard_bytes: u32,
    pub npu_clk_locked_mhz: u32,
    pub canon042_excluded: bool,
    pub production_residue: &'static str,
}

impl LabBenchPlan {
    pub const fn for_duration(duration_secs: u32) -> Self {
        Self {
            profile: "LAB-BENCH",
            hart7_tr471: true,
            timer2_mhz: LAB_BENCH_TIMER2_MHZ,
            timer2_ns_per_tick: LAB_BENCH_TIMER2_NS_PER_TICK,
            duration_secs,
            dp_arena_total_bytes: DP_ARENA_LAB_BENCH_BYTES,
            s2_s3_range: "0x80000..0xBFFFF",
            s2_s3_offset: LAB_BENCH_S2_S3_OFFSET,
            s2_s3_bytes: LAB_BENCH_S2_S3_BYTES,
            s4_mutual_exclusion: true,
            s5_guard_bytes: DP_ARENA_S5_GUARD_REQUIRED_BYTES,
            npu_clk_locked_mhz: NPU_CLK_LOCKED_MHZ,
            canon042_excluded: true,
            production_residue: "0 B / 0 CPU",
        }
    }
}

/// Verified zero-residue exit report returned by `execute_lab_bench_exit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LabBenchExitReport {
    pub s2_s3_zeroed_bytes: u32,
    pub planned_zero_bytes: u32,
    pub s5_guard_bytes: Option<u32>,
    pub s5_bytes_verified: bool,
    pub s5_verify_mode: &'static str,
    pub mainline_restored: bool,
    pub production_residue_bytes: u32,
    pub production_residue_cpu: u32,
    pub flash_writes: u32,
}

/// Deterministic `SUPER-05` `PROFILE-LAB-BENCH` admission gate.
pub fn evaluate_lab_bench_admission(
    current: Profile,
    aot_loaded_mask: u32,
    eff_temp_mc: i32,
    pwm1_enable: u32,
    canon042_active: bool,
    exp_npu_any_enabled: bool,
) -> Result<(), String> {
    if current != Profile::Mainline24x7 {
        return Err(format!(
            "EINVAL: LAB-BENCH admission requires MAINLINE-24X7 (current={})",
            current.as_str()
        ));
    }
    if aot_loaded_mask != 0 {
        return Err(format!(
            "EBUSY: S4 AOT slot active (aot_loaded_mask=0x{aot_loaded_mask:x}); S4 ⊥ (S2 | S3) mutual exclusion"
        ));
    }
    if pwm1_enable != PWM1_ENABLE_AUTO_REQUIRED {
        return Err(format!(
            "EPERM: fan anti-stall guard requires pwm1_enable={} (got {pwm1_enable})",
            PWM1_ENABLE_AUTO_REQUIRED
        ));
    }
    if eff_temp_mc > LAB_BENCH_MAX_EFF_TEMP_MC {
        return Err(format!(
            "EPERM: thermal guard exceeded eff_temp_mc={eff_temp_mc} > {LAB_BENCH_MAX_EFF_TEMP_MC} (real > 80 C)"
        ));
    }
    if canon042_active {
        return Err("EPERM: CANON-042 (AF_XDP/XSK) is strictly forbidden in LAB-BENCH".to_string());
    }
    if exp_npu_any_enabled {
        return Err(
            "EPERM: Wave 3 NPU experimental flags (IDEA-EDGE-24/NPU-15/PWR-22) must all be OFF"
                .to_string(),
        );
    }
    Ok(())
}

/// Internal adapter ensuring DP_Arena S2+S3 zero-out & S5 verification happen strictly
/// inside `switch_profile`'s exclusive `FileLock` + Step 1 `quiesce` gate.
struct LabBenchExitBackend<'a, 'b> {
    inner: &'a mut dyn ProfileBackend,
    transport: RefCell<Option<&'b mut dyn NpuTransport>>,
    dry_run: bool,
    zeroed_bytes: u32,
    s5_status: Cell<S5VerificationStatus>,
}

impl<'a, 'b> ProfileBackend for LabBenchExitBackend<'a, 'b> {
    fn current_profile(&self) -> Result<Profile, String> {
        self.inner.current_profile()
    }
    fn quiesce(&mut self, timeout_ms: u64) -> Result<(), String> {
        self.inner.quiesce(timeout_ms)
    }
    fn release_quiesce(&mut self) -> Result<(), String> {
        self.inner.release_quiesce()
    }
    fn zero_dp_arena_s2_s3(&mut self, timeout_ms: u64) -> Result<(), String> {
        if self.dry_run {
            self.zeroed_bytes = 0;
            return self.inner.zero_dp_arena_s2_s3(timeout_ms);
        }
        let mut guard = self.transport.borrow_mut();
        if let Some(ref mut t) = *guard {
            let n = zero_dp_arena_s2_s3(*t)?;
            if n != LAB_BENCH_S2_S3_BYTES {
                self.zeroed_bytes = n;
                return Err(format!(
                    "incomplete DP_Arena S2+S3 zero-out: {n} != {LAB_BENCH_S2_S3_BYTES}"
                ));
            }
            self.zeroed_bytes = n;
            Ok(())
        } else {
            Err("EIO: lab-bench exit requires an active ABI v2 NPU transport".to_string())
        }
    }
    fn verify_s5_zero(&self) -> Result<(), String> {
        if self.dry_run {
            self.s5_status.set(S5VerificationStatus::DryRunUnverified);
            return self.inner.verify_s5_zero();
        }
        // 1. Check debugfs S5 byte/counter node (or inner mock backend hook) without string suppression.
        let debugfs_status = self.inner.verify_s5_debugfs_only()?;
        // 2. Always verify live ABI v2 NPU transport health inside the lock.
        let transport_status = {
            let mut guard = self.transport.borrow_mut();
            if let Some(ref mut t) = *guard {
                probe_dp_arena_s5_or_inactive(*t)?
            } else {
                return Err(
                    "EIO: S5 verification requires an active ABI v2 NPU transport".to_string(),
                );
            }
        };
        self.s5_status
            .set(debugfs_status.unwrap_or(transport_status));
        Ok(())
    }
    fn apply_profile_limits(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String> {
        self.inner.apply_profile_limits(target, timeout_ms)
    }
    fn verify_invariants(&self, target: Profile, timeout_ms: u64) -> Result<(), String> {
        self.inner.verify_invariants(target, timeout_ms)
    }
    fn arm_watchdog(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String> {
        self.inner.arm_watchdog(target, timeout_ms)
    }
    fn restore_mainline_watchdog(&mut self) -> Result<(), String> {
        self.inner.restore_mainline_watchdog()
    }
    fn release_orphan_hw_mutex(&mut self, owner_pid: u32) -> Result<(), String> {
        self.inner.release_orphan_hw_mutex(owner_pid)
    }
    fn set_active_profile(&mut self, target: Profile) -> Result<(), String> {
        self.inner.set_active_profile(target)
    }
    fn is_dry_run(&self) -> bool {
        self.dry_run || self.inner.is_dry_run()
    }
}

/// 4-step zero-residue exit from `PROFILE-LAB-BENCH` back to `MAINLINE-24X7`.
///
/// Enforces:
/// 1. Current active profile MUST be `LAB-BENCH` (else `EINVAL`).
/// 2. Non-dry-run MUST supply a live ABI v2 transport (fails closed with `EIO`; never fabricates zeroed bytes).
/// 3. S2+S3 zero-out and S5 verification execute strictly inside `switch_profile`'s exclusive `FileLock` after Step 1 `quiesce`.
/// 4. In `--dry-run`, reports `s2_s3_zeroed_bytes = 0`, `planned_zero_bytes = 262_144`, `s5_bytes_verified = false`.
pub fn execute_lab_bench_exit(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    transport: Option<&mut dyn NpuTransport>,
    dry_run: bool,
) -> Result<LabBenchExitReport, String> {
    // Step 1: Verify active profile is strictly LAB-BENCH before touching hardware.
    let current = backend.current_profile()?;
    if current != Profile::LabBench {
        return Err(format!(
            "EINVAL: LAB-BENCH exit requires active profile LAB-BENCH (current={})",
            current.as_str()
        ));
    }
    if !dry_run && transport.is_none() {
        return Err(
            "EIO: LAB-BENCH exit requires an active ABI v2 NPU transport (pass --dry-run for simulation)"
                .to_string(),
        );
    }

    // Step 2: Atomic 5-step transition back to MAINLINE-24X7 with S2+S3 zero & S5 verify inside lock.
    let mut wrapped = LabBenchExitBackend {
        inner: backend,
        transport: RefCell::new(transport),
        dry_run,
        zeroed_bytes: 0,
        s5_status: Cell::new(if dry_run {
            S5VerificationStatus::DryRunUnverified
        } else {
            S5VerificationStatus::AbiHealthOnlyNoRoDramWindow
        }),
    };
    let outcome = switch_profile(run_dir, &mut wrapped, Profile::Mainline24x7)?;
    // Verify transition actually originated from LabBench inside the lock (closes pre-lock TOCTOU).
    match outcome {
        SwitchOutcome::Committed { from, to, .. }
            if from == Profile::LabBench && to == Profile::Mainline24x7 => {}
        SwitchOutcome::NoOp(p) => {
            return Err(format!(
                "EINVAL: LAB-BENCH exit observed non-LAB-BENCH profile under lock (current={})",
                p.as_str()
            ));
        }
        SwitchOutcome::Committed { from, to, .. } => {
            return Err(format!(
                "LAB-BENCH exit unexpected transition {} -> {}",
                from.as_str(),
                to.as_str()
            ));
        }
    }
    let zeroed_bytes = wrapped.zeroed_bytes;
    let s5_status = wrapped.s5_status.get();

    // Step 3: Verify final profile is strictly MAINLINE-24X7.
    let final_profile = wrapped.current_profile()?;
    if final_profile != Profile::Mainline24x7 {
        return Err(format!(
            "LAB-BENCH exit failed to restore MAINLINE-24X7 (got {})",
            final_profile.as_str()
        ));
    }

    // Step 4: Return truthful zero-residue report with honest S5 verification provenance.
    Ok(LabBenchExitReport {
        s2_s3_zeroed_bytes: zeroed_bytes,
        planned_zero_bytes: LAB_BENCH_S2_S3_BYTES,
        s5_guard_bytes: if s5_status.is_byte_verified() {
            Some(DP_ARENA_S5_GUARD_REQUIRED_BYTES)
        } else {
            None
        },
        s5_bytes_verified: s5_status.is_byte_verified(),
        s5_verify_mode: s5_status.as_str(),
        mainline_restored: true,
        production_residue_bytes: 0,
        production_residue_cpu: 0,
        flash_writes: 0,
    })
}

fn check_all_15_xr_exp_options(text: &str) -> (usize, Vec<String>) {
    const KNOWN_15: &[(&str, &str)] = &[
        ("dma", "arena_snap"),
        ("dma", "gdma_dmaengine"),
        ("dma", "zram_precopy"),
        ("dma", "emi_arb"),
        ("dma", "ch7_crash_dump"),
        ("stor", "sidly_probe"),
        ("phy", "tdr_led"),
        ("wifi", "pcie_aspm_night"),
        ("wifi", "ul_ofdma"),
        ("wifi", "ul_mimo"),
        ("pwr", "night_minimal"),
        ("ops", "diag_beacon"),
        ("npu", "micro_orch"),
        ("npu", "clk_dvfs"),
        ("npu", "therm_dvfs"),
    ];
    let mut seen_mask = 0u16;
    let mut non_zero = Vec::new();
    for (sec, k, v) in parse_uci_options(text) {
        if let Some(pos) = KNOWN_15
            .iter()
            .position(|&(s, opt)| s == sec.as_str() && opt == k.as_str())
        {
            seen_mask |= 1u16 << pos;
            if v != "0" {
                non_zero.push(format!("xr_exp_nonzero:{sec}.{k}={v}"));
            }
        }
    }
    (seen_mask.count_ones() as usize, non_zero)
}

fn run_lab_bench(run_dir: &Path, rest: &[String]) -> Result<(), String> {
    for arg in &rest[1..] {
        if is_canon042_flag(arg) {
            return Err(format!(
                "EPERM: CANON-042 (AF_XDP/XSK) flag '{arg}' is strictly forbidden in LAB-BENCH"
            ));
        }
    }
    check_canon042_env_excluded()?;

    let sub = rest
        .get(1)
        .map(|s| s.as_str())
        .ok_or("lab-bench requires <plan | enter | exit | audit>")?;
    let sub_args = &rest[2..];

    match sub {
        "plan" => {
            let mut duration: u32 = 10;
            let mut json = false;
            let mut idx = 0;
            while idx < sub_args.len() {
                match sub_args[idx].as_str() {
                    "--duration" => {
                        idx += 1;
                        let v = sub_args
                            .get(idx)
                            .ok_or("--duration requires <1..60>")?;
                        duration = v
                            .parse::<u32>()
                            .map_err(|_| format!("invalid --duration '{v}'"))?;
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown lab-bench plan option: {other}")),
                }
                idx += 1;
            }
            if duration == 0 || duration > LAB_BENCH_MAX_DURATION_SECS {
                return Err(format!(
                    "EINVAL: --duration {duration} out of range (1..={LAB_BENCH_MAX_DURATION_SECS})"
                ));
            }
            let plan = LabBenchPlan::for_duration(duration);
            if json {
                println!(
                    "{{\"profile\":{},\"hart7_tr471\":{},\"timer2_mhz\":{},\"timer2_ns_per_tick\":{},\"duration_secs\":{},\"dp_arena_total_bytes\":{},\"s2_s3_range\":{},\"s2_s3_offset\":{},\"s2_s3_bytes\":{},\"s4_mutual_exclusion\":{},\"s5_guard_bytes\":{},\"npu_clk_locked_mhz\":{},\"canon042_excluded\":{},\"production_residue\":{}}}",
                    json_escape(plan.profile),
                    plan.hart7_tr471,
                    plan.timer2_mhz,
                    plan.timer2_ns_per_tick,
                    plan.duration_secs,
                    plan.dp_arena_total_bytes,
                    json_escape(plan.s2_s3_range),
                    plan.s2_s3_offset,
                    plan.s2_s3_bytes,
                    plan.s4_mutual_exclusion,
                    plan.s5_guard_bytes,
                    plan.npu_clk_locked_mhz,
                    plan.canon042_excluded,
                    json_escape(plan.production_residue),
                );
            } else {
                println!(
                    "profile={} hart7_tr471={} timer2_mhz={} timer2_ns_per_tick={} duration_secs={} dp_arena_total_bytes={} s2_s3_range={} s2_s3_bytes={} s4_mutual_exclusion={} s5_guard_bytes={} npu_clk_locked_mhz={} canon042_excluded={} production_residue={}",
                    plan.profile,
                    plan.hart7_tr471,
                    plan.timer2_mhz,
                    plan.timer2_ns_per_tick,
                    plan.duration_secs,
                    plan.dp_arena_total_bytes,
                    plan.s2_s3_range,
                    plan.s2_s3_bytes,
                    plan.s4_mutual_exclusion,
                    plan.s5_guard_bytes,
                    plan.npu_clk_locked_mhz,
                    plan.canon042_excluded,
                    plan.production_residue,
                );
            }
            Ok(())
        }
        "enter" => {
            let mut sysroot: Option<PathBuf> = None;
            let mut dry_run = false;
            let mut mock_transport = false;
            let mut eff_temp_override: Option<i32> = None;
            let mut pwm1_override: Option<u32> = None;
            let mut aot_mask_override: Option<u32> = None;
            let mut json = false;
            let mut idx = 0;
            while idx < sub_args.len() {
                match sub_args[idx].as_str() {
                    "--sysroot" => {
                        idx += 1;
                        sysroot = Some(PathBuf::from(
                            sub_args.get(idx).ok_or("--sysroot requires a path")?,
                        ));
                    }
                    "--dry-run" => dry_run = true,
                    "--mock-transport" => mock_transport = true,
                    "--eff-temp-mc" => {
                        idx += 1;
                        let v = sub_args
                            .get(idx)
                            .ok_or("--eff-temp-mc requires a number")?;
                        eff_temp_override = Some(
                            v.parse::<i32>()
                                .map_err(|_| format!("invalid --eff-temp-mc '{v}'"))?,
                        );
                    }
                    "--pwm1-enable" => {
                        idx += 1;
                        let v = sub_args
                            .get(idx)
                            .ok_or("--pwm1-enable requires a number")?;
                        pwm1_override = Some(
                            v.parse::<u32>()
                                .map_err(|_| format!("invalid --pwm1-enable '{v}'"))?,
                        );
                    }
                    "--aot-mask" => {
                        idx += 1;
                        let v = sub_args.get(idx).ok_or("--aot-mask requires a number")?;
                        aot_mask_override = Some(crate::common::parse_u32(v)?);
                    }
                    "--json" => json = true,
                    other => return Err(format!("unknown lab-bench enter option: {other}")),
                }
                idx += 1;
            }

            if !dry_run
                && (eff_temp_override.is_some()
                    || pwm1_override.is_some()
                    || aot_mask_override.is_some())
            {
                return Err(
                    "EPERM: --eff-temp-mc, --pwm1-enable, and --aot-mask overrides are strictly forbidden without --dry-run"
                        .to_string(),
                );
            }

            let audit_opts = AuditOptions {
                run_dir: run_dir.to_path_buf(),
                sysroot: sysroot.clone(),
                ..Default::default()
            };
            let audit_rep = run_ultra_idle_audit(&audit_opts);
            let exp_npu_any_enabled = audit_rep.findings.iter().any(|f| {
                f.starts_with("idea_edge_24_")
                    || f.starts_with("idea_npu_15_")
                    || f.starts_with("idea_pwr_22_")
            });
            let pwm1_enable = match pwm1_override {
                Some(v) => v,
                None => audit_rep.pwm1_enable.parse::<u32>().map_err(|_| {
                    format!(
                        "EPERM: fan anti-stall guard requires readable nct7802 pwm1_enable={} (got '{}')",
                        PWM1_ENABLE_AUTO_REQUIRED, audit_rep.pwm1_enable
                    )
                })?,
            };
            let eff_temp_mc = match eff_temp_override {
                Some(v) => v,
                None => read_max_effective_temp_mc(sysroot.as_deref())?,
            };
            let canon042_active = detect_canon042_active(sysroot.as_deref())?;
            let aot_loaded_mask = match aot_mask_override {
                Some(v) => v,
                None if mock_transport => {
                    let mut m = MockTransport::with_abi_v2();
                    read_aot_loaded_mask(&mut m)?
                }
                None if !dry_run => {
                    let mut dev = DeviceTransport::new(None, 0);
                    read_aot_loaded_mask(&mut dev)?
                }
                None => 0,
            };

            let mut backend = if mock_transport {
                SysrootProfileBackend::with_transport(
                    run_dir,
                    sysroot,
                    dry_run,
                    Box::new(MockTransport::with_abi_v2()),
                )
            } else {
                SysrootProfileBackend::new(run_dir, sysroot, dry_run)
            };
            let current = backend.current_profile()?;
            let precheck = LabBenchPrecheck {
                current_profile: current,
                aot_loaded_mask,
                eff_temp_mc,
                pwm1_enable,
                canon042_active,
                exp_npu_any_enabled,
            };
            evaluate_lab_bench_admission(
                precheck.current_profile,
                precheck.aot_loaded_mask,
                precheck.eff_temp_mc,
                precheck.pwm1_enable,
                precheck.canon042_active,
                precheck.exp_npu_any_enabled,
            )?;
            if !audit_rep.findings.is_empty() {
                return Err(format!(
                    "EPERM: LAB-BENCH audit precheck failed: {}",
                    audit_rep.findings.join(",")
                ));
            }

            let outcome = switch_profile(run_dir, &mut backend, Profile::LabBench)?;
            let (outcome_str, txn_id) = match outcome {
                SwitchOutcome::NoOp(_) => ("noop", 0u64),
                SwitchOutcome::Committed { txn_id, .. } => ("committed", txn_id),
            };
            let s5_status = backend.last_s5_status.get();
            let s5_guard_json = match s5_status.is_byte_verified() {
                true => DP_ARENA_S5_GUARD_REQUIRED_BYTES.to_string(),
                false => "null".to_string(),
            };
            let s5_guard_txt = match s5_status.is_byte_verified() {
                true => DP_ARENA_S5_GUARD_REQUIRED_BYTES.to_string(),
                false => "unverified".to_string(),
            };
            if json {
                println!(
                    "{{\"outcome\":{},\"txn_id\":{},\"from\":{},\"to\":\"LAB-BENCH\",\"dry_run\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s2_s3_bytes\":{},\"s5_guard_bytes\":{},\"s5_bytes_verified\":{},\"s5_verify_mode\":{},\"aot_loaded_mask\":{},\"eff_temp_mc\":{},\"pwm1_enable\":{},\"canon042_excluded\":true}}",
                    json_escape(outcome_str),
                    txn_id,
                    json_escape(current.as_str()),
                    dry_run,
                    LAB_BENCH_S2_S3_BYTES,
                    s5_guard_json,
                    s5_status.is_byte_verified(),
                    json_escape(s5_status.as_str()),
                    aot_loaded_mask,
                    eff_temp_mc,
                    pwm1_enable,
                );
            } else {
                println!(
                    "outcome={outcome_str} txn_id={txn_id} from={} to=LAB-BENCH dry_run={dry_run} s2_s3_bytes={LAB_BENCH_S2_S3_BYTES} s5_guard_bytes={s5_guard_txt} s5_bytes_verified={} s5_verify_mode={}",
                    current.as_str(),
                    s5_status.is_byte_verified(),
                    s5_status.as_str(),
                );
            }
            Ok(())
        }
        "exit" => {
            let mut sysroot: Option<PathBuf> = None;
            let mut dry_run = false;
            let mut mock_transport = false;
            let mut json = false;
            let mut idx = 0;
            while idx < sub_args.len() {
                match sub_args[idx].as_str() {
                    "--sysroot" => {
                        idx += 1;
                        sysroot = Some(PathBuf::from(
                            sub_args.get(idx).ok_or("--sysroot requires a path")?,
                        ));
                    }
                    "--dry-run" => dry_run = true,
                    "--mock-transport" => mock_transport = true,
                    "--json" => json = true,
                    other => return Err(format!("unknown lab-bench exit option: {other}")),
                }
                idx += 1;
            }
            // Inner backend uses transport=None so LabBenchExitBackend owns the single transport
            // handle inside switch_profile's exclusive lock + quiesce window.
            let mut backend =
                SysrootProfileBackend::with_optional_transport(run_dir, sysroot, dry_run, None);
            let mut transport_box: Option<Box<dyn NpuTransport>> = if dry_run {
                None
            } else if mock_transport {
                Some(Box::new(MockTransport::with_abi_v2()))
            } else {
                Some(Box::new(DeviceTransport::new(None, 0)))
            };
            let report = match transport_box.as_mut() {
                Some(b) => execute_lab_bench_exit(run_dir, &mut backend, Some(&mut **b), dry_run)?,
                None => execute_lab_bench_exit(run_dir, &mut backend, None, dry_run)?,
            };
            let s5_guard_json = match report.s5_guard_bytes {
                Some(v) => v.to_string(),
                None => "null".to_string(),
            };
            let s5_guard_txt = match report.s5_guard_bytes {
                Some(v) => v.to_string(),
                None => "unverified".to_string(),
            };
            if json {
                println!(
                    "{{\"profile\":\"MAINLINE-24X7\",\"mainline_restored\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s2_s3_zeroed_bytes\":{},\"planned_zero_bytes\":{},\"s5_guard_bytes\":{},\"s5_bytes_verified\":{},\"s5_verify_mode\":{},\"production_residue_bytes\":{},\"production_residue_cpu\":{},\"flash_writes\":{},\"dry_run\":{}}}",
                    report.mainline_restored,
                    report.s2_s3_zeroed_bytes,
                    report.planned_zero_bytes,
                    s5_guard_json,
                    report.s5_bytes_verified,
                    json_escape(report.s5_verify_mode),
                    report.production_residue_bytes,
                    report.production_residue_cpu,
                    report.flash_writes,
                    dry_run,
                );
            } else {
                println!(
                    "profile=MAINLINE-24X7 mainline_restored={} s2_s3_zeroed_bytes={} planned_zero_bytes={} s5_guard_bytes={} s5_bytes_verified={} s5_verify_mode={} production_residue_bytes={} production_residue_cpu={} flash_writes={} dry_run={dry_run}",
                    report.mainline_restored,
                    report.s2_s3_zeroed_bytes,
                    report.planned_zero_bytes,
                    s5_guard_txt,
                    report.s5_bytes_verified,
                    report.s5_verify_mode,
                    report.production_residue_bytes,
                    report.production_residue_cpu,
                    report.flash_writes,
                );
            }
            Ok(())
        }
        "audit" => {
            let mut opts = AuditOptions {
                run_dir: run_dir.to_path_buf(),
                ..Default::default()
            };
            let mut mock_transport = false;
            let mut json = false;
            let mut idx = 0;
            while idx < sub_args.len() {
                match sub_args[idx].as_str() {
                    "--sysroot" => {
                        idx += 1;
                        opts.sysroot = Some(PathBuf::from(
                            sub_args.get(idx).ok_or("--sysroot requires a path")?,
                        ));
                    }
                    "--xr-exp" => {
                        idx += 1;
                        opts.xr_exp_path = Some(PathBuf::from(
                            sub_args.get(idx).ok_or("--xr-exp requires a path")?,
                        ));
                    }
                    "--cmdline" => {
                        idx += 1;
                        opts.cmdline_path = Some(PathBuf::from(
                            sub_args.get(idx).ok_or("--cmdline requires a path")?,
                        ));
                    }
                    "--aspm-policy" => {
                        idx += 1;
                        opts.aspm_policy_path = Some(PathBuf::from(
                            sub_args.get(idx).ok_or("--aspm-policy requires a path")?,
                        ));
                    }
                    "--pwm-enable" => {
                        idx += 1;
                        opts.pwm_enable_path = Some(PathBuf::from(
                            sub_args.get(idx).ok_or("--pwm-enable requires a path")?,
                        ));
                    }
                    "--cpufreq-max" => {
                        idx += 1;
                        opts.cpufreq_max_path = Some(PathBuf::from(
                            sub_args.get(idx).ok_or("--cpufreq-max requires a path")?,
                        ));
                    }
                    "--mock-transport" => mock_transport = true,
                    "--json" => json = true,
                    other => return Err(format!("unknown lab-bench audit option: {other}")),
                }
                idx += 1;
            }
            let mut rep = run_ultra_idle_audit(&opts);
            let sr = opts.sysroot.as_deref();
            let xr_exp_p = opts
                .xr_exp_path
                .clone()
                .unwrap_or_else(|| resolve_under_sysroot(sr, "/etc/config/xr_exp"));
            let mut xr_exp_options_checked = 0usize;
            if let SafeReadOutcome::Ok(content) =
                read_file_bounded_no_symlink(&xr_exp_p, MAX_BOUNDED_READ_BYTES)
            {
                let (cnt, non_zero) = check_all_15_xr_exp_options(&content);
                xr_exp_options_checked = cnt;
                for f in non_zero {
                    if !rep.findings.contains(&f) {
                        rep.findings.push(f);
                    }
                }
            }
            let audit_transport: Option<Box<dyn NpuTransport>> = if mock_transport {
                Some(Box::new(MockTransport::with_abi_v2()))
            } else if opts.sysroot.is_none() {
                Some(Box::new(DeviceTransport::new(None, 0)))
            } else {
                None
            };
            let be = SysrootProfileBackend::with_optional_transport(
                run_dir,
                opts.sysroot.clone(),
                false,
                audit_transport,
            );
            let mut s5_failed = false;
            if let Err(e) = be.verify_s5_zero() {
                s5_failed = true;
                rep.findings.push(format!("s5_guard_violation:{e}"));
            }
            let s5_status = be.last_s5_status.get();
            let s5_bytes_verified = !s5_failed && s5_status.is_byte_verified();
            let s5_verify_mode = if s5_failed {
                "failed_closed"
            } else {
                s5_status.as_str()
            };
            let s5_guard_json = if s5_bytes_verified {
                DP_ARENA_S5_GUARD_REQUIRED_BYTES.to_string()
            } else {
                "null".to_string()
            };
            let s5_guard_txt = if s5_bytes_verified {
                DP_ARENA_S5_GUARD_REQUIRED_BYTES.to_string()
            } else {
                "unverified".to_string()
            };
            match detect_canon042_active(sr) {
                Ok(true) => rep.findings.push("canon042_active".to_string()),
                Ok(false) => {}
                Err(e) => rep.findings.push(format!("canon042_untrusted:{e}")),
            }
            let status = if rep.findings.is_empty() {
                "OK"
            } else {
                "WARN"
            };
            if json {
                println!(
                    "{{\"status\":{},\"xr_exp\":{},\"xr_exp_options_checked\":{},\"cmdline\":{},\"aspm_policy\":{},\"pwm1_enable\":{},\"s5_guard_bytes\":{},\"s5_bytes_verified\":{},\"s5_verify_mode\":{},\"npu_clk_locked_mhz\":{},\"canon042_excluded\":true,\"findings\":{}}}",
                    json_escape(status),
                    json_escape(&rep.xr_exp_status),
                    xr_exp_options_checked,
                    json_escape(&rep.cmdline_status),
                    json_escape(&rep.aspm_policy),
                    json_escape(&rep.pwm1_enable),
                    s5_guard_json,
                    s5_bytes_verified,
                    json_escape(s5_verify_mode),
                    NPU_CLK_LOCKED_MHZ,
                    json_str_array(&rep.findings),
                );
            } else {
                println!(
                    "status={status} xr_exp={} xr_exp_options_checked={xr_exp_options_checked} cmdline={} aspm_policy={} pwm1_enable={} s5_guard_bytes={s5_guard_txt} s5_bytes_verified={s5_bytes_verified} s5_verify_mode={} npu_clk_locked_mhz={NPU_CLK_LOCKED_MHZ} canon042_excluded=true findings={}",
                    rep.xr_exp_status,
                    rep.cmdline_status,
                    rep.aspm_policy,
                    rep.pwm1_enable,
                    s5_verify_mode,
                    if rep.findings.is_empty() {
                        "none".to_string()
                    } else {
                        rep.findings.join(",")
                    }
                );
            }
            if rep.findings.is_empty() {
                Ok(())
            } else {
                Err(format!("lab-bench audit detected {}", rep.findings.join(",")))
            }
        }
        other => Err(format!(
            "unknown lab-bench subcommand '{other}' (expected plan | enter | exit | audit)"
        )),
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut run_dir = PathBuf::from(DEFAULT_RUN_DIR);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--run-dir" => {
                i += 1;
                run_dir = PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| "--run-dir requires a path".to_string())?,
                );
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box profile [--run-dir DIR] <status [--json] | plan TARGET [--json] | ultra-idle-eval [OPTS] | audit [OPTS] | switch TARGET [--sysroot DIR] [--dry-run] [--mock-transport] [--json] | watch-events PATH [TIMEOUT_MS] | lab-bench <plan|enter|exit|audit> [OPTS]>"
                );
                return Ok(());
            }
            _ => break,
        }
        i += 1;
    }

    let rest = &args[i..];
    let cmd = rest.first().map(|s| s.as_str()).unwrap_or("status");
    match cmd {
        "status" => run_status(&run_dir, rest),
        "plan" => run_plan(rest),
        "ultra-idle-eval" => run_ultra_idle_eval(rest),
        "audit" => run_audit(&run_dir, rest),
        "switch" => run_switch(&run_dir, rest),
        "lab-bench" => run_lab_bench(&run_dir, rest),
        "watch-events" => {
            let path = Path::new(rest.get(1).ok_or("watch-events requires <PATH>")?);
            let timeout_ms: i32 = match rest.get(2) {
                Some(s) => s
                    .parse::<i32>()
                    .map_err(|_| format!("invalid timeout_ms '{s}'"))?,
                None => 1_000,
            };
            let triggered = wait_memory_events(path, timeout_ms)?;
            let ev = fs::read_to_string(path)
                .map(|t| parse_memory_events(&t))
                .unwrap_or_default();
            println!(
                "triggered={triggered} low={} high={} max={} oom={} oom_kill={}",
                ev.low, ev.high, ev.max, ev.oom, ev.oom_kill
            );
            Ok(())
        }
        other => Err(format!("unknown profile command: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn unique_dir(prefix: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()))
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct MockBackend {
        active: Profile,
        fail_step: Option<u8>,
        rollback_failures_remaining: usize,
        ops: Vec<String>,
        quiesce_held: bool,
        s2s3_zeroed: bool,
        s5_clean: bool,
        hw_mutex_released: Vec<u32>,
    }

    impl Default for Profile {
        fn default() -> Self {
            Profile::Mainline24x7
        }
    }

    impl ProfileBackend for MockBackend {
        fn current_profile(&self) -> Result<Profile, String> {
            Ok(self.active)
        }
        fn quiesce(&mut self, _timeout_ms: u64) -> Result<(), String> {
            self.ops.push("quiesce".into());
            if self.fail_step == Some(1) {
                return Err("in-flight MIB13 queue busy".into());
            }
            self.quiesce_held = true;
            Ok(())
        }
        fn release_quiesce(&mut self) -> Result<(), String> {
            self.ops.push("release_quiesce".into());
            self.quiesce_held = false;
            Ok(())
        }
        fn zero_dp_arena_s2_s3(&mut self, _timeout_ms: u64) -> Result<(), String> {
            self.ops.push("zero_s2_s3".into());
            if self.fail_step == Some(2) {
                return Err("S2/S3 write fault".into());
            }
            self.s2s3_zeroed = true;
            Ok(())
        }
        fn verify_s5_zero(&self) -> Result<(), String> {
            if !self.s5_clean {
                return Err("S5 guard band non-zero".into());
            }
            Ok(())
        }
        fn apply_profile_limits(&mut self, target: Profile, _timeout_ms: u64) -> Result<(), String> {
            self.ops.push(format!("apply:{}", target.as_str()));
            if target == Profile::Mainline24x7 && self.rollback_failures_remaining > 0 {
                self.rollback_failures_remaining -= 1;
                return Err("transient sysfs EBUSY during rollback".into());
            }
            if target != Profile::Mainline24x7 && self.fail_step == Some(3) {
                return Err("memory.max rejected".into());
            }
            Ok(())
        }
        fn verify_invariants(&self, _target: Profile, _timeout_ms: u64) -> Result<(), String> {
            if self.fail_step == Some(4) && _target != Profile::Mainline24x7 {
                return Err("pwm1_enable != 2".into());
            }
            Ok(())
        }
        fn arm_watchdog(&mut self, target: Profile, _timeout_ms: u64) -> Result<(), String> {
            self.ops.push(format!("arm:{}", target.as_str()));
            if self.fail_step == Some(5) {
                return Err("WDT timer3 arm failed".into());
            }
            Ok(())
        }
        fn restore_mainline_watchdog(&mut self) -> Result<(), String> {
            self.ops.push("restore_watchdog".into());
            Ok(())
        }
        fn release_orphan_hw_mutex(&mut self, owner_pid: u32) -> Result<(), String> {
            self.ops.push(format!("release_hw_mutex:{owner_pid}"));
            self.hw_mutex_released.push(owner_pid);
            Ok(())
        }
        fn set_active_profile(&mut self, target: Profile) -> Result<(), String> {
            self.ops.push(format!("active:{}", target.as_str()));
            self.active = target;
            Ok(())
        }
    }

    fn base_idle_telemetry() -> UltraIdleTelemetry {
        UltraIdleTelemetry {
            current_profile: Profile::Mainline24x7,
            throughput_mbps: 1,
            wifi_active_sta: 1,
            eff_temp_mc: 42_000,
            idle_sustain_secs: 600,
            burst_sustain_secs: 0,
            cooldown_elapsed_secs: 120,
            burst_or_spi23_event: false,
            pwm1_enable: PWM1_ENABLE_AUTO_REQUIRED,
            hour_of_day: 3,
            exp_pcie_aspm_night: false,
            exp_night_minimal_mode: false,
        }
    }

    #[test]
    fn star_topology_and_timeout_budget() {
        assert_eq!(T_TOTAL_MS, 6_700);
        assert!(T_WORST_MS < 28_000);
        assert_eq!(DP_ARENA_S2_S3_BYTES, 262_144);
        assert_eq!(DP_ARENA_S5_BYTES, 131_072);
        assert!(is_legal_transition(Profile::Mainline24x7, Profile::UltraIdle));
        assert!(is_legal_transition(Profile::UltraIdle, Profile::Mainline24x7));
        assert!(is_legal_transition(Profile::Mainline24x7, Profile::VpnEdge));
        assert!(is_legal_transition(Profile::VpnEdge, Profile::Mainline24x7));
        assert!(is_legal_transition(Profile::Mainline24x7, Profile::LabBench));
        assert!(is_legal_transition(Profile::LabBench, Profile::Mainline24x7));
        assert!(!is_legal_transition(Profile::VpnEdge, Profile::LabBench));
        assert!(!is_legal_transition(Profile::UltraIdle, Profile::VpnEdge));
        assert_eq!(Profile::Mainline24x7.edge_slice_budget(), (335_544_320, 402_653_184));
        assert_eq!(Profile::VpnEdge.edge_slice_budget(), (436_207_616, 536_870_912));
        assert_eq!(Profile::UltraIdle.dp_arena_target_bytes(), 262_144);
        assert_eq!(Profile::Mainline24x7.dp_arena_target_bytes(), 524_288);
        assert_eq!(Profile::LabBench.dp_arena_target_bytes(), 786_432);
        assert_eq!(Profile::UltraIdle.cpufreq_target_khz(), (500_000, 1_350_000));
        assert_eq!(Profile::Mainline24x7.cpufreq_target_khz(), (1_350_000, 1_350_000));
        for p in [
            Profile::Mainline24x7,
            Profile::UltraIdle,
            Profile::VpnEdge,
            Profile::LabBench,
        ] {
            assert_eq!(p.pwm1_enable_required(), 2);
        }
    }

    #[test]
    fn five_step_commit_and_noop() {
        let dir = TempDir(unique_dir("xr-prof-ok"));
        let mut be = MockBackend {
            s5_clean: true,
            ..Default::default()
        };
        let out = switch_profile(&dir.0, &mut be, Profile::VpnEdge).unwrap();
        assert_eq!(
            out,
            SwitchOutcome::Committed {
                txn_id: 1,
                from: Profile::Mainline24x7,
                to: Profile::VpnEdge
            }
        );
        assert_eq!(be.active, Profile::VpnEdge);
        assert!(!be.quiesce_held);
        let txn = read_txn(&dir.0).unwrap().unwrap();
        assert_eq!(txn.state, TxnState::Committed);
        assert_eq!(txn.step, 5);

        let noop = switch_profile(&dir.0, &mut be, Profile::VpnEdge).unwrap();
        assert_eq!(noop, SwitchOutcome::NoOp(Profile::VpnEdge));
    }

    #[test]
    fn step1_quiesce_timeout_returns_etimedout_and_keeps_origin() {
        let dir = TempDir(unique_dir("xr-prof-qto"));
        let mut be = MockBackend {
            active: Profile::Mainline24x7,
            fail_step: Some(1),
            s5_clean: true,
            ..Default::default()
        };
        let err = switch_profile(&dir.0, &mut be, Profile::UltraIdle).unwrap_err();
        assert!(err.contains("ETIMEDOUT"), "got: {err}");
        assert_eq!(be.active, Profile::Mainline24x7);
        assert!(!be.quiesce_held);
        assert!(!be.s2s3_zeroed);
    }

    #[test]
    fn step3_and_step5_failures_rollback_in_reverse_with_backoff() {
        let dir = TempDir(unique_dir("xr-prof-rb3"));
        let mut be = MockBackend {
            active: Profile::Mainline24x7,
            fail_step: Some(3),
            rollback_failures_remaining: 2,
            s5_clean: true,
            ..Default::default()
        };
        let mut sleeps = Vec::new();
        let err = switch_profile_with_sleeper(&dir.0, &mut be, Profile::VpnEdge, |d| {
            sleeps.push(d.as_millis() as u64);
        })
        .unwrap_err();
        assert!(err.contains("rolled back"), "got: {err}");
        assert_eq!(sleeps, vec![200, 500]);
        assert_eq!(be.active, Profile::Mainline24x7);
        assert!(!be.quiesce_held);
        assert_eq!(read_txn(&dir.0).unwrap().unwrap().state, TxnState::RolledBack);

        let mut be5 = MockBackend {
            active: Profile::Mainline24x7,
            fail_step: Some(5),
            s5_clean: true,
            ..Default::default()
        };
        let err5 = switch_profile_with_sleeper(&dir.0, &mut be5, Profile::LabBench, |_| {})
            .unwrap_err();
        assert!(err5.contains("step 5"), "got: {err5}");
        assert!(be5.ops.contains(&"restore_watchdog".to_string()));
        assert_eq!(be5.active, Profile::Mainline24x7);
    }

    #[test]
    fn orphan_txn_after_sigkill_recovers_before_next_switch() {
        let dir = TempDir(unique_dir("xr-prof-orphan"));
        let orphan = TxnRecord {
            txn_id: 9,
            owner_pid: 4242,
            from: Profile::Mainline24x7,
            to: Profile::LabBench,
            step: 3,
            state: TxnState::Begin,
            ts_ms: 12345,
        };
        write_txn_atomic(&dir.0, &orphan).unwrap();
        let mut be = MockBackend {
            active: Profile::LabBench,
            s5_clean: true,
            ..Default::default()
        };
        let out = switch_profile_with_sleeper(&dir.0, &mut be, Profile::VpnEdge, |_| {}).unwrap();
        assert_eq!(
            out,
            SwitchOutcome::Committed {
                txn_id: 10,
                from: Profile::Mainline24x7,
                to: Profile::VpnEdge
            }
        );
        assert!(be.hw_mutex_released.contains(&4242));
    }

    #[test]
    fn lock_conflict_returns_ebusy() {
        let dir = TempDir(unique_dir("xr-prof-busy"));
        fs::create_dir_all(&dir.0).unwrap();
        let _held = FileLock::try_lock_exclusive(lock_path(&dir.0).to_str().unwrap()).unwrap();
        let mut be = MockBackend {
            s5_clean: true,
            ..Default::default()
        };
        let err = switch_profile(&dir.0, &mut be, Profile::VpnEdge).unwrap_err();
        assert!(err.contains("EBUSY"), "got: {err}");
    }

    #[test]
    fn parse_memory_events_counts() {
        let raw = "low 1\nhigh 4\nmax 2\noom 0\noom_kill 0\nunknown 99\n";
        let ev = parse_memory_events(raw);
        assert_eq!(
            ev,
            MemoryEvents {
                low: 1,
                high: 4,
                max: 2,
                oom: 0,
                oom_kill: 0
            }
        );
    }

    #[test]
    fn step5_commit_write_failure_still_releases_quiesce() {
        let dir = TempDir(unique_dir("xr-prof-commit-fail"));
        fs::create_dir_all(&dir.0).unwrap();
        fs::create_dir_all(txn_path(&dir.0)).unwrap();

        let mut be = MockBackend {
            active: Profile::VpnEdge,
            quiesce_held: true,
            s5_clean: true,
            ..Default::default()
        };
        let mut txn = TxnRecord {
            txn_id: 1,
            owner_pid: std::process::id(),
            from: Profile::Mainline24x7,
            to: Profile::VpnEdge,
            step: 5,
            state: TxnState::Begin,
            ts_ms: 100,
        };
        let err = finish_commit(&dir.0, &mut be, &mut txn).unwrap_err();
        assert!(err.contains("rename"), "expected rename error, got: {err}");
        assert!(!be.quiesce_held, "QUIESCE gate MUST be released on commit write error");
        assert!(be.ops.contains(&"release_quiesce".to_string()));
    }

    #[test]
    fn corrupt_txn_is_quarantined_and_recovers_before_next_switch() {
        let dir = TempDir(unique_dir("xr-prof-corrupt"));
        fs::create_dir_all(&dir.0).unwrap();
        fs::write(txn_path(&dir.0), "txn_id=12 owner_pid=99 from=MAINLINE").unwrap();

        let mut be = MockBackend {
            active: Profile::LabBench,
            quiesce_held: true,
            s5_clean: true,
            ..Default::default()
        };
        let out = switch_profile_with_sleeper(&dir.0, &mut be, Profile::VpnEdge, |_| {}).unwrap();
        assert_eq!(
            out,
            SwitchOutcome::Committed {
                txn_id: 1,
                from: Profile::Mainline24x7,
                to: Profile::VpnEdge
            }
        );
        assert!(!be.quiesce_held);
        assert!(be.ops.contains(&"restore_watchdog".to_string()));

        let quarantined_count = fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("xr-profile.txn.corrupt."))
            .count();
        assert_eq!(quarantined_count, 1, "expected exactly 1 quarantined corrupt txn file");
    }

    #[test]
    fn status_subcommand_handles_corrupt_txn_gracefully() {
        let dir = TempDir(unique_dir("xr-prof-status-corrupt"));
        fs::create_dir_all(&dir.0).unwrap();
        fs::write(txn_path(&dir.0), "truncated=garbage").unwrap();
        let args = vec![
            "--run-dir".to_string(),
            dir.0.to_string_lossy().into_owned(),
            "status".to_string(),
        ];
        assert!(run(&args).is_ok());
    }

    #[test]
    fn grill01_branch_a_entry_cooldown_and_exit() {
        let mut t = base_idle_telemetry();
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &t),
            UltraIdleAction::EnterUltraIdle
        );

        // Cooldown < 120s blocks re-entry (strict >= 30s hysteresis + 120s Branch A cooldown).
        t.cooldown_elapsed_secs = 119;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &t),
            UltraIdleAction::Stay
        );
        t.cooldown_elapsed_secs = 29;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &t),
            UltraIdleAction::Stay
        );

        // High STA or throughput >= 5 Mbps blocks Branch A entry.
        t.cooldown_elapsed_secs = 120;
        t.wifi_active_sta = 3;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &t),
            UltraIdleAction::Stay
        );
        t.wifi_active_sta = 2;
        t.throughput_mbps = 5;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &t),
            UltraIdleAction::Stay
        );

        // Sustained traffic burst > 25 Mbps for >= 3s exits UltraIdle.
        let mut u = base_idle_telemetry();
        u.current_profile = Profile::UltraIdle;
        u.throughput_mbps = 26;
        u.burst_sustain_secs = 2;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &u),
            UltraIdleAction::Stay
        );
        u.burst_sustain_secs = 3;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &u),
            UltraIdleAction::RetreatToMainline(RetreatReason::SustainedTrafficBurst)
        );
    }

    #[test]
    fn grill01_branch_b_and_c_policies() {
        let mut t = base_idle_telemetry();
        // Branch B never auto-enters from Mainline24x7.
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchB, &t),
            UltraIdleAction::Stay
        );
        // Branch B still forces thermal retreat if manually in UltraIdle.
        t.current_profile = Profile::UltraIdle;
        t.eff_temp_mc = 65_001;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchB, &t),
            UltraIdleAction::RetreatToMainline(RetreatReason::ThermalRetreat)
        );

        // Branch C: 01:00..07:00 window, cooldown 300s, idle >= 30s, < 20 Mbps.
        let mut c = base_idle_telemetry();
        c.throughput_mbps = 19;
        c.idle_sustain_secs = 30;
        c.cooldown_elapsed_secs = 299;
        c.hour_of_day = 2;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchC, &c),
            UltraIdleAction::Stay
        );
        c.cooldown_elapsed_secs = 300;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchC, &c),
            UltraIdleAction::EnterUltraIdle
        );

        // Leaving 01:00..07:00 window exits UltraIdle; hour 6 stays inside, hour 0/7/23 exit.
        c.current_profile = Profile::UltraIdle;
        c.hour_of_day = 6;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchC, &c),
            UltraIdleAction::Stay
        );
        for outside_hour in [0u8, 7u8, 23u8] {
            c.hour_of_day = outside_hour;
            assert_eq!(
                evaluate_ultra_idle_transition(Grill01Policy::BranchC, &c),
                UltraIdleAction::RetreatToMainline(RetreatReason::OutsideNightWindow)
            );
        }

        // > 100 Mbps for 5s inside window exits UltraIdle.
        c.hour_of_day = 3;
        c.throughput_mbps = 101;
        c.burst_sustain_secs = 5;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchC, &c),
            UltraIdleAction::RetreatToMainline(RetreatReason::SustainedTrafficBurst)
        );
    }

    #[test]
    fn thermal_boundary_fan_guard_spi23_exp_gates_and_star_topology_refusal() {
        let mut u = base_idle_telemetry();
        u.current_profile = Profile::UltraIdle;
        u.cooldown_elapsed_secs = 0;

        // Exact boundary: eff_temp == 65_000 mC (real 80.0 C) stays; 65_001 mC retreats immediately.
        u.eff_temp_mc = 65_000;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &u),
            UltraIdleAction::Stay
        );
        u.eff_temp_mc = 65_001;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &u),
            UltraIdleAction::RetreatToMainline(RetreatReason::ThermalRetreat)
        );

        // pwm1_enable = 0 or 1 immediately forces retreat (bypasses cooldown).
        u.eff_temp_mc = 40_000;
        for bad_pwm in [0u32, 1u32] {
            u.pwm1_enable = bad_pwm;
            assert_eq!(
                evaluate_ultra_idle_transition(Grill01Policy::BranchA, &u),
                UltraIdleAction::RetreatToMainline(RetreatReason::FanGuardViolation)
            );
        }
        u.pwm1_enable = 2;

        // SPI 23 / burst event forces immediate wakeup retreat.
        u.burst_or_spi23_event = true;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &u),
            UltraIdleAction::RetreatToMainline(RetreatReason::Spi23OrBurstWakeup)
        );
        u.burst_or_spi23_event = false;

        // IDEA-WIFI-14 & IDEA-PWR-20 enabled while in UltraIdle force immediate retreat.
        u.exp_pcie_aspm_night = true;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &u),
            UltraIdleAction::RetreatToMainline(RetreatReason::ExperimentalGateViolation)
        );
        u.exp_pcie_aspm_night = false;
        u.exp_night_minimal_mode = true;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &u),
            UltraIdleAction::RetreatToMainline(RetreatReason::ExperimentalGateViolation)
        );

        // IDEA-WIFI-14 & IDEA-PWR-20 flags refuse entry and force retreat.
        let mut m = base_idle_telemetry();
        m.exp_pcie_aspm_night = true;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &m),
            UltraIdleAction::RefuseEntry(RefuseReason::ExperimentalGateViolation)
        );
        m.exp_pcie_aspm_night = false;
        m.exp_night_minimal_mode = true;
        assert_eq!(
            evaluate_ultra_idle_transition(Grill01Policy::BranchA, &m),
            UltraIdleAction::RefuseEntry(RefuseReason::ExperimentalGateViolation)
        );

        // Star topology: VpnEdge and LabBench can never transition directly to UltraIdle.
        for non_mainline in [Profile::VpnEdge, Profile::LabBench] {
            let mut s = base_idle_telemetry();
            s.current_profile = non_mainline;
            assert_eq!(
                evaluate_ultra_idle_transition(Grill01Policy::BranchA, &s),
                UltraIdleAction::RefuseEntry(RefuseReason::NotInMainline)
            );
        }
    }

    #[test]
    fn audit_checks_healthy_violations_symlink_and_fail_open() {
        let dir = TempDir(unique_dir("xr-prof-audit"));
        let sr = dir.0.join("sysroot");
        let run_dir = dir.0.join("run");
        fs::create_dir_all(sr.join("etc/config")).unwrap();
        fs::create_dir_all(sr.join("proc")).unwrap();
        fs::create_dir_all(sr.join("sys/module/pcie_aspm/parameters")).unwrap();
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::create_dir_all(sr.join("sys/devices/system/cpu/cpufreq/policy0")).unwrap();

        fs::write(
            sr.join("etc/config/xr_exp"),
            "config wifi 'wifi'\n\toption pcie_aspm_night '0'\nconfig pwr 'pwr'\n\toption night_minimal '0'\n",
        )
        .unwrap();
        fs::write(sr.join("proc/cmdline"), "console=ttyS0,115200\n").unwrap();
        fs::write(
            sr.join("sys/module/pcie_aspm/parameters/policy"),
            "default [performance] powersave powersupersave\n",
        )
        .unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/name"), "nct7802\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "2\n").unwrap();
        fs::write(
            sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq"),
            "1350000\n",
        )
        .unwrap();

        let opts = AuditOptions {
            run_dir: run_dir.clone(),
            sysroot: Some(sr.clone()),
            ..Default::default()
        };
        let ok = run_ultra_idle_audit(&opts);
        assert_eq!(ok.status, "OK", "findings: {:?}", ok.findings);
        assert!(ok.findings.is_empty());

        // Missing sysroot nodes -> Fail-Open OK with "unavailable".
        let missing_opts = AuditOptions {
            run_dir: dir.0.join("run-empty"),
            sysroot: Some(dir.0.join("nonexistent-sysroot")),
            ..Default::default()
        };
        let fo = run_ultra_idle_audit(&missing_opts);
        assert_eq!(fo.status, "OK");
        assert_eq!(fo.aspm_policy, "unavailable");
        assert_eq!(fo.pwm1_enable, "unavailable");

        // Violation: IDEA-WIFI-14=1, ASPM=powersave, pwm1_enable=1.
        fs::write(
            sr.join("etc/config/xr_exp"),
            "config wifi 'wifi'\n\toption pcie_aspm_night '1'\nconfig pwr 'pwr'\n\toption night_minimal '1'\n",
        )
        .unwrap();
        fs::write(
            sr.join("sys/module/pcie_aspm/parameters/policy"),
            "default performance [powersave] powersupersave\n",
        )
        .unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "1\n").unwrap();
        let bad = run_ultra_idle_audit(&opts);
        assert_eq!(bad.status, "WARN");
        assert!(bad.findings.iter().any(|f| f == "idea_wifi_14_enabled_uci"));
        assert!(bad.findings.iter().any(|f| f == "idea_pwr_20_enabled_uci"));
        assert!(bad.findings.iter().any(|f| f.starts_with("aspm_not_performance:")));
        assert!(bad.findings.iter().any(|f| f.starts_with("fan_guard_violation:")));

        // ASPM empty file and bracketless text -> WARN aspm_policy_unparseable (never panics).
        for raw_aspm in ["", "performance powersave\n"] {
            let aspm_bad = dir.0.join("aspm_bad");
            fs::write(&aspm_bad, raw_aspm).unwrap();
            let aspm_opts = AuditOptions {
                run_dir: dir.0.join("run-aspm"),
                sysroot: Some(dir.0.join("nonexistent-sysroot")),
                aspm_policy_path: Some(aspm_bad),
                ..Default::default()
            };
            let rep = run_ultra_idle_audit(&aspm_opts);
            assert_eq!(rep.status, "WARN");
            assert!(rep.findings.iter().any(|f| f == "aspm_policy_unparseable"));
        }

        // Symlink rejection.
        let real_target = dir.0.join("real_pwm");
        let link_pwm = dir.0.join("link_pwm");
        fs::write(&real_target, "2\n").unwrap();
        symlink(&real_target, &link_pwm).unwrap();
        let sym_opts = AuditOptions {
            run_dir: dir.0.join("run-sym"),
            sysroot: Some(dir.0.join("nonexistent-sysroot")),
            pwm_enable_path: Some(link_pwm),
            ..Default::default()
        };
        let sym_rep = run_ultra_idle_audit(&sym_opts);
        assert_eq!(sym_rep.status, "WARN");
        assert!(sym_rep
            .findings
            .iter()
            .any(|f| f.starts_with("pwm_enable_untrusted_path:")));
    }

    #[test]
    fn sysroot_backend_five_step_switch_and_rollback() {
        let dir = TempDir(unique_dir("xr-prof-sysroot-be"));
        let run_dir = dir.0.join("run");
        let sr = dir.0.join("sysroot");
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::create_dir_all(sr.join("sys/module/pcie_aspm/parameters")).unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/name"), "nct7802\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "2\n").unwrap();
        fs::write(
            sr.join("sys/module/pcie_aspm/parameters/policy"),
            "default [performance] powersave\n",
        )
        .unwrap();

        // Dry-run MAINLINE -> ULTRA-IDLE -> refuse direct VPN-EDGE -> back to MAINLINE.
        let mut be = SysrootProfileBackend::new(&run_dir, Some(sr.clone()), true);
        let out1 = switch_profile(&run_dir, &mut be, Profile::UltraIdle).unwrap();
        assert_eq!(
            out1,
            SwitchOutcome::Committed {
                txn_id: 1,
                from: Profile::Mainline24x7,
                to: Profile::UltraIdle
            }
        );
        let illegal = switch_profile(&run_dir, &mut be, Profile::VpnEdge).unwrap_err();
        assert!(illegal.contains("EINVAL"), "got: {illegal}");
        let out2 = switch_profile(&run_dir, &mut be, Profile::Mainline24x7).unwrap();
        assert_eq!(
            out2,
            SwitchOutcome::Committed {
                txn_id: 2,
                from: Profile::UltraIdle,
                to: Profile::Mainline24x7
            }
        );

        // Inject pwm1_enable=1 -> Step 4 invariant fails and rolls back to MAINLINE-24X7.
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "1\n").unwrap();
        let mut be_bad = SysrootProfileBackend::new(&run_dir, Some(sr), true);
        let err = switch_profile_with_sleeper(&run_dir, &mut be_bad, Profile::UltraIdle, |_| {})
            .unwrap_err();
        assert!(err.contains("step 4 verify failed"), "got: {err}");
        assert_eq!(be_bad.current_profile().unwrap(), Profile::Mainline24x7);
        assert!(read_txn(&run_dir).unwrap().is_none());
        assert_eq!(
            read_txn_file(&run_dir, DRYRUN_TXN_FILENAME)
                .unwrap()
                .unwrap()
                .state,
            TxnState::RolledBack
        );
    }

    #[test]
    fn lab_bench_admission_checks_all_six_rejection_branches_and_boundary() {
        // Exact boundary eff_temp_mc == 65_000 (real 80 C) passes.
        assert!(evaluate_lab_bench_admission(
            Profile::Mainline24x7,
            0,
            65_000,
            2,
            false,
            false
        )
        .is_ok());

        // 1. Non-Mainline profile -> EINVAL.
        for p in [Profile::UltraIdle, Profile::VpnEdge, Profile::LabBench] {
            let err = evaluate_lab_bench_admission(p, 0, 45_000, 2, false, false).unwrap_err();
            assert!(err.contains("EINVAL"), "profile {:?} got: {err}", p);
        }

        // 2. S4 AOT loaded_mask != 0 -> EBUSY.
        let err_s4 =
            evaluate_lab_bench_admission(Profile::Mainline24x7, 0x3, 45_000, 2, false, false)
                .unwrap_err();
        assert!(err_s4.contains("EBUSY"), "got: {err_s4}");

        // 3. pwm1_enable != 2 -> EPERM.
        for bad_pwm in [0u32, 1u32] {
            let err =
                evaluate_lab_bench_admission(Profile::Mainline24x7, 0, 45_000, bad_pwm, false, false)
                    .unwrap_err();
            assert!(err.contains("EPERM"), "pwm {bad_pwm} got: {err}");
        }

        // 4. Over-temperature 65_001 mC -> EPERM.
        let err_temp =
            evaluate_lab_bench_admission(Profile::Mainline24x7, 0, 65_001, 2, false, false)
                .unwrap_err();
        assert!(err_temp.contains("EPERM"), "got: {err_temp}");

        // 5. CANON-042 active -> EPERM.
        let err_xdp =
            evaluate_lab_bench_admission(Profile::Mainline24x7, 0, 45_000, 2, true, false)
                .unwrap_err();
        assert!(err_xdp.contains("CANON-042"), "got: {err_xdp}");

        // 6. Wave 3 NPU experimental flags enabled -> EPERM.
        let err_exp =
            evaluate_lab_bench_admission(Profile::Mainline24x7, 0, 45_000, 2, false, true)
                .unwrap_err();
        assert!(err_exp.contains("IDEA-EDGE-24"), "got: {err_exp}");
    }

    #[test]
    fn lab_bench_full_lifecycle_enter_refuse_vpn_exit_256k_zero_and_s5_moat() {
        let dir = TempDir(unique_dir("xr-prof-lab-cycle"));
        let run_dir = dir.0.join("run");
        let sr = dir.0.join("sysroot");
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::create_dir_all(sr.join("sys/module/pcie_aspm/parameters")).unwrap();
        fs::create_dir_all(sr.join("sys/kernel/debug")).unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/name"), "nct7802\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "2\n").unwrap();
        fs::write(
            sr.join("sys/module/pcie_aspm/parameters/policy"),
            "default [performance] powersave\n",
        )
        .unwrap();
        fs::write(sr.join("sys/kernel/debug/xr1710g_dp_arena_s5_bytes"), "0\n").unwrap();

        let mut be = SysrootProfileBackend::new(&run_dir, Some(sr.clone()), true);
        assert_eq!(be.current_profile().unwrap(), Profile::Mainline24x7);

        // Enter LAB-BENCH.
        let entered = switch_profile(&run_dir, &mut be, Profile::LabBench).unwrap();
        assert_eq!(
            entered,
            SwitchOutcome::Committed {
                txn_id: 1,
                from: Profile::Mainline24x7,
                to: Profile::LabBench,
            }
        );

        // Direct LAB-BENCH -> VPN-EDGE refused with EINVAL.
        let bad = switch_profile(&run_dir, &mut be, Profile::VpnEdge).unwrap_err();
        assert!(bad.contains("EINVAL"), "got: {bad}");

        // Prepare ABI v2 mock transport with non-zero S2+S3 scratchpad and intact S0/S1 & S4 sentinels.
        let mut mock = MockTransport::with_abi_v2();
        let mut arena = vec![0u8; crate::abi::WrDramWindow::DpArena.size_bytes() as usize];
        arena[0..LAB_BENCH_S2_S3_OFFSET as usize].fill(0xCC);
        arena[LAB_BENCH_S2_S3_OFFSET as usize
            ..(LAB_BENCH_S2_S3_OFFSET + LAB_BENCH_S2_S3_BYTES) as usize]
            .fill(0x77);
        mock.wr_dram
            .insert(crate::abi::WrDramWindow::DpArena as u32, arena);

        // 4-step exit restores MAINLINE-24X7 and zeroes 256 KiB S2+S3 with S5 == 0 B.
        let report = execute_lab_bench_exit(&run_dir, &mut be, Some(&mut mock), false).unwrap();
        assert_eq!(report.s2_s3_zeroed_bytes, 262_144);
        assert_eq!(report.planned_zero_bytes, 262_144);
        assert_eq!(report.s5_guard_bytes, None);
        assert!(!report.s5_bytes_verified);
        assert!(report.mainline_restored);
        assert_eq!(report.production_residue_bytes, 0);
        assert_eq!(report.production_residue_cpu, 0);
        assert_eq!(report.flash_writes, 0);
        assert_eq!(be.current_profile().unwrap(), Profile::Mainline24x7);

        let after = mock
            .wr_dram
            .get(&(crate::abi::WrDramWindow::DpArena as u32))
            .unwrap();
        assert!(after[0..LAB_BENCH_S2_S3_OFFSET as usize]
            .iter()
            .all(|&b| b == 0xCC));
        assert!(after[LAB_BENCH_S2_S3_OFFSET as usize
            ..(LAB_BENCH_S2_S3_OFFSET + LAB_BENCH_S2_S3_BYTES) as usize]
            .iter()
            .all(|&b| b == 0x00));
    }

    #[test]
    fn audit_wave3_npu_flags_uci_and_cmdline_positive_negative_and_compat() {
        let dir = TempDir(unique_dir("xr-prof-npu-audit"));
        let sr = dir.0.join("sysroot");
        let run_dir = dir.0.join("run");
        fs::create_dir_all(sr.join("etc/config")).unwrap();
        fs::create_dir_all(sr.join("proc")).unwrap();

        // All 3 Wave 3 NPU flags == '0' -> OK.
        fs::write(
            sr.join("etc/config/xr_exp"),
            "config wifi 'wifi'\n\toption pcie_aspm_night '0'\nconfig pwr 'pwr'\n\toption night_minimal '0'\nconfig npu 'npu'\n\toption micro_orch '0'\n\toption clk_dvfs '0'\n\toption therm_dvfs '0'\n",
        )
        .unwrap();
        fs::write(
            sr.join("proc/cmdline"),
            "console=ttyS0,115200 xr_exp.npu_micro_orch=0 xr_exp.npu_clk_dvfs=0 xr_exp.npu_therm_dvfs=0\n",
        )
        .unwrap();
        let opts = AuditOptions {
            run_dir: run_dir.clone(),
            sysroot: Some(sr.clone()),
            ..Default::default()
        };
        let ok = run_ultra_idle_audit(&opts);
        assert_eq!(ok.status, "OK", "findings: {:?}", ok.findings);
        assert!(ok.findings.is_empty());

        // Each Wave 3 NPU UCI flag == '1' triggers its exact finding.
        for (opt, expected_finding) in [
            ("micro_orch", "idea_edge_24_enabled_uci"),
            ("clk_dvfs", "idea_npu_15_enabled_uci"),
            ("therm_dvfs", "idea_pwr_22_enabled_uci"),
        ] {
            fs::write(
                sr.join("etc/config/xr_exp"),
                format!("config npu 'npu'\n\toption {opt} '1'\n"),
            )
            .unwrap();
            let rep = run_ultra_idle_audit(&opts);
            assert_eq!(rep.status, "WARN");
            assert!(
                rep.findings.iter().any(|f| f == expected_finding),
                "opt={opt} findings={:?}",
                rep.findings
            );
        }

        // Reset UCI to '0', test each cmdline override.
        fs::write(
            sr.join("etc/config/xr_exp"),
            "config npu 'npu'\n\toption micro_orch '0'\n\toption clk_dvfs '0'\n\toption therm_dvfs '0'\n",
        )
        .unwrap();
        for (param, expected_finding) in [
            ("xr_exp.npu_micro_orch=1", "idea_edge_24_enabled_cmdline"),
            ("xr_exp.npu_clk_dvfs=1", "idea_npu_15_enabled_cmdline"),
            ("xr_exp.npu_therm_dvfs=1", "idea_pwr_22_enabled_cmdline"),
        ] {
            fs::write(sr.join("proc/cmdline"), format!("console=ttyS0 {param}\n")).unwrap();
            let rep = run_ultra_idle_audit(&opts);
            assert_eq!(rep.status, "WARN");
            assert!(
                rep.findings.iter().any(|f| f == expected_finding),
                "param={param} findings={:?}",
                rep.findings
            );
        }

        // CLI lab-bench plan / --xdp refusal check.
        assert!(run(&[
            "lab-bench".into(),
            "plan".into(),
            "--duration".into(),
            "15".into(),
            "--json".into(),
        ])
        .is_ok());
        let xdp_err = run(&["lab-bench".into(), "plan".into(), "--xdp".into()]).unwrap_err();
        assert!(xdp_err.contains("CANON-042"), "got: {xdp_err}");

        // Fail-closed: missing pwm1_enable in sysroot must refuse lab-bench enter with EPERM.
        let missing_pwm_err = run(&[
            "--run-dir".into(),
            run_dir.to_string_lossy().into_owned(),
            "lab-bench".into(),
            "enter".into(),
            "--sysroot".into(),
            sr.to_string_lossy().into_owned(),
            "--mock-transport".into(),
            "--dry-run".into(),
        ])
        .unwrap_err();
        assert!(
            missing_pwm_err.contains("EPERM"),
            "missing pwm1_enable must fail-closed, got: {missing_pwm_err}"
        );

        // Duplicate option in xr_exp must not inflate deduplicated option count.
        let (dedup_cnt, dedup_nz) = check_all_15_xr_exp_options(
            "config npu 'npu'\n\toption micro_orch '0'\n\toption micro_orch '0'\n",
        );
        assert_eq!(dedup_cnt, 1);
        assert!(dedup_nz.is_empty());
    }

    #[test]
    fn wf10_xr_exp_cmdline_and_sysfs_muru_gates() {
        let dir = TempDir(unique_dir("xr-prof-wf10"));
        let sr = dir.0.join("sysroot");
        let run_dir = dir.0.join("run");
        fs::create_dir_all(sr.join("etc/config")).unwrap();
        fs::create_dir_all(sr.join("proc")).unwrap();
        fs::create_dir_all(sr.join("sys/module/mt7996e/parameters")).unwrap();
        fs::create_dir_all(sr.join("sys/module/mt7996/parameters")).unwrap();

        let all_15_zero = "\
config dma 'dma'
\toption arena_snap '0'
\toption gdma_dmaengine '0'
\toption zram_precopy '0'
\toption emi_arb '0'
\toption ch7_crash_dump '0'
config stor 'stor'
\toption sidly_probe '0'
config phy 'phy'
\toption tdr_led '0'
config wifi 'wifi'
\toption pcie_aspm_night '0'
\toption ul_ofdma '0'
\toption ul_mimo '0'
config pwr 'pwr'
\toption night_minimal '0'
config ops 'ops'
\toption diag_beacon '0'
config npu 'npu'
\toption micro_orch '0'
\toption clk_dvfs '0'
\toption therm_dvfs '0'
";
        let (cnt, nz) = check_all_15_xr_exp_options(all_15_zero);
        assert_eq!(cnt, 15);
        assert!(nz.is_empty());

        fs::write(sr.join("etc/config/xr_exp"), all_15_zero).unwrap();
        fs::write(
            sr.join("proc/cmdline"),
            "console=ttyS0,115200 mt7996e.muru_ul_ofdma=0 mt7996e.muru_ul_mimo=N\n",
        )
        .unwrap();
        fs::write(sr.join("sys/module/mt7996e/parameters/muru_ul_ofdma"), "N\n").unwrap();
        fs::write(sr.join("sys/module/mt7996e/parameters/muru_ul_mimo"), "0\n").unwrap();

        let opts = AuditOptions {
            run_dir,
            sysroot: Some(sr.clone()),
            ..Default::default()
        };
        let ok = run_ultra_idle_audit(&opts);
        assert_eq!(ok.status, "OK", "findings: {:?}", ok.findings);

        // UCI wifi.ul_ofdma='1' and wifi.ul_mimo='1' must fail closed.
        for opt in ["ul_ofdma", "ul_mimo"] {
            let mut bad_txt = all_15_zero.to_string();
            bad_txt = bad_txt.replace(&format!("option {opt} '0'"), &format!("option {opt} '1'"));
            let (bcnt, bnz) = check_all_15_xr_exp_options(&bad_txt);
            assert_eq!(bcnt, 15);
            assert_eq!(bnz, vec![format!("xr_exp_nonzero:wifi.{opt}=1")]);
            fs::write(sr.join("etc/config/xr_exp"), &bad_txt).unwrap();
            let rep = run_ultra_idle_audit(&opts);
            assert_eq!(rep.status, "WARN");
            assert_eq!(rep.xr_exp_status, "violation");
            assert!(
                rep.findings.contains(&format!("xr_exp_nonzero:wifi.{opt}=1")),
                "opt={opt} findings={:?}",
                rep.findings
            );
        }
        fs::write(sr.join("etc/config/xr_exp"), all_15_zero).unwrap();

        // /proc/cmdline overrides for both mt7996e and mt7996 module names.
        for (tok, expected) in [
            ("mt7996e.muru_ul_ofdma=1", "wf10_ul_ofdma_enabled_cmdline"),
            ("mt7996.muru_ul_ofdma=1", "wf10_ul_ofdma_enabled_cmdline"),
            ("mt7996e.muru_ul_mimo=Y", "wf10_ul_mimo_enabled_cmdline"),
            ("mt7996.muru_ul_mimo=1", "wf10_ul_mimo_enabled_cmdline"),
        ] {
            fs::write(sr.join("proc/cmdline"), format!("console=ttyS0 {tok}\n")).unwrap();
            let rep = run_ultra_idle_audit(&opts);
            assert_eq!(rep.status, "WARN");
            assert_eq!(rep.cmdline_status, "violation");
            assert!(
                rep.findings.iter().any(|f| f == expected),
                "tok={tok} findings={:?}",
                rep.findings
            );
        }
        fs::write(sr.join("proc/cmdline"), "console=ttyS0,115200\n").unwrap();

        // Sysfs live module params (Y / 1 rejected, symlink rejected).
        fs::write(sr.join("sys/module/mt7996e/parameters/muru_ul_ofdma"), "Y\n").unwrap();
        let rep = run_ultra_idle_audit(&opts);
        assert_eq!(rep.status, "WARN");
        assert!(
            rep.findings
                .iter()
                .any(|f| f == "wf10_muru_enabled_sysfs:mt7996e.muru_ul_ofdma=Y"),
            "findings={:?}",
            rep.findings
        );
        fs::write(sr.join("sys/module/mt7996e/parameters/muru_ul_ofdma"), "N\n").unwrap();

        fs::write(sr.join("sys/module/mt7996/parameters/muru_ul_mimo"), "1\n").unwrap();
        let rep2 = run_ultra_idle_audit(&opts);
        assert_eq!(rep2.status, "WARN");
        assert!(
            rep2.findings
                .iter()
                .any(|f| f == "wf10_muru_enabled_sysfs:mt7996.muru_ul_mimo=1"),
            "findings={:?}",
            rep2.findings
        );
        fs::remove_file(sr.join("sys/module/mt7996/parameters/muru_ul_mimo")).unwrap();

        let target = dir.0.join("fake_param");
        fs::write(&target, "N\n").unwrap();
        fs::remove_file(sr.join("sys/module/mt7996e/parameters/muru_ul_mimo")).unwrap();
        symlink(&target, sr.join("sys/module/mt7996e/parameters/muru_ul_mimo")).unwrap();
        let rep3 = run_ultra_idle_audit(&opts);
        assert_eq!(rep3.status, "WARN");
        assert!(
            rep3.findings
                .iter()
                .any(|f| f.starts_with("sysfs_param_untrusted:mt7996e.muru_ul_mimo:")),
            "findings={:?}",
            rep3.findings
        );
    }

    #[test]
    fn fix_t02_w3_b2_override_rejection_real_thermal_and_canon042_detection() {
        let dir = TempDir(unique_dir("xr-prof-w3b2"));
        let sr = dir.0.join("sysroot");
        let run_dir = dir.0.join("run");
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::create_dir_all(sr.join("sys/class/thermal/thermal_zone0")).unwrap();
        fs::create_dir_all(sr.join("etc/config")).unwrap();
        fs::create_dir_all(sr.join("var/run")).unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/name"), "nct7802\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "2\n").unwrap();
        fs::write(sr.join("sys/class/thermal/thermal_zone0/temp"), "45000\n").unwrap();

        let sr_s = sr.to_string_lossy().into_owned();
        let rd_s = run_dir.to_string_lossy().into_owned();

        // 1. Override flags without --dry-run MUST be rejected with EPERM.
        for (flag, val) in [
            ("--eff-temp-mc", "30000"),
            ("--pwm1-enable", "2"),
            ("--aot-mask", "0"),
        ] {
            let err = run(&[
                "--run-dir".into(),
                rd_s.clone(),
                "lab-bench".into(),
                "enter".into(),
                "--sysroot".into(),
                sr_s.clone(),
                "--mock-transport".into(),
                flag.into(),
                val.into(),
            ])
            .unwrap_err();
            assert!(
                err.contains("EPERM") && err.contains("--dry-run"),
                "flag {flag} got: {err}"
            );
        }

        // 2. Real thermal sensor readback: over-temp 65001 mC blocks enter.
        fs::write(sr.join("sys/class/thermal/thermal_zone0/temp"), "65001\n").unwrap();
        assert_eq!(read_max_effective_temp_mc(Some(&sr)).unwrap(), 65_001);
        let err_hot = run(&[
            "--run-dir".into(),
            rd_s.clone(),
            "lab-bench".into(),
            "enter".into(),
            "--sysroot".into(),
            sr_s.clone(),
            "--mock-transport".into(),
        ])
        .unwrap_err();
        assert!(err_hot.contains("thermal guard"), "got: {err_hot}");

        // Out-of-range thermal sensor fails closed.
        fs::write(sr.join("sys/class/thermal/thermal_zone0/temp"), "200000\n").unwrap();
        assert!(read_max_effective_temp_mc(Some(&sr)).is_err());

        // Symlink thermal sensor fails closed.
        let real_temp = dir.0.join("real_temp");
        fs::write(&real_temp, "40000\n").unwrap();
        fs::remove_file(sr.join("sys/class/thermal/thermal_zone0/temp")).unwrap();
        symlink(&real_temp, sr.join("sys/class/thermal/thermal_zone0/temp")).unwrap();
        assert!(read_max_effective_temp_mc(Some(&sr)).is_err());

        // Missing thermal sensor fails closed.
        fs::remove_file(sr.join("sys/class/thermal/thermal_zone0/temp")).unwrap();
        assert!(read_max_effective_temp_mc(Some(&sr)).is_err());

        // Restore valid thermal sensor (45000 mC) + nct7802 temp1_input (52000 mC -> max=52000).
        fs::write(sr.join("sys/class/thermal/thermal_zone0/temp"), "45000\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/temp1_input"), "52000\n").unwrap();
        assert_eq!(read_max_effective_temp_mc(Some(&sr)).unwrap(), 52_000);

        // 3. CANON-042 detection via UCI config & runtime state file.
        assert!(!detect_canon042_active(Some(&sr)).unwrap());
        fs::write(
            sr.join("etc/config/xr1710g-flow-cls"),
            "config classifier 'classifier'\n\toption xdp_flood_shield '1'\n",
        )
        .unwrap();
        assert!(detect_canon042_active(Some(&sr)).unwrap());
        let err_c042 = run(&[
            "--run-dir".into(),
            rd_s.clone(),
            "lab-bench".into(),
            "enter".into(),
            "--sysroot".into(),
            sr_s.clone(),
            "--mock-transport".into(),
        ])
        .unwrap_err();
        assert!(err_c042.contains("CANON-042"), "got: {err_c042}");

        // Clear UCI, activate runtime state file -> still detected.
        fs::write(
            sr.join("etc/config/xr1710g-flow-cls"),
            "config classifier 'classifier'\n\toption xdp_flood_shield '0'\n",
        )
        .unwrap();
        fs::write(sr.join("var/run/xr1710g-flow-cls.state"), "af_xdp_xsk=1\n").unwrap();
        assert!(detect_canon042_active(Some(&sr)).unwrap());

        // Symlink CANON-042 state file fails closed.
        let real_state = dir.0.join("real_state");
        fs::write(&real_state, "af_xdp_xsk=0\n").unwrap();
        fs::remove_file(sr.join("var/run/xr1710g-flow-cls.state")).unwrap();
        symlink(&real_state, sr.join("var/run/xr1710g-flow-cls.state")).unwrap();
        assert!(detect_canon042_active(Some(&sr)).is_err());
    }

    #[test]
    fn fix_t02_w1_m2_w2_f03_w3_m7_production_backend_and_lab_bench_exit() {
        let dir = TempDir(unique_dir("xr-prof-prod"));
        let sr = dir.0.join("sysroot");
        let run_dir = dir.0.join("run");
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::create_dir_all(sr.join("sys/module/pcie_aspm/parameters")).unwrap();
        fs::create_dir_all(sr.join("sys/devices/system/cpu/cpufreq/policy0")).unwrap();
        fs::create_dir_all(sr.join("sys/fs/cgroup/edge.slice")).unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/name"), "nct7802\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "2\n").unwrap();
        fs::write(
            sr.join("sys/module/pcie_aspm/parameters/policy"),
            "default [performance] powersave\n",
        )
        .unwrap();
        fs::write(
            sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_governor"),
            "performance\n",
        )
        .unwrap();
        fs::write(
            sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq"),
            "1350000\n",
        )
        .unwrap();
        fs::write(
            sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq"),
            "1350000\n",
        )
        .unwrap();
        fs::write(sr.join("sys/fs/cgroup/edge.slice/cgroup.freeze"), "0\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/edge.slice/memory.high"), "335544320\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/edge.slice/memory.max"), "402653184\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/edge.slice/cpu.max"), "160000 100000\n").unwrap();

        // 1. Non-dry-run SysrootProfileBackend without transport fails closed on zero & S5 verify.
        let mut be_no_t =
            SysrootProfileBackend::with_optional_transport(&run_dir, Some(sr.clone()), false, None);
        assert!(be_no_t.zero_dp_arena_s2_s3(T_ZERO_MS).is_err());
        assert!(be_no_t.verify_s5_zero().is_err());

        // 2. Non-dry-run SysrootProfileBackend with ABI v2 transport applies real cgroup2/cpufreq/edge-profile/watchdog.
        let mut be = SysrootProfileBackend::with_transport(
            &run_dir,
            Some(sr.clone()),
            false,
            Box::new(MockTransport::with_abi_v2()),
        );
        let out = switch_profile(&run_dir, &mut be, Profile::VpnEdge).unwrap();
        assert!(matches!(out, SwitchOutcome::Committed { to: Profile::VpnEdge, .. }));
        assert_eq!(be.last_zeroed_bytes(), 262_144);
        assert_eq!(
            fs::read_to_string(sr.join("sys/fs/cgroup/edge.slice/memory.high")).unwrap().trim(),
            "436207616"
        );
        assert_eq!(
            fs::read_to_string(sr.join("sys/fs/cgroup/edge.slice/memory.max")).unwrap().trim(),
            "536870912"
        );
        assert_eq!(
            fs::read_to_string(sr.join("sys/fs/cgroup/edge.slice/cpu.max")).unwrap().trim(),
            "160000 100000"
        );
        assert_eq!(
            fs::read_to_string(sr.join("sys/fs/cgroup/edge.slice/cgroup.freeze")).unwrap().trim(),
            "0"
        );
        assert_eq!(
            fs::read_to_string(run_dir.join("edge-profile")).unwrap().trim(),
            "vpn-edge"
        );
        assert!(run_dir.join("xr-profile.watchdog").exists());
        assert!(!run_dir.join("xr-profile.quiesce").exists());

        // 2b. arm_watchdog fails closed if nct7802 pwm1_enable != 2.
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "1\n").unwrap();
        assert!(be.arm_watchdog(Profile::VpnEdge, 500).is_err());
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "2\n").unwrap();

        // 2c. Real raw 128 KiB debugfs S5 node plugs directly into verify_s5_guard_bytes.
        let s5_raw = sr.join("sys/kernel/debug/airoha_npu/dp_arena_s5");
        fs::create_dir_all(s5_raw.parent().unwrap()).unwrap();
        let mut s5_buf = vec![0u8; DP_ARENA_S5_BYTES];
        fs::write(&s5_raw, &s5_buf).unwrap();
        assert_eq!(
            be.verify_s5_debugfs_only().unwrap(),
            Some(S5VerificationStatus::ByteVerifiedZero)
        );
        s5_buf[4096] = 0x55;
        fs::write(&s5_raw, &s5_buf).unwrap();
        assert!(be.verify_s5_debugfs_only().is_err());
        fs::remove_file(&s5_raw).unwrap();

        // 2d. Legacy decimal counter MUST NOT masquerade as ByteVerifiedZero (DSH M1).
        let s5_legacy = sr.join("sys/kernel/debug/xr1710g_dp_arena_s5_bytes");
        fs::write(&s5_legacy, "0\n").unwrap();
        assert_eq!(be.verify_s5_debugfs_only().unwrap(), None);
        fs::write(&s5_legacy, "16\n").unwrap();
        assert!(be.verify_s5_debugfs_only().is_err());
        fs::remove_file(&s5_legacy).unwrap();

        // 2e. Real xr1710g-flow-cls.init format ("<dev> <dir> <prio>") triggers CANON-042 (DSH m6).
        let fc_state = sr.join("var/run/xr1710g-flow-cls.state");
        fs::create_dir_all(fc_state.parent().unwrap()).unwrap();
        fs::write(&fc_state, "eth0 egress 1000\n").unwrap();
        assert_eq!(detect_canon042_active(Some(&sr)).unwrap(), true);
        fs::remove_file(&fc_state).unwrap();

        // Return to Mainline, then enter LabBench.
        switch_profile(&run_dir, &mut be, Profile::Mainline24x7).unwrap();

        // 3. execute_lab_bench_exit rejects when active profile != LabBench.
        let mut mock = MockTransport::with_abi_v2();
        let err_not_lab =
            execute_lab_bench_exit(&run_dir, &mut be, Some(&mut mock), false).unwrap_err();
        assert!(err_not_lab.contains("EINVAL"), "got: {err_not_lab}");

        // Enter LabBench.
        switch_profile(&run_dir, &mut be, Profile::LabBench).unwrap();

        // 4. execute_lab_bench_exit non-dry-run without transport fails closed (never fabricates 262144).
        let err_no_t = execute_lab_bench_exit(&run_dir, &mut be, None, false).unwrap_err();
        assert!(err_no_t.contains("EIO"), "got: {err_no_t}");

        // 5. Lock contention prevents S2+S3 zeroing before lock is acquired.
        let mut arena = vec![0u8; crate::abi::WrDramWindow::DpArena.size_bytes() as usize];
        arena[LAB_BENCH_S2_S3_OFFSET as usize
            ..(LAB_BENCH_S2_S3_OFFSET + LAB_BENCH_S2_S3_BYTES) as usize]
            .fill(0x99);
        mock.wr_dram
            .insert(crate::abi::WrDramWindow::DpArena as u32, arena);
        let held = FileLock::try_lock_exclusive(lock_path(&run_dir).to_str().unwrap()).unwrap();
        let err_busy =
            execute_lab_bench_exit(&run_dir, &mut be, Some(&mut mock), false).unwrap_err();
        assert!(err_busy.contains("EBUSY"), "got: {err_busy}");
        // S2+S3 MUST NOT have been zeroed before lock was acquired!
        assert!(mock
            .wr_dram
            .get(&(crate::abi::WrDramWindow::DpArena as u32))
            .unwrap()[LAB_BENCH_S2_S3_OFFSET as usize
            ..(LAB_BENCH_S2_S3_OFFSET + LAB_BENCH_S2_S3_BYTES) as usize]
            .iter()
            .all(|&b| b == 0x99));
        drop(held);

        // 6. Dry-run exit reports truthful s2_s3_zeroed_bytes == 0, planned_zero_bytes == 262_144, s5_bytes_verified == false.
        let mut be_dry =
            SysrootProfileBackend::with_optional_transport(&run_dir, Some(sr.clone()), true, None);
        let dry_rep = execute_lab_bench_exit(&run_dir, &mut be_dry, None, true).unwrap();
        assert_eq!(dry_rep.s2_s3_zeroed_bytes, 0);
        assert_eq!(dry_rep.planned_zero_bytes, 262_144);
        assert!(!dry_rep.s5_bytes_verified);
        assert_eq!(dry_rep.s5_verify_mode, "dry_run_unverified");
        assert!(dry_rep.mainline_restored);

        // 6b. Live exit without debugfs S5 node honestly reports s5_bytes_verified == false & abi_health_only_no_ro_dram_window.
        let live_rep = execute_lab_bench_exit(&run_dir, &mut be, Some(&mut mock), false).unwrap();
        assert_eq!(live_rep.s2_s3_zeroed_bytes, 262_144);
        assert_eq!(live_rep.planned_zero_bytes, 262_144);
        assert!(!live_rep.s5_bytes_verified);
        assert_eq!(live_rep.s5_verify_mode, "abi_health_only_no_ro_dram_window");
        assert!(live_rep.mainline_restored);

        // 6c. R2-B1: `run_switch LAB-BENCH` enforces W3-B2 admission gate (rejects when CANON-042 active).
        fs::create_dir_all(sr.join("sys/class/thermal/thermal_zone0")).unwrap();
        fs::write(sr.join("sys/class/thermal/thermal_zone0/temp"), "45000\n").unwrap();
        fs::create_dir_all(sr.join("etc/config")).unwrap();
        fs::write(
            sr.join("etc/config/xr1710g-flow-cls"),
            "config main 'global'\n\toption xdp_flood_shield '1'\n",
        )
        .unwrap();
        let sw_args: Vec<String> = vec![
            "switch".into(),
            "--sysroot".into(),
            sr.to_str().unwrap().into(),
            "--mock-transport".into(),
            "LAB-BENCH".into(),
        ];
        let err_sw_canon = run_switch(&run_dir, &sw_args).unwrap_err();
        assert!(err_sw_canon.contains("CANON-042"), "got: {err_sw_canon}");

        // 7. Missing nct7802 hwmon fails verify_invariants closed for non-Mainline targets.
        let sr_no_fan = dir.0.join("sysroot-nofan");
        fs::create_dir_all(sr_no_fan.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::write(sr_no_fan.join("sys/class/hwmon/hwmon0/name"), "cpu_thermal\n").unwrap();
        let be_nofan =
            SysrootProfileBackend::with_optional_transport(&run_dir, Some(sr_no_fan), true, None);
        let err_nofan = be_nofan.verify_invariants(Profile::UltraIdle, T_VERIFY_MS).unwrap_err();
        assert!(err_nofan.contains("nct7802"), "got: {err_nofan}");
    }

    #[test]
    fn fix_t02_w1_m5_w2_m05_uci_cmdline_hwmon_and_txn_hardening() {
        let dir = TempDir(unique_dir("xr-prof-m5"));
        let run_dir = dir.0.join("run");
        fs::create_dir_all(&run_dir).unwrap();

        // 1. write_txn_atomic sets 0o600 permissions; read_txn rejects symlinks.
        let rec = TxnRecord {
            txn_id: 1,
            owner_pid: std::process::id(),
            from: Profile::Mainline24x7,
            to: Profile::UltraIdle,
            step: 5,
            state: TxnState::Committed,
            ts_ms: 123,
        };
        write_txn_atomic(&run_dir, &rec).unwrap();
        let mode = fs::symlink_metadata(txn_path(&run_dir)).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600, "txn file must be mode 0600");

        let real_txn = dir.0.join("real.txn");
        fs::write(&real_txn, rec.format_kv()).unwrap();
        fs::remove_file(txn_path(&run_dir)).unwrap();
        symlink(&real_txn, txn_path(&run_dir)).unwrap();
        let err_sym = read_txn(&run_dir).unwrap_err();
        assert!(err_sym.contains("symlink"), "got: {err_sym}");

        // 2. Quote-aware UCI parsing: # inside quotes preserved, section reset on bare config.
        let uci = "config wifi 'wifi'\n\toption note \"keep # hash\"\n\toption pcie_aspm_night '0' # trailing comment\nconfig\n\toption clk_dvfs '1'\nconfig npu 'npu'\n\toption clk_dvfs '0'\n";
        let night = parse_xr_exp_night_flags(uci);
        assert_eq!(night.pcie_aspm_night.as_deref(), Some("0"));
        let npu = parse_xr_exp_npu_flags(uci);
        assert_eq!(npu.clk_dvfs.as_deref(), Some("0"));

        // 3. Cmdline bare flags == active; "00" / "off" / "false" == inactive.
        assert_eq!(parse_cmdline_night_flags("xr_exp.pcie_aspm_night"), (true, false));
        assert_eq!(parse_cmdline_night_flags("xr_exp.pcie_aspm_night=00 xr_exp.night_minimal=off"), (false, false));
        assert_eq!(parse_cmdline_npu_flags("xr_exp.npu_clk_dvfs xr_exp.npu_therm_dvfs=00"), (false, true, false));

        // 4. discover_pwm_enable_path skips non-nct7802 hwmon0 and selects nct7802 hwmon1.
        let sr = dir.0.join("sr-hwmon");
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon1")).unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/name"), "cpu_thermal\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "0\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon1/name"), "nct7802\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon1/pwm1_enable"), "2\n").unwrap();
        let found = discover_pwm_enable_path(Some(&sr)).unwrap();
        assert!(found.ends_with("hwmon1/pwm1_enable"), "got: {}", found.display());
    }

    #[test]
    fn fix_t11_ssot_child_slices_oom_external_sync_dryrun_and_errno() {
        let dir = TempDir(unique_dir("xr-prof-t11"));
        let run_dir = dir.0.join("run");
        let sr = dir.0.join("sr");
        fs::create_dir_all(&run_dir).unwrap();
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::create_dir_all(sr.join("sys/devices/system/cpu/cpufreq/policy0")).unwrap();
        for s in [
            "ctl.slice",
            "app.slice",
            "app.slice/proxy.slice",
            "app.slice/vpn.slice",
            "app.slice/dns.slice",
        ] {
            fs::create_dir_all(sr.join("sys/fs/cgroup").join(s)).unwrap();
        }
        for (pid, init_score) in [(101u32, "0\n"), (202, "0\n"), (303, "0\n"), (404, "0\n")] {
            let pdir = sr.join(format!("proc/{pid}"));
            fs::create_dir_all(&pdir).unwrap();
            fs::write(pdir.join("oom_score_adj"), init_score).unwrap();
        }
        fs::write(sr.join("sys/fs/cgroup/ctl.slice/cgroup.procs"), "101\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/proxy.slice/cgroup.procs"), "202\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/vpn.slice/cgroup.procs"), "303\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/dns.slice/cgroup.procs"), "404\n99999\n").unwrap();

        fs::write(sr.join("sys/class/hwmon/hwmon0/name"), "nct7802\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "2\n").unwrap();
        fs::write(sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_governor"), "performance\n").unwrap();
        fs::write(sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq"), "1350000\n").unwrap();
        fs::write(sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq"), "1350000\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/cgroup.freeze"), "0\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/cpu.max"), "160000 100000\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/memory.high"), "335544320\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/memory.max"), "402653184\n").unwrap();
        for (child, h, m) in Profile::Mainline24x7.edge_child_slice_budgets() {
            fs::write(sr.join("sys/fs/cgroup/app.slice").join(child).join("memory.high"), format!("{h}\n")).unwrap();
            fs::write(sr.join("sys/fs/cgroup/app.slice").join(child).join("memory.max"), format!("{m}\n")).unwrap();
        }

        // 1. N2: --dry-run isolates live xr-profile.txn & edge-profile via xr-profile.dryrun.txn.
        let mut be_dry = SysrootProfileBackend::with_optional_transport(&run_dir, Some(sr.clone()), true, None);
        let dry_out = switch_profile(&run_dir, &mut be_dry, Profile::VpnEdge).unwrap();
        assert!(matches!(dry_out, SwitchOutcome::Committed { to: Profile::VpnEdge, .. }));
        assert!(!run_dir.join(TXN_FILENAME).exists(), "dry-run must not write live txn");
        assert!(!run_dir.join(EDGE_PROFILE_FILENAME).exists(), "dry-run must not write edge-profile");
        assert!(run_dir.join(DRYRUN_TXN_FILENAME).exists(), "dry-run writes isolated dryrun txn");

        // 2. P-M2-1: Live switch to VPN-EDGE updates parent + child slices + OOM scores and cleans stale dryrun txn.
        let mut be = SysrootProfileBackend::with_transport(
            &run_dir,
            Some(sr.clone()),
            false,
            Box::new(MockTransport::with_abi_v2()),
        );
        let out = switch_profile(&run_dir, &mut be, Profile::VpnEdge).unwrap();
        assert!(matches!(out, SwitchOutcome::Committed { to: Profile::VpnEdge, .. }));
        assert!(!run_dir.join(DRYRUN_TXN_FILENAME).exists(), "live commit clears stale dryrun txn");
        assert_eq!(fs::read_to_string(sr.join("sys/fs/cgroup/app.slice/vpn.slice/memory.high")).unwrap().trim(), "134217728");
        assert_eq!(fs::read_to_string(sr.join("sys/fs/cgroup/app.slice/vpn.slice/memory.max")).unwrap().trim(), "167772160");
        assert_eq!(fs::read_to_string(sr.join("sys/fs/cgroup/app.slice/dns.slice/memory.high")).unwrap().trim(), "50331648");
        assert_eq!(fs::read_to_string(sr.join("proc/101/oom_score_adj")).unwrap().trim(), "-500");
        assert_eq!(fs::read_to_string(sr.join("proc/202/oom_score_adj")).unwrap().trim(), "600");
        assert_eq!(fs::read_to_string(sr.join("proc/303/oom_score_adj")).unwrap().trim(), "600");
        assert_eq!(fs::read_to_string(sr.join("proc/404/oom_score_adj")).unwrap().trim(), "800");

        // 3. Tighten back to MAINLINE-24X7 verifies child & parent tightening (N4).
        switch_profile(&run_dir, &mut be, Profile::Mainline24x7).unwrap();
        assert_eq!(fs::read_to_string(sr.join("sys/fs/cgroup/app.slice/vpn.slice/memory.high")).unwrap().trim(), "100663296");
        assert_eq!(fs::read_to_string(sr.join("sys/fs/cgroup/app.slice/vpn.slice/memory.max")).unwrap().trim(), "134217728");
        assert_eq!(fs::read_to_string(sr.join("sys/fs/cgroup/app.slice/dns.slice/memory.high")).unwrap().trim(), "33554432");

        // 4. P-M2-3: External xr-cgroup2 write of `edge-profile=vpn-edge` is observed as EXTERNAL_SYNC
        //    and subsequent switch to MAINLINE-24X7 commits instead of noop.
        fs::write(run_dir.join(EDGE_PROFILE_FILENAME), "vpn-edge\n").unwrap();
        let eff = resolve_effective_profile(&run_dir, false).unwrap();
        assert_eq!(eff.profile, Profile::VpnEdge);
        assert_eq!(eff.state, "EXTERNAL_SYNC");
        let mut be_ext = SysrootProfileBackend::with_transport(
            &run_dir,
            Some(sr.clone()),
            false,
            Box::new(MockTransport::with_abi_v2()),
        );
        let out_ret = switch_profile(&run_dir, &mut be_ext, Profile::Mainline24x7).unwrap();
        assert!(matches!(
            out_ret,
            SwitchOutcome::Committed { from: Profile::VpnEdge, to: Profile::Mainline24x7, .. }
        ));

        // 5. Unknown edge-profile token fails closed.
        fs::write(run_dir.join(EDGE_PROFILE_FILENAME), "bogus\n").unwrap();
        assert!(resolve_effective_profile(&run_dir, false).is_err());
        assert!(Profile::parse_edge_token("bogus").is_err());
        fs::write(run_dir.join(EDGE_PROFILE_FILENAME), "mainline-24x7\n").unwrap();

        // 6. N5: Step 1 quiesce preserves ENOENT without misreporting ETIMEDOUT.
        let sr_nocg = dir.0.join("sr-nocg");
        fs::create_dir_all(&sr_nocg).unwrap();
        let mut be_nocg = SysrootProfileBackend::with_transport(
            &run_dir,
            Some(sr_nocg),
            false,
            Box::new(MockTransport::with_abi_v2()),
        );
        let err_q = switch_profile(&run_dir, &mut be_nocg, Profile::VpnEdge).unwrap_err();
        assert!(err_q.contains("ENOENT:"), "got: {err_q}");
        assert!(!err_q.contains("ETIMEDOUT"), "ENOENT must not be mislabeled ETIMEDOUT: {err_q}");
    }

    #[test]
    fn fix_t13_cold_boot_mib30_zero_switch_and_non_wedging_step2_rollback() {
        let dir = TempDir(unique_dir("xr-prof-t13"));
        let run_dir = dir.0.join("run");
        let sr = dir.0.join("sr");
        fs::create_dir_all(&run_dir).unwrap();
        fs::create_dir_all(sr.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::create_dir_all(sr.join("sys/devices/system/cpu/cpufreq/policy0")).unwrap();
        fs::create_dir_all(sr.join("sys/fs/cgroup/app.slice")).unwrap();
        fs::create_dir_all(sr.join("etc/config")).unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/name"), "nct7802\n").unwrap();
        fs::write(sr.join("sys/class/hwmon/hwmon0/pwm1_enable"), "2\n").unwrap();
        fs::write(sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_governor"), "performance\n").unwrap();
        fs::write(sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq"), "1350000\n").unwrap();
        fs::write(sr.join("sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq"), "1350000\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/cgroup.freeze"), "0\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/cpu.max"), "160000 100000\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/memory.high"), "335544320\n").unwrap();
        fs::write(sr.join("sys/fs/cgroup/app.slice/memory.max"), "402653184\n").unwrap();

        // 1. Cold-boot MIB30=0x00000000: MAINLINE -> ULTRA-IDLE -> MAINLINE -> VPN-EDGE -> MAINLINE -> LAB-BENCH -> exit
        let mut mt_cold = MockTransport::with_abi_v2();
        mt_cold.mibs.insert(30, 0x0000_0000);
        let mut be = SysrootProfileBackend::with_transport(
            &run_dir,
            Some(sr.clone()),
            false,
            Box::new(mt_cold),
        );
        assert!(matches!(
            switch_profile(&run_dir, &mut be, Profile::UltraIdle).unwrap(),
            SwitchOutcome::Committed { to: Profile::UltraIdle, .. }
        ));
        assert_eq!(be.last_s5_status(), S5VerificationStatus::DpArenaInactive);
        assert!(matches!(
            switch_profile(&run_dir, &mut be, Profile::Mainline24x7).unwrap(),
            SwitchOutcome::Committed { to: Profile::Mainline24x7, .. }
        ));
        assert!(matches!(
            switch_profile(&run_dir, &mut be, Profile::VpnEdge).unwrap(),
            SwitchOutcome::Committed { to: Profile::VpnEdge, .. }
        ));
        assert!(matches!(
            switch_profile(&run_dir, &mut be, Profile::Mainline24x7).unwrap(),
            SwitchOutcome::Committed { to: Profile::Mainline24x7, .. }
        ));
        assert!(matches!(
            switch_profile(&run_dir, &mut be, Profile::LabBench).unwrap(),
            SwitchOutcome::Committed { to: Profile::LabBench, .. }
        ));
        let mut mt_exit = MockTransport::with_abi_v2();
        mt_exit.mibs.insert(30, 0x0000_0000);
        let exit_rep = execute_lab_bench_exit(&run_dir, &mut be, Some(&mut mt_exit), false).unwrap();
        assert_eq!(exit_rep.s2_s3_zeroed_bytes, 262_144);
        assert!(!exit_rep.s5_bytes_verified);
        assert_eq!(exit_rep.s5_verify_mode, "dp_arena_inactive_mib30_off");
        assert!(exit_rep.mainline_restored);

        // 2. Permanent Step 2 failure (ABI v1 or malformed MIB30) from MAINLINE-24X7 must
        //    roll back cleanly to TxnState::RolledBack and NEVER wedge in ROLLING_BACK.
        let mut mt_bad = MockTransport::with_abi_v2();
        mt_bad.mibs.insert(30, 0xDEAD_BEEF);
        let mut be_bad = SysrootProfileBackend::with_transport(
            &run_dir,
            Some(sr.clone()),
            false,
            Box::new(mt_bad),
        );
        let err = switch_profile_with_sleeper(&run_dir, &mut be_bad, Profile::UltraIdle, |_| {})
            .unwrap_err();
        assert!(err.contains("rolled back to MAINLINE-24X7"), "got: {err}");
        let txn = read_txn(&run_dir).unwrap().unwrap();
        assert_eq!(txn.state, TxnState::RolledBack, "txn must NOT stay wedged in ROLLING_BACK");
        assert_eq!(
            fs::read_to_string(sr.join("sys/fs/cgroup/app.slice/cgroup.freeze")).unwrap().trim(),
            "0"
        );

        // ABI v1 transport failing Step 2 also rolls back cleanly without wedging.
        let mut be_v1 = SysrootProfileBackend::with_transport(
            &run_dir,
            Some(sr.clone()),
            false,
            Box::new(MockTransport::new()),
        );
        let err_v1 = switch_profile_with_sleeper(&run_dir, &mut be_v1, Profile::VpnEdge, |_| {})
            .unwrap_err();
        assert!(err_v1.contains("rolled back to MAINLINE-24X7"), "got: {err_v1}");
        assert_eq!(read_txn(&run_dir).unwrap().unwrap().state, TxnState::RolledBack);

        // Subsequent healthy switch succeeds cleanly without manual txn deletion!
        let mut be_ok = SysrootProfileBackend::with_transport(
            &run_dir,
            Some(sr.clone()),
            false,
            Box::new(MockTransport::with_abi_v2()),
        );
        assert!(matches!(
            switch_profile(&run_dir, &mut be_ok, Profile::UltraIdle).unwrap(),
            SwitchOutcome::Committed { to: Profile::UltraIdle, .. }
        ));
        assert!(matches!(
            switch_profile(&run_dir, &mut be_ok, Profile::Mainline24x7).unwrap(),
            SwitchOutcome::Committed { to: Profile::Mainline24x7, .. }
        ));

        // 3. lab-bench audit --mock-transport passes via transport health when debugfs S5 is absent.
        let audit_args = vec![
            "--run-dir".to_string(),
            run_dir.to_string_lossy().into_owned(),
            "lab-bench".to_string(),
            "audit".to_string(),
            "--sysroot".to_string(),
            sr.to_string_lossy().into_owned(),
            "--mock-transport".to_string(),
            "--json".to_string(),
        ];
        assert!(run(&audit_args).is_ok());
    }
}
