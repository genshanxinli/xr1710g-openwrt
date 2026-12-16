// SPDX-License-Identifier: GPL-2.0-only
//! Host unit tests (Gate K2-G1) importing synced frozen `npu-abi-spec` + `ctl_core`.
#![forbid(unsafe_code)]

#[path = "../../src/abi_spec/crc32.rs"]
pub mod crc32;
#[path = "../../src/abi_spec/ctl.rs"]
pub mod ctl;
#[path = "../../src/abi_spec/mib.rs"]
pub mod mib;
#[path = "../../src/ctl_core.rs"]
pub mod ctl_core;

#[cfg(test)]
mod tests {
    use core::mem::size_of;
    use crate::crc32::crc32_ieee;
    use crate::ctl::*;
    use crate::ctl_core::*;
    use crate::mib::{MIB_READ_MASK, MIB_WRITE_MASK};

    #[test]
    fn k2_g1_a4_single_source_byte_parity_with_n0() {
        for f in ["crc32.rs", "ctl.rs", "mib.rs"] {
            let k2 = std::fs::read(format!("../src/abi_spec/{f}")).unwrap();
            let n0 = std::fs::read(format!("../../../../zeroos-npu-rs/crates/npu-abi-spec/src/{f}")).unwrap();
            assert_eq!(k2, n0, "A4 drift in {f}");
        }
    }

    #[test]
    fn k2_g1_frozen_abi_layout_and_constants() {
        assert_eq!((NPU_CTL_MAGIC, CTL_HDR_MAGIC, CTL_ABI_VERSION_V1), (b'N' as u32, 0x5852_4E50, 1));
        assert_eq!((MIB_READ_MASK, MIB_WRITE_MASK), (0x3F13_A000, 0x004C_A000));
        assert_eq!(size_of::<CtlHeader>(), 20);
        assert_eq!(size_of::<CtlMibReq>(), 28);
        assert_eq!(size_of::<CtlDramReq>(), 36);
        assert_eq!(size_of::<CtlInfoRsp>(), 36);
        assert_eq!(size_of::<CtlSendMsgReq>(), 288);
        assert_eq!(RoWindow::NdbgRo.bounds(), (0x3E90_6800, 0x1000));
        assert_eq!(WrWindow::FastTableCmd.bounds(), (0x8414_0000, 0x40000, 64));
        assert_eq!(WrWindow::AotSlot.bounds(), (0x8418_0000, 0x20000, 64));
        assert_eq!(WrWindow::DpArenaV2.bounds(), (0x8404_0000, 0x100000, 64));
    }

    #[test]
    fn k2_g1_crc32_ieee_known_vectors() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        assert_eq!(CtlHeader::new(0, 7, &[0x11, 0x22, 0x33, 0x44]).crc32, 0x366F_AAC5);
    }

    #[test]
    fn k2_g1_mib_read_write_whitelist_blacklist_and_mib30_reject() {
        let rd = [13u32, 15, 16, 17, 20, 24, 25, 26, 27, 28, 29];
        let wr = [13u32, 15, 18, 19, 22];
        for idx in 0..32u32 {
            let val = if idx == 13 { 0xA501_0001 } else { 0x1234_5678 };
            if idx == 30 {
                assert_eq!(validate_mib_read(30), Err(CoreError::NotSupported));
                assert_eq!(validate_mib_write(30, val), Err(CoreError::NotSupported));
            } else {
                assert_eq!(validate_mib_read(idx).is_ok(), rd.contains(&idx));
                assert_eq!(validate_mib_write(idx, val).is_ok(), wr.contains(&idx));
            }
        }
        assert_eq!(validate_mib_read(32), Err(CoreError::AccessDenied));
        assert_eq!(validate_mib_write(32, 0), Err(CoreError::AccessDenied));
    }

    #[test]
    fn k2_g1_mib13_magic_reserved_and_flags() {
        assert_eq!(validate_mib_write(13, 0xA500_0000), Ok(()));
        assert_eq!(validate_mib_write(13, 0xA5FF_003F), Ok(()));
        assert_eq!(validate_mib_write(13, 0x0000_0001), Err(CoreError::InvalidArg));
        assert_eq!(validate_mib_write(13, 0x5A01_0001), Err(CoreError::InvalidArg));
        for bit in 6..16u32 {
            assert_eq!(validate_mib_write(13, 0xA501_0001u32 | (1u32 << bit)), Err(CoreError::InvalidArg));
        }
    }

    #[test]
    fn k2_g1_header_crc_version_generation_and_payload_bounds() {
        let p = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let gen0 = CtlHeader::new(0, 0, &p);
        assert_eq!(validate_header(&gen0, &p, 64), Ok(()));
        assert_eq!(decode_header(&encode_header(&gen0)), gen0);
        let mut bad = gen0;
        bad.magic = 0xDEAD_BEEF;
        assert_eq!(validate_header(&bad, &p, 64), Err(CoreError::InvalidArg));
        let mut bad_crc = gen0;
        bad_crc.crc32 ^= 1;
        assert_eq!(validate_header(&bad_crc, &p, 64), Err(CoreError::BadCrc));
        let mut v2 = gen0;
        v2.version = 2;
        assert_eq!(validate_header(&v2, &p, 64), Err(CoreError::NotSupported));
        let mut big = gen0;
        big.payload_len = 65;
        assert_eq!(validate_header(&big, &p, 64), Err(CoreError::PayloadTooLarge));
    }

    #[test]
    fn k2_g1_mbox_and_ioctl_bounds() {
        assert_eq!(validate_mbox_req(1, 0), Ok(()));
        assert_eq!(validate_mbox_req(CTL_MBOX_MAX_PAYLOAD as u32, 256), Ok(()));
        assert_eq!(validate_mbox_req(0, 0), Err(CoreError::InvalidArg));
        assert_eq!(validate_mbox_req(257, 0), Err(CoreError::PayloadTooLarge));
        assert_eq!(validate_mbox_req(32, 33), Err(CoreError::InvalidArg));
        assert_eq!(validate_ioctl_nr(0x01), Ok(CtlCmd::GetMib));
        assert_eq!(validate_ioctl_nr(0x06), Ok(CtlCmd::GetInfo));
        assert_eq!(validate_ioctl_nr(0x07), Err(CoreError::InvalidIoctl));
        assert!(is_write_cmd(CtlCmd::SetMib) && is_write_cmd(CtlCmd::SendMsg) && is_write_cmd(CtlCmd::DramWrite));
        assert!(!is_write_cmd(CtlCmd::GetMib) && !is_write_cmd(CtlCmd::DramRead) && !is_write_cmd(CtlCmd::GetInfo));
    }

    #[test]
    fn k2_g1_dram_ro_wr_alignment_and_text_protection() {
        assert_eq!(validate_dram_read(0, 0x3000, 0x1000), Ok(RoWindow::TlmRing));
        assert_eq!(validate_dram_read(0, 0x3001, 0x1000), Err(CoreError::OutOfRange));
        assert_eq!(validate_dram_read(3, 0, 0x1000), Ok(RoWindow::NdbgRo));
        assert_eq!(validate_dram_read(0, 0, (CTL_DRAM_MAX_CHUNK + 1) as u32), Err(CoreError::PayloadTooLarge));
        for id in 0..3u32 {
            let (base, size, align) = WrWindow::from_u32(id).unwrap().bounds();
            assert!(base >= FW_FORBIDDEN_END && base + size <= 0x8420_0000 && align == 64);
        }
        assert_eq!(validate_dram_write(0, 0x3F000, 4096, false), Ok(WrWindow::FastTableCmd));
        assert_eq!(validate_dram_write(0, 0x3FC00, 1088, false), Err(CoreError::OutOfRange));
        assert_eq!(validate_dram_write(0, 4, 64, false), Err(CoreError::InvalidArg));
        assert_eq!(validate_dram_write(1, 0x1F000, 4096, false), Ok(WrWindow::AotSlot));
        assert_eq!(validate_dram_write(1, 32, 64, false), Err(CoreError::InvalidArg));
        assert_eq!(validate_dram_write(1, 0, 32, false), Err(CoreError::InvalidArg));
        assert_eq!(validate_dram_write(2, 0, 64, false), Err(CoreError::NotSupported));
        assert_eq!(validate_dram_write(2, 0, 64, true), Ok(WrWindow::DpArenaV2));
    }
}
