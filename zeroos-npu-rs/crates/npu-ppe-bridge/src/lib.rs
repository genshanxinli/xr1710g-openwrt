#![no_std]
#![forbid(unsafe_code)]

//! AN7581 Stage N2/N3 PPE FOE 16K, 8-Channel 4-Patch Bridge, TDMA Scheduler,
//! and Host Adaptor protocol frame state machines.
//!
//! 0 `unsafe`, 0 external dependencies (only `core` + `npu-hal-iface`),
//! 0 runtime panic paths on hot code.

pub mod bridge;
pub mod hostadpt;
pub mod ppe;
pub mod tdma;
