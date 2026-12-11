//! The golden Rust of the golden `kernel.cxi`, compiled for `arch-idl-compile` as the crate `contract-kernel` that
//! arch-idlgen would generate (ARCH 2, JAM-669; wiki ARCH-Contract-IDL-Format, "Golden files").
#![forbid(unsafe_code)]

#[rustfmt::skip]
#[path = "../../../crates/arch-idl/golden/idl/v1/kernel.rs"]
mod contract;

pub use contract::*;
