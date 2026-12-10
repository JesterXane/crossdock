//! The golden Rust of `sample_base.cxi`, compiled as the crate `contract-sample-base` that arch-idlgen would generate
//! (ARCH 7a, JAM-1031; wiki ARCH-Contract-IDL-Format, "Golden files").
#![forbid(unsafe_code)]

#[rustfmt::skip]
#[path = "../../../crates/arch-idl/golden/idl/v1/sample_base.rs"]
mod contract;

pub use contract::*;
