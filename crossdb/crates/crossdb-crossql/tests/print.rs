//! The canonical printer and statement fingerprints (decision 7).
#![forbid(unsafe_code)]

use crossdb_crossql::fingerprint;
use crossdb_crossql::parse::parse;
use crossdb_crossql::print;

fn one(text: &str) -> (String, fingerprint::Fingerprint) {
    let s = parse(text);
    assert!(s.is_ok(), "{text}: {:?}", s.diagnostics);
    assert_eq!(s.statements.len(), 1, "{text}");
    let st = &s.statements[0];
    (print::statement(text, st), fingerprint::of(text, st))
}

fn printed(text: &str) -> String {
    one(text).0
}

fn masked(text: &str) -> String {
    one(text).1.text
}

#[test]
fn prints_canonical_text() {
    let cases = [
        (
            "from t |> where x=1 |> select a,b",
            "FROM t |> WHERE x = 1 |> SELECT a, b",
        ),
        (
            "FROM a |> INNER JOIN b ON a.x = b.x",
            "FROM a |> JOIN b ON a.x = b.x",
        ),
        (
            "from t |> aggregate count(*) as n group by a |> where n>1",
            "FROM t |> AGGREGATE count(*) AS n GROUP BY a |> WHERE n > 1",
        ),
        (
            "FROM t |> SELECT (a + b) * -c",
            "FROM t |> SELECT (a + b) * -c",
        ),
        (
            "FROM t |> SELECT CAST(a AS DECIMAL(10, 2)), a::BIGINT",
            "FROM t |> SELECT CAST(a AS DECIMAL(10, 2)), a::BIGINT",
        ),
        (
            "FROM t |> ORDER BY a DESC NULLS LAST |> LIMIT 5 OFFSET 10",
            "FROM t |> ORDER BY a DESC NULLS LAST |> LIMIT 5 OFFSET 10",
        ),
        (
            "match on g node c is Customer where c.id = 1 |> follow out places to o is \"Order\" |> select o.id",
            "MATCH ON g NODE c IS Customer WHERE c.id = 1 |> FOLLOW OUT places TO o IS \"Order\" |> SELECT o.id",
        ),
    ];
    for (input, want) in cases {
        assert_eq!(printed(input), want, "{input}");
        // The canonical text prints as itself.
        assert_eq!(printed(want), want, "{want}");
    }
}

#[test]
fn masks_literals_parameters_and_constant_lists() {
    let cases = [
        (
            "FROM t |> WHERE b = 42 AND c = 'x' |> SELECT a",
            "FROM t |> WHERE b = ? AND c = ? |> SELECT a",
        ),
        (
            "FROM t |> WHERE b IN (1, 2, 3)",
            "FROM t |> WHERE b IN (?...)",
        ),
        // One constant in parentheses is an IN list too.
        ("FROM t |> WHERE b IN (1)", "FROM t |> WHERE b IN (?...)"),
        ("FROM t |> WHERE b IN (c)", "FROM t |> WHERE b IN (c)"),
        (
            "FROM t |> WHERE b = $p AND c = -1",
            "FROM t |> WHERE b = ? AND c = ?",
        ),
        (
            "VALUES (1, 'x'), (2, 'y') |> INSERT INTO t (a, b)",
            "VALUES (?...) |> INSERT INTO t (a, b)",
        ),
        ("FROM T |> SELECT A", "FROM t |> SELECT a"),
        ("FROM t |> SELECT \"A\"", "FROM t |> SELECT \"A\""),
        // JSON keys keep their case, quoted or not (decision 16); the document column is a name and folds.
        (
            "FROM t |> SELECT D NAVIGATE Shipping[0].Zip",
            "FROM t |> SELECT d NAVIGATE \"Shipping\"[?].\"Zip\"",
        ),
        (
            "FROM t |> WHERE d HAS \"Shipping\".zip",
            "FROM t |> WHERE d HAS \"Shipping\".\"zip\"",
        ),
        // Repetition bounds are constants too.
        (
            "MATCH ON g NODE a |> REACH OUT part_of 1 TO 3 TIMES TO b",
            "MATCH ON g NODE a |> REACH OUT part_of ? TO ? TIMES TO b",
        ),
    ];
    for (input, want) in cases {
        assert_eq!(masked(input), want, "{input}");
    }
}

#[test]
fn same_shape_same_fingerprint() {
    let a = one("from t |> where b in (1,2) and c = 'x' |> select a").1;
    let b = one("FROM T /* c */ |> WHERE B IN (7, 8, 9, 10) AND C = $p |> SELECT A").1;
    assert_eq!(a, b);
    let c = one("FROM t |> WHERE b IN (x, 2) AND c = 'x' |> SELECT a").1;
    assert_ne!(a.hash, c.hash);
}
