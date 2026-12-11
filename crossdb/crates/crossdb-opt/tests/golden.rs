//! crossdb-plan/1 golden files (wiki CrossDB-Plan-Format, "Golden files"): each `.cxplan` file's setup and
//! statement give exactly its rows. `CROSSDB_WRITE_GOLDEN=1` writes the files of [`CASES`] that are missing, for
//! review; it never rewrites a file that exists.

#![forbid(unsafe_code)]

mod common;

use std::path::PathBuf;

use crossdb_opt::read_rows;

const SHOP: &str = "CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL UNIQUE, name TEXT, price BIGINT NOT NULL);
CREATE INDEX item_name_price ON item (name, price);
CREATE TABLE stock (item_id BIGINT NOT NULL REFERENCES item (id), site TEXT NOT NULL, qty BIGINT NOT NULL,
  PRIMARY KEY (item_id, site));
CREATE TABLE codes (code TEXT PRIMARY KEY, kind TEXT NOT NULL, PATH by_kind (kind) ALLOW SCAN 'four rows, read whole');";

const SUPPLY: &str = "CREATE TABLE customers (id TEXT PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE warehouses (id TEXT PRIMARY KEY, city TEXT NOT NULL);
CREATE TABLE ships_to (id BIGINT PRIMARY KEY, customer_id TEXT NOT NULL REFERENCES customers (id),
  warehouse_id TEXT NOT NULL REFERENCES warehouses (id));
CREATE INDEX ships_to_customer ON ships_to (customer_id);
CREATE INDEX ships_to_warehouse ON ships_to (warehouse_id);
CREATE PROPERTY GRAPH supply
  NODE TABLES (customers KEY (id) LABEL Customer PROPERTIES (id, name),
    warehouses KEY (id) LABEL Warehouse PROPERTIES (id, city))
  EDGE TABLES (ships_to KEY (id) SOURCE KEY (customer_id) REFERENCES customers (id)
    DESTINATION KEY (warehouse_id) REFERENCES warehouses (id) LABEL SHIPS_TO);";

/// (file stem, setup, statement).
const CASES: &[(&str, &str, &str)] = &[
    (
        "seek-primary-key",
        SHOP,
        "EXPLAIN SELECT name FROM item WHERE id = $1",
    ),
    (
        "seek-unique",
        SHOP,
        "EXPLAIN SELECT id FROM item WHERE sku = 'A-1'",
    ),
    (
        "range",
        SHOP,
        "EXPLAIN SELECT id FROM item WHERE name = 'bolt' AND price BETWEEN 10 AND 20 ORDER BY price",
    ),
    (
        "refused-scan",
        SHOP,
        "EXPLAIN SELECT id FROM item WHERE price > 10",
    ),
    (
        "index-nested-loop-join",
        SHOP,
        "EXPLAIN SELECT i.name, s.qty FROM stock s JOIN item i ON i.id = s.item_id WHERE s.item_id = $1",
    ),
    (
        "exempt-path",
        SHOP,
        "EXPLAIN SELECT code FROM codes WHERE kind = 'unit'",
    ),
    (
        "aggregate-barrier",
        SHOP,
        "EXPLAIN SELECT site, sum(qty) FROM stock WHERE item_id = 7 GROUP BY site LIMIT 5",
    ),
    (
        "update",
        SHOP,
        "EXPLAIN UPDATE stock SET qty = qty - 1 WHERE item_id = $1 AND site = $2",
    ),
    (
        "schema-statement",
        SHOP,
        "EXPLAIN CREATE INDEX stock_site ON stock (site)",
    ),
    (
        "match-edge",
        SUPPLY,
        "EXPLAIN USE supply MATCH (c:Customer WHERE c.id = 'c1')-[:SHIPS_TO]->(w:Warehouse) RETURN w.city",
    ),
    (
        "match-backwards",
        SUPPLY,
        "EXPLAIN USE supply MATCH (c:Customer)-[:SHIPS_TO]->(w:Warehouse WHERE w.id = 'w1') RETURN c.name",
    ),
];

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("golden/crossdb-plan/v1")
}

fn file(setup: &str, statement: &str, rows: &str) -> String {
    format!("crossdb-plan 1\n-- setup\n{setup}\n-- statement\n{statement}\n-- rows\n{rows}")
}

/// Splits a golden file into (setup, statement, rows), checking its header and markers.
fn split(name: &str, text: &str) -> (String, String, String) {
    let rest = text
        .strip_prefix("crossdb-plan 1\n-- setup\n")
        .unwrap_or_else(|| panic!("{name}: wrong header"));
    let (setup, rest) = rest
        .split_once("\n-- statement\n")
        .unwrap_or_else(|| panic!("{name}: no `-- statement`"));
    let (statement, rows) = rest
        .split_once("\n-- rows\n")
        .unwrap_or_else(|| panic!("{name}: no `-- rows`"));
    for m in ["-- setup", "-- statement", "-- rows"] {
        assert_eq!(
            text.lines().filter(|l| *l == m).count(),
            1,
            "{name}: {m} more than once"
        );
    }
    (setup.to_owned(), statement.to_owned(), rows.to_owned())
}

#[test]
fn every_case_has_a_golden_file() {
    let write = std::env::var_os("CROSSDB_WRITE_GOLDEN").is_some();
    for (stem, setup, statement) in CASES {
        let path = dir().join(format!("{stem}.cxplan"));
        if !path.exists() && write {
            let rows = common::explain(setup, statement);
            std::fs::write(&path, file(setup, statement, &rows)).unwrap();
        }
        assert!(
            path.exists(),
            "{} is missing: run with CROSSDB_WRITE_GOLDEN=1",
            path.display()
        );
    }
}

#[test]
fn every_golden_file_gives_its_rows() {
    let mut n = 0;
    for e in std::fs::read_dir(dir()).unwrap() {
        let path = e.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !name.ends_with(".cxplan") {
            continue;
        }
        n += 1;
        let text = std::fs::read_to_string(&path).unwrap();
        let (setup, statement, rows) = split(&name, &text);
        read_rows(&rows).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(common::explain(&setup, &statement), rows, "{name}");
    }
    assert!(n >= CASES.len(), "{n} golden files");
}
