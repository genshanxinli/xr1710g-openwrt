//! `xr-box pcs` — pure-Rust AN7581 PCS carrier recovery + SNFI 66.67 MHz MTD &
//! RTL8261BE dual 10G PHY read-only hardware health radar.
//!
//! - `start` (default): bounces `lan2` (bounded `max_attempts=2` after boot delay)
//!   if AN7581 PCS RX calibration fails (`FreqDet module after 50 calibration try`)
//!   and carrier is down.
//! - `health` / `mtd-radar` / `phy-radar`: on-demand, zero-background-thread,
//!   read-only control-plane telemetry (`NAND 0 B/day`, 100% Fail-Open on missing
//!   sysfs nodes, fail-closed on symlink/non-regular file violations or active
//!   hardware/policy alerts).

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use crate::common::{read_board_name, sysroot_path};

pub const DEFAULT_PCS_DEV: &str = "lan2";
pub const DEFAULT_PCS_LOG_PATTERN: &str = "FreqDet module after 50 calibration try";

/// Production SNFI SPI-NAND safe clock locked by 996-12 / S4-05 (66.67 MHz).
pub const SNFI_PRODUCTION_SAFE_CLK_HZ: u32 = 66_666_667;
/// Empirical status of 100 MHz 8-phase SIDLY sweep (prohibited in production).
pub const SNFI_100M_STATUS: &str =
    "RO-66M-BASELINE-VERIFIED; 100M-SIDLY-SWEEP-NEED-DEDICATED-KMOD";
/// MTD partitions mandated read-only in `an7581-gemtek-common.dtsi` (`mtd0/1/3`).
pub const SNFI_MTD_RO_PARTITIONS: [&str; 3] = ["vendor", "chainloader", "reserved_bmt"];
/// Empirical S4-05 BCH 1-bit/MiB correctable baseline on `mtd0` at 66.67 MHz.
pub const SNFI_MTD0_S405_BASELINE_CORR_PER_MIB: u32 = 1;
/// Default warning threshold for cumulative corrected ECC bits.
pub const MTD_CORRECTED_WARN_THRESHOLD: u64 = 64;
/// Default warning threshold for MTD bad block count.
pub const MTD_BAD_BLOCKS_WARN_THRESHOLD: u64 = 8;
/// Linux `MTD_WRITEABLE` flag bit (`include/uapi/mtd/mtd-abi.h`).
pub const MTD_FLAG_WRITEABLE: u64 = 0x400;

/// RTL8261BE dual 10G PHY board wiring (`an7581-gemtek_xr1710g-ubi.dts`).
pub const PHY5_LAN2_DEV: &str = "lan2";
pub const PHY5_LAN2_GPIO: u32 = 22;
pub const PHY8_WAN_DEV: &str = "wan";
pub const PHY8_WAN_GPIO: u32 = 23;
/// S4-05 silicon finding: RTL8261BE has no EEE support; never enable 10G EEE.
pub const RTL8261BE_EEE_SUPPORTED: bool = false;
/// PHY thermal warning threshold (95.0 C in millidegrees Celsius).
pub const PHY_THERMAL_WARN_MC: i32 = 95_000;
/// PHY thermal hot-trip threshold from DTS (110.0 C in millidegrees Celsius).
pub const PHY_THERMAL_HOT_MC: i32 = 110_000;
/// Default INTB IRQ storm detection threshold.
pub const PHY_IRQ_STORM_THRESHOLD: u64 = 100_000;

/// Strict upper bound (64 KiB) for any read-only sysfs/procfs/config read.
pub const MAX_READ_BYTES: usize = 65_536;

#[derive(Debug, Clone)]
pub struct PcsConfig {
    pub sysroot: String,
    pub dev: String,
    pub log_pattern: String,
    pub delay_secs: u64,
    pub down_secs: u64,
    pub up_secs: u64,
    pub max_attempts: u32,
    pub dry_run: bool,
    pub dmesg_override: Option<String>,
}

impl Default for PcsConfig {
    fn default() -> Self {
        Self {
            sysroot: std::env::var("NPU_SYSROOT").unwrap_or_default(),
            dev: DEFAULT_PCS_DEV.to_string(),
            log_pattern: DEFAULT_PCS_LOG_PATTERN.to_string(),
            delay_secs: 180,
            down_secs: 3,
            up_secs: 12,
            max_attempts: 2,
            dry_run: false,
            dmesg_override: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PcsResult {
    WrongBoard,
    DevMissing,
    NoCalibFailure,
    CarrierAlreadyUp,
    Recovered { attempts: u32 },
    StillDown { attempts: u32 },
}

fn has_carrier(sysroot: &str, dev: &str) -> bool {
    let p = sysroot_path(sysroot, &format!("/sys/class/net/{dev}/carrier"));
    match fs::read_to_string(p) {
        Ok(s) => s.trim() == "1",
        Err(_) => true, // match shell script: unreadable carrier treated as present/skip
    }
}

fn saw_calib_failure(cfg: &PcsConfig) -> bool {
    if let Some(ref txt) = cfg.dmesg_override {
        return txt.contains(&cfg.log_pattern);
    }
    Command::new("dmesg")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&cfg.log_pattern))
        .unwrap_or(false)
}

pub fn execute_pcs_recover(cfg: &PcsConfig) -> PcsResult {
    if read_board_name(&cfg.sysroot) != "gemtek,xr1710g-ubi" {
        return PcsResult::WrongBoard;
    }
    if !sysroot_path(&cfg.sysroot, &format!("/sys/class/net/{}", cfg.dev)).exists() {
        return PcsResult::DevMissing;
    }
    if cfg.delay_secs > 0 && !cfg.dry_run {
        thread::sleep(Duration::from_secs(cfg.delay_secs));
    }
    if !saw_calib_failure(cfg) {
        return PcsResult::NoCalibFailure;
    }
    if has_carrier(&cfg.sysroot, &cfg.dev) {
        return PcsResult::CarrierAlreadyUp;
    }

    let mut attempts = 0;
    while attempts < cfg.max_attempts {
        if !cfg.dry_run {
            let _ = Command::new("ip")
                .args(["link", "set", "dev", &cfg.dev, "down"])
                .status();
            if cfg.down_secs > 0 {
                thread::sleep(Duration::from_secs(cfg.down_secs));
            }
            let _ = Command::new("ip")
                .args(["link", "set", "dev", &cfg.dev, "up"])
                .status();
            if cfg.up_secs > 0 {
                thread::sleep(Duration::from_secs(cfg.up_secs));
            }
        }
        attempts += 1;
        if has_carrier(&cfg.sysroot, &cfg.dev) {
            return PcsResult::Recovered { attempts };
        }
    }
    PcsResult::StillDown { attempts }
}

// ---------------------------------------------------------------------------
// Read-only bounded file I/O (rejects symlinks & non-regular files)
// ---------------------------------------------------------------------------

/// Reads a regular UTF-8 file up to `max_bytes`, strictly rejecting symlinks
/// and non-regular files (FIFOs, device nodes, directories). Missing files
/// return `Ok(None)` (100% Fail-Open).
pub fn read_file_bounded_no_symlink(path: &Path, max_bytes: usize) -> Result<Option<String>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink: {}", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!("refusing non-regular file: {}", path.display()));
    }
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("open {}: {e}", path.display())),
    };
    let opened_meta = file
        .metadata()
        .map_err(|e| format!("fstat {}: {e}", path.display()))?;
    if !opened_meta.file_type().is_file() {
        return Err(format!("refusing non-regular file: {}", path.display()));
    }
    let mut buf = Vec::new();
    let limit = max_bytes.saturating_add(1) as u64;
    if let Err(e) = file.take(limit).read_to_end(&mut buf) {
        if e.kind() == ErrorKind::InvalidInput {
            // Linux sysfs attributes such as /sys/class/net/<dev>/speed return
            // EINVAL when link is down; treat as unavailable (Fail-Open).
            return Ok(None);
        }
        return Err(format!("read {}: {e}", path.display()));
    }
    if buf.len() > max_bytes {
        return Err(format!(
            "file {} exceeds {} byte limit",
            path.display(),
            max_bytes
        ));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| format!("non-UTF-8 content in {}", path.display()))
}

fn parse_u64_auto(raw: &str) -> Result<u64, String> {
    let t = raw.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|_| format!("invalid hex u64: {t}"))
    } else {
        t.parse::<u64>()
            .map_err(|_| format!("invalid decimal u64: {t}"))
    }
}

// ---------------------------------------------------------------------------
// Experimental sub-item double-lock parsers (IDEA-STOR-18 & IDEA-WIRE-17)
// ---------------------------------------------------------------------------

fn strip_uci_quotes(val: &str) -> &str {
    let t = val.trim();
    if t.len() >= 2
        && ((t.starts_with('\'') && t.ends_with('\''))
            || (t.starts_with('"') && t.ends_with('"')))
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn strip_uci_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Extracts `option <opt_name> <value>` inside `config <section_type>` from UCI text.
pub fn parse_uci_section_option(
    content: &str,
    section_type: &str,
    opt_name: &str,
) -> Option<String> {
    let mut current_section: Option<String> = None;
    let mut found: Option<String> = None;
    for raw_line in content.lines() {
        let line = strip_uci_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(kw) = parts.next() else {
            continue;
        };
        if kw == "config" {
            current_section = parts.next().map(|s| strip_uci_quotes(s).to_string());
        } else if kw == "option" && current_section.as_deref() == Some(section_type) {
            if let Some(key) = parts.next() {
                if strip_uci_quotes(key) == opt_name {
                    if let Some(val) = parts.next() {
                        found = Some(strip_uci_quotes(val).to_string());
                    }
                }
            }
        }
    }
    found
}

/// Extracts a kernel cmdline parameter value (`key=val` -> `Some(val)`, bare `key` -> `Some("1")`).
pub fn parse_cmdline_param(cmdline: &str, key: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for tok in cmdline.split_whitespace() {
        if tok == key {
            found = Some("1".to_string());
        } else if let Some(val) = tok.strip_prefix(key).and_then(|r| r.strip_prefix('=')) {
            found = Some(val.to_string());
        }
    }
    found
}

fn is_exp_gate_enabled(uci_val: Option<&str>, cmdline_val: Option<&str>) -> bool {
    let uci_on = uci_val.map(|v| v.trim() != "0").unwrap_or(false);
    let cmd_on = cmdline_val.map(|v| v.trim() != "0").unwrap_or(false);
    uci_on || cmd_on
}

// ---------------------------------------------------------------------------
// CANON-041: SNFI 66.67 MHz MTD read-only health radar
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MtdDeviceTelemetry {
    pub dev: String,
    pub index: u32,
    pub name: String,
    pub size: Option<u64>,
    pub erasesize: Option<u64>,
    pub bad_blocks: Option<u64>,
    pub corrected_bits: Option<u64>,
    pub ecc_failures: Option<u64>,
    pub flags: Option<u64>,
    pub read_only_expected: bool,
    pub status: String,
}

fn parse_mtd_index(dir_name: &str) -> Option<u32> {
    let suffix = dir_name.strip_prefix("mtd")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u32>().ok()
}

/// Evaluates MTD health across collected devices (pure function).
pub fn evaluate_mtd_health(
    mtds: &mut [MtdDeviceTelemetry],
    corr_warn_threshold: u64,
    bad_warn_threshold: u64,
    alerts: &mut Vec<String>,
) -> String {
    if mtds.is_empty() {
        return "unavailable".to_string();
    }

    let mut any_crit = false;
    let mut any_warn = false;
    let mut any_ok = false;

    for m in mtds.iter_mut() {
        if m.bad_blocks.is_none() && m.corrected_bits.is_none() && m.ecc_failures.is_none() {
            m.status = "unavailable".to_string();
            continue;
        }

        let mut st = "ok";
        if let Some(ef) = m.ecc_failures {
            if ef > 0 {
                st = "crit";
                alerts.push(format!(
                    "{}({}): uncorrectable ecc_failures={ef}",
                    m.dev, m.name
                ));
            }
        }
        if m.read_only_expected {
            if let Some(flags) = m.flags {
                if (flags & MTD_FLAG_WRITEABLE) != 0 {
                    st = "crit";
                    alerts.push(format!(
                        "{}({}): read-only partition exposes MTD_WRITEABLE (0x{flags:x})",
                        m.dev, m.name
                    ));
                }
            }
        }
        if let Some(bb) = m.bad_blocks {
            if bb > bad_warn_threshold {
                if st != "crit" {
                    st = "warn";
                }
                alerts.push(format!(
                    "{}({}): bad_blocks={bb} > threshold {bad_warn_threshold}",
                    m.dev, m.name
                ));
            }
        }
        if let Some(cb) = m.corrected_bits {
            if cb > corr_warn_threshold {
                if st != "crit" {
                    st = "warn";
                }
                alerts.push(format!(
                    "{}({}): corrected_bits={cb} > threshold {corr_warn_threshold}",
                    m.dev, m.name
                ));
            }
        }

        m.status = st.to_string();
        match st {
            "crit" => any_crit = true,
            "warn" => any_warn = true,
            "ok" => any_ok = true,
            _ => {}
        }
    }

    if any_crit {
        "crit".to_string()
    } else if any_warn {
        "warn".to_string()
    } else if any_ok {
        "ok".to_string()
    } else {
        "unavailable".to_string()
    }
}

fn read_mtd_u64_attr(
    dir: &Path,
    attr: &str,
    dev: &str,
    name: &str,
    alerts: &mut Vec<String>,
) -> Result<Option<u64>, String> {
    let path = dir.join(attr);
    let Some(raw) = read_file_bounded_no_symlink(&path, MAX_READ_BYTES)? else {
        return Ok(None);
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    match parse_u64_auto(&raw) {
        Ok(v) => Ok(Some(v)),
        Err(_) => {
            alerts.push(format!("{dev}({name}): invalid numeric value in {attr}"));
            Ok(None)
        }
    }
}

fn collect_mtd_devices(
    sysroot: &str,
    alerts: &mut Vec<String>,
) -> Result<Vec<MtdDeviceTelemetry>, String> {
    let mtd_root = sysroot_path(sysroot, "/sys/class/mtd");
    let entries = match fs::read_dir(&mtd_root) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("read_dir {}: {e}", mtd_root.display())),
    };

    let mut mtds = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("read_dir entry {}: {e}", mtd_root.display()))?;
        let fname = entry.file_name();
        let Some(dev) = fname.to_str() else {
            continue;
        };
        let Some(index) = parse_mtd_index(dev) else {
            continue;
        };
        let dev_dir = entry.path();
        // On Linux, /sys/class/mtd/mtdN is a sysfs class directory symlink;
        // verify the target is a directory while enforcing no-symlink on every
        // attribute file beneath it.
        if !dev_dir.is_dir() {
            continue;
        }
        let name = read_file_bounded_no_symlink(&dev_dir.join("name"), MAX_READ_BYTES)?
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let size = read_mtd_u64_attr(&dev_dir, "size", dev, &name, alerts)?;
        let erasesize = read_mtd_u64_attr(&dev_dir, "erasesize", dev, &name, alerts)?;
        let bad_blocks = read_mtd_u64_attr(&dev_dir, "bad_blocks", dev, &name, alerts)?;
        let corrected_bits = read_mtd_u64_attr(&dev_dir, "corrected_bits", dev, &name, alerts)?;
        let ecc_failures = read_mtd_u64_attr(&dev_dir, "ecc_failures", dev, &name, alerts)?;
        let flags = read_mtd_u64_attr(&dev_dir, "flags", dev, &name, alerts)?;
        let read_only_expected = SNFI_MTD_RO_PARTITIONS.contains(&name.as_str());

        mtds.push(MtdDeviceTelemetry {
            dev: dev.to_string(),
            index,
            name,
            size,
            erasesize,
            bad_blocks,
            corrected_bits,
            ecc_failures,
            flags,
            read_only_expected,
            status: "unavailable".to_string(),
        });
    }

    mtds.sort_by_key(|m| m.index);
    Ok(mtds)
}

// ---------------------------------------------------------------------------
// CANON-006: RTL8261BE dual 10G PHY (GPIO 22-23 INTB) health telemetry
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhyTelemetry {
    pub dev: String,
    pub phy_name: String,
    pub gpio_intb: u32,
    pub eee_supported: bool,
    pub carrier: Option<u8>,
    pub operstate: Option<String>,
    pub speed_mbps: Option<i32>,
    pub duplex: Option<String>,
    pub irq_count: Option<u64>,
    pub temp_mc: Option<i32>,
    pub status: String,
}

fn desc_matches_phy(desc: &str, phy_tok: &str, mdio_tok: &str, gpio_num: &str) -> bool {
    let mut has_pinctrl = false;
    let mut has_gpio_num = false;
    let gpio_dash = format!("gpio-{gpio_num}");
    let gpio_plain = format!("gpio{gpio_num}");

    for raw in desc.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let tok = raw.trim();
        if tok.is_empty() {
            continue;
        }
        if tok.eq_ignore_ascii_case(phy_tok)
            || tok.eq_ignore_ascii_case(mdio_tok)
            || tok.eq_ignore_ascii_case(&gpio_dash)
            || tok.eq_ignore_ascii_case(&gpio_plain)
        {
            return true;
        }
        if tok.contains("pinctrl") {
            has_pinctrl = true;
        }
        if tok == gpio_num {
            has_gpio_num = true;
        }
    }
    has_pinctrl && has_gpio_num
}

/// Parses `/proc/interrupts` and returns `(phy5_lan2_irq_sum, phy8_wan_irq_sum)`.
pub fn parse_phy_gpio_irqs(interrupts_text: &str) -> (Option<u64>, Option<u64>) {
    let mut num_cpus: Option<usize> = None;
    let mut phy5_sum: Option<u64> = None;
    let mut phy8_sum: Option<u64> = None;

    for line in interrupts_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if num_cpus.is_none() && trimmed.starts_with("CPU") {
            let count = trimmed
                .split_whitespace()
                .filter(|t| t.starts_with("CPU"))
                .count();
            if count > 0 {
                num_cpus = Some(count);
            }
            continue;
        }
        let Some((_irq_id, rest)) = trimmed.split_once(':') else {
            continue;
        };
        let tokens: Vec<&str> = rest.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }

        let mut cpu_sum: u64 = 0;
        let mut consumed = 0usize;
        let max_cols = num_cpus.unwrap_or(tokens.len());
        for tok in tokens.iter().take(max_cols) {
            if let Ok(v) = tok.parse::<u64>() {
                cpu_sum = cpu_sum.saturating_add(v);
                consumed += 1;
            } else {
                break;
            }
        }
        if consumed == 0 || consumed >= tokens.len() {
            continue;
        }
        let desc = tokens[consumed..].join(" ");
        if desc_matches_phy(&desc, "phy5", "mt7530-0:05", "22") {
            phy5_sum = Some(phy5_sum.unwrap_or(0).saturating_add(cpu_sum));
        }
        if desc_matches_phy(&desc, "phy8", "mt7530-0:08", "23") {
            phy8_sum = Some(phy8_sum.unwrap_or(0).saturating_add(cpu_sum));
        }
    }

    (phy5_sum, phy8_sum)
}

/// Evaluates RTL8261BE dual-PHY health across thermal, INTB IRQ storm, and link state.
pub fn evaluate_phy_health(
    phys: &mut [PhyTelemetry],
    irq_storm_threshold: u64,
    alerts: &mut Vec<String>,
) -> String {
    if phys.is_empty() {
        return "unavailable".to_string();
    }

    let mut any_crit = false;
    let mut any_warn = false;
    let mut any_ok = false;

    for p in phys.iter_mut() {
        if p.carrier.is_none()
            && p.operstate.is_none()
            && p.irq_count.is_none()
            && p.temp_mc.is_none()
        {
            p.status = "unavailable".to_string();
            continue;
        }

        let mut st = "ok";
        if let Some(t) = p.temp_mc {
            if t >= PHY_THERMAL_HOT_MC {
                st = "crit";
                alerts.push(format!(
                    "{}({}): thermal crit {} mC >= {} mC",
                    p.dev, p.phy_name, t, PHY_THERMAL_HOT_MC
                ));
            } else if t >= PHY_THERMAL_WARN_MC {
                if st != "crit" {
                    st = "warn";
                }
                alerts.push(format!(
                    "{}({}): thermal warn {} mC >= {} mC",
                    p.dev, p.phy_name, t, PHY_THERMAL_WARN_MC
                ));
            }
        }
        if let Some(cnt) = p.irq_count {
            if cnt > irq_storm_threshold {
                st = "crit";
                alerts.push(format!(
                    "{}({} gpio-{}): RTL8261BE INTB IRQ storm count={cnt} > {irq_storm_threshold}",
                    p.dev, p.phy_name, p.gpio_intb
                ));
            }
        }
        if p.carrier == Some(1) && p.duplex.as_deref() == Some("half") {
            if st != "crit" {
                st = "warn";
            }
            alerts.push(format!(
                "{}({}): unexpected half-duplex on 10G PHY",
                p.dev, p.phy_name
            ));
        }

        p.status = st.to_string();
        match st {
            "crit" => any_crit = true,
            "warn" => any_warn = true,
            "ok" => any_ok = true,
            _ => {}
        }
    }

    if any_crit {
        "crit".to_string()
    } else if any_warn {
        "warn".to_string()
    } else if any_ok {
        "ok".to_string()
    } else {
        "unavailable".to_string()
    }
}

fn collect_phy_temps(sysroot: &str) -> Result<(Option<i32>, Option<i32>), String> {
    let thermal_root = sysroot_path(sysroot, "/sys/class/thermal");
    let entries = match fs::read_dir(&thermal_root) {
        Ok(rd) => rd,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((None, None)),
        Err(e) => return Err(format!("read_dir {}: {e}", thermal_root.display())),
    };

    let mut zone_paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("read_dir entry {}: {e}", thermal_root.display()))?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            continue;
        };
        if name.starts_with("thermal_zone") && entry.path().is_dir() {
            zone_paths.push(entry.path());
        }
    }
    zone_paths.sort();

    let mut lan2_temp = None;
    let mut wan_temp = None;
    for zone in zone_paths {
        let Some(ztype) = read_file_bounded_no_symlink(&zone.join("type"), MAX_READ_BYTES)? else {
            continue;
        };
        let ztype = ztype.trim();
        if ztype == "lan2-phy-thermal" || ztype == "wan-phy-thermal" {
            if let Some(raw_t) = read_file_bounded_no_symlink(&zone.join("temp"), MAX_READ_BYTES)? {
                if let Ok(val) = raw_t.trim().parse::<i32>() {
                    if ztype == "lan2-phy-thermal" {
                        lan2_temp = Some(val);
                    } else {
                        wan_temp = Some(val);
                    }
                }
            }
        }
    }
    Ok((lan2_temp, wan_temp))
}

fn collect_single_phy(
    sysroot: &str,
    dev: &str,
    phy_name: &str,
    gpio_intb: u32,
    irq_count: Option<u64>,
    temp_mc: Option<i32>,
) -> Result<PhyTelemetry, String> {
    let net_dir = sysroot_path(sysroot, &format!("/sys/class/net/{dev}"));
    let (carrier, operstate, speed_mbps, duplex) = if net_dir.is_dir() {
        let carrier = read_file_bounded_no_symlink(&net_dir.join("carrier"), MAX_READ_BYTES)?
            .and_then(|s| s.trim().parse::<u8>().ok());
        let operstate = read_file_bounded_no_symlink(&net_dir.join("operstate"), MAX_READ_BYTES)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let speed_mbps = read_file_bounded_no_symlink(&net_dir.join("speed"), MAX_READ_BYTES)?
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&v| v >= 0);
        let duplex = read_file_bounded_no_symlink(&net_dir.join("duplex"), MAX_READ_BYTES)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && s != "unknown");
        (carrier, operstate, speed_mbps, duplex)
    } else {
        (None, None, None, None)
    };

    Ok(PhyTelemetry {
        dev: dev.to_string(),
        phy_name: phy_name.to_string(),
        gpio_intb,
        eee_supported: RTL8261BE_EEE_SUPPORTED,
        carrier,
        operstate,
        speed_mbps,
        duplex,
        irq_count,
        temp_mc,
        status: "unavailable".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Unified Radar Report & Hand-crafted RFC 8259 JSON Serializer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RadarOptions {
    pub sysroot: String,
    pub interrupts_path: Option<PathBuf>,
    pub cmdline_path: Option<PathBuf>,
    pub xr_exp_path: Option<PathBuf>,
    pub irq_storm_threshold: u64,
    pub corr_warn_threshold: u64,
    pub bad_warn_threshold: u64,
    pub json: bool,
}

impl Default for RadarOptions {
    fn default() -> Self {
        Self {
            sysroot: std::env::var("NPU_SYSROOT").unwrap_or_default(),
            interrupts_path: None,
            cmdline_path: None,
            xr_exp_path: None,
            irq_storm_threshold: PHY_IRQ_STORM_THRESHOLD,
            corr_warn_threshold: MTD_CORRECTED_WARN_THRESHOLD,
            bad_warn_threshold: MTD_BAD_BLOCKS_WARN_THRESHOLD,
            json: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadarScope {
    Full,
    MtdOnly,
    PhyOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadarReport {
    pub healthy: bool,
    pub mtd_status: String,
    pub phy_status: String,
    pub snfi_safe_clk_hz: u32,
    pub snfi_mtd0_baseline_corr_per_mib: u32,
    pub snfi_100m_status: &'static str,
    pub rtl8261_eee_supported: bool,
    pub idea_stor_18_enabled: bool,
    pub idea_wire_17_enabled: bool,
    pub mtds: Vec<MtdDeviceTelemetry>,
    pub phys: Vec<PhyTelemetry>,
    pub alerts: Vec<String>,
}

pub fn collect_radar_report(opts: &RadarOptions, scope: RadarScope) -> Result<RadarReport, String> {
    let mut alerts = Vec::new();

    let xr_exp_path = opts
        .xr_exp_path
        .clone()
        .unwrap_or_else(|| sysroot_path(&opts.sysroot, "/etc/config/xr_exp"));
    let cmdline_path = opts
        .cmdline_path
        .clone()
        .unwrap_or_else(|| sysroot_path(&opts.sysroot, "/proc/cmdline"));

    let xr_exp_text = read_file_bounded_no_symlink(&xr_exp_path, MAX_READ_BYTES)?;
    let cmdline_text = read_file_bounded_no_symlink(&cmdline_path, MAX_READ_BYTES)?;

    let stor_uci = xr_exp_text
        .as_deref()
        .and_then(|t| parse_uci_section_option(t, "stor", "sidly_probe"));
    let stor_cmd = cmdline_text
        .as_deref()
        .and_then(|t| parse_cmdline_param(t, "xr_exp.snfi_sidly_probe"));
    let idea_stor_18_enabled = is_exp_gate_enabled(stor_uci.as_deref(), stor_cmd.as_deref());

    let phy_uci = xr_exp_text
        .as_deref()
        .and_then(|t| parse_uci_section_option(t, "phy", "tdr_led"));
    let phy_cmd = cmdline_text
        .as_deref()
        .and_then(|t| parse_cmdline_param(t, "xr_exp.phy_tdr_led"));
    let idea_wire_17_enabled = is_exp_gate_enabled(phy_uci.as_deref(), phy_cmd.as_deref());

    let (mtds, mtd_status) = if matches!(scope, RadarScope::Full | RadarScope::MtdOnly) {
        if idea_stor_18_enabled {
            alerts.push("exp_subitem_enabled:IDEA-STOR-18".to_string());
        }
        let mut devs = collect_mtd_devices(&opts.sysroot, &mut alerts)?;
        let st = evaluate_mtd_health(
            &mut devs,
            opts.corr_warn_threshold,
            opts.bad_warn_threshold,
            &mut alerts,
        );
        (devs, st)
    } else {
        (Vec::new(), "skipped".to_string())
    };

    let (phys, phy_status) = if matches!(scope, RadarScope::Full | RadarScope::PhyOnly) {
        if idea_wire_17_enabled {
            alerts.push("exp_subitem_enabled:IDEA-WIRE-17".to_string());
        }
        let interrupts_path = opts
            .interrupts_path
            .clone()
            .unwrap_or_else(|| sysroot_path(&opts.sysroot, "/proc/interrupts"));
        let interrupts_text = read_file_bounded_no_symlink(&interrupts_path, MAX_READ_BYTES)?;
        let (phy5_irq, phy8_irq) = interrupts_text
            .as_deref()
            .map(parse_phy_gpio_irqs)
            .unwrap_or((None, None));
        let (lan2_temp, wan_temp) = collect_phy_temps(&opts.sysroot)?;
        let mut list = vec![
            collect_single_phy(
                &opts.sysroot,
                PHY5_LAN2_DEV,
                "phy5",
                PHY5_LAN2_GPIO,
                phy5_irq,
                lan2_temp,
            )?,
            collect_single_phy(
                &opts.sysroot,
                PHY8_WAN_DEV,
                "phy8",
                PHY8_WAN_GPIO,
                phy8_irq,
                wan_temp,
            )?,
        ];
        let st = evaluate_phy_health(&mut list, opts.irq_storm_threshold, &mut alerts);
        (list, st)
    } else {
        (Vec::new(), "skipped".to_string())
    };

    let healthy = alerts.is_empty();
    Ok(RadarReport {
        healthy,
        mtd_status,
        phy_status,
        snfi_safe_clk_hz: SNFI_PRODUCTION_SAFE_CLK_HZ,
        snfi_mtd0_baseline_corr_per_mib: SNFI_MTD0_S405_BASELINE_CORR_PER_MIB,
        snfi_100m_status: SNFI_100M_STATUS,
        rtl8261_eee_supported: RTL8261BE_EEE_SUPPORTED,
        idea_stor_18_enabled,
        idea_wire_17_enabled,
        mtds,
        phys,
        alerts,
    })
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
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

fn opt_u64_json(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "null".to_string())
}

fn opt_i32_json(v: Option<i32>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "null".to_string())
}

fn opt_u8_json(v: Option<u8>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "null".to_string())
}

fn opt_str_json(v: Option<&str>) -> String {
    v.map(json_escape).unwrap_or_else(|| "null".to_string())
}

pub fn format_radar_json(r: &RadarReport) -> String {
    let mut s = String::with_capacity(1024);
    s.push('{');
    s.push_str(&format!("\"healthy\":{},", r.healthy));
    s.push_str(&format!("\"mtd_status\":{},", json_escape(&r.mtd_status)));
    s.push_str(&format!("\"phy_status\":{},", json_escape(&r.phy_status)));
    s.push_str(&format!("\"snfi_safe_clk_hz\":{},", r.snfi_safe_clk_hz));
    s.push_str(&format!(
        "\"snfi_mtd0_baseline_corr_per_mib\":{},",
        r.snfi_mtd0_baseline_corr_per_mib
    ));
    s.push_str(&format!(
        "\"snfi_100m_status\":{},",
        json_escape(r.snfi_100m_status)
    ));
    s.push_str(&format!(
        "\"rtl8261_eee_supported\":{},",
        r.rtl8261_eee_supported
    ));
    s.push_str(&format!(
        "\"idea_stor_18_enabled\":{},",
        r.idea_stor_18_enabled
    ));
    s.push_str(&format!(
        "\"idea_wire_17_enabled\":{},",
        r.idea_wire_17_enabled
    ));

    s.push_str("\"mtds\":[");
    for (idx, m) in r.mtds.iter().enumerate() {
        if idx > 0 {
            s.push(',');
        }
        s.push('{');
        s.push_str(&format!("\"dev\":{},", json_escape(&m.dev)));
        s.push_str(&format!("\"name\":{},", json_escape(&m.name)));
        s.push_str(&format!("\"size\":{},", opt_u64_json(m.size)));
        s.push_str(&format!("\"erasesize\":{},", opt_u64_json(m.erasesize)));
        s.push_str(&format!("\"bad_blocks\":{},", opt_u64_json(m.bad_blocks)));
        s.push_str(&format!(
            "\"corrected_bits\":{},",
            opt_u64_json(m.corrected_bits)
        ));
        s.push_str(&format!(
            "\"ecc_failures\":{},",
            opt_u64_json(m.ecc_failures)
        ));
        s.push_str(&format!("\"flags\":{},", opt_u64_json(m.flags)));
        s.push_str(&format!(
            "\"read_only_expected\":{},",
            m.read_only_expected
        ));
        s.push_str(&format!("\"status\":{}", json_escape(&m.status)));
        s.push('}');
    }
    s.push_str("],\"phys\":[");
    for (idx, p) in r.phys.iter().enumerate() {
        if idx > 0 {
            s.push(',');
        }
        s.push('{');
        s.push_str(&format!("\"dev\":{},", json_escape(&p.dev)));
        s.push_str(&format!("\"phy\":{},", json_escape(&p.phy_name)));
        s.push_str(&format!("\"gpio_intb\":{},", p.gpio_intb));
        s.push_str(&format!("\"eee_supported\":{},", p.eee_supported));
        s.push_str(&format!("\"carrier\":{},", opt_u8_json(p.carrier)));
        s.push_str(&format!(
            "\"operstate\":{},",
            opt_str_json(p.operstate.as_deref())
        ));
        s.push_str(&format!("\"speed_mbps\":{},", opt_i32_json(p.speed_mbps)));
        s.push_str(&format!("\"duplex\":{},", opt_str_json(p.duplex.as_deref())));
        s.push_str(&format!("\"irq_count\":{},", opt_u64_json(p.irq_count)));
        s.push_str(&format!("\"temp_mc\":{},", opt_i32_json(p.temp_mc)));
        s.push_str(&format!("\"status\":{}", json_escape(&p.status)));
        s.push('}');
    }
    s.push_str("],\"alerts\":[");
    for (idx, a) in r.alerts.iter().enumerate() {
        if idx > 0 {
            s.push(',');
        }
        s.push_str(&json_escape(a));
    }
    s.push_str("]}");
    s
}

pub fn format_radar_text(r: &RadarReport) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "pcs-health: healthy={} mtd_status={} phy_status={} snfi_clk_hz={} rtl8261_eee={} idea_stor_18={} idea_wire_17={}",
        r.healthy,
        r.mtd_status,
        r.phy_status,
        r.snfi_safe_clk_hz,
        r.rtl8261_eee_supported,
        r.idea_stor_18_enabled,
        r.idea_wire_17_enabled
    ));
    lines.push(format!("snfi-100m-status: {}", r.snfi_100m_status));
    for m in &r.mtds {
        lines.push(format!(
            "  mtd {} ({}) status={} bad_blocks={} corrected_bits={} ecc_failures={}",
            m.dev,
            m.name,
            m.status,
            m.bad_blocks
                .map(|v| v.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
            m.corrected_bits
                .map(|v| v.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
            m.ecc_failures
                .map(|v| v.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
        ));
    }
    for p in &r.phys {
        lines.push(format!(
            "  phy {} ({} gpio-{}) status={} carrier={} speed={} duplex={} irq={} temp_mc={} eee={}",
            p.dev,
            p.phy_name,
            p.gpio_intb,
            p.status,
            p.carrier
                .map(|v| v.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
            p.speed_mbps
                .map(|v| v.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
            p.duplex.as_deref().unwrap_or("n/a"),
            p.irq_count
                .map(|v| v.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
            p.temp_mc
                .map(|v| v.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
            p.eee_supported,
        ));
    }
    for a in &r.alerts {
        lines.push(format!("  alert: {a}"));
    }
    lines.join("\n")
}

fn run_radar(args: &[String], scope: RadarScope) -> Result<(), String> {
    let mut opts = RadarOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => opts.json = true,
            "--sysroot" => {
                i += 1;
                opts.sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--interrupts" => {
                i += 1;
                opts.interrupts_path = Some(PathBuf::from(
                    args.get(i).ok_or("--interrupts requires path")?,
                ));
            }
            "--cmdline" => {
                i += 1;
                opts.cmdline_path = Some(PathBuf::from(
                    args.get(i).ok_or("--cmdline requires path")?,
                ));
            }
            "--xr-exp" => {
                i += 1;
                opts.xr_exp_path = Some(PathBuf::from(
                    args.get(i).ok_or("--xr-exp requires path")?,
                ));
            }
            "--irq-storm-threshold" => {
                i += 1;
                opts.irq_storm_threshold = args
                    .get(i)
                    .ok_or("--irq-storm-threshold requires integer")?
                    .parse()
                    .map_err(|_| "invalid --irq-storm-threshold")?;
            }
            "--corr-warn-threshold" => {
                i += 1;
                opts.corr_warn_threshold = args
                    .get(i)
                    .ok_or("--corr-warn-threshold requires integer")?
                    .parse()
                    .map_err(|_| "invalid --corr-warn-threshold")?;
            }
            "--bad-warn-threshold" => {
                i += 1;
                opts.bad_warn_threshold = args
                    .get(i)
                    .ok_or("--bad-warn-threshold requires integer")?
                    .parse()
                    .map_err(|_| "invalid --bad-warn-threshold")?;
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box pcs <health|mtd-radar|phy-radar> [--json] [--sysroot DIR] \
                     [--interrupts PATH] [--cmdline PATH] [--xr-exp PATH] \
                     [--irq-storm-threshold N] [--corr-warn-threshold N] [--bad-warn-threshold N]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown pcs radar option: {other}")),
        }
        i += 1;
    }

    let report = collect_radar_report(&opts, scope)?;
    if opts.json {
        println!("{}", format_radar_json(&report));
    } else {
        println!("{}", format_radar_text(&report));
    }

    if !report.healthy {
        return Err(format!(
            "pcs radar unhealthy ({} alert(s))",
            report.alerts.len()
        ));
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), String> {
    if let Some(first) = args.first() {
        match first.as_str() {
            "health" => return run_radar(&args[1..], RadarScope::Full),
            "mtd-radar" => return run_radar(&args[1..], RadarScope::MtdOnly),
            "phy-radar" => return run_radar(&args[1..], RadarScope::PhyOnly),
            _ => {}
        }
    }

    let mut cfg = PcsConfig::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                cfg.sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--dev" => {
                i += 1;
                cfg.dev = args.get(i).ok_or("--dev requires ifname")?.clone();
            }
            "--delay" => {
                i += 1;
                cfg.delay_secs = args
                    .get(i)
                    .ok_or("--delay requires secs")?
                    .parse()
                    .map_err(|_| "invalid --delay")?;
            }
            "--dry-run" => cfg.dry_run = true,
            "start" => {}
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box pcs [start] [--sysroot DIR] [--dev lan2] [--delay 180] [--dry-run]\n\
                     \x20      xr-box pcs <health|mtd-radar|phy-radar> [--json] [--sysroot DIR] ..."
                );
                return Ok(());
            }
            other => return Err(format!("unknown pcs option: {other}")),
        }
        i += 1;
    }
    let res = execute_pcs_recover(&cfg);
    println!("pcs-recover: {res:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn unique_test_dir(tag: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "xr-pcs-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_mtd(
        root: &Path,
        dev: &str,
        name: &str,
        size: u64,
        erasesize: u64,
        bad: u64,
        corr: u64,
        ecc_fail: u64,
        flags: &str,
    ) {
        let d = root.join(format!("sys/class/mtd/{dev}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("name"), format!("{name}\n")).unwrap();
        fs::write(d.join("size"), format!("{size}\n")).unwrap();
        fs::write(d.join("erasesize"), format!("{erasesize}\n")).unwrap();
        fs::write(d.join("bad_blocks"), format!("{bad}\n")).unwrap();
        fs::write(d.join("corrected_bits"), format!("{corr}\n")).unwrap();
        fs::write(d.join("ecc_failures"), format!("{ecc_fail}\n")).unwrap();
        fs::write(d.join("flags"), format!("{flags}\n")).unwrap();
    }

    fn write_phy_sysfs(
        root: &Path,
        dev: &str,
        carrier: &str,
        operstate: &str,
        speed: &str,
        duplex: &str,
        zone: &str,
        zone_type: &str,
        temp_mc: &str,
    ) {
        let nd = root.join(format!("sys/class/net/{dev}"));
        fs::create_dir_all(&nd).unwrap();
        fs::write(nd.join("carrier"), format!("{carrier}\n")).unwrap();
        fs::write(nd.join("operstate"), format!("{operstate}\n")).unwrap();
        fs::write(nd.join("speed"), format!("{speed}\n")).unwrap();
        fs::write(nd.join("duplex"), format!("{duplex}\n")).unwrap();

        let td = root.join(format!("sys/class/thermal/{zone}"));
        fs::create_dir_all(&td).unwrap();
        fs::write(td.join("type"), format!("{zone_type}\n")).unwrap();
        fs::write(td.join("temp"), format!("{temp_mc}\n")).unwrap();
    }

    #[test]
    fn pcs_bounded_retry_on_calib_failure() {
        let tmp = unique_test_dir("recover");
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/lan2")).unwrap();
        fs::write(tmp.join("sys/class/net/lan2/carrier"), "0\n").unwrap();

        let cfg = PcsConfig {
            sysroot: tmp.to_string_lossy().into_owned(),
            delay_secs: 0,
            down_secs: 0,
            up_secs: 0,
            max_attempts: 2,
            dry_run: true,
            dmesg_override: Some("an7581_pcs: FreqDet module after 50 calibration try".into()),
            ..PcsConfig::default()
        };
        assert_eq!(execute_pcs_recover(&cfg), PcsResult::StillDown { attempts: 2 });

        fs::write(tmp.join("sys/class/net/lan2/carrier"), "1\n").unwrap();
        assert_eq!(execute_pcs_recover(&cfg), PcsResult::CarrierAlreadyUp);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn s405_mtd0_baseline_and_dual_phy_pass() {
        let tmp = unique_test_dir("s405-pass");
        write_mtd(&tmp, "mtd0", "vendor", 0x600000, 0x20000, 0, 4, 0, "0x0");
        write_mtd(&tmp, "mtd1", "chainloader", 0x100000, 0x20000, 0, 0, 0, "0x0");
        write_mtd(&tmp, "mtd2", "ubi", 0x1b700000, 0x20000, 0, 0, 0, "0x400");
        write_mtd(&tmp, "mtd3", "reserved_bmt", 0x4200000, 0x20000, 0, 0, 0, "0x0");
        // Ensure mtd0ro char entry is ignored
        fs::create_dir_all(tmp.join("sys/class/mtd/mtd0ro")).unwrap();

        write_phy_sysfs(
            &tmp, "lan2", "1", "up", "10000", "full", "thermal_zone1", "lan2-phy-thermal", "58000",
        );
        write_phy_sysfs(
            &tmp, "wan", "1", "up", "10000", "full", "thermal_zone2", "wan-phy-thermal", "61000",
        );

        fs::create_dir_all(tmp.join("proc")).unwrap();
        fs::write(
            tmp.join("proc/interrupts"),
            "           CPU0       CPU1       CPU2       CPU3\n\
             71:          3          0          1          0  1fbf0200.pinctrl  22 Level     mt7530-0:05\n\
             72:          2          0          0          0  1fbf0200.pinctrl  23 Level     mt7530-0:08\n",
        )
        .unwrap();
        fs::write(
            tmp.join("proc/cmdline"),
            "console=ttyS0,115200 xr_exp.snfi_sidly_probe=0 xr_exp.phy_tdr_led=0\n",
        )
        .unwrap();
        fs::create_dir_all(tmp.join("etc/config")).unwrap();
        fs::write(
            tmp.join("etc/config/xr_exp"),
            "config stor 'stor'\n\toption sidly_probe '0'\nconfig phy 'phy'\n\toption tdr_led '0'\n",
        )
        .unwrap();

        let opts = RadarOptions {
            sysroot: tmp.to_string_lossy().into_owned(),
            ..RadarOptions::default()
        };
        let rep = collect_radar_report(&opts, RadarScope::Full).unwrap();
        assert!(rep.healthy, "alerts: {:?}", rep.alerts);
        assert_eq!(rep.mtd_status, "ok");
        assert_eq!(rep.phy_status, "ok");
        assert_eq!(rep.snfi_safe_clk_hz, 66_666_667);
        assert!(!rep.rtl8261_eee_supported);
        assert!(!rep.idea_stor_18_enabled);
        assert!(!rep.idea_wire_17_enabled);
        assert_eq!(rep.mtds.len(), 4);
        assert_eq!(rep.mtds[0].corrected_bits, Some(4));
        assert_eq!(rep.mtds[0].status, "ok");
        assert_eq!(rep.phys[0].irq_count, Some(4));
        assert_eq!(rep.phys[1].irq_count, Some(2));
        assert_eq!(rep.phys[0].temp_mc, Some(58_000));
        assert_eq!(rep.phys[1].temp_mc, Some(61_000));

        let json = format_radar_json(&rep);
        assert!(json.contains("\"healthy\":true"));
        assert!(json.contains("\"snfi_safe_clk_hz\":66666667"));
        assert!(json.contains("\"rtl8261_eee_supported\":false"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mtd_ecc_failures_crit_and_bad_blocks_warn() {
        let mut mtds = vec![
            MtdDeviceTelemetry {
                dev: "mtd0".into(),
                index: 0,
                name: "vendor".into(),
                size: Some(0x600000),
                erasesize: Some(0x20000),
                bad_blocks: Some(0),
                corrected_bits: Some(4),
                ecc_failures: Some(1),
                flags: Some(0x0),
                read_only_expected: true,
                status: String::new(),
            },
            MtdDeviceTelemetry {
                dev: "mtd2".into(),
                index: 2,
                name: "ubi".into(),
                size: Some(0x1b700000),
                erasesize: Some(0x20000),
                bad_blocks: Some(9),
                corrected_bits: Some(10),
                ecc_failures: Some(0),
                flags: Some(0x400),
                read_only_expected: false,
                status: String::new(),
            },
        ];
        let mut alerts = Vec::new();
        let st = evaluate_mtd_health(&mut mtds, 64, 8, &mut alerts);
        assert_eq!(st, "crit");
        assert_eq!(mtds[0].status, "crit");
        assert_eq!(mtds[1].status, "warn");
        assert!(alerts.iter().any(|a| a.contains("uncorrectable ecc_failures=1")));
        assert!(alerts.iter().any(|a| a.contains("bad_blocks=9")));
    }

    #[test]
    fn mtd_ro_partition_writeable_flag_crit() {
        let mut mtds = vec![MtdDeviceTelemetry {
            dev: "mtd1".into(),
            index: 1,
            name: "chainloader".into(),
            size: Some(0x100000),
            erasesize: Some(0x20000),
            bad_blocks: Some(0),
            corrected_bits: Some(0),
            ecc_failures: Some(0),
            flags: Some(MTD_FLAG_WRITEABLE),
            read_only_expected: true,
            status: String::new(),
        }];
        let mut alerts = Vec::new();
        let st = evaluate_mtd_health(&mut mtds, 64, 8, &mut alerts);
        assert_eq!(st, "crit");
        assert!(alerts.iter().any(|a| a.contains("MTD_WRITEABLE")));
    }

    #[test]
    fn exp_gates_idea_stor_18_and_idea_wire_17_fail_closed() {
        let tmp = unique_test_dir("exp-gates");
        fs::create_dir_all(tmp.join("proc")).unwrap();
        fs::create_dir_all(tmp.join("etc/config")).unwrap();
        fs::write(
            tmp.join("etc/config/xr_exp"),
            "config stor 'stor'\n\toption sidly_probe '1'\nconfig phy 'phy'\n\toption tdr_led '0'\n",
        )
        .unwrap();
        fs::write(tmp.join("proc/cmdline"), "xr_exp.phy_tdr_led=1\n").unwrap();

        let opts = RadarOptions {
            sysroot: tmp.to_string_lossy().into_owned(),
            ..RadarOptions::default()
        };
        let rep = collect_radar_report(&opts, RadarScope::Full).unwrap();
        assert!(!rep.healthy);
        assert!(rep.idea_stor_18_enabled);
        assert!(rep.idea_wire_17_enabled);
        assert!(rep.alerts.contains(&"exp_subitem_enabled:IDEA-STOR-18".to_string()));
        assert!(rep.alerts.contains(&"exp_subitem_enabled:IDEA-WIRE-17".to_string()));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn phy_irq_storm_and_thermal_thresholds() {
        let (p5, p8) = parse_phy_gpio_irqs(
            "           CPU0       CPU1\n\
             71:      60000      50000  1fbf0200.pinctrl  22 Level     phy5\n\
             72:         10          5  1fbf0200.pinctrl  23 Level     phy8\n",
        );
        assert_eq!(p5, Some(110_000));
        assert_eq!(p8, Some(15));

        let mut phys = vec![
            PhyTelemetry {
                dev: "lan2".into(),
                phy_name: "phy5".into(),
                gpio_intb: 22,
                eee_supported: false,
                carrier: Some(1),
                operstate: Some("up".into()),
                speed_mbps: Some(10000),
                duplex: Some("full".into()),
                irq_count: p5,
                temp_mc: Some(96_000),
                status: String::new(),
            },
            PhyTelemetry {
                dev: "wan".into(),
                phy_name: "phy8".into(),
                gpio_intb: 23,
                eee_supported: false,
                carrier: Some(1),
                operstate: Some("up".into()),
                speed_mbps: Some(10000),
                duplex: Some("full".into()),
                irq_count: p8,
                temp_mc: Some(110_000),
                status: String::new(),
            },
        ];
        let mut alerts = Vec::new();
        let st = evaluate_phy_health(&mut phys, PHY_IRQ_STORM_THRESHOLD, &mut alerts);
        assert_eq!(st, "crit");
        assert!(alerts.iter().any(|a| a.contains("RTL8261BE INTB IRQ storm")));
        assert!(alerts.iter().any(|a| a.contains("thermal warn 96000 mC")));
        assert!(alerts.iter().any(|a| a.contains("thermal crit 110000 mC")));
    }

    #[test]
    fn missing_sysfs_nodes_fail_open_unavailable() {
        let tmp = unique_test_dir("fail-open");
        let opts = RadarOptions {
            sysroot: tmp.to_string_lossy().into_owned(),
            ..RadarOptions::default()
        };
        let rep = collect_radar_report(&opts, RadarScope::Full).unwrap();
        assert!(rep.healthy);
        assert_eq!(rep.mtd_status, "unavailable");
        assert_eq!(rep.phy_status, "unavailable");
        assert!(rep.mtds.is_empty());
        assert_eq!(rep.phys.len(), 2);
        assert_eq!(rep.phys[0].status, "unavailable");
        assert_eq!(rep.phys[1].status, "unavailable");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_rejection_on_direct_and_attr_files() {
        use std::os::unix::fs::symlink;

        let tmp = unique_test_dir("symlink");
        let real = tmp.join("real.txt");
        fs::write(&real, "0\n").unwrap();
        let link = tmp.join("link.txt");
        symlink(&real, &link).unwrap();

        let err = read_file_bounded_no_symlink(&link, MAX_READ_BYTES).unwrap_err();
        assert!(err.contains("refusing symlink"));

        // Direct CLI override symlink must be refused
        let opts = RadarOptions {
            sysroot: tmp.to_string_lossy().into_owned(),
            cmdline_path: Some(link.clone()),
            ..RadarOptions::default()
        };
        assert!(collect_radar_report(&opts, RadarScope::Full).is_err());

        // Sysfs class dir symlink allowed, but symlink attribute file inside MUST be refused
        let real_mtd = tmp.join("devices/mtd0");
        fs::create_dir_all(&real_mtd).unwrap();
        fs::write(real_mtd.join("name"), "vendor\n").unwrap();
        symlink(&real, real_mtd.join("ecc_failures")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/mtd")).unwrap();
        symlink(&real_mtd, tmp.join("sys/class/mtd/mtd0")).unwrap();

        let opts2 = RadarOptions {
            sysroot: tmp.to_string_lossy().into_owned(),
            ..RadarOptions::default()
        };
        let err2 = collect_radar_report(&opts2, RadarScope::MtdOnly).unwrap_err();
        assert!(err2.contains("refusing symlink"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn edge_cases_sysfs_quirks_numeric_sort_and_bounds() {
        let tmp = unique_test_dir("edge-quirks");
        write_mtd(&tmp, "mtd10", "extra", 0x100000, 0x20000, 0, 0, 0, "0x400");
        write_mtd(&tmp, "mtd2", "ubi", 0x1b700000, 0x20000, 0, 0, 0, "0x400");
        // Empty attribute file must Fail-Open without false alert
        fs::write(tmp.join("sys/class/mtd/mtd10/corrected_bits"), "\n").unwrap();

        // speed=-1 and duplex=unknown when link is down
        write_phy_sysfs(
            &tmp, "lan2", "0", "down", "-1", "unknown", "thermal_zone0", "lan2-phy-thermal", "50000",
        );

        // gpio-220 must NOT match gpio-22
        let (p5, p8) = parse_phy_gpio_irqs(
            "           CPU0       CPU1\n\
             99:      999999     999999  1fbf0200.pinctrl 220 Level     gpio-220\n",
        );
        assert_eq!(p5, None);
        assert_eq!(p8, None);

        let opts = RadarOptions {
            sysroot: tmp.to_string_lossy().into_owned(),
            ..RadarOptions::default()
        };
        let rep = collect_radar_report(&opts, RadarScope::Full).unwrap();
        assert!(rep.healthy, "alerts: {:?}", rep.alerts);
        assert_eq!(rep.mtds.len(), 2);
        assert_eq!(rep.mtds[0].dev, "mtd2");
        assert_eq!(rep.mtds[1].dev, "mtd10");
        assert_eq!(rep.phys[0].speed_mbps, None);
        assert_eq!(rep.phys[0].duplex, None);

        // Oversized >64 KiB file must be rejected
        let big = tmp.join("oversized.txt");
        fs::write(&big, vec![b'a'; MAX_READ_BYTES + 1]).unwrap();
        let err = read_file_bounded_no_symlink(&big, MAX_READ_BYTES).unwrap_err();
        assert!(err.contains("exceeds"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
