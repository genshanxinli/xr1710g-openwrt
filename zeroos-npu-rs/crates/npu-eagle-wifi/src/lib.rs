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
    MsduPgPool, RxBufIdPool, TxTokenElasticPool, TxTokenPool, MSDU_PG_COUNT, MSDU_PG_SIZE,
    RX_BUFID_COUNT, TX_CENTRAL_SLOTS, TX_ELASTIC_MAGIC, TX_ELASTIC_TOTAL_BYTES, TX_JUMBO_COUNT,
    TX_JUMBO_FIRST, TX_JUMBO_PAIRS, TX_Q_MASK, TX_Q_SLOTS, TX_TOKEN_COUNT, TX_TOKEN_HOST_SW,
    TX_TOKEN_TERM,
};
pub use emlsr::{
    emlsr_flags, emlsr_fw_flags, emlsr_lookup_fast, EmlsrEntry, EmlsrRoute, EmlsrTable,
    EMLSR_SLOTS, EMLSR_SLOT_SIZE, EMLSR_TABLE_BASE, EMLSR_TABLE_PHYS, WCID_SLOT_BASE,
    WCID_SLOT_COUNT, WCID_SLOT_INVALID, WCID_SLOT_PHYS,
};
pub use gate::{
    gate_dma_addr_ok, gate_dma_range_ok, gate_host_bus_dma_range_ok, gate_ring_allowed,
    gate_validate_hif_base, RING_MASK_GET_RXDESC, RING_MASK_RX_TXDONE_HW, RING_MASK_SET_DESC,
    RING_MASK_SET_PCIE_ADDR, RING_MASK_TX_BUF_HW, RING_MASK_TX_RING_PCIE,
};
pub use hart1_erxd::{
    ErxdConfig, ErxdState, ErxdStats, IND_CMD_RING_SIZE, MSDU_PG_MAX_RXD, RXD1_LS0_BIT,
    RXD1_MSEG_BIT, TXQ_RING_SIZE,
};
pub use hart2_etxf::{
    EtxfConfig, EtxfState, EtxfStats, NpuTxMode, EAGLE_PKT_BUF_SHIFT, EAGLE_PKT_HEADROOM,
    EAGLE_TXD_SLOT_SHIFT, EAGLE_TX_DESC_CTRL, EAGLE_TX_HOST_BUDGET, EAGLE_TX_RING0_SIZE,
    EAGLE_TX_RING1_SIZE, EAGLE_TX_RING_ROOM, TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1,
    TDMA_RX_RING_SIZE,
};
pub use hart3_ec3l::{
    Ec3lConfig, Ec3lState, Ec3lStats, EAGLE_TXDONE_REPORT_MAX, EAGLE_TXD_BYTES, EAGLE_TXD_WORDS,
    HOST_IN_RING_MAX, HOST_OUT_RING_SIZE, TXDONE_RING_SIZE,
};
pub use hart4_erfl::{
    ErflConfig, ErflState, ErflStats, EAGLE_PG_DESC_CTRL, EAGLE_RX_DESC_CTRL, MSDU_PG_RING0_SIZE,
    MSDU_PG_RING1_SIZE, MSDU_PG_RING2_SIZE,
};

use core::sync::atomic::{AtomicU32, Ordering};

/// Live Hart2 TX ring CPU indices mirrored by Hart 2 so Hart 0 can answer
/// `WlanGetCmd::WaitNpuInfo(0/1/2)` without aliasing Hart 2's `EtxfState`.
/// Reset to `[0, 0]` on `reset_states` and `WaitTxRingPcieAddr(0/1/2)`.
pub static LIVE_TX_CIDX: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

/// Read the mirrored live Hart2 TX ring CPU indices (`Relaxed` aligned 32-bit accesses).
#[inline(always)]
pub fn live_tx_cidx() -> [u32; 2] {
    [
        LIVE_TX_CIDX[0].load(Ordering::Relaxed),
        LIVE_TX_CIDX[1].load(Ordering::Relaxed),
    ]
}

/// Publish Hart 2's current `tx_cidx[0..2]` into the shared live mirror.
#[inline(always)]
pub fn mirror_live_tx_cidx(tx_cidx: [u32; 2]) {
    core::sync::atomic::fence(Ordering::SeqCst);
    LIVE_TX_CIDX[0].store(tx_cidx[0], Ordering::Relaxed);
    LIVE_TX_CIDX[1].store(tx_cidx[1], Ordering::Relaxed);
    core::sync::atomic::fence(Ordering::SeqCst);
}

/// Publish a single band's live TX ring CPU index (single-writer: Hart 2 -> band 0, Hart 5 -> band 1).
#[inline(always)]
pub fn mirror_live_tx_cidx_band(band: usize, cidx: u32) {
    if band < 2 {
        core::sync::atomic::fence(Ordering::SeqCst);
        LIVE_TX_CIDX[band].store(cidx, Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::SeqCst);
    }
}

/// Reset the shared live TX ring CPU index mirror to `[0, 0]`.
#[inline(always)]
pub fn reset_live_tx_cidx() {
    core::sync::atomic::fence(Ordering::SeqCst);
    mirror_live_tx_cidx([0, 0]);
    core::sync::atomic::fence(Ordering::SeqCst);
}

/// Data SRAM scalar tracking currently armed eMLSR WCID slots.
/// When `0`, Hart 2 / Hart 5 / Hart 3 bypass eMLSR lookups with zero uncached DRAM reads.
static EMLSR_ARMED_COUNT: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
pub fn emlsr_armed_count() -> u32 {
    EMLSR_ARMED_COUNT.load(Ordering::Relaxed)
}

#[inline(always)]
pub fn set_emlsr_armed_count(n: u32) {
    core::sync::atomic::fence(Ordering::SeqCst);
    EMLSR_ARMED_COUNT.store(n, Ordering::Relaxed);
    core::sync::atomic::fence(Ordering::SeqCst);
}

/// Synchronous quiesce flag mirroring ClankerNPU's `eagle_stopping`:
/// set immediately on `mt7996_npu_hw_stop()` / `WaitInodeStopAction(1)` and cleared only
/// right before Hart 0 re-enables the datapath.
static WIFI_STOPPING: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
pub fn set_wifi_stopping(stopping: bool) {
    core::sync::atomic::fence(Ordering::SeqCst);
    WIFI_STOPPING.store(if stopping { 1 } else { 0 }, Ordering::Relaxed);
    core::sync::atomic::fence(Ordering::SeqCst);
}

#[inline(always)]
pub fn wifi_is_stopping() -> bool {
    WIFI_STOPPING.load(Ordering::Relaxed) != 0
}

/// Live runtime `force_to_cpu` flag mirroring `WlanSetCmd::WaitIsForceToCpu`:
/// published by Hart 0 after every mailbox dispatch (even when `cfg_gen` does not bump)
/// and observed lock-free by Hart 1 (`ERXD`) without cross-hart aliasing of `ErxdState`.
static WIFI_FORCE_TO_CPU: AtomicU32 = AtomicU32::new(0);

#[inline(always)]
pub fn set_wifi_force_to_cpu(force: bool) {
    core::sync::atomic::fence(Ordering::SeqCst);
    WIFI_FORCE_TO_CPU.store(if force { 1 } else { 0 }, Ordering::Relaxed);
    core::sync::atomic::fence(Ordering::SeqCst);
}

#[inline(always)]
pub fn wifi_is_force_to_cpu() -> bool {
    WIFI_FORCE_TO_CPU.load(Ordering::Relaxed) != 0
}

#[inline(always)]
pub(crate) const fn to_uncached_addr(addr: u32) -> u32 {
    if addr >= 0x4000_0000 {
        (addr & 0x3FFF_FFFF) | 0x4000_0000
    } else {
        addr
    }
}

#[inline(always)]
pub(crate) const fn to_dma_phys_addr(addr: u32) -> u32 {
    if addr >= 0x4000_0000 {
        (addr & 0x3FFF_FFFF) | 0x8000_0000
    } else {
        addr
    }
}

#[inline(never)]
pub(crate) const fn eagle_buf_uncached(rx_pkt_buf_base: u32, buf_id: u32) -> u32 {
    to_uncached_addr(rx_pkt_buf_base).wrapping_add(buf_id << EAGLE_PKT_BUF_SHIFT)
}

#[inline(never)]
pub(crate) const fn eagle_buf_phys(rx_pkt_buf_base: u32, buf_id: u32) -> u32 {
    to_dma_phys_addr(rx_pkt_buf_base.wrapping_add(buf_id << EAGLE_PKT_BUF_SHIFT))
        .wrapping_add(EAGLE_PKT_HEADROOM)
}

/// Resolve a ring MMIO register offset relative to `base`, or fall back to a
/// validated absolute HIF0/HIF1 MMIO address for dual-HIF topologies (MT7996E
/// PCIe0 + PCIe2 where Band 2 rings live in `HIF1 = 0x2800_xxxx`).
#[inline(never)]
pub(crate) const fn resolve_hif_reg(base: npu_hal_iface::HifMmioBase, reg_off: u32) -> Option<u32> {
    if let Some(a) = base.offset(reg_off) {
        return Some(a);
    }
    if let Some(b) = npu_hal_iface::HifMmioBase::new(0, reg_off) {
        return Some(b.addr());
    }
    if let Some(b) = npu_hal_iface::HifMmioBase::new(1, reg_off) {
        return Some(b.addr());
    }
    None
}
