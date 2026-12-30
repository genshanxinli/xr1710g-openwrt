//! BufID, TX Token, and MSDU PG page pool management (`npu_wifi_bufid.c`).
//!
//! Mirrors `ClankerNPU` exact pool capacities and hardware mutex IDs:
//! - RX BufID pool: `12,288` entries (type 138), mutexes `12` (alloc) / `13` (free)
//! - TX Token pool: `8,192` hardware tokens (`0..8,191`, MT7996_HW_TOKEN_SIZE) for
//!   the NPU Buffer SRAM-backed ring; jumbo tokens (`13,056..13,311`) belong to the
//!   Host SW token space (`>= 8,192`) and are not NPU-owned. Mutexes `3` (alloc) / `4` (free).
//! - MSDU PG pool: `8,192` × `128 B` pages (`256 × u32` bitmap), mutex `19`

use npu_hal_iface::{hw_mutex_id, CacheOps, HwMutexGuard, HwMutexOps, MmioOps};

pub const RX_BUFID_COUNT: u32 = 12_288;
pub const TX_TOKEN_COUNT: u32 = 8_192;
/// Retired: type-31 jumbo SRAM block is removed and NPU Buffer SRAM only backs
/// 8,192 hardware tokens (`TX_TOKEN_COUNT`). Jumbo ids (13,056..13,311) are
/// Host SW tokens and are forwarded to the host by Hart 3.
pub const TX_JUMBO_PAIRS: u32 = 0;
pub const TX_JUMBO_COUNT: u32 = TX_JUMBO_PAIRS * 2; // 0
pub const TX_JUMBO_FIRST: u16 = 8_192;
pub const TX_TOKEN_HOST_SW: u16 = 0x7FFE;
pub const TX_TOKEN_TERM: u16 = 0x7FFF;

pub const MSDU_PG_COUNT: u32 = 8_192;
pub const MSDU_PG_SIZE: u32 = 128;
pub const MSDU_PG_BITMAP_WORDS: u32 = MSDU_PG_COUNT / 32; // 256 words

const _: () = {
    assert!(TX_JUMBO_PAIRS == 0);
    assert!(TX_JUMBO_PAIRS % 32 == 0);
    assert!(TX_JUMBO_FIRST as u32 + TX_JUMBO_COUNT == TX_TOKEN_COUNT);
    assert!(MSDU_PG_BITMAP_WORDS == 256);
    assert!(
        TxTokenPool::JUMBO_BITMAP_OFF + (TxTokenPool::JUMBO_BITMAP_WORDS << 2)
            == TxTokenPool::JUMBO_REGION_BYTES
    );
};

/// Ring-backed RX BufID pool (`12,288` entries in DRAM, `u16` per slot).
///
/// Layout in DRAM at `ring_base`:
/// - `ring_base + 0x00`: `head` (`u32`, consumer / alloc index in `0..capacity`)
/// - `ring_base + 0x04`: `tail` (`u32`, producer / free index in `0..capacity`)
/// - `ring_base + 0x08`: `count` (`u32`, current available entries in `0..=capacity`)
/// - `ring_base + 0x0C`: `entries[capacity]` (`u16` each)
#[derive(Copy, Clone, Debug)]
pub struct RxBufIdPool {
    pub ring_base: u32,
    pub capacity: u32,
}

impl RxBufIdPool {
    pub const HEAD_OFF: u32 = 0x00;
    pub const TAIL_OFF: u32 = 0x04;
    pub const COUNT_OFF: u32 = 0x08;
    pub const ENTRIES_OFF: u32 = 0x0C;

    #[inline(always)]
    pub const fn new(ring_base: u32, capacity: u32) -> Self {
        Self {
            ring_base,
            capacity,
        }
    }

    /// Populate pool with sequential BufIDs `0..n` (`n = min(count, capacity - 1)`).
    /// Uses lock-free `head`/`tail` pointers (`empty: head == tail`, `full: inc_wrap(tail) == head`)
    /// so `alloc_batch` (mutex 12) and `free_batch` (mutex 13) never race on `COUNT_OFF`.
    pub fn init<H: MmioOps>(&self, hal: &H, count: u32) {
        if self.capacity <= 1 {
            return;
        }
        let max_usable = self.capacity - 1;
        let n = if count > max_usable { max_usable } else { count };
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), 0);
        hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), n);
        hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), n);
        let mut i = 0u32;
        while i < n {
            hal.write16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(i << 1),
                i as u16,
            );
            i += 1;
        }
    }

    /// Populate normal ring with sequential TX tokens `0..n` strictly below `TX_JUMBO_FIRST`,
    /// skipping any token whose bit is set in `excluded` (used on L1 SER to preserve tokens
    /// currently parked in TDMA RX descriptors, mirroring `ClankerNPU/npu_wifi_bufid.c:459`).
    pub fn init_excluding_bitset<H: MmioOps>(&self, hal: &H, count: u32, excluded: &[u32]) -> u32 {
        if self.capacity <= 1 {
            return 0;
        }
        let max_usable = self.capacity - 1;
        let max_normal = if max_usable > TX_JUMBO_FIRST as u32 {
            TX_JUMBO_FIRST as u32
        } else {
            max_usable
        };
        let n = if count > max_normal { max_normal } else { count };
        let mut written = 0u32;
        let mut id = 0u32;
        while id < n {
            let word = (id >> 5) as usize;
            let bit = 1u32 << (id & 31);
            let is_excluded = match excluded.get(word) {
                Some(&w) => (w & bit) != 0,
                None => false,
            };
            if !is_excluded {
                hal.write16(
                    self.ring_base
                        .wrapping_add(Self::ENTRIES_OFF)
                        .wrapping_add(written << 1),
                    id as u16,
                );
                written += 1;
            }
            id += 1;
        }
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), 0);
        hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), written);
        hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), written);
        written
    }

    /// Current available BufID count derived from `head` and `tail` (zero shared counter RMW).
    #[inline(always)]
    pub fn available<H: MmioOps>(&self, hal: &H) -> u32 {
        if self.capacity <= 1 {
            return 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        if tail >= head {
            tail - head
        } else {
            self.capacity - head + tail
        }
    }

    /// Wrap `idx` within `0..self.capacity` using a single conditional subtract (zero divide!).
    #[inline(always)]
    const fn inc_wrap(&self, idx: u32) -> u32 {
        let next = idx.wrapping_add(1);
        if next >= self.capacity {
            0
        } else {
            next
        }
    }

    /// Batch-allocate up to `out.len()` RX BufIDs under HW mutex 12 with explicit
    /// acquire/release fences between `TAIL_OFF`, ring slots, and `HEAD_OFF`.
    pub fn alloc_batch_fenced<H: MmioOps + CacheOps + HwMutexOps>(
        &self,
        hal: &H,
        out: &mut [u16],
    ) -> usize {
        if self.capacity <= 1 || out.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::RX_BUFID_ALLOC);
        if !guard.is_locked() {
            return 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        // Acquire: order producer's TAIL_OFF observation before reading ring entries.
        hal.rmb();
        let mut got = 0usize;
        for dst in out.iter_mut() {
            if head == tail {
                break;
            }
            *dst = hal.read16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(head << 1),
            );
            head = self.inc_wrap(head);
            got += 1;
        }
        if got > 0 {
            // Order all entry reads before advancing HEAD_OFF (releasing slots to producer).
            hal.fence_rw();
            hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), head);
        }
        got
    }

    /// Batch-allocate up to `out.len()` RX BufIDs under HW mutex 12.
    /// Only updates `HEAD_OFF` (never mutates `TAIL_OFF` or `COUNT_OFF`).
    pub fn alloc_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, out: &mut [u16]) -> usize {
        if self.capacity <= 1 || out.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::RX_BUFID_ALLOC);
        if !guard.is_locked() {
            return 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        let mut got = 0usize;
        for dst in out.iter_mut() {
            if head == tail {
                break;
            }
            *dst = hal.read16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(head << 1),
            );
            head = self.inc_wrap(head);
            got += 1;
        }
        if got > 0 {
            hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), head);
        }
        got
    }

    /// Single-threaded unlocked allocation of one RX BufID (used by Hart 0 ring init).
    #[inline]
    pub fn alloc_one_unlocked<H: MmioOps>(&self, hal: &H) -> Option<u16> {
        if self.capacity <= 1 {
            return None;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        if head == tail {
            return None;
        }
        let id = hal.read16(
            self.ring_base
                .wrapping_add(Self::ENTRIES_OFF)
                .wrapping_add(head << 1),
        );
        let next_head = self.inc_wrap(head);
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), next_head);
        Some(id)
    }

    /// Batch-free RX BufIDs under HW mutex 13 with explicit acquire/release fences and
    /// out-of-range (`id >= self.capacity || id >= RX_BUFID_COUNT`) rejection counter.
    /// Only updates `TAIL_OFF` (never mutates `HEAD_OFF` or `COUNT_OFF`).
    #[inline(never)]
    pub fn free_batch_fenced_checked<H: MmioOps + CacheOps + HwMutexOps>(
        &self,
        hal: &H,
        ids: &[u16],
        invalid_drops: &mut u32,
    ) -> usize {
        if self.capacity <= 1 || ids.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::RX_BUFID_FREE);
        if !guard.is_locked() {
            return 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        // Acquire: order consumer's HEAD_OFF observation before overwriting ring slots.
        hal.rmb();
        let mut put = 0usize;
        for &id in ids.iter() {
            if (id as u32) >= self.capacity || (id as u32) >= RX_BUFID_COUNT {
                *invalid_drops = invalid_drops.wrapping_add(1);
                continue;
            }
            let next_tail = self.inc_wrap(tail);
            if next_tail == head {
                break;
            }
            hal.write16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(tail << 1),
                id,
            );
            tail = next_tail;
            put += 1;
        }
        if put > 0 {
            // Release: ensure all slot writes are visible before publishing new TAIL_OFF.
            hal.wmb();
            hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), tail);
        }
        put
    }

    /// Batch-free RX BufIDs under HW mutex 13 with explicit acquire/release fences.
    #[inline]
    pub fn free_batch_fenced<H: MmioOps + CacheOps + HwMutexOps>(
        &self,
        hal: &H,
        ids: &[u16],
    ) -> usize {
        let mut drops = 0u32;
        self.free_batch_fenced_checked(hal, ids, &mut drops)
    }

    /// Batch-free RX BufIDs under HW mutex 13, recording out-of-range drops in `invalid_drops`.
    /// Only updates `TAIL_OFF` (never mutates `HEAD_OFF` or `COUNT_OFF`).
    pub fn free_batch_checked<H: MmioOps + HwMutexOps>(
        &self,
        hal: &H,
        ids: &[u16],
        invalid_drops: &mut u32,
    ) -> usize {
        if self.capacity <= 1 || ids.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::RX_BUFID_FREE);
        if !guard.is_locked() {
            return 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut put = 0usize;
        for &id in ids.iter() {
            if (id as u32) >= self.capacity || (id as u32) >= RX_BUFID_COUNT {
                *invalid_drops = invalid_drops.wrapping_add(1);
                continue;
            }
            let next_tail = self.inc_wrap(tail);
            if next_tail == head {
                break;
            }
            hal.write16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(tail << 1),
                id,
            );
            tail = next_tail;
            put += 1;
        }
        if put > 0 {
            hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), tail);
        }
        put
    }

    /// Batch-free RX BufIDs under HW mutex 13.
    /// Rejects out-of-range IDs (`id >= self.capacity || id >= RX_BUFID_COUNT`).
    /// Only updates `TAIL_OFF` (never mutates `HEAD_OFF` or `COUNT_OFF`).
    pub fn free_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, ids: &[u16]) -> usize {
        let mut drops = 0u32;
        self.free_batch_checked(hal, ids, &mut drops)
    }
}

/// Ring-backed TX Token pool (`0..8,191` normal tokens) with the legacy jumbo
/// pair stack retired (type-31 SRAM block removed; `TX_JUMBO_PAIRS == 0`).
/// HW mutexes `3` (alloc) / `4` (free).
///
/// Normal ring layout at `ring_base`:
/// - `ring_base + 0x00`: `head` (`u32`)
/// - `ring_base + 0x04`: `tail` (`u32`)
/// - `ring_base + 0x08`: `count` (`u32`, `0..=capacity`)
/// - `ring_base + 0x0C`: `entries[capacity]` (`u16`)
///
/// Retired jumbo stack layout at `jumbo_stack_base` (always `0` now; kept only
/// for ABI/layout references): `top` (u32), `entries[0]`, `free_bitmap[0]`.
#[derive(Copy, Clone, Debug)]
pub struct TxTokenPool {
    pub ring_base: u32,
    pub capacity: u32,
    pub jumbo_stack_base: u32,
}

impl TxTokenPool {
    pub const HEAD_OFF: u32 = 0x00;
    pub const TAIL_OFF: u32 = 0x04;
    pub const COUNT_OFF: u32 = 0x08;
    pub const ENTRIES_OFF: u32 = 0x0C;

    pub const JUMBO_TOP_OFF: u32 = 0x00;
    pub const JUMBO_ENTRIES_OFF: u32 = 0x04;
    pub const JUMBO_BITMAP_OFF: u32 = Self::JUMBO_ENTRIES_OFF + (TX_JUMBO_PAIRS << 1); // 0x04
    pub const JUMBO_BITMAP_WORDS: u32 = TX_JUMBO_PAIRS >> 5; // 0
    pub const JUMBO_REGION_BYTES: u32 = Self::JUMBO_BITMAP_OFF + (Self::JUMBO_BITMAP_WORDS << 2); // 0x04

    #[inline(always)]
    pub const fn new(ring_base: u32, capacity: u32, jumbo_stack_base: u32) -> Self {
        Self {
            ring_base,
            capacity,
            jumbo_stack_base,
        }
    }

    /// Populate normal ring with sequential TX tokens `0..n` strictly below `TX_JUMBO_FIRST`.
    /// Uses lock-free `head`/`tail` pointers (`empty: head == tail`, `full: inc_wrap(tail) == head`).
    pub fn init<H: MmioOps>(&self, hal: &H, count: u32) {
        if self.capacity <= 1 {
            return;
        }
        let max_usable = self.capacity - 1;
        let max_normal = if max_usable > TX_JUMBO_FIRST as u32 {
            TX_JUMBO_FIRST as u32
        } else {
            max_usable
        };
        let n = if count > max_normal { max_normal } else { count };
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), 0);
        hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), n);
        hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), n);
        let mut i = 0u32;
        while i < n {
            hal.write16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(i << 1),
                i as u16,
            );
            i += 1;
        }
    }

    /// Populate normal ring with sequential TX tokens `0..n` strictly below `TX_JUMBO_FIRST`,
    /// skipping any token whose bit is set in `excluded` (used on L1 SER to preserve tokens
    /// currently parked in TDMA RX descriptors, mirroring `ClankerNPU/npu_wifi_bufid.c:459`).
    pub fn init_excluding_bitset<H: MmioOps>(&self, hal: &H, count: u32, excluded: &[u32]) -> u32 {
        if self.capacity <= 1 {
            return 0;
        }
        let max_usable = self.capacity - 1;
        let max_normal = if max_usable > TX_JUMBO_FIRST as u32 {
            TX_JUMBO_FIRST as u32
        } else {
            max_usable
        };
        let n = if count > max_normal { max_normal } else { count };
        let mut written = 0u32;
        let mut id = 0u32;
        while id < n {
            let word = (id >> 5) as usize;
            let bit = 1u32 << (id & 31);
            let is_excluded = match excluded.get(word) {
                Some(&w) => (w & bit) != 0,
                None => false,
            };
            if !is_excluded {
                hal.write16(
                    self.ring_base
                        .wrapping_add(Self::ENTRIES_OFF)
                        .wrapping_add(written << 1),
                    id as u16,
                );
                written += 1;
            }
            id += 1;
        }
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), 0);
        hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), written);
        hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), written);
        written
    }

    /// Retired jumbo initializer: `TX_JUMBO_PAIRS == 0`, so it only clears
    /// `top` when a legacy caller still passes a non-zero stack base.
    pub fn init_jumbo<H: MmioOps>(&self, hal: &H) {
        if self.jumbo_stack_base == 0 {
            return;
        }
        hal.write32(
            self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF),
            TX_JUMBO_PAIRS,
        );
        let mut i = 0u32;
        while i < TX_JUMBO_PAIRS {
            hal.write16(
                self.jumbo_stack_base
                    .wrapping_add(Self::JUMBO_ENTRIES_OFF)
                    .wrapping_add(i << 1),
                TX_JUMBO_FIRST.wrapping_add((i << 1) as u16),
            );
            i += 1;
        }
        let mut w = 0u32;
        while w < Self::JUMBO_BITMAP_WORDS {
            hal.write32(
                self.jumbo_stack_base
                    .wrapping_add(Self::JUMBO_BITMAP_OFF)
                    .wrapping_add(w << 2),
                0xFFFF_FFFF,
            );
            w += 1;
        }
    }

    /// Current available normal token count derived from `head` and `tail`.
    #[inline(always)]
    pub fn available<H: MmioOps>(&self, hal: &H) -> u32 {
        if self.capacity <= 1 {
            return 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        if tail >= head {
            tail - head
        } else {
            self.capacity - head + tail
        }
    }

    /// Current available jumbo token count.
    #[inline(always)]
    pub fn jumbo_available<H: MmioOps>(&self, hal: &H) -> u32 {
        if self.jumbo_stack_base == 0 {
            return 0;
        }
        hal.read32(self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF))
    }

    #[inline(always)]
    const fn inc_wrap(&self, idx: u32) -> u32 {
        let next = idx.wrapping_add(1);
        if next >= self.capacity {
            0
        } else {
            next
        }
    }

    /// Returns `true` if `tok` belongs to the (retired) jumbo pair range; with
    /// `TX_TOKEN_COUNT == 8,192` this is always false.
    #[inline(always)]
    pub const fn is_jumbo(tok: u16) -> bool {
        tok >= TX_JUMBO_FIRST && (tok as u32) < TX_TOKEN_COUNT
    }

    /// Returns `true` if `tok` is a valid even jumbo pair head (always false with jumbo retired).
    #[inline(always)]
    pub const fn is_jumbo_pair_head(tok: u16) -> bool {
        Self::is_jumbo(tok) && ((tok.wrapping_sub(TX_JUMBO_FIRST)) & 1) == 0
    }

    /// Allocate one even 4 KiB jumbo pair-head token from the isolated jumbo stack under HW mutex 3.
    /// Both `alloc_jumbo` and `free_jumbo` serialize on `TX_TOKEN_ALLOC` (mutex 3) so
    /// concurrent push/pop can never race on `JUMBO_TOP_OFF` or `free_bitmap`.
    /// Verifies both pair-head parity and `free_bitmap` bit=1 before issuing; skips any
    /// corrupted stack slot rather than permanently wedging the pool.
    #[inline(never)]
    pub fn alloc_jumbo<H: MmioOps + HwMutexOps>(&self, hal: &H) -> Option<u16> {
        if self.jumbo_stack_base == 0 {
            return None;
        }
        let guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
        if !guard.is_locked() {
            return None;
        }
        let mut top = hal.read32(self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF));
        if top == 0 || top > TX_JUMBO_PAIRS {
            return None;
        }
        while top > 0 {
            let new_top = top - 1;
            let tok = hal.read16(
                self.jumbo_stack_base
                    .wrapping_add(Self::JUMBO_ENTRIES_OFF)
                    .wrapping_add(new_top << 1),
            );
            top = new_top;
            if !Self::is_jumbo_pair_head(tok) {
                continue;
            }
            let pair_idx = ((tok - TX_JUMBO_FIRST) as u32) >> 1;
            let bm_addr = self
                .jumbo_stack_base
                .wrapping_add(Self::JUMBO_BITMAP_OFF)
                .wrapping_add((pair_idx >> 5) << 2);
            let mask = 1u32 << (pair_idx & 31);
            let word = hal.read32(bm_addr);
            if (word & mask) == 0 {
                continue;
            }
            hal.write32(bm_addr, word & !mask);
            hal.write32(
                self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF),
                new_top,
            );
            return Some(tok);
        }
        hal.write32(self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF), 0);
        None
    }

    /// Free one even 4 KiB jumbo pair-head token back to the isolated jumbo stack under HW mutex 3.
    /// Rejects non-jumbo tokens, odd pair-tail tokens, stack overflow, and double-frees.
    #[inline(never)]
    pub fn free_jumbo<H: MmioOps + HwMutexOps>(&self, hal: &H, tok: u16) -> bool {
        if self.jumbo_stack_base == 0 || !Self::is_jumbo_pair_head(tok) {
            return false;
        }
        let guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
        if !guard.is_locked() {
            return false;
        }
        let pair_idx = ((tok - TX_JUMBO_FIRST) as u32) >> 1;
        let bm_addr = self
            .jumbo_stack_base
            .wrapping_add(Self::JUMBO_BITMAP_OFF)
            .wrapping_add((pair_idx >> 5) << 2);
        let mask = 1u32 << (pair_idx & 31);
        let word = hal.read32(bm_addr);
        if (word & mask) != 0 {
            return false;
        }
        let top = hal.read32(self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF));
        if top >= TX_JUMBO_PAIRS {
            return false;
        }
        hal.write16(
            self.jumbo_stack_base
                .wrapping_add(Self::JUMBO_ENTRIES_OFF)
                .wrapping_add(top << 1),
            tok,
        );
        hal.write32(bm_addr, word | mask);
        hal.write32(
            self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF),
            top + 1,
        );
        true
    }

    /// Batch-allocate up to `out.len()` normal TX tokens under HW mutex 3 with explicit
    /// acquire/release fences between `TAIL_OFF`, ring slots, and `HEAD_OFF`.
    #[inline(never)]
    pub fn alloc_batch_fenced<H: MmioOps + CacheOps + HwMutexOps>(
        &self,
        hal: &H,
        out: &mut [u16],
    ) -> usize {
        if self.capacity <= 1 || out.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
        if !guard.is_locked() {
            return 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        hal.rmb();
        let mut got = 0usize;
        for dst in out.iter_mut() {
            if head == tail {
                break;
            }
            *dst = hal.read16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(head << 1),
            );
            head = self.inc_wrap(head);
            got += 1;
        }
        if got > 0 {
            hal.fence_rw();
            hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), head);
        }
        got
    }

    /// Batch-allocate up to `out.len()` normal TX tokens under HW mutex 3.
    /// Only updates `HEAD_OFF` (never mutates `TAIL_OFF` or `COUNT_OFF`).
    #[inline(never)]
    pub fn alloc_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, out: &mut [u16]) -> usize {
        if self.capacity <= 1 || out.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
        if !guard.is_locked() {
            return 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        let mut got = 0usize;
        for dst in out.iter_mut() {
            if head == tail {
                break;
            }
            *dst = hal.read16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(head << 1),
            );
            head = self.inc_wrap(head);
            got += 1;
        }
        if got > 0 {
            hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), head);
        }
        got
    }

    /// Single-threaded unlocked allocation of one TX token (used by Hart 0 ring init).
    #[inline]
    pub fn alloc_one_unlocked<H: MmioOps>(&self, hal: &H) -> Option<u16> {
        if self.capacity <= 1 {
            return None;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        if head == tail {
            return None;
        }
        let id = hal.read16(
            self.ring_base
                .wrapping_add(Self::ENTRIES_OFF)
                .wrapping_add(head << 1),
        );
        let next_head = self.inc_wrap(head);
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), next_head);
        Some(id)
    }

    /// Batch-free up to `ids.len()` normal TX tokens WITHOUT acquiring a HW mutex.
    ///
    /// # Safety / Concurrency Contract
    /// Caller MUST either hold `hw_mutex_id::TX_TOKEN_FREE` (as `free_batch_fenced` does)
    /// or be executing on Hart 0 while worker harts 1..=5 are quiesced (preventing Hart 0
    /// from ever touching HW_MUTEX Port 0 shared with Hart 4).
    #[inline(always)]
    pub fn free_batch_quiesced<H: MmioOps + CacheOps>(&self, hal: &H, ids: &[u16]) -> usize {
        if self.capacity <= 1 || ids.is_empty() {
            return 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        hal.rmb();
        let mut put = 0usize;
        for &tok in ids.iter() {
            let tok_u32 = tok as u32;
            if tok >= TX_JUMBO_FIRST || tok_u32 >= self.capacity || tok_u32 >= TX_TOKEN_COUNT {
                continue;
            }
            let next_tail = self.inc_wrap(tail);
            if next_tail == head {
                break;
            }
            hal.write16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(tail << 1),
                tok,
            );
            tail = next_tail;
            put += 1;
        }
        if put > 0 {
            hal.wmb();
            hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), tail);
        }
        put
    }

    /// Batch-free up to `ids.len()` normal TX tokens under HW mutex 4 with explicit
    /// acquire/release fences between `HEAD_OFF`, ring slots, and `TAIL_OFF`.
    /// Strictly rejects jumbo tokens (`>= TX_JUMBO_FIRST`), host SW passthrough (`0x7FFE`),
    /// and terminator (`0x7FFF`).
    #[inline(never)]
    pub fn free_batch_fenced<H: MmioOps + CacheOps + HwMutexOps>(
        &self,
        hal: &H,
        ids: &[u16],
    ) -> usize {
        if self.capacity <= 1 || ids.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::TX_TOKEN_FREE);
        if !guard.is_locked() {
            return 0;
        }
        self.free_batch_quiesced(hal, ids)
    }

    /// Batch-free up to `ids.len()` normal TX tokens under HW mutex 4.
    /// Strictly rejects jumbo tokens (`>= TX_JUMBO_FIRST`), host SW passthrough (`0x7FFE`),
    /// terminator (`0x7FFF`), and out-of-range tokens (`>= capacity` or `>= TX_TOKEN_COUNT`).
    /// Only updates `TAIL_OFF` (never mutates `HEAD_OFF` or `COUNT_OFF`).
    #[inline(never)]
    pub fn free_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, ids: &[u16]) -> usize {
        if self.capacity <= 1 || ids.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::TX_TOKEN_FREE);
        if !guard.is_locked() {
            return 0;
        }
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut put = 0usize;
        for &tok in ids.iter() {
            let tok_u32 = tok as u32;
            if tok >= TX_JUMBO_FIRST || tok_u32 >= self.capacity || tok_u32 >= TX_TOKEN_COUNT {
                continue;
            }
            let next_tail = self.inc_wrap(tail);
            if next_tail == head {
                break;
            }
            hal.write16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(tail << 1),
                tok,
            );
            tail = next_tail;
            put += 1;
        }
        if put > 0 {
            hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), tail);
        }
        put
    }
}

/// Wave 9 M4 Contract A: 0-SRAM-Delta bidirectional elastic lock-free SPSC TX token pool.
///
/// Reuses Buffer SRAM `type 18` exact `0x4020 = 16,416 B` layout:
/// - `+0x0000`: `q0_head: u32` (monotonic, written ONLY by Hart 2)
/// - `+0x0004`: `q0_tail: u32` (monotonic, written ONLY by Hart 3)
/// - `+0x0008`: `q1_head: u32` (monotonic, written ONLY by Hart 5)
/// - `+0x000C`: `q1_tail: u32` (monotonic, written ONLY by Hart 3)
/// - `+0x0010`: `h3_top: u32`  (Hart 3 private LIFO stack top `0..=7168`)
/// - `+0x0014`: `magic: u32`   (`0x5450_4532` `"TPE2"`)
/// - `+0x0018..0x0020`: 8 B reserved alignment
/// - `+0x0020..0x0420`: `Q0[512]: u16` (Band 0 / 6G / Hart 2 consumer)
/// - `+0x0420..0x0820`: `Q1[512]: u16` (Band 1 / 5G / Hart 5 consumer)
/// - `+0x0820..0x4020`: `H3_CENTRAL[7168]: u16` (Hart 3 private free stack; 0 static freeze)
pub const TX_Q_SLOTS: u32 = 512;
pub const TX_Q_MASK: u32 = 511;
pub const TX_CENTRAL_SLOTS: u32 = 7_168;
pub const TX_ELASTIC_MAGIC: u32 = 0x5450_4532;
pub const TX_ELASTIC_TOTAL_BYTES: u32 = 0x4020;

const _: () = {
    assert!(TX_Q_SLOTS + TX_Q_SLOTS + TX_CENTRAL_SLOTS == TX_TOKEN_COUNT);
    assert!(0x0020 + TX_Q_SLOTS * 2 == 0x0420);
    assert!(0x0420 + TX_Q_SLOTS * 2 == 0x0820);
    assert!(0x0820 + TX_CENTRAL_SLOTS * 2 == TX_ELASTIC_TOTAL_BYTES);
};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TxTokenElasticPool {
    pub base: u32,
    pub capacity: u32,
}

impl TxTokenElasticPool {
    pub const Q0_HEAD_OFF: u32 = 0x0000;
    pub const Q0_TAIL_OFF: u32 = 0x0004;
    pub const Q1_HEAD_OFF: u32 = 0x0008;
    pub const Q1_TAIL_OFF: u32 = 0x000C;
    pub const H3_TOP_OFF: u32 = 0x0010;
    pub const MAGIC_OFF: u32 = 0x0014;
    pub const Q0_DATA_OFF: u32 = 0x0020;
    pub const Q1_DATA_OFF: u32 = 0x0420;
    pub const H3_CENTRAL_DATA_OFF: u32 = 0x0820;

    #[inline(always)]
    pub const fn new(base: u32, capacity: u32) -> Self {
        Self { base, capacity }
    }

    #[inline(always)]
    pub const fn empty() -> Self {
        Self {
            base: 0,
            capacity: 0,
        }
    }

    #[inline(always)]
    pub const fn from_legacy(pool: TxTokenPool) -> Self {
        Self {
            base: pool.ring_base,
            capacity: pool.capacity,
        }
    }

    #[inline(always)]
    const fn band_offsets(band: usize) -> (u32, u32, u32) {
        if band == 0 {
            (Self::Q0_HEAD_OFF, Self::Q0_TAIL_OFF, Self::Q0_DATA_OFF)
        } else {
            (Self::Q1_HEAD_OFF, Self::Q1_TAIL_OFF, Self::Q1_DATA_OFF)
        }
    }

    /// Initialize elastic pool with tokens `0..n` (`n = count.min(capacity).min(8192)`).
    /// Fills `Q0` (up to 512), `Q1` (up to 512), and `H3_CENTRAL` (up to 7,168).
    /// Must only be called by Hart 0 while Harts 1..=5 are quiesced.
    pub fn init_elastic<H: MmioOps>(&self, hal: &H, count: u32) -> u32 {
        self.init_elastic_excluding_bitset(hal, count, &[])
    }

    /// Initialize elastic pool with tokens `0..n`, skipping any token whose bit is set
    /// in `excluded` (`u32` words, bit `tok & 31` of `excluded[tok >> 5]`, e.g. 2,048 tokens
    /// parked in TDMA RX rings 0 & 1 during L1 SER).
    /// Must only be called by Hart 0 while Harts 1..=5 are quiesced and H2/H5 `tok_cache` cleared.
    pub fn init_elastic_excluding_bitset<H: MmioOps>(
        &self,
        hal: &H,
        count: u32,
        excluded: &[u32],
    ) -> u32 {
        if self.base == 0 {
            return 0;
        }
        let n = count.min(self.capacity).min(TX_TOKEN_COUNT);
        let mut q0_n = 0u32;
        let mut q1_n = 0u32;
        let mut central_n = 0u32;

        let mut tok = 0u32;
        while tok < n {
            let word_idx = (tok >> 5) as usize;
            let bit_mask = 1u32 << (tok & 31);
            let is_excluded = match excluded.get(word_idx) {
                Some(&w) => (w & bit_mask) != 0,
                None => false,
            };
            if !is_excluded {
                if q0_n < TX_Q_SLOTS {
                    hal.write16(
                        self.base
                            .wrapping_add(Self::Q0_DATA_OFF)
                            .wrapping_add(q0_n << 1),
                        tok as u16,
                    );
                    q0_n += 1;
                } else if q1_n < TX_Q_SLOTS {
                    hal.write16(
                        self.base
                            .wrapping_add(Self::Q1_DATA_OFF)
                            .wrapping_add(q1_n << 1),
                        tok as u16,
                    );
                    q1_n += 1;
                } else if central_n < TX_CENTRAL_SLOTS {
                    hal.write16(
                        self.base
                            .wrapping_add(Self::H3_CENTRAL_DATA_OFF)
                            .wrapping_add(central_n << 1),
                        tok as u16,
                    );
                    central_n += 1;
                }
            }
            tok += 1;
        }

        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        hal.write32(self.base.wrapping_add(Self::Q0_HEAD_OFF), 0);
        hal.write32(self.base.wrapping_add(Self::Q0_TAIL_OFF), q0_n);
        hal.write32(self.base.wrapping_add(Self::Q1_HEAD_OFF), 0);
        hal.write32(self.base.wrapping_add(Self::Q1_TAIL_OFF), q1_n);
        hal.write32(self.base.wrapping_add(Self::H3_TOP_OFF), central_n);
        hal.write32(self.base.wrapping_add(Self::MAGIC_OFF), TX_ELASTIC_MAGIC);
        hal.write32(self.base.wrapping_add(0x0018), 0);
        hal.write32(self.base.wrapping_add(0x001C), 0);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);

        q0_n.wrapping_add(q1_n).wrapping_add(central_n)
    }

    /// Returns `true` if `base` holds a valid `TxTokenElasticPool` (`magic == "TPE2"`).
    #[inline(always)]
    pub fn is_elastic<H: MmioOps>(&self, hal: &H) -> bool {
        self.base != 0 && hal.read32(self.base.wrapping_add(Self::MAGIC_OFF)) == TX_ELASTIC_MAGIC
    }

    /// Total tokens currently stored across `Q0 + Q1 + H3_CENTRAL`.
    #[inline]
    pub fn available_total<H: MmioOps>(&self, hal: &H) -> u32 {
        self.available_band(hal, 0)
            .wrapping_add(self.available_band(hal, 1))
            .wrapping_add(self.central_len(hal))
    }

    /// Pop one token during Hart 0 initialization (`init_tdma_rx_hw` pre-filling 2,048 TDMA RX slots).
    /// Drains `H3_CENTRAL` first so `Q0[512]` and `Q1[512]` stay fully primed; falls back to
    /// `Q1` then `Q0` only for small-capacity unit-test pools.
    pub fn pop_init_central<H: MmioOps>(&self, hal: &H) -> Option<u16> {
        if self.base == 0 {
            return None;
        }
        let top = hal.read32(self.base.wrapping_add(Self::H3_TOP_OFF));
        if top > 0 && top <= TX_CENTRAL_SLOTS {
            let new_top = top - 1;
            let tok = hal.read16(
                self.base
                    .wrapping_add(Self::H3_CENTRAL_DATA_OFF)
                    .wrapping_add(new_top << 1),
            );
            hal.write32(self.base.wrapping_add(Self::H3_TOP_OFF), new_top);
            return Some(tok);
        }
        // Fallback for small test pools (< 1024 tokens): drain Q1 then Q0.
        let mut band = 1usize;
        loop {
            let (head_off, tail_off, data_off) = Self::band_offsets(band);
            let head = hal.read32(self.base.wrapping_add(head_off));
            let tail = hal.read32(self.base.wrapping_add(tail_off));
            if tail.wrapping_sub(head) > 0 {
                let idx = head & TX_Q_MASK;
                let tok = hal.read16(
                    self.base
                        .wrapping_add(data_off)
                        .wrapping_add(idx << 1),
                );
                hal.write32(self.base.wrapping_add(head_off), head.wrapping_add(1));
                return Some(tok);
            }
            if band == 0 {
                break;
            }
            band = 0;
        }
        None
    }

    /// Lock-free SPSC consumer allocation for `band` (`0` = Hart 2 / 6G, `1` = Hart 5 / 5G).
    /// Reads `tail`, issues `rmb()`, copies up to `out.len()` tokens, issues `fence_rw()`,
    /// and advances `head`. NEVER writes `tail` and acquires 0 `HW_MUTEX`.
    /// Hart 2/5 SPSC consumer pop with explicit inverted-pointer anomaly flag.
    /// Returns `(taken, inverted_detected)`; if `tail.wrapping_sub(head) > TX_Q_SLOTS`,
    /// returns `(0, true)` so the caller can record an anomaly without reading corrupt slots.
    #[inline(never)]
    pub fn alloc_band_spsc_checked<H: MmioOps + CacheOps>(
        &self,
        hal: &H,
        band: usize,
        out: &mut [u16],
    ) -> (usize, bool) {
        if self.base == 0 || band >= 2 || out.is_empty() {
            return (0, false);
        }
        let (head_off, tail_off, data_off) = Self::band_offsets(band);
        let head = hal.read32(self.base.wrapping_add(head_off));
        let tail = hal.read32(self.base.wrapping_add(tail_off));
        let delta = tail.wrapping_sub(head);
        if delta == 0 {
            return (0, false);
        }
        if delta > TX_Q_SLOTS {
            return (0, true);
        }
        hal.rmb();
        let take = (delta as usize).min(out.len());
        let data_base = self.base.wrapping_add(data_off);
        let mut i = 0usize;
        while i < take {
            let idx = head.wrapping_add(i as u32) & TX_Q_MASK;
            out[i] = hal.read16(data_base.wrapping_add(idx << 1));
            i += 1;
        }
        hal.fence_rw();
        hal.write32(self.base.wrapping_add(head_off), head.wrapping_add(take as u32));
        (take, false)
    }

    #[inline(always)]
    pub fn alloc_band_spsc<H: MmioOps + CacheOps>(
        &self,
        hal: &H,
        band: usize,
        out: &mut [u16],
    ) -> usize {
        self.alloc_band_spsc_checked(hal, band, out).0
    }

    /// Hart 3 single-writer push of reclaimed TX tokens into `H3_CENTRAL`, with zero-drop
    /// emergency parking when `Q0` + `Q1` + `H3_CENTRAL` are simultaneously 100% full.
    ///
    /// Rejects jumbo (`>= TX_JUMBO_FIRST`), host-SW (`0x7FFE`), terminator (`0x7FFF`),
    /// Cold-path overflow handler when `H3_CENTRAL` reaches `7,168`: flushes `top`,
    /// drains `H3_CENTRAL` into `Q0`/`Q1` via `h3_refill_spsc_queues`, pushes any tokens
    /// that now fit, and parks remaining valid tokens into `overflow[*overflow_len..]`.
    #[cold]
    #[inline(never)]
    fn h3_push_central_overflow_slow<H: MmioOps + CacheOps>(
        &self,
        hal: &H,
        toks: &[u16],
        overflow: &mut [u16],
        overflow_len: &mut usize,
        overflow_drops: &mut u32,
    ) -> usize {
        let central_base = self.base.wrapping_add(Self::H3_CENTRAL_DATA_OFF);
        let moved = self.h3_refill_spsc_queues(hal);
        let mut top = hal.read32(self.base.wrapping_add(Self::H3_TOP_OFF));
        if top > TX_CENTRAL_SLOTS {
            top = TX_CENTRAL_SLOTS;
        }
        let mut pool_full = moved == 0 || top >= TX_CENTRAL_SLOTS;
        let mut pushed = 0usize;
        let mut dirty = false;
        for &tok in toks {
            let tok_u32 = tok as u32;
            if tok < TX_JUMBO_FIRST && tok_u32 < self.capacity && tok_u32 < TX_TOKEN_COUNT {
                if !pool_full && top < TX_CENTRAL_SLOTS {
                    hal.write16(central_base.wrapping_add(top << 1), tok);
                    top += 1;
                    pushed += 1;
                    dirty = true;
                    if top >= TX_CENTRAL_SLOTS {
                        pool_full = true;
                    }
                } else if let Some(dst) = overflow.get_mut(*overflow_len) {
                    *dst = tok;
                    *overflow_len += 1;
                } else {
                    *overflow_drops = overflow_drops.wrapping_add(1);
                }
            }
        }
        if dirty {
            hal.write32(self.base.wrapping_add(Self::H3_TOP_OFF), top);
        }
        pushed
    }

    /// Hart 3 single-writer push of reclaimed TX tokens into `H3_CENTRAL`.
    /// Strictly rejects jumbo tokens (`>= TX_JUMBO_FIRST`), host SW (`0x7FFE`), `0x7FFF`,
    /// and out-of-range tokens. If `H3_CENTRAL` reaches `7,168`, delegates to the cold
    /// overflow path (`h3_push_central_overflow_slow`) to drain into `Q0`/`Q1` and park any
    /// remaining valid tokens into `overflow[*overflow_len..]` so zero valid tokens are dropped.
    #[inline(never)]
    pub fn h3_push_central_batch_or_park<H: MmioOps + CacheOps>(
        &self,
        hal: &H,
        toks: &[u16],
        overflow: &mut [u16],
        overflow_len: &mut usize,
        overflow_drops: &mut u32,
    ) -> usize {
        if self.base == 0 || toks.is_empty() {
            return 0;
        }
        let central_base = self.base.wrapping_add(Self::H3_CENTRAL_DATA_OFF);
        let mut top = hal.read32(self.base.wrapping_add(Self::H3_TOP_OFF));
        if top > TX_CENTRAL_SLOTS {
            top = TX_CENTRAL_SLOTS;
        }
        let mut pushed = 0usize;
        let mut dirty = false;
        let mut i = 0usize;
        while i < toks.len() {
            let tok = toks[i];
            let tok_u32 = tok as u32;
            if tok < TX_JUMBO_FIRST && tok_u32 < self.capacity && tok_u32 < TX_TOKEN_COUNT {
                if top >= TX_CENTRAL_SLOTS {
                    if dirty {
                        hal.write32(self.base.wrapping_add(Self::H3_TOP_OFF), top);
                    }
                    if let Some(rest) = toks.get(i..) {
                        pushed += self.h3_push_central_overflow_slow(
                            hal,
                            rest,
                            overflow,
                            overflow_len,
                            overflow_drops,
                        );
                    }
                    return pushed;
                }
                hal.write16(central_base.wrapping_add(top << 1), tok);
                top += 1;
                pushed += 1;
                dirty = true;
            }
            i += 1;
        }
        if dirty {
            hal.write32(self.base.wrapping_add(Self::H3_TOP_OFF), top);
        }
        pushed
    }

    /// Hart 3 single-writer try-push of reclaimed TX tokens into `H3_CENTRAL`.
    /// Returns the number of tokens pushed (first `pushed` valid entries); callers MUST
    /// retain any unpushed tail `toks[pushed..]` (as `drain_emergency_tokens` and
    /// `return_tok_cache_to_pool` do) or call `h3_push_central_batch_or_park`.
    #[inline(always)]
    pub fn h3_push_central_batch<H: MmioOps + CacheOps>(&self, hal: &H, toks: &[u16]) -> usize {
        let mut ignored = 0usize;
        let mut unpushed = 0u32;
        self.h3_push_central_batch_or_park(hal, toks, &mut [], &mut ignored, &mut unpushed)
    }

    /// Hart 3 single-producer refill of `Q0` and `Q1` from `H3_CENTRAL`.
    /// Must be invoked at the end of EVERY Hart 3 `poll_txdone` cycle (even with 0 TXDONE
    /// reports) to prevent `Q0`/`Q1` starvation during single-band bursts.
    /// Splits fairly under token scarcity (`top < need0 + need1`) and elastically gives
    /// full headroom when one band is idle. Issues `rmb()` before writing slots and `wmb()`
    /// before advancing `tail`.
    #[inline(never)]
    pub fn h3_refill_spsc_queues<H: MmioOps + CacheOps>(&self, hal: &H) -> u32 {
        if self.base == 0 {
            return 0;
        }
        let mut top = hal.read32(self.base.wrapping_add(Self::H3_TOP_OFF));
        if top == 0 {
            return 0;
        }
        if top > TX_CENTRAL_SLOTS {
            top = TX_CENTRAL_SLOTS;
        }

        let head0 = hal.read32(self.base.wrapping_add(Self::Q0_HEAD_OFF));
        let tail0 = hal.read32(self.base.wrapping_add(Self::Q0_TAIL_OFF));
        let delta0 = tail0.wrapping_sub(head0);
        let used0 = if delta0 > TX_Q_SLOTS { TX_Q_SLOTS } else { delta0 };
        let need0 = TX_Q_SLOTS.saturating_sub(used0);

        let head1 = hal.read32(self.base.wrapping_add(Self::Q1_HEAD_OFF));
        let tail1 = hal.read32(self.base.wrapping_add(Self::Q1_TAIL_OFF));
        let delta1 = tail1.wrapping_sub(head1);
        let used1 = if delta1 > TX_Q_SLOTS { TX_Q_SLOTS } else { delta1 };
        let need1 = TX_Q_SLOTS.saturating_sub(used1);

        if need0 == 0 && need1 == 0 {
            return 0;
        }

        let (give0, give1) = if top >= need0.wrapping_add(need1) {
            (need0, need1)
        } else {
            let half = top >> 1;
            let mut g0 = need0.min(half);
            let mut g1 = need1.min(top.saturating_sub(g0));
            let rem = top.saturating_sub(g0.wrapping_add(g1));
            if rem > 0 {
                let add0 = rem.min(need0.saturating_sub(g0));
                g0 = g0.wrapping_add(add0);
                let add1 = rem.saturating_sub(add0).min(need1.saturating_sub(g1));
                g1 = g1.wrapping_add(add1);
            }
            (g0, g1)
        };

        let central_base = self.base.wrapping_add(Self::H3_CENTRAL_DATA_OFF);
        let mut moved = 0u32;

        if give0 > 0 {
            hal.rmb();
            let q0_base = self.base.wrapping_add(Self::Q0_DATA_OFF);
            let mut i = 0u32;
            while i < give0 {
                top -= 1;
                let tok = hal.read16(central_base.wrapping_add(top << 1));
                let idx = tail0.wrapping_add(i) & TX_Q_MASK;
                hal.write16(q0_base.wrapping_add(idx << 1), tok);
                i += 1;
            }
            hal.wmb();
            hal.write32(
                self.base.wrapping_add(Self::Q0_TAIL_OFF),
                tail0.wrapping_add(give0),
            );
            moved = moved.wrapping_add(give0);
        }

        if give1 > 0 {
            hal.rmb();
            let q1_base = self.base.wrapping_add(Self::Q1_DATA_OFF);
            let mut i = 0u32;
            while i < give1 {
                top -= 1;
                let tok = hal.read16(central_base.wrapping_add(top << 1));
                let idx = tail1.wrapping_add(i) & TX_Q_MASK;
                hal.write16(q1_base.wrapping_add(idx << 1), tok);
                i += 1;
            }
            hal.wmb();
            hal.write32(
                self.base.wrapping_add(Self::Q1_TAIL_OFF),
                tail1.wrapping_add(give1),
            );
            moved = moved.wrapping_add(give1);
        }

        if moved > 0 {
            hal.write32(self.base.wrapping_add(Self::H3_TOP_OFF), top);
        }
        moved
    }

    /// Hart 3 private pop of one token directly from `H3_CENTRAL` for rare `host_in_non_sw`
    /// frames (0 static frozen reserve, 0 `HW_MUTEX`).
    #[inline]
    pub fn h3_pop_central_one<H: MmioOps>(&self, hal: &H) -> Option<u16> {
        if self.base == 0 {
            return None;
        }
        let top = hal.read32(self.base.wrapping_add(Self::H3_TOP_OFF));
        if top == 0 || top > TX_CENTRAL_SLOTS {
            return None;
        }
        let new_top = top - 1;
        let tok = hal.read16(
            self.base
                .wrapping_add(Self::H3_CENTRAL_DATA_OFF)
                .wrapping_add(new_top << 1),
        );
        hal.write32(self.base.wrapping_add(Self::H3_TOP_OFF), new_top);
        Some(tok)
    }

    /// Number of tokens currently queued for `band` (`0` or `1`).
    #[inline]
    pub fn available_band<H: MmioOps>(&self, hal: &H, band: usize) -> u32 {
        if self.base == 0 || band >= 2 {
            return 0;
        }
        let (head_off, tail_off, _) = Self::band_offsets(band);
        let head = hal.read32(self.base.wrapping_add(head_off));
        let tail = hal.read32(self.base.wrapping_add(tail_off));
        tail.wrapping_sub(head).min(TX_Q_SLOTS)
    }

    /// Number of tokens currently held in Hart 3's private `H3_CENTRAL` stack (`0..=7168`).
    #[inline]
    pub fn central_len<H: MmioOps>(&self, hal: &H) -> u32 {
        if self.base == 0 {
            return 0;
        }
        hal.read32(self.base.wrapping_add(Self::H3_TOP_OFF))
            .min(TX_CENTRAL_SLOTS)
    }
}

/// Bitmap-backed MSDU PG page pool (`8,192` × `128 B` pages, `256 × u32` bitmap, HW mutex 19).
///
/// Bit = `1` means page is free; bit = `0` means allocated.
#[derive(Copy, Clone, Debug)]
pub struct MsduPgPool {
    pub bitmap_base: u32,
    pub pages_base: u32,
    pub word_count: u32,
}

impl MsduPgPool {
    #[inline(always)]
    pub const fn new(bitmap_base: u32, pages_base: u32, word_count: u32) -> Self {
        Self {
            bitmap_base,
            pages_base,
            word_count,
        }
    }

    /// Mark all `word_count * 32` MSDU pages as free (`0xFFFF_FFFF`).
    pub fn init<H: MmioOps>(&self, hal: &H) {
        let mut w = 0u32;
        while w < self.word_count {
            hal.write32(self.bitmap_base.wrapping_add(w << 2), 0xFFFF_FFFF);
            w += 1;
        }
    }

    /// Compute physical/bus address of MSDU page `pg_id` (`pages_base + (pg_id << 7)`).
    #[inline(always)]
    pub const fn page_addr(&self, pg_id: u16) -> u32 {
        self.pages_base.wrapping_add((pg_id as u32) << 7)
    }

    /// Allocate one MSDU PG page under HW mutex 19.
    pub fn alloc_one<H: MmioOps + HwMutexOps>(&self, hal: &H, cursor: &mut u32) -> Option<u16> {
        if self.word_count == 0 {
            return None;
        }
        let guard = hal.lock(hw_mutex_id::MSDU_PG_BITMAP);
        if !guard.is_locked() {
            return None;
        }
        let mut checked = 0u32;
        let mut w = *cursor;
        if w >= self.word_count {
            w = 0;
        }
        while checked < self.word_count {
            let addr = self.bitmap_base.wrapping_add(w << 2);
            let word = hal.read32(addr);
            if word != 0 {
                let bit = word.trailing_zeros();
                hal.write32(addr, word & !(1u32 << bit));
                *cursor = w;
                return Some(((w << 5) | bit) as u16);
            }
            w += 1;
            if w >= self.word_count {
                w = 0;
            }
            checked += 1;
        }
        None
    }

    /// Batch-allocate up to `out.len()` MSDU PG pages under a single HW mutex 19 acquisition,
    /// draining multiple set bits per bitmap word to minimize lock and SRAM RMW overhead.
    pub fn alloc_batch<H: MmioOps + HwMutexOps>(
        &self,
        hal: &H,
        cursor: &mut u32,
        out: &mut [u16],
    ) -> usize {
        let word_cap = self.word_count.min(MSDU_PG_COUNT >> 5);
        if word_cap == 0 || out.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::MSDU_PG_BITMAP);
        if !guard.is_locked() {
            return 0;
        }
        let mut got = 0usize;
        let mut checked = 0u32;
        let mut w = *cursor;
        if w >= word_cap {
            w = 0;
        }
        while checked < word_cap && got < out.len() {
            let addr = self.bitmap_base.wrapping_add(w << 2);
            let mut word = hal.read32(addr);
            if word != 0 {
                let base_id = w << 5;
                while word != 0 && got < out.len() {
                    let bit = word.trailing_zeros();
                    word &= word.wrapping_sub(1);
                    out[got] = (base_id | bit) as u16;
                    got += 1;
                }
                hal.write32(addr, word);
                *cursor = w;
                if got == out.len() {
                    break;
                }
            }
            w += 1;
            if w >= word_cap {
                w = 0;
            }
            checked += 1;
        }
        got
    }

    /// Single-threaded unlocked allocation of one MSDU PG page (used by Hart 0 ring init).
    #[inline]
    pub fn alloc_one_unlocked<H: MmioOps>(&self, hal: &H, cursor: &mut u32) -> Option<u16> {
        if self.word_count == 0 {
            return None;
        }
        let mut checked = 0u32;
        let mut w = *cursor;
        if w >= self.word_count {
            w = 0;
        }
        while checked < self.word_count {
            let addr = self.bitmap_base.wrapping_add(w << 2);
            let word = hal.read32(addr);
            if word != 0 {
                let bit = word.trailing_zeros();
                hal.write32(addr, word & !(1u32 << bit));
                *cursor = w;
                return Some(((w << 5) | bit) as u16);
            }
            w += 1;
            if w >= self.word_count {
                w = 0;
            }
            checked += 1;
        }
        None
    }

    /// Free one MSDU PG page `pg_id` under HW mutex 19.
    /// Returns `false` if `pg_id` is out of range or already free (double-free guard).
    pub fn free_one<H: MmioOps + HwMutexOps>(&self, hal: &H, pg_id: u16) -> bool {
        let w = (pg_id as u32) >> 5;
        if w >= self.word_count {
            return false;
        }
        let bit = (pg_id as u32) & 31;
        let mask = 1u32 << bit;
        let guard = hal.lock(hw_mutex_id::MSDU_PG_BITMAP);
        if !guard.is_locked() {
            return false;
        }
        let addr = self.bitmap_base.wrapping_add(w << 2);
        let word = hal.read32(addr);
        if (word & mask) != 0 {
            return false;
        }
        hal.write32(addr, word | mask);
        true
    }

    /// Batch-free up to `ids.len()` MSDU PG pages under a single HW mutex 19 acquisition,
    /// coalescing consecutive IDs that share a 32-bit bitmap word.
    /// Out-of-range or already-free IDs are skipped (double-free guard).
    pub fn free_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, ids: &[u16]) -> usize {
        let word_cap = self.word_count.min(MSDU_PG_COUNT >> 5);
        if word_cap == 0 || ids.is_empty() {
            return 0;
        }
        let guard = hal.lock(hw_mutex_id::MSDU_PG_BITMAP);
        if !guard.is_locked() {
            return 0;
        }
        let mut freed = 0usize;
        let mut cached_w = u32::MAX;
        let mut cached_addr = 0u32;
        let mut cached_word = 0u32;
        let mut dirty = false;
        let mut i = 0usize;
        while i < ids.len() {
            let pg_id = ids[i];
            let w = (pg_id as u32) >> 5;
            if w < word_cap {
                if w != cached_w {
                    if dirty {
                        hal.write32(cached_addr, cached_word);
                        dirty = false;
                    }
                    cached_w = w;
                    cached_addr = self.bitmap_base.wrapping_add(w << 2);
                    cached_word = hal.read32(cached_addr);
                }
                let mask = 1u32 << ((pg_id as u32) & 31);
                if (cached_word & mask) == 0 {
                    cached_word |= mask;
                    dirty = true;
                    freed += 1;
                }
            }
            i += 1;
        }
        if dirty {
            hal.write32(cached_addr, cached_word);
        }
        freed
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use npu_hal_iface::{HwMutexGuard, HwMutexOps, MmioOps};

    use super::*;

    struct MockGuard(u8);
    impl HwMutexGuard for MockGuard {
        fn mutex_id(&self) -> u8 {
            self.0
        }
    }

    struct MockHal {
        mem: RefCell<BTreeMap<u32, u8>>,
        locks: RefCell<std::vec::Vec<u8>>,
    }

    impl MockHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                locks: RefCell::new(std::vec::Vec::new()),
            }
        }
    }

    impl MmioOps for MockHal {
        fn read8(&self, addr: u32) -> u8 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write8(&self, addr: u32, val: u8) {
            self.mem.borrow_mut().insert(addr, val);
        }
        fn read16(&self, addr: u32) -> u16 {
            let lo = self.read8(addr) as u16;
            let hi = self.read8(addr.wrapping_add(1)) as u16;
            lo | (hi << 8)
        }
        fn write16(&self, addr: u32, val: u16) {
            self.write8(addr, val as u8);
            self.write8(addr.wrapping_add(1), (val >> 8) as u8);
        }
        fn read32(&self, addr: u32) -> u32 {
            let b0 = self.read8(addr) as u32;
            let b1 = self.read8(addr.wrapping_add(1)) as u32;
            let b2 = self.read8(addr.wrapping_add(2)) as u32;
            let b3 = self.read8(addr.wrapping_add(3)) as u32;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.write8(addr, val as u8);
            self.write8(addr.wrapping_add(1), (val >> 8) as u8);
            self.write8(addr.wrapping_add(2), (val >> 16) as u8);
            self.write8(addr.wrapping_add(3), (val >> 24) as u8);
        }
    }

    impl HwMutexOps for MockHal {
        type Guard<'a> = MockGuard where Self: 'a;
        fn try_lock(&self, mutex_id: u8) -> Option<Self::Guard<'_>> {
            self.locks.borrow_mut().push(mutex_id);
            Some(MockGuard(mutex_id))
        }
        fn lock(&self, mutex_id: u8) -> Self::Guard<'_> {
            self.locks.borrow_mut().push(mutex_id);
            MockGuard(mutex_id)
        }
    }

    #[test]
    fn test_jumbo_stack_retired_and_normal_pool_bounded_to_8192() {
        let hal = MockHal::new();
        assert_eq!(TX_TOKEN_COUNT, 8_192);
        assert_eq!(TX_JUMBO_PAIRS, 0);
        assert_eq!(TX_JUMBO_COUNT, 0);
        assert_eq!(TX_JUMBO_FIRST as u32, TX_TOKEN_COUNT);

        let pool = TxTokenPool::new(0x10_0000, 64, 0x20_0000);
        pool.init(&hal, 60);
        pool.init_jumbo(&hal);
        assert_eq!(pool.jumbo_available(&hal), 0);
        assert_eq!(pool.alloc_jumbo(&hal), None);
        assert!(!pool.free_jumbo(&hal, 0));
        assert!(!pool.free_jumbo(&hal, 8_191));
        assert!(!pool.free_jumbo(&hal, 8_192));
        assert!(!pool.free_jumbo(&hal, 13_056));
        for tok in [0u16, 8_191, 8_192, 13_056, 13_311] {
            assert!(!TxTokenPool::is_jumbo(tok), "jumbo must be retired for {tok}");
        }

        let pool2 = TxTokenPool::new(0x30_0000, 8_193, 0);
        pool2.init(&hal, 8_190);
        assert_eq!(pool2.available(&hal), 8_190);
        assert_eq!(
            pool2.free_batch(
                &hal,
                &[8_192, 13_056, 13_311, TX_TOKEN_HOST_SW, TX_TOKEN_TERM]
            ),
            0
        );
        assert_eq!(pool2.available(&hal), 8_190);
        assert_eq!(pool2.free_batch(&hal, &[0, 8_191]), 2);
        assert_eq!(pool2.available(&hal), 8_192);

        let pool3 = TxTokenPool::new(0x50_0000, 8_193, 0);
        pool3.init(&hal, 9_000);
        assert_eq!(pool3.available(&hal), 8_192);
        assert!(hal.locks.borrow().contains(&hw_mutex_id::TX_TOKEN_ALLOC));
    }

    #[test]
    fn test_rx_bufid_free_batch_oob_rejected_and_fences_emitted() {
        use std::cell::Cell;
        use npu_hal_iface::CacheOps;

        struct FencedHal {
            inner: MockHal,
            rmbs: Cell<u32>,
            wmbs: Cell<u32>,
            fences: Cell<u32>,
        }
        impl MmioOps for FencedHal {
            fn read8(&self, addr: u32) -> u8 { self.inner.read8(addr) }
            fn write8(&self, addr: u32, val: u8) { self.inner.write8(addr, val) }
            fn read16(&self, addr: u32) -> u16 { self.inner.read16(addr) }
            fn write16(&self, addr: u32, val: u16) { self.inner.write16(addr, val) }
            fn read32(&self, addr: u32) -> u32 { self.inner.read32(addr) }
            fn write32(&self, addr: u32, val: u32) { self.inner.write32(addr, val) }
        }
        impl HwMutexOps for FencedHal {
            type Guard<'a> = MockGuard where Self: 'a;
            fn try_lock(&self, mutex_id: u8) -> Option<Self::Guard<'_>> { self.inner.try_lock(mutex_id) }
            fn lock(&self, mutex_id: u8) -> Self::Guard<'_> { self.inner.lock(mutex_id) }
        }
        impl CacheOps for FencedHal {
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
            fn fence_rw(&self) { self.fences.set(self.fences.get() + 1); }
            fn rmb(&self) { self.rmbs.set(self.rmbs.get() + 1); }
            fn wmb(&self) { self.wmbs.set(self.wmbs.get() + 1); }
        }

        let hal = FencedHal {
            inner: MockHal::new(),
            rmbs: Cell::new(0),
            wmbs: Cell::new(0),
            fences: Cell::new(0),
        };
        let pool = RxBufIdPool::new(0x4430_0000, 64);
        pool.init(&hal, 32);

        let mut popped = [0u16; 4];
        assert_eq!(pool.alloc_batch_fenced(&hal, &mut popped), 4);
        assert!(hal.rmbs.get() >= 1 && hal.fences.get() >= 1);

        let avail_before = pool.available(&hal);
        let mut drops = 0u32;
        // Mix of valid (popped[0], popped[1]) and invalid (>= capacity=64, >= RX_BUFID_COUNT, 0xFFFF).
        let put = pool.free_batch_fenced_checked(
            &hal,
            &[popped[0], 64, RX_BUFID_COUNT as u16, 0xFFFF, popped[1]],
            &mut drops,
        );
        assert_eq!(put, 2);
        assert_eq!(drops, 3);
        assert_eq!(pool.available(&hal), avail_before + 2);
        assert!(hal.wmbs.get() >= 1);

        // TxTokenPool fenced alloc/free also emit acquire/release fences.
        let tpool = TxTokenPool::new(0x4431_0000, 32, 0x4432_0000);
        tpool.init(&hal, 16);
        let r0 = hal.rmbs.get();
        let f0 = hal.fences.get();
        let w0 = hal.wmbs.get();
        let mut toks = [0u16; 2];
        assert_eq!(tpool.alloc_batch_fenced(&hal, &mut toks), 2);
        assert_eq!(tpool.free_batch_fenced(&hal, &toks), 2);
        assert!(hal.rmbs.get() >= r0 + 2);
        assert!(hal.fences.get() >= f0 + 1);
        assert!(hal.wmbs.get() >= w0 + 1);
    }

    #[test]
    fn test_tx_token_elastic_pool_full_8192_single_band_burst_and_l1_ser() {
        use std::cell::Cell;
        use std::collections::BTreeSet;
        use npu_hal_iface::CacheOps;

        struct ElasticHal {
            inner: MockHal,
            rmbs: Cell<u32>,
            wmbs: Cell<u32>,
            fences: Cell<u32>,
        }
        impl MmioOps for ElasticHal {
            fn read8(&self, addr: u32) -> u8 { self.inner.read8(addr) }
            fn write8(&self, addr: u32, val: u8) { self.inner.write8(addr, val) }
            fn read16(&self, addr: u32) -> u16 { self.inner.read16(addr) }
            fn write16(&self, addr: u32, val: u16) { self.inner.write16(addr, val) }
            fn read32(&self, addr: u32) -> u32 { self.inner.read32(addr) }
            fn write32(&self, addr: u32, val: u32) { self.inner.write32(addr, val) }
        }
        impl CacheOps for ElasticHal {
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
            fn fence_rw(&self) { self.fences.set(self.fences.get() + 1); }
            fn rmb(&self) { self.rmbs.set(self.rmbs.get() + 1); }
            fn wmb(&self) { self.wmbs.set(self.wmbs.get() + 1); }
        }

        let hal = ElasticHal {
            inner: MockHal::new(),
            rmbs: Cell::new(0),
            wmbs: Cell::new(0),
            fences: Cell::new(0),
        };
        let pool = TxTokenElasticPool::new(0x3E83_0000, TX_TOKEN_COUNT);

        // 1. Cold boot / nputx0 full 8,192 capacity: Q0=512 + Q1=512 + H3_CENTRAL=7168, 0 overflow.
        assert_eq!(pool.init_elastic(&hal, TX_TOKEN_COUNT), 8_192);
        assert!(pool.is_elastic(&hal));
        assert_eq!(pool.available_band(&hal, 0), 512);
        assert_eq!(pool.available_band(&hal, 1), 512);
        assert_eq!(pool.central_len(&hal), 7_168);
        assert_eq!(pool.available_total(&hal), 8_192);

        // 2. Hart 0 pre-fills 2,048 TDMA RX descriptors from H3_CENTRAL (Q0/Q1 stay full at 512).
        let mut parked = BTreeSet::new();
        for _ in 0..2_048 {
            let tok = pool.pop_init_central(&hal).expect("central pop");
            assert!(parked.insert(tok), "duplicate parked token {tok}");
        }
        assert_eq!(pool.available_band(&hal, 0), 512);
        assert_eq!(pool.available_band(&hal, 1), 512);
        assert_eq!(pool.central_len(&hal), 5_120);

        // 3. Single-band 5,632 burst on Band 0 (Hart 2) with Hart 3 zero-TXDONE refill!
        let mut b0_held = std::vec::Vec::new();
        let mut batch = [0u16; 8];
        loop {
            let n = pool.alloc_band_spsc(&hal, 0, &mut batch);
            if n > 0 {
                for &t in &batch[..n] {
                    assert!(!parked.contains(&t));
                    b0_held.push(t);
                }
            }
            // Hart 3 refills Q0 even with 0 TXDONE reports.
            let moved = pool.h3_refill_spsc_queues(&hal);
            if n == 0 && moved == 0 {
                break;
            }
        }
        assert_eq!(b0_held.len(), 5_632, "Band 0 must burst 512 + 5120 = 5632 tokens");
        assert_eq!(pool.available_band(&hal, 0), 0);
        assert_eq!(pool.available_band(&hal, 1), 512);
        assert_eq!(pool.central_len(&hal), 0);

        // 4. Bidirectional elasticity: Band 0 returns all 5,632 -> Band 1 bursts 5,632!
        for chunk in b0_held.chunks(16) {
            assert_eq!(pool.h3_push_central_batch(&hal, chunk), chunk.len());
        }
        let _ = pool.h3_refill_spsc_queues(&hal);
        assert_eq!(pool.available_band(&hal, 0), 512);
        assert_eq!(pool.available_band(&hal, 1), 512);
        assert_eq!(pool.central_len(&hal), 5_120);

        let mut b1_held = std::vec::Vec::new();
        loop {
            let n = pool.alloc_band_spsc(&hal, 1, &mut batch);
            if n > 0 {
                b1_held.extend_from_slice(&batch[..n]);
            }
            let moved = pool.h3_refill_spsc_queues(&hal);
            if n == 0 && moved == 0 {
                break;
            }
        }
        assert_eq!(b1_held.len(), 5_632, "Band 1 must also burst 5,632 tokens");

        // 5. Return all + verify h3_pop_central_one for host_in_non_sw (0 HW_MUTEX).
        for chunk in b1_held.chunks(16) {
            assert_eq!(pool.h3_push_central_batch(&hal, chunk), chunk.len());
        }
        // Reject invalid / jumbo / host-SW / term tokens on push.
        assert_eq!(
            pool.h3_push_central_batch(&hal, &[8_192, TX_TOKEN_HOST_SW, TX_TOKEN_TERM]),
            0
        );
        let non_sw = pool.h3_pop_central_one(&hal).expect("non_sw pop");
        assert!(non_sw < TX_JUMBO_FIRST);
        assert_eq!(pool.h3_push_central_batch(&hal, &[non_sw]), 1);
        assert!(hal.inner.locks.borrow().is_empty(), "elastic pool must acquire 0 HW_MUTEX");

        // 6. L1 SER rebuild excluding 2,048 parked TDMA RX tokens.
        let mut excluded = [0u32; 256];
        for &tok in &parked {
            excluded[(tok as usize) >> 5] |= 1u32 << (tok & 31);
        }
        assert_eq!(pool.init_elastic_excluding_bitset(&hal, TX_TOKEN_COUNT, &excluded), 6_144);
        assert_eq!(pool.available_total(&hal), 6_144);
        let mut seen = BTreeSet::new();
        while let Some(tok) = pool.pop_init_central(&hal) {
            assert!(!parked.contains(&tok), "excluded token {tok} reappeared after L1 SER");
            assert!(seen.insert(tok), "duplicate token {tok} after L1 SER");
        }
        assert_eq!(seen.len(), 6_144);
    }

    #[test]
    fn test_msdu_pg_free_batch_single_lock_and_double_free_guard() {
        let hal = MockHal::new();
        let pool = MsduPgPool::new(0x3E85_0000, 0x8900_0000, 256);
        pool.init(&hal);
        let mut cursor = 0u32;
        let mut got = [0u16; 16];
        assert_eq!(pool.alloc_batch(&hal, &mut cursor, &mut got), 16);
        hal.locks.borrow_mut().clear();

        // Free 16 pages (same word) + duplicate + OOB in ONE mutex 19 acquisition.
        let mut req = [0u16; 18];
        req[..16].copy_from_slice(&got);
        req[16] = got[0]; // duplicate
        req[17] = 9_000; // OOB
        assert_eq!(pool.free_batch(&hal, &req), 16);
        assert_eq!(hal.locks.borrow().as_slice(), &[hw_mutex_id::MSDU_PG_BITMAP]);
        // All 16 bits restored -> double-free returns 0.
        assert_eq!(pool.free_batch(&hal, &got), 0);
    }

    #[test]
    fn test_all_pools_fail_closed_when_hw_mutex_guard_not_locked() {
        use npu_hal_iface::CacheOps;

        struct UnlockedGuard(u8);
        impl HwMutexGuard for UnlockedGuard {
            fn mutex_id(&self) -> u8 {
                self.0
            }
            fn is_locked(&self) -> bool {
                false
            }
        }

        struct UnlockedHal {
            inner: MockHal,
        }
        impl MmioOps for UnlockedHal {
            fn read8(&self, addr: u32) -> u8 { self.inner.read8(addr) }
            fn write8(&self, addr: u32, val: u8) { self.inner.write8(addr, val) }
            fn read16(&self, addr: u32) -> u16 { self.inner.read16(addr) }
            fn write16(&self, addr: u32, val: u16) { self.inner.write16(addr, val) }
            fn read32(&self, addr: u32) -> u32 { self.inner.read32(addr) }
            fn write32(&self, addr: u32, val: u32) { self.inner.write32(addr, val) }
        }
        impl CacheOps for UnlockedHal {
            fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
            fn fence_rw(&self) {}
            fn rmb(&self) {}
            fn wmb(&self) {}
        }
        impl HwMutexOps for UnlockedHal {
            type Guard<'a> = UnlockedGuard where Self: 'a;
            fn try_lock(&self, _mutex_id: u8) -> Option<Self::Guard<'_>> { None }
            fn lock(&self, mutex_id: u8) -> Self::Guard<'_> {
                self.inner.locks.borrow_mut().push(mutex_id);
                UnlockedGuard(mutex_id)
            }
        }

        let hal = UnlockedHal { inner: MockHal::new() };
        let rx_pool = RxBufIdPool::new(0x10_0000, 64);
        rx_pool.init(&hal, 32);
        let tx_pool = TxTokenPool::new(0x20_0000, 64, 0x28_0000);
        tx_pool.init(&hal, 32);
        tx_pool.init_jumbo(&hal);
        let pg_pool = MsduPgPool::new(0x30_0000, 0x8900_0000, 4);
        pg_pool.init(&hal);

        let mem_snapshot = hal.inner.mem.borrow().clone();
        let mut out = [0xBEEFu16; 4];
        let mut drops = 0u32;
        let mut cursor = 0u32;

        assert_eq!(rx_pool.alloc_batch_fenced(&hal, &mut out), 0);
        assert_eq!(rx_pool.alloc_batch(&hal, &mut out), 0);
        assert_eq!(rx_pool.free_batch_fenced_checked(&hal, &[0, 1], &mut drops), 0);
        assert_eq!(rx_pool.free_batch_checked(&hal, &[0, 1], &mut drops), 0);
        assert_eq!(drops, 0);

        assert_eq!(tx_pool.alloc_jumbo(&hal), None);
        assert!(!tx_pool.free_jumbo(&hal, 8_192));
        assert_eq!(tx_pool.alloc_batch_fenced(&hal, &mut out), 0);
        assert_eq!(tx_pool.alloc_batch(&hal, &mut out), 0);
        assert_eq!(tx_pool.free_batch_fenced(&hal, &[0, 1]), 0);
        assert_eq!(tx_pool.free_batch(&hal, &[0, 1]), 0);

        assert_eq!(pg_pool.alloc_one(&hal, &mut cursor), None);
        assert_eq!(pg_pool.alloc_batch(&hal, &mut cursor, &mut out), 0);
        assert!(!pg_pool.free_one(&hal, 0));
        assert_eq!(pg_pool.free_batch(&hal, &[0, 1]), 0);

        assert_eq!(out, [0xBEEFu16; 4], "output buffer must stay untouched when lock fails");
        assert_eq!(
            *hal.inner.mem.borrow(),
            mem_snapshot,
            "shared pool memory must have zero mutations when is_locked() == false"
        );
    }
}
