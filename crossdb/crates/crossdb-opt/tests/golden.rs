//! crossdb-plan golden files (wiki CrossDB-Plan-Format, "Golden files"): each `.cxplan` file's rows are read and
//! version-checked, version 1's files (DB 46) as well as version 2's (DB 42). The files are frozen (rule 14), and the
//! older ones hold SQL statements, which CrossQL no longer parses (JAM-1057 decision 24), so each case keeps a pipe
//! CrossQL twin of its statement that must give exactly the file's rows (decision 25br). `CROSSDB_WRITE_GOLDEN=1` writes
//! the files of the cases that are missing, for review; it never rewrites a file that exists.
//!
//! An `EXPLAIN ANALYZE` file (DB 46b) needs its statement run, which crossdb-exec's `analyze_golden` test does; here
//! its rows must equal plain `EXPLAIN`'s apart from `actual_rows`.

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

/// (file stem, setup, the statement's pipe CrossQL twin).
const CASES: &[(&str, &str, &str)] = &[
    (
        "seek-primary-key",
        SHOP,
        "EXPLAIN FROM item |> WHERE id = $1 |> SELECT name",
    ),
    (
        "seek-unique",
        SHOP,
        "EXPLAIN FROM item |> WHERE sku = 'A-1' |> SELECT id",
    ),
    (
        "range",
        SHOP,
        "EXPLAIN FROM item |> WHERE name = 'bolt' AND price BETWEEN 10 AND 20 |> ORDER BY price |> SELECT id",
    ),
    (
        "refused-scan",
        SHOP,
        "EXPLAIN FROM item |> WHERE price > 10 |> SELECT id",
    ),
    (
        "index-nested-loop-join",
        SHOP,
        "EXPLAIN FROM stock s |> JOIN item i ON i.id = s.item_id |> WHERE s.item_id = $1 |> SELECT i.name, s.qty",
    ),
    (
        "exempt-path",
        SHOP,
        "EXPLAIN FROM codes |> WHERE kind = 'unit' |> SELECT code",
    ),
    (
        "aggregate-barrier",
        SHOP,
        "EXPLAIN FROM stock |> WHERE item_id = 7 |> AGGREGATE sum(qty) GROUP BY site |> LIMIT 5",
    ),
    (
        "update",
        SHOP,
        "EXPLAIN FROM stock |> WHERE item_id = $1 AND site = $2 |> UPDATE SET qty = qty - 1",
    ),
    (
        "schema-statement",
        SHOP,
        "EXPLAIN CREATE INDEX stock_site ON stock (site)",
    ),
    (
        "match-edge",
        SUPPLY,
        "EXPLAIN MATCH ON supply NODE c IS Customer WHERE c.id = 'c1' |> FOLLOW OUT SHIPS_TO TO w IS Warehouse |> SELECT w.city",
    ),
    (
        "match-backwards",
        SUPPLY,
        "EXPLAIN MATCH ON supply NODE w IS Warehouse WHERE w.id = 'w1' |> FOLLOW IN SHIPS_TO TO c IS Customer |> SELECT c.name",
    ),
];

/// Version 4's cases (JAM-1057, decision 25bs): the graph steps and their element reads, and the document index
/// reads of `NAVIGATE` and `HAS` (decisions 25df, 25dh and 25dl).
const CASES_V4: &[(&str, &str, &str)] = &[
    (
        "node-scan-seek",
        SUPPLY,
        "EXPLAIN MATCH ON supply NODE c IS Customer WHERE c.id = 'c1' |> SELECT c.name",
    ),
    (
        "follow-out",
        SUPPLY,
        "EXPLAIN MATCH ON supply NODE c IS Customer WHERE c.id = 'c1' |> FOLLOW OUT SHIPS_TO TO w IS Warehouse |> SELECT w.city",
    ),
    (
        "follow-in",
        SUPPLY,
        "EXPLAIN MATCH ON supply NODE w IS Warehouse WHERE w.id = 'w1' |> FOLLOW IN SHIPS_TO TO c IS Customer |> SELECT c.name",
    ),
    (
        "follow-either",
        SUPPLY,
        "EXPLAIN MATCH ON supply NODE c IS Customer WHERE c.id = 'c1' |> FOLLOW EITHER SHIPS_TO TO x |> SELECT x",
    ),
    (
        "reach",
        SUPPLY,
        "EXPLAIN MATCH ON supply NODE c IS Customer WHERE c.id = 'c1' |> REACH OUT SHIPS_TO 1 TO 3 TIMES TO w |> SELECT w",
    ),
    (
        "node-scan-refused",
        SUPPLY,
        "EXPLAIN MATCH ON supply NODE w IS Warehouse WHERE w.city = 'Leeds' |> SELECT w.id",
    ),
    (
        "path-index-has",
        ORDERS_V4,
        "EXPLAIN FROM orders |> WHERE doc HAS lines[*].sku[* WHERE @ = 'A-1'] |> SELECT id",
    ),
    (
        "path-index-navigate-range",
        ORDERS_V4,
        "EXPLAIN FROM orders |> WHERE status = 'open' AND doc NAVIGATE total AS DECIMAL(12, 2) > 100 |> SELECT id",
    ),
    (
        "inverted-has-text",
        ORDERS_V4,
        "EXPLAIN FROM orders |> WHERE doc HAS customer.region[* WHERE @ = 'north'] |> SELECT id",
    ),
    (
        "inverted-range-refused",
        ORDERS_V4,
        "EXPLAIN FROM orders |> WHERE doc HAS STRICT lines[*].qty[* WHERE @ >= 10] |> SELECT id",
    ),
];

/// Version 2's cases (DB 42, JAM-769): the merge join, the sorted aggregation and the index scan.
const CASES_V2: &[(&str, &str, &str)] = &[
    (
        "merge-join-index-scans",
        SHOP,
        "EXPLAIN FROM item i |> FULL JOIN stock s ON s.item_id = i.id |> SELECT i.name, s.qty",
    ),
    (
        "merge-join-sorted-inputs",
        SHOP,
        "EXPLAIN FROM (FROM item |> ORDER BY price |> SELECT sku, price) x \
         |> JOIN (FROM stock |> ORDER BY qty |> SELECT qty, site) y ON y.qty = x.price |> SELECT x.sku, y.qty",
    ),
    (
        "sorted-aggregate",
        SHOP,
        "EXPLAIN FROM stock |> AGGREGATE sum(qty) GROUP BY item_id",
    ),
];

/// DB 18's setup, as version 3's frozen files hold it: its path key parts are SQL/JSON paths, which CrossQL no longer
/// parses (decisions 250 and 25dh), so their twins run on [`ORDERS_V4`] (see [`SETUP_TWINS`]).
const ORDERS: &str =
    "CREATE TABLE orders (id BIGINT PRIMARY KEY, status TEXT NOT NULL, doc DOCUMENT);
CREATE INDEX orders_sku ON orders (doc PATH '$.lines[*].sku' AS TEXT);
CREATE INDEX orders_status_total ON orders (status, doc PATH '$.total' AS DECIMAL(12, 2));
CREATE INVERTED INDEX orders_doc ON orders (doc);";

/// [`ORDERS`] with `NAVIGATE` key parts (decision 25dh).
const ORDERS_V4: &str =
    "CREATE TABLE orders (id BIGINT PRIMARY KEY, status TEXT NOT NULL, doc DOCUMENT);
CREATE INDEX orders_sku ON orders (doc NAVIGATE lines[*].sku AS TEXT);
CREATE INDEX orders_status_total ON orders (status, doc NAVIGATE total AS DECIMAL(12, 2));
CREATE INVERTED INDEX orders_doc ON orders (doc);";

/// A frozen file's setup that CrossQL no longer parses, and the setup its twin runs on.
const SETUP_TWINS: &[(&str, &str)] = &[(ORDERS, ORDERS_V4)];

/// Version 3's cases (DB 18, JAM-745): path and inverted index seeks and ranges (decisions 280 to 282, 287, 288).
/// Their statements are SQL/JSON, removed by decision 25b; each twin is the `NAVIGATE` or `HAS` form of version 4's
/// cases (decision 25df), and every one is in [`TWIN_DIFFERS`].
const CASES_V3: &[(&str, &str, &str)] = &[
    ("path-index-exists", ORDERS, CASES_V4[6].2),
    ("path-index-value-range", ORDERS, CASES_V4[7].2),
    ("inverted-lax", ORDERS, CASES_V4[8].2),
    ("inverted-strict-range", ORDERS, CASES_V4[9].2),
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
    for (version, cases) in [(1, CASES), (2, CASES_V2), (3, CASES_V3), (4, CASES_V4)] {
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

/// The frozen files whose pipe twin plans differently, and why (decision 25br): (file stem, reason).
const TWIN_DIFFERS: &[(&str, &str)] = &[
    (
        "match-edge",
        "a graph step plans as NodeScan and Expand with their element reads (crossdb-plan 4, decision 25bs), not one Match; v4/follow-out.cxplan is its plan",
    ),
    (
        "match-backwards",
        "the pipe twin starts at the warehouse, so it reads the same tables in the same order as NodeScan and Expand rows (crossdb-plan 4); v4/follow-in.cxplan is its plan",
    ),
    (
        "path-index-exists",
        "the twin's filter is `doc HAS lines[*].sku[* WHERE @ = 'A-1']` and its seek column `doc NAVIGATE lines[*].sku` (decisions 25df and 25dh); v4/path-index-has.cxplan is its plan",
    ),
    (
        "path-index-value-range",
        "the twin's filter is `doc NAVIGATE total AS DECIMAL(12, 2) > 100` and its seek columns `status, doc NAVIGATE total` (decisions 25df and 25dh); v4/path-index-navigate-range.cxplan is its plan",
    ),
    (
        "inverted-lax",
        "the twin's filter is `doc HAS customer.region[* WHERE @ = 'north']`, whose stored paths have no trailing `[*][*]` (decision 25dl); v4/inverted-has-text.cxplan is its plan",
    ),
    (
        "inverted-strict-range",
        "a range on a number reads no inverted index (decision 25dl), so the twin is a refused scan; v4/inverted-range-refused.cxplan is its plan",
    ),
];

#[test]
fn every_golden_file_gives_its_rows() {
    for (version, cases) in [(1, CASES), (2, CASES_V2), (3, CASES_V3), (4, CASES_V4)] {
        let mut n = 0;
        for e in std::fs::read_dir(dir(version)).unwrap() {
            let path = e.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".cxplan") else {
                continue;
            };
            n += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            let (setup, statement, rows) = split(version, &name, &text);
            let read = read_rows_version(&rows, version).unwrap_or_else(|e| panic!("{name}: {e}"));
            check_version(&read, version).unwrap_or_else(|e| panic!("{name}: {e}"));
            if let Some(body) = statement.strip_prefix("EXPLAIN ANALYZE ") {
                // crossdb-exec's analyze test runs it; here the rows apart from actual_rows are plain EXPLAIN's.
                let mut plain = read.clone();
                for r in &mut plain {
                    r.actual_rows = None;
                }
                let explained = common::explain(&setup, &format!("EXPLAIN {body}"));
                assert_eq!(
                    crossdb_opt::write_rows(&plain),
                    explained,
                    "{name}: the rows apart from actual_rows"
                );
                continue;
            }
            // A frozen file's statement may be SQL, which CrossQL no longer parses (decision 24): the case's pipe
            // twin must give the file's rows, unless it is listed in TWIN_DIFFERS (decision 25br).
            let (_, case_setup, twin) = cases
                .iter()
                .find(|c| c.0 == stem)
                .unwrap_or_else(|| panic!("{name} has no case"));
            assert_eq!(setup, *case_setup, "{name}: the setup");
            let twin_setup = SETUP_TWINS
                .iter()
                .find(|t| t.0 == setup)
                .map_or(*case_setup, |t| t.1);
            let planned = common::explain_version(twin_setup, twin, version);
            let differs = TWIN_DIFFERS.iter().any(|d| d.0 == stem);
            assert_eq!(planned == rows, !differs, "{name}: {twin}\n{planned}");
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

/// Version 4's graph operators are refused in a version 1, 2 or 3 file (decision 25bs).
#[test]
fn versions_1_to_3_refuse_version_4_operators() {
    let rows = read_rows(&common::explain(SUPPLY, CASES_V4[1].2)).unwrap();
    assert!(check_version(&rows, 4).is_ok());
    for v in [1, 2, 3] {
        let e = check_version(&rows, v).unwrap_err();
        assert!(e.contains("is a version 4 operator"), "{e}");
    }
    assert!(check_version(&rows, 5).is_err());
}
