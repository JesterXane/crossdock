//! The bound structure of CrossQL's graph steps and graph writes (DB 46b, JAM-1057, decisions 24, 25 and 25bj to
//! 25bl): MATCH, FOLLOW and REACH, the current node, REACH's locals, and the write verbs.

#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::{
    Count, Direction, ExprKind, GraphWrite, LabelTree, PathMode, PathSelect, RelOp, Repeat,
    Statement,
};
use crossdb_bind::error::BindError;
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_catalog::MemoryCatalog;

const SETUP: &str = "CREATE TABLE customers (id BIGINT PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE warehouses (id BIGINT PRIMARY KEY, city TEXT NOT NULL);
CREATE TABLE ships_to (id BIGINT PRIMARY KEY, customer_id BIGINT NOT NULL REFERENCES customers (id),
  warehouse_id BIGINT NOT NULL REFERENCES warehouses (id));
CREATE PROPERTY GRAPH supply
  NODE TABLES (customers KEY (id) LABEL Customer PROPERTIES (id, name),
    warehouses KEY (id) LABEL Warehouse PROPERTIES (id, city))
  EDGE TABLES (ships_to KEY (id)
    SOURCE KEY (customer_id) REFERENCES customers (id)
    DESTINATION KEY (warehouse_id) REFERENCES warehouses (id)
    LABEL SHIPS_TO);
";

fn run(query: &str) -> Result<Statement, ScriptError> {
    let src = format!("{SETUP}{query}");
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    bind_script(&src, &mut cat, &mut session, &[], &AllowAll)
        .map(|mut sts| sts.pop().expect("the query"))
}

fn bind(query: &str) -> Statement {
    run(query).unwrap_or_else(|e| panic!("{query}: {e:?}"))
}

fn bind_err(query: &str) -> BindError {
    match run(query) {
        Ok(_) => panic!("{query} bound"),
        Err(ScriptError::Bind(e)) => e,
        Err(e) => panic!("{query}: {e:?}"),
    }
}

fn ops(st: &Statement) -> Vec<RelOp> {
    st.tree.rels.iter().map(|r| r.op.clone()).collect()
}

fn name(n: &str) -> LabelTree {
    LabelTree::Name(crossdb_catalog::Ident {
        text: n.to_string(),
        quoted: false,
    })
}

#[test]
fn match_then_follow_binds_a_node_scan_and_an_expand() {
    let st = bind(
        "MATCH ON supply NODE c IS Customer WHERE c.id = 1
         |> FOLLOW OUT SHIPS_TO AS e WHERE e.id > 0 TO w IS Warehouse WHERE w.city = 'York'
         |> SELECT c.name AS name, w.city AS city",
    );
    let ops = ops(&st);
    let scan = ops
        .iter()
        .find_map(|o| match o {
            RelOp::NodeScan { node, optional, .. } => Some((node.clone(), *optional)),
            _ => None,
        })
        .expect("a NodeScan");
    assert_eq!(scan.0.labels, Some(name("Customer")));
    assert_eq!(scan.0.tables, vec![0]);
    assert!(scan.0.filter.is_some() && !scan.1);
    let RelOp::Expand {
        from,
        edge,
        via,
        edge_where,
        to,
        to_node,
        ..
    } = ops
        .iter()
        .find(|o| matches!(o, RelOp::Expand { .. }))
        .expect("an Expand")
        .clone()
    else {
        unreachable!()
    };
    assert_eq!(from, 0, "FOLLOW starts at c, the current node");
    assert_eq!(edge.direction, Direction::Out);
    assert_eq!(edge.tables, vec![0]);
    assert!(via && edge_where.is_some());
    assert_eq!(to, None);
    assert_eq!(to_node.tables, vec![1], "SHIPS_TO ends at a warehouse");
    assert!(to_node.filter.is_some());
}

#[test]
fn follow_back_to_a_bound_node_closes_a_cycle() {
    let st = bind(
        "MATCH ON supply NODE c IS Customer
         |> FOLLOW OUT SHIPS_TO TO w
         |> FOLLOW IN SHIPS_TO TO c
         |> SELECT c.name AS name",
    );
    let last = ops(&st)
        .into_iter()
        .filter_map(|o| match o {
            RelOp::Expand { from, to, .. } => Some((from, to)),
            _ => None,
        })
        .next_back()
        .expect("two Expands");
    assert_eq!(last, (1, Some(0)), "from w back to c, which only filters");
}

#[test]
fn the_current_node_survives_row_keeping_steps() {
    bind(
        "MATCH ON supply NODE c IS Customer
         |> WHERE c.id > 0
         |> EXTEND c.name AS n
         |> FOLLOW OUT SHIPS_TO TO w
         |> SELECT n, w.city AS city",
    );
}

#[test]
fn follow_with_no_current_node_is_graph_0011() {
    let e = bind_err("FROM customers |> FOLLOW OUT SHIPS_TO TO w");
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0011", "{e:?}");
    let e = bind_err(
        "MATCH ON supply NODE c IS Customer |> SELECT c.name AS name |> FOLLOW OUT SHIPS_TO TO w",
    );
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0011", "{e:?}");
    assert!(e.message.contains("dropped or renamed c"), "{}", e.message);
}

#[test]
fn match_needs_a_graph() {
    let e = bind_err("MATCH NODE c IS Customer |> SELECT c.name AS name");
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0002", "{e:?}");
    bind("FROM customers |> USE supply |> MATCH NODE c IS Customer |> SELECT c.name AS n");
}

#[test]
fn a_variable_may_not_shadow_a_column() {
    let e = bind_err("FROM customers |> MATCH ON supply NODE name IS Customer");
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0005", "{e:?}");
}

#[test]
fn reach_records_its_rules_and_defaults() {
    let st = bind(
        "MATCH ON supply NODE c IS Customer
         |> REACH OUT SHIPS_TO 1 TO 3 TIMES TO w IS Warehouse AS p WHERE w.city = 'York'
         |> SELECT p",
    );
    let RelOp::PathSearch {
        unit,
        min,
        max,
        mode,
        select,
        to_node,
        ..
    } = ops(&st)
        .into_iter()
        .find(|o| matches!(o, RelOp::PathSearch { .. }))
        .expect("a PathSearch")
    else {
        unreachable!()
    };
    assert!(matches!(unit, Repeat::Edge(_)));
    assert_eq!((min, max), (Count::Lit(1), Some(Count::Lit(3))));
    assert_eq!(
        mode,
        PathMode::Acyclic,
        "NO REPEATED NODES by default (24k)"
    );
    assert_eq!(select, PathSelect::All, "ALL PATHS by default (24ai)");
    assert_eq!(to_node.tables, vec![1]);
    assert!(to_node.filter.is_some());
    let p = st.tree.rels.last().expect("the projection");
    assert_eq!(p.columns[0].ty, crossdb_types::ty::Type::Path);
}

#[test]
fn reach_hops_and_each_filters_use_locals() {
    let st = bind(
        "MATCH ON supply NODE c IS Customer
         |> REACH SHORTEST $k PATHS (FOLLOW OUT SHIPS_TO AS e TO m WHERE m.city <> 'Leeds')
            1 OR MORE TIMES EACH EDGE x WHERE x.id > 0 TO w
         |> SELECT w",
    );
    let (r, op) = st
        .tree
        .rels
        .iter()
        .enumerate()
        .find(|(_, r)| matches!(r.op, RelOp::PathSearch { .. }))
        .map(|(i, r)| (i, r.op.clone()))
        .expect("a PathSearch");
    let RelOp::PathSearch {
        unit,
        select,
        each_edge,
        locals,
        ..
    } = op
    else {
        unreachable!()
    };
    let Repeat::Hops(hops) = unit else {
        panic!("{unit:?}")
    };
    assert_eq!(hops.len(), 1);
    assert_eq!((hops[0].via, hops[0].to), (Some(0), 1));
    assert_eq!(locals.len(), 3, "e, m and x");
    let PathSelect::Shortest(k) = select else {
        panic!("{select:?}")
    };
    assert!(matches!(st.tree.expr(k).kind, ExprKind::Param(_)));
    assert_eq!(each_edge.len(), 1);
    // The hop's filter reads m as a local of the PathSearch.
    let f = hops[0].to_node.filter.expect("m's WHERE");
    let mut found = false;
    let mut stack = vec![f];
    while let Some(e) = stack.pop() {
        match &st.tree.expr(e).kind {
            ExprKind::Local { rel, index } => {
                assert_eq!((rel.0 as usize, *index), (r, 1));
                found = true;
            }
            ExprKind::Op { args, .. } => stack.extend(args),
            ExprKind::Cast { expr, .. } => stack.push(*expr),
            _ => {}
        }
    }
    assert!(found, "m is a local column");
}

#[test]
fn reach_locals_are_not_visible_after_it() {
    let e = bind_err(
        "MATCH ON supply NODE c IS Customer
         |> REACH (FOLLOW OUT SHIPS_TO AS e TO m) 1 TIMES TO w
         |> SELECT m",
    );
    assert_eq!(e.code.as_str(), "CQ-PIPE-0002", "{e:?}");
}

#[test]
fn unbounded_repeats_need_a_selection() {
    let e = bind_err(
        "MATCH ON supply NODE c IS Customer |> REACH REPEATS ALLOWED OUT ANY LABEL 1 OR MORE TIMES TO w",
    );
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0009", "{e:?}");
    bind(
        "MATCH ON supply NODE c IS Customer |> REACH ANY PATH REPEATS ALLOWED OUT ANY LABEL 1 OR MORE TIMES TO w",
    );
    let e = bind_err("MATCH ON supply NODE c IS Customer |> REACH OUT ANY LABEL 3 TO 1 TIMES TO w");
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0008", "{e:?}");
}

#[test]
fn label_tests_keep_their_tree() {
    let st = bind("MATCH ON supply NODE n |> WHERE n IS (Customer OR Warehouse) |> SELECT n");
    let found = st.tree.exprs.iter().any(|e| {
        matches!(&e.kind, ExprKind::Op { op: crossdb_bind::bound::Op::Labeled(LabelTree::Or(xs)), .. } if xs.len() == 2)
    });
    assert!(found);
}

#[test]
fn graph_writes_bind_to_their_tables() {
    let st = bind("ADD NODE ON supply c IS Customer WITH (id = 99, name = 'Cog')");
    let w = ops(&st)
        .into_iter()
        .find_map(|o| match o {
            RelOp::GraphWrite { write, .. } => Some(write),
            _ => None,
        })
        .expect("a GraphWrite");
    let GraphWrite::AddNode { table, columns, .. } = w else {
        panic!("{w:?}")
    };
    assert_eq!((table, columns), (0, vec![0, 1]));
    let st = bind(
        "MATCH ON supply NODE c IS Customer WHERE c.id = 1
         |> MATCH ON supply NODE w IS Warehouse WHERE w.id = 2
         |> CONNECT c TO w BY SHIPS_TO WITH (id = 7) AS e
         |> CHANGE c SET name = 'Cogs'",
    );
    let writes: Vec<GraphWrite> = ops(&st)
        .into_iter()
        .filter_map(|o| match o {
            RelOp::GraphWrite { write, .. } => Some(write),
            _ => None,
        })
        .collect();
    assert!(matches!(
        writes[0],
        GraphWrite::Connect {
            from: 0,
            to: 1,
            alias: true,
            ..
        }
    ));
    assert!(matches!(
        &writes[1],
        GraphWrite::Change {
            var: 0,
            edge: false,
            ..
        }
    ));
    let st = bind("MATCH ON supply NODE c IS Customer WHERE c.id = 99 |> REMOVE NODE c");
    assert!(ops(&st).iter().any(|o| matches!(
        o,
        RelOp::GraphWrite {
            write: GraphWrite::RemoveNode { .. },
            ..
        }
    )));
}

#[test]
fn graph_write_refusals() {
    let e = bind_err("ADD NODE c IS Customer WITH (id = 1, name = 'a')");
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0002", "{e:?}");
    let e = bind_err("ADD NODE ON supply c IS Supplier WITH (id = 1)");
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0006", "{e:?}");
    let e = bind_err("ADD NODE ON supply c IS Customer WITH (zip = 1)");
    assert_eq!(e.code.as_str(), "CQ-NAME-0002", "{e:?}");
    let e = bind_err("MATCH ON supply NODE c IS Customer |> DISCONNECT c");
    assert_eq!(e.code.as_str(), "CQ-GRAPH-0004", "{e:?}");
    // Graph writes chain (24w), but a relational change after them is a second change (25t).
    bind("MATCH ON supply NODE c IS Customer |> CHANGE c SET name = 'x' |> REMOVE NODE c");
    let e = bind_err(
        "MATCH ON supply NODE c IS Customer |> REMOVE NODE c |> SELECT 1 AS id, 'a' AS name |> INSERT INTO customers",
    );
    assert_eq!(e.code.as_str(), "CQ-DML-0009", "{e:?}");
}
