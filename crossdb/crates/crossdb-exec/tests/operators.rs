//! DB 42's operators end to end (JAM-769): grouping sets with `GROUPING()`, the mark Apply's three-valued `IN`
//! and `EXISTS`, `DISTINCT ON` (from IR text, decision 15) and `WITH TIES` with no `ORDER BY`.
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
