//! XR1710G Stage N1 Eagle Wi-Fi Core (`#![no_std]`, `#![forbid(unsafe_code)]`).
//!
//! Implements the 4 Eagle Wi-Fi Hart state machines & S0 fast paths:
//! - Hart1 `ERXD`: RRO v3 RX descriptor / MSDU page processing & bridge delivery
//! - Hart2 `ETXF`: S0 TX fast path (`NPUTX=0`/`NPUTX=1` dual mode, power-of-2 masks,
//!   1 status read per batch, zero added per-frame MMIO, zero panic)
//! - Hart3 `EC3L`: Host adaptor IN/OUT drain & TXDONE token completion/reclaim
//! - Hart4 `ERFL`: RX data ring & MSDU PG ring buffer refill
//!
//! Plus PCIe HIF gate validation (`gate`), eMLSR 0x441A5000 table lookup (`emlsr`),
//! and BufID / TX token / MSDU PG pool management (`bufid`).

#![no_std]
#![forbid(unsafe_code)]

pub mod bufid;
pub mod emlsr;
pub mod gate;
pub mod hart1_erxd;
pub mod hart2_etxf;
pub mod hart3_ec3l;
pub mod hart4_erfl;

pub use bufid::{
    MsduPgPool, RxBufIdPool, TxTokenPool, MSDU_PG_COUNT, MSDU_PG_SIZE, RX_BUFID_COUNT,
    TX_JUMBO_COUNT, TX_JUMBO_FIRST, TX_JUMBO_PAIRS, TX_TOKEN_COUNT, TX_TOKEN_HOST_SW,
    TX_TOKEN_TERM,
};
pub use emlsr::{
    emlsr_flags, emlsr_fw_flags, emlsr_lookup_fast, EmlsrEntry, EmlsrRoute, EmlsrTable,
    EMLSR_SLOTS, EMLSR_SLOT_SIZE, EMLSR_TABLE_BASE, EMLSR_TABLE_PHYS, WCID_SLOT_BASE,
    WCID_SLOT_COUNT, WCID_SLOT_INVALID, WCID_SLOT_PHYS,
};
pub use gate::{
    gate_dma_addr_ok, gate_ring_allowed, gate_validate_hif_base, RING_MASK_GET_RXDESC,
    RING_MASK_RX_TXDONE_HW, RING_MASK_SET_DESC, RING_MASK_SET_PCIE_ADDR, RING_MASK_TX_BUF_HW,
    RING_MASK_TX_RING_PCIE,
};
pub use hart1_erxd::{
    ErxdConfig, ErxdState, ErxdStats, IND_CMD_RING_SIZE, MSDU_PG_MAX_RXD, RXD1_MSEG_BIT,
    TXQ_RING_SIZE,
};
pub use hart2_etxf::{
    EtxfConfig, EtxfState, EtxfStats, NpuTxMode, EAGLE_PKT_BUF_SHIFT, EAGLE_PKT_HEADROOM,
    EAGLE_TXD_SLOT_SHIFT, EAGLE_TX_DESC_CTRL, EAGLE_TX_HOST_BUDGET, EAGLE_TX_RING0_SIZE,
    EAGLE_TX_RING1_SIZE, EAGLE_TX_RING_ROOM, TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1,
    TDMA_RX_RING_SIZE,
};
pub use hart3_ec3l::{
    Ec3lConfig, Ec3lState, Ec3lStats, EAGLE_TXDONE_REPORT_MAX, EAGLE_TXD_BYTES, EAGLE_TXD_WORDS,
    HOST_OUT_RING_SIZE, TXDONE_RING_SIZE,
};
pub use hart4_erfl::{
    ErflConfig, ErflState, ErflStats, EAGLE_PG_DESC_CTRL, EAGLE_RX_DESC_CTRL, MSDU_PG_RING0_SIZE,
    MSDU_PG_RING1_SIZE, MSDU_PG_RING2_SIZE,
};
