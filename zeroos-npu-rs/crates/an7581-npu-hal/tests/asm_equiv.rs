//! Host unit tests for `an7581-npu-hal` safe wrappers, memory/MMIO bounds, and pure-safe
//! Rust reference models (`ref_model`) corresponding to `asm/hot_kernels.S`.
//!
//! NOTE (Honesty / Scope): On x86_64/aarch64 hosts, `cargo test` compiles `#[cfg(not(target_arch = "riscv32"))]`
//! fallbacks and `ref_model` pure-Rust logic; it does NOT execute the RV32IMC machine code in
//! `crates/an7581-npu-hal/asm/hot_kernels.S`. Real RV32IMC assembly behavior requires cross-compiled
//! target / QEMU or on-hardware AN7581 verification.

use an7581_npu_hal::{
    decode_hw_mutex_lock_status, desc_copy_16w, desc_copy_8w, desc_zero_8w, hw_mutex_lock_raw,
    hw_mutex_try_lock_bounded_raw, hw_mutex_try_lock_raw, hw_mutex_unlock_raw, ref_model,
    CachedDmaSlot, DoorbellReg, HartContext, HifMmioBase, HwMutex, HwMutexLockError,
    UncachedDmaSlice, HW_MUTEX_BASE, HW_MUTEX_HELD, HW_MUTEX_LOCK_ERR_BUS,
    HW_MUTEX_LOCK_ERR_MASK, HW_MUTEX_LOCK_ERR_TIMEOUT, HW_MUTEX_SPIN_LIMIT, NPU_DCACHE_LINE,
};
use npu_hal_iface::{DmaRingOps, DmaSliceOps, HartInfo, HwMutexGuard, HwMutexOps, TypedHwMutexGuard};

#[test]
fn hw_mutex_address_and_status_bit_exact_across_all_8_harts_and_32_ids() {
    for hart in 0u8..8 {
        let expected_hart_off = ((hart as u32) << 10) & 0xC00;
        assert_eq!(ref_model::hw_mutex_hart_off(hart), expected_hart_off);
        // Verify AN7581 2-bit hart % 4 hardware port aliasing
        assert_eq!(
            ref_model::hw_mutex_hart_off(hart),
            ref_model::hw_mutex_hart_off(hart & 3)
        );
        for id in 0u8..32 {
            let off = (id as u32) * 4;
            assert_eq!(ref_model::hw_mutex_off(id), off);
            assert_eq!(
                ref_model::hw_mutex_acq_addr(id),
                HW_MUTEX_BASE + 0x180 + off
            );
            assert_eq!(
                ref_model::hw_mutex_status_addr(hart, id),
                HW_MUTEX_BASE + expected_hart_off + off
            );
            assert_eq!(
                ref_model::hw_mutex_rel_addr(hart, id),
                HW_MUTEX_BASE + 0x200 + expected_hart_off + off
            );
            assert_eq!(ref_model::hw_mutex_acq_val(hart), ((hart as u32) << 8) | 0x40);
            assert_eq!(ref_model::hw_mutex_rel_val(hart), (hart as u32) << 8);
        }
        // Verify single-branch status check: ((sts >> 8) & 0x1FF) == (0x100 | hart)
        let owned = HW_MUTEX_HELD | ((hart as u32) << 8) | 0x0000_00AA;
        assert!(ref_model::hw_mutex_status_owned(owned, hart));
        // Held bit clear -> must reject
        assert!(!ref_model::hw_mutex_status_owned(owned & !HW_MUTEX_HELD, hart));
        // Different owner hart -> must reject
        for other in 0u8..8 {
            if other != hart {
                let other_sts = HW_MUTEX_HELD | ((other as u32) << 8);
                assert!(!ref_model::hw_mutex_status_owned(other_sts, hart));
            }
        }
        // High bits above bit 16 must not affect ownership match
        assert!(ref_model::hw_mutex_status_owned(owned | 0xFFFE_0000, hart));
    }

    // Out-of-range mutex ID (>= 32) rejected by try_lock
    assert!(hw_mutex_try_lock_raw(0, 32).is_none());
    assert!(hw_mutex_try_lock_raw(7, 255).is_none());
    let saved = hw_mutex_try_lock_raw(3, 10).unwrap();
    hw_mutex_unlock_raw(3, 10, saved);
    let saved2 = hw_mutex_lock_raw(2, 3);
    hw_mutex_unlock_raw(2, 3, saved2);
}

#[test]
fn dcache_range_0xfc0_and_0xfc2_line_coverage_and_wraparound() {
    // Zero length: emits 0 lines, no fence
    let mut lines = Vec::new();
    assert!(!ref_model::dcache_range_lines(0x8400_0000, 0, |a| lines.push(a)));
    assert!(lines.is_empty());

    // Unaligned start spanning 2 cache lines (offset 60, len 8 -> lines 0x8400_0000 and 0x8400_0040)
    lines.clear();
    assert!(ref_model::dcache_range_lines(0x8400_003C, 8, |a| lines.push(a)));
    assert_eq!(lines, vec![0x8400_0000, 0x8400_0040]);

    // Exact 64B line
    lines.clear();
    assert!(ref_model::dcache_range_lines(0x8418_0040, 64, |a| lines.push(a)));
    assert_eq!(lines, vec![0x8418_0040]);

    // Exact 256B (4 lines)
    lines.clear();
    assert!(ref_model::dcache_range_lines(0x8418_0000, 256, |a| lines.push(a)));
    assert_eq!(
        lines,
        vec![0x8418_0000, 0x8418_0040, 0x8418_0080, 0x8418_00C0]
    );

    // Near u32::MAX wraparound must terminate cleanly on the final line 0xFFFF_FFC0
    lines.clear();
    assert!(ref_model::dcache_range_lines(0xFFFF_FFE0, 0x40, |a| lines.push(a)));
    assert_eq!(lines, vec![0xFFFF_FFC0]);
    assert_eq!(NPU_DCACHE_LINE, 64);
}

#[test]
fn desc_copy_8w_16w_and_zero_8w_bit_exact_against_ref_model() {
    let src8: [u32; 8] = [
        0xDEAD_BEEF,
        0xCAFE_BABE,
        0x1234_5678,
        0x9ABC_DEF0,
        0xA5A5_A5A5,
        0x5A5A_5A5A,
        0x0000_0001,
        0xFFFF_FFFE,
    ];
    let mut dst_asm = [0x1111_1111u32; 8];
    let mut dst_ref = [0x2222_2222u32; 8];
    desc_copy_8w(&mut dst_asm, &src8);
    ref_model::desc_copy_8w_ref(&mut dst_ref, &src8);
    assert_eq!(dst_asm, dst_ref);
    assert_eq!(dst_asm, src8);

    desc_zero_8w(&mut dst_asm);
    ref_model::desc_zero_8w_ref(&mut dst_ref);
    assert_eq!(dst_asm, dst_ref);
    assert_eq!(dst_asm, [0u32; 8]);

    let mut src16 = [0u32; 16];
    for (i, w) in src16.iter_mut().enumerate() {
        *w = 0x8400_0000u32.wrapping_add((i as u32) * 0x0101_0101);
    }
    let mut dst16 = [0xFFFF_FFFFu32; 16];
    desc_copy_16w(&mut dst16, &src16);
    assert_eq!(dst16, src16);
}

#[test]
fn hw_mutex_non_aliasing_and_guard() {
    static TEST_MTX: HwMutex<18, 0b1000_0111, u32> = HwMutex::new(41);
    let mut h0 = unsafe { HartContext::<0>::new_unchecked() };
    assert_eq!(h0.hart_id(), 0);
    {
        let mut g = TEST_MTX.lock(&mut h0.lock_token).expect("valid slot must lock");
        *g += 1;
        assert_eq!(*g, 42);
    }
    let g_raw = h0.try_lock(18).unwrap();
    assert_eq!(g_raw.mutex_id(), 18);
    assert_eq!(g_raw.owner_hart(), 0);
    assert!(g_raw.is_locked());
    g_raw.unlock();

    let mut h7 = unsafe { HartContext::<7>::new_unchecked() };
    let g7 = TEST_MTX.lock(&mut h7.lock_token).expect("valid slot must lock");
    assert_eq!(*g7, 42);
    g7.release();

    // Host smoke check for DmaRingOps 8-word microkernel trait methods
    h0.ring_copy_8w(0x441A_0000, 0x441A_0020);
    h0.ring_zero_8w(0x441A_0000);
}

#[test]
fn hif_mmio_and_dma_bounds() {
    assert!(HifMmioBase::<0>::try_new(0).is_none());
    assert!(HifMmioBase::<0>::try_new(0x2000_0002).is_none());
    assert!(HifMmioBase::<0>::try_new(0x2800_0000).is_none());
    let hif0 = HifMmioBase::<0>::try_new(0x2000_1000).unwrap();
    assert_eq!(hif0.addr(), 0x2000_1000);
    assert!(hif0.read_reg(0x04).is_some());
    assert!(hif0.read_reg(0x02).is_none());

    assert!(UncachedDmaSlice::<16>::try_new(0x841A_0000).is_none());
    // Must reject NPU private firmware/stacks uncached alias (< 0x4404_0000) and .dram_bss (>= 0x441B_0000)
    assert!(UncachedDmaSlice::<16>::try_new(0x4400_0000).is_none());
    assert!(UncachedDmaSlice::<16>::try_new(0x4403_FFC0).is_none());
    assert!(UncachedDmaSlice::<16>::try_new(0x441B_0000).is_none());
    assert!(UncachedDmaSlice::<16>::try_new(0x441A_FFE0).is_none());
    let mut ring = UncachedDmaSlice::<16>::try_new(0x441A_0000).unwrap();
    assert_eq!(ring.ring_len(), 16);
    assert!(ring.write_word(0, 0xCAFE));
    assert!(!ring.write_word(16, 0));
    let db = DoorbellReg::try_new(0x2000_1004).unwrap();
    ring.doorbell(db, 1);

    // Must reject NPU private firmware/stacks (< 0x8404_0000) and .dram_bss (>= 0x841B_0000)
    assert!(CachedDmaSlot::<64>::try_new(0x8400_0000).is_none());
    assert!(CachedDmaSlot::<64>::try_new(0x8403_FFC0).is_none());
    assert!(CachedDmaSlot::<64>::try_new(0x841B_0000).is_none());
    assert!(CachedDmaSlot::<64>::try_new(0x8418_0020).is_none());
    let slot = CachedDmaSlot::<64>::try_new(0x8418_0040).unwrap();
    assert_eq!(slot.invalidate_and_read(), [0u8; 64]);

    // dma_copy rejects zero src/dst, invalid channel, zero length
    let h0 = unsafe { HartContext::<0>::new_unchecked() };
    assert!(!h0.dma_copy(0, 0, 0x8404_0000, 64));
    assert!(!h0.dma_copy(0, 0x8404_0000, 0, 64));
    assert!(!h0.dma_copy(8, 0x8404_0000, 0x8404_0040, 64));
    assert!(!h0.dma_copy(0, 0x8404_0000, 0x8404_0040, 0));
    assert!(h0.dma_copy(0, 0x8404_0000, 0x8404_0040, 64));
}

/// Exact instruction-level reference model of `npu_hw_mutex_lock` / `.Lhw_mutex_spin` in
/// `asm/hot_kernels.S`: models `csrrci mstatus, 8`, bounded spin (`a4`), `0xFFFF_FFFF`
/// bus-fault fast exit (`beq t6, a5, 2f`), `mstatus.MIE` restoration on failure, and
/// return status encoding (`0x0`/`0x8` vs `0x8000_0000` timeout / `0x8000_0001` bus fault).
fn sim_npu_hw_mutex_spin<F: FnMut(u32) -> u32>(
    hart_id: u8,
    spin_limit: u32,
    mstatus: &mut u32,
    mut read_status: F,
) -> (u32, u32) {
    let t5 = *mstatus;
    *mstatus &= !8; // csrrci t5, mstatus, 8
    let mut a4 = spin_limit;
    let mut polls = 0u32;
    loop {
        polls += 1;
        let t6 = read_status(polls);
        if t6 == 0xFFFF_FFFF {
            // beq t6, a5, 2f (a4 >= 1 -> snez t0, a4 == 1)
            *mstatus |= t5 & 8;
            let ret = HW_MUTEX_LOCK_ERR_MASK | u32::from(a4 != 0);
            return (ret, polls);
        }
        if ref_model::hw_mutex_status_owned(t6, hart_id) {
            // 3: fence iorw, iorw; andi a0, t5, 8; ret
            return (t5 & 8, polls);
        }
        a4 = a4.wrapping_sub(1);
        if a4 == 0 {
            // 2: timeout fallthrough (a4 == 0 -> snez t0, a4 == 0)
            *mstatus |= t5 & 8;
            let ret = HW_MUTEX_LOCK_ERR_MASK | u32::from(a4 != 0);
            return (ret, polls);
        }
    }
}

/// Exact reference model of `npu_hw_mutex_try_lock` wrapper in `asm/hot_kernels.S`:
/// validates `id < 32`, saves/restores `ra` via `t3`, invokes `.Lhw_mutex_spin` with `a4 = 1`,
/// writes `*saved_irq_out` only when `a0 >= 0` (`!bltz`), and returns `1`/`0`.
fn sim_npu_hw_mutex_try_lock<F: FnMut(u32) -> u32>(
    hart_id: u8,
    id: u8,
    mstatus: &mut u32,
    saved_irq_out: &mut u32,
    read_status: F,
) -> (u32, u32) {
    if id >= 32 {
        return (0, 0);
    }
    let ra_in = 0x8400_1234u32;
    let t3 = ra_in; // mv t3, ra
    let (a0, polls) = sim_npu_hw_mutex_spin(hart_id, 1, mstatus, read_status);
    let ra_out = t3; // mv ra, t3
    assert_eq!(ra_out, ra_in);
    if (a0 as i32) < 0 {
        return (0, polls); // bltz a0, 2f -> does not touch *saved_irq_out
    }
    *saved_irq_out = a0; // sw a0, 0(a2)
    (1, polls)
}

/// Exact reference model of `hw_mutex_unlock_raw` + `npu_hw_mutex_unlock`:
/// no-ops on error sentinel (`bit 31 == 1`); otherwise emits release write and restores `mstatus.MIE`.
fn sim_hw_mutex_unlock_raw(hart_id: u8, id: u8, saved_irq: u32, mstatus: &mut u32) -> Option<(u32, u32)> {
    if (saved_irq & HW_MUTEX_LOCK_ERR_MASK) != 0 {
        return None;
    }
    let rel_addr = ref_model::hw_mutex_rel_addr(hart_id, id);
    let rel_val = ref_model::hw_mutex_rel_val(hart_id);
    *mstatus |= saved_irq & 8; // andi a2, a2, 8; csrs mstatus, a2
    Some((rel_addr, rel_val))
}

#[test]
fn hw_mutex_lock_bounded_timeout_and_bus_fault_ref_model() {
    // Error sentinels must keep MIE bit (bit 3) clear and bit 31 set.
    assert_eq!(HW_MUTEX_LOCK_ERR_TIMEOUT & 0x8, 0);
    assert_eq!(HW_MUTEX_LOCK_ERR_BUS & 0x8, 0);
    assert_eq!(HW_MUTEX_SPIN_LIMIT, 65_536);

    for &init_mstatus in &[0x0000_1808u32, 0x0000_1800u32] {
        // 1. Immediate bus fault (0xFFFF_FFFF) exits on poll #1 and restores mstatus.MIE.
        let mut mstatus = init_mstatus;
        let (raw, polls) = sim_npu_hw_mutex_spin(3, HW_MUTEX_SPIN_LIMIT, &mut mstatus, |_| 0xFFFF_FFFF);
        assert_eq!(polls, 1);
        assert_eq!(raw, HW_MUTEX_LOCK_ERR_BUS);
        assert_eq!(decode_hw_mutex_lock_status(raw), Err(HwMutexLockError::BusFault));
        assert_eq!(mstatus, init_mstatus);
        assert_eq!(sim_hw_mutex_unlock_raw(3, 5, raw, &mut mstatus), None);
        assert_eq!(mstatus, init_mstatus);

        // 2. Bus fault on the final iteration (poll == 65536, a4 == 1) still reports BusFault, not Timeout.
        let mut mstatus = init_mstatus;
        let other_held = HW_MUTEX_HELD | (1u32 << 8);
        let (raw, polls) = sim_npu_hw_mutex_spin(3, HW_MUTEX_SPIN_LIMIT, &mut mstatus, |p| {
            if p == HW_MUTEX_SPIN_LIMIT { 0xFFFF_FFFF } else { other_held }
        });
        assert_eq!(polls, HW_MUTEX_SPIN_LIMIT);
        assert_eq!(raw, HW_MUTEX_LOCK_ERR_BUS);
        assert_eq!(decode_hw_mutex_lock_status(raw), Err(HwMutexLockError::BusFault));
        assert_eq!(mstatus, init_mstatus);

        // 3. Contended mutex never released -> exits at exactly 65536 polls with Timeout and mstatus restored.
        let mut mstatus = init_mstatus;
        let (raw, polls) = sim_npu_hw_mutex_spin(3, HW_MUTEX_SPIN_LIMIT, &mut mstatus, |_| other_held);
        assert_eq!(polls, HW_MUTEX_SPIN_LIMIT);
        assert_eq!(raw, HW_MUTEX_LOCK_ERR_TIMEOUT);
        assert_eq!(decode_hw_mutex_lock_status(raw), Err(HwMutexLockError::Timeout));
        assert_eq!(mstatus, init_mstatus);
        assert_eq!(sim_hw_mutex_unlock_raw(3, 5, raw, &mut mstatus), None);

        // 4. Acquired on final iteration (poll == 65536) -> succeeds, leaves MIE cleared, unlock restores MIE.
        let mut mstatus = init_mstatus;
        let owned = HW_MUTEX_HELD | (3u32 << 8);
        let (raw, polls) = sim_npu_hw_mutex_spin(3, HW_MUTEX_SPIN_LIMIT, &mut mstatus, |p| {
            if p == HW_MUTEX_SPIN_LIMIT { owned } else { other_held }
        });
        assert_eq!(polls, HW_MUTEX_SPIN_LIMIT);
        assert_eq!(raw, init_mstatus & 8);
        assert_eq!(decode_hw_mutex_lock_status(raw), Ok(init_mstatus & 8));
        assert_eq!(mstatus & 8, 0);
        let rel = sim_hw_mutex_unlock_raw(3, 5, raw, &mut mstatus);
        assert_eq!(rel, Some((ref_model::hw_mutex_rel_addr(3, 5), ref_model::hw_mutex_rel_val(3))));
        assert_eq!(mstatus, init_mstatus);

        // 5. try_lock wrapper model: id>=32 rejected without touching mstatus or saved_irq_out.
        let mut mstatus = init_mstatus;
        let mut saved_out = 0xDEAD_BEEFu32;
        let (ok, polls) = sim_npu_hw_mutex_try_lock(5, 32, &mut mstatus, &mut saved_out, |_| owned);
        assert_eq!((ok, polls, saved_out, mstatus), (0, 0, 0xDEAD_BEEF, init_mstatus));

        // 6. try_lock wrapper model: 0xFFFF_FFFF bus fault -> returns 0, restores mstatus, leaves saved_irq_out untouched.
        let (ok, polls) = sim_npu_hw_mutex_try_lock(5, 4, &mut mstatus, &mut saved_out, |_| 0xFFFF_FFFF);
        assert_eq!((ok, polls, saved_out, mstatus), (0, 1, 0xDEAD_BEEF, init_mstatus));

        // 7. try_lock wrapper model: success -> returns 1, writes saved_mstatus & 8, clears MIE; unlock restores it.
        let owned5 = HW_MUTEX_HELD | (5u32 << 8);
        let (ok, polls) = sim_npu_hw_mutex_try_lock(5, 4, &mut mstatus, &mut saved_out, |_| owned5);
        assert_eq!((ok, polls, saved_out, mstatus & 8), (1, 1, init_mstatus & 8, 0));
        assert!(sim_hw_mutex_unlock_raw(5, 4, saved_out, &mut mstatus).is_some());
        assert_eq!(mstatus, init_mstatus);
    }

    // Host wrapper smoke checks (host cfg fallback, does not execute RV32IMC asm):
    assert_eq!(hw_mutex_try_lock_bounded_raw(0, 32), Err(HwMutexLockError::InvalidId));
    let saved = hw_mutex_try_lock_bounded_raw(2, 7).unwrap();
    hw_mutex_unlock_raw(2, 7, saved);
    hw_mutex_unlock_raw(2, 7, HW_MUTEX_LOCK_ERR_TIMEOUT);
    hw_mutex_unlock_raw(2, 7, HW_MUTEX_LOCK_ERR_BUS);

    static TEST_BOUNDED_MTX: HwMutex<19, 0b0000_0101, u32> = HwMutex::new(7);
    let mut h0 = unsafe { HartContext::<0>::new_unchecked() };
    assert_eq!(h0.try_lock_bounded(32).err(), Some(HwMutexLockError::InvalidId));
    let g_raw = h0.try_lock_bounded(19).unwrap();
    assert_eq!(g_raw.mutex_id(), 19);
    g_raw.unlock();
    let mut g_typed = TEST_BOUNDED_MTX.try_lock_bounded(&mut h0.lock_token).unwrap();
    *g_typed = 99;
    assert_eq!(*g_typed, 99);
    g_typed.release();
}
