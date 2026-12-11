//! The runner's own metrics (JAM-727 decisions 16, 102, 106 and 107): counters kept by `serve`, written as
//! OpenMetrics text to `<state>/metrics.om` every 5 seconds and at exit.
//!
//! OpenMetrics is a published text format ([OpenMetrics 1.0](https://github.com/prometheus/OpenMetrics/blob/main/specification/OpenMetrics.md)),
//! so this is not a new rule 14 format. Each family has a `# TYPE` and a `# HELP` line; a counter's sample carries
//! the `_total` suffix; the text ends with `# EOF`. The file is rewritten whole: a temporary file, `fsync`, then a
//! rename over the old one, so a reader sees the old text or the new text, never a mix.

use crate::api::State;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

/// Decision 106: the file's name in the state directory.
pub const FILE: &str = "metrics.om";
/// Decision 107: how often `serve` rewrites the file and reads each running instance's OOM count.
pub const INTERVAL: Duration = Duration::from_secs(5);

/// What `serve` counts since it started.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metrics {
    /// Starts whose entry began running (first starts and restarts).
    pub starts: u64,
    /// Starts refused or failed, by API error code (`artifact-missing`, `artifact-refused`, `files-missing`,
    /// `start-failed`).
    pub start_failures: Vec<(&'static str, u64)>,
    /// OOM kills seen in instances' `memory.events`.
    pub oom_kills: u64,
    /// Runs that ended.
    pub exits: u64,
    /// Seconds from a start request to its entry running, summed, and how many starts that covers.
    pub start_seconds_sum: f64,
    pub start_seconds_count: u64,
    /// Instances in each state now (starting, running, stopping, exited).
    pub instances: [u64; 4],
}

const STATES: [State; 4] = [
    State::Starting,
    State::Running,
    State::Stopping,
    State::Exited,
];

impl Metrics {
    pub fn failed(&mut self, code: &'static str) {
        match self.start_failures.iter_mut().find(|(c, _)| *c == code) {
            Some((_, n)) => *n += 1,
            None => {
                self.start_failures.push((code, 1));
                self.start_failures.sort();
            }
        }
    }

    pub fn started(&mut self, latency: Duration) {
        self.starts += 1;
        self.start_seconds_sum += latency.as_secs_f64();
        self.start_seconds_count += 1;
    }

    /// The OpenMetrics text.
    pub fn text(&self) -> String {
        let mut t = String::new();
        family(
            &mut t,
            "arch_run_starts",
            "counter",
            "Starts whose entry began running.",
        );
        let _ = writeln!(t, "arch_run_starts_total {}", self.starts);
        family(
            &mut t,
            "arch_run_start_failures",
            "counter",
            "Starts refused or failed, by run API error code.",
        );
        for (code, n) in &self.start_failures {
            let _ = writeln!(t, "arch_run_start_failures_total{{code=\"{code}\"}} {n}");
        }
        family(
            &mut t,
            "arch_run_oom_kills",
            "counter",
            "Processes the kernel's OOM killer killed in instances.",
        );
        let _ = writeln!(t, "arch_run_oom_kills_total {}", self.oom_kills);
        family(&mut t, "arch_run_exits", "counter", "Runs that ended.");
        let _ = writeln!(t, "arch_run_exits_total {}", self.exits);
        family(
            &mut t,
            "arch_run_start_seconds",
            "summary",
            "Time from a start request to its entry running.",
        );
        let _ = writeln!(t, "arch_run_start_seconds_sum {}", self.start_seconds_sum);
        let _ = writeln!(
            t,
            "arch_run_start_seconds_count {}",
            self.start_seconds_count
        );
        family(
            &mut t,
            "arch_run_instances",
            "gauge",
            "Instances in each state.",
        );
        for (s, n) in STATES.iter().zip(self.instances) {
            let _ = writeln!(t, "arch_run_instances{{state=\"{}\"}} {n}", s.as_str());
        }
        t.push_str("# EOF\n");
        t
    }
}

fn family(t: &mut String, name: &str, kind: &str, help: &str) {
    let _ = writeln!(t, "# TYPE {name} {kind}\n# HELP {name} {help}");
}

/// Writes `text` to `dir/FILE` atomically: `FILE.tmp`, `fsync`, rename.
pub fn write(dir: &Path, text: &str) -> io::Result<()> {
    let tmp = dir.join(format!("{FILE}.tmp"));
    let mut f = File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, dir.join(FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_has_every_family_and_ends_with_eof() {
        let mut m = Metrics::default();
        m.started(Duration::from_millis(250));
        m.failed("start-failed");
        m.failed("artifact-missing");
        m.failed("start-failed");
        m.instances = [0, 2, 0, 1];
        let t = m.text();
        assert!(t.ends_with("\n# EOF\n"));
        for line in [
            "# TYPE arch_run_starts counter",
            "arch_run_starts_total 1",
            "arch_run_start_failures_total{code=\"artifact-missing\"} 1",
            "arch_run_start_failures_total{code=\"start-failed\"} 2",
            "arch_run_oom_kills_total 0",
            "arch_run_exits_total 0",
            "# TYPE arch_run_start_seconds summary",
            "arch_run_start_seconds_sum 0.25",
            "arch_run_start_seconds_count 1",
            "arch_run_instances{state=\"running\"} 2",
            "arch_run_instances{state=\"exited\"} 1",
        ] {
            assert!(t.lines().any(|l| l == line), "missing {line:?} in\n{t}");
        }
        // Families are listed once each, TYPE before HELP.
        assert_eq!(t.matches("# TYPE ").count(), 6);
        assert_eq!(t.matches("# HELP ").count(), 6);
    }

    #[test]
    fn the_file_is_replaced_whole() {
        let dir = std::env::temp_dir().join(format!("arch-run-metrics-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        write(&dir, "a\n# EOF\n").unwrap();
        write(&dir, "b\n# EOF\n").unwrap();
        assert_eq!(fs::read_to_string(dir.join(FILE)).unwrap(), "b\n# EOF\n");
        assert!(!dir.join(format!("{FILE}.tmp")).exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
