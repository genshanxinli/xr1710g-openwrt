//! `xr-box dae-guard` — pure-Rust replacement for `npu-moonshot-dae-guard`.
//!
//! Verifies Path A: dae DIRECT + fw4 flowtable + PPE offload, coordinates
//! the dae conditional flow-offload mark exemption with fw4, checks TC shapers
//! (allowing hardware-offloaded HTB while blocking software shapers), and
//! performs strict Read-Modify-Write on `MIB30` bit 2 (`WIFI_RX_PPE_BYPASS`).

use std::fs;
use std::process::Command;

use crate::abi::{
    MIB30_FLAG_WIFI_RX_PPE_BYPASS, MIB30_IDX, MIB30_MAGIC_MASK, MIB30_MAGIC_SHIFT,
    MIB30_V2_MAGIC, MIB30_VALID_FLAGS_MASK, NPU_CTL_DEVICE,
};
use crate::common::{extract_flowtable_devices, read_board_name, sysroot_path, valid_ifname};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

pub const PPPOE_FLOWTABLE_PATH: &str = "/etc/hotplug.d/firewall/54-pppoe-flowtable";
pub const DAE_OFFLOAD_MARK: &str = "0x40000000";
pub const DAE_OFFLOAD_MASK: &str = "0x40000000";

const BLOCKING_SW_QDISCS: &[&str] = &[
    "cake", "cake_mq", "tbf", "hfsc", "netem", "mqprio", "cbs", "etf", "taprio",
];

/// Parse a u32 mark value (decimal or 0x hex, <= 0xFFFFFFFF).
pub fn parse_mark_value(spec: &str) -> Option<u32> {
    let s = spec.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()
    } else {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<u32>().ok()
    }
}

/// Global skb->mark bits reserved for AI QoS delay-gate (BIT 29 = 0x2000_0000)
/// and opt-in legacy FlowSense elephant mark (BIT 31 = 0x8000_0000). DAE
/// offload mark/mask must never overlap these bits.
pub const DAE_RESERVED_MARK_BITS: u32 = 0x2000_0000 | 0x8000_0000;

/// Validate a mark spec (`MARK` or `MARK/MASK`), enforcing 32-bit range,
/// non-zero mask covering all mark bits, and mutual exclusion with
/// `DAE_RESERVED_MARK_BITS`.
#[cfg(test)]
pub fn valid_mark_spec(spec: &str) -> bool {
    let s = spec.trim();
    if s.is_empty() || s.starts_with('!') {
        return false;
    }
    match s.split_once('/') {
        Some((mark, mask)) => valid_mark_mask(mark, mask),
        None => parse_mark_value(s).is_some_and(|v| v != 0 && (v & DAE_RESERVED_MARK_BITS) == 0),
    }
}

pub fn valid_mark_mask(mark: &str, mask: &str) -> bool {
    let (Some(m), Some(k)) = (parse_mark_value(mark), parse_mark_value(mask)) else {
        return false;
    };
    k != 0
        && (m & !k) == 0
        && (m & DAE_RESERVED_MARK_BITS) == 0
        && (k & DAE_RESERVED_MARK_BITS) == 0
}

/// Check if an nftables forward chain contains positive mark allow-list gating
/// for either `flow add @ft` (Linux 7.4 nft output) or `flow offload @ft`.
pub fn has_positive_flow_offload_gating(chain: &str) -> bool {
    chain.lines().any(|line| {
        let has_flow = line.contains("flow add @ft") || line.contains("flow offload @ft");
        has_flow
            && (line.contains("meta mark &") || line.contains("ct mark &"))
            && line.contains("==")
            && !line.contains("!=")
    })
}

/// Inspect `tc qdisc show dev <dev>` output and return any blocking software
/// shaper line. Hardware-offloaded `htb ... offload` and `fq_codel`/`fq`/`mq`/`clsact`
/// are permitted; un-offloaded `htb` and software shapers (`cake`/`tbf`/`hfsc`/etc.)
/// are flagged.
pub fn find_blocking_tc_shaper(qdisc_output: &str) -> Option<String> {
    for line in qdisc_output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        // Format: "qdisc <kind> <handle> ..."
        let kind = if tokens.first() == Some(&"qdisc") {
            tokens.get(1).copied().unwrap_or("")
        } else {
            tokens.first().copied().unwrap_or("")
        };
        if kind == "htb" {
            // Allow hardware-offloaded HTB (986/992-54/M4 QDMA HTB); block software HTB.
            let is_offloaded = tokens.iter().any(|&t| t == "offload" || t == "offloaded");
            if !is_offloaded {
                return Some(trimmed.to_string());
            }
            continue;
        }
        if BLOCKING_SW_QDISCS.contains(&kind) {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Strict Read-Modify-Write for `MIB30` bit 2 (`MIB30_FLAG_WIFI_RX_PPE_BYPASS`).
/// Preserves the `0x5632` magic and all other flag bits; NEVER writes `0`.
pub fn compute_mib30_wifi_rx_bypass_rmw(current: u32, enable_bypass: bool) -> Option<u32> {
    let magic_prefix = MIB30_V2_MAGIC << MIB30_MAGIC_SHIFT;
    let has_v2_magic = (current & MIB30_MAGIC_MASK) == magic_prefix;
    let base = if has_v2_magic {
        magic_prefix | (current & MIB30_VALID_FLAGS_MASK)
    } else if enable_bypass {
        magic_prefix
    } else {
        // Do not overwrite uninitialized/v1 MIB30 or write raw 0 when clearing.
        return None;
    };
    let next = if enable_bypass {
        base | MIB30_FLAG_WIFI_RX_PPE_BYPASS
    } else {
        base & !MIB30_FLAG_WIFI_RX_PPE_BYPASS
    };
    if next == current {
        None
    } else {
        Some(next)
    }
}

/// Apply `MIB30` bit 2 RMW over an `NpuTransport`. Returns `Ok(Some((old, new)))`
/// if updated, `Ok(None)` if already in desired state or ABI v1 only.
pub fn sync_mib30_wifi_rx_bypass(
    transport: &mut dyn NpuTransport,
    enable_bypass: bool,
) -> Result<Option<(u32, u32)>, String> {
    let info = transport.get_info()?;
    if info.abi_version < 2 {
        return Ok(None);
    }
    let orig = transport.get_mib(MIB30_IDX)?;
    let Some(next) = compute_mib30_wifi_rx_bypass_rmw(orig, enable_bypass) else {
        return Ok(None);
    };
    debug_assert_ne!(next, 0, "MIB30 RMW must never write 0");
    transport.set_mib(MIB30_IDX, next)?;
    Ok(Some((orig, next)))
}

#[derive(Debug, Default)]
pub struct CheckSummary {
    pub passes: usize,
    pub warns: usize,
    pub fails: usize,
}

impl CheckSummary {
    pub fn ok(&self, strict: bool) -> bool {
        self.fails == 0 && (!strict || self.warns == 0)
    }
}

fn tool_path(sysroot: &str, name: &str) -> String {
    if !sysroot.is_empty() {
        for base in ["/usr/sbin", "/usr/bin", "/sbin", "/bin"] {
            let p = sysroot_path(sysroot, &format!("{base}/{name}"));
            if p.exists() {
                return p.to_string_lossy().into_owned();
            }
        }
    }
    name.to_string()
}

fn script_path(sysroot: &str, abs: &str) -> String {
    if sysroot.is_empty() {
        abs.to_string()
    } else {
        sysroot_path(sysroot, abs).to_string_lossy().into_owned()
    }
}

fn run_output(sysroot: &str, name: &str, args: &[&str]) -> Result<String, String> {
    let tool = tool_path(sysroot, name);
    let out = Command::new(&tool)
        .args(args)
        .output()
        .map_err(|e| format!("failed to spawn '{tool} {}': {e}", args.join(" ")))?;
    if !out.status.success() {
        return Err(format!(
            "'{tool} {}' failed with status {:?}",
            args.join(" "),
            out.status.code()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn run_status(sysroot: &str, name: &str, args: &[&str]) -> Result<(), String> {
    let tool = tool_path(sysroot, name);
    let status = Command::new(&tool)
        .args(args)
        .status()
        .map_err(|e| format!("failed to spawn '{tool} {}': {e}", args.join(" ")))?;
    if !status.success() {
        return Err(format!(
            "'{tool} {}' failed with status {:?}",
            args.join(" "),
            status.code()
        ));
    }
    Ok(())
}

fn uci_get(sysroot: &str, key: &str) -> Option<String> {
    let tool = tool_path(sysroot, "uci");
    let out = Command::new(&tool)
        .args(["-q", "get", key])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

fn find_pid_by_comm(sysroot: &str, comm: &str) -> Option<u32> {
    let proc_root = sysroot_path(sysroot, "/proc");
    let entries = fs::read_dir(&proc_root).ok()?;
    let mut pids: Vec<u32> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
        .collect();
    pids.sort_unstable();
    for pid in pids {
        let p = proc_root.join(pid.to_string()).join("comm");
        if let Ok(c) = fs::read_to_string(&p) {
            if c.trim() == comm {
                return Some(pid);
            }
        }
    }
    None
}

/// Read `/sys/kernel/debug/ppe/{entries,summary}` (kernel exports `/sys/kernel/debug/ppe`,
/// not the legacy `airoha_ppe` path). Returns (debugfs_present, summary_line).
fn ppe_status(sysroot: &str) -> (bool, Option<String>) {
    let entries = sysroot_path(sysroot, "/sys/kernel/debug/ppe/entries");
    let summary = sysroot_path(sysroot, "/sys/kernel/debug/ppe/summary");
    let present = entries.exists() || summary.exists();
    let mut summary_line = None;
    if let Ok(text) = fs::read_to_string(&summary) {
        for line in text.lines() {
            let l = line.trim();
            if l.starts_with("total_entries") || l.starts_with("sw_flows_total") {
                summary_line = Some(l.to_string());
                break;
            }
        }
    }
    (present, summary_line)
}

fn check_tc_shaper(sysroot: &str, lan: &str, wan: &str, s: &mut CheckSummary) {
    let mut devs = vec![lan];
    if wan != lan {
        devs.push(wan);
    }
    for dev in devs {
        match run_output(sysroot, "tc", &["qdisc", "show", "dev", dev]) {
            Ok(out) => {
                if let Some(bad) = find_blocking_tc_shaper(&out) {
                    println!("FAIL: software shaper on {dev} forces PPE fallback: {bad}");
                    s.fails += 1;
                } else {
                    println!("PASS: no blocking software shaper on {dev}");
                    s.passes += 1;
                }
                if dev == lan {
                    if out.contains("clsact") {
                        println!("PASS: tc clsact ingress hook observed on {lan}");
                        s.passes += 1;
                    } else {
                        println!("WARN: no tc clsact ingress hook observed on {lan}");
                        s.warns += 1;
                    }
                }
            }
            Err(e) => {
                println!("WARN: tc unavailable or failed on {dev} ({e}); shaper check skipped");
                s.warns += 1;
                return;
            }
        }
        if let Ok(filters) = run_output(sysroot, "tc", &["filter", "show", "dev", dev, "ingress"]) {
            let has_police = filters
                .split_whitespace()
                .any(|tok| tok == "police");
            if has_police {
                println!("FAIL: ingress police action on {dev} forces PPE fallback");
                s.fails += 1;
            } else {
                println!("PASS: no ingress police action on {dev}");
                s.passes += 1;
            }
            if filters.split_whitespace().any(|tok| tok == "mirred") {
                println!("WARN: ingress mirred action on {dev}; confirm it does not target a shaped ifb");
                s.warns += 1;
            }
        }
    }
}

pub fn run_check(sysroot: &str, lan: &str, wan: &str, strict: bool) -> Result<CheckSummary, String> {
    if !valid_ifname(lan) || !valid_ifname(wan) {
        return Err(format!("invalid interface name: lan={lan} wan={wan}"));
    }
    let mut s = CheckSummary::default();

    let board = read_board_name(sysroot);
    if board == "gemtek,xr1710g-ubi" {
        println!("PASS: board={board}");
        s.passes += 1;
    } else {
        println!("WARN: unexpected board='{}'", board);
        s.warns += 1;
    }

    for dev in [lan, wan] {
        let p = sysroot_path(sysroot, &format!("/sys/class/net/{dev}"));
        if p.exists() {
            println!("PASS: netdev {dev} present");
            s.passes += 1;
        } else {
            println!("FAIL: netdev {dev} missing");
            s.fails += 1;
        }
    }

    // dae process check (mirrors shell pidof/pgrep).
    if let Some(pid) = find_pid_by_comm(sysroot, "dae") {
        println!("PASS: dae process is running (pid {pid})");
        s.passes += 1;
    } else {
        println!("FAIL: dae process is not running");
        s.fails += 1;
    }

    // TC shaper & clsact inspection (allows htb offload, blocks software shapers).
    check_tc_shaper(sysroot, lan, wan, &mut s);

    // UCI firewall/offload checks.
    let flow = uci_get(sysroot, "firewall.@defaults[0].flow_offloading");
    if flow.as_deref() == Some("1") {
        println!("PASS: firewall.@defaults[0].flow_offloading=1");
        s.passes += 1;
    } else {
        println!(
            "FAIL: firewall.@defaults[0].flow_offloading is '{}', expected 1",
            flow.unwrap_or_else(|| "unset".into())
        );
        s.fails += 1;
    }
    let hw = uci_get(sysroot, "firewall.@defaults[0].flow_offloading_hw");
    if hw.as_deref() == Some("1") {
        println!("PASS: firewall.@defaults[0].flow_offloading_hw=1");
        s.passes += 1;
    } else {
        println!(
            "FAIL: firewall.@defaults[0].flow_offloading_hw is '{}', expected 1",
            hw.unwrap_or_else(|| "unset".into())
        );
        s.fails += 1;
    }

    let l2 = uci_get(sysroot, "firewall.@defaults[0].dae_l2_intercept").as_deref() == Some("1");
    let bridge = uci_get(sysroot, "firewall.@defaults[0].bridge_flow_offloading");
    if l2 {
        if bridge.as_deref() == Some("0") {
            println!("PASS: dae L2 intercept enabled with bridge_flow_offloading=0");
            s.passes += 1;
        } else {
            println!(
                "FAIL: dae_l2_intercept=1 requires bridge_flow_offloading=0 (got '{}')",
                bridge.as_deref().unwrap_or("unset")
            );
            s.fails += 1;
        }
    } else if bridge.as_deref() == Some("1") {
        println!("PASS: firewall.@defaults[0].bridge_flow_offloading=1");
        s.passes += 1;
    } else {
        println!(
            "WARN: bridge_flow_offloading is '{}' (optional when L2 intercept is off)",
            bridge.as_deref().unwrap_or("unset")
        );
        s.warns += 1;
    }

    let is_pppoe = wan.starts_with("ppp");
    let ft_path = uci_get(sysroot, "firewall.pppoe_flowtable.path");
    let ft_enabled = uci_get(sysroot, "firewall.pppoe_flowtable.enabled");
    if ft_path.as_deref() == Some(PPPOE_FLOWTABLE_PATH) {
        if ft_enabled.as_deref() == Some("1") {
            println!("PASS: fw4 PPPoE flowtable include is enabled");
            s.passes += 1;
        } else if is_pppoe {
            println!(
                "FAIL: PPPoE WAN active but firewall.pppoe_flowtable.enabled is '{}'",
                ft_enabled.unwrap_or_else(|| "unset".into())
            );
            s.fails += 1;
        } else {
            println!("WARN: firewall.pppoe_flowtable.enabled is unset");
            s.warns += 1;
        }
    } else if is_pppoe {
        println!(
            "FAIL: PPPoE WAN active but firewall.pppoe_flowtable.path is '{}'",
            ft_path.unwrap_or_else(|| "unset".into())
        );
        s.fails += 1;
    } else {
        println!("WARN: fw4 PPPoE flowtable include is not configured in UCI");
        s.warns += 1;
    }

    let dae_guard = uci_get(sysroot, "firewall.@defaults[0].dae_guard").as_deref() == Some("1");
    if dae_guard {
        println!("PASS: dae mark-gated fw4 offload is enabled (firewall.@defaults[0].dae_guard=1)");
        s.passes += 1;
        let mark = uci_get(sysroot, "firewall.@defaults[0].dae_offload_mark")
            .unwrap_or_else(|| DAE_OFFLOAD_MARK.to_string());
        let mask = uci_get(sysroot, "firewall.@defaults[0].dae_offload_mask")
            .unwrap_or_else(|| DAE_OFFLOAD_MASK.to_string());
        if valid_mark_mask(&mark, &mask) {
            println!("PASS: dae offload mark/mask spec is valid ({mark}/{mask})");
            s.passes += 1;
        } else {
            println!("FAIL: invalid dae offload mark/mask spec ({mark}/{mask})");
            s.fails += 1;
        }
    }

    // Live nft flowtable + dae mark-exemption rule check (fallback to static dump).
    let live_nft = run_output(sysroot, "nft", &["list", "flowtable", "inet", "fw4", "ft"]);
    let ft_text = match live_nft {
        Ok(t) => Some(t),
        Err(e) => {
            let static_path = sysroot_path(sysroot, "/tmp/xr-fw4-flowtable.nft");
            match fs::read_to_string(&static_path) {
                Ok(t) => {
                    println!("WARN: live nft unavailable ({e}); using static flowtable dump");
                    s.warns += 1;
                    Some(t)
                }
                Err(_) => {
                    println!("FAIL: live nft flowtable check failed: {e}");
                    s.fails += 1;
                    None
                }
            }
        }
    };
    if let Some(txt) = ft_text {
        if txt.contains("flowtable ft") || txt.contains("flowtable") {
            println!("PASS: fw4 flowtable inet fw4 ft is present");
            s.passes += 1;
        } else {
            println!("FAIL: nft output does not contain flowtable ft");
            s.fails += 1;
        }
        if txt.contains("flags offload") {
            println!("PASS: flowtable ft has hardware offload flag");
            s.passes += 1;
        } else {
            println!("WARN: flowtable ft has no hardware offload flag");
            s.warns += 1;
        }
        let devs = extract_flowtable_devices(&txt);
        if devs.iter().any(|d| d == wan) {
            println!("PASS: flowtable includes {wan}");
            s.passes += 1;
        } else {
            println!("FAIL: flowtable missing {wan}");
            s.fails += 1;
        }
    }

    if dae_guard {
        match run_output(sysroot, "nft", &["list", "chain", "inet", "fw4", "forward"]) {
            Ok(chain) if has_positive_flow_offload_gating(&chain) => {
                println!("PASS: fw4 forward offload is gated by positive dae ct/meta mark allow-list");
                s.passes += 1;
            }
            Ok(_) => {
                println!("FAIL: dae_guard=1 but fw4 forward lacks positive ct/meta mark allow-list gating");
                s.fails += 1;
            }
            Err(e) => {
                println!("FAIL: cannot verify dae mark-gated fw4 forward chain ({e})");
                s.fails += 1;
            }
        }
        if bridge.as_deref() == Some("1") {
            match run_output(sysroot, "nft", &["list", "chain", "bridge", "fw4_bridge", "forward"]) {
                Ok(chain) if has_positive_flow_offload_gating(&chain) => {
                    println!("PASS: bridge fw4_bridge forward offload is gated by positive dae mark allow-list");
                    s.passes += 1;
                }
                Ok(_) => {
                    println!("FAIL: dae_guard=1 with bridge_flow_offloading=1 but bridge chain lacks positive mark gating");
                    s.fails += 1;
                }
                Err(e) => {
                    println!("FAIL: cannot verify dae mark-gated bridge forward chain ({e})");
                    s.fails += 1;
                }
            }
        }
    }

    // PPE debugfs (correct path + summary compatibility).
    let (ppe_present, ppe_line) = ppe_status(sysroot);
    if ppe_present {
        match ppe_line {
            Some(line) => println!("PASS: PPE debugfs present ({line})"),
            None => println!("PASS: PPE debugfs present"),
        }
        s.passes += 1;
    } else {
        println!("WARN: PPE debugfs absent (offline or debugfs unmounted)");
        s.warns += 1;
    }

    if !s.ok(strict) {
        return Err(format!(
            "dae-guard check failed (pass={} warn={} fail={} strict={strict})",
            s.passes, s.warns, s.fails
        ));
    }
    Ok(s)
}

/// UCI assignments for `enable`; bridge flow offloading is forced off when
/// L2 transparent interception is requested.
pub fn enable_uci_assignments(
    l2_intercept: bool,
    mark: &str,
    mask: &str,
) -> Vec<(String, String)> {
    vec![
        ("firewall.@defaults[0].flow_offloading".into(), "1".into()),
        ("firewall.@defaults[0].flow_offloading_hw".into(), "1".into()),
        (
            "firewall.@defaults[0].bridge_flow_offloading".into(),
            if l2_intercept { "0".into() } else { "1".into() },
        ),
        ("firewall.@defaults[0].dae_guard".into(), "1".into()),
        ("firewall.@defaults[0].dae_offload_mark".into(), mark.into()),
        ("firewall.@defaults[0].dae_offload_mask".into(), mask.into()),
        ("firewall.pppoe_flowtable".into(), "include".into()),
        ("firewall.pppoe_flowtable.type".into(), "script".into()),
        (
            "firewall.pppoe_flowtable.path".into(),
            PPPOE_FLOWTABLE_PATH.into(),
        ),
        ("firewall.pppoe_flowtable.fw4_compatible".into(), "1".into()),
        ("firewall.pppoe_flowtable.enabled".into(), "1".into()),
        (
            "firewall.@defaults[0].dae_l2_intercept".into(),
            if l2_intercept { "1".into() } else { "0".into() },
        ),
    ]
}

/// UCI assignments for `disable`. By default only clears `flow_offloading_hw=0`
/// (preserving software flow offloading); `--all` clears all offload & dae_guard flags.
pub fn disable_uci_assignments(disable_all: bool) -> Vec<(String, String)> {
    if disable_all {
        vec![
            ("firewall.@defaults[0].flow_offloading".into(), "0".into()),
            ("firewall.@defaults[0].flow_offloading_hw".into(), "0".into()),
            ("firewall.@defaults[0].bridge_flow_offloading".into(), "0".into()),
            ("firewall.@defaults[0].dae_guard".into(), "0".into()),
            ("firewall.@defaults[0].dae_l2_intercept".into(), "0".into()),
        ]
    } else {
        vec![("firewall.@defaults[0].flow_offloading_hw".into(), "0".into())]
    }
}

fn flush_conntrack_best_effort(sysroot: &str) -> bool {
    match run_status(sysroot, "conntrack", &["-F"]) {
        Ok(()) => {
            println!("dae-guard: conntrack table flushed");
            true
        }
        Err(e) => {
            println!("WARN: conntrack flush skipped ({e})");
            false
        }
    }
}

fn reload_firewall(sysroot: &str) -> Result<(), String> {
    let script = script_path(sysroot, "/etc/init.d/firewall");
    let out = Command::new(&script)
        .arg("reload")
        .status()
        .map_err(|e| format!("spawn '{script} reload': {e}"))?;
    if !out.success() {
        return Err(format!("'{script} reload' failed with status {:?}", out.code()));
    }
    Ok(())
}

fn refresh_rules(sysroot: &str) -> Result<(), String> {
    flush_conntrack_best_effort(sysroot);
    reload_firewall(sysroot)?;
    println!("dae-guard: conntrack flushed and fw4 flowtable/PPE offload refreshed");
    Ok(())
}

fn sync_mib30_best_effort(sysroot: &str, use_mock: bool, enable_bypass: bool) {
    let mut transport: Box<dyn NpuTransport> = if use_mock {
        Box::new(MockTransport::with_abi_v2())
    } else {
        let dev = sysroot_path(sysroot, NPU_CTL_DEVICE);
        if !dev.exists() {
            return;
        }
        Box::new(DeviceTransport::new(dev.to_str(), 1))
    };
    match sync_mib30_wifi_rx_bypass(&mut *transport, enable_bypass) {
        Ok(Some((old, new))) => {
            println!("dae-guard: MIB30 RMW 0x{old:08x} -> 0x{new:08x} (wifi_rx_ppe_bypass={enable_bypass})");
        }
        Ok(None) => {}
        Err(e) => {
            println!("WARN: MIB30 wifi_rx_ppe_bypass RMW skipped ({e})");
        }
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut lan = "br-lan".to_string();
    let mut wan = "wan".to_string();
    let mut strict = false;
    let mut persist = false;
    let mut dry_run = false;
    let mut no_reload = false;
    let mut l2_flag = false;
    let mut disable_all = false;
    let mut use_mock = false;
    let mut offload_mark: Option<String> = None;
    let mut offload_mask: Option<String> = None;
    let mut action_override: Option<String> = None;

    let cmd = args.first().map(|s| s.as_str()).unwrap_or("status");
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--lan" => {
                i += 1;
                lan = args.get(i).ok_or("--lan requires ifname")?.clone();
            }
            "--wan" => {
                i += 1;
                wan = args.get(i).ok_or("--wan requires ifname")?.clone();
            }
            "--strict" => strict = true,
            "--persist" => persist = true,
            "--dry-run" => dry_run = true,
            "--no-reload" => no_reload = true,
            "--l2-intercept" => l2_flag = true,
            "--all" => disable_all = true,
            "--mock-transport" => use_mock = true,
            "--offload-mark" => {
                i += 1;
                offload_mark = Some(
                    args.get(i)
                        .ok_or("--offload-mark requires value")?
                        .clone(),
                );
            }
            "--offload-mask" => {
                i += 1;
                offload_mask = Some(
                    args.get(i)
                        .ok_or("--offload-mask requires value")?
                        .clone(),
                );
            }
            "--action" => {
                i += 1;
                action_override = Some(
                    args.get(i)
                        .ok_or("--action requires value")?
                        .clone(),
                );
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box dae-guard <check|enable|disable|refresh|reload-dae|flush-conntrack|hotplug|status> [--lan IF] [--wan IF] [--strict] [--persist] [--dry-run] [--no-reload] [--l2-intercept] [--all] [--mock-transport] [--offload-mark HEX] [--offload-mask HEX] [--action ACT]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown dae-guard option: {other}")),
        }
        i += 1;
    }

    match cmd {
        "check" => {
            let _ = run_check(&sysroot, &lan, &wan, strict)?;
            Ok(())
        }
        "enable" | "disable" => {
            let l2 = l2_flag
                || uci_get(&sysroot, "firewall.@defaults[0].dae_l2_intercept").as_deref()
                    == Some("1");
            let mark = offload_mark
                .clone()
                .unwrap_or_else(|| DAE_OFFLOAD_MARK.to_string());
            let mask = offload_mask
                .clone()
                .unwrap_or_else(|| DAE_OFFLOAD_MASK.to_string());
            if cmd == "enable" && !valid_mark_mask(&mark, &mask) {
                return Err(format!(
                    "invalid mark/mask spec: mark={mark} mask={mask} (need 32-bit hex/decimal, non-zero mask covering mark bits)"
                ));
            }
            let assignments = if cmd == "enable" {
                enable_uci_assignments(l2, &mark, &mask)
            } else {
                disable_uci_assignments(disable_all)
            };
            let want_wifi_rx_bypass = cmd == "enable" && l2;
            if dry_run {
                let joined: Vec<String> = assignments
                    .iter()
                    .map(|(k, v)| format!("uci set {k}={v}"))
                    .collect();
                println!(
                    "dry-run: {} && mib30_rmw(wifi_rx_ppe_bypass={want_wifi_rx_bypass}) && {}firewall reload (persist={persist})",
                    joined.join(" ")
                        + if cmd == "enable" && l2 { " (bridge_flow_offloading=0 for L2 intercept)" } else { "" },
                    if no_reload { "skip " } else { "" }
                );
                return Ok(());
            }
            for (k, v) in &assignments {
                run_status(&sysroot, "uci", &["set", &format!("{k}={v}")])?;
            }
            if persist {
                run_status(&sysroot, "uci", &["commit", "firewall"])?;
            }
            if cmd == "enable" || disable_all {
                sync_mib30_best_effort(&sysroot, use_mock, want_wifi_rx_bypass);
            }
            if !no_reload {
                reload_firewall(&sysroot)?;
                flush_conntrack_best_effort(&sysroot);
            }
            if cmd == "disable" && !disable_all {
                println!("dae-guard: hardware offload disabled (flow_offloading_hw=0; software flow offloading preserved, persist={persist})");
            } else {
                println!(
                    "dae-guard: {cmd} applied (persist={persist} bridge_flow_offloading={})",
                    if cmd == "enable" && !l2 { "1" } else { "0" }
                );
            }
            Ok(())
        }
        "refresh" | "reload-dae" => {
            if dry_run {
                println!("dry-run: conntrack -F && /etc/init.d/firewall reload");
                return Ok(());
            }
            refresh_rules(&sysroot)
        }
        "flush-conntrack" => {
            if dry_run {
                println!("dry-run: conntrack -F");
                return Ok(());
            }
            run_status(&sysroot, "conntrack", &["-F"])?;
            println!("dae-guard: conntrack table flushed");
            Ok(())
        }
        "hotplug" => {
            let action = action_override
                .clone()
                .or_else(|| std::env::var("ACTION").ok())
                .unwrap_or_default();
            if action == "dae-reload" {
                if dry_run {
                    println!("dry-run: dae-reload -> conntrack -F && /etc/init.d/firewall reload");
                    return Ok(());
                }
                return refresh_rules(&sysroot);
            }
            let summary = run_check(&sysroot, &lan, &wan, false)?;
            println!(
                "dae-guard hotplug: pass={} warn={} fail={}",
                summary.passes, summary.warns, summary.fails
            );
            Ok(())
        }
        "status" => {
            let summary = run_check(&sysroot, &lan, &wan, false)?;
            println!(
                "dae-guard {cmd}: pass={} warn={} fail={}",
                summary.passes, summary.warns, summary.fails
            );
            Ok(())
        }
        other => Err(format!("unknown dae-guard command: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn write_exe(path: &Path, body: &str) {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_EXE: AtomicU64 = AtomicU64::new(0);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let seq = NEXT_EXE.fetch_add(1, Ordering::Relaxed);
        let tmp_path = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        let mut f = fs::File::create(&tmp_path).unwrap();
        f.write_all(body.as_bytes()).unwrap();
        let mut perm = f.metadata().unwrap().permissions();
        perm.set_mode(0o755);
        f.set_permissions(perm).unwrap();
        f.sync_all().unwrap();
        drop(f);
        fs::rename(&tmp_path, path).unwrap();
    }

    fn build_fixture(tmp: &Path) {
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/br-lan")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/wan")).unwrap();
        fs::create_dir_all(tmp.join("sys/kernel/debug/ppe")).unwrap();
        fs::write(
            tmp.join("sys/kernel/debug/ppe/summary"),
            "total_entries: 16384\nsw_flows_total: 28\n",
        )
        .unwrap();
        fs::create_dir_all(tmp.join("proc/1234")).unwrap();
        fs::write(tmp.join("proc/1234/comm"), "dae\n").unwrap();
        write_exe(
            &tmp.join("usr/sbin/tc"),
            "#!/bin/sh\ncase \"$1\" in\nqdisc)\n  case \"$4\" in\n  wan) echo 'qdisc htb 1: dev wan root r2q 10 default 0x2 offload' ;;\n  *) echo 'qdisc mq 0: dev br-lan root'; echo 'qdisc fq_codel 0: dev br-lan parent :1'; echo 'qdisc clsact 0: dev br-lan ingress' ;;\n  esac\n  ;;\nfilter) exit 0 ;;\nesac\n",
        );
        // Linux 7.4 nft prints `flow add @ft` (not `flow offload @ft`).
        write_exe(
            &tmp.join("usr/sbin/nft"),
            "#!/bin/sh\ncase \"$*\" in\n*flowtable*) echo 'flowtable inet fw4 ft {'; echo 'devices = { \"br-lan\", \"wan\" }'; echo 'flags offload'; echo '}' ;;\n*chain*) echo 'meta l4proto { tcp, udp } meta mark & 0x40000000 == 0x40000000 flow add @ft'; echo 'meta l4proto { tcp, udp } ct mark & 0x40000000 == 0x40000000 flow offload @ft' ;;\nesac\n",
        );
        write_exe(
            &tmp.join("usr/sbin/uci"),
            "#!/bin/sh\nkey=\"$3\"\ncase \"$key\" in\nfirewall.@defaults\\[0\\].flow_offloading) echo 1 ;;\nfirewall.@defaults\\[0\\].flow_offloading_hw) echo 1 ;;\nfirewall.@defaults\\[0\\].bridge_flow_offloading) echo 1 ;;\nfirewall.@defaults\\[0\\].dae_guard) echo 1 ;;\nfirewall.@defaults\\[0\\].dae_l2_intercept) echo 0 ;;\nfirewall.@defaults\\[0\\].dae_offload_mark) echo 0x40000000 ;;\nfirewall.@defaults\\[0\\].dae_offload_mask) echo 0x40000000 ;;\nfirewall.pppoe_flowtable.path) echo /etc/hotplug.d/firewall/54-pppoe-flowtable ;;\nfirewall.pppoe_flowtable.enabled) echo 1 ;;\nesac\n",
        );
    }

    fn build_stateful_fixture(tmp: &Path) -> String {
        build_fixture(tmp);
        let state = tmp.join("uci-state");
        fs::write(&state, "").unwrap();
        let state_s = state.to_string_lossy().into_owned();
        write_exe(
            &tmp.join("usr/sbin/uci"),
            &format!(
                "#!/bin/sh\nSTATE=\"{state_s}\"\n[ \"$1\" = \"-q\" ] && shift\ncmd=\"$1\"; shift\ncase \"$cmd\" in\nget)\n  key=\"$1\"\n  awk -v k=\"$key\" 'BEGIN {{ FS=\"=\" }} $1 == k {{ sub(/^[^=]*=/, \"\"); print; found=1; exit }} END {{ exit !found }}' \"$STATE\"\n  ;;\nset)\n  kv=\"$1\"; key=\"${{kv%%=*}}\"; val=\"${{kv#*=}}\"\n  awk -v k=\"$key\" -v v=\"$val\" 'BEGIN {{ FS=\"=\" }} $1 == k {{ next }} {{ print }} END {{ print k \"=\" v }}' \"$STATE\" > \"$STATE.tmp\"\n  mv \"$STATE.tmp\" \"$STATE\"\n  ;;\ncommit) exit 0 ;;\n*) exit 1 ;;\nesac\n"
            ),
        );
        let marker = tmp.to_string_lossy().into_owned();
        write_exe(
            &tmp.join("usr/sbin/conntrack"),
            &format!("#!/bin/sh\nprintf '%s\\n' \"conntrack $*\" >> \"{marker}/conntrack.log\"\nexit 0\n"),
        );
        write_exe(
            &tmp.join("etc/init.d/firewall"),
            &format!("#!/bin/sh\nprintf '%s\\n' \"firewall $*\" >> \"{marker}/firewall.log\"\nexit 0\n"),
        );
        state_s
    }

    #[test]
    fn dae_guard_check_offline_sysroot() {
        let _exec_guard = crate::hotplug::tests::lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-dae-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        build_fixture(&tmp);
        let res = run_check(tmp.to_str().unwrap(), "br-lan", "wan", true).unwrap();
        assert_eq!(res.fails, 0);
        assert_eq!(res.warns, 0);
        assert!(res.passes >= 12);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn nft_flow_add_and_flow_offload_both_accepted() {
        assert!(has_positive_flow_offload_gating(
            "meta l4proto { tcp, udp } meta mark & 0x40000000 == 0x40000000 flow add @ft"
        ));
        assert!(has_positive_flow_offload_gating(
            "meta l4proto { tcp, udp } ct mark & 0x60000000 == 0x60000000 flow offload @ft"
        ));
        assert!(!has_positive_flow_offload_gating(
            "meta l4proto { tcp, udp } meta mark & 0x40000000 != 0x40000000 flow add @ft"
        ));
    }

    #[test]
    fn tc_shaper_allows_offloaded_htb_and_blocks_sw_shapers() {
        assert!(find_blocking_tc_shaper(
            "qdisc htb 1: dev wan root r2q 10 default 0x2 offload\nqdisc fq_codel 0: parent 1:2\nqdisc mq 0: root\nqdisc clsact ffff: parent ffff:fff1\n"
        )
        .is_none());
        assert!(find_blocking_tc_shaper("qdisc htb 1: dev wan root r2q 10 default 0x2\n").is_some());
        assert!(find_blocking_tc_shaper("qdisc cake 8001: dev wan root bandwidth 1Gbit\n").is_some());
        assert!(find_blocking_tc_shaper("qdisc tbf 1: dev wan root rate 500Mbit\n").is_some());
        assert!(find_blocking_tc_shaper("qdisc hfsc 1: dev wan root default 1\n").is_some());
    }

    #[test]
    fn mib30_wifi_rx_bypass_strict_rmw_never_writes_zero() {
        let mut mock = MockTransport::with_abi_v2();
        mock.set_mib(MIB30_IDX, 0x5632_0003).unwrap();

        let upd = sync_mib30_wifi_rx_bypass(&mut mock, true).unwrap();
        assert_eq!(upd, Some((0x5632_0003, 0x5632_0007)));
        assert_eq!(mock.get_mib(MIB30_IDX).unwrap(), 0x5632_0007);

        let cleared = sync_mib30_wifi_rx_bypass(&mut mock, false).unwrap();
        assert_eq!(cleared, Some((0x5632_0007, 0x5632_0003)));
        assert_eq!(mock.get_mib(MIB30_IDX).unwrap(), 0x5632_0003);

        // Even when bit 2 is the only flag set, clearing leaves 0x5632_0000, NEVER 0.
        mock.set_mib(MIB30_IDX, 0x5632_0004).unwrap();
        let cleared2 = sync_mib30_wifi_rx_bypass(&mut mock, false).unwrap();
        assert_eq!(cleared2, Some((0x5632_0004, 0x5632_0000)));
        assert_eq!(mock.get_mib(MIB30_IDX).unwrap(), 0x5632_0000);

        // Uninitialized 0 with enable=false is a no-op (never writes 0).
        assert_eq!(compute_mib30_wifi_rx_bypass_rmw(0, false), None);
        assert_eq!(compute_mib30_wifi_rx_bypass_rmw(0, true), Some(0x5632_0004));
    }

    #[test]
    fn disable_default_only_clears_hw_and_all_clears_everything() {
        let def = disable_uci_assignments(false);
        assert_eq!(
            def,
            vec![("firewall.@defaults[0].flow_offloading_hw".into(), "0".into())]
        );
        let all = disable_uci_assignments(true);
        assert!(all.iter().any(|(k, v)| k == "firewall.@defaults[0].flow_offloading" && v == "0"));
        assert!(all.iter().any(|(k, v)| k == "firewall.@defaults[0].dae_guard" && v == "0"));
        assert!(all.iter().any(|(k, v)| k == "firewall.@defaults[0].dae_l2_intercept" && v == "0"));
    }

    #[test]
    fn dae_guard_uses_correct_ppe_debugfs_path() {
        let _exec_guard = crate::hotplug::tests::lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-dae-ppe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        build_fixture(&tmp);
        fs::remove_file(tmp.join("sys/kernel/debug/ppe/summary")).unwrap();
        fs::create_dir_all(tmp.join("sys/kernel/debug/airoha_ppe")).unwrap();
        fs::write(tmp.join("sys/kernel/debug/airoha_ppe/entries"), "").unwrap();
        let res = run_check(tmp.to_str().unwrap(), "br-lan", "wan", false).unwrap();
        assert_eq!(res.warns, 1, "legacy airoha_ppe path must not satisfy PPE check");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dae_guard_fails_when_dae_is_not_running() {
        let _exec_guard = crate::hotplug::tests::lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-dae-pid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        build_fixture(&tmp);
        fs::remove_file(tmp.join("proc/1234/comm")).unwrap();
        let err = run_check(tmp.to_str().unwrap(), "br-lan", "wan", false).unwrap_err();
        assert!(err.contains("dae-guard check failed"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn enable_assignments_include_pppoe_and_l2_bridge_coordination() {
        let on = enable_uci_assignments(false, DAE_OFFLOAD_MARK, DAE_OFFLOAD_MASK);
        assert!(on.iter().any(|(k, v)| k == "firewall.pppoe_flowtable.path" && v == PPPOE_FLOWTABLE_PATH));
        assert!(on.iter().any(|(k, v)| k == "firewall.pppoe_flowtable.enabled" && v == "1"));
        assert!(on.iter().any(|(k, v)| k == "firewall.@defaults[0].bridge_flow_offloading" && v == "1"));
        assert!(on.iter().any(|(k, v)| k == "firewall.@defaults[0].dae_guard" && v == "1"));
        assert!(on.iter().any(|(k, v)| k == "firewall.@defaults[0].dae_offload_mark" && v == DAE_OFFLOAD_MARK));
        assert!(on.iter().any(|(k, v)| k == "firewall.@defaults[0].dae_offload_mask" && v == DAE_OFFLOAD_MASK));
        assert!(on.iter().any(|(k, v)| k == "firewall.@defaults[0].dae_l2_intercept" && v == "0"));
        let l2 = enable_uci_assignments(true, DAE_OFFLOAD_MARK, DAE_OFFLOAD_MASK);
        assert!(l2.iter().any(|(k, v)| k == "firewall.@defaults[0].bridge_flow_offloading" && v == "0"));
        assert!(l2.iter().any(|(k, v)| k == "firewall.@defaults[0].dae_l2_intercept" && v == "1"));
    }

    #[test]
    fn valid_mark_spec_enforces_32bit_range_and_mask() {
        assert!(valid_mark_spec("0x40000000"));
        assert!(valid_mark_spec("1073741824"));
        assert!(valid_mark_spec("0x40000000/0x40000000"));
        assert!(valid_mark_spec("0x000000ff/0x000000ff"));
        // Reserved bits (BIT 29 AI-QoS 0x20000000, BIT 31 legacy FlowSense 0x80000000) forbidden
        assert!(!valid_mark_spec("0x80000000/0x80000000"));
        assert!(!valid_mark_spec("0x20000000/0x20000000"));
        assert!(!valid_mark_spec("0x60000000/0x60000000"));
        assert!(!valid_mark_spec("0x20000000"));
        assert!(!valid_mark_spec("0x80000000"));
        assert!(!valid_mark_spec("0x100000000"));
        assert!(!valid_mark_spec("4294967296"));
        assert!(!valid_mark_spec("0x80000000/0x40000000"));
        assert!(!valid_mark_spec("0x40000000/0x0"));
        assert!(!valid_mark_spec("!0x40000000"));
        assert!(!valid_mark_spec(""));
    }

    #[test]
    fn enable_default_then_check_strict_passes_and_l2_persists() {
        let _exec_guard = crate::hotplug::tests::lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-dae-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let state = build_stateful_fixture(&tmp);
        let sr = tmp.to_str().unwrap().to_string();
        run(&[
            "enable".into(),
            "--sysroot".into(),
            sr.clone(),
            "--lan".into(),
            "br-lan".into(),
            "--wan".into(),
            "wan".into(),
            "--no-reload".into(),
        ])
        .unwrap();
        let st = fs::read_to_string(&state).unwrap();
        assert!(st.contains("firewall.@defaults[0].dae_guard=1"));
        let sum = run_check(&sr, "br-lan", "wan", true).unwrap();
        assert_eq!(sum.fails, 0);
        assert_eq!(sum.warns, 0);

        run(&[
            "enable".into(),
            "--sysroot".into(),
            sr.clone(),
            "--lan".into(),
            "br-lan".into(),
            "--wan".into(),
            "wan".into(),
            "--l2-intercept".into(),
            "--no-reload".into(),
            "--mock-transport".into(),
        ])
        .unwrap();
        let st = fs::read_to_string(&state).unwrap();
        assert!(st.contains("firewall.@defaults[0].dae_l2_intercept=1"));
        assert!(st.contains("firewall.@defaults[0].bridge_flow_offloading=0"));
        let sum = run_check(&sr, "br-lan", "wan", true).unwrap();
        assert_eq!(sum.fails, 0);
        assert_eq!(sum.warns, 0);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn hotplug_dae_reload_flushes_conntrack_and_reloads_firewall() {
        let _exec_guard = crate::hotplug::tests::lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-dae-reload-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let _ = build_stateful_fixture(&tmp);
        let sr = tmp.to_str().unwrap().to_string();
        run(&[
            "hotplug".into(),
            "--sysroot".into(),
            sr.clone(),
            "--lan".into(),
            "br-lan".into(),
            "--wan".into(),
            "wan".into(),
            "--action".into(),
            "dae-reload".into(),
        ])
        .unwrap();
        let ct = fs::read_to_string(tmp.join("conntrack.log")).unwrap();
        let fw = fs::read_to_string(tmp.join("firewall.log")).unwrap();
        assert!(ct.contains("conntrack -F"));
        assert!(fw.contains("firewall reload"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
