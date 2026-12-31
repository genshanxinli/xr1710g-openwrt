//! Pure-Rust Generic Netlink `nl80211` client (`#![forbid(unsafe_code)]`, zero `iw` forks).
//!
//! All `NL80211_*`, `CTRL_*`, and `NLM_F_*` constants match verbatim:
//! `linux-7.4/include/uapi/linux/{nl80211,genetlink,netlink}.h`.

use xr_sys::{NetlinkSocket, NETLINK_GENERIC};

// linux/netlink.h
pub const NLMSG_ERROR: u16 = 2;
pub const NLMSG_DONE: u16 = 3;
pub const NLM_F_REQUEST: u16 = 0x0001;
pub const NLM_F_MULTI: u16 = 0x0002;
pub const NLM_F_DUMP_INTR: u16 = 0x0010;
pub const NLM_F_ROOT: u16 = 0x0100;
pub const NLM_F_MATCH: u16 = 0x0200;
pub const NLM_F_DUMP: u16 = NLM_F_ROOT | NLM_F_MATCH;
const NLA_TYPE_MASK: u16 = 0x3FFF;
const NLMSG_HDRLEN: usize = 16;
const GENL_HDRLEN: usize = 4;

// linux/genetlink.h
pub const GENL_ID_CTRL: u16 = 0x0010;
pub const CTRL_CMD_GETFAMILY: u8 = 3;
pub const CTRL_ATTR_FAMILY_ID: u16 = 1;
pub const CTRL_ATTR_FAMILY_NAME: u16 = 2;

// linux/nl80211.h
pub const NL80211_GENL_NAME: &str = "nl80211";
pub const NL80211_CMD_GET_INTERFACE: u8 = 5;
pub const NL80211_CMD_GET_STATION: u8 = 17;
pub const NL80211_CMD_GET_SURVEY: u8 = 50;

pub const NL80211_ATTR_WIPHY: u16 = 1;
pub const NL80211_ATTR_IFINDEX: u16 = 3;
pub const NL80211_ATTR_IFNAME: u16 = 4;
pub const NL80211_ATTR_IFTYPE: u16 = 5;
pub const NL80211_ATTR_MAC: u16 = 6;
pub const NL80211_ATTR_STA_INFO: u16 = 21;
pub const NL80211_ATTR_WIPHY_FREQ: u16 = 38;
pub const NL80211_ATTR_SURVEY_INFO: u16 = 84;
pub const NL80211_ATTR_WIPHY_TX_POWER_LEVEL: u16 = 98;
pub const NL80211_ATTR_CHANNEL_WIDTH: u16 = 159;
pub const NL80211_ATTR_CENTER_FREQ1: u16 = 160;

// enum nl80211_iftype
pub const NL80211_IFTYPE_STATION: u32 = 2;
pub const NL80211_IFTYPE_AP: u32 = 3;
pub const NL80211_IFTYPE_MESH_POINT: u32 = 7;

// enum nl80211_chan_width
pub const NL80211_CHAN_WIDTH_20_NOHT: u32 = 0;
pub const NL80211_CHAN_WIDTH_20: u32 = 1;
pub const NL80211_CHAN_WIDTH_40: u32 = 2;
pub const NL80211_CHAN_WIDTH_80: u32 = 3;
pub const NL80211_CHAN_WIDTH_80P80: u32 = 4;
pub const NL80211_CHAN_WIDTH_160: u32 = 5;
pub const NL80211_CHAN_WIDTH_320: u32 = 13;

// enum nl80211_sta_info
pub const NL80211_STA_INFO_INACTIVE_TIME: u16 = 1;
pub const NL80211_STA_INFO_RX_BYTES: u16 = 2;
pub const NL80211_STA_INFO_TX_BYTES: u16 = 3;
pub const NL80211_STA_INFO_SIGNAL: u16 = 7;
pub const NL80211_STA_INFO_TX_BITRATE: u16 = 8;
pub const NL80211_STA_INFO_TX_PACKETS: u16 = 10;
pub const NL80211_STA_INFO_TX_RETRIES: u16 = 11;
pub const NL80211_STA_INFO_TX_FAILED: u16 = 12;
pub const NL80211_STA_INFO_SIGNAL_AVG: u16 = 13;
pub const NL80211_STA_INFO_RX_BITRATE: u16 = 14;
pub const NL80211_STA_INFO_CONNECTED_TIME: u16 = 16;
pub const NL80211_STA_INFO_RX_BYTES64: u16 = 23;
pub const NL80211_STA_INFO_TX_BYTES64: u16 = 24;

// enum nl80211_rate_info
pub const NL80211_RATE_INFO_BITRATE: u16 = 1;
pub const NL80211_RATE_INFO_BITRATE32: u16 = 5;

// enum nl80211_survey_info
pub const NL80211_SURVEY_INFO_FREQUENCY: u16 = 1;
pub const NL80211_SURVEY_INFO_NOISE: u16 = 2;
pub const NL80211_SURVEY_INFO_IN_USE: u16 = 3;
pub const NL80211_SURVEY_INFO_TIME: u16 = 4;
pub const NL80211_SURVEY_INFO_TIME_BUSY: u16 = 5;
pub const NL80211_SURVEY_INFO_TIME_EXT_BUSY: u16 = 6;
pub const NL80211_SURVEY_INFO_TIME_RX: u16 = 7;
pub const NL80211_SURVEY_INFO_TIME_TX: u16 = 8;

const RECV_BUF_BYTES: usize = 65_536;
const MAX_DUMP_FRAMES: usize = 512;
const MAX_DUMP_MSGS: usize = 4_096;
const RECV_TIMEOUT_MS: u64 = 2_000;

#[inline]
fn align4(n: usize) -> Option<usize> {
    n.checked_add(3).map(|v| v & !3)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nl80211Iface {
    pub ifindex: u32,
    pub ifname: String,
    pub wiphy: u32,
    pub iftype: u32,
    pub mac: [u8; 6],
    pub freq_mhz: u32,
    pub channel_width: u32,
    pub center_freq1_mhz: u32,
    pub tx_power_mbm: Option<i32>,
}

impl Nl80211Iface {
    pub fn iftype_name(&self) -> &'static str {
        match self.iftype {
            1 => "adhoc",
            2 => "station",
            3 => "ap",
            4 => "ap_vlan",
            5 => "wds",
            6 => "monitor",
            7 => "mesh_point",
            8 => "p2p_client",
            9 => "p2p_go",
            _ => "other",
        }
    }

    pub fn width_mhz(&self) -> u32 {
        match self.channel_width {
            NL80211_CHAN_WIDTH_20_NOHT | NL80211_CHAN_WIDTH_20 => 20,
            NL80211_CHAN_WIDTH_40 => 40,
            NL80211_CHAN_WIDTH_80 | NL80211_CHAN_WIDTH_80P80 => 80,
            NL80211_CHAN_WIDTH_160 => 160,
            NL80211_CHAN_WIDTH_320 => 320,
            _ => 0,
        }
    }

    pub fn band_name(&self) -> &'static str {
        freq_to_band(self.freq_mhz)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nl80211Station {
    pub ifindex: u32,
    pub mac: [u8; 6],
    pub inactive_ms: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub tx_packets: u32,
    pub tx_retries: u32,
    pub tx_failed: u32,
    pub signal_dbm: Option<i8>,
    pub signal_avg_dbm: Option<i8>,
    pub tx_bitrate_100kbps: u32,
    pub rx_bitrate_100kbps: u32,
    pub connected_time_s: u32,
}

impl Nl80211Station {
    pub fn tx_retry_pct(&self) -> f64 {
        if self.tx_packets == 0 {
            0.0
        } else {
            (self.tx_retries as f64) * 100.0 / (self.tx_packets as f64)
        }
    }

    pub fn tx_bitrate_mbps(&self) -> f64 {
        (self.tx_bitrate_100kbps as f64) / 10.0
    }

    pub fn rx_bitrate_mbps(&self) -> f64 {
        (self.rx_bitrate_100kbps as f64) / 10.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nl80211Survey {
    pub ifindex: u32,
    pub freq_mhz: u32,
    pub in_use: bool,
    pub noise_dbm: Option<i8>,
    pub time_active_ms: u64,
    pub time_busy_ms: u64,
    pub time_ext_busy_ms: u64,
    pub time_rx_ms: u64,
    pub time_tx_ms: u64,
}

impl Nl80211Survey {
    pub fn busy_pct(&self) -> f64 {
        if self.time_active_ms == 0 {
            0.0
        } else {
            ((self.time_busy_ms as f64) * 100.0 / (self.time_active_ms as f64)).clamp(0.0, 100.0)
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Nl80211Snapshot {
    pub interfaces: Vec<Nl80211Iface>,
    pub stations: Vec<Nl80211Station>,
    pub surveys: Vec<Nl80211Survey>,
    pub station_dump_errors: Vec<String>,
    pub survey_dump_errors: Vec<String>,
}

pub fn freq_to_band(freq_mhz: u32) -> &'static str {
    if (2400..2500).contains(&freq_mhz) {
        "2.4g"
    } else if (4900..5925).contains(&freq_mhz) {
        "5g"
    } else if (5925..=7125).contains(&freq_mhz) {
        "6g"
    } else {
        "unknown"
    }
}

pub fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

/// Zero-allocation Netlink attribute (TLV) iterator.
pub struct NlattrIter<'a> {
    rest: &'a [u8],
}

impl<'a> NlattrIter<'a> {
    pub fn new(slice: &'a [u8]) -> Self {
        Self { rest: slice }
    }
}

impl<'a> Iterator for NlattrIter<'a> {
    type Item = (u16, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.len() < 4 {
            self.rest = &[];
            return None;
        }
        let nla_len = u16::from_ne_bytes([self.rest[0], self.rest[1]]) as usize;
        let nla_type = u16::from_ne_bytes([self.rest[2], self.rest[3]]) & NLA_TYPE_MASK;
        if nla_len < 4 || nla_len > self.rest.len() {
            self.rest = &[];
            return None;
        }
        let payload = &self.rest[4..nla_len];
        match align4(nla_len) {
            Some(step) if step < self.rest.len() => self.rest = &self.rest[step..],
            _ => self.rest = &[],
        }
        Some((nla_type, payload))
    }
}

#[allow(dead_code)]
fn nla_u8(b: &[u8]) -> Option<u8> {
    b.first().copied()
}

fn nla_i8(b: &[u8]) -> Option<i8> {
    b.first().map(|&v| v as i8)
}

fn nla_u16(b: &[u8]) -> Option<u16> {
    b.get(0..2).map(|s| u16::from_ne_bytes([s[0], s[1]]))
}

fn nla_u32(b: &[u8]) -> Option<u32> {
    b.get(0..4)
        .map(|s| u32::from_ne_bytes([s[0], s[1], s[2], s[3]]))
}

fn nla_i32(b: &[u8]) -> Option<i32> {
    nla_u32(b).map(|v| v as i32)
}

fn nla_u64(b: &[u8]) -> Option<u64> {
    b.get(0..8).map(|s| {
        u64::from_ne_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    })
}

fn nla_str(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

fn nla_mac6(b: &[u8]) -> Option<[u8; 6]> {
    b.get(0..6)
        .map(|s| [s[0], s[1], s[2], s[3], s[4], s[5]])
}

fn push_nla(buf: &mut Vec<u8>, nla_type: u16, payload: &[u8]) {
    let nla_len = (4 + payload.len()) as u16;
    buf.extend_from_slice(&nla_len.to_ne_bytes());
    buf.extend_from_slice(&nla_type.to_ne_bytes());
    buf.extend_from_slice(payload);
    if let Some(aligned) = align4(payload.len()) {
        buf.resize(buf.len() + (aligned - payload.len()), 0);
    }
}

fn push_nla_u32(buf: &mut Vec<u8>, nla_type: u16, val: u32) {
    push_nla(buf, nla_type, &val.to_ne_bytes());
}

fn build_genl_msg(family_id: u16, flags: u16, seq: u32, cmd: u8, attrs: &[u8]) -> Vec<u8> {
    let total_len = (NLMSG_HDRLEN + GENL_HDRLEN + attrs.len()) as u32;
    let mut msg = Vec::with_capacity(total_len as usize);
    msg.extend_from_slice(&total_len.to_ne_bytes());
    msg.extend_from_slice(&family_id.to_ne_bytes());
    msg.extend_from_slice(&flags.to_ne_bytes());
    msg.extend_from_slice(&seq.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes()); // nlmsg_pid
    msg.push(cmd);
    msg.push(1); // version
    msg.extend_from_slice(&0u16.to_ne_bytes()); // reserved
    msg.extend_from_slice(attrs);
    msg
}

pub fn encode_ctrl_getfamily(seq: u32, name: &str) -> Vec<u8> {
    let mut attrs = Vec::with_capacity(name.len() + 8);
    let mut cstr = name.as_bytes().to_vec();
    cstr.push(0);
    push_nla(&mut attrs, CTRL_ATTR_FAMILY_NAME, &cstr);
    build_genl_msg(GENL_ID_CTRL, NLM_F_REQUEST, seq, CTRL_CMD_GETFAMILY, &attrs)
}

pub fn parse_family_id(msg: &[u8]) -> Result<u16, String> {
    let attrs = genl_attrs(msg, "CTRL_CMD_GETFAMILY")?;
    for (ty, val) in NlattrIter::new(attrs) {
        if ty == CTRL_ATTR_FAMILY_ID {
            return nla_u16(val).ok_or_else(|| "truncated CTRL_ATTR_FAMILY_ID".to_string());
        }
    }
    Err("missing CTRL_ATTR_FAMILY_ID for nl80211".to_string())
}

fn genl_attrs<'a>(msg: &'a [u8], ctx: &str) -> Result<&'a [u8], String> {
    let min = NLMSG_HDRLEN + GENL_HDRLEN;
    if msg.len() < min {
        return Err(format!("short {ctx} msg: {} < {min}", msg.len()));
    }
    let nl_len = u32::from_ne_bytes([msg[0], msg[1], msg[2], msg[3]]) as usize;
    if nl_len < min || nl_len > msg.len() {
        return Err(format!("invalid {ctx} nlmsg_len: {nl_len} (buf {})", msg.len()));
    }
    Ok(&msg[min..nl_len])
}

fn parse_rate_info_100kbps(payload: &[u8]) -> u32 {
    let mut r16 = 0u32;
    let mut r32 = None;
    for (ty, val) in NlattrIter::new(payload) {
        match ty {
            NL80211_RATE_INFO_BITRATE => {
                if let Some(v) = nla_u16(val) {
                    r16 = v as u32;
                }
            }
            NL80211_RATE_INFO_BITRATE32 => {
                if let Some(v) = nla_u32(val) {
                    r32 = Some(v);
                }
            }
            _ => {}
        }
    }
    r32.unwrap_or(r16)
}

pub fn parse_iface_attrs(attrs: &[u8]) -> Result<Nl80211Iface, String> {
    let mut out = Nl80211Iface {
        ifindex: 0,
        ifname: String::new(),
        wiphy: 0,
        iftype: 0,
        mac: [0; 6],
        freq_mhz: 0,
        channel_width: 0,
        center_freq1_mhz: 0,
        tx_power_mbm: None,
    };
    for (ty, val) in NlattrIter::new(attrs) {
        match ty {
            NL80211_ATTR_WIPHY => {
                out.wiphy = nla_u32(val).ok_or("bad NL80211_ATTR_WIPHY")?;
            }
            NL80211_ATTR_IFINDEX => {
                out.ifindex = nla_u32(val).ok_or("bad NL80211_ATTR_IFINDEX")?;
            }
            NL80211_ATTR_IFNAME => out.ifname = nla_str(val),
            NL80211_ATTR_IFTYPE => {
                out.iftype = nla_u32(val).ok_or("bad NL80211_ATTR_IFTYPE")?;
            }
            NL80211_ATTR_MAC => {
                out.mac = nla_mac6(val).ok_or("bad NL80211_ATTR_MAC")?;
            }
            NL80211_ATTR_WIPHY_FREQ => {
                out.freq_mhz = nla_u32(val).ok_or("bad NL80211_ATTR_WIPHY_FREQ")?;
            }
            NL80211_ATTR_CHANNEL_WIDTH => {
                out.channel_width = nla_u32(val).ok_or("bad NL80211_ATTR_CHANNEL_WIDTH")?;
            }
            NL80211_ATTR_CENTER_FREQ1 => {
                out.center_freq1_mhz = nla_u32(val).ok_or("bad NL80211_ATTR_CENTER_FREQ1")?;
            }
            NL80211_ATTR_WIPHY_TX_POWER_LEVEL => {
                out.tx_power_mbm = Some(nla_i32(val).ok_or("bad NL80211_ATTR_WIPHY_TX_POWER_LEVEL")?);
            }
            _ => {}
        }
    }
    if out.ifindex == 0 {
        return Err("missing NL80211_ATTR_IFINDEX".to_string());
    }
    Ok(out)
}

pub fn parse_station_attrs(attrs: &[u8]) -> Result<Nl80211Station, String> {
    let mut out = Nl80211Station {
        ifindex: 0,
        mac: [0; 6],
        inactive_ms: 0,
        rx_bytes: 0,
        tx_bytes: 0,
        tx_packets: 0,
        tx_retries: 0,
        tx_failed: 0,
        signal_dbm: None,
        signal_avg_dbm: None,
        tx_bitrate_100kbps: 0,
        rx_bitrate_100kbps: 0,
        connected_time_s: 0,
    };
    let mut has_mac = false;
    let mut rx64 = None;
    let mut tx64 = None;

    for (ty, val) in NlattrIter::new(attrs) {
        match ty {
            NL80211_ATTR_IFINDEX => {
                if let Some(v) = nla_u32(val) {
                    out.ifindex = v;
                }
            }
            NL80211_ATTR_MAC => {
                out.mac = nla_mac6(val).ok_or("bad station NL80211_ATTR_MAC")?;
                has_mac = true;
            }
            NL80211_ATTR_STA_INFO => {
                for (sty, sval) in NlattrIter::new(val) {
                    match sty {
                        NL80211_STA_INFO_INACTIVE_TIME => {
                            if let Some(v) = nla_u32(sval) {
                                out.inactive_ms = v;
                            }
                        }
                        NL80211_STA_INFO_RX_BYTES => {
                            if let Some(v) = nla_u32(sval) {
                                out.rx_bytes = v as u64;
                            }
                        }
                        NL80211_STA_INFO_TX_BYTES => {
                            if let Some(v) = nla_u32(sval) {
                                out.tx_bytes = v as u64;
                            }
                        }
                        NL80211_STA_INFO_RX_BYTES64 => rx64 = nla_u64(sval),
                        NL80211_STA_INFO_TX_BYTES64 => tx64 = nla_u64(sval),
                        NL80211_STA_INFO_SIGNAL => out.signal_dbm = nla_i8(sval),
                        NL80211_STA_INFO_SIGNAL_AVG => out.signal_avg_dbm = nla_i8(sval),
                        NL80211_STA_INFO_TX_PACKETS => {
                            if let Some(v) = nla_u32(sval) {
                                out.tx_packets = v;
                            }
                        }
                        NL80211_STA_INFO_TX_RETRIES => {
                            if let Some(v) = nla_u32(sval) {
                                out.tx_retries = v;
                            }
                        }
                        NL80211_STA_INFO_TX_FAILED => {
                            if let Some(v) = nla_u32(sval) {
                                out.tx_failed = v;
                            }
                        }
                        NL80211_STA_INFO_TX_BITRATE => {
                            out.tx_bitrate_100kbps = parse_rate_info_100kbps(sval);
                        }
                        NL80211_STA_INFO_RX_BITRATE => {
                            out.rx_bitrate_100kbps = parse_rate_info_100kbps(sval);
                        }
                        NL80211_STA_INFO_CONNECTED_TIME => {
                            if let Some(v) = nla_u32(sval) {
                                out.connected_time_s = v;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if !has_mac {
        return Err("missing station NL80211_ATTR_MAC".to_string());
    }
    if let Some(v) = rx64 {
        out.rx_bytes = v;
    }
    if let Some(v) = tx64 {
        out.tx_bytes = v;
    }
    Ok(out)
}

pub fn parse_survey_attrs(attrs: &[u8]) -> Result<Nl80211Survey, String> {
    let mut out = Nl80211Survey {
        ifindex: 0,
        freq_mhz: 0,
        in_use: false,
        noise_dbm: None,
        time_active_ms: 0,
        time_busy_ms: 0,
        time_ext_busy_ms: 0,
        time_rx_ms: 0,
        time_tx_ms: 0,
    };
    let mut has_survey = false;
    for (ty, val) in NlattrIter::new(attrs) {
        match ty {
            NL80211_ATTR_IFINDEX => {
                if let Some(v) = nla_u32(val) {
                    out.ifindex = v;
                }
            }
            NL80211_ATTR_SURVEY_INFO => {
                has_survey = true;
                for (sty, sval) in NlattrIter::new(val) {
                    match sty {
                        NL80211_SURVEY_INFO_FREQUENCY => {
                            if let Some(v) = nla_u32(sval) {
                                out.freq_mhz = v;
                            }
                        }
                        NL80211_SURVEY_INFO_NOISE => out.noise_dbm = nla_i8(sval),
                        NL80211_SURVEY_INFO_IN_USE => out.in_use = true,
                        NL80211_SURVEY_INFO_TIME => {
                            if let Some(v) = nla_u64(sval) {
                                out.time_active_ms = v;
                            }
                        }
                        NL80211_SURVEY_INFO_TIME_BUSY => {
                            if let Some(v) = nla_u64(sval) {
                                out.time_busy_ms = v;
                            }
                        }
                        NL80211_SURVEY_INFO_TIME_EXT_BUSY => {
                            if let Some(v) = nla_u64(sval) {
                                out.time_ext_busy_ms = v;
                            }
                        }
                        NL80211_SURVEY_INFO_TIME_RX => {
                            if let Some(v) = nla_u64(sval) {
                                out.time_rx_ms = v;
                            }
                        }
                        NL80211_SURVEY_INFO_TIME_TX => {
                            if let Some(v) = nla_u64(sval) {
                                out.time_tx_ms = v;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if !has_survey {
        return Err("missing NL80211_ATTR_SURVEY_INFO".to_string());
    }
    Ok(out)
}

/// Process a single netlink recv datagram containing one or more messages.
/// Returns `Ok(true)` when dump is complete (`NLMSG_DONE` or non-multipart end).
fn consume_dump_datagram<T>(
    mut slice: &[u8],
    expected_seq: u32,
    expected_pid: u32,
    out: &mut Vec<T>,
    interrupted: &mut bool,
    parse: fn(&[u8]) -> Result<T, String>,
) -> Result<bool, String> {
    while slice.len() >= NLMSG_HDRLEN {
        let nl_len = u32::from_ne_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize;
        let nl_type = u16::from_ne_bytes([slice[4], slice[5]]);
        let nl_flags = u16::from_ne_bytes([slice[6], slice[7]]);
        let nl_seq = u32::from_ne_bytes([slice[8], slice[9], slice[10], slice[11]]);
        let nl_pid = u32::from_ne_bytes([slice[12], slice[13], slice[14], slice[15]]);
        if nl_len < NLMSG_HDRLEN || nl_len > slice.len() {
            return Err(format!("truncated nlmsg in dump: {nl_len} > {}", slice.len()));
        }
        let msg = &slice[..nl_len];
        match align4(nl_len) {
            Some(step) if step < slice.len() => slice = &slice[step..],
            _ => slice = &[],
        }
        if nl_seq != expected_seq || (expected_pid != 0 && nl_pid != expected_pid) {
            continue;
        }
        if (nl_flags & NLM_F_DUMP_INTR) != 0 {
            *interrupted = true;
        }
        match nl_type {
            NLMSG_DONE => return Ok(true),
            NLMSG_ERROR => {
                if msg.len() < NLMSG_HDRLEN + 4 {
                    return Err("truncated NLMSG_ERROR".to_string());
                }
                let code = i32::from_ne_bytes([msg[16], msg[17], msg[18], msg[19]]);
                if code != 0 {
                    return Err(format!("nl80211 netlink error {code}"));
                }
                return Ok(true);
            }
            _ => {
                if out.len() >= MAX_DUMP_MSGS {
                    return Err("nl80211 dump exceeded message cap".to_string());
                }
                let attrs = genl_attrs(msg, "nl80211_dump")?;
                out.push(parse(attrs)?);
                if (nl_flags & NLM_F_MULTI) == 0 {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

struct Nl80211Client {
    sock: NetlinkSocket,
    local_pid: u32,
    family_id: u16,
    seq: u32,
}

impl Nl80211Client {
    fn open() -> Result<Self, String> {
        let sock = NetlinkSocket::open_proto(NETLINK_GENERIC, false)
            .map_err(|e| format!("open NETLINK_GENERIC: {e}"))?;
        sock.set_recv_timeout_ms(RECV_TIMEOUT_MS)
            .map_err(|e| format!("set recv timeout: {e}"))?;
        let local_pid = sock
            .local_pid()
            .map_err(|e| format!("getsockname netlink pid: {e}"))?;
        let mut client = Self {
            sock,
            local_pid,
            family_id: 0,
            seq: 1,
        };
        client.family_id = client.get_family_id()?;
        Ok(client)
    }

    fn next_seq(&mut self) -> u32 {
        let s = self.seq;
        self.seq = self.seq.wrapping_add(1).max(1);
        s
    }

    fn recv_kernel_unicast(&self, buf: &mut [u8]) -> Result<Option<usize>, String> {
        let (n, src_pid, src_groups) = self
            .sock
            .recv_msg_from(buf)
            .map_err(|e| format!("recv netlink: {e}"))?;
        // Reject non-kernel senders (nl_pid != 0) and multicast frames (nl_groups != 0).
        if src_pid != 0 || src_groups != 0 {
            return Ok(None);
        }
        Ok(Some(n))
    }

    fn get_family_id(&mut self) -> Result<u16, String> {
        let seq = self.next_seq();
        let req = encode_ctrl_getfamily(seq, NL80211_GENL_NAME);
        self.sock
            .send_msg(&req)
            .map_err(|e| format!("send CTRL_CMD_GETFAMILY: {e}"))?;
        let mut buf = vec![0u8; 4096];
        for _ in 0..8 {
            let Some(n) = self.recv_kernel_unicast(&mut buf)? else {
                continue;
            };
            if n < NLMSG_HDRLEN {
                continue;
            }
            let rseq = u32::from_ne_bytes([buf[8], buf[9], buf[10], buf[11]]);
            let rpid = u32::from_ne_bytes([buf[12], buf[13], buf[14], buf[15]]);
            if rseq != seq || rpid != self.local_pid {
                continue;
            }
            let nl_type = u16::from_ne_bytes([buf[4], buf[5]]);
            if nl_type == NLMSG_ERROR {
                if n < 20 {
                    return Err("truncated NLMSG_ERROR on GETFAMILY".to_string());
                }
                let code = i32::from_ne_bytes([buf[16], buf[17], buf[18], buf[19]]);
                return Err(format!("CTRL_CMD_GETFAMILY failed: {code}"));
            }
            return parse_family_id(&buf[..n]);
        }
        Err("CTRL_CMD_GETFAMILY reply timeout".to_string())
    }

    fn dump<T>(
        &mut self,
        cmd: u8,
        attrs: &[u8],
        parse: fn(&[u8]) -> Result<T, String>,
    ) -> Result<Vec<T>, String> {
        let mut buf = vec![0u8; RECV_BUF_BYTES];
        for attempt in 0..2 {
            let seq = self.next_seq();
            let req = build_genl_msg(self.family_id, NLM_F_REQUEST | NLM_F_DUMP, seq, cmd, attrs);
            self.sock
                .send_msg(&req)
                .map_err(|e| format!("send nl80211 cmd {cmd}: {e}"))?;
            let mut out = Vec::new();
            let mut interrupted = false;
            let mut done = false;
            for _ in 0..MAX_DUMP_FRAMES {
                let Some(n) = self.recv_kernel_unicast(&mut buf)? else {
                    continue;
                };
                if consume_dump_datagram(
                    &buf[..n],
                    seq,
                    self.local_pid,
                    &mut out,
                    &mut interrupted,
                    parse,
                )? {
                    done = true;
                    break;
                }
            }
            if !done {
                return Err(format!("nl80211 dump cmd {cmd} exceeded frame cap"));
            }
            if interrupted && attempt == 0 {
                continue;
            }
            return Ok(out);
        }
        Err(format!("nl80211 dump cmd {cmd} interrupted"))
    }

    fn dump_interfaces(&mut self) -> Result<Vec<Nl80211Iface>, String> {
        self.dump(NL80211_CMD_GET_INTERFACE, &[], parse_iface_attrs)
    }

    fn dump_stations(&mut self, ifindex: u32) -> Result<Vec<Nl80211Station>, String> {
        let mut attrs = Vec::with_capacity(8);
        push_nla_u32(&mut attrs, NL80211_ATTR_IFINDEX, ifindex);
        self.dump(NL80211_CMD_GET_STATION, &attrs, parse_station_attrs)
    }

    fn dump_survey(&mut self, ifindex: u32) -> Result<Vec<Nl80211Survey>, String> {
        let mut attrs = Vec::with_capacity(8);
        push_nla_u32(&mut attrs, NL80211_ATTR_IFINDEX, ifindex);
        self.dump(NL80211_CMD_GET_SURVEY, &attrs, parse_survey_attrs)
    }
}

#[allow(dead_code)]
pub fn resolve_nl80211_family_id() -> Result<u16, String> {
    Ok(Nl80211Client::open()?.family_id)
}

#[allow(dead_code)]
pub fn dump_interfaces() -> Result<Vec<Nl80211Iface>, String> {
    Nl80211Client::open()?.dump_interfaces()
}

#[allow(dead_code)]
pub fn dump_stations(ifindex: u32) -> Result<Vec<Nl80211Station>, String> {
    Nl80211Client::open()?.dump_stations(ifindex)
}

#[allow(dead_code)]
pub fn dump_survey(ifindex: u32) -> Result<Vec<Nl80211Survey>, String> {
    Nl80211Client::open()?.dump_survey(ifindex)
}

pub fn should_dump_iface(iftype: u32) -> bool {
    matches!(
        iftype,
        NL80211_IFTYPE_AP | NL80211_IFTYPE_STATION | NL80211_IFTYPE_MESH_POINT
    )
}

/// Capture interfaces, stations, and survey over a single Generic Netlink socket.
pub fn dump_snapshot() -> Result<Nl80211Snapshot, String> {
    let mut client = Nl80211Client::open()?;
    let interfaces = client.dump_interfaces()?;
    let mut stations = Vec::new();
    let mut surveys = Vec::new();
    let mut station_dump_errors = Vec::new();
    let mut survey_dump_errors = Vec::new();
    for iface in &interfaces {
        if should_dump_iface(iface.iftype) {
            match client.dump_stations(iface.ifindex) {
                Ok(st) => stations.extend(st),
                Err(e) => station_dump_errors.push(format!(
                    "{} (ifindex {}): {e}",
                    iface.ifname, iface.ifindex
                )),
            }
            match client.dump_survey(iface.ifindex) {
                Ok(sv) => surveys.extend(sv),
                Err(e) => survey_dump_errors.push(format!(
                    "{} (ifindex {}): {e}",
                    iface.ifname, iface.ifindex
                )),
            }
        }
    }
    Ok(Nl80211Snapshot {
        interfaces,
        stations,
        surveys,
        station_dump_errors,
        survey_dump_errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NLA_F_NESTED: u16 = 1 << 15;

    fn build_nlmsg(nl_type: u16, flags: u16, seq: u32, payload: &[u8]) -> Vec<u8> {
        let len = (NLMSG_HDRLEN + payload.len()) as u32;
        let mut msg = Vec::with_capacity(len as usize);
        msg.extend_from_slice(&len.to_ne_bytes());
        msg.extend_from_slice(&nl_type.to_ne_bytes());
        msg.extend_from_slice(&flags.to_ne_bytes());
        msg.extend_from_slice(&seq.to_ne_bytes());
        msg.extend_from_slice(&0u32.to_ne_bytes());
        msg.extend_from_slice(payload);
        msg
    }

    #[test]
    fn family_id_encode_and_parse() {
        let req = encode_ctrl_getfamily(7, NL80211_GENL_NAME);
        assert_eq!(u16::from_ne_bytes([req[4], req[5]]), GENL_ID_CTRL);
        assert_eq!(req[16], CTRL_CMD_GETFAMILY);
        let mut attrs = Vec::new();
        push_nla(&mut attrs, CTRL_ATTR_FAMILY_ID, &29u16.to_ne_bytes());
        let reply = build_genl_msg(GENL_ID_CTRL, 0, 7, 1, &attrs);
        assert_eq!(parse_family_id(&reply).unwrap(), 29);
    }

    #[test]
    fn parse_iface_and_multipart_dump() {
        let mut a1 = Vec::new();
        push_nla_u32(&mut a1, NL80211_ATTR_WIPHY, 0);
        push_nla_u32(&mut a1, NL80211_ATTR_IFINDEX, 12);
        push_nla(&mut a1, NL80211_ATTR_IFNAME, b"phy0.1-ap0\0");
        push_nla_u32(&mut a1, NL80211_ATTR_IFTYPE, NL80211_IFTYPE_AP);
        push_nla(&mut a1, NL80211_ATTR_MAC, &[0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01]);
        push_nla_u32(&mut a1, NL80211_ATTR_WIPHY_FREQ, 5180);
        push_nla_u32(&mut a1, NL80211_ATTR_CHANNEL_WIDTH, NL80211_CHAN_WIDTH_80);
        push_nla_u32(&mut a1, NL80211_ATTR_CENTER_FREQ1, 5210);
        push_nla(&mut a1, NL80211_ATTR_WIPHY_TX_POWER_LEVEL, &3000i32.to_ne_bytes());

        let mut a2 = Vec::new();
        push_nla_u32(&mut a2, NL80211_ATTR_IFINDEX, 13);
        push_nla(&mut a2, NL80211_ATTR_IFNAME, b"phy0.2-ap0\0");
        push_nla_u32(&mut a2, NL80211_ATTR_IFTYPE, NL80211_IFTYPE_AP);
        push_nla_u32(&mut a2, NL80211_ATTR_WIPHY_FREQ, 6135);
        push_nla_u32(&mut a2, NL80211_ATTR_CHANNEL_WIDTH, NL80211_CHAN_WIDTH_320);
        push_nla(&mut a2, NL80211_ATTR_WIPHY_TX_POWER_LEVEL, &0i32.to_ne_bytes());

        let m1 = build_genl_msg(29, NLM_F_MULTI, 42, NL80211_CMD_GET_INTERFACE, &a1);
        let m2 = build_genl_msg(29, NLM_F_MULTI, 42, NL80211_CMD_GET_INTERFACE, &a2);
        let done = build_nlmsg(NLMSG_DONE, NLM_F_MULTI, 42, &0i32.to_ne_bytes());
        let mut frame = Vec::new();
        frame.extend_from_slice(&m1);
        frame.extend_from_slice(&m2);
        frame.extend_from_slice(&done);

        let mut out = Vec::new();
        let mut intr = false;
        let finished =
            consume_dump_datagram(&frame, 42, 0, &mut out, &mut intr, parse_iface_attrs).unwrap();
        assert!(finished);
        assert!(!intr);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].ifname, "phy0.1-ap0");
        assert_eq!(out[0].width_mhz(), 80);
        assert_eq!(out[0].band_name(), "5g");
        assert_eq!(out[0].tx_power_mbm, Some(3000));
        assert_eq!(out[1].width_mhz(), 320);
        assert_eq!(out[1].band_name(), "6g");
        assert_eq!(out[1].tx_power_mbm, Some(0));
    }

    #[test]
    fn parse_station_nested_sta_info_and_rates() {
        let mut tx_rate = Vec::new();
        push_nla(&mut tx_rate, NL80211_RATE_INFO_BITRATE, &12000u16.to_ne_bytes());
        push_nla_u32(&mut tx_rate, NL80211_RATE_INFO_BITRATE32, 28824);

        let mut rx_rate = Vec::new();
        push_nla(&mut rx_rate, NL80211_RATE_INFO_BITRATE, &2400u16.to_ne_bytes());

        let mut sta_info = Vec::new();
        push_nla_u32(&mut sta_info, NL80211_STA_INFO_INACTIVE_TIME, 120);
        push_nla(&mut sta_info, NL80211_STA_INFO_RX_BYTES, &100u32.to_ne_bytes());
        push_nla(&mut sta_info, NL80211_STA_INFO_RX_BYTES64, &9_000_000_000u64.to_ne_bytes());
        push_nla(&mut sta_info, NL80211_STA_INFO_TX_BYTES64, &4_000_000_000u64.to_ne_bytes());
        push_nla_u32(&mut sta_info, NL80211_STA_INFO_TX_PACKETS, 1000);
        push_nla_u32(&mut sta_info, NL80211_STA_INFO_TX_RETRIES, 270);
        push_nla_u32(&mut sta_info, NL80211_STA_INFO_TX_FAILED, 12);
        push_nla(&mut sta_info, NL80211_STA_INFO_SIGNAL, &[(-77i8) as u8]);
        push_nla(&mut sta_info, NL80211_STA_INFO_SIGNAL_AVG, &[(-76i8) as u8]);
        push_nla(&mut sta_info, NL80211_STA_INFO_TX_BITRATE | NLA_F_NESTED, &tx_rate);
        push_nla(&mut sta_info, NL80211_STA_INFO_RX_BITRATE | NLA_F_NESTED, &rx_rate);
        push_nla_u32(&mut sta_info, NL80211_STA_INFO_CONNECTED_TIME, 3600);

        let mut attrs = Vec::new();
        push_nla_u32(&mut attrs, NL80211_ATTR_IFINDEX, 12);
        push_nla(&mut attrs, NL80211_ATTR_MAC, &[0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
        push_nla(&mut attrs, NL80211_ATTR_STA_INFO | NLA_F_NESTED, &sta_info);

        let sta = parse_station_attrs(&attrs).unwrap();
        assert_eq!(format_mac(sta.mac), "11:22:33:44:55:66");
        assert_eq!(sta.rx_bytes, 9_000_000_000);
        assert_eq!(sta.tx_bytes, 4_000_000_000);
        assert_eq!(sta.signal_dbm, Some(-77));
        assert_eq!(sta.signal_avg_dbm, Some(-76));
        assert_eq!(sta.tx_bitrate_100kbps, 28824);
        assert_eq!(sta.rx_bitrate_100kbps, 2400);
        assert!((sta.tx_retry_pct() - 27.0).abs() < 0.01);
        assert_eq!(sta.connected_time_s, 3600);
    }

    #[test]
    fn parse_survey_and_signed_noise() {
        let mut sv = Vec::new();
        push_nla_u32(&mut sv, NL80211_SURVEY_INFO_FREQUENCY, 5180);
        push_nla(&mut sv, NL80211_SURVEY_INFO_NOISE, &[(-92i8) as u8]);
        push_nla(&mut sv, NL80211_SURVEY_INFO_IN_USE, &[]);
        push_nla(&mut sv, NL80211_SURVEY_INFO_TIME, &1000u64.to_ne_bytes());
        push_nla(&mut sv, NL80211_SURVEY_INFO_TIME_BUSY, &480u64.to_ne_bytes());
        push_nla(&mut sv, NL80211_SURVEY_INFO_TIME_EXT_BUSY, &20u64.to_ne_bytes());
        push_nla(&mut sv, NL80211_SURVEY_INFO_TIME_RX, &200u64.to_ne_bytes());
        push_nla(&mut sv, NL80211_SURVEY_INFO_TIME_TX, &150u64.to_ne_bytes());

        let mut attrs = Vec::new();
        push_nla_u32(&mut attrs, NL80211_ATTR_IFINDEX, 12);
        push_nla(&mut attrs, NL80211_ATTR_SURVEY_INFO | NLA_F_NESTED, &sv);

        let parsed = parse_survey_attrs(&attrs).unwrap();
        assert_eq!(parsed.freq_mhz, 5180);
        assert!(parsed.in_use);
        assert_eq!(parsed.noise_dbm, Some(-92));
        assert!((parsed.busy_pct() - 48.0).abs() < 0.01);
    }

    #[test]
    fn truncated_and_error_netlink_safety() {
        // Malformed NLA with len < 4 stops cleanly without panic.
        let bad_nla = [2u8, 0, 1, 0, 99, 99, 99, 99];
        assert_eq!(NlattrIter::new(&bad_nla).count(), 0);
        // Malformed NLA with len > slice stops cleanly.
        let over_nla = [64u8, 0, 1, 0, 0, 0, 0, 0];
        assert_eq!(NlattrIter::new(&over_nla).count(), 0);
        // Truncated nlmsg in dump returns Err.
        let bad_msg = [100u8, 0, 0, 0, 29, 0, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0];
        let mut out: Vec<Nl80211Iface> = Vec::new();
        let mut intr = false;
        assert!(consume_dump_datagram(&bad_msg, 1, 0, &mut out, &mut intr, parse_iface_attrs).is_err());
        // NLMSG_ERROR with -ENODEV returns Err.
        let err_msg = build_nlmsg(NLMSG_ERROR, 0, 1, &(-19i32).to_ne_bytes());
        assert!(consume_dump_datagram(&err_msg, 1, 0, &mut out, &mut intr, parse_iface_attrs).is_err());
        // Mismatched nlmsg_pid is ignored.
        let mut wrong_pid = err_msg.clone();
        wrong_pid[12..16].copy_from_slice(&999u32.to_ne_bytes());
        assert!(!consume_dump_datagram(&wrong_pid, 1, 1234, &mut out, &mut intr, parse_iface_attrs).unwrap());
        // Missing MAC / IFINDEX rejected.
        assert!(parse_iface_attrs(&[]).is_err());
        assert!(parse_station_attrs(&[]).is_err());
        assert!(parse_survey_attrs(&[]).is_err());
        // Station/survey dump interface filter includes AP, STATION, and MESH_POINT.
        assert!(should_dump_iface(NL80211_IFTYPE_AP));
        assert!(should_dump_iface(NL80211_IFTYPE_STATION));
        assert!(should_dump_iface(NL80211_IFTYPE_MESH_POINT));
        assert!(!should_dump_iface(6));
    }
}
