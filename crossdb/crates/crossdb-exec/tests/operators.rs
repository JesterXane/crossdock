//! DB 42's operators end to end (JAM-769): grouping sets with `GROUPING()`, the mark Apply's three-valued `IN`
//! and `EXISTS`, `DISTINCT ON` (from IR text, decision 15), `WITH TIES` with no `ORDER BY`, merge joins, sorted
//! aggregation and join chains (decisions 25 and 26).
#![forbid(unsafe_code)]

mod common;

use std::sync::Arc;

use common::*;
use crossdb_types::value::Value;

const SCHEMA: &str = "CREATE TABLE parts (id INT32 PRIMARY KEY, name TEXT, kind TEXT);
CREATE TABLE orders (id INT32 PRIMARY KEY, part INT32, qty INT32);
CREATE TABLE empty (id INT32 PRIMARY KEY, v INT32)";

fn db() -> Arc<Db> {
    let db = Db::new(SCHEMA);
    db.insert(
        "parts",
        vec![
            vec![i(1), t("bolt"), t("metal")],
            vec![i(2), t("nut"), t("metal")],
            vec![i(3), t("gear"), t("plastic")],
            vec![i(4), t("pin"), None],
        ],
    );
    db.insert(
        "orders",
        vec![
            vec![i(10), i(1), i(5)],
            vec![i(11), i(1), i(3)],
            vec![i(12), i(2), i(7)],
            vec![i(13), i(3), i(1)],
            vec![i(14), None, i(2)],
        ],
    );
    db
}

#[test]
fn rollup_cube_and_grouping_sets_with_grouping() {
    let db = db();
    // ROLLUP(kind): one row per kind (the NULL kind included), then the grand total, told apart by GROUPING.
    assert_eq!(
        sorted(q(
            &db,
            "SELECT kind, GROUPING(kind), count(*) FROM parts GROUP BY ROLLUP(kind)"
        )),
        sorted(vec![
            vec![t("metal"), i(0), l(2)],
            vec![t("plastic"), i(0), l(1)],
            vec![None, i(0), l(1)],
            vec![None, i(1), l(4)],
        ])
    );
    // CUBE over two keys: 2^2 sets; GROUPING(a, b) puts a's bit first.
    let rows = q(
        &db,
        "SELECT o.part, p.kind, GROUPING(o.part, p.kind), sum(o.qty) FROM orders o JOIN parts p ON o.part = p.id \
         GROUP BY CUBE(o.part, p.kind)",
    );
    assert_eq!(rows.len(), 3 + 2 + 3 + 1);
    let total: Vec<&Row> = rows.iter().filter(|r| r[2] == i(3)).collect();
    assert_eq!(
        total,
        vec![&vec![None, None, i(3), Some(Value::Int128(16))]]
    );
    let by_kind: Vec<Row> = sorted(rows.iter().filter(|r| r[2] == i(2)).cloned().collect());
    assert_eq!(
        by_kind,
        vec![
            vec![None, t("metal"), i(2), Some(Value::Int128(15))],
            vec![None, t("plastic"), i(2), Some(Value::Int128(1))]
        ]
    );
    // The empty set () is the grand total, even over no rows; a set listed twice gives its groups twice.
    assert_eq!(
        q(
            &db,
            "SELECT count(*) FROM empty GROUP BY GROUPING SETS (())"
        ),
        vec![vec![l(0)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "SELECT kind, count(*) FROM parts WHERE kind = 'metal' GROUP BY GROUPING SETS ((kind), (kind), ())"
        )),
        vec![
            vec![None, l(2)],
            vec![t("metal"), l(2)],
            vec![t("metal"), l(2)]
        ]
    );
    // GROUPING in HAVING and ORDER BY; with plain GROUP BY it is 0.
    assert_eq!(
        q(
            &db,
            "SELECT kind, count(*) FROM parts GROUP BY ROLLUP(kind) HAVING GROUPING(kind) = 1"
        ),
        vec![vec![None, l(4)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "SELECT kind, GROUPING(kind) FROM parts GROUP BY kind"
        )),
        sorted(vec![
            vec![t("metal"), i(0)],
            vec![t("plastic"), i(0)],
            vec![None, i(0)]
        ])
    );
}

#[test]
fn grouping_refuses_non_keys_and_misplaced_calls() {
    let db = db();
    let e = try_q(
        &db,
        "SELECT GROUPING(name) FROM parts GROUP BY ROLLUP(kind)",
    )
    .unwrap_err();
    assert!(e.message.contains("Qry0009"), "{e}");
    let e = try_q(
        &db,
        "SELECT kind FROM parts WHERE GROUPING(kind) = 0 GROUP BY kind",
    )
    .unwrap_err();
    assert!(e.message.contains("Qry0006"), "{e}");
}

#[test]
fn mark_apply_gives_three_valued_in_and_exists() {
    let db = db();
    // IN and EXISTS outside a top-level conjunct are mark Applies.
    assert_eq!(
        sorted(q(
            &db,
            "SELECT id, id IN (SELECT part FROM orders) FROM parts"
        )),
        // orders.part holds a NULL, so a part with no order is NULL, not FALSE.
        vec![
            vec![i(1), b(true)],
            vec![i(2), b(true)],
            vec![i(3), b(true)],
            vec![i(4), None]
        ]
    );
    assert_eq!(
        sorted(q(
            &db,
            "SELECT id, id NOT IN (SELECT part FROM orders WHERE part IS NOT NULL) FROM parts"
        )),
        vec![
            vec![i(1), b(false)],
            vec![i(2), b(false)],
            vec![i(3), b(false)],
            vec![i(4), b(true)]
        ]
    );
    // An empty subquery is FALSE for IN, even for a NULL operand.
    assert_eq!(
        q(&db, "SELECT NULL IN (SELECT v FROM empty)"),
        vec![vec![b(false)]]
    );
    // Correlated EXISTS in an expression, and x > ALL (…).
    assert_eq!(
        sorted(q(
            &db,
            "SELECT id, EXISTS (SELECT 1 FROM orders o WHERE o.part = p.id AND o.qty > 4) OR kind IS NULL FROM parts p"
        )),
        vec![
            vec![i(1), b(true)],
            vec![i(2), b(true)],
            vec![i(3), b(false)],
            vec![i(4), b(true)]
        ]
    );
    assert_eq!(
        sorted(q(
            &db,
            "SELECT id, qty > ALL (SELECT qty FROM orders WHERE part = 1) FROM orders WHERE part IS NOT NULL"
        )),
        vec![
            vec![i(10), b(false)],
            vec![i(11), b(false)],
            vec![i(12), b(true)],
            vec![i(13), b(false)]
        ]
    );
}

#[test]
fn with_ties_without_order_by_returns_every_row() {
    let db = db();
    assert_eq!(
        q(&db, "SELECT id FROM orders FETCH FIRST 2 ROWS WITH TIES").len(),
        5
    );
    assert_eq!(
        q(
            &db,
            "SELECT id FROM orders OFFSET 1 ROWS FETCH FIRST 1 ROWS WITH TIES"
        )
        .len(),
        4
    );
    assert!(q(&db, "SELECT id FROM orders FETCH FIRST 0 ROWS WITH TIES").is_empty());
}

#[test]
fn distinct_on_keeps_the_first_row_of_each_group() {
    let db = db();
    // Take the IR of a DISTINCT query over a sort and give its Distinct node an `on` list: the first part of each
    // kind by descending id.
    let text = ir_text(
        &db,
        "SELECT DISTINCT kind, id FROM (SELECT kind, id FROM parts ORDER BY id DESC)",
    );
    let on: String = text
        .lines()
        .map(|line| {
            if line.contains("= Distinct %") {
                format!("{line} on(#3)\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    assert_ne!(on, text, "{text}");
    let rows = try_ir(&db, &on).unwrap_or_else(|e| panic!("{e}\n{on}"));
    assert_eq!(
        sorted(rows),
        vec![
            vec![None, i(4)],
            vec![t("metal"), i(2)],
            vec![t("plastic"), i(3)]
        ]
    );
}

const INDEXED: &str = "CREATE TABLE a (id INT32 PRIMARY KEY, k INT32, v INT32);
CREATE INDEX a_k ON a (k);
CREATE TABLE b (id INT32 PRIMARY KEY, k INT32, w INT32);
CREATE INDEX b_k ON b (k)";

const PLAIN: &str = "CREATE TABLE a (id INT32 PRIMARY KEY, k INT32, v INT32);
CREATE TABLE b (id INT32 PRIMARY KEY, k INT32, w INT32)";

/// The same rows in both schemas: duplicate keys, keys only one side has, and NULL keys on both sides.
fn pair() -> (Arc<Db>, Arc<Db>) {
    let (x, y) = (Db::new(INDEXED), Db::new(PLAIN));
    let key = |n: i32, m: i32| if n % 7 == 3 { None } else { i(n % m) };
    let a: Vec<Row> = (1..=300)
        .map(|n| vec![i(n), key(n, 40), i(n % 13)])
        .collect();
    let b: Vec<Row> = (1..=250)
        .map(|n| vec![i(n), key(n * 3, 55), i(n % 11)])
        .collect();
    for db in [&x, &y] {
        db.insert("a", a.clone());
        db.insert("b", b.clone());
    }
    (x, y)
}

#[test]
fn merge_joins_match_hash_joins_for_every_kind() {
    let (x, y) = pair();
    let cases = [
        (
            "SELECT a.id, b.id FROM a FULL JOIN b ON a.k = b.k",
            vec!["Project", "MergeJoin", "Scan index-scan", "Scan index-scan"],
        ),
        (
            "SELECT a.id, b.id FROM a FULL JOIN b ON a.k = b.k AND a.v < b.w",
            vec!["Project", "MergeJoin", "Scan index-scan", "Scan index-scan"],
        ),
        (
            "SELECT s.id, t.id FROM (SELECT id, k FROM a ORDER BY k) s \
             JOIN (SELECT id, k FROM b ORDER BY k) t ON s.k = t.k",
            vec![],
        ),
        (
            "SELECT s.id, t.id FROM (SELECT id, k FROM a ORDER BY k) s \
             LEFT JOIN (SELECT id, k, w FROM b ORDER BY k) t ON s.k = t.k AND t.w > 4",
            vec![],
        ),
        (
            "SELECT s.id, t.id FROM (SELECT id, k FROM a ORDER BY k) s \
             RIGHT JOIN (SELECT id, k FROM b ORDER BY k) t ON s.k = t.k",
            vec![],
        ),
    ];
    for (sql, ops) in cases {
        let plan = plan_ops(&x, sql);
        assert!(plan.iter().any(|o| o == "MergeJoin"), "{sql}: {plan:?}");
        if !ops.is_empty() {
            assert_eq!(plan, ops, "{sql}");
        }
        // The same query without the sorts, on the schema with no index on k, is a hash join.
        let hashed = sql.replace(" ORDER BY k", "");
        assert!(
            !plan_ops(&y, &hashed).iter().any(|o| o == "MergeJoin"),
            "{hashed}"
        );
        let got = sorted(q(&x, sql));
        assert!(!got.is_empty(), "{sql}");
        assert_eq!(got, sorted(q(&y, &hashed)), "{sql}");
    }
    // FULL JOIN keeps every row of both sides: NULL keys match nothing.
    let full = q(&x, "SELECT a.id, b.id FROM a FULL JOIN b ON a.k = b.k");
    assert!(full.iter().any(|r| r[0].is_none()) && full.iter().any(|r| r[1].is_none()));
}

#[test]
fn semi_and_anti_merge_joins_through_ir() {
    let (x, y) = pair();
    let sql = "SELECT s.id, t.id FROM (SELECT id, k FROM a ORDER BY k) s \
               JOIN (SELECT id, k FROM b ORDER BY k) t ON s.k = t.k";
    let text = ir_text(&x, sql);
    for kind in ["semi", "anti"] {
        let ir = text.replacen("kind(inner)", &format!("kind({kind})"), 1);
        assert_ne!(ir, text, "{text}");
        // A semi or anti join outputs only its left columns: project the left id.
        let ir = ir.replace("%8 = Project %7 out(#1, #4)", "%8 = Project %7 out(#1)");
        let got = sorted(try_ir(&x, &ir).unwrap());
        assert!(!got.is_empty(), "{kind}");
        let not = if kind == "anti" { "NOT " } else { "" };
        let want = q(
            &y,
            &format!("SELECT id FROM a WHERE {not}EXISTS (SELECT 1 FROM b WHERE b.k = a.k)"),
        );
        assert_eq!(got, sorted(want), "{kind}\n{ir}");
    }
}

#[test]
fn sorted_aggregation_matches_hash_aggregation() {
    let (x, y) = pair();
    let sql = "SELECT k, count(*), sum(v), min(id) FROM a GROUP BY k";
    assert_eq!(
        plan_ops(&x, sql),
        vec!["SortedAggregate", "Scan index-scan"]
    );
    assert!(plan_ops(&y, sql).contains(&"Aggregate".to_owned()));
    let got = q(&x, sql);
    assert_eq!(got.len(), 41, "40 keys and NULL");
    assert_eq!(sorted(got), sorted(q(&y, sql)));
    // Ordered by a Sort below, grouping on two columns in the other order.
    let sql = "SELECT v, k, count(*) FROM (SELECT k, v FROM a ORDER BY k, v) s GROUP BY v, k";
    assert!(plan_ops(&x, sql).contains(&"SortedAggregate".to_owned()));
    let hashed = "SELECT v, k, count(*) FROM a GROUP BY v, k";
    assert!(plan_ops(&y, hashed).contains(&"Aggregate".to_owned()));
    assert_eq!(sorted(q(&x, sql)), sorted(q(&y, hashed)));
}

/// Wrong results the DB 42 oracles found on CrossDB (TLP, PQS and the PostgreSQL differential), kept as tests.
#[test]
fn bugs_the_logic_oracles_found() {
    let db = Db::new(
        "CREATE TABLE f (x FLOAT64, n INT64); CREATE TABLE g (y INT64); CREATE TABLE h (z FLOAT64)",
    );
    db.insert(
        "f",
        vec![
            vec![Some(Value::Float64(1.0)), l(2)],
            vec![Some(Value::Float64(2.5)), None],
            vec![None, l(1)],
        ],
    );
    db.insert("g", vec![vec![l(1)], vec![l(2)], vec![None]]);
    // 1. FLOAT64 IN (SELECT INT64 …): the subquery's column is cast to the unified type.
    assert_eq!(
        sorted(q(&db, "SELECT x FROM f WHERE x IN (SELECT y FROM g)")),
        vec![vec![Some(Value::Float64(1.0))]]
    );
    assert_eq!(
        q(
            &db,
            "SELECT count(*) FROM f WHERE (x IN (SELECT y FROM g)) IS NULL"
        ),
        vec![vec![l(2)]]
    );
    // 2. DISTINCT keeps no order: ORDER BY on the select items sorts the distinct rows.
    for _ in 0..8 {
        assert_eq!(
            q(
                &db,
                "SELECT DISTINCT coalesce(n, 0), 7 FROM f ORDER BY 1 DESC, 2"
            ),
            vec![vec![l(2), i(7)], vec![l(1), i(7)], vec![l(0), i(7)]]
        );
    }
    // 3. A subquery in a join's ON, for inner, left and right joins.
    let on = "ON f.n IN (SELECT y FROM g WHERE y = 1)";
    assert_eq!(
        q(&db, &format!("SELECT count(*) FROM f JOIN g {on}")),
        vec![vec![l(3)]]
    );
    assert_eq!(
        q(&db, &format!("SELECT count(*) FROM f LEFT JOIN g {on}")),
        vec![vec![l(5)]]
    );
    assert_eq!(
        q(&db, &format!("SELECT count(*) FROM f RIGHT JOIN g {on}")),
        vec![vec![l(3)]]
    );
    // 4. An uncorrelated subquery in ON over an empty table.
    assert_eq!(
        q(
            &db,
            "SELECT count(*) FROM f AS a JOIN f AS b ON NOT (CAST(0.0 AS FLOAT64) IN (SELECT z FROM h))"
        ),
        vec![vec![l(9)]]
    );
}

/// DB 42 decisions 25 and 26: a chain of inner and cross joins is ordered on its WHERE equalities, which become join
/// keys, so no cross product is formed while a linked table is left; filters on one table apply at its scan.
#[test]
fn join_chains_follow_their_equalities() {
    let db = db();
    let sql = "SELECT o.id, p.name, p2.name FROM parts p2, orders o, parts p \
               WHERE p2.kind = p.kind AND p.id = o.part AND o.qty IN (3, 5, 7)";
    // Written order is p2, o, p. The planner starts at o (the only table a conjunct restricts), looks p up through
    // its key, then joins p2 on kind: no step is a cross product.
    assert_eq!(
        plan_ops(&db, sql),
        [
            "Project",
            "Filter",
            "Join",
            "IndexNestedLoopJoin",
            "Scan full-scan",
            "Scan index-seek",
            "Scan full-scan"
        ]
    );
    let (bolt, nut) = (t("bolt"), t("nut"));
    assert_eq!(
        sorted(q(&db, sql)),
        sorted(vec![
            vec![i(10), bolt.clone(), bolt.clone()],
            vec![i(10), bolt.clone(), nut.clone()],
            vec![i(11), bolt.clone(), bolt.clone()],
            vec![i(11), bolt.clone(), nut.clone()],
            vec![i(12), nut.clone(), bolt.clone()],
            vec![i(12), nut.clone(), nut],
        ])
    );
    // A table no equality links is joined last, as a cross product; here it is empty, so is the result.
    let cross = "SELECT o.id FROM orders o, empty e, parts p WHERE p.id = o.part";
    let ops = plan_ops(&db, cross);
    assert_eq!(ops[2..4], ["Join", "IndexNestedLoopJoin"], "{ops:?}");
    assert!(q(&db, cross).is_empty());
    // The same tables with the empty one linked give the rows its link allows.
    db.insert("empty", vec![vec![i(1), i(5)]]);
    assert_eq!(
        sorted(q(
            &db,
            "SELECT o.id FROM orders o, empty e, parts p WHERE p.id = o.part AND e.v = o.qty"
        )),
        vec![vec![i(10)]]
    );
}
