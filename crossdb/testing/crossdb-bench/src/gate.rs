//! The gate: CrossDB's random-read IOPS must reach `threshold` (0.80) of fio's on the same machine, file and job.

use crate::fio::FioResult;
use crate::randread::RandReadResult;

pub const THRESHOLD: f64 = 0.80;

/// The comparison of one gate run.
#[derive(Debug, Clone)]
pub struct Verdict {
    pub crossdb_iops: f64,
    pub fio_iops: f64,
    pub ratio: f64,
    pub threshold: f64,
    pub pass: bool,
}

pub fn judge(crossdb: &RandReadResult, fio: &FioResult, threshold: f64) -> Verdict {
    let ratio = if fio.iops > 0.0 {
        crossdb.iops / fio.iops
    } else {
        0.0
    };
    Verdict {
        crossdb_iops: crossdb.iops,
        fio_iops: fio.iops,
        ratio,
        threshold,
        pass: fio.iops > 0.0 && ratio >= threshold,
    }
}

impl Verdict {
    /// One `key=value` line for logs.
    pub fn kv_line(&self) -> String {
        format!(
            "gate=randread crossdb_iops={:.0} fio_iops={:.0} ratio={:.3} threshold={:.2} result={}",
            self.crossdb_iops,
            self.fio_iops,
            self.ratio,
            self.threshold,
            if self.pass { "pass" } else { "fail" }
        )
    }

    /// A Markdown report for a CI run summary.
    pub fn markdown(&self, crossdb: &RandReadResult, fio: &FioResult) -> String {
        format!(
            "### Runtime random-read gate\n\n| | IOPS | p50 latency | p99 latency |\n| -- | --: | --: | --: |\n| CrossDB ({}{}) | {:.0} | ≤ {} µs | ≤ {} µs |\n| {} | {:.0} | | |\n\nRatio **{:.1}%** (gate: at least {:.0}%): **{}**\n",
            crossdb.reactor.label(),
            if crossdb.registered {
                ", registered buffers"
            } else {
                ""
            },
            self.crossdb_iops,
            crossdb.latency.quantile(0.5) / 1000,
            crossdb.latency.quantile(0.99) / 1000,
            fio.version,
            self.fio_iops,
            self.ratio * 100.0,
            self.threshold * 100.0,
            if self.pass { "pass" } else { "FAIL" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_rt::ReactorKind;
    use crossdb_rt::metrics::HistogramSnapshot;
    use std::time::Duration;

    fn ours(iops: f64) -> RandReadResult {
        RandReadResult {
            reactor: ReactorKind::IoUring,
            reads: iops as u64,
            elapsed: Duration::from_secs(1),
            iops,
            latency: HistogramSnapshot::default(),
            registered: true,
        }
    }

    fn fio(iops: f64) -> FioResult {
        FioResult {
            version: "fio-3.43".into(),
            iops,
            read_kib: 0,
            runtime_ms: 1000,
        }
    }

    #[test]
    fn the_gate_passes_at_eighty_percent() {
        assert!(judge(&ours(80.0), &fio(100.0), THRESHOLD).pass);
        let fail = judge(&ours(79.0), &fio(100.0), THRESHOLD);
        assert!(!fail.pass);
        assert!(fail.kv_line().ends_with("result=fail"));
        assert!(
            !judge(&ours(5.0), &fio(0.0), THRESHOLD).pass,
            "no fio figure: no pass"
        );
        let md = judge(&ours(90.0), &fio(100.0), THRESHOLD).markdown(&ours(90.0), &fio(100.0));
        assert!(md.contains("Ratio **90.0%**"), "{md}");
        assert!(md.contains("registered buffers"));
    }
}
