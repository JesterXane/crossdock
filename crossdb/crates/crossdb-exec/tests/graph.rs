//! Graph step execution (DB 18 decisions 240 to 249, on pipe CrossQL's MATCH, FOLLOW and REACH since JAM-1057
//! decisions 24 and 25): property graphs on tables, searched through the edge tables' adjacency by DB 18's path
//! search. GQL's path unions, match modes, property maps and group variables are gone (decision 24r).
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

/// How many paths `REACH {reach} TO b` finds from city A.
fn count(db: &Arc<Db>, reach: &str) -> i64 {
    let rows = q(
        db,
        &format!(
            "MATCH ON roads NODE a WHERE a.id = 'A' |> REACH {reach} TO b |> AGGREGATE count(*) AS n"
        ),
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
        "MATCH ON roads NODE a IS City WHERE a.id = 'A' |> FOLLOW OUT ROAD AS r TO b IS City |> SELECT b.id AS b",
    );
    assert_eq!(texts(&out), ["B", "C"]);
    let into = q(
        &db,
        "MATCH ON roads NODE a WHERE a.id = 'C' |> FOLLOW IN ROAD AS r TO b |> SELECT b.id AS b",
    );
    assert_eq!(texts(&into), ["A", "B"]);
    // Either direction: road 3 into D and the loop 6, which matches once.
    let any = q(
        &db,
        "MATCH ON roads NODE d WHERE d.id = 'D' |> FOLLOW EITHER ROAD AS r TO x |> SELECT r.id AS r, x.id AS x",
    );
    assert_eq!(texts(&any), ["Int64(3) C", "Int64(6) D"]);
}

#[test]
fn properties_and_element_filters() {
    let db = roads();
    let out = q(
        &db,
        "MATCH ON roads NODE a WHERE a.pop < 25 |> FOLLOW OUT ROAD AS r WHERE r.km > 6 TO b \
         |> SELECT a.id AS a, b.id AS b",
    );
    assert_eq!(texts(&out), ["A C", "B C"]);
    let gt = q(
        &db,
        "FROM GRAPH_TABLE (roads MATCH NODE x |> FOLLOW OUT ROAD AS e WHERE e.km = 2 TO y \
         COLUMNS (x.id AS a, y.id AS b)) |> SELECT a, b",
    );
    assert_eq!(texts(&gt), ["C D"]);
}

#[test]
fn bounds_under_no_repeated_edges() {
    let db = roads();
    let out = q(
        &db,
        "MATCH ON roads NODE a WHERE a.id = 'A' |> REACH NO REPEATED EDGES OUT ROAD 1 TO 2 TIMES TO b \
         |> SELECT b.id AS b",
    );
    // A->B, A->C, A->B->C, A->C->D, A->C->A.
    assert_eq!(texts(&out), ["A", "B", "C", "C", "D"]);
    let lens = q(
        &db,
        "MATCH ON roads NODE a WHERE a.id = 'A' |> REACH NO REPEATED EDGES OUT ROAD 2 TIMES TO b AS p \
         |> SELECT PATH_LENGTH(p) AS n",
    );
    assert_eq!(lens.len(), 3);
    assert!(lens.iter().all(|r| r[0] == l(2)));
}

#[test]
fn repetition_rules_prune_the_search() {
    let db = roads();
    assert_eq!(count(&db, "NO REPEATED EDGES OUT ROAD 1 OR MORE TIMES"), 16);
    // NO REPEATED NODES is the default, and the start node counts: C->A doesn't return to A.
    assert_eq!(count(&db, "NO REPEATED NODES OUT ROAD 1 OR MORE TIMES"), 5);
    assert_eq!(count(&db, "OUT ROAD 1 OR MORE TIMES"), 5);
    // A FOLLOW sequence as the repeat unit, under the same rule.
    assert_eq!(count(&db, "(FOLLOW OUT ROAD TO y) 1 OR MORE TIMES"), 5);
    // REPEATS ALLOWED with an upper bound: every walk of 1 to 3 roads (2, 3 and 5 of each length).
    assert_eq!(count(&db, "REPEATS ALLOWED OUT ROAD 1 TO 3 TIMES"), 10);
}

#[test]
fn path_selections() {
    let db = roads();
    let any = q(
        &db,
        "MATCH ON roads NODE a WHERE a.id = 'A' \
         |> REACH SHORTEST PATH REPEATS ALLOWED OUT ROAD 1 OR MORE TIMES TO b AS p \
         |> SELECT b.id AS b, PATH_LENGTH(p) AS n",
    );
    assert_eq!(
        texts(&any),
        ["A Int64(2)", "B Int64(1)", "C Int64(1)", "D Int64(2)"]
    );
    let all = q(
        &db,
        "MATCH ON roads NODE a WHERE a.id = 'B' \
         |> REACH ALL SHORTEST PATHS REPEATS ALLOWED OUT ROAD 1 OR MORE TIMES TO b AS p WHERE b.id = 'A' \
         |> SELECT PATH_LENGTH(p) AS n",
    );
    assert_eq!(all, vec![vec![l(2)]]);
    // Walks may repeat elements: the selection keeps the search finite.
    assert_eq!(
        count(
            &db,
            "SHORTEST 2 PATHS REPEATS ALLOWED OUT ROAD 1 OR MORE TIMES"
        ),
        8
    );
    let to_d = |sel: &str| {
        q(
            &db,
            &format!(
                "MATCH ON roads NODE a WHERE a.id = 'A' |> REACH {sel} OUT ROAD 1 OR MORE TIMES TO b WHERE b.id = 'D'"
            ),
        )
        .len()
    };
    assert_eq!(to_d("ANY 2 PATHS"), 2);
    assert_eq!(to_d("ANY PATH"), 1);
}

#[test]
fn follow_steps_join_on_the_current_node() {
    let db = roads();
    let out = q(
        &db,
        "MATCH ON roads NODE a WHERE a.id = 'A' |> FOLLOW OUT ROAD AS r1 TO b |> FOLLOW OUT ROAD AS r2 TO c \
         |> SELECT b.id AS b, c.id AS c",
    );
    assert_eq!(texts(&out), ["B C", "C A", "C D"]);
    // Each FOLLOW is its own join step (decision 24o): two hops may take the same edge, here the loop at D, unless
    // a WHERE excludes it.
    let loops = |filter: &str| {
        q(
            &db,
            &format!(
                "MATCH ON roads NODE a WHERE a.id = 'D' |> FOLLOW OUT ROAD AS r1 TO b \
                 |> FOLLOW OUT ROAD AS r2 TO c {filter}|> SELECT c.id AS c"
            ),
        )
        .len()
    };
    assert_eq!(loops(""), 1);
    assert_eq!(loops("|> WHERE r2 <> r1 "), 0);
}

#[test]
fn optional_follow_keeps_rows_without_a_match() {
    let db = roads();
    let out = q(
        &db,
        "MATCH ON roads NODE a IS City |> OPTIONAL FOLLOW OUT ROAD AS r TO b WHERE b.id = 'D' \
         |> SELECT a.id AS a, b.id AS b",
    );
    assert_eq!(texts(&out), ["A NULL", "B NULL", "C D", "D D"]);
}

#[test]
fn filters_hold_for_each_repetition() {
    let db = roads();
    // Each repetition's road is longer than 6 km: A->C (9), A->C->A (9, 9).
    for reach in [
        "NO REPEATED EDGES (FOLLOW OUT ROAD AS r WHERE r.km > 6 TO y) 1 TO 2 TIMES",
        "NO REPEATED EDGES OUT ROAD 1 TO 2 TIMES EACH EDGE r WHERE r.km > 6",
    ] {
        let out = q(
            &db,
            &format!(
                "MATCH ON roads NODE a WHERE a.id = 'A' |> REACH {reach} TO b |> SELECT b.id AS b"
            ),
        );
        assert_eq!(texts(&out), ["A", "C"], "{reach}");
    }
}

#[test]
fn a_negative_or_null_count_or_bound_is_an_error() {
    let db = roads();
    let run = |sql: &str, params: Vec<Option<crossdb_types::value::Value>>| {
        let text = ir_text(&db, sql);
        try_ir_params(&db, &text, params)
    };
    let shortest = "MATCH ON roads NODE a WHERE a.id = 'A' \
                    |> REACH SHORTEST $1 PATHS REPEATS ALLOWED OUT ROAD 1 OR MORE TIMES TO b |> SELECT b.id AS b";
    assert_eq!(run(shortest, vec![l(1)]).unwrap().len(), 4);
    // Decisions 25di and 25dj: a negative or NULL count or bound, or a lower bound above the upper one.
    let bounds = "MATCH ON roads NODE a WHERE a.id = 'A' \
                  |> REACH NO REPEATED EDGES OUT ROAD $1 TO $2 TIMES TO b |> SELECT b.id AS b";
    assert_eq!(run(bounds, vec![l(1), l(2)]).unwrap().len(), 5);
    for (sql, params) in [
        (shortest, vec![l(-1)]),
        (shortest, vec![None]),
        (bounds, vec![l(-1), l(2)]),
        (bounds, vec![l(1), None]),
        (bounds, vec![l(3), l(1)]),
    ] {
        let e = run(sql, params.clone()).unwrap_err();
        assert_eq!(
            (e.code, e.sqlstate),
            ("CQ-RUN-0022", "22023"),
            "{params:?}: {e}"
        );
    }
}

#[test]
fn a_path_read_from_its_last_node() {
    let db = roads();
    // The search starts at the node the MATCH seeks and runs against the edges' direction.
    let sql = "MATCH ON roads NODE b WHERE b.id = 'D' |> FOLLOW IN ROAD AS r TO a |> SELECT a.id AS a, r.id AS r";
    let ops = plan_ops(&db, sql);
    // NodeScan reads its node through an ElementScan, here a seek on city's key.
    assert_eq!(ops[2..4], ["NodeScan", "ElementScan index-seek"], "{ops:?}");
    assert_eq!(texts(&q(&db, sql)), ["C Int64(3)", "D Int64(6)"]);
    let two = q(
        &db,
        "MATCH ON roads NODE b WHERE b.id = 'D' |> REACH NO REPEATED EDGES IN ROAD 2 TIMES TO a |> SELECT a.id AS a",
    );
    // B->C->D, A->C->D, C->D->D (D->D->D repeats the loop).
    assert_eq!(texts(&two), ["A", "B", "C"]);
}

#[test]
fn a_path_holds_its_nodes_and_edges() {
    let db = roads();
    let out = q(
        &db,
        "MATCH ON roads NODE a WHERE a.id = 'A' |> REACH NO REPEATED EDGES OUT ROAD 2 TIMES TO b AS p |> SELECT p",
    );
    assert_eq!(out.len(), 3);
    for r in &out {
        let Some(crossdb_types::value::Value::Path(p)) = &r[0] else {
            panic!("{r:?}");
        };
        assert_eq!(p.len(), 5);
    }
}

#[test]
fn the_search_reads_endpoint_columns_without_an_adjacency_index() {
    let with = roads();
    let without = Db::without_adjacency(ROADS);
    for (t, rows) in [("city", city_rows()), ("road", road_rows())] {
        without.insert(t, rows);
    }
    for sql in [
        "MATCH ON roads NODE a WHERE a.id = 'A' |> REACH NO REPEATED EDGES OUT ROAD 1 TO 3 TIMES TO b |> SELECT b.id AS b",
        "MATCH ON roads NODE b WHERE b.id = 'C' |> FOLLOW IN ROAD AS r TO a |> SELECT a.id AS a",
        "MATCH ON roads NODE a WHERE a.id = 'B' |> REACH SHORTEST PATH REPEATS ALLOWED EITHER ROAD 1 OR MORE TIMES TO b \
         |> SELECT b.id AS b",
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

/// Graph writes (JAM-1057 decision 25dn): each verb becomes an insert, update or delete on the table its element
/// lives in, and the next statement sees the change.
#[test]
fn graph_writes_change_the_mapped_tables() {
    let db = roads();
    // ADD NODE inserts a city and binds the new node, which a SELECT after it reads.
    let (n, rows) = try_change(
        &db,
        "ADD NODE ON roads e IS City WITH (id = 'E', pop = 50) |> SELECT e.id AS id, e.pop AS pop",
    )
    .unwrap();
    assert_eq!(n, 1);
    assert_eq!(texts(&rows), ["E Int64(50)"]);
    assert_eq!(
        texts(&q(&db, "FROM city |> WHERE id = 'E' |> SELECT id, pop")),
        ["E Int64(50)"]
    );
    // CONNECT inserts a road whose endpoint columns are the two nodes' keys.
    assert_eq!(
        change(
            &db,
            "MATCH ON roads NODE a WHERE a.id = 'D' |> MATCH ON roads NODE b WHERE b.id = 'E' \
             |> CONNECT a TO b BY ROAD WITH (id = 7, km = 3)"
        ),
        1
    );
    assert_eq!(
        texts(&q(&db, "FROM road |> WHERE id = 7 |> SELECT src, dst, km")),
        ["D E Int64(3)"]
    );
    assert_eq!(
        texts(&q(
            &db,
            "MATCH ON roads NODE a WHERE a.id = 'D' |> FOLLOW OUT ROAD TO b |> SELECT b.id"
        )),
        ["D", "E"]
    );
    // CHANGE updates the element's row.
    assert_eq!(
        change(
            &db,
            "MATCH ON roads NODE c IS City WHERE c.id = 'E' |> CHANGE c SET pop = 55"
        ),
        1
    );
    assert_eq!(
        texts(&q(&db, "FROM city |> WHERE id = 'E' |> SELECT pop")),
        ["Int64(55)"]
    );
    // A node with edges can't be removed: the road's foreign key restricts the delete (decision 24u).
    let e = try_change(
        &db,
        "MATCH ON roads NODE c WHERE c.id = 'E' |> REMOVE NODE c",
    )
    .unwrap_err();
    assert_eq!(e.sqlstate, "23503", "{e:?}");
    // DISCONNECT deletes the edge's row; then the node can go.
    assert_eq!(
        change(
            &db,
            "MATCH ON roads NODE a WHERE a.id = 'D' |> FOLLOW OUT ROAD AS r TO b WHERE b.id = 'E' |> DISCONNECT r"
        ),
        1
    );
    assert!(q(&db, "FROM road |> WHERE id = 7 |> SELECT id").is_empty());
    assert_eq!(
        change(
            &db,
            "MATCH ON roads NODE c WHERE c.id = 'E' |> REMOVE NODE c"
        ),
        1
    );
    assert!(q(&db, "FROM city |> WHERE id = 'E' |> SELECT id").is_empty());
}

/// A chain of graph writes is one change (decision 25t): the count is every row it changed, and a missing
/// NOT NULL property fails as an insert does.
#[test]
fn a_chain_of_graph_writes_is_one_change() {
    let db = roads();
    assert_eq!(
        change(
            &db,
            "ADD NODE ON roads e IS City WITH (id = 'E', pop = 1) \
             |> ADD NODE ON roads f IS City WITH (id = 'F', pop = 2) \
             |> CONNECT e TO f BY ROAD WITH (id = 8, km = 4)"
        ),
        3
    );
    assert_eq!(
        texts(&q(&db, "FROM road |> WHERE id = 8 |> SELECT src, dst")),
        ["E F"]
    );
    let e = try_change(&db, "ADD NODE ON roads g IS City WITH (id = 'G')").unwrap_err();
    assert_eq!(e.sqlstate, "23502", "{e:?}");
    assert!(q(&db, "FROM city |> WHERE id = 'G' |> SELECT id").is_empty());
}
