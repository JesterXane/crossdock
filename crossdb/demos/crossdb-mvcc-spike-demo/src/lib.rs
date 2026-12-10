//! The JAM-954 visual demo (`crossdb-mvcc-spike-demo`, proof decisions 15 and D1 to D3).
//!
//! - **Part 1** ([`live`]) runs the spike's designs live, in turn, on the same P-cores: 100K records, 2 writers
//!   plus the long reader, 20 s each, one line per second, then a side-by-side table.
//! - **Part 2** reads the overnight run: its `bench-result/1` file (`--run`) and the job log (`--log`), whose
//!   `bench: group=mvcc` lines hold what the result format cannot: peak version-store bytes and aborts. It prints,
//!   per cell, every design's throughput with its 99% interval, the old-snapshot read p99, peak bytes and aborts,
//!   then the rule 18 verdict at the decision cell, and writes the peak bytes as a TSV for TermRecord's
//!   `chart values`.
//!
//! The rest of this module is the part 2 logic, kept apart from the printing so it can be tested on the fixture files in
//! `tests/fixtures/` (invented numbers, labelled as such).
#![forbid(unsafe_code)]

pub mod live;

use crossdb_bench::mvcc::Design;
use crossdb_bench_format::{BenchRecord, RunFile};

/// The cell where the rule 18 decision is judged (amendment A1): 10M records, 5 writers plus the long reader.
pub const DECISION_GROUP: &str = "YCSB-A 10M 5w+reader";

/// The rule 18 margin: a candidate must be at least 10% faster on the primary metric.
pub const MARGIN: f64 = 0.10;

/// The suffix of an old-snapshot read latency result's name.
const OLD_READ: &str = " old-snapshot read";

/// One `bench: group=mvcc` line of the job log.
#[derive(Debug, Clone, PartialEq)]
pub struct LogLine {
    /// The result's name without its suite, as the log prints it: `YCSB-A 10M 5w+reader hyper-steam`.
    pub name: String,
    pub run: u64,
    pub committed: Option<u64>,
    pub aborts: Option<u64>,
    /// `None` for `not-measured` (the rivals).
    pub peak_bytes: Option<u64>,
    /// Set when the run passed the memory cap and stopped.
    pub capped_after_s: Option<f64>,
}

/// The `bench: group=mvcc` lines of a log, wherever they start on the line (GitHub prefixes a timestamp). Other
/// lines are skipped; a malformed mvcc line is an error naming its line number.
pub fn parse_log(text: &str) -> Result<Vec<LogLine>, String> {
    const START: &str = "bench: group=mvcc ";
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let Some(at) = line.find(START) else { continue };
        let rest = &line[at + START.len()..];
        let bad = |what: &str| format!("log line {}: {what}: {line}", i + 1);
        let rest = rest.strip_prefix("name=\"").ok_or_else(|| bad("no name"))?;
        let close = rest.find('"').ok_or_else(|| bad("unterminated name"))?;
        let mut l = LogLine {
            name: rest[..close].to_string(),
            run: 0,
            committed: None,
            aborts: None,
            peak_bytes: None,
            capped_after_s: None,
        };
        let mut saw_run = false;
        for kv in rest[close + 1..].split_whitespace() {
            let (k, v) = kv
                .split_once('=')
                .ok_or_else(|| bad("expected key=value"))?;
            let int = || {
                v.parse::<u64>()
                    .map_err(|_| bad(&format!("{k} is not a whole number")))
            };
            match k {
                "run" => {
                    l.run = int()?;
                    saw_run = true;
                }
                "committed" => l.committed = Some(int()?),
                "aborts" => l.aborts = Some(int()?),
                "peak_version_bytes" if v == "not-measured" => l.peak_bytes = None,
                "peak_version_bytes" => l.peak_bytes = Some(int()?),
                "capped_after_s" => {
                    l.capped_after_s = Some(
                        v.parse()
                            .map_err(|_| bad("capped_after_s is not a number"))?,
                    )
                }
                _ => return Err(bad(&format!("unknown key {k}"))),
            }
        }
        if !saw_run {
            return Err(bad("no run"));
        }
        out.push(l);
    }
    Ok(out)
}

/// A throughput in committed transactions per second, with its 99% interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tps {
    pub median: f64,
    pub low: f64,
    pub high: f64,
}

impl Tps {
    /// From a throughput result, which records nanoseconds per committed transaction: the interval's ends swap.
    fn of(b: &BenchRecord) -> Option<Tps> {
        let (m, lo, hi) = (b.median_ns?, b.median_low?, b.median_high?);
        Some(Tps {
            median: 1e9 / m,
            low: 1e9 / hi,
            high: 1e9 / lo,
        })
    }
}

/// One design in one cell.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// `YCSB-A 10M 5w+reader`.
    pub group: String,
    /// The design's label, as [`Design::label`].
    pub design: String,
    pub tps: Option<Tps>,
    pub old_read_p99_ns: Option<f64>,
    /// The largest over the cell's runs; `None` when no log line has it (or the design is a rival).
    pub peak_bytes: Option<u64>,
    /// Summed over the cell's runs.
    pub aborts: Option<u64>,
    pub refused: Option<String>,
    /// The single-version ceiling, a limit rather than a design.
    pub limit: bool,
}

/// Splits `suite/YCSB-A 10M 5w+reader hyper-steam` into the group and the design.
fn split(name: &str) -> Option<(&str, &str)> {
    let name = name.split_once('/').map_or(name, |(_, n)| n);
    if !name.starts_with("YCSB-A ") {
        return None;
    }
    let mut cut = 0;
    for _ in 0..3 {
        cut += name[cut..].find(' ').map(|i| i + 1)?;
    }
    Some((name[..cut - 1].trim_end(), &name[cut..]))
}

/// Every throughput result of the run as a row, in the run's order, with its old-snapshot read p99 and the log's
/// peak bytes and aborts.
pub fn rows(run: &RunFile, log: &[LogLine]) -> Vec<Row> {
    let mut out = Vec::new();
    for b in &run.benches {
        if b.kind != "throughput" {
            continue;
        }
        let Some((group, design)) = split(&b.name) else {
            continue;
        };
        let log_name = format!("{group} {design}");
        let mine: Vec<_> = log.iter().filter(|l| l.name == log_name).collect();
        let read = run
            .benches
            .iter()
            .find(|r| r.kind == "latency" && r.name == format!("{}{OLD_READ}", b.name));
        out.push(Row {
            group: group.to_string(),
            design: design.to_string(),
            tps: Tps::of(b),
            old_read_p99_ns: read.and_then(|r| r.p99_ns),
            peak_bytes: mine.iter().filter_map(|l| l.peak_bytes).max(),
            aborts: mine.iter().filter_map(|l| l.aborts).reduce(|a, b| a + b),
            refused: b.refused.clone(),
            limit: b.role == "limit",
        });
    }
    out
}

/// The groups of the rows, in order of first appearance.
pub fn groups(rows: &[Row]) -> Vec<String> {
    let mut g: Vec<String> = Vec::new();
    for r in rows {
        if !g.contains(&r.group) {
            g.push(r.group.clone());
        }
    }
    g
}

/// The rule 18 verdict for one candidate.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// At least 10% faster than the proven design, and the 99% intervals do not overlap.
    Recommended { gain: f64 },
    /// Measured, but one of the two conditions fails; `why` says which.
    NotRecommended { gain: f64, why: String },
    /// The candidate has no throughput in this cell (refused or absent).
    NotMeasured { why: String },
}

/// Rule 18 at `group`: each candidate against the proven design. `Err` when the proven design has no throughput
/// there, so nothing can be judged.
pub fn rule18(rows: &[Row], group: &str) -> Result<Vec<(Design, Verdict)>, String> {
    let find = |d: Design| {
        rows.iter()
            .find(|r| r.group == group && r.design == d.label())
    };
    let proven = find(Design::Proven)
        .and_then(|r| r.tps)
        .ok_or_else(|| format!("the proven design has no throughput in {group}"))?;
    let mut out = Vec::new();
    for d in [Design::CopyOnPin, Design::InRow, Design::Arrays] {
        let v = match find(d) {
            None => Verdict::NotMeasured {
                why: "not in this run".to_string(),
            },
            Some(Row {
                tps: None, refused, ..
            }) => Verdict::NotMeasured {
                why: refused
                    .clone()
                    .unwrap_or_else(|| "no throughput".to_string()),
            },
            Some(Row { tps: Some(t), .. }) => {
                let gain = t.median / proven.median - 1.0;
                let separated = t.low > proven.high;
                match (gain >= MARGIN, separated) {
                    (true, true) => Verdict::Recommended { gain },
                    (false, true) => Verdict::NotRecommended {
                        gain,
                        why: format!("below the {:.0}% margin", MARGIN * 100.0),
                    },
                    (true, false) => Verdict::NotRecommended {
                        gain,
                        why: "the 99% intervals overlap".to_string(),
                    },
                    (false, false) => Verdict::NotRecommended {
                        gain,
                        why: format!(
                            "below the {:.0}% margin, and the 99% intervals overlap",
                            MARGIN * 100.0
                        ),
                    },
                }
            }
        };
        out.push((d, v));
    }
    Ok(out)
}

/// The peak version-store bytes of one group as TermRecord's `chart values` input: `label<TAB>value`, `-` when
/// not measured. The single-version ceiling keeps no versions and is left out.
pub fn peak_tsv(rows: &[Row], group: &str) -> String {
    let mut s = format!("# peak version-store bytes, {group}\n");
    for r in rows.iter().filter(|r| r.group == group && !r.limit) {
        match r.peak_bytes {
            Some(b) => s.push_str(&format!("{}\t{b}\n", r.design)),
            None => s.push_str(&format!("{}\t-\n", r.design)),
        }
    }
    s
}

/// `1.23 M`, `456 K`: a rate with 3 significant digits.
pub fn rate(x: f64) -> String {
    let (v, unit) = match x {
        x if x >= 1e6 => (x / 1e6, " M"),
        x if x >= 1e3 => (x / 1e3, " K"),
        x => (x, ""),
    };
    format!("{}{unit}", digits(v))
}

/// Bytes in decimal multiples, as TermRecord's `chart values --unit bytes` prints them.
pub fn bytes(b: u64) -> String {
    let x = b as f64;
    match x {
        x if x >= 1e12 => format!("{} TB", digits(x / 1e12)),
        x if x >= 1e9 => format!("{} GB", digits(x / 1e9)),
        x if x >= 1e6 => format!("{} MB", digits(x / 1e6)),
        x if x >= 1e3 => format!("{} kB", digits(x / 1e3)),
        _ => format!("{b} B"),
    }
}

/// A duration in nanoseconds with 3 significant digits: `900 ns`, `60.0 µs`, `1.20 ms`.
pub fn duration(ns: f64) -> String {
    match ns {
        ns if ns >= 1e6 => format!("{} ms", digits(ns / 1e6)),
        ns if ns >= 1e3 => format!("{} µs", digits(ns / 1e3)),
        ns => format!("{} ns", digits(ns)),
    }
}

fn digits(v: f64) -> String {
    match v {
        v if v >= 100.0 => format!("{v:.0}"),
        v if v >= 10.0 => format!("{v:.1}"),
        v => format!("{v:.2}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_into_group_and_design() {
        assert_eq!(
            split("mvcc/YCSB-A 10M 5w+reader single-version ceiling"),
            Some(("YCSB-A 10M 5w+reader", "single-version ceiling"))
        );
        assert_eq!(
            split("YCSB-A 1M 2w hyper-steam"),
            Some(("YCSB-A 1M 2w", "hyper-steam"))
        );
        assert_eq!(split("prims/crc32c 4KiB"), None);
    }

    #[test]
    fn units_have_three_significant_digits() {
        assert_eq!(rate(1_234_567.0), "1.23 M");
        assert_eq!(rate(45_600.0), "45.6 K");
        assert_eq!(bytes(32_000_000_123), "32.0 GB");
        assert_eq!(bytes(830_500), "830 kB");
        assert_eq!(bytes(512), "512 B");
        assert_eq!(duration(900.0), "900 ns");
        assert_eq!(duration(60_000.0), "60.0 µs");
    }

    #[test]
    fn a_malformed_mvcc_line_names_its_line() {
        let e = parse_log("x\nbench: group=mvcc name=\"a\" committed=1\n").unwrap_err();
        assert!(e.starts_with("log line 2: no run"), "{e}");
        let e = parse_log("bench: group=mvcc name=\"a\" run=0 aborts=lots\n").unwrap_err();
        assert!(e.contains("aborts is not a whole number"), "{e}");
    }
}
