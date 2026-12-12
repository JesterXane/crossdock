//! The parsed form both pattern languages produce, before compilation to a program.

use super::set::CharSet;

/// A zero-width assertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// The start of the text.
    Start,
    /// The end of the text.
    End,
    /// Multi-line `^` (F&O 3.1, section 5.6.2, flag `m`): the start of the text, or just after a newline that is
    /// not the text's last character.
    LineStart,
    /// Multi-line `$`: just before a newline, or the end of the text if the text does not end with a newline.
    LineEnd,
}

/// A parsed regular expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hir {
    /// Matches the empty string.
    Empty,
    /// Matches one character in the set.
    Class(CharSet),
    Concat(Vec<Hir>),
    /// The alternatives, in priority order.
    Alt(Vec<Hir>),
    Repeat {
        hir: Box<Hir>,
        min: u32,
        max: Option<u32>,
        /// Greedy (longest first) or reluctant (shortest first).
        greedy: bool,
    },
    /// A group; `index` is the capturing group's number (from 1), `None` for a non-capturing group.
    Group {
        hir: Box<Hir>,
        index: Option<u32>,
    },
    Look(Look),
}
