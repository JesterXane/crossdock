//! CrossDB testing: the CrossQL 1 conformance corpus and its checker (DB 167, JAM-894). Never ships.
//!
//! - [`ebnf`] reads the grammar file (`crates/crossdb-crossql/grammar/crossql-1.ebnf`, W3C EBNF with the
//!   extensions on the wiki page CrossDB-CrossQL-Reference, "Grammar notation").
//! - [`analysis`] checks the syntactic grammar is LL(1), apart from the listed K-token exceptions, and
//!   [`keywords`] checks the split into reserved and non-reserved words.
//! - [`lex`], [`script`] and [`recognize`] are a grammar-driven lexer and recognizer: the reference the corpus is
//!   checked with.
//! - [`corpus`] and [`value`] read and write the corpus format `crossql-corpus/1` (wiki:
//!   CrossDB-CrossQL-Corpus-Format), and [`json`] validates the JSON texts of its `DOCUMENT` values.
//! - [`check`] runs the corpus checks, with the error [`catalogue`] and the wiki's heading [`anchors`].
//! - [`gates`] runs the three CI gates on text in memory.
//! - [`render`] writes the grammar, its exceptions, the reserved words and the error catalogue into the wiki.
#![forbid(unsafe_code)]

pub mod analysis;
pub mod anchors;
pub mod catalogue;
pub mod check;
pub mod corpus;
pub mod ebnf;
pub mod gates;
pub mod json;
pub mod keywords;
pub mod lex;
pub mod parser;
pub mod recognize;
pub mod render;
pub mod script;
pub mod value;

use std::path::{Path, PathBuf};

/// The `crossdb/` workspace directory.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the workspace")
        .to_path_buf()
}

/// The grammar file.
pub fn grammar_path() -> PathBuf {
    workspace_root().join("crates/crossdb-crossql/grammar/crossql-1.ebnf")
}

/// The error catalogue.
pub fn errors_path() -> PathBuf {
    workspace_root().join("crates/crossdb-crossql/grammar/errors-1.txt")
}

/// The wiki source, `docs/wiki` in the repository.
pub fn wiki_dir() -> PathBuf {
    workspace_root().join("../docs/wiki")
}
