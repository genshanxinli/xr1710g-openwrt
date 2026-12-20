#![forbid(unsafe_code)]
//! Wire-intercepting in-memory `xr_sys` shim for U1 (`xr-box`) <-> K2 (`ctl_core`) <-> N0
//! (`npu-abi-spec`) protocol replay tests.
//!
//! Allows the unmodified `package/utils/xr-box/src/crates/xr-box/src/transport.rs`
//! (`DeviceTransport` + `build_*_frame`) to emit real wire bytes into `ioctl_mut`, which
//! this shim forwards directly to a thread-local K2 virtual kernel dispatcher.

use std::cell::RefCell;
use std::io;
use std::os::fd::RawFd;

type IoctlHandler = Box<dyn FnMut(usize, &mut [u8]) -> io::Result<()>>;

thread_local! {
    static IOCTL_HANDLER: RefCell<Option<IoctlHandler>> = RefCell::new(None);
}

/// Install a thread-local ioctl handler for the duration of `f`.
pub fn with_ioctl_handler<F, R, H>(handler: H, f: F) -> R
where
    H: FnMut(usize, &mut [u8]) -> io::Result<()> + 'static,
    F: FnOnce() -> R,
{
    IOCTL_HANDLER.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(handler));
    });
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            IOCTL_HANDLER.with(|slot| {
                *slot.borrow_mut() = None;
            });
        }
    }
    let _guard = ResetGuard;
    f()
}

/// Signature-compatible `xr_sys::ioctl_mut` intercepted by the E2E wire harness.
pub fn ioctl_mut(_fd: RawFd, request: usize, buf: &mut [u8]) -> io::Result<i32> {
    if buf.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty ioctl buf",
        ));
    }
    IOCTL_HANDLER.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let handler = borrow
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "no E2E ioctl handler installed"))?;
        handler(request, buf).map(|()| 0)
    })
}

/// Signature-compatible stub for `xr_sys::NetlinkSocket` used by `transport.rs`.
pub struct NetlinkSocket {
    group_id: u32,
}

impl NetlinkSocket {
    pub fn open_multicast(group_id: u32) -> io::Result<Self> {
        Ok(Self { group_id })
    }

    pub fn recv_msg(&self, buf: &mut [u8]) -> io::Result<usize> {
        let _ = (self.group_id, buf);
        Ok(0)
    }
}
