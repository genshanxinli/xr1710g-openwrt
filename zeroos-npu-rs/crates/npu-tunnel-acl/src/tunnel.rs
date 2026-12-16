//! Hart 5 / Hart 7 Tunnel Offload, Type 140 Extension Tables, and Bounded IP Fragment Reassembly.
//!
//! Reference: `ClankerNPU/npu_tunnel_ext.h`, `npu_tunnel_ext.c`, `npu_tunnel.c`.
//! - Strictly bounded fixed-size tables (no heap, flood-resistant, timeout reclamation).
//! - Type 140: 32 templates (`TXTP`) + 96 flows (`TXFL`), UDFs 69..82.
//! - MIB22/24/25/26 control/capability/ACK handshake.

use npu_hal_iface::{regs, CacheOps, MmioOps};

pub const TUN_EXT_TPL_COUNT: usize = 32;
pub const TUN_EXT_FLOW_COUNT: usize = 96;
pub const TUN_EXT_TPL_MAGIC: u32 = 0x5458_5450; // "TXTP"
pub const TUN_EXT_FLOW_MAGIC: u32 = 0x5458_464C; // "TXFL"

pub const TUN_MIB_CMD_MAGIC: u32 = 0xA5;
pub const TUN_MIB_CAP_MAGIC: u32 = 0xE4;
pub const TUN_MIB_ACK_MAGIC: u32 = 0xAC;
pub const TUN_MIB_VERSION: u32 = 1;
pub const TUN_MIB_TOPOLOGY_AN7581: u32 = 1;
pub const TUN_MIB_FEAT_EXT_EN: u32 = 1 << 0;
pub const TUN_MIB_FEAT_CH3_FRAG: u32 = 1 << 1;

// Type 140 extension UDFs (69..82)
pub const TUN_UDF_MAPT_V4V6: u8 = 69;
pub const TUN_UDF_MAPT_V6V4: u8 = 70;
pub const TUN_UDF_DSLITE_ENC: u8 = 71;
pub const TUN_UDF_DSLITE_DEC: u8 = 72;
pub const TUN_UDF_SIXRD_ENC: u8 = 73;
pub const TUN_UDF_SIXRD_DEC: u8 = 74;
pub const TUN_UDF_GRE_V4_ENC: u8 = 75;
pub const TUN_UDF_GRE_V6_ENC: u8 = 76;
pub const TUN_UDF_GRE_V4_DEC: u8 = 77;
pub const TUN_UDF_GRE_V6_DEC: u8 = 78;
pub const TUN_UDF_GENEVE_V4_ENC: u8 = 79;
pub const TUN_UDF_GENEVE_V6_ENC: u8 = 80;
pub const TUN_UDF_GENEVE_DEC: u8 = 81;
pub const TUN_UDF_QINQ_TPID: u8 = 82;

pub const FRAG_MAX_SLOTS: usize = 16;
pub const FRAG_MAX_PARTS: usize = 8;
pub const FRAG_DEFAULT_TIMEOUT_TICKS: u32 = 100;

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TunExtTemplate {
    pub magic: u32,
    pub op: u16,
    pub flags: u32,
    pub hdr_len: u16,
    pub mtu: u16,
}

impl TunExtTemplate {
    pub const EMPTY: Self = Self {
        magic: 0,
        op: 0,
        flags: 0,
        hdr_len: 0,
        mtu: 0,
    };

    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.magic == TUN_EXT_TPL_MAGIC && self.hdr_len <= 64
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TunExtFlow {
    pub magic: u32,
    pub tpl_idx: u8,
    pub op: u8,
    pub flags: u8,
    pub arg0: u16,
}

impl TunExtFlow {
    pub const EMPTY: Self = Self {
        magic: 0,
        tpl_idx: 0,
        op: 0,
        flags: 0,
        arg0: 0,
    };

    #[inline]
    pub const fn is_valid(&self) -> bool {
        self.magic == TUN_EXT_FLOW_MAGIC && (self.tpl_idx as usize) < TUN_EXT_TPL_COUNT
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct FragKey {
    pub src_ip: u32,
    pub dst_ip: u32,
    pub ip_id: u16,
    pub proto: u8,
    pub family: u8, // 4 or 6
}

impl FragKey {
    pub const ZERO: Self = Self {
        src_ip: 0,
        dst_ip: 0,
        ip_id: 0,
        proto: 0,
        family: 0,
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct FragPart {
    pub offset: u16,
    pub len: u16,
    pub desc_addr: u32,
}

impl FragPart {
    pub const EMPTY: Self = Self {
        offset: 0,
        len: 0,
        desc_addr: 0,
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
struct FragSlot {
    active: bool,
    key: FragKey,
    created_tick: u32,
    have_last: bool,
    total_len: u16,
    received_bytes: u16,
    part_count: u8,
    parts: [FragPart; FRAG_MAX_PARTS],
}

impl FragSlot {
    const EMPTY: Self = Self {
        active: false,
        key: FragKey::ZERO,
        created_tick: 0,
        have_last: false,
        total_len: 0,
        received_bytes: 0,
        part_count: 0,
        parts: [FragPart::EMPTY; FRAG_MAX_PARTS],
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum FragResult {
    /// Fragment buffered; awaiting more fragments.
    Pending,
    /// Full datagram reassembled with `(total_len, part_count)`.
    Reassembled { total_len: u16, part_count: u8 },
    /// Fragment rejected (overlap, duplicate, too many parts, or table full).
    Dropped,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct FragStats {
    pub active_slots: u32,
    pub reassembled: u32,
    pub timeouts: u32,
    pub overlap_drops: u32,
    pub table_full_drops: u32,
    pub too_many_parts_drops: u32,
}

/// Strictly bounded IP fragment reassembly state table (16 slots x 8 fragments, zero heap).
pub struct FragReasmTable {
    slots: [FragSlot; FRAG_MAX_SLOTS],
    timeout_ticks: u32,
    pub stats: FragStats,
}

impl FragReasmTable {
    pub const fn new(timeout_ticks: u32) -> Self {
        Self {
            slots: [FragSlot::EMPTY; FRAG_MAX_SLOTS],
            timeout_ticks,
            stats: FragStats {
                active_slots: 0,
                reassembled: 0,
                timeouts: 0,
                overlap_drops: 0,
                table_full_drops: 0,
                too_many_parts_drops: 0,
            },
        }
    }

    /// Reclaim all timed-out fragment slots at `now_tick`. Returns number of reclaimed slots.
    pub fn sweep_timeouts(&mut self, now_tick: u32) -> u32 {
        let mut reclaimed = 0u32;
        let mut i = 0usize;
        while i < FRAG_MAX_SLOTS {
            if self.slots[i].active
                && now_tick.wrapping_sub(self.slots[i].created_tick) >= self.timeout_ticks
            {
                self.slots[i] = FragSlot::EMPTY;
                self.stats.active_slots = self.stats.active_slots.saturating_sub(1);
                self.stats.timeouts = self.stats.timeouts.wrapping_add(1);
                reclaimed = reclaimed.wrapping_add(1);
            }
            i += 1;
        }
        reclaimed
    }

    /// Flush all active fragment slots (e.g. on MIB22 FLUSH command).
    pub fn flush(&mut self) {
        self.slots = [FragSlot::EMPTY; FRAG_MAX_SLOTS];
        self.stats.active_slots = 0;
    }

    /// Insert one IP fragment (supports out-of-order arrival, rejects overlaps/duplicates/floods).
    pub fn insert_frag(
        &mut self,
        key: FragKey,
        frag_offset: u16,
        frag_len: u16,
        more_frags: bool,
        desc_addr: u32,
        now_tick: u32,
    ) -> FragResult {
        if frag_len == 0 {
            return FragResult::Dropped;
        }
        let Some(frag_end) = frag_offset.checked_add(frag_len) else {
            return FragResult::Dropped;
        };

        // Reclaim expired slots first to resist slow-loris exhaustion
        self.sweep_timeouts(now_tick);

        // Find existing slot or first free slot
        let mut found_idx: Option<usize> = None;
        let mut free_idx: Option<usize> = None;
        let mut i = 0usize;
        while i < FRAG_MAX_SLOTS {
            if self.slots[i].active {
                if self.slots[i].key == key {
                    found_idx = Some(i);
                    break;
                }
            } else if free_idx.is_none() {
                free_idx = Some(i);
            }
            i += 1;
        }

        let slot_idx = match found_idx {
            Some(idx) => idx,
            None => match free_idx {
                Some(idx) => {
                    if let Some(s) = self.slots.get_mut(idx) {
                        *s = FragSlot::EMPTY;
                        s.active = true;
                        s.key = key;
                        s.created_tick = now_tick;
                        self.stats.active_slots = self.stats.active_slots.saturating_add(1);
                        idx
                    } else {
                        return FragResult::Dropped;
                    }
                }
                None => {
                    self.stats.table_full_drops = self.stats.table_full_drops.wrapping_add(1);
                    return FragResult::Dropped;
                }
            },
        };

        let slot = match self.slots.get_mut(slot_idx) {
            Some(s) => s,
            None => return FragResult::Dropped,
        };
        let count = slot.part_count as usize;

        // Check overlap / duplicate against existing parts
        let mut p = 0usize;
        while p < count && p < FRAG_MAX_PARTS {
            let existing = slot.parts[p];
            let ex_end = existing.offset.saturating_add(existing.len);
            if frag_offset < ex_end && existing.offset < frag_end {
                self.stats.overlap_drops = self.stats.overlap_drops.wrapping_add(1);
                return FragResult::Dropped;
            }
            p += 1;
        }

        if count >= FRAG_MAX_PARTS {
            self.stats.too_many_parts_drops = self.stats.too_many_parts_drops.wrapping_add(1);
            // Evict broken datagram to free resources
            *slot = FragSlot::EMPTY;
            self.stats.active_slots = self.stats.active_slots.saturating_sub(1);
            return FragResult::Dropped;
        }

        // Insert part sorted by offset
        let mut pos = count;
        while pos > 0 {
            let prev = match slot.parts.get(pos - 1) {
                Some(&v) => v,
                None => break,
            };
            if prev.offset <= frag_offset {
                break;
            }
            if let Some(dst) = slot.parts.get_mut(pos) {
                *dst = prev;
            }
            pos -= 1;
        }
        if let Some(dst) = slot.parts.get_mut(pos) {
            *dst = FragPart {
                offset: frag_offset,
                len: frag_len,
                desc_addr,
            };
        }
        slot.part_count = (count + 1) as u8;
        slot.received_bytes = slot.received_bytes.saturating_add(frag_len);

        if !more_frags {
            slot.have_last = true;
            slot.total_len = frag_end;
        }

        // Check completeness: have last fragment and contiguous bytes [0..total_len)
        if slot.have_last && slot.received_bytes == slot.total_len {
            let mut cursor = 0u16;
            let mut contiguous = true;
            let mut k = 0usize;
            while k < slot.part_count as usize && k < FRAG_MAX_PARTS {
                if slot.parts[k].offset != cursor {
                    contiguous = false;
                    break;
                }
                cursor = cursor.saturating_add(slot.parts[k].len);
                k += 1;
            }
            if contiguous && cursor == slot.total_len {
                let total_len = slot.total_len;
                let part_count = slot.part_count;
                *slot = FragSlot::EMPTY;
                self.stats.active_slots = self.stats.active_slots.saturating_sub(1);
                self.stats.reassembled = self.stats.reassembled.wrapping_add(1);
                return FragResult::Reassembled {
                    total_len,
                    part_count,
                };
            }
        }

        FragResult::Pending
    }
}

/// Hart 5 / Hart 7 Type 140 Tunnel Extension Engine + MIB22/24/25/26 control state.
pub struct TunnelEngine {
    pub features: u32,
    pub last_gen: u8,
    pub templates: [TunExtTemplate; TUN_EXT_TPL_COUNT],
    pub flows: [TunExtFlow; TUN_EXT_FLOW_COUNT],
    pub frag: FragReasmTable,
    pub pkts_processed: u32,
    pub pkts_dropped: u32,
}

impl TunnelEngine {
    pub const fn new(frag_timeout_ticks: u32) -> Self {
        Self {
            features: 0,
            last_gen: 0,
            templates: [TunExtTemplate::EMPTY; TUN_EXT_TPL_COUNT],
            flows: [TunExtFlow::EMPTY; TUN_EXT_FLOW_COUNT],
            frag: FragReasmTable::new(frag_timeout_ticks),
            pkts_processed: 0,
            pkts_dropped: 0,
        }
    }

    /// Publish AN7581 tunnel capability word on MIB24 (`NPU_MIB_TUN_CAP`).
    pub fn publish_cap<H: MmioOps + CacheOps>(&self, hal: &H) {
        let cap = (TUN_MIB_CAP_MAGIC << 24)
            | (TUN_MIB_VERSION << 20)
            | (TUN_MIB_TOPOLOGY_AN7581 << 16)
            | (TUN_MIB_FEAT_EXT_EN | TUN_MIB_FEAT_CH3_FRAG);
        hal.write32(regs::NPU_MIB_TUN_CAP, cap);
        hal.fence_rw();
    }

    /// Poll MIB22 (`NPU_MIB_TUN_CMD`) for APPLY/FLUSH commands and ACK on Hart5 (MIB25) or Hart7 (MIB26).
    pub fn poll_mib_cmd<H: MmioOps + CacheOps>(&mut self, hal: &H, hart: u8) -> bool {
        if hart != 5 && hart != 7 {
            return false;
        }
        let cmd = hal.read32(regs::NPU_MIB_TUN_CMD);
        if (cmd >> 24) != TUN_MIB_CMD_MAGIC {
            return false;
        }
        let gen = ((cmd >> 16) & 0xFF) as u8;
        if gen == self.last_gen {
            return false;
        }
        let op = (cmd >> 12) & 0x0F;
        let feats = cmd & 0x0FFF;
        if op == 1 {
            // FLUSH
            self.frag.flush();
            self.features = 0;
        } else {
            // APPLY
            self.features = feats & (TUN_MIB_FEAT_EXT_EN | TUN_MIB_FEAT_CH3_FRAG);
        }
        self.last_gen = gen;
        let ack = (TUN_MIB_ACK_MAGIC << 24) | ((gen as u32) << 16) | (self.features & 0xFFFF);
        let ack_reg = if hart == 7 {
            regs::NPU_MIB_TUN_ACK7
        } else {
            regs::NPU_MIB_TUN_ACK5
        };
        hal.fence_rw();
        hal.write32(ack_reg, ack);
        true
    }

    /// Install a Type 140 template slot (0..31).
    pub fn set_template(&mut self, slot: usize, tpl: TunExtTemplate) -> bool {
        if !tpl.is_valid() {
            return false;
        }
        if let Some(dst) = self.templates.get_mut(slot) {
            *dst = tpl;
            true
        } else {
            false
        }
    }

    /// Install a Type 140 flow slot (0..95).
    pub fn set_flow(&mut self, slot: usize, flow: TunExtFlow) -> bool {
        if !flow.is_valid() {
            return false;
        }
        if let Some(dst) = self.flows.get_mut(slot) {
            *dst = flow;
            true
        } else {
            false
        }
    }

    /// Lookup flow and its bound template for a Type 140 packet.
    pub fn resolve_ext_flow(&mut self, flow_idx: usize) -> Option<(TunExtFlow, TunExtTemplate)> {
        if (self.features & TUN_MIB_FEAT_EXT_EN) == 0 {
            self.pkts_dropped = self.pkts_dropped.wrapping_add(1);
            return None;
        }
        let flow = *self.flows.get(flow_idx)?;
        if !flow.is_valid() {
            self.pkts_dropped = self.pkts_dropped.wrapping_add(1);
            return None;
        }
        let tpl = *self.templates.get(flow.tpl_idx as usize)?;
        if !tpl.is_valid() {
            self.pkts_dropped = self.pkts_dropped.wrapping_add(1);
            return None;
        }
        self.pkts_processed = self.pkts_processed.wrapping_add(1);
        Some((flow, tpl))
    }
}
