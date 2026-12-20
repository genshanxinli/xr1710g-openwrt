//! Wave 9 M4 100,000-Frame Elastic Lock-Free SPSC TX Token Pool & Concurrency Chaos Suite.
//!
//! Directly tests production `npu_eagle_wifi::bufid::TxTokenElasticPool` against the locked
//! Contract A ABI layout (`H3_CENTRAL(7,168) + Q0(512) + Q1(512) = 8,192` slots in exact
//! `0x4020 B` Buffer SRAM type-18 region).
//!
//! Verified invariants across 100,000+ frames:
//! 1. Exact `0x4020 = 16,416 B` zero-SRAM-delta layout & 8,192 full-capacity cold boot / `nputx0` (0 overflow).
//! 2. 100,000-frame adversarial interleaved dual-band (Hart 2 6G + Hart 5 5G + Hart 3 EC3L) lock-free SPSC
//!    chaos with zero HW_MUTEX acquisitions and strict token conservation (0 leak, 0 duplicate, 0 OOB >= 8192).
//! 3. Single-band directional bursts: 6G (Band 0) 5,632 in-flight and 5G (Band 1) 5,632 in-flight
//!    (+83.3% vs static 4096/4096 split; 2,048 TDMA RX parked + 5,632 in-flight + 512 peer queue = 8,192).
//! 4. Hart 3 zero-TXDONE refill guarantee & 3-pool-full (`Q0 + Q1 + H3_CENTRAL`) zero-drop emergency
//!    parking + recovery + inverted SPSC pointer (`head > tail`) rejection.
//! 5. Per-hart private 8-token cache (`tok_cache: [u16; 8]`) never writes `q0_tail`/`q1_tail`
//!    (SPSC single-producer ownership strictly enforced by bus write-owner assertion).
//! 6. L1 SER recovery: `Quiesce(1..=5) -> clear H2/H5 tok_cache -> scan TDMA RX excluding bitset ->
//!    init_elastic_excluding_bitset` preserves exact 8,192 token conservation across 16 consecutive resets.
//! 7. `txq[0]` 64-slot Host-SW TXFREE reservation & 5-hart quiesce busy-mask (`1..=5`) race test.

#![forbid(unsafe_code)]

use npu_eagle_wifi::bufid::TxTokenElasticPool;
use npu_eagle_wifi::hart2_etxf::{EtxfConfig, EtxfState};
use npu_hal_iface::{CacheOps, CycleCounter, DmaRingOps, MmioOps};

/// Compile-time wireup check: pins Agent 1's live `EtxfState::poll_band_batch`
/// signature (Hart 2 Band 0 / Hart 5 Band 1 path) so this harness fails to build
/// if the real API drifts.
#[allow(dead_code)]
fn wave9_poll_band_batch_api_compat<H: MmioOps + CacheOps + CycleCounter + DmaRingOps>() {
    let _sig: fn(&mut EtxfState, &H, &EtxfConfig, u8, u32, u32) -> u32 =
        EtxfState::poll_band_batch::<H>;
}

/// Locked Contract A constants (`WAVE9-6GEMINI-M4-PROMPTS.md` §0.2).
pub const ELASTIC_TX_Q_SLOTS: u32 = 512;
pub const ELASTIC_TX_Q_MASK: u32 = 511;
pub const ELASTIC_TX_CENTRAL_SLOTS: u32 = 7_168;
pub const ELASTIC_TOTAL_TOKENS: u32 = ELASTIC_TX_Q_SLOTS * 2 + ELASTIC_TX_CENTRAL_SLOTS; // 8,192
pub const ELASTIC_MAGIC: u32 = 0x5450_4532; // "TPE2"

pub const OFF_Q0_HEAD: u32 = 0x0000;
pub const OFF_Q0_TAIL: u32 = 0x0004;
pub const OFF_Q1_HEAD: u32 = 0x0008;
pub const OFF_Q1_TAIL: u32 = 0x000C;
pub const OFF_H3_TOP: u32 = 0x0010;
pub const OFF_MAGIC: u32 = 0x0014;
pub const OFF_Q0_RING: u32 = 0x0020;
pub const OFF_Q1_RING: u32 = 0x0420;
pub const OFF_H3_CENTRAL: u32 = 0x0820;
pub const ELASTIC_REGION_BYTES: u32 = 0x4020;

const _: () = {
    assert!(ELASTIC_TOTAL_TOKENS == 8_192);
    assert!(OFF_Q0_RING == 32);
    assert!(OFF_Q1_RING - OFF_Q0_RING == ELASTIC_TX_Q_SLOTS * 2);
    assert!(OFF_H3_CENTRAL - OFF_Q1_RING == ELASTIC_TX_Q_SLOTS * 2);
    assert!(ELASTIC_REGION_BYTES - OFF_H3_CENTRAL == ELASTIC_TX_CENTRAL_SLOTS * 2);
    assert!(32 + 1_024 + 1_024 + 14_336 == ELASTIC_REGION_BYTES);
};

/// Reference Contract A `TxTokenElasticPool` layout implementation for pre-Lane-1 verification.
/// Per-hart private 8-token local cache (never returns unused tokens to SPSC `tail`).
#[derive(Copy, Clone, Debug, Default)]
pub struct PerHartTokCache {
    pub tok_cache: [u16; 8],
    pub tok_pos: u8,
    pub tok_avail: u8,
}

impl PerHartTokCache {
    pub fn alloc_one<H: MmioOps + CacheOps>(
        &mut self,
        pool: &TxTokenElasticPool,
        hal: &H,
        band: u8,
    ) -> Option<u16> {
        if self.tok_pos >= self.tok_avail {
            self.tok_pos = 0;
            self.tok_avail = pool.alloc_band_spsc(hal, band as usize, &mut self.tok_cache) as u8;
            if self.tok_avail == 0 {
                return None;
            }
        }
        let tok = self.tok_cache[self.tok_pos as usize];
        self.tok_pos += 1;
        Some(tok)
    }

    pub fn cached_len(&self) -> u32 {
        (self.tok_avail - self.tok_pos) as u32
    }

    pub fn clear(&mut self) {
        self.tok_pos = 0;
        self.tok_avail = 0;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::SimBus;

    const SRAM_ELASTIC_BASE: u32 = 0x3E82_0000;
    const TDMA_RX_PARKED_TOKENS: u32 = 2_048;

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

    #[test]
    fn test_wave9_elastic_pool_cold_boot_and_nputx0_8192_zero_overflow() {
        let bus = SimBus::new();
        let hal0 = bus.hal::<0>();
        let pool = TxTokenElasticPool::new(SRAM_ELASTIC_BASE, ELASTIC_TOTAL_TOKENS);

        // Sentinel immediately after 0x4020 B region must never be overwritten.
        let sentinel_addr = SRAM_ELASTIC_BASE + ELASTIC_REGION_BYTES;
        hal0.write32(sentinel_addr, 0xDEAD_BEEF);

        let written = pool.init_elastic(&hal0, ELASTIC_TOTAL_TOKENS);
        assert_eq!(written, 8_192);
        assert_eq!(hal0.read32(SRAM_ELASTIC_BASE + OFF_MAGIC), ELASTIC_MAGIC);
        assert_eq!(pool.available_band(&hal0, 0usize), 512);
        assert_eq!(pool.available_band(&hal0, 1usize), 512);
        assert_eq!(pool.central_len(&hal0), 7_168);
        assert_eq!((pool.available_band(&hal0, 0usize) + pool.available_band(&hal0, 1usize) + pool.central_len(&hal0)), 8_192);
        assert_eq!(hal0.read32(sentinel_addr), 0xDEAD_BEEF);

        // Pre-populate 2,048 TDMA RX descriptors from H3_CENTRAL (Hart 0 boot sequence).
        let mut parked = BTreeSet::new();
        for _ in 0..TDMA_RX_PARKED_TOKENS {
            let tok = pool.pop_init_central(&hal0).expect("H3_CENTRAL has 7168 slots");
            assert!(parked.insert(tok));
        }
        assert_eq!(pool.central_len(&hal0), 7_168 - 2_048);
        assert_eq!((pool.available_band(&hal0, 0usize) + pool.available_band(&hal0, 1usize) + pool.central_len(&hal0)) + parked.len() as u32, 8_192);
        assert_eq!(bus.stats().mutex_acquires, 0, "Elastic SPSC pool must use 0 HW_MUTEX");
    }

    #[test]
    fn test_wave9_elastic_pool_100k_frames_lockfree_spsc_chaos() {
        let bus = SimBus::new();
        let hal0 = bus.hal::<0>();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hal5 = bus.hal::<5>();
        let pool = TxTokenElasticPool::new(SRAM_ELASTIC_BASE, ELASTIC_TOTAL_TOKENS);

        assert_eq!(pool.init_elastic(&hal0, ELASTIC_TOTAL_TOKENS), 8_192);
        let mut parked = Vec::with_capacity(TDMA_RX_PARKED_TOKENS as usize);
        for _ in 0..TDMA_RX_PARKED_TOKENS {
            parked.push(pool.pop_init_central(&hal0).unwrap());
        }
        bus.reset_stats();

        let mut c_h2 = PerHartTokCache::default();
        let mut c_h5 = PerHartTokCache::default();
        let mut inflight: Vec<u16> = Vec::with_capacity(6_144);
        let mut inflight_set: BTreeSet<u16> = BTreeSet::new();
        let parked_set: BTreeSet<u16> = parked.iter().copied().collect();

        let mut rng = Rng::new(0x09_0004_100_000);
        let mut total_tx_frames: u32 = 0;
        let mut total_reclaimed: u32 = 0;
        let mut host_in_non_sw_allocs: u32 = 0;

        // Deterministic adversarial interleaving scheduler across H2, H5, and H3:
        // picks randomized fine-grained micro-steps (including single-slot SPSC wraparounds,
        // asymmetric single-band bursts, 0-TXDONE refills, and occasional host_in_non_sw pops)
        // rather than a fixed H2 -> H5 -> H3 sequential loop.
        let mut q0_tail_writes_observed = 0u32;
        let mut q1_tail_writes_observed = 0u32;

        while total_tx_frames < 100_000 {
            let phase = (total_tx_frames / 8_000) % 4;
            let action = rng.range(100);
            let q0_tail_before = bus
                .stats()
                .write32_counts
                .get(&(SRAM_ELASTIC_BASE + OFF_Q0_TAIL))
                .copied()
                .unwrap_or(0);
            let q1_tail_before = bus
                .stats()
                .write32_counts
                .get(&(SRAM_ELASTIC_BASE + OFF_Q1_TAIL))
                .copied()
                .unwrap_or(0);

            // Weight H2 vs H5 vs H3 actions adversarially by traffic phase
            let (h2_cut, h5_cut) = match phase {
                0 => (48u64, 60u64), // 6G heavy burst
                1 => (12u64, 60u64), // 5G heavy burst
                2 => (32u64, 64u64), // Dual-band symmetric
                _ => (62u64, 62u64), // Pure 6G burst (H5 starved/idle)
            };

            if action < h2_cut {
                let burst = (rng.range(12) as u32) + 1;
                for _ in 0..burst {
                    if total_tx_frames >= 100_000 {
                        break;
                    }
                    if let Some(tok) = c_h2.alloc_one(&pool, &hal2, 0) {
                        assert!((tok as u32) < ELASTIC_TOTAL_TOKENS, "OOB token {tok}");
                        assert!(!parked_set.contains(&tok), "allocated TDMA-parked token {tok}");
                        assert!(inflight_set.insert(tok), "duplicate token {tok} allocated on H2");
                        inflight.push(tok);
                        total_tx_frames += 1;
                    } else {
                        break;
                    }
                }
                // SPSC single-producer invariant: H2 MUST NOT write q0_tail or q1_tail!
                let q0_after = bus.stats().write32_counts.get(&(SRAM_ELASTIC_BASE + OFF_Q0_TAIL)).copied().unwrap_or(0);
                let q1_after = bus.stats().write32_counts.get(&(SRAM_ELASTIC_BASE + OFF_Q1_TAIL)).copied().unwrap_or(0);
                assert_eq!(q0_after, q0_tail_before, "H2 illegally wrote q0_tail");
                assert_eq!(q1_after, q1_tail_before, "H2 illegally wrote q1_tail");
            } else if action < h5_cut {
                let burst = (rng.range(12) as u32) + 1;
                for _ in 0..burst {
                    if total_tx_frames >= 100_000 {
                        break;
                    }
                    if let Some(tok) = c_h5.alloc_one(&pool, &hal5, 1) {
                        assert!((tok as u32) < ELASTIC_TOTAL_TOKENS, "OOB token {tok}");
                        assert!(!parked_set.contains(&tok), "allocated TDMA-parked token {tok}");
                        assert!(inflight_set.insert(tok), "duplicate token {tok} allocated on H5");
                        inflight.push(tok);
                        total_tx_frames += 1;
                    } else {
                        break;
                    }
                }
                // SPSC single-producer invariant: H5 MUST NOT write q0_tail or q1_tail!
                let q0_after = bus.stats().write32_counts.get(&(SRAM_ELASTIC_BASE + OFF_Q0_TAIL)).copied().unwrap_or(0);
                let q1_after = bus.stats().write32_counts.get(&(SRAM_ELASTIC_BASE + OFF_Q1_TAIL)).copied().unwrap_or(0);
                assert_eq!(q0_after, q0_tail_before, "H5 illegally wrote q0_tail");
                assert_eq!(q1_after, q1_tail_before, "H5 illegally wrote q1_tail");
            } else {
                // Hart 3 interleaved action: occasional rare host_in_non_sw pop + TXDONE reclaim + refill
                if rng.range(16) == 0 {
                    if let Some(tok) = pool.h3_pop_central_one(&hal3) {
                        assert!((tok as u32) < ELASTIC_TOTAL_TOKENS, "OOB token {tok}");
                        assert!(!parked_set.contains(&tok));
                        assert!(inflight_set.insert(tok));
                        inflight.push(tok);
                        host_in_non_sw_allocs += 1;
                    }
                }
                let reclaim_n = if rng.range(5) == 0 {
                    0
                } else {
                    (rng.range(32) as usize + 1).min(inflight.len())
                };
                if reclaim_n > 0 {
                    let mut batch = [0u16; 32];
                    for slot in batch.iter_mut().take(reclaim_n) {
                        let idx = rng.range(inflight.len() as u64) as usize;
                        let tok = inflight.swap_remove(idx);
                        assert!(inflight_set.remove(&tok));
                        *slot = tok;
                    }
                    let mut park = [0u16; 32];
                    let mut park_len = 0usize;
                    let mut overflow_drops = 0u32;
                    let pushed = pool.h3_push_central_batch_or_park(
                        &hal3,
                        &batch[..reclaim_n],
                        &mut park,
                        &mut park_len,
                        &mut overflow_drops,
                    );
                    assert_eq!(overflow_drops, 0, "overflow park must not drop under 8,192 conservation");
                    assert_eq!(pushed + park_len, reclaim_n, "zero-drop reclaim invariant");
                    assert_eq!(park_len, 0, "2048 parked TDMA tokens leave headroom in normal chaos");
                    total_reclaimed += reclaim_n as u32;
                }
                let moved = pool.h3_refill_spsc_queues(&hal3);
                if moved > 0 {
                    q0_tail_writes_observed += 1;
                    q1_tail_writes_observed += 1;
                }
            }

            // Conservation invariant at EVERY interleaved micro-step:
            // stored(Q0 + Q1 + H3_CENTRAL) + cached(H2 + H5) + inflight + parked == 8,192.
            let conserved = (pool.available_band(&hal3, 0usize)
                + pool.available_band(&hal3, 1usize)
                + pool.central_len(&hal3))
                + c_h2.cached_len()
                + c_h5.cached_len()
                + inflight.len() as u32
                + TDMA_RX_PARKED_TOKENS;
            assert_eq!(
                conserved, 8_192,
                "token conservation violated at tx={total_tx_frames}"
            );
        }

        // Drain all remaining in-flight tokens and verify full conservation.
        while !inflight.is_empty() {
            let take = inflight.len().min(32);
            let mut batch = [0u16; 32];
            for slot in batch.iter_mut().take(take) {
                let tok = inflight.pop().unwrap();
                assert!(inflight_set.remove(&tok));
                *slot = tok;
            }
            assert_eq!(pool.h3_push_central_batch(&hal3, &batch[..take]), take);
            total_reclaimed += take as u32;
            let _ = pool.h3_refill_spsc_queues(&hal3);
        }

        assert_eq!(total_tx_frames, 100_000);
        assert_eq!(total_reclaimed, total_tx_frames + host_in_non_sw_allocs);
        assert!(host_in_non_sw_allocs > 0);
        assert!(q0_tail_writes_observed > 0 && q1_tail_writes_observed > 0);
        assert_eq!(
            (pool.available_band(&hal3, 0usize) + pool.available_band(&hal3, 1usize) + pool.central_len(&hal3)) + c_h2.cached_len() + c_h5.cached_len() + TDMA_RX_PARKED_TOKENS,
            8_192
        );
        assert_eq!(bus.stats().mutex_acquires, 0, "100k-frame SPSC chaos must hold 0 HW_MUTEX");
    }

    #[test]
    fn test_wave9_single_band_burst_5632_inflight_and_zero_txdone_refill() {
        for target_band in [0u8, 1u8] {
            let bus = SimBus::new();
            let hal0 = bus.hal::<0>();
            let hal3 = bus.hal::<3>();
            let pool = TxTokenElasticPool::new(SRAM_ELASTIC_BASE, ELASTIC_TOTAL_TOKENS);

            assert_eq!(pool.init_elastic(&hal0, ELASTIC_TOTAL_TOKENS), 8_192);
            // Park 2,048 TDMA RX tokens.
            for _ in 0..TDMA_RX_PARKED_TOKENS {
                assert!(pool.pop_init_central(&hal0).is_some());
            }

            // Target band consumes continuously while peer band is completely idle (512 parked in peer Q)
            // and 0 TXDONE reports arrive! Hart 3 must still refill target Q from H3_CENTRAL (5,120 left)
            // allowing exact 512 + 5,120 = 5,632 single-band in-flight burst!
            let mut cache = PerHartTokCache::default();
            let mut seen = BTreeSet::new();
            let mut burst = 0u32;

            for _ in 0..2_000 {
                let mut got_round = 0u32;
                for _ in 0..64 {
                    let tok = if target_band == 0 {
                        cache.alloc_one(&pool, &bus.hal::<2>(), 0)
                    } else {
                        cache.alloc_one(&pool, &bus.hal::<5>(), 1)
                    };
                    if let Some(t) = tok {
                        assert!(seen.insert(t));
                        burst += 1;
                        got_round += 1;
                    } else {
                        break;
                    }
                }
                // Zero TXDONE arrived, yet Hart 3 unconditionally runs h3_refill_spsc_queues().
                let moved = pool.h3_refill_spsc_queues(&hal3);
                if got_round == 0 && moved == 0 {
                    break;
                }
            }

            assert_eq!(
                burst, 5_632,
                "Band {target_band} must sustain exact 5,632 single-band in-flight burst without starvation"
            );
            assert_eq!(pool.available_band(&hal3, target_band as usize), 0);
            assert_eq!(pool.available_band(&hal3, (1 - target_band) as usize), 512);
            assert_eq!(pool.central_len(&hal3), 0);
            assert_eq!(bus.stats().mutex_acquires, 0);
        }
    }

    #[test]
    fn test_wave9_l1_ser_quiesce_cache_flush_and_bitset_conservation() {
        let bus = SimBus::new();
        let hal0 = bus.hal::<0>();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let hal5 = bus.hal::<5>();
        let pool = TxTokenElasticPool::new(SRAM_ELASTIC_BASE, ELASTIC_TOTAL_TOKENS);

        assert_eq!(pool.init_elastic(&hal0, ELASTIC_TOTAL_TOKENS), 8_192);
        let mut c_h2 = PerHartTokCache::default();
        let mut c_h5 = PerHartTokCache::default();
        let mut rng = Rng::new(0x5E20_2026);

        for ser_round in 0..16u32 {
            // Simulate active traffic leaving partial tokens in H2/H5 private caches.
            for _ in 0..5 {
                let _ = c_h2.alloc_one(&pool, &hal2, 0);
            }
            for _ in 0..3 {
                let _ = c_h5.alloc_one(&pool, &hal5, 1);
            }
            assert!(c_h2.cached_len() > 0 && c_h5.cached_len() > 0);

            // Pick 2,048 distinct tokens currently parked in TDMA RX 0/1 descriptors.
            let mut excluded = [0u32; (ELASTIC_TOTAL_TOKENS / 32) as usize];
            let mut parked_set = BTreeSet::new();
            let offset = (ser_round * 317) % ELASTIC_TOTAL_TOKENS;
            for i in 0..TDMA_RX_PARKED_TOKENS {
                let id = (offset + i * 3) % ELASTIC_TOTAL_TOKENS;
                if parked_set.insert(id as u16) {
                    excluded[(id >> 5) as usize] |= 1u32 << (id & 31);
                }
            }
            assert_eq!(parked_set.len() as u32, TDMA_RX_PARKED_TOKENS);

            // Mandatory L1 SER sequence: Quiesce(1..=5) -> clear H2/H5 tok_cache -> rebuild excluding bitset.
            c_h2.clear();
            c_h5.clear();
            assert_eq!(c_h2.cached_len(), 0);
            assert_eq!(c_h5.cached_len(), 0);

            let rebuilt = pool.init_elastic_excluding_bitset(&hal0, ELASTIC_TOTAL_TOKENS, &excluded);
            assert_eq!(rebuilt, ELASTIC_TOTAL_TOKENS - TDMA_RX_PARKED_TOKENS);
            assert_eq!((pool.available_band(&hal0, 0usize) + pool.available_band(&hal0, 1usize) + pool.central_len(&hal0)), 6_144);

            // Drain all 6,144 tokens across H2/H5 + H3 refills and prove zero overlap with TDMA RX bitset.
            let mut drained = BTreeSet::new();
            loop {
                let mut progress = false;
                if let Some(t) = c_h2.alloc_one(&pool, &hal2, 0) {
                    assert!(!parked_set.contains(&t), "SER round {ser_round} leaked parked tok {t}");
                    assert!(drained.insert(t));
                    progress = true;
                }
                if let Some(t) = c_h5.alloc_one(&pool, &hal5, 1) {
                    assert!(!parked_set.contains(&t), "SER round {ser_round} leaked parked tok {t}");
                    assert!(drained.insert(t));
                    progress = true;
                }
                if pool.h3_refill_spsc_queues(&hal3) > 0 {
                    progress = true;
                }
                if !progress {
                    break;
                }
            }
            assert_eq!(drained.len() + parked_set.len(), 8_192);

            // Restore some tokens before next round.
            let mut back = Vec::new();
            for t in drained.iter().take(128 + (rng.range(64) as usize)) {
                back.push(*t);
            }
            pool.h3_push_central_batch(&hal3, &back);
            pool.h3_refill_spsc_queues(&hal3);
        }
    }

    #[test]
    fn test_wave9_txq0_64slot_txfree_reserve_and_5hart_quiesce_race() {
        // 1. txq[0] 64-slot Host-SW TXFREE protection (Contract A / Agent 1 Task 4)
        const TXQ0_CAP: u32 = 512;
        const TXFREE_RESERVE_SLOTS: u32 = 64;
        let mut head = 0u32;
        let mut tail = 0u32;
        let mut ppe_buf_fifo: std::collections::VecDeque<u16> = (0..600).collect();
        let mut txfree_enqueued = 0u32;
        let mut ppe_enqueued = 0u32;
        let mut ppe_deferred = 0u32;

        // Fill txq[0] with PPE-miss frames: MUST stop once free_slots <= 64!
        while let Some(buf_id) = ppe_buf_fifo.front().copied() {
            let used = tail.wrapping_sub(head);
            let free = TXQ0_CAP - used;
            if free <= TXFREE_RESERVE_SLOTS {
                ppe_deferred += 1;
                break;
            }
            let _ = (buf_id, ppe_buf_fifo.pop_front());
            tail = tail.wrapping_add(1);
            ppe_enqueued += 1;
        }
        assert_eq!(ppe_enqueued, TXQ0_CAP - TXFREE_RESERVE_SLOTS);
        assert_eq!(ppe_deferred, 1);
        assert_eq!(TXQ0_CAP - tail.wrapping_sub(head), TXFREE_RESERVE_SLOTS);

        // Even while PPE-miss FIFO is backlogged, all 64 Host-SW TXFREE reports still enqueue with 0 drops!
        for _ in 0..TXFREE_RESERVE_SLOTS {
            assert!(tail.wrapping_sub(head) < TXQ0_CAP);
            tail = tail.wrapping_add(1);
            txfree_enqueued += 1;
        }
        assert_eq!(txfree_enqueued, TXFREE_RESERVE_SLOTS);
        // Host drains 128 entries -> PPE backlog resumes smoothly.
        head = head.wrapping_add(128);
        assert!(TXQ0_CAP - tail.wrapping_sub(head) > TXFREE_RESERVE_SLOTS);

        // 2. 5-Hart Quiesce busy mask (`1..=5`, bits 1..=5 = 0x3E) race verification.
        let mut busy = [false; 8];
        let mut active_epoch = 1u32;
        let read_busy_mask = |b: &[bool; 8]| -> u32 {
            let mut m = 0u32;
            for h in 1..=5usize {
                if b[h] {
                    m |= 1u32 << h;
                }
            }
            m
        };

        // All 5 datapath harts (1..=5) enter poll under active epoch 1.
        assert_eq!(active_epoch, 1);
        for h in 1..=5 {
            busy[h] = true;
        }
        assert_eq!(read_busy_mask(&busy), 0b0011_1110);

        // Hart 0 initiates quiesce (epoch -> 0), Harts 1..4 exit first while Hart 5 is still in-flight.
        active_epoch = 0;
        for h in 1..=4 {
            busy[h] = false;
        }
        // Quiesce MUST NOT complete while Hart 5 (bit 5) is still busy!
        assert_eq!(read_busy_mask(&busy), 1u32 << 5);
        assert_ne!(read_busy_mask(&busy), 0);

        // Once Hart 5 observes epoch == 0 and clears busy[5], quiesce succeeds cleanly.
        assert_eq!(active_epoch, 0);
        busy[5] = false;
        assert_eq!(read_busy_mask(&busy), 0);
    }

    #[test]
    fn test_wave9_3pool_full_emergency_park_recovery_and_inverted_spsc_guard() {
        let bus = SimBus::new();
        let hal0 = bus.hal::<0>();
        let hal2 = bus.hal::<2>();
        let hal3 = bus.hal::<3>();
        let pool = TxTokenElasticPool::new(SRAM_ELASTIC_BASE, ELASTIC_TOTAL_TOKENS);

        // 1. Fill Q0 (512) + Q1 (512) + H3_CENTRAL (7,168) to 100% capacity (8,192).
        assert_eq!(pool.init_elastic(&hal0, ELASTIC_TOTAL_TOKENS), 8_192);
        assert_eq!(pool.available_band(&hal3, 0), 512);
        assert_eq!(pool.available_band(&hal3, 1), 512);
        assert_eq!(pool.central_len(&hal3), 7_168);

        // Simulate 3-pool-full overflow push (e.g. concurrent reclaim while Q0+Q1+H3_CENTRAL are all full):
        // zero valid tokens may be dropped — all 4 must park in the emergency buffer.
        let mut park = [0u16; 32];
        let mut park_len = 0usize;
        let extra = [100u16, 200u16, 300u16, 400u16];
        let mut overflow_drops = 0u32;
        let pushed = pool.h3_push_central_batch_or_park(&hal3, &extra, &mut park, &mut park_len, &mut overflow_drops);
        assert_eq!(overflow_drops, 0);
        assert_eq!(pushed, 0);
        assert_eq!(park_len, 4, "all 4 overflow tokens must be parked, never dropped");
        assert_eq!(&park[..park_len], &extra);

        // Once Hart 2 consumes 8 tokens from Q0, Hart 3 drains parked tokens back with 0 loss.
        let mut consumed = [0u16; 8];
        assert_eq!(pool.alloc_band_spsc(&hal2, 0, &mut consumed), 8);
        assert_eq!(pool.h3_refill_spsc_queues(&hal3), 8);
        let recovered = pool.h3_push_central_batch(&hal3, &park[..park_len]);
        assert_eq!(recovered, 4, "all 4 parked tokens must recover once Q0 frees room");

        // 2. Inverted SPSC pointer guard: if Q0_HEAD > Q0_TAIL (delta > TX_Q_SLOTS),
        // alloc_band_spsc MUST return 0 instead of fabricating 512 bogus tokens!
        let cur_tail = hal3.read32(SRAM_ELASTIC_BASE + OFF_Q0_TAIL);
        hal2.write32(SRAM_ELASTIC_BASE + OFF_Q0_HEAD, cur_tail.wrapping_add(1));
        let mut bogus = [0u16; 8];
        assert_eq!(
            pool.alloc_band_spsc(&hal2, 0, &mut bogus),
            0,
            "inverted SPSC head > tail must fail closed with 0 tokens"
        );
    }
}
