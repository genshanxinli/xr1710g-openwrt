#![no_std]
#![forbid(unsafe_code)]

//! Four-way single source of truth for the XR1710G / AN7581 NPU ABI:
//! - Layer 1: ZeroOS-NPU-rs firmware (RV32IMC+Zicsr+Zifencei)
//! - Layer 2: C kernel drivers (`airoha_npu.c`, `mt7996/npu.c`) via `airoha_npu_abi_gen.h`
//! - Layer 3: `airoha_npu_ctl_rust.ko` (Linux 7.4 Rust module, zero external deps)
//! - Layer 4: `xr-box` userspace tools
//!
//! Zero external crate dependencies (only `core`), `#![no_std]`, `#![forbid(unsafe_code)]`.

pub mod crc32;
pub mod ctl;
pub mod mib;
pub mod ppe;
pub mod w3;
pub mod wifi;
