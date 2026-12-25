//! `xr-box fan` — aligned with `airoha-fan-monitor.c` / NCT7802 hardware auto mode.
//!
//! The NCT7802 SmartFan IV engine owns steady-state fan control:
//!   pwm1_enable=2 with a 5-point curve 40/50/60/70/80°C -> 54/69/95/199/255.
//! `xr-box fan` programs `pwm1_auto_point*`, feeds forward 9 thermal sensors
//! (CPU / PHY / Wi-Fi with 15°C deltas) by explicitly switching to
//! `pwm1_enable=1` before writing raw `pwm1`, and keeps the tach-stall failsafe.
//! It never blindly writes `pwm1` while `pwm1_enable=2`.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::common::sysroot_path;

pub const AUTO_POINT_TEMPS_MC: [i32; 5] = [40_000, 50_000, 60_000, 70_000, 80_000];
pub const AUTO_POINT_PWMS: [u8; 4] = [54, 69, 95, 199];
pub const AUTO_MAX_PWM: u8 = 255;

pub const FF_TEMP_LOW_MC: i32 = 65_000;
pub const FF_TEMP_HIGH_MC: i32 = 85_000;
pub const FF_HYST_MC: i32 = 3_000;
pub const FF_PWM_MIN: u8 = 95;
pub const FF_PWM_MAX: u8 = 255;
pub const SENSOR_DELTA_MC: i32 = 15_000;
pub const FAILSAFE_TEMP_MC: i32 = 45_000;
pub const MANUAL_ZERO_TEMP_MC: i32 = 65_000;
pub const ZERO_CONFIRM_READS: usize = 2;
pub const ZERO_CONFIRM_SLEEP_MS: u64 = 1_000;

const _: () = {
    assert!(AUTO_POINT_TEMPS_MC[0] == 40_000);
    assert!(AUTO_POINT_TEMPS_MC[1] == 50_000);
    assert!(AUTO_POINT_TEMPS_MC[2] == 60_000);
    assert!(AUTO_POINT_TEMPS_MC[3] == 70_000);
    assert!(AUTO_POINT_TEMPS_MC[4] == 80_000);
    assert!(AUTO_POINT_PWMS[0] == 54);
    assert!(AUTO_POINT_PWMS[1] == 69);
    assert!(AUTO_POINT_PWMS[2] == 95);
    assert!(AUTO_POINT_PWMS[3] == 199);
    assert!(AUTO_MAX_PWM == 255);
    assert!(SENSOR_DELTA_MC == 15_000);
    assert!(FF_TEMP_LOW_MC == 65_000);
    assert!(FF_TEMP_HIGH_MC == 85_000);
    assert!(FF_HYST_MC == 3_000);
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FanCurvePoint {
    pub temp_mc: i32,
    pub pwm: u8,
}

/// Five-point hardware auto curve used by the NCT7802 (last point uses 255).
pub const DEFAULT_HW_CURVE: &[FanCurvePoint] = &[
    FanCurvePoint { temp_mc: 40_000, pwm: 54 },
    FanCurvePoint { temp_mc: 50_000, pwm: 69 },
    FanCurvePoint { temp_mc: 60_000, pwm: 95 },
    FanCurvePoint { temp_mc: 70_000, pwm: 199 },
    FanCurvePoint { temp_mc: 80_000, pwm: AUTO_MAX_PWM },
];

#[derive(Debug, Clone)]
pub struct SensorSlot {
    pub label: &'static str,
    pub delta_mc: i32,
    pub path: PathBuf,
}

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn read_i32(path: &Path) -> Option<i32> {
    read_trim(path)?.parse::<i32>().ok()
}

fn read_u32(path: &Path) -> Option<u32> {
    read_trim(path)?.parse::<u32>().ok()
}

fn write_attr(path: &Path, value: i32) -> bool {
    fs::write(path, format!("{value}\n")).is_ok()
}

/// Compute the effective hardware-curve PWM for a temperature (informational).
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
            if dt <= 0 {
                return w[1].pwm;
            }
            let dp = (w[1].pwm as i64) - (w[0].pwm as i64);
            let num = (temp_mc - w[0].temp_mc) as i64 * dp;
            return (w[0].pwm as i64 + num / dt).clamp(0, 255) as u8;
        }
    }
    curve[curve.len() - 1].pwm
}

pub fn eval_hw_curve(temp_mc: i32) -> u8 {
    eval_curve(temp_mc, DEFAULT_HW_CURVE)
}

/// C-style feedforward PWM: active above 65°C, full at 85°C.
pub fn feedforward_pwm_for_temp(eff_temp_mc: i32) -> u8 {
    if eff_temp_mc <= FF_TEMP_LOW_MC {
        return 0;
    }
    if eff_temp_mc >= FF_TEMP_HIGH_MC {
        return FF_PWM_MAX;
    }
    let num = (eff_temp_mc - FF_TEMP_LOW_MC) as i64 * (FF_PWM_MAX as i64 - FF_PWM_MIN as i64);
    let den = (FF_TEMP_HIGH_MC - FF_TEMP_LOW_MC) as i64;
    let pwm = (FF_PWM_MIN as i64) + (num / den);
    pwm.clamp(FF_PWM_MIN as i64, FF_PWM_MAX as i64) as u8
}

fn sorted_subdirs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs
}

fn find_nct7802_dir(sysroot: &str) -> Option<PathBuf> {
    let dirs = sorted_subdirs(&sysroot_path(sysroot, "/sys/class/hwmon"));
    for d in &dirs {
        if read_trim(&d.join("name")).as_deref() == Some("nct7802") {
            return Some(d.clone());
        }
    }
    for d in &dirs {
        if d.join("pwm1_enable").exists() && d.join("pwm1").exists() {
            return Some(d.clone());
        }
    }
    dirs.into_iter().find(|d| d.join("pwm1").exists())
}

fn add_sensor(
    slots: &mut Vec<SensorSlot>,
    label: &'static str,
    delta_mc: i32,
    path: PathBuf,
) {
    if slots.iter().any(|s| s.label == label) {
        return;
    }
    if path.exists() {
        slots.push(SensorSlot {
            label,
            delta_mc,
            path,
        });
    }
}

/// Discover the 9 NCT7802 / thermal-zone sensors used for feedforward:
/// cpu-thermal, cpu-die-thermal, phy5, phy8, wifi-2g/5g/6g plus NCT ext/int.
pub fn discover_sensors(sysroot: &str) -> Vec<SensorSlot> {
    let mut slots = Vec::new();
    for d in sorted_subdirs(&sysroot_path(sysroot, "/sys/class/hwmon")) {
        let name = read_trim(&d.join("name")).unwrap_or_default();
        if name == "nct7802" {
            add_sensor(&mut slots, "nct7802_temp1", 0, d.join("temp1_input"));
            add_sensor(&mut slots, "nct7802_temp4", 0, d.join("temp4_input"));
        } else if name.ends_with(":05") || name == "phy5" {
            add_sensor(&mut slots, "phy5", SENSOR_DELTA_MC, d.join("temp1_input"));
        } else if name.ends_with(":08") || name == "phy8" {
            add_sensor(&mut slots, "phy8", SENSOR_DELTA_MC, d.join("temp1_input"));
        } else if name == "mt7996_phy0.0" || name == "mt7996_phy0_0" {
            add_sensor(&mut slots, "wifi_2g", SENSOR_DELTA_MC, d.join("temp1_input"));
        } else if name == "mt7996_phy0.1" || name == "mt7996_phy0_1" {
            add_sensor(&mut slots, "wifi_5g", SENSOR_DELTA_MC, d.join("temp1_input"));
        } else if name == "mt7996_phy0.2" || name == "mt7996_phy0_2" {
            add_sensor(&mut slots, "wifi_6g", SENSOR_DELTA_MC, d.join("temp1_input"));
        }
    }
    for d in sorted_subdirs(&sysroot_path(sysroot, "/sys/class/thermal")) {
        let Some(t) = read_trim(&d.join("type")) else {
            continue;
        };
        match t.as_str() {
            "cpu-thermal" => add_sensor(&mut slots, "cpu_main", SENSOR_DELTA_MC, d.join("temp")),
            "cpu-die-thermal" => {
                add_sensor(&mut slots, "cpu_die", SENSOR_DELTA_MC, d.join("temp"))
            }
            "lan2-phy-thermal" => add_sensor(&mut slots, "phy5", SENSOR_DELTA_MC, d.join("temp")),
            "wan-phy-thermal" => add_sensor(&mut slots, "phy8", SENSOR_DELTA_MC, d.join("temp")),
            "wifi-2g-thermal" => add_sensor(&mut slots, "wifi_2g", SENSOR_DELTA_MC, d.join("temp")),
            "wifi-5g-thermal" => add_sensor(&mut slots, "wifi_5g", SENSOR_DELTA_MC, d.join("temp")),
            "wifi-6g-thermal" => add_sensor(&mut slots, "wifi_6g", SENSOR_DELTA_MC, d.join("temp")),
            _ => {}
        }
    }
    slots
}

pub fn effective_temp_mc(nct_temp_mc: i32, sensors: &[SensorSlot]) -> i32 {
    let mut max_eff = nct_temp_mc;
    for s in sensors {
        if let Some(v) = read_i32(&s.path) {
            let eff = v - s.delta_mc;
            if eff > max_eff {
                max_eff = eff;
            }
        }
    }
    max_eff
}

fn write_auto_points(nct_dir: &Path) -> bool {
    let mut ok = true;
    for (i, temp) in AUTO_POINT_TEMPS_MC.iter().enumerate() {
        let p = nct_dir.join(format!("pwm1_auto_point{}_temp", i + 1));
        if !p.exists() || !write_attr(&p, *temp) {
            ok = false;
        }
    }
    for (i, pwm) in AUTO_POINT_PWMS.iter().enumerate() {
        let p = nct_dir.join(format!("pwm1_auto_point{}_pwm", i + 1));
        if !p.exists() || !write_attr(&p, *pwm as i32) {
            ok = false;
        }
    }
    ok
}

fn set_enable(nct_dir: &Path, value: i32) -> bool {
    write_attr(&nct_dir.join("pwm1_enable"), value)
}

/// Program the 5-point curve and hand control back to hardware auto mode.
/// Mirrors `apply_curve_fds()`: force pwm1_enable=1 while programming points,
/// then pwm1_enable=2. If re-enabling auto fails, fall back to enabling manual
/// mode before forcing pwm1=255.
pub fn apply_hw_auto_curve(nct_dir: &Path) -> Result<(), String> {
    let pwm1 = nct_dir.join("pwm1");
    let en = nct_dir.join("pwm1_enable");
    if !pwm1.exists() || !en.exists() {
        return Err(format!(
            "nct7802 sysfs node incomplete under {} (need pwm1 and pwm1_enable)",
            nct_dir.display()
        ));
    }
    if !set_enable(nct_dir, 1) {
        return Err(format!("write {} failed", en.display()));
    }
    if !write_auto_points(nct_dir) {
        return Err(format!(
            "failed to program one or more pwm1_auto_point* nodes under {}",
            nct_dir.display()
        ));
    }
    if !set_enable(nct_dir, 2) {
        // C apply_curve_fds() falls back to raw pwm1=255; explicitly force
        // pwm1_enable=1 first so we never write pwm1 while auto mode is active.
        let _ = set_enable(nct_dir, 1);
        let _ = write_attr(&pwm1, AUTO_MAX_PWM as i32);
        return Err(format!("write {} = 2 failed; forced pwm1=255", en.display()));
    }
    Ok(())
}

/// Switch to manual mode explicitly, then force full PWM. Never writes raw pwm1
/// while hardware auto mode (pwm1_enable=2) is active.
pub fn force_full_pwm(nct_dir: &Path) -> Result<(), String> {
    let pwm1 = nct_dir.join("pwm1");
    if !pwm1.exists() {
        return Err(format!("missing {}", pwm1.display()));
    }
    if !set_enable(nct_dir, 1) {
        return Err(format!(
            "write {} = 1 failed; refusing blind pwm1 write",
            nct_dir.join("pwm1_enable").display()
        ));
    }
    if !write_attr(&pwm1, AUTO_MAX_PWM as i32) {
        return Err(format!("write {} failed", pwm1.display()));
    }
    Ok(())
}

/// Manual feedforward PWM: always switches pwm1_enable=1 before writing pwm1.
pub fn set_manual_pwm(nct_dir: &Path, pwm: u8) -> Result<(), String> {
    let pwm1 = nct_dir.join("pwm1");
    if !pwm1.exists() {
        return Err(format!("missing {}", pwm1.display()));
    }
    if !set_enable(nct_dir, 1) {
        return Err(format!(
            "write {} = 1 failed; refusing blind pwm1 write",
            nct_dir.join("pwm1_enable").display()
        ));
    }
    if !write_attr(&pwm1, pwm as i32) {
        return Err(format!("write {} failed", pwm1.display()));
    }
    Ok(())
}

fn read_thermal(sysroot: &str, nct_dir: &Path, override_mc: Option<i32>) -> Result<i32, String> {
    if let Some(t) = override_mc {
        return Ok(t);
    }
    let thermal = sysroot_path(sysroot, "/sys/class/thermal/thermal_zone0/temp");
    if let Some(t) = read_i32(&thermal) {
        return Ok(t);
    }
    if let Some(t) = read_i32(&nct_dir.join("temp1_input")) {
        return Ok(t);
    }
    Err(format!(
        "read thermal sensor {} failed (no --temp-mc fallback)",
        thermal.display()
    ))
}

/// Mirrors `read_tach()` in airoha-fan-monitor.c: when rpm reads zero and the
/// controller is not in manual-zero mode, sleep and re-read up to `reads`
/// times before declaring a stall. `skip_zero_confirm` matches C's
/// `(enable == 1 && pwm == 0)` shortcut.
pub fn confirm_tach_reading<F>(
    initial: u32,
    mut reread: F,
    skip_zero_confirm: bool,
    reads: usize,
    sleep_ms: u64,
) -> u32
where
    F: FnMut() -> Option<u32>,
{
    if initial != 0 || skip_zero_confirm {
        return initial;
    }
    let mut val = initial;
    for _ in 0..reads {
        if sleep_ms > 0 {
            thread::sleep(Duration::from_millis(sleep_ms));
        }
        match reread() {
            Some(v) => {
                val = v;
                if v > 0 {
                    break;
                }
            }
            None => break,
        }
    }
    val
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut dry_run = false;
    let mut init_only = false;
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
            "--once" => {}
            "--init" => init_only = true,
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

    let nct_dir = find_nct7802_dir(&sysroot)
        .ok_or_else(|| "no hwmon pwm1 sysfs node found under /sys/class/hwmon".to_string())?;
    let enable = read_i32(&nct_dir.join("pwm1_enable"));
    let pwm = read_i32(&nct_dir.join("pwm1"));

    if init_only {
        if dry_run {
            println!(
                "fan (dry-run): init nct7802 auto curve {}mC -> pwm {:?} under {}",
                AUTO_POINT_TEMPS_MC[0],
                AUTO_POINT_PWMS,
                nct_dir.display()
            );
            return Ok(());
        }
        apply_hw_auto_curve(&nct_dir)?;
        println!("fan: programmed nct7802 hardware auto curve under {}", nct_dir.display());
        return Ok(());
    }

    let temp_mc = read_thermal(&sysroot, &nct_dir, temp_override)?;
    let sensors = discover_sensors(&sysroot);
    let eff_temp_mc = effective_temp_mc(temp_mc, &sensors);
    let ff_pwm = feedforward_pwm_for_temp(eff_temp_mc);
    let raw_rpm = read_u32(&nct_dir.join("fan1_input"));

    if dry_run {
        let rpm = raw_rpm;
        let plan = if rpm == Some(0) {
            "stall-failsafe enable=1 pwm=255".to_string()
        } else if ff_pwm > 0 {
            format!("feedforward enable=1 pwm={ff_pwm}")
        } else if enable != Some(2) {
            "restore hw auto curve enable=2".to_string()
        } else {
            "hw auto (pwm1_enable=2) steady".to_string()
        };
        println!(
            "fan (dry-run): temp={}mC eff={}mC rpm={:?} enable={:?} pwm={:?} hw_curve={} -> {}",
            temp_mc,
            eff_temp_mc,
            rpm,
            enable,
            pwm,
            eval_hw_curve(temp_mc),
            plan
        );
        return Ok(());
    }

    let skip_zero_confirm = enable == Some(1) && pwm == Some(0);
    let rpm = raw_rpm.map(|initial| {
        confirm_tach_reading(
            initial,
            || read_u32(&nct_dir.join("fan1_input")),
            skip_zero_confirm,
            ZERO_CONFIRM_READS,
            ZERO_CONFIRM_SLEEP_MS,
        )
    });
    let stall = rpm == Some(0)
        && (!skip_zero_confirm || temp_mc > FAILSAFE_TEMP_MC || eff_temp_mc >= MANUAL_ZERO_TEMP_MC);

    if stall {
        force_full_pwm(&nct_dir)?;
        println!(
            "fan: temp={}mC eff={}mC rpm=0 stall failsafe -> pwm1_enable=1 pwm=255",
            temp_mc, eff_temp_mc
        );
        return Ok(());
    }

    if ff_pwm > 0 {
        let need_write = enable != Some(1) || pwm.unwrap_or(-1) < ff_pwm as i32;
        if need_write {
            set_manual_pwm(&nct_dir, ff_pwm)?;
        }
        println!(
            "fan: temp={}mC eff={}mC feedforward -> pwm1_enable=1 pwm={} (sensors={})",
            temp_mc,
            eff_temp_mc,
            ff_pwm,
            sensors.len()
        );
        return Ok(());
    }

    if enable != Some(2) {
        if eff_temp_mc <= FF_TEMP_LOW_MC - FF_HYST_MC || enable.is_none() || pwm.is_none() {
            apply_hw_auto_curve(&nct_dir)?;
            println!(
                "fan: temp={}mC eff={}mC cooled -> restored hardware auto curve pwm1_enable=2",
                temp_mc, eff_temp_mc
            );
        } else {
            println!(
                "fan: temp={}mC eff={}mC feedforward hold pwm1_enable=1 pwm={:?}",
                temp_mc, eff_temp_mc, pwm
            );
        }
        return Ok(());
    }

    println!(
        "fan: temp={}mC eff={}mC hardware auto steady (pwm1_enable=2 hw_curve={})",
        temp_mc,
        eff_temp_mc,
        eval_hw_curve(temp_mc)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn unique_test_dir(prefix: &str) -> TempDir {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn setup_nct(tmp: &Path, enable: &str, pwm: &str, temp: &str, fan: &str) {
        let d = tmp.join("sys/class/hwmon/hwmon0");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("name"), "nct7802\n").unwrap();
        fs::write(d.join("pwm1_enable"), format!("{enable}\n")).unwrap();
        fs::write(d.join("pwm1"), format!("{pwm}\n")).unwrap();
        fs::write(d.join("temp1_input"), format!("{temp}\n")).unwrap();
        fs::write(d.join("fan1_input"), format!("{fan}\n")).unwrap();
        for (i, t) in AUTO_POINT_TEMPS_MC.iter().enumerate() {
            fs::write(d.join(format!("pwm1_auto_point{}_temp", i + 1)), format!("{t}\n")).unwrap();
        }
        for (i, p) in AUTO_POINT_PWMS.iter().enumerate() {
            fs::write(d.join(format!("pwm1_auto_point{}_pwm", i + 1)), format!("{p}\n")).unwrap();
        }
        let th = tmp.join("sys/class/thermal/thermal_zone0");
        fs::create_dir_all(&th).unwrap();
        fs::write(th.join("type"), "nct-temp\n").unwrap();
        fs::write(th.join("temp"), format!("{temp}\n")).unwrap();
    }

    fn read_file(tmp: &Path, rel: &str) -> String {
        fs::read_to_string(tmp.join(rel)).unwrap().trim().to_string()
    }

    #[test]
    fn hw_curve_five_points() {
        assert_eq!(eval_hw_curve(40_000), 54);
        assert_eq!(eval_hw_curve(50_000), 69);
        assert_eq!(eval_hw_curve(60_000), 95);
        assert_eq!(eval_hw_curve(70_000), 199);
        assert_eq!(eval_hw_curve(80_000), 255);
    }

    #[test]
    fn init_programs_hardware_auto_curve_and_never_writes_raw_pwm() {
        let tmp = unique_test_dir("xr-fan-init");
        setup_nct(tmp.path(), "0", "100", "45000", "2000");
        run(&[
            "--sysroot".into(),
            tmp.path().to_str().unwrap().into(),
            "--init".into(),
        ])
        .unwrap();
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1_enable"), "2");
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1"), "100");
        for (i, t) in AUTO_POINT_TEMPS_MC.iter().enumerate() {
            let rel = format!("sys/class/hwmon/hwmon0/pwm1_auto_point{}_temp", i + 1);
            assert_eq!(read_file(tmp.path(), &rel), t.to_string());
        }
        for (i, p) in AUTO_POINT_PWMS.iter().enumerate() {
            let rel = format!("sys/class/hwmon/hwmon0/pwm1_auto_point{}_pwm", i + 1);
            assert_eq!(read_file(tmp.path(), &rel), p.to_string());
        }
    }

    #[test]
    fn feedforward_switches_enable_before_raw_pwm_and_cools_back_to_auto() {
        let tmp = unique_test_dir("xr-fan-ff");
        setup_nct(tmp.path(), "2", "54", "50000", "2000");
        // Hot CPU sensor: 100000 - 15000 = 85000 -> full feedforward PWM.
        let cpu = tmp.path().join("sys/class/thermal/thermal_zone1");
        fs::create_dir_all(&cpu).unwrap();
        fs::write(cpu.join("type"), "cpu-thermal\n").unwrap();
        fs::write(cpu.join("temp"), "100000\n").unwrap();
        run(&[
            "--sysroot".into(),
            tmp.path().to_str().unwrap().into(),
            "--once".into(),
        ])
        .unwrap();
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1_enable"), "1");
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1"), "255");

        // Cool everything: feedforward drops below low-hysteresis and auto returns.
        fs::write(cpu.join("temp"), "40000\n").unwrap();
        fs::write(tmp.path().join("sys/class/thermal/thermal_zone0/temp"), "45000\n").unwrap();
        run(&[
            "--sysroot".into(),
            tmp.path().to_str().unwrap().into(),
            "--once".into(),
        ])
        .unwrap();
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1_enable"), "2");
    }

    #[test]
    fn stall_failsafe_forces_enable_1_before_pwm_255() {
        let tmp = unique_test_dir("xr-fan-stall");
        setup_nct(tmp.path(), "2", "54", "45000", "0");
        run(&[
            "--sysroot".into(),
            tmp.path().to_str().unwrap().into(),
            "--once".into(),
        ])
        .unwrap();
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1_enable"), "1");
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1"), "255");
    }

    #[test]
    fn zero_rpm_confirmation_matches_c_behavior() {
        let mut seq = [0u32, 1800u32].into_iter();
        let recovered = confirm_tach_reading(0, || seq.next(), false, 2, 0);
        assert_eq!(recovered, 1800, "nonzero confirmation read means no stall");

        let mut calls = 0usize;
        let stalled = confirm_tach_reading(
            0,
            || {
                calls += 1;
                Some(0)
            },
            false,
            2,
            0,
        );
        assert_eq!(stalled, 0);
        assert_eq!(calls, 2);

        let mut skipped_calls = 0usize;
        let skipped = confirm_tach_reading(
            0,
            || {
                skipped_calls += 1;
                Some(0)
            },
            true,
            2,
            0,
        );
        assert_eq!(skipped, 0);
        assert_eq!(skipped_calls, 0, "manual pwm=0 skips zero confirmation");
    }

    #[test]
    fn discovers_nine_feedforward_sensors() {
        let tmp = unique_test_dir("xr-fan-sens");
        setup_nct(tmp.path(), "2", "54", "45000", "2000");
        let types = [
            ("thermal_zone7", "cpu-thermal"),
            ("thermal_zone1", "cpu-die-thermal"),
            ("thermal_zone2", "lan2-phy-thermal"),
            ("thermal_zone3", "wan-phy-thermal"),
            ("thermal_zone4", "wifi-2g-thermal"),
            ("thermal_zone5", "wifi-5g-thermal"),
            ("thermal_zone6", "wifi-6g-thermal"),
        ];
        for (zone, ty) in types {
            let d = tmp.path().join("sys/class/thermal").join(zone);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("type"), format!("{ty}\n")).unwrap();
            fs::write(d.join("temp"), "40000\n").unwrap();
        }
        // nct7802 temp4 makes the second nct internal sensor.
        fs::write(tmp.path().join("sys/class/hwmon/hwmon0/temp4_input"), "40000\n").unwrap();
        let sensors = discover_sensors(tmp.path().to_str().unwrap());
        assert_eq!(sensors.len(), 9, "expected 9 feedforward sensors: {:?}", sensors);
    }

    #[test]
    fn feedforward_80c_boundary_respects_15c_sensor_delta() {
        let tmp = unique_test_dir("xr-fan-ff-boundary");
        setup_nct(tmp.path(), "2", "54", "45000", "2000");
        let cpu = tmp.path().join("sys/class/thermal/thermal_zone1");
        fs::create_dir_all(&cpu).unwrap();
        fs::write(cpu.join("type"), "cpu-thermal\n").unwrap();

        // Exact boundary: 80_000 - 15_000 = 65_000 -> must NOT trigger feedforward.
        fs::write(cpu.join("temp"), "80000\n").unwrap();
        let sensors = discover_sensors(tmp.path().to_str().unwrap());
        let eff_exact = effective_temp_mc(45_000, &sensors);
        assert_eq!(eff_exact, 65_000);
        assert_eq!(feedforward_pwm_for_temp(eff_exact), 0);

        // One millidegree above: 80_001 - 15_000 = 65_001 -> triggers >= 95 PWM.
        fs::write(cpu.join("temp"), "80001\n").unwrap();
        let eff_above = effective_temp_mc(45_000, &sensors);
        assert_eq!(eff_above, 65_001);
        let pwm = feedforward_pwm_for_temp(eff_above);
        assert!(pwm >= FF_PWM_MIN, "expected >= {FF_PWM_MIN}, got {pwm}");
    }

    #[test]
    fn manual_and_failsafe_refuse_blind_pwm1_write_when_enable_fails() {
        let tmp = unique_test_dir("xr-fan-nowrite");
        let d = tmp.path().join("sys/class/hwmon/hwmon0");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("pwm1"), "54\n").unwrap();
        // Make pwm1_enable a directory so fs::write fails deterministically even as root.
        fs::create_dir_all(d.join("pwm1_enable")).unwrap();

        assert!(force_full_pwm(&d).is_err());
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1"), "54");

        assert!(set_manual_pwm(&d, 199).is_err());
        assert_eq!(read_file(tmp.path(), "sys/class/hwmon/hwmon0/pwm1"), "54");
    }
}
