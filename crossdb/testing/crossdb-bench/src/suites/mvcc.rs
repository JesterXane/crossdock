//! The MVCC version-store spike's matrix (JAM-954, decisions 12 and 14, writers amended 2026-12-09): YCSB A at
//! 100K, 1M and 10M records with 1, 2, 4 and 5 writers plus the long reader, for every design and the
//! single-version ceiling. The decision cell (10M records, 5 writers plus the reader) gets 20 runs of 60 s; every
//! other cell gets 8 runs of 30 s. The decision cell also runs without the long reader (8 runs of 30 s; user
//! decision 2026-12-09). Each run warms up for at least 5 s, until DB 9's steady-state rule holds.
//!
//! The rival products ([`crate::mvcc_rivals`]) run at the decision cell and its no-reader twin in the full matrix, and
//! at every 1M cell of the nightly (user decision Q5, 2026-12-09).

use std::time::Duration;

use crate::harness::runner::{Benchmark, Suite};
use crate::mvcc::{Cell, Design};

pub const RECORDS: [u64; 3] = [100_000, 1_000_000, 10_000_000];
pub const WRITERS: [usize; 4] = [1, 2, 4, 5];
/// The cell the decision is judged at.
pub const DECISION: (u64, usize) = (10_000_000, 5);
const WARMUP: Duration = Duration::from_secs(5);

/// Every design of one cell, the ceiling first, then the rivals when `rivals` is set.
fn cells(
    records: u64,
    writers: usize,
    long_reader: bool,
    runs: usize,
    duration: Duration,
    rivals: bool,
) -> Vec<Cell> {
    let rival_designs: &[Design] = if rivals { &Design::RIVALS } else { &[] };
    [Design::Single]
        .into_iter()
        .chain(Design::CANDIDATES)
        .chain(rival_designs.iter().copied())
        .map(|design| Cell {
            design,
            records,
            writers,
            long_reader,
            runs,
            warmup: WARMUP,
            duration,
        })
        .collect()
}

/// The full matrix.
pub fn matrix() -> Vec<Cell> {
    let mut out = Vec::new();
    for records in RECORDS {
        for writers in WRITERS {
            let decision = (records, writers) == DECISION;
            let (runs, secs) = if decision { (20, 60) } else { (8, 30) };
            out.extend(cells(
                records,
                writers,
                true,
                runs,
                Duration::from_secs(secs),
                decision,
            ));
        }
    }
    out.extend(cells(
        DECISION.0,
        DECISION.1,
        false,
        8,
        Duration::from_secs(30),
        true,
    ));
    out
}

/// The nightly's share (user decision 2026-12-09, decision 12): 1M records, every writer count the runner's P-cores
/// allow (cells that need more are refused), every design, the ceiling and the four rivals, 3 runs of 10 s after a
/// 5 s minimum warm-up; the limits and the full matrix run only on demand ([`suite`]).
pub fn nightly() -> Suite {
    let mut cells = Vec::new();
    for writers in WRITERS {
        cells.extend(self::cells(
            1_000_000,
            writers,
            true,
            3,
            Duration::from_secs(10),
            true,
        ));
    }
    Suite {
        name: "mvcc-nightly",
        benchmarks: cells
            .into_iter()
            .map(|c| Benchmark::composite(c.name(), 1, 0, c))
            .collect(),
    }
}

/// The full spike: every limit and the whole matrix, about 9 hours. On demand only (`--suite mvcc`).
pub fn suite() -> Suite {
    Suite {
        name: "mvcc",
        benchmarks: crate::mvcc_limits::all()
            .into_iter()
            .chain(
                matrix()
                    .into_iter()
                    .map(|c| Benchmark::composite(c.name(), 1, 0, c)),
            )
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_full_matrix_runs_only_when_named() {
        let default: Vec<_> = crate::suites::all().into_iter().map(|(n, _)| n).collect();
        assert!(default.contains(&"mvcc-nightly"));
        assert!(
            !default.contains(&"mvcc"),
            "the 9-hour matrix must not run nightly"
        );
        let picked = crate::suites::select(&["mvcc".to_string()]).unwrap();
        assert_eq!(picked[0].name, "mvcc");
        assert_eq!(nightly().benchmarks.len(), WRITERS.len() * 10);
    }

    #[test]
    fn the_matrix_has_every_cell_and_design() {
        let m = matrix();
        // 12 cells with the reader, plus the decision cell without it; 6 designs each (5 plus the ceiling), and the
        // 4 rivals at the decision cell and its no-reader twin only.
        assert_eq!(m.len(), 13 * 6 + 2 * 4);
        assert!(
            m.iter()
                .filter(|c| c.design.is_rival())
                .all(|c| (c.records, c.writers) == DECISION)
        );
        let decision: Vec<_> = m
            .iter()
            .filter(|c| (c.records, c.writers) == DECISION && c.long_reader)
            .collect();
        assert!(
            decision
                .iter()
                .all(|c| c.runs == 20 && c.duration == Duration::from_secs(60))
        );
        let mut names: Vec<_> = m.iter().map(Cell::name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), m.len(), "names are unique");
    }
}
