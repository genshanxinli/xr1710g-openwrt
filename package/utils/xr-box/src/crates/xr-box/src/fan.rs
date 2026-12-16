//! `xr-box fan` — pure-Rust replacement for `etc/init.d/airoha_fan` (24 LOC)
//! with smooth thermal hysteresis curve, real hwmon sysfs PWM write, & stall failsafe.

use std::fs;
use std::path::PathBuf;

use crate::common::sysroot_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanCurvePoint {
    pub temp_mc: i32, // millidegrees Celsius
    pub pwm: u8,      // 0..=255
}

pub const DEFAULT_CURVE: &[FanCurvePoint] = &[
    FanCurvePoint { temp_mc: 45_000, pwm: 64 },
    FanCurvePoint { temp_mc: 55_000, pwm: 112 },
    FanCurvePoint { temp_mc: 65_000, pwm: 168 },
    FanCurvePoint { temp_mc: 75_000, pwm: 224 },
    FanCurvePoint { temp_mc: 82_000, pwm: 255 },
];

pub const HYSTERESIS_MC: i32 = 3_000; // 3.0 C smooth hysteresis band

#[derive(Debug, Clone)]
pub struct FanController {
    pub last_temp_mc: i32,
    pub last_pwm: u8,
}

impl FanController {
    pub fn new() -> Self {
        Self {
            last_temp_mc: 0,
            last_pwm: 64,
        }
    }

    /// Compute next PWM with smooth linear interpolation, hysteresis on cooldown,
    /// and stall failsafe (rpm == 0 while pwm > 0 -> boost to 255).
    pub fn step(&mut self, temp_mc: i32, rpm: Option<u32>) -> u8 {
        if let Some(0) = rpm {
            if self.last_pwm > 0 {
                self.last_pwm = 255;
                self.last_temp_mc = temp_mc;
                return 255;
            }
        }

        let target = eval_curve(temp_mc, DEFAULT_CURVE);
        // Apply hysteresis when cooling down to avoid PWM hunting
        let next = if target < self.last_pwm && (self.last_temp_mc - temp_mc) < HYSTERESIS_MC {
            self.last_pwm
        } else {
            self.last_temp_mc = temp_mc;
            target
        };
        self.last_pwm = next;
        next
    }
}

impl Default for FanController {
    fn default() -> Self {
        Self::new()
    }
}

pub fn eval_curve(temp_mc: i32, curve: &[FanCurvePoint]) -> u8 {
    if curve.is_empty() {
        return 128;
    }
    if temp_mc <= curve[0].temp_mc {
        return curve[0].pwm;
    }
    for w in curve.windows(2) {
        if temp_mc <= w[1].temp_mc {
            let dt = (w[1].temp_mc - w[0].temp_mc) as i64;
            let dp = (w[1].pwm as i64) - (w[0].pwm as i64);
            let num = (temp_mc - w[0].temp_mc) as i64 * dp;
            return (w[0].pwm as i64 + num / dt).clamp(0, 255) as u8;
        }
    }
    curve[curve.len() - 1].pwm
}

fn find_hwmon_node(sysroot: &str, filename: &str) -> Option<PathBuf> {
    let hwmon_dir = sysroot_path(sysroot, "/sys/class/hwmon");
    let entries = fs::read_dir(&hwmon_dir).ok()?;
    for entry in entries.flatten() {
        let cand = entry.path().join(filename);
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut dry_run = false;
    let mut temp_override: Option<i32> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--temp-mc" => {
                i += 1;
                temp_override = Some(
                    args.get(i)
                        .ok_or("--temp-mc requires int")?
                        .parse()
                        .map_err(|_| "invalid --temp-mc")?,
                );
            }
            "--dry-run" => dry_run = true,
            "--once" | "--init" => {}
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box fan [--sysroot DIR] [--temp-mc MILLIC] [--dry-run|--once|--init]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown fan option: {other}")),
        }
        i += 1;
    }

    let temp_mc = match temp_override {
        Some(t) => t,
        None => {
            let p = sysroot_path(&sysroot, "/sys/class/thermal/thermal_zone0/temp");
            let raw = fs::read_to_string(&p)
                .map_err(|e| format!("read thermal sensor {}: {e}", p.display()))?;
            raw.trim()
                .parse::<i32>()
                .map_err(|_| format!("invalid thermal sensor reading: {}", raw.trim()))?
        }
    };

    let rpm = find_hwmon_node(&sysroot, "fan1_input")
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| s.trim().parse::<u32>().ok());

    let mut ctrl = FanController::new();
    let pwm = ctrl.step(temp_mc, rpm);

    if dry_run {
        println!("fan (dry-run): temp={}mC rpm={:?} -> pwm={}", temp_mc, rpm, pwm);
        return Ok(());
    }

    let pwm_path = find_hwmon_node(&sysroot, "pwm1")
        .ok_or_else(|| "no hwmon pwm1 sysfs node found under /sys/class/hwmon".to_string())?;
    fs::write(&pwm_path, format!("{pwm}\n"))
        .map_err(|e| format!("write {}: {e}", pwm_path.display()))?;
    println!(
        "fan: temp={}mC rpm={:?} -> wrote pwm={} to {}",
        temp_mc,
        rpm,
        pwm,
        pwm_path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fan_hysteresis_and_stall_failsafe() {
        let mut fc = FanController::new();
        let p_hot = fc.step(75_000, Some(2200));
        assert_eq!(p_hot, 224);
        // Small cooldown within 3 C hysteresis holds PWM steady
        let p_hold = fc.step(73_000, Some(2200));
        assert_eq!(p_hold, 224);
        // Cooldown beyond 3 C drops smoothly
        let p_cool = fc.step(65_000, Some(1800));
        assert_eq!(p_cool, 168);
        // Stall failsafe (RPM == 0) drives full PWM 255
        let p_stall = fc.step(50_000, Some(0));
        assert_eq!(p_stall, 255);
    }

    #[test]
    fn fan_writes_sysfs_pwm_in_live_mode() {
        let tmp = std::env::temp_dir().join(format!("xr-fan-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sys/class/thermal/thermal_zone0")).unwrap();
        fs::create_dir_all(tmp.join("sys/class/hwmon/hwmon0")).unwrap();
        fs::write(tmp.join("sys/class/thermal/thermal_zone0/temp"), "75000\n").unwrap();
        fs::write(tmp.join("sys/class/hwmon/hwmon0/fan1_input"), "2000\n").unwrap();
        fs::write(tmp.join("sys/class/hwmon/hwmon0/pwm1"), "64\n").unwrap();

        run(&["--sysroot".into(), tmp.to_str().unwrap().into(), "--once".into()]).unwrap();
        let written = fs::read_to_string(tmp.join("sys/class/hwmon/hwmon0/pwm1")).unwrap();
        assert_eq!(written.trim(), "224");
        let _ = fs::remove_dir_all(&tmp);
    }
}
