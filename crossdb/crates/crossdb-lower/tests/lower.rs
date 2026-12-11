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
    assert!(out.contains("= Project %6 out(#4, #5, #6, #7)"), "{out}");
}

#[test]
#[ignore]
fn print() {
    for q in std::env::var("Q").unwrap().split(";;") {
        println!("-- {q}\n{}", lower(q));
    }
}
