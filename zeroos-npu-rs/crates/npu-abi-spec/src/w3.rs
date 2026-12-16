//! W3 self-heal, eMLSR, Telemetry (TLM), FastTable, L4S, and host event
//! `#[repr(C)]` ABI structures matching `ClankerNPU/{npu_w3.h,npu_tlm.h,npu_fasttab.h,npu_aqm.h}`
//! and `linux/soc/airoha/airoha_offload.h`.

use core::mem::{offset_of, size_of};

pub const W3_MIB_MAGIC: u32 = 0x5733;
pub const W3_NOTIFY_MAGIC: u32 = 0x5733_4E4F; // "W3NO"
pub const W3_NOTIFY_SLOTS: usize = 12;
pub const W3_SIZE: usize = 0x800;
pub const EMLSR_SLOTS: usize = 256;
pub const EMLSR_SLOT_SIZE: usize = 32;

pub const TLM_CTL_MAGIC: u32 = 0x4E54_454C; // "NTEL"
pub const TLM_CTL_LANES: usize = 16;
pub const TLM_CTL_BUCKETS: usize = 16;
pub const TLM_CTL_DROP_SLOTS: usize = 24;

pub const FT_MAGIC: u32 = 0x4654_3100;
pub const FT_CMD_MAGIC: u32 = 0x4654_4331;
pub const FT_DOMAINS: usize = 3;
pub const FT_MAX_V4_LENS: usize = 8;
pub const FT_MAX_V6_LENS: usize = 4;
pub const FT_NCOUNTERS: usize = 24;

pub const L4S_STATE_MAGIC: u32 = 0x4C34_5331; // "L4S1"

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct W3Header {
    pub magic: u32,
    pub version: u32,
    pub size: u32,
    pub flags: u32,
    pub tick_ms: u32,
    pub next_tick: u32,
    pub bypass_mask: u32,
    pub stall_mask: u32,
    pub wd_beat: u32,
    pub overrun: u32,
    pub host_ack_seq: u32,
    pub prod_seq: u32,
    pub rsv: [u32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct W3Hart {
    pub state: u32,
    pub reason: u32,
    pub last_beat: u32,
    pub last_pc: u32,
    pub live_pc: u32,
    pub live_sp: u32,
    pub live_ra: u32,
    pub safe: u32,
    pub trap_valid: u32,
    pub mcause: u32,
    pub mepc: u32,
    pub mtval: u32,
    pub ra: u32,
    pub sp: u32,
    pub bypass_seq: u32,
    pub miss: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct W3RingCtl {
    pub head: u32,
    pub tail: u32,
    pub posted: u32,
    pub drop: u32,
    pub coalesce: u32,
    pub q8_timeout: u32,
    pub rsv: [u32; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct W3Notify {
    pub r#type: u32,
    pub seq: u32,
    pub tick: u32,
    pub hart: u32,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    pub d: u32,
    pub mcause: u32,
    pub mepc: u32,
    pub mtval: u32,
    pub ra: u32,
    pub sp: u32,
    pub magic: u32,
    pub flags: u32,
    pub rsv: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct W3Inject {
    pub cmd: u32,
    pub seq: u32,
    pub ack: u32,
    pub result: u32,
    pub rsv: [u32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct W3Sh {
    pub header: W3Header,
    pub hs: [W3Hart; 8],
    pub ring: W3RingCtl,
    pub rec: [W3Notify; W3_NOTIFY_SLOTS],
    pub active_mask: [u32; 32],
    pub inject: [W3Inject; 2],
    pub stats: [u32; 24],
    pub rsv: [u32; 96],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct W3EmlsrEntry {
    pub host_ctl: u32,
    pub host_meta: u32,
    pub host_ba_epoch: u32,
    pub host_ba_state: u32,
    pub fw_sent: u32,
    pub fw_done: u32,
    pub fw_state: u32,
    pub fw_progress: u32,
}

/// Matches `struct airoha_npu_event` (92 bytes) in `airoha_offload.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct AirohaNpuEvent {
    pub r#type: u32,
    pub seq: u32,
    pub hart: u32,
    pub state: u32,
    pub wcid: u32,
    pub link_id: u32,
    pub band: u32,
    pub reason: u32,
    pub gen: u32,
    pub mld: u32,
    pub flags: u32,
    pub bypass_mask: u32,
    pub tx_inflight: u32,
    pub tx_done_delta: u32,
    pub ba_epoch: u32,
    pub stall_ticks: u32,
    pub mcause: u32,
    pub mepc: u32,
    pub mtval: u32,
    pub ra: u32,
    pub sp: u32,
    pub live_pc: u32,
    pub live_sp: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TlmU64 {
    pub lo: u32,
    pub hi: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TlmRingDesc {
    pub head: u32,
    pub tail: u32,
    pub lost: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TlmRec {
    pub ts_cycle: u32,
    pub meta: u32,
    pub a: u32,
    pub b: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TlmLane {
    pub drop: [u32; TLM_CTL_DROP_SLOTS],
    pub hist: [u32; TLM_CTL_BUCKETS],
    pub pkts: u32,
    pub bytes: u32,
    pub samples: u32,
    pub errors: u32,
    pub tx_pkts: u32,
    pub tx_bytes: u32,
    pub rsv0: [u32; 2],
    pub watermark: [u32; 8],
    pub rsv1: [u32; 8],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TlmCtl {
    pub magic: u32,
    pub layout: u32,
    pub size: u32,
    pub region_size: u32,
    pub harts: u32,
    pub lanes: u32,
    pub buckets: u32,
    pub drop_slots: u32,
    pub clock_hz: u32,
    pub hist_shift: u32,
    pub flags: u32,
    pub agg_epoch: u32,
    pub heartbeat: u32,
    pub ring_lost: TlmU64,
    pub rsv0: u32,
    pub rx_pkts: TlmU64,
    pub rx_bytes: TlmU64,
    pub tx_pkts: TlmU64,
    pub tx_bytes: TlmU64,
    pub drop: [TlmU64; TLM_CTL_DROP_SLOTS],
    pub hist: [TlmU64; TLM_CTL_BUCKETS],
    pub wm: [u32; 8],
    pub rsv1: [u32; 16],
    pub ring: [TlmRingDesc; TLM_CTL_LANES],
    pub rsv2: [u32; 64],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FtHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub cap_bytes: u32,
    pub v4_off: u32,
    pub v4_buckets: u32,
    pub v4_slots: u32,
    pub v6_off: u32,
    pub v6_buckets: u32,
    pub v6_slots: u32,
    pub seed: u32,
    pub generation: u32,
    pub v4_lens: [[u8; FT_MAX_V4_LENS]; FT_DOMAINS],
    pub v4_n: [u8; FT_DOMAINS],
    pub v6_lens: [[u8; FT_MAX_V6_LENS]; FT_DOMAINS],
    pub v6_n: [u8; FT_DOMAINS],
    pub v4_pct: u8,
    pub pad0: u8,
    pub key_cur: [u8; 16],
    pub key_prev: [u8; 16],
    pub key_gen: u32,
    pub counters: [u32; FT_NCOUNTERS],
    pub reserved: [u32; 9],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FtV4Slot {
    pub net: u32,
    pub meta: u16,
    pub pad: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FtV6Slot {
    pub net: [u32; 4],
    pub meta: u16,
    pub pad: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FtCmd {
    pub magic: u32,
    pub version: u16,
    pub opcode: u16,
    pub seq: u32,
    pub status: u32,
    pub result: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub arg2: u32,
    pub addr: [u32; 4],
    pub key: [u8; 16],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct L4sPortState {
    pub magic: u32,
    pub pkts: u32,
    pub marks: u32,
    pub drops: u32,
    pub l4s_marks: u32,
    pub classic_marks: u32,
    pub qlen: u32,
    pub prob: u32,
    pub last_err: u32,
    pub rng: u32,
    pub sample_cnt: u32,
    pub log_phase: u32,
    pub win_pkts: u32,
    pub win_marks: u32,
    pub not_ect_drops: u32,
    pub last_qlen: u32,
    pub rsv: [u32; 40],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct L4sQsample {
    pub qlen: u32,
    pub prob: u32,
    pub marks: u32,
    pub drops: u32,
}

const _: () = {
    // W3 / eMLSR assertions matching npu_w3.h
    assert!(size_of::<W3Header>() == 0x40);
    assert!(size_of::<W3Hart>() == 0x40);
    assert!(size_of::<W3RingCtl>() == 0x20);
    assert!(size_of::<W3Notify>() == 0x40);
    assert!(size_of::<W3Inject>() == 0x20);
    assert!(size_of::<W3Sh>() == W3_SIZE);
    assert!(offset_of!(W3Sh, hs) == 0x40);
    assert!(offset_of!(W3Sh, ring) == 0x240);
    assert!(offset_of!(W3Sh, rec) == 0x260);
    assert!(offset_of!(W3Sh, active_mask) == 0x560);
    assert!(offset_of!(W3Sh, inject) == 0x5E0);
    assert!(size_of::<W3EmlsrEntry>() == EMLSR_SLOT_SIZE);
    assert!(size_of::<AirohaNpuEvent>() == 92);

    // TLM assertions matching npu_tlm.h
    assert!(size_of::<TlmU64>() == 8);
    assert!(size_of::<TlmRingDesc>() == 16);
    assert!(size_of::<TlmRec>() == 16);
    assert!(size_of::<TlmLane>() == 256);
    assert!(size_of::<TlmCtl>() == 0x400);
    assert!(offset_of!(TlmCtl, rx_pkts) == 0x40);
    assert!(offset_of!(TlmCtl, drop) == 0x60);
    assert!(offset_of!(TlmCtl, hist) == 0x120);
    assert!(offset_of!(TlmCtl, ring) == 0x200);

    // FastTable assertions matching npu_fasttab.c
    assert!(size_of::<FtHdr>() == 0x100);
    assert!(size_of::<FtV4Slot>() == 8);
    assert!(size_of::<FtV6Slot>() == 20);
    assert!(size_of::<FtCmd>() == 64);
    assert!(offset_of!(FtHdr, flags) == 0x06);
    assert!(offset_of!(FtHdr, v4_lens) == 0x2C);
    assert!(offset_of!(FtHdr, v4_n) == 0x44);
    assert!(offset_of!(FtHdr, v6_lens) == 0x47);
    assert!(offset_of!(FtHdr, v6_n) == 0x53);
    assert!(offset_of!(FtHdr, v4_pct) == 0x56);
    assert!(offset_of!(FtHdr, key_cur) == 0x58);
    assert!(offset_of!(FtHdr, key_prev) == 0x68);
    assert!(offset_of!(FtHdr, key_gen) == 0x78);
    assert!(offset_of!(FtHdr, counters) == 0x7C);
    assert!(offset_of!(FtHdr, reserved) == 0xDC);

    // L4S assertions matching npu_aqm.h
    assert!(size_of::<L4sPortState>() == 0x00E0);
    assert!(size_of::<L4sQsample>() == 16);
};
