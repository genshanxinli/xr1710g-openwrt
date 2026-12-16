//! `xr-box pcs` — pure-Rust replacement for `etc/init.d/pcs-carrier-recover` (186 LOC).
//!
//! Bounces `lan2` (bounded max_attempts=2 after boot delay) if AN7581 PCS RX
//! calibration fails (`FreqDet module after 50 calibration try`) and carrier is down.

use std::fs;
use std::process::Command;
use std::thread;
use std::time::Duration;

use crate::common::{read_board_name, sysroot_path};

pub const DEFAULT_PCS_DEV: &str = "lan2";
pub const DEFAULT_PCS_LOG_PATTERN: &str = "FreqDet module after 50 calibration try";

#[derive(Debug, Clone)]
pub struct PcsConfig {
    pub sysroot: String,
    pub dev: String,
    pub log_pattern: String,
    pub delay_secs: u64,
    pub down_secs: u64,
    pub up_secs: u64,
    pub max_attempts: u32,
    pub dry_run: bool,
    pub dmesg_override: Option<String>,
}

impl Default for PcsConfig {
    fn default() -> Self {
        Self {
            sysroot: std::env::var("NPU_SYSROOT").unwrap_or_default(),
            dev: DEFAULT_PCS_DEV.to_string(),
            log_pattern: DEFAULT_PCS_LOG_PATTERN.to_string(),
            delay_secs: 180,
            down_secs: 3,
            up_secs: 12,
            max_attempts: 2,
            dry_run: false,
            dmesg_override: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PcsResult {
    WrongBoard,
    DevMissing,
    NoCalibFailure,
    CarrierAlreadyUp,
    Recovered { attempts: u32 },
    StillDown { attempts: u32 },
}

fn has_carrier(sysroot: &str, dev: &str) -> bool {
    let p = sysroot_path(sysroot, &format!("/sys/class/net/{dev}/carrier"));
    match fs::read_to_string(p) {
        Ok(s) => s.trim() == "1",
        Err(_) => true, // match shell script: unreadable carrier treated as present/skip
    }
}

fn saw_calib_failure(cfg: &PcsConfig) -> bool {
    if let Some(ref txt) = cfg.dmesg_override {
        return txt.contains(&cfg.log_pattern);
    }
    Command::new("dmesg")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&cfg.log_pattern))
        .unwrap_or(false)
}

pub fn execute_pcs_recover(cfg: &PcsConfig) -> PcsResult {
    if read_board_name(&cfg.sysroot) != "gemtek,xr1710g-ubi" {
        return PcsResult::WrongBoard;
    }
    if !sysroot_path(&cfg.sysroot, &format!("/sys/class/net/{}", cfg.dev)).exists() {
        return PcsResult::DevMissing;
    }
    if cfg.delay_secs > 0 && !cfg.dry_run {
        thread::sleep(Duration::from_secs(cfg.delay_secs));
    }
    if !saw_calib_failure(cfg) {
        return PcsResult::NoCalibFailure;
    }
    if has_carrier(&cfg.sysroot, &cfg.dev) {
        return PcsResult::CarrierAlreadyUp;
    }

    let mut attempts = 0;
    while attempts < cfg.max_attempts {
        if !cfg.dry_run {
            let _ = Command::new("ip")
                .args(["link", "set", "dev", &cfg.dev, "down"])
                .status();
            if cfg.down_secs > 0 {
                thread::sleep(Duration::from_secs(cfg.down_secs));
            }
            let _ = Command::new("ip")
                .args(["link", "set", "dev", &cfg.dev, "up"])
                .status();
            if cfg.up_secs > 0 {
                thread::sleep(Duration::from_secs(cfg.up_secs));
            }
        }
        attempts += 1;
        if has_carrier(&cfg.sysroot, &cfg.dev) {
            return PcsResult::Recovered { attempts };
        }
    }
    PcsResult::StillDown { attempts }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut cfg = PcsConfig::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                cfg.sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--dev" => {
                i += 1;
                cfg.dev = args.get(i).ok_or("--dev requires ifname")?.clone();
            }
            "--delay" => {
                i += 1;
                cfg.delay_secs = args
                    .get(i)
                    .ok_or("--delay requires secs")?
                    .parse()
                    .map_err(|_| "invalid --delay")?;
            }
            "--dry-run" => cfg.dry_run = true,
            "start" => {}
            "-h" | "--help" => {
                println!("Usage: xr-box pcs [--sysroot DIR] [--dev lan2] [--delay 180] [--dry-run]");
                return Ok(());
            }
            other => return Err(format!("unknown pcs option: {other}")),
        }
        i += 1;
    }
    let res = execute_pcs_recover(&cfg);
    println!("pcs-recover: {res:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcs_bounded_retry_on_calib_failure() {
        let tmp = std::env::temp_dir().join(format!("xr-pcs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tmp/sysinfo")).unwrap();
        fs::write(tmp.join("tmp/sysinfo/board_name"), "gemtek,xr1710g-ubi\n").unwrap();
        fs::create_dir_all(tmp.join("sys/class/net/lan2")).unwrap();
        fs::write(tmp.join("sys/class/net/lan2/carrier"), "0\n").unwrap();

        let cfg = PcsConfig {
            sysroot: tmp.to_string_lossy().into_owned(),
            delay_secs: 0,
            down_secs: 0,
            up_secs: 0,
            max_attempts: 2,
            dry_run: true,
            dmesg_override: Some("an7581_pcs: FreqDet module after 50 calibration try".into()),
            ..PcsConfig::default()
        };
        assert_eq!(execute_pcs_recover(&cfg), PcsResult::StillDown { attempts: 2 });

        // With carrier=1, no bounce needed
        fs::write(tmp.join("sys/class/net/lan2/carrier"), "1\n").unwrap();
        assert_eq!(execute_pcs_recover(&cfg), PcsResult::CarrierAlreadyUp);

        let _ = fs::remove_dir_all(&tmp);
    }
}
