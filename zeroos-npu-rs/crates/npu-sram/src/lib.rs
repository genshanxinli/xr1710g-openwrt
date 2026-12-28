#![no_std]
#![forbid(unsafe_code)]

//! Compile-time memory layout proofs for AN7581 (XR1710G) Buffer SRAM, Data SRAM,
//! and DRAM windows. Every bound is statically verified by `const` assertions.

// ============================================================================
// 1. Buffer SRAM (480 KiB = 491,520 B at 0x3E80_0000..0x3E87_8000)
// ============================================================================

pub const BUFFER_SRAM_BASE: u32 = 0x3E80_0000;
pub const BUFFER_SRAM_SIZE: u32 = 0x0007_8000; // 491,520 B (480 KiB)
pub const BUFFER_SRAM_GUARD: u32 = 0x0000_1000; // 4,096 B (4 KiB)
pub const BUFFER_SRAM_ALIGN: u32 = 32;

/// Static envelope ceiling matching `ClankerNPU/npu_sram.c` (`SRAM_ENVELOPE_MAX`).
pub const BUFFER_SRAM_ENVELOPE_MAX: u32 = 0x0007_6EA0; // 487,072 B

pub const BUFFER_SRAM_TAIL_BASE_OFF: u32 = 0x0006_BA60;
pub const BUFFER_SRAM_TAIL_41_OFF: u32 = 0x0006_BA60;
pub const BUFFER_SRAM_TAIL_140_OFF: u32 = 0x0007_1A60;
pub const BUFFER_SRAM_EXPECTED_USED: u32 = 473_184; // 0x73860
pub const BUFFER_SRAM_EXPECTED_FREE_BEFORE_GUARD: u32 = 18_336; // 0x47A0
pub const BUFFER_SRAM_EXPECTED_FREE_AFTER_GUARD: u32 = 14_240; // 0x37A0

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BufferSramRegion {
    WifiRroMeta,
    EagleQueuesPools,
    BridgeTdmaPpe,
    FixedTailAqmType41,
    FixedTailTunnelExtType140,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SramBlockSpec {
    pub addr_type: u16,
    pub raw_size: u32,
    pub region: BufferSramRegion,
}

#[inline]
pub const fn align_up_32(size: u32) -> u32 {
    (size + (BUFFER_SRAM_ALIGN - 1)) & !(BUFFER_SRAM_ALIGN - 1)
}

/// Exact 24 active Eagle Buffer SRAM blocks grouped into 5 regions.
/// Zero new large tables may be added here; new buffers must live in DRAM or ABI v2 `DP_Arena`.
/// Type 31 (JUMBO_STACK_POOL) is retired: HW tokens are capped at 8192, so the
/// 128-pair jumbo stack (13,056..13,312) can never be armed and its 0x620 B
/// aligned block is reclaimed (see Wave 8 M3 plan2/plan1-fallback patches).
pub const EAGLE_BUFFER_SRAM_BLOCKS: [SramBlockSpec; 24] = [
    // Region 1: Wi-Fi RRO & Ring Metadata (8 blocks)
    SramBlockSpec { addr_type: 1, raw_size: 0x1F040, region: BufferSramRegion::WifiRroMeta },
    SramBlockSpec { addr_type: 2, raw_size: 0x01800, region: BufferSramRegion::WifiRroMeta },
    SramBlockSpec { addr_type: 3, raw_size: 0x01800, region: BufferSramRegion::WifiRroMeta },
    SramBlockSpec { addr_type: 9, raw_size: 0x003E8, region: BufferSramRegion::WifiRroMeta },
    SramBlockSpec { addr_type: 10, raw_size: 0x003E8, region: BufferSramRegion::WifiRroMeta },
    SramBlockSpec { addr_type: 11, raw_size: 0x00078, region: BufferSramRegion::WifiRroMeta },
    SramBlockSpec { addr_type: 14, raw_size: 0x00600, region: BufferSramRegion::WifiRroMeta },
    SramBlockSpec { addr_type: 15, raw_size: 0x00600, region: BufferSramRegion::WifiRroMeta },
    // Region 2: Eagle TX/RX Queues & Token/BufID Pools (10 blocks)
    SramBlockSpec { addr_type: 16, raw_size: 0x02000, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 17, raw_size: 0x02000, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 18, raw_size: 0x04020, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 22, raw_size: 0x01008, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 23, raw_size: 0x00400, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 25, raw_size: 0x00040, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 26, raw_size: 0x00010, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 28, raw_size: 0x04000, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 29, raw_size: 0x01000, region: BufferSramRegion::EagleQueuesPools },
    SramBlockSpec { addr_type: 30, raw_size: 0x00100, region: BufferSramRegion::EagleQueuesPools },
    // Region 3: Bridge & TDMA/PPE Buffers (4 blocks)
    SramBlockSpec { addr_type: 129, raw_size: 0x13FFF, region: BufferSramRegion::BridgeTdmaPpe },
    SramBlockSpec { addr_type: 132, raw_size: 0x10000, region: BufferSramRegion::BridgeTdmaPpe },
    SramBlockSpec { addr_type: 133, raw_size: 0x10000, region: BufferSramRegion::BridgeTdmaPpe },
    SramBlockSpec { addr_type: 138, raw_size: 0x06000, region: BufferSramRegion::BridgeTdmaPpe },
    // Region 4: Fixed Tail — Compact STA-QLimit / AQM (1 block, type 41)
    SramBlockSpec { addr_type: 41, raw_size: 0x06000, region: BufferSramRegion::FixedTailAqmType41 },
    // Region 5: Fixed Tail — Extended Tunnel (1 block, type 140)
    SramBlockSpec { addr_type: 140, raw_size: 0x01E00, region: BufferSramRegion::FixedTailTunnelExtType140 },
];

pub const fn buffer_sram_total_aligned(blocks: &[SramBlockSpec]) -> u32 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while i < blocks.len() {
        sum += align_up_32(blocks[i].raw_size);
        i += 1;
    }
    sum
}

pub const fn buffer_sram_region_bytes(region: BufferSramRegion) -> u32 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while i < EAGLE_BUFFER_SRAM_BLOCKS.len() {
        if EAGLE_BUFFER_SRAM_BLOCKS[i].region as u8 == region as u8 {
            sum += align_up_32(EAGLE_BUFFER_SRAM_BLOCKS[i].raw_size);
        }
        i += 1;
    }
    sum
}

/// Returns `true` iff `addr_type` is one of the 24 frozen Eagle Buffer SRAM blocks.
pub const fn is_approved_buffer_sram_type(addr_type: u16) -> bool {
    buffer_sram_block_size(addr_type).is_some()
}

/// Returns the 32-byte-aligned byte size of an approved Buffer SRAM block, or `None` if unapproved.
pub const fn buffer_sram_block_size(addr_type: u16) -> Option<u32> {
    let mut i = 0usize;
    while i < EAGLE_BUFFER_SRAM_BLOCKS.len() {
        if EAGLE_BUFFER_SRAM_BLOCKS[i].addr_type == addr_type {
            return Some(align_up_32(EAGLE_BUFFER_SRAM_BLOCKS[i].raw_size));
        }
        i += 1;
    }
    None
}

// ============================================================================
// 2. Data SRAM (32 KiB usable: 0x3E90_0000..0x3E90_8000; alias above 0x3E90_8000)
// ============================================================================

pub const DATA_SRAM_BASE: u32 = 0x3E90_0000;
pub const DATA_SRAM_SIZE: u32 = 0x0000_8000; // 32 KiB
pub const DATA_SRAM_ALIAS_BASE: u32 = 0x3E90_8000;

pub const DATA_SRAM_GLOBALS_LIMIT: u32 = 0x3E90_4000; // __bss_end < 0x3E904000
/// Wave 9 `.sram_hot` partition bounds inside low Data SRAM (`0x3E90_00E0..0x3E90_3800`).
pub const DATA_SRAM_HOT_MIN_BASE: u32 = 0x3E90_00E0;
pub const DATA_SRAM_HOT_MAX_END: u32 = 0x3E90_3800;
pub const DATA_SRAM_HOT_BUDGET: u32 = 12 * 1024; // 12,288 B

/// W3-27 (`CANON-071` / `IDEA-NPU-02`): minimum preserved low Data SRAM headroom
/// (`1,920 B >= 13.5%` of the `14,208 B` low-area window `0x3E90_00E0..0x3E90_3860` / `0x4000`).
pub const DATA_SRAM_LOW_FREE_HEADROOM_MIN: u32 = 1_920;
/// O(1) WCID -> EMLSR slot hot index slots (`256 * u16 = 512 B`).
pub const SRAM_HOT_EMLSR_IDX_SLOTS: usize = 256;
/// FastTable 512-bucket hash heads (`512 * u16 = 1,024 B`).
pub const SRAM_HOT_FASTTAB_HEADS: usize = 512;
/// 64 B-aligned hot telemetry / heartbeat / Hart 3 `src=95` counters (`32 * u32 = 128 B`).
pub const SRAM_HOT_COUNTERS_COUNT: usize = 32;
/// Total byte footprint of the three `CANON-071` migrated hot tables (`1,664 B`).
pub const SRAM_HOT_MIGRATED_TABLES_BYTES: u32 =
    (SRAM_HOT_EMLSR_IDX_SLOTS * 2 + SRAM_HOT_FASTTAB_HEADS * 2 + SRAM_HOT_COUNTERS_COUNT * 4)
        as u32;

const _: () = {
    assert!(DATA_SRAM_HOT_MIN_BASE >= DATA_SRAM_BASE);
    assert!(DATA_SRAM_HOT_MAX_END <= DATA_SRAM_GLOBALS_LIMIT);
    assert!(DATA_SRAM_HOT_MIN_BASE + DATA_SRAM_HOT_BUDGET <= DATA_SRAM_HOT_MAX_END);
    assert!(SRAM_HOT_EMLSR_IDX_SLOTS * 2 == 512);
    assert!(SRAM_HOT_FASTTAB_HEADS * 2 == 1_024);
    assert!(SRAM_HOT_COUNTERS_COUNT * 4 == 128);
    assert!(SRAM_HOT_MIGRATED_TABLES_BYTES == 1_664);
    assert!(SRAM_HOT_MIGRATED_TABLES_BYTES <= DATA_SRAM_HOT_BUDGET);
    assert!(
        (DATA_SRAM_GLOBALS_LIMIT - DATA_SRAM_HOT_MIN_BASE) - DATA_SRAM_HOT_BUDGET
            >= DATA_SRAM_LOW_FREE_HEADROOM_MIN
    );
};

/// Validate a linked `.sram_hot` span against the Wave 9 12 KiB Data SRAM hot budget.
pub const fn verify_sram_hot_bounds(start: u32, end: u32) -> bool {
    start >= DATA_SRAM_HOT_MIN_BASE
        && end >= start
        && end <= DATA_SRAM_HOT_MAX_END
        && (end - start) <= DATA_SRAM_HOT_BUDGET
}

/// Validate `.sram_hot` bounds plus `CANON-071` low Data SRAM headroom (`>= 1,920 B` below `0x3E90_4000`).
pub const fn verify_sram_hot_with_headroom(start: u32, end: u32, bss_end: u32) -> bool {
    verify_sram_hot_bounds(start, end)
        && verify_bss_end(bss_end)
        && end <= bss_end
        && (DATA_SRAM_GLOBALS_LIMIT - bss_end) >= DATA_SRAM_LOW_FREE_HEADROOM_MIN
}
pub const OP_SCRATCH_BASE: u32 = 0x3E90_4000;
pub const OP_SCRATCH_SIZE: u32 = 0x0000_2000;
pub const OP_SCRATCH_END: u32 = OP_SCRATCH_BASE + OP_SCRATCH_SIZE;
pub const SRAM_GUARD1_BASE: u32 = 0x3E90_6000;
pub const SRAM_GUARD1_SIZE: u32 = 0x0000_0800;
pub const SRAM_GUARD1_END: u32 = SRAM_GUARD1_BASE + SRAM_GUARD1_SIZE;
pub const NDBG_BASE: u32 = 0x3E90_6800;
pub const NDBG_SIZE: u32 = 0x0000_1000;
pub const NDBG_END: u32 = NDBG_BASE + NDBG_SIZE;
pub const SRAM_PRIV_BASE: u32 = 0x3E90_7800; // W3 shared block (.sram_priv)
pub const SRAM_PRIV_SIZE: u32 = 0x0000_0800;
pub const SRAM_PRIV_END: u32 = SRAM_PRIV_BASE + SRAM_PRIV_SIZE;

/// Validate a linked `__bss_end` against AN7581 Data SRAM iron laws.
pub const fn verify_bss_end(bss_end: u32) -> bool {
    bss_end >= DATA_SRAM_BASE
        && bss_end < DATA_SRAM_GLOBALS_LIMIT
        && bss_end + NDBG_SIZE <= SRAM_PRIV_BASE
}

// ============================================================================
// 3. DRAM Fixed Windows (2 MiB: 0x8400_0000..0x8420_0000)
// ============================================================================

pub const DRAM_BASE: u32 = 0x8400_0000;
pub const DRAM_SIZE: u32 = 0x0020_0000; // 2 MiB
pub const DRAM_END: u32 = DRAM_BASE + DRAM_SIZE;
pub const DRAM_UNCACHED_DELTA: u32 = 0x4000_0000;

/// Tightened firmware + 8x16 KiB stacks ceiling (Fix A8).
pub const DRAM_FW_AND_STACKS_MAX: u32 = 0x8404_0000;
pub const STACK_SIZE_PER_HART: u32 = 0x4000;
pub const HART_COUNT: u32 = 8;

/// ABI v2 DP_Arena (1 MiB): 0x8404_0000..0x8414_0000
pub const DP_ARENA_BASE: u32 = 0x8404_0000;
pub const DP_ARENA_END: u32 = 0x8414_0000;

/// Host FastTable command slot window: 0x8414_0000..0x8418_0000
pub const FT_CMD_WIN_BASE: u32 = 0x8414_0000;
pub const FT_CMD_WIN_END: u32 = 0x8418_0000;

/// AOT operator slots (4 x 32 KiB): 0x8418_0000..0x841A_0000
pub const AOT_SLOT_BASE: u32 = 0x8418_0000;
pub const AOT_SLOT_SIZE: u32 = 0x0000_8000;
pub const AOT_SLOT_COUNT: u32 = 4;
pub const AOT_SLOT_END: u32 = AOT_SLOT_BASE + AOT_SLOT_SIZE * AOT_SLOT_COUNT;

/// Telemetry Ring: 0x841A_0000..0x841A_4000
pub const TLM_RING_BASE: u32 = 0x841A_0000;
pub const TLM_RING_SIZE: u32 = 0x0000_4000;
pub const TLM_RING_END: u32 = TLM_RING_BASE + TLM_RING_SIZE;

/// TR-471 page: 0x841A_4000..0x841A_5000
pub const TR471_BASE: u32 = 0x841A_4000;
pub const TR471_SIZE: u32 = 0x0000_1000;
pub const TR471_END: u32 = TR471_BASE + TR471_SIZE;

/// Shared windows: 0x841A_5000..0x841A_CA00
pub const SHARED_BASE: u32 = 0x841A_5000;
pub const EMLSR_TABLE_PHYS: u32 = 0x841A_5000;
pub const EMLSR_TABLE_SIZE: u32 = 0x0000_2000;
pub const WCID_SLOT_PHYS: u32 = 0x841A_7000;
pub const WCID_SLOT_SIZE: u32 = 0x0000_0400;
pub const FASTTAB_PHYS: u32 = 0x841A_7400;
pub const FASTTAB_SIZE: u32 = 0x0000_4000;
pub const TLM_CTL_PHYS: u32 = 0x841A_B400;
pub const TLM_CTL_SIZE: u32 = 0x0000_0400;
pub const TLM_LANE_PHYS: u32 = 0x841A_B800;
pub const TLM_LANE_SIZE: u32 = 0x0000_1000;
pub const L4S_STATE_PHYS: u32 = 0x841A_C800;
pub const L4S_STATE_SIZE: u32 = 0x0000_0200;
pub const SHARED_END: u32 = 0x841A_CA00;

/// Private firmware `.dram_bss` tail: 0x841B_0000..0x8420_0000 (320 KiB)
pub const DRAM_BSS_BASE: u32 = 0x841B_0000;
pub const DRAM_BSS_END: u32 = 0x8420_0000;
pub const DRAM_BSS_MAX_SIZE: u32 = DRAM_BSS_END - DRAM_BSS_BASE;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Window {
    pub name: &'static str,
    pub start: u32,
    pub end: u32,
}

pub const DRAM_WINDOWS: [Window; 8] = [
    Window { name: "fw_and_stacks", start: DRAM_BASE, end: DRAM_FW_AND_STACKS_MAX },
    Window { name: "dp_arena", start: DP_ARENA_BASE, end: DP_ARENA_END },
    Window { name: "ft_cmd_win", start: FT_CMD_WIN_BASE, end: FT_CMD_WIN_END },
    Window { name: "aot_slots", start: AOT_SLOT_BASE, end: AOT_SLOT_END },
    Window { name: "tlm_ring", start: TLM_RING_BASE, end: TLM_RING_END },
    Window { name: "tr471", start: TR471_BASE, end: TR471_END },
    Window { name: "shared", start: SHARED_BASE, end: SHARED_END },
    Window { name: "dram_bss", start: DRAM_BSS_BASE, end: DRAM_BSS_END },
];

pub const SHARED_SUBWINDOWS: [Window; 6] = [
    Window { name: "emlsr_table", start: EMLSR_TABLE_PHYS, end: EMLSR_TABLE_PHYS + EMLSR_TABLE_SIZE },
    Window { name: "wcid_slot", start: WCID_SLOT_PHYS, end: WCID_SLOT_PHYS + WCID_SLOT_SIZE },
    Window { name: "fasttab", start: FASTTAB_PHYS, end: FASTTAB_PHYS + FASTTAB_SIZE },
    Window { name: "tlm_ctl", start: TLM_CTL_PHYS, end: TLM_CTL_PHYS + TLM_CTL_SIZE },
    Window { name: "tlm_lane", start: TLM_LANE_PHYS, end: TLM_LANE_PHYS + TLM_LANE_SIZE },
    Window { name: "l4s_state", start: L4S_STATE_PHYS, end: L4S_STATE_PHYS + L4S_STATE_SIZE },
];

pub const DATA_SRAM_WINDOWS: [Window; 5] = [
    Window { name: "data_bss", start: DATA_SRAM_BASE, end: DATA_SRAM_GLOBALS_LIMIT },
    Window { name: "op_scratch", start: OP_SCRATCH_BASE, end: OP_SCRATCH_END },
    Window { name: "guard1", start: SRAM_GUARD1_BASE, end: SRAM_GUARD1_END },
    Window { name: "ndbg", start: NDBG_BASE, end: NDBG_END },
    Window { name: "sram_priv_w3", start: SRAM_PRIV_BASE, end: SRAM_PRIV_END },
];

/// Pairwise non-overlap and bounds verification helper (const-evaluable).
pub const fn verify_non_overlapping(windows: &[Window], min_addr: u32, max_addr: u32) -> bool {
    let mut i = 0usize;
    while i < windows.len() {
        let a = windows[i];
        if a.start >= a.end || a.start < min_addr || a.end > max_addr {
            return false;
        }
        let mut j = i + 1;
        while j < windows.len() {
            let b = windows[j];
            if a.start < b.end && b.start < a.end {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    true
}

/// Convert a DRAM physical address strictly within `[DRAM_BASE, DRAM_END)` to its NPU uncached alias.
pub const fn dram_phys_to_uncached(phys: u32) -> Option<u32> {
    if phys >= DRAM_BASE && phys < DRAM_END {
        Some(phys - DRAM_UNCACHED_DELTA)
    } else {
        None
    }
}

// ============================================================================
// Compile-time Proofs (const assert!)
// ============================================================================

const _: () = {
    // Buffer SRAM exact 24-block / 5-region proof
    assert!(EAGLE_BUFFER_SRAM_BLOCKS.len() == 24);
    let r1 = buffer_sram_region_bytes(BufferSramRegion::WifiRroMeta);
    let r2 = buffer_sram_region_bytes(BufferSramRegion::EagleQueuesPools);
    let r3 = buffer_sram_region_bytes(BufferSramRegion::BridgeTdmaPpe);
    let r4 = buffer_sram_region_bytes(BufferSramRegion::FixedTailAqmType41);
    let r5 = buffer_sram_region_bytes(BufferSramRegion::FixedTailTunnelExtType140);

    assert!(r1 + r2 + r3 == BUFFER_SRAM_TAIL_BASE_OFF);
    assert!(BUFFER_SRAM_TAIL_41_OFF + r4 == BUFFER_SRAM_TAIL_140_OFF);

    let total_used = buffer_sram_total_aligned(&EAGLE_BUFFER_SRAM_BLOCKS);
    assert!(total_used == r1 + r2 + r3 + r4 + r5);
    assert!(total_used == BUFFER_SRAM_EXPECTED_USED); // 473,184 B
    assert!(total_used <= BUFFER_SRAM_ENVELOPE_MAX); // <= 0x76EA0
    assert!(BUFFER_SRAM_ENVELOPE_MAX + BUFFER_SRAM_GUARD <= BUFFER_SRAM_SIZE);
    assert!(BUFFER_SRAM_SIZE == 491_520);
    assert!(BUFFER_SRAM_SIZE - total_used == BUFFER_SRAM_EXPECTED_FREE_BEFORE_GUARD); // 18,336 B
    assert!(
        BUFFER_SRAM_SIZE - total_used - BUFFER_SRAM_GUARD == BUFFER_SRAM_EXPECTED_FREE_AFTER_GUARD
    ); // 14,240 B

    // Ensure no duplicate addr_type in Buffer SRAM block table
    let mut i = 0usize;
    while i < EAGLE_BUFFER_SRAM_BLOCKS.len() {
        let mut j = i + 1;
        while j < EAGLE_BUFFER_SRAM_BLOCKS.len() {
            assert!(EAGLE_BUFFER_SRAM_BLOCKS[i].addr_type != EAGLE_BUFFER_SRAM_BLOCKS[j].addr_type);
            j += 1;
        }
        i += 1;
    }

    // Data SRAM proof
    assert!(DATA_SRAM_BASE + DATA_SRAM_SIZE == DATA_SRAM_ALIAS_BASE);
    assert!(SRAM_PRIV_END == DATA_SRAM_ALIAS_BASE);
    assert!(verify_non_overlapping(&DATA_SRAM_WINDOWS, DATA_SRAM_BASE, DATA_SRAM_ALIAS_BASE));
    assert!(verify_bss_end(0x3E90_3FFC));
    assert!(!verify_bss_end(0x3E90_4000));

    // DRAM windows proof (zero overlap + tightened 0x8404_0000 ceiling + .dram_bss tail)
    assert!(DRAM_BASE + HART_COUNT * STACK_SIZE_PER_HART < DRAM_FW_AND_STACKS_MAX);
    assert!(DRAM_FW_AND_STACKS_MAX == DP_ARENA_BASE);
    assert!(DP_ARENA_END == FT_CMD_WIN_BASE);
    assert!(FT_CMD_WIN_END == AOT_SLOT_BASE);
    assert!(AOT_SLOT_END == TLM_RING_BASE);
    assert!(TLM_RING_END == TR471_BASE);
    assert!(TR471_END == SHARED_BASE);
    assert!(EMLSR_TABLE_PHYS + EMLSR_TABLE_SIZE == WCID_SLOT_PHYS);
    assert!(WCID_SLOT_PHYS + WCID_SLOT_SIZE == FASTTAB_PHYS);
    assert!(FASTTAB_PHYS + FASTTAB_SIZE == TLM_CTL_PHYS);
    assert!(TLM_CTL_PHYS + TLM_CTL_SIZE == TLM_LANE_PHYS);
    assert!(TLM_LANE_PHYS + TLM_LANE_SIZE == L4S_STATE_PHYS);
    assert!(L4S_STATE_PHYS + L4S_STATE_SIZE == SHARED_END);
    assert!(SHARED_END <= DRAM_BSS_BASE);
    assert!(DRAM_BSS_END == DRAM_END);
    assert!(verify_non_overlapping(&DRAM_WINDOWS, DRAM_BASE, DRAM_END));
    assert!(verify_non_overlapping(&SHARED_SUBWINDOWS, SHARED_BASE, SHARED_END));
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_sram_exact_accounting_and_allowlist() {
        let used = buffer_sram_total_aligned(&EAGLE_BUFFER_SRAM_BLOCKS);
        assert_eq!(used, 473_184);
        assert!(used <= BUFFER_SRAM_ENVELOPE_MAX);
        assert_eq!(BUFFER_SRAM_SIZE - used, 18_336);
        assert_eq!(BUFFER_SRAM_SIZE - used - BUFFER_SRAM_GUARD, 14_240);

        for blk in EAGLE_BUFFER_SRAM_BLOCKS.iter() {
            assert!(is_approved_buffer_sram_type(blk.addr_type));
            assert_eq!(
                buffer_sram_block_size(blk.addr_type),
                Some(align_up_32(blk.raw_size))
            );
        }
        // Unapproved types must be rejected (zero new Buffer SRAM tables allowed)
        for bad in [0u16, 4, 31, 42, 139, 141, 255, 65535] {
            assert!(!is_approved_buffer_sram_type(bad));
            assert_eq!(buffer_sram_block_size(bad), None);
        }
    }

    #[test]
    fn data_sram_and_dram_zero_overlap() {
        assert!(verify_non_overlapping(
            &DATA_SRAM_WINDOWS,
            DATA_SRAM_BASE,
            DATA_SRAM_ALIAS_BASE
        ));
        assert!(verify_non_overlapping(&DRAM_WINDOWS, DRAM_BASE, DRAM_END));
        assert!(verify_non_overlapping(&SHARED_SUBWINDOWS, SHARED_BASE, SHARED_END));
        assert_eq!(dram_phys_to_uncached(DP_ARENA_BASE), Some(0x4404_0000));
        assert_eq!(dram_phys_to_uncached(0x83FF_FFFF), None);
        assert_eq!(dram_phys_to_uncached(DRAM_END), None);
    }

    #[test]
    fn canon071_data_sram_low_headroom_and_hot_table_budgets() {
        assert_eq!(DATA_SRAM_HOT_BUDGET, 12_288);
        assert_eq!(DATA_SRAM_LOW_FREE_HEADROOM_MIN, 1_920);
        assert_eq!(SRAM_HOT_EMLSR_IDX_SLOTS, 256);
        assert_eq!(SRAM_HOT_FASTTAB_HEADS, 512);
        assert_eq!(SRAM_HOT_COUNTERS_COUNT, 32);
        assert_eq!(SRAM_HOT_MIGRATED_TABLES_BYTES, 1_664);

        let low_window = DATA_SRAM_GLOBALS_LIMIT - DATA_SRAM_HOT_MIN_BASE;
        assert!(low_window - DATA_SRAM_HOT_BUDGET >= DATA_SRAM_LOW_FREE_HEADROOM_MIN);

        // Realistic Stage 1 layout: __sram_hot_start=0x3E90_0140, size=3,584 B -> end=0x3E90_0F40
        assert!(verify_sram_hot_with_headroom(
            0x3E90_0140,
            0x3E90_0F40,
            0x3E90_1000
        ));
        // Insufficient headroom below 0x3E90_4000 must fail
        assert!(!verify_sram_hot_with_headroom(
            0x3E90_0140,
            0x3E90_3140,
            0x3E90_3900
        ));
    }
}
