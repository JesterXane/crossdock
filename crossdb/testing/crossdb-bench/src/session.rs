//! One benchmark run, end to end (DB 9, JAM-736): what `crossdb-bench run` does.
//!
//! 1. Pin the thread to one CPU (default 0, decision 27) and raise the priority (decision 6; a refusal is recorded,
//!    not fatal).
//! 2. Read the hardware fingerprint and the machine's state (decision 7).
//! 3. Measure both clocks and choose one, then run the suites ([`runner::run`]).
//! 4. Read the state again; a busy machine or a changed setting marks the run noisy (decision 26).
//! 5. Build the run file. With a results tree (a checkout of the `bench-results` branch), read the class's earlier
//!    runs and its accepts ledger, add the verdicts ([`compare`]), and write the file to
//!    `<tree>/<class>/<run-id>.txt` (decision 8).
//!
//! [`metric_lines`] gives the rule 8 lines (decision 16): one `metric=bench.result` per benchmark and one
//! `event=bench.verdict` per verdict.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossdb_bench_format::{Accepts, RunFile, RunLabels, opt_num, text};

use crate::harness::clock;
use crate::harness::compare::{self, CompareConfig};
use crate::harness::machine::{Fingerprint, MachineState};
use crate::harness::results::{RunContext, run_file};
use crate::harness::runner::{self, Config, RunResult, Suite};

/// The ledger's file name in a class directory.
pub const ACCEPTS_FILE: &str = "accepts.txt";

/// How to run (module documentation).
#[derive(Debug, Clone)]
pub struct Options {
    pub cfg: Config,
    pub cpu: usize,
    /// The busy fraction above which a run is noisy (decision 26).
    pub busy_limit: f64,
    /// How long each machine-state reading samples the CPU times.
    pub state_window: Duration,
    /// The commit and date passed in by the caller; `unix_s` is filled in by [`execute`].
    pub labels: RunLabels,
    /// The results tree to compare against and write to.
    pub results: Option<PathBuf>,
    pub compare: CompareConfig,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            cfg: Config::default(),
            cpu: 0,
            busy_limit: 0.10,
            state_window: Duration::from_millis(200),
            labels: RunLabels::default(),
            results: None,
            compare: CompareConfig::default(),
        }
    }
}

/// A finished run.
pub struct Session {
    pub run: RunResult,
    pub file: RunFile,
    /// Where the run file was written, with a results tree.
    pub path: Option<PathBuf>,
}

impl Session {
    /// Whether any benchmark regressed.
    pub fn regressed(&self) -> bool {
        self.file.verdicts.iter().any(|v| v.result == "regression")
    }

    /// Whether a gate failed (decision 37).
    pub fn gate_failed(&self) -> bool {
        self.file.gates.iter().any(|g| g.result == "fail")
    }
}

fn invalid(path: &Path, e: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {e}", path.display()),
    )
}

/// The earlier runs and the accepts ledger of one class directory. A file that doesn't parse is an error: the gate
/// never judges against a baseline it could only partly read.
pub fn load_class(dir: &Path) -> io::Result<(Vec<RunFile>, Accepts)> {
    let mut runs = Vec::new();
    let mut accepts = Accepts::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((runs, accepts)),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".txt") {
            continue;
        }
        let text = std::fs::read_to_string(&path)?;
        if name == ACCEPTS_FILE {
            accepts = Accepts::parse(&text).map_err(|e| invalid(&path, e))?;
        } else {
            runs.push(RunFile::parse(&text).map_err(|e| invalid(&path, e))?);
        }
    }
    Ok((runs, accepts))
}

/// Runs `suites` as the module documentation describes.
pub fn execute(suites: Vec<Suite>, opts: &Options) -> io::Result<Session> {
    let names: Vec<String> = suites.iter().map(|s| s.name.to_string()).collect();
    crossdb_sys::thread::pin_current_thread(opts.cpu)?;
    let priority = crossdb_sys::machine::raise_priority().map_err(|e| format!("not raised: {e}"));
    let fingerprint = Fingerprint::collect(&std::env::temp_dir());
    let mut labels = opts.labels.clone();
    labels.unix_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let before = MachineState::read(opts.cpu, opts.state_window);
    let (c, report) = clock::choose(Duration::from_millis(50));
    let run = runner::run(suites, c, report, &opts.cfg);
    let after = MachineState::read(opts.cpu, opts.state_window);
    let noisy = before.noisy(&after, opts.busy_limit);

    let ctx = RunContext {
        labels: &labels,
        fingerprint: &fingerprint,
        before: &before,
        after: &after,
        cpu: opts.cpu,
        priority,
        noisy,
        round_us: opts.cfg.round.as_micros() as u64,
        rounds: opts.cfg.rounds as u64,
        suites: names,
    };
    let mut file = run_file(&run, &ctx);
    // A paired gate's pass or fail goes in the file (decision 37), with or without a results tree.
    if let Some(v) = crate::gate::paired_verdict(&file.benches, crate::gate::THRESHOLD) {
        file.gates.push(v.record());
    }
    let mut path = None;
    if let Some(tree) = &opts.results {
        let dir = tree.join(&file.machine.class);
        let (history, accepts) = load_class(&dir)?;
        file.verdicts = compare::compare(&file, &history, &accepts, &opts.compare);
        std::fs::create_dir_all(&dir)?;
        let p = dir.join(format!("{}.txt", file.run.id));
        // `create_new`: a run ID is unique within its class; never overwrite a stored run.
        use std::io::Write;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p)?
            .write_all(file.write().as_bytes())?;
        path = Some(p);
    }
    Ok(Session { run, file, path })
}

/// The rule 8 lines of a run (module documentation).
pub fn metric_lines(file: &RunFile) -> Vec<String> {
    let class = text(&file.machine.class);
    let run = text(&file.run.id);
    let mut out = Vec::new();
    for b in &file.benches {
        out.push(format!(
            "metric=bench.result class={class} run={run} name={} kind={} role={} median_ns={} median_low={} \
             median_high={} p99_ns={} p999_ns={} ops_per_round={} steady={} planted={} refused={}",
            text(&b.name),
            b.kind,
            b.role,
            opt_num(b.median_ns),
            opt_num(b.median_low),
            opt_num(b.median_high),
            opt_num(b.p99_ns),
            opt_num(b.p999_ns),
            b.ops_per_round,
            b.steady,
            b.planted,
            b.refused.as_deref().map_or("none".to_string(), text),
        ));
    }
    for v in &file.verdicts {
        out.push(format!(
            "event=bench.verdict class={class} run={run} name={} result={} baseline_runs={} baseline_median_ns={} \
             change={} p_value={} threshold={}",
            text(&v.name),
            v.result,
            v.baseline_runs,
            opt_num(v.baseline_median_ns),
            opt_num(v.change),
            opt_num(v.p_value),
            v.threshold,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::runner::Benchmark;
    use std::hint::black_box;

    fn suite() -> Suite {
        Suite {
            name: "t",
            benchmarks: vec![Benchmark::throughput("spin", 1, 8, |n| {
                let mut x = 1u64;
                for _ in 0..n * 20 {
                    x = black_box(x.wrapping_mul(31).wrapping_add(7));
                }
                black_box(x);
            })],
        }
    }

    fn tree() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "crossdb-bench-session-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn opts(results: &Path, n: u32) -> Options {
        Options {
            cfg: Config {
                rounds: 31,
                ..Config::quick()
            },
            state_window: Duration::from_millis(20),
            // These tests run beside others: don't let a busy machine turn every verdict into `noisy`.
            busy_limit: 1.0,
            labels: RunLabels {
                commit: Some(format!("{n:040x}")),
                date: Some(format!("2026-12-{:02}T03:00:00Z", n + 1)),
                unix_s: 0,
            },
            results: Some(results.to_path_buf()),
            compare: CompareConfig {
                permutations: 999,
                ..CompareConfig::default()
            },
            ..Options::default()
        }
    }

    #[test]
    #[cfg_attr(miri, ignore)] // pins a thread and reads the OS
    fn runs_are_stored_per_class_and_judged_once_there_is_a_baseline() {
        let root = tree();
        let mut last = None;
        for n in 0..4 {
            let s = execute(vec![suite()], &opts(&root, n)).unwrap();
            let p = s.path.clone().unwrap();
            assert!(
                p.starts_with(root.join(&s.file.machine.class)),
                "{}",
                p.display()
            );
            let back = RunFile::parse(&std::fs::read_to_string(&p).unwrap()).unwrap();
            assert_eq!(back, s.file);
            let v = &s.file.verdicts[0];
            if n < 3 {
                assert_eq!(v.result, "no-baseline", "run {n}: {v:?}");
                assert_eq!(v.baseline_runs, u64::from(n));
            } else {
                assert_eq!(v.baseline_runs, 3, "{v:?}");
                assert!(v.change.is_some());
            }
            last = Some(s);
        }
        let s = last.unwrap();
        let lines = metric_lines(&s.file);
        assert!(
            lines[0].starts_with("metric=bench.result class="),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("name=t/spin"), "{}", lines[0]);
        assert!(lines[1].starts_with("event=bench.verdict "), "{}", lines[1]);
        // The same run ID twice is refused.
        let again = execute(vec![suite()], &opts(&root, 3));
        assert_eq!(
            again.err().map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_damaged_file_in_the_class_directory_is_an_error_naming_it() {
        let root = tree();
        std::fs::write(root.join("bad.txt"), "crossdb-bench-result 1\nrun x=1\n").unwrap();
        let e = load_class(&root).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("bad.txt"), "{e}");
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            load_class(&root).unwrap().0.len(),
            0,
            "a missing class directory is empty"
        );
    }
}
