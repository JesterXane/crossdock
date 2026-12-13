//! The 50 common mistakes (user decision 9): each input's rendered diagnostics, compared with
//! `snapshots/mistakes.txt`. Run with `UPDATE_SNAPSHOTS=1` to rewrite the snapshot after a reviewed change.
#![forbid(unsafe_code)]

use crossdb_crossql::parse::parse;

/// (category, input): the approved list (user decision 9), in pipe syntax since decision 25ax.
pub const MISTAKES: &[(&str, &str)] = &[
    ("Lexical", "VALUES ('abc)"),
    ("Lexical", "FROM t |> SELECT \"total"),
    ("Lexical", "VALUES (1) /* note"),
    ("Lexical", "FROM t |> SELECT `name`"),
    ("Lexical", "FROM t |> WHERE a = 'it's'"),
    ("Lexical", "FROM t |> WHERE a == 1"),
    ("Lexical", "FROM t |> WHERE a > 1 && b < 2"),
    ("Lexical", "FROM t |> WHERE name = \u{2018}Bob\u{2019}"),
    ("Keyword typos", "FORM t |> SELECT a"),
    ("Keyword typos", "FROM t |> SELCT a"),
    ("Keyword typos", "FROM t |> WEHRE a > 1"),
    ("Keyword typos", "FROM t |> AGGREGATE count(*) GROUP a"),
    ("Keyword typos", "FROM t |> ORDER a"),
    ("Select list", "FROM t |> SELECT a, b,"),
    ("Select list", "FROM t |> SELECT a b c"),
    ("Select list", "FROM t |> SELECT"),
    ("SQL statement forms", "SELECT a FROM t"),
    ("SQL statement forms", "INSERT INTO t VALUES (1)"),
    ("SQL statement forms", "UPDATE t SET a = 1"),
    ("SQL statement forms", "DELETE FROM t WHERE id = 2"),
    ("Expressions", "FROM t |> SELECT (a + b"),
    ("Expressions", "FROM t |> SELECT a + b)"),
    ("Expressions", "FROM t |> WHERE a BETWEEN 1, 10"),
    ("Expressions", "FROM t |> WHERE a IN 1, 2"),
    ("Expressions", "FROM t |> SELECT CASE WHEN a THEN 1"),
    ("Expressions", "FROM t |> SELECT CASE WHEN a 1 END"),
    ("Expressions", "FROM t |> SELECT a +"),
    ("Expressions", "FROM t |> SELECT group, a"),
    ("Joins", "FROM a |> INNER b ON a.x = b.x"),
    ("Joins", "FROM a |> LEFT JOIN b a.x = b.x"),
    ("Joins", "FROM a JOIN b ON a.x = b.x"),
    ("Data change", "FROM t |> UPDATE a = 1"),
    ("Data change", "FROM t |> UPDATE SET a = 1,"),
    ("Data change", "FROM t |> WHERE id = 2 |> DELETE FROM t"),
    ("Schema definition", "CREATE TABLE t (a INT, b TEXT,)"),
    ("Schema definition", "CREATE TABLE t (a, b INT)"),
    ("Schema definition", "CREATE TABLE t (id INT PRIMARY)"),
    ("Other dialects' habits", "FROM t |> LIMIT 10, 20"),
    ("Other dialects' habits", "FROM t |> SELECT TOP 10 a"),
    (
        "Other dialects' habits",
        "FROM t |> SELECT DISTINCT ON (a) a, b",
    ),
    ("Other dialects' habits", "FROM [order lines]"),
    ("Pipe syntax", "FROM t | > WHERE a > 1"),
    ("Pipe syntax", "FROM t |> GROUP BY a"),
    ("Pipe syntax", "FROM t WHERE a > 1"),
    ("Graph steps", "MATCH (a)-[e]->(b)"),
    ("Graph steps", "MATCH ON g NODE a |> FOLLOW -[:knows]-> b"),
    ("Document paths", "FROM t |> SELECT doc NAVIGATE $.items"),
    (
        "Document paths",
        "FROM t |> SELECT doc NAVIGATE price RETURNING NUMERIC",
    ),
    ("Statements", "VALUES (1) VALUES (2)"),
    ("Statements", "FROM t |> WHERE"),
];

fn render_all() -> String {
    let mut out = String::new();
    for (n, (category, input)) in MISTAKES.iter().enumerate() {
        out.push_str(&format!("== {} {category}\n{input}\n", n + 1));
        let script = parse(input);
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
        let script = parse(input);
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
