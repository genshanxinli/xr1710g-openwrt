//! `xr-box soe-ipsec` — pure-Rust replacement for `npu-moonshot-soe-ipsec` (901 LOC).
//!
//! Path B precheck/install/rollback/status for Airoha EN7581 SOE IPv4 ESP packet offload.
//! Executes real `ip xfrm state/policy` operations and verifies exit codes;
//! never writes router Flash (state kept in RAM `/var/run/npu-moonshot-soe-ipsec.state`).

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::common::{ipv4_to_u32, parse_u32, read_hex_key_file, sysroot_path, valid_ifname};

#[derive(Debug, Clone)]
pub struct SoeConfig {
    pub dev: String,
    pub local_ip: String,
    pub remote_ip: String,
    pub spi_out: u32,
    pub spi_in: u32,
    pub key_hex: String,
}

impl SoeConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_ifname(&self.dev) {
            return Err(format!("invalid WAN device: {}", self.dev));
        }
        let local = ipv4_to_u32(&self.local_ip)?;
        let remote = ipv4_to_u32(&self.remote_ip)?;
        if local == remote {
            return Err("local_ip and remote_ip must differ".to_string());
        }
        if self.spi_out == 0 || self.spi_in == 0 {
            return Err("SPI values must be non-zero".to_string());
        }
        let hex = self
            .key_hex
            .strip_prefix("0x")
            .ok_or("key_hex must start with 0x")?;
        // AES-GCM-128 (16B+4B salt = 40 hex) or AES-GCM-256 (32B+4B salt = 72 hex)
        if hex.len() != 40 && hex.len() != 72 {
            return Err(format!(
                "expected 20-byte (40 hex) or 36-byte (72 hex) AES-GCM key+salt, got {} hex chars",
                hex.len()
            ));
        }
        Ok(())
    }
}

fn run_ip_xfrm(args: &[String]) -> Result<(), String> {
    let status = Command::new("ip")
        .args(args)
        .status()
        .map_err(|e| format!("failed to spawn 'ip {}': {e}", args.join(" ")))?;
    if !status.success() {
        return Err(format!(
            "'ip {}' exited with status {:?}",
            args.join(" "),
            status.code()
        ));
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut dev = "wan".to_string();
    let mut local_ip = String::new();
    let mut remote_ip = String::new();
    let mut spi_out: u32 = 0;
    let mut spi_in: u32 = 0;
    let mut key_file = String::new();
    let mut state_file = "/var/run/npu-moonshot-soe-ipsec.state".to_string();
    let mut dry_run = false;

    let cmd = args.first().map(|s| s.as_str()).unwrap_or("status");
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--dev" => {
                i += 1;
                dev = args.get(i).ok_or("--dev requires ifname")?.clone();
            }
            "--local" => {
                i += 1;
                local_ip = args.get(i).ok_or("--local requires IPv4")?.clone();
            }
            "--remote" => {
                i += 1;
                remote_ip = args.get(i).ok_or("--remote requires IPv4")?.clone();
            }
            "--spi-out" => {
                i += 1;
                spi_out = parse_u32(args.get(i).ok_or("--spi-out requires u32")?)?;
            }
            "--spi-in" => {
                i += 1;
                spi_in = parse_u32(args.get(i).ok_or("--spi-in requires u32")?)?;
            }
            "--key-file" => {
                i += 1;
                key_file = args.get(i).ok_or("--key-file requires path")?.clone();
            }
            "--state-file" => {
                i += 1;
                state_file = args.get(i).ok_or("--state-file requires path")?.clone();
            }
            "--dry-run" => dry_run = true,
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box soe-ipsec <precheck|install|rollback|status> [--dev IF] [--local IP] [--remote IP] [--spi-out N] [--spi-in N] [--key-file PATH] [--dry-run]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown soe-ipsec option: {other}")),
        }
        i += 1;
    }

    match cmd {
        "precheck" | "install" => {
            let key_hex = read_hex_key_file(Path::new(&key_file))?;
            let cfg = SoeConfig {
                dev: dev.clone(),
                local_ip,
                remote_ip,
                spi_out,
                spi_in,
                key_hex,
            };
            cfg.validate()?;
            let netdev = sysroot_path(&sysroot, &format!("/sys/class/net/{}", cfg.dev));
            if !netdev.exists() {
                return Err(format!("WAN netdev {} missing", cfg.dev));
            }
            if cmd == "precheck" {
                println!(
                    "soe-ipsec precheck PASS: dev={} {} <-> {}",
                    cfg.dev, cfg.local_ip, cfg.remote_ip
                );
                return Ok(());
            }
            let spi_out_hex = format!("0x{:08x}", cfg.spi_out);
            let spi_in_hex = format!("0x{:08x}", cfg.spi_in);
            let out_state = vec![
                "xfrm".into(), "state".into(), "add".into(),
                "src".into(), cfg.local_ip.clone(), "dst".into(), cfg.remote_ip.clone(),
                "proto".into(), "esp".into(), "spi".into(), spi_out_hex.clone(),
                "mode".into(), "tunnel".into(), "aead".into(), "rfc4106(gcm(aes))".into(),
                cfg.key_hex.clone(), "128".into(),
                "offload".into(), "packet".into(), "dev".into(), cfg.dev.clone(), "dir".into(), "out".into(),
            ];
            let in_state = vec![
                "xfrm".into(), "state".into(), "add".into(),
                "src".into(), cfg.remote_ip.clone(), "dst".into(), cfg.local_ip.clone(),
                "proto".into(), "esp".into(), "spi".into(), spi_in_hex.clone(),
                "mode".into(), "tunnel".into(), "aead".into(), "rfc4106(gcm(aes))".into(),
                cfg.key_hex.clone(), "128".into(),
                "offload".into(), "packet".into(), "dev".into(), cfg.dev.clone(), "dir".into(), "in".into(),
            ];
            let out_pol = vec![
                "xfrm".into(), "policy".into(), "add".into(),
                "src".into(), format!("{}/32", cfg.local_ip), "dst".into(), format!("{}/32", cfg.remote_ip),
                "dir".into(), "out".into(), "tmpl".into(),
                "src".into(), cfg.local_ip.clone(), "dst".into(), cfg.remote_ip.clone(),
                "proto".into(), "esp".into(), "mode".into(), "tunnel".into(),
            ];
            let in_pol = vec![
                "xfrm".into(), "policy".into(), "add".into(),
                "src".into(), format!("{}/32", cfg.remote_ip), "dst".into(), format!("{}/32", cfg.local_ip),
                "dir".into(), "in".into(), "tmpl".into(),
                "src".into(), cfg.remote_ip.clone(), "dst".into(), cfg.local_ip.clone(),
                "proto".into(), "esp".into(), "mode".into(), "tunnel".into(),
            ];
            if dry_run {
                println!(
                    "dry-run: install SOE XFRM offload SAs spi_out={spi_out_hex} spi_in={spi_in_hex} dev={}",
                    cfg.dev
                );
                return Ok(());
            }
            run_ip_xfrm(&out_state)?;
            run_ip_xfrm(&in_state)?;
            run_ip_xfrm(&out_pol)?;
            run_ip_xfrm(&in_pol)?;

            let st_path = sysroot_path(&sysroot, &state_file);
            if let Some(parent) = st_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            // Never persist raw key material in state file
            let state_body = format!(
                "DEV={}\nLOCAL={}\nREMOTE={}\nSPI_OUT={spi_out_hex}\nSPI_IN={spi_in_hex}\n",
                cfg.dev, cfg.local_ip, cfg.remote_ip
            );
            fs::write(&st_path, state_body)
                .map_err(|e| format!("write state {}: {e}", st_path.display()))?;
            println!("soe-ipsec installed (XFRM SAs/policies active; keys redacted in state)");
            Ok(())
        }
        "rollback" => {
            let st_path = sysroot_path(&sysroot, &state_file);
            if dry_run {
                println!(
                    "dry-run: delete managed XFRM policies/SAs and remove {}",
                    st_path.display()
                );
                return Ok(());
            }
            if let Ok(raw) = fs::read_to_string(&st_path) {
                let mut local = "";
                let mut remote = "";
                let mut spi_out_s = "";
                let mut spi_in_s = "";
                for line in raw.lines() {
                    if let Some(v) = line.strip_prefix("LOCAL=") { local = v.trim(); }
                    if let Some(v) = line.strip_prefix("REMOTE=") { remote = v.trim(); }
                    if let Some(v) = line.strip_prefix("SPI_OUT=") { spi_out_s = v.trim(); }
                    if let Some(v) = line.strip_prefix("SPI_IN=") { spi_in_s = v.trim(); }
                }
                if !local.is_empty() && !remote.is_empty() && !spi_out_s.is_empty() && !spi_in_s.is_empty() {
                    let cmds = [
                        vec!["xfrm".into(), "policy".into(), "delete".into(), "src".into(), format!("{local}/32"), "dst".into(), format!("{remote}/32"), "dir".into(), "out".into()],
                        vec!["xfrm".into(), "policy".into(), "delete".into(), "src".into(), format!("{remote}/32"), "dst".into(), format!("{local}/32"), "dir".into(), "in".into()],
                        vec!["xfrm".into(), "state".into(), "delete".into(), "src".into(), local.into(), "dst".into(), remote.into(), "proto".into(), "esp".into(), "spi".into(), spi_out_s.into()],
                        vec!["xfrm".into(), "state".into(), "delete".into(), "src".into(), remote.into(), "dst".into(), local.into(), "proto".into(), "esp".into(), "spi".into(), spi_in_s.into()],
                    ];
                    for c in &cmds {
                        run_ip_xfrm(c)?;
                    }
                }
                fs::remove_file(&st_path).map_err(|e| format!("remove state: {e}"))?;
            }
            println!("soe-ipsec rollback complete (XFRM state/policy & state file cleaned)");
            Ok(())
        }
        "status" => {
            let st_path = sysroot_path(&sysroot, &state_file);
            match fs::read_to_string(&st_path) {
                Ok(s) => print!("{s}"),
                Err(_) => println!("soe-ipsec: no active state file"),
            }
            Ok(())
        }
        other => Err(format!("unknown soe-ipsec command: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soe_config_validation() {
        let valid = SoeConfig {
            dev: "wan".into(),
            local_ip: "192.0.2.1".into(),
            remote_ip: "198.51.100.1".into(),
            spi_out: 0x1001,
            spi_in: 0x1002,
            key_hex: format!("0x{}", "ab".repeat(20)),
        };
        assert!(valid.validate().is_ok());

        let mut bad = valid.clone();
        bad.key_hex = "0x1234".into();
        assert!(bad.validate().is_err());
    }
}
