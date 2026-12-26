//! `DP_Arena` (`0x84040000..0x84140000`, 1 MiB) Controlled 6-Slot Reservation Interface.
//!
//! Reference: Master blueprint §2.2 #2 / §4.2 `W1-10` (`CANON-019`) & S3-05 audit.
//! Strictly bounded to `[0x8404_0000, 0x8414_0000)` with 64-byte alignment,
//! ABI v2 (`MIB30`) negotiation gate, and zero overlap with firmware/AOT/TLM/TR-471.
//!
//! 6-Slot Partition (`1,048,576 B = 1,024 KiB`):
//! - `S0` (`0x8404_0000`, 256 KiB): resident core telemetry / `MIB13`
//! - `S1` (`0x8408_0000`, 256 KiB): resident `MAINLINE` flow state
//! - `S2` (`0x840C_0000`, 128 KiB): `LAB-BENCH` `TR-471` (mutually exclusive with `S4`)
//! - `S3` (`0x840E_0000`, 128 KiB): `LAB-BENCH` `GDMA ch5` / snapshots (mutually exclusive with `S4`)
//! - `S4` (`0x8410_0000`, 128 KiB): `6C` `SW_EXPERIMENTAL` (default OFF, strictly `⊥ (S2 | S3)`)
//! - `S5` (`0x8412_0000`, 128 KiB): permanent `0 B` guardband (never reservable or writable)
//!
//! When `MIB30` is not negotiated, degrades 100% to ABI v1 and rejects all reservations/accesses.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const DP_ARENA_BASE: u32 = regs::DP_ARENA_BASE; // 0x8404_0000
pub const DP_ARENA_END: u32 = regs::DP_ARENA_END; // 0x8414_0000
pub const DP_ARENA_SIZE: u32 = regs::DP_ARENA_SIZE; // 0x10_0000 (1 MiB)
pub const DP_ARENA_ALIGN: u32 = 64;
pub const DP_ARENA_MAX_REGIONS: usize = 16;
pub const DP_ARENA_SLOT_COUNT: usize = 6;

pub const DP_ARENA_S0_BASE: u32 = 0x8404_0000;
pub const DP_ARENA_S0_SIZE: u32 = 256 * 1024; // 262,144 B (0x4_0000)

pub const DP_ARENA_S1_BASE: u32 = 0x8408_0000;
pub const DP_ARENA_S1_SIZE: u32 = 256 * 1024; // 262,144 B (0x4_0000)

pub const DP_ARENA_S2_BASE: u32 = 0x840C_0000;
pub const DP_ARENA_S2_SIZE: u32 = 128 * 1024; // 131,072 B (0x2_0000)

pub const DP_ARENA_S3_BASE: u32 = 0x840E_0000;
pub const DP_ARENA_S3_SIZE: u32 = 128 * 1024; // 131,072 B (0x2_0000)

pub const DP_ARENA_S4_BASE: u32 = 0x8410_0000;
pub const DP_ARENA_S4_SIZE: u32 = 128 * 1024; // 131,072 B (0x2_0000)

pub const DP_ARENA_S5_BASE: u32 = 0x8412_0000;
pub const DP_ARENA_S5_SIZE: u32 = 128 * 1024; // 131,072 B (0x2_0000)

/// Upper bound for usable reservations (strictly excludes permanent 0 B guardband `S5`).
pub const DP_ARENA_USABLE_END: u32 = DP_ARENA_S5_BASE; // 0x8412_0000
/// Maximum simultaneous active bytes across any valid profile (`S0+S1+S2+S3 = 768 KiB`).
pub const DP_ARENA_MAX_ACTIVE_BYTES: u32 = 768 * 1024;

/// On-chip SRAM admission hard ceilings (`CANON-021` / `6C` compile-time iron law).
pub const NPU_BUFFER_SRAM_BUDGET_BYTES: u32 = 14_240;
pub const NPU_DATA_SRAM_BUDGET_BYTES: u32 = 14_208;
/// `6C` AOT micro-operator pool geometry (`4 x 32 KiB = 128 KiB == DP_ARENA_S4_SIZE`).
pub const AOT_POOL_SLOT_COUNT: usize = regs::OP_SLOT_COUNT;
pub const AOT_POOL_SLOT_SIZE: u32 = regs::OP_SLOT_SIZE;
pub const AOT_POOL_TOTAL_BYTES: u32 = (AOT_POOL_SLOT_COUNT as u32) * AOT_POOL_SLOT_SIZE;
/// Hart 6 is the sole governance & AOT sandbox owner for `S4`.
pub const AOT_POOL_OWNER_HART: u8 = 6;

const SLOT_FREE: u8 = 0xFF;

pub const MIB30_V2_MAGIC: u32 = 0x5632; // "V2"
pub const MIB30_FLAG_DP_ARENA_EN: u32 = 1 << 0;
pub const MIB30_FLAG_Q8_COALESCE_EN: u32 = 1 << 1;
/// Runtime one-click bypass for Hart 1 Wi-Fi RX -> TDMA_TX_RING0 -> PPE direct offload.
/// When set (with `MIB30_V2_MAGIC`), Hart 1 falls back to legacy `txq[1]` -> Host-Out path.
pub const MIB30_FLAG_WIFI_RX_PPE_BYPASS: u32 = 1 << 2;
/// Runtime opt-in for RFC 1624 incremental DSCP remarking from `WDMA_QOS` (`w0[28:26]`)
/// on Wi-Fi TX fast-path (Harts 2 & 5).
pub const MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK: u32 = 1 << 3;
pub const MIB30_VALID_FLAGS_MASK: u32 = MIB30_FLAG_DP_ARENA_EN
    | MIB30_FLAG_Q8_COALESCE_EN
    | MIB30_FLAG_WIFI_RX_PPE_BYPASS
    | MIB30_FLAG_WIFI_TX_WDMA_DSCP_REMARK;

const _: () = {
    assert!(DP_ARENA_BASE == 0x8404_0000);
    assert!(DP_ARENA_END == 0x8414_0000);
    assert!(DP_ARENA_SIZE == 1_048_576);
    assert!(DP_ARENA_END - DP_ARENA_BASE == DP_ARENA_SIZE);
    assert!(DP_ARENA_END <= regs::OP_SLOT_BASE);
    assert!((DP_ARENA_BASE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_END & (DP_ARENA_ALIGN - 1)) == 0);

    // Exact 6-slot contiguous, non-overlapping, 64B-aligned layout check.
    assert!(DP_ARENA_S0_BASE == DP_ARENA_BASE);
    assert!(DP_ARENA_S0_BASE + DP_ARENA_S0_SIZE == DP_ARENA_S1_BASE);
    assert!(DP_ARENA_S1_BASE + DP_ARENA_S1_SIZE == DP_ARENA_S2_BASE);
    assert!(DP_ARENA_S2_BASE + DP_ARENA_S2_SIZE == DP_ARENA_S3_BASE);
    assert!(DP_ARENA_S3_BASE + DP_ARENA_S3_SIZE == DP_ARENA_S4_BASE);
    assert!(DP_ARENA_S4_BASE + DP_ARENA_S4_SIZE == DP_ARENA_S5_BASE);
    assert!(DP_ARENA_S5_BASE + DP_ARENA_S5_SIZE == DP_ARENA_END);
    assert!(DP_ARENA_USABLE_END == DP_ARENA_S5_BASE);

    assert!(
        DP_ARENA_S0_SIZE
            + DP_ARENA_S1_SIZE
            + DP_ARENA_S2_SIZE
            + DP_ARENA_S3_SIZE
            + DP_ARENA_S4_SIZE
            + DP_ARENA_S5_SIZE
            == DP_ARENA_SIZE
    );
    assert!(DP_ARENA_S0_SIZE + DP_ARENA_S1_SIZE == 512 * 1024);
    assert!(
        DP_ARENA_S0_SIZE + DP_ARENA_S1_SIZE + DP_ARENA_S2_SIZE + DP_ARENA_S3_SIZE
            == DP_ARENA_MAX_ACTIVE_BYTES
    );
    assert!(DP_ARENA_S0_SIZE + DP_ARENA_S1_SIZE + DP_ARENA_S4_SIZE == 640 * 1024);
    assert!(
        DP_ARENA_S0_SIZE + DP_ARENA_S1_SIZE + DP_ARENA_S4_SIZE <= DP_ARENA_MAX_ACTIVE_BYTES
    );

    assert!((DP_ARENA_S0_BASE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S1_BASE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S2_BASE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S3_BASE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S4_BASE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S5_BASE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S0_SIZE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S1_SIZE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S2_SIZE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S3_SIZE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S4_SIZE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_S5_SIZE & (DP_ARENA_ALIGN - 1)) == 0);

    // CANON-021 / 6C on-chip SRAM admission ceilings & 4x32 KiB AOT pool <-> S4 invariants.
    assert!(NPU_BUFFER_SRAM_BUDGET_BYTES == 14_240);
    assert!(NPU_DATA_SRAM_BUDGET_BYTES == 14_208);
    assert!(AOT_POOL_SLOT_COUNT == 4);
    assert!(AOT_POOL_SLOT_SIZE == 32_768);
    assert!(AOT_POOL_TOTAL_BYTES == 131_072);
    assert!(AOT_POOL_TOTAL_BYTES == DP_ARENA_S4_SIZE);
    assert!(DP_ARENA_S4_BASE == 0x8410_0000);
    assert!(DP_ARENA_S4_BASE + DP_ARENA_S4_SIZE == 0x8412_0000);
    assert!(DP_ARENA_S5_BASE == 0x8412_0000);
    assert!(DP_ARENA_S5_BASE + DP_ARENA_S5_SIZE == 0x8414_0000);
    assert!(crate::operator::OP_EXEC_PRIVATE_BASE >= DP_ARENA_END);
};

/// Fixed 6-slot partition enum for `DP_Arena` (`1,024 KiB`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum DpArenaSlot {
    S0 = 0,
    S1 = 1,
    S2 = 2,
    S3 = 3,
    S4 = 4,
    S5 = 5,
}

impl DpArenaSlot {
    #[inline]
    pub const fn phys_base(self) -> u32 {
        match self {
            Self::S0 => DP_ARENA_S0_BASE,
            Self::S1 => DP_ARENA_S1_BASE,
            Self::S2 => DP_ARENA_S2_BASE,
            Self::S3 => DP_ARENA_S3_BASE,
            Self::S4 => DP_ARENA_S4_BASE,
            Self::S5 => DP_ARENA_S5_BASE,
        }
    }

    #[inline]
    pub const fn size(self) -> u32 {
        match self {
            Self::S0 => DP_ARENA_S0_SIZE,
            Self::S1 => DP_ARENA_S1_SIZE,
            Self::S2 => DP_ARENA_S2_SIZE,
            Self::S3 => DP_ARENA_S3_SIZE,
            Self::S4 => DP_ARENA_S4_SIZE,
            Self::S5 => DP_ARENA_S5_SIZE,
        }
    }

    #[inline]
    pub const fn uncached_base(self) -> u32 {
        self.phys_base() - regs::NPU_ADDR_MASK
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn is_guard_band(self) -> bool {
        matches!(self, Self::S5)
    }
}

/// Parse `MIB30` ABI v2 negotiation register.
/// Returns `Some(flags)` iff upper 16 bits match `MIB30_V2_MAGIC` and no reserved flag bits are set.
#[inline]
pub const fn mib30_parse_flags(val: u32) -> Option<u32> {
    if (val >> 16) != MIB30_V2_MAGIC {
        return None;
    }
    let flags = val & 0xFFFF;
    if (flags & !MIB30_VALID_FLAGS_MASK) != 0 {
        return None;
    }
    Some(flags)
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum DpArenaErr {
    AbiV2Disabled,
    ZeroSize,
    OutOfMemory,
    SlotsFull,
    NotFound,
    DuplicateTag,
    InvalidHart,
    SlotConflict,
    GuardBandForbidden,
    ExperimentalDisabled,
    SlotAlreadyActive,
    VerifyZeroFailed,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct DpArenaRegion {
    pub active: bool,
    pub tag: u16,
    pub owner_hart: u8,
    pub phys_addr: u32,
    pub size: u32,
}

impl DpArenaRegion {
    pub const EMPTY: Self = Self {
        active: false,
        tag: 0,
        owner_hart: 0,
        phys_addr: 0,
        size: 0,
    };

    /// Convert physical address to NPU uncached DRAM alias (`phys - 0x40000000`).
    /// Returns `0` if the region is inactive or out of usable `DP_Arena` bounds.
    #[inline]
    pub const fn uncached_alias(&self) -> u32 {
        match self.try_uncached_alias() {
            Some(a) => a,
            None => 0,
        }
    }

    /// Checked conversion from physical `DP_Arena` address to NPU uncached DRAM alias.
    /// Rejects any range touching permanent guardband `S5` (`>= DP_ARENA_USABLE_END`).
    #[inline]
    pub const fn try_uncached_alias(&self) -> Option<u32> {
        if !self.active
            || self.size == 0
            || (self.phys_addr & (DP_ARENA_ALIGN - 1)) != 0
            || self.phys_addr < DP_ARENA_BASE
            || self.phys_addr >= DP_ARENA_USABLE_END
        {
            return None;
        }
        match self.phys_addr.checked_add(self.size) {
            Some(end) if end <= DP_ARENA_USABLE_END => {
                self.phys_addr.checked_sub(regs::NPU_ADDR_MASK)
            }
            _ => None,
        }
    }
}

/// Fixed-capacity bump-and-track + 6-slot ownership reservation manager for `DP_Arena`.
pub struct DpArena {
    pub v2_enabled: bool,
    /// Explicit wiring guard: `false` in firmware until a real datapath consumer calls `reserve()`.
    /// When `false`, `poll_mib30()` still parses `MIB30_FLAG_Q8_COALESCE_EN` while keeping
    /// `v2_enabled == false` (fail-closed) so firmware never advertises an unwired `DP_Arena`.
    pub consumer_wired: bool,
    pub q8_coalesce_negotiated: bool,
    /// Explicit opt-in gate for experimental `S4` micro-operator pool (default `false`).
    pub s4_experimental_enabled: bool,
    pub mib30_rejects: u32,
    cursor: u32,
    regions: [DpArenaRegion; DP_ARENA_MAX_REGIONS],
    active_count: usize,
    slot_owner: [u8; DP_ARENA_SLOT_COUNT],
}

impl DpArena {
    pub const fn new(v2_enabled: bool) -> Self {
        Self {
            v2_enabled,
            consumer_wired: true,
            q8_coalesce_negotiated: false,
            s4_experimental_enabled: false,
            mib30_rejects: 0,
            cursor: DP_ARENA_BASE,
            regions: [DpArenaRegion::EMPTY; DP_ARENA_MAX_REGIONS],
            active_count: 0,
            slot_owner: [SLOT_FREE; DP_ARENA_SLOT_COUNT],
        }
    }

    /// Construct a fail-closed `DpArena` for firmware builds that have no production `reserve()`
    /// consumer yet: `v2_enabled` remains `false` even if host sets `MIB30_FLAG_DP_ARENA_EN`.
    pub const fn new_fail_closed() -> Self {
        Self {
            v2_enabled: false,
            consumer_wired: false,
            q8_coalesce_negotiated: false,
            s4_experimental_enabled: false,
            mib30_rejects: 0,
            cursor: DP_ARENA_BASE,
            regions: [DpArenaRegion::EMPTY; DP_ARENA_MAX_REGIONS],
            active_count: 0,
            slot_owner: [SLOT_FREE; DP_ARENA_SLOT_COUNT],
        }
    }

    /// Revoke ABI v2 state: disable v2 flags, reset `S4` experimental gate, clear all active
    /// bump regions and fixed 6-slot ownership, and reset cursor to base.
    /// Note: emergency revocation resets metadata only; DRAM zeroing must be performed via
    /// [`Self::zero_and_release_slot`] on controlled profile exit or by the host controller.
    fn revoke_v2(&mut self) {
        self.v2_enabled = false;
        self.q8_coalesce_negotiated = false;
        self.s4_experimental_enabled = false;
        self.regions = [DpArenaRegion::EMPTY; DP_ARENA_MAX_REGIONS];
        self.active_count = 0;
        self.slot_owner = [SLOT_FREE; DP_ARENA_SLOT_COUNT];
        self.cursor = DP_ARENA_BASE;
    }

    /// Check `MIB30` for ABI v2 negotiation (`DP_Arena` + `Q8_COALESCE`).
    /// `MIB30` is the sole runtime authority once polled:
    /// - Valid `MIB30` (`0x5632` magic, zero reserved bits): updates `v2_enabled` and `q8_coalesce_negotiated`.
    /// - `val == 0` (unnegotiated or host-cleared): unconditionally revokes ABI v2 back to ABI v1 and clears reservations.
    /// - Non-zero malformed `MIB30` (bad magic or reserved bits): saturating-increments `mib30_rejects` and fails closed to ABI v1.
    pub fn poll_mib30<H: MmioOps + CacheOps>(&mut self, hal: &H) -> bool {
        let val = hal.read32(regs::NPU_MIB_V2_EXT);
        if val == 0 {
            if self.v2_enabled
                || self.q8_coalesce_negotiated
                || self.active_count > 0
                || self.any_slot_active()
                || self.s4_experimental_enabled
            {
                self.revoke_v2();
                hal.fence_rw();
            }
            return false;
        }
        match mib30_parse_flags(val) {
            Some(flags) => {
                let en = self.consumer_wired && (flags & MIB30_FLAG_DP_ARENA_EN) != 0;
                if !en
                    && (self.v2_enabled
                        || self.active_count > 0
                        || self.any_slot_active()
                        || self.s4_experimental_enabled)
                {
                    self.revoke_v2();
                } else {
                    self.v2_enabled = en;
                }
                self.q8_coalesce_negotiated = (flags & MIB30_FLAG_Q8_COALESCE_EN) != 0;
                hal.fence_rw();
            }
            None => {
                self.mib30_rejects = self.mib30_rejects.saturating_add(1);
                if self.v2_enabled
                    || self.q8_coalesce_negotiated
                    || self.active_count > 0
                    || self.any_slot_active()
                    || self.s4_experimental_enabled
                {
                    self.revoke_v2();
                    hal.fence_rw();
                }
            }
        }
        self.v2_enabled
    }

    #[inline]
    pub const fn bytes_used(&self) -> u32 {
        self.cursor - DP_ARENA_BASE
    }

    #[inline]
    pub const fn bytes_remaining(&self) -> u32 {
        DP_ARENA_USABLE_END.saturating_sub(self.cursor)
    }

    #[inline]
    pub const fn active_regions(&self) -> usize {
        self.active_count
    }

    #[inline]
    pub const fn slot_active(&self, slot: DpArenaSlot) -> bool {
        self.slot_owner[slot.index()] != SLOT_FREE
    }

    #[inline]
    pub const fn slot_owner(&self, slot: DpArenaSlot) -> Option<u8> {
        let owner = self.slot_owner[slot.index()];
        if owner == SLOT_FREE {
            None
        } else {
            Some(owner)
        }
    }

    /// Pre-admission check for `6C` AOT micro-operator pool on `S4` (Hart 6 exclusive).
    /// Requires ABI v2 (`v2_enabled`), `s4_experimental_enabled`, zero bump regions,
    /// `S2`/`S3` both inactive (`S4 ⊥ (S2 | S3)`), and active budget `<= 768 KiB`.
    pub const fn can_admit_s4_aot_pool(&self) -> Result<(), DpArenaErr> {
        if !self.v2_enabled {
            return Err(DpArenaErr::AbiV2Disabled);
        }
        if !self.s4_experimental_enabled {
            return Err(DpArenaErr::ExperimentalDisabled);
        }
        if self.active_count > 0 {
            return Err(DpArenaErr::SlotConflict);
        }
        if self.slot_active(DpArenaSlot::S2) || self.slot_active(DpArenaSlot::S3) {
            return Err(DpArenaErr::SlotConflict);
        }
        match self.slot_owner(DpArenaSlot::S4) {
            Some(owner) if owner != AOT_POOL_OWNER_HART => return Err(DpArenaErr::SlotConflict),
            Some(_) => {
                if self.active_slot_bytes() > DP_ARENA_MAX_ACTIVE_BYTES {
                    return Err(DpArenaErr::OutOfMemory);
                }
            }
            None => match self.active_slot_bytes().checked_add(DP_ARENA_S4_SIZE) {
                Some(total) if total <= DP_ARENA_MAX_ACTIVE_BYTES => {}
                _ => return Err(DpArenaErr::OutOfMemory),
            },
        }
        Ok(())
    }

    /// Idempotently ensure `S4` (`128 KiB`) is reserved for Hart 6 (`AOT_POOL_OWNER_HART`)
    /// under `6C` admission rules. If `S4` is already held by Hart 6, re-validates all
    /// invariants and returns the active `S4` region descriptor without error.
    pub fn ensure_s4_aot_pool_reserved(&mut self) -> Result<DpArenaRegion, DpArenaErr> {
        self.can_admit_s4_aot_pool()?;
        if self.slot_owner(DpArenaSlot::S4) == Some(AOT_POOL_OWNER_HART) {
            return Ok(DpArenaRegion {
                active: true,
                tag: 0x5300u16 | (DpArenaSlot::S4.index() as u16),
                owner_hart: AOT_POOL_OWNER_HART,
                phys_addr: DpArenaSlot::S4.phys_base(),
                size: DpArenaSlot::S4.size(),
            });
        }
        self.reserve_slot(DpArenaSlot::S4, AOT_POOL_OWNER_HART)
    }

    #[inline]
    const fn any_slot_active(&self) -> bool {
        let mut i = 0usize;
        while i < DP_ARENA_SLOT_COUNT {
            if self.slot_owner[i] != SLOT_FREE {
                return true;
            }
            i += 1;
        }
        false
    }

    #[inline]
    pub const fn active_slot_bytes(&self) -> u32 {
        let mut total = 0u32;
        if self.slot_owner[0] != SLOT_FREE {
            total += DP_ARENA_S0_SIZE;
        }
        if self.slot_owner[1] != SLOT_FREE {
            total += DP_ARENA_S1_SIZE;
        }
        if self.slot_owner[2] != SLOT_FREE {
            total += DP_ARENA_S2_SIZE;
        }
        if self.slot_owner[3] != SLOT_FREE {
            total += DP_ARENA_S3_SIZE;
        }
        if self.slot_owner[4] != SLOT_FREE {
            total += DP_ARENA_S4_SIZE;
        }
        total
    }

    /// Reserve a fixed 6-slot partition (`S0..S4`) with strict `S4 ⊥ (S2 | S3)` mutual exclusion.
    /// `S5` is permanently forbidden (`GuardBandForbidden`), and `S4` requires
    /// `s4_experimental_enabled == true` (`ExperimentalDisabled`).
    pub fn reserve_slot(
        &mut self,
        slot: DpArenaSlot,
        owner_hart: u8,
    ) -> Result<DpArenaRegion, DpArenaErr> {
        if !self.v2_enabled {
            return Err(DpArenaErr::AbiV2Disabled);
        }
        if owner_hart >= regs::MAX_CORE_NUM {
            return Err(DpArenaErr::InvalidHart);
        }
        if slot.is_guard_band() {
            return Err(DpArenaErr::GuardBandForbidden);
        }
        if slot == DpArenaSlot::S4 && !self.s4_experimental_enabled {
            return Err(DpArenaErr::ExperimentalDisabled);
        }
        let idx = slot.index();
        if self.active_count > 0 {
            return Err(DpArenaErr::SlotConflict);
        }
        if self.slot_owner[idx] != SLOT_FREE {
            return Err(DpArenaErr::SlotAlreadyActive);
        }
        // Strict mutual exclusion: S4 ⊥ (S2 | S3).
        match slot {
            DpArenaSlot::S4 => {
                if self.slot_active(DpArenaSlot::S2) || self.slot_active(DpArenaSlot::S3) {
                    return Err(DpArenaErr::SlotConflict);
                }
            }
            DpArenaSlot::S2 | DpArenaSlot::S3 => {
                if self.slot_active(DpArenaSlot::S4) {
                    return Err(DpArenaErr::SlotConflict);
                }
            }
            _ => {}
        }
        let next_bytes = self
            .active_slot_bytes()
            .checked_add(slot.size())
            .ok_or(DpArenaErr::OutOfMemory)?;
        if next_bytes > DP_ARENA_MAX_ACTIVE_BYTES {
            return Err(DpArenaErr::OutOfMemory);
        }
        self.slot_owner[idx] = owner_hart;
        Ok(DpArenaRegion {
            active: true,
            tag: 0x5300u16 | (idx as u16),
            owner_hart,
            phys_addr: slot.phys_base(),
            size: slot.size(),
        })
    }

    /// Release ownership of a fixed slot (`S0..S4`). Does not zero DRAM; prefer
    /// [`Self::zero_and_release_slot`] on profile transitions.
    pub fn release_slot(&mut self, slot: DpArenaSlot) -> Result<(), DpArenaErr> {
        if !self.v2_enabled {
            return Err(DpArenaErr::AbiV2Disabled);
        }
        if slot.is_guard_band() {
            return Err(DpArenaErr::GuardBandForbidden);
        }
        let idx = slot.index();
        if self.slot_owner[idx] == SLOT_FREE {
            return Err(DpArenaErr::NotFound);
        }
        self.slot_owner[idx] = SLOT_FREE;
        Ok(())
    }

    /// 4-step exit zero & release sequence for a fixed slot (`S0..S4`):
    /// 1. Validate ABI v2 enabled, non-guardband, and slot currently active;
    /// 2. Zero full slot via uncached DRAM alias;
    /// 3. Invalidate D-cache range and execute `fence_rw()`;
    /// 4. Read back every word to verify zero before releasing slot ownership.
    pub fn zero_and_release_slot<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        slot: DpArenaSlot,
    ) -> Result<(), DpArenaErr> {
        if !self.v2_enabled {
            return Err(DpArenaErr::AbiV2Disabled);
        }
        if slot.is_guard_band() {
            return Err(DpArenaErr::GuardBandForbidden);
        }
        let idx = slot.index();
        if self.slot_owner[idx] == SLOT_FREE {
            return Err(DpArenaErr::NotFound);
        }
        let uncached = slot.uncached_base();
        let size = slot.size();
        let mut off = 0u32;
        while off < size {
            hal.write32(uncached + off, 0);
            off += 4;
        }
        hal.dcache_inv_range(slot.phys_base(), size);
        hal.fence_rw();
        off = 0;
        while off < size {
            if hal.read32(uncached + off) != 0 {
                return Err(DpArenaErr::VerifyZeroFailed);
            }
            off += 4;
        }
        self.slot_owner[idx] = SLOT_FREE;
        Ok(())
    }

    /// Verify permanent `0 B` guardband `S5` (`0x8412_0000..0x8413_FFFF`) is strictly all zero.
    pub fn verify_s5_guardband_zero<H: MmioOps>(&self, hal: &H) -> bool {
        let uncached = DpArenaSlot::S5.uncached_base();
        let size = DpArenaSlot::S5.size();
        let mut off = 0u32;
        while off < size {
            if hal.read32(uncached + off) != 0 {
                return false;
            }
            off += 4;
        }
        true
    }

    /// Reserve a 64-byte-aligned region strictly within usable `DP_Arena` bounds:
    /// - Mutually exclusive with active fixed slots (`SlotConflict`);
    /// - Excludes `S4` when `s4_experimental_enabled == false`, and always excludes `S5`;
    /// - Enforces total active budget `<= DP_ARENA_MAX_ACTIVE_BYTES` (`768 KiB`).
    pub fn reserve(
        &mut self,
        tag: u16,
        owner_hart: u8,
        size: u32,
    ) -> Result<DpArenaRegion, DpArenaErr> {
        if !self.v2_enabled {
            return Err(DpArenaErr::AbiV2Disabled);
        }
        if self.any_slot_active() {
            return Err(DpArenaErr::SlotConflict);
        }
        if owner_hart >= regs::MAX_CORE_NUM {
            return Err(DpArenaErr::InvalidHart);
        }
        if size == 0 {
            return Err(DpArenaErr::ZeroSize);
        }
        let aligned_size = align_up(size, DP_ARENA_ALIGN).ok_or(DpArenaErr::OutOfMemory)?;
        let aligned_base = align_up(self.cursor, DP_ARENA_ALIGN).ok_or(DpArenaErr::OutOfMemory)?;
        let end = aligned_base
            .checked_add(aligned_size)
            .ok_or(DpArenaErr::OutOfMemory)?;
        let bump_limit = if self.s4_experimental_enabled {
            DP_ARENA_USABLE_END
        } else {
            DP_ARENA_S4_BASE
        };
        if aligned_base < DP_ARENA_BASE
            || end > bump_limit
            || (end - DP_ARENA_BASE) > DP_ARENA_MAX_ACTIVE_BYTES
        {
            return Err(DpArenaErr::OutOfMemory);
        }

        let mut free_slot: Option<usize> = None;
        let mut i = 0usize;
        while i < DP_ARENA_MAX_REGIONS {
            if self.regions[i].active {
                if self.regions[i].tag == tag {
                    return Err(DpArenaErr::DuplicateTag);
                }
            } else if free_slot.is_none() {
                free_slot = Some(i);
            }
            i += 1;
        }
        let slot = free_slot.ok_or(DpArenaErr::SlotsFull)?;

        let reg = DpArenaRegion {
            active: true,
            tag,
            owner_hart,
            phys_addr: aligned_base,
            size: aligned_size,
        };
        self.regions[slot] = reg;
        self.cursor = end;
        self.active_count = self.active_count.saturating_add(1);
        Ok(reg)
    }

    /// Release a previously reserved region by `tag`. If all regions are released, reclaims bump cursor.
    pub fn release(&mut self, tag: u16) -> Result<(), DpArenaErr> {
        if !self.v2_enabled {
            return Err(DpArenaErr::AbiV2Disabled);
        }
        let mut i = 0usize;
        while i < DP_ARENA_MAX_REGIONS {
            if self.regions[i].active && self.regions[i].tag == tag {
                self.regions[i] = DpArenaRegion::EMPTY;
                self.active_count = self.active_count.saturating_sub(1);
                if self.active_count == 0 {
                    self.cursor = DP_ARENA_BASE;
                }
                return Ok(());
            }
            i += 1;
        }
        Err(DpArenaErr::NotFound)
    }

    /// Verify a non-empty physical address range lies strictly inside an active ABI v2 reservation
    /// (bump region or fixed slot `S0..S4`) and never enters permanent `S5` guardband.
    pub fn contains(&self, phys_addr: u32, len: u32) -> bool {
        if !self.v2_enabled || len == 0 || phys_addr < DP_ARENA_BASE {
            return false;
        }
        let Some(end) = phys_addr.checked_add(len) else {
            return false;
        };
        if end > DP_ARENA_USABLE_END {
            return false;
        }
        let mut i = 0usize;
        while i < DP_ARENA_MAX_REGIONS {
            let r = self.regions[i];
            if r.active && phys_addr >= r.phys_addr && end <= r.phys_addr.saturating_add(r.size) {
                return true;
            }
            i += 1;
        }
        let slots = [
            DpArenaSlot::S0,
            DpArenaSlot::S1,
            DpArenaSlot::S2,
            DpArenaSlot::S3,
            DpArenaSlot::S4,
        ];
        let mut s = 0usize;
        while s < slots.len() {
            let slot = slots[s];
            if self.slot_owner[slot.index()] != SLOT_FREE {
                let base = slot.phys_base();
                if phys_addr >= base && end <= base.saturating_add(slot.size()) {
                    return true;
                }
            }
            s += 1;
        }
        false
    }
}

#[inline]
const fn align_up(val: u32, align: u32) -> Option<u32> {
    let mask = align - 1;
    match val.checked_add(mask) {
        Some(v) => Some(v & !mask),
        None => None,
    }
}

// ============================================================================
// SUPER-12: 8-Hart Heterogeneous Micro-Orchestration & Dual-Timer Sync Contract
// ============================================================================

/// Total RISC-V harts in the AN7581 NPU complex (`Hart 0..7`).
pub const SUPER12_HART_COUNT: usize = 8;

/// Static architectural role per NPU hart (zero overlap, zero `HW_MUTEX`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum HartRole {
    /// Hart 0: W3 50ms supervisor / Mailbox / Bank A Timer 0 (`irq=18`).
    W3SupervisorMailbox = 0,
    /// Harts 1..5: Wi-Fi 7 datapath hot path (zero control timers; Hart 5 sleeps in `nputx0`).
    Wifi7DatapathHot = 1,
    /// Hart 6: Governance / telemetry / AOT sandbox (`Timer 1 irq=19` active, `Timer 3 irq=21` idle).
    GovernanceTelemetryAot = 2,
    /// Hart 7: Tunnel / FastTab / TR-471 line-rate tester (`Timer 2 irq=20`).
    TunnelFasttabTr471 = 3,
}

/// Compile-time static ownership entry for one NPU hart (`SUPER-12`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct HartOrchestrationEntry {
    pub hart_id: u8,
    pub role: HartRole,
    /// Primary exclusive `Bank A` (`200 MHz`) NPU timer ID (`0..3`), if any.
    pub primary_bank_a_timer: Option<u8>,
    /// Primary PLIC IRQ number for `primary_bank_a_timer` (`18..21`), if any.
    pub primary_bank_a_irq: Option<u32>,
    /// Secondary exclusive `Bank A` idle timer ID (Hart 6 `!op_active` -> `Timer 3`), if any.
    pub idle_bank_a_timer: Option<u8>,
    /// Secondary PLIC IRQ number for `idle_bank_a_timer` (Hart 6 `!op_active` -> `irq=21`), if any.
    pub idle_bank_a_irq: Option<u32>,
    /// Hardware mutex usage forbidden on all harts (`false` across the entire table).
    pub uses_hw_mutex: bool,
    /// True only for Hart 5 which is idle and eligible for sleep in `nputx0` mode.
    pub can_sleep_in_nputx0: bool,
}

/// Static 8-Hart micro-orchestration table (`SUPER-12`, zero overlap, zero `HW_MUTEX`).
pub const SUPER12_HART_TABLE: [HartOrchestrationEntry; SUPER12_HART_COUNT] = [
    HartOrchestrationEntry {
        hart_id: 0,
        role: HartRole::W3SupervisorMailbox,
        primary_bank_a_timer: Some(0),
        primary_bank_a_irq: Some(18),
        idle_bank_a_timer: None,
        idle_bank_a_irq: None,
        uses_hw_mutex: false,
        can_sleep_in_nputx0: false,
    },
    HartOrchestrationEntry {
        hart_id: 1,
        role: HartRole::Wifi7DatapathHot,
        primary_bank_a_timer: None,
        primary_bank_a_irq: None,
        idle_bank_a_timer: None,
        idle_bank_a_irq: None,
        uses_hw_mutex: false,
        can_sleep_in_nputx0: false,
    },
    HartOrchestrationEntry {
        hart_id: 2,
        role: HartRole::Wifi7DatapathHot,
        primary_bank_a_timer: None,
        primary_bank_a_irq: None,
        idle_bank_a_timer: None,
        idle_bank_a_irq: None,
        uses_hw_mutex: false,
        can_sleep_in_nputx0: false,
    },
    HartOrchestrationEntry {
        hart_id: 3,
        role: HartRole::Wifi7DatapathHot,
        primary_bank_a_timer: None,
        primary_bank_a_irq: None,
        idle_bank_a_timer: None,
        idle_bank_a_irq: None,
        uses_hw_mutex: false,
        can_sleep_in_nputx0: false,
    },
    HartOrchestrationEntry {
        hart_id: 4,
        role: HartRole::Wifi7DatapathHot,
        primary_bank_a_timer: None,
        primary_bank_a_irq: None,
        idle_bank_a_timer: None,
        idle_bank_a_irq: None,
        uses_hw_mutex: false,
        can_sleep_in_nputx0: false,
    },
    HartOrchestrationEntry {
        hart_id: 5,
        role: HartRole::Wifi7DatapathHot,
        primary_bank_a_timer: None,
        primary_bank_a_irq: None,
        idle_bank_a_timer: None,
        idle_bank_a_irq: None,
        uses_hw_mutex: false,
        can_sleep_in_nputx0: true,
    },
    HartOrchestrationEntry {
        hart_id: 6,
        role: HartRole::GovernanceTelemetryAot,
        primary_bank_a_timer: Some(1),
        primary_bank_a_irq: Some(19),
        idle_bank_a_timer: Some(3),
        idle_bank_a_irq: Some(21),
        uses_hw_mutex: false,
        can_sleep_in_nputx0: false,
    },
    HartOrchestrationEntry {
        hart_id: 7,
        role: HartRole::TunnelFasttabTr471,
        primary_bank_a_timer: Some(2),
        primary_bank_a_irq: Some(20),
        idle_bank_a_timer: None,
        idle_bank_a_irq: None,
        uses_hw_mutex: false,
        can_sleep_in_nputx0: false,
    },
];

/// Look up the static `SUPER-12` orchestration entry for `hart_id` (`0..7`).
#[inline]
pub const fn super12_hart_entry(hart_id: u8) -> Option<HartOrchestrationEntry> {
    if (hart_id as usize) < SUPER12_HART_COUNT {
        Some(SUPER12_HART_TABLE[hart_id as usize])
    } else {
        None
    }
}

/// `Bank A` (NPU domain `Timer 0..3`): `200 MHz` (`5 ns/tick`).
pub const BANK_A_NPU_TIMER_HZ: u64 = 200_000_000;
pub const BANK_A_NS_PER_TICK: u64 = 5;
pub const BANK_A_TIMER_COUNT: u8 = 4;

/// `Bank B` (SoC APB domain `Timer 0..2`, `S4-04` empirically verified `bus_clk / 2 = 150.000 MHz`).
/// `Timer 3` is permanently owned by `airoha_wdt` and strictly forbidden.
pub const BANK_B_APB_TIMER_NOMINAL_HZ: u64 = 150_000_000;
/// `S4-04` hardware-measured `Bank B` `Timer 1` calibration anchor (`149,951,188 Hz`).
pub const BANK_B_APB_S404_OBSERVED_HZ: u64 = 149_951_188;
pub const BANK_B_APB_USABLE_TIMER_COUNT: u8 = 3; // Timer 0..=2
pub const BANK_B_APB_WDT_RESERVED_TIMER: u8 = 3; // airoha_wdt (strictly forbidden)

/// Cross-clock drift tolerance (`<= 50 ppm`, aligned with `W2-T08` / `CANON-039`).
pub const SUPER12_DRIFT_PPM_LIMIT: u32 = 50;

/// Returns `true` iff `timer_id` is a usable `Bank B` APB timer (`0..=2`).
/// Permanently rejects `Timer 3` (`airoha_wdt`) and any out-of-range ID.
#[inline]
pub const fn bank_b_apb_timer_allowed(timer_id: u8) -> bool {
    timer_id < BANK_B_APB_USABLE_TIMER_COUNT
}

/// Exact, overflow-free pure integer conversion from `Bank A` (`200 MHz`) ticks to
/// `Bank B` (`150 MHz`) ticks using the exact `3:4` ratio (`(ticks_a * 3) / 4` via `u128`).
#[inline]
pub const fn bank_a_to_bank_b_ticks(ticks_a: u64) -> u64 {
    (((ticks_a as u128) * 3) / 4) as u64
}

/// Exact, overflow-free pure integer conversion from `Bank B` (`150 MHz`) ticks to
/// `Bank A` (`200 MHz`) ticks using the exact `4:3` ratio (`(ticks_b * 4) / 3` via `u128`,
/// saturating at `u64::MAX` when `ticks_b > u64::MAX * 3 / 4`).
#[inline]
pub const fn bank_b_to_bank_a_ticks(ticks_b: u64) -> u64 {
    let scaled = ((ticks_b as u128) * 4) / 3;
    if scaled > (u64::MAX as u128) {
        u64::MAX
    } else {
        scaled as u64
    }
}

/// Convert `Bank A` (`200 MHz`, `5 ns/tick`) ticks to nanoseconds (saturating, zero div/float).
#[inline]
pub const fn bank_a_ticks_to_ns(ticks_a: u64) -> u64 {
    ticks_a.saturating_mul(BANK_A_NS_PER_TICK)
}

/// Compute absolute cross-domain clock drift in parts-per-million (`ppm`), pure integer.
/// Returns `None` when `expected_ticks == 0`.
#[inline]
pub const fn drift_ppm(measured_ticks: u64, expected_ticks: u64) -> Option<u32> {
    if expected_ticks == 0 {
        return None;
    }
    let diff = if measured_ticks >= expected_ticks {
        measured_ticks - expected_ticks
    } else {
        expected_ticks - measured_ticks
    };
    let ppm = ((diff as u128) * 1_000_000) / (expected_ticks as u128);
    if ppm > (u32::MAX as u128) {
        Some(u32::MAX)
    } else {
        Some(ppm as u32)
    }
}

/// Returns `true` iff `measured_ticks` is within `max_ppm` of `expected_ticks` (`expected > 0`).
#[inline]
pub const fn drift_ppm_bounded(measured_ticks: u64, expected_ticks: u64, max_ppm: u32) -> bool {
    match drift_ppm(measured_ticks, expected_ticks) {
        Some(ppm) => ppm <= max_ppm,
        None => false,
    }
}

const _: () = {
    assert!(SUPER12_HART_COUNT == regs::MAX_CORE_NUM as usize);
    assert!(BANK_A_NPU_TIMER_HZ * BANK_A_NS_PER_TICK == 1_000_000_000);
    assert!(BANK_A_NPU_TIMER_HZ * 3 == BANK_B_APB_TIMER_NOMINAL_HZ * 4);
    assert!(bank_a_to_bank_b_ticks(BANK_A_NPU_TIMER_HZ) == BANK_B_APB_TIMER_NOMINAL_HZ);
    assert!(bank_b_to_bank_a_ticks(BANK_B_APB_TIMER_NOMINAL_HZ) == BANK_A_NPU_TIMER_HZ);
    assert!(bank_a_ticks_to_ns(BANK_A_NPU_TIMER_HZ) == 1_000_000_000);
    assert!(!bank_b_apb_timer_allowed(BANK_B_APB_WDT_RESERVED_TIMER));
    assert!(bank_b_apb_timer_allowed(0));
    assert!(bank_b_apb_timer_allowed(1));
    assert!(bank_b_apb_timer_allowed(2));

    // Verify 8-Hart table: zero HW_MUTEX, orthogonal Bank A Timer 0..3 ownership, Harts 1..5 timerless.
    let mut timer_mask = 0u8;
    let mut irq_mask = 0u32;
    let mut i = 0usize;
    while i < SUPER12_HART_COUNT {
        let e = SUPER12_HART_TABLE[i];
        assert!(e.hart_id as usize == i);
        assert!(!e.uses_hw_mutex);
        if i >= 1 && i <= 5 {
            assert!(matches!(e.role, HartRole::Wifi7DatapathHot));
            assert!(e.primary_bank_a_timer.is_none());
            assert!(e.primary_bank_a_irq.is_none());
            assert!(e.idle_bank_a_timer.is_none());
            assert!(e.idle_bank_a_irq.is_none());
            assert!(e.can_sleep_in_nputx0 == (i == 5));
        } else {
            assert!(!e.can_sleep_in_nputx0);
        }
        if let Some(t) = e.primary_bank_a_timer {
            assert!(t < BANK_A_TIMER_COUNT);
            let bit = 1u8 << t;
            assert!((timer_mask & bit) == 0);
            timer_mask |= bit;
        }
        if let Some(t) = e.idle_bank_a_timer {
            assert!(t < BANK_A_TIMER_COUNT);
            let bit = 1u8 << t;
            assert!((timer_mask & bit) == 0);
            timer_mask |= bit;
        }
        if let Some(irq) = e.primary_bank_a_irq {
            assert!(irq >= 18 && irq <= 21);
            let bit = 1u32 << irq;
            assert!((irq_mask & bit) == 0);
            irq_mask |= bit;
        }
        if let Some(irq) = e.idle_bank_a_irq {
            assert!(irq >= 18 && irq <= 21);
            let bit = 1u32 << irq;
            assert!((irq_mask & bit) == 0);
            irq_mask |= bit;
        }
        i += 1;
    }
    assert!(timer_mask == 0b1111);
    assert!(irq_mask == ((1u32 << 18) | (1u32 << 19) | (1u32 << 20) | (1u32 << 21)));
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canon021_s4_aot_pool_admission_and_idempotency() {
        let mut arena = DpArena::new(false);
        assert_eq!(arena.can_admit_s4_aot_pool(), Err(DpArenaErr::AbiV2Disabled));

        arena.v2_enabled = true;
        assert!(!arena.s4_experimental_enabled);
        assert_eq!(
            arena.can_admit_s4_aot_pool(),
            Err(DpArenaErr::ExperimentalDisabled)
        );

        arena.s4_experimental_enabled = true;
        // S2 or S3 active -> strict S4 ⊥ (S2 | S3) conflict
        let _ = arena.reserve_slot(DpArenaSlot::S2, 7).unwrap();
        assert_eq!(
            arena.ensure_s4_aot_pool_reserved(),
            Err(DpArenaErr::SlotConflict)
        );
        arena.release_slot(DpArenaSlot::S2).unwrap();

        let _ = arena.reserve_slot(DpArenaSlot::S3, 7).unwrap();
        assert_eq!(
            arena.ensure_s4_aot_pool_reserved(),
            Err(DpArenaErr::SlotConflict)
        );
        arena.release_slot(DpArenaSlot::S3).unwrap();

        // S5 permanent guardband is always rejected
        assert_eq!(
            arena.reserve_slot(DpArenaSlot::S5, 6),
            Err(DpArenaErr::GuardBandForbidden)
        );

        // S0 + S1 + S4 = 640 KiB <= 768 KiB allowed, Hart 6 owns S4, idempotent re-check passes
        let _ = arena.reserve_slot(DpArenaSlot::S0, 0).unwrap();
        let _ = arena.reserve_slot(DpArenaSlot::S1, 1).unwrap();
        let r4_a = arena.ensure_s4_aot_pool_reserved().unwrap();
        assert_eq!(r4_a.phys_addr, DP_ARENA_S4_BASE);
        assert_eq!(r4_a.size, AOT_POOL_TOTAL_BYTES);
        assert_eq!(r4_a.owner_hart, AOT_POOL_OWNER_HART);
        assert_eq!(arena.slot_owner(DpArenaSlot::S4), Some(6));
        assert!(arena.active_slot_bytes() <= DP_ARENA_MAX_ACTIVE_BYTES);

        let r4_b = arena.ensure_s4_aot_pool_reserved().unwrap();
        assert_eq!(r4_a, r4_b);

        // If S4 is owned by a non-Hart-6 owner, admission must reject
        arena.release_slot(DpArenaSlot::S4).unwrap();
        let _ = arena.reserve_slot(DpArenaSlot::S4, 0).unwrap();
        assert_eq!(
            arena.ensure_s4_aot_pool_reserved(),
            Err(DpArenaErr::SlotConflict)
        );
    }

    #[test]
    fn super12_hart_table_and_dual_timer_sync_contract() {
        for h in 0u8..8 {
            let e = super12_hart_entry(h).expect("hart 0..7 must exist");
            assert_eq!(e.hart_id, h);
            assert!(!e.uses_hw_mutex);
        }
        assert!(super12_hart_entry(8).is_none());

        assert_eq!(super12_hart_entry(0).unwrap().primary_bank_a_timer, Some(0));
        assert_eq!(super12_hart_entry(0).unwrap().primary_bank_a_irq, Some(18));
        assert_eq!(super12_hart_entry(6).unwrap().primary_bank_a_timer, Some(1));
        assert_eq!(super12_hart_entry(6).unwrap().primary_bank_a_irq, Some(19));
        assert_eq!(super12_hart_entry(6).unwrap().idle_bank_a_timer, Some(3));
        assert_eq!(super12_hart_entry(6).unwrap().idle_bank_a_irq, Some(21));
        assert_eq!(super12_hart_entry(7).unwrap().primary_bank_a_timer, Some(2));
        assert_eq!(super12_hart_entry(7).unwrap().primary_bank_a_irq, Some(20));

        // Bank B APB Timer 3 is permanently reserved for airoha_wdt
        assert!(bank_b_apb_timer_allowed(0));
        assert!(bank_b_apb_timer_allowed(1));
        assert!(bank_b_apb_timer_allowed(2));
        assert!(!bank_b_apb_timer_allowed(3));
        assert!(!bank_b_apb_timer_allowed(4));

        // Exact 4:3 integer conversions & overflow/saturation boundaries
        assert_eq!(bank_a_to_bank_b_ticks(0), 0);
        assert_eq!(bank_a_to_bank_b_ticks(4), 3);
        assert_eq!(bank_a_to_bank_b_ticks(200_000_000), 150_000_000);
        assert_eq!(bank_b_to_bank_a_ticks(0), 0);
        assert_eq!(bank_b_to_bank_a_ticks(3), 4);
        assert_eq!(bank_b_to_bank_a_ticks(150_000_000), 200_000_000);
        assert_eq!(
            bank_a_to_bank_b_ticks(u64::MAX),
            (((u64::MAX as u128) * 3) / 4) as u64
        );
        assert_eq!(bank_b_to_bank_a_ticks(u64::MAX), u64::MAX);
        assert_eq!(bank_a_ticks_to_ns(1), 5);
        assert_eq!(bank_a_ticks_to_ns(200_000_000), 1_000_000_000);
        assert_eq!(bank_a_ticks_to_ns(u64::MAX), u64::MAX);

        // Cross-clock drift PPM bounds (aligned with CANON-039 <= 50 ppm)
        assert_eq!(drift_ppm(100, 0), None);
        assert!(!drift_ppm_bounded(100, 0, SUPER12_DRIFT_PPM_LIMIT));
        assert_eq!(drift_ppm(1_000_000, 1_000_000), Some(0));
        assert!(drift_ppm_bounded(1_000_050, 1_000_000, SUPER12_DRIFT_PPM_LIMIT));
        assert!(drift_ppm_bounded(999_950, 1_000_000, SUPER12_DRIFT_PPM_LIMIT));
        assert!(!drift_ppm_bounded(1_000_051, 1_000_000, SUPER12_DRIFT_PPM_LIMIT));
        assert!(!drift_ppm_bounded(999_949, 1_000_000, SUPER12_DRIFT_PPM_LIMIT));
        // S4-04 observed 149,951,188 Hz vs 150,000,000 Hz nominal = 325 ppm (crystal offset)
        assert_eq!(
            drift_ppm(BANK_B_APB_S404_OBSERVED_HZ, BANK_B_APB_TIMER_NOMINAL_HZ),
            Some(325)
        );
    }
}
