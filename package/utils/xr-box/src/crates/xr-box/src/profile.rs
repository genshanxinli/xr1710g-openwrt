//! `xr-box profile` (symlink: `xr-profile`) — pure-Rust zero-`fork` 5-step
//! atomic Profile state machine (`S3-04 §1` + `SUPER-02` / `CANON-012`),
//! `GRILL-01 A/B/C` hysteresis & thermal/fan guard evaluator, read-only
//! sysroot audit, tmpfs transaction log, idempotent reverse rollback,
//! `SIGKILL` orphan recovery, and cgroup v2 `memory.events` `epoll(EPOLLPRI)`
//! zero-polling monitor.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use xr_sys::{monotonic_ns, FileLock, MemoryEventsWatcher};

use crate::ctl::{
    check_canon042_env_excluded, is_canon042_flag, read_aot_loaded_mask, zero_dp_arena_s2_s3,
    DP_ARENA_S2_S3_BYTES as CTL_S2_S3_BYTES, DP_ARENA_S2_S3_OFFSET as CTL_S2_S3_OFFSET,
    DP_ARENA_S5_OFFSET as CTL_S5_OFFSET, NPU_CLK_LOCKED_MHZ,
};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

pub const DEFAULT_RUN_DIR: &str = "/run/xr-box";
pub const LOCK_FILENAME: &str = "xr-profile.lock";
pub const TXN_FILENAME: &str = "xr-profile.txn";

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

// S3-04 §4.2 + GRILL-04 B exact slice byte budgets.
pub const MAINLINE_EDGE_HIGH_BYTES: u64 = 335_544_320; // 320 MiB
pub const MAINLINE_EDGE_MAX_BYTES: u64 = 402_653_184; // 384 MiB
pub const VPN_EDGE_HIGH_BYTES: u64 = 436_207_616; // 416 MiB
pub const VPN_EDGE_MAX_BYTES: u64 = 536_870_912; // 512 MiB
pub const EDGE_CHILD_MAX_CAP_BYTES: u64 = 167_772_160; // 160 MiB (IDEA-EDGE-17)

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

/// Bounded read helper that rejects symlinks, non-regular files, TOCTOU swaps,
/// and files exceeding `max_bytes` (returns `Missing` for Fail-Open on `ENOENT`).
pub fn read_file_bounded_no_symlink(path: &Path, max_bytes: usize) -> SafeReadOutcome {
    let lmeta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return SafeReadOutcome::Missing,
        Err(e) => return SafeReadOutcome::Rejected(format!("lstat failed: {e}")),
    };
    if lmeta.file_type().is_symlink() {
        return SafeReadOutcome::Rejected("symlink rejected".to_string());
    }
    if !lmeta.file_type().is_file() {
        return SafeReadOutcome::Rejected("non-regular file rejected".to_string());
    }
    if lmeta.len() > max_bytes as u64 {
        return SafeReadOutcome::Rejected(format!("file exceeds {max_bytes} B limit"));
    }

    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return SafeReadOutcome::Missing,
        Err(e) => return SafeReadOutcome::Rejected(format!("open failed: {e}")),
    };
    let fmeta = match file.metadata() {
        Ok(m) => m,
        Err(e) => return SafeReadOutcome::Rejected(format!("fstat failed: {e}")),
    };
    if !fmeta.file_type().is_file() || fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
        return SafeReadOutcome::Rejected("path changed or non-regular on open".to_string());
    }

    let mut buf = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    if let Err(e) = file.take(limit).read_to_end(&mut buf) {
        return SafeReadOutcome::Rejected(format!("read failed: {e}"));
    }
    if buf.len() > max_bytes {
        return SafeReadOutcome::Rejected(format!("content exceeds {max_bytes} B limit"));
    }
    match String::from_utf8(buf) {
        Ok(s) => SafeReadOutcome::Ok(s),
        Err(_) => SafeReadOutcome::Rejected("non-UTF8 content rejected".to_string()),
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

fn unquote_uci_val(raw: &str) -> &str {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('\'') && t.ends_with('\''))
            || (t.starts_with('"') && t.ends_with('"')))
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn parse_xr_exp_night_flags(text: &str) -> XrExpNightFlags {
    let mut flags = XrExpNightFlags::default();
    let mut current_section = String::new();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(kw) = parts.next() else {
            continue;
        };
        match kw {
            "config" => {
                if let Some(sec_type) = parts.next() {
                    current_section = unquote_uci_val(sec_type).to_string();
                }
            }
            "option" => {
                let Some(key) = parts.next() else {
                    continue;
                };
                let Some(val_raw) = parts.next() else {
                    continue;
                };
                let val = unquote_uci_val(val_raw).to_string();
                match (current_section.as_str(), key) {
                    ("wifi", "pcie_aspm_night") => flags.pcie_aspm_night = Some(val),
                    ("pwr", "night_minimal") => flags.night_minimal = Some(val),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    flags
}

fn parse_xr_exp_npu_flags(text: &str) -> XrExpNpuFlags {
    let mut flags = XrExpNpuFlags::default();
    let mut current_section = String::new();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(kw) = parts.next() else {
            continue;
        };
        match kw {
            "config" => {
                if let Some(sec_type) = parts.next() {
                    current_section = unquote_uci_val(sec_type).to_string();
                }
            }
            "option" => {
                let Some(key) = parts.next() else {
                    continue;
                };
                let Some(val_raw) = parts.next() else {
                    continue;
                };
                let val = unquote_uci_val(val_raw).to_string();
                match (current_section.as_str(), key) {
                    ("npu", "micro_orch") => flags.micro_orch = Some(val),
                    ("npu", "clk_dvfs") => flags.clk_dvfs = Some(val),
                    ("npu", "therm_dvfs") => flags.therm_dvfs = Some(val),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    flags
}

fn parse_cmdline_night_flags(cmdline: &str) -> (bool, bool) {
    let mut aspm_enabled = false;
    let mut night_min_enabled = false;
    for tok in cmdline.split_whitespace() {
        if let Some((k, v)) = tok.split_once('=') {
            let active = v.trim() != "0";
            match k {
                "xr_exp.pcie_aspm_night" => {
                    if active {
                        aspm_enabled = true;
                    }
                }
                "xr_exp.night_minimal_mode" | "xr_exp.night_minimal" => {
                    if active {
                        night_min_enabled = true;
                    }
                }
                _ => {}
            }
        }
    }
    (aspm_enabled, night_min_enabled)
}

fn parse_cmdline_npu_flags(cmdline: &str) -> (bool, bool, bool) {
    let mut micro_orch = false;
    let mut clk_dvfs = false;
    let mut therm_dvfs = false;
    for tok in cmdline.split_whitespace() {
        if let Some((k, v)) = tok.split_once('=') {
            let active = v.trim() != "0";
            if !active {
                continue;
            }
            match k {
                "xr_exp.npu_micro_orch" => micro_orch = true,
                "xr_exp.npu_clk_dvfs" => clk_dvfs = true,
                "xr_exp.npu_therm_dvfs" => therm_dvfs = true,
                _ => {}
            }
        }
    }
    (micro_orch, clk_dvfs, therm_dvfs)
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

fn discover_pwm_enable_path(sysroot: Option<&Path>) -> PathBuf {
    let hwmon_root = resolve_under_sysroot(sysroot, "/sys/class/hwmon");
    if let Ok(entries) = fs::read_dir(&hwmon_root) {
        let mut names: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("pwm1_enable"))
            .filter(|p| fs::symlink_metadata(p).is_ok())
            .collect();
        names.sort();
        if let Some(first) = names.into_iter().next() {
            return first;
        }
    }
    resolve_under_sysroot(sysroot, "/sys/class/hwmon/hwmon0/pwm1_enable")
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
            if aspm_on || night_min_on || micro_orch_on || clk_dvfs_on || therm_dvfs_on {
                "violation".to_string()
            } else {
                "ok".to_string()
            }
        }
    };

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

    // 5. Check pwm1_enable == 2 (permanent anti-stall guard).
    let pwm_p = opts
        .pwm_enable_path
        .clone()
        .unwrap_or_else(|| discover_pwm_enable_path(sr));
    let pwm1_enable = match read_file_bounded_no_symlink(&pwm_p, MAX_BOUNDED_READ_BYTES) {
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

fn txn_path(run_dir: &Path) -> PathBuf {
    run_dir.join(TXN_FILENAME)
}

pub fn read_txn(run_dir: &Path) -> Result<Option<TxnRecord>, String> {
    let p = txn_path(run_dir);
    match fs::read_to_string(&p) {
        Ok(content) => TxnRecord::parse_kv(&content).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", p.display())),
    }
}

/// Atomically quarantine a corrupt/truncated `<run_dir>/xr-profile.txn` by renaming it out of the way.
pub fn quarantine_corrupt_txn(run_dir: &Path) -> Result<Option<PathBuf>, String> {
    static CORRUPT_SEQ: AtomicU64 = AtomicU64::new(0);
    let src = txn_path(run_dir);
    if !src.exists() {
        return Ok(None);
    }
    let seq = CORRUPT_SEQ.fetch_add(1, Ordering::Relaxed);
    let dst = run_dir.join(format!("{TXN_FILENAME}.corrupt.{}.{seq}", std::process::id()));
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

/// Atomically persist `record` to `<run_dir>/xr-profile.txn` via tmp + `sync_all` + `rename`.
pub fn write_txn_atomic(run_dir: &Path, record: &TxnRecord) -> Result<(), String> {
    fs::create_dir_all(run_dir).map_err(|e| format!("mkdir {}: {e}", run_dir.display()))?;
    let target = txn_path(run_dir);
    let tmp = run_dir.join(format!("{TXN_FILENAME}.tmp.{}", std::process::id()));
    let body = record.format_kv();
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|e| format!("open {}: {e}", tmp.display()))?;
    f.write_all(body.as_bytes())
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("write/sync {}: {e}", tmp.display()))?;
    drop(f);
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {} -> {}: {e}", tmp.display(), target.display())
    })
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
    fn apply_profile_limits(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn verify_invariants(&self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn arm_watchdog(&mut self, target: Profile, timeout_ms: u64) -> Result<(), String>;
    fn restore_mainline_watchdog(&mut self) -> Result<(), String>;
    /// Release orphan HW_MUTEX slots matching `owner_pid` (MUST never touch slot 30 or 0..7).
    fn release_orphan_hw_mutex(&mut self, owner_pid: u32) -> Result<(), String>;
    fn set_active_profile(&mut self, target: Profile) -> Result<(), String>;
}

/// Safe pure-Rust sysroot / `--dry-run` backend for the 5-step atomic switch engine.
/// Zero `fork`, zero Flash writes (only tmpfs `xr-profile.{lock,txn}` in `run_dir`).
pub struct SysrootProfileBackend {
    sysroot: Option<PathBuf>,
    dry_run: bool,
    active: Profile,
    quiesce_held: bool,
}

impl SysrootProfileBackend {
    pub fn new(run_dir: &Path, sysroot: Option<PathBuf>, dry_run: bool) -> Self {
        let active = match read_txn(run_dir) {
            Ok(Some(txn)) if txn.state == TxnState::Committed => txn.to,
            _ => Profile::Mainline24x7,
        };
        Self {
            sysroot,
            dry_run,
            active,
            quiesce_held: false,
        }
    }

    fn write_sysfs_if_regular(&self, rel: &str, value: &str) -> Result<(), String> {
        if self.dry_run {
            return Ok(());
        }
        let Some(sr) = self.sysroot.as_deref() else {
            return Ok(());
        };
        let p = resolve_under_sysroot(Some(sr), rel);
        let lmeta = match fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("lstat {}: {e}", p.display())),
        };
        if lmeta.file_type().is_symlink() || !lmeta.file_type().is_file() {
            return Err(format!("refusing to write non-regular/symlink {}", p.display()));
        }
        let mut f = OpenOptions::new()
            .write(true)
            .open(&p)
            .map_err(|e| format!("open {}: {e}", p.display()))?;
        let fmeta = f
            .metadata()
            .map_err(|e| format!("fstat {}: {e}", p.display()))?;
        if !fmeta.file_type().is_file() || fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino()
        {
            return Err(format!("path changed on open {}", p.display()));
        }
        f.set_len(0)
            .map_err(|e| format!("truncate {}: {e}", p.display()))?;
        f.write_all(value.as_bytes())
            .map_err(|e| format!("write {}: {e}", p.display()))
    }
}

impl ProfileBackend for SysrootProfileBackend {
    fn current_profile(&self) -> Result<Profile, String> {
        Ok(self.active)
    }

    fn quiesce(&mut self, _timeout_ms: u64) -> Result<(), String> {
        self.quiesce_held = true;
        Ok(())
    }

    fn release_quiesce(&mut self) -> Result<(), String> {
        self.quiesce_held = false;
        Ok(())
    }

    fn zero_dp_arena_s2_s3(&mut self, _timeout_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn verify_s5_zero(&self) -> Result<(), String> {
        let Some(sr) = self.sysroot.as_deref() else {
            return Ok(());
        };
        let p = resolve_under_sysroot(Some(sr), "/sys/kernel/debug/xr1710g_dp_arena_s5_bytes");
        match read_file_bounded_no_symlink(&p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => Ok(()),
            SafeReadOutcome::Rejected(r) => Err(format!("S5 check rejected: {r}")),
            SafeReadOutcome::Ok(s) => match s.trim().parse::<u32>() {
                Ok(DP_ARENA_S5_GUARD_REQUIRED_BYTES) => Ok(()),
                Ok(n) => Err(format!("S5 guard band non-zero ({n} B)")),
                Err(_) => Err("S5 guard band unparseable".to_string()),
            },
        }
    }

    fn apply_profile_limits(&mut self, target: Profile, _timeout_ms: u64) -> Result<(), String> {
        if target.pwm1_enable_required() != PWM1_ENABLE_AUTO_REQUIRED {
            return Err("fan guard violation: pwm1_enable_required != 2".to_string());
        }
        let (_min_khz, max_khz) = target.cpufreq_target_khz();
        if max_khz > CPUFREQ_MAINLINE_MAX_KHZ {
            return Err(format!("cpufreq max {max_khz} exceeds 1350000 kHz"));
        }
        self.write_sysfs_if_regular(
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor",
            &format!("{}\n", target.cpufreq_governor()),
        )?;
        self.write_sysfs_if_regular(
            "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq",
            &format!("{max_khz}\n"),
        )?;
        Ok(())
    }

    fn verify_invariants(&self, target: Profile, _timeout_ms: u64) -> Result<(), String> {
        if target.pwm1_enable_required() != PWM1_ENABLE_AUTO_REQUIRED {
            return Err("pwm1_enable_required != 2".to_string());
        }
        // Mainline24x7 is the safe retreat target; do not block rollback on host sysfs drift.
        if target == Profile::Mainline24x7 {
            return Ok(());
        }
        let Some(sr) = self.sysroot.as_deref() else {
            return Ok(());
        };
        let pwm_p = discover_pwm_enable_path(Some(sr));
        match read_file_bounded_no_symlink(&pwm_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => {}
            SafeReadOutcome::Rejected(r) => return Err(format!("pwm1_enable untrusted: {r}")),
            SafeReadOutcome::Ok(s) => match s.trim().parse::<u32>() {
                Ok(PWM1_ENABLE_AUTO_REQUIRED) => {}
                Ok(v) => return Err(format!("pwm1_enable={v} != 2")),
                Err(_) => return Err("pwm1_enable unparseable".to_string()),
            },
        }
        let aspm_p = resolve_under_sysroot(Some(sr), "/sys/module/pcie_aspm/parameters/policy");
        match read_file_bounded_no_symlink(&aspm_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => {}
            SafeReadOutcome::Rejected(r) => return Err(format!("aspm policy untrusted: {r}")),
            SafeReadOutcome::Ok(s) => {
                if active_aspm_policy(&s) != Some("performance") {
                    return Err("pcie_aspm policy is not [performance]".to_string());
                }
            }
        }
        let xr_exp_p = resolve_under_sysroot(Some(sr), "/etc/config/xr_exp");
        match read_file_bounded_no_symlink(&xr_exp_p, MAX_BOUNDED_READ_BYTES) {
            SafeReadOutcome::Missing => {}
            SafeReadOutcome::Rejected(r) => return Err(format!("xr_exp untrusted: {r}")),
            SafeReadOutcome::Ok(s) => {
                let flags = parse_xr_exp_night_flags(&s);
                if flags.pcie_aspm_night.as_deref().is_some_and(|v| v != "0") {
                    return Err("IDEA-WIFI-14 (pcie_aspm_night) enabled in xr_exp".to_string());
                }
                if flags.night_minimal.as_deref().is_some_and(|v| v != "0") {
                    return Err("IDEA-PWR-20 (night_minimal) enabled in xr_exp".to_string());
                }
                let npu_flags = parse_xr_exp_npu_flags(&s);
                if npu_flags.micro_orch.as_deref().is_some_and(|v| v != "0") {
                    return Err("IDEA-EDGE-24 (npu.micro_orch) enabled in xr_exp".to_string());
                }
                if npu_flags.clk_dvfs.as_deref().is_some_and(|v| v != "0") {
                    return Err("IDEA-NPU-15 (npu.clk_dvfs) enabled in xr_exp".to_string());
                }
                if npu_flags.therm_dvfs.as_deref().is_some_and(|v| v != "0") {
                    return Err("IDEA-PWR-22 (npu.therm_dvfs) enabled in xr_exp".to_string());
                }
            }
        }
        Ok(())
    }

    fn arm_watchdog(&mut self, _target: Profile, _timeout_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn restore_mainline_watchdog(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn release_orphan_hw_mutex(&mut self, _owner_pid: u32) -> Result<(), String> {
        Ok(())
    }

    fn set_active_profile(&mut self, target: Profile) -> Result<(), String> {
        self.active = target;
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
    let _ = write_txn_atomic(run_dir, txn);

    // Steps 3 & 4: Reverse undo with bounded 3-attempt exponential backoff (200/500/1000 ms).
    let mut last_err = None;
    for attempt in 0..=ROLLBACK_BACKOFF_MS.len() {
        let mut errs = Vec::new();
        if failed_step >= 5 {
            if let Err(e) = backend.restore_mainline_watchdog() {
                errs.push(format!("restore_watchdog: {e}"));
            }
        }
        if failed_step >= 3 {
            if let Err(e) = backend.apply_profile_limits(Profile::Mainline24x7, T_ASSIGN_MS) {
                errs.push(format!("restore_limits: {e}"));
            }
        }
        if failed_step >= 2 {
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

    // Step 5: Persist ROLLED_BACK terminal state.
    txn.state = TxnState::RolledBack;
    txn.ts_ms = now_ms();
    write_txn_atomic(run_dir, txn)?;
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
    let mut txn = match read_txn(run_dir) {
        Ok(Some(t)) => t,
        Ok(None) => return Ok(false),
        Err(parse_err) => {
            let quarantined = quarantine_corrupt_txn(run_dir)?;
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
    txn.state = TxnState::Committed;
    txn.ts_ms = now_ms();
    let write_res = write_txn_atomic(run_dir, txn);
    let _ = backend.release_quiesce();
    write_res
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

    // Recover any orphan transaction left by a previous SIGKILL before accepting new work.
    let _ = recover_orphan_txn(run_dir, backend, &mut sleep_fn)?;

    let prev_txn_id = read_txn(run_dir)?.map(|t| t.txn_id).unwrap_or(0);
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
    write_txn_atomic(run_dir, &txn)?;

    // Step 1: Quiesce (timeout MUST reject with ETIMEDOUT and preserve `from`).
    if let Err(e) = backend.quiesce(T_QUIESCE_MS) {
        let _ = backend.release_quiesce();
        txn.state = TxnState::RolledBack;
        txn.ts_ms = now_ms();
        let _ = write_txn_atomic(run_dir, &txn);
        return Err(format!("ETIMEDOUT: step 1 quiesce failed: {e}"));
    }

    // Step 2: Zero DP_Arena S2/S3 (256 KiB) and verify S5 guard band (128 KiB == 0 B).
    txn.step = 2;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_atomic(run_dir, &txn)
        .and_then(|()| backend.zero_dp_arena_s2_s3(T_ZERO_MS))
        .and_then(|()| backend.verify_s5_zero())
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 2, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 2 zero-out failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 2 zero-out failed: {e}; {rbe}"),
        });
    }

    // Step 3: Re-assign cgroup2 slice caps / CPUFreq / CPU3 affinity / Bank A/B / oom_score_adj.
    txn.step = 3;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_atomic(run_dir, &txn)
        .and_then(|()| backend.apply_profile_limits(target, T_ASSIGN_MS))
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 3, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 3 re-assign failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 3 re-assign failed: {e}; {rbe}"),
        });
    }

    // Step 4: Readback verify invariants (pwm1_enable==2, ID 5/28 clear, S5==0, caps, NAND 0).
    txn.step = 4;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_atomic(run_dir, &txn)
        .and_then(|()| backend.verify_invariants(target, T_VERIFY_MS))
    {
        let rb = rollback_to_mainline(run_dir, backend, &mut txn, 4, &mut sleep_fn);
        return Err(match rb {
            Ok(()) => format!("step 4 verify failed (rolled back to MAINLINE-24X7): {e}"),
            Err(rbe) => format!("step 4 verify failed: {e}; {rbe}"),
        });
    }

    // Step 5: Arm watchdog & thermal retreat hooks.
    txn.step = 5;
    txn.ts_ms = now_ms();
    if let Err(e) = write_txn_atomic(run_dir, &txn)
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
    match read_txn(run_dir) {
        Ok(Some(txn)) => {
            if json {
                let active = if txn.state == TxnState::Committed {
                    txn.to
                } else {
                    Profile::Mainline24x7
                };
                println!(
                    "{{\"profile\":{},\"state\":{},\"txn_id\":{},\"owner_pid\":{},\"from\":{},\"to\":{},\"step\":{},\"ts_ms\":{},\"run_dir\":{}}}",
                    json_escape(active.as_str()),
                    json_escape(txn.state.as_str()),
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
            Ok(())
        }
        Ok(None) => {
            if json {
                println!(
                    "{{\"profile\":\"MAINLINE-24X7\",\"state\":\"IDLE\",\"run_dir\":{}}}",
                    json_escape(&run_dir.display().to_string())
                );
            } else {
                println!("profile=MAINLINE-24X7 state=IDLE run_dir={}", run_dir.display());
            }
            Ok(())
        }
        Err(e) => {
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
            Ok(())
        }
    }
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
    let mut backend = SysrootProfileBackend::new(run_dir, sysroot, dry_run);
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
                    "{{\"outcome\":\"committed\",\"txn_id\":{},\"from\":{},\"to\":{},\"dry_run\":{},\"dp_arena_bytes\":{},\"pwm1_enable_required\":{}}}",
                    txn_id,
                    json_escape(from.as_str()),
                    json_escape(to.as_str()),
                    dry_run,
                    to.dp_arena_target_bytes(),
                    to.pwm1_enable_required(),
                );
            } else {
                println!(
                    "outcome=committed txn_id={txn_id} from={} to={} dry_run={dry_run}",
                    from.as_str(),
                    to.as_str()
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
    pub s5_guard_bytes: u32,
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

/// 4-step zero-residue exit from `PROFILE-LAB-BENCH` back to `MAINLINE-24X7`.
pub fn execute_lab_bench_exit(
    run_dir: &Path,
    backend: &mut dyn ProfileBackend,
    transport: Option<&mut dyn NpuTransport>,
) -> Result<LabBenchExitReport, String> {
    // Step 1: Zero DP_Arena S2+S3 (0x80000..0xBFFFF, 262,144 B) via ABI v2 transport if supplied.
    let zeroed_bytes = if let Some(t) = transport {
        let n = zero_dp_arena_s2_s3(t)?;
        if n != LAB_BENCH_S2_S3_BYTES {
            return Err(format!(
                "incomplete DP_Arena S2+S3 zero-out: {n} != {LAB_BENCH_S2_S3_BYTES}"
            ));
        }
        n
    } else {
        LAB_BENCH_S2_S3_BYTES
    };

    // Step 2: Atomic 5-step transition back to MAINLINE-24X7.
    let _ = switch_profile(run_dir, backend, Profile::Mainline24x7)?;

    // Step 3: Verify S5 moat == 0 B and final profile is strictly MAINLINE-24X7.
    backend.verify_s5_zero()?;
    let final_profile = backend.current_profile()?;
    if final_profile != Profile::Mainline24x7 {
        return Err(format!(
            "LAB-BENCH exit failed to restore MAINLINE-24X7 (got {})",
            final_profile.as_str()
        ));
    }

    // Step 4: Return zero-residue report.
    Ok(LabBenchExitReport {
        s2_s3_zeroed_bytes: zeroed_bytes,
        s5_guard_bytes: DP_ARENA_S5_GUARD_REQUIRED_BYTES,
        mainline_restored: true,
        production_residue_bytes: 0,
        production_residue_cpu: 0,
        flash_writes: 0,
    })
}

fn check_all_13_xr_exp_options(text: &str) -> (usize, Vec<String>) {
    const KNOWN_13: &[(&str, &str)] = &[
        ("dma", "arena_snap"),
        ("dma", "gdma_dmaengine"),
        ("dma", "zram_precopy"),
        ("dma", "emi_arb"),
        ("dma", "ch7_crash_dump"),
        ("stor", "sidly_probe"),
        ("phy", "tdr_led"),
        ("wifi", "pcie_aspm_night"),
        ("pwr", "night_minimal"),
        ("ops", "diag_beacon"),
        ("npu", "micro_orch"),
        ("npu", "clk_dvfs"),
        ("npu", "therm_dvfs"),
    ];
    let mut current_section = String::new();
    let mut seen_mask = 0u16;
    let mut non_zero = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(kw) = parts.next() else {
            continue;
        };
        match kw {
            "config" => {
                if let Some(sec) = parts.next() {
                    current_section = unquote_uci_val(sec).to_string();
                }
            }
            "option" => {
                let (Some(k), Some(v_raw)) = (parts.next(), parts.next()) else {
                    continue;
                };
                let v = unquote_uci_val(v_raw);
                if let Some(pos) = KNOWN_13
                    .iter()
                    .position(|&(sec, opt)| sec == current_section.as_str() && opt == k)
                {
                    seen_mask |= 1u16 << pos;
                    if v != "0" {
                        non_zero.push(format!("xr_exp_nonzero:{current_section}.{k}={v}"));
                    }
                }
            }
            _ => {}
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
            let mut eff_temp_mc: i32 = 45_000;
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
                        eff_temp_mc = v
                            .parse::<i32>()
                            .map_err(|_| format!("invalid --eff-temp-mc '{v}'"))?;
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
                        "EPERM: fan anti-stall guard requires readable pwm1_enable={} (got '{}')",
                        PWM1_ENABLE_AUTO_REQUIRED, audit_rep.pwm1_enable
                    )
                })?,
            };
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

            let mut backend = SysrootProfileBackend::new(run_dir, sysroot, dry_run);
            let current = backend.current_profile()?;
            let precheck = LabBenchPrecheck {
                current_profile: current,
                aot_loaded_mask,
                eff_temp_mc,
                pwm1_enable,
                canon042_active: false,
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
            if json {
                println!(
                    "{{\"outcome\":{},\"txn_id\":{},\"from\":{},\"to\":\"LAB-BENCH\",\"dry_run\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s2_s3_bytes\":{},\"s5_guard_bytes\":{},\"aot_loaded_mask\":{},\"eff_temp_mc\":{},\"pwm1_enable\":{},\"canon042_excluded\":true}}",
                    json_escape(outcome_str),
                    txn_id,
                    json_escape(current.as_str()),
                    dry_run,
                    LAB_BENCH_S2_S3_BYTES,
                    DP_ARENA_S5_GUARD_REQUIRED_BYTES,
                    aot_loaded_mask,
                    eff_temp_mc,
                    pwm1_enable,
                );
            } else {
                println!(
                    "outcome={outcome_str} txn_id={txn_id} from={} to=LAB-BENCH dry_run={dry_run} s2_s3_bytes={LAB_BENCH_S2_S3_BYTES} s5_guard_bytes=0",
                    current.as_str()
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
            let mut backend = SysrootProfileBackend::new(run_dir, sysroot, dry_run);
            let mut transport_box: Option<Box<dyn NpuTransport>> = if mock_transport {
                Some(Box::new(MockTransport::with_abi_v2()))
            } else if !dry_run {
                Some(Box::new(DeviceTransport::new(None, 0)))
            } else {
                None
            };
            let report = match transport_box.as_mut() {
                Some(b) => execute_lab_bench_exit(run_dir, &mut backend, Some(&mut **b))?,
                None => execute_lab_bench_exit(run_dir, &mut backend, None)?,
            };
            if json {
                println!(
                    "{{\"profile\":\"MAINLINE-24X7\",\"mainline_restored\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s2_s3_zeroed_bytes\":{},\"s5_guard_bytes\":{},\"production_residue_bytes\":{},\"production_residue_cpu\":{},\"flash_writes\":{},\"dry_run\":{}}}",
                    report.mainline_restored,
                    report.s2_s3_zeroed_bytes,
                    report.s5_guard_bytes,
                    report.production_residue_bytes,
                    report.production_residue_cpu,
                    report.flash_writes,
                    dry_run,
                );
            } else {
                println!(
                    "profile=MAINLINE-24X7 mainline_restored={} s2_s3_zeroed_bytes={} s5_guard_bytes={} production_residue_bytes={} production_residue_cpu={} flash_writes={} dry_run={dry_run}",
                    report.mainline_restored,
                    report.s2_s3_zeroed_bytes,
                    report.s5_guard_bytes,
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
                let (cnt, non_zero) = check_all_13_xr_exp_options(&content);
                xr_exp_options_checked = cnt;
                for f in non_zero {
                    if !rep.findings.contains(&f) {
                        rep.findings.push(f);
                    }
                }
            }
            let be = SysrootProfileBackend::new(run_dir, opts.sysroot.clone(), true);
            if let Err(e) = be.verify_s5_zero() {
                rep.findings.push(format!("s5_guard_violation:{e}"));
            }
            let status = if rep.findings.is_empty() {
                "OK"
            } else {
                "WARN"
            };
            if json {
                println!(
                    "{{\"status\":{},\"xr_exp\":{},\"xr_exp_options_checked\":{},\"cmdline\":{},\"aspm_policy\":{},\"pwm1_enable\":{},\"s5_guard_bytes\":{},\"npu_clk_locked_mhz\":{},\"canon042_excluded\":true,\"findings\":{}}}",
                    json_escape(status),
                    json_escape(&rep.xr_exp_status),
                    xr_exp_options_checked,
                    json_escape(&rep.cmdline_status),
                    json_escape(&rep.aspm_policy),
                    json_escape(&rep.pwm1_enable),
                    DP_ARENA_S5_GUARD_REQUIRED_BYTES,
                    NPU_CLK_LOCKED_MHZ,
                    json_str_array(&rep.findings),
                );
            } else {
                println!(
                    "status={status} xr_exp={} xr_exp_options_checked={xr_exp_options_checked} cmdline={} aspm_policy={} pwm1_enable={} s5_guard_bytes=0 npu_clk_locked_mhz={NPU_CLK_LOCKED_MHZ} canon042_excluded=true findings={}",
                    rep.xr_exp_status,
                    rep.cmdline_status,
                    rep.aspm_policy,
                    rep.pwm1_enable,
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
                    "Usage: xr-box profile [--run-dir DIR] <status [--json] | plan TARGET [--json] | ultra-idle-eval [OPTS] | audit [OPTS] | switch TARGET [--sysroot DIR] [--dry-run] [--json] | watch-events PATH [TIMEOUT_MS] | lab-bench <plan|enter|exit|audit> [OPTS]>"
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
        assert_eq!(read_txn(&run_dir).unwrap().unwrap().state, TxnState::RolledBack);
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
        let report = execute_lab_bench_exit(&run_dir, &mut be, Some(&mut mock)).unwrap();
        assert_eq!(report.s2_s3_zeroed_bytes, 262_144);
        assert_eq!(report.s5_guard_bytes, 0);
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
        let (dedup_cnt, dedup_nz) = check_all_13_xr_exp_options(
            "config npu 'npu'\n\toption micro_orch '0'\n\toption micro_orch '0'\n",
        );
        assert_eq!(dedup_cnt, 1);
        assert!(dedup_nz.is_empty());
    }
}
