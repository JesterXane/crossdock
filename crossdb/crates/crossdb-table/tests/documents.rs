//! Tables with `DOCUMENT` and `JSON` columns (DB 18 decisions 44, 188, 189 and 193): values small enough stay inline
//! in the row's `row-record/2` record, larger ones go to a chain of `DOC` pages of the table's node class, and an
//! update or delete frees the old chain in the same transaction.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::Pages;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_page::alloc::AllocPage;
use crossdb_sys::events::RecordingSink;
use crossdb_table::stored::max_record;
use crossdb_table::{
    ColumnDef, Direction, KeyPart, PlacementGroup, PlacementParent, Table, TableDef, TableStore,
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
        "crossdb-docs-{name}-{}-{}",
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

/// `items(id INT64 PRIMARY KEY, body DOCUMENT NOT NULL, raw JSON NULL)` with node class `class`.
fn items(class: u8) -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("body", Type::Document),
            ColumnDef::nullable("raw", Type::Json),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: class,
    }
}

/// A document of about `n` bytes.
fn doc(n: usize, seed: u64) -> Document {
    let tags = (0..n / 40)
        .map(|i| Document::String(format!("tag-{seed}-{i:024}")))
        .collect();
    Document::Object(vec![
        ("seed".into(), Document::String(seed.to_string())),
        ("tags".into(), Document::Array(tags)),
    ])
}

fn json(n: usize) -> String {
    format!("{{\"pad\": \"{}\"}}", "j".repeat(n))
}

fn row(id: i64, body: usize, raw: Option<usize>) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        Some(Value::Document(doc(body, id as u64))),
        raw.map(|n| Value::Json(json(n))),
    ]
}

fn key(id: i64) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id))]
}

/// How many pages of size class `class` are allocated (the first `ALLOC` page's count, which covers every page these
/// tests use).
fn used(engine: &Engine, class: u8) -> u32 {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    match p.page(PageId::new(class, 0).unwrap()).unwrap() {
        None => 0,
        Some(bytes) => AllocPage::trusted(&bytes[..]).allocated(),
    }
}

fn get(engine: &Engine, t: &Table, id: i64) -> Option<Vec<Option<Value>>> {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    t.get_by_key(&p, &key(id)).unwrap().map(|r| r.values)
}

#[test]
fn small_values_stay_inline_and_large_ones_go_to_doc_chains() {
    let engine = open(&scratch("inline"));
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, items(12), vec![]).unwrap();
    w.commit().unwrap();
    // A 4 KiB tree's largest entry, less its slot and header, a 9-byte key and the UID: records up to 616 bytes.
    let max = max_record(&t.tree(), &[0; 9], 8);
    assert_eq!(max, 616);
    assert_eq!(
        crossdb_access::tree::entry_size(&[0; 9], &[0; 8 + 616]),
        t.tree().max_entry()
    );
    let empty = used(&engine, 12);
    let mut w = engine.begin_write().unwrap();
    t.insert(&mut w, &row(1, 200, Some(100))).unwrap();
    w.commit().unwrap();
    // The row fits its leaf: no DOC page.
    let one = used(&engine, 12);
    assert_eq!(one, empty);
    let mut w = engine.begin_write().unwrap();
    // A 20 KB document and a 9 KB JSON text: six 4 KiB DOC pages for the document, three for the text.
    t.insert(&mut w, &row(2, 20_000, Some(9_000))).unwrap();
    w.commit().unwrap();
    let doc_pages = used(&engine, 12) - one;
    assert!(doc_pages >= 8, "{doc_pages} DOC pages");
    for (id, b, j) in [(1, 200, Some(100)), (2, 20_000, Some(9_000))] {
        assert_eq!(get(&engine, &t, id), Some(row(id, b, j)), "row {id}");
    }
    // A scan reads chains too.
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let rows: Vec<_> = t
        .scan(
            &p,
            std::ops::Bound::Unbounded,
            std::ops::Bound::Unbounded,
            Direction::Forward,
        )
        .unwrap()
        .map(|r| r.unwrap().values)
        .collect();
    assert_eq!(
        rows,
        vec![row(1, 200, Some(100)), row(2, 20_000, Some(9_000))]
    );
}

#[test]
fn updates_and_deletes_free_the_old_chains() {
    let engine = open(&scratch("free"));
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, items(12), vec![]).unwrap();
    let uid = t.insert(&mut w, &row(1, 100, None)).unwrap();
    w.commit().unwrap();
    let small = used(&engine, 12);
    for (body, raw) in [(30_000, Some(5_000)), (12_000, None), (31_000, Some(6_000))] {
        let mut w = engine.begin_write().unwrap();
        assert!(t.update(&mut w, uid, &row(1, body, raw)).unwrap());
        w.commit().unwrap();
        assert_eq!(get(&engine, &t, 1), Some(row(1, body, raw)));
    }
    // Back to an inline value: every chain written was freed.
    let mut w = engine.begin_write().unwrap();
    assert!(t.update(&mut w, uid, &row(1, 100, None)).unwrap());
    w.commit().unwrap();
    assert_eq!(used(&engine, 12), small);
    let mut w = engine.begin_write().unwrap();
    assert!(
        t.update(&mut w, uid, &row(1, 50_000, Some(50_000)))
            .unwrap()
    );
    w.commit().unwrap();
    assert!(used(&engine, 12) >= small + 25);
    let mut w = engine.begin_write().unwrap();
    assert!(t.delete(&mut w, uid).unwrap());
    w.commit().unwrap();
    assert_eq!(used(&engine, 12), small);
    assert_eq!(get(&engine, &t, 1), None);
}

#[test]
fn a_rolled_back_write_leaves_no_chain_and_keeps_the_old_one() {
    let engine = open(&scratch("rollback"));
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, items(12), vec![]).unwrap();
    let uid = t.insert(&mut w, &row(1, 10_000, None)).unwrap();
    w.commit().unwrap();
    let before = used(&engine, 12);
    let mut w = engine.begin_write().unwrap();
    t.insert(&mut w, &row(2, 40_000, Some(40_000))).unwrap();
    assert!(t.update(&mut w, uid, &row(1, 22_000, None)).unwrap());
    w.rollback().unwrap();
    assert_eq!(used(&engine, 12), before);
    assert_eq!(get(&engine, &t, 1), Some(row(1, 10_000, None)));
    assert_eq!(get(&engine, &t, 2), None);
}

#[test]
fn chains_use_the_table_node_class_and_survive_a_crash() {
    let dir = scratch("crash");
    let tid = {
        let engine = open(&dir);
        let mut w = engine.begin_write().unwrap();
        let t = Table::create(&mut w, items(14), vec![]).unwrap();
        // A 16 KiB tree's entries take up to 2,704 bytes: 2 KB stays inline, 70 KB goes to 16 KiB DOC pages.
        t.insert(&mut w, &row(1, 2_000, None)).unwrap();
        t.insert(&mut w, &row(2, 70_000, Some(20_000))).unwrap();
        w.commit().unwrap();
        // A crash: dropped without closing.
        t.id()
    };
    let engine = open(&dir);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let t = Table::open(&p, tid, items(14), vec![]).unwrap();
    for (id, b, j) in [(1, 2_000, None), (2, 70_000, Some(20_000))] {
        assert_eq!(
            t.get_by_key(&p, &key(id)).unwrap().unwrap().values,
            row(id, b, j)
        );
    }
    drop(r);
    // A new chain takes 16 KiB pages only.
    let (in12, in14) = (used(&engine, 12), used(&engine, 14));
    let mut w = engine.begin_write().unwrap();
    t.insert(&mut w, &row(3, 90_000, None)).unwrap();
    w.commit().unwrap();
    assert_eq!(used(&engine, 12), in12);
    assert!(used(&engine, 14) >= in14 + 5);
}

#[test]
fn placed_tables_store_large_values_in_chains_too() {
    let engine = open(&scratch("placed"));
    let mut w = engine.begin_write().unwrap();
    let group = PlacementGroup::create(&mut w, 12).unwrap();
    let parent = Table::create_placed(&mut w, &group, items(12), vec![], None).unwrap();
    let mut child_def = items(12);
    child_def
        .columns
        .push(ColumnDef::new("parent", Type::Int64));
    let child = Table::create_placed(
        &mut w,
        &group,
        child_def,
        vec![],
        Some(PlacementParent {
            table: parent.id(),
            columns: vec![3],
        }),
    )
    .unwrap();
    w.commit().unwrap();
    let before = used(&engine, 12);
    let mut w = engine.begin_write().unwrap();
    parent.insert(&mut w, &row(1, 15_000, None)).unwrap();
    let mut c = row(10, 25_000, Some(3_000));
    c.push(Some(Value::Int64(1)));
    let cuid = child.insert(&mut w, &c).unwrap();
    w.commit().unwrap();
    assert_eq!(get(&engine, &parent, 1), Some(row(1, 15_000, None)));
    assert_eq!(get(&engine, &child, 10), Some(c.clone()));
    let mut c2 = row(10, 100, None);
    c2.push(Some(Value::Int64(1)));
    let mut w = engine.begin_write().unwrap();
    assert!(child.update(&mut w, cuid, &c2).unwrap());
    w.commit().unwrap();
    assert_eq!(get(&engine, &child, 10), Some(c2));
    let mut w = engine.begin_write().unwrap();
    assert!(child.delete(&mut w, cuid).unwrap());
    let r = engine.begin_read();
    let pu = parent
        .get_by_key(&r.pages().unwrap(), &key(1))
        .unwrap()
        .unwrap()
        .uid;
    drop(r);
    assert!(parent.delete(&mut w, pu).unwrap());
    w.commit().unwrap();
    // Every chain is freed; the trees' leaves were there before.
    assert_eq!(used(&engine, 12), before);
}
