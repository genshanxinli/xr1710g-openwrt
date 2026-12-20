//! `xr-box soe-ipsec` — pure-Rust replacement for `npu-moonshot-soe-ipsec` (901 LOC).
//!
//! Path B precheck/install/rollback/status for Airoha EN7581 SOE IPv4 ESP packet offload.
//! Executes real `ip xfrm state/policy` operations and verifies exit codes;
//! never writes router Flash (state kept in RAM `/var/run/npu-moonshot/soe-ipsec.state`).

use std::fs;
use std::path::{Path, PathBuf};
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
        // AES-GCM-128/192/256 key + 4B salt: 20/28/36 bytes = 40/56/72 hex chars
        if hex.len() != 40 && hex.len() != 56 && hex.len() != 72 {
            return Err(format!(
                "expected 20-byte (40 hex), 28-byte (56 hex) or 36-byte (72 hex) AES-GCM key+salt, got {} hex chars",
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

/// ICV length (bits) passed to `ip xfrm state add` for rfc4106(gcm(aes)).
/// Fixed at 128 bits independently of the AES key length (128/192/256).
pub const PPE_IPSEC_ICV_BITS: &str = "128";

fn ppe_ipsec_icv_bits() -> String {
    PPE_IPSEC_ICV_BITS.to_string()
}

const DEFAULT_STATE_FILE: &str = "/var/run/npu-moonshot/soe-ipsec.state";
const LEGACY_STATE_FILE: &str = "/var/run/npu-moonshot-soe-ipsec.state";

fn resolve_status_state_path(
    sysroot: &str,
    state_file: &str,
    custom_state_file: bool,
) -> PathBuf {
    let st_path = sysroot_path(sysroot, state_file);
    if st_path.exists() || custom_state_file {
        return st_path;
    }
    let legacy = sysroot_path(sysroot, LEGACY_STATE_FILE);
    if legacy.exists() {
        legacy
    } else {
        st_path
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut dev = "wan".to_string();
    let mut local_ip = String::new();
    let mut remote_ip = String::new();
    let mut spi_out: u32 = 0;
    let mut spi_in: u32 = 0;
    let mut key_file = String::new();
    let mut state_file = DEFAULT_STATE_FILE.to_string();
    let mut custom_state_file = false;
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
                custom_state_file = true;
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
            // `ip xfrm state add ... aead rfc4106(gcm(aes)) <key> <icv-len>`
            // takes the ICV length in bits (64, 96 or 128), NOT the key size;
            // the AEAD key length is derived from the key argument itself
            // (20/28/36 bytes -> AES-128/192/256).  The kernel's rfc4106
            // handler and airoha_soe.c both reject any ICV length other than
            // 64/96/128, so always use 128-bit ICV.
            let icv_bits = ppe_ipsec_icv_bits();
            let out_state = vec![
                "xfrm".into(), "state".into(), "add".into(),
                "src".into(), cfg.local_ip.clone(), "dst".into(), cfg.remote_ip.clone(),
                "proto".into(), "esp".into(), "spi".into(), spi_out_hex.clone(),
                "mode".into(), "tunnel".into(), "aead".into(), "rfc4106(gcm(aes))".into(),
                cfg.key_hex.clone(), icv_bits.to_string(),
                "offload".into(), "packet".into(), "dev".into(), cfg.dev.clone(), "dir".into(), "out".into(),
            ];
            let in_state = vec![
                "xfrm".into(), "state".into(), "add".into(),
                "src".into(), cfg.remote_ip.clone(), "dst".into(), cfg.local_ip.clone(),
                "proto".into(), "esp".into(), "spi".into(), spi_in_hex.clone(),
                "mode".into(), "tunnel".into(), "aead".into(), "rfc4106(gcm(aes))".into(),
                cfg.key_hex.clone(), icv_bits.to_string(),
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
            let rollback_cmds = [
                vec!["xfrm".into(), "policy".into(), "delete".into(), "src".into(), format!("{}/32", cfg.remote_ip), "dst".into(), format!("{}/32", cfg.local_ip), "dir".into(), "in".into()],
                vec!["xfrm".into(), "policy".into(), "delete".into(), "src".into(), format!("{}/32", cfg.local_ip), "dst".into(), format!("{}/32", cfg.remote_ip), "dir".into(), "out".into()],
                vec!["xfrm".into(), "state".into(), "delete".into(), "src".into(), cfg.remote_ip.clone(), "dst".into(), cfg.local_ip.clone(), "proto".into(), "esp".into(), "spi".into(), spi_in_hex.clone()],
                vec!["xfrm".into(), "state".into(), "delete".into(), "src".into(), cfg.local_ip.clone(), "dst".into(), cfg.remote_ip.clone(), "proto".into(), "esp".into(), "spi".into(), spi_out_hex.clone()],
            ];
            let install_steps: [(Vec<String>, &str); 4] = [
                (out_state, "outbound SA"),
                (in_state, "inbound SA"),
                (out_pol, "outbound policy"),
                (in_pol, "inbound policy"),
            ];
            for (step, name) in &install_steps {
                if let Err(e) = run_ip_xfrm(step) {
                    for c in &rollback_cmds {
                        let _ = Command::new("ip").args(c).status();
                    }
                    return Err(format!("failed to install {name}: {e} (rolled back)"));
                }
            }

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
            let st_path = if st_path.exists() {
                st_path
            } else {
                let legacy = sysroot_path(&sysroot, "/var/run/npu-moonshot-soe-ipsec.state");
                if legacy.exists() { legacy } else { st_path }
            };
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
                    let mut failed = false;
                    for c in &cmds {
                        if let Err(e) = run_ip_xfrm(c) {
                            let msg = e.to_ascii_lowercase();
                            if !(msg.contains("no such") || msg.contains("not found") || msg.contains("cannot find")) {
                                eprintln!("soe-ipsec rollback warning: {e}");
                                failed = true;
                            }
                        }
                    }
                    if failed {
                        return Err("rollback incomplete; keeping state file for retry".to_string());
                    }
                }
                fs::remove_file(&st_path).map_err(|e| format!("remove state: {e}"))?;
            }
            println!("soe-ipsec rollback complete (XFRM state/policy & state file cleaned)");
            Ok(())
        }
        "status" => {
            let path = resolve_status_state_path(&sysroot, &state_file, custom_state_file);
            match fs::read_to_string(&path) {
                Ok(s) => {
                    println!("state_file={}", path.display());
                    println!("state_present=1");
                    print!("{s}");
                }
                Err(_) => {
                    println!("state_file={}", path.display());
                    println!("state_present=0");
                }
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

        let mut k192 = valid.clone();
        k192.key_hex = format!("0x{}", "ab".repeat(28));
        assert!(k192.validate().is_ok());

        let mut bad = valid.clone();
        bad.key_hex = "0x1234".into();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn soe_ipsec_icv_is_fixed_128_bits_for_all_aes_keys() {
        // 128/192/256-bit AES-GCM keys (20/28/36 bytes + IOC) must all get
        // a 128-bit ICV: the kernel rejects 192/256 as ICV lengths.
        assert_eq!(ppe_ipsec_icv_bits(), "128");
        for bytes in [20usize, 28, 36] {
            let cfg = SoeConfig {
                dev: "wan".into(),
                local_ip: "192.0.2.1".into(),
                remote_ip: "198.51.100.1".into(),
                spi_out: 0x1001,
                spi_in: 0x1002,
                key_hex: format!("0x{}", "ab".repeat(bytes)),
            };
            assert!(cfg.validate().is_ok(), "{bytes}-byte key must validate");
            assert_eq!(ppe_ipsec_icv_bits(), "128");
        }
    }

    fn make_temp_sysroot(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xr_box_soe_ipsec_{label}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("var/run/npu-moonshot")).expect("create temp sysroot");
        dir
    }

    #[test]
    fn status_state_path_resolution_all_four_cases() {
        let root = make_temp_sysroot("status_paths");
        let root_s = root.to_str().expect("utf8 temp path");
        let primary = sysroot_path(root_s, DEFAULT_STATE_FILE);
        let legacy = sysroot_path(root_s, LEGACY_STATE_FILE);
        let custom_rel = "/var/run/custom-soe.state";
        let custom = sysroot_path(root_s, custom_rel);

        // 1. Neither primary nor legacy exists (default): reports primary, not legacy.
        assert_eq!(resolve_status_state_path(root_s, DEFAULT_STATE_FILE, false), primary);

        // 2. Only legacy exists (default): falls back to legacy for back-compat.
        fs::write(&legacy, "LOCAL=192.0.2.1\n").expect("write legacy");
        assert_eq!(resolve_status_state_path(root_s, DEFAULT_STATE_FILE, false), legacy);

        // 3. Explicit --state-file absent (even when legacy exists): reports explicit path.
        assert_eq!(resolve_status_state_path(root_s, custom_rel, true), custom);

        // 4. Primary exists (even when legacy exists): prefers primary.
        fs::write(&primary, "LOCAL=192.0.2.2\n").expect("write primary");
        assert_eq!(resolve_status_state_path(root_s, DEFAULT_STATE_FILE, false), primary);

        let _ = fs::remove_dir_all(&root);
    }
}
