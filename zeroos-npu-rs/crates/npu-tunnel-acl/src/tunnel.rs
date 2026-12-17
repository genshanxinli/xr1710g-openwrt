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

// Exact ClankerNPU `npu_internal.h:982-992` v1 MIB22/24/25/26 wire constants.
pub const TUN_MIB_OP_APPLY: u32 = 0;
pub const TUN_MIB_OP_FLUSH: u32 = 1;
pub const TUN_MIB_FEAT_EXT_EN: u32 = 1 << 0;
pub const TUN_MIB_FEAT_MAPT: u32 = 1 << 1;
pub const TUN_MIB_FEAT_DSLITE: u32 = 1 << 2;
pub const TUN_MIB_FEAT_SIXRD: u32 = 1 << 3;
pub const TUN_MIB_FEAT_GRE: u32 = 1 << 4;
pub const TUN_MIB_FEAT_GENEVE: u32 = 1 << 5;
pub const TUN_MIB_FEAT_QINQ: u32 = 1 << 6;
pub const TUN_MIB_FEAT_CH3_FRAG: u32 = 1 << 7;
pub const TUN_MIB_FEAT_EXT_SUBS: u32 = TUN_MIB_FEAT_MAPT
    | TUN_MIB_FEAT_DSLITE
    | TUN_MIB_FEAT_SIXRD
    | TUN_MIB_FEAT_GRE
    | TUN_MIB_FEAT_GENEVE
    | TUN_MIB_FEAT_QINQ;
pub const TUN_MIB_FEAT_ALL: u32 =
    TUN_MIB_FEAT_EXT_EN | TUN_MIB_FEAT_EXT_SUBS | TUN_MIB_FEAT_CH3_FRAG;

// Compatibility aliases for callers referencing `TUN_CLANKER_*`.
pub const TUN_CLANKER_OP_APPLY: u32 = TUN_MIB_OP_APPLY;
pub const TUN_CLANKER_OP_FLUSH: u32 = TUN_MIB_OP_FLUSH;
pub const TUN_CLANKER_FEAT_EXT_EN: u32 = TUN_MIB_FEAT_EXT_EN;
pub const TUN_CLANKER_FEAT_MAPT: u32 = TUN_MIB_FEAT_MAPT;
pub const TUN_CLANKER_FEAT_DSLITE: u32 = TUN_MIB_FEAT_DSLITE;
pub const TUN_CLANKER_FEAT_SIXRD: u32 = TUN_MIB_FEAT_SIXRD;
pub const TUN_CLANKER_FEAT_GRE: u32 = TUN_MIB_FEAT_GRE;
pub const TUN_CLANKER_FEAT_GENEVE: u32 = TUN_MIB_FEAT_GENEVE;
pub const TUN_CLANKER_FEAT_QINQ: u32 = TUN_MIB_FEAT_QINQ;
pub const TUN_CLANKER_FEAT_CH3_FRAG: u32 = TUN_MIB_FEAT_CH3_FRAG;
pub const TUN_CLANKER_FEAT_EXT_SUBS: u32 = TUN_MIB_FEAT_EXT_SUBS;
pub const TUN_CLANKER_FEAT_ALL: u32 = TUN_MIB_FEAT_ALL;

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
    /// Full 32-bit fragment identifier (zero-extended from `key.ip_id` for IPv4; full 32-bit for IPv6).
    id_v6: u32,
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
        id_v6: 0,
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
    pub malformed_drops: u32,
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
                malformed_drops: 0,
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

    /// Insert one IPv4 or IPv6 fragment with full 32-bit IPv6 fragment identification.
    pub fn insert_frag_v6(
        &mut self,
        mut key: FragKey,
        id_v6: u32,
        frag_offset: u16,
        frag_len: u16,
        more_frags: bool,
        desc_addr: u32,
        now_tick: u32,
    ) -> FragResult {
        key.ip_id = (id_v6 & 0xFFFF) as u16;
        self.insert_frag_inner(key, id_v6, frag_offset, frag_len, more_frags, desc_addr, now_tick)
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
        self.insert_frag_inner(
            key,
            key.ip_id as u32,
            frag_offset,
            frag_len,
            more_frags,
            desc_addr,
            now_tick,
        )
    }

    fn insert_frag_inner(
        &mut self,
        key: FragKey,
        full_id: u32,
        frag_offset: u16,
        frag_len: u16,
        more_frags: bool,
        desc_addr: u32,
        now_tick: u32,
    ) -> FragResult {
        if frag_len == 0
            || (key.family != 4 && key.family != 6)
            || (frag_offset & 7) != 0
            || (more_frags && (frag_len & 7) != 0)
        {
            self.stats.malformed_drops = self.stats.malformed_drops.wrapping_add(1);
            return FragResult::Dropped;
        }
        let Some(frag_end) = frag_offset.checked_add(frag_len) else {
            self.stats.malformed_drops = self.stats.malformed_drops.wrapping_add(1);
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
                if self.slots[i].key == key && self.slots[i].id_v6 == full_id {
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
                        s.id_v6 = full_id;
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

        // Reject duplicate final fragment or fragment extending past already-known total_len.
        if (!more_frags && slot.have_last) || (slot.have_last && frag_end > slot.total_len) {
            self.stats.malformed_drops = self.stats.malformed_drops.wrapping_add(1);
            return FragResult::Dropped;
        }

        // Check overlap / duplicate against existing parts (and verify no existing part exceeds final frag_end).
        let mut p = 0usize;
        while p < count && p < FRAG_MAX_PARTS {
            let existing = slot.parts[p];
            let ex_end = existing.offset.saturating_add(existing.len);
            if frag_offset < ex_end && existing.offset < frag_end {
                self.stats.overlap_drops = self.stats.overlap_drops.wrapping_add(1);
                return FragResult::Dropped;
            }
            if !more_frags && ex_end > frag_end {
                self.stats.malformed_drops = self.stats.malformed_drops.wrapping_add(1);
                *slot = FragSlot::EMPTY;
                self.stats.active_slots = self.stats.active_slots.saturating_sub(1);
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
    pub ack_valid: bool,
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
            ack_valid: false,
            templates: [TunExtTemplate::EMPTY; TUN_EXT_TPL_COUNT],
            flows: [TunExtFlow::EMPTY; TUN_EXT_FLOW_COUNT],
            frag: FragReasmTable::new(frag_timeout_ticks),
            pkts_processed: 0,
            pkts_dropped: 0,
        }
    }

    /// Publish AN7581 tunnel capability word on MIB24 (`NPU_MIB_TUN_CAP`).
    /// Exact ClankerNPU `npu_tunnel_ext.c:405-417` format:
    /// `(0xE4 << 24) | (1 << 16) | (supported_mask << 8) | (topology << 4)` = `0xE401_FF10`.
    pub fn publish_cap<H: MmioOps + CacheOps>(&self, hal: &H) {
        self.publish_cap_with_mask(hal, TUN_MIB_FEAT_ALL);
    }

    /// Publish AN7581 tunnel capability word on MIB24 with an explicit `supported_mask`.
    pub fn publish_cap_with_mask<H: MmioOps + CacheOps>(&self, hal: &H, supported_mask: u32) {
        let cap = (TUN_MIB_CAP_MAGIC << 24)
            | ((TUN_MIB_VERSION & 0xFF) << 16)
            | ((supported_mask & 0xFF) << 8)
            | ((TUN_MIB_TOPOLOGY_AN7581 & 0x0F) << 4);
        hal.write32(regs::NPU_MIB_TUN_CAP, 0);
        hal.fence_rw();
        hal.write32(regs::NPU_MIB_TUN_CAP, cap);
        hal.fence_rw();
    }

    /// Poll MIB22 (`NPU_MIB_TUN_CMD`) using the sole ClankerNPU v1 wire protocol
    /// (`npu_tunnel_ext.c:419-486`) with full AN7581 feature support (`0xFF`).
    pub fn poll_mib_cmd<H: MmioOps + CacheOps>(&mut self, hal: &H, hart: u8) -> bool {
        self.poll_mib_cmd_clanker_v1(hal, hart, TUN_MIB_FEAT_ALL)
    }

    /// ClankerNPU `npu_tunnel_ext.c:419-486` exact v1 MIB22 command parser & ACK encoder:
    /// - Command: `[31:24]=0xA5 | [23:16]=gen | [15:12]=version(1) | [11:8]=op(0=APPLY,1=FLUSH) | [7:0]=req`
    /// - ACK: `[31:24]=0xAC | [23:16]=gen | [15:12]=state(0=off,1=on,2=err) | [11:8]=err(0=ok,1=badop,2=unsup) | [7:0]=mask`
    /// - Gates `MAPT..QINQ` on `TUN_MIB_FEAT_EXT_EN`, rejects unknown `op` (`err=1`) and
    ///   unsupported feature bits (`err=2`) fail-closed, and preserves `self.features` across `FLUSH`.
    pub fn poll_mib_cmd_clanker_v1<H: MmioOps + CacheOps>(
        &mut self,
        hal: &H,
        hart: u8,
        supported_mask: u32,
    ) -> bool {
        if hart != 5 && hart != 7 {
            return false;
        }
        let cmd = hal.read32(regs::NPU_MIB_TUN_CMD);
        if (cmd >> 24) != TUN_MIB_CMD_MAGIC || ((cmd >> 12) & 0x0F) != TUN_MIB_VERSION {
            return false;
        }
        let gen = ((cmd >> 16) & 0xFF) as u8;
        if self.ack_valid && gen == self.last_gen {
            return false;
        }
        let op = (cmd >> 8) & 0x0F;
        let req = cmd & 0xFF;
        let supported = supported_mask & TUN_MIB_FEAT_ALL;
        let ack_reg = if hart == 7 {
            regs::NPU_MIB_TUN_ACK7
        } else {
            regs::NPU_MIB_TUN_ACK5
        };

        let (state, err, mask) = if op != TUN_MIB_OP_APPLY && op != TUN_MIB_OP_FLUSH {
            (2u32, 1u32, self.features & 0xFF)
        } else if op == TUN_MIB_OP_APPLY && (req & !supported) != 0 {
            (2u32, 2u32, self.features & 0xFF)
        } else if op == TUN_MIB_OP_FLUSH {
            self.frag.flush();
            let cur = self.features & 0xFF;
            (if cur != 0 { 1u32 } else { 0u32 }, 0u32, cur)
        } else {
            let mut eff = req & supported;
            if (eff & TUN_MIB_FEAT_EXT_EN) == 0 {
                eff &= !TUN_MIB_FEAT_EXT_SUBS;
            }
            self.features = eff;
            (if eff != 0 { 1u32 } else { 0u32 }, 0u32, eff)
        };

        self.last_gen = gen;
        self.ack_valid = true;
        let ack = (TUN_MIB_ACK_MAGIC << 24)
            | ((gen as u32) << 16)
            | ((state & 0x0F) << 12)
            | ((err & 0x0F) << 8)
            | (mask & 0xFF);
        hal.fence_rw();
        hal.write32(ack_reg, ack);
        hal.fence_rw();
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

// ============================================================================
// RFC 1624 Software Incremental Checksum & Ch3 IPv4/IPv6 4-Patch Fragmentation
// ============================================================================

pub const TUN_MAX_PATCHES: usize = 4;
pub const TUN_MAX_FRAGS: usize = 16;
pub const IPV6_HDR_BYTES: u16 = 40;
pub const IPV6_FRAG_EXT_BYTES: u16 = 8;
pub const IPV6_NEXT_HDR_FRAG: u8 = 44;

/// Fold a 32-bit one's-complement sum into 16 bits.
#[inline]
pub const fn csum_fold16(mut sum: u32) -> u16 {
    sum = (sum & 0xFFFF) + (sum >> 16);
    sum = (sum & 0xFFFF) + (sum >> 16);
    sum as u16
}

/// RFC 1624 Eq. 3/4 incremental 16-bit checksum update when replacing one 16-bit
/// big-endian header word `old_word` with `new_word`.
#[inline]
pub const fn csum_replace16(old_csum: u16, old_word: u16, new_word: u16) -> u16 {
    let sum = ((!old_csum) as u32) + ((!old_word) as u32) + (new_word as u32);
    !csum_fold16(sum)
}

/// RFC 1624 incremental IPv4 header checksum update for Ch3 fragmentation
/// (updating `total_len` and `flags_frag_off`, aligned with `ClankerNPU/npu_tunnel_ext.c`).
#[inline]
pub const fn ipv4_csum_update(
    old_csum: u16,
    old_len: u16,
    new_len: u16,
    old_fo: u16,
    new_fo: u16,
) -> u16 {
    let c1 = csum_replace16(old_csum, old_len, new_len);
    csum_replace16(c1, old_fo, new_fo)
}

/// Compute standard 16-bit one's-complement IPv4 header checksum over an even-length slice (>= 20 B).
/// Caller should pass the header with bytes `[10..12]` zeroed (or verify result == 0 when intact).
pub fn ipv4_hdr_checksum(hdr: &[u8]) -> Option<u16> {
    if hdr.len() < 20 || hdr.len() > 60 || (hdr.len() & 1) != 0 {
        return None;
    }
    let mut sum = 0u32;
    let mut i = 0usize;
    while i + 1 < hdr.len() {
        let w = ((hdr[i] as u32) << 8) | (hdr[i + 1] as u32);
        sum = sum.wrapping_add(w);
        i += 2;
    }
    Some(!csum_fold16(sum))
}

/// Single in-place header patch entry (up to 8 bytes) for Tunnel 4-Patch descriptor rewrite.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TunPatch {
    pub offset: u16,
    pub len: u8,
    pub data: [u8; 8],
}

impl TunPatch {
    pub const EMPTY: Self = Self {
        offset: 0,
        len: 0,
        data: [0; 8],
    };

    #[inline]
    pub const fn from_be16(offset: u16, val: u16) -> Self {
        Self {
            offset,
            len: 2,
            data: [(val >> 8) as u8, (val & 0xFF) as u8, 0, 0, 0, 0, 0, 0],
        }
    }

    #[inline]
    pub const fn from_u8(offset: u16, val: u8) -> Self {
        Self {
            offset,
            len: 1,
            data: [val, 0, 0, 0, 0, 0, 0, 0],
        }
    }

    #[inline]
    pub const fn from_bytes8(offset: u16, data: [u8; 8]) -> Self {
        Self {
            offset,
            len: 8,
            data,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TunSegPlan {
    pub payload_offset: u16,
    pub payload_len: u16,
    /// Optional inserted header segment (e.g. 8-byte IPv6 Fragment Extension Header at offset 40).
    /// Inserted between base L3 header and payload (never overwrites payload bytes).
    pub insert_offset: u16,
    pub insert_len: u8,
    pub insert_data: [u8; 8],
    pub patch_count: u8,
    pub patches: [TunPatch; TUN_MAX_PATCHES],
}

impl TunSegPlan {
    pub const EMPTY: Self = Self {
        payload_offset: 0,
        payload_len: 0,
        insert_offset: 0,
        insert_len: 0,
        insert_data: [0; 8],
        patch_count: 0,
        patches: [TunPatch::EMPTY; TUN_MAX_PATCHES],
    };
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TunFragPlan {
    pub family: u8,
    pub frag_count: u8,
    pub segs: [TunSegPlan; TUN_MAX_FRAGS],
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum TunFragErr {
    InvalidHeader,
    MalformedLength,
    DontFragmentSet,
    MtuTooSmall,
    OffsetOverflow,
    TooManyFragments,
}

/// Plan Ch3 IPv4 fragmentation with Tunnel 4-Patch descriptors and RFC 1624 incremental checksums.
/// Guards against malformed IHL (<20, >60, non-multiple of 4), `total_len < ihl`, DF bit set,
/// MTU underflow (`mtu - ihl < 8`), fragment offset overflow, and fragment count > 16.
pub fn plan_ch3_frag_v4(
    l3_hdr_len: u16,
    total_len: u16,
    orig_flags_frag: u16,
    orig_csum: u16,
    mtu: u16,
) -> Result<TunFragPlan, TunFragErr> {
    if l3_hdr_len < 20 || l3_hdr_len > 60 || (l3_hdr_len & 3) != 0 {
        return Err(TunFragErr::InvalidHeader);
    }
    // Reject reserved bit (RFC 3514 / bit 15).
    if (orig_flags_frag & 0x8000) != 0 {
        return Err(TunFragErr::InvalidHeader);
    }
    if total_len < l3_hdr_len {
        return Err(TunFragErr::MalformedLength);
    }
    if mtu < l3_hdr_len {
        return Err(TunFragErr::MtuTooSmall);
    }
    let payload_total = total_len - l3_hdr_len;
    let base_frag_units = orig_flags_frag & 0x1FFF;
    // Bound absolute IPv4 datagram end offset <= 65535 bytes (RFC 791).
    let abs_end = ((base_frag_units as u32) << 3) + (payload_total as u32);
    if abs_end > 0xFFFF {
        return Err(TunFragErr::OffsetOverflow);
    }

    let mut plan = TunFragPlan {
        family: 4,
        frag_count: 0,
        segs: [TunSegPlan::EMPTY; TUN_MAX_FRAGS],
    };

    if total_len <= mtu {
        plan.frag_count = 1;
        plan.segs[0] = TunSegPlan {
            payload_offset: 0,
            payload_len: payload_total,
            ..TunSegPlan::EMPTY
        };
        return Ok(plan);
    }

    // DF bit (0x4000) forbids IPv4 fragmentation.
    if (orig_flags_frag & 0x4000) != 0 {
        return Err(TunFragErr::DontFragmentSet);
    }
    let max_payload = (mtu - l3_hdr_len) & !7u16;
    if max_payload == 0 {
        return Err(TunFragErr::MtuTooSmall);
    }

    let orig_mf = (orig_flags_frag & 0x2000) != 0;
    let mut off = 0u16;
    let mut idx = 0usize;

    while off < payload_total {
        if idx >= TUN_MAX_FRAGS {
            return Err(TunFragErr::TooManyFragments);
        }
        let rem = payload_total - off;
        let seg_len = if rem > max_payload { max_payload } else { rem };
        let is_last = off + seg_len >= payload_total;
        let mf_bit: u16 = if !is_last || orig_mf { 0x2000 } else { 0 };

        let frag_units = base_frag_units
            .checked_add(off >> 3)
            .ok_or(TunFragErr::OffsetOverflow)?;
        if frag_units > 0x1FFF {
            return Err(TunFragErr::OffsetOverflow);
        }

        let new_total_len = l3_hdr_len
            .checked_add(seg_len)
            .ok_or(TunFragErr::MalformedLength)?;
        let new_fo = mf_bit | frag_units;
        let new_csum = ipv4_csum_update(orig_csum, total_len, new_total_len, orig_flags_frag, new_fo);

        let mut seg = TunSegPlan {
            payload_offset: off,
            payload_len: seg_len,
            patch_count: 3,
            ..TunSegPlan::EMPTY
        };
        seg.patches[0] = TunPatch::from_be16(2, new_total_len);
        seg.patches[1] = TunPatch::from_be16(6, new_fo);
        seg.patches[2] = TunPatch::from_be16(10, new_csum);
        plan.segs[idx] = seg;

        off += seg_len;
        idx += 1;
    }

    plan.frag_count = idx as u8;
    Ok(plan)
}

/// Plan Ch3 IPv6 fragmentation with Tunnel 4-Patch descriptors.
/// Fixes the `ClankerNPU/npu_tunnel_ext.c` MTU underflow bug by requiring `mtu >= 56`
/// (40 B IPv6 base header + 8 B Fragment Extension Header + >= 8 B aligned payload).
pub fn plan_ch3_frag_v6(
    payload_len: u16,
    next_hdr: u8,
    frag_id: u32,
    mtu: u16,
) -> Result<TunFragPlan, TunFragErr> {
    if mtu < IPV6_HDR_BYTES {
        return Err(TunFragErr::MtuTooSmall);
    }
    let total_v6 = (IPV6_HDR_BYTES as u32) + (payload_len as u32);
    let mut plan = TunFragPlan {
        family: 6,
        frag_count: 0,
        segs: [TunSegPlan::EMPTY; TUN_MAX_FRAGS],
    };

    if total_v6 <= (mtu as u32) {
        plan.frag_count = 1;
        plan.segs[0] = TunSegPlan {
            payload_offset: 0,
            payload_len,
            ..TunSegPlan::EMPTY
        };
        return Ok(plan);
    }

    // Must fit 40B IPv6 base header + 8B Frag Ext Header + at least 8B payload chunk.
    let hdr_overhead = IPV6_HDR_BYTES + IPV6_FRAG_EXT_BYTES;
    if mtu <= hdr_overhead {
        return Err(TunFragErr::MtuTooSmall);
    }
    let max_payload = (mtu - hdr_overhead) & !7u16;
    if max_payload == 0 {
        return Err(TunFragErr::MtuTooSmall);
    }

    let mut off = 0u16;
    let mut idx = 0usize;
    while off < payload_len {
        if idx >= TUN_MAX_FRAGS {
            return Err(TunFragErr::TooManyFragments);
        }
        let rem = payload_len - off;
        let seg_len = if rem > max_payload { max_payload } else { rem };
        let is_last = off + seg_len >= payload_len;
        let m_flag: u16 = if is_last { 0 } else { 1 };
        // IPv6 Frag Offset is 13 bits in [15:3], Res=0 in [2:1], M in [0].
        let off_m = (off & !7u16) | m_flag;
        let new_v6_plen = seg_len
            .checked_add(IPV6_FRAG_EXT_BYTES)
            .ok_or(TunFragErr::MalformedLength)?;

        let frag_ext = [
            next_hdr,
            0,
            (off_m >> 8) as u8,
            (off_m & 0xFF) as u8,
            (frag_id >> 24) as u8,
            ((frag_id >> 16) & 0xFF) as u8,
            ((frag_id >> 8) & 0xFF) as u8,
            (frag_id & 0xFF) as u8,
        ];

        let mut seg = TunSegPlan {
            payload_offset: off,
            payload_len: seg_len,
            // 8-byte Fragment Extension Header inserted between base IPv6 header and payload
            // (matches `ClankerNPU/npu_tunnel_ext.c::frag_build_v6`, never overwrites payload).
            insert_offset: IPV6_HDR_BYTES,
            insert_len: IPV6_FRAG_EXT_BYTES as u8,
            insert_data: frag_ext,
            patch_count: 2,
            patches: [TunPatch::EMPTY; TUN_MAX_PATCHES],
        };
        // Patch 0: IPv6 Payload Length at offset 4
        seg.patches[0] = TunPatch::from_be16(4, new_v6_plen);
        // Patch 1: IPv6 Next Header = 44 (Fragment) at offset 6
        seg.patches[1] = TunPatch::from_u8(6, IPV6_NEXT_HDR_FRAG);
        plan.segs[idx] = seg;

        off += seg_len;
        idx += 1;
    }

    plan.frag_count = idx as u8;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::RefCell;
    use std::collections::BTreeMap;

    struct MockTunHal(RefCell<BTreeMap<u32, u32>>);
    impl MockTunHal {
        fn new() -> Self {
            Self(RefCell::new(BTreeMap::new()))
        }
    }
    impl MmioOps for MockTunHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.0.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.0.borrow_mut().insert(addr, val);
        }
    }
    impl CacheOps for MockTunHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    #[test]
    fn tunnel_mib22_26_apply_flush_and_clanker_v1_parser() {
        let hal = MockTunHal::new();
        let mut eng5 = TunnelEngine::new(100);
        let mut eng7 = TunnelEngine::new(100);

        // Exact ClankerNPU `npu_tunnel_ext.c:405` AN7581 capability word = 0xE401_FF10.
        eng5.publish_cap(&hal);
        assert_eq!(hal.read32(regs::NPU_MIB_TUN_CAP), 0xE401_FF10);
        assert_eq!(TUN_MIB_FEAT_MAPT, 1 << 1);
        assert_eq!(TUN_MIB_FEAT_CH3_FRAG, 1 << 7);

        // Non-Hart5/7 must be ignored.
        let apply_cmd_gen1 = (TUN_MIB_CMD_MAGIC << 24)
            | (1 << 16)
            | (TUN_MIB_VERSION << 12)
            | (TUN_MIB_OP_APPLY << 8)
            | (TUN_MIB_FEAT_EXT_EN | TUN_MIB_FEAT_CH3_FRAG);
        hal.write32(regs::NPU_MIB_TUN_CMD, apply_cmd_gen1);
        assert!(!eng5.poll_mib_cmd(&hal, 0));

        // Hart 5 default `poll_mib_cmd` MUST parse ClankerNPU v1 APPLY (NOT misclassify ver=1 as FLUSH!).
        assert!(eng5.poll_mib_cmd(&hal, 5));
        assert_eq!(eng5.features, TUN_MIB_FEAT_EXT_EN | TUN_MIB_FEAT_CH3_FRAG);
        assert_eq!(
            hal.read32(regs::NPU_MIB_TUN_ACK5),
            0xAC01_1081
        );
        // Duplicate gen=1 ignored.
        assert!(!eng5.poll_mib_cmd(&hal, 5));

        // Legacy cmd without version=1 (`[15:12]=0`) must be rejected fail-closed.
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24) | (2 << 16) | TUN_MIB_FEAT_EXT_EN,
        );
        assert!(!eng5.poll_mib_cmd(&hal, 5));

        // Hart 5 FLUSH gen=2 (`[15:12]=1, [11:8]=1`) flushes frag table & preserves features.
        let k = FragKey { src_ip: 1, dst_ip: 2, ip_id: 7, proto: 17, family: 4 };
        assert_eq!(eng5.frag.insert_frag(k, 0, 16, true, 0x8404_0000, 1), FragResult::Pending);
        assert_eq!(eng5.frag.stats.active_slots, 1);
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24)
                | (2 << 16)
                | (TUN_MIB_VERSION << 12)
                | (TUN_MIB_OP_FLUSH << 8),
        );
        assert!(eng5.poll_mib_cmd(&hal, 5));
        assert_eq!(eng5.frag.stats.active_slots, 0);
        assert_eq!(eng5.features, TUN_MIB_FEAT_EXT_EN | TUN_MIB_FEAT_CH3_FRAG);
        assert_eq!(hal.read32(regs::NPU_MIB_TUN_ACK5), 0xAC02_1081);

        // First command with gen=0 is accepted because `ack_valid` starts false.
        let mut eng_gen0 = TunnelEngine::new(100);
        hal.write32(regs::NPU_MIB_TUN_CMD, 0xA500_1001);
        assert!(eng_gen0.poll_mib_cmd(&hal, 5));
        assert_eq!(eng_gen0.features, TUN_MIB_FEAT_EXT_EN);
        assert_eq!(hal.read32(regs::NPU_MIB_TUN_ACK5), 0xAC00_1001);
        assert!(!eng_gen0.poll_mib_cmd(&hal, 5));

        // ClankerNPU v1 layout on Hart 7: [15:12]=ver(1), [11:8]=op, [7:0]=features.
        // Supported mask excludes CH3_FRAG so we can verify err=2 rejection.
        let supported = TUN_CLANKER_FEAT_EXT_EN | TUN_CLANKER_FEAT_EXT_SUBS;
        let v1_feats = TUN_CLANKER_FEAT_EXT_EN | TUN_CLANKER_FEAT_MAPT | TUN_CLANKER_FEAT_GRE;
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24) | (3 << 16) | (TUN_MIB_VERSION << 12) | v1_feats,
        );
        assert!(eng7.poll_mib_cmd_clanker_v1(&hal, 7, supported));
        assert_eq!(eng7.features, v1_feats);
        // ACK: 0xAC | gen=3 | state=1 | err=0 | mask=v1_feats
        assert_eq!(
            hal.read32(regs::NPU_MIB_TUN_ACK7),
            (TUN_MIB_ACK_MAGIC << 24) | (3 << 16) | (1 << 12) | (0 << 8) | v1_feats
        );

        // FLUSH preserves features (ClankerNPU npu_tunnel_ext.c:465-472).
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24)
                | (4 << 16)
                | (TUN_MIB_VERSION << 12)
                | (TUN_CLANKER_OP_FLUSH << 8),
        );
        assert!(eng7.poll_mib_cmd_clanker_v1(&hal, 7, supported));
        assert_eq!(eng7.features, v1_feats);
        assert_eq!(
            hal.read32(regs::NPU_MIB_TUN_ACK7),
            (TUN_MIB_ACK_MAGIC << 24) | (4 << 16) | (1 << 12) | (0 << 8) | v1_feats
        );

        // Unsupported feature bit (CH3_FRAG) -> state=2, err=2, preserves previous features.
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24)
                | (5 << 16)
                | (TUN_MIB_VERSION << 12)
                | TUN_CLANKER_FEAT_CH3_FRAG,
        );
        assert!(eng7.poll_mib_cmd_clanker_v1(&hal, 7, supported));
        assert_eq!(eng7.features, v1_feats);
        assert_eq!(
            hal.read32(regs::NPU_MIB_TUN_ACK7),
            (TUN_MIB_ACK_MAGIC << 24) | (5 << 16) | (2 << 12) | (2 << 8) | v1_feats
        );

        // Invalid opcode (op=3) -> state=2, err=1, preserves previous features.
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24) | (6 << 16) | (TUN_MIB_VERSION << 12) | (3 << 8),
        );
        assert!(eng7.poll_mib_cmd_clanker_v1(&hal, 7, supported));
        assert_eq!(
            hal.read32(regs::NPU_MIB_TUN_ACK7),
            (TUN_MIB_ACK_MAGIC << 24) | (6 << 16) | (2 << 12) | (1 << 8) | v1_feats
        );

        // APPLY without EXT_EN must gate out MAPT..QINQ (state=0, err=0, mask=0).
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24)
                | (7 << 16)
                | (TUN_MIB_VERSION << 12)
                | TUN_CLANKER_FEAT_MAPT,
        );
        assert!(eng7.poll_mib_cmd_clanker_v1(&hal, 7, supported));
        assert_eq!(eng7.features, 0);
        assert_eq!(
            hal.read32(regs::NPU_MIB_TUN_ACK7),
            (TUN_MIB_ACK_MAGIC << 24) | (7 << 16) | (0 << 12) | (0 << 8)
        );

        // Wrong version in v1 parser must be rejected.
        hal.write32(
            regs::NPU_MIB_TUN_CMD,
            (TUN_MIB_CMD_MAGIC << 24) | (8 << 16) | (2 << 12) | v1_feats,
        );
        assert!(!eng7.poll_mib_cmd_clanker_v1(&hal, 7, supported));
    }
}
