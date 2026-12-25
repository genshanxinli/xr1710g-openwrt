//! `xr-box plugin` (symlink: `xr-plugin`) — pure-Rust zero-fork status & audit
//! module for XR1710G cgroup v2 isolation slices, memory fences, nftables purity,
//! offload gate masks, root/leaf TC shapers, and `/tmp` tmpfs bounds.
//!
//! No external crates, zero process forks on fast paths (`status` and default
//! `check` without `--with-tc`), and zero code touching privileged devices.

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::process::Command;

use crate::common::sysroot_path;
use crate::dae_guard::{find_blocking_tc_shaper, DAE_RESERVED_MARK_BITS};

pub const SCHEMA_VERSION: u32 = 1;
pub const TMPFS_MAX_MIB: u64 = 512;
pub const TMPFS_MAX_BYTES: u64 = TMPFS_MAX_MIB * 1024 * 1024;
/// Converged `edge.slice` (`app.slice`) memory caps (S3-04 §4.2 + GRILL-04 B).
pub const EDGE_SLICE_MAINLINE_MAX_BYTES: u64 = 402_653_184; // 384 MiB
pub const EDGE_SLICE_VPN_MAX_BYTES: u64 = 536_870_912; // 512 MiB
pub const EDGE_CHILD_SLICE_MAX_BYTES: u64 = 167_772_160; // 160 MiB (IDEA-EDGE-17)
const DEFAULT_DAE_MARK_HEX: &str = "0x40000000";
const DEFAULT_DAE_MARK: u32 = 0x4000_0000;
const AI_QOS_MARK: u32 = 0x2000_0000;
const AI_QOS_MARK_HEX: &str = "0x20000000";
const GO_MEMLIMIT_MAX: i64 = i64::MAX; // 9223372036854775807
const GOGC_MAX: u64 = 200;

/// Known Go daemons that require explicit `GOMEMLIMIT` and bounded `GOGC`.
/// Intentionally excludes Rust daemons such as `easytier-core`.
const GO_DAEMONS: &[&str] = &["dae", "AdGuardHome", "tailscaled", "sing-box", "mosdns"];

/// Devices checked when `--with-tc` is passed (aligned with `xr-net-tuning`).
const TC_CHECK_DEVS: &[&str] = &["wan", "lan2", "cpu", "br-lan"];

/// Canonical slice key -> relative path under `/sys/fs/cgroup`.
const SLICE_SPECS: &[(&str, &str, bool)] = &[
    ("ctl", "ctl.slice", false),
    ("obs", "obs.slice", false),
    ("wifi-ctl", "wifi-ctl.slice", false),
    ("sys-ctl", "sys-ctl.slice", false),
    ("app", "app.slice", true),
    ("app/proxy", "app.slice/proxy.slice", true),
    ("app/vpn", "app.slice/vpn.slice", true),
    ("app/dns", "app.slice/dns.slice", true),
];

const APP_CHILD_SLICES: &[(&str, &str)] = &[
    ("app/proxy", "app.slice/proxy.slice"),
    ("app/vpn", "app.slice/vpn.slice"),
    ("app/dns", "app.slice/dns.slice"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceStatus {
    pub mem_current_b: Option<u64>,
    pub mem_high_b: Option<u64>,
    pub mem_max_b: Option<u64>,
    pub oom_kill: Option<u64>,
    pub cpuset_cpus: Option<String>,
    pub cpu_max: Option<String>,
    pub cpu_weight: Option<u64>,
    pub pids_current: Option<u64>,
    pub pids_max: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemInfo {
    pub mem_total_kib: Option<u64>,
    pub mem_available_kib: Option<u64>,
    pub shmem_kib: Option<u64>,
    pub s_unreclaim_kib: Option<u64>,
    pub swap_total_kib: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateStatus {
    pub flow_offloading: bool,
    pub flow_offloading_hw: bool,
    pub bridge_flow_offloading: bool,
    pub dae_guard: bool,
    pub dae_l2_intercept: bool,
    pub dae_offload_mark: String,
    pub dae_offload_mask: String,
    pub ai_qos_gate_opt: bool,
    pub xr_ai_qos_enabled: bool,
    pub xr_ai_qos_gate: bool,
    pub flow_cls_state_present: bool,
    pub xr_aiqos_cfg_pinned: bool,
    pub ai_qos_status_present: bool,
    pub effective_mode: &'static str,
    pub effective_mark: Option<String>,
    pub effective_mask: Option<String>,
    pub dae_ct_mask: Option<String>,
    pub dae_ct_mark: Option<String>,
    pub ai_mask: Option<String>,
    pub ai_mark: Option<String>,
    pub soe_exempt: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyNetfilter {
    pub br_netfilter: bool,
    pub ip_tables: bool,
    pub ebtables: bool,
    pub ip_set: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonVal {
    Num(u64),
    Str(String),
}

#[derive(Debug, Clone)]
pub struct PluginStatus {
    pub schema_version: u32,
    pub slices: Vec<(&'static str, SliceStatus)>,
    pub meminfo: MemInfo,
    pub gates: GateStatus,
    pub ppe_summary: Option<BTreeMap<String, JsonVal>>,
    pub legacy_netfilter: LegacyNetfilter,
    pub root_qdiscs: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub struct AuditReport {
    pub lines: Vec<String>,
    pub passes: usize,
    pub warns: usize,
    pub policy_warns: usize,
    pub fails: usize,
}

impl AuditReport {
    fn pass(&mut self, msg: impl Into<String>) {
        self.passes += 1;
        self.lines.push(format!("PASS: {}", msg.into()));
    }

    fn warn_op(&mut self, strict: bool, msg: impl Into<String>) {
        let m = msg.into();
        if strict {
            self.fails += 1;
            self.lines.push(format!("FAIL: {m}"));
        } else {
            self.warns += 1;
            self.lines.push(format!("WARN: {m}"));
        }
    }

    fn warn_root_only(&mut self, strict: bool, msg: impl Into<String>) {
        let m = msg.into();
        if strict {
            self.fails += 1;
            self.lines.push(format!("FAIL: {m}"));
        } else {
            self.warns += 1;
            self.lines.push(format!("WARN(root-only): {m}"));
        }
    }

    fn warn_policy(&mut self, strict_tmpfs: bool, msg: impl Into<String>) {
        let m = msg.into();
        if strict_tmpfs {
            self.fails += 1;
            self.lines.push(format!("FAIL: {m}"));
        } else {
            self.policy_warns += 1;
            self.lines.push(format!("WARN(policy): {m}"));
        }
    }

    fn fail(&mut self, msg: impl Into<String>) {
        self.fails += 1;
        self.lines.push(format!("FAIL: {}", msg.into()));
    }

    pub fn is_ok(&self) -> bool {
        self.fails == 0
    }
}

fn read_trimmed(path: &std::path::Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn parse_u64_or_max_null(s: Option<String>) -> Option<u64> {
    let v = s?;
    if v == "max" || v.is_empty() {
        None
    } else {
        v.parse::<u64>().ok()
    }
}

fn parse_cpu_max(s: Option<String>) -> Option<String> {
    let v = s?;
    let mut it = v.split_whitespace();
    let max_tok = it.next()?;
    if max_tok == "max" {
        return None;
    }
    match it.next() {
        Some(period) => Some(format!("{max_tok} {period}")),
        None => Some(max_tok.to_string()),
    }
}

fn parse_oom_kill(events_text: Option<String>) -> Option<u64> {
    let text = events_text?;
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if it.next() == Some("oom_kill") {
            return it.next().and_then(|n| n.parse::<u64>().ok());
        }
    }
    None
}

fn read_slice_status(sysroot: &str, rel: &str) -> SliceStatus {
    let base = sysroot_path(sysroot, &format!("/sys/fs/cgroup/{rel}"));
    SliceStatus {
        mem_current_b: read_trimmed(&base.join("memory.current")).and_then(|s| s.parse().ok()),
        mem_high_b: parse_u64_or_max_null(read_trimmed(&base.join("memory.high"))),
        mem_max_b: parse_u64_or_max_null(read_trimmed(&base.join("memory.max"))),
        oom_kill: parse_oom_kill(fs::read_to_string(base.join("memory.events")).ok()),
        cpuset_cpus: read_trimmed(&base.join("cpuset.cpus")).filter(|s| !s.is_empty()),
        cpu_max: parse_cpu_max(read_trimmed(&base.join("cpu.max"))),
        cpu_weight: read_trimmed(&base.join("cpu.weight")).and_then(|s| s.parse().ok()),
        pids_current: read_trimmed(&base.join("pids.current")).and_then(|s| s.parse().ok()),
        pids_max: parse_u64_or_max_null(read_trimmed(&base.join("pids.max"))),
    }
}

fn read_meminfo(sysroot: &str) -> MemInfo {
    let mut info = MemInfo {
        mem_total_kib: None,
        mem_available_kib: None,
        shmem_kib: None,
        s_unreclaim_kib: None,
        swap_total_kib: None,
    };
    let Ok(text) = fs::read_to_string(sysroot_path(sysroot, "/proc/meminfo")) else {
        return info;
    };
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let val = rest
            .split_whitespace()
            .next()
            .and_then(|n| n.parse::<u64>().ok());
        match key.trim() {
            "MemTotal" => info.mem_total_kib = val,
            "MemAvailable" => info.mem_available_kib = val,
            "Shmem" => info.shmem_kib = val,
            "SUnreclaim" => info.s_unreclaim_kib = val,
            "SwapTotal" => info.swap_total_kib = val,
            _ => {}
        }
    }
    info
}

/// Strip inline `#` comments outside of single/double quotes.
fn strip_uci_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Tokenize a UCI line respecting single quotes, double quotes, and escapes.
fn tokenize_uci_line(raw: &str) -> Vec<String> {
    let line = strip_uci_comment(raw).trim();
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut tok = String::new();
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                break;
            }
            if ch == '\'' {
                chars.next();
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        break;
                    }
                    tok.push(inner);
                }
            } else if ch == '"' {
                chars.next();
                let mut esc = false;
                for inner in chars.by_ref() {
                    if esc {
                        tok.push(inner);
                        esc = false;
                    } else if inner == '\\' {
                        esc = true;
                    } else if inner == '"' {
                        break;
                    } else {
                        tok.push(inner);
                    }
                }
            } else {
                tok.push(ch);
                chars.next();
            }
        }
        tokens.push(tok);
    }
    tokens
}

/// Parse scalar `option` key-value pairs for the first matching section type
/// in a UCI config file. Skips `list` lines and ignores other section types.
pub fn parse_uci_section_options(text: &str, section_type: &str) -> HashMap<String, String> {
    let mut opts = HashMap::new();
    let mut in_target = false;
    for line in text.lines() {
        let tokens = tokenize_uci_line(line);
        if tokens.is_empty() {
            continue;
        }
        match tokens[0].as_str() {
            "config" => {
                in_target = tokens.get(1).map(|s| s.as_str()) == Some(section_type);
            }
            "option" if in_target && tokens.len() >= 3 => {
                opts.insert(tokens[1].clone(), tokens[2].clone());
            }
            "list" => {
                // Explicitly skip list directives so they cannot overwrite scalar options.
            }
            _ => {}
        }
    }
    opts
}

/// Parse scalar `option` key-value pairs per section for every section matching
/// `section_type` in a UCI config file, preserving section boundaries.
/// Skips `list` lines and ignores other section types.
pub fn parse_uci_sections(text: &str, section_type: &str) -> Vec<HashMap<String, String>> {
    let mut sections: Vec<HashMap<String, String>> = Vec::new();
    let mut cur_idx: Option<usize> = None;
    for line in text.lines() {
        let tokens = tokenize_uci_line(line);
        if tokens.is_empty() {
            continue;
        }
        match tokens[0].as_str() {
            "config" => {
                if tokens.get(1).map(|s| s.as_str()) == Some(section_type) {
                    cur_idx = Some(sections.len());
                    sections.push(HashMap::new());
                } else {
                    cur_idx = None;
                }
            }
            "option" if tokens.len() >= 3 => {
                if let Some(idx) = cur_idx {
                    sections[idx].insert(tokens[1].clone(), tokens[2].clone());
                }
            }
            "list" => {
                // Explicitly skip list directives so they cannot overwrite scalar options.
            }
            _ => {}
        }
    }
    sections
}

fn is_uci_strict_one(val: Option<&String>) -> bool {
    val.map(|s| s.as_str() == "1").unwrap_or(false)
}

fn parse_uci_bool(val: Option<&String>) -> bool {
    let Some(s) = val else {
        return false;
    };
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn parse_fw4_hex_mark(raw: Option<&String>) -> Option<u32> {
    let s = raw?.trim();
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Match fw4.uc regex /^0x[0-9a-fA-F]{1,8}$/ (lowercase 0x).
    if !s.starts_with("0x") {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

fn read_gates(sysroot: &str) -> GateStatus {
    let fw_text = fs::read_to_string(sysroot_path(sysroot, "/etc/config/firewall"))
        .unwrap_or_default();
    let fw_opts = parse_uci_section_options(&fw_text, "defaults");

    let ai_text = fs::read_to_string(sysroot_path(sysroot, "/etc/config/xr-ai-qos"))
        .unwrap_or_default();
    let ai_sections = parse_uci_sections(&ai_text, "global");
    // Mirror fw4.uc ai_qos_gate_enabled(): iterate all `global` sections and
    // activate auto-gate if ANY single section strictly has enabled === "1"
    // && ai_qos_gate === "1". Report the matching active section's flags, or
    // else the first `global` section so split sections never appear both true
    // while auto-gate is inactive.
    let active_ai_sec = ai_sections
        .iter()
        .find(|s| is_uci_strict_one(s.get("enabled")) && is_uci_strict_one(s.get("ai_qos_gate")));
    let reported_ai_sec = active_ai_sec.or_else(|| ai_sections.first());

    let flow_offloading = parse_uci_bool(fw_opts.get("flow_offloading"));
    let flow_offloading_hw = parse_uci_bool(fw_opts.get("flow_offloading_hw"));
    let bridge_flow_offloading = parse_uci_bool(fw_opts.get("bridge_flow_offloading"));
    let dae_guard = parse_uci_bool(fw_opts.get("dae_guard"));
    let dae_l2_intercept = parse_uci_bool(fw_opts.get("dae_l2_intercept"));
    let ai_qos_gate_opt = parse_uci_bool(fw_opts.get("ai_qos_gate"));

    let xr_ai_qos_enabled = reported_ai_sec
        .map(|s| is_uci_strict_one(s.get("enabled")))
        .unwrap_or(false);
    let xr_ai_qos_gate = reported_ai_sec
        .map(|s| is_uci_strict_one(s.get("ai_qos_gate")))
        .unwrap_or(false);
    let xr_ai_qos_auto_gate = active_ai_sec.is_some();

    let flow_cls_state_present = sysroot_path(sysroot, "/var/run/xr1710g-flow-cls.state").exists();
    let xr_aiqos_cfg_pinned =
        sysroot_path(sysroot, "/sys/fs/bpf/tc/globals/xr_aiqos_cfg").exists();
    let ai_qos_status_present =
        sysroot_path(sysroot, "/var/run/xr-ai-qos/status.json").exists();

    // Mirror fw4.uc dae_offload_match() validation (including mutual exclusion
    // against reserved AI-QoS / FlowSense bits 0x20000000 | 0x80000000) and
    // fallback to 0x40000000.
    let mut nmask = parse_fw4_hex_mark(fw_opts.get("dae_offload_mask")).unwrap_or(DEFAULT_DAE_MARK);
    let mut nmark = parse_fw4_hex_mark(fw_opts.get("dae_offload_mark")).unwrap_or(DEFAULT_DAE_MARK);
    if nmask == 0
        || (nmark & (u32::MAX ^ nmask)) != 0
        || (nmask & DAE_RESERVED_MARK_BITS) != 0
        || (nmark & DAE_RESERVED_MARK_BITS) != 0
    {
        nmask = DEFAULT_DAE_MARK;
        nmark = DEFAULT_DAE_MARK;
    }
    let dae_offload_mask = if dae_guard {
        format!("0x{nmask:x}")
    } else {
        fw_opts
            .get("dae_offload_mask")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_DAE_MARK_HEX.to_string())
    };
    let dae_offload_mark = if dae_guard {
        format!("0x{nmark:x}")
    } else {
        fw_opts
            .get("dae_offload_mark")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_DAE_MARK_HEX.to_string())
    };

    // Mirror Round 3 fw4.uc ai_qos_gate_enabled() and flow_offload_gate():
    // both explicit ai_qos_gate and xr-ai-qos auto-gate require the TC-BPF
    // classifier state file and pinned xr_aiqos_cfg map, else fail-open.
    let ai_active = flow_cls_state_present
        && xr_aiqos_cfg_pinned
        && (ai_qos_gate_opt || xr_ai_qos_auto_gate);

    let (effective_mode, effective_mark, effective_mask, dae_ct_mask, dae_ct_mark, ai_mask, ai_mark, soe_exempt) =
        match (dae_guard, ai_active) {
            (false, false) => ("unconditional", None, None, None, None, None, None, false),
            (true, false) => (
                "dae_only",
                Some(format!("0x{nmark:x}")),
                Some(format!("0x{nmask:x}")),
                Some(format!("0x{nmask:x}")),
                Some(format!("0x{nmark:x}")),
                None,
                None,
                true,
            ),
            (false, true) => (
                "ai_only",
                Some(AI_QOS_MARK_HEX.to_string()),
                Some(AI_QOS_MARK_HEX.to_string()),
                None,
                None,
                Some(AI_QOS_MARK_HEX.to_string()),
                Some(AI_QOS_MARK_HEX.to_string()),
                true,
            ),
            (true, true) => {
                let cmask = nmask | AI_QOS_MARK;
                let cmark = nmark | AI_QOS_MARK;
                (
                    "combined",
                    Some(format!("0x{cmark:x}")),
                    Some(format!("0x{cmask:x}")),
                    Some(format!("0x{nmask:x}")),
                    Some(format!("0x{nmark:x}")),
                    Some(AI_QOS_MARK_HEX.to_string()),
                    Some(AI_QOS_MARK_HEX.to_string()),
                    true,
                )
            }
        };

    GateStatus {
        flow_offloading,
        flow_offloading_hw,
        bridge_flow_offloading,
        dae_guard,
        dae_l2_intercept,
        dae_offload_mark,
        dae_offload_mask,
        ai_qos_gate_opt,
        xr_ai_qos_enabled,
        xr_ai_qos_gate,
        flow_cls_state_present,
        xr_aiqos_cfg_pinned,
        ai_qos_status_present,
        effective_mode,
        effective_mark,
        effective_mask,
        dae_ct_mask,
        dae_ct_mark,
        ai_mask,
        ai_mark,
        soe_exempt,
    }
}

fn read_ppe_summary(sysroot: &str) -> Option<BTreeMap<String, JsonVal>> {
    let text = fs::read_to_string(sysroot_path(sysroot, "/sys/kernel/debug/ppe/summary")).ok()?;
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        let jv = match val.parse::<u64>() {
            Ok(n) => JsonVal::Num(n),
            Err(_) => JsonVal::Str(val.to_string()),
        };
        map.insert(key.to_string(), jv);
    }
    Some(map)
}

fn read_legacy_netfilter(sysroot: &str) -> LegacyNetfilter {
    let br_netfilter = sysroot_path(sysroot, "/sys/module/br_netfilter").exists();
    let ip_tables = sysroot_path(sysroot, "/sys/module/ip_tables").exists()
        || sysroot_path(sysroot, "/proc/net/ip_tables_names").exists()
        || sysroot_path(sysroot, "/proc/net/ip_tables_matches").exists();

    let mut ebtables = false;
    let mut ip_set = false;
    if let Ok(mods) = fs::read_to_string(sysroot_path(sysroot, "/proc/modules")) {
        for line in mods.lines() {
            let Some(name) = line.split_whitespace().next() else {
                continue;
            };
            if name.starts_with("ebtable_") {
                ebtables = true;
            }
            if name == "ip_set" {
                ip_set = true;
            }
        }
    }

    LegacyNetfilter {
        br_netfilter,
        ip_tables,
        ebtables,
        ip_set,
    }
}

fn read_root_qdiscs(sysroot: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(text) = fs::read_to_string(sysroot_path(sysroot, "/sys/kernel/debug/fe/stats")) else {
        return map;
    };
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if it.next() != Some("qdisc") {
            continue;
        }
        if let (Some(dev), Some(kind)) = (it.next(), it.next()) {
            map.insert(dev.to_string(), kind.to_string());
        }
    }
    map
}

pub fn collect_status(sysroot: &str) -> PluginStatus {
    let slices = SLICE_SPECS
        .iter()
        .map(|&(key, rel, _)| (key, read_slice_status(sysroot, rel)))
        .collect();
    PluginStatus {
        schema_version: SCHEMA_VERSION,
        slices,
        meminfo: read_meminfo(sysroot),
        gates: read_gates(sysroot),
        ppe_summary: read_ppe_summary(sysroot),
        legacy_netfilter: read_legacy_netfilter(sysroot),
        root_qdiscs: read_root_qdiscs(sysroot),
    }
}

fn json_escape(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_opt_u64(out: &mut String, v: Option<u64>) {
    match v {
        Some(n) => {
            let _ = write!(out, "{n}");
        }
        None => out.push_str("null"),
    }
}

fn push_opt_str(out: &mut String, v: Option<&str>) {
    match v {
        Some(s) => json_escape(out, s),
        None => out.push_str("null"),
    }
}

pub fn format_status_json(st: &PluginStatus) -> String {
    let mut out = String::with_capacity(2048);
    let _ = write!(out, "{{\"schema_version\":{},\"slices\":{{", st.schema_version);
    for (i, (key, sl)) in st.slices.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_escape(&mut out, key);
        out.push_str(":{\"mem_current_b\":");
        push_opt_u64(&mut out, sl.mem_current_b);
        out.push_str(",\"mem_high_b\":");
        push_opt_u64(&mut out, sl.mem_high_b);
        out.push_str(",\"mem_max_b\":");
        push_opt_u64(&mut out, sl.mem_max_b);
        out.push_str(",\"oom_kill\":");
        push_opt_u64(&mut out, sl.oom_kill);
        out.push_str(",\"cpuset_cpus\":");
        push_opt_str(&mut out, sl.cpuset_cpus.as_deref());
        out.push_str(",\"cpu_max\":");
        push_opt_str(&mut out, sl.cpu_max.as_deref());
        out.push_str(",\"cpu_weight\":");
        push_opt_u64(&mut out, sl.cpu_weight);
        out.push_str(",\"pids_current\":");
        push_opt_u64(&mut out, sl.pids_current);
        out.push_str(",\"pids_max\":");
        push_opt_u64(&mut out, sl.pids_max);
        out.push('}');
    }
    out.push_str("},\"meminfo\":{\"mem_total_kib\":");
    push_opt_u64(&mut out, st.meminfo.mem_total_kib);
    out.push_str(",\"mem_available_kib\":");
    push_opt_u64(&mut out, st.meminfo.mem_available_kib);
    out.push_str(",\"shmem_kib\":");
    push_opt_u64(&mut out, st.meminfo.shmem_kib);
    out.push_str(",\"s_unreclaim_kib\":");
    push_opt_u64(&mut out, st.meminfo.s_unreclaim_kib);
    out.push_str(",\"swap_total_kib\":");
    push_opt_u64(&mut out, st.meminfo.swap_total_kib);

    let g = &st.gates;
    let _ = write!(
        out,
        "}},\"gates\":{{\"flow_offloading\":{},\"flow_offloading_hw\":{},\"bridge_flow_offloading\":{},\"dae_guard\":{},\"dae_l2_intercept\":{},\"dae_offload_mark\":",
        g.flow_offloading, g.flow_offloading_hw, g.bridge_flow_offloading, g.dae_guard, g.dae_l2_intercept
    );
    json_escape(&mut out, &g.dae_offload_mark);
    out.push_str(",\"dae_offload_mask\":");
    json_escape(&mut out, &g.dae_offload_mask);
    let _ = write!(
        out,
        ",\"ai_qos_gate_opt\":{},\"xr_ai_qos_enabled\":{},\"xr_ai_qos_gate\":{},\"flow_cls_state_present\":{},\"xr_aiqos_cfg_pinned\":{},\"ai_qos_status_present\":{},\"effective_mode\":",
        g.ai_qos_gate_opt, g.xr_ai_qos_enabled, g.xr_ai_qos_gate, g.flow_cls_state_present, g.xr_aiqos_cfg_pinned, g.ai_qos_status_present
    );
    json_escape(&mut out, g.effective_mode);
    out.push_str(",\"effective_mark\":");
    push_opt_str(&mut out, g.effective_mark.as_deref());
    out.push_str(",\"effective_mask\":");
    push_opt_str(&mut out, g.effective_mask.as_deref());
    out.push_str(",\"dae_ct_mask\":");
    push_opt_str(&mut out, g.dae_ct_mask.as_deref());
    out.push_str(",\"dae_ct_mark\":");
    push_opt_str(&mut out, g.dae_ct_mark.as_deref());
    out.push_str(",\"ai_mask\":");
    push_opt_str(&mut out, g.ai_mask.as_deref());
    out.push_str(",\"ai_mark\":");
    push_opt_str(&mut out, g.ai_mark.as_deref());
    let _ = write!(out, ",\"soe_exempt\":{}}}", g.soe_exempt);

    out.push_str(",\"ppe_summary\":");
    match &st.ppe_summary {
        None => out.push_str("null"),
        Some(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_escape(&mut out, k);
                out.push(':');
                match v {
                    JsonVal::Num(n) => {
                        let _ = write!(out, "{n}");
                    }
                    JsonVal::Str(s) => json_escape(&mut out, s),
                }
            }
            out.push('}');
        }
    }

    let nf = &st.legacy_netfilter;
    let _ = write!(
        out,
        ",\"legacy_netfilter\":{{\"br_netfilter\":{},\"ip_tables\":{},\"ebtables\":{},\"ip_set\":{}}},\"root_qdiscs\":{{",
        nf.br_netfilter, nf.ip_tables, nf.ebtables, nf.ip_set
    );
    for (i, (dev, kind)) in st.root_qdiscs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_escape(&mut out, dev);
        out.push(':');
        json_escape(&mut out, kind);
    }
    out.push_str("}}");
    out
}

fn format_status_human(st: &PluginStatus) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "xr-plugin status (schema v{})", st.schema_version);
    for (name, sl) in &st.slices {
        let _ = writeln!(
            out,
            "  slice {name:<10} cpus={:<5} mem={} / max={} pids={}/{}",
            sl.cpuset_cpus.as_deref().unwrap_or("-"),
            sl.mem_current_b.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
            sl.mem_max_b.map(|v| v.to_string()).unwrap_or_else(|| "max".into()),
            sl.pids_current.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
            sl.pids_max.map(|v| v.to_string()).unwrap_or_else(|| "max".into()),
        );
    }
    let _ = writeln!(
        out,
        "  meminfo total={} KiB avail={} KiB shmem={} KiB s_unreclaim={} KiB swap={} KiB",
        st.meminfo.mem_total_kib.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
        st.meminfo.mem_available_kib.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
        st.meminfo.shmem_kib.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
        st.meminfo.s_unreclaim_kib.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
        st.meminfo.swap_total_kib.map(|v| v.to_string()).unwrap_or_else(|| "-".into()),
    );
    let _ = writeln!(
        out,
        "  gates mode={} soe_exempt={} mark={} mask={}",
        st.gates.effective_mode,
        st.gates.soe_exempt,
        st.gates.effective_mark.as_deref().unwrap_or("-"),
        st.gates.effective_mask.as_deref().unwrap_or("-"),
    );
    let nf = &st.legacy_netfilter;
    let _ = writeln!(
        out,
        "  legacy_netfilter br_netfilter={} ip_tables={} ebtables={} ip_set={}",
        nf.br_netfilter, nf.ip_tables, nf.ebtables, nf.ip_set
    );
    out
}

/// Parse Linux cpuset list syntax (`0`, `0-1`, `0-1,3`, etc.) into a list of
/// `(start, end)` inclusive ranges. Rejects empty or malformed input.
pub fn parse_cpuset_ranges(spec: &str) -> Result<Vec<(u32, u32)>, String> {
    let s = spec.trim();
    if s.is_empty() {
        return Err("empty cpuset".to_string());
    }
    let mut ranges = Vec::new();
    for part in s.split(',') {
        let p = part.trim();
        if p.is_empty() {
            return Err(format!("empty segment in cpuset '{spec}'"));
        }
        match p.split_once('-') {
            Some((a_s, b_s)) => {
                if a_s.is_empty()
                    || b_s.is_empty()
                    || !a_s.bytes().all(|b| b.is_ascii_digit())
                    || !b_s.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(format!("malformed cpuset range '{p}' in '{spec}'"));
                }
                let a: u32 = a_s
                    .parse()
                    .map_err(|_| format!("invalid cpu id '{a_s}' in '{spec}'"))?;
                let b: u32 = b_s
                    .parse()
                    .map_err(|_| format!("invalid cpu id '{b_s}' in '{spec}'"))?;
                if a > b {
                    return Err(format!("reversed cpuset range '{p}' in '{spec}'"));
                }
                ranges.push((a, b));
            }
            None => {
                if !p.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(format!("malformed cpu id '{p}' in '{spec}'"));
                }
                let id: u32 = p
                    .parse()
                    .map_err(|_| format!("invalid cpu id '{p}' in '{spec}'"))?;
                ranges.push((id, id));
            }
        }
    }
    Ok(ranges)
}

pub fn cpuset_contains(spec: &str, cpu: u32) -> Result<bool, String> {
    let ranges = parse_cpuset_ranges(spec)?;
    Ok(ranges.iter().any(|&(a, b)| cpu >= a && cpu <= b))
}

/// Strictly parse Go `runtime.parseByteCount` syntax: `^[0-9]+(([KMGT]i)?B)?$`.
/// All suffixes use powers of 1024. Rejects `K`/`KB`/`M`/`MB`/`G`/`GB`/`T`/`TB`.
pub fn parse_go_memlimit_syntax(raw: &str) -> Result<i64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty GOMEMLIMIT".to_string());
    }
    let digit_end = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_end == 0 {
        return Err(format!("invalid GOMEMLIMIT syntax '{raw}'"));
    }
    let (num_s, unit) = s.split_at(digit_end);
    let n: i64 = num_s
        .parse()
        .map_err(|_| format!("GOMEMLIMIT integer overflow '{raw}'"))?;
    let mult: i64 = match unit {
        "" | "B" => 1,
        "KiB" => 1024,
        "MiB" => 1024 * 1024,
        "GiB" => 1024 * 1024 * 1024,
        "TiB" => 1024_i64 * 1024 * 1024 * 1024,
        _ => {
            return Err(format!(
                "invalid GOMEMLIMIT unit '{unit}' in '{raw}' (Go requires B, KiB, MiB, GiB, or TiB)"
            ));
        }
    };
    n.checked_mul(mult)
        .ok_or_else(|| format!("GOMEMLIMIT byte count overflow '{raw}'"))
}

/// Validate Go `GOMEMLIMIT` separating syntax errors from policy violations.
pub fn validate_go_memlimit(val: Option<&str>, slice_mem_high_b: Option<u64>) -> Result<(), (bool, String)> {
    // Returns Err((is_operational_warn, message))
    let Some(raw) = val else {
        return Err((false, "policy: GOMEMLIMIT missing".to_string()));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err((false, "policy: GOMEMLIMIT is empty".to_string()));
    }
    if trimmed == "off" {
        return Err((
            false,
            "policy: GOMEMLIMIT=off disables soft memory fence".to_string(),
        ));
    }
    let bytes = parse_go_memlimit_syntax(trimmed).map_err(|e| (false, format!("syntax: {e}")))?;
    if bytes == GO_MEMLIMIT_MAX {
        return Err((
            false,
            format!("policy: GOMEMLIMIT={GO_MEMLIMIT_MAX} (i64::MAX) disables soft memory fence"),
        ));
    }
    match slice_mem_high_b {
        Some(high) => {
            if (bytes as u64) > high {
                Err((
                    false,
                    format!("policy: GOMEMLIMIT ({bytes} B) exceeds slice memory.high ({high} B)"),
                ))
            } else {
                Ok(())
            }
        }
        None => Err((
            true,
            "slice memory.high is unset for managed Go process".to_string(),
        )),
    }
}

pub fn validate_gogc(val: Option<&str>) -> Result<(), String> {
    let Some(raw) = val else {
        // Go default is 100, which is <= 200.
        return Ok(());
    };
    let trimmed = raw.trim();
    if trimmed == "off" {
        return Err("policy: GOGC=off disables garbage collection".to_string());
    }
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid GOGC value '{raw}'"));
    }
    let n: u64 = trimmed
        .parse()
        .map_err(|_| format!("GOGC overflow '{raw}'"))?;
    if n > GOGC_MAX {
        return Err(format!("GOGC={n} exceeds policy cap {GOGC_MAX}"));
    }
    Ok(())
}

/// Parse kernel `shmem_parse_one()` `size=` values for tmpfs mounts.
/// Supports raw bytes, `k`/`K`, `m`/`M`, `g`/`G` (powers of 1024), and `%`.
pub fn parse_tmpfs_size(raw: &str, mem_total_kib: Option<u64>) -> Result<u64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty tmpfs size".to_string());
    }
    if let Some(pct_s) = s.strip_suffix('%') {
        if pct_s.is_empty() || !pct_s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("invalid tmpfs percent size '{raw}'"));
        }
        let pct: u64 = pct_s
            .parse()
            .map_err(|_| format!("tmpfs percent overflow '{raw}'"))?;
        let total_kib =
            mem_total_kib.ok_or_else(|| format!("cannot resolve tmpfs '{raw}' without MemTotal"))?;
        let total_b = total_kib
            .checked_mul(1024)
            .ok_or_else(|| "MemTotal byte overflow".to_string())?;
        return total_b
            .checked_mul(pct)
            .map(|v| v / 100)
            .ok_or_else(|| format!("tmpfs size overflow '{raw}'"));
    }
    let (num_s, mult): (&str, u64) = match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    if num_s.is_empty() || !num_s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid tmpfs size '{raw}'"));
    }
    let n: u64 = num_s
        .parse()
        .map_err(|_| format!("tmpfs size overflow '{raw}'"))?;
    n.checked_mul(mult)
        .ok_or_else(|| format!("tmpfs size byte overflow '{raw}'"))
}

fn read_proc_environ(sysroot: &str, pid: &str) -> Option<HashMap<String, String>> {
    let bytes = fs::read(sysroot_path(sysroot, &format!("/proc/{pid}/environ"))).ok()?;
    let mut map = HashMap::new();
    for entry in bytes.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(entry);
        if let Some((k, v)) = s.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    Some(map)
}

fn resolve_tc_tool(sysroot: &str) -> String {
    if !sysroot.is_empty() {
        for base in ["/usr/sbin", "/sbin", "/usr/bin", "/bin"] {
            let p = sysroot_path(sysroot, &format!("{base}/tc"));
            if p.exists() {
                return p.to_string_lossy().into_owned();
            }
        }
    }
    "tc".to_string()
}

pub fn run_check(sysroot: &str, strict: bool, strict_tmpfs: bool, with_tc: bool) -> AuditReport {
    let mut r = AuditReport::default();
    let st = collect_status(sysroot);

    // 1. CPU2 & CPU3 exclusion
    for &(key, _rel, forbid_cpu3) in SLICE_SPECS {
        let cpus = st
            .slices
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, s)| s.cpuset_cpus.as_deref());
        match cpus {
            None => {
                r.warn_op(strict, format!("slice {key} cpuset.cpus missing"));
            }
            Some(spec) => {
                let c2 = cpuset_contains(spec, 2);
                let c3 = if forbid_cpu3 {
                    cpuset_contains(spec, 3)
                } else {
                    Ok(false)
                };
                match (c2, c3) {
                    (Err(e), _) | (_, Err(e)) => {
                        r.fail(format!("slice {key} invalid cpuset.cpus '{spec}': {e}"));
                    }
                    (Ok(true), _) => {
                        r.fail(format!("slice {key} cpuset.cpus '{spec}' violates CPU2 exclusion"));
                    }
                    (_, Ok(true)) => {
                        r.fail(format!("slice {key} cpuset.cpus '{spec}' violates CPU3 exclusion"));
                    }
                    (Ok(false), Ok(false)) => {
                        r.pass(format!("slice {key} cpuset.cpus '{spec}' respects CPU exclusions"));
                    }
                }
            }
        }
    }

    // 2. Cage integrity: app.slice/cgroup.procs empty, child memory.max set, SwapTotal == 0
    let app_procs_path = sysroot_path(sysroot, "/sys/fs/cgroup/app.slice/cgroup.procs");
    if let Ok(procs) = fs::read_to_string(&app_procs_path) {
        let pids: Vec<&str> = procs.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
        if pids.is_empty() {
            r.pass("app.slice/cgroup.procs is empty (no-internal-process satisfied)");
        } else {
            r.fail(format!(
                "app.slice/cgroup.procs must be empty, found PIDs: {}",
                pids.join(",")
            ));
        }
    } else {
        r.warn_op(strict, "app.slice/cgroup.procs missing");
    }

    let app_mem_max = st
        .slices
        .iter()
        .find(|(k, _)| *k == "app")
        .and_then(|(_, s)| s.mem_max_b);
    match app_mem_max {
        Some(v) if v <= EDGE_SLICE_MAINLINE_MAX_BYTES => {
            r.pass(format!("slice app (edge.slice) memory.max={v} <= 384 MiB mainline cap"));
        }
        Some(v) if v <= EDGE_SLICE_VPN_MAX_BYTES => {
            r.pass(format!("slice app (edge.slice) memory.max={v} <= 512 MiB vpn-edge cap"));
        }
        Some(v) => {
            r.fail(format!(
                "slice app (edge.slice) memory.max={v} exceeds 512 MiB hard cap ({EDGE_SLICE_VPN_MAX_BYTES})"
            ));
        }
        None => r.fail("slice app (edge.slice) memory.max is unset/max"),
    }

    for &(child_key, _) in APP_CHILD_SLICES {
        let mem_max = st
            .slices
            .iter()
            .find(|(k, _)| *k == child_key)
            .and_then(|(_, s)| s.mem_max_b);
        match mem_max {
            Some(v) if v <= EDGE_CHILD_SLICE_MAX_BYTES => {
                r.pass(format!("slice {child_key} memory.max={v} <= 160 MiB"));
            }
            Some(v) => {
                r.fail(format!(
                    "slice {child_key} memory.max={v} exceeds IDEA-EDGE-17 160 MiB cap ({EDGE_CHILD_SLICE_MAX_BYTES})"
                ));
            }
            None => r.fail(format!("slice {child_key} memory.max is unset/max")),
        }
    }

    match st.meminfo.swap_total_kib {
        Some(0) => r.pass("SwapTotal is 0 kB"),
        Some(n) => r.fail(format!("SwapTotal is {n} kB (expected 0)")),
        None => r.warn_op(strict, "/proc/meminfo SwapTotal missing"),
    }

    // 3. Go runtime memory fences
    let mut managed_pids: HashMap<String, &'static str> = HashMap::new();
    for &(child_key, rel) in APP_CHILD_SLICES {
        let procs_path = sysroot_path(sysroot, &format!("/sys/fs/cgroup/{rel}/cgroup.procs"));
        let Ok(procs) = fs::read_to_string(procs_path) else {
            continue;
        };
        for line in procs.lines() {
            let pid = line.trim();
            if !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) {
                managed_pids.insert(pid.to_string(), child_key);
            }
        }
    }

    let proc_dir = sysroot_path(sysroot, "/proc");
    if let Ok(entries) = fs::read_dir(proc_dir) {
        let mut pids: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .collect();
        pids.sort();

        for pid in pids {
            let comm_path = sysroot_path(sysroot, &format!("/proc/{pid}/comm"));
            let Some(comm) = read_trimmed(&comm_path) else {
                continue; // process exited (TOCTOU)
            };
            if !GO_DAEMONS.contains(&comm.as_str()) {
                continue;
            }
            let Some(&slice_key) = managed_pids.get(&pid) else {
                r.warn_op(
                    strict,
                    format!("Go daemon {comm} (pid {pid}) running outside app.slice"),
                );
                continue;
            };
            let Some(env_map) = read_proc_environ(sysroot, &pid) else {
                // Process vanished or unreadable (TOCTOU)
                continue;
            };
            let mem_high = st
                .slices
                .iter()
                .find(|(k, _)| *k == slice_key)
                .and_then(|(_, s)| s.mem_high_b);
            match validate_go_memlimit(env_map.get("GOMEMLIMIT").map(|s| s.as_str()), mem_high) {
                Ok(()) => r.pass(format!(
                    "{comm} (pid {pid}, {slice_key}) GOMEMLIMIT={}",
                    env_map.get("GOMEMLIMIT").map(|s| s.as_str()).unwrap_or("")
                )),
                Err((true, msg)) => r.warn_op(strict, format!("{comm} (pid {pid}, {slice_key}): {msg}")),
                Err((false, msg)) => r.fail(format!("{comm} (pid {pid}, {slice_key}): {msg}")),
            }
            match validate_gogc(env_map.get("GOGC").map(|s| s.as_str())) {
                Ok(()) => r.pass(format!(
                    "{comm} (pid {pid}, {slice_key}) GOGC={}",
                    env_map.get("GOGC").map(|s| s.as_str()).unwrap_or("100(default)")
                )),
                Err(msg) => r.fail(format!("{comm} (pid {pid}, {slice_key}): {msg}")),
            }
        }
    }

    // 4. Pure nftables cleanliness
    let nf = &st.legacy_netfilter;
    if nf.br_netfilter || nf.ip_tables || nf.ebtables || nf.ip_set {
        r.fail(format!(
            "legacy netfilter detected (br_netfilter={}, ip_tables={}, ebtables={}, ip_set={}; BANNED_PKGS remains authoritative for built-in modules)",
            nf.br_netfilter, nf.ip_tables, nf.ebtables, nf.ip_set
        ));
    } else {
        r.pass("pure nftables clean (no br_netfilter/ip_tables/ebtable_*/ip_set detected)");
    }

    // 5. Software TC shaper conflicts
    if with_tc {
        let tc = resolve_tc_tool(sysroot);
        let mut found_blocker = false;
        for dev in TC_CHECK_DEVS {
            let out = match Command::new(&tc)
                .args(["qdisc", "show", "dev", dev])
                .output()
            {
                Ok(o) => o,
                Err(e) => {
                    r.warn_op(strict, format!("failed to run '{tc} qdisc show dev {dev}': {e}"));
                    continue;
                }
            };
            if !out.status.success() {
                // Skip non-existent interfaces gracefully.
                continue;
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = find_blocking_tc_shaper(&stdout) {
                found_blocker = true;
                r.fail(format!("blocking TC shaper on {dev}: {line}"));
            } else {
                r.pass(format!("tc qdisc on {dev} clean"));
            }
        }
        if !found_blocker {
            r.pass("tc --with-tc shaper check clean across wan/lan2/cpu/br-lan");
        }
    } else {
        let mut any_root_issue = false;
        for (dev, kind) in &st.root_qdiscs {
            if kind == "htb" {
                any_root_issue = true;
                r.warn_root_only(
                    strict,
                    format!("root qdisc on {dev} is htb (fe/stats lacks offload flag; re-run with --with-tc)"),
                );
            } else if let Some(hit) = find_blocking_tc_shaper(&format!("qdisc {kind} 0:")) {
                any_root_issue = true;
                r.fail(format!("blocking root qdisc on {dev}: {hit}"));
            }
        }
        if !any_root_issue {
            r.pass("root_qdiscs clean (root-only zero-fork check)");
        }
        r.warn_root_only(
            strict,
            "default zero-fork check covers root qdiscs (ndev->qdisc) only; pass --with-tc to inspect child/leaf qdiscs",
        );
    }

    // 6. /tmp tmpfs size bound
    match fs::read_to_string(sysroot_path(sysroot, "/proc/mounts")) {
        Err(_) => r.warn_op(strict, "/proc/mounts unreadable"),
        Ok(mounts) => {
            let mut found_tmp = false;
            for line in mounts.lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 4 && cols[1] == "/tmp" && cols[2] == "tmpfs" {
                    found_tmp = true;
                    let size_opt = cols[3].split(',').find_map(|o| o.strip_prefix("size="));
                    match size_opt {
                        None => r.warn_policy(
                            strict_tmpfs,
                            "/tmp tmpfs mount has no explicit size= limit (procd default)",
                        ),
                        Some(raw) => match parse_tmpfs_size(raw, st.meminfo.mem_total_kib) {
                            Err(e) => r.fail(format!("/tmp tmpfs size='{raw}' parse error: {e}")),
                            Ok(bytes) if bytes > TMPFS_MAX_BYTES => r.fail(format!(
                                "/tmp tmpfs size='{raw}' ({bytes} B) exceeds {TMPFS_MAX_MIB} MiB ({TMPFS_MAX_BYTES} B)"
                            )),
                            Ok(bytes) => {
                                r.pass(format!("/tmp tmpfs size='{raw}' ({bytes} B) <= {TMPFS_MAX_MIB} MiB"));
                            }
                        },
                    }
                    break;
                }
            }
            if !found_tmp {
                r.warn_op(strict, "no /tmp tmpfs mount entry found in /proc/mounts");
            }
        }
    }

    r
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = env::var("NPU_SYSROOT").unwrap_or_default();
    let mut json = false;
    let mut strict = false;
    let mut strict_tmpfs = false;
    let mut with_tc = false;

    let cmd = args.first().map(|s| s.as_str()).unwrap_or("status");
    match cmd {
        "-h" | "--help" | "help" => {
            println!(
                "Usage: xr-box plugin <status [--json]|check [--strict] [--strict-tmpfs] [--with-tc]> [--sysroot DIR]"
            );
            return Ok(());
        }
        "--version" | "-V" => {
            println!("xr-plugin (xr-box) schema v{SCHEMA_VERSION}");
            return Ok(());
        }
        _ => {}
    }

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json = true,
            "--strict" => strict = true,
            "--strict-tmpfs" => strict_tmpfs = true,
            "--with-tc" => with_tc = true,
            "--sysroot" => {
                i += 1;
                sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box plugin <status [--json]|check [--strict] [--strict-tmpfs] [--with-tc]> [--sysroot DIR]"
                );
                return Ok(());
            }
            "--version" | "-V" => {
                println!("xr-plugin (xr-box) schema v{SCHEMA_VERSION}");
                return Ok(());
            }
            other => return Err(format!("unknown plugin option: {other}")),
        }
        i += 1;
    }

    match cmd {
        "status" => {
            let st = collect_status(&sysroot);
            if json {
                println!("{}", format_status_json(&st));
            } else {
                print!("{}", format_status_human(&st));
            }
            Ok(())
        }
        "check" => {
            let report = run_check(&sysroot, strict, strict_tmpfs, with_tc);
            for line in &report.lines {
                println!("{line}");
            }
            println!(
                "SUMMARY: pass={} warn={} policy_warn={} fail={}",
                report.passes, report.warns, report.policy_warns, report.fails
            );
            if report.is_ok() {
                Ok(())
            } else {
                Err(format!("plugin check failed with {} failure(s)", report.fails))
            }
        }
        other => Err(format!("unknown plugin subcommand '{other}' (expected status or check)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempSysroot(PathBuf);

    impl TempSysroot {
        fn new(label: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!(
                "xr-plugin-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &str {
            self.0.to_str().unwrap()
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.0.join(rel.trim_start_matches('/'));
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(p, content).unwrap();
        }

        fn write_bytes(&self, rel: &str, content: &[u8]) {
            let p = self.0.join(rel.trim_start_matches('/'));
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(p, content).unwrap();
        }

        fn mkdir(&self, rel: &str) {
            fs::create_dir_all(self.0.join(rel.trim_start_matches('/'))).unwrap();
        }

        fn populate_valid_base(&self) {
            let defaults: &[(&str, &str, &str, &str, &str, &str, &str)] = &[
                ("ctl.slice", "0-1", "150000 100000", "300", "16777216", "max", "64"),
                ("obs.slice", "0", "25000 100000", "100", "max", "max", "32"),
                ("wifi-ctl.slice", "0-1", "max 100000", "200", "max", "max", "max"),
                ("sys-ctl.slice", "0", "max 100000", "100", "max", "max", "max"),
                ("app.slice", "0-1", "160000 100000", "100", "335544320", "402653184", "256"),
                ("app.slice/proxy.slice", "0-1", "150000 100000", "150", "134217728", "167772160", "128"),
                ("app.slice/vpn.slice", "0-1", "100000 100000", "100", "100663296", "134217728", "64"),
                ("app.slice/dns.slice", "0", "50000 100000", "120", "33554432", "67108864", "64"),
            ];
            for &(rel, cpus, cmax, weight, mhigh, mmax, pmax) in defaults {
                self.write(&format!("sys/fs/cgroup/{rel}/cpuset.cpus"), cpus);
                self.write(&format!("sys/fs/cgroup/{rel}/cpu.max"), cmax);
                self.write(&format!("sys/fs/cgroup/{rel}/cpu.weight"), weight);
                self.write(&format!("sys/fs/cgroup/{rel}/memory.current"), "1024");
                self.write(&format!("sys/fs/cgroup/{rel}/memory.high"), mhigh);
                self.write(&format!("sys/fs/cgroup/{rel}/memory.max"), mmax);
                self.write(&format!("sys/fs/cgroup/{rel}/memory.events"), "low 0\noom_kill 0\n");
                self.write(&format!("sys/fs/cgroup/{rel}/pids.current"), "1");
                self.write(&format!("sys/fs/cgroup/{rel}/pids.max"), pmax);
            }
            self.write("sys/fs/cgroup/app.slice/cgroup.procs", "");
            self.write(
                "proc/meminfo",
                "MemTotal:       1930448 kB\nMemAvailable:   1600000 kB\nShmem:             1024 kB\nSUnreclaim:       40000 kB\nSwapTotal:            0 kB\n",
            );
            self.write("proc/modules", "nf_tables 12345 0 - Live 0x0\n");
            self.write("proc/mounts", "tmpfs /tmp tmpfs rw,nosuid,nodev,size=262144k 0 0\n");
        }
    }

    impl Drop for TempSysroot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // 1. cpuset range parsing and CPU2/CPU3 exclusion
    #[test]
    fn cpuset_parsing_and_exclusions() {
        assert_eq!(cpuset_contains("0", 2), Ok(false));
        assert_eq!(cpuset_contains("0-1", 2), Ok(false));
        assert_eq!(cpuset_contains("0-1", 3), Ok(false));
        assert_eq!(cpuset_contains("0-1,3", 3), Ok(true));
        assert_eq!(cpuset_contains("0-3", 2), Ok(true));
        assert_eq!(cpuset_contains("1-2", 2), Ok(true));
        assert_eq!(cpuset_contains("2", 2), Ok(true));
        assert!(parse_cpuset_ranges("").is_err());
        assert!(parse_cpuset_ranges("0-").is_err());
        assert!(parse_cpuset_ranges("2-1").is_err());
        assert!(parse_cpuset_ranges("abc").is_err());

        let sr = TempSysroot::new("cpuset");
        sr.populate_valid_base();
        assert!(run_check(sr.path(), false, true, false).is_ok());

        sr.write("sys/fs/cgroup/app.slice/proxy.slice/cpuset.cpus", "0-1,3");
        let rep = run_check(sr.path(), false, true, false);
        assert!(!rep.is_ok());
        assert!(rep.lines.iter().any(|l| l.contains("CPU3")));

        sr.write("sys/fs/cgroup/ctl.slice/cpuset.cpus", "0-2");
        let rep2 = run_check(sr.path(), false, true, false);
        assert!(rep2.lines.iter().any(|l| l.contains("ctl") && l.contains("CPU2")));
    }

    // 2. Cage integrity: app.slice/cgroup.procs, child memory.max, SwapTotal
    #[test]
    fn cage_integrity_checks() {
        let sr = TempSysroot::new("cage");
        sr.populate_valid_base();

        sr.write("sys/fs/cgroup/app.slice/cgroup.procs", "1234\n");
        let r1 = run_check(sr.path(), false, false, false);
        assert!(r1.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("cgroup.procs")));

        sr.write("sys/fs/cgroup/app.slice/cgroup.procs", "");
        sr.write("sys/fs/cgroup/app.slice/proxy.slice/memory.max", "max");
        let r2 = run_check(sr.path(), false, false, false);
        assert!(r2.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("app/proxy")));

        sr.write("sys/fs/cgroup/app.slice/proxy.slice/memory.max", "268435456");
        let r_over = run_check(sr.path(), false, false, false);
        assert!(r_over.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("160 MiB")));

        sr.write("sys/fs/cgroup/app.slice/proxy.slice/memory.max", "167772160");
        sr.write("sys/fs/cgroup/app.slice/memory.max", "536870913");
        let r_parent = run_check(sr.path(), false, false, false);
        assert!(r_parent.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("512 MiB")));

        sr.write("sys/fs/cgroup/app.slice/memory.max", "402653184");
        sr.write("proc/meminfo", "MemTotal: 1930448 kB\nSwapTotal: 524288 kB\n");
        let r3 = run_check(sr.path(), false, false, false);
        assert!(r3.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("SwapTotal")));
    }

    // 3. cgroup v2 default normalization
    #[test]
    fn cgroup_v2_default_normalization() {
        let sr = TempSysroot::new("norm");
        sr.write("sys/fs/cgroup/obs.slice/cpu.max", "max 100000\n");
        sr.write("sys/fs/cgroup/obs.slice/cpu.weight", "100\n");
        sr.write("sys/fs/cgroup/obs.slice/memory.high", "max\n");
        sr.write("sys/fs/cgroup/obs.slice/memory.events", "low 0\noom_kill 3\n");
        sr.write("sys/fs/cgroup/ctl.slice/cpu.max", "150000 100000\n");

        let st = collect_status(sr.path());
        let obs = &st.slices.iter().find(|(k, _)| *k == "obs").unwrap().1;
        assert_eq!(obs.cpu_max, None);
        assert_eq!(obs.cpu_weight, Some(100));
        assert_eq!(obs.mem_high_b, None);
        assert_eq!(obs.oom_kill, Some(3));
        assert_eq!(obs.mem_current_b, None);

        let ctl = &st.slices.iter().find(|(k, _)| *k == "ctl").unwrap().1;
        assert_eq!(ctl.cpu_max.as_deref(), Some("150000 100000"));
        assert_eq!(ctl.cpu_weight, None); // missing file -> null
    }

    // 4. Escaped Go daemon warns in default mode and fails in --strict
    #[test]
    fn escaped_go_daemon_warn_and_strict_fail() {
        let sr = TempSysroot::new("escape");
        sr.populate_valid_base();
        sr.write("proc/4242/comm", "dae\n");
        let r_def = run_check(sr.path(), false, false, false);
        assert!(r_def.is_ok());
        assert!(r_def.lines.iter().any(|l| l.starts_with("WARN:") && l.contains("dae")));

        let r_strict = run_check(sr.path(), true, false, false);
        assert!(!r_strict.is_ok());
        assert!(r_strict.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("dae")));
    }

    // 5. GOMEMLIMIT syntax validation
    #[test]
    fn gomemlimit_syntax_validation() {
        assert_eq!(parse_go_memlimit_syntax("1024"), Ok(1024));
        assert_eq!(parse_go_memlimit_syntax("1024B"), Ok(1024));
        assert_eq!(parse_go_memlimit_syntax("512KiB"), Ok(512 * 1024));
        assert_eq!(parse_go_memlimit_syntax("128MiB"), Ok(128 * 1024 * 1024));
        assert_eq!(parse_go_memlimit_syntax("1GiB"), Ok(1024 * 1024 * 1024));
        assert_eq!(parse_go_memlimit_syntax("1TiB"), Ok(1024_i64 * 1024 * 1024 * 1024));

        for bad in ["256M", "256MB", "100K", "100KB", "1G", "1GB", "1T", "1TB", "-1B", "abc", ""] {
            assert!(
                parse_go_memlimit_syntax(bad).is_err(),
                "expected syntax error for '{bad}'"
            );
        }
    }

    // 6. GOMEMLIMIT policy validation (distinct from syntax)
    #[test]
    fn gomemlimit_policy_validation() {
        let high = Some(201_326_592_u64); // 192 MiB
        assert!(validate_go_memlimit(Some("128MiB"), high).is_ok());
        assert!(validate_go_memlimit(Some("192MiB"), high).is_ok());

        for bad_policy in [None, Some(""), Some("off"), Some("9223372036854775807"), Some("200MiB")] {
            let err = validate_go_memlimit(bad_policy, high).unwrap_err();
            assert!(!err.0, "expected policy FAIL for {bad_policy:?}");
            assert!(err.1.starts_with("policy:"), "expected policy prefix for {bad_policy:?}: {}", err.1);
        }

        // Missing slice memory.high -> operational WARN
        let warn = validate_go_memlimit(Some("128MiB"), None).unwrap_err();
        assert!(warn.0);
    }

    // 7. GOGC validation
    #[test]
    fn gogc_validation() {
        assert!(validate_gogc(None).is_ok());
        assert!(validate_gogc(Some("100")).is_ok());
        assert!(validate_gogc(Some("200")).is_ok());
        assert!(validate_gogc(Some("201")).is_err());
        assert!(validate_gogc(Some("500")).is_err());
        let off = validate_gogc(Some("off")).unwrap_err();
        assert!(off.starts_with("policy:"));
    }

    // 8. Rust process easytier-core in vpn.slice without GOMEMLIMIT passes
    #[test]
    fn rust_easytier_core_exempt_from_gomemlimit() {
        let sr = TempSysroot::new("easytier");
        sr.populate_valid_base();
        sr.write("sys/fs/cgroup/app.slice/vpn.slice/cgroup.procs", "5555\n");
        sr.write("proc/5555/comm", "easytier-core\n");
        sr.write_bytes("proc/5555/environ", b"PATH=/usr/bin\0");

        let r = run_check(sr.path(), false, false, false);
        assert!(r.is_ok(), "unexpected failures: {:?}", r.lines);
    }

    // 9. legacy_netfilter detection (exact semantics)
    #[test]
    fn legacy_netfilter_detection() {
        let sr = TempSysroot::new("nf");
        sr.write("proc/net/ip_tables_names", ""); // empty file existence must flag true
        sr.mkdir("sys/module/br_netfilter");
        sr.write("proc/modules", "ebtable_filter 16384 0 - Live 0x0\nip_set_hash_ip 32768 0 - Live 0x0\n");
        let nf = read_legacy_netfilter(sr.path());
        assert!(nf.br_netfilter);
        assert!(nf.ip_tables);
        assert!(nf.ebtables);
        assert!(!nf.ip_set, "ip_set_hash_ip must not false-match ip_set");

        sr.write("proc/modules", "ip_set 49152 0 - Live 0x0\n");
        let nf2 = read_legacy_netfilter(sr.path());
        assert!(nf2.ip_set);
        assert!(!nf2.ebtables);

        let sr3 = TempSysroot::new("nf_sysmod");
        sr3.mkdir("sys/module/ip_tables");
        assert!(read_legacy_netfilter(sr3.path()).ip_tables);
    }

    // 10. --with-tc invokes mock tc including cpu device
    #[cfg(unix)]
    #[test]
    fn with_tc_mock_checks_cpu_cake_and_allows_offloaded_htb() {
        use std::os::unix::fs::PermissionsExt;
        let _exec_guard = crate::hotplug::tests::lock_exec();
        let sr = TempSysroot::new("tc");
        sr.populate_valid_base();
        let tc_path = sr.0.join("usr/sbin/tc");
        fs::create_dir_all(tc_path.parent().unwrap()).unwrap();
        let script = r#"#!/bin/sh
dev="$4"
echo "$dev" >> "$0.calls"
case "$dev" in
  wan) echo "qdisc htb 1: root refcnt 2 r2q 10 default 0x0 offload" ;;
  cpu) echo "qdisc cake 8001: parent 1:1 bandwidth 500Mbit" ;;
  *) echo "qdisc fq_codel 0: root refcnt 2" ;;
esac
"#;
        fs::write(&tc_path, script).unwrap();
        let mut perms = fs::metadata(&tc_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&tc_path, perms).unwrap();

        let rep = run_check(sr.path(), false, false, true);
        assert!(!rep.is_ok());
        assert!(rep.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("cpu") && l.contains("cake")));
        assert!(rep.lines.iter().any(|l| l.starts_with("PASS:") && l.contains("wan")));
        let calls = fs::read_to_string(sr.0.join("usr/sbin/tc.calls")).unwrap();
        assert!(calls.lines().any(|l| l == "cpu"));
    }

    // 11. Omitting --with-tc emits WARN(root-only), promoted by --strict
    #[test]
    fn default_without_with_tc_warns_root_only() {
        let sr = TempSysroot::new("rootonly");
        sr.populate_valid_base();
        let r_def = run_check(sr.path(), false, false, false);
        assert!(r_def.is_ok());
        assert!(r_def.lines.iter().any(|l| l.starts_with("WARN(root-only):")));

        let r_strict = run_check(sr.path(), true, false, false);
        assert!(!r_strict.is_ok());
        assert!(r_strict.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("root qdiscs")));
    }

    // 12. /tmp tmpfs size parsing & --strict-tmpfs independence
    #[test]
    fn tmpfs_bounds_and_strict_tmpfs() {
        assert_eq!(parse_tmpfs_size("4194304k", None), Ok(4 * 1024 * 1024 * 1024));
        assert_eq!(parse_tmpfs_size("262144k", None), Ok(256 * 1024 * 1024));
        assert_eq!(parse_tmpfs_size("50%", Some(1_930_448)), Ok(1_930_448 * 1024 / 2));
        assert_eq!(parse_tmpfs_size("10%", Some(1_930_448)), Ok(1_930_448 * 1024 * 10 / 100));

        let sr = TempSysroot::new("tmpfs");
        sr.populate_valid_base();
        sr.write("proc/mounts", "tmpfs /tmp tmpfs rw,nosuid,nodev 0 0\n");

        // Without --strict-tmpfs, WARN(policy) stays OK even under --strict (with --with-tc)
        let r_warn = run_check(sr.path(), false, false, false);
        assert!(r_warn.is_ok());
        assert!(r_warn.lines.iter().any(|l| l.starts_with("WARN(policy):")));

        let r_strict_tmp = run_check(sr.path(), false, true, false);
        assert!(!r_strict_tmp.is_ok());
        assert!(r_strict_tmp.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("no explicit size=")));

        sr.write("proc/mounts", "tmpfs /tmp tmpfs rw,size=4194304k 0 0\n");
        let r_big = run_check(sr.path(), false, false, false);
        assert!(!r_big.is_ok());
        assert!(r_big.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("exceeds 512 MiB")));

        sr.write("proc/mounts", "tmpfs /tmp tmpfs rw,size=50% 0 0\n");
        let r_pct_big = run_check(sr.path(), false, false, false);
        assert!(!r_pct_big.is_ok());

        sr.write("proc/mounts", "tmpfs /tmp tmpfs rw,size=10% 0 0\n");
        let r_pct_ok = run_check(sr.path(), false, true, false);
        assert!(r_pct_ok.is_ok());
    }

    // 13. Direct UCI parsing edge cases
    #[test]
    fn uci_parser_quotes_comments_and_lists() {
        let cfg = r#"
# full line comment
config defaults
    option dae_guard '1' # inline comment
    option flow_offloading "yes"
    option note "keep # inside quotes"
    list dae_guard '0'
    option dae_offload_mark 0x40000000

config zone
    option name 'lan'
    option dae_guard '0'
"#;
        let opts = parse_uci_section_options(cfg, "defaults");
        assert_eq!(opts.get("dae_guard").map(|s| s.as_str()), Some("1"));
        assert_eq!(opts.get("flow_offloading").map(|s| s.as_str()), Some("yes"));
        assert_eq!(opts.get("note").map(|s| s.as_str()), Some("keep # inside quotes"));
        assert_eq!(opts.get("dae_offload_mark").map(|s| s.as_str()), Some("0x40000000"));
        assert!(opts.get("name").is_none());
    }

    // 14. All four effective_mode values for gates
    #[test]
    fn gates_all_four_effective_modes() {
        let sr = TempSysroot::new("gates");
        // unconditional
        sr.write("etc/config/firewall", "config defaults\n\toption flow_offloading '1'\n");
        let g0 = read_gates(sr.path());
        assert_eq!(g0.effective_mode, "unconditional");
        assert!(!g0.soe_exempt);
        assert_eq!(g0.effective_mark, None);
        assert_eq!(g0.effective_mask, None);

        // dae_only
        sr.write(
            "etc/config/firewall",
            "config defaults\n\toption dae_guard '1'\n\toption dae_offload_mark '0x40000000'\n\toption dae_offload_mask '0x40000000'\n",
        );
        let g1 = read_gates(sr.path());
        assert_eq!(g1.effective_mode, "dae_only");
        assert!(g1.soe_exempt);
        assert_eq!(g1.effective_mark.as_deref(), Some("0x40000000"));
        assert_eq!(g1.dae_ct_mark.as_deref(), Some("0x40000000"));
        assert_eq!(g1.ai_mark, None);

        // auto_gate without state/map must NOT engage
        sr.write("etc/config/firewall", "config defaults\n\toption flow_offloading '1'\n");
        sr.write("etc/config/xr-ai-qos", "config global\n\toption enabled '1'\n\toption ai_qos_gate '1'\n");
        let g_no_state = read_gates(sr.path());
        assert_eq!(g_no_state.effective_mode, "unconditional");

        // ai_only (auto_gate with state + pinned map)
        sr.write("var/run/xr1710g-flow-cls.state", "active\n");
        sr.write("sys/fs/bpf/tc/globals/xr_aiqos_cfg", "pinned");
        let g2 = read_gates(sr.path());
        assert_eq!(g2.effective_mode, "ai_only");
        assert!(g2.soe_exempt);
        assert_eq!(g2.effective_mark.as_deref(), Some("0x20000000"));
        assert_eq!(g2.ai_mark.as_deref(), Some("0x20000000"));
        assert_eq!(g2.dae_ct_mark, None);

        // combined
        sr.write(
            "etc/config/firewall",
            "config defaults\n\toption dae_guard '1'\n\toption dae_offload_mark '0x40000000'\n\toption dae_offload_mask '0x40000000'\n",
        );
        let g3 = read_gates(sr.path());
        assert_eq!(g3.effective_mode, "combined");
        assert!(g3.soe_exempt);
        assert_eq!(g3.effective_mark.as_deref(), Some("0x60000000"));
        assert_eq!(g3.effective_mask.as_deref(), Some("0x60000000"));
        assert_eq!(g3.dae_ct_mark.as_deref(), Some("0x40000000"));
        assert_eq!(g3.ai_mark.as_deref(), Some("0x20000000"));
    }

    // 15. JSON escaping & exact 7 top-level keys
    #[test]
    fn json_escaping_and_seven_top_level_keys() {
        let mut esc = String::new();
        json_escape(&mut esc, "a\"b\\c\nd\x01");
        assert_eq!(esc, "\"a\\\"b\\\\c\\nd\\u0001\"");

        let sr = TempSysroot::new("json");
        sr.populate_valid_base();
        sr.write("sys/kernel/debug/ppe/summary", "PPE0 entries: 12\nmode: \"fast\"\n");
        sr.write("sys/kernel/debug/fe/stats", "qdisc wan fq_codel\nqdisc lan2 mq\n");
        let st = collect_status(sr.path());
        let json = format_status_json(&st);
        assert!(!json.contains('\n'));
        for key in [
            "\"schema_version\":1",
            "\"slices\":{",
            "\"meminfo\":{",
            "\"gates\":{",
            "\"ppe_summary\":{",
            "\"legacy_netfilter\":{",
            "\"root_qdiscs\":{",
        ] {
            assert!(json.contains(key), "missing key fragment {key}");
        }
        assert!(json.contains("\\\"fast\\\""));
        assert_eq!(st.root_qdiscs.get("wan").map(|s| s.as_str()), Some("fq_codel"));
    }

    // 16. Missing ppe/summary -> null, missing fe/stats -> {}
    #[test]
    fn missing_debugfs_files_graceful() {
        let sr = TempSysroot::new("nodebugfs");
        let st = collect_status(sr.path());
        assert!(st.ppe_summary.is_none());
        assert!(st.root_qdiscs.is_empty());
        let json = format_status_json(&st);
        assert!(json.contains("\"ppe_summary\":null"));
        assert!(json.contains("\"root_qdiscs\":{}"));
    }

    // 17. Managed Go daemon passes with valid GOMEMLIMIT & GOGC
    #[test]
    fn managed_go_daemon_passes_with_valid_fences() {
        let sr = TempSysroot::new("go_ok");
        sr.populate_valid_base();
        sr.write("sys/fs/cgroup/app.slice/proxy.slice/cgroup.procs", "7777\n");
        sr.write("proc/7777/comm", "dae\n");
        sr.write_bytes("proc/7777/environ", b"GOMEMLIMIT=96MiB\0GOGC=100\0");
        let r = run_check(sr.path(), false, true, false);
        assert!(r.is_ok(), "unexpected failures: {:?}", r.lines);
        assert!(r.lines.iter().any(|l| l.starts_with("PASS:") && l.contains("GOMEMLIMIT=96MiB")));
    }

    // 18. Managed Go daemon fails on bad GOMEMLIMIT / GOGC
    #[test]
    fn managed_go_daemon_fails_on_bad_fences() {
        let sr = TempSysroot::new("go_bad");
        sr.populate_valid_base();
        sr.write("sys/fs/cgroup/app.slice/proxy.slice/cgroup.procs", "8888\n");
        sr.write("proc/8888/comm", "dae\n");
        sr.write_bytes("proc/8888/environ", b"GOMEMLIMIT=256M\0GOGC=off\0");
        let r = run_check(sr.path(), false, false, false);
        assert!(!r.is_ok());
        assert!(r.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("syntax:")));
        assert!(r.lines.iter().any(|l| l.starts_with("FAIL:") && l.contains("GOGC=off")));
    }

    // 19. Invalid dae_offload_mark/mask falls back to 0x40000000
    #[test]
    fn invalid_dae_mark_mask_falls_back_to_default() {
        let sr = TempSysroot::new("mark_fb");
        sr.write(
            "etc/config/firewall",
            "config defaults\n\toption dae_guard '1'\n\toption dae_offload_mark '0x00000001'\n\toption dae_offload_mask '0x00000002'\n",
        );
        let g = read_gates(sr.path());
        assert_eq!(g.effective_mode, "dae_only");
        assert_eq!(g.dae_offload_mark, "0x40000000");
        assert_eq!(g.dae_offload_mask, "0x40000000");
    }

    // 19b. Reserved AI-QoS / FlowSense mark bits (0x20000000 | 0x80000000 = 0xA0000000)
    // must fall back to 0x40000000/0x40000000, matching fw4.uc and dae_guard.rs.
    #[test]
    fn reserved_dae_mark_mask_bits_fall_back_to_default() {
        let conflicting: &[(&str, &str)] = &[
            ("0x20000000", "0x20000000"),
            ("0x80000000", "0x80000000"),
            ("0xa0000000", "0xa0000000"),
            ("0xA0000000", "0xA0000000"),
            ("0x60000000", "0x60000000"),
            ("0x00000000", "0x20000000"),
            ("0x00000000", "0x80000000"),
            ("0x40000000", "0x60000000"),
            ("0x40000000", "0xc0000000"),
            ("0x40000000", "0xffffffff"),
            ("0x20000000", "0x40000000"),
            ("0x80000000", "0x40000000"),
            ("0x00000000", "0x00000000"),
        ];
        for (idx, &(mark, mask)) in conflicting.iter().enumerate() {
            let sr = TempSysroot::new(&format!("mark_rsv_{idx}"));
            sr.write(
                "etc/config/firewall",
                &format!(
                    "config defaults\n\toption dae_guard '1'\n\toption dae_offload_mark '{mark}'\n\toption dae_offload_mask '{mask}'\n"
                ),
            );
            let g = read_gates(sr.path());
            assert_eq!(g.effective_mode, "dae_only", "case {mark}/{mask}");
            assert_eq!(g.dae_offload_mark, "0x40000000", "case {mark}/{mask}");
            assert_eq!(g.dae_offload_mask, "0x40000000", "case {mark}/{mask}");
            assert_eq!(g.effective_mark.as_deref(), Some("0x40000000"), "case {mark}/{mask}");
            assert_eq!(g.effective_mask.as_deref(), Some("0x40000000"), "case {mark}/{mask}");
            assert_eq!(g.dae_ct_mark.as_deref(), Some("0x40000000"), "case {mark}/{mask}");
            assert_eq!(g.dae_ct_mask.as_deref(), Some("0x40000000"), "case {mark}/{mask}");
            assert!(!crate::dae_guard::valid_mark_mask(mark, mask), "dae_guard mismatch for {mark}/{mask}");

            // Combined mode (ai_qos_gate active) must also combine fallback 0x40000000 | 0x20000000 = 0x60000000.
            sr.write(
                "etc/config/xr-ai-qos",
                "config global\n\toption enabled '1'\n\toption ai_qos_gate '1'\n",
            );
            sr.write("var/run/xr1710g-flow-cls.state", "active\n");
            sr.write("sys/fs/bpf/tc/globals/xr_aiqos_cfg", "pinned");
            let gc = read_gates(sr.path());
            assert_eq!(gc.effective_mode, "combined", "combined case {mark}/{mask}");
            assert_eq!(gc.dae_offload_mark, "0x40000000", "combined case {mark}/{mask}");
            assert_eq!(gc.dae_offload_mask, "0x40000000", "combined case {mark}/{mask}");
            assert_eq!(gc.effective_mark.as_deref(), Some("0x60000000"), "combined case {mark}/{mask}");
            assert_eq!(gc.effective_mask.as_deref(), Some("0x60000000"), "combined case {mark}/{mask}");
        }

        // Valid non-overlapping custom mark/mask pairs must remain accepted.
        let allowed: &[(&str, &str, &str, &str)] = &[
            ("0x40000000", "0x40000000", "0x40000000", "0x40000000"),
            ("0x10000000", "0x10000000", "0x10000000", "0x10000000"),
            ("0x40000000", "0x50000000", "0x40000000", "0x50000000"),
            ("0x0", "0x40000000", "0x0", "0x40000000"),
            ("0x5fffffff", "0x5fffffff", "0x5fffffff", "0x5fffffff"),
            ("0x00000001", "0x00000001", "0x1", "0x1"),
        ];
        for (idx, &(mark, mask, exp_mark, exp_mask)) in allowed.iter().enumerate() {
            let sr = TempSysroot::new(&format!("mark_ok_{idx}"));
            sr.write(
                "etc/config/firewall",
                &format!(
                    "config defaults\n\toption dae_guard '1'\n\toption dae_offload_mark '{mark}'\n\toption dae_offload_mask '{mask}'\n"
                ),
            );
            let g = read_gates(sr.path());
            assert_eq!(g.effective_mode, "dae_only", "allowed case {mark}/{mask}");
            assert_eq!(g.dae_offload_mark, exp_mark, "allowed case {mark}/{mask}");
            assert_eq!(g.dae_offload_mask, exp_mask, "allowed case {mark}/{mask}");
            assert!(crate::dae_guard::valid_mark_mask(mark, mask), "dae_guard mismatch for {mark}/{mask}");
        }
    }

    // 20. Explicit firewall.@defaults[0].ai_qos_gate=1 must fail-open unless
    // both classifier state file and pinned xr_aiqos_cfg map exist (Round 3 fw4.uc).
    #[test]
    fn explicit_ai_qos_gate_fails_open_without_state_or_pin() {
        // Missing both state and pin -> unconditional (never ai_only / soe_exempt)
        let sr_none = TempSysroot::new("gates_exp_none");
        sr_none.write(
            "etc/config/firewall",
            "config defaults\n\toption flow_offloading '1'\n\toption ai_qos_gate '1'\n",
        );
        let g_none = read_gates(sr_none.path());
        assert!(g_none.ai_qos_gate_opt);
        assert!(!g_none.flow_cls_state_present);
        assert!(!g_none.xr_aiqos_cfg_pinned);
        assert_eq!(g_none.effective_mode, "unconditional");
        assert!(!g_none.soe_exempt);
        assert_eq!(g_none.effective_mark, None);
        assert_eq!(g_none.effective_mask, None);
        assert_eq!(g_none.ai_mask, None);
        assert_eq!(g_none.ai_mark, None);

        // State present only (pin missing) -> unconditional
        let sr_state = TempSysroot::new("gates_exp_state");
        sr_state.write(
            "etc/config/firewall",
            "config defaults\n\toption flow_offloading '1'\n\toption ai_qos_gate '1'\n",
        );
        sr_state.write("var/run/xr1710g-flow-cls.state", "active\n");
        let g_state = read_gates(sr_state.path());
        assert!(g_state.flow_cls_state_present);
        assert!(!g_state.xr_aiqos_cfg_pinned);
        assert_eq!(g_state.effective_mode, "unconditional");
        assert!(!g_state.soe_exempt);

        // Pin present only (state missing) -> unconditional
        let sr_pin = TempSysroot::new("gates_exp_pin");
        sr_pin.write(
            "etc/config/firewall",
            "config defaults\n\toption flow_offloading '1'\n\toption ai_qos_gate '1'\n",
        );
        sr_pin.write("sys/fs/bpf/tc/globals/xr_aiqos_cfg", "pinned");
        let g_pin = read_gates(sr_pin.path());
        assert!(!g_pin.flow_cls_state_present);
        assert!(g_pin.xr_aiqos_cfg_pinned);
        assert_eq!(g_pin.effective_mode, "unconditional");
        assert!(!g_pin.soe_exempt);

        // With dae_guard=1 and explicit ai_qos_gate=1, missing pin -> dae_only (not combined)
        let sr_dae = TempSysroot::new("gates_exp_dae_nopin");
        sr_dae.write(
            "etc/config/firewall",
            "config defaults\n\toption dae_guard '1'\n\toption ai_qos_gate '1'\n",
        );
        sr_dae.write("var/run/xr1710g-flow-cls.state", "active\n");
        let g_dae = read_gates(sr_dae.path());
        assert_eq!(g_dae.effective_mode, "dae_only");
        assert_eq!(g_dae.effective_mark.as_deref(), Some("0x40000000"));
        assert_eq!(g_dae.effective_mask.as_deref(), Some("0x40000000"));
        assert_eq!(g_dae.ai_mask, None);
        assert_eq!(g_dae.ai_mark, None);
        assert!(g_dae.soe_exempt);

        // Both state and pin present -> explicit ai_qos_gate engages (even without xr-ai-qos)
        sr_dae.write("sys/fs/bpf/tc/globals/xr_aiqos_cfg", "pinned");
        let g_comb = read_gates(sr_dae.path());
        assert_eq!(g_comb.effective_mode, "combined");
        assert_eq!(g_comb.effective_mark.as_deref(), Some("0x60000000"));
        assert_eq!(g_comb.effective_mask.as_deref(), Some("0x60000000"));
        assert_eq!(g_comb.ai_mark.as_deref(), Some("0x20000000"));
        assert!(g_comb.soe_exempt);

        sr_state.write("sys/fs/bpf/tc/globals/xr_aiqos_cfg", "pinned");
        let g_ai = read_gates(sr_state.path());
        assert_eq!(g_ai.effective_mode, "ai_only");
        assert_eq!(g_ai.effective_mark.as_deref(), Some("0x20000000"));
        assert_eq!(g_ai.effective_mask.as_deref(), Some("0x20000000"));
        assert!(g_ai.soe_exempt);
    }

    // 21. xr-ai-qos multi-global section iteration and strict "1" equality
    // aligned with fw4.uc ai_qos_gate_enabled().
    #[test]
    fn xr_ai_qos_multi_global_and_strict_one_parity() {
        let setup_attached = |sr: &TempSysroot| {
            sr.write("etc/config/firewall", "config defaults\n\toption flow_offloading '1'\n");
            sr.write("var/run/xr1710g-flow-cls.state", "active\n");
            sr.write("sys/fs/bpf/tc/globals/xr_aiqos_cfg", "pinned");
        };

        // First global disabled, second global strictly enabled -> ai_only
        let sr_second = TempSysroot::new("ai_multi_second");
        setup_attached(&sr_second);
        sr_second.write(
            "etc/config/xr-ai-qos",
            "config global 'first'\n\toption enabled '0'\n\toption ai_qos_gate '0'\n\n\
             config global 'second'\n\toption enabled '1'\n\toption ai_qos_gate '1'\n",
        );
        let g_second = read_gates(sr_second.path());
        assert!(g_second.xr_ai_qos_enabled);
        assert!(g_second.xr_ai_qos_gate);
        assert_eq!(g_second.effective_mode, "ai_only");
        assert_eq!(g_second.effective_mark.as_deref(), Some("0x20000000"));
        assert!(g_second.soe_exempt);

        // First global strictly enabled, second disabled -> must remain ai_only
        let sr_first = TempSysroot::new("ai_multi_first");
        setup_attached(&sr_first);
        sr_first.write(
            "etc/config/xr-ai-qos",
            "config global 'first'\n\toption enabled '1'\n\toption ai_qos_gate '1'\n\n\
             config global 'second'\n\toption enabled '0'\n\toption ai_qos_gate '0'\n",
        );
        let g_first = read_gates(sr_first.path());
        assert!(g_first.xr_ai_qos_enabled);
        assert!(g_first.xr_ai_qos_gate);
        assert_eq!(g_first.effective_mode, "ai_only");
        assert!(g_first.soe_exempt);

        // Split across two sections must NOT combine into auto-gate
        let sr_split = TempSysroot::new("ai_multi_split");
        setup_attached(&sr_split);
        sr_split.write(
            "etc/config/xr-ai-qos",
            "config global 'a'\n\toption enabled '1'\n\toption ai_qos_gate '0'\n\n\
             config global 'b'\n\toption enabled '0'\n\toption ai_qos_gate '1'\n",
        );
        let g_split = read_gates(sr_split.path());
        assert!(g_split.xr_ai_qos_enabled);
        assert!(!g_split.xr_ai_qos_gate);
        assert_eq!(g_split.effective_mode, "unconditional");
        assert!(!g_split.soe_exempt);

        // Non-global section with 1/1 must be ignored
        let sr_other = TempSysroot::new("ai_multi_other");
        setup_attached(&sr_other);
        sr_other.write(
            "etc/config/xr-ai-qos",
            "config policy 'p'\n\toption enabled '1'\n\toption ai_qos_gate '1'\n",
        );
        let g_other = read_gates(sr_other.path());
        assert!(!g_other.xr_ai_qos_enabled);
        assert!(!g_other.xr_ai_qos_gate);
        assert_eq!(g_other.effective_mode, "unconditional");

        // Non-"1" truthy values and list directives must NOT activate auto-gate
        for (idx, (en, gt)) in [
            ("true", "1"),
            ("yes", "1"),
            ("on", "1"),
            ("1", "true"),
            ("1", "yes"),
            ("1", "on"),
            (" 1 ", "1"),
            ("1", " 1 "),
            ("01", "1"),
        ]
        .iter()
        .enumerate()
        {
            let sr = TempSysroot::new(&format!("ai_nonstrict_{idx}"));
            setup_attached(&sr);
            sr.write(
                "etc/config/xr-ai-qos",
                &format!("config global\n\toption enabled '{en}'\n\toption ai_qos_gate '{gt}'\n"),
            );
            let g = read_gates(sr.path());
            assert_eq!(g.effective_mode, "unconditional", "case enabled='{en}' gate='{gt}'");
            assert!(!g.soe_exempt, "case enabled='{en}' gate='{gt}'");
        }

        let sr_list = TempSysroot::new("ai_list_ignored");
        setup_attached(&sr_list);
        sr_list.write(
            "etc/config/xr-ai-qos",
            "config global\n\tlist enabled '1'\n\tlist ai_qos_gate '1'\n",
        );
        let g_list = read_gates(sr_list.path());
        assert!(!g_list.xr_ai_qos_enabled);
        assert!(!g_list.xr_ai_qos_gate);
        assert_eq!(g_list.effective_mode, "unconditional");

        // First section uses loose 'yes'/'on', second uses strict '1'/'1' -> active
        let sr_mixed = TempSysroot::new("ai_multi_mixed");
        setup_attached(&sr_mixed);
        sr_mixed.write(
            "etc/config/xr-ai-qos",
            "config global 'loose'\n\toption enabled 'yes'\n\toption ai_qos_gate 'on'\n\n\
             config global 'strict'\n\toption enabled '1'\n\toption ai_qos_gate '1'\n",
        );
        let g_mixed = read_gates(sr_mixed.path());
        assert!(g_mixed.xr_ai_qos_enabled);
        assert!(g_mixed.xr_ai_qos_gate);
        assert_eq!(g_mixed.effective_mode, "ai_only");

        // Multi-global active section still fails open without classifier state/pin
        let sr_nopin = TempSysroot::new("ai_multi_nopin");
        sr_nopin.write("etc/config/firewall", "config defaults\n\toption flow_offloading '1'\n");
        sr_nopin.write(
            "etc/config/xr-ai-qos",
            "config global 'a'\n\toption enabled '0'\n\n\
             config global 'b'\n\toption enabled '1'\n\toption ai_qos_gate '1'\n",
        );
        let g_nopin = read_gates(sr_nopin.path());
        assert!(g_nopin.xr_ai_qos_enabled);
        assert!(g_nopin.xr_ai_qos_gate);
        assert_eq!(g_nopin.effective_mode, "unconditional");
        assert!(!g_nopin.soe_exempt);
    }
}
