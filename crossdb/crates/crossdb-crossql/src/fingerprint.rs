//! Statement fingerprints (user decision 7).
//!
//! A fingerprint identifies a statement's shape: two statements that differ only in literal values, parameter names,
//! the length of a constant list, the case of unquoted names (not of JSON keys in document paths, user decision 16),
//! spacing or comments have the same fingerprint. It is built
//! from the AST, not the tokens: [`crate::print::masked`] writes the canonical text, and its XXH3-64 hash (DB 4) is the
//! fingerprint's value. The dialect is kept beside the hash, so the same text in two dialects never collides.

use crossdb_prims::xxhash::xxh3_64;

use crate::lex::Dialect;
use crate::parse::ParsedStatement;
use crate::print;

/// A statement's fingerprint.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Fingerprint {
    /// The dialect the statement was parsed in.
    pub dialect: Dialect,
    /// The canonical text with literals and parameters masked.
    pub text: String,
    /// XXH3-64 of `text`'s UTF-8 bytes, seed 0.
    pub hash: u64,
}

/// The fingerprint of `stmt`, whose source is `src`.
pub fn of(src: &str, stmt: &ParsedStatement) -> Fingerprint {
    let text = print::masked(src, stmt);
    let hash = xxh3_64(text.as_bytes(), 0);
    Fingerprint {
        dialect: stmt.dialect,
        text,
        hash,
    }
}
