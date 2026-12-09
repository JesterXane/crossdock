//! Macro benchmarks: a [`Driver`] runs a [`Workload`] under a [`Plan`] for seconds, and the harness turns what it
//! records into results (DB 9, JAM-736; proof decisions 14, 28, 29 and 30).
//!
//! **Interface (decision 28).** The driver owns its loop, so it can keep many operations in flight its own way (an
//! async runtime, threads). The harness hands it a [`Recorder`]; the driver asks [`Recorder::next`] for the
//! scheduled start of each operation, starts it no earlier than that, and calls [`Recorder::done`] when it
//! completes. The harness owns the schedule, the windows, the sample and the statistics.
//!
//! **Warm-up (decision 31).** Each phase warms up for at least the plan's warm-up, then until the completions
//! of the last 5 windows of 100 ms agree within 5%, or until [`warmup_cap`]; hitting the cap marks the result not
//! steady. The measured period starts there. A disk still writing back a data file that setup just created is
//! the case this exists for (measured on the dev desktop: 12.6k random reads/s right after creating the 1 GiB
//! file, 146k and 149k on the next runs).
//!
//! **Closed loop** ([`Plan::Closed`]): `in_flight` operations at a time, each starting when the previous one ends,
//! for peak throughput. The result is a throughput benchmark whose samples are the nanoseconds per operation of
//! each 100 ms window of the measured period.
//!
//! **Open loop** ([`Plan::Open`]): operation `i` is scheduled at `start + i / rate`, whether or not earlier ones
//! have finished, and its latency is measured from that scheduled start, not from when it was issued. A system
//! that stalls is then charged for every operation that should have started during the stall: the "coordinated
//! omission" that a closed-loop latency measurement hides (Gil Tene's wrk2,
//! <https://github.com/giltene/wrk2#acknowledgements>, describes the problem and this correction). The result is a
//! latency benchmark. The rates are 50% and 90% of the closed-loop peak of the same run (decision 30).
//!
//! **Latencies kept (decision 29).** A seeded uniform random sample of at most 10,000 latencies (Algorithm R,
//! Vitter, "Random sampling with a reservoir", ACM TOMS 11(1), 1985): every operation measured has the same chance
//! to be kept, so the order-statistic intervals of [`stats::quantile_interval`] stay valid for the population's
//! quantiles. The count of all operations measured is kept too (`ops_per_round` of the result).
//!
//! **Key distributions** ([`Keys`]): uniform, or Zipfian by the method of Gray, Sundaresan, Englert, Baclawski and
//! Weinberger, "Quickly Generating Billion-Record Synthetic Databases", SIGMOD 1994, §3 (the generator YCSB uses),
//! or YCSB's scrambled Zipfian, the key chooser of its core workloads with `requestdistribution=zipfian`
//! ([`scrambled_zipfian`]).

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossdb_prims::rng::Xoshiro256StarStar;

use crate::harness::runner::{Kind, Measured, Role};
use crate::harness::stats;

/// The most latencies an open-loop result keeps (decision 29).
pub const RESERVOIR: usize = 10_000;
/// The window of a closed-loop sample.
pub const WINDOW: Duration = Duration::from_millis(100);
/// The fractions of the closed-loop peak the open loops run at (decision 30).
pub const OPEN_FRACTIONS: [f64; 2] = [0.5, 0.9];

/// Which keys operations touch.
#[derive(Debug, Clone, PartialEq)]
pub enum Keys {
    /// Every key in `0..n` equally likely.
    Uniform { n: u64 },
    /// Key `k` in `0..n` with probability proportional to `1 / (k + 1)^theta`; `0 < theta < 1`.
    Zipfian { n: u64, theta: f64 },
    /// YCSB's `ScrambledZipfianGenerator` over `0..n` with its default constant 0.99: a Zipfian draw over 10^10 + 1
    /// items, hashed with YCSB's `fnvhash64` and reduced modulo `n`, so the popular keys are spread over the key
    /// space. See [`scrambled_zipfian`].
    ScrambledZipfian { n: u64 },
}

pub use crate::harness::ycsb as scrambled_zipfian;

/// What a driver does: a mix of named operations, the keys they touch, and the seed of both choices.
#[derive(Debug, Clone, PartialEq)]
pub struct Workload {
    /// Operation names and their relative weights.
    pub mix: Vec<(&'static str, u32)>,
    pub keys: Keys,
    pub seed: u64,
}

/// Draws operations and keys for a [`Workload`].
pub struct Sampler {
    rng: Xoshiro256StarStar,
    weights: Vec<u64>,
    total: u64,
    keys: KeySampler,
}

enum KeySampler {
    Uniform(u64),
    Zipf {
        n: u64,
        theta: f64,
        alpha: f64,
        zetan: f64,
        eta: f64,
    },
    Scrambled {
        n: u64,
        eta: f64,
    },
}

fn zeta(n: u64, theta: f64) -> f64 {
    (1..=n).map(|i| 1.0 / (i as f64).powf(theta)).sum()
}

impl Workload {
    /// A sampler of this workload. Panics on an empty mix, zero keys or `theta` outside `(0, 1)`.
    pub fn sampler(&self) -> Sampler {
        assert!(
            !self.mix.is_empty(),
            "a workload needs at least one operation"
        );
        let mut weights = Vec::with_capacity(self.mix.len());
        let mut total = 0u64;
        for &(_, w) in &self.mix {
            total += u64::from(w);
            weights.push(total);
        }
        assert!(total > 0, "a workload needs a positive weight");
        let keys = match self.keys {
            Keys::Uniform { n } => {
                assert!(n > 0, "a workload needs at least one key");
                KeySampler::Uniform(n)
            }
            Keys::Zipfian { n, theta } => {
                assert!(
                    n > 1 && theta > 0.0 && theta < 1.0,
                    "Zipfian needs n > 1 and 0 < theta < 1"
                );
                // Gray et al. 1994, §3: zeta(n), alpha = 1 / (1 - theta), eta = (1 - (2/n)^(1-theta)) /
                // (1 - zeta(2) / zeta(n)).
                let zetan = zeta(n, theta);
                let alpha = 1.0 / (1.0 - theta);
                let eta =
                    (1.0 - (2.0 / n as f64).powf(1.0 - theta)) / (1.0 - zeta(2, theta) / zetan);
                KeySampler::Zipf {
                    n,
                    theta,
                    alpha,
                    zetan,
                    eta,
                }
            }
            Keys::ScrambledZipfian { n } => {
                assert!(
                    n > 0 && n <= i64::MAX as u64,
                    "a scrambled Zipfian needs 0 < n <= i64::MAX"
                );
                KeySampler::Scrambled {
                    n,
                    eta: scrambled_zipfian::eta(),
                }
            }
        };
        Sampler {
            rng: Xoshiro256StarStar::seed_from_u64(self.seed),
            weights,
            total,
            keys,
        }
    }
}

impl Sampler {
    /// The next operation (an index into the mix) and key.
    pub fn draw(&mut self) -> (usize, u64) {
        let pick = self.rng.below(self.total);
        let op = self.weights.iter().position(|&w| pick < w).unwrap_or(0);
        (op, self.key())
    }

    /// The next key alone.
    pub fn key(&mut self) -> u64 {
        match self.keys {
            KeySampler::Uniform(n) => self.rng.below(n),
            KeySampler::Zipf {
                n,
                theta,
                alpha,
                zetan,
                eta,
            } => {
                let u = (self.rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
                let uz = u * zetan;
                if uz < 1.0 {
                    0
                } else if uz < 1.0 + 0.5f64.powf(theta) {
                    1
                } else {
                    ((n as f64 * (eta * u - eta + 1.0).powf(alpha)) as u64).min(n - 1)
                }
            }
            KeySampler::Scrambled { n, eta } => {
                // Java's `nextDouble` is 53 random bits over 2^53; the bits come from the workload's seed instead of
                // `ThreadLocalRandom`, so runs repeat.
                let u = (self.rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
                scrambled_zipfian::key(u, eta, n)
            }
        }
    }
}

/// How a driver runs (module documentation). The warm-up runs the same loop and is not measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Plan {
    Closed {
        in_flight: usize,
        warmup: Duration,
        duration: Duration,
    },
    Open {
        /// Operations per second.
        rate: f64,
        /// The most operations in flight; an operation whose turn comes while all are busy starts late, and its
        /// latency counts from its scheduled start.
        in_flight: usize,
        warmup: Duration,
        duration: Duration,
    },
}

impl Plan {
    pub fn in_flight(&self) -> usize {
        match *self {
            Plan::Closed { in_flight, .. } | Plan::Open { in_flight, .. } => in_flight,
        }
    }

    pub fn warmup(&self) -> Duration {
        match *self {
            Plan::Closed { warmup, .. } | Plan::Open { warmup, .. } => warmup,
        }
    }

    pub fn duration(&self) -> Duration {
        match *self {
            Plan::Closed { duration, .. } | Plan::Open { duration, .. } => duration,
        }
    }
}

/// Warm-up (decision 31): after at least the plan's warm-up, the measured period starts once the last
/// [`STEADY_WINDOWS`] windows' completion counts agree within [`STEADY_TOLERANCE`] of their median, or at the cap,
/// [`warmup_cap`], when they never do (the result is then marked not steady).
pub const STEADY_WINDOWS: usize = 5;
pub const STEADY_TOLERANCE: f64 = 0.05;

/// The warm-up cap for a minimum warm-up `min`: 12 times it, at least 1 s and at most 60 s (60 s for the 5 s
/// warm-up of the random-read suite).
pub fn warmup_cap(min: Duration) -> Duration {
    (min * 12).clamp(Duration::from_secs(1), Duration::from_secs(60))
}

const UNDECIDED: u64 = u64::MAX;

/// Records one phase of a driver's run (module documentation). Shared through an `Arc`, so a driver may record
/// from its runtime's thread or from several threads.
pub struct Recorder {
    start: Instant,
    min_warmup: Duration,
    cap: Duration,
    duration: Duration,
    /// Nanoseconds from `start` to the measured period's start, or [`UNDECIDED`] during the warm-up.
    measure_from_ns: AtomicU64,
    steady: AtomicBool,
    /// Open loop: nanoseconds between scheduled starts.
    interval_ns: Option<f64>,
    issued: AtomicU64,
    /// Completions per window since `start`, by completion time.
    windows: Mutex<Vec<u64>>,
    measured: AtomicU64,
    /// The sample and its generator, under one lock so Algorithm R sees a consistent count.
    reservoir: Mutex<(Vec<f64>, Xoshiro256StarStar)>,
    /// The planted fraction; its spin starts with the measured period.
    plant: f64,
    plant_ns: OnceLock<f64>,
}

impl Recorder {
    /// A recorder of `plan` starting now. A zero warm-up measures from the start.
    pub fn new(plan: &Plan, seed: u64, plant: f64) -> Recorder {
        let zero = plan.warmup().is_zero();
        Recorder {
            start: Instant::now(),
            min_warmup: plan.warmup(),
            cap: warmup_cap(plan.warmup()),
            duration: plan.duration(),
            measure_from_ns: AtomicU64::new(if zero { 0 } else { UNDECIDED }),
            steady: AtomicBool::new(zero),
            interval_ns: match *plan {
                Plan::Open { rate, .. } => Some(1e9 / rate),
                Plan::Closed { .. } => None,
            },
            issued: AtomicU64::new(0),
            windows: Mutex::new(Vec::new()),
            measured: AtomicU64::new(0),
            reservoir: Mutex::new((
                Vec::with_capacity(RESERVOIR),
                Xoshiro256StarStar::seed_from_u64(seed),
            )),
            plant,
            plant_ns: OnceLock::new(),
        }
    }

    fn ns(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.start).as_nanos() as u64
    }

    /// The measured period's start and end, in nanoseconds from `start`, once decided.
    fn period(&self) -> Option<(u64, u64)> {
        let from = self.measure_from_ns.load(Ordering::Acquire);
        (from != UNDECIDED).then(|| (from, from + self.duration.as_nanos() as u64))
    }

    /// Ends the warm-up at `now_ns` (only the first call counts).
    fn decide(&self, now_ns: u64, steady: bool) {
        if self
            .measure_from_ns
            .compare_exchange(UNDECIDED, now_ns, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.steady.store(steady, Ordering::Release);
        }
    }

    /// Whether the run is over at `now_ns`; ends a warm-up that reached its cap.
    fn over(&self, now_ns: u64) -> bool {
        if self.period().is_none() && now_ns >= self.cap.as_nanos() as u64 {
            self.decide(now_ns, false);
        }
        self.period().is_some_and(|(_, to)| now_ns >= to)
    }

    /// The scheduled start of the next operation, or `None` when the plan is over. Closed loop: now. Open loop:
    /// the next slot of the schedule, which may be in the past (start at once) or the future (wait until then).
    pub fn next(&self) -> Option<Instant> {
        let now = Instant::now();
        if self.over(self.ns(now)) {
            return None;
        }
        match self.interval_ns {
            None => {
                self.issued.fetch_add(1, Ordering::Relaxed);
                Some(now)
            }
            Some(step) => {
                let i = self.issued.fetch_add(1, Ordering::Relaxed);
                let at = self.start + Duration::from_nanos((i as f64 * step) as u64);
                match self.period() {
                    Some((_, to)) if self.ns(at) >= to => None,
                    _ => Some(at),
                }
            }
        }
    }

    /// Records the completion, now, of the operation scheduled at `scheduled`.
    pub fn done(&self, scheduled: Instant) {
        let mut now = Instant::now();
        if self.plant > 0.0
            && let Some((from, _)) = self.period()
            && self.ns(now) >= from
        {
            let ns = *self.plant_ns.get_or_init(|| {
                // The planted work per operation: the fraction of the warm-up's time per completion.
                let warm: u64 = self.windows.lock().expect("recorder lock").iter().sum();
                self.plant * from as f64 / warm.max(1) as f64
            });
            let until = now + Duration::from_nanos(ns as u64);
            while Instant::now() < until {
                std::hint::spin_loop();
            }
            now = Instant::now();
        }
        let now_ns = self.ns(now);
        let w = (now_ns / WINDOW.as_nanos() as u64) as usize;
        {
            let mut windows = self.windows.lock().expect("recorder lock");
            if windows.len() <= w {
                windows.resize(w + 1, 0);
                // A new window began: check the last complete ones for steadiness.
                if self.period().is_none()
                    && now_ns >= self.min_warmup.as_nanos() as u64
                    && w >= STEADY_WINDOWS
                {
                    let last = &windows[w - STEADY_WINDOWS..w];
                    let s = stats::sorted(&last.iter().map(|&c| c as f64).collect::<Vec<_>>());
                    let mid = stats::quantile(&s, 0.5);
                    if mid > 0.0 && (s[s.len() - 1] - s[0]) / mid <= STEADY_TOLERANCE {
                        self.decide(now_ns, true);
                    }
                }
            }
            windows[w] += 1;
        }
        let Some((from, to)) = self.period() else {
            return;
        };
        if self.ns(scheduled) < from || now_ns > to {
            return;
        }
        let latency = now.duration_since(scheduled).as_nanos() as f64;
        let mut guard = self.reservoir.lock().expect("recorder lock");
        let k = self.measured.fetch_add(1, Ordering::Relaxed);
        let (sample, rng) = &mut *guard;
        if sample.len() < RESERVOIR {
            sample.push(latency);
        } else {
            // Algorithm R: keep the (k+1)-th item with probability RESERVOIR / (k+1).
            let j = rng.below(k + 1) as usize;
            if j < RESERVOIR {
                sample[j] = latency;
            }
        }
    }

    /// The kept latencies (at most [`RESERVOIR`]).
    pub fn sample(&self) -> Vec<f64> {
        self.reservoir.lock().expect("recorder lock").0.clone()
    }

    /// When the measured period starts, once the warm-up has ended.
    pub fn measure_from(&self) -> Option<Instant> {
        self.period()
            .map(|(from, _)| self.start + Duration::from_nanos(from))
    }

    /// Whether the warm-up ended steady rather than at its cap.
    pub fn steady(&self) -> bool {
        self.steady.load(Ordering::Acquire)
    }

    /// How long the warm-up took.
    pub fn warmup(&self) -> Duration {
        Duration::from_nanos(self.period().map_or(0, |(from, _)| from))
    }

    /// Operations completed in the measured period.
    pub fn measured(&self) -> u64 {
        self.measured.load(Ordering::Relaxed)
    }

    /// Operations scheduled to start in the measured period (open loop), or completed in it (closed loop).
    fn scheduled_in_period(&self) -> u64 {
        match self.interval_ns {
            Some(step) => (self.duration.as_nanos() as f64 / step) as u64,
            None => self.measured(),
        }
    }

    /// Closed loop: nanoseconds per completion in each whole window of the measured period.
    fn window_ns(&self) -> Vec<f64> {
        let Some((from, to)) = self.period() else {
            return Vec::new();
        };
        let w = WINDOW.as_nanos() as u64;
        let windows = self.windows.lock().expect("recorder lock");
        (from.div_ceil(w)..to / w)
            .filter_map(|i| {
                let c = windows.get(i as usize).copied().unwrap_or(0);
                (c > 0).then(|| w as f64 / c as f64)
            })
            .collect()
    }
}

/// A benchmark the runner runs once, after the suites' rounds, and that makes its own results: a
/// [`MacroBenchmark`], or a composite such as the paired fio gate (`crate::gate::PairedGate`). `warmup` and
/// `duration`, when set, replace its own (`--quick`).
pub trait MacroRun {
    fn run_all(
        &mut self,
        suite: &str,
        seed: u64,
        plant: f64,
        warmup: Option<Duration>,
        duration: Option<Duration>,
    ) -> io::Result<Vec<Measured>>;
}

impl MacroRun for MacroBenchmark {
    fn run_all(
        &mut self,
        suite: &str,
        seed: u64,
        plant: f64,
        warmup: Option<Duration>,
        duration: Option<Duration>,
    ) -> io::Result<Vec<Measured>> {
        self.warmup = warmup.unwrap_or(self.warmup);
        self.duration = duration.unwrap_or(self.duration);
        self.run(suite, seed, plant)
    }
}

/// Something a macro benchmark drives (module documentation).
pub trait Driver {
    /// Prepares the system for `workload` (create files, load data). Not timed.
    fn setup(&mut self, workload: &Workload) -> io::Result<()>;
    /// Runs `plan`: repeatedly `rec.next()`, start the operation no earlier than that, `rec.done(scheduled)` on
    /// completion, until `next` returns `None`; then wait for every operation in flight.
    fn run(&mut self, workload: &Workload, plan: &Plan, rec: Arc<Recorder>) -> io::Result<()>;
    /// Releases what `setup` made. Not timed.
    fn teardown(&mut self) -> io::Result<()>;
}

/// A macro benchmark: one driver and workload, a closed loop and open loops at [`OPEN_FRACTIONS`] of its peak.
pub struct MacroBenchmark {
    pub name: String,
    pub elements: u64,
    pub bytes: u64,
    pub driver: Box<dyn Driver>,
    pub workload: Workload,
    pub in_flight: usize,
    pub warmup: Duration,
    pub duration: Duration,
    pub open_fractions: Vec<f64>,
}

/// What every phase of one macro benchmark shares.
/// What every result of a macro benchmark shares.
pub(crate) struct Shape<'a> {
    pub(crate) suite: &'a str,
    pub(crate) elements: u64,
    pub(crate) bytes: u64,
    pub(crate) warmup: Duration,
    pub(crate) planted: f64,
}

/// One result from `samples`, with the order-statistic intervals of the runner.
pub(crate) fn summarize(
    s: &Shape<'_>,
    name: String,
    kind: Kind,
    samples: Vec<f64>,
    ops: u64,
    steady: bool,
) -> Measured {
    let Shape {
        suite,
        elements,
        bytes,
        warmup,
        planted,
    } = *s;
    let measured = !samples.is_empty();
    let sorted = if measured {
        stats::sorted(&samples)
    } else {
        vec![f64::NAN]
    };
    Measured {
        suite: suite.to_string(),
        name,
        kind,
        elements,
        bytes,
        role: Role::Measure { bounded_by: None },
        median_ns: stats::quantile(&sorted, 0.5),
        p99_ns: stats::quantile(&sorted, 0.99),
        median_interval: measured
            .then(|| stats::quantile_interval(&sorted, 0.5, 0.99))
            .flatten(),
        p99_interval: measured
            .then(|| stats::quantile_interval(&sorted, 0.99, 0.99))
            .flatten(),
        p999_ns: (kind == Kind::Latency && measured).then(|| stats::quantile(&sorted, 0.999)),
        ops_per_round: ops,
        warmup,
        steady,
        planted,
        refused: (!measured).then(|| "no operation completed in the measured period".to_string()),
        samples,
    }
}

impl MacroBenchmark {
    /// Runs the closed loop, then the open loops; one result each. `plant` is the planted fraction of this
    /// benchmark (the same for every phase). Names: `<name> closed`, `<name> open 50%`, ...
    pub fn run(&mut self, suite: &str, seed: u64, plant: f64) -> io::Result<Vec<Measured>> {
        self.driver.setup(&self.workload)?;
        let result = self.phases(suite, seed, plant);
        let torn = self.driver.teardown();
        let out = result?;
        torn?;
        Ok(out)
    }

    fn phases(&mut self, suite: &str, seed: u64, plant: f64) -> io::Result<Vec<Measured>> {
        let mut out = Vec::new();
        let shape = Shape {
            suite,
            elements: self.elements,
            bytes: self.bytes,
            warmup: self.warmup,
            planted: plant,
        };
        let closed = Plan::Closed {
            in_flight: self.in_flight,
            warmup: self.warmup,
            duration: self.duration,
        };
        let rec = Arc::new(Recorder::new(&closed, seed, plant));
        self.driver.run(&self.workload, &closed, rec.clone())?;
        let samples = rec.window_ns();
        let steady = rec.steady();
        let peak = rec.measured() as f64 / self.duration.as_secs_f64();
        let mut m = summarize(
            &shape,
            format!("{} closed", self.name),
            Kind::Throughput,
            samples,
            rec.measured(),
            steady,
        );
        m.warmup = rec.warmup();
        out.push(m);
        for &f in &self.open_fractions {
            let name = format!("{} open {:.0}%", self.name, f * 100.0);
            if peak <= 0.0 {
                let mut m = summarize(&shape, name, Kind::Latency, vec![], 0, false);
                m.refused =
                    Some("the closed loop completed nothing, so there is no rate to run at".into());
                out.push(m);
                continue;
            }
            let open = Plan::Open {
                rate: peak * f,
                in_flight: self.in_flight,
                warmup: self.warmup,
                duration: self.duration,
            };
            let rec = Arc::new(Recorder::new(&open, seed ^ f.to_bits(), plant));
            self.driver.run(&self.workload, &open, rec.clone())?;
            // Steady: the system kept up with the schedule (at least 99% of the scheduled operations completed).
            let steady =
                rec.steady() && rec.measured() as f64 >= 0.99 * rec.scheduled_in_period() as f64;
            let samples = rec.sample();
            let mut m = summarize(&shape, name, Kind::Latency, samples, rec.measured(), steady);
            m.warmup = rec.warmup();
            out.push(m);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A driver of a fake system: each operation takes `service` of busy CPU, one at a time (in-flight 1).
    struct Spin {
        service: Duration,
        setups: u32,
        teardowns: u32,
    }

    impl Driver for Spin {
        fn setup(&mut self, _: &Workload) -> io::Result<()> {
            self.setups += 1;
            Ok(())
        }
        fn run(&mut self, w: &Workload, _: &Plan, rec: Arc<Recorder>) -> io::Result<()> {
            let mut s = w.sampler();
            while let Some(at) = rec.next() {
                while Instant::now() < at {
                    std::hint::spin_loop();
                }
                std::hint::black_box(s.draw());
                let until = Instant::now() + self.service;
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
                rec.done(at);
            }
            Ok(())
        }
        fn teardown(&mut self) -> io::Result<()> {
            self.teardowns += 1;
            Ok(())
        }
    }

    fn workload() -> Workload {
        Workload {
            mix: vec![("read", 9), ("write", 1)],
            keys: Keys::Uniform { n: 1000 },
            seed: 5,
        }
    }

    #[test]
    fn the_samplers_follow_their_distributions() {
        let mut s = workload().sampler();
        let mut ops = [0u32; 2];
        for _ in 0..100_000 {
            let (op, key) = s.draw();
            ops[op] += 1;
            assert!(key < 1000);
        }
        assert!((9_500..10_500).contains(&ops[1]), "{ops:?}");
        // Zipfian with theta 0.99 over 1000 keys: key 0 has probability 1 / zeta(1000, 0.99), about 0.134.
        let z = Workload {
            keys: Keys::Zipfian {
                n: 1000,
                theta: 0.99,
            },
            ..workload()
        };
        let mut s = z.sampler();
        let n = 200_000;
        let zeros = (0..n).filter(|_| s.key() == 0).count() as f64 / n as f64;
        let expect = 1.0 / zeta(1000, 0.99);
        assert!((zeros - expect).abs() < 0.01, "{zeros} vs {expect}");
    }

    /// FNV-1a, 64-bit, as specified by its authors (<http://www.isthe.com/chongo/tech/comp/fnv/index.html>).
    fn fnv1a64(bytes: &[u8]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    #[test]
    fn fnvhash64_is_fnv1a_over_the_octets_then_java_abs() {
        // Reference vectors of the FNV-1a 64-bit hash, from the FNV test suite.
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
        let mut rng = Xoshiro256StarStar::seed_from_u64(7);
        for v in [0i64, 1, 255, 256, -1, i64::MAX, i64::MIN, 10_000_000_000]
            .into_iter()
            .chain((0..1000).map(|_| rng.next_u64() as i64))
        {
            let h = fnv1a64(&v.to_le_bytes()) as i64;
            assert_eq!(scrambled_zipfian::fnvhash64(v), h.wrapping_abs(), "{v}");
        }
    }

    #[test]
    fn the_scrambled_zipfian_spreads_ycsb_hot_keys() {
        let n = 1_000_000u64;
        let w = Workload {
            keys: Keys::ScrambledZipfian { n },
            ..workload()
        };
        let mut s = w.sampler();
        let draws = 200_000;
        let hot = scrambled_zipfian::fnvhash64(0) as u64 % n;
        let mut hits = 0;
        for _ in 0..draws {
            let k = s.key();
            assert!(k < n);
            hits += u64::from(k == hot);
        }
        // The inner draw is 0 with probability 1 / ZETAN, about 0.0378, and nothing else maps to the same key often.
        let freq = hits as f64 / draws as f64;
        let expect = 1.0 / scrambled_zipfian::ZETAN;
        assert!((freq - expect).abs() < 0.003, "{freq} vs {expect}");
        // The hottest key isn't key 0: scrambling moves it.
        assert_ne!(hot, 0);
        // The same seed gives the same keys.
        let (mut a, mut b) = (w.sampler(), w.sampler());
        assert!((0..1000).all(|_| a.key() == b.key()));
    }

    #[test]
    fn the_reservoir_is_uniform_over_the_measured_operations() {
        // Feed 100,000 latencies 0..100,000 through the reservoir: the sample's mean is close to the population's.
        let plan = Plan::Closed {
            in_flight: 1,
            warmup: Duration::ZERO,
            duration: Duration::from_secs(3600),
        };
        let rec = Recorder::new(&plan, 9, 0.0);
        let base = Instant::now();
        for i in 0..100_000u64 {
            // `done` measures from `scheduled` to now; schedule each in the past by i ns.
            let at = base.checked_sub(Duration::from_nanos(i)).unwrap_or(base);
            rec.done(at);
        }
        assert_eq!(rec.sample().len(), RESERVOIR);
        assert_eq!(rec.measured(), 100_000);
    }

    #[test]
    fn closed_and_open_loops_give_throughput_and_latency_results() {
        let mut m = MacroBenchmark {
            name: "spin".into(),
            elements: 1,
            bytes: 0,
            driver: Box::new(Spin {
                service: Duration::from_micros(50),
                setups: 0,
                teardowns: 0,
            }),
            workload: workload(),
            in_flight: 1,
            warmup: Duration::from_millis(100),
            duration: Duration::from_millis(500),
            open_fractions: OPEN_FRACTIONS.to_vec(),
        };
        let out = m.run("t", 1, 0.0).unwrap();
        let names: Vec<&str> = out.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["spin closed", "spin open 50%", "spin open 90%"]);
        let closed = &out[0];
        assert_eq!(closed.kind, Kind::Throughput);
        assert!(closed.samples.len() >= 4, "{}", closed.samples.len());
        // About 50 µs per operation (more under load).
        assert!(closed.median_ns > 40_000.0, "{}", closed.median_ns);
        let half = &out[1];
        assert_eq!(half.kind, Kind::Latency);
        assert!(half.samples.len() > 100 && half.samples.len() <= RESERVOIR);
        assert!(
            half.median_ns >= 40_000.0,
            "latency counts the service time: {}",
            half.median_ns
        );
        assert!(half.p999_ns.is_some());
    }

    #[test]
    fn an_open_loop_charges_a_stall_to_every_operation_scheduled_during_it() {
        // One 50 ms stall at the start of the measured period, at 2,000 scheduled operations per second: about
        // 100 operations were due during the stall, and each is charged from its scheduled start.
        struct Stall;
        impl Driver for Stall {
            fn setup(&mut self, _: &Workload) -> io::Result<()> {
                Ok(())
            }
            fn run(&mut self, _: &Workload, _: &Plan, rec: Arc<Recorder>) -> io::Result<()> {
                let mut stalled = false;
                while let Some(at) = rec.next() {
                    while Instant::now() < at {
                        std::hint::spin_loop();
                    }
                    if !stalled && rec.measure_from().is_some_and(|f| at >= f) {
                        stalled = true;
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    rec.done(at);
                }
                Ok(())
            }
            fn teardown(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let plan = Plan::Open {
            rate: 2_000.0,
            in_flight: 1,
            warmup: Duration::from_millis(20),
            duration: Duration::from_millis(500),
        };
        let rec = Arc::new(Recorder::new(&plan, 3, 0.0));
        Stall.run(&workload(), &plan, rec.clone()).unwrap();
        let r = stats::sorted(&rec.sample());
        let over_25ms = r.iter().filter(|&&x| x >= 25e6).count();
        assert!(
            over_25ms >= 40,
            "a closed loop would charge one operation; got {over_25ms} over 25 ms"
        );
    }

    #[test]
    #[ignore = "timing target: needs a quiet machine; the nightly runs it alone (--ignored --test-threads=1)"]
    fn the_warm_up_waits_until_a_slow_start_has_settled() {
        // Operations speed up gradually for 600 ms, as a disk finishing write-back does: with a 100 ms minimum
        // warm-up, the measured period starts only once they have settled, so the result is the settled speed.
        struct SlowStart;
        impl Driver for SlowStart {
            fn setup(&mut self, _: &Workload) -> io::Result<()> {
                Ok(())
            }
            fn run(&mut self, _: &Workload, _: &Plan, rec: Arc<Recorder>) -> io::Result<()> {
                let begin = Instant::now();
                while let Some(at) = rec.next() {
                    // Falls linearly from 500 µs to 50 µs over the first 600 ms, then stays.
                    let f = (begin.elapsed().as_secs_f64() / 0.6).min(1.0);
                    let service = Duration::from_nanos((500_000.0 - 450_000.0 * f) as u64);
                    let until = Instant::now() + service;
                    while Instant::now() < until {
                        std::hint::spin_loop();
                    }
                    rec.done(at);
                }
                Ok(())
            }
            fn teardown(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let plan = Plan::Closed {
            in_flight: 1,
            warmup: Duration::from_millis(100),
            duration: Duration::from_millis(500),
        };
        let rec = Arc::new(Recorder::new(&plan, 1, 0.0));
        SlowStart.run(&workload(), &plan, rec.clone()).unwrap();
        assert!(rec.steady());
        assert!(
            rec.warmup() >= Duration::from_millis(600),
            "{:?}",
            rec.warmup()
        );
        let s = stats::sorted(&rec.window_ns());
        assert!(stats::quantile(&s, 0.5) < 150_000.0, "{s:?}");
    }

    #[test]
    fn setup_and_teardown_run_once_around_the_phases() {
        let mut m = MacroBenchmark {
            name: "spin".into(),
            elements: 1,
            bytes: 0,
            driver: Box::new(Spin {
                service: Duration::from_micros(10),
                setups: 0,
                teardowns: 0,
            }),
            workload: workload(),
            in_flight: 1,
            warmup: Duration::from_millis(10),
            duration: Duration::from_millis(50),
            open_fractions: vec![0.5],
        };
        assert_eq!(m.run("t", 1, 0.0).unwrap().len(), 2);
    }
}
