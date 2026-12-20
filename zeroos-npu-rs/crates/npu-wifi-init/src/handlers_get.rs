//! All 11 `WlanGetCmd` mailbox handlers returning live SRAM/DRAM pointers,
//! validated ring bases (29-bit bus-masked), and real runtime counters.
//!
//! `words[0]` carries `if_and_type`, `words[1]` carries `func_id`, and `words[2]`
//! carries the primary single-u32 payload (`len >= 3` matches Linux 12-byte
//! `wlan_mbox_data` GET requests). Optional secondary words are written to
//! `words[3]` only when `words.len() >= 4`.

use npu_abi_spec::wifi::WlanGetCmd;
use npu_hal_iface::MmioOps;
use npu_mbox_abi::{eagle_gate_ring_ok, EagleGateOp, MboxError};

use crate::context::{WifiInitContext, EAGLE_NPU_SUPPORT_MAP};
use crate::sram_layout::{
    eagle_ring_desc_base, EAGLE_BUS_ADDR_MASK, EAGLE_ICV_ERR_WORDS, EAGLE_RING_IND_CMD0,
    EAGLE_RING_IND_CMD1, EAGLE_RING_MSDU_PG0, EAGLE_RING_MSDU_PG1, EAGLE_RING_MSDU_PG2,
    EAGLE_RING_RX0, EAGLE_RING_RX1, EAGLE_RING_RX2, EAGLE_RING_TXDONE0, EAGLE_RING_TXDONE1,
    EAGLE_TX_RING_ENTRIES,
};

#[inline]
fn write_word(words: &mut [u32], idx: usize, val: u32) -> Result<(), MboxError> {
    match words.get_mut(idx) {
        Some(slot) => {
            *slot = val;
            Ok(())
        }
        None => Err(MboxError::TooShort),
    }
}

#[inline]
fn write_word_opt(words: &mut [u32], idx: usize, val: u32) {
    if let Some(slot) = words.get_mut(idx) {
        *slot = val;
    }
}

impl WifiInitContext {
    /// Dispatch a single `WlanGetCmd` (`0..=10`), accepting 3-word or 4-word GET requests.
    pub fn handle_get<H: MmioOps>(
        &mut self,
        hal: &H,
        ifindex: u8,
        cmd: WlanGetCmd,
        words: &mut [u32],
    ) -> Result<u16, MboxError> {
        if words.len() < 3 {
            return Err(MboxError::TooShort);
        }

        match cmd {
            WlanGetCmd::WaitNpuInfo => {
                // Mirror `ClankerNPU/npu_wifi_eagle.c:1385-1410`:
                // id 0 -> TX ring 0 CPU idx, id 1/2 -> TX ring 1 CPU idx,
                // id 3 -> `__mt7996_npu_hw_stop` drain poll (0 when stopped/drained, 1 when busy),
                // id 4 -> firmware-private diagnostic counter returning `ignored_compat_set_cmds`
                //         (non-conflicting with host mt76 `WaitNpuInfo` ids 0..=3).
                let val = match ifindex {
                    0 => self.tx_ring_cpu_idx[0],
                    1 | 2 => self.tx_ring_cpu_idx[1],
                    3 => {
                        if (self.hw_stopped || !self.init_done) && self.datapath_busy_mask == 0 {
                            0
                        } else {
                            1
                        }
                    }
                    4 => self.ignored_compat_set_cmds,
                    _ => 0,
                };
                write_word(words, 2, val)?;
                Ok(1)
            }
            WlanGetCmd::WaitLastRate => {
                let band = if ifindex < 3 { ifindex as usize } else { 0 };
                write_word(words, 2, self.counters.last_rate[band])?;
                Ok(1)
            }
            WlanGetCmd::WaitCounter => {
                let band = if ifindex < 3 { ifindex as usize } else { 0 };
                write_word(words, 2, self.counters.rx_pkts[band])?;
                write_word_opt(words, 3, self.counters.tx_pkts[band]);
                Ok(1)
            }
            WlanGetCmd::WaitDbgCounter => {
                let (addr, band) = match ifindex {
                    0 => (self.sram.dbg_cnt_2g, 0usize),
                    1 => (self.sram.dbg_cnt_5g, 1usize),
                    _ => (self.sram.dbg_cnt_tri, 2usize),
                };
                write_word(words, 2, addr & EAGLE_BUS_ADDR_MASK)?;
                write_word_opt(words, 3, self.counters.dbg_word[band]);
                Ok(1)
            }
            WlanGetCmd::WaitRxdescBase => {
                if !eagle_gate_ring_ok(EagleGateOp::GetRxDesc, ifindex as u32) {
                    return Err(MboxError::BadRing(ifindex as u32));
                }
                // Exact stock/ClankerNPU GET_WAIT_RXDESC_BASE ring mapping (R06):
                // 0 -> RX0 (desc 1), 1/2 -> RX1/RX2 (desc 2),
                // 5 -> TX0 (desc 3), 6/7 -> TX1 (desc 4),
                // 8/9 -> IND_CMD (desc 6), 10/11/12 -> MSDU_PG0/1/2 (desc 7/8/9).
                let desc_id = match ifindex {
                    0 => 1,
                    1 | 2 => 2,
                    5 => 3,
                    6 | 7 => 4,
                    8 | 9 => 6,
                    10 => 7,
                    11 => 8,
                    12 => 9,
                    _ => return Err(MboxError::BadRing(ifindex as u32)),
                };
                let raw_base = eagle_ring_desc_base(self.sram.pcie_desc_base, desc_id);
                if raw_base != 0 && (ifindex == 5 || ifindex == 6 || ifindex == 7) {
                    let n = if ifindex == 5 {
                        EAGLE_TX_RING_ENTRIES[0]
                    } else {
                        EAGLE_TX_RING_ENTRIES[1]
                    };
                    let mut i = 0u32;
                    while i < n {
                        let d = raw_base.wrapping_add(i << 4);
                        hal.write32(d, 0);
                        hal.write32(d.wrapping_add(8), 0);
                        hal.write32(d.wrapping_add(12), 0);
                        hal.write32(d.wrapping_add(4), 0x8000_0000);
                        i += 1;
                    }
                }
                let base = raw_base & EAGLE_BUS_ADDR_MASK;
                write_word(words, 2, base)?;
                Ok(1)
            }
            WlanGetCmd::WaitWcidDbgCounter => {
                let wcid = match words.get(2) {
                    Some(&v) => v & 0xFFFF,
                    None => return Err(MboxError::TooShort),
                };
                if wcid >= EAGLE_ICV_ERR_WORDS {
                    return Err(MboxError::BadHifAddr(wcid));
                }
                let icv_val = hal.read32(self.sram.icv_err_table.wrapping_add(wcid << 2));
                write_word(words, 2, icv_val)?;
                write_word_opt(words, 3, self.counters.wcid_dbg_word);
                Ok(1)
            }
            WlanGetCmd::WaitDmaAddr => {
                let addr = match ifindex {
                    0 => self.rx_pkt_buf_base,
                    1 => self.tx_pkt_buf_base,
                    2 => self.dram_ba_node_addr,
                    3 => self.rro_session_tbl_base,
                    4 => self.msdu_pg_pages_base,
                    _ => self.sram.pcie_desc_base & EAGLE_BUS_ADDR_MASK,
                };
                write_word(words, 2, addr)?;
                Ok(1)
            }
            WlanGetCmd::WaitRingSize => {
                let size = match ifindex {
                    EAGLE_RING_RX0 => self.rx_desc_cnt[0],
                    EAGLE_RING_RX1 => self.rx_desc_cnt[1],
                    EAGLE_RING_RX2 => self.rx_desc_cnt[2],
                    EAGLE_RING_MSDU_PG0 => self.msdu_pg_desc_cnt[0],
                    EAGLE_RING_MSDU_PG1 => self.msdu_pg_desc_cnt[1],
                    EAGLE_RING_MSDU_PG2 => self.msdu_pg_desc_cnt[2],
                    EAGLE_RING_IND_CMD0 => self.ind_cmd_desc_cnt[0],
                    EAGLE_RING_IND_CMD1 => self.ind_cmd_desc_cnt[1],
                    EAGLE_RING_TXDONE0 => self.txdone_desc_cnt[0],
                    EAGLE_RING_TXDONE1 => self.txdone_desc_cnt[1],
                    _ => return Err(MboxError::BadRing(ifindex as u32)),
                };
                write_word(words, 2, size)?;
                Ok(1)
            }
            WlanGetCmd::WaitNpuSupportMap => {
                write_word(words, 2, EAGLE_NPU_SUPPORT_MAP)?;
                Ok(1)
            }
            WlanGetCmd::WaitMdcLockAddress => {
                let addr = if self.mdc_lock_addr != 0 {
                    self.mdc_lock_addr
                } else {
                    self.sram.ind_cmd_state_base
                };
                write_word(words, 2, addr)?;
                Ok(1)
            }
            WlanGetCmd::WaitNpuVersion => {
                write_word(words, 2, self.npu_version)?;
                Ok(1)
            }
        }
    }
}
