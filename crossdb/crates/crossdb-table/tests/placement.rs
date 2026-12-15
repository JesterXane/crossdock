//! Placement groups over a real data directory (DB 18 decisions 55 and 141 to 152): orders, their lines and the
//! lines' notes share one co-access tree; every row goes after its parent's last descendant, lookups by key go
//! through the hidden primary-key index, and the layout survives updates, deletes, rollback, restart and an online
//! index build.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::Pages;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::RecordingSink;
use crossdb_table::{
    ColumnDef, Direction, Index, IndexDef, KeyPart, OnlineOptions, PlacementGroup, PlacementParent,
    Table, TableDef, TableError, TableStore,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-placement-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path) -> Engine {
    let storage = Storage::open(
        dir,
        StorageOptions::new(Mode::Embedded),
        Arc::new(RecordingSink::new()),
    )
    .unwrap();
    let options = EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Engine::open(storage, None, options).unwrap()
}

/// `orders(id INT64 PRIMARY KEY, customer TEXT)`.
fn orders() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("customer", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

/// `lines(order_id INT64, line_no INT64, sku TEXT, PRIMARY KEY (order_id, line_no))`, placed under its order.
fn lines() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("order_id", Type::Int64),
            ColumnDef::new("line_no", Type::Int64),
            ColumnDef::new("sku", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0), KeyPart::asc(1)],
        schema_version: 1,
        node_class: 12,
    }
}

/// `notes(order_id INT64, line_no INT64 NULL, n INT64, text TEXT, PRIMARY KEY (order_id, n))`, placed under its
/// line; a note with no line has no parent.
fn notes() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("order_id", Type::Int64),
            ColumnDef::nullable("line_no", Type::Int64),
            ColumnDef::new("n", Type::Int64),
            ColumnDef::new("text", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0), KeyPart::asc(2)],
        schema_version: 1,
        node_class: 12,
    }
}

/// A non-unique index on `sku`.
fn by_sku() -> IndexDef {
    IndexDef {
        key: vec![KeyPart::asc(2)],
        unique: false,
        include: vec![],
        node_class: 12,
        filter: None,
        path: None,
    }
}

fn int(v: i64) -> Option<Value> {
    Some(Value::Int64(v))
}

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

struct Shop {
    group: PlacementGroup,
    orders: Table,
    lines: Table,
    notes: Table,
}

fn create(engine: &Engine) -> Shop {
    let mut w = engine.begin_write().unwrap();
    let group = PlacementGroup::create(&mut w, 12).unwrap();
    let o = Table::create_placed(&mut w, &group, orders(), vec![], None).unwrap();
    let l = Table::create_placed(
        &mut w,
        &group,
        lines(),
        vec![by_sku()],
        Some(PlacementParent {
            table: o.id(),
            columns: vec![0],
        }),
    )
    .unwrap();
    let n = Table::create_placed(
        &mut w,
        &group,
        notes(),
        vec![],
        Some(PlacementParent {
            table: l.id(),
            columns: vec![0, 1],
        }),
    )
    .unwrap();
    w.commit().unwrap();
    Shop {
        group,
        orders: o,
        lines: l,
        notes: n,
    }
}

/// The group's records in coordinate order, as labels: `O1` for order 1, `L1.2` for its line 2, `N1.5` for its
/// note 5.
fn layout<P: Pages>(shop: &Shop, p: &P) -> Vec<String> {
    let mut out = Vec::new();
    for r in shop
        .group
        .tree()
        .scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
    {
        let r = r.unwrap();
        let t = u64::from(r.table);
        let label = if t == shop.orders.id() {
            let row = shop.orders.get(p, r.uid).unwrap().unwrap();
            format!("O{}", v(&row.values[0]))
        } else if t == shop.lines.id() {
            let row = shop.lines.get(p, r.uid).unwrap().unwrap();
            format!("L{}.{}", v(&row.values[0]), v(&row.values[1]))
        } else {
            let row = shop.notes.get(p, r.uid).unwrap().unwrap();
            format!("N{}.{}", v(&row.values[0]), v(&row.values[2]))
        };
        out.push(label);
    }
    out
}

fn v(x: &Option<Value>) -> i64 {
    match x {
        Some(Value::Int64(v)) => *v,
        _ => panic!("not an INT64"),
    }
}

/// Orders 1 to 3, then lines and notes added in an interleaved order.
fn fill(engine: &Engine, shop: &Shop) {
    let mut w = engine.begin_write().unwrap();
    for o in 1..=3 {
        shop.orders
            .insert(&mut w, &[int(o), text(&format!("customer {o}"))])
            .unwrap();
    }
    for (o, l) in [(1, 1), (2, 1), (1, 2), (3, 1), (2, 2), (1, 3)] {
        shop.lines
            .insert(&mut w, &[int(o), int(l), text(&format!("sku-{l}"))])
            .unwrap();
    }
    // Notes on line 1.1 and 2.1; then another line on order 1 must go after line 1.3, and a note on 1.1 after the
    // first note on 1.1.
    for (o, l, n) in [(1, 1, 10), (2, 1, 20), (1, 1, 11)] {
        shop.notes
            .insert(&mut w, &[int(o), int(l), int(n), text("note")])
            .unwrap();
    }
    shop.lines
        .insert(&mut w, &[int(1), int(4), text("sku-4")])
        .unwrap();
    w.commit().unwrap();
}

const FILLED: &[&str] = &[
    "O1", "L1.1", "N1.10", "N1.11", "L1.2", "L1.3", "L1.4", "O2", "L2.1", "N2.20", "L2.2", "O3",
    "L3.1",
];

#[test]
fn rows_go_after_their_parents_last_descendant() {
    let engine = open(&scratch("layout"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(layout(&shop, &p), FILLED);
    shop.group.tree().tree().check(&p).unwrap();
    assert_eq!(shop.group.members().len(), 3);
}

#[test]
fn rows_are_found_by_uid_and_by_key_and_scanned_in_key_order() {
    let engine = open(&scratch("reads"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let line = shop
        .lines
        .get_by_key(&p, &[int(2), int(1)])
        .unwrap()
        .unwrap();
    assert_eq!(line.values[2], text("sku-1"));
    assert_eq!(shop.lines.get(&p, line.uid).unwrap(), Some(line.clone()));
    // A UID of another table in the same group is not this table's row.
    assert_eq!(shop.orders.get(&p, line.uid).unwrap(), None);
    assert_eq!(shop.lines.get_by_key(&p, &[int(9), int(1)]).unwrap(), None);
    let keys: Vec<(i64, i64)> = shop
        .lines
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .map(|r| {
            let r = r.unwrap();
            (v(&r.values[0]), v(&r.values[1]))
        })
        .collect();
    assert_eq!(
        keys,
        [(1, 1), (1, 2), (1, 3), (1, 4), (2, 1), (2, 2), (3, 1)]
    );
    let order1: Vec<i64> = shop
        .lines
        .scan(
            &p,
            Bound::Included(&[int(1)]),
            Bound::Included(&[int(1)]),
            Direction::Backward,
        )
        .unwrap()
        .map(|r| v(&r.unwrap().values[1]))
        .collect();
    assert_eq!(order1, [4, 3, 2, 1]);
    let sku1 = shop
        .lines
        .index(0)
        .unwrap()
        .get(&p, &[text("sku-1")])
        .unwrap();
    assert_eq!(sku1.len(), 3);
    assert!(shop.lines.primary_index().is_some());
    assert_eq!(shop.lines.parent().unwrap().table, shop.orders.id());
}

#[test]
fn a_hint_overrides_the_parent_and_a_missing_parent_appends() {
    let engine = open(&scratch("hint"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let mut w = engine.begin_write().unwrap();
    let o3 = {
        let p = w.pages();
        shop.orders.get_by_key(&p, &[int(3)]).unwrap().unwrap().uid
    };
    // Line 2.3 goes after order 3's family because of the hint, not after order 2's.
    shop.lines
        .insert_near(&mut w, &[int(2), int(3), text("sku-3")], o3)
        .unwrap();
    // A line of an order that does not exist, and a note with no line, are appended.
    shop.lines
        .insert(&mut w, &[int(9), int(1), text("sku-1")])
        .unwrap();
    shop.notes
        .insert(&mut w, &[int(1), None, int(12), text("order note")])
        .unwrap();
    // A hint that names no record appends too.
    shop.orders
        .insert_near(&mut w, &[int(5), text("x")], 999_999)
        .unwrap();
    let p = w.pages();
    let mut want: Vec<&str> = FILLED.to_vec();
    want.extend(["L2.3", "L9.1", "N1.12", "O5"]);
    assert_eq!(layout(&shop, &p), want);
}

#[test]
fn updates_and_deletes_keep_the_layout_and_the_indexes() {
    let engine = open(&scratch("writes"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let mut w = engine.begin_write().unwrap();
    let (l12, l22) = {
        let p = w.pages();
        (
            shop.lines
                .get_by_key(&p, &[int(1), int(2)])
                .unwrap()
                .unwrap()
                .uid,
            shop.lines
                .get_by_key(&p, &[int(2), int(2)])
                .unwrap()
                .unwrap()
                .uid,
        )
    };
    // A new SKU, then a new primary key: the row keeps its UID and its place.
    assert!(
        shop.lines
            .update(&mut w, l12, &[int(1), int(2), text("sku-9")])
            .unwrap()
    );
    assert!(
        shop.lines
            .update(&mut w, l12, &[int(1), int(20), text("sku-9")])
            .unwrap()
    );
    // A primary key that repeats another row's is refused.
    let e = shop
        .lines
        .update(&mut w, l12, &[int(1), int(3), text("sku-9")])
        .unwrap_err();
    assert!(matches!(e, TableError::Unique { index: None }));
    let e = shop
        .lines
        .insert(&mut w, &[int(1), int(1), text("again")])
        .unwrap_err();
    assert!(matches!(e, TableError::Unique { index: None }));
    assert!(shop.lines.delete(&mut w, l22).unwrap());
    assert!(!shop.lines.delete(&mut w, l22).unwrap());
    assert!(
        !shop.orders.delete(&mut w, l12).unwrap(),
        "another table's UID"
    );
    let p = w.pages();
    let want: Vec<String> = FILLED
        .iter()
        .filter(|l| **l != "L2.2")
        .map(|l| {
            if *l == "L1.2" {
                "L1.20".into()
            } else {
                l.to_string()
            }
        })
        .collect();
    assert_eq!(layout(&shop, &p), want);
    let row = shop.lines.get(&p, l12).unwrap().unwrap();
    assert_eq!(row.values[1], int(20));
    assert_eq!(shop.lines.get_by_key(&p, &[int(1), int(2)]).unwrap(), None);
    assert_eq!(
        shop.lines.get_by_key(&p, &[int(1), int(20)]).unwrap(),
        Some(row)
    );
    let sku = shop.lines.index(0).unwrap();
    assert_eq!(sku.get(&p, &[text("sku-9")]).unwrap().len(), 1);
    assert_eq!(sku.get(&p, &[text("sku-2")]).unwrap().len(), 0);
    shop.group.tree().tree().check(&p).unwrap();
}

#[test]
fn a_rolled_back_writer_leaves_the_group_as_it_was() {
    let engine = open(&scratch("rollback"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let mut w = engine.begin_write().unwrap();
    for l in 5..400 {
        shop.lines
            .insert(&mut w, &[int(1), int(l), text("bulk")])
            .unwrap();
    }
    w.rollback().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(layout(&shop, &p), FILLED);
}

#[test]
fn many_children_of_one_parent_relabel_and_stay_in_insert_order() {
    let engine = open(&scratch("many"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let mut w = engine.begin_write().unwrap();
    // Every line of order 1 goes between L1.4 and O2, so the gap there runs out and is relabeled.
    for l in 5..=120 {
        shop.lines
            .insert(&mut w, &[int(1), int(l), text("more")])
            .unwrap();
    }
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let mut want: Vec<String> = FILLED[..7].iter().map(|s| s.to_string()).collect();
    want.extend((5..=120).map(|l| format!("L1.{l}")));
    want.extend(FILLED[7..].iter().map(|s| s.to_string()));
    assert_eq!(layout(&shop, &p), want);
    shop.group.tree().tree().check(&p).unwrap();
}

#[test]
fn a_group_reopens_after_a_restart() {
    let dir = scratch("restart");
    let (gid, ids) = {
        let engine = open(&dir);
        let shop = create(&engine);
        fill(&engine, &shop);
        (
            shop.group.id(),
            (
                shop.orders.id(),
                shop.lines.id(),
                shop.notes.id(),
                shop.lines.index(0).unwrap().id(),
            ),
        )
    };
    let engine = open(&dir);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let group = PlacementGroup::open(&p, gid).unwrap();
    let o = Table::open_placed(&p, &group, ids.0, orders(), None, vec![]).unwrap();
    let l = Table::open_placed(
        &p,
        &group,
        ids.1,
        lines(),
        Some(PlacementParent {
            table: ids.0,
            columns: vec![0],
        }),
        vec![(ids.3, by_sku())],
    )
    .unwrap();
    let n = Table::open_placed(
        &p,
        &group,
        ids.2,
        notes(),
        Some(PlacementParent {
            table: ids.1,
            columns: vec![0, 1],
        }),
        vec![],
    )
    .unwrap();
    let shop = Shop {
        group,
        orders: o,
        lines: l,
        notes: n,
    };
    assert_eq!(layout(&shop, &p), FILLED);
    drop(r);
    // Placement still works after the restart.
    let mut w = engine.begin_write().unwrap();
    shop.notes
        .insert(&mut w, &[int(3), int(1), int(30), text("late")])
        .unwrap();
    let p = w.pages();
    let mut want: Vec<&str> = FILLED.to_vec();
    want.push("N3.30");
    assert_eq!(layout(&shop, &p), want);
}

#[test]
fn a_parent_must_be_a_member_with_matching_key_types() {
    let engine = open(&scratch("refuse"));
    let shop = create(&engine);
    let mut w = engine.begin_write().unwrap();
    let other = PlacementGroup::create(&mut w, 12).unwrap();
    let e = Table::create_placed(
        &mut w,
        &other,
        lines(),
        vec![],
        Some(PlacementParent {
            table: shop.orders.id(),
            columns: vec![0],
        }),
    )
    .unwrap_err();
    assert!(
        e.to_string().contains("not a table of placement group"),
        "{e}"
    );
    let e = Table::create_placed(
        &mut w,
        &shop.group,
        lines(),
        vec![],
        Some(PlacementParent {
            table: shop.orders.id(),
            columns: vec![2],
        }),
    )
    .unwrap_err();
    assert!(e.to_string().contains("parent's key column"), "{e}");
    let e = Table::create_placed(
        &mut w,
        &shop.group,
        lines(),
        vec![],
        Some(PlacementParent {
            table: shop.orders.id(),
            columns: vec![0, 1],
        }),
    )
    .unwrap_err();
    assert!(e.to_string().contains("columns are named"), "{e}");
    let plain = Table::create(&mut w, orders(), vec![]).unwrap();
    assert!(plain.insert_near(&mut w, &[int(1), text("x")], 1).is_err());
    assert!(plain.group().is_none());
}

#[test]
fn an_online_index_build_on_a_placed_table_matches_an_offline_one() {
    let engine = open(&scratch("online"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let mut lines = shop.lines.clone();
    let i = lines
        .add_index_online(
            &engine,
            IndexDef {
                key: vec![KeyPart::asc(2)],
                unique: false,
                include: vec![1],
                node_class: 12,
                filter: None,
                path: None,
            },
            OnlineOptions::default(),
        )
        .unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let got: Vec<_> = lines
        .index(i)
        .unwrap()
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .map(|e| e.unwrap().include)
        .collect();
    // Seven lines; sku-1 is on three of them.
    assert_eq!(got.len(), 7);
    assert_eq!(got.iter().filter(|inc| inc[0] == int(1)).count(), 3);
}

#[test]
fn the_tracker_counts_leaf_pairs_and_drift_from_sampled_reads_only() {
    use crossdb_table::{Tracker, TrackerOptions};
    let engine = open(&scratch("tracker"));
    let shop = create(&engine);
    fill(&engine, &shop);
    // Spread order 3's family away from order 1's: many lines on order 2 between them.
    let mut w = engine.begin_write().unwrap();
    for l in 3..=400 {
        shop.lines
            .insert(&mut w, &[int(2), int(l), text("filler")])
            .unwrap();
    }
    w.commit().unwrap();
    let tracker = Arc::new(Tracker::new(TrackerOptions {
        sample_every: 1,
        capacity: 64,
        age_every: 0,
    }));
    engine.set_trace_sink(Some(tracker.clone()));
    // A write transaction's own reads (uniqueness checks, the placement walk) are not noted.
    let mut w = engine.begin_write().unwrap();
    shop.lines
        .insert(&mut w, &[int(1), int(5), text("sku-5")])
        .unwrap();
    w.commit().unwrap();
    assert_eq!(tracker.sampled(), 1);
    assert!(tracker.pairs().is_empty() && tracker.records().is_empty());
    // Each read reads order 1, then order 3: two leaves far apart.
    let (o1, o3) = {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        (
            shop.orders.get_by_key(&p, &[int(1)]).unwrap().unwrap().uid,
            shop.orders.get_by_key(&p, &[int(3)]).unwrap().unwrap().uid,
        )
    };
    for _ in 0..10 {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        shop.orders.get(&p, o1).unwrap().unwrap();
        shop.orders.get(&p, o3).unwrap().unwrap();
    }
    assert_eq!(tracker.sampled(), 12);
    let top = tracker.pairs()[0];
    assert!(top.count >= 10, "{top:?}");
    assert_eq!(tracker.drift(o1), 1.0);
    assert_eq!(tracker.drift(o3), 1.0);
    engine.set_trace_sink(None);
    let r = engine.begin_read();
    shop.orders.get(&r.pages().unwrap(), o1).unwrap();
    drop(r);
    assert_eq!(tracker.sampled(), 12);
}

/// Each record's leaf, by UID.
fn leaves<P: Pages>(shop: &Shop, p: &P) -> std::collections::BTreeMap<u64, crossdb_page::PageId> {
    shop.group
        .tree()
        .region(p, 0, usize::MAX)
        .unwrap()
        .into_iter()
        .flat_map(|(id, rs)| rs.into_iter().map(move |r| (r.uid, id)))
        .collect()
}

#[test]
fn a_replaced_region_brings_records_read_together_into_one_leaf() {
    use crossdb_table::{PlaceOptions, Tracker, TrackerOptions};
    let engine = open(&scratch("replace"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let mut w = engine.begin_write().unwrap();
    for l in 3..=400 {
        shop.lines
            .insert(&mut w, &[int(2), int(l), text("filler")])
            .unwrap();
    }
    w.commit().unwrap();
    let (o1, o3, before, labels) = {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        let o1 = shop.orders.get_by_key(&p, &[int(1)]).unwrap().unwrap().uid;
        let o3 = shop.orders.get_by_key(&p, &[int(3)]).unwrap().unwrap().uid;
        let mut labels = layout(&shop, &p);
        labels.sort();
        (o1, o3, leaves(&shop, &p), labels)
    };
    assert_ne!(
        before[&o1], before[&o3],
        "orders 1 and 3 start in different leaves"
    );
    let tracker = Arc::new(Tracker::new(TrackerOptions {
        sample_every: 1,
        capacity: 64,
        age_every: 0,
    }));
    engine.set_trace_sink(Some(tracker.clone()));
    for _ in 0..10 {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        shop.orders.get(&p, o1).unwrap().unwrap();
        shop.orders.get(&p, o3).unwrap().unwrap();
    }
    engine.set_trace_sink(None);
    let options = PlaceOptions {
        seed: 7,
        ..PlaceOptions::default()
    };
    let done = shop
        .group
        .replace_region(&engine, Some(&tracker), 0, options)
        .unwrap();
    assert_eq!(
        done.leaves,
        before
            .values()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );
    assert_eq!(done.records.len(), labels.len());
    assert_eq!(done.next, None);
    assert!(done.pair_edges >= 1 && done.parent_edges >= labels.len() - 3);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    shop.group.tree().tree().check(&p).unwrap();
    let after = leaves(&shop, &p);
    assert_eq!(after[&o1], after[&o3], "orders 1 and 3 now share a leaf");
    // Every row is still there, found by UID, by key and through the secondary index.
    let mut now = layout(&shop, &p);
    now.sort();
    assert_eq!(now, labels);
    for o in 1..=3 {
        assert!(shop.orders.get_by_key(&p, &[int(o)]).unwrap().is_some());
    }
    for l in 1..=400 {
        let row = shop.lines.get_by_key(&p, &[int(2), int(l)]).unwrap();
        assert!(row.is_some(), "line 2.{l}");
    }
    let sku = shop.lines.index(0).unwrap();
    assert_eq!(sku.get(&p, &[text("filler")]).unwrap().len(), 398);
    // Without a tracker only the parent links count, and a second pass keeps every row.
    drop(r);
    let again = shop
        .group
        .replace_region(&engine, None, 0, options)
        .unwrap();
    assert_eq!(
        (again.records.len(), again.pair_edges),
        (done.records.len(), 0)
    );
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    shop.group.tree().tree().check(&p).unwrap();
    let mut now = layout(&shop, &p);
    now.sort();
    assert_eq!(now, labels);
    // A region capped at two leaves stops there and says where the next one starts.
    drop(r);
    let capped = PlaceOptions {
        max_leaves: 2,
        ..options
    };
    let first = shop.group.replace_region(&engine, None, 0, capped).unwrap();
    assert_eq!(first.leaves, 2);
    let next = first.next.expect("more leaves follow");
    assert!(next > first.records.last().unwrap().coordinate);
    let second = shop
        .group
        .replace_region(&engine, None, next, capped)
        .unwrap();
    assert!(second.records.iter().all(|r| r.coordinate >= next));
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    shop.group.tree().tree().check(&p).unwrap();
    let mut now = layout(&shop, &p);
    now.sort();
    assert_eq!(now, labels);
}

#[test]
fn forecasts_follow_committed_writes_and_sampled_reads() {
    use crossdb_table::{ForecastOptions, Forecaster, Tracker, TrackerOptions};
    let engine = open(&scratch("forecast"));
    let shop = create(&engine);
    fill(&engine, &shop);
    let forecaster = Arc::new(Forecaster::new(ForecastOptions {
        period_commits: 10,
        ..ForecastOptions::default()
    }));
    engine.set_write_sink(Some(forecaster.clone()));
    let tracker = Arc::new(Tracker::with_forecaster(
        TrackerOptions {
            sample_every: 1,
            capacity: 64,
            age_every: 0,
        },
        forecaster.clone(),
    ));
    engine.set_trace_sink(Some(tracker));
    // 30 commits of 5 lines each on order 3, the group's last family: 3 periods.
    let mut l = 2;
    for _ in 0..30 {
        let mut w = engine.begin_write().unwrap();
        for _ in 0..5 {
            shop.lines
                .insert(&mut w, &[int(3), int(l), text("sku")])
                .unwrap();
            l += 1;
        }
        w.commit().unwrap();
    }
    assert_eq!(forecaster.periods(), 3);
    // Rolled-back writers are not commits, and their writes are not counted.
    for _ in 0..15 {
        let mut w = engine.begin_write().unwrap();
        shop.lines
            .insert(&mut w, &[int(3), int(10_000 + l), text("gone")])
            .unwrap();
        l += 1;
        w.rollback().unwrap();
    }
    assert_eq!(forecaster.periods(), 3);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let last = shop.group.tree().last(&p).unwrap().unwrap();
    let leaf = shop.group.tree().region(&p, last, 1).unwrap()[0].0;
    let f = forecaster
        .leaf(leaf)
        .expect("the group's last leaf is written every period");
    assert!(
        f.inserts.forecast() > 0.0 && f.net_bytes.forecast() > 0.0,
        "{f:?}"
    );
    let to_full = forecaster
        .periods_to_full(&p, leaf)
        .unwrap()
        .expect("it grows");
    assert!(to_full > 0.0);
    // Sampled reads count: order 1's leaf is read, then a period ends.
    let o1 = shop.orders.get_by_key(&p, &[int(1)]).unwrap().unwrap().uid;
    drop(r);
    for _ in 0..5 {
        let r = engine.begin_read();
        shop.orders.get(&r.pages().unwrap(), o1).unwrap().unwrap();
    }
    for _ in 0..10 {
        engine.begin_write().unwrap().commit().unwrap();
    }
    assert_eq!(forecaster.periods(), 4);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let c1 = crossdb_access::Locator::get(&p, o1).unwrap().unwrap();
    let leaf1 = shop.group.tree().region(&p, c1, 1).unwrap()[0].0;
    assert!(
        forecaster
            .leaf(leaf1)
            .expect("read leaves are forecast")
            .reads
            .forecast()
            > 0.0
    );
    engine.set_write_sink(None);
    engine.set_trace_sink(None);
}
