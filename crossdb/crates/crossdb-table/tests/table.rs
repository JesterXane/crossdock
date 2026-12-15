//! Tables over a real data directory (DB 18 decisions 56, 83 to 90): rows by UID and by key, range scans, secondary
//! indexes kept in step, unique keys (NULLs count as values), primary key changes that keep the UID, rollback, restart
//! and crash.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_diag::Code;
use crossdb_diag::error::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::RecordingSink;
use crossdb_table::{
    ColumnDef, Direction, Index, IndexDef, KeyPart, Row, RowFilter, Table, TableDef, TableError,
    TableStore,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-table-{name}-{}-{}",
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

/// `people(id INT64 PRIMARY KEY, name TEXT NOT NULL, email TEXT NULL)`.
fn people() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("name", Type::Text),
            ColumnDef::nullable("email", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

/// A non-unique index on `name`, including `id`.
fn by_name() -> IndexDef {
    IndexDef {
        key: vec![KeyPart::asc(1)],
        unique: false,
        include: vec![0],
        node_class: 12,
        filter: None,
        path: None,
    }
}

/// A unique index on `email`.
fn by_email() -> IndexDef {
    IndexDef {
        key: vec![KeyPart::asc(2)],
        unique: true,
        include: vec![],
        node_class: 12,
        filter: None,
        path: None,
    }
}

fn row(id: i64, name: &str, email: Option<&str>) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        Some(Value::Text(name.into())),
        email.map(|e| Value::Text(e.into())),
    ]
}

fn id(v: i64) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(v))]
}

fn text(s: &str) -> Vec<Option<Value>> {
    vec![Some(Value::Text(s.into()))]
}

fn ids(rows: impl Iterator<Item = Result<Row, TableError>>) -> Vec<i64> {
    rows.map(|r| match r.unwrap().values[0] {
        Some(Value::Int64(v)) => v,
        _ => panic!("not an INT64 id"),
    })
    .collect()
}

/// Creates the table with both indexes and inserts ids 1 to `n`, committed. Returns the table.
fn filled(engine: &Engine, n: i64) -> Table {
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, people(), vec![by_name(), by_email()]).unwrap();
    for i in 1..=n {
        let email = format!("p{i}@example.test");
        t.insert(&mut w, &row(i, &format!("name{}", i % 3), Some(&email)))
            .unwrap();
    }
    w.commit().unwrap();
    t
}

/// Checks every tree: shape, fences and the primary rows' Locator entries.
fn check(engine: &Engine, t: &Table) {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    t.tree().check(&p).unwrap();
    for i in t.indexes() {
        i.tree().check(&p).unwrap();
    }
}

#[test]
fn rows_are_found_by_uid_by_key_and_by_range() {
    let dir = scratch("read");
    let engine = open(&dir);
    let t = filled(&engine, 500);
    check(&engine, &t);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let row7 = t.get_by_key(&p, &id(7)).unwrap().unwrap();
    assert_eq!(row7.values, row(7, "name1", Some("p7@example.test")));
    assert_eq!(t.get(&p, row7.uid).unwrap(), Some(row7.clone()));
    assert_eq!(t.get_by_key(&p, &id(501)).unwrap(), None);

    let all = ids(t
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap());
    assert_eq!(all, (1..=500).collect::<Vec<_>>());
    let some = ids(t
        .scan(
            &p,
            Bound::Excluded(&id(10)),
            Bound::Included(&id(15)),
            Direction::Backward,
        )
        .unwrap());
    assert_eq!(some, vec![15, 14, 13, 12, 11]);
    let half_open = ids(t
        .scan(
            &p,
            Bound::Included(&id(498)),
            Bound::Excluded(&id(500)),
            Direction::Forward,
        )
        .unwrap());
    assert_eq!(half_open, vec![498, 499]);
}

#[test]
fn secondary_indexes_find_rows_by_their_columns() {
    let dir = scratch("index");
    let engine = open(&dir);
    let t = filled(&engine, 30);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let name = t.index(0).unwrap();
    let hits = name.get(&p, &text("name2")).unwrap();
    assert_eq!(hits.len(), 10);
    for e in &hits {
        let row = t.get(&p, e.uid).unwrap().unwrap();
        assert_eq!(row.values[1], Some(Value::Text("name2".into())));
        assert_eq!(e.include, vec![row.values[0].clone()]);
    }
    // A non-unique index orders equal keys by UID.
    let uids: Vec<u64> = hits.iter().map(|e| e.uid).collect();
    let mut sorted = uids.clone();
    sorted.sort();
    assert_eq!(uids, sorted);
    let email = t.index(1).unwrap();
    let one = email.get(&p, &text("p12@example.test")).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(
        t.get(&p, one[0].uid).unwrap().unwrap().values[0],
        Some(Value::Int64(12))
    );
    // Entries between two names, both bounds excluded.
    let between = name
        .scan(
            &p,
            Bound::Excluded(&text("name0")),
            Bound::Excluded(&text("name2")),
            Direction::Forward,
        )
        .unwrap()
        .count();
    assert_eq!(between, 10);
}

#[test]
fn unique_keys_are_checked_before_anything_changes() {
    let dir = scratch("unique");
    let engine = open(&dir);
    let t = filled(&engine, 3);
    let mut w = engine.begin_write().unwrap();
    let e = t.insert(&mut w, &row(2, "x", None)).unwrap_err();
    assert_eq!(e.code(), Code::UniqueViolation);
    assert!(matches!(e, TableError::Unique { index: None }));
    let e = t
        .insert(&mut w, &row(9, "x", Some("p3@example.test")))
        .unwrap_err();
    assert!(matches!(e, TableError::Unique { index: Some(1) }));
    // NULLs in a unique index count as values (decision 89): one NULL email, not two.
    t.insert(&mut w, &row(10, "x", None)).unwrap();
    let e = t.insert(&mut w, &row(11, "y", None)).unwrap_err();
    assert!(matches!(e, TableError::Unique { index: Some(1) }));
    let e = t
        .insert(&mut w, &[Some(Value::Int64(12)), None, None])
        .unwrap_err();
    assert_eq!(e.code(), Code::NotNullViolation);
    let e = t.insert(&mut w, &id(13)).unwrap_err();
    assert_eq!(e.code(), Code::InvalidArgument);
    let e = t
        .insert(
            &mut w,
            &[
                Some(Value::Text("1".into())),
                Some(Value::Text("x".into())),
                None,
            ],
        )
        .unwrap_err();
    assert_eq!(e.code(), Code::InvalidArgument);
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let all = ids(t
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap());
    assert_eq!(all, vec![1, 2, 3, 10]);
    assert_eq!(
        t.index(1)
            .unwrap()
            .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
            .unwrap()
            .count(),
        4
    );
    drop(r);
    check(&engine, &t);
}

#[test]
fn an_update_that_changes_the_primary_key_keeps_the_uid() {
    let dir = scratch("update");
    let engine = open(&dir);
    let t = filled(&engine, 200);
    let uid = {
        let r = engine.begin_read();
        t.get_by_key(&r.pages().unwrap(), &id(5))
            .unwrap()
            .unwrap()
            .uid
    };
    let mut w = engine.begin_write().unwrap();
    assert!(
        t.update(&mut w, uid, &row(1000, "moved", Some("p5@example.test")))
            .unwrap()
    );
    // Moving onto a key the table holds is refused.
    let e = t.update(&mut w, uid, &row(6, "moved", None)).unwrap_err();
    assert!(matches!(e, TableError::Unique { index: None }));
    // So is taking another row's unique email.
    let e = t
        .update(&mut w, uid, &row(1000, "moved", Some("p6@example.test")))
        .unwrap_err();
    assert!(matches!(e, TableError::Unique { index: Some(1) }));
    assert!(!t.update(&mut w, 999_999, &row(1, "x", None)).unwrap());
    w.commit().unwrap();

    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(t.get_by_key(&p, &id(5)).unwrap(), None);
    let moved = t.get_by_key(&p, &id(1000)).unwrap().unwrap();
    assert_eq!(moved.uid, uid);
    assert_eq!(
        t.get(&p, uid).unwrap().unwrap().values[0],
        Some(Value::Int64(1000))
    );
    let hits = t.index(0).unwrap().get(&p, &text("moved")).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].uid, uid);
    assert_eq!(hits[0].include, vec![Some(Value::Int64(1000))]);
    assert_eq!(
        t.index(0).unwrap().get(&p, &text("name2")).unwrap().len(),
        66
    );
    drop(r);
    check(&engine, &t);
}

#[test]
fn a_delete_removes_the_row_and_its_index_entries() {
    let dir = scratch("delete");
    let engine = open(&dir);
    let t = filled(&engine, 300);
    let uids: Vec<u64> = {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        t.scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
            .unwrap()
            .map(|r| r.unwrap().uid)
            .collect()
    };
    let mut w = engine.begin_write().unwrap();
    for (n, uid) in uids.iter().enumerate() {
        if n % 2 == 0 {
            assert!(t.delete(&mut w, *uid).unwrap());
        }
    }
    assert!(!t.delete(&mut w, uids[0]).unwrap());
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(t.get(&p, uids[0]).unwrap(), None);
    assert!(t.get(&p, uids[1]).unwrap().is_some());
    let left = ids(t
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap());
    assert_eq!(left, (1..=300).filter(|i| i % 2 == 0).collect::<Vec<_>>());
    for i in t.indexes() {
        assert_eq!(
            i.scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
                .unwrap()
                .count(),
            150
        );
    }
    // The freed email can be taken again.
    drop(r);
    let mut w = engine.begin_write().unwrap();
    t.insert(&mut w, &row(1, "again", Some("p1@example.test")))
        .unwrap();
    w.commit().unwrap();
    check(&engine, &t);
}

#[test]
fn a_rollback_leaves_the_table_as_it_was() {
    let dir = scratch("rollback");
    let engine = open(&dir);
    let t = filled(&engine, 50);
    let mut w = engine.begin_write().unwrap();
    for i in 51..=400 {
        t.insert(&mut w, &row(i, "late", Some(&format!("l{i}"))))
            .unwrap();
    }
    w.rollback().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let all = ids(t
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap());
    assert_eq!(all, (1..=50).collect::<Vec<_>>());
    assert!(
        t.index(0)
            .unwrap()
            .get(&p, &text("late"))
            .unwrap()
            .is_empty()
    );
    drop(r);
    check(&engine, &t);
}

#[test]
fn tables_survive_a_restart_and_a_crash() {
    let dir = scratch("restart");
    let (tid, iids) = {
        let engine = open(&dir);
        let t = filled(&engine, 100);
        engine.close().unwrap();
        (
            t.id(),
            t.indexes().iter().map(|i| i.id()).collect::<Vec<_>>(),
        )
    };
    let reopen = |engine: &Engine| {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        Table::open(
            &p,
            tid,
            people(),
            vec![(iids[0], by_name()), (iids[1], by_email())],
        )
        .unwrap()
    };
    {
        let engine = open(&dir);
        let t = reopen(&engine);
        let mut w = engine.begin_write().unwrap();
        t.insert(&mut w, &row(101, "crash", Some("c@example.test")))
            .unwrap();
        w.commit().unwrap();
        // A crash: the engine is dropped without closing.
        drop(engine);
    }
    let engine = open(&dir);
    let t = reopen(&engine);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(
        t.get_by_key(&p, &id(101)).unwrap().unwrap().values,
        row(101, "crash", Some("c@example.test"))
    );
    assert_eq!(
        t.index(1)
            .unwrap()
            .get(&p, &text("p100@example.test"))
            .unwrap()
            .len(),
        1
    );
    // The wrong object, or none, is refused.
    let e = Table::open(&p, iids[0], people(), vec![]).unwrap_err();
    assert_eq!(e.code(), Code::InvalidArgument);
    let e = Table::open(&p, 9999, people(), vec![]).unwrap_err();
    assert_eq!(e.code(), Code::InvalidArgument);
    drop(r);
    check(&engine, &t);
}

#[test]
fn a_new_index_is_filled_from_the_rows() {
    let dir = scratch("add-index");
    let engine = open(&dir);
    let mut t = filled(&engine, 40);
    let mut w = engine.begin_write().unwrap();
    // A unique index on `name` is refused: names repeat.
    let mut tt = t.clone();
    let e = tt
        .add_index(
            &mut w,
            IndexDef {
                unique: true,
                ..by_name()
            },
        )
        .unwrap_err();
    assert_eq!(e.code(), Code::UniqueViolation);
    w.rollback().unwrap();
    let mut w = engine.begin_write().unwrap();
    let n = t
        .add_index(
            &mut w,
            IndexDef {
                key: vec![KeyPart {
                    descending: true,
                    ..KeyPart::asc(0)
                }],
                unique: true,
                include: vec![1],
                node_class: 13,
                filter: None,
                path: None,
            },
        )
        .unwrap();
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let desc: Vec<Option<Value>> = t
        .index(n)
        .unwrap()
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .map(|e| t.get(&p, e.unwrap().uid).unwrap().unwrap().values[0].clone())
        .collect();
    assert_eq!(
        desc,
        (1..=40)
            .rev()
            .map(|i| Some(Value::Int64(i)))
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_uid_of_another_table_finds_nothing() {
    let dir = scratch("other");
    let engine = open(&dir);
    let a = filled(&engine, 5);
    let mut w = engine.begin_write().unwrap();
    let b = Table::create(&mut w, people(), vec![]).unwrap();
    let uid = b.insert(&mut w, &row(1, "b", None)).unwrap();
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(a.get(&p, uid).unwrap(), None);
    assert_eq!(b.get(&p, uid).unwrap().unwrap().values, row(1, "b", None));
}

#[test]
fn definitions_are_checked() {
    let dir = scratch("defs");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let refused = |w: &mut crossdb_txn::WriteTxn<'_>, def: TableDef, idx: Vec<IndexDef>| {
        let e = Table::create(w, def, idx).unwrap_err();
        assert_eq!(e.code(), Code::InvalidArgument, "{e}");
    };
    refused(
        &mut w,
        TableDef {
            primary_key: vec![],
            ..people()
        },
        vec![],
    );
    refused(
        &mut w,
        TableDef {
            primary_key: vec![KeyPart::asc(2)],
            ..people()
        },
        vec![],
    );
    refused(
        &mut w,
        TableDef {
            primary_key: vec![KeyPart::asc(7)],
            ..people()
        },
        vec![],
    );
    refused(
        &mut w,
        TableDef {
            node_class: 17,
            ..people()
        },
        vec![],
    );
    let mut twice = people();
    twice.columns[1].name = "id".into();
    refused(&mut w, twice, vec![]);
    refused(
        &mut w,
        people(),
        vec![IndexDef {
            key: vec![],
            ..by_name()
        }],
    );
    refused(
        &mut w,
        people(),
        vec![IndexDef {
            include: vec![9],
            ..by_name()
        }],
    );
    let mut json = people();
    json.columns.push(ColumnDef::nullable("doc", Type::Json));
    refused(
        &mut w,
        json,
        vec![IndexDef {
            key: vec![KeyPart::asc(3)],
            ..by_name()
        }],
    );
    w.rollback().unwrap();
}

/// The rows of a snapshot, by id.
fn snapshot_ids(engine: &Engine, r: &crossdb_txn::ReadTxn<'_>, t: &Table) -> Vec<i64> {
    let _ = engine;
    let p = r.pages().unwrap();
    ids(t
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap())
}

#[test]
fn old_snapshots_read_btree_nodes_through_row_undo() {
    let dir = scratch("row-undo");
    let engine = open(&dir);
    let t = filled(&engine, 5);
    let root = t.tree().root();
    let first = engine.begin_read();
    let uid3 = t
        .get_by_key(&first.pages().unwrap(), &id(3))
        .unwrap()
        .unwrap()
        .uid;

    // A small change keeps row undo by key: no page copy of the root leaf (DB 18 decisions 93 and 94).
    let mut w = engine.begin_write().unwrap();
    t.update(&mut w, uid3, &row(3, "renamed", Some("p3@example.test")))
        .unwrap();
    w.commit().unwrap();
    assert_eq!(engine.cache().versions(root), 1);
    assert_eq!(engine.cache().row_undo_commits(root), 1);
    // The primary entry of id 3 has one version: its row before the rename.
    let key3 =
        crossdb_types::key::encode(&[crossdb_types::key::KeyColumn::asc(Type::Int64)], &id(3))
            .unwrap();
    let chain = engine.mvcc().chain(root, &crossdb_txn::Name::Key(key3));
    assert_eq!(chain.len(), 1);
    assert_eq!(&chain[0].1.as_ref().unwrap()[..8], &uid3.to_le_bytes());
    assert!(
        engine.mvcc().stats().versions >= 3,
        "the primary entry and the name index's two keys"
    );

    let second = engine.begin_read();
    let mut w = engine.begin_write().unwrap();
    assert!(t.delete(&mut w, uid3).unwrap());
    t.insert(&mut w, &row(6, "six", None)).unwrap();
    w.commit().unwrap();
    assert_eq!(engine.cache().versions(root), 1);

    {
        let p = first.pages().unwrap();
        assert_eq!(
            t.get(&p, uid3).unwrap().unwrap().values,
            row(3, "name0", Some("p3@example.test"))
        );
        assert_eq!(
            t.index(0).unwrap().get(&p, &text("renamed")).unwrap().len(),
            0
        );
        t.tree().check(&p).unwrap();
    }
    {
        let p = second.pages().unwrap();
        assert_eq!(
            t.get(&p, uid3).unwrap().unwrap().values,
            row(3, "renamed", Some("p3@example.test"))
        );
        assert_eq!(
            t.index(0).unwrap().get(&p, &text("renamed")).unwrap().len(),
            1
        );
    }
    assert_eq!(snapshot_ids(&engine, &first, &t), vec![1, 2, 3, 4, 5]);
    assert_eq!(snapshot_ids(&engine, &second, &t), vec![1, 2, 3, 4, 5]);

    // A split changes the root's shape: that commit keeps a page copy, and the old snapshots still read their rows.
    let mut w = engine.begin_write().unwrap();
    for i in 100..400 {
        t.insert(&mut w, &row(i, "bulk", Some(&format!("b{i}"))))
            .unwrap();
    }
    w.commit().unwrap();
    assert_eq!(engine.cache().versions(root), 2);
    assert_eq!(snapshot_ids(&engine, &first, &t), vec![1, 2, 3, 4, 5]);
    assert_eq!(snapshot_ids(&engine, &second, &t), vec![1, 2, 3, 4, 5]);
    t.tree().check(&first.pages().unwrap()).unwrap();
    let now = engine.begin_read();
    assert_eq!(snapshot_ids(&engine, &now, &t).len(), 5 - 1 + 1 + 300);
    drop(now);
    drop(second);
    drop(first);
    // With no snapshot left, every record is freed.
    assert_eq!(engine.mvcc().stats().versions, 0);
    check(&engine, &t);
}

/// A filter for the tests: rows whose `name` starts with `prefix`; a row named `"boom"` makes it fail with
/// `InvalidArgument`, as an expression evaluation error would.
struct NameStarts {
    prefix: &'static str,
}

impl RowFilter for NameStarts {
    fn matches(&self, row: &[Option<Value>]) -> Result<bool, crossdb_diag::Error> {
        match &row[1] {
            Some(Value::Text(t)) if t == "boom" => Err(crossdb_diag::Error::new(
                Code::InvalidArgument,
                "the test filter refuses boom",
            )),
            Some(Value::Text(t)) => Ok(t.starts_with(self.prefix)),
            _ => Ok(false),
        }
    }

    fn describe(&self) -> String {
        format!("name LIKE '{}%'", self.prefix)
    }
}

/// A unique index on `email` over the rows whose name starts with `vip`.
fn vip_email() -> IndexDef {
    IndexDef {
        filter: Some(Arc::new(NameStarts { prefix: "vip" })),
        path: None,
        ..by_email()
    }
}

/// The ids an index holds, in key order.
fn index_ids(engine: &Engine, t: &Table, n: usize) -> Vec<i64> {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let mut out = Vec::new();
    for e in t
        .index(n)
        .unwrap()
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
    {
        let row = t.get(&p, e.unwrap().uid).unwrap().unwrap();
        match row.values[0] {
            Some(Value::Int64(v)) => out.push(v),
            _ => panic!("not an INT64 id"),
        }
    }
    out
}

#[test]
fn a_filtered_index_holds_only_the_rows_its_filter_matches() {
    let dir = scratch("filtered");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, people(), vec![by_name(), vip_email()]).unwrap();
    for i in 1..=6 {
        let name = if i % 2 == 0 { "vip" } else { "plain" };
        t.insert(&mut w, &row(i, name, Some(&format!("p{i}@example.test"))))
            .unwrap();
    }
    // Uniqueness holds only among the rows the index holds: a plain row may repeat a vip's email.
    t.insert(&mut w, &row(7, "plain", Some("p2@example.test")))
        .unwrap();
    let e = t
        .insert(&mut w, &row(8, "vip2", Some("p4@example.test")))
        .unwrap_err();
    assert!(matches!(e, TableError::Unique { index: Some(1) }));
    w.commit().unwrap();
    assert_eq!(index_ids(&engine, &t, 1), vec![2, 4, 6]);
    assert_eq!(index_ids(&engine, &t, 0).len(), 7);
    check(&engine, &t);

    // Updates move rows into and out of the index, and within it.
    let mut w = engine.begin_write().unwrap();
    let uid = |w: &mut crossdb_txn::WriteTxn<'_>, id: i64| {
        t.get_by_key(&w.pages(), &[Some(Value::Int64(id))])
            .unwrap()
            .unwrap()
            .uid
    };
    let u1 = uid(&mut w, 1);
    assert!(
        t.update(&mut w, u1, &row(1, "vip", Some("a@example.test")))
            .unwrap()
    );
    let u2 = uid(&mut w, 2);
    assert!(
        t.update(&mut w, u2, &row(2, "plain", Some("p2@example.test")))
            .unwrap()
    );
    let u4 = uid(&mut w, 4);
    assert!(
        t.update(&mut w, u4, &row(4, "vip", Some("z@example.test")))
            .unwrap()
    );
    // Moving a row in is refused when its key is already held.
    let u3 = uid(&mut w, 3);
    let e = t
        .update(&mut w, u3, &row(3, "vip", Some("p6@example.test")))
        .unwrap_err();
    assert!(matches!(e, TableError::Unique { index: Some(1) }));
    w.commit().unwrap();
    assert_eq!(index_ids(&engine, &t, 1), vec![1, 6, 4]);
    check(&engine, &t);

    // Deletes remove only the entries the index holds.
    let mut w = engine.begin_write().unwrap();
    let u6 = uid(&mut w, 6);
    let u5 = uid(&mut w, 5);
    assert!(t.delete(&mut w, u6).unwrap());
    assert!(t.delete(&mut w, u5).unwrap());
    w.commit().unwrap();
    assert_eq!(index_ids(&engine, &t, 1), vec![1, 4]);
    assert_eq!(index_ids(&engine, &t, 0).len(), 5);
    check(&engine, &t);
}

#[test]
fn a_failing_filter_fails_the_write_with_its_code() {
    let dir = scratch("filter-error");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, people(), vec![by_name(), vip_email()]).unwrap();
    t.insert(&mut w, &row(1, "vip", Some("a@example.test")))
        .unwrap();
    let e = t
        .insert(&mut w, &row(2, "boom", Some("b@example.test")))
        .unwrap_err();
    assert_eq!(e.code(), Code::InvalidArgument);
    assert!(matches!(e, TableError::Filter { index: 1, .. }));
    assert!(e.to_string().contains("refuses boom"), "{e}");
    let u1 = t.get_by_key(&w.pages(), &id(1)).unwrap().unwrap().uid;
    let e = t
        .update(&mut w, u1, &row(1, "boom", Some("a@example.test")))
        .unwrap_err();
    assert_eq!(e.code(), Code::InvalidArgument);
    w.commit().unwrap();
    // Neither failed write changed anything.
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(
        ids(t
            .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
            .unwrap()),
        vec![1]
    );
    assert_eq!(
        t.get(&p, u1).unwrap().unwrap().values,
        row(1, "vip", Some("a@example.test"))
    );
    drop(r);
    assert_eq!(index_ids(&engine, &t, 0), vec![1]);
    assert_eq!(index_ids(&engine, &t, 1), vec![1]);
}

#[test]
fn adding_a_filtered_index_fills_it_with_the_matching_rows() {
    let dir = scratch("filtered-add");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let mut t = Table::create(&mut w, people(), vec![]).unwrap();
    for i in 1..=10 {
        let name = if i % 3 == 0 { "vip" } else { "plain" };
        // Plain rows repeat one email; the unique filtered index ignores them.
        let email = if i % 3 == 0 {
            format!("p{i}@example.test")
        } else {
            "same@example.test".to_string()
        };
        t.insert(&mut w, &row(i, name, Some(&email))).unwrap();
    }
    let n = t.add_index(&mut w, vip_email()).unwrap();
    w.commit().unwrap();
    assert_eq!(index_ids(&engine, &t, n), vec![3, 6, 9]);
    assert_eq!(
        format!("{:?}", t.index(n).unwrap().def()),
        format!("{:?}", vip_email())
    );
    assert!(format!("{:?}", vip_email()).contains("name LIKE 'vip%'"));
    check(&engine, &t);
}
