//! AN7581 Compact 24 KiB STA-QLimit / AQM (`type 41`) and L4S ECN engine.
//!
//! Strictly `#![no_std]`, `#![forbid(unsafe_code)]`, zero external dependencies,
//! and zero per-frame multiply/divide instructions.

#![no_std]
#![forbid(unsafe_code)]

pub mod ecn;
pub mod l4s;
pub mod mib;
pub mod sta_q;

pub use ecn::{classify_ecn, try_mark_ce, EcnCodepoint, EcnResult};
pub use l4s::{
    L4sAction, L4sEngine, L4sPortStats, L4sQSample, L4S_PASS_BUDGET, L4S_PORT_COUNT,
    L4S_PORT_STATE_SIZE, L4S_QSTATE_OFF, L4S_SAMPLE_PERIOD, L4S_STATE_BASE, L4S_STATE_MAGIC,
    L4S_STATE_PHYS, L4S_STATE_SIZE,
};
pub use mib::{
    aqm_flags, aqm_pi2_step, aqm_rand16, parse_aqm_ctl, read_aqm_ctl, AqmCtl, AQM_MAGIC,
    NPU_MIB_AQM,
};
pub use sta_q::{
    StaQCfg, StaQDecision, StaQEngine, StaQMode, STA_Q41_AQM_OFF, STA_Q41_DONE_OFF,
    STA_Q41_PROBE_OFF, STA_Q41_SENT_OFF, STA_Q41_TOTAL_SIZE, STA_Q_NONE, STA_Q_PROBE_LOST,
    STA_Q_STAS, STA_Q_TICK_SHIFT, STA_Q_TOKENS, TX_BUF_STATE_MASK, TX_BUF_WCID_INVALID,
    TX_BUF_WCID_MASK, TX_BUF_WCID_SHIFT,
};
