//! The bound structure of PIVOT and UNPIVOT that lowering reads (DB 37 decisions 26, 42 and 44).

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::{RelOp, Statement, UnpivotGroup};
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;

const SETUP: &str =
    "CREATE TABLE sales (id BIGINT PRIMARY KEY, site TEXT NOT NULL, qty BIGINT NOT NULL,
  jan_q BIGINT, jan_amt BIGINT, feb_q BIGINT, feb_amt BIGINT);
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
