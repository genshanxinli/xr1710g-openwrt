//! Contract B: Pure-Rust `AF_NETLINK` Hardware Executors (`NETLINK_GENERIC` + `NETLINK_ROUTE`).
//!
//! 1. `PpeGenlBackend`: Binary Generic Netlink `"airoha_ppe"` (`996-02 / 996-06 / 996-18`) client with
//!    dynamic `CTRL_CMD_GETFAMILY` resolution, batched `CMD_REWEIGHT_BATCH` (<= 32),
//!    `CMD_MIGRATE_HOST`, `CMD_GET_STATS`, `CMD_GET_HEALTH`, token-bucket rate limiter & backoff.
//!    ZERO ASCII debugfs!
//! 2. `QdmaNetlinkBackend`: One-time `tc` HTB tree initialization (`offload default 2`,
//!    main `1:2` + pre-created isolation pool `1:10..=1:24`, never `sh -c`), followed by
//!    ZERO-`fork` runtime CIR/PIR/quantum updates via pure Rust `NETLINK_ROUTE` `RTM_NEWTCLASS`.

use std::fs;
use std::mem::size_of;
use std::process::Command;

use crate::bpf_maps::XrHostKey;
use crate::common::valid_ifname;

// --- Contract B: Generic Netlink "airoha_ppe" ABI ---
pub const AIROHA_PPE_GENL_NAME: &str = "airoha_ppe";
pub const AIROHA_PPE_GENL_VERSION: u8 = 1;
pub const AIROHA_PPE_MAX_REWEIGHT_BATCH: usize = 32;

#[allow(dead_code)]
pub const AIROHA_PPE_CMD_UNSPEC: u8 = 0;
pub const AIROHA_PPE_CMD_REWEIGHT_BATCH: u8 = 1;
pub const AIROHA_PPE_CMD_MIGRATE_HOST: u8 = 2;
pub const AIROHA_PPE_CMD_GET_STATS: u8 = 3;
pub const AIROHA_PPE_CMD_GET_HEALTH: u8 = 4;

#[allow(dead_code)]
pub const AIROHA_PPE_ATTR_UNSPEC: u16 = 0;
pub const AIROHA_PPE_ATTR_FLOW_ENTRY: u16 = 1;
#[allow(dead_code)]
pub const AIROHA_PPE_ATTR_FLOW_LIST: u16 = 2;
pub const AIROHA_PPE_ATTR_HOST_REQ: u16 = 3;
pub const AIROHA_PPE_ATTR_STATS: u16 = 4;
pub const AIROHA_PPE_ATTR_APPLIED: u16 = 5;
pub const AIROHA_PPE_ATTR_MISSED: u16 = 6;
pub const AIROHA_PPE_ATTR_MATCHED: u16 = 7;
pub const AIROHA_PPE_ATTR_HEALTH: u16 = 8;

pub const AIROHA_PPE_WATERLINE_OK: u8 = 0;
pub const AIROHA_PPE_WATERLINE_WARN: u8 = 1;
pub const AIROHA_PPE_WATERLINE_CRIT: u8 = 2;

#[allow(dead_code)]
pub const AIROHA_PPE_HEALTH_F_FOE_STATS: u8 = 1 << 0;
pub const AIROHA_PPE_HEALTH_F_DUAL_PPE: u8 = 1 << 1;

#[allow(dead_code)]
pub const AIROHA_PPE_RW_F_BIDIR: u16 = 1 << 0;
pub const AIROHA_PPE_RW_F_SET_CHAN: u16 = 1 << 1;
pub const AIROHA_PPE_RW_F_SET_DSCP: u16 = 1 << 2;
#[allow(dead_code)]
pub const AIROHA_PPE_RW_F_INCLUDE_PENDING: u16 = 1 << 3;

#[allow(dead_code)]
pub const PPE_EGRESS_ANY_WIRED: u8 = 0;
pub const PPE_EGRESS_WAN_QDMA1: u8 = 2;
#[allow(dead_code)]
pub const PPE_EGRESS_LAN2_QDMA0: u8 = 4;

// Linux Netlink / Generic Netlink / rtnetlink constants.
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 0x0001;
const NLM_F_ACK: u16 = 0x0004;
const NLA_F_NESTED: u16 = 1 << 15;

const GENL_ID_CTRL: u16 = 0x0010;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

const RTM_NEWTCLASS: u16 = 40;
const TCA_KIND: u16 = 1;
const TCA_OPTIONS: u16 = 2;
const TCA_HTB_PARMS: u16 = 1;
const TCA_HTB_RATE64: u16 = 6;
const TCA_HTB_CEIL64: u16 = 7;

pub const HTB_MAJOR: u16 = 1;
pub const HTB_MAIN_WAN_CHAN: u8 = 2;
pub const HTB_ISOLATION_FIRST_CHAN: u8 = 10;
pub const HTB_ISOLATION_LAST_CHAN: u8 = 24;
pub const HTB_10G_QUANTUM_BYTES: u32 = 65_536;

/// Contract B: `struct airoha_ppe_reweight_req` (exact 64 B).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AirohaPpeReweightReq {
    pub family: u8,
    pub proto: u8,
    pub qid: u8,
    pub chan: u8,
    pub dscp: u8,
    pub pad0: u8,
    pub flags: u16,
    pub sport: u16,
    pub dport: u16,
    pub reserved0: u32,
    pub saddr: [u32; 4],
    pub daddr: [u32; 4],
    pub reserved1: [u32; 4],
}

impl AirohaPpeReweightReq {
    pub fn to_bytes(&self) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[0] = self.family;
        b[1] = self.proto;
        b[2] = self.qid;
        b[3] = self.chan;
        b[4] = self.dscp;
        b[5] = self.pad0;
        b[6..8].copy_from_slice(&self.flags.to_ne_bytes());
        b[8..10].copy_from_slice(&self.sport.to_ne_bytes());
        b[10..12].copy_from_slice(&self.dport.to_ne_bytes());
        b[12..16].copy_from_slice(&self.reserved0.to_ne_bytes());
        for i in 0..4 {
            b[16 + i * 4..20 + i * 4].copy_from_slice(&self.saddr[i].to_ne_bytes());
            b[32 + i * 4..36 + i * 4].copy_from_slice(&self.daddr[i].to_ne_bytes());
            b[48 + i * 4..52 + i * 4].copy_from_slice(&self.reserved1[i].to_ne_bytes());
        }
        b
    }

    #[allow(dead_code)]
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 64 {
            return Err(format!("short AirohaPpeReweightReq: {} < 64", b.len()));
        }
        let mut saddr = [0u32; 4];
        let mut daddr = [0u32; 4];
        let mut reserved1 = [0u32; 4];
        for i in 0..4 {
            saddr[i] = u32::from_ne_bytes(b[16 + i * 4..20 + i * 4].try_into().unwrap());
            daddr[i] = u32::from_ne_bytes(b[32 + i * 4..36 + i * 4].try_into().unwrap());
            reserved1[i] = u32::from_ne_bytes(b[48 + i * 4..52 + i * 4].try_into().unwrap());
        }
        Ok(Self {
            family: b[0],
            proto: b[1],
            qid: b[2],
            chan: b[3],
            dscp: b[4],
            pad0: b[5],
            flags: u16::from_ne_bytes(b[6..8].try_into().unwrap()),
            sport: u16::from_ne_bytes(b[8..10].try_into().unwrap()),
            dport: u16::from_ne_bytes(b[10..12].try_into().unwrap()),
            reserved0: u32::from_ne_bytes(b[12..16].try_into().unwrap()),
            saddr,
            daddr,
            reserved1,
        })
    }
}

/// Contract B: `struct airoha_ppe_migrate_host_req` (exact 32 B).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AirohaPpeMigrateHostReq {
    pub family: u8,
    pub target_chan: u8,
    pub egress_port: u8,
    pub pad0: u8,
    pub max_entries: u16,
    pub flags: u16,
    pub host_ip: [u32; 4],
    pub reserved: [u32; 2],
}

impl AirohaPpeMigrateHostReq {
    pub fn for_host(key: &XrHostKey, target_chan: u8, egress_port: u8, max_entries: u16) -> Self {
        Self {
            family: key.family,
            target_chan,
            egress_port,
            pad0: 0,
            max_entries,
            flags: 0,
            host_ip: key.ip,
            reserved: [0; 2],
        }
    }

    pub fn to_bytes(&self) -> [u8; 32] {
        let mut b = [0u8; 32];
        b[0] = self.family;
        b[1] = self.target_chan;
        b[2] = self.egress_port;
        b[3] = self.pad0;
        b[4..6].copy_from_slice(&self.max_entries.to_ne_bytes());
        b[6..8].copy_from_slice(&self.flags.to_ne_bytes());
        for i in 0..4 {
            b[8 + i * 4..12 + i * 4].copy_from_slice(&self.host_ip[i].to_ne_bytes());
        }
        b[24..28].copy_from_slice(&self.reserved[0].to_ne_bytes());
        b[28..32].copy_from_slice(&self.reserved[1].to_ne_bytes());
        b
    }

    #[allow(dead_code)]
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 32 {
            return Err(format!("short AirohaPpeMigrateHostReq: {} < 32", b.len()));
        }
        let mut host_ip = [0u32; 4];
        for i in 0..4 {
            host_ip[i] = u32::from_ne_bytes(b[8 + i * 4..12 + i * 4].try_into().unwrap());
        }
        Ok(Self {
            family: b[0],
            target_chan: b[1],
            egress_port: b[2],
            pad0: b[3],
            max_entries: u16::from_ne_bytes(b[4..6].try_into().unwrap()),
            flags: u16::from_ne_bytes(b[6..8].try_into().unwrap()),
            host_ip,
            reserved: [
                u32::from_ne_bytes(b[24..28].try_into().unwrap()),
                u32::from_ne_bytes(b[28..32].try_into().unwrap()),
            ],
        })
    }
}

/// Contract B: `struct airoha_ppe_reweight_stats` (exact 48 B).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AirohaPpeReweightStats {
    pub reweight_ok: u64,
    pub reweight_pending_ok: u64,
    pub reweight_miss: u64,
    pub reweight_err: u64,
    pub migrate_host_ok: u64,
    pub migrate_host_skipped: u64,
}

impl AirohaPpeReweightStats {
    #[allow(dead_code)]
    pub fn to_bytes(&self) -> [u8; 48] {
        let mut b = [0u8; 48];
        b[0..8].copy_from_slice(&self.reweight_ok.to_ne_bytes());
        b[8..16].copy_from_slice(&self.reweight_pending_ok.to_ne_bytes());
        b[16..24].copy_from_slice(&self.reweight_miss.to_ne_bytes());
        b[24..32].copy_from_slice(&self.reweight_err.to_ne_bytes());
        b[32..40].copy_from_slice(&self.migrate_host_ok.to_ne_bytes());
        b[40..48].copy_from_slice(&self.migrate_host_skipped.to_ne_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() < 48 {
            return Err(format!("short AirohaPpeReweightStats: {} < 48", b.len()));
        }
        Ok(Self {
            reweight_ok: u64::from_ne_bytes(b[0..8].try_into().unwrap()),
            reweight_pending_ok: u64::from_ne_bytes(b[8..16].try_into().unwrap()),
            reweight_miss: u64::from_ne_bytes(b[16..24].try_into().unwrap()),
            reweight_err: u64::from_ne_bytes(b[24..32].try_into().unwrap()),
            migrate_host_ok: u64::from_ne_bytes(b[32..40].try_into().unwrap()),
            migrate_host_skipped: u64::from_ne_bytes(b[40..48].try_into().unwrap()),
        })
    }
}

/// Contract B (`996-18`): `struct airoha_ppe_health_stats` (exact 64 B).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AirohaPpeHealthStats {
    pub sram_entries: u32,
    pub total_entries: u32,
    pub bnd_total: u32,
    pub bnd_ipv4: u32,
    pub bnd_ipv6: u32,
    pub bnd_l2: u32,
    pub sw_flows_total: u32,
    pub sw_l2_flows: u32,
    pub unb_pending: u32,
    pub sram_util_permille: u32,
    pub bind_rate: u16,
    pub age_tcp_sec: u16,
    pub age_udp_sec: u16,
    pub waterline_state: u8,
    pub flags: u8,
    pub reserved: [u32; 4],
}

impl AirohaPpeHealthStats {
    #[allow(dead_code)]
    pub fn to_bytes(&self) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[0..4].copy_from_slice(&self.sram_entries.to_ne_bytes());
        b[4..8].copy_from_slice(&self.total_entries.to_ne_bytes());
        b[8..12].copy_from_slice(&self.bnd_total.to_ne_bytes());
        b[12..16].copy_from_slice(&self.bnd_ipv4.to_ne_bytes());
        b[16..20].copy_from_slice(&self.bnd_ipv6.to_ne_bytes());
        b[20..24].copy_from_slice(&self.bnd_l2.to_ne_bytes());
        b[24..28].copy_from_slice(&self.sw_flows_total.to_ne_bytes());
        b[28..32].copy_from_slice(&self.sw_l2_flows.to_ne_bytes());
        b[32..36].copy_from_slice(&self.unb_pending.to_ne_bytes());
        b[36..40].copy_from_slice(&self.sram_util_permille.to_ne_bytes());
        b[40..42].copy_from_slice(&self.bind_rate.to_ne_bytes());
        b[42..44].copy_from_slice(&self.age_tcp_sec.to_ne_bytes());
        b[44..46].copy_from_slice(&self.age_udp_sec.to_ne_bytes());
        b[46] = self.waterline_state;
        b[47] = self.flags;
        for i in 0..4 {
            b[48 + i * 4..52 + i * 4].copy_from_slice(&self.reserved[i].to_ne_bytes());
        }
        b
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        if b.len() != 64 {
            return Err(format!("invalid AirohaPpeHealthStats len: {} != 64", b.len()));
        }
        let sram_util_permille = u32::from_ne_bytes(b[36..40].try_into().unwrap());
        if sram_util_permille > 1000 {
            return Err(format!(
                "invalid AirohaPpeHealthStats sram_util_permille: {sram_util_permille} > 1000"
            ));
        }
        let waterline_state = b[46];
        if waterline_state > AIROHA_PPE_WATERLINE_CRIT {
            return Err(format!(
                "invalid AirohaPpeHealthStats waterline_state: {waterline_state}"
            ));
        }
        let mut reserved = [0u32; 4];
        for i in 0..4 {
            reserved[i] = u32::from_ne_bytes(b[48 + i * 4..52 + i * 4].try_into().unwrap());
        }
        Ok(Self {
            sram_entries: u32::from_ne_bytes(b[0..4].try_into().unwrap()),
            total_entries: u32::from_ne_bytes(b[4..8].try_into().unwrap()),
            bnd_total: u32::from_ne_bytes(b[8..12].try_into().unwrap()),
            bnd_ipv4: u32::from_ne_bytes(b[12..16].try_into().unwrap()),
            bnd_ipv6: u32::from_ne_bytes(b[16..20].try_into().unwrap()),
            bnd_l2: u32::from_ne_bytes(b[20..24].try_into().unwrap()),
            sw_flows_total: u32::from_ne_bytes(b[24..28].try_into().unwrap()),
            sw_l2_flows: u32::from_ne_bytes(b[28..32].try_into().unwrap()),
            unb_pending: u32::from_ne_bytes(b[32..36].try_into().unwrap()),
            sram_util_permille,
            bind_rate: u16::from_ne_bytes(b[40..42].try_into().unwrap()),
            age_tcp_sec: u16::from_ne_bytes(b[42..44].try_into().unwrap()),
            age_udp_sec: u16::from_ne_bytes(b[44..46].try_into().unwrap()),
            waterline_state,
            flags: b[47],
            reserved,
        })
    }

    pub fn compute_waterline(bnd_total: u32, sram_entries: u32) -> (u32, u8) {
        let util = if sram_entries == 0 {
            0
        } else {
            (((bnd_total as u64) * 1000) / (sram_entries as u64)).min(1000) as u32
        };
        let state = if util >= 900 {
            AIROHA_PPE_WATERLINE_CRIT
        } else if util >= 800 {
            AIROHA_PPE_WATERLINE_WARN
        } else {
            AIROHA_PPE_WATERLINE_OK
        };
        (util, state)
    }

    #[allow(dead_code)]
    pub fn is_dual_ppe_16k(&self) -> bool {
        (self.flags & AIROHA_PPE_HEALTH_F_DUAL_PPE) != 0 && self.sram_entries >= 16_384
    }
}

// Compile-time exact byte-size guards matching Contract B.
const _: () = {
    assert!(size_of::<AirohaPpeReweightReq>() == 64);
    assert!(size_of::<AirohaPpeMigrateHostReq>() == 32);
    assert!(size_of::<AirohaPpeReweightStats>() == 48);
    assert!(size_of::<AirohaPpeHealthStats>() == 64);
};

// --- Netlink Framing Helpers ---

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn push_nla(buf: &mut Vec<u8>, nla_type: u16, payload: &[u8]) {
    let nla_len = (4 + payload.len()) as u16;
    buf.extend_from_slice(&nla_len.to_ne_bytes());
    buf.extend_from_slice(&nla_type.to_ne_bytes());
    buf.extend_from_slice(payload);
    let pad = align4(payload.len()) - payload.len();
    buf.resize(buf.len() + pad, 0);
}

fn build_genl_msg(family_id: u16, flags: u16, seq: u32, cmd: u8, version: u8, attrs: &[u8]) -> Vec<u8> {
    let total_len = (16 + 4 + attrs.len()) as u32;
    let mut msg = Vec::with_capacity(total_len as usize);
    msg.extend_from_slice(&total_len.to_ne_bytes());
    msg.extend_from_slice(&family_id.to_ne_bytes());
    msg.extend_from_slice(&flags.to_ne_bytes());
    msg.extend_from_slice(&seq.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes()); // nlmsg_pid
    // genlmsghdr (4 B): cmd, version, reserved(u16)
    msg.push(cmd);
    msg.push(version);
    msg.extend_from_slice(&0u16.to_ne_bytes());
    msg.extend_from_slice(attrs);
    msg
}

pub fn encode_ctrl_getfamily(seq: u32, name: &str) -> Vec<u8> {
    let mut attrs = Vec::new();
    let mut cstr = name.as_bytes().to_vec();
    cstr.push(0);
    push_nla(&mut attrs, CTRL_ATTR_FAMILY_NAME, &cstr);
    build_genl_msg(GENL_ID_CTRL, NLM_F_REQUEST, seq, CTRL_CMD_GETFAMILY, 1, &attrs)
}

pub fn encode_ppe_reweight_batch(
    family_id: u16,
    seq: u32,
    entries: &[AirohaPpeReweightReq],
) -> Result<Vec<u8>, String> {
    if entries.is_empty() || entries.len() > AIROHA_PPE_MAX_REWEIGHT_BATCH {
        return Err(format!(
            "reweight batch size {} out of 1..={AIROHA_PPE_MAX_REWEIGHT_BATCH}",
            entries.len()
        ));
    }
    let mut attrs = Vec::with_capacity(entries.len() * 68);
    for req in entries {
        if req.qid > 7 {
            return Err(format!("invalid qid {} > 7", req.qid));
        }
        if (req.flags & AIROHA_PPE_RW_F_SET_CHAN) != 0 && req.chan > 31 {
            return Err(format!("invalid chan {} > 31", req.chan));
        }
        if (req.flags & AIROHA_PPE_RW_F_SET_DSCP) != 0 && req.dscp > 63 {
            return Err(format!("invalid dscp {} > 63", req.dscp));
        }
        push_nla(&mut attrs, AIROHA_PPE_ATTR_FLOW_ENTRY, &req.to_bytes());
    }
    // Kernel `996-02 / 996-06 / 996-18` sends a `genlmsg_reply` payload; omit `NLM_F_ACK` to avoid
    // queuing a second trailing `NLMSG_ERROR` ACK that would desync subsequent calls.
    Ok(build_genl_msg(
        family_id,
        NLM_F_REQUEST,
        seq,
        AIROHA_PPE_CMD_REWEIGHT_BATCH,
        AIROHA_PPE_GENL_VERSION,
        &attrs,
    ))
}

pub fn encode_ppe_migrate_host(
    family_id: u16,
    seq: u32,
    req: &AirohaPpeMigrateHostReq,
) -> Result<Vec<u8>, String> {
    if req.target_chan > 31 {
        return Err(format!("invalid target_chan {} > 31", req.target_chan));
    }
    if req.flags != 0 {
        return Err("migrate_host flags must be 0".to_string());
    }
    let mut attrs = Vec::with_capacity(36);
    push_nla(&mut attrs, AIROHA_PPE_ATTR_HOST_REQ, &req.to_bytes());
    Ok(build_genl_msg(
        family_id,
        NLM_F_REQUEST,
        seq,
        AIROHA_PPE_CMD_MIGRATE_HOST,
        AIROHA_PPE_GENL_VERSION,
        &attrs,
    ))
}

#[allow(dead_code)]
pub fn encode_ppe_get_stats(family_id: u16, seq: u32) -> Vec<u8> {
    build_genl_msg(
        family_id,
        NLM_F_REQUEST,
        seq,
        AIROHA_PPE_CMD_GET_STATS,
        AIROHA_PPE_GENL_VERSION,
        &[],
    )
}

#[allow(dead_code)]
pub fn encode_ppe_get_health(family_id: u16, seq: u32) -> Vec<u8> {
    build_genl_msg(
        family_id,
        NLM_F_REQUEST,
        seq,
        AIROHA_PPE_CMD_GET_HEALTH,
        AIROHA_PPE_GENL_VERSION,
        &[],
    )
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PpeBatchResult {
    pub applied: u32,
    pub missed: u32,
    /// Bit `i` set means request `i` of the batch matched a flow (applied or
    /// pending).  For `CMD_MIGRATE_HOST` the kernel has no per-request match
    /// bitmap and always reports 0 here while still sending the attribute.
    pub matched_mask: u32,
    /// True when the kernel reply carried `AIROHA_PPE_ATTR_MATCHED`.  The
    /// current kernel always includes it (even when all requests miss or the
    /// command has no bitmap), so its presence is the capability flag that
    /// distinguishes "all requests missed" from a legacy kernel that cannot
    /// attribute results per request.
    pub matched_present: bool,
}

fn iter_nlas(mut slice: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    while slice.len() >= 4 {
        let len = u16::from_ne_bytes([slice[0], slice[1]]) as usize;
        let ty = u16::from_ne_bytes([slice[2], slice[3]]) & 0x3FFF;
        if len < 4 || len > slice.len() {
            break;
        }
        out.push((ty, &slice[4..len]));
        let step = align4(len);
        if step >= slice.len() {
            break;
        }
        slice = &slice[step..];
    }
    out
}

pub fn parse_nl_error(buf: &[u8]) -> Result<Option<i32>, String> {
    if buf.len() < 16 {
        return Err(format!("truncated nlmsg: {}", buf.len()));
    }
    let nl_type = u16::from_ne_bytes([buf[4], buf[5]]);
    if nl_type == NLMSG_ERROR {
        if buf.len() < 20 {
            return Err("truncated NLMSG_ERROR".to_string());
        }
        let code = i32::from_ne_bytes(buf[16..20].try_into().unwrap());
        return Ok(Some(code));
    }
    Ok(None)
}

fn genl_attr_slice<'a>(buf: &'a [u8], ctx: &str) -> Result<&'a [u8], String> {
    if buf.len() < 20 {
        return Err(format!("short {ctx} reply: {} < 20", buf.len()));
    }
    let nl_len = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
    if nl_len < 20 || nl_len > buf.len() {
        return Err(format!(
            "invalid {ctx} nlmsg_len: {nl_len} (buf len {})",
            buf.len()
        ));
    }
    Ok(&buf[20..nl_len])
}

pub fn parse_ctrl_family_id(buf: &[u8]) -> Result<u16, String> {
    if let Some(err) = parse_nl_error(buf)? {
        return Err(format!("genl CTRL_CMD_GETFAMILY error {err}"));
    }
    let attrs = genl_attr_slice(buf, "genl ctrl")?;
    for (ty, payload) in iter_nlas(attrs) {
        if ty == CTRL_ATTR_FAMILY_ID && payload.len() >= 2 {
            return Ok(u16::from_ne_bytes([payload[0], payload[1]]));
        }
    }
    Err("CTRL_ATTR_FAMILY_ID missing in genl reply".to_string())
}

pub fn parse_ppe_applied_missed(buf: &[u8]) -> Result<PpeBatchResult, String> {
    if let Some(code) = parse_nl_error(buf)? {
        if code == 0 {
            // We never set NLM_F_ACK on these requests; a bare ACK means the
            // kernel did not send the command reply, so there is no result to
            // report and treating it as an empty success would hide errors.
            return Err("airoha_ppe genl reply missing (unexpected NLMSG_ERROR ack 0)".to_string());
        }
        return Err(format!("airoha_ppe genl error {code}"));
    }
    let attrs = genl_attr_slice(buf, "airoha_ppe")?;
    let mut res = PpeBatchResult::default();
    for (ty, payload) in iter_nlas(attrs) {
        if ty == AIROHA_PPE_ATTR_APPLIED && payload.len() >= 4 {
            res.applied = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
        } else if ty == AIROHA_PPE_ATTR_MISSED && payload.len() >= 4 {
            res.missed = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
        } else if ty == AIROHA_PPE_ATTR_MATCHED && payload.len() >= 4 {
            res.matched_mask = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
            res.matched_present = true;
        }
    }
    Ok(res)
}

pub fn parse_ppe_stats_reply(buf: &[u8]) -> Result<AirohaPpeReweightStats, String> {
    if let Some(code) = parse_nl_error(buf)? {
        return Err(format!("airoha_ppe get_stats error {code}"));
    }
    let attrs = genl_attr_slice(buf, "airoha_ppe stats")?;
    for (ty, payload) in iter_nlas(attrs) {
        if ty == AIROHA_PPE_ATTR_STATS {
            return AirohaPpeReweightStats::from_bytes(payload);
        }
    }
    Err("AIROHA_PPE_ATTR_STATS missing in reply".to_string())
}

pub fn parse_ppe_health_reply(buf: &[u8]) -> Result<AirohaPpeHealthStats, String> {
    if let Some(code) = parse_nl_error(buf)? {
        return Err(format!("airoha_ppe get_health error {code}"));
    }
    let attrs = genl_attr_slice(buf, "airoha_ppe health")?;
    for (ty, payload) in iter_nlas(attrs) {
        if ty == AIROHA_PPE_ATTR_HEALTH {
            return AirohaPpeHealthStats::from_bytes(payload);
        }
    }
    Err("AIROHA_PPE_ATTR_HEALTH missing in reply".to_string())
}

/// Summary returned by [`reweight_batch_resilient`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PpeBatchResilientResult {
    pub applied: u32,
    pub missed: u32,
    pub failed: u32,
    pub fallback_singles: u32,
    pub chunks: u32,
}

fn is_rate_limited_err(err: &str) -> bool {
    err.contains("rate-limited/backoff")
}

/// Returns true for kernel per-request validation/policy rejections where a
/// single bad entry in a batch may be isolated via single-entry fallback
/// without tripping global socket/family backoff.
fn is_batch_entry_err(err: &str) -> bool {
    matches!(
        parse_nl_err_code(err),
        Some(-22) | Some(-7) | Some(-13) | Some(-34)
    )
}

/// Submit reweight requests in chunks of `AIROHA_PPE_MAX_REWEIGHT_BATCH` (32).
/// If a chunk returns `Err` (non-backoff) or lacks `matched_present` (legacy
/// kernel), fall back to submitting each request in that chunk individually so
/// a single bad entry never drops healthy flows in the same batch.
#[allow(dead_code)]
pub fn reweight_batch_resilient(
    backend: &mut dyn PpeControlBackend,
    reqs: &[AirohaPpeReweightReq],
) -> Result<PpeBatchResilientResult, String> {
    let mut out = PpeBatchResilientResult::default();
    if reqs.is_empty() {
        return Ok(out);
    }
    for chunk in reqs.chunks(AIROHA_PPE_MAX_REWEIGHT_BATCH) {
        out.chunks = out.chunks.saturating_add(1);
        match backend.reweight_batch(chunk) {
            Ok(res) if res.matched_present => {
                out.applied = out.applied.saturating_add(res.applied);
                out.missed = out.missed.saturating_add(res.missed);
            }
            Err(ref e) if is_rate_limited_err(e) => {
                return Err(e.clone());
            }
            Ok(res) if chunk.len() == 1 => {
                out.applied = out.applied.saturating_add(res.applied);
                out.missed = out.missed.saturating_add(res.missed);
            }
            Err(_) if chunk.len() == 1 => {
                out.failed = out.failed.saturating_add(1);
            }
            Ok(_) | Err(_) => {
                for single in chunk {
                    out.fallback_singles = out.fallback_singles.saturating_add(1);
                    match backend.reweight_batch(std::slice::from_ref(single)) {
                        Ok(sr) => {
                            out.applied = out.applied.saturating_add(sr.applied);
                            out.missed = out.missed.saturating_add(sr.missed);
                        }
                        Err(ref e) if is_rate_limited_err(e) => {
                            return Err(e.clone());
                        }
                        Err(_) => {
                            out.failed = out.failed.saturating_add(1);
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

// --- PPE Control Backend Trait + Linux Implementation ---

#[allow(dead_code)]
pub trait PpeControlBackend {
    fn reweight_batch(&mut self, reqs: &[AirohaPpeReweightReq]) -> Result<PpeBatchResult, String>;
    fn migrate_host(&mut self, req: &AirohaPpeMigrateHostReq) -> Result<PpeBatchResult, String>;
    fn get_stats(&mut self) -> Result<AirohaPpeReweightStats, String>;
    fn get_health(&mut self) -> Result<AirohaPpeHealthStats, String> {
        Err("airoha_ppe get_health unsupported".to_string())
    }
}

/// Simple token bucket + error backoff protecting PPE Generic Netlink calls.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    tokens: u32,
    cap: u32,
    refill_per_sec: u32,
    last_ns: u64,
    backoff_until_ns: u64,
    err_streak: u32,
}

impl TokenBucket {
    pub fn new(cap: u32, refill_per_sec: u32) -> Self {
        Self {
            tokens: cap,
            cap,
            refill_per_sec,
            last_ns: 0,
            backoff_until_ns: 0,
            err_streak: 0,
        }
    }

    pub fn try_acquire(&mut self, now_ns: u64, cost: u32) -> bool {
        if now_ns < self.backoff_until_ns {
            return false;
        }
        if self.last_ns == 0 {
            self.last_ns = now_ns;
        } else if now_ns > self.last_ns {
            let elapsed_s = (now_ns - self.last_ns) / 1_000_000_000;
            if elapsed_s > 0 {
                let add = (elapsed_s as u32).saturating_mul(self.refill_per_sec);
                self.tokens = self.tokens.saturating_add(add).min(self.cap);
                self.last_ns = now_ns;
            }
        }
        if self.tokens >= cost {
            self.tokens -= cost;
            true
        } else {
            false
        }
    }

    pub fn record_ok(&mut self) {
        self.err_streak = 0;
        self.backoff_until_ns = 0;
    }

    pub fn record_err(&mut self, now_ns: u64) {
        self.err_streak = (self.err_streak + 1).min(5);
        let delay_s = 1u64 << self.err_streak; // 2s..32s bounded backoff
        self.backoff_until_ns = now_ns.saturating_add(delay_s * 1_000_000_000);
    }
}

pub struct PpeGenlBackend {
    sock: Option<xr_sys::NetlinkSocket>,
    family_id: Option<u16>,
    health_unsupported: bool,
    seq: u32,
    limiter: TokenBucket,
}

impl PpeGenlBackend {
    pub fn new() -> Self {
        Self {
            sock: None,
            family_id: None,
            health_unsupported: false,
            seq: 1,
            limiter: TokenBucket::new(64, 32),
        }
    }

    fn ensure_ready(&mut self) -> Result<u16, String> {
        if self.sock.is_none() {
            let s = xr_sys::NetlinkSocket::open_proto(xr_sys::NETLINK_GENERIC, false)
                .map_err(|e| format!("open NETLINK_GENERIC: {e}"))?;
            let _ = s.set_recv_timeout_ms(500);
            self.sock = Some(s);
        }
        if let Some(id) = self.family_id {
            return Ok(id);
        }
        self.seq = self.seq.wrapping_add(1);
        let req = encode_ctrl_getfamily(self.seq, AIROHA_PPE_GENL_NAME);
        let sock = self.sock.as_ref().unwrap();
        sock.send_msg(&req)
            .map_err(|e| format!("genl getfamily send: {e}"))?;
        let mut rsp = [0u8; 2048];
        let n = sock
            .recv_msg(&mut rsp)
            .map_err(|e| format!("genl getfamily recv: {e}"))?;
        let id = parse_ctrl_family_id(&rsp[..n])?;
        self.family_id = Some(id);
        self.health_unsupported = false;
        Ok(id)
    }

    fn roundtrip(&mut self, msg: &[u8]) -> Result<Vec<u8>, String> {
        let sock = self.sock.as_ref().ok_or("genl socket not open")?;
        let expected_seq = if msg.len() >= 12 {
            u32::from_ne_bytes(msg[8..12].try_into().unwrap())
        } else {
            0
        };
        sock.send_msg(msg).map_err(|e| format!("genl send: {e}"))?;
        let mut rsp = vec![0u8; 4096];
        // Drain any stale/unmatched messages until we receive the reply for `expected_seq`.
        for _ in 0..8 {
            let n = sock.recv_msg(&mut rsp).map_err(|e| format!("genl recv: {e}"))?;
            if n >= 16 {
                let rseq = u32::from_ne_bytes(rsp[8..12].try_into().unwrap());
                if expected_seq == 0 || rseq == expected_seq {
                    rsp.truncate(n);
                    return Ok(rsp);
                }
            }
        }
        Err(format!("genl reply seq mismatch (expected {expected_seq})"))
    }

    /// Record a GENL failure using a fresh monotonic timestamp and invalidate
    /// the cached `family_id` when the kernel signals `-ENOENT` (-2) or
    /// `-EOPNOTSUPP` (-95), so the next call re-resolves via CTRL_CMD_GETFAMILY.
    fn note_err(&mut self, err: &str, fallback_now: u64) {
        let code = parse_nl_err_code(err);
        if matches!(code, Some(-2) | Some(-95)) || err.contains("family") {
            self.family_id = None;
            self.health_unsupported = false;
        }
        let err_now = xr_sys::monotonic_ns().unwrap_or(fallback_now);
        self.limiter.record_err(err_now);
    }

    /// Record an error from `reweight_batch`: per-entry validation/policy
    /// rejections (`-EINVAL`/`-E2BIG`/`-EACCES`/`-ERANGE`) do NOT trigger
    /// global backoff so `reweight_batch_resilient`'s single-entry fallback is
    /// not starved by its own preceding batch rejection.
    fn note_reweight_err(&mut self, err: &str, fallback_now: u64) {
        if !is_batch_entry_err(err) {
            self.note_err(err, fallback_now);
        }
    }

    /// Record an error from optional `get_health()`: `-EOPNOTSUPP` (-95) and
    /// `-EINVAL` (-22) mark `health_unsupported` locally without clearing
    /// `family_id` or poisoning the global QoS write-path backoff.
    fn note_health_err(&mut self, err: &str, fallback_now: u64) {
        if matches!(parse_nl_err_code(err), Some(-95) | Some(-22)) {
            self.health_unsupported = true;
            return;
        }
        self.note_err(err, fallback_now);
    }
}

/// Extract the trailing signed kernel error code from netlink/genl error
/// strings such as `"airoha_ppe genl error -2"` or
/// `"airoha_ppe get_stats error -95"`.
fn parse_nl_err_code(err: &str) -> Option<i32> {
    for marker in ["error ", "errno "] {
        if let Some((_, tail)) = err.rsplit_once(marker) {
            let token = tail
                .split(|c: char| !(c == '-' || c.is_ascii_digit()))
                .next()
                .unwrap_or("");
            if let Ok(code) = token.parse::<i32>() {
                return Some(code);
            }
        }
    }
    None
}

impl PpeControlBackend for PpeGenlBackend {
    fn reweight_batch(&mut self, reqs: &[AirohaPpeReweightReq]) -> Result<PpeBatchResult, String> {
        let now = xr_sys::monotonic_ns().unwrap_or(0);
        if !self.limiter.try_acquire(now, 1) {
            return Err("ppe genl rate-limited/backoff".to_string());
        }
        let fam = match self.ensure_ready() {
            Ok(f) => f,
            Err(e) => {
                self.note_err(&e, now);
                return Err(e);
            }
        };
        // The kernel reply carries a single 32-bit per-request match bitmap,
        // so one call covers exactly one Genl batch of 1..=32 requests.  Larger
        // inputs are rejected instead of silently aliasing the bitmap bits of
        // subsequent chunks; callers that need more submit multiple batches.
        if reqs.is_empty() || reqs.len() > AIROHA_PPE_MAX_REWEIGHT_BATCH {
            return Err(format!(
                "reweight batch size {} out of 1..={AIROHA_PPE_MAX_REWEIGHT_BATCH}",
                reqs.len()
            ));
        }
        self.seq = self.seq.wrapping_add(1);
        let msg = encode_ppe_reweight_batch(fam, self.seq, reqs)?;
        match self.roundtrip(&msg).and_then(|r| parse_ppe_applied_missed(&r)) {
            Ok(res) => {
                self.limiter.record_ok();
                Ok(res)
            }
            Err(e) => {
                self.note_reweight_err(&e, now);
                Err(e)
            }
        }
    }

    fn migrate_host(&mut self, req: &AirohaPpeMigrateHostReq) -> Result<PpeBatchResult, String> {
        let now = xr_sys::monotonic_ns().unwrap_or(0);
        if !self.limiter.try_acquire(now, 1) {
            return Err("ppe genl rate-limited/backoff".to_string());
        }
        let fam = match self.ensure_ready() {
            Ok(f) => f,
            Err(e) => {
                self.note_err(&e, now);
                return Err(e);
            }
        };
        self.seq = self.seq.wrapping_add(1);
        let msg = encode_ppe_migrate_host(fam, self.seq, req)?;
        match self.roundtrip(&msg).and_then(|r| parse_ppe_applied_missed(&r)) {
            Ok(res) => {
                self.limiter.record_ok();
                Ok(res)
            }
            Err(e) => {
                self.note_err(&e, now);
                Err(e)
            }
        }
    }

    fn get_stats(&mut self) -> Result<AirohaPpeReweightStats, String> {
        let now = xr_sys::monotonic_ns().unwrap_or(0);
        if !self.limiter.try_acquire(now, 1) {
            return Err("ppe genl rate-limited/backoff".to_string());
        }
        let fam = match self.ensure_ready() {
            Ok(f) => f,
            Err(e) => {
                self.note_err(&e, now);
                return Err(e);
            }
        };
        self.seq = self.seq.wrapping_add(1);
        let msg = encode_ppe_get_stats(fam, self.seq);
        match self.roundtrip(&msg).and_then(|r| parse_ppe_stats_reply(&r)) {
            Ok(stats) => {
                self.limiter.record_ok();
                Ok(stats)
            }
            Err(e) => {
                self.note_err(&e, now);
                Err(e)
            }
        }
    }

    fn get_health(&mut self) -> Result<AirohaPpeHealthStats, String> {
        if self.health_unsupported {
            return Err("airoha_ppe get_health unsupported".to_string());
        }
        let now = xr_sys::monotonic_ns().unwrap_or(0);
        if !self.limiter.try_acquire(now, 1) {
            return Err("ppe genl rate-limited/backoff".to_string());
        }
        let fam = match self.ensure_ready() {
            Ok(f) => f,
            Err(e) => {
                self.note_err(&e, now);
                return Err(e);
            }
        };
        self.seq = self.seq.wrapping_add(1);
        let msg = encode_ppe_get_health(fam, self.seq);
        match self.roundtrip(&msg).and_then(|r| parse_ppe_health_reply(&r)) {
            Ok(health) => {
                self.limiter.record_ok();
                Ok(health)
            }
            Err(e) => {
                self.note_health_err(&e, now);
                Err(e)
            }
        }
    }
}

/// Deterministic mock PPE backend for host tests and dry-run self-test.
#[derive(Debug, Default)]
pub struct MockPpeBackend {
    #[allow(dead_code)]
    pub reweights: Vec<AirohaPpeReweightReq>,
    pub migrations: Vec<AirohaPpeMigrateHostReq>,
    pub stats: AirohaPpeReweightStats,
    pub health: AirohaPpeHealthStats,
}

impl PpeControlBackend for MockPpeBackend {
    fn reweight_batch(&mut self, reqs: &[AirohaPpeReweightReq]) -> Result<PpeBatchResult, String> {
        for r in reqs {
            self.reweights.push(*r);
        }
        self.stats.reweight_ok += reqs.len() as u64;
        Ok(PpeBatchResult {
            applied: reqs.len() as u32,
            missed: 0,
            matched_mask: if reqs.len() >= 32 { u32::MAX } else { (1u32 << reqs.len()) - 1 },
            matched_present: true,
        })
    }

    fn migrate_host(&mut self, req: &AirohaPpeMigrateHostReq) -> Result<PpeBatchResult, String> {
        self.migrations.push(*req);
        self.stats.migrate_host_ok += 1;
        Ok(PpeBatchResult {
            applied: 1,
            missed: 0,
            matched_mask: 0,
            matched_present: true,
        })
    }

    fn get_stats(&mut self) -> Result<AirohaPpeReweightStats, String> {
        Ok(self.stats)
    }

    fn get_health(&mut self) -> Result<AirohaPpeHealthStats, String> {
        Ok(self.health)
    }
}

// --- Pure-Rust NETLINK_ROUTE QDMA HTB Shaper Backend (ZERO runtime fork("tc")) ---

/// Encode `struct tc_ratespec` (12 B) used inside `struct tc_htb_opt` (44 B).
fn encode_tc_ratespec(rate_bytes_per_sec: u64) -> [u8; 12] {
    let mut b = [0u8; 12];
    // cell_log=3 (8B), linklayer=1 (Ethernet), overhead=0, cell_align=0, mpu=0
    b[0] = 3;
    b[1] = 1;
    let rate32 = rate_bytes_per_sec.min(u32::MAX as u64) as u32;
    b[8..12].copy_from_slice(&rate32.to_ne_bytes());
    b
}

/// Encode Linux `RTM_NEWTCLASS` message updating an existing pre-created HTB leaf class
/// (`handle = (HTB_MAJOR << 16) | chan`, `parent = (HTB_MAJOR << 16)`), passing
/// 64-bit CIR (`TCA_HTB_RATE64`), 64-bit PIR (`TCA_HTB_CEIL64`), and 64 KiB `quantum`.
pub fn encode_rtm_newtclass_htb(
    seq: u32,
    ifindex: i32,
    chan: u8,
    cir_mbit: u32,
    pir_mbit: u32,
    quantum: u32,
    prio: u32,
) -> Result<Vec<u8>, String> {
    if ifindex <= 0 {
        return Err(format!("invalid ifindex {ifindex}"));
    }
    if chan == 0 || chan > 31 {
        return Err(format!("invalid HTB channel {chan} (must be 1..=31)"));
    }
    let cir_bps = (cir_mbit.max(1) as u64) * 125_000;
    let pir_bps = (pir_mbit.max(cir_mbit).max(1) as u64) * 125_000;
    // Compute psched-tick burst time (`buffer`/`cbuffer`) so burst >= max(64 KiB, 10 ms at rate),
    // avoiding sub-MTU token starvation at lower WAN shaping rates.
    // Kernel `sch_htb.c` decodes `PSCHED_TICKS2NS(x) = x << 6` (1 psched tick = 64 ns).
    let burst_ticks = |bps: u64| -> u32 {
        let burst_bytes = (bps / 100).max(quantum as u64).max(65_536);
        let burst_ns = (burst_bytes as u128).saturating_mul(1_000_000_000) / (bps.max(1) as u128);
        let ticks = (burst_ns >> 6).max(156_250); // >= 10 ms in 64 ns psched ticks
        ticks.min(u32::MAX as u128) as u32
    };
    let buf_ticks = burst_ticks(cir_bps);
    let cbuf_ticks = burst_ticks(pir_bps);

    // struct tc_htb_opt (44 B): rate(12), ceil(12), buffer(4), cbuffer(4), quantum(4), level(4), prio(4)
    let mut htb_opt = [0u8; 44];
    htb_opt[0..12].copy_from_slice(&encode_tc_ratespec(cir_bps));
    htb_opt[12..24].copy_from_slice(&encode_tc_ratespec(pir_bps));
    htb_opt[24..28].copy_from_slice(&buf_ticks.to_ne_bytes()); // buffer (psched ticks)
    htb_opt[28..32].copy_from_slice(&cbuf_ticks.to_ne_bytes()); // cbuffer (psched ticks)
    htb_opt[32..36].copy_from_slice(&quantum.to_ne_bytes()); // quantum (bytes)
    htb_opt[36..40].copy_from_slice(&0u32.to_ne_bytes()); // level
    htb_opt[40..44].copy_from_slice(&prio.to_ne_bytes()); // prio

    let mut opts = Vec::with_capacity(84);
    push_nla(&mut opts, TCA_HTB_PARMS, &htb_opt);
    push_nla(&mut opts, TCA_HTB_RATE64, &cir_bps.to_ne_bytes());
    push_nla(&mut opts, TCA_HTB_CEIL64, &pir_bps.to_ne_bytes());

    let mut attrs = Vec::with_capacity(16 + opts.len());
    push_nla(&mut attrs, TCA_KIND, b"htb\0");
    push_nla(&mut attrs, TCA_OPTIONS | NLA_F_NESTED, &opts);

    // nlmsghdr (16 B) + tcmsg (20 B) + attrs
    let total_len = (16 + 20 + attrs.len()) as u32;
    let mut msg = Vec::with_capacity(total_len as usize);
    msg.extend_from_slice(&total_len.to_ne_bytes());
    msg.extend_from_slice(&RTM_NEWTCLASS.to_ne_bytes());
    // Notice: NO NLM_F_CREATE/NLM_F_EXCL — strictly modifies existing pre-created class!
    msg.extend_from_slice(&(NLM_F_REQUEST | NLM_F_ACK).to_ne_bytes());
    msg.extend_from_slice(&seq.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes()); // pid

    // struct tcmsg (20 B): family(u8), pad1(u8), pad2(u16), ifindex(i32), handle(u32), parent(u32), info(u32)
    let handle = ((HTB_MAJOR as u32) << 16) | (chan as u32);
    let parent = (HTB_MAJOR as u32) << 16;
    msg.extend_from_slice(&[0u8; 4]);
    msg.extend_from_slice(&ifindex.to_ne_bytes());
    msg.extend_from_slice(&handle.to_ne_bytes());
    msg.extend_from_slice(&parent.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes());
    msg.extend_from_slice(&attrs);
    Ok(msg)
}

pub trait QdmaShaperBackend {
    fn init_htb_tree(&mut self, wan_up_mbit: u32) -> Result<(), String>;
    fn update_channel_rate(&mut self, chan: u8, cir_mbit: u32, pir_mbit: u32) -> Result<(), String>;
    fn teardown(&mut self) -> Result<(), String>;
}

pub struct QdmaNetlinkBackend {
    wan_dev: String,
    ifindex: Option<i32>,
    sock: Option<xr_sys::NetlinkSocket>,
    seq: u32,
    initialized: bool,
}

impl QdmaNetlinkBackend {
    pub fn new(wan_dev: &str) -> Result<Self, String> {
        if !valid_ifname(wan_dev) {
            return Err(format!("invalid wan_dev '{wan_dev}'"));
        }
        Ok(Self {
            wan_dev: wan_dev.to_string(),
            ifindex: None,
            sock: None,
            seq: 1,
            initialized: false,
        })
    }

    fn resolve_ifindex(&mut self) -> Result<i32, String> {
        if let Some(idx) = self.ifindex {
            return Ok(idx);
        }
        let p = format!("/sys/class/net/{}/ifindex", self.wan_dev);
        let s = fs::read_to_string(&p).map_err(|e| format!("read {p}: {e}"))?;
        let idx: i32 = s.trim().parse().map_err(|_| format!("invalid ifindex in {p}"))?;
        self.ifindex = Some(idx);
        Ok(idx)
    }

    fn run_tc(&self, args: &[&str]) -> Result<(), String> {
        let status = Command::new("tc")
            .args(args)
            .status()
            .map_err(|e| format!("spawn tc {}: {e}", args.join(" ")))?;
        if !status.success() {
            return Err(format!("tc {} failed ({:?})", args.join(" "), status.code()));
        }
        Ok(())
    }
}

impl QdmaShaperBackend for QdmaNetlinkBackend {
    fn init_htb_tree(&mut self, wan_up_mbit: u32) -> Result<(), String> {
        let rate = format!("{}mbit", wan_up_mbit.max(10));
        let q = HTB_10G_QUANTUM_BYTES.to_string();
        // One-time pre-creation (direct `Command::new("tc")`, NEVER `sh -c`):
        // Must pass `offload` (avoids 986 rejection) and `default 2` (aligned to WAN ch 2).
        if self.run_tc(&[
            "qdisc", "replace", "dev", &self.wan_dev, "root", "handle", "1:", "htb", "default",
            "2", "offload",
        ]).is_err() {
            let _ = self.run_tc(&["qdisc", "del", "dev", &self.wan_dev, "root"]);
            self.run_tc(&[
                "qdisc", "replace", "dev", &self.wan_dev, "root", "handle", "1:", "htb", "default",
                "2", "offload",
            ])?;
        }
        // Mark initialized immediately so any partial class setup error triggers teardown via Drop.
        self.initialized = true;
        if let Err(e) = self.run_tc(&[
            "class", "replace", "dev", &self.wan_dev, "parent", "1:", "classid", "1:2", "htb",
            "rate", &rate, "ceil", &rate, "quantum", &q,
        ]) {
            let _ = self.teardown();
            return Err(e);
        }
        for ch in HTB_ISOLATION_FIRST_CHAN..=HTB_ISOLATION_LAST_CHAN {
            // Linux `tc` parses classid minor numbers in hexadecimal (`1:a`..`1:18` = ch 10..=24),
            // matching binary `handle = (HTB_MAJOR << 16) | ch` in `encode_rtm_newtclass_htb()`.
            let cid = format!("1:{ch:x}");
            if let Err(e) = self.run_tc(&[
                "class", "replace", "dev", &self.wan_dev, "parent", "1:", "classid", &cid, "htb",
                "rate", &rate, "ceil", &rate, "quantum", &q,
            ]) {
                let _ = self.teardown();
                return Err(e);
            }
        }
        Ok(())
    }

    fn update_channel_rate(&mut self, chan: u8, cir_mbit: u32, pir_mbit: u32) -> Result<(), String> {
        let ifindex = self.resolve_ifindex()?;
        if self.sock.is_none() {
            let s = xr_sys::NetlinkSocket::open_proto(xr_sys::NETLINK_ROUTE, false)
                .map_err(|e| format!("open NETLINK_ROUTE: {e}"))?;
            let _ = s.set_recv_timeout_ms(500);
            self.sock = Some(s);
        }
        self.seq = self.seq.wrapping_add(1);
        let expected_seq = self.seq;
        let msg = encode_rtm_newtclass_htb(
            expected_seq,
            ifindex,
            chan,
            cir_mbit,
            pir_mbit,
            HTB_10G_QUANTUM_BYTES,
            0,
        )?;
        let sock = self.sock.as_ref().unwrap();
        sock.send_msg(&msg).map_err(|e| format!("rtnetlink send: {e}"))?;
        let mut rsp = [0u8; 1024];
        for _ in 0..8 {
            let n = sock.recv_msg(&mut rsp).map_err(|e| format!("rtnetlink recv: {e}"))?;
            if n < 16 {
                return Err(format!("truncated rtnetlink reply: {n} < 16"));
            }
            let rseq = u32::from_ne_bytes(rsp[8..12].try_into().unwrap());
            if rseq != expected_seq {
                continue;
            }
            if let Some(code) = parse_nl_error(&rsp[..n])? {
                if code != 0 {
                    return Err(format!("RTM_NEWTCLASS ch={chan} failed: errno {code}"));
                }
                return Ok(());
            }
            let nl_type = u16::from_ne_bytes([rsp[4], rsp[5]]);
            if nl_type == NLMSG_DONE {
                return Ok(());
            }
            return Err(format!("unexpected rtnetlink reply type {nl_type}"));
        }
        Err(format!("rtnetlink reply seq mismatch (expected {expected_seq})"))
    }

    fn teardown(&mut self) -> Result<(), String> {
        if !self.initialized {
            return Ok(());
        }
        self.initialized = false;
        // Restore default mq root (handle 8001: matches xr-net-tuning) + fq_codel leaf qdiscs.
        let _ = self.run_tc(&["qdisc", "del", "dev", &self.wan_dev, "root"]);
        self.run_tc(&["qdisc", "replace", "dev", &self.wan_dev, "root", "handle", "8001:", "mq"])?;
        for q in 1u32..=32 {
            let parent = format!("8001:{q:x}");
            let _ = self.run_tc(&[
                "qdisc", "replace", "dev", &self.wan_dev, "parent", &parent, "fq_codel",
            ]);
        }
        Ok(())
    }
}

impl Drop for QdmaNetlinkBackend {
    fn drop(&mut self) {
        let _ = self.teardown();
    }
}

/// Deterministic mock QDMA shaper backend for host tests and dry-run mode.
#[derive(Debug, Default)]
pub struct MockQdmaBackend {
    pub initialized_mbit: Option<u32>,
    pub updates: Vec<(u8, u32, u32)>,
    pub torn_down: bool,
}

impl QdmaShaperBackend for MockQdmaBackend {
    fn init_htb_tree(&mut self, wan_up_mbit: u32) -> Result<(), String> {
        self.initialized_mbit = Some(wan_up_mbit);
        Ok(())
    }

    fn update_channel_rate(&mut self, chan: u8, cir_mbit: u32, pir_mbit: u32) -> Result<(), String> {
        // Exercise the real NETLINK_ROUTE encoder even in mock mode to verify zero encoding bugs.
        let _ = encode_rtm_newtclass_htb(1, 2, chan, cir_mbit, pir_mbit, HTB_10G_QUANTUM_BYTES, 0)?;
        self.updates.push((chan, cir_mbit, pir_mbit));
        Ok(())
    }

    fn teardown(&mut self) -> Result<(), String> {
        self.torn_down = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bpf_maps::AF_INET;

    #[test]
    fn contract_b_struct_sizes_and_wire_roundtrips() {
        assert_eq!(size_of::<AirohaPpeReweightReq>(), 64);
        assert_eq!(size_of::<AirohaPpeMigrateHostReq>(), 32);
        assert_eq!(size_of::<AirohaPpeReweightStats>(), 48);

        let host = XrHostKey::from_ipv4_octets([192, 168, 1, 77]);
        let rw = AirohaPpeReweightReq {
            family: AF_INET,
            proto: 6,
            qid: 3,
            chan: 12,
            dscp: 26,
            pad0: 0,
            flags: AIROHA_PPE_RW_F_BIDIR | AIROHA_PPE_RW_F_SET_CHAN | AIROHA_PPE_RW_F_INCLUDE_PENDING,
            sport: u16::from_ne_bytes(12345u16.to_be_bytes()),
            dport: u16::from_ne_bytes(443u16.to_be_bytes()),
            reserved0: 0,
            saddr: host.ip,
            daddr: XrHostKey::from_ipv4_octets([93, 184, 216, 34]).ip,
            reserved1: [0; 4],
        };
        assert_eq!(AirohaPpeReweightReq::from_bytes(&rw.to_bytes()).unwrap(), rw);

        let mh = AirohaPpeMigrateHostReq::for_host(&host, 12, PPE_EGRESS_WAN_QDMA1, 64);
        assert_eq!(AirohaPpeMigrateHostReq::from_bytes(&mh.to_bytes()).unwrap(), mh);

        let st = AirohaPpeReweightStats {
            reweight_ok: 11,
            reweight_pending_ok: 2,
            reweight_miss: 3,
            reweight_err: 0,
            migrate_host_ok: 7,
            migrate_host_skipped: 1,
        };
        assert_eq!(AirohaPpeReweightStats::from_bytes(&st.to_bytes()).unwrap(), st);
    }

    #[test]
    fn genl_encode_and_reply_decode() {
        let gf = encode_ctrl_getfamily(1, AIROHA_PPE_GENL_NAME);
        assert_eq!(u16::from_ne_bytes([gf[4], gf[5]]), GENL_ID_CTRL);
        assert_eq!(gf[16], CTRL_CMD_GETFAMILY);

        // Synthesize kernel CTRL_CMD_NEWFAMILY reply carrying family_id = 33.
        let mut attrs = Vec::new();
        push_nla(&mut attrs, CTRL_ATTR_FAMILY_ID, &33u16.to_ne_bytes());
        let reply = build_genl_msg(GENL_ID_CTRL, 0, 1, 1, 2, &attrs);
        assert_eq!(parse_ctrl_family_id(&reply).unwrap(), 33);

        // Reweight batch encode & validation (>32 rejected).
        let req = AirohaPpeReweightReq { family: AF_INET, proto: 17, qid: 2, ..Default::default() };
        let msg = encode_ppe_reweight_batch(33, 2, &[req]).unwrap();
        assert_eq!(u16::from_ne_bytes([msg[4], msg[5]]), 33);
        assert_eq!(msg[16], AIROHA_PPE_CMD_REWEIGHT_BATCH);
        assert!(encode_ppe_reweight_batch(33, 2, &[req; 33]).is_err());

        // Applied/missed reply decoding: absence of MATCHED marks a legacy reply.
        let mut rattrs = Vec::new();
        push_nla(&mut rattrs, AIROHA_PPE_ATTR_APPLIED, &5u32.to_ne_bytes());
        push_nla(&mut rattrs, AIROHA_PPE_ATTR_MISSED, &1u32.to_ne_bytes());
        let rmsg = build_genl_msg(33, 0, 2, AIROHA_PPE_CMD_REWEIGHT_BATCH, 1, &rattrs);
        let parsed = parse_ppe_applied_missed(&rmsg).unwrap();
        assert_eq!(
            parsed,
            PpeBatchResult { applied: 5, missed: 1, matched_mask: 0, matched_present: false }
        );

        // Current kernel always sends MATCHED, including for an all-miss batch.
        let mut mattrs = Vec::new();
        push_nla(&mut mattrs, AIROHA_PPE_ATTR_APPLIED, &0u32.to_ne_bytes());
        push_nla(&mut mattrs, AIROHA_PPE_ATTR_MISSED, &2u32.to_ne_bytes());
        push_nla(&mut mattrs, AIROHA_PPE_ATTR_MATCHED, &0x2u32.to_ne_bytes());
        let mmsg = build_genl_msg(33, 0, 3, AIROHA_PPE_CMD_REWEIGHT_BATCH, 1, &mattrs);
        let mparsed = parse_ppe_applied_missed(&mmsg).unwrap();
        assert_eq!(
            mparsed,
            PpeBatchResult { applied: 0, missed: 2, matched_mask: 2, matched_present: true }
        );

        // Bare NLMSG_ERROR acks (code 0) and error replies must fail, never
        // masquerade as an empty success.
        let mut ack = Vec::new();
        ack.extend_from_slice(&20u32.to_ne_bytes());
        ack.extend_from_slice(&NLMSG_ERROR.to_ne_bytes());
        ack.extend_from_slice(&0u16.to_ne_bytes());
        ack.extend_from_slice(&4u32.to_ne_bytes());
        ack.extend_from_slice(&0u32.to_ne_bytes());
        ack.extend_from_slice(&0i32.to_ne_bytes());
        assert!(parse_ppe_applied_missed(&ack).is_err());
        let mut nack = ack.clone();
        nack[16..20].copy_from_slice(&(-22i32).to_ne_bytes());
        assert!(parse_ppe_applied_missed(&nack).unwrap_err().contains("-22"));

        // Stats reply decoding.
        let stats = AirohaPpeReweightStats { reweight_ok: 42, migrate_host_ok: 9, ..Default::default() };
        let mut sattrs = Vec::new();
        push_nla(&mut sattrs, AIROHA_PPE_ATTR_STATS, &stats.to_bytes());
        let smsg = build_genl_msg(33, 0, 3, AIROHA_PPE_CMD_GET_STATS, 1, &sattrs);
        assert_eq!(parse_ppe_stats_reply(&smsg).unwrap(), stats);
    }

    #[test]
    fn rtnetlink_htb_tclass_encoding_has_cir_pir_64bit_and_64k_quantum() {
        let msg = encode_rtm_newtclass_htb(7, 3, 12, 200, 1000, HTB_10G_QUANTUM_BYTES, 0).unwrap();
        let nl_len = u32::from_ne_bytes(msg[0..4].try_into().unwrap()) as usize;
        assert_eq!(nl_len, msg.len());
        assert_eq!(u16::from_ne_bytes([msg[4], msg[5]]), RTM_NEWTCLASS);
        // Must NOT set NLM_F_CREATE (0x400): modifies pre-created class in place.
        let flags = u16::from_ne_bytes([msg[6], msg[7]]);
        assert_eq!(flags, NLM_F_REQUEST | NLM_F_ACK);
        // tcmsg handle = 1:c -> 0x0001_000c (ch 12), parent = 1:0 -> 0x0001_0000.
        assert_eq!(format!("1:{HTB_ISOLATION_FIRST_CHAN:x}"), "1:a");
        assert_eq!(format!("1:{HTB_ISOLATION_LAST_CHAN:x}"), "1:18");
        assert_eq!(i32::from_ne_bytes(msg[20..24].try_into().unwrap()), 3);
        assert_eq!(u32::from_ne_bytes(msg[24..28].try_into().unwrap()), 0x0001_000C);
        assert_eq!(u32::from_ne_bytes(msg[28..32].try_into().unwrap()), 0x0001_0000);

        let top = iter_nlas(&msg[36..]);
        assert!(top.iter().any(|(t, p)| *t == TCA_KIND && *p == b"htb\0"));
        let (_, opts) = top.iter().find(|(t, _)| *t == TCA_OPTIONS).unwrap();
        let sub = iter_nlas(opts);
        let (_, r64) = sub.iter().find(|(t, _)| *t == TCA_HTB_RATE64).unwrap();
        let (_, c64) = sub.iter().find(|(t, _)| *t == TCA_HTB_CEIL64).unwrap();
        assert_eq!(u64::from_ne_bytes((*r64).try_into().unwrap()), 200 * 125_000);
        assert_eq!(u64::from_ne_bytes((*c64).try_into().unwrap()), 1000 * 125_000);
    }

    #[test]
    fn token_bucket_limits_and_backs_off() {
        let mut tb = TokenBucket::new(2, 1);
        assert!(tb.try_acquire(1_000_000_000, 1));
        assert!(tb.try_acquire(1_000_000_000, 1));
        assert!(!tb.try_acquire(1_000_000_000, 1));
        assert!(tb.try_acquire(2_000_000_000, 1)); // refilled after 1s
        tb.record_err(2_000_000_000);
        assert!(!tb.try_acquire(3_000_000_000, 1)); // in 2s backoff
        assert!(tb.try_acquire(5_000_000_000, 1)); // backoff expired
    }

    fn build_nlmsg_error_pkt(code: i32) -> [u8; 20] {
        let mut pkt = [0u8; 20];
        pkt[0..4].copy_from_slice(&20u32.to_ne_bytes());
        pkt[4..6].copy_from_slice(&NLMSG_ERROR.to_ne_bytes());
        pkt[8..12].copy_from_slice(&1u32.to_ne_bytes());
        pkt[16..20].copy_from_slice(&code.to_ne_bytes());
        pkt
    }

    #[test]
    fn ppe_genl_get_stats_respects_limiter_and_invalidates_family_on_enoent() {
        let mut backend = PpeGenlBackend::new();

        // Non-ENOENT/EOPNOTSUPP error (-EINVAL = -22) must NOT invalidate family_id.
        backend.family_id = Some(33);
        let einval_err = parse_ppe_applied_missed(&build_nlmsg_error_pkt(-22)).unwrap_err();
        backend.note_err(&einval_err, 1_000_000_000);
        assert_eq!(backend.family_id, Some(33));

        // Real NLMSG_ERROR(-2 / -ENOENT) via parse_ppe_applied_missed clears family_id.
        let enoent_err = parse_ppe_applied_missed(&build_nlmsg_error_pkt(-2)).unwrap_err();
        backend.note_err(&enoent_err, 1_000_000_000);
        assert_eq!(backend.family_id, None);

        // Real NLMSG_ERROR(-95 / -EOPNOTSUPP) via parse_ppe_stats_reply clears family_id.
        backend.family_id = Some(44);
        let eopnotsupp_err = parse_ppe_stats_reply(&build_nlmsg_error_pkt(-95)).unwrap_err();
        backend.note_err(&eopnotsupp_err, 1_000_000_000);
        assert_eq!(backend.family_id, None);

        // Immediately calling get_stats() while backed off must be rate-limited without touching socket.
        let err = backend.get_stats().unwrap_err();
        assert!(err.contains("rate-limited/backoff"), "unexpected err: {err}");
    }

    #[test]
    fn health_stats_64b_abi_offsets_roundtrip_and_validation() {
        assert_eq!(size_of::<AirohaPpeHealthStats>(), 64);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, sram_entries), 0);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, total_entries), 4);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, bnd_total), 8);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, bnd_ipv4), 12);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, bnd_ipv6), 16);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, bnd_l2), 20);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, sw_flows_total), 24);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, sw_l2_flows), 28);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, unb_pending), 32);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, sram_util_permille), 36);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, bind_rate), 40);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, age_tcp_sec), 42);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, age_udp_sec), 44);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, waterline_state), 46);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, flags), 47);
        assert_eq!(std::mem::offset_of!(AirohaPpeHealthStats, reserved), 48);

        let h = AirohaPpeHealthStats {
            sram_entries: 16_384,
            total_entries: 32_768,
            bnd_total: 13_108,
            bnd_ipv4: 8_000,
            bnd_ipv6: 4_000,
            bnd_l2: 1_108,
            sw_flows_total: 14_000,
            sw_l2_flows: 1_200,
            unb_pending: 800,
            sram_util_permille: 800,
            bind_rate: 5,
            age_tcp_sec: 60,
            age_udp_sec: 60,
            waterline_state: AIROHA_PPE_WATERLINE_WARN,
            flags: AIROHA_PPE_HEALTH_F_DUAL_PPE,
            reserved: [0; 4],
        };
        let bytes = h.to_bytes();
        assert_eq!(AirohaPpeHealthStats::from_bytes(&bytes).unwrap(), h);
        assert!(h.is_dual_ppe_16k());

        let mut single = h;
        single.sram_entries = 8_192;
        assert!(!single.is_dual_ppe_16k());

        // Short slice and oversized (65B) slice rejected.
        assert!(AirohaPpeHealthStats::from_bytes(&bytes[..63]).is_err());
        let mut over = bytes.to_vec();
        over.push(0);
        assert!(AirohaPpeHealthStats::from_bytes(&over).is_err());

        // sram_util_permille > 1000 rejected.
        let mut bad_util = bytes;
        bad_util[36..40].copy_from_slice(&1001u32.to_ne_bytes());
        assert!(AirohaPpeHealthStats::from_bytes(&bad_util).is_err());

        // Unknown waterline_state > 2 rejected.
        let mut bad = bytes;
        bad[46] = 3;
        assert!(AirohaPpeHealthStats::from_bytes(&bad).is_err());

        // Encode & decode GET_HEALTH Genl frame.
        let req = encode_ppe_get_health(33, 9);
        assert_eq!(u16::from_ne_bytes([req[4], req[5]]), 33);
        assert_eq!(req[16], AIROHA_PPE_CMD_GET_HEALTH);

        let mut attrs = Vec::new();
        push_nla(&mut attrs, AIROHA_PPE_ATTR_HEALTH, &bytes);
        let reply = build_genl_msg(33, 0, 9, AIROHA_PPE_CMD_GET_HEALTH, 1, &attrs);
        assert_eq!(parse_ppe_health_reply(&reply).unwrap(), h);

        // Truncated (63B) / oversized (65B) ATTR_HEALTH returns length error, not "missing".
        let mut short_attrs = Vec::new();
        push_nla(&mut short_attrs, AIROHA_PPE_ATTR_HEALTH, &bytes[..63]);
        let short_reply = build_genl_msg(33, 0, 9, AIROHA_PPE_CMD_GET_HEALTH, 1, &short_attrs);
        assert!(parse_ppe_health_reply(&short_reply).unwrap_err().contains("len: 63 != 64"));

        let mut over_attrs = Vec::new();
        push_nla(&mut over_attrs, AIROHA_PPE_ATTR_HEALTH, &over);
        let over_reply = build_genl_msg(33, 0, 9, AIROHA_PPE_CMD_GET_HEALTH, 1, &over_attrs);
        assert!(parse_ppe_health_reply(&over_reply).unwrap_err().contains("len: 65 != 64"));

        // Malformed nlmsg_len < 20 must error cleanly instead of panicking in all 4 parsers.
        let mut bad_nllen = reply.clone();
        bad_nllen[0..4].copy_from_slice(&12u32.to_ne_bytes());
        assert!(parse_ctrl_family_id(&bad_nllen).is_err());
        assert!(parse_ppe_applied_missed(&bad_nllen).is_err());
        assert!(parse_ppe_stats_reply(&bad_nllen).is_err());
        assert!(parse_ppe_health_reply(&bad_nllen).is_err());

        let missing = build_genl_msg(33, 0, 9, AIROHA_PPE_CMD_GET_HEALTH, 1, &[]);
        assert!(parse_ppe_health_reply(&missing).is_err());
        assert!(parse_ppe_health_reply(&build_nlmsg_error_pkt(-19)).unwrap_err().contains("-19"));
    }

    #[test]
    fn health_waterline_boundaries_and_overflow_safety() {
        assert_eq!(AirohaPpeHealthStats::compute_waterline(0, 0), (0, AIROHA_PPE_WATERLINE_OK));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(100, 0), (0, AIROHA_PPE_WATERLINE_OK));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(0, 1000), (0, AIROHA_PPE_WATERLINE_OK));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(799, 1000), (799, AIROHA_PPE_WATERLINE_OK));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(800, 1000), (800, AIROHA_PPE_WATERLINE_WARN));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(899, 1000), (899, AIROHA_PPE_WATERLINE_WARN));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(900, 1000), (900, AIROHA_PPE_WATERLINE_CRIT));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(1000, 1000), (1000, AIROHA_PPE_WATERLINE_CRIT));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(5000, 1000), (1000, AIROHA_PPE_WATERLINE_CRIT));
        assert_eq!(AirohaPpeHealthStats::compute_waterline(u32::MAX, 16_384), (1000, AIROHA_PPE_WATERLINE_CRIT));
    }

    #[test]
    fn ppe_control_backend_default_get_health_and_genl_backoff() {
        struct LegacyBackend;
        impl PpeControlBackend for LegacyBackend {
            fn reweight_batch(&mut self, _reqs: &[AirohaPpeReweightReq]) -> Result<PpeBatchResult, String> {
                Ok(PpeBatchResult::default())
            }
            fn migrate_host(&mut self, _req: &AirohaPpeMigrateHostReq) -> Result<PpeBatchResult, String> {
                Ok(PpeBatchResult::default())
            }
            fn get_stats(&mut self) -> Result<AirohaPpeReweightStats, String> {
                Ok(AirohaPpeReweightStats::default())
            }
        }
        let mut legacy = LegacyBackend;
        assert!(legacy.get_health().unwrap_err().contains("unsupported"));

        // M3: Old kernel returning -EOPNOTSUPP or -EINVAL to optional get_health()
        // marks health_unsupported locally WITHOUT clearing family_id or triggering
        // global QoS write-path backoff.
        let mut backend = PpeGenlBackend::new();
        backend.family_id = Some(55);
        let eopnotsupp = parse_ppe_health_reply(&build_nlmsg_error_pkt(-95)).unwrap_err();
        backend.note_health_err(&eopnotsupp, 1_000_000_000);
        assert_eq!(backend.family_id, Some(55));
        assert!(backend.health_unsupported);
        assert!(backend.limiter.try_acquire(1_000_000_000, 1));
        assert!(backend.get_health().unwrap_err().contains("unsupported"));

        // Real -ENOENT (family vanished) on get_health() still clears family_id & backs off.
        backend.health_unsupported = false;
        let enoent = parse_ppe_health_reply(&build_nlmsg_error_pkt(-2)).unwrap_err();
        backend.note_health_err(&enoent, 1_000_000_000);
        assert_eq!(backend.family_id, None);
        assert!(!backend.limiter.try_acquire(1_000_000_000, 1));

        // M1: Per-entry batch rejections (-EINVAL/-EACCES) must NOT trigger global
        // backoff that starves reweight_batch_resilient's single-entry fallback.
        let mut rw_backend = PpeGenlBackend::new();
        rw_backend.family_id = Some(55);
        let einval = parse_ppe_applied_missed(&build_nlmsg_error_pkt(-22)).unwrap_err();
        rw_backend.note_reweight_err(&einval, 1_000_000_000);
        assert_eq!(rw_backend.family_id, Some(55));
        assert!(rw_backend.limiter.try_acquire(1_000_000_000, 1));

        // True transport/family error (-ENOENT) still backs off.
        rw_backend.note_reweight_err(&enoent, 1_000_000_000);
        assert_eq!(rw_backend.family_id, None);
        assert!(!rw_backend.limiter.try_acquire(1_000_000_000, 1));
    }

    #[test]
    fn reweight_batch_resilient_chunks_and_falls_back_to_singles() {
        // 1. Empty slice returns cleanly without calling backend.
        let mut mock = MockPpeBackend::default();
        let empty = reweight_batch_resilient(&mut mock, &[]).unwrap();
        assert_eq!(empty, PpeBatchResilientResult::default());
        assert!(mock.reweights.is_empty());

        // 2. 70 entries split cleanly into 3 chunks (32, 32, 6).
        let reqs: Vec<_> = (0..70u8)
            .map(|i| AirohaPpeReweightReq {
                family: AF_INET,
                proto: 6,
                qid: i % 8,
                ..Default::default()
            })
            .collect();
        let res = reweight_batch_resilient(&mut mock, &reqs).unwrap();
        assert_eq!(
            res,
            PpeBatchResilientResult {
                applied: 70,
                missed: 0,
                failed: 0,
                fallback_singles: 0,
                chunks: 3,
            }
        );
        assert_eq!(mock.reweights.len(), 70);

        // 3. Batch error falls back to singles and isolates bad entry (qid == 7).
        struct FaultyBatchBackend {
            calls: Vec<usize>,
        }
        impl PpeControlBackend for FaultyBatchBackend {
            fn reweight_batch(&mut self, reqs: &[AirohaPpeReweightReq]) -> Result<PpeBatchResult, String> {
                self.calls.push(reqs.len());
                if reqs.iter().any(|r| r.qid == 7) {
                    return Err("bad qid".to_string());
                }
                Ok(PpeBatchResult {
                    applied: reqs.len() as u32,
                    missed: 0,
                    matched_mask: 0,
                    matched_present: true,
                })
            }
            fn migrate_host(&mut self, _req: &AirohaPpeMigrateHostReq) -> Result<PpeBatchResult, String> {
                Ok(PpeBatchResult::default())
            }
            fn get_stats(&mut self) -> Result<AirohaPpeReweightStats, String> {
                Ok(AirohaPpeReweightStats::default())
            }
        }
        let mut faulty = FaultyBatchBackend { calls: Vec::new() };
        let mixed = [
            AirohaPpeReweightReq { family: AF_INET, proto: 6, qid: 1, ..Default::default() },
            AirohaPpeReweightReq { family: AF_INET, proto: 6, qid: 7, ..Default::default() },
            AirohaPpeReweightReq { family: AF_INET, proto: 6, qid: 2, ..Default::default() },
        ];
        let fres = reweight_batch_resilient(&mut faulty, &mixed).unwrap();
        assert_eq!(
            fres,
            PpeBatchResilientResult {
                applied: 2,
                missed: 0,
                failed: 1,
                fallback_singles: 3,
                chunks: 1,
            }
        );
        assert_eq!(faulty.calls, vec![3, 1, 1, 1]);

        // 4. Legacy kernel (matched_present == false) falls back to singles.
        struct LegacyMatchedBackend {
            calls: Vec<usize>,
        }
        impl PpeControlBackend for LegacyMatchedBackend {
            fn reweight_batch(&mut self, reqs: &[AirohaPpeReweightReq]) -> Result<PpeBatchResult, String> {
                self.calls.push(reqs.len());
                Ok(PpeBatchResult {
                    applied: reqs.len() as u32,
                    missed: 0,
                    matched_mask: 0,
                    matched_present: false,
                })
            }
            fn migrate_host(&mut self, _req: &AirohaPpeMigrateHostReq) -> Result<PpeBatchResult, String> {
                Ok(PpeBatchResult::default())
            }
            fn get_stats(&mut self) -> Result<AirohaPpeReweightStats, String> {
                Ok(AirohaPpeReweightStats::default())
            }
        }
        let mut old = LegacyMatchedBackend { calls: Vec::new() };
        let lres = reweight_batch_resilient(&mut old, &mixed[..2]).unwrap();
        assert_eq!(
            lres,
            PpeBatchResilientResult {
                applied: 2,
                missed: 0,
                failed: 0,
                fallback_singles: 2,
                chunks: 1,
            }
        );
        assert_eq!(old.calls, vec![2, 1, 1]);

        // 5. Boundary sizes: 1 (single failing entry must NOT be retried), 32, and 33.
        let mut single_fail = FaultyBatchBackend { calls: Vec::new() };
        let one_bad = [AirohaPpeReweightReq { family: AF_INET, proto: 6, qid: 7, ..Default::default() }];
        let sres = reweight_batch_resilient(&mut single_fail, &one_bad).unwrap();
        assert_eq!(
            sres,
            PpeBatchResilientResult {
                applied: 0,
                missed: 0,
                failed: 1,
                fallback_singles: 0,
                chunks: 1,
            }
        );
        assert_eq!(single_fail.calls, vec![1]);

        let mut boundary_mock = MockPpeBackend::default();
        let b32 = reweight_batch_resilient(&mut boundary_mock, &reqs[..32]).unwrap();
        assert_eq!(b32.chunks, 1);
        assert_eq!(b32.applied, 32);
        let b33 = reweight_batch_resilient(&mut boundary_mock, &reqs[..33]).unwrap();
        assert_eq!(b33.chunks, 2);
        assert_eq!(b33.applied, 33);

        // 6. Real rate-limit/backoff stops fan-out immediately without spamming singles.
        struct BackoffBackend {
            calls: usize,
        }
        impl PpeControlBackend for BackoffBackend {
            fn reweight_batch(&mut self, _reqs: &[AirohaPpeReweightReq]) -> Result<PpeBatchResult, String> {
                self.calls += 1;
                Err("ppe genl rate-limited/backoff".to_string())
            }
            fn migrate_host(&mut self, _req: &AirohaPpeMigrateHostReq) -> Result<PpeBatchResult, String> {
                Ok(PpeBatchResult::default())
            }
            fn get_stats(&mut self) -> Result<AirohaPpeReweightStats, String> {
                Ok(AirohaPpeReweightStats::default())
            }
        }
        let mut bo = BackoffBackend { calls: 0 };
        let bo_err = reweight_batch_resilient(&mut bo, &mixed);
        assert!(bo_err.unwrap_err().contains("rate-limited/backoff"));
        assert_eq!(bo.calls, 1);
    }
}
