//! WF-11 & Unified Frontier Closed-Loop RF Intelligence Engine (`xr-wifi-rf` / `xr-box wifi-rf`).
//!
//! Strictly `#![forbid(unsafe_code)]`, zero external crates, zero `iw` subprocess forks,
//! zero Flash writes, zero silent UCI mutations, zero active scans.
//! Enforces `FORBIDDEN_DEBUGFS_NODES` deny-list, `O_NOFOLLOW` symlink rejection, and bounded reads.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use crate::common::{sysroot_path, valid_ifname};
use crate::nl80211::{
    dump_snapshot, format_mac, freq_to_band, Nl80211Iface, Nl80211Snapshot, Nl80211Station,
    Nl80211Survey, NL80211_IFTYPE_AP,
};

/// Silicon Ceiling hard red line: NEVER read `ple_info`/`pse_info`/`fw_wm_info` or write `radar_trigger`.
pub const FORBIDDEN_DEBUGFS_NODES: &[&str] = &[
    "ple_info",
    "pse_info",
    "fw_wm_info",
    "radar_trigger",
];

const MAX_SYS_READ_BYTES: usize = 65_536;
const MAX_SECRET_BYTES: usize = 4_096;
const MAX_SURVEY_BYTES: usize = 1_048_576;
const DEFAULT_GUARD_INTERVAL_SEC: u64 = 15;
const MIN_GUARD_INTERVAL_SEC: u64 = 5;
const MAX_GUARD_INTERVAL_SEC: u64 = 86_400;
const DEFAULT_R0_KEY_LIFETIME_SEC: u32 = 10_000;
const HALF_DIST_RECOVERY_N35_DB: f64 = 10.54; // 10 * 3.5 * log10(2)

const WIFI_THERMAL_TYPES: &[(&str, &str)] = &[
    ("wifi-2g-thermal", "2.4g"),
    ("wifi-5g-thermal", "5g"),
    ("wifi-6g-thermal", "6g"),
];

// --- Safe file & debugfs helpers ---

pub fn is_forbidden_debugfs_node(name: &str) -> bool {
    FORBIDDEN_DEBUGFS_NODES.contains(&name)
}

fn reject_path_traversal(abs_path: &str) -> Result<(), String> {
    if abs_path.is_empty() || abs_path.contains('\0') || !abs_path.starts_with('/') {
        return Err("invalid absolute sys/debugfs path".to_string());
    }
    for seg in abs_path.split('/') {
        if seg == ".." {
            return Err("path traversal rejected".to_string());
        }
        if is_forbidden_debugfs_node(seg) {
            return Err(format!("forbidden debugfs node rejected: {seg}"));
        }
    }
    Ok(())
}

fn split_anchor_and_rel(path_arg: &str) -> Result<(&str, &str), String> {
    if path_arg.is_empty() || path_arg.contains('\0') {
        return Err("invalid path".to_string());
    }
    let (anchor, rel) = if let Some(stripped) = path_arg.strip_prefix('/') {
        ("/", stripped)
    } else {
        (".", path_arg)
    };
    let clean = rel.trim_start_matches('/');
    if clean.is_empty() {
        return Err("invalid path".to_string());
    }
    for seg in clean.split('/') {
        if seg == "." || seg == ".." {
            return Err("path traversal rejected".to_string());
        }
    }
    Ok((anchor, clean))
}

fn read_bounded_file(file: fs::File, max_bytes: usize, label: &str) -> Result<String, String> {
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read {label}: {e}"))?;
    if buf.len() > max_bytes {
        return Err(format!("{label} exceeded max size ({max_bytes} bytes)"));
    }
    String::from_utf8(buf).map_err(|_| format!("invalid UTF-8 in {label}"))
}

fn read_openat_no_symlinks(
    anchor: &str,
    rel: &str,
    max_bytes: usize,
    label: &str,
) -> Result<Option<String>, io::Error> {
    let file = match xr_sys::open_readonly_no_symlinks(anchor, rel) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    read_bounded_file(file, max_bytes, label)
        .map(Some)
        .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))
}

fn read_bounded_nofollow(path: &Path, max_bytes: usize, label: &str) -> Result<Option<String>, String> {
    let s = path.to_str().ok_or_else(|| format!("non-UTF-8 path: {label}"))?;
    let (anchor, rel) = split_anchor_and_rel(s)?;
    match read_openat_no_symlinks(anchor, rel, max_bytes, label) {
        Ok(opt) => Ok(opt),
        Err(e) if xr_sys::is_eloop(&e) => Err(format!("symlink rejected: {label}")),
        Err(e) => Err(format!("open {label}: {e}")),
    }
}

fn sysroot_anchor(sysroot: &str) -> &str {
    let clean = sysroot.trim_end_matches('/');
    if clean.is_empty() { "/" } else { clean }
}

pub fn read_safe_sys_file(
    sysroot: &str,
    abs_path: &str,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    reject_path_traversal(abs_path)?;
    let anchor = sysroot_anchor(sysroot);
    let rel = abs_path.trim_start_matches('/');
    match read_openat_no_symlinks(anchor, rel, max_bytes, abs_path) {
        Ok(opt) => Ok(opt),
        Err(e) if xr_sys::is_eloop(&e) => Err(format!("symlink rejected: {abs_path}")),
        Err(e) => Err(format!("open {abs_path}: {e}")),
    }
}

/// Resolve a real-kernel `/sys/class/{net,thermal}/<entry>/<leaf>` read safely:
/// strictly rejects symlinks on `sys`, `class`, `<subsys>`, and `<leaf>`; allows a
/// symlink ONLY at `<entry>` when its target is relative and resolves strictly under
/// `<anchor>/sys/devices/`, then opens via step-by-step `openat(O_NOFOLLOW)`.
fn read_sys_class_file(
    sysroot: &str,
    subsys: &str,
    entry: &str,
    leaf: &str,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    if !matches!(subsys, "net" | "thermal")
        || !valid_ifname(entry)
        || leaf.is_empty()
        || leaf.contains('/')
        || leaf.contains("..")
        || is_forbidden_debugfs_node(leaf)
    {
        return Err("invalid sysfs class path".to_string());
    }
    let abs = format!("/sys/class/{subsys}/{entry}/{leaf}");
    let anchor = sysroot_anchor(sysroot);
    let rel = abs.trim_start_matches('/');
    match read_openat_no_symlinks(anchor, rel, max_bytes, &abs) {
        Ok(opt) => return Ok(opt),
        Err(e) if !xr_sys::is_eloop(&e) => return Err(format!("open {abs}: {e}")),
        Err(_) => {}
    }

    // Verify `sys/class/<subsys>` itself is not a symlink and `<entry>` is the symlink.
    let subsys_rel = format!("sys/class/{subsys}");
    if let Err(e) = xr_sys::verify_dir_no_symlinks(anchor, &subsys_rel) {
        if e.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(format!("symlink rejected: /{subsys_rel}"));
    }
    let entry_path = sysroot_path(sysroot, &format!("/sys/class/{subsys}/{entry}"));
    let entry_meta = fs::symlink_metadata(&entry_path)
        .map_err(|e| format!("stat /sys/class/{subsys}/{entry}: {e}"))?;
    if !entry_meta.file_type().is_symlink() {
        return Err(format!("symlink rejected: {abs}"));
    }
    let target = fs::read_link(&entry_path)
        .map_err(|e| format!("readlink /sys/class/{subsys}/{entry}: {e}"))?;
    let target_s = target
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 symlink target: {abs}"))?;
    if target_s.starts_with('/') {
        return Err(format!("symlink target rejected: {abs}"));
    }
    let mut stack: Vec<&str> = vec!["sys", "class", subsys];
    for seg in target_s.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.pop().is_none() {
                return Err(format!("symlink escape rejected: {abs}"));
            }
        } else {
            stack.push(seg);
        }
    }
    if stack.len() < 3 || stack[0] != "sys" || stack[1] != "devices" {
        return Err(format!("symlink target outside /sys/devices rejected: {abs}"));
    }
    let resolved_rel = format!("{}/{leaf}", stack.join("/"));
    match read_openat_no_symlinks(anchor, &resolved_rel, max_bytes, &abs) {
        Ok(opt) => Ok(opt),
        Err(e) if xr_sys::is_eloop(&e) => Err(format!("symlink rejected: {abs}")),
        Err(e) => Err(format!("open {abs}: {e}")),
    }
}

pub fn read_debugfs_node(sysroot: &str, phy: &str, node: &str) -> Result<Option<String>, String> {
    if phy.is_empty()
        || phy.len() > 16
        || !phy
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!("invalid phy name: {phy}"));
    }
    if node.is_empty() || node.contains('/') || node.contains("..") || node.contains('\0') {
        return Err("invalid debugfs node name".to_string());
    }
    if is_forbidden_debugfs_node(node) {
        return Err(format!("forbidden debugfs node rejected: {node}"));
    }
    let abs = format!("/sys/kernel/debug/ieee80211/{phy}/mt76/{node}");
    read_safe_sys_file(sysroot, &abs, MAX_SYS_READ_BYTES)
}

fn read_secret_source(path_arg: &str) -> Result<Vec<u8>, String> {
    let mut raw = if path_arg == "-" {
        let mut buf = Vec::new();
        io::stdin()
            .take((MAX_SECRET_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|_| "failed to read secret from stdin".to_string())?;
        if buf.len() > MAX_SECRET_BYTES {
            return Err("secret from stdin exceeded max size".to_string());
        }
        buf
    } else {
        let (anchor, rel) = split_anchor_and_rel(path_arg)
            .map_err(|_| "invalid --secret-file path".to_string())?;
        let file = xr_sys::open_readonly_no_symlinks(anchor, rel).map_err(|e| {
            if xr_sys::is_eloop(&e) {
                "--secret-file symlink rejected".to_string()
            } else {
                "cannot open --secret-file".to_string()
            }
        })?;
        let mut buf = Vec::new();
        file.take((MAX_SECRET_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|_| "cannot read --secret-file".to_string())?;
        if buf.len() > MAX_SECRET_BYTES {
            return Err("--secret-file exceeded max size".to_string());
        }
        buf
    };
    while matches!(raw.last(), Some(b'\n' | b'\r')) {
        raw.pop();
    }
    if raw.len() < 8 {
        return Err("secret must be at least 8 bytes (content redacted)".to_string());
    }
    Ok(raw)
}

// --- JSON escaping & formatting ---

fn redact_flag_name(arg: &str) -> &str {
    arg.split_once('=').map_or(arg, |(k, _)| k)
}

fn json_num(v: f64, decimals: usize) -> String {
    if v.is_finite() {
        format!("{v:.decimals$}")
    } else {
        "null".to_string()
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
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
    out
}

fn kv_map(line: &str) -> BTreeMap<&str, &str> {
    let mut m = BTreeMap::new();
    for tok in line.split_whitespace() {
        if let Some((k, v)) = tok.split_once('=') {
            m.insert(k, v);
        }
    }
    m
}

// --- Debugfs parsers ---

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxStatsBand {
    pub band: u8,
    pub tx_attempts: u64,
    pub tx_success: u64,
    pub ibf: u64,
    pub ebf: u64,
    pub fb_all: u64,
    pub fb_eht: u64,
    pub fb_he: u64,
    pub fb_vht: u64,
    pub fb_ht: u64,
    pub fb_bw: String,
    pub fb_nc: u32,
    pub fb_nr: u32,
    pub mu_bf: u64,
}

impl TxStatsBand {
    pub fn ebf_ratio(&self) -> f64 {
        let total = self.ibf.saturating_add(self.ebf);
        if total == 0 {
            0.0
        } else {
            (self.ebf as f64) / (total as f64)
        }
    }
}

fn parse_after_colon_u64(s: &str, key: &str) -> Option<u64> {
    let mut offset = 0;
    while let Some(rel) = s[offset..].find(key) {
        let pos = offset + rel;
        let prev_ok = pos == 0
            || matches!(s.as_bytes()[pos - 1], b' ' | b'\t' | b',' | b':');
        if prev_ok {
            let rest = s[pos + key.len()..].trim_start();
            let end = rest
                .bytes()
                .position(|b| !b.is_ascii_digit())
                .unwrap_or(rest.len());
            return rest[..end].parse::<u64>().ok();
        }
        offset = pos + 1;
    }
    None
}

pub fn parse_tx_stats(text: &str) -> Vec<TxStatsBand> {
    let mut bands = Vec::new();
    let mut cur: Option<TxStatsBand> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if let Some(pos) = line.find("Phy band ") {
            if let Some(prev) = cur.take() {
                bands.push(prev);
            }
            let num_str = &line[pos + "Phy band ".len()..];
            let end = num_str
                .bytes()
                .position(|b| !b.is_ascii_digit())
                .unwrap_or(num_str.len());
            if let Ok(b) = num_str[..end].parse::<u8>() {
                cur = Some(TxStatsBand {
                    band: b,
                    ..TxStatsBand::default()
                });
            }
            continue;
        }
        let Some(ref mut entry) = cur else {
            continue;
        };
        if line.starts_with("Tx attempts:") {
            if let Some(v) = parse_after_colon_u64(line, "Tx attempts:") {
                entry.tx_attempts = v;
            }
        } else if line.starts_with("Tx success:") {
            if let Some(v) = parse_after_colon_u64(line, "Tx success:") {
                entry.tx_success = v;
            }
        } else if line.contains("iBF:") && line.contains("eBF:") {
            if let Some(v) = parse_after_colon_u64(line, "iBF:") {
                entry.ibf = v;
            }
            if let Some(v) = parse_after_colon_u64(line, "eBF:") {
                entry.ebf = v;
            }
        } else if line.starts_with("Tx Beamformer Rx feedback statistics:") {
            if let Some(v) = parse_after_colon_u64(line, "All:") {
                entry.fb_all = v;
            }
            if let Some(v) = parse_after_colon_u64(line, "EHT:") {
                entry.fb_eht = v;
            }
            if let Some(v) = parse_after_colon_u64(line, "HE:") {
                entry.fb_he = v;
            }
            if let Some(v) = parse_after_colon_u64(line, "VHT:") {
                entry.fb_vht = v;
            }
            if let Some(v) = parse_after_colon_u64(line, "HT:") {
                entry.fb_ht = v;
            }
            if let Some(v) = parse_after_colon_u64(line, "NC:") {
                entry.fb_nc = v as u32;
            }
            if let Some(v) = parse_after_colon_u64(line, "NR:") {
                entry.fb_nr = v as u32;
            }
            for tok in line.split(|c: char| c == ',' || c.is_whitespace()) {
                if tok.starts_with("BW") && tok.len() >= 4 && tok[2..].bytes().all(|b| b.is_ascii_digit()) {
                    entry.fb_bw = tok.to_string();
                    break;
                }
            }
        } else if line.starts_with("Tx multi-user Beamforming counts:") {
            if let Some(v) = parse_after_colon_u64(line, "Tx multi-user Beamforming counts:") {
                entry.mu_bf = v;
            }
        }
    }
    if let Some(prev) = cur {
        bands.push(prev);
    }
    bands
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxPowerSkuBand {
    pub band: u8,
    pub alpha2: String,
    pub region: String,
    pub channel: u32,
    pub bw: String,
    pub sku_limit_en: bool,
    pub sku_path_en: bool,
    pub sku_bf_backoff: bool,
    pub txpower_cur_half_dbm: i32,
    pub txpower_max_half_dbm: i32,
    pub dt_eht320_mcs13: i32,
}

pub fn parse_txpower_sku(text: &str) -> Vec<TxPowerSkuBand> {
    let mut out = Vec::new();
    for line in text.lines() {
        let kv = kv_map(line);
        let Some(band_s) = kv.get("band") else {
            continue;
        };
        let Ok(band) = band_s.parse::<u8>() else {
            continue;
        };
        out.push(TxPowerSkuBand {
            band,
            alpha2: kv.get("alpha2").copied().unwrap_or("").to_string(),
            region: kv.get("region").copied().unwrap_or("").to_string(),
            channel: kv.get("channel").and_then(|v| v.parse().ok()).unwrap_or(0),
            bw: kv.get("bw").copied().unwrap_or("none").to_string(),
            sku_limit_en: kv.get("sku_limit_en").copied() == Some("1"),
            sku_path_en: kv.get("sku_path_en").copied() == Some("1"),
            sku_bf_backoff: kv.get("sku_bf_backoff").copied() == Some("1"),
            txpower_cur_half_dbm: kv
                .get("txpower_cur_half_dbm")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            txpower_max_half_dbm: kv
                .get("txpower_max_half_dbm")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            dt_eht320_mcs13: kv
                .get("dt_eht320_mcs13")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        });
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuxRxBand {
    pub band: u8,
    pub eeprom_tx_path: u8,
    pub eeprom_rx_path: u8,
    pub efuse_tx_cap: u8,
    pub efuse_rx_cap: u8,
    pub has_aux_rx: bool,
    pub max_nss: u8,
    pub cur_nss: u8,
    pub tx_chainmask: String,
    pub rx_chainmask: String,
    pub aux_rx_active: bool,
}

pub fn parse_aux_rx(text: &str) -> Vec<AuxRxBand> {
    let mut out = Vec::new();
    for line in text.lines() {
        let kv = kv_map(line);
        let Some(band_s) = kv.get("band") else {
            continue;
        };
        let Ok(band) = band_s.parse::<u8>() else {
            continue;
        };
        out.push(AuxRxBand {
            band,
            eeprom_tx_path: kv.get("eeprom_tx_path").and_then(|v| v.parse().ok()).unwrap_or(0),
            eeprom_rx_path: kv.get("eeprom_rx_path").and_then(|v| v.parse().ok()).unwrap_or(0),
            efuse_tx_cap: kv.get("efuse_tx_cap").and_then(|v| v.parse().ok()).unwrap_or(0),
            efuse_rx_cap: kv.get("efuse_rx_cap").and_then(|v| v.parse().ok()).unwrap_or(0),
            has_aux_rx: kv.get("has_aux_rx").copied() == Some("1"),
            max_nss: kv.get("max_nss").and_then(|v| v.parse().ok()).unwrap_or(0),
            cur_nss: kv.get("cur_nss").and_then(|v| v.parse().ok()).unwrap_or(0),
            tx_chainmask: kv.get("tx_chainmask").copied().unwrap_or("0x0").to_string(),
            rx_chainmask: kv.get("rx_chainmask").copied().unwrap_or("0x0").to_string(),
            aux_rx_active: kv.get("aux_rx_active").copied() == Some("1"),
        });
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SrStatus {
    pub sr_scene_detect: Option<bool>,
    pub bands: Vec<String>,
}

pub fn parse_sr_status(text: &str) -> SrStatus {
    let mut out = SrStatus::default();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let kv = kv_map(t);
        if let Some(v) = kv.get("sr_scene_detect") {
            out.sr_scene_detect = Some(*v == "1" || v.eq_ignore_ascii_case("true") || *v == "Y");
        }
        if kv.contains_key("band") {
            out.bands.push(t.to_string());
        }
    }
    out
}

// --- Sysroot telemetry collection ---

#[derive(Debug, Clone, Default)]
pub struct RfTelemetry {
    pub tx_stats: Vec<TxStatsBand>,
    pub txpower_sku: Option<Vec<TxPowerSkuBand>>,
    pub aux_rx: Option<Vec<AuxRxBand>>,
    pub sr_status: Option<SrStatus>,
    pub implicit_txbf: Option<bool>,
    pub nohwcrypt: bool,
    pub thermals_mc: BTreeMap<String, i32>,
    pub nl: Nl80211Snapshot,
    pub nl_error: Option<String>,
}

fn parse_bool_param(s: &str) -> bool {
    matches!(s.trim(), "1" | "y" | "Y" | "true")
}

fn parse_mac_str(s: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        if p.len() != 2 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        mac[i] = u8::from_str_radix(p, 16).ok()?;
    }
    Some(mac)
}

/// Optional offline mock snapshot under `<sysroot>/mock/nl80211.txt` (never read in live mode).
fn load_mock_nl80211(sysroot: &str) -> Result<(Nl80211Snapshot, Option<String>), String> {
    let mut snap = Nl80211Snapshot::default();
    let Some(text) = read_safe_sys_file(sysroot, "/mock/nl80211.txt", MAX_SYS_READ_BYTES)? else {
        return Ok((snap, Some("mock nl80211 snapshot absent in sysroot".to_string())));
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let kv = kv_map(line);
        if line.starts_with("iface ") {
            let iftype = match kv.get("iftype").copied().unwrap_or("ap") {
                "ap" => NL80211_IFTYPE_AP,
                "station" => 2,
                "mesh_point" => 7,
                n => n.parse().unwrap_or(0),
            };
            let width = match kv.get("width").copied().unwrap_or("80") {
                "20noht" => 0,
                "20" => 1,
                "40" => 2,
                "80" => 3,
                "160" => 5,
                "320" => 13,
                n => n.parse().unwrap_or(0),
            };
            snap.interfaces.push(Nl80211Iface {
                ifindex: kv.get("ifindex").and_then(|v| v.parse().ok()).unwrap_or(1),
                ifname: kv.get("ifname").copied().unwrap_or("wlan0").to_string(),
                wiphy: kv.get("wiphy").and_then(|v| v.parse().ok()).unwrap_or(0),
                iftype,
                mac: kv.get("mac").and_then(|v| parse_mac_str(v)).unwrap_or([0; 6]),
                freq_mhz: kv.get("freq").and_then(|v| v.parse().ok()).unwrap_or(0),
                channel_width: width,
                center_freq1_mhz: kv.get("center1").and_then(|v| v.parse().ok()).unwrap_or(0),
                tx_power_mbm: kv.get("txpower_mbm").and_then(|v| v.parse().ok()),
            });
        } else if line.starts_with("sta ") {
            snap.stations.push(Nl80211Station {
                ifindex: kv.get("ifindex").and_then(|v| v.parse().ok()).unwrap_or(1),
                mac: kv.get("mac").and_then(|v| parse_mac_str(v)).unwrap_or([0; 6]),
                inactive_ms: kv.get("inactive_ms").and_then(|v| v.parse().ok()).unwrap_or(0),
                rx_bytes: kv.get("rx_bytes").and_then(|v| v.parse().ok()).unwrap_or(0),
                tx_bytes: kv.get("tx_bytes").and_then(|v| v.parse().ok()).unwrap_or(0),
                tx_packets: kv.get("tx_packets").and_then(|v| v.parse().ok()).unwrap_or(0),
                tx_retries: kv.get("tx_retries").and_then(|v| v.parse().ok()).unwrap_or(0),
                tx_failed: kv.get("tx_failed").and_then(|v| v.parse().ok()).unwrap_or(0),
                signal_dbm: kv.get("signal").and_then(|v| v.parse().ok()),
                signal_avg_dbm: kv.get("signal_avg").and_then(|v| v.parse().ok()),
                tx_bitrate_100kbps: kv.get("tx_rate").and_then(|v| v.parse().ok()).unwrap_or(0),
                rx_bitrate_100kbps: kv.get("rx_rate").and_then(|v| v.parse().ok()).unwrap_or(0),
                connected_time_s: kv.get("connected_s").and_then(|v| v.parse().ok()).unwrap_or(0),
            });
        } else if line.starts_with("survey ") {
            snap.surveys.push(Nl80211Survey {
                ifindex: kv.get("ifindex").and_then(|v| v.parse().ok()).unwrap_or(1),
                freq_mhz: kv.get("freq").and_then(|v| v.parse().ok()).unwrap_or(0),
                in_use: kv.get("in_use").copied() == Some("1"),
                noise_dbm: kv.get("noise").and_then(|v| v.parse().ok()),
                time_active_ms: kv.get("time").and_then(|v| v.parse().ok()).unwrap_or(0),
                time_busy_ms: kv.get("busy").and_then(|v| v.parse().ok()).unwrap_or(0),
                time_ext_busy_ms: kv.get("ext_busy").and_then(|v| v.parse().ok()).unwrap_or(0),
                time_rx_ms: kv.get("rx").and_then(|v| v.parse().ok()).unwrap_or(0),
                time_tx_ms: kv.get("tx").and_then(|v| v.parse().ok()).unwrap_or(0),
            });
        }
    }
    Ok((snap, None))
}

fn read_wifi_thermals(sysroot: &str) -> Result<BTreeMap<String, i32>, String> {
    let mut out = BTreeMap::new();
    let anchor = sysroot_anchor(sysroot);
    match xr_sys::verify_dir_no_symlinks(anchor, "sys/class/thermal") {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) if xr_sys::is_eloop(&e) => {
            return Err("symlink rejected: /sys/class/thermal".to_string());
        }
        Err(e) => return Err(format!("open /sys/class/thermal: {e}")),
    }
    let dir = sysroot_path(sysroot, "/sys/class/thermal");
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(out);
    };
    for (idx, ent) in entries.enumerate() {
        if idx >= 64 {
            break;
        }
        let Ok(ent) = ent else {
            continue;
        };
        let name = ent.file_name();
        let Some(name_s) = name.to_str() else {
            continue;
        };
        if !name_s.starts_with("thermal_zone") || !valid_ifname(name_s) {
            continue;
        }
        let Some(ty_raw) = read_sys_class_file(sysroot, "thermal", name_s, "type", 128)? else {
            continue;
        };
        let ty = ty_raw.trim();
        if !WIFI_THERMAL_TYPES.iter().any(|(k, _)| *k == ty) {
            continue;
        }
        if let Some(t_raw) = read_sys_class_file(sysroot, "thermal", name_s, "temp", 64)? {
            if let Ok(mc) = t_raw.trim().parse::<i32>() {
                out.insert(ty.to_string(), mc);
            }
        }
    }
    Ok(out)
}

pub fn collect_telemetry(sysroot: &str) -> Result<RfTelemetry, String> {
    let mut t = RfTelemetry::default();
    if let Some(s) = read_debugfs_node(sysroot, "phy0", "tx_stats")? {
        t.tx_stats = parse_tx_stats(&s);
    }
    t.txpower_sku = read_debugfs_node(sysroot, "phy0", "txpower_sku")?.map(|s| parse_txpower_sku(&s));
    t.aux_rx = read_debugfs_node(sysroot, "phy0", "aux_rx")?.map(|s| parse_aux_rx(&s));
    t.sr_status = read_debugfs_node(sysroot, "phy0", "sr_status")?.map(|s| parse_sr_status(&s));
    t.implicit_txbf =
        read_debugfs_node(sysroot, "phy0", "implicit_txbf")?.map(|s| parse_bool_param(&s));

    for path in [
        "/sys/module/mt76/parameters/nohwcrypt",
        "/sys/module/mt7996e/parameters/nohwcrypt",
    ] {
        if let Some(v) = read_safe_sys_file(sysroot, path, 32)? {
            if parse_bool_param(&v) {
                t.nohwcrypt = true;
            }
        }
    }
    t.thermals_mc = read_wifi_thermals(sysroot)?;

    if sysroot.is_empty() {
        match dump_snapshot() {
            Ok(snap) => t.nl = snap,
            Err(e) => t.nl_error = Some(e),
        }
    } else {
        let (snap, err) = load_mock_nl80211(sysroot)?;
        t.nl = snap;
        t.nl_error = err;
    }
    Ok(t)
}

// --- Diagnostics & Guard rules ---

#[derive(Debug, Clone, PartialEq)]
pub struct StaDiagnostic {
    pub mac: String,
    pub signal_avg_dbm: Option<i8>,
    pub tx_retry_pct: f64,
    pub tx_mbps: f64,
    pub rx_mbps: f64,
    pub asymmetry_score: u8,
    pub flagged: bool,
}

pub fn evaluate_sta_diagnostic(sta: &Nl80211Station) -> StaDiagnostic {
    let retry_pct = sta.tx_retry_pct();
    let tx_mbps = sta.tx_bitrate_mbps();
    let rx_mbps = sta.rx_bitrate_mbps();
    let mut score = 0.0f64;
    let mut flagged = false;

    if let Some(sig) = sta.signal_avg_dbm {
        if sig <= -74 {
            flagged = true;
            score += ((-74 - sig as i32) as f64 * 4.0 + 25.0).min(50.0);
        }
    }
    if retry_pct >= 20.0 {
        flagged = true;
        score += ((retry_pct - 20.0) + 25.0).min(35.0);
    }
    if tx_mbps > 0.0 && rx_mbps > 0.0 {
        let gap = tx_mbps.max(rx_mbps) / tx_mbps.min(rx_mbps).max(1.0);
        if gap >= 4.0 {
            flagged = true;
            score += ((gap - 4.0) * 5.0 + 15.0).min(30.0);
        }
    }
    StaDiagnostic {
        mac: format_mac(sta.mac),
        signal_avg_dbm: sta.signal_avg_dbm,
        tx_retry_pct: retry_pct,
        tx_mbps,
        rx_mbps,
        asymmetry_score: score.round().clamp(0.0, 100.0) as u8,
        flagged,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Advisory,
    Warn,
    Critical,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Advisory => "ADVISORY",
            Severity::Warn => "WARN",
            Severity::Critical => "CRITICAL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardFinding {
    pub rule: &'static str,
    pub severity: Severity,
    pub detail: String,
    pub recommendation: String,
}

pub fn evaluate_guard_rules(tel: &RfTelemetry) -> Vec<GuardFinding> {
    let mut findings = Vec::new();

    // Fail-closed telemetry availability gate (prevents silent green pass when nl80211 or debugfs is absent).
    if let Some(ref e) = tel.nl_error {
        findings.push(GuardFinding {
            rule: "G0_TELEMETRY_UNAVAILABLE",
            severity: Severity::Critical,
            detail: format!("nl80211 telemetry unavailable: {e}"),
            recommendation: "Restore nl80211/cfg80211 access or provide mock/nl80211.txt in sysroot".to_string(),
        });
    }
    if !tel.nl.station_dump_errors.is_empty() {
        findings.push(GuardFinding {
            rule: "G0_TELEMETRY_UNAVAILABLE",
            severity: Severity::Critical,
            detail: format!(
                "nl80211 GET_STATION dump failed: {}",
                tel.nl.station_dump_errors.join("; ")
            ),
            recommendation: "Investigate cfg80211 station dump error before trusting G5/idle state".to_string(),
        });
    }
    if !tel.nl.survey_dump_errors.is_empty() {
        findings.push(GuardFinding {
            rule: "G0_TELEMETRY_UNAVAILABLE",
            severity: Severity::Warn,
            detail: format!(
                "nl80211 GET_SURVEY dump failed: {}",
                tel.nl.survey_dump_errors.join("; ")
            ),
            recommendation: "Investigate cfg80211 survey dump error before trusting G6 congestion state".to_string(),
        });
    }
    if tel.tx_stats.is_empty()
        && tel.implicit_txbf.is_none()
        && tel.aux_rx.as_ref().is_none_or(|b| b.is_empty())
    {
        findings.push(GuardFinding {
            rule: "G0_TELEMETRY_UNAVAILABLE",
            severity: Severity::Warn,
            detail: "mt76 debugfs telemetry unavailable (tx_stats/implicit_txbf/aux_rx missing or empty)".to_string(),
            recommendation: "Verify debugfs mount at /sys/kernel/debug/ieee80211/phy0/mt76".to_string(),
        });
    }

    // G1_ZERO_TXPOWER
    for iface in &tel.nl.interfaces {
        if iface.iftype == NL80211_IFTYPE_AP && iface.tx_power_mbm == Some(0) {
            findings.push(GuardFinding {
                rule: "G1_ZERO_TXPOWER",
                severity: Severity::Critical,
                detail: format!("AP {} reports tx_power_mbm=0", iface.ifname),
                recommendation: "Run txpower auto refresh on affected radio".to_string(),
            });
        }
    }

    // G2_IMPLICIT_TXBF_OFF
    if let Some(false) = tel.implicit_txbf {
        findings.push(GuardFinding {
            rule: "G2_IMPLICIT_TXBF_OFF",
            severity: Severity::Warn,
            detail: "implicit_txbf is disabled (!= 1)".to_string(),
            recommendation: "Enable implicit_txbf=1 for legacy HT/IoT fallback (eBF stays primary)".to_string(),
        });
    }

    // G3_AUX_RX_FOLDED
    if let Some(ref bands) = tel.aux_rx {
        for b in bands {
            if b.has_aux_rx && (!b.aux_rx_active || b.cur_nss < b.max_nss) {
                findings.push(GuardFinding {
                    rule: "G3_AUX_RX_FOLDED",
                    severity: Severity::Warn,
                    detail: format!(
                        "band {} has_aux_rx=1 but aux_rx_active={} (cur_nss={} max_nss={})",
                        b.band, b.aux_rx_active as u8, b.cur_nss, b.max_nss
                    ),
                    recommendation: "6G 4T5R 5th RX chain deactivated by antenna folding; verify antenna_mask".to_string(),
                });
            }
        }
    }

    // G4_NOHWCRYPT_DEGRADED
    if tel.nohwcrypt {
        findings.push(GuardFinding {
            rule: "G4_NOHWCRYPT_DEGRADED",
            severity: Severity::Critical,
            detail: "nohwcrypt=1 detected on HL-01 no-CE SoC".to_string(),
            recommendation: "Restore nohwcrypt=0 to keep WPA3-SAE GCMP-256 hardware offload active".to_string(),
        });
    }

    // G5_EBF_EDGE_DROPOUT
    for sta in &tel.nl.stations {
        let retry = sta.tx_retry_pct();
        if let Some(sig) = sta.signal_avg_dbm {
            if sig <= -75 && retry >= 25.0 {
                findings.push(GuardFinding {
                    rule: "G5_EBF_EDGE_DROPOUT",
                    severity: Severity::Warn,
                    detail: format!(
                        "STA {} signal_avg={}dBm retry={:.1}%",
                        format_mac(sta.mac),
                        sig,
                        retry
                    ),
                    recommendation: "Check ndpa_rate=6M, narrow BW (EHT80/20), or wired Mesh AP placement".to_string(),
                });
            }
        }
    }

    // G6_CONGESTION_ADVISORY
    for sv in &tel.nl.surveys {
        if !sv.in_use || sv.time_active_ms == 0 {
            continue;
        }
        let busy = sv.busy_pct();
        let band = freq_to_band(sv.freq_mhz);
        if (band == "5g" || band == "6g") && busy >= 45.0 {
            findings.push(GuardFinding {
                rule: "G6_CONGESTION_ADVISORY",
                severity: Severity::Advisory,
                detail: format!("{band} {}MHz busy={busy:.1}%", sv.freq_mhz),
                recommendation: "Consider punct_acs_threshold=75 and OBSS-PD SR tuning".to_string(),
            });
        } else if band == "2.4g" && busy >= 50.0 {
            findings.push(GuardFinding {
                rule: "G6_CONGESTION_ADVISORY",
                severity: Severity::Advisory,
                detail: format!("2.4g {}MHz busy={busy:.1}%", sv.freq_mhz),
                recommendation: "Consider rts_threshold=512 and he_rts_threshold=512".to_string(),
            });
        }
    }

    // G7_RF_THERMAL
    for (zone, temp_mc) in &tel.thermals_mc {
        if *temp_mc >= 95_000 {
            findings.push(GuardFinding {
                rule: "G7_RF_THERMAL",
                severity: Severity::Critical,
                detail: format!("{zone} at {temp_mc}mC (>= 95000mC)"),
                recommendation: "Verify fan PWM cooling and reduce RF duty cycle immediately".to_string(),
            });
        } else if *temp_mc >= 85_000 {
            findings.push(GuardFinding {
                rule: "G7_RF_THERMAL",
                severity: Severity::Warn,
                detail: format!("{zone} at {temp_mc}mC (>= 85000mC)"),
                recommendation: "Inspect airflow and fan curve headroom".to_string(),
            });
        }
    }

    findings
}

fn guard_exit_code(findings: &[GuardFinding]) -> ExitCode {
    if findings
        .iter()
        .any(|f| matches!(f.severity, Severity::Warn | Severity::Critical))
    {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    }
}

// --- Pure-Rust RFC 1321 MD5 ---

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

pub fn md5_hex(input: &[u8]) -> String {
    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            let o = i * 4;
            m[i] = u32::from_le_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(MD5_S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    bytes_to_hex(&digest)
}

// --- Pure-Rust FIPS 180-4 SHA-256 ---

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256_hex(input: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a,
        0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            let o = i * 4;
            w[i] = u32::from_be_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut digest = [0u8; 32];
    for i in 0..8 {
        digest[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    bytes_to_hex(&digest)
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Exact OpenWrt `ap.uc` parity: `substr(md5(ssid + "\n"), 0, 4)`.
pub fn openwrt_mobility_domain(ssid: &str) -> String {
    let mut data = Vec::with_capacity(ssid.len() + 1);
    data.extend_from_slice(ssid.as_bytes());
    data.push(b'\n');
    md5_hex(&data)[..4].to_string()
}

pub fn derive_ft_peer_key(
    secret: &[u8],
    mobility_domain: &str,
    sorted_macs: &[String],
    mac_a: &str,
    mac_b: &str,
) -> String {
    let (lo, hi) = if mac_a <= mac_b {
        (mac_a, mac_b)
    } else {
        (mac_b, mac_a)
    };
    let mut buf = Vec::with_capacity(secret.len() + mobility_domain.len() + 128);
    buf.extend_from_slice(secret);
    buf.push(0);
    buf.extend_from_slice(mobility_domain.as_bytes());
    buf.push(0);
    buf.extend_from_slice(sorted_macs.join(",").as_bytes());
    buf.push(0);
    buf.extend_from_slice(lo.as_bytes());
    buf.push(b',');
    buf.extend_from_slice(hi.as_bytes());
    sha256_hex(&buf)
}

fn normalize_valid_mac(s: &str) -> Result<String, String> {
    let low = s.trim().to_ascii_lowercase();
    let mac = parse_mac_str(&low).ok_or_else(|| format!("invalid MAC address: {s}"))?;
    if mac == [0; 6] || mac == [0xff; 6] {
        return Err(format!("disallowed zero/broadcast MAC: {s}"));
    }
    Ok(format_mac(mac))
}

fn mac_compact(mac: &str) -> String {
    mac.replace(':', "")
}

// --- Lightweight zero-crate JSON object parser for NDJSON site survey ---

#[allow(dead_code)]
#[derive(Debug, Clone)]
enum JsonVal {
    Str(String),
    Num(f64),
    Bool(bool),
    Null,
}

fn parse_hex4(bytes: &[u8], idx: &mut usize) -> Result<u16, String> {
    let slice = bytes
        .get(*idx..*idx + 4)
        .ok_or_else(|| "truncated \\uXXXX escape".to_string())?;
    let s = std::str::from_utf8(slice).map_err(|_| "invalid \\uXXXX escape".to_string())?;
    let v = u16::from_str_radix(s, 16).map_err(|_| "invalid \\uXXXX hex digit".to_string())?;
    *idx += 4;
    Ok(v)
}

fn parse_json_object(line: &str) -> Result<BTreeMap<String, JsonVal>, String> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let skip_ws = |idx: &mut usize| {
        while *idx < bytes.len() && bytes[*idx].is_ascii_whitespace() {
            *idx += 1;
        }
    };
    let parse_str = |idx: &mut usize| -> Result<String, String> {
        if *idx >= bytes.len() || bytes[*idx] != b'"' {
            return Err("expected '\"'".to_string());
        }
        *idx += 1;
        let mut s = String::new();
        while *idx < bytes.len() {
            let b = bytes[*idx];
            *idx += 1;
            if b == b'"' {
                return Ok(s);
            }
            if b == b'\\' {
                if *idx >= bytes.len() {
                    return Err("truncated JSON escape".to_string());
                }
                let esc = bytes[*idx];
                *idx += 1;
                match esc {
                    b'"' => s.push('"'),
                    b'\\' => s.push('\\'),
                    b'/' => s.push('/'),
                    b'b' => s.push('\u{0008}'),
                    b'f' => s.push('\u{000c}'),
                    b'n' => s.push('\n'),
                    b'r' => s.push('\r'),
                    b't' => s.push('\t'),
                    b'u' => {
                        let code = parse_hex4(bytes, idx)?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if bytes.get(*idx..*idx + 2) != Some(b"\\u") {
                                return Err("unpaired UTF-16 high surrogate".to_string());
                            }
                            *idx += 2;
                            let low = parse_hex4(bytes, idx)?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid UTF-16 low surrogate".to_string());
                            }
                            let cp = 0x1_0000
                                + (((code - 0xD800) as u32) << 10)
                                + ((low - 0xDC00) as u32);
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| "invalid Unicode scalar value".to_string())?;
                            s.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err("unpaired UTF-16 low surrogate".to_string());
                        } else {
                            let ch = char::from_u32(code as u32)
                                .ok_or_else(|| "invalid Unicode scalar value".to_string())?;
                            s.push(ch);
                        }
                    }
                    _ => return Err("unsupported JSON escape".to_string()),
                }
            } else if b < 0x80 {
                s.push(b as char);
            } else {
                // Collect remaining UTF-8 sequence starting at idx - 1.
                let start = *idx - 1;
                let rest = &line[start..];
                let ch = rest.chars().next().ok_or("invalid UTF-8 in JSON string")?;
                s.push(ch);
                *idx = start + ch.len_utf8();
            }
        }
        Err("unterminated JSON string".to_string())
    };

    skip_ws(&mut i);
    if i >= bytes.len() || bytes[i] != b'{' {
        return Err("expected '{'".to_string());
    }
    i += 1;
    let mut map = BTreeMap::new();
    skip_ws(&mut i);
    if i < bytes.len() && bytes[i] == b'}' {
        return Ok(map);
    }
    loop {
        skip_ws(&mut i);
        let key = parse_str(&mut i)?;
        skip_ws(&mut i);
        if i >= bytes.len() || bytes[i] != b':' {
            return Err("expected ':'".to_string());
        }
        i += 1;
        skip_ws(&mut i);
        if i >= bytes.len() {
            return Err("truncated JSON value".to_string());
        }
        let val = match bytes[i] {
            b'"' => JsonVal::Str(parse_str(&mut i)?),
            b't' if line[i..].starts_with("true") => {
                i += 4;
                JsonVal::Bool(true)
            }
            b'f' if line[i..].starts_with("false") => {
                i += 5;
                JsonVal::Bool(false)
            }
            b'n' if line[i..].starts_with("null") => {
                i += 4;
                JsonVal::Null
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                while i < bytes.len()
                    && matches!(bytes[i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    i += 1;
                }
                let n = line[start..i]
                    .parse::<f64>()
                    .map_err(|_| format!("invalid JSON number: {}", &line[start..i]))?;
                if !n.is_finite() {
                    return Err("non-finite JSON number".to_string());
                }
                JsonVal::Num(n)
            }
            _ => return Err("unsupported JSON value type".to_string()),
        };
        map.insert(key, val);
        skip_ws(&mut i);
        if i >= bytes.len() {
            return Err("unterminated JSON object".to_string());
        }
        match bytes[i] {
            b',' => i += 1,
            b'}' => return Ok(map),
            _ => return Err("expected ',' or '}'".to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SurveySample {
    pub room: String,
    pub band: String,
    pub rssi_dbm: f64,
    pub noise_dbm: f64,
    pub dl_mbps: f64,
    pub ul_mbps: f64,
    pub tx_retry_pct: f64,
    pub ebf_ratio: f64,
    pub distance_m: f64,
}

#[derive(Debug, Clone)]
pub struct RoomAnalysis {
    pub room: String,
    pub band: String,
    pub rssi_dbm: f64,
    pub snr_db: f64,
    pub wall_loss_est_db: f64,
    pub asymmetry_index: f64,
    pub grade: &'static str,
    pub recommended_band: &'static str,
    pub tx_retry_pct: f64,
    pub ebf_ratio: f64,
}

fn get_str(m: &BTreeMap<String, JsonVal>, k: &str) -> Result<String, String> {
    match m.get(k) {
        Some(JsonVal::Str(s)) => Ok(s.clone()),
        _ => Err(format!("missing string field '{k}'")),
    }
}

fn get_num(m: &BTreeMap<String, JsonVal>, k: &str) -> Result<f64, String> {
    match m.get(k) {
        Some(JsonVal::Num(n)) => Ok(*n),
        _ => Err(format!("missing numeric field '{k}'")),
    }
}

pub fn parse_survey_ndjson(text: &str) -> Result<Vec<SurveySample>, String> {
    let mut out = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let m = parse_json_object(line)
            .map_err(|e| format!("NDJSON line {}: {e}", idx + 1))?;
        out.push(SurveySample {
            room: get_str(&m, "room").map_err(|e| format!("line {}: {e}", idx + 1))?,
            band: get_str(&m, "band").map_err(|e| format!("line {}: {e}", idx + 1))?,
            rssi_dbm: get_num(&m, "rssi_dbm").map_err(|e| format!("line {}: {e}", idx + 1))?,
            noise_dbm: get_num(&m, "noise_dbm").map_err(|e| format!("line {}: {e}", idx + 1))?,
            dl_mbps: get_num(&m, "dl_mbps").map_err(|e| format!("line {}: {e}", idx + 1))?,
            ul_mbps: get_num(&m, "ul_mbps").map_err(|e| format!("line {}: {e}", idx + 1))?,
            tx_retry_pct: get_num(&m, "tx_retry_pct")
                .map_err(|e| format!("line {}: {e}", idx + 1))?,
            ebf_ratio: get_num(&m, "ebf_ratio").map_err(|e| format!("line {}: {e}", idx + 1))?,
            distance_m: get_num(&m, "distance_m")
                .map_err(|e| format!("line {}: {e}", idx + 1))?
                .max(0.5),
        });
    }
    if out.is_empty() {
        return Err("survey input contains no records".to_string());
    }
    Ok(out)
}

fn band_center_and_eirp(band: &str) -> (f64, f64) {
    let b = band.to_ascii_lowercase();
    if b.starts_with('6') {
        (6135.0, 27.0)
    } else if b.starts_with('5') {
        (5180.0, 30.0)
    } else {
        (2437.0, 20.0)
    }
}

pub fn analyze_survey_samples(samples: &[SurveySample]) -> (Vec<RoomAnalysis>, Vec<String>, &'static str) {
    let mut rooms = Vec::new();
    let mut weak = Vec::new();
    for s in samples {
        let snr = s.rssi_dbm - s.noise_dbm;
        let (freq_mhz, nom_eirp) = band_center_and_eirp(&s.band);
        let fspl = 20.0 * s.distance_m.log10() + 20.0 * freq_mhz.log10() - 27.55;
        let wall_loss = ((nom_eirp - s.rssi_dbm) - fspl).max(0.0);
        let asym = s.dl_mbps / s.ul_mbps.max(0.1);
        let grade = if s.rssi_dbm >= -60.0 && snr >= 30.0 && s.tx_retry_pct < 10.0 {
            "EXCELLENT"
        } else if s.rssi_dbm >= -70.0 && snr >= 20.0 && s.tx_retry_pct < 20.0 {
            "GOOD"
        } else if s.rssi_dbm >= -80.0 && snr >= 10.0 {
            "EDGE"
        } else {
            "DEADZONE"
        };
        let is_6g = s.band.starts_with('6');
        let recommended_band = if grade == "DEADZONE" {
            "2.4G EHT20"
        } else if is_6g && s.rssi_dbm >= -64.0 && snr >= 28.0 && s.tx_retry_pct < 15.0 {
            "6G EHT320"
        } else if s.rssi_dbm >= -72.0 && snr >= 20.0 {
            "5G ch36 EHT80"
        } else {
            "2.4G EHT20"
        };
        if matches!(grade, "EDGE" | "DEADZONE") {
            weak.push(s.room.clone());
        }
        rooms.push(RoomAnalysis {
            room: s.room.clone(),
            band: s.band.clone(),
            rssi_dbm: s.rssi_dbm,
            snr_db: snr,
            wall_loss_est_db: wall_loss,
            asymmetry_index: asym,
            grade,
            recommended_band,
            tx_retry_pct: s.tx_retry_pct,
            ebf_ratio: s.ebf_ratio,
        });
    }
    let verdict = if weak.is_empty() {
        "NO_SECONDARY_AP_NEEDED"
    } else {
        "ADD_WIRED_10G_MESH_AP"
    };
    (rooms, weak, verdict)
}

// --- Subcommand implementations ---

fn take_opt_val(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    let next = args
        .get(*idx + 1)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    *idx += 1;
    Ok(next.clone())
}

fn format_status(tel: &RfTelemetry, json: bool) -> String {
    let sta_diags: Vec<StaDiagnostic> = tel.nl.stations.iter().map(evaluate_sta_diagnostic).collect();
    if json {
        let mut s = String::from("{");
        s.push_str(&format!(
            "\"implicit_txbf\":{},\"nohwcrypt\":{},",
            tel.implicit_txbf
                .map_or("null".to_string(), |b| b.to_string()),
            tel.nohwcrypt
        ));
        if let Some(ref e) = tel.nl_error {
            s.push_str(&format!("\"nl80211_error\":\"{}\",", json_escape(e)));
        }
        if !tel.nl.station_dump_errors.is_empty() {
            let errs: Vec<String> = tel
                .nl
                .station_dump_errors
                .iter()
                .map(|x| format!("\"{}\"", json_escape(x)))
                .collect();
            s.push_str(&format!("\"station_dump_errors\":[{}],", errs.join(",")));
        }
        if !tel.nl.survey_dump_errors.is_empty() {
            let errs: Vec<String> = tel
                .nl
                .survey_dump_errors
                .iter()
                .map(|x| format!("\"{}\"", json_escape(x)))
                .collect();
            s.push_str(&format!("\"survey_dump_errors\":[{}],", errs.join(",")));
        }
        s.push_str("\"tx_stats\":[");
        for (i, b) in tel.tx_stats.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "{{\"band\":{},\"ibf\":{},\"ebf\":{},\"ebf_ratio\":{:.4},\"fb_all\":{},\"fb_eht\":{},\"fb_he\":{},\"fb_vht\":{},\"fb_ht\":{},\"mu_bf\":{}}}",
                b.band, b.ibf, b.ebf, b.ebf_ratio(), b.fb_all, b.fb_eht, b.fb_he, b.fb_vht, b.fb_ht, b.mu_bf
            ));
        }
        s.push_str("],\"txpower_sku\":");
        if let Some(ref sku) = tel.txpower_sku {
            s.push('[');
            for (i, b) in sku.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&format!(
                    "{{\"band\":{},\"alpha2\":\"{}\",\"region\":\"{}\",\"channel\":{},\"bw\":\"{}\",\"sku_limit_en\":{},\"sku_path_en\":{},\"sku_bf_backoff\":{},\"txpower_cur_half_dbm\":{},\"txpower_max_half_dbm\":{},\"dt_eht320_mcs13\":{}}}",
                    b.band, json_escape(&b.alpha2), json_escape(&b.region), b.channel, json_escape(&b.bw),
                    b.sku_limit_en, b.sku_path_en, b.sku_bf_backoff, b.txpower_cur_half_dbm, b.txpower_max_half_dbm, b.dt_eht320_mcs13
                ));
            }
            s.push(']');
        } else {
            s.push_str("null");
        }
        s.push_str(",\"aux_rx\":");
        if let Some(ref aux) = tel.aux_rx {
            s.push('[');
            for (i, b) in aux.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&format!(
                    "{{\"band\":{},\"eeprom_tx_path\":{},\"eeprom_rx_path\":{},\"efuse_tx_cap\":{},\"efuse_rx_cap\":{},\"has_aux_rx\":{},\"max_nss\":{},\"cur_nss\":{},\"tx_chainmask\":\"{}\",\"rx_chainmask\":\"{}\",\"aux_rx_active\":{}}}",
                    b.band, b.eeprom_tx_path, b.eeprom_rx_path, b.efuse_tx_cap, b.efuse_rx_cap,
                    b.has_aux_rx, b.max_nss, b.cur_nss, json_escape(&b.tx_chainmask), json_escape(&b.rx_chainmask), b.aux_rx_active
                ));
            }
            s.push(']');
        } else {
            s.push_str("null");
        }
        s.push_str(",\"sr_status\":");
        if let Some(ref sr) = tel.sr_status {
            let sd = sr
                .sr_scene_detect
                .map_or("null".to_string(), |v| v.to_string());
            let bs: Vec<String> = sr.bands.iter().map(|x| format!("\"{}\"", json_escape(x))).collect();
            s.push_str(&format!("{{\"sr_scene_detect\":{sd},\"bands\":[{}]}}", bs.join(",")));
        } else {
            s.push_str("null");
        }
        s.push_str(",\"thermals_mc\":{");
        for (i, (k, v)) in tel.thermals_mc.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!("\"{}\":{v}", json_escape(k)));
        }
        s.push_str("},\"interfaces\":[");
        for (i, iface) in tel.nl.interfaces.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let txp = iface
                .tx_power_mbm
                .map_or("null".to_string(), |v| v.to_string());
            s.push_str(&format!(
                "{{\"ifindex\":{},\"ifname\":\"{}\",\"iftype\":\"{}\",\"band\":\"{}\",\"freq_mhz\":{},\"width_mhz\":{},\"tx_power_mbm\":{txp}}}",
                iface.ifindex, json_escape(&iface.ifname), iface.iftype_name(), iface.band_name(), iface.freq_mhz, iface.width_mhz()
            ));
        }
        s.push_str("],\"surveys\":[");
        for (i, sv) in tel.nl.surveys.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let noise = sv.noise_dbm.map_or("null".to_string(), |v| v.to_string());
            s.push_str(&format!(
                "{{\"freq_mhz\":{},\"in_use\":{},\"noise_dbm\":{noise},\"busy_pct\":{:.2}}}",
                sv.freq_mhz, sv.in_use, sv.busy_pct()
            ));
        }
        s.push_str("],\"stations\":[");
        for (i, st) in sta_diags.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            let sig = st.signal_avg_dbm.map_or("null".to_string(), |v| v.to_string());
            s.push_str(&format!(
                "{{\"mac\":\"{}\",\"signal_avg_dbm\":{sig},\"tx_retry_pct\":{:.2},\"tx_mbps\":{:.1},\"rx_mbps\":{:.1},\"asymmetry_score\":{},\"flagged\":{}}}",
                st.mac, st.tx_retry_pct, st.tx_mbps, st.rx_mbps, st.asymmetry_score, st.flagged
            ));
        }
        s.push_str("]}");
        return s;
    }

    let mut out = String::from("xr-wifi-rf status\n");
    out.push_str(&format!(
        "  implicit_txbf: {}  nohwcrypt: {}\n",
        tel.implicit_txbf.map_or("n/a", |b| if b { "1" } else { "0" }),
        if tel.nohwcrypt { "1 (DEGRADED)" } else { "0" }
    ));
    for b in &tel.tx_stats {
        out.push_str(&format!(
            "  band {} txbf: iBF={} eBF={} eBF_ratio={:.2} fb(all/EHT/HE/VHT/HT)={}/{}/{}/{}/{} mu_bf={}\n",
            b.band, b.ibf, b.ebf, b.ebf_ratio(), b.fb_all, b.fb_eht, b.fb_he, b.fb_vht, b.fb_ht, b.mu_bf
        ));
    }
    if let Some(ref sku) = tel.txpower_sku {
        for b in sku {
            out.push_str(&format!(
                "  band {} sku: alpha2={} reg={} ch={} bw={} cur={:.1}dBm max={:.1}dBm bf_backoff={} eht320_mcs13={}\n",
                b.band, b.alpha2, b.region, b.channel, b.bw,
                b.txpower_cur_half_dbm as f64 / 2.0, b.txpower_max_half_dbm as f64 / 2.0,
                b.sku_bf_backoff as u8, b.dt_eht320_mcs13
            ));
        }
    }
    if let Some(ref aux) = tel.aux_rx {
        for b in aux {
            out.push_str(&format!(
                "  band {} aux_rx: has_aux_rx={} active={} nss={}/{} efuse_tx/rx={}/{} mask={}/{}\n",
                b.band, b.has_aux_rx as u8, b.aux_rx_active as u8, b.cur_nss, b.max_nss,
                b.efuse_tx_cap, b.efuse_rx_cap, b.tx_chainmask, b.rx_chainmask
            ));
        }
    }
    for (k, v) in &tel.thermals_mc {
        out.push_str(&format!("  thermal {k}: {:.1}C\n", *v as f64 / 1000.0));
    }
    for sv in &tel.nl.surveys {
        if sv.in_use {
            out.push_str(&format!(
                "  survey {}MHz in_use: busy={:.1}% noise={}\n",
                sv.freq_mhz,
                sv.busy_pct(),
                sv.noise_dbm.map_or("n/a".to_string(), |n| format!("{n}dBm"))
            ));
        }
    }
    for st in &sta_diags {
        out.push_str(&format!(
            "  sta {}: sig={} retry={:.1}% dl/ul={:.1}/{:.1}Mbps asym={} flagged={}\n",
            st.mac,
            st.signal_avg_dbm.map_or("n/a".to_string(), |v| format!("{v}dBm")),
            st.tx_retry_pct, st.tx_mbps, st.rx_mbps, st.asymmetry_score, st.flagged
        ));
    }
    if let Some(ref e) = tel.nl_error {
        out.push_str(&format!("  nl80211: unavailable ({e})\n"));
    }
    out.trim_end().to_string()
}

fn format_guard(findings: &[GuardFinding], json: bool) -> String {
    let healthy = !findings
        .iter()
        .any(|f| matches!(f.severity, Severity::Warn | Severity::Critical));
    if json {
        let mut s = format!("{{\"healthy\":{healthy},\"findings\":[");
        for (i, f) in findings.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "{{\"rule\":\"{}\",\"severity\":\"{}\",\"detail\":\"{}\",\"recommendation\":\"{}\"}}",
                f.rule, f.severity.as_str(), json_escape(&f.detail), json_escape(&f.recommendation)
            ));
        }
        s.push_str("]}");
        return s;
    }
    if findings.is_empty() {
        return "xr-wifi-rf guard: OK (0 findings)".to_string();
    }
    let mut out = format!(
        "xr-wifi-rf guard: {} ({} findings)\n",
        if healthy { "ADVISORY" } else { "DEGRADED" },
        findings.len()
    );
    for f in findings {
        out.push_str(&format!(
            "  [{}] {}: {} -> {}\n",
            f.severity.as_str(), f.rule, f.detail, f.recommendation
        ));
    }
    out.trim_end().to_string()
}

fn cmd_status(args: &[String]) -> Result<ExitCode, String> {
    let mut json = false;
    let mut sysroot = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json = true,
            "--sysroot" => sysroot = take_opt_val(args, &mut i, "--sysroot")?,
            other => {
                return Err(format!(
                    "unknown status option: {}",
                    redact_flag_name(other)
                ));
            }
        }
        i += 1;
    }
    let tel = collect_telemetry(&sysroot)?;
    println!("{}", format_status(&tel, json));
    Ok(ExitCode::SUCCESS)
}

fn validate_guard_interval(interval: u64) -> Result<(), String> {
    if interval < MIN_GUARD_INTERVAL_SEC {
        return Err(format!(
            "--interval must be >= {MIN_GUARD_INTERVAL_SEC}s (prevents M08-E2 observer interference)"
        ));
    }
    if interval > MAX_GUARD_INTERVAL_SEC {
        return Err(format!(
            "--interval must be <= {MAX_GUARD_INTERVAL_SEC}s"
        ));
    }
    Ok(())
}

fn cmd_guard(args: &[String]) -> Result<ExitCode, String> {
    let mut json = false;
    let mut watch = false;
    let mut interval = DEFAULT_GUARD_INTERVAL_SEC;
    let mut max_cycles: Option<u64> = None;
    let mut sysroot = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json = true,
            "--once" => watch = false,
            "--watch" => watch = true,
            "--interval" => {
                let v = take_opt_val(args, &mut i, "--interval")?;
                interval = v.parse::<u64>().map_err(|_| format!("invalid --interval: {v}"))?;
            }
            "--max-cycles" => {
                let v = take_opt_val(args, &mut i, "--max-cycles")?;
                max_cycles = Some(v.parse::<u64>().map_err(|_| format!("invalid --max-cycles: {v}"))?);
            }
            "--sysroot" => sysroot = take_opt_val(args, &mut i, "--sysroot")?,
            other => {
                return Err(format!(
                    "unknown guard option: {}",
                    redact_flag_name(other)
                ));
            }
        }
        i += 1;
    }
    validate_guard_interval(interval)?;
    if !watch {
        let tel = collect_telemetry(&sysroot)?;
        let findings = evaluate_guard_rules(&tel);
        println!("{}", format_guard(&findings, json));
        return Ok(guard_exit_code(&findings));
    }

    xr_sys::install_term_handler();
    let sleep_dur = Duration::from_secs(interval);
    let mut cycle = 0u64;
    let mut last_code = ExitCode::SUCCESS;
    loop {
        if xr_sys::term_requested() {
            break;
        }
        cycle += 1;
        let tel = collect_telemetry(&sysroot)?;
        let findings = evaluate_guard_rules(&tel);
        println!("{}", format_guard(&findings, json));
        last_code = guard_exit_code(&findings);
        if max_cycles.is_some_and(|max| max > 0 && cycle >= max) {
            break;
        }
        let Some(deadline) = Instant::now().checked_add(sleep_dur) else {
            break;
        };
        while !xr_sys::term_requested() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let step = deadline.saturating_duration_since(now).min(Duration::from_millis(250));
            thread::sleep(step);
        }
    }
    Ok(last_code)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BfrpHookTelemetry {
    pub active_stas: usize,
    pub fb_all: u64,
    pub fb_eht: u64,
    pub fb_he: u64,
    pub fb_vht: u64,
    pub fb_ht: u64,
    pub aux_rx_known: bool,
    pub telemetry_ok: bool,
    pub nl80211_error: Option<String>,
    pub has_aux_rx_any: bool,
    pub aux_rx_active_all: bool,
    pub aux_rx_fold_safe: bool,
    pub tidal_sleep_eligible: bool,
}

pub fn compute_bfrp_hook(tel: &RfTelemetry) -> BfrpHookTelemetry {
    let active_stas = tel.nl.stations.len();
    let mut fb_all = 0u64;
    let mut fb_eht = 0u64;
    let mut fb_he = 0u64;
    let mut fb_vht = 0u64;
    let mut fb_ht = 0u64;
    for b in &tel.tx_stats {
        fb_all = fb_all.saturating_add(b.fb_all);
        fb_eht = fb_eht.saturating_add(b.fb_eht);
        fb_he = fb_he.saturating_add(b.fb_he);
        fb_vht = fb_vht.saturating_add(b.fb_vht);
        fb_ht = fb_ht.saturating_add(b.fb_ht);
    }
    let aux_rx_known = tel.aux_rx.as_ref().is_some_and(|bands| !bands.is_empty());
    let aux_with_flag: Vec<&AuxRxBand> = tel
        .aux_rx
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|b| b.has_aux_rx)
        .collect();
    let has_aux_rx_any = !aux_with_flag.is_empty();
    let aux_rx_active_all =
        aux_rx_known && has_aux_rx_any && aux_with_flag.iter().all(|b| b.aux_rx_active);
    let combined_nl_error = match (&tel.nl_error, tel.nl.station_dump_errors.is_empty()) {
        (Some(e), true) => Some(e.clone()),
        (Some(e), false) => Some(format!(
            "{e}; GET_STATION: {}",
            tel.nl.station_dump_errors.join("; ")
        )),
        (None, false) => Some(format!(
            "GET_STATION failed: {}",
            tel.nl.station_dump_errors.join("; ")
        )),
        (None, true) => None,
    };
    let telemetry_ok = combined_nl_error.is_none() && aux_rx_known;
    // Fail CLOSED: never claim fold-safe or tidal-sleep eligible if telemetry is missing or any STA is active.
    let aux_rx_fold_safe = telemetry_ok && (!has_aux_rx_any || active_stas == 0);
    let tidal_sleep_eligible = telemetry_ok && active_stas == 0 && aux_rx_fold_safe;
    BfrpHookTelemetry {
        active_stas,
        fb_all,
        fb_eht,
        fb_he,
        fb_vht,
        fb_ht,
        aux_rx_known,
        telemetry_ok,
        nl80211_error: combined_nl_error,
        has_aux_rx_any,
        aux_rx_active_all,
        aux_rx_fold_safe,
        tidal_sleep_eligible,
    }
}

fn cmd_bfrp_hook(args: &[String]) -> Result<ExitCode, String> {
    let mut json = false;
    let mut sysroot = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json = true,
            "--sysroot" => sysroot = take_opt_val(args, &mut i, "--sysroot")?,
            other => {
                return Err(format!(
                    "unknown bfrp-hook option: {}",
                    redact_flag_name(other)
                ));
            }
        }
        i += 1;
    }
    let tel = collect_telemetry(&sysroot)?;
    let hook = compute_bfrp_hook(&tel);
    if json {
        let nl_err = hook
            .nl80211_error
            .as_deref()
            .map_or("null".to_string(), |s| format!("\"{}\"", json_escape(s)));
        println!(
            "{{\"readonly\":true,\"moti_d36_1\":true,\"telemetry_ok\":{},\"aux_rx_known\":{},\"nl80211_error\":{nl_err},\"active_stas\":{},\"cbf_feedback\":{{\"all\":{},\"eht\":{},\"he\":{},\"vht\":{},\"ht\":{}}},\"has_aux_rx\":{},\"aux_rx_active\":{},\"aux_rx_fold_safe\":{},\"tidal_sleep_eligible\":{}}}",
            hook.telemetry_ok, hook.aux_rx_known, hook.active_stas, hook.fb_all, hook.fb_eht, hook.fb_he, hook.fb_vht, hook.fb_ht,
            hook.has_aux_rx_any, hook.aux_rx_active_all, hook.aux_rx_fold_safe, hook.tidal_sleep_eligible
        );
    } else {
        println!(
            "xr-wifi-rf bfrp-hook (read-only): telemetry_ok={} aux_rx_known={} active_stas={} cbf(all/EHT/HE/VHT)={}/{}/{}/{} has_aux_rx={} aux_rx_active={} aux_rx_fold_safe={} tidal_sleep_eligible={}",
            hook.telemetry_ok, hook.aux_rx_known, hook.active_stas, hook.fb_all, hook.fb_eht, hook.fb_he, hook.fb_vht,
            hook.has_aux_rx_any, hook.aux_rx_active_all, hook.aux_rx_fold_safe, hook.tidal_sleep_eligible
        );
    }
    if hook.telemetry_ok {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(2))
    }
}

fn read_backhaul_state(sysroot: &str, iface: &str) -> Result<(Option<u32>, String, bool), String> {
    if !valid_ifname(iface) {
        return Err(format!("invalid --backhaul-if: {iface}"));
    }
    let carrier = read_sys_class_file(sysroot, "net", iface, "carrier", 32)?
        .and_then(|s| s.trim().parse::<u32>().ok());
    let speed = read_sys_class_file(sysroot, "net", iface, "speed", 32)?
        .and_then(|s| s.trim().parse::<u32>().ok());
    let operstate = read_sys_class_file(sysroot, "net", iface, "operstate", 32)?
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let ready = carrier == Some(1) && operstate == "up" && speed.unwrap_or(0) >= 1_000;
    Ok((speed, operstate, ready))
}

fn cmd_mesh_sync(args: &[String]) -> Result<ExitCode, String> {
    let mut role = String::new();
    let mut ssid = String::new();
    let mut secret_file = String::new();
    let mut macs_raw = String::new();
    let mut local_mac_opt: Option<String> = None;
    let mut backhaul_if = "lan2".to_string();
    let mut r0_lifetime = DEFAULT_R0_KEY_LIFETIME_SEC;
    let mut format = "uci".to_string();
    let mut sysroot = String::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--secret-file" => secret_file = take_opt_val(args, &mut i, "--secret-file")?,
            s if s == "--secret" || s.starts_with("--secret=") => {
                return Err("--secret on CLI argv is forbidden; use --secret-file <path> or --secret-file -".to_string());
            }
            "--role" => role = take_opt_val(args, &mut i, "--role")?,
            "--ssid" => ssid = take_opt_val(args, &mut i, "--ssid")?,
            "--macs" => macs_raw = take_opt_val(args, &mut i, "--macs")?,
            "--local-mac" => local_mac_opt = Some(take_opt_val(args, &mut i, "--local-mac")?),
            "--backhaul-if" => backhaul_if = take_opt_val(args, &mut i, "--backhaul-if")?,
            "--r0-lifetime" => {
                let v = take_opt_val(args, &mut i, "--r0-lifetime")?;
                r0_lifetime = v
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --r0-lifetime: {v}"))?;
                if r0_lifetime == 0 {
                    return Err("--r0-lifetime must be > 0".to_string());
                }
            }
            "--format" => format = take_opt_val(args, &mut i, "--format")?,
            "--sysroot" => sysroot = take_opt_val(args, &mut i, "--sysroot")?,
            other => {
                return Err(format!(
                    "unknown mesh-sync option: {}",
                    redact_flag_name(other)
                ));
            }
        }
        i += 1;
    }

    if role != "root" && role != "node" {
        return Err("--role must be 'root' or 'node'".to_string());
    }
    if ssid.is_empty() || ssid.len() > 32 || ssid.contains('\n') || ssid.contains('\'') {
        return Err("invalid --ssid (must be 1..=32 bytes without newline or single quote)".to_string());
    }
    if secret_file.is_empty() {
        return Err("--secret-file is required".to_string());
    }
    if format != "uci" && format != "json" {
        return Err("--format must be 'uci' or 'json'".to_string());
    }

    let mut macs = Vec::new();
    for tok in macs_raw.split(',') {
        if tok.trim().is_empty() {
            continue;
        }
        let m = normalize_valid_mac(tok)?;
        if macs.contains(&m) {
            return Err(format!("duplicate MAC in --macs: {m}"));
        }
        macs.push(m);
    }
    if macs.is_empty() {
        return Err("--macs must contain at least one valid MAC address".to_string());
    }
    let local_mac = match local_mac_opt {
        Some(ref lm) => {
            let n = normalize_valid_mac(lm)?;
            if !macs.contains(&n) {
                return Err(format!("--local-mac {n} must be present in --macs"));
            }
            n
        }
        None => {
            if role == "node" && macs.len() >= 2 {
                macs[1].clone()
            } else {
                macs[0].clone()
            }
        }
    };
    let mut sorted_macs = macs;
    sorted_macs.sort();

    let secret = read_secret_source(&secret_file)?;
    let mobility_domain = openwrt_mobility_domain(&ssid);
    let r1_key_holder = mac_compact(&local_mac);
    let (link_mbps, operstate, backhaul_ready) = read_backhaul_state(&sysroot, &backhaul_if)?;

    let mut r0kh = Vec::with_capacity(sorted_macs.len());
    let mut r1kh = Vec::with_capacity(sorted_macs.len());
    for peer in &sorted_macs {
        let key = derive_ft_peer_key(&secret, &mobility_domain, &sorted_macs, &local_mac, peer);
        r0kh.push(format!("{peer},{},{key}", mac_compact(peer)));
        r1kh.push(format!("{peer},{peer},{key}"));
    }
    drop(secret);

    if format == "json" {
        let mbps_json = link_mbps.map_or("null".to_string(), |v| v.to_string());
        let r0_json: Vec<String> = r0kh.iter().map(|x| format!("\"{x}\"")).collect();
        let r1_json: Vec<String> = r1kh.iter().map(|x| format!("\"{x}\"")).collect();
        println!(
            "{{\"role\":\"{role}\",\"ssid\":\"{}\",\"ieee80211r\":\"1\",\"mobility_domain\":\"{mobility_domain}\",\"ft_over_ds\":\"0\",\"ft_r0_key_lifetime\":{r0_lifetime},\"pmk_r1_push\":\"1\",\"ft_psk_generate_local\":\"0\",\"mbo\":\"1\",\"rnr\":\"1\",\"r1_key_holder\":\"{r1_key_holder}\",\"nasid\":\"{r1_key_holder}\",\"backhaul_if\":\"{}\",\"backhaul_operstate\":\"{}\",\"backhaul_link_mbps\":{mbps_json},\"backhaul_ready\":{backhaul_ready},\"r0kh\":[{}],\"r1kh\":[{}]}}",
            json_escape(&ssid), json_escape(&backhaul_if), json_escape(&operstate),
            r0_json.join(","), r1_json.join(",")
        );
    } else {
        println!("# xr-wifi-rf mesh-sync role={role} backhaul_if={backhaul_if} backhaul_link_mbps={} backhaul_ready={backhaul_ready}",
            link_mbps.map_or("unknown".to_string(), |v| v.to_string()));
        println!("option ieee80211r '1'");
        println!("option mobility_domain '{mobility_domain}'");
        println!("option ft_over_ds '0'");
        println!("option ft_r0_key_lifetime '{r0_lifetime}'");
        println!("option pmk_r1_push '1'");
        println!("option ft_psk_generate_local '0'");
        println!("option mbo '1'");
        println!("option rnr '1'");
        println!("option r1_key_holder '{r1_key_holder}'");
        println!("option nasid '{r1_key_holder}'");
        for entry in &r0kh {
            println!("list r0kh '{entry}'");
        }
        for entry in &r1kh {
            println!("list r1kh '{entry}'");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_survey_analyze(args: &[String]) -> Result<ExitCode, String> {
    let mut input = String::new();
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--input" => input = take_opt_val(args, &mut i, "--input")?,
            "--json" => json = true,
            other => {
                return Err(format!(
                    "unknown survey-analyze option: {}",
                    redact_flag_name(other)
                ));
            }
        }
        i += 1;
    }
    if input.is_empty() {
        return Err("--input <path.ndjson> is required".to_string());
    }
    let text = read_bounded_nofollow(Path::new(&input), MAX_SURVEY_BYTES, &input)?
        .ok_or_else(|| format!("survey input not found: {input}"))?;
    let samples = parse_survey_ndjson(&text)?;
    let (rooms, weak, verdict) = analyze_survey_samples(&samples);
    if json {
        let mut s = format!(
            "{{\"verdict\":\"{verdict}\",\"expected_half_distance_recovery_db\":{HALF_DIST_RECOVERY_N35_DB:.2},\"weak_rooms\":[{}],\"rooms\":[",
            weak.iter()
                .map(|r| format!("\"{}\"", json_escape(r)))
                .collect::<Vec<_>>()
                .join(",")
        );
        for (i, r) in rooms.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "{{\"room\":\"{}\",\"band\":\"{}\",\"rssi_dbm\":{},\"snr_db\":{},\"wall_loss_est_db\":{},\"asymmetry_index\":{},\"grade\":\"{}\",\"recommended_band\":\"{}\",\"tx_retry_pct\":{},\"ebf_ratio\":{}}}",
                json_escape(&r.room),
                json_escape(&r.band),
                json_num(r.rssi_dbm, 1),
                json_num(r.snr_db, 1),
                json_num(r.wall_loss_est_db, 2),
                json_num(r.asymmetry_index, 2),
                r.grade,
                r.recommended_band,
                json_num(r.tx_retry_pct, 2),
                json_num(r.ebf_ratio, 2)
            ));
        }
        s.push_str("]}");
        println!("{s}");
    } else {
        println!("xr-wifi-rf survey-analyze: verdict={verdict} (+{HALF_DIST_RECOVERY_N35_DB:.1}dB expected if distance halved)");
        for r in &rooms {
            println!(
                "  room={} band={} rssi={:.1}dBm snr={:.1}dB wall_loss={:.1}dB asym={:.2}x grade={} rec={}",
                r.room, r.band, r.rssi_dbm, r.snr_db, r.wall_loss_est_db, r.asymmetry_index, r.grade, r.recommended_band
            );
        }
        if !weak.is_empty() {
            println!("  weak_rooms: {}", weak.join(", "));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_survey_capture(args: &[String]) -> Result<ExitCode, String> {
    let mut room = String::new();
    let mut band_opt = "auto".to_string();
    let mut distance_m = 5.0f64;
    let mut sysroot = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--room" => room = take_opt_val(args, &mut i, "--room")?,
            "--band" => band_opt = take_opt_val(args, &mut i, "--band")?,
            "--distance" => {
                let v = take_opt_val(args, &mut i, "--distance")?;
                let parsed = v
                    .parse::<f64>()
                    .map_err(|_| format!("invalid --distance: {v}"))?;
                if !parsed.is_finite() {
                    return Err("--distance must be finite".to_string());
                }
                distance_m = parsed.max(0.5);
            }
            "--sysroot" => sysroot = take_opt_val(args, &mut i, "--sysroot")?,
            other => {
                return Err(format!(
                    "unknown survey-capture option: {}",
                    redact_flag_name(other)
                ));
            }
        }
        i += 1;
    }
    if room.is_empty() {
        return Err("--room <name> is required".to_string());
    }
    let tel = collect_telemetry(&sysroot)?;
    let (rssi, dl, ul, retry, iface_band, noise) = if let Some(sta) = tel.nl.stations.first() {
        let iface = tel.nl.interfaces.iter().find(|x| x.ifindex == sta.ifindex);
        let band = iface.map_or("5g", |x| x.band_name());
        let sv_noise = iface
            .and_then(|ifc| {
                tel.nl
                    .surveys
                    .iter()
                    .find(|sv| sv.freq_mhz == ifc.freq_mhz && sv.in_use)
            })
            .and_then(|sv| sv.noise_dbm)
            .unwrap_or(-92);
        (
            sta.signal_avg_dbm.or(sta.signal_dbm).unwrap_or(-70) as f64,
            sta.tx_bitrate_mbps(),
            sta.rx_bitrate_mbps(),
            sta.tx_retry_pct(),
            band.to_string(),
            sv_noise as f64,
        )
    } else {
        let sv_noise = tel
            .nl
            .surveys
            .iter()
            .find(|sv| sv.in_use)
            .and_then(|sv| sv.noise_dbm)
            .unwrap_or(-92);
        (-70.0, 0.0, 0.0, 0.0, "5g".to_string(), sv_noise as f64)
    };
    let band = if band_opt == "auto" { iface_band } else { band_opt };
    let ebf_ratio = tel
        .tx_stats
        .first()
        .map_or(0.0, |b| b.ebf_ratio());
    println!(
        "{{\"room\":\"{}\",\"band\":\"{}\",\"rssi_dbm\":{},\"noise_dbm\":{},\"dl_mbps\":{},\"ul_mbps\":{},\"tx_retry_pct\":{},\"ebf_ratio\":{},\"distance_m\":{}}}",
        json_escape(&room),
        json_escape(&band),
        json_num(rssi, 1),
        json_num(noise, 1),
        json_num(dl, 1),
        json_num(ul, 1),
        json_num(retry, 2),
        json_num(ebf_ratio, 2),
        json_num(distance_m, 1)
    );
    Ok(ExitCode::SUCCESS)
}

fn print_help() {
    println!(
        "xr-wifi-rf — XR1710G pure-Rust closed-loop RF intelligence & WF-11 Mesh tool\n\
         Usage: xr-wifi-rf <subcommand> [options]\n\
         Subcommands:\n\
           status         [--json] [--sysroot <dir>]\n\
           guard          [--once | --watch --interval <sec>=5 --max-cycles <N>] [--json] [--sysroot <dir>]\n\
           bfrp-hook      [--json] [--sysroot <dir>]\n\
           mesh-sync      --role <root|node> --ssid <ssid> --secret-file <path|-> --macs <m1,m2,...>\n\
                          [--local-mac <mac>] [--backhaul-if <if>] [--r0-lifetime <sec>] [--format uci|json] [--sysroot <dir>]\n\
           survey-analyze --input <path.ndjson> [--json]\n\
           survey-capture --room <name> [--band <auto|2.4g|5g|6g>] [--distance <m>] [--sysroot <dir>]"
    );
}

pub fn run_exit(args: &[String]) -> Result<ExitCode, String> {
    let Some(sub) = args.first() else {
        print_help();
        return Ok(ExitCode::SUCCESS);
    };
    match sub.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            Ok(ExitCode::SUCCESS)
        }
        "status" => cmd_status(&args[1..]),
        "guard" => cmd_guard(&args[1..]),
        "bfrp-hook" => cmd_bfrp_hook(&args[1..]),
        "mesh-sync" => cmd_mesh_sync(&args[1..]),
        "survey-analyze" => cmd_survey_analyze(&args[1..]),
        "survey-capture" => cmd_survey_capture(&args[1..]),
        other => Err(format!(
            "unknown wifi-rf subcommand '{}'; run 'xr-wifi-rf --help'",
            redact_flag_name(other)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("xr-wifi-rf-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn forbidden_debugfs_nodes_rejected() {
        let sr = temp_dir("deny");
        let dbg = sr.join("sys/kernel/debug/ieee80211/phy0/mt76");
        fs::create_dir_all(&dbg).unwrap();
        for node in FORBIDDEN_DEBUGFS_NODES {
            fs::write(dbg.join(node), "secret\n").unwrap();
            assert!(is_forbidden_debugfs_node(node));
            let err = read_debugfs_node(sr.to_str().unwrap(), "phy0", node).unwrap_err();
            assert!(err.contains("forbidden"), "unexpected err for {node}: {err}");
            let abs = format!("/sys/kernel/debug/ieee80211/phy0/mt76/{node}");
            assert!(read_safe_sys_file(sr.to_str().unwrap(), &abs, 1024).is_err());
        }
        // Traversal and symlink rejection.
        assert!(read_debugfs_node(sr.to_str().unwrap(), "../phy0", "tx_stats").is_err());
        let target = sr.join("victim");
        fs::write(&target, "1\n").unwrap();
        symlink(&target, dbg.join("implicit_txbf")).unwrap();
        assert!(read_debugfs_node(sr.to_str().unwrap(), "phy0", "implicit_txbf").is_err());
        let _ = fs::remove_dir_all(&sr);
    }

    #[test]
    fn rfc1321_md5_and_openwrt_mobility_domain_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        // OpenWrt ap.uc: substr(md5(ssid + "\n"), 0, 4)
        let md = openwrt_mobility_domain("XR1710G-Mesh");
        assert_eq!(md, &md5_hex(b"XR1710G-Mesh\n")[..4]);
        assert_eq!(md.len(), 4);
    }

    #[test]
    fn nist_sha256_vectors_and_symmetric_ft_keys() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let macs = vec!["aa:bb:cc:dd:ee:01".to_string(), "aa:bb:cc:dd:ee:02".to_string()];
        let k_ab = derive_ft_peer_key(b"supersecret", "abcd", &macs, &macs[0], &macs[1]);
        let k_ba = derive_ft_peer_key(b"supersecret", "abcd", &macs, &macs[1], &macs[0]);
        assert_eq!(k_ab, k_ba);
        assert_eq!(k_ab.len(), 64);
        assert!(!k_ab.contains("supersecret"));
    }

    #[test]
    fn parse_tx_stats_txpower_sku_aux_rx_sr_status() {
        let tx = "\
Phy phy0, Phy band 0
Tx attempts:     1000 (MPDUs)
Tx success:       980 (MPDUs)
Tx Beamformer applied PPDU counts: iBF: 10, eBF: 90
Tx Beamformer Rx feedback statistics: All: 50, EHT: 20, HE: 25, VHT: 5, HT: 0, BW80, NC: 2, NR: 4
Tx multi-user Beamforming counts: 12
Phy phy0, Phy band 2
Tx Beamformer applied PPDU counts: iBF: 0, eBF: 400
Tx Beamformer Rx feedback statistics: All: 200, EHT: 180, HE: 20, VHT: 0, HT: 0, BW320, NC: 2, NR: 4
Tx multi-user Beamforming counts: 33
";
        let bands = parse_tx_stats(tx);
        assert_eq!(bands.len(), 2);
        assert_eq!(bands[0].band, 0);
        assert_eq!(bands[0].ibf, 10);
        assert_eq!(bands[0].ebf, 90);
        assert!((bands[0].ebf_ratio() - 0.9).abs() < 1e-6);
        assert_eq!(bands[0].fb_eht, 20);
        assert_eq!(bands[0].fb_he, 25);
        assert_eq!(bands[0].fb_vht, 5);
        assert_eq!(bands[0].fb_ht, 0);
        assert_eq!(bands[0].fb_bw, "BW80");
        assert_eq!(bands[1].band, 2);
        assert_eq!(bands[1].fb_eht, 180);
        assert_eq!(bands[1].fb_ht, 0);
        assert_eq!(bands[1].mu_bf, 33);

        let sku = "band=1 alpha2=US region=fcc channel=36 bw=80 sku_limit_en=1 sku_path_en=1 sku_bf_backoff=1 txpower_sku_pending=0 txpower_cur_half_dbm=60 txpower_max_half_dbm=60 tx_chainmask=0xf path_delta_half_db=12 dt_min=36 dt_max=60 dt_mcs0=60 dt_mcs11=54 dt_eht320_mcs13=48\n";
        let sp = parse_txpower_sku(sku);
        assert_eq!(sp.len(), 1);
        assert_eq!(sp[0].alpha2, "US");
        assert_eq!(sp[0].channel, 36);
        assert_eq!(sp[0].txpower_cur_half_dbm, 60);
        assert!(sp[0].sku_bf_backoff);
        assert_eq!(sp[0].dt_eht320_mcs13, 48);

        let aux = "band=2 eeprom_tx_path=4 eeprom_rx_path=5 efuse_tx_cap=4 efuse_rx_cap=5 has_aux_rx=1 max_nss=4 cur_nss=4 tx_chainmask=0xf rx_chainmask=0x1f aux_rx_active=1\n";
        let ap = parse_aux_rx(aux);
        assert_eq!(ap.len(), 1);
        assert!(ap[0].has_aux_rx);
        assert!(ap[0].aux_rx_active);
        assert_eq!(ap[0].efuse_rx_cap, 5);

        let sr = parse_sr_status("sr_scene_detect=1\nband=1 obss_pd=-72\n");
        assert_eq!(sr.sr_scene_detect, Some(true));
        assert_eq!(sr.bands.len(), 1);
    }

    #[test]
    fn all_seven_guard_rules_and_bfrp_hook() {
        let mut tel = RfTelemetry::default();
        tel.nl.interfaces.push(Nl80211Iface {
            ifindex: 10,
            ifname: "phy0.1-ap0".to_string(),
            wiphy: 0,
            iftype: NL80211_IFTYPE_AP,
            mac: [0; 6],
            freq_mhz: 5180,
            channel_width: 3,
            center_freq1_mhz: 5210,
            tx_power_mbm: Some(0),
        });
        tel.implicit_txbf = Some(false);
        tel.aux_rx = Some(vec![AuxRxBand {
            band: 2,
            has_aux_rx: true,
            max_nss: 4,
            cur_nss: 3,
            aux_rx_active: false,
            ..AuxRxBand::default()
        }]);
        tel.nohwcrypt = true;
        tel.nl.stations.push(Nl80211Station {
            ifindex: 10,
            mac: [0x11, 0x22, 0x33, 0x44, 0x55, 0x66],
            inactive_ms: 100,
            rx_bytes: 0,
            tx_bytes: 0,
            tx_packets: 100,
            tx_retries: 30,
            tx_failed: 2,
            signal_dbm: Some(-76),
            signal_avg_dbm: Some(-76),
            tx_bitrate_100kbps: 2400,
            rx_bitrate_100kbps: 500,
            connected_time_s: 60,
        });
        tel.nl.surveys.push(Nl80211Survey {
            ifindex: 10,
            freq_mhz: 5180,
            in_use: true,
            noise_dbm: Some(-92),
            time_active_ms: 1000,
            time_busy_ms: 500,
            time_ext_busy_ms: 0,
            time_rx_ms: 200,
            time_tx_ms: 100,
        });
        tel.thermals_mc.insert("wifi-6g-thermal".to_string(), 96_000);

        let findings = evaluate_guard_rules(&tel);
        for rule in [
            "G1_ZERO_TXPOWER",
            "G2_IMPLICIT_TXBF_OFF",
            "G3_AUX_RX_FOLDED",
            "G4_NOHWCRYPT_DEGRADED",
            "G5_EBF_EDGE_DROPOUT",
            "G6_CONGESTION_ADVISORY",
            "G7_RF_THERMAL",
        ] {
            assert!(
                findings.iter().any(|f| f.rule == rule),
                "missing guard rule {rule}"
            );
        }
        assert_eq!(guard_exit_code(&findings), ExitCode::from(2));

        // BFRP hook must forbid tidal sleep while STA is active and aux_rx exists.
        let hook_busy = compute_bfrp_hook(&tel);
        assert!(!hook_busy.aux_rx_fold_safe);
        assert!(!hook_busy.tidal_sleep_eligible);

        // Idle + safe when no STAs.
        tel.nl.stations.clear();
        let hook_idle = compute_bfrp_hook(&tel);
        assert!(hook_idle.aux_rx_fold_safe);
        assert!(hook_idle.tidal_sleep_eligible);

        // Healthy / advisory-only exits 0 when critical telemetry is present.
        let mut adv = RfTelemetry::default();
        adv.implicit_txbf = Some(true);
        adv.tx_stats.push(TxStatsBand::default());
        adv.aux_rx = Some(vec![AuxRxBand {
            band: 2,
            has_aux_rx: true,
            max_nss: 4,
            cur_nss: 4,
            aux_rx_active: true,
            ..AuxRxBand::default()
        }]);
        adv.nl.surveys.push(Nl80211Survey {
            ifindex: 1,
            freq_mhz: 2437,
            in_use: true,
            noise_dbm: Some(-95),
            time_active_ms: 1000,
            time_busy_ms: 550,
            time_ext_busy_ms: 0,
            time_rx_ms: 100,
            time_tx_ms: 50,
        });
        let adv_f = evaluate_guard_rules(&adv);
        assert_eq!(adv_f.len(), 1);
        assert_eq!(adv_f[0].severity, Severity::Advisory);
        assert_eq!(guard_exit_code(&adv_f), ExitCode::SUCCESS);

        // Fail-closed: empty telemetry / nl_error / empty aux_rx MUST NOT report healthy or tidal-sleep eligible.
        let empty = RfTelemetry::default();
        let empty_hook = compute_bfrp_hook(&empty);
        assert!(!empty_hook.telemetry_ok);
        assert!(!empty_hook.aux_rx_known);
        assert!(!empty_hook.aux_rx_active_all);
        assert!(!empty_hook.aux_rx_fold_safe);
        assert!(!empty_hook.tidal_sleep_eligible);
        let empty_findings = evaluate_guard_rules(&empty);
        assert!(empty_findings.iter().any(|f| f.rule == "G0_TELEMETRY_UNAVAILABLE"));
        assert_eq!(guard_exit_code(&empty_findings), ExitCode::from(2));

        let mut empty_aux = adv.clone();
        empty_aux.aux_rx = Some(vec![]);
        let ea_hook = compute_bfrp_hook(&empty_aux);
        assert!(!ea_hook.telemetry_ok && !ea_hook.aux_rx_active_all && !ea_hook.tidal_sleep_eligible);

        let mut nl_fail = adv.clone();
        nl_fail.nl_error = Some("netlink down".to_string());
        let nf_hook = compute_bfrp_hook(&nl_fail);
        assert!(!nf_hook.telemetry_ok && !nf_hook.aux_rx_fold_safe && !nf_hook.tidal_sleep_eligible);
        let nf_findings = evaluate_guard_rules(&nl_fail);
        assert!(nf_findings.iter().any(|f| f.rule == "G0_TELEMETRY_UNAVAILABLE"));
        assert_eq!(guard_exit_code(&nf_findings), ExitCode::from(2));

        // Partial GET_STATION dump failure MUST fail closed in both bfrp-hook and guard.
        let mut sta_fail = adv.clone();
        sta_fail.nl.station_dump_errors.push("phy0.1-ap0 (ifindex 10): EIO".to_string());
        let sf_hook = compute_bfrp_hook(&sta_fail);
        assert!(!sf_hook.telemetry_ok && !sf_hook.aux_rx_fold_safe && !sf_hook.tidal_sleep_eligible);
        assert!(sf_hook.nl80211_error.as_deref().unwrap_or("").contains("GET_STATION"));
        let sf_findings = evaluate_guard_rules(&sta_fail);
        assert!(sf_findings.iter().any(|f| f.rule == "G0_TELEMETRY_UNAVAILABLE" && f.severity == Severity::Critical));
        assert_eq!(guard_exit_code(&sf_findings), ExitCode::from(2));

        // Partial GET_SURVEY dump failure emits G0_TELEMETRY_UNAVAILABLE WARN in guard.
        let mut sv_fail = adv.clone();
        sv_fail.nl.survey_dump_errors.push("phy0.1-ap0 (ifindex 10): EOPNOTSUPP".to_string());
        let sv_findings = evaluate_guard_rules(&sv_fail);
        assert!(sv_findings.iter().any(|f| f.rule == "G0_TELEMETRY_UNAVAILABLE" && f.severity == Severity::Warn));
        assert_eq!(guard_exit_code(&sv_findings), ExitCode::from(2));
    }

    #[test]
    fn parent_symlink_interval_bounds_and_json_escapes() {
        // Parent directory symlink under sysroot MUST be rejected.
        let sr = temp_dir("parent-sym");
        let real_mt76 = sr.join("real_mt76");
        let phy0 = sr.join("sys/kernel/debug/ieee80211/phy0");
        fs::create_dir_all(&real_mt76).unwrap();
        fs::create_dir_all(&phy0).unwrap();
        fs::write(real_mt76.join("implicit_txbf"), "1\n").unwrap();
        symlink(&real_mt76, phy0.join("mt76")).unwrap();
        let err = read_debugfs_node(sr.to_str().unwrap(), "phy0", "implicit_txbf").unwrap_err();
        assert!(err.contains("symlink"), "expected parent symlink rejection, got {err}");

        // Secret/input file with parent directory symlink rejected.
        let real_sec = sr.join("real_sec");
        fs::create_dir_all(&real_sec).unwrap();
        fs::write(real_sec.join("ft.secret"), "very-secret-key\n").unwrap();
        symlink(&real_sec, sr.join("sym_sec")).unwrap();
        assert!(read_secret_source(sr.join("sym_sec/ft.secret").to_str().unwrap()).is_err());

        // sys/class/net symlink escape outside /sys/devices rejected; valid relative target allowed.
        let net_dir = sr.join("sys/class/net");
        let dev_dir = sr.join("sys/devices/virtual/net/lan2");
        fs::create_dir_all(&net_dir).unwrap();
        fs::create_dir_all(&dev_dir).unwrap();
        fs::write(dev_dir.join("speed"), "10000\n").unwrap();
        symlink("../../devices/virtual/net/lan2", net_dir.join("lan2")).unwrap();
        assert_eq!(
            read_sys_class_file(sr.to_str().unwrap(), "net", "lan2", "speed", 32)
                .unwrap()
                .as_deref(),
            Some("10000\n")
        );
        symlink("/etc", net_dir.join("bad0")).unwrap();
        assert!(read_sys_class_file(sr.to_str().unwrap(), "net", "bad0", "speed", 32).is_err());
        let _ = fs::remove_dir_all(&sr);

        // --interval overflow / upper bound validation.
        assert!(validate_guard_interval(4).is_err());
        assert!(validate_guard_interval(5).is_ok());
        assert!(validate_guard_interval(86_400).is_ok());
        assert!(validate_guard_interval(86_401).is_err());
        assert!(validate_guard_interval(u64::MAX).is_err());

        // RFC 8259 escape round-trip (\b, \f, \u001f, UTF-16 surrogate pair) & non-finite float guard.
        let sample = "{\"room\":\"lab\\b\\f\\u001f\\uD83D\\uDE00\\u4E2D\",\"band\":\"6g\",\"rssi_dbm\":-55,\"noise_dbm\":-92,\"dl_mbps\":1200,\"ul_mbps\":600,\"tx_retry_pct\":1.0,\"ebf_ratio\":0.9,\"distance_m\":2.0}";
        let parsed = parse_survey_ndjson(sample).unwrap();
        assert_eq!(parsed[0].room, "lab\u{0008}\u{000c}\u{001f}\u{1F600}中");
        let reencoded = format!("{{\"room\":\"{}\",\"band\":\"6g\",\"rssi_dbm\":-55,\"noise_dbm\":-92,\"dl_mbps\":1200,\"ul_mbps\":600,\"tx_retry_pct\":1.0,\"ebf_ratio\":0.9,\"distance_m\":2.0}}", json_escape(&parsed[0].room));
        let reparsed = parse_survey_ndjson(&reencoded).unwrap();
        assert_eq!(reparsed[0].room, parsed[0].room);
        assert_eq!(json_num(f64::NAN, 1), "null");
        assert_eq!(json_num(f64::INFINITY, 1), "null");
        assert!(parse_survey_ndjson("{\"room\":\"x\",\"band\":\"5g\",\"rssi_dbm\":1e400,\"noise_dbm\":-92,\"dl_mbps\":1,\"ul_mbps\":1,\"tx_retry_pct\":0,\"ebf_ratio\":0,\"distance_m\":1}").is_err());
    }

    #[test]
    fn survey_analyze_and_verdict() {
        let ndjson = "\
{\"room\":\"living\",\"band\":\"6g\",\"rssi_dbm\":-54,\"noise_dbm\":-92,\"dl_mbps\":2400,\"ul_mbps\":1200,\"tx_retry_pct\":2.5,\"ebf_ratio\":0.95,\"distance_m\":3.0}
{\"room\":\"bedroom\",\"band\":\"5g\",\"rssi_dbm\":-83,\"noise_dbm\":-92,\"dl_mbps\":80,\"ul_mbps\":12,\"tx_retry_pct\":28.0,\"ebf_ratio\":0.40,\"distance_m\":12.0}
";
        let samples = parse_survey_ndjson(ndjson).unwrap();
        let (rooms, weak, verdict) = analyze_survey_samples(&samples);
        assert_eq!(rooms[0].grade, "EXCELLENT");
        assert_eq!(rooms[0].recommended_band, "6G EHT320");
        assert_eq!(rooms[1].grade, "DEADZONE");
        assert_eq!(rooms[1].recommended_band, "2.4G EHT20");
        assert_eq!(weak, vec!["bedroom"]);
        assert_eq!(verdict, "ADD_WIRED_10G_MESH_AP");
    }

    #[test]
    fn secret_file_rejects_argv_symlink_and_short_secret() {
        let sr = temp_dir("sec");
        let short = sr.join("short");
        fs::write(&short, "1234567\n").unwrap();
        let err = read_secret_source(short.to_str().unwrap()).unwrap_err();
        assert!(!err.contains("1234567"));

        let good = sr.join("good");
        fs::write(&good, "my-secret-value\n").unwrap();
        let link = sr.join("link");
        symlink(&good, &link).unwrap();
        assert!(read_secret_source(link.to_str().unwrap()).is_err());

        let args = vec![
            "--role".to_string(),
            "root".to_string(),
            "--secret".to_string(),
            "leakme".to_string(),
        ];
        let e = cmd_mesh_sync(&args).unwrap_err();
        assert!(!e.contains("leakme"));
        let args_eq = vec!["--secret=TOPSECRET_EQ".to_string()];
        let e2 = cmd_mesh_sync(&args_eq).unwrap_err();
        assert!(!e2.contains("TOPSECRET_EQ"));
        let args_unk = vec!["--unknown=ANOTHER_SECRET".to_string()];
        let e3 = cmd_mesh_sync(&args_unk).unwrap_err();
        assert!(!e3.contains("ANOTHER_SECRET"));
        let _ = fs::remove_dir_all(&sr);
    }
}
