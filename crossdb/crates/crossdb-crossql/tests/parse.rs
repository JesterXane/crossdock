//! Parser behaviour the conformance corpus does not reach: scripts of several statements, error recovery at each
//! level, the error limit and the CQ-SYN-0004 rule (user decision 12).
#![forbid(unsafe_code)]

use crossdb_crossql::ast::{QuerySource, Statement};
use crossdb_crossql::error::Code;
use crossdb_crossql::parse::{MAX_ERRORS, Script, parse};

/// Each diagnostic as `code 'spanned text'`.
fn errors(text: &str, s: &Script) -> Vec<String> {
    s.diagnostics
        .iter()
        .map(|d| format!("{} '{}'", d.code, d.span.text(text)))
        .collect()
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
        let s = parse(text);
        assert!(s.is_ok(), "{text:?}: {:?}", s.diagnostics);
        assert!(s.statements.is_empty(), "{text:?}");
    }
}

#[test]
fn statements_and_their_spans() {
    let text = "VALUES (1); ;\n  FROM t |> WHERE x ;MATCH ON g NODE n |> SELECT n.id";
    let s = parse(text);
    assert!(s.is_ok(), "{:?}", s.diagnostics);
    let spans: Vec<&str> = s.statements.iter().map(|st| st.span.text(text)).collect();
    assert_eq!(
        spans,
        [
            "VALUES (1)",
            "FROM t |> WHERE x",
            "MATCH ON g NODE n |> SELECT n.id"
        ]
    );
}

#[test]
fn every_data_model_starts_the_same_query() {
    // One query form over tables, graphs and values (decision 25): each statement is a Query.
    let text = "FROM t; MATCH ON g NODE n IS Item; VALUES (1, 'a')";
    let s = parse(text);
    assert!(s.is_ok(), "{:?}", s.diagnostics);
    let sources: Vec<&str> = s
        .statements
        .iter()
        .map(|st| match &st.ast[st.root] {
            Statement::Query(q) => match &st.ast[*q].source {
                QuerySource::From(_) => "from",
                QuerySource::Match(_) => "match",
                QuerySource::Values(_) => "values",
            },
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(sources, ["from", "match", "values"]);
}

#[test]
fn a_failed_statement_does_not_stop_the_next() {
    let text = "FROM; VALUES (1); VALUES (1) |> INSERT t; VALUES (2)";
    let s = parse(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 ';'", "CQ-SYN-0001 't'"]);
    assert_eq!(s.statements.len(), 2);
    assert_eq!(s.statements[0].span.text(text), "VALUES (1)");
    assert_eq!(s.statements[1].span.text(text), "VALUES (2)");
}

#[test]
fn recovery_at_the_next_pipe_step() {
    let text = "FROM t |> WHERE |> SELECT a, |> LIMIT 5";
    let s = parse(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 '|>'", "CQ-SYN-0001 '|>'"]);
    assert_eq!(s.diagnostics[0].span.start, 16);
    assert_eq!(s.diagnostics[1].span.start, 29);
}

#[test]
fn brackets_opened_before_an_error_are_skipped() {
    // The error is inside the parentheses; their closing bracket is not a second error.
    let text = "VALUES (f(1 2)); VALUES (1)";
    let s = parse(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 '2'"]);
    assert_eq!(s.statements.len(), 1);
    // A closing bracket that closes nothing is reported.
    let text = "VALUES (1)); VALUES (2)";
    let s = parse(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0001 ')'"]);
}

#[test]
fn errors_stop_at_the_limit() {
    let text = "FROM;".repeat(MAX_ERRORS + 5);
    let s = parse(&text);
    assert_eq!(s.diagnostics.len(), MAX_ERRORS);
}

#[test]
fn end_of_input_is_its_own_code() {
    let text = "FROM t |> SELECT";
    let s = parse(text);
    assert_eq!(s.diagnostics.len(), 1);
    assert_eq!(s.diagnostics[0].code, Code::Syn0002);
    assert_eq!(s.diagnostics[0].span.start as usize, text.len());
}

#[test]
fn arrows_must_touch() {
    let text = "CREATE TABLE t (a BIGINT PRIMARY KEY, b BIGINT, FUNCTIONAL DEPENDENCY (a) - > (b))";
    let s = parse(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0003 '>'"]);
}

#[test]
fn lexical_errors_come_first_and_are_not_repeated() {
    let text = "FROM t |> WHERE a = 'open";
    let s = parse(text);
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
    let text = "FROM t |> SELECT group, a";
    let s = parse(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0004 'group'"]);
    assert!(s.diagnostics[0].suggestion.is_some() || s.diagnostics[0].hint.is_some());
    // (b) right after AS, where only a name can go.
    let text = "FROM t |> SELECT a AS from";
    let s = parse(text);
    assert_eq!(errors(text, &s), ["CQ-SYN-0004 'from'"]);
    // Neither: a reserved word that would not help as a name stays CQ-SYN-0001.
    let text = "FROM t |> WHERE";
    let s = parse(text);
    assert_eq!(s.diagnostics[0].code, Code::Syn0002);
    // A quoted reserved word is a name.
    assert!(parse("FROM t |> SELECT \"group\"").is_ok());
    // A non-reserved keyword is a name without quotes, the step words included.
    assert!(parse("FROM t |> SELECT type, format, error, order, select, where").is_ok());
}

#[test]
fn every_diagnostic_lists_what_was_expected() {
    let text = "FROM t |> WHERE = 1; FROM t |> UPDATE SET; MATCH ON g NODE n IS |> SELECT n";
    let s = parse(text);
    assert!(!s.diagnostics.is_empty());
    for d in &s.diagnostics {
        assert!(!d.expected.is_empty(), "{d:?}");
        assert!(!d.message.is_empty(), "{d:?}");
    }
}
