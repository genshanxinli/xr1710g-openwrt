//! `xr-box irq` — pure-Rust replacement for `etc/init.d/qdma-irq-affinity`.
//!
//! Unified 4×A53 IRQ topology (W1-T06 / Wave 9 M4 / SUPER-04):
//!   CPU0: management, low-speed, self-heal, QDMA0 RX bank0 (eth.0/.2/.6),
//!         NPU MBOX + 8x WDT, FE/PDMA error radar lines (airoha_eth.fe_err/.pdma)
//!   CPU1: wired QDMA1 main domain (eth.4 RX, eth.5 TX bank1), mt76-npu.0
//!         (and eth.1/.3/.7 under `vpn-edge` profile)
//!   CPU2: 1fc00000.pcie exclusively (carries mt7996e 6G+5G MSI)
//!   CPU3: 1fc40000.pcie (2.4G), mt76-npu.1, airoha-soe,
//!         and (mainline) airoha_eth.1/.3/.7
//!
//! PCIe MSI domains marked `MSI_FLAG_NO_AFFINITY` cannot be pinned directly;
//! mirroring kernel patch 992-35, their parent PCIe host IRQ is pinned instead
//! so an `mt7996e` MSI never silently stays on CPU0.
//!
//! `FeRadarBackoff` and `parse_fe_err_radar` are pure host-side helpers that
//! mirror kernel patch 996-17 (FE/PDMA error IRQ radar) for offline
//! reconciliation with the debugfs `fe_err_radar` snapshot. They have no
//! production caller in `xr-box` yet, so they carry `#[allow(dead_code)]`
//! like the existing `qdma_bank0` helper; remove the attributes once a
//! consumer (e.g. a `xr-box irq radar` diagnostic subcommand) is wired in.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::common::sysroot_path;

const QDMA_IRQ_NAME: &str = "airoha_eth";
const OTHER_IRQ_NAMES: &[&str] = &[
    "airoha_eth.fe_err",
    "airoha_eth.pdma",
    "airoha-npu-mbox",
    "airoha-npu-wdt",
    "airoha_wdt",
    "1fbf0100.watchdog",
    "1efbd000.thermal-sensor",
    "mt7530",
    "pinctrl",
    "1faa1000.rng",
    "ttyS0",
    "mt76-npu",
    "mt7996e-hif",
    "mt7996e",
    "airoha-soe",
    "1fc00000.pcie",
    "1fc40000.pcie",
];

/// Backoff ladder (seconds) mirroring kernel patch 996-17 (`30s -> 120s -> 300s`).
#[allow(dead_code)]
pub const FE_RADAR_BACKOFF_SECS: [u64; 3] = [30, 120, 300];

/// SUPER-04 hardware watchdog timeout contract (seconds).
#[allow(dead_code)]
pub const SUPER04_HARD_WDT_TIMEOUT_SECS: u64 = 28;

/// SUPER-04 runtime NAND write budget (zero flash wear during 24x7 operation).
#[allow(dead_code)]
pub const SUPER04_NAND_WRITE_BUDGET_BYTES_PER_DAY: u64 = 0;

/// SUPER-04 experimental feature gates (all MUST default to `false` in production).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Super04ExpGates {
    /// `IDEA-WIRE-17`: `xr_exp.phy.tdr_led`
    pub phy_tdr_led: bool,
    /// `IDEA-DMA-14`: `xr_exp.dma.tdma_bb`
    pub tdma_bb: bool,
    /// `IDEA-OPS-14`: `xr_exp.ab.auto_migrate`
    pub ab_auto_migrate: bool,
}

#[allow(dead_code)]
impl Super04ExpGates {
    pub const PRODUCTION_DEFAULT: Self = Self {
        phy_tdr_led: false,
        tdma_bb: false,
        ab_auto_migrate: false,
    };

    pub const fn all_disabled(self) -> bool {
        !self.phy_tdr_led && !self.tdma_bb && !self.ab_auto_migrate
    }
}

const _: () = {
    assert!(FE_RADAR_BACKOFF_SECS[0] == 30);
    assert!(FE_RADAR_BACKOFF_SECS[1] == 120);
    assert!(FE_RADAR_BACKOFF_SECS[2] == 300);
    assert!(SUPER04_HARD_WDT_TIMEOUT_SECS == 28);
    assert!(SUPER04_NAND_WRITE_BUDGET_BYTES_PER_DAY == 0);
    assert!(Super04ExpGates::PRODUCTION_DEFAULT.all_disabled());
};

/// Active IRQ placement profile aligned with `etc/init.d/qdma-irq-affinity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IrqProfile {
    #[default]
    Mainline,
    VpnEdge,
}

impl IrqProfile {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "vpn-edge" => Self::VpnEdge,
            _ => Self::Mainline,
        }
    }
}

/// Read-only snapshot row parsed from debugfs `fe_err_radar`.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeErrRadarEntry {
    pub name: String,
    pub irq: i32,
    pub enabled: bool,
    pub total_count: i64,
    pub storm_trips: u64,
    pub masked: bool,
    pub backoff_sec: u64,
    pub last_cdm4_drops: u32,
}

/// Pure rate-limit / backoff state machine for FE/PDMA error IRQ radar alerts.
///
/// Mirrors kernel patch 996-17 exactly, including the `rearm_work` step:
/// a trip masks the IRQ for the current backoff window, `record_rearm(now)`
/// marks the instant `rearm_work` re-enables it, and the backoff stage only
/// resets when a later IRQ arrives strictly after
/// `rearm_sec + active_window_sec` (i.e. one full backoff window past rearm).
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeRadarBackoff {
    stage: usize,
    trip_count: u64,
    last_alert_sec: Option<u64>,
    active_window_sec: u64,
    rearm_sec: Option<u64>,
}

impl Default for FeRadarBackoff {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl FeRadarBackoff {
    pub const fn new() -> Self {
        Self {
            stage: 0,
            trip_count: 0,
            last_alert_sec: None,
            active_window_sec: 0,
            rearm_sec: None,
        }
    }

    pub fn current_backoff_sec(&self) -> u64 {
        let idx = self.stage.min(FE_RADAR_BACKOFF_SECS.len() - 1);
        FE_RADAR_BACKOFF_SECS[idx]
    }

    pub fn trip_count(&self) -> u64 {
        self.trip_count
    }

    /// Mirror kernel `rearm_work`: record the instant the IRQ was re-armed.
    pub fn record_rearm(&mut self, now_sec: u64) {
        self.rearm_sec = Some(now_sec);
    }

    /// Reset backoff to `30s` if quiet time past rearm exceeds one full
    /// active backoff window (kernel `time_after(now, rearm + last_backoff)`).
    pub fn check_quiet_reset(&mut self, now_sec: u64) -> bool {
        if let (Some(rearm), Some(_last)) = (self.rearm_sec, self.last_alert_sec) {
            if self.active_window_sec > 0
                && now_sec > rearm.saturating_add(self.active_window_sec)
                && self.stage > 0
            {
                self.stage = 0;
                return true;
            }
        }
        false
    }

    /// Record a storm trip; returns `Some(backoff_sec)` when an alert should be emitted.
    pub fn record_trip(&mut self, now_sec: u64) -> Option<u64> {
        self.check_quiet_reset(now_sec);
        if let Some(last) = self.last_alert_sec {
            if now_sec < last.saturating_add(self.active_window_sec) {
                return None;
            }
        }
        let secs = self.current_backoff_sec();
        self.trip_count = self.trip_count.saturating_add(1);
        self.last_alert_sec = Some(now_sec);
        self.active_window_sec = secs;
        if self.stage + 1 < FE_RADAR_BACKOFF_SECS.len() {
            self.stage += 1;
        }
        Some(secs)
    }
}

/// Parse read-only debugfs `fe_err_radar` telemetry lines.
///
/// `backoff_sec` is the currently effective (last masked) backoff window from
/// the kernel, `0` before the first storm trip. Lines without a valid `irq=`
/// field are ignored; unknown keys are skipped.
#[allow(dead_code)]
pub fn parse_fe_err_radar(text: &str) -> Vec<FeErrRadarEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else {
            continue;
        };
        let mut entry = FeErrRadarEntry {
            name: name.to_string(),
            irq: 0,
            enabled: false,
            total_count: 0,
            storm_trips: 0,
            masked: false,
            backoff_sec: 0,
            last_cdm4_drops: 0,
        };
        let mut valid = false;
        for kv in parts {
            let Some((k, v)) = kv.split_once('=') else {
                continue;
            };
            match k {
                "irq" => {
                    if let Ok(n) = v.parse::<i32>() {
                        entry.irq = n;
                        valid = true;
                    }
                }
                "enabled" => entry.enabled = v == "1",
                "total_count" => entry.total_count = v.parse::<i64>().unwrap_or(0),
                "storm_trips" => entry.storm_trips = v.parse::<u64>().unwrap_or(0),
                "masked" => entry.masked = v == "1",
                "backoff_sec" => entry.backoff_sec = v.parse::<u64>().unwrap_or(0),
                "last_cdm4_drops" => entry.last_cdm4_drops = v.parse::<u32>().unwrap_or(0),
                _ => {}
            }
        }
        if valid {
            out.push(entry);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedIrq {
    pub irq: u32,
    pub name: String,
    pub suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrqPinAction {
    pub irq: u32,
    pub cpu: u32,
    pub mask_hex: String,
}

/// PCIe MSI topology collected from sysfs/procfs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsiTopology {
    /// MSI IRQ number -> PCI device name (e.g. `0000:01:00.0`).
    pub devices_by_msi_irq: BTreeMap<u32, String>,
    /// PCI device names whose MSI IRQ affinity write is rejected.
    pub unmovable_devs: BTreeSet<String>,
    /// PCI device name -> parent PCIe host IRQ number.
    pub parent_irq_by_dev: BTreeMap<String, u32>,
}

const MAX_ONLINE_CPU_ID: u32 = 63;

/// Parse Linux cpulist strings (e.g. `"0-3"`, `"0,2-3"`) into deduplicated CPU IDs preserving
/// first-seen order. Fail-closed contract: supports CPU IDs `0..=63` via a stack `u64` bitmask;
/// any single ID `> 63` or range with `s > e` or `e > 63` (e.g. `"0-64"`, `"0-1000000000"`) is
/// rejected in whole rather than clamped. Platforms with `> 64` CPUs must widen the bitmask.
pub fn parse_online_cpus(spec: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let mut seen_mask: u64 = 0;
    for tok in spec.trim().split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        if let Some((a, b)) = t.split_once('-') {
            if let (Ok(s), Ok(e)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) {
                if s <= e && e <= MAX_ONLINE_CPU_ID {
                    for c in s..=e {
                        let bit = 1u64 << c;
                        if (seen_mask & bit) == 0 {
                            seen_mask |= bit;
                            out.push(c);
                        }
                    }
                }
            }
        } else if let Ok(c) = t.parse::<u32>() {
            if c <= MAX_ONLINE_CPU_ID {
                let bit = 1u64 << c;
                if (seen_mask & bit) == 0 {
                    seen_mask |= bit;
                    out.push(c);
                }
            }
        }
    }
    out
}

#[allow(dead_code)]
pub fn qdma_bank0(suffix: &str) -> Option<u32> {
    let clean = suffix.trim_start_matches('.');
    let idx: u32 = clean.parse().ok()?;
    if idx % 4 == 0 {
        Some(idx / 4)
    } else {
        None
    }
}

fn qdma_target_prefs(suffix: &str, profile: IrqProfile) -> Option<&'static [u32]> {
    match suffix.trim_start_matches('.') {
        "0" | "2" | "6" => Some(&[0, 1, 3, 2]),
        "4" | "5" => Some(&[1, 0, 3, 2]),
        "1" | "3" | "7" => match profile {
            IrqProfile::Mainline => Some(&[3, 1, 0, 2]),
            IrqProfile::VpnEdge => Some(&[1, 0, 3, 2]),
        },
        _ => None,
    }
}

/// Token boundary check matching `etc/init.d/qdma-irq-affinity::boundary_ok()`.
/// `line` is expected to be ASCII-lowercased.
fn boundary_ok(line: &str, pos: usize, len: usize) -> bool {
    let bytes = line.as_bytes();
    if pos > 0 {
        let before = bytes[pos - 1];
        if before.is_ascii_lowercase()
            || before.is_ascii_digit()
            || before == b'_'
            || before == b'-'
        {
            return false;
        }
    }
    let end = pos + len;
    if end < bytes.len() {
        let after = bytes[end];
        let allowed = after.is_ascii_digit()
            || matches!(
                after,
                b'.' | b'\t' | b' ' | b',' | b';' | b':' | b')' | b'/'
            );
        if !allowed {
            return false;
        }
        // Prevent digit-terminated names like `ttyS0` or `mt7530` from matching
        // `ttyS00` or `mt75301` (indexed IRQs use `.`, e.g. `airoha_eth.0`).
        if after.is_ascii_digit() && bytes[end - 1].is_ascii_digit() {
            return false;
        }
    }
    true
}

pub fn parse_matching_irqs(interrupts_text: &str) -> Vec<MatchedIrq> {
    let mut candidates = vec![QDMA_IRQ_NAME];
    candidates.extend_from_slice(OTHER_IRQ_NAMES);
    let mut out = Vec::new();

    for line in interrupts_text.lines() {
        let trimmed = line.trim_start();
        let Some((irq_part, _)) = trimmed.split_once(':') else {
            continue;
        };
        let Ok(irq) = irq_part.trim().parse::<u32>() else {
            continue;
        };
        let lower = line.to_ascii_lowercase();
        let mut best_name = "";
        let mut best_pos = 0usize;
        for &cand in &candidates {
            let needle = cand.to_ascii_lowercase();
            let clen = needle.len();
            let mut start = 0usize;
            while start <= lower.len() {
                let Some(off) = lower[start..].find(&needle) else {
                    break;
                };
                let pos = start + off;
                if boundary_ok(&lower, pos, clen) {
                    if clen > best_name.len() {
                        best_name = cand;
                        best_pos = pos;
                    }
                    break;
                }
                start = pos + 1;
            }
        }
        if best_name.is_empty() {
            continue;
        }
        let rest = &lower[best_pos + best_name.len()..];
        let suffix: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        out.push(MatchedIrq {
            irq,
            name: best_name.to_string(),
            suffix,
        });
    }
    out
}

/// Enumerate `/sys/bus/pci/devices/*/msi_irqs/*` into `irq -> device name`.
pub fn msi_functions(sysroot: &str) -> BTreeMap<u32, String> {
    let base = sysroot_path(sysroot, "/sys/bus/pci/devices");
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(&base) else {
        return map;
    };
    let mut devices: Vec<_> = entries.flatten().collect();
    devices.sort_by_key(|e| e.file_name());
    for entry in devices {
        let dev = entry.file_name().to_string_lossy().into_owned();
        let msi_dir = entry.path().join("msi_irqs");
        let Ok(irqs) = fs::read_dir(&msi_dir) else {
            continue;
        };
        let mut irq_numbers: Vec<u32> = irqs
            .flatten()
            .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
            .collect();
        irq_numbers.sort_unstable();
        for irq in irq_numbers {
            map.entry(irq).or_insert_with(|| dev.clone());
        }
    }
    map
}

/// Read-only classification of PCIe MSI functions whose affinity must be
/// redirected to the parent PCIe host IRQ (kernel patch 992-35 keeps the MSI
/// domain NO_AFFINITY and exposes the parent host SPI for pinning).
///
/// This only inspects sysfs/procfs and never writes `smp_affinity`, so it is
/// safe for `--dry-run` and does not require root-only chmod tricks in tests.
pub fn unmovable_msi_functions(sysroot: &str) -> Vec<String> {
    let msi = msi_functions(sysroot);
    let mut first_irq_by_dev: BTreeMap<String, u32> = BTreeMap::new();
    for (irq, dev) in &msi {
        first_irq_by_dev.entry(dev.clone()).or_insert(*irq);
    }
    let mut unmovable = Vec::new();
    for (dev, irq) in first_irq_by_dev {
        let aff = sysroot_path(sysroot, &format!("/proc/irq/{irq}/smp_affinity"));
        if !aff.exists() {
            continue;
        }
        if parent_pcie_irq(sysroot, &dev).is_some() {
            unmovable.push(dev);
        }
    }
    unmovable
}

/// Extract the PCIe host bridge name from a resolved sysfs PCI device path,
/// e.g. `.../1fc00000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0`.
pub fn parent_pcie_bridge_name(real_path: &str) -> Option<String> {
    let comps: Vec<&str> = Path::new(real_path)
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    for (idx, comp) in comps.iter().enumerate() {
        if comp.starts_with("pci") && comp.contains(':') && idx > 0 {
            return Some(comps[idx - 1].to_string());
        }
    }
    None
}

/// Parse the parent PCIe host IRQ from `/proc/interrupts` text.
pub fn parse_parent_pcie_irq(interrupts_text: &str, bridge: &str) -> Option<u32> {
    for line in interrupts_text.lines() {
        let trimmed = line.trim_start();
        let Some((irq_part, _)) = trimmed.split_once(':') else {
            continue;
        };
        let Ok(irq) = irq_part.trim().parse::<u32>() else {
            continue;
        };
        let last = trimmed.split_whitespace().last().unwrap_or("");
        if last.eq_ignore_ascii_case(bridge) {
            return Some(irq);
        }
    }
    None
}

/// Resolve the parent PCIe host IRQ for a PCI device (name or sysfs path).
pub fn parent_pcie_irq(sysroot: &str, dev: &str) -> Option<u32> {
    let dev_path = if dev.contains('/') {
        Path::new(dev).to_path_buf()
    } else {
        sysroot_path(sysroot, &format!("/sys/bus/pci/devices/{dev}"))
    };
    let real = fs::canonicalize(&dev_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| dev_path.to_string_lossy().into_owned());
    let bridge = parent_pcie_bridge_name(&real)?;
    let interrupts = fs::read_to_string(sysroot_path(sysroot, "/proc/interrupts")).ok()?;
    parse_parent_pcie_irq(&interrupts, &bridge)
}

fn resolve_phys_cpu(cpus: &[u32], prefs: &[u32]) -> Option<u32> {
    prefs.iter().copied().find(|c| cpus.contains(c))
}

enum Decision {
    Pin { target_irq: u32, cpu: u32 },
    Skip,
    Fallback,
}

fn decision_for(
    cpus: &[u32],
    item: &MatchedIrq,
    topology: &MsiTopology,
    profile: IrqProfile,
) -> Decision {
    let pin_prefs = |prefs: &[u32]| -> Decision {
        match resolve_phys_cpu(cpus, prefs) {
            Some(cpu) => Decision::Pin {
                target_irq: item.irq,
                cpu,
            },
            None => Decision::Fallback,
        }
    };

    match item.name.as_str() {
        "airoha_eth.fe_err"
        | "airoha_eth.pdma"
        | "airoha-npu-mbox"
        | "airoha-npu-wdt"
        | "airoha_wdt"
        | "1fbf0100.watchdog"
        | "1efbd000.thermal-sensor"
        | "mt7530"
        | "pinctrl"
        | "1faa1000.rng"
        | "ttyS0" => pin_prefs(&[0, 1, 3, 2]),
        "airoha_eth" => match qdma_target_prefs(&item.suffix, profile) {
            Some(prefs) => pin_prefs(prefs),
            None => Decision::Fallback,
        },
        "mt76-npu" => match item.suffix.trim_start_matches('.') {
            "0" => pin_prefs(&[1, 0, 3, 2]),
            "1" => pin_prefs(&[3, 1, 0, 2]),
            _ => Decision::Fallback,
        },
        "airoha-soe" | "1fc40000.pcie" => pin_prefs(&[3, 1, 0, 2]),
        "1fc00000.pcie" => pin_prefs(&[2, 3, 1, 0]),
        "mt7996e" | "mt7996e-hif" => {
            let dev = topology.devices_by_msi_irq.get(&item.irq).cloned();
            let prefs: &[u32] = match dev.as_deref() {
                Some(d) if d.starts_with("0001:") => return Decision::Skip,
                Some(d) if d.starts_with("0002:") => &[3, 1, 0, 2],
                Some(d) if d.starts_with("0000:") => &[2, 3, 1, 0],
                _ if item.name == "mt7996e-hif" => &[3, 1, 0, 2],
                _ => &[2, 3, 1, 0],
            };
            let Some(cpu) = resolve_phys_cpu(cpus, prefs) else {
                return Decision::Fallback;
            };
            if let Some(d) = dev {
                if topology.unmovable_devs.contains(&d) {
                    let Some(parent) = topology.parent_irq_by_dev.get(&d).copied() else {
                        return Decision::Skip;
                    };
                    return Decision::Pin {
                        target_irq: parent,
                        cpu,
                    };
                }
            }
            Decision::Pin {
                target_irq: item.irq,
                cpu,
            }
        }
        _ => Decision::Fallback,
    }
}

pub fn plan_irq_affinity_for_profile(
    cpus: &[u32],
    irqs: &[MatchedIrq],
    topology: &MsiTopology,
    profile: IrqProfile,
) -> Vec<IrqPinAction> {
    if cpus.is_empty() {
        return Vec::new();
    }
    // Physical CPU2 is reserved exclusively for 1fc00000.pcie; keep fallback
    // off physical CPU2 whenever any other CPU is online (even when CPU2 is
    // offline, e.g. online="0,1,3", physical CPU3 remains in the pool).
    let non2: Vec<u32> = cpus.iter().copied().filter(|&cpu| cpu != 2).collect();
    let fallback: Vec<u32> = if non2.is_empty() {
        cpus.to_vec()
    } else {
        non2
    };
    let mut actions: Vec<IrqPinAction> = Vec::new();
    let mut extra = 0usize;

    for item in irqs {
        let decision = decision_for(cpus, item, topology, profile);
        let cpu = match decision {
            Decision::Pin { target_irq, cpu } => {
                if actions.iter().any(|a| a.irq == target_irq) {
                    continue;
                }
                actions.push(IrqPinAction {
                    irq: target_irq,
                    cpu,
                    mask_hex: format!("{:08x}", 1u64 << cpu),
                });
                continue;
            }
            Decision::Skip => continue,
            Decision::Fallback => {
                let cpu = fallback[extra % fallback.len()];
                extra += 1;
                cpu
            }
        };
        actions.push(IrqPinAction {
            irq: item.irq,
            cpu,
            mask_hex: format!("{:08x}", 1u64 << cpu),
        });
    }
    actions
}

#[cfg(test)]
pub fn plan_irq_affinity(
    cpus: &[u32],
    irqs: &[MatchedIrq],
    topology: &MsiTopology,
) -> Vec<IrqPinAction> {
    plan_irq_affinity_for_profile(cpus, irqs, topology, IrqProfile::Mainline)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut dry_run = false;
    let mut profile = std::env::var("XR_IRQ_PROFILE")
        .map(|s| IrqProfile::parse(&s))
        .unwrap_or_default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--profile" => {
                i += 1;
                let raw = args.get(i).ok_or("--profile requires mainline|vpn-edge")?;
                profile = IrqProfile::parse(raw);
            }
            "--dry-run" => dry_run = true,
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box irq [--sysroot DIR] [--profile mainline|vpn-edge] [--dry-run]"
                );
                return Ok(());
            }
            "start" => {}
            other => return Err(format!("unknown irq option: {other}")),
        }
        i += 1;
    }

    let online_str = fs::read_to_string(sysroot_path(&sysroot, "/sys/devices/system/cpu/online"))
        .map_err(|e| format!("read online CPUs: {e}"))?;
    let intr_str = fs::read_to_string(sysroot_path(&sysroot, "/proc/interrupts"))
        .map_err(|e| format!("read /proc/interrupts: {e}"))?;

    let mut topology = MsiTopology {
        devices_by_msi_irq: msi_functions(&sysroot),
        ..Default::default()
    };
    for dev in unmovable_msi_functions(&sysroot) {
        if let Some(parent) = parent_pcie_irq(&sysroot, &dev) {
            topology.parent_irq_by_dev.insert(dev.clone(), parent);
        }
        topology.unmovable_devs.insert(dev);
    }

    let cpus = parse_online_cpus(&online_str);
    let irqs = parse_matching_irqs(&intr_str);
    let actions = plan_irq_affinity_for_profile(&cpus, &irqs, &topology, profile);

    for act in &actions {
        let aff_path = sysroot_path(&sysroot, &format!("/proc/irq/{}/smp_affinity", act.irq));
        if dry_run {
            println!("dry-run: irq {} -> cpu{} (mask {})", act.irq, act.cpu, act.mask_hex);
        } else if aff_path.exists() {
            fs::write(&aff_path, format!("{}\n", act.mask_hex))
                .map_err(|e| format!("write {}: {e}", aff_path.display()))?;
            println!("irq {} pinned to cpu{}", act.irq, act.cpu);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn unique_test_dir(prefix: &str) -> TempDir {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn cpus_0_3() -> Vec<u32> {
        vec![0, 1, 2, 3]
    }

    fn plan_map(plan: &[IrqPinAction]) -> BTreeMap<u32, u32> {
        plan.iter().map(|a| (a.irq, a.cpu)).collect()
    }

    #[test]
    fn qdma_and_wifi_irq_planning_matches_unified_topology() {
        let cpus = parse_online_cpus("0-3");
        assert_eq!(cpus, cpus_0_3());
        let intr = "\
 15:   686  0  801631  0  GICv3  1fc00000.pcie
 16:     0  0       0  0  GICv3  1fc40000.pcie
 40:  7087  0       0  0  GICv3  airoha_eth.0
 41:     0  0       0  0  GICv3  airoha_eth.1
 42:     0  0       0  0  GICv3  airoha_eth.2
 43:     0  0       0  0  GICv3  airoha_eth.3
 44: 34219  0       0  0  GICv3  airoha_eth.4
 45:     0  0       0  0  GICv3  airoha_eth.5
 46:     0  0       0  0  GICv3  airoha_eth.6
 47:     0  0       0  0  GICv3  airoha_eth.7
 50:     0  0       0  0  GICv3  mt76-npu.0
 51:     0  0       0  0  GICv3  mt76-npu.1
 31:     0  0       0  0  GICv3  airoha-soe
 60:     0  0       0  0  GICv3  1fb70000.crypto
";
        let matched = parse_matching_irqs(intr);
        let plan = plan_irq_affinity(&cpus, &matched, &MsiTopology::default());
        let m = plan_map(&plan);
        assert_eq!(m.get(&40), Some(&0));
        assert_eq!(m.get(&41), Some(&3));
        assert_eq!(m.get(&42), Some(&0));
        assert_eq!(m.get(&43), Some(&3));
        assert_eq!(m.get(&44), Some(&1));
        assert_eq!(m.get(&45), Some(&1), "eth.5 must align with W1-T06 on CPU1");
        assert_eq!(m.get(&46), Some(&0));
        assert_eq!(m.get(&47), Some(&3));
        assert_eq!(m.get(&15), Some(&2));
        assert_eq!(m.get(&16), Some(&3));
        assert_eq!(m.get(&50), Some(&1));
        assert_eq!(m.get(&51), Some(&3));
        assert_eq!(m.get(&31), Some(&3));
        assert!(!m.contains_key(&60), "disabled 1fb70000.crypto must not be matched");
        for (irq, cpu) in m {
            if cpu == 2 {
                assert_eq!(irq, 15, "CPU2 must be exclusive to 1fc00000.pcie");
            }
        }
    }

    #[test]
    fn nine_npu_and_seven_low_speed_irqs_pin_to_cpu0() {
        let cpus = cpus_0_3();
        let intr = "\
 70:  0  0  0  0  GICv3  airoha-npu-mbox
 71:  0  0  0  0  GICv3  airoha-npu-wdt.0
 72:  0  0  0  0  GICv3  airoha-npu-wdt.1
 73:  0  0  0  0  GICv3  airoha-npu-wdt.2
 74:  0  0  0  0  GICv3  airoha-npu-wdt.3
 75:  0  0  0  0  GICv3  airoha-npu-wdt.4
 76:  0  0  0  0  GICv3  airoha-npu-wdt.5
 77:  0  0  0  0  GICv3  airoha-npu-wdt.6
 78:  0  0  0  0  GICv3  airoha-npu-wdt.7
 80:  0  0  0  0  GICv3  airoha_wdt
 81:  0  0  0  0  GICv3  1fbf0100.watchdog
 82:  0  0  0  0  GICv3  1efbd000.thermal-sensor
 83:  0  0  0  0  GICv3  mt7530
 84:  0  0  0  0  GICv3  pinctrl
 85:  0  0  0  0  GICv3  1faa1000.rng
 86:  0  0  0  0  GICv3  ttyS0
";
        let matched = parse_matching_irqs(intr);
        assert_eq!(matched.len(), 16, "expected 9 NPU + 7 low-speed IRQs");
        let plan = plan_irq_affinity(&cpus, &matched, &MsiTopology::default());
        let m = plan_map(&plan);
        for irq in [70, 71, 72, 73, 74, 75, 76, 77, 78, 80, 81, 82, 83, 84, 85, 86] {
            assert_eq!(m.get(&irq), Some(&0), "irq {irq} must pin to CPU0");
        }
    }

    #[test]
    fn cpu2_offline_uses_physical_cpuid_and_keeps_cpu3_in_fallback() {
        let cpus = parse_online_cpus("0,1,3");
        assert_eq!(cpus, vec![0, 1, 3]);
        let irqs = vec![
            MatchedIrq { irq: 15, name: "1fc00000.pcie".into(), suffix: String::new() },
            MatchedIrq { irq: 45, name: "airoha_eth".into(), suffix: ".5".into() },
            MatchedIrq { irq: 90, name: "unknown-a".into(), suffix: String::new() },
            MatchedIrq { irq: 91, name: "unknown-b".into(), suffix: String::new() },
            MatchedIrq { irq: 92, name: "unknown-c".into(), suffix: String::new() },
        ];
        let plan = plan_irq_affinity(&cpus, &irqs, &MsiTopology::default());
        let m = plan_map(&plan);
        // 1fc00000.pcie prefers [2, 3, 1, 0]; with CPU2 offline it lands on physical CPU3.
        assert_eq!(m.get(&15), Some(&3));
        assert_eq!(m.get(&45), Some(&1));
        // Fallback pool must be physical {0, 1, 3}, NOT excluding CPU3 (idx=2).
        assert_eq!(m.get(&90), Some(&0));
        assert_eq!(m.get(&91), Some(&1));
        assert_eq!(m.get(&92), Some(&3));
    }

    #[test]
    fn vpn_edge_profile_moves_eth_1_3_7_to_cpu1() {
        let cpus = cpus_0_3();
        let intr = "\
 41:  0  0  0  0  GICv3  airoha_eth.1
 43:  0  0  0  0  GICv3  airoha_eth.3
 47:  0  0  0  0  GICv3  airoha_eth.7
 31:  0  0  0  0  GICv3  airoha-soe
";
        let matched = parse_matching_irqs(intr);
        let vpn = plan_irq_affinity_for_profile(
            &cpus,
            &matched,
            &MsiTopology::default(),
            IrqProfile::VpnEdge,
        );
        let mv = plan_map(&vpn);
        assert_eq!(mv.get(&41), Some(&1));
        assert_eq!(mv.get(&43), Some(&1));
        assert_eq!(mv.get(&47), Some(&1));
        assert_eq!(mv.get(&31), Some(&3));

        // Unknown profile safely falls back to Mainline.
        assert_eq!(IrqProfile::parse("bogus"), IrqProfile::Mainline);
        assert_eq!(IrqProfile::parse("vpn-edge"), IrqProfile::VpnEdge);
        assert_eq!(IrqProfile::parse("VPN-EDGE"), IrqProfile::VpnEdge);
    }

    #[test]
    fn boundary_ok_rejects_embedded_substrings_and_accepts_real_tokens() {
        let intr = "\
 91:  0  0  0  0  GICv3  my-mt7530-foo
 92:  0  0  0  0  GICv3  ttyS00
 93:  0  0  0  0  GICv3  foo_airoha_eth.0
 94:  0  0  0  0  GICv3  mt7530-bad
 95:  0  0  0  0  GICv3  my-mt7530-foo mt7530
 96:  0  0  0  0  GICv3  ttyS0
";
        let matched = parse_matching_irqs(intr);
        let irqs: Vec<u32> = matched.iter().map(|i| i.irq).collect();
        assert_eq!(irqs, vec![95, 96]);
        assert_eq!(matched[0].name, "mt7530");
        assert_eq!(matched[1].name, "ttyS0");
    }

    #[test]
    fn super04_contract_defaults_and_gates_are_safe() {
        assert!(Super04ExpGates::PRODUCTION_DEFAULT.all_disabled());
        assert!(!Super04ExpGates::PRODUCTION_DEFAULT.phy_tdr_led);
        assert!(!Super04ExpGates::PRODUCTION_DEFAULT.tdma_bb);
        assert!(!Super04ExpGates::PRODUCTION_DEFAULT.ab_auto_migrate);
        assert_eq!(SUPER04_HARD_WDT_TIMEOUT_SECS, 28);
        assert_eq!(SUPER04_NAND_WRITE_BUDGET_BYTES_PER_DAY, 0);
        assert_eq!(FE_RADAR_BACKOFF_SECS, [30, 120, 300]);
        assert_eq!(OTHER_IRQ_NAMES.len(), 17);
    }

    #[test]
    fn mt7996e_msi_migrates_parent_pcie_irq_and_never_stays_on_cpu0() {
        let cpus = cpus_0_3();
        let intr = "\
 15:   686  0  801631  0  GICv3  1fc00000.pcie
 55:   672  0  799458  0  GICv3  mt7996e
";
        let mut topology = MsiTopology::default();
        topology
            .devices_by_msi_irq
            .insert(55, "0000:01:00.0".to_string());
        topology.unmovable_devs.insert("0000:01:00.0".to_string());
        topology.parent_irq_by_dev.insert("0000:01:00.0".to_string(), 15);
        let matched = parse_matching_irqs(intr);
        let plan = plan_irq_affinity(&cpus, &matched, &topology);
        let m = plan_map(&plan);
        assert_eq!(m.get(&15), Some(&2));
        assert!(!m.contains_key(&55), "unmovable MSI must not be pinned directly");
        assert_ne!(m.get(&15), Some(&0));
    }

    #[test]
    fn mt7996e_parent_is_pinned_even_without_parent_line_in_interrupts() {
        let cpus = cpus_0_3();
        let intr = " 55:   672  0  799458  0  GICv3  mt7996e\n";
        let mut topology = MsiTopology::default();
        topology
            .devices_by_msi_irq
            .insert(55, "0000:01:00.0".to_string());
        topology.unmovable_devs.insert("0000:01:00.0".to_string());
        topology.parent_irq_by_dev.insert("0000:01:00.0".to_string(), 15);
        let matched = parse_matching_irqs(intr);
        let plan = plan_irq_affinity(&cpus, &matched, &topology);
        assert_eq!(plan_map(&plan).get(&15), Some(&2));
    }

    #[test]
    fn bridge_name_and_parent_irq_parsing() {
        let path = "/sys/devices/platform/soc/1fc00000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0";
        assert_eq!(parent_pcie_bridge_name(path).as_deref(), Some("1fc00000.pcie"));
        let intr = "\
 15:   686  0  801631  0  GICv3  1fc00000.pcie
 55:   672  0  799458  0  GICv3  mt7996e
";
        assert_eq!(parse_parent_pcie_irq(intr, "1fc00000.pcie"), Some(15));
        assert_eq!(parse_parent_pcie_irq(intr, "1fc40000.pcie"), None);
    }

    #[test]
    fn parent_pcie_irq_resolves_from_sysroot_fixture() {
        let tmp = unique_test_dir("xr-irq-test");
        let real_dev = tmp.path().join("sys/devices/platform/soc/1fc00000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0");
        fs::create_dir_all(&real_dev).unwrap();
        let dev_link = tmp.path().join("sys/bus/pci/devices/0000:01:00.0");
        fs::create_dir_all(dev_link.parent().unwrap()).unwrap();
        symlink(&real_dev, &dev_link).unwrap();
        fs::create_dir_all(tmp.path().join("proc")).unwrap();
        fs::write(
            tmp.path().join("proc/interrupts"),
            " 15:   686  0  801631  0  GICv3  1fc00000.pcie\n 55:   672  0  799458  0  GICv3  mt7996e\n",
        )
        .unwrap();
        let sr = tmp.path().to_str().unwrap();
        assert_eq!(parent_pcie_irq(sr, "0000:01:00.0"), Some(15));
    }

    #[test]
    fn msi_functions_enumerates_devices() {
        let tmp = unique_test_dir("xr-msi-test");
        fs::create_dir_all(tmp.path().join("sys/bus/pci/devices/0000:01:00.0/msi_irqs")).unwrap();
        fs::write(tmp.path().join("sys/bus/pci/devices/0000:01:00.0/msi_irqs/55"), "").unwrap();
        let map = msi_functions(tmp.path().to_str().unwrap());
        assert_eq!(map.get(&55).map(String::as_str), Some("0000:01:00.0"));
    }

    fn build_irq_fixture(tmp: &std::path::Path) {
        fs::create_dir_all(tmp.join("sys/devices/system/cpu")).unwrap();
        fs::write(tmp.join("sys/devices/system/cpu/online"), "0-3\n").unwrap();
        let real_dev = tmp.join(
            "sys/devices/platform/soc/1fc00000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0",
        );
        fs::create_dir_all(&real_dev).unwrap();
        let dev_link = tmp.join("sys/bus/pci/devices/0000:01:00.0");
        fs::create_dir_all(dev_link.parent().unwrap()).unwrap();
        symlink(&real_dev, &dev_link).unwrap();
        fs::create_dir_all(real_dev.join("msi_irqs")).unwrap();
        fs::write(real_dev.join("msi_irqs/55"), "").unwrap();
        fs::create_dir_all(tmp.join("proc/irq/15")).unwrap();
        fs::write(tmp.join("proc/irq/15/smp_affinity"), "0000000f\n").unwrap();
        fs::create_dir_all(tmp.join("proc/irq/55")).unwrap();
        fs::write(tmp.join("proc/irq/55/smp_affinity"), "0000000f\n").unwrap();
        fs::write(
            tmp.join("proc/interrupts"),
            " 15:   686  0  801631  0  GICv3  1fc00000.pcie\n 55:   672  0  799458  0  GICv3  mt7996e\n",
        )
        .unwrap();
    }

    #[test]
    fn unmovable_msi_detection_is_read_only() {
        let tmp = unique_test_dir("xr-irq-ro");
        build_irq_fixture(tmp.path());
        let sr = tmp.path().to_str().unwrap();
        let before = fs::read_to_string(tmp.path().join("proc/irq/55/smp_affinity")).unwrap();
        let devs = unmovable_msi_functions(sr);
        assert_eq!(devs, vec!["0000:01:00.0".to_string()]);
        let after = fs::read_to_string(tmp.path().join("proc/irq/55/smp_affinity")).unwrap();
        assert_eq!(before, after, "read-only detection must not rewrite smp_affinity");
    }

    #[test]
    fn dry_run_does_not_modify_affinity_files() {
        let tmp = unique_test_dir("xr-irq-dry");
        build_irq_fixture(tmp.path());
        let before15 = fs::read_to_string(tmp.path().join("proc/irq/15/smp_affinity")).unwrap();
        let before55 = fs::read_to_string(tmp.path().join("proc/irq/55/smp_affinity")).unwrap();
        run(&[
            "--sysroot".into(),
            tmp.path().to_str().unwrap().into(),
            "--dry-run".into(),
        ])
        .unwrap();
        assert_eq!(fs::read_to_string(tmp.path().join("proc/irq/15/smp_affinity")).unwrap(), before15);
        assert_eq!(fs::read_to_string(tmp.path().join("proc/irq/55/smp_affinity")).unwrap(), before55);
    }

    #[test]
    fn fe_err_and_pdma_irqs_pin_to_cpu0_without_touching_cpu2() {
        let cpus = cpus_0_3();
        let intr = "\
 15:   686  0  801631  0  GICv3  1fc00000.pcie
 40:  7087  0       0  0  GICv3  airoha_eth.0
 49:     1  0       0  0  GICv3  airoha_eth.fe_err
 64:     2  0       0  0  GICv3  airoha_eth.pdma
";
        let matched = parse_matching_irqs(intr);
        let plan = plan_irq_affinity(&cpus, &matched, &MsiTopology::default());
        let m = plan_map(&plan);
        assert_eq!(m.get(&49), Some(&0));
        assert_eq!(m.get(&64), Some(&0));
        assert_eq!(m.get(&40), Some(&0));
        assert_eq!(m.get(&15), Some(&2));
    }

    #[test]
    fn fe_radar_backoff_progresses_caps_and_resets_after_quiet() {
        let mut b = FeRadarBackoff::new();
        assert_eq!(b.record_trip(10), Some(30));
        assert_eq!(b.record_trip(20), None, "suppressed inside 30s window");
        b.record_rearm(40);
        assert_eq!(b.record_trip(41), Some(120), "post-rearm trip escalates");
        assert_eq!(b.record_trip(100), None, "suppressed inside 120s window");
        b.record_rearm(161);
        assert_eq!(b.record_trip(162), Some(300));
        b.record_rearm(462);
        assert_eq!(b.record_trip(463), Some(300), "capped at 300s");
        assert_eq!(b.trip_count(), 4);

        // Quiet past one full backoff window *after rearm* resets to 30s.
        b.record_rearm(763);
        assert!(!b.check_quiet_reset(1063), "exact boundary must not reset");
        assert!(b.check_quiet_reset(1064));
        assert_eq!(b.current_backoff_sec(), 30);
        assert_eq!(b.record_trip(1064), Some(30));
    }

    #[test]
    fn fe_radar_backoff_rearm_immediate_trip_does_not_reset() {
        let mut b = FeRadarBackoff::new();
        assert_eq!(b.record_trip(100), Some(30));
        b.record_rearm(130);
        assert_eq!(b.record_trip(131), Some(120), "must escalate, not reset");
        assert!(!b.check_quiet_reset(131));
        b.record_rearm(251);
        assert!(!b.check_quiet_reset(251 + 120), "boundary is not quiet");
        assert!(b.check_quiet_reset(251 + 120 + 1));
        assert_eq!(b.current_backoff_sec(), 30);
    }

    #[test]
    fn parse_fe_err_radar_reads_debugfs_snapshot() {
        let text = "\
airoha_eth.fe_err irq=49 enabled=1 total_count=5 storm_trips=1 masked=1 backoff_sec=30 last_cdm4_drops=7
airoha_eth.pdma irq=64 enabled=1 total_count=0 storm_trips=0 masked=0 backoff_sec=0 last_cdm4_drops=0
malformed line ignored
";
        let rows = parse_fe_err_radar(text);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "airoha_eth.fe_err");
        assert_eq!(rows[0].irq, 49);
        assert!(rows[0].enabled && rows[0].masked);
        assert_eq!(rows[0].total_count, 5);
        assert_eq!(rows[0].storm_trips, 1);
        assert_eq!(rows[0].backoff_sec, 30);
        assert_eq!(rows[0].last_cdm4_drops, 7);
        assert_eq!(rows[1].name, "airoha_eth.pdma");
        assert_eq!(rows[1].irq, 64);
        assert!(!rows[1].masked);
        assert_eq!(rows[1].backoff_sec, 0);
    }

    #[test]
    fn parse_online_cpus_bounds_and_deduplicates() {
        assert_eq!(parse_online_cpus("0-1000000000"), Vec::<u32>::new());
        assert_eq!(parse_online_cpus("64,0-64"), Vec::<u32>::new());
        assert_eq!(parse_online_cpus("3-1"), Vec::<u32>::new());
        assert_eq!(parse_online_cpus("0,2,0-3,2"), vec![0, 2, 1, 3]);
        assert_eq!(parse_online_cpus("63,64,0-1,63"), vec![63, 0, 1]);
    }
}
