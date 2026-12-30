//! `xr-box ai-qos` — Zero-glue single-process ARM64 Rust AI QoS slow-path brain.
//!
//! Integrates natively with `xr-npud` as the single `MIB13` writer:
//! - Feeds the kernel TC-BPF delay-gate watchdog (`xr_aiqos_cfg.heartbeat_ns`) at 1 Hz
//! - Uploads compiled 64-node fixed-point trees into `xr_model_nodes`
//! - Detects `heavy_bulker` LAN hosts from `xr_host_stats_map` + FE/NPU telemetry
//! - Assigns isolated WAN HTB channels (`1:10..=1:30`, 21-slot pool inside 32-ch QDMA)
//!   via `xr_host_chan_map`, maintains `1:3` TCP ACK SP fast lane + `1:2` main TRTCM
//!   dual-queue budgets, migrates existing wired WAN flows via Generic Netlink
//!   `"airoha_ppe"` (`992-60`), and adjusts CIR/PIR via pure-Rust `NETLINK_ROUTE`
//!   (`RTM_NEWTCLASS`, 0 `fork("tc")`)
//! - Dynamically toggles NPU Wi-Fi AQM (`MIB13` `0xA501_0019 <-> 0xA501_001D`) with
//!   transactional health-probe rollback and 10 s anti-oscillation cooldown
//! - Atomically writes `/var/run/xr-ai-qos/status.json` every 2 s.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::abi::MIB13_MAGIC_VAL;
use crate::bpf_maps::{
    heartbeat_tick, BpfMapsBackend, LinuxBpfMaps, MockBpfMaps, XrAiqosCfg, XrClassifiedFlow,
    XrFlowMetrics, XrFlowTupleKey, XrHostAction, XrHostKey, XrHostStats, XR_AIQOS_CFG_VERSION,
    XR_AIQOS_DEFAULT_GATE_PKTS, XR_AIQOS_F_DRY_RUN, XR_AIQOS_F_ENABLE_DSCP,
    XR_AIQOS_F_ENABLE_GATE, XR_AIQOS_F_ENABLE_HOST_CHAN, XR_AIQOS_F_SUPPRESS_RINGBUF,
    XR_HOST_ACT_F_DEMOTE_TO_BULK, XR_HOST_ACT_F_HEAVY_BULKER,
};
use crate::common::{parse_u32, valid_ifname};
use crate::micro_ml::{
    load_or_builtin_forest, parse_ndjson_event, MicroMlEngine, TrafficClass,
    DEFAULT_TREE_CONF_PATH,
};
use crate::netlink_qos::{
    compute_trtcm_dual_queue_budget, reweight_batch_resilient, AirohaPpeHealthStats,
    AirohaPpeMigrateHostReq, AirohaPpeReweightReq, MockPpeBackend, MockQdmaBackend,
    PpeControlBackend, PpeGenlBackend, PpeReqOutcome, QdmaNetlinkBackend, QdmaShaperBackend,
    AIROHA_PPE_MAX_REWEIGHT_BATCH, AIROHA_PPE_RW_F_BIDIR, AIROHA_PPE_RW_F_INCLUDE_PENDING,
    AIROHA_PPE_RW_F_SET_CHAN, AIROHA_PPE_RW_F_SET_DSCP, AIROHA_PPE_WATERLINE_CRIT,
    AIROHA_PPE_WATERLINE_OK, AIROHA_PPE_WATERLINE_WARN, HTB_ACK_SP_CHAN, HTB_ISOLATION_FIRST_CHAN,
    HTB_ISOLATION_LAST_CHAN, HTB_ISOLATION_POOL_SIZE, HTB_MAIN_WAN_CHAN, PPE_EGRESS_WAN_QDMA1,
};
use crate::npud::{execute_policy_tx, PolicyPlan, TxOutcome};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

pub const STATUS_JSON_PATH: &str = "/var/run/xr-ai-qos/status.json";
pub const FLOWSENSE_SOCK_PATH: &str = "/var/run/flowsense-ringbuf/flow.sock";
pub const MIB13_AQM_NORMAL: u32 = MIB13_MAGIC_VAL | 0x0001_0019; // epoch=1, EN|STA_ECN|CLASSIC_ECN
pub const MIB13_AQM_CONGESTED: u32 = MIB13_MAGIC_VAL | 0x0001_001D; // epoch=1, +STA_DROP
pub const AQM_COOLDOWN_NS: u64 = 10_000_000_000; // 10 s anti-oscillation

// skb->mark 32-bit orthogonal contract v2 (aligned with W1-03 / xr1710g_flow_event.h).
pub const XR_AI_QOS_READY_MARK: u32 = 0x2000_0000; // BIT 29 (sole AI QoS mark bit)
const XR_DAE_OFFLOAD_MARK: u32 = 0x4000_0000; // BIT 30 (dae direct-bypass)
const XR_LEGACY_ELEPHANT_MARK: u32 = 0x8000_0000; // BIT 31 (legacy elephant, default off)

const _: () = {
    assert!((XR_AI_QOS_READY_MARK & XR_DAE_OFFLOAD_MARK) == 0);
    assert!((XR_AI_QOS_READY_MARK & XR_LEGACY_ELEPHANT_MARK) == 0);
    assert!((XR_DAE_OFFLOAD_MARK & XR_LEGACY_ELEPHANT_MARK) == 0);
    assert!((XR_AI_QOS_READY_MARK | XR_DAE_OFFLOAD_MARK) == 0x6000_0000);
};

#[derive(Debug, Clone)]
pub struct AiQosConfig {
    pub dry_run: bool,
    pub wan_dev: String,
    pub wan_up_mbit: u32,
    pub wan_down_mbit: u32,
    pub ai_qos_gate: bool,
    pub ppe_genl: bool,
    pub ppe_dscp_remark: bool,
    pub experimental_qos15: bool,
    pub qdma_shaping: bool,
    pub npu_aqm_dynamic: bool,
    pub tree_conf_path: PathBuf,
    pub status_path: PathBuf,
    pub flowsense_sock_path: PathBuf,
    pub fe_stats_path: PathBuf,
    pub fe_err_radar_path: PathBuf,
    pub npu_telemetry_path: PathBuf,
    pub mt76_token_info_path: PathBuf,
    pub bulker_bytes_per_sec: u64,
    pub wifi_cdm4_oq_thresh: u64,
    pub wifi_token_inflight_thresh: u64,
    pub fe_drop_delta_thresh: u64,
}

impl Default for AiQosConfig {
    fn default() -> Self {
        Self {
            dry_run: true,
            wan_dev: "wan".to_string(),
            wan_up_mbit: 1000,
            wan_down_mbit: 2500,
            ai_qos_gate: false,
            ppe_genl: true,
            ppe_dscp_remark: true,
            experimental_qos15: false,
            qdma_shaping: true,
            npu_aqm_dynamic: true,
            tree_conf_path: PathBuf::from(DEFAULT_TREE_CONF_PATH),
            status_path: PathBuf::from(STATUS_JSON_PATH),
            flowsense_sock_path: PathBuf::from(FLOWSENSE_SOCK_PATH),
            fe_stats_path: PathBuf::from("/sys/kernel/debug/fe/stats"),
            fe_err_radar_path: PathBuf::from("/sys/kernel/debug/fe/fe_err_radar"),
            npu_telemetry_path: PathBuf::from("/sys/kernel/debug/airoha_npu/telemetry"),
            mt76_token_info_path: PathBuf::from("/sys/kernel/debug/ieee80211/phy0/mt76/token_info"),
            bulker_bytes_per_sec: 12_500_000, // 100 Mbps sustained bulk per LAN host
            wifi_cdm4_oq_thresh: 64,
            wifi_token_inflight_thresh: 1024,
            fe_drop_delta_thresh: 100,
        }
    }
}

/// Single-writer `MIB13` transactional AQM manager with 10 s cooldown.
#[derive(Debug, Clone)]
pub struct NpuAqmBackend {
    pub congested: bool,
    pub current_mib13: u32,
    pub last_switch_ns: u64,
    pub transitions: u64,
    pub rollbacks: u64,
}

impl Default for NpuAqmBackend {
    fn default() -> Self {
        Self {
            congested: false,
            current_mib13: MIB13_AQM_NORMAL,
            last_switch_ns: 0,
            transitions: 0,
            rollbacks: 0,
        }
    }
}

impl NpuAqmBackend {
    pub fn evaluate(
        &mut self,
        transport: &mut dyn NpuTransport,
        want_congested: bool,
        now_ns: u64,
        dry_run: bool,
    ) -> Result<bool, String> {
        if want_congested == self.congested {
            return Ok(false);
        }
        if self.last_switch_ns != 0 && now_ns.saturating_sub(self.last_switch_ns) < AQM_COOLDOWN_NS {
            return Ok(false);
        }
        let target = if want_congested {
            MIB13_AQM_CONGESTED
        } else {
            MIB13_AQM_NORMAL
        };
        if dry_run {
            self.congested = want_congested;
            self.current_mib13 = target;
            self.last_switch_ns = now_ns;
            self.transitions += 1;
            return Ok(true);
        }
        let mut desired_mibs = BTreeMap::new();
        desired_mibs.insert(13, target);
        let plan = PolicyPlan { desired_mibs };
        match execute_policy_tx(transport, &plan)? {
            TxOutcome::Committed { .. } | TxOutcome::NoChange => {
                self.congested = want_congested;
                self.current_mib13 = target;
                self.last_switch_ns = now_ns;
                self.transitions += 1;
                Ok(true)
            }
            TxOutcome::RolledBack { reason, .. } => {
                self.rollbacks += 1;
                self.last_switch_ns = now_ns;
                Err(format!("MIB13 tx rolled back: {reason}"))
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct TrackedHost {
    prev_bytes: u64,
    prev_ns: u64,
    last_bps: u64,
    last_active_tick: u64,
    isolated_chan: Option<u8>,
    quiet_ticks: u32,
}

/// Bounded exponential backoff ladder (in 1 Hz ticks) for flows absent from the
/// 16K PPE FoE table (W3-05 / CANON-044):
/// - streak 1    -> +5 s   (short-lived handshake flows still binding in PPE)
/// - streak 2    -> +15 s  (delayed NAT / offload establishment)
/// - streak 3    -> +45 s  (long-lived local / non-PPE flows)
/// - streak >= 4 -> +120 s (ceiling for permanent non-PPE control/SSH flows)
const REWEIGHT_MISS_BACKOFF_TICKS: [u64; 4] = [5, 15, 45, 120];
/// Short backoff after a transient Genl transport error (does not advance miss
/// streak or freeze idle suppression).
const REWEIGHT_ERR_BACKOFF_TICKS: u64 = 2;
/// Hard entry cap for `reweight_miss` to guarantee bounded RSS under flow churn.
const REWEIGHT_MISS_MAX_ENTRIES: usize = 2048;
/// Interval (in 1 Hz ticks) between PPE health waterline polls.
const HEALTH_POLL_INTERVAL_TICKS: u64 = 4;
/// Per-tick PPE reweight batch caps indexed by health waterline state.
const PPE_BATCH_CAP_OK: usize = AIROHA_PPE_MAX_REWEIGHT_BATCH;
const PPE_BATCH_CAP_WARN: usize = 16;
const PPE_BATCH_CAP_CRIT: usize = 8;
/// Process-wide sequence counter ensuring unique atomic status temp filenames.
static STATUS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReweightMissState {
    until_tick: u64,
    streak: u8,
    /// Snapshot of `XrClassifiedFlow::last_seen_ns` at the time of the miss
    /// (zero-ABI activity fingerprint from `xr_flow_stat.last_seen_ns`, updated
    /// on every packet in TC-BPF). Unchanged `last_seen_ns` indicates zero new
    /// packets arrived on this flow since the missed Genl attempt.
    last_seen_ns: u64,
    /// Target `(qid, target_ch, cached_dscp)` at the time of the miss.
    last_spec: (u8, u8, u8),
}

impl ReweightMissState {
    const fn backoff_ticks_for_streak(streak: u8) -> u64 {
        let idx = if streak <= 1 {
            0
        } else if (streak as usize) >= REWEIGHT_MISS_BACKOFF_TICKS.len() {
            REWEIGHT_MISS_BACKOFF_TICKS.len() - 1
        } else {
            (streak as usize) - 1
        };
        REWEIGHT_MISS_BACKOFF_TICKS[idx]
    }
}

#[derive(Debug, Clone, Default)]
pub struct AiQosTickSummary {
    pub tick: u64,
    pub heartbeat_ns: u64,
    pub active_hosts: usize,
    pub isolated_hosts: usize,
    pub ppe_reweights: u64,
    pub ppe_reweight_misses: u64,
    pub ppe_reweight_suppressed: u64,
    pub ppe_waterline: u8,
    pub ppe_sram_util_permille: u32,
    pub ppe_resilient_fallbacks: u64,
    pub ppe_migrations: u64,
    pub qdma_updates: u64,
    pub ppe_dscp_remark: bool,
    pub experimental_qos15: bool,
    pub mib13: u32,
    pub aqm_congested: bool,
    pub fe_drops: u64,
    pub fe_err_radar_events: u64,
    pub trtcm_ack_sp_cir_mbit: u32,
    pub trtcm_main_cir_mbit: u32,
    pub metrics: XrFlowMetrics,
}

/// Core 1 Hz AI QoS controller (reused by both standalone `ai-qos daemon` and fused `npud --ai-qos`).
pub struct AiQosController {
    pub cfg: AiQosConfig,
    pub bpf_cfg: XrAiqosCfg,
    pub aqm: NpuAqmBackend,
    pub engine: MicroMlEngine,
    hosts: BTreeMap<XrHostKey, TrackedHost>,
    used_chans: BTreeMap<u8, XrHostKey>,
    reweighted_flows: BTreeMap<XrFlowTupleKey, (u8, u8, u8, u64)>,
    reweight_miss: BTreeMap<XrFlowTupleKey, ReweightMissState>,
    pub tick_count: u64,
    pub ppe_reweights: u64,
    pub ppe_reweight_misses: u64,
    pub ppe_reweight_suppressed: u64,
    pub ppe_waterline: u8,
    pub ppe_sram_util_permille: u32,
    pub ppe_health_supported: bool,
    pub ppe_resilient_fallbacks: u64,
    pub last_health_poll_tick: u64,
    pub fe_err_radar_truncated: u64,
    pub ppe_migrations: u64,
    pub qdma_updates: u64,
    pub last_fe_drops: Option<u64>,
    pub last_fe_err_radar_total: Option<u64>,
    pub fe_err_radar_events: u64,
    /// Per-slot baselines for NPU telemetry `rro_drop[2]` (tx_ring_full),
    /// `rro_drop[9]` (txdone_fwd_drops), and `rro_drop[12]` (host_out_full).
    pub last_npu_drop_slots: [Option<u64>; 3],
    pub last_status_write_tick: u64,
    last_ack_sp_rate: Option<(u32, u32)>,
    last_main_rate: Option<(u32, u32)>,
    model_uploaded: bool,
    htb_ready: bool,
    last_map_gen: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LanSubnetCfg {
    lan_net: u32,
    lan_mask: u32,
    lan_v6_prefix: [u32; 2],
    lan_v6_prefix_len: u32,
    gate_pkts: Option<u32>,
}

fn parse_ipv4_ne(s: &str) -> Option<u32> {
    let ip: Ipv4Addr = s.trim().parse().ok()?;
    Some(u32::from_ne_bytes(ip.octets()))
}

fn parse_ipv4_cidr_or_pair(ip_s: Option<&str>, mask_s: Option<&str>) -> Option<(u32, u32)> {
    let raw = ip_s?.trim();
    if let Some((addr_part, plen_part)) = raw.split_once('/') {
        let ip = parse_ipv4_ne(addr_part)?;
        let plen: u32 = plen_part.trim().parse().ok()?;
        if plen == 0 || plen > 32 {
            return None;
        }
        let host_mask: u32 = if plen == 32 { !0u32 } else { !0u32 << (32 - plen) };
        let mask_ne = u32::from_ne_bytes(host_mask.to_be_bytes());
        return Some((ip & mask_ne, mask_ne));
    }
    let ip = parse_ipv4_ne(raw)?;
    let mask = parse_ipv4_ne(mask_s?)?;
    if mask == 0 {
        return None;
    }
    Some((ip & mask, mask))
}

fn parse_ipv6_prefix(s: &str) -> Option<([u32; 2], u32)> {
    let trimmed = s.trim();
    let (addr_s, len_s) = trimmed.split_once('/')?;
    let plen: u32 = len_s.trim().parse().ok()?;
    if plen == 0 || plen > 64 {
        return None;
    }
    let ip: Ipv6Addr = addr_s.trim().parse().ok()?;
    let oct = ip.octets();
    let w0 = u32::from_ne_bytes([oct[0], oct[1], oct[2], oct[3]]);
    let w1 = u32::from_ne_bytes([oct[4], oct[5], oct[6], oct[7]]);
    Some(([w0, w1], plen))
}

fn parse_lan_conf_str(text: &str) -> LanSubnetCfg {
    let mut ip_s: Option<&str> = None;
    let mut mask_s: Option<&str> = None;
    let mut v6_s: Option<&str> = None;
    let mut gate_pkts: Option<u32> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim().trim_matches('\'').trim_matches('"');
            match k.trim() {
                "lan_ip" | "ipaddr" => ip_s = Some(v),
                "lan_mask" | "netmask" => mask_s = Some(v),
                "lan_v6_prefix" | "ip6prefix" | "ip6addr" => v6_s = Some(v),
                "gate_pkts" => {
                    if let Ok(gp) = v.parse::<u32>() {
                        gate_pkts = Some(gp.clamp(2, 32));
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = LanSubnetCfg {
        gate_pkts,
        ..Default::default()
    };
    if let Some((net, mask)) = parse_ipv4_cidr_or_pair(ip_s, mask_s) {
        out.lan_net = net;
        out.lan_mask = mask;
    }
    if let Some((pfx, plen)) = v6_s.and_then(parse_ipv6_prefix) {
        out.lan_v6_prefix = pfx;
        out.lan_v6_prefix_len = plen;
    }
    out
}

fn parse_uci_network_lan(text: &str) -> LanSubnetCfg {
    let mut in_lan = false;
    let mut ip_s: Option<String> = None;
    let mut mask_s: Option<String> = None;
    let mut v6_s: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(kw) = parts.next() else {
            continue;
        };
        if kw == "config" {
            let sec_type = parts.next().unwrap_or("");
            let sec_name = parts.next().unwrap_or("").trim_matches('\'').trim_matches('"');
            in_lan = sec_type == "interface" && sec_name == "lan";
            continue;
        }
        if !in_lan || (kw != "option" && kw != "list") {
            continue;
        }
        let key = parts.next().unwrap_or("");
        let val = parts.next().unwrap_or("").trim_matches('\'').trim_matches('"');
        match key {
            "ipaddr" => {
                if ip_s.is_none() && val.contains('.') {
                    ip_s = Some(val.to_string());
                }
            }
            "netmask" => mask_s = Some(val.to_string()),
            "ip6prefix" | "ip6addr" => {
                if v6_s.is_none() && val.contains(':') && val.contains('/') {
                    v6_s = Some(val.to_string());
                }
            }
            // Note: `ip6assign '60'` alone carries no prefix address; do not guess
            // a GUA prefix and let BPF safely fall back to ULA/LL until a real
            // prefix is present.
            _ => {}
        }
    }
    let mut out = LanSubnetCfg::default();
    if let Some((net, mask)) = parse_ipv4_cidr_or_pair(ip_s.as_deref(), mask_s.as_deref()) {
        out.lan_net = net;
        out.lan_mask = mask;
    }
    if let Some((pfx, plen)) = v6_s.as_deref().and_then(parse_ipv6_prefix) {
        out.lan_v6_prefix = pfx;
        out.lan_v6_prefix_len = plen;
    }
    out
}

fn detect_lan_subnet(lan_conf_path: &str, network_uci_path: &str) -> LanSubnetCfg {
    let mut parsed = fs::read_to_string(lan_conf_path)
        .ok()
        .map(|text| parse_lan_conf_str(&text))
        .unwrap_or_default();
    if parsed.lan_mask == 0 && parsed.lan_v6_prefix_len == 0 {
        if let Ok(text) = fs::read_to_string(network_uci_path) {
            let uci_lan = parse_uci_network_lan(&text);
            parsed.lan_net = uci_lan.lan_net;
            parsed.lan_mask = uci_lan.lan_mask;
            parsed.lan_v6_prefix = uci_lan.lan_v6_prefix;
            parsed.lan_v6_prefix_len = uci_lan.lan_v6_prefix_len;
        }
    }
    parsed
}

#[derive(Debug, Clone, Copy, Default)]
struct FeStatsSample {
    fe_drops: u64,
    fe_drops_opt: Option<u64>,
    cdm4_oq: u64,
}

const SO_ACCEPTCON: u32 = 0x0001_0000;

/// Return `true` if `proc_unix_text` (in `/proc/net/unix` format) contains an
/// active listening socket (`Flags & __SO_ACCEPTCON`, `St == "01"`) matching
/// `path` or its canonicalized parent directory joined with the file name
/// (handling OpenWrt `/var/run` -> `/tmp/run` or `/run` symlinks).
fn unix_socket_is_listening_in_proc(proc_unix_text: &str, path: &Path) -> bool {
    let raw = path.as_os_str();
    let mut canon_buf: Option<Option<PathBuf>> = None;

    for line in proc_unix_text.lines().skip(1) {
        let mut rest = line.trim_start();
        let mut cols = [""; 7];
        let mut ok = true;
        for slot in &mut cols {
            let end = rest
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(rest.len());
            if end == 0 {
                ok = false;
                break;
            }
            *slot = &rest[..end];
            rest = rest[end..].trim_start();
        }
        if !ok || rest.is_empty() {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(cols[3], 16) else {
            continue;
        };
        if (flags & SO_ACCEPTCON) == 0 || cols[5] != "01" {
            continue;
        }
        let sock_path = std::ffi::OsStr::new(rest.trim_end());
        if sock_path == raw {
            return true;
        }
        let canon = canon_buf.get_or_insert_with(|| {
            let dir = fs::canonicalize(path.parent()?).ok()?;
            let name = path.file_name()?;
            let joined = dir.join(name);
            (joined.as_os_str() != raw).then_some(joined)
        });
        if canon.as_deref().map(Path::as_os_str) == Some(sock_path) {
            return true;
        }
    }
    false
}

/// Return `true` only when `path` is a real Unix domain socket (never follows
/// symlinks) with an active listener in `/proc/net/unix`.
///
/// Never calls `connect()` (would consume one of the 8 client slots and wake
/// epoll). If `/proc/net/unix` cannot be read, fails open (`true`) so a live
/// consumer is never falsely suppressed.
fn flowsense_consumer_present(path: &Path) -> bool {
    let is_sock = fs::symlink_metadata(path)
        .map(|m| m.file_type().is_socket())
        .unwrap_or(false);
    if !is_sock {
        return false;
    }
    let Ok(proc_unix) = fs::read_to_string("/proc/net/unix") else {
        return true;
    };
    unix_socket_is_listening_in_proc(&proc_unix, path)
}

/// Zero-allocation ASCII case-insensitive substring check for `"drop"`.
fn contains_ascii_ignore_case_drop(s: &str) -> bool {
    s.as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"drop"))
}

/// Parse an explicit FE/GDM/CDM drop `key=value` token without allocating.
///
/// Distinguishes unrelated tokens (`None`), known drop keys with malformed
/// values (`Some(None)` — blocks the trailing-number fallback), and valid
/// drop counts (`Some(Some(n))`).
fn parse_explicit_fe_drop_kv(tok: &str) -> Option<Option<u64>> {
    let (key, val) = tok.split_once('=')?;
    match key {
        "rx_drops" | "tx_drops" | "rx_fc_drops" | "rx_rc_drops" | "rx_cpu_drop"
        | "rx_hwf_drop" | "rx_oq1_drop" => Some(val.parse::<u64>().ok()),
        _ => None,
    }
}

/// Update an optional baseline counter and return its non-negative delta.
/// Returns 0 on the first observation (baseline capture), when `cur` is `None`
/// (missing/unavailable debugfs), or when a counter resets to a smaller value.
fn baseline_delta_opt(prev: &mut Option<u64>, cur: Option<u64>) -> u64 {
    match cur {
        Some(c) => {
            let delta = prev.map_or(0, |p| c.saturating_sub(p));
            *prev = Some(c);
            delta
        }
        None => 0,
    }
}

/// Parse `/sys/kernel/debug/fe/stats` in a single zero-allocation pass.
///
/// AN7581 hardware note: `pse_port 7 cdm4 drops=` (`PSE_BASE+0x3c`,
/// `REG_PSE_PORT_DROP(7)`) tracks normal Wi-Fi traffic (~1:1) rather than true
/// drops, and `pse_port 10 cdm5 drops=` (`PSE_BASE+0x48`) is a static non-drop
/// value. Both are strictly excluded from `fe_drops` and AQM congestion checks;
/// only `cdm4 oq=<OQ>` is extracted from `pse_port` lines.
fn parse_fe_stats(text: &str) -> FeStatsSample {
    let mut drops = 0u64;
    let mut cdm4_oq = 0u64;

    for line in text.lines() {
        let mut tokens = line.split_whitespace();
        let Some(first) = tokens.next() else {
            continue;
        };
        if first == "pse_port" {
            let mut is_cdm4 = false;
            let mut oq: Option<u64> = None;
            for tok in tokens {
                if tok == "cdm4" {
                    is_cdm4 = true;
                } else if let Some(v) = tok.strip_prefix("oq=") {
                    if let Ok(n) = v.parse::<u64>() {
                        oq = Some(n);
                    }
                }
            }
            if is_cdm4 {
                if let Some(n) = oq {
                    cdm4_oq = n;
                }
            }
            continue;
        }

        let mut matched_explicit = false;
        let mut line_drops = 0u64;
        for tok in std::iter::once(first).chain(tokens) {
            if let Some(parsed) = parse_explicit_fe_drop_kv(tok) {
                matched_explicit = true;
                if let Some(n) = parsed {
                    line_drops = line_drops.saturating_add(n);
                }
            }
        }
        if matched_explicit {
            drops = drops.saturating_add(line_drops);
        } else if contains_ascii_ignore_case_drop(line) {
            if let Some(n) = line
                .split(|c: char| !c.is_ascii_digit())
                .filter(|s| !s.is_empty())
                .last()
                .and_then(|s| s.parse::<u64>().ok())
            {
                drops = drops.saturating_add(n);
            }
        }
    }

    FeStatsSample {
        fe_drops: drops,
        fe_drops_opt: Some(drops),
        cdm4_oq,
    }
}

/// Parse `/sys/kernel/debug/airoha_npu/telemetry` for real Wi-Fi TX/TXDONE
/// backpressure drop counters (`rro_drop[2]` = tx_ring_full, `rro_drop[9]` =
/// txdone_fwd_drops, `rro_drop[12]` = host_out_full).
fn parse_npu_telemetry_drops(text: &str) -> [Option<u64>; 3] {
    let mut out = [None; 3];
    for line in text.lines() {
        let t = line.trim();
        let (slot, rest) = if let Some(r) = t.strip_prefix("rro_drop[2]:") {
            (0, r)
        } else if let Some(r) = t.strip_prefix("rro_drop[9]:") {
            (1, r)
        } else if let Some(r) = t.strip_prefix("rro_drop[12]:") {
            (2, r)
        } else {
            continue;
        };
        if let Some(tok) = rest.split_whitespace().next() {
            if let Ok(n) = tok.parse::<u64>() {
                out[slot] = Some(n);
            }
        }
    }
    out
}

/// Parse `/sys/kernel/debug/ieee80211/phy0/mt76/token_info` for in-flight SW
/// token count (`token_count: <N> / <POOL>`).
fn parse_mt76_token_count(text: &str) -> u64 {
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("token_count:") {
            if let Some(tok) = rest.split_whitespace().next() {
                if let Ok(n) = tok.parse::<u64>() {
                    return n;
                }
            }
        }
    }
    0
}

/// Parse `/sys/kernel/debug/fe/fe_err_radar` (`996-17`, SPI 49/64) and sum
/// `total_count=<N>` across `airoha_eth.fe_err` and `airoha_eth.pdma`.
fn parse_fe_err_radar_total(text: &str) -> Option<u64> {
    let mut matched = false;
    let mut total = 0u64;
    for line in text.lines() {
        let mut tokens = line.split_whitespace();
        let Some(name) = tokens.next() else {
            continue;
        };
        if name != "airoha_eth.fe_err" && name != "airoha_eth.pdma" {
            continue;
        }
        for tok in tokens {
            if let Some(val) = tok.strip_prefix("total_count=") {
                if let Ok(n) = val.parse::<u64>() {
                    total = total.saturating_add(n);
                    matched = true;
                }
            }
        }
    }
    matched.then_some(total)
}

impl AiQosController {
    pub fn new(cfg: AiQosConfig) -> Result<Self, String> {
        let nodes = load_or_builtin_forest(&cfg.tree_conf_path)?;
        let engine = MicroMlEngine::new(nodes)?;
        // In dry_run mode, set XR_AIQOS_F_DRY_RUN so TC-BPF executes real
        // classification & host_stats telemetry while strictly skipping DSCP
        // rewrites and host_chan priority mutation. `ai_qos_gate` is strictly
        // orthogonal so gate_pkts holding and watchdog fail-open can be
        // observed in dry_run mode when enabled.
        let mut flags = if cfg.dry_run {
            XR_AIQOS_F_DRY_RUN
        } else {
            XR_AIQOS_F_ENABLE_DSCP | XR_AIQOS_F_ENABLE_HOST_CHAN
        };
        if cfg.ai_qos_gate {
            flags |= XR_AIQOS_F_ENABLE_GATE;
        }
        if !flowsense_consumer_present(&cfg.flowsense_sock_path) {
            flags |= XR_AIQOS_F_SUPPRESS_RINGBUF;
        }
        let lan = detect_lan_subnet("/var/run/xr-ai-qos/lan.conf", "/etc/config/network");
        let gate_pkts = lan.gate_pkts.unwrap_or(XR_AIQOS_DEFAULT_GATE_PKTS);
        let bpf_cfg = XrAiqosCfg {
            version: XR_AIQOS_CFG_VERSION,
            flags,
            gate_pkts,
            watchdog_ms: 10_000,
            heartbeat_ns: 0,
            htb_major: 1,
            lan_v6_prefix_len: lan.lan_v6_prefix_len,
            lan_net: lan.lan_net,
            lan_mask: lan.lan_mask,
            lan_v6_prefix: lan.lan_v6_prefix,
        };
        Ok(Self {
            cfg,
            bpf_cfg,
            aqm: NpuAqmBackend::default(),
            engine,
            hosts: BTreeMap::new(),
            used_chans: BTreeMap::new(),
            reweighted_flows: BTreeMap::new(),
            reweight_miss: BTreeMap::new(),
            tick_count: 0,
            ppe_reweights: 0,
            ppe_reweight_misses: 0,
            ppe_reweight_suppressed: 0,
            ppe_waterline: AIROHA_PPE_WATERLINE_OK,
            ppe_sram_util_permille: 0,
            ppe_health_supported: true,
            ppe_resilient_fallbacks: 0,
            last_health_poll_tick: 0,
            fe_err_radar_truncated: 0,
            ppe_migrations: 0,
            qdma_updates: 0,
            last_fe_drops: None,
            last_fe_err_radar_total: None,
            fe_err_radar_events: 0,
            last_npu_drop_slots: [None; 3],
            last_status_write_tick: 0,
            last_ack_sp_rate: None,
            last_main_rate: None,
            model_uploaded: false,
            htb_ready: false,
            last_map_gen: 0,
        })
    }

    fn record_reweight_miss(
        &mut self,
        key: XrFlowTupleKey,
        spec: (u8, u8, u8),
        last_seen_ns: u64,
    ) {
        self.ppe_reweight_misses = self.ppe_reweight_misses.saturating_add(1);
        let streak = match self.reweight_miss.get(&key) {
            Some(prev) if prev.last_spec == spec => prev.streak.saturating_add(1),
            _ => 1,
        };
        let backoff = ReweightMissState::backoff_ticks_for_streak(streak);
        self.reweight_miss.insert(
            key,
            ReweightMissState {
                until_tick: self.tick_count.saturating_add(backoff),
                streak,
                last_seen_ns,
                last_spec: spec,
            },
        );
    }

    fn record_reweight_err(
        &mut self,
        key: XrFlowTupleKey,
        spec: (u8, u8, u8),
        last_seen_ns: u64,
    ) {
        // Transient Genl transport failure: short 2-tick retry while preserving
        // any existing miss streak and idle-suppression fingerprint for the same
        // target policy so a transient error never resets a 120-tick ceiling.
        let retry_at = self.tick_count.saturating_add(REWEIGHT_ERR_BACKOFF_TICKS);
        let state = match self.reweight_miss.get(&key) {
            Some(prev) if prev.last_spec == spec => ReweightMissState {
                until_tick: prev.until_tick.max(retry_at),
                streak: prev.streak,
                last_seen_ns: last_seen_ns.max(prev.last_seen_ns),
                last_spec: spec,
            },
            _ => ReweightMissState {
                until_tick: retry_at,
                streak: 0,
                last_seen_ns,
                last_spec: spec,
            },
        };
        self.reweight_miss.insert(key, state);
    }

    fn prune_reweight_miss_if_oversized(&mut self) {
        if self.reweight_miss.len() <= REWEIGHT_MISS_MAX_ENTRIES {
            return;
        }
        let now_tick = self.tick_count;
        self.reweight_miss.retain(|_, st| st.until_tick > now_tick);
        while self.reweight_miss.len() > REWEIGHT_MISS_MAX_ENTRIES {
            let Some((&oldest_key, _)) = self
                .reweight_miss
                .iter()
                .min_by_key(|(_, st)| (st.until_tick, st.last_seen_ns))
            else {
                break;
            };
            self.reweight_miss.remove(&oldest_key);
        }
    }

    fn sync_ringbuf_suppress_flag(&mut self) {
        if flowsense_consumer_present(&self.cfg.flowsense_sock_path) {
            self.bpf_cfg.flags &= !XR_AIQOS_F_SUPPRESS_RINGBUF;
        } else {
            self.bpf_cfg.flags |= XR_AIQOS_F_SUPPRESS_RINGBUF;
        }
    }

    fn alloc_isolation_chan(&mut self, host: XrHostKey) -> Option<u8> {
        for ch in HTB_ISOLATION_FIRST_CHAN..=HTB_ISOLATION_LAST_CHAN {
            if !self.used_chans.contains_key(&ch) {
                self.used_chans.insert(ch, host);
                return Some(ch);
            }
        }
        None
    }

    fn release_isolation_chan(&mut self, ch: u8) {
        self.used_chans.remove(&ch);
    }

    /// Deterministic LRU/lightest-load eviction when all 21 isolation slots
    /// (`1:10..=1:30`) are occupied. Prefers the host with the highest
    /// `quiet_ticks`, breaking ties by lowest `last_bps`, then oldest
    /// `last_active_tick`, then smallest channel number.
    ///
    /// Evicts only if the victim is already quieting (`quiet_ticks > 0`) or
    /// carries strictly less traffic than `incoming_bps`, preventing slot
    /// thrashing when all 21 active bulkers are heavier than the newcomer.
    fn pick_eviction_victim(&self, incoming_bps: u64) -> Option<(u8, XrHostKey)> {
        let mut best: Option<(u8, XrHostKey, u32, u64, u64)> = None;
        for (&ch, &key) in &self.used_chans {
            let (quiet, bps, active_tick) = self
                .hosts
                .get(&key)
                .map(|h| (h.quiet_ticks, h.last_bps, h.last_active_tick))
                .unwrap_or((u32::MAX, 0, 0));
            if quiet == 0 && bps >= incoming_bps {
                continue;
            }
            let replace = match best {
                None => true,
                Some((best_ch, _, best_quiet, best_bps, best_tick)) => {
                    (quiet > best_quiet)
                        || (quiet == best_quiet && bps < best_bps)
                        || (quiet == best_quiet && bps == best_bps && active_tick < best_tick)
                        || (quiet == best_quiet
                            && bps == best_bps
                            && active_tick == best_tick
                            && ch < best_ch)
                }
            };
            if replace {
                best = Some((ch, key, quiet, bps, active_tick));
            }
        }
        best.map(|(ch, key, _, _, _)| (ch, key))
    }

    fn read_fe_stats(&self) -> FeStatsSample {
        let Ok(text) = fs::read_to_string(&self.cfg.fe_stats_path) else {
            return FeStatsSample::default();
        };
        parse_fe_stats(&text)
    }

    /// Read `/sys/kernel/debug/fe/fe_err_radar` strictly read-only, refusing
    /// symlinks and non-regular files, with a 64 KiB read cap against OOM
    /// (100% Fail-Open when absent).
    fn read_fe_err_radar_total(&mut self) -> Option<u64> {
        use std::io::Read;
        const MAX_RADAR_BYTES: u64 = 64 * 1024;
        let meta = fs::symlink_metadata(&self.cfg.fe_err_radar_path).ok()?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return None;
        }
        let file = fs::File::open(&self.cfg.fe_err_radar_path).ok()?;
        let mut buf = Vec::new();
        file.take(MAX_RADAR_BYTES + 1).read_to_end(&mut buf).ok()?;
        if buf.len() > MAX_RADAR_BYTES as usize {
            self.fe_err_radar_truncated = self.fe_err_radar_truncated.saturating_add(1);
            eprintln!(
                "xr-ai-qos: fe_err_radar exceeded {} bytes; ignoring truncated read",
                MAX_RADAR_BYTES
            );
            return None;
        }
        let text = String::from_utf8(buf).ok()?;
        parse_fe_err_radar_total(&text)
    }

    fn read_npu_telemetry_drops(&self) -> [Option<u64>; 3] {
        let Ok(text) = fs::read_to_string(&self.cfg.npu_telemetry_path) else {
            return [None; 3];
        };
        parse_npu_telemetry_drops(&text)
    }

    fn read_mt76_token_count(&self) -> u64 {
        let Ok(text) = fs::read_to_string(&self.cfg.mt76_token_info_path) else {
            return 0;
        };
        parse_mt76_token_count(&text)
    }

    /// Execute one 1 Hz control tick across BPF maps, PPE Genl, QDMA Netlink, and NPU MIB13.
    pub fn tick(
        &mut self,
        now_ns: u64,
        maps: &mut dyn BpfMapsBackend,
        ppe: &mut dyn PpeControlBackend,
        qdma: &mut dyn QdmaShaperBackend,
        npu: &mut dyn NpuTransport,
    ) -> Result<AiQosTickSummary, String> {
        self.tick_count += 1;

        if self.cfg.qdma_shaping && !self.htb_ready && !self.cfg.dry_run {
            if qdma.init_htb_tree(self.cfg.wan_up_mbit).is_ok() {
                self.htb_ready = true;
            }
        } else if self.cfg.qdma_shaping && !self.htb_ready && self.cfg.dry_run {
            let _ = qdma.init_htb_tree(self.cfg.wan_up_mbit);
            self.htb_ready = true;
        }

        // Refresh pinned BPF map handles once per tick and detect tc-bpf reload
        // (inode/generation change) so static model nodes and active host
        // isolation actions are re-pushed into the freshly created maps.
        maps.refresh();
        let map_gen = maps.map_generation();
        if map_gen != self.last_map_gen {
            self.last_map_gen = map_gen;
            self.model_uploaded = false;
            if !self.cfg.dry_run && maps.available() {
                for (&ch, &key) in &self.used_chans {
                    let act = XrHostAction {
                        wan_chan: ch,
                        flags: XR_HOST_ACT_F_HEAVY_BULKER | XR_HOST_ACT_F_DEMOTE_TO_BULK,
                        max_dscp: TrafficClass::BulkElephant.dscp(),
                        pad: 0,
                        reserved: [0; 3],
                    };
                    let _ = maps.set_host_action(&key, &act);
                }
            }
        }

        // Upload model nodes and feed heartbeat in both active and dry_run modes:
        // in dry_run mode, `XR_AIQOS_F_DRY_RUN` skips DSCP/priority/host_chan
        // rewrites while `XR_AIQOS_F_ENABLE_GATE` remains orthogonal (controlled
        // independently by `ai_qos_gate`) so delay-gate and watchdog fail-open
        // semantics are exercised identically.
        self.sync_ringbuf_suppress_flag();
        if maps.available() {
            if !self.model_uploaded && maps.upload_model_nodes(&self.engine.nodes).is_ok() {
                self.model_uploaded = true;
            }
            let _ = heartbeat_tick(maps, &mut self.bpf_cfg);
        } else {
            self.bpf_cfg.heartbeat_ns = now_ns;
        }

        let metrics = maps.read_flow_metrics().unwrap_or_default();
        let host_stats: Vec<(XrHostKey, XrHostStats)> =
            maps.list_host_stats().unwrap_or_default();
        let active_hosts = host_stats.len();

        // Read-only SPI 49/64 hardware error radar (996-17, Fail-Open on missing/symlink).
        let radar_cur = self.read_fe_err_radar_total();
        let radar_delta = baseline_delta_opt(&mut self.last_fe_err_radar_total, radar_cur);
        self.fe_err_radar_events = self.fe_err_radar_events.saturating_add(radar_delta);
        let radar_holdback = radar_delta > 0;

        // Detect heavy bulkers and manage 21-slot isolated WAN channels (1:10..=1:30).
        let any_realtime = host_stats.iter().any(|(_, st)| {
            st.class_flows[TrafficClass::RealtimeGamingVoip as usize] > 0
                || st.class_flows[TrafficClass::InteractiveControl as usize] > 0
                || st.class_flows[TrafficClass::InteractiveProxy as usize] > 0
        });

        let mut to_isolate: Vec<(XrHostKey, u64)> = Vec::new();
        let mut to_release: Vec<(XrHostKey, u8)> = Vec::new();

        let mut seen_keys = std::collections::BTreeSet::new();
        for (key, st) in &host_stats {
            seen_keys.insert(*key);
            let rec = self.hosts.entry(*key).or_insert(TrackedHost {
                prev_bytes: st.total_bytes,
                prev_ns: now_ns,
                last_bps: 0,
                last_active_tick: self.tick_count,
                isolated_chan: None,
                quiet_ticks: 0,
            });
            let dt_ns = now_ns.saturating_sub(rec.prev_ns).max(1_000_000_000);
            let dbytes = st.total_bytes.saturating_sub(rec.prev_bytes);
            let bps = dbytes.saturating_mul(1_000_000_000) / dt_ns;
            rec.prev_bytes = st.total_bytes;
            rec.prev_ns = now_ns;
            rec.last_bps = bps;

            let bulk_flows = st.class_flows[TrafficClass::BulkElephant as usize];
            let is_bulker = bulk_flows > 0 && bps >= self.cfg.bulker_bytes_per_sec;
            if is_bulker {
                rec.quiet_ticks = 0;
                rec.last_active_tick = self.tick_count;
                if rec.isolated_chan.is_none() {
                    to_isolate.push((*key, bps));
                }
            } else if let Some(ch) = rec.isolated_chan {
                rec.quiet_ticks += 1;
                if rec.quiet_ticks >= 3 {
                    to_release.push((*key, ch));
                }
            }
        }
        // Reclaim channels and prune stale entries for hosts evicted from the 256-entry LRU stats map.
        let mut to_prune: Vec<XrHostKey> = Vec::new();
        for (&key, rec) in &mut self.hosts {
            if !seen_keys.contains(&key) {
                rec.quiet_ticks += 1;
                if let Some(ch) = rec.isolated_chan {
                    if rec.quiet_ticks >= 3 {
                        to_release.push((key, ch));
                        to_prune.push(key);
                    }
                } else if rec.quiet_ticks >= 3 {
                    to_prune.push(key);
                }
            }
        }

        // Release quiet bulkers FIRST so freed slots are immediately reusable without eviction.
        for (key, ch) in to_release {
            if let Some(rec) = self.hosts.get_mut(&key) {
                rec.isolated_chan = None;
                rec.quiet_ticks = 0;
            }
            self.release_isolation_chan(ch);
            if maps.available() && !self.cfg.dry_run {
                let _ = maps.delete_host_action(&key);
            }
            if self.cfg.ppe_genl {
                let req = AirohaPpeMigrateHostReq::for_host(
                    &key,
                    HTB_MAIN_WAN_CHAN,
                    PPE_EGRESS_WAN_QDMA1,
                    64,
                );
                if matches!(ppe.migrate_host(&req), Ok(r) if r.applied > 0) {
                    self.ppe_migrations += 1;
                }
            }
            if self.cfg.qdma_shaping && self.htb_ready {
                let b = compute_trtcm_dual_queue_budget(self.cfg.wan_up_mbit, self.used_chans.len());
                let restore = if radar_holdback {
                    b.per_host_pir_mbit()
                } else {
                    b.effective_wan_up_mbit
                };
                if qdma.update_channel_rate(ch, restore, restore).is_ok() {
                    self.qdma_updates += 1;
                }
            }
        }

        // Apply isolation for newly detected heavy bulkers (heaviest first when pool is full).
        to_isolate.sort_by(|a, b| b.1.cmp(&a.1));
        for (key, bps) in to_isolate {
            let assigned = if let Some(ch) = self.alloc_isolation_chan(key) {
                Some(ch)
            } else if let Some((victim_ch, victim_key)) = self.pick_eviction_victim(bps) {
                // Two-phase eviction (zero channel aliasing): return the evicted
                // victim to HTB_MAIN_WAN_CHAN (1:2) via in-place airoha_ppe Genl
                // CMD_MIGRATE_HOST BEFORE mutating host_chan_map or reusing victim_ch.
                // If PPE migration returns Err, abort this eviction and retry next tick.
                let migrated_ok = if self.cfg.ppe_genl {
                    let vreq = AirohaPpeMigrateHostReq::for_host(
                        &victim_key,
                        HTB_MAIN_WAN_CHAN,
                        PPE_EGRESS_WAN_QDMA1,
                        64,
                    );
                    match ppe.migrate_host(&vreq) {
                        Ok(r) if r.applied > 0 => {
                            self.ppe_migrations += 1;
                            true
                        }
                        Ok(_) | Err(_) => false,
                    }
                } else {
                    true
                };
                if migrated_ok {
                    if let Some(vrec) = self.hosts.get_mut(&victim_key) {
                        vrec.isolated_chan = None;
                        vrec.quiet_ticks = 0;
                    }
                    if maps.available() && !self.cfg.dry_run {
                        let _ = maps.delete_host_action(&victim_key);
                    }
                    self.used_chans.insert(victim_ch, key);
                    Some(victim_ch)
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(ch) = assigned {
                if let Some(rec) = self.hosts.get_mut(&key) {
                    rec.isolated_chan = Some(ch);
                }
                let act = XrHostAction {
                    wan_chan: ch,
                    flags: XR_HOST_ACT_F_HEAVY_BULKER | XR_HOST_ACT_F_DEMOTE_TO_BULK,
                    max_dscp: TrafficClass::BulkElephant.dscp(),
                    pad: 0,
                    reserved: [0; 3],
                };
                if maps.available() && !self.cfg.dry_run {
                    let _ = maps.set_host_action(&key, &act);
                }
                if self.cfg.ppe_genl {
                    let req = AirohaPpeMigrateHostReq::for_host(&key, ch, PPE_EGRESS_WAN_QDMA1, 64);
                    // CMD_MIGRATE_HOST has no per-request match bitmap
                    // (matched_mask is always 0); `applied` counts migrated
                    // entries and `missed` counts deferred ones, so only a
                    // reply with at least one migrated entry counts.
                    if matches!(ppe.migrate_host(&req), Ok(r) if r.applied > 0) {
                        self.ppe_migrations += 1;
                    }
                }
                if self.cfg.qdma_shaping && self.htb_ready {
                    let b = compute_trtcm_dual_queue_budget(
                        self.cfg.wan_up_mbit,
                        self.used_chans.len(),
                    );
                    let cir = b.per_host_cir_mbit();
                    let pir = if any_realtime || radar_holdback {
                        b.per_host_pir_mbit()
                    } else {
                        b.effective_wan_up_mbit
                    };
                    if qdma.update_channel_rate(ch, cir, pir).is_ok() {
                        self.qdma_updates += 1;
                    }
                }
            }
        }

        // Maintain TRTCM dual-queue budgets for TCP ACK SP fast lane (1:3) and
        // default main channel (1:2) via zero-fork RTM_NEWTCLASS when changed.
        let trtcm_budget =
            compute_trtcm_dual_queue_budget(self.cfg.wan_up_mbit, self.used_chans.len());
        if self.cfg.qdma_shaping && self.htb_ready {
            let want_ack = (trtcm_budget.ack_sp_cir_mbit(), trtcm_budget.ack_sp_pir_mbit());
            let allow_ack = match self.last_ack_sp_rate {
                None => true,
                Some(prev) => {
                    prev != want_ack
                        && (!radar_holdback || (want_ack.0 <= prev.0 && want_ack.1 <= prev.1))
                }
            };
            if allow_ack && qdma.update_channel_rate(HTB_ACK_SP_CHAN, want_ack.0, want_ack.1).is_ok() {
                self.last_ack_sp_rate = Some(want_ack);
                self.qdma_updates += 1;
            }
            let want_main = (trtcm_budget.main_cir_mbit(), trtcm_budget.main_pir_mbit());
            let allow_main = match self.last_main_rate {
                None => true,
                Some(prev) => {
                    prev != want_main
                        && (!radar_holdback || (want_main.0 <= prev.0 && want_main.1 <= prev.1))
                }
            };
            if allow_main
                && qdma
                    .update_channel_rate(HTB_MAIN_WAN_CHAN, want_main.0, want_main.1)
                    .is_ok()
            {
                self.last_main_rate = Some(want_main);
                self.qdma_updates += 1;
            }
        }

        for key in to_prune {
            self.hosts.remove(&key);
        }

        // Batched live PPE flow reweight (`992-60` CMD_REWEIGHT_BATCH) for newly classified
        // or re-classified flows observed in `xr_flow_stats` (waterline-throttled <= 32/16/8 reqs/tick).
        if self.cfg.ppe_genl
            && self.ppe_health_supported
            && (self.tick_count == 1
                || self.tick_count.saturating_sub(self.last_health_poll_tick)
                    >= HEALTH_POLL_INTERVAL_TICKS)
        {
            self.last_health_poll_tick = self.tick_count;
            match ppe.get_health() {
                Ok(h) => {
                    let (util_pm, computed_wl) =
                        AirohaPpeHealthStats::compute_waterline(h.bnd_total, h.sram_entries);
                    self.ppe_sram_util_permille = util_pm;
                    self.ppe_waterline = h
                        .waterline_state
                        .max(computed_wl)
                        .min(AIROHA_PPE_WATERLINE_CRIT);
                }
                Err(e) if e.contains("unsupported") => {
                    self.ppe_health_supported = false;
                    self.ppe_waterline = AIROHA_PPE_WATERLINE_OK;
                }
                Err(_) => {}
            }
        }
        let batch_cap = match self.ppe_waterline {
            AIROHA_PPE_WATERLINE_OK => PPE_BATCH_CAP_OK,
            AIROHA_PPE_WATERLINE_WARN => PPE_BATCH_CAP_WARN,
            _ => PPE_BATCH_CAP_CRIT,
        };
        let crit_only = self.ppe_waterline >= AIROHA_PPE_WATERLINE_CRIT;
        if self.cfg.ppe_genl && maps.available() {
            let flows = maps
                .list_classified_flows(AIROHA_PPE_MAX_REWEIGHT_BATCH * 2)
                .unwrap_or_default();
            // Up to `batch_cap` (32/16/8 by PPE health waterline) flows are submitted
            // via `reweight_batch_resilient` per tick; each flow gets an authoritative
            // Matched/Missed/Failed/RateLimited outcome so a permanently-unbound or
            // malformed flow cannot starve healthy flows in the same batch.
            let mut batch: Vec<AirohaPpeReweightReq> = Vec::new();
            let mut pending_marks: Vec<(XrFlowTupleKey, (u8, u8, u8), u64)> = Vec::new();
            let mut sent = 0usize;
            for flow in flows {
                if sent >= batch_cap {
                    break;
                }
                let cls = TrafficClass::from_id(flow.cls_id).unwrap_or(TrafficClass::DefaultMixed);
                if crit_only
                    && !matches!(
                        cls,
                        TrafficClass::RealtimeGamingVoip
                            | TrafficClass::InteractiveControl
                            | TrafficClass::InteractiveProxy
                    )
                {
                    continue;
                }
                let qid = cls.qid();
                let dscp = if flow.cls_dscp <= 63 {
                    flow.cls_dscp
                } else {
                    cls.dscp().min(63)
                };
                let s_host = XrHostKey { family: flow.key.family, pad: [0; 3], ip: flow.key.saddr };
                let d_host = XrHostKey { family: flow.key.family, pad: [0; 3], ip: flow.key.daddr };
                let isolated_ch = self
                    .hosts
                    .get(&s_host)
                    .and_then(|h| h.isolated_chan)
                    .or_else(|| self.hosts.get(&d_host).and_then(|h| h.isolated_chan));
                let target_ch = isolated_ch.unwrap_or(0);
                // Kernel 996-02 Guardrail 4 / 996-07 preserve lower 2 ECN bits when F_SET_DSCP is set.
                let set_dscp = !self.cfg.dry_run && self.cfg.ppe_dscp_remark && dscp <= 63;
                let cached_dscp = if set_dscp { dscp } else { 0xff };
                let target_spec = (qid, target_ch, cached_dscp);
                if let Some(&(prev_qid, prev_ch, prev_dscp, _)) = self.reweighted_flows.get(&flow.key) {
                    if prev_qid == qid && prev_ch == target_ch && prev_dscp == cached_dscp {
                        continue;
                    }
                }
                if let Some(&miss) = self.reweight_miss.get(&flow.key) {
                    if target_spec != miss.last_spec {
                        // Target policy transitioned (class/DSCP/host-channel changed):
                        // immediately clear backoff and resubmit on this tick.
                        self.reweight_miss.remove(&flow.key);
                    } else if miss.streak > 0 && flow.last_seen_ns == miss.last_seen_ns {
                        // Idle suppression (CANON-044): zero new packets observed since
                        // the previous miss with identical policy -> skip Genl batch to
                        // avoid redundant 16K PPE FoE full-table scans.
                        self.ppe_reweight_suppressed =
                            self.ppe_reweight_suppressed.saturating_add(1);
                        continue;
                    } else if self.tick_count < miss.until_tick {
                        // Active flow still inside its bounded exponential backoff window.
                        self.ppe_reweight_suppressed =
                            self.ppe_reweight_suppressed.saturating_add(1);
                        continue;
                    }
                }
                let mut flags = AIROHA_PPE_RW_F_BIDIR | AIROHA_PPE_RW_F_INCLUDE_PENDING;
                if target_ch != 0 {
                    flags |= AIROHA_PPE_RW_F_SET_CHAN;
                }
                if set_dscp {
                    flags |= AIROHA_PPE_RW_F_SET_DSCP;
                }
                batch.push(AirohaPpeReweightReq {
                    family: flow.key.family,
                    proto: flow.key.proto,
                    qid,
                    chan: target_ch,
                    dscp,
                    pad0: 0,
                    flags,
                    sport: flow.key.sport,
                    dport: flow.key.dport,
                    reserved0: 0,
                    saddr: flow.key.saddr,
                    daddr: flow.key.daddr,
                    reserved1: [0; 4],
                });
                pending_marks.push((flow.key, target_spec, flow.last_seen_ns));
                sent += 1;
            }
            if !batch.is_empty() {
                // `pending_marks` is aligned 1:1 with `batch` (one request per
                // flow).  Consume them pairwise so every flow gets its own
                // applied/missed verdict.
                let marked: Vec<(AirohaPpeReweightReq, XrFlowTupleKey, (u8, u8, u8), u64)> = batch
                    .into_iter()
                    .enumerate()
                    .map(|(i, req)| {
                        let (k, spec, last_seen_ns) = pending_marks[i];
                        (req, k, spec, last_seen_ns)
                    })
                    .collect();
                // One batched Genl request per tick (<= 32 entries) instead of
                // 32 single-entry requests: each request makes the kernel walk
                // the whole flow table, so per-flow submission would multiply
                // the cost of a 16K-entry table by 32.  The kernel reports a
                // `matched_mask` bit per request index, so each flow still
                // gets its own verdict: bit set -> cached as reweighted;
                // bit clear -> bounded exponential backoff (5->15->45->120 ticks)
                // + idle zero-packet suppression.
                let reqs: Vec<AirohaPpeReweightReq> =
                    marked.iter().map(|(r, _, _, _)| *r).collect();
                match reweight_batch_resilient(ppe, &reqs) {
                    Ok(res) => {
                        self.ppe_reweights =
                            self.ppe_reweights.saturating_add(res.applied as u64);
                        self.ppe_resilient_fallbacks = self
                            .ppe_resilient_fallbacks
                            .saturating_add(res.fallback_singles as u64);
                        for ((_req, k, spec, last_seen_ns), outcome) in
                            marked.iter().zip(res.per_req.iter().copied())
                        {
                            match outcome {
                                PpeReqOutcome::Matched => {
                                    self.reweighted_flows
                                        .insert(*k, (spec.0, spec.1, spec.2, self.tick_count));
                                    self.reweight_miss.remove(k);
                                }
                                PpeReqOutcome::Missed => {
                                    self.record_reweight_miss(*k, *spec, *last_seen_ns);
                                }
                                PpeReqOutcome::Failed | PpeReqOutcome::RateLimited => {
                                    self.record_reweight_err(*k, *spec, *last_seen_ns);
                                }
                            }
                        }
                    }
                    Err(_) => {
                        for (_req, k, spec, last_seen_ns) in &marked {
                            self.record_reweight_err(*k, *spec, *last_seen_ns);
                        }
                    }
                }
            }
            if self.reweighted_flows.len() > 2048 {
                let cutoff = self.tick_count.saturating_sub(120);
                self.reweighted_flows.retain(|_, (_, _, _, t)| *t >= cutoff);
            }
            self.prune_reweight_miss_if_oversized();
        }

        // NPU Wi-Fi downlink congestion check -> single-writer MIB13 AQM toggle.
        // Note: MIB24 is NPU_MIB_TUN_CAP (0xE401_FF10 on AN7581), NOT a queue depth,
        // and `pse_port 7 cdm4 drops` (`PSE_BASE+0x3c`) / `pse_port 10 cdm5 drops`
        // (`PSE_BASE+0x48`) are NOT real drop counters on AN7581 hardware.
        // Fuse zero-ABI debugfs signals with Option<u64> first-tick baselines:
        // 1. /sys/kernel/debug/fe/stats (single read/tick): cdm4 oq + real gdm/cdm drop deltas
        // 2. /sys/kernel/debug/airoha_npu/telemetry: rro_drop[2,9,12] deltas
        // 3. /sys/kernel/debug/ieee80211/phy0/mt76/token_info: SW in-flight token_count
        let fe_sample = self.read_fe_stats();
        let fe_drops = fe_sample.fe_drops;
        let fe_drop_delta = baseline_delta_opt(&mut self.last_fe_drops, fe_sample.fe_drops_opt);

        if self.cfg.npu_aqm_dynamic {
            let npu_slots = self.read_npu_telemetry_drops();
            let mut npu_drop_delta = 0u64;
            for (prev, cur) in self.last_npu_drop_slots.iter_mut().zip(npu_slots) {
                npu_drop_delta = npu_drop_delta.saturating_add(baseline_delta_opt(prev, cur));
            }
            let token_count = self.read_mt76_token_count();
            let wifi_congested = fe_sample.cdm4_oq >= self.cfg.wifi_cdm4_oq_thresh
                || fe_drop_delta > self.cfg.fe_drop_delta_thresh
                || npu_drop_delta > 0
                || token_count >= self.cfg.wifi_token_inflight_thresh;
            let _ = self.aqm.evaluate(npu, wifi_congested, now_ns, self.cfg.dry_run);
        }

        let summary = AiQosTickSummary {
            tick: self.tick_count,
            heartbeat_ns: self.bpf_cfg.heartbeat_ns,
            active_hosts,
            isolated_hosts: self.used_chans.len(),
            ppe_reweights: self.ppe_reweights,
            ppe_reweight_misses: self.ppe_reweight_misses,
            ppe_reweight_suppressed: self.ppe_reweight_suppressed,
            ppe_waterline: self.ppe_waterline,
            ppe_sram_util_permille: self.ppe_sram_util_permille,
            ppe_resilient_fallbacks: self.ppe_resilient_fallbacks,
            ppe_migrations: self.ppe_migrations,
            qdma_updates: self.qdma_updates,
            ppe_dscp_remark: self.cfg.ppe_dscp_remark,
            experimental_qos15: self.cfg.experimental_qos15,
            mib13: self.aqm.current_mib13,
            aqm_congested: self.aqm.congested,
            fe_drops,
            fe_err_radar_events: self.fe_err_radar_events,
            trtcm_ack_sp_cir_mbit: trtcm_budget.ack_sp_cir_mbit(),
            trtcm_main_cir_mbit: trtcm_budget.main_cir_mbit(),
            metrics,
        };

        // Atomically write status.json every 2 ticks (2 s at 1 Hz).
        if self.tick_count == 1 || self.tick_count - self.last_status_write_tick >= 2 {
            let _ = write_status_json_atomic(&self.cfg.status_path, &summary, &self.used_chans);
            self.last_status_write_tick = self.tick_count;
        }
        Ok(summary)
    }

    pub fn shutdown(&mut self, maps: &mut dyn BpfMapsBackend, qdma: &mut dyn QdmaShaperBackend) {
        // Immediately drop BPF delay-gate & flags (including XR_AIQOS_F_DRY_RUN
        // and XR_AIQOS_F_SUPPRESS_RINGBUF) for instant fail-open without waiting
        // for the 10 s watchdog, and so standalone xr1710g-flowsense runs unblocked.
        self.bpf_cfg.flags = 0;
        self.bpf_cfg.heartbeat_ns = 0;
        if maps.available() {
            let _ = maps.write_cfg(&self.bpf_cfg);
        }
        if self.htb_ready {
            let _ = qdma.teardown();
            self.htb_ready = false;
        }
    }

    /// Fail-open shutdown that also restores `MIB13_AQM_NORMAL` when live AQM
    /// exited in congested state (errors are ignored so shutdown never blocks).
    pub fn shutdown_with_npu(
        &mut self,
        maps: &mut dyn BpfMapsBackend,
        qdma: &mut dyn QdmaShaperBackend,
        npu: &mut dyn NpuTransport,
    ) {
        self.shutdown(maps, qdma);
        if !self.cfg.dry_run && self.cfg.npu_aqm_dynamic && self.aqm.congested {
            let mut desired_mibs = BTreeMap::new();
            desired_mibs.insert(13, MIB13_AQM_NORMAL);
            let plan = PolicyPlan { desired_mibs };
            if matches!(
                execute_policy_tx(npu, &plan),
                Ok(TxOutcome::Committed { .. } | TxOutcome::NoChange)
            ) {
                self.aqm.congested = false;
                self.aqm.current_mib13 = MIB13_AQM_NORMAL;
            }
        }
    }
}

/// Atomic status.json write (`write .<name>.<pid>.tmp` -> `rename`) so readers
/// never observe partial JSON, refusing symlink targets.
pub fn write_status_json_atomic(
    path: &Path,
    s: &AiQosTickSummary,
    isolated: &BTreeMap<u8, XrHostKey>,
) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to write status json through symlink {}",
                path.display()
            ));
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let hosts_json: Vec<String> = isolated
        .iter()
        .map(|(ch, k)| format!("{{\"chan\":{ch},\"ip\":\"{}\"}}", k.display_ip()))
        .collect();
    let body = format!(
        "{{\n  \"tick\": {},\n  \"heartbeat_ns\": {},\n  \"active_hosts\": {},\n  \"isolated_hosts\": {},\n  \"isolation_pool_cap\": {},\n  \"isolated\": [{}],\n  \"ppe_reweights\": {},\n  \"ppe_migrations\": {},\n  \"qdma_updates\": {},\n  \"trtcm_ack_sp_cir_mbit\": {},\n  \"trtcm_main_cir_mbit\": {},\n  \"mark_bit\": \"0x{:08x}\",\n  \"ppe_dscp_remark\": {},\n  \"experimental_qos15\": {},\n  \"mib13\": \"0x{:08x}\",\n  \"aqm_congested\": {},\n  \"fe_drops\": {},\n  \"fe_err_radar_events\": {},\n  \"bpf_metrics\": {{\n    \"pkts_seen\": {},\n    \"classified\": {},\n    \"dscp_rewrites\": {},\n    \"gated_held\": {},\n    \"failopen_bypass\": {},\n    \"rb_emitted\": {},\n    \"rb_drops\": {}\n  }},\n  \"ppe_reweight_misses\": {},\n  \"ppe_reweight_suppressed\": {},\n  \"ppe_waterline\": {},\n  \"ppe_sram_util_permille\": {},\n  \"ppe_resilient_fallbacks\": {}\n}}\n",
        s.tick,
        s.heartbeat_ns,
        s.active_hosts,
        s.isolated_hosts,
        HTB_ISOLATION_POOL_SIZE,
        hosts_json.join(","),
        s.ppe_reweights,
        s.ppe_migrations,
        s.qdma_updates,
        s.trtcm_ack_sp_cir_mbit,
        s.trtcm_main_cir_mbit,
        XR_AI_QOS_READY_MARK,
        s.ppe_dscp_remark,
        s.experimental_qos15,
        s.mib13,
        s.aqm_congested,
        s.fe_drops,
        s.fe_err_radar_events,
        s.metrics.pkts_seen,
        s.metrics.classified,
        s.metrics.dscp_rewrites,
        s.metrics.gated_held,
        s.metrics.failopen_bypass,
        s.metrics.rb_emitted,
        s.metrics.rb_drops,
        s.ppe_reweight_misses,
        s.ppe_reweight_suppressed,
        s.ppe_waterline,
        s.ppe_sram_util_permille,
        s.ppe_resilient_fallbacks,
    );
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("status.json");
    let seq = STATUS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(xr_sys::O_NOFOLLOW)
        .open(&tmp)
        .map_err(|e| format!("create temp {}: {e}", tmp.display()))?;
    if let Err(e) = file.write_all(body.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", tmp.display()));
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename {} -> {}: {e}", tmp.display(), path.display()));
    }
    Ok(())
}

struct TmpDirGuard(PathBuf);

impl Drop for TmpDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn run_self_test() -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SELFTEST_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SELFTEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!(
        "xr-aiqos-selftest-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("mkdir {}: {e}", tmp.display()))?;
    let _tmp_guard = TmpDirGuard(tmp.clone());
    let fe_stats_path = tmp.join("fe_stats");
    let fe_err_radar_path = tmp.join("fe_err_radar");
    let npu_telemetry_path = tmp.join("npu_telemetry");
    let mt76_token_info_path = tmp.join("token_info");

    // Seed realistic idle hardware debugfs snapshots (including boot-cumulative
    // `pse_port 10 cdm5 drops=544`) while MockTransport carries the real AN7581
    // `MIB24 = NPU_MIB_TUN_CAP = 0xE401_FF10`.
    let idle_fe_stats = concat!(
        "pse_port 7 cdm4 iq=2 oq=0 drops=0\n",
        "pse_port 10 cdm5 iq=0 oq=0 drops=544\n",
        "cdm1 tx=5353 rx_cpu=4242 rx_hwf=0 rx_cpu_drop=0 rx_hwf_drop=0\n",
        "cdm2 tx=184 rx_cpu=1332 rx_hwf=0 rx_cpu_drop=0 rx_hwf_drop=0\n",
        "cdm5 rx_oq1_drop=0\n",
        "gdm1 rx_drops=0\n",
        "gdm2 rx_drops=0\n",
        "gdm4 rx_drops=0\n",
    );
    let idle_telemetry = concat!(
        "rro_drop[2]: 0\n",
        "rro_drop[9]: 0\n",
        "rro_drop[12]: 0\n",
    );
    let idle_token_info = "  token_count:     0 / 16384 (SW in-flight / pool size)\n  wed_token_count: 0\n";
    fs::write(&fe_stats_path, idle_fe_stats).map_err(|e| format!("write fe_stats: {e}"))?;
    fs::write(&npu_telemetry_path, idle_telemetry)
        .map_err(|e| format!("write npu_telemetry: {e}"))?;
    fs::write(&mt76_token_info_path, idle_token_info)
        .map_err(|e| format!("write token_info: {e}"))?;

    let mut cfg = AiQosConfig::default();
    cfg.dry_run = false;
    cfg.status_path = tmp.join("status.json");
    cfg.flowsense_sock_path = tmp.join("flow.sock");
    cfg.fe_stats_path = fe_stats_path.clone();
    cfg.fe_err_radar_path = fe_err_radar_path;
    cfg.npu_telemetry_path = npu_telemetry_path.clone();
    cfg.mt76_token_info_path = mt76_token_info_path;
    let mut ctrl = AiQosController::new(cfg)?;
    let mut maps = MockBpfMaps::default();
    let mut ppe = MockPpeBackend::default();
    let mut qdma = MockQdmaBackend::default();
    let mut npu = MockTransport::new();
    // Mirror `npud.rs` startup transaction resetting MIB13 to pure ECN baseline.
    npu.set_mib(13, MIB13_AQM_NORMAL)?;

    let host = XrHostKey::from_ipv4_octets([192, 168, 1, 88]);
    maps.host_stats.insert(
        host,
        XrHostStats {
            total_bytes: 0,
            total_pkts: 100,
            active_flows: 2,
            class_flows: [0, 0, 0, 0, 0, 2],
            last_seen_ns: 1_000_000_000,
            reserved: 0,
        },
    );
    maps.classified_flows.push(XrClassifiedFlow {
        key: XrFlowTupleKey {
            family: crate::bpf_maps::AF_INET,
            proto: 17,
            pad: 0,
            saddr: host.ip,
            daddr: XrHostKey::from_ipv4_octets([1, 1, 1, 1]).ip,
            sport: 44444u16.to_be(),
            dport: 443u16.to_be(),
            ..Default::default()
        },
        cls_id: TrafficClass::InteractiveProxy as u8,
        cls_dscp: TrafficClass::InteractiveProxy.dscp(),
        last_seen_ns: 1_000_000_000,
    });
    // Tick 1 establishes baseline bytes & debugfs baselines; idle MIB24=0xE401_FF10
    // + boot cdm5 drops=544 MUST stay uncongested (MIB13=0xA501_0019).
    let s1 = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)?;
    if s1.mib13 != MIB13_AQM_NORMAL || s1.aqm_congested || npu.get_mib(13)? != MIB13_AQM_NORMAL {
        return Err("self-test failed: idle tick falsely triggered AQM congestion".into());
    }
    // Tick 2 injects 30 MB/s bulk burst (still idle Wi-Fi queues) -> isolates host,
    // keeps MIB13 pure ECN.
    maps.host_stats.get_mut(&host).unwrap().total_bytes = 30_000_000;
    let s2 = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)?;
    if s2.isolated_hosts != 1
        || ppe.reweights.is_empty()
        || ppe.migrations.len() != 1
        || !qdma.updates.iter().any(|(ch, _, _)| *ch == HTB_ACK_SP_CHAN)
        || !qdma.updates.iter().any(|(ch, _, _)| *ch == HTB_MAIN_WAN_CHAN)
        || !qdma.updates.iter().any(|(ch, _, _)| *ch == HTB_ISOLATION_FIRST_CHAN)
    {
        return Err("self-test failed: heavy bulker / flow reweight / TRTCM dual-queue was not executed across BPF/PPE/QDMA".into());
    }
    if !maps.host_actions.contains_key(&host) {
        return Err("self-test failed: xr_host_chan_map not populated".into());
    }
    if s2.mib13 != MIB13_AQM_NORMAL || s2.aqm_congested || npu.get_mib(13)? != MIB13_AQM_NORMAL {
        return Err("self-test failed: uncongested tick falsely set MIB13 congested".into());
    }
    // Tick 3 injects real Wi-Fi downlink congestion (cdm4 oq=128 + rro_drop[2] delta)
    // and writes status.json (every 2 ticks after tick 1).
    let congested_fe_stats = idle_fe_stats.replace("cdm4 iq=2 oq=0 drops=0", "cdm4 iq=2 oq=128 drops=0");
    fs::write(&fe_stats_path, congested_fe_stats).map_err(|e| format!("write fe_stats: {e}"))?;
    fs::write(&npu_telemetry_path, "rro_drop[2]: 5\nrro_drop[9]: 0\nrro_drop[12]: 0\n")
        .map_err(|e| format!("write npu_telemetry: {e}"))?;
    let s3 = ctrl.tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)?;
    if s3.mib13 != MIB13_AQM_CONGESTED
        || !s3.aqm_congested
        || npu.get_mib(13)? != MIB13_AQM_CONGESTED
    {
        return Err("self-test failed: MIB13 did not transition on real Wi-Fi congestion".into());
    }
    let status_txt = fs::read_to_string(&ctrl.cfg.status_path)
        .map_err(|e| format!("self-test status.json missing: {e}"))?;
    if !status_txt.contains("192.168.1.88") || !status_txt.contains("\"aqm_congested\": true") {
        return Err("self-test status.json missing isolated host IP or aqm_congested=true".into());
    }
    ctrl.shutdown(&mut maps, &mut qdma);
    if !qdma.torn_down || maps.cfg.flags != 0 {
        return Err("self-test failed: QDMA teardown or BPF fail-open did not run".into());
    }
    println!(
        "ai-qos self-test: PASS (bpf_nodes=64 isolated={} ppe_reweights={} ppe_migrations={} qdma_updates={} mib13=0x{:08x})",
        s3.isolated_hosts,
        ppe.reweights.len(),
        ppe.migrations.len(),
        qdma.updates.len(),
        s3.mib13
    );
    Ok(())
}

pub fn run_replay(path: &Path) -> Result<usize, String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut eng = MicroMlEngine::with_builtin();
    let mut counts = [0usize; 6];
    let mut total = 0usize;

    // Auto-detect raw 192 B binary `XrFlowEvent` stream via exact 4-byte magic vs NDJSON text.
    let is_binary = bytes.len() >= 192
        && bytes.len() % 192 == 0
        && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            == crate::bpf_maps::XR_FLOW_EVENT_MAGIC;
    if is_binary {
        for chunk in bytes.chunks_exact(192) {
            let ev = crate::bpf_maps::XrFlowEvent::from_bytes(chunk)?;
            let dec = eng.classify_event(&ev);
            counts[dec.class as usize] += 1;
            total += 1;
        }
    } else {
        let raw = String::from_utf8(bytes)
            .map_err(|e| format!("utf8 {}: {e}", path.display()))?;
        for line in raw.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let ev = parse_ndjson_event(t)?;
            let dec = eng.classify_event(&ev);
            counts[dec.class as usize] += 1;
            total += 1;
        }
    }
    println!(
        "ai-qos replay: events={total} GamingVoip={} Control={} Proxy={} Video={} Default={} Bulk={}",
        counts[0], counts[1], counts[2], counts[3], counts[4], counts[5]
    );
    Ok(total)
}

struct ShutdownGuard<'a> {
    ctrl: &'a mut AiQosController,
    maps: &'a mut dyn BpfMapsBackend,
    qdma: &'a mut dyn QdmaShaperBackend,
    npu: &'a mut dyn NpuTransport,
}

impl Drop for ShutdownGuard<'_> {
    fn drop(&mut self) {
        self.ctrl.shutdown_with_npu(self.maps, self.qdma, self.npu);
    }
}

/// Fused daemon loop called by `xr-box npud --ai-qos` or `xr-box ai-qos daemon`.
/// Installs SIGTERM/SIGINT handler + RAII `ShutdownGuard` so graceful or error
/// exit always restores default WAN `mq + fq_codel` and BPF fail-open.
pub fn run_daemon_with_transport(
    cfg: AiQosConfig,
    npu: &mut dyn NpuTransport,
    use_mock: bool,
    max_ticks: Option<u64>,
) -> Result<(), String> {
    xr_sys::install_term_handler();
    let mut ctrl = AiQosController::new(cfg.clone())?;
    // In dry_run mode (!use_mock), still open real LinuxBpfMaps so TC-BPF
    // receives XR_AIQOS_F_DRY_RUN + heartbeat_ns for live classification and
    // host_stats observation without mutating DSCP, PPE, or QDMA hardware.
    let mut maps: Box<dyn BpfMapsBackend> = if use_mock {
        Box::new(MockBpfMaps::default())
    } else {
        Box::new(LinuxBpfMaps::open(None))
    };
    let mut ppe: Box<dyn PpeControlBackend> = if use_mock || cfg.dry_run {
        Box::new(MockPpeBackend::default())
    } else {
        Box::new(PpeGenlBackend::new())
    };
    let mut qdma: Box<dyn QdmaShaperBackend> = if use_mock || cfg.dry_run {
        Box::new(MockQdmaBackend::default())
    } else {
        Box::new(QdmaNetlinkBackend::new(&cfg.wan_dev)?)
    };

    let guard = ShutdownGuard {
        ctrl: &mut ctrl,
        maps: &mut *maps,
        qdma: &mut *qdma,
        npu,
    };

    let limit = max_ticks.unwrap_or(u64::MAX);
    let mut loop_res: Result<(), String> = Ok(());
    for _ in 0..limit {
        if xr_sys::term_requested() {
            break;
        }
        let now = xr_sys::monotonic_ns().unwrap_or(0);
        if let Err(e) = guard
            .ctrl
            .tick(now, guard.maps, &mut *ppe, guard.qdma, guard.npu)
        {
            loop_res = Err(e);
            break;
        }
        if max_ticks.is_some() {
            continue;
        }
        for _ in 0..10 {
            if xr_sys::term_requested() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    drop(guard);
    loop_res
}

pub fn run(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let mut cfg = AiQosConfig::default();
    let mut use_mock = false;
    let mut max_ticks: Option<u64> = None;
    let mut replay_file: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => cfg.dry_run = true,
            "--live" => cfg.dry_run = false,
            "--mock-transport" => use_mock = true,
            "--ai-qos-gate" | "--gate" => cfg.ai_qos_gate = true,
            "--no-ppe-genl" => cfg.ppe_genl = false,
            "--ppe-dscp-remark" => cfg.ppe_dscp_remark = true,
            "--no-ppe-dscp-remark" => cfg.ppe_dscp_remark = false,
            "--no-experimental-qos15" => cfg.experimental_qos15 = false,
            "--no-qdma-shaping" => cfg.qdma_shaping = false,
            "--no-npu-aqm" => cfg.npu_aqm_dynamic = false,
            "--wan-dev" | "--wan" => {
                i += 1;
                let dev = args.get(i).ok_or("--wan-dev requires ifname")?;
                if !valid_ifname(dev) {
                    return Err(format!("invalid --wan-dev '{dev}'"));
                }
                cfg.wan_dev = dev.clone();
            }
            "--wan-up-mbit" => {
                i += 1;
                cfg.wan_up_mbit = parse_u32(args.get(i).ok_or("--wan-up-mbit requires u32")?)?;
            }
            "--wan-down-mbit" => {
                i += 1;
                cfg.wan_down_mbit = parse_u32(args.get(i).ok_or("--wan-down-mbit requires u32")?)?;
            }
            "--tree-conf" => {
                i += 1;
                cfg.tree_conf_path = PathBuf::from(args.get(i).ok_or("--tree-conf requires path")?);
            }
            "--status-file" => {
                i += 1;
                cfg.status_path = PathBuf::from(args.get(i).ok_or("--status-file requires path")?);
            }
            "--ticks" => {
                i += 1;
                max_ticks = Some(parse_u32(args.get(i).ok_or("--ticks requires N")?)? as u64);
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box ai-qos <daemon|status|replay FILE|self-test> [--dry-run|--live] [--mock-transport] [--wan-dev IF] [--wan-up-mbit N] [--wan-down-mbit N] [--ai-qos-gate] [--ppe-dscp-remark|--no-ppe-dscp-remark] [--no-experimental-qos15] [--tree-conf PATH] [--status-file PATH] [--ticks N]"
                );
                return Ok(());
            }
            other if sub == "replay" && replay_file.is_none() => {
                replay_file = Some(other.to_string());
            }
            other => return Err(format!("unknown ai-qos option: {other}")),
        }
        i += 1;
    }

    match sub {
        "self-test" => run_self_test(),
        "status" => {
            match fs::read_to_string(&cfg.status_path) {
                Ok(txt) => {
                    print!("{txt}");
                    Ok(())
                }
                Err(e) => Err(format!("status unavailable ({}): {e}", cfg.status_path.display())),
            }
        }
        "replay" => {
            let file = replay_file.ok_or("ai-qos replay requires <ndjson-file>")?;
            let _ = run_replay(Path::new(&file))?;
            Ok(())
        }
        "daemon" => {
            let mut transport: Box<dyn NpuTransport> = if use_mock {
                Box::new(MockTransport::new())
            } else {
                Box::new(DeviceTransport::new(None, 1))
            };
            run_daemon_with_transport(cfg, &mut *transport, use_mock, max_ticks)
        }
        "-h" | "--help" => {
            println!("Usage: xr-box ai-qos <daemon|status|replay FILE|self-test> [options]");
            Ok(())
        }
        other => Err(format!("unknown ai-qos command: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_dir(prefix: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()))
    }

    #[test]
    fn ai_qos_self_test_end_to_end_passes() {
        run_self_test().unwrap();
    }

    #[test]
    fn npu_aqm_enforces_cooldown_and_rolls_back_on_unhealthy_probe() {
        let mut aqm = NpuAqmBackend::default();
        let mut npu = MockTransport::new();
        npu.set_mib(13, MIB13_AQM_NORMAL).unwrap();

        // Transition to congested succeeds.
        assert!(aqm.evaluate(&mut npu, true, 10_000_000_000, false).unwrap());
        assert_eq!(npu.get_mib(13).unwrap(), MIB13_AQM_CONGESTED);

        // Within 10 s cooldown -> ignored (anti-oscillation).
        assert!(!aqm.evaluate(&mut npu, false, 15_000_000_000, false).unwrap());
        assert_eq!(npu.get_mib(13).unwrap(), MIB13_AQM_CONGESTED);

        // After cooldown with failing health probe -> auto-rollback!
        npu.fail_next_health_probe = true;
        assert!(aqm.evaluate(&mut npu, false, 25_000_000_000, false).is_err());
        assert_eq!(npu.get_mib(13).unwrap(), MIB13_AQM_CONGESTED);
        assert_eq!(aqm.rollbacks, 1);
    }

    #[test]
    fn ai_qos_replay_reads_ndjson_file() {
        let tmp = std::env::temp_dir().join(format!("xr-replay-{}", std::process::id()));
        let body = concat!(
            "{\"proto\":\"udp\",\"saddr\":\"192.168.1.10\",\"daddr\":\"8.8.8.8\",\"sport\":40000,\"dport\":53,\"packets\":8,\"bytes\":700,\"len_min\":64,\"len_max\":120,\"len_hist\":[6,2,0,0],\"fwd_packets\":4,\"rev_packets\":4,\"fwd_bytes\":300,\"rev_bytes\":400}\n",
            "{\"proto\":\"tcp\",\"saddr\":\"192.168.1.20\",\"daddr\":\"93.184.216.34\",\"sport\":50000,\"dport\":443,\"packets\":2000,\"bytes\":2900000,\"len_min\":66,\"len_max\":1500,\"len_hist\":[1,0,0,15],\"fwd_packets\":1,\"rev_packets\":15,\"fwd_bytes\":66,\"rev_bytes\":22400,\"iat_sum_ns\":1500000}\n"
        );
        fs::write(&tmp, body).unwrap();
        let n = run_replay(&tmp).unwrap();
        assert_eq!(n, 2);
        let _ = fs::remove_file(&tmp);
    }

    /// Backend that reports a current-kernel reply with an all-zero matched
    /// bitmap (every request missed) and counts how many Genl batches were sent.
    #[derive(Default)]
    struct AllMissPpe {
        batches: usize,
        reqs: usize,
    }
    impl PpeControlBackend for AllMissPpe {
        fn reweight_batch(
            &mut self,
            reqs: &[AirohaPpeReweightReq],
        ) -> Result<crate::netlink_qos::PpeBatchResult, String> {
            self.batches += 1;
            self.reqs += reqs.len();
            Ok(crate::netlink_qos::PpeBatchResult {
                applied: 0,
                missed: reqs.len() as u32,
                matched_mask: 0,
                matched_present: true,
            })
        }
        fn migrate_host(
            &mut self,
            _req: &AirohaPpeMigrateHostReq,
        ) -> Result<crate::netlink_qos::PpeBatchResult, String> {
            Ok(crate::netlink_qos::PpeBatchResult::default())
        }
        fn get_stats(&mut self) -> Result<crate::netlink_qos::AirohaPpeReweightStats, String> {
            Ok(Default::default())
        }
    }

    #[test]
    fn all_miss_batch_uses_matched_present_and_does_not_fall_back_per_flow() {
        let tmp = unique_test_dir("xr-aiqos-allmiss");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = AllMissPpe::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();
        for i in 0..5u16 {
            maps.classified_flows.push(XrClassifiedFlow {
                key: XrFlowTupleKey {
                    family: crate::bpf_maps::AF_INET,
                    proto: 6,
                    pad: 0,
                    saddr: XrHostKey::from_ipv4_octets([192, 168, 1, 20 + i as u8]).ip,
                    daddr: XrHostKey::from_ipv4_octets([93, 184, 216, 34 + i as u8]).ip,
                    sport: (40000 + i).to_be(),
                    dport: 443u16.to_be(),
                    ..Default::default()
                },
                cls_id: TrafficClass::DefaultMixed as u8,
                cls_dscp: TrafficClass::DefaultMixed.dscp(),
                last_seen_ns: 1_000_000_000,
            });
        }
        let s1 = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        // Current kernel answered with MATCHED present: exactly one batch of 5,
        // no per-flow single-entry fallback.
        assert_eq!(ppe.batches, 1);
        assert_eq!(ppe.reqs, 5);
        assert!(ctrl.reweighted_flows.is_empty());
        assert_eq!(ctrl.reweight_miss.len(), 5);
        assert_eq!(s1.ppe_reweight_misses, 5);
        assert_eq!(s1.ppe_reweight_suppressed, 0);
        // Backed-off flows are skipped on the next tick and counted as suppressed.
        let s2 = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(ppe.batches, 1);
        assert_eq!(s2.ppe_reweight_misses, 5);
        assert_eq!(s2.ppe_reweight_suppressed, 5);
    }

    #[test]
    fn dry_run_sets_dry_run_flag_and_gate_pkts_16() {
        let tmp = std::env::temp_dir().join(format!("xr-aiqos-dryrun-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());
        // Case 1: dry_run=true + ai_qos_gate=true MUST preserve XR_AIQOS_F_ENABLE_GATE
        // orthogonally while keeping DSCP and HOST_CHAN disabled, and suppress
        // RingBuf emission when no flowsense consumer socket exists.
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = true;
        cfg.ai_qos_gate = true;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        assert_eq!(ctrl.bpf_cfg.gate_pkts, 16);
        assert_eq!(
            ctrl.bpf_cfg.flags,
            XR_AIQOS_F_DRY_RUN | XR_AIQOS_F_ENABLE_GATE | XR_AIQOS_F_SUPPRESS_RINGBUF
        );
        assert_eq!(ctrl.bpf_cfg.flags & XR_AIQOS_F_ENABLE_DSCP, 0);
        assert_eq!(ctrl.bpf_cfg.flags & XR_AIQOS_F_ENABLE_HOST_CHAN, 0);
        assert_ne!(ctrl.bpf_cfg.flags & XR_AIQOS_F_ENABLE_GATE, 0);

        // Case 2: dry_run=true + ai_qos_gate=false sets DRY_RUN (+ SUPPRESS_RINGBUF without socket).
        let mut cfg_nogate = AiQosConfig::default();
        cfg_nogate.dry_run = true;
        cfg_nogate.ai_qos_gate = false;
        cfg_nogate.flowsense_sock_path = tmp.join("flow.sock");
        let ctrl_nogate = AiQosController::new(cfg_nogate).unwrap();
        assert_eq!(
            ctrl_nogate.bpf_cfg.flags,
            XR_AIQOS_F_DRY_RUN | XR_AIQOS_F_SUPPRESS_RINGBUF
        );
        assert_eq!(ctrl_nogate.bpf_cfg.flags & XR_AIQOS_F_ENABLE_GATE, 0);

        let mut maps = MockBpfMaps::default();
        let host = XrHostKey::from_ipv4_octets([192, 168, 1, 77]);
        let mut st = XrHostStats::default();
        st.total_bytes = 50_000_000;
        st.class_flows[TrafficClass::BulkElephant as usize] = 4;
        maps.host_stats.insert(host, st);

        let mut ppe = AllMissPpe::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        // Tick 1: dry_run MUST upload model nodes and push DRY_RUN|ENABLE_GATE|SUPPRESS_RINGBUF
        // + heartbeat_ns, while keeping xr_host_chan_map completely untouched.
        let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(maps.model_upload_count, 1);
        assert_eq!(
            maps.cfg.flags,
            XR_AIQOS_F_DRY_RUN | XR_AIQOS_F_ENABLE_GATE | XR_AIQOS_F_SUPPRESS_RINGBUF
        );
        assert!(maps.cfg.heartbeat_ns > 0);
        assert_eq!(maps.heartbeat_updates, 1);
        assert!(maps.host_actions.is_empty());

        // Shutdown: dry_run MUST clear flags and heartbeat_ns in kernel map.
        ctrl.shutdown(&mut maps, &mut qdma);
        assert_eq!(maps.cfg.flags, 0);
        assert_eq!(maps.cfg.heartbeat_ns, 0);
    }

    #[test]
    fn map_generation_change_reuploads_model_and_resyncs_host_actions() {
        let tmp = std::env::temp_dir().join(format!("xr-aiqos-reload-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.bulker_bytes_per_sec = 1_000_000;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = AllMissPpe::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        let host = XrHostKey::from_ipv4_octets([192, 168, 1, 88]);
        let mut st = XrHostStats::default();
        st.total_bytes = 1_000_000;
        st.class_flows[TrafficClass::BulkElephant as usize] = 2;
        maps.host_stats.insert(host, st);

        // Tick 1: initial model upload and baseline host stats.
        let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(maps.model_upload_count, 1);

        // Tick 2: heavy bulk traffic triggers isolation into xr_host_chan_map.
        maps.host_stats.get_mut(&host).unwrap().total_bytes = 20_000_000;
        let _ = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(maps.model_upload_count, 1);
        assert!(maps.host_actions.contains_key(&host));

        // Simulate tc-bpf reload recreating pinned maps (all-zero arrays, bumped generation).
        maps.generation += 1;
        maps.nodes = [crate::bpf_maps::XrTreeNode::default(); crate::bpf_maps::XR_MODEL_NODE_COUNT];
        maps.host_actions.clear();

        // Tick 3: controller detects generation bump, re-uploads model and re-pushes active host action.
        maps.host_stats.get_mut(&host).unwrap().total_bytes = 40_000_000;
        let _ = ctrl.tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(maps.model_upload_count, 2);
        assert_eq!(maps.nodes, ctrl.engine.nodes);
        assert!(maps.host_actions.contains_key(&host));
    }

    #[test]
    fn lan_subnet_parsing_handles_conf_and_uci_fallback() {
        // Legacy lan_ip + lan_mask + lan_v6_prefix + gate_pkts in lan.conf
        let from_conf = parse_lan_conf_str(
            "gate_pkts=20\nlan_ip=192.168.10.1\nlan_mask=255.255.255.0\nlan_v6_prefix=2001:db8:abcd:1::/64\n",
        );
        assert_eq!(from_conf.lan_net, u32::from_ne_bytes([192, 168, 10, 0]));
        assert_eq!(from_conf.lan_mask, u32::from_ne_bytes([255, 255, 255, 0]));
        assert_eq!(from_conf.lan_v6_prefix_len, 64);
        assert_eq!(from_conf.gate_pkts, Some(20));

        // OpenWrt default CIDR format in lan.conf (including custom public LAN subnet + gate_pkts clamp)
        let from_cidr_conf = parse_lan_conf_str("gate_pkts=99\nlan_ip=198.51.100.1/24\n");
        assert_eq!(from_cidr_conf.lan_net, u32::from_ne_bytes([198, 51, 100, 0]));
        assert_eq!(from_cidr_conf.lan_mask, u32::from_ne_bytes([255, 255, 255, 0]));
        assert_eq!(from_cidr_conf.gate_pkts, Some(32));

        // OpenWrt default config_generate UCI format: `list ipaddr '192.168.1.1/24'` + `option ip6assign '60'`
        let from_default_uci = parse_uci_network_lan(
            "config interface 'lan'\n\toption proto 'static'\n\tlist ipaddr '192.168.1.1/24'\n\toption ip6assign '60'\n",
        );
        assert_eq!(from_default_uci.lan_net, u32::from_ne_bytes([192, 168, 1, 0]));
        assert_eq!(from_default_uci.lan_mask, u32::from_ne_bytes([255, 255, 255, 0]));
        assert_eq!(from_default_uci.lan_v6_prefix_len, 0); // ip6assign alone must not guess a prefix

        // Legacy UCI `option ipaddr` + `option netmask` + `option ip6prefix`
        let from_uci = parse_uci_network_lan(
            "config interface 'wan'\n\toption ipaddr '203.0.113.5'\n\n\
             config interface 'lan'\n\toption ipaddr '10.42.0.1'\n\toption netmask '255.255.0.0'\n\toption ip6prefix 'fd00:1234::/48'\n",
        );
        assert_eq!(from_uci.lan_net, u32::from_ne_bytes([10, 42, 0, 0]));
        assert_eq!(from_uci.lan_mask, u32::from_ne_bytes([255, 255, 0, 0]));
        assert_eq!(from_uci.lan_v6_prefix_len, 48);
    }

    #[test]
    fn idle_with_real_mib24_tun_cap_and_boot_cdm5_drops_stays_uncongested() {
        let tmp = std::env::temp_dir().join(format!("xr-aiqos-idle-mib24-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());
        let fe_path = tmp.join("fe_stats");
        let tel_path = tmp.join("telemetry");
        let tok_path = tmp.join("token_info");

        let real_idle_fe = concat!(
            "pse_port 7 cdm4 iq=2 oq=0 drops=0\n",
            "pse_port 10 cdm5 iq=0 oq=0 drops=544\n",
            "cdm1 tx=5353 rx_cpu=4242 rx_hwf=0 rx_cpu_drop=0 rx_hwf_drop=0\n",
            "cdm2 tx=184 rx_cpu=1332 rx_hwf=0 rx_cpu_drop=0 rx_hwf_drop=0\n",
            "cdm5 rx_oq1_drop=0\n",
            "gdm1 rx_drops=0\n",
            "gdm2 rx_drops=0\n",
            "gdm4 rx_drops=0\n",
        );
        let real_idle_tel = "rro_drop[2]: 0\nrro_drop[9]: 0\nrro_drop[12]: 0\n";
        let real_idle_tok = "  token_count:     0 / 16384 (SW in-flight / pool size)\n  wed_token_count: 0\n";
        fs::write(&fe_path, real_idle_fe).unwrap();
        fs::write(&tel_path, real_idle_tel).unwrap();
        fs::write(&tok_path, real_idle_tok).unwrap();

        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        cfg.fe_stats_path = fe_path;
        cfg.npu_telemetry_path = tel_path;
        cfg.mt76_token_info_path = tok_path;
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = MockPpeBackend::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();
        assert_eq!(npu.get_mib(24).unwrap(), 0xE401_FF10);
        npu.set_mib(13, MIB13_AQM_NORMAL).unwrap();

        for tick_idx in 1..=5u64 {
            let s = ctrl
                .tick(tick_idx * 1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
                .unwrap();
            assert_eq!(s.mib13, MIB13_AQM_NORMAL);
            assert!(!s.aqm_congested);
            assert_eq!(s.fe_drops, 0);
            assert_eq!(npu.get_mib(13).unwrap(), MIB13_AQM_NORMAL);
        }
        assert_eq!(ctrl.aqm.transitions, 0);
        let status_txt = fs::read_to_string(&ctrl.cfg.status_path).unwrap();
        assert!(status_txt.contains("\"mib13\": \"0xa5010019\""));
        assert!(status_txt.contains("\"aqm_congested\": false"));
        assert!(status_txt.contains("\"fe_drops\": 0"));
    }

    #[test]
    fn pse_port_cdm4_drops_spike_and_small_delta_never_trigger_congestion() {
        let tmp = std::env::temp_dir().join(format!("xr-aiqos-pse3c-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());
        let fe_path = tmp.join("fe_stats");
        let tel_path = tmp.join("telemetry");
        let tok_path = tmp.join("token_info");

        let mk_fe = |cdm4_drops: u64| {
            format!(
                "pse_port 7 cdm4 iq=2 oq=0 drops={cdm4_drops}\n\
                 pse_port 10 cdm5 iq=0 oq=0 drops=544\n\
                 cdm1 tx=5353 rx_cpu=4242 rx_hwf=0 rx_cpu_drop=0 rx_hwf_drop=0\n\
                 cdm2 tx=184 rx_cpu=1332 rx_hwf=0 rx_cpu_drop=0 rx_hwf_drop=0\n\
                 cdm5 rx_oq1_drop=0\n\
                 gdm1 rx_drops=0\n\
                 gdm2 rx_drops=0\n\
                 gdm4 rx_drops=0\n"
            )
        };
        fs::write(&fe_path, mk_fe(194)).unwrap();
        fs::write(&tel_path, "rro_drop[2]: 0\nrro_drop[9]: 0\nrro_drop[12]: 0\n").unwrap();
        fs::write(&tok_path, "  token_count:     0 / 16384 (SW in-flight / pool size)\n").unwrap();

        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        cfg.fe_stats_path = fe_path.clone();
        cfg.npu_telemetry_path = tel_path;
        cfg.mt76_token_info_path = tok_path;
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = MockPpeBackend::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();
        npu.set_mib(13, MIB13_AQM_NORMAL).unwrap();

        // Tick 1: baseline pse_port 7 cdm4 drops=194, pse_port 10 cdm5 drops=544.
        let s1 = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(s1.fe_drops, 0);
        assert_eq!(s1.mib13, MIB13_AQM_NORMAL);
        assert!(!s1.aqm_congested);

        // Tick 2: 0%-loss 5G iperf3 burst drives PSE_BASE+0x3c from 194 -> 627129 (+626,935).
        fs::write(&fe_path, mk_fe(627_129)).unwrap();
        let s2 = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(s2.fe_drops, 0);
        assert_eq!(s2.mib13, MIB13_AQM_NORMAL);
        assert!(!s2.aqm_congested);

        // Tick 3: idle 5G phone background +9 packets (627129 -> 627138).
        fs::write(&fe_path, mk_fe(627_138)).unwrap();
        let s3 = ctrl.tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(s3.fe_drops, 0);
        assert_eq!(s3.mib13, MIB13_AQM_NORMAL);
        assert!(!s3.aqm_congested);
        assert_eq!(ctrl.aqm.transitions, 0);
    }

    #[test]
    fn parse_fe_stats_handles_real_multifield_lines_and_fallback() {
        let sample = concat!(
            "pse_port 7 cdm4 iq=5 oq=12 drops=627129\n",
            "pse_port 10 cdm5 iq=0 oq=99 drops=544\n",
            "gdm1 rx_drops=10 tx_drops=2 rx_fc_drops=3 rx_rc_drops=4\n",
            "gdm2 rx_drops=5\n",
            "gdm4 rx_drops=0 tx_drops=1\n",
            "cdm1 tx=100 rx_cpu=90 rx_hwf=0 rx_cpu_drop=6 rx_hwf_drop=7\n",
            "cdm2 tx=50 rx_cpu=40 rx_hwf=0 rx_cpu_drop=0 rx_hwf_drop=0\n",
            "cdm5 rx_oq1_drop=8\n",
            "legacy_DMA_DROP: 11\n",
            "misc_packets_total 999\n",
            "pse_port 3 cdm1 iq=1 oq=4 drops=777\n",
        );
        let parsed = parse_fe_stats(sample);
        assert_eq!(parsed.cdm4_oq, 12);
        // 10+2+3+4 + 5 + 1 + 6+7 + 8 + 11 = 57 (all pse_port drops excluded)
        assert_eq!(parsed.fe_drops, 57);
        assert_eq!(parsed.fe_drops_opt, Some(57));
    }

    #[test]
    fn parse_fe_stats_malformed_explicit_drop_blocks_fallback() {
        assert_eq!(parse_fe_stats("gdm1 tx_pkts=100 rx_drops=N/A rx_errors=42\n").fe_drops, 0);
        assert_eq!(
            parse_fe_stats("gdm1 tx_pkts=100 rx_drops=N/A tx_drops=7 rx_errors=42\n").fe_drops,
            7
        );
    }

    #[test]
    fn unix_socket_is_listening_in_proc_parses_state_flags_and_exact_path() {
        let sock = Path::new("/var/run/flowsense-ringbuf/flow.sock");
        let header = "Num       RefCount Protocol Flags    Type St Inode Path\n";
        let listening = format!(
            "{header}0000000000000000: 00000002 00000000 00010000 0001 01 12345 /var/run/flowsense-ringbuf/flow.sock\n"
        );
        assert!(unix_socket_is_listening_in_proc(&listening, sock));

        let connected_only = format!(
            "{header}0000000000000000: 00000003 00000000 00000000 0001 03 12346 /var/run/flowsense-ringbuf/flow.sock\n"
        );
        assert!(!unix_socket_is_listening_in_proc(&connected_only, sock));

        let wrong_state = format!(
            "{header}0000000000000000: 00000003 00000000 00010000 0001 03 12347 /var/run/flowsense-ringbuf/flow.sock\n"
        );
        assert!(!unix_socket_is_listening_in_proc(&wrong_state, sock));

        let prefix_or_suffix = format!(
            "{header}\
             0000000000000000: 00000002 00000000 00010000 0001 01 12348 /var/run/flowsense-ringbuf/flow.soc\n\
             0000000000000000: 00000002 00000000 00010000 0001 01 12349 /var/run/flowsense-ringbuf/flow.sock.bak\n\
             0000000000000000: 00000002 00000000 00010000 0001 01 12350 @/var/run/flowsense-ringbuf/flow.sock\n\
             0000000000000000: 00000002 00000000 00010000 0001 01 12351\n"
        );
        assert!(!unix_socket_is_listening_in_proc(&prefix_or_suffix, sock));

        // Symlinked parent directory (OpenWrt /var/run -> /tmp/run style) matches canonical path.
        let tmp = unique_test_dir("xr-aiqos-procsock");
        let _ = fs::remove_dir_all(&tmp);
        let real_dir = tmp.join("real");
        let link_dir = tmp.join("link");
        fs::create_dir_all(&real_dir).unwrap();
        let _guard = TmpDirGuard(tmp.clone());
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
        let real_sock = real_dir.join("flow.sock");
        let link_sock = link_dir.join("flow.sock");
        let canon_proc = format!(
            "{header}0000000000000000: 00000002 00000000 00010000 0001 01 12352 {}\n",
            fs::canonicalize(&real_dir).unwrap().join("flow.sock").display()
        );
        assert!(unix_socket_is_listening_in_proc(&canon_proc, &link_sock));
        assert!(!unix_socket_is_listening_in_proc(&canon_proc, &real_dir.join("flow")));
        let _ = real_sock;
    }

    #[test]
    fn suppress_ringbuf_flag_tracks_flowsense_socket_and_clears_on_shutdown() {
        use std::os::unix::net::UnixListener;
        // Serialize the bind/drop//proc/net/unix window against fork->exec fd
        // inheritance in sibling tests (CLOEXEC only applies at execve).
        let _exec_guard = crate::hotplug::tests::lock_exec();

        let tmp = unique_test_dir("xr-aiqos-rbsup");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());
        let sock_path = tmp.join("flow.sock");

        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = sock_path.clone();
        cfg.fe_stats_path = tmp.join("missing-fe");
        cfg.npu_telemetry_path = tmp.join("missing-tel");
        cfg.mt76_token_info_path = tmp.join("missing-tok");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = MockPpeBackend::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        // No consumer socket -> SUPPRESS_RINGBUF set at init and on tick 1.
        assert_ne!(ctrl.bpf_cfg.flags & XR_AIQOS_F_SUPPRESS_RINGBUF, 0);
        let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_ne!(maps.cfg.flags & XR_AIQOS_F_SUPPRESS_RINGBUF, 0);
        assert_ne!(
            maps.cfg.flags & (XR_AIQOS_F_ENABLE_DSCP | XR_AIQOS_F_ENABLE_HOST_CHAN),
            0
        );

        // Regular file at socket path must NOT be treated as a live consumer.
        fs::write(&sock_path, b"not-a-socket").unwrap();
        let _ = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_ne!(maps.cfg.flags & XR_AIQOS_F_SUPPRESS_RINGBUF, 0);
        fs::remove_file(&sock_path).unwrap();

        // Real listening Unix domain socket -> cleared on next tick.
        let listener = UnixListener::bind(&sock_path).unwrap();
        assert!(flowsense_consumer_present(&sock_path));
        let _ = ctrl.tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(maps.cfg.flags & XR_AIQOS_F_SUPPRESS_RINGBUF, 0);
        assert_eq!(ctrl.bpf_cfg.flags & XR_AIQOS_F_SUPPRESS_RINGBUF, 0);
        assert_ne!(
            maps.cfg.flags & (XR_AIQOS_F_ENABLE_DSCP | XR_AIQOS_F_ENABLE_HOST_CHAN),
            0
        );

        // Simulated SIGKILL: drop listener without unlinking so a real stale socket
        // inode remains on disk; `/proc/net/unix` confirms no listener -> re-suppressed.
        drop(listener);
        assert!(fs::symlink_metadata(&sock_path).unwrap().file_type().is_socket());
        assert!(!flowsense_consumer_present(&sock_path));
        let _ = ctrl.tick(4_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_ne!(maps.cfg.flags & XR_AIQOS_F_SUPPRESS_RINGBUF, 0);

        // Shutdown clears ALL flags (including SUPPRESS_RINGBUF).
        ctrl.shutdown(&mut maps, &mut qdma);
        assert_eq!(maps.cfg.flags, 0);
        assert_eq!(ctrl.bpf_cfg.flags, 0);
    }

    #[test]
    fn wifi_congestion_triggers_on_cdm4_oq_or_npu_tx_full_or_token_pressure_and_recovers_after_cooldown() {
        let tmp = unique_test_dir("xr-aiqos-signals");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());
        let fe_path = tmp.join("fe_stats");
        let tel_path = tmp.join("telemetry");
        let tok_path = tmp.join("token_info");

        let idle_fe = concat!(
            "pse_port 7 cdm4 iq=2 oq=0 drops=0\n",
            "pse_port 10 cdm5 iq=0 oq=0 drops=544\n",
            "cdm1 tx=5353 rx_cpu=4242 rx_hwf=0 rx_cpu_drop=0 rx_hwf_drop=0\n",
            "gdm1 rx_drops=0\n",
        );
        let idle_tel = "rro_drop[2]: 0\nrro_drop[9]: 0\nrro_drop[12]: 0\n";
        let idle_tok = "  token_count:     0 / 16384 (SW in-flight / pool size)\n";

        let cases: Vec<(&str, String, String, String)> = vec![
            (
                "cdm4_oq",
                idle_fe.replace("oq=0", "oq=64"),
                idle_tel.to_string(),
                idle_tok.to_string(),
            ),
            (
                "gdm1_rx_drops_delta",
                idle_fe.replace("gdm1 rx_drops=0", "gdm1 rx_drops=101"),
                idle_tel.to_string(),
                idle_tok.to_string(),
            ),
            (
                "cdm1_rx_cpu_drop_delta",
                idle_fe.replace("rx_cpu_drop=0", "rx_cpu_drop=101"),
                idle_tel.to_string(),
                idle_tok.to_string(),
            ),
            (
                "npu_tx_ring_full",
                idle_fe.to_string(),
                "rro_drop[2]: 3\nrro_drop[9]: 0\nrro_drop[12]: 0\n".to_string(),
                idle_tok.to_string(),
            ),
            (
                "npu_txdone_fwd_drops",
                idle_fe.to_string(),
                "rro_drop[2]: 0\nrro_drop[9]: 2\nrro_drop[12]: 0\n".to_string(),
                idle_tok.to_string(),
            ),
            (
                "npu_host_out_full",
                idle_fe.to_string(),
                "rro_drop[2]: 0\nrro_drop[9]: 0\nrro_drop[12]: 1\n".to_string(),
                idle_tok.to_string(),
            ),
            (
                "mt76_token_pressure",
                idle_fe.to_string(),
                idle_tel.to_string(),
                "  token_count:     1024 / 16384 (SW in-flight / pool size)\n".to_string(),
            ),
        ];

        for (label, cong_fe, cong_tel, cong_tok) in cases {
            fs::write(&fe_path, idle_fe).unwrap();
            fs::write(&tel_path, idle_tel).unwrap();
            fs::write(&tok_path, idle_tok).unwrap();

            let mut cfg = AiQosConfig::default();
            cfg.dry_run = false;
            cfg.status_path = tmp.join(format!("status-{label}.json"));
            cfg.flowsense_sock_path = tmp.join("flow.sock");
            cfg.fe_stats_path = fe_path.clone();
            cfg.npu_telemetry_path = tel_path.clone();
            cfg.mt76_token_info_path = tok_path.clone();
            let mut ctrl = AiQosController::new(cfg).unwrap();
            let mut maps = MockBpfMaps::default();
            let mut ppe = MockPpeBackend::default();
            let mut qdma = MockQdmaBackend::default();
            let mut npu = MockTransport::new();
            npu.set_mib(13, MIB13_AQM_NORMAL).unwrap();

            // Tick 1: baseline capture (uncongested).
            let s1 = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
            assert!(!s1.aqm_congested, "{label}: tick 1 should be uncongested");

            // Tick 2: inject single congestion signal -> transitions to 0xA501_001D.
            fs::write(&fe_path, &cong_fe).unwrap();
            fs::write(&tel_path, &cong_tel).unwrap();
            fs::write(&tok_path, &cong_tok).unwrap();
            let s2 = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
            assert!(s2.aqm_congested, "{label}: tick 2 should trigger congestion");
            assert_eq!(s2.mib13, MIB13_AQM_CONGESTED, "{label}: mib13 congested");
            assert_eq!(npu.get_mib(13).unwrap(), MIB13_AQM_CONGESTED, "{label}: npu mib13");

            // Clear congestion inside 10s cooldown -> stays congested (anti-oscillation).
            fs::write(&fe_path, idle_fe).unwrap();
            fs::write(&tok_path, idle_tok).unwrap();
            let s3 = ctrl.tick(7_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
            assert!(s3.aqm_congested, "{label}: cooldown must hold congested state");

            // After 10s cooldown -> smoothly recovers to 0xA501_0019.
            let s4 = ctrl.tick(13_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
            assert!(!s4.aqm_congested, "{label}: should recover after cooldown");
            assert_eq!(s4.mib13, MIB13_AQM_NORMAL, "{label}: mib13 normal");
            assert_eq!(npu.get_mib(13).unwrap(), MIB13_AQM_NORMAL, "{label}: npu mib13 normal");
        }
    }

    #[test]
    fn missing_debugfs_files_degrade_gracefully_without_panic_or_false_positive() {
        let tmp = unique_test_dir("xr-aiqos-missing");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        cfg.fe_stats_path = tmp.join("does-not-exist/fe_stats");
        cfg.npu_telemetry_path = tmp.join("does-not-exist/telemetry");
        cfg.mt76_token_info_path = tmp.join("does-not-exist/token_info");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = MockPpeBackend::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();
        npu.set_mib(13, MIB13_AQM_NORMAL).unwrap();

        for tick_idx in 1..=3u64 {
            let s = ctrl
                .tick(tick_idx * 1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
                .unwrap();
            assert_eq!(s.mib13, MIB13_AQM_NORMAL);
            assert!(!s.aqm_congested);
            assert_eq!(s.fe_drops, 0);
        }
        assert!(ctrl.last_fe_drops.is_none());
        assert_eq!(ctrl.last_npu_drop_slots, [None; 3]);
    }

    #[test]
    fn skb_mark_v2_contract_and_experimental_qos15_default_off() {
        assert_eq!(XR_AI_QOS_READY_MARK, 0x2000_0000);
        assert_eq!(XR_DAE_OFFLOAD_MARK, 0x4000_0000);
        assert_eq!(XR_LEGACY_ELEPHANT_MARK, 0x8000_0000);
        assert_eq!(XR_AI_QOS_READY_MARK & XR_DAE_OFFLOAD_MARK, 0);
        assert_eq!(XR_AI_QOS_READY_MARK & XR_LEGACY_ELEPHANT_MARK, 0);
        assert_eq!(XR_DAE_OFFLOAD_MARK & XR_LEGACY_ELEPHANT_MARK, 0);
        assert_eq!(XR_AI_QOS_READY_MARK | XR_DAE_OFFLOAD_MARK, 0x6000_0000);

        let cfg = AiQosConfig::default();
        assert!(cfg.dry_run);
        assert!(cfg.ppe_dscp_remark);
        assert!(!cfg.experimental_qos15);
    }

    #[test]
    fn ppe_dscp_remark_sets_flag_only_in_live_mode_and_retriggers_on_dscp_change() {
        let tmp = unique_test_dir("xr-aiqos-dscp-live");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());

        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.ppe_dscp_remark = true;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        cfg.fe_stats_path = tmp.join("missing-fe");
        cfg.npu_telemetry_path = tmp.join("missing-tel");
        cfg.mt76_token_info_path = tmp.join("missing-tok");

        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = MockPpeBackend::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        let flow_key = XrFlowTupleKey {
            family: crate::bpf_maps::AF_INET,
            proto: 17,
            pad: 0,
            saddr: XrHostKey::from_ipv4_octets([192, 168, 1, 50]).ip,
            daddr: XrHostKey::from_ipv4_octets([8, 8, 8, 8]).ip,
            sport: 50000u16.to_be(),
            dport: 443u16.to_be(),
            ..Default::default()
        };
        maps.classified_flows.push(XrClassifiedFlow {
            key: flow_key,
            cls_id: TrafficClass::InteractiveProxy as u8,
            cls_dscp: 26, // AF31
            last_seen_ns: 1_000_000_000,
        });

        // Tick 1: initial push sets AIROHA_PPE_RW_F_SET_DSCP and dscp=26 (<= 63).
        let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(ppe.reweights.len(), 1);
        assert_ne!(ppe.reweights[0].flags & AIROHA_PPE_RW_F_SET_DSCP, 0);
        assert_eq!(ppe.reweights[0].dscp, 26);

        // Tick 2: steady state with identical qid/chan/dscp must NOT re-push.
        let _ = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(ppe.reweights.len(), 1);

        // Tick 3: DSCP changes (same class/qid, out-of-range >63 clamped via class dscp).
        maps.classified_flows[0].cls_dscp = 18;
        let _ = ctrl.tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(ppe.reweights.len(), 2);
        assert_ne!(ppe.reweights[1].flags & AIROHA_PPE_RW_F_SET_DSCP, 0);
        assert_eq!(ppe.reweights[1].dscp, 18);

        // Tick 4: steady state again with dscp=18 -> no redundant push.
        let _ = ctrl.tick(4_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(ppe.reweights.len(), 2);

        // Tick 5: out-of-range cls_dscp (>63) falls back to valid 6-bit class DSCP (<=63).
        maps.classified_flows[0].cls_dscp = 255;
        let _ = ctrl.tick(5_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(ppe.reweights.len(), 3);
        assert_eq!(ppe.reweights[2].dscp, TrafficClass::InteractiveProxy.dscp());
        assert!(ppe.reweights[2].dscp <= 63);
    }

    #[test]
    fn ppe_dscp_remark_suppressed_when_dry_run_or_disabled() {
        let tmp = unique_test_dir("xr-aiqos-dscp-off");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());

        for (label, dry_run, remark) in [("dry_run", true, true), ("disabled", false, false)] {
            let mut cfg = AiQosConfig::default();
            cfg.dry_run = dry_run;
            cfg.ppe_dscp_remark = remark;
            cfg.status_path = tmp.join(format!("status-{label}.json"));
            cfg.flowsense_sock_path = tmp.join("flow.sock");
            cfg.fe_stats_path = tmp.join("missing-fe");
            cfg.npu_telemetry_path = tmp.join("missing-tel");
            cfg.mt76_token_info_path = tmp.join("missing-tok");

            let mut ctrl = AiQosController::new(cfg).unwrap();
            let mut maps = MockBpfMaps::default();
            let mut ppe = MockPpeBackend::default();
            let mut qdma = MockQdmaBackend::default();
            let mut npu = MockTransport::new();
            maps.classified_flows.push(XrClassifiedFlow {
                key: XrFlowTupleKey {
                    family: crate::bpf_maps::AF_INET,
                    proto: 6,
                    pad: 0,
                    saddr: XrHostKey::from_ipv4_octets([192, 168, 1, 60]).ip,
                    daddr: XrHostKey::from_ipv4_octets([1, 1, 1, 1]).ip,
                    sport: 50001u16.to_be(),
                    dport: 443u16.to_be(),
                    ..Default::default()
                },
                cls_id: TrafficClass::InteractiveProxy as u8,
                cls_dscp: 26,
                last_seen_ns: 1_000_000_000,
            });
            let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
            assert_eq!(ppe.reweights.len(), 1, "{label}");
            assert_eq!(
                ppe.reweights[0].flags & AIROHA_PPE_RW_F_SET_DSCP,
                0,
                "{label}: F_SET_DSCP must remain cleared"
            );
        }
    }

    #[test]
    fn shutdown_with_npu_restores_mib13_normal_and_clears_bpf_flags() {
        let tmp = unique_test_dir("xr-aiqos-shutdown-npu");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());

        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.npu_aqm_dynamic = true;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        cfg.fe_stats_path = tmp.join("missing-fe");
        cfg.npu_telemetry_path = tmp.join("missing-tel");
        cfg.mt76_token_info_path = tmp.join("missing-tok");

        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();
        npu.set_mib(13, MIB13_AQM_CONGESTED).unwrap();
        ctrl.aqm.congested = true;
        ctrl.aqm.current_mib13 = MIB13_AQM_CONGESTED;
        ctrl.bpf_cfg.flags = XR_AIQOS_F_ENABLE_DSCP | XR_AIQOS_F_ENABLE_GATE;
        maps.cfg = ctrl.bpf_cfg;

        {
            let _guard_sd = ShutdownGuard {
                ctrl: &mut ctrl,
                maps: &mut maps,
                qdma: &mut qdma,
                npu: &mut npu,
            };
        }

        assert_eq!(maps.cfg.flags, 0);
        assert_eq!(maps.cfg.heartbeat_ns, 0);
        assert_eq!(npu.get_mib(13).unwrap(), MIB13_AQM_NORMAL);
        assert!(!ctrl.aqm.congested);
        assert_eq!(ctrl.aqm.current_mib13, MIB13_AQM_NORMAL);
    }

    #[test]
    fn write_status_json_atomic_refuses_symlink_and_emits_v2_fields() {
        let tmp = unique_test_dir("xr-aiqos-status-sym");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());

        let target = tmp.join("victim.txt");
        fs::write(&target, b"preserve-me").unwrap();
        let link = tmp.join("status.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let summary = AiQosTickSummary {
            tick: 1,
            ppe_dscp_remark: true,
            experimental_qos15: false,
            mib13: MIB13_AQM_NORMAL,
            ..Default::default()
        };
        let isolated = BTreeMap::new();
        assert!(write_status_json_atomic(&link, &summary, &isolated).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "preserve-me");

        // Regular path writes atomically with contract v2 fields.
        let regular = tmp.join("status-ok.json");
        write_status_json_atomic(&regular, &summary, &isolated).unwrap();
        let body = fs::read_to_string(&regular).unwrap();
        assert!(body.contains("\"mark_bit\": \"0x20000000\""));
        assert!(body.contains("\"ppe_dscp_remark\": true"));
        assert!(body.contains("\"experimental_qos15\": false"));
        assert!(body.contains("\"fe_err_radar_events\": 0"));
        assert!(body.contains("\"isolation_pool_cap\": 21"));
    }

    #[test]
    fn isolation_pool_21_slots_and_deterministic_eviction_via_ppe_migrate() {
        let tmp = unique_test_dir("xr-aiqos-pool21");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());

        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.wan_up_mbit = 1_000;
        cfg.bulker_bytes_per_sec = 10_000_000;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        cfg.fe_stats_path = tmp.join("missing-fe");
        cfg.fe_err_radar_path = tmp.join("missing-radar");
        cfg.npu_telemetry_path = tmp.join("missing-tel");
        cfg.mt76_token_info_path = tmp.join("missing-tok");

        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = MockPpeBackend::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        // Seed 21 heavy bulkers with distinct rates (host i => (20 + i) MB/s).
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 10, 10 + i]);
            maps.host_stats.insert(
                host,
                XrHostStats {
                    total_bytes: 0,
                    total_pkts: 100,
                    active_flows: 2,
                    class_flows: [0, 0, 0, 0, 0, 2],
                    last_seen_ns: 1_000_000_000,
                    reserved: 0,
                },
            );
        }
        // Tick 1: baseline.
        let s1 = ctrl
            .tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(s1.isolated_hosts, 0);

        // Tick 2: all 21 hosts exceed threshold -> occupy 1:10..=1:30 strictly (< 31).
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 10, 10 + i]);
            maps.host_stats.get_mut(&host).unwrap().total_bytes = (20 + i as u64) * 1_000_000;
        }
        let s2 = ctrl
            .tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(s2.isolated_hosts, HTB_ISOLATION_POOL_SIZE);
        assert_eq!(ctrl.used_chans.len(), 21);
        for (&ch, _) in &ctrl.used_chans {
            assert!(ch >= HTB_ISOLATION_FIRST_CHAN && ch <= HTB_ISOLATION_LAST_CHAN);
            assert!(ch < 31);
        }

        // Tick 3: add 22nd host that is LIGHTER (15 MB/s) than all 21 active bulkers ->
        // must NOT evict heavier hosts or allocate channel >= 31.
        let light_new = XrHostKey::from_ipv4_octets([192, 168, 10, 99]);
        maps.host_stats.insert(
            light_new,
            XrHostStats {
                total_bytes: 0,
                total_pkts: 50,
                active_flows: 1,
                class_flows: [0, 0, 0, 0, 0, 1],
                last_seen_ns: 2_000_000_000,
                reserved: 0,
            },
        );
        // Keep all 21 hosts active at their respective rates.
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 10, 10 + i]);
            maps.host_stats.get_mut(&host).unwrap().total_bytes += (20 + i as u64) * 1_000_000;
        }
        let _ = ctrl
            .tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        // Now give light_new 15 MB/s on tick 4 (still < min active 20 MB/s).
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 10, 10 + i]);
            maps.host_stats.get_mut(&host).unwrap().total_bytes += (20 + i as u64) * 1_000_000;
        }
        maps.host_stats.get_mut(&light_new).unwrap().total_bytes = 15_000_000;
        let _ = ctrl
            .tick(4_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(ctrl.used_chans.len(), 21);
        assert!(!maps.host_actions.contains_key(&light_new));

        // Tick 5: add 23rd host that is HEAVIER (100 MB/s) -> deterministically evicts
        // lightest host (192.168.10.10 at 20 MB/s) back to HTB_MAIN_WAN_CHAN (2).
        let heavy_new = XrHostKey::from_ipv4_octets([192, 168, 10, 100]);
        maps.host_stats.insert(
            heavy_new,
            XrHostStats {
                total_bytes: 0,
                total_pkts: 100,
                active_flows: 2,
                class_flows: [0, 0, 0, 0, 0, 2],
                last_seen_ns: 4_000_000_000,
                reserved: 0,
            },
        );
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 10, 10 + i]);
            maps.host_stats.get_mut(&host).unwrap().total_bytes += (20 + i as u64) * 1_000_000;
        }
        let _ = ctrl
            .tick(5_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 10, 10 + i]);
            maps.host_stats.get_mut(&host).unwrap().total_bytes += (20 + i as u64) * 1_000_000;
        }
        maps.host_stats.get_mut(&heavy_new).unwrap().total_bytes = 100_000_000;
        let mig_before = ppe.migrations.len();
        let s6 = ctrl
            .tick(6_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(s6.isolated_hosts, 21);
        assert!(maps.host_actions.contains_key(&heavy_new));
        let victim = XrHostKey::from_ipv4_octets([192, 168, 10, 10]);
        assert!(!maps.host_actions.contains_key(&victim));
        // Confirm in-place PPE CMD_MIGRATE_HOST returned victim to HTB_MAIN_WAN_CHAN (2).
        let new_migs = &ppe.migrations[mig_before..];
        assert!(new_migs
            .iter()
            .any(|m| m.host_ip == victim.ip && m.target_chan == HTB_MAIN_WAN_CHAN));
        assert!(new_migs
            .iter()
            .any(|m| m.host_ip == heavy_new.ip && m.target_chan >= HTB_ISOLATION_FIRST_CHAN && m.target_chan <= HTB_ISOLATION_LAST_CHAN));
    }

    #[test]
    fn trtcm_dual_queue_and_fe_err_radar_symlink_and_delta_holdback() {
        let tmp = unique_test_dir("xr-aiqos-radar");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());

        let real_radar = tmp.join("fe_err_radar.real");
        let sym_radar = tmp.join("fe_err_radar.link");
        fs::write(
            &real_radar,
            "airoha_eth.fe_err irq=49 enabled=1 total_count=10 storm_trips=0 masked=0 backoff_sec=0 last_cdm4_drops=0\n\
             airoha_eth.pdma irq=64 enabled=1 total_count=5 storm_trips=0 masked=0 backoff_sec=0 last_cdm4_drops=0\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&real_radar, &sym_radar).unwrap();

        // 1. Symlink radar path must be refused (Fail-Open, 0 events).
        let mut sym_cfg = AiQosConfig::default();
        sym_cfg.dry_run = false;
        sym_cfg.status_path = tmp.join("status-sym.json");
        sym_cfg.flowsense_sock_path = tmp.join("flow.sock");
        sym_cfg.fe_stats_path = tmp.join("missing-fe");
        sym_cfg.fe_err_radar_path = sym_radar;
        sym_cfg.npu_telemetry_path = tmp.join("missing-tel");
        sym_cfg.mt76_token_info_path = tmp.join("missing-tok");
        let mut sym_ctrl = AiQosController::new(sym_cfg).unwrap();
        assert_eq!(sym_ctrl.read_fe_err_radar_total(), None);

        // 2. Real radar file: baseline capture on tick 1, delta on tick 2 recorded in status.json.
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.wan_up_mbit = 1_000;
        cfg.status_path = tmp.join("status-radar.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        cfg.fe_stats_path = tmp.join("missing-fe");
        cfg.fe_err_radar_path = real_radar.clone();
        cfg.npu_telemetry_path = tmp.join("missing-tel");
        cfg.mt76_token_info_path = tmp.join("missing-tok");

        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = MockPpeBackend::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        let s1 = ctrl
            .tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(s1.fe_err_radar_events, 0);
        assert_eq!(s1.trtcm_ack_sp_cir_mbit, 50);
        assert_eq!(s1.trtcm_main_cir_mbit, 950);
        assert!(qdma.updates.iter().any(|&(ch, cir, pir)| ch == HTB_ACK_SP_CHAN && cir == 50 && pir == 200));
        assert!(qdma.updates.iter().any(|&(ch, cir, pir)| ch == HTB_MAIN_WAN_CHAN && cir == 950 && pir == 1000));

        // Bump fe_err (+3) and pdma (+2) => delta +5 events.
        fs::write(
            &real_radar,
            "airoha_eth.fe_err irq=49 enabled=1 total_count=13 storm_trips=1 masked=0 backoff_sec=2 last_cdm4_drops=0\n\
             airoha_eth.pdma irq=64 enabled=1 total_count=7 storm_trips=0 masked=0 backoff_sec=0 last_cdm4_drops=0\n",
        )
        .unwrap();
        let s2 = ctrl
            .tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(s2.fe_err_radar_events, 5);
        // Tick 3 writes status.json (every 2 ticks after tick 1).
        let s3 = ctrl
            .tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(s3.fe_err_radar_events, 5);
        let status_txt = fs::read_to_string(&ctrl.cfg.status_path).unwrap();
        assert!(status_txt.contains("\"fe_err_radar_events\": 5"));
        assert!(status_txt.contains("\"trtcm_ack_sp_cir_mbit\": 50"));
    }

    #[test]
    fn eviction_aborts_cleanly_on_ppe_migrate_error_without_channel_aliasing() {
        use crate::netlink_qos::{AirohaPpeReweightStats, PpeBatchResult};

        struct FailMigratePpe {
            fail_on_main_return: bool,
            attempts: usize,
        }
        impl PpeControlBackend for FailMigratePpe {
            fn reweight_batch(&mut self, reqs: &[AirohaPpeReweightReq]) -> Result<PpeBatchResult, String> {
                Ok(PpeBatchResult {
                    applied: reqs.len() as u32,
                    missed: 0,
                    matched_mask: 0,
                    matched_present: false,
                })
            }
            fn migrate_host(&mut self, req: &AirohaPpeMigrateHostReq) -> Result<PpeBatchResult, String> {
                self.attempts += 1;
                if self.fail_on_main_return && req.target_chan == HTB_MAIN_WAN_CHAN {
                    return Err("simulated EBUSY on CMD_MIGRATE_HOST".into());
                }
                Ok(PpeBatchResult {
                    applied: 1,
                    missed: 0,
                    matched_mask: 0,
                    matched_present: false,
                })
            }
            fn get_stats(&mut self) -> Result<AirohaPpeReweightStats, String> {
                Ok(AirohaPpeReweightStats::default())
            }
        }

        let tmp = unique_test_dir("xr-aiqos-evict-err");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());

        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.wan_up_mbit = 1_000;
        cfg.bulker_bytes_per_sec = 10_000_000;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        cfg.fe_stats_path = tmp.join("missing-fe");
        cfg.fe_err_radar_path = tmp.join("missing-radar");
        cfg.npu_telemetry_path = tmp.join("missing-tel");
        cfg.mt76_token_info_path = tmp.join("missing-tok");

        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = FailMigratePpe { fail_on_main_return: true, attempts: 0 };
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 20, 10 + i]);
            maps.host_stats.insert(
                host,
                XrHostStats {
                    total_bytes: 0,
                    total_pkts: 100,
                    active_flows: 2,
                    class_flows: [0, 0, 0, 0, 0, 2],
                    last_seen_ns: 1_000_000_000,
                    reserved: 0,
                },
            );
        }
        let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 20, 10 + i]);
            maps.host_stats.get_mut(&host).unwrap().total_bytes = (20 + i as u64) * 1_000_000;
        }
        let _ = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(ctrl.used_chans.len(), 21);

        // Add heavier 22nd host while victim return-to-main migration fails.
        let heavy_new = XrHostKey::from_ipv4_octets([192, 168, 20, 200]);
        maps.host_stats.insert(
            heavy_new,
            XrHostStats {
                total_bytes: 0,
                total_pkts: 100,
                active_flows: 2,
                class_flows: [0, 0, 0, 0, 0, 2],
                last_seen_ns: 2_000_000_000,
                reserved: 0,
            },
        );
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 20, 10 + i]);
            maps.host_stats.get_mut(&host).unwrap().total_bytes += (20 + i as u64) * 1_000_000;
        }
        let _ = ctrl.tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        for i in 0..21u8 {
            let host = XrHostKey::from_ipv4_octets([192, 168, 20, 10 + i]);
            maps.host_stats.get_mut(&host).unwrap().total_bytes += (20 + i as u64) * 1_000_000;
        }
        maps.host_stats.get_mut(&heavy_new).unwrap().total_bytes = 100_000_000;
        let _ = ctrl.tick(4_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();

        // Victim must retain its slot and host_action; heavy_new must NOT alias victim_ch.
        let victim = XrHostKey::from_ipv4_octets([192, 168, 20, 10]);
        assert!(maps.host_actions.contains_key(&victim));
        assert!(!maps.host_actions.contains_key(&heavy_new));
        assert!(ctrl.used_chans.values().any(|k| *k == victim));
        assert!(!ctrl.used_chans.values().any(|k| *k == heavy_new));
    }

    fn mk_test_flow(id: u16, cls: TrafficClass, last_seen_ns: u64) -> XrClassifiedFlow {
        XrClassifiedFlow {
            key: XrFlowTupleKey {
                family: crate::bpf_maps::AF_INET,
                proto: 6,
                pad: 0,
                saddr: XrHostKey::from_ipv4_octets([192, 168, 10, (id & 0xff) as u8]).ip,
                daddr: XrHostKey::from_ipv4_octets([10, 0, ((id >> 8) & 0xff) as u8, 1]).ip,
                sport: (40000u16.wrapping_add(id)).to_be(),
                dport: 22u16.to_be(),
                ..Default::default()
            },
            cls_id: cls as u8,
            cls_dscp: cls.dscp(),
            last_seen_ns,
        }
    }

    #[test]
    fn reweight_miss_exponential_backoff_ladder_5_15_45_120() {
        let tmp = unique_test_dir("xr-aiqos-backoff-ladder");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = AllMissPpe::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        maps.classified_flows
            .push(mk_test_flow(1, TrafficClass::InteractiveControl, 1_000_000_000));
        let key = maps.classified_flows[0].key;

        // Expected submission ticks for a continuously active flow that misses every time:
        // tick 1 -> streak 1 (+5 => until 6)
        // tick 6 -> streak 2 (+15 => until 21)
        // tick 21 -> streak 3 (+45 => until 66)
        // tick 66 -> streak 4 (+120 => until 186)
        // tick 186 -> streak 5 (+120 => until 306)
        let mut submit_ticks = Vec::new();
        for t in 1..=200u64 {
            // Flow stays active (last_seen_ns advances every tick).
            maps.classified_flows[0].last_seen_ns = t * 1_000_000_000;
            let prev_batches = ppe.batches;
            let _ = ctrl
                .tick(t * 1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
                .unwrap();
            if ppe.batches > prev_batches {
                submit_ticks.push(t);
            }
        }
        assert_eq!(submit_ticks, vec![1, 6, 21, 66, 186]);
        assert_eq!(ctrl.ppe_reweight_misses, 5);
        assert_eq!(ctrl.ppe_reweight_suppressed, 195);
        let st = ctrl.reweight_miss.get(&key).unwrap();
        assert_eq!(st.streak, 5);
        assert_eq!(st.until_tick, 306);
    }

    #[test]
    fn reweight_miss_idle_zero_packet_growth_100pct_suppressed() {
        let tmp = unique_test_dir("xr-aiqos-idle-suppress");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = AllMissPpe::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        // Flow becomes idle after tick 1 (last_seen_ns never changes).
        maps.classified_flows
            .push(mk_test_flow(2, TrafficClass::DefaultMixed, 1_000_000_000));

        // Run 60 ticks (> 5s, > 15s, > 45s): zero extra Genl batches after tick 1!
        for t in 1..=60u64 {
            let _ = ctrl
                .tick(t * 1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
                .unwrap();
        }
        assert_eq!(ppe.batches, 1);
        assert_eq!(ctrl.ppe_reweight_misses, 1);
        assert_eq!(ctrl.ppe_reweight_suppressed, 59);

        // Once a new packet arrives (last_seen_ns advances) and backoff has expired,
        // the controller immediately resumes probing on the next tick.
        maps.classified_flows[0].last_seen_ns = 61_000_000_000;
        let _ = ctrl
            .tick(61_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(ppe.batches, 2);
        assert_eq!(ctrl.ppe_reweight_misses, 2);
    }

    #[test]
    fn reweight_miss_policy_change_immediately_lifts_backoff() {
        let tmp = unique_test_dir("xr-aiqos-policy-lift");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut ppe = AllMissPpe::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::new();

        maps.classified_flows
            .push(mk_test_flow(3, TrafficClass::DefaultMixed, 1_000_000_000));
        let key = maps.classified_flows[0].key;

        // Tick 1: initial miss -> streak=1, until_tick=6.
        let _ = ctrl
            .tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(ppe.batches, 1);
        assert_eq!(ctrl.reweight_miss.get(&key).unwrap().until_tick, 6);

        // Tick 2: same policy -> suppressed.
        let _ = ctrl
            .tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(ppe.batches, 1);

        // Tick 3: policy transitions DefaultMixed -> BulkElephant (even while inside
        // backoff window and with unchanged last_seen_ns) -> immediately resubmits!
        maps.classified_flows[0].cls_id = TrafficClass::BulkElephant as u8;
        maps.classified_flows[0].cls_dscp = TrafficClass::BulkElephant.dscp();
        let _ = ctrl
            .tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(ppe.batches, 2);
        let st = ctrl.reweight_miss.get(&key).unwrap();
        assert_eq!(st.streak, 1);
        assert_eq!(st.until_tick, 8);
        assert_eq!(st.last_spec.0, TrafficClass::BulkElephant.qid());
    }

    #[test]
    fn reweight_miss_bounded_capacity_evicts_oldest_above_2048() {
        let tmp = unique_test_dir("xr-aiqos-miss-cap");
        let _ = fs::remove_dir_all(&tmp);
        let _guard = TmpDirGuard(tmp.clone());
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
        cfg.flowsense_sock_path = tmp.join("flow.sock");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        ctrl.tick_count = 100;

        // Insert 2060 unexpired entries with varying until_tick.
        for i in 0..2060u16 {
            let f = mk_test_flow(i, TrafficClass::DefaultMixed, 1_000_000_000 + i as u64);
            ctrl.reweight_miss.insert(
                f.key,
                ReweightMissState {
                    until_tick: 105 + (i as u64 % 50),
                    streak: 1,
                    last_seen_ns: f.last_seen_ns,
                    last_spec: (1, 0, 0),
                },
            );
        }
        assert_eq!(ctrl.reweight_miss.len(), 2060);
        ctrl.prune_reweight_miss_if_oversized();
        assert_eq!(ctrl.reweight_miss.len(), REWEIGHT_MISS_MAX_ENTRIES);
        // Oldest entry (id=0, until_tick=105, smallest last_seen_ns) must be evicted.
        let oldest = mk_test_flow(0, TrafficClass::DefaultMixed, 1_000_000_000).key;
        assert!(!ctrl.reweight_miss.contains_key(&oldest));
    }

    #[test]
    fn reweight_miss_status_json_exports_counters_preserving_legacy_order() {
        let tmp = unique_test_dir("xr-aiqos-status-miss");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());

        let summary = AiQosTickSummary {
            tick: 7,
            ppe_reweights: 12,
            ppe_reweight_misses: 3,
            ppe_reweight_suppressed: 19,
            ..Default::default()
        };
        let isolated = BTreeMap::new();
        let out = tmp.join("status.json");
        write_status_json_atomic(&out, &summary, &isolated).unwrap();
        let body = fs::read_to_string(&out).unwrap();
        let bpf_pos = body.find("\"bpf_metrics\"").expect("bpf_metrics present");
        let miss_pos = body
            .find("\"ppe_reweight_misses\": 3")
            .expect("ppe_reweight_misses present");
        let supp_pos = body
            .find("\"ppe_reweight_suppressed\": 19")
            .expect("ppe_reweight_suppressed present");
        assert!(bpf_pos < miss_pos && miss_pos < supp_pos);
    }

    #[test]
    fn record_reweight_err_preserves_existing_streak_and_until_tick() {
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = true;
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let key = XrFlowTupleKey {
            family: 2,
            proto: 6,
            sport: 12345,
            dport: 443,
            saddr: XrHostKey::from_ipv4_octets([10, 0, 0, 2]).ip,
            daddr: XrHostKey::from_ipv4_octets([1, 1, 1, 1]).ip,
            ..Default::default()
        };
        let spec = (3u8, 0u8, 0xffu8);
        ctrl.tick_count = 10;
        ctrl.record_reweight_miss(key, spec, 100);
        ctrl.record_reweight_miss(key, spec, 200);
        ctrl.record_reweight_miss(key, spec, 300);
        ctrl.record_reweight_miss(key, spec, 400);
        let before = *ctrl.reweight_miss.get(&key).unwrap();
        assert_eq!(before.streak, 4);
        assert_eq!(before.until_tick, 130);

        ctrl.tick_count = 11;
        ctrl.record_reweight_err(key, spec, 350);
        let after = *ctrl.reweight_miss.get(&key).unwrap();
        assert_eq!(after.streak, 4);
        assert_eq!(after.until_tick, 130);
        assert_eq!(after.last_seen_ns, 400);
    }

    #[test]
    fn read_fe_err_radar_total_rejects_oversized_truncated_file() {
        let tmp = unique_test_dir("xr-aiqos-radar-big");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());

        let path = tmp.join("fe_err_radar");
        let mut content = "total_events: 42\n".to_string();
        content.push_str(&"x".repeat(65 * 1024));
        fs::write(&path, content).unwrap();

        let mut cfg = AiQosConfig::default();
        cfg.fe_err_radar_path = path;
        let mut ctrl = AiQosController::new(cfg).unwrap();
        assert_eq!(ctrl.read_fe_err_radar_total(), None);
        assert_eq!(ctrl.fe_err_radar_truncated, 1);
    }

    #[test]
    fn write_status_json_atomic_sets_0600_mode_and_waterline_fields() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = unique_test_dir("xr-aiqos-status-mode");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let _guard = TmpDirGuard(tmp.clone());

        let summary = AiQosTickSummary {
            tick: 4,
            ppe_waterline: AIROHA_PPE_WATERLINE_WARN,
            ppe_sram_util_permille: 850,
            ppe_resilient_fallbacks: 2,
            ..Default::default()
        };
        let out = tmp.join("status.json");
        write_status_json_atomic(&out, &summary, &BTreeMap::new()).unwrap();
        let mode = fs::metadata(&out).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let body = fs::read_to_string(&out).unwrap();
        assert!(body.contains("\"ppe_waterline\": 1"));
        assert!(body.contains("\"ppe_sram_util_permille\": 850"));
        assert!(body.contains("\"ppe_resilient_fallbacks\": 2"));
    }

    #[test]
    fn waterline_crit_throttles_and_filters_to_realtime_control_flows() {
        struct HealthAndBatchMock {
            waterline_state: u8,
            bnd_total: u32,
            sram_entries: u32,
            last_batch_len: usize,
        }
        impl PpeControlBackend for HealthAndBatchMock {
            fn reweight_batch(
                &mut self,
                reqs: &[AirohaPpeReweightReq],
            ) -> Result<crate::netlink_qos::PpeBatchResult, String> {
                self.last_batch_len = reqs.len();
                let mask = if reqs.len() >= 32 {
                    u32::MAX
                } else {
                    (1u32 << reqs.len()) - 1
                };
                Ok(crate::netlink_qos::PpeBatchResult {
                    applied: reqs.len() as u32,
                    missed: 0,
                    matched_mask: mask,
                    matched_present: true,
                })
            }
            fn migrate_host(
                &mut self,
                _req: &AirohaPpeMigrateHostReq,
            ) -> Result<crate::netlink_qos::PpeBatchResult, String> {
                Ok(crate::netlink_qos::PpeBatchResult::default())
            }
            fn get_stats(&mut self) -> Result<crate::netlink_qos::AirohaPpeReweightStats, String> {
                Ok(crate::netlink_qos::AirohaPpeReweightStats::default())
            }
            fn get_health(&mut self) -> Result<AirohaPpeHealthStats, String> {
                Ok(AirohaPpeHealthStats {
                    bnd_total: self.bnd_total,
                    sram_entries: self.sram_entries,
                    waterline_state: self.waterline_state,
                    ..Default::default()
                })
            }
        }

        let mut cfg = AiQosConfig::default();
        cfg.dry_run = true;
        cfg.ppe_genl = true;
        cfg.qdma_shaping = false;
        cfg.npu_aqm_dynamic = false;
        let mut ctrl = AiQosController::new(cfg).unwrap();
        let mut maps = MockBpfMaps::default();
        let mut qdma = MockQdmaBackend::default();
        let mut npu = MockTransport::default();

        // Populate 20 flows: 12 BulkElephant + 8 RealtimeGamingVoip
        for i in 0..20u16 {
            let cls = if i < 12 {
                TrafficClass::BulkElephant
            } else {
                TrafficClass::RealtimeGamingVoip
            };
            maps.classified_flows.push(XrClassifiedFlow {
                key: XrFlowTupleKey {
                    family: 2,
                    proto: 6,
                    sport: 10_000 + i,
                    dport: 443,
                    saddr: XrHostKey::from_ipv4_octets([10, 0, 0, 5]).ip,
                    daddr: XrHostKey::from_ipv4_octets([1, 1, 1, 1]).ip,
                    ..Default::default()
                },
                cls_id: cls as u8,
                cls_dscp: cls.dscp(),
                last_seen_ns: 1_000,
            });
        }

        let mut ppe_crit = HealthAndBatchMock {
            waterline_state: AIROHA_PPE_WATERLINE_OK,
            bnd_total: 920,
            sram_entries: 1000,
            last_batch_len: 0,
        };
        let s1 = ctrl
            .tick(1_000_000_000, &mut maps, &mut ppe_crit, &mut qdma, &mut npu)
            .unwrap();
        assert_eq!(s1.ppe_waterline, AIROHA_PPE_WATERLINE_CRIT);
        assert_eq!(s1.ppe_sram_util_permille, 920);
        // Only the 8 realtime flows should be submitted under CRIT waterline.
        assert_eq!(ppe_crit.last_batch_len, 8);
    }
}
