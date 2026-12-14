//! Diagnostics: the lex and parse errors of the CrossQL 1 error catalogue (`grammar/errors-1.txt`; wiki:
//! CrossDB-CrossQL-Reference, "Error model" and "Error catalogue").
//!
//! Every diagnostic has its catalogue code and SQLSTATE, its exact span, a message, what the grammar expected at
//! that point, and, where one applies, a "did you mean" suggestion and a hint for a common mistake.

use std::fmt;

use crate::span::{LineIndex, Span};

/// The catalogue codes the lexer and parser report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Code {
    /// `CQ-LEX-0001`: the character string has no closing quote.
    Lex0001,
    /// `CQ-LEX-0002`: the delimited identifier has no closing quote.
    Lex0002,
    /// `CQ-LEX-0003`: no token starts with this character.
    Lex0003,
    /// `CQ-SYN-0001`: unexpected token.
    Syn0001,
    /// `CQ-SYN-0002`: unexpected end of input.
    Syn0002,
    /// `CQ-SYN-0003`: the characters of a dependency arrow (-> or ->>) or a row-pattern exclusion ({- -}) must touch.
    Syn0003,
    /// `CQ-SYN-0004`: a reserved word can't be a name unless it is quoted.
    Syn0004,
    /// `CQ-SYN-0007`: the statement nests more than [`crate::parse::MAX_DEPTH`] levels deep.
    Syn0007,
}

/// The stage an error belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Stage {
    Lex,
    Parse,
}

impl Code {
    pub const ALL: [Code; 8] = [
        Code::Lex0001,
        Code::Lex0002,
        Code::Lex0003,
        Code::Syn0001,
        Code::Syn0002,
        Code::Syn0003,
        Code::Syn0004,
        Code::Syn0007,
    ];

    /// The CrossQL code, `CQ-<AREA>-<NNNN>`.
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Lex0001 => "CQ-LEX-0001",
            Code::Lex0002 => "CQ-LEX-0002",
            Code::Lex0003 => "CQ-LEX-0003",
            Code::Syn0001 => "CQ-SYN-0001",
            Code::Syn0002 => "CQ-SYN-0002",
            Code::Syn0003 => "CQ-SYN-0003",
            Code::Syn0004 => "CQ-SYN-0004",
            Code::Syn0007 => "CQ-SYN-0007",
        }
    }

    /// The SQLSTATE: `54001` (statement_too_complex) for too deep a statement, `42601` (syntax_error) for the rest.
    pub fn sqlstate(self) -> &'static str {
        match self {
            Code::Syn0007 => "54001",
            _ => "42601",
        }
    }

    pub fn stage(self) -> Stage {
        match self {
            Code::Lex0001 | Code::Lex0002 | Code::Lex0003 => Stage::Lex,
            _ => Stage::Parse,
        }
    }

    /// The catalogue's message for the code.
    pub fn catalogue_message(self) -> &'static str {
        match self {
            Code::Lex0001 => "the character string has no closing quote",
            Code::Lex0002 => "the delimited identifier has no closing quote",
            Code::Lex0003 => "no token starts with this character",
            Code::Syn0001 => "unexpected token",
            Code::Syn0002 => "unexpected end of input",
            Code::Syn0003 => {
                "the characters of a dependency arrow (-> or ->>) or a row-pattern exclusion ({- -}) must touch"
            }
            Code::Syn0004 => "a reserved word can't be a name unless it is quoted",
            Code::Syn0007 => "the statement nests more than 256 levels deep",
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: Code,
    pub span: Span,
    /// The message: what was found and what was expected.
    pub message: String,
    /// What the grammar accepts at this point, as they are named in messages, in order.
    pub expected: Vec<String>,
    /// "did you mean ...?"
    pub suggestion: Option<String>,
    /// A hand-written hint for a common mistake.
    pub hint: Option<String>,
}

impl Diagnostic {
    pub fn sqlstate(&self) -> &'static str {
        self.code.sqlstate()
    }

    /// The diagnostic as text: the position, code and SQLSTATE, the message, the source line with a caret under
    /// the span, and the suggestion and hint.
    pub fn render(&self, src: &str) -> String {
        let ix = LineIndex::new(src);
        let at = ix.line_col(self.span.start);
        let mut out = format!(
            "error {} ({}) at {}: {}\n",
            self.code,
            self.sqlstate(),
            ix.format(self.span),
            self.message
        );
        let line = ix.line_text(at.line);
        let gutter = at.line.to_string();
        out.push_str(&format!("{gutter} | {line}\n"));
        let pad: String = line
            .chars()
            .take(at.column as usize - 1)
            .map(|c| if c == '\t' { '\t' } else { ' ' })
            .collect();
        let end = ix.line_col(self.span.end);
        let width = if end.line == at.line {
            (end.column - at.column).max(1)
        } else {
            (line.chars().count() as u32 + 1 - at.column).max(1)
        };
        out.push_str(&format!(
            "{} | {pad}{}\n",
            " ".repeat(gutter.len()),
            "^".repeat(width as usize)
        ));
        if let Some(s) = &self.suggestion {
            out.push_str(&format!("  did you mean {s}?\n"));
        }
        if let Some(h) = &self.hint {
            out.push_str(&format!("  hint: {h}\n"));
        }
        out
    }
}

/// Joins names as `a`, `a or b`, `a, b or c`.
pub fn either(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_points_at_the_span() {
        let d = Diagnostic {
            code: Code::Syn0001,
            span: Span::new(9, 13),
            message: "expected FROM, found FORM".into(),
            expected: vec!["FROM".into()],
            suggestion: Some("FROM".into()),
            hint: None,
        };
        let r = d.render("SELECT a FORM t");
        assert_eq!(
            r,
            "error CQ-SYN-0001 (42601) at 1:10-1:14: expected FROM, found FORM\n1 | SELECT a FORM t\n  |          ^^^^\n  did you mean FROM?\n"
        );
    }

    #[test]
    fn either_joins() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(either(&s(&["a"])), "a");
        assert_eq!(either(&s(&["a", "b", "c"])), "a, b or c");
    }
}
