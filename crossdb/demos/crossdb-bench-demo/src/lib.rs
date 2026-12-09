//! The DB 9 visual demo (JAM-736, proof decision 20), as a library so its parts are tested.
//!
//! 1. [`machine`]: the fingerprint, the machine class it hashes to, and what each clock costs to read.
//! 2. [`run`] twice, then [`agreement`]: every benchmark's median in the second run against the first.
//! 3. Two more runs make the baseline (3 runs are needed), then a run with a planted slowdown ([`PLANTED`],
//!    [`PLANT`]) is judged against it: [`tally`] counts the verdicts.
//! 4. The results tree is left for TermRecord's `chart history` (`main` prints the command).
#![forbid(unsafe_code)]

use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossdb_bench::harness::clock::{self, ClockReport};
use crossdb_bench::harness::machine::Fingerprint;
use crossdb_bench::harness::runner::Config;
use crossdb_bench::session::{self, Options, Session};
use crossdb_bench_format::RunFile;

/// The suite the demo runs (approved by the user, 2026-12-09).
pub const SUITE: &str = "format";
/// The benchmark the slowdown is planted in.
pub const PLANTED: &str = "format/check + match [hw, 4KiB]";
/// The planted slowdown: 10% (decision 17).
pub const PLANT: f64 = 0.10;
/// The agreement the demo shows between two runs: 2% (the ticket's target).
pub const AGREEMENT: f64 = 0.02;

/// Part 1.
pub fn machine() -> (Fingerprint, ClockReport) {
    let fingerprint = Fingerprint::collect(&std::env::temp_dir());
    let (_, report) = clock::choose(Duration::from_millis(50));
    (fingerprint, report)
}

fn unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One run of [`SUITE`] into `results`, with `plant` as the planted fraction of [`PLANTED`] (0 for none). A run's
/// ID is `local-<unix seconds>`, so a run that would start in the same second as `after` waits for the next one.
pub fn run(results: &Path, cfg: &Config, plant: f64, after: Option<u64>) -> io::Result<Session> {
    if let Some(t) = after {
        while unix_s() <= t {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let mut cfg = cfg.clone();
    if plant > 0.0 {
        cfg.plant.insert(PLANTED.to_string(), plant);
    }
    let opts = Options {
        cfg,
        results: Some(results.to_path_buf()),
        ..Options::default()
    };
    let suites = crossdb_bench::suites::select(&[SUITE.to_string()]).map_err(io::Error::other)?;
    session::execute(suites, &opts)
}

/// One benchmark's medians in two runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Agreement {
    pub name: String,
    pub first_ns: f64,
    pub second_ns: f64,
}

impl Agreement {
    /// The relative difference, against the first run.
    pub fn change(&self) -> f64 {
        (self.second_ns - self.first_ns) / self.first_ns
    }
}

/// Part 2: every benchmark measured in both runs, in the first run's order.
pub fn agreement(first: &RunFile, second: &RunFile) -> Vec<Agreement> {
    first
        .benches
        .iter()
        .filter_map(|a| {
            let b = second.bench(&a.name)?;
            Some(Agreement {
                name: a.name.clone(),
                first_ns: a.median_ns?,
                second_ns: b.median_ns?,
            })
        })
        .collect()
}

/// Part 3: how many benchmarks got each verdict, in first-seen order.
pub fn tally(file: &RunFile) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for v in &file.verdicts {
        match out.iter_mut().find(|(r, _)| *r == v.result) {
            Some((_, n)) => *n += 1,
            None => out.push((v.result.clone(), 1)),
        }
    }
    out
}
