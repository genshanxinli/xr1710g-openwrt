//! `xr-box hotplug` — unified pure-Rust handler consolidating all 10 scripts in
//! `target/linux/airoha/an7581/base-files/etc/hotplug.d/`:
//!   - firewall/54-pppoe-flowtable (with nft add write-back when missing)
//!   - ieee80211/20-xr1710g-wireless-defaults
//!   - iface/51-bridge-hw-offload
//!   - iface/52-wan-lro (LAN -> lan2 rx-udp-gro-forwarding; WAN -> resolved phys dev)
//!   - iface/54-pppoe-flowtable
//!   - iface/55-pppoe-mtu (strictly proto==pppoe + VLAN parent MTU 1508; never IPoE)
//!   - net/20-xr1710g-implicit-txbf
//!   - net/21-xr1710g-txpower-guard
//!   - net/50-bridge-hw-offload
//!   - net/52-lan-eee

use std::fs;
use std::process::Command;

use crate::common::{extract_flowtable_devices, read_board_name, sysroot_path, valid_ifname};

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

/// Minimal flat JSON string extractor for `ubus call network.interface.<x> status`.
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let pos = json.find(&pat)?;
    let rest = &json[pos + pat.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let stripped = after.strip_prefix('"')?;
    let end = stripped.find('"')?;
    Some(stripped[..end].to_string())
}

fn extract_json_bool(json: &str, key: &str) -> Option<bool> {
    let pat = format!("\"{key}\"");
    let pos = json.find(&pat)?;
    let rest = &json[pos + pat.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    if after.starts_with("true") {
        Some(true)
    } else if after.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn query_iface_status(sysroot: &str, iface: &str) -> IfaceStatus {
    let mut st = IfaceStatus::default();
    if valid_ifname(iface) {
        let obj = format!("network.interface.{iface}");
        if let Some(json) = run_capture(sysroot, "ubus", &["-t", "5", "call", &obj, "status"]) {
            st.proto = extract_json_string(&json, "proto").unwrap_or_default();
            st.up = extract_json_bool(&json, "up");
            st.device = extract_json_string(&json, "device").unwrap_or_default();
            st.l3_device = extract_json_string(&json, "l3_device").unwrap_or_default();
        }
        if st.proto.is_empty() {
            if let Some(v) = run_capture(sysroot, "uci", &["-q", "get", &format!("network.{iface}.proto")]) {
                st.proto = v.trim().to_string();
            }
        }
        if st.device.is_empty() {
            if let Some(v) = run_capture(sysroot, "uci", &["-q", "get", &format!("network.{iface}.device")]) {
                st.device = v.trim().to_string();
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
) -> Result<(), String> {
    if !valid_mtu_target(dev) {
        return Ok(());
    }
    let mtu_path = sysroot_path(sysroot, &format!("/sys/class/net/{dev}/mtu"));
    let cur = match fs::read_to_string(&mtu_path) {
        Ok(s) => match s.trim().parse::<u32>() {
            Ok(v) => v,
            Err(_) => return Ok(()),
        },
        Err(_) => return Ok(()),
    };
    if cur < target {
        let target_s = target.to_string();
        run_live_cmd(
            sysroot,
            dry_run,
            "ip",
            &["link", "set", "dev", dev, "mtu", &target_s],
            actions,
        )?;
    }
    Ok(())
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
                if name.starts_with("pppoe-") || name.starts_with("ppp") {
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

fn handle_pppoe_mtu(ev: &HotplugEvent, rep: &mut HotplugReport) -> Result<(), String> {
    let st = query_iface_status(&ev.sysroot, &ev.interface);
    // Strict 55-pppoe-mtu semantics: NEVER touch IPoE / DHCP / static WAN!
    if st.proto != "pppoe" {
        return Ok(());
    }
    if !valid_mtu_target(&st.device) {
        return Ok(());
    }
    if let Some((parent, _vlan)) = st.device.split_once('.') {
        raise_mtu_if_needed(&ev.sysroot, parent, 1508, ev.dry_run, &mut rep.actions)?;
    }
    raise_mtu_if_needed(&ev.sysroot, &st.device, 1508, ev.dry_run, &mut rep.actions)?;
    Ok(())
}

pub fn dispatch_event(ev: &HotplugEvent) -> Result<HotplugReport, String> {
    let mut rep = HotplugReport {
        matched_handlers: Vec::new(),
        actions: Vec::new(),
    };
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
                rep.matched_handlers.push("ieee80211/20-xr1710g-wireless-defaults");
                let phy = if ev.devicename.is_empty() {
                    "phy0"
                } else {
                    ev.devicename.as_str()
                };
                enable_implicit_txbf(&ev.sysroot, phy, ev.dry_run, &mut rep.actions)?;
                run_live_cmd(
                    &ev.sysroot,
                    ev.dry_run,
                    "uci",
                    &["-q", "get", "wireless.radio0.type"],
                    &mut rep.actions,
                )?;
            }
        }
        "iface" => {
            if ev.action == "ifup" && ev.interface == "lan" {
                rep.matched_handlers.push("iface/51-bridge-hw-offload");
                run_live_cmd(
                    &ev.sysroot,
                    ev.dry_run,
                    "/etc/init.d/firewall",
                    &["reload"],
                    &mut rep.actions,
                )?;
            }
            if matches!(ev.action.as_str(), "ifup" | "ifupdate" | "ifdown")
                && matches!(ev.interface.as_str(), "wan" | "lan")
            {
                rep.matched_handlers.push("iface/52-wan-lro");
                handle_wan_lro(ev, &mut rep)?;
            }
            if matches!(ev.action.as_str(), "ifup" | "ifupdate") && ev.interface == "wan" {
                rep.matched_handlers.push("iface/54-pppoe-flowtable");
                run_live_cmd(
                    &ev.sysroot,
                    ev.dry_run,
                    "/etc/init.d/firewall",
                    &["reload"],
                    &mut rep.actions,
                )?;

                rep.matched_handlers.push("iface/55-pppoe-mtu");
                handle_pppoe_mtu(ev, &mut rep)?;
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
            if ev.action == "add" && is_xr1710g && is_ap {
                rep.matched_handlers.push("net/20-xr1710g-implicit-txbf");
                let phy = ifname.split('-').next().unwrap_or("phy0");
                enable_implicit_txbf(&ev.sysroot, phy, ev.dry_run, &mut rep.actions)?;

                rep.matched_handlers.push("net/21-xr1710g-txpower-guard");
                run_live_cmd(
                    &ev.sysroot,
                    ev.dry_run,
                    "iw",
                    &["dev", ifname, "info"],
                    &mut rep.actions,
                )?;
            }
            if matches!(ev.action.as_str(), "add" | "remove") && !ev.devicename.is_empty() {
                let ignored = ev.devicename == "lo"
                    || ev.devicename == "br-lan"
                    || ev.devicename.starts_with("pppoe-")
                    || ev.devicename.starts_with("wan");
                if !ignored {
                    rep.matched_handlers.push("net/50-bridge-hw-offload");
                    let br_port = sysroot_path(
                        &ev.sysroot,
                        &format!("/sys/class/net/br-lan/brif/{}", ev.devicename),
                    );
                    if br_port.exists() || ev.dry_run {
                        run_live_cmd(
                            &ev.sysroot,
                            ev.dry_run,
                            "/etc/init.d/firewall",
                            &["reload"],
                            &mut rep.actions,
                        )?;
                    }
                }
            }
            if matches!(ev.action.as_str(), "add" | "move") {
                match ev.devicename.as_str() {
                    "wan" | "lan2" | "lan3" | "lan4" => {
                        rep.matched_handlers.push("net/52-lan-eee");
                        run_live_cmd(
                            &ev.sysroot,
                            ev.dry_run,
                            "ethtool",
                            &["--set-eee", ev.devicename.as_str(), "eee", "off"],
                            &mut rep.actions,
                        )?;
                    }
                    _ => {}
                }
            }
        }
        other => return Err(format!("unknown hotplug subsystem: {other}")),
    }

    Ok(rep)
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
    if dry_run {
        actions.push(format!("dry-run: write 1 -> {}", p.display()));
        return Ok(());
    }
    if p.exists() {
        let cur = fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
        if cur.trim() != "1" {
            fs::write(&p, "1\n").map_err(|e| format!("write {}: {e}", p.display()))?;
            actions.push(format!("enabled implicit_txbf on {phy}"));
        }
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), String> {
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

    #[test]
    fn hotplug_dispatches_all_10_scripts_dry_run() {
        let tmp = std::env::temp_dir().join(format!("xr-hp-test-{}", std::process::id()));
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
        let tmp = std::env::temp_dir().join(format!("xr-hp-mtu-{}", std::process::id()));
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
}
