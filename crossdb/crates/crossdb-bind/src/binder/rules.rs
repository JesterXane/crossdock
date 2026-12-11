//! The binder rules about the text itself (wiki: CrossDB-CrossQL-Reference, "Binder rules"), checked over the
//! whole statement before anything is bound:
//!
//! - adjacent string literals must be separated by whitespace that holds a line break (`CQ-SYN-0005`), as the SQL
//!   standard says and PostgreSQL's [Lexical Structure](https://www.postgresql.org/docs/current/sql-syntax-lexical.html)
//!   documents;
//! - a `MATCH_RECOGNIZE` quantifier must follow a pattern primary (`CQ-SYN-0006`). One `?` right after a
//!   quantifier makes it reluctant (`a*?`), as in row pattern recognition.

use crossdb_crossql::ast::{
    self, Ast, ColumnOption, Expr, JsonTableColumn, JsonTablePath, Literal, LiteralKind, Node,
    PipeStep, RowPattern, RowPatternItem,
};
use crossdb_crossql::span::Span;

use crate::error::{BindError, Code};

fn strings(src: &str, l: &Literal) -> Result<(), BindError> {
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
    Ok(())
}

fn json_path(src: &str, p: &JsonTablePath) -> Result<(), BindError> {
    match p {
        JsonTablePath::String(l) => strings(src, l),
        JsonTablePath::Param(_) => Ok(()),
    }
}

fn json_columns(src: &str, cols: &[JsonTableColumn]) -> Result<(), BindError> {
    for c in cols {
        match c {
            JsonTableColumn::Ordinality(_) => {}
            JsonTableColumn::Regular { path, .. } => {
                if let Some(p) = path {
                    json_path(src, p)?;
                }
            }
            JsonTableColumn::Nested { path, columns, .. } => {
                json_path(src, path)?;
                json_columns(src, columns)?;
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
pub fn check(src: &str, a: &Ast) -> Result<(), BindError> {
    for n in a.nodes() {
        match n {
            Node::Expr(Expr::Literal(l)) => strings(src, l)?,
            Node::Expr(Expr::Typed { value: Some(l), .. }) => strings(src, l)?,
            Node::Expr(Expr::Interval { value, .. }) => strings(src, value)?,
            Node::ColumnDefinition(c) => {
                for o in &c.options {
                    if let ColumnOption::Reason { text, .. } = o {
                        strings(src, text)?;
                    }
                }
            }
            Node::JsonTable(t) => {
                json_path(src, &t.path)?;
                json_columns(src, &t.columns)?;
            }
            Node::PipeStep(PipeStep::Unpivot { sources, .. }) => {
                for s in sources {
                    if let Some(l) = &s.label {
                        strings(src, l)?;
                    }
                }
            }
            Node::PipeStep(PipeStep::ExportData {
                to: ast::ExportTarget::String(l),
                ..
            }) => strings(src, l)?,
            Node::PipeStep(PipeStep::MatchRecognize { spec, .. }) => pattern(&spec.pattern)?,
            _ => {}
        }
    }
    Ok(())
}
