//! Graph MATCH execution (DB 18 decisions 240 to 249): patterns over property graphs on tables, searched through
//! the edge tables' adjacency.
#![forbid(unsafe_code)]

mod common;

use std::sync::Arc;

use common::*;

const ROADS: &str = "CREATE TABLE city (id TEXT PRIMARY KEY, pop BIGINT NOT NULL);
CREATE TABLE road (id BIGINT PRIMARY KEY, src TEXT NOT NULL REFERENCES city (id),
  dst TEXT NOT NULL REFERENCES city (id), km BIGINT NOT NULL);
CREATE INDEX road_src ON road (src);
CREATE INDEX road_dst ON road (dst);
CREATE PROPERTY GRAPH roads
  NODE TABLES (city KEY (id) LABEL City PROPERTIES (id, pop))
  EDGE TABLES (road KEY (id) SOURCE KEY (src) REFERENCES city (id)
    DESTINATION KEY (dst) REFERENCES city (id) LABEL ROAD PROPERTIES (id, km));
";

/// Cities A to D; roads 1 A->B, 2 B->C, 3 C->D, 4 A->C, 5 C->A and the loop 6 D->D.
fn roads() -> Arc<Db> {
    let db = Db::new(ROADS);
    db.insert(
        "city",
        vec![
            vec![t("A"), l(10)],
            vec![t("B"), l(20)],
            vec![t("C"), l(30)],
            vec![t("D"), l(40)],
        ],
    );
    db.insert(
        "road",
        vec![
            vec![l(1), t("A"), t("B"), l(5)],
            vec![l(2), t("B"), t("C"), l(7)],
            vec![l(3), t("C"), t("D"), l(2)],
            vec![l(4), t("A"), t("C"), l(9)],
            vec![l(5), t("C"), t("A"), l(9)],
            vec![l(6), t("D"), t("D"), l(1)],
        ],
    );
    db
}

fn texts(rows: &[Row]) -> Vec<String> {
    let mut out: Vec<String> = rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|v| match v {
                    Some(crossdb_types::value::Value::Text(s)) => s.clone(),
                    Some(v) => format!("{v:?}"),
                    None => "NULL".into(),
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    out.sort();
    out
}

fn count(db: &Arc<Db>, pattern: &str) -> i64 {
    let rows = q(
        db,
        &format!("SELECT count(*) AS n FROM GRAPH_TABLE (roads MATCH {pattern} COLUMNS (1 AS x))"),
    );
    match &rows[0][0] {
        Some(crossdb_types::value::Value::Int64(n)) => *n,
        other => panic!("{other:?}"),
    }
}

#[test]
fn one_hop_in_each_direction() {
    let db = roads();
    let out = q(
        &db,
        "USE roads MATCH (a:City)-[r:ROAD]->(b:City) WHERE a.id = 'A' RETURN b.id AS b",
    );
    assert_eq!(texts(&out), ["B", "C"]);
    let into = q(
        &db,
        "USE roads MATCH (a)<-[r]-(b) WHERE a.id = 'C' RETURN b.id AS b",
    );
    assert_eq!(texts(&into), ["A", "B"]);
    // Either direction: road 3 into D and the loop 6, which matches once.
    let any = q(
        &db,
        "USE roads MATCH (d)-[r]-(x) WHERE d.id = 'D' RETURN r.id AS r, x.id AS x",
    );
    assert_eq!(texts(&any), ["Int64(3) C", "Int64(6) D"]);
    // Graphs over tables are directed: an undirected edge pattern matches nothing.
    assert_eq!(count(&db, "(a)~[r]~(b)"), 0);
}

#[test]
fn properties_and_element_filters() {
    let db = roads();
    let out = q(
        &db,
        "USE roads MATCH (a WHERE a.pop < 25)-[r WHERE r.km > 6]->(b) RETURN a.id AS a, b.id AS b",
    );
    assert_eq!(texts(&out), ["A C", "B C"]);
    let gt = q(
        &db,
        "SELECT a, b FROM GRAPH_TABLE (roads MATCH (x)-[e]->(y) WHERE e.km = 2 COLUMNS (x.id AS a, y.id AS b))",
    );
    assert_eq!(texts(&gt), ["C D"]);
}

#[test]
fn bounded_quantifiers_under_different_edges() {
    let db = roads();
    let out = q(
        &db,
        "USE roads MATCH (a WHERE a.id = 'A')-[r]->{1,2}(b) RETURN b.id AS b",
    );
    // A->B, A->C, A->B->C, A->C->D, A->C->A.
    assert_eq!(texts(&out), ["A", "B", "C", "C", "D"]);
    let lens = q(
        &db,
        "USE roads MATCH p = (a WHERE a.id = 'A')-[r]->{2}(b) RETURN PATH_LENGTH(p) AS n",
    );
    assert_eq!(lens.len(), 3);
    assert!(lens.iter().all(|r| r[0] == l(2)));
}

#[test]
fn path_modes_prune_the_search() {
    let db = roads();
    assert_eq!(count(&db, "TRAIL (a WHERE a.id = 'A')-[]->+(b)"), 16);
    assert_eq!(count(&db, "ACYCLIC (a WHERE a.id = 'A')-[]->+(b)"), 5);
    assert_eq!(count(&db, "SIMPLE (a WHERE a.id = 'A')-[]->+(b)"), 7);
    // A restrictive parenthesized path bounds what is inside it.
    assert_eq!(count(&db, "(a WHERE a.id = 'A')(ACYCLIC ()-[]->+())(b)"), 5);
}

#[test]
fn selective_prefixes() {
    let db = roads();
    let any = q(
        &db,
        "USE roads MATCH p = ANY SHORTEST (a WHERE a.id = 'A')-[]->+(b) RETURN b.id AS b, PATH_LENGTH(p) AS n",
    );
    assert_eq!(
        texts(&any),
        ["A Int64(2)", "B Int64(1)", "C Int64(1)", "D Int64(2)"]
    );
    let all = q(
        &db,
        "USE roads MATCH p = ALL SHORTEST (a WHERE a.id = 'B')-[]->+(b WHERE b.id = 'A') RETURN PATH_LENGTH(p) AS n",
    );
    assert_eq!(all, vec![vec![l(2)]]);
    // Walks may repeat elements: the walk limit keeps the search finite.
    assert_eq!(
        count(
            &db,
            "REPEATABLE ELEMENTS SHORTEST 2 (a WHERE a.id = 'A')-[]->+(b)"
        ),
        8
    );
    assert_eq!(
        count(
            &db,
            "REPEATABLE ELEMENTS SHORTEST 2 GROUPS (a WHERE a.id = 'A')-[]->+(b WHERE b.id = 'D')"
        ),
        3
    );
    assert_eq!(
        count(&db, "ANY 2 (a WHERE a.id = 'A')-[]->+(b WHERE b.id = 'D')"),
        2
    );
    assert_eq!(
        count(
            &db,
            "(a WHERE a.id = 'A')-[]->+(b WHERE b.id = 'D') KEEP ANY"
        ),
        1
    );
}

#[test]
fn union_and_multiset_alternation() {
    let db = roads();
    assert_eq!(
        count(
            &db,
            "(a WHERE a.id = 'A')-[]->(b) | (a WHERE a.id = 'A')-[]->(b)"
        ),
        2
    );
    assert_eq!(
        count(
            &db,
            "(a WHERE a.id = 'A')-[]->(b) |+| (a WHERE a.id = 'A')-[]->(b)"
        ),
        4
    );
}

#[test]
fn path_patterns_join_on_shared_variables() {
    let db = roads();
    let out = q(
        &db,
        "USE roads MATCH (a WHERE a.id = 'A')-[r1]->(b), (b)-[r2]->(c) RETURN b.id AS b, c.id AS c",
    );
    assert_eq!(texts(&out), ["B C", "C A", "C D"]);
    // DIFFERENT EDGES across path patterns: the loop can't be both r1 and r2.
    assert_eq!(
        count(&db, "(a WHERE a.id = 'D')-[r1]->(b), (b)-[r2]->(c)"),
        0
    );
    assert_eq!(
        count(
            &db,
            "REPEATABLE ELEMENTS (a WHERE a.id = 'D')-[r1]->(b), (b)-[r2]->(c)"
        ),
        1
    );
}

#[test]
fn optional_match_keeps_rows_without_a_match() {
    let db = roads();
    let out = q(
        &db,
        "USE roads MATCH (a:City) OPTIONAL MATCH (a)-[r]->(b WHERE b.id = 'D') RETURN a.id AS a, b.id AS b",
    );
    assert_eq!(texts(&out), ["A NULL", "B NULL", "C D", "D D"]);
}

#[test]
fn parenthesized_filters_and_group_variables() {
    let db = roads();
    // Each iteration's road is longer than 6 km.
    let out = q(
        &db,
        "USE roads MATCH (a WHERE a.id = 'A')((x)-[r]->(y) WHERE r.km > 6){1,2}(b) RETURN b.id AS b",
    );
    // A->C (9), A->C->A (9, 9).
    assert_eq!(texts(&out), ["A", "C"]);
}

#[test]
fn a_negative_path_count_is_an_error() {
    let db = roads();
    let text = ir_text(
        &db,
        "USE roads MATCH SHORTEST 2 (a WHERE a.id = 'A')-[]->+(b) RETURN b.id AS b",
    );
    let bad = text
        .replace("shortest lit(INT64, 2)", "shortest $1")
        .replacen("\ncol ", "\nparam $1 INT64 null\ncol ", 1);
    assert_ne!(bad, text, "{text}");
    let ok = try_ir_params(&db, &bad, vec![l(1)]).unwrap();
    assert_eq!(ok.len(), 4);
    for v in [l(-1), None] {
        let e = try_ir_params(&db, &bad, vec![v]).unwrap_err();
        assert_eq!((e.code, e.sqlstate), ("CQ-RUN-0022", "22023"), "{e}");
    }
}

#[test]
fn a_path_read_from_its_last_node() {
    let db = roads();
    // Only the last node has a seek, so the planner reads the path from it and the search runs reversed.
    let ops = plan_ops(
        &db,
        "USE roads MATCH (a)-[r]->(b WHERE b.id = 'D') RETURN a.id AS a",
    );
    assert!(
        ops.contains(&"ElementScan index-seek".to_string()),
        "{ops:?}"
    );
    let out = q(
        &db,
        "USE roads MATCH (a)-[r]->(b WHERE b.id = 'D') RETURN a.id AS a, r.id AS r",
    );
    assert_eq!(texts(&out), ["C Int64(3)", "D Int64(6)"]);
    let two = q(
        &db,
        "USE roads MATCH (a)-[r]->{2}(b WHERE b.id = 'D') RETURN a.id AS a",
    );
    // B->C->D, A->C->D, C->D->D (D->D->D repeats the loop).
    assert_eq!(texts(&two), ["A", "B", "C"]);
}

#[test]
fn group_variables_are_lists() {
    let db = roads();
    let out = q(
        &db,
        "USE roads MATCH p = (a WHERE a.id = 'A')-[e]->{2}(b) RETURN e AS e, p AS p",
    );
    assert_eq!(out.len(), 3);
    for r in &out {
        let Some(crossdb_types::value::Value::Array(es)) = &r[0] else {
            panic!("{r:?}");
        };
        assert_eq!(es.len(), 2);
        assert!(
            es.iter()
                .all(|e| matches!(e, Some(crossdb_types::value::Value::Edge(_))))
        );
        let Some(crossdb_types::value::Value::Path(p)) = &r[1] else {
            panic!("{r:?}");
        };
        assert_eq!(p.len(), 5);
    }
    // An element's filter inside a quantifier holds for each iteration; so does a property map.
    let km = q(
        &db,
        "USE roads MATCH (a WHERE a.id = 'A')-[r WHERE r.km > 6]->{1,2}(b) RETURN b.id AS b",
    );
    assert_eq!(texts(&km), ["A", "C"]);
    let map = q(
        &db,
        "USE roads MATCH (a WHERE a.id = 'A')-[r {km: 9}]->{1,2}(b) RETURN b.id AS b",
    );
    assert_eq!(texts(&map), ["A", "C"]);
}

#[test]
fn the_search_reads_endpoint_columns_without_an_adjacency_index() {
    let with = roads();
    let without = Db::without_adjacency(ROADS);
    for (t, rows) in [("city", city_rows()), ("road", road_rows())] {
        without.insert(t, rows);
    }
    for sql in [
        "USE roads MATCH (a WHERE a.id = 'A')-[r]->{1,3}(b) RETURN b.id AS b",
        "USE roads MATCH (a)<-[r]-(b WHERE b.id = 'C') RETURN a.id AS a",
        "USE roads MATCH ANY SHORTEST (a WHERE a.id = 'B')-[]-+(b) RETURN b.id AS b",
    ] {
        assert_eq!(texts(&q(&with, sql)), texts(&q(&without, sql)), "{sql}");
        assert!(!q(&with, sql).is_empty(), "{sql}");
    }
}

fn city_rows() -> Vec<Row> {
    vec![
        vec![t("A"), l(10)],
        vec![t("B"), l(20)],
        vec![t("C"), l(30)],
        vec![t("D"), l(40)],
    ]
}

fn road_rows() -> Vec<Row> {
    vec![
        vec![l(1), t("A"), t("B"), l(5)],
        vec![l(2), t("B"), t("C"), l(7)],
        vec![l(3), t("C"), t("D"), l(2)],
        vec![l(4), t("A"), t("C"), l(9)],
        vec![l(5), t("C"), t("A"), l(9)],
        vec![l(6), t("D"), t("D"), l(1)],
    ]
}

const START_A: &str = "crossdb-ir-text 2
col #1 \"a\" NODE not-null
col #2 \"b\" NODE not-null
col #3 \"r\" EDGE not-null
col #4 \"b\" TEXT null
col #5 \"p\" PATH not-null
col #6 \"n\" INT64 null
%1 = Values cols() rows(())
%2 = Match %1 graph(roads) pattern((#1 where(eq(member<TEXT>(#1, 'id'), lit(TEXT, 'A')))))
";

#[test]
fn expand_follows_one_edge() {
    let db = roads();
    for (dir, want) in [
        ("out", vec!["B", "C"]),
        ("in", vec!["C"]),
        ("any", vec!["B", "C", "C"]),
    ] {
        let head = START_A.replace("col #5 \"p\" PATH not-null\ncol #6 \"n\" INT64 null\n", "");
        let text = format!(
            "{head}%3 = Expand %2 graph(roads) from(#1) edge(\"ROAD\", {dir}) to(#2) via(#3)
%4 = Project %3 out(#4 := member<TEXT>(#2, 'id'))
return %4
"
        );
        let out = try_ir(&db, &text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(texts(&out), want, "{dir}");
    }
}

#[test]
fn path_search_selects_paths() {
    let db = roads();
    let run = |hops: &str, mode: &str, select: &str| {
        let head = START_A.replace("col #3 \"r\" EDGE not-null\n", "");
        let text = format!(
            "{head}%3 = PathSearch %2 graph(roads) from(#1) edge(\"ROAD\", out) hops({hops}) mode({mode}) select({select}) to(#2) path(#5)
%4 = Project %3 out(#4 := member<TEXT>(#2, 'id'), #6 := fn.path_length<INT64>(#5))
return %4
"
        );
        let out = try_ir(&db, &text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        texts(&out)
    };
    assert_eq!(
        run("1..inf", "walk", "shortest lit(INT64, 1)"),
        ["A Int64(2)", "B Int64(1)", "C Int64(1)", "D Int64(2)"]
    );
    assert_eq!(run("1..2", "trail", "all").len(), 5);
    assert_eq!(run("1..inf", "acyclic", "all").len(), 5);
    assert_eq!(run("0..0", "walk", "all"), ["A Int64(0)"]);
}
