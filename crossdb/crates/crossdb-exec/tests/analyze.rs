//! `EXPLAIN ANALYZE` (DB 46b, JAM-1057): the rows each plan node produced, summed over its runs, NULL for a node
//! that never ran (decisions 4 and 7); data changes are applied (decision 2); the scan policy refuses it as it
//! would the statement (decision 3).

#![forbid(unsafe_code)]

mod common;

use common::*;

const SCHEMA: &str = "CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL, category TEXT NOT NULL);
CREATE TABLE line (id BIGINT PRIMARY KEY, item BIGINT NOT NULL REFERENCES item (id), qty INT NOT NULL);
CREATE INDEX line_item ON line (item);";

fn db() -> std::sync::Arc<Db> {
    let db = Db::new(SCHEMA);
    db.insert(
        "item",
        (1..=10)
            .map(|n| {
                vec![
                    l(n),
                    t(&format!("s{n}")),
                    t(if n % 2 == 0 { "even" } else { "odd" }),
                ]
            })
            .collect(),
    );
    db.insert(
        "line",
        (1..=30)
            .map(|n| vec![l(n), l((n - 1) % 10 + 1), i((n % 4) as i32)])
            .collect(),
    );
    db
}

fn op(rows: &[(String, Option<i64>)], name: &str) -> Vec<Option<i64>> {
    rows.iter()
        .filter(|(o, _)| o == name)
        .map(|(_, n)| *n)
        .collect()
}

#[test]
fn every_node_reports_the_rows_it_produced() {
    let db = db();
    let rows = analyze(
        &db,
        "FROM item |> WHERE id <= 7 |> AGGREGATE COUNT(*) GROUP BY category",
    );
    assert_eq!(op(&rows, "Aggregate"), vec![Some(2)], "{rows:?}");
    assert_eq!(op(&rows, "Scan index-range"), vec![Some(7)], "{rows:?}");
    assert!(rows.iter().all(|(_, n)| n.is_some()), "{rows:?}");
    // The top node's rows are the statement's rows.
    assert_eq!(rows[0].1, Some(2), "{rows:?}");
}

#[test]
fn a_repeated_inner_side_reports_its_total_over_every_run() {
    let db = db();
    let rows = analyze(
        &db,
        "FROM item i |> JOIN line l ON l.item = i.id |> WHERE i.id <= 4 |> SELECT i.sku, l.qty",
    );
    // Four outer items, three lines each: the inner index seek runs four times and returns 12 rows in all.
    assert_eq!(op(&rows, "IndexNestedLoopJoin"), vec![Some(12)], "{rows:?}");
    assert_eq!(op(&rows, "Scan index-seek"), vec![Some(12)], "{rows:?}");
    assert_eq!(op(&rows, "Scan index-range"), vec![Some(4)], "{rows:?}");
}

#[test]
fn a_node_that_never_ran_is_null_and_one_that_ran_empty_is_zero() {
    let db = db();
    let rows = analyze(
        &db,
        "FROM item i |> JOIN line l ON l.item = i.id |> WHERE i.id > 100 |> SELECT i.sku, l.qty",
    );
    assert_eq!(op(&rows, "Scan index-range"), vec![Some(0)], "{rows:?}");
    assert_eq!(op(&rows, "Scan index-seek"), vec![None], "{rows:?}");
    assert_eq!(op(&rows, "IndexNestedLoopJoin"), vec![Some(0)], "{rows:?}");
}

#[test]
fn a_data_change_is_applied() {
    let db = db();
    let rows = analyze(&db, "FROM line |> WHERE item = 3 |> DELETE");
    assert_eq!(op(&rows, "Scan index-seek"), vec![Some(3)], "{rows:?}");
    assert_eq!(q(&db, "FROM line |> AGGREGATE COUNT(*)"), vec![vec![l(27)]]);
}

#[test]
fn the_scan_policy_refuses_it_as_it_would_the_statement() {
    let db = db();
    let e = try_analyze(&db, "FROM item |> WHERE sku = 's1' |> SELECT id", true).unwrap_err();
    assert_eq!(e.code, "CQ-PLAN-0001", "{e}");
    let rows = try_analyze(&db, "FROM item |> WHERE id = 1 |> SELECT sku", true).unwrap();
    assert_eq!(rows[0].1, Some(1), "{rows:?}");
}

/// The `EXPLAIN ANALYZE` golden files of `crossdb-plan/4` (wiki CrossDB-Plan-Format, "Golden files"): (file stem,
/// setup, statement). The setup's `VALUES ... |> INSERT INTO` statements run before the statement; crossdb-opt's golden test checks the rest of
/// each row against plain `EXPLAIN`.
const GOLDEN: &[(&str, &str, &str)] = &[
    (
        "analyze-index-nested-loop-join",
        "CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL);
CREATE TABLE line (id BIGINT PRIMARY KEY, item BIGINT NOT NULL REFERENCES item (id), qty INT NOT NULL);
CREATE INDEX line_item ON line (item);
VALUES (1, 'a'), (2, 'b'), (3, 'c') |> INSERT INTO item;
VALUES (10, 1, 5), (11, 1, 6), (12, 2, 7), (13, 3, 8) |> INSERT INTO line;",
        "EXPLAIN ANALYZE FROM item i |> JOIN line l ON l.item = i.id |> WHERE i.id <= 2 |> SELECT i.sku, l.qty",
    ),
    (
        "analyze-never-executed",
        "CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL);
CREATE TABLE line (id BIGINT PRIMARY KEY, item BIGINT NOT NULL REFERENCES item (id), qty INT NOT NULL);
CREATE INDEX line_item ON line (item);
VALUES (1, 'a') |> INSERT INTO item;",
        "EXPLAIN ANALYZE FROM item i |> JOIN line l ON l.item = i.id |> WHERE i.id > 5 |> SELECT i.sku, l.qty",
    ),
];

fn golden_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../crossdb-opt/golden/crossdb-plan/v4")
}

fn golden_rows(setup: &str, statement: &str) -> String {
    let (inserts, ddl): (Vec<&str>, Vec<&str>) = setup
        .split_inclusive(";\n")
        .chain(std::iter::once(""))
        .filter(|s| !s.trim().is_empty())
        .partition(|s| s.trim_start().starts_with("VALUES"));
    let db = Db::new(&ddl.concat());
    for i in inserts {
        change(&db, i.trim().trim_end_matches(';'));
    }
    let body = statement
        .strip_prefix("EXPLAIN ANALYZE")
        .expect("an EXPLAIN ANALYZE statement");
    crossdb_opt::write_rows(&analyze_rows(&db, body))
}

#[test]
fn analyze_golden_files_give_their_actual_rows() {
    let write = std::env::var_os("CROSSDB_WRITE_GOLDEN").is_some();
    for (stem, setup, statement) in GOLDEN {
        let path = golden_dir().join(format!("{stem}.cxplan"));
        if !path.exists() && write {
            let rows = golden_rows(setup, statement);
            std::fs::write(
                &path,
                format!(
                    "crossdb-plan 4\n-- setup\n{setup}\n-- statement\n{statement}\n-- rows\n{rows}"
                ),
            )
            .unwrap();
        }
        let text = std::fs::read_to_string(&path).unwrap_or_else(|_| {
            panic!(
                "{} is missing: run with CROSSDB_WRITE_GOLDEN=1",
                path.display()
            )
        });
        let rows = text.split_once("\n-- rows\n").unwrap().1;
        assert_eq!(golden_rows(setup, statement), rows, "{stem}");
    }
}
