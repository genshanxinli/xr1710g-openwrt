//! Contract C: Strongly-typed pinned BPF map ABI and zero-libbpf `bpf(2)` client.
//!
//! All structures are `#[repr(C)]` with compile-time byte-size assertions matching
//! `xr1710g_flow_event.h` and Wave 9 §0.2 Contract C. Serialization uses explicit
//! native/network-endian byte packing so `xr-box` stays 100% `#![forbid(unsafe_code)]`.

use std::collections::BTreeMap;
use std::fs;
use std::mem::size_of;
use std::os::unix::fs::MetadataExt;

use crate::irq::parse_online_cpus;

pub const BPF_PIN_DIR: &str = "/sys/fs/bpf/tc/globals";
pub const MAP_AIQOS_CFG: &str = "xr_aiqos_cfg";
pub const MAP_MODEL_NODES: &str = "xr_model_nodes";
pub const MAP_HOST_CHAN: &str = "xr_host_chan_map";
pub const MAP_HOST_STATS: &str = "xr_host_stats_map";
pub const MAP_FLOW_METRICS: &str = "xr_flow_metrics";
pub const MAP_FLOW_STATS: &str = "xr_flow_stats";

pub const XR_AIQOS_CFG_VERSION: u32 = 3;
pub const XR_AIQOS_F_ENABLE_DSCP: u32 = 1 << 0;
pub const XR_AIQOS_F_ENABLE_GATE: u32 = 1 << 1;
pub const XR_AIQOS_F_ENABLE_HOST_CHAN: u32 = 1 << 2;
#[allow(dead_code)]
pub const XR_AIQOS_F_ELEPHANT_MARK: u32 = 1 << 3;
pub const XR_AIQOS_F_DRY_RUN: u32 = 1 << 4;
pub const XR_AIQOS_F_SUPPRESS_RINGBUF: u32 = 1 << 5;
pub const XR_AIQOS_DEFAULT_GATE_PKTS: u32 = 16;

pub const XR_HOST_ACT_F_HEAVY_BULKER: u8 = 1 << 0;
pub const XR_HOST_ACT_F_DEMOTE_TO_BULK: u8 = 1 << 1;

pub const XR_MODEL_NODE_COUNT: usize = 64;
pub const XR_TREE_COUNT: usize = 8;
pub const XR_NODES_PER_TREE: usize = 8;

pub const XR_FLOW_EVENT_MAGIC: u32 = 0x5846_5246; // "XFRF"
pub const XR_FLOW_EVENT_VERSION: u16 = 2;
pub const XR_FLOW_EVT_ELEPHANT: u16 = 1;
pub const XR_FLOW_EVT_EARLY_8: u16 = 2;
#[allow(dead_code)]
pub const XR_FLOW_EVT_EARLY_16: u16 = 3;

pub const AF_INET: u8 = 2;
#[allow(dead_code)]
pub const AF_INET6: u8 = 10;

/// Contract C.1: `xr_aiqos_cfg` (`ARRAY`, 1 entry, exact 48 B; first 32 B
/// prefix stays strictly ABI-compatible with legacy 32 B layout).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XrAiqosCfg {
    pub version: u32,
    pub flags: u32,
    pub gate_pkts: u32,
    pub watchdog_ms: u32,
    pub heartbeat_ns: u64,
    pub htb_major: u32,
    pub lan_v6_prefix_len: u32,
    pub lan_net: u32,
    pub lan_mask: u32,
    pub lan_v6_prefix: [u32; 2],
}

impl Default for XrAiqosCfg {
    fn default() -> Self {
        Self {
            version: XR_AIQOS_CFG_VERSION,
            flags: 0,
            gate_pkts: XR_AIQOS_DEFAULT_GATE_PKTS,
            watchdog_ms: 10_000,
            heartbeat_ns: 0,
            htb_major: 1,
            lan_v6_prefix_len: 0,
            lan_net: 0,
            lan_mask: 0,
            lan_v6_prefix: [0; 2],
        }
    }
}

impl XrAiqosCfg {
    pub fn to_bytes(&self) -> [u8; 48] {
        let mut b = [0u8; 48];
        b[0..4].copy_from_slice(&self.version.to_ne_bytes());
        b[4..8].copy_from_slice(&self.flags.to_ne_bytes());
        b[8..12].copy_from_slice(&self.gate_pkts.to_ne_bytes());
        b[12..16].copy_from_slice(&self.watchdog_ms.to_ne_bytes());
        b[16..24].copy_from_slice(&self.heartbeat_ns.to_ne_bytes());
        b[24..28].copy_from_slice(&self.htb_major.to_ne_bytes());
        b[28..32].copy_from_slice(&self.lan_v6_prefix_len.to_ne_bytes());
        b[32..36].copy_from_slice(&self.lan_net.to_ne_bytes());
        b[36..40].copy_from_slice(&self.lan_mask.to_ne_bytes());
        b[40..44].copy_from_slice(&self.lan_v6_prefix[0].to_ne_bytes());
        b[44..48].copy_from_slice(&self.lan_v6_prefix[1].to_ne_bytes());
        b
    }

    #[allow(dead_code)]
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 48 {
            return Err(format!("short XrAiqosCfg: {} < 48", b.len()));
        }
        let version = u32::from_ne_bytes(b[0..4].try_into().unwrap());
        if version != XR_AIQOS_CFG_VERSION {
            return Err(format!(
                "unsupported XrAiqosCfg version: {version} != {XR_AIQOS_CFG_VERSION}"
            ));
        }
        Ok(Self {
            version,
            flags: u32::from_ne_bytes(b[4..8].try_into().unwrap()),
            gate_pkts: u32::from_ne_bytes(b[8..12].try_into().unwrap()),
            watchdog_ms: u32::from_ne_bytes(b[12..16].try_into().unwrap()),
            heartbeat_ns: u64::from_ne_bytes(b[16..24].try_into().unwrap()),
            htb_major: u32::from_ne_bytes(b[24..28].try_into().unwrap()),
            lan_v6_prefix_len: u32::from_ne_bytes(b[28..32].try_into().unwrap()),
            lan_net: u32::from_ne_bytes(b[32..36].try_into().unwrap()),
            lan_mask: u32::from_ne_bytes(b[36..40].try_into().unwrap()),
            lan_v6_prefix: [
                u32::from_ne_bytes(b[40..44].try_into().unwrap()),
                u32::from_ne_bytes(b[44..48].try_into().unwrap()),
            ],
        })
    }
}

/// Contract C.2: `xr_model_nodes` (`ARRAY`, 64 entries, exact 16 B).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XrTreeNode {
    pub threshold: i32,
    pub feat_idx: u8,
    pub is_leaf: u8,
    pub left_idx: u8,
    pub right_idx: u8,
    pub leaf_class: u8,
    pub leaf_dscp: u8,
    pub confidence_pm: u16,
    pub reserved: u32,
}

impl XrTreeNode {
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&self.threshold.to_ne_bytes());
        b[4] = self.feat_idx;
        b[5] = self.is_leaf;
        b[6] = self.left_idx;
        b[7] = self.right_idx;
        b[8] = self.leaf_class;
        b[9] = self.leaf_dscp;
        b[10..12].copy_from_slice(&self.confidence_pm.to_ne_bytes());
        b[12..16].copy_from_slice(&self.reserved.to_ne_bytes());
        b
    }

    #[allow(dead_code)]
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 16 {
            return Err(format!("short XrTreeNode: {} < 16", b.len()));
        }
        Ok(Self {
            threshold: i32::from_ne_bytes(b[0..4].try_into().unwrap()),
            feat_idx: b[4],
            is_leaf: b[5],
            left_idx: b[6],
            right_idx: b[7],
            leaf_class: b[8],
            leaf_dscp: b[9],
            confidence_pm: u16::from_ne_bytes(b[10..12].try_into().unwrap()),
            reserved: u32::from_ne_bytes(b[12..16].try_into().unwrap()),
        })
    }
}

/// Contract C.3/C.4 key: `xr_host_key` (exact 20 B; `ip` words hold network byte order).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct XrHostKey {
    pub family: u8,
    pub pad: [u8; 3],
    pub ip: [u32; 4],
}

impl XrHostKey {
    pub fn from_ipv4_octets(octets: [u8; 4]) -> Self {
        Self {
            family: AF_INET,
            pad: [0; 3],
            ip: [u32::from_ne_bytes(octets), 0, 0, 0],
        }
    }

    #[allow(dead_code)]
    pub fn from_ipv6_bytes(bytes: [u8; 16]) -> Self {
        Self {
            family: AF_INET6,
            pad: [0; 3],
            ip: [
                u32::from_ne_bytes(bytes[0..4].try_into().unwrap()),
                u32::from_ne_bytes(bytes[4..8].try_into().unwrap()),
                u32::from_ne_bytes(bytes[8..12].try_into().unwrap()),
                u32::from_ne_bytes(bytes[12..16].try_into().unwrap()),
            ],
        }
    }

    pub fn display_ip(&self) -> String {
        if self.family == AF_INET {
            let b = self.ip[0].to_ne_bytes();
            format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3])
        } else {
            let mut raw = [0u8; 16];
            for i in 0..4 {
                raw[i * 4..i * 4 + 4].copy_from_slice(&self.ip[i].to_ne_bytes());
            }
            format!(
                "{:02x}{:02x}:{:02x}{:02x}:{:02x}{:02x}:{:02x}{:02x}:{:02x}{:02x}:{:02x}{:02x}:{:02x}{:02x}:{:02x}{:02x}",
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15]
            )
        }
    }

    pub fn to_bytes(&self) -> [u8; 20] {
        let mut b = [0u8; 20];
        b[0] = self.family;
        b[1..4].copy_from_slice(&self.pad);
        for i in 0..4 {
            b[4 + i * 4..8 + i * 4].copy_from_slice(&self.ip[i].to_ne_bytes());
        }
        b
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 20 {
            return Err(format!("short XrHostKey: {} < 20", b.len()));
        }
        Ok(Self {
            family: b[0],
            pad: [b[1], b[2], b[3]],
            ip: [
                u32::from_ne_bytes(b[4..8].try_into().unwrap()),
                u32::from_ne_bytes(b[8..12].try_into().unwrap()),
                u32::from_ne_bytes(b[12..16].try_into().unwrap()),
                u32::from_ne_bytes(b[16..20].try_into().unwrap()),
            ],
        })
    }
}

/// Contract C.3 value: `xr_host_action` (`HASH`, 256 entries, exact 16 B).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XrHostAction {
    pub wan_chan: u8,
    pub flags: u8,
    pub max_dscp: u8,
    pub pad: u8,
    pub reserved: [u32; 3],
}

impl XrHostAction {
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.wan_chan;
        b[1] = self.flags;
        b[2] = self.max_dscp;
        b[3] = self.pad;
        for i in 0..3 {
            b[4 + i * 4..8 + i * 4].copy_from_slice(&self.reserved[i].to_ne_bytes());
        }
        b
    }

    #[allow(dead_code)]
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 16 {
            return Err(format!("short XrHostAction: {} < 16", b.len()));
        }
        Ok(Self {
            wan_chan: b[0],
            flags: b[1],
            max_dscp: b[2],
            pad: b[3],
            reserved: [
                u32::from_ne_bytes(b[4..8].try_into().unwrap()),
                u32::from_ne_bytes(b[8..12].try_into().unwrap()),
                u32::from_ne_bytes(b[12..16].try_into().unwrap()),
            ],
        })
    }
}

/// Contract C.4 value: `xr_host_stats` (`LRU_HASH`, 256 entries, exact 64 B).
/// Note: 4 bytes implicit alignment padding sit at offsets `44..48` before `last_seen_ns`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XrHostStats {
    pub total_bytes: u64,
    pub total_pkts: u64,
    pub active_flows: u32,
    pub class_flows: [u32; 6],
    pub last_seen_ns: u64,
    pub reserved: u64,
}

impl XrHostStats {
    #[allow(dead_code)]
    pub fn to_bytes(&self) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[0..8].copy_from_slice(&self.total_bytes.to_ne_bytes());
        b[8..16].copy_from_slice(&self.total_pkts.to_ne_bytes());
        b[16..20].copy_from_slice(&self.active_flows.to_ne_bytes());
        for i in 0..6 {
            b[20 + i * 4..24 + i * 4].copy_from_slice(&self.class_flows[i].to_ne_bytes());
        }
        // bytes 44..48 are zeroed C alignment padding before 8-byte aligned u64.
        b[48..56].copy_from_slice(&self.last_seen_ns.to_ne_bytes());
        b[56..64].copy_from_slice(&self.reserved.to_ne_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 64 {
            return Err(format!("short XrHostStats: {} < 64", b.len()));
        }
        let mut cf = [0u32; 6];
        for i in 0..6 {
            cf[i] = u32::from_ne_bytes(b[20 + i * 4..24 + i * 4].try_into().unwrap());
        }
        Ok(Self {
            total_bytes: u64::from_ne_bytes(b[0..8].try_into().unwrap()),
            total_pkts: u64::from_ne_bytes(b[8..16].try_into().unwrap()),
            active_flows: u32::from_ne_bytes(b[16..20].try_into().unwrap()),
            class_flows: cf,
            last_seen_ns: u64::from_ne_bytes(b[48..56].try_into().unwrap()),
            reserved: u64::from_ne_bytes(b[56..64].try_into().unwrap()),
        })
    }
}

/// Contract C.5: `xr_flow_metrics` (`PERCPU_ARRAY`, 1 entry, exact 64 B).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XrFlowMetrics {
    pub pkts_seen: u64,
    pub classified: u64,
    pub dscp_rewrites: u64,
    pub gated_held: u64,
    pub failopen_bypass: u64,
    pub rb_emitted: u64,
    pub rb_drops: u64,
    pub reserved: u64,
}

impl XrFlowMetrics {
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 64 {
            return Err(format!("short XrFlowMetrics: {} < 64", b.len()));
        }
        Ok(Self {
            pkts_seen: u64::from_ne_bytes(b[0..8].try_into().unwrap()),
            classified: u64::from_ne_bytes(b[8..16].try_into().unwrap()),
            dscp_rewrites: u64::from_ne_bytes(b[16..24].try_into().unwrap()),
            gated_held: u64::from_ne_bytes(b[24..32].try_into().unwrap()),
            failopen_bypass: u64::from_ne_bytes(b[32..40].try_into().unwrap()),
            rb_emitted: u64::from_ne_bytes(b[40..48].try_into().unwrap()),
            rb_drops: u64::from_ne_bytes(b[48..56].try_into().unwrap()),
            reserved: u64::from_ne_bytes(b[56..64].try_into().unwrap()),
        })
    }

    pub fn add_assign(&mut self, other: &Self) {
        self.pkts_seen = self.pkts_seen.saturating_add(other.pkts_seen);
        self.classified = self.classified.saturating_add(other.classified);
        self.dscp_rewrites = self.dscp_rewrites.saturating_add(other.dscp_rewrites);
        self.gated_held = self.gated_held.saturating_add(other.gated_held);
        self.failopen_bypass = self.failopen_bypass.saturating_add(other.failopen_bypass);
        self.rb_emitted = self.rb_emitted.saturating_add(other.rb_emitted);
        self.rb_drops = self.rb_drops.saturating_add(other.rb_drops);
        self.reserved = self.reserved.saturating_add(other.reserved);
    }
}

/// Contract C.6: `xr_flow_event` (`RINGBUF`, exact 192 B matching `xr1710g_flow_event.h:49-86`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XrFlowEvent {
    pub magic: u32,
    pub version: u16,
    pub event_type: u16,
    pub ts_ns: u64,
    pub first_seen_ns: u64,
    pub last_seen_ns: u64,
    pub packets: u64,
    pub bytes: u64,
    pub len_sum: u64,
    pub len_sq_sum: u64,
    pub iat_sum_ns: u64,
    pub iat_min_ns: u64,
    pub iat_max_ns: u64,
    pub len_min: u32,
    pub len_max: u32,
    pub fwd_packets: u32,
    pub rev_packets: u32,
    pub fwd_bytes: u64,
    pub rev_bytes: u64,
    pub saddr: [u32; 4],
    pub daddr: [u32; 4],
    pub sport: u16,
    pub dport: u16,
    pub family: u8,
    pub proto: u8,
    pub init_dir: u8,
    pub vlan_count: u8,
    pub vlan_tci: [u16; 2],
    pub pppoe_sid: u16,
    pub len_hist: [u16; 4],
    pub dscp: u8,
    pub pad8: u8,
    pub flags: u16,
    pub pad16: u16,
    pub sample_packets: u32,
    pub pad32: u32,
    pub tail: [u8; 4],
}

impl XrFlowEvent {
    #[allow(dead_code)]
    pub fn to_bytes(&self) -> [u8; 192] {
        let mut b = [0u8; 192];
        b[0..4].copy_from_slice(&self.magic.to_ne_bytes());
        b[4..6].copy_from_slice(&self.version.to_ne_bytes());
        b[6..8].copy_from_slice(&self.event_type.to_ne_bytes());
        b[8..16].copy_from_slice(&self.ts_ns.to_ne_bytes());
        b[16..24].copy_from_slice(&self.first_seen_ns.to_ne_bytes());
        b[24..32].copy_from_slice(&self.last_seen_ns.to_ne_bytes());
        b[32..40].copy_from_slice(&self.packets.to_ne_bytes());
        b[40..48].copy_from_slice(&self.bytes.to_ne_bytes());
        b[48..56].copy_from_slice(&self.len_sum.to_ne_bytes());
        b[56..64].copy_from_slice(&self.len_sq_sum.to_ne_bytes());
        b[64..72].copy_from_slice(&self.iat_sum_ns.to_ne_bytes());
        b[72..80].copy_from_slice(&self.iat_min_ns.to_ne_bytes());
        b[80..88].copy_from_slice(&self.iat_max_ns.to_ne_bytes());
        b[88..92].copy_from_slice(&self.len_min.to_ne_bytes());
        b[92..96].copy_from_slice(&self.len_max.to_ne_bytes());
        b[96..100].copy_from_slice(&self.fwd_packets.to_ne_bytes());
        b[100..104].copy_from_slice(&self.rev_packets.to_ne_bytes());
        b[104..112].copy_from_slice(&self.fwd_bytes.to_ne_bytes());
        b[112..120].copy_from_slice(&self.rev_bytes.to_ne_bytes());
        for i in 0..4 {
            b[120 + i * 4..124 + i * 4].copy_from_slice(&self.saddr[i].to_ne_bytes());
            b[136 + i * 4..140 + i * 4].copy_from_slice(&self.daddr[i].to_ne_bytes());
        }
        b[152..154].copy_from_slice(&self.sport.to_ne_bytes());
        b[154..156].copy_from_slice(&self.dport.to_ne_bytes());
        b[156] = self.family;
        b[157] = self.proto;
        b[158] = self.init_dir;
        b[159] = self.vlan_count;
        b[160..162].copy_from_slice(&self.vlan_tci[0].to_ne_bytes());
        b[162..164].copy_from_slice(&self.vlan_tci[1].to_ne_bytes());
        b[164..166].copy_from_slice(&self.pppoe_sid.to_ne_bytes());
        for i in 0..4 {
            b[166 + i * 2..168 + i * 2].copy_from_slice(&self.len_hist[i].to_ne_bytes());
        }
        b[174] = self.dscp;
        b[175] = self.pad8;
        b[176..178].copy_from_slice(&self.flags.to_ne_bytes());
        b[178..180].copy_from_slice(&self.pad16.to_ne_bytes());
        b[180..184].copy_from_slice(&self.sample_packets.to_ne_bytes());
        b[184..188].copy_from_slice(&self.pad32.to_ne_bytes());
        b[188..192].copy_from_slice(&self.tail);
        b
    }

    #[allow(dead_code)]
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 192 {
            return Err(format!("short XrFlowEvent: {} < 192", b.len()));
        }
        let magic = u32::from_ne_bytes(b[0..4].try_into().unwrap());
        if magic != XR_FLOW_EVENT_MAGIC {
            return Err(format!("bad XrFlowEvent magic 0x{magic:08x}"));
        }
        let version = u16::from_ne_bytes(b[4..6].try_into().unwrap());
        if version != XR_FLOW_EVENT_VERSION {
            return Err(format!("unsupported XrFlowEvent version {version}"));
        }
        let mut saddr = [0u32; 4];
        let mut daddr = [0u32; 4];
        for i in 0..4 {
            saddr[i] = u32::from_ne_bytes(b[120 + i * 4..124 + i * 4].try_into().unwrap());
            daddr[i] = u32::from_ne_bytes(b[136 + i * 4..140 + i * 4].try_into().unwrap());
        }
        let mut len_hist = [0u16; 4];
        for i in 0..4 {
            len_hist[i] = u16::from_ne_bytes(b[166 + i * 2..168 + i * 2].try_into().unwrap());
        }
        Ok(Self {
            magic,
            version,
            event_type: u16::from_ne_bytes(b[6..8].try_into().unwrap()),
            ts_ns: u64::from_ne_bytes(b[8..16].try_into().unwrap()),
            first_seen_ns: u64::from_ne_bytes(b[16..24].try_into().unwrap()),
            last_seen_ns: u64::from_ne_bytes(b[24..32].try_into().unwrap()),
            packets: u64::from_ne_bytes(b[32..40].try_into().unwrap()),
            bytes: u64::from_ne_bytes(b[40..48].try_into().unwrap()),
            len_sum: u64::from_ne_bytes(b[48..56].try_into().unwrap()),
            len_sq_sum: u64::from_ne_bytes(b[56..64].try_into().unwrap()),
            iat_sum_ns: u64::from_ne_bytes(b[64..72].try_into().unwrap()),
            iat_min_ns: u64::from_ne_bytes(b[72..80].try_into().unwrap()),
            iat_max_ns: u64::from_ne_bytes(b[80..88].try_into().unwrap()),
            len_min: u32::from_ne_bytes(b[88..92].try_into().unwrap()),
            len_max: u32::from_ne_bytes(b[92..96].try_into().unwrap()),
            fwd_packets: u32::from_ne_bytes(b[96..100].try_into().unwrap()),
            rev_packets: u32::from_ne_bytes(b[100..104].try_into().unwrap()),
            fwd_bytes: u64::from_ne_bytes(b[104..112].try_into().unwrap()),
            rev_bytes: u64::from_ne_bytes(b[112..120].try_into().unwrap()),
            saddr,
            daddr,
            sport: u16::from_ne_bytes(b[152..154].try_into().unwrap()),
            dport: u16::from_ne_bytes(b[154..156].try_into().unwrap()),
            family: b[156],
            proto: b[157],
            init_dir: b[158],
            vlan_count: b[159],
            vlan_tci: [
                u16::from_ne_bytes(b[160..162].try_into().unwrap()),
                u16::from_ne_bytes(b[162..164].try_into().unwrap()),
            ],
            pppoe_sid: u16::from_ne_bytes(b[164..166].try_into().unwrap()),
            len_hist,
            dscp: b[174],
            pad8: b[175],
            flags: u16::from_ne_bytes(b[176..178].try_into().unwrap()),
            pad16: u16::from_ne_bytes(b[178..180].try_into().unwrap()),
            sample_packets: u32::from_ne_bytes(b[180..184].try_into().unwrap()),
            pad32: u32::from_ne_bytes(b[184..188].try_into().unwrap()),
            tail: b[188..192].try_into().unwrap(),
        })
    }
}

/// Kernel `struct xr_flow_key` (exact 48 B, network byte order + VLAN/PPPoE isolation) in `xr_flow_stats`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct XrFlowTupleKey {
    pub family: u8,
    pub proto: u8,
    pub pad: u16,
    pub saddr: [u32; 4],
    pub daddr: [u32; 4],
    pub sport: u16,
    pub dport: u16,
    pub vlan_tci: u16,
    pub inner_vlan_tci: u16,
    pub pppoe_sid: u16,
    pub l2_pad: u16,
}

impl XrFlowTupleKey {
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 48 {
            return Err(format!("short XrFlowTupleKey: {} < 48", b.len()));
        }
        let mut saddr = [0u32; 4];
        let mut daddr = [0u32; 4];
        for i in 0..4 {
            saddr[i] = u32::from_ne_bytes(b[4 + i * 4..8 + i * 4].try_into().unwrap());
            daddr[i] = u32::from_ne_bytes(b[20 + i * 4..24 + i * 4].try_into().unwrap());
        }
        // `xr_flow_key.family` in xr1710g_flow_cls.bpf.c stores IP version (4/6),
        // while Contract B/C (`airoha_ppe_reweight_req` and `xr_host_key`) use
        // Linux AF_INET (2) / AF_INET6 (10). Normalize here so reweight_batch and
        // host-isolation lookups match kernel policy.
        let family = match b[0] {
            4 | AF_INET => AF_INET,
            6 | AF_INET6 => AF_INET6,
            other => return Err(format!("unsupported flow key family {other}")),
        };
        Ok(Self {
            family,
            proto: b[1],
            pad: u16::from_ne_bytes(b[2..4].try_into().unwrap()),
            saddr,
            daddr,
            sport: u16::from_ne_bytes(b[36..38].try_into().unwrap()),
            dport: u16::from_ne_bytes(b[38..40].try_into().unwrap()),
            vlan_tci: u16::from_ne_bytes(b[40..42].try_into().unwrap()),
            inner_vlan_tci: u16::from_ne_bytes(b[42..44].try_into().unwrap()),
            pppoe_sid: u16::from_ne_bytes(b[44..46].try_into().unwrap()),
            l2_pad: u16::from_ne_bytes(b[46..48].try_into().unwrap()),
        })
    }
}

/// Classified active flow summary read from `xr_flow_stats` (160 B kernel `xr_flow_stat`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XrClassifiedFlow {
    pub key: XrFlowTupleKey,
    pub cls_id: u8,
    pub cls_dscp: u8,
    pub last_seen_ns: u64,
}

// Compile-time exact byte-size guards matching Contract C / R3 & xr1710g_flow_event.h.
const _: () = {
    assert!(size_of::<XrAiqosCfg>() == 48);
    assert!(size_of::<XrTreeNode>() == 16);
    assert!(size_of::<XrHostKey>() == 20);
    assert!(size_of::<XrHostAction>() == 16);
    assert!(size_of::<XrHostStats>() == 64);
    assert!(size_of::<XrFlowMetrics>() == 64);
    assert!(size_of::<XrFlowEvent>() == 192);
    assert!(size_of::<XrFlowTupleKey>() == 48);
};

/// Abstract BPF map interface for live Linux `bpf(2)` and deterministic host tests.
pub trait BpfMapsBackend {
    /// Refresh pinned map handles (detecting `tc-bpf` reload / pin recreation).
    fn refresh(&mut self) {}
    /// Monotonic generation incremented whenever any pinned map handle is
    /// reopened or invalidated, so controllers can re-upload static maps.
    fn map_generation(&self) -> u64 {
        0
    }
    fn write_cfg(&mut self, cfg: &XrAiqosCfg) -> Result<(), String>;
    #[allow(dead_code)]
    fn read_cfg(&mut self) -> Result<XrAiqosCfg, String>;
    fn upload_model_nodes(&mut self, nodes: &[XrTreeNode; XR_MODEL_NODE_COUNT]) -> Result<(), String>;
    fn set_host_action(&mut self, key: &XrHostKey, act: &XrHostAction) -> Result<(), String>;
    fn delete_host_action(&mut self, key: &XrHostKey) -> Result<(), String>;
    fn list_host_stats(&mut self) -> Result<Vec<(XrHostKey, XrHostStats)>, String>;
    fn list_classified_flows(&mut self, limit: usize) -> Result<Vec<XrClassifiedFlow>, String>;
    fn read_flow_metrics(&mut self) -> Result<XrFlowMetrics, String>;
    fn available(&self) -> bool;
}

/// Identity of a pinned BPF map inode (`(st_dev, st_ino)`), used to detect
/// `tc-bpf` reload / pin recreation without leaving stale fds cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PinInode {
    dev: u64,
    ino: u64,
}

fn stat_pin_inode(path: &str) -> Option<PinInode> {
    let meta = fs::metadata(path).ok()?;
    Some(PinInode {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

/// Real Linux pinned BPF map client backed by `xr_sys::bpf_*` syscalls.
pub struct LinuxBpfMaps {
    pin_dir: String,
    cfg_fd: Option<xr_sys::BpfMapFd>,
    cfg_ino: Option<PinInode>,
    nodes_fd: Option<xr_sys::BpfMapFd>,
    nodes_ino: Option<PinInode>,
    host_chan_fd: Option<xr_sys::BpfMapFd>,
    host_chan_ino: Option<PinInode>,
    host_stats_fd: Option<xr_sys::BpfMapFd>,
    host_stats_ino: Option<PinInode>,
    metrics_fd: Option<xr_sys::BpfMapFd>,
    metrics_ino: Option<PinInode>,
    flow_stats_fd: Option<xr_sys::BpfMapFd>,
    flow_stats_ino: Option<PinInode>,
    flow_scan_cursor: Option<[u8; 48]>,
    possible_cpus: usize,
    generation: u64,
}

impl LinuxBpfMaps {
    pub fn open(pin_dir: Option<&str>) -> Self {
        let dir = pin_dir.unwrap_or(BPF_PIN_DIR).trim_end_matches('/').to_string();
        let possible_cpus = fs::read_to_string("/sys/devices/system/cpu/possible")
            .ok()
            .map(|s| parse_online_cpus(&s).len())
            .filter(|&n| n > 0)
            .unwrap_or(4);
        let mut this = Self {
            pin_dir: dir,
            cfg_fd: None,
            cfg_ino: None,
            nodes_fd: None,
            nodes_ino: None,
            host_chan_fd: None,
            host_chan_ino: None,
            host_stats_fd: None,
            host_stats_ino: None,
            metrics_fd: None,
            metrics_ino: None,
            flow_stats_fd: None,
            flow_stats_ino: None,
            flow_scan_cursor: None,
            possible_cpus,
            generation: 0,
        };
        this.try_reopen();
        this
    }

    /// Re-stat a single pinned map path; returns `true` if the cached fd was
    /// invalidated or replaced (e.g. after `xr1710g-flow-cls` reload).
    /// When `bpf_obj_get` fails on a path whose inode has not changed, keep
    /// `ino_slot = Some(now)` so repeated ticks do not churn `generation`.
    fn refresh_slot(
        pin_dir: &str,
        name: &str,
        fd_slot: &mut Option<xr_sys::BpfMapFd>,
        ino_slot: &mut Option<PinInode>,
    ) -> bool {
        let path = format!("{pin_dir}/{name}");
        let cur_ino = stat_pin_inode(&path);
        match (fd_slot.is_some(), *ino_slot, cur_ino) {
            (true, Some(prev), Some(now)) if prev == now => false,
            (false, Some(prev), Some(now)) if prev == now => {
                // Same inode previously failed to open; retry silently and only
                // report a generation bump if bpf_obj_get now succeeds.
                if let Ok(fd) = xr_sys::bpf_obj_get(&path) {
                    *fd_slot = Some(fd);
                    true
                } else {
                    false
                }
            }
            (_, _, Some(now)) => {
                *fd_slot = xr_sys::bpf_obj_get(&path).ok();
                *ino_slot = Some(now);
                true
            }
            (true, _, None) | (false, Some(_), None) => {
                *fd_slot = None;
                *ino_slot = None;
                true
            }
            (false, None, None) => false,
        }
    }

    pub fn try_reopen(&mut self) {
        let mut changed = false;
        changed |= Self::refresh_slot(&self.pin_dir, MAP_AIQOS_CFG, &mut self.cfg_fd, &mut self.cfg_ino);
        changed |= Self::refresh_slot(&self.pin_dir, MAP_MODEL_NODES, &mut self.nodes_fd, &mut self.nodes_ino);
        changed |= Self::refresh_slot(&self.pin_dir, MAP_HOST_CHAN, &mut self.host_chan_fd, &mut self.host_chan_ino);
        changed |= Self::refresh_slot(&self.pin_dir, MAP_HOST_STATS, &mut self.host_stats_fd, &mut self.host_stats_ino);
        changed |= Self::refresh_slot(&self.pin_dir, MAP_FLOW_METRICS, &mut self.metrics_fd, &mut self.metrics_ino);
        if Self::refresh_slot(
            &self.pin_dir,
            MAP_FLOW_STATS,
            &mut self.flow_stats_fd,
            &mut self.flow_stats_ino,
        ) {
            self.flow_scan_cursor = None;
            changed = true;
        }
        if changed {
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

impl BpfMapsBackend for LinuxBpfMaps {
    fn refresh(&mut self) {
        self.try_reopen();
    }

    fn map_generation(&self) -> u64 {
        self.generation
    }

    fn available(&self) -> bool {
        self.cfg_fd.is_some()
    }

    fn write_cfg(&mut self, cfg: &XrAiqosCfg) -> Result<(), String> {
        if Self::refresh_slot(&self.pin_dir, MAP_AIQOS_CFG, &mut self.cfg_fd, &mut self.cfg_ino) {
            self.generation = self.generation.wrapping_add(1);
        }
        let fd = self.cfg_fd.as_ref().ok_or("xr_aiqos_cfg map not pinned")?;
        let key = 0u32.to_ne_bytes();
        let val = cfg.to_bytes();
        xr_sys::bpf_map_update_elem(fd, &key, &val, xr_sys::BPF_ANY)
            .map_err(|e| format!("bpf update {MAP_AIQOS_CFG}: {e}"))
    }

    fn read_cfg(&mut self) -> Result<XrAiqosCfg, String> {
        if Self::refresh_slot(&self.pin_dir, MAP_AIQOS_CFG, &mut self.cfg_fd, &mut self.cfg_ino) {
            self.generation = self.generation.wrapping_add(1);
        }
        let fd = self.cfg_fd.as_ref().ok_or("xr_aiqos_cfg map not pinned")?;
        let key = 0u32.to_ne_bytes();
        let mut val = [0u8; 48];
        xr_sys::bpf_map_lookup_elem(fd, &key, &mut val)
            .map_err(|e| format!("bpf lookup {MAP_AIQOS_CFG}: {e}"))?;
        XrAiqosCfg::from_bytes(&val)
    }

    fn upload_model_nodes(&mut self, nodes: &[XrTreeNode; XR_MODEL_NODE_COUNT]) -> Result<(), String> {
        if Self::refresh_slot(&self.pin_dir, MAP_MODEL_NODES, &mut self.nodes_fd, &mut self.nodes_ino) {
            self.generation = self.generation.wrapping_add(1);
        }
        let fd = self.nodes_fd.as_ref().ok_or("xr_model_nodes map not pinned")?;
        for (idx, node) in nodes.iter().enumerate() {
            let key = (idx as u32).to_ne_bytes();
            let val = node.to_bytes();
            xr_sys::bpf_map_update_elem(fd, &key, &val, xr_sys::BPF_ANY)
                .map_err(|e| format!("bpf update {MAP_MODEL_NODES}[{idx}]: {e}"))?;
        }
        Ok(())
    }

    fn set_host_action(&mut self, key: &XrHostKey, act: &XrHostAction) -> Result<(), String> {
        if Self::refresh_slot(&self.pin_dir, MAP_HOST_CHAN, &mut self.host_chan_fd, &mut self.host_chan_ino) {
            self.generation = self.generation.wrapping_add(1);
        }
        let fd = self.host_chan_fd.as_ref().ok_or("xr_host_chan_map not pinned")?;
        let k = key.to_bytes();
        let v = act.to_bytes();
        xr_sys::bpf_map_update_elem(fd, &k, &v, xr_sys::BPF_ANY)
            .map_err(|e| format!("bpf update {MAP_HOST_CHAN}: {e}"))
    }

    fn delete_host_action(&mut self, key: &XrHostKey) -> Result<(), String> {
        if Self::refresh_slot(&self.pin_dir, MAP_HOST_CHAN, &mut self.host_chan_fd, &mut self.host_chan_ino) {
            self.generation = self.generation.wrapping_add(1);
        }
        let fd = self.host_chan_fd.as_ref().ok_or("xr_host_chan_map not pinned")?;
        let k = key.to_bytes();
        xr_sys::bpf_map_delete_elem(fd, &k)
            .map_err(|e| format!("bpf delete {MAP_HOST_CHAN}: {e}"))?;
        Ok(())
    }

    fn list_host_stats(&mut self) -> Result<Vec<(XrHostKey, XrHostStats)>, String> {
        if Self::refresh_slot(&self.pin_dir, MAP_HOST_STATS, &mut self.host_stats_fd, &mut self.host_stats_ino) {
            self.generation = self.generation.wrapping_add(1);
        }
        let fd = self.host_stats_fd.as_ref().ok_or("xr_host_stats_map not pinned")?;
        let mut out = Vec::new();
        let mut cur_key: Option<[u8; 20]> = None;
        let mut next_key = [0u8; 20];
        let mut val_buf = [0u8; 64];
        // Bound iteration to max map capacity (256) to prevent livelock on concurrent LRU churn.
        for _ in 0..256 {
            let has_next = xr_sys::bpf_map_get_next_key(
                fd,
                cur_key.as_ref().map(|k| k.as_slice()),
                &mut next_key,
            )
            .map_err(|e| format!("bpf get_next_key {MAP_HOST_STATS}: {e}"))?;
            if !has_next {
                break;
            }
            if xr_sys::bpf_map_lookup_elem(fd, &next_key, &mut val_buf).is_ok() {
                if let (Ok(k), Ok(v)) = (XrHostKey::from_bytes(&next_key), XrHostStats::from_bytes(&val_buf)) {
                    out.push((k, v));
                }
            }
            cur_key = Some(next_key);
        }
        Ok(out)
    }

    fn list_classified_flows(&mut self, limit: usize) -> Result<Vec<XrClassifiedFlow>, String> {
        if Self::refresh_slot(
            &self.pin_dir,
            MAP_FLOW_STATS,
            &mut self.flow_stats_fd,
            &mut self.flow_stats_ino,
        ) {
            self.flow_scan_cursor = None;
            self.generation = self.generation.wrapping_add(1);
        }
        let Some(fd) = self.flow_stats_fd.as_ref() else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut next_key = [0u8; 48];
        let mut val_buf = [0u8; 160];
        // Resume from the previous tick's cursor so classification updates
        // beyond the first scan window are not starved by stable hash-order
        // iteration. Wrap to the map head when the cursor is exhausted.
        let mut cur_key: Option<[u8; 48]> = self.flow_scan_cursor;
        let mut wrapped = false;
        let scan_cap = limit.saturating_mul(8).clamp(64, 512);
        let mut scanned = 0usize;
        while scanned < scan_cap && out.len() < limit {
            let has_next = xr_sys::bpf_map_get_next_key(
                fd,
                cur_key.as_ref().map(|k| k.as_slice()),
                &mut next_key,
            )
            .map_err(|e| format!("bpf get_next_key {MAP_FLOW_STATS}: {e}"))?;
            if !has_next {
                if wrapped {
                    self.flow_scan_cursor = None;
                    break;
                }
                wrapped = true;
                cur_key = None;
                continue;
            }
            scanned += 1;
            if xr_sys::bpf_map_lookup_elem_flags(fd, &next_key, &mut val_buf, xr_sys::BPF_F_LOCK)
                .is_ok()
            {
                let classified = val_buf[145];
                if classified != 0 {
                    if let Ok(key) = XrFlowTupleKey::from_bytes(&next_key) {
                        out.push(XrClassifiedFlow {
                            key,
                            cls_id: val_buf[146],
                            cls_dscp: val_buf[147],
                            last_seen_ns: u64::from_ne_bytes(val_buf[32..40].try_into().unwrap()),
                        });
                    }
                }
            }
            cur_key = Some(next_key);
        }
        self.flow_scan_cursor = cur_key;
        Ok(out)
    }

    fn read_flow_metrics(&mut self) -> Result<XrFlowMetrics, String> {
        if Self::refresh_slot(&self.pin_dir, MAP_FLOW_METRICS, &mut self.metrics_fd, &mut self.metrics_ino) {
            self.generation = self.generation.wrapping_add(1);
        }
        let fd = self.metrics_fd.as_ref().ok_or("xr_flow_metrics not pinned")?;
        let key = 0u32.to_ne_bytes();
        let stride = 64usize; // 64 is already a multiple of 8 for PERCPU_ARRAY.
        let mut buf = vec![0u8; self.possible_cpus * stride];
        xr_sys::bpf_map_lookup_elem(fd, &key, &mut buf)
            .map_err(|e| format!("bpf lookup {MAP_FLOW_METRICS}: {e}"))?;
        let mut sum = XrFlowMetrics::default();
        for cpu in 0..self.possible_cpus {
            let chunk = &buf[cpu * stride..(cpu + 1) * stride];
            sum.add_assign(&XrFlowMetrics::from_bytes(chunk)?);
        }
        Ok(sum)
    }
}

/// Deterministic in-memory BPF map store for host tests and `ai-qos self-test`.
#[derive(Debug, Clone)]
pub struct MockBpfMaps {
    pub cfg: XrAiqosCfg,
    pub nodes: [XrTreeNode; XR_MODEL_NODE_COUNT],
    pub host_actions: BTreeMap<XrHostKey, XrHostAction>,
    pub host_stats: BTreeMap<XrHostKey, XrHostStats>,
    pub classified_flows: Vec<XrClassifiedFlow>,
    pub metrics: XrFlowMetrics,
    pub heartbeat_updates: u64,
    pub generation: u64,
    pub model_upload_count: u64,
}

impl Default for MockBpfMaps {
    fn default() -> Self {
        Self {
            cfg: XrAiqosCfg::default(),
            nodes: [XrTreeNode::default(); XR_MODEL_NODE_COUNT],
            host_actions: BTreeMap::new(),
            host_stats: BTreeMap::new(),
            classified_flows: Vec::new(),
            metrics: XrFlowMetrics::default(),
            heartbeat_updates: 0,
            generation: 0,
            model_upload_count: 0,
        }
    }
}

impl BpfMapsBackend for MockBpfMaps {
    fn map_generation(&self) -> u64 {
        self.generation
    }
    fn available(&self) -> bool {
        true
    }
    fn write_cfg(&mut self, cfg: &XrAiqosCfg) -> Result<(), String> {
        self.cfg = *cfg;
        self.heartbeat_updates += 1;
        Ok(())
    }
    fn read_cfg(&mut self) -> Result<XrAiqosCfg, String> {
        Ok(self.cfg)
    }
    fn upload_model_nodes(&mut self, nodes: &[XrTreeNode; XR_MODEL_NODE_COUNT]) -> Result<(), String> {
        self.nodes = *nodes;
        self.model_upload_count += 1;
        Ok(())
    }
    fn set_host_action(&mut self, key: &XrHostKey, act: &XrHostAction) -> Result<(), String> {
        self.host_actions.insert(*key, *act);
        Ok(())
    }
    fn delete_host_action(&mut self, key: &XrHostKey) -> Result<(), String> {
        self.host_actions.remove(key);
        Ok(())
    }
    fn list_host_stats(&mut self) -> Result<Vec<(XrHostKey, XrHostStats)>, String> {
        Ok(self.host_stats.iter().map(|(&k, &v)| (k, v)).collect())
    }
    fn list_classified_flows(&mut self, limit: usize) -> Result<Vec<XrClassifiedFlow>, String> {
        Ok(self.classified_flows.iter().take(limit).copied().collect())
    }
    fn read_flow_metrics(&mut self) -> Result<XrFlowMetrics, String> {
        Ok(self.metrics)
    }
}

/// Refresh `heartbeat_ns` from `CLOCK_MONOTONIC` (matching `bpf_ktime_get_ns()`)
/// and push `xr_aiqos_cfg` to keep the kernel delay-gate fail-open watchdog fed.
pub fn heartbeat_tick(maps: &mut dyn BpfMapsBackend, cfg: &mut XrAiqosCfg) -> Result<u64, String> {
    let now = xr_sys::monotonic_ns().map_err(|e| format!("clock_gettime monotonic: {e}"))?;
    cfg.version = XR_AIQOS_CFG_VERSION;
    cfg.heartbeat_ns = now;
    maps.write_cfg(cfg)?;
    Ok(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_c_struct_sizes_and_serialization_roundtrips() {
        assert_eq!(size_of::<XrAiqosCfg>(), 48);
        assert_eq!(size_of::<XrTreeNode>(), 16);
        assert_eq!(size_of::<XrHostKey>(), 20);
        assert_eq!(size_of::<XrHostAction>(), 16);
        assert_eq!(size_of::<XrHostStats>(), 64);
        assert_eq!(size_of::<XrFlowMetrics>(), 64);
        assert_eq!(size_of::<XrFlowEvent>(), 192);
        assert_eq!(size_of::<XrFlowTupleKey>(), 48);

        let mut raw_v4 = [0u8; 48];
        raw_v4[0] = 4;
        raw_v4[1] = 17;
        raw_v4[40..42].copy_from_slice(&100u16.to_ne_bytes());
        raw_v4[42..44].copy_from_slice(&200u16.to_ne_bytes());
        raw_v4[44..46].copy_from_slice(&0x1234u16.to_ne_bytes());
        let parsed_v4 = XrFlowTupleKey::from_bytes(&raw_v4).unwrap();
        assert_eq!(parsed_v4.family, AF_INET);
        assert_eq!(parsed_v4.vlan_tci, 100);
        assert_eq!(parsed_v4.inner_vlan_tci, 200);
        assert_eq!(parsed_v4.pppoe_sid, 0x1234);
        let mut raw_v6 = [0u8; 48];
        raw_v6[0] = 6;
        raw_v6[1] = 6;
        assert_eq!(XrFlowTupleKey::from_bytes(&raw_v6).unwrap().family, AF_INET6);

        let cfg = XrAiqosCfg {
            version: XR_AIQOS_CFG_VERSION,
            flags: XR_AIQOS_F_ENABLE_DSCP | XR_AIQOS_F_ENABLE_GATE | XR_AIQOS_F_ENABLE_HOST_CHAN,
            gate_pkts: XR_AIQOS_DEFAULT_GATE_PKTS,
            watchdog_ms: 10_000,
            heartbeat_ns: 0x0123_4567_89AB_CDEF,
            htb_major: 1,
            lan_v6_prefix_len: 64,
            lan_net: u32::from_ne_bytes([192, 168, 1, 0]),
            lan_mask: u32::from_ne_bytes([255, 255, 255, 0]),
            lan_v6_prefix: [
                u32::from_ne_bytes([0x20, 0x01, 0x0d, 0xb8]),
                u32::from_ne_bytes([0xab, 0xcd, 0x00, 0x01]),
            ],
        };
        assert_eq!(XrAiqosCfg::from_bytes(&cfg.to_bytes()).unwrap(), cfg);

        let node = XrTreeNode {
            threshold: 400,
            feat_idx: 9,
            is_leaf: 1,
            left_idx: 0,
            right_idx: 0,
            leaf_class: 3,
            leaf_dscp: 18,
            confidence_pm: 880,
            reserved: 0,
        };
        assert_eq!(XrTreeNode::from_bytes(&node.to_bytes()).unwrap(), node);

        let key = XrHostKey::from_ipv4_octets([192, 168, 1, 42]);
        assert_eq!(key.display_ip(), "192.168.1.42");
        assert_eq!(XrHostKey::from_bytes(&key.to_bytes()).unwrap(), key);

        let act = XrHostAction {
            wan_chan: 12,
            flags: XR_HOST_ACT_F_HEAVY_BULKER | XR_HOST_ACT_F_DEMOTE_TO_BULK,
            max_dscp: 8,
            pad: 0,
            reserved: [0; 3],
        };
        assert_eq!(XrHostAction::from_bytes(&act.to_bytes()).unwrap(), act);

        let stats = XrHostStats {
            total_bytes: 500_000_000,
            total_pkts: 400_000,
            active_flows: 14,
            class_flows: [0, 1, 2, 1, 2, 8],
            last_seen_ns: 99_999_999,
            reserved: 0,
        };
        let raw_stats = stats.to_bytes();
        assert_eq!(&raw_stats[44..48], &[0, 0, 0, 0]); // explicit alignment padding
        assert_eq!(XrHostStats::from_bytes(&raw_stats).unwrap(), stats);

        let ev = XrFlowEvent {
            magic: XR_FLOW_EVENT_MAGIC,
            version: XR_FLOW_EVENT_VERSION,
            event_type: XR_FLOW_EVT_EARLY_8,
            packets: 8,
            bytes: 1200,
            len_sum: 1200,
            len_min: 100,
            len_max: 200,
            fwd_packets: 4,
            rev_packets: 4,
            fwd_bytes: 600,
            rev_bytes: 600,
            saddr: key.ip,
            daddr: XrHostKey::from_ipv4_octets([1, 1, 1, 1]).ip,
            sport: u16::from_ne_bytes(44321u16.to_be_bytes()),
            dport: u16::from_ne_bytes(443u16.to_be_bytes()),
            family: AF_INET,
            proto: 17,
            len_hist: [2, 6, 0, 0],
            sample_packets: 8,
            ..Default::default()
        };
        assert_eq!(XrFlowEvent::from_bytes(&ev.to_bytes()).unwrap(), ev);
    }

    #[test]
    fn mock_bpf_maps_heartbeat_and_host_ops() {
        let mut mock = MockBpfMaps::default();
        let mut cfg = XrAiqosCfg::default();
        let ts = heartbeat_tick(&mut mock, &mut cfg).unwrap();
        assert!(ts > 0);
        assert_eq!(mock.read_cfg().unwrap().heartbeat_ns, ts);
        assert_eq!(mock.heartbeat_updates, 1);

        let host = XrHostKey::from_ipv4_octets([192, 168, 1, 99]);
        let act = XrHostAction {
            wan_chan: 10,
            flags: XR_HOST_ACT_F_HEAVY_BULKER,
            max_dscp: 8,
            pad: 0,
            reserved: [0; 3],
        };
        mock.set_host_action(&host, &act).unwrap();
        assert_eq!(mock.host_actions.get(&host), Some(&act));
        mock.delete_host_action(&host).unwrap();
        assert!(!mock.host_actions.contains_key(&host));
    }

    #[test]
    fn pin_inode_detects_recreation_and_resets_cursor() {
        let tmp = std::env::temp_dir().join(format!("xr-bpf-ino-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let pin = tmp.join(MAP_FLOW_STATS);
        fs::write(&pin, b"v1").unwrap();
        let ino1 = stat_pin_inode(pin.to_str().unwrap()).unwrap();

        // Unlink and recreate a distinct file (different inode on tmpfs/ext4/btrfs)
        let pin_new = tmp.join("xr_flow_stats.new");
        fs::write(&pin_new, b"v2").unwrap();
        fs::rename(&pin_new, &pin).unwrap();
        let ino2 = stat_pin_inode(pin.to_str().unwrap()).unwrap();
        assert_ne!(ino1, ino2, "recreated pinned path must have distinct inode");

        // Simulate LinuxBpfMaps tracking stale inode + non-empty cursor
        let mut maps = LinuxBpfMaps::open(Some(tmp.to_str().unwrap()));
        let gen0 = maps.map_generation();
        maps.flow_stats_ino = Some(ino1);
        maps.flow_scan_cursor = Some([0xAAu8; 48]);
        maps.try_reopen();
        assert_eq!(maps.flow_scan_cursor, None, "cursor must reset when pinned inode changes");
        assert_eq!(maps.map_generation(), gen0 + 1, "generation must bump exactly once on inode change");

        // Re-running try_reopen() on the same unopenable regular file must NOT churn generation.
        maps.try_reopen();
        assert_eq!(maps.map_generation(), gen0 + 1, "failed reopen on unchanged inode must not churn generation");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn abi_v3_and_legacy_length_rejection() {
        assert_eq!(XR_AIQOS_CFG_VERSION, 3);
        assert_eq!(XrAiqosCfg::default().version, 3);
        // Legacy 32 B xr_aiqos_cfg and 40 B xr_flow_key must be rejected cleanly.
        assert!(XrAiqosCfg::from_bytes(&[0u8; 32]).is_err());
        assert!(XrFlowTupleKey::from_bytes(&[0u8; 40]).is_err());
        // 48 B buffer with legacy version=2 must also be rejected cleanly (Minor-4).
        let mut v2_buf = XrAiqosCfg::default().to_bytes();
        v2_buf[0..4].copy_from_slice(&2u32.to_ne_bytes());
        assert!(XrAiqosCfg::from_bytes(&v2_buf).is_err());
        // A1: identical 5-tuples with different VLAN/PPPoE IDs produce distinct 48 B keys.
        let mut k1 = [0u8; 48];
        k1[0] = 4;
        k1[1] = 6;
        k1[40..42].copy_from_slice(&100u16.to_ne_bytes());
        k1[44..46].copy_from_slice(&0x0001u16.to_ne_bytes());
        let mut k2 = k1;
        k2[40..42].copy_from_slice(&200u16.to_ne_bytes());
        assert_ne!(
            XrFlowTupleKey::from_bytes(&k1).unwrap(),
            XrFlowTupleKey::from_bytes(&k2).unwrap()
        );
    }
}
