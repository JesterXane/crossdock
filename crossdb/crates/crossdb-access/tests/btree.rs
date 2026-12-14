//! The B+tree over a real data directory: its log, page store, buffer pool and page cache.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::alloc::is_allocated;
use crossdb_access::bulk::BulkOptions;
use crossdb_access::{AccessError, Btree, Direction, Pages, ScanOptions, Snapshot, Writer};
use crossdb_buffer::{BufferOptions, BufferPool, PrefetchOptions};
use crossdb_diag::error::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::CheckpointSource;
use crossdb_page::alloc::AllocPage;
use crossdb_page::{LeafKind, LogFlush, PageId, PageStore};
use crossdb_recovery::{CheckpointOptions, Checkpointer, PageCache, Trigger, recover};
use crossdb_sys::events::RecordingSink;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, Wal, WalOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-access-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Db {
    wal: Arc<Wal>,
    cache: Arc<PageCache>,
}

impl Db {
    /// Writes the dirty pages and a checkpoint, so the next open recovers nothing and starts with no page in memory.
    fn checkpoint(&self) {
        self.cache.flush().unwrap();
        let source: Arc<dyn CheckpointSource> = self.cache.clone();
        let c = Checkpointer::start(self.wal.clone(), source, CheckpointOptions::default(), None)
            .unwrap();
        c.take(Trigger::Request).unwrap().expect("a checkpoint");
    }
}

/// Opens (and recovers) the data directory.
fn open(dir: &Path) -> Db {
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
    Db { wal, cache }
}

fn key(n: u32) -> Vec<u8> {
    format!("key-{n:08}").into_bytes()
}

fn uid(n: u64) -> Vec<u8> {
    n.to_le_bytes().to_vec()
}

/// A value with a UID and `extra` bytes after it (as `INCLUDE` columns are).
fn value(n: u64, extra: usize) -> Vec<u8> {
    let mut v = uid(n);
    v.extend(std::iter::repeat_n((n % 251) as u8, extra));
    v
}

/// A deterministic pseudo-random sequence (xorshift64*), so failures repeat.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn all<P: Pages>(t: &Btree, p: &P) -> Vec<(Vec<u8>, Vec<u8>)> {
    t.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn as_ref(b: &Bound<Vec<u8>>) -> Bound<&[u8]> {
    match b {
        Bound::Included(k) => Bound::Included(&k[..]),
        Bound::Excluded(k) => Bound::Excluded(&k[..]),
        Bound::Unbounded => Bound::Unbounded,
    }
}

fn model(m: &BTreeMap<Vec<u8>, Vec<u8>>) -> Vec<(Vec<u8>, Vec<u8>)> {
    m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// How many pages of `class` are allocated, the `ALLOC` page itself included.
fn allocated<P: Pages>(p: &P, class: u8) -> u32 {
    let bytes = p.page(PageId::new(class, 0).unwrap()).unwrap().unwrap();
    AllocPage::trusted(&bytes[..]).allocated()
}

#[test]
fn inserts_split_up_to_several_levels_and_match_a_reference_map() {
    let db = open(&scratch("insert"));
    let mut w = Writer::new(&db.cache, 1);
    let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    let mut m = BTreeMap::new();
    let mut rng = Rng(7);
    for _ in 0..6000 {
        let n = rng.below(1_000_000) as u32;
        let (k, v) = (key(n), value(u64::from(n), (n % 40) as usize));
        match t.insert(&mut w, &k, &v) {
            Ok(()) => assert!(m.insert(k, v).is_none()),
            Err(AccessError::Duplicate { .. }) => assert!(m.contains_key(&k)),
            Err(e) => panic!("{e}"),
        }
    }
    let shape = t.check(&w).unwrap();
    assert_eq!(shape.entries, m.len() as u64);
    assert!(shape.height >= 3, "{shape:?}");
    assert_eq!(all(&t, &w), model(&m));
    for (k, v) in m.iter().step_by(97) {
        assert_eq!(t.get(&w, k).unwrap().as_ref(), Some(v));
    }
    assert_eq!(t.get(&w, b"absent").unwrap(), None);
    // The root kept its page; every node is allocated, plus the ALLOC page.
    assert_eq!(t.root(), PageId::new(12, 1).unwrap());
    assert_eq!(u64::from(allocated(&w, 12)), 1 + shape.leaves + shape.inner);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn deletes_merge_nodes_lower_the_root_and_free_their_pages() {
    let db = open(&scratch("delete"));
    let mut w = Writer::new(&db.cache, 1);
    // A primary tree keeps its rows' Locator entries, which live under the anchor (decision 84).
    crossdb_access::anchor::create(&mut w).unwrap();
    let t = Btree::create(&mut w, 12, LeafKind::Primary).unwrap();
    let mut m = BTreeMap::new();
    for n in 0..4000u32 {
        let (k, v) = (key(n * 7 % 4000), value(u64::from(n) + 1, 200));
        t.insert(&mut w, &k, &v).unwrap();
        m.insert(k, v);
    }
    let full = t.check(&w).unwrap();
    assert!(full.height >= 3);
    let mut rng = Rng(11);
    let mut keys: Vec<Vec<u8>> = m.keys().cloned().collect();
    // Delete in a shuffled order, checking the tree as it shrinks.
    for i in (1..keys.len()).rev() {
        keys.swap(i, rng.below(i as u64 + 1) as usize);
    }
    for (i, k) in keys.iter().enumerate().take(3997) {
        assert_eq!(t.delete(&mut w, k).unwrap(), m.remove(k));
        if i % 500 == 0 {
            t.check(&w).unwrap();
        }
    }
    assert_eq!(t.delete(&mut w, b"absent").unwrap(), None);
    let small = t.check(&w).unwrap();
    assert_eq!(small.entries, 3);
    assert_eq!(small.height, 1, "{small:?}");
    assert_eq!(all(&t, &w), model(&m));
    // Only the ALLOC page, the anchor and the root are left allocated.
    assert_eq!(allocated(&w, 12), 3);
    assert!(is_allocated(&w, t.root()).unwrap());
}

#[test]
fn a_random_mix_of_operations_matches_a_reference_map() {
    let db = open(&scratch("mix"));
    let mut w = Writer::new(&db.cache, 1);
    let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    let mut m: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut rng = Rng(2026);
    for i in 0..20_000u32 {
        let n = rng.below(3000) as u32;
        let k = key(n);
        match rng.below(10) {
            0..=4 => {
                let v = value(rng.next(), rng.below(60) as usize);
                let r = t.insert(&mut w, &k, &v);
                if let std::collections::btree_map::Entry::Vacant(e) = m.entry(k) {
                    r.unwrap();
                    e.insert(v);
                } else {
                    assert!(matches!(r, Err(AccessError::Duplicate { .. })));
                }
            }
            5..=6 => {
                let v = value(rng.next(), rng.below(300) as usize);
                let old = t.update(&mut w, &k, &v).unwrap();
                assert_eq!(old, m.get(&k).cloned());
                if old.is_some() {
                    m.insert(k, v);
                }
            }
            _ => assert_eq!(t.delete(&mut w, &k).unwrap(), m.remove(&k)),
        }
        if i % 2500 == 0 {
            assert_eq!(t.check(&w).unwrap().entries, m.len() as u64);
        }
    }
    assert_eq!(all(&t, &w), model(&m));
}

#[test]
fn range_scans_go_both_ways_with_every_kind_of_bound() {
    let db = open(&scratch("scan"));
    let mut w = Writer::new(&db.cache, 1);
    let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    let mut m = BTreeMap::new();
    for n in (0..3000u32).map(|n| n * 2) {
        t.insert(&mut w, &key(n), &uid(u64::from(n))).unwrap();
        m.insert(key(n), uid(u64::from(n)));
    }
    let bounds = |n: u32| -> [Bound<Vec<u8>>; 3] {
        [
            Bound::Included(key(n)),
            Bound::Excluded(key(n)),
            Bound::Unbounded,
        ]
    };
    for (lo, hi) in [
        (0, 5998),
        (1001, 2999),
        (1000, 1000),
        (4000, 3000),
        (777, 778),
    ] {
        for low in bounds(lo) {
            for high in bounds(hi) {
                // BTreeMap refuses a start after the end, and an equal start and end both excluded.
                let bounded = low != Bound::Unbounded && high != Bound::Unbounded;
                let both_excluded =
                    matches!((&low, &high), (Bound::Excluded(_), Bound::Excluded(_)));
                if bounded && (lo > hi || (lo == hi && both_excluded)) {
                    assert_eq!(
                        t.scan(&w, as_ref(&low), as_ref(&high), Direction::Forward)
                            .unwrap()
                            .count(),
                        0
                    );
                    continue;
                }
                let want: Vec<_> = m
                    .range((low.clone(), high.clone()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let fwd: Vec<_> = t
                    .scan(&w, as_ref(&low), as_ref(&high), Direction::Forward)
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                assert_eq!(fwd, want, "{low:?} {high:?}");
                let mut back: Vec<_> = t
                    .scan(&w, as_ref(&low), as_ref(&high), Direction::Backward)
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                back.reverse();
                assert_eq!(back, want, "{low:?} {high:?} backward");
            }
        }
    }
    // An empty tree scans to nothing.
    let e = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    assert!(all(&e, &w).is_empty());
}

#[test]
fn duplicates_and_oversized_entries_are_refused_with_their_codes() {
    let db = open(&scratch("refuse"));
    let mut w = Writer::new(&db.cache, 1);
    let t = Btree::create(&mut w, 14, LeafKind::Secondary).unwrap();
    t.insert(&mut w, b"a", &uid(1)).unwrap();
    let e = t.insert(&mut w, b"a", &uid(2)).unwrap_err();
    assert_eq!(e.code(), crossdb_diag::Code::UniqueViolation);
    // 16 KiB nodes: an entry may take (16384 − 136) / 6 = 2708, rounded down to 2704 bytes.
    assert_eq!(t.max_entry(), 2704);
    let big = vec![7u8; 2704 - 8 - 8 - 8];
    t.insert(&mut w, b"b", &big).unwrap();
    let e = t
        .insert(&mut w, b"c", &[big.clone(), vec![0]].concat())
        .unwrap_err();
    assert!(
        matches!(
            e,
            AccessError::TooLarge {
                len: 2712,
                max: 2704
            }
        ),
        "{e}"
    );
    assert_eq!(e.code(), crossdb_diag::Code::IndexEntryTooLarge);
    assert!(Btree::create(&mut w, 17, LeafKind::Secondary).is_err());
    assert_eq!(t.get(&w, b"a").unwrap(), Some(uid(1)));
}

/// Each leaf's fill, left to right: its entries' and slots' bytes as stored, in percent of its space after the
/// header and fences.
fn leaf_fills<P: Pages>(t: &Btree, p: &P) -> Vec<f64> {
    let (leaves, _) = t.leaves_from(p, None, usize::MAX).unwrap();
    leaves
        .iter()
        .map(|l| {
            let bytes = p.page(l.id).unwrap().unwrap();
            let n = crossdb_page::BtreePage::trusted(&bytes[..]);
            (n.used() + n.entry_count() as usize * crossdb_page::btree::SLOT_LEN) as f64 * 100.0
                / n.capacity() as f64
        })
        .collect()
}

#[test]
fn a_bulk_load_builds_the_same_entries_filled_to_the_fill_factor() {
    let db = open(&scratch("bulk"));
    let mut w = Writer::new(&db.cache, 1);
    let input: Vec<_> = (0..20_000u32)
        .map(|n| (key(n), value(u64::from(n), 8)))
        .collect();
    let t = Btree::bulk_load(
        &mut w,
        12,
        LeafKind::Secondary,
        input.clone(),
        BulkOptions::default(),
    )
    .unwrap();
    let shape = t.check(&w).unwrap();
    assert_eq!(shape.entries, 20_000);
    assert_eq!(all(&t, &w), input);
    // Leaves are 90% full as stored, after prefix truncation (decision 274): every leaf but the last holds between
    // 85% and 90% of its space in entries and slots.
    let fills = leaf_fills(&t, &w);
    let (last, full) = fills.split_last().unwrap();
    assert!(full.iter().all(|f| (85.0..=90.0).contains(f)), "{fills:?}");
    assert!(*last <= 100.0, "{last}");
    // Keys `key-NNNNNNNN` share most of their bytes with their leaf's fences, so a leaf holds more than the 74 whole
    // 48-byte entries that 90% of 3960 bytes would take.
    assert!(shape.leaves < 20_000 / 74, "{shape:?}");
    // A long shared prefix and long values: the last leaf, with no prefix, takes what does not fit it after all.
    let long: Vec<_> = (0..3_000u32)
        .map(|n| {
            let mut k = vec![b'p'; 200];
            k.extend(format!("{n:08}").into_bytes());
            (k, value(u64::from(n), 8))
        })
        .collect();
    let t2 = Btree::bulk_load(
        &mut w,
        12,
        LeafKind::Secondary,
        long.clone(),
        BulkOptions::default(),
    )
    .unwrap();
    assert_eq!(t2.check(&w).unwrap().entries, 3_000);
    assert_eq!(all(&t2, &w), long);
    // The first leaf has no low fence, so no prefix: its 240-byte entries (6% of the space each) and its 208-byte high
    // fence leave it 83% full. Sized under their 200-byte prefix, the last leaf's entries do not fit it without one: as many
    // as fit go back into a leaf with a high fence, and a new last leaf takes the rest.
    let fills = leaf_fills(&t2, &w);
    let n = fills.len();
    assert!(n > 4, "{fills:?}");
    assert!((80.0..=90.0).contains(&fills[0]), "{fills:?}");
    assert!(
        fills[1..n - 2].iter().all(|f| (85.0..=90.0).contains(f)),
        "{fills:?}"
    );
    assert!(fills.iter().all(|f| *f <= 100.0), "{fills:?}");
    // The loaded tree takes inserts and deletes like any other.
    t.insert(&mut w, b"key-00000000a", &uid(1)).unwrap();
    t.delete(&mut w, &key(5)).unwrap();
    t.check(&w).unwrap();
    // Out of order and fill factors outside 10 to 100 are refused.
    let bad = vec![(key(2), uid(2)), (key(1), uid(1))];
    assert!(
        Btree::bulk_load(&mut w, 12, LeafKind::Secondary, bad, BulkOptions::default()).is_err()
    );
    let opts = BulkOptions { fill_percent: 5 };
    assert!(Btree::bulk_load(&mut w, 12, LeafKind::Secondary, Vec::new(), opts).is_err());
    let empty = Btree::bulk_load(
        &mut w,
        12,
        LeafKind::Secondary,
        Vec::new(),
        BulkOptions::default(),
    )
    .unwrap();
    assert_eq!(empty.check(&w).unwrap().height, 1);
}

#[test]
fn replacing_a_range_of_a_root_leaf_with_many_leaves_of_entries_splits_the_new_root() {
    let db = open(&scratch("replace-root"));
    let mut w = Writer::new(&db.cache, 1);
    let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    for n in 0..10u32 {
        t.insert(&mut w, &key(n * 1_000), &uid(u64::from(n)))
            .unwrap();
    }
    // The range's 30,000 entries take hundreds of leaves: more separators than one inner node routes.
    let entries: Vec<_> = (0..30_000u32)
        .map(|n| (key(n), value(u64::from(n), 8)))
        .collect();
    let old = t
        .replace_range(&mut w, b"key-", None, &entries, &[], 90)
        .unwrap();
    assert_eq!(old.len(), 10);
    let shape = t.check(&w).unwrap();
    assert_eq!(shape.entries, 30_000);
    assert!(shape.height >= 3, "{shape:?}");
    assert_eq!(all(&t, &w), entries);
}

#[test]
fn replacing_a_range_that_ends_inside_a_leaf_loads_that_leaf_its_share() {
    let db = open(&scratch("replace-tail"));
    let mut w = Writer::new(&db.cache, 1);
    let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    for n in 0..3_000u32 {
        t.insert(&mut w, &key(n), &value(u64::from(n), 40)).unwrap();
    }
    // The range ends at key 1,503, inside a leaf that keeps its keys from 1,503 on: once the range's old entries
    // are deleted, that leaf still starts below the range's end, and the new entries above its low fence go there.
    let (lo, hi) = (key(500), key(1_503));
    let entries: Vec<_> = (500..1_503u32)
        .map(|n| {
            let mut k = key(n);
            k.push(b'x');
            (k, value(u64::from(n) + 10_000, 40))
        })
        .collect();
    let old = t
        .replace_range(&mut w, &lo, Some(&hi), &entries, &[100, 400, 401, 900], 90)
        .unwrap();
    assert_eq!(old.len(), 1_003);
    let shape = t.check(&w).unwrap();
    assert_eq!(shape.entries, 3_000);
    let mut want: Vec<_> = (0..500u32)
        .chain(1_503..3_000)
        .map(|n| (key(n), value(u64::from(n), 40)))
        .collect();
    want.extend(entries);
    want.sort();
    assert_eq!(all(&t, &w), want);
}

#[test]
fn a_reader_pinned_before_a_commit_keeps_the_tree_it_saw() {
    let db = open(&scratch("snapshot"));
    // Transaction 1 builds a tree and commits it as the writer.
    db.cache.begin_private(1).unwrap();
    let mut w = Writer::new(&db.cache, 1);
    let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    for n in 0..500u32 {
        t.insert(&mut w, &key(n), &uid(u64::from(n))).unwrap();
    }
    db.cache.commit(1, Durability::Durable).unwrap();
    let before = db.cache.pin();
    // Transaction 2 splits and merges many nodes.
    db.cache.begin_private(2).unwrap();
    let mut w = Writer::new(&db.cache, 2);
    for n in 500..3000u32 {
        t.insert(&mut w, &key(n), &uid(u64::from(n))).unwrap();
    }
    for n in 0..400u32 {
        t.delete(&mut w, &key(n)).unwrap();
    }
    // A reader pinned before it sees none of it, even before the commit.
    let old = Snapshot::new(&db.cache, before);
    assert_eq!(all(&t, &old).len(), 500);
    db.cache.commit(2, Durability::Durable).unwrap();
    assert_eq!(all(&t, &old).len(), 500);
    t.check(&old).unwrap();
    let after = db.cache.pin();
    let new = Snapshot::new(&db.cache, after);
    assert_eq!(all(&t, &new).len(), 2600);
    t.check(&new).unwrap();
    db.cache.unpin(before);
    db.cache.unpin(after);
}

#[test]
fn a_rolled_back_writer_leaves_the_tree_as_it_was() {
    let db = open(&scratch("rollback"));
    db.cache.begin_private(1).unwrap();
    let mut w = Writer::new(&db.cache, 1);
    let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    for n in 0..300u32 {
        t.insert(&mut w, &key(n), &uid(u64::from(n))).unwrap();
    }
    db.cache.commit(1, Durability::Durable).unwrap();
    let pages = allocated(&Writer::new(&db.cache, 9), 12);
    db.cache.begin_private(2).unwrap();
    let mut w = Writer::new(&db.cache, 2);
    for n in 300..2000u32 {
        t.insert(&mut w, &key(n), &uid(u64::from(n))).unwrap();
    }
    for n in 0..250u32 {
        t.delete(&mut w, &key(n)).unwrap();
    }
    db.cache.rollback(2).unwrap();
    let r = Writer::new(&db.cache, 9);
    assert_eq!(
        all(&t, &r),
        (0..300u32)
            .map(|n| (key(n), uid(u64::from(n))))
            .collect::<Vec<_>>()
    );
    t.check(&r).unwrap();
    assert_eq!(allocated(&r, 12), pages);
}

#[test]
fn committed_splits_and_merges_survive_a_crash_and_an_unfinished_writer_does_not() {
    let dir = scratch("crash");
    let (root, want) = {
        let db = open(&dir);
        db.cache.begin_private(1).unwrap();
        let mut w = Writer::new(&db.cache, 1);
        let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
        let mut m = BTreeMap::new();
        for n in 0..3000u32 {
            let k = key(n * 13 % 3000);
            t.insert(&mut w, &k, &value(u64::from(n), 16)).unwrap();
            m.insert(k, value(u64::from(n), 16));
        }
        for n in 0..1000u32 {
            m.remove(&key(n));
            t.delete(&mut w, &key(n)).unwrap();
        }
        db.cache.commit(1, Durability::Durable).unwrap();
        // Transaction 2 changes the tree but never commits: a crash takes it.
        db.cache.begin_private(2).unwrap();
        let mut w = Writer::new(&db.cache, 2);
        for n in 3000..4000u32 {
            t.insert(&mut w, &key(n), &uid(1)).unwrap();
        }
        (t.root(), model(&m))
        // Dropped without a checkpoint: the data files never got the pages, and the log holds transaction 2's
        // changes with no commit, which recovery undoes.
    };
    let db = open(&dir);
    let t = Btree::open(root, LeafKind::Secondary);
    let r = Writer::new(&db.cache, 9);
    assert_eq!(all(&t, &r), want);
    t.check(&r).unwrap();
}

#[test]
fn scans_read_the_next_leaves_ahead_through_the_prefetcher() {
    let dir = scratch("prefetch");
    let (root, n) = {
        let db = open(&dir);
        db.cache.begin_private(1).unwrap();
        let mut w = Writer::new(&db.cache, 1);
        let input: Vec<_> = (0..20_000u32)
            .map(|n| (key(n), value(u64::from(n), 8)))
            .collect();
        let t = Btree::bulk_load(
            &mut w,
            12,
            LeafKind::Secondary,
            input,
            BulkOptions::default(),
        )
        .unwrap();
        db.cache.commit(1, Durability::Durable).unwrap();
        db.checkpoint();
        (
            t.root(),
            t.check(&Writer::new(&db.cache, 9)).unwrap().leaves,
        )
    };
    // A fresh process: no leaf is in memory.
    let db = open(&dir);
    let pool = db.cache.pool();
    pool.start_prefetcher(PrefetchOptions::default()).unwrap();
    let t = Btree::open(root, LeafKind::Secondary);
    let seq = db.cache.pin();
    let r = Snapshot::new(&db.cache, seq);
    let before = pool.stats();
    let fwd: Vec<_> = t
        .scan(&r, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(fwd.len(), 20_000);
    let s = pool.stats();
    // Every leaf but the first under each parent is asked for ahead of the scan, and every one asked for is used.
    let issued = s.prefetch_issued - before.prefetch_issued;
    assert!(issued >= n * 9 / 10 && issued < n, "{s:?} for {n} leaves");
    assert_eq!(s.prefetch_used, s.prefetch_issued, "{s:?}");
    assert_eq!(s.prefetch_failed, 0);
    db.cache.unpin(seq);

    // Backward, from a fresh pool again, with prefetch off and then on.
    drop(db);
    let db = open(&dir);
    let pool = db.cache.pool();
    pool.start_prefetcher(PrefetchOptions::default()).unwrap();
    let seq = db.cache.pin();
    let r = Snapshot::new(&db.cache, seq);
    let off = ScanOptions { prefetch: 0 };
    let back: Vec<_> = t
        .scan_with(
            &r,
            Bound::Unbounded,
            Bound::Included(&key(9_999)),
            Direction::Backward,
            off,
        )
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(back.len(), 10_000);
    assert_eq!(pool.stats().prefetch_issued, 0);
    let back: Vec<_> = t
        .scan(
            &r,
            Bound::Included(&key(10_000)),
            Bound::Unbounded,
            Direction::Backward,
        )
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(back.len(), 10_000);
    assert_eq!(back.first().unwrap().0, key(19_999));
    assert_eq!(back.last().unwrap().0, key(10_000));
    assert!(pool.stats().prefetch_issued > 0);
    db.cache.unpin(seq);
}

#[test]
fn a_diff_of_two_snapshots_reads_only_changed_leaves_and_matches_a_reference() {
    let db = open(&scratch("diff"));
    db.cache.begin_private(1).unwrap();
    let mut w = Writer::new(&db.cache, 1);
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = (0..6_000u32)
        .map(|n| (key(n * 2), value(u64::from(n), 8)))
        .collect();
    let t = Btree::bulk_load(
        &mut w,
        12,
        LeafKind::Secondary,
        model.clone(),
        BulkOptions::default(),
    )
    .unwrap();
    db.cache.commit(1, Durability::Durable).unwrap();
    let leaves = t.check(&Writer::new(&db.cache, 9)).unwrap().leaves;
    let s = db.cache.pin();
    // Transaction 2 inserts, updates and deletes keys in a few narrow ranges, splitting some leaves.
    db.cache.begin_private(2).unwrap();
    let mut w = Writer::new(&db.cache, 2);
    let old = model.clone();
    let mut rng = Rng(7);
    for _ in 0..300 {
        let n = 1_000 + rng.below(400) as u32;
        let k = key(n);
        match rng.below(3) {
            0 => {
                let v = value(u64::from(n) + 1_000_000, 8);
                if model.contains_key(&k) {
                    t.update(&mut w, &k, &v).unwrap();
                } else {
                    t.insert(&mut w, &k, &v).unwrap();
                }
                model.insert(k, v);
            }
            1 => {
                t.delete(&mut w, &k).unwrap();
                model.remove(&k);
            }
            _ => {
                let v = value(u64::from(n) + 2_000_000, 8);
                if model.contains_key(&k) {
                    t.update(&mut w, &k, &v).unwrap();
                    model.insert(k, v);
                }
            }
        }
    }
    db.cache.commit(2, Durability::Durable).unwrap();
    let s2 = db.cache.pin();
    let d = t
        .diff(&Snapshot::new(&db.cache, s), &Snapshot::new(&db.cache, s2))
        .unwrap();
    let mut removed = Vec::new();
    let mut added = Vec::new();
    for (k, v) in &old {
        if model.get(k) != Some(v) {
            removed.push((k.clone(), v.clone()));
        }
    }
    for (k, v) in &model {
        if old.get(k) != Some(v) {
            added.push((k.clone(), v.clone()));
        }
    }
    assert_eq!(d.removed, removed);
    assert_eq!(d.added, added);
    assert!(
        d.changed_leaves > 0 && d.changed_leaves * 4 < leaves,
        "{d:?}"
    );
    // A snapshot against itself has no difference.
    let same = t
        .diff(&Snapshot::new(&db.cache, s2), &Snapshot::new(&db.cache, s2))
        .unwrap();
    assert_eq!(same, Default::default());
    db.cache.unpin(s);
    db.cache.unpin(s2);
}
