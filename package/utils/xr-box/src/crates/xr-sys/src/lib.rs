//! Minimal Linux syscall glue for `xr-box`.
//!
//! Audited TCB scope: ONLY two Linux kernel interfaces that cannot be expressed
//! in safe Rust `std`:
//! 1. `ioctl(fd, request, arg)` for `/dev/airoha-npu-ctl`
//! 2. `AF_NETLINK` (`NETLINK_GENERIC`) multicast socket for `airoha-npu-evt`
//!
//! All framing, CRC32, MIB whitelist validation, CLI, and state machines live
//! in `#![forbid(unsafe_code)]` crate `xr-box`.

use std::io;
use std::os::fd::RawFd;

const AF_NETLINK: i32 = 16;
const SOCK_RAW: i32 = 3;
const SOCK_CLOEXEC: i32 = 0o2000000;
const NETLINK_GENERIC: i32 = 16;
const SOL_NETLINK: i32 = 270;
const NETLINK_ADD_MEMBERSHIP: i32 = 1;

#[repr(C)]
struct SockAddrNl {
    nl_family: u16,
    nl_pad: u16,
    nl_pid: u32,
    nl_groups: u32,
}

extern "C" {
    fn ioctl(fd: i32, request: usize, ...) -> i32;
    fn socket(domain: i32, ty: i32, protocol: i32) -> i32;
    fn bind(fd: i32, addr: *const SockAddrNl, addrlen: u32) -> i32;
    fn setsockopt(fd: i32, level: i32, optname: i32, optval: *const u8, optlen: u32) -> i32;
    fn recv(fd: i32, buf: *mut u8, len: usize, flags: i32) -> isize;
    fn close(fd: i32) -> i32;
}

/// Perform a Linux `ioctl` with a mutable byte buffer argument.
pub fn ioctl_mut(fd: RawFd, request: usize, buf: &mut [u8]) -> io::Result<i32> {
    // SAFETY: `buf.as_mut_ptr()` is valid for the duration of the syscall and
    // callers pass a fixed-size `#[repr(C)]` request buffer matching `request`.
    let rc = unsafe { ioctl(fd, request, buf.as_mut_ptr()) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

/// RAII wrapper around an `AF_NETLINK` (`NETLINK_GENERIC`) multicast listener.
pub struct NetlinkSocket {
    fd: RawFd,
}

impl NetlinkSocket {
    pub fn open_multicast(group_id: u32) -> io::Result<Self> {
        // SAFETY: Standard POSIX/Linux socket creation with fixed integer constants.
        let fd = unsafe { socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, NETLINK_GENERIC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let addr = SockAddrNl {
            nl_family: AF_NETLINK as u16,
            nl_pad: 0,
            nl_pid: 0,
            nl_groups: 0,
        };
        // SAFETY: `addr` is a properly initialized `sockaddr_nl` with matching length.
        if unsafe { bind(fd, &addr, std::mem::size_of::<SockAddrNl>() as u32) } < 0 {
            let err = io::Error::last_os_error();
            unsafe { close(fd) };
            return Err(err);
        }
        if group_id != 0 {
            // SAFETY: `group_id` is a valid 4-byte `u32` option value.
            let rc = unsafe {
                setsockopt(
                    fd,
                    SOL_NETLINK,
                    NETLINK_ADD_MEMBERSHIP,
                    (&group_id as *const u32).cast::<u8>(),
                    std::mem::size_of::<u32>() as u32,
                )
            };
            if rc < 0 {
                let err = io::Error::last_os_error();
                unsafe { close(fd) };
                return Err(err);
            }
        }
        Ok(Self { fd })
    }

    pub fn recv_msg(&self, buf: &mut [u8]) -> io::Result<usize> {
        // SAFETY: `buf` is a valid writable slice for `buf.len()` bytes.
        let n = unsafe { recv(self.fd, buf.as_mut_ptr(), buf.len(), 0) };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
}

impl Drop for NetlinkSocket {
    fn drop(&mut self) {
        // SAFETY: `self.fd` is exclusively owned by this `NetlinkSocket`.
        unsafe {
            close(self.fd);
        }
    }
}
