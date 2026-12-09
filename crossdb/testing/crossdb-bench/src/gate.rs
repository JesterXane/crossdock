//! The gate: CrossDB's random-read IOPS must reach `threshold` (0.80) of fio's on the same machine, file and job.
//!
//! DB 3 built the single pair ([`judge`]): one fio run, then one CrossDB run. DB 9 (JAM-736, decisions 19 and 32)
//! adds the **paired gate** the nightly runs ([`PairedGate`], [`paired_verdict`]): [`PAIRS`] pairs of fio and
//! CrossDB's closed loop (`crate::randread::RandReadDriver`) on the same file, each pair's order drawn from the
//! run's seed. Both go in the run file, fio's as the `limit` benchmark [`FIO_NAME`] and CrossDB's as
//! [`PAIRED_NAME`], bounded by it. The gate fails only when CrossDB's median IOPS is below [`THRESHOLD`] of fio's
//! **and** the exact one-sided rank-sum test (`stats::rank_sum_p`) of "CrossDB's time per read is larger than fio's
//! divided by the threshold" gives p <= 0.01 (decision 33). A permutation test on medians was tried first and
//! dropped: with 5 pairs, even full separation gave p = 0.079, so it could never fail. With 9 pairs the rank-sum
//! test's smallest p-value is 1/48,620 (C(18, 9) splits).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crossdb_bench_format::{BenchRecord, GateRecord};
use crossdb_prims::rng::Xoshiro256StarStar;
use crossdb_prims::xxhash::xxh64;

use crate::fio::{FioJob, FioResult};
use crate::harness::driver::{Driver, MacroRun, Plan, Recorder, Shape, summarize};
use crate::harness::runner::{Kind, Measured, Role};
use crate::harness::stats;
use crate::randread::{RandReadDriver, RandReadResult};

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

/// The paired gate's results, in the `randread` suite.
pub const FIO_NAME: &str = "fio 4KiB direct random read";
pub const PAIRED_NAME: &str = "4KiB direct random read paired with fio";
/// Pairs per run (decision 33).
pub const PAIRS: usize = 9;
pub const ALPHA: f64 = 0.01;

/// Runs fio's job on a file and returns its IOPS. A function so tests can stand in for fio.
pub type FioRunner = Box<dyn FnMut(&FioJob, &Path) -> io::Result<f64>>;

/// The paired gate (module documentation), as a composite benchmark of the `randread` suite.
pub struct PairedGate {
    pub driver: RandReadDriver,
    pub fio: FioRunner,
    pub pairs: usize,
    pub in_flight: usize,
    pub warmup: Duration,
    pub duration: Duration,
}

impl PairedGate {
    /// The DB 3 job (1 GiB, 32 in flight, 5 s warm-up, 30 s measured) against the fio executable `fio`.
    pub fn new(fio: PathBuf) -> PairedGate {
        PairedGate {
            driver: RandReadDriver::new(),
            fio: Box::new(move |job, file| crate::fio::run(&fio, job, file).map(|r| r.iops)),
            pairs: PAIRS,
            in_flight: 32,
            warmup: Duration::from_secs(5),
            duration: Duration::from_secs(30),
        }
    }

    fn pairs(
        &mut self,
        seed: u64,
        plant: f64,
        warmup: Duration,
        duration: Duration,
    ) -> io::Result<(Vec<f64>, Vec<f64>, bool)> {
        let workload = self.driver.workload(seed);
        let mut order = Xoshiro256StarStar::seed_from_u64(seed ^ xxh64(b"paired gate", 0));
        let (mut ours, mut fio, mut steady) = (Vec::new(), Vec::new(), true);
        for pair in 0..self.pairs {
            let fio_first = order.next_u64() & 1 == 0;
            for fio_turn in [fio_first, !fio_first] {
                if fio_turn {
                    let job = FioJob {
                        ramp: warmup,
                        runtime: duration,
                        ..FioJob::new(self.driver.size)
                    };
                    let iops = (self.fio)(&job, &self.driver.file)?;
                    if iops.is_nan() || iops <= 0.0 {
                        return Err(io::Error::other(format!("fio reported {iops} IOPS")));
                    }
                    fio.push(1e9 / iops);
                } else {
                    let plan = Plan::Closed {
                        in_flight: self.in_flight,
                        warmup,
                        duration,
                    };
                    let rec = Arc::new(Recorder::new(&plan, seed ^ pair as u64, plant));
                    self.driver.run(&workload, &plan, rec.clone())?;
                    if rec.measured() == 0 {
                        return Err(io::Error::other(
                            "CrossDB completed no read in the measured period",
                        ));
                    }
                    steady &= rec.steady();
                    ours.push(duration.as_nanos() as f64 / rec.measured() as f64);
                }
            }
        }
        Ok((ours, fio, steady))
    }
}

impl MacroRun for PairedGate {
    fn run_all(
        &mut self,
        suite: &str,
        seed: u64,
        plant: f64,
        warmup: Option<Duration>,
        duration: Option<Duration>,
    ) -> io::Result<Vec<Measured>> {
        let warmup = warmup.unwrap_or(self.warmup);
        let duration = duration.unwrap_or(self.duration);
        self.driver.setup(&self.driver.workload(seed))?;
        let result = self.pairs(seed, plant, warmup, duration);
        let torn = self.driver.teardown();
        let (ours, fio, steady) = result?;
        torn?;
        let shape = |planted| Shape {
            suite,
            elements: 1,
            bytes: self.driver.block as u64,
            warmup,
            planted,
        };
        let mut limit = summarize(&shape(0.0), FIO_NAME.into(), Kind::Throughput, fio, 1, true);
        limit.role = Role::Limit;
        let mut paired = summarize(
            &shape(plant),
            PAIRED_NAME.into(),
            Kind::Throughput,
            ours,
            1,
            steady,
        );
        paired.role = Role::Measure {
            bounded_by: Some(FIO_NAME.into()),
        };
        Ok(vec![limit, paired])
    }
}

/// The paired gate's outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct PairedVerdict {
    /// The full names of the paired benchmark and of fio's limit benchmark.
    pub name: String,
    pub limit: String,
    pub crossdb_iops: f64,
    pub fio_iops: f64,
    pub ratio: f64,
    pub threshold: f64,
    /// Set when the ratio is below the threshold: the permutation test's p-value.
    pub p_value: Option<f64>,
    pub pass: bool,
}

impl PairedVerdict {
    /// The run file's `gate` record (decision 37).
    pub fn record(&self) -> GateRecord {
        GateRecord {
            name: self.name.clone(),
            limit: self.limit.clone(),
            ratio: self.ratio,
            threshold: self.threshold,
            p_value: self.p_value,
            result: if self.pass { "pass" } else { "fail" }.to_string(),
        }
    }

    /// The rule 8 line.
    pub fn kv_line(&self) -> String {
        format!(
            "event=bench.gate name=randread crossdb_iops={:.0} fio_iops={:.0} ratio={:.3} threshold={:.2} p_value={} result={}",
            self.crossdb_iops,
            self.fio_iops,
            self.ratio,
            self.threshold,
            self.p_value
                .map_or("none".to_string(), |p| format!("{p:.4}")),
            if self.pass { "pass" } else { "fail" }
        )
    }
}

/// The paired gate's verdict from a run's benchmark records, or `None` when the run has no paired gate or either
/// side has no samples.
pub fn paired_verdict(benches: &[BenchRecord], threshold: f64) -> Option<PairedVerdict> {
    let find = |name: &str| {
        benches
            .iter()
            .find(|b| b.name.rsplit_once('/').is_some_and(|(_, n)| n == name))
            .filter(|b| !b.samples.is_empty())
    };
    let (ours, fio) = (find(PAIRED_NAME)?, find(FIO_NAME)?);
    let ours_ns = stats::median_in_place(&mut ours.samples.clone());
    let fio_ns = stats::median_in_place(&mut fio.samples.clone());
    let (crossdb_iops, fio_iops) = (1e9 / ours_ns, 1e9 / fio_ns);
    let ratio = crossdb_iops / fio_iops;
    let mut v = PairedVerdict {
        name: ours.name.clone(),
        limit: fio.name.clone(),
        crossdb_iops,
        fio_iops,
        ratio,
        threshold,
        p_value: None,
        pass: true,
    };
    if ratio < threshold {
        // At the threshold, CrossDB's time per read is fio's divided by it.
        let bound: Vec<f64> = fio.samples.iter().map(|x| x / threshold).collect();
        let p = stats::rank_sum_p(&ours.samples, &bound)?;
        v.p_value = Some(p);
        v.pass = p > ALPHA;
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::results::bench_record;

    fn paired_run(fio_iops: f64) -> Vec<BenchRecord> {
        let mut g = PairedGate::new(PathBuf::from("fio"));
        g.fio = Box::new(move |job, _| {
            assert_eq!((job.block, job.depth), (4096, 32));
            Ok(fio_iops)
        });
        g.driver.file = std::env::temp_dir().join(format!(
            "crossdb-bench-paired-{}-{fio_iops}",
            std::process::id()
        ));
        g.driver.size = 4 << 20;
        g.in_flight = 4;
        let file = g.driver.file.clone();
        let out = g
            .run_all(
                "randread",
                7,
                0.0,
                Some(Duration::from_millis(100)),
                Some(Duration::from_millis(300)),
            )
            .unwrap();
        std::fs::remove_file(file).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].role, Role::Limit);
        assert_eq!(out[0].samples.len(), PAIRS);
        assert_eq!(out[1].samples.len(), PAIRS);
        assert_eq!(
            out[1].role,
            Role::Measure {
                bounded_by: Some(FIO_NAME.into())
            }
        );
        out.iter().map(bench_record).collect()
    }

    #[test]
    #[ignore = "direct I/O on a fresh file: no read completed in 1 s on the shared GitHub Windows runner (JAM-736); the nightly runs it alone (--ignored --test-threads=1)"]
    fn the_paired_gate_passes_against_a_slow_reference_and_fails_against_a_fast_one() {
        let slow = paired_verdict(&paired_run(1.0), THRESHOLD).unwrap();
        assert!(slow.pass && slow.p_value.is_none(), "{slow:?}");
        let fast = paired_verdict(&paired_run(1e12), THRESHOLD).unwrap();
        assert!(!fast.pass, "{fast:?}");
        assert!(fast.p_value.unwrap() <= ALPHA, "{fast:?}");
        assert!(
            fast.kv_line().ends_with("result=fail"),
            "{}",
            fast.kv_line()
        );
    }

    #[test]
    fn a_shortfall_that_is_not_significant_passes() {
        // CrossDB's medians fall below 80% of fio's, but the two groups overlap: not significant at 0.01.
        let rec = |name: &str, s: Vec<f64>| BenchRecord {
            name: format!("randread/{name}"),
            samples: s,
            ..crossdb_bench_format::example_run().benches[0].clone()
        };
        let benches = vec![
            rec(FIO_NAME, vec![100.0, 101.0, 102.0, 300.0, 103.0]),
            rec(PAIRED_NAME, vec![80.0, 130.0, 131.0, 132.0, 400.0]),
        ];
        let v = paired_verdict(&benches, THRESHOLD).unwrap();
        assert!(v.ratio < THRESHOLD, "{v:?}");
        assert!(v.pass && v.p_value.unwrap() > ALPHA, "{v:?}");
        assert_eq!(paired_verdict(&benches[..1], THRESHOLD), None);
    }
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
