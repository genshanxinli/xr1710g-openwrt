//! `DP_Arena` (`0x84040000..0x84140000`, 1 MiB) Controlled Reservation Interface.
//!
//! Reference: Master blueprint §3.4 (ABI v2 target).
//! Strictly bounded to `[0x8404_0000, 0x8414_0000)` with 64-byte alignment,
//! ABI v2 (`MIB30`) negotiation gate, and zero overlap with firmware/AOT/TLM/TR-471.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const DP_ARENA_BASE: u32 = regs::DP_ARENA_BASE; // 0x8404_0000
pub const DP_ARENA_END: u32 = regs::DP_ARENA_END; // 0x8414_0000
pub const DP_ARENA_SIZE: u32 = regs::DP_ARENA_SIZE; // 0x10_0000 (1 MiB)
pub const DP_ARENA_ALIGN: u32 = 64;
pub const DP_ARENA_MAX_REGIONS: usize = 16;

pub const MIB30_V2_MAGIC: u32 = 0x5632; // "V2"
pub const MIB30_FLAG_DP_ARENA_EN: u32 = 1 << 0;

const _: () = {
    assert!(DP_ARENA_BASE == 0x8404_0000);
    assert!(DP_ARENA_END == 0x8414_0000);
    assert!(DP_ARENA_END <= regs::OP_SLOT_BASE);
};

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum DpArenaErr {
    AbiV2Disabled,
    ZeroSize,
    OutOfMemory,
    SlotsFull,
    NotFound,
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
    #[inline]
    pub const fn uncached_alias(&self) -> u32 {
        self.phys_addr.wrapping_sub(regs::NPU_ADDR_MASK)
    }
}

/// Fixed-capacity bump-and-track reservation manager for `DP_Arena`.
pub struct DpArena {
    pub v2_enabled: bool,
    cursor: u32,
    regions: [DpArenaRegion; DP_ARENA_MAX_REGIONS],
    active_count: usize,
}

impl DpArena {
    pub const fn new(v2_enabled: bool) -> Self {
        Self {
            v2_enabled,
            cursor: DP_ARENA_BASE,
            regions: [DpArenaRegion::EMPTY; DP_ARENA_MAX_REGIONS],
            active_count: 0,
        }
    }

    /// Check `MIB30` for ABI v2 `DP_Arena` negotiation bit.
    pub fn poll_mib30<H: MmioOps + CacheOps>(&mut self, hal: &H) -> bool {
        let val = hal.read32(regs::NPU_MIB_V2_EXT);
        if (val >> 16) == MIB30_V2_MAGIC && (val & MIB30_FLAG_DP_ARENA_EN) != 0 {
            self.v2_enabled = true;
            hal.fence_rw();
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
        if size == 0 {
            return Err(DpArenaErr::ZeroSize);
        }
        let aligned_size = align_up(size, DP_ARENA_ALIGN).ok_or(DpArenaErr::OutOfMemory)?;
        let aligned_base = align_up(self.cursor, DP_ARENA_ALIGN).ok_or(DpArenaErr::OutOfMemory)?;
        let end = aligned_base
            .checked_add(aligned_size)
            .ok_or(DpArenaErr::OutOfMemory)?;
        if end > DP_ARENA_END {
            return Err(DpArenaErr::OutOfMemory);
        }

        let mut free_slot: Option<usize> = None;
        let mut i = 0usize;
        while i < DP_ARENA_MAX_REGIONS {
            if !self.regions[i].active {
                free_slot = Some(i);
                break;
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

    /// Verify a physical address range lies strictly inside an active reservation.
    pub fn contains(&self, phys_addr: u32, len: u32) -> bool {
        let Some(end) = phys_addr.checked_add(len) else {
            return false;
        };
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
