//! `DP_Arena` (`0x84040000..0x84140000`, 1 MiB) Controlled Reservation Interface.
//!
//! Reference: Master blueprint §3.4 (ABI v2 target).
//! Strictly bounded to `[0x8404_0000, 0x8414_0000)` with 64-byte alignment,
//! ABI v2 (`MIB30`) negotiation gate, and zero overlap with firmware/AOT/TLM/TR-471.
//! When `MIB30` is not negotiated, degrades 100% to ABI v1 and rejects all reservations/accesses.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const DP_ARENA_BASE: u32 = regs::DP_ARENA_BASE; // 0x8404_0000
pub const DP_ARENA_END: u32 = regs::DP_ARENA_END; // 0x8414_0000
pub const DP_ARENA_SIZE: u32 = regs::DP_ARENA_SIZE; // 0x10_0000 (1 MiB)
pub const DP_ARENA_ALIGN: u32 = 64;
pub const DP_ARENA_MAX_REGIONS: usize = 16;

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
    assert!(DP_ARENA_END - DP_ARENA_BASE == DP_ARENA_SIZE);
    assert!(DP_ARENA_END <= regs::OP_SLOT_BASE);
    assert!((DP_ARENA_BASE & (DP_ARENA_ALIGN - 1)) == 0);
    assert!((DP_ARENA_END & (DP_ARENA_ALIGN - 1)) == 0);
};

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
    /// Returns `0` if the region is inactive or out of `DP_Arena` bounds.
    #[inline]
    pub const fn uncached_alias(&self) -> u32 {
        match self.try_uncached_alias() {
            Some(a) => a,
            None => 0,
        }
    }

    /// Checked conversion from physical `DP_Arena` address to NPU uncached DRAM alias.
    #[inline]
    pub const fn try_uncached_alias(&self) -> Option<u32> {
        if !self.active
            || self.size == 0
            || (self.phys_addr & (DP_ARENA_ALIGN - 1)) != 0
            || self.phys_addr < DP_ARENA_BASE
            || self.phys_addr >= DP_ARENA_END
        {
            return None;
        }
        match self.phys_addr.checked_add(self.size) {
            Some(end) if end <= DP_ARENA_END => self.phys_addr.checked_sub(regs::NPU_ADDR_MASK),
            _ => None,
        }
    }
}

/// Fixed-capacity bump-and-track reservation manager for `DP_Arena`.
pub struct DpArena {
    pub v2_enabled: bool,
    /// Explicit wiring guard: `false` in firmware until a real datapath consumer calls `reserve()`.
    /// When `false`, `poll_mib30()` still parses `MIB30_FLAG_Q8_COALESCE_EN` while keeping
    /// `v2_enabled == false` (fail-closed) so firmware never advertises an unwired `DP_Arena`.
    pub consumer_wired: bool,
    pub q8_coalesce_negotiated: bool,
    pub mib30_rejects: u32,
    cursor: u32,
    regions: [DpArenaRegion; DP_ARENA_MAX_REGIONS],
    active_count: usize,
}

impl DpArena {
    pub const fn new(v2_enabled: bool) -> Self {
        Self {
            v2_enabled,
            consumer_wired: true,
            q8_coalesce_negotiated: false,
            mib30_rejects: 0,
            cursor: DP_ARENA_BASE,
            regions: [DpArenaRegion::EMPTY; DP_ARENA_MAX_REGIONS],
            active_count: 0,
        }
    }

    /// Construct a fail-closed `DpArena` for firmware builds that have no production `reserve()`
    /// consumer yet: `v2_enabled` remains `false` even if host sets `MIB30_FLAG_DP_ARENA_EN`.
    pub const fn new_fail_closed() -> Self {
        Self {
            v2_enabled: false,
            consumer_wired: false,
            q8_coalesce_negotiated: false,
            mib30_rejects: 0,
            cursor: DP_ARENA_BASE,
            regions: [DpArenaRegion::EMPTY; DP_ARENA_MAX_REGIONS],
            active_count: 0,
        }
    }

    /// Revoke ABI v2 state: disable v2 flags, clear all active regions, and reset cursor to base.
    fn revoke_v2(&mut self) {
        self.v2_enabled = false;
        self.q8_coalesce_negotiated = false;
        self.regions = [DpArenaRegion::EMPTY; DP_ARENA_MAX_REGIONS];
        self.active_count = 0;
        self.cursor = DP_ARENA_BASE;
    }

    /// Check `MIB30` for ABI v2 negotiation (`DP_Arena` + `Q8_COALESCE`).
    /// `MIB30` is the sole runtime authority once polled:
    /// - Valid `MIB30` (`0x5632` magic, zero reserved bits): updates `v2_enabled` and `q8_coalesce_negotiated`.
    /// - `val == 0` (unnegotiated or host-cleared): unconditionally revokes ABI v2 back to ABI v1 and clears reservations.
    /// - Non-zero malformed `MIB30` (bad magic or reserved bits): increments `mib30_rejects` and fails closed to ABI v1.
    pub fn poll_mib30<H: MmioOps + CacheOps>(&mut self, hal: &H) -> bool {
        let val = hal.read32(regs::NPU_MIB_V2_EXT);
        if val == 0 {
            if self.v2_enabled || self.q8_coalesce_negotiated || self.active_count > 0 {
                self.revoke_v2();
                hal.fence_rw();
            }
            return false;
        }
        match mib30_parse_flags(val) {
            Some(flags) => {
                let en = self.consumer_wired && (flags & MIB30_FLAG_DP_ARENA_EN) != 0;
                if !en && (self.v2_enabled || self.active_count > 0) {
                    self.revoke_v2();
                } else {
                    self.v2_enabled = en;
                }
                self.q8_coalesce_negotiated = (flags & MIB30_FLAG_Q8_COALESCE_EN) != 0;
                hal.fence_rw();
            }
            None => {
                self.mib30_rejects = self.mib30_rejects.wrapping_add(1);
                if self.v2_enabled || self.q8_coalesce_negotiated || self.active_count > 0 {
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
        DP_ARENA_END - self.cursor
    }

    #[inline]
    pub const fn active_regions(&self) -> usize {
        self.active_count
    }

    /// Reserve a 64-byte-aligned region strictly within `0x8404_0000..0x8414_0000`.
    pub fn reserve(
        &mut self,
        tag: u16,
        owner_hart: u8,
        size: u32,
    ) -> Result<DpArenaRegion, DpArenaErr> {
        if !self.v2_enabled {
            return Err(DpArenaErr::AbiV2Disabled);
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
        if aligned_base < DP_ARENA_BASE || end > DP_ARENA_END {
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

    /// Verify a non-empty physical address range lies strictly inside an active ABI v2 reservation.
    pub fn contains(&self, phys_addr: u32, len: u32) -> bool {
        if !self.v2_enabled || len == 0 || phys_addr < DP_ARENA_BASE {
            return false;
        }
        let Some(end) = phys_addr.checked_add(len) else {
            return false;
        };
        if end > DP_ARENA_END {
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
