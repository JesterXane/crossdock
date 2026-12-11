//! The binder rules about the text itself (wiki: CrossDB-CrossQL-Reference, "Binder rules"), checked over the
//! whole statement before anything is bound:
//!
//! - adjacent string literals must be separated by whitespace that holds a line break (`CQ-SYN-0005`), as the SQL
//!   standard says and PostgreSQL's [Lexical Structure](https://www.postgresql.org/docs/current/sql-syntax-lexical.html)
//!   documents;
//! - a `MATCH_RECOGNIZE` quantifier must follow a pattern primary (`CQ-SYN-0006`). One `?` right after a
//!   quantifier makes it reluctant (`a*?`), as in row pattern recognition;
//! - every escape in a string, delimited name or quoted parameter names a Unicode scalar value (`CQ-SYN-0009`), and
//!   a binary string has an even number of hex digits (`CQ-SYN-0010`) (DB 37 decisions 40 and 41). The values come
//!   from `crossdb_crossql::literal`.

use crossdb_crossql::ast::{
    self, Ast, ColumnOption, Expr, JsonTableColumn, JsonTablePath, Literal, LiteralKind, Node,
    PipeStep, RowPattern, RowPatternItem,
};
use crossdb_crossql::literal;
use crossdb_crossql::span::Span;

use crate::error::{BindError, Code};

fn strings(src: &str, gql: bool, l: &Literal) -> Result<(), BindError> {
    if !matches!(
        l.kind,
        LiteralKind::String | LiteralKind::National | LiteralKind::Unicode | LiteralKind::Binary
    ) {
        return Ok(());
    }
    for w in l.parts.windows(2) {
        let between = &src[w[0].end as usize..w[1].start as usize];
        if !between.contains('\n') {
            let span = l.parts[0].to(*l.parts.last().expect("two parts"));
            return Err(BindError::new(
                Code::Syn0005,
                span,
                "adjacent string literals must be separated by a line break",
            ));
        }
    }
    if l.kind == LiteralKind::Binary {
        if literal::binary(l.parts.iter().map(|p| p.text(src))).is_err() {
            let span = l.parts[0].to(*l.parts.last().expect("a part"));
            return Err(BindError::new(
                Code::Syn0010,
                span,
                "a binary string needs an even number of hex digits",
            ));
        }
        return Ok(());
    }
    for p in &l.parts {
        if literal::string(p.text(src), gql).is_err() {
            return Err(bad_escape(*p));
        }
    }
    Ok(())
}

fn bad_escape(span: Span) -> BindError {
    BindError::new(Code::Syn0009, span, "an escape names no Unicode character")
}

fn json_path(src: &str, gql: bool, p: &JsonTablePath) -> Result<(), BindError> {
    match p {
        JsonTablePath::String(l) => strings(src, gql, l),
        JsonTablePath::Param(_) => Ok(()),
    }
}

fn json_columns(src: &str, gql: bool, cols: &[JsonTableColumn]) -> Result<(), BindError> {
    for c in cols {
        match c {
            JsonTableColumn::Ordinality(_) => {}
            JsonTableColumn::Regular { path, .. } => {
                if let Some(p) = path {
                    json_path(src, gql, p)?;
                }
            }
            JsonTableColumn::Nested { path, columns, .. } => {
                json_path(src, gql, path)?;
                json_columns(src, gql, columns)?;
            }
        }
    }
    Ok(())
}

fn quantifier_error(span: Span) -> BindError {
    BindError::new(
        Code::Syn0006,
        span,
        "a MATCH_RECOGNIZE quantifier must follow a pattern primary",
    )
}

fn pattern(p: &RowPattern) -> Result<(), BindError> {
    for alt in &p.alternatives {
        // 0: nothing to quantify; 1: after a primary; 2: after a quantifier; 3: after a reluctant `?`.
        let mut state = 0;
        for item in alt {
            match item {
                RowPatternItem::Quantifier(span, c) => {
                    state = match state {
                        1 => 2,
                        2 if *c == '?' => 3,
                        _ => return Err(quantifier_error(*span)),
                    };
                }
                RowPatternItem::Bounds { span, .. } => {
                    state = match state {
                        1 => 2,
                        _ => return Err(quantifier_error(*span)),
                    };
                }
                RowPatternItem::Group(inner) => {
                    if let Some(i) = inner {
                        pattern(i)?;
                    }
                    state = 1;
                }
                RowPatternItem::Permute(ps) => {
                    for i in ps {
                        pattern(i)?;
                    }
                    state = 1;
                }
                RowPatternItem::Exclusion(i) => {
                    pattern(i)?;
                    state = 1;
                }
                RowPatternItem::Variable(_) => state = 1,
                RowPatternItem::End(_) | RowPatternItem::Start(_) => state = 0,
            }
        }
    }
    Ok(())
}

/// Checks the text rules over every node of the statement.
/// `gql`: the statement was read with the GQL rules, where a backslash in a string starts an escape.
pub fn check(src: &str, gql: bool, a: &Ast) -> Result<(), BindError> {
    if let Some(s) = a.bad_escapes().first() {
        return Err(bad_escape(*s));
    }
    for n in a.nodes() {
        match n {
            Node::Expr(Expr::Literal(l)) => strings(src, gql, l)?,
            Node::Expr(Expr::Typed { value: Some(l), .. }) => strings(src, gql, l)?,
            Node::Expr(Expr::Interval { value, .. }) => strings(src, gql, value)?,
            Node::ColumnDefinition(c) => {
                for o in &c.options {
                    if let ColumnOption::Reason { text, .. } = o {
                        strings(src, gql, text)?;
                    }
                }
            }
            Node::JsonTable(t) => {
                json_path(src, gql, &t.path)?;
                json_columns(src, gql, &t.columns)?;
            }
            Node::PipeStep(PipeStep::Unpivot { sources, .. }) => {
                for s in sources {
                    if let Some(l) = &s.label {
                        strings(src, gql, l)?;
                    }
                }
            }
            Node::PipeStep(PipeStep::ExportData {
                to: ast::ExportTarget::String(l),
                ..
            }) => strings(src, gql, l)?,
            Node::PipeStep(PipeStep::MatchRecognize { spec, .. }) => pattern(&spec.pattern)?,
            _ => {}
        }
    }
    Ok(())
}
