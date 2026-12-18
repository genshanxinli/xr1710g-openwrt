//! eMLSR shared-window lookup & stall detector (`0x441A_5000`).
//!
//! Mirrors `ClankerNPU`: `npu_regs.h`, `npu_w3.h`, `npu_w3.c` (`w3_p1_scan`).

use npu_hal_iface::{CacheOps, MmioOps};

pub const EMLSR_TABLE_PHYS: u32 = 0x841A_5000;
pub const EMLSR_TABLE_BASE: u32 = 0x441A_5000;
pub const EMLSR_SLOTS: u32 = 256;
pub const EMLSR_SLOT_SIZE: u32 = 32;
pub const EMLSR_TABLE_SIZE: u32 = EMLSR_SLOTS * EMLSR_SLOT_SIZE;

pub const WCID_SLOT_PHYS: u32 = 0x841A_7000;
pub const WCID_SLOT_BASE: u32 = 0x441A_7000;
pub const WCID_SLOT_COUNT: u32 = 1024;
pub const WCID_SLOT_MASK: u32 = WCID_SLOT_COUNT - 1;
pub const WCID_SLOT_INVALID: u8 = 0xFF;

pub mod entry_off {
    pub const HOST_CTL: u32 = 0x00;
    pub const HOST_META: u32 = 0x04;
    pub const HOST_BA_EPOCH: u32 = 0x08;
    pub const HOST_BA_STATE: u32 = 0x0C;
    pub const FW_SENT: u32 = 0x10;
    pub const FW_DONE: u32 = 0x14;
    pub const FW_STATE: u32 = 0x18;
    pub const FW_PROGRESS: u32 = 0x1C;
}

pub mod emlsr_flags {
    pub const ARMED: u32 = 1 << 0;
    pub const EMLSR: u32 = 1 << 1;
    pub const ACTIVE: u32 = 1 << 2;
    pub const PENDING: u32 = 1 << 3;
    pub const EXPECT_PAUSE: u32 = 1 << 4;
    pub const REQUEST_REROUTE: u32 = 1 << 5;
    pub const NO_BA_OBSERVER: u32 = 1 << 6;
    pub const GEN_SHIFT: u32 = 8;
    pub const GEN_MASK: u32 = 0xFFFF;
}

/// `host_meta` bitfields (`npu_w3.h`, `npu_w3.c:738-742`): `[11:0]` = MLD ID, `[17:16]` = band.
pub const EMLSR_META_BAND_SHIFT: u32 = 16;
pub const EMLSR_META_BAND_MASK: u32 = 0x03;

pub mod emlsr_fw_flags {
    pub const TX_STALL: u32 = 1 << 0;
    pub const BA_STALL: u32 = 1 << 1;
    pub const THROTTLED: u32 = 1 << 2;
    pub const STALL_NOTIFIED: u32 = 1 << 3;
    pub const CLEAR_PENDING: u32 = 1 << 4;
    pub const NO_BA_OBSERVER: u32 = 1 << 5;
}

pub const EMLSR_MIN_INFLIGHT: u32 = 4;
pub const EMLSR_TX_STALL_TICKS: u32 = 4;
pub const EMLSR_BA_STALL_TICKS: u32 = 10;
pub const EMLSR_BA_MIN_WIN: u32 = 1;

const _: () = {
    assert!(EMLSR_SLOTS == 256);
    assert!(EMLSR_SLOT_SIZE == 32);
    assert!(EMLSR_TABLE_SIZE == 0x2000);
    assert!(WCID_SLOT_COUNT.is_power_of_two());
    assert!(EMLSR_TABLE_BASE + EMLSR_TABLE_SIZE == WCID_SLOT_BASE);
};

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EmlsrEntry {
    pub host_ctl: u32,
    pub host_meta: u32,
    pub host_ba_epoch: u32,
    pub host_ba_state: u32,
    pub fw_sent: u32,
    pub fw_done: u32,
    pub fw_state: u32,
    pub fw_progress: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum EmlsrRoute {
    Pass,
    Pause { slot: u8 },
    Reroute { slot: u8, target_band: u8 },
}

#[derive(Copy, Clone, Debug)]
pub struct EmlsrTable {
    pub table_base: u32,
    pub wcid_slot_base: u32,
}

impl EmlsrTable {
    #[inline(always)]
    pub const fn new(table_base: u32, wcid_slot_base: u32) -> Self {
        Self {
            table_base,
            wcid_slot_base,
        }
    }

    #[inline(always)]
    pub const fn default_hw() -> Self {
        Self::new(EMLSR_TABLE_BASE, WCID_SLOT_BASE)
    }

    #[inline(always)]
    pub const fn slot_addr(&self, slot: u8) -> u32 {
        self.table_base.wrapping_add((slot as u32) << 5)
    }

    #[inline(always)]
    pub fn lookup_slot<H: MmioOps>(&self, hal: &H, wcid: u16) -> u8 {
        if (wcid as u32) >= WCID_SLOT_COUNT {
            return WCID_SLOT_INVALID;
        }
        hal.read8(self.wcid_slot_base.wrapping_add(wcid as u32))
    }

    pub fn bind_wcid<H: MmioOps>(&self, hal: &H, wcid: u16, slot: u8) {
        if (wcid as u32) >= WCID_SLOT_COUNT {
            return;
        }
        hal.write8(self.wcid_slot_base.wrapping_add(wcid as u32), slot);
    }

    pub fn read_entry<H: MmioOps>(&self, hal: &H, slot: u8) -> EmlsrEntry {
        let b = self.slot_addr(slot);
        EmlsrEntry {
            host_ctl: hal.read32(b.wrapping_add(entry_off::HOST_CTL)),
            host_meta: hal.read32(b.wrapping_add(entry_off::HOST_META)),
            host_ba_epoch: hal.read32(b.wrapping_add(entry_off::HOST_BA_EPOCH)),
            host_ba_state: hal.read32(b.wrapping_add(entry_off::HOST_BA_STATE)),
            fw_sent: hal.read32(b.wrapping_add(entry_off::FW_SENT)),
            fw_done: hal.read32(b.wrapping_add(entry_off::FW_DONE)),
            fw_state: hal.read32(b.wrapping_add(entry_off::FW_STATE)),
            fw_progress: hal.read32(b.wrapping_add(entry_off::FW_PROGRESS)),
        }
    }

    #[inline(always)]
    pub fn on_tx_sent<H: MmioOps>(&self, hal: &H, wcid: u16) {
        let slot = self.lookup_slot(hal, wcid);
        if slot == WCID_SLOT_INVALID {
            return;
        }
        let addr = self.slot_addr(slot).wrapping_add(entry_off::FW_SENT);
        let v = hal.read32(addr);
        hal.write32(addr, v.wrapping_add(1));
    }

    #[inline(always)]
    pub fn on_tx_done<H: MmioOps>(&self, hal: &H, wcid: u16) {
        let slot = self.lookup_slot(hal, wcid);
        if slot == WCID_SLOT_INVALID {
            return;
        }
        let addr = self.slot_addr(slot).wrapping_add(entry_off::FW_DONE);
        let v = hal.read32(addr);
        hal.write32(addr, v.wrapping_add(1));
    }

    /// Periodic stall detector tick (`npu_w3.c`: `w3_p1_scan`).
    pub fn tick_stall_detect<H: MmioOps + CacheOps>(
        &self,
        hal: &H,
        slot: u8,
        prev_done: &mut u32,
    ) -> bool {
        let b = self.slot_addr(slot);
        let ctl = hal.read32(b.wrapping_add(entry_off::HOST_CTL));
        if (ctl & emlsr_flags::ARMED) == 0 {
            hal.write32(b.wrapping_add(entry_off::FW_SENT), 0);
            hal.write32(b.wrapping_add(entry_off::FW_DONE), 0);
            hal.write32(b.wrapping_add(entry_off::FW_STATE), 0);
            hal.write32(b.wrapping_add(entry_off::FW_PROGRESS), 0);
            hal.wmb();
            *prev_done = 0;
            return false;
        }
        if (ctl & (emlsr_flags::ARMED | emlsr_flags::EMLSR | emlsr_flags::ACTIVE))
            != (emlsr_flags::ARMED | emlsr_flags::EMLSR | emlsr_flags::ACTIVE)
        {
            return false;
        }

        let sent = hal.read32(b.wrapping_add(entry_off::FW_SENT));
        let done = hal.read32(b.wrapping_add(entry_off::FW_DONE));
        let raw_diff = sent.wrapping_sub(done);
        let inflight = if raw_diff > 0x7FFF_FFFF { 0 } else { raw_diff };
        let prev_prog = hal.read32(b.wrapping_add(entry_off::FW_PROGRESS));
        let next_tick = (prev_prog & 0xFFFF).wrapping_add(1) & 0xFFFF;
        let prev_ba_seen = (prev_prog >> 16) & 0xFFFF;

        let mut fw_state = hal.read32(b.wrapping_add(entry_off::FW_STATE));
        let mut tx_ticks = (fw_state >> 16) & 0xFF;
        let mut ba_ticks = (fw_state >> 24) & 0xFF;

        if inflight >= EMLSR_MIN_INFLIGHT && done == *prev_done {
            if tx_ticks < 255 {
                tx_ticks += 1;
            }
            if tx_ticks >= EMLSR_TX_STALL_TICKS {
                fw_state |= emlsr_fw_flags::TX_STALL;
            }
        } else {
            tx_ticks = 0;
            fw_state &= !emlsr_fw_flags::TX_STALL;
        }
        *prev_done = done;

        let cur_ba_epoch = hal.read32(b.wrapping_add(entry_off::HOST_BA_EPOCH)) & 0xFFFF;
        if (ctl & emlsr_flags::NO_BA_OBSERVER) != 0 {
            fw_state |= emlsr_fw_flags::NO_BA_OBSERVER;
            ba_ticks = 0;
            fw_state &= !emlsr_fw_flags::BA_STALL;
        } else {
            let ba_state = hal.read32(b.wrapping_add(entry_off::HOST_BA_STATE));
            let ba_win = ba_state >> 16;
            let is_pending = (ctl & emlsr_flags::PENDING) != 0;
            if is_pending && ba_win >= EMLSR_BA_MIN_WIN && cur_ba_epoch == prev_ba_seen {
                if ba_ticks < 255 {
                    ba_ticks += 1;
                }
                if ba_ticks >= EMLSR_BA_STALL_TICKS {
                    fw_state |= emlsr_fw_flags::BA_STALL;
                }
            } else {
                ba_ticks = 0;
                fw_state &= !emlsr_fw_flags::BA_STALL;
            }
        }

        fw_state = (fw_state & 0x0000_FFFF) | (tx_ticks << 16) | (ba_ticks << 24);
        let new_prog = next_tick | (cur_ba_epoch << 16);
        hal.write32(b.wrapping_add(entry_off::FW_PROGRESS), new_prog);
        hal.write32(b.wrapping_add(entry_off::FW_STATE), fw_state);
        hal.wmb();

        (fw_state & (emlsr_fw_flags::TX_STALL | emlsr_fw_flags::BA_STALL)) != 0
    }
}

/// S0 hot-path eMLSR lookup (`0x441A_5000` / `0x441A_7000`).
/// Extracts `target_band` from `host_meta[17:16]` matching C `npu_w3.h`.
#[inline(always)]
pub fn emlsr_lookup_fast<H: MmioOps>(hal: &H, table: &EmlsrTable, wcid: u16) -> EmlsrRoute {
    let slot = table.lookup_slot(hal, wcid);
    if slot == WCID_SLOT_INVALID {
        return EmlsrRoute::Pass;
    }
    let b = table.slot_addr(slot);
    let ctl = hal.read32(b.wrapping_add(entry_off::HOST_CTL));
    if (ctl & (emlsr_flags::ARMED | emlsr_flags::EMLSR))
        != (emlsr_flags::ARMED | emlsr_flags::EMLSR)
    {
        return EmlsrRoute::Pass;
    }
    if (ctl & emlsr_flags::REQUEST_REROUTE) != 0 {
        let meta = hal.read32(b.wrapping_add(entry_off::HOST_META));
        let target_band = ((meta >> EMLSR_META_BAND_SHIFT) & EMLSR_META_BAND_MASK) as u8;
        return EmlsrRoute::Reroute { slot, target_band };
    }
    if (ctl & (emlsr_flags::EXPECT_PAUSE | emlsr_flags::PENDING)) != 0 {
        return EmlsrRoute::Pause { slot };
    }
    EmlsrRoute::Pass
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    struct MemHal(RefCell<BTreeMap<u32, u32>>);
    impl MmioOps for MemHal {
        fn read32(&self, addr: u32) -> u32 {
            *self.0.borrow().get(&addr).unwrap_or(&0)
        }
        fn write32(&self, addr: u32, val: u32) {
            self.0.borrow_mut().insert(addr, val);
        }
        fn read8(&self, addr: u32) -> u8 {
            let w = self.read32(addr & !3);
            ((w >> ((addr & 3) * 8)) & 0xFF) as u8
        }
        fn write8(&self, addr: u32, val: u8) {
            let a = addr & !3;
            let shift = (addr & 3) * 8;
            let mut w = self.read32(a);
            w = (w & !(0xFF << shift)) | ((val as u32) << shift);
            self.write32(a, w);
        }
    }
    impl CacheOps for MemHal {
        fn wmb(&self) {}
        fn rmb(&self) {}
        fn fence_rw(&self) {}
        fn dcache_inv_line_0xfc2(&self, _addr: u32) {}
    }

    #[test]
    fn test_emlsr_tick_underflow_clamp_prevents_false_tx_stall() {
        let hal = MemHal(RefCell::new(BTreeMap::new()));
        let tbl = EmlsrTable::default_hw();
        let slot = 3u8;
        let b = tbl.slot_addr(slot);
        hal.write32(
            b + entry_off::HOST_CTL,
            emlsr_flags::ARMED | emlsr_flags::EMLSR | emlsr_flags::ACTIVE | emlsr_flags::NO_BA_OBSERVER,
        );
        // Simulate done > sent (wrapping underflow): must clamp inflight to 0, never TX_STALL.
        hal.write32(b + entry_off::FW_SENT, 10);
        hal.write32(b + entry_off::FW_DONE, 11);
        let mut prev_done = 11u32;
        for _ in 0..10 {
            assert!(
                !tbl.tick_stall_detect(&hal, slot, &mut prev_done),
                "done > sent underflow must clamp to 0 and never latch TX_STALL"
            );
        }
        let st = hal.read32(b + entry_off::FW_STATE);
        assert_eq!(st & emlsr_fw_flags::TX_STALL, 0);
    }
}
