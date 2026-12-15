//! The memory cap and fallback splits (DB 18 decisions 15, 59 and 181 to 187): space accounting, the tracker cut
//! back over the cap, re-placement waiting, change-buffer bytes counted by the sweep, and fallback splits reported
//! while the scheduler is on.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::Pages;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::{Event, RecordingSink};
use crossdb_table::{
    ColumnDef, ForecastOptions, Forecaster, JobKind, KeyPart, PlacementGroup, ScheduleOptions,
    Scheduler, Table, TableDef, TableStore, Tracker, TrackerOptions,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-cap-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open_with(dir: &Path, sink: Arc<RecordingSink>, scheduler: bool, extra_cap: f64) -> Arc<Engine> {
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    let options = EngineOptions {
        scheduler,
        extra_cap,
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE * 4,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Arc::new(Engine::open(storage, None, options).unwrap())
}

/// `t(id INT64 PRIMARY KEY, pad TEXT)`.
fn def() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("pad", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

fn row(id: i64) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        Some(Value::Text(format!("{id:08} {}", "p".repeat(80)))),
    ]
}

fn insert(engine: &Engine, t: &Table, ids: impl IntoIterator<Item = i64>) {
    let mut w = engine.begin_write().unwrap();
    for id in ids {
        t.insert(&mut w, &row(id)).unwrap();
    }
    w.commit().unwrap();
}

fn leaves<P: Pages>(t: &Table, p: &P) -> Vec<crossdb_access::LeafInfo> {
    t.tree().leaves_from(p, None, usize::MAX).unwrap().0
}

fn check_rows(engine: &Engine, t: &Table, ids: impl IntoIterator<Item = i64>) {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    t.tree().check(&p).unwrap();
    for id in ids {
        let got = t.get_by_key(&p, &[Some(Value::Int64(id))]).unwrap();
        assert_eq!(got.map(|r| r.values), Some(row(id)), "row {id}");
    }
}

fn open(dir: &Path) -> Arc<Engine> {
    open_with(dir, Arc::new(RecordingSink::new()), true, 0.25)
}

fn setup(name: &str, period: u64) -> (Arc<Engine>, Table, Arc<Forecaster>) {
    let engine = open(&scratch(name));
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, def(), vec![]).unwrap();
    w.commit().unwrap();
    let f = Arc::new(Forecaster::new(ForecastOptions {
        period_commits: period,
        ..ForecastOptions::default()
    }));
    (engine, t, f)
}

/// A placement group of 400 rows where records 0 and 399 are read together, so both drift.
fn drifting(extra_cap: f64) -> (Arc<Engine>, Table, PlacementGroup, Arc<Tracker>) {
    let engine = open_with(
        &scratch("drift"),
        Arc::new(RecordingSink::new()),
        true,
        extra_cap,
    );
    let mut w = engine.begin_write().unwrap();
    let group = PlacementGroup::create(&mut w, 12).unwrap();
    let t = Table::create_placed(&mut w, &group, def(), vec![], None).unwrap();
    for id in 0..400 {
        t.insert(&mut w, &row(id)).unwrap();
    }
    w.commit().unwrap();
    let tracker = Arc::new(Tracker::new(TrackerOptions {
        sample_every: 1,
        capacity: 64,
        age_every: 0,
    }));
    engine.set_trace_sink(Some(tracker.clone()));
    let uid = |id: i64| {
        t.get_by_key(
            &engine.begin_read().pages().unwrap(),
            &[Some(Value::Int64(id))],
        )
        .unwrap()
        .unwrap()
        .uid
    };
    let (a, b) = (uid(0), uid(399));
    for _ in 0..10 {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        t.get(&p, a).unwrap().unwrap();
        t.get(&p, b).unwrap().unwrap();
    }
    engine.set_trace_sink(None);
    (engine, t, group, tracker)
}

#[test]
fn usage_counts_table_pages_as_data_and_the_locator_as_extra() {
    let (engine, _t, group, tracker) = drifting(0.25);
    let s = Scheduler::new(
        engine.clone(),
        Arc::new(Forecaster::new(ForecastOptions::default())),
        Some(tracker),
        ScheduleOptions::default(),
    );
    s.add_group(group);
    let u = s.usage().unwrap();
    // 400 rows of ~100 bytes take several 4 KiB leaves.
    assert!(u.data_bytes >= 8 * 4096, "{u:?}");
    // The Locator's root, level-1 and array pages: three 64 KiB pages.
    assert_eq!(u.locator_bytes, 3 * 65536);
    assert!(u.tracker_bytes > 0);
    assert_eq!(u.cap_bytes, u.data_bytes / 4);
    assert_eq!(
        u.extra_bytes(),
        u.locator_bytes + u.buffer_bytes + u.tracker_bytes + u.forecast_bytes + u.journal_bytes
    );
}

#[test]
fn over_the_cap_the_tracker_is_cut_back_and_re_placement_waits() {
    let (engine, t, group, tracker) = drifting(0.0);
    let s = Scheduler::new(
        engine.clone(),
        Arc::new(Forecaster::new(ForecastOptions::default())),
        Some(tracker.clone()),
        ScheduleOptions::default(),
    );
    s.add_group(group);
    assert!(
        s.plan().unwrap().iter().any(|j| j.kind == JobKind::Replace),
        "due before the check"
    );
    let before = tracker.records().len();
    let u = s.check_cap().unwrap();
    assert!(u.over() && s.over_cap());
    // Aged once (every count was 10 or 20, so all survive), then halved: 64 -> 32.
    assert_eq!(tracker.capacity(), 32);
    assert!(tracker.records().len() <= before);
    assert!(tracker.records().iter().all(|r| r.reads <= 10));
    assert!(s.plan().unwrap().iter().all(|j| j.kind != JobKind::Replace));
    let done = s.run_due().unwrap();
    assert!(done.iter().all(|d| d.job.kind != JobKind::Replace));
    assert_eq!(tracker.capacity(), 16, "still over: halved again");
    check_rows(&engine, &t, 0..400);
}

#[test]
fn under_the_cap_the_tracker_grows_back() {
    let (engine, _t, group, tracker) = drifting(1e6);
    tracker.shrink();
    tracker.shrink();
    assert_eq!(tracker.capacity(), 16);
    let s = Scheduler::new(
        engine,
        Arc::new(Forecaster::new(ForecastOptions::default())),
        Some(tracker.clone()),
        ScheduleOptions::default(),
    );
    s.add_group(group);
    assert!(!s.check_cap().unwrap().over());
    assert_eq!(tracker.capacity(), 32);
    s.check_cap().unwrap();
    s.check_cap().unwrap();
    assert_eq!(tracker.capacity(), 64, "never above the option");
    assert!(s.plan().unwrap().iter().any(|j| j.kind == JobKind::Replace));
}

#[test]
fn the_sweep_counts_change_buffer_bytes_tree_by_tree() {
    let (engine, t, f) = setup("buffers", 1_000);
    insert(&engine, &t, (0..400).map(|i| i * 10));
    let s = Scheduler::new(engine.clone(), f, None, ScheduleOptions::default());
    for _ in 0..40 {
        let sweep = s.plan().unwrap().into_iter().last().unwrap();
        s.run(&sweep).unwrap();
    }
    assert_eq!(s.usage().unwrap().buffer_bytes, 0, "no deltas yet");
    // Writes between existing keys land in compressed leaves' change buffers.
    insert(&engine, &t, [1, 2, 11, 21]);
    let deltas: u64 = leaves(&t, &engine.begin_read().pages().unwrap())
        .iter()
        .map(|l| l.deltas as u64)
        .sum();
    assert!(deltas > 0);
    // Enough steps for a full pass over the tree.
    for _ in 0..40 {
        let sweep = s.plan().unwrap().into_iter().last().unwrap();
        s.run(&sweep).unwrap();
    }
    assert_eq!(s.usage().unwrap().buffer_bytes, deltas);
}

#[test]
fn a_user_split_while_the_scheduler_is_on_is_a_reported_fallback() {
    let dir = scratch("fallback");
    let sink = Arc::new(RecordingSink::new());
    let engine = open_with(&dir, sink.clone(), true, 0.25);
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, def(), vec![]).unwrap();
    w.commit().unwrap();
    let f = Arc::new(Forecaster::new(ForecastOptions {
        period_commits: 5,
        ..ForecastOptions::default()
    }));
    engine.set_write_sink(Some(f.clone()));
    let s = Scheduler::new(engine.clone(), f.clone(), None, ScheduleOptions::default());
    let fallbacks = |sink: &RecordingSink| -> Vec<Event> {
        sink.events()
            .into_iter()
            .filter(|e| e.name() == "btree.split_fallback")
            .collect()
    };
    // Ascending inserts with no scheduler run: the rightmost leaf splits under the user's writes.
    insert(&engine, &t, 0..200);
    let events = fallbacks(&sink);
    assert!(!events.is_empty());
    assert_eq!(f.fallbacks(), events.len() as u64);
    assert_eq!(f.counted_writes(), 200);
    assert_eq!(f.fallbacks_per_million(), f.fallbacks() * 1_000_000 / 200);
    let Event::BtreeSplitFallback { tree, forecast, .. } = &events[0] else {
        panic!("a fallback event");
    };
    assert_eq!(*tree, t.tree().root().raw());
    assert!(!forecast, "no period had ended");
    // Switched off, splits are not fallbacks and writes are not counted.
    s.set_enabled(false);
    insert(&engine, &t, 200..400);
    assert_eq!(fallbacks(&sink).len(), events.len());
    assert_eq!(f.counted_writes(), 200);
    check_rows(&engine, &t, 0..400);
}
