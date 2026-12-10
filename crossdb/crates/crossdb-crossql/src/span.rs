//! Positions in query text.
//!
//! A [`Span`] is a pair of byte offsets into the script, end exclusive. Messages and the conformance corpus give
//! positions as `line:column`, 1-based, with columns counted in Unicode scalar values and lines separated by `\n`
//! (wiki: CrossDB-CrossQL-Reference, "Error model"); [`LineIndex`] converts.

use std::fmt;

/// Byte offsets `start..end` into the script text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub const fn new(start: u32, end: u32) -> Span {
        Span { start, end }
    }

    /// An empty span at `at`.
    pub const fn at(at: u32) -> Span {
        Span { start: at, end: at }
    }

    /// The smallest span that covers both.
    pub fn to(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    pub fn len(self) -> u32 {
        self.end - self.start
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// The text this span covers.
    pub fn text(self, src: &str) -> &str {
        &src[self.start as usize..self.end as usize]
    }
}

/// A 1-based line and column (in scalar values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LineCol {
    pub line: u32,
    pub column: u32,
}

impl fmt::Display for LineCol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// The start of every line of a text, to turn byte offsets into lines and columns.
#[derive(Debug, Clone)]
pub struct LineIndex<'s> {
    text: &'s str,
    starts: Vec<u32>,
}

impl<'s> LineIndex<'s> {
    pub fn new(text: &'s str) -> LineIndex<'s> {
        let mut starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i as u32 + 1);
            }
        }
        LineIndex { text, starts }
    }

    /// The line and column of byte offset `at` (which must be on a character boundary).
    pub fn line_col(&self, at: u32) -> LineCol {
        let line = self.starts.partition_point(|&s| s <= at) - 1;
        let start = self.starts[line] as usize;
        let column = self.text[start..at as usize].chars().count() as u32 + 1;
        LineCol {
            line: line as u32 + 1,
            column,
        }
    }

    /// The span as `line:column-line:column`, the corpus's notation.
    pub fn format(&self, span: Span) -> String {
        format!("{}-{}", self.line_col(span.start), self.line_col(span.end))
    }

    /// The text of 1-based line `line`, without its line break.
    pub fn line_text(&self, line: u32) -> &'s str {
        let i = line as usize - 1;
        let start = self.starts[i] as usize;
        let end = self
            .starts
            .get(i + 1)
            .map_or(self.text.len(), |&e| e as usize - 1);
        let s = &self.text[start..end];
        s.strip_suffix('\r').unwrap_or(s)
    }

    pub fn lines(&self) -> u32 {
        self.starts.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_count_scalar_values_and_lines_split_at_line_feed() {
        let t = "SELECT 'é'\n  x";
        let ix = LineIndex::new(t);
        assert_eq!(ix.line_col(0), LineCol { line: 1, column: 1 });
        // The closing quote follows a two-byte character, which is one column.
        let q = t.rfind('\'').unwrap() as u32;
        assert_eq!(
            ix.line_col(q),
            LineCol {
                line: 1,
                column: 10
            }
        );
        let x = t.find('x').unwrap() as u32;
        assert_eq!(ix.line_col(x), LineCol { line: 2, column: 3 });
        assert_eq!(ix.format(Span::new(7, t.len() as u32)), "1:8-2:4");
        assert_eq!(ix.line_text(1), "SELECT 'é'");
        assert_eq!(ix.lines(), 2);
    }

    #[test]
    fn spans_join() {
        assert_eq!(Span::new(3, 5).to(Span::new(1, 4)), Span::new(1, 5));
        assert!(Span::at(4).is_empty());
        assert_eq!(Span::new(0, 6).text("SELECT 1"), "SELECT");
    }
}
