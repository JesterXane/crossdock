//! The CrossDB benchmark harness (DB 9, JAM-736). Every CrossDB benchmark suite runs on it (proof decisions 1 and
//! 22a).
//!
//! - [`clock`]: `Instant` and the CPU's counter, measured, with the faster usable one chosen.
//! - [`compare`]: a run against its class's trailing baseline: the regression gate's verdicts.
//! - [`driver`]: macro benchmarks: the `Driver` trait, workloads, closed and open loops.
//! - [`machine`]: the hardware fingerprint, the machine class, and the machine's state around a run.
//! - [`results`]: a run as a result file; the format itself is the crate `crossdb-bench-format`.
//! - [`runner`]: suites and benchmarks, warm-up, interleaved shuffled rounds, planted slowdowns.
//! - [`stats`]: quantiles, exact order-statistic confidence intervals and the permutation test.
//! - [`ycsb`]: YCSB's scrambled-Zipfian key chooser, copied under the Apache License 2.0.

pub mod clock;
pub mod compare;
pub mod driver;
pub mod machine;
pub mod results;
pub mod runner;
pub mod stats;
pub mod ycsb;
