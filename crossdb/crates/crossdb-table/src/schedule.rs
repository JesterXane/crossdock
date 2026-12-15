//! The background scheduler (DB 18 decisions 39 and 168 to 175): one thread that turns the forecasts and the
//! co-access tracker into physical changes, each a short system transaction of its own.
//!
//! **Jobs** (decision 168):
//!
//! - **Pre-split** an uncompressed leaf forecast to fill soon: when `(room − net-bytes error) / forecast net bytes`
//!   is under `presplit_periods` periods (default 2), it is split at its byte midpoint (decision 172).
//! - **Merge the change buffer** of a compressed leaf forecast to fill its delta area soon: when its free delta bytes
//!   divided by `(forecast inserts + deletes) × mean entry bytes` is under `merge_periods` periods (default 2).
//! - **Compress cold leaves**: a sweep walks every tree's leaves left to right, `sweep_leaves` per step (default
//!   64), and compresses the first run of at least two uncompressed, non-empty leaves the forecasts do not hold
//!   (no activity for at least `idle_periods`), up to `compress_run` leaves (default 8). It resumes there at the next
//!   step, tree after tree (decision 173).
//! - **Re-place** a placement-group region: the record with the highest tracker drift of at least `drift` (default
//!   0.5) seen at least `drift_reads` times (default 8) starts the region (decision 175); at most one per wake. The
//!   tracker then forgets the region's records and leaves, whose counts describe a layout that is gone.
//! - **Rebuild a CSR region** of an adjacency index the scheduler was given ([`Scheduler::add_adjacency`]): when the
//!   region's delta entries reach `csr_delta_ratio` of the neighbours its CSR pages hold (default 1/8), and at least
//!   `csr_delta_min` (default 64), its lists are rewritten with the delta merged in (decisions 49 and 239). It emits
//!   `graph.csr_rebuilt`.
//!
//! **Order** (decision 171): each due job's urgency is in periods (lower is sooner); compression and re-placement
//! have a fixed low priority, as does a CSR rebuild. Ties go to the job kind (pre-split, merge, CSR rebuild, re-place,
//! compress), then the page ID (for a CSR rebuild, the region's first source).
//!
//! **Wakeups** (decisions 169 and 174): the thread wakes at each forecast period's end, and when none has ended for
//! `idle_timer` (default 10 seconds), and runs the due jobs while its token bucket allows.
//!
//! **Budget** (decisions 39 and 170): a token bucket holds seconds of work. It refills at `cpu_share` of the
//! monotonic time passed (default 0.10: a tenth of one core) up to `burst` (default 100 ms), and each step's
//! monotonic elapsed time is charged to it. The standard library has no per-thread CPU clock, so a step's elapsed
//! time stands in for its CPU time: an upper bound when the step does not wait.
//!
//! **Writer:** each step begins an ordinary write transaction, so it waits its turn in the writer queue behind user
//! writers and holds the writer for one bounded step; a user writer waits behind at most the one step running. A
//! step's transaction is [`crossdb_txn::WriteTxn::uncounted`]: the scheduler's commits are not the workload, so they
//! do not end forecast periods.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossdb_access::{Adjacency, Object, ObjectDirectory, ObjectKind, Pages, QuietMut, leaf_info};
use crossdb_diag::Telemetry;
use crossdb_diag::metrics::{Counter, Gauge};
use crossdb_page::PageId;
use crossdb_page::csr::Direction as CsrDirection;
use crossdb_sys::events::Event;
use crossdb_txn::Engine;

use crate::error::TableError;
use crate::forecast::Forecaster;
use crate::journal::{Entry, EntryKind, Inverse, Journal, JournalOptions};
use crate::placement::{PlaceOptions, PlacementGroup};
use crate::track::Tracker;

/// The scheduler's options (decisions 170 to 175), engine options.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScheduleOptions {
    /// Pre-split a leaf forecast to fill within this many periods. Default 2.
    pub presplit_periods: f64,
    /// Merge a change buffer forecast to fill within this many periods. Default 2.
    pub merge_periods: f64,
    /// Leaves the cold sweep looks at per step. Default 64.
    pub sweep_leaves: usize,
    /// The most leaves one compression takes. Default 8.
    pub compress_run: usize,
    /// The least tracker drift that makes a record's region due for re-placement. Default 0.5.
    pub drift: f64,
    /// The fewest sampled reads of such a record. Default 8.
    pub drift_reads: u64,
    /// The longest the thread sleeps without a period ending. Default 10 seconds.
    pub idle_timer: Duration,
    /// The share of one core the scheduler may use. Default 0.10.
    pub cpu_share: f64,
    /// The most work the token bucket holds. Default 100 ms.
    pub burst: Duration,
    /// Re-placement's options.
    pub place: PlaceOptions,
    /// A CSR region is due for a rebuild when its delta entries reach this share of the neighbours its pages hold.
    /// Default 0.125.
    pub csr_delta_ratio: f64,
    /// And hold at least this many entries. Default 64.
    pub csr_delta_min: u64,
}

impl Default for ScheduleOptions {
    fn default() -> ScheduleOptions {
        ScheduleOptions {
            presplit_periods: 2.0,
            merge_periods: 2.0,
            sweep_leaves: 64,
            compress_run: 8,
            drift: 0.5,
            drift_reads: 8,
            idle_timer: Duration::from_secs(10),
            cpu_share: 0.10,
            burst: Duration::from_millis(100),
            place: PlaceOptions::default(),
            csr_delta_ratio: 0.125,
            csr_delta_min: 64,
        }
    }
}

/// A job's kind, in tie-break order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JobKind {
    Presplit,
    MergeDeltas,
    RebuildCsr,
    Replace,
    Compress,
}

/// What a job works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Leaf `leaf` of the tree `object`.
    Leaf { object: Object, leaf: PageId },
    /// The region of placement group `group` that starts at record `uid`'s leaf.
    Region { group: u64, uid: u64 },
    /// Sources `lo` to `hi` of adjacency index `index`.
    Csr { index: Adjacency, lo: u64, hi: u64 },
    /// The cold-leaf sweep's next step.
    Sweep,
}

/// A due job.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Job {
    pub kind: JobKind,
    /// Periods until it is needed; `f64::INFINITY` for the fixed low priority.
    pub urgency: f64,
    /// The forecast rate that made it due, and that rate's error (decision 179): net bytes per period for a
    /// pre-split, entry bytes written per period for a merge, drift for a re-placement; 0 for the sweep.
    pub rate: f64,
    pub error: f64,
    pub target: Target,
}

impl Job {
    fn page(&self) -> u64 {
        match self.target {
            Target::Leaf { leaf, .. } => leaf.raw(),
            Target::Region { uid, .. } => uid,
            Target::Csr { lo, .. } => lo,
            Target::Sweep => 0,
        }
    }
}

/// A job step that ran.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    pub job: Job,
    /// Whether it changed anything (a stale leaf, or a sweep step with no cold run, changes nothing).
    pub changed: bool,
    /// The pages it wrote or freed: the leaf, the compressed run, or the region's leaves.
    pub pages: Vec<PageId>,
    /// Its monotonic elapsed time.
    pub elapsed: Duration,
    /// Its system transaction's commit LSN; `None` when it changed nothing.
    pub lsn: Option<u64>,
    /// Its journal entry's ID (decision 176); `None` when it changed nothing, so was not journaled.
    pub decision: Option<u64>,
}

/// What a step did, before it is journaled.
struct Step {
    changed: bool,
    pages: Vec<PageId>,
    records: u64,
    lsn: Option<u64>,
    inverse: Inverse,
}

impl Step {
    fn unchanged() -> Step {
        Step {
            changed: false,
            pages: vec![],
            records: 0,
            lsn: None,
            inverse: Inverse::None,
        }
    }
}

/// What an undo found (decision 177).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoOutcome {
    /// The change was undone; the undo's own journal entry.
    Undone { entry: u64 },
    /// The entry changed nothing that needs undoing (a change-buffer merge).
    NothingToUndo,
    /// The entry is already undone.
    AlreadyUndone,
    /// The layout has changed since in a way the inverse can't follow (for example a re-placed record was deleted),
    /// so nothing was changed.
    NoLongerApplies,
    /// The journal no longer holds the entry, or the entry is an undo or a switch.
    NotUndoable,
}

/// The scheduler's token bucket (decision 170): seconds of work, refilled at `share` of the time passed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TokenBucket {
    tokens: f64,
    capacity: f64,
    share: f64,
}

impl TokenBucket {
    /// A full bucket.
    pub fn new(share: f64, burst: Duration) -> TokenBucket {
        let capacity = burst.as_secs_f64();
        TokenBucket {
            tokens: capacity,
            capacity,
            share,
        }
    }

    /// Refills for `passed` monotonic time.
    pub fn refill(&mut self, passed: Duration) {
        self.tokens = (self.tokens + self.share * passed.as_secs_f64()).min(self.capacity);
    }

    /// Whether a step may start: the bucket is not empty or in debt.
    pub fn ready(&self) -> bool {
        self.tokens > 0.0
    }

    /// Charges a step's elapsed time; the bucket may go into debt, which later refills pay off.
    pub fn charge(&mut self, elapsed: Duration) {
        self.tokens -= elapsed.as_secs_f64();
    }

    /// The seconds of work in the bucket; negative in debt.
    pub fn tokens(&self) -> f64 {
        self.tokens
    }
}

/// Where the cold sweep resumes: an object ID and a key in its tree.
#[derive(Debug, Clone, Default)]
struct Cursor {
    object: u64,
    key: Option<Vec<u8>>,
    /// Change-buffer bytes of the leaves passed so far in the current tree (decision 186).
    pass_deltas: u64,
    /// Each tree's change-buffer bytes at the end of its last full pass, by object ID.
    tree_deltas: BTreeMap<u64, u64>,
}

/// Space used against the memory cap (decisions 15 and 181 to 187).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Usage {
    /// Bytes of every allocated table and index page: all allocated pages except the `ALLOC` pages, the Locator's
    /// pages and the anchor.
    pub data_bytes: u64,
    pub locator_bytes: u64,
    /// Change-buffer bytes, as the sweep last counted them.
    pub buffer_bytes: u64,
    pub tracker_bytes: u64,
    pub forecast_bytes: u64,
    pub journal_bytes: u64,
    /// The cap: `EngineOptions::extra_cap` × `data_bytes`.
    pub cap_bytes: u64,
}

impl Usage {
    /// The extra structures' bytes, on disk and in memory.
    pub fn extra_bytes(&self) -> u64 {
        self.locator_bytes
            + self.buffer_bytes
            + self.tracker_bytes
            + self.forecast_bytes
            + self.journal_bytes
    }

    /// Whether the extra structures are over the cap.
    pub fn over(&self) -> bool {
        self.extra_bytes() > self.cap_bytes
    }
}

/// The `crossdb.place.*` gauges.
struct Gauges {
    data: Arc<Gauge>,
    extra: Arc<Gauge>,
    over: Arc<Gauge>,
    fallbacks: Arc<Gauge>,
    csr_rebuilds: Arc<Counter>,
    csr_delta_merged: Arc<Counter>,
}

struct Clock {
    bucket: TokenBucket,
    last: Option<Instant>,
}

/// The scheduler.
pub struct Scheduler {
    engine: Arc<Engine>,
    forecaster: Arc<Forecaster>,
    tracker: Option<Arc<Tracker>>,
    groups: Mutex<Vec<PlacementGroup>>,
    adjacencies: Mutex<Vec<Adjacency>>,
    options: ScheduleOptions,
    cursor: Mutex<Cursor>,
    clock: Mutex<Clock>,
    failures: AtomicU64,
    journal: Arc<Journal>,
    enabled: Arc<AtomicBool>,
    /// Whether the last check found usage over the cap: re-placement waits while it is (decision 185).
    over_cap: AtomicBool,
    gauges: Option<Gauges>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Scheduler {
    pub fn new(
        engine: Arc<Engine>,
        forecaster: Arc<Forecaster>,
        tracker: Option<Arc<Tracker>>,
        options: ScheduleOptions,
    ) -> Scheduler {
        Scheduler {
            engine,
            forecaster,
            tracker,
            groups: Mutex::new(Vec::new()),
            adjacencies: Mutex::new(Vec::new()),
            options,
            cursor: Mutex::new(Cursor::default()),
            clock: Mutex::new(Clock {
                bucket: TokenBucket::new(options.cpu_share, options.burst),
                last: None,
            }),
            failures: AtomicU64::new(0),
            journal: Arc::new(Journal::new(JournalOptions::default())),
            enabled: Arc::new(AtomicBool::new(true)),
            over_cap: AtomicBool::new(false),
            gauges: None,
        }
        .with_switch()
    }

    /// The switch as the engine's options set it (decision 178), shared with the forecaster for fallback splits
    /// (decision 184).
    fn with_switch(self) -> Scheduler {
        self.enabled
            .store(self.engine.options().scheduler, Ordering::Release);
        self.forecaster.attach(
            self.enabled.clone(),
            self.engine.wal().storage().events_arc(),
        );
        self
    }

    /// The same scheduler reporting the `crossdb.place.*` gauges (decision 186) and the `crossdb.graph.csr_*`
    /// counters (decision 59) to `telemetry`.
    pub fn with_telemetry(mut self, telemetry: &Telemetry) -> Scheduler {
        let m = telemetry.metrics();
        self.gauges = Some(Gauges {
            data: m.gauge(
                "crossdb.place.data_bytes",
                "By",
                "Bytes of allocated table and index pages, the memory cap's base.",
            ),
            extra: m.gauge(
                "crossdb.place.extra_bytes",
                "By",
                "Bytes of the predictive tree's extra structures: Locator, change buffers, tracker, forecasts, journal.",
            ),
            over: m.gauge(
                "crossdb.place.over_cap",
                "1",
                "1 while the extra structures are over the memory cap, else 0.",
            ),
            fallbacks: m.gauge(
                "crossdb.place.fallbacks_per_million",
                "{split}",
                "Ordinary splits under user writes per million writes while the scheduler is on.",
            ),
            csr_rebuilds: m.counter(
                "crossdb.graph.csr_rebuilds",
                "{rebuild}",
                "CSR regions the scheduler rebuilt with their delta merged in.",
            ),
            csr_delta_merged: m.counter(
                "crossdb.graph.csr_delta_merged",
                "{entry}",
                "Adjacency delta entries merged into CSR pages by rebuilds.",
            ),
        });
        self
    }

    /// Space used against the memory cap now (decisions 181 and 182).
    pub fn usage(&self) -> Result<Usage, TableError> {
        let (allocated, locator) = {
            let r = self.engine.begin_read();
            let p = r.pages()?;
            (
                crossdb_access::allocated(&p)?,
                crossdb_access::locator_bytes(&p)?,
            )
        };
        let anchor = 1u64 << crossdb_page::header::MIN_CLASS;
        let data_bytes = allocated
            .bytes
            .saturating_sub(allocated.alloc_bytes)
            .saturating_sub(locator)
            .saturating_sub(anchor);
        let buffer_bytes = lock(&self.cursor).tree_deltas.values().sum();
        Ok(Usage {
            data_bytes,
            locator_bytes: locator,
            buffer_bytes,
            tracker_bytes: self.tracker.as_ref().map_or(0, |t| t.memory_bytes()),
            forecast_bytes: self.forecaster.memory_bytes(),
            journal_bytes: self.journal.memory_bytes(),
            cap_bytes: (data_bytes as f64 * self.engine.options().extra_cap.max(0.0)) as u64,
        })
    }

    /// Whether the last check found usage over the cap.
    pub fn over_cap(&self) -> bool {
        self.over_cap.load(Ordering::Acquire)
    }

    /// Checks usage against the cap (decision 187). Over it, the tracker ages at once and, if still over, halves its
    /// capacity (decision 183), and re-placement waits (decision 185). Under it, the tracker's capacity grows back.
    pub fn check_cap(&self) -> Result<Usage, TableError> {
        let mut u = self.usage()?;
        if let Some(t) = &self.tracker {
            if u.over() {
                t.age();
                u.tracker_bytes = t.memory_bytes();
                if u.over() {
                    t.shrink();
                    u.tracker_bytes = t.memory_bytes();
                }
            } else if t.capacity() < t.options().capacity {
                t.grow();
            }
        }
        let over = u.over();
        self.over_cap.store(over, Ordering::Release);
        if let Some(g) = &self.gauges {
            let i = |x: u64| i64::try_from(x).unwrap_or(i64::MAX);
            g.data.set(i(u.data_bytes));
            g.extra.set(i(u.extra_bytes()));
            g.over.set(i64::from(over));
            g.fallbacks.set(i(self.forecaster.fallbacks_per_million()));
        }
        Ok(u)
    }

    /// The same scheduler with its journal's options (decision 176).
    pub fn with_journal(mut self, options: JournalOptions) -> Scheduler {
        self.journal = Arc::new(Journal::new(options));
        self
    }

    /// The decision journal.
    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Whether the scheduler runs (decision 178).
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Switches the scheduler off or on (decision 178). While it is off, it plans and runs nothing. A change is
    /// journaled; switching to the state it is already in is not.
    pub fn set_enabled(&self, on: bool) {
        if self.enabled.swap(on, Ordering::AcqRel) != on {
            self.journal_entry(Entry {
                id: 0,
                kind: EntryKind::Switch(on),
                pages: vec![],
                records: 0,
                reason: if on { "switched-on" } else { "switched-off" },
                urgency: 0.0,
                rate: 0.0,
                error: 0.0,
                lsn: None,
                undoes: None,
                inverse: Inverse::None,
                undone: false,
            });
        }
    }

    /// Records an entry and emits its event.
    fn journal_entry(&self, entry: Entry) -> Entry {
        let e = self.journal.record(entry);
        self.engine.wal().storage().events().emit(&e.event());
        e
    }

    pub fn options(&self) -> ScheduleOptions {
        self.options
    }

    /// Adds a placement group whose regions the scheduler may re-place.
    pub fn add_group(&self, group: PlacementGroup) {
        lock(&self.groups).push(group);
    }

    /// Adds an adjacency index whose CSR regions the scheduler may rebuild (decision 239). Adding one it holds
    /// already does nothing.
    pub fn add_adjacency(&self, index: Adjacency) {
        let mut a = lock(&self.adjacencies);
        if !a.contains(&index) {
            a.push(index);
        }
    }

    /// Stops rebuilding adjacency index `index`'s regions: before the index is dropped.
    pub fn remove_adjacency(&self, index: &Adjacency) {
        lock(&self.adjacencies).retain(|a| a != index);
    }

    /// Job steps that failed (a busy writer, an I/O error) and were skipped.
    pub fn failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }

    /// The objects by root, without trees still being built.
    fn objects<P: Pages>(p: &P) -> Result<Vec<(u64, Object)>, TableError> {
        Ok(ObjectDirectory::list(p)?
            .into_iter()
            .filter(|(_, o)| o.kind != ObjectKind::Building)
            .collect())
    }

    /// The due jobs, most urgent first (decision 171).
    pub fn plan(&self) -> Result<Vec<Job>, TableError> {
        let o = self.options;
        let r = self.engine.begin_read();
        let p = r.pages()?;
        let by_root: HashMap<PageId, Object> = Scheduler::objects(&p)?
            .into_iter()
            .map(|(_, ob)| (ob.root, ob))
            .collect();
        let mut jobs = Vec::new();
        for (leaf, f) in self.forecaster.leaves() {
            let Some(object) = f.tree.and_then(|t| by_root.get(&t).copied()) else {
                continue;
            };
            let Some(info) = leaf_info(&p, leaf)? else {
                continue;
            };
            if info.kind != object.kind.leaf_kind() {
                continue;
            }
            let target = Target::Leaf { object, leaf };
            if !info.compressed {
                let rate = f.net_bytes.forecast();
                if rate <= 0.0 || info.entries < 2 {
                    continue;
                }
                let urgency = (info.room as f64 - f.net_bytes.error).max(0.0) / rate;
                if urgency < o.presplit_periods {
                    jobs.push(Job {
                        kind: JobKind::Presplit,
                        urgency,
                        rate,
                        error: f.net_bytes.error,
                        target,
                    });
                }
            } else {
                let writes = f.inserts.forecast().max(0.0) + f.deletes.forecast().max(0.0);
                if writes <= 0.0 {
                    continue;
                }
                let bytes = writes * info.mean_entry.max(1) as f64;
                let urgency = info.room as f64 / bytes;
                if urgency < o.merge_periods {
                    jobs.push(Job {
                        kind: JobKind::MergeDeltas,
                        urgency,
                        rate: bytes,
                        error: (f.inserts.error + f.deletes.error) * info.mean_entry.max(1) as f64,
                        target,
                    });
                }
            }
        }
        if let Some(t) = self.tracker.as_ref().filter(|_| !self.over_cap()) {
            let groups = lock(&self.groups).clone();
            let mut due: Vec<_> = t
                .records()
                .into_iter()
                .filter(|c| c.reads >= o.drift_reads && c.drift() >= o.drift)
                .collect();
            due.sort_by(|a, b| {
                b.drift()
                    .total_cmp(&a.drift())
                    .then(b.reads.cmp(&a.reads))
                    .then(a.uid.cmp(&b.uid))
            });
            'found: for c in due {
                for g in &groups {
                    if g.tree().get(&p, c.uid)?.is_some() {
                        jobs.push(Job {
                            kind: JobKind::Replace,
                            urgency: f64::INFINITY,
                            rate: c.drift(),
                            error: 0.0,
                            target: Target::Region {
                                group: g.id(),
                                uid: c.uid,
                            },
                        });
                        break 'found;
                    }
                }
            }
        }
        let adjacencies = lock(&self.adjacencies).clone();
        for index in adjacencies {
            for (lo, hi) in index.regions_due(&p, o.csr_delta_ratio, o.csr_delta_min)? {
                jobs.push(Job {
                    kind: JobKind::RebuildCsr,
                    urgency: f64::INFINITY,
                    rate: 0.0,
                    error: 0.0,
                    target: Target::Csr { index, lo, hi },
                });
            }
        }
        jobs.push(Job {
            kind: JobKind::Compress,
            urgency: f64::INFINITY,
            rate: 0.0,
            error: 0.0,
            target: Target::Sweep,
        });
        jobs.sort_by(|a, b| {
            a.urgency
                .total_cmp(&b.urgency)
                .then(a.kind.cmp(&b.kind))
                .then(a.page().cmp(&b.page()))
        });
        Ok(jobs)
    }

    /// Runs one job step in its own system transaction.
    pub fn run(&self, job: &Job) -> Result<Done, TableError> {
        let start = Instant::now();
        let step = match job.target {
            Target::Leaf { object, leaf } => {
                let mut w = self.engine.begin_write()?;
                w.uncounted();
                let tree = object.tree();
                let changed = {
                    let mut pages = w.pages();
                    let mut q = QuietMut(&mut pages);
                    match job.kind {
                        JobKind::Presplit => tree.presplit(&mut q, leaf)?,
                        _ => tree.merge_deltas(&mut q, leaf)?,
                    }
                };
                let c = w.commit()?;
                Step {
                    changed,
                    pages: vec![leaf],
                    records: 0,
                    lsn: c.lsn,
                    inverse: match job.kind {
                        JobKind::Presplit => Inverse::MergeBack { object, leaf },
                        _ => Inverse::Nothing,
                    },
                }
            }
            Target::Region { group, uid } => self.replace(group, uid)?,
            Target::Csr { index, lo, hi } => self.rebuild_csr(index, lo, hi)?,
            Target::Sweep => self.sweep()?,
        };
        let decision = step.changed.then(|| {
            self.journal_entry(Entry {
                id: 0,
                kind: EntryKind::Job(job.kind),
                pages: step.pages.clone(),
                records: step.records,
                reason: match job.kind {
                    JobKind::Presplit => "presplit-forecast",
                    JobKind::MergeDeltas => "buffer-forecast",
                    JobKind::Compress => "cold-sweep",
                    JobKind::Replace => "drift",
                    JobKind::RebuildCsr => "csr-delta",
                },
                urgency: job.urgency,
                rate: job.rate,
                error: job.error,
                lsn: step.lsn,
                undoes: None,
                inverse: step.inverse.clone(),
                undone: false,
            })
            .id
        });
        Ok(Done {
            job: *job,
            changed: step.changed,
            pages: step.pages,
            elapsed: start.elapsed(),
            lsn: step.lsn,
            decision,
        })
    }

    /// Undoes journal entry `id` with its inverse (decision 177), in a system transaction of its own that is
    /// journaled too.
    pub fn undo(&self, id: u64) -> Result<UndoOutcome, TableError> {
        let Some(entry) = self.journal.get(id) else {
            return Ok(UndoOutcome::NotUndoable);
        };
        if entry.undone {
            return Ok(UndoOutcome::AlreadyUndone);
        }
        let mut w = self.engine.begin_write()?;
        w.uncounted();
        let (applied, pages, records) = {
            let mut pages = w.pages();
            let mut q = QuietMut(&mut pages);
            match &entry.inverse {
                Inverse::None => return Ok(UndoOutcome::NotUndoable),
                Inverse::Nothing => return Ok(UndoOutcome::NothingToUndo),
                Inverse::MergeBack { object, leaf } => (
                    object.tree().merge_with_right(&mut q, *leaf)?,
                    vec![*leaf],
                    0,
                ),
                Inverse::Expand { object, leaves } => {
                    let mut any = false;
                    for &leaf in leaves {
                        any |= object.tree().expand_leaf(&mut q, leaf)? > 0;
                    }
                    (any, leaves.clone(), 0)
                }
                Inverse::Restore { group, records } => {
                    let Some(g) = lock(&self.groups)
                        .iter()
                        .find(|g| g.id() == *group)
                        .cloned()
                    else {
                        return Ok(UndoOutcome::NoLongerApplies);
                    };
                    (
                        g.tree().restore(&mut q, records)?,
                        entry.pages.clone(),
                        records.len() as u64,
                    )
                }
            }
        };
        if !applied {
            w.rollback()?;
            return Ok(UndoOutcome::NoLongerApplies);
        }
        let c = w.commit()?;
        self.journal.mark_undone(id);
        let undo = self.journal_entry(Entry {
            id: 0,
            kind: EntryKind::Undo,
            pages,
            records,
            reason: "undo",
            urgency: 0.0,
            rate: 0.0,
            error: 0.0,
            lsn: c.lsn,
            undoes: Some(id),
            inverse: Inverse::None,
            undone: false,
        });
        Ok(UndoOutcome::Undone { entry: undo.id })
    }

    fn replace(&self, group: u64, uid: u64) -> Result<Step, TableError> {
        let Some(g) = lock(&self.groups).iter().find(|g| g.id() == group).cloned() else {
            return Ok(Step::unchanged());
        };
        let o = self.options.place;
        let (start, old) = {
            let r = self.engine.begin_read();
            let p = r.pages()?;
            let Some(rec) = g.tree().get(&p, uid)? else {
                return Ok(Step::unchanged());
            };
            let region = g.tree().region(&p, rec.coordinate, o.max_leaves.max(1))?;
            let leaves: Vec<PageId> = region.iter().map(|(id, _)| *id).collect();
            (rec.coordinate, leaves)
        };
        let mut w = self.engine.begin_write()?;
        w.uncounted();
        let done = g.replace_region_in(&mut w, self.tracker.as_deref(), start, o)?;
        let c = w.commit()?;
        if let Some(t) = &self.tracker {
            let uids: Vec<u64> = done.records.iter().map(|r| r.uid).collect();
            t.forget(&uids, &old);
        }
        Ok(Step {
            changed: !done.records.is_empty(),
            pages: old,
            records: done.records.len() as u64,
            lsn: c.lsn,
            inverse: Inverse::Restore {
                group,
                records: done.before,
            },
        })
    }

    /// Rebuilds a CSR region in a system transaction of its own (decisions 49 and 239). Its pages hold the same
    /// edges before and after, so there is nothing to undo.
    fn rebuild_csr(&self, index: Adjacency, lo: u64, hi: u64) -> Result<Step, TableError> {
        let mut w = self.engine.begin_write()?;
        w.uncounted();
        let done = {
            let mut pages = w.pages();
            let mut q = QuietMut(&mut pages);
            index.rebuild_range(&mut q, lo, hi)?
        };
        let Some((first, last)) = done.sources else {
            w.rollback()?;
            return Ok(Step::unchanged());
        };
        let c = w.commit()?;
        if let Some(g) = &self.gauges {
            g.csr_rebuilds.add(0, 1);
            g.csr_delta_merged.add(0, done.delta_merged);
        }
        self.engine
            .wal()
            .storage()
            .events()
            .emit(&Event::CsrRebuilt {
                edge_table: u64::from(index.edge_table()),
                direction: match index.direction() {
                    CsrDirection::Out => "out",
                    CsrDirection::In => "in",
                },
                first,
                last,
                pages_written: done.pages_written,
                pages_freed: done.pages_freed,
                delta_merged: done.delta_merged,
            });
        Ok(Step {
            changed: true,
            pages: vec![],
            records: 0,
            lsn: c.lsn,
            inverse: Inverse::Nothing,
        })
    }

    fn sweep(&self) -> Result<Step, TableError> {
        let o = self.options;
        let mut cursor = lock(&self.cursor);
        let forecast: BTreeSet<PageId> = self
            .forecaster
            .leaves()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let (object_id, object, run, resume) = {
            let r = self.engine.begin_read();
            let p = r.pages()?;
            let objects = Scheduler::objects(&p)?;
            let Some(&(id, object)) = objects
                .iter()
                .find(|(id, _)| *id >= cursor.object)
                .or_else(|| objects.first())
            else {
                return Ok(Step::unchanged());
            };
            if id != cursor.object {
                cursor.key = None;
                cursor.pass_deltas = 0;
            }
            // Trees that are gone no longer count.
            let live: BTreeSet<u64> = objects.iter().map(|(id, _)| *id).collect();
            cursor.tree_deltas.retain(|id, _| live.contains(id));
            let (leaves, next) =
                object
                    .tree()
                    .leaves_from(&p, cursor.key.as_deref(), o.sweep_leaves)?;
            let cold = |i: usize| {
                let l = &leaves[i];
                !l.compressed && l.entries > 0 && !forecast.contains(&l.id)
            };
            let mut run: Vec<usize> = Vec::new();
            for i in 0..leaves.len() {
                if cold(i) {
                    run.push(i);
                    if run.len() >= o.compress_run.max(2) {
                        break;
                    }
                } else if run.len() >= 2 {
                    break;
                } else {
                    run.clear();
                }
            }
            if run.len() < 2 {
                run.clear();
            }
            // The change-buffer bytes of the leaves this step passes (decision 186).
            let passed = run.last().map_or(leaves.len(), |&i| i + 1);
            cursor.pass_deltas += leaves[..passed]
                .iter()
                .map(|l| l.deltas as u64)
                .sum::<u64>();
            // Resume after the run when there is one, else after the leaves looked at.
            let resume = match run.last() {
                Some(&i) if i + 1 < leaves.len() => leaves[i + 1].first_key.clone(),
                Some(_) | None => next,
            };
            let run: Vec<(PageId, Vec<u8>)> = run
                .iter()
                .map(|&i| {
                    (
                        leaves[i].id,
                        leaves[i]
                            .first_key
                            .clone()
                            .expect("a cold leaf is not empty"),
                    )
                })
                .collect();
            (id, object, run, resume)
        };
        match resume {
            Some(k) => {
                cursor.object = object_id;
                cursor.key = Some(k);
            }
            None => {
                let pass = std::mem::take(&mut cursor.pass_deltas);
                cursor.tree_deltas.insert(object_id, pass);
                cursor.object = object_id + 1;
                cursor.key = None;
            }
        }
        drop(cursor);
        let Some((_, first)) = run.first() else {
            return Ok(Step::unchanged());
        };
        let mut w = self.engine.begin_write()?;
        w.uncounted();
        let c = {
            let mut pages = w.pages();
            object
                .tree()
                .compress_leaves(&mut QuietMut(&mut pages), first, run.len())?
        };
        let committed = w.commit()?;
        let changed = c.after < c.before;
        let pages: Vec<PageId> = run.iter().map(|(id, _)| *id).collect();
        // The compressed leaves reuse the run's first pages.
        let leaves = pages[..(c.after as usize).min(pages.len())].to_vec();
        Ok(Step {
            changed,
            pages,
            records: 0,
            lsn: committed.lsn.filter(|_| changed),
            inverse: Inverse::Expand { object, leaves },
        })
    }

    /// Plans, then runs the due jobs in order while the token bucket allows: at most one re-placement and one sweep
    /// step per call. A step that fails is skipped and counted in [`Scheduler::failures`].
    pub fn run_due(&self) -> Result<Vec<Done>, TableError> {
        if !self.enabled() {
            return Ok(vec![]);
        }
        self.check_cap()?;
        let jobs = self.plan()?;
        let mut done = Vec::new();
        for job in jobs {
            {
                let mut c = lock(&self.clock);
                let now = Instant::now();
                if let Some(last) = c.last {
                    c.bucket.refill(now.saturating_duration_since(last));
                }
                c.last = Some(now);
                if !c.bucket.ready() {
                    break;
                }
            }
            match self.run(&job) {
                Ok(d) => {
                    lock(&self.clock).bucket.charge(d.elapsed);
                    done.push(d);
                }
                Err(_) => {
                    self.failures.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        Ok(done)
    }

    /// Starts the scheduler's thread (decision 169). It runs until the returned handle is stopped or dropped.
    pub fn start(self: &Arc<Scheduler>) -> Running {
        let stop = Arc::new(AtomicBool::new(false));
        let me = self.clone();
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("crossdb-scheduler".into())
            .spawn(move || {
                let mut seen = me.forecaster.periods();
                while !flag.load(Ordering::Acquire) {
                    seen = me.forecaster.wait_period(seen, me.options.idle_timer);
                    if flag.load(Ordering::Acquire) {
                        break;
                    }
                    if me.run_due().is_err() {
                        me.failures.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
            .expect("the scheduler thread starts");
        Running {
            stop,
            thread: Some(thread),
            forecaster: self.forecaster.clone(),
        }
    }
}

/// The running scheduler thread.
pub struct Running {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    forecaster: Arc<Forecaster>,
}

impl Running {
    /// Stops the thread after its current step and waits for it.
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.forecaster.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.halt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bucket_refills_at_its_share_and_caps_at_its_burst() {
        let mut b = TokenBucket::new(0.1, Duration::from_millis(100));
        assert!(b.ready());
        b.charge(Duration::from_millis(150));
        assert!(!b.ready(), "in debt");
        // 0.4 s passed refills 40 ms: 10 ms of debt left.
        b.refill(Duration::from_millis(400));
        assert!((b.tokens() + 0.01).abs() < 1e-9 && !b.ready());
        b.refill(Duration::from_millis(200));
        assert!(b.ready());
        b.refill(Duration::from_secs(60));
        assert!((b.tokens() - 0.1).abs() < 1e-9, "capped at the burst");
    }
}
