//! The bound structure of graph patterns (DB 37 decisions 30 and 32 to 35): simplified path patterns rewritten
//! into edges, search prefixes and their counts, and element filters.

#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::{
    EdgeDirection as D, ExprKind, GraphPattern, LabelTree, PathSearch, PatternElement, PatternTerm,
    RelOp, Statement,
};
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;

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

/// Binds `SETUP` then `query`, and returns the query's statement and its `Match`'s elements and pattern.
fn bind_match(query: &str) -> (Statement, Vec<PatternElement>, GraphPattern) {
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
    let st = sts.pop().expect("the query");
    let (elements, pattern) = st
        .tree
        .rels
        .iter()
        .find_map(|r| match &r.op {
            RelOp::Match {
                elements, pattern, ..
            } => Some((elements.clone(), (**pattern).clone())),
            _ => None,
        })
        .expect("a Match");
    (st, elements, pattern)
}

fn name(n: &str) -> LabelTree {
    LabelTree::Name(crossdb_catalog::Ident {
        text: n.to_string(),
        quoted: false,
    })
}

fn not(t: LabelTree) -> LabelTree {
    LabelTree::Not(Box::new(t))
}

#[test]
fn simplified_paths_become_edges() {
    let (_, els, p) = bind_match(
        "USE supply MATCH (c:Customer)-/ SHIPS_TO <OWNS{1,2} /->(w) RETURN c.name AS name",
    );
    assert_eq!(p.paths.len(), 1);
    let PatternTerm::Concat(ts) = &p.paths[0].term else {
        panic!("{:?}", p.paths[0].term);
    };
    assert!(matches!(ts[0], PatternTerm::Node(0)));
    let PatternTerm::Edge(k, D::Right) = ts[1] else {
        panic!("{:?}", ts[1]);
    };
    assert_eq!(els[k].label_expr, Some(name("SHIPS_TO")));
    assert!(els[k].edge && els[k].variable.is_none());
    let PatternTerm::Quantified {
        term,
        min: 1,
        max: Some(2),
    } = &ts[2]
    else {
        panic!("{:?}", ts[2]);
    };
    let PatternTerm::Edge(k, D::Left) = **term else {
        panic!("{term:?}");
    };
    assert_eq!(els[k].label_expr, Some(name("OWNS")));
    assert!(matches!(ts[3], PatternTerm::Node(_)));
}

#[test]
fn a_negated_simplified_union_is_one_edge() {
    let (_, els, p) =
        bind_match("USE supply MATCH (c)-/ !(SHIPS_TO | OWNS) /-(w) RETURN c.name AS name");
    let PatternTerm::Concat(ts) = &p.paths[0].term else {
        panic!("{:?}", p.paths[0].term);
    };
    let PatternTerm::Edge(k, D::Any) = ts[1] else {
        panic!("{:?}", ts[1]);
    };
    assert_eq!(
        els[k].label_expr,
        Some(not(LabelTree::Or(vec![name("SHIPS_TO"), name("OWNS")])))
    );
    assert_eq!(els.len(), 3, "the union's edges are replaced by one");
}

#[test]
fn a_simplified_conjunction_is_one_edge() {
    let (_, els, p) =
        bind_match("USE supply MATCH (c)~/ SHIPS_TO & !OWNS /~>(w) RETURN c.name AS name");
    let PatternTerm::Concat(ts) = &p.paths[0].term else {
        panic!("{:?}", p.paths[0].term);
    };
    let PatternTerm::Edge(k, D::UndirectedOrRight) = ts[1] else {
        panic!("{:?}", ts[1]);
    };
    assert_eq!(
        els[k].label_expr,
        Some(LabelTree::And(vec![name("SHIPS_TO"), not(name("OWNS"))]))
    );
}

#[test]
fn search_prefixes_and_counts() {
    let (_, _, p) = bind_match(
        "USE supply MATCH SHORTEST (c)-[]->{1,3}(w), SHORTEST GROUP (c)-[]->(v) RETURN c.name AS name",
    );
    for x in &p.paths {
        assert_eq!(
            x.prefix.and_then(|q| q.search),
            Some(PathSearch::AllShortest),
            "a count-less SHORTEST is ALL SHORTEST (decision 34)"
        );
    }
    let (st, _, p) = bind_match(
        "USE supply MATCH ANY $k TRAIL (c)-[]->(w), SHORTEST 2 GROUPS (c)-[]->(v) RETURN c.name AS name",
    );
    let Some(PathSearch::Any(Some(k))) = p.paths[0].prefix.and_then(|q| q.search) else {
        panic!("{:?}", p.paths[0].prefix);
    };
    let ExprKind::Param(i) = st.tree.expr(k).kind else {
        panic!("{:?}", st.tree.expr(k));
    };
    assert_eq!(
        st.params[i].ty,
        crossdb_bind::types::Ty::Known(crossdb_types::ty::Type::Int64)
    );
    let Some(PathSearch::ShortestGroups(k)) = p.paths[1].prefix.and_then(|q| q.search) else {
        panic!("{:?}", p.paths[1].prefix);
    };
    assert_eq!(st.tree.expr(k).kind, ExprKind::Literal("2".into()));
}

#[test]
fn filters_stay_with_their_elements_and_paths() {
    let (_, els, p) = bind_match(
        "USE supply MATCH p = (c:Customer {id: 1})-[e WHERE e.id > 0]->(w) \
         KEEP ANY WHERE w.city = 'York' RETURN c.name AS name",
    );
    assert_eq!(els[0].filter.len(), 1, "the property map");
    assert_eq!(els[1].filter.len(), 1, "the edge's WHERE");
    assert!(els[2].filter.is_empty());
    assert!(p.filter.is_some(), "the pattern's WHERE");
    assert!(
        p.keep
            .is_some_and(|k| k.search == Some(PathSearch::Any(None)))
    );
    assert_eq!(
        p.paths[0].variable,
        Some(3),
        "the path's column follows the elements'"
    );
    assert_eq!(els[1].column, 1);
}
