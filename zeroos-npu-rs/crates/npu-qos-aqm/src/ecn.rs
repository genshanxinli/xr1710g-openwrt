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
/// to locate and bounds-check an IPv4 or IPv6 header, returning `(EcnCodepoint, IpHeaderLoc)`
/// in a single pass.
///
/// Fast path (when `pkt_addr` is 4-byte aligned, standard for all 2 KiB Eagle RX/TX buffers):
/// reads EtherType (`+12..+13`) + IP version/IHL (`+14`) + TOS/TC (`+15`) in ONE uncached
/// `read32` (or TWO `read32`s with 1 VLAN tag), cutting 4–6 uncached `read8`s down to 1–2
/// `read32`s (~150–240 cycles saved per congested frame).
#[inline(never)]
fn parse_ip_and_ecn<H: MmioOps>(
    hal: &H,
    pkt_addr: u32,
    pkt_len: u32,
) -> Option<(EcnCodepoint, IpHeaderLoc)> {
    if pkt_addr == 0 || pkt_len < 34 {
        return None;
    }
    let pkt_addr = to_uncached_addr(pkt_addr);

    // Aligned fast path: `(pkt_addr & 3) == 0` guarantees `pkt_addr + 12 + 4*k` is 4-byte aligned.
    if (pkt_addr & 3) == 0 {
        let mut off = 12u32;
        let mut vlans = 0u8;
        let mut w = hal.read32(pkt_addr.wrapping_add(off));
        let mut ethertype = (((w & 0xFF) as u16) << 8) | (((w >> 8) & 0xFF) as u16);
        off += 2;

        while (ethertype == 0x8100 || ethertype == 0x88A8 || ethertype == 0x884C) && vlans < 8 {
            off += 2; // Skip 2 B TCI (now `off` is 4-byte aligned: 16, 20, ...)
            vlans += 1;
            if off + 4 > pkt_len {
                return None;
            }
            w = hal.read32(pkt_addr.wrapping_add(off));
            ethertype = (((w & 0xFF) as u16) << 8) | (((w >> 8) & 0xFF) as u16);
            off += 2;
        }

        // Standard IPv4/IPv6 without PPPoE: bytes +2 and +3 of `w` are already IP byte 0 & byte 1!
        if ethertype == 0x0800 {
            if off + 20 > pkt_len {
                return None;
            }
            let ver_ihl = ((w >> 16) & 0xFF) as u8;
            let ihl_bytes = ((ver_ihl & 0x0F) as u32) << 2;
            if (ver_ihl >> 4) != 4 || ihl_bytes < 20 || off.wrapping_add(ihl_bytes) > pkt_len {
                return None;
            }
            let tos = ((w >> 24) & 0xFF) as u8;
            return Some((EcnCodepoint::from_bits(tos), IpHeaderLoc::Ipv4 { ip_off: off }));
        }
        if ethertype == 0x86DD {
            if off + 40 > pkt_len {
                return None;
            }
            let ver_tc = ((w >> 16) & 0xFF) as u8;
            if (ver_tc >> 4) != 6 {
                return None;
            }
            let b1 = ((w >> 24) & 0xFF) as u8;
            return Some((
                EcnCodepoint::from_bits(b1 >> 4),
                IpHeaderLoc::Ipv6 { ip_off: off },
            ));
        }

        // PPPoE Session (`0x8864`): `off` is 4n+2, so `off + 6` is 4-byte aligned!
        // `read32(pkt_addr + off + 6)` reads PPP proto (`+6..+7`) + IP byte 0 (`+8`) + IP byte 1 (`+9`).
        if ethertype == 0x8864 {
            if off + 10 > pkt_len {
                return None;
            }
            let pw = hal.read32(pkt_addr.wrapping_add(off + 6));
            let ppp_proto = (((pw & 0xFF) as u16) << 8) | (((pw >> 8) & 0xFF) as u16);
            off += 8;
            if ppp_proto == 0x0021 {
                if off + 20 > pkt_len {
                    return None;
                }
                let ver_ihl = ((pw >> 16) & 0xFF) as u8;
                let ihl_bytes = ((ver_ihl & 0x0F) as u32) << 2;
                if (ver_ihl >> 4) != 4 || ihl_bytes < 20 || off.wrapping_add(ihl_bytes) > pkt_len {
                    return None;
                }
                let tos = ((pw >> 24) & 0xFF) as u8;
                return Some((EcnCodepoint::from_bits(tos), IpHeaderLoc::Ipv4 { ip_off: off }));
            }
            if ppp_proto == 0x0057 {
                if off + 40 > pkt_len {
                    return None;
                }
                let ver_tc = ((pw >> 16) & 0xFF) as u8;
                if (ver_tc >> 4) != 6 {
                    return None;
                }
                let b1 = ((pw >> 24) & 0xFF) as u8;
                return Some((
                    EcnCodepoint::from_bits(b1 >> 4),
                    IpHeaderLoc::Ipv6 { ip_off: off },
                ));
            }
        }
        return None;
    }

    // Unaligned fallback (`(pkt_addr & 3) != 0`): byte-wise safe parsing.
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
            off += 2;
            vlans += 1;
            continue;
        }
        break;
    }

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
        let tos = hal.read8(pkt_addr.wrapping_add(off + 1));
        return Some((EcnCodepoint::from_bits(tos), IpHeaderLoc::Ipv4 { ip_off: off }));
    }
    if ethertype == 0x86DD {
        if off + 40 > pkt_len {
            return None;
        }
        let ver_tc = hal.read8(pkt_addr.wrapping_add(off));
        if (ver_tc >> 4) != 6 {
            return None;
        }
        let b1 = hal.read8(pkt_addr.wrapping_add(off + 1));
        return Some((
            EcnCodepoint::from_bits(b1 >> 4),
            IpHeaderLoc::Ipv6 { ip_off: off },
        ));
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
    parse_ip_and_ecn(hal, pkt_addr, pkt_len)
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
            // When 4-byte aligned (standard `ip_off = 14, 18, 22, ...` on aligned buffer), read
            // both checksum bytes in a single uncached `read32`; CE writeback stays uncached `write8`.
            let csum_hi_addr = pkt_addr.wrapping_add(ip_off + 10);
            let csum_lo_addr = pkt_addr.wrapping_add(ip_off + 11);
            let old_csum = if (csum_hi_addr & 3) == 0 {
                let cw = hal.read32(csum_hi_addr);
                ((cw & 0xFF) << 8) | ((cw >> 8) & 0xFF)
            } else {
                ((hal.read8(csum_hi_addr) as u32) << 8) | (hal.read8(csum_lo_addr) as u32)
            };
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
    let (_, loc) = match parse_ip_and_ecn(hal, addr, pkt_len) {
        Some(v) => v,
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

    struct CountingHal {
        mem: RefCell<BTreeMap<u32, u8>>,
        r8: core::cell::Cell<u32>,
        r32: core::cell::Cell<u32>,
    }

    impl CountingHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                r8: core::cell::Cell::new(0),
                r32: core::cell::Cell::new(0),
            }
        }
        fn reset_counts(&self) {
            self.r8.set(0);
            self.r32.set(0);
        }
        fn put_bytes(&self, base: u32, bytes: &[u8]) {
            let mut m = self.mem.borrow_mut();
            for (i, &b) in bytes.iter().enumerate() {
                m.insert(base.wrapping_add(i as u32), b);
            }
        }
    }

    impl MmioOps for CountingHal {
        fn read8(&self, addr: u32) -> u8 {
            self.r8.set(self.r8.get() + 1);
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write8(&self, addr: u32, val: u8) {
            self.mem.borrow_mut().insert(addr, val);
        }
        fn read32(&self, addr: u32) -> u32 {
            assert_eq!(addr & 3, 0, "read32 must be 4-byte aligned");
            self.r32.set(self.r32.get() + 1);
            let m = self.mem.borrow();
            let b0 = *m.get(&addr).unwrap_or(&0) as u32;
            let b1 = *m.get(&(addr + 1)).unwrap_or(&0) as u32;
            let b2 = *m.get(&(addr + 2)).unwrap_or(&0) as u32;
            let b3 = *m.get(&(addr + 3)).unwrap_or(&0) as u32;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        }
        fn write32(&self, addr: u32, val: u32) {
            let mut m = self.mem.borrow_mut();
            m.insert(addr, val as u8);
            m.insert(addr + 1, (val >> 8) as u8);
            m.insert(addr + 2, (val >> 16) as u8);
            m.insert(addr + 3, (val >> 24) as u8);
        }
    }

    #[test]
    fn test_ecn_aligned_read32_fast_path_ipv4_ipv6_vlan_pppoe() {
        let hal = CountingHal::new();

        // 1. Aligned Ethernet + IPv4 (ECT1): exactly 1 read32, 0 read8.
        let mut pkt = [0u8; 64];
        pkt[12] = 0x08;
        pkt[13] = 0x00;
        pkt[14] = 0x45;
        pkt[15] = 0x01; // ECT1
        pkt[24] = 0xFF;
        pkt[25] = 0xFE; // checksum 0xFFFE
        hal.put_bytes(0x4420_0000, &pkt);
        hal.reset_counts();
        let (cp, loc) = classify_ecn_loc(&hal, 0x8420_0000, 64).unwrap();
        assert_eq!(cp, EcnCodepoint::Ect1);
        assert_eq!(loc, IpHeaderLoc::Ipv4 { ip_off: 14 });
        assert_eq!(hal.r32.get(), 1);
        assert_eq!(hal.r8.get(), 0);
        // Mark CE and check RFC 1624 checksum update.
        assert_eq!(try_mark_ce_at(&hal, 0x8420_0000, loc, false), EcnResult::MarkedL4s);
        assert_eq!(hal.mem.borrow()[&0x4420_000F], 0x03);
        assert_eq!(hal.mem.borrow()[&0x4420_0018], 0xFF);
        assert_eq!(hal.mem.borrow()[&0x4420_0019], 0xFC);

        // 2. Aligned Ethernet + IPv6 (ECT0 -> TC bits 0x02): 1 read32, 0 read8.
        let mut pkt6 = [0u8; 64];
        pkt6[12] = 0x86;
        pkt6[13] = 0xDD;
        pkt6[14] = 0x60;
        pkt6[15] = 0x20; // ECT0 in TC low 2 bits
        hal.put_bytes(0x4420_0100, &pkt6);
        hal.reset_counts();
        let (cp6, loc6) = classify_ecn_loc(&hal, 0x8420_0100, 64).unwrap();
        assert_eq!(cp6, EcnCodepoint::Ect0);
        assert_eq!(loc6, IpHeaderLoc::Ipv6 { ip_off: 14 });
        assert_eq!(hal.r32.get(), 1);
        assert_eq!(hal.r8.get(), 0);

        // 3. Aligned Ethernet + 1x 802.1Q VLAN + IPv4 (ECT1): 2 read32, 0 read8.
        let mut pkt_v = [0u8; 64];
        pkt_v[12] = 0x81;
        pkt_v[13] = 0x00;
        pkt_v[16] = 0x08;
        pkt_v[17] = 0x00;
        pkt_v[18] = 0x45;
        pkt_v[19] = 0x01;
        hal.put_bytes(0x4420_0200, &pkt_v);
        hal.reset_counts();
        let (cp_v, loc_v) = classify_ecn_loc(&hal, 0x8420_0200, 64).unwrap();
        assert_eq!(cp_v, EcnCodepoint::Ect1);
        assert_eq!(loc_v, IpHeaderLoc::Ipv4 { ip_off: 18 });
        assert_eq!(hal.r32.get(), 2);
        assert_eq!(hal.r8.get(), 0);

        // 4. Aligned Ethernet + PPPoE + IPv4 (CE): 2 read32, 0 read8.
        let mut pkt_p = [0u8; 64];
        pkt_p[12] = 0x88;
        pkt_p[13] = 0x64;
        pkt_p[20] = 0x00;
        pkt_p[21] = 0x21; // PPP IPv4
        pkt_p[22] = 0x45;
        pkt_p[23] = 0x03; // CE
        hal.put_bytes(0x4420_0300, &pkt_p);
        hal.reset_counts();
        let (cp_p, loc_p) = classify_ecn_loc(&hal, 0x8420_0300, 64).unwrap();
        assert_eq!(cp_p, EcnCodepoint::Ce);
        assert_eq!(loc_p, IpHeaderLoc::Ipv4 { ip_off: 22 });
        assert_eq!(hal.r32.get(), 2);
        assert_eq!(hal.r8.get(), 0);
    }

    #[test]
    fn test_ecn_unaligned_fallback_offsets_1_2_3() {
        let hal = CountingHal::new();
        let mut pkt = [0u8; 64];
        pkt[12] = 0x08;
        pkt[13] = 0x00;
        pkt[14] = 0x45;
        pkt[15] = 0x01; // ECT1
        pkt[24] = 0x10;
        pkt[25] = 0x20;

        for off in [1u32, 2, 3] {
            let base = 0x4420_1000u32 + (off * 0x100) + off;
            hal.put_bytes(base, &pkt);
            hal.reset_counts();
            let (cp, loc) = classify_ecn_loc(&hal, base, 64).unwrap();
            assert_eq!(cp, EcnCodepoint::Ect1);
            assert_eq!(loc, IpHeaderLoc::Ipv4 { ip_off: 14 });
            assert_eq!(hal.r32.get(), 0, "unaligned offset {off} must not call read32");
            assert_eq!(try_mark_ce_at(&hal, base, loc, false), EcnResult::MarkedL4s);
            assert_eq!(hal.mem.borrow()[&(base + 15)], 0x03);
            assert_eq!(hal.mem.borrow()[&(base + 25)], 0x1E);
        }
    }
}
