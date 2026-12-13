//! `arch-idl`: the contract IDL, `.cxi` files, format 1. Specified on the wiki page ARCH-Contract-IDL-Format
//! (approved 2026-12-10, before this parser was written; rule 14).
//!
//! [`parse`] reads one file into its syntax tree ([`File`]) and stops at the first lexical or `syntax` error.
//! [`check`] takes a set of files, resolves every `use` and type name across them, and applies the format's checks,
//! giving a [`Model`]. [`read_case`] and [`read_contracts`] read and check files from disk. The generators that write
//! C# and Rust from a model are in `arch-idlgen`.
#![forbid(unsafe_code)]

pub mod api;
mod ast;
mod canonical;
mod check;
mod lex;
pub mod names;
mod parse;

use std::fs;
use std::path::{Path, PathBuf};

pub use ast::{
    AnnoArg, AnnoValue, Annotation, Base, Const, ConstValue, Decl, DeclKind, Enum, EnumValue,
    Field, File, Ident, Method, NumLit, Record, Scalar, Service, Type, Use,
};
pub use canonical::{canonical, quote, type_text};
pub use check::{Model, Target, check, duration_seconds, resolve};
pub use decl_lex::{Error, Pos};
pub use parse::{KEYWORDS, MAX_IDENT, is_pascal, is_snake};

/// The largest `.cxi` file, in bytes.
pub const MAX_LEN: usize = 1024 * 1024;

/// The newest format version this crate reads (format 2 adds streams, format 3 adds `@batch`; it reads every older
/// file).
pub const FORMAT: u32 = 3;

/// The file extension.
pub const EXTENSION: &str = "cxi";

/// The stable error codes: wiki ARCH-Contract-IDL-Format, "Errors".
pub mod code {
    pub use decl_lex::code::{ENCODING, LINE_ENDING, SYNTAX, TOO_LARGE};
    /// Two names in one scope, also after conversion, or a file not named after its package.
    pub const DUPLICATE_NAME: &str = "duplicate-name";
    /// A field, parameter or enum value number out of range or with a leading zero.
    pub const BAD_NUMBER: &str = "bad-number";
    /// A number used twice in one record, enum, method or `reserved` list.
    pub const DUPLICATE_NUMBER: &str = "duplicate-number";
    /// A number listed in `reserved`.
    pub const RESERVED_NUMBER: &str = "reserved-number";
    /// A type, package or imported name that does not exist, or a service used as a type.
    pub const UNKNOWN_TYPE: &str = "unknown-type";
    /// The wrong number of type arguments.
    pub const GENERIC_ARITY: &str = "generic-arity";
    /// A map key that is not boolean, an integer type, text, uuid or date.
    pub const BAD_KEY_TYPE: &str = "bad-key-type";
    /// A record that contains itself other than inside a list or a map.
    pub const RECURSIVE_TYPE: &str = "recursive-type";
    /// Packages that use each other in a cycle.
    pub const USE_CYCLE: &str = "use-cycle";
    /// A `decimal(p, s)` out of range.
    pub const BAD_DECIMAL: &str = "bad-decimal";
    /// An unknown, misplaced, repeated or malformed annotation, or a missing `@owner`.
    pub const BAD_ANNOTATION: &str = "bad-annotation";
    /// A package version part that is not a number.
    pub const BAD_VERSION: &str = "bad-version";
    /// An unused or optional type parameter.
    pub const BAD_GENERIC: &str = "bad-generic";
    /// An enum with no values.
    pub const EMPTY_ENUM: &str = "empty-enum";
    /// A name the generated code cannot have.
    pub const RESERVED_NAME: &str = "reserved-name";
    /// An optional result or error with `!`, or an error that is not a record or an enum.
    pub const BAD_RESULT: &str = "bad-result";
    /// A `@command` method whose parameter 1 is not the Kernel's `IdempotencyKey` (ARCH 2).
    pub const BAD_COMMAND: &str = "bad-command";
    /// A constant whose type is not allowed, or whose value is of the wrong kind or out of range (ARCH 2).
    pub const BAD_CONST: &str = "bad-const";
    /// Format 2 (ARCH 7): a stream parameter that is not the only one or not numbered 1, a method that streams
    /// both ways, or a streamed type that is not a record.
    pub const BAD_STREAM: &str = "bad-stream";

    /// Every code, in the order of the wiki page's Errors section.
    pub const ALL: [&str; 23] = [
        ENCODING,
        TOO_LARGE,
        LINE_ENDING,
        SYNTAX,
        DUPLICATE_NAME,
        BAD_NUMBER,
        DUPLICATE_NUMBER,
        RESERVED_NUMBER,
        UNKNOWN_TYPE,
        GENERIC_ARITY,
        BAD_KEY_TYPE,
        RECURSIVE_TYPE,
        USE_CYCLE,
        BAD_DECIMAL,
        BAD_ANNOTATION,
        BAD_VERSION,
        BAD_GENERIC,
        EMPTY_ENUM,
        RESERVED_NAME,
        BAD_RESULT,
        BAD_COMMAND,
        BAD_CONST,
        BAD_STREAM,
    ];
}

/// Parses one file's bytes: the size, encoding and line endings, the tokens, then the grammar.
pub fn parse(bytes: &[u8]) -> Result<File, Error> {
    let text = decl_lex::check_source(bytes, MAX_LEN)?;
    let tokens = lex::lex(text)?;
    parse::parse(tokens)
}

/// Why a set of files could not be read: a file that could not be read from disk, or one with an IDL error.
#[derive(Debug)]
pub enum LoadError {
    Io(PathBuf, std::io::Error),
    Idl(PathBuf, Error),
}

impl std::fmt::Display for LoadError {
    /// `path: error`, or `path:line:column: code: message`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Io(p, e) => write!(f, "{}: {e}", p.display()),
            LoadError::Idl(p, e) => write!(f, "{}:{e}", p.display()),
        }
    }
}

impl std::error::Error for LoadError {}

fn read_file(path: &Path) -> Result<File, LoadError> {
    let bytes = fs::read(path).map_err(|e| LoadError::Io(path.to_path_buf(), e))?;
    parse(&bytes).map_err(|e| LoadError::Idl(path.to_path_buf(), e))
}

/// Reads `<dir>/<name>.cxi` and, for each `use`, `<dir>/<package>.cxi`, transitively (a used package that has no file
/// is left out, and [`check`] reports it), then checks them. The first file of the model is `<name>.cxi`. This is
/// how the golden test reads a case.
pub fn read_case(dir: &Path, name: &str) -> Result<Model, LoadError> {
    let first = dir.join(format!("{name}.{EXTENSION}"));
    let mut paths = vec![first.clone()];
    let mut files = vec![read_file(&first)?];
    let mut i = 0;
    while i < files.len() {
        let wanted: Vec<String> = files[i]
            .uses
            .iter()
            .map(|u| u.package.text.clone())
            .collect();
        for p in wanted {
            let path = dir.join(format!("{p}.{EXTENSION}"));
            if paths.contains(&path) || !path.is_file() {
                continue;
            }
            files.push(read_file(&path)?);
            paths.push(path);
        }
        i += 1;
    }
    check(files).map_err(|(i, e)| LoadError::Idl(paths[i].clone(), e))
}

/// Reads every `*.cxi` file in `dir` (not its sub-directories), in name order, and checks them as one set. Each file
/// must be named after its package (`duplicate-name` otherwise). A missing directory is an empty set.
pub fn read_contracts(dir: &Path) -> Result<(Model, Vec<PathBuf>), LoadError> {
    let mut paths = Vec::new();
    if dir.is_dir() {
        let entries = fs::read_dir(dir).map_err(|e| LoadError::Io(dir.to_path_buf(), e))?;
        for e in entries {
            let e = e.map_err(|err| LoadError::Io(dir.to_path_buf(), err))?;
            let p = e.path();
            if p.is_file() && p.extension().and_then(|x| x.to_str()) == Some(EXTENSION) {
                paths.push(p);
            }
        }
    }
    paths.sort();
    let mut files = Vec::new();
    for p in &paths {
        let f = read_file(p)?;
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        if stem != f.name.text {
            return Err(LoadError::Idl(
                p.clone(),
                Error::new(
                    code::DUPLICATE_NAME,
                    f.name.pos,
                    format!(
                        "package `{}` must be in a file named `{}.{EXTENSION}`",
                        f.name.text, f.name.text
                    ),
                ),
            ));
        }
        files.push(f);
    }
    let model = check(files).map_err(|(i, e)| LoadError::Idl(paths[i].clone(), e))?;
    Ok((model, paths))
}
