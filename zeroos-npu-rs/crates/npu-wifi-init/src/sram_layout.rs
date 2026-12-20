//! Deterministic Buffer SRAM layout, MT7996 Eagle descriptor offsets, and
//! AN7581 PCIe inbound window registers.
//!
//! All constants mirror `ClankerNPU/{npu_regs.h,npu_wifi.h,npu_wifi_eagle.c}`
//! and `npu-sram`.

use npu_sram::{
    align_up_32, buffer_sram_block_size, buffer_sram_total_aligned, BufferSramRegion,
    BUFFER_SRAM_BASE, BUFFER_SRAM_SIZE, BUFFER_SRAM_TAIL_140_OFF, BUFFER_SRAM_TAIL_41_OFF,
    EAGLE_BUFFER_SRAM_BLOCKS,
};

/// Live Buffer SRAM allocation telemetry exported for Hart 0 `ndbg` reporting.
pub const BUFFER_SRAM_ALLOC_COUNT: u32 = EAGLE_BUFFER_SRAM_BLOCKS.len() as u32;
pub const BUFFER_SRAM_USED_BYTES: u32 = buffer_sram_total_aligned(&EAGLE_BUFFER_SRAM_BLOCKS);

/// AN7581 PCIe 0/1/2 inbound window registers (`ClankerNPU/npu_regs.h:112-117`).
pub const PCIE0_WIN_BASE: u32 = 0x1FC0_8030;
pub const PCIE0_WIN_END: u32 = 0x1FC0_8034;
pub const PCIE1_WIN_BASE: u32 = 0x1FC2_8030;
pub const PCIE1_WIN_END: u32 = 0x1FC2_8034;
pub const PCIE2_WIN_BASE: u32 = 0x1FC4_8030;
pub const PCIE2_WIN_END: u32 = 0x1FC4_8034;

/// AN7581 TDMA MMIO registers & geometry (`ClankerNPU/npu_wifi.h:17-57`, `npu_tdma.c:385-563`).
pub const TDMA_TX_RING0_BASE: u32 = 0x1FB5_0800;
pub const TDMA_TX_RING0_CFG: u32 = 0x1FB5_0804;
pub const TDMA_TX_RING0_IDX: u32 = 0x1FB5_0808;
pub const TDMA_TX_RING0_DIDX: u32 = 0x1FB5_080C;
pub const TDMA_GLB_CFG: u32 = 0x1FB5_0A04;
pub const TDMA_INT_CFG0: u32 = 0x1FB5_0A28;
pub const TDMA_INT_CFG1: u32 = 0x1FB5_0A2C;
pub const TDMA_WIFI_BUF_CFG: u32 = 0x1FB5_0FE8;
pub const TDMA_FC_CFG0: u32 = 0x1FB5_21F0;
pub const TDMA_FC_CFG2: u32 = 0x1FB5_2230;
pub const TDMA_RX_CFG: u32 = 0x1FB5_4710;
pub const TDMA_TX_RING0_DESCS: u32 = 2_048;
pub const TDMA_RX_RINGS: usize = 2;
pub const TDMA_RX_RING_DESCS: u32 = 1_024;
pub const TDMA_RX_DESC_SIZE: u32 = 32;
pub const TDMA_RX_RING_STRIDE: u32 = 0x8000;

/// Eagle ring indices carried in `WlanMboxHeader::ifindex` (`ClankerNPU/npu_wifi.h:284-294`).
pub const EAGLE_RING_RX0: u8 = 0;
pub const EAGLE_RING_RX1: u8 = 1;
pub const EAGLE_RING_RX2: u8 = 2;
pub const EAGLE_RING_MSDU_PG0: u8 = 5;
pub const EAGLE_RING_MSDU_PG1: u8 = 6;
pub const EAGLE_RING_MSDU_PG2: u8 = 7;
pub const EAGLE_RING_IND_CMD0: u8 = 8;
pub const EAGLE_RING_IND_CMD1: u8 = 9;
pub const EAGLE_RING_TXDONE0: u8 = 10;
pub const EAGLE_RING_TXDONE1: u8 = 11;
pub const EAGLE_RING_ALL: u8 = 15;

/// MT7996 Eagle ring geometry constants (`ClankerNPU/npu_wifi.h` & `npu_wifi_eagle.c`).
pub const EAGLE_RX_RING_MAX_IDX: u32 = 1_535;
pub const EAGLE_RX0_MAX_ENTRIES: u32 = 1_536;
pub const EAGLE_RX1_MAX_ENTRIES: u32 = 1_024;
pub const EAGLE_MSDU_PG_MAX_SIZES: [u32; 3] = [256, 512, 1_024];
pub const EAGLE_TXDONE_MAX_ENTRIES: u32 = 512;
pub const EAGLE_TXDONE_RING_BYTES: u32 = 0x2000;
pub const EAGLE_TX_BUF_SLOT: u32 = 256;
pub const EAGLE_TX_BUF_CLEAR_BYTES: u32 = 144;
pub const EAGLE_TX_RING_ENTRIES: [u32; 2] = [1_024, 1_024];
/// MT7996 `MT7996_HW_TOKEN_SIZE`: the NPU owns hardware TX tokens `0..8191`.
/// Type 18 (token ring) and type 28 (token->WCID overlay) are sized to this
/// exact slot count, and `npu_eagle_wifi::TX_TOKEN_COUNT` is shrunk to the
/// same 8,192. Host SW tokens (`>= 8,192`, including jumbo ids 13,056..13,311)
/// live outside NPU Buffer SRAM.
pub const EAGLE_TX_TOKEN_SRAM_SLOTS: u32 = 8_192;
pub const EAGLE_RRO_MAX_SESSION: u32 = 1_024;
pub const EAGLE_RRO_PARTICULAR_SESSION: u32 = 1_024;
pub const EAGLE_RRO_ADDR_ELEM_SLOTS: usize = 128;
pub const EAGLE_ICV_ERR_WORDS: u32 = 1_026;
pub const EAGLE_TOKEN_ID_MIN: u32 = 0x07FF;
/// Token ID ceiling accepted by `WaitTokenIdSize`. Hardware FPU/token SRAM only
/// owns `8,192` slots (`MT7996_HW_TOKEN_SIZE` / `EAGLE_TX_TOKEN_SRAM_SLOTS`);
/// jumbo ids (`13,056..13,311`) belong to the Host SW token space and are never
/// allocated by the NPU. Keep this aligned with `TX_TOKEN_COUNT`.
pub const EAGLE_TOKEN_ID_MAX: u32 = EAGLE_TX_TOKEN_SRAM_SLOTS;
pub const EAGLE_NPU_VERSION: u32 = (7u32 << 16) | 8;
/// Maximum RX BufIDs fitting in Buffer SRAM Block 138 (`0x6000` B with 12 B header): `(0x6000 - 12) / 2 = 12_282`.
pub const RX_BUFID_SRAM_CAPACITY: u32 = (0x6000 - 12) / 2;

/// MT7996 Eagle PCIe window spans. `EAGLE_RX0_WIN` is the offset of RX1
/// (`RRO_BAND2`) inside type 1; it ends the PCIe0 window. `EAGLE_RX1_WIN`
/// is the span of the PCIe2 window starting at RX1.
///
/// Plan 2 window reorder: PCIe0 owns rx0, tx0, tx1, pg0..2 and ind
/// (`[0x00000, 0x1B020)`), while PCIe2 owns only rx1 (`[0x1B020, 0x1F040)`).
/// The window sum is exactly the 0x1F040 type-1 PCIE_DESC_BLOCK, so the
/// historical `EAGLE_RX1_WIN = 0x0C020` 16 KiB overrun is gone.
pub const EAGLE_RX0_WIN: u32 = 0x1B020;
pub const EAGLE_RX1_WIN: u32 = 0x04020;
/// 29-bit physical/bus address mask used by AN7581 PCIe windows & `GET_WAIT_RXDESC_BASE`.
pub const EAGLE_BUS_ADDR_MASK: u32 = 0x1FFF_FFFF;

/// MT7996 tri-band descriptor offsets inside SRAM block type 1 (`ClankerNPU/npu_wifi_eagle.c:223-226`).
/// Indexed by `ring_id - 1` for `ring_id` in `1..=9`:
/// 1=rx0, 2=rx1, 3=tx0, 4=tx1, 5=pg0 alias, 6=ind, 7=pg0, 8=pg1, 9=pg2.
///
/// Plan 2 reorder: rx0, tx0, tx1, pg0..2 and ind are packed contiguously for
/// the PCIe0 window; rx1 (`RRO_BAND2`) is isolated at the tail for PCIe2.
/// tx0 and tx1 are both 1024 entries after the type-1 +8 KiB expansion.
pub const MT7996_RING_DESC_OFFSETS: [u32; 9] = [
    0x00000, 0x1B020, 0x06020, 0x0A020, 0x0E020, 0x15020, 0x0E020, 0x0F020, 0x11020,
];

/// Well-known Buffer SRAM `addr_type` IDs from `npu-sram` and `ClankerNPU/npu_sram.c`.
pub mod sram_type {
    pub const PCIE_DESC_BLOCK: u16 = 1;
    pub const TXQ_RING0: u16 = 2;
    pub const TXQ_RING1: u16 = 3;
    pub const DBG_CNT_5G: u16 = 9;
    pub const DBG_CNT_2G: u16 = 10;
    pub const DBG_CNT_TRI: u16 = 11;
    pub const MSEG_RING0: u16 = 14;
    pub const MSEG_RING1: u16 = 15;
    pub const TX_STAGE_RING0: u16 = 16;
    pub const TX_STAGE_RING1: u16 = 17;
    pub const TX_TOKEN_POOL: u16 = 18;
    pub const ICV_ERR_TABLE: u16 = 22;
    pub const TXDONE_ID_TABLE: u16 = 23;
    pub const IND_CMD_STATE: u16 = 25;
    pub const MSDU_PG_META: u16 = 26;
    pub const TX_BUF_STATE: u16 = 28;
    pub const MSDU_PG_BITMAP: u16 = 29;
    pub const JUMBO_STACK_POOL: u16 = 31;
    pub const STA_Q41: u16 = 41;
    pub const TDMA_TX_RING: u16 = 132;
    pub const TDMA_RX_RING: u16 = 133;
    pub const RX_BUFID_POOL: u16 = 138;
}

/// Deterministic compile-time Buffer SRAM address lookup matching `npu-sram`.
#[inline]
pub const fn sram_block_addr(addr_type: u16) -> u32 {
    if addr_type == sram_type::STA_Q41 {
        return BUFFER_SRAM_BASE + BUFFER_SRAM_TAIL_41_OFF;
    }
    if addr_type == 140 {
        return BUFFER_SRAM_BASE + BUFFER_SRAM_TAIL_140_OFF;
    }
    let mut off = 0u32;
    let mut i = 0usize;
    while i < EAGLE_BUFFER_SRAM_BLOCKS.len() {
        let blk = EAGLE_BUFFER_SRAM_BLOCKS[i];
        match blk.region {
            BufferSramRegion::FixedTailAqmType41 | BufferSramRegion::FixedTailTunnelExtType140 => {}
            _ => {
                if blk.addr_type == addr_type {
                    return BUFFER_SRAM_BASE + off;
                }
                off += align_up_32(blk.raw_size);
            }
        }
        i += 1;
    }
    0
}

/// Compute descriptor ring base inside the PCIe descriptor SRAM block (`ring_id` in `1..=9`),
/// mirroring `eagle_ring_desc_base` in `ClankerNPU/npu_wifi_eagle.c:218-250`.
#[inline]
pub const fn eagle_ring_desc_base(pcie_desc_base: u32, ring_id: u32) -> u32 {
    if pcie_desc_base == 0 || ring_id < 1 || ring_id > 9 {
        return 0;
    }
    pcie_desc_base.wrapping_add(MT7996_RING_DESC_OFFSETS[(ring_id - 1) as usize])
}

/// Default SRAM-backed addresses for Eagle Wi-Fi pools and shared queues.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EagleSramMap {
    pub pcie_desc_base: u32,
    pub txq_base: [u32; 2],
    pub mseg_base: [u32; 2],
    pub dbg_cnt_2g: u32,
    pub dbg_cnt_5g: u32,
    pub dbg_cnt_tri: u32,
    pub tx_stage_base: [u32; 2],
    pub tx_token_pool_base: u32,
    pub tx_jumbo_stack_base: u32,
    pub icv_err_table: u32,
    pub txdone_ids_base: u32,
    pub ind_cmd_state_base: u32,
    pub tx_buf_state_base: u32,
    pub msdu_pg_bitmap_base: u32,
    pub sta_q41_base: u32,
    pub tdma_tx_ring_base: u32,
    pub tdma_rx_ring_base: u32,
    pub rx_bufid_pool_base: u32,
}

impl EagleSramMap {
    /// Canonical AN7581 Buffer SRAM layout derived from `npu-sram`.
    pub const fn default_an7581() -> Self {
        // TX token pool block (type 18, 0x4020 B = 16,416 B) holds the 8,192
        // hardware slots owned by the NPU (`12 + 8,192 * 2 = 0x400C B`).
        // The retired jumbo stack (type 31) has no SRAM block, so
        // `tx_jumbo_stack_base == 0` disables `alloc_jumbo`/`init_jumbo`.
        let tx_token_pool_base = sram_block_addr(sram_type::TX_TOKEN_POOL);
        let tx_jumbo_stack_base = sram_block_addr(sram_type::JUMBO_STACK_POOL);
        Self {
            pcie_desc_base: sram_block_addr(sram_type::PCIE_DESC_BLOCK),
            txq_base: [
                sram_block_addr(sram_type::TXQ_RING0),
                sram_block_addr(sram_type::TXQ_RING1),
            ],
            mseg_base: [
                sram_block_addr(sram_type::MSEG_RING0),
                sram_block_addr(sram_type::MSEG_RING1),
            ],
            dbg_cnt_2g: sram_block_addr(sram_type::DBG_CNT_2G),
            dbg_cnt_5g: sram_block_addr(sram_type::DBG_CNT_5G),
            dbg_cnt_tri: sram_block_addr(sram_type::DBG_CNT_TRI),
            tx_stage_base: [
                sram_block_addr(sram_type::TX_STAGE_RING0),
                sram_block_addr(sram_type::TX_STAGE_RING1),
            ],
            tx_token_pool_base,
            tx_jumbo_stack_base,
            icv_err_table: sram_block_addr(sram_type::ICV_ERR_TABLE),
            txdone_ids_base: sram_block_addr(sram_type::TXDONE_ID_TABLE),
            ind_cmd_state_base: sram_block_addr(sram_type::IND_CMD_STATE),
            tx_buf_state_base: sram_block_addr(sram_type::TX_BUF_STATE),
            msdu_pg_bitmap_base: sram_block_addr(sram_type::MSDU_PG_BITMAP),
            sta_q41_base: sram_block_addr(sram_type::STA_Q41),
            tdma_tx_ring_base: sram_block_addr(sram_type::TDMA_TX_RING),
            tdma_rx_ring_base: sram_block_addr(sram_type::TDMA_RX_RING),
            rx_bufid_pool_base: sram_block_addr(sram_type::RX_BUFID_POOL),
        }
    }
}

const _: () = {
    let m = EagleSramMap::default_an7581();
    let end = BUFFER_SRAM_BASE + BUFFER_SRAM_SIZE;
    assert!(m.pcie_desc_base >= BUFFER_SRAM_BASE && m.pcie_desc_base < end);
    assert!(m.txq_base[0] >= BUFFER_SRAM_BASE && m.txq_base[0] < end);
    assert!(m.txq_base[1] >= BUFFER_SRAM_BASE && m.txq_base[1] < end);
    assert!(m.mseg_base[0] >= BUFFER_SRAM_BASE && m.mseg_base[0] < end);
    assert!(m.mseg_base[1] >= BUFFER_SRAM_BASE && m.mseg_base[1] < end);
    assert!(m.dbg_cnt_2g >= BUFFER_SRAM_BASE && m.dbg_cnt_2g < end);
    assert!(m.dbg_cnt_5g >= BUFFER_SRAM_BASE && m.dbg_cnt_5g < end);
    assert!(m.dbg_cnt_tri >= BUFFER_SRAM_BASE && m.dbg_cnt_tri < end);
    assert!(m.tx_stage_base[0] >= BUFFER_SRAM_BASE && m.tx_stage_base[0] < end);
    assert!(m.tx_stage_base[1] >= BUFFER_SRAM_BASE && m.tx_stage_base[1] < end);
    assert!(m.tx_token_pool_base >= BUFFER_SRAM_BASE && m.tx_token_pool_base < end);
    assert!(m.icv_err_table >= BUFFER_SRAM_BASE && m.icv_err_table < end);
    assert!(m.txdone_ids_base >= BUFFER_SRAM_BASE && m.txdone_ids_base < end);
    assert!(m.msdu_pg_bitmap_base >= BUFFER_SRAM_BASE && m.msdu_pg_bitmap_base < end);
    assert!(m.sta_q41_base >= BUFFER_SRAM_BASE && m.sta_q41_base < end);
    assert!(m.tdma_tx_ring_base >= BUFFER_SRAM_BASE && m.tdma_tx_ring_base + 0x10000 <= m.tdma_rx_ring_base);
    assert!(m.tdma_rx_ring_base + 0x10000 <= m.rx_bufid_pool_base);
    assert!(TDMA_RX_RING_DESCS * TDMA_RX_DESC_SIZE == TDMA_RX_RING_STRIDE);
    assert!(TDMA_RX_RING_STRIDE * (TDMA_RX_RINGS as u32) == 0x10000);
    assert!(TDMA_TX_RING0_DESCS * 32 == 0x10000);
    assert!(m.rx_bufid_pool_base >= BUFFER_SRAM_BASE && m.rx_bufid_pool_base < end);
    // Disjointness & L1 SER clear-span proofs:
    // - Wave 9 elastic SPSC TX token pool (`32 + 1024 + 1024 + 14336 == 0x4020 B`,
    //   512 Q0 + 512 Q1 + 7,168 H3_CENTRAL = 8,192 tokens) fits block type 18 (0x4020 B)
    //   with 0-SRAM delta and does not touch the ICV table,
    // - type 31 jumbo stack is retired (`sram_block_addr(31) == 0`),
    // - TX staging rings (type 16/17) hold 512 x 16 B = 0x2000 B each without overlapping,
    // - TX buf_state (type 28) holds 8,192 x u16 = 0x4000 B without touching MSDU PG bitmap.
    assert!(32 + 1024 + 1024 + 14336 == 0x4020);
    assert!(
        32 + npu_eagle_wifi::TX_Q_SLOTS * 2
            + npu_eagle_wifi::TX_Q_SLOTS * 2
            + npu_eagle_wifi::TX_CENTRAL_SLOTS * 2
            == 0x4020
    );
    assert!(m.tx_token_pool_base + 0x4020 <= m.icv_err_table);
    assert!(m.tx_jumbo_stack_base == 0);
    assert!(m.tx_stage_base[0] + 512 * 16 <= m.tx_stage_base[1]);
    assert!(m.tx_stage_base[1] + 512 * 16 <= m.tx_token_pool_base);
    assert!(
        m.tx_buf_state_base + EAGLE_TX_TOKEN_SRAM_SLOTS * 2 <= m.msdu_pg_bitmap_base
    );
    assert!(m.rx_bufid_pool_base + 12 + RX_BUFID_SRAM_CAPACITY * 2 <= m.sta_q41_base);
};

const _: () = {
    // Plan 2 PCIe descriptor-window proof: every ring fits the expanded
    // 0x1F040 type-1 block, tx1 is inside the PCIe0 window and rx1 is the
    // only ring in the PCIe2 window.
    let o = MT7996_RING_DESC_OFFSETS;
    let desc_block = match buffer_sram_block_size(sram_type::PCIE_DESC_BLOCK) {
        Some(sz) => sz,
        None => 0,
    };
    assert!(desc_block == 0x1F040);
    assert!(EAGLE_RX0_WIN == o[1]);
    assert!(EAGLE_RX0_WIN + EAGLE_RX1_WIN == desc_block);
    assert!(o[0] == 0);
    assert!(o[0] + EAGLE_RX0_MAX_ENTRIES * 16 <= o[2]);
    assert!(o[2] + EAGLE_TX_RING_ENTRIES[0] * 16 == o[3]);
    assert!(o[3] + EAGLE_TX_RING_ENTRIES[1] * 16 == o[6]);
    assert!(o[6] + EAGLE_MSDU_PG_MAX_SIZES[0] * 16 == o[7]);
    assert!(o[7] + EAGLE_MSDU_PG_MAX_SIZES[1] * 16 == o[8]);
    assert!(o[8] + EAGLE_MSDU_PG_MAX_SIZES[2] * 16 == o[5]);
    assert!(o[5] + EAGLE_RX0_MAX_ENTRIES * 16 == o[1]);
    assert!(o[3] + EAGLE_TX_RING_ENTRIES[1] * 16 <= EAGLE_RX0_WIN);
    assert!(o[1] + EAGLE_RX1_MAX_ENTRIES * 16 <= desc_block);
    assert!(o[4] == o[6]);
};
