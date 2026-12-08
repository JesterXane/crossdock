//! The DB 3 (JAM-730) visual demo, in four parts:
//!
//! 1. **Probe**: the runtime checks which completion interface the machine has (io_uring on Linux 6.1 or later,
//!    IOCP on Windows), reports it as events, and shows that forcing an interface the machine lacks is refused.
//! 2. **Random reads against fio**: one pinned core, 32 direct 4 KiB reads in flight, on each reactor the machine
//!    has, then fio's figure for the same job and the gate ratio.
//! 3. **Replay**: a seeded simulation of the shared `mixed` workload, run twice: the same trace byte for byte,
//!    equal to the committed golden trace; another seed takes another path to the same answer; a task waiting on
//!    nothing is reported as a deadlock.
//! 4. **Metrics**: the same workload on the real runtime, on several cores, and each core's counters and latency
//!    histograms.
//!
//! `digests` prints the digest of every golden workload, freshly run; CI compares the Linux and Windows output.
#![forbid(unsafe_code)]

use std::io;
use std::path::{Path, PathBuf};

use crossdb_rt::sim::workloads::{self, GOLDEN};
use crossdb_rt::trace::{self, Digest, Record};
use crossdb_rt::{MetricsSnapshot, RealRuntime, Runtime, RuntimeConfig};
use crossdb_sys::events::{Event, EventSink};

/// The committed golden traces (`crossdb-rt/golden/runtime-trace/v1`).
pub fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/crossdb-rt/golden/runtime-trace/v1")
}

/// `<golden file> <digest>` for every golden workload's binary trace and text rendering, run now. The same on every
/// OS and CPU.
pub fn digest_lines() -> Vec<String> {
    GOLDEN
        .iter()
        .flat_map(|&(name, seed, cores)| {
            let run = workloads::run_named(name, seed, cores);
            let file = workloads::golden_name(name, seed, cores);
            let text = run.trace.text().unwrap_or_default();
            [
                format!("{file} {}", run.trace.digest()),
                format!("{file}.txt {}", trace::text_digest(text.as_bytes())),
            ]
        })
        .collect()
}

/// Writes every golden workload's binary trace and text rendering, run now, into `dir` under their golden file
/// names, and returns their digest lines (as [`digest_lines`]). CI uploads each leg's files and compares them.
pub fn write_traces(dir: &Path) -> io::Result<Vec<String>> {
    std::fs::create_dir_all(dir)?;
    let mut lines = Vec::new();
    for &(name, seed, cores) in GOLDEN {
        let run = workloads::run_named(name, seed, cores);
        let file = workloads::golden_name(name, seed, cores);
        let text = run.trace.text().map_err(io::Error::other)?;
        std::fs::write(dir.join(&file), run.trace.bytes())?;
        std::fs::write(dir.join(format!("{file}.txt")), text.as_bytes())?;
        lines.push(format!("{file} {}", run.trace.digest()));
        lines.push(format!(
            "{file}.txt {}",
            trace::text_digest(text.as_bytes())
        ));
    }
    Ok(lines)
}

/// What part 3 shows for one workload run.
#[derive(Debug)]
pub struct Replay {
    pub file: String,
    pub first: Digest,
    pub second: Digest,
    pub identical: bool,
    /// The committed golden trace's digest, and whether this run equals it byte for byte.
    pub golden: Option<(Digest, bool)>,
    pub records: Vec<Record>,
    pub log: Vec<String>,
}

pub fn replay(name: &str, seed: u64, cores: usize) -> Replay {
    let first = workloads::run_named(name, seed, cores);
    let second = workloads::run_named(name, seed, cores);
    let file = workloads::golden_name(name, seed, cores);
    let golden = std::fs::read(golden_dir().join(&file))
        .ok()
        .map(|bytes| (trace::digest(&bytes), bytes == first.trace.bytes()));
    let records = first.trace.decode().map(|(_, r)| r).unwrap_or_default();
    Replay {
        file,
        first: first.trace.digest(),
        second: second.trace.digest(),
        identical: first.trace == second.trace,
        golden,
        records,
        log: first.output.ok().and_then(Result::ok).unwrap_or_default(),
    }
}

/// Part 4: the `mixed` workload on the real runtime, and its metrics.
pub fn real_mixed(
    dir: &Path,
    cores: usize,
    events: std::sync::Arc<dyn EventSink>,
) -> io::Result<(Vec<String>, MetricsSnapshot)> {
    std::fs::create_dir_all(dir)?;
    let config = RuntimeConfig {
        cores,
        events,
        ..RuntimeConfig::default()
    };
    let dir = dir.to_path_buf();
    RealRuntime::block_on(config, move |rt| async move {
        let log = workloads::mixed(rt.clone(), &dir).await?;
        Ok::<_, io::Error>((log, rt.metrics()))
    })?
}

/// Prints each event as its `key=value` line, indented and dimmed.
pub struct PrintSink;

impl EventSink for PrintSink {
    fn emit(&self, event: &Event) {
        println!("    \x1b[2m{}\x1b[0m", event.kv_line());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_sys::events::RecordingSink;
    use std::sync::Arc;

    #[test]
    fn the_digests_match_the_committed_file() {
        // The trace's own lines; the format policy's `xxh64=` lines (DB 10) are checked by `crossdb-policy formats`.
        let committed: String = std::fs::read_to_string(golden_dir().join("DIGESTS"))
            .unwrap()
            .lines()
            .filter(|l| !l.contains(" xxh64="))
            .map(|l| {
                format!(
                    "{l}
"
                )
            })
            .collect();
        let fresh: String = digest_lines().iter().map(|l| format!("{l}\n")).collect();
        assert_eq!(committed, fresh);
    }

    #[test]
    fn written_traces_equal_the_golden_files() {
        let dir = std::env::temp_dir().join("crossdb-runtime-demo-traces");
        let lines = write_traces(&dir).unwrap();
        assert_eq!(lines, digest_lines());
        for line in &lines {
            let file = line.split_once(' ').unwrap().0;
            assert_eq!(
                std::fs::read(dir.join(file)).unwrap(),
                std::fs::read(golden_dir().join(file)).unwrap(),
                "{file}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replay_is_identical_and_equals_its_golden_trace() {
        let r = replay("mixed", 7, 2);
        assert!(r.identical);
        assert_eq!(r.first, r.second);
        assert_eq!(r.golden.map(|(_, same)| same), Some(true));
        assert!(!r.records.is_empty());
        assert!(!r.log.is_empty());
        let other = replay("mixed", 9, 2);
        assert_ne!(other.first, r.first, "another seed, another schedule");
        assert_eq!(other.golden, None, "seed 9 has no golden file");
    }

    #[test]
    fn the_real_mixed_workload_reports_metrics_and_events() {
        let dir = std::env::temp_dir().join("crossdb-runtime-demo-test");
        let sink = Arc::new(RecordingSink::new());
        let (log, metrics) = real_mixed(&dir, 2, sink.clone()).unwrap();
        assert!(log.iter().any(|l| l == "cores 2 sum 10"), "{log:?}");
        assert_eq!(metrics.cores.len(), 2);
        assert!(metrics.total().io_completed > 0);
        assert!(sink.names().contains(&"runtime.reactor"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
