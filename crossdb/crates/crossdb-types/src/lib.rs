//! CrossDB platform: the type system (DB 23, JAM-750), standard library only.
//!
//! - [`ty`]: types, type codes, descriptors and names.
//! - [`value`]: values of every type, their canonical text and their equality.
//! - [`num`], [`time`], [`uuid`], [`document`], [`hierarchy`]: the scalar value types.
//! - [`record`]: `row-record/1`, how a row is stored.
//! - [`key`]: `row-key/1`, index keys whose bytes compare in the values' order.
//!
//! The formats are specified on the wiki page CrossDB-Storage-Format, sections "Values and types", "row-record/1"
//! and "row-key/1". Errors are typed ([`error`]); DB 23b (JAM-1024) wires them into DB 11's telemetry.
#![forbid(unsafe_code)]

pub mod docbin;
pub mod document;
pub mod error;
pub mod hierarchy;
pub mod key;
pub mod num;
mod ordint;
pub mod record;
pub mod time;
pub mod ty;
pub mod uuid;
pub mod value;
pub mod vectors;

pub use error::{DecodeError, ValueError};
/// The time zone database, at the path the wiki names (`crossdb_types::tz`).
pub use time::tz;
