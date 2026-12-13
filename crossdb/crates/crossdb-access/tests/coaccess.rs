//! Co-access trees (DB 18 decisions 32, 35 and 141 to 149) over a real data directory: coordinates for appends and
//! for records placed after others, relabeling when a gap is used up, the in-place rekey that keeps records in their
//! leaves and splits a node that no longer fits, the Locator, rollback and crash recovery.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::coaccess::{MAX_COORDINATE, STRIDE};
use crossdb_access::{Btree, CoAccessTree, Direction, Locator, Pages, Record, Writer};
use crossdb_buffer::{BufferOptions, BufferPool};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::{BtreePage, LeafKind, LogFlush, PageId, PageStore};
use crossdb_recovery::{PageCache, recover};
use crossdb_sys::events::RecordingSink;
use crossdb_wal::format::MIN_SEGMENT_SIZE;
use crossdb_wal::{Durability, Wal, WalOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-coaccess-{name}-{}-{}",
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

fn body(uid: u64) -> Vec<u8> {
    format!("row {uid:06} of the co-access test").into_bytes()
}

fn records<P: Pages>(t: &CoAccessTree, p: &P) -> Vec<Record> {
    t.scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Checks the tree's shape, that its records are `order`'s UIDs in that order with their bodies, and that every
/// record's Locator entry is its coordinate.
fn verify<P: Pages>(t: &CoAccessTree, p: &P, order: &[u64], bodies: &BTreeMap<u64, Vec<u8>>) {
    t.tree().check(p).unwrap();
    let got = records(t, p);
    assert_eq!(got.iter().map(|r| r.uid).collect::<Vec<_>>(), order);
    for r in &got {
        assert_eq!(r.table, 7);
        assert_eq!(&r.body, &bodies[&r.uid]);
        assert_eq!(Locator::get(p, r.uid).unwrap(), Some(r.coordinate));
        assert_eq!(t.get(p, r.uid).unwrap().as_ref(), Some(r));
    }
}

/// Each record's UID and the leaf that holds it.
fn leaf_of<P: Pages>(t: &Btree, p: &P) -> BTreeMap<u64, PageId> {
    let mut out = BTreeMap::new();
    for (id, _) in t.leaf_lsns(p).unwrap() {
        let bytes = p.page(id).unwrap().unwrap();
        for (_, v) in BtreePage::trusted(&bytes[..]).leaf_entries() {
            out.insert(u64::from_le_bytes(v[8..16].try_into().unwrap()), id);
        }
    }
    out
}

fn setup(w: &mut Writer<'_>) -> CoAccessTree {
    crossdb_access::anchor::create(w).unwrap();
    CoAccessTree::create(w, 12).unwrap()
}

#[test]
fn appends_use_the_stride_and_children_take_the_midpoint() {
    let db = open(&scratch("coords"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let a = t.insert_after(&mut w, None, 7, 1, &body(1)).unwrap();
    let b = t.insert_after(&mut w, None, 7, 2, &body(2)).unwrap();
    assert_eq!((a.coordinate, b.coordinate), (STRIDE, 2 * STRIDE));
    let c = t
        .insert_after(&mut w, Some(a.coordinate), 7, 3, &body(3))
        .unwrap();
    assert_eq!(c.coordinate, STRIDE + STRIDE / 2);
    // After the last record, a child also goes a stride on.
    let d = t
        .insert_after(&mut w, Some(b.coordinate), 7, 4, &body(4))
        .unwrap();
    assert_eq!(d.coordinate, 3 * STRIDE);
    assert_eq!(c.relabeled + d.relabeled, 0);
    let bodies: BTreeMap<u64, Vec<u8>> = (1..=4).map(|u| (u, body(u))).collect();
    verify(&t, &w, &[1, 3, 2, 4], &bodies);
    // `after` must name a record.
    assert!(t.insert_after(&mut w, Some(5), 7, 5, &body(5)).is_err());
    // Near the end of the space, a child halves the gap to u64::MAX, then relabels.
    let top = MAX_COORDINATE - 3;
    let mut v = 7u32.to_le_bytes().to_vec();
    v.extend([0; 4]);
    v.extend(5u64.to_le_bytes());
    v.extend(body(5));
    t.tree().insert(&mut w, &top.to_be_bytes(), &v).unwrap();
    Locator::set(&mut w, 5, top).unwrap();
    let f = t.insert_after(&mut w, Some(top), 7, 6, &body(6)).unwrap();
    assert_eq!((f.coordinate, f.relabeled), (top + 2, 0));
    let g = t
        .insert_after(&mut w, Some(top + 2), 7, 7, &body(7))
        .unwrap();
    assert_eq!((g.coordinate, g.relabeled), (top + 3, 0));
    assert_eq!(g.coordinate, MAX_COORDINATE);
    let h = t
        .insert_after(&mut w, Some(MAX_COORDINATE), 7, 8, &body(8))
        .unwrap();
    assert!(h.relabeled > 0 && h.coordinate <= MAX_COORDINATE);
    let bodies: BTreeMap<u64, Vec<u8>> = (1..=8).map(|u| (u, body(u))).collect();
    verify(&t, &w, &[1, 3, 2, 4, 5, 6, 7, 8], &bodies);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn inserting_after_one_record_again_and_again_relabels_and_keeps_the_order() {
    let db = open(&scratch("relabel"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let mut order = Vec::new();
    let mut bodies = BTreeMap::new();
    for uid in 1..=200u64 {
        t.insert_after(&mut w, None, 7, uid, &body(uid)).unwrap();
        order.push(uid);
        bodies.insert(uid, body(uid));
    }
    // Each new record goes right after record 50, so the gap after it halves every time.
    let mut relabels = 0;
    for uid in 201..=1200u64 {
        let c = Locator::get(&w, 50).unwrap().unwrap();
        let placed = t.insert_after(&mut w, Some(c), 7, uid, &body(uid)).unwrap();
        if placed.relabeled > 0 {
            relabels += 1;
        }
        let at = order.iter().position(|&u| u == 50).unwrap();
        order.insert(at + 1, uid);
        bodies.insert(uid, body(uid));
    }
    assert!(relabels > 0, "1,000 halvings of a 2^31 gap must relabel");
    verify(&t, &w, &order, &bodies);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_rekey_that_fits_keeps_every_record_in_its_leaf() {
    let db = open(&scratch("leaves"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    for uid in 1..=3000u64 {
        t.insert_after(&mut w, None, 7, uid, &body(uid)).unwrap();
    }
    let before = leaf_of(&t.tree(), &w);
    assert!(
        before
            .values()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            > 10
    );
    // Shift the middle third up by one: every key changes, no key's prefix does.
    let all = records(&t, &w);
    let (lo, hi) = (all[1000].coordinate, all[2000].coordinate);
    let keys: Vec<_> = all[1000..2000]
        .iter()
        .map(|r| {
            (
                r.coordinate.to_be_bytes().to_vec(),
                (r.coordinate + 1).to_be_bytes().to_vec(),
            )
        })
        .collect();
    t.tree()
        .rekey(&mut w, &lo.to_be_bytes(), Some(&hi.to_be_bytes()), &keys)
        .unwrap();
    t.tree().check(&w).unwrap();
    assert_eq!(leaf_of(&t.tree(), &w), before);
    let after = records(&t, &w);
    for (i, (a, b)) in all.iter().zip(&after).enumerate() {
        assert_eq!(a.uid, b.uid);
        let shift = u64::from((1000..2000).contains(&i));
        assert_eq!(b.coordinate, a.coordinate + shift);
    }
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_rekey_that_lengthens_keys_splits_the_nodes_that_overflow() {
    // A key of up to 8 bytes takes 8 bytes in a node whatever prefix it shares, so co-access keys never grow; a
    // secondary index's longer keys do. These 40-byte keys share 38 bytes, so each node stores 2-byte suffixes
    // (8 bytes padded); spread out, they share none and each takes 40. The even keys go in first, in order; the odd
    // ones then fill each leaf between fences that share the prefix, so the leaves fill by their stored size and the
    // longer keys do not fit.
    let db = open(&scratch("split"));
    let mut w = Writer::new(&db.cache, 1);
    let n = 3000u64;
    let old = |i: u64| {
        let mut k = vec![b'g'; 32];
        k.extend(i.to_be_bytes());
        k
    };
    let new = |i: u64| {
        let mut k = (i * (u64::MAX / n)).to_be_bytes().to_vec();
        k.extend([b's'; 32]);
        k
    };
    let value = |i: u64| i.to_le_bytes().to_vec();
    let t = Btree::create(&mut w, 12, LeafKind::Secondary).unwrap();
    for i in (0..n).step_by(2).chain((1..n).step_by(2)) {
        t.insert(&mut w, &old(i), &value(i)).unwrap();
    }
    let leaves = t.check(&w).unwrap().leaves;
    let keys: Vec<_> = (0..n).map(|i| (old(i), new(i))).collect();
    t.rekey(&mut w, &[], None, &keys).unwrap();
    let shape = t.check(&w).unwrap();
    assert_eq!(shape.entries, n);
    assert!(
        shape.leaves > leaves,
        "{} leaves became {}",
        leaves,
        shape.leaves
    );
    let got: Vec<_> = t
        .scan(&w, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let want: Vec<_> = (0..n).map(|i| (new(i), value(i))).collect();
    assert_eq!(got, want);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_rekey_refuses_keys_that_are_not_the_ranges_or_not_increasing() {
    let db = open(&scratch("refuse"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    for uid in 1..=10u64 {
        t.insert_after(&mut w, None, 7, uid, &body(uid)).unwrap();
    }
    let k = |c: u64| c.to_be_bytes().to_vec();
    let tree = t.tree();
    // Missing a key of the range.
    let e = tree.rekey(
        &mut w,
        &k(0),
        Some(&k(3 * STRIDE)),
        &[(k(STRIDE), k(STRIDE + 1))],
    );
    assert!(e.is_err());
    // New keys out of order.
    let e = tree.rekey(
        &mut w,
        &k(0),
        Some(&k(3 * STRIDE)),
        &[(k(STRIDE), k(5)), (k(2 * STRIDE), k(4))],
    );
    assert!(e.is_err());
    // A new key outside the range.
    let e = tree.rekey(
        &mut w,
        &k(0),
        Some(&k(3 * STRIDE)),
        &[(k(STRIDE), k(5)), (k(2 * STRIDE), k(3 * STRIDE))],
    );
    assert!(e.is_err());
    t.tree().check(&w).unwrap();
}

#[test]
fn random_placements_updates_and_deletes_match_a_reference_order() {
    let db = open(&scratch("random"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut order: Vec<u64> = Vec::new();
    let mut bodies = BTreeMap::new();
    let mut next = 1u64;
    for step in 0..6000 {
        let roll = rng.below(10);
        if order.is_empty() || roll < 2 {
            t.insert_after(&mut w, None, 7, next, &body(next)).unwrap();
            order.push(next);
        } else if roll < 7 {
            // Clustered: half the time after one of the first few records, so gaps run out.
            let at = if rng.below(2) == 0 {
                rng.below(order.len().min(5) as u64) as usize
            } else {
                rng.below(order.len() as u64) as usize
            };
            let c = Locator::get(&w, order[at]).unwrap().unwrap();
            t.insert_after(&mut w, Some(c), 7, next, &body(next))
                .unwrap();
            order.insert(at + 1, next);
        } else if roll < 9 {
            let uid = order[rng.below(order.len() as u64) as usize];
            let b = format!("updated {uid} at step {step}").into_bytes();
            assert!(t.update(&mut w, uid, &b).unwrap());
            bodies.insert(uid, b);
            continue;
        } else {
            let at = rng.below(order.len() as u64) as usize;
            let uid = order.remove(at);
            let r = t.delete(&mut w, uid).unwrap().unwrap();
            assert_eq!(r.uid, uid);
            bodies.remove(&uid);
            assert_eq!(Locator::get(&w, uid).unwrap(), None);
            assert_eq!(t.get(&w, uid).unwrap(), None);
            continue;
        }
        bodies.insert(next, body(next));
        next += 1;
    }
    verify(&t, &w, &order, &bodies);
    assert!(!t.update(&mut w, next + 5, b"x").unwrap());
    assert_eq!(t.delete(&mut w, next + 5).unwrap(), None);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_rolled_back_relabel_leaves_the_tree_and_the_locator_as_they_were() {
    let db = open(&scratch("rollback"));
    db.cache.begin_private(1).unwrap();
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let mut order = Vec::new();
    let mut bodies = BTreeMap::new();
    for uid in 1..=500u64 {
        t.insert_after(&mut w, None, 7, uid, &body(uid)).unwrap();
        order.push(uid);
        bodies.insert(uid, body(uid));
    }
    db.cache.commit(1, Durability::Durable).unwrap();
    let before = records(&t, &Writer::new(&db.cache, 9));
    db.cache.begin_private(2).unwrap();
    let mut w = Writer::new(&db.cache, 2);
    let mut relabels = 0;
    for uid in 501..=700u64 {
        let c = Locator::get(&w, 10).unwrap().unwrap();
        relabels += t
            .insert_after(&mut w, Some(c), 7, uid, &body(uid))
            .unwrap()
            .relabeled;
    }
    assert!(relabels > 0);
    db.cache.rollback(2).unwrap();
    let r = Writer::new(&db.cache, 9);
    assert_eq!(records(&t, &r), before);
    verify(&t, &r, &order, &bodies);
    for uid in 501..=700u64 {
        assert_eq!(Locator::get(&r, uid).unwrap(), None);
    }
}

#[test]
fn committed_relabels_survive_a_crash_and_an_unfinished_writer_does_not() {
    let dir = scratch("crash");
    let (root, order, bodies) = {
        let db = open(&dir);
        db.cache.begin_private(1).unwrap();
        let mut w = Writer::new(&db.cache, 1);
        let t = setup(&mut w);
        let mut order = Vec::new();
        let mut bodies = BTreeMap::new();
        for uid in 1..=300u64 {
            t.insert_after(&mut w, None, 7, uid, &body(uid)).unwrap();
            order.push(uid);
            bodies.insert(uid, body(uid));
        }
        for uid in 301..=500u64 {
            let c = Locator::get(&w, 3).unwrap().unwrap();
            t.insert_after(&mut w, Some(c), 7, uid, &body(uid)).unwrap();
            let at = order.iter().position(|&u| u == 3).unwrap();
            order.insert(at + 1, uid);
            bodies.insert(uid, body(uid));
        }
        db.cache.commit(1, Durability::Durable).unwrap();
        db.cache.begin_private(2).unwrap();
        let mut w = Writer::new(&db.cache, 2);
        for uid in 501..=700u64 {
            let c = Locator::get(&w, 100).unwrap().unwrap();
            t.insert_after(&mut w, Some(c), 7, uid, &body(uid)).unwrap();
        }
        (t.tree().root(), order, bodies)
    };
    let db = open(&dir);
    let t = CoAccessTree::open(Btree::open(root, LeafKind::CoAccess)).unwrap();
    let r = Writer::new(&db.cache, 9);
    verify(&t, &r, &order, &bodies);
}

/// `n` appended records, in UID order.
fn appended(w: &mut Writer<'_>, t: &CoAccessTree, n: u64) -> (Vec<u64>, BTreeMap<u64, Vec<u8>>) {
    let mut order = Vec::new();
    let mut bodies = BTreeMap::new();
    for uid in 1..=n {
        t.insert_after(w, None, 7, uid, &body(uid)).unwrap();
        order.push(uid);
        bodies.insert(uid, body(uid));
    }
    (order, bodies)
}

#[test]
fn a_region_is_a_run_of_leaves_from_the_one_that_holds_its_start() {
    let db = open(&scratch("region"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let (order, _) = appended(&mut w, &t, 1000);
    let leaves = leaf_of(&t.tree(), &w);
    let all = t.region(&w, 0, usize::MAX).unwrap();
    assert!(all.len() > 4, "1,000 records fill several 4 KiB leaves");
    let flat: Vec<u64> = all
        .iter()
        .flat_map(|(_, rs)| rs.iter().map(|r| r.uid))
        .collect();
    assert_eq!(flat, order);
    for (id, rs) in &all {
        assert!(rs.iter().all(|r| leaves[&r.uid] == *id));
    }
    // From the middle, at most two leaves: the one holding record 500's coordinate, and its right sibling.
    let mid = Locator::get(&w, 500).unwrap().unwrap();
    let two = t.region(&w, mid, 2).unwrap();
    assert_eq!(two.len(), 2);
    assert_eq!(two[0].0, leaves[&500]);
    assert!(two[0].1.iter().any(|r| r.uid == 500));
    assert_eq!(two[1].1[0].uid, two[0].1.last().unwrap().uid + 1);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_rearrange_reorders_a_range_spreads_its_coordinates_and_moves_the_locator() {
    let db = open(&scratch("rearrange"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let (mut order, bodies) = appended(&mut w, &t, 1000);
    let region = t
        .region(&w, Locator::get(&w, 300).unwrap().unwrap(), 3)
        .unwrap();
    let mut held: Vec<Record> = region
        .iter()
        .flat_map(|(_, rs)| rs.iter().cloned())
        .collect();
    let (first, last) = (held[0].coordinate, held.last().unwrap().coordinate);
    let (lo_uid, hi_uid) = (held[0].uid, held.last().unwrap().uid);
    held.reverse();
    let placed = t.rearrange(&mut w, first, last, &held, &[], 90).unwrap();
    // The new coordinates are increasing, strictly between the records outside the range.
    assert!(placed.windows(2).all(|p| p[0].coordinate < p[1].coordinate));
    assert!(placed[0].coordinate > (lo_uid - 1) * STRIDE);
    assert!(placed.last().unwrap().coordinate < (hi_uid + 1) * STRIDE);
    assert_eq!(
        placed.iter().map(|r| r.uid).collect::<Vec<_>>(),
        held.iter().map(|r| r.uid).collect::<Vec<_>>()
    );
    let at = (lo_uid - 1) as usize;
    order[at..hi_uid as usize].reverse();
    verify(&t, &w, &order, &bodies);
    // Rearranging a range again, and with fewer leaves' worth of space, still holds.
    let all: Vec<Record> = records(&t, &w);
    let (f, l) = (all[0].coordinate, all.last().unwrap().coordinate);
    let mut sorted = all.clone();
    sorted.sort_by_key(|r| r.uid);
    t.rearrange(&mut w, f, l, &sorted, &[], 50).unwrap();
    order.sort_unstable();
    verify(&t, &w, &order, &bodies);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_rearrange_refuses_records_that_are_not_exactly_its_ranges() {
    let db = open(&scratch("rearrange-refuse"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let (order, bodies) = appended(&mut w, &t, 50);
    let all = records(&t, &w);
    let (f, l) = (all[10].coordinate, all[19].coordinate);
    // One record missing, one from outside, and one listed twice.
    assert!(t.rearrange(&mut w, f, l, &all[10..19], &[], 90).is_err());
    assert!(t.rearrange(&mut w, f, l, &all[10..21], &[], 90).is_err());
    let mut twice = all[10..20].to_vec();
    twice[0] = all[11].clone();
    assert!(t.rearrange(&mut w, f, l, &twice, &[], 90).is_err());
    assert!(
        t.rearrange(&mut w, f, l, &all[10..20], &[], 5).is_err(),
        "fill below 10%"
    );
    verify(&t, &w, &order, &bodies);
    db.cache.commit(1, Durability::Durable).unwrap();
}

#[test]
fn a_rolled_back_rearrange_leaves_the_tree_and_the_locator_as_they_were() {
    let db = open(&scratch("rearrange-rollback"));
    db.cache.begin_private(1).unwrap();
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let (order, bodies) = appended(&mut w, &t, 600);
    db.cache.commit(1, Durability::Durable).unwrap();
    let before = records(&t, &Writer::new(&db.cache, 9));
    db.cache.begin_private(2).unwrap();
    let mut w = Writer::new(&db.cache, 2);
    let mut all = records(&t, &w);
    let (f, l) = (all[0].coordinate, all.last().unwrap().coordinate);
    all.reverse();
    t.rearrange(&mut w, f, l, &all, &[], 90).unwrap();
    db.cache.rollback(2).unwrap();
    let r = Writer::new(&db.cache, 9);
    assert_eq!(records(&t, &r), before);
    verify(&t, &r, &order, &bodies);
}

#[test]
fn each_break_of_a_rearrange_starts_a_new_leaf() {
    let db = open(&scratch("rearrange-breaks"));
    let mut w = Writer::new(&db.cache, 1);
    let t = setup(&mut w);
    let (order, bodies) = appended(&mut w, &t, 300);
    let all = records(&t, &w);
    let (f, l) = (all[0].coordinate, all.last().unwrap().coordinate);
    // Parts of 7 records: each must start a leaf, whatever the byte packing would have done.
    let breaks: Vec<usize> = (0..all.len()).step_by(7).collect();
    t.rearrange(&mut w, f, l, &all, &breaks, 100).unwrap();
    verify(&t, &w, &order, &bodies);
    let leaves = leaf_of(&t.tree(), &w);
    for &b in &breaks[1..] {
        let (prev, here) = (order[b - 1], order[b]);
        assert_ne!(
            leaves[&prev], leaves[&here],
            "a part starts at record {here}"
        );
    }
    assert!(
        t.rearrange(&mut w, f, l, &all, &[all.len() + 1], 90)
            .is_err()
    );
    db.cache.commit(1, Durability::Durable).unwrap();
}
