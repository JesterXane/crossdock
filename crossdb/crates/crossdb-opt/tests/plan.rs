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
    let a = one("FROM item |> WHERE sku = $1 |> SELECT name");
    assert_eq!(a.1, Method::IndexSeek);
    assert_eq!(a.2.as_deref(), Some("item_sku"));
    assert_eq!(a.3, [s("sku")]);
    assert_eq!(a.4, ScanCheck::Indexed);
}

#[test]
fn a_range_on_the_next_column_is_an_index_range() {
    let a = one("FROM stock |> WHERE item_id = 3 AND site >= 'a' AND site < 'm' |> SELECT qty");
    assert_eq!(a.1, Method::IndexRange);
    assert_eq!(a.2.as_deref(), Some("PRIMARY KEY"));
    assert_eq!(a.3, [s("item_id"), s("site")]);
    let a = one("FROM stock |> WHERE item_id BETWEEN 1 AND 9 |> SELECT qty");
    assert_eq!((a.1, a.3), (Method::IndexRange, vec![s("item_id")]));
}

#[test]
fn the_candidate_with_the_most_matched_columns_wins() {
    // item_name_price matches two columns; item_sku one.
    let a = one("FROM item |> WHERE sku = 'x' AND name = 'n' AND price = 4 |> SELECT id");
    assert_eq!(a.2.as_deref(), Some("item_name_price"));
    // A tie on matched columns goes to more equalities, then to a unique key.
    let a = one("FROM item |> WHERE id = 7 AND sku = 'x' |> SELECT id");
    assert_eq!(a.2.as_deref(), Some("PRIMARY KEY"));
}

#[test]
fn a_non_leading_column_or_an_unusable_form_is_a_full_scan() {
    for q in [
        "FROM item |> WHERE price = 4 |> SELECT id",
        "FROM item |> WHERE sku = 'a' OR sku = 'b' |> SELECT id",
        "FROM item |> WHERE price + 1 = 4 |> SELECT id",
        "FROM item |> WHERE sku = name |> SELECT id",
        "FROM item |> WHERE sku LIKE 'a%' |> SELECT id",
    ] {
        let a = one(q);
        assert_eq!((a.1, a.4), (Method::FullScan, ScanCheck::Refused), "{q}");
    }
}

#[test]
fn an_inner_join_looks_up_its_right_input_then_its_left() {
    let a = accesses(
        "FROM item i |> JOIN stock s ON s.item_id = i.id |> WHERE i.sku = $1 |> SELECT i.name, s.qty",
    );
    assert_eq!(a[0].2.as_deref(), Some("item_sku"));
    assert_eq!(
        (a[1].0.as_str(), a[1].2.as_deref()),
        ("stock", Some("PRIMARY KEY"))
    );
    // Written the other way round, the left input is the inner side.
    let a = accesses(
        "FROM stock s |> JOIN item i ON s.item_id = i.id |> WHERE i.sku = $1 |> SELECT i.name",
    );
    assert!(a.iter().all(|x| x.4 == ScanCheck::Indexed), "{a:?}");
    let rows = explain(
        SETUP,
        "EXPLAIN FROM stock s |> JOIN item i ON s.item_id = i.id |> WHERE i.sku = $1 |> SELECT i.name",
    );
    assert!(rows.contains("IndexNestedLoopJoin"), "{rows}");
}

#[test]
fn outer_joins_look_up_only_their_null_supplying_side() {
    let a = accesses(
        "FROM item i |> LEFT JOIN stock s ON s.item_id = i.id |> WHERE i.sku = 'x' |> SELECT i.name",
    );
    assert!(a.iter().all(|x| x.4 == ScanCheck::Indexed), "{a:?}");
    // The WHERE on the null-supplying side doesn't reach its read.
    let a = accesses(
        "FROM item i |> LEFT JOIN stock s ON s.item_id = i.id |> WHERE s.item_id = 3 |> SELECT i.name",
    );
    assert_eq!(a[0].1, Method::FullScan, "{a:?}");
    // A full join gets no lookup: both tables are read whole, as index scans for a merge join (DB 42).
    let a = accesses("FROM item i |> FULL JOIN stock s ON s.item_id = i.id |> SELECT i.name");
    assert!(
        a.iter()
            .all(|x| x.1 == Method::IndexScan && x.4 == ScanCheck::Refused),
        "{a:?}"
    );
}

#[test]
fn a_correlated_subquery_seeks_on_its_outer_columns() {
    let a = accesses(
        "FROM item |> WHERE sku = 'q' AND EXISTS (FROM stock |> WHERE stock.item_id = item.id) |> SELECT name",
    );
    assert!(a.iter().all(|x| x.4 == ScanCheck::Indexed), "{a:?}");
}

#[test]
fn a_filter_above_a_limit_or_an_aggregate_does_not_reach_the_read() {
    let a = one("FROM (FROM item |> LIMIT 5 |> SELECT id, sku) t |> WHERE sku = 'x'");
    assert_eq!(a.1, Method::FullScan);
    // The aggregate's input is read whole, in `sku` order for a sorted aggregation (DB 42), never sought.
    let a = one("FROM (FROM item |> AGGREGATE COUNT(*) AS n GROUP BY sku) t |> WHERE sku = 'x'");
    assert_eq!((a.1, a.4), (Method::IndexScan, ScanCheck::Refused));
}

#[test]
fn forbid_refuses_a_full_scan_naming_the_table_and_allow_runs_it() {
    let e = run(SETUP, "FROM item |> WHERE price = 4 |> SELECT id").unwrap_err();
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
            "FROM item |> WHERE price = 4 |> SELECT id",
            ScanPolicy::Allow
        ),
        Ok(Planned::Run(_))
    ));
    // A session that set ALLOW runs it; EXPLAIN never refuses.
    assert!(matches!(
        run(
            SETUP,
            "SET SESSION SCAN POLICY ALLOW; FROM item |> SELECT id"
        ),
        Ok(Planned::Run(_))
    ));
    let rows = explain(SETUP, "EXPLAIN FROM item |> SELECT id");
    assert!(
        rows.contains("\tfull-scan\t\\N\t\\N\t\\N\trefused\t"),
        "{rows}"
    );
    // An explained SET doesn't change the session.
    assert!(
        run(
            SETUP,
            "EXPLAIN SET SESSION SCAN POLICY ALLOW; FROM item |> SELECT id"
        )
        .is_err()
    );
}

#[test]
fn temporary_tables_values_and_schema_statements_are_not_checked() {
    let setup = format!("{SETUP}CREATE TEMPORARY TABLE scratch (k BIGINT PRIMARY KEY, v TEXT);");
    let (cat, session, st, ir) = prepare(&setup, "FROM scratch |> SELECT v");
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
    let rows = explain(
        SETUP,
        "EXPLAIN FROM codes |> WHERE kind = 'k' |> SELECT code",
    );
    assert!(
        rows.contains("\tfull-scan\t\\N\t\\N\t\\N\texempt\tby_kind: four rows, read whole\t"),
        "{rows}"
    );
    assert!(matches!(
        run(SETUP, "FROM codes |> WHERE kind = 'k' |> SELECT code"),
        Ok(Planned::Run(_))
    ));
    // A path without ALLOW SCAN exempts nothing, and neither does a query without the path's equality.
    for q in [
        "FROM codes |> WHERE label_text = 'k' |> SELECT code",
        "FROM codes |> SELECT code",
    ] {
        assert_eq!(run(SETUP, q).unwrap_err().code, "CQ-PLAN-0001", "{q}");
    }
}

#[test]
fn a_graph_pattern_reads_each_element_table() {
    let rows = explain(
        SETUP,
        "EXPLAIN MATCH ON supply NODE c IS Customer WHERE c.id = 'C1' |> FOLLOW OUT SHIPS_TO TO w IS Warehouse |> SELECT w.city",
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

/// A graph step is read from the node its query gives it, never backwards (crossdb-plan 3, decision 25bs): a
/// path started at its bound warehouse reads the warehouse first.
#[test]
fn a_path_started_at_its_bound_end_is_read_from_there() {
    let a = accesses(
        "MATCH ON supply NODE w IS Warehouse WHERE w.id = 'W1' |> FOLLOW IN SHIPS_TO TO c IS Customer |> SELECT c.name",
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
    let a = accesses(
        "MATCH ON supply NODE c IS Customer WHERE c.id = 'C1' |> FOLLOW EITHER SHIPS_TO TO x |> SELECT x",
    );
    let edges: Vec<_> = a.iter().filter(|x| x.0 == "ships_to").collect();
    assert_eq!(edges.len(), 2, "{a:?}");
    assert_eq!(edges[0].2.as_deref(), Some("ships_to_customer"));
    assert_eq!(edges[1].2.as_deref(), Some("ships_to_warehouse"));
    // An unlabeled node after the edge reads every node table by key.
    assert_eq!(a.len(), 5, "{a:?}");
    let e = run(
        SETUP,
        "MATCH ON supply NODE c IS Customer |> FOLLOW OUT SHIPS_TO TO w |> SELECT w",
    )
    .unwrap_err();
    assert_eq!(e.table.as_deref(), Some("customers"));
}

#[test]
fn a_shared_with_query_is_planned_once_per_reference() {
    let (cat, _, _, ir) = prepare(
        SETUP,
        "WITH c AS (FROM item |> SELECT id, sku) FROM c a |> JOIN c b ON a.id = b.id |> WHERE a.sku = 'x'",
    );
    let p = plan(&ir, &cat).unwrap();
    assert_eq!(p.accesses().len(), 2);
    assert_eq!(ir.nodes().filter(|(_, n)| n.op.name() == "Scan").count(), 1);
}

#[test]
fn data_change_reads_through_its_access_path() {
    for q in [
        "FROM item |> WHERE id = 4 |> UPDATE SET name = 'n'",
        "FROM stock |> WHERE item_id = 4 AND site = 'a' |> DELETE",
        "FROM item |> WHERE sku = 'x' |> SELECT id + 100, sku, name, price |> INSERT INTO item",
    ] {
        assert!(matches!(run(SETUP, q), Ok(Planned::Run(_))), "{q}");
    }
    assert_eq!(
        run(SETUP, "FROM item |> WHERE price > 9 |> DELETE")
            .unwrap_err()
            .code,
        "CQ-PLAN-0001"
    );
}

const DOCS: &str =
    "CREATE TABLE orders (id BIGINT PRIMARY KEY, status TEXT NOT NULL, doc DOCUMENT);
CREATE INDEX orders_sku ON orders (doc NAVIGATE lines[*].sku AS TEXT);
CREATE INDEX orders_total ON orders (doc NAVIGATE total AS DECIMAL(12, 2));
CREATE TABLE notes (id BIGINT PRIMARY KEY, doc JSON);
CREATE INVERTED INDEX notes_doc ON notes (doc);";

/// The one access of `statement` over [`DOCS`]: (index, seek names, seeks).
fn doc_access(statement: &str) -> (Option<String>, Vec<String>, Vec<String>) {
    let (cat, _, _, ir) = prepare(DOCS, statement);
    let p = plan(&ir, &cat).unwrap_or_else(|e| panic!("{statement}: {e}"));
    let a = p.accesses();
    assert_eq!(a.len(), 1, "{statement}");
    let a = a[0];
    (
        a.index.clone(),
        a.seek_names.clone(),
        a.doc.as_ref().map(|d| d.paths.clone()).unwrap_or_default(),
    )
}

/// Decisions 280 and 25dl: a path index answers `HAS P[* WHERE @ op lit]` and `NAVIGATE P AS T op v` on its own
/// path and type, with a literal of its type's JSON kind and a comparison its key order answers.
#[test]
fn a_path_index_answers_only_its_own_path_and_kind() {
    let used = |w: &str| {
        doc_access(&format!("FROM orders |> WHERE {w} |> SELECT id"))
            .0
            .is_some()
    };
    assert!(used("doc HAS lines[*].sku[* WHERE @ = 'A-1']"));
    assert!(used("doc HAS lines[*].sku[* WHERE 'A-1' = @]"));
    assert!(used("doc NAVIGATE total AS DECIMAL(12, 2) = 7"));
    for w in [
        // Another path, another mode, another kind of literal, a comparison no key order answers.
        "doc HAS lines.sku[* WHERE @ = 'A-1']",
        "doc HAS STRICT lines[*].sku[* WHERE @ = 'A-1']",
        "doc HAS lines[*].sku[* WHERE @ = 1]",
        "doc HAS lines[*].sku[* WHERE @ <> 'A-1']",
        // Another type.
        "doc NAVIGATE total AS BIGINT = 7",
        // The filter's type is its literal's, DECIMAL(3, 1), not the index's DECIMAL(12, 2): casting `@` to it can
        // fail where the index's cast doesn't, so the index can't answer it (decision 25dl).
        "doc HAS total[* WHERE @ < 10.5]",
    ] {
        assert!(!used(w), "{w}");
    }
}

/// Decisions 287 and 25dl: a lax path is sought at every stored path lax mode can match, a strict one at itself,
/// and a lax path past 64 stored paths isn't sought at all.
#[test]
fn an_inverted_index_seeks_every_stored_path_a_lax_chain_can_match() {
    let (index, names, seeks) =
        doc_access("FROM notes |> WHERE doc HAS a[* WHERE @ = 'x'] |> SELECT id");
    assert_eq!(index.as_deref(), Some("notes_doc"));
    assert_eq!(names, ["doc PATH", "doc VALUE"]);
    // The filter's `[*]` is the last step; its `@ = 'x'` doesn't unwrap a nested array again, so `$.a[*][*]` isn't
    // sought (the executor agrees: crates/crossdb-exec/tests/doc_index.rs reads `{"a":[["x"]]}` both ways).
    assert_eq!(seeks, ["$.a", "$.a[*]", "$[*].a", "$[*].a[*]"]);
    let (_, _, seeks) =
        doc_access("FROM notes |> WHERE doc HAS STRICT a.b[* WHERE @ = 'x'] |> SELECT id");
    // The strict path is the HAS path followed by the filter's `[*]` (decision 25dl).
    assert_eq!(seeks, ["$.a.b[*]"]);
    // Seven slots that may each add a `[*]` are 128 stored paths, past the cap of 64.
    let (index, _, _) =
        doc_access("FROM notes |> WHERE doc HAS a.b.c.d.e.f[* WHERE @ = 'x'] |> SELECT id");
    assert_eq!(index, None);
    // Only text equality is sought (decision 25dl).
    let (index, _, _) = doc_access("FROM notes |> WHERE doc HAS a[* WHERE @ > 'x'] |> SELECT id");
    assert_eq!(index, None);
}

/// Decision 288: when a path index and an inverted index both answer a conjunct, the path index is read.
#[test]
fn a_path_index_ranks_before_an_inverted_index() {
    let setup = "CREATE TABLE t (id BIGINT PRIMARY KEY, doc DOCUMENT);
CREATE INVERTED INDEX t_doc ON t (doc);
CREATE INDEX t_sku ON t (doc NAVIGATE sku AS TEXT);";
    let (cat, _, _, ir) = prepare(
        setup,
        "FROM t |> WHERE doc HAS sku[* WHERE @ = 'A'] |> SELECT id",
    );
    let p = plan(&ir, &cat).unwrap();
    assert_eq!(p.accesses()[0].index.as_deref(), Some("t_sku"));
}

/// A document conjunct no index answers is a refused scan under `SCAN POLICY FORBID`.
#[test]
fn an_unanswered_document_conjunct_is_a_refused_scan() {
    let r = common::run_with(
        "CREATE TABLE t (id BIGINT PRIMARY KEY, doc DOCUMENT)",
        "FROM t |> WHERE doc HAS sku[* WHERE @ = 'A'] |> SELECT id",
        ScanPolicy::Forbid,
    );
    let e = r.unwrap_err();
    assert!(e.to_string().contains("CQ-PLAN-0001"), "{e}");
}
