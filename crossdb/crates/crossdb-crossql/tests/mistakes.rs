//! The 50 common mistakes (user decision 9): each input's rendered diagnostics, compared with
//! `snapshots/mistakes.txt`. Run with `UPDATE_SNAPSHOTS=1` to rewrite the snapshot after a reviewed change.
#![forbid(unsafe_code)]

use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::parse;

/// (category, input). Fragments in the approved list (`WHERE a == 1`) are completed into statements here.
pub const MISTAKES: &[(&str, &str)] = &[
    ("Lexical", "SELECT 'abc"),
    ("Lexical", "SELECT \"total"),
    ("Lexical", "SELECT 1 /* note"),
    ("Lexical", "SELECT `name` FROM t"),
    // Replaces `SELECT [name] FROM t`, which is valid (a list) (decision 9).
    ("Lexical", "SELECT 'it's' FROM t"),
    ("Lexical", "SELECT * FROM t WHERE a == 1"),
    ("Lexical", "SELECT * FROM t WHERE a > 1 && b < 2"),
    (
        "Lexical",
        "SELECT * FROM t WHERE name = \u{2018}Bob\u{2019}",
    ),
    ("Keyword typos", "SELCT a FROM t"),
    ("Keyword typos", "SELECT a FORM t"),
    ("Keyword typos", "SELECT a FROM t WEHRE a > 1"),
    ("Keyword typos", "SELECT a FROM t GROUP a"),
    ("Keyword typos", "SELECT a FROM t ORDER a"),
    ("Select list", "SELECT a, b, FROM t"),
    ("Select list", "SELECT a b c FROM t"),
    ("Select list", "SELECT FROM t"),
    ("Clause order", "SELECT a FROM t GROUP BY a WHERE a > 1"),
    ("Clause order", "SELECT a FROM t ORDER BY a WHERE a > 1"),
    ("Clause order", "SELECT a FROM t LIMIT 10 ORDER BY a"),
    (
        "Clause order",
        "SELECT a FROM t HAVING count(*) > 1 GROUP BY a",
    ),
    ("Expressions", "SELECT (a + b FROM t"),
    ("Expressions", "SELECT a + b) FROM t"),
    ("Expressions", "SELECT * FROM t WHERE a BETWEEN 1, 10"),
    ("Expressions", "SELECT * FROM t WHERE a IN 1, 2"),
    ("Expressions", "SELECT CASE WHEN a THEN 1 FROM t"),
    ("Expressions", "SELECT CASE WHEN a 1 END FROM t"),
    ("Expressions", "SELECT a + FROM t"),
    ("Expressions", "SELECT order FROM t"),
    // Replaces `SELECT * FROM a JOIN b WHERE a.x = b.x`: the grammar allows a join with no condition (decision 9).
    ("Joins", "SELECT * FROM a INNER b ON a.x = b.x"),
    ("Joins", "SELECT * FROM a LEFT JOIN b a.x = b.x"),
    ("Joins", "SELECT * FROM a, JOIN b ON a.x = b.x"),
    // Replaces `INSERT INTO t VALUES 1, 2`, which is valid (VALUES takes expressions) (decision 9).
    ("Data change", "INSERT INTO t (a, b) VALUE (1, 2)"),
    ("Data change", "UPDATE t a = 1"),
    ("Data change", "UPDATE t SET a = 1, WHERE id = 2"),
    ("Data change", "DELETE t WHERE id = 2"),
    ("Schema definition", "CREATE TABLE t (a INT, b TEXT,)"),
    ("Schema definition", "CREATE TABLE t (a, b INT)"),
    ("Schema definition", "CREATE TABLE t (id INT PRIMARY)"),
    ("Other dialects' habits", "SELECT a FROM t LIMIT 10, 20"),
    ("Other dialects' habits", "SELECT TOP 10 a FROM t"),
    (
        "Other dialects' habits",
        "SELECT DISTINCT ON (a) a, b FROM t",
    ),
    ("Pipe syntax", "FROM t | > WHERE a > 1"),
    ("Pipe syntax", "FROM t |> GROUP BY a"),
    ("Pipe syntax", "FROM t WHERE a > 1"),
    ("Graph patterns", "MATCH (a)- [e]->(b) RETURN a"),
    ("Graph patterns", "MATCH (a:Person RETURN a"),
    ("Document paths", "SELECT doc NAVIGATE $.items FROM t"),
    (
        "Document paths",
        "SELECT doc NAVIGATE price RETURNING NUMERIC FROM t",
    ),
    ("Statements", "SELECT 1 SELECT 2"),
    ("Statements", "SELECT a FROM"),
];

fn render_all() -> String {
    let mut out = String::new();
    for (n, (category, input)) in MISTAKES.iter().enumerate() {
        out.push_str(&format!("== {} {category}\n{input}\n", n + 1));
        let script = parse(input, Dialect::CrossQl1);
        if script.diagnostics.is_empty() {
            out.push_str("(parses)\n");
        }
        for d in &script.diagnostics {
            out.push_str(&d.render(input));
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
        out.push('\n');
    }
    out
}

#[test]
fn fifty_mistakes_match_their_snapshot() {
    assert_eq!(MISTAKES.len(), 50);
    let got = render_all();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/snapshots/mistakes.txt");
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/snapshots")).unwrap();
        std::fs::write(path, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    if got != want {
        let line = got
            .lines()
            .zip(want.lines())
            .position(|(a, b)| a != b)
            .unwrap_or(got.lines().count().min(want.lines().count()));
        panic!(
            "mistakes snapshot differs at line {}: got {:?}, want {:?} (UPDATE_SNAPSHOTS=1 rewrites it)",
            line + 1,
            got.lines().nth(line),
            want.lines().nth(line)
        );
    }
}

#[test]
fn every_mistake_is_rejected_with_a_hint_or_suggestion() {
    for (_, input) in MISTAKES {
        let script = parse(input, Dialect::CrossQl1);
        let d = script
            .primary()
            .unwrap_or_else(|| panic!("{input:?} parses"));
        assert!(
            d.hint.is_some() || d.suggestion.is_some(),
            "{input:?}: {} has no hint or suggestion",
            d.message
        );
    }
}
