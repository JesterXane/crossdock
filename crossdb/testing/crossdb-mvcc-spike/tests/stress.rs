//! Decision 7, test kinds 2 and 3: real threads. Writers move amounts between accounts (field 0 holds a balance as a
//! little-endian `u64`, wrapping); readers, some of them slow, sum every account and must always see the same total,
//! which snapshot isolation guarantees and any lost, torn or wrongly collected version breaks. When every thread is
//! done and each worker collects, no version may remain (GC safety).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crossdb_mvcc_spike::arrays::Arrays;
use crossdb_mvcc_spike::core::system_clock;
use crossdb_mvcc_spike::hyper::Hyper;
use crossdb_mvcc_spike::inrow::InRow;
use crossdb_mvcc_spike::{Config, Schema, TxnError, VersionStore};
use crossdb_prims::rng::Xoshiro256StarStar;

const ACCOUNTS: u64 = 32;
const WRITERS: usize = 4;
const READERS: usize = 2;
const TRANSFERS: u64 = 4_000;

fn schema() -> Schema {
    Schema {
        rows: ACCOUNTS,
        fields: 2,
        field_len: 8,
    }
}

fn balance(row: &[u8]) -> u64 {
    u64::from_le_bytes(row[..8].try_into().unwrap())
}

fn total<S: VersionStore>(s: &S, t: &mut S::Txn, buf: &mut [u8]) -> Result<u64, TxnError> {
    let mut sum = 0u64;
    for row in 0..ACCOUNTS {
        s.read(t, row, buf)?;
        sum = sum.wrapping_add(balance(buf));
    }
    Ok(sum)
}

fn config(age_limit: Option<Duration>, pin_after: Option<Duration>) -> Config {
    Config {
        age_limit,
        list_refresh: Duration::from_micros(200),
        pin_after,
        clock: system_clock(),
    }
}

fn stress<S: VersionStore + 'static>(label: &'static str, store: S) {
    let store = Arc::new(store);
    let mut buf = vec![0u8; schema().row_len()];
    let expected = {
        let mut t = store.begin(0);
        let v = total(&*store, &mut t, &mut buf).unwrap();
        store.commit(t);
        v
    };
    let done = Arc::new(AtomicBool::new(false));
    let checks = Arc::new(AtomicU64::new(0));
    let mut handles = Vec::new();
    for w in 0..WRITERS {
        let store = store.clone();
        handles.push(std::thread::spawn(move || {
            let mut rng = Xoshiro256StarStar::seed_from_u64(w as u64);
            let mut buf = vec![0u8; schema().row_len()];
            let mut ok = 0;
            while ok < TRANSFERS {
                let (a, b) = (rng.below(ACCOUNTS), rng.below(ACCOUNTS));
                if a == b {
                    continue;
                }
                let amount = rng.next_u64();
                let mut t = store.begin(w);
                let r = (|| {
                    store.read(&mut t, a, &mut buf)?;
                    let na = balance(&buf).wrapping_sub(amount);
                    store.update(&mut t, a, 0, &na.to_le_bytes())?;
                    store.read(&mut t, b, &mut buf)?;
                    let nb = balance(&buf).wrapping_add(amount);
                    store.update(&mut t, b, 0, &nb.to_le_bytes())?;
                    // Field 1 changes too, so deltas carry more than one field.
                    if rng.below(4) == 0 {
                        store.update(&mut t, a, 1, &amount.to_le_bytes())?;
                    }
                    Ok::<(), TxnError>(())
                })();
                match r {
                    Ok(()) => {
                        store.commit(t);
                        ok += 1;
                    }
                    Err(_) => store.abort(t),
                }
            }
        }));
    }
    for r in 0..READERS {
        let (store, done, checks) = (store.clone(), done.clone(), checks.clone());
        handles.push(std::thread::spawn(move || {
            let w = WRITERS + r;
            let mut buf = vec![0u8; schema().row_len()];
            while !done.load(Ordering::Relaxed) {
                let mut t = store.begin(w);
                let mut sum = 0u64;
                let mut failed = false;
                for row in 0..ACCOUNTS {
                    if r == 1 {
                        // The slow reader: its snapshot lives across many commits.
                        std::thread::sleep(Duration::from_micros(50));
                    }
                    match store.read(&mut t, row, &mut buf) {
                        Ok(()) => sum = sum.wrapping_add(balance(&buf)),
                        Err(TxnError::SnapshotTooOld) => {
                            failed = true;
                            break;
                        }
                        Err(e) => panic!("a read failed: {e:?}"),
                    }
                }
                if failed {
                    store.abort(t);
                } else {
                    store.commit(t);
                    assert_eq!(
                        sum,
                        expected,
                        "{} {label} reader {r}: a snapshot saw a total that never existed",
                        store.name()
                    );
                    checks.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }
    let readers = handles.split_off(WRITERS);
    for h in handles {
        h.join().unwrap();
    }
    done.store(true, Ordering::Relaxed);
    for h in readers {
        h.join().unwrap();
    }
    assert!(
        checks.load(Ordering::Relaxed) > 0,
        "{}: no reader finished",
        store.name()
    );
    let mut t = store.begin(0);
    assert_eq!(total(&*store, &mut t, &mut buf).unwrap(), expected);
    store.commit(t);
    for w in 0..WRITERS + READERS {
        store.collect(w);
    }
    let s = store.stats();
    assert_eq!(
        (s.versions, s.version_bytes, s.pinned_bytes),
        (0, 0, 0),
        "{}: garbage left",
        store.name()
    );
}

const W: usize = WRITERS + READERS;

#[test]
fn hyper_steam_keeps_totals() {
    stress("cfg1", Hyper::proven(schema(), W, config(None, None)));
    stress(
        "cfg2",
        Hyper::proven(schema(), W, config(Some(Duration::from_micros(500)), None)),
    );
}

#[test]
fn hyper_without_pruning_keeps_totals() {
    stress("cfg3", Hyper::no_epo(schema(), W, config(None, None)));
}

#[test]
fn copy_on_pin_keeps_totals() {
    stress(
        "cfg4",
        Hyper::copy_on_pin(schema(), W, config(None, Some(Duration::from_micros(300)))),
    );
    stress(
        "cfg5",
        Hyper::copy_on_pin(
            schema(),
            W,
            config(
                Some(Duration::from_millis(1)),
                Some(Duration::from_micros(300)),
            ),
        ),
    );
}

#[test]
fn in_row_slot_keeps_totals() {
    stress("cfg6", InRow::new(schema(), W, config(None, None)));
    stress(
        "cfg7",
        InRow::new(schema(), W, config(Some(Duration::from_micros(500)), None)),
    );
}

#[test]
fn version_arrays_keep_totals() {
    stress("cfg8", Arrays::new(schema(), W, config(None, None)));
    stress(
        "cfg9",
        Arrays::new(schema(), W, config(Some(Duration::from_micros(500)), None)),
    );
}
