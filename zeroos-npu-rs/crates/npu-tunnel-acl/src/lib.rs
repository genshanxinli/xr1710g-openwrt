#![no_std]
#![forbid(unsafe_code)]

//! AN7581 Stage N2/N3 Tunnel Offload (Hart5/Hart7, Type 140, Bounded IP Frag),
//! FastTable 16 KiB SipHash ACL, and Hart7 TR-471 / RFC2544 Test Engine.
//!
//! 0 `unsafe`, 0 external dependencies (only `core` + workspace crates).

pub mod fasttab;
pub mod tr471;
pub mod tunnel;

#[cfg(test)]
mod tests {
    extern crate std;
    use core::cell::RefCell;
    use std::collections::BTreeMap;

    use npu_hal_iface::{regs, CacheOps, MmioOps};

    use crate::fasttab::{
        cmd_uncached_addr, FastTabError, FastTable, FT_CMD_MAGIC, FT_CMD_WIN_BASE,
        FT_C_BUCKET_FULL, FT_C_V4_ENTRIES, FT_DOM_ACL_SRC, FT_VERSION, FT_WAYS,
    };
    use crate::tunnel::{
        ipv4_hdr_checksum, plan_ch3_frag_v4, plan_ch3_frag_v6, FragKey, FragReasmTable, FragResult,
        TunFragErr, IPV6_NEXT_HDR_FRAG,
    };

    struct MockHal {
        mem: RefCell<BTreeMap<u32, u32>>,
    }
    impl MockHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
            }
        }
    }
    impl MmioOps for MockHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.mem.borrow_mut().insert(addr, val);
        }
    }
    impl CacheOps for MockHal {
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
        fn dcache_inv_range(&self, _addr: u32, _len: u32) {}
        fn fence_rw(&self) {}
    }

    #[test]
    fn test_rfc1624_incremental_csum_matches_full_recompute() {
        // Standard 20-byte IPv4 header with total_len = 1500, id = 0x1234, flags_frag = 0x0000
        let mut hdr = [
            0x45, 0x00, 0x05, 0xDC, // ver/ihl, tos, total_len=1500
            0x12, 0x34, 0x00, 0x00, // id, flags_frag=0
            0x40, 0x11, 0x00, 0x00, // ttl=64, proto=UDP, csum=0
            0xC0, 0xA8, 0x01, 0x01, // src 192.168.1.1
            0x08, 0x08, 0x08, 0x08, // dst 8.8.8.8
        ];
        let orig_csum = ipv4_hdr_checksum(&hdr).expect("valid 20B hdr");
        hdr[10] = (orig_csum >> 8) as u8;
        hdr[11] = (orig_csum & 0xFF) as u8;
        assert_eq!(ipv4_hdr_checksum(&hdr), Some(0));

        // Fragment to MTU = 576 => max_payload = (576 - 20) & !7 = 552 B => 3 frags (552, 552, 376)
        let plan = plan_ch3_frag_v4(20, 1500, 0x0000, orig_csum, 576).expect("frag plan ok");
        assert_eq!(plan.frag_count, 3);
        let mut covered = 0u16;
        for i in 0..plan.frag_count as usize {
            let seg = plan.segs[i];
            assert_eq!(seg.payload_offset, covered);
            covered += seg.payload_len;
            assert_eq!(seg.patch_count, 3);
            let mut frag_hdr = hdr;
            for p in 0..seg.patch_count as usize {
                let patch = seg.patches[p];
                let off = patch.offset as usize;
                let len = patch.len as usize;
                frag_hdr[off..off + len].copy_from_slice(&patch.data[..len]);
            }
            // RFC 1624 incremental checksum must yield exact 0 verification over the patched IPv4 header!
            assert_eq!(ipv4_hdr_checksum(&frag_hdr), Some(0));
        }
        assert_eq!(covered, 1480);
    }

    #[test]
    fn test_ch3_frag_v4_and_v6_malformed_and_mtu_underflow_guards() {
        // IPv4 malformed IHL / length / DF / MTU / offset overflow
        assert_eq!(plan_ch3_frag_v4(16, 100, 0, 0, 64), Err(TunFragErr::InvalidHeader));
        assert_eq!(plan_ch3_frag_v4(22, 100, 0, 0, 64), Err(TunFragErr::InvalidHeader));
        assert_eq!(plan_ch3_frag_v4(64, 100, 0, 0, 64), Err(TunFragErr::InvalidHeader));
        assert_eq!(plan_ch3_frag_v4(20, 12, 0, 0, 64), Err(TunFragErr::MalformedLength));
        assert_eq!(plan_ch3_frag_v4(20, 1500, 0x4000, 0, 576), Err(TunFragErr::DontFragmentSet));
        assert_eq!(plan_ch3_frag_v4(20, 1500, 0x8000, 0, 576), Err(TunFragErr::InvalidHeader));
        assert_eq!(plan_ch3_frag_v4(20, 100, 0, 0, 24), Err(TunFragErr::MtuTooSmall));
        // Absolute end offset > 65535 (base 0x1FFE * 8 = 65520, + 24 payload = 65544 > 65535)
        assert_eq!(plan_ch3_frag_v4(20, 44, 0x1FFE, 0, 64), Err(TunFragErr::OffsetOverflow));
        assert_eq!(plan_ch3_frag_v4(20, 100, 0x1FFE, 0, 44), Err(TunFragErr::OffsetOverflow));

        // IPv6 ClankerNPU MTU underflow regression guard: mtu <= 55 must return MtuTooSmall (never wrap!)
        for bad_mtu in [0u16, 40, 44, 48, 52, 55] {
            assert_eq!(
                plan_ch3_frag_v6(128, 17, 0xAABB_CCDD, bad_mtu),
                Err(TunFragErr::MtuTooSmall)
            );
        }

        // Valid IPv6 fragmentation + byte-level wire reconstruction verifying 8B Frag Ext Header insertion
        // does NOT overwrite payload bytes!
        let mut base_v6_hdr = [0u8; 40];
        base_v6_hdr[0] = 0x60; // version 6
        base_v6_hdr[4] = 0x00;
        base_v6_hdr[5] = 120;  // payload_len = 120
        base_v6_hdr[6] = 17;   // next_hdr = UDP
        let mut orig_payload = [0u8; 120];
        for i in 0..120usize {
            orig_payload[i] = (i as u8).wrapping_mul(7).wrapping_add(3);
        }

        let v6 = plan_ch3_frag_v6(120, 17, 0x1122_3344, 96).expect("v6 frag plan ok");
        assert_eq!(v6.frag_count, 3);
        let mut reconstructed_payload = std::vec::Vec::new();
        for i in 0..v6.frag_count as usize {
            let seg = v6.segs[i];
            assert_eq!(seg.patch_count, 2);
            assert_eq!(seg.insert_offset, 40);
            assert_eq!(seg.insert_len, 8);
            let mut hdr = base_v6_hdr;
            for p in 0..seg.patch_count as usize {
                let patch = seg.patches[p];
                let o = patch.offset as usize;
                let l = patch.len as usize;
                hdr[o..o + l].copy_from_slice(&patch.data[..l]);
            }
            assert_eq!(hdr[6], IPV6_NEXT_HDR_FRAG);
            let wire_plen = ((hdr[4] as u16) << 8) | (hdr[5] as u16);
            assert_eq!(wire_plen, seg.payload_len + 8);
            assert_eq!(seg.insert_data[0], 17); // orig next_hdr
            assert_eq!(seg.insert_data[3] & 1, if i + 1 == v6.frag_count as usize { 0 } else { 1 });
            let p_off = seg.payload_offset as usize;
            let p_len = seg.payload_len as usize;
            reconstructed_payload.extend_from_slice(&orig_payload[p_off..p_off + p_len]);
        }
        assert_eq!(reconstructed_payload.as_slice(), &orig_payload[..]);

        // IPv6 32-bit frag ID isolation: two datagrams sharing low 16 bits must NOT merge!
        let mut tbl = FragReasmTable::new(100);
        let k6 = FragKey { src_ip: 1, dst_ip: 2, ip_id: 0x1234, proto: 17, family: 6 };
        assert_eq!(tbl.insert_frag_v6(k6, 0x0001_1234, 0, 16, true, 0x8404_0000, 1), FragResult::Pending);
        assert_eq!(tbl.insert_frag_v6(k6, 0x0002_1234, 16, 16, false, 0x8404_0040, 1), FragResult::Pending);
        assert_eq!(tbl.stats.active_slots, 2);
        assert_eq!(
            tbl.insert_frag_v6(k6, 0x0001_1234, 16, 16, false, 0x8404_0080, 2),
            FragResult::Reassembled { total_len: 32, part_count: 2 }
        );
    }

    #[test]
    fn test_frag_reasm_malformed_alignment_and_duplicate_last_reject() {
        let mut tbl = FragReasmTable::new(100);
        let bad_fam = FragKey { src_ip: 1, dst_ip: 2, ip_id: 1, proto: 17, family: 5 };
        assert_eq!(tbl.insert_frag(bad_fam, 0, 16, false, 0x8404_0000, 1), FragResult::Dropped);

        let k = FragKey { src_ip: 1, dst_ip: 2, ip_id: 9, proto: 17, family: 4 };
        // Non-8B offset & non-8B non-last length rejected
        assert_eq!(tbl.insert_frag(k, 4, 16, true, 0x8404_0000, 1), FragResult::Dropped);
        assert_eq!(tbl.insert_frag(k, 0, 12, true, 0x8404_0000, 1), FragResult::Dropped);

        // Valid last fragment at offset 32..48
        assert_eq!(tbl.insert_frag(k, 32, 16, false, 0x8404_0000, 2), FragResult::Pending);
        // Duplicate last fragment rejected
        assert_eq!(tbl.insert_frag(k, 16, 16, false, 0x8404_0040, 2), FragResult::Dropped);
        // Fragment past total_len (48) rejected
        assert_eq!(tbl.insert_frag(k, 48, 16, true, 0x8404_0080, 2), FragResult::Dropped);
        assert_eq!(tbl.stats.malformed_drops, 5);
    }

    #[test]
    fn test_fasttab_4way_collision_bucket_full_and_invalid_cmd_reject() {
        let mut ft = FastTable::new();
        // Fill 4 ways of a single IPv4 bucket by probing distinct /32 addresses until
        // FT_C_BUCKET_FULL triggers (guaranteed within a few hundred probes for 302 buckets).
        let mut bucket_full_seen = false;
        let mut ip = 0x0A00_0001u32;
        while ip < 0x0A00_4000 {
            match ft.insert(FT_DOM_ACL_SRC, 4, &[ip, 0, 0, 0], 32) {
                Ok(_) => {}
                Err(FastTabError::NoSpc) => {
                    bucket_full_seen = true;
                    break;
                }
                Err(e) => panic!("unexpected error: {:?}", e),
            }
            ip += 1;
        }
        assert!(bucket_full_seen, "4-way bucket saturation must trigger NoSpc");
        assert!(ft.counter(FT_C_BUCKET_FULL) >= 1);
        assert!(ft.counter(FT_C_V4_ENTRIES) >= FT_WAYS as u32);

        // Reject unsupported opcode via MIB doorbell (seq=7) inside FT_CMD_WIN.
        let hal = MockHal::new();
        ft.init(&hal, &hal);
        let cmd_phys = FT_CMD_WIN_BASE + 0x40;
        let uaddr = cmd_uncached_addr(cmd_phys);
        hal.write32(uaddr + 0x00, FT_CMD_MAGIC);
        hal.write32(uaddr + 0x04, (99u32 << 16) | (FT_VERSION as u32)); // unknown opcode 99
        hal.write32(uaddr + 0x08, 7); // seq=7
        hal.write32(regs::NPU_MIB_FT_CMD_PHYS, cmd_phys);
        hal.write32(regs::NPU_MIB_FT_DOORBELL, 7);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Err(FastTabError::Unsup)));
        assert_eq!(hal.read32(uaddr + 0x0C), FastTabError::Unsup.to_wire_status());
        assert_eq!(hal.read32(regs::NPU_MIB_FT_ACK), 7);
    }

    #[test]
    fn test_tr471_page_offsets_and_seqlock_publish() {
        use core::cell::Cell;
        use npu_hal_iface::{CycleCounter, HartInfo};
        use crate::tr471::{Tr471Cmd, Tr471Config, Tr471Engine, Tr471State};

        struct Hart7Hal {
            mem: RefCell<BTreeMap<u32, u32>>,
            cycles: Cell<u32>,
        }
        impl MmioOps for Hart7Hal {
            fn read32(&self, addr: u32) -> u32 {
                *self.mem.borrow().get(&addr).unwrap_or(&0)
            }
            fn write32(&self, addr: u32, val: u32) {
                self.mem.borrow_mut().insert(addr, val);
            }
        }
        impl CacheOps for Hart7Hal {
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
            fn dcache_inv_range(&self, _addr: u32, _len: u32) {}
            fn fence_rw(&self) {}
        }
        impl CycleCounter for Hart7Hal {
            fn mcycle(&self) -> u32 {
                self.cycles.get()
            }
            fn cpu_clock_mhz(&self) -> u32 {
                1
            }
        }
        impl HartInfo for Hart7Hal {
            fn hart_id(&self) -> u8 {
                7
            }
        }

        let hal = Hart7Hal {
            mem: RefCell::new(BTreeMap::new()),
            cycles: Cell::new(1000),
        };
        let mut tr = Tr471Engine::new();
        assert!(tr.init_page(&hal));
        let mut cfg = Tr471Config::DEFAULT_RFC2544;
        cfg.count = 2;
        cfg.burst = 2;
        assert_eq!(tr.handle_command(&hal, 1, Tr471Cmd::Start, Some(cfg)), crate::tr471::Tr471Err::None);
        let tx = tr.poll(&hal);
        assert_eq!(tx, 2);
        hal.cycles.set(1050);
        assert!(tr.rx_hook(&hal, true, cfg.test_id, 1, cfg.frame_len));
        assert!(tr.rx_hook(&hal, true, cfg.test_id, 2, cfg.frame_len));
        let _ = tr.poll(&hal);
        assert_eq!(tr.state, Tr471State::Done);

        let base = regs::TR471_BASE - regs::NPU_ADDR_MASK;
        // Seqlock epoch must be even and non-zero.
        let epoch = hal.read32(base + 0x01C);
        assert!(epoch > 0 && (epoch & 1) == 0);
        // Exact `ClankerNPU/npu_tr471.c` offsets:
        assert_eq!(hal.read32(base + 0x048), 2);     // cfg.count
        assert_eq!(hal.read32(base + 0x0C0), 2);     // tx_submitted lo
        assert_eq!(hal.read32(base + 0x0D8), 2);     // rx_matched lo
        assert_eq!(hal.read32(base + 0x118), 0);     // frame_loss_ppm
        assert_eq!(hal.read32(base + 0x11C), 0);     // cap_hw_ts
        assert_eq!(hal.read32(base + 0x120), 256);   // tx_bytes lo (2 * 128)
        assert_eq!(hal.read32(base + 0x128), 256);   // rx_bytes lo (2 * 128)
        // Histogram sum at 0x1C0..0x240 must equal 2 matched frames.
        let mut hsum = 0u64;
        for b in 0..16u32 {
            let lo = hal.read32(base + 0x1C0 + b * 8) as u64;
            let hi = hal.read32(base + 0x1C0 + b * 8 + 4) as u64;
            hsum += lo | (hi << 32);
        }
        assert_eq!(hsum, 2);

        // Now verify host-driven `cmd_gen != ack_gen` polling + Bridge egress + template bounds!
        let mut tr2 = Tr471Engine::new();
        let hal2 = Hart7Hal {
            mem: RefCell::new(BTreeMap::new()),
            cycles: Cell::new(2000),
        };
        assert!(tr2.init_page(&hal2));

        // 1. Template DMA bounds must reject NPU private firmware/stacks, control pages, MMIO, wraparound.
        for bad_addr in [
            0u32,
            0x1EC1_0000,
            0x3E80_0000,
            0x8400_0000,
            0x4400_0000,
            0x840F_FF80,
            0x8410_0000,
            0x4410_0000,
            0x6410_0000,
            0xA410_0000,
            0x8411_FF00,
            0x8412_0000,
            0x6412_0000,
            0xA412_0000,
            0x8413_FF00,
            0x8418_0000,
            0x441A_4000,
            0xBFFF_FF80,
            0xC000_0000,
        ] {
            let mut bad_cfg = Tr471Config::DEFAULT_RFC2544;
            bad_cfg.tmpl_addr = bad_addr;
            assert_eq!(
                tr2.validate_cfg(&bad_cfg, 800),
                Err(crate::tr471::Tr471Err::BadTemplate),
                "bad tmpl_addr 0x{:08x} must be rejected",
                bad_addr
            );
        }

        // 2. Host writes config + Start command + cmd_gen=5 to shared page; poll_bridge_egress picks it up!
        hal2.write32(base + 0x040, crate::tr471::TR471_MODE_RFC2544);
        hal2.write32(base + 0x044, 128); // frame_len
        hal2.write32(base + 0x048, 2);   // count
        hal2.write32(base + 0x04C, 10_000); // rate_pps
        hal2.write32(base + 0x054, 2);   // burst
        hal2.write32(base + 0x058, 42);  // test_id
        hal2.write32(base + 0x05C, 2);   // channel=2
        hal2.write32(base + 0x060, crate::tr471::TR471_DEFAULT_TMPL_ADDR); // valid DP_Arena S2 template
        hal2.write32(base + 0x064, 256); // tmpl_len
        hal2.write32(base + 0x068, 20);  // seq_off
        hal2.write32(base + 0x080, 100); // timeout_ms
        hal2.write32(base + 0x020, Tr471Cmd::Start as u32);
        hal2.write32(base + 0x014, 5);   // cmd_gen=5

        // First poll with 0 bridge credits -> backpressure recorded, 0 frames sent, ack_gen == 5!
        let sent_bp = tr2.poll_bridge_egress(&hal2);
        assert_eq!(sent_bp, 0);
        assert_eq!(hal2.read32(base + 0x018), 5); // ack_gen
        assert_eq!(tr2.state, Tr471State::Running);
        assert_eq!(tr2.results.tx_backpressure, 1);

        // Grant credits on channel 2, advance cycles, and poll again -> submits 2 frames to Bridge egress!
        hal2.write32(regs::BRIDGE_CH_CREDIT_BASE + 2 * 4, 8 << 8);
        hal2.cycles.set(4000);
        let sent_ok = tr2.poll_bridge_egress(&hal2);
        assert_eq!(sent_ok, 2);
        let eg_base = regs::BRIDGE_CH_EGRESS_BASE + 2 * 32;
        assert_eq!(hal2.read32(eg_base + 0x00), crate::tr471::TR471_DEFAULT_TMPL_ADDR & 0x1FFF_FFFF);
        assert_eq!(hal2.read32(eg_base + 0x04), 128 << 16);
        assert_eq!(
            hal2.read32(eg_base + 0x08),
            crate::tr471::TR471_SEG_FIRST | crate::tr471::TR471_SEG_LAST | 2
        );
        assert_eq!(
            hal2.read32(eg_base + 0x0C),
            crate::tr471::tr471_patch_word(20, 0)
        );
        assert_eq!(
            hal2.read32(eg_base + 0x10),
            crate::tr471::tr471_patch_word(22, 2)
        );
    }
}
