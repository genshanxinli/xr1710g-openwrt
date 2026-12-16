#![no_std]
#![forbid(unsafe_code)]

//! AN7581 Stage N2/N3 Tunnel Offload (Hart5/Hart7, Type 140, Bounded IP Frag),
//! FastTable 16 KiB SipHash ACL, and Hart7 TR-471 / RFC2544 Test Engine.
//!
//! 0 `unsafe`, 0 external dependencies (only `core` + workspace crates).

pub mod fasttab;
pub mod tr471;
pub mod tunnel;
