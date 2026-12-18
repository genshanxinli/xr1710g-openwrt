//! Contract C: 6-Class WRR4-Aligned Fixed-Point Micro-ML Engine & BPF Tree Compiler.
//!
//! Zero floating point, zero external crates, `#![forbid(unsafe_code)]`.
//! - Maps 6 traffic classes strictly to `TC_SCH_WRR4` queues (proxies NEVER enter SP Q4..Q7).
//! - Compiles external `/etc/xr-npud/ai-qos-tree.conf` or calibrated built-in 8-tree forest
//!   into 64 `XrTreeNode` entries for `xr_model_nodes` with bounds + acyclicity checks.
//! - Maintains a bounded 4,096-entry flow table with asymmetric hysteresis:
//!   - Promotion into SP (`Q6/Q7`): `confidence >= 800‰` + 2 consecutive confirmations +
//!     rate/byte ceiling + hard QUIC full-frame guardrail.
//!   - Demotion into `BulkElephant (Q0)`: 0-delay immediate demotion.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::bpf_maps::{
    AF_INET, XR_FLOW_EVENT_MAGIC, XR_FLOW_EVENT_VERSION, XR_FLOW_EVT_EARLY_8,
    XR_FLOW_EVT_ELEPHANT, XR_MODEL_NODE_COUNT, XR_NODES_PER_TREE, XR_TREE_COUNT, XrFlowEvent,
    XrHostKey, XrTreeNode,
};
use crate::common::ipv4_to_u32;

pub const DEFAULT_TREE_CONF_PATH: &str = "/etc/xr-npud/ai-qos-tree.conf";
pub const MAX_TRACKED_FLOWS: usize = 4096;
pub const NUM_FEATURES: usize = 14;
pub const SP_PROMOTE_CONFIDENCE_PM: u16 = 800;
pub const SP_CONFIRM_STREAK: u8 = 2;

// Rate / byte caps guarding Strict Priority queues (Q7 / Q6).
const GAMING_VOIP_MAX_BPS: u64 = 256 * 1024; // 256 KB/s (~2 Mbps)
const CONTROL_MAX_BYTES: u64 = 64 * 1024; // 64 KiB

/// Exact 6-class WRR4 mapping from Wave 9 §0.2 Contract C.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum TrafficClass {
    RealtimeGamingVoip = 0, // QID 7 (SP), DSCP 46 (EF)
    InteractiveControl = 1, // QID 6 (SP), DSCP 34 (AF41)
    InteractiveProxy = 2,   // QID 3 (WRR w=8), DSCP 26 (AF31) — NEVER SP!
    StreamingVideo = 3,     // QID 2 (WRR w=4), DSCP 18 (AF21)
    DefaultMixed = 4,       // QID 1 (WRR w=2), DSCP 0  (CS0)
    BulkElephant = 5,       // QID 0 (WRR w=1), DSCP 8  (CS1)
}

impl TrafficClass {
    pub const fn from_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::RealtimeGamingVoip),
            1 => Some(Self::InteractiveControl),
            2 => Some(Self::InteractiveProxy),
            3 => Some(Self::StreamingVideo),
            4 => Some(Self::DefaultMixed),
            5 => Some(Self::BulkElephant),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub const fn qid(self) -> u8 {
        match self {
            Self::RealtimeGamingVoip => 7,
            Self::InteractiveControl => 6,
            Self::InteractiveProxy => 3,
            Self::StreamingVideo => 2,
            Self::DefaultMixed => 1,
            Self::BulkElephant => 0,
        }
    }

    pub const fn dscp(self) -> u8 {
        match self {
            Self::RealtimeGamingVoip => 46, // EF
            Self::InteractiveControl => 34, // AF41
            Self::InteractiveProxy => 26,   // AF31
            Self::StreamingVideo => 18,     // AF21
            Self::DefaultMixed => 0,        // CS0
            Self::BulkElephant => 8,        // CS1
        }
    }

    pub const fn is_strict_priority(self) -> bool {
        matches!(self, Self::RealtimeGamingVoip | Self::InteractiveControl)
    }

    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::RealtimeGamingVoip => "RealtimeGamingVoip",
            Self::InteractiveControl => "InteractiveControl",
            Self::InteractiveProxy => "InteractiveProxy",
            Self::StreamingVideo => "StreamingVideo",
            Self::DefaultMixed => "DefaultMixed",
            Self::BulkElephant => "BulkElephant",
        }
    }
}

/// Fixed-point integer 14-dimensional feature vector (0 floating point).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlowFeatures {
    pub v: [i32; NUM_FEATURES],
    pub rate_bps: u64,
    pub total_bytes: u64,
    pub total_packets: u64,
    pub sport_host: u16,
    pub dport_host: u16,
    pub dscp: u8,
}

pub const FEAT_PROTO: usize = 0;
pub const FEAT_LEN_MEAN: usize = 1;
#[allow(dead_code)]
pub const FEAT_LEN_STD: usize = 2;
#[allow(dead_code)]
pub const FEAT_LEN_MIN: usize = 3;
pub const FEAT_LEN_MAX: usize = 4;
pub const FEAT_LEN_SPAN: usize = 5;
pub const FEAT_HIST_SMALL_PM: usize = 6;
#[allow(dead_code)]
pub const FEAT_HIST_MED_PM: usize = 7;
pub const FEAT_HIST_LARGE_PM: usize = 8;
pub const FEAT_HIST_MTU_PM: usize = 9;
pub const FEAT_IAT_MEAN_US: usize = 10;
#[allow(dead_code)]
pub const FEAT_IAT_JITTER_PM: usize = 11;
pub const FEAT_PKT_SYM_PM: usize = 12;
pub const FEAT_BYTE_ASYM_PM: usize = 13;

/// Integer square root (Newton-Raphson, exact floor(sqrt(x))).
pub fn isqrt_u64(x: u64) -> u64 {
    if x < 2 {
        return x;
    }
    let mut hi = 1u64 << ((64 - x.leading_zeros() + 1) / 2);
    loop {
        let next = (hi + x / hi) >> 1;
        if next >= hi {
            return hi;
        }
        hi = next;
    }
}

fn clamp_i32(v: u64) -> i32 {
    v.min(i32::MAX as u64) as i32
}

/// Extract 14 pure-integer features from a 192 B `XrFlowEvent`.
/// Uses `sample_packets` (<= 16 window) as the denominator for sampled sums,
/// matching kernel `xr1710g_microtree.h` Contract C semantics.
pub fn extract_features(ev: &XrFlowEvent) -> FlowFeatures {
    let sp = if ev.sample_packets > 0 { ev.sample_packets as u64 } else { 1 };
    let len_mean = ev.len_sum / sp;
    let mean_sq = ev.len_sq_sum / sp;
    let var = mean_sq.saturating_sub(len_mean.saturating_mul(len_mean));
    let len_std = isqrt_u64(var);
    let len_min = ev.len_min as u64;
    let len_max = ev.len_max as u64;
    let len_span = len_max.saturating_sub(len_min);

    let hist_sum = (ev.len_hist[0] as u64)
        + (ev.len_hist[1] as u64)
        + (ev.len_hist[2] as u64)
        + (ev.len_hist[3] as u64);
    let hden = hist_sum.max(1);
    let h_small = (ev.len_hist[0] as u64) * 1000 / hden;
    let h_med = (ev.len_hist[1] as u64) * 1000 / hden;
    let h_large = (ev.len_hist[2] as u64) * 1000 / hden;
    let h_mtu = (ev.len_hist[3] as u64) * 1000 / hden;

    let (iat_mean_us, iat_jitter_pm) = if sp > 1 {
        let iat_mean_ns = ev.iat_sum_ns / (sp - 1);
        let iat_min_norm = if ev.iat_min_ns == u64::MAX { 0 } else { ev.iat_min_ns };
        let iat_span = ev.iat_max_ns.saturating_sub(iat_min_norm);
        (iat_mean_ns / 1000, iat_span.saturating_mul(1000) / iat_mean_ns.max(1))
    } else {
        (0, 0)
    };

    let fp = ev.fwd_packets as u64;
    let rp = ev.rev_packets as u64;
    let pkt_sym_pm = fp.min(rp).saturating_mul(1000) / fp.max(rp).max(1);

    let fb = ev.fwd_bytes;
    let rb = ev.rev_bytes;
    let byte_asym_pm = fb.abs_diff(rb).saturating_mul(1000) / (fb + rb).max(1);

    let dur_ns = ev.last_seen_ns.saturating_sub(ev.first_seen_ns).max(1_000_000);
    let rate_bps = ev.bytes.saturating_mul(1_000_000_000) / dur_ns;

    FlowFeatures {
        v: [
            ev.proto as i32,
            clamp_i32(len_mean),
            clamp_i32(len_std),
            clamp_i32(len_min),
            clamp_i32(len_max),
            clamp_i32(len_span),
            clamp_i32(h_small),
            clamp_i32(h_med),
            clamp_i32(h_large),
            clamp_i32(h_mtu),
            clamp_i32(iat_mean_us),
            clamp_i32(iat_jitter_pm),
            clamp_i32(pkt_sym_pm),
            clamp_i32(byte_asym_pm),
        ],
        rate_bps,
        total_bytes: ev.bytes,
        total_packets: ev.packets,
        sport_host: u16::from_be_bytes(ev.sport.to_ne_bytes()),
        dport_host: u16::from_be_bytes(ev.dport.to_ne_bytes()),
        dscp: ev.dscp & 0x3F,
    }
}

fn leaf(cls: TrafficClass, confidence_pm: u16) -> XrTreeNode {
    XrTreeNode {
        threshold: 0,
        feat_idx: 0,
        is_leaf: 1,
        left_idx: 0,
        right_idx: 0,
        leaf_class: cls as u8,
        leaf_dscp: cls.dscp(),
        confidence_pm,
        reserved: 0,
    }
}

fn split(feat_idx: usize, threshold: i32, left: u8, right: u8) -> XrTreeNode {
    XrTreeNode {
        threshold,
        feat_idx: feat_idx as u8,
        is_leaf: 0,
        left_idx: left,
        right_idx: right,
        leaf_class: 0,
        leaf_dscp: 0,
        confidence_pm: 0,
        reserved: 0,
    }
}

/// Built-in calibrated 8-tree fixed-point forest (64 nodes = 8 trees × 8 slots, depth <= 3).
/// Designed to align identically with Contract C BPF `xr_model_nodes` evaluation.
pub fn builtin_calibrated_forest() -> [XrTreeNode; XR_MODEL_NODE_COUNT] {
    let mut n = [leaf(TrafficClass::DefaultMixed, 0); XR_MODEL_NODE_COUNT];

    // Tree 0: Realtime VoIP / Gaming (UDP small/medium packets, steady cadence)
    n[0] = split(FEAT_PROTO, 16, 1, 2); // <=16 TCP else UDP
    n[1] = split(FEAT_LEN_MEAN, 140, 4, 5);
    n[2] = split(FEAT_HIST_MTU_PM, 150, 3, 6);
    n[3] = split(FEAT_LEN_MEAN, 320, 7, 5);
    n[4] = leaf(TrafficClass::InteractiveControl, 820);
    n[5] = leaf(TrafficClass::DefaultMixed, 550);
    n[6] = leaf(TrafficClass::StreamingVideo, 780);
    n[7] = leaf(TrafficClass::RealtimeGamingVoip, 880);

    // Tree 1: Bulk Elephant detector (MTU-heavy, asymmetric bytes)
    let b = 8;
    n[b] = split(FEAT_HIST_MTU_PM, 650, 1, 2);
    n[b + 1] = split(FEAT_LEN_MEAN, 950, 3, 4);
    n[b + 2] = split(FEAT_BYTE_ASYM_PM, 650, 5, 6);
    n[b + 3] = leaf(TrafficClass::DefaultMixed, 520);
    n[b + 4] = leaf(TrafficClass::StreamingVideo, 760);
    n[b + 5] = leaf(TrafficClass::StreamingVideo, 720);
    n[b + 6] = leaf(TrafficClass::BulkElephant, 920);

    // Tree 2: Interactive Control (DNS / SSH / ACKs: small frames, low span)
    let b = 16;
    n[b] = split(FEAT_LEN_MAX, 240, 1, 2);
    n[b + 1] = split(FEAT_HIST_SMALL_PM, 600, 3, 4);
    n[b + 2] = leaf(TrafficClass::DefaultMixed, 500);
    n[b + 3] = leaf(TrafficClass::RealtimeGamingVoip, 740);
    n[b + 4] = leaf(TrafficClass::InteractiveControl, 900);

    // Tree 3: Interactive Proxy / Cloud Gaming / Conferencing (bimodal/medium-large symmetric -> WRR Q3, NEVER SP!)
    let b = 24;
    n[b] = split(FEAT_PKT_SYM_PM, 450, 1, 2);
    n[b + 1] = split(FEAT_HIST_MTU_PM, 700, 3, 4);
    n[b + 2] = split(FEAT_LEN_MEAN, 300, 5, 6);
    n[b + 3] = leaf(TrafficClass::StreamingVideo, 720);
    n[b + 4] = leaf(TrafficClass::BulkElephant, 880);
    n[b + 5] = leaf(TrafficClass::RealtimeGamingVoip, 840);
    n[b + 6] = leaf(TrafficClass::InteractiveProxy, 860);

    // Tree 4: Streaming Video & QUIC Video (high large+MTU share, moderate asymmetry, medium IAT)
    let b = 32;
    n[b] = split(FEAT_LEN_MEAN, 650, 1, 2);
    n[b + 1] = split(FEAT_LEN_MEAN, 260, 3, 4);
    n[b + 2] = split(FEAT_IAT_MEAN_US, 1200, 5, 6);
    n[b + 3] = leaf(TrafficClass::InteractiveControl, 760);
    n[b + 4] = leaf(TrafficClass::InteractiveProxy, 820);
    n[b + 5] = leaf(TrafficClass::BulkElephant, 890);
    n[b + 6] = leaf(TrafficClass::StreamingVideo, 850);

    // Tree 5: Cloud Gaming vs Bulk differentiator (UDP + low IAT jitter + large/MTU frames -> Video/Proxy, NOT Bulk!)
    let b = 40;
    n[b] = split(FEAT_PROTO, 16, 1, 2);
    n[b + 1] = split(FEAT_BYTE_ASYM_PM, 750, 3, 4);
    n[b + 2] = split(FEAT_HIST_LARGE_PM, 250, 5, 6);
    n[b + 3] = leaf(TrafficClass::InteractiveProxy, 790);
    n[b + 4] = leaf(TrafficClass::BulkElephant, 860);
    n[b + 5] = leaf(TrafficClass::RealtimeGamingVoip, 820);
    n[b + 6] = leaf(TrafficClass::StreamingVideo, 830);

    // Tree 6: Bimodal / Proxy Multiplexed Tunnel (wide len_span + high std -> WRR InteractiveProxy Q3)
    let b = 48;
    n[b] = split(FEAT_LEN_SPAN, 700, 1, 2);
    n[b + 1] = split(FEAT_LEN_MEAN, 180, 3, 4);
    n[b + 2] = split(FEAT_BYTE_ASYM_PM, 720, 5, 6);
    n[b + 3] = leaf(TrafficClass::InteractiveControl, 800);
    n[b + 4] = leaf(TrafficClass::DefaultMixed, 540);
    n[b + 5] = leaf(TrafficClass::InteractiveProxy, 870);
    n[b + 6] = leaf(TrafficClass::BulkElephant, 820);

    // Tree 7: High-throughput Burst / Low-IAT Elephant Confirmation
    let b = 56;
    n[b] = split(FEAT_IAT_MEAN_US, 800, 1, 2);
    n[b + 1] = split(FEAT_LEN_MEAN, 1050, 3, 4);
    n[b + 2] = split(FEAT_LEN_MEAN, 280, 5, 6);
    n[b + 3] = leaf(TrafficClass::InteractiveProxy, 720);
    n[b + 4] = leaf(TrafficClass::BulkElephant, 930);
    n[b + 5] = leaf(TrafficClass::RealtimeGamingVoip, 850);
    n[b + 6] = leaf(TrafficClass::StreamingVideo, 780);

    n
}

/// Validate a 64-node forest for bounds, valid classes/DSCPs, and strict DAG acyclicity
/// (`left_idx > local_idx` and `right_idx > local_idx` within each 8-node tree).
pub fn validate_forest(nodes: &[XrTreeNode; XR_MODEL_NODE_COUNT]) -> Result<(), String> {
    for t in 0..XR_TREE_COUNT {
        let base = t * XR_NODES_PER_TREE;
        for local in 0..XR_NODES_PER_TREE {
            let nd = nodes[base + local];
            if nd.is_leaf != 0 {
                let Some(cls) = TrafficClass::from_id(nd.leaf_class) else {
                    return Err(format!("tree {t} node {local}: invalid class {}", nd.leaf_class));
                };
                if nd.leaf_dscp > 63 {
                    return Err(format!("tree {t} node {local}: dscp {} > 63", nd.leaf_dscp));
                }
                if cls == TrafficClass::InteractiveProxy && nd.leaf_dscp >= 34 {
                    return Err(format!(
                        "tree {t} node {local}: InteractiveProxy must not use SP DSCP {}",
                        nd.leaf_dscp
                    ));
                }
            } else {
                if nd.feat_idx as usize >= NUM_FEATURES {
                    return Err(format!(
                        "tree {t} node {local}: feat_idx {} >= {NUM_FEATURES}",
                        nd.feat_idx
                    ));
                }
                if (nd.left_idx as usize) <= local
                    || (nd.left_idx as usize) >= XR_NODES_PER_TREE
                    || (nd.right_idx as usize) <= local
                    || (nd.right_idx as usize) >= XR_NODES_PER_TREE
                {
                    return Err(format!(
                        "tree {t} node {local}: child indices ({},{}) violate strict acyclic bounds ({}..{})",
                        nd.left_idx,
                        nd.right_idx,
                        local + 1,
                        XR_NODES_PER_TREE
                    ));
                }
            }
        }
        // Enforce strict max depth <= 3 from root (matches kernel 4-step unrolled evaluator).
        let mut stack: Vec<(usize, u8)> = vec![(0, 0)];
        while let Some((local, depth)) = stack.pop() {
            let nd = nodes[base + local];
            if nd.is_leaf != 0 {
                continue;
            }
            if depth >= 3 {
                return Err(format!(
                    "tree {t} node {local}: split at depth {depth} exceeds max depth 3"
                ));
            }
            stack.push((nd.left_idx as usize, depth + 1));
            stack.push((nd.right_idx as usize, depth + 1));
        }
    }
    Ok(())
}

/// Compile an external text config (`/etc/xr-npud/ai-qos-tree.conf`) into 64 `XrTreeNode`s.
/// Line format (comments `#` and blank lines ignored):
///   `split <tree 0..7> <node 0..7> <feat 0..13> <threshold> <left 1..7> <right 1..7>`
///   `leaf  <tree 0..7> <node 0..7> <class 0..5> <dscp 0..63> <confidence_pm 0..1000>`
pub fn compile_tree_config(text: &str) -> Result<[XrTreeNode; XR_MODEL_NODE_COUNT], String> {
    let mut nodes = builtin_calibrated_forest();
    let mut seen_any = false;
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        seen_any = true;
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.first().copied() {
            Some("split") if parts.len() == 7 => {
                let t: usize = parts[1].parse().map_err(|_| format!("line {}: bad tree", lineno + 1))?;
                let idx: usize = parts[2].parse().map_err(|_| format!("line {}: bad node", lineno + 1))?;
                let feat: usize = parts[3].parse().map_err(|_| format!("line {}: bad feat", lineno + 1))?;
                let thr: i32 = parts[4].parse().map_err(|_| format!("line {}: bad threshold", lineno + 1))?;
                let l: u8 = parts[5].parse().map_err(|_| format!("line {}: bad left", lineno + 1))?;
                let r: u8 = parts[6].parse().map_err(|_| format!("line {}: bad right", lineno + 1))?;
                if t >= XR_TREE_COUNT || idx >= XR_NODES_PER_TREE {
                    return Err(format!("line {}: tree/node out of range", lineno + 1));
                }
                nodes[t * XR_NODES_PER_TREE + idx] = split(feat, thr, l, r);
            }
            Some("leaf") if parts.len() == 6 => {
                let t: usize = parts[1].parse().map_err(|_| format!("line {}: bad tree", lineno + 1))?;
                let idx: usize = parts[2].parse().map_err(|_| format!("line {}: bad node", lineno + 1))?;
                let cls_id: u8 = parts[3].parse().map_err(|_| format!("line {}: bad class", lineno + 1))?;
                let dscp: u8 = parts[4].parse().map_err(|_| format!("line {}: bad dscp", lineno + 1))?;
                let conf: u16 = parts[5].parse().map_err(|_| format!("line {}: bad conf", lineno + 1))?;
                if t >= XR_TREE_COUNT || idx >= XR_NODES_PER_TREE {
                    return Err(format!("line {}: tree/node out of range", lineno + 1));
                }
                nodes[t * XR_NODES_PER_TREE + idx] = XrTreeNode {
                    threshold: 0,
                    feat_idx: 0,
                    is_leaf: 1,
                    left_idx: 0,
                    right_idx: 0,
                    leaf_class: cls_id,
                    leaf_dscp: dscp,
                    confidence_pm: conf.min(1000),
                    reserved: 0,
                };
            }
            _ => return Err(format!("line {}: invalid directive '{line}'", lineno + 1)),
        }
    }
    if !seen_any {
        return Ok(nodes);
    }
    validate_forest(&nodes)?;
    Ok(nodes)
}

pub fn load_or_builtin_forest(path: &Path) -> Result<[XrTreeNode; XR_MODEL_NODE_COUNT], String> {
    if path.exists() {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        compile_tree_config(&text)
    } else {
        let f = builtin_calibrated_forest();
        validate_forest(&f)?;
        Ok(f)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawPrediction {
    pub class: TrafficClass,
    pub confidence_pm: u16,
    pub guardrail_applied: bool,
}

/// Evaluate the 8-tree fixed-point forest + deterministic hard guardrails.
pub fn predict_forest(
    nodes: &[XrTreeNode; XR_MODEL_NODE_COUNT],
    feat: &FlowFeatures,
) -> RawPrediction {
    // Fast deterministic rules for well-known control protocols (DNS 53, NTP 123).
    if (feat.dport_host == 53 || feat.sport_host == 53 || feat.dport_host == 123 || feat.sport_host == 123)
        && feat.total_bytes <= CONTROL_MAX_BYTES
    {
        return RawPrediction {
            class: TrafficClass::InteractiveControl,
            confidence_pm: 960,
            guardrail_applied: false,
        };
    }

    let mut votes = [0u32; 6];
    let mut vote_cnt = [0u32; 6];
    let mut total_w = 0u32;
    for t in 0..XR_TREE_COUNT {
        let base = t * XR_NODES_PER_TREE;
        let mut idx = 0usize;
        for _depth in 0..4 {
            let nd = nodes[base + idx];
            if nd.is_leaf != 0 {
                let c = (nd.leaf_class as usize).min(5);
                let w = (nd.confidence_pm as u32).max(1);
                votes[c] += w;
                vote_cnt[c] += 1;
                total_w += w;
                break;
            }
            let fval = feat.v[(nd.feat_idx as usize).min(NUM_FEATURES - 1)];
            idx = if fval <= nd.threshold {
                (nd.left_idx as usize).min(XR_NODES_PER_TREE - 1)
            } else {
                (nd.right_idx as usize).min(XR_NODES_PER_TREE - 1)
            };
        }
    }

    let mut best_c = 4usize;
    let mut best_w = 0u32;
    for (c, &w) in votes.iter().enumerate() {
        if w > best_w {
            best_w = w;
            best_c = c;
        }
    }
    let mut class = TrafficClass::from_id(best_c as u8).unwrap_or(TrafficClass::DefaultMixed);
    let share_pm = if total_w > 0 { (best_w * 1000) / total_w } else { 500 };
    let mean_leaf_pm = if vote_cnt[best_c] > 0 { best_w / vote_cnt[best_c] } else { 500 };
    let mut confidence_pm = if share_pm >= 600 {
        mean_leaf_pm.min(1000) as u16
    } else {
        share_pm.min(1000) as u16
    };
    let mut guardrail_applied = false;

    // Hard Guardrail 1 (Contract C): QUIC / UDP large-frame anti-misclassification!
    // UDP && (hist_mtu_pm + hist_large_pm >= 400) MUST NEVER enter RealtimeGamingVoip (Q7 SP).
    let udp_large_mtu = feat.v[FEAT_PROTO] == 17
        && (feat.v[FEAT_HIST_MTU_PM] + feat.v[FEAT_HIST_LARGE_PM] >= 400);
    if udp_large_mtu && class == TrafficClass::RealtimeGamingVoip {
        guardrail_applied = true;
        if feat.v[FEAT_BYTE_ASYM_PM] >= 750 && feat.v[FEAT_HIST_MTU_PM] >= 650 {
            class = TrafficClass::BulkElephant;
        } else if feat.v[FEAT_PKT_SYM_PM] >= 450 {
            class = TrafficClass::InteractiveProxy;
        } else {
            class = TrafficClass::StreamingVideo;
        }
        confidence_pm = confidence_pm.max(820);
    }

    // Hard Guardrail 2: Rate/byte ceiling on Strict Priority classes (Q7/Q6).
    if class == TrafficClass::RealtimeGamingVoip && feat.rate_bps > GAMING_VOIP_MAX_BPS {
        guardrail_applied = true;
        class = TrafficClass::InteractiveProxy;
    } else if class == TrafficClass::InteractiveControl && feat.total_bytes > CONTROL_MAX_BYTES {
        guardrail_applied = true;
        class = TrafficClass::InteractiveProxy;
    }

    // Hard Guardrail 3: Sustained heavy elephant (large bytes + MTU-dominated + asymmetric) -> BulkElephant.
    if feat.total_bytes >= 1_048_576
        && feat.v[FEAT_HIST_MTU_PM] >= 700
        && feat.v[FEAT_BYTE_ASYM_PM] >= 700
    {
        class = TrafficClass::BulkElephant;
        confidence_pm = confidence_pm.max(920);
    }

    RawPrediction {
        class,
        confidence_pm,
        guardrail_applied,
    }
}

/// Canonical 5-tuple key for bounded flow hysteresis tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct FlowKey {
    pub family: u8,
    pub proto: u8,
    pub saddr: [u32; 4],
    pub daddr: [u32; 4],
    pub sport: u16,
    pub dport: u16,
}

impl FlowKey {
    pub fn from_event(ev: &XrFlowEvent) -> Self {
        Self {
            family: ev.family,
            proto: ev.proto,
            saddr: ev.saddr,
            daddr: ev.daddr,
            sport: ev.sport,
            dport: ev.dport,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FlowState {
    committed: TrafficClass,
    pending_sp: Option<TrafficClass>,
    sp_streak: u8,
    last_seen_ns: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowDecision {
    pub class: TrafficClass,
    pub raw_class: TrafficClass,
    pub confidence_pm: u16,
    pub changed: bool,
    pub guardrail_applied: bool,
}

/// Full Micro-ML engine with 8-tree forest + 4,096-entry asymmetric hysteresis table.
pub struct MicroMlEngine {
    pub nodes: [XrTreeNode; XR_MODEL_NODE_COUNT],
    flows: BTreeMap<FlowKey, FlowState>,
}

impl MicroMlEngine {
    pub fn new(nodes: [XrTreeNode; XR_MODEL_NODE_COUNT]) -> Result<Self, String> {
        validate_forest(&nodes)?;
        Ok(Self {
            nodes,
            flows: BTreeMap::new(),
        })
    }

    pub fn with_builtin() -> Self {
        Self::new(builtin_calibrated_forest()).expect("builtin forest must be valid")
    }

    #[allow(dead_code)]
    pub fn tracked_flows(&self) -> usize {
        self.flows.len()
    }

    fn evict_oldest_if_full(&mut self) {
        if self.flows.len() < MAX_TRACKED_FLOWS {
            return;
        }
        if let Some((&oldest_key, _)) = self.flows.iter().min_by_key(|(_, st)| st.last_seen_ns) {
            self.flows.remove(&oldest_key);
        }
    }

    /// Classify an `XrFlowEvent` applying asymmetric hysteresis:
    /// - Demotion to `BulkElephant` is immediate (0 delay).
    /// - Promotion into SP (`Q6/Q7`) requires `confidence >= 800‰` and 2 consecutive samples.
    pub fn classify_event(&mut self, ev: &XrFlowEvent) -> FlowDecision {
        let feat = extract_features(ev);
        let pred = predict_forest(&self.nodes, &feat);
        let key = FlowKey::from_event(ev);

        if !self.flows.contains_key(&key) {
            self.evict_oldest_if_full();
        }
        let st = self.flows.entry(key).or_insert(FlowState {
            committed: TrafficClass::DefaultMixed,
            pending_sp: None,
            sp_streak: 0,
            last_seen_ns: ev.ts_ns,
        });
        let prev = st.committed;
        st.last_seen_ns = ev.ts_ns;

        if pred.class == TrafficClass::BulkElephant || ev.event_type == XR_FLOW_EVT_ELEPHANT {
            // Immediate 0-delay demotion to BulkElephant.
            st.committed = TrafficClass::BulkElephant;
            st.pending_sp = None;
            st.sp_streak = 0;
        } else if pred.class.is_strict_priority() {
            if st.committed == pred.class {
                st.pending_sp = None;
                st.sp_streak = SP_CONFIRM_STREAK;
            } else if pred.confidence_pm >= SP_PROMOTE_CONFIDENCE_PM {
                if st.pending_sp == Some(pred.class) {
                    st.sp_streak = st.sp_streak.saturating_add(1);
                } else {
                    st.pending_sp = Some(pred.class);
                    st.sp_streak = 1;
                }
                if st.sp_streak >= SP_CONFIRM_STREAK {
                    st.committed = pred.class;
                    st.pending_sp = None;
                } else if st.committed == TrafficClass::DefaultMixed {
                    // Stage safely in WRR InteractiveProxy (Q3) while awaiting 2nd SP confirmation.
                    st.committed = TrafficClass::InteractiveProxy;
                }
            } else {
                // Insufficient confidence for SP: place in WRR InteractiveProxy (Q3).
                st.pending_sp = None;
                st.sp_streak = 0;
                st.committed = TrafficClass::InteractiveProxy;
            }
        } else {
            st.pending_sp = None;
            st.sp_streak = 0;
            st.committed = pred.class;
        }

        FlowDecision {
            class: st.committed,
            raw_class: pred.class,
            confidence_pm: pred.confidence_pm,
            changed: st.committed != prev,
            guardrail_applied: pred.guardrail_applied,
        }
    }
}

/// Minimal zero-dependency NDJSON line parser for `xr-box ai-qos replay <file>`.
/// Supports both the native nested `xr1710g_flowsense_output.c` schema
/// (`"len":{...}`, `"iat_ns":{...}`, `"dir":{...}`, `"l2":{...}`) and flat test lines.
pub fn parse_ndjson_event(line: &str) -> Result<XrFlowEvent, String> {
    let find_u64_in = |scope: &str, k: &str| -> Option<u64> {
        let pat = format!("\"{k}\"");
        let p = scope.find(&pat)?;
        let rest = &scope[p + pat.len()..];
        let c = rest.find(':')?;
        let after = rest[c + 1..].trim_start();
        let digits: String = after.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if digits.is_empty() { None } else { digits.parse::<u64>().ok() }
    };
    let find_obj = |parent_key: &str| -> Option<&str> {
        let pat = format!("\"{parent_key}\"");
        let p = line.find(&pat)?;
        let rest = &line[p + pat.len()..];
        let lb = rest.find('{')?;
        let mut depth = 0usize;
        for (idx, ch) in rest[lb..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(&rest[lb..=lb + idx]);
                    }
                }
                _ => {}
            }
        }
        None
    };
    let get_u64 = |k: &str| -> u64 { find_u64_in(line, k).unwrap_or(0) };
    let get_nested_or_flat = |obj: Option<&str>, nested_k: &str, flat_k: &str| -> u64 {
        if let Some(sub) = obj {
            if let Some(v) = find_u64_in(sub, nested_k) {
                return v;
            }
        }
        find_u64_in(line, flat_k).unwrap_or(0)
    };
    let get_str = |k: &str| -> Option<String> {
        let pat = format!("\"{k}\"");
        let p = line.find(&pat)?;
        let rest = &line[p + pat.len()..];
        let c = rest.find(':')?;
        let after = rest[c + 1..].trim_start().strip_prefix('"')?;
        let end = after.find('"')?;
        Some(after[..end].to_string())
    };
    let parse_ip = |k: &str| -> [u32; 4] {
        if let Some(s) = get_str(k) {
            if let Ok(v) = ipv4_to_u32(&s) {
                return XrHostKey::from_ipv4_octets(v.to_be_bytes()).ip;
            }
        }
        [0; 4]
    };
    let len_obj = find_obj("len");
    let iat_obj = find_obj("iat_ns");
    let dir_obj = find_obj("dir");
    let l2_obj = find_obj("l2");

    let parse_hist = || -> [u16; 4] {
        let (scope, pat) = if let Some(sub) = len_obj {
            (sub, "\"hist\"")
        } else {
            (line, "\"len_hist\"")
        };
        let Some(p) = scope.find(pat) else { return [0; 4]; };
        let rest = &scope[p + pat.len()..];
        let Some(lb) = rest.find('[') else { return [0; 4]; };
        let Some(rb) = rest[lb..].find(']') else { return [0; 4]; };
        let mut h = [0u16; 4];
        for (i, tok) in rest[lb + 1..lb + rb].split(',').take(4).enumerate() {
            h[i] = tok.trim().parse::<u16>().unwrap_or(0);
        }
        h
    };

    let packets = get_u64("packets").max(1);
    let bytes = get_u64("bytes");
    let sp_raw = get_u64("sample_packets") as u32;
    let sample_packets = if sp_raw > 0 { sp_raw } else { packets.min(16) as u32 };
    let len_min = get_nested_or_flat(len_obj, "min", "len_min") as u32;
    let len_max = (get_nested_or_flat(len_obj, "max", "len_max") as u32).max(len_min);
    let len_sum_raw = get_nested_or_flat(len_obj, "sum", "len_sum");
    let len_sum = if len_sum_raw > 0 {
        len_sum_raw
    } else if packets <= sample_packets as u64 {
        bytes
    } else {
        ((len_min as u64 + len_max as u64) / 2).saturating_mul(sample_packets as u64)
    };
    let len_sq_sum = get_nested_or_flat(len_obj, "sq_sum", "len_sq_sum");
    let iat_min_ns = get_nested_or_flat(iat_obj, "min", "iat_min_ns");
    let iat_max_ns = get_nested_or_flat(iat_obj, "max", "iat_max_ns");
    let iat_sum_ns = get_nested_or_flat(iat_obj, "sum", "iat_sum_ns");
    let fwd_packets = get_nested_or_flat(dir_obj, "fwd_packets", "fwd_packets") as u32;
    let rev_packets = get_nested_or_flat(dir_obj, "rev_packets", "rev_packets") as u32;
    let fwd_bytes = get_nested_or_flat(dir_obj, "fwd_bytes", "fwd_bytes");
    let rev_bytes = get_nested_or_flat(dir_obj, "rev_bytes", "rev_bytes");
    let dscp = get_nested_or_flat(l2_obj, "dscp", "dscp") as u8;
    let sport_h = get_u64("sport") as u16;
    let dport_h = get_u64("dport") as u16;
    let proto = match get_str("proto").as_deref() {
        Some("tcp") | Some("TCP") => 6,
        Some("udp") | Some("UDP") => 17,
        _ => get_u64("proto") as u8,
    };
    if proto == 0 {
        return Err("ndjson line missing proto".to_string());
    }

    let et_raw = get_u64("event_type") as u16;
    let event_type = if et_raw > 0 { et_raw } else { XR_FLOW_EVT_EARLY_8 };
    Ok(XrFlowEvent {
        magic: XR_FLOW_EVENT_MAGIC,
        version: XR_FLOW_EVENT_VERSION,
        event_type,
        ts_ns: get_u64("ts_ns"),
        first_seen_ns: get_u64("first_seen_ns"),
        last_seen_ns: get_u64("last_seen_ns"),
        packets,
        bytes,
        len_sum,
        len_sq_sum,
        iat_sum_ns,
        iat_min_ns,
        iat_max_ns,
        len_min,
        len_max,
        fwd_packets,
        rev_packets,
        fwd_bytes,
        rev_bytes,
        saddr: parse_ip("saddr"),
        daddr: parse_ip("daddr"),
        sport: u16::from_ne_bytes(sport_h.to_be_bytes()),
        dport: u16::from_ne_bytes(dport_h.to_be_bytes()),
        family: AF_INET,
        proto,
        len_hist: parse_hist(),
        dscp,
        sample_packets,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_event(
        proto: u8,
        dport: u16,
        pkts: u64,
        bytes: u64,
        len_min: u32,
        len_max: u32,
        hist: [u16; 4],
        iat_us: u64,
        fwd_p: u32,
        rev_p: u32,
        fwd_b: u64,
        rev_b: u64,
        dur_ms: u64,
    ) -> XrFlowEvent {
        let sp = (hist[0] + hist[1] + hist[2] + hist[3]).max(1) as u64;
        let mean = bytes / pkts.max(1);
        XrFlowEvent {
            magic: XR_FLOW_EVENT_MAGIC,
            version: XR_FLOW_EVENT_VERSION,
            event_type: XR_FLOW_EVT_EARLY_8,
            ts_ns: dur_ms * 1_000_000,
            first_seen_ns: 0,
            last_seen_ns: dur_ms * 1_000_000,
            packets: pkts,
            bytes,
            len_sum: mean * sp,
            len_sq_sum: mean * mean * sp,
            iat_sum_ns: iat_us * 1000 * sp.saturating_sub(1).max(1),
            iat_min_ns: iat_us * 800,
            iat_max_ns: iat_us * 1200,
            len_min,
            len_max,
            fwd_packets: fwd_p,
            rev_packets: rev_p,
            fwd_bytes: fwd_b,
            rev_bytes: rev_b,
            saddr: XrHostKey::from_ipv4_octets([192, 168, 1, 50]).ip,
            daddr: XrHostKey::from_ipv4_octets([8, 8, 8, 8]).ip,
            sport: u16::from_ne_bytes(50000u16.to_be_bytes()),
            dport: u16::from_ne_bytes(dport.to_be_bytes()),
            family: AF_INET,
            proto,
            len_hist: hist,
            sample_packets: sp as u32,
            ..Default::default()
        }
    }

    #[test]
    fn wrr4_six_class_mapping_never_puts_proxy_in_sp() {
        assert_eq!(TrafficClass::RealtimeGamingVoip.qid(), 7);
        assert_eq!(TrafficClass::RealtimeGamingVoip.dscp(), 46);
        assert_eq!(TrafficClass::InteractiveControl.qid(), 6);
        assert_eq!(TrafficClass::InteractiveControl.dscp(), 34);
        assert_eq!(TrafficClass::InteractiveProxy.qid(), 3);
        assert!(!TrafficClass::InteractiveProxy.is_strict_priority());
        assert_eq!(TrafficClass::InteractiveProxy.dscp(), 26);
        assert_eq!(TrafficClass::StreamingVideo.qid(), 2);
        assert_eq!(TrafficClass::StreamingVideo.dscp(), 18);
        assert_eq!(TrafficClass::DefaultMixed.qid(), 1);
        assert_eq!(TrafficClass::DefaultMixed.dscp(), 0);
        assert_eq!(TrafficClass::BulkElephant.qid(), 0);
        assert_eq!(TrafficClass::BulkElephant.dscp(), 8);
    }

    #[test]
    fn tree_compiler_validates_bounds_and_rejects_cycles() {
        let valid = "\
# override tree 0
split 0 0 0 16 1 2
leaf 0 1 4 0 600
leaf 0 2 3 18 850
";
        assert!(compile_tree_config(valid).is_ok());

        // Cycle: node 1 points back to node 0.
        let cyclic = "split 0 1 1 100 0 2\n";
        assert!(compile_tree_config(cyclic).is_err());

        // Out of range feature index 14.
        let bad_feat = "split 0 0 14 100 1 2\n";
        assert!(compile_tree_config(bad_feat).is_err());

        // InteractiveProxy (class 2) with SP DSCP 46 must be rejected.
        let bad_proxy_sp = "leaf 0 0 2 46 900\n";
        assert!(compile_tree_config(bad_proxy_sp).is_err());

        // Depth-4 chain (0->1->2->3->4) must be rejected (max depth <= 3).
        let deep_chain = "\
split 0 0 0 16 1 5
split 0 1 1 100 2 5
split 0 2 1 200 3 5
split 0 3 1 300 4 5
leaf 0 4 4 0 500
leaf 0 5 4 0 500
";
        assert!(compile_tree_config(deep_chain).is_err());
    }

    #[test]
    fn micro_ml_six_class_accuracy_and_quic_cloudgame_guardrails() {
        let nodes = builtin_calibrated_forest();
        // 20 diverse benchmark flows across all 6 traffic profiles + QUIC & cloud-gaming.
        let cases: Vec<(&str, XrFlowEvent, &[TrafficClass])> = vec![
            // VoIP / FPS Gaming (small steady UDP, low rate)
            ("voip_g711", mk_event(17, 3478, 16, 2880, 160, 200, [0, 16, 0, 0], 20_000, 8, 8, 1440, 1440, 320), &[TrafficClass::RealtimeGamingVoip]),
            ("fps_game", mk_event(17, 27015, 16, 2240, 80, 180, [4, 12, 0, 0], 16_000, 8, 8, 1000, 1240, 260), &[TrafficClass::RealtimeGamingVoip]),
            ("moba_udp", mk_event(17, 5000, 16, 1920, 64, 160, [8, 8, 0, 0], 25_000, 8, 8, 900, 1020, 400), &[TrafficClass::RealtimeGamingVoip]),
            // Control (DNS / NTP / SSH)
            ("dns_udp", mk_event(17, 53, 8, 760, 60, 140, [6, 2, 0, 0], 5_000, 4, 4, 300, 460, 50), &[TrafficClass::InteractiveControl]),
            ("ntp_udp", mk_event(17, 123, 8, 608, 76, 76, [8, 0, 0, 0], 10_000, 4, 4, 304, 304, 100), &[TrafficClass::InteractiveControl]),
            ("ssh_key", mk_event(6, 22, 16, 1600, 64, 140, [14, 2, 0, 0], 30_000, 8, 8, 700, 900, 480), &[TrafficClass::InteractiveControl]),
            ("tcp_ack", mk_event(6, 443, 16, 1280, 54, 120, [16, 0, 0, 0], 15_000, 8, 8, 640, 640, 240), &[TrafficClass::InteractiveControl]),
            // Interactive Proxy / Cloud Gaming / WebRTC video conf (NEVER SP, NEVER Bulk!)
            ("proxy_mux", mk_event(6, 8443, 16, 8000, 96, 1400, [4, 4, 5, 3], 6_000, 8, 8, 3800, 4200, 100), &[TrafficClass::InteractiveProxy]),
            ("proxy_tls", mk_event(6, 443, 16, 7200, 100, 1380, [4, 5, 4, 3], 8_000, 7, 9, 3200, 4000, 130), &[TrafficClass::InteractiveProxy]),
            ("cloud_game_udp", mk_event(17, 47998, 16, 14400, 120, 1350, [2, 2, 7, 5], 2_000, 6, 10, 4000, 10400, 35), &[TrafficClass::InteractiveProxy, TrafficClass::StreamingVideo]),
            ("webrtc_conf", mk_event(17, 19302, 16, 11200, 180, 1180, [1, 4, 9, 2], 5_000, 8, 8, 5500, 5700, 80), &[TrafficClass::InteractiveProxy, TrafficClass::StreamingVideo]),
            // QUIC Video / Streaming (must NEVER enter Q7 SP!)
            ("quic_video", mk_event(17, 443, 16, 19200, 80, 1350, [2, 0, 4, 10], 4_000, 3, 13, 600, 18600, 70), &[TrafficClass::StreamingVideo]),
            ("quic_4k", mk_event(17, 443, 16, 20000, 100, 1400, [1, 1, 5, 9], 3_000, 4, 12, 1200, 18800, 50), &[TrafficClass::StreamingVideo]),
            ("hls_video", mk_event(6, 443, 16, 18000, 66, 1460, [3, 1, 3, 9], 5_000, 4, 12, 800, 17200, 90), &[TrafficClass::StreamingVideo]),
            ("dash_stream", mk_event(6, 443, 16, 17600, 66, 1460, [2, 2, 4, 8], 6_000, 5, 11, 1500, 16100, 100), &[TrafficClass::StreamingVideo]),
            // Bulk Elephants (BT / large download / backup)
            ("bulk_dl", mk_event(6, 443, 1000, 1_450_000, 66, 1500, [1, 0, 0, 15], 120, 1, 15, 66, 21900, 100), &[TrafficClass::BulkElephant]),
            ("bt_peer", mk_event(6, 51413, 1200, 1_740_000, 66, 1500, [1, 0, 1, 14], 150, 1, 15, 100, 21800, 120), &[TrafficClass::BulkElephant]),
            ("nas_backup", mk_event(6, 445, 2000, 2_900_000, 66, 1500, [0, 0, 1, 15], 80, 1, 15, 66, 22400, 80), &[TrafficClass::BulkElephant]),
            ("quic_bulk", mk_event(17, 443, 1500, 2_000_000, 80, 1380, [1, 0, 1, 14], 150, 1, 15, 200, 20500, 150), &[TrafficClass::BulkElephant]),
            ("http_iso", mk_event(6, 80, 3000, 4_350_000, 66, 1500, [1, 0, 0, 15], 100, 1, 15, 66, 22400, 100), &[TrafficClass::BulkElephant]),
        ];

        let mut ok = 0usize;
        for (name, ev, expected) in &cases {
            let feat = extract_features(ev);
            let pred = predict_forest(&nodes, &feat);
            // QUIC & Cloud-gaming must NEVER enter Q7 SP!
            if *name == "quic_video" || *name == "quic_4k" || *name == "quic_bulk" || *name == "cloud_game_udp" {
                assert_ne!(pred.class, TrafficClass::RealtimeGamingVoip, "{name} leaked into Q7 SP!");
            }
            if *name == "cloud_game_udp" {
                assert_ne!(pred.class, TrafficClass::BulkElephant, "cloud_game_udp misclassified as Bulk!");
            }
            if expected.contains(&pred.class) {
                ok += 1;
            }
        }
        let acc_pct = (ok * 100) / cases.len();
        assert!(acc_pct >= 95, "Micro-ML accuracy {acc_pct}% < 95% ({ok}/{})", cases.len());
    }

    #[test]
    fn asymmetric_hysteresis_requires_2_samples_for_sp_and_0_delay_for_bulk() {
        let mut eng = MicroMlEngine::with_builtin();
        let voip = mk_event(17, 3478, 8, 1440, 160, 200, [0, 8, 0, 0], 20_000, 4, 4, 720, 720, 160);
        // Sample 1: stages in WRR InteractiveProxy (Q3), NOT Q7 SP yet!
        let d1 = eng.classify_event(&voip);
        assert_eq!(d1.raw_class, TrafficClass::RealtimeGamingVoip);
        assert_eq!(d1.class, TrafficClass::InteractiveProxy);

        // Sample 2: confirmed -> promoted to Q7 SP!
        let d2 = eng.classify_event(&voip);
        assert_eq!(d2.class, TrafficClass::RealtimeGamingVoip);
        assert!(d2.changed);

        // Same flow turns into elephant -> 0-delay immediate demotion to Q0 BulkElephant!
        let mut ele = mk_event(17, 3478, 1500, 2_000_000, 80, 1400, [1, 0, 1, 14], 150, 1, 15, 200, 20500, 150);
        ele.saddr = voip.saddr;
        ele.daddr = voip.daddr;
        ele.sport = voip.sport;
        ele.dport = voip.dport;
        let d3 = eng.classify_event(&ele);
        assert_eq!(d3.class, TrafficClass::BulkElephant);
        assert!(d3.changed);
    }

    #[test]
    fn ndjson_replay_parser_decodes_valid_line() {
        // Real nested schema emitted by xr1710g_flowsense_output.c (event_type=1 -> ELEPHANT)
        let nested = r#"{"v":2,"type":"elephant","event_type":1,"ts_ns":5000000000,"first_seen_ns":1000000000,"last_seen_ns":5000000000,"family":2,"proto":6,"proto_name":"tcp","saddr":"192.168.1.25","sport":54321,"daddr":"93.184.216.34","dport":443,"packets":2000,"bytes":2880000,"sample_packets":16,"len":{"min":66,"max":1500,"sum":22400,"sq_sum":31900000,"mean":1400,"hist":[1,0,0,15]},"iat_ns":{"min":100000,"max":300000,"sum":3000000,"mean":200000},"dir":{"fwd_packets":1,"rev_packets":15,"fwd_bytes":66,"rev_bytes":22334,"init_dir":0},"l2":{"vlan_count":0,"vlan_tci":[0,0],"pppoe_sid":0,"dscp":0,"flags":0},"dir_init":"lan->wan"}"#;
        let ev_n = parse_ndjson_event(nested).unwrap();
        assert_eq!(ev_n.proto, 6);
        assert_eq!(ev_n.event_type, XR_FLOW_EVT_ELEPHANT);
        assert_eq!(ev_n.sample_packets, 16);
        assert_eq!(ev_n.len_sum, 22400);
        assert_eq!(ev_n.len_hist, [1, 0, 0, 15]);
        let feat_n = extract_features(&ev_n);
        // Must divide len_sum by sample_packets (16 -> 1400), NOT cumulative packets (2000 -> 11)!
        assert_eq!(feat_n.v[FEAT_LEN_MEAN], 1400);
        assert_eq!(feat_n.v[FEAT_IAT_MEAN_US], 200);
        let pred_n = predict_forest(&builtin_calibrated_forest(), &feat_n);
        assert_eq!(pred_n.class, TrafficClass::BulkElephant);

        // Single-sample event (sample_packets == 1): IAT mean and jitter must both be 0.
        let mut single = ev_n;
        single.sample_packets = 1;
        single.iat_max_ns = 900_000;
        let feat_s = extract_features(&single);
        assert_eq!(feat_s.v[FEAT_IAT_MEAN_US], 0);
        assert_eq!(feat_s.v[FEAT_IAT_JITTER_PM], 0);

        // Flat fallback schema
        let line = r#"{"proto":"udp","saddr":"192.168.1.25","daddr":"1.1.1.1","sport":54321,"dport":53,"packets":8,"bytes":720,"len_min":64,"len_max":120,"len_hist":[6,2,0,0],"fwd_packets":4,"rev_packets":4,"fwd_bytes":300,"rev_bytes":420,"iat_sum_ns":35000000,"iat_min_ns":4000000,"iat_max_ns":6000000}"#;
        let ev = parse_ndjson_event(line).unwrap();
        assert_eq!(ev.proto, 17);
        assert_eq!(u16::from_be_bytes(ev.dport.to_ne_bytes()), 53);
        let feat = extract_features(&ev);
        let pred = predict_forest(&builtin_calibrated_forest(), &feat);
        assert_eq!(pred.class, TrafficClass::InteractiveControl);
    }
}
