//! CrossDB query: the vectorized, morsel-driven executor (DB 41, JAM-768). Layer: query.
//!
//! - [`vector`]: vectors and batches in the C ABI's layout;
//! - [`error`]: run-time errors;
//! - [`eval`]: scalar functions;
//! - [`source`]: table sources;
//! - [`cancel`]: cancel tokens and deadlines;
//! - [`grant`]: memory grants from the shared budget;
//! - [`spill`]: spill files (`exec-spill/1`);
//! - [`sched`]: workers and the morsel dispenser.
#![forbid(unsafe_code)]

pub mod agg;
pub mod cancel;
pub mod error;
pub mod eval;
pub mod grant;
pub mod jsonpath;
pub mod keys;
pub mod regex;
pub mod sched;
pub mod source;
pub mod spill;
pub mod vector;

pub use error::ExecError;
pub use vector::{Batch, BatchBuilder, ColumnMeta, Model, VECTOR_SIZE, Vector};
