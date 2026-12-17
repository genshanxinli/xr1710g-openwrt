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

/// Normalize a cached DRAM address (`0x8000_0000..0xC000_0000`) to its AN7581 NPU
/// uncached DRAM alias (`0x4000_0000..0x8000_0000`) so packet header reads/writes
/// bypass the NPU D-cache without requiring `0xFC2` cache ops.
#[inline(always)]
pub const fn to_uncached_addr(addr: u32) -> u32 {
    if addr >= 0x8000_0000 && addr < 0xC000_0000 {
        addr - 0x4000_0000
    } else {
        addr
    }
}

/// Parsed IPv4/IPv6 header offset within an Ethernet/VLAN/PPPoE frame.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum IpHeaderLoc {
    Ipv4 { ip_off: u32 },
    Ipv6 { ip_off: u32 },
}

/// Parse Ethernet + stacked VLAN tags (`0x8100`/`0x88A8`/`0x884C`) + PPPoE (`0x8864`)
/// to locate and bounds-check an IPv4 or IPv6 header (`npu_aqm.c`: `aqm_ip_parse`).
#[inline(never)]
fn locate_ip_header<H: MmioOps>(hal: &H, pkt_addr: u32, pkt_len: u32) -> Option<IpHeaderLoc> {
    if pkt_addr == 0 || pkt_len < 34 {
        return None;
    }
    let pkt_addr = to_uncached_addr(pkt_addr);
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

/// Inspect the IPv4/IPv6 ECN codepoint and return the parsed [`IpHeaderLoc`] so callers
/// can pass it directly to [`try_mark_ce_at`] without re-parsing Ethernet/VLAN/PPPoE headers.
#[inline(never)]
pub fn classify_ecn_loc<H: MmioOps>(
    hal: &H,
    pkt_addr: u32,
    pkt_len: u32,
) -> Option<(EcnCodepoint, IpHeaderLoc)> {
    let addr = to_uncached_addr(pkt_addr);
    let loc = locate_ip_header(hal, addr, pkt_len)?;
    let cp = match loc {
        IpHeaderLoc::Ipv4 { ip_off } => {
            let tos = hal.read8(addr.wrapping_add(ip_off + 1));
            EcnCodepoint::from_bits(tos)
        }
        IpHeaderLoc::Ipv6 { ip_off } => {
            let b1 = hal.read8(addr.wrapping_add(ip_off + 1));
            EcnCodepoint::from_bits(b1 >> 4)
        }
    };
    Some((cp, loc))
}

/// Inspect the IPv4/IPv6 ECN codepoint of an Ethernet frame without mutating memory.
#[inline]
pub fn classify_ecn<H: MmioOps>(hal: &H, pkt_addr: u32, pkt_len: u32) -> Option<EcnCodepoint> {
    classify_ecn_loc(hal, pkt_addr, pkt_len).map(|(cp, _)| cp)
}

/// Mark an already-located IPv4/IPv6 header with ECN CE (`11`) via the uncached DRAM alias.
///
/// For IPv4, updates the header checksum incrementally per RFC 1624 using pure
/// addition/fold operations (zero multiply/divide).
#[inline(never)]
pub fn try_mark_ce_at<H: MmioOps>(
    hal: &H,
    pkt_addr: u32,
    loc: IpHeaderLoc,
    allow_classic: bool,
) -> EcnResult {
    let pkt_addr = to_uncached_addr(pkt_addr);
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
    let addr = to_uncached_addr(pkt_addr);
    let loc = match locate_ip_header(hal, addr, pkt_len) {
        Some(l) => l,
        None => return EcnResult::NotEligible,
    };
    try_mark_ce_at(hal, addr, loc, allow_classic)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    struct MemHal(RefCell<BTreeMap<u32, u8>>);
    impl MmioOps for MemHal {
        fn read8(&self, addr: u32) -> u8 {
            *self.0.borrow().get(&addr).unwrap_or(&0)
        }
        fn write8(&self, addr: u32, val: u8) {
            self.0.borrow_mut().insert(addr, val);
        }
        fn read32(&self, addr: u32) -> u32 {
            let b0 = self.read8(addr) as u32;
            let b1 = self.read8(addr + 1) as u32;
            let b2 = self.read8(addr + 2) as u32;
            let b3 = self.read8(addr + 3) as u32;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.write8(addr, val as u8);
            self.write8(addr + 1, (val >> 8) as u8);
            self.write8(addr + 2, (val >> 16) as u8);
            self.write8(addr + 3, (val >> 24) as u8);
        }
    }

    #[test]
    fn test_ecn_uncached_alias_normalization_and_single_parse_mark() {
        assert_eq!(to_uncached_addr(0x8420_0000), 0x4420_0000);
        assert_eq!(to_uncached_addr(0x4420_0000), 0x4420_0000);
        assert_eq!(to_uncached_addr(0x0000_1000), 0x0000_1000);

        let hal = MemHal(RefCell::new(BTreeMap::new()));
        // Populate Ethernet + IPv4 (ECT1, tos=0x01) ONLY at uncached alias 0x4420_0000.
        let ubase = 0x4420_0000u32;
        hal.write8(ubase + 12, 0x08);
        hal.write8(ubase + 13, 0x00);
        hal.write8(ubase + 14, 0x45); // IPv4, IHL=5
        hal.write8(ubase + 15, 0x01); // ECT(1)
        hal.write8(ubase + 24, 0x12);
        hal.write8(ubase + 25, 0x34);

        // Pass cached DRAM address 0x8420_0000: must normalize to 0x4420_0000 automatically.
        let (cp, loc) = classify_ecn_loc(&hal, 0x8420_0000, 64).expect("must parse via uncached alias");
        assert_eq!(cp, EcnCodepoint::Ect1);
        assert_eq!(loc, IpHeaderLoc::Ipv4 { ip_off: 14 });
        assert_eq!(try_mark_ce_at(&hal, 0x8420_0000, loc, false), EcnResult::MarkedL4s);
        assert_eq!(hal.read8(ubase + 15), 0x03); // CE written to uncached alias
        assert_eq!(hal.read8(ubase + 25), 0x32); // RFC 1624 delta +2 -> checksum -2
    }
}
