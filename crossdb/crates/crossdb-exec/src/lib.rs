//! CrossDB query: the vectorized, morsel-driven executor (DB 41, JAM-768). Layer: query.
//!
//! - [`vector`]: vectors and batches in the C ABI's layout;
//! - [`error`]: run-time errors;
//! - [`eval`]: scalar functions;
//! - [`source`]: table sources;
//! - [`cancel`]: cancel tokens and deadlines;
//! - [`grant`]: memory grants from the shared budget;
//! - [`spill`]: spill files (`exec-spill/1`);
//! - [`golden`]: the examples behind `exec-spill/1`'s golden files;
//! - [`sched`]: workers and the morsel dispenser;
//! - [`pipeline`]: pipelines, sinks and materialized rows;
//! - [`join`], [`hashagg`], [`sort`]: the hash join, the hash aggregation, the sort and top-N;
//! - [`mergejoin`], [`sortagg`]: the merge join and the sorted aggregation (DB 42);
//! - [`window`]: the Window operator;
//! - [`mr`]: row pattern matching (`MATCH_RECOGNIZE`);
//! - [`exec`]: lowering DB 46's plan and running it;
//! - [`progress`]: progress and statistics;
//! - [`metrics`]: the `crossql.exec.*` metrics.
#![forbid(unsafe_code)]

pub mod agg;
pub mod cancel;
pub mod dml;
pub mod error;
pub mod eval;
pub mod exec;
pub mod filter;
pub mod golden;
pub mod grant;
pub mod graph;
pub mod hashagg;
pub mod join;
pub mod jsonpath;
pub mod jsonschema;
pub mod keys;
pub mod mergejoin;
pub mod metrics;
pub mod mr;
pub mod pathkey;
pub mod pipeline;
pub mod progress;
pub mod regex;
pub mod sched;
pub mod sort;
pub mod sortagg;
pub mod source;
pub mod spill;
pub mod vector;
pub mod window;

pub use error::ExecError;
pub use vector::{Batch, BatchBuilder, ColumnMeta, Model, VECTOR_SIZE, Vector};
