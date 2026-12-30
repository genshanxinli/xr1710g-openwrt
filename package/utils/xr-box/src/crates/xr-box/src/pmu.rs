//! Zero-resident ARMv8 PMUv3 (GIC_PPI 7) + `/proc/interrupts` + `fe_backbone_audit` + MGLRU
//! bounded microarchitecture audit applet (`xr-box pmu` / `xr-pmu`).
//!
//! Strictly `#![forbid(unsafe_code)]` via crate root; all perf FDs are opened with
//! `PERF_FLAG_FD_CLOEXEC`, `disabled=1`, `exclude_hv=1` and closed immediately via RAII `Drop`.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use xr_sys::{
    PerfCounter, PERF_COUNT_HW_BRANCH_MISSES, PERF_COUNT_HW_BUS_CYCLES,
    PERF_COUNT_HW_CACHE_L1D_READ_MISS, PERF_COUNT_HW_CACHE_LL_READ_MISS,
    PERF_COUNT_HW_CPU_CYCLES, PERF_COUNT_HW_INSTRUCTIONS, PERF_TYPE_HARDWARE,
    PERF_TYPE_HW_CACHE,
};

const DEFAULT_DURATION_SECS: u64 = 10;
const MIN_DURATION_SECS: u64 = 1;
const MAX_DURATION_SECS: u64 = 30;
const MIN_CPU_COUNT: usize = 1;
const MAX_CPU_COUNT: usize = 16;
const MAX_TEXT_READ_BYTES: u64 = 256 * 1024;
const DEFAULT_PROC_INTERRUPTS: &str = "/proc/interrupts";
const DEFAULT_BACKBONE_AUDIT: &str = "/sys/kernel/debug/fe/fe_backbone_audit";
const DEFAULT_MGLRU_DIR: &str = "/sys/kernel/mm/lru_gen";
const DEFAULT_PMU_SYSFS_CORTEX_A53: &str = "/sys/bus/event_source/devices/armv8_cortex_a53";
const DEFAULT_PMU_SYSFS_ARMV8: &str = "/sys/bus/event_source/devices/armv8_pmuv3";
const DEFAULT_PMU_SYSFS_CPU: &str = "/sys/bus/event_source/devices/cpu";

const DEFAULT_PMU_CANDIDATES: [(&str, &str); 3] = [
    ("armv8_cortex_a53", DEFAULT_PMU_SYSFS_CORTEX_A53),
    ("armv8_pmuv3", DEFAULT_PMU_SYSFS_ARMV8),
    ("cpu", DEFAULT_PMU_SYSFS_CPU),
];

#[derive(Debug, Clone, Copy)]
struct PmuEventSpec {
    event_type: u32,
    config: u64,
}

/// 6-channel Cortex-A53 ARMv8 PMUv3 (GIC_PPI 7) hardware counter set:
/// 0: cycles, 1: instructions, 2: l1d_refill, 3: l2d_refill, 4: br_mis_pred, 5: bus_cycles.
const PMU_EVENTS: [PmuEventSpec; 6] = [
    PmuEventSpec {
        event_type: PERF_TYPE_HARDWARE,
        config: PERF_COUNT_HW_CPU_CYCLES,
    },
    PmuEventSpec {
        event_type: PERF_TYPE_HARDWARE,
        config: PERF_COUNT_HW_INSTRUCTIONS,
    },
    PmuEventSpec {
        event_type: PERF_TYPE_HW_CACHE,
        config: PERF_COUNT_HW_CACHE_L1D_READ_MISS,
    },
    PmuEventSpec {
        event_type: PERF_TYPE_HW_CACHE,
        config: PERF_COUNT_HW_CACHE_LL_READ_MISS,
    },
    PmuEventSpec {
        event_type: PERF_TYPE_HARDWARE,
        config: PERF_COUNT_HW_BRANCH_MISSES,
    },
    PmuEventSpec {
        event_type: PERF_TYPE_HARDWARE,
        config: PERF_COUNT_HW_BUS_CYCLES,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct AuditConfig {
    duration_secs: u64,
    json: bool,
    self_only: bool,
    proc_interrupts: PathBuf,
    backbone_audit: PathBuf,
    mglru_dir: PathBuf,
    cpu_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StatusConfig {
    json: bool,
    mglru_dir: PathBuf,
    pmu_sysfs: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PmuCounts {
    pub cycles: Option<u64>,
    pub instructions: Option<u64>,
    pub l1d_refill: Option<u64>,
    pub l2d_refill: Option<u64>,
    pub br_mis_pred: Option<u64>,
    pub bus_cycles: Option<u64>,
    pub opened_events: usize,
    pub opened_fds: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InterruptsSnapshot {
    pub ipi1_total: Option<u64>,
    pub arch_timer_total: Option<u64>,
    pub arm_pmu_total: Option<u64>,
    pub arm_pmu_online: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InterruptsDelta {
    pub ipi1_delta: Option<u64>,
    pub arch_timer_delta: Option<u64>,
    pub arm_pmu_delta: Option<u64>,
    pub arm_pmu_online: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackboneSnapshot {
    pub cdm4_drops: Option<u64>,
    pub cdm5_drops: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackboneDelta {
    pub cdm4_drops_delta: Option<u64>,
    pub cdm5_drops_delta: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MglruSnapshot {
    pub enabled: Option<String>,
    pub min_ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FalseSharingRisk {
    Low,
    Elevated,
    High,
    Unavailable,
}

impl FalseSharingRisk {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Elevated => "elevated",
            Self::High => "high",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MicroarchMetrics {
    pub cpi: Option<f64>,
    pub ipc: Option<f64>,
    pub l1d_mpki: Option<f64>,
    pub l2d_mpki: Option<f64>,
    pub branch_miss_mpki: Option<f64>,
    pub bus_ratio: Option<f64>,
    pub ipi1_per_sec: Option<f64>,
    pub false_sharing_risk: FalseSharingRisk,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone)]
struct AuditReport {
    duration_requested_secs: u64,
    elapsed_ms: u64,
    interrupted: bool,
    self_only: bool,
    cpu_count: usize,
    pmu: PmuCounts,
    interrupts: InterruptsDelta,
    backbone: BackboneDelta,
    mglru: MglruSnapshot,
    metrics: MicroarchMetrics,
}

pub fn run(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("help");
    match sub {
        "audit" => {
            let cfg = parse_audit_args(&args[1..])?;
            let report = execute_audit(&cfg)?;
            if cfg.json {
                println!("{}", format_audit_json(&report));
            } else {
                println!("{}", format_audit_text(&report));
            }
            Ok(())
        }
        "status" => {
            let cfg = parse_status_args(&args[1..])?;
            run_status(&cfg)
        }
        "-h" | "--help" | "help" => {
            println!(
                "Usage: xr-box pmu <audit|status> [options]\n\
                 Subcommands:\n\
                   audit   Bounded on-demand ARMv8 PMUv3 + /proc/interrupts + fe_backbone_audit + MGLRU audit\n\
                           [--duration <1..30>] [--json] [--self-only]\n\
                           [--proc-interrupts <path>] [--backbone-audit <path>]\n\
                           [--mglru-dir <path>] [--cpu-count <1..16>]\n\
                   status  Instant read-only check of ARMv8 PMUv3 sysfs & MGLRU state\n\
                           [--json] [--mglru-dir <path>] [--pmu-sysfs <path>]"
            );
            Ok(())
        }
        other => Err(format!(
            "unknown pmu subcommand '{other}'; expected 'audit' or 'status'"
        )),
    }
}

fn default_cpu_count() -> usize {
    thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(MIN_CPU_COUNT, MAX_CPU_COUNT)
}

fn parse_audit_args(args: &[String]) -> Result<AuditConfig, String> {
    let mut cfg = AuditConfig {
        duration_secs: DEFAULT_DURATION_SECS,
        json: false,
        self_only: false,
        proc_interrupts: PathBuf::from(DEFAULT_PROC_INTERRUPTS),
        backbone_audit: PathBuf::from(DEFAULT_BACKBONE_AUDIT),
        mglru_dir: PathBuf::from(DEFAULT_MGLRU_DIR),
        cpu_count: default_cpu_count(),
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--duration" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --duration".to_string())?;
                let v: u64 = raw
                    .parse()
                    .map_err(|_| format!("invalid --duration '{raw}': expected integer 1..=30"))?;
                if !(MIN_DURATION_SECS..=MAX_DURATION_SECS).contains(&v) {
                    return Err(format!(
                        "--duration {v} out of range (allowed {MIN_DURATION_SECS}..={MAX_DURATION_SECS})"
                    ));
                }
                cfg.duration_secs = v;
            }
            "--cpu-count" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --cpu-count".to_string())?;
                let v: usize = raw
                    .parse()
                    .map_err(|_| format!("invalid --cpu-count '{raw}': expected integer 1..=16"))?;
                if !(MIN_CPU_COUNT..=MAX_CPU_COUNT).contains(&v) {
                    return Err(format!(
                        "--cpu-count {v} out of range (allowed {MIN_CPU_COUNT}..={MAX_CPU_COUNT})"
                    ));
                }
                cfg.cpu_count = v;
            }
            "--json" => cfg.json = true,
            "--self-only" => cfg.self_only = true,
            "--proc-interrupts" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --proc-interrupts".to_string())?;
                if raw.is_empty() {
                    return Err("empty --proc-interrupts path".to_string());
                }
                cfg.proc_interrupts = PathBuf::from(raw);
            }
            "--backbone-audit" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --backbone-audit".to_string())?;
                if raw.is_empty() {
                    return Err("empty --backbone-audit path".to_string());
                }
                cfg.backbone_audit = PathBuf::from(raw);
            }
            "--mglru-dir" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --mglru-dir".to_string())?;
                if raw.is_empty() {
                    return Err("empty --mglru-dir path".to_string());
                }
                cfg.mglru_dir = PathBuf::from(raw);
            }
            other => return Err(format!("unknown flag '{other}' for 'pmu audit'")),
        }
        i += 1;
    }
    Ok(cfg)
}

fn parse_status_args(args: &[String]) -> Result<StatusConfig, String> {
    let mut cfg = StatusConfig {
        json: false,
        mglru_dir: PathBuf::from(DEFAULT_MGLRU_DIR),
        pmu_sysfs: None,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => cfg.json = true,
            "--mglru-dir" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --mglru-dir".to_string())?;
                if raw.is_empty() {
                    return Err("empty --mglru-dir path".to_string());
                }
                cfg.mglru_dir = PathBuf::from(raw);
            }
            "--pmu-sysfs" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --pmu-sysfs".to_string())?;
                if raw.is_empty() {
                    return Err("empty --pmu-sysfs path".to_string());
                }
                cfg.pmu_sysfs = Some(PathBuf::from(raw));
            }
            other => return Err(format!("unknown flag '{other}' for 'pmu status'")),
        }
        i += 1;
    }
    Ok(cfg)
}

fn reject_symlink(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink: {}", path.display()));
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(None),
        Err(e) => Err(format!("stat {}: {e}", path.display())),
    }
}

fn read_regular_no_symlink(path: &Path) -> Result<Option<String>, String> {
    let Some(meta) = reject_symlink(path)? else {
        return Ok(None);
    };
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(xr_sys::O_NOFOLLOW)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(40) => {
            return Err(format!("refusing symlink: {}", path.display()));
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(format!("open {}: {e}", path.display())),
    };
    let mut buf = String::new();
    file.take(MAX_TEXT_READ_BYTES)
        .read_to_string(&mut buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(Some(buf))
}

fn read_mglru_snapshot(dir: &Path) -> Result<MglruSnapshot, String> {
    let Some(meta) = reject_symlink(dir)? else {
        return Ok(MglruSnapshot::default());
    };
    if !meta.file_type().is_dir() {
        return Ok(MglruSnapshot::default());
    }
    let enabled = read_regular_no_symlink(&dir.join("enabled"))?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let min_ttl_ms = read_regular_no_symlink(&dir.join("min_ttl_ms"))?
        .and_then(|s| s.trim().parse::<u64>().ok());
    Ok(MglruSnapshot {
        enabled,
        min_ttl_ms,
    })
}

fn is_valid_pmu_basename(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Validate a PMU sysfs directory (e.g. `/sys/bus/event_source/devices/armv8_cortex_a53`).
///
/// Enforces strict Fail-Closed validation:
/// 1. Lexical rejection of empty paths, trailing slashes (including `"/"`), duplicate
///    slashes (`"//"`), and any `"."` or `".."` dot segment.
/// 2. Component-by-component `symlink_metadata` walk over every ancestor directory so no
///    intermediate symlink (e.g. `.../evil/sub` or `.../bus_link/event_source/devices/...`)
///    can ever be traversed.
/// 3. Both real directories and leaf symlinks must match `<sys_root>/bus/event_source/devices/<name>`
///    with an ASCII `[A-Za-z0-9_-]` basename (blocking arbitrary dirs such as `/etc`).
/// 4. Linux exposes `/sys/bus/event_source/devices/*` as symlinks into `../../../devices/...`:
///    leaf symlinks are allowed ONLY when their canonical target is a directory with an identical
///    basename strictly contained inside `/sys/devices/` (production) or
///    `canonicalize(<sys_root>)/devices/` (offline `--pmu-sysfs` fixture).
fn validate_pmu_sysfs_dir(path: &Path) -> Result<Option<PathBuf>, String> {
    let raw_bytes = path.as_os_str().as_bytes();
    if raw_bytes.is_empty() {
        return Err("invalid pmu sysfs path: empty".to_string());
    }
    if raw_bytes.ends_with(b"/") {
        return Err(format!(
            "invalid pmu sysfs path (trailing slash): {}",
            path.display()
        ));
    }
    if raw_bytes.windows(2).any(|w| w == b"//") {
        return Err(format!(
            "invalid pmu sysfs path (duplicate slash): {}",
            path.display()
        ));
    }
    for seg in raw_bytes.split(|&b| b == b'/') {
        if seg == b"." || seg == b".." {
            return Err(format!(
                "invalid pmu sysfs path (dot segment): {}",
                path.display()
            ));
        }
    }

    let refuse = || Err(format!("refusing symlink: {}", path.display()));

    // Walk every proper ancestor component to block intermediate symlinks (e.g. `evil/sub`).
    let Some(parent_path) = path.parent() else {
        return Err(format!("invalid pmu sysfs path: {}", path.display()));
    };
    if !parent_path.as_os_str().is_empty() {
        let mut cur = PathBuf::new();
        for comp in parent_path.components() {
            cur.push(comp.as_os_str());
            if cur == Path::new("/") {
                continue;
            }
            match fs::symlink_metadata(&cur) {
                Ok(m) => {
                    if m.file_type().is_symlink() {
                        return refuse();
                    }
                    if !m.file_type().is_dir() {
                        return Err(format!(
                            "invalid pmu sysfs path (non-directory ancestor): {}",
                            path.display()
                        ));
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    break;
                }
                Err(e) => return Err(format!("stat {}: {e}", cur.display())),
            }
        }
    }

    // Tighten BOTH real directories and symlinks to `<sys_root>/bus/event_source/devices/<name>`.
    let Some(name_os) = path.file_name() else {
        return Err(format!("invalid pmu sysfs path: {}", path.display()));
    };
    let Some(name_str) = name_os.to_str() else {
        return Err(format!("invalid pmu sysfs basename: {}", path.display()));
    };
    if !is_valid_pmu_basename(name_str) {
        return Err(format!("invalid pmu sysfs basename: {}", path.display()));
    }
    let Some(p_devices) = path.parent() else {
        return Err(format!("invalid pmu sysfs path: {}", path.display()));
    };
    let Some(p_event_source) = p_devices.parent() else {
        return Err(format!("invalid pmu sysfs path: {}", path.display()));
    };
    let Some(p_bus) = p_event_source.parent() else {
        return Err(format!("invalid pmu sysfs path: {}", path.display()));
    };
    let Some(sys_root) = p_bus.parent() else {
        return Err(format!("invalid pmu sysfs path: {}", path.display()));
    };
    if p_devices.file_name() != Some(OsStr::new("devices"))
        || p_event_source.file_name() != Some(OsStr::new("event_source"))
        || p_bus.file_name() != Some(OsStr::new("bus"))
    {
        return Err(format!(
            "invalid pmu sysfs path (expected .../bus/event_source/devices/<name>): {}",
            path.display()
        ));
    }

    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    };

    if !meta.file_type().is_symlink() {
        return if meta.file_type().is_dir() {
            Ok(Some(path.to_path_buf()))
        } else {
            Ok(None)
        };
    }

    let Ok(canon) = fs::canonicalize(path) else {
        return refuse();
    };
    if !canon.is_dir() {
        return refuse();
    }

    let Some(canon_name_os) = canon.file_name() else {
        return refuse();
    };
    if name_os != canon_name_os {
        return refuse();
    }

    let allowed_root = if p_devices == Path::new("/sys/bus/event_source/devices") {
        PathBuf::from("/sys/devices")
    } else {
        let root_dir = if sys_root.as_os_str().is_empty() {
            Path::new(".")
        } else {
            sys_root
        };
        let Ok(canon_sys_root) = fs::canonicalize(root_dir) else {
            return refuse();
        };
        canon_sys_root.join("devices")
    };

    if canon.starts_with(&allowed_root) && canon != allowed_root {
        Ok(Some(canon))
    } else {
        refuse()
    }
}

/// Probe default PMU sysfs candidates in priority order (`armv8_cortex_a53` -> `armv8_pmuv3` -> `cpu`).
fn resolve_default_pmu_in_root(sys_root: &Path) -> Result<(&'static str, String), String> {
    let devices_dir = sys_root.join("bus/event_source/devices");
    for &(driver, default_abs) in &DEFAULT_PMU_CANDIDATES {
        let candidate = if sys_root == Path::new("/sys") {
            PathBuf::from(default_abs)
        } else {
            devices_dir.join(driver)
        };
        if validate_pmu_sysfs_dir(&candidate)?.is_some() {
            return Ok((driver, candidate.display().to_string()));
        }
    }
    let fallback = if sys_root == Path::new("/sys") {
        DEFAULT_PMU_SYSFS_CORTEX_A53.to_string()
    } else {
        devices_dir.join("armv8_cortex_a53").display().to_string()
    };
    Ok(("unavailable", fallback))
}

fn run_status(cfg: &StatusConfig) -> Result<(), String> {
    let mglru = read_mglru_snapshot(&cfg.mglru_dir)?;
    let (pmu_driver, pmu_sysfs_path) = if let Some(ref custom) = cfg.pmu_sysfs {
        let present = validate_pmu_sysfs_dir(custom)?.is_some();
        (
            if present { "custom" } else { "unavailable" },
            custom.display().to_string(),
        )
    } else {
        resolve_default_pmu_in_root(Path::new("/sys"))?
    };

    if cfg.json {
        let mut out = String::new();
        let _ = write!(
            out,
            "{{\"pmu_driver\":\"{}\",\"pmu_sysfs\":\"{}\",\"mglru_enabled\":{},\"mglru_min_ttl_ms\":{}}}",
            json_escape(pmu_driver),
            json_escape(&pmu_sysfs_path),
            opt_str_json(mglru.enabled.as_deref()),
            opt_u64_json(mglru.min_ttl_ms)
        );
        println!("{out}");
    } else {
        println!(
            "pmu_driver={} pmu_sysfs={} mglru_enabled={} mglru_min_ttl_ms={}",
            pmu_driver,
            pmu_sysfs_path,
            mglru.enabled.as_deref().unwrap_or("unavailable"),
            mglru
                .min_ttl_ms
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unavailable".to_string())
        );
    }
    Ok(())
}

fn execute_audit(cfg: &AuditConfig) -> Result<AuditReport, String> {
    // Validate paths up front so symlink inputs fail fast before opening any counters or sleeping.
    let intr_before = read_regular_no_symlink(&cfg.proc_interrupts)?
        .map(|s| parse_proc_interrupts(&s))
        .unwrap_or_default();
    let backbone_before = read_regular_no_symlink(&cfg.backbone_audit)?
        .map(|s| parse_backbone_audit(&s))
        .unwrap_or_default();
    let mglru_before = read_mglru_snapshot(&cfg.mglru_dir)?;

    xr_sys::install_term_handler();

    // Open all 6 hardware counters (Fail-Open per event/CPU; RAII closes all on drop).
    let mut open_groups: Vec<Vec<PerfCounter>> = Vec::with_capacity(PMU_EVENTS.len());
    let mut opened_fds = 0usize;
    for spec in &PMU_EVENTS {
        let mut group = Vec::new();
        if cfg.self_only {
            if let Ok(c) = PerfCounter::open_self(spec.event_type, spec.config) {
                group.push(c);
                opened_fds += 1;
            }
        } else {
            for cpu in 0..cfg.cpu_count {
                if let Ok(c) = PerfCounter::open_system(spec.event_type, spec.config, cpu as i32) {
                    group.push(c);
                    opened_fds += 1;
                }
            }
        }
        open_groups.push(group);
    }

    for group in &open_groups {
        for c in group {
            let _ = c.reset_and_enable();
        }
    }

    let start_ns = xr_sys::monotonic_ns().unwrap_or(0);
    let target_ns = cfg.duration_secs.saturating_mul(1_000_000_000);
    let mut interrupted = false;
    loop {
        if xr_sys::term_requested() {
            interrupted = true;
            break;
        }
        let now_ns = xr_sys::monotonic_ns().unwrap_or(start_ns.saturating_add(target_ns));
        let elapsed = now_ns.saturating_sub(start_ns);
        if elapsed >= target_ns {
            break;
        }
        let rem_ms = (target_ns - elapsed) / 1_000_000;
        let step_ms = rem_ms.clamp(1, 50);
        thread::sleep(Duration::from_millis(step_ms));
    }

    for group in &open_groups {
        for c in group {
            let _ = c.disable();
        }
    }
    let end_ns = xr_sys::monotonic_ns().unwrap_or(start_ns.saturating_add(target_ns));
    let elapsed_ns = end_ns.saturating_sub(start_ns);
    let elapsed_ms = elapsed_ns / 1_000_000;

    let mut raw_sums: [Option<u64>; 6] = [None; 6];
    let mut opened_events = 0usize;
    for (idx, group) in open_groups.iter().enumerate() {
        if group.is_empty() {
            continue;
        }
        let mut sum = 0u64;
        let mut any_ok = false;
        for c in group {
            if let Ok(v) = c.read_u64() {
                sum = sum.saturating_add(v);
                any_ok = true;
            }
        }
        if any_ok {
            raw_sums[idx] = Some(sum);
            opened_events += 1;
        }
    }
    // Release all perf FDs immediately before post-processing.
    drop(open_groups);

    let pmu = PmuCounts {
        cycles: raw_sums[0],
        instructions: raw_sums[1],
        l1d_refill: raw_sums[2],
        l2d_refill: raw_sums[3],
        br_mis_pred: raw_sums[4],
        bus_cycles: raw_sums[5],
        opened_events,
        opened_fds,
    };

    let intr_after = read_regular_no_symlink(&cfg.proc_interrupts)?
        .map(|s| parse_proc_interrupts(&s))
        .unwrap_or_default();
    let backbone_after = read_regular_no_symlink(&cfg.backbone_audit)?
        .map(|s| parse_backbone_audit(&s))
        .unwrap_or_default();
    let mglru_after = read_mglru_snapshot(&cfg.mglru_dir)?;
    let mglru = MglruSnapshot {
        enabled: mglru_after.enabled.or(mglru_before.enabled),
        min_ttl_ms: mglru_after.min_ttl_ms.or(mglru_before.min_ttl_ms),
    };

    let interrupts = diff_interrupts(&intr_before, &intr_after);
    let backbone = diff_backbone(&backbone_before, &backbone_after);
    let elapsed_s = (elapsed_ns as f64) / 1_000_000_000.0;
    let metrics = analyze_microarch(&pmu, &interrupts, &backbone, elapsed_s);

    Ok(AuditReport {
        duration_requested_secs: cfg.duration_secs,
        elapsed_ms,
        interrupted,
        self_only: cfg.self_only,
        cpu_count: cfg.cpu_count,
        pmu,
        interrupts,
        backbone,
        mglru,
        metrics,
    })
}

/// Parse `/proc/interrupts` (AArch64 AN7581 & x86_64 compatible) for Rescheduling IPIs
/// (stored in backward-compatible `ipi1_*` fields; labeled `IPI0` on AArch64), `arch_timer`, `arm-pmu`.
pub fn parse_proc_interrupts(text: &str) -> InterruptsSnapshot {
    let mut snap = InterruptsSnapshot::default();
    let mut cpu_cols: Option<usize> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if cpu_cols.is_none() && trimmed.starts_with("CPU0") {
            let count = trimmed
                .split_whitespace()
                .filter(|tok| tok.starts_with("CPU"))
                .count();
            if count > 0 {
                cpu_cols = Some(count);
            }
            continue;
        }
        let Some((_irq_label, rest)) = trimmed.split_once(':') else {
            continue;
        };
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        let max_cols = cpu_cols.unwrap_or(tokens.len());
        let mut col_sum = 0u64;
        let mut parsed_cols = 0usize;
        for tok in tokens.iter().take(max_cols) {
            if let Ok(v) = tok.parse::<u64>() {
                col_sum = col_sum.saturating_add(v);
                parsed_cols += 1;
            } else {
                break;
            }
        }
        if parsed_cols == 0 {
            continue;
        }
        let desc = tokens[parsed_cols..].join(" ");
        let desc_lower = desc.to_ascii_lowercase();

        // AArch64 Linux maps IPI0 to "Rescheduling interrupts" and IPI1 to
        // "Function call interrupts"; match strictly by description while
        // preserving the backward-compatible `ipi1_total`/`ipi1_delta` names.
        if desc_lower.contains("rescheduling interrupts") {
            snap.ipi1_total = Some(snap.ipi1_total.unwrap_or(0).saturating_add(col_sum));
        }
        if desc_lower.contains("arch_timer") {
            snap.arch_timer_total = Some(snap.arch_timer_total.unwrap_or(0).saturating_add(col_sum));
        }
        if desc_lower.contains("arm-pmu")
            || desc_lower.contains("armv8-pmu")
            || desc_lower.contains("arm_pmu")
        {
            snap.arm_pmu_online = true;
            snap.arm_pmu_total = Some(snap.arm_pmu_total.unwrap_or(0).saturating_add(col_sum));
        }
    }
    snap
}

pub fn diff_interrupts(before: &InterruptsSnapshot, after: &InterruptsSnapshot) -> InterruptsDelta {
    InterruptsDelta {
        ipi1_delta: before
            .ipi1_total
            .zip(after.ipi1_total)
            .map(|(b, a)| a.saturating_sub(b)),
        arch_timer_delta: before
            .arch_timer_total
            .zip(after.arch_timer_total)
            .map(|(b, a)| a.saturating_sub(b)),
        arm_pmu_delta: before
            .arm_pmu_total
            .zip(after.arm_pmu_total)
            .map(|(b, a)| a.saturating_sub(b)),
        arm_pmu_online: before.arm_pmu_online || after.arm_pmu_online,
    }
}

/// Parse `/sys/kernel/debug/fe/fe_backbone_audit` for `cdm4_drops` and optional `cdm5_drops`.
///
/// `cdm5_drops` priority (aligned with real kernel patches 996-23 & 992-23):
/// 1. `cdm5_oq1_drops=<u64>` (996-23 `pse_cdm5_fc ...` canonical line)
/// 2. `rx_oq1_drop=<u64>` on a line containing token `cdm5` (992-23 `cdm5 rx_oq1_drop=%u`)
/// 3. Legacy fallback: `cdm5_drops=<u64>` or `drops=<u64>` on a `cdm5` line
pub fn parse_backbone_audit(text: &str) -> BackboneSnapshot {
    let mut snap = BackboneSnapshot::default();
    let mut cdm5_oq1_drops: Option<u64> = None;
    let mut cdm5_rx_oq1_drop: Option<u64> = None;
    let mut cdm5_legacy_drops: Option<u64> = None;

    for line in text.lines() {
        let mut line_has_cdm4_port = false;
        let mut line_has_cdm5_port = false;
        let mut line_generic_drops: Option<u64> = None;
        let mut line_rx_oq1_drop: Option<u64> = None;

        for tok in line.split_whitespace() {
            if tok == "cdm4" {
                line_has_cdm4_port = true;
            } else if tok == "cdm5" {
                line_has_cdm5_port = true;
            } else if let Some(val) = tok.strip_prefix("cdm4_drops=") {
                if let Ok(v) = val.parse::<u64>() {
                    snap.cdm4_drops = Some(v);
                }
            } else if let Some(val) = tok.strip_prefix("cdm5_oq1_drops=") {
                if let Ok(v) = val.parse::<u64>() {
                    cdm5_oq1_drops = Some(v);
                }
            } else if let Some(val) = tok.strip_prefix("rx_oq1_drop=") {
                if let Ok(v) = val.parse::<u64>() {
                    line_rx_oq1_drop = Some(v);
                }
            } else if let Some(val) = tok.strip_prefix("cdm5_drops=") {
                if let Ok(v) = val.parse::<u64>() {
                    cdm5_legacy_drops = Some(v);
                }
            } else if let Some(val) = tok.strip_prefix("drops=") {
                if let Ok(v) = val.parse::<u64>() {
                    line_generic_drops = Some(v);
                }
            }
        }
        if snap.cdm4_drops.is_none() && line_has_cdm4_port {
            snap.cdm4_drops = line_generic_drops;
        }
        if line_has_cdm5_port {
            if let Some(v) = line_rx_oq1_drop {
                cdm5_rx_oq1_drop = Some(v);
            }
            if cdm5_legacy_drops.is_none() {
                cdm5_legacy_drops = line_generic_drops;
            }
        }
    }
    snap.cdm5_drops = cdm5_oq1_drops.or(cdm5_rx_oq1_drop).or(cdm5_legacy_drops);
    snap
}

pub fn diff_backbone(before: &BackboneSnapshot, after: &BackboneSnapshot) -> BackboneDelta {
    BackboneDelta {
        cdm4_drops_delta: before
            .cdm4_drops
            .zip(after.cdm4_drops)
            .map(|(b, a)| a.saturating_sub(b)),
        cdm5_drops_delta: before
            .cdm5_drops
            .zip(after.cdm5_drops)
            .map(|(b, a)| a.saturating_sub(b)),
    }
}

/// Pure microarchitecture analysis engine (zero I/O, 100% unit-testable).
pub fn analyze_microarch(
    pmu: &PmuCounts,
    intr: &InterruptsDelta,
    backbone: &BackboneDelta,
    elapsed_s: f64,
) -> MicroarchMetrics {
    let cpi = match (pmu.cycles, pmu.instructions) {
        (Some(c), Some(ins)) if ins > 0 => Some(c as f64 / ins as f64),
        _ => None,
    };
    let ipc = match (pmu.instructions, pmu.cycles) {
        (Some(ins), Some(c)) if c > 0 => Some(ins as f64 / c as f64),
        _ => None,
    };
    let l1d_mpki = match (pmu.l1d_refill, pmu.instructions) {
        (Some(m), Some(ins)) if ins > 0 => Some((m as f64 * 1000.0) / ins as f64),
        _ => None,
    };
    let l2d_mpki = match (pmu.l2d_refill, pmu.instructions) {
        (Some(m), Some(ins)) if ins > 0 => Some((m as f64 * 1000.0) / ins as f64),
        _ => None,
    };
    let branch_miss_mpki = match (pmu.br_mis_pred, pmu.instructions) {
        (Some(m), Some(ins)) if ins > 0 => Some((m as f64 * 1000.0) / ins as f64),
        _ => None,
    };
    let bus_ratio = match (pmu.bus_cycles, pmu.cycles) {
        (Some(b), Some(c)) if c > 0 => Some(b as f64 / c as f64),
        _ => None,
    };
    let ipi1_per_sec = if elapsed_s > 0.0 && elapsed_s.is_finite() {
        intr.ipi1_delta.map(|d| d as f64 / elapsed_s)
    } else {
        None
    };

    let false_sharing_risk = classify_false_sharing(l2d_mpki, bus_ratio, ipi1_per_sec);

    let mut diagnostics = Vec::new();
    if pmu.opened_events == 0 {
        diagnostics.push(
            "pmu_counters=unavailable: perf_event_open denied or unsupported; cross-subsystem metrics still valid"
                .to_string(),
        );
    }
    if let Some(d4) = backbone.cdm4_drops_delta {
        if d4 > 0 {
            diagnostics.push(format!(
                "cdm4_drops_delta={d4}: FE PSE CDM4 drops increased during window; correlate with L2D/bus contention and RPS/IRQ affinity"
            ));
        }
    }
    if let Some(d5) = backbone.cdm5_drops_delta {
        if d5 > 0 {
            diagnostics.push(format!(
                "cdm5_drops_delta={d5}: FE PSE CDM5 drops increased during window"
            ));
        }
    }
    if false_sharing_risk == FalseSharingRisk::High {
        diagnostics.push(
            "false_sharing_risk=high: elevated L2D refill MPKI / bus_ratio / IPI1 rate detected; inspect hot cachelines and lock contention"
                .to_string(),
        );
    }

    MicroarchMetrics {
        cpi,
        ipc,
        l1d_mpki,
        l2d_mpki,
        branch_miss_mpki,
        bus_ratio,
        ipi1_per_sec,
        false_sharing_risk,
        diagnostics,
    }
}

fn classify_false_sharing(
    l2d_mpki: Option<f64>,
    bus_ratio: Option<f64>,
    ipi1_per_sec: Option<f64>,
) -> FalseSharingRisk {
    if l2d_mpki.is_none() && bus_ratio.is_none() && ipi1_per_sec.is_none() {
        return FalseSharingRisk::Unavailable;
    }
    let l2 = l2d_mpki.unwrap_or(0.0);
    let bus = bus_ratio.unwrap_or(0.0);
    let ipi = ipi1_per_sec.unwrap_or(0.0);

    if l2 >= 15.0
        || (l2 >= 8.0 && (bus >= 0.35 || ipi >= 5000.0))
        || (bus >= 0.50 && ipi >= 5000.0)
    {
        FalseSharingRisk::High
    } else if l2 >= 5.0 || bus >= 0.20 || ipi >= 2000.0 {
        FalseSharingRisk::Elevated
    } else {
        FalseSharingRisk::Low
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn opt_u64_json(v: Option<u64>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    }
}

fn opt_f64_json(v: Option<f64>) -> String {
    match v {
        Some(f) if f.is_finite() => format!("{f:.4}"),
        _ => "null".to_string(),
    }
}

fn opt_str_json(v: Option<&str>) -> String {
    match v {
        Some(s) => format!("\"{}\"", json_escape(s)),
        None => "null".to_string(),
    }
}

fn opt_u64_text(v: Option<u64>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "unavailable".to_string(),
    }
}

fn opt_f64_text(v: Option<f64>) -> String {
    match v {
        Some(f) if f.is_finite() => format!("{f:.3}"),
        _ => "unavailable".to_string(),
    }
}

fn format_audit_json(r: &AuditReport) -> String {
    let diag_items: Vec<String> = r
        .metrics
        .diagnostics
        .iter()
        .map(|d| format!("\"{}\"", json_escape(d)))
        .collect();
    let pmu_status = if r.pmu.opened_events == 0 {
        "unavailable"
    } else if r.pmu.opened_events == PMU_EVENTS.len() {
        "ok"
    } else {
        "partial"
    };
    format!(
        concat!(
            "{{\"mode\":\"{}\",\"duration_requested_secs\":{},\"elapsed_ms\":{},\"interrupted\":{},\"cpu_count\":{},",
            "\"pmu_counters\":\"{}\",\"pmu_opened_events\":{},\"pmu_opened_fds\":{},",
            "\"counters\":{{\"cycles\":{},\"instructions\":{},\"l1d_refill\":{},\"l2d_refill\":{},\"br_mis_pred\":{},\"bus_cycles\":{}}},",
            "\"metrics\":{{\"cpi\":{},\"ipc\":{},\"l1d_mpki\":{},\"l2d_mpki\":{},\"branch_miss_mpki\":{},\"bus_ratio\":{},\"ipi1_per_sec\":{},\"false_sharing_risk\":\"{}\"}},",
            "\"interrupts\":{{\"ipi1_delta\":{},\"arch_timer_delta\":{},\"arm_pmu_online\":{},\"arm_pmu_delta\":{}}},",
            "\"backbone\":{{\"cdm4_drops_delta\":{},\"cdm5_drops_delta\":{}}},",
            "\"mglru\":{{\"enabled\":{},\"min_ttl_ms\":{}}},",
            "\"diagnostics\":[{}]}}"
        ),
        if r.self_only { "self_only" } else { "system" },
        r.duration_requested_secs,
        r.elapsed_ms,
        r.interrupted,
        r.cpu_count,
        pmu_status,
        r.pmu.opened_events,
        r.pmu.opened_fds,
        opt_u64_json(r.pmu.cycles),
        opt_u64_json(r.pmu.instructions),
        opt_u64_json(r.pmu.l1d_refill),
        opt_u64_json(r.pmu.l2d_refill),
        opt_u64_json(r.pmu.br_mis_pred),
        opt_u64_json(r.pmu.bus_cycles),
        opt_f64_json(r.metrics.cpi),
        opt_f64_json(r.metrics.ipc),
        opt_f64_json(r.metrics.l1d_mpki),
        opt_f64_json(r.metrics.l2d_mpki),
        opt_f64_json(r.metrics.branch_miss_mpki),
        opt_f64_json(r.metrics.bus_ratio),
        opt_f64_json(r.metrics.ipi1_per_sec),
        r.metrics.false_sharing_risk.as_str(),
        opt_u64_json(r.interrupts.ipi1_delta),
        opt_u64_json(r.interrupts.arch_timer_delta),
        r.interrupts.arm_pmu_online,
        opt_u64_json(r.interrupts.arm_pmu_delta),
        opt_u64_json(r.backbone.cdm4_drops_delta),
        opt_u64_json(r.backbone.cdm5_drops_delta),
        opt_str_json(r.mglru.enabled.as_deref()),
        opt_u64_json(r.mglru.min_ttl_ms),
        diag_items.join(","),
    )
}

fn format_audit_text(r: &AuditReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "pmu_audit mode={} duration_s={} elapsed_ms={} interrupted={} cpus={} opened_events={}/6",
        if r.self_only { "self_only" } else { "system" },
        r.duration_requested_secs,
        r.elapsed_ms,
        r.interrupted,
        r.cpu_count,
        r.pmu.opened_events,
    );
    let _ = writeln!(
        out,
        "counters cycles={} instructions={} l1d_refill={} l2d_refill={} br_mis_pred={} bus_cycles={}",
        opt_u64_text(r.pmu.cycles),
        opt_u64_text(r.pmu.instructions),
        opt_u64_text(r.pmu.l1d_refill),
        opt_u64_text(r.pmu.l2d_refill),
        opt_u64_text(r.pmu.br_mis_pred),
        opt_u64_text(r.pmu.bus_cycles),
    );
    let _ = writeln!(
        out,
        "metrics cpi={} ipc={} l1d_mpki={} l2d_mpki={} br_miss_mpki={} bus_ratio={} ipi1_per_sec={} false_sharing_risk={}",
        opt_f64_text(r.metrics.cpi),
        opt_f64_text(r.metrics.ipc),
        opt_f64_text(r.metrics.l1d_mpki),
        opt_f64_text(r.metrics.l2d_mpki),
        opt_f64_text(r.metrics.branch_miss_mpki),
        opt_f64_text(r.metrics.bus_ratio),
        opt_f64_text(r.metrics.ipi1_per_sec),
        r.metrics.false_sharing_risk.as_str(),
    );
    let _ = writeln!(
        out,
        "interrupts ipi1_delta={} arch_timer_delta={} arm_pmu_online={} arm_pmu_delta={}",
        opt_u64_text(r.interrupts.ipi1_delta),
        opt_u64_text(r.interrupts.arch_timer_delta),
        r.interrupts.arm_pmu_online,
        opt_u64_text(r.interrupts.arm_pmu_delta),
    );
    let _ = write!(
        out,
        "backbone cdm4_drops_delta={} cdm5_drops_delta={} mglru_enabled={} mglru_min_ttl_ms={}",
        opt_u64_text(r.backbone.cdm4_drops_delta),
        opt_u64_text(r.backbone.cdm5_drops_delta),
        r.mglru.enabled.as_deref().unwrap_or("unavailable"),
        opt_u64_text(r.mglru.min_ttl_ms),
    );
    for d in &r.metrics.diagnostics {
        let _ = write!(out, "\ndiagnostic: {d}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx_eq(a: Option<f64>, b: f64) -> bool {
        a.is_some_and(|v| (v - b).abs() < 1e-6)
    }

    #[test]
    fn microarch_metrics_and_divide_by_zero_guard() {
        let pmu = PmuCounts {
            cycles: Some(2_000_000),
            instructions: Some(1_000_000),
            l1d_refill: Some(12_000),
            l2d_refill: Some(3_000),
            br_mis_pred: Some(4_500),
            bus_cycles: Some(200_000),
            opened_events: 6,
            opened_fds: 24,
        };
        let intr = InterruptsDelta {
            ipi1_delta: Some(1_000),
            arch_timer_delta: Some(4_000),
            arm_pmu_delta: Some(0),
            arm_pmu_online: true,
        };
        let bb = BackboneDelta {
            cdm4_drops_delta: Some(0),
            cdm5_drops_delta: Some(0),
        };
        let m = analyze_microarch(&pmu, &intr, &bb, 10.0);
        assert!(approx_eq(m.cpi, 2.0));
        assert!(approx_eq(m.ipc, 0.5));
        assert!(approx_eq(m.l1d_mpki, 12.0));
        assert!(approx_eq(m.l2d_mpki, 3.0));
        assert!(approx_eq(m.branch_miss_mpki, 4.5));
        assert!(approx_eq(m.bus_ratio, 0.1));
        assert!(approx_eq(m.ipi1_per_sec, 100.0));
        assert_eq!(m.false_sharing_risk, FalseSharingRisk::Low);

        // Divide-by-zero protection: cycles=0, instructions=0, elapsed=0.0
        let zero_pmu = PmuCounts {
            cycles: Some(0),
            instructions: Some(0),
            l1d_refill: Some(10),
            l2d_refill: Some(5),
            br_mis_pred: Some(2),
            bus_cycles: Some(1),
            opened_events: 6,
            opened_fds: 6,
        };
        let mz = analyze_microarch(&zero_pmu, &intr, &bb, 0.0);
        assert_eq!(mz.cpi, None);
        assert_eq!(mz.ipc, None);
        assert_eq!(mz.l1d_mpki, None);
        assert_eq!(mz.l2d_mpki, None);
        assert_eq!(mz.branch_miss_mpki, None);
        assert_eq!(mz.bus_ratio, None);
        assert_eq!(mz.ipi1_per_sec, None);
        assert_eq!(mz.false_sharing_risk, FalseSharingRisk::Unavailable);
    }

    #[test]
    fn false_sharing_risk_classification_boundaries() {
        assert_eq!(
            classify_false_sharing(None, None, None),
            FalseSharingRisk::Unavailable
        );
        assert_eq!(
            classify_false_sharing(Some(4.9), Some(0.19), Some(1999.0)),
            FalseSharingRisk::Low
        );
        assert_eq!(
            classify_false_sharing(Some(5.0), Some(0.10), Some(100.0)),
            FalseSharingRisk::Elevated
        );
        assert_eq!(
            classify_false_sharing(Some(1.0), Some(0.20), Some(100.0)),
            FalseSharingRisk::Elevated
        );
        assert_eq!(
            classify_false_sharing(Some(1.0), Some(0.10), Some(2000.0)),
            FalseSharingRisk::Elevated
        );
        assert_eq!(
            classify_false_sharing(Some(15.0), Some(0.10), Some(100.0)),
            FalseSharingRisk::High
        );
        assert_eq!(
            classify_false_sharing(Some(8.0), Some(0.35), Some(100.0)),
            FalseSharingRisk::High
        );
        assert_eq!(
            classify_false_sharing(Some(8.0), Some(0.10), Some(5000.0)),
            FalseSharingRisk::High
        );
        assert_eq!(
            classify_false_sharing(Some(1.0), Some(0.50), Some(5000.0)),
            FalseSharingRisk::High
        );
    }

    #[test]
    fn parse_aarch64_an7581_proc_interrupts_and_diff() {
        let before_txt = "\
           CPU0       CPU1       CPU2       CPU3
 11:     100000     100500     101000     102000     GICv3  30 Level     arch_timer
 18:         10         20         30         40     GICv3  23 Level     arm-pmu
IPI0:      1000       2000       3000       4000       Rescheduling interrupts
IPI1:     50000      60000      70000      80000       Function call interrupts
";
        let after_txt = "\
           CPU0       CPU1       CPU2       CPU3
 11:     101000     101500     102000     103000     GICv3  30 Level     arch_timer
 18:         12         22         32         42     GICv3  23 Level     arm-pmu
IPI0:      1500       2500       3500       4500       Rescheduling interrupts
IPI1:     90000     100000     110000     120000       Function call interrupts
";
        let b = parse_proc_interrupts(before_txt);
        let a = parse_proc_interrupts(after_txt);
        let d = diff_interrupts(&b, &a);
        // Must count ONLY IPI0 Rescheduling interrupts, NEVER IPI1 Function call interrupts.
        assert_eq!(b.ipi1_total, Some(10_000));
        assert_eq!(d.ipi1_delta, Some(2_000));
        assert_eq!(d.arch_timer_delta, Some(4_000));
        assert_eq!(d.arm_pmu_delta, Some(8));
        assert!(d.arm_pmu_online);
    }

    #[test]
    fn parse_backbone_audit_cdm4_and_cdm5_deltas_and_diagnostics() {
        // Real 996-23 kernel format (cdm5_oq1_drops) takes precedence over 992-23 & legacy.
        let before_996 = "\
pse_cdm4 fq_limit=4096 all_rsv=512 free_pages=3000 cdm4_drops=12
pse_cdm5_fc cdm5_iq=4 cdm5_oq=2 cdm5_oq1_drops=3 fc_cfg=0x00000001 tdma_share_dis=0 port6_share_dis=0 share_used=128 share_free=3968 share_hthd=3072 share_mthd=2048 share_lthd=1024 backpressure_state=normal
";
        let after_996 = "\
pse_cdm4 fq_limit=4096 all_rsv=512 free_pages=2980 cdm4_drops=19
pse_cdm5_fc cdm5_iq=8 cdm5_oq=5 cdm5_oq1_drops=9 fc_cfg=0x00000001 tdma_share_dis=0 port6_share_dis=0 share_used=512 share_free=3584 share_hthd=3072 share_mthd=2048 share_lthd=1024 backpressure_state=active
";
        let db = diff_backbone(
            &parse_backbone_audit(before_996),
            &parse_backbone_audit(after_996),
        );
        assert_eq!(db.cdm4_drops_delta, Some(7));
        assert_eq!(db.cdm5_drops_delta, Some(6));

        let m = analyze_microarch(&PmuCounts::default(), &InterruptsDelta::default(), &db, 10.0);
        assert!(m.diagnostics.iter().any(|s| s.contains("cdm4_drops_delta=7")));
        assert!(m.diagnostics.iter().any(|s| s.contains("cdm5_drops_delta=6")));

        // Real 992-23 kernel format (cdm5 rx_oq1_drop=%u)
        let before_992 = "cdm4 drops=10\ncdm5 rx_oq1_drop=4\n";
        let after_992 = "cdm4 drops=15\ncdm5 rx_oq1_drop=11\n";
        let db_992 = diff_backbone(
            &parse_backbone_audit(before_992),
            &parse_backbone_audit(after_992),
        );
        assert_eq!(db_992.cdm4_drops_delta, Some(5));
        assert_eq!(db_992.cdm5_drops_delta, Some(7));

        // Legacy cdm5_drops= still supported when 996-23 and 992-23 absent.
        let legacy = parse_backbone_audit("pse_cdm4 cdm4_drops=2 cdm5_drops=8\n");
        assert_eq!(legacy.cdm4_drops, Some(2));
        assert_eq!(legacy.cdm5_drops, Some(8));

        // Precedence: 996-23 cdm5_oq1_drops wins over 992-23 rx_oq1_drop and legacy cdm5_drops.
        let mixed = parse_backbone_audit(
            "cdm5 rx_oq1_drop=50\npse_cdm4 cdm5_drops=99\npse_cdm5_fc cdm5_oq1_drops=17\n",
        );
        assert_eq!(mixed.cdm5_drops, Some(17));
    }

    #[test]
    fn validate_pmu_sysfs_dir_allows_kernel_symlinks_and_blocks_escapes() {
        let base = std::env::temp_dir().join(format!(
            "xr-box-pmu-sysfs-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let sys_root = base.join("sys");
        let bus_devs = sys_root.join("bus/event_source/devices");
        let real_a53 = sys_root.join("devices/armv8_cortex_a53");
        let real_pmu = sys_root.join("devices/armv8_pmuv3");
        let real_nested = sys_root.join("devices/platform/cpu");
        let real_other = sys_root.join("devices/other_dev");
        let outside_evil_sub = base.join("outside/evil/sub");
        let regular_file = sys_root.join("devices/file_pmu");
        fs::create_dir_all(&bus_devs).unwrap();
        fs::create_dir_all(&real_a53).unwrap();
        fs::create_dir_all(&real_pmu).unwrap();
        fs::create_dir_all(&real_nested).unwrap();
        fs::create_dir_all(&real_other).unwrap();
        fs::create_dir_all(&outside_evil_sub).unwrap();
        fs::write(&regular_file, b"not a dir").unwrap();

        // Legitimate AN7581 real PMU symlink: ../../../devices/armv8_cortex_a53
        let a53_link = bus_devs.join("armv8_cortex_a53");
        std::os::unix::fs::symlink("../../../devices/armv8_cortex_a53", &a53_link).unwrap();
        assert_eq!(
            validate_pmu_sysfs_dir(&a53_link).unwrap(),
            Some(fs::canonicalize(&real_a53).unwrap())
        );

        // Legitimate generic PMUv3 symlink: ../../../devices/armv8_pmuv3
        let good_link = bus_devs.join("armv8_pmuv3");
        std::os::unix::fs::symlink("../../../devices/armv8_pmuv3", &good_link).unwrap();
        let resolved = validate_pmu_sysfs_dir(&good_link).unwrap();
        assert_eq!(resolved, Some(fs::canonicalize(&real_pmu).unwrap()));

        // Legitimate nested devices target: ../../../devices/platform/cpu
        let nested_link = bus_devs.join("cpu");
        std::os::unix::fs::symlink("../../../devices/platform/cpu", &nested_link).unwrap();
        let resolved_nested = validate_pmu_sysfs_dir(&nested_link).unwrap();
        assert_eq!(resolved_nested, Some(fs::canonicalize(&real_nested).unwrap()));

        // Default candidate priority: armv8_cortex_a53 > armv8_pmuv3 > cpu > unavailable
        let (drv, path_str) = resolve_default_pmu_in_root(&sys_root).unwrap();
        assert_eq!(drv, "armv8_cortex_a53");
        assert!(path_str.ends_with("/bus/event_source/devices/armv8_cortex_a53"));

        fs::remove_file(&a53_link).unwrap();
        let (drv2, _) = resolve_default_pmu_in_root(&sys_root).unwrap();
        assert_eq!(drv2, "armv8_pmuv3");

        fs::remove_file(&good_link).unwrap();
        let (drv3, _) = resolve_default_pmu_in_root(&sys_root).unwrap();
        assert_eq!(drv3, "cpu");

        fs::remove_file(&nested_link).unwrap();
        let (drv4, fallback_str) = resolve_default_pmu_in_root(&sys_root).unwrap();
        assert_eq!(drv4, "unavailable");
        assert!(fallback_str.ends_with("/bus/event_source/devices/armv8_cortex_a53"));

        // Restore good_link for lexical/adversarial negative tests
        std::os::unix::fs::symlink("../../../devices/armv8_pmuv3", &good_link).unwrap();

        // Lexical rejections: empty, root "/", trailing slash, duplicate slash "//", "." / ".."
        assert!(validate_pmu_sysfs_dir(Path::new("")).is_err());
        assert!(validate_pmu_sysfs_dir(Path::new("/")).is_err());
        assert!(validate_pmu_sysfs_dir(&PathBuf::from(format!("{}/", good_link.display()))).is_err());
        assert!(validate_pmu_sysfs_dir(&PathBuf::from(format!(
            "{}//armv8_pmuv3",
            bus_devs.display()
        )))
        .is_err());

        // Non-PMU real directories like /etc must be rejected (tightened PMU contract)
        assert!(validate_pmu_sysfs_dir(Path::new("/etc")).is_err());

        // Non-existent valid PMU path -> Ok(None) (Fail-Open)
        assert_eq!(
            validate_pmu_sysfs_dir(&bus_devs.join("nonexistent")).unwrap(),
            None
        );

        // Spoofed basename mismatch: armv8_fake -> ../../../devices/other_dev
        let spoof_link = bus_devs.join("armv8_fake");
        std::os::unix::fs::symlink("../../../devices/other_dev", &spoof_link).unwrap();
        assert!(validate_pmu_sysfs_dir(&spoof_link)
            .unwrap_err()
            .contains("refusing symlink"));

        // Escape outside <sys_root>/devices/ + adversarial traversal forms:
        // evil, evil/., evil/.., evil/sub, evil/../evil, etc_link/.
        let evil_link = bus_devs.join("evil");
        std::os::unix::fs::symlink("../../../../outside/evil", &evil_link).unwrap();
        assert!(validate_pmu_sysfs_dir(&evil_link)
            .unwrap_err()
            .contains("refusing symlink"));
        assert!(validate_pmu_sysfs_dir(&PathBuf::from(format!("{}/.", evil_link.display()))).is_err());
        assert!(validate_pmu_sysfs_dir(&PathBuf::from(format!("{}/..", evil_link.display()))).is_err());
        assert!(validate_pmu_sysfs_dir(&PathBuf::from(format!("{}/sub", evil_link.display())))
            .unwrap_err()
            .contains("refusing symlink"));
        assert!(validate_pmu_sysfs_dir(&PathBuf::from(format!(
            "{}/../evil",
            evil_link.display()
        )))
        .is_err());

        let etc_link = bus_devs.join("etc_link");
        std::os::unix::fs::symlink("/etc", &etc_link).unwrap();
        assert!(validate_pmu_sysfs_dir(&etc_link)
            .unwrap_err()
            .contains("refusing symlink"));
        assert!(validate_pmu_sysfs_dir(&PathBuf::from(format!("{}/.", etc_link.display()))).is_err());

        // Intermediate ancestor symlink (bus -> real_bus) must be refused
        let alt_sys = base.join("alt_sys");
        fs::create_dir_all(&alt_sys).unwrap();
        std::os::unix::fs::symlink(sys_root.join("bus"), alt_sys.join("bus")).unwrap();
        assert!(
            validate_pmu_sysfs_dir(&alt_sys.join("bus/event_source/devices/armv8_pmuv3"))
                .unwrap_err()
                .contains("refusing symlink")
        );

        // Symlink to regular file inside devices/ -> refused
        let file_link = bus_devs.join("file_pmu");
        std::os::unix::fs::symlink("../../../devices/file_pmu", &file_link).unwrap();
        assert!(validate_pmu_sysfs_dir(&file_link)
            .unwrap_err()
            .contains("refusing symlink"));

        // Symlink outside bus/event_source/devices -> refused (invalid path contract)
        let wrong_parent = base.join("wrong/armv8_pmuv3");
        fs::create_dir_all(wrong_parent.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real_pmu, &wrong_parent).unwrap();
        assert!(validate_pmu_sysfs_dir(&wrong_parent).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cli_duration_and_cpu_count_bounds() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(parse_audit_args(&s(&["--duration", "0"])).is_err());
        assert!(parse_audit_args(&s(&["--duration", "31"])).is_err());
        assert!(parse_audit_args(&s(&["--duration", "abc"])).is_err());
        assert!(parse_audit_args(&s(&["--cpu-count", "0"])).is_err());
        assert!(parse_audit_args(&s(&["--cpu-count", "17"])).is_err());
        let ok = parse_audit_args(&s(&["--duration", "10", "--cpu-count", "4", "--json"])).unwrap();
        assert_eq!(ok.duration_secs, 10);
        assert_eq!(ok.cpu_count, 4);
        assert!(ok.json);
    }

    #[test]
    fn symlink_inputs_are_refused() {
        let base = std::env::temp_dir().join(format!("xr-box-pmu-sym-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let target = base.join("target.txt");
        let link = base.join("link.txt");
        fs::write(&target, b"IPI1: 1 2 3 4 Rescheduling interrupts\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = read_regular_no_symlink(&link).unwrap_err();
        assert!(err.contains("refusing symlink"), "unexpected err: {err}");

        let link_dir = base.join("mglru_link");
        std::os::unix::fs::symlink(&base, &link_dir).unwrap();
        let dir_err = read_mglru_snapshot(&link_dir).unwrap_err();
        assert!(dir_err.contains("refusing symlink"), "unexpected err: {dir_err}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn audit_json_contains_valid_fields_and_escaping() {
        let report = AuditReport {
            duration_requested_secs: 10,
            elapsed_ms: 10_005,
            interrupted: false,
            self_only: false,
            cpu_count: 4,
            pmu: PmuCounts {
                cycles: Some(1000),
                instructions: Some(500),
                l1d_refill: Some(5),
                l2d_refill: Some(2),
                br_mis_pred: Some(1),
                bus_cycles: Some(100),
                opened_events: 6,
                opened_fds: 24,
            },
            interrupts: InterruptsDelta {
                ipi1_delta: Some(50),
                arch_timer_delta: Some(400),
                arm_pmu_delta: Some(0),
                arm_pmu_online: true,
            },
            backbone: BackboneDelta {
                cdm4_drops_delta: Some(0),
                cdm5_drops_delta: None,
            },
            mglru: MglruSnapshot {
                enabled: Some("0x0007".to_string()),
                min_ttl_ms: Some(1000),
            },
            metrics: analyze_microarch(
                &PmuCounts {
                    cycles: Some(1000),
                    instructions: Some(500),
                    l1d_refill: Some(5),
                    l2d_refill: Some(2),
                    br_mis_pred: Some(1),
                    bus_cycles: Some(100),
                    opened_events: 6,
                    opened_fds: 24,
                },
                &InterruptsDelta {
                    ipi1_delta: Some(50),
                    arch_timer_delta: Some(400),
                    arm_pmu_delta: Some(0),
                    arm_pmu_online: true,
                },
                &BackboneDelta {
                    cdm4_drops_delta: Some(0),
                    cdm5_drops_delta: None,
                },
                10.0,
            ),
        };
        let j = format_audit_json(&report);
        assert!(j.starts_with('{') && j.ends_with('}'));
        assert!(j.contains("\"pmu_counters\":\"ok\""));
        assert!(j.contains("\"false_sharing_risk\":\"low\""));
        assert!(j.contains("\"enabled\":\"0x0007\""));
        assert!(j.contains("\"min_ttl_ms\":1000"));
        assert_eq!(json_escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
