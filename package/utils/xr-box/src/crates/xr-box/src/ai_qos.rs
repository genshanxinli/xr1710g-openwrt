//! `xr-box ai-qos` — Zero-glue single-process ARM64 Rust AI QoS slow-path brain.
//!
//! Integrates natively with `xr-npud` as the single `MIB13` writer:
//! - Feeds the kernel TC-BPF delay-gate watchdog (`xr_aiqos_cfg.heartbeat_ns`) at 1 Hz
//! - Uploads compiled 64-node fixed-point trees into `xr_model_nodes`
//! - Detects `heavy_bulker` LAN hosts from `xr_host_stats_map` + FE/NPU telemetry
//! - Assigns isolated WAN HTB channels (`1:10..=1:24`) via `xr_host_chan_map`,
//!   migrates existing wired WAN flows via Generic Netlink `"airoha_ppe"` (`992-60`),
//!   and adjusts CIR/PIR via pure-Rust `NETLINK_ROUTE` (`RTM_NEWTCLASS`, 0 `fork("tc")`)
//! - Dynamically toggles NPU Wi-Fi AQM (`MIB13` `0xA501_0019 <-> 0xA501_001D`) with
//!   transactional health-probe rollback and 10 s anti-oscillation cooldown
//! - Atomically writes `/var/run/xr-ai-qos/status.json` every 2 s.

use std::collections::BTreeMap;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::abi::MIB13_MAGIC_VAL;
use crate::bpf_maps::{
    heartbeat_tick, BpfMapsBackend, LinuxBpfMaps, MockBpfMaps, XrAiqosCfg, XrClassifiedFlow,
    XrFlowMetrics, XrFlowTupleKey, XrHostAction, XrHostKey, XrHostStats, XR_AIQOS_CFG_VERSION,
    XR_AIQOS_DEFAULT_GATE_PKTS, XR_AIQOS_F_DRY_RUN, XR_AIQOS_F_ENABLE_DSCP,
    XR_AIQOS_F_ENABLE_GATE, XR_AIQOS_F_ENABLE_HOST_CHAN, XR_HOST_ACT_F_DEMOTE_TO_BULK,
    XR_HOST_ACT_F_HEAVY_BULKER,
};
use crate::common::{parse_u32, valid_ifname};
use crate::micro_ml::{
    load_or_builtin_forest, parse_ndjson_event, MicroMlEngine, TrafficClass,
    DEFAULT_TREE_CONF_PATH,
};
use crate::netlink_qos::{
    AirohaPpeMigrateHostReq, AirohaPpeReweightReq, MockPpeBackend, MockQdmaBackend,
    PpeControlBackend, PpeGenlBackend, QdmaNetlinkBackend, QdmaShaperBackend,
    AIROHA_PPE_MAX_REWEIGHT_BATCH, AIROHA_PPE_RW_F_BIDIR, AIROHA_PPE_RW_F_INCLUDE_PENDING,
    AIROHA_PPE_RW_F_SET_CHAN, HTB_ISOLATION_FIRST_CHAN, HTB_ISOLATION_LAST_CHAN,
    HTB_MAIN_WAN_CHAN, PPE_EGRESS_WAN_QDMA1,
};
use crate::npud::{execute_policy_tx, PolicyPlan, TxOutcome};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

pub const STATUS_JSON_PATH: &str = "/var/run/xr-ai-qos/status.json";
pub const MIB13_AQM_NORMAL: u32 = MIB13_MAGIC_VAL | 0x0001_0019; // epoch=1, EN|STA_ECN|CLASSIC_ECN
pub const MIB13_AQM_CONGESTED: u32 = MIB13_MAGIC_VAL | 0x0001_001D; // epoch=1, +STA_DROP
pub const AQM_COOLDOWN_NS: u64 = 10_000_000_000; // 10 s anti-oscillation

#[derive(Debug, Clone)]
pub struct AiQosConfig {
    pub dry_run: bool,
    pub wan_dev: String,
    pub wan_up_mbit: u32,
    pub wan_down_mbit: u32,
    pub ai_qos_gate: bool,
    pub ppe_genl: bool,
    pub qdma_shaping: bool,
    pub npu_aqm_dynamic: bool,
    pub tree_conf_path: PathBuf,
    pub status_path: PathBuf,
    pub fe_stats_path: PathBuf,
    pub bulker_bytes_per_sec: u64,
    pub wifi_congestion_mib24_thresh: u32,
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
            qdma_shaping: true,
            npu_aqm_dynamic: true,
            tree_conf_path: PathBuf::from(DEFAULT_TREE_CONF_PATH),
            status_path: PathBuf::from(STATUS_JSON_PATH),
            fe_stats_path: PathBuf::from("/sys/kernel/debug/fe/stats"),
            bulker_bytes_per_sec: 12_500_000, // 100 Mbps sustained bulk per LAN host
            wifi_congestion_mib24_thresh: 500,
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
    isolated_chan: Option<u8>,
    quiet_ticks: u32,
}

#[derive(Debug, Clone, Default)]
pub struct AiQosTickSummary {
    pub tick: u64,
    pub heartbeat_ns: u64,
    pub active_hosts: usize,
    pub isolated_hosts: usize,
    pub ppe_reweights: u64,
    pub ppe_migrations: u64,
    pub qdma_updates: u64,
    pub mib13: u32,
    pub aqm_congested: bool,
    pub fe_drops: u64,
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
    reweighted_flows: BTreeMap<XrFlowTupleKey, (u8, u8, u64)>,
    reweight_miss_until: BTreeMap<XrFlowTupleKey, u64>,
    pub tick_count: u64,
    pub ppe_reweights: u64,
    pub ppe_migrations: u64,
    pub qdma_updates: u64,
    pub last_fe_drops: u64,
    pub last_status_write_tick: u64,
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
            reweight_miss_until: BTreeMap::new(),
            tick_count: 0,
            ppe_reweights: 0,
            ppe_migrations: 0,
            qdma_updates: 0,
            last_fe_drops: 0,
            last_status_write_tick: 0,
            model_uploaded: false,
            htb_ready: false,
            last_map_gen: 0,
        })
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

    fn read_fe_drops(&self) -> u64 {
        let Ok(text) = fs::read_to_string(&self.cfg.fe_stats_path) else {
            return 0;
        };
        let mut drops = 0u64;
        // Legacy fast path: explicit `rx_drops=N` token per gdm line.
        // Only fall back to the last numeric token on lines that contain the
        // literal word "drop" without an explicit `rx_drops=`.
        for line in text.lines() {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let mut picked = None;
            for tok in &tokens {
                if let Some(v) = tok.strip_prefix("rx_drops=") {
                    if let Ok(n) = v.parse::<u64>() {
                        picked = Some(n);
                        break;
                    }
                }
            }
            if picked.is_none()
                && line.to_ascii_lowercase().contains("drop")
            {
                picked = line
                    .split(|c: char| !c.is_ascii_digit())
                    .filter(|s| !s.is_empty())
                    .last()
                    .and_then(|s| s.parse::<u64>().ok());
            }
            if let Some(n) = picked {
                drops = drops.saturating_add(n);
            }
        }
        drops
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

        // Detect heavy bulkers and manage isolated WAN channels (1:10..=1:24).
        let any_realtime = host_stats.iter().any(|(_, st)| {
            st.class_flows[TrafficClass::RealtimeGamingVoip as usize] > 0
                || st.class_flows[TrafficClass::InteractiveControl as usize] > 0
                || st.class_flows[TrafficClass::InteractiveProxy as usize] > 0
        });

        let mut to_isolate: Vec<XrHostKey> = Vec::new();
        let mut to_release: Vec<(XrHostKey, u8)> = Vec::new();

        let mut seen_keys = std::collections::BTreeSet::new();
        for (key, st) in &host_stats {
            seen_keys.insert(*key);
            let rec = self.hosts.entry(*key).or_insert(TrackedHost {
                prev_bytes: st.total_bytes,
                prev_ns: now_ns,
                isolated_chan: None,
                quiet_ticks: 0,
            });
            let dt_ns = now_ns.saturating_sub(rec.prev_ns).max(1_000_000_000);
            let dbytes = st.total_bytes.saturating_sub(rec.prev_bytes);
            let bps = dbytes.saturating_mul(1_000_000_000) / dt_ns;
            rec.prev_bytes = st.total_bytes;
            rec.prev_ns = now_ns;

            let bulk_flows = st.class_flows[TrafficClass::BulkElephant as usize];
            let is_bulker = bulk_flows > 0 && bps >= self.cfg.bulker_bytes_per_sec;
            if is_bulker {
                rec.quiet_ticks = 0;
                if rec.isolated_chan.is_none() {
                    to_isolate.push(*key);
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

        // Apply isolation for newly detected heavy bulkers.
        for key in to_isolate {
            if let Some(ch) = self.alloc_isolation_chan(key) {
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
                    let cir = (self.cfg.wan_up_mbit / 5).max(20);
                    let pir = if any_realtime {
                        (self.cfg.wan_up_mbit * 7 / 10).max(cir)
                    } else {
                        self.cfg.wan_up_mbit
                    };
                    if qdma.update_channel_rate(ch, cir, pir).is_ok() {
                        self.qdma_updates += 1;
                    }
                }
            }
        }

        // Release quiet bulkers and restore channel full line rate.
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
                let full = self.cfg.wan_up_mbit;
                if qdma.update_channel_rate(ch, full, full).is_ok() {
                    self.qdma_updates += 1;
                }
            }
        }

        for key in to_prune {
            self.hosts.remove(&key);
        }

        // Batched live PPE flow reweight (`992-60` CMD_REWEIGHT_BATCH) for newly classified
        // or re-classified flows observed in `xr_flow_stats` (bounded <= 32 reqs/tick).
        if self.cfg.ppe_genl && maps.available() {
            let flows = maps
                .list_classified_flows(AIROHA_PPE_MAX_REWEIGHT_BATCH * 2)
                .unwrap_or_default();
            // Up to AIROHA_PPE_MAX_REWEIGHT_BATCH (32) flows are submitted in
            // one Genl batch per tick; the kernel replies with a per-request
            // `matched_mask` so a permanently-unbound flow (e.g. SSH traffic
            // that never creates a PPE entry) only backs off itself and cannot
            // starve other flows from being cached as reweighted.
            let mut batch: Vec<AirohaPpeReweightReq> = Vec::new();
            let mut pending_marks: Vec<(XrFlowTupleKey, u8, u8)> = Vec::new();
            let mut sent = 0usize;
            for flow in flows {
                if sent >= AIROHA_PPE_MAX_REWEIGHT_BATCH {
                    break;
                }
                if let Some(&until) = self.reweight_miss_until.get(&flow.key) {
                    if self.tick_count < until {
                        continue;
                    }
                }
                let cls = TrafficClass::from_id(flow.cls_id).unwrap_or(TrafficClass::DefaultMixed);
                let qid = cls.qid();
                let dscp = if flow.cls_dscp <= 63 { flow.cls_dscp } else { cls.dscp() };
                let s_host = XrHostKey { family: flow.key.family, pad: [0; 3], ip: flow.key.saddr };
                let d_host = XrHostKey { family: flow.key.family, pad: [0; 3], ip: flow.key.daddr };
                let isolated_ch = self
                    .hosts
                    .get(&s_host)
                    .and_then(|h| h.isolated_chan)
                    .or_else(|| self.hosts.get(&d_host).and_then(|h| h.isolated_chan));
                let target_ch = isolated_ch.unwrap_or(0);
                if let Some(&(prev_qid, prev_ch, _)) = self.reweighted_flows.get(&flow.key) {
                    if prev_qid == qid && prev_ch == target_ch {
                        continue;
                    }
                }
                let mut flags = AIROHA_PPE_RW_F_BIDIR | AIROHA_PPE_RW_F_INCLUDE_PENDING;
                if target_ch != 0 {
                    flags |= AIROHA_PPE_RW_F_SET_CHAN;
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
                pending_marks.push((flow.key, qid, target_ch));
                sent += 1;
            }
            if !batch.is_empty() {
                // `pending_marks` is aligned 1:1 with `batch` (one request per
                // flow).  Consume them pairwise so every flow gets its own
                // applied/missed verdict.
                let marked: Vec<(AirohaPpeReweightReq, XrFlowTupleKey, u8, u8)> = batch
                    .into_iter()
                    .enumerate()
                    .map(|(i, req)| {
                        let (k, q, ch) = pending_marks[i];
                        (req, k, q, ch)
                    })
                    .collect();
                // One batched Genl request per tick (<= 32 entries) instead of
                // 32 single-entry requests: each request makes the kernel walk
                // the whole flow table, so per-flow submission would multiply
                // the cost of a 16K-entry table by 32.  The kernel reports a
                // `matched_mask` bit per request index, so each flow still
                // gets its own verdict: bit set -> cached as reweighted;
                // bit clear -> that flow has no PPE entry yet, back off for
                // 5 ticks so it cannot crowd out other flows.  Kernels without
                // the MATCHED attribute return mask 0: fall back to per-flow
                // submission only in that case.
                let reqs: Vec<AirohaPpeReweightReq> = marked.iter().map(|(r, _, _, _)| *r).collect();
                match ppe.reweight_batch(&reqs) {
                    Ok(res) if res.matched_present => {
                        // Current kernel always sends AIROHA_PPE_ATTR_MATCHED,
                        // so the per-request bitmap is authoritative even when
                        // it is all-zero (all flows missed): back those flows
                        // off without re-submitting them one by one.
                        self.ppe_reweights =
                            self.ppe_reweights.saturating_add(res.applied as u64);
                        for (i, (_req, k, q, ch)) in marked.iter().enumerate() {
                            let matched = (res.matched_mask & (1u32 << i)) != 0;
                            if matched {
                                self.reweighted_flows.insert(*k, (*q, *ch, self.tick_count));
                                self.reweight_miss_until.remove(k);
                            } else {
                                self.reweight_miss_until
                                    .insert(*k, self.tick_count.saturating_add(5));
                            }
                        }
                    }
                    Ok(_) => {
                        // Legacy kernel without AIROHA_PPE_ATTR_MATCHED: no
                        // per-request attribution, so fall back to one request
                        // per flow to keep each verdict attributable (cost is
                        // bounded by the 32-entry batch and only applies to
                        // older kernels).
                        for (req, k, q, ch) in marked {
                            match ppe.reweight_batch(std::slice::from_ref(&req)) {
                                Ok(r) => {
                                    self.ppe_reweights =
                                        self.ppe_reweights.saturating_add(r.applied as u64);
                                    if r.applied > 0 || r.matched_mask != 0 {
                                        self.reweighted_flows
                                            .insert(k, (q, ch, self.tick_count));
                                        self.reweight_miss_until.remove(&k);
                                    } else {
                                        self.reweight_miss_until
                                            .insert(k, self.tick_count.saturating_add(5));
                                    }
                                }
                                Err(_) => {
                                    self.reweight_miss_until
                                        .insert(k, self.tick_count.saturating_add(2));
                                }
                            }
                        }
                    }
                    Err(_) => {
                        for (_req, k, _q, _ch) in &marked {
                            self.reweight_miss_until
                                .insert(*k, self.tick_count.saturating_add(2));
                        }
                    }
                }
            }
            if self.reweighted_flows.len() > 2048 {
                let cutoff = self.tick_count.saturating_sub(120);
                self.reweighted_flows.retain(|_, (_, _, t)| *t >= cutoff);
            }
            if self.reweight_miss_until.len() > 2048 {
                let now_tick = self.tick_count;
                self.reweight_miss_until.retain(|_, until| *until > now_tick);
            }
        }

        // NPU Wi-Fi downlink congestion check -> single-writer MIB13 AQM toggle.
        let fe_drops = self.read_fe_drops();
        let fe_drop_delta = fe_drops.saturating_sub(self.last_fe_drops);
        self.last_fe_drops = fe_drops;

        if self.cfg.npu_aqm_dynamic {
            let mib24_depth = npu.get_mib(24).unwrap_or(0);
            let wifi_congested =
                mib24_depth >= self.cfg.wifi_congestion_mib24_thresh || fe_drop_delta > 100;
            let _ = self.aqm.evaluate(npu, wifi_congested, now_ns, self.cfg.dry_run);
        }

        let summary = AiQosTickSummary {
            tick: self.tick_count,
            heartbeat_ns: self.bpf_cfg.heartbeat_ns,
            active_hosts,
            isolated_hosts: self.used_chans.len(),
            ppe_reweights: self.ppe_reweights,
            ppe_migrations: self.ppe_migrations,
            qdma_updates: self.qdma_updates,
            mib13: self.aqm.current_mib13,
            aqm_congested: self.aqm.congested,
            fe_drops,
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
        // Immediately drop BPF delay-gate & flags (including XR_AIQOS_F_DRY_RUN)
        // for instant fail-open without waiting for the 10 s watchdog.
        if maps.available() {
            let mut failopen = self.bpf_cfg;
            failopen.flags = 0;
            failopen.heartbeat_ns = 0;
            let _ = maps.write_cfg(&failopen);
        }
        if self.htb_ready {
            let _ = qdma.teardown();
            self.htb_ready = false;
        }
    }
}

/// Atomic status.json write (`write .tmp` -> `rename`) so readers never observe partial JSON.
pub fn write_status_json_atomic(
    path: &Path,
    s: &AiQosTickSummary,
    isolated: &BTreeMap<u8, XrHostKey>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let hosts_json: Vec<String> = isolated
        .iter()
        .map(|(ch, k)| format!("{{\"chan\":{ch},\"ip\":\"{}\"}}", k.display_ip()))
        .collect();
    let body = format!(
        "{{\n  \"tick\": {},\n  \"heartbeat_ns\": {},\n  \"active_hosts\": {},\n  \"isolated_hosts\": {},\n  \"isolated\": [{}],\n  \"ppe_reweights\": {},\n  \"ppe_migrations\": {},\n  \"qdma_updates\": {},\n  \"mib13\": \"0x{:08x}\",\n  \"aqm_congested\": {},\n  \"fe_drops\": {},\n  \"bpf_metrics\": {{\n    \"pkts_seen\": {},\n    \"classified\": {},\n    \"dscp_rewrites\": {},\n    \"gated_held\": {},\n    \"failopen_bypass\": {},\n    \"rb_emitted\": {},\n    \"rb_drops\": {}\n  }}\n}}\n",
        s.tick,
        s.heartbeat_ns,
        s.active_hosts,
        s.isolated_hosts,
        hosts_json.join(","),
        s.ppe_reweights,
        s.ppe_migrations,
        s.qdma_updates,
        s.mib13,
        s.aqm_congested,
        s.fe_drops,
        s.metrics.pkts_seen,
        s.metrics.classified,
        s.metrics.dscp_rewrites,
        s.metrics.gated_held,
        s.metrics.failopen_bypass,
        s.metrics.rb_emitted,
        s.metrics.rb_drops,
    );
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))
}

pub fn run_self_test() -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("xr-aiqos-selftest-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let mut cfg = AiQosConfig::default();
    cfg.dry_run = false;
    cfg.status_path = tmp.join("status.json");
    let mut ctrl = AiQosController::new(cfg)?;
    let mut maps = MockBpfMaps::default();
    let mut ppe = MockPpeBackend::default();
    let mut qdma = MockQdmaBackend::default();
    let mut npu = MockTransport::new();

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
    // Tick 1 establishes baseline bytes; tick 2 injects 30 MB/s bulk burst.
    let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)?;
    maps.host_stats.get_mut(&host).unwrap().total_bytes = 30_000_000;
    let s2 = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)?;
    if s2.isolated_hosts != 1
        || ppe.reweights.is_empty()
        || ppe.migrations.len() != 1
        || qdma.updates.len() != 1
    {
        return Err("self-test failed: heavy bulker / flow reweight was not executed across BPF/PPE/QDMA".into());
    }
    if !maps.host_actions.contains_key(&host) {
        return Err("self-test failed: xr_host_chan_map not populated".into());
    }
    if npu.get_mib(13)? != MIB13_AQM_CONGESTED {
        return Err("self-test failed: MIB13 did not transition on mock congestion".into());
    }
    // Tick 3 writes status.json (every 2 ticks after tick 1).
    let _ = ctrl.tick(3_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu)?;
    let status_txt = fs::read_to_string(&ctrl.cfg.status_path)
        .map_err(|e| format!("self-test status.json missing: {e}"))?;
    if !status_txt.contains("192.168.1.88") {
        return Err("self-test status.json missing isolated host IP".into());
    }
    ctrl.shutdown(&mut maps, &mut qdma);
    if !qdma.torn_down || maps.cfg.flags != 0 {
        return Err("self-test failed: QDMA teardown or BPF fail-open did not run".into());
    }
    let _ = fs::remove_dir_all(&tmp);
    println!(
        "ai-qos self-test: PASS (bpf_nodes=64 isolated={} ppe_reweights={} ppe_migrations={} qdma_updates={} mib13=0x{:08x})",
        s2.isolated_hosts,
        ppe.reweights.len(),
        ppe.migrations.len(),
        qdma.updates.len(),
        s2.mib13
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
}

impl Drop for ShutdownGuard<'_> {
    fn drop(&mut self) {
        self.ctrl.shutdown(self.maps, self.qdma);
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
    };

    let limit = max_ticks.unwrap_or(u64::MAX);
    let mut loop_res: Result<(), String> = Ok(());
    for _ in 0..limit {
        if xr_sys::term_requested() {
            break;
        }
        let now = xr_sys::monotonic_ns().unwrap_or(0);
        if let Err(e) = guard.ctrl.tick(now, guard.maps, &mut *ppe, guard.qdma, npu) {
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
                    "Usage: xr-box ai-qos <daemon|status|replay FILE|self-test> [--dry-run|--live] [--mock-transport] [--wan-dev IF] [--wan-up-mbit N] [--wan-down-mbit N] [--ai-qos-gate] [--tree-conf PATH] [--status-file PATH] [--ticks N]"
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
        let tmp = std::env::temp_dir().join(format!("xr-aiqos-allmiss-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.status_path = tmp.join("status.json");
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
        let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        // Current kernel answered with MATCHED present: exactly one batch of 5,
        // no per-flow single-entry fallback.
        assert_eq!(ppe.batches, 1);
        assert_eq!(ppe.reqs, 5);
        assert!(ctrl.reweighted_flows.is_empty());
        assert_eq!(ctrl.reweight_miss_until.len(), 5);
        // Backed-off flows are skipped on the next tick.
        let _ = ctrl.tick(2_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(ppe.batches, 1);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dry_run_sets_dry_run_flag_and_gate_pkts_16() {
        let tmp = std::env::temp_dir().join(format!("xr-aiqos-dryrun-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        // Case 1: dry_run=true + ai_qos_gate=true MUST preserve XR_AIQOS_F_ENABLE_GATE
        // orthogonally while keeping DSCP and HOST_CHAN disabled.
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = true;
        cfg.ai_qos_gate = true;
        cfg.status_path = tmp.join("status.json");
        let mut ctrl = AiQosController::new(cfg).unwrap();
        assert_eq!(ctrl.bpf_cfg.gate_pkts, 16);
        assert_eq!(ctrl.bpf_cfg.flags, XR_AIQOS_F_DRY_RUN | XR_AIQOS_F_ENABLE_GATE);
        assert_eq!(ctrl.bpf_cfg.flags & XR_AIQOS_F_ENABLE_DSCP, 0);
        assert_eq!(ctrl.bpf_cfg.flags & XR_AIQOS_F_ENABLE_HOST_CHAN, 0);
        assert_ne!(ctrl.bpf_cfg.flags & XR_AIQOS_F_ENABLE_GATE, 0);

        // Case 2: dry_run=true + ai_qos_gate=false sets only XR_AIQOS_F_DRY_RUN.
        let mut cfg_nogate = AiQosConfig::default();
        cfg_nogate.dry_run = true;
        cfg_nogate.ai_qos_gate = false;
        let ctrl_nogate = AiQosController::new(cfg_nogate).unwrap();
        assert_eq!(ctrl_nogate.bpf_cfg.flags, XR_AIQOS_F_DRY_RUN);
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

        // Tick 1: dry_run MUST upload model nodes and push DRY_RUN|ENABLE_GATE + heartbeat_ns,
        // while keeping xr_host_chan_map completely untouched.
        let _ = ctrl.tick(1_000_000_000, &mut maps, &mut ppe, &mut qdma, &mut npu).unwrap();
        assert_eq!(maps.model_upload_count, 1);
        assert_eq!(maps.cfg.flags, XR_AIQOS_F_DRY_RUN | XR_AIQOS_F_ENABLE_GATE);
        assert!(maps.cfg.heartbeat_ns > 0);
        assert_eq!(maps.heartbeat_updates, 1);
        assert!(maps.host_actions.is_empty());

        // Shutdown: dry_run MUST clear flags and heartbeat_ns in kernel map.
        ctrl.shutdown(&mut maps, &mut qdma);
        assert_eq!(maps.cfg.flags, 0);
        assert_eq!(maps.cfg.heartbeat_ns, 0);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn map_generation_change_reuploads_model_and_resyncs_host_actions() {
        let tmp = std::env::temp_dir().join(format!("xr-aiqos-reload-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let mut cfg = AiQosConfig::default();
        cfg.dry_run = false;
        cfg.bulker_bytes_per_sec = 1_000_000;
        cfg.status_path = tmp.join("status.json");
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
        let _ = fs::remove_dir_all(&tmp);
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
}
