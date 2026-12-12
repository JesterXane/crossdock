//! `arch-descriptor`: the service descriptor format, `service.cxd`, formats 1 and 3 (there is no format 2). Specified
//! on the wiki page ARCH-Service-Descriptor-Format (format 1 approved 2026-12-09 in JAM-668 and format 3 in JAM-727,
//! each before its parser was written; rule 14).
//!
//! [`parse`] checks one file: the lexical rules and entry forms (through `decl-lex`), then the format-1 schema, into
//! an [`arch_catalog_model::ServiceDescriptor`]. It stops at the first error. Checks across files (unique names,
//! references, declared equals actual) belong to `arch-fitness`.
#![forbid(unsafe_code)]

mod canonical;
mod schema;
mod values;
mod write;

pub use canonical::canonical;
pub use decl_lex::{Error, Pos};
pub use write::write;

/// The largest descriptor file, in bytes.
pub const MAX_LEN: usize = 64 * 1024;

/// The file name of a descriptor, next to its project's `.csproj` or `Cargo.toml`.
pub const FILE_NAME: &str = "service.cxd";

/// The stable error codes: the lexical ones from `decl-lex`, and the schema's own.
pub mod code {
    pub use decl_lex::code::*;
    /// A key the format does not allow in that place.
    pub const UNKNOWN_KEY: &str = "unknown-key";
    /// A required key is absent.
    pub const MISSING_KEY: &str = "missing-key";
    /// A value that does not match its type.
    pub const BAD_VALUE: &str = "bad-value";
    /// A `format` this reader does not support.
    pub const FORMAT_VERSION: &str = "format-version";

    /// Every code, in the order of the wiki page's Errors section.
    pub const ALL: [&str; 11] = [
        ENCODING,
        TOO_LARGE,
        LINE_ENDING,
        TAB,
        INDENT,
        SYNTAX,
        UNKNOWN_KEY,
        DUPLICATE_KEY,
        MISSING_KEY,
        BAD_VALUE,
        FORMAT_VERSION,
    ];
}

/// Parses one descriptor file's bytes.
pub fn parse(bytes: &[u8]) -> Result<arch_catalog_model::ServiceDescriptor, Error> {
    let text = decl_lex::check_source(bytes, MAX_LEN)?;
    let root = decl_lex::parse(text)?;
    schema::descriptor(&root)
}
