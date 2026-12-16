//! `crossdb-doc-demo [--work <dir>] [--scene <1-4>] | shell`: the DB 18 visual demo of documents (JAM-745,
//! decision 271). Four scenes, then, for trying it by hand, a CrossQL shell.
//!
//! 1. **doc-binary storage.** On a real data directory under `<dir>`, `orders(id INT64 PRIMARY KEY, body DOCUMENT)`
//!    holds a small order inline in its row's `row-record/2` record and a large one in a chain of `DOC` pages
//!    (decisions 44, 188 and 189). The engine is dropped without closing (a crash) and reopened: recovery replays the
//!    log and both documents read back equal. A member is then found in the stored `doc-binary/1` image by binary
//!    search on its name, without decoding the members before it (decision 190).
//! 2. **Documents in pipe CrossQL.** `NAVIGATE` with and without a type, a `HAS` filter, and a document built from
//!    rows with `array_agg` and a record literal, over 300 generated orders, run end to end on the in-memory executor
//!    (JAM-1057 decision 25b replaced DB 18's SQL/JSON functions).
//! 3. **Path and inverted indexes.** Under `SCAN POLICY FORBID`, a document predicate with no index is refused
//!    (`CQ-PLAN-0001`). A path index on `lines[*].sku`, one on `total` and an inverted index on the whole document
//!    then answer it: the plans show `index-seek` and `index-range` through each index, and the inverted index's
//!    seeks, one per stored path a lax path can match (DB 18 decisions 278 to 282, 287 and 288; JAM-1057 decisions
//!    25df, 25dh and 25dl). Each query gives the same rows as a full scan of an unindexed copy.
//! 4. **JSON Schema.** A registered schema checks a column: a valid order is inserted, an invalid one is refused with
//!    `CQ-DML-0009` and changes nothing, `JSON_SCHEMA_VALID` counts the generated orders that match, and the schema
//!    can't be dropped while a column declares it (decisions 210 to 217 and 226 to 229).
//!
//! `shell` starts with scene 3's tables, indexes and schema in place (`SCAN POLICY ALLOW`); `\help` lists its
//! commands.
#![forbid(unsafe_code)]

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use crossdb_access::Pages;
use crossdb_demo_shell::{Db, Outcome, Shell, on_big_stack, plan_lines, table};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::PageId;
use crossdb_page::alloc::AllocPage;
use crossdb_sys::events::NoopSink;
use crossdb_table::{ColumnDef, KeyPart, Table, TableDef, TableStore};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::docbin::{self, DocRef};
use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str = "usage: crossdb-doc-demo [--work <dir>] [--scene <1-4>] | shell";

/// The orders scenes 2 to 4 generate.
const ORDERS: i64 = 300;
const CUSTOMERS: [&str; 5] = ["acme", "globex", "initech", "umbrella", "stark"];
const STATUSES: [&str; 3] = ["open", "shipped", "paid"];

/// The registered schema's `$id`.
const SCHEMA_ID: &str = "urn:crossdock:order";

/// An order's schema: a customer, a status from the list, a total of at least 0, and at least one line with a SKU
/// of the form `SKU-nn` and a quantity of at least 1.
const SCHEMA: &str = r#"{"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "urn:crossdock:order", "type": "object", "required": ["customer", "status", "total", "lines"], "properties": {"customer": {"type": "string", "minLength": 1}, "status": {"enum": ["open", "shipped", "paid"]}, "total": {"type": "number", "minimum": 0}, "lines": {"type": "array", "minItems": 1, "items": {"type": "object", "required": ["sku", "qty"], "properties": {"sku": {"type": "string", "pattern": "^SKU-[0-9]{2}$"}, "qty": {"type": "integer", "minimum": 1}}}}}}"#;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    on_big_stack(move || run(args))
}

fn run(args: Vec<String>) -> ExitCode {
    let mut work = PathBuf::from("doc-demo");
    let mut scene: Option<u32> = None;
    let mut shell = false;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--work" => match it.next() {
                Some(d) => work = PathBuf::from(d),
                None => return usage(),
            },
            "--scene" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n @ 1..=4) => scene = Some(n),
                _ => return usage(),
            },
            "shell" => shell = true,
            _ => return usage(),
        }
    }
    let result = if shell {
        run_shell(&work)
    } else {
        demo(&work, scene)
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("crossdb-doc-demo: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn heading(s: &str) {
    println!();
    println!("{BOLD}{CYAN}{s}{RESET}");
}

fn note(s: &str) {
    println!("{DIM}{s}{RESET}");
}

fn check(ok: bool, what: &str) -> bool {
    if ok {
        println!("   {GREEN}OK{RESET}   {what}");
    } else {
        println!("   {RED}FAIL{RESET} {what}");
    }
    ok
}

fn demo(work: &Path, scene: Option<u32>) -> Result<bool> {
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work)?;
    println!("{BOLD}CrossDB DB 18: documents{RESET}");
    let wanted = |n: u32| scene.is_none_or(|s| s == n);
    let mut ok = true;
    if wanted(1) {
        ok &= scene_storage(&work.join("data"))?;
    }
    let mut db = Db::new(work.join("spill"), 2);
    if wanted(2) || wanted(3) || wanted(4) {
        load(&mut db)?;
    }
    if wanted(2) {
        ok &= scene_documents(&mut db)?;
    }
    if wanted(3) {
        ok &= scene_indexes(&mut db)?;
    }
    if wanted(4) {
        ok &= scene_schema(&mut db)?;
    }
    println!();
    if ok {
        let what = if scene.is_some() {
            "The scene behaved as it should."
        } else {
            "All four scenes behaved as they should."
        };
        println!("{GREEN}{BOLD}{what}{RESET}");
    } else {
        println!("{RED}{BOLD}A scene did not behave as it should.{RESET}");
    }
    let _ = std::fs::remove_dir_all(work);
    Ok(ok)
}

// ---------------------------------------------------------------------------------------------------------------
// Scene 1: doc-binary storage on a real data directory.

fn open(dir: &Path) -> Result<Engine> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(NoopSink))?;
    let options = EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Ok(Engine::open(storage, None, options)?)
}

/// `orders(id INT64 PRIMARY KEY, body DOCUMENT)`, in 4 KiB pages (size class 12).
fn orders_def() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("body", Type::Document),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

/// How many pages of size class 12 are allocated: the first `ALLOC` page's count, which covers every page here.
fn allocated(engine: &Engine) -> Result<u32> {
    let r = engine.begin_read();
    let p = r.pages()?;
    Ok(match p.page(PageId::new(12, 0).ok_or("no page id")?)? {
        None => 0,
        Some(bytes) => AllocPage::trusted(&bytes[..]).allocated(),
    })
}

/// An order with `lines` lines.
fn order_doc(id: i64, lines: usize) -> Result<Document> {
    Ok(Document::parse(&order_json(id, lines))?)
}

fn order_json(id: i64, lines: usize) -> String {
    let k = id as usize;
    let mut ls = Vec::new();
    for i in 0..lines {
        ls.push(format!(
            r#"{{"sku": "SKU-{:02}", "qty": {}}}"#,
            (k * 7 + i * 5) % 12 + 1,
            (k + i * 3) % 9 + 1
        ));
    }
    let cents = (k * 7919) % 100_000;
    format!(
        r#"{{"customer": "{}", "status": "{}", "total": {}.{:02}, "lines": [{}], "tags": ["{}", "n{}"]}}"#,
        CUSTOMERS[k % CUSTOMERS.len()],
        STATUSES[k % STATUSES.len()],
        cents / 100,
        cents % 100,
        ls.join(", "),
        if k.is_multiple_of(4) { "rush" } else { "std" },
        k % 10
    )
}

fn scene_storage(dir: &Path) -> Result<bool> {
    heading("1. doc-binary storage: inline in the row, or in a chain of DOC pages");
    note(
        "orders(id INT64 PRIMARY KEY, body DOCUMENT) in 4 KiB pages, on a data directory with a write-ahead log.",
    );
    let mut ok = true;
    let small = order_doc(1, 3)?;
    let large = order_doc(2, 400)?;
    let (small_len, large_len) = (docbin::encode(&small).len(), docbin::encode(&large).len());
    let tid = {
        let engine = open(dir)?;
        let mut w = engine.begin_write()?;
        let t = Table::create(&mut w, orders_def(), vec![])?;
        w.commit()?;
        let before = allocated(&engine)?;
        let mut w = engine.begin_write()?;
        t.insert(
            &mut w,
            &[Some(Value::Int64(1)), Some(Value::Document(small.clone()))],
        )?;
        w.commit()?;
        let after_small = allocated(&engine)?;
        println!(
            "order 1: 3 lines, a {small_len}-byte doc-binary image: {} new pages",
            after_small - before
        );
        ok &= check(
            after_small == before,
            "the small order stays inline in its row's record: no DOC page",
        );
        let mut w = engine.begin_write()?;
        t.insert(
            &mut w,
            &[Some(Value::Int64(2)), Some(Value::Document(large.clone()))],
        )?;
        w.commit()?;
        let chain = allocated(&engine)? - after_small;
        println!("order 2: 400 lines, a {large_len}-byte doc-binary image: {chain} new pages");
        ok &= check(
            chain as usize >= large_len.div_ceil(4096),
            &format!(
                "the large order goes to a chain of {chain} DOC pages, and its row holds the chain's first page"
            ),
        );
        note("The engine is dropped without closing: a crash.");
        t.id()
    };
    let engine = open(dir)?;
    let r = engine.begin_read();
    let p = r.pages()?;
    let t = Table::open(&p, tid, orders_def(), vec![])?;
    let get = |id: i64| -> Result<Option<Document>> {
        Ok(t.get_by_key(&p, &[Some(Value::Int64(id))])?
            .and_then(|row| match row.values.into_iter().nth(1) {
                Some(Some(Value::Document(d))) => Some(d),
                _ => None,
            }))
    };
    ok &= check(
        get(1)?.as_ref() == Some(&small) && get(2)?.as_ref() == Some(&large),
        "reopened: recovery replayed the log, and both orders read back equal",
    );
    // A member lookup in the stored image: binary search on the member names, no decoding of the members before it.
    let image = docbin::encode(&get(2)?.ok_or("order 2 is missing")?);
    let root = DocRef::root(&image);
    let customer = root
        .get("customer")
        .and_then(|d| d.as_str())
        .unwrap_or_default();
    let line = root
        .get("lines")
        .and_then(|l| l.index(399))
        .map(|d| d.to_document().to_text())
        .unwrap_or_default();
    println!("order 2 members by name: customer = {customer:?}; lines[399] = {line}");
    ok &= check(
        customer == "initech" && line.contains("\"sku\""),
        "a member is found by its name and an element by its index, in the doc-binary/1 image",
    );
    Ok(ok)
}

// ---------------------------------------------------------------------------------------------------------------
// Scenes 2 to 4: CrossQL on the in-memory executor.

/// Prints a statement and its rows.
fn show(db: &mut Db, title: &str, sql: &str) -> Result<Outcome> {
    println!("{BOLD}{title}{RESET}");
    println!("{DIM}{sql}{RESET}");
    let o = db.run(sql)?;
    if !o.names.is_empty() {
        print!("{}", table(&o.names, &o.rows, 8));
    }
    Ok(o)
}

/// The tables scenes 2 to 4 use: `orders` and an unindexed copy, `orders_plain`, each with [`ORDERS`] orders.
fn load(db: &mut Db) -> Result<()> {
    db.run_all(&[
        "SET SESSION SCAN POLICY ALLOW",
        "CREATE TABLE orders (id BIGINT PRIMARY KEY, doc DOCUMENT NOT NULL)",
        "CREATE TABLE orders_plain (id BIGINT PRIMARY KEY, doc DOCUMENT NOT NULL)",
    ])?;
    for chunk in (1..=ORDERS).collect::<Vec<_>>().chunks(50) {
        let rows: Vec<String> = chunk
            .iter()
            .map(|&k| {
                format!(
                    "({k}, '{}'::DOCUMENT)",
                    order_json(k, (k as usize % 3) + 1).replace('\'', "''")
                )
            })
            .collect();
        for t in ["orders", "orders_plain"] {
            db.run(&format!("VALUES {} |> INSERT INTO {t}", rows.join(", ")))?;
        }
    }
    Ok(())
}

fn scene_documents(db: &mut Db) -> Result<bool> {
    heading("2. Documents in pipe CrossQL: NAVIGATE, HAS and building documents");
    note(&format!(
        "orders(id BIGINT PRIMARY KEY, doc DOCUMENT NOT NULL) holds {ORDERS} generated orders."
    ));
    let mut ok = true;
    let o = show(
        db,
        "NAVIGATE ... AS type: scalars out of each document",
        "FROM orders |> WHERE id <= 4 |> ORDER BY id \
         |> SELECT id, doc NAVIGATE customer AS TEXT AS customer, doc NAVIGATE total AS DECIMAL(12, 2) AS total",
    )?;
    ok &= check(
        o.rows.len() == 4 && o.rows[0][1] == "globex",
        "four orders, customer and total read from their documents",
    );
    let o = show(
        db,
        "NAVIGATE without a type: one item as it is, several as an array",
        "FROM orders |> WHERE id BETWEEN 1 AND 3 |> ORDER BY id |> SELECT id, doc NAVIGATE lines[*].sku AS skus",
    )?;
    // Order k has k mod 3 + 1 lines: orders 1 and 2 have several SKUs, order 3 one.
    ok &= check(
        o.rows.len() == 3
            && o.rows[0][1].starts_with('[')
            && o.rows[1][1].starts_with('[')
            && !o.rows[2][1].starts_with('['),
        "orders 1 and 2's SKUs as an array, order 3's one SKU as it is",
    );
    let o = show(
        db,
        "HAS with a filter: the first 30 orders with a line of 9 units",
        "FROM orders |> WHERE id <= 30 AND doc HAS lines[* WHERE qty = 9] |> ORDER BY id \
         |> SELECT id, doc NAVIGATE lines[* WHERE qty = 9] AS big",
    )?;
    // The generator gives line i of order k a quantity of (k + 3i) mod 9 + 1, with k mod 3 + 1 lines.
    let want: Vec<String> = (1..=30usize)
        .filter(|k| (0..k % 3 + 1).any(|i| (k + 3 * i) % 9 == 8))
        .map(|k| k.to_string())
        .collect();
    let got: Vec<String> = o.rows.iter().map(|r| r[0].clone()).collect();
    ok &= check(
        got == want && o.rows.iter().all(|r| r[1].contains("\"qty\":9")),
        &format!(
            "the {} orders the generator gave a line of 9 units, with those lines",
            want.len()
        ),
    );
    let o = show(
        db,
        "array_agg and a record literal: a document built from rows",
        "FROM orders |> WHERE id <= 10 |> EXTEND doc NAVIGATE customer AS TEXT AS c \
         |> AGGREGATE array_agg(id ORDER BY id)::DOCUMENT AS ids GROUP BY c |> ORDER BY c \
         |> SELECT {customer: c, orders: ids}::DOCUMENT AS summary",
    )?;
    ok &= check(
        o.rows.len() == CUSTOMERS.len() && o.rows.iter().all(|r| r[0].contains("\"orders\"")),
        "one summary document per customer",
    );
    Ok(ok)
}

/// The predicates scene 3 runs, with the index and access each must use.
const INDEXED: &[(&str, &str, &str, &str)] = &[
    (
        "orders holding SKU-07 (a path index on lines[*].sku)",
        "doc HAS lines[*].sku[* WHERE @ = 'SKU-07']",
        "orders_sku",
        "index-seek",
    ),
    (
        "orders of 900.00 or more (a path index on total)",
        "doc NAVIGATE total AS DECIMAL(12, 2) >= 900",
        "orders_total",
        "index-range",
    ),
    (
        "acme's orders (the inverted index, a lax path)",
        "doc HAS customer[* WHERE @ = 'acme']",
        "orders_doc",
        "index-seek",
    ),
    (
        "rush orders (the inverted index, a strict path)",
        "doc HAS STRICT tags[* WHERE @ = 'rush']",
        "orders_doc",
        "index-seek",
    ),
];

/// The stored paths the lax `customer[*]` can match: `customer` and `customer[*]`, each also under a root array
/// element (lax mode unwraps an array at each member step).
const LAX_SEEKS: usize = 4;

const INDEXES: &[&str] = &[
    "CREATE INDEX orders_sku ON orders (doc NAVIGATE lines[*].sku AS TEXT)",
    "CREATE INDEX orders_total ON orders (doc NAVIGATE total AS DECIMAL(12, 2))",
    "CREATE INVERTED INDEX orders_doc ON orders (doc)",
];

fn sorted(mut rows: Vec<Vec<String>>) -> Vec<Vec<String>> {
    rows.sort();
    rows
}

fn scene_indexes(db: &mut Db) -> Result<bool> {
    heading("3. Path and inverted indexes");
    let mut ok = true;
    db.run("SET SESSION SCAN POLICY FORBID")?;
    note("SET SESSION SCAN POLICY FORBID: a query that would read a whole table is refused.");
    let q = format!("FROM orders |> WHERE {} |> SELECT id", INDEXED[0].1);
    println!("{DIM}{q}{RESET}");
    match db.run(&q) {
        Err(e) => {
            println!("{e}");
            ok &= check(
                e.code == "CQ-PLAN-0001",
                "with no index on the path, the query is a refused full scan",
            );
        }
        Ok(_) => ok &= check(false, "the query is refused"),
    }
    for ddl in INDEXES {
        println!("{DIM}{ddl}{RESET}");
        db.run(ddl)?;
    }
    for (title, pred, index, access) in INDEXED {
        println!();
        println!("{BOLD}{title}{RESET}");
        let q = format!("FROM orders |> WHERE {pred} |> ORDER BY id |> SELECT id");
        println!("{DIM}{q}{RESET}");
        let o = db.run(&q)?;
        for l in plan_lines(&o.plan) {
            println!("  {l}");
        }
        let read = o.reads().next();
        ok &= check(
            read.is_some_and(|r| {
                r.index.as_deref() == Some(*index) && r.access.as_deref() == Some(*access)
            }),
            &format!("read through {index} with an {access}"),
        );
        db.run("SET SESSION SCAN POLICY ALLOW")?;
        let full = db.run(&format!(
            "FROM orders_plain |> WHERE {pred} |> ORDER BY id |> SELECT id"
        ))?;
        db.run("SET SESSION SCAN POLICY FORBID")?;
        let ids: Vec<&str> = o.rows.iter().map(|r| r[0].as_str()).collect();
        println!(
            "{} orders: {}{}",
            ids.len(),
            ids.iter().take(12).copied().collect::<Vec<_>>().join(", "),
            if ids.len() > 12 { ", ..." } else { "" }
        );
        ok &= check(
            !o.rows.is_empty() && sorted(o.rows.clone()) == sorted(full.rows),
            "the same rows as a full scan of the unindexed copy",
        );
    }
    let mut seeks = |pred: &str| -> Result<usize> {
        let o = db.run(&format!("EXPLAIN FROM orders |> WHERE {pred} |> SELECT id"))?;
        Ok(o.reads()
            .find_map(|r| r.seeks.as_ref())
            .map_or(0, |s| s.split(", ").count()))
    };
    let (lax, strict) = (seeks(INDEXED[2].1)?, seeks(INDEXED[3].1)?);
    println!("seeks: {lax} for the lax path customer[*], {strict} for the strict path tags[*]");
    ok &= check(
        lax == LAX_SEEKS && strict == 1,
        "the lax path seeks every stored path it can match; the strict one seeks one",
    );
    db.run("SET SESSION SCAN POLICY ALLOW")?;
    Ok(ok)
}

fn scene_schema(db: &mut Db) -> Result<bool> {
    heading("4. JSON Schema: a column checked against a registered schema");
    let mut ok = true;
    let create = format!("CREATE JSON SCHEMA '{}'", SCHEMA.replace('\'', "''"));
    println!("{DIM}CREATE JSON SCHEMA '{{\"$id\": \"{SCHEMA_ID}\", ...}}'{RESET}");
    db.run(&create)?;
    let ddl = format!(
        "CREATE TABLE checked_orders (id BIGINT PRIMARY KEY, doc DOCUMENT NOT NULL JSON SCHEMA '{SCHEMA_ID}')"
    );
    println!("{DIM}{ddl}{RESET}");
    db.run(&ddl)?;
    let good = format!(
        "VALUES (1, '{}'::DOCUMENT) |> INSERT INTO checked_orders",
        order_json(1, 2)
    );
    println!("{DIM}{good}{RESET}");
    let o = db.run(&good)?;
    ok &= check(o.affected == Some(1), "a valid order is inserted");
    let bad = r#"VALUES (2, '{"customer": "acme", "status": "open", "total": 5, "lines": [{"sku": "SKU-01", "qty": 0}]}'::DOCUMENT) |> INSERT INTO checked_orders"#;
    println!("{DIM}{bad}{RESET}");
    match db.run(bad) {
        Err(e) => {
            println!("{e}");
            ok &= check(
                e.code == "CQ-DML-0009" && e.sqlstate.as_deref() == Some("23514"),
                "an order with a quantity of 0 is refused with CQ-DML-0009 (23514)",
            );
        }
        Ok(_) => ok &= check(false, "the invalid order is refused"),
    }
    let n = db.run("FROM checked_orders |> AGGREGATE count(*) AS n")?;
    ok &= check(
        n.rows == vec![vec!["1".to_owned()]],
        "the refused statement changed nothing: one row",
    );
    let o = show(
        db,
        "JSON_SCHEMA_VALID over the generated orders",
        &format!(
            "FROM orders |> EXTEND JSON_SCHEMA_VALID('{SCHEMA_ID}', doc) AS valid \
             |> AGGREGATE count(*) AS n GROUP BY valid |> ORDER BY valid |> SELECT valid, n"
        ),
    )?;
    ok &= check(
        o.rows == vec![vec!["true".to_owned(), ORDERS.to_string()]],
        "every generated order matches the schema",
    );
    let drop = format!("DROP JSON SCHEMA '{SCHEMA_ID}'");
    println!("{DIM}{drop}{RESET}");
    match db.run(&drop) {
        Err(e) => {
            println!("{e}");
            ok &= check(
                e.code == "CQ-DDL-0008",
                "a schema a column declares can't be dropped: CQ-DDL-0008",
            );
        }
        Ok(_) => ok &= check(false, "the schema in use is not dropped"),
    }
    Ok(ok)
}

// ---------------------------------------------------------------------------------------------------------------
// The shell.

const SHELL_HELP: &str = "Tables: orders (with path indexes orders_sku and orders_total and the inverted index
orders_doc) and orders_plain (no indexes), 300 orders each; checked_orders, checked against the JSON Schema
'urn:crossdock:order'. The session starts with SCAN POLICY ALLOW.
Try: FROM orders |> WHERE doc HAS lines[*].sku[* WHERE @ = 'SKU-03'] |> SELECT id;";

fn run_shell(work: &Path) -> Result<bool> {
    std::fs::create_dir_all(work)?;
    let mut db = Db::new(work.join("spill"), 2);
    load(&mut db)?;
    db.run_all(INDEXES)?;
    db.run(&format!(
        "CREATE JSON SCHEMA '{}'",
        SCHEMA.replace('\'', "''")
    ))?;
    db.run(&format!(
        "CREATE TABLE checked_orders (id BIGINT PRIMARY KEY, doc DOCUMENT NOT NULL JSON SCHEMA '{SCHEMA_ID}')"
    ))?;
    let mut shell = Shell::new(db, "doc");
    shell.help = SHELL_HELP.to_owned();
    let tty = std::io::stdin().is_terminal();
    println!("{BOLD}CrossDB DB 18 documents shell{RESET}");
    println!("{}", shell.help_text());
    shell.run(std::io::stdin().lock(), &mut std::io::stdout(), !tty)?;
    let _ = std::fs::remove_dir_all(work);
    Ok(true)
}
