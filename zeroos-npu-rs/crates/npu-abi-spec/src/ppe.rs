//! PPE HWNAT mailbox protocol enums and `#[repr(C)]` payloads matching
//! `airoha_npu.c` and `ClankerNPU/npu_ppe.c`.

use core::mem::{offset_of, size_of};

/// Top-level Mailbox function IDs (`MFUNC_*` in `npu_regs.h`, `NPU_FUNC_*` in `airoha_npu.c`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MboxFuncId {
    Wifi = 0,
    Tunnel = 1,
    Notify = 2,
    Dba = 3,
    Tr471 = 4,
    PpeHwnat = 5,
    FasttabOperator = 6,
}

impl MboxFuncId {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Wifi),
            1 => Some(Self::Tunnel),
            2 => Some(Self::Notify),
            3 => Some(Self::Dba),
            4 => Some(Self::Tr471),
            5 => Some(Self::PpeHwnat),
            6 => Some(Self::FasttabOperator),
            _ => None,
        }
    }
}

/// PPE mailbox sub-commands (`PPE_FUNC_SET_WAIT_*` in `airoha_npu.c` & `ClankerNPU/npu_ppe.c`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PpeFuncId {
    SetWait = 0,
    HwnatInit = 1,
    HwnatDeinit = 2,
    Api = 3,
    FlowStatsSetup = 4,
    L4sSetup = 5,
}

impl PpeFuncId {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::SetWait),
            1 => Some(Self::HwnatInit),
            2 => Some(Self::HwnatDeinit),
            3 => Some(Self::Api),
            4 => Some(Self::FlowStatsSetup),
            5 => Some(Self::L4sSetup),
            _ => None,
        }
    }
}

/// PPE SRAM API sub-operations (`PPE*_SRAM_*` in `airoha_npu.c`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PpeSramOp {
    Ppe2SetEntry = 0,
    PpeSetEntry = 1,
    PpeSetVal = 2,
    PpeResetVal = 3,
}

/// Matches `struct ppe_mbox_data::init_info` (20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PpeMboxInitInfo {
    pub cds: u8,
    pub xpon_hal_api: u8,
    pub wan_xsi: u8,
    pub ct_joyme4: u8,
    pub max_packet: u8,
    pub rsv: [u8; 3],
    pub ppe_type: u32,
    pub wan_mode: u32,
    pub wan_sel: u32,
}

/// Matches `struct ppe_mbox_data::set_info` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PpeMboxSetInfo {
    pub func_id: u32,
    pub size: u32,
    pub data: u32,
}

/// Matches `struct ppe_mbox_data::stats_info` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PpeMboxStatsInfo {
    pub npu_stats_addr: u32,
    pub foe_stats_addr: u32,
}

/// Full 28-byte `struct ppe_mbox_data` with `init_info` payload (largest union arm).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PpeMboxInitMsg {
    pub func_type: u32,
    pub func_id: u32,
    pub init_info: PpeMboxInitInfo,
}

const _: () = {
    assert!(size_of::<PpeMboxInitInfo>() == 20);
    assert!(offset_of!(PpeMboxInitInfo, ppe_type) == 8);
    assert!(offset_of!(PpeMboxInitInfo, wan_mode) == 12);
    assert!(offset_of!(PpeMboxInitInfo, wan_sel) == 16);
    assert!(size_of::<PpeMboxSetInfo>() == 12);
    assert!(size_of::<PpeMboxStatsInfo>() == 8);
    assert!(size_of::<PpeMboxInitMsg>() == 28);
    assert!(offset_of!(PpeMboxInitMsg, init_info) == 8);
};
