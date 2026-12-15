//! A JSON Schema on a column (DB 18 decision 210) on a real data directory: a matching insert or update passes, a
//! non-matching one fails with `JsonSchemaViolation` (CQ-DML-0009) and changes nothing, and NULL is never checked.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_diag::Code;
use crossdb_exec::jsonschema::{Registry, SchemaCheck};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_sys::events::RecordingSink;
use crossdb_table::{ColumnCheck, ColumnDef, KeyPart, Table, TableDef, TableError, TableStore};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-exec-schema-{name}-{}-{}",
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

const ORDER: &str = r#"{
  "type": "object",
  "required": ["lines"],
  "properties": {
    "lines": {
      "type": "array",
      "minItems": 1,
      "items": {
        "type": "object",
        "required": ["sku", "qty"],
        "properties": {
          "sku": {"type": "string", "pattern": "^[A-Z]{3}-[0-9]+$"},
          "qty": {"type": "integer", "minimum": 1}
        }
      }
    }
  }
}"#;

fn check() -> Arc<SchemaCheck> {
    Arc::new(SchemaCheck::new(&Document::parse(ORDER).unwrap(), &Registry::new()).unwrap())
}

/// `orders(id INT64, doc DOCUMENT NULL CHECK JSON SCHEMA, raw JSON NULL CHECK JSON SCHEMA)`.
fn orders() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::nullable("doc", Type::Document).with_check(check()),
            ColumnDef::nullable("raw", Type::Json).with_check(check()),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

fn row(id: i64, doc: Option<&str>, raw: Option<&str>) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        doc.map(|d| Value::Document(Document::parse(d).unwrap())),
        raw.map(|r| Value::Json(r.to_owned())),
    ]
}

fn doc_of(engine: &Engine, t: &Table, id: i64) -> Option<String> {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let row = t.get_by_key(&p, &[Some(Value::Int64(id))]).unwrap()?;
    match &row.values[1] {
        Some(Value::Document(d)) => Some(d.to_text()),
        None => Some("NULL".into()),
        other => panic!("not a document: {other:?}"),
    }
}

const GOOD: &str = r#"{"lines":[{"sku":"ABC-1","qty":2}]}"#;
const GOOD2: &str = r#"{"lines":[{"sku":"XYZ-9","qty":7}]}"#;

fn assert_violation(e: TableError, column: &str, keyword: &str) {
    assert!(
        matches!(&e, TableError::Check { column: c, .. } if c == column),
        "{e:?}"
    );
    let e = crossdb_diag::Error::from_diagnostic(e);
    assert_eq!(e.code(), Code::JsonSchemaViolation);
    assert_eq!(e.code().sqlstate(), "23514");
    assert!(e.message().contains(keyword), "{}", e.message());
    assert!(
        e.fields()
            .iter()
            .any(|f| f.key == "column" && f.value == crossdb_diag::Value::from(column)),
        "{:?}",
        e.fields()
    );
}

#[test]
fn a_matching_write_passes_and_a_non_matching_one_changes_nothing() {
    let dir = scratch("write");
    let engine = open(&dir);
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, orders(), vec![]).unwrap();
    t.insert(&mut w, &row(1, Some(GOOD), Some(GOOD))).unwrap();
    // NULL is never checked, as for a CHECK constraint.
    t.insert(&mut w, &row(2, None, None)).unwrap();

    // A failing insert names the column and the first failure's keyword.
    let e = t
        .insert(&mut w, &row(3, Some(r#"{"lines":[]}"#), None))
        .unwrap_err();
    assert_violation(e, "doc", "minItems");
    let e = t
        .insert(
            &mut w,
            &row(4, None, Some(r#"{"lines":[{"sku":"abc","qty":1}]}"#)),
        )
        .unwrap_err();
    assert_violation(e, "raw", "pattern");
    w.commit().unwrap();
    assert_eq!(doc_of(&engine, &t, 3), None);
    assert_eq!(doc_of(&engine, &t, 4), None);

    // A failing update leaves the row as it was; a matching one replaces it.
    let mut w = engine.begin_write().unwrap();
    let uid = t
        .get_by_key(&w.pages(), &[Some(Value::Int64(1))])
        .unwrap()
        .unwrap()
        .uid;
    let e = t
        .update(
            &mut w,
            uid,
            &row(1, Some(r#"{"lines":[{"sku":"ABC-1","qty":0}]}"#), None),
        )
        .unwrap_err();
    assert_violation(e, "doc", "minimum");
    w.commit().unwrap();
    assert_eq!(
        doc_of(&engine, &t, 1),
        Some(Document::parse(GOOD).unwrap().to_text())
    );
    let mut w = engine.begin_write().unwrap();
    assert!(t.update(&mut w, uid, &row(1, Some(GOOD2), None)).unwrap());
    w.commit().unwrap();
    assert_eq!(
        doc_of(&engine, &t, 1),
        Some(Document::parse(GOOD2).unwrap().to_text())
    );
}

#[test]
fn an_invalid_schema_is_refused_and_two_checks_compare_by_text() {
    let e = SchemaCheck::new(
        &Document::parse(r#"{"type":"objekt"}"#).unwrap(),
        &Registry::new(),
    )
    .unwrap_err();
    assert_eq!(e.code, "CQ-DDL-0006");
    assert_eq!(e.sqlstate, "42P17");
    assert_eq!(orders(), orders());
    let other = Arc::new(
        SchemaCheck::new(
            &Document::parse(r#"{"type":"object"}"#).unwrap(),
            &Registry::new(),
        )
        .unwrap(),
    );
    assert!(other.describe().starts_with("JSON SCHEMA "));
    let mut changed = orders();
    changed.columns[1] = ColumnDef::nullable("doc", Type::Document).with_check(other);
    assert_ne!(orders(), changed);
}
