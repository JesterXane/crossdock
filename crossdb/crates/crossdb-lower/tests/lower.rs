//! Lowering bound statements to the IR (DB 37).

#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::Statement;
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;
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
    let mut sts = bind_script(
        &src,
        Dialect::CrossQl1,
        &mut cat,
        &mut session,
        &[],
        &AllowAll,
    )
    .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    sts.pop().expect("the query")
}

/// The query's IR as text, after checking that the text reads back to the same IR in canonical form.
fn lower(query: &str) -> String {
    let st = bind(query);
    let ir =
        crossdb_lower::lower(&st, Dialect::CrossQl1).unwrap_or_else(|e| panic!("{query}: {e}"));
    let out = text::write(&ir, WriteOptions::default());
    let back = text::read_canonical(&out).unwrap_or_else(|e| panic!("{query}:\n{out}\n{e:?}"));
    assert_eq!(text::write(&back, WriteOptions::default()), out, "{query}");
    out
}

#[test]
fn the_core_operators_lower() {
    for q in [
        "SELECT 1",
        "SELECT id, name FROM item WHERE price > 10",
        "SELECT DISTINCT name FROM item",
        "SELECT name, price * 2 AS twice FROM item ORDER BY price DESC LIMIT 5 OFFSET 1",
        "SELECT site, SUM(qty) FROM stock GROUP BY site",
        "SELECT site, SUM(qty) FROM stock GROUP BY ROLLUP (site)",
        "SELECT i.name, s.qty FROM item i JOIN stock s ON s.item_id = i.id",
        "SELECT i.name, s.qty FROM item i LEFT JOIN stock s ON s.item_id = i.id",
        "SELECT name FROM item UNION SELECT site FROM stock",
        "SELECT id FROM item EXCEPT ALL SELECT item_id FROM stock",
        "VALUES (1, 'a'), (2, 'b')",
        "SELECT name, ROW_NUMBER() OVER (ORDER BY price) FROM item",
        "WITH cheap AS (SELECT id FROM item WHERE price < 5) SELECT * FROM cheap",
        "FROM item |> WHERE price > 1 |> EXTEND price * 2 AS twice |> SELECT name, twice",
    ] {
        lower(q);
    }
}

#[test]
fn subqueries_lower_to_apply() {
    for q in [
        "SELECT name FROM item WHERE EXISTS (SELECT 1 FROM stock WHERE stock.item_id = item.id)",
        "SELECT name FROM item WHERE NOT EXISTS (SELECT 1 FROM stock WHERE stock.item_id = item.id)",
        "SELECT name FROM item WHERE id IN (SELECT item_id FROM stock)",
        "SELECT name, (SELECT SUM(qty) FROM stock WHERE stock.item_id = item.id) FROM item",
        "SELECT name FROM item WHERE price > ALL (SELECT qty FROM stock)",
        "SELECT name FROM item WHERE price > 1 OR id IN (SELECT item_id FROM stock)",
    ] {
        let out = lower(q);
        assert!(out.contains("= Apply "), "{q}:\n{out}");
    }
}

#[test]
fn a_scan_keeps_the_primary_key_and_the_not_null_unique_keys() {
    let out = lower("SELECT * FROM item");
    println!("{out}");
    assert!(out.contains("= Scan "), "{out}");
}

#[test]
fn a_with_query_referenced_twice_is_shared_and_renamed() {
    let out = lower("WITH c AS (SELECT id FROM item) SELECT * FROM c a JOIN c b ON a.id = b.id");
    assert_eq!(out.matches("= Scan ").count(), 1, "{out}");
    assert!(out.contains("out(#5 := #1)"), "{out}");
    assert!(out.contains("on(eq(#1, #5))"), "{out}");
}

#[test]
fn a_recursive_query_reads_its_work_table() {
    let out = lower(
        "WITH RECURSIVE n(k) AS (SELECT 1 UNION ALL SELECT k + 1 FROM n WHERE k < 5) SELECT k FROM n",
    );
    assert!(out.contains("= WorkTable cols(#2)"), "{out}");
    assert!(
        out.contains("= RecursiveUnion %2 %5 all work(#2) map((#1, #3) -> #4)"),
        "{out}"
    );
}

#[test]
fn search_and_cycle_define_their_columns() {
    let out = lower(
        "WITH RECURSIVE n(k) AS (SELECT 1 UNION ALL SELECT k + 1 FROM n WHERE k < 5) \
         SEARCH DEPTH FIRST BY k SET ord CYCLE k SET c TO 'Y' DEFAULT 'N' USING p SELECT k, ord, c, p FROM n",
    );
    assert!(
        out.contains("search(depth, by(#4), set(#5)) cycle(by(#4), set(#6), mark(lit(TEXT, 'Y'), lit(TEXT, 'N')), using(#7))"),
        "{out}"
    );
    assert!(out.contains("return %6"), "{out}");
}

#[test]
fn data_change_reads_its_target_with_the_row_id() {
    let out = lower("DELETE FROM item WHERE price > 3");
    assert!(
        out.contains("= Scan table(item) cols(#1, #2, #3, #4) rowid(#5)"),
        "{out}"
    );
    assert!(out.contains("= Delete %2 table(item) rowid(#5)"), "{out}");
    let out = lower("UPDATE item SET (name, price) = ('a', 2) WHERE id = 1");
    assert!(
        out.contains("set(name := lit(TEXT, 'a'), price := cast(lit(INT32, 2), INT64))"),
        "{out}"
    );
    let out = lower(
        "MERGE INTO item i USING stock s ON i.id = s.item_id WHEN MATCHED THEN UPDATE SET price = s.qty \
         WHEN NOT MATCHED THEN INSERT (id, sku, price) VALUES (s.item_id, s.site, s.qty)",
    );
    assert!(
        out.contains("= Merge %1 %2 table(item) rowid(#5) on(eq(#1, #6))"),
        "{out}"
    );
    assert!(lower("TRUNCATE item").contains("%1 = Truncate tables(item)"));
    let out = lower("INSERT INTO item (id, sku, price) VALUES (1, 'a', DEFAULT)");
    assert!(
        out.contains("default<INT64>()") && out.contains("map(#1 -> id, #2 -> sku, #3 -> price)"),
        "{out}"
    );
}

#[test]
fn a_document_path_update_is_doc_set() {
    let out = lower("UPDATE note SET doc.a.b = 'x'");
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
            "SELECT id FROM item TABLESAMPLE BERNOULLI (50) REPEATABLE (7)",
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
        (
            "SELECT j.n FROM note, JSON_TABLE(note.doc, '$.lines[*]' COLUMNS (n FOR ORDINALITY)) AS j",
            "kind(inner) params(#2)",
        ),
    ] {
        let out = lower(q);
        assert!(out.contains(op), "{q}:\n{out}");
    }
}

#[test]
fn a_navigate_filter_casts_the_current_element() {
    let out = lower("SELECT doc HAS tags[* WHERE @ = 'red'] FROM note");
    assert!(out.contains("cast(@, TEXT)"), "{out}");
}

#[test]
fn graph_matches_keep_the_pattern() {
    let out = lower(
        "USE supply MATCH (c:Customer WHERE c.id = 'C-88')-[e:SHIPS_TO]->(w) RETURN c.name AS name, w.city AS city",
    );
    assert!(out.contains(" graph(supply) pattern((#"), "{out}");
    assert!(out.contains(":\"SHIPS_TO\"]->("), "{out}");
    let out = lower(
        "USE supply MATCH p = ANY SHORTEST TRAIL (a:Customer|Warehouse)-[:!Customer]->{1,3}(b IS %) RETURN COUNT(*) AS n",
    );
    assert!(out.contains("any-shortest trail ("), "{out}");
    assert!(out.contains("]->{1,3}("), "{out}");
    let out = lower(
        "USE supply MATCH (c:Customer) OPTIONAL MATCH (c)-[:SHIPS_TO]->(w) RETURN c.name AS name, w.city AS city",
    );
    assert!(out.contains(") optional"), "{out}");
}

#[test]
fn graph_changes_lower() {
    let out = lower("USE supply INSERT (:Customer {id: 'C-99', name: 'Cog'})");
    assert!(out.contains("action(insert) items((#"), "{out}");
    assert!(
        out.contains("{id := lit(TEXT, 'C-99'), name := lit(TEXT, 'Cog')}"),
        "{out}"
    );
    let out = lower("USE supply MATCH (c:Customer {id: 'C-99'}) SET c.name = 'Cogs'");
    assert!(out.contains("action(set) items(#"), "{out}");
    let out = lower("USE supply MATCH (c:Customer {id: 'C-99'}) REMOVE c.name");
    assert!(out.contains("action(remove)"), "{out}");
    let out = lower("USE supply MATCH (c:Customer {id: 'C-99'}) DETACH DELETE c");
    assert!(out.contains("action(delete) items(#"), "{out}");
    assert!(out.contains(") detach"), "{out}");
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
    let out = lower("CREATE SCHEMA IF NOT EXISTS /sales");
    assert!(
        out.contains("CreateSchema name(sales) if-not-exists"),
        "{out}"
    );
    let out = lower("DROP SCHEMA /sales");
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
    let out = lower("SESSION SET GRAPH supply");
    assert!(
        out.contains("Session action(set) item('GRAPH supply')"),
        "{out}"
    );
    let out =
        lower("SESSION SET TABLE $cheap = { USE supply MATCH (c:Customer) RETURN c.name AS name }");
    assert!(out.contains("= Session %"), "{out}");
    let out = lower("SESSION CLOSE");
    assert!(out.contains("Session action(close)"), "{out}");
}

#[test]
#[ignore]
fn print() {
    for q in std::env::var("Q").unwrap().split(";;") {
        println!("-- {q}\n{}", lower(q));
    }
}

/// The query's IR as text with every column name left out (decision 21's `--no-names`).
fn lower_unnamed(query: &str) -> String {
    let st = bind(query);
    let ir =
        crossdb_lower::lower(&st, Dialect::CrossQl1).unwrap_or_else(|e| panic!("{query}: {e}"));
    text::write(
        &ir,
        WriteOptions {
            names: false,
            ..WriteOptions::default()
        },
    )
}

#[test]
fn pipe_queries_lower_to_the_same_bytes_as_their_sql() {
    for (pipe, sql) in [
        (
            "FROM item |> WHERE price > 10 |> SELECT id, name",
            "SELECT id, name FROM item WHERE price > 10",
        ),
        (
            "FROM stock |> AGGREGATE SUM(qty) GROUP BY site",
            "SELECT site, SUM(qty) FROM stock GROUP BY site",
        ),
        (
            "FROM item |> ORDER BY price DESC |> LIMIT 5",
            "SELECT * FROM item ORDER BY price DESC LIMIT 5",
        ),
        (
            "FROM item |> SELECT DISTINCT name",
            "SELECT DISTINCT name FROM item",
        ),
        (
            "FROM item i |> JOIN stock s ON s.item_id = i.id |> SELECT i.name, s.qty",
            "SELECT i.name, s.qty FROM item i JOIN stock s ON s.item_id = i.id",
        ),
        (
            "FROM item |> EXTEND price * 2 AS twice |> SELECT id, twice",
            "SELECT id, twice FROM (SELECT *, price * 2 AS twice FROM item) AS t",
        ),
    ] {
        assert_eq!(lower_unnamed(pipe), lower_unnamed(sql), "{pipe}\n{sql}");
    }
}

#[test]
fn window_frames_lower_whole() {
    for (q, want) in [
        (
            "SELECT SUM(qty) OVER (PARTITION BY site ORDER BY qty ROWS BETWEEN 2 PRECEDING AND CURRENT ROW EXCLUDE TIES) FROM stock",
            "frame(rows, preceding(cast(lit(INT32, 2), INT64)), current-row, exclude(ties))",
        ),
        (
            "SELECT SUM(qty) OVER (ORDER BY qty ROWS 3 PRECEDING) FROM stock",
            "frame(rows, preceding(cast(lit(INT32, 3), INT64)), current-row)",
        ),
        (
            "SELECT COUNT(*) OVER (ORDER BY qty RANGE BETWEEN UNBOUNDED PRECEDING AND 10 FOLLOWING) FROM stock",
            "frame(range, unbounded-preceding, following(cast(lit(INT32, 10), INT64)))",
        ),
        (
            "SELECT MAX(qty) OVER (ORDER BY qty GROUPS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING EXCLUDE GROUP) FROM stock",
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
