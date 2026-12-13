//! The access-path planner's rules (DB 46; wiki CrossDB-CrossQL-Reference, "Plans and EXPLAIN").

#![forbid(unsafe_code)]

mod common;

use crossdb_bind::ScanPolicy;
use crossdb_opt::{Method, Planned, ScanCheck, plan};

use common::{explain, prepare, run, run_with};

const SETUP: &str =
    "CREATE TABLE stock (item_id BIGINT NOT NULL, site TEXT NOT NULL, qty BIGINT NOT NULL,
  PRIMARY KEY (item_id, site));
CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL, name TEXT, price BIGINT NOT NULL);
CREATE INDEX item_sku ON item (sku);
CREATE INDEX item_name_price ON item (name, price);
CREATE TABLE customers (id TEXT PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE warehouses (id TEXT PRIMARY KEY, city TEXT NOT NULL);
CREATE TABLE ships_to (id BIGINT PRIMARY KEY, customer_id TEXT NOT NULL REFERENCES customers (id),
  warehouse_id TEXT NOT NULL REFERENCES warehouses (id));
CREATE INDEX ships_to_customer ON ships_to (customer_id);
CREATE INDEX ships_to_warehouse ON ships_to (warehouse_id);
CREATE PROPERTY GRAPH supply
  NODE TABLES (customers KEY (id) LABEL Customer PROPERTIES (id, name),
    warehouses KEY (id) LABEL Warehouse PROPERTIES (id, city))
  EDGE TABLES (ships_to KEY (id) SOURCE KEY (customer_id) REFERENCES customers (id)
    DESTINATION KEY (warehouse_id) REFERENCES warehouses (id) LABEL SHIPS_TO);
CREATE TABLE codes (code TEXT PRIMARY KEY, label_text TEXT NOT NULL, kind TEXT NOT NULL,
  PATH by_kind (kind) ALLOW SCAN 'four rows, read whole', PATH by_label (label_text));
";

/// One access: (table, method, index, seek columns, scan check).
type Seen = (String, Method, Option<String>, Vec<String>, ScanCheck);

/// The accesses of `statement`'s plan, in pre-order.
fn accesses(statement: &str) -> Vec<Seen> {
    let (cat, _, _, ir) = prepare(SETUP, statement);
    let p = plan(&ir, &cat).unwrap_or_else(|e| panic!("{statement}: {e}"));
    p.accesses()
        .into_iter()
        .map(|a| {
            (
                a.table.join("."),
                a.method,
                a.index.clone(),
                a.seek_names.clone(),
                a.check,
            )
        })
        .collect()
}

fn one(statement: &str) -> (String, Method, Option<String>, Vec<String>, ScanCheck) {
    let mut a = accesses(statement);
    assert_eq!(a.len(), 1, "{statement}: {a:?}");
    a.pop().unwrap()
}

fn s(x: &str) -> String {
    x.to_owned()
}

#[test]
fn an_equality_on_an_index_prefix_is_a_seek() {
    let a = one("SELECT name FROM item WHERE sku = $1");
    assert_eq!(a.1, Method::IndexSeek);
    assert_eq!(a.2.as_deref(), Some("item_sku"));
    assert_eq!(a.3, [s("sku")]);
    assert_eq!(a.4, ScanCheck::Indexed);
}

#[test]
fn a_range_on_the_next_column_is_an_index_range() {
    let a = one("SELECT qty FROM stock WHERE item_id = 3 AND site >= 'a' AND site < 'm'");
    assert_eq!(a.1, Method::IndexRange);
    assert_eq!(a.2.as_deref(), Some("PRIMARY KEY"));
    assert_eq!(a.3, [s("item_id"), s("site")]);
    let a = one("SELECT qty FROM stock WHERE item_id BETWEEN 1 AND 9");
    assert_eq!((a.1, a.3), (Method::IndexRange, vec![s("item_id")]));
}

#[test]
fn the_candidate_with_the_most_matched_columns_wins() {
    // item_name_price matches two columns; item_sku one.
    let a = one("SELECT id FROM item WHERE sku = 'x' AND name = 'n' AND price = 4");
    assert_eq!(a.2.as_deref(), Some("item_name_price"));
    // A tie on matched columns goes to more equalities, then to a unique key.
    let a = one("SELECT id FROM item WHERE id = 7 AND sku = 'x'");
    assert_eq!(a.2.as_deref(), Some("PRIMARY KEY"));
}

#[test]
fn a_non_leading_column_or_an_unusable_form_is_a_full_scan() {
    for q in [
        "SELECT id FROM item WHERE price = 4",
        "SELECT id FROM item WHERE sku = 'a' OR sku = 'b'",
        "SELECT id FROM item WHERE price + 1 = 4",
        "SELECT id FROM item WHERE sku = name",
        "SELECT id FROM item WHERE sku LIKE 'a%'",
    ] {
        let a = one(q);
        assert_eq!((a.1, a.4), (Method::FullScan, ScanCheck::Refused), "{q}");
    }
}

#[test]
fn an_inner_join_looks_up_its_right_input_then_its_left() {
    let a = accesses(
        "SELECT i.name, s.qty FROM item i JOIN stock s ON s.item_id = i.id WHERE i.sku = $1",
    );
    assert_eq!(a[0].2.as_deref(), Some("item_sku"));
    assert_eq!(
        (a[1].0.as_str(), a[1].2.as_deref()),
        ("stock", Some("PRIMARY KEY"))
    );
    // Written the other way round, the left input is the inner side.
    let a = accesses("SELECT i.name FROM stock s JOIN item i ON s.item_id = i.id WHERE i.sku = $1");
    assert!(a.iter().all(|x| x.4 == ScanCheck::Indexed), "{a:?}");
    let rows = explain(
        SETUP,
        "EXPLAIN SELECT i.name FROM stock s JOIN item i ON s.item_id = i.id WHERE i.sku = $1",
    );
    assert!(rows.contains("IndexNestedLoopJoin"), "{rows}");
}

#[test]
fn outer_joins_look_up_only_their_null_supplying_side() {
    let a = accesses(
        "SELECT i.name FROM item i LEFT JOIN stock s ON s.item_id = i.id WHERE i.sku = 'x'",
    );
    assert!(a.iter().all(|x| x.4 == ScanCheck::Indexed), "{a:?}");
    // The WHERE on the null-supplying side doesn't reach its read.
    let a = accesses(
        "SELECT i.name FROM item i LEFT JOIN stock s ON s.item_id = i.id WHERE s.item_id = 3",
    );
    assert_eq!(a[0].1, Method::FullScan, "{a:?}");
    // A full join gets no lookup: both tables are read whole, as index scans for a merge join (DB 42).
    let a = accesses("SELECT i.name FROM item i FULL JOIN stock s ON s.item_id = i.id");
    assert!(
        a.iter()
            .all(|x| x.1 == Method::IndexScan && x.4 == ScanCheck::Refused),
        "{a:?}"
    );
}

#[test]
fn a_correlated_subquery_seeks_on_its_outer_columns() {
    let a = accesses(
        "SELECT name FROM item WHERE sku = 'q' AND EXISTS (SELECT 1 FROM stock WHERE stock.item_id = item.id)",
    );
    assert!(a.iter().all(|x| x.4 == ScanCheck::Indexed), "{a:?}");
}

#[test]
fn a_filter_above_a_limit_or_an_aggregate_does_not_reach_the_read() {
    let a = one("SELECT * FROM (SELECT id, sku FROM item LIMIT 5) t WHERE sku = 'x'");
    assert_eq!(a.1, Method::FullScan);
    // The aggregate's input is read whole, in `sku` order for a sorted aggregation (DB 42), never sought.
    let a =
        one("SELECT * FROM (SELECT sku, COUNT(*) AS n FROM item GROUP BY sku) t WHERE sku = 'x'");
    assert_eq!((a.1, a.4), (Method::IndexScan, ScanCheck::Refused));
}

#[test]
fn forbid_refuses_a_full_scan_naming_the_table_and_allow_runs_it() {
    let e = run(SETUP, "SELECT id FROM item WHERE price = 4").unwrap_err();
    assert_eq!((e.code, e.sqlstate), ("CQ-PLAN-0001", "42Z01"));
    assert_eq!(e.table.as_deref(), Some("item"));
    assert!(
        e.message.contains("no index or key leads with (price)"),
        "{}",
        e.message
    );
    assert!(matches!(
        run_with(
            SETUP,
            "SELECT id FROM item WHERE price = 4",
            ScanPolicy::Allow
        ),
        Ok(Planned::Run(_))
    ));
    // A session that set ALLOW runs it; EXPLAIN never refuses.
    assert!(matches!(
        run(SETUP, "SET SESSION SCAN POLICY ALLOW; SELECT id FROM item"),
        Ok(Planned::Run(_))
    ));
    let rows = explain(SETUP, "EXPLAIN SELECT id FROM item");
    assert!(
        rows.contains("\tfull-scan\t\\N\t\\N\t\\N\trefused\t"),
        "{rows}"
    );
    // An explained SET doesn't change the session.
    assert!(
        run(
            SETUP,
            "EXPLAIN SET SESSION SCAN POLICY ALLOW; SELECT id FROM item"
        )
        .is_err()
    );
}

#[test]
fn temporary_tables_values_and_schema_statements_are_not_checked() {
    let setup = format!("{SETUP}CREATE TEMPORARY TABLE scratch (k BIGINT PRIMARY KEY, v TEXT);");
    let (cat, session, st, ir) = prepare(&setup, "SELECT v FROM scratch");
    let p = plan(&ir, &cat).unwrap();
    assert_eq!(p.accesses()[0].check, ScanCheck::NotChecked);
    assert!(crossdb_opt::plan_statement(&st, &ir, &cat, session.scan_policy).is_ok());
    for q in [
        "VALUES (1), (2)",
        "CREATE TABLE t2 (a BIGINT PRIMARY KEY)",
        "START TRANSACTION",
    ] {
        assert!(matches!(run(SETUP, q), Ok(Planned::Run(_))), "{q}");
    }
}

#[test]
fn an_exempt_path_allows_a_full_scan_only_with_its_equalities() {
    let rows = explain(SETUP, "EXPLAIN SELECT code FROM codes WHERE kind = 'k'");
    assert!(
        rows.contains("\tfull-scan\t\\N\t\\N\t\\N\texempt\tby_kind: four rows, read whole\t"),
        "{rows}"
    );
    assert!(matches!(
        run(SETUP, "SELECT code FROM codes WHERE kind = 'k'"),
        Ok(Planned::Run(_))
    ));
    // A path without ALLOW SCAN exempts nothing, and neither does a query without the path's equality.
    for q in [
        "SELECT code FROM codes WHERE label_text = 'k'",
        "SELECT code FROM codes",
    ] {
        assert_eq!(run(SETUP, q).unwrap_err().code, "CQ-PLAN-0001", "{q}");
    }
}

#[test]
fn a_graph_pattern_reads_each_element_table() {
    let rows = explain(
        SETUP,
        "EXPLAIN USE supply MATCH (c:Customer)-[:SHIPS_TO]->(w:Warehouse) WHERE c.id = 'C1' RETURN w.city",
    );
    let scans: Vec<&str> = rows.lines().filter(|l| l.contains("ElementScan")).collect();
    assert_eq!(scans.len(), 3, "{rows}");
    assert!(
        scans[0].contains("\tcustomers\tindex-seek\tPRIMARY KEY\tid\t"),
        "{rows}"
    );
    assert!(
        scans[1].contains("\tships_to\tindex-seek\tships_to_customer\tcustomer_id\t"),
        "{rows}"
    );
    assert!(
        scans[2].contains("\twarehouses\tindex-seek\tPRIMARY KEY\tid\t"),
        "{rows}"
    );
}

#[test]
fn a_path_bound_at_its_end_is_read_backwards() {
    let a = accesses(
        "USE supply MATCH (c:Customer)-[:SHIPS_TO]->(w:Warehouse WHERE w.id = 'W1') RETURN c.name",
    );
    let order: Vec<(&str, Option<&str>)> =
        a.iter().map(|x| (x.0.as_str(), x.2.as_deref())).collect();
    assert_eq!(
        order,
        [
            ("warehouses", Some("PRIMARY KEY")),
            ("ships_to", Some("ships_to_warehouse")),
            ("customers", Some("PRIMARY KEY")),
        ]
    );
}

#[test]
fn an_edge_searched_both_ways_has_a_read_per_endpoint_and_an_unbound_start_is_refused() {
    let a = accesses("USE supply MATCH (c:Customer WHERE c.id = 'C1')-[:SHIPS_TO]-(x) RETURN x");
    let edges: Vec<_> = a.iter().filter(|x| x.0 == "ships_to").collect();
    assert_eq!(edges.len(), 2, "{a:?}");
    assert_eq!(edges[0].2.as_deref(), Some("ships_to_customer"));
    assert_eq!(edges[1].2.as_deref(), Some("ships_to_warehouse"));
    // An unlabeled node after the edge reads every node table by key.
    assert_eq!(a.len(), 5, "{a:?}");
    let e = run(
        SETUP,
        "USE supply MATCH (c:Customer)-[:SHIPS_TO]->(w) RETURN w",
    )
    .unwrap_err();
    assert_eq!(e.table.as_deref(), Some("customers"));
}

#[test]
fn a_shared_with_query_is_planned_once_per_reference() {
    let (cat, _, _, ir) = prepare(
        SETUP,
        "WITH c AS (SELECT id, sku FROM item) SELECT * FROM c a JOIN c b ON a.id = b.id WHERE a.sku = 'x'",
    );
    let p = plan(&ir, &cat).unwrap();
    assert_eq!(p.accesses().len(), 2);
    assert_eq!(ir.nodes().filter(|(_, n)| n.op.name() == "Scan").count(), 1);
}

#[test]
fn data_change_reads_through_its_access_path() {
    for q in [
        "UPDATE item SET name = 'n' WHERE id = 4",
        "DELETE FROM stock WHERE item_id = 4 AND site = 'a'",
        "INSERT INTO item SELECT id + 100, sku, name, price FROM item WHERE sku = 'x'",
    ] {
        assert!(matches!(run(SETUP, q), Ok(Planned::Run(_))), "{q}");
    }
    assert_eq!(
        run(SETUP, "DELETE FROM item WHERE price > 9")
            .unwrap_err()
            .code,
        "CQ-PLAN-0001"
    );
}
