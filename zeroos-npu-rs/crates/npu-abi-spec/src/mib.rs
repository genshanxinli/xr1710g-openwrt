//! MIB register whitelist, blacklist, and `MIB13` (AQM/L4S) validation
//! aligned with `ClankerNPU/npu_regs.h`, `npu_internal.h`, and `npu_aqm.c`.

/// Physical base of NPU MIB registers (`NPU_MIB_BASE + 0x140 + idx * 4`).
pub const NPU_MIB_BASE: u32 = 0x1EC0_C000;
pub const NPU_MIB_OFFSET: u32 = 0x140;

#[inline]
pub const fn npu_mib_addr(idx: u32) -> u32 {
    NPU_MIB_BASE + NPU_MIB_OFFSET + (idx << 2)
}

/// Active ABI v1 MIB read whitelist: bits `{13,15,16,17,20,24,25,26,27,28,29}`.
pub const MIB_READ_MASK: u32 = (1u32 << 13)
    | (1u32 << 15)
    | (1u32 << 16)
    | (1u32 << 17)
    | (1u32 << 20)
    | (1u32 << 24)
    | (1u32 << 25)
    | (1u32 << 26)
    | (1u32 << 27)
    | (1u32 << 28)
    | (1u32 << 29);

/// Active ABI v1 MIB write whitelist: bits `{13,15,18,19,22}`.
pub const MIB_WRITE_MASK: u32 =
    (1u32 << 13) | (1u32 << 15) | (1u32 << 18) | (1u32 << 19) | (1u32 << 22);

/// `MIB30` (`NPU_MIB_V2_EXT`): ABI v2 negotiation register (`0x000F`, bits `0..=3`:
/// `BIT(0)` `DP_Arena`, `BIT(1)` `Q8 coalescing`, `BIT(2)` `Wi-Fi RX PPE bypass`,
/// `BIT(3)` `Wi-Fi TX WDMA DSCP remark`).
pub const MIB30_IDX: u32 = 30;
pub const MIB30_MASK: u32 = 1u32 << MIB30_IDX;

/// ABI v2 MIB read whitelist: the ABI v1 whitelist plus **exactly** `MIB30`.
pub const MIB_READ_MASK_V2: u32 = MIB_READ_MASK | MIB30_MASK;

/// ABI v2 MIB write whitelist: the ABI v1 whitelist plus **exactly** `MIB30`.
pub const MIB_WRITE_MASK_V2: u32 = MIB_WRITE_MASK | MIB30_MASK;

/// `MIB30` value layout: `[31:16]` magic `0x5632` ("V2"), `[15:0]` valid flags.
pub const MIB30_V2_MAGIC: u32 = 0x5632;
pub const MIB30_MAGIC_SHIFT: u32 = 16;
pub const MIB30_MAGIC_MASK: u32 = 0xFFFF_0000;
pub const MIB30_FLAG_DP_ARENA_EN: u32 = 1 << 0;
pub const MIB30_FLAG_Q8_COALESCE_EN: u32 = 1 << 1;
pub const MIB30_FLAG_WIFI_RX_PPE_BYPASS: u32 = 1 << 2;
pub const MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK: u32 = 1 << 3;
pub const MIB30_VALID_FLAGS_MASK: u32 = MIB30_FLAG_DP_ARENA_EN
    | MIB30_FLAG_Q8_COALESCE_EN
    | MIB30_FLAG_WIFI_RX_PPE_BYPASS
    | MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK;

/// Explicit blacklist: `{0, 8, 9, 10, 11, 12, 14, 21, 23}` MUST never appear
/// in any read or write whitelist.
pub const MIB_BLACKLIST_MASK: u32 = (1u32 << 0)
    | (1u32 << 8)
    | (1u32 << 9)
    | (1u32 << 10)
    | (1u32 << 11)
    | (1u32 << 12)
    | (1u32 << 14)
    | (1u32 << 21)
    | (1u32 << 23);

/// `MIB30` is reserved under ABI v1; it is opened only under ABI v2.
pub const MIB_ABI_V2_RESERVED_IDX: u32 = 30;
pub const MIB_ABI_V2_RESERVED_MASK: u32 = 1u32 << MIB_ABI_V2_RESERVED_IDX;

/// `MIB13` (NPU_MIB_AQM) bit definitions matching `npu_internal.h` / `npu_aqm.c`.
pub const MIB13_IDX: u32 = 13;
pub const AQM_MIB_MAGIC: u32 = 0xA5;
pub const AQM_MIB_MAGIC_SHIFT: u32 = 24;
pub const AQM_MIB_MAGIC_MASK: u32 = 0xFF << AQM_MIB_MAGIC_SHIFT;
pub const AQM_MIB_EPOCH_SHIFT: u32 = 16;
pub const AQM_MIB_EPOCH_MASK: u32 = 0xFF << AQM_MIB_EPOCH_SHIFT;
pub const AQM_MIB_RESERVED_MASK: u32 = 0x0000_FFC0;
pub const AQM_MIB_FLAG_EN: u32 = 1 << 0;
pub const AQM_MIB_FLAG_BRIDGE_L4S: u32 = 1 << 1;
pub const AQM_MIB_FLAG_STA_DROP: u32 = 1 << 2;
pub const AQM_MIB_FLAG_STA_ECN: u32 = 1 << 3;
pub const AQM_MIB_FLAG_CLASSIC_ECN: u32 = 1 << 4;
pub const AQM_MIB_FLAG_DEBUG: u32 = 1 << 5;
pub const AQM_MIB_VALID_FLAGS_MASK: u32 = AQM_MIB_FLAG_EN
    | AQM_MIB_FLAG_BRIDGE_L4S
    | AQM_MIB_FLAG_STA_DROP
    | AQM_MIB_FLAG_STA_ECN
    | AQM_MIB_FLAG_CLASSIC_ECN
    | AQM_MIB_FLAG_DEBUG;

/// Locked NPU operating clock in MHz (`IDEA-NPU-15` / `IDEA-PWR-22` double-locked OFF on mainline).
pub const NPU_CLK_LOCKED_MHZ: u32 = 800;
/// Experimental `IDEA-NPU-15` clock DVFS default flag (strictly `false` on mainline).
pub const IDEA_NPU_15_CLK_DVFS_DEFAULT: bool = false;
/// Experimental `IDEA-PWR-22` thermal DVFS default flag (strictly `false` on mainline).
pub const IDEA_PWR_22_THERM_DVFS_DEFAULT: bool = false;

/// Double-lock gate for NPU DVFS: mainline permanently returns `false` regardless of caller flags.
#[inline(always)]
pub const fn npu_dvfs_allowed(_clk_dvfs_cfg: bool, _therm_dvfs_cfg: bool) -> bool {
    false
}

/// Effective NPU clock in MHz: mainline permanently locks at `NPU_CLK_LOCKED_MHZ` (`800 MHz`),
/// ignoring any requested frequency (`600`/`720`/`800`) or DVFS config flags.
#[inline(always)]
pub const fn effective_npu_clk_mhz(
    _requested_mhz: u32,
    _clk_dvfs_cfg: bool,
    _therm_dvfs_cfg: bool,
) -> u32 {
    NPU_CLK_LOCKED_MHZ
}

/// `IDEA-NPU-20` `MIB15` (`W3_SELFHEAL_CTL`) thermal feedforward non-critical pause signaling.
/// Reuses already-whitelisted `MIB15` (bit 6, strictly orthogonal to `w3.rs` bits `0..=5`).
pub const MIB15_IDX: u32 = 15;
pub const MIB15_W3_MAGIC: u32 = 0x5733;
pub const MIB15_MAGIC_SHIFT: u32 = 16;
pub const MIB15_FLAG_THERMAL_PAUSE_NONCRIT: u32 = 1 << 6;

/// Encode a `MIB15` (`W3_SELFHEAL_CTL`) register word carrying `base_flags` and the
/// `IDEA-NPU-20` thermal feedforward non-critical pause flag (bit 6).
#[inline(always)]
pub const fn encode_mib15_thermal_pause(base_flags: u16, pause_noncrit: bool) -> u32 {
    let cleared = (base_flags as u32) & !MIB15_FLAG_THERMAL_PAUSE_NONCRIT;
    let flags = if pause_noncrit {
        cleared | MIB15_FLAG_THERMAL_PAUSE_NONCRIT
    } else {
        cleared
    };
    (MIB15_W3_MAGIC << MIB15_MAGIC_SHIFT) | flags
}

/// Decode the `IDEA-NPU-20` thermal feedforward non-critical pause flag from a `MIB15` word.
/// Fail-open on magic mismatch: returns `false` if `(val >> MIB15_MAGIC_SHIFT) != MIB15_W3_MAGIC`.
#[inline(always)]
pub const fn decode_mib15_thermal_pause(val: u32) -> bool {
    ((val >> MIB15_MAGIC_SHIFT) == MIB15_W3_MAGIC)
        && ((val & MIB15_FLAG_THERMAL_PAUSE_NONCRIT) != 0)
}

/// Compile-time security proofs for MIB masks.
const _: () = {
    assert!((MIB_READ_MASK & MIB_BLACKLIST_MASK) == 0);
    assert!((MIB_WRITE_MASK & MIB_BLACKLIST_MASK) == 0);
    assert!((MIB_READ_MASK & MIB_ABI_V2_RESERVED_MASK) == 0);
    assert!((MIB_WRITE_MASK & MIB_ABI_V2_RESERVED_MASK) == 0);
    assert!(MIB30_MASK == MIB_ABI_V2_RESERVED_MASK);
    assert!(MIB_READ_MASK_V2 == (MIB_READ_MASK | MIB30_MASK));
    assert!(MIB_WRITE_MASK_V2 == (MIB_WRITE_MASK | MIB30_MASK));
    assert!((MIB_READ_MASK_V2 & MIB_BLACKLIST_MASK) == 0);
    assert!((MIB_WRITE_MASK_V2 & MIB_BLACKLIST_MASK) == 0);
    assert!((MIB_READ_MASK_V2 & !MIB_READ_MASK) == MIB30_MASK);
    assert!((MIB_WRITE_MASK_V2 & !MIB_WRITE_MASK) == MIB30_MASK);
    assert!((MIB30_VALID_FLAGS_MASK & !0xFFFF) == 0);
    assert!(MIB30_VALID_FLAGS_MASK == 0x000F);
    assert!((MIB30_FLAG_DP_ARENA_EN & MIB30_FLAG_Q8_COALESCE_EN) == 0);
    assert!((MIB30_FLAG_DP_ARENA_EN & MIB30_FLAG_WIFI_RX_PPE_BYPASS) == 0);
    assert!((MIB30_FLAG_DP_ARENA_EN & MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK) == 0);
    assert!((MIB30_FLAG_Q8_COALESCE_EN & MIB30_FLAG_WIFI_RX_PPE_BYPASS) == 0);
    assert!((MIB30_FLAG_Q8_COALESCE_EN & MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK) == 0);
    assert!((MIB30_FLAG_WIFI_RX_PPE_BYPASS & MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK) == 0);
    assert!(
        (AQM_MIB_MAGIC_MASK | AQM_MIB_EPOCH_MASK | AQM_MIB_RESERVED_MASK | AQM_MIB_VALID_FLAGS_MASK)
            == 0xFFFF_FFFF
    );
    assert!((AQM_MIB_RESERVED_MASK & AQM_MIB_VALID_FLAGS_MASK) == 0);
    // W3-02 (`IDEA-NPU-15`/`IDEA-PWR-22` double-lock OFF & `IDEA-NPU-20` MIB15 thermal pause) proofs.
    assert!(NPU_CLK_LOCKED_MHZ == 800);
    assert!(!IDEA_NPU_15_CLK_DVFS_DEFAULT);
    assert!(!IDEA_PWR_22_THERM_DVFS_DEFAULT);
    assert!(!npu_dvfs_allowed(false, false));
    assert!(!npu_dvfs_allowed(false, true));
    assert!(!npu_dvfs_allowed(true, false));
    assert!(!npu_dvfs_allowed(true, true));
    assert!(effective_npu_clk_mhz(600, true, true) == 800);
    assert!(effective_npu_clk_mhz(720, true, true) == 800);
    assert!(effective_npu_clk_mhz(800, true, true) == 800);
    assert!((MIB_READ_MASK & (1u32 << MIB15_IDX)) != 0);
    assert!((MIB_WRITE_MASK & (1u32 << MIB15_IDX)) != 0);
    assert!((MIB_BLACKLIST_MASK & (1u32 << MIB15_IDX)) == 0);
    assert!(MIB15_FLAG_THERMAL_PAUSE_NONCRIT == 0x40);
    assert!((MIB15_FLAG_THERMAL_PAUSE_NONCRIT & 0x3F) == 0);
};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MibError {
    OutOfRange,
    Blacklisted,
    AbiV2Reserved,
    NotReadable,
    NotWritable,
    BadMib13Magic,
    BadMib13ReservedBits,
    BadMib30Magic,
    BadMib30ReservedBits,
}

const fn check_mib_read_mask(mib_idx: u32, mask: u32) -> Result<(), MibError> {
    if mib_idx >= 32 {
        return Err(MibError::OutOfRange);
    }
    let bit = 1u32 << mib_idx;
    if (bit & MIB_BLACKLIST_MASK) != 0 {
        return Err(MibError::Blacklisted);
    }
    if (bit & MIB_ABI_V2_RESERVED_MASK) != 0 && (mask & MIB30_MASK) == 0 {
        return Err(MibError::AbiV2Reserved);
    }
    if (bit & mask) == 0 {
        return Err(MibError::NotReadable);
    }
    Ok(())
}

/// Check whether `mib_idx` is permitted for read under ABI v1.
pub const fn check_mib_read(mib_idx: u32) -> Result<(), MibError> {
    check_mib_read_mask(mib_idx, MIB_READ_MASK)
}

/// Check whether `mib_idx` is permitted for read under ABI v2 (`MIB30` opened).
pub const fn check_mib_read_v2(mib_idx: u32) -> Result<(), MibError> {
    check_mib_read_mask(mib_idx, MIB_READ_MASK_V2)
}

/// Check whether `mib_idx` is permitted for read for the negotiated ABI.
pub const fn check_mib_read_abi(mib_idx: u32, abi_v2: bool) -> Result<(), MibError> {
    check_mib_read_mask(mib_idx, if abi_v2 { MIB_READ_MASK_V2 } else { MIB_READ_MASK })
}

/// Validate a `MIB13` write value: high byte `0xA5`, reserved bits `[15:6]` = 0.
pub const fn validate_mib13_value(val: u32) -> Result<(), MibError> {
    if ((val >> AQM_MIB_MAGIC_SHIFT) & 0xFF) != AQM_MIB_MAGIC {
        return Err(MibError::BadMib13Magic);
    }
    if (val & AQM_MIB_RESERVED_MASK) != 0 {
        return Err(MibError::BadMib13ReservedBits);
    }
    Ok(())
}

/// Validate a `MIB30` write value.
///
/// `0` is an explicit revocation back to ABI v1 (firmware `poll_mib30` clears
/// `DP_Arena`/Q8 state when it reads zero). Any non-zero value must carry the
/// `0x5632` ("V2") magic in `[31:16]` and must not set reserved flag bits.
pub const fn validate_mib30_value(val: u32) -> Result<(), MibError> {
    if val == 0 {
        return Ok(());
    }
    if (val >> MIB30_MAGIC_SHIFT) != MIB30_V2_MAGIC {
        return Err(MibError::BadMib30Magic);
    }
    if (val & !MIB30_MAGIC_MASK & !MIB30_VALID_FLAGS_MASK) != 0 {
        return Err(MibError::BadMib30ReservedBits);
    }
    Ok(())
}

const fn check_mib_write_mask(mib_idx: u32, val: u32, mask: u32) -> Result<(), MibError> {
    if mib_idx >= 32 {
        return Err(MibError::OutOfRange);
    }
    let bit = 1u32 << mib_idx;
    if (bit & MIB_BLACKLIST_MASK) != 0 {
        return Err(MibError::Blacklisted);
    }
    if (bit & MIB_ABI_V2_RESERVED_MASK) != 0 && (mask & MIB30_MASK) == 0 {
        return Err(MibError::AbiV2Reserved);
    }
    if (bit & mask) == 0 {
        return Err(MibError::NotWritable);
    }
    if mib_idx == MIB13_IDX {
        return validate_mib13_value(val);
    }
    if mib_idx == MIB30_IDX {
        return validate_mib30_value(val);
    }
    Ok(())
}

/// Check whether writing `val` to `mib_idx` is permitted under ABI v1.
pub const fn check_mib_write(mib_idx: u32, val: u32) -> Result<(), MibError> {
    check_mib_write_mask(mib_idx, val, MIB_WRITE_MASK)
}

/// Check whether writing `val` to `mib_idx` is permitted under ABI v2 (`MIB30` opened).
pub const fn check_mib_write_v2(mib_idx: u32, val: u32) -> Result<(), MibError> {
    check_mib_write_mask(mib_idx, val, MIB_WRITE_MASK_V2)
}

/// Check whether writing `val` to `mib_idx` is permitted for the negotiated ABI.
pub const fn check_mib_write_abi(mib_idx: u32, val: u32, abi_v2: bool) -> Result<(), MibError> {
    check_mib_write_mask(mib_idx, val, if abi_v2 { MIB_WRITE_MASK_V2 } else { MIB_WRITE_MASK })
}

/// Build a valid `MIB13` register word.
#[inline]
pub const fn encode_mib13(epoch: u8, flags: u8) -> Result<u32, MibError> {
    let f = flags as u32;
    if (f & !AQM_MIB_VALID_FLAGS_MASK) != 0 {
        return Err(MibError::BadMib13ReservedBits);
    }
    Ok((AQM_MIB_MAGIC << AQM_MIB_MAGIC_SHIFT) | ((epoch as u32) << AQM_MIB_EPOCH_SHIFT) | f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blacklist_and_v2_rejected() {
        for idx in [0u32, 8, 9, 10, 11, 12, 14, 21, 23] {
            assert_eq!(check_mib_read(idx), Err(MibError::Blacklisted));
            assert_eq!(check_mib_write(idx, 0), Err(MibError::Blacklisted));
        }
        assert_eq!(check_mib_read(30), Err(MibError::AbiV2Reserved));
        assert_eq!(check_mib_write(30, 0), Err(MibError::AbiV2Reserved));
    }

    #[test]
    fn v2_mib30_only_extension_and_validation() {
        // v1 whitelists and v2 whitelists differ by exactly BIT(30).
        assert_eq!(MIB_READ_MASK_V2 ^ MIB_READ_MASK, MIB30_MASK);
        assert_eq!(MIB_WRITE_MASK_V2 ^ MIB_WRITE_MASK, MIB30_MASK);
        assert_eq!(MIB_READ_MASK_V2 & MIB_BLACKLIST_MASK, 0);
        assert_eq!(MIB_WRITE_MASK_V2 & MIB_BLACKLIST_MASK, 0);

        // Blacklisted MIBs stay rejected under v2 (read and write).
        for idx in [0u32, 8, 9, 10, 11, 12, 14, 21, 23] {
            assert_eq!(check_mib_read_v2(idx), Err(MibError::Blacklisted));
            assert_eq!(check_mib_read_abi(idx, true), Err(MibError::Blacklisted));
            assert_eq!(check_mib_write_v2(idx, 0), Err(MibError::Blacklisted));
            assert_eq!(check_mib_write_abi(idx, 0, true), Err(MibError::Blacklisted));
        }

        // No other MIB is opened under v2.
        for idx in [1u32, 2, 3, 4, 5, 6, 7, 31] {
            assert_eq!(check_mib_read_v2(idx), Err(MibError::NotReadable));
            assert_eq!(check_mib_write_v2(idx, 0), Err(MibError::NotWritable));
        }

        // MIB30 is readable and writable only once ABI v2 is negotiated.
        assert_eq!(check_mib_read(30), Err(MibError::AbiV2Reserved));
        assert_eq!(check_mib_write(30, 0), Err(MibError::AbiV2Reserved));
        assert_eq!(check_mib_read_v2(30), Ok(()));
        assert_eq!(check_mib_read_abi(30, true), Ok(()));
        assert_eq!(check_mib_write_v2(30, 0), Ok(()));
        assert_eq!(
            check_mib_write_v2(
                30,
                (MIB30_V2_MAGIC << MIB30_MAGIC_SHIFT)
                    | MIB30_FLAG_DP_ARENA_EN
                    | MIB30_FLAG_Q8_COALESCE_EN
                    | MIB30_FLAG_WIFI_RX_PPE_BYPASS
            ),
            Ok(())
        );
        assert_eq!(
            check_mib_write_v2(
                30,
                (MIB30_V2_MAGIC << MIB30_MAGIC_SHIFT) | MIB30_FLAG_WIFI_RX_PPE_BYPASS
            ),
            Ok(())
        );
        assert_eq!(
            check_mib_write_v2(
                30,
                (MIB30_V2_MAGIC << MIB30_MAGIC_SHIFT) | MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK
            ),
            Ok(())
        );
        assert_eq!(
            check_mib_write_v2(30, (MIB30_V2_MAGIC << MIB30_MAGIC_SHIFT) | 0x10),
            Err(MibError::BadMib30ReservedBits)
        );
        assert_eq!(check_mib_write_v2(30, 0xDEAD_0001), Err(MibError::BadMib30Magic));
        assert_eq!(check_mib_write_v2(30, 0x5632_8000), Err(MibError::BadMib30ReservedBits));

        // Explicit 4-bit S305-F03 combinations (bits 2|3, full 0x000F, and bit-4 rejection).
        assert_eq!(
            check_mib_write_v2(
                30,
                (MIB30_V2_MAGIC << MIB30_MAGIC_SHIFT)
                    | MIB30_FLAG_WIFI_RX_PPE_BYPASS
                    | MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK
            ),
            Ok(())
        );
        assert_eq!(check_mib_write_v2(30, 0x5632_000F), Ok(()));
        assert_eq!(
            check_mib_write_v2(30, 0x5632_0010),
            Err(MibError::BadMib30ReservedBits)
        );

        // All v1 whitelisted MIBs remain accessible under v2.
        for idx in [13u32, 15, 16, 17, 20, 24, 25, 26, 27, 28, 29] {
            assert_eq!(check_mib_read_v2(idx), Ok(()));
        }
        for idx in [13u32, 15, 18, 19, 22] {
            let val = if idx == 13 { 0xA501_0001 } else { 0x1234 };
            assert_eq!(check_mib_write_v2(idx, val), Ok(()));
        }
    }

    #[test]
    fn whitelists_exact_match() {
        for idx in [13u32, 15, 16, 17, 20, 24, 25, 26, 27, 28, 29] {
            assert_eq!(check_mib_read(idx), Ok(()));
        }
        for idx in [15u32, 18, 19, 22] {
            assert_eq!(check_mib_write(idx, 0x1234), Ok(()));
        }
        let valid_m13 = encode_mib13(3, (AQM_MIB_FLAG_EN | AQM_MIB_FLAG_STA_ECN) as u8).unwrap();
        assert_eq!(check_mib_write(13, valid_m13), Ok(()));
        assert_eq!(check_mib_write(13, 0x0000_0001), Err(MibError::BadMib13Magic));
        assert_eq!(
            check_mib_write(13, 0xA501_0101),
            Err(MibError::BadMib13ReservedBits)
        );
        assert_eq!(
            check_mib_write(13, 0xA501_0040),
            Err(MibError::BadMib13ReservedBits)
        );
    }

    #[test]
    fn dvfs_double_lock_off_and_mib15_thermal_pause_contract() {
        // IDEA-NPU-15 & IDEA-PWR-22 strictly default OFF and double-locked to 800 MHz.
        assert_eq!(NPU_CLK_LOCKED_MHZ, 800);
        assert!(!IDEA_NPU_15_CLK_DVFS_DEFAULT);
        assert!(!IDEA_PWR_22_THERM_DVFS_DEFAULT);
        for clk_cfg in [false, true] {
            for therm_cfg in [false, true] {
                assert!(!npu_dvfs_allowed(clk_cfg, therm_cfg));
                for req in [0u32, 600, 720, 800, 1000, u32::MAX] {
                    assert_eq!(effective_npu_clk_mhz(req, clk_cfg, therm_cfg), 800);
                }
            }
        }

        // MIB15 thermal feedforward pause signaling (bit 6, magic 0x5733).
        assert_eq!(check_mib_read(MIB15_IDX), Ok(()));
        assert_eq!(check_mib_write(MIB15_IDX, encode_mib15_thermal_pause(0x0001, true)), Ok(()));
        let paused = encode_mib15_thermal_pause(0x0015, true);
        assert_eq!(paused, (MIB15_W3_MAGIC << MIB15_MAGIC_SHIFT) | 0x0055);
        assert!(decode_mib15_thermal_pause(paused));

        // Explicit false clears bit 6 even if caller passed bit 6 inside base_flags.
        let cleared = encode_mib15_thermal_pause(0x0055, false);
        assert_eq!(cleared, (MIB15_W3_MAGIC << MIB15_MAGIC_SHIFT) | 0x0015);
        assert!(!decode_mib15_thermal_pause(cleared));

        // Bad magic fails open (returns false).
        assert!(!decode_mib15_thermal_pause(0));
        assert!(!decode_mib15_thermal_pause(MIB15_FLAG_THERMAL_PAUSE_NONCRIT));
        assert!(!decode_mib15_thermal_pause(0xDEAD_0040));
        assert!(!decode_mib15_thermal_pause(0xFFFF_FFFF));

        // W1-T12 MIB30 contract remains strictly untouched.
        assert_eq!(MIB30_VALID_FLAGS_MASK, 0x000F);
    }
}
