//! BufID, TX Token, and MSDU PG page pool management (`npu_wifi_bufid.c`).
//!
//! Mirrors `ClankerNPU` exact pool capacities and hardware mutex IDs:
//! - RX BufID pool: `12,288` entries (type 138), mutexes `12` (alloc) / `13` (free)
//! - TX Token pool: `13,312` tokens (`0..13,056` normal ring + `256` jumbo stack at
//!   `13,056..13,312`), mutexes `3` (alloc) / `4` (free)
//! - MSDU PG pool: `8,192` × `128 B` pages (`256 × u32` bitmap), mutex `19`

use npu_hal_iface::{hw_mutex_id, CacheOps, HwMutexOps, MmioOps};

pub const RX_BUFID_COUNT: u32 = 12_288;
pub const TX_TOKEN_COUNT: u32 = 13_312;
pub const TX_JUMBO_PAIRS: u32 = 128;
pub const TX_JUMBO_COUNT: u32 = TX_JUMBO_PAIRS * 2; // 256
pub const TX_JUMBO_FIRST: u16 = 13_056;
pub const TX_TOKEN_HOST_SW: u16 = 0x7FFE;
pub const TX_TOKEN_TERM: u16 = 0x7FFF;

pub const MSDU_PG_COUNT: u32 = 8_192;
pub const MSDU_PG_SIZE: u32 = 128;
pub const MSDU_PG_BITMAP_WORDS: u32 = MSDU_PG_COUNT / 32; // 256 words

const _: () = {
    assert!(TX_JUMBO_PAIRS == 128);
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
        let _guard = hal.lock(hw_mutex_id::RX_BUFID_ALLOC);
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
        let _guard = hal.lock(hw_mutex_id::RX_BUFID_ALLOC);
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
    pub fn free_batch_fenced_checked<H: MmioOps + CacheOps + HwMutexOps>(
        &self,
        hal: &H,
        ids: &[u16],
        invalid_drops: &mut u32,
    ) -> usize {
        if self.capacity <= 1 || ids.is_empty() {
            return 0;
        }
        let _guard = hal.lock(hw_mutex_id::RX_BUFID_FREE);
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
        let _guard = hal.lock(hw_mutex_id::RX_BUFID_FREE);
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

/// Ring-backed TX Token pool (`0..13,056` normal tokens) + isolated 4 KiB jumbo pair stack
/// (`128` even pair-head tokens `13,056, 13,058, ..., 13,310`, matching
/// `ClankerNPU/npu_wifi_bufid.c:164-165, 342-372`), HW mutexes `3` (alloc / jumbo) / `4` (free).
///
/// Normal ring layout at `ring_base`:
/// - `ring_base + 0x00`: `head` (`u32`)
/// - `ring_base + 0x04`: `tail` (`u32`)
/// - `ring_base + 0x08`: `count` (`u32`, `0..=capacity`)
/// - `ring_base + 0x0C`: `entries[capacity]` (`u16`)
///
/// Jumbo stack layout at `jumbo_stack_base` (optional; `0` disables):
/// - `jumbo_stack_base + 0x000`: `top` (`u32`, `0..=128`)
/// - `jumbo_stack_base + 0x004`: `entries[128]` (`u16`, even pair heads `13,056 + 2*i`)
/// - `jumbo_stack_base + 0x104`: `free_bitmap[4]` (`u32`, 128-bit double-free guard; bit=1 => free)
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
    pub const JUMBO_BITMAP_OFF: u32 = Self::JUMBO_ENTRIES_OFF + (TX_JUMBO_PAIRS << 1); // 0x104
    pub const JUMBO_BITMAP_WORDS: u32 = TX_JUMBO_PAIRS >> 5; // 4
    pub const JUMBO_REGION_BYTES: u32 = Self::JUMBO_BITMAP_OFF + (Self::JUMBO_BITMAP_WORDS << 2); // 0x114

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

    /// Populate the isolated 4 KiB jumbo stack with `TX_JUMBO_PAIRS` (`128`) even pair-head
    /// tokens (`13,056, 13,058, ..., 13,310`) and arm all 128 bits in `free_bitmap`,
    /// 100% aligned with `ClankerNPU/npu_wifi_bufid.c:164-165, 342-372`.
    /// Both `alloc_jumbo` and `free_jumbo` serialize on `hw_mutex_id::TX_TOKEN_ALLOC` (mutex 3).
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

    /// Returns `true` if `tok` belongs to the jumbo pair range (`13,056..13,312`).
    #[inline(always)]
    pub const fn is_jumbo(tok: u16) -> bool {
        tok >= TX_JUMBO_FIRST && (tok as u32) < TX_TOKEN_COUNT
    }

    /// Returns `true` if `tok` is a valid even 4 KiB jumbo pair head (`13,056, 13,058, ..., 13,310`).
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
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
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
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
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
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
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
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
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
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_FREE);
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

    /// Batch-free up to `ids.len()` normal TX tokens under HW mutex 4.
    /// Strictly rejects jumbo tokens (`>= TX_JUMBO_FIRST`), host SW passthrough (`0x7FFE`),
    /// terminator (`0x7FFF`), and out-of-range tokens (`>= capacity` or `>= TX_TOKEN_COUNT`).
    /// Only updates `TAIL_OFF` (never mutates `HEAD_OFF` or `COUNT_OFF`).
    #[inline(never)]
    pub fn free_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, ids: &[u16]) -> usize {
        if self.capacity <= 1 || ids.is_empty() {
            return 0;
        }
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_FREE);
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
        let _guard = hal.lock(hw_mutex_id::MSDU_PG_BITMAP);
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
        let _guard = hal.lock(hw_mutex_id::MSDU_PG_BITMAP);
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
        let _guard = hal.lock(hw_mutex_id::MSDU_PG_BITMAP);
        let addr = self.bitmap_base.wrapping_add(w << 2);
        let word = hal.read32(addr);
        if (word & mask) != 0 {
            return false;
        }
        hal.write32(addr, word | mask);
        true
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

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
    fn test_jumbo_128_pair_even_tokens_double_free_and_isolation() {
        let hal = MockHal::new();
        let pool = TxTokenPool::new(0x10_0000, 64, 0x20_0000);
        pool.init(&hal, 60);
        pool.init_jumbo(&hal);

        assert_eq!(pool.jumbo_available(&hal), TX_JUMBO_PAIRS);
        assert_eq!(TX_JUMBO_PAIRS, 128);

        // Drain all 128 pairs: strictly unique even tokens in 13056..=13310.
        let mut seen = BTreeSet::new();
        for _ in 0..TX_JUMBO_PAIRS {
            let tok = pool.alloc_jumbo(&hal).expect("expected jumbo pair head");
            assert!(TxTokenPool::is_jumbo(tok));
            assert!(TxTokenPool::is_jumbo_pair_head(tok));
            assert_eq!((tok - TX_JUMBO_FIRST) & 1, 0);
            assert!(seen.insert(tok), "duplicate jumbo token {tok}");
        }
        assert_eq!(seen.len(), 128);
        assert_eq!(*seen.first().unwrap(), TX_JUMBO_FIRST);
        assert_eq!(*seen.last().unwrap(), TX_JUMBO_FIRST + 254);
        assert_eq!(pool.jumbo_available(&hal), 0);
        assert_eq!(pool.alloc_jumbo(&hal), None);

        // Reject odd jumbo tokens, normal tokens, and OOB/sentinel tokens.
        assert!(!pool.free_jumbo(&hal, TX_JUMBO_FIRST + 1));
        assert!(!pool.free_jumbo(&hal, TX_JUMBO_FIRST + 255));
        assert!(!pool.free_jumbo(&hal, TX_JUMBO_FIRST - 1));
        assert!(!pool.free_jumbo(&hal, 0));
        assert!(!pool.free_jumbo(&hal, TX_TOKEN_COUNT as u16));
        assert!(!pool.free_jumbo(&hal, TX_TOKEN_HOST_SW));
        assert!(!pool.free_jumbo(&hal, TX_TOKEN_TERM));
        assert_eq!(pool.jumbo_available(&hal), 0);

        // Free one valid pair head, then verify double-free is strictly rejected.
        assert!(pool.free_jumbo(&hal, TX_JUMBO_FIRST));
        assert_eq!(pool.jumbo_available(&hal), 1);
        assert!(!pool.free_jumbo(&hal, TX_JUMBO_FIRST));
        assert_eq!(pool.jumbo_available(&hal), 1);

        // Return remaining 127 pairs, then verify overflow / double-free rejection.
        for tok in seen.iter().copied().skip(1) {
            assert!(pool.free_jumbo(&hal, tok));
        }
        assert_eq!(pool.jumbo_available(&hal), TX_JUMBO_PAIRS);
        assert!(!pool.free_jumbo(&hal, TX_JUMBO_FIRST + 2));

        // Normal ring free_batch strictly rejects both even and odd jumbo tokens.
        let mut popped = [0u16; 2];
        assert_eq!(pool.alloc_batch(&hal, &mut popped), 2);
        let normal_before = pool.available(&hal);
        assert_eq!(
            pool.free_batch(&hal, &[TX_JUMBO_FIRST, TX_JUMBO_FIRST + 1, TX_TOKEN_HOST_SW, TX_TOKEN_TERM]),
            0
        );
        assert_eq!(pool.available(&hal), normal_before);

        // Verify all jumbo alloc/free calls serialized on unified HW mutex 3 (TX_TOKEN_ALLOC).
        assert!(hal.locks.borrow().contains(&hw_mutex_id::TX_TOKEN_ALLOC));

        // Corrupt top stack slot with odd jumbo token: alloc_jumbo skips bad head and returns next valid pair.
        let top_slot = 0x20_0000 + TxTokenPool::JUMBO_ENTRIES_OFF + ((TX_JUMBO_PAIRS - 1) << 1);
        hal.write16(top_slot, TX_JUMBO_FIRST + 1);
        let recovered = pool.alloc_jumbo(&hal).expect("must skip corrupted head and allocate next valid pair");
        assert!(TxTokenPool::is_jumbo_pair_head(recovered));
        assert_eq!(pool.jumbo_available(&hal), TX_JUMBO_PAIRS - 2);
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
}
