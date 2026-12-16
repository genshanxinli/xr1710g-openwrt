//! AN7581 8-channel NPU Bridge with 4-Patch rule engine and atomic credit reservation.
//!
//! Reference: `ClankerNPU/npu_bridge.c` & `npu_tunnel_ext.h`.

use npu_hal_iface::{regs, CacheOps, HartInfo, MmioOps};

pub const BRIDGE_CH_NUM: usize = 8;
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
    pub channels: [BridgeChanCtx; BRIDGE_CH_NUM],
}

impl Bridge8Ch {
    pub const fn new() -> Self {
        Self {
            base_addr: 0,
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

    /// Hart 0 single-owner bridge buffer initialization (BUG-04 rule).
    pub fn init_core0<H: MmioOps + CacheOps + HartInfo>(
        &mut self,
        hal: &H,
        sram_type129_base: u32,
    ) -> Result<u8, BridgeError> {
        if hal.hart_id() != 0 {
            return Err(BridgeError::NotCore0);
        }
        if sram_type129_base == 0 {
            return Err(BridgeError::InvalidArg);
        }
        let phys = sram_type129_base & 0x1FFF_FFFF;
        hal.write32(regs::BRIDGE_BASE_PKT_BUF, phys);
        hal.write32(regs::BRIDGE_CFG_REG, 0x4_0800);
        hal.write32(regs::BRIDGE_INIT_TRIG, 1);
        hal.fence_rw();
        self.base_addr = sram_type129_base;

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
        Ok(ready_mask)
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
    if (hal.read32(credit_reg) & 0xFF00) == 0 {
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
    let free = (hal.read32(regs::BRIDGE_CH_CREDIT_BASE + (ctx.ch as u32) * 4) >> 8) & 0xFF;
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
