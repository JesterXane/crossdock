//! The harness's clock (DB 9, JAM-736; proof decision 3).
//!
//! Two clocks are measured on every run, and the faster one that passes its checks times the samples:
//!
//! - [`ClockKind::Instant`]: `std::time::Instant`, the OS monotonic clock (QueryPerformanceCounter on Windows,
//!   `clock_gettime(CLOCK_MONOTONIC)` on Linux, per the std documentation of `Instant`).
//! - [`ClockKind::Counter`]: the CPU's own counter ([`crossdb_sys::clock`]), calibrated here against `Instant`. It
//!   is used only if [`crossdb_sys::clock::invariant`] is `Ok` and repeated calibrations agree within
//!   [`CALIBRATION_TOLERANCE`].
//!
//! [`ClockReport`] records, for each clock, the cost of one read and its resolution (the smallest non-zero step
//! seen between consecutive reads), which the runner uses as the floor for latency benchmarks (decision 2) and the
//! Performance section uses as the hardware limit of the harness's own overhead (decision 18).

use std::hint::black_box;
use std::time::{Duration, Instant};

use crate::harness::stats;

/// The largest relative spread between calibrations for the counter to be trusted.
pub const CALIBRATION_TOLERANCE: f64 = 0.001;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockKind {
    Instant,
    Counter,
}

impl ClockKind {
    pub fn label(self) -> &'static str {
        match self {
            ClockKind::Instant => "instant",
            ClockKind::Counter => "counter",
        }
    }
}

/// A clock ready to time samples. `now` returns ticks; `nanos` converts a tick difference.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    kind: ClockKind,
    origin: Instant,
    /// Nanoseconds per tick (1 for `Instant`, whose ticks are nanoseconds since `origin`).
    ns_per_tick: f64,
}

impl Clock {
    pub fn instant() -> Clock {
        Clock {
            kind: ClockKind::Instant,
            origin: Instant::now(),
            ns_per_tick: 1.0,
        }
    }

    pub fn kind(&self) -> ClockKind {
        self.kind
    }

    pub fn ns_per_tick(&self) -> f64 {
        self.ns_per_tick
    }

    #[inline(always)]
    pub fn now(&self) -> u64 {
        match self.kind {
            ClockKind::Instant => self.origin.elapsed().as_nanos() as u64,
            ClockKind::Counter => crossdb_sys::clock::read(),
        }
    }

    /// Nanoseconds between two readings of this clock.
    #[inline(always)]
    pub fn nanos(&self, start: u64, end: u64) -> f64 {
        end.saturating_sub(start) as f64 * self.ns_per_tick
    }
}

/// One clock's measured properties.
#[derive(Debug, Clone)]
pub struct ClockMeasure {
    pub kind: ClockKind,
    /// Why it can't be used, if it can't.
    pub unusable: Option<String>,
    /// Median cost of one read, in nanoseconds.
    pub read_ns: f64,
    /// Median of the smallest non-zero step between consecutive reads, in nanoseconds.
    pub resolution_ns: f64,
    /// For the counter: its rate, and the spread between calibrations.
    pub ticks_per_ns: Option<f64>,
    pub calibration_spread: Option<f64>,
}

/// Both clocks' measurements and the chosen one.
#[derive(Debug, Clone)]
pub struct ClockReport {
    pub instant: ClockMeasure,
    pub counter: ClockMeasure,
    pub chosen: ClockKind,
}

impl ClockReport {
    pub fn chosen_measure(&self) -> &ClockMeasure {
        match self.chosen {
            ClockKind::Instant => &self.instant,
            ClockKind::Counter => &self.counter,
        }
    }
}

/// Reads `clock` `reads` times in a loop and returns nanoseconds per read (timed by `Instant`, whose own two reads
/// are spread over the whole loop).
fn read_cost(clock: &Clock, reads: u32) -> f64 {
    let t = Instant::now();
    for _ in 0..reads {
        black_box(clock.now());
    }
    t.elapsed().as_nanos() as f64 / f64::from(reads)
}

/// The smallest non-zero step between consecutive reads, in ticks, over `reads` reads.
fn smallest_step(clock: &Clock, reads: u32) -> u64 {
    let mut last = clock.now();
    let mut best = u64::MAX;
    for _ in 0..reads {
        let t = clock.now();
        if t > last {
            best = best.min(t - last);
        }
        last = t;
    }
    best
}

/// Counter ticks per nanosecond over a `window` measured by `Instant`.
fn calibrate_once(window: Duration) -> f64 {
    let (i0, c0) = (Instant::now(), crossdb_sys::clock::read());
    while i0.elapsed() < window {
        std::hint::spin_loop();
    }
    let (c1, i1) = (crossdb_sys::clock::read(), Instant::now());
    (c1 - c0) as f64 / (i1 - i0).as_nanos() as f64
}

fn measure(clock: &Clock, rounds: usize) -> (f64, f64) {
    let reads: Vec<f64> = (0..rounds).map(|_| read_cost(clock, 200_000)).collect();
    let steps: Vec<f64> = (0..rounds)
        .map(|_| smallest_step(clock, 200_000) as f64 * clock.ns_per_tick)
        .collect();
    (
        stats::quantile(&stats::sorted(&reads), 0.5),
        stats::quantile(&stats::sorted(&steps), 0.5),
    )
}

/// Measures both clocks and chooses the faster usable one. `window` is each calibration's length; the runner uses
/// 50 ms, tests less.
pub fn choose(window: Duration) -> (Clock, ClockReport) {
    let instant_clock = Clock::instant();
    let (read_ns, resolution_ns) = measure(&instant_clock, 7);
    let instant = ClockMeasure {
        kind: ClockKind::Instant,
        unusable: None,
        read_ns,
        resolution_ns,
        ticks_per_ns: None,
        calibration_spread: None,
    };

    let mut counter = ClockMeasure {
        kind: ClockKind::Counter,
        unusable: None,
        read_ns: f64::NAN,
        resolution_ns: f64::NAN,
        ticks_per_ns: None,
        calibration_spread: None,
    };
    let mut counter_clock = None;
    match crossdb_sys::clock::invariant() {
        Err(why) => counter.unusable = Some(why.to_string()),
        Ok(()) => {
            let rates = stats::sorted(&(0..5).map(|_| calibrate_once(window)).collect::<Vec<_>>());
            let rate = stats::quantile(&rates, 0.5);
            let spread = (rates[rates.len() - 1] - rates[0]) / rate;
            counter.ticks_per_ns = Some(rate);
            counter.calibration_spread = Some(spread);
            if !(rate > 0.0 && rate.is_finite()) {
                counter.unusable = Some(format!("calibration gave {rate} ticks per ns"));
            } else {
                let clock = Clock {
                    kind: ClockKind::Counter,
                    origin: instant_clock.origin,
                    ns_per_tick: 1.0 / rate,
                };
                let (read_ns, resolution_ns) = measure(&clock, 7);
                counter.read_ns = read_ns;
                counter.resolution_ns = resolution_ns;
                if spread > CALIBRATION_TOLERANCE {
                    counter.unusable = Some(format!(
                        "calibrations disagree by {:.3}% (limit {:.1}%)",
                        spread * 100.0,
                        CALIBRATION_TOLERANCE * 100.0
                    ));
                } else {
                    counter_clock = Some(clock);
                }
            }
        }
    }

    let (clock, chosen) = match counter_clock {
        Some(c) if counter.read_ns < instant.read_ns => (c, ClockKind::Counter),
        _ => (instant_clock, ClockKind::Instant),
    };
    (
        clock,
        ClockReport {
            instant,
            counter,
            chosen,
        },
    )
}

impl ClockMeasure {
    /// `clock=<kind> usable=<bool> read_ns=.. resolution_ns=.. [ticks_per_ns=.. spread=..] [reason=".."]`.
    pub fn kv(&self) -> String {
        let mut s = format!(
            "clock={} usable={} read_ns={:.2} resolution_ns={:.2}",
            self.kind.label(),
            self.unusable.is_none(),
            self.read_ns,
            self.resolution_ns
        );
        if let (Some(r), Some(sp)) = (self.ticks_per_ns, self.calibration_spread) {
            s += &format!(" ticks_per_ns={r:.6} calibration_spread={sp:.6}");
        }
        if let Some(why) = &self.unusable {
            s += &format!(" reason=\"{why}\"");
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_clocks_are_measured_and_the_chosen_one_is_usable() {
        let (clock, report) = choose(Duration::from_millis(5));
        assert_eq!(clock.kind(), report.chosen);
        let m = report.chosen_measure();
        assert!(m.unusable.is_none());
        assert!(m.read_ns > 0.0 && m.read_ns < 10_000.0, "{}", m.kv());
        assert!(m.resolution_ns > 0.0, "{}", m.kv());
        if report.chosen == ClockKind::Counter {
            assert!(report.counter.read_ns < report.instant.read_ns);
        }
    }

    #[test]
    fn the_chosen_clock_agrees_with_instant() {
        let (clock, _) = choose(Duration::from_millis(5));
        let (a, i0) = (clock.now(), Instant::now());
        std::thread::sleep(Duration::from_millis(20));
        let (b, i1) = (clock.now(), Instant::now());
        let ours = clock.nanos(a, b);
        let theirs = (i1 - i0).as_nanos() as f64;
        assert!(
            (ours / theirs - 1.0).abs() < 0.02,
            "{ours} ns against Instant's {theirs} ns"
        );
    }
}
