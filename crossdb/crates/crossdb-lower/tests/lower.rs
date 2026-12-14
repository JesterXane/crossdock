//! Lowering bound statements to the IR (DB 37).

#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::Statement;
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;
use crossdb_ir::text::{self, WriteOptions};

const SETUP: &str = "CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL UNIQUE, name TEXT, price BIGINT NOT NULL);
CREATE TABLE stock (item_id BIGINT NOT NULL, site TEXT NOT NULL, qty BIGINT NOT NULL, PRIMARY KEY (item_id, site));
CREATE TABLE note (id BIGINT PRIMARY KEY, doc DOCUMENT NOT NULL);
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
";

fn bind(query: &str) -> Statement {
    let src = format!("{SETUP}{query}");
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    let mut sts = bind_script(&src, &mut cat, &mut session, &[], &AllowAll)
        .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    sts.pop().expect("the query")
}

/// The query's IR as text, after checking that the text reads back to the same IR in canonical form.
fn lower(query: &str) -> String {
    let st = bind(query);
    let ir = crossdb_lower::lower(&st).unwrap_or_else(|e| panic!("{query}: {e}"));
    let out = text::write(&ir, WriteOptions::default());
    let back = text::read_canonical(&out).unwrap_or_else(|e| panic!("{query}:\n{out}\n{e:?}"));
    assert_eq!(text::write(&back, WriteOptions::default()), out, "{query}");
    out
}

#[test]
fn the_core_operators_lower() {
    for q in [
        "VALUES (1)",
        "FROM item |> WHERE price > 10 |> SELECT id, name",
        "FROM item |> SELECT DISTINCT name",
        "FROM item |> ORDER BY price DESC |> LIMIT 5 OFFSET 1 |> SELECT name, price * 2 AS twice",
        "FROM stock |> AGGREGATE SUM(qty) GROUP BY site",
        "FROM stock |> AGGREGATE SUM(qty) GROUP BY ROLLUP (site)",
        "FROM item i |> JOIN stock s ON s.item_id = i.id |> SELECT i.name, s.qty",
        "FROM item i |> LEFT JOIN stock s ON s.item_id = i.id |> SELECT i.name, s.qty",
        "FROM item |> SELECT name |> UNION (FROM stock |> SELECT site)",
        "FROM item |> SELECT id |> EXCEPT ALL (FROM stock |> SELECT item_id)",
        "VALUES (1, 'a'), (2, 'b')",
        "FROM item |> SELECT name, ROW_NUMBER() OVER (ORDER BY price)",
        "WITH cheap AS (FROM item |> WHERE price < 5 |> SELECT id) FROM cheap",
        "FROM item |> WHERE price > 1 |> EXTEND price * 2 AS twice |> SELECT name, twice",
    ] {
        lower(q);
    }
}

#[test]
fn subqueries_lower_to_apply() {
    for q in [
        "FROM item |> WHERE EXISTS (FROM stock |> WHERE stock.item_id = item.id) |> SELECT name",
        "FROM item |> WHERE NOT EXISTS (FROM stock |> WHERE stock.item_id = item.id) |> SELECT name",
        "FROM item |> WHERE id IN (FROM stock |> SELECT item_id) |> SELECT name",
        "FROM item |> SELECT name, (FROM stock |> WHERE stock.item_id = item.id |> AGGREGATE SUM(qty))",
        "FROM item |> WHERE price > ALL (FROM stock |> SELECT qty) |> SELECT name",
        "FROM item |> WHERE price > 1 OR id IN (FROM stock |> SELECT item_id) |> SELECT name",
    ] {
        let out = lower(q);
        assert!(out.contains("= Apply "), "{q}:\n{out}");
    }
}

#[test]
fn a_scan_keeps_the_primary_key_and_the_not_null_unique_keys() {
    let out = lower("FROM item");
    assert!(
        out.contains("= Scan table(item) cols(#1, #2, #3, #4) keys((#1), (#2))"),
        "{out}"
    );
}

#[test]
fn a_with_query_referenced_twice_is_shared_and_renamed() {
    let out = lower("WITH c AS (FROM item |> SELECT id) FROM c a |> JOIN c b ON a.id = b.id");
    assert_eq!(out.matches("= Scan ").count(), 1, "{out}");
    assert!(out.contains("out(#5 := #1)"), "{out}");
    assert!(out.contains("on(eq(#1, #5))"), "{out}");
}

#[test]
fn a_recursive_union_reads_its_work_table() {
    let out =
        lower("VALUES (1 AS k) |> RECURSIVE UNION ALL (|> WHERE k < 5 |> SELECT k + 1 AS k) AS n");
    assert!(out.contains("= WorkTable "), "{out}");
    assert!(out.contains("= RecursiveUnion "), "{out}");
}

#[test]
fn data_change_reads_its_target_with_the_row_id() {
    let out = lower("FROM item |> WHERE price > 3 |> DELETE");
    assert!(
        out.contains("= Scan table(item) cols(#1, #2, #3, #4) rowid(#5)"),
        "{out}"
    );
    assert!(out.contains("= Delete %2 table(item) rowid(#5)"), "{out}");
    let out = lower("FROM item |> WHERE id = 1 |> UPDATE SET (name, price) = ('a', 2)");
    assert!(
        out.contains("set(name := lit(TEXT, 'a'), price := cast(lit(INT32, 2), INT64))"),
        "{out}"
    );
    let out = lower(
        "FROM stock s |> MERGE INTO item i ON i.id = s.item_id WHEN MATCHED THEN UPDATE SET price = s.qty \
         WHEN NOT MATCHED THEN INSERT (id, sku, price) VALUES (s.item_id, s.site, s.qty)",
    );
    assert!(out.contains("= Merge %"), "{out}");
    assert!(lower("TRUNCATE item").contains("%1 = Truncate tables(item)"));
    let out = lower("VALUES (1, 'a', 2) |> INSERT INTO item (id, sku, price)");
    assert!(
        out.contains("#6 := default<TEXT>()")
            && out.contains(
                "map(#4 -> id, #5 -> sku, #6 -> name, #7 -> price) returning(#4, #5, #6, #7)"
            ),
        "{out}"
    );
}

#[test]
fn upsert_lowers_to_a_merge_on_the_key() {
    let out = lower("VALUES (1 AS id, 'a' AS sku, 2 AS price) |> UPSERT INTO item");
    assert!(out.contains("= Merge %"), "{out}");
    assert!(out.contains("when(matched then update(sku := #"), "{out}");
    assert!(
        out.contains("not-matched then insert(id := cast(#"),
        "{out}"
    );
}

#[test]
fn a_document_path_update_is_doc_set() {
    let out = lower("FROM note |> UPDATE SET doc.a.b = 'x'");
    assert!(
        out.contains("set(doc := doc_set<DOCUMENT>(#2, 'a', 'b', "),
        "{out}"
    );
}

#[test]
fn pipe_steps_with_their_own_operators_lower() {
    for (q, op) in [
        (
            "FROM stock |> PIVOT (SUM(qty) FOR site IN ('leeds', 'york'))",
            "= Pivot ",
        ),
        (
            "FROM stock |> PIVOT (SUM(qty) * 2 AS d FOR site IN ('leeds'))",
            "= Pivot ",
        ),
        (
            "FROM item |> SELECT id, sku, name |> UNPIVOT (v FOR k IN (sku, name))",
            "= Unpivot ",
        ),
        (
            "FROM item |> TABLESAMPLE BERNOULLI (50) REPEATABLE (7) |> SELECT id",
            "= Sample ",
        ),
        (
            "FROM item |> ASSERT id > 0, 'ids are positive'",
            "= Assert ",
        ),
        ("FROM item |> DESCRIBE", "= Values "),
        (
            "FROM item |> IF TRUE THEN (|> WHERE price > 1)",
            "= Choose ",
        ),
        ("FROM item |> FINISH", "= Project %1 out()"),
        (
            "FROM stock |> MATCH_RECOGNIZE (PARTITION BY site ORDER BY qty MEASURES COUNT(*) AS n \
             PATTERN (a b+) DEFINE b AS b.qty > PREV(b.qty))",
            "= MatchRecognize ",
        ),
    ] {
        let out = lower(q);
        assert!(out.contains(op), "{q}:\n{out}");
    }
}

#[test]
fn a_navigate_filter_casts_the_current_element() {
    let out = lower("FROM note |> SELECT doc HAS tags[* WHERE @ = 'red']");
    assert!(out.contains("cast(@, TEXT)"), "{out}");
}

#[test]
fn graph_steps_lower_to_node_scan_expand_and_path_search() {
    let out = lower(
        "MATCH ON supply NODE c IS Customer WHERE c.id = 'C-88' |> FOLLOW OUT SHIPS_TO AS e TO w \
         |> SELECT c.name AS name, w.city AS city",
    );
    assert!(
        out.contains("= NodeScan graph(supply) node(#1) labels(\"Customer\")"),
        "{out}"
    );
    assert!(
        out.contains("= Expand %1 graph(supply) from(#1) edge(\"SHIPS_TO\", out) to(#2) via(#3)"),
        "{out}"
    );
    let out = lower(
        "MATCH ON supply NODE a IS (Customer OR Warehouse) \
         |> REACH ALL SHORTEST PATHS NO REPEATED EDGES EITHER ANY LABEL 1 TO 3 TIMES TO b AS p \
         |> AGGREGATE COUNT(*) AS n",
    );
    assert!(out.contains("labels(\"Customer\"|\"Warehouse\")"), "{out}");
    assert!(
        out.contains("edge(%, any) hops(1..3) mode(trail) select(all-shortest)"),
        "{out}"
    );
    let out = lower(
        "MATCH ON supply NODE c IS Customer |> OPTIONAL FOLLOW OUT SHIPS_TO TO w \
         |> SELECT c.name AS name, w.city AS city",
    );
    assert!(out.contains(" optional\n"), "{out}");
}

#[test]
fn a_reach_unit_of_hops_keeps_its_columns_local() {
    let out = lower(
        "MATCH ON supply NODE c IS Customer \
         |> REACH (FOLLOW OUT SHIPS_TO AS s TO w |> FOLLOW IN SHIPS_TO TO d WHERE d.name <> c.name) 1 TO 2 TIMES \
         EACH NODE x WHERE x IS NOT NULL TO z AS p |> SELECT z.name",
    );
    assert!(
        out.contains("steps(hop(edge(\"SHIPS_TO\", out), to(#"),
        "{out}"
    );
    assert!(out.contains("each-node(#"), "{out}");
}

#[test]
fn graph_writes_lower_to_changes_on_the_mapped_tables() {
    let out = lower("ADD NODE ON supply x IS Customer WITH (id = 'C-99', name = 'Cog')");
    assert!(out.contains("= Insert %"), "{out}");
    assert!(out.contains("table(customers) map("), "{out}");
    assert!(
        out.contains("element<NODE>('supply', 'customers', #"),
        "{out}"
    );
    let out = lower(
        "MATCH ON supply NODE c IS Customer WHERE c.id = 'C-99' |> CHANGE c SET name = 'Cogs'",
    );
    assert!(
        out.contains("on(eq(#2, element_key<TEXT>(#1, 'customers', 'id')))"),
        "{out}"
    );
    assert!(out.contains("= Update %"), "{out}");
    assert!(
        out.contains("set(name := lit(TEXT, 'Cogs')) returning(#1)"),
        "{out}"
    );
    let out = lower("MATCH ON supply NODE c IS Customer WHERE c.id = 'C-99' |> REMOVE NODE c");
    assert!(out.contains("= Delete %"), "{out}");
    let out = lower(
        "MATCH ON supply NODE c IS Customer |> MATCH ON supply NODE w IS Warehouse \
         |> CONNECT c TO w BY SHIPS_TO WITH (id = 7) AS e",
    );
    assert!(out.contains("table(ships_to) map("), "{out}");
    assert!(
        out.contains("element_key<TEXT>(#1, 'customers', 'id')"),
        "{out}"
    );
    assert!(
        out.contains("element_key<TEXT>(#2, 'warehouses', 'id')"),
        "{out}"
    );
    assert!(
        out.contains("element<EDGE>('supply', 'ships_to', #"),
        "{out}"
    );
    let out = lower(
        "MATCH ON supply NODE c IS Customer |> FOLLOW OUT SHIPS_TO AS e TO w |> DISCONNECT e",
    );
    assert!(out.contains("= Delete %"), "{out}");
    assert!(out.contains("table(ships_to)"), "{out}");
}

#[test]
fn a_label_test_is_is_labeled_under_and_or_not() {
    let out =
        lower("MATCH ON supply NODE c |> WHERE c IS (Customer OR NOT Warehouse) |> SELECT c.name");
    assert!(
        out.contains("or(is_labeled(#1, 'Customer'), not(is_labeled(#1, 'Warehouse')))"),
        "{out}"
    );
}

#[test]
fn ddl_keeps_its_clauses_as_crossql() {
    let out = lower(
        "CREATE TEMPORARY TABLE scratch (k BIGINT NOT NULL, note TEXT, PRIMARY KEY (k)) ON COMMIT DELETE ROWS",
    );
    assert!(
        out.contains("%1 = CreateTable table(scratch) temporary on-commit(delete) columns('k BIGINT NOT NULL', 'note TEXT') constraints('PRIMARY KEY (k)')"),
        "{out}"
    );
    let out = lower("FROM item |> WHERE price > 5 |> CREATE TABLE dear");
    assert!(
        out.contains("= CreateTable %2 table(dear) columns() constraints()"),
        "{out}"
    );
    let out = lower("ALTER TABLE item ADD COLUMN weight BIGINT, RENAME COLUMN name TO title");
    assert!(out.contains("AlterTable table(item) actions('ADD COLUMN weight BIGINT', 'RENAME COLUMN name TO title')"), "{out}");
    let out = lower("CREATE UNIQUE INDEX IF NOT EXISTS item_price ON item (price DESC, id)");
    assert!(
        out.contains(
            "CreateIndex name(item_price) table(item) keys('price DESC', 'id') unique if-not-exists"
        ),
        "{out}"
    );
    let out = lower("DROP TABLE IF EXISTS stock CASCADE");
    assert!(
        out.contains("DropTable name(stock) if-exists cascade"),
        "{out}"
    );
    let out = lower("DROP INDEX ships_to_customer");
    assert!(
        out.contains("DropIndex name(ships_to_customer) restrict"),
        "{out}"
    );
    let out = lower("ALTER PROPERTY GRAPH supply DROP EDGE TABLES (ships_to) CASCADE");
    assert!(
        out.contains(
            "AlterPropertyGraph name(supply) actions('DROP EDGE TABLES (ships_to) CASCADE')"
        ),
        "{out}"
    );
    let out = lower("DROP PROPERTY GRAPH supply");
    assert!(
        out.contains("DropPropertyGraph name(supply) restrict"),
        "{out}"
    );
    let out = lower(
        "CREATE PROPERTY GRAPH IF NOT EXISTS g2 NODE TABLES (customers KEY (id) LABEL Customer)",
    );
    assert!(out.contains("CreatePropertyGraph name(g2) if-not-exists nodes('customers KEY (id) LABEL Customer') edges()"), "{out}");
    let out = lower("CREATE SCHEMA IF NOT EXISTS sales");
    assert!(
        out.contains("CreateSchema name(sales) if-not-exists"),
        "{out}"
    );
    let out = lower("DROP SCHEMA sales");
    assert!(out.contains("DropSchema name(sales) restrict"), "{out}");
}

#[test]
fn transactions_and_sessions_lower() {
    let out = lower("START TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ WRITE");
    assert!(
        out.contains("Transaction action(start) isolation('SERIALIZABLE') access(read-write)"),
        "{out}"
    );
    let out = lower("COMMIT AND CHAIN");
    assert!(out.contains("Transaction action(commit) chain"), "{out}");
    let out = lower("SAVEPOINT before_import");
    assert!(
        out.contains("Transaction action(savepoint) name(before_import)"),
        "{out}"
    );
    let out = lower("SET SESSION SCAN POLICY FORBID");
    assert!(out.contains("Session action(set) item("), "{out}");
}

#[test]
#[ignore]
fn print() {
    for q in std::env::var("Q").unwrap().split(";;") {
        println!("-- {q}\n{}", lower(q));
    }
}

#[test]
fn window_frames_lower_whole() {
    for (q, want) in [
        (
            "FROM stock |> SELECT SUM(qty) OVER (PARTITION BY site ORDER BY qty ROWS BETWEEN 2 PRECEDING AND CURRENT ROW EXCLUDE TIES)",
            "frame(rows, preceding(cast(lit(INT32, 2), INT64)), current-row, exclude(ties))",
        ),
        (
            "FROM stock |> SELECT SUM(qty) OVER (ORDER BY qty ROWS 3 PRECEDING)",
            "frame(rows, preceding(cast(lit(INT32, 3), INT64)), current-row)",
        ),
        (
            "FROM stock |> SELECT COUNT(*) OVER (ORDER BY qty RANGE BETWEEN UNBOUNDED PRECEDING AND 10 FOLLOWING)",
            "frame(range, unbounded-preceding, following(cast(lit(INT32, 10), INT64)))",
        ),
        (
            "FROM stock |> SELECT MAX(qty) OVER (ORDER BY qty GROUPS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING EXCLUDE GROUP)",
            "frame(groups, current-row, unbounded-following, exclude(group))",
        ),
    ] {
        let out = lower(q);
        assert!(out.contains(want), "{q}:\n{out}");
    }
}

#[test]
fn match_recognize_lowers_to_expressions_and_a_structured_pattern() {
    let out = lower(
        "FROM stock |> MATCH_RECOGNIZE (PARTITION BY site ORDER BY qty \
         MEASURES COUNT(*) AS n, LAST(B.qty) AS low, SUM(b.qty) AS fall, CLASSIFIER() AS c, MATCH_NUMBER() AS m \
         AFTER MATCH SKIP TO LAST B \
         PATTERN (A B+? PERMUTE(C, D)) DEFINE B AS b.qty < PREV(b.qty), C AS qty > NEXT(qty, 2), D AS FIRST(A.qty) > 0)",
    );
    for want in [
        "pattern(a b+? PERMUTE(c, d))",
        "skip('TO LAST b')",
        "pattern_agg<INT64>(count)",
        "last<INT64>(pattern_col<INT64>('b', #3))",
        "pattern_agg<",
        "(sum, var('b'), #3)",
        "classifier<TEXT>()",
        "match_number<INT64>()",
        "b := lt(pattern_col<INT64>('b', #3), prev<INT64>(pattern_col<INT64>('b', #3)))",
        "c := gt(#3, next<INT64>(#3, cast(lit(INT32, 2), INT64)))",
        "first<INT64>(pattern_col<INT64>('a', #3))",
    ] {
        assert!(out.contains(want), "{want}:\n{out}");
    }
}
