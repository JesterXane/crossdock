//! Rule 5's declarations (ORM 3, JAM-960): the tree, the printer, the fingerprint and the errors the conformance
//! corpus (`ddl-02.cqc`) does not pin.
#![forbid(unsafe_code)]

use crossdb_crossql::ast::{
    AlterTableAction, ColumnOption, ReasonKind, Rule5Declaration, Statement, StatementBody,
    TableConstraintKind, TableElement,
};
use crossdb_crossql::fingerprint;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::{ParsedStatement, parse};
use crossdb_crossql::print;

fn one(text: &str) -> ParsedStatement {
    let mut s = parse(text, Dialect::CrossQl1);
    assert!(s.is_ok(), "{text}: {:?}", s.diagnostics);
    assert_eq!(s.statements.len(), 1, "{text}");
    s.statements.remove(0)
}

fn names(text: &str, v: &[crossdb_crossql::ast::Ident]) -> Vec<String> {
    v.iter().map(|i| i.span.text(text).to_string()).collect()
}

/// The rule 5 declarations of a CREATE TABLE, in order, with each constraint's name.
fn declarations(text: &str, st: &ParsedStatement) -> Vec<(Option<String>, Rule5Declaration)> {
    let root: &Statement = &st.ast[st.root];
    let StatementBody::CreateTable(id) = &root.body else {
        panic!("{text}: not a CREATE TABLE");
    };
    st.ast[*id]
        .elements
        .iter()
        .filter_map(|e| match e {
            TableElement::Constraint(c) => match &st.ast[*c].kind {
                TableConstraintKind::Rule5(d) => Some((
                    st.ast[*c]
                        .name
                        .as_ref()
                        .map(|n| n.span.text(text).to_string()),
                    d.clone(),
                )),
                _ => None,
            },
            TableElement::Column(_) => None,
        })
        .collect()
}

#[test]
fn every_declaration_has_its_node() {
    let text = "CREATE TABLE t (a TEXT, b TEXT, c TEXT, PRIMARY KEY (a, b, c), \
                BUSINESS KEY (a), \
                CONSTRAINT fd FUNCTIONAL DEPENDENCY (a, b) -> (c), \
                MULTIVALUED DEPENDENCY (a) ->> (b), \
                PATH by_b (b, c), \
                JOIN DEPENDENCY (a, b), (a, c), (b, c))";
    let st = one(text);
    let d = declarations(text, &st);
    assert_eq!(d.len(), 5);

    let Rule5Declaration::BusinessKey(v) = &d[0].1 else {
        panic!("{:?}", d[0])
    };
    assert_eq!(names(text, v), ["a"]);

    assert_eq!(d[1].0.as_deref(), Some("fd"));
    let Rule5Declaration::FunctionalDependency { from, to } = &d[1].1 else {
        panic!("{:?}", d[1])
    };
    assert_eq!(
        (names(text, from), names(text, to)),
        (vec!["a".into(), "b".into()], vec!["c".to_string()])
    );

    let Rule5Declaration::MultivaluedDependency { from, to } = &d[2].1 else {
        panic!("{:?}", d[2])
    };
    assert_eq!(
        (names(text, from), names(text, to)),
        (vec!["a".to_string()], vec!["b".to_string()])
    );

    let Rule5Declaration::Path {
        name,
        columns,
        allow_scan,
    } = &d[3].1
    else {
        panic!("{:?}", d[3])
    };
    assert_eq!(name.span.text(text), "by_b");
    assert_eq!(names(text, columns), ["b", "c"]);
    assert!(allow_scan.is_none());

    let Rule5Declaration::JoinDependency(components) = &d[4].1 else {
        panic!("{:?}", d[4])
    };
    let components: Vec<Vec<String>> = components.iter().map(|c| names(text, c)).collect();
    assert_eq!(components, [["a", "b"], ["a", "c"], ["b", "c"]]);
}

#[test]
fn reasons_are_column_options() {
    let text = "CREATE TABLE t (a DATE NULL NULLABLE REASON 'only some have one', \
                b DOCUMENT NOT NULL ATOMIC REASON 'kept as received')";
    let st = one(text);
    let root: &Statement = &st.ast[st.root];
    let StatementBody::CreateTable(id) = &root.body else {
        panic!()
    };
    let reasons: Vec<(ReasonKind, String)> = st.ast[*id]
        .elements
        .iter()
        .flat_map(|e| match e {
            TableElement::Column(c) => st.ast[*c].options.clone(),
            TableElement::Constraint(_) => Vec::new(),
        })
        .filter_map(|o| match o {
            ColumnOption::Reason { kind, text: t } => {
                Some((kind, t.parts[0].text(text).to_string()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        reasons,
        [
            (ReasonKind::Nullable, "'only some have one'".to_string()),
            (ReasonKind::Atomic, "'kept as received'".to_string())
        ]
    );
}

#[test]
fn alter_table_adds_declarations() {
    let text = "ALTER TABLE t ADD BUSINESS KEY (a), ADD CONSTRAINT p PATH by_a (a)";
    let st = one(text);
    let root: &Statement = &st.ast[st.root];
    let StatementBody::AlterTable { actions, .. } = &root.body else {
        panic!()
    };
    let kinds: Vec<bool> = actions
        .iter()
        .map(|a| matches!(a, AlterTableAction::AddConstraint(c) if matches!(st.ast[*c].kind, TableConstraintKind::Rule5(_))))
        .collect();
    assert_eq!(kinds, [true, true]);
}

#[test]
fn canonical_text_and_masked_reasons() {
    let text = "create table t (a text null nullable reason 'why', b text atomic reason 'whole', \
                business key (a), functional dependency (a)->(b), multivalued dependency (a)->>(b), \
                path p (a), join dependency (a,b),(a))";
    let st = one(text);
    assert_eq!(
        print::statement(text, &st),
        "CREATE TABLE t (a TEXT NULL NULLABLE REASON 'why', b TEXT ATOMIC REASON 'whole', BUSINESS KEY (a), \
         FUNCTIONAL DEPENDENCY (a) -> (b), MULTIVALUED DEPENDENCY (a) ->> (b), PATH p (a), \
         JOIN DEPENDENCY (a, b), (a))"
    );
    // User decision (ORM 3): a reason masks to `?` like every literal, so rewording it keeps the fingerprint.
    let f = fingerprint::of(text, &st);
    assert_eq!(
        f.text,
        "CREATE TABLE t (a TEXT NULL NULLABLE REASON ?, b TEXT ATOMIC REASON ?, BUSINESS KEY (a), \
         FUNCTIONAL DEPENDENCY (a) -> (b), MULTIVALUED DEPENDENCY (a) ->> (b), PATH p (a), \
         JOIN DEPENDENCY (a, b), (a))"
    );
    let reworded = text.replace("'why'", "'another reason'");
    assert_eq!(fingerprint::of(&reworded, &one(&reworded)).hash, f.hash);
}

/// Each case's diagnostics as `code 'spanned text' message`.
fn first_error(text: &str) -> (String, String, String) {
    let s = parse(text, Dialect::CrossQl1);
    let d = s
        .diagnostics
        .first()
        .unwrap_or_else(|| panic!("{text}: no error"));
    (
        d.code.to_string(),
        d.span.text(text).to_string(),
        d.message.clone(),
    )
}

#[test]
fn dependency_arrows_must_touch() {
    // User decision (ORM 3): the message names a dependency arrow; graph arrows keep their own wording.
    for (text, spanned) in [
        (
            "CREATE TABLE t (a TEXT, FUNCTIONAL DEPENDENCY (a) - > (a))",
            ">",
        ),
        (
            "CREATE TABLE t (a TEXT, MULTIVALUED DEPENDENCY (a) -> > (a))",
            ">",
        ),
    ] {
        let (code, span, message) = first_error(text);
        assert_eq!(
            (code.as_str(), span.as_str()),
            ("CQ-SYN-0003", spanned),
            "{text}"
        );
        assert!(
            message.contains("a dependency arrow (-> or ->>)"),
            "{text}: {message}"
        );
    }
    let (_, _, message) = first_error("MATCH (a)- >(b) RETURN a");
    assert!(message.contains("graph arrow"), "{message}");
}

#[test]
fn malformed_declarations() {
    for (text, spanned) in [
        // A multivalued dependency needs ->>, a functional one ->.
        (
            "CREATE TABLE t (a TEXT, MULTIVALUED DEPENDENCY (a) -> (a))",
            "(",
        ),
        (
            "CREATE TABLE t (a TEXT, FUNCTIONAL DEPENDENCY (a) ->> (a))",
            ">",
        ),
        // A reason is one string: no adjacent strings, no expression.
        ("CREATE TABLE t (a TEXT NULLABLE REASON 'x' 'y')", "'y'"),
        ("CREATE TABLE t (a TEXT NULLABLE REASON 1)", "1"),
        ("CREATE TABLE t (a TEXT NULLABLE)", ")"),
        // PATH needs a name before its columns.
        ("CREATE TABLE t (a TEXT, PATH (a))", "("),
        ("CREATE TABLE t (a TEXT, BUSINESS KEY a)", "a"),
    ] {
        let (code, span, _) = first_error(text);
        assert_eq!(
            (code.as_str(), span.as_str()),
            ("CQ-SYN-0001", spanned),
            "{text}"
        );
    }
}
