//! PPE FOE 16K (0x4000 entries) flow table, hashing, aging, and PPE0/PPE1 MMIO config.
//!
//! Reference: `ClankerNPU/npu_ppe.c`.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const FOE_ENTRIES: usize = 0x4000;
pub const FOE_INDEX_MASK: usize = FOE_ENTRIES - 1;
pub const FOE_BUCKET_WAYS: usize = 4;
pub const FOE_BUCKETS: usize = FOE_ENTRIES / FOE_BUCKET_WAYS;
pub const FOE_BUCKET_MASK: usize = FOE_BUCKETS - 1;

// PPE0 / PPE1 hardware register addresses (AN7581 dual-PPE)
pub const PPE0_CTRL: u32 = 0x1FB5_0E00;
pub const PPE0_CTRL2: u32 = 0x1FB5_0E04;
pub const PPE0_IPCHK_CFG: u32 = 0x1FB5_0E08;
pub const PPE0_IPCHK0: u32 = 0x1FB5_0E0C;
pub const PPE0_IPCHK1: u32 = 0x1FB5_0E10;
pub const PPE0_IPCHK2: u32 = 0x1FB5_0E14;
pub const PPE0_IPCHK3: u32 = 0x1FB5_0E18;
pub const PPE1_OFFSET: u32 = 0x1000;
pub const PPE0_HASH_SEED: u32 = 0x1FB5_0E44;
pub const PPE0_DFT_CPORT: u32 = 0x1FB5_0E48;
pub const PPE0_ENABLE: u32 = 0x1FB5_0E50;
pub const PPE0_ETYPE_EN: u32 = 0x1FB5_0E8C;
pub const PPE0_ETYPE_TBL: u32 = 0x1FB5_0ED0;
pub const PPE0_FOE_PAUSE: u32 = 0x1FB5_0F34;

const _: () = {
    assert!(FOE_ENTRIES == 16_384);
    assert!(FOE_ENTRIES.is_power_of_two());
    assert!(FOE_BUCKETS.is_power_of_two());
};

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum FoeState {
    Invalid = 0,
    Unbind = 1,
    Bind = 2,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct FoeKey {
    pub src_ip: u32,
    pub dst_ip: u32,
    pub src_port: u16,
    pub dst_port: u16,
    pub proto: u8,
}

impl FoeKey {
    pub const ZERO: Self = Self {
        src_ip: 0,
        dst_ip: 0,
        src_port: 0,
        dst_port: 0,
        proto: 0,
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct FoeEntry {
    pub key: FoeKey,
    pub state: FoeState,
    pub egress_port: u8,
    pub vlan_id: u16,
    pub last_seen_tick: u32,
    pub hit_count: u32,
}

impl FoeEntry {
    pub const EMPTY: Self = Self {
        key: FoeKey::ZERO,
        state: FoeState::Invalid,
        egress_port: 0,
        vlan_id: 0,
        last_seen_tick: 0,
        hit_count: 0,
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct PpeStats {
    pub lookups: u32,
    pub hits: u32,
    pub misses: u32,
    pub binds: u32,
    pub aged_out: u32,
    pub evictions: u32,
}

/// 16K-entry (0x4000) 4-way set-associative PPE FOE table.
///
/// Designed for static or caller-owned storage without heap allocation.
pub struct PpeFoeTable {
    entries: [FoeEntry; FOE_ENTRIES],
    hash_seed: u32,
    bind_age_ticks: u32,
    unbind_age_ticks: u32,
    active_count: u32,
    stats: PpeStats,
}

impl PpeFoeTable {
    pub const fn new(hash_seed: u32, bind_age_ticks: u32, unbind_age_ticks: u32) -> Self {
        Self {
            entries: [FoeEntry::EMPTY; FOE_ENTRIES],
            hash_seed,
            bind_age_ticks,
            unbind_age_ticks,
            active_count: 0,
            stats: PpeStats {
                lookups: 0,
                hits: 0,
                misses: 0,
                binds: 0,
                aged_out: 0,
                evictions: 0,
            },
        }
    }

    #[inline]
    pub fn stats(&self) -> PpeStats {
        self.stats
    }

    #[inline]
    pub fn active_count(&self) -> u32 {
        self.active_count
    }

    #[inline]
    pub fn hash_key(&self, key: &FoeKey) -> u32 {
        let mut h = mix32(self.hash_seed ^ (key.proto as u32));
        h = mix32(h ^ key.src_ip);
        h = mix32(h ^ key.dst_ip);
        let ports = ((key.src_port as u32) << 16) | (key.dst_port as u32);
        mix32(h ^ ports)
    }

    /// Map a 32-bit hash into a valid FOE 16K bucket base index (`0..0x3FFC`, step 4).
    #[inline]
    pub fn bucket_base(&self, hash: u32) -> usize {
        ((hash as usize) & FOE_BUCKET_MASK) * FOE_BUCKET_WAYS
    }

    /// Direct indexed access bounded strictly to `0..0x4000`.
    #[inline]
    pub fn get_entry(&self, idx: usize) -> Option<&FoeEntry> {
        self.entries.get(idx)
    }

    /// Lookup a flow in the 4-way bucket. Updates hit counter and timestamp on hit.
    pub fn lookup(&mut self, key: &FoeKey, now_tick: u32) -> Option<(usize, FoeEntry)> {
        self.stats.lookups = self.stats.lookups.wrapping_add(1);
        let base = self.bucket_base(self.hash_key(key));
        let mut way = 0usize;
        while way < FOE_BUCKET_WAYS {
            let idx = (base + way) & FOE_INDEX_MASK;
            if let Some(slot) = self.entries.get_mut(idx) {
                if slot.state != FoeState::Invalid && slot.key == *key {
                    slot.last_seen_tick = now_tick;
                    slot.hit_count = slot.hit_count.wrapping_add(1);
                    self.stats.hits = self.stats.hits.wrapping_add(1);
                    return Some((idx, *slot));
                }
            }
            way += 1;
        }
        self.stats.misses = self.stats.misses.wrapping_add(1);
        None
    }

    /// Insert or update a flow entry in its 4-way bucket.
    /// If all 4 ways are occupied, evicts the oldest entry in the bucket.
    pub fn insert_or_bind(
        &mut self,
        key: FoeKey,
        state: FoeState,
        egress_port: u8,
        vlan_id: u16,
        now_tick: u32,
    ) -> usize {
        let base = self.bucket_base(self.hash_key(&key));
        let mut free_idx: Option<usize> = None;
        let mut oldest_idx = base & FOE_INDEX_MASK;
        let mut oldest_age: u32 = 0;

        let mut way = 0usize;
        while way < FOE_BUCKET_WAYS {
            let idx = (base + way) & FOE_INDEX_MASK;
            if let Some(slot) = self.entries.get_mut(idx) {
                if slot.state != FoeState::Invalid && slot.key == key {
                    let was_bound = slot.state == FoeState::Bind;
                    slot.state = state;
                    slot.egress_port = egress_port;
                    slot.vlan_id = vlan_id;
                    slot.last_seen_tick = now_tick;
                    if !was_bound && state == FoeState::Bind {
                        self.stats.binds = self.stats.binds.wrapping_add(1);
                    }
                    return idx;
                }
                if slot.state == FoeState::Invalid {
                    if free_idx.is_none() {
                        free_idx = Some(idx);
                    }
                } else {
                    let age = now_tick.wrapping_sub(slot.last_seen_tick);
                    if way == 0 || age > oldest_age {
                        oldest_age = age;
                        oldest_idx = idx;
                    }
                }
            }
            way += 1;
        }

        let target = match free_idx {
            Some(idx) => {
                if state != FoeState::Invalid {
                    self.active_count = self.active_count.saturating_add(1);
                }
                idx
            }
            None => {
                self.stats.evictions = self.stats.evictions.wrapping_add(1);
                oldest_idx
            }
        };

        if let Some(slot) = self.entries.get_mut(target) {
            *slot = FoeEntry {
                key,
                state,
                egress_port,
                vlan_id,
                last_seen_tick: now_tick,
                hit_count: 0,
            };
            if state == FoeState::Bind {
                self.stats.binds = self.stats.binds.wrapping_add(1);
            }
        }
        target
    }

    /// Explicitly insert at a specific FOE index (`0..0x4000`) for boundary / direct-index management.
    pub fn write_at(&mut self, idx: usize, entry: FoeEntry) -> bool {
        if let Some(slot) = self.entries.get_mut(idx) {
            let was_active = slot.state != FoeState::Invalid;
            let now_active = entry.state != FoeState::Invalid;
            if !was_active && now_active {
                self.active_count = self.active_count.saturating_add(1);
            } else if was_active && !now_active {
                self.active_count = self.active_count.saturating_sub(1);
            }
            *slot = entry;
            true
        } else {
            false
        }
    }

    /// Bounded aging sweep over `[start_idx, start_idx + budget)` wrapping across `0x4000`.
    /// Returns the number of entries aged out in this sweep.
    pub fn age_sweep(&mut self, start_idx: usize, budget: usize, now_tick: u32) -> u32 {
        let count = if budget > FOE_ENTRIES {
            FOE_ENTRIES
        } else {
            budget
        };
        let mut expired = 0u32;
        let mut i = 0usize;
        while i < count {
            let idx = (start_idx.wrapping_add(i)) & FOE_INDEX_MASK;
            if let Some(slot) = self.entries.get_mut(idx) {
                let limit = match slot.state {
                    FoeState::Invalid => 0,
                    FoeState::Unbind => self.unbind_age_ticks,
                    FoeState::Bind => self.bind_age_ticks,
                };
                if limit > 0 && now_tick.wrapping_sub(slot.last_seen_tick) >= limit {
                    *slot = FoeEntry::EMPTY;
                    self.active_count = self.active_count.saturating_sub(1);
                    self.stats.aged_out = self.stats.aged_out.wrapping_add(1);
                    expired = expired.wrapping_add(1);
                }
            }
            i += 1;
        }
        expired
    }
}

/// Program PPE0 (and PPE1 on AN7581 family 14) IP protocol check & hash seed registers.
pub fn ppe_hw_init<H: MmioOps + CacheOps>(hal: &H, blacklist: bool, hash_seed: u32, wan_xsi: bool) {
    let chip_family = hal.read32(regs::CHIP_ID_REG) >> 16;
    let dual_ppe = chip_family == 14;

    hal.write32(PPE0_IPCHK0, 0);
    hal.write32(PPE0_IPCHK1, 0);
    hal.write32(PPE0_IPCHK2, 0);
    hal.write32(PPE0_IPCHK3, 0);
    if dual_ppe {
        hal.write32(PPE0_IPCHK0 + PPE1_OFFSET, 0);
        hal.write32(PPE0_IPCHK1 + PPE1_OFFSET, 0);
        hal.write32(PPE0_IPCHK2 + PPE1_OFFSET, 0);
        hal.write32(PPE0_IPCHK3 + PPE1_OFFSET, 0);
    }

    if blacklist {
        hal.write32(PPE0_IPCHK_CFG, 0x000F_000F);
        hal.rmw32(PPE0_CTRL2, 0, 0x1_0000);
        hal.write32(PPE0_IPCHK0, 0x0429_1106); // IPIP, IPv6, UDP, TCP
        hal.write32(PPE0_IPCHK1, 0x0000_3A01); // ICMPv6, ICMP
        if dual_ppe {
            hal.write32(PPE0_IPCHK_CFG + PPE1_OFFSET, 0x000F_000F);
            hal.rmw32(PPE0_CTRL2 + PPE1_OFFSET, 0, 0x1_0000);
            hal.write32(PPE0_IPCHK0 + PPE1_OFFSET, 0x0429_1106);
            hal.write32(PPE0_IPCHK1 + PPE1_OFFSET, 0x0000_3A01);
        }
    } else {
        hal.write32(PPE0_IPCHK_CFG, 0x0007_0007);
        hal.rmw32(PPE0_CTRL2, 0x1_0000, 0);
        hal.write32(PPE0_IPCHK0, 0x0000_322F); // ESP, GRE
        if dual_ppe {
            hal.write32(PPE0_IPCHK_CFG + PPE1_OFFSET, 0x0007_0007);
            hal.rmw32(PPE0_CTRL2 + PPE1_OFFSET, 0x1_0000, 0);
            hal.write32(PPE0_IPCHK0 + PPE1_OFFSET, 0x0000_322F);
        }
    }

    hal.write32(PPE0_HASH_SEED, hash_seed);
    let dft_cport = if wan_xsi { 349_440 } else { 1_280 };
    hal.write32(PPE0_DFT_CPORT, dft_cport);
    if dual_ppe {
        hal.write32(PPE0_HASH_SEED + PPE1_OFFSET, hash_seed);
        hal.write32(PPE0_DFT_CPORT + PPE1_OFFSET, dft_cport);
    }
    hal.fence_rw();
}

/// Program one PPE ethertype parser slot (`idx` in `0..16`).
pub fn ppe_ethertype_set<H: MmioOps>(
    hal: &H,
    idx: u32,
    enable: bool,
    outer: bool,
    ethertype: u16,
) -> bool {
    if idx > 15 {
        return false;
    }
    let chip_family = hal.read32(regs::CHIP_ID_REG) >> 16;
    let bit = 1u32 << if outer { idx + 16 } else { idx };
    let en = if enable {
        hal.rmw32(PPE0_ETYPE_EN, 0, bit)
    } else {
        hal.rmw32(PPE0_ETYPE_EN, bit, 0)
    };
    if chip_family == 14 {
        hal.write32(PPE0_ETYPE_EN + PPE1_OFFSET, en);
    }

    let shift = 16 * (idx & 1);
    let reg = PPE0_ETYPE_TBL + 4 * (idx >> 1);
    let val = hal.rmw32(reg, 0xFFFFu32 << shift, (ethertype as u32) << shift);
    if chip_family == 14 {
        hal.write32(reg + PPE1_OFFSET, val);
    }
    true
}

#[inline]
const fn mix32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    x
}
