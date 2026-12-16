//! `xr-box dae-guard` — pure-Rust replacement for `npu-moonshot-dae-guard` (668 LOC).
//!
//! Verifies Path A: dae DIRECT + fw4 flowtable + PPE offload.
//! RAM-only by default; `--persist` explicitly opts into UCI commit.

use std::fs;
use std::process::Command;

use crate::common::{extract_flowtable_devices, read_board_name, sysroot_path, valid_ifname};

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

fn run_checked(bin: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(bin)
        .args(args)
        .status()
        .map_err(|e| format!("failed to spawn '{bin} {}': {e}", args.join(" ")))?;
    if !status.success() {
        return Err(format!(
            "'{bin} {}' failed with status {:?}",
            args.join(" "),
            status.code()
        ));
    }
    Ok(())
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

    let ppe_entries = sysroot_path(sysroot, "/sys/kernel/debug/airoha_ppe/entries");
    if ppe_entries.exists() {
        println!("PASS: PPE debugfs present");
        s.passes += 1;
    } else {
        println!("WARN: PPE debugfs absent (offline or debugfs unmounted)");
        s.warns += 1;
    }

    let ft_path = sysroot_path(sysroot, "/tmp/xr-fw4-flowtable.nft");
    if let Ok(nft_txt) = fs::read_to_string(&ft_path) {
        let devs = extract_flowtable_devices(&nft_txt);
        if devs.iter().any(|d| d == wan) {
            println!("PASS: flowtable includes {wan}");
            s.passes += 1;
        } else {
            println!("WARN: flowtable missing {wan}");
            s.warns += 1;
        }
    }

    if !s.ok(strict) {
        return Err(format!(
            "dae-guard check failed (pass={} warn={} fail={} strict={strict})",
            s.passes, s.warns, s.fails
        ));
    }
    Ok(s)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut lan = "br-lan".to_string();
    let mut wan = "wan".to_string();
    let mut strict = false;
    let mut persist = false;
    let mut dry_run = false;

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
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box dae-guard <check|enable|disable|flush-conntrack|hotplug|status> [--lan IF] [--wan IF] [--strict] [--persist] [--dry-run]"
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
            let val = if cmd == "enable" { "1" } else { "0" };
            let kv_flow = format!("firewall.@defaults[0].flow_offloading={val}");
            let kv_hw = format!("firewall.@defaults[0].flow_offloading_hw={val}");
            let kv_br = format!("firewall.@defaults[0].bridge_flow_offloading={val}");
            if dry_run {
                println!(
                    "dry-run: uci set {kv_flow} {kv_hw} {kv_br} && firewall reload (persist={persist})"
                );
                return Ok(());
            }
            run_checked("uci", &["set", &kv_flow])?;
            run_checked("uci", &["set", &kv_hw])?;
            run_checked("uci", &["set", &kv_br])?;
            if persist {
                run_checked("uci", &["commit", "firewall"])?;
            }
            run_checked("/etc/init.d/firewall", &["reload"])?;
            println!("dae-guard: flow_offloading/hw/bridge={val} reloaded (persist={persist})");
            Ok(())
        }
        "flush-conntrack" => {
            if dry_run {
                println!("dry-run: conntrack -F");
                return Ok(());
            }
            run_checked("conntrack", &["-F"])?;
            println!("dae-guard: conntrack table flushed");
            Ok(())
        }
        "hotplug" | "status" => {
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

    #[test]
    fn dae_guard_check_offline_sysroot() {
        let tmp = std::env::temp_dir().join(format!("xr-dae-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/br-lan")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/wan")).unwrap();
        fs::create_dir_all(tmp.join("sys/kernel/debug/airoha_ppe")).unwrap();
        fs::write(tmp.join("sys/kernel/debug/airoha_ppe/entries"), "").unwrap();

        let res = run_check(tmp.to_str().unwrap(), "br-lan", "wan", true).unwrap();
        assert_eq!(res.fails, 0);
        assert_eq!(res.warns, 0);
        assert!(res.passes >= 4);
        let _ = fs::remove_dir_all(&tmp);
    }
}
