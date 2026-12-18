//! Deterministic, zero-fragmentation Buffer SRAM block allocator for AN7581.
//!
//! Grounded on `npu-sram`'s compile-time-verified 24-block / 5-region table
//! (`473,184 B` used out of `491,520 B` total, with a strict 4 KiB top guard
//! window `0x3E87_7000..0x3E87_8000` and `14,240 B` slack below the guard).

use npu_hal_iface::{CacheOps, HwMutexOps, MmioOps};
use npu_sram::{
    align_up_32, BufferSramRegion, SramBlockSpec, BUFFER_SRAM_ALIGN, BUFFER_SRAM_BASE,
    BUFFER_SRAM_EXPECTED_FREE_AFTER_GUARD, BUFFER_SRAM_EXPECTED_FREE_BEFORE_GUARD,
    BUFFER_SRAM_EXPECTED_USED, BUFFER_SRAM_GUARD, BUFFER_SRAM_SIZE, BUFFER_SRAM_TAIL_140_OFF,
    BUFFER_SRAM_TAIL_41_OFF, BUFFER_SRAM_TAIL_BASE_OFF, EAGLE_BUFFER_SRAM_BLOCKS,
};

use crate::ndbg::{NdbgCounter, NdbgWindow};

pub const SRAM_BLOCK_COUNT: usize = EAGLE_BUFFER_SRAM_BLOCKS.len();
pub const BUFFER_SRAM_END: u32 = BUFFER_SRAM_BASE + BUFFER_SRAM_SIZE;
pub const BUFFER_SRAM_GUARD_BASE: u32 = BUFFER_SRAM_END - BUFFER_SRAM_GUARD;
pub const SRAM_BUF_MUTEX_ID: u8 = 18;
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SramBlockLayout {
    pub slot_idx: u8,
    pub addr_type: u16,
    pub offset: u32,
    pub base_addr: u32,
    pub raw_size: u32,
    pub aligned_size: u32,
    pub region: BufferSramRegion,
}

impl SramBlockLayout {
    #[inline(always)]
    pub const fn end_addr(self) -> u32 {
        self.base_addr + self.aligned_size
    }
}

pub const fn build_static_layout() -> [SramBlockLayout; SRAM_BLOCK_COUNT] {
    let mut out = [SramBlockLayout {
        slot_idx: 0,
        addr_type: 0,
        offset: 0,
        base_addr: BUFFER_SRAM_BASE,
        raw_size: 0,
        aligned_size: 0,
        region: BufferSramRegion::WifiRroMeta,
    }; SRAM_BLOCK_COUNT];
    let mut cursor = 0u32;
    let mut i = 0usize;
    while i < SRAM_BLOCK_COUNT {
        let spec: SramBlockSpec = EAGLE_BUFFER_SRAM_BLOCKS[i];
        let aligned = align_up_32(spec.raw_size);
        let offset = match spec.region {
            BufferSramRegion::FixedTailAqmType41 => BUFFER_SRAM_TAIL_41_OFF,
            BufferSramRegion::FixedTailTunnelExtType140 => BUFFER_SRAM_TAIL_140_OFF,
            _ => {
                let off = cursor;
                cursor += aligned;
                off
            }
        };
        out[i] = SramBlockLayout {
            slot_idx: i as u8,
            addr_type: spec.addr_type,
            offset,
            base_addr: BUFFER_SRAM_BASE + offset,
            raw_size: spec.raw_size,
            aligned_size: aligned,
            region: spec.region,
        };
        i += 1;
    }
    out
}
pub const SRAM_STATIC_LAYOUT: [SramBlockLayout; SRAM_BLOCK_COUNT] = build_static_layout();

pub const fn verify_sram_layout(layout: &[SramBlockLayout]) -> bool {
    let mut total_aligned = 0u32;
    let mut i = 0usize;
    while i < layout.len() {
        let a = layout[i];
        if a.addr_type == 0 || a.addr_type > 255 {
            return false;
        }
        if a.raw_size == 0 || a.aligned_size == 0 || a.aligned_size < a.raw_size {
            return false;
        }
        if (a.offset & (BUFFER_SRAM_ALIGN - 1)) != 0
            || (a.aligned_size & (BUFFER_SRAM_ALIGN - 1)) != 0
        {
            return false;
        }
        if a.base_addr < BUFFER_SRAM_BASE {
            return false;
        }
        let Some(a_end) = a.base_addr.checked_add(a.aligned_size) else {
            return false;
        };
        if a_end > BUFFER_SRAM_GUARD_BASE || a_end > BUFFER_SRAM_END {
            return false;
        }
        let mut j = i + 1;
        while j < layout.len() {
            let b = layout[j];
            if a.addr_type == b.addr_type {
                return false;
            }
            let b_end = b.base_addr + b.aligned_size;
            if a.base_addr < b_end && b.base_addr < a_end {
                return false;
            }
            j += 1;
        }
        total_aligned += a.aligned_size;
        i += 1;
    }
    total_aligned == BUFFER_SRAM_EXPECTED_USED
}
const _: () = {
    assert!(SRAM_BLOCK_COUNT == 24);
    assert!(SRAM_BLOCK_COUNT <= 32);
    assert!(BUFFER_SRAM_SIZE == 491_520);
    assert!(BUFFER_SRAM_GUARD == 4_096);
    assert!(BUFFER_SRAM_GUARD_BASE == 0x3E87_7000);
    assert!(verify_sram_layout(&SRAM_STATIC_LAYOUT));
    assert!(SRAM_STATIC_LAYOUT[22].addr_type == 41);
    assert!(SRAM_STATIC_LAYOUT[22].offset == BUFFER_SRAM_TAIL_41_OFF);
    assert!(SRAM_STATIC_LAYOUT[22].offset == BUFFER_SRAM_TAIL_BASE_OFF);
    assert!(SRAM_STATIC_LAYOUT[23].addr_type == 140);
    assert!(SRAM_STATIC_LAYOUT[23].offset == BUFFER_SRAM_TAIL_140_OFF);

    let last_end = SRAM_STATIC_LAYOUT[23].offset + SRAM_STATIC_LAYOUT[23].aligned_size;
    assert!(last_end == BUFFER_SRAM_EXPECTED_USED);
    assert!(BUFFER_SRAM_SIZE - last_end == BUFFER_SRAM_EXPECTED_FREE_BEFORE_GUARD);
    assert!(
        BUFFER_SRAM_SIZE - last_end - BUFFER_SRAM_GUARD == BUFFER_SRAM_EXPECTED_FREE_AFTER_GUARD
    );
    assert!(BUFFER_SRAM_BASE + last_end <= BUFFER_SRAM_GUARD_BASE);
};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SramAllocError {
    InvalidAddrType(u16),
    UnknownAddrType(u16),
    AlreadyAllocated(u16),
    NotAllocated(u16),
    OutOfBounds,
    GuardViolation,
    MutexBusy,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SramAllocation {
    pub slot_idx: u8,
    pub addr_type: u16,
    pub base_addr: u32,
    pub raw_size: u32,
    pub aligned_size: u32,
    pub region: BufferSramRegion,
}

impl From<SramBlockLayout> for SramAllocation {
    #[inline(always)]
    fn from(b: SramBlockLayout) -> Self {
        Self {
            slot_idx: b.slot_idx,
            addr_type: b.addr_type,
            base_addr: b.base_addr,
            raw_size: b.raw_size,
            aligned_size: b.aligned_size,
            region: b.region,
        }
    }
}
pub const fn find_static_block(addr_type: u16) -> Option<SramBlockLayout> {
    let mut i = 0usize;
    while i < SRAM_BLOCK_COUNT {
        if SRAM_STATIC_LAYOUT[i].addr_type == addr_type {
            return Some(SRAM_STATIC_LAYOUT[i]);
        }
        i += 1;
    }
    None
}

pub const fn validate_sram_range(addr: u32, len: u32) -> Result<(), SramAllocError> {
    if len == 0 || addr < BUFFER_SRAM_BASE {
        return Err(SramAllocError::OutOfBounds);
    }
    let Some(end) = addr.checked_add(len) else {
        return Err(SramAllocError::OutOfBounds);
    };
    if end > BUFFER_SRAM_END {
        return Err(SramAllocError::OutOfBounds);
    }
    if end > BUFFER_SRAM_GUARD_BASE {
        return Err(SramAllocError::GuardViolation);
    }
    Ok(())
}

#[derive(Copy, Clone, Debug)]
pub struct BufferSramAllocator {
    allocated_mask: u32,
    allocated_bytes: u32,
    alloc_ops: u32,
    free_ops: u32,
}

impl Default for BufferSramAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl BufferSramAllocator {
    pub const fn new() -> Self {
        Self {
            allocated_mask: 0,
            allocated_bytes: 0,
            alloc_ops: 0,
            free_ops: 0,
        }
    }

    pub fn reset(&mut self) {
        self.allocated_mask = 0;
        self.allocated_bytes = 0;
        self.alloc_ops = 0;
        self.free_ops = 0;
    }

    #[inline(always)]
    pub const fn allocated_count(&self) -> u32 {
        self.allocated_mask.count_ones()
    }

    #[inline(always)]
    pub const fn allocated_bytes(&self) -> u32 {
        self.allocated_bytes
    }

    #[inline(always)]
    pub const fn free_bytes_before_guard(&self) -> u32 {
        BUFFER_SRAM_SIZE.saturating_sub(self.allocated_bytes)
    }

    #[inline(always)]
    pub const fn free_bytes_after_guard(&self) -> u32 {
        (BUFFER_SRAM_SIZE - BUFFER_SRAM_GUARD).saturating_sub(self.allocated_bytes)
    }

    #[inline(always)]
    pub const fn alloc_ops(&self) -> u32 {
        self.alloc_ops
    }

    #[inline(always)]
    pub const fn free_ops(&self) -> u32 {
        self.free_ops
    }

    #[inline(always)]
    pub const fn guard_range() -> (u32, u32) {
        (BUFFER_SRAM_GUARD_BASE, BUFFER_SRAM_END)
    }
    fn resolve_block(addr_type: u16) -> Result<SramBlockLayout, SramAllocError> {
        if addr_type == 0 || addr_type > 255 {
            return Err(SramAllocError::InvalidAddrType(addr_type));
        }
        find_static_block(addr_type).ok_or(SramAllocError::UnknownAddrType(addr_type))
    }

    pub fn alloc(&mut self, addr_type: u16) -> Result<SramAllocation, SramAllocError> {
        let block = Self::resolve_block(addr_type)?;
        let bit = 1u32 << block.slot_idx;
        if (self.allocated_mask & bit) != 0 {
            return Err(SramAllocError::AlreadyAllocated(addr_type));
        }
        self.allocated_mask |= bit;
        self.allocated_bytes = self.allocated_bytes.saturating_add(block.aligned_size);
        self.alloc_ops = self.alloc_ops.wrapping_add(1);
        Ok(SramAllocation::from(block))
    }

    pub fn alloc_or_lookup(&mut self, addr_type: u16) -> Result<SramAllocation, SramAllocError> {
        match self.alloc(addr_type) {
            Ok(a) => Ok(a),
            Err(SramAllocError::AlreadyAllocated(_)) => {
                let block = Self::resolve_block(addr_type)?;
                Ok(SramAllocation::from(block))
            }
            Err(e) => Err(e),
        }
    }

    pub fn free(&mut self, addr_type: u16) -> Result<SramAllocation, SramAllocError> {
        let block = Self::resolve_block(addr_type)?;
        let bit = 1u32 << block.slot_idx;
        if (self.allocated_mask & bit) == 0 {
            return Err(SramAllocError::NotAllocated(addr_type));
        }
        self.allocated_mask &= !bit;
        self.allocated_bytes = self.allocated_bytes.saturating_sub(block.aligned_size);
        self.free_ops = self.free_ops.wrapping_add(1);
        Ok(SramAllocation::from(block))
    }

    pub fn lookup(&self, addr_type: u16) -> Option<SramAllocation> {
        let block = Self::resolve_block(addr_type).ok()?;
        let bit = 1u32 << block.slot_idx;
        if (self.allocated_mask & bit) != 0 {
            Some(SramAllocation::from(block))
        } else {
            None
        }
    }

    pub fn alloc_all(&mut self) -> Result<usize, SramAllocError> {
        let mut i = 0usize;
        while i < SRAM_BLOCK_COUNT {
            if let Some(block) = SRAM_STATIC_LAYOUT.get(i) {
                self.alloc_or_lookup(block.addr_type)?;
            }
            i += 1;
        }
        Ok(SRAM_BLOCK_COUNT)
    }
    pub fn validate_block_access(
        &self,
        addr_type: u16,
        offset: u32,
        len: u32,
    ) -> Result<u32, SramAllocError> {
        let alloc = self
            .lookup(addr_type)
            .ok_or(SramAllocError::NotAllocated(addr_type))?;
        if len == 0 {
            return Err(SramAllocError::OutOfBounds);
        }
        let end_off = offset.checked_add(len).ok_or(SramAllocError::OutOfBounds)?;
        if end_off > alloc.raw_size {
            return Err(SramAllocError::OutOfBounds);
        }
        let phys = alloc
            .base_addr
            .checked_add(offset)
            .ok_or(SramAllocError::OutOfBounds)?;
        validate_sram_range(phys, len)?;
        Ok(phys)
    }
    pub fn alloc_locked<H: HwMutexOps + MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        ndbg: Option<&NdbgWindow>,
        addr_type: u16,
    ) -> Result<SramAllocation, SramAllocError> {
        let _guard = hal
            .try_lock(SRAM_BUF_MUTEX_ID)
            .ok_or(SramAllocError::MutexBusy)?;
        let res = self.alloc_or_lookup(addr_type);
        match res {
            Ok(a) => {
                if let Some(dbg) = ndbg {
                    dbg.set_counter(hal, NdbgCounter::SramAllocs, self.alloc_ops());
                    dbg.set_counter(hal, NdbgCounter::SramUsed, self.allocated_bytes());
                }
                hal.fence_rw();
                Ok(a)
            }
            Err(e) => {
                if let Some(dbg) = ndbg {
                    dbg.inc_counter(hal, NdbgCounter::SramErrs);
                }
                Err(e)
            }
        }
    }

    pub fn free_locked<H: HwMutexOps + MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        ndbg: Option<&NdbgWindow>,
        addr_type: u16,
    ) -> Result<SramAllocation, SramAllocError> {
        let _guard = hal
            .try_lock(SRAM_BUF_MUTEX_ID)
            .ok_or(SramAllocError::MutexBusy)?;
        let res = self.free(addr_type);
        match res {
            Ok(a) => {
                if let Some(dbg) = ndbg {
                    dbg.set_counter(hal, NdbgCounter::SramAllocs, self.alloc_ops());
                    dbg.set_counter(hal, NdbgCounter::SramUsed, self.allocated_bytes());
                }
                hal.fence_rw();
                Ok(a)
            }
            Err(e) => {
                if let Some(dbg) = ndbg {
                    dbg.inc_counter(hal, NdbgCounter::SramErrs);
                }
                Err(e)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_25_block_allocation_and_exact_accounting() {
        let mut alloc = BufferSramAllocator::new();
        assert_eq!(alloc.allocated_count(), 0);
        assert_eq!(alloc.allocated_bytes(), 0);

        for block in SRAM_STATIC_LAYOUT.iter() {
            let a = alloc.alloc(block.addr_type).unwrap();
            assert_eq!(a.base_addr, block.base_addr);
            assert_eq!(a.aligned_size, block.aligned_size);
            assert_eq!(a.base_addr & 31, 0);
            assert!(a.base_addr + a.aligned_size <= BUFFER_SRAM_GUARD_BASE);
            assert_eq!(
                alloc.alloc(block.addr_type),
                Err(SramAllocError::AlreadyAllocated(block.addr_type))
            );
            assert_eq!(alloc.alloc_or_lookup(block.addr_type), Ok(a));
        }

        assert_eq!(alloc.allocated_count(), 24);
        assert_eq!(alloc.allocated_bytes(), 473_184);
        assert_eq!(alloc.free_bytes_before_guard(), 18_336);
        assert_eq!(alloc.free_bytes_after_guard(), 14_240);
        assert_eq!(alloc.lookup(41).unwrap().base_addr, BUFFER_SRAM_BASE + 0x6BA60);
        assert_eq!(alloc.lookup(140).unwrap().base_addr, BUFFER_SRAM_BASE + 0x71A60);
    }
    #[test]
    fn zero_fragmentation_free_and_realloc_cycle() {
        let mut alloc = BufferSramAllocator::new();
        assert_eq!(alloc.alloc_all(), Ok(24));

        let cycle = [1u16, 18, 129, 41, 140];
        let mut saved_bases = [0u32; 5];
        for (i, &t) in cycle.iter().enumerate() {
            let freed = alloc.free(t).unwrap();
            saved_bases[i] = freed.base_addr;
            assert_eq!(alloc.lookup(t), None);
            assert_eq!(alloc.free(t), Err(SramAllocError::NotAllocated(t)));
        }
        assert_eq!(alloc.allocated_count(), 19);

        for (i, &t) in cycle.iter().enumerate().rev() {
            let re = alloc.alloc(t).unwrap();
            assert_eq!(re.base_addr, saved_bases[i]);
        }
        assert_eq!(alloc.allocated_count(), 24);
        assert_eq!(alloc.allocated_bytes(), 473_184);
    }
    #[test]
    fn reject_invalid_unknown_oob_and_guard_violations() {
        let mut alloc = BufferSramAllocator::new();
        assert_eq!(alloc.alloc(0), Err(SramAllocError::InvalidAddrType(0)));
        assert_eq!(alloc.alloc(256), Err(SramAllocError::InvalidAddrType(256)));
        assert_eq!(alloc.alloc(99), Err(SramAllocError::UnknownAddrType(99)));
        assert_eq!(alloc.free(99), Err(SramAllocError::UnknownAddrType(99)));

        assert_eq!(validate_sram_range(BUFFER_SRAM_BASE - 4, 4), Err(SramAllocError::OutOfBounds));
        assert_eq!(validate_sram_range(BUFFER_SRAM_BASE, 0), Err(SramAllocError::OutOfBounds));
        assert_eq!(validate_sram_range(u32::MAX, 4), Err(SramAllocError::OutOfBounds));
        assert_eq!(
            validate_sram_range(BUFFER_SRAM_GUARD_BASE, 4),
            Err(SramAllocError::GuardViolation)
        );
        assert_eq!(
            validate_sram_range(BUFFER_SRAM_GUARD_BASE - 4, 8),
            Err(SramAllocError::GuardViolation)
        );
        assert_eq!(
            validate_sram_range(BUFFER_SRAM_END - 4, 8),
            Err(SramAllocError::OutOfBounds)
        );
        assert_eq!(validate_sram_range(BUFFER_SRAM_GUARD_BASE - 4, 4), Ok(()));

        let a = alloc.alloc(26).unwrap();
        assert_eq!(alloc.validate_block_access(26, 0, 0x10), Ok(a.base_addr));
        assert_eq!(alloc.validate_block_access(26, 4, 0x0C), Ok(a.base_addr + 4));
        assert_eq!(alloc.validate_block_access(26, 0, 0x11), Err(SramAllocError::OutOfBounds));
        assert_eq!(alloc.validate_block_access(26, 0x10, 1), Err(SramAllocError::OutOfBounds));
        assert_eq!(alloc.validate_block_access(25, 0, 4), Err(SramAllocError::NotAllocated(25)));
    }
}
