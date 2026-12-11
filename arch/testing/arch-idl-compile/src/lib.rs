//! The golden Rust of `sample.cxi`, compiled as the crate `contract-sample` that arch-idlgen would generate (ARCH 7a,
//! JAM-1031; wiki ARCH-Contract-IDL-Format, "Golden files"). Its tests use every generated type.
#![forbid(unsafe_code)]

#[rustfmt::skip]
#[path = "../../../crates/arch-idl/golden/idl/v1/sample.rs"]
mod contract;

pub use contract::*;
