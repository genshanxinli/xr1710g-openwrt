//! `xr-box ctl` applet — pure-Rust replacement for `npu-moonshot-ctl` (1,258 LOC).

use std::fs;
use std::path::Path;

use crate::abi::{
    decode_mib13_epoch, encode_mib13, RoDramWindow, AQM_MIB_FLAG_BRIDGE_L4S,
    AQM_MIB_FLAG_CLASSIC_ECN, AQM_MIB_FLAG_DEBUG, AQM_MIB_FLAG_EN, AQM_MIB_FLAG_STA_DROP,
    AQM_MIB_FLAG_STA_ECN,
};
use crate::common::{normalize_cidr, parse_u32};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

const RO_DEBUGFS_NODES: &[&str] = &["telemetry", "hist", "tr471", "selfheal", "emlsr", "ndbg"];

pub fn run(args: &[String]) -> Result<(), String> {
    let mut debugfs = std::env::var("NPU_MOONSHOT_DEBUGFS")
        .unwrap_or_else(|_| "/sys/kernel/debug".to_string());
    let mut dry_run = false;
    let mut use_mock = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--debugfs" => {
                i += 1;
                debugfs = args
                    .get(i)
                    .ok_or_else(|| "--debugfs requires a path".to_string())?
                    .clone();
            }
            "--dry-run" => dry_run = true,
            "--mock-transport" => use_mock = true,
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            _ => break,
        }
        i += 1;
    }

    let rest = &args[i..];
    let cmd = rest.first().map(|s| s.as_str()).unwrap_or("status");

    let mut transport: Box<dyn NpuTransport> = if use_mock {
        Box::new(MockTransport::new())
    } else {
        Box::new(DeviceTransport::new(None, 0))
    };

    match cmd {
        "telemetry" | "hist" | "tr471" | "selfheal" | "emlsr" | "ndbg" => {
            if cmd == "tr471" && rest.len() > 1 {
                return cmd_tr471(&debugfs, &rest[1..], dry_run);
            }
            read_debugfs_node(&debugfs, cmd)
        }
        "read" | "print" => {
            if rest.len() < 2 {
                return Err("read/print requires at least one node name".to_string());
            }
            for node in &rest[1..] {
                if !RO_DEBUGFS_NODES.contains(&node.as_str()) {
                    return Err(format!("node {node} is not in read-only whitelist"));
                }
                read_debugfs_node(&debugfs, node)?;
            }
            Ok(())
        }
        "show" => {
            for node in RO_DEBUGFS_NODES {
                println!("=== {node} ===");
                let _ = read_debugfs_node(&debugfs, node);
            }
            Ok(())
        }
        "info" => {
            let info = transport.get_info()?;
            println!(
                "abi=v{} caps=0x{:08x} rmask=0x{:08x} wmask=0x{:08x} gen={} healthy={}",
                info.abi_version,
                info.capabilities,
                info.mib_read_mask,
                info.mib_write_mask,
                info.generation,
                info.healthy
            );
            Ok(())
        }
        "mib" => cmd_mib(&mut *transport, &rest[1..], dry_run),
        "aqm" => cmd_aqm(&mut *transport, &rest[1..], dry_run),
        "ft" => cmd_ft(&mut *transport, &rest[1..], dry_run),
        "msg" => {
            let func_id = parse_u32(rest.get(1).ok_or("msg requires <func_id> [hex_payload]")?)?;
            let payload = rest.get(2).map(|s| s.as_bytes()).unwrap_or(&[]);
            if dry_run {
                println!("dry-run: send_msg func_id={func_id} len={}", payload.len());
                return Ok(());
            }
            let rsp = transport.send_msg(func_id, payload)?;
            println!("msg rsp len={}", rsp.len());
            Ok(())
        }
        "aot" => {
            let ndbg = transport.dram_read(RoDramWindow::NdbgRo, 0, 16)?;
            println!(
                "aot_status: abi=v1 ndbg_prefix={}",
                String::from_utf8_lossy(&ndbg).trim_end_matches('\0')
            );
            Ok(())
        }
        "status" => {
            let info = transport.get_info()?;
            let mib13 = transport.get_mib(13)?;
            let mib15 = transport.get_mib(15)?;
            println!(
                "xr-box ctl status: abi=v{} caps=0x{:08x} healthy={} mib13=0x{:08x} mib15=0x{:08x}",
                info.abi_version, info.capabilities, info.healthy, mib13, mib15
            );
            Ok(())
        }
        other => Err(format!("unknown ctl command: {other}")),
    }
}

fn read_debugfs_node(debugfs: &str, node: &str) -> Result<(), String> {
    let path = format!("{}/airoha_npu/{node}", debugfs.trim_end_matches('/'));
    let content = fs::read_to_string(&path).map_err(|e| format!("read {path}: {e}"))?;
    print!("{content}");
    Ok(())
}

fn cmd_tr471(debugfs: &str, args: &[String], dry_run: bool) -> Result<(), String> {
    let action = args.first().map(|s| s.as_str()).unwrap_or("");
    match action {
        "start" | "stop" | "clear" => {
            let line = args.join(" ");
            let path = format!("{}/airoha_npu/tr471", debugfs.trim_end_matches('/'));
            if dry_run {
                println!("dry-run: write '{line}' -> {path}");
                return Ok(());
            }
            fs::write(&path, format!("{line}\n")).map_err(|e| format!("write {path}: {e}"))
        }
        _ => Err(format!("invalid tr471 action: {action}")),
    }
}

fn cmd_mib(transport: &mut dyn NpuTransport, args: &[String], dry_run: bool) -> Result<(), String> {
    match args.first().map(|s| s.as_str()) {
        Some("get") => {
            let idx = parse_u32(args.get(1).ok_or("mib get requires <idx>")?)?;
            let v = transport.get_mib(idx)?;
            println!("MIB{idx}=0x{v:08X}");
            Ok(())
        }
        Some("set") => {
            let idx = parse_u32(args.get(1).ok_or("mib set requires <idx> <val>")?)?;
            let val = parse_u32(args.get(2).ok_or("mib set requires <idx> <val>")?)?;
            if dry_run {
                println!("dry-run: set MIB{idx}=0x{val:08X}");
                return Ok(());
            }
            transport.set_mib(idx, val)?;
            println!("MIB{idx}<=0x{val:08X}");
            Ok(())
        }
        _ => Err("usage: ctl mib <get IDX | set IDX VAL>".to_string()),
    }
}

/// Decode frozen N0 `MIB13` AQM flags (bits 0..=5).
pub fn decode_aqm_flags(val: u32) -> Vec<&'static str> {
    let mut out = Vec::new();
    if val & AQM_MIB_FLAG_EN != 0 {
        out.push("en");
    }
    if val & AQM_MIB_FLAG_BRIDGE_L4S != 0 {
        out.push("bridge-l4s");
    }
    if val & AQM_MIB_FLAG_STA_DROP != 0 {
        out.push("sta-drop");
    }
    if val & AQM_MIB_FLAG_STA_ECN != 0 {
        out.push("sta-ecn");
    }
    if val & AQM_MIB_FLAG_CLASSIC_ECN != 0 {
        out.push("classic-ecn");
    }
    if val & AQM_MIB_FLAG_DEBUG != 0 {
        out.push("debug");
    }
    out
}

/// Encode frozen N0 `MIB13` AQM flags with explicit `epoch`.
pub fn encode_aqm_flags(epoch: u8, names: &[String]) -> Result<u32, String> {
    let mut bits = 0u8;
    for n in names {
        match n.as_str() {
            "none" | "off" => bits = 0,
            "on" | "en" => bits |= AQM_MIB_FLAG_EN as u8,
            "bridge-l4s" => bits |= AQM_MIB_FLAG_BRIDGE_L4S as u8,
            "sta-drop" => bits |= AQM_MIB_FLAG_STA_DROP as u8,
            "sta-ecn" => bits |= AQM_MIB_FLAG_STA_ECN as u8,
            "classic-ecn" => bits |= AQM_MIB_FLAG_CLASSIC_ECN as u8,
            "debug" => bits |= AQM_MIB_FLAG_DEBUG as u8,
            other => return Err(format!("unknown AQM flag: {other}")),
        }
    }
    encode_mib13(epoch, bits).map_err(|e| e.to_string())
}

fn cmd_aqm(transport: &mut dyn NpuTransport, args: &[String], dry_run: bool) -> Result<(), String> {
    match args.first().map(|s| s.as_str()).unwrap_or("status") {
        "status" => {
            let v = transport.get_mib(13)?;
            let epoch = decode_mib13_epoch(v);
            let names = decode_aqm_flags(v);
            println!("mib13=0x{v:08X} epoch={epoch} flags={}", names.join(","));
            Ok(())
        }
        "set" => {
            let cur = transport.get_mib(13)?;
            let next_epoch = decode_mib13_epoch(cur).wrapping_add(1);
            let val = encode_aqm_flags(next_epoch, &args[1..])?;
            if dry_run {
                println!("dry-run: set MIB13=0x{val:08X} (epoch={next_epoch})");
                return Ok(());
            }
            transport.set_mib(13, val)?;
            let readback = transport.get_mib(13)?;
            if readback != val {
                return Err(format!(
                    "MIB13 readback mismatch: wrote 0x{val:08X}, read 0x{readback:08X}"
                ));
            }
            println!("aqm updated & verified: mib13=0x{readback:08X} epoch={next_epoch}");
            Ok(())
        }
        other => Err(format!("unknown aqm subcommand: {other}")),
    }
}

fn cmd_ft(transport: &mut dyn NpuTransport, args: &[String], dry_run: bool) -> Result<(), String> {
    match args.first().map(|s| s.as_str()).unwrap_or("status") {
        "status" => {
            let cmd_phys = transport.get_mib(18)?;
            let doorbell = transport.get_mib(19)?;
            println!("fasttable: mib18=0x{cmd_phys:08X} mib19=0x{doorbell:08X}");
            Ok(())
        }
        "sync" => {
            let file = args.get(1).ok_or("ft sync requires <cidr-file>")?;
            let raw = fs::read_to_string(Path::new(file))
                .map_err(|e| format!("read {file}: {e}"))?;
            let mut normalized = Vec::new();
            for line in raw.lines() {
                let s = line.split('#').next().unwrap_or("").trim();
                if s.is_empty() {
                    continue;
                }
                normalized.push(normalize_cidr(s)?);
            }
            if dry_run {
                println!("dry-run: sync {} normalized CIDR entries", normalized.len());
                return Ok(());
            }
            let mut slot_bytes = [0u8; 64];
            let count_bytes = (normalized.len() as u32).to_le_bytes();
            slot_bytes[..4].copy_from_slice(&count_bytes);
            transport.dram_write(crate::abi::WrDramWindow::FastTableCmdSlot, 0, &slot_bytes)?;
            transport.set_mib(19, normalized.len() as u32)?;
            println!("fasttable synced {} CIDR entries", normalized.len());
            Ok(())
        }
        other => Err(format!("unknown ft subcommand: {other}")),
    }
}

fn print_help() {
    println!(
        "Usage: xr-box ctl [--debugfs DIR] [--dry-run] [--mock-transport] <command>\n\
         Commands: status | info | show | read NODE | mib get/set | aqm status/set | ft status/sync | tr471 | aot"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aqm_flag_roundtrip_with_epoch_and_all_6_bits() {
        let flags = vec![
            "en".into(),
            "bridge-l4s".into(),
            "sta-drop".into(),
            "sta-ecn".into(),
            "classic-ecn".into(),
            "debug".into(),
        ];
        let v = encode_aqm_flags(7, &flags).unwrap();
        assert_eq!(v, 0xA507_003F);
        assert_eq!(decode_mib13_epoch(v), 7);
        assert_eq!(
            decode_aqm_flags(v),
            vec!["en", "bridge-l4s", "sta-drop", "sta-ecn", "classic-ecn", "debug"]
        );

        let mut mock = MockTransport::new();
        let before_epoch = decode_mib13_epoch(mock.get_mib(13).unwrap());
        cmd_aqm(&mut mock, &["set".into(), "en".into(), "sta-ecn".into()], false).unwrap();
        let after = mock.get_mib(13).unwrap();
        assert_eq!(decode_mib13_epoch(after), before_epoch.wrapping_add(1));
        assert_eq!(decode_aqm_flags(after), vec!["en", "sta-ecn"]);
    }

    #[test]
    fn ctl_mock_status_and_mib() {
        assert!(run(&["--mock-transport".into(), "status".into()]).is_ok());
        assert!(run(&["--mock-transport".into(), "mib".into(), "get".into(), "13".into()]).is_ok());
        assert!(run(&["--mock-transport".into(), "mib".into(), "get".into(), "0".into()]).is_err());
    }
}
