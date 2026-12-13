//! `arch-problems`: the problem catalog format, `problems.cxp`, format 1 (wiki ARCH-Problem-Catalog-Format, approved
//! 2026-12-12 in JAM-672 before this reader was written; rule 14).
//!
//! [`parse`] reads one file: the lexical rules and entry forms (through `decl-lex`, as for `service.cxd`), then the
//! schema, into a [`Catalog`]. It stops at the first error. [`generate`] writes the Rust a service's `build.rs`
//! puts in `OUT_DIR`; [`build`] does both for a `build.rs`. Checks across files belong to `arch-fitness`.
#![forbid(unsafe_code)]

pub use decl_lex::{Error, Pos};
use decl_lex::{Field, Node, Text};

/// The largest catalog file, in bytes.
pub const MAX_LEN: usize = 64 * 1024;
/// The file name of a catalog, next to its crate's `Cargo.toml`.
pub const FILE_NAME: &str = "problems.cxp";
/// The most types one file may list.
pub const MAX_TYPES: usize = 256;
/// The longest `title`, in bytes.
pub const MAX_TITLE: usize = 200;
/// The longest `description`, in bytes.
pub const MAX_DESCRIPTION: usize = 2000;
/// The longest module name, in characters.
pub const MAX_MODULE: usize = 32;

/// The stable error codes: the lexical ones from `decl-lex`, and the schema's own.
pub mod code {
    pub use decl_lex::code::*;
    /// A key the format does not allow in that place.
    pub const UNKNOWN_KEY: &str = "unknown-key";
    /// A required key is absent, or not where the format puts it.
    pub const MISSING_KEY: &str = "missing-key";
    /// A value that does not match its type.
    pub const BAD_VALUE: &str = "bad-value";
    /// A code listed twice.
    pub const DUPLICATE_CODE: &str = "duplicate-code";
    /// A `format` this reader does not support.
    pub const FORMAT_VERSION: &str = "format-version";

    /// Every code, in the order of the wiki page's Errors section.
    pub const ALL: [&str; 12] = [
        ENCODING,
        TOO_LARGE,
        LINE_ENDING,
        TAB,
        INDENT,
        SYNTAX,
        DUPLICATE_KEY,
        UNKNOWN_KEY,
        MISSING_KEY,
        BAD_VALUE,
        DUPLICATE_CODE,
        FORMAT_VERSION,
    ];
}

/// One problem type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemType {
    pub code: String,
    pub status: u16,
    pub title: String,
    pub description: String,
    /// Where its `- code:` item starts.
    pub pos: Pos,
}

/// A parsed catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    pub module: String,
    pub module_pos: Pos,
    pub types: Vec<ProblemType>,
}

type R<T> = Result<T, Error>;

const ROOT_KEYS: [&str; 3] = ["format", "module", "types"];
const TYPE_KEYS: [&str; 4] = ["code", "status", "title", "description"];

/// Parses one catalog file's bytes.
pub fn parse(bytes: &[u8]) -> Result<Catalog, Error> {
    let text = decl_lex::check_source(bytes, MAX_LEN)?;
    let root = decl_lex::parse(text)?;
    catalog(&root)
}

/// Whether `name` is a module name: `[a-z][a-z0-9]*`, 1 to 32 characters.
pub fn valid_module(name: &str) -> bool {
    (1..=MAX_MODULE).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Whether `code` is a problem code (wiki ARCH-Chassis-HTTP-Format, "Problem details"): 3 to 64 characters,
/// lowercase ASCII letters, digits and `-`, starting with a letter, with a `-` that is not first or last, and no
/// `--`. The same rule as `arch_chassis::wire::valid_code`, which sits in a higher layer.
pub fn valid_code(code: &str) -> bool {
    (3..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && code.as_bytes()[0].is_ascii_lowercase()
        && code
            .split_once('-')
            .is_some_and(|(m, rest)| !m.is_empty() && !rest.is_empty())
        && !code.ends_with('-')
        && !code.contains("--")
}

fn catalog(root: &Node<'_>) -> R<Catalog> {
    let start = Pos::new(1, 1);
    let Node::Map(fields) = root else {
        return Err(Error::new(
            code::BAD_VALUE,
            start,
            "a catalog is a block of 'key: value' entries, not a list",
        ));
    };
    let Some(first) = fields.first() else {
        return Err(Error::new(
            code::MISSING_KEY,
            start,
            "the file has no entries; it must start with 'format: 1'",
        ));
    };
    if first.key != "format" {
        return Err(Error::new(
            code::MISSING_KEY,
            first.pos,
            "the first entry must be 'format: 1'",
        ));
    }
    let ft = text(first)?;
    let format = plain(ft)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 9
                && s.bytes().all(|b| b.is_ascii_digit())
                && !(s.len() > 1 && s.starts_with('0'))
        })
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| bad(ft, "format", "a format number"))?;
    if format != 1 {
        return Err(Error::new(
            code::FORMAT_VERSION,
            ft.pos,
            format!("format {format} is not supported by this reader (it reads format 1)"),
        ));
    }
    only(fields, &ROOT_KEYS, "a catalog")?;
    let mf = required(fields, "module", start, "a catalog")?;
    let mt = text(mf)?;
    let module = plain(mt)
        .filter(|s| valid_module(s))
        .ok_or_else(|| {
            bad(
                mt,
                "module",
                "a module name: a lowercase letter, then lowercase letters and digits, at most 32 characters",
            )
        })?
        .to_string();
    let tf = required(fields, "types", start, "a catalog")?;
    let Node::List(items) = &tf.value else {
        return Err(Error::new(
            code::BAD_VALUE,
            tf.pos,
            format!(
                "'types' takes a list of '- code:' items, not a {}",
                tf.value.kind()
            ),
        ));
    };
    if items.len() > MAX_TYPES {
        return Err(Error::new(
            code::BAD_VALUE,
            items[MAX_TYPES].pos,
            format!("a catalog lists at most {MAX_TYPES} types"),
        ));
    }
    let mut types: Vec<ProblemType> = Vec::with_capacity(items.len());
    for item in items {
        let Node::Map(fields) = &item.value else {
            return Err(Error::new(
                code::BAD_VALUE,
                item.pos,
                format!(
                    "each 'types' item is a block that starts with '- code:', not a {}",
                    item.value.kind()
                ),
            ));
        };
        let place = "a problem type";
        match fields.first() {
            Some(f) if f.key == "code" => {}
            _ => {
                return Err(Error::new(
                    code::MISSING_KEY,
                    item.pos,
                    "each problem type starts with '- code:'",
                ));
            }
        }
        only(fields, &TYPE_KEYS, place)?;
        let cf = &fields[0];
        let ct = text(cf)?;
        let code_text = plain(ct)
            .filter(|c| valid_code(c) && c.starts_with(&format!("{module}-")))
            .ok_or_else(|| {
                bad(
                    ct,
                    "code",
                    &format!("a problem code that starts with '{module}-' (lowercase letters, digits and '-')"),
                )
            })?
            .to_string();
        if types.iter().any(|t| t.code == code_text) {
            return Err(Error::new(
                code::DUPLICATE_CODE,
                ct.pos,
                format!("{code_text} is listed twice"),
            ));
        }
        let sf = required(fields, "status", item.pos, place)?;
        let st = text(sf)?;
        let status = plain(st)
            .filter(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|s| (400..=599).contains(s))
            .ok_or_else(|| bad(st, "status", "an error status from 400 to 599"))?;
        let title = bounded(required(fields, "title", item.pos, place)?, MAX_TITLE)?;
        let description = bounded(
            required(fields, "description", item.pos, place)?,
            MAX_DESCRIPTION,
        )?;
        types.push(ProblemType {
            code: code_text,
            status,
            title,
            description,
            pos: item.pos,
        });
    }
    if types.is_empty() {
        return Err(Error::new(
            code::BAD_VALUE,
            tf.pos,
            "'types' lists at least one problem type",
        ));
    }
    Ok(Catalog {
        module,
        module_pos: mt.pos,
        types,
    })
}

fn only(fields: &[Field<'_>], allowed: &[&str], place: &str) -> R<()> {
    for f in fields {
        if !allowed.contains(&f.key) {
            return Err(Error::new(
                code::UNKNOWN_KEY,
                f.pos,
                format!(
                    "'{}' is not allowed in {place}. Allowed: {}.",
                    f.key,
                    allowed.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

fn required<'n, 'a>(fields: &'n [Field<'a>], key: &str, pos: Pos, place: &str) -> R<&'n Field<'a>> {
    fields.iter().find(|f| f.key == key).ok_or_else(|| {
        Error::new(
            code::MISSING_KEY,
            pos,
            format!("'{key}' is required in {place}"),
        )
    })
}

fn text<'n, 'a>(f: &'n Field<'a>) -> R<&'n Text<'a>> {
    f.value.as_text().ok_or_else(|| {
        Error::new(
            code::BAD_VALUE,
            f.pos,
            format!(
                "'{}' takes a value on its own line, not a {}",
                f.key,
                f.value.kind()
            ),
        )
    })
}

/// An unquoted value: typed values (numbers, names, codes) are never quoted.
fn plain<'t>(t: &'t Text<'_>) -> Option<&'t str> {
    (!t.quoted).then_some(&*t.value)
}

/// Free text, unquoted or quoted, 1 to `max` bytes.
fn bounded(f: &Field<'_>, max: usize) -> R<String> {
    let t = text(f)?;
    if t.value.is_empty() || t.value.len() > max {
        return Err(bad(t, f.key, &format!("text of 1 to {max} bytes")));
    }
    Ok(t.value.to_string())
}

fn bad(t: &Text<'_>, key: &str, expected: &str) -> Error {
    let mut shown = if t.quoted {
        format!("\"{}\"", t.value)
    } else {
        t.value.to_string()
    };
    if shown.len() > 80 {
        let mut cut = 77;
        while !shown.is_char_boundary(cut) {
            cut -= 1;
        }
        shown.truncate(cut);
        shown.push_str("...");
    }
    Error::new(
        code::BAD_VALUE,
        t.pos,
        format!("'{key}: {shown}' is not valid: expected {expected}"),
    )
}

/// A Rust constant's name for a problem code: upper case, `-` as `_`.
pub fn const_name(code: &str) -> String {
    code.to_ascii_uppercase().replace('-', "_")
}

/// A Rust string literal: `"` and `\` escaped, printable ASCII as is, everything else as `\u{…}`.
fn literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            ' '..='~' => out.push(c),
            _ => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
        }
    }
    out.push('"');
    out
}

/// The Rust source a service's `build.rs` writes to `$OUT_DIR/problems.rs` (wiki ARCH-Problem-Catalog-Format,
/// "Generated Rust"). The same catalog always gives the same bytes.
pub fn generate(c: &Catalog) -> String {
    const T: &str = "arch_chassis::problem::ProblemType";
    const TABLE: &str = "arch_chassis::problem::ProblemTable";
    let mut out = String::new();
    out.push_str(&format!(
        "// Generated by arch-problems from {FILE_NAME} (problem catalog format 1, wiki ARCH-Problem-Catalog-Format). Do not edit.\n"
    ));
    for t in &c.types {
        out.push_str(&format!(
            "pub const {}: {T} = {T} {{\n    code: {},\n    status: {},\n    title: {},\n    description: {},\n}};\n",
            const_name(&t.code),
            literal(&t.code),
            t.status,
            literal(&t.title),
            literal(&t.description)
        ));
    }
    let names: Vec<String> = c.types.iter().map(|t| const_name(&t.code)).collect();
    out.push_str(&format!(
        "pub const PROBLEMS: {TABLE} = {TABLE} {{\n    module: {},\n    types: &[{}],\n}};\n",
        literal(&c.module),
        names.join(", ")
    ));
    out
}

/// For a `build.rs`: reads `problems.cxp` in `CARGO_MANIFEST_DIR`, writes `$OUT_DIR/problems.rs`, and tells Cargo
/// to rerun when the file changes. An error is printed as `path:line:column: code: message` and fails the build.
pub fn build() {
    let dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by Cargo"),
    );
    let out =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let path = dir.join(FILE_NAME);
    println!("cargo::rerun-if-changed={FILE_NAME}");
    let bytes =
        std::fs::read(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    match parse(&bytes) {
        Ok(c) => std::fs::write(out.join("problems.rs"), generate(&c))
            .unwrap_or_else(|e| panic!("cannot write problems.rs: {e}")),
        Err(e) => {
            println!("cargo::error={}:{e}", path.display());
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_escape_quotes_backslashes_and_non_ascii() {
        assert_eq!(literal("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(literal("caf\u{e9} \u{1F600}"), "\"caf\\u{e9} \\u{1f600}\"");
    }

    #[test]
    fn module_and_code_rules() {
        assert!(valid_module("foo") && valid_module("a1") && !valid_module("1a"));
        assert!(!valid_module("foo-bar") && !valid_module(&"a".repeat(33)));
        assert!(valid_code("foo-x") && !valid_code("foo-") && !valid_code("foo--x"));
        assert_eq!(const_name("foo-item-missing"), "FOO_ITEM_MISSING");
    }
}
