//! The CrossDB benchmark harness (DB 9, JAM-736). Every CrossDB benchmark suite runs on it (proof decisions 1 and
//! 22a).
//!
//! - [`clock`]: `Instant` and the CPU's counter, measured, with the faster usable one chosen.
//! - [`machine`]: the hardware fingerprint, the machine class, and the machine's state around a run.
//! - [`runner`]: suites and benchmarks, warm-up, interleaved shuffled rounds, planted slowdowns.
//! - [`stats`]: quantiles, exact order-statistic confidence intervals and the permutation test.

pub mod clock;
pub mod machine;
pub mod runner;
pub mod stats;
