//! Adjacency indexes, `CSR` pages plus a delta, over a real data directory (DB 18 decisions 49, 56, 57 and 232 to
//! 234).
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use std::collections::{BTreeMap, BTreeSet};

use crossdb_access::adjacency::{DELETED, INSERTED, merge, pack};
use crossdb_access::{Adjacency, ObjectDirectory, Pages, Writer, anchor};
use crossdb_buffer::{BufferOptions, BufferPool};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::alloc::AllocPage;
use crossdb_page::csr::{Direction, Neighbour};
use crossdb_page::{LogFlush, PageId, PageStore};
use crossdb_recovery::{PageCache, recover};
use crossdb_sys::events::RecordingSink;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, Wal, WalOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-adj-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Opens (and recovers) the data directory.
fn open(dir: &Path) -> Arc<PageCache> {
    let sink = Arc::new(RecordingSink::new());
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    let wal = Arc::new(
        Wal::open(
            storage.clone(),
            None,
            WalOptions {
                segment_size: MIN_SEGMENT_SIZE * 4,
                ..WalOptions::default()
            },
        )
        .unwrap(),
    );
    let log: Arc<dyn LogFlush> = wal.clone();
    let (store, _) = PageStore::open(storage, None, Some(log)).unwrap();
    let pool = BufferPool::new(Arc::new(store), BufferOptions::default(), None).unwrap();
    let cache = Arc::new(PageCache::new(pool, wal.clone()));
    recover(&wal, &cache, None).unwrap();
    cache
}

/// Runs `f` as writer transaction `txn` and commits it.
fn commit<T>(cache: &PageCache, txn: u64, f: impl FnOnce(&mut Writer) -> T) -> T {
    cache.begin_private(txn).unwrap();
    let mut w = Writer::new(cache, txn);
    let out = f(&mut w);
    if cache.is_active(txn) {
        cache.commit(txn, Durability::Durable).unwrap();
    } else {
        cache.end_private(txn).unwrap();
    }
    out
}

/// A new database: its anchor, committed.
fn database(name: &str) -> (PathBuf, Arc<PageCache>) {
    let dir = scratch(name);
    let cache = open(&dir);
    commit(&cache, 1, |w| anchor::create(w).unwrap());
    (dir, cache)
}

/// How many pages of `class` are allocated, the `ALLOC` page included.
fn allocated<P: Pages>(p: &P, class: u8) -> u32 {
    match p.page(PageId::new(class, 0).unwrap()).unwrap() {
        None => 0,
        Some(bytes) => AllocPage::trusted(&bytes[..]).allocated(),
    }
}

fn nb(target: u64, edge: u64) -> Neighbour {
    Neighbour { target, edge }
}

/// A model of the index: each source's set of neighbours.
type Model = BTreeMap<u64, BTreeSet<Neighbour>>;

fn check<P: Pages>(p: &P, a: &Adjacency, model: &Model) {
    let mut sources: BTreeSet<u64> = model.keys().copied().collect();
    sources.extend([0, 1, 2, 999, 1_000_000]);
    for s in sources {
        let want: Vec<_> = model
            .get(&s)
            .map_or(Vec::new(), |n| n.iter().copied().collect());
        assert_eq!(a.neighbours(p, s).unwrap(), want, "source {s}");
    }
}

fn create(cache: &PageCache, txn: u64, class: u8) -> Adjacency {
    commit(cache, txn, |w| {
        Adjacency::create(w, class, 7, Direction::Out).unwrap().0
    })
}

#[test]
fn merge_applies_insertions_and_deletions_in_order() {
    let csr = [nb(1, 1), nb(2, 2), nb(4, 4)];
    let delta = [
        (nb(0, 9), INSERTED),
        (nb(2, 2), DELETED),
        (nb(3, 3), INSERTED),
        (nb(5, 5), DELETED),
    ];
    assert_eq!(
        merge(&csr, &delta),
        vec![nb(0, 9), nb(1, 1), nb(3, 3), nb(4, 4)]
    );
    assert_eq!(merge(&[], &[]), vec![]);
}

#[test]
fn pack_splits_long_lists_and_starts_a_page_after_a_long_gap() {
    let mut lists = BTreeMap::new();
    lists.insert(1u64, (0..600).map(|k| nb(k, k)).collect::<Vec<_>>());
    lists.insert(2, vec![nb(1, 1)]);
    lists.insert(68, vec![nb(1, 2)]);
    lists.insert(133, vec![nb(1, 3)]);
    let pages = pack(12, &lists);
    // 249 neighbours fit a 4 KiB page beside one source: 249 + 249 + 102 for source 1, then source 2 on the third.
    let shape: Vec<_> = pages
        .iter()
        .map(|(h, l)| (h.first_source, h.first_index, h.continues, l.len()))
        .collect();
    assert_eq!(
        shape,
        vec![
            (1, 0, true, 1),
            (1, 249, true, 1),
            (1, 498, false, 2),
            // 65 UIDs lie between sources 2 and 68: more than 64 empty ranges, so a new page; 64 lie between 68 and
            // 133, so they share it.
            (68, 0, false, 66),
        ]
    );
}

#[test]
fn inserts_and_deletes_are_visible_at_once_and_after_rebuilds() {
    let (_, cache) = database("visible");
    let a = create(&cache, 2, 12);
    let mut model = Model::new();
    let mut txn = 3;
    // Parallel edges between the same two nodes stay distinct (decision 233).
    commit(&cache, txn, |w| {
        for (s, n) in [
            (10, nb(20, 100)),
            (10, nb(20, 101)),
            (10, nb(5, 102)),
            (11, nb(10, 103)),
        ] {
            a.insert(w, s, n).unwrap();
            model.entry(s).or_default().insert(n);
        }
        // Visible within the same transaction.
        check(w, &a, &model);
        assert!(a.insert(w, 10, nb(20, 100)).is_err());
    });
    check(&Writer::new(&cache, 99), &a, &model);
    txn += 1;
    let r = commit(&cache, txn, |w| a.rebuild(w).unwrap());
    assert_eq!(r.delta_merged, 4);
    assert_eq!(r.pages_written, 1);
    assert_eq!(a.delta_len(&Writer::new(&cache, 99)).unwrap(), 0);
    check(&Writer::new(&cache, 99), &a, &model);
    // A delete of a CSR edge is a deletion; reinserting it removes the deletion.
    txn += 1;
    commit(&cache, txn, |w| {
        assert!(a.delete(w, 10, nb(20, 100)).unwrap());
        assert!(!a.delete(w, 10, nb(20, 100)).unwrap());
        assert_eq!(
            a.delta_entries(w, 10).unwrap(),
            vec![(nb(20, 100), DELETED)]
        );
        a.insert(w, 10, nb(20, 100)).unwrap();
        assert_eq!(a.delta_len(w).unwrap(), 0);
        // A delete of a delta-only edge removes its insertion.
        a.insert(w, 12, nb(1, 104)).unwrap();
        assert!(a.delete(w, 12, nb(1, 104)).unwrap());
        assert_eq!(a.delta_len(w).unwrap(), 0);
        assert!(a.delete(w, 10, nb(5, 102)).unwrap());
    });
    model.get_mut(&10).unwrap().remove(&nb(5, 102));
    check(&Writer::new(&cache, 99), &a, &model);
    txn += 1;
    commit(&cache, txn, |w| a.rebuild(w).unwrap());
    check(&Writer::new(&cache, 99), &a, &model);
}

#[test]
fn a_random_workload_matches_its_model_through_rebuilds_rollbacks_and_a_crash() {
    let dir = scratch("random");
    let mut model = Model::new();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let a = {
        let cache = open(&dir);
        commit(&cache, 1, |w| anchor::create(w).unwrap());
        let a = create(&cache, 2, 12);
        let mut edge = 1u64;
        for txn in 3..40u64 {
            let rollback = txn % 7 == 0;
            cache.begin_private(txn).unwrap();
            let mut w = Writer::new(&cache, txn);
            let mut m = model.clone();
            for _ in 0..60 {
                // A few hub sources with long lists across pages, and many small ones.
                let s = if rnd(4) == 0 { rnd(3) } else { 100 + rnd(400) };
                let present: Vec<Neighbour> = m
                    .get(&s)
                    .map_or(Vec::new(), |n| n.iter().copied().collect());
                if !present.is_empty() && rnd(3) == 0 {
                    let n = present[rnd(present.len() as u64) as usize];
                    assert!(a.delete(&mut w, s, n).unwrap());
                    m.get_mut(&s).unwrap().remove(&n);
                } else {
                    let n = nb(rnd(1000), edge);
                    edge += 1;
                    a.insert(&mut w, s, n).unwrap();
                    m.entry(s).or_default().insert(n);
                }
            }
            if txn % 5 == 0 {
                for (lo, hi) in a.regions_over(&w, 20).unwrap() {
                    a.rebuild_range(&mut w, lo, hi).unwrap();
                }
            }
            check(&w, &a, &m);
            if rollback {
                cache.rollback(txn).unwrap();
            } else {
                cache.commit(txn, Durability::Durable).unwrap();
                model = m;
            }
            check(&Writer::new(&cache, 99), &a, &model);
        }
        a
    };
    // Recovery after a crash (the cache is dropped without a checkpoint) gives back the committed index.
    let cache = open(&dir);
    check(&Writer::new(&cache, 99), &a, &model);
    commit(&cache, 50, |w| a.rebuild(w).unwrap());
    let r = Writer::new(&cache, 99);
    check(&r, &a, &model);
    assert_eq!(a.delta_len(&r).unwrap(), 0);
    // Hubs 0 to 2 have long lists, so some pages continue.
    assert!(a.pages(&r).unwrap().len() > 3);
}

#[test]
fn freeing_an_index_returns_every_page() {
    let (_, cache) = database("free");
    let before = allocated(&Writer::new(&cache, 99), 12);
    let (a, dir_id, delta_id) = commit(&cache, 2, |w| {
        Adjacency::create(w, 12, 7, Direction::In).unwrap()
    });
    commit(&cache, 3, |w| {
        for k in 0..800 {
            a.insert(w, k % 3, nb(k, k)).unwrap();
        }
        a.rebuild(w).unwrap();
    });
    commit(&cache, 4, |w| {
        a.free_pages(w).unwrap();
        ObjectDirectory::remove(w, dir_id).unwrap();
        ObjectDirectory::remove(w, delta_id).unwrap();
    });
    assert_eq!(allocated(&Writer::new(&cache, 99), 12), before);
}
