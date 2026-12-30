//! Integration tests for W1-T03 (S305-F01 / R5-M02):
//! AN7581 HW_MUTEX 32-slot constitution, compile-time + runtime slot 30 ban,
//! anti-wraparound (`id=62 -> 30`) guards, GDMA ch4 allowlist, and bounded lock.

use an7581_npu_hal::{
    decode_hw_mutex_lock_status, hw_mutex_gdma_ch4_allowed, hw_mutex_id_valid, hw_mutex_lock_raw,
    hw_mutex_try_lock_bounded_raw, hw_mutex_try_lock_raw, hw_mutex_unlock_raw, HartContext,
    HwMutex, HwMutexLockError, HW_MUTEX_BANNED_SLOT, HW_MUTEX_GDMA_CH4_SLOTS,
    HW_MUTEX_LOCK_ERR_BUS, HW_MUTEX_LOCK_ERR_INVALID, HW_MUTEX_LOCK_ERR_TIMEOUT, HW_MUTEX_MAX_RETRY_ROUNDS,
};
use npu_hal_iface::{HwMutexGuard, HwMutexOps};

const ACTIVE_SLOTS: [u8; 8] = [3, 4, 10, 12, 13, 17, 18, 19];

#[test]
fn hw_mutex_32_slot_constitution_is_closed() {
    assert_eq!(HW_MUTEX_BANNED_SLOT, 30);
    assert_eq!(HW_MUTEX_MAX_RETRY_ROUNDS, 16);
    assert_eq!(HW_MUTEX_GDMA_CH4_SLOTS, [16, 20, 21, 22, 23]);

    let mut active_count = 0usize;
    let mut banned_count = 0usize;
    let mut free_count = 0usize;
    for id in 0u8..32 {
        let is_active = ACTIVE_SLOTS.contains(&id);
        let is_banned = id == HW_MUTEX_BANNED_SLOT;
        assert!(!(is_active && is_banned), "slot {id} cannot be both active and banned");
        if is_active {
            active_count += 1;
            assert!(hw_mutex_id_valid(id));
        } else if is_banned {
            banned_count += 1;
            assert!(!hw_mutex_id_valid(id));
        } else {
            free_count += 1;
            assert!(hw_mutex_id_valid(id));
        }
    }
    assert_eq!(active_count, 8);
    assert_eq!(banned_count, 1);
    assert_eq!(free_count, 23);
    assert_eq!(active_count + free_count + banned_count, 32);
}

#[test]
fn gdma_ch4_allowlist_is_disjoint_from_banned_and_active() {
    for &slot in &HW_MUTEX_GDMA_CH4_SLOTS {
        assert!(hw_mutex_id_valid(slot));
        assert!(hw_mutex_gdma_ch4_allowed(slot));
        assert_ne!(slot, HW_MUTEX_BANNED_SLOT);
        assert!(!ACTIVE_SLOTS.contains(&slot));
    }
    for id in 0u8..=255 {
        assert_eq!(
            hw_mutex_gdma_ch4_allowed(id),
            HW_MUTEX_GDMA_CH4_SLOTS.contains(&id),
            "mismatch on slot {id}"
        );
    }
}

#[test]
fn runtime_rejects_banned_wraparound_and_oob_ids() {
    let ctx = unsafe { HartContext::<0>::new_unchecked() };
    for &bad_id in &[30u8, 32, 62, 94, 127, 255] {
        assert!(!hw_mutex_id_valid(bad_id));
        for hart in 0u8..8 {
            assert_eq!(hw_mutex_try_lock_raw(hart, bad_id), None);
            assert_eq!(
                hw_mutex_try_lock_bounded_raw(hart, bad_id),
                Err(HwMutexLockError::InvalidId)
            );
            // Must be a silent no-op and never wrap 62 -> 30.
            hw_mutex_unlock_raw(hart, bad_id, 0);
            hw_mutex_unlock_raw(hart, bad_id, HW_MUTEX_LOCK_ERR_TIMEOUT);
        }
        assert!(ctx.try_lock(bad_id).is_none());
        assert_eq!(ctx.try_lock_bounded(bad_id).err(), Some(HwMutexLockError::InvalidId));
    }
}

#[test]
fn all_valid_slots_0_to_29_and_31_succeed_on_host_model() {
    let ctx = unsafe { HartContext::<2>::new_unchecked() };
    for id in 0u8..32 {
        if id == HW_MUTEX_BANNED_SLOT {
            continue;
        }
        assert!(hw_mutex_id_valid(id));
        let saved = hw_mutex_try_lock_raw(2, id).expect("valid slot must try_lock");
        hw_mutex_unlock_raw(2, id, saved);
        let saved_b = hw_mutex_try_lock_bounded_raw(2, id).expect("valid slot must bounded lock");
        hw_mutex_unlock_raw(2, id, saved_b);
        let g = ctx.try_lock(id).expect("HartContext::try_lock");
        assert_eq!(g.mutex_id(), id);
        assert!(g.is_locked());
        drop(g);
        let g2 = ctx.lock(id);
        assert_eq!(g2.mutex_id(), id);
        assert!(g2.is_locked());
        drop(g2);
        let g3 = ctx.lock_checked(id).expect("HartContext::lock_checked");
        assert_eq!(g3.mutex_id(), id);
        assert!(g3.is_locked());
        drop(g3);
    }

    // Valid edge slot 31 compiles and operates cleanly with typed HwMutex.
    let m31: HwMutex<31, 0x01, u32> = HwMutex::new(42);
    let mut ctx0 = unsafe { HartContext::<0>::new_unchecked() };
    let mut g = m31.try_lock_bounded(&mut ctx0.lock_token).expect("slot 31 valid");
    assert_eq!(*g, 42);
    *g = 99;
    drop(g);
    let g2 = m31.lock(&mut ctx0.lock_token).expect("slot 31 valid");
    assert_eq!(*g2, 99);
}

#[test]
fn decode_status_distinguishes_ok_timeout_and_bus_fault() {
    assert_eq!(decode_hw_mutex_lock_status(0), Ok(0));
    assert_eq!(decode_hw_mutex_lock_status(8), Ok(8));
    assert_eq!(
        decode_hw_mutex_lock_status(HW_MUTEX_LOCK_ERR_TIMEOUT),
        Err(HwMutexLockError::Timeout)
    );
    assert_eq!(
        decode_hw_mutex_lock_status(HW_MUTEX_LOCK_ERR_BUS),
        Err(HwMutexLockError::BusFault)
    );
    assert_eq!(
        decode_hw_mutex_lock_status(HW_MUTEX_LOCK_ERR_INVALID),
        Err(HwMutexLockError::InvalidId)
    );
}

#[test]
fn raw_guard_and_lock_checked_fail_closed_on_invalid_ids() {
    let ctx = unsafe { HartContext::<2>::new_unchecked() };
    for &bad_id in &[30u8, 32, 33, 34, 62, 255] {
        assert_eq!(ctx.lock_checked(bad_id).err(), Some(HwMutexLockError::InvalidId));
        let g = ctx.lock(bad_id);
        assert_eq!(g.mutex_id(), bad_id);
        assert!(!g.is_locked(), "invalid slot {bad_id} must report is_locked() == false");
        drop(g);
    }
}

#[test]
fn typed_hw_mutex_lock_returns_result_and_never_exposes_deref_on_error() {
    static MTX18: HwMutex<18, 0b0000_0001, u32> = HwMutex::new(7);
    let mut ctx0 = unsafe { HartContext::<0>::new_unchecked() };
    let res: Result<_, HwMutexLockError> = MTX18.lock(&mut ctx0.lock_token);
    let mut guard = res.expect("host model acquires valid slot 18");
    *guard += 5;
    assert_eq!(*guard, 12);
    drop(guard);

    // Simulated failure status paths must return Err without constructing HwMutexLockGuard.
    for &(raw, expected) in &[
        (HW_MUTEX_LOCK_ERR_TIMEOUT, HwMutexLockError::Timeout),
        (HW_MUTEX_LOCK_ERR_BUS, HwMutexLockError::BusFault),
        (HW_MUTEX_LOCK_ERR_INVALID, HwMutexLockError::InvalidId),
    ] {
        let simulated: Result<u32, HwMutexLockError> = decode_hw_mutex_lock_status(raw);
        assert_eq!(simulated, Err(expected));
    }
}

#[test]
fn hw_mutex_lock_raw_rejects_slot_30_fail_closed_without_panic() {
    assert_eq!(hw_mutex_lock_raw(0, 30), HW_MUTEX_LOCK_ERR_INVALID);
    // Error sentinel makes release a strict no-op (never touches slot 30).
    hw_mutex_unlock_raw(0, 30, HW_MUTEX_LOCK_ERR_INVALID);
}

#[test]
fn hw_mutex_lock_raw_rejects_wraparound_62_fail_closed_without_panic() {
    assert_eq!(hw_mutex_lock_raw(0, 62), HW_MUTEX_LOCK_ERR_INVALID);
    assert_eq!(hw_mutex_lock_raw(0, 94), HW_MUTEX_LOCK_ERR_INVALID);
    hw_mutex_unlock_raw(0, 62, HW_MUTEX_LOCK_ERR_INVALID);
}

#[test]
fn hw_mutex_lock_raw_rejects_oob_32_fail_closed_without_panic() {
    assert_eq!(hw_mutex_lock_raw(0, 32), HW_MUTEX_LOCK_ERR_INVALID);
    assert_eq!(hw_mutex_lock_raw(0, 63), HW_MUTEX_LOCK_ERR_INVALID);
}

#[test]
fn hw_mutex_lock_raw_rejects_oob_255_fail_closed_without_panic() {
    assert_eq!(hw_mutex_lock_raw(7, 255), HW_MUTEX_LOCK_ERR_INVALID);
}
