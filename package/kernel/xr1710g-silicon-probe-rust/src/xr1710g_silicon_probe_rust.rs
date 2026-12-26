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
        /// Whether this block is enabled for default probing without `allow_raw=1`.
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

    pub(crate) const GDMA_BASE: u64 = 0x1fb3_0000;
    pub(crate) const GDMA_CH0_3_LOCKED_END: u32 = 0x040;

    const HSDMA_REGS: &[ProbeReg] = &[
        ProbeReg { name: "glo_cfg", offset: 0x004 },
        ProbeReg { name: "int_status", offset: 0x008 },
        ProbeReg { name: "int_mask", offset: 0x00c },
    ];

    const GDMA_REGS: &[ProbeReg] = &[
        ProbeReg { name: "ch4_src", offset: 0x040 },
        ProbeReg { name: "ch4_dst", offset: 0x044 },
        ProbeReg { name: "ch4_len", offset: 0x048 },
        ProbeReg { name: "ch5_len", offset: 0x058 },
        ProbeReg { name: "ch6_len", offset: 0x068 },
        ProbeReg { name: "ch7_len", offset: 0x078 },
        ProbeReg { name: "gdma_status", offset: 0x204 },
    ];

    pub(crate) const BLOCKS: &[ProbeBlock] = &[
        ProbeBlock {
            name: "SOE",
            base: 0x1fbf_a000,
            window: 0x200,
            confirmed: true,
            evidence: "XR-38 bench-verified default probe window (SOE 0x1fbf_a000)",
            regs: SOE_REGS,
        },
        ProbeBlock {
            name: "HSDMA",
            base: 0x1fa0_1a00,
            window: 0x200,
            confirmed: false,
            evidence: "Stage 4 S4-04/S4-05 observed: HSDMA 0x1fa0_1a00 (GLO_CFG +0x004 = 0x40000050); opt-in behind allow_raw=1",
            regs: HSDMA_REGS,
        },
        ProbeBlock {
            name: "GDMA",
            base: 0x1fb3_0000,
            window: 0x210,
            confirmed: true,
            evidence: "Stage 4 S4-04/S4-05 verified: GDMA 0x1fb3_0000, GDMA_STATUS +0x204 = 0x00000000 (ch0..3 NPU-locked, ch4..7 partitioned)",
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

    // Compile-time CANON-023 proof: GDMA probe offsets never touch NPU-locked
    // ch0..3 control registers [0x000..0x040).
    const _: () = {
        let mut gdma_found = false;
        let mut i = 0;
        while i < BLOCKS.len() {
            let b = &BLOCKS[i];
            if b.base == GDMA_BASE {
                gdma_found = true;
                assert!(b.confirmed);
                let mut j = 0;
                while j < b.regs.len() {
                    assert!(b.regs[j].offset >= GDMA_CH0_3_LOCKED_END);
                    j += 1;
                }
            }
            i += 1;
        }
        assert!(gdma_found);
    };
}

/// Minimal audited TCB wrapper around short-lived `ioremap` + `copy_from_kernel_nofault`.
struct ReadOnlyWindow {
    map: *mut c_void,
    window: u32,
}

impl ReadOnlyWindow {
    fn map(base: u64, window: u32) -> Option<Self> {
        if window == 0 || policy::block_denied(base, window) {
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
                writeln!(f, "  skipped: opt-in/experimental window (insmod with allow_raw=1 to probe)\n")?;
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

        writeln!(f, "summary: {} reads completed, {} faulted", ok, faulted)?;
        writeln!(f, "gdma_partition: ch0..3=NPU_LOCKED ch4=NPU_ASYNC ch5=NPU_TELEM ch6=HOST_EXP_OFF ch7=REFUTED_CANON117")?;
        writeln!(f, "gdma_guards: w1c_status=0x1fb30204(SINGLE_BIT_ONLY_NO_RMW) cpu_neon_yield_lt_bytes=4096 hw_mutex_banned_slot=30")?;
        writeln!(f, "gdma_exp_subitems: IDEA-NPU-14=OFF IDEA-DMA-06=OFF IDEA-DMA-08=OFF IDEA-DMA-16=OFF")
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
            description: "Probe opt-in/experimental HSDMA window (default: no)",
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
