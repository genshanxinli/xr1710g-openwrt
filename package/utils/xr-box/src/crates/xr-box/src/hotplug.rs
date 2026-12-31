//! `xr-box hotplug` — unified pure-Rust handler covering OpenWrt hotplug.d scripts:
//!   - firewall/54-pppoe-flowtable (direct fallback when canonical shell include is absent;
//!     canonical fw4 include / dae-guard path remains `etc/hotplug.d/firewall/54-pppoe-flowtable`)
//!   - ieee80211/20-xr1710g-wireless-defaults (implicit_txbf fallback when first-boot shell
//!     provisioner is absent; canonical one-time provisioner stays in shell)
//!   - iface/51-bridge-hw-offload
//!   - iface/52-wan-lro (LAN -> lan2 rx-udp-gro-forwarding; WAN -> resolved phys dev)
//!   - iface/54-pppoe-flowtable (default wan reload path)
//!   - iface/55-pppoe-mtu (all proto==pppoe interfaces + VLAN parent MTU 1508; never IPoE)
//!   - net/20-xr1710g-implicit-txbf (phy80211/name lookup + symlink guard)
//!   - net/21-xr1710g-txpower-guard (0/0.0/0.00 dBm cold-boot recovery)
//!   - net/50-bridge-hw-offload (add/remove + full ignore list + .dirty lock debounce)
//!   - net/52-lan-eee (10G wan/lan2 off; 1G lan3/lan4 respect network.@globals[0].gphy_eee)

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use crate::common::{extract_flowtable_devices, read_board_name, sysroot_path, valid_ifname};

const DEFAULT_BRIDGE: &str = "br-lan";
const BRIDGE_HW_LOCK_PATH: &str = "/var/run/xr1710g-locks/bridge-hw-offload.lock";
const DEFAULT_BRIDGE_HW_DEBOUNCE_SECS: u64 = 3;
const STALE_LOCK_DEAD_PID_AGE: Duration = Duration::from_secs(1);
const STALE_LOCK_MAX_AGE: Duration = Duration::from_secs(120);
const PPE_AGE_DEFAULT_SEC: u32 = 60;
const PPE_AGE_MAX_SEC: u32 = 32_767;
const FDB_AGE_FLOOR_SEC: u32 = 300;
const FDB_AGE_MAX_CS: u32 = 600_000;
const DEFAULT_TXPOWER_RETRIES: u32 = 2;
const MAX_TXPOWER_RETRIES: u32 = 5;
const DEFAULT_TXPOWER_DELAY_MS: u64 = 500;
const MAX_TXPOWER_DELAY_MS: u64 = 2_000;
const MAX_TXPOWER_WALL_CLOCK_MS: u64 = 3_000;
const MAX_SYSFS_INT_BYTES: u64 = 64;

#[derive(Debug, Clone)]
pub struct HotplugEvent {
    pub subsystem: String,
    pub action: String,
    pub interface: String,
    pub devicename: String,
    pub sysroot: String,
    pub dry_run: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotplugReport {
    pub matched_handlers: Vec<&'static str>,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct IfaceStatus {
    proto: String,
    up: Option<bool>,
    device: String,
    l3_device: String,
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

fn run_live_cmd(
    sysroot: &str,
    dry_run: bool,
    bin: &str,
    args: &[&str],
    actions: &mut Vec<String>,
) -> Result<(), String> {
    let desc = format!("{bin} {}", args.join(" "));
    if dry_run {
        actions.push(format!("dry-run: {desc}"));
        return Ok(());
    }
    let resolved = if bin.starts_with('/') && !sysroot.is_empty() {
        sysroot_path(sysroot, bin).to_string_lossy().into_owned()
    } else if bin.starts_with('/') {
        bin.to_string()
    } else {
        tool_path(sysroot, bin)
    };
    let status = Command::new(&resolved)
        .args(args)
        .status()
        .map_err(|e| format!("failed to spawn '{desc}': {e}"))?;
    if !status.success() {
        return Err(format!("'{desc}' exited with status {:?}", status.code()));
    }
    actions.push(format!("exec: {desc}"));
    Ok(())
}

fn run_capture(sysroot: &str, bin: &str, args: &[&str]) -> Option<String> {
    let resolved = tool_path(sysroot, bin);
    let out = Command::new(&resolved).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Validate a UCI logical interface name (matches `55-pppoe-mtu` `[A-Za-z0-9_-]+`,
/// without the 15-byte netdev cap so names like `wan_secondary_pppoe` are accepted).
fn valid_uci_iface(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_ppp_numbered(name: &str) -> bool {
    name.strip_prefix("ppp")
        .is_some_and(|rest| rest.as_bytes().first().is_some_and(|b| b.is_ascii_digit()))
}

/// Find the slice immediately following `:` for a top-level (depth 1) JSON object key.
fn find_top_level_json_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let bytes = json.as_bytes();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b'"' => {
                let start = i + 1;
                i += 1;
                let mut escaped = false;
                while i < bytes.len() {
                    if escaped {
                        escaped = false;
                    } else if bytes[i] == b'\\' {
                        escaped = true;
                    } else if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
                if i >= bytes.len() {
                    return None;
                }
                let tok = &json[start..i];
                i += 1;
                if brace_depth == 1 && bracket_depth == 0 {
                    let rest = json[i..].trim_start();
                    if let Some(after_colon) = rest.strip_prefix(':') {
                        if tok == key {
                            return Some(after_colon.trim_start());
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// Minimal top-level JSON string extractor for `ubus call network.interface.<x> status`.
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let after = find_top_level_json_value(json, key)?;
    let stripped = after.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = stripped.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn extract_json_bool(json: &str, key: &str) -> Option<bool> {
    let after = find_top_level_json_value(json, key)?;
    for (lit, val) in [("true", true), ("false", false)] {
        if let Some(rest) = after.strip_prefix(lit) {
            if rest
                .as_bytes()
                .first()
                .is_none_or(|b| matches!(b, b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n'))
            {
                return Some(val);
            }
        }
    }
    None
}

fn query_iface_status(sysroot: &str, iface: &str) -> IfaceStatus {
    let mut st = IfaceStatus::default();
    let is_uci = valid_uci_iface(iface);
    if is_uci || valid_ifname(iface) {
        let obj = format!("network.interface.{iface}");
        if let Some(json) = run_capture(sysroot, "ubus", &["-t", "5", "call", &obj, "status"]) {
            st.proto = extract_json_string(&json, "proto").unwrap_or_default();
            st.up = extract_json_bool(&json, "up");
            st.device = extract_json_string(&json, "device").unwrap_or_default();
            st.l3_device = extract_json_string(&json, "l3_device").unwrap_or_default();
        }
        if is_uci {
            if st.proto.is_empty() {
                if let Some(v) =
                    run_capture(sysroot, "uci", &["-q", "get", &format!("network.{iface}.proto")])
                {
                    st.proto = v.trim().to_string();
                }
            }
            if st.device.is_empty() {
                if let Some(v) =
                    run_capture(sysroot, "uci", &["-q", "get", &format!("network.{iface}.device")])
                {
                    st.device = v.trim().to_string();
                }
            }
        }
    }
    st
}

/// Resolve physical parent device across up to 4 VLAN/`lower_*` hops (matches `52-wan-lro`).
pub fn resolve_phys_dev(sysroot: &str, dev: &str) -> Option<String> {
    if !valid_ifname(dev) {
        return None;
    }
    let mut cur = dev.to_string();
    for _ in 0..4 {
        if !valid_ifname(&cur) {
            return None;
        }
        let dev_dir = sysroot_path(sysroot, &format!("/sys/class/net/{cur}"));
        if dev_dir.join("bridge").is_dir() {
            break;
        }
        if let Ok(uevent) = fs::read_to_string(dev_dir.join("uevent")) {
            for line in uevent.lines() {
                if let Some(dt) = line.strip_prefix("DEVTYPE=") {
                    if !dt.is_empty() && dt != "vlan" {
                        return Some(cur);
                    }
                }
            }
        }
        let mut lower_targets = Vec::new();
        if let Ok(rd) = fs::read_dir(&dev_dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(target) = name.strip_prefix("lower_") {
                    lower_targets.push(target.to_string());
                }
            }
        }
        if lower_targets.len() > 1 {
            break;
        }
        if lower_targets.len() == 1 && lower_targets[0] != cur && valid_ifname(&lower_targets[0]) {
            cur = lower_targets.remove(0);
            continue;
        }
        if let Some((parent, suffix)) = cur.rsplit_once('.') {
            if !parent.is_empty()
                && !suffix.is_empty()
                && suffix.bytes().all(|b| b.is_ascii_digit())
                && valid_ifname(parent)
                && sysroot_path(sysroot, &format!("/sys/class/net/{parent}")).exists()
            {
                cur = parent.to_string();
                continue;
            }
        }
        break;
    }
    valid_ifname(&cur).then_some(cur)
}

fn valid_mtu_target(dev: &str) -> bool {
    valid_ifname(dev) && !dev.starts_with("br-") && !dev.starts_with("phy")
}

fn raise_mtu_if_needed(
    sysroot: &str,
    dev: &str,
    target: u32,
    dry_run: bool,
    actions: &mut Vec<String>,
) {
    if !valid_mtu_target(dev) {
        return;
    }
    let mtu_path = sysroot_path(sysroot, &format!("/sys/class/net/{dev}/mtu"));
    let cur = match fs::read_to_string(&mtu_path) {
        Ok(s) => match s.trim().parse::<u32>() {
            Ok(v) => v,
            Err(_) => return,
        },
        Err(_) => return,
    };
    if cur < target {
        let target_s = target.to_string();
        if let Err(e) = run_live_cmd(
            sysroot,
            dry_run,
            "ip",
            &["link", "set", "dev", dev, "mtu", &target_s],
            actions,
        ) {
            // Match `55-pppoe-mtu`: `ip link set ... || true` must not abort hotplug.
            actions.push(format!("warn: {e}"));
        }
    }
}

fn handle_pppoe_flowtable(ev: &HotplugEvent, rep: &mut HotplugReport) -> Result<(), String> {
    let iface = if ev.interface.is_empty() {
        "wan"
    } else {
        ev.interface.as_str()
    };
    if !valid_ifname(iface) {
        return Ok(());
    }
    let st = query_iface_status(&ev.sysroot, iface);
    if st.proto != "pppoe" || st.up == Some(false) {
        return Ok(());
    }
    let mut ppp_dev = st.l3_device;
    if ppp_dev.is_empty() {
        let cand = format!("pppoe-{iface}");
        if sysroot_path(&ev.sysroot, &format!("/sys/class/net/{cand}")).is_dir() {
            ppp_dev = cand;
        } else if let Ok(rd) = fs::read_dir(sysroot_path(&ev.sysroot, "/sys/class/net")) {
            let mut names: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for name in names {
                if name.starts_with("pppoe-") || is_ppp_numbered(&name) {
                    ppp_dev = name;
                    break;
                }
            }
        }
    }
    if !valid_ifname(&ppp_dev)
        || !sysroot_path(&ev.sysroot, &format!("/sys/class/net/{ppp_dev}")).is_dir()
    {
        return Ok(());
    }
    let Some(list) = run_capture(&ev.sysroot, "nft", &["list", "flowtable", "inet", "fw4", "ft"])
    else {
        return Ok(());
    };
    let devs = extract_flowtable_devices(&list);
    if devs.iter().any(|d| d == &ppp_dev) {
        return Ok(());
    }
    let flags = if list.contains("flags offload") {
        " flags offload;"
    } else {
        ""
    };
    let spec = format!("{{ hook ingress priority 0; devices = {{ \"{ppp_dev}\" }};{flags} }}");
    run_live_cmd(
        &ev.sysroot,
        ev.dry_run,
        "nft",
        &["add", "flowtable", "inet", "fw4", "ft", &spec],
        &mut rep.actions,
    )
}

fn handle_wan_lro(ev: &HotplugEvent, rep: &mut HotplugReport) -> Result<(), String> {
    if ev.interface == "lan" {
        if matches!(ev.action.as_str(), "ifup" | "ifupdate") {
            let lan2_dir = sysroot_path(&ev.sysroot, "/sys/class/net/lan2");
            if lan2_dir.is_dir() || ev.dry_run {
                // HL-06: never touch rx-lro on lan2 (GDM4/QDMA0); UDP GRO forwarding only.
                run_live_cmd(
                    &ev.sysroot,
                    ev.dry_run,
                    "ethtool",
                    &["-K", "lan2", "rx-udp-gro-forwarding", "on"],
                    &mut rep.actions,
                )?;
            }
        }
        return Ok(());
    }

    // WAN: resolve real physical device (through VLAN/lower_*), never assume logical name.
    let st = query_iface_status(&ev.sysroot, "wan");
    let raw_dev = if !st.device.is_empty() {
        st.device
    } else if let Ok(env_dev) = std::env::var("DEVICE") {
        if !env_dev.is_empty() {
            env_dev
        } else {
            "wan".to_string()
        }
    } else {
        "wan".to_string()
    };
    let Some(phys) = resolve_phys_dev(&ev.sysroot, &raw_dev) else {
        return Ok(());
    };
    if !sysroot_path(&ev.sysroot, &format!("/sys/class/net/{phys}")).is_dir() && !ev.dry_run {
        return Ok(());
    }
    let state = run_capture(&ev.sysroot, "ethtool", &["-k", &phys]).unwrap_or_default();
    let fixed_off = state.contains("large-receive-offload: off [fixed]");
    let already_on = state.contains("large-receive-offload: on");

    match ev.action.as_str() {
        "ifup" | "ifupdate" => {
            let _ = run_live_cmd(
                &ev.sysroot,
                ev.dry_run,
                "ethtool",
                &["-K", &phys, "rx-udp-gro-forwarding", "on"],
                &mut rep.actions,
            );
            if !fixed_off && !already_on {
                run_live_cmd(
                    &ev.sysroot,
                    ev.dry_run,
                    "ethtool",
                    &["-K", &phys, "rx-lro", "on"],
                    &mut rep.actions,
                )?;
            }
        }
        "ifdown" => {
            if !fixed_off {
                run_live_cmd(
                    &ev.sysroot,
                    ev.dry_run,
                    "ethtool",
                    &["-K", &phys, "rx-lro", "off"],
                    &mut rep.actions,
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn handle_pppoe_mtu(ev: &HotplugEvent, rep: &mut HotplugReport) {
    if !valid_uci_iface(&ev.interface) {
        return;
    }
    let st = query_iface_status(&ev.sysroot, &ev.interface);
    // Strict 55-pppoe-mtu semantics: NEVER touch IPoE / DHCP / static WAN!
    if st.proto != "pppoe" {
        return;
    }
    if !valid_mtu_target(&st.device) {
        return;
    }
    if let Some((parent, _vlan)) = st.device.split_once('.') {
        raise_mtu_if_needed(&ev.sysroot, parent, 1508, ev.dry_run, &mut rep.actions);
    }
    raise_mtu_if_needed(&ev.sysroot, &st.device, 1508, ev.dry_run, &mut rep.actions);
}

fn is_valid_phy_name(name: &str) -> bool {
    name.strip_prefix("phy")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        && valid_ifname(name)
}

fn resolve_wifi_phy(sysroot: &str, ifname: &str) -> String {
    if valid_ifname(ifname) {
        let name_path = sysroot_path(sysroot, &format!("/sys/class/net/{ifname}/phy80211/name"));
        if let Some(raw) = read_regular_no_symlink_small(&name_path) {
            let phy = raw.trim();
            if is_valid_phy_name(phy) {
                return phy.to_string();
            }
        }
    }
    if ifname.starts_with("phy") {
        if let Some((prefix, _)) = ifname.split_once('-') {
            let base = prefix.split_once('.').map(|(b, _)| b).unwrap_or(prefix);
            if is_valid_phy_name(base) {
                return base.to_string();
            }
        }
    }
    "phy0".to_string()
}

fn log_wifi_action(ev: &HotplugEvent, msg: &str, actions: &mut Vec<String>) {
    if let Err(e) = run_live_cmd(
        &ev.sysroot,
        ev.dry_run,
        "logger",
        &["-t", "xr1710g-wifi", msg],
        actions,
    ) {
        actions.push(format!("warn: {msg} ({e})"));
    }
}

/// W3-07 (CANON-092): Read-only `nohwcrypt` check on HL-01 (no ARMv8 CE) SoC.
/// Rejects symlinks, bounds read size, performs zero writes, and is Fail-Open.
/// Matches `ieee80211/20-xr1710g-wireless-defaults` (no ifname) and
/// `net/21-xr1710g-txpower-guard` (with `(<ifname>)`) verbatim.
fn check_hw_crypto_offload(ev: &HotplugEvent, ifname: Option<&str>, rep: &mut HotplugReport) {
    const PARAMS: &[(&str, &str)] = &[
        ("/sys/module/mt76/parameters", "nohwcrypt"),
        ("/sys/module/mt7996e/parameters", "nohwcrypt"),
    ];
    for &(dir_abs, leaf) in PARAMS {
        let dir = sysroot_path(&ev.sysroot, dir_abs);
        let Ok(dir_meta) = fs::symlink_metadata(&dir) else {
            continue;
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
            continue;
        }
        let Some(raw) = read_regular_no_symlink_small(&dir.join(leaf)) else {
            continue;
        };
        if matches!(raw.trim(), "1" | "Y" | "y") {
            let msg = match ifname {
                Some(name) => format!(
                    "WARNING: nohwcrypt=1 detected on HL-01 no-CE SoC ({name}); WPA3-SAE GCMP-256 hardware offload degraded"
                ),
                None => "WARNING: nohwcrypt=1 detected on HL-01 no-CE SoC; WPA3-SAE GCMP-256 hardware offload degraded".to_string(),
            };
            log_wifi_action(ev, &msg, &mut rep.actions);
            return;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TxPowerState {
    Positive(String),
    Zero,
    Absent,
}

fn parse_txpower_state(iw_info: &str) -> TxPowerState {
    for line in iw_info.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("txpower ") else {
            continue;
        };
        let Some((val, tail)) = rest.split_once(' ') else {
            continue;
        };
        if val.is_empty()
            || val.starts_with('.')
            || val.ends_with('.')
            || !val.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            || val.bytes().filter(|&b| b == b'.').count() > 1
        {
            continue;
        }
        if !(tail == "dBm" || tail.starts_with("dBm ") || tail.starts_with("dBm\t")) {
            continue;
        }
        if val.bytes().all(|b| b == b'0' || b == b'.') {
            return TxPowerState::Zero;
        }
        return TxPowerState::Positive(val.to_string());
    }
    TxPowerState::Absent
}

fn parse_clamped_env_u64(var: &str, default: u64, max: u64) -> u64 {
    match std::env::var(var) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return default;
            }
            trimmed.parse::<u64>().unwrap_or(max).min(max)
        }
        Err(_) => default,
    }
}

fn handle_txpower_guard_with(
    ev: &HotplugEvent,
    ifname: &str,
    retries: u32,
    delay: Duration,
    rep: &mut HotplugReport,
) {
    if !valid_ifname(ifname) {
        return;
    }
    // On change/move, perform only a single immediate non-sleeping probe.
    let (max_sleeps, step_delay) = if ev.action == "add" {
        (retries, delay)
    } else {
        (0, Duration::ZERO)
    };
    let wall_cap = Duration::from_millis(MAX_TXPOWER_WALL_CLOCK_MS);
    let started = std::time::Instant::now();
    let mut total_sleeps = 0u32;
    let mut refreshed = false;

    loop {
        let Some(info) = run_capture(&ev.sysroot, "iw", &["dev", ifname, "info"]) else {
            if refreshed && !ev.dry_run {
                let final_msg =
                    format!("WARNING: iw dev {ifname} info failed after txpower refresh");
                log_wifi_action(ev, &final_msg, &mut rep.actions);
            }
            return;
        };
        let state = parse_txpower_state(&info);

        match state {
            TxPowerState::Positive(dbm) => {
                if refreshed {
                    let msg = format!("txpower recovered on {ifname} ({dbm} dBm)");
                    log_wifi_action(ev, &msg, &mut rep.actions);
                }
                return;
            }
            TxPowerState::Zero => {
                if refreshed && (total_sleeps >= max_sleeps || started.elapsed() >= wall_cap) {
                    let final_msg = format!(
                        "WARNING: txpower remained 0 dBm on {ifname} after {max_sleeps} retries"
                    );
                    log_wifi_action(ev, &final_msg, &mut rep.actions);
                    return;
                }
                let msg = if !refreshed {
                    format!("cold-boot txpower=0 dBm on {ifname}; refreshing auto power limit")
                } else {
                    format!(
                        "txpower still 0 dBm on {ifname} (retry {total_sleeps}/{max_sleeps}); refreshing auto power limit"
                    )
                };
                log_wifi_action(ev, &msg, &mut rep.actions);
                if let Err(e) = run_live_cmd(
                    &ev.sysroot,
                    ev.dry_run,
                    "iw",
                    &["dev", ifname, "set", "txpower", "auto"],
                    &mut rep.actions,
                ) {
                    rep.actions.push(format!("warn: {e}"));
                }
                refreshed = true;
                if ev.dry_run || total_sleeps >= max_sleeps {
                    return;
                }
                let remaining = wall_cap.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return;
                }
                total_sleeps += 1;
                let nap = step_delay.min(remaining);
                if !nap.is_zero() {
                    std::thread::sleep(nap);
                }
            }
            TxPowerState::Absent => {
                if ev.dry_run || total_sleeps >= max_sleeps {
                    if refreshed && !ev.dry_run {
                        let final_msg =
                            format!("WARNING: txpower missing on {ifname} after refresh");
                        log_wifi_action(ev, &final_msg, &mut rep.actions);
                    }
                    return;
                }
                let remaining = wall_cap.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    if refreshed {
                        let final_msg =
                            format!("WARNING: txpower missing on {ifname} after refresh");
                        log_wifi_action(ev, &final_msg, &mut rep.actions);
                    }
                    return;
                }
                total_sleeps += 1;
                let nap = step_delay.min(remaining);
                if !nap.is_zero() {
                    std::thread::sleep(nap);
                }
            }
        }
    }
}

fn handle_txpower_guard(ev: &HotplugEvent, ifname: &str, rep: &mut HotplugReport) {
    let retries = parse_clamped_env_u64(
        "XR1710G_TXPOWER_RETRIES",
        DEFAULT_TXPOWER_RETRIES as u64,
        MAX_TXPOWER_RETRIES as u64,
    ) as u32;
    let delay_ms = parse_clamped_env_u64(
        "XR1710G_TXPOWER_DELAY_MS",
        DEFAULT_TXPOWER_DELAY_MS,
        MAX_TXPOWER_DELAY_MS,
    );
    handle_txpower_guard_with(ev, ifname, retries, Duration::from_millis(delay_ms), rep);
}

fn is_bridge_hw_ignored(dev: &str, bridge: &str) -> bool {
    if dev.is_empty() || dev == "lo" || dev == bridge || is_ppp_numbered(dev) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "pppoe-",
        "wan",
        "wg",
        "tun",
        "ifb",
        "tailscale",
        "veth",
        "docker",
        "dummy",
        "sit",
        "gre",
    ];
    PREFIXES.iter().any(|p| dev.starts_with(p))
}

fn should_trigger_bridge_hw_offload(sysroot: &str, action: &str, dev: &str, bridge: &str) -> bool {
    if !valid_ifname(dev) {
        return false;
    }
    let master_path = sysroot_path(sysroot, &format!("/sys/class/net/{dev}/master"));
    if fs::symlink_metadata(&master_path).is_ok() {
        return fs::read_link(&master_path)
            .ok()
            .and_then(|t| t.file_name().map(|s| s.to_string_lossy().into_owned()))
            .as_deref()
            == Some(bridge);
    }
    // On ACTION=remove the sysfs master symlink is usually already gone.
    action == "remove"
}

fn bridge_hw_lock_paths(sysroot: &str) -> (PathBuf, PathBuf) {
    let lock = sysroot_path(sysroot, BRIDGE_HW_LOCK_PATH);
    let dirty = PathBuf::from(format!("{}.dirty", lock.display()));
    (lock, dirty)
}

fn ensure_lock_dir_and_paths(lock_path: &Path, dirty_path: &Path) -> Result<(), String> {
    if let Some(dir) = lock_path.parent() {
        if let Ok(meta) = fs::symlink_metadata(dir) {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink lock dir: {}", dir.display()));
            }
            if !meta.is_dir() {
                return Err(format!("lock dir is not a directory: {}", dir.display()));
            }
        } else {
            fs::create_dir_all(dir)
                .map_err(|e| format!("create lock dir {}: {e}", dir.display()))?;
            let meta = fs::symlink_metadata(dir)
                .map_err(|e| format!("stat lock dir {}: {e}", dir.display()))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!("invalid lock dir after create: {}", dir.display()));
            }
        }
        let mut perm = fs::metadata(dir)
            .map_err(|e| format!("metadata {}: {e}", dir.display()))?
            .permissions();
        perm.set_mode(0o700);
        fs::set_permissions(dir, perm)
            .map_err(|e| format!("chmod 0700 {}: {e}", dir.display()))?;
    }
    for p in [lock_path, dirty_path] {
        if let Ok(meta) = fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() {
                return Err(format!("refusing symlink path: {}", p.display()));
            }
        }
    }
    Ok(())
}

fn lock_is_stale(lock_path: &Path, dead_pid_age: Duration, max_age: Duration) -> Result<bool, String> {
    let meta = match fs::symlink_metadata(lock_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(format!("stat {}: {e}", lock_path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink lock file: {}", lock_path.display()));
    }
    let age = meta
        .modified()
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .unwrap_or(Duration::ZERO);
    if age >= max_age {
        return Ok(true);
    }
    if age >= dead_pid_age {
        if let Ok(raw) = fs::read_to_string(lock_path) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                if !Path::new(&format!("/proc/{pid}")).exists() {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn is_lock_live(lock_path: &Path) -> bool {
    match fs::symlink_metadata(lock_path) {
        Ok(m) if !m.file_type().is_symlink() => {
            !matches!(lock_is_stale(lock_path, STALE_LOCK_DEAD_PID_AGE, STALE_LOCK_MAX_AGE), Ok(true))
        }
        _ => false,
    }
}

struct LockFileGuard {
    path: PathBuf,
}

impl Drop for LockFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn try_acquire_lock_with_ages(
    lock_path: &Path,
    dead_pid_age: Duration,
    max_age: Duration,
) -> Result<Option<LockFileGuard>, String> {
    for _ in 0..3 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path)
        {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                return Ok(Some(LockFileGuard {
                    path: lock_path.to_path_buf(),
                }));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if !lock_is_stale(lock_path, dead_pid_age, max_age)? {
                    return Ok(None);
                }
                let _ = fs::remove_file(lock_path);
            }
            Err(e) => return Err(format!("open lock {}: {e}", lock_path.display())),
        }
    }
    Ok(None)
}

fn touch_dirty_file(lock_path: &Path, dirty_path: &Path) -> Result<(), String> {
    ensure_lock_dir_and_paths(lock_path, dirty_path)?;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dirty_path)
        .map_err(|e| format!("touch dirty {}: {e}", dirty_path.display()))?;
    Ok(())
}

fn run_bridge_hw_debounce_loop<F>(
    lock_path: &Path,
    dirty_path: &Path,
    debounce: Duration,
    mut reload_fn: F,
) -> Result<usize, String>
where
    F: FnMut(),
{
    ensure_lock_dir_and_paths(lock_path, dirty_path)?;
    let mut reloads = 0usize;
    loop {
        let Some(guard) =
            try_acquire_lock_with_ages(lock_path, STALE_LOCK_DEAD_PID_AGE, STALE_LOCK_MAX_AGE)?
        else {
            return Ok(reloads);
        };
        while dirty_path.exists() {
            if !debounce.is_zero() {
                std::thread::sleep(debounce);
            }
            match fs::remove_file(dirty_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("remove dirty {}: {e}", dirty_path.display())),
            }
            reload_fn();
            reloads += 1;
        }
        drop(guard);
        // Close the lost-wakeup window if another event dirtied the flag right as we unlocked.
        if !dirty_path.exists() {
            return Ok(reloads);
        }
    }
}

fn read_regular_no_symlink_small(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(xr_sys::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let mut buf = String::new();
    file.take(MAX_SYSFS_INT_BYTES).read_to_string(&mut buf).ok()?;
    Some(buf)
}

/// Read `airoha_eth` PPE binding ageing parameter in seconds (1:1 parity with
/// `51-bridge-hw-offload::read_ppe_age_sec`): symlink or invalid -> 60, `< 1` -> 60, `> 32767` -> 32767.
fn read_ppe_age_sec(sysroot: &str, param_name: &str) -> u32 {
    let param_dir = sysroot_path(sysroot, "/sys/module/airoha_eth/parameters");
    let Ok(dir_meta) = fs::symlink_metadata(&param_dir) else {
        return PPE_AGE_DEFAULT_SEC;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.file_type().is_dir() {
        return PPE_AGE_DEFAULT_SEC;
    }
    let Some(raw) = read_regular_no_symlink_small(&param_dir.join(param_name)) else {
        return PPE_AGE_DEFAULT_SEC;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return PPE_AGE_DEFAULT_SEC;
    }
    let stripped = trimmed.trim_start_matches('0');
    if stripped.is_empty() {
        return PPE_AGE_DEFAULT_SEC;
    }
    if stripped.len() > 5 {
        return PPE_AGE_MAX_SEC;
    }
    match stripped.parse::<u32>() {
        Ok(v) if v > PPE_AGE_MAX_SEC => PPE_AGE_MAX_SEC,
        Ok(v) => v,
        Err(_) => PPE_AGE_DEFAULT_SEC,
    }
}

/// Align `<bridge>` FDB `ageing_time` floor with `airoha_eth` PPE binding ageing
/// (1:1 parity with `51-bridge-hw-offload::align_bridge_fdb_ageing`).
/// Note: `/sys/class/net/<bridge>` itself is a legitimate kernel class symlink;
/// only `<bridge>/bridge` and `<bridge>/bridge/ageing_time` reject symlinks and use `O_NOFOLLOW`.
fn align_bridge_fdb_ageing(
    sysroot: &str,
    bridge: &str,
    dry_run: bool,
    actions: &mut Vec<String>,
) {
    if !valid_ifname(bridge) {
        return;
    }
    let br_dir = sysroot_path(sysroot, &format!("/sys/class/net/{bridge}/bridge"));
    let Ok(br_meta) = fs::symlink_metadata(&br_dir) else {
        return;
    };
    if br_meta.file_type().is_symlink() || !br_meta.file_type().is_dir() {
        return;
    }
    let age_path = br_dir.join("ageing_time");
    let Some(raw_cur) = read_regular_no_symlink_small(&age_path) else {
        return;
    };
    let trimmed = raw_cur.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return;
    }
    let stripped = trimmed.trim_start_matches('0');
    let cur_cs = if stripped.is_empty() {
        0u32
    } else if stripped.len() > 6 {
        return;
    } else {
        match stripped.parse::<u32>() {
            Ok(v) => v,
            Err(_) => return,
        }
    };
    if cur_cs >= FDB_AGE_MAX_CS {
        return;
    }

    let tcp = read_ppe_age_sec(sysroot, "ppe_bnd_age_tcp");
    let udp = read_ppe_age_sec(sysroot, "ppe_bnd_age_udp");
    let max_age = tcp.max(udp);
    let target_sec = max_age.saturating_add(60).max(FDB_AGE_FLOOR_SEC);
    let target_cs = target_sec.saturating_mul(100).min(FDB_AGE_MAX_CS);

    if cur_cs < target_cs {
        if dry_run {
            actions.push(format!(
                "dry-run: align {bridge} fdb ageing_time {cur_cs} -> {target_cs}"
            ));
            return;
        }
        let write_res = OpenOptions::new()
            .write(true)
            .truncate(true)
            .custom_flags(xr_sys::O_NOFOLLOW)
            .open(&age_path)
            .and_then(|mut f| writeln!(f, "{target_cs}"));
        match write_res {
            Ok(()) => actions.push(format!(
                "aligned {bridge} fdb ageing_time {cur_cs} -> {target_cs}"
            )),
            Err(e) => actions.push(format!("warn: write {}: {e}", age_path.display())),
        }
    }
}

fn handle_bridge_hw_offload(ev: &HotplugEvent, rep: &mut HotplugReport) -> Result<(), String> {
    if is_bridge_hw_ignored(&ev.devicename, DEFAULT_BRIDGE) {
        return Ok(());
    }
    rep.matched_handlers.push("net/50-bridge-hw-offload");
    if !should_trigger_bridge_hw_offload(&ev.sysroot, &ev.action, &ev.devicename, DEFAULT_BRIDGE) {
        return Ok(());
    }
    align_bridge_fdb_ageing(&ev.sysroot, DEFAULT_BRIDGE, ev.dry_run, &mut rep.actions);
    let (lock_path, dirty_path) = bridge_hw_lock_paths(&ev.sysroot);
    if ev.dry_run {
        rep.actions.push(format!(
            "dry-run: touch {} && debounce={DEFAULT_BRIDGE_HW_DEBOUNCE_SECS}s /etc/init.d/firewall reload",
            dirty_path.display()
        ));
        return Ok(());
    }
    touch_dirty_file(&lock_path, &dirty_path)?;
    if is_lock_live(&lock_path) {
        rep.actions.push(format!(
            "coalesced bridge-hw-offload reload for {} ({})",
            ev.devicename, ev.action
        ));
        return Ok(());
    }
    let exe =
        std::env::current_exe().map_err(|e| format!("current_exe for bridge-hw worker: {e}"))?;
    let mut cmd = Command::new(&exe);
    if exe.file_name().and_then(|s| s.to_str()) != Some("xr-hotplug") {
        cmd.arg("hotplug");
    }
    cmd.arg("--bridge-hw-worker");
    if !ev.sysroot.is_empty() {
        cmd.arg("--sysroot").arg(&ev.sysroot);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn bridge-hw worker: {e}"))?;
    rep.actions.push(format!(
        "scheduled bridge-hw-offload reload for {} ({}, debounce={DEFAULT_BRIDGE_HW_DEBOUNCE_SECS}s)",
        ev.devicename, ev.action
    ));
    Ok(())
}

fn handle_lan_eee(ev: &HotplugEvent, rep: &mut HotplugReport) {
    let mode = match ev.devicename.as_str() {
        "wan" | "lan2" => "off",
        "lan3" | "lan4" => match run_capture(
            &ev.sysroot,
            "uci",
            &["-q", "get", "network.@globals[0].gphy_eee"],
        ) {
            Some(v) if v.trim() == "1" => "on",
            _ => "off",
        },
        _ => return,
    };
    rep.matched_handlers.push("net/52-lan-eee");
    if let Err(e) = run_live_cmd(
        &ev.sysroot,
        ev.dry_run,
        "ethtool",
        &["--set-eee", ev.devicename.as_str(), "eee", mode],
        &mut rep.actions,
    ) {
        // Match `52-lan-eee`: `ethtool --set-eee ... || true`.
        rep.actions.push(format!("warn: {e}"));
    }
}

fn record_err(slot: &mut Option<String>, res: Result<(), String>) {
    if let Err(e) = res {
        if slot.is_none() {
            *slot = Some(e);
        }
    }
}

pub fn dispatch_event(ev: &HotplugEvent) -> Result<HotplugReport, String> {
    let mut rep = HotplugReport {
        matched_handlers: Vec::new(),
        actions: Vec::new(),
    };
    let mut first_err: Option<String> = None;
    let board = read_board_name(&ev.sysroot);
    let is_xr1710g = board == "gemtek,xr1710g-ubi";

    match ev.subsystem.as_str() {
        "firewall" => {
            if matches!(
                ev.action.as_str(),
                "" | "includes" | "reload" | "start" | "restart" | "ifup" | "ifupdate"
            ) {
                rep.matched_handlers.push("firewall/54-pppoe-flowtable");
                handle_pppoe_flowtable(ev, &mut rep)?;
            }
        }
        "ieee80211" => {
            if ev.action == "add" && is_xr1710g {
                rep.matched_handlers
                    .push("ieee80211/20-xr1710g-wireless-defaults");
                let phy = if ev.devicename.is_empty() {
                    "phy0"
                } else {
                    ev.devicename.as_str()
                };
                enable_implicit_txbf(&ev.sysroot, phy, ev.dry_run, &mut rep.actions)?;
                check_hw_crypto_offload(ev, None, &mut rep);
            }
        }
        "iface" => {
            if ev.action == "ifup" && ev.interface == "lan" {
                rep.matched_handlers.push("iface/51-bridge-hw-offload");
                align_bridge_fdb_ageing(&ev.sysroot, DEFAULT_BRIDGE, ev.dry_run, &mut rep.actions);
                record_err(
                    &mut first_err,
                    run_live_cmd(
                        &ev.sysroot,
                        ev.dry_run,
                        "/etc/init.d/firewall",
                        &["reload"],
                        &mut rep.actions,
                    ),
                );
            }
            if matches!(ev.action.as_str(), "ifup" | "ifupdate" | "ifdown")
                && matches!(ev.interface.as_str(), "wan" | "lan")
            {
                rep.matched_handlers.push("iface/52-wan-lro");
                record_err(&mut first_err, handle_wan_lro(ev, &mut rep));
            }
            if matches!(ev.action.as_str(), "ifup" | "ifupdate") {
                if ev.interface == "wan" {
                    rep.matched_handlers.push("iface/54-pppoe-flowtable");
                    record_err(
                        &mut first_err,
                        run_live_cmd(
                            &ev.sysroot,
                            ev.dry_run,
                            "/etc/init.d/firewall",
                            &["reload"],
                            &mut rep.actions,
                        ),
                    );
                }
                if valid_uci_iface(&ev.interface) {
                    rep.matched_handlers.push("iface/55-pppoe-mtu");
                    handle_pppoe_mtu(ev, &mut rep);
                }
            }
        }
        "net" => {
            let ifname = if !ev.interface.is_empty() {
                ev.interface.as_str()
            } else {
                ev.devicename.as_str()
            };
            let is_ap = (ifname.starts_with("phy")
                && (ifname.contains("-ap") || ifname.contains("-mld")))
                || ifname.starts_with("ap-mld");
            if is_xr1710g && is_ap {
                if ev.action == "add" {
                    rep.matched_handlers.push("net/20-xr1710g-implicit-txbf");
                    let phy = resolve_wifi_phy(&ev.sysroot, ifname);
                    record_err(
                        &mut first_err,
                        enable_implicit_txbf(&ev.sysroot, &phy, ev.dry_run, &mut rep.actions),
                    );
                    check_hw_crypto_offload(ev, Some(ifname), &mut rep);
                }
                if matches!(ev.action.as_str(), "add" | "change" | "move") {
                    rep.matched_handlers.push("net/21-xr1710g-txpower-guard");
                    handle_txpower_guard(ev, ifname, &mut rep);
                }
            }
            if matches!(ev.action.as_str(), "add" | "remove") && !ev.devicename.is_empty() {
                record_err(&mut first_err, handle_bridge_hw_offload(ev, &mut rep));
            }
            if matches!(ev.action.as_str(), "add" | "move") {
                handle_lan_eee(ev, &mut rep);
            }
        }
        other => return Err(format!("unknown hotplug subsystem: {other}")),
    }

    match first_err {
        Some(e) => Err(e),
        None => Ok(rep),
    }
}

fn enable_implicit_txbf(
    sysroot: &str,
    phy: &str,
    dry_run: bool,
    actions: &mut Vec<String>,
) -> Result<(), String> {
    if !valid_ifname(phy) {
        return Err(format!("invalid phy name: {phy}"));
    }
    let p = sysroot_path(
        sysroot,
        &format!("/sys/kernel/debug/ieee80211/{phy}/mt76/implicit_txbf"),
    );
    match fs::symlink_metadata(&p) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                actions.push(format!("skip symlink: {}", p.display()));
                return Ok(());
            }
            if !meta.file_type().is_file() {
                return Ok(());
            }
            if let Some(cur) = read_regular_no_symlink_small(&p) {
                if cur.trim() == "1" {
                    return Ok(());
                }
            }
            if dry_run {
                actions.push(format!("dry-run: write 1 -> {}", p.display()));
                return Ok(());
            }
            match OpenOptions::new()
                .write(true)
                .truncate(true)
                .custom_flags(xr_sys::O_NOFOLLOW)
                .open(&p)
                .and_then(|mut f| f.write_all(b"1\n"))
            {
                Ok(()) => actions.push(format!("enabled implicit_txbf on {phy}")),
                Err(e) => actions.push(format!("warn: write {}: {e}", p.display())),
            }
        }
        Err(_) => {
            if dry_run {
                actions.push(format!("dry-run: write 1 -> {}", p.display()));
            }
        }
    }
    Ok(())
}

fn run_bridge_hw_worker(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            other => return Err(format!("unknown bridge-hw-worker option: {other}")),
        }
        i += 1;
    }
    let (lock_path, dirty_path) = bridge_hw_lock_paths(&sysroot);
    let _ = run_bridge_hw_debounce_loop(
        &lock_path,
        &dirty_path,
        Duration::from_secs(DEFAULT_BRIDGE_HW_DEBOUNCE_SECS),
        || {
            let mut worker_actions = Vec::new();
            align_bridge_fdb_ageing(&sysroot, DEFAULT_BRIDGE, false, &mut worker_actions);
            for act in &worker_actions {
                if act.starts_with("warn:") {
                    eprintln!("xr-hotplug[worker]: {act}");
                }
            }
            let resolved = if !sysroot.is_empty() {
                sysroot_path(&sysroot, "/etc/init.d/firewall")
            } else {
                PathBuf::from("/etc/init.d/firewall")
            };
            let _ = Command::new(resolved)
                .arg("reload")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        },
    )?;
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), String> {
    if args.first().map(|s| s.as_str()) == Some("--bridge-hw-worker") {
        return run_bridge_hw_worker(&args[1..]);
    }
    let mut ev = HotplugEvent {
        subsystem: args.first().cloned().unwrap_or_default(),
        action: std::env::var("ACTION").unwrap_or_default(),
        interface: std::env::var("INTERFACE").unwrap_or_default(),
        devicename: std::env::var("DEVICENAME").unwrap_or_default(),
        sysroot: std::env::var("NPU_SYSROOT").unwrap_or_default(),
        dry_run: false,
    };

    let mut i = if args.is_empty() { 0 } else { 1 };
    while i < args.len() {
        match args[i].as_str() {
            "--action" => {
                i += 1;
                ev.action = args.get(i).ok_or("--action requires value")?.clone();
            }
            "--interface" => {
                i += 1;
                ev.interface = args.get(i).ok_or("--interface requires value")?.clone();
            }
            "--devicename" => {
                i += 1;
                ev.devicename = args.get(i).ok_or("--devicename requires value")?.clone();
            }
            "--sysroot" => {
                i += 1;
                ev.sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--dry-run" => ev.dry_run = true,
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box hotplug <firewall|ieee80211|iface|net> [--action ACT] [--interface IF] [--devicename DEV] [--dry-run]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown hotplug option: {other}")),
        }
        i += 1;
    }

    if ev.subsystem.is_empty() {
        return Err("hotplug requires <firewall|ieee80211|iface|net>".to_string());
    }
    let rep = dispatch_event(&ev)?;
    println!(
        "hotplug[{}]: matched={} actions={}",
        ev.subsystem,
        rep.matched_handlers.join(","),
        rep.actions.len()
    );
    for a in &rep.actions {
        println!("  - {a}");
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    static TEST_FORK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(crate) fn lock_exec() -> std::sync::MutexGuard<'static, ()> {
        TEST_FORK_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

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

    fn unique_tmp_dir(prefix: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()))
    }

    #[test]
    fn hotplug_dispatches_all_10_scripts_dry_run() {
        let _exec_guard = lock_exec();
        let tmp = unique_tmp_dir("xr-hp-test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/lan2")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/wan")).unwrap();
        let sr = tmp.to_str().unwrap().to_string();

        let r_fw = dispatch_event(&HotplugEvent {
            subsystem: "firewall".into(),
            action: "reload".into(),
            interface: "wan".into(),
            devicename: String::new(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_fw.matched_handlers.contains(&"firewall/54-pppoe-flowtable"));

        let r_ieee = dispatch_event(&HotplugEvent {
            subsystem: "ieee80211".into(),
            action: "add".into(),
            interface: String::new(),
            devicename: "phy0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_ieee
            .matched_handlers
            .contains(&"ieee80211/20-xr1710g-wireless-defaults"));

        let r_if_wan = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifup".into(),
            interface: "wan".into(),
            devicename: String::new(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_if_wan.matched_handlers.contains(&"iface/52-wan-lro"));
        assert!(r_if_wan.matched_handlers.contains(&"iface/54-pppoe-flowtable"));
        assert!(r_if_wan.matched_handlers.contains(&"iface/55-pppoe-mtu"));

        let r_if_lan = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifup".into(),
            interface: "lan".into(),
            devicename: String::new(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_if_lan.matched_handlers.contains(&"iface/51-bridge-hw-offload"));
        assert!(r_if_lan
            .actions
            .iter()
            .any(|a| a.contains("ethtool -K lan2 rx-udp-gro-forwarding on")));
        assert!(!r_if_lan
            .actions
            .iter()
            .any(|a| a.contains("ethtool -K lan lro")));

        let r_net_ap = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "phy1-ap0".into(),
            devicename: "phy1-ap0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_net_ap.matched_handlers.contains(&"net/20-xr1710g-implicit-txbf"));
        assert!(r_net_ap.matched_handlers.contains(&"net/21-xr1710g-txpower-guard"));
        assert!(r_net_ap.matched_handlers.contains(&"net/50-bridge-hw-offload"));

        let r_net_eee = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: String::new(),
            devicename: "lan2".into(),
            sysroot: sr,
            dry_run: true,
        })
        .unwrap();
        assert!(r_net_eee.matched_handlers.contains(&"net/52-lan-eee"));
        assert!(r_net_eee
            .actions
            .iter()
            .any(|a| a.contains("ethtool --set-eee lan2 eee off")));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ipoe_wan_never_gets_mtu_1508_while_pppoe_vlan_raises_parent_and_vlan() {
        let _exec_guard = lock_exec();
        let tmp = unique_tmp_dir("xr-hp-mtu");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sys/class/net/wan")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/wan.100")).unwrap();
        fs::write(tmp.join("sys/class/net/wan/mtu"), "1500\n").unwrap();
        fs::write(tmp.join("sys/class/net/wan.100/mtu"), "1500\n").unwrap();
        fs::write(tmp.join("sys/class/net/wan.100/uevent"), "DEVTYPE=vlan\n").unwrap();
        let sr = tmp.to_str().unwrap().to_string();

        // IPoE (dhcp) WAN: must NOT touch MTU!
        write_exe(
            &tmp.join("usr/bin/ubus"),
            "#!/bin/sh\necho '{\"proto\":\"dhcp\",\"up\":true,\"device\":\"wan\"}'\n",
        );
        let r_ipoe = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifup".into(),
            interface: "wan".into(),
            devicename: String::new(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(!r_ipoe.actions.iter().any(|a| a.contains("mtu 1508")));
        assert!(r_ipoe
            .actions
            .iter()
            .any(|a| a.contains("ethtool -K wan rx-lro on")));

        // PPPoE on VLAN wan.100: must raise both parent `wan` and `wan.100` to 1508,
        // and resolve WAN LRO to physical `wan`!
        write_exe(
            &tmp.join("usr/bin/ubus"),
            "#!/bin/sh\necho '{\"proto\":\"pppoe\",\"up\":true,\"device\":\"wan.100\",\"l3_device\":\"pppoe-wan\"}'\n",
        );
        let r_pppoe = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifup".into(),
            interface: "wan".into(),
            devicename: String::new(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_pppoe
            .actions
            .iter()
            .any(|a| a.contains("ip link set dev wan mtu 1508")));
        assert!(r_pppoe
            .actions
            .iter()
            .any(|a| a.contains("ip link set dev wan.100 mtu 1508")));
        assert!(r_pppoe
            .actions
            .iter()
            .any(|a| a.contains("ethtool -K wan rx-lro on")));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pppoe_flowtable_adds_missing_ppp_device_via_nft() {
        let _exec_guard = lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-hp-ft-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sys/class/net/pppoe-wan")).unwrap();
        write_exe(
            &tmp.join("usr/bin/ubus"),
            "#!/bin/sh\necho '{\"proto\":\"pppoe\",\"up\":true,\"device\":\"wan\",\"l3_device\":\"pppoe-wan\"}'\n",
        );
        write_exe(
            &tmp.join("usr/sbin/nft"),
            "#!/bin/sh\necho 'table inet fw4 { flowtable ft { hook ingress priority 0; devices = { \"br-lan\", \"wan\" }; flags offload; } }'\n",
        );
        let sr = tmp.to_str().unwrap().to_string();
        let rep = dispatch_event(&HotplugEvent {
            subsystem: "firewall".into(),
            action: "reload".into(),
            interface: "wan".into(),
            devicename: String::new(),
            sysroot: sr,
            dry_run: true,
        })
        .unwrap();
        assert!(rep.actions.iter().any(|a| {
            a.contains("nft add flowtable inet fw4 ft") && a.contains("\"pppoe-wan\"")
        }));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn json_top_level_ignores_nested_keys_and_multi_wan_pppoe_mtu_generalizes() {
        let nested = r#"{"inactive":{"proto":"dhcp","device":"eth9"},"proto":"pppoe","up":true,"device":"wan2.200","l3_device":"pppoe-wan2"}"#;
        assert_eq!(extract_json_string(nested, "proto").as_deref(), Some("pppoe"));
        assert_eq!(extract_json_string(nested, "device").as_deref(), Some("wan2.200"));
        assert_eq!(extract_json_bool(nested, "up"), Some(true));
        assert_eq!(extract_json_bool(r#"{"nested":{"up":false},"up":true}"#, "up"), Some(true));
        assert_eq!(extract_json_bool(r#"{"up":true_ish}"#, "up"), None);

        let _exec_guard = lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-hp-multiwan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        for d in ["wan2", "wan2.200", "br-lan", "phy0-ap0"] {
            fs::create_dir_all(tmp.join("sys/class/net").join(d)).unwrap();
            fs::write(tmp.join("sys/class/net").join(d).join("mtu"), "1500\n").unwrap();
        }
        write_exe(
            &tmp.join("usr/bin/ubus"),
            "#!/bin/sh\ncase \"$4\" in\n  network.interface.wan2) echo '{\"proto\":\"pppoe\",\"up\":true,\"device\":\"wan2.200\"}' ;;\n  network.interface.wan_secondary_pppoe) echo '{\"proto\":\"pppoe\",\"up\":true,\"device\":\"wan2.200\"}' ;;\n  network.interface.wan3) echo '{\"proto\":\"pppoe\",\"up\":true,\"device\":\"br-lan\"}' ;;\n  network.interface.wan4) echo '{\"proto\":\"pppoe\",\"up\":true,\"device\":\"phy0-ap0\"}' ;;\n  *) echo '{\"proto\":\"dhcp\",\"up\":true,\"device\":\"eth0\"}' ;;\nesac\n",
        );
        // Failing `ip` command must NOT abort hotplug (shell `|| true` parity).
        write_exe(&tmp.join("sbin/ip"), "#!/bin/sh\nexit 1\n");
        let sr = tmp.to_str().unwrap().to_string();

        // wan2 (non-default PPPoE): raises parent & VLAN to 1508 without fw4 reload.
        let r_wan2 = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifupdate".into(),
            interface: "wan2".into(),
            devicename: String::new(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_wan2.matched_handlers.contains(&"iface/55-pppoe-mtu"));
        assert!(!r_wan2.matched_handlers.contains(&"iface/54-pppoe-flowtable"));
        assert!(r_wan2
            .actions
            .iter()
            .any(|a| a.contains("ip link set dev wan2 mtu 1508")));
        assert!(r_wan2
            .actions
            .iter()
            .any(|a| a.contains("ip link set dev wan2.200 mtu 1508")));

        // >15-char UCI logical interface name (allowed by 438d2f6399).
        let r_long = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifup".into(),
            interface: "wan_secondary_pppoe".into(),
            devicename: String::new(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_long
            .actions
            .iter()
            .any(|a| a.contains("ip link set dev wan2.200 mtu 1508")));

        // Never modify br-* or phy* even if proto=pppoe.
        for skip_if in ["wan3", "wan4"] {
            let r = dispatch_event(&HotplugEvent {
                subsystem: "iface".into(),
                action: "ifup".into(),
                interface: skip_if.into(),
                devicename: String::new(),
                sysroot: sr.clone(),
                dry_run: true,
            })
            .unwrap();
            assert!(!r.actions.iter().any(|a| a.contains("mtu 1508")));
        }

        // Invalid INTERFACE with '.' is rejected by valid_uci_iface.
        let r_bad = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifup".into(),
            interface: "wan.100".into(),
            devicename: String::new(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(!r_bad.matched_handlers.contains(&"iface/55-pppoe-mtu"));

        // Live failing `ip link set` is tolerated with warning (never Err).
        let r_fail = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifup".into(),
            interface: "wan2".into(),
            devicename: String::new(),
            sysroot: sr,
            dry_run: false,
        })
        .unwrap();
        assert!(r_fail.actions.iter().any(|a| a.starts_with("warn:")));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn implicit_txbf_uses_phy80211_name_and_rejects_symlinks() {
        use std::os::unix::fs::symlink;
        let _exec_guard = lock_exec();

        let tmp = std::env::temp_dir().join(format!("xr-hp-txbf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();

        // Multi-radio MT7996 phy0.1-ap0 and MLD ap-mld0 both resolve to phy0 via phy80211/name.
        for ifname in ["phy0.1-ap0", "ap-mld0"] {
            let p = tmp.join("sys/class/net").join(ifname).join("phy80211");
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("name"), "phy0\n").unwrap();
        }
        // Fallback when phy80211/name is absent.
        assert_eq!(resolve_wifi_phy(tmp.to_str().unwrap(), "phy0.2-ap0"), "phy0");
        assert_eq!(resolve_wifi_phy(tmp.to_str().unwrap(), "phy1-ap0"), "phy1");
        assert_eq!(resolve_wifi_phy(tmp.to_str().unwrap(), "ap-mld9"), "phy0");

        let dbg_dir = tmp.join("sys/kernel/debug/ieee80211/phy0/mt76");
        fs::create_dir_all(&dbg_dir).unwrap();
        let node = dbg_dir.join("implicit_txbf");
        fs::write(&node, "0\n").unwrap();
        let sr = tmp.to_str().unwrap().to_string();

        // Live write via phy0.1-ap0 enables phy0's node.
        let r1 = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "phy0.1-ap0".into(),
            devicename: "phy0.1-ap0".into(),
            sysroot: sr.clone(),
            dry_run: false,
        })
        .unwrap();
        assert!(r1.actions.iter().any(|a| a == "enabled implicit_txbf on phy0"));
        assert_eq!(fs::read_to_string(&node).unwrap(), "1\n");

        // Reset via ap-mld0 using phy80211/name -> phy2.
        let p_mld = tmp.join("sys/class/net/ap-mld0/phy80211/name");
        fs::write(&p_mld, "phy2\n").unwrap();
        let dbg2 = tmp.join("sys/kernel/debug/ieee80211/phy2/mt76");
        fs::create_dir_all(&dbg2).unwrap();
        fs::write(dbg2.join("implicit_txbf"), "0\n").unwrap();
        let _ = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "ap-mld0".into(),
            devicename: "ap-mld0".into(),
            sysroot: sr.clone(),
            dry_run: false,
        })
        .unwrap();
        assert_eq!(fs::read_to_string(dbg2.join("implicit_txbf")).unwrap(), "1\n");

        // Symlink guard: must NEVER write through symlink target.
        let victim = tmp.join("victim");
        fs::write(&victim, "0\n").unwrap();
        fs::remove_file(&node).unwrap();
        symlink(&victim, &node).unwrap();
        let r_sym = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "phy0.1-ap0".into(),
            devicename: "phy0.1-ap0".into(),
            sysroot: sr,
            dry_run: false,
        })
        .unwrap();
        assert!(r_sym.actions.iter().any(|a| a.starts_with("skip symlink:")));
        assert_eq!(fs::read_to_string(&victim).unwrap(), "0\n");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn txpower_guard_recovers_zero_dbm_variants_and_skips_healthy() {
        assert_eq!(parse_txpower_state("\ttxpower 0 dBm\n"), TxPowerState::Zero);
        assert_eq!(parse_txpower_state("  txpower 0.0 dBm\n"), TxPowerState::Zero);
        assert_eq!(parse_txpower_state("\ttxpower 0.00 dBm\n"), TxPowerState::Zero);
        assert_eq!(parse_txpower_state("\ttxpower 0.000 dBm\n"), TxPowerState::Zero);
        assert_eq!(
            parse_txpower_state("\ttxpower 20.00 dBm\n"),
            TxPowerState::Positive("20.00".into())
        );
        assert_eq!(
            parse_txpower_state("\ttxpower 0.50 dBm\n"),
            TxPowerState::Positive("0.50".into())
        );
        assert_eq!(
            parse_txpower_state("\ttxpower 20.00 dBm\n\ttxpower 0.00 dBm\n"),
            TxPowerState::Positive("20.00".into())
        );
        assert_eq!(
            parse_txpower_state("\ttxpower 28.00 dBm (mBm: 2800)\n"),
            TxPowerState::Positive("28.00".into())
        );
        assert_eq!(parse_txpower_state("\ttype AP\n"), TxPowerState::Absent);
        assert_eq!(parse_txpower_state("\ttxpower abc dBm\n"), TxPowerState::Absent);
        assert_eq!(parse_txpower_state("\ttxpower 28.00 dBmx\n"), TxPowerState::Absent);
        assert_eq!(parse_txpower_state("\ttxpower .5 dBm\n"), TxPowerState::Absent);
        assert_eq!(parse_txpower_state("\ttxpower 5. dBm\n"), TxPowerState::Absent);
        assert_eq!(parse_txpower_state("\ttxpower 1.2.3 dBm\n"), TxPowerState::Absent);
        assert_eq!(parse_txpower_state("\ttxpower -3.00 dBm\n"), TxPowerState::Absent);
        assert_eq!(
            parse_txpower_state("\ttxpower bad dBm\n\ttxpower 30.00 dBm\n"),
            TxPowerState::Positive("30.00".into())
        );

        let _exec_guard = lock_exec();
        let tmp = unique_tmp_dir("xr-hp-txp");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
        let sr = tmp.to_str().unwrap().to_string();

        for sample in ["0 dBm", "0.0 dBm", "0.00 dBm"] {
            write_exe(
                &tmp.join("usr/sbin/iw"),
                &format!("#!/bin/sh\nprintf '\\ttxpower {sample}\\n'\n"),
            );
            let rep = dispatch_event(&HotplugEvent {
                subsystem: "net".into(),
                action: "add".into(),
                interface: "phy0.1-ap0".into(),
                devicename: "phy0.1-ap0".into(),
                sysroot: sr.clone(),
                dry_run: true,
            })
            .unwrap();
            assert!(rep
                .actions
                .iter()
                .any(|a| a.contains("logger -t xr1710g-wifi cold-boot txpower=0 dBm on phy0.1-ap0")));
            assert!(rep
                .actions
                .iter()
                .any(|a| a.contains("iw dev phy0.1-ap0 set txpower auto")));
        }

        // Healthy radio: zero retries, zero logger/set calls.
        write_exe(
            &tmp.join("usr/sbin/iw"),
            "#!/bin/sh\nprintf '\\ttxpower 23.00 dBm\\n'\n",
        );
        let rep_ok = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "phy0.1-ap0".into(),
            devicename: "phy0.1-ap0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(!rep_ok.actions.iter().any(|a| a.contains("set txpower auto")));

        // Live mocked logger + stateful iw for transition tests.
        let log_file = tmp.join("logger.log");
        let calls_file = tmp.join("iw.calls");
        let seq_file = tmp.join("iw.seq");
        write_exe(
            &tmp.join("usr/bin/logger"),
            &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log_file.display()),
        );
        write_exe(
            &tmp.join("usr/sbin/iw"),
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{calls}'\n\
                 if [ \"$3\" = \"info\" ]; then\n\
                   line=\"$(head -n 1 '{seq}' 2>/dev/null || true)\"\n\
                   if [ -n \"$line\" ]; then\n\
                     tail -n +2 '{seq}' > '{seq}.tmp' && mv '{seq}.tmp' '{seq}'\n\
                     printf '%s\\n' \"$line\"\n\
                   fi\n\
                 fi\n",
                calls = calls_file.display(),
                seq = seq_file.display(),
            ),
        );

        let make_live_ev = |action: &str| HotplugEvent {
            subsystem: "net".into(),
            action: action.into(),
            interface: "phy0.1-ap0".into(),
            devicename: "phy0.1-ap0".into(),
            sysroot: sr.clone(),
            dry_run: false,
        };

        // 1. Positive immediately: 1 info call, 0 set calls, 0 logs.
        fs::write(&seq_file, "\ttxpower 28.00 dBm\n").unwrap();
        let _ = fs::remove_file(&calls_file);
        let _ = fs::remove_file(&log_file);
        let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
        handle_txpower_guard_with(&make_live_ev("add"), "phy0.1-ap0", 3, Duration::ZERO, &mut rep);
        assert_eq!(fs::read_to_string(&calls_file).unwrap().lines().count(), 1);
        assert!(!log_file.exists());

        // 2. Absent -> Zero -> Positive (post-START_AP recovery, 2 total sleeps <= retries=2).
        fs::write(&seq_file, "\ttype AP\n\ttxpower 0.00 dBm\n\ttxpower 30.00 dBm\n").unwrap();
        let _ = fs::remove_file(&calls_file);
        let _ = fs::remove_file(&log_file);
        let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
        handle_txpower_guard_with(&make_live_ev("add"), "phy0.1-ap0", 2, Duration::ZERO, &mut rep);
        let calls = fs::read_to_string(&calls_file).unwrap();
        assert_eq!(calls.lines().filter(|l| l.ends_with("info")).count(), 3);
        assert_eq!(calls.lines().filter(|l| l.ends_with("set txpower auto")).count(), 1);
        let logs = fs::read_to_string(&log_file).unwrap();
        assert!(logs.contains("cold-boot txpower=0 dBm on phy0.1-ap0"));
        assert!(logs.contains("txpower recovered on phy0.1-ap0 (30.00 dBm)"));

        // 2b. Absent -> Absent -> Zero with retries=2: total sleep budget stops after 3 probes / 1 set.
        fs::write(&seq_file, "\ttype AP\n\ttype AP\n\ttxpower 0.00 dBm\n\ttxpower 30.00 dBm\n").unwrap();
        let _ = fs::remove_file(&calls_file);
        let _ = fs::remove_file(&log_file);
        let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
        handle_txpower_guard_with(&make_live_ev("add"), "phy0.1-ap0", 2, Duration::ZERO, &mut rep);
        let calls = fs::read_to_string(&calls_file).unwrap();
        assert_eq!(calls.lines().filter(|l| l.ends_with("info")).count(), 3);
        assert_eq!(calls.lines().filter(|l| l.ends_with("set txpower auto")).count(), 1);

        // 3. ACTION=change on Zero: single non-sleeping refresh (1 info, 1 set).
        fs::write(&seq_file, "\ttxpower 0.00 dBm\n\ttxpower 27.00 dBm\n").unwrap();
        let _ = fs::remove_file(&calls_file);
        let _ = fs::remove_file(&log_file);
        let rep_chg = dispatch_event(&make_live_ev("change")).unwrap();
        assert!(!rep_chg.matched_handlers.contains(&"net/20-xr1710g-implicit-txbf"));
        assert!(rep_chg.matched_handlers.contains(&"net/21-xr1710g-txpower-guard"));
        let calls = fs::read_to_string(&calls_file).unwrap();
        assert_eq!(calls.lines().filter(|l| l.ends_with("info")).count(), 1);
        assert_eq!(calls.lines().filter(|l| l.ends_with("set txpower auto")).count(), 1);
        let logs = fs::read_to_string(&log_file).unwrap();
        assert!(logs.contains("cold-boot txpower=0 dBm on phy0.1-ap0"));

        // 3b. ACTION=change / ACTION=move on Absent: non-blocking single probe even with max retries/delay.
        for act in ["change", "move"] {
            fs::write(&seq_file, "\ttype AP\n").unwrap();
            let _ = fs::remove_file(&calls_file);
            let _ = fs::remove_file(&log_file);
            let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
            let t0 = std::time::Instant::now();
            handle_txpower_guard_with(&make_live_ev(act), "phy0.1-ap0", 5, Duration::from_millis(2000), &mut rep);
            assert!(t0.elapsed() < Duration::from_millis(200), "ACTION={act} stalled on Absent");
            assert_eq!(fs::read_to_string(&calls_file).unwrap().lines().count(), 1);
            assert!(!log_file.exists());
        }

        // 3c. retries=0: Zero refreshes once with 0 sleeps; Absent exits after 1 probe with 0 sets.
        fs::write(&seq_file, "\ttxpower 0.00 dBm\n\ttxpower 28.00 dBm\n").unwrap();
        let _ = fs::remove_file(&calls_file);
        let _ = fs::remove_file(&log_file);
        let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
        handle_txpower_guard_with(&make_live_ev("add"), "phy0.1-ap0", 0, Duration::from_millis(2000), &mut rep);
        let calls = fs::read_to_string(&calls_file).unwrap();
        assert_eq!(calls.lines().filter(|l| l.ends_with("info")).count(), 1);
        assert_eq!(calls.lines().filter(|l| l.ends_with("set txpower auto")).count(), 1);

        fs::write(&seq_file, "\ttype AP\n").unwrap();
        let _ = fs::remove_file(&calls_file);
        let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
        let t0 = std::time::Instant::now();
        handle_txpower_guard_with(&make_live_ev("add"), "phy0.1-ap0", 0, Duration::from_millis(2000), &mut rep);
        assert!(t0.elapsed() < Duration::from_millis(200));
        assert_eq!(fs::read_to_string(&calls_file).unwrap().lines().count(), 1);

        // 4. Persistent Zero with retries=2: 2 set calls, 3 info calls, final WARNING.
        fs::write(&seq_file, "\ttxpower 0.00 dBm\n\ttxpower 0.00 dBm\n\ttxpower 0.00 dBm\n").unwrap();
        let _ = fs::remove_file(&calls_file);
        let _ = fs::remove_file(&log_file);
        let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
        handle_txpower_guard_with(&make_live_ev("add"), "phy0.1-ap0", 2, Duration::ZERO, &mut rep);
        let calls = fs::read_to_string(&calls_file).unwrap();
        assert_eq!(calls.lines().filter(|l| l.ends_with("info")).count(), 3);
        assert_eq!(calls.lines().filter(|l| l.ends_with("set txpower auto")).count(), 2);
        let logs = fs::read_to_string(&log_file).unwrap();
        assert!(logs.contains("WARNING: txpower remained 0 dBm on phy0.1-ap0 after 2 retries"));

        // 5. dry_run on Absent and Zero is completely non-blocking (< 200ms) and single-shot.
        for content in ["\ttype AP\n", "\ttxpower 0.00 dBm\n"] {
            fs::write(&seq_file, content).unwrap();
            let _ = fs::remove_file(&calls_file);
            let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
            let dry_ev = HotplugEvent { dry_run: true, ..make_live_ev("add") };
            let t0 = std::time::Instant::now();
            handle_txpower_guard_with(&dry_ev, "phy0.1-ap0", 5, Duration::from_millis(2000), &mut rep);
            assert!(t0.elapsed() < Duration::from_millis(200), "dry_run stalled");
            assert_eq!(fs::read_to_string(&calls_file).unwrap().lines().count(), 1);
        }

        // 6. Missing/failing iw binary causes 0 retries and instant fail-open (< 200ms).
        write_exe(&tmp.join("usr/sbin/iw"), "#!/bin/sh\nexit 127\n");
        let _ = fs::remove_file(&log_file);
        let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
        let t0 = std::time::Instant::now();
        handle_txpower_guard_with(&make_live_ev("add"), "phy0.1-ap0", 5, Duration::from_millis(2000), &mut rep);
        assert!(t0.elapsed() < Duration::from_millis(200), "failing iw retried");
        assert!(rep.actions.is_empty());

        // 7. Traversal IFNAME is rejected immediately.
        let _ = fs::remove_file(&calls_file);
        let mut rep = HotplugReport { matched_handlers: Vec::new(), actions: Vec::new() };
        handle_txpower_guard_with(&make_live_ev("add"), "../phy0-ap0", 5, Duration::from_millis(2000), &mut rep);
        assert!(rep.actions.is_empty());
        assert!(enable_implicit_txbf(&sr, "../phy0", false, &mut rep.actions).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn nohwcrypt_warning_and_phy_fallback_symlink_guards() {
        use std::os::unix::fs::symlink;
        let _exec_guard = lock_exec();
        let tmp = unique_tmp_dir("xr-hp-nohc");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
        let sr = tmp.to_str().unwrap().to_string();

        let mt76_dir = tmp.join("sys/module/mt76/parameters");
        let mt7996_dir = tmp.join("sys/module/mt7996e/parameters");
        fs::create_dir_all(&mt76_dir).unwrap();
        fs::create_dir_all(&mt7996_dir).unwrap();

        let want_msg = "WARNING: nohwcrypt=1 detected on HL-01 no-CE SoC";

        // nohwcrypt=0: no warning.
        fs::write(mt76_dir.join("nohwcrypt"), "0\n").unwrap();
        fs::write(mt7996_dir.join("nohwcrypt"), "N\n").unwrap();
        let r0 = dispatch_event(&HotplugEvent {
            subsystem: "ieee80211".into(),
            action: "add".into(),
            interface: String::new(),
            devicename: "phy0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(!r0.actions.iter().any(|a| a.contains(want_msg)));

        // nohwcrypt=1 on mt76 triggers on both ieee80211 add and net add.
        fs::write(mt76_dir.join("nohwcrypt"), "1\n").unwrap();
        let r_ieee = dispatch_event(&HotplugEvent {
            subsystem: "ieee80211".into(),
            action: "add".into(),
            interface: String::new(),
            devicename: "phy1".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_ieee
            .actions
            .iter()
            .any(|a| a.contains(&format!("{want_msg}; WPA3-SAE GCMP-256 hardware offload degraded"))));

        let r_net = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "phy0.1-ap0".into(),
            devicename: "phy0.1-ap0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_net
            .actions
            .iter()
            .any(|a| a.contains(&format!("{want_msg} (phy0.1-ap0); WPA3-SAE GCMP-256 hardware offload degraded"))));

        // nohwcrypt=Y on mt7996e also warns.
        fs::write(mt76_dir.join("nohwcrypt"), "0\n").unwrap();
        fs::write(mt7996_dir.join("nohwcrypt"), "Y\n").unwrap();
        let r_y = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "ap-mld0".into(),
            devicename: "ap-mld0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_y.actions.iter().any(|a| a.contains(want_msg)));

        // Symlinked nohwcrypt leaf MUST be rejected (no warning).
        let victim = tmp.join("victim_hc");
        fs::write(&victim, "1\n").unwrap();
        fs::remove_file(mt7996_dir.join("nohwcrypt")).unwrap();
        symlink(&victim, mt7996_dir.join("nohwcrypt")).unwrap();
        let r_sym = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "ap-mld0".into(),
            devicename: "ap-mld0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(!r_sym.actions.iter().any(|a| a.contains(want_msg)));

        // Symlinked parameters parent directory MUST be rejected (no warning).
        let real_params = tmp.join("real_hc_params");
        fs::create_dir_all(&real_params).unwrap();
        fs::write(real_params.join("nohwcrypt"), "1\n").unwrap();
        fs::remove_dir_all(&mt7996_dir).unwrap();
        symlink(&real_params, &mt7996_dir).unwrap();
        let r_sym_dir = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "ap-mld0".into(),
            devicename: "ap-mld0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(!r_sym_dir.actions.iter().any(|a| a.contains(want_msg)));

        // Unified defaults contract check.
        assert_eq!(DEFAULT_TXPOWER_RETRIES, 2);
        assert_eq!(DEFAULT_TXPOWER_DELAY_MS, 500);
        assert_eq!(MAX_TXPOWER_WALL_CLOCK_MS, 3_000);

        // resolve_wifi_phy hardening: .radio fallback, invalid names, symlink rejection.
        assert_eq!(resolve_wifi_phy(&sr, "phy0.1-ap0"), "phy0");
        assert_eq!(resolve_wifi_phy(&sr, "phy0.2-mld0"), "phy0");
        assert_eq!(resolve_wifi_phy(&sr, "phy1.1-ap0"), "phy1");
        assert_eq!(resolve_wifi_phy(&sr, "phy0abc-ap0"), "phy0");
        assert_eq!(resolve_wifi_phy(&sr, "ap-mld0"), "phy0");

        let bad_dir = tmp.join("sys/class/net/ap-mld0/phy80211");
        fs::create_dir_all(&bad_dir).unwrap();
        let sym_src = tmp.join("sym_phy");
        fs::write(&sym_src, "phy2\n").unwrap();
        symlink(&sym_src, bad_dir.join("name")).unwrap();
        assert_eq!(resolve_wifi_phy(&sr, "ap-mld0"), "phy0");

        fs::remove_file(bad_dir.join("name")).unwrap();
        fs::write(bad_dir.join("name"), "../phy2\n").unwrap();
        assert_eq!(resolve_wifi_phy(&sr, "ap-mld0"), "phy0");
        fs::write(bad_dir.join("name"), "phy2.1\n").unwrap();
        assert_eq!(resolve_wifi_phy(&sr, "ap-mld0"), "phy0");
        fs::write(bad_dir.join("name"), "phy2\n").unwrap();
        assert_eq!(resolve_wifi_phy(&sr, "ap-mld0"), "phy2");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bridge_hw_offload_ignore_list_remove_and_debounce_coalescing() {
        use std::os::unix::fs::symlink;
        let _exec_guard = lock_exec();
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        for ignored in [
            "lo",
            "br-lan",
            "pppoe-wan",
            "ppp0",
            "ppp12",
            "wan",
            "wan2",
            "wg0",
            "tun0",
            "ifb4wan",
            "tailscale0",
            "vethabc",
            "docker0",
            "dummy0",
            "sit0",
            "gre0",
        ] {
            assert!(
                is_bridge_hw_ignored(ignored, DEFAULT_BRIDGE),
                "expected {ignored} to be ignored"
            );
        }
        for allowed in ["lan2", "lan3", "phy0-ap0", "phy0.1-ap0", "ap-mld0", "pppx"] {
            assert!(
                !is_bridge_hw_ignored(allowed, DEFAULT_BRIDGE),
                "expected {allowed} to pass ignore filter"
            );
        }

        let tmp = std::env::temp_dir().join(format!("xr-hp-brhw-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sys/class/net/lan3")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/lan4")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/eth_other")).unwrap();
        symlink(
            "../br-lan",
            tmp.join("sys/class/net/lan3/master"),
        )
        .unwrap();
        symlink(
            "../br-guest",
            tmp.join("sys/class/net/eth_other/master"),
        )
        .unwrap();
        let sr = tmp.to_str().unwrap().to_string();

        // add with master->br-lan triggers; add without master or master->br-guest does not.
        assert!(should_trigger_bridge_hw_offload(&sr, "add", "lan3", DEFAULT_BRIDGE));
        assert!(!should_trigger_bridge_hw_offload(&sr, "add", "lan4", DEFAULT_BRIDGE));
        assert!(!should_trigger_bridge_hw_offload(&sr, "add", "eth_other", DEFAULT_BRIDGE));
        // remove with missing master MUST still trigger; remove with master->br-guest does not.
        assert!(should_trigger_bridge_hw_offload(&sr, "remove", "lan4", DEFAULT_BRIDGE));
        assert!(!should_trigger_bridge_hw_offload(&sr, "remove", "eth_other", DEFAULT_BRIDGE));

        // Ignored dev never appears in matched_handlers.
        let r_ign = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: String::new(),
            devicename: "tailscale0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(!r_ign.matched_handlers.contains(&"net/50-bridge-hw-offload"));

        // ACTION=remove without sysfs master still schedules reload.
        let r_rem = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "remove".into(),
            interface: String::new(),
            devicename: "lan4".into(),
            sysroot: sr,
            dry_run: true,
        })
        .unwrap();
        assert!(r_rem.matched_handlers.contains(&"net/50-bridge-hw-offload"));
        assert!(r_rem.actions.iter().any(|a| a.contains("debounce=3s")));

        // Debounce loop coalesces multiple dirty touches into a single reload.
        let lock_path = tmp.join("locks/bridge-hw-offload.lock");
        let dirty_path = PathBuf::from(format!("{}.dirty", lock_path.display()));
        touch_dirty_file(&lock_path, &dirty_path).unwrap();
        let dirty_clone = dirty_path.clone();
        let lock_clone = lock_path.clone();
        let reloads = Arc::new(AtomicUsize::new(0));
        let reloads_w = Arc::clone(&reloads);
        let worker = std::thread::spawn(move || {
            run_bridge_hw_debounce_loop(
                &lock_clone,
                &dirty_clone,
                Duration::from_millis(80),
                || {
                    reloads_w.fetch_add(1, Ordering::SeqCst);
                },
            )
            .unwrap()
        });
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(5));
            touch_dirty_file(&lock_path, &dirty_path).unwrap();
        }
        assert_eq!(worker.join().unwrap(), 1);
        assert_eq!(reloads.load(Ordering::SeqCst), 1);
        assert!(!lock_path.exists());
        assert!(!dirty_path.exists());

        // Stale lock (dead PID) is recovered cleanly.
        fs::write(&lock_path, "99999999\n").unwrap();
        let guard = try_acquire_lock_with_ages(
            &lock_path,
            Duration::ZERO,
            Duration::from_secs(120),
        )
        .unwrap();
        assert!(guard.is_some());
        drop(guard);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn lan_eee_respects_gphy_eee_opt_in_and_tolerates_ethtool_error() {
        let _exec_guard = lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-hp-eee-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        write_exe(&tmp.join("usr/bin/uci"), "#!/bin/sh\necho 1\n");
        let sr = tmp.to_str().unwrap().to_string();

        // gphy_eee=1 keeps EEE ON for lan3 and lan4, OFF for wan and lan2.
        for (dev, want) in [("wan", "off"), ("lan2", "off"), ("lan3", "on"), ("lan4", "on")] {
            let rep = dispatch_event(&HotplugEvent {
                subsystem: "net".into(),
                action: "move".into(),
                interface: String::new(),
                devicename: dev.into(),
                sysroot: sr.clone(),
                dry_run: true,
            })
            .unwrap();
            assert!(rep
                .actions
                .iter()
                .any(|a| a.contains(&format!("ethtool --set-eee {dev} eee {want}"))));
        }

        // gphy_eee=0 turns EEE OFF for lan3/lan4.
        write_exe(&tmp.join("usr/bin/uci"), "#!/bin/sh\necho 0\n");
        let rep_off = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: String::new(),
            devicename: "lan3".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(rep_off
            .actions
            .iter()
            .any(|a| a.contains("ethtool --set-eee lan3 eee off")));

        // Failing ethtool in live mode is tolerated (`|| true` parity).
        write_exe(&tmp.join("usr/sbin/ethtool"), "#!/bin/sh\nexit 1\n");
        let rep_err = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: String::new(),
            devicename: "lan4".into(),
            sysroot: sr,
            dry_run: false,
        })
        .unwrap();
        assert!(rep_err.actions.iter().any(|a| a.starts_with("warn:")));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ieee80211_drops_noop_uci_fork() {
        let _exec_guard = lock_exec();
        let tmp = std::env::temp_dir().join(format!("xr-hp-ieee-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
        let rep = dispatch_event(&HotplugEvent {
            subsystem: "ieee80211".into(),
            action: "add".into(),
            interface: String::new(),
            devicename: "phy0".into(),
            sysroot: tmp.to_str().unwrap().to_string(),
            dry_run: true,
        })
        .unwrap();
        assert!(rep
            .matched_handlers
            .contains(&"ieee80211/20-xr1710g-wireless-defaults"));
        assert!(!rep.actions.iter().any(|a| a.contains("uci -q get wireless.radio0.type")));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bridge_fdb_ageing_alignment_matches_ppe_bounds_and_symlinks() {
        use std::os::unix::fs::symlink;
        let _exec_guard = lock_exec();

        let tmp = unique_tmp_dir("xr-hp-fdb-age");
        let _ = fs::remove_dir_all(&tmp);
        // Real Linux layout: /sys/class/net/br-lan -> ../../devices/virtual/net/br-lan
        let real_br = tmp.join("sys/devices/virtual/net/br-lan/bridge");
        fs::create_dir_all(&real_br).unwrap();
        let class_net = tmp.join("sys/class/net");
        fs::create_dir_all(&class_net).unwrap();
        symlink("../../devices/virtual/net/br-lan", class_net.join("br-lan")).unwrap();
        let age_file = real_br.join("ageing_time");
        let sr = tmp.to_str().unwrap().to_string();

        // 1. Default PPE ageing (missing parameters -> 60s -> floor 300s -> 30000 cs).
        fs::write(&age_file, "15000\n").unwrap();
        let mut actions = Vec::new();
        align_bridge_fdb_ageing(&sr, DEFAULT_BRIDGE, false, &mut actions);
        assert_eq!(fs::read_to_string(&age_file).unwrap(), "30000\n");
        assert!(actions.iter().any(|a| a.contains("15000 -> 30000")));

        // 2. PPE tcp=300s -> target=(300+60)*100=36000 cs.
        let param_dir = tmp.join("sys/module/airoha_eth/parameters");
        fs::create_dir_all(&param_dir).unwrap();
        fs::write(param_dir.join("ppe_bnd_age_tcp"), "300\n").unwrap();
        fs::write(param_dir.join("ppe_bnd_age_udp"), "60\n").unwrap();
        fs::write(&age_file, "30000\n").unwrap();
        actions.clear();
        align_bridge_fdb_ageing(&sr, DEFAULT_BRIDGE, false, &mut actions);
        assert_eq!(fs::read_to_string(&age_file).unwrap(), "36000\n");

        // 3. Upper clamp: huge PPE param -> 32767s -> target_cs clamped to 600000.
        fs::write(param_dir.join("ppe_bnd_age_tcp"), "999999\n").unwrap();
        fs::write(&age_file, "30000\n").unwrap();
        actions.clear();
        align_bridge_fdb_ageing(&sr, DEFAULT_BRIDGE, false, &mut actions);
        assert_eq!(fs::read_to_string(&age_file).unwrap(), "600000\n");

        // 4. Current value already higher (400000 > 36000) -> must NOT overwrite.
        fs::write(param_dir.join("ppe_bnd_age_tcp"), "300\n").unwrap();
        fs::write(&age_file, "400000\n").unwrap();
        actions.clear();
        align_bridge_fdb_ageing(&sr, DEFAULT_BRIDGE, false, &mut actions);
        assert_eq!(fs::read_to_string(&age_file).unwrap(), "400000\n");
        assert!(actions.is_empty());

        // 5. dry_run: records action without modifying disk.
        fs::write(&age_file, "15000\n").unwrap();
        actions.clear();
        align_bridge_fdb_ageing(&sr, DEFAULT_BRIDGE, true, &mut actions);
        assert_eq!(fs::read_to_string(&age_file).unwrap(), "15000\n");
        assert!(actions.iter().any(|a| a.contains("dry-run: align br-lan fdb ageing_time 15000 -> 36000")));

        // 6. Symlink parameters dir -> falls back to default 60s -> 30000 cs.
        let real_params = tmp.join("real_params");
        fs::create_dir_all(&real_params).unwrap();
        fs::write(real_params.join("ppe_bnd_age_tcp"), "500\n").unwrap();
        fs::remove_dir_all(&param_dir).unwrap();
        symlink(&real_params, &param_dir).unwrap();
        assert_eq!(read_ppe_age_sec(&sr, "ppe_bnd_age_tcp"), 60);

        // 7. Symlink ageing_time leaf -> refused, victim untouched.
        let victim = tmp.join("victim_age");
        fs::write(&victim, "1000\n").unwrap();
        fs::remove_file(&age_file).unwrap();
        symlink(&victim, &age_file).unwrap();
        actions.clear();
        align_bridge_fdb_ageing(&sr, DEFAULT_BRIDGE, false, &mut actions);
        assert_eq!(fs::read_to_string(&victim).unwrap(), "1000\n");
        assert!(actions.is_empty());

        // 8. Wired through dispatch_event iface/ifup/lan in dry_run.
        fs::remove_file(&age_file).unwrap();
        fs::write(&age_file, "15000\n").unwrap();
        let rep = dispatch_event(&HotplugEvent {
            subsystem: "iface".into(),
            action: "ifup".into(),
            interface: "lan".into(),
            devicename: String::new(),
            sysroot: sr,
            dry_run: true,
        })
        .unwrap();
        assert!(rep.matched_handlers.contains(&"iface/51-bridge-hw-offload"));
        assert!(rep
            .actions
            .iter()
            .any(|a| a.contains("dry-run: align br-lan fdb ageing_time 15000 -> 30000")));
        assert_eq!(fs::read_to_string(&age_file).unwrap(), "15000\n");

        let _ = fs::remove_dir_all(&tmp);
    }
}
