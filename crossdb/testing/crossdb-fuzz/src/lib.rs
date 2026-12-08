//! CrossDB testing: std-only coverage-guided fuzzing and property testing (DB 6, JAM-733). Layer: test. Never ships.
//!
//! - [`choice`]: the choice stream that property tests and typed fuzz inputs draw from.
//! - [`shrink`]: shrinks a failing choice buffer to the simplest one that still fails.
//! - [`prop`]: the property-test runner.
//! - [`coverage`]: the compiler's coverage counters (fuzz builds), software counters, and coverage features.
//! - [`mutate`]: byte and spec-driven mutation.
//! - [`schedule`]: the Entropic power schedule.
//! - [`corpus`]: the corpus in memory and on disk.
//! - [`target`]: what a fuzz target is.
//! - [`engine`]: the fuzz loop of one process.
//! - [`supervise`]: the parent and child processes, crash detection and crash shrinking.
//! - [`alloc`]: the counting allocator that caps a fuzz process's heap.
//! - [`wrapper`]: the rustc wrapper that instruments only the code under test.
//! - [`cli`]: the `crossdb-fuzz` command line.
//!
//! This library is the engine. A fuzz build instruments only the `crossdb-fuzz` binary (the targets) and the crates
//! the targets call, never this library, so the engine's own branches are not counted as coverage.

pub mod alloc;
pub mod choice;
pub mod cli;
pub mod corpus;
pub mod coverage;
pub mod engine;
pub mod mutate;
pub mod prop;
pub mod schedule;
pub mod shrink;
pub mod supervise;
pub mod target;
pub mod wrapper;

pub use choice::Choices;
pub use target::Target;
