//! The binder rules about the text itself (wiki: CrossDB-CrossQL-Reference, "Binder rules"), checked over the
//! whole statement before anything is bound:
//!
//! - a `MATCH_RECOGNIZE` quantifier must follow a pattern primary (`CQ-SYN-0006`). One `?` right after a
//!   quantifier makes it reluctant (`a*?`), as in row pattern recognition;
//! - every escape in a string, delimited name or quoted parameter names a Unicode scalar value (`CQ-SYN-0009`), and
//!   a binary string has an even number of hex digits (`CQ-SYN-0010`) (DB 37 decisions 40 and 41). The values come
//!   from `crossdb_crossql::literal`.

use crossdb_crossql::ast::{
    self, Ast, ColumnOption, Expr, Literal, LiteralKind, Node, PipeStep, RowPattern, RowPatternItem,
};
use crossdb_crossql::literal;
use crossdb_crossql::span::Span;

use crate::error::{BindError, Code};

fn strings(src: &str, l: &Literal) -> Result<(), BindError> {
    match l.kind {
        LiteralKind::Binary => {
            if literal::binary(l.span.text(src)).is_err() {
                return Err(BindError::new(
                    Code::Syn0010,
                    l.span,
                    "a binary string needs an even number of hex digits",
                ));
            }
        }
        LiteralKind::String | LiteralKind::Unicode => {
            if literal::string(l.span.text(src)).is_err() {
                return Err(bad_escape(l.span));
            }
        }
        _ => {}
    }
    Ok(())
}

fn bad_escape(span: Span) -> BindError {
    BindError::new(Code::Syn0009, span, "an escape names no Unicode character")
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
    if let Some(s) = a.bad_escapes().first() {
        return Err(bad_escape(*s));
    }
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
