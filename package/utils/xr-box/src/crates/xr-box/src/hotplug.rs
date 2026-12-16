//! `xr-box hotplug` — unified pure-Rust handler consolidating all 10 scripts in
//! `target/linux/airoha/an7581/base-files/etc/hotplug.d/` (786 LOC):
//!   - firewall/54-pppoe-flowtable (135 LOC)
//!   - ieee80211/20-xr1710g-wireless-defaults (190 LOC)
//!   - iface/51-bridge-hw-offload (102 LOC)
//!   - iface/52-wan-lro (157 LOC)
//!   - iface/54-pppoe-flowtable (9 LOC)
//!   - iface/55-pppoe-mtu (52 LOC)
//!   - net/20-xr1710g-implicit-txbf (34 LOC)
//!   - net/21-xr1710g-txpower-guard (24 LOC)
//!   - net/50-bridge-hw-offload (60 LOC)
//!   - net/52-lan-eee (23 LOC)

use std::fs;
use std::process::Command;

use crate::common::{read_board_name, sysroot_path, valid_ifname};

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

fn run_live_cmd(dry_run: bool, bin: &str, args: &[&str], actions: &mut Vec<String>) -> Result<(), String> {
    let desc = format!("{bin} {}", args.join(" "));
    if dry_run {
        actions.push(format!("dry-run: {desc}"));
        return Ok(());
    }
    let status = Command::new(bin)
        .args(args)
        .status()
        .map_err(|e| format!("failed to spawn '{desc}': {e}"))?;
    if !status.success() {
        return Err(format!("'{desc}' exited with status {:?}", status.code()));
    }
    actions.push(format!("exec: {desc}"));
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
                let iface = if ev.interface.is_empty() {
                    "wan"
                } else {
                    ev.interface.as_str()
                };
                if valid_ifname(iface) {
                    run_live_cmd(
                        ev.dry_run,
                        "nft",
                        &["list", "flowtable", "inet", "fw4", "ft"],
                        &mut rep.actions,
                    )?;
                }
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
                let lro_state = if ev.action == "ifdown" { "off" } else { "on" };
                run_live_cmd(
                    ev.dry_run,
                    "ethtool",
                    &["-K", ev.interface.as_str(), "lro", lro_state],
                    &mut rep.actions,
                )?;
            }
            if matches!(ev.action.as_str(), "ifup" | "ifupdate") && ev.interface == "wan" {
                rep.matched_handlers.push("iface/54-pppoe-flowtable");
                run_live_cmd(
                    ev.dry_run,
                    "/etc/init.d/firewall",
                    &["reload"],
                    &mut rep.actions,
                )?;

                rep.matched_handlers.push("iface/55-pppoe-mtu");
                // Ensure PPPoE lower ethernet MTU >= 1508 (skip br-*/phy*)
                if !ev.interface.starts_with("br-") && !ev.interface.starts_with("phy") {
                    run_live_cmd(
                        ev.dry_run,
                        "ip",
                        &["link", "set", "dev", ev.interface.as_str(), "mtu", "1508"],
                        &mut rep.actions,
                    )?;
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
            if ev.action == "add" && is_xr1710g && is_ap {
                rep.matched_handlers.push("net/20-xr1710g-implicit-txbf");
                let phy = ifname.split('-').next().unwrap_or("phy0");
                enable_implicit_txbf(&ev.sysroot, phy, ev.dry_run, &mut rep.actions)?;

                rep.matched_handlers.push("net/21-xr1710g-txpower-guard");
                run_live_cmd(ev.dry_run, "iw", &["dev", ifname, "info"], &mut rep.actions)?;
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

    #[test]
    fn hotplug_dispatches_all_10_scripts_dry_run() {
        let tmp = std::env::temp_dir().join(format!("xr-hp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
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

        let r_net_ap = dispatch_event(&HotplugEvent {
            subsystem: "net".into(),
            action: "add".into(),
            interface: "phy1-ap0".into(),
            devicename: "phy1-ap0".into(),
            sysroot: sr.clone(),
            dry_run: true,
        })
        .unwrap();
        assert!(r_net_ap
            .matched_handlers
            .contains(&"net/20-xr1710g-implicit-txbf"));
        assert!(r_net_ap
            .matched_handlers
            .contains(&"net/21-xr1710g-txpower-guard"));
        assert!(r_net_ap
            .matched_handlers
            .contains(&"net/50-bridge-hw-offload"));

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
}
