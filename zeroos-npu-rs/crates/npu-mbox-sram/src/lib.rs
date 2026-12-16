#![no_std]
#![forbid(unsafe_code)]

//! Wave 2 (Neon 2) AN7581 NPU Mailbox Hardware ISR, NDBG Diagnostic Window,
//! and Deterministic Buffer SRAM Allocator.
//!
//! Pure `#![no_std]` + `#![forbid(unsafe_code)]` with zero third-party
//! dependencies; ready for seamless integration into `zeroos-npu-rs`.

pub mod mbox_hw;
pub mod ndbg;
pub mod sram_alloc;
#[cfg(feature = "rv32-verify")]
pub mod rv32_verify;
