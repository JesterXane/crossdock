//! The runner (DB 9, JAM-736; proof decisions 2, 4, 5, 6 and 17).
//!
//! A [`Suite`] is a list of [`Benchmark`]s. Each benchmark is one of two kinds (decision 2):
//!
//! - [`Kind::Throughput`]: the body takes an iteration count and runs that many operations. The runner calibrates
//!   the count so one *round* lasts about [`Config::round`], and each sample is that round's time divided by the
//!   count: nanoseconds per operation, averaged over the round. Its median and p99 are over round means.
//! - [`Kind::Latency`]: the body runs one operation, timed alone. Each sample is one operation. The runner refuses
//!   a latency benchmark whose operation is shorter than [`Config::latency_floor_factor`] times the larger of the
//!   clock's read cost and resolution, since the clock would dominate it.
//!
//! How a suite runs:
//!
//! 1. **Warm-up** (decision 5), per benchmark: rounds until the last [`Config::steady_rounds`] round means lie
//!    within [`Config::steady_tolerance`] of their median, for at least [`Config::warmup_min`] and at most
//!    [`Config::warmup_max`]. Hitting the cap marks the result *not steady*. The warm-up also calibrates the
//!    iteration count.
//! 2. **Rounds** (decision 6): every round runs every benchmark once, in an order shuffled with a seeded generator
//!    (the seed is recorded), so no benchmark always follows the same neighbour and slow drift spreads over all.
//! 3. **Overhead**: the cost of timing nothing (two consecutive clock reads, median) is subtracted from every timed
//!    batch or operation.
//! 4. **Statistics** ([`super::stats`], decision 4): median and p99 with exact 99% intervals; an interval the
//!    sample count can't support is `None`.
//!
//! **Planted slowdowns** (decision 17): [`Config::plant`] names benchmarks and percentages. For a planted benchmark
//! the runner spins, inside the timed region, for that percentage of the operation's warm-up median after each
//! batch or operation, so the benchmark really runs that much slower.

use std::collections::BTreeMap;
use std::time::Duration;

use crossdb_prims::rng::Xoshiro256StarStar;

use crate::harness::clock::{Clock, ClockReport};
use crate::harness::driver::{MacroBenchmark, MacroRun};
use crate::harness::stats::{self, Interval};

/// What one sample of a benchmark measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Throughput,
    Latency,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Throughput => "throughput",
            Kind::Latency => "latency",
        }
    }
}

/// A benchmark's place relative to the hardware limits (rule 17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// An ordinary benchmark; `bounded_by` names the limit benchmark of the same suite that bounds it, if any.
    Measure { bounded_by: Option<String> },
    /// A measurement of a hardware limit.
    Limit,
}

enum Body {
    Batch(Box<dyn FnMut(u64)>),
    Single(Box<dyn FnMut()>),
    Macro(Box<dyn MacroRun>),
}

/// One thing to measure.
pub struct Benchmark {
    pub name: String,
    pub kind: Kind,
    /// Elements and bytes one operation processes, for rates (0 when not meaningful).
    pub elements: u64,
    pub bytes: u64,
    pub role: Role,
    body: Body,
}

impl Benchmark {
    /// A throughput benchmark: `body(n)` runs `n` operations.
    pub fn throughput(
        name: impl Into<String>,
        elements: u64,
        bytes: u64,
        body: impl FnMut(u64) + 'static,
    ) -> Benchmark {
        Benchmark {
            name: name.into(),
            kind: Kind::Throughput,
            elements,
            bytes,
            role: Role::Measure { bounded_by: None },
            body: Body::Batch(Box::new(body)),
        }
    }

    /// A latency benchmark: `body()` runs one operation, timed alone.
    pub fn latency(
        name: impl Into<String>,
        elements: u64,
        bytes: u64,
        body: impl FnMut() + 'static,
    ) -> Benchmark {
        Benchmark {
            name: name.into(),
            kind: Kind::Latency,
            elements,
            bytes,
            role: Role::Measure { bounded_by: None },
            body: Body::Single(Box::new(body)),
        }
    }

    /// A macro benchmark (`harness::driver`): run after the suites' rounds, once, as a closed loop and open loops;
    /// each phase is its own result, named `<name> closed`, `<name> open 50%`, ....
    pub fn macro_bench(m: MacroBenchmark) -> Benchmark {
        Benchmark {
            name: m.name.clone(),
            kind: Kind::Throughput,
            elements: m.elements,
            bytes: m.bytes,
            role: Role::Measure { bounded_by: None },
            body: Body::Macro(Box::new(m)),
        }
    }

    /// A composite benchmark (`harness::driver::MacroRun`), run like a macro benchmark; it names its own results.
    pub fn composite(
        name: impl Into<String>,
        elements: u64,
        bytes: u64,
        r: impl MacroRun + 'static,
    ) -> Benchmark {
        Benchmark {
            name: name.into(),
            kind: Kind::Throughput,
            elements,
            bytes,
            role: Role::Measure { bounded_by: None },
            body: Body::Macro(Box::new(r)),
        }
    }

    fn is_macro(&self) -> bool {
        matches!(self.body, Body::Macro(_))
    }

    /// Declares that the limit benchmark `limit` (in the same suite) bounds this one.
    pub fn bounded_by(mut self, limit: impl Into<String>) -> Benchmark {
        self.role = Role::Measure {
            bounded_by: Some(limit.into()),
        };
        self
    }

    /// Marks this benchmark as the measurement of a hardware limit.
    pub fn as_limit(mut self) -> Benchmark {
        self.role = Role::Limit;
        self
    }
}

/// A named group of benchmarks that run interleaved.
pub struct Suite {
    pub name: &'static str,
    pub benchmarks: Vec<Benchmark>,
}

/// How long and how carefully to measure.
#[derive(Debug, Clone)]
pub struct Config {
    /// Target length of one round of one benchmark.
    pub round: Duration,
    /// Rounds per benchmark. 528 gives p99 a valid 99% interval for throughput benchmarks ([`stats::min_samples`]).
    pub rounds: usize,
    pub warmup_min: Duration,
    pub warmup_max: Duration,
    pub steady_rounds: usize,
    pub steady_tolerance: f64,
    /// Latency benchmarks: the most operations timed per round.
    pub latency_ops_per_round: u64,
    /// Latency benchmarks: refused below this many times the clock's read cost or resolution, whichever is larger.
    pub latency_floor_factor: f64,
    /// Seed of the round-order shuffle.
    pub seed: u64,
    /// Planted slowdowns: full benchmark name (`suite/name`) to a fraction (0.10 for 10%).
    pub plant: BTreeMap<String, f64>,
    /// Macro benchmarks: when set, replace each one's own warm-up and measured duration (for `--quick`).
    pub macro_warmup: Option<Duration>,
    pub macro_duration: Option<Duration>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            round: Duration::from_millis(1),
            rounds: 528,
            warmup_min: Duration::from_millis(200),
            warmup_max: Duration::from_secs(5),
            steady_rounds: 5,
            steady_tolerance: 0.02,
            latency_ops_per_round: 64,
            latency_floor_factor: 10.0,
            seed: 0x00DB_0009,
            plant: BTreeMap::new(),
            macro_warmup: None,
            macro_duration: None,
        }
    }
}

impl Config {
    /// A short configuration for tests and `--quick` runs: 31 rounds (the median still has a 99% interval).
    pub fn quick() -> Config {
        Config {
            round: Duration::from_micros(500),
            rounds: 31,
            warmup_min: Duration::from_millis(20),
            warmup_max: Duration::from_millis(500),
            macro_warmup: Some(Duration::from_millis(200)),
            macro_duration: Some(Duration::from_secs(1)),
            ..Config::default()
        }
    }
}

/// The measured result of one benchmark.
#[derive(Debug, Clone)]
pub struct Measured {
    pub suite: String,
    pub name: String,
    pub kind: Kind,
    pub elements: u64,
    pub bytes: u64,
    pub role: Role,
    /// Nanoseconds per operation: per round (throughput) or per operation (latency), in the order taken.
    pub samples: Vec<f64>,
    pub median_ns: f64,
    pub p99_ns: f64,
    pub median_interval: Option<Interval>,
    pub p99_interval: Option<Interval>,
    /// Latency benchmarks only: p99.9.
    pub p999_ns: Option<f64>,
    /// Operations per throughput round, or operations timed per latency round.
    pub ops_per_round: u64,
    pub warmup: Duration,
    pub steady: bool,
    /// The fraction planted, or 0.
    pub planted: f64,
    /// Why the benchmark was not measured (a latency benchmark below the floor).
    pub refused: Option<String>,
}

impl Measured {
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.suite, self.name)
    }
}

/// The result of running suites: the clock used, the seed, and every benchmark's result.
#[derive(Debug, Clone)]
pub struct RunResult {
    pub clock: ClockReport,
    pub overhead_ns: f64,
    pub seed: u64,
    pub results: Vec<Measured>,
}

struct State {
    bench: Benchmark,
    full: String,
    suite: String,
    reps: u64,
    op_ns: f64,
    plant_ns: f64,
    warmup: Duration,
    steady: bool,
    samples: Vec<f64>,
    refused: Option<String>,
}

/// Busy-waits for `ns` nanoseconds on `clock`.
#[inline(always)]
fn spin(clock: &Clock, ns: f64) {
    if ns <= 0.0 {
        return;
    }
    let start = clock.now();
    while clock.nanos(start, clock.now()) < ns {
        std::hint::spin_loop();
    }
}

/// One timed round of `s`: returns nanoseconds per operation for each sample taken.
fn round(clock: &Clock, overhead_ns: f64, s: &mut State, out: &mut Vec<f64>) {
    match &mut s.bench.body {
        Body::Batch(f) => {
            let reps = s.reps;
            let t0 = clock.now();
            f(reps);
            spin(clock, s.plant_ns * reps as f64);
            let t1 = clock.now();
            out.push(((clock.nanos(t0, t1) - overhead_ns) / reps as f64).max(0.0));
        }
        Body::Macro(_) => {}
        Body::Single(f) => {
            for _ in 0..s.reps {
                let t0 = clock.now();
                f();
                spin(clock, s.plant_ns);
                let t1 = clock.now();
                out.push((clock.nanos(t0, t1) - overhead_ns).max(0.0));
            }
        }
    }
}

/// Calibrates the iteration count, then warms up until steady (module documentation).
fn warm_up(clock: &Clock, overhead_ns: f64, cfg: &Config, s: &mut State) {
    let start = clock.now();
    let round_ns = cfg.round.as_nanos() as f64;
    // Calibrate on one operation at a time, growing the count until a batch is a quarter of a round.
    let mut n = 1u64;
    let per_op = loop {
        let t0 = clock.now();
        match &mut s.bench.body {
            Body::Batch(f) => f(n),
            Body::Macro(_) => {}
            Body::Single(f) => {
                for _ in 0..n {
                    f();
                }
            }
        }
        let e = clock.nanos(t0, clock.now());
        if e >= round_ns / 4.0 || n >= 1 << 32 {
            break (e / n as f64).max(1e-3);
        }
        n *= 4;
    };
    s.reps = match s.bench.kind {
        Kind::Throughput => ((round_ns / per_op) as u64).max(1),
        Kind::Latency => ((round_ns / per_op) as u64).clamp(1, cfg.latency_ops_per_round),
    };
    let mut means: Vec<f64> = Vec::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        round(clock, overhead_ns, s, &mut buf);
        means.push(buf.iter().sum::<f64>() / buf.len() as f64);
        let elapsed = clock.nanos(start, clock.now());
        let k = cfg.steady_rounds.max(2);
        let steady = means.len() >= k && {
            let last = stats::sorted(&means[means.len() - k..]);
            let mid = stats::quantile(&last, 0.5);
            mid > 0.0 && (last[k - 1] - last[0]) / mid <= cfg.steady_tolerance
        };
        if (steady && elapsed >= cfg.warmup_min.as_nanos() as f64)
            || elapsed >= cfg.warmup_max.as_nanos() as f64
        {
            s.steady = steady;
            s.warmup = Duration::from_nanos(elapsed as u64);
            let k = k.min(means.len());
            s.op_ns = stats::quantile(&stats::sorted(&means[means.len() - k..]), 0.5);
            return;
        }
    }
}

/// The cost of timing nothing on `clock`: the median of many back-to-back read pairs, in nanoseconds.
pub fn timing_overhead(clock: &Clock) -> f64 {
    let d: Vec<f64> = (0..10_001)
        .map(|_| {
            let a = clock.now();
            let b = clock.now();
            clock.nanos(a, b)
        })
        .collect();
    stats::quantile(&stats::sorted(&d), 0.5)
}

/// Runs `suites` with `clock` (module documentation).
pub fn run(suites: Vec<Suite>, clock: Clock, report: ClockReport, cfg: &Config) -> RunResult {
    let overhead_ns = timing_overhead(&clock);
    let floor = cfg.latency_floor_factor
        * report
            .chosen_measure()
            .read_ns
            .max(report.chosen_measure().resolution_ns);
    let mut states: Vec<State> = suites
        .into_iter()
        .flat_map(|suite| {
            let name = suite.name.to_string();
            suite.benchmarks.into_iter().map(move |b| {
                let full = format!("{name}/{}", b.name);
                State {
                    bench: b,
                    full,
                    suite: name.clone(),
                    reps: 1,
                    op_ns: 0.0,
                    plant_ns: 0.0,
                    warmup: Duration::ZERO,
                    steady: false,
                    samples: Vec::new(),
                    refused: None,
                }
            })
        })
        .collect();

    for s in states.iter_mut().filter(|s| !s.bench.is_macro()) {
        warm_up(&clock, overhead_ns, cfg, s);
        if s.bench.kind == Kind::Latency && s.op_ns < floor {
            s.refused = Some(format!(
                "operation takes {:.1} ns, below the latency floor of {:.1} ns ({}x the clock's read cost or \
                 resolution); measure it as a throughput benchmark",
                s.op_ns, floor, cfg.latency_floor_factor
            ));
        }
        s.plant_ns = cfg.plant.get(&s.full).copied().unwrap_or(0.0) * s.op_ns;
    }

    let mut rng = Xoshiro256StarStar::seed_from_u64(cfg.seed);
    let mut order: Vec<usize> = (0..states.len())
        .filter(|&i| states[i].refused.is_none() && !states[i].bench.is_macro())
        .collect();
    for _ in 0..cfg.rounds {
        for i in (1..order.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            order.swap(i, j);
        }
        for &i in &order {
            let s = &mut states[i];
            let mut out = std::mem::take(&mut s.samples);
            round(&clock, overhead_ns, s, &mut out);
            s.samples = out;
        }
    }

    let results = states
        .into_iter()
        .flat_map(|mut s| {
            let planted = cfg.plant.get(&s.full).copied().unwrap_or(0.0);
            if let Body::Macro(m) = &mut s.bench.body {
                // A macro benchmark's planted fraction applies to each of its phases.
                return match m.run_all(
                    &s.suite,
                    cfg.seed,
                    planted,
                    cfg.macro_warmup,
                    cfg.macro_duration,
                ) {
                    Ok(out) => out,
                    Err(e) => {
                        let mut r = macro_failed(&s.suite, &s.bench, planted);
                        r.refused = Some(format!("the driver failed: {e}"));
                        vec![r]
                    }
                };
            }
            let sorted = if s.samples.is_empty() {
                vec![f64::NAN]
            } else {
                stats::sorted(&s.samples)
            };
            let measured = !s.samples.is_empty();
            vec![Measured {
                suite: s.suite,
                name: s.bench.name,
                kind: s.bench.kind,
                elements: s.bench.elements,
                bytes: s.bench.bytes,
                role: s.bench.role,
                median_ns: stats::quantile(&sorted, 0.5),
                p99_ns: stats::quantile(&sorted, 0.99),
                median_interval: measured
                    .then(|| stats::quantile_interval(&sorted, 0.5, 0.99))
                    .flatten(),
                p99_interval: measured
                    .then(|| stats::quantile_interval(&sorted, 0.99, 0.99))
                    .flatten(),
                p999_ns: (s.bench.kind == Kind::Latency && measured)
                    .then(|| stats::quantile(&sorted, 0.999)),
                ops_per_round: s.reps,
                warmup: s.warmup,
                steady: s.steady,
                planted,
                refused: s.refused,
                samples: s.samples,
            }]
        })
        .collect();
    RunResult {
        clock: report,
        overhead_ns,
        seed: cfg.seed,
        results,
    }
}

/// The result of a macro benchmark whose driver failed.
fn macro_failed(suite: &str, b: &Benchmark, planted: f64) -> Measured {
    Measured {
        suite: suite.to_string(),
        name: b.name.clone(),
        kind: b.kind,
        elements: b.elements,
        bytes: b.bytes,
        role: b.role.clone(),
        samples: Vec::new(),
        median_ns: f64::NAN,
        p99_ns: f64::NAN,
        median_interval: None,
        p99_interval: None,
        p999_ns: None,
        ops_per_round: 0,
        warmup: Duration::ZERO,
        steady: false,
        planted,
        refused: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::clock;
    use std::hint::black_box;

    /// A throughput body of about `ns` nanoseconds per operation (a dependent multiply chain).
    fn work(ns_hint: u64) -> impl FnMut(u64) + 'static {
        move |n| {
            let mut x = 1u64;
            for _ in 0..n * ns_hint {
                x = black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
            }
            black_box(x);
        }
    }

    fn clock() -> (Clock, ClockReport) {
        clock::choose(Duration::from_millis(5))
    }

    #[test]
    fn a_suite_runs_interleaved_with_intervals_and_warm_up() {
        let (c, r) = clock();
        let suite = Suite {
            name: "t",
            benchmarks: vec![
                Benchmark::throughput("small", 1, 8, work(10)),
                Benchmark::throughput("large", 1, 8, work(40)).bounded_by("small"),
            ],
        };
        let run = run(vec![suite], c, r, &Config::quick());
        assert_eq!(run.results.len(), 2);
        for m in &run.results {
            assert_eq!(m.samples.len(), 31, "{}", m.full_name());
            assert!(m.median_interval.unwrap().contains(m.median_ns));
            assert!(m.p99_interval.is_none(), "31 rounds can't bound p99 at 99%");
            assert!(m.warmup > Duration::ZERO);
        }
        let (small, large) = (&run.results[0], &run.results[1]);
        assert!(
            large.median_ns > 2.0 * small.median_ns,
            "{} {}",
            small.median_ns,
            large.median_ns
        );
        assert_eq!(
            large.role,
            Role::Measure {
                bounded_by: Some("small".into())
            }
        );
    }

    #[test]
    fn a_planted_slowdown_is_recorded_on_its_benchmark_only() {
        let (c, r) = clock();
        let mut cfg = Config::quick();
        cfg.rounds = 3;
        cfg.plant.insert("t/planted".into(), 0.10);
        let suite = Suite {
            name: "t",
            benchmarks: vec![
                Benchmark::throughput("plain", 1, 0, work(5)),
                Benchmark::throughput("planted", 1, 0, work(5)),
            ],
        };
        let run = run(vec![suite], c, r, &cfg);
        assert_eq!(run.results[0].planted, 0.0);
        assert_eq!(run.results[1].planted, 0.10);
    }

    #[test]
    #[ignore = "timing target: needs a quiet machine; the nightly runs it alone (--ignored --test-threads=1)"]
    fn a_planted_slowdown_makes_the_benchmark_slower_by_about_that_much() {
        let (c, r) = clock();
        let mut cfg = Config::quick();
        cfg.plant.insert("t/planted".into(), 0.10);
        let suite = Suite {
            name: "t",
            benchmarks: vec![
                Benchmark::throughput("plain", 1, 0, work(50)),
                Benchmark::throughput("planted", 1, 0, work(50)),
            ],
        };
        let run = run(vec![suite], c, r, &cfg);
        let ratio = run.results[1].median_ns / run.results[0].median_ns;
        assert!((1.04..1.20).contains(&ratio), "planted/plain = {ratio:.3}");
        assert_eq!(run.results[1].planted, 0.10);
    }

    #[test]
    fn a_latency_benchmark_below_the_floor_is_refused_and_one_above_is_measured() {
        let (c, r) = clock();
        let suite = Suite {
            name: "t",
            benchmarks: vec![
                Benchmark::latency("tiny", 1, 0, || {
                    black_box(1u64);
                }),
                Benchmark::latency("sleepy", 1, 0, || {
                    let t = std::time::Instant::now();
                    while t.elapsed() < Duration::from_micros(20) {
                        std::hint::spin_loop();
                    }
                }),
            ],
        };
        let run = run(vec![suite], c, r, &Config::quick());
        assert!(run.results[0].refused.is_some());
        assert!(run.results[0].samples.is_empty());
        let s = &run.results[1];
        assert!(s.refused.is_none());
        assert!(s.p999_ns.is_some());
        assert!(
            (15_000.0..60_000.0).contains(&s.median_ns),
            "{}",
            s.median_ns
        );
    }

    #[test]
    #[ignore = "timing target: needs a quiet machine; the nightly runs it alone (--ignored --test-threads=1)"]
    fn an_empty_benchmark_measures_within_a_tick_of_zero() {
        // Decision 18: after the overhead is subtracted, timing nothing reads as zero, within one clock tick. With
        // other tests running in parallel, the clock's read cost drifts after the overhead is measured (measured:
        // 63 ns against a 51 ns tick, with a release build of crossdb-prims' tests on the same machine), so this
        // runs only in the nightly benchmark job, alone.
        let (c, r) = clock();
        let tick = r.chosen_measure().resolution_ns;
        let suite = Suite {
            name: "t",
            benchmarks: vec![Benchmark::latency("nothing", 0, 0, || {})],
        };
        let mut cfg = Config::quick();
        cfg.latency_floor_factor = 0.0;
        let run = run(vec![suite], c, r, &cfg);
        let m = &run.results[0];
        assert!(m.median_ns <= tick, "{} > tick {tick}", m.median_ns);
    }
}
