//! Minimal Linux syscall glue for `xr-box` (audited TCB, 0 external crates):
//! 1. `ioctl(fd, request, arg)` for `/dev/airoha-npu-ctl`
//! 2. `AF_NETLINK` (`NETLINK_GENERIC` / `NETLINK_ROUTE`) sockets
//! 3. Native Linux `bpf(2)` syscall for pinned maps (zero `libbpf`)
//! 4. `clock_gettime(CLOCK_MONOTONIC)` & `SIGTERM`/`SIGINT` flag for clean teardown
//! 5. Minimal RAII `PerfCounter` via `perf_event_open(2)` for bounded on-demand PMUv3 audits

use std::ffi::CString;
use std::io;
use std::mem::size_of;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};

pub const NETLINK_ROUTE: i32 = 0;
pub const NETLINK_GENERIC: i32 = 16;
pub const BPF_ANY: u64 = 0;
pub const BPF_F_LOCK: u64 = 4;

pub const PERF_TYPE_HARDWARE: u32 = 0;
pub const PERF_TYPE_HW_CACHE: u32 = 3;
pub const PERF_COUNT_HW_CPU_CYCLES: u64 = 0;
pub const PERF_COUNT_HW_INSTRUCTIONS: u64 = 1;
pub const PERF_COUNT_HW_BRANCH_MISSES: u64 = 5;
pub const PERF_COUNT_HW_BUS_CYCLES: u64 = 6;
/// `PERF_COUNT_HW_CACHE_L1D | (PERF_COUNT_HW_CACHE_OP_READ << 8) | (PERF_COUNT_HW_CACHE_RESULT_MISS << 16)`
pub const PERF_COUNT_HW_CACHE_L1D_READ_MISS: u64 = 0x0001_0000;
/// `PERF_COUNT_HW_CACHE_LL | (PERF_COUNT_HW_CACHE_OP_READ << 8) | (PERF_COUNT_HW_CACHE_RESULT_MISS << 16)`
pub const PERF_COUNT_HW_CACHE_LL_READ_MISS: u64 = 0x0001_0002;

pub const PERF_EVENT_IOC_ENABLE: usize = 0x2400;
pub const PERF_EVENT_IOC_DISABLE: usize = 0x2401;
pub const PERF_EVENT_IOC_RESET: usize = 0x2403;
pub const PERF_FLAG_FD_CLOEXEC: usize = 8;

const PERF_ATTR_FLAG_DISABLED: u64 = 1 << 0;
const PERF_ATTR_FLAG_EXCLUDE_HV: u64 = 1 << 6;

const AF_NETLINK: i32 = 16;
const SOCK_RAW: i32 = 3;
const SOCK_NONBLOCK: i32 = 0o4000;
const SOCK_CLOEXEC: i32 = 0o2000000;
const SOL_SOCKET: i32 = 1;
const SO_RCVTIMEO: i32 = 20;
const SOL_NETLINK: i32 = 270;
const NETLINK_ADD_MEMBERSHIP: i32 = 1;
const CLOCK_MONOTONIC: i32 = 1;
const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const ENOENT: i32 = 2;
const ENOTDIR: i32 = 20;
const ELOOP: i32 = 40;
const EINVAL: i32 = 22;
const AT_FDCWD: i32 = -100;
const O_RDONLY: i32 = 0;
const O_NONBLOCK: i32 = 0o4000;
const O_CLOEXEC: i32 = 0o2000000;

#[cfg(target_arch = "aarch64")]
pub const O_DIRECTORY: i32 = 0o40000;
#[cfg(not(target_arch = "aarch64"))]
pub const O_DIRECTORY: i32 = 0o200000;

#[cfg(target_arch = "aarch64")]
pub const O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(target_arch = "aarch64"))]
pub const O_NOFOLLOW: i32 = 0o400000;

const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
const LOCK_UN: i32 = 8;

const EPOLL_CLOEXEC: i32 = 0o2000000;
const EPOLL_CTL_ADD: i32 = 1;
const EPOLLPRI: u32 = 0x002;
const EPOLLERR: u32 = 0x008;

const BPF_MAP_LOOKUP_ELEM: u32 = 1;
const BPF_MAP_UPDATE_ELEM: u32 = 2;
const BPF_MAP_DELETE_ELEM: u32 = 3;
const BPF_MAP_GET_NEXT_KEY: u32 = 4;
const BPF_OBJ_GET: u32 = 7;

#[cfg(target_arch = "aarch64")]
const SYS_BPF: isize = 280;
#[cfg(target_arch = "x86_64")]
const SYS_BPF: isize = 321;

#[cfg(target_arch = "aarch64")]
const SYS_PERF_EVENT_OPEN: isize = 241;
#[cfg(target_arch = "x86_64")]
const SYS_PERF_EVENT_OPEN: isize = 298;

static TERM_FLAG: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_term_sig(_sig: i32) {
    TERM_FLAG.store(true, Ordering::SeqCst);
}

#[repr(C)]
struct SockAddrNl { nl_family: u16, nl_pad: u16, nl_pid: u32, nl_groups: u32 }
#[repr(C)]
struct TimeVal { tv_sec: i64, tv_usec: i64 }
#[repr(C)]
struct TimeSpec { tv_sec: i64, tv_nsec: i64 }
#[repr(C)]
struct BpfAttrObj { pathname: u64, bpf_fd: u32, file_flags: u32 }
#[repr(C)]
struct BpfAttrMapElem { map_fd: u32, pad: u32, key: u64, value_or_next: u64, flags: u64 }
#[cfg(target_arch = "x86_64")]
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct EpollEvent { events: u32, data: u64 }
#[cfg(not(target_arch = "x86_64"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct EpollEvent { events: u32, data: u64 }

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PerfEventAttr {
    pub type_: u32,
    pub size: u32,
    pub config: u64,
    pub sample_period: u64,
    pub sample_type: u64,
    pub read_format: u64,
    pub flags: u64,
    pub _reserved: [u64; 10],
}

const _: () = assert!(size_of::<PerfEventAttr>() == 128);

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn epoll_create1(flags: i32) -> i32;
    fn epoll_ctl(epfd: i32, op: i32, fd: i32, event: *mut EpollEvent) -> i32;
    fn epoll_wait(epfd: i32, events: *mut EpollEvent, maxevents: i32, timeout: i32) -> i32;
    fn ioctl(fd: i32, request: usize, ...) -> i32;
    fn socket(domain: i32, ty: i32, protocol: i32) -> i32;
    fn bind(fd: i32, addr: *const SockAddrNl, addrlen: u32) -> i32;
    fn getsockname(fd: i32, addr: *mut SockAddrNl, addrlen: *mut u32) -> i32;
    fn setsockopt(fd: i32, level: i32, optname: i32, optval: *const u8, optlen: u32) -> i32;
    fn sendto(fd: i32, buf: *const u8, len: usize, flags: i32, dst: *const SockAddrNl, len2: u32) -> isize;
    fn recv(fd: i32, buf: *mut u8, len: usize, flags: i32) -> isize;
    fn recvfrom(
        fd: i32,
        buf: *mut u8,
        len: usize,
        flags: i32,
        src_addr: *mut SockAddrNl,
        addrlen: *mut u32,
    ) -> isize;
    fn openat(dirfd: i32, pathname: *const std::ffi::c_char, flags: i32, ...) -> i32;
    fn read(fd: i32, buf: *mut std::ffi::c_void, count: usize) -> isize;
    fn close(fd: i32) -> i32;
    fn syscall(num: isize, ...) -> isize;
    fn clock_gettime(clk_id: i32, tp: *mut TimeSpec) -> i32;
    fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
}

/// Install an async-signal-safe `SIGTERM`/`SIGINT` handler so daemons run teardown.
pub fn install_term_handler() {
    TERM_FLAG.store(false, Ordering::SeqCst);
    // SAFETY: `handle_term_sig` only performs an atomic store (async-signal-safe).
    unsafe {
        let _ = signal(SIGTERM, handle_term_sig);
        let _ = signal(SIGINT, handle_term_sig);
    }
}

pub fn term_requested() -> bool {
    TERM_FLAG.load(Ordering::SeqCst)
}

fn nl_kernel_addr() -> SockAddrNl {
    SockAddrNl { nl_family: AF_NETLINK as u16, nl_pad: 0, nl_pid: 0, nl_groups: 0 }
}

fn retry_eintr<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop { match f() { Err(e) if e.kind() == io::ErrorKind::Interrupted => continue, r => return r } }
}

/// Perform a Linux `ioctl` with a mutable byte buffer argument (retries on `EINTR`).
pub fn ioctl_mut(fd: RawFd, request: usize, buf: &mut [u8]) -> io::Result<i32> {
    if buf.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty ioctl buf"));
    }
    retry_eintr(|| {
        // SAFETY: `buf` is non-empty and valid for the duration of the syscall.
        let rc = unsafe { ioctl(fd, request, buf.as_mut_ptr()) };
        if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(rc) }
    })
}

/// Read Linux `CLOCK_MONOTONIC` in nanoseconds (matches `bpf_ktime_get_ns()`).
pub fn monotonic_ns() -> io::Result<u64> {
    let mut ts = TimeSpec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid writable `timespec`.
    if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((ts.tv_sec.max(0) as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec.max(0) as u64))
}

/// RAII wrapper around an `AF_NETLINK` socket (`NETLINK_GENERIC` / `NETLINK_ROUTE`).
pub struct NetlinkSocket { fd: RawFd }

impl NetlinkSocket {
    pub fn open_proto(proto: i32, nonblocking: bool) -> io::Result<Self> {
        let ty = SOCK_RAW | SOCK_CLOEXEC | if nonblocking { SOCK_NONBLOCK } else { 0 };
        // SAFETY: Standard Linux netlink socket creation with fixed constants.
        let fd = unsafe { socket(AF_NETLINK, ty, proto) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        let addr = nl_kernel_addr();
        // SAFETY: `addr` is an initialized `sockaddr_nl` with matching length.
        if unsafe { bind(fd, &addr, size_of::<SockAddrNl>() as u32) } < 0 {
            let err = io::Error::last_os_error();
            // SAFETY: `fd` was opened by `socket()` above and is owned exclusively here.
            unsafe { close(fd) };
            return Err(err);
        }
        Ok(Self { fd })
    }

    pub fn open_multicast(group_id: u32) -> io::Result<Self> {
        let sock = Self::open_proto(NETLINK_GENERIC, false)?;
        if group_id != 0 {
            // SAFETY: `group_id` is a valid 4-byte `u32` option value.
            let rc = unsafe {
                setsockopt(sock.fd, SOL_NETLINK, NETLINK_ADD_MEMBERSHIP, (&group_id as *const u32).cast::<u8>(), size_of::<u32>() as u32)
            };
            if rc < 0 { return Err(io::Error::last_os_error()); }
        }
        Ok(sock)
    }

    pub fn set_recv_timeout_ms(&self, ms: u64) -> io::Result<()> {
        let tv = TimeVal { tv_sec: (ms / 1000) as i64, tv_usec: ((ms % 1000) * 1000) as i64 };
        // SAFETY: `tv` is a valid initialized `timeval` of matching byte size.
        if unsafe { setsockopt(self.fd, SOL_SOCKET, SO_RCVTIMEO, (&tv as *const TimeVal).cast::<u8>(), size_of::<TimeVal>() as u32) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn send_msg(&self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty netlink msg")); }
        let kernel = nl_kernel_addr();
        retry_eintr(|| {
            // SAFETY: `buf` is valid for `buf.len()` bytes; `kernel` is a valid `sockaddr_nl`.
            let n = unsafe { sendto(self.fd, buf.as_ptr(), buf.len(), 0, &kernel, size_of::<SockAddrNl>() as u32) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        })
    }

    pub fn recv_msg(&self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty recv buf")); }
        retry_eintr(|| {
            // SAFETY: `buf` is a valid writable slice for `buf.len()` bytes.
            let n = unsafe { recv(self.fd, buf.as_mut_ptr(), buf.len(), 0) };
            if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
        })
    }

    /// Return the kernel-assigned bound `nl_pid` (portid) of this netlink socket.
    pub fn local_pid(&self) -> io::Result<u32> {
        let mut addr = SockAddrNl { nl_family: 0, nl_pad: 0, nl_pid: 0, nl_groups: 0 };
        let mut len = size_of::<SockAddrNl>() as u32;
        // SAFETY: `addr` and `len` are valid writable buffers matching `SockAddrNl`.
        let rc = unsafe { getsockname(self.fd, &mut addr, &mut len) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        if (len as usize) < size_of::<SockAddrNl>() || addr.nl_family != AF_NETLINK as u16 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected netlink sockaddr"));
        }
        Ok(addr.nl_pid)
    }

    /// Receive a netlink datagram together with sender `(src_pid, src_groups)`.
    pub fn recv_msg_from(&self, buf: &mut [u8]) -> io::Result<(usize, u32, u32)> {
        if buf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty recv buf"));
        }
        retry_eintr(|| {
            let mut src = SockAddrNl { nl_family: 0, nl_pad: 0, nl_pid: 0, nl_groups: 0 };
            let mut addrlen = size_of::<SockAddrNl>() as u32;
            // SAFETY: `buf`, `src`, and `addrlen` are valid writable buffers for `recvfrom`.
            let n = unsafe {
                recvfrom(self.fd, buf.as_mut_ptr(), buf.len(), 0, &mut src, &mut addrlen)
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            if (addrlen as usize) < size_of::<SockAddrNl>() || src.nl_family != AF_NETLINK as u16 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid netlink peer addr"));
            }
            Ok((n as usize, src.nl_pid, src.nl_groups))
        })
    }
}

fn open_dir_component_nofollow(dir_fd: RawFd, c_part: &CString) -> io::Result<RawFd> {
    // SAFETY: `dir_fd` is an open directory FD and `c_part` is NUL-terminated.
    let next_fd = unsafe {
        openat(dir_fd, c_part.as_ptr(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
    };
    if next_fd >= 0 {
        return Ok(next_fd);
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(ENOTDIR) {
        // Linux may return ENOTDIR instead of ELOOP for O_DIRECTORY | O_NOFOLLOW on a symlink.
        // Probe without O_DIRECTORY on the error path only to report ELOOP accurately.
        // SAFETY: `dir_fd` and `c_part` remain valid; O_NONBLOCK prevents FIFO hang,
        // and any opened non-dir FD is closed immediately.
        let probe = unsafe {
            openat(
                dir_fd,
                c_part.as_ptr(),
                O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
            )
        };
        if probe >= 0 {
            // SAFETY: `probe` is exclusively owned here and not a directory.
            unsafe { close(probe) };
        } else {
            let pe = io::Error::last_os_error();
            if pe.raw_os_error() == Some(ELOOP) {
                return Err(pe);
            }
        }
    }
    Err(err)
}

/// Open a regular file strictly without following symlinks in ANY component of `rel_path`
/// under `anchor` using step-by-step `openat(dirfd, component, O_NOFOLLOW | O_CLOEXEC)`
/// (eliminates parent-directory symlink escapes and TOCTOU races).
pub fn open_readonly_no_symlinks(anchor: &str, rel_path: &str) -> io::Result<std::fs::File> {
    use std::os::fd::FromRawFd;

    if rel_path.is_empty() || rel_path.starts_with('/') || rel_path.contains('\0') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid relative path"));
    }
    let anchor_str = if anchor.is_empty() { "/" } else { anchor };
    let c_anchor = CString::new(anchor_str)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in anchor"))?;
    let parts: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty relative path"));
    }
    for part in &parts {
        if *part == "." || *part == ".." {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "path traversal rejected"));
        }
    }

    // SAFETY: `c_anchor` is NUL-terminated; flags are fixed read-only directory flags.
    let mut dir_fd = unsafe {
        openat(AT_FDCWD, c_anchor.as_ptr(), O_RDONLY | O_DIRECTORY | O_CLOEXEC)
    };
    if dir_fd < 0 {
        return Err(io::Error::last_os_error());
    }

    for (idx, part) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        let c_part = match CString::new(*part) {
            Ok(c) => c,
            Err(_) => {
                // SAFETY: `dir_fd` is exclusively owned here.
                unsafe { close(dir_fd) };
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path segment"));
            }
        };
        let res = if is_last {
            // SAFETY: `dir_fd` is an open directory FD and `c_part` is NUL-terminated.
            // O_NONBLOCK prevents blocking forever if leaf is a FIFO before fstat rejects it.
            let fd = unsafe {
                openat(
                    dir_fd,
                    c_part.as_ptr(),
                    O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
                )
            };
            if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(fd) }
        } else {
            open_dir_component_nofollow(dir_fd, &c_part)
        };
        // SAFETY: `dir_fd` is exclusively owned here and replaced or returned on error.
        unsafe { close(dir_fd) };
        dir_fd = res?;
    }

    // SAFETY: `dir_fd` is exclusively owned here and transferred to `std::fs::File`.
    let file = unsafe { std::fs::File::from_raw_fd(dir_fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "non-regular file rejected"));
    }
    Ok(file)
}

/// Verify every component of `rel_path` under `anchor` is a real non-symlink directory
/// via `openat(..., O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`.
pub fn verify_dir_no_symlinks(anchor: &str, rel_path: &str) -> io::Result<()> {
    if rel_path.is_empty() || rel_path.starts_with('/') || rel_path.contains('\0') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid relative dir"));
    }
    let anchor_str = if anchor.is_empty() { "/" } else { anchor };
    let c_anchor = CString::new(anchor_str)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in anchor"))?;
    let parts: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return Ok(());
    }
    for part in &parts {
        if *part == "." || *part == ".." {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "path traversal rejected"));
        }
    }
    // SAFETY: `c_anchor` is NUL-terminated.
    let mut dir_fd = unsafe {
        openat(AT_FDCWD, c_anchor.as_ptr(), O_RDONLY | O_DIRECTORY | O_CLOEXEC)
    };
    if dir_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    for part in &parts {
        let c_part = match CString::new(*part) {
            Ok(c) => c,
            Err(_) => {
                // SAFETY: `dir_fd` is exclusively owned here.
                unsafe { close(dir_fd) };
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path segment"));
            }
        };
        let res = open_dir_component_nofollow(dir_fd, &c_part);
        // SAFETY: `dir_fd` is exclusively owned here.
        unsafe { close(dir_fd) };
        dir_fd = res?;
    }
    // SAFETY: `dir_fd` is exclusively owned here.
    unsafe { close(dir_fd) };
    Ok(())
}

pub fn is_eloop(err: &io::Error) -> bool {
    err.raw_os_error() == Some(ELOOP)
}

impl Drop for NetlinkSocket {
    fn drop(&mut self) {
        // SAFETY: `self.fd` is exclusively owned by this `NetlinkSocket`.
        unsafe { close(self.fd) };
    }
}

/// RAII wrapper around a Linux BPF map file descriptor.
pub struct BpfMapFd { fd: RawFd }

impl Drop for BpfMapFd {
    fn drop(&mut self) {
        // SAFETY: `self.fd` is exclusively owned by this `BpfMapFd`.
        unsafe { close(self.fd) };
    }
}

fn bpf_map_op(cmd: u32, fd: RawFd, key: u64, val: u64, flags: u64) -> io::Result<()> {
    let attr = BpfAttrMapElem { map_fd: fd as u32, pad: 0, key, value_or_next: val, flags };
    retry_eintr(|| {
        // SAFETY: Caller guarantees pointers in `key`/`val` remain live during `bpf(2)`.
        let rc = unsafe { syscall(SYS_BPF, cmd as usize, &attr as *const BpfAttrMapElem, size_of::<BpfAttrMapElem>()) };
        if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    })
}

/// Open a pinned BPF map under `/sys/fs/bpf/...` via `bpf(BPF_OBJ_GET)`.
pub fn bpf_obj_get(path: &str) -> io::Result<BpfMapFd> {
    if path.is_empty() || path.len() > 256 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid bpf path len"));
    }
    let cpath = CString::new(path).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let attr = BpfAttrObj { pathname: cpath.as_ptr() as u64, bpf_fd: 0, file_flags: 0 };
    // SAFETY: `cpath` stays alive and NUL-terminated for the syscall duration.
    let fd = unsafe { syscall(SYS_BPF, BPF_OBJ_GET as usize, &attr as *const BpfAttrObj, size_of::<BpfAttrObj>()) };
    if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(BpfMapFd { fd: fd as RawFd }) }
}

pub fn bpf_map_lookup_elem_flags(map: &BpfMapFd, key: &[u8], value: &mut [u8], flags: u64) -> io::Result<()> {
    if key.is_empty() || value.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty key/value")); }
    bpf_map_op(BPF_MAP_LOOKUP_ELEM, map.fd, key.as_ptr() as u64, value.as_mut_ptr() as u64, flags)
}
pub fn bpf_map_lookup_elem(map: &BpfMapFd, key: &[u8], value: &mut [u8]) -> io::Result<()> { bpf_map_lookup_elem_flags(map, key, value, 0) }
pub fn bpf_map_update_elem(map: &BpfMapFd, key: &[u8], value: &[u8], flags: u64) -> io::Result<()> {
    if key.is_empty() || value.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty key/value")); }
    bpf_map_op(BPF_MAP_UPDATE_ELEM, map.fd, key.as_ptr() as u64, value.as_ptr() as u64, flags)
}

pub fn bpf_map_delete_elem(map: &BpfMapFd, key: &[u8]) -> io::Result<bool> {
    if key.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty key")); }
    match bpf_map_op(BPF_MAP_DELETE_ELEM, map.fd, key.as_ptr() as u64, 0, 0) {
        Ok(()) => Ok(true),
        Err(e) if e.raw_os_error() == Some(ENOENT) => Ok(false),
        Err(e) => Err(e),
    }
}

pub fn bpf_map_get_next_key(map: &BpfMapFd, key: Option<&[u8]>, next_key: &mut [u8]) -> io::Result<bool> {
    if next_key.is_empty() || key.is_some_and(|k| k.is_empty()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty key buffer"));
    }
    match bpf_map_op(BPF_MAP_GET_NEXT_KEY, map.fd, key.map_or(0, |k| k.as_ptr() as u64), next_key.as_mut_ptr() as u64, 0) {
        Ok(()) => Ok(true),
        Err(e) if e.raw_os_error() == Some(ENOENT) => Ok(false),
        Err(e) => Err(e),
    }
}

/// RAII wrapper around an exclusive non-blocking `flock(2)` file lock.
///
/// Opens the lock file with `O_NOFOLLOW` (via `std::fs::OpenOptions`, which sets
/// `O_CLOEXEC` on Linux) to prevent symlink following and descriptor leaks.
pub struct FileLock {
    file: std::fs::File,
}

impl FileLock {
    fn open_lock_file(path: &str) -> io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        if path.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty lock path"));
        }
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(O_NOFOLLOW)
            .open(path)
    }

    /// Acquire a blocking exclusive `flock(2)` file lock (retrying on `EINTR`).
    pub fn lock_exclusive(path: &str) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        let file = Self::open_lock_file(path)?;
        let lock = Self { file };
        retry_eintr(|| {
            // SAFETY: `lock.file` owns a valid file descriptor for the duration of `flock`.
            let rc = unsafe { flock(lock.file.as_raw_fd(), LOCK_EX) };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })?;
        Ok(lock)
    }

    /// Acquire a non-blocking exclusive `flock(2)` file lock (retrying on `EINTR`).
    pub fn try_lock_exclusive(path: &str) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        let file = Self::open_lock_file(path)?;
        let lock = Self { file };
        retry_eintr(|| {
            // SAFETY: `lock.file` owns a valid file descriptor for the duration of `flock`.
            let rc = unsafe { flock(lock.file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })?;
        Ok(lock)
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let _ = retry_eintr(|| {
            // SAFETY: `self.file` is exclusively owned; `File`'s drop closes the fd after `flock`.
            let rc = unsafe { flock(self.file.as_raw_fd(), LOCK_UN) };
            if rc < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

/// RAII wrapper around Linux `epoll(EPOLLPRI | EPOLLERR)` for cgroup v2 `memory.events`.
pub struct MemoryEventsWatcher {
    epfd: RawFd,
    /// Kept alive so the watched `memory.events` fd stays registered for the watcher's lifetime.
    _evfile: std::fs::File,
}

impl MemoryEventsWatcher {
    pub fn open(path: &str) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        if path.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty memory.events path"));
        }
        let evfile = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(path)?;
        // SAFETY: Fixed flag `EPOLL_CLOEXEC`.
        let epfd = unsafe { epoll_create1(EPOLL_CLOEXEC) };
        if epfd < 0 {
            return Err(io::Error::last_os_error());
        }
        let evfd = evfile.as_raw_fd();
        let watcher = Self { epfd, _evfile: evfile };
        let mut ev = EpollEvent { events: EPOLLPRI | EPOLLERR, data: evfd as u64 };
        // SAFETY: `watcher.epfd` and `evfd` are valid descriptors; `ev` is valid.
        let rc = unsafe { epoll_ctl(watcher.epfd, EPOLL_CTL_ADD, evfd, &mut ev) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(watcher)
    }

    /// Block up to `timeout_ms` waiting for `EPOLLPRI` or `EPOLLERR`.
    /// Rejects `timeout_ms < -1` with `EINVAL`.
    /// Returns `Ok(true)` if an event fired, `Ok(false)` on timeout.
    pub fn wait_event(&self, timeout_ms: i32) -> io::Result<bool> {
        if timeout_ms < -1 {
            return Err(io::Error::from_raw_os_error(EINVAL));
        }
        let deadline = if timeout_ms > 0 {
            Some(std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64))
        } else {
            None
        };
        let mut ev = EpollEvent { events: 0, data: 0 };
        loop {
            let rem_ms = match deadline {
                Some(dl) => match dl.checked_duration_since(std::time::Instant::now()) {
                    Some(rem) if !rem.is_zero() => {
                        (rem.as_millis().min(i32::MAX as u128) as i32).max(1)
                    }
                    _ => return Ok(false),
                },
                None => timeout_ms,
            };
            // SAFETY: `self.epfd` is valid and `ev` points to writable memory for 1 event.
            let n = unsafe { epoll_wait(self.epfd, &mut ev, 1, rem_ms) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            return Ok(n > 0);
        }
    }
}

impl Drop for MemoryEventsWatcher {
    fn drop(&mut self) {
        // SAFETY: `self.epfd` is exclusively owned by this `MemoryEventsWatcher`; `evfile` closes automatically.
        unsafe {
            let _ = close(self.epfd);
        }
    }
}

/// RAII wrapper around a Linux `perf_event_open(2)` hardware counter FD.
///
/// Always opened with `PERF_FLAG_FD_CLOEXEC`, `disabled = 1`, `exclude_hv = 1`,
/// and disabled + closed on `Drop` so counters never linger after completion or error.
pub struct PerfCounter {
    fd: RawFd,
}

impl PerfCounter {
    fn open_raw(event_type: u32, config: u64, pid: i32, cpu: i32) -> io::Result<Self> {
        let attr = PerfEventAttr {
            type_: event_type,
            size: size_of::<PerfEventAttr>() as u32,
            config,
            sample_period: 0,
            sample_type: 0,
            read_format: 0,
            flags: PERF_ATTR_FLAG_DISABLED | PERF_ATTR_FLAG_EXCLUDE_HV,
            _reserved: [0u64; 10],
        };
        // SAFETY: `attr` is a valid 128-byte `perf_event_attr` (`PERF_ATTR_SIZE_VER7`)
        // with `attr.size` set to `size_of::<PerfEventAttr>()`; `group_fd = -1`,
        // `flags = PERF_FLAG_FD_CLOEXEC`.
        let fd = unsafe {
            syscall(
                SYS_PERF_EVENT_OPEN,
                &attr as *const PerfEventAttr,
                pid as isize,
                cpu as isize,
                -1isize,
                PERF_FLAG_FD_CLOEXEC,
            )
        };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self { fd: fd as RawFd })
        }
    }

    /// Open a system-wide per-CPU hardware counter (`pid = -1`, `cpu >= 0`).
    pub fn open_system(event_type: u32, config: u64, cpu: i32) -> io::Result<Self> {
        if cpu < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "perf_event_open system mode requires cpu >= 0",
            ));
        }
        Self::open_raw(event_type, config, -1, cpu)
    }

    /// Open a self-process hardware counter (`pid = 0`, `cpu = -1`).
    pub fn open_self(event_type: u32, config: u64) -> io::Result<Self> {
        Self::open_raw(event_type, config, 0, -1)
    }

    /// Reset counter to 0 and enable counting.
    pub fn reset_and_enable(&self) -> io::Result<()> {
        retry_eintr(|| {
            // SAFETY: `self.fd` is a valid perf_event FD; arg 0 means this event only.
            let rc = unsafe { ioctl(self.fd, PERF_EVENT_IOC_RESET, 0usize) };
            if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
        })?;
        retry_eintr(|| {
            // SAFETY: `self.fd` is a valid perf_event FD; arg 0 means this event only.
            let rc = unsafe { ioctl(self.fd, PERF_EVENT_IOC_ENABLE, 0usize) };
            if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
        })
    }

    /// Disable counting without closing the FD.
    pub fn disable(&self) -> io::Result<()> {
        retry_eintr(|| {
            // SAFETY: `self.fd` is a valid perf_event FD; arg 0 means this event only.
            let rc = unsafe { ioctl(self.fd, PERF_EVENT_IOC_DISABLE, 0usize) };
            if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
        })
    }

    /// Read the raw 64-bit hardware counter value.
    pub fn read_u64(&self) -> io::Result<u64> {
        let mut buf = [0u8; 8];
        let n = retry_eintr(|| {
            // SAFETY: `self.fd` is a valid perf_event FD and `buf` is 8 writable bytes.
            let r = unsafe { read(self.fd, buf.as_mut_ptr().cast::<std::ffi::c_void>(), buf.len()) };
            if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r as usize) }
        })?;
        if n != buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short read from perf_event FD",
            ));
        }
        Ok(u64::from_ne_bytes(buf))
    }
}

impl Drop for PerfCounter {
    fn drop(&mut self) {
        // SAFETY: `self.fd` is exclusively owned by this `PerfCounter`.
        unsafe {
            let _ = ioctl(self.fd, PERF_EVENT_IOC_DISABLE, 0usize);
            let _ = close(self.fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uapi_sizes_and_input_validation() {
        assert_eq!(size_of::<SockAddrNl>(), 12);
        assert_eq!(size_of::<BpfAttrObj>(), 16);
        assert_eq!(size_of::<BpfAttrMapElem>(), 32);
        #[cfg(target_arch = "x86_64")]
        assert_eq!(size_of::<EpollEvent>(), 12);
        #[cfg(not(target_arch = "x86_64"))]
        assert_eq!(size_of::<EpollEvent>(), 16);
        assert!(monotonic_ns().unwrap() > 0);
        assert!(!term_requested());
        assert!(bpf_obj_get("").is_err());
        assert!(bpf_obj_get("/bad\0path").is_err());
    }

    #[test]
    fn file_lock_exclusive_conflict_and_release() {
        let path = std::env::temp_dir().join(format!("xr-sys-flock-{}.lock", std::process::id()));
        let s = path.to_str().unwrap();
        let _ = std::fs::remove_file(&path);
        {
            let _l1 = FileLock::try_lock_exclusive(s).expect("first lock succeeds");
            let err = FileLock::try_lock_exclusive(s).err().expect("second lock must fail");
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        }
        let _l2 = FileLock::try_lock_exclusive(s).expect("lock succeeds after drop");
        drop(_l2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn file_lock_rejects_symlink() {
        let base = std::env::temp_dir().join(format!("xr-sys-flock-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let target = base.join("target.lock");
        let link = base.join("link.lock");
        std::fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(FileLock::try_lock_exclusive(link.to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn memory_events_watcher_rejects_empty_and_missing() {
        assert!(MemoryEventsWatcher::open("").is_err());
        assert!(MemoryEventsWatcher::open("/nonexistent/xr-sys-memory.events").is_err());
    }

    #[test]
    fn file_lock_blocking_and_epoll_wait_pipe_smoke() {
        use std::os::fd::FromRawFd;

        extern "C" {
            fn pipe(fds: *mut i32) -> i32;
            fn write(fd: i32, buf: *const std::ffi::c_void, count: usize) -> isize;
        }
        const EPOLLIN: u32 = 0x001;

        // Blocking lock acquire + drop + re-acquire.
        let lock_path = std::env::temp_dir().join(format!("xr-sys-flock-blk-{}.lock", std::process::id()));
        let s = lock_path.to_str().unwrap();
        let _ = std::fs::remove_file(&lock_path);
        {
            let _l1 = FileLock::lock_exclusive(s).expect("blocking lock succeeds");
            let err = FileLock::try_lock_exclusive(s).err().expect("try_lock must fail while held");
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        }
        let _l2 = FileLock::lock_exclusive(s).expect("blocking lock succeeds after drop");
        drop(_l2);
        let _ = std::fs::remove_file(&lock_path);

        // Real epoll_wait smoke test with anonymous pipe: timeout when empty, ready after 1 B write.
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element i32 array for `pipe(2)`.
        assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0);
        let rfd = fds[0];
        let wfd = fds[1];
        // SAFETY: Fixed `EPOLL_CLOEXEC` flag.
        let epfd = unsafe { epoll_create1(EPOLL_CLOEXEC) };
        assert!(epfd >= 0);

        let mut reg = EpollEvent { events: EPOLLIN | EPOLLERR, data: rfd as u64 };
        // SAFETY: `epfd` and `rfd` are valid open descriptors.
        assert_eq!(unsafe { epoll_ctl(epfd, EPOLL_CTL_ADD, rfd, &mut reg) }, 0);

        // Empty pipe times out in 10ms -> 0 events.
        let mut out = EpollEvent { events: 0, data: 0 };
        // SAFETY: `epfd` is valid and `out` is writable for 1 event.
        let n_empty = unsafe { epoll_wait(epfd, &mut out, 1, 10) };
        assert_eq!(n_empty, 0, "empty pipe must time out with 0 events");

        // Write 1 byte -> epoll_wait returns 1 ready event.
        let byte: u8 = 0x42;
        // SAFETY: `wfd` is valid and `&byte` is 1 readable byte.
        assert_eq!(unsafe { write(wfd, (&byte as *const u8).cast(), 1) }, 1);
        let n_ready = unsafe { epoll_wait(epfd, &mut out, 1, 100) };
        assert_eq!(n_ready, 1, "pipe with 1 byte must wake epoll_wait");

        // Verify MemoryEventsWatcher::wait_event rejects timeout_ms < -1 with EINVAL.
        // SAFETY: `rfd` is owned exclusively and transferred to `File`; `epfd` is owned by `watcher`.
        let watcher = MemoryEventsWatcher {
            epfd,
            _evfile: unsafe { std::fs::File::from_raw_fd(rfd) },
        };
        let err_neg = watcher.wait_event(-2).unwrap_err();
        assert_eq!(err_neg.raw_os_error(), Some(EINVAL));
        drop(watcher);
        // SAFETY: `wfd` is still open and exclusively owned here.
        unsafe {
            let _ = close(wfd);
        }
    }

    #[test]
    fn perf_event_attr_layout_and_counter_lifecycle() {
        assert_eq!(size_of::<PerfEventAttr>(), 128);
        let attr = PerfEventAttr {
            type_: PERF_TYPE_HARDWARE,
            size: size_of::<PerfEventAttr>() as u32,
            config: PERF_COUNT_HW_CPU_CYCLES,
            sample_period: 0,
            sample_type: 0,
            read_format: 0,
            flags: PERF_ATTR_FLAG_DISABLED | PERF_ATTR_FLAG_EXCLUDE_HV,
            _reserved: [0u64; 10],
        };
        let base = (&attr as *const PerfEventAttr) as usize;
        assert_eq!((&attr.type_ as *const u32) as usize - base, 0);
        assert_eq!((&attr.size as *const u32) as usize - base, 4);
        assert_eq!((&attr.config as *const u64) as usize - base, 8);
        assert_eq!((&attr.flags as *const u64) as usize - base, 40);
        assert_eq!(PERF_ATTR_FLAG_DISABLED, 0x1);
        assert_eq!(PERF_ATTR_FLAG_EXCLUDE_HV, 0x40);

        // Negative CPU must be rejected before syscall in system mode.
        assert_eq!(
            PerfCounter::open_system(PERF_TYPE_HARDWARE, PERF_COUNT_HW_CPU_CYCLES, -1)
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::InvalidInput)
        );

        // Opening a self counter either succeeds (and safely resets/enables/reads/drops)
        // or returns an OS error (EACCES/EPERM/ENOENT/EOPNOTSUPP) without panicking.
        if let Ok(counter) = PerfCounter::open_self(PERF_TYPE_HARDWARE, PERF_COUNT_HW_INSTRUCTIONS) {
            let _ = counter.reset_and_enable();
            let _ = counter.disable();
            let _ = counter.read_u64();
            drop(counter);
        }
    }

    #[test]
    fn open_readonly_no_symlinks_blocks_parent_and_leaf_symlinks() {
        let base = std::env::temp_dir().join(format!("xr-sys-openat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real_dir = base.join("real");
        let anchor = base.join("sr");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::create_dir_all(anchor.join("a/b")).unwrap();
        std::fs::write(real_dir.join("ok.txt"), b"hello").unwrap();
        std::fs::write(anchor.join("a/b/ok.txt"), b"ok").unwrap();
        std::os::unix::fs::symlink(&real_dir, anchor.join("a/symdir")).unwrap();
        std::os::unix::fs::symlink(real_dir.join("ok.txt"), anchor.join("a/b/symleaf")).unwrap();

        let anchor_s = anchor.to_str().unwrap();
        assert!(open_readonly_no_symlinks(anchor_s, "a/b/ok.txt").is_ok());
        assert!(verify_dir_no_symlinks(anchor_s, "a/b").is_ok());
        let parent_err = open_readonly_no_symlinks(anchor_s, "a/symdir/ok.txt").unwrap_err();
        assert!(is_eloop(&parent_err), "expected ELOOP for parent symlink, got {parent_err:?}");
        let leaf_err = open_readonly_no_symlinks(anchor_s, "a/b/symleaf").unwrap_err();
        assert!(is_eloop(&leaf_err), "expected ELOOP for leaf symlink, got {leaf_err:?}");
        assert!(is_eloop(&verify_dir_no_symlinks(anchor_s, "a/symdir").unwrap_err()));
        assert!(open_readonly_no_symlinks(anchor_s, "a/../a/b/ok.txt").is_err());

        // FIFO MUST fail immediately without blocking (O_NONBLOCK + fstat regular-file check).
        extern "C" {
            fn mkfifo(pathname: *const std::ffi::c_char, mode: u32) -> i32;
        }
        let fifo = anchor.join("a/b/pipe.fifo");
        let c_fifo = CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: `c_fifo` is NUL-terminated with mode 0600 inside our temp dir.
        assert_eq!(unsafe { mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let fifo_err = open_readonly_no_symlinks(anchor_s, "a/b/pipe.fifo").unwrap_err();
        assert_eq!(fifo_err.kind(), io::ErrorKind::InvalidInput);
        // FIFO in an intermediate directory slot also fails immediately without blocking.
        let fifo_dir_err = open_readonly_no_symlinks(anchor_s, "a/b/pipe.fifo/x").unwrap_err();
        assert_eq!(fifo_dir_err.raw_os_error(), Some(ENOTDIR));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn netlink_local_pid_nonzero_on_bound_socket() {
        if let Ok(sock) = NetlinkSocket::open_proto(NETLINK_GENERIC, true) {
            assert!(sock.local_pid().unwrap() > 0);
        }
    }
}
