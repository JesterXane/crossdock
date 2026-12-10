//! Parser behaviour the conformance corpus does not reach: scripts of several statements, dialect switches, error
//! recovery at each level, the error limit and the CQ-SYN-0004 rule (user decision 12).
#![forbid(unsafe_code)]

use crossdb_crossql::ast::{Statement, StatementBody};
use crossdb_crossql::error::Code;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::{MAX_ERRORS, Script, parse};

fn crossql(text: &str) -> Script {
    parse(text, Dialect::CrossQl1)
}

/// Each diagnostic as `code 'spanned text'`.
fn errors(text: &str, s: &Script) -> Vec<String> {
    s.diagnostics
        .iter()
        .map(|d| format!("{} '{}'", d.code, d.span.text(text)))
        .collect()
}

fn body(s: &Script, i: usize) -> &StatementBody {
    let st = &s.statements[i];
    let root: &Statement = &st.ast[st.root];
    &root.body
}

#[test]
fn empty_scripts_and_empty_statements() {
    for text in [
        "",
        "   ",
        ";",
        ";;;",
        "-- only a comment\n",
        "/* a */ ; /* b */",
    ] {
        let s = crossql(text);
        assert!(s.is_ok(), "{text:?}: {:?}", s.diagnostics);
        assert!(s.statements.is_empty(), "{text:?}");
    }
}

#[test]
fn statements_and_their_spans() {
    let text = "SELECT 1; ;\n  FROM t |> WHERE x ;MATCH (n) RETURN n";
    let s = crossql(text);
    assert!(s.is_ok(), "{:?}", s.diagnostics);
    let spans: Vec<&str> = s.statements.iter().map(|st| st.span.text(text)).collect();
    assert_eq!(
        spans,
        ["SELECT 1", "FROM t |> WHERE x", "MATCH (n) RETURN n"]
    );
}

#[test]
fn dialect_headers_apply_to_one_statement() {
    let s = crossql("DIALECT GQL MATCH (n) RETURN n; SELECT 1");
    assert!(s.is_ok(), "{:?}", s.diagnostics);
    assert_eq!(s.statements[0].dialect, Dialect::Gql);
    assert_eq!(s.statements[1].dialect, Dialect::CrossQl1);
}

#[test]
fn set_session_dialect_applies_from_the_next_statement() {
    let s = crossql("SET SESSION DIALECT GQL; MATCH (n) RETURN n; SELECT 1");
    assert!(s.is_ok(), "{:?}", s.diagnostics);
    assert!(matches!(
        body(&s, 0),
        StatementBody::SetSessionDialect {
            dialect: Dialect::Gql,
            ..
        }
    ));
    assert_eq!(s.statements[0].dialect, Dialect::CrossQl1);
    assert_eq!(s.statements[1].dialect, Dialect::Gql);
    assert_eq!(s.statements[2].dialect, Dialect::Gql);
}

#[test]
fn a_failed_statement_does_not_stop_the_next() {
    let text = "SELECT * FROM; SELECT 1; INSERT t VALUES (1); SELECT 2";
    let s = crossql(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 ';'", "CQ-SYN-0001 't'"]);
    assert_eq!(s.statements.len(), 2);
    assert_eq!(s.statements[0].span.text(text), "SELECT 1");
    assert_eq!(s.statements[1].span.text(text), "SELECT 2");
}

#[test]
fn recovery_at_the_next_clause() {
    // Both clauses are wrong; the error in WHERE does not hide the one in ORDER BY.
    let text = "SELECT a FROM t WHERE = 1 ORDER BY , b";
    let s = crossql(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 '='", "CQ-SYN-0001 ','"]);
}

#[test]
fn recovery_at_the_next_pipe_step() {
    let text = "FROM t |> WHERE |> SELECT a, |> LIMIT 5";
    let s = crossql(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 '|>'", "CQ-SYN-0001 '|>'"]);
    assert_eq!(s.diagnostics[0].span.start, 16);
    assert_eq!(s.diagnostics[1].span.start, 29);
}

#[test]
fn brackets_opened_before_an_error_are_skipped() {
    // The error is inside the parentheses; their closing bracket is not a second error.
    let text = "SELECT f(1 2) FROM t; SELECT 1";
    let s = crossql(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 '2'"]);
    assert_eq!(s.statements.len(), 1);
    // A closing bracket that closes nothing is reported.
    let text = "SELECT 1); SELECT 2";
    let s = crossql(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 ')'"]);
}

#[test]
fn errors_stop_at_the_limit() {
    let text = "SELECT FROM;".repeat(MAX_ERRORS + 5);
    let s = crossql(&text);
    assert_eq!(s.diagnostics.len(), MAX_ERRORS);
}

#[test]
fn end_of_input_is_its_own_code() {
    let text = "SELECT a FROM";
    let s = crossql(text);
    assert_eq!(s.diagnostics.len(), 1);
    assert_eq!(s.diagnostics[0].code, Code::Syn0002);
    assert_eq!(s.diagnostics[0].span.start as usize, text.len());
}

#[test]
fn arrows_must_touch() {
    let text = "MATCH (a)- >(b) RETURN a";
    let s = parse(text, Dialect::Gql);
    assert_eq!(errors(text, &s), ["CQ-SYN-0003 '>'"]);
}

#[test]
fn lexical_errors_come_first_and_are_not_repeated() {
    let text = "SELECT 'open FROM t";
    let s = crossql(text);
    assert_eq!(s.primary().map(|d| d.code), Some(Code::Lex0001));
    assert_eq!(
        s.diagnostics
            .iter()
            .filter(|d| d.code == Code::Lex0001)
            .count(),
        1
    );
}

#[test]
fn reserved_word_as_a_name() {
    // (a) the word is read as a name and the token after it is then accepted.
    let text = "SELECT order FROM t";
    let s = crossql(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0004 'order'"]);
    assert!(s.diagnostics[0].suggestion.is_some() || s.diagnostics[0].hint.is_some());
    // (b) right after AS, where only a name can go.
    let text = "SELECT a AS select";
    let s = crossql(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0004 'select'"]);
    // (a) also when the word could be a column and the next token its alias: `SELECT from t` reads as a column
    // named from.
    let text = "SELECT FROM t";
    let s = crossql(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0004 'FROM'"]);
    // Neither: a reserved word that would not help as a name stays CQ-SYN-0001.
    let text = "SELECT a FROM t WHERE";
    let s = crossql(text);
    assert_eq!(s.diagnostics[0].code, Code::Syn0002);
    // A quoted reserved word is a name.
    assert!(crossql("SELECT \"order\" FROM t").is_ok());
    // A non-reserved keyword is a name without quotes.
    assert!(crossql("SELECT type, format, error FROM t").is_ok());
}

#[test]
fn every_diagnostic_lists_what_was_expected() {
    let text = "SELECT a FROM t WHERE = 1; UPDATE SET; MATCH (n RETURN n";
    let s = crossql(text);
    assert!(!s.diagnostics.is_empty());
    for d in &s.diagnostics {
        assert!(!d.expected.is_empty(), "{d:?}");
        assert!(!d.message.is_empty(), "{d:?}");
    }
}
