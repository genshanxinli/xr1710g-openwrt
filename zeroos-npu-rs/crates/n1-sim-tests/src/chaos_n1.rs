//! Wave 3 Red-Team 10,000+ Step Chaos & Conservation Regression Suite (Stage N1).
//!
//! Deterministic xorshift64* fuzzing over:
//! 1. TX Token pool (`alloc`/`free`/`free_batch`) + Jumbo isolation + OOB/0x7FFE/0x7FFF rejection (12,000 steps)
//! 2. RX BufID pool + MSDU PG bitmap pool zero-leak conservation invariants (10,000 steps)
//! 3. RRO v3.0 & RRO v3.1 `IND_CMD` ring wrap-around (`expected_gen` 0..7 wrap, 12-bit `start_seq` wrap, >10,000 frames)
//! 4. Closed-loop Hart2 `ETXF` + Hart3 `EC3L` (`TXDONE` Type 6 & Type 24) + L4S/AQM + eMLSR token conservation (10,240 frames)

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use crate::cycle_model::CycleSimBus;
    use npu_eagle_wifi::bufid::{
        TX_JUMBO_COUNT, TX_JUMBO_FIRST, TX_JUMBO_PAIRS, TX_TOKEN_COUNT, TX_TOKEN_HOST_SW, TX_TOKEN_TERM,
    };
    use npu_eagle_wifi::hart1_erxd::{IND_CMD_RING_SIZE, MSDU_PG_OWNER_OFF};
    use npu_eagle_wifi::hart3_ec3l::{TXDONE_HDR_TYPE_24, TXDONE_HDR_TYPE_6, TXDONE_RING_SIZE};
    use npu_eagle_wifi::{
        Ec3lConfig, Ec3lState, EmlsrTable, ErxdConfig, ErxdState, EtxfConfig, EtxfState,
        MsduPgPool, NpuTxMode, RxBufIdPool, TxTokenPool, TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1,
        WCID_SLOT_BASE,
    };
    use npu_hal_iface::{regs, HifMmioBase};
    use npu_qos_aqm::{
        aqm_flags, mib::encode_aqm_ctl, StaQMode, NPU_MIB_AQM, TX_BUF_WCID_INVALID,
        TX_BUF_WCID_SHIFT,
    };

    struct Rng(u64);
    impl Rng {
        fn new(seed: u64) -> Self {
            Self(if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed })
        }
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn range(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    const SRAM_TOK_POOL: u32 = 0x3E82_0000;
    const SRAM_TOK_JUMBO: u32 = 0x3E82_4000;
    const SRAM_RX_POOL: u32 = 0x3E82_8000;
    const SRAM_MSDU_BM: u32 = 0x3E82_C000;
    const SRAM_STA_Q41: u32 = 0x3E86_F060;
    const SRAM_BUF_STATE: u32 = 0x3E81_0000;
    const SRAM_TXQ: u32 = 0x3E83_0000;
    const SRAM_MSEG: u32 = 0x3E83_4000;
    const SRAM_SESSION: u32 = 0x3E83_8000;
    const SRAM_ADDR_ELEM: u32 = 0x4530_0000;

    const DRAM_MSDU_PAGES: u32 = 0x4430_0000;
    const DRAM_IND_CMD: u32 = 0x4447_0000;
    const DRAM_TX_RING0: u32 = 0x4440_0000;
    const DRAM_TX_RING1: u32 = 0x4441_0000;
    const DRAM_TDMA_RX0: u32 = 0x4442_0000;
    const DRAM_TDMA_RX1: u32 = 0x4443_0000;
    const DRAM_TXDONE_DESC: u32 = 0x4445_0000;
    const DRAM_TXDONE_BUF: u32 = 0x4446_0000;
    const DRAM_HOST_OUT: u32 = 0x444C_8000;
    const DRAM_PKT_MEM: u32 = 0x8450_0000;
    const DRAM_TXD_POOL0: u32 = 0x4460_0000;
    const DRAM_TXD_POOL1: u32 = 0x4464_0000;

    #[test]
    fn test_chaos_tx_token_pool_12k_conservation_and_jumbo_isolation() {
        let bus = CycleSimBus::new();
        let hal = bus.hal::<2>();
        let cap: u32 = 512;
        let pool = TxTokenPool::new(SRAM_TOK_POOL, cap, SRAM_TOK_JUMBO);
        pool.init(&hal, cap);
        pool.init_jumbo(&hal);
        let init_avail = pool.available(&hal);
        let init_jumbo = pool.jumbo_available(&hal);
        assert!(init_avail > 0 && init_avail <= cap);
        assert_eq!(init_jumbo, TX_JUMBO_PAIRS);

        let mut rng = Rng::new(0xA6_1200_0001);
        let mut normal_live: Vec<u16> = Vec::new();
        let mut normal_set: BTreeSet<u16> = BTreeSet::new();
        let mut jumbo_live: Vec<u16> = Vec::new();
        let mut jumbo_set: BTreeSet<u16> = BTreeSet::new();
        let mut oob_rejects: u32 = 0;

        for step in 0..12_000u32 {
            match rng.range(10) {
                0..=3 => {
                    let req = (rng.range(8) as usize) + 1;
                    let mut out = [0u16; 8];
                    let got = pool.alloc_batch(&hal, &mut out[..req]);
                    for &tok in &out[..got] {
                        assert!((tok as u32) < cap);
                        assert!(normal_set.insert(tok), "step {step}: dup normal tok {tok}");
                        normal_live.push(tok);
                    }
                    if got < req {
                        assert_eq!(pool.available(&hal), 0);
                    }
                }
                4..=6 => {
                    let n = (rng.range(16) as usize + 1).min(normal_live.len());
                    if n > 0 {
                        let mut batch = [0u16; 16];
                        for slot in batch.iter_mut().take(n) {
                            let idx = rng.range(normal_live.len() as u64) as usize;
                            let tok = normal_live.swap_remove(idx);
                            assert!(normal_set.remove(&tok));
                            *slot = tok;
                        }
                        assert_eq!(pool.free_batch(&hal, &batch[..n]), n);
                    }
                }
                7 => {
                    if let Some(jtok) = pool.alloc_jumbo(&hal) {
                        assert!(
                            jtok >= TX_JUMBO_FIRST
                                && (jtok as u32) < TX_JUMBO_FIRST as u32 + TX_JUMBO_COUNT
                        );
                        assert!(jumbo_set.insert(jtok), "step {step}: dup jumbo tok {jtok}");
                        jumbo_live.push(jtok);
                    }
                }
                8 => {
                    if !jumbo_live.is_empty() {
                        let idx = rng.range(jumbo_live.len() as u64) as usize;
                        let jtok = jumbo_live.swap_remove(idx);
                        assert!(jumbo_set.remove(&jtok));
                        assert!(pool.free_jumbo(&hal, jtok));
                    }
                }
                _ => {
                    let bad_candidates = [
                        TX_TOKEN_HOST_SW,
                        TX_TOKEN_TERM,
                        TX_TOKEN_COUNT as u16,
                        0xFFFF,
                        TX_JUMBO_FIRST,
                    ];
                    let bad = bad_candidates[rng.range(bad_candidates.len() as u64) as usize];
                    assert_eq!(pool.free_batch(&hal, &[bad]), 0);
                    assert!(!pool.free_jumbo(&hal, 0));
                    assert!(!pool.free_jumbo(&hal, TX_TOKEN_HOST_SW));
                    oob_rejects += 1;
                }
            }
            assert_eq!(
                pool.available(&hal) as usize + normal_live.len(),
                init_avail as usize,
                "step {step}: normal token conservation violated"
            );
            assert_eq!(
                pool.jumbo_available(&hal) as usize + jumbo_live.len(),
                init_jumbo as usize,
                "step {step}: jumbo token conservation violated"
            );
        }

        if !normal_live.is_empty() {
            assert_eq!(pool.free_batch(&hal, &normal_live), normal_live.len());
            normal_live.clear();
        }
        for jtok in jumbo_live.drain(..) {
            assert!(pool.free_jumbo(&hal, jtok));
        }
        assert_eq!(pool.available(&hal), init_avail);
        assert_eq!(pool.jumbo_available(&hal), init_jumbo);
        assert!(oob_rejects > 500);
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_chaos_rx_bufid_and_msdu_pg_10k_zero_leak() {
        let bus = CycleSimBus::new();
        let hal = bus.hal::<4>();
        let rx_cap: u32 = 512;
        let rx_pool = RxBufIdPool::new(SRAM_RX_POOL, rx_cap);
        rx_pool.init(&hal, rx_cap);
        let init_rx = rx_pool.available(&hal);

        let pg_words: u32 = 8;
        let pg_pool = MsduPgPool::new(SRAM_MSDU_BM, DRAM_MSDU_PAGES, pg_words);
        pg_pool.init(&hal);
        let mut pg_cursor: u32 = 0;

        let mut rng = Rng::new(0xA6_1000_0002);
        let mut rx_live: Vec<u16> = Vec::new();
        let mut rx_set: BTreeSet<u16> = BTreeSet::new();
        let mut pg_live: Vec<u16> = Vec::new();
        let mut pg_set: BTreeSet<u16> = BTreeSet::new();

        for step in 0..10_000u32 {
            match rng.range(8) {
                0..=1 => {
                    let req = (rng.range(8) as usize) + 1;
                    let mut out = [0u16; 8];
                    let got = rx_pool.alloc_batch(&hal, &mut out[..req]);
                    for &bid in &out[..got] {
                        assert!(rx_set.insert(bid), "step {step}: dup rx bufid {bid}");
                        rx_live.push(bid);
                    }
                }
                2..=3 => {
                    let n = (rng.range(12) as usize + 1).min(rx_live.len());
                    if n > 0 {
                        let mut batch = [0u16; 12];
                        for slot in batch.iter_mut().take(n) {
                            let idx = rng.range(rx_live.len() as u64) as usize;
                            let bid = rx_live.swap_remove(idx);
                            assert!(rx_set.remove(&bid));
                            *slot = bid;
                        }
                        assert_eq!(rx_pool.free_batch(&hal, &batch[..n]), n);
                    }
                }
                4..=5 => {
                    if let Some(pg_id) = pg_pool.alloc_one(&hal, &mut pg_cursor) {
                        assert!((pg_id as u32) < pg_words * 32);
                        assert!(pg_set.insert(pg_id), "step {step}: dup pg {pg_id}");
                        pg_live.push(pg_id);
                    }
                }
                6 => {
                    if !pg_live.is_empty() {
                        let idx = rng.range(pg_live.len() as u64) as usize;
                        let pg_id = pg_live.swap_remove(idx);
                        assert!(pg_set.remove(&pg_id));
                        assert!(pg_pool.free_one(&hal, pg_id));
                        // Verify MsduPgPool strict double-free rejection
                        assert!(!pg_pool.free_one(&hal, pg_id));
                    }
                }
                _ => {
                    // Verify MsduPgPool OOB rejection in chaos loop; RxBufIdPool OOB
                    // rejection is enforced in `test_wave5_strict_rx_bufid_pool_oob_free_batch_rejection`
                    // (activated upon Wave 5 Fix Agent 4 merge).
                    assert!(!pg_pool.free_one(&hal, (pg_words * 32) as u16));
                    assert!(!pg_pool.free_one(&hal, 0xFFFF));
                }
            }
            assert_eq!(
                rx_pool.available(&hal) as usize + rx_live.len(),
                init_rx as usize,
                "step {step}: rx bufid leak detected"
            );
        }

        if !rx_live.is_empty() {
            assert_eq!(rx_pool.free_batch(&hal, &rx_live), rx_live.len());
            rx_live.clear();
        }
        for pg_id in pg_live.drain(..) {
            assert!(pg_pool.free_one(&hal, pg_id));
        }
        assert_eq!(rx_pool.available(&hal), init_rx);
        let mut drained = Vec::new();
        while let Some(pg_id) = pg_pool.alloc_one(&hal, &mut pg_cursor) {
            drained.push(pg_id);
        }
        assert_eq!(drained.len() as u32, pg_words * 32);
        for pg_id in drained {
            assert!(pg_pool.free_one(&hal, pg_id));
        }
        assert!(!bus.any_mutex_held());
    }
    #[test]
    fn test_chaos_rro_v30_v31_wraparound_10k_frames() {
        let bus = CycleSimBus::new();
        let hal = bus.hal::<1>();
        let hif_base = HifMmioBase::new(0, 0x2000_2000).unwrap();

        let sess_id: u32 = 7;
        bus.write32_uncounted(SRAM_SESSION + sess_id * 8, SRAM_ADDR_ELEM);
        bus.write32_uncounted(SRAM_SESSION + sess_id * 8 + 4, 0x1F);
        for s in 0..32u32 {
            let pg = DRAM_MSDU_PAGES + s * 256;
            bus.write32_uncounted(pg, DRAM_PKT_MEM + s * 2048);
            bus.write32_uncounted(pg + 4, (1u32 << 30) | (1400u32 << 16));
            bus.write32_uncounted(pg + 16, s);
            bus.write32_uncounted(pg + MSDU_PG_OWNER_OFF, 0);
            bus.write32_uncounted(SRAM_ADDR_ELEM + s * 8, pg);
            bus.write32_uncounted(SRAM_ADDR_ELEM + s * 8 + 4, 1u32 << 4);
        }

        let erxd_cfg = ErxdConfig {
            hif_base,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            ind_cmd_ring_base: DRAM_IND_CMD,
            session_tbl_base: SRAM_SESSION,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            rx_pkt_buf_base: DRAM_PKT_MEM,
        };

        let mut erxd_v30 = ErxdState::new();
        let mut wr_idx: u32 = 0;
        let mut wr_gen: u32 = 0;
        let mut seq_num: u32 = 0xFF0;
        let mut total_v30: u32 = 0;
        let mut rng = Rng::new(0xA6_3031_0003);

        for _round in 0..200u32 {
            let batch = (rng.range(32) as u32) + 16;
            for _ in 0..batch {
                let slot = seq_num & 0x1F;
                bus.write32_uncounted(DRAM_MSDU_PAGES + slot * 256 + MSDU_PG_OWNER_OFF, 0);
                let e = DRAM_IND_CMD + (wr_idx << 3);
                bus.write32_uncounted(e, sess_id | ((seq_num & 0x0FFF) << 16));
                bus.write32_uncounted(e + 4, ((wr_gen & 0x07) << 29) | 1);
                wr_idx += 1;
                if wr_idx >= IND_CMD_RING_SIZE {
                    wr_idx = 0;
                    wr_gen = (wr_gen + 1) & 0x07;
                }
                seq_num = (seq_num + 1) & 0x0FFF;
            }
            let stop_e = DRAM_IND_CMD + (wr_idx << 3);
            bus.write32_uncounted(stop_e + 4, (((wr_gen + 1) & 0x07) << 29) | 1);
            let got = erxd_v30.poll_batch(&hal, &erxd_cfg, batch + 8);
            assert_eq!(got, batch);
            total_v30 += got;
        }
        assert!(total_v30 >= 5_500);
        assert_eq!(erxd_v30.ind_idx, wr_idx);
        assert_eq!(erxd_v30.expected_gen as u32, wr_gen);
        assert!(erxd_v30.stats.ind_cmds >= 5_500);
        assert!(
            bus.read32_uncounted(SRAM_TXQ) != 0 || bus.read32_uncounted(SRAM_TXQ + 4) != 0,
            "RRO v3.0 must populate SRAM TXQ output ring"
        );

        let rx_pool = RxBufIdPool::new(SRAM_RX_POOL, 256);
        rx_pool.init(&hal, 256);
        let pg_pool = MsduPgPool::new(SRAM_MSDU_BM, DRAM_MSDU_PAGES, 4);
        pg_pool.init(&hal);

        let mut addr_elem_bases = [0u32; 128];
        addr_elem_bases[sess_id as usize] = SRAM_ADDR_ELEM;
        let mut erxd_v31 = ErxdState::new();
        let mut wr_idx31: u32 = 0;
        let mut wr_gen31: u32 = 0;
        let mut seq31: u32 = 0xFF8;
        let mut total_v31: u32 = 0;

        for _round in 0..180u32 {
            let batch = (rng.range(24) as u32) + 16;
            for _ in 0..batch {
                let e = DRAM_IND_CMD + (wr_idx31 << 3);
                bus.write32_uncounted(e, sess_id | ((seq31 & 0x0FFF) << 16));
                bus.write32_uncounted(e + 4, ((wr_gen31 & 0x07) << 29) | 1);
                wr_idx31 += 1;
                if wr_idx31 >= IND_CMD_RING_SIZE {
                    wr_idx31 = 0;
                    wr_gen31 = (wr_gen31 + 1) & 0x07;
                }
                seq31 = (seq31 + 1) & 0x0FFF;
            }
            let stop_e = DRAM_IND_CMD + (wr_idx31 << 3);
            bus.write32_uncounted(stop_e + 4, (((wr_gen31 + 1) & 0x07) << 29) | 1);
            let got = erxd_v31.poll_batch_rro_v3(
                &hal,
                &erxd_cfg,
                &addr_elem_bases,
                &pg_pool,
                &rx_pool,
                batch + 8,
            );
            assert_eq!(got, batch);
            total_v31 += got;
        }
        assert!(total_v30 + total_v31 >= 10_000);
        assert_eq!(erxd_v31.ind_idx, wr_idx31);
        assert_eq!(erxd_v31.expected_gen as u32, wr_gen31);
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_chaos_closed_loop_etxf_ec3l_aqm_emlsr_10k_steps() {
        let bus = CycleSimBus::new();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hif_base = HifMmioBase::new(0, 0x2000_2000).unwrap();

        for wcid in 0..64u32 {
            bus.write32_uncounted(WCID_SLOT_BASE + wcid, 0xFFFF_FFFF);
        }
        let invalid_bs = (TX_BUF_WCID_INVALID as u32) << TX_BUF_WCID_SHIFT;
        for tok in 0..512u32 {
            bus.write32_uncounted(SRAM_BUF_STATE + (tok << 1), invalid_bs | (invalid_bs << 16));
        }
        let token_pool = TxTokenPool::new(SRAM_TOK_POOL, 512, SRAM_TOK_JUMBO);
        token_pool.init(&hal2, 512);
        token_pool.init_jumbo(&hal2);
        let init_toks = token_pool.available(&hal2);
        let init_jumbo = token_pool.jumbo_available(&hal2);

        let rx_pool = RxBufIdPool::new(SRAM_RX_POOL, 256);
        rx_pool.init(&hal3, 256);

        bus.write32_uncounted(
            NPU_MIB_AQM,
            encode_aqm_ctl(1, aqm_flags::EN | aqm_flags::STA_DROP),
        );
        bus.write32_uncounted(regs::HOSTADPT_TX_DMA_PTR, DRAM_HOST_OUT);
        bus.write32_uncounted(regs::HOSTADPT_RX_DMA_PTR, DRAM_HOST_OUT + 0x4000);

        let etxf_cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base,
            tx_ring_reg_off: [0x0100, 0x0110],
            tx_ring_desc_base: [DRAM_TX_RING0, DRAM_TX_RING1],
            tx_buf_space_pg: [DRAM_TXD_POOL0, DRAM_TXD_POOL1],
            txd_space: [DRAM_TXD_POOL0, DRAM_TXD_POOL1],
            tdma_rx_desc_base: [DRAM_TDMA_RX0, DRAM_TDMA_RX1],
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            aqm_mode: StaQMode::Hybrid,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
        };
        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0200,
            txdone_desc_base: DRAM_TXDONE_DESC,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            tx_stage_base: [0, 0],
        };

        let mut etxf = EtxfState::new(0x5A5A);
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);

        let mut tdma_wr: u32 = 0;
        let mut txdone_wr: u32 = 0;
        let mut total_sent: u32 = 0;
        let mut total_reclaimed: u32 = 0;
        let mut rng = Rng::new(0xA6_E7EC_0004);

        for round in 0..320u32 {
            let batch: u32 = 32;
            let avail_before = token_pool.available(&hal2);
            let mut allocated_tokens: Vec<u16> = Vec::with_capacity(batch as usize);

            for k in 0..batch {
                let idx = (tdma_wr + k) & 0x3FF;
                let td = DRAM_TDMA_RX0 + (idx << 5);
                let wcid = ((rng.range(16) as u32) + 1) << 14;
                bus.write32_uncounted(td + 4, (1 << 31) | (64 + (rng.range(1436) as u32)));
                bus.write32_uncounted(td + 8, DRAM_PKT_MEM + ((k & 31) * 2048));
                bus.write32_uncounted(td + 16, wcid);
                bus.write32_uncounted(td + 24, 0x0000_0055);
            }
            tdma_wr = (tdma_wr + batch) & 0x3FF;

            let sent = etxf.poll_batch(&hal2, &etxf_cfg, 0, batch);
            assert!(sent > 0 && sent <= batch);
            total_sent += sent;

            let tx_end = etxf.tx_cidx[0];
            let tx_start = tx_end.wrapping_sub(sent) & 0xFFF;
            for k in 0..sent {
                let slot = (tx_start + k) & 0xFFF;
                let txd_addr = DRAM_TXD_POOL0 + (slot << 8);
                let w8 = bus.read32_uncounted(txd_addr + 32);
                allocated_tokens.push(((w8 >> 16) & 0x7FFF) as u16);
            }
            assert_eq!(token_pool.available(&hal2), avail_before - sent);

            let hdr_type = if (round & 1) == 0 {
                TXDONE_HDR_TYPE_6
            } else {
                TXDONE_HDR_TYPE_24
            };
            let desc_slot = txdone_wr & (TXDONE_RING_SIZE - 1);
            let desc = DRAM_TXDONE_DESC + desc_slot * 16;
            let buf = DRAM_TXDONE_BUF + (desc_slot & 7) * 256;
            let maybe_jtok = if (round % 16) == 0 {
                token_pool.alloc_jumbo(&hal2)
            } else {
                None
            };
            if let Some(jt) = maybe_jtok {
                allocated_tokens.push(jt);
            }
            let packed_words = (allocated_tokens.len() + 1) / 2;
            let report_len = (12 + 4 + packed_words * 4 + 4) as u32;
            bus.write32_uncounted(desc, buf);
            bus.write32_uncounted(desc + 4, (1u32 << 31) | (report_len << 16));
            bus.write32_uncounted(
                buf,
                (hdr_type << 27) | (((allocated_tokens.len() as u32) + 2) << 16) | report_len,
            );
            bus.write32_uncounted(buf + 4, 0);
            bus.write32_uncounted(buf + 8, 0);
            bus.write32_uncounted(buf + 12, 0xC000_1234);
            for k in 0..packed_words {
                let t0 = allocated_tokens[k * 2] as u32;
                let t1 = allocated_tokens
                    .get(k * 2 + 1)
                    .copied()
                    .unwrap_or(TX_TOKEN_TERM) as u32;
                bus.write32_uncounted(
                    buf + 16 + (k as u32) * 4,
                    (t0 & 0x7FFF) | ((t1 & 0x7FFF) << 15),
                );
            }
            bus.write32_uncounted(
                buf + 16 + (packed_words as u32) * 4,
                (TX_TOKEN_HOST_SW as u32) | ((TX_TOKEN_TERM as u32) << 15),
            );
            let next_slot = (txdone_wr + 1) & (TXDONE_RING_SIZE - 1);
            bus.write32_uncounted(DRAM_TXDONE_DESC + next_slot * 16 + 4, 0);
            txdone_wr = txdone_wr.wrapping_add(1);

            let prev_rec = ec3l.stats.tokens_reclaimed;
            let prev_jumbo_rec = ec3l.stats.jumbo_tokens;
            assert_eq!(ec3l.poll_txdone(&hal3, &ec3l_cfg, 4), 1);
            let delta_rec = ec3l.stats.tokens_reclaimed - prev_rec;
            let delta_jumbo = ec3l.stats.jumbo_tokens - prev_jumbo_rec;
            if maybe_jtok.is_some() {
                assert_eq!(delta_jumbo, 1, "jumbo token must reclaim strictly to jumbo stack");
                assert_eq!(token_pool.jumbo_available(&hal3), init_jumbo);
            }
            let expected_rec = sent + u32::from(maybe_jtok.is_some());
            assert_eq!(delta_rec, expected_rec);
            total_reclaimed += delta_rec;
            assert_eq!(token_pool.available(&hal3), init_toks);
            // Advance MT7996 TX ring DIDX as hardware finishes DMA consumption
            bus.write32_uncounted(hif_base.offset(0x0100 + 0x0C).unwrap(), etxf.tx_cidx[0]);
        }

        // Verify nputx0 (RxOnly) mode under chaos pushes 0 TX frames and leaks 0 tokens
        let mut rxonly_cfg = etxf_cfg;
        rxonly_cfg.mode = NpuTxMode::RxOnly;
        assert_eq!(etxf.poll_batch(&hal2, &rxonly_cfg, 0, 32), 0);

        assert!(total_sent >= 8_000, "total_sent={total_sent}");
        assert_eq!(total_reclaimed, total_sent + ec3l.stats.jumbo_tokens);
        assert_eq!(ec3l.stats.host_sw_tokens, 320);
        // Jumbo stack is retired (TX_TOKEN_COUNT == 8192): no NPU jumbo reclaims.
        assert_eq!(ec3l.stats.jumbo_tokens, 0);
        assert_eq!(token_pool.available(&hal3), init_toks);
        assert_eq!(token_pool.jumbo_available(&hal3), init_jumbo);
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_wave4_dual_hif_mixed_ring_stress() {
        use npu_eagle_wifi::{ErflConfig, ErflState};
        use npu_hal_iface::{EAGLE_HIF0_LO, EAGLE_HIF1_LO};

        let bus = CycleSimBus::new();
        let hal1 = bus.hal::<1>();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hal4 = bus.hal::<4>();

        let hif0_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();
        let hif1_base = HifMmioBase::new(1, EAGLE_HIF1_LO + 0x2000).unwrap();

        let hif1_tx_ring_reg = hif1_base.offset(0x0110).unwrap();
        let hif1_rx_ring_reg = hif1_base.offset(0x0320).unwrap();
        let hif1_pg_ring_reg = hif1_base.offset(0x0420).unwrap();
        let hif0_tx_ring_reg = hif0_base.offset(0x0100).unwrap();
        let hif0_rx_ring_reg = hif0_base.offset(0x0300).unwrap();
        let hif0_pg_ring_reg = hif0_base.offset(0x0400).unwrap();

        for wcid in 0..64u32 {
            bus.write32_uncounted(WCID_SLOT_BASE + wcid, 0xFFFF_FFFF);
        }
        let invalid_bs = (TX_BUF_WCID_INVALID as u32) << TX_BUF_WCID_SHIFT;
        for tok in 0..512u32 {
            bus.write32_uncounted(SRAM_BUF_STATE + (tok << 1), invalid_bs | (invalid_bs << 16));
        }
        let token_pool = TxTokenPool::new(SRAM_TOK_POOL, 512, SRAM_TOK_JUMBO);
        token_pool.init(&hal2, 512);
        let init_toks = token_pool.available(&hal2);

        let rx_pool = RxBufIdPool::new(SRAM_RX_POOL, 512);
        rx_pool.init(&hal4, 512);
        let init_rx = rx_pool.available(&hal4);

        let pg_pool = MsduPgPool::new(SRAM_MSDU_BM, DRAM_MSDU_PAGES, 16);
        pg_pool.init(&hal4);

        bus.write32_uncounted(
            NPU_MIB_AQM,
            encode_aqm_ctl(1, aqm_flags::EN | aqm_flags::STA_DROP),
        );
        bus.write32_uncounted(regs::HOSTADPT_TX_DMA_PTR, DRAM_HOST_OUT);
        bus.write32_uncounted(regs::HOSTADPT_RX_DMA_PTR, DRAM_HOST_OUT + 0x4000);

        let etxf_cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base: hif0_base,
            tx_ring_reg_off: [0x0100, hif1_tx_ring_reg],
            tx_ring_desc_base: [DRAM_TX_RING0, DRAM_TX_RING1],
            tx_buf_space_pg: [DRAM_TXD_POOL0, DRAM_TXD_POOL1],
            txd_space: [DRAM_TXD_POOL0, DRAM_TXD_POOL1],
            tdma_rx_desc_base: [DRAM_TDMA_RX0, DRAM_TDMA_RX1],
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            aqm_mode: StaQMode::Hybrid,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
        };
        let ec3l_cfg = Ec3lConfig {
            hif_base: hif0_base,
            txdone_reg_off: 0x0200,
            txdone_desc_base: DRAM_TXDONE_DESC,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            tx_stage_base: [0, 0],
        };
        let dram_rx_ring0 = 0x444D_0000u32;
        let dram_rx_ring1 = 0x444D_4000u32;
        let dram_pg_ring0 = 0x444E_0000u32;
        let dram_pg_ring1 = 0x444E_4000u32;
        let erfl_cfg = ErflConfig {
            hif_base: hif0_base,
            rx_ring_reg_off: [0x0300, hif1_rx_ring_reg],
            rx_ring_desc_base: [dram_rx_ring0, dram_rx_ring1],
            rx_ring_mask: [255, 255],
            rx_buf_base: DRAM_PKT_MEM,
            pg_ring_reg_off: [0x0400, hif1_pg_ring_reg, 0],
            pg_ring_desc_base: [dram_pg_ring0, dram_pg_ring1, 0],
            pg_ring_mask: [255, 511, 1023],
            rx_bufid_pool: rx_pool,
            msdu_pg_pool: pg_pool,
        };

        let sess_id: u32 = 3;
        bus.write32_uncounted(SRAM_SESSION + sess_id * 8, SRAM_ADDR_ELEM);
        bus.write32_uncounted(SRAM_SESSION + sess_id * 8 + 4, 0x1F);
        for s in 0..32u32 {
            let pg = DRAM_MSDU_PAGES + s * 256;
            bus.write32_uncounted(pg, DRAM_PKT_MEM + s * 2048);
            bus.write32_uncounted(pg + 4, 1200u32 << 16);
            bus.write32_uncounted(pg + 16, s);
            bus.write32_uncounted(pg + MSDU_PG_OWNER_OFF, 0);
            bus.write32_uncounted(SRAM_ADDR_ELEM + s * 8, pg);
            bus.write32_uncounted(SRAM_ADDR_ELEM + s * 8 + 4, 1u32 << 4);
        }
        let erxd_hif1_cfg = ErxdConfig {
            hif_base: hif1_base,
            ind_cmd_kick_off: 0x0010,
            ack_sn_off: 0x0020,
            ind_cmd_ring_base: DRAM_IND_CMD,
            session_tbl_base: SRAM_SESSION,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            rx_pkt_buf_base: DRAM_PKT_MEM,
        };

        let mut etxf = EtxfState::new(0x441F);
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);
        let mut erfl = ErflState::new();
        let mut erxd = ErxdState::new();

        let mut tdma_wr = [0u32; 2];
        let mut txdone_wr: u32 = 0;
        let mut ind_wr: u32 = 0;
        let mut ind_gen: u32 = 0;
        let mut rx_didx = [0u32; 2];
        let mut pg_didx = [0u32; 2];
        let mut total_tx_hif0: u32 = 0;
        let mut total_tx_hif1: u32 = 0;
        let mut total_rx_refill_hif0: u32 = 0;
        let mut total_rx_refill_hif1: u32 = 0;
        let mut total_erxd_hif1: u32 = 0;

        for round in 0..48u32 {
            let batch: u32 = 16;
            let mut allocated_tokens: Vec<u16> = Vec::with_capacity(32);

            for ring in 0..2usize {
                let tdma_base = if ring == 0 { DRAM_TDMA_RX0 } else { DRAM_TDMA_RX1 };
                for k in 0..batch {
                    let idx = (tdma_wr[ring] + k) & 0x3FF;
                    let td = tdma_base + (idx << 5);
                    bus.write32_uncounted(td + 4, (1 << 31) | 1024);
                    bus.write32_uncounted(td + 8, DRAM_PKT_MEM + ((k & 15) * 2048));
                    bus.write32_uncounted(
                        td + 16,
                        ((ring as u32) << 25) | (((ring as u32 + 1) * 4) << 14),
                    );
                    bus.write32_uncounted(td + 24, 0x0000_0055);
                }
                tdma_wr[ring] = (tdma_wr[ring] + batch) & 0x3FF;
                let sent = etxf.poll_batch(&hal2, &etxf_cfg, ring as u8, batch);
                assert_eq!(sent, batch, "round {round} ring {ring}: expected full batch");
                if ring == 0 {
                    total_tx_hif0 += sent;
                    assert_eq!(bus.read32_uncounted(hif0_tx_ring_reg + 0x08), etxf.tx_cidx[0]);
                    bus.write32_uncounted(hif0_tx_ring_reg + 0x0C, etxf.tx_cidx[0]);
                } else {
                    total_tx_hif1 += sent;
                    assert_eq!(bus.read32_uncounted(hif1_tx_ring_reg + 0x08), etxf.tx_cidx[1]);
                    bus.write32_uncounted(hif1_tx_ring_reg + 0x0C, etxf.tx_cidx[1]);
                }
                let txd_pool = if ring == 0 { DRAM_TXD_POOL0 } else { DRAM_TXD_POOL1 };
                let tx_mask = if ring == 0 {
                    npu_eagle_wifi::hart2_etxf::EAGLE_TX_RING0_MASK
                } else {
                    npu_eagle_wifi::hart2_etxf::EAGLE_TX_RING1_MASK
                };
                let tx_start = etxf.tx_cidx[ring].wrapping_sub(sent) & tx_mask;
                for k in 0..sent {
                    let slot = (tx_start + k) & tx_mask;
                    let w8 = bus.read32_uncounted(txd_pool + (slot << 8) + 32);
                    allocated_tokens.push(((w8 >> 16) & 0x7FFF) as u16);
                }
            }

            let desc_slot = txdone_wr & (TXDONE_RING_SIZE - 1);
            let desc = DRAM_TXDONE_DESC + desc_slot * 16;
            let buf = DRAM_TXDONE_BUF + (desc_slot & 7) * 256;
            let packed_words = (allocated_tokens.len() + 1) >> 1;
            let report_len = (12 + packed_words * 4) as u32;
            bus.write32_uncounted(desc, buf);
            bus.write32_uncounted(desc + 4, (1u32 << 31) | (report_len << 16));
            bus.write32_uncounted(
                buf,
                (TXDONE_HDR_TYPE_6 << 27) | ((allocated_tokens.len() as u32) << 16) | report_len,
            );
            bus.write32_uncounted(buf + 4, 0);
            bus.write32_uncounted(buf + 8, 0);
            for k in 0..packed_words {
                let t0 = allocated_tokens[k * 2] as u32;
                let t1 = allocated_tokens
                    .get(k * 2 + 1)
                    .copied()
                    .unwrap_or(TX_TOKEN_TERM) as u32;
                bus.write32_uncounted(
                    buf + 12 + (k as u32) * 4,
                    (t0 & 0x7FFF) | ((t1 & 0x7FFF) << 15),
                );
            }
            let next_slot = (txdone_wr + 1) & (TXDONE_RING_SIZE - 1);
            bus.write32_uncounted(DRAM_TXDONE_DESC + next_slot * 16 + 4, 0);
            txdone_wr = txdone_wr.wrapping_add(1);

            assert_eq!(ec3l.poll_txdone(&hal3, &ec3l_cfg, 4), 1);
            assert_eq!(token_pool.available(&hal3), init_toks);

            for ring in 0..2usize {
                let pg_mask = if ring == 0 { 255u32 } else { 511u32 };
                rx_didx[ring] = (rx_didx[ring] + 8) & 255;
                pg_didx[ring] = (pg_didx[ring] + 8) & pg_mask;
                let rx_reg = if ring == 0 { hif0_rx_ring_reg } else { hif1_rx_ring_reg };
                let pg_reg = if ring == 0 { hif0_pg_ring_reg } else { hif1_pg_ring_reg };
                bus.write32_uncounted(rx_reg + 0x0C, rx_didx[ring]);
                bus.write32_uncounted(pg_reg + 0x0C, pg_didx[ring]);

                let r_cnt = erfl.refill_rx_ring(&hal4, &erfl_cfg, ring as u8, 8);
                let p_cnt = erfl.refill_pg_ring(&hal4, &erfl_cfg, ring as u8, 8);
                assert_eq!(r_cnt, 8);
                assert_eq!(p_cnt, 8);
                if ring == 0 {
                    total_rx_refill_hif0 += r_cnt;
                    assert_eq!(
                        bus.read32_uncounted(hif0_rx_ring_reg + 0x08),
                        erfl.rx_cidx[0].wrapping_sub(1) & 255
                    );
                } else {
                    total_rx_refill_hif1 += r_cnt;
                    assert_eq!(
                        bus.read32_uncounted(hif1_rx_ring_reg + 0x08),
                        erfl.rx_cidx[1].wrapping_sub(1) & 255
                    );
                }

                let rx_desc_base = if ring == 0 { dram_rx_ring0 } else { dram_rx_ring1 };
                let pg_desc_base = if ring == 0 { dram_pg_ring0 } else { dram_pg_ring1 };
                let rx_start = erfl.rx_cidx[ring].wrapping_sub(r_cnt) & 255;
                let mut ret_bids = [0u16; 8];
                for k in 0..8u32 {
                    let s = (rx_start + k) & 255;
                    let w2 = bus.read32_uncounted(rx_desc_base + (s << 4) + 8);
                    ret_bids[k as usize] = ((w2 >> 16) & 0xFFFF) as u16;
                }
                assert_eq!(rx_pool.free_batch(&hal4, &ret_bids), 8);

                let pg_start = erfl.pg_cidx[ring].wrapping_sub(p_cnt) & pg_mask;
                for k in 0..8u32 {
                    let s = (pg_start + k) & pg_mask;
                    let pg_id = ((bus.read32_uncounted(pg_desc_base + (s << 4) + 8) >> 16) & 0xFFFF) as u16;
                    assert!(pg_pool.free_one(&hal4, pg_id));
                }
            }

            for k in 0..8u32 {
                let slot = (round * 8 + k) & 0x1F;
                bus.write32_uncounted(DRAM_MSDU_PAGES + slot * 256 + MSDU_PG_OWNER_OFF, 0);
                let e = DRAM_IND_CMD + (ind_wr << 3);
                bus.write32_uncounted(e, sess_id | (((round * 8 + k) & 0x0FFF) << 16));
                bus.write32_uncounted(e + 4, ((ind_gen & 0x07) << 29) | 1);
                ind_wr += 1;
                if ind_wr >= IND_CMD_RING_SIZE {
                    ind_wr = 0;
                    ind_gen = (ind_gen + 1) & 0x07;
                }
            }
            bus.write32_uncounted(DRAM_IND_CMD + (ind_wr << 3) + 4, (((ind_gen + 1) & 0x07) << 29) | 1);
            let erxd_got = erxd.poll_batch(&hal1, &erxd_hif1_cfg, 16);
            assert_eq!(erxd_got, 8);
            total_erxd_hif1 += erxd_got;
            assert_ne!(bus.read32_uncounted(hif1_base.offset(0x0010).unwrap()), 0);
        }

        assert_eq!(total_tx_hif0, 48 * 16);
        assert_eq!(total_tx_hif1, 48 * 16);
        assert_eq!(total_rx_refill_hif0, 48 * 8);
        assert_eq!(total_rx_refill_hif1, 48 * 8);
        assert_eq!(total_erxd_hif1, 48 * 8);
        assert_eq!(token_pool.available(&hal3), init_toks);
        assert_eq!(rx_pool.available(&hal4), init_rx);
        for w in 0..8u32 {
            assert_eq!(
                bus.read32_uncounted(SRAM_MSDU_BM + (w << 2)),
                0xFFFF_FFFF,
                "MSDU PG bitmap word {w} must be fully free (zero PG leak)"
            );
        }
        assert!(!bus.any_mutex_held());
    }

    #[test]
    fn test_wave4_burst_mid_0xffffffff_bus_hang_recovery() {
        use npu_eagle_wifi::{ErflConfig, ErflState};
        use npu_hal_iface::EAGLE_HIF0_LO;

        let bus = CycleSimBus::new();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hal4 = bus.hal::<4>();
        let hif_base = HifMmioBase::new(0, EAGLE_HIF0_LO + 0x2000).unwrap();

        for wcid in 0..64u32 {
            bus.write32_uncounted(WCID_SLOT_BASE + wcid, 0xFFFF_FFFF);
        }
        let invalid_bs = (TX_BUF_WCID_INVALID as u32) << TX_BUF_WCID_SHIFT;
        for tok in 0..256u32 {
            bus.write32_uncounted(SRAM_BUF_STATE + (tok << 1), invalid_bs | (invalid_bs << 16));
        }
        let token_pool = TxTokenPool::new(SRAM_TOK_POOL, 256, SRAM_TOK_JUMBO);
        token_pool.init(&hal2, 256);
        let init_toks = token_pool.available(&hal2);

        let rx_pool = RxBufIdPool::new(SRAM_RX_POOL, 256);
        rx_pool.init(&hal4, 256);
        let init_rx = rx_pool.available(&hal4);

        let pg_pool = MsduPgPool::new(SRAM_MSDU_BM, DRAM_MSDU_PAGES, 8);
        pg_pool.init(&hal4);

        bus.write32_uncounted(
            NPU_MIB_AQM,
            encode_aqm_ctl(1, aqm_flags::EN | aqm_flags::STA_DROP),
        );
        bus.write32_uncounted(regs::HOSTADPT_TX_DMA_PTR, DRAM_HOST_OUT);
        bus.write32_uncounted(regs::HOSTADPT_RX_DMA_PTR, DRAM_HOST_OUT + 0x4000);

        let etxf_cfg = EtxfConfig {
            mode: NpuTxMode::FullOffload,
            hif_base,
            tx_ring_reg_off: [0x0100, 0x0110],
            tx_ring_desc_base: [DRAM_TX_RING0, DRAM_TX_RING1],
            tx_buf_space_pg: [DRAM_TXD_POOL0, DRAM_TXD_POOL1],
            txd_space: [DRAM_TXD_POOL0, DRAM_TXD_POOL1],
            tdma_rx_desc_base: [DRAM_TDMA_RX0, DRAM_TDMA_RX1],
            tdma_rx_reg_base: [TDMA_RX_BASE_PTR0, TDMA_RX_BASE_PTR1],
            tx_stage_base: [0, 0],
            tx_pkt_buf_base: 0,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            aqm_mode: StaQMode::Hybrid,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
        };
        let ec3l_cfg = Ec3lConfig {
            hif_base,
            txdone_reg_off: 0x0200,
            txdone_desc_base: DRAM_TXDONE_DESC,
            txdone_ring_size: 512,
            txdone_ids_base: 0,
            npu_token_limit: TX_TOKEN_COUNT as u16,
            rx_pkt_buf_base: 0,
            tx_pkt_buf_base: 0,
            sta_q41_base: SRAM_STA_Q41,
            buf_state_base: SRAM_BUF_STATE,
            emlsr: EmlsrTable::default_hw(),
            token_pool,
            rx_bufid_pool: rx_pool,
            txq_base: [0, SRAM_TXQ],
            mseg_base: [0, SRAM_MSEG],
            tx_stage_base: [0, 0],
        };
        let dram_rx_ring0 = 0x444D_0000u32;
        let dram_pg_ring0 = 0x444E_0000u32;
        let erfl_cfg = ErflConfig {
            hif_base,
            rx_ring_reg_off: [0x0300, 0],
            rx_ring_desc_base: [dram_rx_ring0, 0],
            rx_ring_mask: [255, 0],
            rx_buf_base: DRAM_PKT_MEM,
            pg_ring_reg_off: [0x0400, 0, 0],
            pg_ring_desc_base: [dram_pg_ring0, 0, 0],
            pg_ring_mask: [255, 511, 1023],
            rx_bufid_pool: rx_pool,
            msdu_pg_pool: pg_pool,
        };

        let mut etxf = EtxfState::new(0x5E20);
        let mut ec3l = Ec3lState::new();
        ec3l.try_init_hostadpt(&hal3);
        let mut erfl = ErflState::new();

        for k in 0..16u32 {
            let td = DRAM_TDMA_RX0 + (k << 5);
            if k < 8 {
                bus.write32_uncounted(td + 4, (1 << 31) | 1400);
                bus.write32_uncounted(td + 8, DRAM_PKT_MEM + k * 2048);
                bus.write32_uncounted(td + 16, 6u32 << 14);
                bus.write32_uncounted(td + 24, 0x0000_0055);
            } else {
                bus.write32_uncounted(td + 4, 0xFFFF_FFFF);
                bus.write32_uncounted(td + 8, 0xFFFF_FFFF);
            }
        }
        let sent_pre_ser = etxf.poll_batch(&hal2, &etxf_cfg, 0, 16);
        assert_eq!(sent_pre_ser, 8, "ETXF must stop cleanly at mid-burst 0xFFFF_FFFF");
        assert_eq!(token_pool.available(&hal2), init_toks - 8);
        let mut pre_ser_tokens = Vec::new();
        for k in 0..sent_pre_ser {
            let w3 = bus.read32_uncounted(DRAM_TX_RING0 + (k << 4) + 12);
            pre_ser_tokens.push(((w3 >> 16) & 0x7FFF) as u16);
        }


        let tx_reg = hif_base.offset(0x0100).unwrap();
        let rx_reg = hif_base.offset(0x0300).unwrap();
        let pg_reg = hif_base.offset(0x0400).unwrap();
        bus.write32_uncounted(tx_reg + 0x0C, 0xFFFF_FFFF);
        bus.write32_uncounted(rx_reg + 0x0C, 0xFFFF_FFFF);
        bus.write32_uncounted(pg_reg + 0x0C, 0xFFFF_FFFF);
        bus.write32_uncounted(DRAM_TXDONE_DESC + 4, 0xFFFF_FFFF);

        assert_eq!(etxf.poll_batch(&hal2, &etxf_cfg, 0, 8), 0);
        assert_eq!(ec3l.poll_txdone(&hal3, &ec3l_cfg, 4), 0);
        assert_eq!(erfl.refill_rx_ring(&hal4, &erfl_cfg, 0, 8), 0);
        for w in 0..8u32 {
            assert_eq!(
                bus.read32_uncounted(SRAM_MSDU_BM + (w << 2)),
                0xFFFF_FFFF,
                "MSDU PG bitmap word {w} must remain intact during bus hang"
            );
        }
        assert_eq!(token_pool.available(&hal2), init_toks - 8);
        assert_eq!(rx_pool.available(&hal4), init_rx);
        assert!(!bus.any_mutex_held());

        bus.write32_uncounted(DRAM_TXDONE_DESC, DRAM_TXDONE_BUF);
        bus.write32_uncounted(DRAM_TXDONE_DESC + 4, (1u32 << 31) | (28u32 << 16));
        bus.write32_uncounted(DRAM_TXDONE_BUF, (TXDONE_HDR_TYPE_6 << 27) | (8u32 << 16) | 28);
        bus.write32_uncounted(DRAM_TXDONE_BUF + 4, 0);
        bus.write32_uncounted(DRAM_TXDONE_BUF + 8, 0);
        for k in 0..4u32 {
            let t0 = pre_ser_tokens[(k * 2) as usize] as u32;
            let t1 = pre_ser_tokens[(k * 2 + 1) as usize] as u32;
            bus.write32_uncounted(DRAM_TXDONE_BUF + 12 + k * 4, (t0 & 0x7FFF) | ((t1 & 0x7FFF) << 15));
        }
        bus.write32_uncounted(DRAM_TXDONE_DESC + 16 + 4, 0);
        assert_eq!(ec3l.poll_txdone(&hal3, &ec3l_cfg, 4), 1);
        assert_eq!(token_pool.available(&hal3), init_toks);


        bus.write32_uncounted(tx_reg + 0x0C, etxf.tx_cidx[0]);
        bus.write32_uncounted(rx_reg + 0x0C, 8);
        bus.write32_uncounted(pg_reg + 0x0C, 8);

        for k in 8..16u32 {
            let td = DRAM_TDMA_RX0 + (k << 5);
            bus.write32_uncounted(td + 4, (1 << 31) | 1280);
            bus.write32_uncounted(td + 8, DRAM_PKT_MEM + k * 2048);
            bus.write32_uncounted(td + 16, 7u32 << 14);
            bus.write32_uncounted(td + 24, 0x0000_0055);
        }
        let sent_post_ser = etxf.poll_batch(&hal2, &etxf_cfg, 0, 8);
        assert_eq!(sent_post_ser, 8, "ETXF must resume forwarding cleanly after L1 SER recovery");
        assert_eq!(erfl.refill_rx_ring(&hal4, &erfl_cfg, 0, 8), 8);
        assert_eq!(erfl.refill_pg_ring(&hal4, &erfl_cfg, 0, 8), 8);

        let tx_start = etxf.tx_cidx[0].wrapping_sub(sent_post_ser) & 0xFFF;
        let mut post_tokens = [0u16; 8];
        for k in 0..8u32 {
            let s = (tx_start + k) & 0xFFF;
            let w3 = bus.read32_uncounted(DRAM_TX_RING0 + (s << 4) + 12);
            post_tokens[k as usize] = ((w3 >> 16) & 0x7FFF) as u16;
        }
        assert_eq!(token_pool.free_batch(&hal3, &post_tokens), 8);
        assert_eq!(token_pool.available(&hal3), init_toks);
        let mut post_rx_bids = [0u16; 8];
        for k in 0..8u32 {
            let w2 = bus.read32_uncounted(dram_rx_ring0 + (k << 4) + 8);
            post_rx_bids[k as usize] = ((w2 >> 16) & 0xFFFF) as u16;
            let pg_id = ((bus.read32_uncounted(dram_pg_ring0 + (k << 4) + 8) >> 16) & 0xFFFF) as u16;
            assert!(pg_pool.free_one(&hal4, pg_id));
        }
        assert_eq!(rx_pool.free_batch(&hal4, &post_rx_bids), 8);
        assert_eq!(rx_pool.available(&hal4), init_rx);
        for w in 0..8u32 {
            assert_eq!(
                bus.read32_uncounted(SRAM_MSDU_BM + (w << 2)),
                0xFFFF_FFFF,
                "MSDU PG bitmap word {w} must be fully free after recovery"
            );
        }
        assert!(!bus.any_mutex_held());
    }

    /// Wave 5 strict regression guard (Auditor 6 P1-1 / Auditor 5 P1-4):
    /// `RxBufIdPool::free_batch` MUST reject out-of-range `buf_id >= capacity` without
    /// polluting the ring or inflating `available()`.
    #[test]
    fn test_wave5_strict_rx_bufid_pool_oob_free_batch_rejection() {
        let bus = CycleSimBus::new();
        let hal = bus.hal::<4>();
        let cap: u32 = 256;
        let rx_pool = RxBufIdPool::new(SRAM_RX_POOL, cap);
        rx_pool.init(&hal, cap);
        let init_rx = rx_pool.available(&hal);

        // Drain 4 valid IDs so the ring has free space, then attempt to free OOB IDs
        let mut out = [0u16; 4];
        assert_eq!(rx_pool.alloc_batch(&hal, &mut out), 4);
        assert_eq!(rx_pool.available(&hal), init_rx - 4);

        let oob = [cap as u16, (cap + 1) as u16, 0xFFFE, 0xFFFF];
        let accepted = rx_pool.free_batch(&hal, &oob);
        assert_eq!(accepted, 0, "OOB buf_ids must be rejected by RxBufIdPool::free_batch");
        assert_eq!(
            rx_pool.available(&hal),
            init_rx - 4,
            "OOB free_batch must not inflate available() or pollute pool ring"
        );

        // Return the 4 valid IDs cleanly
        assert_eq!(rx_pool.free_batch(&hal, &out), 4);
        assert_eq!(rx_pool.available(&hal), init_rx);
    }
}
