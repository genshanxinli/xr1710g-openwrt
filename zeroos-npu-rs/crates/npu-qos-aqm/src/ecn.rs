//! Zero-panic, zero-mul/div IPv4/IPv6 ECN classification and CE marking over `MmioOps`.
//!
//! Mirrors `ClankerNPU`: `npu_aqm.c` (`aqm_ip_parse`) and `npu_l4s.c`:
//! - Supports arbitrary VLAN stacks (`0x8100`, `0x88A8`, `0x884C`, up to 8 tags)
//! - Supports PPPoE Session (`0x8864` -> PPP `0x0021` IPv4 / `0x0057` IPv6)
//! - Validates full IPv4 IHL (`off + (ihl << 2) <= pkt_len`)

use npu_hal_iface::MmioOps;

/// 2-bit IP ECN field values (RFC 3168 / RFC 9330).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum EcnCodepoint {
    /// Non-ECN-Capable Transport (`00`).
    NotEct = 0,
    /// L4S Scalable ECN (`01`, ECT(1)).
    Ect1 = 1,
    /// Classic ECN (`10`, ECT(0)).
    Ect0 = 2,
    /// Congestion Experienced (`11`, CE).
    Ce = 3,
}

impl EcnCodepoint {
    #[inline(always)]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0x03 {
            0 => Self::NotEct,
            1 => Self::Ect1,
            2 => Self::Ect0,
            _ => Self::Ce,
        }
    }
}

/// Outcome of attempting to mark a packet with ECN CE (`11`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum EcnResult {
    /// Packet was ECT(1) and is now marked CE.
    MarkedL4s,
    /// Packet was ECT(0) and is now marked CE (when `allow_classic == true`).
    MarkedClassic,
    /// Packet was already marked CE.
    AlreadyCe,
    /// Packet is not ECN-capable (or Classic ECN when `allow_classic == false`), or not IP.
    NotEligible,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum IpHeaderLoc {
    Ipv4 { ip_off: u32 },
    Ipv6 { ip_off: u32 },
}

/// Parse Ethernet + stacked VLAN tags (`0x8100`/`0x88A8`/`0x884C`) + PPPoE (`0x8864`)
/// to locate and bounds-check an IPv4 or IPv6 header (`npu_aqm.c`: `aqm_ip_parse`).
#[inline(always)]
fn locate_ip_header<H: MmioOps>(hal: &H, pkt_addr: u32, pkt_len: u32) -> Option<IpHeaderLoc> {
    if pkt_addr == 0 || pkt_len < 34 {
        return None;
    }
    let mut off = 12u32;
    let mut vlans = 0u8;
    let mut ethertype;
    loop {
        if off + 2 > pkt_len {
            return None;
        }
        let et_hi = hal.read8(pkt_addr.wrapping_add(off)) as u16;
        let et_lo = hal.read8(pkt_addr.wrapping_add(off + 1)) as u16;
        ethertype = (et_hi << 8) | et_lo;
        off += 2;
        if (ethertype == 0x8100 || ethertype == 0x88A8 || ethertype == 0x884C) && vlans < 8 {
            off += 2; // Skip 2 B TCI
            vlans += 1;
            continue;
        }
        break;
    }

    // PPPoE Session (`0x8864`): 6 B PPPoE header + 2 B PPP protocol ID.
    if ethertype == 0x8864 {
        if off + 8 > pkt_len {
            return None;
        }
        let ppp_hi = hal.read8(pkt_addr.wrapping_add(off + 6)) as u16;
        let ppp_lo = hal.read8(pkt_addr.wrapping_add(off + 7)) as u16;
        let ppp_proto = (ppp_hi << 8) | ppp_lo;
        off += 8;
        ethertype = match ppp_proto {
            0x0021 => 0x0800,
            0x0057 => 0x86DD,
            _ => return None,
        };
    }

    if ethertype == 0x0800 {
        if off + 20 > pkt_len {
            return None;
        }
        let ver_ihl = hal.read8(pkt_addr.wrapping_add(off));
        let ihl_bytes = ((ver_ihl & 0x0F) as u32) << 2;
        if (ver_ihl >> 4) != 4 || ihl_bytes < 20 || off.wrapping_add(ihl_bytes) > pkt_len {
            return None;
        }
        return Some(IpHeaderLoc::Ipv4 { ip_off: off });
    }
    if ethertype == 0x86DD {
        if off + 40 > pkt_len {
            return None;
        }
        let ver_tc = hal.read8(pkt_addr.wrapping_add(off));
        if (ver_tc >> 4) != 6 {
            return None;
        }
        return Some(IpHeaderLoc::Ipv6 { ip_off: off });
    }
    None
}

/// Inspect the IPv4/IPv6 ECN codepoint of an Ethernet frame without mutating memory.
#[inline(always)]
pub fn classify_ecn<H: MmioOps>(hal: &H, pkt_addr: u32, pkt_len: u32) -> Option<EcnCodepoint> {
    match locate_ip_header(hal, pkt_addr, pkt_len)? {
        IpHeaderLoc::Ipv4 { ip_off } => {
            let tos = hal.read8(pkt_addr.wrapping_add(ip_off + 1));
            Some(EcnCodepoint::from_bits(tos))
        }
        IpHeaderLoc::Ipv6 { ip_off } => {
            let b1 = hal.read8(pkt_addr.wrapping_add(ip_off + 1));
            Some(EcnCodepoint::from_bits(b1 >> 4))
        }
    }
}

/// Attempt to mark an Ethernet/VLAN/PPPoE-encapsulated IPv4/IPv6 packet with ECN CE (`11`).
///
/// For IPv4, updates the header checksum incrementally per RFC 1624 using pure
/// addition/fold operations (zero multiply/divide).
#[inline]
pub fn try_mark_ce<H: MmioOps>(
    hal: &H,
    pkt_addr: u32,
    pkt_len: u32,
    allow_classic: bool,
) -> EcnResult {
    let loc = match locate_ip_header(hal, pkt_addr, pkt_len) {
        Some(l) => l,
        None => return EcnResult::NotEligible,
    };

    match loc {
        IpHeaderLoc::Ipv4 { ip_off } => {
            let tos_addr = pkt_addr.wrapping_add(ip_off + 1);
            let old_tos = hal.read8(tos_addr);
            let cp = EcnCodepoint::from_bits(old_tos);
            let res = match cp {
                EcnCodepoint::Ect1 => EcnResult::MarkedL4s,
                EcnCodepoint::Ect0 if allow_classic => EcnResult::MarkedClassic,
                EcnCodepoint::Ce => return EcnResult::AlreadyCe,
                _ => return EcnResult::NotEligible,
            };

            let new_tos = old_tos | 0x03;
            let delta = (new_tos - old_tos) as u32;
            hal.write8(tos_addr, new_tos);

            // Incremental RFC 1624 checksum update on big-endian IPv4 header checksum at +10..+11.
            let csum_hi_addr = pkt_addr.wrapping_add(ip_off + 10);
            let csum_lo_addr = pkt_addr.wrapping_add(ip_off + 11);
            let old_csum =
                ((hal.read8(csum_hi_addr) as u32) << 8) | (hal.read8(csum_lo_addr) as u32);
            let mut sum = (!old_csum & 0xFFFF).wrapping_add(delta);
            sum = (sum & 0xFFFF).wrapping_add(sum >> 16);
            sum = (sum & 0xFFFF).wrapping_add(sum >> 16);
            let new_csum = !sum & 0xFFFF;
            hal.write8(csum_hi_addr, (new_csum >> 8) as u8);
            hal.write8(csum_lo_addr, (new_csum & 0xFF) as u8);
            res
        }
        IpHeaderLoc::Ipv6 { ip_off } => {
            let b1_addr = pkt_addr.wrapping_add(ip_off + 1);
            let old_b1 = hal.read8(b1_addr);
            let cp = EcnCodepoint::from_bits(old_b1 >> 4);
            let res = match cp {
                EcnCodepoint::Ect1 => EcnResult::MarkedL4s,
                EcnCodepoint::Ect0 if allow_classic => EcnResult::MarkedClassic,
                EcnCodepoint::Ce => return EcnResult::AlreadyCe,
                _ => return EcnResult::NotEligible,
            };
            hal.write8(b1_addr, old_b1 | 0x30);
            res
        }
    }
}
