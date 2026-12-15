//! crossdb-plan golden files (wiki CrossDB-Plan-Format, "Golden files"): each `.cxplan` file's setup and statement
//! give exactly its rows, version 1's files (DB 46), version 2's (DB 42) and version 3's (DB 18); a version 1 or 2
//! file's rows are the planner's less `seeks`. `CROSSDB_WRITE_GOLDEN=1` writes the files of [`CASES`],
//! [`CASES_V2`] and [`CASES_V3`] that are missing, for review; it never rewrites a file that exists.

#![forbid(unsafe_code)]

mod common;

use std::path::PathBuf;

use crossdb_opt::{check_version, read_rows, read_rows_version};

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

/// Version 2's cases (DB 42, JAM-769): the merge join, the sorted aggregation and the index scan.
const CASES_V2: &[(&str, &str, &str)] = &[
    (
        "merge-join-index-scans",
        SHOP,
        "EXPLAIN SELECT i.name, s.qty FROM item i FULL JOIN stock s ON s.item_id = i.id",
    ),
    (
        "merge-join-sorted-inputs",
        SHOP,
        "EXPLAIN SELECT x.sku, y.qty FROM (SELECT sku, price FROM item ORDER BY price) x \
         JOIN (SELECT qty, site FROM stock ORDER BY qty) y ON y.qty = x.price",
    ),
    (
        "sorted-aggregate",
        SHOP,
        "EXPLAIN SELECT item_id, sum(qty) FROM stock GROUP BY item_id",
    ),
];

const ORDERS: &str =
    "CREATE TABLE orders (id BIGINT PRIMARY KEY, status TEXT NOT NULL, doc DOCUMENT);
CREATE INDEX orders_sku ON orders (doc PATH '$.lines[*].sku' AS TEXT);
CREATE INDEX orders_status_total ON orders (status, doc PATH '$.total' AS DECIMAL(12, 2));
CREATE INVERTED INDEX orders_doc ON orders (doc);";

/// Version 3's cases (DB 18, JAM-745): path and inverted index seeks and ranges (decisions 280 to 282, 287, 288).
const CASES_V3: &[(&str, &str, &str)] = &[
    (
        "path-index-exists",
        ORDERS,
        "EXPLAIN SELECT id FROM orders WHERE JSON_EXISTS(doc, '$.lines[*].sku ? (@ == \"A-1\")')",
    ),
    (
        "path-index-value-range",
        ORDERS,
        "EXPLAIN SELECT id FROM orders WHERE status = 'open' AND JSON_VALUE(doc, '$.total' RETURNING DECIMAL(12, 2)) > 100",
    ),
    (
        "inverted-lax",
        ORDERS,
        "EXPLAIN SELECT id FROM orders WHERE JSON_EXISTS(doc, '$.customer.region ? (@ == \"north\")')",
    ),
    (
        "inverted-strict-range",
        ORDERS,
        "EXPLAIN SELECT id FROM orders WHERE JSON_EXISTS(doc, 'strict $.lines[*].qty ? (@ >= 10)')",
    ),
];

fn dir(version: u32) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("golden/crossdb-plan/v{version}"))
}

fn file(version: u32, setup: &str, statement: &str, rows: &str) -> String {
    format!("crossdb-plan {version}\n-- setup\n{setup}\n-- statement\n{statement}\n-- rows\n{rows}")
}

/// Splits a golden file into (setup, statement, rows), checking its header and markers.
fn split(version: u32, name: &str, text: &str) -> (String, String, String) {
    let rest = text
        .strip_prefix(&format!("crossdb-plan {version}\n-- setup\n"))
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
    for (version, cases) in [(1, CASES), (2, CASES_V2), (3, CASES_V3)] {
        for (stem, setup, statement) in cases {
            let path = dir(version).join(format!("{stem}.cxplan"));
            if !path.exists() && write {
                std::fs::create_dir_all(dir(version)).unwrap();
                let rows = common::explain_version(setup, statement, version);
                std::fs::write(&path, file(version, setup, statement, &rows)).unwrap();
            }
            assert!(
                path.exists(),
                "{} is missing: run with CROSSDB_WRITE_GOLDEN=1",
                path.display()
            );
        }
    }
}

#[test]
fn every_golden_file_gives_its_rows() {
    for (version, cases) in [(1, CASES), (2, CASES_V2), (3, CASES_V3)] {
        let mut n = 0;
        for e in std::fs::read_dir(dir(version)).unwrap() {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".cxplan") {
                continue;
            }
            n += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            let (setup, statement, rows) = split(version, &name, &text);
            let read = read_rows_version(&rows, version).unwrap_or_else(|e| panic!("{name}: {e}"));
            check_version(&read, version).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(
                common::explain_version(&setup, &statement, version),
                rows,
                "{name}"
            );
        }
        assert!(n >= cases.len(), "v{version}: {n} golden files");
    }
}

/// Version 2's values are refused in a version 1 file.
#[test]
fn version_1_refuses_version_2_values() {
    let rows = read_rows(&common::explain(SHOP, CASES_V2[0].2)).unwrap();
    assert!(check_version(&rows, 2).is_ok());
    let e = check_version(&rows, 1).unwrap_err();
    assert!(e.contains("MergeJoin"), "{e}");
    let rows = read_rows(&common::explain(SHOP, CASES_V2[2].2)).unwrap();
    let e = check_version(&rows, 1).unwrap_err();
    assert!(e.contains("SortedAggregate"), "{e}");
}
