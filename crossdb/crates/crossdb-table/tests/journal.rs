//! The decision journal (DB 18 decisions 40 and 176 to 180): every change the scheduler makes is journaled and
//! emitted, each kind is undone by its inverse, and the scheduler switches off and on.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::{Locator, Pages};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::{Event, RecordingSink};
use crossdb_table::{
    ColumnDef, EntryKind, ForecastOptions, Forecaster, JobKind, JournalOptions, KeyPart,
    PlacementGroup, ScheduleOptions, Scheduler, Table, TableDef, TableStore, Tracker,
    TrackerOptions, UndoOutcome,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-journal-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open_with(dir: &Path, sink: Arc<RecordingSink>, scheduler: bool) -> Arc<Engine> {
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    let options = EngineOptions {
        scheduler,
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
    open_with(dir, Arc::new(RecordingSink::new()), true)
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

fn sweep_all(s: &Scheduler, steps: usize) -> Vec<u64> {
    let mut ids = vec![];
    for _ in 0..steps {
        let sweep = s.plan().unwrap().into_iter().last().unwrap();
        let done = s.run(&sweep).unwrap();
        ids.extend(done.decision);
    }
    ids
}

#[test]
fn a_presplit_is_journaled_emitted_and_undone_by_merging_back() {
    let dir = scratch("presplit");
    let sink = Arc::new(RecordingSink::new());
    let engine = open_with(&dir, sink.clone(), true);
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, def(), vec![]).unwrap();
    w.commit().unwrap();
    let f = Arc::new(Forecaster::new(ForecastOptions {
        period_commits: 5,
        ..ForecastOptions::default()
    }));
    engine.set_write_sink(Some(f.clone()));
    let mut id = 0;
    for _ in 0..15 {
        insert(&engine, &t, id..id + 3);
        id += 3;
    }
    let s = Scheduler::new(
        engine.clone(),
        f,
        None,
        ScheduleOptions {
            presplit_periods: 1e9,
            ..ScheduleOptions::default()
        },
    );
    let job = s
        .plan()
        .unwrap()
        .into_iter()
        .find(|j| j.kind == JobKind::Presplit)
        .unwrap();
    let before = leaves(&t, &engine.begin_read().pages().unwrap()).len();
    let done = s.run(&job).unwrap();
    let decision = done.decision.expect("a change is journaled");
    let entry = s.journal().get(decision).unwrap();
    assert_eq!(entry.kind, EntryKind::Job(JobKind::Presplit));
    assert_eq!(entry.lsn, done.lsn);
    assert!(entry.rate > 0.0);
    let decisions: Vec<Event> = sink
        .events()
        .into_iter()
        .filter(|e| e.name() == "crossdb.decisions")
        .collect();
    assert_eq!(decisions.len(), 1, "emitted once");
    assert_eq!(
        s.undo(decision).unwrap(),
        UndoOutcome::Undone {
            entry: decision + 1
        }
    );
    assert_eq!(
        leaves(&t, &engine.begin_read().pages().unwrap()).len(),
        before
    );
    check_rows(&engine, &t, 0..id);
    let undo = s.journal().get(decision + 1).unwrap();
    assert_eq!((undo.kind, undo.undoes), (EntryKind::Undo, Some(decision)));
    assert!(s.journal().get(decision).unwrap().undone);
    assert_eq!(s.undo(decision).unwrap(), UndoOutcome::AlreadyUndone);
    assert_eq!(s.undo(decision + 1).unwrap(), UndoOutcome::NotUndoable);
    assert_eq!(
        sink.names()
            .iter()
            .filter(|n| **n == "crossdb.decisions")
            .count(),
        2
    );
}

#[test]
fn a_sweep_step_is_undone_by_expanding_its_leaves() {
    let (engine, t, f) = setup("sweep", 3);
    insert(&engine, &t, 0..800);
    let s = Scheduler::new(engine.clone(), f, None, ScheduleOptions::default());
    let ids = sweep_all(&s, 40);
    assert!(!ids.is_empty());
    let compressed = |e: &Engine| {
        leaves(&t, &e.begin_read().pages().unwrap())
            .iter()
            .filter(|l| l.compressed)
            .count()
    };
    assert!(compressed(&engine) > 0);
    for id in ids.iter().rev() {
        assert!(matches!(s.undo(*id).unwrap(), UndoOutcome::Undone { .. }));
    }
    assert_eq!(compressed(&engine), 0);
    check_rows(&engine, &t, 0..800);
}

#[test]
fn a_merge_has_nothing_to_undo() {
    let (engine, t, f) = setup("merge", 2);
    insert(&engine, &t, (0..400).map(|i| i * 10));
    let s = Scheduler::new(engine.clone(), f.clone(), None, ScheduleOptions::default());
    sweep_all(&s, 40);
    engine.set_write_sink(Some(f.clone()));
    insert(&engine, &t, [1]);
    insert(&engine, &t, [2]);
    let s = Scheduler::new(
        engine.clone(),
        f,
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
        .unwrap();
    let done = s.run(&job).unwrap();
    let id = done.decision.unwrap();
    assert_eq!(s.undo(id).unwrap(), UndoOutcome::NothingToUndo);
    assert!(!s.journal().get(id).unwrap().undone);
}

#[test]
fn a_replacement_is_undone_by_restoring_the_old_coordinates() {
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
    let coords = |e: &Engine| {
        let r = e.begin_read();
        let p = r.pages().unwrap();
        (0..400)
            .map(|id| Locator::get(&p, uid(id)).unwrap().unwrap())
            .collect::<Vec<_>>()
    };
    let before = coords(&engine);
    let s = Scheduler::new(
        engine.clone(),
        Arc::new(Forecaster::new(ForecastOptions::default())),
        Some(tracker),
        ScheduleOptions::default(),
    );
    s.add_group(group.clone());
    let job = s
        .plan()
        .unwrap()
        .into_iter()
        .find(|j| j.kind == JobKind::Replace)
        .unwrap();
    let done = s.run(&job).unwrap();
    assert_ne!(coords(&engine), before);
    let entry = s.journal().get(done.decision.unwrap()).unwrap();
    assert!(entry.records > 0);
    assert!(matches!(
        s.undo(entry.id).unwrap(),
        UndoOutcome::Undone { .. }
    ));
    assert_eq!(coords(&engine), before);
    check_rows(&engine, &t, 0..400);
}

#[test]
fn switched_off_the_scheduler_runs_nothing_and_the_switch_is_journaled() {
    let dir = scratch("switch");
    let engine = open_with(&dir, Arc::new(RecordingSink::new()), false);
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, def(), vec![]).unwrap();
    w.commit().unwrap();
    insert(&engine, &t, 0..2000);
    let f = Arc::new(Forecaster::new(ForecastOptions::default()));
    let s = Scheduler::new(engine.clone(), f, None, ScheduleOptions::default());
    assert!(!s.enabled(), "the engine option starts it off");
    assert!(s.run_due().unwrap().is_empty());
    assert!(s.journal().entries().is_empty());
    s.set_enabled(true);
    s.set_enabled(true);
    assert!(!s.run_due().unwrap().is_empty());
    s.set_enabled(false);
    assert!(s.run_due().unwrap().is_empty());
    let kinds: Vec<EntryKind> = s.journal().entries().iter().map(|e| e.kind).collect();
    assert_eq!(kinds.first(), Some(&EntryKind::Switch(true)));
    assert_eq!(kinds.last(), Some(&EntryKind::Switch(false)));
    assert_eq!(
        kinds
            .iter()
            .filter(|k| matches!(k, EntryKind::Switch(_)))
            .count(),
        2,
        "switching to the same state is not journaled"
    );
}

#[test]
fn an_entry_that_left_the_ring_cannot_be_undone() {
    let (engine, t, f) = setup("ring", 3);
    insert(&engine, &t, 0..2000);
    let s = Scheduler::new(engine.clone(), f, None, ScheduleOptions::default())
        .with_journal(JournalOptions { capacity: 2 });
    let ids = sweep_all(&s, 20);
    assert!(ids.len() > 2, "{ids:?}");
    assert_eq!(s.journal().entries().len(), 2);
    assert_eq!(s.undo(ids[0]).unwrap(), UndoOutcome::NotUndoable);
    assert!(matches!(
        s.undo(*ids.last().unwrap()).unwrap(),
        UndoOutcome::Undone { .. }
    ));
    check_rows(&engine, &t, 0..2000);
}
