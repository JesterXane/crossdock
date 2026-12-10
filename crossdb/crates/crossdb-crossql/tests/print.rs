//! The canonical printer and statement fingerprints (decision 7).
#![forbid(unsafe_code)]

use crossdb_crossql::fingerprint;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::parse;
use crossdb_crossql::print;

fn one(text: &str, d: Dialect) -> (String, fingerprint::Fingerprint) {
    let s = parse(text, d);
    assert!(s.is_ok(), "{text}: {:?}", s.diagnostics);
    assert_eq!(s.statements.len(), 1, "{text}");
    let st = &s.statements[0];
    (print::statement(text, st), fingerprint::of(text, st))
}

fn printed(text: &str) -> String {
    one(text, Dialect::CrossQl1).0
}

fn masked(text: &str) -> String {
    one(text, Dialect::CrossQl1).1.text
}

#[test]
fn prints_canonical_text() {
    let cases = [
        (
            "select a,b from t where x=1",
            "SELECT a, b FROM t WHERE x = 1",
        ),
        (
            "SELECT * FROM a INNER JOIN b ON a.x = b.x",
            "SELECT * FROM a JOIN b ON a.x = b.x",
        ),
        (
            "select count(*) from t group by a having count(*)>1",
            "SELECT count(*) FROM t GROUP BY a HAVING count(*) > 1",
        ),
        ("SELECT (a + b) * -c FROM t", "SELECT (a + b) * -c FROM t"),
        (
            "from t |> where x > 1 |> select x",
            "FROM t |> WHERE x > 1 |> SELECT x",
        ),
        (
            "SELECT CAST(a AS DECIMAL(10, 2)) FROM t",
            "SELECT CAST(a AS DECIMAL(10, 2)) FROM t",
        ),
        (
            "SELECT a FROM t ORDER BY a DESC NULLS LAST LIMIT 5 OFFSET 10",
            "SELECT a FROM t ORDER BY a DESC NULLS LAST LIMIT 5 OFFSET 10",
        ),
    ];
    for (input, want) in cases {
        assert_eq!(printed(input), want, "{input}");
    }
}

#[test]
fn masks_literals_parameters_and_constant_lists() {
    let cases = [
        (
            "SELECT a FROM t WHERE b = 42 AND c = 'x'",
            "SELECT a FROM t WHERE b = ? AND c = ?",
        ),
        (
            "SELECT a FROM t WHERE b IN (1, 2, 3)",
            "SELECT a FROM t WHERE b IN (?...)",
        ),
        // One constant in parentheses is an IN list too.
        (
            "SELECT a FROM t WHERE b IN (1)",
            "SELECT a FROM t WHERE b IN (?...)",
        ),
        (
            "SELECT a FROM t WHERE b IN (c)",
            "SELECT a FROM t WHERE b IN (c)",
        ),
        (
            "SELECT a FROM t WHERE b = $p AND c = -1",
            "SELECT a FROM t WHERE b = ? AND c = ?",
        ),
        (
            "INSERT INTO t (a, b) VALUES (1, 'x'), (2, 'y')",
            "INSERT INTO t (a, b) VALUES (?...)",
        ),
        ("SELECT A FROM T", "SELECT a FROM t"),
        ("SELECT \"A\" FROM t", "SELECT \"A\" FROM t"),
        // JSON keys keep their case, quoted or not (decision 16); the document column is a name and folds.
        (
            "SELECT D NAVIGATE Shipping[0].Zip FROM t",
            "SELECT d NAVIGATE \"Shipping\"[?].\"Zip\" FROM t",
        ),
        (
            "SELECT d FROM t WHERE d HAS \"Shipping\".zip",
            "SELECT d FROM t WHERE d HAS \"Shipping\".\"zip\"",
        ),
    ];
    for (input, want) in cases {
        assert_eq!(masked(input), want, "{input}");
    }
}

#[test]
fn same_shape_same_fingerprint() {
    let a = one(
        "select a from t where b in (1,2) and c = 'x'",
        Dialect::CrossQl1,
    )
    .1;
    let b = one(
        "SELECT A FROM T /* c */ WHERE B IN (7, 8, 9, 10) AND C = $p",
        Dialect::CrossQl1,
    )
    .1;
    assert_eq!(a, b);
    let c = one(
        "SELECT a FROM t WHERE b IN (x, 2) AND c = 'x'",
        Dialect::CrossQl1,
    )
    .1;
    assert_ne!(a.hash, c.hash);
}

#[test]
fn dialect_is_kept_beside_the_text() {
    // The header is not part of the text: the dialect it sets is kept separately.
    let a = one("MATCH (n) RETURN n", Dialect::Gql).1;
    let b = one("DIALECT GQL MATCH (n) RETURN n", Dialect::CrossQl1).1;
    assert_eq!(a, b);
    assert_eq!(a.dialect, Dialect::Gql);
    // The same text in two dialects: equal hashes, different fingerprints.
    let c = one("SELECT a FROM t", Dialect::CrossQl1).1;
    let d = one("SELECT a FROM t", Dialect::Gql).1;
    assert_eq!(c.text, d.text);
    assert_ne!(c, d);
    // Unmasked, the header is printed.
    assert_eq!(
        one("dialect gql match (n) return n", Dialect::CrossQl1).0,
        "DIALECT GQL MATCH (n) RETURN n"
    );
}
