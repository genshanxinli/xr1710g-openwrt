use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;

use crate::abi::{
    RoDramWindow, WrDramWindow, IOCTL_DRAM_READ, IOCTL_DRAM_WRITE, IOCTL_GET_INFO, IOCTL_GET_MIB,
    IOCTL_SEND_MSG, IOCTL_SET_MIB,
};
use crate::ctl::{CtlCmd, CtlHeader, CTL_DRAM_MAX_CHUNK, CTL_MBOX_MAX_PAYLOAD, NPU_CTL_MAGIC};
use crate::ctl_core::{
    encode_header, CoreError, CTL_DRAM_REQ_SIZE, CTL_INFO_RSP_SIZE, CTL_MIB_REQ_SIZE,
    CTL_SEND_MSG_REQ_SIZE,
};
use crate::mib::{MIB_READ_MASK, MIB_WRITE_MASK};
use crate::transport::{DeviceTransport, NpuTransport};
use crate::{ioc_nr, ioc_size, ioc_type, VirtualK2Kernel, CTL_CAPABILITIES_V1};

fn run_with_k2<F, R>(k2: Rc<RefCell<VirtualK2Kernel>>, f: F) -> R
where
    F: FnOnce(&mut DeviceTransport) -> R,
{
    let k2_cb = Rc::clone(&k2);
    xr_sys::with_ioctl_handler(
        move |req_code, buf| {
            k2_cb
                .borrow_mut()
                .dispatch_ioctl(req_code, buf)
                .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("K2 CoreError::{e:?}")))
        },
        || {
            // `/dev/null` is present on every Linux host and needs no privileges.
            let mut dev = DeviceTransport::new(Some("/dev/null"), 0);
            f(&mut dev)
        },
    )
}

#[test]
fn e2e_a4_u1_k2_n0_abi_parity() {
    assert_eq!(ioc_type(IOCTL_GET_MIB), NPU_CTL_MAGIC);
    assert_eq!(ioc_nr(IOCTL_GET_MIB), CtlCmd::GetMib as u32);
    assert_eq!(ioc_size(IOCTL_GET_MIB), CTL_MIB_REQ_SIZE);

    assert_eq!(ioc_nr(IOCTL_SET_MIB), CtlCmd::SetMib as u32);
    assert_eq!(ioc_size(IOCTL_SET_MIB), CTL_MIB_REQ_SIZE);

    assert_eq!(ioc_nr(IOCTL_SEND_MSG), CtlCmd::SendMsg as u32);
    assert_eq!(ioc_size(IOCTL_SEND_MSG), CTL_SEND_MSG_REQ_SIZE);

    assert_eq!(ioc_nr(IOCTL_DRAM_READ), CtlCmd::DramRead as u32);
    assert_eq!(ioc_size(IOCTL_DRAM_READ), CTL_DRAM_REQ_SIZE);

    assert_eq!(ioc_nr(IOCTL_DRAM_WRITE), CtlCmd::DramWrite as u32);
    assert_eq!(ioc_size(IOCTL_DRAM_WRITE), CTL_DRAM_REQ_SIZE);

    assert_eq!(ioc_nr(IOCTL_GET_INFO), CtlCmd::GetInfo as u32);
    assert_eq!(ioc_size(IOCTL_GET_INFO), CTL_INFO_RSP_SIZE);

    // Golden CRC32 vector parity across U1 and N0
    let payload = [0x11u8, 0x22, 0x33, 0x44];
    let u1_hdr = crate::abi::CtlHeader::new(0, 7, &payload);
    let n0_hdr = CtlHeader::new(0, 7, &payload);
    assert_eq!(u1_hdr.crc32, 0x366F_AAC5);
    assert_eq!(n0_hdr.crc32, 0x366F_AAC5);
    assert_eq!(u1_hdr.to_le_bytes(), encode_header(&n0_hdr));

    // MIB masks parity
    assert_eq!(crate::abi::MIB_READ_MASK, MIB_READ_MASK);
    assert_eq!(crate::abi::MIB_WRITE_MASK, MIB_WRITE_MASK);
}

#[test]
fn e2e_cmd_get_info_roundtrip() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));
    let info = run_with_k2(Rc::clone(&k2), |dev| dev.get_info()).unwrap();
    assert_eq!(info.abi_version, 1);
    assert_eq!(info.capabilities, CTL_CAPABILITIES_V1);
    assert_eq!(info.mib_read_mask, MIB_READ_MASK);
    assert_eq!(info.mib_write_mask, MIB_WRITE_MASK);
    assert_eq!(info.generation, 1);
    assert!(info.healthy);
    assert_eq!(k2.borrow().cmd_count, 1);
    assert_eq!(k2.borrow().reject_count, 0);
}

#[test]
fn e2e_cmd_get_mib_and_set_mib_roundtrip() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));
    run_with_k2(Rc::clone(&k2), |dev| {
        for idx in [13u32, 15, 16, 17, 20, 24, 25, 26, 27, 28, 29] {
            let v = dev.get_mib(idx).unwrap();
            assert_eq!(v, *k2.borrow().mibs.get(&idx).unwrap());
        }

        let new_mib13 = crate::abi::encode_mib13(0x2A, 0x3F).unwrap();
        dev.set_mib(13, new_mib13).unwrap();
        assert_eq!(dev.get_mib(13).unwrap(), new_mib13);

        dev.set_mib(15, 0xCAFE_BABE).unwrap();
        assert_eq!(dev.get_mib(15).unwrap(), 0xCAFE_BABE);

        // Write-only MIBs {18, 19, 22}: SET updates K2 backing store
        dev.set_mib(18, 0x8414_0040).unwrap();
        dev.set_mib(19, 0x0000_0007).unwrap();
        dev.set_mib(22, 0x0000_0042).unwrap();
        assert_eq!(k2.borrow().mibs.get(&18), Some(&0x8414_0040));
        assert_eq!(k2.borrow().mibs.get(&19), Some(&0x0000_0007));
        assert_eq!(k2.borrow().mibs.get(&22), Some(&0x0000_0042));
    });
    assert_eq!(k2.borrow().reject_count, 0);
}

#[test]
fn e2e_cmd_send_msg_roundtrip_1b_16b_256b() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));
    run_with_k2(Rc::clone(&k2), |dev| {
        for (func_id, len) in [(0x01u32, 1usize), (0x0A, 16), (0x55, CTL_MBOX_MAX_PAYLOAD)] {
            let req: Vec<u8> = (0..len).map(|i| ((i * 3 + 1) & 0xFF) as u8).collect();
            let rsp = dev.send_msg(func_id, &req).unwrap();
            let expected: Vec<u8> = req.iter().map(|b| b ^ (func_id as u8)).collect();
            assert_eq!(rsp, expected);
            assert_eq!(k2.borrow().last_captured_req.len(), CTL_SEND_MSG_REQ_SIZE);
        }
    });
    assert_eq!(k2.borrow().reject_count, 0);
}

#[test]
fn e2e_cmd_dram_read_all_4_ro_windows_and_max_chunk() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));
    run_with_k2(Rc::clone(&k2), |dev| {
        let tlm = dev
            .dram_read(RoDramWindow::TlmRing, 0x3000, CTL_DRAM_MAX_CHUNK)
            .unwrap();
        assert_eq!(tlm.len(), CTL_DRAM_MAX_CHUNK);
        assert_eq!(tlm, k2.borrow().ro_dram[&0][0x3000..0x4000]);

        let tr471 = dev.dram_read(RoDramWindow::Tr471Page, 64, 256).unwrap();
        assert_eq!(tr471, k2.borrow().ro_dram[&1][64..320]);

        let ss = dev.dram_read(RoDramWindow::SharedState, 0x7800, 512).unwrap();
        assert_eq!(ss, k2.borrow().ro_dram[&2][0x7800..0x7A00]);

        let ndbg = dev.dram_read(RoDramWindow::NdbgRo, 0, 16).unwrap();
        assert_eq!(&ndbg, b"NDBG_OK_XR1710G\0");
    });
    assert_eq!(k2.borrow().reject_count, 0);
}

#[test]
fn e2e_cmd_dram_write_fasttable_and_aot_slot() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));
    run_with_k2(Rc::clone(&k2), |dev| {
        let ft_slot: Vec<u8> = (0..128u8).map(|i| i.wrapping_mul(5)).collect();
        dev.dram_write(WrDramWindow::FastTableCmdSlot, 0x0040, &ft_slot)
            .unwrap();
        assert_eq!(&k2.borrow().wr_dram[&0][0x0040..0x00C0], ft_slot.as_slice());

        let aot_chunk = vec![0xA5u8; CTL_DRAM_MAX_CHUNK];
        dev.dram_write(WrDramWindow::AotSlot, 0x1F000, &aot_chunk)
            .unwrap();
        assert_eq!(
            &k2.borrow().wr_dram[&1][0x1F000..0x20000],
            aot_chunk.as_slice()
        );
    });
    assert_eq!(k2.borrow().reject_count, 0);
}

#[test]
fn e2e_negative_crc_tampering_both_directions() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));

    let data = [0x5Au8; 64];
    run_with_k2(Rc::clone(&k2), |dev| {
        dev.dram_write(WrDramWindow::FastTableCmdSlot, 0, &data)
            .unwrap();
    });
    let valid_frame = k2.borrow().last_captured_req.clone();
    assert_eq!(valid_frame.len(), 100);

    // Flip 1 bit in header prefix (generation byte 8), CRC field (byte 16),
    // 64B-aligned offset byte 25 (0 -> 0x100), reserved byte 32, and trailing data byte 99.
    for bit_off in [8usize, 16, 25, 32, 99] {
        let mut tampered = valid_frame.clone();
        tampered[bit_off] ^= 0x01;
        let err = k2
            .borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_WRITE, &mut tampered)
            .unwrap_err();
        assert_eq!(
            err,
            CoreError::BadCrc,
            "expected BadCrc when flipping byte {bit_off}"
        );
    }

    // Response-direction tampering rejected by U1 DeviceTransport
    k2.borrow_mut().corrupt_rsp_byte_at = Some(20);
    let err = run_with_k2(Rc::clone(&k2), |dev| dev.get_info()).unwrap_err();
    assert!(err.contains("crc32 mismatch"), "unexpected err: {err}");

    k2.borrow_mut().corrupt_rsp_byte_at = Some(24);
    let err = run_with_k2(Rc::clone(&k2), |dev| dev.get_mib(13)).unwrap_err();
    assert!(err.contains("crc32 mismatch"), "unexpected err: {err}");

    k2.borrow_mut().corrupt_rsp_byte_at = Some(33);
    let err = run_with_k2(Rc::clone(&k2), |dev| dev.send_msg(1, &[0x10, 0x20])).unwrap_err();
    assert!(err.contains("crc32 mismatch"), "unexpected err: {err}");
}

#[test]
fn e2e_negative_malformed_headers_and_ioctl_numbers() {
    let mut k2 = VirtualK2Kernel::new();

    let mut base = [0u8; CTL_MIB_REQ_SIZE];
    base[20..24].copy_from_slice(&13u32.to_le_bytes());
    let hdr = crate::abi::CtlHeader::new(0, 1, &base[20..28]);
    base[..20].copy_from_slice(&hdr.to_le_bytes());

    let mut f = base;
    f[0..4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    assert_eq!(k2.dispatch_ioctl(IOCTL_GET_MIB, &mut f), Err(CoreError::InvalidArg));

    let mut f = base;
    f[4..6].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(k2.dispatch_ioctl(IOCTL_GET_MIB, &mut f), Err(CoreError::NotSupported));

    let mut f = base;
    f[12..16].copy_from_slice(&4u32.to_le_bytes());
    assert_eq!(k2.dispatch_ioctl(IOCTL_GET_MIB, &mut f), Err(CoreError::InvalidArg));

    let mut f = base;
    f[12..16].copy_from_slice(&9u32.to_le_bytes());
    assert_eq!(
        k2.dispatch_ioctl(IOCTL_GET_MIB, &mut f),
        Err(CoreError::PayloadTooLarge)
    );

    let wrong_magic = crate::abi::iowr(b'X' as u32, 0x01, CTL_MIB_REQ_SIZE);
    let mut f = base;
    assert_eq!(k2.dispatch_ioctl(wrong_magic, &mut f), Err(CoreError::InvalidIoctl));

    let bad_nr = crate::abi::iowr(NPU_CTL_MAGIC, 0x07, CTL_MIB_REQ_SIZE);
    let mut f = base;
    assert_eq!(k2.dispatch_ioctl(bad_nr, &mut f), Err(CoreError::InvalidIoctl));

    let bad_size = crate::abi::iowr(NPU_CTL_MAGIC, 0x01, 20);
    let mut f = base;
    assert_eq!(k2.dispatch_ioctl(bad_size, &mut f), Err(CoreError::InvalidArg));
}

#[test]
fn e2e_negative_mib_blacklist_v2_writeonly_and_mib13_bits() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));

    for idx in [0u32, 8, 9, 10, 11, 12, 14, 21, 23, 32] {
        let mut f = [0u8; CTL_MIB_REQ_SIZE];
        f[20..24].copy_from_slice(&idx.to_le_bytes());
        let hdr = crate::abi::CtlHeader::new(0, 1, &f[20..28]);
        f[..20].copy_from_slice(&hdr.to_le_bytes());
        assert_eq!(
            k2.borrow_mut().dispatch_ioctl(IOCTL_GET_MIB, &mut f),
            Err(CoreError::AccessDenied)
        );
        assert_eq!(
            k2.borrow_mut().dispatch_ioctl(IOCTL_SET_MIB, &mut f),
            Err(CoreError::AccessDenied)
        );
    }

    let mut f30 = [0u8; CTL_MIB_REQ_SIZE];
    f30[20..24].copy_from_slice(&30u32.to_le_bytes());
    let h30 = crate::abi::CtlHeader::new(0, 1, &f30[20..28]);
    f30[..20].copy_from_slice(&h30.to_le_bytes());
    assert_eq!(
        k2.borrow_mut().dispatch_ioctl(IOCTL_GET_MIB, &mut f30),
        Err(CoreError::NotSupported)
    );
    assert_eq!(
        k2.borrow_mut().dispatch_ioctl(IOCTL_SET_MIB, &mut f30),
        Err(CoreError::NotSupported)
    );

    // Converged check: U1 client rejects write-only MIBs 18/19/22 AND K2 ctl_core rejects AccessDenied
    run_with_k2(Rc::clone(&k2), |dev| {
        for idx in [18u32, 19, 22] {
            let err = dev.get_mib(idx).unwrap_err();
            assert!(
                err.contains("denied by ABI v1 whitelist"),
                "expected U1 client whitelist rejection for write-only MIB{idx}, got: {err}"
            );
            assert_eq!(
                crate::ctl_core::validate_mib_read(idx),
                Err(CoreError::AccessDenied)
            );
        }
    });

    for bad_val in [0x0000_0001u32, 0x5A01_0001, 0xA501_0040, 0xA501_8000] {
        let mut f = [0u8; CTL_MIB_REQ_SIZE];
        f[20..24].copy_from_slice(&13u32.to_le_bytes());
        f[24..28].copy_from_slice(&bad_val.to_le_bytes());
        let hdr = crate::abi::CtlHeader::new(0, 1, &f[20..28]);
        f[..20].copy_from_slice(&hdr.to_le_bytes());
        assert_eq!(
            k2.borrow_mut().dispatch_ioctl(IOCTL_SET_MIB, &mut f),
            Err(CoreError::InvalidArg)
        );
    }
}

#[test]
fn e2e_negative_send_msg_bounds() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));

    run_with_k2(Rc::clone(&k2), |dev| {
        assert!(dev.send_msg(1, &[]).is_err());
        assert!(dev.send_msg(1, &[0u8; 257]).is_err());
    });

    for (req_len, rsp_len, expected) in [
        (0u32, 0u32, CoreError::InvalidArg),
        (257u32, 0u32, CoreError::PayloadTooLarge),
        (16u32, 32u32, CoreError::InvalidArg),
    ] {
        let mut buf = [0u8; CTL_SEND_MSG_REQ_SIZE];
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[24..28].copy_from_slice(&req_len.to_le_bytes());
        buf[28..32].copy_from_slice(&rsp_len.to_le_bytes());
        let end = 32 + (req_len as usize).min(CTL_MBOX_MAX_PAYLOAD);
        let hdr = crate::abi::CtlHeader::new(0, 1, &buf[20..end]);
        buf[..20].copy_from_slice(&hdr.to_le_bytes());
        assert_eq!(
            k2.borrow_mut().dispatch_ioctl(IOCTL_SEND_MSG, &mut buf),
            Err(expected)
        );
    }
}

#[test]
fn e2e_negative_dram_read_write_bounds_alignment_and_dp_arena_v1() {
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));

    // Converged check: U1 client rejects 32 B unaligned len AND K2 ctl_core rejects InvalidArg
    run_with_k2(Rc::clone(&k2), |dev| {
        let err = dev
            .dram_write(WrDramWindow::FastTableCmdSlot, 0, &[0x11u8; 32])
            .unwrap_err();
        assert!(
            err.contains("must be 64-byte aligned"),
            "expected U1 64-byte alignment error for 32 B write len, got: {err}"
        );
        assert_eq!(
            crate::ctl_core::validate_dram_write(0, 0, 32, false),
            Err(CoreError::InvalidArg)
        );
        assert!(dev.dram_write(WrDramWindow::DpArena, 0, &[0u8; 64]).is_err());
    });

    let make_dram_hdr = |win: u32, off: u32, len: u32, trailing: &[u8]| -> Vec<u8> {
        let mut b = vec![0u8; CTL_DRAM_REQ_SIZE + trailing.len()];
        b[20..24].copy_from_slice(&win.to_le_bytes());
        b[24..28].copy_from_slice(&off.to_le_bytes());
        b[28..32].copy_from_slice(&len.to_le_bytes());
        b[36..].copy_from_slice(trailing);
        let crc_end = if trailing.is_empty() { 36 } else { b.len() };
        let hdr = crate::abi::CtlHeader::new(0, 1, &b[20..crc_end]);
        b[..20].copy_from_slice(&hdr.to_le_bytes());
        b
    };

    assert_eq!(
        k2.borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_READ, &mut make_dram_hdr(99, 0, 64, &[])),
        Err(CoreError::InvalidArg)
    );
    assert_eq!(
        k2.borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_READ, &mut make_dram_hdr(0, 0, 0, &[])),
        Err(CoreError::InvalidArg)
    );
    assert_eq!(
        k2.borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_READ, &mut make_dram_hdr(0, 0, 4097, &[])),
        Err(CoreError::PayloadTooLarge)
    );
    assert_eq!(
        k2.borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_READ, &mut make_dram_hdr(0, 0x3001, 0x1000, &[])),
        Err(CoreError::OutOfRange)
    );
    assert_eq!(
        k2.borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_READ, &mut make_dram_hdr(0, u32::MAX, 64, &[])),
        Err(CoreError::OutOfRange)
    );

    let payload64 = [0x22u8; 64];
    assert_eq!(
        k2.borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_WRITE, &mut make_dram_hdr(2, 0, 64, &payload64)),
        Err(CoreError::NotSupported)
    );
    assert_eq!(
        k2.borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_WRITE, &mut make_dram_hdr(0, 4, 64, &payload64)),
        Err(CoreError::InvalidArg)
    );
    assert_eq!(
        k2.borrow_mut().dispatch_ioctl(
            IOCTL_DRAM_WRITE,
            &mut make_dram_hdr(0, 0x3FC00, 1088, &[0u8; 1088])
        ),
        Err(CoreError::OutOfRange)
    );
    assert_eq!(
        k2.borrow_mut()
            .dispatch_ioctl(IOCTL_DRAM_WRITE, &mut make_dram_hdr(3, 0, 64, &payload64)),
        Err(CoreError::InvalidArg)
    );
}

#[test]
fn e2e_device_transport_reopen_retry_on_raw_os_error() {
    const ERRNO_EBADF: i32 = 9;
    const ERRNO_ENODEV: i32 = 19;
    const ERRNO_EINVAL: i32 = 22;

    // 1. ENODEV on GET_INFO retries once and succeeds.
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));
    let attempts = Rc::new(Cell::new(0u32));
    let k2_cb = Rc::clone(&k2);
    let att_cb = Rc::clone(&attempts);
    let info = xr_sys::with_ioctl_handler(
        move |req_code, buf| {
            let n = att_cb.get() + 1;
            att_cb.set(n);
            if n == 1 {
                return Err(io::Error::from_raw_os_error(ERRNO_ENODEV));
            }
            k2_cb
                .borrow_mut()
                .dispatch_ioctl(req_code, buf)
                .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("K2 CoreError::{e:?}")))
        },
        || {
            let mut dev = DeviceTransport::new(Some("/dev/null"), 0);
            dev.get_info()
        },
    )
    .unwrap();
    assert_eq!(info.abi_version, 1);
    assert_eq!(attempts.get(), 2);
    assert_eq!(k2.borrow().cmd_count, 1);

    // 2. EBADF on GET_MIB (after negotiation) retries once and succeeds.
    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));
    let attempts = Rc::new(Cell::new(0u32));
    let k2_cb = Rc::clone(&k2);
    let att_cb = Rc::clone(&attempts);
    let mib13 = xr_sys::with_ioctl_handler(
        move |req_code, buf| {
            let n = att_cb.get() + 1;
            att_cb.set(n);
            // Call 1 is GET_INFO (negotiation); call 2 is first GET_MIB(13) -> inject EBADF.
            if n == 2 {
                return Err(io::Error::from_raw_os_error(ERRNO_EBADF));
            }
            k2_cb
                .borrow_mut()
                .dispatch_ioctl(req_code, buf)
                .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("K2 CoreError::{e:?}")))
        },
        || {
            let mut dev = DeviceTransport::new(Some("/dev/null"), 0);
            dev.get_mib(13)
        },
    )
    .unwrap();
    assert_eq!(mib13, 0xA501_0001);
    assert_eq!(attempts.get(), 3);
    assert_eq!(k2.borrow().cmd_count, 2);

    // 3. Double ENODEV exhausts the single retry and surfaces the retry error path.
    let attempts = Rc::new(Cell::new(0u32));
    let att_cb = Rc::clone(&attempts);
    let err = xr_sys::with_ioctl_handler(
        move |_req_code, _buf| {
            att_cb.set(att_cb.get() + 1);
            Err(io::Error::from_raw_os_error(ERRNO_ENODEV))
        },
        || {
            let mut dev = DeviceTransport::new(Some("/dev/null"), 0);
            dev.get_info()
        },
    )
    .unwrap_err();
    assert!(err.contains("retry failed:"), "unexpected err: {err}");
    assert_eq!(attempts.get(), 2);

    // 4. Non-reopenable EINVAL does not retry or reopen the cached fd;
    //    ENODEV after removing the backing file actually clears & reopens it.
    let tmp = std::env::temp_dir().join(format!("xr-e2e-reopen-{}", std::process::id()));
    std::fs::write(&tmp, b"ok").unwrap();
    let tmp_str = tmp.to_str().unwrap().to_string();

    let k2 = Rc::new(RefCell::new(VirtualK2Kernel::new()));
    let mode = Rc::new(Cell::new(0u8)); // 0=dispatch, 1=EINVAL, 2=ENODEV
    let attempts = Rc::new(Cell::new(0u32));
    let k2_cb = Rc::clone(&k2);
    let mode_cb = Rc::clone(&mode);
    let att_cb = Rc::clone(&attempts);
    let (einval_err, enodev_err) = xr_sys::with_ioctl_handler(
        move |req_code, buf| {
            att_cb.set(att_cb.get() + 1);
            match mode_cb.get() {
                1 => Err(io::Error::from_raw_os_error(ERRNO_EINVAL)),
                2 => Err(io::Error::from_raw_os_error(ERRNO_ENODEV)),
                _ => k2_cb.borrow_mut().dispatch_ioctl(req_code, buf).map_err(|e| {
                    io::Error::new(io::ErrorKind::Other, format!("K2 CoreError::{e:?}"))
                }),
            }
        },
        || {
            let mut dev = DeviceTransport::new(Some(&tmp_str), 0);
            // First call opens and caches `tmp`.
            let _ = dev.get_info().unwrap();
            let _ = std::fs::remove_file(&tmp_str);

            attempts.set(0);
            mode.set(1);
            let e_inval = dev.get_info().unwrap_err();
            assert_eq!(attempts.get(), 1);

            attempts.set(0);
            mode.set(2);
            let e_nodev = dev.get_info().unwrap_err();
            assert_eq!(attempts.get(), 1);
            (e_inval, e_nodev)
        },
    );
    let _ = std::fs::remove_file(&tmp);
    assert!(
        einval_err.contains("failed:") && !einval_err.contains("retry failed:") && !einval_err.contains("open "),
        "unexpected EINVAL err: {einval_err}"
    );
    assert!(
        enodev_err.contains("open ") && enodev_err.contains("failed:"),
        "expected reopen attempt failure for ENODEV after unlink, got: {enodev_err}"
    );
}
