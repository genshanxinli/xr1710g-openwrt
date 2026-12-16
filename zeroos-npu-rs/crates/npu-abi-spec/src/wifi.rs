//! Wi-Fi Mailbox 34 SET / 11 GET command enums and DMA descriptor structs
//! matching `linux/soc/airoha/airoha_offload.h` and `ClankerNPU/npu_wifi.h`.

use core::mem::{offset_of, size_of};

pub const NPU_NUM_CORES: usize = 8;
pub const NPU_TXWI_LEN: usize = 192;
pub const WLAN_SET_CMD_COUNT: usize = 34;
pub const WLAN_GET_CMD_COUNT: usize = 11;

/// Mailbox operation types (`NPU_OP_*` in `airoha_npu.c`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NpuOpType {
    Set = 1,
    SetNoWait = 2,
    Get = 3,
    GetNoWait = 4,
}

impl NpuOpType {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Set),
            2 => Some(Self::SetNoWait),
            3 => Some(Self::Get),
            4 => Some(Self::GetNoWait),
            _ => None,
        }
    }
}

/// 34 active Wi-Fi SET commands (`enum airoha_npu_wlan_set_cmd` in `airoha_offload.h`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WlanSetCmd {
    WaitPcieAddr = 0,
    WaitDesc = 1,
    WaitNpuInitDone = 2,
    WaitTranToCpu = 3,
    WaitBaWinSize = 4,
    WaitDriverModel = 5,
    WaitDelSta = 6,
    WaitDramBaNodeAddr = 7,
    WaitPktBufAddr = 8,
    WaitIsTestNoba = 9,
    WaitFlushoneTimeout = 10,
    WaitFlushallTimeout = 11,
    WaitIsForceToCpu = 12,
    WaitPcieState = 13,
    WaitPciePortType = 14,
    WaitErrorRetryTimes = 15,
    WaitBarInfo = 16,
    WaitFastFlag = 17,
    WaitNpuBand0Oncpu = 18,
    WaitTxRingPcieAddr = 19,
    WaitTxDescHwBase = 20,
    WaitTxBufSpaceHwBase = 21,
    WaitRxRingForTxdoneHwBase = 22,
    WaitTxPktBufAddr = 23,
    WaitInodeTxrxRegAddr = 24,
    WaitInodeDebugFlag = 25,
    WaitInodeHwCfgInfo = 26,
    WaitInodeStopAction = 27,
    WaitInodePcieSwap = 28,
    WaitRatelimitCtrl = 29,
    WaitHwnatInit = 30,
    WaitArhtChipInfo = 31,
    WaitTxBufCheckAddr = 32,
    WaitTokenIdSize = 33,
}

impl WlanSetCmd {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::WaitPcieAddr),
            1 => Some(Self::WaitDesc),
            2 => Some(Self::WaitNpuInitDone),
            3 => Some(Self::WaitTranToCpu),
            4 => Some(Self::WaitBaWinSize),
            5 => Some(Self::WaitDriverModel),
            6 => Some(Self::WaitDelSta),
            7 => Some(Self::WaitDramBaNodeAddr),
            8 => Some(Self::WaitPktBufAddr),
            9 => Some(Self::WaitIsTestNoba),
            10 => Some(Self::WaitFlushoneTimeout),
            11 => Some(Self::WaitFlushallTimeout),
            12 => Some(Self::WaitIsForceToCpu),
            13 => Some(Self::WaitPcieState),
            14 => Some(Self::WaitPciePortType),
            15 => Some(Self::WaitErrorRetryTimes),
            16 => Some(Self::WaitBarInfo),
            17 => Some(Self::WaitFastFlag),
            18 => Some(Self::WaitNpuBand0Oncpu),
            19 => Some(Self::WaitTxRingPcieAddr),
            20 => Some(Self::WaitTxDescHwBase),
            21 => Some(Self::WaitTxBufSpaceHwBase),
            22 => Some(Self::WaitRxRingForTxdoneHwBase),
            23 => Some(Self::WaitTxPktBufAddr),
            24 => Some(Self::WaitInodeTxrxRegAddr),
            25 => Some(Self::WaitInodeDebugFlag),
            26 => Some(Self::WaitInodeHwCfgInfo),
            27 => Some(Self::WaitInodeStopAction),
            28 => Some(Self::WaitInodePcieSwap),
            29 => Some(Self::WaitRatelimitCtrl),
            30 => Some(Self::WaitHwnatInit),
            31 => Some(Self::WaitArhtChipInfo),
            32 => Some(Self::WaitTxBufCheckAddr),
            33 => Some(Self::WaitTokenIdSize),
            _ => None,
        }
    }
}

/// 11 active Wi-Fi GET commands (`enum airoha_npu_wlan_get_cmd` in `airoha_offload.h`).
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum WlanGetCmd {
    WaitNpuInfo = 0,
    WaitLastRate = 1,
    WaitCounter = 2,
    WaitDbgCounter = 3,
    WaitRxdescBase = 4,
    WaitWcidDbgCounter = 5,
    WaitDmaAddr = 6,
    WaitRingSize = 7,
    WaitNpuSupportMap = 8,
    WaitMdcLockAddress = 9,
    WaitNpuVersion = 10,
}

impl WlanGetCmd {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::WaitNpuInfo),
            1 => Some(Self::WaitLastRate),
            2 => Some(Self::WaitCounter),
            3 => Some(Self::WaitDbgCounter),
            4 => Some(Self::WaitRxdescBase),
            5 => Some(Self::WaitWcidDbgCounter),
            6 => Some(Self::WaitDmaAddr),
            7 => Some(Self::WaitRingSize),
            8 => Some(Self::WaitNpuSupportMap),
            9 => Some(Self::WaitMdcLockAddress),
            10 => Some(Self::WaitNpuVersion),
            _ => None,
        }
    }
}

/// 8-byte header of `struct wlan_mbox_data` (`airoha_npu.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WlanMboxHeader {
    /// Bits `[3:0]` = `ifindex`, bits `[7:4]` = `func_type` (`NpuOpType`).
    pub if_and_type: u32,
    /// Command ID (`WlanSetCmd` or `WlanGetCmd`).
    pub func_id: u32,
}

impl WlanMboxHeader {
    #[inline]
    pub const fn new(ifindex: u8, op: NpuOpType, func_id: u32) -> Self {
        Self {
            if_and_type: ((ifindex as u32) & 0xF) | (((op as u32) & 0xF) << 4),
            func_id,
        }
    }

    #[inline]
    pub const fn ifindex(self) -> u8 {
        (self.if_and_type & 0xF) as u8
    }

    #[inline]
    pub const fn op_type(self) -> Option<NpuOpType> {
        NpuOpType::from_u32((self.if_and_type >> 4) & 0xF)
    }
}

/// Matches `struct airoha_npu_rx_dma_desc` (24 bytes) in `airoha_offload.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AirohaNpuRxDmaDesc {
    pub ctrl: u32,
    pub info: u32,
    pub data: u32,
    pub addr: u32,
    pub rsv: u64,
}

/// Matches `struct airoha_npu_tx_dma_desc` (208 bytes) in `airoha_offload.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AirohaNpuTxDmaDesc {
    pub ctrl: u32,
    pub addr: u32,
    pub rsv: u64,
    pub txwi: [u8; NPU_TXWI_LEN],
}

/// Eagle HIF0 / HIF1 MMIO bounds from `ClankerNPU/npu_eagle_gate.h`.
pub const EAGLE_HIF0_LO: u32 = 0x2000_0000;
pub const EAGLE_HIF0_HI: u32 = 0x2400_0000;
pub const EAGLE_HIF1_LO: u32 = 0x2800_0000;
pub const EAGLE_HIF1_HI: u32 = 0x2C00_0000;
pub const EAGLE_NPU_ADDR_LIMIT: u32 = 0xC000_0000;

const _: () = {
    assert!(size_of::<WlanMboxHeader>() == 8);
    assert!(offset_of!(WlanMboxHeader, if_and_type) == 0);
    assert!(offset_of!(WlanMboxHeader, func_id) == 4);

    assert!(size_of::<AirohaNpuRxDmaDesc>() == 24);
    assert!(offset_of!(AirohaNpuRxDmaDesc, ctrl) == 0);
    assert!(offset_of!(AirohaNpuRxDmaDesc, info) == 4);
    assert!(offset_of!(AirohaNpuRxDmaDesc, data) == 8);
    assert!(offset_of!(AirohaNpuRxDmaDesc, addr) == 12);
    assert!(offset_of!(AirohaNpuRxDmaDesc, rsv) == 16);

    assert!(size_of::<AirohaNpuTxDmaDesc>() == 208);
    assert!(offset_of!(AirohaNpuTxDmaDesc, ctrl) == 0);
    assert!(offset_of!(AirohaNpuTxDmaDesc, addr) == 4);
    assert!(offset_of!(AirohaNpuTxDmaDesc, rsv) == 8);
    assert!(offset_of!(AirohaNpuTxDmaDesc, txwi) == 16);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_34_set_and_11_get_commands_roundtrip() {
        for i in 0..WLAN_SET_CMD_COUNT as u32 {
            let cmd = WlanSetCmd::from_u32(i).expect("valid set cmd");
            assert_eq!(cmd as u32, i);
        }
        assert!(WlanSetCmd::from_u32(34).is_none());

        for i in 0..WLAN_GET_CMD_COUNT as u32 {
            let cmd = WlanGetCmd::from_u32(i).expect("valid get cmd");
            assert_eq!(cmd as u32, i);
        }
        assert!(WlanGetCmd::from_u32(11).is_none());
    }
}
