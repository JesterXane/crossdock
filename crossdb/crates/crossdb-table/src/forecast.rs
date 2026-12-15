//! Per-leaf forecasts (DB 18 decisions 38 and 162 to 167): Holt's linear trend method (double exponential smoothing;
//! Holt, "Forecasting seasonals and trends by exponentially weighted moving averages", 1957, reprinted in the
//! International Journal of Forecasting 20(1), 2004) over each active leaf's write and read rates, for the
//! scheduler (decision 39).
//!
//! **Periods.** A period ends every `period_commits` committed write transactions (decision 162); no clock is
//! involved. Each committed write transaction's per-leaf counts arrive through [`WriteSink`] (inserts, deletes and
//! net inserted bytes, counted on every write by the tree code); reads arrive from the co-access tracker's sampled
//! traces, each leaf read counted `sample_every` times (decision 164).
//!
//! **Smoothing.** At the end of a period each forecast leaf's four rates (inserts, deletes, net bytes, reads) are
//! updated with that period's counts, zero for a rate with none:
//!
//! - one-step forecast `f = ℓ + b`;
//! - error `e ← α·|x − f| + (1 − α)·e` (decision 166);
//! - level `ℓ' = α·x + (1 − α)·(ℓ + b)`;
//! - trend `b ← β·(ℓ' − ℓ) + (1 − β)·b`.
//!
//! A rate starts with `ℓ` at its first period's count and `b = 0`. The defaults are α = 0.3 and β = 0.1
//! (decision 165).
//!
//! **Leaves.** A leaf enters at the end of the first period in which it was written or read, while fewer than
//! `capacity` leaves are forecast (default 65,536; a leaf that finds the map full waits for room), and leaves after
//! `idle_periods` periods in a row with no activity (default 8) (decision 163).
//!
//! **Time to full** is a leaf's room (its reclaimable bytes, or a compressed leaf's free delta area) divided by its
//! forecast net bytes per period; a leaf whose net bytes are not forecast to grow never fills (decision 38).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use crossdb_access::{AccessError, LeafWrites, Notes, Pages, WriteSink, leaf_room};
use crossdb_page::PageId;
use crossdb_sys::events::{Event, EventSink};

/// The forecasts' options (decisions 162, 163 and 165), engine options.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ForecastOptions {
    /// Committed write transactions per period. Default 1,000.
    pub period_commits: u64,
    /// The most leaves forecast at once. Default 65,536.
    pub capacity: usize,
    /// Periods in a row with no activity after which a leaf is dropped. Default 8.
    pub idle_periods: u32,
    /// The level's smoothing factor α, in (0, 1]. Default 0.3.
    pub alpha: f64,
    /// The trend's smoothing factor β, in [0, 1]. Default 0.1.
    pub beta: f64,
}

impl Default for ForecastOptions {
    fn default() -> ForecastOptions {
        ForecastOptions {
            period_commits: 1_000,
            capacity: 65_536,
            idle_periods: 8,
            alpha: 0.3,
            beta: 0.1,
        }
    }
}

/// One rate's Holt state.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Holt {
    pub level: f64,
    pub trend: f64,
    /// The smoothed one-step absolute error (decision 166).
    pub error: f64,
    started: bool,
}

impl Holt {
    /// The forecast for the next period.
    pub fn forecast(&self) -> f64 {
        self.level + self.trend
    }

    /// Takes one period's count `x`.
    pub fn update(&mut self, x: f64, alpha: f64, beta: f64) {
        if !self.started {
            *self = Holt {
                level: x,
                trend: 0.0,
                error: 0.0,
                started: true,
            };
            return;
        }
        let f = self.forecast();
        self.error = alpha * (x - f).abs() + (1.0 - alpha) * self.error;
        let previous = self.level;
        self.level = alpha * x + (1.0 - alpha) * f;
        self.trend = beta * (self.level - previous) + (1.0 - beta) * self.trend;
    }
}

/// One leaf's forecasts, per period.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LeafForecast {
    pub inserts: Holt,
    pub deletes: Holt,
    /// Net inserted bytes: bytes inserted minus bytes freed.
    pub net_bytes: Holt,
    pub reads: Holt,
    /// Periods in a row with no activity.
    pub idle: u32,
    /// The root of the tree the leaf was last written in; `None` for a leaf only read so far.
    pub tree: Option<PageId>,
}

impl LeafForecast {
    /// Periods until a leaf with `room` free bytes fills, at the forecast net bytes per period; `None` when the net
    /// bytes are not forecast to grow.
    pub fn periods_to_full(&self, room: usize) -> Option<f64> {
        let rate = self.net_bytes.forecast();
        (rate > 0.0).then(|| room as f64 / rate)
    }
}

/// One period's counts for a leaf.
#[derive(Debug, Clone, Copy, Default)]
struct Counts {
    tree: Option<PageId>,
    inserts: u64,
    deletes: u64,
    net_bytes: i64,
    reads: u64,
}

struct State {
    leaves: BTreeMap<PageId, LeafForecast>,
    current: BTreeMap<PageId, Counts>,
    commits: u64,
    periods: u64,
    /// Bumped by [`Forecaster::wake`].
    woken: u64,
}

/// The forecaster. Install it on an engine with `Engine::set_write_sink`, and give it the tracker's reads with
/// [`crate::Tracker::with_forecaster`].
pub struct Forecaster {
    options: ForecastOptions,
    state: Mutex<State>,
    /// Signalled at each period's end, for the scheduler's wakeups (decision 169).
    period_end: Condvar,
    /// Where fallback splits are reported while the scheduler is on (decision 184).
    fallback: Mutex<Option<Fallback>>,
    /// Writes and fallback splits counted while the scheduler was on.
    counted_writes: AtomicU64,
    fallbacks: AtomicU64,
}

/// The scheduler's switch and the event sink, for fallback splits.
struct Fallback {
    on: Arc<AtomicBool>,
    events: Arc<dyn EventSink>,
}

impl Forecaster {
    pub fn new(options: ForecastOptions) -> Forecaster {
        Forecaster {
            options,
            period_end: Condvar::new(),
            fallback: Mutex::new(None),
            counted_writes: AtomicU64::new(0),
            fallbacks: AtomicU64::new(0),
            state: Mutex::new(State {
                leaves: BTreeMap::new(),
                current: BTreeMap::new(),
                commits: 0,
                periods: 0,
                woken: 0,
            }),
        }
    }

    pub fn options(&self) -> ForecastOptions {
        self.options
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many periods have ended.
    pub fn periods(&self) -> u64 {
        self.state().periods
    }

    /// Waits until more than `seen` periods have ended, [`Forecaster::wake`] is called, or `timeout` passes, and returns the periods ended (decision
    /// 169).
    pub fn wait_period(&self, seen: u64, timeout: Duration) -> u64 {
        let s = self.state();
        let woken = s.woken;
        let (s, _) = self
            .period_end
            .wait_timeout_while(s, timeout, |s| s.periods <= seen && s.woken == woken)
            .unwrap_or_else(PoisonError::into_inner);
        s.periods
    }

    /// Wakes every waiter in [`Forecaster::wait_period`], as a period end does: for stopping the scheduler.
    pub fn wake(&self) {
        let mut s = self.state();
        s.woken += 1;
        self.period_end.notify_all();
    }

    /// Leaf `leaf`'s forecasts; `None` when it is not forecast.
    pub fn leaf(&self, leaf: PageId) -> Option<LeafForecast> {
        self.state().leaves.get(&leaf).copied()
    }

    /// Every forecast leaf, by page ID.
    pub fn leaves(&self) -> Vec<(PageId, LeafForecast)> {
        self.state()
            .leaves
            .iter()
            .map(|(&id, &f)| (id, f))
            .collect()
    }

    /// Periods until leaf `leaf` fills (decision 38), reading its room through `p`; `None` when it is not forecast,
    /// is no longer a leaf, or is not forecast to grow.
    pub fn periods_to_full<P: Pages>(
        &self,
        p: &P,
        leaf: PageId,
    ) -> Result<Option<f64>, AccessError> {
        let Some(f) = self.leaf(leaf) else {
            return Ok(None);
        };
        Ok(leaf_room(p, leaf)?.and_then(|room| f.periods_to_full(room)))
    }

    /// The forecasts' size in memory, for the memory cap (decision 163): each forecast leaf and each leaf counted in
    /// the open period, at their in-memory sizes plus 32 bytes of map overhead each.
    pub fn memory_bytes(&self) -> u64 {
        let s = self.state();
        let leaf = (size_of::<PageId>() + size_of::<LeafForecast>() + 32) as u64;
        let counts = (size_of::<PageId>() + size_of::<Counts>() + 32) as u64;
        leaf * s.leaves.len() as u64 + counts * s.current.len() as u64
    }

    /// Adds sampled reads: each leaf in `notes` counts as `scale` reads (the tracker's `sample_every`).
    pub fn add_reads(&self, notes: &Notes, scale: u64) {
        let mut s = self.state();
        for &leaf in &notes.leaves {
            let c = s.current.entry(leaf).or_default();
            c.reads = c.reads.saturating_add(scale);
        }
    }

    /// Adds one committed write transaction's counts, ending the period when it is the period's last.
    /// Reports fallback splits to `events` while `on` is set: the scheduler's switch (decision 184). A later call
    /// replaces an earlier one.
    pub fn attach(&self, on: Arc<AtomicBool>, events: Arc<dyn EventSink>) {
        *self.fallback.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Fallback { on, events });
    }

    /// Writes counted while the scheduler was on.
    pub fn counted_writes(&self) -> u64 {
        self.counted_writes.load(Ordering::Relaxed)
    }

    /// Fallback splits: ordinary splits under a user's write while the scheduler was on (decision 184).
    pub fn fallbacks(&self) -> u64 {
        self.fallbacks.load(Ordering::Relaxed)
    }

    /// Fallback splits per million counted writes; 0 before any write.
    pub fn fallbacks_per_million(&self) -> u64 {
        let w = self.counted_writes();
        if w == 0 {
            return 0;
        }
        (u128::from(self.fallbacks()) * 1_000_000 / u128::from(w)) as u64
    }

    /// Counts a commit's writes and splits for the fallback rate, and emits one event per split leaf.
    fn count_fallbacks(&self, counts: &BTreeMap<PageId, LeafWrites>, forecast: &[bool]) {
        let hook = self.fallback.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(h) = hook.as_ref().filter(|h| h.on.load(Ordering::Acquire)) else {
            return;
        };
        let writes: u64 = counts
            .values()
            .map(|w| w.inserts + w.updates + w.deletes)
            .sum();
        self.counted_writes.fetch_add(writes, Ordering::Relaxed);
        for ((&leaf, w), &forecast) in counts.iter().zip(forecast) {
            if w.splits == 0 {
                continue;
            }
            self.fallbacks.fetch_add(w.splits, Ordering::Relaxed);
            h.events.emit(&Event::BtreeSplitFallback {
                leaf: leaf.raw(),
                tree: w.tree.map_or(0, PageId::raw),
                splits: w.splits,
                forecast,
                per_million: self.fallbacks_per_million(),
            });
        }
    }

    pub fn add_commit(&self, counts: &BTreeMap<PageId, LeafWrites>) {
        let forecast: Vec<bool> = {
            let s = self.state();
            counts.keys().map(|l| s.leaves.contains_key(l)).collect()
        };
        self.count_fallbacks(counts, &forecast);
        let mut s = self.state();
        for (&leaf, w) in counts {
            let c = s.current.entry(leaf).or_default();
            c.tree = w.tree.or(c.tree);
            c.inserts = c.inserts.saturating_add(w.inserts);
            c.deletes = c.deletes.saturating_add(w.deletes);
            c.net_bytes = c.net_bytes.saturating_add(w.net_bytes);
        }
        s.commits += 1;
        if self.options.period_commits > 0 && s.commits.is_multiple_of(self.options.period_commits)
        {
            self.end_period(&mut s);
        }
    }

    fn end_period(&self, s: &mut State) {
        let (alpha, beta) = (self.options.alpha, self.options.beta);
        let current = std::mem::take(&mut s.current);
        let idle_limit = self.options.idle_periods;
        s.leaves.retain(|leaf, f| {
            let c = current.get(leaf).copied().unwrap_or_default();
            let active = c.inserts + c.deletes + c.reads > 0 || c.net_bytes != 0;
            f.idle = if active { 0 } else { f.idle + 1 };
            f.tree = c.tree.or(f.tree);
            f.inserts.update(c.inserts as f64, alpha, beta);
            f.deletes.update(c.deletes as f64, alpha, beta);
            f.net_bytes.update(c.net_bytes as f64, alpha, beta);
            f.reads.update(c.reads as f64, alpha, beta);
            f.idle < idle_limit.max(1)
        });
        for (leaf, c) in current {
            if s.leaves.len() >= self.options.capacity {
                break;
            }
            if let std::collections::btree_map::Entry::Vacant(v) = s.leaves.entry(leaf) {
                let mut f = LeafForecast {
                    tree: c.tree,
                    ..LeafForecast::default()
                };
                f.inserts.update(c.inserts as f64, alpha, beta);
                f.deletes.update(c.deletes as f64, alpha, beta);
                f.net_bytes.update(c.net_bytes as f64, alpha, beta);
                f.reads.update(c.reads as f64, alpha, beta);
                v.insert(f);
            }
        }
        s.periods += 1;
        self.period_end.notify_all();
    }
}

impl WriteSink for Forecaster {
    fn committed(&self, counts: BTreeMap<PageId, LeafWrites>) {
        self.add_commit(&counts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writes(inserts: u64, net: i64) -> LeafWrites {
        LeafWrites {
            tree: None,
            inserts,
            updates: 0,
            deletes: 0,
            net_bytes: net,
            splits: 0,
        }
    }

    #[test]
    fn holt_follows_a_linear_trend_and_its_error_shrinks() {
        let mut h = Holt::default();
        let mut errors = Vec::new();
        for t in 0..60 {
            h.update(10.0 + 5.0 * f64::from(t), 0.3, 0.1);
            errors.push(h.error);
        }
        // On a straight line the forecast converges to the next point: 10 + 5·60.
        assert!((h.forecast() - 310.0).abs() < 1.0, "{h:?}");
        assert!((h.trend - 5.0).abs() < 0.1, "{h:?}");
        assert!(errors[59] < errors[10], "{errors:?}");
    }

    #[test]
    fn holt_on_a_constant_has_no_trend_or_error() {
        let mut h = Holt::default();
        for _ in 0..20 {
            h.update(7.0, 0.3, 0.1);
        }
        assert_eq!((h.level, h.trend, h.error), (7.0, 0.0, 0.0));
    }

    #[test]
    fn periods_end_by_commit_count_and_idle_leaves_leave() {
        let f = Forecaster::new(ForecastOptions {
            period_commits: 4,
            capacity: 2,
            idle_periods: 2,
            ..ForecastOptions::default()
        });
        let (a, b, c) = (
            PageId::new(12, 1).unwrap(),
            PageId::new(12, 2).unwrap(),
            PageId::new(12, 3).unwrap(),
        );
        // Period 1: a gets 4 inserts of 100 bytes; b and c are read; capacity 2 admits a and b.
        for _ in 0..4 {
            f.add_commit(&BTreeMap::from([(a, writes(1, 100))]));
        }
        f.add_reads(
            &Notes {
                leaves: vec![b, c],
                records: vec![],
            },
            64,
        );
        // The reads land in the open period, period 2; 4 empty commits end it.
        assert_eq!(f.periods(), 1);
        assert_eq!(f.leaf(a).unwrap().inserts.forecast(), 4.0);
        assert_eq!(f.leaf(a).unwrap().net_bytes.forecast(), 400.0);
        for _ in 0..4 {
            f.add_commit(&BTreeMap::new());
        }
        assert_eq!(f.periods(), 2);
        assert_eq!(f.leaf(a).unwrap().idle, 1);
        assert_eq!(f.leaf(b).unwrap().reads.forecast(), 64.0);
        assert!(f.leaf(c).is_none(), "the map was full");
        assert_eq!(
            f.leaf(a).unwrap().periods_to_full(1_000),
            Some(1_000.0 / f.leaf(a).unwrap().net_bytes.forecast())
        );
        // Two idle periods drop a; b goes idle once.
        for _ in 0..4 {
            f.add_commit(&BTreeMap::new());
        }
        assert!(f.leaf(a).is_none());
        assert_eq!(f.leaf(b).unwrap().idle, 1);
        assert!(f.memory_bytes() > 0);
    }

    #[test]
    fn a_shrinking_leaf_never_fills() {
        let f = LeafForecast {
            net_bytes: Holt {
                level: -10.0,
                ..Holt::default()
            },
            ..LeafForecast::default()
        };
        assert_eq!(f.periods_to_full(500), None);
    }
}
