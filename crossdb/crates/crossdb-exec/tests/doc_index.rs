//! CrossQL reads through path and inverted indexes (DB 18 decisions 278 to 282, 287 and 288) on the executor's
//! in-memory tables: every query gives the same rows with the indexes as without them, across the documents lax
//! mode unwraps arrays in, and the indexes follow inserts, updates and deletes.
#![forbid(unsafe_code)]

mod common;

use std::sync::Arc;

use common::{Db, change, plan_ops, q, sorted, try_change};

const PLAIN: &str = "CREATE TABLE t (id BIGINT PRIMARY KEY, doc DOCUMENT)";

const INDEXED: &str = "CREATE TABLE t (id BIGINT PRIMARY KEY, doc DOCUMENT);
CREATE INDEX t_sku ON t (doc NAVIGATE lines[*].sku AS TEXT);
CREATE INDEX t_total ON t (doc NAVIGATE total AS DECIMAL(12, 2) DESC);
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
        change(
            db,
            &format!("VALUES ({i}, '{d}'::DOCUMENT) |> INSERT INTO t"),
        );
    }
    change(
        db,
        &format!("VALUES ({}, NULL) |> INSERT INTO t", DOCS.len()),
    );
}

fn both() -> (Arc<Db>, Arc<Db>) {
    let plain = Db::new(PLAIN);
    let indexed = Db::new(INDEXED);
    load(&plain);
    load(&indexed);
    (plain, indexed)
}

/// The predicates the indexes answer, with the access each is read through (JAM-1057 decisions 25df and 25dl): an
/// inverted index answers `HAS P[* WHERE @ = 'text']`, seeking the string, the number whose text it is and the
/// boolean; a path index answers `NAVIGATE P AS T op v` and `HAS P[* WHERE @ op literal]` on its own path and type.
const CASES: &[(&str, &str)] = &[
    ("doc HAS a[* WHERE @ = 'x']", "index-seek"),
    ("doc HAS a.b[* WHERE @ = 'x']", "index-seek"),
    ("doc HAS a[*][* WHERE @ = 'x']", "index-seek"),
    ("doc HAS a[*].b[* WHERE @ = 'x']", "index-seek"),
    ("doc HAS n[* WHERE @ = '10']", "index-seek"),
    ("doc HAS n[* WHERE '-3' = @]", "index-seek"),
    ("doc HAS t[* WHERE @ = 'true']", "index-seek"),
    ("doc HAS lines[*].sku[* WHERE @ = 'A-1']", "index-seek"),
    ("doc HAS lines.sku[* WHERE @ = 'C-3']", "index-seek"),
    ("doc NAVIGATE total AS DECIMAL(12, 2) > 100", "index-range"),
    ("doc NAVIGATE total AS DECIMAL(12, 2) <= 99", "index-range"),
    ("99 <= doc NAVIGATE total AS DECIMAL(12, 2)", "index-range"),
    ("doc NAVIGATE total AS DECIMAL(12, 2) = 120.5", "index-seek"),
];

fn ids(db: &Arc<Db>, pred: &str) -> Vec<common::Row> {
    sorted(q(db, &format!("FROM t |> WHERE {pred} |> SELECT id")))
}

#[test]
fn every_indexed_read_gives_the_rows_a_full_scan_gives() {
    let (plain, indexed) = both();
    for (pred, access) in CASES {
        let sql = format!("FROM t |> WHERE {pred} |> SELECT id");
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
            r#"FROM t |> WHERE id = 0 |> UPDATE SET doc = '{"a":"z","lines":[{"sku":"A-1"}],"total":7}'::DOCUMENT"#,
        );
        change(db, "FROM t |> WHERE id = 15 |> DELETE");
        change(
            db,
            r#"VALUES (100, '{"a":[["x"]],"n":11}'::DOCUMENT) |> INSERT INTO t"#,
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
    let before = sorted(q(&indexed, "FROM t |> SELECT id"));
    let e = try_change(
        &indexed,
        r#"VALUES (200, '{"total":1}'::DOCUMENT), (201, '{"total":"many"}'::DOCUMENT) |> INSERT INTO t"#,
    )
    .unwrap_err();
    assert_eq!(e.sqlstate, "2203G", "{e}");
    assert_eq!(sorted(q(&indexed, "FROM t |> SELECT id")), before);
    assert!(ids(&indexed, "doc NAVIGATE total AS DECIMAL(12, 2) = 1").is_empty());
}
