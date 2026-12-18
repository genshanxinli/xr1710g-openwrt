// SPDX-License-Identifier: GPL-2.0-only
//! Controlled Rust NPU channel (`/dev/airoha-npu-ctl`) for XR1710G / EN7581 (Stage K2).

#[forbid(unsafe_code)]
#[allow(dead_code, unreachable_pub)]
#[path = "abi_spec/crc32.rs"]
mod crc32;

#[forbid(unsafe_code)]
#[allow(dead_code, unreachable_pub)]
#[path = "abi_spec/ctl.rs"]
mod ctl;

#[forbid(unsafe_code)]
#[allow(dead_code, unreachable_pub)]
#[path = "abi_spec/mib.rs"]
mod mib;

#[forbid(unsafe_code)]
#[allow(unreachable_pub)]
mod ctl_core;

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use kernel::alloc::flags::{GFP_ATOMIC, GFP_KERNEL};
use kernel::debugfs;
use kernel::fs::File;
use kernel::ioctl::{_IOC_NR, _IOC_SIZE, _IOC_TYPE};
use kernel::miscdevice::{MiscDevice, MiscDeviceOptions, MiscDeviceRegistration};
use kernel::net::netlink;
use kernel::new_work;
use kernel::prelude::*;
use kernel::sync::Arc;
use kernel::uaccess::{UserPtr, UserSlice};
use kernel::workqueue::{impl_has_work, Work, WorkItem};

use crate::ctl::{
    CtlCmd, CtlHeader, CtlInfoRsp, CTL_ABI_VERSION_V1, CTL_ABI_VERSION_V2, CTL_DRAM_MAX_CHUNK,
    CTL_MBOX_MAX_PAYLOAD, NPU_CTL_MAGIC,
};
use crate::ctl_core::{
    decode_dram_req, decode_header, decode_mib_req, encode_header, encode_info_rsp, encode_mib_req,
    is_write_cmd, validate_dram_read, validate_dram_write, validate_header_abi, validate_ioctl_nr,
    validate_mbox_req, validate_mib_read_abi, validate_mib_write_abi, CoreError, CTL_DRAM_REQ_SIZE,
    CTL_HDR_SIZE, CTL_INFO_RSP_SIZE, CTL_MIB_REQ_SIZE, CTL_SEND_MSG_META_SIZE,
    CTL_SEND_MSG_REQ_SIZE,
};
use crate::mib::{MIB_READ_MASK, MIB_READ_MASK_V2, MIB_WRITE_MASK, MIB_WRITE_MASK_V2};

// ============================================================================
// Audited Unsafe TCB (strictly <= 120 LOC; zero `unsafe` outside `mod tcb`)
// ============================================================================
mod tcb {
    use core::ffi::c_void;
    use core::ptr::null_mut;
    use core::sync::atomic::{AtomicPtr, Ordering};
    use kernel::bindings;
    use kernel::error::{from_err_ptr, to_result, Result};
    use kernel::miscdevice::{MiscDevice, MiscDeviceOptions, MiscDeviceRegistration};
    use kernel::prelude::*;
    use kernel::sync::Arc;
    use kernel::workqueue::Queue;

    type NpuCtlCb = Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, usize)>;
    static EVT_WQ: AtomicPtr<bindings::workqueue_struct> = AtomicPtr::new(null_mut());

    unsafe extern "C" {
        fn airoha_npu_ctl_get() -> *mut c_void;
        fn airoha_npu_ctl_put(npu: *mut c_void);
        fn airoha_npu_ctl_mib_rw(npu: *mut c_void, idx: u32, wr: bool, val: *mut u32) -> i32;
        fn airoha_npu_ctl_send_msg(npu: *mut c_void, fid: i32, req: *const c_void, rlen: u32, rsp: *mut c_void, splen: u32, gfp: u32) -> i32;
        fn airoha_npu_ctl_dram_copy_ro(npu: *mut c_void, win: u32, off: u32, dst: *mut c_void, len: usize) -> i32;
        fn airoha_npu_ctl_dram_write_slot(npu: *mut c_void, win: u32, off: u32, src: *const c_void, len: usize) -> i32;
        fn airoha_npu_ctl_register_cb(npu: *mut c_void, cb: NpuCtlCb, ctx: *mut c_void) -> i32;
        fn airoha_npu_ctl_unregister_cb(npu: *mut c_void);
        fn airoha_npu_ctl_abi_version(npu: *mut c_void) -> u32;
    }

    pub(crate) fn check_net_admin() -> Result {
        // SAFETY: `capable()` checks current task credentials in syscall context.
        if unsafe { bindings::capable(bindings::CAP_NET_ADMIN as i32) } { Ok(()) } else { Err(EPERM) }
    }

    pub(crate) struct EvtWqGuard;
    impl EvtWqGuard {
        pub(crate) fn new() -> Result<Self> {
            // SAFETY: Allocates a dedicated single-active unbound workqueue for event fan-out.
            let wq = unsafe { bindings::alloc_workqueue_noprof(c"airoha_npu_ctl_evt".as_ptr(), 1u32 << 1, 1) };
            if wq.is_null() { return Err(ENOMEM); }
            EVT_WQ.store(wq, Ordering::Release);
            Ok(Self)
        }
    }
    impl Drop for EvtWqGuard {
        fn drop(&mut self) {
            crate::SHUTDOWN.store(true, Ordering::Release);
            if let Ok(npu) = NpuHandle::get() { npu.unregister_events(); }
            let wq = EVT_WQ.swap(null_mut(), Ordering::AcqRel);
            // SAFETY: Synchronously flushes and drains all queued EvtWork before FAMILY drops.
            if !wq.is_null() { unsafe { bindings::destroy_workqueue(wq) }; }
        }
    }

    pub(crate) fn enqueue_evt(item: Arc<crate::EvtWork>) {
        let wq = EVT_WQ.load(Ordering::Acquire);
        // SAFETY: `wq` stays live until `EvtWqGuard::drop` runs after notifier unregister.
        if !wq.is_null() { let _ = unsafe { Queue::from_raw(wq) }.enqueue(item); }
    }

    pub(crate) struct NpuHandle(*mut c_void);
    // SAFETY: Handle owns a refcounted `struct airoha_npu *` synchronized by C-side locks.
    unsafe impl Send for NpuHandle {}
    // SAFETY: All exported C primitives are internally serialized and thread-safe.
    unsafe impl Sync for NpuHandle {}

    impl NpuHandle {
        pub(crate) fn get() -> Result<Self> {
            // SAFETY: Returns valid refcounted pointer or ERR_PTR(-ENODEV).
            let ptr = from_err_ptr(unsafe { airoha_npu_ctl_get() })?;
            if ptr.is_null() { return Err(ENODEV); }
            Ok(Self(ptr))
        }
        pub(crate) fn mib_rw(&self, idx: u32, wr: bool, val: &mut u32) -> Result {
            // SAFETY: `self.0` is live; `val` is a valid mutable u32 pointer.
            to_result(unsafe { airoha_npu_ctl_mib_rw(self.0, idx, wr, val as *mut u32) })
        }
        pub(crate) fn send_msg(&self, fid: i32, req: &[u8], rsp: &mut [u8]) -> Result {
            let rp = if rsp.is_empty() { null_mut() } else { rsp.as_mut_ptr().cast() };
            // SAFETY: `req` and `rsp` buffers are valid for their respective lengths.
            to_result(unsafe { airoha_npu_ctl_send_msg(self.0, fid, req.as_ptr().cast(), req.len() as u32, rp, rsp.len() as u32, bindings::GFP_KERNEL) })
        }
        pub(crate) fn dram_copy_ro(&self, win: u32, off: u32, dst: &mut [u8]) -> Result {
            // SAFETY: `dst` is writable for `dst.len()` bytes.
            to_result(unsafe { airoha_npu_ctl_dram_copy_ro(self.0, win, off, dst.as_mut_ptr().cast(), dst.len()) })
        }
        pub(crate) fn dram_write_slot(&self, win: u32, off: u32, src: &[u8]) -> Result {
            // SAFETY: `src` is readable for `src.len()` bytes.
            to_result(unsafe { airoha_npu_ctl_dram_write_slot(self.0, win, off, src.as_ptr().cast(), src.len()) })
        }
        pub(crate) fn abi_version(&self) -> u32 {
            // SAFETY: `self.0` is live; returns firmware NPU_BOOT_DATA.abi_version (1..=2).
            unsafe { airoha_npu_ctl_abi_version(self.0) }
        }
        pub(crate) fn register_events(&self) -> Result {
            // SAFETY: Trampoline matches C ABI and does not dereference `ctx`.
            to_result(unsafe { airoha_npu_ctl_register_cb(self.0, Some(npu_evt_trampoline), null_mut()) })
        }
        pub(crate) fn unregister_events(&self) {
            // SAFETY: Unregisters the notifier bridge before module unload.
            unsafe { airoha_npu_ctl_unregister_cb(self.0) };
        }
    }
    impl Drop for NpuHandle {
        fn drop(&mut self) {
            // SAFETY: Pairs 1:1 with `airoha_npu_ctl_get()`.
            unsafe { airoha_npu_ctl_put(self.0) };
        }
    }
    pub(crate) fn register_miscdev<T: MiscDevice + 'static>(
        opts: MiscDeviceOptions, data: T,
    ) -> impl PinInit<MiscDeviceRegistration<T>, Error> {
        // SAFETY: Pinned in module state and dropped before module unload.
        unsafe { MiscDeviceRegistration::register(opts, Ok(data)) }
    }
    unsafe extern "C" fn npu_evt_trampoline(
        _ctx: *mut c_void, kind: u32, code: u32, _data: *const c_void, _len: usize,
    ) {
        crate::dispatch_npu_event(kind, code);
    }
}

// ============================================================================
// Safe Kernel Driver Logic (Netlink, Workqueue, DebugFS, MiscDevice)
// ============================================================================

const NETLINK_FAMILY_NAME: &[u8] = b"airoha_npu_ctl\0";
const EVT_KIND_WDT: u32 = 1;
const GENL_CMD_EVENT: u8 = 1;
const GENL_ATTR_KIND: i32 = 1;
const GENL_ATTR_CODE: i32 = 2;
const GENL_ATTR_SEQ: i32 = 3;
const CTL_CAPABILITIES_V1: u32 = 0x1F; // MIB_RW | SEND_MSG | DRAM_RO | DRAM_WR | NETLINK_EVT

static MCGRPS: [netlink::MulticastGroup; 1] = [netlink::MulticastGroup::const_new(c"airoha-npu-evt")];
static FAMILY: netlink::Family = netlink::Family::const_new(
    &<AirohaNpuCtlMod as kernel::ModuleMetadata>::THIS_MODULE,
    NETLINK_FAMILY_NAME,
    CTL_ABI_VERSION_V1 as u32,
    &MCGRPS,
);

static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU32 = AtomicU32::new(1);
static CMD_COUNT: AtomicU32 = AtomicU32::new(0);
static REJECT_COUNT: AtomicU32 = AtomicU32::new(0);
static EVT_COUNT: AtomicU32 = AtomicU32::new(0);
static LAST_EVT_KIND: AtomicU32 = AtomicU32::new(0);
static LAST_EVT_CODE: AtomicU32 = AtomicU32::new(0);

#[pin_data]
pub(crate) struct EvtWork {
    #[pin]
    work: Work<EvtWork>,
    kind: u32,
    code: u32,
    seq: u32,
}

impl_has_work! {
    impl HasWork<Self> for EvtWork { self.work }
}

impl WorkItem for EvtWork {
    type Pointer = Arc<Self>;

    fn run(this: Arc<Self>) {
        if SHUTDOWN.load(Ordering::Acquire) || !FAMILY.has_listeners(0) {
            return;
        }
        let Ok(skb) = netlink::NetlinkSkBuff::new(256, GFP_KERNEL) else {
            return;
        };
        let Ok(mut msg) = skb.genlmsg_put(0, this.seq, &FAMILY, GENL_CMD_EVENT) else {
            return;
        };
        if msg.put_u32(GENL_ATTR_KIND, this.kind).is_err()
            || msg.put_u32(GENL_ATTR_CODE, this.code).is_err()
            || msg.put_u32(GENL_ATTR_SEQ, this.seq).is_err()
        {
            return;
        }
        let _ = msg.multicast(&FAMILY, 0, 0, GFP_KERNEL);
    }
}

fn dispatch_npu_event(kind: u32, code: u32) {
    if SHUTDOWN.load(Ordering::Acquire) {
        return;
    }
    let seq = EVT_COUNT.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    LAST_EVT_KIND.store(kind, Ordering::Relaxed);
    LAST_EVT_CODE.store(code, Ordering::Relaxed);
    if kind == EVT_KIND_WDT {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
    if let Ok(item) = Arc::pin_init(
        pin_init!(EvtWork {
            work <- new_work!("airoha_npu_ctl::evt"),
            kind,
            code,
            seq,
        }),
        GFP_ATOMIC,
    ) {
        tcb::enqueue_evt(item);
    }
}

fn map_ctl_err(err: CoreError) -> Error {
    match err {
        CoreError::InvalidArg => EINVAL,
        CoreError::PermissionDenied => EPERM,
        CoreError::AccessDenied => EACCES,
        CoreError::OutOfRange => ERANGE,
        CoreError::NotSupported => EOPNOTSUPP,
        CoreError::BadCrc => EBADMSG,
        CoreError::InvalidIoctl => ENOTTY,
        CoreError::PayloadTooLarge => EMSGSIZE,
    }
}

/// Clamp a firmware-reported ABI version to the control-plane range we serve.
fn negotiated_abi(npu: &tcb::NpuHandle) -> u16 {
    if npu.abi_version() >= CTL_ABI_VERSION_V2 as u32 {
        CTL_ABI_VERSION_V2
    } else {
        CTL_ABI_VERSION_V1
    }
}

/// MIB masks advertised in `GET_INFO` / debugfs for the negotiated ABI.
fn abi_masks(abi: u16) -> (u32, u32) {
    if abi >= CTL_ABI_VERSION_V2 {
        (MIB_READ_MASK_V2, MIB_WRITE_MASK_V2)
    } else {
        (MIB_READ_MASK, MIB_WRITE_MASK)
    }
}

struct StatusDebug;

impl fmt::Debug for StatusDebug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let abi = match tcb::NpuHandle::get() {
            Ok(npu) => negotiated_abi(&npu),
            Err(_) => CTL_ABI_VERSION_V1,
        };
        let (rmask, wmask) = abi_masks(abi);
        writeln!(f, "abi_version: {}", abi)?;
        writeln!(f, "generation: {}", GENERATION.load(Ordering::Relaxed))?;
        writeln!(f, "mib_read_mask: 0x{:08x}", rmask)?;
        writeln!(f, "mib_write_mask: 0x{:08x}", wmask)?;
        writeln!(f, "cmd_count: {}", CMD_COUNT.load(Ordering::Relaxed))?;
        writeln!(f, "reject_count: {}", REJECT_COUNT.load(Ordering::Relaxed))?;
        writeln!(f, "evt_count: {}", EVT_COUNT.load(Ordering::Relaxed))?;
        writeln!(f, "last_evt_kind: {}", LAST_EVT_KIND.load(Ordering::Relaxed))?;
        writeln!(f, "last_evt_code: 0x{:08x}", LAST_EVT_CODE.load(Ordering::Relaxed))
    }
}

struct CtlFile;
struct NpuCtlDev;

#[vtable]
impl MiscDevice for NpuCtlDev {
    type File = KBox<CtlFile>;

    fn open(_file: &File, _misc: &MiscDeviceRegistration<Self>) -> Result<Self::File> {
        tcb::check_net_admin()?;
        Ok(KBox::new(CtlFile, GFP_KERNEL)?)
    }

    fn ioctl(
        _device: &CtlFile,
        _file: &File,
        cmd: u32,
        arg: usize,
    ) -> Result<isize> {
        CMD_COUNT.fetch_add(1, Ordering::Relaxed);
        let res = dispatch_ioctl(cmd, arg);
        if res.is_err() {
            REJECT_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        res?;
        Ok(0)
    }
}

fn dispatch_ioctl(cmd: u32, arg: usize) -> Result {
    if _IOC_TYPE(cmd) != NPU_CTL_MAGIC {
        return Err(ENOTTY);
    }
    let ctl_cmd = validate_ioctl_nr(_IOC_NR(cmd)).map_err(map_ctl_err)?;
    if is_write_cmd(ctl_cmd) {
        tcb::check_net_admin()?;
    }
    match ctl_cmd {
        CtlCmd::GetInfo => handle_get_info(cmd, arg),
        CtlCmd::GetMib => handle_mib(cmd, arg, false),
        CtlCmd::SetMib => handle_mib(cmd, arg, true),
        CtlCmd::SendMsg => handle_send_msg(cmd, arg),
        CtlCmd::DramRead => handle_dram_read(cmd, arg),
        CtlCmd::DramWrite => handle_dram_write(cmd, arg),
    }
}

fn handle_get_info(cmd: u32, arg: usize) -> Result {
    if _IOC_SIZE(cmd) != CTL_INFO_RSP_SIZE {
        return Err(EINVAL);
    }
    let gen = GENERATION.load(Ordering::Relaxed);
    let abi = match tcb::NpuHandle::get() {
        Ok(npu) => negotiated_abi(&npu),
        Err(_) => CTL_ABI_VERSION_V1,
    };
    let (rmask, wmask) = abi_masks(abi);
    let mut info = CtlInfoRsp {
        hdr: CtlHeader {
            magic: 0,
            version: 0,
            flags: 0,
            generation: gen,
            payload_len: 0,
            crc32: 0,
        },
        abi_version: abi as u32,
        capabilities: CTL_CAPABILITIES_V1,
        mib_read_mask: rmask,
        mib_write_mask: wmask,
    };
    // Response header stays ABI v1 so frozen v1 clients can parse `GET_INFO`;
    // the negotiated protocol level is carried in the `abi_version` payload.
    let raw = encode_info_rsp(&info);
    info.hdr = CtlHeader::new(0, gen, &raw[CTL_HDR_SIZE..]);
    let out = encode_info_rsp(&info);
    UserSlice::new(UserPtr::from_addr(arg), CTL_INFO_RSP_SIZE)
        .writer()
        .write_slice(&out)
}

fn handle_mib(cmd: u32, arg: usize, write: bool) -> Result {
    if _IOC_SIZE(cmd) != CTL_MIB_REQ_SIZE {
        return Err(EINVAL);
    }
    let mut raw = [0u8; CTL_MIB_REQ_SIZE];
    UserSlice::new(UserPtr::from_addr(arg), CTL_MIB_REQ_SIZE)
        .reader()
        .read_slice(&mut raw)?;
    let mut req = decode_mib_req(&raw);
    let npu = tcb::NpuHandle::get()?;
    let abi = negotiated_abi(&npu);
    validate_header_abi(&req.hdr, &raw[CTL_HDR_SIZE..], CTL_MIB_REQ_SIZE - CTL_HDR_SIZE, abi)
        .map_err(map_ctl_err)?;
    let abi_v2 = req.hdr.version == CTL_ABI_VERSION_V2;
    if write {
        validate_mib_write_abi(req.mib_idx, req.value, abi_v2).map_err(map_ctl_err)?;
    } else {
        validate_mib_read_abi(req.mib_idx, abi_v2).map_err(map_ctl_err)?;
    }
    let mut val = req.value;
    npu.mib_rw(req.mib_idx, write, &mut val)?;
    if !write {
        req.value = val;
        let body = encode_mib_req(&req);
        req.hdr = CtlHeader::new_versioned(
            req.hdr.version,
            0,
            GENERATION.load(Ordering::Relaxed),
            &body[CTL_HDR_SIZE..],
        );
        let out = encode_mib_req(&req);
        UserSlice::new(UserPtr::from_addr(arg), CTL_MIB_REQ_SIZE)
            .writer()
            .write_slice(&out)?;
    }
    Ok(())
}

fn handle_send_msg(cmd: u32, arg: usize) -> Result {
    if _IOC_SIZE(cmd) != CTL_SEND_MSG_REQ_SIZE {
        return Err(EINVAL);
    }
    let mut raw = KVec::<u8>::from_elem(0u8, CTL_SEND_MSG_REQ_SIZE, GFP_KERNEL)?;
    UserSlice::new(UserPtr::from_addr(arg), CTL_SEND_MSG_REQ_SIZE)
        .reader()
        .read_slice(&mut raw)?;
    let mut hdr_bytes = [0u8; CTL_HDR_SIZE];
    hdr_bytes.copy_from_slice(&raw[0..CTL_HDR_SIZE]);
    let hdr = decode_header(&hdr_bytes);
    let func_id = u32::from_le_bytes([raw[20], raw[21], raw[22], raw[23]]);
    let req_len = u32::from_le_bytes([raw[24], raw[25], raw[26], raw[27]]);
    let rsp_len = u32::from_le_bytes([raw[28], raw[29], raw[30], raw[31]]);
    validate_mbox_req(req_len, rsp_len).map_err(map_ctl_err)?;
    let req_end = CTL_HDR_SIZE + CTL_SEND_MSG_META_SIZE + (req_len as usize);
    let npu = tcb::NpuHandle::get()?;
    let abi = negotiated_abi(&npu);
    validate_header_abi(
        &hdr,
        &raw[CTL_HDR_SIZE..req_end],
        CTL_SEND_MSG_META_SIZE + CTL_MBOX_MAX_PAYLOAD,
        abi,
    )
    .map_err(map_ctl_err)?;
    let mut rsp = KVec::<u8>::from_elem(0u8, rsp_len as usize, GFP_KERNEL)?;
    let data_off = CTL_HDR_SIZE + CTL_SEND_MSG_META_SIZE;
    npu.send_msg(
        func_id as i32,
        &raw[data_off..data_off + (req_len as usize)],
        &mut rsp,
    )?;
    if rsp_len > 0 {
        let rsp_end = data_off + (rsp_len as usize);
        raw[data_off..rsp_end].copy_from_slice(&rsp);
        let new_hdr = CtlHeader::new_versioned(
            hdr.version,
            0,
            GENERATION.load(Ordering::Relaxed),
            &raw[CTL_HDR_SIZE..rsp_end],
        );
        raw[0..CTL_HDR_SIZE].copy_from_slice(&encode_header(&new_hdr));
        UserSlice::new(UserPtr::from_addr(arg), CTL_SEND_MSG_REQ_SIZE)
            .writer()
            .write_slice(&raw)?;
    }
    Ok(())
}

fn handle_dram_read(cmd: u32, arg: usize) -> Result {
    if _IOC_SIZE(cmd) != CTL_DRAM_REQ_SIZE {
        return Err(EINVAL);
    }
    let mut raw = [0u8; CTL_DRAM_REQ_SIZE];
    UserSlice::new(UserPtr::from_addr(arg), CTL_DRAM_REQ_SIZE)
        .reader()
        .read_slice(&mut raw)?;
    let req = decode_dram_req(&raw);
    let npu = tcb::NpuHandle::get()?;
    let abi = negotiated_abi(&npu);
    validate_header_abi(&req.hdr, &raw[CTL_HDR_SIZE..], CTL_DRAM_REQ_SIZE - CTL_HDR_SIZE, abi)
        .map_err(map_ctl_err)?;
    let win = validate_dram_read(req.window, req.offset, req.len).map_err(map_ctl_err)?;
    let data_addr = arg.checked_add(CTL_DRAM_REQ_SIZE).ok_or(EFAULT)?;
    let mut buf = KVec::<u8>::from_elem(0u8, req.len as usize, GFP_KERNEL)?;
    npu.dram_copy_ro(win as u32, req.offset, &mut buf)?;
    UserSlice::new(UserPtr::from_addr(data_addr), req.len as usize)
        .writer()
        .write_slice(&buf)
}

fn handle_dram_write(cmd: u32, arg: usize) -> Result {
    if _IOC_SIZE(cmd) != CTL_DRAM_REQ_SIZE {
        return Err(EINVAL);
    }
    let mut raw = [0u8; CTL_DRAM_REQ_SIZE];
    UserSlice::new(UserPtr::from_addr(arg), CTL_DRAM_REQ_SIZE)
        .reader()
        .read_slice(&mut raw)?;
    let req = decode_dram_req(&raw);
    let data_addr = arg.checked_add(CTL_DRAM_REQ_SIZE).ok_or(EFAULT)?;
    let meta_len = CTL_DRAM_REQ_SIZE - CTL_HDR_SIZE;
    if (req.len as usize) > CTL_DRAM_MAX_CHUNK {
        return Err(EMSGSIZE);
    }
    let total_payload = meta_len + (req.len as usize);
    let mut buf = KVec::<u8>::from_elem(0u8, total_payload, GFP_KERNEL)?;
    buf[0..meta_len].copy_from_slice(&raw[CTL_HDR_SIZE..]);
    UserSlice::new(UserPtr::from_addr(data_addr), req.len as usize)
        .reader()
        .read_slice(&mut buf[meta_len..])?;
    let npu = tcb::NpuHandle::get()?;
    let abi = negotiated_abi(&npu);
    validate_header_abi(&req.hdr, &buf, meta_len + CTL_DRAM_MAX_CHUNK, abi)
        .map_err(map_ctl_err)?;
    // v1 clients keep the v1 window set (DP_ArenaV2 stays rejected); only an
    // explicit v2 request on v2-negotiated firmware passes allow_v2 = true.
    let allow_v2 = req.hdr.version == CTL_ABI_VERSION_V2;
    let win = validate_dram_write(req.window, req.offset, req.len, allow_v2)
        .map_err(map_ctl_err)?;
    npu.dram_write_slot(win as u32, req.offset, &buf[meta_len..])
}

// Field declaration order guarantees safe teardown:
// 1) `_misc` stops new ioctls; 2) `_dbg_*` removes debugfs;
// 3) `_evt_wq` unregisters notifiers and drains `EVT_WQ`; 4) `_genl` unregisters `FAMILY`.
#[pin_data]
struct AirohaNpuCtlMod {
    #[pin]
    _misc: MiscDeviceRegistration<NpuCtlDev>,
    #[pin]
    _dbg_status: debugfs::File<StatusDebug>,
    _dbg_dir: debugfs::Dir,
    _evt_wq: tcb::EvtWqGuard,
    _genl: netlink::Registration,
}

impl kernel::InPlaceModule for AirohaNpuCtlMod {
    fn init(_module: &'static ThisModule) -> impl PinInit<Self, Error> {
        let dbg_dir = debugfs::Dir::new(c"airoha_npu_ctl");
        try_pin_init! {
            Self {
                _genl: FAMILY.register()?,
                _evt_wq: {
                    SHUTDOWN.store(false, Ordering::Release);
                    let guard = tcb::EvtWqGuard::new()?;
                    if let Ok(npu) = tcb::NpuHandle::get() {
                        npu.register_events()?;
                    }
                    guard
                },
                _dbg_status <- dbg_dir.read_only_file(c"status", StatusDebug),
                _dbg_dir: dbg_dir,
                _misc <- tcb::register_miscdev(MiscDeviceOptions { name: c"airoha-npu-ctl" }, NpuCtlDev),
            }? Error
        }
    }
}

module! {
    type: AirohaNpuCtlMod,
    name: "airoha_npu_ctl_rust",
    authors: ["XR1710G Rust NPU Team"],
    description: "Controlled Rust channel (/dev/airoha-npu-ctl) for Airoha EN7581 NPU",
    license: "GPL",
}
