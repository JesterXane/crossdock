//! Decision 7, test kind 1: seeded random operation sequences. Several logical workers interleave transactions on one
//! thread; every design must return exactly what the reference model returns (row images, commit timestamps,
//! conflicts and `SnapshotTooOld`), with garbage collection running throughout. Kind 3, part 2: once every
//! transaction has ended and each worker collects, no version may remain.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crossdb_mvcc_spike::arrays::Arrays;
use crossdb_mvcc_spike::core::Clock;
use crossdb_mvcc_spike::hyper::Hyper;
use crossdb_mvcc_spike::inrow::InRow;
use crossdb_mvcc_spike::model::Model;
use crossdb_mvcc_spike::{Config, Schema, TxnError, VersionStore};
use crossdb_prims::rng::Xoshiro256StarStar;

const WORKERS: usize = 5;

fn manual_clock() -> (Clock, Arc<AtomicU64>) {
    let t = Arc::new(AtomicU64::new(1_000));
    let t2 = t.clone();
    (Arc::new(move || t2.load(Ordering::SeqCst)), t)
}

#[derive(Clone, Copy)]
struct Setup {
    age_limit: Option<u64>,
    refresh: u64,
    pin_after: Option<u64>,
}

fn config(clock: &Clock, s: Setup) -> Config {
    Config {
        age_limit: s.age_limit.map(Duration::from_nanos),
        list_refresh: Duration::from_nanos(s.refresh),
        pin_after: s.pin_after.map(Duration::from_nanos),
        clock: clock.clone(),
    }
}

/// Runs `steps` random operations against `store` and the model; panics on the first difference.
fn run<S: VersionStore>(
    make: fn(Schema, usize, Config) -> S,
    seed: u64,
    steps: usize,
    setup: Setup,
) {
    let schema = Schema {
        rows: 6,
        fields: 3,
        field_len: 4,
    };
    let (clock, time) = manual_clock();
    let store = make(schema, WORKERS, config(&clock, setup));
    let model = Model::new(schema, WORKERS, config(&clock, setup));
    let mut rng = Xoshiro256StarStar::seed_from_u64(seed);
    let mut open: Vec<Option<(S::Txn, <Model as VersionStore>::Txn)>> =
        (0..WORKERS).map(|_| None).collect();
    let mut a = vec![0u8; schema.row_len()];
    let mut b = vec![0u8; schema.row_len()];
    let ctx = |step: usize, what: &str| format!("{} seed {seed} step {step}: {what}", store.name());
    for step in 0..steps {
        let w = rng.below(WORKERS as u64) as usize;
        if rng.below(20) == 0 {
            time.fetch_add(1 + rng.below(40), Ordering::SeqCst);
        }
        let Some((st, mt)) = open[w].as_mut() else {
            open[w] = Some((store.begin(w), model.begin(w)));
            continue;
        };
        match rng.below(10) {
            0..=3 => {
                let row = rng.below(schema.rows);
                let ra = store.read(st, row, &mut a);
                let rb = model.read(mt, row, &mut b);
                assert_eq!(ra, rb, "{}", ctx(step, "read result"));
                if ra.is_ok() {
                    assert_eq!(a, b, "{}", ctx(step, &format!("row {row} image")));
                } else {
                    let (st, mt) = open[w].take().unwrap();
                    store.abort(st);
                    model.abort(mt);
                }
            }
            4..=6 => {
                let row = rng.below(schema.rows);
                let field = rng.below(schema.fields as u64) as usize;
                let mut v = vec![0u8; schema.field_len];
                rng.fill_bytes(&mut v);
                let ra = store.update(st, row, field, &v);
                let rb = model.update(mt, row, field, &v);
                assert_eq!(
                    ra,
                    rb,
                    "{}",
                    ctx(step, &format!("update row {row} field {field}"))
                );
                if ra.is_err() {
                    let (st, mt) = open[w].take().unwrap();
                    store.abort(st);
                    model.abort(mt);
                }
            }
            7 | 8 => {
                let (st, mt) = open[w].take().unwrap();
                let ca = store.commit(st);
                let cb = model.commit(mt);
                assert_eq!(ca, cb, "{}", ctx(step, "commit timestamp"));
            }
            _ => {
                let (st, mt) = open[w].take().unwrap();
                store.abort(st);
                model.abort(mt);
            }
        }
        if rng.below(8) == 0 {
            store.collect(w);
        }
    }
    for slot in open.iter_mut() {
        if let Some((st, mt)) = slot.take() {
            store.commit(st);
            model.commit(mt);
        }
    }
    // Every row, as a fresh snapshot sees it.
    for w in 0..WORKERS {
        store.collect(w);
    }
    let (mut st, mut mt) = (store.begin(0), model.begin(0));
    for row in 0..schema.rows {
        store.read(&mut st, row, &mut a).unwrap();
        model.read(&mut mt, row, &mut b).unwrap();
        assert_eq!(a, b, "{}", ctx(steps, &format!("final row {row}")));
    }
    store.commit(st);
    model.commit(mt);
    for w in 0..WORKERS {
        store.collect(w);
    }
    let s = store.stats();
    assert_eq!(
        (s.versions, s.version_bytes, s.pinned_bytes),
        (0, 0, 0),
        "{}",
        ctx(steps, "garbage left after every transaction ended")
    );
}

const SETUPS: [Setup; 5] = [
    Setup {
        age_limit: None,
        refresh: 0,
        pin_after: None,
    },
    Setup {
        age_limit: None,
        refresh: 30,
        pin_after: None,
    },
    // Lists reused for most of a run: pruning must stay exact with snapshots the list doesn't know.
    Setup {
        age_limit: None,
        refresh: 1_000_000,
        pin_after: None,
    },
    Setup {
        age_limit: Some(150),
        refresh: 0,
        pin_after: None,
    },
    Setup {
        age_limit: Some(150),
        refresh: 30,
        pin_after: Some(60),
    },
];

fn run_all<S: VersionStore>(make: fn(Schema, usize, Config) -> S, seeds: u64) {
    for setup in SETUPS {
        for seed in 0..seeds {
            run(make, seed, 2_000, setup);
        }
    }
}

#[test]
fn hyper_steam_matches_the_model() {
    run_all(Hyper::proven, 200);
}

#[test]
fn hyper_without_pruning_matches_the_model() {
    run_all(Hyper::no_epo, 200);
}

#[test]
fn copy_on_pin_matches_the_model() {
    fn make(s: Schema, w: usize, mut c: Config) -> Hyper {
        c.pin_after.get_or_insert(Duration::from_nanos(60));
        Hyper::copy_on_pin(s, w, c)
    }
    run_all(make, 200);
}

#[test]
fn in_row_slot_matches_the_model() {
    run_all(InRow::new, 200);
}

#[test]
fn version_arrays_match_the_model() {
    run_all(Arrays::new, 200);
}

#[test]
fn errors_are_typed() {
    assert_ne!(TxnError::WriteConflict, TxnError::SnapshotTooOld);
}
