//! `decl-lex`: the shared lexer for Crossdock's declaration formats, written with the standard library only.
//!
//! It implements the lexical rules and entry forms of the wiki page ARCH-Service-Descriptor-Format, which a format
//! built on it (the service descriptor, `arch-descriptor`) then checks against its own schema:
//!
//! - [`check_source`]: the size limit, UTF-8 without a byte-order mark, and LF or CRLF line endings;
//! - [`parse`]: indentation (two spaces per level, no tabs outside quoted text), comments, the entry forms
//!   (`key: value`, `key:`, `- value`, `- key: value`), quoted and unquoted text, and duplicate keys, into a
//!   [`Node`] tree.
//!
//! The parser stops at the first error. Every error carries a stable code ([`code`]) and a 1-based line and column;
//! the column counts bytes.
//!
//! The ORM's schema language (ORM 2, JAM-959) is planned to reuse this crate by path.
#![forbid(unsafe_code)]

mod tree;

pub use tree::{Field, Item, Node, Text, parse};

use std::fmt;

/// The stable error codes of the lexical layer. A format built on this crate adds its own (for example
/// `unknown-key`).
pub mod code {
    /// Invalid UTF-8, or a byte-order mark.
    pub const ENCODING: &str = "encoding";
    /// Larger than the format's size limit.
    pub const TOO_LARGE: &str = "too-large";
    /// A carriage return not followed by a line feed.
    pub const LINE_ENDING: &str = "line-ending";
    /// A tab outside quoted text.
    pub const TAB: &str = "tab";
    /// Indentation that is not a multiple of two spaces, deeper than its block allows, or nested too deeply.
    pub const INDENT: &str = "indent";
    /// Anything else that is not one of the entry forms.
    pub const SYNTAX: &str = "syntax";
    /// A key given twice in one mapping.
    pub const DUPLICATE_KEY: &str = "duplicate-key";
}

/// A position in the source: 1-based line and column. The column counts bytes, so a column after non-ASCII text is
/// larger than the number of characters before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Pos {
    pub line: u32,
    pub column: u32,
}

impl Pos {
    pub const fn new(line: u32, column: u32) -> Pos {
        Pos { line, column }
    }
}

impl fmt::Display for Pos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.column)
    }
}

/// An error at a position, with a stable code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub pos: Pos,
    pub message: String,
}

impl Error {
    pub fn new(code: &'static str, pos: Pos, message: impl Into<String>) -> Error {
        Error {
            code,
            pos,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    /// `line:column: code: message`. A caller prefixes the file path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}: {}", self.pos, self.code, self.message)
    }
}

impl std::error::Error for Error {}

/// Checks the bytes of a whole file before parsing: at most `max_len` bytes, valid UTF-8 with no byte-order mark,
/// and no carriage return that is not followed by a line feed. Returns the text.
pub fn check_source(bytes: &[u8], max_len: usize) -> Result<&str, Error> {
    if bytes.len() > max_len {
        return Err(Error::new(
            code::TOO_LARGE,
            Pos::new(1, 1),
            format!("the file is {} bytes; the limit is {max_len}", bytes.len()),
        ));
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(Error::new(
            code::ENCODING,
            Pos::new(1, 1),
            "the file starts with a UTF-8 byte-order mark; save it without one",
        ));
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => {
            return Err(Error::new(
                code::ENCODING,
                pos_of(bytes, e.valid_up_to()),
                "the file is not valid UTF-8",
            ));
        }
    };
    let b = text.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c == b'\r' && b.get(i + 1) != Some(&b'\n') {
            return Err(Error::new(
                code::LINE_ENDING,
                pos_of(b, i),
                "a carriage return must be followed by a line feed (use LF or CRLF line endings)",
            ));
        }
    }
    Ok(text)
}

/// The 1-based line and byte column of byte offset `at`.
fn pos_of(bytes: &[u8], at: usize) -> Pos {
    let before = &bytes[..at];
    let line = before.iter().filter(|&&c| c == b'\n').count() + 1;
    let line_start = before
        .iter()
        .rposition(|&c| c == b'\n')
        .map_or(0, |p| p + 1);
    Pos::new(saturate(line), saturate(at - line_start + 1))
}

/// A count as a `u32`, saturating; sources are size-limited far below `u32::MAX`.
pub(crate) fn saturate(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_lf_and_crlf_and_utf8() {
        assert_eq!(check_source(b"a: b\r\nc: d\n", 64), Ok("a: b\r\nc: d\n"));
        assert!(check_source("a: caf\u{e9}\n".as_bytes(), 64).is_ok());
        assert_eq!(check_source(b"", 0), Ok(""));
    }

    #[test]
    fn rejects_size_bom_invalid_utf8_and_lone_cr() {
        assert_eq!(check_source(b"abc", 2).unwrap_err().code, code::TOO_LARGE);
        let e = check_source(b"\xEF\xBB\xBFa: b\n", 64).unwrap_err();
        assert_eq!((e.code, e.pos), (code::ENCODING, Pos::new(1, 1)));
        let e = check_source(b"a: b\nc: \xFF\n", 64).unwrap_err();
        assert_eq!((e.code, e.pos), (code::ENCODING, Pos::new(2, 4)));
        let e = check_source(b"a: b\rc: d\n", 64).unwrap_err();
        assert_eq!((e.code, e.pos), (code::LINE_ENDING, Pos::new(1, 5)));
        let e = check_source(b"a: b\r", 64).unwrap_err();
        assert_eq!(e.code, code::LINE_ENDING);
    }

    #[test]
    fn errors_print_position_code_and_message() {
        let e = Error::new(code::TAB, Pos::new(3, 7), "a tab");
        assert_eq!(e.to_string(), "3:7: tab: a tab");
    }
}
