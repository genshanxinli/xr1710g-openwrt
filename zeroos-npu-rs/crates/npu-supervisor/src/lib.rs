#![no_std]
#![forbid(unsafe_code)]

//! AN7581 Stage N2/N3 Supervisor & Governance Core:
//! - Hart 0: W3 50ms self-heal monitor (`MIB15/16`, `.sram_priv 0x3E907800..0x3E908000`,
//!   and ABI v2 Q8 event aggregation `>= 64` events or `>= 10 ms` with v1 compat switch).
//! - Hart 6: Operator scheduler, BYPASS fault circuit breaker, TLM telemetry ring
//!   (`0x841A0000..0x841A4000`) with explicit `tlm_sample(lane, bytes)` producer path,
//!   AOT 4x32 KiB slot loader/verifier & sandbox trigger (`0x84180000..0x841A0000`),
//!   and `DP_Arena` (`0x84040000..0x84140000`) controlled reservation interface.
//!
//! 0 `unsafe`, 0 external dependencies, 0 runtime AI/inference code.

pub mod dp_arena;
pub mod operator;
pub mod tlm;
pub mod w3;
