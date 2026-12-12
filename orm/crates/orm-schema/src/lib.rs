//! `orm-schema`: the parser and canonical printer of Crossdock's ORM schema language, format 1 (ORM 2, JAM-959),
//! written with the standard library only.
//!
//! The format is specified on the wiki page ORM-Schema-Format (rule 14) and registered as `orm-schema/1` in
//! `orm/formats.txt`. A file is checked in three passes, each stopping at the first error:
//!
//! 1. [`lex`]: the size limit, UTF-8 without a byte-order mark, line endings, and tokens;
//! 2. [`parse`](mod@parse): the grammar, into a [`Schema`] tree;
//! 3. [`check`]: the rules that span a file (names, keys, reasons, options, the columns and tables named).
//!
//! [`print`] writes a tree in the canonical layout, so `parse(print(x)) == x`. [`dump`] writes a tree as indented
//! text, for the golden files.
#![forbid(unsafe_code)]

pub mod ast;
pub mod check;
pub mod lex;
pub mod parse;
pub mod print;

pub use ast::Schema;
pub use print::{dump, print};

use std::fmt;

/// The stable error codes (wiki ORM-Schema-Format, "Errors").
pub mod code {
    pub const ENCODING: &str = "encoding";
    pub const TOO_LARGE: &str = "too-large";
    pub const LINE_ENDING: &str = "line-ending";
    pub const TOKEN: &str = "token";
    pub const SYNTAX: &str = "syntax";
    pub const UNSUPPORTED_FORMAT: &str = "unsupported-format";
    pub const DEPTH: &str = "depth";
    pub const DUPLICATE_NAME: &str = "duplicate-name";
    pub const UNKNOWN_TYPE: &str = "unknown-type";
    pub const KEY: &str = "key";
    pub const MISSING_REASON: &str = "missing-reason";
    pub const UNEXPECTED_REASON: &str = "unexpected-reason";
    pub const BAD_OPTION: &str = "bad-option";
    pub const DUPLICATE_OPTION: &str = "duplicate-option";
    pub const UNKNOWN_COLUMN: &str = "unknown-column";
    pub const UNKNOWN_TABLE: &str = "unknown-table";
    pub const MISPLACED_DOC: &str = "misplaced-doc";
    pub const BAD_DEFAULT: &str = "bad-default";

    /// Every code, in the wiki's order.
    pub const ALL: [&str; 18] = [
        ENCODING,
        TOO_LARGE,
        LINE_ENDING,
        TOKEN,
        SYNTAX,
        UNSUPPORTED_FORMAT,
        DEPTH,
        DUPLICATE_NAME,
        UNKNOWN_TYPE,
        KEY,
        MISSING_REASON,
        UNEXPECTED_REASON,
        BAD_OPTION,
        DUPLICATE_OPTION,
        UNKNOWN_COLUMN,
        UNKNOWN_TABLE,
        MISPLACED_DOC,
        BAD_DEFAULT,
    ];
}

/// A position in the source: 1-based line and column. The column counts bytes.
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

/// The first error found in a file.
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

    /// `<file>:<line>:<column>: <code>: <message>`.
    pub fn located(&self, file: &str) -> String {
        format!("{file}:{}: {}: {}", self.pos, self.code, self.message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}: {}", self.pos, self.code, self.message)
    }
}

impl std::error::Error for Error {}

/// Reads a `.cxs` file: lexes, parses and checks it.
pub fn read(src: &[u8]) -> Result<Schema, Error> {
    let tokens = lex::lex(src)?;
    let schema = parse::parse(tokens)?;
    check::check(&schema)?;
    Ok(schema)
}
