//! Compressed leaves (DB 18 decisions 134 to 140) over a real data directory: compressing runs of leaves, reads and
//! scans through them, writes as deltas, expansion back to uncompressed leaves, the empty-leaf rule, the Locator of
//! a primary tree, rollback and crash recovery.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::{AccessError, Btree, Direction, Pages, Writer};
use crossdb_buffer::{BufferOptions, BufferPool};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::alloc::AllocPage;
use crossdb_page::btree::CODEC_LZ4;
use crossdb_page::{BtreePage, LeafKind, LogFlush, PageId, PageStore};
use crossdb_recovery::{PageCache, recover};
use crossdb_sys::events::RecordingSink;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, Wal, WalOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-compressed-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Db {
    cache: Arc<PageCache>,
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
    Db { cache }
}

fn key(n: u32) -> Vec<u8> {
    format!("customer-{n:08}").into_bytes()
}

/// A value that compresses well: the UID, then 24 bytes of one repeated byte.
fn value(n: u64) -> Vec<u8> {
    let mut v = n.to_le_bytes().to_vec();
    v.extend(std::iter::repeat_n(0x5A, 24));
    v
}

/// A deterministic pseudo-random sequence (xorshift64*), so failures repeat.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) % n
    }
}

fn all<P: Pages>(t: &Btree, p: &P) -> Vec<(Vec<u8>, Vec<u8>)> {
    t.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn model(m: &BTreeMap<Vec<u8>, Vec<u8>>) -> Vec<(Vec<u8>, Vec<u8>)> {
    m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn allocated<P: Pages>(p: &P, class: u8) -> u32 {
    let bytes = p.page(PageId::new(class, 0).unwrap()).unwrap().unwrap();
    AllocPage::trusted(&bytes[..]).allocated()
}

/// Each leaf in key order: its page and whether it is compressed.
fn leaves<P: Pages>(t: &Btree, p: &P) -> Vec<(PageId, bool)> {
    t.leaf_lsns(p)
        .unwrap()
        .into_iter()
        .map(|(id, _)| {
            let bytes = p.page(id).unwrap().unwrap();
            (id, BtreePage::trusted(&bytes[..]).codec() == CODEC_LZ4)
        })
        .collect()
}

/// A leaf's entries, decoded when it is compressed.
fn leaf_entries<P: Pages>(p: &P, id: PageId) -> Vec<(Vec<u8>, Vec<u8>)> {
    let bytes = p.page(id).unwrap().unwrap();
    BtreePage::trusted(&bytes[..]).leaf_entries()
}

/// Compresses every run it can, from the first key on, `step` keys apart.
fn compress_all<W: crossdb_access::PagesMut>(t: &Btree, w: &mut W, keys: &[Vec<u8>]) -> (u32, u32) {
    let (mut before, mut after) = (0, 0);
    for k in keys.iter().step_by(40) {
        let c = t.compress_leaves(w, k, 1000).unwrap();
        before += c.before;
        after += c.after;
    }
    (before, after)
}

/// A tree of `n` entries with keys `0, 3, 6, …` (gaps for later inserts), in size class 12 (4 KiB).
fn filled<W: crossdb_access::PagesMut>(
    w: &mut W,
    kind: LeafKind,
    n: u32,
) -> (Btree, BTreeMap<Vec<u8>, Vec<u8>>) {
    let t = Btree::create(w, 12, kind).unwrap();
    let mut m = BTreeMap::new();
    for i in 0..n {
        let (k, v) = (key(i * 3), value(u64::from(i) + 1));
        t.insert(w, &k, &v).unwrap();
        m.insert(k, v);
    }
    (t, m)
}

#[test]
fn compressing_runs_saves_pages_and_every_read_sees_the_same_entries() {
    let db = open(&scratch("reads"));
    let mut w = Writer::new(&db.cache, 1);
    let (t, m) = filled(&mut w, LeafKind::Secondary, 6000);
    let plain = t.check(&w).unwrap();
    let pages = allocated(&w, 12);
    let keys: Vec<_> = m.keys().cloned().collect();
    let (before, after) = compress_all(&t, &mut w, &keys);
    assert!(after < before, "{before} leaves became {after}");
    let shape = t.check(&w).unwrap();
    assert_eq!(shape.entries, plain.entries);
    assert!(shape.leaves < plain.leaves, "{shape:?} vs {plain:?}");
    assert!(allocated(&w, 12) < pages);
    let compressed = leaves(&t, &w).iter().filter(|(_, c)| *c).count();
    assert!(compressed > 0);
    assert_eq!(all(&t, &w), model(&m));
    let back: Vec<_> = t
        .scan(&w, Bound::Unbounded, Bound::Unbounded, Direction::Backward)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(back, model(&m).into_iter().rev().collect::<Vec<_>>());
    // Bounded scans that start inside compressed leaves.
    let (lo, hi) = (key(3 * 1000 + 1), key(3 * 1200));
    let got: Vec<_> = t
        .scan(
            &w,
            Bound::Excluded(&lo[..]),
            Bound::Included(&hi[..]),
            Direction::Forward,
        )
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let want: Vec<_> = m
        .range::<Vec<u8>, _>((Bound::Excluded(&lo), Bound::Included(&hi)))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(got, want);
    for (k, v) in m.iter().step_by(37) {
        assert_eq!(t.get(&w, k).unwrap().as_ref(), Some(v));
    }
    assert_eq!(t.get(&w, &key(1)).unwrap(), None);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn writes_go_to_deltas_and_expand_full_leaves_matching_a_reference_map() {
    let db = open(&scratch("writes"));
    let mut w = Writer::new(&db.cache, 1);
    let (t, mut m) = filled(&mut w, LeafKind::Secondary, 4000);
    let keys: Vec<_> = m.keys().cloned().collect();
    compress_all(&t, &mut w, &keys);
    let mut rng = Rng(5);
    let mut expanded = false;
    for step in 0..6000u32 {
        let n = rng.below(12_000) as u32;
        let k = key(n);
        match rng.below(3) {
            0 => {
                let v = value(u64::from(n) + 7);
                match t.insert(&mut w, &k, &v) {
                    Ok(()) => assert!(m.insert(k, v).is_none()),
                    Err(AccessError::Duplicate { .. }) => assert!(m.contains_key(&k)),
                    Err(e) => panic!("{e}"),
                }
            }
            1 => {
                let v = value(u64::from(n) + 9);
                let old = t.update(&mut w, &k, &v).unwrap();
                assert_eq!(old, m.get(&k).cloned());
                if old.is_some() {
                    m.insert(k, v);
                }
            }
            _ => assert_eq!(t.delete(&mut w, &k).unwrap(), m.remove(&k)),
        }
        if step % 500 == 0 {
            t.check(&w).unwrap();
            let now = leaves(&t, &w);
            expanded |= now.iter().any(|(_, c)| !c);
        }
    }
    t.check(&w).unwrap();
    assert!(expanded, "some leaf was expanded or stayed uncompressed");
    assert!(
        leaves(&t, &w).iter().any(|(_, c)| *c),
        "some leaf is still compressed"
    );
    assert_eq!(all(&t, &w), model(&m));
    // Delete everything: compressed leaves that lose their last entry are expanded and freed.
    let rest: Vec<_> = m.keys().cloned().collect();
    for k in &rest {
        assert!(t.delete(&mut w, k).unwrap().is_some());
    }
    let shape = t.check(&w).unwrap();
    assert_eq!((shape.entries, shape.height), (0, 1));
    assert_eq!(allocated(&w, 12), 2, "the ALLOC page and the root");
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn an_empty_leaf_between_compressed_leaves_is_freed_and_its_neighbour_rebuilt() {
    let db = open(&scratch("empty"));
    let mut w = Writer::new(&db.cache, 1);
    let (t, mut m) = filled(&mut w, LeafKind::Secondary, 600);
    let first = leaves(&t, &w);
    assert!(first.len() >= 6, "{}", first.len());
    // Compress the first two leaves into one, leave the third alone, and compress from the fourth on.
    let k0 = leaf_entries(&w, first[0].0)[0].0.clone();
    let c = t.compress_leaves(&mut w, &k0, 2).unwrap();
    assert_eq!((c.before, c.after), (2, 1));
    let middle = first[2].0;
    let k3 = leaf_entries(&w, first[3].0)[0].0.clone();
    let c = t.compress_leaves(&mut w, &k3, 1000).unwrap();
    assert!(c.after < c.before);
    let before = leaves(&t, &w);
    let at = before.iter().position(|(id, _)| *id == middle).unwrap();
    assert!(
        before[at - 1].1 && !before[at].1 && before[at + 1].1,
        "{before:?}"
    );
    // Empty the middle leaf.
    for (k, _) in leaf_entries(&w, middle) {
        assert!(t.delete(&mut w, &k).unwrap().is_some());
        m.remove(&k);
    }
    let after = leaves(&t, &w);
    assert_eq!(after.len(), before.len() - 1);
    assert!(!after.iter().any(|(id, _)| *id == middle));
    assert!(after[at - 1].1, "the neighbour was rebuilt compressed");
    t.check(&w).unwrap();
    assert_eq!(all(&t, &w), model(&m));
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_primary_trees_locator_follows_rows_into_and_out_of_compressed_leaves() {
    let db = open(&scratch("primary"));
    let mut w = Writer::new(&db.cache, 1);
    crossdb_access::anchor::create(&mut w).unwrap();
    let (t, mut m) = filled(&mut w, LeafKind::Primary, 3000);
    let keys: Vec<_> = m.keys().cloned().collect();
    compress_all(&t, &mut w, &keys);
    // `check` confirms every row's Locator entry names the leaf that holds it.
    t.check(&w).unwrap();
    for (k, v) in m.iter().step_by(23) {
        let uid = u64::from_le_bytes(v[..8].try_into().unwrap());
        assert_eq!(t.get_by_uid(&w, uid).unwrap(), Some((k.clone(), v.clone())));
    }
    // New rows land in compressed leaves as deltas, then expand them.
    for n in 0..2000u32 {
        let (k, v) = (key(n * 3 + 1), value(100_000 + u64::from(n)));
        t.insert(&mut w, &k, &v).unwrap();
        m.insert(k, v);
        if n % 400 == 0 {
            t.check(&w).unwrap();
        }
    }
    t.check(&w).unwrap();
    assert_eq!(
        t.get_by_uid(&w, 100_000 + 1234).unwrap(),
        Some((key(1234 * 3 + 1), value(100_000 + 1234)))
    );
    assert_eq!(all(&t, &w), model(&m));
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_rollback_undoes_deltas_compression_and_expansion() {
    let db = open(&scratch("rollback"));
    db.cache.begin_private(1).unwrap();
    let mut w = Writer::new(&db.cache, 1);
    let (t, m) = filled(&mut w, LeafKind::Secondary, 3000);
    let keys: Vec<_> = m.keys().cloned().collect();
    compress_all(&t, &mut w, &keys);
    db.cache.commit(1, Durability::Durable).unwrap();
    let r = Writer::new(&db.cache, 9);
    let (pages, shape) = (allocated(&r, 12), t.check(&r).unwrap());
    db.cache.begin_private(2).unwrap();
    let mut w = Writer::new(&db.cache, 2);
    for n in 0..3000u32 {
        t.insert(&mut w, &key(n * 3 + 2), &value(7)).unwrap();
    }
    for n in 0..500u32 {
        t.delete(&mut w, &key(n * 3)).unwrap();
    }
    compress_all(&t, &mut w, &keys);
    db.cache.rollback(2).unwrap();
    let r = Writer::new(&db.cache, 9);
    assert_eq!(all(&t, &r), model(&m));
    assert_eq!(t.check(&r).unwrap(), shape);
    assert_eq!(allocated(&r, 12), pages);
}

#[test]
fn committed_compression_and_deltas_survive_a_crash_and_an_unfinished_writer_does_not() {
    let dir = scratch("crash");
    let (root, want) = {
        let db = open(&dir);
        db.cache.begin_private(1).unwrap();
        let mut w = Writer::new(&db.cache, 1);
        let (t, mut m) = filled(&mut w, LeafKind::Secondary, 3000);
        let keys: Vec<_> = m.keys().cloned().collect();
        compress_all(&t, &mut w, &keys);
        for n in 0..300u32 {
            let k = key(n * 30 + 1);
            t.insert(&mut w, &k, &value(3)).unwrap();
            m.insert(k, value(3));
        }
        db.cache.commit(1, Durability::Durable).unwrap();
        db.cache.begin_private(2).unwrap();
        let mut w = Writer::new(&db.cache, 2);
        for n in 0..2000u32 {
            t.insert(&mut w, &key(n * 3 + 2), &value(4)).unwrap();
        }
        (t.root(), model(&m))
    };
    let db = open(&dir);
    let t = Btree::open(root, LeafKind::Secondary);
    let r = Writer::new(&db.cache, 9);
    assert_eq!(all(&t, &r), want);
    t.check(&r).unwrap();
    assert!(leaves(&t, &r).iter().any(|(_, c)| *c));
}
