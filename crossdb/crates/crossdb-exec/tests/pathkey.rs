//! Path indexes (DB 18 decisions 45 and 199 to 204) on a real data directory: one entry per distinct value a
//! `NAVIGATE` path finds (JAM-1057 decision 25dh), kept by inserts, updates and deletes, with unconvertible items failing the write.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_catalog::IndexStep;
use crossdb_diag::Code;
use crossdb_exec::pathkey::PathValues;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::RecordingSink;
use crossdb_table::{
    ColumnDef, Direction, Index, IndexDef, KeyPart, KeyValues, OnlineBuild, OnlineOptions,
    PartOrder, PathKey, Table, TableDef, TableError, TableStore,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-exec-pathkey-{name}-{}-{}",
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

/// `orders(id INT64, customer TEXT, doc DOCUMENT NULL)`.
fn orders() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("customer", Type::Text),
            ColumnDef::nullable("doc", Type::Document),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

/// The steps of a canonical index path such as `lines[*].sku`: member names, `*` and `[*]`.
fn steps(text: &str) -> Vec<IndexStep> {
    let mut out = Vec::new();
    for part in text.split('.') {
        let (name, rest) = part.split_once('[').map_or((part, ""), |(n, r)| (n, r));
        match name {
            "" => {}
            "*" => out.push(IndexStep::AnyMember),
            n => out.push(IndexStep::Member(n.to_string())),
        }
        for _ in rest.split('[').filter(|r| *r == "*]") {
            out.push(IndexStep::Elements(None));
        }
    }
    out
}

fn path(text: &str, ty: Type) -> Arc<PathValues> {
    Arc::new(PathValues::new(2, &Type::Document, text, steps(text), ty).unwrap())
}

/// An index on `text AS ty` alone, or after the `customer` column when `with_customer`.
fn path_index(text: &str, ty: Type, unique: bool, with_customer: bool) -> IndexDef {
    IndexDef {
        key: if with_customer {
            vec![KeyPart::asc(1)]
        } else {
            vec![]
        },
        unique,
        include: vec![],
        node_class: 12,
        filter: None,
        path: Some(PathKey {
            at: usize::from(with_customer),
            values: path(text, ty),
            order: vec![PartOrder::default()],
        }),
    }
}

fn row(id: i64, customer: &str, doc: Option<&str>) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        Some(Value::Text(customer.into())),
        doc.map(|d| Value::Document(Document::parse(d).unwrap())),
    ]
}

/// The ids of the rows index `n` finds for `key`, in index order.
fn lookup(engine: &Engine, t: &Table, n: usize, key: &[Option<Value>]) -> Vec<i64> {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    t.index(n)
        .unwrap()
        .get(&p, key)
        .unwrap()
        .into_iter()
        .map(|e| match t.get(&p, e.uid).unwrap().unwrap().values[0] {
            Some(Value::Int64(v)) => v,
            _ => panic!("not an INT64 id"),
        })
        .collect()
}

/// How many entries index `n` holds.
fn count(engine: &Engine, t: &Table, n: usize) -> usize {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    t.index(n)
        .unwrap()
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .count()
}

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

#[test]
fn a_path_index_holds_one_entry_per_distinct_value() {
    let dir = scratch("distinct");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let skus = path_index("lines[*].sku", Type::Text, false, false);
    let t = Table::create(&mut w, orders(), vec![skus]).unwrap();
    // Two lines with the same SKU give the row one entry for it (decision 203).
    t.insert(
        &mut w,
        &row(
            1,
            "acme",
            Some(r#"{"lines":[{"sku":"A"},{"sku":"B"},{"sku":"A"}]}"#),
        ),
    )
    .unwrap();
    t.insert(&mut w, &row(2, "acme", Some(r#"{"lines":[{"sku":"B"}]}"#)))
        .unwrap();
    // No lines, no SKU members, a JSON null and a NULL document give no entry (decision 202).
    t.insert(&mut w, &row(3, "beta", Some(r#"{"note":"empty"}"#)))
        .unwrap();
    t.insert(
        &mut w,
        &row(4, "beta", Some(r#"{"lines":[{"qty":1},{"sku":null}]}"#)),
    )
    .unwrap();
    t.insert(&mut w, &row(5, "beta", None)).unwrap();
    w.commit().unwrap();
    assert_eq!(count(&engine, &t, 0), 3);
    assert_eq!(lookup(&engine, &t, 0, &[text("A")]), vec![1]);
    assert_eq!(lookup(&engine, &t, 0, &[text("B")]), vec![1, 2]);

    // An update replaces the row's entries with its new document's.
    let mut w = engine.begin_write().unwrap();
    let uid = t
        .get_by_key(&w.pages(), &[Some(Value::Int64(1))])
        .unwrap()
        .unwrap()
        .uid;
    let new = row(1, "acme", Some(r#"{"lines":[{"sku":"B"},{"sku":"C"}]}"#));
    assert!(t.update(&mut w, uid, &new).unwrap());
    w.commit().unwrap();
    assert_eq!(lookup(&engine, &t, 0, &[text("A")]), Vec::<i64>::new());
    assert_eq!(lookup(&engine, &t, 0, &[text("B")]), vec![1, 2]);
    assert_eq!(lookup(&engine, &t, 0, &[text("C")]), vec![1]);

    // A delete removes all of them.
    let mut w = engine.begin_write().unwrap();
    assert!(t.delete(&mut w, uid).unwrap());
    w.commit().unwrap();
    assert_eq!(count(&engine, &t, 0), 1);
    assert_eq!(lookup(&engine, &t, 0, &[text("B")]), vec![2]);
}

#[test]
fn an_item_the_type_cant_hold_fails_the_write() {
    let dir = scratch("convert");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let qty = path_index("lines[*].qty", Type::Int64, false, false);
    let t = Table::create(&mut w, orders(), vec![qty]).unwrap();
    t.insert(
        &mut w,
        &row(1, "acme", Some(r#"{"lines":[{"qty":2},{"qty":5}]}"#)),
    )
    .unwrap();
    // A string that isn't a number, and an object, each refuse the row with their SQLSTATE (decision 201).
    let e = t
        .insert(
            &mut w,
            &row(2, "acme", Some(r#"{"lines":[{"qty":"many"}]}"#)),
        )
        .unwrap_err();
    assert!(matches!(&e, TableError::Path { index: 0, .. }));
    assert_eq!(
        crossdb_diag::Error::from_diagnostic(e).code(),
        Code::SqlJsonItemCannotBeCastToTargetType
    );
    let e = t
        .insert(
            &mut w,
            &row(3, "acme", Some(r#"{"lines":[{"qty":{"n":1}}]}"#)),
        )
        .unwrap_err();
    assert_eq!(
        crossdb_diag::Error::from_diagnostic(e).code(),
        Code::SqlJsonScalarRequired
    );
    w.commit().unwrap();
    // The refused rows left nothing behind.
    assert_eq!(count(&engine, &t, 0), 2);
    assert_eq!(lookup(&engine, &t, 0, &[Some(Value::Int64(5))]), vec![1]);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert!(
        t.get_by_key(&p, &[Some(Value::Int64(2))])
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_unique_path_index_compares_values_across_rows() {
    let dir = scratch("unique");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let ext = path_index("ext[*]", Type::Int64, true, false);
    let t = Table::create(&mut w, orders(), vec![ext]).unwrap();
    // The same value twice in one row is one entry, not a repeat (decisions 203 and 204).
    t.insert(&mut w, &row(1, "acme", Some(r#"{"ext":[10,11,10]}"#)))
        .unwrap();
    let e = t
        .insert(&mut w, &row(2, "beta", Some(r#"{"ext":[12,11]}"#)))
        .unwrap_err();
    assert!(matches!(e, TableError::Unique { index: Some(0) }));
    t.insert(&mut w, &row(3, "beta", Some(r#"{"ext":[12]}"#)))
        .unwrap();
    // An update may keep its own values.
    let uid = t
        .get_by_key(&w.pages(), &[Some(Value::Int64(1))])
        .unwrap()
        .unwrap()
        .uid;
    assert!(
        t.update(&mut w, uid, &row(1, "acme", Some(r#"{"ext":[11,13]}"#)))
            .unwrap()
    );
    w.commit().unwrap();
    assert_eq!(count(&engine, &t, 0), 3);
    assert_eq!(
        lookup(&engine, &t, 0, &[Some(Value::Int64(10))]),
        Vec::<i64>::new()
    );
    assert_eq!(lookup(&engine, &t, 0, &[Some(Value::Int64(13))]), vec![1]);
}

#[test]
fn a_path_part_sits_among_column_parts_and_add_index_fills_it() {
    let dir = scratch("composite");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let mut t = Table::create(&mut w, orders(), vec![]).unwrap();
    t.insert(&mut w, &row(1, "acme", Some(r#"{"lines":[{"sku":"A"}]}"#)))
        .unwrap();
    t.insert(
        &mut w,
        &row(2, "beta", Some(r#"{"lines":[{"sku":"A"},{"sku":"B"}]}"#)),
    )
    .unwrap();
    // (customer, doc NAVIGATE lines[*].sku AS TEXT), built over the rows already there.
    let n = t
        .add_index(&mut w, path_index("lines[*].sku", Type::Text, false, true))
        .unwrap();
    t.insert(&mut w, &row(3, "acme", Some(r#"{"lines":[{"sku":"B"}]}"#)))
        .unwrap();
    w.commit().unwrap();
    assert_eq!(count(&engine, &t, n), 4);
    assert_eq!(lookup(&engine, &t, n, &[text("acme"), text("A")]), vec![1]);
    assert_eq!(lookup(&engine, &t, n, &[text("beta"), text("A")]), vec![2]);
    assert_eq!(lookup(&engine, &t, n, &[text("acme"), text("B")]), vec![3]);
}

#[test]
fn an_online_build_of_a_path_index_follows_writes_made_during_it() {
    let dir = scratch("online");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let mut t = Table::create(&mut w, orders(), vec![]).unwrap();
    for id in 0..200 {
        let doc = format!(
            r#"{{"lines":[{{"sku":"S{}"}},{{"sku":"S{}"}}]}}"#,
            id % 7,
            id % 3
        );
        t.insert(&mut w, &row(id, "acme", Some(&doc))).unwrap();
    }
    w.commit().unwrap();
    let def = path_index("lines[*].sku", Type::Text, false, false);
    let mut b = OnlineBuild::start(&engine, &t, def, OnlineOptions::default()).unwrap();
    while !b.load_chunk().unwrap() {}
    // A row added and a row deleted while the build runs reach the index through a catch-up round.
    let writer = t.clone();
    let mut w = engine.begin_write().unwrap();
    writer
        .insert(
            &mut w,
            &row(500, "beta", Some(r#"{"lines":[{"sku":"NEW"}]}"#)),
        )
        .unwrap();
    let uid = writer
        .get_by_key(&w.pages(), &[Some(Value::Int64(0))])
        .unwrap()
        .unwrap()
        .uid;
    assert!(writer.delete(&mut w, uid).unwrap());
    w.commit().unwrap();
    b.catch_up().unwrap();
    let n = b.finish(&mut t).unwrap();
    assert_eq!(lookup(&engine, &t, n, &[text("NEW")]), vec![500]);
    // Row 0 had S0 twice; rows 21, 42 ... still have S0 from `id % 7` or `id % 3`.
    assert!(!lookup(&engine, &t, n, &[text("S0")]).contains(&0));
    // Each of rows 1..200 holds one entry when both SKUs match (id % 7 == id % 3) and two otherwise.
    let expected: usize = (1..200)
        .map(|id: i64| if id % 7 == id % 3 { 1 } else { 2 })
        .sum::<usize>()
        + 1;
    assert_eq!(count(&engine, &t, n), expected);
}

#[test]
fn a_path_part_is_checked_when_the_index_is_made() {
    let def = orders();
    // Its position must be inside the key.
    let mut bad = path_index("a", Type::Text, false, false);
    bad.path.as_mut().unwrap().at = 1;
    assert!(def.check_index(&bad).is_err());
    // A collation needs a TEXT part.
    let mut bad = path_index("a", Type::Int64, false, false);
    bad.path.as_mut().unwrap().order[0].collation =
        Some(crossdb_unicode::collation::Collation::resolve("und-u-ks-level2").unwrap());
    assert!(def.check_index(&bad).is_err());
    // The column must hold documents, and the type must have a key (the binder checks the path, decision 25dh).
    assert!(PathValues::new(1, &Type::Text, "a", steps("a"), Type::Text).is_err());
    assert!(PathValues::new(2, &Type::Document, "a", steps("a"), Type::Document).is_err());
    // A good one describes itself by its path text.
    let p = path("lines[*].sku", Type::Text);
    assert_eq!(p.describe(), "lines[*].sku");
    assert_eq!(p.types(), vec![Type::Text]);
}
