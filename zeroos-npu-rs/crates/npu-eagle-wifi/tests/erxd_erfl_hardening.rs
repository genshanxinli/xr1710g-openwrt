#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;

use npu_eagle_wifi::{
    ErflConfig, ErflState, ErxdConfig, ErxdState, MsduPgPool, RxBufIdPool, EAGLE_PG_DESC_CTRL,
    EAGLE_RX_DESC_CTRL,
};
use npu_hal_iface::{
    CacheOps, CycleCounter, DmaRingOps, HifMmioBase, HwMutexGuard, HwMutexOps, MmioOps,
    EAGLE_HIF0_LO,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TraceOp {
    Read32(u32),
    Write32(u32, u32),
    Rmb,
    Wmb,
    FenceRw,
    RingReadDidx(u32),
    RingWriteCidx(u32, u32),
    Lock(u8),
}

struct TraceHal {
    mem: RefCell<HashMap<u32, u32>>,
    trace: RefCell<Vec<TraceOp>>,
    cycles: RefCell<u32>,
}

impl TraceHal {
    fn new() -> Self {
        Self {
            mem: RefCell::new(HashMap::new()),
            trace: RefCell::new(Vec::new()),
            cycles: RefCell::new(0),
        }
    }

    fn clear_trace(&self) {
        self.trace.borrow_mut().clear();
    }

    fn ops(&self) -> Vec<TraceOp> {
        self.trace.borrow().clone()
    }
}

impl MmioOps for TraceHal {
    fn read32(&self, addr: u32) -> u32 {
        self.trace.borrow_mut().push(TraceOp::Read32(addr));
        *self.mem.borrow().get(&addr).unwrap_or(&0)
    }

    fn write32(&self, addr: u32, val: u32) {
        self.trace.borrow_mut().push(TraceOp::Write32(addr, val));
        self.mem.borrow_mut().insert(addr, val);
    }
}

impl CacheOps for TraceHal {
    fn fence_rw(&self) {
        self.trace.borrow_mut().push(TraceOp::FenceRw);
    }

    fn rmb(&self) {
        self.trace.borrow_mut().push(TraceOp::Rmb);
    }

    fn wmb(&self) {
        self.trace.borrow_mut().push(TraceOp::Wmb);
    }

    fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
}

struct TraceGuard(u8);

impl HwMutexGuard for TraceGuard {
    fn mutex_id(&self) -> u8 {
        self.0
    }
}

impl CycleCounter for TraceHal {
    fn mcycle(&self) -> u32 {
        let mut c = self.cycles.borrow_mut();
        *c = c.wrapping_add(10);
        *c
    }
}

impl HwMutexOps for TraceHal {
    type Guard<'a> = TraceGuard;

    fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
        self.trace.borrow_mut().push(TraceOp::Lock(id));
        Some(TraceGuard(id))
    }

    fn lock(&self, id: u8) -> Self::Guard<'_> {
        self.trace.borrow_mut().push(TraceOp::Lock(id));
        TraceGuard(id)
    }
}

impl DmaRingOps for TraceHal {
    fn ring_kick_reg(&self, reg_addr: u32, cidx: u32) {
        self.write32(reg_addr, cidx);
    }

    fn ring_read_didx(&self, ring_base: u32) -> u32 {
        self.trace.borrow_mut().push(TraceOp::RingReadDidx(ring_base));
        *self.mem.borrow().get(&(ring_base + 0x0C)).unwrap_or(&0)
    }

    fn ring_write_cidx(&self, ring_base: u32, cidx: u32) {
        self.trace
            .borrow_mut()
            .push(TraceOp::RingWriteCidx(ring_base, cidx));
        self.mem.borrow_mut().insert(ring_base + 0x08, cidx);
    }
}

#[test]
fn test_erxd_rro_v3_reads_data1_before_rmb_and_data0() {
    let hal = TraceHal::new();
    let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let ind_ring = 0x0010_0000u32;
    let sess_tbl = 0x0011_0000u32;

    hal.write32(ind_ring, 1024);
    hal.write32(ind_ring + 4, 0);
    hal.clear_trace();

    let cfg = ErxdConfig {
        hif_base: hif,
        ind_cmd_kick_off: 0x0508,
        ack_sn_off: 0x0510,
        ind_cmd_ring_base: ind_ring,
        session_tbl_base: sess_tbl,
        txq_base: [0, 0],
        mseg_base: [0, 0],
        rx_pkt_buf_base: 0,
    };
    let addr_elems = [0u32; 128];
    let msdu_pool = MsduPgPool::new(0x0020_0000, 0x0030_0000, 4);
    let rx_pool = RxBufIdPool::new(0x0021_0000, 64);
    let mut state = ErxdState::new();

    assert_eq!(
        state.poll_batch_rro_v3(&hal, &cfg, &addr_elems, &msdu_pool, &rx_pool, 1),
        1
    );

    let ops = hal.ops();
    let pos_d1 = ops
        .iter()
        .position(|&op| op == TraceOp::Read32(ind_ring + 4))
        .expect("must read data1");
    let pos_rmb = ops
        .iter()
        .position(|&op| op == TraceOp::Rmb)
        .expect("must emit rmb after gen check");
    let pos_d0 = ops
        .iter()
        .position(|&op| op == TraceOp::Read32(ind_ring))
        .expect("must read data0");
    assert!(
        pos_d1 < pos_rmb && pos_rmb < pos_d0,
        "DMA race: must read data1 ({pos_d1}) -> rmb ({pos_rmb}) -> data0 ({pos_d0})"
    );
}

#[test]
fn test_erxd_msdu_pg_free_rejects_u16_wraparound_corrupt_phys() {
    let hal = TraceHal::new();
    let hif = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let ind_ring = 0x0010_0000u32;
    let sess_tbl = 0x0011_0000u32;
    let bitmap_base = 0x0020_0000u32;
    let pages_base = 0x8100_0000u32;

    let msdu_pool = MsduPgPool::new(bitmap_base, pages_base, 8);
    msdu_pool.init(&hal);
    let mut cursor = 0u32;
    assert_eq!(msdu_pool.alloc_one(&hal, &mut cursor), Some(0));
    assert_eq!(hal.read32(bitmap_base) & 1, 0);

    let corrupt_phys = pages_base + (65536 << 7);
    let corrupt_uncached = (corrupt_phys & 0x3FFF_FFFF) | 0x4000_0000;
    hal.write32(corrupt_uncached + 124, 0);
    hal.write32(corrupt_uncached + 16, 0xFFFF);

    hal.write32(ind_ring, 1024);
    hal.write32(ind_ring + 4, 1);
    hal.write32(sess_tbl, corrupt_phys);
    hal.write32(sess_tbl + 4, 1 << 4);

    let cfg = ErxdConfig {
        hif_base: hif,
        ind_cmd_kick_off: 0x0508,
        ack_sn_off: 0x0510,
        ind_cmd_ring_base: ind_ring,
        session_tbl_base: sess_tbl,
        txq_base: [0, 0],
        mseg_base: [0, 0],
        rx_pkt_buf_base: 0,
    };
    let addr_elems = [0u32; 128];
    let rx_pool = RxBufIdPool::new(0x0021_0000, 64);
    let mut state = ErxdState::new();

    assert_eq!(
        state.poll_batch_rro_v3(&hal, &cfg, &addr_elems, &msdu_pool, &rx_pool, 1),
        1
    );
    assert_eq!(
        hal.read32(bitmap_base) & 1,
        0,
        "corrupt cur_phys with delta>>7==65536 must NOT free live page 0"
    );
}

#[test]
fn test_erfl_fence_before_kick_didx_cache_and_dual_hif1() {
    let hal = TraceHal::new();
    let hif0 = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let rx_pool = RxBufIdPool::new(0x0021_0000, 512);
    rx_pool.init(&hal, 512);
    let pg_pool = MsduPgPool::new(0x0020_0000, 0x8200_0000, 16);
    pg_pool.init(&hal);

    let hif1_rx1 = 0x280D_4520u32;
    let hif1_pg2 = 0x280D_4620u32;
    let cfg = ErflConfig {
        hif_base: hif0,
        rx_ring_reg_off: [0x000D_4500, hif1_rx1],
        rx_ring_desc_base: [0x0030_0000, 0x0031_0000],
        rx_ring_mask: [255, 255],
        rx_buf_base: 0x8700_00C0,
        pg_ring_reg_off: [0x000D_4600, u32::MAX, hif1_pg2],
        pg_ring_desc_base: [0x0032_0000, 0, 0x0033_0000],
        pg_ring_mask: [255, 511, 1023],
        rx_bufid_pool: rx_pool,
        msdu_pg_pool: pg_pool,
    };

    let mut erfl = ErflState::new();

    hal.write32(EAGLE_HIF0_LO + 0x000D_4500 + 0x0C, 200);
    hal.clear_trace();
    assert_eq!(erfl.refill_rx_ring(&hal, &cfg, 0, 64), 64);
    assert_eq!(erfl.refill_rx_ring(&hal, &cfg, 0, 64), 64);
    assert_eq!(erfl.refill_rx_ring(&hal, &cfg, 0, 64), 64);
    assert_eq!(erfl.refill_rx_ring(&hal, &cfg, 0, 64), 8);
    let ops = hal.ops();
    let didx_reads = ops
        .iter()
        .filter(|&&op| matches!(op, TraceOp::RingReadDidx(_)))
        .count();
    assert_eq!(didx_reads, 1, "cached DIDX must avoid redundant PCIe reads");

    let kick_pos = ops
        .iter()
        .position(|&op| matches!(op, TraceOp::RingWriteCidx(_, _)))
        .expect("must kick CIDX");
    let ctrl_pos = ops[..kick_pos]
        .iter()
        .rposition(|&op| matches!(op, TraceOp::Write32(_, v) if v == EAGLE_RX_DESC_CTRL))
        .expect("must write CTRL before kick");
    assert!(
        ops[ctrl_pos..kick_pos].contains(&TraceOp::FenceRw),
        "must emit fence_rw between desc+4=CTRL and PCIe CIDX kick"
    );

    hal.write32(hif1_rx1 + 0x0C, 4);
    assert_eq!(erfl.refill_rx_ring(&hal, &cfg, 1, 16), 4);
    assert_eq!(hal.read32(hif1_rx1 + 0x08), 3);

    hal.write32(hif1_pg2 + 0x0C, 32);
    hal.clear_trace();
    assert_eq!(erfl.refill_pg_ring(&hal, &cfg, 2, 32), 32);
    assert_eq!(hal.read32(hif1_pg2 + 0x08), 31);
    let pg_ops = hal.ops();
    let pg_locks = pg_ops
        .iter()
        .filter(|&&op| matches!(op, TraceOp::Lock(19)))
        .count();
    assert!(
        pg_locks <= 2,
        "PG refill must batch-allocate under HW mutex 19, got {pg_locks} locks"
    );
    let pg_kick_pos = pg_ops
        .iter()
        .position(|&op| matches!(op, TraceOp::RingWriteCidx(_, _)))
        .expect("must kick PG CIDX");
    let pg_ctrl_pos = pg_ops[..pg_kick_pos]
        .iter()
        .rposition(|&op| matches!(op, TraceOp::Write32(_, v) if v == EAGLE_PG_DESC_CTRL))
        .expect("must write PG CTRL before kick");
    assert!(
        pg_ops[pg_ctrl_pos..pg_kick_pos].contains(&TraceOp::FenceRw),
        "must emit fence_rw between PG desc+4=CTRL and PCIe CIDX kick"
    );
}

#[test]
fn test_erxd_legacy_poll_batch_tail_ack_dual_hif1_and_pg_didx_mask() {
    let hal = TraceHal::new();
    let hif0 = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let ind_ring = 0x0010_0000u32;
    let sess_tbl = 0x0011_0000u32;
    let hif1_ack_sn = 0x280D_4710u32;

    // 1 ind_cmd -> triggers tail ACK flush (pending_ack == 1 < 4) on HIF1 ack_sn_off!
    hal.write32(ind_ring, (5u32 << 16) | 7); // start_seq=5, seq_id=7
    hal.write32(ind_ring + 4, 1); // ind_count=1, gen=0
    hal.write32(ind_ring + 12, 7u32 << 29); // slot 1 sentinel gen=7 (!= expected_gen=0)

    let cfg = ErxdConfig {
        hif_base: hif0,
        ind_cmd_kick_off: 0x0508,
        ack_sn_off: hif1_ack_sn,
        ind_cmd_ring_base: ind_ring,
        session_tbl_base: sess_tbl,
        txq_base: [0, 0],
        mseg_base: [0, 0],
        rx_pkt_buf_base: 0,
    };
    let mut state = ErxdState::new();
    assert_eq!(state.poll_batch(&hal, &cfg, 4), 1);
    assert_eq!(
        hal.read32(hif1_ack_sn),
        (5u32 << 16) | 7,
        "legacy poll_batch tail ACK must write HIF1 ack_sn_off"
    );

    // PG ring DIDX: `(raw_didx & 0xFFFF) >= size` (0x0104 -> 260 >= 256) must be rejected;
    // high bits above 16-bit DIDX (0x0001_0004 -> 4 < 256) must refill 4.
    let rx_pool = RxBufIdPool::new(0x0021_0000, 64);
    rx_pool.init(&hal, 64);
    let pg_pool = MsduPgPool::new(0x0020_0000, 0x8200_0000, 8);
    pg_pool.init(&hal);
    let erfl_cfg = ErflConfig {
        hif_base: hif0,
        rx_ring_reg_off: [u32::MAX, u32::MAX],
        rx_ring_desc_base: [0, 0],
        rx_ring_mask: [0, 0],
        rx_buf_base: 0,
        pg_ring_reg_off: [0x000D_4600, u32::MAX, u32::MAX],
        pg_ring_desc_base: [0x0032_0000, 0, 0],
        pg_ring_mask: [255, 511, 1023],
        rx_bufid_pool: rx_pool,
        msdu_pg_pool: pg_pool,
    };
    let mut erfl = ErflState::new();
    hal.write32(EAGLE_HIF0_LO + 0x000D_4600 + 0x0C, 0x0104);
    assert_eq!(
        erfl.refill_pg_ring(&hal, &erfl_cfg, 0, 16),
        0,
        "PG refill must reject out-of-range (raw_didx & 0xFFFF) >= size"
    );
    hal.write32(EAGLE_HIF0_LO + 0x000D_4600 + 0x0C, 0x0001_0004);
    assert_eq!(
        erfl.refill_pg_ring(&hal, &erfl_cfg, 0, 16),
        4,
        "PG refill must accept valid 16-bit DIDX with high wrap bits above bit 15"
    );
}

#[test]
fn test_erxd_mseg_8_segment_overflow_zero_bufid_leak() {
    let hal = TraceHal::new();
    let hif0 = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let ind_ring = 0x0010_0000u32;
    let sess_tbl = 0x0011_0000u32;
    let rx_pool = RxBufIdPool::new(0x0021_0000, 64);
    rx_pool.init(&hal, 64);
    let msdu_pool = MsduPgPool::new(0x0020_0000, 0x8100_0000, 8);
    msdu_pool.init(&hal);

    // Allocate 8 BufIDs that will form an oversized 8-segment chain (> MSEG_MAX_SEGS=6).
    let mut bids = [0u16; 8];
    assert_eq!(rx_pool.alloc_batch(&hal, &mut bids), 8);
    let avail_after_alloc = rx_pool.available(&hal);

    // Two chained MSDU pages: page0 has 5 RXDs (all LS0=0 -> info bit0=1, chaining),
    // page1 has 3 RXDs (2 with LS0=0, last with LS0=1 -> info bit0=0, end of chain).
    let p0_phys = 0x8100_0000u32;
    let p1_phys = 0x8100_0080u32;
    let p0_u = 0x4100_0000u32;
    let p1_u = 0x4100_0080u32;
    // Mark pages 0 and 1 allocated in bitmap
    let mut cur = 0u32;
    assert_eq!(msdu_pool.alloc_one(&hal, &mut cur), Some(0));
    assert_eq!(msdu_pool.alloc_one(&hal, &mut cur), Some(1));

    for i in 0..5u32 {
        let rxd = p0_u + i * 24;
        hal.write32(rxd + 4, 64u32 << 16); // LS0=0 (bit 30 = 0 -> info & 1 = 1)
        hal.write32(rxd + 16, bids[i as usize] as u32);
    }
    hal.write32(p0_u + 120, p1_phys);
    hal.write32(p0_u + 124, 0);

    for i in 0..3u32 {
        let rxd = p1_u + i * 24;
        let ls0 = if i == 2 { 1u32 << 30 } else { 0 };
        hal.write32(rxd + 4, ls0 | (64u32 << 16));
        hal.write32(rxd + 16, bids[(5 + i) as usize] as u32);
    }
    hal.write32(p1_u + 124, 0);

    hal.write32(ind_ring, 1024);
    hal.write32(ind_ring + 4, 1);
    hal.write32(sess_tbl, p0_phys);
    hal.write32(sess_tbl + 4, 8 << 4); // rxd_count = 8

    let cfg = ErxdConfig {
        hif_base: hif0,
        ind_cmd_kick_off: 0x0508,
        ack_sn_off: 0x0510,
        ind_cmd_ring_base: ind_ring,
        session_tbl_base: sess_tbl,
        txq_base: [0, 0x0040_0000],
        mseg_base: [0, 0x0041_0000],
        rx_pkt_buf_base: 0x4700_0000,
    };
    let addr_elems = [0u32; 128];
    let mut state = ErxdState::new();
    assert_eq!(
        state.poll_batch_rro_v3(&hal, &cfg, &addr_elems, &msdu_pool, &rx_pool, 1),
        1
    );
    // All 8 BufIDs must be returned to rx_pool with ZERO leaks!
    assert_eq!(rx_pool.available(&hal), avail_after_alloc + 8);
}

#[test]
fn test_erfl_pg_ring_rejects_0xffffffff_ser_didx_without_draining_pool() {
    let hal = TraceHal::new();
    let hif0 = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let rx_pool = RxBufIdPool::new(0x0021_0000, 64);
    rx_pool.init(&hal, 64);
    let pg_pool = MsduPgPool::new(0x0020_0000, 0x8200_0000, 8);
    pg_pool.init(&hal);

    let erfl_cfg = ErflConfig {
        hif_base: hif0,
        rx_ring_reg_off: [0x000D_4500, u32::MAX],
        rx_ring_desc_base: [0x0030_0000, 0],
        rx_ring_mask: [255, 0],
        rx_buf_base: 0x8700_0000,
        pg_ring_reg_off: [0x000D_4600, u32::MAX, u32::MAX],
        pg_ring_desc_base: [0x0032_0000, 0, 0],
        pg_ring_mask: [255, 511, 1023],
        rx_bufid_pool: rx_pool,
        msdu_pg_pool: pg_pool,
    };
    let mut erfl = ErflState::new();
    // Simulate PCIe L1 SER bus-hang (0xFFFF_FFFF) on both RX and PG DIDX registers.
    hal.write32(EAGLE_HIF0_LO + 0x000D_4500 + 0x0C, u32::MAX);
    hal.write32(EAGLE_HIF0_LO + 0x000D_4600 + 0x0C, u32::MAX);
    hal.clear_trace();

    assert_eq!(erfl.refill_rx_ring(&hal, &erfl_cfg, 0, 16), 0);
    assert_eq!(erfl.rx_didx_cached[0], u32::MAX);
    assert_eq!(erfl.refill_pg_ring(&hal, &erfl_cfg, 0, 16), 0);
    assert_eq!(erfl.pg_didx_cached[0], u32::MAX);
    assert_eq!(erfl.stats.rx_kicks, 0);
    assert_eq!(erfl.stats.pg_kicks, 0);
    assert_eq!(
        hal.read32(0x0020_0000),
        u32::MAX,
        "PG bitmap must remain untouched on 0xFFFF_FFFF DIDX bus fault"
    );
}

#[test]
fn test_erxd_rejects_0xffffffff_ind_cmd_when_expected_gen_is_7() {
    let hal = TraceHal::new();
    let hif0 = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let ind_ring = 0x0010_0000u32;
    let sess_tbl = 0x0011_0000u32;

    hal.write32(ind_ring, u32::MAX);
    hal.write32(ind_ring + 4, u32::MAX);

    let cfg = ErxdConfig {
        hif_base: hif0,
        ind_cmd_kick_off: 0x0508,
        ack_sn_off: 0x0510,
        ind_cmd_ring_base: ind_ring,
        session_tbl_base: sess_tbl,
        txq_base: [0, 0x0040_0000],
        mseg_base: [0, 0x0041_0000],
        rx_pkt_buf_base: 0,
    };
    let addr_elems = [0u32; 128];
    let msdu_pool = MsduPgPool::new(0x0020_0000, 0x0030_0000, 4);
    let rx_pool = RxBufIdPool::new(0x0021_0000, 64);

    let mut st_v30 = ErxdState::new();
    st_v30.expected_gen = 7;
    assert_eq!(st_v30.poll_batch(&hal, &cfg, 4), 0);
    assert_eq!(st_v30.ind_idx, 0);

    let mut st_v31 = ErxdState::new();
    st_v31.expected_gen = 7;
    assert_eq!(
        st_v31.poll_batch_rro_v3(&hal, &cfg, &addr_elems, &msdu_pool, &rx_pool, 4),
        0
    );
    assert_eq!(st_v31.ind_idx, 0);
}

#[test]
fn test_erfl_4word_desc_and_single_batch_fence_before_kick() {
    let hal = TraceHal::new();
    let hif0 = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let rx_pool = RxBufIdPool::new(0x0021_0000, 64);
    rx_pool.init(&hal, 64);
    let pg_pool = MsduPgPool::new(0x0020_0000, 0x8200_0000, 8);
    pg_pool.init(&hal);

    let rx_desc_base = 0x0030_0000u32;
    let pg_desc_base = 0x0032_0000u32;
    let cfg = ErflConfig {
        hif_base: hif0,
        rx_ring_reg_off: [0x000D_4500, u32::MAX],
        rx_ring_desc_base: [rx_desc_base, 0],
        rx_ring_mask: [255, 0],
        rx_buf_base: 0x8700_0000,
        pg_ring_reg_off: [0x000D_4600, u32::MAX, u32::MAX],
        pg_ring_desc_base: [pg_desc_base, 0, 0],
        pg_ring_mask: [255, 511, 1023],
        rx_bufid_pool: rx_pool,
        msdu_pg_pool: pg_pool,
    };
    let mut erfl = ErflState::new();

    hal.write32(EAGLE_HIF0_LO + 0x000D_4500 + 0x0C, 8);
    hal.clear_trace();
    assert_eq!(erfl.refill_rx_ring(&hal, &cfg, 0, 8), 8);
    let rx_ops = hal.ops();
    let rx_desc_writes = rx_ops
        .iter()
        .filter(|&&op| matches!(op, TraceOp::Write32(a, _) if a >= rx_desc_base && a < rx_desc_base + 8 * 16))
        .count();
    let rx_fences: Vec<usize> = rx_ops
        .iter()
        .enumerate()
        .filter_map(|(idx, &op)| (op == TraceOp::FenceRw).then_some(idx))
        .collect();
    assert_eq!(
        rx_desc_writes, 40,
        "8 RX descs must write pre-clear CTRL + 3 payload words + published CTRL (40 writes)"
    );
    assert_eq!(
        rx_fences.len(),
        3,
        "8 RX descs must emit 1 pool-alloc fence + 1 batch payload->CTRL fence + 1 pre-kick fence"
    );
    let rx_last_payload = rx_ops
        .iter()
        .rposition(|&op| matches!(op, TraceOp::Write32(a, _) if a >= rx_desc_base && a < rx_desc_base + 8 * 16 && ((a - rx_desc_base) & 0xF) != 4))
        .expect("must write RX payload words");
    let rx_first_ctrl = rx_ops
        .iter()
        .position(|&op| matches!(op, TraceOp::Write32(a, v) if a >= rx_desc_base && a < rx_desc_base + 8 * 16 && ((a - rx_desc_base) & 0xF) == 4 && v == EAGLE_RX_DESC_CTRL))
        .expect("must write RX CTRL words");
    let rx_last_ctrl = rx_ops
        .iter()
        .rposition(|&op| matches!(op, TraceOp::Write32(a, v) if a >= rx_desc_base && a < rx_desc_base + 8 * 16 && ((a - rx_desc_base) & 0xF) == 4 && v == EAGLE_RX_DESC_CTRL))
        .expect("must write RX CTRL words");
    let rx_kick = rx_ops
        .iter()
        .position(|&op| matches!(op, TraceOp::RingWriteCidx(_, _)))
        .expect("must kick RX CIDX");
    assert!(
        rx_last_payload < rx_fences[1] && rx_fences[1] < rx_first_ctrl && rx_last_ctrl < rx_fences[2] && rx_fences[2] < rx_kick,
        "RX two-phase publish order violated: payload({rx_last_payload}) < fence1({}) < ctrl({rx_first_ctrl}..{rx_last_ctrl}) < fence2({}) < kick({rx_kick})",
        rx_fences[1], rx_fences[2]
    );

    hal.write32(EAGLE_HIF0_LO + 0x000D_4600 + 0x0C, 8);
    hal.clear_trace();
    assert_eq!(erfl.refill_pg_ring(&hal, &cfg, 0, 8), 8);
    let pg_ops = hal.ops();
    let pg_desc_writes = pg_ops
        .iter()
        .filter(|&&op| matches!(op, TraceOp::Write32(a, _) if a >= pg_desc_base && a < pg_desc_base + 8 * 16))
        .count();
    let pg_fences: Vec<usize> = pg_ops
        .iter()
        .enumerate()
        .filter_map(|(idx, &op)| (op == TraceOp::FenceRw).then_some(idx))
        .collect();
    assert_eq!(
        pg_desc_writes, 40,
        "8 PG descs must write pre-clear CTRL + 3 payload words + published CTRL (40 writes)"
    );
    assert_eq!(
        pg_fences.len(),
        2,
        "8 PG descs must emit 1 batch payload->CTRL fence + 1 pre-kick fence"
    );
    let pg_last_payload = pg_ops
        .iter()
        .rposition(|&op| matches!(op, TraceOp::Write32(a, _) if a >= pg_desc_base && a < pg_desc_base + 8 * 16 && ((a - pg_desc_base) & 0xF) != 4))
        .expect("must write PG payload words");
    let pg_first_ctrl = pg_ops
        .iter()
        .position(|&op| matches!(op, TraceOp::Write32(a, v) if a >= pg_desc_base && a < pg_desc_base + 8 * 16 && ((a - pg_desc_base) & 0xF) == 4 && v == EAGLE_PG_DESC_CTRL))
        .expect("must write PG CTRL words");
    let pg_last_ctrl = pg_ops
        .iter()
        .rposition(|&op| matches!(op, TraceOp::Write32(a, v) if a >= pg_desc_base && a < pg_desc_base + 8 * 16 && ((a - pg_desc_base) & 0xF) == 4 && v == EAGLE_PG_DESC_CTRL))
        .expect("must write PG CTRL words");
    let pg_kick = pg_ops
        .iter()
        .position(|&op| matches!(op, TraceOp::RingWriteCidx(_, _)))
        .expect("must kick PG CIDX");
    assert!(
        pg_last_payload < pg_fences[0] && pg_fences[0] < pg_first_ctrl && pg_last_ctrl < pg_fences[1] && pg_fences[1] < pg_kick,
        "PG two-phase publish order violated: payload({pg_last_payload}) < fence0({}) < ctrl({pg_first_ctrl}..{pg_last_ctrl}) < fence1({}) < kick({pg_kick})",
        pg_fences[0], pg_fences[1]
    );
}

#[test]
fn test_erxd_v30_skips_next_page_read_when_exhausted_and_batches_txq_locks() {
    let hal = TraceHal::new();
    let hif0 = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let ind_ring = 0x0010_0000u32;
    let sess_tbl = 0x0011_0000u32;
    let addr_elem = 0x4512_0000u32;
    let pg_base_phys = 0x8113_0000u32;
    let pg_base = 0x4113_0000u32; // uncached alias read by hardened v3.0 `process_msdu_page`
    let txq_base = 0x0040_0000u32;
    let mseg_base = 0x0041_0000u32;

    hal.write32(sess_tbl + 5 * 8, addr_elem);
    hal.write32(sess_tbl + 5 * 8 + 4, 0x1F);
    for i in 0..8u32 {
        let pg_u = pg_base + i * 256;
        let pg_p = pg_base_phys + i * 256;
        hal.write32(pg_u, 0x8450_0000 + i * 2048);
        // Alternate single-seg (LS0=1) and multi-seg (LS0=0)
        let ls0 = if (i & 1) == 0 { 1u32 << 30 } else { 0 };
        hal.write32(pg_u + 4, ls0 | ((100 + i) << 16));
        hal.write32(pg_u + 16, 10 + i);
        hal.write32(pg_u + 124, 0);

        hal.write32(addr_elem + i * 8, pg_p);
        hal.write32(addr_elem + i * 8 + 4, 1u32 << 4);

        let e = ind_ring + (i << 3);
        hal.write32(e, 5 | (i << 16));
        hal.write32(e + 4, 1);
    }
    hal.write32(ind_ring + (8 << 3) + 4, 1u32 << 29);

    let cfg = ErxdConfig {
        hif_base: hif0,
        ind_cmd_kick_off: 0x0508,
        ack_sn_off: 0x0510,
        ind_cmd_ring_base: ind_ring,
        session_tbl_base: sess_tbl,
        txq_base: [0, txq_base],
        mseg_base: [0, mseg_base],
        rx_pkt_buf_base: 0,
    };
    let mut state = ErxdState::new();
    hal.clear_trace();
    assert_eq!(state.poll_batch(&hal, &cfg, 8), 8);
    assert_eq!(state.stats.single_seg_enqueued, 4);
    assert_eq!(state.stats.multi_seg_enqueued, 4);

    let ops = hal.ops();
    let next_pg_reads = ops
        .iter()
        .filter(|&&op| matches!(op, TraceOp::Read32(a) if a >= pg_base && ((a - pg_base) & 0xFF) == 120))
        .count();
    assert_eq!(
        next_pg_reads, 0,
        "must not read MSDU_PG_NEXT_OFF when remaining_rxds == 0"
    );
    let txq_locks: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, &op)| (op == TraceOp::Lock(10)).then_some(idx))
        .collect();
    assert_eq!(
        txq_locks.len(),
        2,
        "8 ind_cmds with ERXD_ACK_SN_BATCH=4 must flush under exactly 2 HW mutex 10 acquisitions, got {}",
        txq_locks.len()
    );
    // Verify each batch flush occurs strictly before the corresponding ack_sn write.
    let ack_addr = EAGLE_HIF0_LO + 0x0510;
    let ack_writes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, &op)| matches!(op, TraceOp::Write32(a, _) if a == ack_addr).then_some(idx))
        .collect();
    assert_eq!(ack_writes.len(), 2, "8 ind_cmds must emit 2 ack_sn writes");
    assert!(
        txq_locks[0] < ack_writes[0] && ack_writes[0] < txq_locks[1] && txq_locks[1] < ack_writes[1],
        "bridge batch must flush strictly before each ack_sn write"
    );
    // Verify exact FIFO ordering in txq (even indices: 10, 12, 14, 16) and mseg (odd: 11, 13, 15, 17)
    for k in 0..4u32 {
        assert_eq!(hal.read32(txq_base + k * 12), 10 + k * 2);
        assert_eq!(hal.read32(mseg_base + k * 12), 11 + k * 2);
    }
}

#[test]
fn test_erxd_wave5_atomic_mseg_no_orphan_rro_cycle_timeout_and_bad_bufid() {
    let hal = TraceHal::new();
    let hif0 = HifMmioBase::new(0, EAGLE_HIF0_LO).unwrap();
    let ind_ring = 0x0010_0000u32;
    let sess_tbl = 0x0011_0000u32;
    let txq_base = 0x0040_0000u32;
    let mseg_base = 0x0041_0000u32;
    let rx_pool = RxBufIdPool::new(0x0021_0000, 64);
    rx_pool.init(&hal, 64);
    let msdu_pool = MsduPgPool::new(0x0020_0000, 0x8100_0000, 16);
    msdu_pool.init(&hal);

    let cfg = ErxdConfig {
        hif_base: hif0,
        ind_cmd_kick_off: 0x0508,
        ack_sn_off: 0x0510,
        ind_cmd_ring_base: ind_ring,
        session_tbl_base: sess_tbl,
        txq_base: [0, txq_base],
        mseg_base: [0, mseg_base],
        rx_pkt_buf_base: 0x4450_0000,
    };
    let addr_elems = [0u32; 128];

    // 1. Atomic `mseg[1]` pre-check: 3-seg frame when slot 2 is occupied -> 0 slots written, all 3 buf_ids freed.
    let mut bids = [0u16; 3];
    assert_eq!(rx_pool.alloc_batch(&hal, &mut bids), 3);
    let avail_after_alloc = rx_pool.available(&hal);
    let mut cur = 0u32;
    assert_eq!(msdu_pool.alloc_one(&hal, &mut cur), Some(0));
    let p0_phys = 0x8100_0000u32;
    let p0_u = 0x4100_0000u32;
    for i in 0..3u32 {
        let rxd = p0_u + i * 24;
        let ls0 = if i == 2 { 1u32 << 30 } else { 0 };
        hal.write32(rxd, 0x8450_0000 + i * 2048);
        hal.write32(rxd + 4, ls0 | (128u32 << 16));
        hal.write32(rxd + 16, bids[i as usize] as u32);
    }
    hal.write32(p0_u + 120, 0);
    hal.write32(p0_u + 124, 0); // owner = 0 (ready)
    // Occupy mseg slot 2 (w2 bit 0 = 1) so 3 consecutive slots [0, 1, 2] are NOT all free.
    hal.write32(mseg_base + 2 * 12 + 8, 1);
    hal.write32(sess_tbl, p0_phys);
    hal.write32(sess_tbl + 4, 3u32 << 4);
    hal.write32(ind_ring, 1024); // sid=1024 (particular session), start_sn=0
    hal.write32(ind_ring + 4, 1); // ind_cnt=1, gen=0
    hal.write32(ind_ring + 12, 1u32 << 29); // stop at entry 1 (gen=1 != 0)

    let mut st = ErxdState::new();
    assert_eq!(
        st.poll_batch_rro_v3(&hal, &cfg, &addr_elems, &msdu_pool, &rx_pool, 4),
        1
    );
    assert_eq!(hal.read32(mseg_base + 8), 0, "slot 0 must remain empty (no orphan segment)");
    assert_eq!(hal.read32(mseg_base + 12 + 8), 0, "slot 1 must remain empty (no orphan segment)");
    assert_eq!(rx_pool.available(&hal), avail_after_alloc + 3, "all 3 buf_ids must be returned");
    assert_eq!(st.stats.txq_full_drops, 1);

    // 2. Self-loop (`next_phys == cur_phys`) and bad DMA address rejection in `process_rro_v3_cmd`.
    let pg1 = msdu_pool.alloc_one(&hal, &mut cur).unwrap();
    let p1_phys = msdu_pool.page_addr(pg1);
    let p1_u = p1_phys - 0x4000_0000;
    for i in 0..5u32 {
        let rxd = p1_u + i * 24;
        hal.write32(rxd, 0x8450_0000);
        hal.write32(rxd + 4, (1u32 << 30) | (64u32 << 16));
        hal.write32(rxd + 16, 10u32 + i);
    }
    hal.write32(p1_u + 120, p1_phys); // self-loop!
    hal.write32(p1_u + 124, 0); // owner = 0
    // Session sn=1 -> self-loop with rxd_count=10 (requires 2 pages -> hits self-loop guard).
    hal.write32(sess_tbl + 8, p1_phys);
    hal.write32(sess_tbl + 12, 10u32 << 4);
    // Session sn=2 -> bad DMA address (MMIO 0x1F00_0000).
    hal.write32(sess_tbl + 16, 0x1F00_0000);
    hal.write32(sess_tbl + 20, 1u32 << 4);
    // Entry 1 (gen=0): start_sn=1, ind_cnt=2 (covers sn=1 and sn=2).
    hal.write32(ind_ring + 8, 1024 | (1u32 << 16));
    hal.write32(ind_ring + 12, 2);
    hal.write32(ind_ring + 20, 1u32 << 29); // stop at entry 2
    assert_eq!(
        st.poll_batch_rro_v3(&hal, &cfg, &addr_elems, &msdu_pool, &rx_pool, 4),
        1
    );
    assert_eq!(st.stats.dma_addr_rejects, 2);

    // 3. `msdu_pg_owner_wait` timeout (valid owner word, bit 31 stuck) records
    //    `pg_owner_timeouts` and must NOT free the HW-owned page back to `MsduPgPool`.
    let pg2 = msdu_pool.alloc_one(&hal, &mut cur).unwrap();
    let p2_phys = msdu_pool.page_addr(pg2);
    let p2_u = p2_phys - 0x4000_0000;
    hal.write32(p2_u + 124, 1u32 << 31); // MSDU_PG_OWNER_BIT = 1 (stuck!)
    // Read bitmap word 0 before: bit `pg2` is 0 (allocated).
    assert_eq!(hal.read32(0x0020_0000) & (1u32 << pg2), 0);
    hal.write32(sess_tbl + 24, p2_phys);
    hal.write32(sess_tbl + 28, 1u32 << 4);
    hal.write32(ind_ring + 16, 1024 | (3u32 << 16));
    hal.write32(ind_ring + 20, 1);
    hal.write32(ind_ring + 28, 1u32 << 29); // stop at entry 3
    assert_eq!(
        st.poll_batch_rro_v3(&hal, &cfg, &addr_elems, &msdu_pool, &rx_pool, 4),
        1
    );
    assert_eq!(st.stats.pg_owner_timeouts, 1);
    assert_eq!(
        hal.read32(0x0020_0000) & (1u32 << pg2),
        0,
        "timed-out HW-owned page must NOT be freed back to MsduPgPool"
    );

    // 4. `buf_id >= RX_BUFID_COUNT` mid-chain aborts chain and frees already-staged segments.
    let mut b_ok = [0u16; 1];
    assert_eq!(rx_pool.alloc_batch(&hal, &mut b_ok), 1);
    let avail_mid = rx_pool.available(&hal);
    let pg3 = msdu_pool.alloc_one(&hal, &mut cur).unwrap();
    let p3_phys = msdu_pool.page_addr(pg3);
    let p3_u = p3_phys - 0x4000_0000;
    // RXD 0: valid buf_id, LS0=0 (starts chain)
    hal.write32(p3_u, 0x8450_0000);
    hal.write32(p3_u + 4, 128u32 << 16);
    hal.write32(p3_u + 16, b_ok[0] as u32);
    // RXD 1: invalid buf_id (>= RX_BUFID_COUNT), LS0=1
    hal.write32(p3_u + 24, 0x8450_0800);
    hal.write32(p3_u + 28, (1u32 << 30) | (128u32 << 16));
    hal.write32(p3_u + 40, 0xFFFF);
    hal.write32(p3_u + 120, 0);
    hal.write32(p3_u + 124, 0);
    hal.write32(sess_tbl + 32, p3_phys);
    hal.write32(sess_tbl + 36, 2u32 << 4);
    hal.write32(ind_ring + 24, 1024 | (4u32 << 16));
    hal.write32(ind_ring + 28, 1);
    hal.write32(ind_ring + 36, 1u32 << 29);
    assert_eq!(
        st.poll_batch_rro_v3(&hal, &cfg, &addr_elems, &msdu_pool, &rx_pool, 4),
        1
    );
    assert_eq!(
        rx_pool.available(&hal),
        avail_mid + 1,
        "staged segment must be freed on mid-chain bad buf_id"
    );
    assert_eq!(st.stats.invalid_bufid_drops, 1);
}
