//! XR1710G Eagle Wi-Fi Initialization & 34 SET / 11 GET Mailbox Host Handshake.
//!
//! Strictly `#![no_std]`, `#![forbid(unsafe_code)]`, zero third-party dependencies.
//! Connects `npu-mbox-abi`'s mailbox state machine to `npu-eagle-wifi` hardware ring
//! configurations, buffer/token pools, and runtime control tables.

#![no_std]
#![forbid(unsafe_code)]

pub mod context;
pub mod handlers_get;
pub mod handlers_set;
pub mod runtime_tables;
pub mod sram_layout;

pub use context::{
    EagleHartConfigs, RuntimeCounters, WifiInitContext, WifiInitMboxAdapter, WifiMboxController,
    DEFAULT_ACK_SN_DELTA, EAGLE_NPU_SUPPORT_MAP, HIF0_MMIO_BASE, HIF1_MMIO_BASE,
    MSDU_PG_BITMAP_WORDS,
};
pub use runtime_tables::{
    emlsr_disarm_wcid, emlsr_update_slot, ApmControlState, BaWinEntry, BaWinTable, RatelimitEntry,
    BA_WIN_TABLE_SLOTS, RATELIMIT_TABLE_SLOTS,
};
pub use sram_layout::{
    eagle_ring_desc_base, sram_block_addr, sram_type, EagleSramMap, EAGLE_BUS_ADDR_MASK,
    EAGLE_ICV_ERR_WORDS,
    EAGLE_MSDU_PG_MAX_SIZES, EAGLE_NPU_VERSION, EAGLE_RING_ALL, EAGLE_RING_IND_CMD0,
    EAGLE_RING_IND_CMD1, EAGLE_RING_MSDU_PG0, EAGLE_RING_MSDU_PG1, EAGLE_RING_MSDU_PG2,
    EAGLE_RING_RX0, EAGLE_RING_RX1, EAGLE_RING_RX2, EAGLE_RING_TXDONE0, EAGLE_RING_TXDONE1,
    EAGLE_RRO_ADDR_ELEM_SLOTS, EAGLE_RRO_MAX_SESSION, EAGLE_RRO_PARTICULAR_SESSION,
    EAGLE_RX0_MAX_ENTRIES, EAGLE_RX0_WIN, EAGLE_RX1_MAX_ENTRIES, EAGLE_RX1_WIN,
    EAGLE_RX_RING_MAX_IDX, EAGLE_TOKEN_ID_MAX, EAGLE_TOKEN_ID_MIN, EAGLE_TXDONE_MAX_ENTRIES,
    EAGLE_TXDONE_RING_BYTES, EAGLE_TX_BUF_CLEAR_BYTES, EAGLE_TX_BUF_SLOT, EAGLE_TX_RING_ENTRIES,
    EAGLE_TX_TOKEN_SRAM_SLOTS, MT7996_RING_DESC_OFFSETS, PCIE0_WIN_BASE, PCIE0_WIN_END,
    PCIE1_WIN_BASE, PCIE1_WIN_END,
    PCIE2_WIN_BASE, PCIE2_WIN_END, RX_BUFID_SRAM_CAPACITY, TDMA_FC_CFG0, TDMA_FC_CFG2,
    TDMA_GLB_CFG, TDMA_INT_CFG0, TDMA_INT_CFG1, TDMA_RX_CFG, TDMA_RX_DESC_SIZE, TDMA_RX_RINGS,
    TDMA_RX_RING_DESCS, TDMA_RX_RING_STRIDE, TDMA_TX_RING0_BASE, TDMA_TX_RING0_CFG,
    TDMA_TX_RING0_DESCS, TDMA_TX_RING0_IDX, TDMA_WIFI_BUF_CFG,
};
