//! FastTable 16 KiB SipHash-2-4 ACL Engine (Hart 5).
//!
//! Aligned with `ClankerNPU/npu_fasttab.h` and `npu_fasttab.c`:
//! - Strict 16 KiB window at `FASTTAB_PHYS = 0x841A7400` (uncached alias `FASTTAB_BASE = 0x441A7400`,
//!   `FASTTAB_SIZE = 0x4000`):
//!   - `+0x0000..+0x0100` (256 B): Header (`"FT16"`, version, generation, active counts, stats, SipHash key)
//!   - `+0x0100..+0x26C0` (9,664 B): 302 IPv4 buckets × 4 ways × 8 B (`tag_hi: u32`, `meta: u32`)
//!   - `+0x26C0..+0x3AC0` (5,120 B): 80 IPv6 buckets × 4 ways × 16 B (`tag: u64`, `meta: u32`, `hits: u32`)
//!   - Total = 15,040 B <= 16,384 B (`0x4000`), enforced by compile-time assertions on both layout and `size_of::<FastTable>()`.
//! - 64-byte command block parsed from DRAM (`0x84000000..0x841FFFFF`, 64-byte aligned)
//! - MIB handshake: `MIB17` (FT_CAP), `MIB18` (FT_CMD_PHYS), `MIB19` (FT_DOORBELL),
//!   `MIB20` (FT_ACK), `MIB28` (FT_STATE), `MIB29` (FT_COUNTERS)
//! - Strictly `#![no_std]`, `#![forbid(unsafe_code)]`, zero panics, zero heap.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const FT_HDR_MAGIC: u32 = 0x4654_3136; // "FT16"
pub const FT_CAP_MAGIC: u32 = 0x4654_0001; // "FT" + v1
pub const FT_CMD_MAGIC: u32 = 0x4654_4331; // "FTC1"
pub const FT_VERSION: u32 = 1;
pub const FT_CMD_BYTES: u32 = 64;

pub const FT_HDR_BYTES: u32 = 0x0100; // 256 B
pub const FT_V4_BUCKETS: usize = 302;
pub const FT_V6_BUCKETS: usize = 80;
pub const FT_WAYS: usize = 4;
pub const FT_V4_ENTRY_BYTES: u32 = 8;
pub const FT_V6_ENTRY_BYTES: u32 = 16;
pub const FT_V4_TABLE_OFF: u32 = FT_HDR_BYTES;
pub const FT_V6_TABLE_OFF: u32 =
    FT_V4_TABLE_OFF + (FT_V4_BUCKETS as u32) * (FT_WAYS as u32) * FT_V4_ENTRY_BYTES;
pub const FT_TOTAL_WINDOW_BYTES: u32 =
    FT_V6_TABLE_OFF + (FT_V6_BUCKETS as u32) * (FT_WAYS as u32) * FT_V6_ENTRY_BYTES;

pub const FT_ACK_OK: u32 = 0x0000_0000;
pub const FT_ACK_ERR_BAD_ADDR: u32 = 0xE001_0000;
pub const FT_ACK_ERR_BAD_MAGIC: u32 = 0xE002_0000;
pub const FT_ACK_ERR_BAD_VER: u32 = 0xE003_0000;
pub const FT_ACK_ERR_BAD_OP: u32 = 0xE004_0000;
pub const FT_ACK_ERR_FULL: u32 = 0xE005_0000;
pub const FT_ACK_ERR_NOT_FOUND: u32 = 0xE006_0000;

#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum FastTabAction {
    Allow = 0,
    Drop = 1,
    MarkDscp = 2,
    RateLimit = 3,
}

impl FastTabAction {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v & 0x03 {
            0 => Self::Allow,
            1 => Self::Drop,
            2 => Self::MarkDscp,
            _ => Self::RateLimit,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(u32)]
pub enum FastTabOp {
    Nop = 0,
    AddV4 = 1,
    DelV4 = 2,
    AddV6 = 3,
    DelV6 = 4,
    Flush = 5,
    SetKey = 6,
    GetStats = 7,
}

impl FastTabOp {
    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Nop),
            1 => Some(Self::AddV4),
            2 => Some(Self::DelV4),
            3 => Some(Self::AddV6),
            4 => Some(Self::DelV6),
            5 => Some(Self::Flush),
            6 => Some(Self::SetKey),
            7 => Some(Self::GetStats),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum FastTabError {
    BadAlignmentOrRange,
    BadMagic,
    BadVersion,
    BadOpcode,
    BucketFull,
    NotFound,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct FastTabDecision {
    pub matched: bool,
    pub action: FastTabAction,
    pub dscp_or_tag: u8,
    pub rule_id: u16,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct FastTabCmd {
    pub magic: u32,
    pub version: u32,
    pub op: u32,
    pub seq: u32,
    pub src_ip: [u32; 4],
    pub dst_ip: [u32; 4],
    pub ports: u32,
    pub proto_act: u32,
    pub rule_id: u32,
    pub extra: u32,
}

/// Compact 8-byte IPv4 entry matching the 16 KiB DRAM window layout.
/// `meta` bit layout: `[0]=valid | [2:1]=action | [8:3]=dscp | [15:9]=proto_lo | [31:16]=rule_id`.
#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(C)]
struct V4Entry {
    tag_hi: u32,
    meta: u32,
}

impl V4Entry {
    const fn empty() -> Self {
        Self { tag_hi: 0, meta: 0 }
    }
    #[inline]
    const fn is_valid(self) -> bool {
        (self.meta & 1) != 0
    }
    #[inline]
    const fn pack_meta(action: FastTabAction, dscp: u8, proto: u8, rule_id: u16) -> u32 {
        1u32 | (((action as u32) & 3) << 1)
            | (((dscp as u32) & 0x3F) << 3)
            | (((proto as u32) & 0x7F) << 9)
            | ((rule_id as u32) << 16)
    }
    #[inline]
    const fn action(self) -> FastTabAction {
        FastTabAction::from_u8(((self.meta >> 1) & 3) as u8)
    }
    #[inline]
    const fn dscp(self) -> u8 {
        ((self.meta >> 3) & 0x3F) as u8
    }
    #[inline]
    const fn proto_lo(self) -> u8 {
        ((self.meta >> 9) & 0x7F) as u8
    }
    #[inline]
    const fn rule_id(self) -> u16 {
        (self.meta >> 16) as u16
    }
}

/// Compact 16-byte IPv6 entry matching the 16 KiB DRAM window layout.
#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(C)]
struct V6Entry {
    tag: u64,
    meta: u32,
    hits: u32,
}

impl V6Entry {
    const fn empty() -> Self {
        Self { tag: 0, meta: 0, hits: 0 }
    }
    #[inline]
    const fn is_valid(self) -> bool {
        (self.meta & 1) != 0
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct FastTabStats {
    pub generation: u32,
    pub active_v4: u32,
    pub active_v6: u32,
    pub hits: u32,
    pub drops: u32,
    pub misses: u32,
    pub bad_cmd_rejects: u32,
    pub last_doorbell: u32,
}

/// Validates command physical address: 64-byte aligned and strictly within
/// `0x84000000..0x841FFFFF` with room for a 64-byte block.
#[inline]
pub const fn cmd_phys_ok(phys: u32) -> bool {
    (phys & (FT_CMD_BYTES - 1)) == 0
        && phys >= regs::DRAM_WINDOW_BASE
        && phys <= (regs::DRAM_WINDOW_END - FT_CMD_BYTES)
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

pub fn siphash24_words(k0: u64, k1: u64, words: &[u64]) -> u64 {
    let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
    let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0;
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;

    let mut i = 0usize;
    while i < words.len() {
        let m = match words.get(i) {
            Some(&w) => w,
            None => 0,
        };
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
        i += 1;
    }

    let b = ((words.len() as u64) << 3) << 56;
    v3 ^= b;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;

    v2 ^= 0xff;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);

    v0 ^ v1 ^ v2 ^ v3
}

pub struct FastTable {
    k0: u64,
    k1: u64,
    v4: [[V4Entry; FT_WAYS]; FT_V4_BUCKETS],
    v6: [[V6Entry; FT_WAYS]; FT_V6_BUCKETS],
    generation: u32,
    active_v4: u32,
    active_v6: u32,
    hits: u32,
    drops: u32,
    misses: u32,
    bad_cmd_rejects: u32,
    last_doorbell: u32,
}

// Compile-time proof: both the DRAM window layout and the in-memory `FastTable` fit strictly within 16 KiB (`0x4000`).
const _: () = {
    assert!(core::mem::size_of::<V4Entry>() == FT_V4_ENTRY_BYTES as usize);
    assert!(core::mem::size_of::<V6Entry>() == FT_V6_ENTRY_BYTES as usize);
    assert!(FT_TOTAL_WINDOW_BYTES <= regs::FASTTAB_SIZE);
    assert!(core::mem::size_of::<FastTable>() <= regs::FASTTAB_SIZE as usize);
};

impl FastTable {
    pub const fn new() -> Self {
        Self {
            k0: 0x0706_0504_0302_0100,
            k1: 0x0f0e_0d0c_0b0a_0908,
            v4: [[V4Entry::empty(); FT_WAYS]; FT_V4_BUCKETS],
            v6: [[V6Entry::empty(); FT_WAYS]; FT_V6_BUCKETS],
            generation: 1,
            active_v4: 0,
            active_v6: 0,
            hits: 0,
            drops: 0,
            misses: 0,
            bad_cmd_rejects: 0,
            last_doorbell: 0,
        }
    }

    #[inline]
    const fn v4_slot_addr(bucket: usize, way: usize) -> u32 {
        regs::FASTTAB_BASE + FT_V4_TABLE_OFF + ((bucket * FT_WAYS + way) as u32) * FT_V4_ENTRY_BYTES
    }

    #[inline]
    const fn v6_slot_addr(bucket: usize, way: usize) -> u32 {
        regs::FASTTAB_BASE + FT_V6_TABLE_OFF + ((bucket * FT_WAYS + way) as u32) * FT_V6_ENTRY_BYTES
    }

    /// Writes the 256-byte FastTable header to the fixed 16 KiB DRAM window (`FASTTAB_BASE = 0x441A7400`).
    pub fn sync_window_header<M: MmioOps, C: CacheOps>(&self, mmio: &M, cache: &C) {
        let base = regs::FASTTAB_BASE;
        mmio.write32(base + 0x00, FT_HDR_MAGIC);
        mmio.write32(base + 0x04, FT_VERSION);
        mmio.write32(base + 0x08, self.generation);
        mmio.write32(base + 0x0C, self.active_v4);
        mmio.write32(base + 0x10, self.active_v6);
        mmio.write32(base + 0x14, self.hits);
        mmio.write32(base + 0x18, self.drops);
        mmio.write32(base + 0x1C, self.misses);
        mmio.write32(base + 0x20, self.k0 as u32);
        mmio.write32(base + 0x24, (self.k0 >> 32) as u32);
        mmio.write32(base + 0x28, self.k1 as u32);
        mmio.write32(base + 0x2C, (self.k1 >> 32) as u32);
        mmio.write32(base + 0x30, regs::FASTTAB_PHYS);
        mmio.write32(base + 0x34, regs::FASTTAB_SIZE);
        cache.fence_rw();
    }

    #[inline]
    fn write_v4_slot<M: MmioOps>(&self, mmio: &M, bucket: usize, way: usize, e: V4Entry) {
        let addr = Self::v4_slot_addr(bucket, way);
        mmio.write32(addr, e.tag_hi);
        mmio.write32(addr + 4, e.meta);
    }

    #[inline]
    fn write_v6_slot<M: MmioOps>(&self, mmio: &M, bucket: usize, way: usize, e: V6Entry) {
        let addr = Self::v6_slot_addr(bucket, way);
        mmio.write32(addr, e.tag as u32);
        mmio.write32(addr + 4, (e.tag >> 32) as u32);
        mmio.write32(addr + 8, e.meta);
        mmio.write32(addr + 12, e.hits);
    }

    #[inline]
    fn clear_window_slots<M: MmioOps>(&self, mmio: &M) {
        let base = regs::FASTTAB_BASE;
        let mut off = FT_HDR_BYTES;
        while off < regs::FASTTAB_SIZE {
            mmio.write32(base + (off as u32), 0);
            off += 4;
        }
    }

    pub fn init<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) {
        self.flush();
        self.clear_window_slots(mmio);
        self.last_doorbell = mmio.read32(regs::NPU_MIB_FT_DOORBELL);
        mmio.write32(regs::NPU_MIB_FT_CAP, FT_CAP_MAGIC);
        mmio.write32(regs::NPU_MIB_FT_ACK, FT_ACK_OK);
        self.sync_window_header(mmio, cache);
        self.sync_mibs(mmio);
        cache.fence_rw();
    }

    pub fn flush(&mut self) {
        let mut b = 0usize;
        while b < FT_V4_BUCKETS {
            if let Some(bucket) = self.v4.get_mut(b) {
                let mut w = 0usize;
                while w < FT_WAYS {
                    if let Some(slot) = bucket.get_mut(w) { *slot = V4Entry::empty(); }
                    w += 1;
                }
            }
            b += 1;
        }
        let mut b6 = 0usize;
        while b6 < FT_V6_BUCKETS {
            if let Some(bucket) = self.v6.get_mut(b6) {
                let mut w = 0usize;
                while w < FT_WAYS {
                    if let Some(slot) = bucket.get_mut(w) { *slot = V6Entry::empty(); }
                    w += 1;
                }
            }
            b6 += 1;
        }
        self.active_v4 = 0;
        self.active_v6 = 0;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn set_key(&mut self, k0: u64, k1: u64) {
        self.k0 = k0;
        self.k1 = k1;
        self.flush();
    }

    #[inline]
    fn hash_v4(&self, src_ip: u32, dst_ip: u32, src_port: u16, dst_port: u16, proto: u8) -> (usize, u32) {
        let w0 = ((src_ip as u64) << 32) | (dst_ip as u64);
        let w1 = ((src_port as u64) << 24) | ((dst_port as u64) << 8) | (proto as u64);
        let h = siphash24_words(self.k0, self.k1, &[w0, w1]);
        ((h as usize) % FT_V4_BUCKETS, (h >> 32) as u32)
    }

    #[inline]
    fn hash_v6(&self, src_ip: [u32; 4], dst_ip: [u32; 4], src_port: u16, dst_port: u16, proto: u8) -> (usize, u64) {
        let w0 = ((src_ip[0] as u64) << 32) | (src_ip[1] as u64);
        let w1 = ((src_ip[2] as u64) << 32) | (src_ip[3] as u64);
        let w2 = ((dst_ip[0] as u64) << 32) | (dst_ip[1] as u64);
        let w3 = ((dst_ip[2] as u64) << 32) | (dst_ip[3] as u64);
        let w4 = ((src_port as u64) << 24) | ((dst_port as u64) << 8) | (proto as u64);
        let h = siphash24_words(self.k0, self.k1, &[w0, w1, w2, w3, w4]);
        ((h as usize) % FT_V6_BUCKETS, h)
    }

    pub fn insert_v4(
        &mut self, src_ip: u32, dst_ip: u32, src_port: u16, dst_port: u16,
        proto: u8, action: FastTabAction, dscp: u8, rule_id: u16,
    ) -> Result<(usize, usize), FastTabError> {
        let (idx, tag_hi) = self.hash_v4(src_ip, dst_ip, src_port, dst_port, proto);
        let meta = V4Entry::pack_meta(action, dscp, proto, rule_id);
        let bucket = match self.v4.get_mut(idx) {
            Some(b) => b,
            None => return Err(FastTabError::BucketFull),
        };
        let mut free_way: Option<usize> = None;
        let mut w = 0usize;
        while w < FT_WAYS {
            if let Some(e) = bucket.get_mut(w) {
                if e.is_valid() && e.tag_hi == tag_hi && e.proto_lo() == (proto & 0x7F) {
                    e.meta = meta;
                    self.generation = self.generation.wrapping_add(1);
                    return Ok((idx, w));
                }
                if !e.is_valid() && free_way.is_none() { free_way = Some(w); }
            }
            w += 1;
        }
        if let Some(fw) = free_way {
            if let Some(e) = bucket.get_mut(fw) {
                *e = V4Entry { tag_hi, meta };
                self.active_v4 = self.active_v4.saturating_add(1);
                self.generation = self.generation.wrapping_add(1);
                return Ok((idx, fw));
            }
        }
        Err(FastTabError::BucketFull)
    }

    pub fn remove_v4(&mut self, src_ip: u32, dst_ip: u32, src_port: u16, dst_port: u16, proto: u8) -> Result<(usize, usize), FastTabError> {
        let (idx, tag_hi) = self.hash_v4(src_ip, dst_ip, src_port, dst_port, proto);
        if let Some(bucket) = self.v4.get_mut(idx) {
            let mut w = 0usize;
            while w < FT_WAYS {
                if let Some(e) = bucket.get_mut(w) {
                    if e.is_valid() && e.tag_hi == tag_hi && e.proto_lo() == (proto & 0x7F) {
                        *e = V4Entry::empty();
                        self.active_v4 = self.active_v4.saturating_sub(1);
                        self.generation = self.generation.wrapping_add(1);
                        return Ok((idx, w));
                    }
                }
                w += 1;
            }
        }
        Err(FastTabError::NotFound)
    }

    pub fn insert_v6(
        &mut self, src_ip: [u32; 4], dst_ip: [u32; 4], src_port: u16, dst_port: u16,
        proto: u8, action: FastTabAction, dscp: u8, rule_id: u16,
    ) -> Result<(usize, usize), FastTabError> {
        let (idx, tag) = self.hash_v6(src_ip, dst_ip, src_port, dst_port, proto);
        let meta = V4Entry::pack_meta(action, dscp, proto, rule_id);
        let bucket = match self.v6.get_mut(idx) {
            Some(b) => b,
            None => return Err(FastTabError::BucketFull),
        };
        let mut free_way: Option<usize> = None;
        let mut w = 0usize;
        while w < FT_WAYS {
            if let Some(e) = bucket.get_mut(w) {
                if e.is_valid() && e.tag == tag {
                    e.meta = meta;
                    self.generation = self.generation.wrapping_add(1);
                    return Ok((idx, w));
                }
                if !e.is_valid() && free_way.is_none() { free_way = Some(w); }
            }
            w += 1;
        }
        if let Some(fw) = free_way {
            if let Some(e) = bucket.get_mut(fw) {
                *e = V6Entry { tag, meta, hits: 0 };
                self.active_v6 = self.active_v6.saturating_add(1);
                self.generation = self.generation.wrapping_add(1);
                return Ok((idx, fw));
            }
        }
        Err(FastTabError::BucketFull)
    }

    pub fn remove_v6(&mut self, src_ip: [u32; 4], dst_ip: [u32; 4], src_port: u16, dst_port: u16, proto: u8) -> Result<(usize, usize), FastTabError> {
        let (idx, tag) = self.hash_v6(src_ip, dst_ip, src_port, dst_port, proto);
        if let Some(bucket) = self.v6.get_mut(idx) {
            let mut w = 0usize;
            while w < FT_WAYS {
                if let Some(e) = bucket.get_mut(w) {
                    if e.is_valid() && e.tag == tag {
                        *e = V6Entry::empty();
                        self.active_v6 = self.active_v6.saturating_sub(1);
                        self.generation = self.generation.wrapping_add(1);
                        return Ok((idx, w));
                    }
                }
                w += 1;
            }
        }
        Err(FastTabError::NotFound)
    }

    pub fn lookup_v4(&mut self, src_ip: u32, dst_ip: u32, src_port: u16, dst_port: u16, proto: u8) -> FastTabDecision {
        let (idx, tag_hi) = self.hash_v4(src_ip, dst_ip, src_port, dst_port, proto);
        if let Some(bucket) = self.v4.get(idx) {
            let mut w = 0usize;
            while w < FT_WAYS {
                if let Some(&e) = bucket.get(w) {
                    if e.is_valid() && e.tag_hi == tag_hi && e.proto_lo() == (proto & 0x7F) {
                        let act = e.action();
                        self.hits = self.hits.wrapping_add(1);
                        if act == FastTabAction::Drop {
                            self.drops = self.drops.wrapping_add(1);
                        }
                        return FastTabDecision { matched: true, action: act, dscp_or_tag: e.dscp(), rule_id: e.rule_id() };
                    }
                }
                w += 1;
            }
        }
        self.misses = self.misses.wrapping_add(1);
        FastTabDecision { matched: false, action: FastTabAction::Allow, dscp_or_tag: 0, rule_id: 0 }
    }

    pub fn lookup_v6(&mut self, src_ip: [u32; 4], dst_ip: [u32; 4], src_port: u16, dst_port: u16, proto: u8) -> FastTabDecision {
        let (idx, tag) = self.hash_v6(src_ip, dst_ip, src_port, dst_port, proto);
        if let Some(bucket) = self.v6.get_mut(idx) {
            let mut w = 0usize;
            while w < FT_WAYS {
                if let Some(e) = bucket.get_mut(w) {
                    if e.is_valid() && e.tag == tag {
                        e.hits = e.hits.wrapping_add(1);
                        let act = FastTabAction::from_u8(((e.meta >> 1) & 3) as u8);
                        self.hits = self.hits.wrapping_add(1);
                        if act == FastTabAction::Drop {
                            self.drops = self.drops.wrapping_add(1);
                        }
                        return FastTabDecision {
                            matched: true,
                            action: act,
                            dscp_or_tag: ((e.meta >> 3) & 0x3F) as u8,
                            rule_id: (e.meta >> 16) as u16,
                        };
                    }
                }
                w += 1;
            }
        }
        self.misses = self.misses.wrapping_add(1);
        FastTabDecision { matched: false, action: FastTabAction::Allow, dscp_or_tag: 0, rule_id: 0 }
    }

    pub fn read_cmd_block<M: MmioOps, C: CacheOps>(mmio: &M, cache: &C, cmd_phys: u32) -> Result<FastTabCmd, FastTabError> {
        if !cmd_phys_ok(cmd_phys) {
            return Err(FastTabError::BadAlignmentOrRange);
        }
        cache.dcache_inv_range(cmd_phys, FT_CMD_BYTES);
        let cmd = FastTabCmd {
            magic: mmio.read32(cmd_phys),
            version: mmio.read32(cmd_phys + 4),
            op: mmio.read32(cmd_phys + 8),
            seq: mmio.read32(cmd_phys + 12),
            src_ip: [mmio.read32(cmd_phys + 16), mmio.read32(cmd_phys + 20), mmio.read32(cmd_phys + 24), mmio.read32(cmd_phys + 28)],
            dst_ip: [mmio.read32(cmd_phys + 32), mmio.read32(cmd_phys + 36), mmio.read32(cmd_phys + 40), mmio.read32(cmd_phys + 44)],
            ports: mmio.read32(cmd_phys + 48),
            proto_act: mmio.read32(cmd_phys + 52),
            rule_id: mmio.read32(cmd_phys + 56),
            extra: mmio.read32(cmd_phys + 60),
        };
        if cmd.magic != FT_CMD_MAGIC { return Err(FastTabError::BadMagic); }
        if cmd.version != FT_VERSION { return Err(FastTabError::BadVersion); }
        Ok(cmd)
    }

    pub fn poll_mib<M: MmioOps, C: CacheOps>(&mut self, mmio: &M, cache: &C) -> Option<Result<FastTabOp, FastTabError>> {
        let doorbell = mmio.read32(regs::NPU_MIB_FT_DOORBELL);
        if doorbell == self.last_doorbell {
            return None;
        }
        self.last_doorbell = doorbell;

        let cmd_phys = mmio.read32(regs::NPU_MIB_FT_CMD_PHYS);
        let cmd = match Self::read_cmd_block(mmio, cache, cmd_phys) {
            Ok(c) => c,
            Err(err) => {
                self.bad_cmd_rejects = self.bad_cmd_rejects.wrapping_add(1);
                let ack = match err {
                    FastTabError::BadAlignmentOrRange => FT_ACK_ERR_BAD_ADDR,
                    FastTabError::BadMagic => FT_ACK_ERR_BAD_MAGIC,
                    FastTabError::BadVersion => FT_ACK_ERR_BAD_VER,
                    _ => FT_ACK_ERR_BAD_OP,
                } | (doorbell & 0xFFFF);
                mmio.write32(regs::NPU_MIB_FT_ACK, ack);
                self.sync_mibs(mmio);
                cache.fence_rw();
                return Some(Err(err));
            }
        };

        let op = match FastTabOp::from_u32(cmd.op) {
            Some(o) => o,
            None => {
                self.bad_cmd_rejects = self.bad_cmd_rejects.wrapping_add(1);
                mmio.write32(regs::NPU_MIB_FT_ACK, FT_ACK_ERR_BAD_OP | (doorbell & 0xFFFF));
                self.sync_mibs(mmio);
                cache.fence_rw();
                return Some(Err(FastTabError::BadOpcode));
            }
        };

        let src_port = (cmd.ports >> 16) as u16;
        let dst_port = (cmd.ports & 0xFFFF) as u16;
        let proto = (cmd.proto_act & 0xFF) as u8;
        let action = FastTabAction::from_u8(((cmd.proto_act >> 8) & 0xFF) as u8);
        let dscp = ((cmd.proto_act >> 16) & 0xFF) as u8;
        let rule_id = (cmd.rule_id & 0xFFFF) as u16;

        let res = match op {
            FastTabOp::Nop | FastTabOp::GetStats => Ok(()),
            FastTabOp::AddV4 => match self.insert_v4(cmd.src_ip[0], cmd.dst_ip[0], src_port, dst_port, proto, action, dscp, rule_id) {
                Ok((b, w)) => {
                    if let Some(&e) = self.v4.get(b).and_then(|bk| bk.get(w)) {
                        self.write_v4_slot(mmio, b, w, e);
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            },
            FastTabOp::DelV4 => match self.remove_v4(cmd.src_ip[0], cmd.dst_ip[0], src_port, dst_port, proto) {
                Ok((b, w)) => {
                    self.write_v4_slot(mmio, b, w, V4Entry::empty());
                    Ok(())
                }
                Err(e) => Err(e),
            },
            FastTabOp::AddV6 => match self.insert_v6(cmd.src_ip, cmd.dst_ip, src_port, dst_port, proto, action, dscp, rule_id) {
                Ok((b, w)) => {
                    if let Some(&e) = self.v6.get(b).and_then(|bk| bk.get(w)) {
                        self.write_v6_slot(mmio, b, w, e);
                    }
                    Ok(())
                }
                Err(e) => Err(e),
            },
            FastTabOp::DelV6 => match self.remove_v6(cmd.src_ip, cmd.dst_ip, src_port, dst_port, proto) {
                Ok((b, w)) => {
                    self.write_v6_slot(mmio, b, w, V6Entry::empty());
                    Ok(())
                }
                Err(e) => Err(e),
            },
            FastTabOp::Flush => {
                self.flush();
                self.clear_window_slots(mmio);
                Ok(())
            }
            FastTabOp::SetKey => {
                let k0 = ((cmd.src_ip[0] as u64) << 32) | (cmd.src_ip[1] as u64);
                let k1 = ((cmd.src_ip[2] as u64) << 32) | (cmd.src_ip[3] as u64);
                self.set_key(k0, k1);
                self.clear_window_slots(mmio);
                Ok(())
            }
        };

        let ack_code = match res {
            Ok(()) => FT_ACK_OK | (doorbell & 0xFFFF),
            Err(FastTabError::BucketFull) => FT_ACK_ERR_FULL | (doorbell & 0xFFFF),
            Err(FastTabError::NotFound) => FT_ACK_ERR_NOT_FOUND | (doorbell & 0xFFFF),
            Err(_) => FT_ACK_ERR_BAD_OP | (doorbell & 0xFFFF),
        };
        mmio.write32(regs::NPU_MIB_FT_ACK, ack_code);
        self.sync_window_header(mmio, cache);
        self.sync_mibs(mmio);
        cache.fence_rw();

        match res {
            Ok(()) => Some(Ok(op)),
            Err(e) => Some(Err(e)),
        }
    }

    pub fn sync_mibs<M: MmioOps>(&self, mmio: &M) {
        let total_entries = (self.active_v4.saturating_add(self.active_v6)) & 0xFFFF;
        let state = ((self.generation & 0xFFFF) << 16) | total_entries;
        let counters = ((self.hits & 0xFFFF) << 16) | (self.drops & 0xFFFF);
        mmio.write32(regs::NPU_MIB_FT_STATE, state);
        mmio.write32(regs::NPU_MIB_FT_COUNTERS, counters);
    }

    pub const fn stats(&self) -> FastTabStats {
        FastTabStats {
            generation: self.generation,
            active_v4: self.active_v4,
            active_v6: self.active_v6,
            hits: self.hits,
            drops: self.drops,
            misses: self.misses,
            bad_cmd_rejects: self.bad_cmd_rejects,
            last_doorbell: self.last_doorbell,
        }
    }
}
