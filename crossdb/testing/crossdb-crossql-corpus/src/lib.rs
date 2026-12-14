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
//! - [`render`] writes the grammar, its exceptions, the reserved words, the error catalogue and the function table
//!   into the wiki.
//! - [`functions`] reads the built-in function list and writes the binder's overload table (DB 36).
//! - [`binder`] runs the corpus through the binder (`crossdb-bind`, DB 36).
// `run` calls the C ABI exports, so unsafe code is denied everywhere except there (rule 15).
#![deny(unsafe_code)]

pub mod analysis;
pub mod anchors;
pub mod binder;
pub mod catalogue;
pub mod check;
pub mod corpus;
pub mod ebnf;
pub mod functions;
pub mod gates;
pub mod json;
pub mod keywords;
pub mod known;
pub mod lex;
pub mod lower;
pub mod outcome;
pub mod parser;
pub mod recognize;
pub mod render;
pub mod run;
pub mod script;
pub mod value;
pub mod withdrawn;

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

/// The built-in function list (DB 36).
pub fn functions_path() -> PathBuf {
    workspace_root().join("crates/crossdb-crossql/grammar/functions-1.txt")
}

/// The binder's overload table, generated from [`functions_path`] by `gen-functions`.
pub fn functions_table_path() -> PathBuf {
    workspace_root().join("crates/crossdb-bind/src/functions_table.rs")
}

/// The wiki source, `docs/wiki` in the repository.
pub fn wiki_dir() -> PathBuf {
    workspace_root().join("../docs/wiki")
}
