// SPDX-License-Identifier: GPL-2.0-only
//! XR-38: read-only AN7581 silicon probe (Rust-for-Linux 7.4).

use core::ffi::c_void;
use kernel::{
    bindings,
    debugfs::{Dir, File, Writer},
    fmt,
    prelude::*,
};

/// Pure-logic HL-07 deny-list and probe table: strictly 0 unsafe.
#[forbid(unsafe_code)]
mod policy {
    pub(crate) struct ProbeReg {
        pub(crate) name: &'static str,
        pub(crate) offset: u32,
    }

    pub(crate) struct ProbeBlock {
        pub(crate) name: &'static str,
        pub(crate) base: u64,
        pub(crate) window: u32,
        pub(crate) confirmed: bool,
        pub(crate) evidence: &'static str,
        pub(crate) regs: &'static [ProbeReg],
    }

    pub(crate) struct DeniedRange {
        pub(crate) start: u64,
        pub(crate) end: u64,
    }

    pub(crate) const HL07_DENIED: &[DeniedRange] = &[
        DeniedRange { start: 0x1fbf_0000, end: 0x1fbf_0800 },
        DeniedRange { start: 0x1fbf_8000, end: 0x1fbf_8300 },
        DeniedRange { start: 0x1fa5_a000, end: 0x1fa5_d000 },
        DeniedRange { start: 0x1fbe_3400, end: 0x1fbe_3500 },
        DeniedRange { start: 0x1fc0_0000, end: 0x1fc8_0000 },
    ];

    pub(crate) const fn block_denied(base: u64, window: u32) -> bool {
        let Some(end) = base.checked_add(window as u64) else {
            return true;
        };
        let mut i = 0;
        while i < HL07_DENIED.len() {
            let d = &HL07_DENIED[i];
            if base < d.end && end > d.start {
                return true;
            }
            i += 1;
        }
        false
    }

    const SOE_REGS: &[ProbeReg] = &[
        ProbeReg { name: "soe_ctrl", offset: 0x000 },
        ProbeReg { name: "soe_status", offset: 0x004 },
        ProbeReg { name: "soe_debug0", offset: 0x008 },
        ProbeReg { name: "soe_debug1", offset: 0x010 },
        ProbeReg { name: "soe_window1", offset: 0x100 },
    ];

    const HSDMA_REGS: &[ProbeReg] = &[
        ProbeReg { name: "hsdma_ctrl", offset: 0x000 },
        ProbeReg { name: "hsdma_status", offset: 0x004 },
        ProbeReg { name: "hsdma_debug0", offset: 0x010 },
        ProbeReg { name: "hsdma_window1", offset: 0x100 },
    ];

    const GDMA_REGS: &[ProbeReg] = &[
        ProbeReg { name: "gdma_ctrl", offset: 0x000 },
        ProbeReg { name: "gdma_status", offset: 0x004 },
        ProbeReg { name: "gdma_debug0", offset: 0x010 },
        ProbeReg { name: "gdma_window1", offset: 0x100 },
    ];

    pub(crate) const BLOCKS: &[ProbeBlock] = &[
        ProbeBlock {
            name: "SOE",
            base: 0x1fbf_a000,
            window: 0x200,
            confirmed: true,
            evidence: "candidate: base from the XR-38 bench note, no datasheet confirmation",
            regs: SOE_REGS,
        },
        ProbeBlock {
            name: "HSDMA",
            base: 0x1fbf_b000,
            window: 0x200,
            confirmed: false,
            evidence: "candidate: unverified window in the 0x1fbf_xxxx peripheral block",
            regs: HSDMA_REGS,
        },
        ProbeBlock {
            name: "GDMA",
            base: 0x1fbf_c000,
            window: 0x200,
            confirmed: false,
            evidence: "candidate: unverified window in the 0x1fbf_xxxx peripheral block",
            regs: GDMA_REGS,
        },
    ];

    // Compile-time HL-07 proof: no entry in BLOCKS can overlap HL07_DENIED,
    // exceed its window, or use a non-4-byte-aligned register offset.
    const _: () = {
        let mut i = 0;
        while i < BLOCKS.len() {
            let b = &BLOCKS[i];
            assert!(!block_denied(b.base, b.window));
            let mut j = 0;
            while j < b.regs.len() {
                assert!(b.regs[j].offset % 4 == 0);
                assert!((b.regs[j].offset as u64) + 4 <= b.window as u64);
                j += 1;
            }
            i += 1;
        }
    };
}

/// Minimal audited TCB wrapper around short-lived `ioremap` + `copy_from_kernel_nofault`.
struct ReadOnlyWindow {
    map: *mut c_void,
    window: u32,
}

impl ReadOnlyWindow {
    fn map(base: u64, window: u32) -> Option<Self> {
        if policy::block_denied(base, window) {
            return None;
        }
        // SAFETY: `base..base+window` passed HL-07 deny-list; mapping is unmapped in Drop.
        let map = unsafe { bindings::ioremap(base, window as usize) };
        if map.is_null() {
            None
        } else {
            Some(Self { map, window })
        }
    }

    fn read_u32_nofault(&self, offset: u32) -> core::result::Result<u32, isize> {
        if offset % 4 != 0 || (offset as u64) + 4 > self.window as u64 {
            return Err(-22);
        }
        let mut val: u32 = 0;
        // SAFETY: `offset` is 4-byte aligned, `offset + 4 <= self.window`, `self.map` is live
        // until Drop, and `copy_from_kernel_nofault` handles synchronous external aborts via extable.
        let ret = unsafe {
            let src = self.map.cast::<u8>().add(offset as usize).cast::<c_void>();
            bindings::copy_from_kernel_nofault(
                core::ptr::addr_of_mut!(val).cast::<c_void>(),
                src,
                core::mem::size_of::<u32>(),
            )
        };
        if ret != 0 { Err(ret) } else { Ok(val) }
    }
}

impl Drop for ReadOnlyWindow {
    fn drop(&mut self) {
        // SAFETY: `self.map` was returned non-null by `bindings::ioremap`.
        unsafe { bindings::iounmap(self.map) };
    }
}

struct ProbeStatus;

impl Writer for ProbeStatus {
    fn write(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let allow_raw = module_parameters::allow_raw.value();
        let mut ok: u32 = 0;
        let mut faulted: u32 = 0;

        writeln!(f, "XR-38 read-only AN7581 silicon probe (Rust)")?;
        writeln!(f, "no MMIO writes, no reset assertions, no GPIO/PCIe access\n")?;

        for blk in policy::BLOCKS {
            writeln!(f, "{} base {:#x} window {:#x}", blk.name, blk.base, blk.window)?;
            writeln!(f, "  evidence: {}", blk.evidence)?;

            if !blk.confirmed && !allow_raw {
                writeln!(f, "  skipped: unconfirmed candidate window (insmod with allow_raw=1 to probe)\n")?;
                continue;
            }
            if policy::block_denied(blk.base, blk.window) {
                writeln!(f, "  denied by the HL-07 deny-list, not mapped\n")?;
                continue;
            }
            let Some(win) = ReadOnlyWindow::map(blk.base, blk.window) else {
                writeln!(f, "  ioremap failed\n")?;
                continue;
            };
            for reg in blk.regs {
                match win.read_u32_nofault(reg.offset) {
                    Err(e) => {
                        faulted += 1;
                        writeln!(f, "  +{:#05x} {:18} fault ({})", reg.offset, reg.name, e)?;
                    }
                    Ok(0) => {
                        ok += 1;
                        writeln!(f, "  +{:#05x} {:18} read 0x00000000", reg.offset, reg.name)?;
                    }
                    Ok(u32::MAX) => {
                        ok += 1;
                        writeln!(f, "  +{:#05x} {:18} read 0xffffffff (bus float / unimplemented)", reg.offset, reg.name)?;
                    }
                    Ok(v) => {
                        ok += 1;
                        writeln!(f, "  +{:#05x} {:18} read {:#010x}", reg.offset, reg.name, v)?;
                    }
                }
            }
            writeln!(f)?;
        }

        writeln!(f, "summary: {} reads completed, {} faulted", ok, faulted)
    }
}

module! {
    type: Xr1710gSiliconProbeRust,
    name: "xr1710g_silicon_probe_rust",
    authors: ["genshanxinli <127909456+genshanxinli@users.noreply.github.com>"],
    description: "XR-38 read-only AN7581 SOE/GDMA/HSDMA debugfs probe (Rust)",
    license: "GPL",
    params: {
        allow_raw: bool {
            default: false,
            description: "Probe unconfirmed GDMA/HSDMA candidate windows (default: no)",
        },
    },
}

#[pin_data]
struct Xr1710gSiliconProbeRust {
    _dir: Dir,
    #[pin]
    _status: File<ProbeStatus>,
}

impl kernel::InPlaceModule for Xr1710gSiliconProbeRust {
    fn init(_module: &'static ThisModule) -> impl PinInit<Self, Error> {
        let dir = Dir::new(c"xr1710g_silicon_probe");
        pr_info!("xr1710g_silicon_probe_rust: read-only probe at /sys/kernel/debug/xr1710g_silicon_probe/status\n");
        try_pin_init!(Self {
            _status <- dir.read_only_file(c"status", ProbeStatus),
            _dir: dir,
        })
    }
}
