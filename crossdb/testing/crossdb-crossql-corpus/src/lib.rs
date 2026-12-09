//! CrossDB testing: the CrossQL 1 conformance corpus and its checker (DB 167, JAM-894). Never ships.
//!
//! - [`ebnf`] reads the grammar file (`crates/crossdb-crossql/grammar/crossql-1.ebnf`, W3C EBNF with the
//!   extensions on the wiki page CrossDB-CrossQL-Reference, "Grammar notation").
//! - [`analysis`] checks the syntactic grammar is LL(1), apart from the listed two-token exceptions.
//! - [`lex`] and [`recognize`] are a grammar-driven lexer and recognizer: the reference the corpus is checked with.
//! - [`corpus`] and [`value`] read and write the corpus format `crossql-corpus/1` (wiki:
//!   CrossDB-CrossQL-Corpus-Format), and [`json`] validates the JSON texts of its `DOCUMENT` values.
#![forbid(unsafe_code)]

pub mod analysis;
pub mod corpus;
pub mod ebnf;
pub mod json;
pub mod keywords;
pub mod lex;
pub mod recognize;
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
