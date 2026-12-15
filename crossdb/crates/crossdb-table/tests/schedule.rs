//! The background scheduler (DB 18 decisions 39 and 168 to 175) over a real data directory: pre-splits, change
//! buffer merges, the cold-leaf sweep, re-placement, the token bucket and the thread.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crossdb_access::{Locator, Pages};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::RecordingSink;
use crossdb_table::{
    ColumnDef, ForecastOptions, Forecaster, JobKind, KeyPart, PlacementGroup, ScheduleOptions,
    Scheduler, Table, TableDef, TableStore, Target, Tracker, TrackerOptions,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-schedule-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path) -> Arc<Engine> {
    let storage = Storage::open(
        dir,
        StorageOptions::new(Mode::Embedded),
        Arc::new(RecordingSink::new()),
    )
    .unwrap();
    let options = EngineOptions {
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

#[test]
fn a_leaf_forecast_to_fill_is_split_ahead_of_its_inserts() {
    let (engine, t, f) = setup("presplit", 5);
    engine.set_write_sink(Some(f.clone()));
    // Ascending keys: every insert lands in the rightmost leaf.
    let mut id = 0;
    for _ in 0..15 {
        insert(&engine, &t, id..id + 3);
        id += 3;
    }
    assert_eq!(f.periods(), 3);
    let s = Scheduler::new(
        engine.clone(),
        f.clone(),
        None,
        ScheduleOptions {
            presplit_periods: 1e9,
            ..ScheduleOptions::default()
        },
    );
    let jobs = s.plan().unwrap();
    let job = *jobs
        .iter()
        .find(|j| j.kind == JobKind::Presplit)
        .expect("the growing leaf is due");
    let Target::Leaf { leaf, .. } = job.target else {
        panic!("a leaf job");
    };
    assert!(job.urgency.is_finite());
    assert_eq!(
        jobs.last().unwrap().kind,
        JobKind::Compress,
        "the sweep comes last"
    );
    let before = leaves(&t, &engine.begin_read().pages().unwrap()).len();
    let periods = f.periods();
    let done = s.run(&job).unwrap();
    assert!(done.changed && done.lsn.is_some());
    assert_eq!(done.pages, vec![leaf]);
    assert_eq!(
        leaves(&t, &engine.begin_read().pages().unwrap()).len(),
        before + 1
    );
    check_rows(&engine, &t, 0..id);
    // The job's own commit is not the workload: it ends no period.
    for _ in 0..4 {
        engine.begin_write().unwrap().commit().unwrap();
    }
    assert_eq!(f.periods(), periods);
    // A stale leaf (here, the same job again after the leaf split) changes nothing, or splits again correctly.
    let again = s.run(&job).unwrap();
    check_rows(&engine, &t, 0..id);
    assert!(again.changed || again.lsn.is_none());
}

#[test]
fn a_compressed_leaf_whose_buffer_fills_is_merged() {
    let (engine, t, f) = setup("merge", 2);
    insert(&engine, &t, (0..400).map(|i| i * 10));
    // Compress the cold leaves with the sweep, before any forecast exists.
    let s = Scheduler::new(engine.clone(), f.clone(), None, ScheduleOptions::default());
    for _ in 0..40 {
        let sweep = s.plan().unwrap().into_iter().last().unwrap();
        s.run(&sweep).unwrap();
    }
    let all = leaves(&t, &engine.begin_read().pages().unwrap());
    assert!(all[0].compressed && all[1].compressed, "{all:?}");
    // Two inserts between existing keys go into the first compressed leaf's change buffer: one period.
    engine.set_write_sink(Some(f.clone()));
    insert(&engine, &t, [1]);
    insert(&engine, &t, [2]);
    assert_eq!(f.periods(), 1);
    let s = Scheduler::new(
        engine.clone(),
        f.clone(),
        None,
        ScheduleOptions {
            merge_periods: 1e9,
            ..ScheduleOptions::default()
        },
    );
    let job = s
        .plan()
        .unwrap()
        .into_iter()
        .find(|j| j.kind == JobKind::MergeDeltas)
        .expect("the written compressed leaf is due");
    let Target::Leaf { leaf, .. } = job.target else {
        panic!("a leaf job");
    };
    let room = |e: &Engine| {
        crossdb_access::leaf_info(&e.begin_read().pages().unwrap(), leaf)
            .unwrap()
            .unwrap()
    };
    let before = room(&engine);
    assert!(before.compressed);
    let done = s.run(&job).unwrap();
    assert!(done.changed);
    let after = room(&engine);
    // Compressed again, with at least the 1/8 of the page kept for new deltas.
    assert!(
        after.compressed && after.room >= 4096 / 8,
        "{before:?} {after:?}"
    );
    let mut ids: Vec<i64> = (0..400).map(|i| i * 10).collect();
    ids.extend([1, 2]);
    check_rows(&engine, &t, ids);
}

#[test]
fn the_sweep_compresses_cold_leaves_and_skips_forecast_ones() {
    let (engine, t, f) = setup("sweep", 3);
    insert(&engine, &t, 0..2000);
    // The rightmost leaves are written in 3 commits: a period, so they are forecast.
    engine.set_write_sink(Some(f.clone()));
    for k in 0..3 {
        insert(&engine, &t, (2000 + k * 40)..(2040 + k * 40));
    }
    let hot: Vec<_> = f.leaves().into_iter().map(|(id, _)| id).collect();
    assert!(!hot.is_empty());
    let s = Scheduler::new(
        engine.clone(),
        f.clone(),
        None,
        ScheduleOptions {
            sweep_leaves: 16,
            ..ScheduleOptions::default()
        },
    );
    let before = leaves(&t, &engine.begin_read().pages().unwrap()).len();
    // Enough steps to pass over the whole tree.
    for _ in 0..(before / 4 + 8) {
        let sweep = s.plan().unwrap().into_iter().last().unwrap();
        assert_eq!(sweep.target, Target::Sweep);
        s.run(&sweep).unwrap();
    }
    let after = leaves(&t, &engine.begin_read().pages().unwrap());
    assert!(after.len() < before, "{} -> {}", before, after.len());
    for l in &after {
        if hot.contains(&l.id) {
            assert!(!l.compressed, "a forecast leaf stays uncompressed");
        }
    }
    check_rows(&engine, &t, 0..2120);
}

#[test]
fn an_empty_bucket_runs_nothing() {
    let (engine, t, f) = setup("bucket", 3);
    insert(&engine, &t, 0..2000);
    let s = Scheduler::new(
        engine.clone(),
        f,
        None,
        ScheduleOptions {
            burst: Duration::ZERO,
            ..ScheduleOptions::default()
        },
    );
    assert!(s.run_due().unwrap().is_empty());
}

#[test]
fn a_drifting_record_gets_its_region_replaced_and_is_forgotten() {
    let engine = open(&scratch("replace"));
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
    let f = Arc::new(Forecaster::new(ForecastOptions::default()));
    let s = Scheduler::new(
        engine.clone(),
        f,
        Some(tracker.clone()),
        ScheduleOptions::default(),
    );
    s.add_group(group.clone());
    let leaf_of = |u: u64| {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        let c = Locator::get(&p, u).unwrap().unwrap();
        group.tree().region(&p, c, 1).unwrap()[0].0
    };
    assert_ne!(leaf_of(a), leaf_of(b));
    let jobs = s.plan().unwrap();
    let job = *jobs
        .iter()
        .find(|j| j.kind == JobKind::Replace)
        .expect("a drifting record is due");
    let done = s.run(&job).unwrap();
    assert!(done.changed);
    assert_eq!(leaf_of(a), leaf_of(b));
    assert!(
        tracker.drift(a) == 0.0 && tracker.drift(b) == 0.0,
        "forgotten"
    );
    assert!(s.plan().unwrap().iter().all(|j| j.kind != JobKind::Replace));
    check_rows(&engine, &t, 0..400);
}

#[test]
fn the_thread_wakes_on_its_idle_timer_and_stops() {
    let (engine, t, f) = setup("thread", 1_000);
    insert(&engine, &t, 0..2000);
    let before = leaves(&t, &engine.begin_read().pages().unwrap()).len();
    let s = Arc::new(Scheduler::new(
        engine.clone(),
        f,
        None,
        ScheduleOptions {
            idle_timer: Duration::from_millis(20),
            cpu_share: 1.0,
            burst: Duration::from_secs(1),
            ..ScheduleOptions::default()
        },
    ));
    let running = s.start();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let now = leaves(&t, &engine.begin_read().pages().unwrap()).len();
        if now < before {
            break;
        }
        assert!(Instant::now() < deadline, "the sweep never ran");
        std::thread::sleep(Duration::from_millis(10));
    }
    running.stop();
    check_rows(&engine, &t, 0..2000);
    assert_eq!(s.failures(), 0);
}
