//! CrossDB's embedded mode: the C ABI `c-abi/1` (DB 27, JAM-754), specified on the wiki page CrossDB-C-ABI.
//!
//! The crate builds `libcrossdb.so` / `crossdb.dll`. Its parts:
//!
//! - [`abi`]: the C structs and constants, generated from `abi/crossdb.abi` by `crossdb-abigen`, with compile-time
//!   checks of every export's signature.
//! - [`exports`]: the 29 `extern "C"` functions, the only unsafe code: they check pointers and sizes, take the
//!   connection's in-use flag, catch panics, and call the safe code below.
//! - [`handles`]: the five handle types and their state; [`queue`]: the completion queue and its engine threads.
//! - [`statement`]: preparing and running a statement: [`command`] (the built-in commands) and [`crossql`].
//! - [`batch`]: columnar result batches; [`error`]: error records; [`metrics`]: the `ffi.*` metrics.

#[rustfmt::skip]
pub mod abi;
pub mod batch;
pub mod command;
pub mod crossql;
pub mod error;
pub mod exports;
pub mod handles;
pub mod metrics;
pub mod queue;
pub mod statement;
pub mod store;
pub mod value;

/// `(major << 16) | minor`: what `crossdb_abi_version` returns.
pub const ABI_VERSION: u32 = (abi::CROSSDB_ABI_MAJOR << 16) | abi::CROSSDB_ABI_MINOR;
