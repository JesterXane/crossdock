//! The wire code generated from the rpc/v1 golden `sample.cxi`, compiled as `contract-sample-wire`; its tests run every rpc/v1 golden file through it (ARCH 7, JAM-674; decision 32). Snapshot: `tools/arch-idlgen/snapshots/wire/sample.wire.rs`.
#![forbid(unsafe_code)]

#[rustfmt::skip]
#[path = "../../../tools/arch-idlgen/snapshots/wire/sample.wire.rs"]
mod wire;

pub use wire::*;
