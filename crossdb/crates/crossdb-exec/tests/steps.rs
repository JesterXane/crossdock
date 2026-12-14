//! The pipe steps JAM-1057 builds in the executor (decisions 25ci, 25cj, 25cl to 25co): `TRUNCATE`, `ASSERT`, `IF`,
//! `UNNEST` and `RECURSIVE UNION`, through the parser, binder, lowering, planner and executor.
#![forbid(unsafe_code)]

mod common;

use std::sync::Arc;

use common::*;
use crossdb_types::value::Value;

const SCHEMA: &str = "
CREATE TABLE parts (id INT64 PRIMARY KEY, sku TEXT NOT NULL, tags INT32 ARRAY, doc DOCUMENT);
CREATE TABLE orders (id INT64 PRIMARY KEY, part INT64 REFERENCES parts (id));
CREATE INDEX orders_part ON orders (part);
CREATE TABLE edges (src INT64 NOT NULL, dst INT64 NOT NULL, PRIMARY KEY (src, dst));
CREATE TABLE loose (id INT64 PRIMARY KEY, note TEXT)";

fn db() -> Arc<Db> {
    let db = Db::new(SCHEMA);
    change(
        &db,
        "VALUES (1, 'a', [10, 20], CAST('[{\"q\": 1}, {\"q\": 2}]' AS DOCUMENT)), \
                (2, 'b', CAST([] AS INT32 ARRAY), CAST('{\"q\": 3}' AS DOCUMENT)), \
                (3, 'c', NULL, NULL) \
         |> INSERT INTO parts",
    );
    change(
        &db,
        "VALUES (1, 2), (2, 3), (3, 1), (3, 4) |> INSERT INTO edges",
    );
    change(
        &db,
        "VALUES (1, 'x'), (2, 'y'), (3, NULL) |> INSERT INTO loose",
    );
    db
}

fn code(db: &Arc<Db>, sql: &str) -> &'static str {
    try_q(db, sql).expect_err(sql).code
}

#[test]
fn truncate_removes_every_row_and_counts_them() {
    let db = db();
    assert_eq!(change(&db, "TRUNCATE loose"), 3);
    assert_eq!(
        q(&db, "FROM loose |> SELECT id"),
        Vec::<Vec<Option<Value>>>::new()
    );
    assert_eq!(change(&db, "TRUNCATE TABLE loose"), 0);
    // A table another table's foreign key references is refused at bind (decision 25cl), even with no
    // referencing rows.
    let e = try_change(&db, "TRUNCATE parts").expect_err("referenced");
    assert!(e.message.contains("Dml0012"), "{}", e.message);
    assert_eq!(
        q(&db, "FROM parts |> AGGREGATE COUNT(*) AS n"),
        vec![vec![l(3)]]
    );
}

#[test]
fn assert_passes_rows_through_or_fails_with_its_payload() {
    let db = db();
    assert_eq!(
        q(
            &db,
            "FROM loose |> ASSERT id > 0 |> ORDER BY id |> SELECT id"
        ),
        vec![vec![l(1)], vec![l(2)], vec![l(3)]]
    );
    let e = try_q(&db, "FROM loose |> ASSERT id < 3, 'too big:', id").expect_err("assert");
    assert_eq!((e.code, e.sqlstate), ("CQ-PIPE-0004", "P0004"));
    assert_eq!(e.message, "too big: 3");
    // NULL fails too; with no payload the message is fixed.
    let e = try_q(&db, "FROM loose |> ASSERT note IS NOT NULL OR NULL").expect_err("null");
    assert_eq!(e.message, "assertion failed");
}

#[test]
fn if_runs_the_first_true_branch() {
    let db = db();
    let n = |sql: &str| q(&db, sql).len();
    assert_eq!(n("FROM loose |> IF TRUE THEN (|> LIMIT 1)"), 1);
    assert_eq!(n("FROM loose |> IF FALSE THEN (|> LIMIT 1)"), 3);
    assert_eq!(
        n(
            "FROM loose |> IF FALSE THEN (|> LIMIT 1) ELSEIF NOT FALSE THEN (|> LIMIT 2) ELSE (|> LIMIT 0)"
        ),
        2
    );
    assert_eq!(
        n("FROM loose |> IF FALSE THEN (|> LIMIT 1) ELSE (|> WHERE id = 3)"),
        1
    );
}

#[test]
fn unnest_gives_one_row_per_element() {
    let db = db();
    assert_eq!(
        q(
            &db,
            "FROM parts |> UNNEST tags AS tag WITH ORDINALITY AS n |> ORDER BY id, n |> SELECT id, tag, n"
        ),
        vec![vec![l(1), i(10), l(1)], vec![l(1), i(20), l(2)]]
    );
    // OUTER keeps the empty and the NULL array, with NULLs.
    assert_eq!(
        q(
            &db,
            "FROM parts |> OUTER UNNEST tags AS tag |> ORDER BY id, tag |> SELECT id, tag"
        ),
        vec![
            vec![l(1), i(10)],
            vec![l(1), i(20)],
            vec![l(2), None],
            vec![l(3), None]
        ]
    );
    assert_eq!(
        q(
            &db,
            "FROM parts |> WHERE id = 1 |> UNNEST doc AS d WITH ORDINALITY AS n \
             |> ORDER BY n |> SELECT n, d NAVIGATE q AS INT32 AS q"
        ),
        vec![vec![l(1), i(1)], vec![l(2), i(2)]]
    );
    // A document that isn't an array is CQ-DOC-0004 (decision 25co); a NULL one is missing.
    assert_eq!(
        code(&db, "FROM parts |> WHERE id = 2 |> UNNEST doc AS d"),
        "CQ-DOC-0004"
    );
    assert!(q(&db, "FROM parts |> WHERE id = 3 |> UNNEST doc AS d").is_empty());
}

#[test]
fn recursive_union_runs_until_a_round_adds_nothing() {
    let db = db();
    assert_eq!(
        q(
            &db,
            "VALUES (1 AS n) |> RECURSIVE UNION ALL (FROM r |> WHERE n < 5 |> SELECT n + 1 AS n) AS r \
             |> ORDER BY n |> SELECT n"
        ),
        (1..=5).map(|n| vec![i(n)]).collect::<Vec<_>>()
    );
    // Reachability over a cycle ends under DISTINCT: 1 reaches 2, 3, 1 again and 4.
    assert_eq!(
        q(
            &db,
            "VALUES (CAST(1 AS INT64) AS v) \
             |> RECURSIVE UNION DISTINCT (FROM r |> JOIN edges ON edges.src = r.v |> SELECT edges.dst AS v) AS r \
             |> ORDER BY v |> SELECT v"
        ),
        (1..=4).map(|n| vec![l(n)]).collect::<Vec<_>>()
    );
}
