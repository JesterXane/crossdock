//! Key-value tables (DB 18 decisions 53, 251 and 252) on a real data directory: gets, inserts, puts, deletes and
//! key-range scans both ways against a model map, through rollbacks and a crash; a collated key returned as written;
//! large documents in `DOC` chains freed when replaced or deleted; and object kind 7 refused where another kind is
//! expected.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::{Direction, Pages};
use crossdb_diag::Code;
use crossdb_diag::error::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_page::alloc::AllocPage;
use crossdb_sys::events::RecordingSink;
use crossdb_table::{ColumnDef, KeyPart, KvTable, Table, TableDef, TableError};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-kv-{name}-{}-{}",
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
            segment_size: MIN_SEGMENT_SIZE * 4,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Engine::open(storage, None, options).unwrap()
}

/// `cache(k INT64 PRIMARY KEY, v TEXT NULL) WITH (MODEL = KEY_VALUE)`, 4 KiB nodes so the tree grows a few levels.
fn cache() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("k", Type::Int64),
            ColumnDef::nullable("v", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

fn row(k: i64, v: Option<&str>) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(k)), v.map(|s| Value::Text(s.into()))]
}

fn key(k: i64) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(k))]
}

type Model = BTreeMap<i64, Option<String>>;
type Rows = Vec<Vec<Option<Value>>>;

/// Every row of the table in key order, and in reverse.
fn all(engine: &Engine, t: &KvTable) -> (Rows, Rows) {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let fwd = t
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let back = t
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Backward)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    (fwd, back)
}

fn rows_of(m: &Model) -> Rows {
    m.iter().map(|(k, v)| row(*k, v.as_deref())).collect()
}

fn check(engine: &Engine, t: &KvTable, m: &Model) {
    let (fwd, back) = all(engine, t);
    let want = rows_of(m);
    assert_eq!(fwd, want);
    let mut rev = want;
    rev.reverse();
    assert_eq!(back, rev);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    for k in [-1, 0, 7, 150, 299, 300] {
        assert_eq!(
            t.get(&p, &key(k)).unwrap(),
            m.get(&k).map(|v| row(k, v.as_deref())),
            "get {k}"
        );
    }
}

/// A small deterministic generator (a 64-bit LCG, Knuth's MMIX constants).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

#[test]
fn a_random_workload_matches_a_model_through_rollbacks_and_a_crash() {
    let dir = scratch("model");
    let mut m = Model::new();
    let id;
    {
        let engine = open(&dir);
        let mut w = engine.begin_write().unwrap();
        let t = KvTable::create(&mut w, cache()).unwrap();
        id = t.id();
        w.commit().unwrap();
        let mut g = Lcg(42);
        for round in 0..40 {
            let mut w = engine.begin_write().unwrap();
            let mut next = m.clone();
            for _ in 0..50 {
                let k = (g.next() % 300) as i64;
                let text = format!(
                    "value {k} {} {}",
                    round,
                    "x".repeat((g.next() % 90) as usize)
                );
                match g.next() % 4 {
                    0 => {
                        let replaced = t.put(&mut w, &row(k, Some(&text))).unwrap();
                        assert_eq!(replaced, next.contains_key(&k));
                        next.insert(k, Some(text));
                    }
                    1 => {
                        let r = t.insert(&mut w, &row(k, None));
                        match next.entry(k) {
                            std::collections::btree_map::Entry::Occupied(_) => {
                                assert!(matches!(r, Err(TableError::Unique { index: None })));
                            }
                            std::collections::btree_map::Entry::Vacant(e) => {
                                r.unwrap();
                                e.insert(None);
                            }
                        }
                    }
                    _ => {
                        let gone = t.delete(&mut w, &key(k)).unwrap();
                        assert_eq!(gone, next.remove(&k).is_some());
                    }
                }
            }
            // Every fifth round is rolled back and leaves the table as it was.
            if round % 5 == 4 {
                w.rollback().unwrap();
            } else {
                w.commit().unwrap();
                m = next;
            }
            check(&engine, &t, &m);
        }
        // A crash: dropped without closing.
    }
    let engine = open(&dir);
    let r = engine.begin_read();
    let t = KvTable::open(&r.pages().unwrap(), id, cache()).unwrap();
    drop(r);
    check(&engine, &t, &m);
}

#[test]
fn key_ranges_scan_both_ways() {
    let engine = open(&scratch("range"));
    let mut w = engine.begin_write().unwrap();
    let t = KvTable::create(&mut w, cache()).unwrap();
    for k in 0..100 {
        t.insert(&mut w, &row(k, Some("v"))).unwrap();
    }
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let keys = |lo: Bound<&[Option<Value>]>, hi: Bound<&[Option<Value>]>, dir| -> Vec<i64> {
        t.scan(&p, lo, hi, dir)
            .unwrap()
            .map(|r| match &r.unwrap()[0] {
                Some(Value::Int64(k)) => *k,
                other => panic!("{other:?}"),
            })
            .collect()
    };
    let (k10, k15) = (key(10), key(15));
    assert_eq!(
        keys(
            Bound::Included(&k10),
            Bound::Excluded(&k15),
            Direction::Forward
        ),
        vec![10, 11, 12, 13, 14]
    );
    assert_eq!(
        keys(
            Bound::Excluded(&k10),
            Bound::Included(&k15),
            Direction::Backward
        ),
        vec![15, 14, 13, 12, 11]
    );
    assert_eq!(
        keys(
            Bound::Excluded(&k15),
            Bound::Excluded(&k10),
            Direction::Forward
        ),
        Vec::<i64>::new()
    );
}

#[test]
fn a_collated_key_is_returned_as_written() {
    let engine = open(&scratch("collated"));
    let mut def = cache();
    def.columns[0] = ColumnDef::new("k", Type::Text);
    // Primary strength: case and the ß/ss difference are ignored, so "Straße" and "STRASSE" are one key.
    def.primary_key[0].collation = Some(Collation::resolve("und-u-ks-level1").unwrap());
    let mut w = engine.begin_write().unwrap();
    let t = KvTable::create(&mut w, def).unwrap();
    let text = |s: &str| {
        vec![
            Some(Value::Text(s.into())),
            Some(Value::Text(format!("v {s}"))),
        ]
    };
    t.insert(&mut w, &text("Straße")).unwrap();
    assert!(matches!(
        t.insert(&mut w, &text("STRASSE")),
        Err(TableError::Unique { index: None })
    ));
    t.insert(&mut w, &text("apple")).unwrap();
    w.commit().unwrap();
    let (fwd, _) = all(&engine, &t);
    assert_eq!(fwd, vec![text("apple"), text("Straße")]);
    // A put under the same key replaces the row, and the new spelling is what is stored and returned.
    let mut w = engine.begin_write().unwrap();
    assert!(t.put(&mut w, &text("STRASSE")).unwrap());
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(
        t.get(&p, &[Some(Value::Text("strasse".into()))]).unwrap(),
        Some(text("STRASSE"))
    );
}

/// How many pages of size class `class` are allocated (the first `ALLOC` page's count).
fn used(engine: &Engine, class: u8) -> u32 {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    match p.page(PageId::new(class, 0).unwrap()).unwrap() {
        None => 0,
        Some(bytes) => AllocPage::trusted(&bytes[..]).allocated(),
    }
}

#[test]
fn large_documents_use_doc_chains_freed_on_replace_and_delete() {
    let engine = open(&scratch("docs"));
    let def = TableDef {
        columns: vec![
            ColumnDef::new("k", Type::Int64),
            ColumnDef::new("body", Type::Document),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    };
    let big = |n: usize| {
        Some(Value::Document(Document::Array(
            (0..n)
                .map(|i| Document::String(format!("item-{i:030}")))
                .collect(),
        )))
    };
    let mut w = engine.begin_write().unwrap();
    let t = KvTable::create(&mut w, def).unwrap();
    w.commit().unwrap();
    let base = used(&engine, 12);
    let mut w = engine.begin_write().unwrap();
    t.put(&mut w, &[Some(Value::Int64(1)), big(400)]).unwrap();
    w.commit().unwrap();
    let with_chain = used(&engine, 12);
    assert!(with_chain >= base + 3, "{base} → {with_chain}");
    let r = engine.begin_read();
    assert_eq!(
        t.get(&r.pages().unwrap(), &key(1)).unwrap(),
        Some(vec![Some(Value::Int64(1)), big(400)])
    );
    drop(r);
    // Replaced by a small document: the chain is freed.
    let mut w = engine.begin_write().unwrap();
    assert!(t.put(&mut w, &[Some(Value::Int64(1)), big(2)]).unwrap());
    w.commit().unwrap();
    assert_eq!(used(&engine, 12), base);
    // A large one again, then deleted: freed again.
    let mut w = engine.begin_write().unwrap();
    t.put(&mut w, &[Some(Value::Int64(1)), big(400)]).unwrap();
    w.commit().unwrap();
    let mut w = engine.begin_write().unwrap();
    assert!(t.delete(&mut w, &key(1)).unwrap());
    w.commit().unwrap();
    assert_eq!(used(&engine, 12), base);
}

#[test]
fn rows_are_checked_and_kinds_are_not_confused() {
    let engine = open(&scratch("kinds"));
    let mut w = engine.begin_write().unwrap();
    let t = KvTable::create(&mut w, cache()).unwrap();
    let e = t.insert(&mut w, &[None, None]).unwrap_err();
    assert_eq!(e.code(), Code::NotNullViolation);
    let e = t.put(&mut w, &[Some(Value::Int64(1))]).unwrap_err();
    assert!(e.to_string().contains("2 columns"), "{e}");
    let ordinary = Table::create(&mut w, cache(), Vec::new()).unwrap();
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    // A key-value tree is not a primary tree, and a primary tree is not a key-value tree.
    assert!(Table::open(&p, t.id(), cache(), Vec::new()).is_err());
    assert!(KvTable::open(&p, ordinary.id(), cache()).is_err());
    assert!(KvTable::open(&p, t.id(), cache()).is_ok());
    // A table without a primary key is refused.
    let mut def = cache();
    def.primary_key.clear();
    drop(r);
    let mut w = engine.begin_write().unwrap();
    assert!(KvTable::create(&mut w, def).is_err());
}

/// `cells(r TEXT, q TEXT, v INT64, x INT64, PRIMARY KEY (r, q, v DESC))`: a wide-column layout (decisions 259 and
/// 260). The binder requires a TIMESTAMP version; the storage only needs the descending last key column.
fn cells() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("r", Type::Text),
            ColumnDef::new("q", Type::Text),
            ColumnDef::new("v", Type::Int64),
            ColumnDef::new("x", Type::Int64),
        ],
        primary_key: vec![
            KeyPart::asc(0),
            KeyPart::asc(1),
            KeyPart {
                descending: true,
                ..KeyPart::asc(2)
            },
        ],
        schema_version: 1,
        node_class: 12,
    }
}

fn cell(r: &str, q: &str, v: i64) -> Vec<Option<Value>> {
    vec![
        Some(Value::Text(r.into())),
        Some(Value::Text(q.into())),
        Some(Value::Int64(v)),
        Some(Value::Int64(v * 10)),
    ]
}

#[test]
fn wide_column_cells_are_newest_first_and_max_versions_trims_the_oldest() {
    let dir = scratch("cells");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let t = KvTable::create(&mut w, cells()).unwrap();
    for v in [3, 1, 2] {
        assert_eq!(t.insert_cell(&mut w, &cell("a", "x", v), None).unwrap(), 0);
    }
    w.commit().unwrap();

    let versions = |engine: &Engine, r: &str, q: &str| -> Vec<i64> {
        let rd = engine.begin_read();
        let p = rd.pages().unwrap();
        let group = vec![Some(Value::Text(r.into())), Some(Value::Text(q.into()))];
        t.scan(
            &p,
            Bound::Included(&group),
            Bound::Included(&group),
            Direction::Forward,
        )
        .unwrap()
        .map(|row| match row.unwrap()[2] {
            Some(Value::Int64(v)) => v,
            ref other => panic!("{other:?}"),
        })
        .collect()
    };
    // The descending version column keeps a (row key, qualifier)'s cells newest first.
    assert_eq!(versions(&engine, "a", "x"), vec![3, 2, 1]);

    let mut w = engine.begin_write().unwrap();
    // A newer cell pushes out the oldest; another group is untouched.
    assert_eq!(
        t.insert_cell(&mut w, &cell("b", "x", 1), Some(3)).unwrap(),
        0
    );
    assert_eq!(
        t.insert_cell(&mut w, &cell("a", "x", 4), Some(3)).unwrap(),
        1
    );
    // A cell older than the kept ones is inserted and at once trimmed.
    assert_eq!(
        t.insert_cell(&mut w, &cell("a", "x", 0), Some(3)).unwrap(),
        1
    );
    // The same key twice is refused, as an insert is.
    assert!(matches!(
        t.insert_cell(&mut w, &cell("a", "x", 4), Some(3)),
        Err(TableError::Unique { index: None })
    ));
    w.commit().unwrap();
    assert_eq!(versions(&engine, "a", "x"), vec![4, 3, 2]);
    assert_eq!(versions(&engine, "b", "x"), vec![1]);

    // A rolled-back trim leaves the cells as they were.
    let mut w = engine.begin_write().unwrap();
    assert_eq!(
        t.insert_cell(&mut w, &cell("a", "x", 9), Some(1)).unwrap(),
        3
    );
    w.rollback().unwrap();
    assert_eq!(versions(&engine, "a", "x"), vec![4, 3, 2]);
}
