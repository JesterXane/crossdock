//! Wide-column tables through CrossQL (DB 18 decisions 54 and 257 to 268): `CREATE TABLE ... WITH (MODEL =
//! WIDE_COLUMN [, MAX_VERSIONS = n])` bound into the catalog and lowered with the IR's `model(wide-column)` and
//! `max-versions(n)`; `|> VERSIONS n` keeps the newest cells of each (row key, qualifier); `MAX_VERSIONS` trims the
//! oldest cells on insert.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

mod common;

use common::*;
use crossdb_catalog::{Catalog, Ident, Name, TableModel};

const SCHEMA: &str = "CREATE TABLE metrics (host TEXT, metric TEXT, taken TIMESTAMP, reading BIGINT, \
                      PRIMARY KEY (host, metric, taken DESC)) WITH (MODEL = WIDE_COLUMN)";

fn cells(db: &std::sync::Arc<Db>, table: &str) {
    let mut values = Vec::new();
    for (host, metric) in [("h1", "cpu"), ("h1", "mem"), ("h2", "cpu")] {
        for minute in 0..5 {
            values.push(format!(
                "('{host}', '{metric}', TIMESTAMP '2026-12-14 10:0{minute}:00', {})",
                minute * 10
            ));
        }
    }
    let sql = format!("VALUES {} |> INSERT INTO {table}", values.join(", "));
    assert_eq!(change(db, &sql), 15);
}

#[test]
fn the_catalog_and_the_ir_carry_the_model_and_the_key_order() {
    let db = Db::new(SCHEMA);
    let t = db
        .cat
        .table(&Name::new(vec![Ident::new("metrics")]))
        .unwrap();
    assert_eq!(t.model, TableModel::WideColumn { max_versions: None });
    let pk = t.primary_key.as_ref().unwrap();
    assert_eq!(pk.columns, vec![0, 1, 2]);
    assert_eq!(pk.descending, vec![false, false, true]);
    let ir = ir_text(
        &db,
        "CREATE TABLE cf (r TEXT, q TEXT, v TIMESTAMP WITH TIME ZONE, x DOCUMENT, \
         PRIMARY KEY (r ASC, q, v DESC)) WITH (MODEL = WIDE_COLUMN, MAX_VERSIONS = 3)",
    );
    assert!(ir.contains(" model(wide-column) max-versions(3)"), "{ir}");
    assert!(ir.contains("PRIMARY KEY (r ASC, q, v DESC)"), "{ir}");
}

#[test]
fn versions_keeps_the_newest_cells_of_each_row_key_and_qualifier() {
    let db = Db::new(SCHEMA);
    cells(&db, "metrics");
    let newest = "FROM metrics |> WHERE host = 'h1' |> VERSIONS 2 |> SELECT metric, reading \
                  |> ORDER BY metric, reading";
    assert_eq!(
        q(&db, newest),
        vec![
            vec![t("cpu"), l(30)],
            vec![t("cpu"), l(40)],
            vec![t("mem"), l(30)],
            vec![t("mem"), l(40)],
        ]
    );
    // The row key's cells are read through the primary key, not a full scan.
    let plan = plan_ops(&db, newest);
    assert!(
        plan.iter().any(|o| o.starts_with("Scan index-")),
        "{plan:?}"
    );
    let all = "FROM metrics |> VERSIONS 1 |> SELECT host, metric, reading |> ORDER BY host, metric";
    assert_eq!(
        q(&db, all),
        vec![
            vec![t("h1"), t("cpu"), l(40)],
            vec![t("h1"), t("mem"), l(40)],
            vec![t("h2"), t("cpu"), l(40)],
        ]
    );
    // VERSIONS 0 keeps nothing and VERSIONS NULL keeps every cell, as LIMIT does (decision 268).
    assert!(q(&db, "FROM metrics |> VERSIONS 0").is_empty());
    assert_eq!(
        q(&db, "FROM metrics |> VERSIONS NULL |> AGGREGATE COUNT(*)"),
        vec![vec![l(15)]]
    );
    let e = try_q(&db, "FROM metrics |> VERSIONS -1").unwrap_err();
    assert!(e.to_string().contains("CQ-RUN-0016"), "{e}");
}

#[test]
fn versions_needs_a_wide_column_tables_rows() {
    let db = Db::new(
        "CREATE TABLE metrics (host TEXT, metric TEXT, taken TIMESTAMP, reading BIGINT, \
         PRIMARY KEY (host, metric, taken DESC)) WITH (MODEL = WIDE_COLUMN); \
         CREATE TABLE plain (k BIGINT PRIMARY KEY, v TEXT)",
    );
    for sql in [
        "FROM plain |> VERSIONS 1",
        "FROM metrics |> SELECT host, metric, taken |> VERSIONS 1",
        "FROM metrics |> ORDER BY taken |> VERSIONS 1",
    ] {
        let e = try_q(&db, sql).unwrap_err();
        assert!(format!("{e:?}").contains("Pipe0009"), "{sql}: {e}");
    }
}

#[test]
fn max_versions_deletes_the_oldest_cells_on_insert() {
    let db = Db::new(
        "CREATE TABLE metrics (host TEXT, metric TEXT, taken TIMESTAMP, reading BIGINT, \
         PRIMARY KEY (host, metric, taken DESC)) WITH (MODEL = WIDE_COLUMN, MAX_VERSIONS = 2)",
    );
    cells(&db, "metrics");
    let all = "FROM metrics |> SELECT host, metric, reading |> ORDER BY host, metric, reading";
    assert_eq!(
        q(&db, all),
        vec![
            vec![t("h1"), t("cpu"), l(30)],
            vec![t("h1"), t("cpu"), l(40)],
            vec![t("h1"), t("mem"), l(30)],
            vec![t("h1"), t("mem"), l(40)],
            vec![t("h2"), t("cpu"), l(30)],
            vec![t("h2"), t("cpu"), l(40)],
        ]
    );
    // A cell older than the two kept is inserted and at once trimmed; a newer one pushes out the oldest.
    change(
        &db,
        "VALUES ('h1', 'cpu', TIMESTAMP '2026-12-14 09:00:00', -1) |> INSERT INTO metrics",
    );
    change(
        &db,
        "VALUES ('h2', 'cpu', TIMESTAMP '2026-12-14 11:00:00', 99) |> INSERT INTO metrics",
    );
    assert_eq!(
        q(
            &db,
            "FROM metrics |> WHERE metric = 'cpu' |> SELECT host, reading |> ORDER BY host, reading"
        ),
        vec![
            vec![t("h1"), l(30)],
            vec![t("h1"), l(40)],
            vec![t("h2"), l(40)],
            vec![t("h2"), l(99)],
        ]
    );
}
