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
    pub(crate) const SCU_PCIC_BASE: u64 = 0x1fb0_0080;
    pub(crate) const SCU_RST_BASE: u64 = 0x1fb0_0830;

    // CANON-116 / CNF-006 overlap guard coordinates.
    pub(crate) const PBUS_CSR_BASE: u64 = 0x1fbe_3400;
    pub(crate) const PBUS_CSR_WINDOW: u32 = 0x100;
    pub(crate) const AFE_BASE: u64 = 0x1fbe_2200;
    pub(crate) const AFE_WINDOW: u32 = 0x9000;

    // CANON-038 RST_CTRL2 (0x1fb0_0830) & RST_CTRL1 (0x1fb0_0834) safety masks.
    pub(crate) const RST_CTRL2_PROTECTED_MASK: u32 =
        (1 << 6) | (1 << 27) | (1 << 28) | (1 << 30);
    pub(crate) const RST_CTRL2_CANDIDATE_MASK: u32 = (1 << 21) | (1 << 22) | (1 << 29);
    pub(crate) const RST_CTRL1_PROTECTED_MASK: u32 = (1 << 14) | (1 << 26) | (1 << 27);
    pub(crate) const RST_CTRL1_CANDIDATE_MASK: u32 = 1 << 20;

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

    const SCU_PCIC_REGS: &[ProbeReg] = &[
        ProbeReg { name: "pcic", offset: 0x008 },
        ProbeReg { name: "ssr3", offset: 0x014 },
    ];

    const SCU_RST_REGS: &[ProbeReg] = &[
        ProbeReg { name: "rst_ctrl2", offset: 0x000 },
        ProbeReg { name: "rst_ctrl1", offset: 0x004 },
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
        ProbeBlock {
            name: "SCU_PCIC",
            base: SCU_PCIC_BASE,
            window: 0x20,
            confirmed: true,
            evidence: "Stage 1 S1-20/S4-04 verified: SCU PCIC +0x008 (0x1fb0_0088) & SSR3 +0x014 (0x1fb0_0094) read-only status",
            regs: SCU_PCIC_REGS,
        },
        ProbeBlock {
            name: "SCU_RST",
            base: SCU_RST_BASE,
            window: 0x10,
            confirmed: true,
            evidence: "Stage 4 S4-04/S4-05 verified: SCU RST_CTRL2 +0x000 (0x1fb0_0830) & RST_CTRL1 +0x004 (0x1fb0_0834) read-only status",
            regs: SCU_RST_REGS,
        },
    ];

    pub(crate) struct ScuSnapshot {
        pub(crate) pcic: Option<u32>,
        pub(crate) ssr3: Option<u32>,
        pub(crate) rst_ctrl2: Option<u32>,
        pub(crate) rst_ctrl1: Option<u32>,
    }

    impl ScuSnapshot {
        pub(crate) const fn empty() -> Self {
            Self {
                pcic: None,
                ssr3: None,
                rst_ctrl2: None,
                rst_ctrl1: None,
            }
        }

        pub(crate) fn record(&mut self, base: u64, offset: u32, val: u32) {
            match (base, offset) {
                (SCU_PCIC_BASE, 0x008) => self.pcic = Some(val),
                (SCU_PCIC_BASE, 0x014) => self.ssr3 = Some(val),
                (SCU_RST_BASE, 0x000) => self.rst_ctrl2 = Some(val),
                (SCU_RST_BASE, 0x004) => self.rst_ctrl1 = Some(val),
                _ => {}
            }
        }
    }

    pub(crate) const fn bit_str(reg: Option<u32>, bit: u32) -> &'static str {
        match reg {
            Some(v) if (v >> bit) & 1 != 0 => "1",
            Some(_) => "0",
            None => "na",
        }
    }

    pub(crate) const fn usxgmii_sel_str(ssr3: Option<u32>) -> &'static str {
        match ssr3 {
            Some(v) => match (v >> 13) & 0x3 {
                0 => "0",
                1 => "1",
                2 => "2",
                _ => "3",
            },
            None => "na",
        }
    }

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

    // Compile-time CANON-116 (CNF-006) & CANON-038 proof:
    // 1. pbus_csr (0x1fbe_3400/0x100) and overlapping afe (0x1fbe_2200/0x9000)
    //    are permanently rejected by HL07_DENIED.
    // 2. Protected reset bits and idle-silicon candidate bits are 100% disjoint.
    const _: () = {
        assert!(block_denied(PBUS_CSR_BASE, PBUS_CSR_WINDOW));
        assert!(block_denied(AFE_BASE, AFE_WINDOW));
        assert!((RST_CTRL2_PROTECTED_MASK & RST_CTRL2_CANDIDATE_MASK) == 0);
        assert!((RST_CTRL1_PROTECTED_MASK & RST_CTRL1_CANDIDATE_MASK) == 0);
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
        let mut scu = policy::ScuSnapshot::empty();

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
                        scu.record(blk.base, reg.offset, v);
                        writeln!(f, "  +{:#05x} {:18} read {:#010x}", reg.offset, reg.name, v)?;
                    }
                }
            }
            writeln!(f)?;
        }

        writeln!(f, "summary: {} reads completed, {} faulted", ok, faulted)?;
        writeln!(f, "gdma_partition: ch0..3=NPU_LOCKED ch4=NPU_ASYNC ch5=NPU_TELEM ch6=HOST_EXP_OFF ch7=REFUTED_CANON117")?;
        writeln!(f, "gdma_guards: w1c_status=0x1fb30204(SINGLE_BIT_ONLY_NO_RMW) cpu_neon_yield_lt_bytes=4096 hw_mutex_banned_slot=30")?;
        writeln!(f, "gdma_exp_subitems: IDEA-NPU-14=OFF IDEA-DMA-06=OFF IDEA-DMA-08=OFF IDEA-DMA-16=OFF")?;
        writeln!(
            f,
            "scu_protected: i2c2_b6={} u3phy_b30={} pcie1_mux_off={} usxgmii_sel={}",
            policy::bit_str(scu.rst_ctrl2, 6),
            policy::bit_str(scu.rst_ctrl2, 30),
            policy::bit_str(scu.pcic, 1),
            policy::usxgmii_sel_str(scu.ssr3),
        )?;
        writeln!(
            f,
            "idle_silicon_candidates: usb1_b29={} woe0_b20={} woe1_b21={} hsdma_b22={} gdmp_c1_b20={}",
            policy::bit_str(scu.rst_ctrl2, 29),
            policy::bit_str(scu.rst_ctrl2, 20),
            policy::bit_str(scu.rst_ctrl2, 21),
            policy::bit_str(scu.rst_ctrl2, 22),
            policy::bit_str(scu.rst_ctrl1, 20),
        )?;
        writeln!(
            f,
            "pbus_afe_guard: pbus_csr_denied={} afe_overlap_denied={}",
            u8::from(policy::block_denied(policy::PBUS_CSR_BASE, policy::PBUS_CSR_WINDOW)),
            u8::from(policy::block_denied(policy::AFE_BASE, policy::AFE_WINDOW)),
        )
    }
}

module! {
    type: Xr1710gSiliconProbeRust,
    name: "xr1710g_silicon_probe_rust",
    authors: ["genshanxinli <127909456+genshanxinli@users.noreply.github.com>"],
    description: "XR-38 read-only AN7581 SOE/GDMA/HSDMA/SCU debugfs probe (Rust)",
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
