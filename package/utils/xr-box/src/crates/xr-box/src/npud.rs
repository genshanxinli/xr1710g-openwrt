//! `xr-box npud` — Event-driven NPU policy daemon (single-writer `MIB13`).
//!
//! Implements the transactional control loop:
//!   `plan -> diff -> apply -> health-probe -> auto-rollback`
//! plus `airoha-npu-evt` multicast blackbox snapshot capture, `--mock-transport`,
//! and optional single-process `--ai-qos` fusion (sole `MIB13` writer).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::abi::{NpuEvent, RoDramWindow, MIB13_MAGIC_VAL, NPU_EVT_MCAST_GROUP};
use crate::ai_qos::{run_daemon_with_transport, AiQosConfig};
use crate::common::{parse_u32, valid_ifname};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyPlan {
    pub desired_mibs: BTreeMap<u32, u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MibChange {
    pub idx: u32,
    pub old_val: u32,
    pub new_val: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxOutcome {
    NoChange,
    Committed { applied: Vec<MibChange> },
    RolledBack {
        attempted: Vec<MibChange>,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct BlackboxSnapshot {
    pub event: NpuEvent,
    pub ndbg_hex: String,
    pub tlm_head_hex: String,
}

pub fn compute_diff(
    transport: &mut dyn NpuTransport,
    plan: &PolicyPlan,
) -> Result<Vec<MibChange>, String> {
    let mut changes = Vec::new();
    for (&idx, &new_val) in &plan.desired_mibs {
        let old_val = transport.get_mib(idx)?;
        if old_val != new_val {
            changes.push(MibChange {
                idx,
                old_val,
                new_val,
            });
        }
    }
    Ok(changes)
}

/// Execute `plan -> diff -> apply -> health-probe -> auto-rollback`.
pub fn execute_policy_tx(
    transport: &mut dyn NpuTransport,
    plan: &PolicyPlan,
) -> Result<TxOutcome, String> {
    let diff = compute_diff(transport, plan)?;
    if diff.is_empty() {
        return Ok(TxOutcome::NoChange);
    }

    let mut applied = Vec::new();
    for ch in &diff {
        if let Err(err) = transport.set_mib(ch.idx, ch.new_val) {
            rollback_changes(transport, &applied)?;
            return Ok(TxOutcome::RolledBack {
                attempted: applied,
                reason: format!("apply MIB{} failed: {err}", ch.idx),
            });
        }
        applied.push(ch.clone());
    }

    // Health probe: both I/O errors and unhealthy status MUST trigger auto-rollback.
    match transport.get_info() {
        Ok(info) if info.healthy => Ok(TxOutcome::Committed { applied }),
        Ok(info) => {
            rollback_changes(transport, &applied)?;
            Ok(TxOutcome::RolledBack {
                attempted: applied,
                reason: format!(
                    "health probe unhealthy: healthy={} abi=v{}",
                    info.healthy, info.abi_version
                ),
            })
        }
        Err(err) => {
            rollback_changes(transport, &applied)?;
            Ok(TxOutcome::RolledBack {
                attempted: applied,
                reason: format!("health probe ioctl error: {err}"),
            })
        }
    }
}

/// Best-effort rollback of every applied MIB; collects all errors instead of short-circuiting.
fn rollback_changes(
    transport: &mut dyn NpuTransport,
    applied: &[MibChange],
) -> Result<(), String> {
    let mut errs = Vec::new();
    for ch in applied.iter().rev() {
        if let Err(e) = transport.set_mib(ch.idx, ch.old_val) {
            errs.push(format!("MIB{}: {e}", ch.idx));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(format!("partial rollback failure: {}", errs.join("; ")))
    }
}

pub fn capture_blackbox(
    transport: &mut dyn NpuTransport,
    event: NpuEvent,
    out_dir: Option<&Path>,
) -> Result<BlackboxSnapshot, String> {
    let ndbg = transport.dram_read(RoDramWindow::NdbgRo, 0, 16)?;
    let tlm = transport.dram_read(RoDramWindow::TlmRing, 0, 32)?;
    let snap = BlackboxSnapshot {
        event,
        ndbg_hex: to_hex(&ndbg),
        tlm_head_hex: to_hex(&tlm),
    };
    if let Some(dir) = out_dir {
        fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        let path = dir.join(format!("blackbox-seq-{}.txt", snap.event.seq));
        let body = format!(
            "group={NPU_EVT_MCAST_GROUP}\nseq={}\nkind={}\nmib13=0x{:08x}\nmib15=0x{:08x}\ndetail={}\nndbg={}\ntlm_head={}\n",
            snap.event.seq,
            snap.event.kind,
            snap.event.mib13,
            snap.event.mib15,
            snap.event.detail,
            snap.ndbg_hex,
            snap.tlm_head_hex
        );
        fs::write(&path, body).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(snap)
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut use_mock = false;
    let mut once = false;
    let mut desired_mib13 = MIB13_MAGIC_VAL | 0x0001_0019; // epoch=1, EN|STA_ECN|CLASSIC_ECN
    let mut blackbox_dir: Option<String> = None;
    let mut mib13_lock_opt: Option<String> = std::env::var("XR_MIB13_LOCK").ok();
    let mut simulate_unhealthy = false;
    let mut mcast_group_id: u32 = 1;

    // Single-process AI QoS fusion flags (sole MIB13 writer).
    let mut enable_ai_qos = false;
    let mut ai_cfg = AiQosConfig {
        dry_run: false,
        ..AiQosConfig::default()
    };
    let mut ai_ticks: Option<u64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mock-transport" => use_mock = true,
            "--once" => once = true,
            "--simulate-unhealthy" => simulate_unhealthy = true,
            "--ai-qos" => enable_ai_qos = true,
            "--ai-qos-dry-run" => {
                enable_ai_qos = true;
                ai_cfg.dry_run = true;
            }
            "--ai-qos-gate" => ai_cfg.ai_qos_gate = true,
            "--no-ppe-genl" => ai_cfg.ppe_genl = false,
            "--no-qdma-shaping" => ai_cfg.qdma_shaping = false,
            "--no-npu-aqm" => ai_cfg.npu_aqm_dynamic = false,
            "--wan-dev" => {
                i += 1;
                let dev = args.get(i).ok_or("--wan-dev requires ifname")?;
                if !valid_ifname(dev) {
                    return Err(format!("invalid --wan-dev '{dev}'"));
                }
                ai_cfg.wan_dev = dev.clone();
            }
            "--wan-up-mbit" => {
                i += 1;
                ai_cfg.wan_up_mbit = parse_u32(args.get(i).ok_or("--wan-up-mbit requires u32")?)?;
            }
            "--wan-down-mbit" => {
                i += 1;
                ai_cfg.wan_down_mbit =
                    parse_u32(args.get(i).ok_or("--wan-down-mbit requires u32")?)?;
            }
            "--status-file" => {
                i += 1;
                ai_cfg.status_path = args
                    .get(i)
                    .ok_or("--status-file requires path")?
                    .into();
            }
            "--ticks" => {
                i += 1;
                ai_ticks = Some(parse_u32(args.get(i).ok_or("--ticks requires N")?)? as u64);
            }
            "--mib13" => {
                i += 1;
                desired_mib13 = parse_u32(args.get(i).ok_or("--mib13 requires value")?)?;
            }
            "--mcast-group-id" => {
                i += 1;
                mcast_group_id = parse_u32(args.get(i).ok_or("--mcast-group-id requires u32")?)?;
            }
            "--blackbox-dir" => {
                i += 1;
                blackbox_dir = Some(
                    args.get(i)
                        .ok_or("--blackbox-dir requires path")?
                        .clone(),
                );
            }
            "--mib13-lock" => {
                i += 1;
                mib13_lock_opt = Some(
                    args.get(i)
                        .ok_or("--mib13-lock requires path")?
                        .clone(),
                );
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box npud [--mock-transport] [--once] [--mib13 HEX] [--mcast-group-id N] [--blackbox-dir DIR] [--simulate-unhealthy] [--ai-qos [--ai-qos-dry-run] [--ai-qos-gate] [--wan-dev IF] [--wan-up-mbit N] [--wan-down-mbit N]]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown npud option: {other}")),
        }
        i += 1;
    }

    // Hold the MIB13 single-writer lock for the daemon lifetime on real devices
    // or whenever an explicit lock path is provided (supports offline conflict tests).
    let lock_target = match (&mib13_lock_opt, use_mock) {
        (Some(p), _) => Some(p.as_str()),
        (None, false) => Some(crate::ctl::DEFAULT_MIB13_LOCK_PATH),
        (None, true) => None,
    };
    let _mib13_lock = if let Some(path) = lock_target {
        let busy_msg = format!("EBUSY: MIB13 single-writer lock {path} is already held");
        Some(crate::ctl::acquire_mib13_writer_lock(path, &busy_msg)?)
    } else {
        None
    };

    let mut desired_mibs = BTreeMap::new();
    desired_mibs.insert(13, desired_mib13);
    let plan = PolicyPlan { desired_mibs };

    let mut transport: Box<dyn NpuTransport> = if use_mock {
        let mut m = MockTransport::new();
        m.fail_next_health_probe = simulate_unhealthy;
        Box::new(m)
    } else {
        Box::new(DeviceTransport::new(None, mcast_group_id))
    };

    // In --ai-qos-dry-run mode, skip live startup MIB13 mutation (strictly read-only).
    if enable_ai_qos && ai_cfg.dry_run {
        println!("npud: --ai-qos-dry-run active; skipping startup MIB13 write");
    } else {
        let outcome = execute_policy_tx(&mut *transport, &plan)?;
        match &outcome {
            TxOutcome::NoChange => println!("npud: plan matches live state (no-op)"),
            TxOutcome::Committed { applied } => {
                println!("npud: committed {} change(s), health-probe OK", applied.len());
            }
            TxOutcome::RolledBack { attempted, reason } => {
                println!(
                    "npud: auto-rolled back {} change(s): {reason}",
                    attempted.len()
                );
            }
        }
    }

    // Fused single-process AI QoS mode: shares `transport` as sole MIB13 writer.
    if enable_ai_qos {
        let max_ticks = if once { Some(1) } else { ai_ticks };
        return run_daemon_with_transport(ai_cfg, &mut *transport, use_mock, max_ticks);
    }

    // In --once mode on a real device, do NOT block on AF_NETLINK recv.
    if use_mock {
        if let Some(evt) = transport.poll_event()? {
            let dir_path = blackbox_dir.as_deref().map(Path::new);
            let snap = capture_blackbox(&mut *transport, evt, dir_path)?;
            println!(
                "npud: captured multicast event seq={} kind={} ndbg={}..",
                snap.event.seq,
                snap.event.kind,
                &snap.ndbg_hex[..snap.ndbg_hex.len().min(16)]
            );
        }
    } else if !once {
        loop {
            match transport.poll_event()? {
                Some(evt) => {
                    let dir_path = blackbox_dir.as_deref().map(Path::new);
                    let snap = capture_blackbox(&mut *transport, evt, dir_path)?;
                    println!(
                        "npud: captured multicast event seq={} kind={}",
                        snap.event.seq, snap.event.kind
                    );
                }
                None => break,
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npud_plan_diff_apply_and_commit() {
        let mut mock = MockTransport::new();
        let mut desired = BTreeMap::new();
        desired.insert(13, 0xA502_000B);
        let plan = PolicyPlan {
            desired_mibs: desired,
        };
        let out = execute_policy_tx(&mut mock, &plan).unwrap();
        assert!(matches!(out, TxOutcome::Committed { .. }));
        assert_eq!(mock.get_mib(13).unwrap(), 0xA502_000B);

        let out2 = execute_policy_tx(&mut mock, &plan).unwrap();
        assert_eq!(out2, TxOutcome::NoChange);
    }

    #[test]
    fn npud_auto_rollback_on_unhealthy_probe() {
        let mut mock = MockTransport::new();
        let orig = mock.get_mib(13).unwrap();
        mock.fail_next_health_probe = true;

        let mut desired = BTreeMap::new();
        desired.insert(13, 0xA502_000F);
        let plan = PolicyPlan {
            desired_mibs: desired,
        };
        let out = execute_policy_tx(&mut mock, &plan).unwrap();
        assert!(matches!(out, TxOutcome::RolledBack { .. }));
        assert_eq!(mock.get_mib(13).unwrap(), orig);
    }

    #[test]
    fn npud_auto_rollback_on_probe_io_error() {
        let mut mock = MockTransport::new();
        let orig = mock.get_mib(13).unwrap();
        mock.fail_next_health_probe_err = true;

        let mut desired = BTreeMap::new();
        desired.insert(13, 0xA502_000F);
        let plan = PolicyPlan {
            desired_mibs: desired,
        };
        let out = execute_policy_tx(&mut mock, &plan).unwrap();
        assert!(matches!(out, TxOutcome::RolledBack { .. }));
        assert_eq!(mock.get_mib(13).unwrap(), orig);
    }

    #[test]
    fn npud_multicast_blackbox_capture() {
        let mut mock = MockTransport::new();
        let evt = mock.poll_event().unwrap().expect("expected mock event");
        let snap = capture_blackbox(&mut mock, evt, None).unwrap();
        assert_eq!(snap.event.kind, "w3_selfheal_ok");
        assert!(snap.ndbg_hex.starts_with("4e444247")); // "NDBG"
    }

    #[test]
    fn npud_fused_ai_qos_single_writer_mock() {
        let status = std::env::temp_dir().join(format!("xr-npud-aiqos-{}.json", std::process::id()));
        run(&[
            "--mock-transport".into(),
            "--once".into(),
            "--ai-qos".into(),
            "--ai-qos-dry-run".into(),
            "--status-file".into(),
            status.to_str().unwrap().into(),
        ])
        .unwrap();
        let txt = fs::read_to_string(&status).unwrap();
        assert!(txt.contains("\"mib13\""));
        let _ = fs::remove_file(&status);
    }

    #[test]
    fn npud_mib13_lock_conflict_returns_ebusy() {
        let lock_path = std::env::temp_dir().join(format!("xr-npud-busy-{}.lock", std::process::id()));
        let lock_str = lock_path.to_str().unwrap();
        let _ = fs::remove_file(&lock_path);
        let _held = xr_sys::FileLock::try_lock_exclusive(lock_str).unwrap();
        let err = run(&[
            "--mock-transport".into(),
            "--once".into(),
            "--mib13-lock".into(),
            lock_str.into(),
        ])
        .unwrap_err();
        assert!(err.contains("EBUSY"), "got: {err}");
        drop(_held);
        let _ = fs::remove_file(&lock_path);
    }
}
