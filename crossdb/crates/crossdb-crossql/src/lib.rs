//! CrossDB query: CrossQL 1's lexer, parser, typed AST, diagnostics and statement fingerprints (DB 35, JAM-762).
//!
//! The language is specified on the wiki page CrossDB-CrossQL-Reference, from the grammar in
//! `grammar/crossql-1.ebnf` and the error catalogue in `grammar/errors-1.txt` (DB 167). Layer: query.
#![forbid(unsafe_code)]

pub mod ast;
pub mod construct;
pub mod error;
pub mod fingerprint;
mod hll;
pub mod keywords;
pub mod lex;
pub mod literal;
pub mod locate;
pub mod metrics;
pub mod parse;
pub mod print;
pub mod span;
mod suggest;
pub mod token;
