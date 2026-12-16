//! BufID, TX Token, and MSDU PG page pool management (`npu_wifi_bufid.c`).
//!
//! Mirrors `ClankerNPU` exact pool capacities and hardware mutex IDs:
//! - RX BufID pool: `12,288` entries (type 138), mutexes `12` (alloc) / `13` (free)
//! - TX Token pool: `13,312` tokens (`0..13,056` normal ring + `256` jumbo stack at
//!   `13,056..13,312`), mutexes `3` (alloc) / `4` (free)
//! - MSDU PG pool: `8,192` × `128 B` pages (`256 × u32` bitmap), mutex `19`

use npu_hal_iface::{hw_mutex_id, HwMutexOps, MmioOps};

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
    assert!(TX_JUMBO_FIRST as u32 + TX_JUMBO_COUNT == TX_TOKEN_COUNT);
    assert!(MSDU_PG_BITMAP_WORDS == 256);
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

    /// Populate pool with sequential BufIDs `0..n` (`n = min(count, capacity)`).
    /// Full-capacity `init(capacity)` sets `head = 0, tail = 0, count = capacity` with
    /// zero out-of-bounds write and full usable capacity.
    pub fn init<H: MmioOps>(&self, hal: &H, count: u32) {
        if self.capacity == 0 {
            return;
        }
        let n = if count > self.capacity {
            self.capacity
        } else {
            count
        };
        let tail = if n == self.capacity { 0 } else { n };
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), 0);
        hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), tail);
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

    /// Current available BufID count.
    #[inline(always)]
    pub fn available<H: MmioOps>(&self, hal: &H) -> u32 {
        hal.read32(self.ring_base.wrapping_add(Self::COUNT_OFF))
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

    /// Batch-allocate up to `out.len()` RX BufIDs under HW mutex 12.
    pub fn alloc_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, out: &mut [u16]) -> usize {
        if self.capacity == 0 || out.is_empty() {
            return 0;
        }
        let _guard = hal.lock(hw_mutex_id::RX_BUFID_ALLOC);
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut count = hal.read32(self.ring_base.wrapping_add(Self::COUNT_OFF));
        let mut got = 0usize;
        for dst in out.iter_mut() {
            if count == 0 {
                break;
            }
            *dst = hal.read16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(head << 1),
            );
            head = self.inc_wrap(head);
            count -= 1;
            got += 1;
        }
        if got > 0 {
            hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), head);
            hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), count);
        }
        got
    }

    /// Single-threaded unlocked allocation of one RX BufID (used by Hart 0 ring init).
    #[inline]
    pub fn alloc_one_unlocked<H: MmioOps>(&self, hal: &H) -> Option<u16> {
        if self.capacity == 0 {
            return None;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let count = hal.read32(self.ring_base.wrapping_add(Self::COUNT_OFF));
        if count == 0 {
            return None;
        }
        let id = hal.read16(
            self.ring_base
                .wrapping_add(Self::ENTRIES_OFF)
                .wrapping_add(head << 1),
        );
        let next_head = self.inc_wrap(head);
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), next_head);
        hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), count - 1);
        Some(id)
    }

    /// Batch-free RX BufIDs under HW mutex 13.
    pub fn free_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, ids: &[u16]) -> usize {
        if self.capacity == 0 || ids.is_empty() {
            return 0;
        }
        let _guard = hal.lock(hw_mutex_id::RX_BUFID_FREE);
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        let mut count = hal.read32(self.ring_base.wrapping_add(Self::COUNT_OFF));
        let mut put = 0usize;
        for &id in ids.iter() {
            if count >= self.capacity {
                break;
            }
            hal.write16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(tail << 1),
                id,
            );
            tail = self.inc_wrap(tail);
            count += 1;
            put += 1;
        }
        if put > 0 {
            hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), tail);
            hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), count);
        }
        put
    }
}

/// Ring-backed TX Token pool (`0..13,056` normal tokens) + isolated jumbo stack
/// (`13,056..13,312`, `256` tokens), HW mutexes `3` (alloc) / `4` (free).
///
/// Normal ring layout at `ring_base`:
/// - `ring_base + 0x00`: `head` (`u32`)
/// - `ring_base + 0x04`: `tail` (`u32`)
/// - `ring_base + 0x08`: `count` (`u32`, `0..=capacity`)
/// - `ring_base + 0x0C`: `entries[capacity]` (`u16`)
///
/// Jumbo stack layout at `jumbo_stack_base` (optional; `0` disables):
/// - `jumbo_stack_base + 0x00`: `top` (`u32`, `0..=256`)
/// - `jumbo_stack_base + 0x04`: `entries[256]` (`u16`)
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

    #[inline(always)]
    pub const fn new(ring_base: u32, capacity: u32, jumbo_stack_base: u32) -> Self {
        Self {
            ring_base,
            capacity,
            jumbo_stack_base,
        }
    }

    /// Populate normal ring with sequential TX tokens `0..n` strictly below `TX_JUMBO_FIRST`.
    pub fn init<H: MmioOps>(&self, hal: &H, count: u32) {
        if self.capacity == 0 {
            return;
        }
        let max_normal = if self.capacity > TX_JUMBO_FIRST as u32 {
            TX_JUMBO_FIRST as u32
        } else {
            self.capacity
        };
        let n = if count > max_normal { max_normal } else { count };
        let tail = if n == self.capacity { 0 } else { n };
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), 0);
        hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), tail);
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

    /// Populate the isolated jumbo stack with tokens `13,056..13,312` (`256` entries).
    pub fn init_jumbo<H: MmioOps>(&self, hal: &H) {
        if self.jumbo_stack_base == 0 {
            return;
        }
        hal.write32(
            self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF),
            TX_JUMBO_COUNT,
        );
        let mut i = 0u32;
        while i < TX_JUMBO_COUNT {
            hal.write16(
                self.jumbo_stack_base
                    .wrapping_add(Self::JUMBO_ENTRIES_OFF)
                    .wrapping_add(i << 1),
                TX_JUMBO_FIRST.wrapping_add(i as u16),
            );
            i += 1;
        }
    }

    /// Current available normal token count.
    #[inline(always)]
    pub fn available<H: MmioOps>(&self, hal: &H) -> u32 {
        hal.read32(self.ring_base.wrapping_add(Self::COUNT_OFF))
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

    /// Allocate one jumbo token from the isolated jumbo stack under HW mutex 3.
    #[inline(always)]
    pub fn alloc_jumbo<H: MmioOps + HwMutexOps>(&self, hal: &H) -> Option<u16> {
        if self.jumbo_stack_base == 0 {
            return None;
        }
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
        let top = hal.read32(self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF));
        if top == 0 || top > TX_JUMBO_COUNT {
            return None;
        }
        let new_top = top - 1;
        let tok = hal.read16(
            self.jumbo_stack_base
                .wrapping_add(Self::JUMBO_ENTRIES_OFF)
                .wrapping_add(new_top << 1),
        );
        hal.write32(
            self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF),
            new_top,
        );
        Some(tok)
    }

    /// Free one jumbo token back to the isolated jumbo stack under HW mutex 4.
    /// Rejects any non-jumbo token or stack overflow.
    #[inline(always)]
    pub fn free_jumbo<H: MmioOps + HwMutexOps>(&self, hal: &H, tok: u16) -> bool {
        if self.jumbo_stack_base == 0 || !Self::is_jumbo(tok) {
            return false;
        }
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_FREE);
        let top = hal.read32(self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF));
        if top >= TX_JUMBO_COUNT {
            return false;
        }
        hal.write16(
            self.jumbo_stack_base
                .wrapping_add(Self::JUMBO_ENTRIES_OFF)
                .wrapping_add(top << 1),
            tok,
        );
        hal.write32(
            self.jumbo_stack_base.wrapping_add(Self::JUMBO_TOP_OFF),
            top + 1,
        );
        true
    }

    /// Batch-allocate up to `out.len()` normal TX tokens under HW mutex 3.
    #[inline(always)]
    pub fn alloc_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, out: &mut [u16]) -> usize {
        if self.capacity == 0 || out.is_empty() {
            return 0;
        }
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_ALLOC);
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let mut count = hal.read32(self.ring_base.wrapping_add(Self::COUNT_OFF));
        let mut got = 0usize;
        for dst in out.iter_mut() {
            if count == 0 {
                break;
            }
            *dst = hal.read16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(head << 1),
            );
            head = self.inc_wrap(head);
            count -= 1;
            got += 1;
        }
        if got > 0 {
            hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), head);
            hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), count);
        }
        got
    }

    /// Single-threaded unlocked allocation of one RX BufID (used by Hart 0 ring init).
    #[inline]
    pub fn alloc_one_unlocked<H: MmioOps>(&self, hal: &H) -> Option<u16> {
        if self.capacity == 0 {
            return None;
        }
        let mut head = hal.read32(self.ring_base.wrapping_add(Self::HEAD_OFF));
        if head >= self.capacity {
            head = 0;
        }
        let count = hal.read32(self.ring_base.wrapping_add(Self::COUNT_OFF));
        if count == 0 {
            return None;
        }
        let id = hal.read16(
            self.ring_base
                .wrapping_add(Self::ENTRIES_OFF)
                .wrapping_add(head << 1),
        );
        let next_head = self.inc_wrap(head);
        hal.write32(self.ring_base.wrapping_add(Self::HEAD_OFF), next_head);
        hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), count - 1);
        Some(id)
    }

    /// Batch-free up to `ids.len()` normal TX tokens under HW mutex 4.
    /// Strictly rejects jumbo tokens (`>= TX_JUMBO_FIRST`), host SW passthrough (`0x7FFE`),
    /// and terminator (`0x7FFF`) so jumbo tokens can never contaminate the normal ring.
    #[inline(always)]
    pub fn free_batch<H: MmioOps + HwMutexOps>(&self, hal: &H, ids: &[u16]) -> usize {
        if self.capacity == 0 || ids.is_empty() {
            return 0;
        }
        let _guard = hal.lock(hw_mutex_id::TX_TOKEN_FREE);
        let mut tail = hal.read32(self.ring_base.wrapping_add(Self::TAIL_OFF));
        if tail >= self.capacity {
            tail = 0;
        }
        let mut count = hal.read32(self.ring_base.wrapping_add(Self::COUNT_OFF));
        let mut put = 0usize;
        for &tok in ids.iter() {
            if tok >= TX_JUMBO_FIRST {
                continue;
            }
            if count >= self.capacity {
                break;
            }
            hal.write16(
                self.ring_base
                    .wrapping_add(Self::ENTRIES_OFF)
                    .wrapping_add(tail << 1),
                tok,
            );
            tail = self.inc_wrap(tail);
            count += 1;
            put += 1;
        }
        if put > 0 {
            hal.write32(self.ring_base.wrapping_add(Self::TAIL_OFF), tail);
            hal.write32(self.ring_base.wrapping_add(Self::COUNT_OFF), count);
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
