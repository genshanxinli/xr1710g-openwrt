//! FastTable 16 KiB CIDR/ACL & Stateless SipHash-2-4 SYN-Cookie Engine (Hart 5).
//!
//! Strictly aligned with `ClankerNPU/npu_fasttab.h`, `ClankerNPU/npu_fasttab.c`,
//! and `npu-abi-spec/src/w3.rs`:
//! - Fixed 16 KiB slab at `FASTTAB_PHYS = 0x841A7400` (uncached alias `FASTTAB_BASE = 0x441A7400`,
//!   `FASTTAB_SIZE = 0x4000`):
//!   - `+0x0000..+0x0100` (256 B): `ft_hdr` (`magic = 0x4654_3100`, `version = 1`, `flags`,
//!     dynamic v4/v6 layout, prefix-length tables, `key_cur`/`key_prev`/`key_gen`, `counters[24]`)
//!   - `+0x0100..+0x4000` (16,128 B): 4-way IPv4 (`8 B` slot) + 4-way IPv6 (`20 B` slot) slab
//!     (default `cap_kb = 16, v4_pct = 60` => `v4_buckets = 302`, `v6_buckets = 80`)
//! - 64-byte command block (`ft_cmd`) strictly confined to the dedicated host command window
//!   `FT_CMD_WIN_BASE..FT_CMD_WIN_END` (`0x8414_0000..0x8418_0000`, 64-byte aligned), accessed
//!   via uncached DRAM alias `(phys & 0x3FFF_FFFF) | 0x4000_0000` (never `0xFC2` cache ops).
//! - MIB handshake:
//!   - `MIB17` (`NPU_MIB_FT_CAP`): `0x4654_0110` (`(0x4654 << 16) | (1 << 8) | 16`)
//!   - `MIB18` (`NPU_MIB_FT_CMD_PHYS`): host physical command block address
//!   - `MIB19` (`NPU_MIB_FT_DOORBELL`): non-zero host sequence number
//!   - `MIB20` (`NPU_MIB_FT_ACK`): raw `seq`, written strictly LAST after slab + cmd store +
//!     header sync + MIB28/29 sync + `fence_rw()`
//!   - `MIB28` (`NPU_MIB_FT_STATE`): `(generation << 8) | (flags & 0xFF)`
//!   - `MIB29` (`NPU_MIB_FT_COUNTERS`): `((drops & 0xFFFF) << 16) | (hits & 0xFFFF)`
//! - Strictly `#![no_std]`, `#![forbid(unsafe_code)]`, zero panics, zero heap.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const FT_HDR_MAGIC: u32 = 0x4654_3100; // "FT1\0" (ClankerNPU FT_MAGIC)
pub const FT_CAP_MAGIC_HI: u32 = 0x4654; // "FT"
pub const FT_CAP_VERSION: u32 = 1;
pub const FT_CAP_KB: u32 = 16;
pub const FT_CAP_MAGIC: u32 = (FT_CAP_MAGIC_HI << 16) | (FT_CAP_VERSION << 8) | (FT_CAP_KB & 0xFF);
pub const FT_CMD_MAGIC: u32 = 0x4654_4331; // "FTC1"
pub const FT_VERSION: u16 = 1;
pub const FT_CMD_BYTES: u32 = 64;
pub const FT_DEFAULT_V4_PCT: u32 = 60;
pub const FT_DEFAULT_SEED: u32 = 0x9E37_79B9;

/// Dedicated host-shared 64 B command window (`0x8414_0000..0x8418_0000`).
/// Excludes NPU firmware/stacks (`0x8400_0000..0x8404_0000`), DP Arena (`0x8404_0000..0x8414_0000`),
/// and NPU private control pages/BSS (`0x8418_0000..0x8420_0000`).
pub const FT_CMD_WIN_BASE: u32 = 0x8414_0000;
pub const FT_CMD_WIN_END: u32 = 0x8418_0000;

pub const FT_HDR_BYTES: u32 = 0x0100; // 256 B
pub const FT_SLAB_BYTES: usize = (regs::FASTTAB_SIZE - FT_HDR_BYTES) as usize; // 16,128 B
pub const FT_WAYS: usize = 4;
pub const FT_V4_SLOT_SIZE: u32 = 8;
pub const FT_V6_SLOT_SIZE: u32 = 20;
pub const FT_V4_BUCKET_BYTES: u32 = FT_V4_SLOT_SIZE * (FT_WAYS as u32); // 32 B
pub const FT_V6_BUCKET_BYTES: u32 = FT_V6_SLOT_SIZE * (FT_WAYS as u32); // 80 B
pub const FT_DEFAULT_V4_BUCKETS: u32 = 302;
pub const FT_DEFAULT_V6_BUCKETS: u32 = 80;
pub const FT_MAX_V4_LENS: usize = 8;
pub const FT_MAX_V6_LENS: usize = 4;
pub const FT_DOMAINS: usize = 3;
pub const FT_NCOUNTERS: usize = 24;

pub const FT_DOM_DIRECT: u32 = 0;
pub const FT_DOM_ACL_SRC: u32 = 1;
pub const FT_DOM_ACL_DST: u32 = 2;

pub const FT_F_ENABLED: u16 = 1 << 0;
pub const FT_F_COOKIE_GATE: u16 = 1 << 1;
pub const FT_F_KEYS_VALID: u16 = 1 << 2;
pub const FT_F_DIRECT_OK: u16 = 1 << 3;

pub const FT_META_VALID: u16 = 1 << 10;

pub const FT_C_V4_ENTRIES: usize = 0;
pub const FT_C_V6_ENTRIES: usize = 1;
pub const FT_C_INSERTS: usize = 2;
pub const FT_C_DELETES: usize = 3;
pub const FT_C_FLUSHES: usize = 4;
pub const FT_C_LOOKUPS: usize = 5;
pub const FT_C_HITS: usize = 6;
pub const FT_C_DROPS: usize = 7;
pub const FT_C_DIRECT: usize = 8;
pub const FT_C_MISSES: usize = 9;
pub const FT_C_DISABLED: usize = 10;
pub const FT_C_BUCKET_FULL: usize = 11;
pub const FT_C_BADPKT: usize = 12;
pub const FT_C_COOKIE_OK: usize = 13;
pub const FT_C_COOKIE_BAD: usize = 14;
pub const FT_C_CMDS: usize = 15;
pub const FT_C_CMD_ERR: usize = 16;
pub const FT_C_KEY_ROT: usize = 17;
pub const FT_C_LEN_FULL: usize = 18;
pub const FT_C_COLLISIONS: usize = 19;
pub const FT_C_EGRESS_BUSY: usize = 20;
pub const FT_C_EGRESS_DROP: usize = 21;
pub const FT_C_POLL_PKTS: usize = 22;
pub const FT_C_HOST: usize = 23;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum FastTabAction {
    Host = 0,
    Direct = 1,
    Drop = 2,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[repr(u16)]
pub enum FastTabOp {
    GetInfo = 1,
    Insert = 2,
    Delete = 3,
    Flush = 4,
    SetEnabled = 5,
    SetLayout = 6,
    SetKey = 7,
    SetCookieGate = 8,
    GetStats = 9,
    Lookup = 10,
    PruneLens = 11,
    SetDirect = 12,
}

impl FastTabOp {
    #[inline]
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            1 => Some(Self::GetInfo),
            2 => Some(Self::Insert),
            3 => Some(Self::Delete),
            4 => Some(Self::Flush),
            5 => Some(Self::SetEnabled),
            6 => Some(Self::SetLayout),
            7 => Some(Self::SetKey),
            8 => Some(Self::SetCookieGate),
            9 => Some(Self::GetStats),
            10 => Some(Self::Lookup),
            11 => Some(Self::PruneLens),
            12 => Some(Self::SetDirect),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[repr(i32)]
pub enum FastTabError {
    BadArg = 1,
    NoSpc = 2,
    NotFound = 3,
    Busy = 4,
    Disabled = 5,
    Unsup = 6,
    Io = 7,
}

impl FastTabError {
    #[inline]
    pub const fn to_wire_status(self) -> u32 {
        (-(self as i32)) as u32
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct FastTabCmd {
    pub magic: u32,
    pub version: u16,
    pub opcode: u16,
    pub seq: u32,
    pub status: u32,
    pub result: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub arg2: u32,
    pub addr: [u32; 4],
    pub key: [u8; 16],
}

impl FastTabCmd {
    pub const fn zeroed() -> Self {
        Self {
            magic: 0,
            version: 0,
            opcode: 0,
            seq: 0,
            status: 0,
            result: 0,
            arg0: 0,
            arg1: 0,
            arg2: 0,
            addr: [0; 4],
            key: [0; 16],
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct SynTuple {
    pub family: u8,
    pub src: [u8; 16],
    pub dst: [u8; 16],
    pub sport: u16,
    pub dport: u16,
}

/// Validates host command physical address: 64-byte aligned and strictly inside
/// `FT_CMD_WIN_BASE..FT_CMD_WIN_END` (`0x8414_0000..0x8418_0000`) with room for 64 bytes.
#[inline]
pub const fn cmd_phys_ok(phys: u32) -> bool {
    phys != 0
        && (phys & (FT_CMD_BYTES - 1)) == 0
        && phys >= FT_CMD_WIN_BASE
        && phys <= (FT_CMD_WIN_END - FT_CMD_BYTES)
}

/// Maps a validated host physical DRAM address to the NPU uncached DRAM alias (`0x44xx_xxxx`).
#[inline]
pub const fn cmd_uncached_addr(phys: u32) -> u32 {
    (phys & 0x3FFF_FFFF) | regs::NPU_ADDR_MASK
}

#[inline]
fn sipround(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13);
    *v1 ^= *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16);
    *v3 ^= *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21);
    *v3 ^= *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17);
    *v1 ^= *v2;
    *v2 = v2.rotate_left(32);
}

#[inline]
fn rd64le_at(p: &[u8], off: usize) -> u64 {
    let mut v = 0u64;
    let mut i = 0usize;
    while i < 8 {
        if let Some(&b) = p.get(off.saturating_add(i)) {
            v |= (b as u64) << (i * 8);
        }
        i += 1;
    }
    v
}

/// Exact ClankerNPU `ft_siphash24` over byte slice with 16-byte LE key.
pub fn siphash24_bytes(key: &[u8; 16], data: &[u8]) -> u64 {
    let k0 = u64::from_le_bytes([
        key[0], key[1], key[2], key[3], key[4], key[5], key[6], key[7],
    ]);
    let k1 = u64::from_le_bytes([
        key[8], key[9], key[10], key[11], key[12], key[13], key[14], key[15],
    ]);
    let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
    let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;

    let mut b = ((data.len() & 0xFF) as u64) << 56;
    let mut off = 0usize;
    while data.len().saturating_sub(off) >= 8 {
        let m = rd64le_at(data, off);
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
        off += 8;
    }
    let rem = data.len().saturating_sub(off);
    let mut i = 0usize;
    while i < rem {
        if let Some(&byte) = data.get(off.saturating_add(i)) {
            b |= (byte as u64) << (i * 8);
        }
        i += 1;
    }

    v3 ^= b;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;

    v2 ^= 0xFF;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);

    v0 ^ v1 ^ v2 ^ v3
}

/// Exact ClankerNPU `ft_syn_cookie` (`"XR17SC01" || family || src || dst || sport || dport`).
pub fn syn_cookie(key: &[u8; 16], t: &SynTuple) -> u32 {
    let alen = match t.family {
        4 => 4usize,
        6 => 16usize,
        _ => return 0,
    };
    let mut msg = [0u8; 48];
    let tag = b"XR17SC01";
    for (d, &s) in msg.iter_mut().zip(tag.iter()) {
        *d = s;
    }
    msg[8] = t.family;
    let mut i = 0usize;
    while i < alen {
        if let (Some(d), Some(&s)) = (msg.get_mut(12 + i), t.src.get(i)) {
            *d = s;
        }
        if let (Some(d), Some(&s)) = (msg.get_mut(12 + alen + i), t.dst.get(i)) {
            *d = s;
        }
        i += 1;
    }
    let port_off = 12 + 2 * alen;
    if let Some(d) = msg.get_mut(port_off) {
        *d = (t.sport >> 8) as u8;
    }
    if let Some(d) = msg.get_mut(port_off + 1) {
        *d = t.sport as u8;
    }
    if let Some(d) = msg.get_mut(port_off + 2) {
        *d = (t.dport >> 8) as u8;
    }
    if let Some(d) = msg.get_mut(port_off + 3) {
        *d = t.dport as u8;
    }
    let total = 16 + 2 * alen;
    match msg.get(..total) {
        Some(slice) => siphash24_bytes(key, slice) as u32,
        None => 0,
    }
}

#[inline]
const fn ct_eq32(a: u32, b: u32) -> bool {
    let mut x = a ^ b;
    x |= 0u32.wrapping_sub(x);
    (1u32 ^ (x >> 31)) != 0
}

#[inline]
const fn ft_mix32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    x
}

#[inline]
const fn ft_bucket(hash: u32, buckets: u32) -> u32 {
    (((hash as u64) * (buckets as u64)) >> 32) as u32
}

#[inline]
fn ft_mask(family: u32, addr: &[u32; 4], plen: u32) -> [u32; 4] {
    let mut out = [0u32; 4];
    let words = if family == 4 { 1 } else { 4 };
    let mut i = 0usize;
    while i < words {
        let word_bit = (i as u32) * 32;
        let bits = if plen > word_bit { plen - word_bit } else { 0 };
        if let (Some(o), Some(&a)) = (out.get_mut(i), addr.get(i)) {
            if bits >= 32 {
                *o = a;
            } else if bits > 0 {
                *o = a & (!0u32 << (32 - bits));
            }
        }
        i += 1;
    }
    out
}

#[inline]
fn ft_len_find(arr: &[u8], n: u8, plen: u32) -> Option<usize> {
    let lim = (n as usize).min(arr.len());
    let mut i = 0usize;
    while i < lim {
        if let Some(&v) = arr.get(i) {
            if v as u32 == plen {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[inline]
const fn pack_meta(dom: u32, plen: u32) -> u16 {
    FT_META_VALID | (((dom & 3) as u16) << 8) | ((plen & 0xFF) as u16)
}

#[inline]
const fn pack_u32_le(b0: u8, b1: u8, b2: u8, b3: u8) -> u32 {
    u32::from_le_bytes([b0, b1, b2, b3])
}

/// Data SRAM 512-bucket hot hash head table size (aligned 1:1 with `sram_hot::SRAM_HOT_FASTTAB_HEADS`).
pub const FASTTAB_SRAM_HOT_HEADS: usize = 512;
/// Sentinel value for an empty bucket in `.sram_hot::fasttab_hash_heads` (`0xFFFF`).
pub const FASTTAB_SRAM_HOT_EMPTY: u16 = 0xFFFF;

/// Branchless, division-free O(1) index into the 512-bucket Data SRAM hot hash heads.
#[inline(always)]
pub const fn sram_hot_bucket_index(hash: u32) -> usize {
    (hash as usize) & (FASTTAB_SRAM_HOT_HEADS - 1)
}

/// Update one bucket head in `.sram_hot::fasttab_hash_heads[512]` (`W3-M3`).
#[inline(always)]
pub fn record_bucket_head(heads: &mut [u16; FASTTAB_SRAM_HOT_HEADS], bucket: usize, head: u16) {
    if let Some(cell) = heads.get_mut(bucket & (FASTTAB_SRAM_HOT_HEADS - 1)) {
        *cell = head;
    }
}

/// Pure division-free pressure score helper (`0..=100`) over windowed counter deltas.
#[inline(always)]
const fn compute_pressure_score(
    enabled: bool,
    drops: u32,
    bucket_full: u32,
    egress_busy: u32,
    egress_drop: u32,
) -> u8 {
    // ACL-table counters (`drops`, `bucket_full`) are gated by `FT_F_ENABLED`;
    // real live Wi-Fi / egress backpressure telemetry (`egress_busy`, `egress_drop`)
    // is always active even at cold boot before host enables ACL rules (`W3-M4`).
    let drop_term = if !enabled {
        0
    } else if drops > 20 {
        20
    } else {
        drops
    };
    let full_term = if !enabled {
        0
    } else {
        (if bucket_full > 8 { 8 } else { bucket_full }) << 2
    };
    let busy_term = (if egress_busy > 16 { 16 } else { egress_busy }) << 1;
    let edrop_term = (if egress_drop > 8 { 8 } else { egress_drop }) << 2;
    let total = drop_term
        .saturating_add(full_term)
        .saturating_add(busy_term)
        .saturating_add(edrop_term);
    if total > 100 {
        100
    } else {
        total as u8
    }
}

/// Pure read-only, lockless congestion pressure snapshot exported from Hart 5 `FastTable`
/// to `EmlsrLinkScorer` (zero division, zero heap, zero `HW_MUTEX`).
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct FastTabPressureSnapshot {
    pub generation: u32,
    pub active_entries: u32,
    pub drops: u32,
    pub bucket_full: u32,
    pub collisions: u32,
    pub egress_busy: u32,
    pub egress_drop: u32,
    /// Bounded congestion pressure score in `0..=100`.
    pub pressure_score: u8,
}

/// Hart 5 FastTable 16 KiB CIDR/ACL + SYN-Cookie engine.
/// Fits strictly within 16 KiB (`size_of::<FastTable>() <= 0x4000`).
pub struct FastTable {
    flags: u16,
    v4_pct: u8,
    _pad0: u8,
    cap_bytes: u32,
    v4_off: u32,
    v4_buckets: u32,
    v4_slots: u32,
    v6_off: u32,
    v6_buckets: u32,
    v6_slots: u32,
    seed: u32,
    generation: u32,
    key_gen: u32,
    last_seq: u32,
    v4_lens: [[u8; FT_MAX_V4_LENS]; FT_DOMAINS],
    v4_n: [u8; FT_DOMAINS],
    v6_lens: [[u8; FT_MAX_V6_LENS]; FT_DOMAINS],
    v6_n: [u8; FT_DOMAINS],
    key_cur: [u8; 16],
    key_prev: [u8; 16],
    counters: [u32; FT_NCOUNTERS],
    pressure_snap_drops: u32,
    pressure_snap_bucket_full: u32,
    pressure_snap_egress_busy: u32,
    pressure_snap_egress_drop: u32,
    slab: [u8; FT_SLAB_BYTES],
}

// Compile-time proofs matching `ClankerNPU/npu_fasttab.c:28-58`.
const _: () = {
    assert!(FT_HDR_BYTES == 0x0100);
    assert!(FT_CAP_KB * 1024 == regs::FASTTAB_SIZE);
    assert!(FT_V4_BUCKET_BYTES == 32);
    assert!(FT_V6_BUCKET_BYTES == 80);
    assert!(
        ((FT_CAP_KB * 1024 - FT_HDR_BYTES) * FT_DEFAULT_V4_PCT / 100) / FT_V4_BUCKET_BYTES
            == FT_DEFAULT_V4_BUCKETS
    );
    assert!(
        (FT_CAP_KB * 1024
            - FT_HDR_BYTES
            - FT_DEFAULT_V4_BUCKETS * FT_V4_BUCKET_BYTES)
            / FT_V6_BUCKET_BYTES
            == FT_DEFAULT_V6_BUCKETS
    );
    assert!(core::mem::size_of::<FastTable>() <= regs::FASTTAB_SIZE as usize);
    assert!(FASTTAB_SRAM_HOT_HEADS == 512);
    assert!(FASTTAB_SRAM_HOT_HEADS.is_power_of_two());
};

impl FastTable {
    pub const fn new() -> Self {
        let usable = regs::FASTTAB_SIZE - FT_HDR_BYTES;
        let v4_bytes = ((usable * FT_DEFAULT_V4_PCT / 100) / FT_V4_BUCKET_BYTES) * FT_V4_BUCKET_BYTES;
        let v6_bytes = ((usable - v4_bytes) / FT_V6_BUCKET_BYTES) * FT_V6_BUCKET_BYTES;
        let v4_buckets = v4_bytes / FT_V4_BUCKET_BYTES;
        let v6_buckets = v6_bytes / FT_V6_BUCKET_BYTES;
        Self {
            flags: 0,
            v4_pct: FT_DEFAULT_V4_PCT as u8,
            _pad0: 0,
            cap_bytes: regs::FASTTAB_SIZE,
            v4_off: FT_HDR_BYTES,
            v4_buckets,
            v4_slots: v4_buckets * (FT_WAYS as u32),
            v6_off: FT_HDR_BYTES + v4_bytes,
            v6_buckets,
            v6_slots: v6_buckets * (FT_WAYS as u32),
            seed: FT_DEFAULT_SEED,
            generation: 1,
            key_gen: 0,
            last_seq: 0,
            v4_lens: [[0; FT_MAX_V4_LENS]; FT_DOMAINS],
            v4_n: [0; FT_DOMAINS],
            v6_lens: [[0; FT_MAX_V6_LENS]; FT_DOMAINS],
            v6_n: [0; FT_DOMAINS],
            key_cur: [0; 16],
            key_prev: [0; 16],
            counters: [0; FT_NCOUNTERS],
            pressure_snap_drops: 0,
            pressure_snap_bucket_full: 0,
            pressure_snap_egress_busy: 0,
            pressure_snap_egress_drop: 0,
            slab: [0; FT_SLAB_BYTES],
        }
    }

    #[inline]
    pub const fn flags(&self) -> u16 {
        self.flags
    }

    #[inline]
    pub const fn generation(&self) -> u32 {
        self.generation
    }

    #[inline]
    pub const fn v4_buckets(&self) -> u32 {
        self.v4_buckets
    }

    #[inline]
    pub const fn v6_buckets(&self) -> u32 {
        self.v6_buckets
    }

    #[inline]
    pub const fn counter(&self, idx: usize) -> u32 {
        if idx < FT_NCOUNTERS {
            self.counters[idx]
        } else {
            0
        }
    }

    /// Record `count` egress backpressure busy events (`W3-M4`).
    #[inline(always)]
    pub fn record_egress_busy_n(&mut self, count: u32) {
        self.counters[FT_C_EGRESS_BUSY] = self.counters[FT_C_EGRESS_BUSY].wrapping_add(count);
    }

    /// Record an egress backpressure busy event (`W3-M4`).
    #[inline(always)]
    pub fn record_egress_busy(&mut self) {
        self.record_egress_busy_n(1);
    }

    /// Record `count` egress backpressure drop events (`W3-M4`).
    #[inline(always)]
    pub fn record_egress_drop_n(&mut self, count: u32) {
        self.counters[FT_C_EGRESS_DROP] = self.counters[FT_C_EGRESS_DROP].wrapping_add(count);
    }

    /// Record an egress backpressure drop event (`W3-M4`).
    #[inline(always)]
    pub fn record_egress_drop(&mut self) {
        self.record_egress_drop_n(1);
    }

    /// Ingest real dataplane egress backpressure & drop deltas into FastTable pressure counters (`W3-M4`).
    /// Updates `FT_C_EGRESS_BUSY` and `FT_C_EGRESS_DROP` directly from live SRAM dataplane stats
    /// without requiring host `FT_OP_LOOKUP`. `FT_C_DROPS` stays reserved for `FT_F_ENABLED`-gated
    /// ACL-table drops so live egress drops are never double-counted.
    #[inline(always)]
    pub fn ingest_egress_telemetry_deltas(&mut self, d_busy: u32, d_drop: u32) {
        if d_busy != 0 {
            self.record_egress_busy_n(d_busy);
        }
        if d_drop != 0 {
            self.record_egress_drop_n(d_drop);
        }
    }

    /// Read-only windowed congestion pressure score (`0..=100`) over unconsumed deltas (`W3-M4`).
    /// Does not advance the window baselines.
    #[inline]
    pub fn peek_emlsr_pressure_hint(&self) -> u8 {
        let enabled = (self.flags & FT_F_ENABLED) != 0;
        let d_drops = self.counters[FT_C_DROPS].wrapping_sub(self.pressure_snap_drops);
        let d_full = self.counters[FT_C_BUCKET_FULL].wrapping_sub(self.pressure_snap_bucket_full);
        let d_busy = self.counters[FT_C_EGRESS_BUSY].wrapping_sub(self.pressure_snap_egress_busy);
        let d_edrop = self.counters[FT_C_EGRESS_DROP].wrapping_sub(self.pressure_snap_egress_drop);
        compute_pressure_score(enabled, d_drops, d_full, d_busy, d_edrop)
    }

    /// Consume the current congestion pressure window (`0..=100`) and advance all baselines (`W3-M4`).
    /// Once congestion stops, subsequent calls naturally return `0`, allowing `EmlsrLinkScorer`
    /// to transition from `RecommendReroute` back to `ClearReroute`.
    #[inline]
    pub fn take_emlsr_pressure_hint(&mut self) -> u8 {
        let score = self.peek_emlsr_pressure_hint();
        self.pressure_snap_drops = self.counters[FT_C_DROPS];
        self.pressure_snap_bucket_full = self.counters[FT_C_BUCKET_FULL];
        self.pressure_snap_egress_busy = self.counters[FT_C_EGRESS_BUSY];
        self.pressure_snap_egress_drop = self.counters[FT_C_EGRESS_DROP];
        score
    }

    /// Pure read-only, division-free, lockless congestion pressure snapshot for `EmlsrLinkScorer`.
    ///
    /// Reports cumulative counter values alongside the windowed `pressure_score` (`0..=100`).
    #[inline]
    pub fn emlsr_pressure_hint(&self) -> FastTabPressureSnapshot {
        let active_entries =
            self.counters[FT_C_V4_ENTRIES].saturating_add(self.counters[FT_C_V6_ENTRIES]);
        let drops = self.counters[FT_C_DROPS];
        let bucket_full = self.counters[FT_C_BUCKET_FULL];
        let collisions = self.counters[FT_C_COLLISIONS];
        let egress_busy = self.counters[FT_C_EGRESS_BUSY];
        let egress_drop = self.counters[FT_C_EGRESS_DROP];
        let pressure_score = self.peek_emlsr_pressure_hint();

        FastTabPressureSnapshot {
            generation: self.generation,
            active_entries,
            drops,
            bucket_full,
            collisions,
            egress_busy,
            egress_drop,
            pressure_score,
        }
    }

    #[inline]
    fn hash(&self, dom: u32, family: u32, plen: u32, net: &[u32; 4]) -> u32 {
        let mut h = ft_mix32(self.seed ^ ((dom << 24) | (family << 16) | plen));
        let n = if family == 4 { 1 } else { 4 };
        let mut i = 0usize;
        while i < n {
            if let Some(&w) = net.get(i) {
                h = ft_mix32(h ^ w);
            }
            i += 1;
        }
        h
    }

    #[inline]
    fn slab_read_u32(&self, slab_off: usize) -> u32 {
        let Some(s) = self.slab.get(slab_off..slab_off.saturating_add(4)) else {
            return 0;
        };
        let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) =
            (s.first(), s.get(1), s.get(2), s.get(3))
        else {
            return 0;
        };
        u32::from_le_bytes([b0, b1, b2, b3])
    }

    #[inline]
    fn slab_read_u16(&self, slab_off: usize) -> u16 {
        let Some(s) = self.slab.get(slab_off..slab_off.saturating_add(2)) else {
            return 0;
        };
        let (Some(&b0), Some(&b1)) = (s.first(), s.get(1)) else {
            return 0;
        };
        u16::from_le_bytes([b0, b1])
    }

    #[inline]
    fn slab_write_u32(&mut self, slab_off: usize, val: u32) {
        if let Some(dst) = self.slab.get_mut(slab_off..slab_off.saturating_add(4)) {
            let b = val.to_le_bytes();
            for (d, &s) in dst.iter_mut().zip(b.iter()) {
                *d = s;
            }
        }
    }

    #[inline]
    fn slab_write_u16(&mut self, slab_off: usize, val: u16) {
        if let Some(dst) = self.slab.get_mut(slab_off..slab_off.saturating_add(2)) {
            let b = val.to_le_bytes();
            for (d, &s) in dst.iter_mut().zip(b.iter()) {
                *d = s;
            }
        }
    }

    #[inline]
    fn slot_slab_off(&self, family: u32, bucket: u32, way: u32) -> usize {
        let (base_off, bs, ss) = if family == 4 {
            (self.v4_off, FT_V4_BUCKET_BYTES, FT_V4_SLOT_SIZE)
        } else {
            (self.v6_off, FT_V6_BUCKET_BYTES, FT_V6_SLOT_SIZE)
        };
        let win_off = base_off.saturating_add(bucket.saturating_mul(bs)).saturating_add(way.saturating_mul(ss));
        win_off.saturating_sub(FT_HDR_BYTES) as usize
    }

    fn apply_layout(&mut self, cap_kb: u32, v4_pct: u32) -> Result<(), FastTabError> {
        if cap_kb != FT_CAP_KB || !(25..=75).contains(&v4_pct) {
            return Err(FastTabError::BadArg);
        }
        let cap = cap_kb * 1024;
        let usable = cap - FT_HDR_BYTES;
        let v4_bytes = ((usable * v4_pct / 100) / FT_V4_BUCKET_BYTES) * FT_V4_BUCKET_BYTES;
        if v4_bytes < 16 * FT_V4_BUCKET_BYTES {
            return Err(FastTabError::BadArg);
        }
        let v6_bytes = ((usable - v4_bytes) / FT_V6_BUCKET_BYTES) * FT_V6_BUCKET_BYTES;
        if v6_bytes < 16 * FT_V6_BUCKET_BYTES {
            return Err(FastTabError::BadArg);
        }
        self.cap_bytes = cap;
        self.v4_pct = v4_pct as u8;
        self.v4_off = FT_HDR_BYTES;
        self.v4_buckets = v4_bytes / FT_V4_BUCKET_BYTES;
        self.v4_slots = self.v4_buckets * (FT_WAYS as u32);
        self.v6_off = FT_HDR_BYTES + v4_bytes;
        self.v6_buckets = v6_bytes / FT_V6_BUCKET_BYTES;
        self.v6_slots = self.v6_buckets * (FT_WAYS as u32);
        Ok(())
    }

    fn clear_tables(&mut self) {
        self.slab.fill(0);
        self.v4_lens = [[0; FT_MAX_V4_LENS]; FT_DOMAINS];
        self.v4_n = [0; FT_DOMAINS];
        self.v6_lens = [[0; FT_MAX_V6_LENS]; FT_DOMAINS];
        self.v6_n = [0; FT_DOMAINS];
        self.counters[FT_C_V4_ENTRIES] = 0;
        self.counters[FT_C_V6_ENTRIES] = 0;
        // W3-M4: reset congestion pressure counters & window baselines on full clear / flush(0).
        self.counters[FT_C_DROPS] = 0;
        self.counters[FT_C_BUCKET_FULL] = 0;
        self.counters[FT_C_EGRESS_BUSY] = 0;
        self.counters[FT_C_EGRESS_DROP] = 0;
        self.pressure_snap_drops = 0;
        self.pressure_snap_bucket_full = 0;
        self.pressure_snap_egress_busy = 0;
        self.pressure_snap_egress_drop = 0;
    }

    /// Synchronize `.sram_hot::fasttab_hash_heads[512]` with all currently populated IPv4/IPv6
    /// buckets (`W3-M3`). Empty buckets hold `FASTTAB_SRAM_HOT_EMPTY` (`0xFFFF`), enabling O(1)
    /// empty-bucket short-circuiting in `lookup_with_hot_heads`.
    pub fn sync_sram_hot_heads(&self, heads: &mut [u16; FASTTAB_SRAM_HOT_HEADS]) {
        heads.fill(FASTTAB_SRAM_HOT_EMPTY);

        let mut i = 0u32;
        while i < self.v4_slots {
            let off = (self.v4_off - FT_HDR_BYTES + i * FT_V4_SLOT_SIZE) as usize;
            let meta = self.slab_read_u16(off + 4);
            if (meta & FT_META_VALID) != 0 {
                let dom = ((meta >> 8) & 3) as u32;
                let plen = (meta & 0xFF) as u32;
                let net = [self.slab_read_u32(off), 0, 0, 0];
                let h = self.hash(dom, 4, plen, &net);
                let idx = sram_hot_bucket_index(h);
                if heads[idx] == FASTTAB_SRAM_HOT_EMPTY {
                    record_bucket_head(heads, idx, (i & 0x7FFF) as u16);
                }
            }
            i += 1;
        }

        let mut j = 0u32;
        while j < self.v6_slots {
            let off = (self.v6_off - FT_HDR_BYTES + j * FT_V6_SLOT_SIZE) as usize;
            let meta = self.slab_read_u16(off + 16);
            if (meta & FT_META_VALID) != 0 {
                let dom = ((meta >> 8) & 3) as u32;
                let plen = (meta & 0xFF) as u32;
                let net = [
                    self.slab_read_u32(off),
                    self.slab_read_u32(off + 4),
                    self.slab_read_u32(off + 8),
                    self.slab_read_u32(off + 12),
                ];
                let h = self.hash(dom, 6, plen, &net);
                let idx = sram_hot_bucket_index(h);
                if heads[idx] == FASTTAB_SRAM_HOT_EMPTY {
                    record_bucket_head(heads, idx, ((j & 0x7FFF) as u16) | 0x8000);
                }
            }
            j += 1;
        }
    }

    /// Data-SRAM accelerated CIDR lookup using `.sram_hot::fasttab_hash_heads[512]` (`W3-M3`).
    /// Short-circuits empty buckets in O(1) without touching the 16 KiB uncached DRAM slab.
    pub fn lookup_with_hot_heads(
        &self,
        dom: u32,
        family: u32,
        addr: &[u32; 4],
        heads: &[u16; FASTTAB_SRAM_HOT_HEADS],
    ) -> Option<u32> {
        if (dom as usize) >= FT_DOMAINS || (family != 4 && family != 6) {
            return None;
        }
        let d = dom as usize;
        let (n, buckets) = if family == 4 {
            ((*self.v4_n.get(d)?) as usize, self.v4_buckets)
        } else {
            ((*self.v6_n.get(d)?) as usize, self.v6_buckets)
        };
        let mut i = 0usize;
        while i < n {
            let plen = if family == 4 {
                (*self.v4_lens.get(d)?.get(i)?) as u32
            } else {
                (*self.v6_lens.get(d)?.get(i)?) as u32
            };
            let net = ft_mask(family, addr, plen);
            let hash = self.hash(dom, family, plen, &net);
            if heads[sram_hot_bucket_index(hash)] == FASTTAB_SRAM_HOT_EMPTY {
                i += 1;
                continue;
            }
            let bkt = ft_bucket(hash, buckets);
            let mut way = 0u32;
            while way < FT_WAYS as u32 {
                let off = self.slot_slab_off(family, bkt, way);
                if family == 4 {
                    let meta = self.slab_read_u16(off + 4);
                    if (meta & FT_META_VALID) != 0
                        && (meta & 0xFF) as u32 == plen
                        && ((meta >> 8) & 3) as u32 == dom
                        && self.slab_read_u32(off) == net[0]
                    {
                        return Some(plen);
                    }
                } else {
                    let meta = self.slab_read_u16(off + 16);
                    if (meta & FT_META_VALID) != 0
                        && (meta & 0xFF) as u32 == plen
                        && ((meta >> 8) & 3) as u32 == dom
                        && self.slab_read_u32(off) == net[0]
                        && self.slab_read_u32(off + 4) == net[1]
                        && self.slab_read_u32(off + 8) == net[2]
                        && self.slab_read_u32(off + 12) == net[3]
                    {
                        return Some(plen);
                    }
                }
                way += 1;
            }
            i += 1;
        }
        None
    }

    fn len_ensure(&mut self, dom: usize, family: u32, plen: u32) -> Result<(), FastTabError> {
        if family == 4 {
            let (Some(lens), Some(n_ref)) = (self.v4_lens.get_mut(dom), self.v4_n.get_mut(dom)) else {
                return Err(FastTabError::BadArg);
            };
            if ft_len_find(lens, *n_ref, plen).is_some() {
                return Ok(());
            }
            if (*n_ref as usize) >= FT_MAX_V4_LENS {
                self.counters[FT_C_LEN_FULL] = self.counters[FT_C_LEN_FULL].wrapping_add(1);
                return Err(FastTabError::NoSpc);
            }
            let mut k = *n_ref as usize;
            while k > 0 {
                let prev = match lens.get(k - 1) {
                    Some(&v) => v,
                    None => break,
                };
                if (prev as u32) >= plen {
                    break;
                }
                if let Some(dst) = lens.get_mut(k) {
                    *dst = prev;
                }
                k -= 1;
            }
            if let Some(dst) = lens.get_mut(k) {
                *dst = plen as u8;
            }
            *n_ref = n_ref.saturating_add(1);
        } else {
            let (Some(lens), Some(n_ref)) = (self.v6_lens.get_mut(dom), self.v6_n.get_mut(dom)) else {
                return Err(FastTabError::BadArg);
            };
            if ft_len_find(lens, *n_ref, plen).is_some() {
                return Ok(());
            }
            if (*n_ref as usize) >= FT_MAX_V6_LENS {
                self.counters[FT_C_LEN_FULL] = self.counters[FT_C_LEN_FULL].wrapping_add(1);
                return Err(FastTabError::NoSpc);
            }
            let mut k = *n_ref as usize;
            while k > 0 {
                let prev = match lens.get(k - 1) {
                    Some(&v) => v,
                    None => break,
                };
                if (prev as u32) >= plen {
                    break;
                }
                if let Some(dst) = lens.get_mut(k) {
                    *dst = prev;
                }
                k -= 1;
            }
            if let Some(dst) = lens.get_mut(k) {
                *dst = plen as u8;
            }
            *n_ref = n_ref.saturating_add(1);
        }
        Ok(())
    }

    /// Insert a CIDR entry into `dom` (`0..=2`), `family` (`4` or `6`).
    /// Returns `Ok(0)` for new insert, `Ok(1)` for idempotent duplicate upsert.
    pub fn insert(&mut self, dom: u32, family: u32, addr: &[u32; 4], plen: u32) -> Result<u32, FastTabError> {
        if (dom as usize) >= FT_DOMAINS || (family != 4 && family != 6) {
            return Err(FastTabError::BadArg);
        }
        if (family == 4 && plen > 32) || (family == 6 && plen > 128) {
            return Err(FastTabError::BadArg);
        }
        let net = ft_mask(family, addr, plen);
        let hash = self.hash(dom, family, plen, &net);
        let buckets = if family == 4 { self.v4_buckets } else { self.v6_buckets };
        let bkt = ft_bucket(hash, buckets);

        let mut empty_off: Option<usize> = None;
        let mut way = 0u32;
        while way < FT_WAYS as u32 {
            let off = self.slot_slab_off(family, bkt, way);
            if family == 4 {
                let meta = self.slab_read_u16(off + 4);
                if (meta & FT_META_VALID) == 0 {
                    if empty_off.is_none() {
                        empty_off = Some(off);
                    }
                } else if (meta & 0xFF) as u32 == plen
                    && ((meta >> 8) & 3) as u32 == dom
                    && self.slab_read_u32(off) == net[0]
                {
                    self.counters[FT_C_COLLISIONS] = self.counters[FT_C_COLLISIONS].wrapping_add(1);
                    return Ok(1);
                }
            } else {
                let meta = self.slab_read_u16(off + 16);
                if (meta & FT_META_VALID) == 0 {
                    if empty_off.is_none() {
                        empty_off = Some(off);
                    }
                } else if (meta & 0xFF) as u32 == plen
                    && ((meta >> 8) & 3) as u32 == dom
                    && self.slab_read_u32(off) == net[0]
                    && self.slab_read_u32(off + 4) == net[1]
                    && self.slab_read_u32(off + 8) == net[2]
                    && self.slab_read_u32(off + 12) == net[3]
                {
                    self.counters[FT_C_COLLISIONS] = self.counters[FT_C_COLLISIONS].wrapping_add(1);
                    return Ok(1);
                }
            }
            way += 1;
        }

        let Some(slot_off) = empty_off else {
            self.counters[FT_C_BUCKET_FULL] = self.counters[FT_C_BUCKET_FULL].wrapping_add(1);
            return Err(FastTabError::NoSpc);
        };
        self.len_ensure(dom as usize, family, plen)?;

        let meta = pack_meta(dom, plen);
        if family == 4 {
            self.slab_write_u32(slot_off, net[0]);
            self.slab_write_u16(slot_off + 4, meta);
            self.slab_write_u16(slot_off + 6, 0);
            self.counters[FT_C_V4_ENTRIES] = self.counters[FT_C_V4_ENTRIES].wrapping_add(1);
        } else {
            self.slab_write_u32(slot_off, net[0]);
            self.slab_write_u32(slot_off + 4, net[1]);
            self.slab_write_u32(slot_off + 8, net[2]);
            self.slab_write_u32(slot_off + 12, net[3]);
            self.slab_write_u16(slot_off + 16, meta);
            self.slab_write_u16(slot_off + 18, 0);
            self.counters[FT_C_V6_ENTRIES] = self.counters[FT_C_V6_ENTRIES].wrapping_add(1);
        }
        self.counters[FT_C_INSERTS] = self.counters[FT_C_INSERTS].wrapping_add(1);
        self.generation = self.generation.wrapping_add(1);
        Ok(0)
    }

    pub fn delete(&mut self, dom: u32, family: u32, addr: &[u32; 4], plen: u32) -> Result<(), FastTabError> {
        if (dom as usize) >= FT_DOMAINS || (family != 4 && family != 6) {
            return Err(FastTabError::BadArg);
        }
        if (family == 4 && plen > 32) || (family == 6 && plen > 128) {
            return Err(FastTabError::BadArg);
        }
        let net = ft_mask(family, addr, plen);
        let hash = self.hash(dom, family, plen, &net);
        let buckets = if family == 4 { self.v4_buckets } else { self.v6_buckets };
        let bkt = ft_bucket(hash, buckets);

        let mut way = 0u32;
        while way < FT_WAYS as u32 {
            let off = self.slot_slab_off(family, bkt, way);
            if family == 4 {
                let meta = self.slab_read_u16(off + 4);
                if (meta & FT_META_VALID) != 0
                    && (meta & 0xFF) as u32 == plen
                    && ((meta >> 8) & 3) as u32 == dom
                    && self.slab_read_u32(off) == net[0]
                {
                    self.slab_write_u16(off + 4, 0);
                    self.counters[FT_C_V4_ENTRIES] = self.counters[FT_C_V4_ENTRIES].saturating_sub(1);
                    self.counters[FT_C_DELETES] = self.counters[FT_C_DELETES].wrapping_add(1);
                    self.generation = self.generation.wrapping_add(1);
                    return Ok(());
                }
            } else {
                let meta = self.slab_read_u16(off + 16);
                if (meta & FT_META_VALID) != 0
                    && (meta & 0xFF) as u32 == plen
                    && ((meta >> 8) & 3) as u32 == dom
                    && self.slab_read_u32(off) == net[0]
                    && self.slab_read_u32(off + 4) == net[1]
                    && self.slab_read_u32(off + 8) == net[2]
                    && self.slab_read_u32(off + 12) == net[3]
                {
                    self.slab_write_u16(off + 16, 0);
                    self.counters[FT_C_V6_ENTRIES] = self.counters[FT_C_V6_ENTRIES].saturating_sub(1);
                    self.counters[FT_C_DELETES] = self.counters[FT_C_DELETES].wrapping_add(1);
                    self.generation = self.generation.wrapping_add(1);
                    return Ok(());
                }
            }
            way += 1;
        }
        Err(FastTabError::NotFound)
    }

    pub fn lookup(&self, dom: u32, family: u32, addr: &[u32; 4]) -> Option<u32> {
        if (dom as usize) >= FT_DOMAINS || (family != 4 && family != 6) {
            return None;
        }
        let d = dom as usize;
        let (n, buckets) = if family == 4 {
            ((*self.v4_n.get(d)?) as usize, self.v4_buckets)
        } else {
            ((*self.v6_n.get(d)?) as usize, self.v6_buckets)
        };
        let mut i = 0usize;
        while i < n {
            let plen = if family == 4 {
                (*self.v4_lens.get(d)?.get(i)?) as u32
            } else {
                (*self.v6_lens.get(d)?.get(i)?) as u32
            };
            let net = ft_mask(family, addr, plen);
            let hash = self.hash(dom, family, plen, &net);
            let bkt = ft_bucket(hash, buckets);
            let mut way = 0u32;
            while way < FT_WAYS as u32 {
                let off = self.slot_slab_off(family, bkt, way);
                if family == 4 {
                    let meta = self.slab_read_u16(off + 4);
                    if (meta & FT_META_VALID) != 0
                        && (meta & 0xFF) as u32 == plen
                        && ((meta >> 8) & 3) as u32 == dom
                        && self.slab_read_u32(off) == net[0]
                    {
                        return Some(plen);
                    }
                } else {
                    let meta = self.slab_read_u16(off + 16);
                    if (meta & FT_META_VALID) != 0
                        && (meta & 0xFF) as u32 == plen
                        && ((meta >> 8) & 3) as u32 == dom
                        && self.slab_read_u32(off) == net[0]
                        && self.slab_read_u32(off + 4) == net[1]
                        && self.slab_read_u32(off + 8) == net[2]
                        && self.slab_read_u32(off + 12) == net[3]
                    {
                        return Some(plen);
                    }
                }
                way += 1;
            }
            i += 1;
        }
        None
    }

    pub fn classify(&mut self, family: u32, src: &[u32; 4], dst: &[u32; 4]) -> FastTabAction {
        self.counters[FT_C_LOOKUPS] = self.counters[FT_C_LOOKUPS].wrapping_add(1);
        if (self.flags & FT_F_ENABLED) == 0 {
            self.counters[FT_C_DISABLED] = self.counters[FT_C_DISABLED].wrapping_add(1);
            return FastTabAction::Host;
        }
        if self.lookup(FT_DOM_ACL_SRC, family, src).is_some()
            || self.lookup(FT_DOM_ACL_DST, family, dst).is_some()
        {
            self.counters[FT_C_HITS] = self.counters[FT_C_HITS].wrapping_add(1);
            self.counters[FT_C_DROPS] = self.counters[FT_C_DROPS].wrapping_add(1);
            return FastTabAction::Drop;
        }
        if (self.flags & FT_F_DIRECT_OK) != 0 && self.lookup(FT_DOM_DIRECT, family, dst).is_some() {
            self.counters[FT_C_HITS] = self.counters[FT_C_HITS].wrapping_add(1);
            self.counters[FT_C_DIRECT] = self.counters[FT_C_DIRECT].wrapping_add(1);
            return FastTabAction::Direct;
        }
        self.counters[FT_C_MISSES] = self.counters[FT_C_MISSES].wrapping_add(1);
        FastTabAction::Host
    }

    pub fn cookie_verify(&self, t: &SynTuple, ack_seq: u32) -> bool {
        if (self.flags & FT_F_KEYS_VALID) == 0 || ack_seq == 0 {
            return false;
        }
        let target = ack_seq.wrapping_sub(1);
        let c1 = syn_cookie(&self.key_cur, t);
        let c2 = syn_cookie(&self.key_prev, t);
        ((ct_eq32(c1, target) as u8) | (ct_eq32(c2, target) as u8)) != 0
    }

    pub fn flush(&mut self, scope: u32) -> Result<(), FastTabError> {
        if scope == 0 {
            self.clear_tables();
        } else if (1..=3).contains(&scope) {
            let dom = scope - 1;
            let mut i = 0u32;
            while i < self.v4_slots {
                let off = (self.v4_off - FT_HDR_BYTES + i * FT_V4_SLOT_SIZE) as usize;
                let meta = self.slab_read_u16(off + 4);
                if (meta & FT_META_VALID) != 0 && ((meta >> 8) & 3) as u32 == dom {
                    self.slab_write_u16(off + 4, 0);
                    self.counters[FT_C_V4_ENTRIES] = self.counters[FT_C_V4_ENTRIES].saturating_sub(1);
                }
                i += 1;
            }
            let mut j = 0u32;
            while j < self.v6_slots {
                let off = (self.v6_off - FT_HDR_BYTES + j * FT_V6_SLOT_SIZE) as usize;
                let meta = self.slab_read_u16(off + 16);
                if (meta & FT_META_VALID) != 0 && ((meta >> 8) & 3) as u32 == dom {
                    self.slab_write_u16(off + 16, 0);
                    self.counters[FT_C_V6_ENTRIES] = self.counters[FT_C_V6_ENTRIES].saturating_sub(1);
                }
                j += 1;
            }
            let d = dom as usize;
            if let Some(a) = self.v4_lens.get_mut(d) {
                *a = [0; FT_MAX_V4_LENS];
            }
            if let Some(n) = self.v4_n.get_mut(d) {
                *n = 0;
            }
            if let Some(a) = self.v6_lens.get_mut(d) {
                *a = [0; FT_MAX_V6_LENS];
            }
            if let Some(n) = self.v6_n.get_mut(d) {
                *n = 0;
            }
        } else {
            return Err(FastTabError::BadArg);
        }
        self.counters[FT_C_FLUSHES] = self.counters[FT_C_FLUSHES].wrapping_add(1);
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    pub fn set_enabled(&mut self, on: u32) -> Result<u32, FastTabError> {
        if on > 1 {
            return Err(FastTabError::BadArg);
        }
        let old = if (self.flags & FT_F_ENABLED) != 0 { 1 } else { 0 };
        if on != 0 {
            self.flags |= FT_F_ENABLED;
        } else {
            self.flags &= !FT_F_ENABLED;
        }
        self.generation = self.generation.wrapping_add(1);
        Ok(old)
    }

    pub fn set_cookie_gate(&mut self, on: u32) -> Result<u32, FastTabError> {
        if on > 1 {
            return Err(FastTabError::BadArg);
        }
        let old = if (self.flags & FT_F_COOKIE_GATE) != 0 { 1 } else { 0 };
        if on != 0 {
            self.flags |= FT_F_COOKIE_GATE;
        } else {
            self.flags &= !FT_F_COOKIE_GATE;
        }
        self.generation = self.generation.wrapping_add(1);
        Ok(old)
    }

    pub fn set_direct(&mut self, on: u32) -> Result<u32, FastTabError> {
        if on > 1 {
            return Err(FastTabError::BadArg);
        }
        let old = if (self.flags & FT_F_DIRECT_OK) != 0 { 1 } else { 0 };
        if on != 0 {
            self.flags |= FT_F_DIRECT_OK;
        } else {
            self.flags &= !FT_F_DIRECT_OK;
        }
        self.generation = self.generation.wrapping_add(1);
        Ok(old)
    }

    pub fn set_layout(&mut self, cap_kb: u32, v4_pct: u32) -> Result<(), FastTabError> {
        if (self.flags & FT_F_ENABLED) != 0 {
            return Err(FastTabError::Busy);
        }
        self.apply_layout(cap_kb, v4_pct)?;
        self.clear_tables();
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    pub fn set_key(&mut self, key: [u8; 16]) {
        if (self.flags & FT_F_KEYS_VALID) == 0 {
            self.key_cur = key;
            self.key_prev = key;
            self.flags |= FT_F_KEYS_VALID;
            self.key_gen = 1;
        } else {
            self.key_prev = self.key_cur;
            self.key_cur = key;
            self.key_gen = self.key_gen.wrapping_add(1);
        }
        self.counters[FT_C_KEY_ROT] = self.counters[FT_C_KEY_ROT].wrapping_add(1);
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn prune_lens(&mut self) -> Result<(), FastTabError> {
        self.v4_lens = [[0; FT_MAX_V4_LENS]; FT_DOMAINS];
        self.v4_n = [0; FT_DOMAINS];
        self.v6_lens = [[0; FT_MAX_V6_LENS]; FT_DOMAINS];
        self.v6_n = [0; FT_DOMAINS];

        let mut i = 0u32;
        while i < self.v4_slots {
            let off = (self.v4_off - FT_HDR_BYTES + i * FT_V4_SLOT_SIZE) as usize;
            let meta = self.slab_read_u16(off + 4);
            if (meta & FT_META_VALID) != 0 {
                let dom = ((meta >> 8) & 3) as usize;
                let plen = (meta & 0xFF) as u32;
                if dom < FT_DOMAINS {
                    self.len_ensure(dom, 4, plen)?;
                }
            }
            i += 1;
        }
        let mut j = 0u32;
        while j < self.v6_slots {
            let off = (self.v6_off - FT_HDR_BYTES + j * FT_V6_SLOT_SIZE) as usize;
            let meta = self.slab_read_u16(off + 16);
            if (meta & FT_META_VALID) != 0 {
                let dom = ((meta >> 8) & 3) as usize;
                let plen = (meta & 0xFF) as u32;
                if dom < FT_DOMAINS {
                    self.len_ensure(dom, 6, plen)?;
                }
            }
            j += 1;
        }
        Ok(())
    }

    /// Execute a parsed 64-byte ClankerNPU `ft_cmd` block (all 12 opcodes).
    pub fn exec_cmd(&mut self, c: &mut FastTabCmd) -> Result<(), FastTabError> {
        self.exec_cmd_inner(c, None)
    }

    fn exec_cmd_inner(
        &mut self,
        c: &mut FastTabCmd,
        hot_heads: Option<&[u16; FASTTAB_SRAM_HOT_HEADS]>,
    ) -> Result<(), FastTabError> {
        self.counters[FT_C_CMDS] = self.counters[FT_C_CMDS].wrapping_add(1);
        if c.magic != FT_CMD_MAGIC || c.version != FT_VERSION || c.seq == 0 {
            c.status = FastTabError::BadArg.to_wire_status();
            c.result = 0;
            self.counters[FT_C_CMD_ERR] = self.counters[FT_C_CMD_ERR].wrapping_add(1);
            return Err(FastTabError::BadArg);
        }
        let res = match FastTabOp::from_u16(c.opcode) {
            Some(FastTabOp::GetInfo) => {
                c.result = ((FT_VERSION as u32) << 24)
                    | ((self.cap_bytes >> 10) << 16)
                    | ((self.v4_pct as u32) << 8)
                    | ((self.flags as u32) & 0xFF);
                c.arg0 = (self.v4_buckets << 16) | (self.v6_buckets & 0xFFFF);
                c.arg1 = (self.v4_slots << 16) | (self.v6_slots & 0xFFFF);
                c.arg2 = self.generation;
                Ok(())
            }
            Some(FastTabOp::Insert) => match self.insert(c.arg2, c.arg0, &c.addr, c.arg1) {
                Ok(v) => {
                    c.result = v;
                    Ok(())
                }
                Err(e) => {
                    if e == FastTabError::NoSpc {
                        self.record_egress_busy();
                    }
                    c.result = 0;
                    Err(e)
                }
            },
            Some(FastTabOp::Delete) => {
                c.result = 0;
                self.delete(c.arg2, c.arg0, &c.addr, c.arg1)
            }
            Some(FastTabOp::Flush) => {
                let r = self.flush(c.arg0);
                c.result = self.counters[FT_C_FLUSHES];
                r
            }
            Some(FastTabOp::SetEnabled) => match self.set_enabled(c.arg0) {
                Ok(old) => {
                    c.result = old;
                    Ok(())
                }
                Err(e) => Err(e),
            },
            Some(FastTabOp::SetLayout) => {
                let r = self.set_layout(c.arg0, c.arg1);
                c.result = self.cap_bytes;
                r
            }
            Some(FastTabOp::SetKey) => {
                let key = c.key;
                self.set_key(key);
                c.result = self.key_gen;
                c.key = [0; 16];
                Ok(())
            }
            Some(FastTabOp::SetCookieGate) => match self.set_cookie_gate(c.arg0) {
                Ok(old) => {
                    c.result = old;
                    Ok(())
                }
                Err(e) => Err(e),
            },
            Some(FastTabOp::GetStats) => match self.counters.get(c.arg0 as usize) {
                Some(&val) => {
                    c.result = val;
                    Ok(())
                }
                None => Err(FastTabError::BadArg),
            },
            Some(FastTabOp::Lookup) => {
                if (c.arg2 as usize) >= FT_DOMAINS || (c.arg0 != 4 && c.arg0 != 6) {
                    Err(FastTabError::BadArg)
                } else {
                    let hit = match hot_heads {
                        Some(heads) => self.lookup_with_hot_heads(c.arg2, c.arg0, &c.addr, heads),
                        None => self.lookup(c.arg2, c.arg0, &c.addr),
                    };
                    match hit {
                        Some(plen) => {
                            if c.arg2 == FT_DOM_ACL_SRC || c.arg2 == FT_DOM_ACL_DST {
                                self.record_egress_drop();
                            }
                            c.result = 1;
                            c.arg1 = plen;
                        }
                        None => {
                            c.result = 0;
                            c.arg1 = 0;
                        }
                    }
                    Ok(())
                }
            }
            Some(FastTabOp::PruneLens) => {
                c.result = 0;
                self.prune_lens()
            }
            Some(FastTabOp::SetDirect) => match self.set_direct(c.arg0) {
                Ok(old) => {
                    c.result = old;
                    Ok(())
                }
                Err(e) => Err(e),
            },
            None => {
                c.result = 0;
                Err(FastTabError::Unsup)
            }
        };
        match res {
            Ok(()) => {
                c.status = 0;
                Ok(())
            }
            Err(e) => {
                c.status = e.to_wire_status();
                self.counters[FT_C_CMD_ERR] = self.counters[FT_C_CMD_ERR].wrapping_add(1);
                Err(e)
            }
        }
    }

    /// Writes the exact 256-byte ClankerNPU `ft_hdr` to `FASTTAB_BASE` (`0x441A7400`).
    pub fn sync_window_header<M: MmioOps, C: CacheOps>(&self, mmio: &M, cache: &C) {
        let base = regs::FASTTAB_BASE;
        mmio.write32(base + 0x00, FT_HDR_MAGIC);
        mmio.write32(base + 0x04, ((self.flags as u32) << 16) | (FT_VERSION as u32));
        mmio.write32(base + 0x08, self.cap_bytes);
        mmio.write32(base + 0x0C, self.v4_off);
        mmio.write32(base + 0x10, self.v4_buckets);
        mmio.write32(base + 0x14, self.v4_slots);
        mmio.write32(base + 0x18, self.v6_off);
        mmio.write32(base + 0x1C, self.v6_buckets);
        mmio.write32(base + 0x20, self.v6_slots);
        mmio.write32(base + 0x24, self.seed);
        mmio.write32(base + 0x28, self.generation);

        // Pack 0x2C..0x58 (44 bytes: v4_lens[3][8], v4_n[3], v6_lens[3][4], v6_n[3], v4_pct, pad0)
        let mut meta_bytes = [0u8; 44];
        let mut p = 0usize;
        let mut d = 0usize;
        while d < FT_DOMAINS {
            if let (Some(dst), Some(src)) = (
                meta_bytes.get_mut(p..p + FT_MAX_V4_LENS),
                self.v4_lens.get(d),
            ) {
                for (o, &i) in dst.iter_mut().zip(src.iter()) {
                    *o = i;
                }
            }
            p += FT_MAX_V4_LENS;
            d += 1;
        }
        if let Some(dst) = meta_bytes.get_mut(p..p + FT_DOMAINS) {
            for (o, &i) in dst.iter_mut().zip(self.v4_n.iter()) {
                *o = i;
            }
        }
        p += FT_DOMAINS;
        d = 0;
        while d < FT_DOMAINS {
            if let (Some(dst), Some(src)) = (
                meta_bytes.get_mut(p..p + FT_MAX_V6_LENS),
                self.v6_lens.get(d),
            ) {
                for (o, &i) in dst.iter_mut().zip(src.iter()) {
                    *o = i;
                }
            }
            p += FT_MAX_V6_LENS;
            d += 1;
        }
        if let Some(dst) = meta_bytes.get_mut(p..p + FT_DOMAINS) {
            for (o, &i) in dst.iter_mut().zip(self.v6_n.iter()) {
                *o = i;
            }
        }
        p += FT_DOMAINS;
        if let Some(slot) = meta_bytes.get_mut(p) {
            *slot = self.v4_pct;
        }
        if let Some(slot) = meta_bytes.get_mut(p + 1) {
            *slot = 0;
        }

        let mut wi = 0usize;
        while wi < 44 {
            if let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) = (
                meta_bytes.get(wi),
                meta_bytes.get(wi + 1),
                meta_bytes.get(wi + 2),
                meta_bytes.get(wi + 3),
            ) {
                mmio.write32(base + 0x2C + (wi as u32), pack_u32_le(b0, b1, b2, b3));
            }
            wi += 4;
        }

        // 0x58..0x68: key_cur[16]
        let mut ki = 0usize;
        while ki < 16 {
            if let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) = (
                self.key_cur.get(ki),
                self.key_cur.get(ki + 1),
                self.key_cur.get(ki + 2),
                self.key_cur.get(ki + 3),
            ) {
                mmio.write32(base + 0x58 + (ki as u32), pack_u32_le(b0, b1, b2, b3));
            }
            ki += 4;
        }
        // 0x68..0x78: key_prev[16]
        ki = 0;
        while ki < 16 {
            if let (Some(&b0), Some(&b1), Some(&b2), Some(&b3)) = (
                self.key_prev.get(ki),
                self.key_prev.get(ki + 1),
                self.key_prev.get(ki + 2),
                self.key_prev.get(ki + 3),
            ) {
                mmio.write32(base + 0x68 + (ki as u32), pack_u32_le(b0, b1, b2, b3));
            }
            ki += 4;
        }
        // 0x78: key_gen
        mmio.write32(base + 0x78, self.key_gen);

        // 0x7C..0xDC: counters[24]
        let mut ci = 0usize;
        while ci < FT_NCOUNTERS {
            if let Some(&val) = self.counters.get(ci) {
                mmio.write32(base + 0x7C + (ci as u32) * 4, val);
            }
            ci += 1;
        }
        // 0xDC..0x100: reserved[9] = 0
        let mut ri = 0u32;
        while ri < 9 {
            mmio.write32(base + 0xDC + ri * 4, 0);
            ri += 1;
        }
        cache.fence_rw();
    }

    fn sync_window_slab<M: MmioOps>(&self, mmio: &M) {
        let base = regs::FASTTAB_BASE + FT_HDR_BYTES;
        let mut off = 0usize;
        while off < FT_SLAB_BYTES {
            mmio.write32(base + (off as u32), self.slab_read_u32(off));
            off += 4;
        }
    }

    /// Publishes `MIB28` (`(generation << 8) | (flags & 0xFF)`) and
    /// `MIB29` (`((drops & 0xFFFF) << 16) | (hits & 0xFFFF)`).
    pub fn sync_mibs<M: MmioOps>(&self, mmio: &M) {
        let state = (self.generation << 8) | ((self.flags as u32) & 0xFF);
        let hits = self.counters[FT_C_HITS] & 0xFFFF;
        let drops = self.counters[FT_C_DROPS] & 0xFFFF;
        let counters = (drops << 16) | hits;
        mmio.write32(regs::NPU_MIB_FT_STATE, state);
        mmio.write32(regs::NPU_MIB_FT_COUNTERS, counters);
    }

    /// In-place reset with zero stack temporaries (avoids 16 KiB stack frame on RV32).
    fn reset_in_place(&mut self) {
        let usable = regs::FASTTAB_SIZE - FT_HDR_BYTES;
        let v4_bytes = ((usable * FT_DEFAULT_V4_PCT / 100) / FT_V4_BUCKET_BYTES) * FT_V4_BUCKET_BYTES;
        let v6_bytes = ((usable - v4_bytes) / FT_V6_BUCKET_BYTES) * FT_V6_BUCKET_BYTES;
        let v4_buckets = v4_bytes / FT_V4_BUCKET_BYTES;
        let v6_buckets = v6_bytes / FT_V6_BUCKET_BYTES;

        self.flags = 0;
        self.v4_pct = FT_DEFAULT_V4_PCT as u8;
        self._pad0 = 0;
        self.cap_bytes = regs::FASTTAB_SIZE;
        self.v4_off = FT_HDR_BYTES;
        self.v4_buckets = v4_buckets;
        self.v4_slots = v4_buckets * (FT_WAYS as u32);
        self.v6_off = FT_HDR_BYTES + v4_bytes;
        self.v6_buckets = v6_buckets;
        self.v6_slots = v6_buckets * (FT_WAYS as u32);
        self.seed = FT_DEFAULT_SEED;
        self.generation = 1;
        self.key_gen = 0;
        self.last_seq = 0;
        self.v4_lens = [[0; FT_MAX_V4_LENS]; FT_DOMAINS];
        self.v4_n = [0; FT_DOMAINS];
        self.v6_lens = [[0; FT_MAX_V6_LENS]; FT_DOMAINS];
        self.v6_n = [0; FT_DOMAINS];
        self.key_cur = [0; 16];
        self.key_prev = [0; 16];
        self.counters = [0; FT_NCOUNTERS];
        self.slab.fill(0);
    }

    /// Hart 5 boot initialization (`npu_fasttab_init`).
    pub fn init<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) {
        self.reset_in_place();
        self.sync_window_header(mmio, cache);
        self.sync_window_slab(mmio);
        cache.fence_rw();
        mmio.write32(regs::NPU_MIB_FT_CAP, FT_CAP_MAGIC);
        mmio.write32(regs::NPU_MIB_FT_ACK, 0);
        self.sync_mibs(mmio);
        cache.fence_rw();
    }

    /// Reads 64-byte `ft_cmd` block via uncached DRAM alias (never `0xFC2`).
    pub fn read_cmd_block<M: MmioOps, C: CacheOps>(
        mmio: &M,
        cache: &C,
        cmd_phys: u32,
    ) -> Result<FastTabCmd, FastTabError> {
        if !cmd_phys_ok(cmd_phys) {
            return Err(FastTabError::BadArg);
        }
        cache.fence_rw();
        let addr = cmd_uncached_addr(cmd_phys);
        let magic = mmio.read32(addr + 0x00);
        let w1 = mmio.read32(addr + 0x04);
        let version = (w1 & 0xFFFF) as u16;
        let opcode = (w1 >> 16) as u16;
        let seq = mmio.read32(addr + 0x08);
        let arg0 = mmio.read32(addr + 0x14);
        let arg1 = mmio.read32(addr + 0x18);
        let arg2 = mmio.read32(addr + 0x1C);
        let ip_addr = [
            mmio.read32(addr + 0x20),
            mmio.read32(addr + 0x24),
            mmio.read32(addr + 0x28),
            mmio.read32(addr + 0x2C),
        ];
        let mut key = [0u8; 16];
        let mut ki = 0usize;
        while ki < 4 {
            let kw = mmio.read32(addr + 0x30 + (ki as u32) * 4).to_le_bytes();
            if let Some(dst) = key.get_mut(ki * 4..ki * 4 + 4) {
                for (o, &i) in dst.iter_mut().zip(kw.iter()) {
                    *o = i;
                }
            }
            ki += 1;
        }
        Ok(FastTabCmd {
            magic,
            version,
            opcode,
            seq,
            status: 0,
            result: 0,
            arg0,
            arg1,
            arg2,
            addr: ip_addr,
            key,
        })
    }

    /// Writes ONLY result fields (`status, result, arg0, arg1, arg2`) back to the
    /// uncached command block; `key` bytes (`+0x30..+0x3F`) are NEVER written back.
    fn store_cmd_result<M: MmioOps>(mmio: &M, cmd_phys: u32, c: &FastTabCmd) {
        let addr = cmd_uncached_addr(cmd_phys);
        mmio.write32(addr + 0x0C, c.status);
        mmio.write32(addr + 0x10, c.result);
        mmio.write32(addr + 0x14, c.arg0);
        mmio.write32(addr + 0x18, c.arg1);
        mmio.write32(addr + 0x1C, c.arg2);
    }

    /// Polls `MIB19` (`NPU_MIB_FT_DOORBELL`) and executes one ClankerNPU `ft_cmd`.
    /// - Rejects `cmd_phys` outside `FT_CMD_WIN_BASE..FT_CMD_WIN_END` without touching `MIB20` (`FT_ACK`).
    /// - Writes `MIB20` (`FT_ACK = seq`) STRICTLY LAST after slab sync, `store_cmd_result`,
    ///   `sync_window_header`, `sync_mibs`, and `cache.fence_rw()`.
    pub fn poll_mib<M: MmioOps, C: CacheOps>(
        &mut self,
        mmio: &M,
        cache: &C,
    ) -> Option<Result<FastTabOp, FastTabError>> {
        self.poll_mib_inner(mmio, cache, None)
    }

    /// Poll a pending FastTable MIB command using `.sram_hot::fasttab_hash_heads[512]`
    /// for O(1) empty-bucket lookup short-circuiting (`W3-M3`) and immediately refreshing
    /// the table on any mutating opcode (`Insert`/`Delete`/`Flush`/`SetLayout`).
    pub fn poll_mib_with_hot_heads<M: MmioOps, C: CacheOps>(
        &mut self,
        mmio: &M,
        cache: &C,
        heads: &mut [u16; FASTTAB_SRAM_HOT_HEADS],
    ) -> Option<Result<FastTabOp, FastTabError>> {
        self.poll_mib_inner(mmio, cache, Some(heads))
    }

    fn poll_mib_inner<M: MmioOps, C: CacheOps>(
        &mut self,
        mmio: &M,
        cache: &C,
        mut hot_heads: Option<&mut [u16; FASTTAB_SRAM_HOT_HEADS]>,
    ) -> Option<Result<FastTabOp, FastTabError>> {
        let seq = mmio.read32(regs::NPU_MIB_FT_DOORBELL);
        if seq == 0 || seq == self.last_seq {
            return None;
        }
        self.last_seq = seq;

        let cmd_phys = mmio.read32(regs::NPU_MIB_FT_CMD_PHYS);
        if !cmd_phys_ok(cmd_phys) {
            // Match `ClankerNPU/npu_fasttab.c:1167-1171`: leave FT_ACK untouched so host times out.
            self.counters[FT_C_CMD_ERR] = self.counters[FT_C_CMD_ERR].wrapping_add(1);
            return Some(Err(FastTabError::BadArg));
        }

        let mut cmd = match Self::read_cmd_block(mmio, cache, cmd_phys) {
            Ok(c) => c,
            Err(e) => {
                self.counters[FT_C_CMD_ERR] = self.counters[FT_C_CMD_ERR].wrapping_add(1);
                return Some(Err(e));
            }
        };

        let out = if cmd.magic != FT_CMD_MAGIC || cmd.version != FT_VERSION || cmd.seq != seq {
            cmd.status = FastTabError::BadArg.to_wire_status();
            cmd.result = 0;
            self.counters[FT_C_CMDS] = self.counters[FT_C_CMDS].wrapping_add(1);
            self.counters[FT_C_CMD_ERR] = self.counters[FT_C_CMD_ERR].wrapping_add(1);
            Err(FastTabError::BadArg)
        } else {
            let op = FastTabOp::from_u16(cmd.opcode);
            let heads_ro = hot_heads.as_deref();
            match self.exec_cmd_inner(&mut cmd, heads_ro) {
                Ok(()) => {
                    if matches!(
                        op,
                        Some(FastTabOp::Insert | FastTabOp::Delete | FastTabOp::Flush | FastTabOp::SetLayout)
                    ) {
                        self.sync_window_slab(mmio);
                        if let Some(ref mut heads) = hot_heads {
                            self.sync_sram_hot_heads(heads);
                        }
                    }
                    match op {
                        Some(o) => Ok(o),
                        None => Err(FastTabError::Unsup),
                    }
                }
                Err(e) => Err(e),
            }
        };

        // Strict publish ordering: result block -> header -> MIB28/29 -> fence_rw -> MIB20 ACK LAST.
        Self::store_cmd_result(mmio, cmd_phys, &cmd);
        self.sync_window_header(mmio, cache);
        self.sync_mibs(mmio);
        cache.fence_rw();
        mmio.write32(regs::NPU_MIB_FT_ACK, seq);
        cache.fence_rw();

        Some(out)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::RefCell;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    struct RecordingFtHal {
        mem: RefCell<BTreeMap<u32, u32>>,
        writes: RefCell<Vec<(u32, u32)>>,
        dcache_inv_calls: RefCell<u32>,
    }
    impl RecordingFtHal {
        fn new() -> Self {
            Self {
                mem: RefCell::new(BTreeMap::new()),
                writes: RefCell::new(Vec::new()),
                dcache_inv_calls: RefCell::new(0),
            }
        }
        fn clear_log(&self) {
            self.writes.borrow_mut().clear();
        }
    }
    impl MmioOps for RecordingFtHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.mem.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.mem.borrow_mut().insert(addr, val);
            self.writes.borrow_mut().push((addr, val));
        }
    }
    impl CacheOps for RecordingFtHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {
            *self.dcache_inv_calls.borrow_mut() += 1;
        }
        fn dcache_inv_range(&self, _addr: u32, _len: u32) {
            *self.dcache_inv_calls.borrow_mut() += 1;
        }
    }

    fn stage_cmd(
        hal: &RecordingFtHal,
        phys: u32,
        op: u16,
        seq: u32,
        arg0: u32,
        arg1: u32,
        arg2: u32,
        addr: [u32; 4],
        key: [u8; 16],
    ) {
        let uaddr = cmd_uncached_addr(phys);
        hal.write32(uaddr + 0x00, FT_CMD_MAGIC);
        hal.write32(uaddr + 0x04, ((op as u32) << 16) | (FT_VERSION as u32));
        hal.write32(uaddr + 0x08, seq);
        hal.write32(uaddr + 0x0C, 0xDEAD_BEEF);
        hal.write32(uaddr + 0x10, 0);
        hal.write32(uaddr + 0x14, arg0);
        hal.write32(uaddr + 0x18, arg1);
        hal.write32(uaddr + 0x1C, arg2);
        for i in 0..4u32 {
            hal.write32(uaddr + 0x20 + i * 4, addr[i as usize]);
        }
        for i in 0..4u32 {
            let kw = u32::from_le_bytes([
                key[(i * 4) as usize],
                key[(i * 4 + 1) as usize],
                key[(i * 4 + 2) as usize],
                key[(i * 4 + 3) as usize],
            ]);
            hal.write32(uaddr + 0x30 + i * 4, kw);
        }
        hal.write32(regs::NPU_MIB_FT_CMD_PHYS, phys);
        hal.write32(regs::NPU_MIB_FT_DOORBELL, seq);
    }

    #[test]
    fn fasttab_clanker_golden_abi_all_12_ops_and_strict_ack_ordering() {
        let hal = RecordingFtHal::new();
        let mut ft = FastTable::new();
        ft.init(&hal, &hal);

        // Verify exact ClankerNPU header & capability constants.
        assert_eq!(hal.read32(regs::NPU_MIB_FT_CAP), 0x4654_0110);
        assert_eq!(hal.read32(regs::NPU_MIB_FT_ACK), 0);
        assert_eq!(hal.read32(regs::FASTTAB_BASE + 0x00), 0x4654_3100);
        assert_eq!(hal.read32(regs::FASTTAB_BASE + 0x08), 16384);
        assert_eq!(hal.read32(regs::FASTTAB_BASE + 0x10), 302);
        assert_eq!(hal.read32(regs::FASTTAB_BASE + 0x1C), 80);
        assert_eq!(hal.read32(regs::NPU_MIB_FT_STATE), 1 << 8); // gen=1, flags=0

        let cmd_phys = FT_CMD_WIN_BASE + 0x40; // 0x8414_0040
        let uaddr = cmd_uncached_addr(cmd_phys);

        // 1. GetInfo (op=1) + strict ACK-last ordering check
        stage_cmd(&hal, cmd_phys, 1, 1, 0, 0, 0, [0; 4], [0; 16]);
        hal.clear_log();
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::GetInfo)));
        assert_eq!(*hal.dcache_inv_calls.borrow(), 0, "must never invoke 0xFC2 cache ops");
        let writes = hal.writes.borrow();
        let ack_pos = writes.iter().position(|&(a, v)| a == regs::NPU_MIB_FT_ACK && v == 1).unwrap();
        let mib28_pos = writes.iter().rposition(|&(a, _)| a == regs::NPU_MIB_FT_STATE).unwrap();
        let mib29_pos = writes.iter().rposition(|&(a, _)| a == regs::NPU_MIB_FT_COUNTERS).unwrap();
        let status_pos = writes.iter().rposition(|&(a, _)| a == uaddr + 0x0C).unwrap();
        assert!(ack_pos > mib28_pos && ack_pos > mib29_pos && ack_pos > status_pos);
        drop(writes);
        assert_eq!(hal.read32(uaddr + 0x0C), 0);
        assert_eq!(hal.read32(uaddr + 0x10), (1 << 24) | (16 << 16) | (60 << 8));
        assert_eq!(hal.read32(uaddr + 0x14), (302 << 16) | 80);

        // 2. Insert IPv4 ACL_SRC 192.0.2.0/24 (op=2)
        stage_cmd(&hal, cmd_phys, 2, 2, 4, 24, FT_DOM_ACL_SRC, [0xC000_0299, 0, 0, 0], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::Insert)));
        assert_eq!(hal.read32(uaddr + 0x0C), 0);
        assert_eq!(hal.read32(uaddr + 0x10), 0); // new insert

        // 3. Lookup (op=10) matches 192.0.2.42 with plen=24
        stage_cmd(&hal, cmd_phys, 10, 3, 4, 0, FT_DOM_ACL_SRC, [0xC000_022A, 0, 0, 0], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::Lookup)));
        assert_eq!(hal.read32(uaddr + 0x10), 1);
        assert_eq!(hal.read32(uaddr + 0x18), 24);

        // 4. SetEnabled (op=5) + SetDirect (op=12) + SetCookieGate (op=8)
        stage_cmd(&hal, cmd_phys, 5, 4, 1, 0, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::SetEnabled)));
        stage_cmd(&hal, cmd_phys, 12, 5, 1, 0, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::SetDirect)));
        stage_cmd(&hal, cmd_phys, 8, 6, 1, 0, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::SetCookieGate)));

        // Classify hit -> Drop; verify MIB29 = (drops << 16) | hits
        assert_eq!(
            ft.classify(4, &[0xC000_022A, 0, 0, 0], &[0x0808_0808, 0, 0, 0]),
            FastTabAction::Drop
        );
        ft.sync_mibs(&hal);
        assert_eq!(hal.read32(regs::NPU_MIB_FT_COUNTERS), (1 << 16) | 1);

        // 5. SetKey (op=7) -> key_gen=1, key bytes never written back to cmd block
        let key = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        stage_cmd(&hal, cmd_phys, 7, 7, 0, 0, 0, [0; 4], key);
        hal.clear_log();
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::SetKey)));
        assert_eq!(hal.read32(uaddr + 0x10), 1); // key_gen
        for &(a, _) in hal.writes.borrow().iter() {
            assert!(!(a >= uaddr + 0x30 && a < uaddr + 0x40), "key bytes must never be written back");
        }
        // Verify SYN-cookie roundtrip
        let tuple = SynTuple {
            family: 4,
            src: [192, 0, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            dst: [198, 51, 100, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            sport: 12345,
            dport: 443,
        };
        let cookie = syn_cookie(&key, &tuple);
        assert!(ft.cookie_verify(&tuple, cookie.wrapping_add(1)));
        assert!(!ft.cookie_verify(&tuple, cookie.wrapping_add(2)));
        assert!(!ft.cookie_verify(&tuple, 0));

        // 6. GetStats (op=9) for FT_C_HITS
        stage_cmd(&hal, cmd_phys, 9, 8, FT_C_HITS as u32, 0, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::GetStats)));
        assert_eq!(hal.read32(uaddr + 0x10), 1);

        // 7. Delete (op=3) + PruneLens (op=11) + Flush (op=4)
        stage_cmd(&hal, cmd_phys, 3, 9, 4, 24, FT_DOM_ACL_SRC, [0xC000_0200, 0, 0, 0], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::Delete)));
        stage_cmd(&hal, cmd_phys, 11, 10, 0, 0, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::PruneLens)));
        stage_cmd(&hal, cmd_phys, 4, 11, 0, 0, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::Flush)));

        // 8. SetLayout (op=6) fails with EBUSY while enabled, succeeds after disable
        stage_cmd(&hal, cmd_phys, 6, 12, 16, 50, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Err(FastTabError::Busy)));
        assert_eq!(hal.read32(uaddr + 0x0C), FastTabError::Busy.to_wire_status());
        stage_cmd(&hal, cmd_phys, 5, 13, 0, 0, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::SetEnabled)));
        stage_cmd(&hal, cmd_phys, 6, 14, 16, 50, 0, [0; 4], [0; 16]);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Ok(FastTabOp::SetLayout)));
        assert_eq!(hal.read32(uaddr + 0x10), 16384);
    }

    #[test]
    fn fasttab_cmd_phys_window_security_guards() {
        // Only 64-byte aligned addresses inside 0x8414_0000..0x8418_0000 are permitted.
        assert!(cmd_phys_ok(0x8414_0000));
        assert!(cmd_phys_ok(0x8417_FFC0));
        assert!(!cmd_phys_ok(0));
        assert!(!cmd_phys_ok(0x8414_0004)); // unaligned
        assert!(!cmd_phys_ok(0x8400_0000)); // NPU firmware/stacks
        assert!(!cmd_phys_ok(0x8403_FFC0)); // NPU stacks
        assert!(!cmd_phys_ok(0x8404_0000)); // DP Arena (outside FT_CMD_WIN)
        assert!(!cmd_phys_ok(0x8413_FFC0)); // just below FT_CMD_WIN_BASE
        assert!(!cmd_phys_ok(0x8418_0000)); // AOT / private control pages
        assert!(!cmd_phys_ok(0x841A_7400)); // FastTable slab itself
        assert!(!cmd_phys_ok(0x841B_0000)); // .dram_bss

        let hal = RecordingFtHal::new();
        let mut ft = FastTable::new();
        ft.init(&hal, &hal);
        let prev_ack = hal.read32(regs::NPU_MIB_FT_ACK);

        // Out-of-window cmd_phys must be rejected AND must NOT update FT_ACK!
        hal.write32(regs::NPU_MIB_FT_CMD_PHYS, 0x8400_0040);
        hal.write32(regs::NPU_MIB_FT_DOORBELL, 99);
        assert_eq!(ft.poll_mib(&hal, &hal), Some(Err(FastTabError::BadArg)));
        assert_eq!(hal.read32(regs::NPU_MIB_FT_ACK), prev_ack);
    }

    #[test]
    fn fasttab_sram_hot_index_and_emlsr_pressure_hint_bounds() {
        assert!(core::mem::size_of::<FastTable>() <= regs::FASTTAB_SIZE as usize);
        assert_eq!(FASTTAB_SRAM_HOT_HEADS, 512);
        for h in [0u32, 1, 511, 512, 513, 0x1234_5678, 0xFFFF_FFFF] {
            let idx = sram_hot_bucket_index(h);
            assert!(idx < FASTTAB_SRAM_HOT_HEADS);
            assert_eq!(idx, (h as usize) & 511);
        }

        // Disabled table reports 0 pressure even if counters are non-zero.
        let mut ft = FastTable::new();
        ft.counters[FT_C_DROPS] = 50;
        let snap_disabled = ft.emlsr_pressure_hint();
        assert_eq!(snap_disabled.pressure_score, 0);
        assert_eq!(snap_disabled.drops, 50);

        // Enabled empty table reports 0 pressure.
        ft.counters[FT_C_DROPS] = 0;
        ft.set_enabled(1).unwrap();
        let snap_empty = ft.emlsr_pressure_hint();
        assert_eq!(snap_empty.pressure_score, 0);
        assert_eq!(snap_empty.active_entries, 0);

        // Moderate pressure: drops=10 (+10), bucket_full=2 (+8), egress_busy=5 (+10) -> 28.
        ft.insert(FT_DOM_ACL_SRC, 4, &[0xC000_0201, 0, 0, 0], 32).unwrap();
        ft.counters[FT_C_DROPS] = 10;
        ft.counters[FT_C_BUCKET_FULL] = 2;
        ft.counters[FT_C_COLLISIONS] = 3;
        ft.counters[FT_C_EGRESS_BUSY] = 5;
        ft.counters[FT_C_EGRESS_DROP] = 0;
        let snap_mid = ft.emlsr_pressure_hint();
        assert_eq!(snap_mid.active_entries, 1);
        assert_eq!(snap_mid.collisions, 3);
        assert_eq!(snap_mid.pressure_score, 28);

        // Saturated / extreme counters clamp cleanly to 100 without overflow.
        ft.counters[FT_C_DROPS] = u32::MAX;
        ft.counters[FT_C_BUCKET_FULL] = u32::MAX;
        ft.counters[FT_C_EGRESS_BUSY] = u32::MAX;
        ft.counters[FT_C_EGRESS_DROP] = u32::MAX;
        let snap_max = ft.emlsr_pressure_hint();
        assert_eq!(snap_max.pressure_score, 100);
    }

    #[test]
    fn w3_m4_windowed_pressure_recovery_flush_reset_and_sram_hot_heads() {
        let mut ft = FastTable::new();
        ft.set_enabled(1).unwrap();
        ft.insert(FT_DOM_ACL_SRC, 4, &[0xC000_0200, 0, 0, 0], 24).unwrap();

        // Sync .sram_hot hash heads and verify O(1) accelerated lookup matches exact lookup.
        let mut heads = [FASTTAB_SRAM_HOT_EMPTY; FASTTAB_SRAM_HOT_HEADS];
        ft.sync_sram_hot_heads(&mut heads);
        assert_eq!(
            ft.lookup_with_hot_heads(FT_DOM_ACL_SRC, 4, &[0xC000_022A, 0, 0, 0], &heads),
            Some(24)
        );
        assert_eq!(
            ft.lookup_with_hot_heads(FT_DOM_ACL_SRC, 4, &[0xCB00_7101, 0, 0, 0], &heads),
            None
        );

        // Generate > 20 drops + egress backpressure in window 1 -> high pressure score.
        for _ in 0..25 {
            assert_eq!(
                ft.classify(4, &[0xC000_022A, 0, 0, 0], &[0x0808_0808, 0, 0, 0]),
                FastTabAction::Drop
            );
        }
        ft.record_egress_busy();
        ft.record_egress_busy();
        ft.record_egress_drop();
        assert_eq!(ft.counter(FT_C_EGRESS_BUSY), 2);
        assert_eq!(ft.counter(FT_C_EGRESS_DROP), 1);

        // peek is read-only and does not consume the window; take consumes & advances baselines.
        let peeked = ft.peek_emlsr_pressure_hint();
        assert_eq!(peeked, 20 + 4 + 4);
        assert_eq!(ft.take_emlsr_pressure_hint(), 28);

        // Quiet window 2: no new drops/backpressure -> pressure naturally recovers to 0!
        assert_eq!(ft.peek_emlsr_pressure_hint(), 0);
        assert_eq!(ft.take_emlsr_pressure_hint(), 0);

        // New pressure followed by flush(0): counters & baselines reset cleanly to 0.
        ft.record_egress_drop();
        ft.record_egress_drop();
        assert_eq!(ft.peek_emlsr_pressure_hint(), 8);
        ft.flush(0).unwrap();
        assert_eq!(ft.counter(FT_C_DROPS), 0);
        assert_eq!(ft.counter(FT_C_EGRESS_DROP), 0);
        assert_eq!(ft.peek_emlsr_pressure_hint(), 0);
        ft.sync_sram_hot_heads(&mut heads);
        assert!(heads.iter().all(|&h| h == FASTTAB_SRAM_HOT_EMPTY));
    }

    #[test]
    fn exec_cmd_hot_heads_lookup_records_egress_drop_and_busy() {
        let mut ft = FastTable::new();
        ft.set_layout(16, 50).unwrap();
        ft.insert(FT_DOM_ACL_SRC, 4, &[0xC000_022A, 0, 0, 0], 32).unwrap();
        let mut heads = [FASTTAB_SRAM_HOT_EMPTY; FASTTAB_SRAM_HOT_HEADS];
        ft.sync_sram_hot_heads(&mut heads);

        // ACL lookup via hot_heads matches and records FT_C_EGRESS_DROP.
        let mut cmd = FastTabCmd {
            magic: FT_CMD_MAGIC,
            version: FT_VERSION,
            opcode: FastTabOp::Lookup as u16,
            status: 0,
            seq: 1,
            arg0: 4,
            arg1: 0,
            arg2: FT_DOM_ACL_SRC,
            result: 0,
            addr: [0xC000_022A, 0, 0, 0],
            key: [0; 16],
        };
        ft.exec_cmd_inner(&mut cmd, Some(&heads)).unwrap();
        assert_eq!(cmd.result, 1);
        assert_eq!(cmd.arg1, 32);
        assert_eq!(ft.counter(FT_C_EGRESS_DROP), 1);

        // Empty heads short-circuit lookup in O(1) with miss and no drop increment.
        let empty = [FASTTAB_SRAM_HOT_EMPTY; FASTTAB_SRAM_HOT_HEADS];
        cmd.seq = 2;
        ft.exec_cmd_inner(&mut cmd, Some(&empty)).unwrap();
        assert_eq!(cmd.result, 0);
        assert_eq!(ft.counter(FT_C_EGRESS_DROP), 1);

        // Fill a bucket until NoSpc -> FT_C_EGRESS_BUSY increments.
        let mut inserted_err = false;
        for ip in 1u32..512 {
            let mut ins = FastTabCmd {
                magic: FT_CMD_MAGIC,
                version: FT_VERSION,
                opcode: FastTabOp::Insert as u16,
                status: 0,
                seq: 10 + ip,
                arg0: 4,
                arg1: 32,
                arg2: FT_DOM_ACL_SRC,
                result: 0,
                addr: [0x0A00_0000 | ip, 0, 0, 0],
                key: [0; 16],
            };
            if ft.exec_cmd_inner(&mut ins, Some(&heads)) == Err(FastTabError::NoSpc) {
                inserted_err = true;
                break;
            }
        }
        assert!(inserted_err);
        assert!(ft.counter(FT_C_EGRESS_BUSY) >= 1);
    }

    #[test]
    fn ingest_egress_telemetry_deltas_updates_drops_and_window() {
        // Default cold-boot FastTable (FT_F_ENABLED == 0): NO set_enabled(1) bypass.
        let mut ft = FastTable::new();
        assert_eq!(ft.flags & FT_F_ENABLED, 0);
        ft.ingest_egress_telemetry_deltas(6, 4);
        assert_eq!(ft.counter(FT_C_EGRESS_BUSY), 6);
        assert_eq!(ft.counter(FT_C_EGRESS_DROP), 4);
        assert_eq!(ft.counter(FT_C_DROPS), 0);
        let hint = ft.take_emlsr_pressure_hint();
        // 6<<1 (12) + 4<<2 (16) = 28, strictly non-zero without FT_F_ENABLED.
        assert_eq!(hint, 28);
        // Idle window returns 0 without clearing cumulative counters.
        ft.ingest_egress_telemetry_deltas(0, 0);
        assert_eq!(ft.take_emlsr_pressure_hint(), 0);
        assert_eq!(ft.counter(FT_C_EGRESS_DROP), 4);
        assert_eq!(ft.counter(FT_C_DROPS), 0);
    }
}
