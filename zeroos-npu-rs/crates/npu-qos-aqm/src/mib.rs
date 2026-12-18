//! `MIB13` (`0x1EC0_C174`) `0xA5` magic control parsing, shift-only PI2 step, and PRNG.
//!
//! Mirrors `ClankerNPU`: `npu_regs.h`, `npu_aqm.h`, `npu_aqm.c`.

use npu_hal_iface::{CacheOps, MmioOps};

/// `NPU_MIB(13)` register address (`0x1EC0_C140 + 13 * 4 = 0x1EC0_C174`).
pub const NPU_MIB_AQM: u32 = 0x1EC0_C174;

/// Magic byte in `MIB13[31:24]` indicating host-configured AQM control.
pub const AQM_MAGIC: u8 = 0xA5;

/// `MIB13[7:0]` feature enable flags.
pub mod aqm_flags {
    pub const EN: u8 = 1 << 0;
    pub const BRIDGE_L4S: u8 = 1 << 1;
    pub const STA_DROP: u8 = 1 << 2;
    pub const STA_ECN: u8 = 1 << 3;
    pub const CLASSIC_ECN: u8 = 1 << 4;
    pub const DEBUG: u8 = 1 << 5;
}

/// Default `MIB13` AQM flags on cold boot: enable STA-QLimit + ECN marking (`STA_ECN | CLASSIC_ECN`),
/// explicitly keeping unimplemented `BRIDGE_L4S` cleared (`STA_DROP` remains host-configurable).
pub const AQM_DEFAULT_FLAGS: u8 =
    aqm_flags::EN | aqm_flags::STA_ECN | aqm_flags::CLASSIC_ECN;

/// Default `MIB13` register word (`epoch = 1`, `AQM_DEFAULT_FLAGS`).
pub const AQM_DEFAULT_MIB13: u32 = encode_aqm_ctl(1, AQM_DEFAULT_FLAGS);

/// Decoded `MIB13` AQM control word.
///
/// Matches C `aqm_mib_read`: `valid` is `true` only when both `magic == 0xA5`
/// and `aqm_flags::EN` is set.
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AqmCtl {
    pub valid: bool,
    pub epoch: u8,
    pub flags: u8,
}

impl AqmCtl {
    pub const DISABLED: Self = Self {
        valid: false,
        epoch: 0,
        flags: 0,
    };

    #[inline(always)]
    pub const fn enabled(self) -> bool {
        self.valid && (self.flags & aqm_flags::EN) != 0
    }

    #[inline(always)]
    pub const fn bridge_l4s(self) -> bool {
        self.enabled() && (self.flags & aqm_flags::BRIDGE_L4S) != 0
    }

    #[inline(always)]
    pub const fn sta_drop(self) -> bool {
        self.enabled() && (self.flags & aqm_flags::STA_DROP) != 0
    }

    #[inline(always)]
    pub const fn sta_ecn(self) -> bool {
        self.enabled() && (self.flags & aqm_flags::STA_ECN) != 0
    }

    #[inline(always)]
    pub const fn classic_ecn(self) -> bool {
        self.enabled() && (self.flags & aqm_flags::CLASSIC_ECN) != 0
    }

    #[inline(always)]
    pub const fn debug(self) -> bool {
        self.enabled() && (self.flags & aqm_flags::DEBUG) != 0
    }
}

/// Encode an `AqmCtl` word for `MIB13` (useful for host control & tests).
#[inline(always)]
pub const fn encode_aqm_ctl(epoch: u8, flags: u8) -> u32 {
    ((AQM_MAGIC as u32) << 24) | ((epoch as u32) << 16) | (flags as u32)
}

/// Parse a raw 32-bit `MIB13` value (`npu_aqm.c`: `aqm_mib_read`).
/// Returns `AqmCtl::DISABLED` if `magic != 0xA5` or `aqm_flags::EN` is unset.
#[inline(always)]
pub const fn parse_aqm_ctl(raw: u32) -> AqmCtl {
    let magic = (raw >> 24) as u8;
    let flags = (raw & 0xFF) as u8;
    if magic != AQM_MAGIC || (flags & aqm_flags::EN) == 0 {
        return AqmCtl::DISABLED;
    }
    AqmCtl {
        valid: true,
        epoch: ((raw >> 16) & 0xFF) as u8,
        flags,
    }
}

/// Single double-read seqlock of `MIB13` with `rmb()` between reads and trailing `rmb()`
/// (`npu_aqm.c`: `aqm_mib_read`). Returns `AqmCtl::DISABLED` if the two reads disagree.
#[inline(always)]
pub fn read_aqm_ctl<H: MmioOps + CacheOps>(hal: &H) -> AqmCtl {
    let a = hal.read32(NPU_MIB_AQM);
    hal.rmb();
    let b = hal.read32(NPU_MIB_AQM);
    hal.rmb();
    if a != b {
        return AqmCtl::DISABLED;
    }
    parse_aqm_ctl(a)
}

/// PI2 probability update step (`npu_aqm.c`: `aqm_pi2_step`).
///
/// Clamps `err` to `[-32768, 32767]` (`i16`) before computing
/// `delta = ((err << 3) + ((err - prev_err) << 3)) >> 8`, clamped to `0..=65535`.
/// Returns `(new_prob, clamped_err_i16)`. Zero multiply/divide instructions.
#[inline(always)]
pub const fn aqm_pi2_step(prob: u16, err: i32, prev_err: i16) -> (u16, i16) {
    let clamped = if err < i16::MIN as i32 {
        i16::MIN as i32
    } else if err > i16::MAX as i32 {
        i16::MAX as i32
    } else {
        err
    };
    let p_term = clamped.wrapping_shl(3);
    let d_term = clamped.wrapping_sub(prev_err as i32).wrapping_shl(3);
    let delta = p_term.wrapping_add(d_term) >> 8;
    let next = (prob as i32).wrapping_add(delta);
    let new_prob = if next < 0 {
        0
    } else if next > 65_535 {
        65_535
    } else {
        next as u16
    };
    (new_prob, clamped as i16)
}

/// Xorshift32 PRNG returning 16-bit uniform sample (`npu_aqm.c`: `aqm_rand16`).
///
/// Seeds with `0x6D2B_79F5` if state is 0. Zero multiply/divide.
#[inline(always)]
pub fn aqm_rand16(state: &mut u32) -> u16 {
    let mut x = *state;
    if x == 0 {
        x = 0x6D2B_79F5;
    }
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    ((x >> 16) & 0xFFFF) as u16
}
