//! Wave 9 `.sram_hot` Data SRAM hot datapath partition (`0x3E90_0100..0x3E90_3800`, <= 12 KiB).
//!
//! Moves Harts 1–5 hot datapath state and the single authoritative `rro_addr_elem_bases`
//! out of uncached `.dram_bss` (~80 cyc) into 32 KiB Data SRAM (~10 cyc) with strict
//! 64-byte per-hart cache-line isolation (zero false sharing across harts).
//!
//! Invariants enforced at compile time & link time:
//! - Total size `<= 12,288 B` (`SRAM_HOT_BUDGET_BYTES`).
//! - Every per-hart partition (`h1`, `h2`, `h3`, `h4`, `h5`, `shared`) is 64-byte aligned.
//! - Stacks remain in DRAM (`0x8401_0000..0x8403_FFFF`); `.op_scratch`..`.sram_priv` untouched.
//! - Uses `MaybeUninit::zeroed()` so `.sram_hot` stays strictly `NOBITS` (`NOLOAD`).

use core::cell::UnsafeCell;
use core::mem::{align_of, offset_of, size_of, MaybeUninit};

use npu_wifi_hooks::{npu_eagle_wifi, EagleWifiHooks};

/// Maximum byte budget for `.sram_hot` inside Data SRAM (`0x3E90_00E0..0x3E90_3800`).
pub const SRAM_HOT_BUDGET_BYTES: usize = 12 * 1024;

/// Hart 1 (`ERXD`) exclusive 64-byte aligned hot state.
#[repr(C, align(64))]
pub struct Hart1Hot {
    pub erxd: npu_eagle_wifi::ErxdState,
    pub erxd_cfg: npu_eagle_wifi::ErxdConfig,
}

/// Hart 2 (`ETXF` Band 0 / 6 GHz) exclusive 64-byte aligned hot state.
#[repr(C, align(64))]
pub struct Hart2Hot {
    pub etxf: npu_eagle_wifi::EtxfState,
    pub etxf_cfg: npu_eagle_wifi::EtxfConfig,
}

/// Hart 3 (`EC3L`) exclusive 64-byte aligned hot state.
#[repr(C, align(64))]
pub struct Hart3Hot {
    pub ec3l: npu_eagle_wifi::Ec3lState,
    pub ec3l_cfg: npu_eagle_wifi::Ec3lConfig,
}

/// Hart 4 (`ERFL`) exclusive 64-byte aligned hot state.
#[repr(C, align(64))]
pub struct Hart4Hot {
    pub erfl: npu_eagle_wifi::ErflState,
    pub erfl_cfg: npu_eagle_wifi::ErflConfig,
}

/// Hart 5 (`ETX1` Band 1 / 5 GHz) exclusive 64-byte aligned hot state.
#[repr(C, align(64))]
pub struct Hart5Hot {
    pub etxf1: npu_eagle_wifi::EtxfState,
    pub etxf_cfg: npu_eagle_wifi::EtxfConfig,
}

/// Read-mostly control/lookup table written by Hart 0 while worker harts are quiesced.
#[repr(C, align(64))]
pub struct SharedHotRo {
    /// Single authoritative copy of RRO v3 `addr_elem` group bases (512 B).
    pub rro_addr_elem_bases: [u32; 128],
}

/// Complete `.sram_hot` Data SRAM layout with 64 B cache-line isolation between harts.
#[repr(C, align(64))]
pub struct HotDatapathSram {
    pub h1: Hart1Hot,
    pub h2: Hart2Hot,
    pub h3: Hart3Hot,
    pub h4: Hart4Hot,
    pub h5: Hart5Hot,
    pub shared: SharedHotRo,
}

const _: () = {
    assert!(align_of::<HotDatapathSram>() == 64);
    assert!(size_of::<HotDatapathSram>() <= SRAM_HOT_BUDGET_BYTES);
    assert!((offset_of!(HotDatapathSram, h1) & 63) == 0);
    assert!((offset_of!(HotDatapathSram, h2) & 63) == 0);
    assert!((offset_of!(HotDatapathSram, h3) & 63) == 0);
    assert!((offset_of!(HotDatapathSram, h4) & 63) == 0);
    assert!((offset_of!(HotDatapathSram, h5) & 63) == 0);
    assert!((offset_of!(HotDatapathSram, shared) & 63) == 0);
};

/// Link-time `.rodata` descriptor of `HotDatapathSram` layout for ELF-level CI verification.
///
/// Format (`[u32; 14]`, little-endian):
/// `[total_size, align, h1_off, h1_sz, h2_off, h2_sz, h3_off, h3_sz, h4_off, h4_sz, h5_off, h5_sz, shared_off, shared_sz]`.
#[used]
#[no_mangle]
pub static SRAM_HOT_LAYOUT_META: [u32; 14] = [
    size_of::<HotDatapathSram>() as u32,
    align_of::<HotDatapathSram>() as u32,
    offset_of!(HotDatapathSram, h1) as u32,
    size_of::<Hart1Hot>() as u32,
    offset_of!(HotDatapathSram, h2) as u32,
    size_of::<Hart2Hot>() as u32,
    offset_of!(HotDatapathSram, h3) as u32,
    size_of::<Hart3Hot>() as u32,
    offset_of!(HotDatapathSram, h4) as u32,
    size_of::<Hart4Hot>() as u32,
    offset_of!(HotDatapathSram, h5) as u32,
    size_of::<Hart5Hot>() as u32,
    offset_of!(HotDatapathSram, shared) as u32,
    size_of::<SharedHotRo>() as u32,
];

struct SramHotCell(UnsafeCell<MaybeUninit<HotDatapathSram>>);

// SAFETY: Per-hart partitions (`h1`, `h2`, `h3`, `h4`, `h5`) are strictly disjoint and
// 64-byte cache-line isolated; `shared` is written only by Hart 0 during init/reconfig
// while worker harts 1..=5 are quiesced.
unsafe impl Sync for SramHotCell {}

#[cfg_attr(target_arch = "riscv32", link_section = ".sram_hot")]
static SRAM_HOT: SramHotCell = SramHotCell(UnsafeCell::new(MaybeUninit::zeroed()));

/// Return a raw pointer to the `.sram_hot` partition in Data SRAM.
#[inline(always)]
pub fn sram_hot_ptr() -> *mut HotDatapathSram {
    SRAM_HOT.0.get().cast::<HotDatapathSram>()
}

/// Initialize `.sram_hot` in place on Hart 0 boot (after `.bss` zeroing, before
/// releasing worker harts). Avoids placing non-zero static data in `NOLOAD` `.sram_hot`.
#[inline(never)]
pub fn init_sram_hot() {
    let d = EagleWifiHooks::new_an7581_default();
    let p = sram_hot_ptr();
    // SAFETY: Called once by Hart 0 before worker harts start (or while quiesced).
    unsafe {
        (*p).h1.erxd = d.erxd;
        (*p).h1.erxd_cfg = d.erxd_cfg;
        (*p).h2.etxf = d.etxf;
        (*p).h2.etxf_cfg = d.etxf_cfg;
        (*p).h3.ec3l = d.ec3l;
        (*p).h3.ec3l_cfg = d.ec3l_cfg;
        (*p).h4.erfl = d.erfl;
        (*p).h4.erfl_cfg = d.erfl_cfg;
        (*p).h5.etxf1 = d.etxf1;
        (*p).h5.etxf_cfg = d.etxf_cfg;
        (*p).shared.rro_addr_elem_bases = [0; 128];
    }
}
