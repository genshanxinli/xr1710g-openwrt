//! AN7581 8-channel NPU Bridge with 4-Patch rule engine and atomic credit reservation.
//!
//! Reference: `ClankerNPU/npu_bridge.c` & `npu_tunnel_ext.h`.

use npu_hal_iface::{regs, CacheOps, CycleCounter, HartInfo, HwMutexOps, MmioOps};

pub const BRIDGE_CH_NUM: usize = 8;
pub const BRIDGE_INIT_MUTEX_ID: u8 = 17;
pub const BRIDGE_INIT_SETTLE_MS: u32 = 10;
pub const TUN_PLAN_MAX_SEG: usize = 8;
pub const TUN_PATCH_MAX: usize = 4;
pub const TUN_PATCH_MAX_OFF: u16 = 0x3FFF;

pub const TUN_SEG_FIRST: u32 = 0x8000_0000;
pub const TUN_SEG_LAST: u32 = 0x4000_0000;

#[inline]
pub const fn tun_seg_type(t: u32) -> u32 {
    t << 24
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum BridgeError {
    InvalidChannel,
    InvalidArg,
    WouldBlock,
    PatchOverflow,
    SegOverflow,
    NotCore0,
    MutexBusy,
}

/// Single 16-bit header patch applied by the bridge DMA engine (wire byte order).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct TunnPatch {
    pub off: u16,
    pub val_be: u16,
}

impl TunnPatch {
    #[inline]
    pub const fn new_be(off: u16, val_be: u16) -> Self {
        Self { off, val_be }
    }

    #[inline]
    pub const fn new_host(off: u16, host_val: u16) -> Self {
        Self {
            off,
            val_be: host_val.swap_bytes(),
        }
    }

    /// Encode into hardware bridge word `w3..w6`: `0xC000_0000 | ((off & 0x3FFF) << 16) | val_be`.
    #[inline]
    pub const fn encode(self) -> u32 {
        0xC000_0000u32 | (((self.off & TUN_PATCH_MAX_OFF) as u32) << 16) | (self.val_be as u32)
    }
}

/// One DMA segment in a bridge egress plan, carrying up to 4 hardware patches.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TunnSegPlan {
    pub src: u32,
    pub len: u32,
    pub off: u32,
    pub w2: u32,
    pub npatch: u8,
    pub patches: [TunnPatch; TUN_PATCH_MAX],
}

impl TunnSegPlan {
    pub const EMPTY: Self = Self {
        src: 0,
        len: 0,
        off: 0,
        w2: 0,
        npatch: 0,
        patches: [TunnPatch { off: 0, val_be: 0 }; TUN_PATCH_MAX],
    };

    pub fn add_patch(&mut self, patch: TunnPatch) -> Result<(), BridgeError> {
        let idx = self.npatch as usize;
        if idx >= TUN_PATCH_MAX || patch.off > TUN_PATCH_MAX_OFF {
            return Err(BridgeError::PatchOverflow);
        }
        if let Some(slot) = self.patches.get_mut(idx) {
            *slot = patch;
            self.npatch = self.npatch.saturating_add(1);
            Ok(())
        } else {
            Err(BridgeError::PatchOverflow)
        }
    }
}

/// Complete multi-segment egress plan (up to 8 segments) for atomic reservation & commit.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct TunnPlan {
    pub nseg: u8,
    pub segs: [TunnSegPlan; TUN_PLAN_MAX_SEG],
}

impl TunnPlan {
    pub const fn new() -> Self {
        Self {
            nseg: 0,
            segs: [TunnSegPlan::EMPTY; TUN_PLAN_MAX_SEG],
        }
    }

    pub fn add_seg(&mut self, seg: TunnSegPlan) -> Result<usize, BridgeError> {
        let idx = self.nseg as usize;
        if idx >= TUN_PLAN_MAX_SEG {
            return Err(BridgeError::SegOverflow);
        }
        if let Some(slot) = self.segs.get_mut(idx) {
            *slot = seg;
            self.nseg = self.nseg.saturating_add(1);
            Ok(idx)
        } else {
            Err(BridgeError::SegOverflow)
        }
    }

    pub fn seg_mut(&mut self, idx: usize) -> Option<&mut TunnSegPlan> {
        if idx < self.nseg as usize {
            self.segs.get_mut(idx)
        } else {
            None
        }
    }
}

/// Per-channel bridge credit & accounting context (channels 0..7).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct BridgeChanCtx {
    pub ch: u8,
    pub owner_hart: u8,
    pub reserved: u32,
    pub credit_snapshot: u32,
    pub egress_ok: u32,
    pub egress_fail: u32,
    pub drops: u32,
}

impl BridgeChanCtx {
    pub const fn new(ch: u8, owner_hart: u8) -> Self {
        Self {
            ch,
            owner_hart,
            reserved: 0,
            credit_snapshot: 0,
            egress_ok: 0,
            egress_fail: 0,
            drops: 0,
        }
    }
}

/// 8-channel Bridge manager.
pub struct Bridge8Ch {
    pub base_addr: u32,
    pub ready_mask: u8,
    pub channels: [BridgeChanCtx; BRIDGE_CH_NUM],
}

impl Bridge8Ch {
    pub const fn new() -> Self {
        Self {
            base_addr: 0,
            ready_mask: 0,
            channels: [
                BridgeChanCtx::new(0, 0),
                BridgeChanCtx::new(1, 5),
                BridgeChanCtx::new(2, 5),
                BridgeChanCtx::new(3, 5),
                BridgeChanCtx::new(4, 5),
                BridgeChanCtx::new(5, 5),
                BridgeChanCtx::new(6, 6),
                BridgeChanCtx::new(7, 7),
            ],
        }
    }

    /// Return the second 64 KiB bridge buffer address (`npu_bridge_addr()` in `npu_bridge.c:49-52`).
    #[inline]
    pub const fn addr(&self) -> u32 {
        self.base_addr.wrapping_add(0x1_0000)
    }

    /// Return whether all 8 bridge channels reported ready during initialization.
    /// (Hardware status registers are W1C-cleared at the end of init, so readiness
    /// is latched in `self.ready_mask`.)
    #[inline]
    pub const fn status_ready(&self) -> bool {
        self.base_addr != 0 && self.ready_mask == 0xFF
    }

    /// Poll live hardware channel status registers (valid before W1C clear).
    pub fn hw_channels_ready<H: MmioOps>(hal: &H) -> bool {
        let mut ch = 0u32;
        while ch < BRIDGE_CH_NUM as u32 {
            if (hal.read32(regs::BRIDGE_CH_STATUS_BASE + ch * 16) & 1) == 0 {
                return false;
            }
            ch += 1;
        }
        true
    }

    fn clear_and_collect_ready<H: MmioOps + CacheOps>(hal: &H) -> u8 {
        let mut ready_mask = 0u8;
        let mut ch = 0u32;
        while ch < BRIDGE_CH_NUM as u32 {
            let status_reg = regs::BRIDGE_CH_STATUS_BASE + ch * 16;
            if (hal.read32(status_reg) & 1) != 0 {
                ready_mask |= 1u8 << ch;
            }
            hal.write32(status_reg, 1);
            ch += 1;
        }
        hal.fence_rw();
        ready_mask
    }

    /// Wait up to `ms` milliseconds for all 8 bridge channels to report ready,
    /// early-exiting once `hw_channels_ready(hal)` is true.
    fn wait_channels_settle_bounded<H: MmioOps + CycleCounter>(
        hal: &H,
        ms: u32,
        max_spins_per_ms: u32,
    ) {
        let cycles_per_ms = hal.cpu_clock_mhz().saturating_mul(1000);
        let mut rem = ms;
        while rem > 0 {
            if Self::hw_channels_ready(hal) {
                return;
            }
            let start = hal.mcycle();
            let mut spins = 0u32;
            while spins < max_spins_per_ms {
                if Self::hw_channels_ready(hal) {
                    return;
                }
                if hal.mcycle().wrapping_sub(start) >= cycles_per_ms {
                    break;
                }
                core::hint::spin_loop();
                spins += 1;
            }
            rem -= 1;
        }
    }

    /// Hart 0 single-owner bridge buffer initialization (BUG-04 rule, idempotent).
    pub fn init_core0<H: MmioOps + CacheOps + HartInfo>(
        &mut self,
        hal: &H,
        sram_type129_base: u32,
    ) -> Result<u8, BridgeError> {
        if hal.hart_id() != 0 {
            return Err(BridgeError::NotCore0);
        }
        if sram_type129_base == 0 || sram_type129_base == u32::MAX || (sram_type129_base & 3) != 0 {
            return Err(BridgeError::InvalidArg);
        }
        // Idempotent guard (`npu_bridge.c:74-77`): never re-trigger live bridge.
        if self.base_addr != 0 {
            return Ok(self.ready_mask);
        }
        let phys = sram_type129_base & 0x1FFF_FFFF;
        hal.write32(regs::BRIDGE_BASE_PKT_BUF, phys);
        hal.write32(regs::BRIDGE_CFG_REG, 0x4_0800);
        hal.write32(regs::BRIDGE_INIT_TRIG, 1);
        hal.fence_rw();
        self.base_addr = sram_type129_base;
        let mask = Self::clear_and_collect_ready(hal);
        self.ready_mask = mask;
        Ok(mask)
    }

    /// Hart 0 single-owner bridge buffer initialization with HW Mutex 17 and bounded
    /// 10 ms channel-settle wait (`ClankerNPU/npu_bridge.c:68-108`).
    pub fn init_core0_timed<H: MmioOps + CacheOps + HartInfo + CycleCounter + HwMutexOps>(
        &mut self,
        hal: &H,
        sram_type129_base: u32,
    ) -> Result<u8, BridgeError> {
        if hal.hart_id() != 0 {
            return Err(BridgeError::NotCore0);
        }
        if sram_type129_base == 0 || sram_type129_base == u32::MAX || (sram_type129_base & 3) != 0 {
            return Err(BridgeError::InvalidArg);
        }
        let mut lock_tries = 0u32;
        let _guard = loop {
            if let Some(g) = hal.try_lock(BRIDGE_INIT_MUTEX_ID) {
                break g;
            }
            lock_tries += 1;
            if lock_tries >= 1024 {
                return Err(BridgeError::MutexBusy);
            }
            core::hint::spin_loop();
        };
        if self.base_addr != 0 {
            return Ok(self.ready_mask);
        }
        let phys = sram_type129_base & 0x1FFF_FFFF;
        hal.write32(regs::BRIDGE_BASE_PKT_BUF, phys);
        hal.write32(regs::BRIDGE_CFG_REG, 0x4_0800);
        hal.write32(regs::BRIDGE_INIT_TRIG, 1);
        hal.fence_rw();

        Self::wait_channels_settle_bounded(hal, BRIDGE_INIT_SETTLE_MS, 1_000_000);

        self.base_addr = sram_type129_base;
        hal.fence_rw();
        let mask = Self::clear_and_collect_ready(hal);
        self.ready_mask = mask;
        Ok(mask)
    }

    #[inline]
    pub fn channel(&self, ch: usize) -> Option<&BridgeChanCtx> {
        self.channels.get(ch)
    }

    #[inline]
    pub fn channel_mut(&mut self, ch: usize) -> Option<&mut BridgeChanCtx> {
        self.channels.get_mut(ch)
    }
}

/// Low-level single-segment bridge egress (writes `w1..w6`, `fence_rw`, then `w0` last).
pub fn try_egress<H: MmioOps + CacheOps>(
    hal: &H,
    ch: u8,
    words: [u32; 7],
) -> Result<(), BridgeError> {
    if (ch as usize) >= BRIDGE_CH_NUM {
        return Err(BridgeError::InvalidChannel);
    }
    let credit_reg = regs::BRIDGE_CH_CREDIT_BASE + (ch as u32) * 4;
    let raw_credit = hal.read32(credit_reg);
    if raw_credit == u32::MAX || (raw_credit & 0xFF00) == 0 {
        return Err(BridgeError::WouldBlock);
    }
    let base = regs::BRIDGE_CH_EGRESS_BASE + (ch as u32) * 32;
    hal.write32(base + 0x04, words[1]);
    hal.write32(base + 0x08, words[2]);
    hal.write32(base + 0x0C, words[3]);
    hal.write32(base + 0x10, words[4]);
    hal.write32(base + 0x14, words[5]);
    hal.write32(base + 0x18, words[6]);
    hal.fence_rw();
    hal.write32(base + 0x00, words[0]);
    Ok(())
}

/// Reserve credits for an entire multi-segment plan on a channel.
pub fn plan_reserve<H: MmioOps>(
    hal: &H,
    ctx: &mut BridgeChanCtx,
    nseg: u32,
) -> Result<(), BridgeError> {
    if (ctx.ch as usize) >= BRIDGE_CH_NUM || nseg == 0 || nseg > TUN_PLAN_MAX_SEG as u32 {
        return Err(BridgeError::InvalidArg);
    }
    let raw_credit = hal.read32(regs::BRIDGE_CH_CREDIT_BASE + (ctx.ch as u32) * 4);
    if raw_credit == u32::MAX {
        ctx.credit_snapshot = 0;
        ctx.egress_fail = ctx.egress_fail.wrapping_add(1);
        return Err(BridgeError::WouldBlock);
    }
    let free = (raw_credit >> 8) & 0xFF;
    ctx.credit_snapshot = free;
    if free < nseg {
        ctx.egress_fail = ctx.egress_fail.wrapping_add(1);
        return Err(BridgeError::WouldBlock);
    }
    ctx.reserved = nseg;
    Ok(())
}

/// Commit a reserved plan (encodes up to 4 patches into `w3..w6`, writes `w0` last).
pub fn plan_commit<H: MmioOps + CacheOps>(
    hal: &H,
    ctx: &mut BridgeChanCtx,
    plan: &TunnPlan,
) -> Result<u32, BridgeError> {
    let nseg = plan.nseg as usize;
    if (ctx.ch as usize) >= BRIDGE_CH_NUM || nseg == 0 || nseg > TUN_PLAN_MAX_SEG {
        return Err(BridgeError::InvalidArg);
    }
    if ctx.reserved < nseg as u32 {
        return Err(BridgeError::WouldBlock);
    }

    let base = regs::BRIDGE_CH_EGRESS_BASE + (ctx.ch as u32) * 32;
    let mut i = 0usize;
    while i < nseg {
        if let Some(s) = plan.segs.get(i) {
            let npatch = if (s.npatch as usize) > TUN_PATCH_MAX {
                TUN_PATCH_MAX
            } else {
                s.npatch as usize
            };
            let w0 = s.src & 0x1FFF_FFFF;
            let w1 = ((s.len & 0xFFFF) << 16) | (s.off & 0xFFFF);
            let w2 = (s.w2 & !7u32) | ((ctx.ch as u32) & 7u32);
            let mut pw = [0u32; TUN_PATCH_MAX];
            let mut j = 0usize;
            while j < npatch {
                if let (Some(dst), Some(p)) = (pw.get_mut(j), s.patches.get(j)) {
                    *dst = p.encode();
                }
                j += 1;
            }
            hal.write32(base + 0x04, w1);
            hal.write32(base + 0x08, w2);
            hal.write32(base + 0x0C, pw[0]);
            hal.write32(base + 0x10, pw[1]);
            hal.write32(base + 0x14, pw[2]);
            hal.write32(base + 0x18, pw[3]);
            hal.fence_rw();
            hal.write32(base + 0x00, w0);
        }
        i += 1;
    }

    ctx.reserved = 0;
    ctx.egress_ok = ctx.egress_ok.wrapping_add(nseg as u32);
    Ok(nseg as u32)
}

/// Reserve + commit a single-segment drop command (type 2).
pub fn plan_drop<H: MmioOps + CacheOps>(
    hal: &H,
    ctx: &mut BridgeChanCtx,
    desc: u32,
    len: u32,
) -> Result<(), BridgeError> {
    let mut plan = TunnPlan::new();
    let seg = TunnSegPlan {
        src: desc,
        len: len & 0xFFFF,
        off: 0,
        w2: TUN_SEG_FIRST | TUN_SEG_LAST | tun_seg_type(2),
        npatch: 0,
        patches: [TunnPatch { off: 0, val_be: 0 }; TUN_PATCH_MAX],
    };
    plan.add_seg(seg)?;
    plan_reserve(hal, ctx, 1)?;
    plan_commit(hal, ctx, &plan)?;
    ctx.drops = ctx.drops.wrapping_add(1);
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::cell::{Cell, RefCell};
    use npu_hal_iface::HwMutexGuard;
    use std::collections::BTreeMap;

    struct MockGuard<'a> {
        id: u8,
        mask: &'a Cell<u32>,
    }
    impl HwMutexGuard for MockGuard<'_> {
        fn mutex_id(&self) -> u8 {
            self.id
        }
    }
    impl Drop for MockGuard<'_> {
        fn drop(&mut self) {
            self.mask.set(self.mask.get() & !(1u32 << self.id));
        }
    }

    struct MockBridgeHal {
        hart: u8,
        regs: RefCell<BTreeMap<u32, u32>>,
        trig_count: Cell<u32>,
        cycles: Cell<u32>,
        mutex_mask: Cell<u32>,
    }
    impl MockBridgeHal {
        fn new(hart: u8) -> Self {
            let mut m = BTreeMap::new();
            for ch in 0..8u32 {
                m.insert(regs::BRIDGE_CH_STATUS_BASE + ch * 16, 1);
                m.insert(regs::BRIDGE_CH_CREDIT_BASE + ch * 4, 8 << 8);
            }
            Self {
                hart,
                regs: RefCell::new(m),
                trig_count: Cell::new(0),
                cycles: Cell::new(0),
                mutex_mask: Cell::new(0),
            }
        }
    }
    impl MmioOps for MockBridgeHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.regs.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            if addr == regs::BRIDGE_INIT_TRIG {
                self.trig_count.set(self.trig_count.get() + 1);
            }
            // Model real hardware W1C on BRIDGE_CH_STATUS_BASE + ch * 16.
            if addr >= regs::BRIDGE_CH_STATUS_BASE
                && addr < regs::BRIDGE_CH_STATUS_BASE + (BRIDGE_CH_NUM as u32) * 16
                && ((addr - regs::BRIDGE_CH_STATUS_BASE) % 16) == 0
            {
                let cur = *self.regs.borrow().get(&addr).unwrap_or(&0);
                self.regs.borrow_mut().insert(addr, cur & !val);
                return;
            }
            self.regs.borrow_mut().insert(addr, val);
        }
    }
    impl CacheOps for MockBridgeHal {
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }
    impl HartInfo for MockBridgeHal {
        fn hart_id(&self) -> u8 {
            self.hart
        }
    }
    impl CycleCounter for MockBridgeHal {
        fn mcycle(&self) -> u32 {
            let n = self.cycles.get().wrapping_add(1000);
            self.cycles.set(n);
            n
        }
        fn cpu_clock_mhz(&self) -> u32 {
            1
        }
    }
    impl HwMutexOps for MockBridgeHal {
        type Guard<'a> = MockGuard<'a>;
        fn try_lock(&self, id: u8) -> Option<Self::Guard<'_>> {
            let bit = 1u32 << id;
            if (self.mutex_mask.get() & bit) != 0 {
                return None;
            }
            self.mutex_mask.set(self.mutex_mask.get() | bit);
            Some(MockGuard {
                id,
                mask: &self.mutex_mask,
            })
        }
    }

    #[test]
    fn bridge_init_core0_timed_idempotent_and_mutex_guarded() {
        let hal1 = MockBridgeHal::new(1);
        let mut br = Bridge8Ch::new();
        assert_eq!(br.init_core0_timed(&hal1, 0x3E81_0000), Err(BridgeError::NotCore0));

        let hal0 = MockBridgeHal::new(0);
        assert_eq!(br.init_core0_timed(&hal0, 0), Err(BridgeError::InvalidArg));

        let held = hal0.try_lock(BRIDGE_INIT_MUTEX_ID).unwrap();
        assert_eq!(br.init_core0_timed(&hal0, 0x3E81_0000), Err(BridgeError::MutexBusy));
        drop(held);

        assert_eq!(br.init_core0_timed(&hal0, 0x3E81_0000), Ok(0xFF));
        assert_eq!(br.addr(), 0x3E82_0000);
        assert_eq!(hal0.trig_count.get(), 1);
        // Hardware W1C cleared the status registers, yet latched status_ready() remains true.
        assert!(!Bridge8Ch::hw_channels_ready(&hal0));
        assert!(br.status_ready());

        // Second call must be idempotent and never re-trigger BRIDGE_INIT_TRIG.
        assert_eq!(br.init_core0_timed(&hal0, 0x3E81_0000), Ok(0xFF));
        assert_eq!(hal0.trig_count.get(), 1);
    }

    #[test]
    fn bridge_4_patch_plan_reserve_and_commit() {
        let hal = MockBridgeHal::new(0);
        let mut ctx = BridgeChanCtx::new(3, 5);
        let mut seg = TunnSegPlan {
            src: 0x3E82_0100,
            len: 128,
            off: 14,
            w2: TUN_SEG_FIRST | TUN_SEG_LAST | tun_seg_type(1),
            npatch: 0,
            patches: [TunnPatch::default(); TUN_PATCH_MAX],
        };
        for i in 0..4u16 {
            seg.add_patch(TunnPatch::new_be(i * 2, 0x1234 + i)).unwrap();
        }
        assert_eq!(seg.add_patch(TunnPatch::new_be(10, 0)), Err(BridgeError::PatchOverflow));

        let mut plan = TunnPlan::new();
        plan.add_seg(seg).unwrap();
        assert_eq!(plan_commit(&hal, &mut ctx, &plan), Err(BridgeError::WouldBlock));
        plan_reserve(&hal, &mut ctx, 1).unwrap();
        assert_eq!(plan_commit(&hal, &mut ctx, &plan), Ok(1));
        assert_eq!(ctx.egress_ok, 1);
        assert_eq!(ctx.reserved, 0);

        let base = regs::BRIDGE_CH_EGRESS_BASE + 3 * 32;
        assert_eq!(hal.read32(base + 0x00), 0x1E82_0100);
        assert_eq!(hal.read32(base + 0x08) & 7, 3);
        assert_eq!(hal.read32(base + 0x0C), 0xC000_1234);
        assert_eq!(hal.read32(base + 0x18), 0xC006_1237);
    }

    #[test]
    fn bridge_bus_hang_guards_and_high_pressure_idempotency() {
        let hal = MockBridgeHal::new(0);
        let mut br = Bridge8Ch::new();

        // Reject u32::MAX and unaligned base addresses.
        assert_eq!(br.init_core0(&hal, u32::MAX), Err(BridgeError::InvalidArg));
        assert_eq!(br.init_core0(&hal, 0x3E81_0002), Err(BridgeError::InvalidArg));
        assert_eq!(br.init_core0_timed(&hal, u32::MAX), Err(BridgeError::InvalidArg));
        assert_eq!(br.init_core0_timed(&hal, 0x3E81_0001), Err(BridgeError::InvalidArg));

        // Repeated init_core0 calls must be strictly idempotent (single BRIDGE_INIT_TRIG).
        assert_eq!(br.init_core0(&hal, 0x3E81_0000), Ok(0xFF));
        for _ in 0..8 {
            assert_eq!(br.init_core0(&hal, 0x3E81_0000), Ok(0xFF));
            assert_eq!(br.init_core0_timed(&hal, 0x3E81_0000), Ok(0xFF));
        }
        assert_eq!(hal.trig_count.get(), 1);
        assert!(br.status_ready());

        // Bus-hang (u32::MAX) credit register must be treated as WouldBlock, never 255 free credits.
        hal.write32(regs::BRIDGE_CH_CREDIT_BASE + 2 * 4, u32::MAX);
        assert_eq!(try_egress(&hal, 2, [0; 7]), Err(BridgeError::WouldBlock));
        let mut ctx2 = BridgeChanCtx::new(2, 5);
        assert_eq!(plan_reserve(&hal, &mut ctx2, 1), Err(BridgeError::WouldBlock));
        assert_eq!(ctx2.credit_snapshot, 0);
        assert_eq!(ctx2.egress_fail, 1);

        // Restore credits and stress 64 consecutive plan_drop calls across channels.
        hal.write32(regs::BRIDGE_CH_CREDIT_BASE + 2 * 4, 8 << 8);
        for i in 0..64u32 {
            assert_eq!(plan_drop(&hal, &mut ctx2, 0x3E82_0000 + i * 64, 64), Ok(()));
        }
        assert_eq!(ctx2.drops, 64);
        assert_eq!(ctx2.egress_ok, 64);
    }
}
