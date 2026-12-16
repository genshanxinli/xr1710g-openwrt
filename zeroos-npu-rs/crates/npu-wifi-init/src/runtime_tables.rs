//! Runtime control tables updated by Wi-Fi mailbox commands and runtime hooks:
//! - Block-Ack window & BAR SSN tracking (`WaitBaWinSize`, `WaitBarInfo`)
//! - Rate-limit / APM / AQM control table (`WaitRatelimitCtrl`, `WaitInodeHwCfgInfo`, `NPU_MIB_AQM`)
//! - eMLSR shared-window runtime updates (`EmlsrTable` at `0x441A_5000` + `WaitDelSta` disarm)

use npu_eagle_wifi::emlsr::{entry_off, WCID_SLOT_COUNT, WCID_SLOT_INVALID};
use npu_eagle_wifi::EmlsrTable;
use npu_hal_iface::MmioOps;
use npu_qos_aqm::{parse_aqm_ctl, AqmCtl, StaQMode, NPU_MIB_AQM};

/// Fixed capacity of the compact runtime BA window tracking table (power of 2).
pub const BA_WIN_TABLE_SLOTS: usize = 64;
/// Fixed capacity of the rate-limit / APM per-BSSID control table (power of 2).
pub const RATELIMIT_TABLE_SLOTS: usize = 32;

/// Single BA session window / BAR state tracked from `WaitBaWinSize` & `WaitBarInfo`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BaWinEntry {
    pub valid: bool,
    pub band: u8,
    pub wcid: u16,
    pub tid: u8,
    pub win_size: u16,
    pub ssn: u16,
}

/// Compact, zero-allocation runtime BA window & BAR table.
#[derive(Copy, Clone, Debug)]
pub struct BaWinTable {
    entries: [BaWinEntry; BA_WIN_TABLE_SLOTS],
    pub updates: u32,
    pub bar_updates: u32,
}

impl BaWinTable {
    pub const fn new() -> Self {
        Self {
            entries: [BaWinEntry {
                valid: false,
                band: 0,
                wcid: 0,
                tid: 0,
                win_size: 0,
                ssn: 0,
            }; BA_WIN_TABLE_SLOTS],
            updates: 0,
            bar_updates: 0,
        }
    }

    #[inline]
    const fn slot_for(wcid: u16, tid: u8) -> usize {
        (((wcid as usize) << 3) | ((tid as usize) & 7)) & (BA_WIN_TABLE_SLOTS - 1)
    }

    /// Decode `WaitBaWinSize` packed word (`npu_wifi_init.c:564-567`):
    /// `tid = packed & 7`, `wcid = (packed >> 3) & 0xFF`,
    /// `win_size = (packed >> 11) & 0x1FF`, `ssn = packed >> 20`.
    pub fn apply_ba_win(&mut self, band: u8, packed: u32) -> Option<BaWinEntry> {
        let tid = (packed & 0x7) as u8;
        let wcid = ((packed >> 3) & 0xFF) as u16;
        if wcid == 0 {
            return None;
        }
        let win_size = ((packed >> 11) & 0x1FF) as u16;
        let ssn = ((packed >> 20) & 0xFFF) as u16;
        let idx = Self::slot_for(wcid, tid);
        let entry = BaWinEntry {
            valid: (win_size | ssn) != 0,
            band,
            wcid,
            tid,
            win_size,
            ssn,
        };
        if let Some(slot) = self.entries.get_mut(idx) {
            *slot = entry;
        }
        self.updates = self.updates.wrapping_add(1);
        Some(entry)
    }

    /// Decode `WaitBarInfo` packed word (`npu_wifi_init.c:468-470`):
    /// `tid = packed & 7`, `wcid = (packed >> 3) & 0xFF`, `ssn = (packed >> 11) & 0xFFF`.
    pub fn apply_bar_info(&mut self, band: u8, packed: u32) -> Option<BaWinEntry> {
        let tid = (packed & 0x7) as u8;
        let wcid = ((packed >> 3) & 0xFF) as u16;
        if wcid == 0 {
            return None;
        }
        let ssn = ((packed >> 11) & 0xFFF) as u16;
        let idx = Self::slot_for(wcid, tid);
        let slot = self.entries.get_mut(idx)?;
        slot.valid = true;
        slot.band = band;
        slot.wcid = wcid;
        slot.tid = tid;
        slot.ssn = ssn;
        self.bar_updates = self.bar_updates.wrapping_add(1);
        Some(*slot)
    }

    /// Clear all BA entries matching `wcid` (called on `WaitDelSta`).
    pub fn clear_wcid(&mut self, wcid: u16) {
        let mut i = 0usize;
        while i < self.entries.len() {
            if self.entries[i].valid && self.entries[i].wcid == wcid {
                self.entries[i].valid = false;
                self.entries[i].win_size = 0;
                self.entries[i].ssn = 0;
            }
            i += 1;
        }
    }

    /// Look up the current entry for `(wcid, tid)`.
    pub fn get(&self, wcid: u16, tid: u8) -> Option<BaWinEntry> {
        let idx = Self::slot_for(wcid, tid);
        let e = *self.entries.get(idx)?;
        if e.valid && e.wcid == wcid && e.tid == (tid & 7) {
            Some(e)
        } else {
            None
        }
    }
}

/// Rate-limit / APM entry recorded from `WaitRatelimitCtrl`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RatelimitEntry {
    pub valid: bool,
    pub band: u8,
    pub bssid: u8,
    pub ctrl: u32,
}

/// Runtime APM / AQM & rate-limit control state.
#[derive(Copy, Clone, Debug)]
pub struct ApmControlState {
    pub aqm_mode: StaQMode,
    pub aqm_ctl: AqmCtl,
    pub hw_cfg_info: u32,
    pub ratelimits: [RatelimitEntry; RATELIMIT_TABLE_SLOTS],
    pub updates: u32,
}

impl ApmControlState {
    pub const fn new() -> Self {
        Self {
            aqm_mode: StaQMode::Hybrid,
            aqm_ctl: parse_aqm_ctl(0),
            hw_cfg_info: 0,
            ratelimits: [RatelimitEntry {
                valid: false,
                band: 0,
                bssid: 0,
                ctrl: 0,
            }; RATELIMIT_TABLE_SLOTS],
            updates: 0,
        }
    }

    #[inline]
    const fn slot_for(band: u8, bssid: u8) -> usize {
        (((band as usize) << 4) | ((bssid as usize) & 0xF)) & (RATELIMIT_TABLE_SLOTS - 1)
    }

    /// Apply `WaitRatelimitCtrl` (`band_idx`, `bssid_idx`, `ctrl`).
    pub fn set_ratelimit(&mut self, band: u8, bssid: u8, ctrl: u32) {
        let idx = Self::slot_for(band, bssid);
        if let Some(slot) = self.ratelimits.get_mut(idx) {
            *slot = RatelimitEntry {
                valid: true,
                band,
                bssid,
                ctrl,
            };
        }
        self.updates = self.updates.wrapping_add(1);
    }

    /// Look up rate-limit control word for `(band, bssid)`.
    pub fn get_ratelimit(&self, band: u8, bssid: u8) -> Option<RatelimitEntry> {
        let idx = Self::slot_for(band, bssid);
        let e = *self.ratelimits.get(idx)?;
        if e.valid && e.band == band && e.bssid == bssid {
            Some(e)
        } else {
            None
        }
    }

    /// Update runtime APM/AQM control word (writes `NPU_MIB_AQM` if `write_mib` is true).
    pub fn apply_aqm_ctl<H: MmioOps>(
        &mut self,
        hal: &H,
        raw_ctl: u32,
        mode: StaQMode,
        write_mib: bool,
    ) -> AqmCtl {
        self.aqm_mode = mode;
        self.aqm_ctl = parse_aqm_ctl(raw_ctl);
        if write_mib {
            hal.write32(NPU_MIB_AQM, raw_ctl);
        }
        self.updates = self.updates.wrapping_add(1);
        self.aqm_ctl
    }
}

/// Update an eMLSR slot in shared DRAM (`0x441A_5000`) and bind `wcid -> slot`.
pub fn emlsr_update_slot<H: MmioOps>(
    hal: &H,
    table: &EmlsrTable,
    wcid: u16,
    slot: u8,
    host_ctl: u32,
    host_meta: u32,
    host_ba_epoch: u32,
    host_ba_state: u32,
) -> bool {
    if (wcid as u32) >= WCID_SLOT_COUNT || slot == WCID_SLOT_INVALID {
        return false;
    }
    let base = table.slot_addr(slot);
    hal.write32(base.wrapping_add(entry_off::HOST_META), host_meta);
    hal.write32(base.wrapping_add(entry_off::HOST_BA_EPOCH), host_ba_epoch);
    hal.write32(base.wrapping_add(entry_off::HOST_BA_STATE), host_ba_state);
    hal.write32(base.wrapping_add(entry_off::HOST_CTL), host_ctl);
    table.bind_wcid(hal, wcid, slot);
    true
}

/// Disarm an eMLSR WCID entry on STA deletion (`WaitDelSta`), mirroring `mt7996_npu_del_sta`.
pub fn emlsr_disarm_wcid<H: MmioOps>(hal: &H, table: &EmlsrTable, wcid: u16) -> bool {
    if (wcid as u32) >= WCID_SLOT_COUNT {
        return false;
    }
    let slot = table.lookup_slot(hal, wcid);
    if slot == WCID_SLOT_INVALID {
        return false;
    }
    let base = table.slot_addr(slot);
    hal.write32(base.wrapping_add(entry_off::HOST_CTL), 0);
    hal.write32(base.wrapping_add(entry_off::HOST_META), 0);
    hal.write32(base.wrapping_add(entry_off::HOST_BA_EPOCH), 0);
    hal.write32(base.wrapping_add(entry_off::HOST_BA_STATE), 0);
    table.bind_wcid(hal, wcid, WCID_SLOT_INVALID);
    true
}
