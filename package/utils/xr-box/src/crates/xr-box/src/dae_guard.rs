//! `xr-box dae-guard` — pure-Rust replacement for `npu-moonshot-dae-guard`.
//!
//! Verifies Path A: dae DIRECT + fw4 flowtable + PPE offload, and coordinates
//! the dae conditional flow-offload mark exemption with fw4. RAM-only by
//! default; `--persist` explicitly opts into UCI commit.

use std::fs;
use std::process::Command;

use crate::common::{extract_flowtable_devices, read_board_name, sysroot_path, valid_ifname};

pub const PPPOE_FLOWTABLE_PATH: &str = "/etc/hotplug.d/firewall/54-pppoe-flowtable";
pub const DAE_OFFLOAD_MARK: &str = "0x40000000";
pub const DAE_OFFLOAD_MASK: &str = "0x40000000";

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

/// Validate a mark spec (`MARK` or `MARK/MASK`), enforcing 32-bit range and a
/// non-zero mask that covers all mark bits.
#[cfg(test)]
pub fn valid_mark_spec(spec: &str) -> bool {
    let s = spec.trim();
    if s.is_empty() || s.starts_with('!') {
        return false;
    }
    match s.split_once('/') {
        Some((mark, mask)) => valid_mark_mask(mark, mask),
        None => parse_mark_value(s).is_some(),
    }
}

pub fn valid_mark_mask(mark: &str, mask: &str) -> bool {
    let (Some(m), Some(k)) = (parse_mark_value(mark), parse_mark_value(mask)) else {
        return false;
    };
    k != 0 && (m & !k) == 0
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

    // tc clsact ingress hook check.
    match run_output(sysroot, "tc", &["qdisc", "show", "dev", lan]) {
        Ok(out) if out.contains("clsact") => {
            println!("PASS: tc clsact ingress hook observed on {lan}");
            s.passes += 1;
        }
        Ok(_) => {
            println!("WARN: no tc clsact ingress hook observed on {lan}");
            s.warns += 1;
        }
        Err(e) => {
            println!("WARN: tc unavailable or failed ({e}); clsact check skipped");
            s.warns += 1;
        }
    }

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
        let pos_whitelist = |chain: &str| -> bool {
            chain.lines().any(|line| {
                line.contains("flow offload @ft")
                    && (line.contains("meta mark &") || line.contains("ct mark &"))
                    && line.contains("==")
                    && !line.contains("!=")
            })
        };
        match run_output(sysroot, "nft", &["list", "chain", "inet", "fw4", "forward"]) {
            Ok(chain) if pos_whitelist(&chain) => {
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
                Ok(chain) if pos_whitelist(&chain) => {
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
    let out = vec![
        ("firewall.@defaults[0].flow_offloading".into(), "1".into()),
        ("firewall.@defaults[0].flow_offloading_hw".into(), "1".into()),
        (
            "firewall.@defaults[0].bridge_flow_offloading".into(),
            if l2_intercept { "0".into() } else { "1".into() },
        ),
        ("firewall.@defaults[0].dae_guard".into(), "1".into()),
        (
            "firewall.@defaults[0].dae_offload_mark".into(),
            mark.into(),
        ),
        (
            "firewall.@defaults[0].dae_offload_mask".into(),
            mask.into(),
        ),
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
    ];
    out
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

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut lan = "br-lan".to_string();
    let mut wan = "wan".to_string();
    let mut strict = false;
    let mut persist = false;
    let mut dry_run = false;
    let mut no_reload = false;
    let mut l2_flag = false;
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
                    "Usage: xr-box dae-guard <check|enable|disable|refresh|reload-dae|flush-conntrack|hotplug|status> [--lan IF] [--wan IF] [--strict] [--persist] [--dry-run] [--no-reload] [--l2-intercept] [--offload-mark HEX] [--offload-mask HEX] [--action ACT]"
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
            let l2 = l2_flag || uci_get(&sysroot, "firewall.@defaults[0].dae_l2_intercept").as_deref() == Some("1");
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
            let assignments: Vec<(String, String)> = if cmd == "enable" {
                enable_uci_assignments(l2, &mark, &mask)
            } else {
                vec![
                    ("firewall.@defaults[0].flow_offloading".into(), "0".into()),
                    ("firewall.@defaults[0].flow_offloading_hw".into(), "0".into()),
                    ("firewall.@defaults[0].bridge_flow_offloading".into(), "0".into()),
                    ("firewall.@defaults[0].dae_guard".into(), "0".into()),
                ]
            };
            if dry_run {
                let joined: Vec<String> = assignments
                    .iter()
                    .map(|(k, v)| format!("uci set {k}={v}"))
                    .collect();
                println!(
                    "dry-run: {} && {}firewall reload (persist={persist})",
                    joined.join(" ")
                        + if l2 { " (bridge_flow_offloading=0 for L2 intercept)" } else { "" },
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
            if !no_reload {
                reload_firewall(&sysroot)?;
                flush_conntrack_best_effort(&sysroot);
            }
            println!(
                "dae-guard: {cmd} applied (persist={persist} bridge_flow_offloading={})",
                if cmd == "enable" && !l2 { "1" } else { "0" }
            );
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
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
        let mut perm = fs::metadata(path).unwrap().permissions();
        perm.set_mode(0o755);
        fs::set_permissions(path, perm).unwrap();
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
            "#!/bin/sh\necho 'qdisc mq 0: dev br-lan root'\necho 'qdisc clsact 0: dev br-lan ingress'\n",
        );
        write_exe(
            &tmp.join("usr/sbin/nft"),
            "#!/bin/sh\ncase \"$*\" in\n*flowtable*) echo 'flowtable inet fw4 ft {'; echo 'devices = { \"br-lan\", \"wan\" }'; echo 'flags offload'; echo '}' ;;\n*chain*) echo 'meta l4proto { tcp, udp } meta mark & 0x40000000 == 0x40000000 flow offload @ft'; echo 'meta l4proto { tcp, udp } ct mark & 0x40000000 == 0x40000000 flow offload @ft' ;;\nesac\n",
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
        write_exe(
            &tmp.join("usr/sbin/conntrack"),
            "#!/bin/sh\nprintf '%s\\n' \"conntrack $*\" >> \"$TMPDIR_MARKER/conntrack.log\"\nexit 0\n",
        );
        write_exe(
            &tmp.join("etc/init.d/firewall"),
            "#!/bin/sh\nprintf '%s\\n' \"firewall $*\" >> \"$TMPDIR_MARKER/firewall.log\"\nexit 0\n",
        );
        state_s
    }

    #[test]
    fn dae_guard_check_offline_sysroot() {
        let tmp = std::env::temp_dir().join(format!("xr-dae-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        build_fixture(&tmp);
        let res = run_check(tmp.to_str().unwrap(), "br-lan", "wan", true).unwrap();
        assert_eq!(res.fails, 0);
        assert_eq!(res.warns, 0);
        assert!(res.passes >= 10);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dae_guard_uses_correct_ppe_debugfs_path() {
        let tmp = std::env::temp_dir().join(format!("xr-dae-ppe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        build_fixture(&tmp);
        // Remove the correct path and create only the legacy wrong path.
        fs::remove_file(tmp.join("sys/kernel/debug/ppe/summary")).unwrap();
        fs::create_dir_all(tmp.join("sys/kernel/debug/airoha_ppe")).unwrap();
        fs::write(tmp.join("sys/kernel/debug/airoha_ppe/entries"), "").unwrap();
        let res = run_check(tmp.to_str().unwrap(), "br-lan", "wan", false).unwrap();
        assert_eq!(res.warns, 1, "legacy airoha_ppe path must not satisfy PPE check");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dae_guard_fails_when_dae_is_not_running() {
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
        assert!(valid_mark_spec("0x80000000/0x80000000"));
        assert!(!valid_mark_spec("0x100000000"));
        assert!(!valid_mark_spec("4294967296"));
        assert!(!valid_mark_spec("0x80000000/0x40000000"));
        assert!(!valid_mark_spec("0x40000000/0x0"));
        assert!(!valid_mark_spec("!0x40000000"));
        assert!(!valid_mark_spec(""));
    }

    #[test]
    fn enable_default_then_check_strict_passes_and_l2_persists() {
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
        assert!(st.contains("firewall.@defaults[0].dae_offload_mark=0x40000000"));
        assert!(st.contains("firewall.@defaults[0].dae_offload_mask=0x40000000"));
        assert!(st.contains("firewall.pppoe_flowtable.path=/etc/hotplug.d/firewall/54-pppoe-flowtable"));
        assert!(st.contains("firewall.pppoe_flowtable.enabled=1"));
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
        let tmp = std::env::temp_dir().join(format!("xr-dae-reload-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let _ = build_stateful_fixture(&tmp);
        let sr = tmp.to_str().unwrap().to_string();
        let marker = tmp.to_string_lossy().into_owned();
        std::env::set_var("TMPDIR_MARKER", &marker);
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
        std::env::remove_var("TMPDIR_MARKER");
        let _ = fs::remove_dir_all(&tmp);
    }
}
