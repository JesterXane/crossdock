//! CrossQL reads through path and inverted indexes (DB 18 decisions 278 to 282, 287 and 288) on the executor's
//! in-memory tables: every query gives the same rows with the indexes as without them, across the documents lax
//! mode unwraps arrays in, and the indexes follow inserts, updates and deletes.
#![forbid(unsafe_code)]

mod common;

use std::sync::Arc;

use common::{Db, change, plan_ops, q, sorted, try_change};

const PLAIN: &str = "CREATE TABLE t (id BIGINT PRIMARY KEY, doc DOCUMENT)";

const INDEXED: &str = "CREATE TABLE t (id BIGINT PRIMARY KEY, doc DOCUMENT);
CREATE INDEX t_sku ON t (doc PATH '$.lines[*].sku' AS TEXT);
CREATE INDEX t_total ON t (doc PATH '$.total' AS DECIMAL(12, 2) DESC);
CREATE INVERTED INDEX t_doc ON t (doc);";

/// Documents lax mode reads in every way it can: scalars, arrays, nested arrays, a root array, numbers of
/// several scales and one past 38 digits, a number as a string, a boolean and a NULL document.
const DOCS: &[&str] = &[
    r#"{"a":"x"}"#,
    r#"{"a":["x","y"]}"#,
    r#"{"a":[["x"]]}"#,
    r#"[{"a":"x"}]"#,
    r#"{"a":{"b":"x"}}"#,
    r#"{"a":[{"b":"x"}]}"#,
    r#"{"a":[[{"b":"x"}]]}"#,
    r#"{"a":[[["x"]]]}"#,
    r#"[[{"a":"x"}]]"#,
    r#"{"n":10}"#,
    r#"{"n":10.50}"#,
    r#"{"n":1e50}"#,
    r#"{"n":-3}"#,
    r#"{"n":"10"}"#,
    r#"{"n":12345678901234567890123456789012345678901}"#,
    r#"{"t":true}"#,
    r#"{"lines":[{"sku":"A-1","qty":5},{"sku":"B-2","qty":12}],"total":120.5}"#,
    r#"{"lines":[{"sku":"A-1","qty":30}],"total":99}"#,
    r#"{"lines":{"sku":"C-3","qty":1},"total":5}"#,
];

fn load(db: &Arc<Db>) {
    for (i, d) in DOCS.iter().enumerate() {
        change(db, &format!("INSERT INTO t VALUES ({i}, JSON('{d}'))"));
    }
    change(db, &format!("INSERT INTO t VALUES ({}, NULL)", DOCS.len()));
}

fn both() -> (Arc<Db>, Arc<Db>) {
    let plain = Db::new(PLAIN);
    let indexed = Db::new(INDEXED);
    load(&plain);
    load(&indexed);
    (plain, indexed)
}

/// The predicates the indexes answer, with the index each is read through.
const CASES: &[(&str, &str)] = &[
    (r#"JSON_EXISTS(doc, '$.a ? (@ == "x")')"#, "index-seek"),
    (r#"JSON_EXISTS(doc, '$.a.b ? (@ == "x")')"#, "index-seek"),
    (r#"JSON_EXISTS(doc, '$.a[*] ? (@ == "x")')"#, "index-seek"),
    (r#"JSON_EXISTS(doc, '$.a[*].b ? (@ == "x")')"#, "index-seek"),
    (
        r#"JSON_EXISTS(doc, 'strict $.a ? (@ == "x")')"#,
        "index-seek",
    ),
    (
        r#"JSON_EXISTS(doc, 'strict $.a[*] ? (@ == "x")')"#,
        "index-seek",
    ),
    ("JSON_EXISTS(doc, '$.n ? (@ > 5)')", "index-range"),
    ("JSON_EXISTS(doc, '$.n ? (@ >= 10.5)')", "index-range"),
    ("JSON_EXISTS(doc, '$.n ? (@ < 0)')", "index-range"),
    ("JSON_EXISTS(doc, '$.n ? (10 < @)')", "index-range"),
    ("JSON_EXISTS(doc, '$.n ? (@ == 10)')", "index-seek"),
    ("JSON_EXISTS(doc, '$.n ? (@ == 10.0)')", "index-seek"),
    (
        "JSON_EXISTS(doc, '$.n ? (@ == 12345678901234567890123456789012345678901)')",
        "index-seek",
    ),
    (
        "JSON_EXISTS(doc, '$.n ? (@ > 12345678901234567890123456789012345678900)')",
        "index-range",
    ),
    ("JSON_EXISTS(doc, '$.t ? (@ == true)')", "index-seek"),
    (r#"JSON_EXISTS(doc, '$.n ? (@ == "10")')"#, "index-seek"),
    (
        r#"JSON_EXISTS(doc, '$.lines[*].sku ? (@ == "A-1")')"#,
        "index-seek",
    ),
    (
        r#"JSON_EXISTS(doc, '$.lines.sku ? (@ == "C-3")')"#,
        "index-seek",
    ),
    ("JSON_EXISTS(doc, '$.lines.qty ? (@ > 10)')", "index-range"),
    ("JSON_EXISTS(doc, '$.total ? (@ > 100)')", "index-range"),
    ("JSON_EXISTS(doc, '$.total ? (@ <= 99)')", "index-range"),
    (
        "JSON_VALUE(doc, '$.total' RETURNING DECIMAL(12, 2)) >= 99",
        "index-range",
    ),
    (
        "JSON_VALUE(doc, '$.total' RETURNING DECIMAL(12, 2)) = 120.5",
        "index-seek",
    ),
];

fn ids(db: &Arc<Db>, pred: &str) -> Vec<common::Row> {
    sorted(q(db, &format!("SELECT id FROM t WHERE {pred}")))
}

#[test]
fn every_indexed_read_gives_the_rows_a_full_scan_gives() {
    let (plain, indexed) = both();
    for (pred, access) in CASES {
        let sql = format!("SELECT id FROM t WHERE {pred}");
        let ops = plan_ops(&indexed, &sql);
        assert!(
            ops.iter().any(|o| o == &format!("Scan {access}")),
            "{pred}: {ops:?}"
        );
        assert!(
            plan_ops(&plain, &sql).iter().any(|o| o == "Scan full-scan"),
            "{pred}"
        );
        let want = ids(&plain, pred);
        assert!(!want.is_empty(), "{pred} finds no row: a weak case");
        assert_eq!(ids(&indexed, pred), want, "{pred}");
    }
}

#[test]
fn the_indexes_follow_updates_and_deletes() {
    let (plain, indexed) = both();
    for db in [&plain, &indexed] {
        change(
            db,
            r#"UPDATE t SET doc = JSON('{"a":"z","lines":[{"sku":"A-1"}],"total":7}') WHERE id = 0"#,
        );
        change(db, "DELETE FROM t WHERE id = 15");
        change(
            db,
            r#"INSERT INTO t VALUES (100, JSON('{"a":[["x"]],"n":11}'))"#,
        );
    }
    for (pred, _) in CASES {
        assert_eq!(ids(&indexed, pred), ids(&plain, pred), "{pred}");
    }
}

/// Decision 201: a value the path index's type can't hold fails the statement (CQ-DOC-0005), which changes nothing.
#[test]
fn an_unconvertible_value_fails_the_write_and_changes_nothing() {
    let (_, indexed) = both();
    let before = sorted(q(&indexed, "SELECT id FROM t"));
    let e = try_change(
        &indexed,
        r#"INSERT INTO t VALUES (200, JSON('{"total":1}')), (201, JSON('{"total":"many"}'))"#,
    )
    .unwrap_err();
    assert_eq!(e.sqlstate, "2203G", "{e}");
    assert_eq!(sorted(q(&indexed, "SELECT id FROM t")), before);
    assert!(ids(&indexed, "JSON_EXISTS(doc, '$.total ? (@ == 1)')").is_empty());
}
