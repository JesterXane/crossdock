//! The `unsafe` gate (rule 15). A source scan, not a compiler pass: a small Rust lexer skips comments, strings
//! and character literals, then classifies each `unsafe` keyword by the tokens after it.
//!
//! | Form | Needs |
//! | -- | -- |
//! | `unsafe { ... }` | a `// SAFETY:` comment directly above |
//! | `unsafe impl` | a `// SAFETY:` comment directly above |
//! | `unsafe extern "C" { ... }` | a `// SAFETY:` comment directly above |
//! | `#[unsafe(no_mangle)]` and other unsafe attributes | a `// SAFETY:` comment directly above |
//! | `unsafe fn`, `unsafe extern "C" fn` | a `# Safety` section in its doc comment |
//! | `unsafe trait` | a `# Safety` section in its doc comment |
//! | anything else | fails as an unrecognized form |
//!
//! "Directly above" means the comment lines right above the line holding `unsafe`, with only attribute lines
//! (`#[...]`) allowed in between. A crate with no `unsafe` at all must declare `#![forbid(unsafe_code)]` in every
//! crate root, so the compiler keeps it that way.

use std::fs;
use std::path::{Path, PathBuf};

use crate::report::{Report, Rule};
use crate::toml::Value;
use crate::workspace::{Member, Workspace, normalize, relative};

/// The form of one `unsafe` use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsafeKind {
    Block,
    Impl,
    ExternBlock,
    Attribute,
    Fn,
    /// A function-pointer type, `unsafe fn(...)` or `unsafe extern "C" fn(...)`: a type, not an unsafe operation
    /// or declaration, so it needs no justification (DB 27's generated signature checks use it).
    FnPointer,
    Trait,
    /// Followed by a token the gate does not recognize.
    Unknown(String),
}

/// One `unsafe` keyword in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeUse {
    /// Relative to the workspace root, with `/`.
    pub file: String,
    pub line: usize,
    pub kind: UnsafeKind,
}

/// The scan of one member.
#[derive(Debug, Default)]
pub struct MemberScan {
    pub uses: Vec<UnsafeUse>,
    pub files: usize,
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Punct(char),
    Literal,
    Lifetime,
}

/// Lexes Rust source into tokens with their 1-based lines. Comments and the contents of string and character
/// literals are skipped, so text such as `"unsafe {"` or `// unsafe` is never mistaken for code.
fn lex(src: &str) -> Vec<(Tok, usize)> {
    let c: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let at = |i: usize| c.get(i).copied();
    while i < c.len() {
        let ch = c[i];
        if ch == '\n' {
            line += 1;
            i += 1;
        } else if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && at(i + 1) == Some('/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && at(i + 1) == Some('*') {
            // Block comments nest in Rust.
            let mut depth = 0;
            while i < c.len() {
                if c[i] == '/' && at(i + 1) == Some('*') {
                    depth += 1;
                    i += 2;
                } else if c[i] == '*' && at(i + 1) == Some('/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if c[i] == '\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
        } else if ch == '"' {
            let start_line = line;
            i = skip_quoted(&c, i + 1, &mut line);
            out.push((Tok::Literal, start_line));
        } else if ch == '\'' {
            // A character literal ('a', '\n', '\u{1F600}') or a lifetime / label ('a, 'static).
            let start_line = line;
            if at(i + 1) == Some('\\') {
                // Skip the quote, the backslash and the escaped character, then up to the closing quote.
                i += 3;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
                out.push((Tok::Literal, start_line));
            } else if at(i + 2) == Some('\'') {
                i += 3;
                out.push((Tok::Literal, start_line));
            } else {
                i += 1;
                while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                out.push((Tok::Lifetime, start_line));
            }
        } else if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let word: String = c[start..i].iter().collect();
            let start_line = line;
            match (word.as_str(), at(i)) {
                // Raw strings r"..", r#".."#, br"..", cr"..".
                ("r" | "br" | "cr", Some('"' | '#')) => {
                    let mut hashes = 0;
                    let mut j = i;
                    while at(j) == Some('#') {
                        hashes += 1;
                        j += 1;
                    }
                    if at(j) == Some('"') {
                        i = skip_raw(&c, j + 1, hashes, &mut line);
                        out.push((Tok::Literal, start_line));
                    } else if word == "r" && hashes == 1 {
                        // A raw identifier, r#name: never a keyword.
                        let s = j;
                        let mut k = j;
                        while k < c.len() && (c[k].is_alphanumeric() || c[k] == '_') {
                            k += 1;
                        }
                        let raw: String = c[s..k].iter().collect();
                        i = k;
                        out.push((Tok::Ident(format!("r#{raw}")), start_line));
                    } else {
                        out.push((Tok::Ident(word), start_line));
                    }
                }
                // Byte and C strings b"..", c"..", and byte characters b'x'.
                ("b" | "c", Some('"')) => {
                    i = skip_quoted(&c, i + 1, &mut line);
                    out.push((Tok::Literal, start_line));
                }
                ("b", Some('\'')) => {
                    i += 1;
                    if at(i) == Some('\\') {
                        i += 1;
                    }
                    i += 1;
                    while i < c.len() && c[i] != '\'' {
                        i += 1;
                    }
                    i += 1;
                    out.push((Tok::Literal, start_line));
                }
                _ => out.push((Tok::Ident(word), start_line)),
            }
        } else if ch.is_ascii_digit() {
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            out.push((Tok::Literal, line));
        } else {
            out.push((Tok::Punct(ch), line));
            i += 1;
        }
    }
    out
}

/// Skips a quoted string body after its opening `"`, honoring escapes. Returns the index after the closing quote.
fn skip_quoted(c: &[char], mut i: usize, line: &mut usize) -> usize {
    while i < c.len() {
        match c[i] {
            '\\' => {
                if c.get(i + 1) == Some(&'\n') {
                    *line += 1;
                }
                i += 2;
            }
            '"' => return i + 1,
            '\n' => {
                *line += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    i
}

/// Skips a raw string body after its opening `"`, up to `"` followed by `hashes` `#`s.
fn skip_raw(c: &[char], mut i: usize, hashes: usize, line: &mut usize) -> usize {
    while i < c.len() {
        if c[i] == '"' && (1..=hashes).all(|k| c.get(i + k) == Some(&'#')) {
            return i + 1 + hashes;
        }
        if c[i] == '\n' {
            *line += 1;
        }
        i += 1;
    }
    i
}

/// Finds and classifies every `unsafe` keyword.
pub fn find_unsafe(src: &str) -> Vec<(usize, UnsafeKind)> {
    let toks = lex(src);
    let mut out = Vec::new();
    for (idx, (tok, line)) in toks.iter().enumerate() {
        if *tok != Tok::Ident("unsafe".into()) {
            continue;
        }
        let next = |k: usize| toks.get(idx + k).map(|(t, _)| t);
        let ident = |k: usize, s: &str| next(k) == Some(&Tok::Ident(s.into()));
        let kind = if next(1) == Some(&Tok::Punct('{')) {
            UnsafeKind::Block
        } else if ident(1, "impl") {
            UnsafeKind::Impl
        } else if ident(1, "fn") {
            // A declaration names the function; a function-pointer type goes straight to its parameters.
            if next(2) == Some(&Tok::Punct('(')) {
                UnsafeKind::FnPointer
            } else {
                UnsafeKind::Fn
            }
        } else if ident(1, "trait") || (ident(1, "auto") && ident(2, "trait")) {
            UnsafeKind::Trait
        } else if ident(1, "extern") {
            // `unsafe extern "C" {`, `unsafe extern {`, `unsafe extern "C" fn`, `unsafe extern fn`.
            let after = if next(2) == Some(&Tok::Literal) { 3 } else { 2 };
            if next(after) == Some(&Tok::Punct('{')) {
                UnsafeKind::ExternBlock
            } else if ident(after, "fn") {
                if next(after + 1) == Some(&Tok::Punct('(')) {
                    UnsafeKind::FnPointer
                } else {
                    UnsafeKind::Fn
                }
            } else {
                UnsafeKind::Unknown(describe(next(after)))
            }
        } else if next(1) == Some(&Tok::Punct('('))
            && idx >= 1
            && toks[idx - 1].0 == Tok::Punct('[')
        {
            UnsafeKind::Attribute
        } else {
            UnsafeKind::Unknown(describe(next(1)))
        };
        out.push((*line, kind));
    }
    out
}

fn describe(tok: Option<&Tok>) -> String {
    match tok {
        Some(Tok::Ident(s)) => s.clone(),
        Some(Tok::Punct(c)) => c.to_string(),
        Some(Tok::Literal) => "a literal".into(),
        Some(Tok::Lifetime) => "a lifetime".into(),
        None => "the end of the file".into(),
    }
}

/// The comment lines directly above `line` (1-based), nearest first, skipping attribute lines.
fn comments_above(lines: &[&str], line: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = line.saturating_sub(1);
    while i >= 1 {
        let t = lines[i - 1].trim();
        if t.starts_with("#[") || t.starts_with("#![") {
            // An attribute between the comment and the item.
        } else if t.starts_with("//") {
            out.push(t.to_string());
        } else {
            break;
        }
        i -= 1;
    }
    out
}

/// Whether the source declares `#![forbid(unsafe_code)]` (as a crate-level attribute, in code, not in a comment).
pub fn forbids_unsafe(src: &str) -> bool {
    let toks = lex(src);
    toks.windows(5).enumerate().any(|(idx, w)| {
        w[0].0 == Tok::Punct('#')
            && w[1].0 == Tok::Punct('!')
            && w[2].0 == Tok::Punct('[')
            && w[3].0 == Tok::Ident("forbid".into())
            && w[4].0 == Tok::Punct('(')
            && toks[idx + 5..]
                .iter()
                .take_while(|(t, _)| *t != Tok::Punct(')'))
                .any(|(t, _)| *t == Tok::Ident("unsafe_code".into()))
    })
}

/// Checks one file's `unsafe` uses. Returns them, and adds a finding for each one without its justification.
pub fn check_source(file: &str, src: &str, report: &mut Report) -> Vec<UnsafeUse> {
    let lines: Vec<&str> = src.lines().collect();
    let mut uses = Vec::new();
    for (line, kind) in find_unsafe(src) {
        let above = comments_above(&lines, line);
        let problem = match &kind {
            UnsafeKind::Block
            | UnsafeKind::Impl
            | UnsafeKind::ExternBlock
            | UnsafeKind::Attribute => {
                if above.iter().any(|c| c.starts_with("// SAFETY:")) {
                    None
                } else {
                    let what = match kind {
                        UnsafeKind::Block => "an `unsafe` block",
                        UnsafeKind::Impl => "an `unsafe impl`",
                        UnsafeKind::ExternBlock => "an `unsafe extern` block",
                        _ => "an `unsafe(...)` attribute",
                    };
                    Some(format!(
                        "{what} has no `// SAFETY:` comment directly above it. Rule 15: every `unsafe` use explains, in a `// SAFETY:` comment on the line(s) right above, why it is sound."
                    ))
                }
            }
            UnsafeKind::Fn | UnsafeKind::Trait => {
                if above.iter().any(|c| c.starts_with("/// # Safety")) {
                    None
                } else {
                    let what = if kind == UnsafeKind::Fn {
                        "an `unsafe fn`"
                    } else {
                        "an `unsafe trait`"
                    };
                    Some(format!(
                        "{what} has no `# Safety` section in its doc comment. Rule 15: document what a caller (or implementer) must guarantee, under `/// # Safety`."
                    ))
                }
            }
            UnsafeKind::FnPointer => None,
            UnsafeKind::Unknown(next) => Some(format!(
                "`unsafe` is followed by `{next}`, a form crossdb-policy does not recognize. It checks blocks, impls, extern blocks, attributes, fns and traits; extend crossdb-policy (tools/crossdb-policy/src/safety.rs) before using this form."
            )),
        };
        if let Some(problem) = problem {
            report.add(Rule::Safety, file, Some(line), problem);
        }
        uses.push(UnsafeUse {
            file: file.to_string(),
            line,
            kind,
        });
    }
    uses
}

/// Every `.rs` file under `dir`, outside `target/` and hidden folders, sorted.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "target" && !name.starts_with('.') {
                rust_files(&path, out);
            }
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
}

/// The member's crate roots: the files rustc compiles as a crate (Cargo's target auto-discovery, plus explicit
/// `path`s in `[lib]`, `[[bin]]`, `[[test]]`, `[[bench]]` and `[[example]]`;
/// <https://doc.rust-lang.org/cargo/reference/cargo-targets.html>).
fn crate_roots(member: &Member) -> Vec<PathBuf> {
    let d = &member.dir;
    let mut roots = Vec::new();
    for file in ["src/lib.rs", "src/main.rs", "build.rs"] {
        if d.join(file).is_file() {
            roots.push(normalize(&d.join(file)));
        }
    }
    for folder in ["src/bin", "tests", "benches", "examples"] {
        let Ok(entries) = fs::read_dir(d.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|e| e == "rs") {
                roots.push(normalize(&path));
            } else if path.is_dir() && path.join("main.rs").is_file() {
                roots.push(normalize(&path.join("main.rs")));
            }
        }
    }
    let mut explicit = |v: &Value| {
        if let Some(p) = v
            .as_table()
            .and_then(|t| t.get("path"))
            .and_then(|e| e.value.as_str())
        {
            roots.push(normalize(&d.join(p)));
        }
    };
    if let Some(lib) = member.manifest.get("lib") {
        explicit(&lib.value);
    }
    for kind in ["bin", "test", "bench", "example"] {
        if let Some(items) = member.manifest.get(kind).and_then(|e| e.value.as_array()) {
            items.iter().for_each(&mut explicit);
        }
    }
    if let Some(build) = toml_lookup_str(member, &["package", "build"]) {
        roots.push(normalize(&d.join(build)));
    }
    roots.sort();
    roots.dedup();
    roots
}

fn toml_lookup_str(member: &Member, path: &[&str]) -> Option<String> {
    crate::toml::lookup(&member.manifest, path)
        .and_then(|e| e.value.as_str())
        .map(str::to_string)
}

/// Scans one member's sources.
pub fn scan_member(ws: &Workspace, member: &Member, report: &mut Report) -> MemberScan {
    let mut files = Vec::new();
    rust_files(&member.dir, &mut files);
    let mut scan = MemberScan {
        files: files.len(),
        ..MemberScan::default()
    };
    for path in &files {
        let rel = relative(&ws.root, path);
        match fs::read_to_string(path) {
            Ok(src) => scan.uses.extend(check_source(&rel, &src, report)),
            Err(e) => report.add(Rule::Manifest, rel, None, format!("cannot be read: {e}")),
        }
    }
    scan
}

pub fn check(ws: &Workspace, report: &mut Report) {
    for member in &ws.members {
        let scan = scan_member(ws, member, report);
        report.source_files += scan.files;
        if !scan.uses.is_empty() {
            continue;
        }
        for root in crate_roots(member) {
            let rel = relative(&ws.root, &root);
            let src = fs::read_to_string(&root).unwrap_or_default();
            if !forbids_unsafe(&src) {
                report.add(
                    Rule::Safety,
                    rel,
                    Some(1),
                    format!(
                        "{} has no `unsafe` code, so each crate root must declare #![forbid(unsafe_code)] (rule 15). Remove it only together with the first justified `unsafe` use.",
                        member.name
                    ),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<(usize, UnsafeKind)> {
        find_unsafe(src)
    }

    #[test]
    fn classifies_every_form() {
        let src = r##"
fn a() { unsafe { x() } }
unsafe impl Send for T {}
unsafe extern "C" { fn f(); }
unsafe extern { fn g(); }
pub unsafe fn h() {}
pub unsafe extern "C" fn i() {}
unsafe trait U {}
#[unsafe(no_mangle)]
fn j() {}
unsafe static S: i32 = 0;
const _: unsafe extern "C" fn(u32) -> i32 = f;
type P = unsafe fn();
"##;
        assert_eq!(
            kinds(src),
            vec![
                (2, UnsafeKind::Block),
                (3, UnsafeKind::Impl),
                (4, UnsafeKind::ExternBlock),
                (5, UnsafeKind::ExternBlock),
                (6, UnsafeKind::Fn),
                (7, UnsafeKind::Fn),
                (8, UnsafeKind::Trait),
                (9, UnsafeKind::Attribute),
                (11, UnsafeKind::Unknown("static".into())),
                (12, UnsafeKind::FnPointer),
                (13, UnsafeKind::FnPointer),
            ]
        );
    }

    #[test]
    fn ignores_comments_strings_chars_and_lookalikes() {
        let src = r###"
// unsafe { }
/* unsafe { /* nested unsafe */ } */
/// unsafe fn in a doc comment
const A: &str = "unsafe { }";
const B: &str = r#"unsafe { "# ;
const C: &[u8] = b"unsafe";
const D: char = '"'; const E: char = '\'';
fn f<'a>(x: &'a str) -> &'a str { x }
#![forbid(unsafe_code)]
let r#unsafe = 1;
let unsafe_ish = 2;
"###;
        assert!(kinds(src).is_empty(), "{:?}", kinds(src));
    }

    #[test]
    fn counts_lines_through_multiline_literals_and_comments() {
        let src = "/*\n\n*/\nconst S: &str = \"a\nb\";\nconst R: &str = r#\"\n\"#;\nunsafe impl X for Y {}\n";
        assert_eq!(kinds(src), vec![(8, UnsafeKind::Impl)]);
    }

    #[test]
    fn accepts_justified_uses() {
        let src = r#"
fn a() {
    // SAFETY: the pointer is valid for reads (checked above).
    // More detail on a second line.
    let v = unsafe { *p };
}
// SAFETY: T owns no thread-bound state.
#[allow(dead_code)]
unsafe impl Send for T {}
/// Does a thing.
///
/// # Safety
///
/// `p` must be valid.
#[inline]
pub unsafe fn h(p: *const u8) {}
// SAFETY: the symbol name is unique in the binary.
#[unsafe(no_mangle)]
pub extern "C" fn j() {}
"#;
        let mut r = Report::default();
        let uses = check_source("x.rs", src, &mut r);
        assert_eq!(uses.len(), 4);
        assert!(r.is_clean(), "{:?}", r.findings);
    }

    #[test]
    fn rejects_unjustified_uses_with_clear_messages() {
        let src = r#"
fn a() {
    // the pointer is valid
    let v = unsafe { *p };

    // SAFETY: a blank line separates this comment from the block.

    unsafe { q() }
}
/// No safety section.
pub unsafe fn h() {}
unsafe trait U {}
unsafe extern "C" { fn f(); }
"#;
        let mut r = Report::default();
        check_source("crates/x/src/lib.rs", src, &mut r);
        let got: Vec<(usize, &str)> = r
            .findings
            .iter()
            .map(|f| (f.line.unwrap(), f.message.split(" has ").next().unwrap()))
            .collect();
        assert_eq!(
            got,
            vec![
                (4, "an `unsafe` block"),
                (8, "an `unsafe` block"),
                (11, "an `unsafe fn`"),
                (12, "an `unsafe trait`"),
                (13, "an `unsafe extern` block"),
            ]
        );
        assert!(r.findings[0].message.contains("`// SAFETY:` comment"));
        assert!(r.findings[2].message.contains("`# Safety`"));
        assert_eq!(r.findings[0].file, "crates/x/src/lib.rs");
    }

    #[test]
    fn unknown_forms_fail() {
        let mut r = Report::default();
        check_source("x.rs", "unsafe static S: i32 = 0;\n", &mut r);
        assert_eq!(r.findings.len(), 1);
        assert!(r.findings[0].message.contains("followed by `static`"));
    }

    #[test]
    fn detects_forbid_unsafe_code() {
        assert!(forbids_unsafe("//! Doc.\n#![forbid(unsafe_code)]\n"));
        assert!(forbids_unsafe("#![forbid(missing_docs, unsafe_code)]\n"));
        assert!(!forbids_unsafe("// #![forbid(unsafe_code)]\n"));
        assert!(!forbids_unsafe("#![deny(unsafe_code)]\n"));
        assert!(!forbids_unsafe(
            "#![forbid(missing_docs)] fn f() { unsafe_code(); }\n"
        ));
    }
}
