//! The co-access tracker (DB 18 decisions 36 and 153 to 157). It samples 1 in N transactions and, from each sampled
//! transaction's read trace, counts the pairs of leaves read one after another and, per record, its reads and how
//! many came with records outside its leaf. Both are Space-Saving summaries (Metwally, Agrawal and El Abbadi, ICDT
//! 2005) of a fixed number of counters, halved every so many sampled transactions. Nothing is written to disk
//! (decision 156): a restart starts the summaries afresh.
//!
//! A pair is unordered: leaves `a` then `b` and `b` then `a` count as one pair, kept as `(min, max)`. A record's drift
//! is `with_other / reads`; a record outside the summary has none (decision 157).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crossdb_access::{Notes, TraceSink};
use crossdb_page::PageId;

/// How the tracker samples and how much it keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackerOptions {
    /// 1 in this many transactions is sampled (decision 36). Default 64.
    pub sample_every: u64,
    /// Counters in each summary (decision 154). Default 4,096.
    pub capacity: usize,
    /// Counts are halved every this many sampled transactions (decision 155). Default 10,000.
    pub age_every: u64,
}

impl Default for TrackerOptions {
    fn default() -> TrackerOptions {
        TrackerOptions {
            sample_every: 64,
            capacity: 4096,
            age_every: 10_000,
        }
    }
}

/// One counter of a Space-Saving summary: the count, its overestimate bound, and a second count kept with it (a
/// record's reads with another leaf).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Counter {
    count: u64,
    error: u64,
    extra: u64,
}

/// A Space-Saving summary of at most `capacity` keys. A key not held replaces the key with the smallest count (ties
/// to the smallest key, so the summary is deterministic) and takes that count plus one as its count, the old count as
/// its error.
#[derive(Debug, Clone)]
struct SpaceSaving<K: Ord + Copy> {
    capacity: usize,
    counters: BTreeMap<K, Counter>,
}

impl<K: Ord + Copy> SpaceSaving<K> {
    fn new(capacity: usize) -> SpaceSaving<K> {
        SpaceSaving {
            capacity,
            counters: BTreeMap::new(),
        }
    }

    fn add(&mut self, key: K, extra: bool) {
        let extra = u64::from(extra);
        if let Some(c) = self.counters.get_mut(&key) {
            c.count += 1;
            c.extra += extra;
            return;
        }
        if self.counters.len() < self.capacity {
            self.counters.insert(
                key,
                Counter {
                    count: 1,
                    error: 0,
                    extra,
                },
            );
            return;
        }
        let Some((&victim, &min)) = self.counters.iter().min_by_key(|(k, c)| (c.count, **k)) else {
            return;
        };
        self.counters.remove(&victim);
        self.counters.insert(
            key,
            Counter {
                count: min.count + 1,
                error: min.count,
                extra,
            },
        );
    }

    /// Halves every count; counters left at zero are dropped.
    /// Sets the capacity, keeping the `capacity` most frequent keys (ties by key) when it shrinks.
    fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity.max(1);
        if self.counters.len() > self.capacity {
            let mut all: Vec<(K, Counter)> =
                std::mem::take(&mut self.counters).into_iter().collect();
            all.sort_by(|a, b| b.1.count.cmp(&a.1.count).then(a.0.cmp(&b.0)));
            all.truncate(self.capacity);
            self.counters = all.into_iter().collect();
        }
    }

    fn halve(&mut self) {
        for c in self.counters.values_mut() {
            c.count /= 2;
            c.error /= 2;
            c.extra = (c.extra / 2).min(c.count);
        }
        self.counters.retain(|_, c| c.count > 0);
    }
}

/// A pair of leaves read one after another, and how often.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairCount {
    /// The pair, smaller page ID first.
    pub leaves: (PageId, PageId),
    /// The count, at most `error` above the true count.
    pub count: u64,
    pub error: u64,
}

/// A record's sampled reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordCount {
    pub uid: u64,
    /// Reads, at most `error` above the true count.
    pub reads: u64,
    pub error: u64,
    /// Reads in a transaction that also read another leaf.
    pub with_other: u64,
}

impl RecordCount {
    /// The record's drift: the share of its reads that came with records outside its leaf.
    pub fn drift(&self) -> f64 {
        if self.reads == 0 {
            0.0
        } else {
            self.with_other as f64 / self.reads as f64
        }
    }
}

struct State {
    pairs: SpaceSaving<(PageId, PageId)>,
    records: SpaceSaving<u64>,
    sampled: u64,
}

/// The co-access tracker. Install it on an engine with `Engine::set_trace_sink`.
pub struct Tracker {
    options: TrackerOptions,
    begun: AtomicU64,
    state: Mutex<State>,
    /// Where sampled reads also go, scaled by `sample_every` (DB 18 decision 164).
    forecaster: Option<Arc<crate::forecast::Forecaster>>,
}

impl Tracker {
    pub fn new(options: TrackerOptions) -> Tracker {
        Tracker {
            options,
            begun: AtomicU64::new(0),
            state: Mutex::new(State {
                pairs: SpaceSaving::new(options.capacity),
                records: SpaceSaving::new(options.capacity),
                sampled: 0,
            }),
            forecaster: None,
        }
    }

    /// A tracker that also hands each sampled transaction's leaf reads to `forecaster`, each counted `sample_every`
    /// times (decision 164).
    pub fn with_forecaster(
        options: TrackerOptions,
        forecaster: Arc<crate::forecast::Forecaster>,
    ) -> Tracker {
        Tracker {
            forecaster: Some(forecaster),
            ..Tracker::new(options)
        }
    }

    pub fn options(&self) -> TrackerOptions {
        self.options
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many sampled transactions the summaries have seen.
    pub fn sampled(&self) -> u64 {
        self.state().sampled
    }

    /// The pairs held, most frequent first (ties by pair).
    pub fn pairs(&self) -> Vec<PairCount> {
        let mut out: Vec<PairCount> = self
            .state()
            .pairs
            .counters
            .iter()
            .map(|(&leaves, c)| PairCount {
                leaves,
                count: c.count,
                error: c.error,
            })
            .collect();
        out.sort_by(|a, b| b.count.cmp(&a.count).then(a.leaves.cmp(&b.leaves)));
        out
    }

    /// The records held, most read first (ties by UID).
    pub fn records(&self) -> Vec<RecordCount> {
        let mut out: Vec<RecordCount> = self
            .state()
            .records
            .counters
            .iter()
            .map(|(&uid, c)| RecordCount {
                uid,
                reads: c.count,
                error: c.error,
                with_other: c.extra,
            })
            .collect();
        out.sort_by(|a, b| b.reads.cmp(&a.reads).then(a.uid.cmp(&b.uid)));
        out
    }

    /// Record `uid`'s drift; 0 for a record outside the summary (decision 157).
    pub fn drift(&self, uid: u64) -> f64 {
        self.state().records.counters.get(&uid).map_or(0.0, |c| {
            RecordCount {
                uid,
                reads: c.count,
                error: c.error,
                with_other: c.extra,
            }
            .drift()
        })
    }

    /// The summaries' size in memory, counted as 32 bytes per counter (decision 154), for the memory cap.
    pub fn memory_bytes(&self) -> u64 {
        let s = self.state();
        32 * (s.pairs.counters.len() + s.records.counters.len()) as u64
    }

    /// Ages the summaries now, as at the end of an aging period: every count is halved and keys that reach zero are
    /// dropped. The memory cap's first cut (decision 183).
    pub fn age(&self) {
        let mut s = self.state();
        s.pairs.halve();
        s.records.halve();
    }

    /// The summaries' capacity now: `options().capacity` unless the memory cap has cut it.
    pub fn capacity(&self) -> usize {
        self.state().pairs.capacity
    }

    /// Halves the summaries' capacity, keeping the most frequent keys: the memory cap's second cut (decision 183).
    pub fn shrink(&self) {
        let mut s = self.state();
        let c = (s.pairs.capacity / 2).max(1);
        s.pairs.set_capacity(c);
        s.records.set_capacity(c);
    }

    /// Doubles the summaries' capacity, up to `options().capacity`, once usage is back under the cap.
    pub fn grow(&self) {
        let mut s = self.state();
        let c = s
            .pairs
            .capacity
            .saturating_mul(2)
            .min(self.options.capacity.max(1));
        s.pairs.set_capacity(c);
        s.records.set_capacity(c);
    }

    /// Forgets records `uids` and every pair with a leaf in `leaves`: after a re-placement moved them, their counts
    /// describe a layout that is gone (decision 175).
    pub fn forget(&self, uids: &[u64], leaves: &[PageId]) {
        let mut s = self.state();
        let uids: std::collections::BTreeSet<u64> = uids.iter().copied().collect();
        let leaves: std::collections::BTreeSet<PageId> = leaves.iter().copied().collect();
        s.records.counters.retain(|uid, _| !uids.contains(uid));
        s.pairs
            .counters
            .retain(|(a, b), _| !leaves.contains(a) && !leaves.contains(b));
    }

    /// Adds one sampled transaction's notes.
    pub fn add(&self, notes: &Notes) {
        let mut s = self.state();
        for w in notes.leaves.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a != b {
                s.pairs.add((a.min(b), a.max(b)), false);
            }
        }
        for &(uid, leaf) in &notes.records {
            let other = notes.leaves.iter().any(|&l| l != leaf);
            s.records.add(uid, other);
        }
        s.sampled += 1;
        if self.options.age_every > 0 && s.sampled.is_multiple_of(self.options.age_every) {
            s.pairs.halve();
            s.records.halve();
        }
    }
}

impl TraceSink for Tracker {
    fn sample(&self) -> bool {
        let n = self.begun.fetch_add(1, Ordering::Relaxed);
        self.options.sample_every > 0 && n.is_multiple_of(self.options.sample_every)
    }

    fn finish(&self, notes: Notes) {
        if let Some(f) = &self.forecaster {
            f.add_reads(&notes, self.options.sample_every.max(1));
        }
        self.add(&notes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(n: u64) -> PageId {
        PageId::new(14, n).unwrap()
    }

    #[test]
    fn space_saving_keeps_the_heaviest_keys_within_its_error_bound() {
        let mut s = SpaceSaving::new(3);
        for (k, times) in [(1u64, 50), (2, 30), (3, 20), (4, 1), (5, 1), (6, 1)] {
            for _ in 0..times {
                s.add(k, false);
            }
        }
        // The three heavy keys stay; light keys churn through the smallest counter.
        assert!(s.counters.contains_key(&1) && s.counters.contains_key(&2));
        for (k, c) in &s.counters {
            let truth = [50, 30, 20, 1, 1, 1][*k as usize - 1];
            assert!(c.count >= truth && c.count - c.error <= truth, "{k}: {c:?}");
        }
        s.halve();
        assert_eq!(s.counters[&1].count, 25);
    }

    #[test]
    fn pairs_are_unordered_and_drift_counts_reads_with_another_leaf() {
        let t = Tracker::new(TrackerOptions {
            sample_every: 1,
            capacity: 16,
            age_every: 0,
        });
        t.add(&Notes {
            leaves: vec![page(1), page(2), page(1)],
            records: vec![(10, page(1)), (11, page(2))],
        });
        t.add(&Notes {
            leaves: vec![page(3)],
            records: vec![(10, page(3))],
        });
        assert_eq!(
            t.pairs(),
            [PairCount {
                leaves: (page(1), page(2)),
                count: 2,
                error: 0
            }]
        );
        assert_eq!(t.drift(10), 0.5);
        assert_eq!(t.drift(11), 1.0);
        assert_eq!(t.drift(12), 0.0);
        assert_eq!(t.sampled(), 2);
        assert_eq!(t.memory_bytes(), 32 * 3);
    }

    #[test]
    fn sampling_takes_one_in_n_and_aging_halves() {
        let t = Tracker::new(TrackerOptions {
            sample_every: 4,
            capacity: 16,
            age_every: 2,
        });
        let taken = (0..12).filter(|_| t.sample()).count();
        assert_eq!(taken, 3);
        for _ in 0..4 {
            t.add(&Notes {
                leaves: vec![page(1), page(2)],
                records: vec![],
            });
        }
        // 1, 2 → halved to 1, 2, 3 → 4, halved to 2.
        assert_eq!(t.pairs()[0].count, 1);
    }
}
