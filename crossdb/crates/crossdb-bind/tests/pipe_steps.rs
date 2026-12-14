//! The bound structure of pipe steps that lowering reads: PIVOT and UNPIVOT (DB 37 decisions 26, 42 and 44),
//! MATCH_RECOGNIZE, and the types a VALUES source takes from an INSERT step (JAM-1057 decision 25bp).

#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::{RelOp, RowsPerMatch, Statement, UnpivotGroup};
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;

const SETUP: &str =
    "CREATE TABLE sales (id BIGINT PRIMARY KEY, site TEXT NOT NULL, qty BIGINT NOT NULL,
  jan_q BIGINT, jan_amt BIGINT, feb_q BIGINT, feb_amt BIGINT);
";

fn bind(query: &str) -> Statement {
    let src = format!("{SETUP}{query}");
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    let mut sts = bind_script(&src, &mut cat, &mut session, &[], &AllowAll)
        .unwrap_or_else(|e| panic!("{query}: {e:?}"));
    sts.pop().expect("the query")
}

fn op(st: &Statement, f: impl Fn(&RelOp) -> bool) -> RelOp {
    st.tree
        .rels
        .iter()
        .find(|r| f(&r.op))
        .expect("the step")
        .op
        .clone()
}

#[test]
fn pivot_records_its_aggregates_and_passed_columns() {
    let st = bind(
        "FROM sales |> SELECT id, site, qty |> PIVOT (SUM(qty) AS q, MAX(qty) AS m FOR site IN ('leeds', 'york'))",
    );
    let RelOp::Pivot { aggs, group } = op(&st, |o| matches!(o, RelOp::Pivot { .. })) else {
        unreachable!()
    };
    assert_eq!(aggs, 2);
    assert_eq!(group, vec![0]);
}

#[test]
fn unpivot_records_its_groups_and_labels() {
    let st = bind(
        "FROM sales |> SELECT id, jan_q, jan_amt, feb_q, feb_amt \
         |> UNPIVOT ((q, amt) FOR period IN ((jan_q, jan_amt) AS 'Jan''s', (feb_q, feb_amt)))",
    );
    let RelOp::Unpivot {
        include_nulls,
        kept,
        groups,
    } = op(&st, |o| matches!(o, RelOp::Unpivot { .. }))
    else {
        unreachable!()
    };
    assert!(!include_nulls);
    assert_eq!(kept, vec![0]);
    assert_eq!(
        groups,
        vec![
            UnpivotGroup {
                columns: vec![1, 2],
                label: "Jan's".into()
            },
            UnpivotGroup {
                columns: vec![3, 4],
                label: "feb_q_feb_amt".into()
            },
        ]
    );
}

#[test]
fn match_recognize_keeps_its_clauses_text() {
    let st = bind(
        "FROM sales |> MATCH_RECOGNIZE (
  PARTITION BY site
  ORDER BY id DESC NULLS FIRST
  MEASURES COUNT(*) AS falls
  ALL ROWS PER MATCH WITH UNMATCHED ROWS
  AFTER MATCH SKIP TO LAST d
  SEEK
  PATTERN (a (d | f)+)
  SUBSET e = (d, f)
  DEFINE d AS d.qty < PREV(d.qty), f AS f.qty = PREV(f.qty)
)",
    );
    let RelOp::MatchRecognize(d) = op(&st, |o| matches!(o, RelOp::MatchRecognize(_))) else {
        unreachable!()
    };
    assert_eq!(d.partition, 1);
    assert_eq!(d.order, vec![(false, Some(true))]);
    assert_eq!(d.measures, vec!["COUNT(*)".to_string()]);
    assert_eq!(d.rows, RowsPerMatch::AllWithUnmatched);
    assert_eq!(d.skip, "TO LAST d");
    assert_eq!(d.seek, Some(true));
    assert_eq!(d.pattern, "a (d | f)+");
    assert_eq!(
        d.subsets,
        vec![("e".to_string(), vec!["d".to_string(), "f".to_string()])]
    );
    assert_eq!(
        d.define,
        vec![
            ("d".to_string(), "d.qty < PREV(d.qty)".to_string()),
            ("f".to_string(), "f.qty = PREV(f.qty)".to_string())
        ]
    );
}

fn bind_err(query: &str) -> crossdb_bind::error::BindError {
    let src = format!("{SETUP}{query}");
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    match bind_script(&src, &mut cat, &mut session, &[], &AllowAll) {
        Ok(_) => panic!("{query} bound"),
        Err(crossdb_bind::script::ScriptError::Bind(e)) => e,
        Err(e) => panic!("{query}: {e:?}"),
    }
}

#[test]
fn window_frames_follow_postgresql_rules() {
    for (q, needle) in [
        (
            "FROM sales |> SELECT SUM(qty) OVER (ROWS BETWEEN UNBOUNDED FOLLOWING AND CURRENT ROW)",
            "UNBOUNDED FOLLOWING",
        ),
        (
            "FROM sales |> SELECT SUM(qty) OVER (ROWS BETWEEN CURRENT ROW AND UNBOUNDED PRECEDING)",
            "UNBOUNDED PRECEDING",
        ),
        (
            "FROM sales |> SELECT SUM(qty) OVER (ROWS BETWEEN 1 FOLLOWING AND CURRENT ROW)",
            "end comes before its start",
        ),
        (
            "FROM sales |> SELECT SUM(qty) OVER (GROUPS 1 PRECEDING)",
            "GROUPS frame needs ORDER BY",
        ),
        (
            "FROM sales |> SELECT SUM(qty) OVER (ORDER BY qty, id RANGE 1 PRECEDING)",
            "exactly one ORDER BY key",
        ),
        (
            "FROM sales |> SELECT SUM(qty) OVER (ORDER BY site RANGE 1 PRECEDING)",
            "numeric or date and time",
        ),
        (
            "FROM sales |> SELECT SUM(qty) OVER (ORDER BY qty ROWS qty PRECEDING)",
            "can't refer to columns",
        ),
    ] {
        let e = bind_err(q);
        assert_eq!(e.code.as_str(), "CQ-QRY-0008", "{q}: {e:?}");
        assert!(e.message.contains(needle), "{q}: {}", e.message);
    }
    // A frame written with one bound ends at the current row.
    bind(
        "FROM sales |> SELECT SUM(qty) OVER (ORDER BY qty RANGE BETWEEN 5 PRECEDING AND 5 FOLLOWING)",
    );
}

/// Decision 25bp: a `VALUES` source that feeds an `INSERT` step types its bare `NULL`s from the target columns.
#[test]
fn values_feeding_insert_take_the_target_types() {
    let st = bind("VALUES (1, 'leeds', 2, NULL, NULL, NULL, NULL) |> INSERT INTO sales");
    let values = st
        .tree
        .rels
        .iter()
        .find(|r| matches!(r.op, RelOp::Values { .. }))
        .expect("the VALUES source");
    let types: Vec<String> = values.columns.iter().map(|c| c.ty.name()).collect();
    assert_eq!(types[3..], ["INT64", "INT64", "INT64", "INT64"]);
    // Named columns: the hint follows the column list.
    let st = bind("VALUES (NULL, 'york', 3) |> INSERT INTO sales (jan_q, site, qty)");
    let values = st
        .tree
        .rels
        .iter()
        .find(|r| matches!(r.op, RelOp::Values { .. }))
        .expect("the VALUES source");
    assert_eq!(values.columns[0].ty.name(), "INT64");
    // Elsewhere a bare NULL column is still TEXT.
    let st = bind("VALUES (NULL)");
    let values = st
        .tree
        .rels
        .iter()
        .find(|r| matches!(r.op, RelOp::Values { .. }))
        .expect("the VALUES source");
    assert_eq!(values.columns[0].ty.name(), "TEXT");
}
