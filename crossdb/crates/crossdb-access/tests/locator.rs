//! The anchor, the Locator, UID blocks and the object directory over a real data directory (DB 18 decisions 31 to
//! 34 and 75 to 81).
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::alloc::{allocate, free, is_allocated};
use crossdb_access::anchor::{self, OBJECT_ID_LIMIT};
use crossdb_access::{
    AccessError, Btree, BulkLoader, BulkOptions, Direction, Locator, Object, ObjectDirectory,
    ObjectKind, Pages, UidBlocks, Writer,
};
use crossdb_buffer::{BufferOptions, BufferPool};
use crossdb_diag::Code;
use crossdb_diag::error::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::alloc::AllocPage;
use crossdb_page::anchor::{AnchorField, anchor_id};
use crossdb_page::locator::{K, UID_LIMIT};
use crossdb_page::{LeafKind, LogFlush, PageId, PageStore, PageType};
use crossdb_recovery::{PageCache, recover};
use crossdb_sys::events::RecordingSink;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, Wal, WalOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-locator-{name}-{}-{}",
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
    let bytes = p.page(PageId::new(class, 0).unwrap()).unwrap().unwrap();
    AllocPage::trusted(&bytes[..]).allocated()
}

fn coordinates<P: Pages>(p: &P, uids: impl Iterator<Item = u64>) -> BTreeMap<u64, u64> {
    uids.filter_map(|u| Locator::get(p, u).unwrap().map(|c| (u, c)))
        .collect()
}

/// UIDs on several array pages under several level-1 pages.
fn spread() -> Vec<u64> {
    let mut v: Vec<u64> = (1..40).collect();
    v.extend([
        K - 1,
        K,
        K + 1,
        2 * K + 5,
        K * K - 1,
        K * K,
        3 * K * K + 7 * K + 9,
    ]);
    v.push(UID_LIMIT - 1);
    v
}

#[test]
fn the_anchor_is_page_12_1_with_both_counters_at_one() {
    let (_, cache) = database("anchor");
    let r = Writer::new(&cache, 9);
    assert!(anchor::exists(&r).unwrap());
    assert!(is_allocated(&r, anchor_id()).unwrap());
    let fields: Vec<u64> = [
        AnchorField::UidHighWater,
        AnchorField::LocatorRoot,
        AnchorField::ObjectDirectory,
        AnchorField::NextObjectId,
    ]
    .iter()
    .map(|&f| anchor::get(&r, f).unwrap())
    .collect();
    assert_eq!(fields, vec![1, 0, 0, 1]);
    let again = commit(&cache, 2, |w| anchor::create(w).unwrap_err());
    assert_eq!(again.code(), Code::InvalidArgument);
}

#[test]
fn set_get_and_clear_match_a_reference_map_and_free_empty_pages() {
    let (_, cache) = database("locator");
    let uids = spread();
    let mut m = BTreeMap::new();
    commit(&cache, 2, |w| {
        for (i, &u) in uids.iter().enumerate() {
            assert_eq!(Locator::set(w, u, i as u64 * 3).unwrap(), None);
            m.insert(u, i as u64 * 3);
        }
        // A record that moves changes only its entry.
        assert_eq!(Locator::set(w, 5, 1_000).unwrap(), Some(12));
        m.insert(5, 1_000);
        assert_eq!(Locator::get(w, 41).unwrap(), None);
        assert_eq!(Locator::clear(w, 41).unwrap(), None);
    });
    let r = Writer::new(&cache, 9);
    assert_eq!(coordinates(&r, uids.iter().copied()), m);
    // Root, 4 level-1 pages (0, 3, K² and the last), 7 array pages, the ALLOC page.
    assert_eq!(allocated(&r, 16), 1 + 1 + 4 + 7);
    commit(&cache, 3, |w| {
        for &u in &uids {
            assert_eq!(Locator::clear(w, u).unwrap(), m.remove(&u));
        }
    });
    let r = Writer::new(&cache, 9);
    assert!(coordinates(&r, uids.iter().copied()).is_empty());
    // Only the root is left.
    assert_eq!(allocated(&r, 16), 2);
}

#[test]
fn a_rolled_back_transaction_leaves_the_locator_as_it_was() {
    let (_, cache) = database("rollback");
    let uids = spread();
    commit(&cache, 2, |w| {
        for &u in &uids[..20] {
            Locator::set(w, u, u * 2).unwrap();
        }
    });
    let r = Writer::new(&cache, 9);
    let before = coordinates(&r, uids.iter().copied());
    let pages = allocated(&r, 16);
    cache.begin_private(3).unwrap();
    let mut w = Writer::new(&cache, 3);
    for &u in &uids {
        Locator::set(&mut w, u, u + 7).unwrap();
    }
    for &u in &uids[..10] {
        Locator::clear(&mut w, u).unwrap();
    }
    // Coordinate 0 is a value at level 0, not a hole.
    Locator::set(&mut w, 30, 0).unwrap();
    cache.rollback(3).unwrap();
    let r = Writer::new(&cache, 9);
    assert_eq!(coordinates(&r, uids.iter().copied()), before);
    assert_eq!(allocated(&r, 16), pages);
}

#[test]
fn committed_entries_survive_a_crash_and_an_unfinished_writer_does_not() {
    let dir = scratch("crash");
    let uids = spread();
    let want = {
        let cache = open(&dir);
        commit(&cache, 1, |w| anchor::create(w).unwrap());
        commit(&cache, 2, |w| {
            for &u in &uids {
                Locator::set(w, u, u ^ 0x55).unwrap();
            }
            Locator::clear(w, K).unwrap();
        });
        let want = coordinates(&Writer::new(&cache, 9), uids.iter().copied());
        // Transaction 3 changes entries and pages but never commits: the crash takes it.
        cache.begin_private(3).unwrap();
        let mut w = Writer::new(&cache, 3);
        for &u in &uids[20..] {
            Locator::clear(&mut w, u).unwrap();
        }
        Locator::set(&mut w, 9 * K * K, 1).unwrap();
        Locator::set(&mut w, 2, 0).unwrap();
        want
    };
    let cache = open(&dir);
    let r = Writer::new(&cache, 9);
    assert_eq!(coordinates(&r, uids.iter().copied()), want);
    assert_eq!(Locator::get(&r, 9 * K * K).unwrap(), None);
}

#[test]
fn uids_come_in_blocks_that_raise_the_mark_first_and_restart_at_it() {
    let (dir, cache) = database("uids");
    let mut blocks = UidBlocks::new();
    let got: Vec<u64> = commit(&cache, 2, |w| {
        (0..3).map(|_| blocks.take(w).unwrap()).collect()
    });
    assert_eq!(got, vec![1, 2, 3]);
    let r = Writer::new(&cache, 9);
    assert_eq!(anchor::get(&r, AnchorField::UidHighWater).unwrap(), 4_097);
    // The rest of the block needs no change to the anchor.
    commit(&cache, 3, |w| assert_eq!(blocks.take(w).unwrap(), 4));
    assert!(!cache.is_active(3));
    // A transaction that takes the next block and rolls back puts the mark back; the next call notices.
    let mut fresh = UidBlocks::new();
    cache.begin_private(4).unwrap();
    let mut w = Writer::new(&cache, 4);
    assert_eq!(fresh.take(&mut w).unwrap(), 4_097);
    cache.rollback(4).unwrap();
    commit(&cache, 5, |w| assert_eq!(fresh.take(w).unwrap(), 4_097));
    drop(cache);
    // After a restart, the next block starts at the mark.
    let cache = open(&dir);
    let mut after = UidBlocks::new();
    commit(&cache, 6, |w| assert_eq!(after.take(w).unwrap(), 8_193));
}

#[test]
fn running_out_of_ids_fails_with_its_code() {
    let (_, cache) = database("exhausted");
    commit(&cache, 2, |w| {
        anchor::set(w, AnchorField::NextObjectId, OBJECT_ID_LIMIT - 1).unwrap();
        assert_eq!(anchor::new_object_id(w).unwrap(), OBJECT_ID_LIMIT - 1);
        let e = anchor::new_object_id(w).unwrap_err();
        assert_eq!(e.code(), Code::IdSpaceExhausted);
        assert!(matches!(e, AccessError::Exhausted { .. }));
        assert_eq!(
            Locator::set(w, UID_LIMIT, 1).unwrap_err().code(),
            Code::IdSpaceExhausted
        );
        assert_eq!(
            Locator::get(w, 0).unwrap_err().code(),
            Code::InvalidArgument
        );
        anchor::set(w, AnchorField::UidHighWater, UID_LIMIT - 10).unwrap();
        assert_eq!(
            UidBlocks::new().take(w).unwrap_err().code(),
            Code::IdSpaceExhausted
        );
    });
}

#[test]
fn the_object_directory_records_each_tree_and_survives_a_restart() {
    let (dir, cache) = database("directory");
    let (table, index) = commit(&cache, 2, |w| {
        let (t, table) = ObjectDirectory::create(w, ObjectKind::Primary, 16).unwrap();
        let (i, index) = ObjectDirectory::create(w, ObjectKind::Secondary, 14).unwrap();
        assert_eq!((t, i), (1, 2));
        table.tree().insert(w, b"k", &7u64.to_le_bytes()).unwrap();
        (table, index)
    });
    commit(&cache, 3, |w| {
        let (id, _) = ObjectDirectory::create(w, ObjectKind::CoAccess, 16).unwrap();
        assert_eq!(id, 3);
        assert_eq!(
            ObjectDirectory::remove(w, 3).unwrap().unwrap().kind,
            ObjectKind::CoAccess
        );
        assert_eq!(ObjectDirectory::remove(w, 3).unwrap(), None);
    });
    drop(cache);
    let cache = open(&dir);
    let r = Writer::new(&cache, 9);
    assert_eq!(ObjectDirectory::get(&r, 1).unwrap(), Some(table));
    assert_eq!(ObjectDirectory::get(&r, 9).unwrap(), None);
    assert_eq!(
        ObjectDirectory::list(&r).unwrap(),
        vec![(1, table), (2, index)]
    );
    assert_eq!(index.tree().kind(), LeafKind::Secondary);
    assert_eq!(
        table.tree().get(&r, b"k").unwrap(),
        Some(7u64.to_le_bytes().to_vec())
    );
    assert_eq!(anchor::get(&r, AnchorField::NextObjectId).unwrap(), 4);
}

#[test]
fn a_transaction_never_gets_back_its_own_free_but_reuses_a_committed_one_of_any_type() {
    let (_, cache) = database("reuse");
    // A 64 KiB B+tree root, then freed in a later committed transaction.
    let node = commit(&cache, 2, |w| {
        Btree::create(w, 16, LeafKind::Secondary).unwrap().root()
    });
    commit(&cache, 3, |w| {
        free(w, node).unwrap();
        // Freed by this transaction: not handed back.
        let other = allocate(w, 16).unwrap();
        assert_ne!(other, node);
        free(w, other).unwrap();
    });
    // The next transaction gets it and formats it as a LOCATOR page: the Locator's root.
    commit(&cache, 4, |w| Locator::set(w, 1, 5).unwrap());
    let r = Writer::new(&cache, 9);
    let root = anchor::root(&r, AnchorField::LocatorRoot).unwrap().unwrap();
    assert_eq!(root, node);
    let bytes = r.page(root).unwrap().unwrap();
    assert_eq!(bytes[8..10], (PageType::Locator as u16).to_le_bytes());
    assert_eq!(Locator::get(&r, 1).unwrap(), Some(5));
}

/// A primary tree's value: the UID, then a body.
fn row(uid: u64) -> Vec<u8> {
    let mut v = uid.to_le_bytes().to_vec();
    v.extend(std::iter::repeat_n(uid as u8, 120));
    v
}

fn pk(n: u64) -> Vec<u8> {
    format!("pk-{n:08}").into_bytes()
}

#[test]
fn primary_trees_keep_each_rows_locator_entry_on_its_leaf() {
    let (_, cache) = database("primary");
    // A bulk load, then inserts that split leaves and the root, all committed.
    let t = commit(&cache, 2, |w| {
        let t = Btree::bulk_load(
            w,
            12,
            LeafKind::Primary,
            (1..=300).map(|n| (pk(n * 2), row(n))),
            crossdb_access::bulk::BulkOptions::default(),
        )
        .unwrap();
        for n in 301..=900 {
            t.insert(w, &pk((n - 300) * 2 - 1), &row(n)).unwrap();
        }
        t.check(w).unwrap();
        t
    });
    let r = Writer::new(&cache, 9);
    let leaf_of_first = Locator::get(&r, 1).unwrap().unwrap();
    assert!(
        r.page(PageId::from_raw(leaf_of_first).unwrap())
            .unwrap()
            .is_some()
    );
    // A transaction that deletes and moves many rows, then rolls back, leaves every entry as it was.
    cache.begin_private(3).unwrap();
    let mut w = Writer::new(&cache, 3);
    for n in 1..=250 {
        t.delete(&mut w, &pk(n * 2)).unwrap();
        Locator::clear(&mut w, n).unwrap();
    }
    for n in 901..=1500 {
        t.insert(&mut w, &pk(10_000 + n), &row(n)).unwrap();
    }
    t.check(&w).unwrap();
    cache.rollback(3).unwrap();
    let r = Writer::new(&cache, 9);
    t.check(&r).unwrap();
    assert_eq!(Locator::get(&r, 1).unwrap(), Some(leaf_of_first));
    assert_eq!(Locator::get(&r, 1000).unwrap(), None);
}

fn ikey(n: u32) -> Vec<u8> {
    format!("index-key-{n:08}").into_bytes()
}

#[test]
fn a_bulk_load_in_committed_chunks_matches_one_load_and_frees_every_page() {
    let (_dir, cache) = database("chunked");
    let input: Vec<_> = (0..12_000u32)
        .map(|n| (ikey(n), u64::from(n).to_le_bytes().to_vec()))
        .collect();
    let before = commit(&cache, 2, |w| allocated(w, 12));
    // Decision 124: the build registers its first leaf as a Building object, in the transaction that starts it.
    let (id, mut loader) = commit(&cache, 3, |w| {
        let mut l = BulkLoader::new(w, 12, LeafKind::Secondary, BulkOptions::default()).unwrap();
        l.push(w, Vec::new()).unwrap();
        let o = Object {
            root: l.first_leaf(),
            kind: ObjectKind::Building,
        };
        (ObjectDirectory::register(w, o).unwrap(), l)
    });
    let mut txn = 4;
    for chunk in input.chunks(1_000) {
        commit(&cache, txn, |w| loader.push(w, chunk.to_vec()).unwrap());
        txn += 1;
        // After each chunk, the committed leaves are one chain from the first leaf holding every entry so far.
        let r = Writer::new(&cache, 99);
        let first = Btree::open(loader.first_leaf(), LeafKind::Secondary);
        let pages = first.pages(&r).unwrap();
        let mut seen = 0;
        for p in &pages {
            let bytes = r.page(*p).unwrap().unwrap();
            seen += crossdb_page::BtreePage::trusted(&bytes[..]).entry_count();
        }
        assert_eq!(seen as usize, (txn - 4) as usize * 1_000);
    }
    let tree = commit(&cache, txn, |w| {
        let t = loader.finish(w).unwrap();
        let o = Object {
            root: t.root(),
            kind: ObjectKind::Secondary,
        };
        let was = ObjectDirectory::set(w, id, o).unwrap().unwrap();
        assert_eq!(was.kind, ObjectKind::Building);
        t
    });
    let one = commit(&cache, txn + 1, |w| {
        Btree::bulk_load(
            w,
            12,
            LeafKind::Secondary,
            input.clone(),
            BulkOptions::default(),
        )
        .unwrap()
    });
    let r = Writer::new(&cache, 99);
    assert_eq!(
        ObjectDirectory::get(&r, id).unwrap().unwrap().root,
        tree.root()
    );
    let a = tree.check(&r).unwrap();
    assert_eq!(a, one.check(&r).unwrap());
    let scan = |t: &Btree| -> Vec<_> {
        t.scan(&r, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(scan(&tree), input);
    assert_eq!(scan(&one), input);
    // Freeing both trees gives back every page they took.
    let freed = commit(&cache, txn + 2, |w| {
        ObjectDirectory::remove(w, id).unwrap().unwrap();
        tree.free_pages(w).unwrap() + one.free_pages(w).unwrap()
    });
    assert_eq!(freed, 2 * (a.leaves + a.inner));
    let after = commit(&cache, txn + 3, |w| allocated(w, 12));
    assert_eq!(after, before);
}
