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
pub const PPE1_CTRL: u32 = 0x1FB5_1E00;
pub const PPE1_CTRL2: u32 = 0x1FB5_1E04;
pub const PPE0_MISC: u32 = 0x1FB5_0E1C;
pub const PPE1_MISC: u32 = 0x1FB5_1E1C;
pub const PPE0_BNDR: u32 = 0x1FB5_0E28;
pub const PPE0_BIND_LMT0: u32 = 0x1FB5_0E2C;
pub const PPE0_BIND_LMT1: u32 = 0x1FB5_0E30;
pub const PPE0_KA: u32 = 0x1FB5_0E34;
pub const PPE0_UNB_AGE: u32 = 0x1FB5_0E38;
pub const PPE0_BND_AGE0: u32 = 0x1FB5_0E3C;
pub const PPE0_BND_AGE1: u32 = 0x1FB5_0E40;
pub const PPE0_HASH_SEED: u32 = 0x1FB5_0E44;
pub const PPE0_DFT_CPORT: u32 = 0x1FB5_0E48;
pub const PPE0_ENABLE: u32 = 0x1FB5_0E50;
pub const PPE1_ENABLE: u32 = 0x1FB5_1E50;
pub const PPE0_PARSER: u32 = 0x1FB5_0E88;
pub const PPE1_PARSER: u32 = 0x1FB5_1E88;
pub const PPE0_ETYPE_EN: u32 = 0x1FB5_0E8C;
pub const PPE0_ETYPE_TBL: u32 = 0x1FB5_0ED0;
pub const PPE0_FLT_BASE: u32 = 0x1FB5_0F00;
pub const PPE1_FLT_BASE: u32 = 0x1FB5_1F00;
pub const PPE0_RAM_CTRL: u32 = 0x1FB5_0F1C;
pub const PPE0_RAM_ENTRY: u32 = 0x1FB5_0F20;
pub const PPE1_RAM_CTRL: u32 = 0x1FB5_1F1C;
pub const PPE1_RAM_ENTRY: u32 = 0x1FB5_1F20;
pub const PPE0_FOE_PAUSE: u32 = 0x1FB5_0F34;
pub const GDM_BASE: u32 = 0x1FB5_0000;
pub const GDM_PARSE0: u32 = 0x1FB5_0280;
pub const PPE_QDMA0: u32 = 0x1FB5_0500;
pub const PPE_QDMA_MTU: u32 = 0x1FB5_0514;
pub const PPE_QDMA1: u32 = 0x1FB5_1500;
pub const PPE_QDMA2: u32 = 0x1FB5_2500;
pub const PPE_QDMA_EXTRA: u32 = 0x1FB5_1100;

pub const PPE_TB_SIZE: u32 = 0x0400_0000;
pub const PPE_TB_SIZE_PPE1: u32 = 0x0300_0000;
pub const PPE_TB_ENTRIES: u32 = 0x4000;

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

/// Hardware PPE0/PPE1 HWNAT mailbox controller (`ClankerNPU/npu_ppe.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PpeHwnatController {
    pub cds: u8,
    pub xpon_hal_api_ng: u8,
    pub wan_xsi: u8,
    pub ct_joyme4: u8,
    pub max_packet_2000: u8,
    pub ppe_type: u32,
    pub wan_mode: u32,
    pub ae_wan_sel: u32,
    pub ready: bool,
}

impl PpeHwnatController {
    pub const fn new() -> Self {
        Self {
            cds: 0,
            xpon_hal_api_ng: 0,
            wan_xsi: 0,
            ct_joyme4: 0,
            max_packet_2000: 0,
            ppe_type: 0,
            wan_mode: 0,
            ae_wan_sel: 0,
            ready: false,
        }
    }

    #[inline(always)]
    fn is_modern_family(chip_rev: u32) -> bool {
        chip_rev == 10 || chip_rev == 12 || chip_rev == 14 || chip_rev == 15 || chip_rev == 16
    }

    #[inline(never)]
    fn ppe_qdma_config<H: MmioOps>(&self, hal: &H, enable: bool) {
        let chip_rev = hal.read32(regs::CHIP_ID_REG) >> 16;
        let (v1, v2, v3, v4, v5, v6, port) = if !enable {
            (
                5u32,
                0u32,
                0u32,
                0u32,
                0u32,
                if self.wan_xsi == 0 { 0u32 } else { 5u32 },
                0u32,
            )
        } else {
            let v1 = if self.wan_xsi == 0 {
                if chip_rev == 14 && (hal.read32(PPE1_CTRL) & 1) != 0 {
                    8u32
                } else {
                    4u32
                }
            } else {
                3u32
            };
            let v5 = if chip_rev == 14 || chip_rev == 16 {
                4u32
            } else {
                0u32
            };
            (v1, 64u32, 1024u32, 0x4000u32, v5, 4u32, 4u32)
        };

        let q0 = (hal.read32(PPE_QDMA0) & 0xFFFF_FF00) | port | v2;
        hal.write32(PPE_QDMA0, (q0 & 0xFFFF_00FF) | v3 | v4);

        if self.wan_mode != 1 && (self.wan_xsi as u32 | self.ae_wan_sel) == 0 {
            let q1 = v1 | (hal.read32(PPE_QDMA1) & 0xFFFF_FFF0);
            let q1 = (v1 << 4) | (q1 & 0xFFFF_FF0F);
            hal.write32(PPE_QDMA1, ((v1 << 8) & 0xFFFF_0FFF) | (q1 & 0xFFFF_00FF) | (v1 << 12));
        }

        if chip_rev == 10 {
            let qe = (hal.read32(PPE_QDMA_EXTRA) & 0xFFFF_FFF0) | v6;
            hal.write32(
                PPE_QDMA_EXTRA,
                (v6 << 12) | ((v6 << 8) & 0xFFFF_0FFF) | ((v6 << 4) & 0xFFFF_00FF) | (qe & 0xFFFF_000F),
            );
        }

        if chip_rev == 14 || chip_rev == 16 {
            let mut q2 = v5 | (hal.read32(PPE_QDMA2) & 0xFFFF_FFF0);
            q2 = (v5 << 4) | (q2 & 0xFFFF_FF0F);
            q2 = (v5 << 8) | (q2 & 0xFFFF_F0FF);
            hal.write32(PPE_QDMA2, (v5 << 12) | (q2 & 0xFFFF_0FFF));
        }

        let dft_cport = if self.wan_xsi != 0 { 349_440 } else { 1_280 };
        hal.write32(PPE0_DFT_CPORT, dft_cport);
        if chip_rev == 14 {
            hal.write32(PPE0_DFT_CPORT + PPE1_OFFSET, dft_cport);
        }
    }

    #[inline(never)]
    fn ppe_tb_sel<H: MmioOps>(hal: &H, sel: u32, chip_rev: u32) {
        if Self::is_modern_family(chip_rev) {
            let e0 = (hal.read32(PPE0_ENABLE) & !0xF0) | ((sel << 4) & 0xFF);
            hal.write32(PPE0_ENABLE, (e0 & 0xFFFF_0FFF) | 0x1000);
            if chip_rev == 14 {
                let e1 = (hal.read32(PPE1_ENABLE) & !0xF0) | ((sel << 4) & 0xFF);
                hal.write32(PPE1_ENABLE, (e1 & 0xFFFF_0FFF) | 0x1000);
            }
        }
        let e0 = (hal.read32(PPE0_ENABLE) & 0xFF0F_FFFF) | ((sel << 20) & 0x00F0_0000);
        if chip_rev == 12 || chip_rev == 14 || chip_rev == 15 || chip_rev == 16 {
            hal.write32(PPE0_ENABLE, (e0 & 0x0FFF_FFFF) | 0x3000_0000);
        } else {
            hal.write32(PPE0_ENABLE, e0);
        }
    }

    #[inline(never)]
    fn ppe_enable_config<H: MmioOps>(&self, hal: &H, sel: u32, chip_rev: u32) {
        if Self::is_modern_family(chip_rev) {
            if chip_rev == 12 || chip_rev == 15 {
                hal.rmw32(PPE0_ENABLE, 0, 0x0101_0001);
            } else {
                hal.rmw32(PPE0_ENABLE, 0x1_0000, 1);
                if chip_rev == 14 {
                    hal.rmw32(PPE1_ENABLE, 0x1_0000, 1);
                }
            }
            hal.rmw32(PPE0_ENABLE, 0, 0x100);
            if chip_rev == 14 {
                hal.rmw32(PPE1_ENABLE, 0, 0x100);
            }

            hal.rmw32(PPE0_MISC, 0x0700_0000, PPE_TB_SIZE);
            if chip_rev == 14 && (hal.read32(PPE1_CTRL) & 1) != 0 {
                hal.rmw32(PPE0_MISC, 0x0700_0000, PPE_TB_SIZE_PPE1);
                hal.rmw32(PPE1_MISC, 0x0700_0000, PPE_TB_SIZE_PPE1);
            }
        }

        if chip_rev == 14 && (hal.read32(PPE1_CTRL) & 1) != 0 {
            hal.rmw32(PPE0_MISC, 7, 4);
            hal.rmw32(PPE1_MISC, 7, 5);
        } else {
            hal.rmw32(PPE0_MISC, 7, 6);
        }

        Self::ppe_tb_sel(hal, sel, chip_rev);
        hal.write32(PPE0_HASH_SEED, 0x1234_5678);
        if chip_rev == 14 {
            hal.write32(PPE0_HASH_SEED + PPE1_OFFSET, 0x1234_5678);
        }

        if Self::is_modern_family(chip_rev) {
            hal.rmw32(PPE0_MISC, 8, 0);
            if chip_rev == 14 {
                hal.rmw32(PPE1_MISC, 8, 0);
            }
        } else {
            match self.ppe_type {
                1 => {
                    hal.rmw32(PPE0_MISC, 0, 0x1_0000);
                }
                2 => {
                    hal.rmw32(PPE0_MISC, 0x1_0008, 0);
                }
                3 => {
                    hal.rmw32(PPE0_MISC, 0x1_0000, 8);
                }
                _ => {}
            }
        }

        hal.rmw32(PPE0_MISC, 0, 0x30);
        if chip_rev == 14 {
            hal.rmw32(PPE1_MISC, 0, 0x30);
        }
    }

    #[inline(never)]
    fn ppe_flow_timer_config<H: MmioOps>(hal: &H, off: u32) {
        hal.rmw32(PPE0_MISC + off, 0, 0x180);
        hal.rmw32(PPE0_UNB_AGE + off, 0xFFFF_00FF, 0x03E8_0003);
        hal.rmw32(PPE0_MISC + off, 0, 0xE00);
        hal.rmw32(PPE0_BND_AGE0 + off, 0x7FFF_7FFF, 0x000F_003C);
        hal.rmw32(PPE0_BND_AGE1 + off, 0x7FFF_7FFF, 0x0005_003C);
        hal.rmw32(PPE0_MISC + off, 0, 0x3000);
        hal.rmw32(PPE0_KA + off, 0xFFFF_FFFF, 0x0101_0001);
        hal.rmw32(PPE0_BIND_LMT1 + off, 0x00FF_3FFF, 0x0001_1F40);
        hal.rmw32(PPE0_BIND_LMT0 + off, 0x3FFF_3FFF, 0x0FA0_0FA0);
        hal.write32(PPE0_BNDR + off, 0x001E_001E);
    }

    #[inline(never)]
    fn tunnel_init<H: MmioOps + CacheOps>(&self, hal: &H) {
        let chip_rev = hal.read32(regs::CHIP_ID_REG) >> 16;

        if chip_rev == 10 || chip_rev == 12 {
            hal.rmw32(0x1FB5_0FF0, 0x0080_0F7F, 0);
        }

        if Self::is_modern_family(chip_rev) {
            hal.rmw32(PPE0_CTRL, 0, 0x40);
            hal.rmw32(PPE0_MISC, 0x1000_0000, 0x3000);
            if chip_rev == 10 {
                hal.rmw32(0x1FB5_0FF0, 1, 0);
            }
            if chip_rev == 14 {
                hal.rmw32(PPE1_CTRL, 0, 0x40);
                hal.rmw32(PPE1_MISC, 0x1000_0000, 0x0800_3000);
            }
        }

        ppe_hw_init(hal, true, 0x1234_5678, self.wan_xsi != 0);

        // Parser & ethertype config
        let mut parser = if Self::is_modern_family(chip_rev) {
            0x7Fu32
        } else {
            0x7Du32
        };
        if chip_rev == 12 || chip_rev == 14 || chip_rev == 15 || chip_rev == 16 {
            parser |= 0x10_0000;
        }
        parser |= 0xF00;
        if Self::is_modern_family(chip_rev) {
            parser = (parser & !0x2_0000) | 0x1_0000;
            if chip_rev == 12 || chip_rev == 14 || chip_rev == 15 || chip_rev == 16 {
                parser |= 0xC_0000;
            }
            hal.write32(PPE0_PARSER, parser);
            if chip_rev == 14 {
                hal.write32(PPE1_PARSER, parser);
            }
            let cfg = hal.read32(GDM_BASE) >> 16;
            ppe_ethertype_set(hal, 0, true, false, 0x8100);
            ppe_ethertype_set(hal, 1, true, false, 0x88A8);
            if cfg != 0x8100 && cfg != 0x88A8 {
                ppe_ethertype_set(hal, 2, true, false, cfg as u16);
            }
            if self.cds == 0 {
                ppe_ethertype_set(hal, 3, true, false, 0x0800);
                ppe_ethertype_set(hal, 4, true, false, 0x86DD);
            }
        } else {
            hal.write32(PPE0_PARSER, parser);
            let cfg = hal.read32(GDM_BASE) >> 16;
            hal.write32(GDM_PARSE0, 1);
            hal.rmw32(GDM_PARSE0 + 0x04, 0, 1);
            hal.rmw32(GDM_PARSE0 + 0x10, 0xFFFF, 0x8100);
            hal.rmw32(GDM_PARSE0 + 0x04, 0, 2);
            hal.rmw32(GDM_PARSE0 + 0x10, 0x88A8_0000, 0x88A8_0000);
            if cfg != 0x8100 && cfg != 0x88A8 {
                hal.rmw32(GDM_PARSE0 + 0x04, 0, 4);
                hal.rmw32(GDM_PARSE0 + 0x14, 0xFFFF, cfg & 0xFFFF);
            }
            if self.cds == 0 {
                hal.rmw32(GDM_PARSE0 + 0x04, 0, 0x18);
                hal.rmw32(GDM_PARSE0 + 0x14, 0, 0x0800_0000);
                hal.rmw32(GDM_PARSE0 + 0x18, 0xFFFF, 0x86DD);
            }
        }

        if (self.cds | self.xpon_hal_api_ng) != 0 {
            if Self::is_modern_family(chip_rev) {
                ppe_ethertype_set(hal, 4, false, false, 0x86DD);
            } else {
                hal.rmw32(GDM_PARSE0 + 0x04, 0x18, 0);
                hal.rmw32(GDM_PARSE0 + 0x14, 0, 0x0800_0000);
                hal.rmw32(GDM_PARSE0 + 0x18, 0xFFFF, 0x86DD);
            }
        }

        if !Self::is_modern_family(chip_rev) {
            hal.write32(PPE0_FOE_PAUSE, 51);
        }

        // Filter config
        if chip_rev == 12 || chip_rev == 14 || chip_rev == 15 || chip_rev == 16 {
            hal.write32(PPE0_FLT_BASE + 0x04, 131_336_144);
            hal.write32(PPE0_FLT_BASE + 0x08, 131_860_440);
            hal.write32(PPE0_FLT_BASE + 0x0C, 132_384_736);
            hal.write32(PPE0_FLT_BASE + 0x10, 2024);
            if chip_rev == 14 {
                hal.write32(PPE1_FLT_BASE + 0x04, 131_336_144);
                hal.write32(PPE1_FLT_BASE + 0x08, 131_860_440);
                hal.write32(PPE1_FLT_BASE + 0x0C, 132_384_736);
                hal.write32(PPE1_FLT_BASE + 0x10, 2024);
            }
        } else {
            hal.write32(PPE0_FLT_BASE + 0x0C, 131_336_144);
            hal.write32(PPE0_FLT_BASE + 0x10, 131_860_440);
            hal.write32(PPE0_FLT_BASE + 0x14, 2016);
        }
        let mtu_bits = if self.max_packet_2000 != 0 {
            0x0FA4_0000
        } else {
            0x06A4_0000
        };
        hal.rmw32(PPE_QDMA_MTU, 0, mtu_bits);

        // GDM egress config
        let egr = (hal.read32(PPE0_CTRL2) & 0x1_0000)
            | match self.ppe_type {
                1 => 0x8000,
                3 => 0x06A0_F7C0,
                _ => 0x0620_B0C0,
            };
        hal.write32(PPE0_CTRL2, egr);
        if chip_rev == 14 {
            hal.write32(PPE1_CTRL2, egr);
        }

        self.ppe_enable_config(hal, 0, chip_rev);

        if chip_rev == 11 {
            hal.write32(0x1FB5_0EF4, 3_146_112);
            hal.write32(0x1FB5_0EF0, 268_445_184);
        }

        Self::ppe_flow_timer_config(hal, 0);
        if chip_rev == 14 {
            Self::ppe_flow_timer_config(hal, PPE1_OFFSET);
        }

        // PPE forwarding control bits (enables PPE0_CTRL/PPE1_CTRL bit 0 and sets CTRL2 non-zero)
        let ctrl_set = if chip_rev == 12 || chip_rev == 14 || chip_rev == 15 || chip_rev == 16 {
            0x0003_9343
        } else if chip_rev == 10 || chip_rev == 11 {
            0x0000_9343
        } else {
            0x0000_1343
        };
        hal.rmw32(PPE0_CTRL, 0x3C, ctrl_set);
        hal.rmw32(PPE0_CTRL2, 0x0002_00C0, 0x0018_0000);
        if chip_rev == 14 {
            hal.rmw32(PPE1_CTRL, 0x3C, ctrl_set);
            hal.rmw32(PPE1_CTRL2, 0x0002_00C0, 0x0018_0000);
        }

        if chip_rev == 15 || chip_rev == 16 {
            hal.write32(0x1FB5_0E58, 0x0140_4082);
        }

        self.ppe_qdma_config(hal, true);
        hal.fence_rw();
    }

    #[inline(never)]
    pub fn handle_hwnat_init<H: MmioOps + CacheOps>(&mut self, hal: &H, words: &[u32]) -> u16 {
        let w2 = words.get(2).copied().unwrap_or(0);
        let w3 = words.get(3).copied().unwrap_or(0);
        self.cds = (w2 & 0xFF) as u8;
        self.xpon_hal_api_ng = ((w2 >> 8) & 0xFF) as u8;
        self.wan_xsi = ((w2 >> 16) & 0xFF) as u8;
        self.ct_joyme4 = ((w2 >> 24) & 0xFF) as u8;
        self.max_packet_2000 = (w3 & 0xFF) as u8;
        self.ppe_type = words.get(4).copied().unwrap_or(0);
        self.wan_mode = words.get(5).copied().unwrap_or(0);
        self.ae_wan_sel = words.get(6).copied().unwrap_or(0);
        self.ready = true;
        self.tunnel_init(hal);
        1
    }

    #[inline(never)]
    pub fn handle_hwnat_deinit<H: MmioOps + CacheOps>(&mut self, hal: &H) -> u16 {
        let chip_rev = hal.read32(regs::CHIP_ID_REG) >> 16;
        self.ppe_qdma_config(hal, false);
        if !Self::is_modern_family(chip_rev) {
            hal.rmw32(PPE0_FOE_PAUSE, 1, 0);
        }

        let ctrl_clr = if chip_rev == 12 || chip_rev == 14 || chip_rev == 15 || chip_rev == 16 {
            0x0003_9363
        } else if chip_rev == 10 {
            0x0000_9363
        } else {
            0x0000_1363
        };
        let ctrl_set = if chip_rev == 11 { 0x800C } else { 0x000C };

        hal.rmw32(PPE0_CTRL, ctrl_clr | 0x10, ctrl_set);
        if chip_rev == 14 {
            hal.rmw32(PPE1_CTRL, ctrl_clr | 0x10, ctrl_set);
        }

        let c2 = hal.read32(PPE0_CTRL2) & 0x1_0000;
        hal.write32(PPE0_CTRL2, c2);
        if chip_rev == 14 {
            hal.write32(PPE1_CTRL2, c2);
        }

        hal.rmw32(PPE0_MISC, 0x0F80, 0);
        if chip_rev == 14 {
            hal.rmw32(PPE1_MISC, 0x0F80, 0);
        }

        self.ready = false;
        hal.fence_rw();
        1
    }

    /// NPU private DRAM low slice (firmware + 8x16 KiB stacks): offset `[0x0400_0000, 0x0404_0000)`.
    const NPU_PRIV_DRAM_LO_START: u32 = 0x0400_0000;
    const NPU_PRIV_DRAM_LO_END: u32 = 0x0404_0000;
    /// NPU private DRAM high slice (`FT_CMD_WIN` `0x0414_0000..0x0418_0000` + AOT/control/BSS `0x0418_0000..0x0420_0000`).
    const NPU_PRIV_DRAM_HI_START: u32 = 0x0414_0000;
    const NPU_PRIV_DRAM_HI_END: u32 = 0x0420_0000;

    #[inline(always)]
    fn ppe_tbl_cmd<H: MmioOps + CacheOps>(hal: &H, reg: u32, cmd: u32) -> Result<(), ()> {
        hal.wmb();
        hal.write32(reg, cmd);
        let mut n = 10u32;
        while n > 0 {
            let val = hal.read32(reg);
            if val == u32::MAX {
                return Err(());
            }
            if (val & 0x8000_0000) != 0 {
                return Ok(());
            }
            n -= 1;
        }
        Ok(())
    }

    #[inline(never)]
    pub fn handle_hwnat_api<H: MmioOps + CacheOps>(&self, hal: &H, words: &[u32]) -> u16 {
        let (sub_func, size, data) = match (words.get(2), words.get(3), words.get(4)) {
            (Some(&sf), Some(&sz), Some(&d)) => (sf, sz, d),
            _ => return 0,
        };
        let chip_rev = hal.read32(regs::CHIP_ID_REG) >> 16;
        let ppe1_en = chip_rev == 14 && (hal.read32(PPE1_CTRL) & 1) != 0;

        let ok = match sub_func {
            0 | 1 => {
                // Validate host DMA source address for 80-byte FOE entry copy:
                // - non-zero, not bus-hang sentinel (u32::MAX), 4-byte aligned
                // - off = data & 0x3FFF_FFFF must not wrap the 1 GiB DRAM alias (off <= 0x4000_0000 - 80)
                // - must not overlap NPU private firmware/stacks [0x0400_0000, 0x0404_0000)
                //   or NPU private FT_CMD_WIN/AOT/control pages/BSS [0x0414_0000, 0x0420_0000).
                let off = data & 0x3FFF_FFFF;
                let off_end = off.saturating_add(80);
                let hits_npu_private = (off < Self::NPU_PRIV_DRAM_LO_END
                    && off_end > Self::NPU_PRIV_DRAM_LO_START)
                    || (off < Self::NPU_PRIV_DRAM_HI_END
                        && off_end > Self::NPU_PRIV_DRAM_HI_START);
                if size != 80
                    || data == 0
                    || data == u32::MAX
                    || (data & 3) != 0
                    || off > 0x4000_0000 - 80
                    || hits_npu_private
                {
                    false
                } else {
                    let win = if sub_func == 0 {
                        PPE1_RAM_ENTRY
                    } else {
                        PPE0_RAM_ENTRY
                    };
                    // Match ClankerNPU/npu_ppe.c:853 unconditionally: host DMA
                    // addresses (<0x4000_0000 or >=0x8000_0000) map into NPU DRAM alias.
                    let src = off | regs::NPU_ADDR_MASK;
                    hal.rmb();
                    let mut byte_off = 0u32;
                    while byte_off < 80 {
                        hal.write32(win.wrapping_add(byte_off), hal.read32(src.wrapping_add(byte_off)));
                        byte_off += 4;
                    }
                    hal.wmb();
                    true
                }
            }
            2 => {
                if size != 4 {
                    false
                } else {
                    let cmd = ((data << 8) & 0x00FF_FF00) | 3;
                    let reg = if ppe1_en && data >= 0x2000 {
                        PPE1_RAM_CTRL
                    } else {
                        PPE0_RAM_CTRL
                    };
                    Self::ppe_tbl_cmd(hal, reg, cmd).is_ok()
                }
            }
            3 => {
                if size != PPE_TB_ENTRIES && size != 0x2000 {
                    false
                } else {
                    let mut i = 0u32;
                    let mut all_ok = true;
                    while i < size {
                        let cmd = (i << 8) | 3;
                        let rc = if ppe1_en && i >= 0x2000 {
                            hal.write32(PPE1_RAM_ENTRY, 0);
                            Self::ppe_tbl_cmd(hal, PPE1_RAM_CTRL, cmd)
                        } else {
                            hal.write32(PPE0_RAM_ENTRY, 0);
                            Self::ppe_tbl_cmd(hal, PPE0_RAM_CTRL, cmd)
                        };
                        if rc.is_err() {
                            all_ok = false;
                            break;
                        }
                        i += 1;
                    }
                    all_ok
                }
            }
            _ => false,
        };

        hal.fence_rw();
        if ok { 1 } else { 0 }
    }

    /// Unified PPE mailbox `func_id` dispatcher aligned with `ClankerNPU/npu_ppe.c:967-986`.
    ///
    /// Never blocks the host mailbox: every known or unknown `func_id` returns a bounded
    /// status code immediately so `MboxHw::mbox_isr` always sets `DONE_BIT` (preventing
    /// Load 2018 host hang recurrence).
    /// - `1`: `HWNAT_INIT` -> programs PPE0/PPE1 + QDMA, returns `1`
    /// - `2`: `HWNAT_DEINIT` -> disables forwarding & clears `CTRL2`, returns `1`
    /// - `3`: `HWNAT_API` -> FOE RAM read/write/commit/flush, returns `1` or `0`
    /// - `4`: `FlowStatsSetup` -> returns `0`
    /// - `5`: `L4sSetup` -> returns `1`
    /// - `0` or unknown -> returns `0`
    #[inline(never)]
    pub fn handle_mbox_func_id<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        func_id: u32,
        words: &[u32],
    ) -> u16 {
        // Match ClankerNPU/npu_ppe.c:950: require `func_type == 1` (`words[0] == 1`).
        if words.first().copied().unwrap_or(0) != 1 {
            return 0;
        }
        match func_id {
            1 => self.handle_hwnat_init(hal, words),
            2 => self.handle_hwnat_deinit(hal),
            3 => self.handle_hwnat_api(hal, words),
            4 => 0,
            5 => 1,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    struct MockPpeHal(RefCell<BTreeMap<u32, u32>>);

    impl MockPpeHal {
        fn new(chip_family: u32) -> Self {
            let mut m = BTreeMap::new();
            m.insert(regs::CHIP_ID_REG, chip_family << 16);
            m.insert(GDM_BASE, 0x0800_0000);
            Self(RefCell::new(m))
        }
    }

    impl MmioOps for MockPpeHal {
        fn read32(&self, addr: u32) -> u32 {
            let val = *self.0.borrow().get(&addr).unwrap_or(&0);
            if addr == PPE0_RAM_CTRL || addr == PPE1_RAM_CTRL {
                val | 0x8000_0000
            } else {
                val
            }
        }
        fn write32(&self, addr: u32, val: u32) {
            self.0.borrow_mut().insert(addr, val);
        }
    }

    impl CacheOps for MockPpeHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    #[test]
    fn hwnat_init_api_and_deinit_program_an7581_dual_ppe() {
        let hal = MockPpeHal::new(14);
        let mut ppe = PpeHwnatController::new();
        let words = [1, 1, 0, 0, 2, 1, 0];
        assert_eq!(ppe.handle_hwnat_init(&hal, &words), 1);
        assert!(ppe.ready);
        assert_ne!(hal.read32(PPE0_CTRL) & 1, 0);
        assert_ne!(hal.read32(PPE1_CTRL) & 1, 0);
        assert_ne!(hal.read32(PPE0_CTRL2), 0);
        assert_ne!(hal.read32(PPE1_CTRL2), 0);
        assert_eq!(hal.read32(PPE0_DFT_CPORT), 1_280);
        assert_ne!(hal.read32(PPE_QDMA0) & 0x44, 0);
        assert_eq!(hal.read32(PPE_QDMA2) & 0xFFFF, 0x4444);

        let src_dram = 0x8410_0000u32;
        for w in 0..20u32 {
            hal.write32(0x4410_0000 + (w << 2), 0xA000_0000 + w);
        }
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 1, 80, src_dram]), 1);
        assert_eq!(hal.read32(PPE0_RAM_ENTRY + 76), 0xA000_0013);
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 0, 80, src_dram]), 1);
        assert_eq!(hal.read32(PPE1_RAM_ENTRY + 76), 0xA000_0013);
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 2, 4, 0x2005]), 1);
        assert_eq!(hal.read32(PPE1_RAM_CTRL) & 0x7FFF_FFFF, (0x2005 << 8) | 3);
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 3, 0x4000, 0]), 1);

        assert_eq!(ppe.handle_hwnat_deinit(&hal), 1);
        assert!(!ppe.ready);
        assert_eq!(hal.read32(PPE0_CTRL) & 1, 0);
        assert_eq!(hal.read32(PPE1_CTRL) & 1, 0);
    }

    #[test]
    fn hwnat_api_low_dma_alias_and_alignment_guards() {
        let hal = MockPpeHal::new(14);
        let mut ppe = PpeHwnatController::new();
        assert_eq!(ppe.handle_hwnat_init(&hal, &[1, 1, 0, 0, 3, 1, 0]), 1);

        // Low host DMA address (< 0x4000_0000) must map into NPU 0x4000_0000 alias window.
        let low_dma = 0x0410_0000u32;
        for w in 0..20u32 {
            hal.write32(0x4410_0000 + (w << 2), 0xBEEF_0000 + w);
        }
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 1, 80, low_dma]), 1);
        assert_eq!(hal.read32(PPE0_RAM_ENTRY), 0xBEEF_0000);
        assert_eq!(hal.read32(PPE0_RAM_ENTRY + 76), 0xBEEF_0013);

        // Null and unaligned pointers must be rejected safely.
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 1, 80, 0]), 0);
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 1, 80, 0x0410_0002]), 0);
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 1, 76, low_dma]), 0);
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 9, 80, low_dma]), 0);
    }

    #[test]
    fn tunnel_init_chip_rev_15_and_16_programs_extra_reg() {
        for rev in [15u32, 16u32] {
            let hal = MockPpeHal::new(rev);
            let mut ppe = PpeHwnatController::new();
            assert_eq!(ppe.handle_hwnat_init(&hal, &[1, 1, 0, 0, 3, 1, 0]), 1);
            assert_eq!(hal.read32(0x1FB5_0E58), 0x0140_4082);
        }
    }

    #[test]
    fn hwnat_chip_rev_12_14_15_16_matrix_and_deinit_restore() {
        for rev in [12u32, 14, 15, 16] {
            let hal = MockPpeHal::new(rev);
            let mut ppe = PpeHwnatController::new();

            // HWNAT_INIT must set PPE0_CTRL bit 0 and non-zero PPE0_CTRL2 (plus PPE1 on rev 14).
            assert_eq!(ppe.handle_mbox_func_id(&hal, 1, &[1, 1, 0, 0, 2, 1, 0]), 1);
            assert!(ppe.ready);
            assert_ne!(hal.read32(PPE0_CTRL) & 1, 0, "rev {rev}: PPE0_CTRL bit 0");
            assert_ne!(hal.read32(PPE0_CTRL2) & !0x1_0000, 0, "rev {rev}: PPE0_CTRL2 egress bits");
            if rev == 14 {
                assert_ne!(hal.read32(PPE1_CTRL) & 1, 0, "rev 14: PPE1_CTRL bit 0");
                assert_ne!(hal.read32(PPE1_CTRL2) & !0x1_0000, 0, "rev 14: PPE1_CTRL2 egress bits");
            } else {
                assert_eq!(hal.read32(PPE1_CTRL) & 1, 0, "rev {rev}: PPE1 must remain untouched");
            }
            if rev == 15 || rev == 16 {
                assert_eq!(hal.read32(0x1FB5_0E58), 0x0140_4082);
            }

            // HWNAT_DEINIT must clear forwarding bit 0 and clear CTRL2 egress bits (preserving only blacklist bit 0x1_0000).
            assert_eq!(ppe.handle_mbox_func_id(&hal, 2, &[1, 2]), 1);
            assert!(!ppe.ready);
            assert_eq!(hal.read32(PPE0_CTRL) & 1, 0, "rev {rev}: PPE0_CTRL bit 0 cleared");
            assert_eq!(
                hal.read32(PPE0_CTRL2) & !0x1_0000,
                0,
                "rev {rev}: PPE0_CTRL2 egress bits restored to 0"
            );
            if rev == 14 {
                assert_eq!(hal.read32(PPE1_CTRL) & 1, 0, "rev 14: PPE1_CTRL bit 0 cleared");
                assert_eq!(
                    hal.read32(PPE1_CTRL2) & !0x1_0000,
                    0,
                    "rev 14: PPE1_CTRL2 egress bits restored to 0"
                );
            }

            // Verify DEINIT restores CTRL2 to exact 0 when blacklist mode is disabled.
            ppe_hw_init(&hal, false, 0x1234_5678, false);
            assert_eq!(ppe.handle_mbox_func_id(&hal, 2, &[1, 2]), 1);
            assert_eq!(hal.read32(PPE0_CTRL2), 0, "rev {rev}: PPE0_CTRL2 exact 0");
            if rev == 14 {
                assert_eq!(hal.read32(PPE1_CTRL2), 0, "rev 14: PPE1_CTRL2 exact 0");
            }
        }
    }

    #[test]
    fn hwnat_mbox_func_id_full_dispatch_low_high_dma_and_cycles() {
        let hal = MockPpeHal::new(14);
        let mut ppe = PpeHwnatController::new();

        // Reject func_type != 1 (words[0] != 1) cleanly without modifying state.
        assert_eq!(ppe.handle_mbox_func_id(&hal, 1, &[]), 0);
        assert_eq!(ppe.handle_mbox_func_id(&hal, 1, &[0, 1, 0, 0, 3, 1, 0]), 0);
        assert!(!ppe.ready);

        // Repeated INIT -> API (low & high DMA) -> FlowStats -> L4S -> DEINIT cycles
        for cycle in 0..4u32 {
            assert_eq!(ppe.handle_mbox_func_id(&hal, 0, &[1, 0]), 0);
            assert_eq!(ppe.handle_mbox_func_id(&hal, 1, &[1, 1, 0, 0, 3, 1, 0]), 1);
            assert!(ppe.ready);

            // Low DMA (< 0x4000_0000) and High DMA (>= 0x4000_0000 & >= 0x8000_0000)
            for &(dma_addr, seed) in &[
                (0x0411_0000u32, 0x1100_0000u32 | cycle),
                (0x4411_0000u32, 0x2200_0000u32 | cycle),
                (0x8411_0000u32, 0x3300_0000u32 | cycle),
            ] {
                let alias = (dma_addr & 0x3FFF_FFFF) | regs::NPU_ADDR_MASK;
                for w in 0..20u32 {
                    hal.write32(alias + (w << 2), seed.wrapping_add(w));
                }
                assert_eq!(ppe.handle_mbox_func_id(&hal, 3, &[1, 3, 1, 80, dma_addr]), 1);
                assert_eq!(hal.read32(PPE0_RAM_ENTRY), seed);
                assert_eq!(hal.read32(PPE0_RAM_ENTRY + 76), seed.wrapping_add(19));
            }

            // FlowStatsSetup (4 -> 0), L4sSetup (5 -> 1), unknown (99 -> 0)
            assert_eq!(ppe.handle_mbox_func_id(&hal, 4, &[1, 4]), 0);
            assert_eq!(ppe.handle_mbox_func_id(&hal, 5, &[1, 5]), 1);
            assert_eq!(ppe.handle_mbox_func_id(&hal, 99, &[1, 99]), 0);
            assert_eq!(ppe.handle_mbox_func_id(&hal, 2, &[1, 2]), 1);
            assert!(!ppe.ready);
        }

        // Reject NPU private DRAM, bus-hang sentinel, and 1 GiB alias wraparound in HWNAT_API sub_func 0/1.
        for bad_addr in [
            0u32,
            u32::MAX,
            0xFFFF_FFFC,
            0x3FFF_FFC0,
            0x0400_0000,
            0x4400_0000,
            0x8400_0000,
            0x0403_FFC0,
            0x0413_FFC0,
            0x0414_0000,
            0x4414_0000,
            0x8417_FFC0,
            0x0418_0000,
            0x441A_7400,
            0x841B_0000,
        ] {
            assert_eq!(
                ppe.handle_mbox_func_id(&hal, 3, &[1, 3, 1, 80, bad_addr]),
                0,
                "bad HWNAT_API addr 0x{:08x} must be rejected",
                bad_addr
            );
            assert_eq!(
                ppe.handle_mbox_func_id(&hal, 3, &[1, 3, 0, 80, bad_addr]),
                0,
                "bad HWNAT_API PPE1 addr 0x{:08x} must be rejected",
                bad_addr
            );
        }
    }

    struct BusFaultPpeHal;
    impl MmioOps for BusFaultPpeHal {
        fn read32(&self, addr: u32) -> u32 {
            if addr == regs::CHIP_ID_REG {
                14 << 16
            } else if addr == PPE0_RAM_CTRL || addr == PPE1_RAM_CTRL {
                u32::MAX
            } else {
                0
            }
        }
        fn write32(&self, _addr: u32, _val: u32) {}
    }
    impl CacheOps for BusFaultPpeHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    #[test]
    fn ppe_tbl_cmd_rejects_bus_fault_sentinel_ffff_ffff() {
        let hal = BusFaultPpeHal;
        let ppe = PpeHwnatController::new();
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 2, 4, 0x0001]), 0);
        assert_eq!(ppe.handle_hwnat_api(&hal, &[1, 3, 3, 0x2000, 0]), 0);
    }
}
