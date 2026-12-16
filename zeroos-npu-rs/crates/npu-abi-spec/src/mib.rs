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

/// `MIB30` is reserved for ABI v2 (`DP_Arena` / extended control); rejected under v1.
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

/// Compile-time security proofs for MIB masks.
const _: () = {
    assert!((MIB_READ_MASK & MIB_BLACKLIST_MASK) == 0);
    assert!((MIB_WRITE_MASK & MIB_BLACKLIST_MASK) == 0);
    assert!((MIB_READ_MASK & MIB_ABI_V2_RESERVED_MASK) == 0);
    assert!((MIB_WRITE_MASK & MIB_ABI_V2_RESERVED_MASK) == 0);
    assert!(
        (AQM_MIB_MAGIC_MASK | AQM_MIB_EPOCH_MASK | AQM_MIB_RESERVED_MASK | AQM_MIB_VALID_FLAGS_MASK)
            == 0xFFFF_FFFF
    );
    assert!((AQM_MIB_RESERVED_MASK & AQM_MIB_VALID_FLAGS_MASK) == 0);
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
}

/// Check whether `mib_idx` is permitted for read under ABI v1.
pub const fn check_mib_read(mib_idx: u32) -> Result<(), MibError> {
    if mib_idx >= 32 {
        return Err(MibError::OutOfRange);
    }
    let bit = 1u32 << mib_idx;
    if (bit & MIB_BLACKLIST_MASK) != 0 {
        return Err(MibError::Blacklisted);
    }
    if (bit & MIB_ABI_V2_RESERVED_MASK) != 0 {
        return Err(MibError::AbiV2Reserved);
    }
    if (bit & MIB_READ_MASK) == 0 {
        return Err(MibError::NotReadable);
    }
    Ok(())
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

/// Check whether writing `val` to `mib_idx` is permitted under ABI v1.
pub const fn check_mib_write(mib_idx: u32, val: u32) -> Result<(), MibError> {
    if mib_idx >= 32 {
        return Err(MibError::OutOfRange);
    }
    let bit = 1u32 << mib_idx;
    if (bit & MIB_BLACKLIST_MASK) != 0 {
        return Err(MibError::Blacklisted);
    }
    if (bit & MIB_ABI_V2_RESERVED_MASK) != 0 {
        return Err(MibError::AbiV2Reserved);
    }
    if (bit & MIB_WRITE_MASK) == 0 {
        return Err(MibError::NotWritable);
    }
    if mib_idx == MIB13_IDX {
        return validate_mib13_value(val);
    }
    Ok(())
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
}
