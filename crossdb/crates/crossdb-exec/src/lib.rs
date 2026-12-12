//! CrossDB query: the vectorized, morsel-driven executor (DB 41, JAM-768). Layer: query.
//!
//! - [`vector`]: vectors and batches in the C ABI's layout;
//! - [`error`]: run-time errors;
//! - [`eval`]: scalar functions;
//! - [`source`]: table sources.
#![forbid(unsafe_code)]

pub mod error;
pub mod eval;
pub mod jsonpath;
pub mod regex;
pub mod source;
pub mod vector;

pub use error::ExecError;
pub use vector::{Batch, BatchBuilder, ColumnMeta, Model, VECTOR_SIZE, Vector};
