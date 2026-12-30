//! `xr-box npud` — Event-driven NPU policy daemon (single-writer `MIB13`).
//!
//! Implements the transactional control loop:
//!   `plan -> diff -> apply -> health-probe -> auto-rollback`
//! plus `airoha-npu-evt` multicast blackbox snapshot capture, `--mock-transport`,
//! and optional single-process `--ai-qos` fusion (sole `MIB13` writer).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::abi::{NpuEvent, RoDramWindow, MIB13_MAGIC_VAL, NPU_EVT_MCAST_GROUP};
use crate::ai_qos::{run_daemon_with_transport, AiQosConfig};
use crate::common::{parse_u32, valid_ifname};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

/// Bidirectional NPU TX ring depth contract (`npu-mbox-abi`: `1024 * 256`, REJ-CANON-007).
pub const EXPECTED_NPU_TX_RING_SIZE: u32 = 1024;
/// Global SW token pool warning threshold (85%: `13_926/16_384` healthy, `13_927/16_384` alert).
pub const SW_TOKEN_WARN_PCT: u64 = 85;
/// Safe HIF2 MRRS fallback ceiling when PCIe2 AER or L1 SER counters increment.
pub const HIF2_MRRS_FALLBACK_MAX: u32 = 512;

/// Structured read-only snapshot of Wi-Fi 7 / NPU W3/Q8 + EMLSR/MLO + HIF2 MRRS sync health.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WifiNpuSyncHealth {
    pub sw_token_used: u32,
    pub sw_token_total: u32,
    pub hif2_mrrs: Option<u32>,
    pub npu_tx_ring_size: Option<u32>,
    pub aer_count: u32,
    pub l1_ser_count: u32,
    pub bus_hung: bool,
    pub w3_recoveries: u32,
    pub emlsr_desync: u32,
}

/// Recommended non-destructive self-heal action for Wi-Fi 7 / NPU sync supervision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncAction {
    Healthy,
    LogTelemetry,
    SuggestHif2MrrsFallback,
    QuiesceEmlsrAndResync,
    EscalateSafeDegrade,
}

impl SyncAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "Healthy",
            Self::LogTelemetry => "LogTelemetry",
            Self::SuggestHif2MrrsFallback => "SuggestHif2MrrsFallback",
            Self::QuiesceEmlsrAndResync => "QuiesceEmlsrAndResync",
            Self::EscalateSafeDegrade => "EscalateSafeDegrade",
        }
    }
}

/// Pure evaluator for Wi-Fi 7 / NPU `W3/Q8` + `EMLSR/MLO` + `HIF2 MRRS` + `CANON-089` ring guard.
///
/// Priority order (highest severity first):
/// 1. `bus_hung`, `npu_tx_ring_size != 1024` (REJ-CANON-007), or SW token pool >= 85%
///    (`13_927/16_384`) -> `EscalateSafeDegrade`.
/// 2. `aer_count` or `l1_ser_count` incremented relative to `prev` with `hif2_mrrs > 512`
///    -> `SuggestHif2MrrsFallback`.
/// 3. `emlsr_desync` or `w3_recoveries` incremented relative to `prev`
///    -> `QuiesceEmlsrAndResync`.
/// 4. Any other fault increment (e.g. AER/SER with `hif2_mrrs <= 512`) or historical nonzero
///    counter without a prior baseline -> `LogTelemetry`.
/// 5. Otherwise -> `Healthy`.
pub fn evaluate_wifi_npu_sync(
    prev: Option<&WifiNpuSyncHealth>,
    cur: &WifiNpuSyncHealth,
) -> SyncAction {
    if cur.bus_hung {
        return SyncAction::EscalateSafeDegrade;
    }
    if let Some(ring) = cur.npu_tx_ring_size {
        if ring != 0 && ring != EXPECTED_NPU_TX_RING_SIZE {
            return SyncAction::EscalateSafeDegrade;
        }
    }
    if cur.sw_token_total > 0
        && (cur.sw_token_used as u64).saturating_mul(100)
            >= (cur.sw_token_total as u64).saturating_mul(SW_TOKEN_WARN_PCT)
    {
        return SyncAction::EscalateSafeDegrade;
    }

    if let Some(p) = prev {
        let pcie_err_inc = cur.aer_count > p.aer_count || cur.l1_ser_count > p.l1_ser_count;
        if pcie_err_inc && cur.hif2_mrrs.is_some_and(|m| m > HIF2_MRRS_FALLBACK_MAX) {
            return SyncAction::SuggestHif2MrrsFallback;
        }
        if cur.emlsr_desync > p.emlsr_desync || cur.w3_recoveries > p.w3_recoveries {
            return SyncAction::QuiesceEmlsrAndResync;
        }
        if pcie_err_inc || cur.npu_tx_ring_size.is_none() {
            return SyncAction::LogTelemetry;
        }
        return SyncAction::Healthy;
    }

    if cur.npu_tx_ring_size.is_none()
        || cur.aer_count > 0
        || cur.l1_ser_count > 0
        || cur.w3_recoveries > 0
        || cur.emlsr_desync > 0
    {
        return SyncAction::LogTelemetry;
    }

    SyncAction::Healthy
}

/// Pure parser for `plan2_health` / NPU W3 status key=value text (never panics on malformed input).
pub fn parse_wifi_npu_sync_health(text: &str) -> WifiNpuSyncHealth {
    let mut h = WifiNpuSyncHealth::default();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("ring ") {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "sw_token_used" | "sw_token_count" => {
                if let Ok(n) = val.parse::<u32>() {
                    h.sw_token_used = n;
                }
            }
            "sw_token_pool_size" | "sw_token_size" | "sw_token_total" => {
                if let Ok(n) = val.parse::<u32>() {
                    h.sw_token_total = n;
                }
            }
            "hif2_mrrs" => {
                if let Ok(n) = val.parse::<u32>() {
                    h.hif2_mrrs = Some(n);
                }
            }
            "npu_tx_ring_size" => {
                if let Ok(n) = val.parse::<u32>() {
                    h.npu_tx_ring_size = Some(n);
                }
            }
            "aer_count" => {
                if let Ok(n) = val.parse::<u32>() {
                    h.aer_count = n;
                }
            }
            "l1_ser_count" => {
                if let Ok(n) = val.parse::<u32>() {
                    h.l1_ser_count = n;
                }
            }
            "bus_hung" => {
                h.bus_hung = matches!(val, "1" | "true" | "TRUE" | "yes");
            }
            "w3_recoveries" => {
                if let Ok(n) = val.parse::<u32>() {
                    h.w3_recoveries = n;
                }
            }
            "emlsr_desync" => {
                if let Ok(n) = val.parse::<u32>() {
                    h.emlsr_desync = n;
                }
            }
            _ => {}
        }
    }
    h
}

fn read_regular_text(path: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink: {}", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!("refusing non-regular file: {}", path.display()));
    }
    fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))
}

fn read_optional_param_u32(param_dir: &Path, name: &str) -> Result<Option<u32>, String> {
    let p = param_dir.join(name);
    let meta = match fs::symlink_metadata(&p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat {}: {e}", p.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink: {}", p.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!("refusing non-regular file: {}", p.display()));
    }
    let raw = fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u32>()
        .map(Some)
        .map_err(|_| format!("invalid u32 in {}: '{trimmed}'", p.display()))
}

fn discover_default_health_file() -> Option<PathBuf> {
    let root = Path::new("/sys/kernel/debug/ieee80211");
    let entries = fs::read_dir(root).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("mt76/plan2_health"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

fn run_sync_health(args: &[String]) -> Result<(), String> {
    let mut health_file: Option<PathBuf> = None;
    let mut param_dir: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--health-file" => {
                i += 1;
                let p = args.get(i).ok_or("--health-file requires PATH")?;
                health_file = Some(PathBuf::from(p));
            }
            "--param-dir" => {
                i += 1;
                let p = args.get(i).ok_or("--param-dir requires PATH")?;
                param_dir = Some(PathBuf::from(p));
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box npud sync-health [--health-file PATH] [--param-dir PATH]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown sync-health option: {other}")),
        }
        i += 1;
    }

    let hpath = match health_file {
        Some(p) => p,
        None => discover_default_health_file()
            .ok_or_else(|| "plan2_health debugfs node not found (pass --health-file PATH)".to_string())?,
    };
    let text = read_regular_text(&hpath)?;
    let mut health = parse_wifi_npu_sync_health(&text);

    let effective_param_dir = param_dir.or_else(|| {
        let def = PathBuf::from("/sys/module/mt7996e/parameters");
        if def.is_dir() {
            Some(def)
        } else {
            None
        }
    });
    if let Some(pdir) = effective_param_dir {
        if let Some(v) = read_optional_param_u32(&pdir, "hif2_mrrs")? {
            health.hif2_mrrs = Some(v);
        }
        if let Some(v) = read_optional_param_u32(&pdir, "npu_tx_ring_size")? {
            health.npu_tx_ring_size = Some(v);
        }
    }

    let action = evaluate_wifi_npu_sync(None, &health);
    let hif2_str = health
        .hif2_mrrs
        .map(|v| v.to_string())
        .unwrap_or_else(|| "none".to_string());
    let ring_str = health
        .npu_tx_ring_size
        .map(|v| v.to_string())
        .unwrap_or_else(|| "none".to_string());
    let ring_guard_str = match health.npu_tx_ring_size {
        Some(0 | EXPECTED_NPU_TX_RING_SIZE) => "ok",
        Some(_) => "mismatch",
        None => "unverified_missing",
    };
    println!(
        "action={} ring_guard={} sw_tokens={}/{} hif2_mrrs={} npu_tx_ring_size={} aer_count={} l1_ser_count={} bus_hung={} w3_recoveries={} emlsr_desync={}",
        action.as_str(),
        ring_guard_str,
        health.sw_token_used,
        health.sw_token_total,
        hif2_str,
        ring_str,
        health.aer_count,
        health.l1_ser_count,
        health.bus_hung,
        health.w3_recoveries,
        health.emlsr_desync
    );
    Ok(())
}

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
    if matches!(args.first().map(String::as_str), Some("sync-health")) {
        return run_sync_health(&args[1..]);
    }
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
                    "Usage: xr-box npud [sync-health [--health-file PATH] [--param-dir PATH]] | [--mock-transport] [--once] [--mib13 HEX] [--mib13-lock PATH (env: XR_MIB13_LOCK)] [--mcast-group-id N] [--blackbox-dir DIR] [--simulate-unhealthy] [--ai-qos [--ai-qos-dry-run] [--ai-qos-gate] [--wan-dev IF] [--wan-up-mbit N] [--wan-down-mbit N]]"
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

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "xr-npud-w2t04-{tag}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn wifi_npu_sync_sw_token_exact_boundary() {
        let base = WifiNpuSyncHealth {
            sw_token_used: 13_926,
            sw_token_total: 16_384,
            hif2_mrrs: Some(2048),
            npu_tx_ring_size: Some(1024),
            ..WifiNpuSyncHealth::default()
        };
        assert_eq!(evaluate_wifi_npu_sync(None, &base), SyncAction::Healthy);

        let mut at_thresh = base.clone();
        at_thresh.sw_token_used = 13_927;
        assert_eq!(
            evaluate_wifi_npu_sync(None, &at_thresh),
            SyncAction::EscalateSafeDegrade
        );

        let mut zero_pool = base.clone();
        zero_pool.sw_token_used = 999;
        zero_pool.sw_token_total = 0;
        assert_eq!(evaluate_wifi_npu_sync(None, &zero_pool), SyncAction::Healthy);

        let mut huge = base;
        huge.sw_token_used = u32::MAX;
        huge.sw_token_total = u32::MAX;
        assert_eq!(
            evaluate_wifi_npu_sync(None, &huge),
            SyncAction::EscalateSafeDegrade
        );
    }

    #[test]
    fn wifi_npu_sync_ring_size_guard_and_bus_hung() {
        let nominal = WifiNpuSyncHealth {
            npu_tx_ring_size: Some(1024),
            ..WifiNpuSyncHealth::default()
        };
        assert_eq!(evaluate_wifi_npu_sync(None, &nominal), SyncAction::Healthy);

        let mut stock_default = nominal.clone();
        stock_default.npu_tx_ring_size = Some(0);
        assert_eq!(
            evaluate_wifi_npu_sync(None, &stock_default),
            SyncAction::Healthy
        );

        let mut bad_ring_hi = nominal.clone();
        bad_ring_hi.npu_tx_ring_size = Some(2048);
        assert_eq!(
            evaluate_wifi_npu_sync(None, &bad_ring_hi),
            SyncAction::EscalateSafeDegrade
        );

        let mut bad_ring_lo = nominal.clone();
        bad_ring_lo.npu_tx_ring_size = Some(512);
        assert_eq!(
            evaluate_wifi_npu_sync(None, &bad_ring_lo),
            SyncAction::EscalateSafeDegrade
        );

        let mut hung = nominal;
        hung.bus_hung = true;
        assert_eq!(
            evaluate_wifi_npu_sync(None, &hung),
            SyncAction::EscalateSafeDegrade
        );
    }

    #[test]
    fn wifi_npu_sync_hif2_mrrs_fallback_on_aer_or_ser() {
        let prev = WifiNpuSyncHealth {
            hif2_mrrs: Some(2048),
            npu_tx_ring_size: Some(1024),
            aer_count: 1,
            l1_ser_count: 2,
            ..WifiNpuSyncHealth::default()
        };
        // Unchanged counters -> Healthy (no alert storm)
        assert_eq!(
            evaluate_wifi_npu_sync(Some(&prev), &prev),
            SyncAction::Healthy
        );

        // AER increment with hif2_mrrs=2048 -> SuggestHif2MrrsFallback
        let mut aer_inc = prev.clone();
        aer_inc.aer_count = 2;
        assert_eq!(
            evaluate_wifi_npu_sync(Some(&prev), &aer_inc),
            SyncAction::SuggestHif2MrrsFallback
        );

        // L1 SER increment with hif2_mrrs=1024 -> SuggestHif2MrrsFallback
        let mut ser_inc = prev.clone();
        ser_inc.l1_ser_count = 3;
        ser_inc.hif2_mrrs = Some(1024);
        assert_eq!(
            evaluate_wifi_npu_sync(Some(&prev), &ser_inc),
            SyncAction::SuggestHif2MrrsFallback
        );

        // Already at safe fallback hif2_mrrs=512 -> LogTelemetry
        let mut safe_mrrs = aer_inc;
        safe_mrrs.hif2_mrrs = Some(512);
        assert_eq!(
            evaluate_wifi_npu_sync(Some(&prev), &safe_mrrs),
            SyncAction::LogTelemetry
        );
    }

    #[test]
    fn wifi_npu_sync_emlsr_and_w3_resync() {
        let prev = WifiNpuSyncHealth {
            hif2_mrrs: Some(2048),
            npu_tx_ring_size: Some(1024),
            w3_recoveries: 1,
            emlsr_desync: 0,
            ..WifiNpuSyncHealth::default()
        };
        let mut desync = prev.clone();
        desync.emlsr_desync = 1;
        assert_eq!(
            evaluate_wifi_npu_sync(Some(&prev), &desync),
            SyncAction::QuiesceEmlsrAndResync
        );

        let mut w3 = prev.clone();
        w3.w3_recoveries = 2;
        assert_eq!(
            evaluate_wifi_npu_sync(Some(&prev), &w3),
            SyncAction::QuiesceEmlsrAndResync
        );

        // Historical nonzero without prev -> LogTelemetry
        assert_eq!(
            evaluate_wifi_npu_sync(None, &desync),
            SyncAction::LogTelemetry
        );
    }

    #[test]
    fn wifi_npu_sync_parse_valid_and_malformed() {
        let text = "\
# comment
plan=plan2
sw_token_used=13926
sw_token_pool_size=16384
hif2_mrrs=2048
npu_tx_ring_size=1024
aer_count=3
l1_ser_count=1
bus_hung=0
w3_recoveries=2
emlsr_desync=4
ring name=ring19_5g cidx=10 didx=10
";
        let h = parse_wifi_npu_sync_health(text);
        assert_eq!(h.sw_token_used, 13_926);
        assert_eq!(h.sw_token_total, 16_384);
        assert_eq!(h.hif2_mrrs, Some(2048));
        assert_eq!(h.npu_tx_ring_size, Some(1024));
        assert_eq!(h.aer_count, 3);
        assert_eq!(h.l1_ser_count, 1);
        assert!(!h.bus_hung);
        assert_eq!(h.w3_recoveries, 2);
        assert_eq!(h.emlsr_desync, 4);

        let bad = "sw_token_used=abc\naer_count=999999999999999\nbus_hung=true\ngarbage_line\n";
        let hb = parse_wifi_npu_sync_health(bad);
        assert_eq!(hb.sw_token_used, 0);
        assert_eq!(hb.aer_count, 0);
        assert!(hb.bus_hung);
    }

    #[test]
    fn wifi_npu_sync_subcommand_cli_readonly() {
        let guard = TempDirGuard::new("cli");
        let hfile = guard.0.join("plan2_health");
        let pdir = guard.0.join("params");
        fs::create_dir_all(&pdir).unwrap();
        fs::write(
            &hfile,
            "sw_token_used=100\nsw_token_pool_size=16384\naer_count=0\nl1_ser_count=0\nbus_hung=0\nw3_recoveries=0\nemlsr_desync=0\n",
        )
        .unwrap();
        fs::write(pdir.join("hif2_mrrs"), "2048\n").unwrap();
        fs::write(pdir.join("npu_tx_ring_size"), "1024\n").unwrap();

        run(&[
            "sync-health".into(),
            "--health-file".into(),
            hfile.to_str().unwrap().into(),
            "--param-dir".into(),
            pdir.to_str().unwrap().into(),
        ])
        .unwrap();

        assert!(run(&["sync-health".into(), "--help".into()]).is_ok());
        assert!(run(&["sync-health".into(), "--health-file".into()]).is_err());
        assert!(run(&["sync-health".into(), "--unknown".into()]).is_err());
    }

    #[test]
    fn missing_npu_tx_ring_size_reports_log_telemetry() {
        let mut h = WifiNpuSyncHealth {
            sw_token_used: 100,
            sw_token_total: 16_384,
            hif2_mrrs: Some(512),
            npu_tx_ring_size: None,
            ..Default::default()
        };
        assert_eq!(evaluate_wifi_npu_sync(None, &h), SyncAction::LogTelemetry);
        assert_eq!(
            evaluate_wifi_npu_sync(Some(&h), &h),
            SyncAction::LogTelemetry
        );
        h.npu_tx_ring_size = Some(1024);
        assert_eq!(evaluate_wifi_npu_sync(None, &h), SyncAction::Healthy);
    }
}
