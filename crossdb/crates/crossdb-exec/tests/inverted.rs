//! Inverted indexes (DB 18 decisions 58 and 205 to 209) on a real data directory: one entry per distinct
//! (path, value) leaf of a document, kept by inserts, updates and deletes.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_exec::pathkey::InvertedValues;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::RecordingSink;
use crossdb_table::{
    ColumnDef, Direction, Index, IndexDef, KeyPart, KeyValues, PartOrder, PathKey, Table, TableDef,
    TableStore,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::document::Document;
use crossdb_types::num::Decimal;
use crossdb_types::ty::Type;
use crossdb_types::value::{AnyValue, Value};
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-exec-inverted-{name}-{}-{}",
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

fn inverted() -> IndexDef {
    IndexDef {
        key: vec![],
        unique: false,
        include: vec![],
        node_class: 12,
        filter: None,
        path: Some(PathKey {
            at: 0,
            values: Arc::new(InvertedValues::new(2, &Type::Document).unwrap()),
            order: vec![PartOrder::default(), PartOrder::default()],
        }),
    }
}

fn any_text(s: &str) -> Option<Value> {
    Some(Value::Any(
        AnyValue::new(Type::Text, Value::Text(s.into())).unwrap(),
    ))
}

fn any_number(s: &str) -> Option<Value> {
    let d = Decimal::parse(s).unwrap();
    Some(Value::Any(
        AnyValue::new(
            Type::Decimal {
                precision: 38,
                scale: d.scale(),
            },
            Value::Decimal(d),
        )
        .unwrap(),
    ))
}

/// The ids of the rows whose entries lie between two (path, value) bounds, inclusive, in index order.
fn range(engine: &Engine, t: &Table, low: &[Option<Value>], high: &[Option<Value>]) -> Vec<i64> {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    t.index(0)
        .unwrap()
        .scan(
            &p,
            Bound::Included(low),
            Bound::Included(high),
            Direction::Forward,
        )
        .unwrap()
        .map(
            |e| match t.get(&p, e.unwrap().uid).unwrap().unwrap().values[0] {
                Some(Value::Int64(v)) => v,
                _ => panic!("not an INT64 id"),
            },
        )
        .collect()
}

#[test]
fn the_leaves_of_a_document_are_its_scalars_and_empty_containers() {
    let inv = InvertedValues::new(2, &Type::Document).unwrap();
    let r = row(
        1,
        "acme",
        Some(
            r#"{"a":1.50,"lines":[{"sku":"A"},{"sku":"A"}],"n":null,"e":[],"o":{},"two words":true,"m":[[2]]}"#,
        ),
    );
    let got: Vec<(String, String)> = inv
        .eval(&r)
        .unwrap()
        .into_iter()
        .map(|(p, v)| {
            let v = match v {
                None => "NULL".to_string(),
                Some(Value::Any(a)) => format!("{} {}", a.ty, a.value.to_text()),
                Some(other) => panic!("not ANY: {other:?}"),
            };
            (p, v)
        })
        .collect();
    let want: Vec<(String, String)> = [
        ("$.a", "DECIMAL(38, 1) 1.5"),
        ("$.e", "INT64 ARRAY ARRAY[]"),
        ("$.lines[*].sku", "TEXT A"),
        ("$.lines[*].sku", "TEXT A"),
        ("$.m[*][*]", "DECIMAL(38, 0) 2"),
        ("$.n", "NULL"),
        ("$.o", "ROW() ROW()"),
        ("$.\"two words\"", "BOOLEAN true"),
    ]
    .iter()
    .map(|(p, v)| (p.to_string(), v.to_string()))
    .collect();
    assert_eq!(got, want);
    assert_eq!(inv.types(), vec![Type::Text, Type::Any]);
    // A NULL document has no leaves; a non-document column is refused.
    assert!(inv.eval(&row(2, "acme", None)).unwrap().is_empty());
    assert!(InvertedValues::new(1, &Type::Text).is_err());
}

#[test]
fn an_inverted_index_finds_rows_by_path_and_value() {
    let dir = scratch("lookup");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, orders(), vec![inverted()]).unwrap();
    t.insert(
        &mut w,
        &row(
            1,
            "acme",
            Some(r#"{"lines":[{"sku":"A","qty":2},{"sku":"A","qty":10}]}"#),
        ),
    )
    .unwrap();
    t.insert(
        &mut w,
        &row(
            2,
            "acme",
            Some(r#"{"lines":[{"sku":"B","qty":1.5}],"rush":true}"#),
        ),
    )
    .unwrap();
    t.insert(&mut w, &row(3, "beta", Some(r#"{"lines":[]}"#)))
        .unwrap();
    t.insert(&mut w, &row(4, "beta", None)).unwrap();
    w.commit().unwrap();
    // Row 1: sku A once (decision 203's distinct tuples), qty 2 and 10. Row 2: sku B, qty 1.5, rush. Row 3: lines [].
    assert_eq!(count(&engine, &t, 0), 7);
    let sku = Some(Value::Text("$.lines[*].sku".into()));
    assert_eq!(
        lookup(&engine, &t, 0, &[sku.clone(), any_text("A")]),
        vec![1]
    );
    assert_eq!(
        lookup(&engine, &t, 0, &[sku.clone(), any_text("B")]),
        vec![2]
    );
    // Every row with a SKU: the path alone is a key prefix.
    assert_eq!(
        lookup(&engine, &t, 0, std::slice::from_ref(&sku)),
        vec![1, 2]
    );
    // A number range is one range of keys, whatever each number's scale (row-key/2).
    let qty = Some(Value::Text("$.lines[*].qty".into()));
    assert_eq!(
        range(
            &engine,
            &t,
            &[qty.clone(), any_number("1.5")],
            &[qty.clone(), any_number("2.0")]
        ),
        vec![2, 1]
    );
    assert_eq!(
        range(
            &engine,
            &t,
            &[qty.clone(), any_number("3")],
            &[qty.clone(), any_number("100")]
        ),
        vec![1]
    );
    // 10 and 10.00 are one value.
    assert_eq!(
        lookup(&engine, &t, 0, &[qty.clone(), any_number("10.00")]),
        vec![1]
    );

    // An update replaces the row's leaves; a delete removes them.
    let mut w = engine.begin_write().unwrap();
    let uid = t
        .get_by_key(&w.pages(), &[Some(Value::Int64(1))])
        .unwrap()
        .unwrap()
        .uid;
    assert!(
        t.update(
            &mut w,
            uid,
            &row(1, "acme", Some(r#"{"lines":[{"sku":"C","qty":2}]}"#))
        )
        .unwrap()
    );
    let uid2 = t
        .get_by_key(&w.pages(), &[Some(Value::Int64(2))])
        .unwrap()
        .unwrap()
        .uid;
    assert!(t.delete(&mut w, uid2).unwrap());
    w.commit().unwrap();
    assert_eq!(
        lookup(&engine, &t, 0, &[sku.clone(), any_text("A")]),
        Vec::<i64>::new()
    );
    assert_eq!(
        lookup(&engine, &t, 0, &[sku.clone(), any_text("C")]),
        vec![1]
    );
    assert_eq!(lookup(&engine, &t, 0, &[qty, any_number("2")]), vec![1]);
    assert_eq!(count(&engine, &t, 0), 3);
}
