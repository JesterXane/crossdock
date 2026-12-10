//! The error-code registry, `crossdb/errors.txt`, and what is generated from it (DB 11, JAM-738).
//!
//! - [`parse`] reads the registry and rejects any line that breaks its rules.
//! - [`rust_table`], [`csharp_table`] and [`wiki_page`] produce the three generated files.
//! - [`check_history`] compares the registry with the one at a base commit: a name is never removed, renamed or
//!   reused, and its SQLSTATE and transient flag never change.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// A SQLSTATE class line: `class <CC> <ExceptionType> <title>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Class {
    pub id: String,
    pub exception: String,
    pub title: String,
    pub line: usize,
}

/// A code line: `<Name> <SQLSTATE> <transient> <since> <meaning>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    pub name: String,
    pub sqlstate: String,
    pub transient: bool,
    pub since: String,
    pub meaning: String,
    pub line: usize,
}

impl Code {
    /// The SQLSTATE class: its first two characters.
    pub fn class(&self) -> &str {
        &self.sqlstate[..2]
    }
}

/// A `retired <Name> <ticket>` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retired {
    pub name: String,
    pub ticket: String,
    pub line: usize,
}

/// The whole registry, in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registry {
    pub classes: Vec<Class>,
    pub codes: Vec<Code>,
    pub retired: Vec<Retired>,
}

impl Registry {
    /// The class line for `id`.
    pub fn class(&self, id: &str) -> Option<&Class> {
        self.classes.iter().find(|c| c.id == id)
    }
}

/// One problem in the registry, with its 1-based line (0 for whole-file problems).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub line: usize,
    pub message: String,
}

fn problem(line: usize, message: impl Into<String>) -> Problem {
    Problem {
        line,
        message: message.into(),
    }
}

fn is_pascal(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_alphanumeric())
}

fn is_sqlstate(s: &str) -> bool {
    s.len() == 5
        && s.bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

fn is_ticket(s: &str) -> bool {
    s.strip_prefix("JAM-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Splits off the first `n` space-separated fields; the rest of the line is the last field.
fn fields(line: &str, n: usize) -> Option<(Vec<&str>, &str)> {
    let mut out = Vec::with_capacity(n);
    let mut rest = line;
    for _ in 0..n {
        let (field, tail) = rest.split_once(' ')?;
        if field.is_empty() {
            return None;
        }
        out.push(field);
        rest = tail;
    }
    if rest.is_empty() || rest.starts_with(' ') || rest.ends_with(' ') {
        return None;
    }
    Some((out, rest))
}

/// Parses `errors.txt`. Returns every problem found, not only the first.
pub fn parse(text: &str) -> Result<Registry, Vec<Problem>> {
    let mut reg = Registry::default();
    let mut problems = Vec::new();
    let mut names: BTreeMap<String, usize> = BTreeMap::new();
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        let l = raw.strip_suffix('\r').unwrap_or(raw);
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l.contains('\t') || l.contains("  ") {
            problems.push(problem(line, "fields are separated by single spaces"));
            continue;
        }
        if let Some(rest) = l.strip_prefix("class ") {
            match fields(rest, 2) {
                Some((f, title)) => {
                    let (id, exception) = (f[0], f[1]);
                    if id.len() != 2 || !is_sqlstate(&format!("{id}000")) {
                        problems.push(problem(
                            line,
                            format!("class '{id}' must be two digits or capital letters"),
                        ));
                    } else if reg.class(id).is_some() {
                        problems.push(problem(line, format!("class {id} is declared twice")));
                    } else if !is_pascal(exception)
                        || !exception.starts_with("CrossDb")
                        || !exception.ends_with("Exception")
                    {
                        problems.push(problem(
                            line,
                            format!("exception type '{exception}' must be PascalCase, CrossDb...Exception"),
                        ));
                    } else {
                        reg.classes.push(Class {
                            id: id.to_string(),
                            exception: exception.to_string(),
                            title: title.to_string(),
                            line,
                        });
                    }
                }
                None => problems.push(problem(
                    line,
                    "expected `class <CC> <ExceptionType> <title>`",
                )),
            }
            continue;
        }
        if let Some(rest) = l.strip_prefix("retired ") {
            match rest.split_once(' ') {
                Some((name, ticket)) if is_pascal(name) && is_ticket(ticket) => {
                    if let Some(first) = names.insert(name.to_string(), line) {
                        problems.push(problem(
                            line,
                            format!("'{name}' already appears on line {first}"),
                        ));
                    }
                    reg.retired.push(Retired {
                        name: name.to_string(),
                        ticket: ticket.to_string(),
                        line,
                    });
                }
                _ => problems.push(problem(line, "expected `retired <Name> <JAM-N>`")),
            }
            continue;
        }
        let Some((f, meaning)) = fields(l, 4) else {
            problems.push(problem(
                line,
                "expected `<Name> <SQLSTATE> <transient> <since> <meaning>`",
            ));
            continue;
        };
        let (name, sqlstate, transient, since) = (f[0], f[1], f[2], f[3]);
        let mut ok = true;
        if !is_pascal(name) {
            problems.push(problem(
                line,
                format!("name '{name}' must be PascalCase ASCII letters and digits"),
            ));
            ok = false;
        }
        if !is_sqlstate(sqlstate) {
            problems.push(problem(
                line,
                format!("SQLSTATE '{sqlstate}' must be five digits or capital letters"),
            ));
            ok = false;
        } else if reg.class(&sqlstate[..2]).is_none() {
            problems.push(problem(
                line,
                format!(
                    "class {} has no `class` line above this code",
                    &sqlstate[..2]
                ),
            ));
            ok = false;
        }
        let transient = match transient {
            "yes" => true,
            "no" => false,
            other => {
                problems.push(problem(
                    line,
                    format!("transient must be yes or no, not '{other}'"),
                ));
                ok = false;
                false
            }
        };
        if !is_ticket(since) {
            problems.push(problem(
                line,
                format!("since '{since}' must be a Linear key such as JAM-738"),
            ));
            ok = false;
        }
        if !meaning.ends_with('.') {
            problems.push(problem(
                line,
                "the meaning must be one sentence ending with a full stop",
            ));
            ok = false;
        }
        if let Some(first) = names.insert(name.to_string(), line) {
            problems.push(problem(
                line,
                format!("'{name}' already appears on line {first}"),
            ));
            ok = false;
        }
        if ok {
            reg.codes.push(Code {
                name: name.to_string(),
                sqlstate: sqlstate.to_string(),
                transient,
                since: since.to_string(),
                meaning: meaning.to_string(),
                line,
            });
        }
    }
    if reg.codes.is_empty() && problems.is_empty() {
        problems.push(problem(0, "the registry has no codes"));
    }
    if problems.is_empty() {
        Ok(reg)
    } else {
        Err(problems)
    }
}

/// Compares `head` with the registry at the base commit. A name in the base must still be there (as a code or
/// retired); a retired name may not come back; a code's SQLSTATE and transient flag may not change.
pub fn check_history(base: &Registry, head: &Registry) -> Vec<String> {
    let mut problems = Vec::new();
    let head_codes: BTreeMap<&str, &Code> =
        head.codes.iter().map(|c| (c.name.as_str(), c)).collect();
    let head_retired: BTreeSet<&str> = head.retired.iter().map(|r| r.name.as_str()).collect();
    for old in &base.codes {
        match head_codes.get(old.name.as_str()) {
            Some(new) => {
                if new.sqlstate != old.sqlstate {
                    problems.push(format!(
                        "{} changed its SQLSTATE from {} to {}; add a new name instead",
                        old.name, old.sqlstate, new.sqlstate
                    ));
                }
                if new.transient != old.transient {
                    problems.push(format!("{} changed its transient flag; add a new name instead", old.name));
                }
            }
            None if head_retired.contains(old.name.as_str()) => {}
            None => problems.push(format!(
                "{} was removed or renamed; names are never removed: replace its line with `retired {} <JAM-N>`",
                old.name, old.name
            )),
        }
    }
    for old in &base.retired {
        if head_codes.contains_key(old.name.as_str()) {
            problems.push(format!("{} was retired and may not be reused", old.name));
        } else if !head_retired.contains(old.name.as_str()) {
            problems.push(format!(
                "the retired line for {} was removed; retired names stay listed",
                old.name
            ));
        }
    }
    problems
}

const HEADER: &str = "generated by crossdb-errgen from crossdb/errors.txt (DB 11, JAM-738). Do not edit by hand: change \
                      errors.txt and run `cargo run -p crossdb-errgen -- generate` from crossdb/.";

fn rust_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `crates/crossdb-diag/src/codes.rs`.
pub fn rust_table(reg: &Registry) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "//! Every CrossDB error code, {HEADER}");
    s.push_str("//!\n//! The wiki page CrossDB-Error-Codes lists the same codes.\n\n");
    s.push_str("/// A stable CrossDB error code. Its name is the Problem Details `code`; [`Code::sqlstate`] is its SQLSTATE.\n");
    s.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]\n#[non_exhaustive]\npub enum Code {\n");
    for c in &reg.codes {
        let _ = writeln!(
            s,
            "    /// {} ({}{}.)",
            c.meaning,
            c.sqlstate,
            if c.transient { ", transient" } else { "" }
        );
        let _ = writeln!(s, "    {},", c.name);
    }
    s.push_str("}\n\nimpl Code {\n    /// Every code, in registry order.\n    pub const ALL: &'static [Code] = &[\n");
    for c in &reg.codes {
        let _ = writeln!(s, "        Code::{},", c.name);
    }
    s.push_str("    ];\n\n");
    let table = |s: &mut String, doc: &str, f: &str, ty: &str, val: &dyn Fn(&Code) -> String| {
        let _ = writeln!(
            s,
            "    /// {doc}\n    pub const fn {f}(self) -> {ty} {{\n        match self {{"
        );
        for c in &reg.codes {
            let _ = writeln!(s, "            Code::{} => {},", c.name, val(c));
        }
        s.push_str("        }\n    }\n\n");
    };
    table(
        &mut s,
        "The stable name: the Problem Details `code`.",
        "name",
        "&'static str",
        &|c| rust_str(&c.name),
    );
    table(
        &mut s,
        "The five-character SQLSTATE.",
        "sqlstate",
        "&'static str",
        &|c| rust_str(&c.sqlstate),
    );
    table(
        &mut s,
        "Whether retrying the same work may succeed.",
        "transient",
        "bool",
        &|c| c.transient.to_string(),
    );
    table(
        &mut s,
        "One sentence saying what the code means.",
        "meaning",
        "&'static str",
        &|c| rust_str(&c.meaning),
    );
    s.push_str(
        "    /// The code with this name.\n    pub fn from_name(name: &str) -> Option<Code> {\n        \
         Code::ALL.iter().copied().find(|c| c.name() == name)\n    }\n}\n",
    );
    s
}

fn cs_str(s: &str) -> String {
    rust_str(s)
}

/// `src/Crossdock.Infrastructure/CrossDb/CrossDbCodes.g.cs`.
pub fn csharp_table(reg: &Registry) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "// <auto-generated>\n// Every CrossDB error code, {HEADER}\n// </auto-generated>"
    );
    s.push_str("#nullable enable\n\nnamespace Crossdock.Infrastructure.CrossDb;\n\n");
    s.push_str("/// <summary>Every CrossDB error code: its name (the Problem Details \"code\"), SQLSTATE, transient flag and meaning.</summary>\npublic static class CrossDbCodes\n{\n");
    for c in &reg.codes {
        let _ = writeln!(
            s,
            "    /// <summary>{} ({}{}.)</summary>",
            c.meaning,
            c.sqlstate,
            if c.transient { ", transient" } else { "" }
        );
        let _ = writeln!(s, "    public const string {0} = \"{0}\";", c.name);
    }
    s.push_str("\n    /// <summary>Every code by name, in registry order.</summary>\n    public static IReadOnlyDictionary<string, CrossDbCode> All { get; } = new Dictionary<string, CrossDbCode>(StringComparer.Ordinal)\n    {\n");
    for c in &reg.codes {
        let _ = writeln!(
            s,
            "        [{}] = new({}, {}, {}, {}),",
            c.name,
            cs_str(&c.name),
            cs_str(&c.sqlstate),
            c.transient,
            cs_str(&c.meaning)
        );
    }
    s.push_str("    };\n\n    /// <summary>The exception for a code's SQLSTATE class.</summary>\n    internal static CrossDbException ForClass(CrossDbCode code, string message, string? traceId, Exception? inner) => code.SqlState[..2] switch\n    {\n");
    for cl in &reg.classes {
        let _ = writeln!(
            s,
            "        {} => new {}(code, message, traceId, inner),",
            cs_str(&cl.id),
            cl.exception
        );
    }
    s.push_str("        _ => new CrossDbException(code, message, traceId, inner),\n    };\n}\n");
    for cl in &reg.classes {
        let _ = writeln!(
            s,
            "\n/// <summary>A CrossDB error in SQLSTATE class {} ({}).</summary>\npublic sealed class {}(CrossDbCode code, string message, string? traceId, Exception? inner)\n    : CrossDbException(code, message, traceId, inner);",
            cl.id, cl.title, cl.exception
        );
    }
    s
}

/// `docs/wiki/CrossDB-Error-Codes.md`.
pub fn wiki_page(reg: &Registry) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "<!-- {HEADER} -->\n");
    s.push_str("# CrossDB error codes\n\n");
    s.push_str(
        "Every error CrossDB raises carries a stable **name** and a five-character **SQLSTATE** (DB 11, JAM-738). The name \
         is the `code` in Crossdock's Problem Details responses and the `Code` of a .NET `CrossDbException`; the SQLSTATE's \
         first two characters are its class, which picks the .NET exception type. A name is never removed, renamed or \
         reused, and its SQLSTATE never changes.\n\n",
    );
    s.push_str(
        "SQLSTATE classes starting with 0-4 or A-H are the SQL standard's; 5-9 and I-Z are implementation-defined. The \
         values follow PostgreSQL's `src/backend/utils/errcodes.txt` where it has one, so PostgreSQL-aware clients read \
         them the same way. Codes whose subclass starts with `P` (for example `40P01`) are PostgreSQL-defined, not from \
         the standard. **Transient** means retrying the same work may succeed.\n\n",
    );
    s.push_str(
        "The source is `crossdb/errors.txt`; this page is generated from it by `crossdb-errgen`.\n",
    );
    for cl in &reg.classes {
        let codes: Vec<&Code> = reg.codes.iter().filter(|c| c.class() == cl.id).collect();
        if codes.is_empty() {
            continue;
        }
        let _ = writeln!(
            s,
            "\n## Class {}: {}\n\n.NET exception: `{}`.\n",
            cl.id, cl.title, cl.exception
        );
        s.push_str(
            "| Name | SQLSTATE | Transient | Since | Meaning |\n| -- | -- | -- | -- | -- |\n",
        );
        for c in codes {
            let _ = writeln!(
                s,
                "| `{}` | `{}` | {} | {} | {} |",
                c.name,
                c.sqlstate,
                if c.transient { "yes" } else { "no" },
                c.since,
                c.meaning.replace('|', "\\|")
            );
        }
    }
    if !reg.retired.is_empty() {
        s.push_str("\n## Retired names\n\nNever reused.\n\n| Name | Retired by |\n| -- | -- |\n");
        for r in &reg.retired {
            let _ = writeln!(s, "| `{}` | {} |", r.name, r.ticket);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "# c\nclass 23 CrossDbIntegrityException Integrity constraint violation\n\
                        UniqueViolation 23505 no JAM-738 A key is duplicated.\n\
                        class 40 CrossDbSerializationException Transaction rollback\n\
                        Deadlock 40P01 yes JAM-738 A deadlock victim.\n";

    fn reg(text: &str) -> Registry {
        parse(text).unwrap()
    }

    fn errors(text: &str) -> Vec<String> {
        parse(text)
            .unwrap_err()
            .into_iter()
            .map(|p| format!("{}: {}", p.line, p.message))
            .collect()
    }

    #[test]
    fn a_good_registry_parses() {
        let r = reg(GOOD);
        assert_eq!(r.classes.len(), 2);
        assert_eq!(r.codes[1].name, "Deadlock");
        assert!(r.codes[1].transient);
        assert_eq!(r.codes[1].class(), "40");
    }

    #[test]
    fn bad_lines_are_rejected_with_their_line() {
        assert!(
            errors("class 23 CrossDbIntegrityException T\nunique 23505 no JAM-1 M.\n")[0]
                .starts_with("2: name")
        );
        assert!(
            errors("class 23 CrossDbIntegrityException T\nA 2350 no JAM-1 M.\n")[0]
                .contains("SQLSTATE")
        );
        assert!(errors("A 23505 no JAM-1 M.\n")[0].contains("no `class` line"));
        assert!(
            errors("class 23 CrossDbIntegrityException T\nA 23505 maybe JAM-1 M.\n")[0]
                .contains("transient")
        );
        assert!(
            errors("class 23 CrossDbIntegrityException T\nA 23505 no X-1 M.\n")[0]
                .contains("since")
        );
        assert!(
            errors("class 23 CrossDbIntegrityException T\nA 23505 no JAM-1 M\n")[0]
                .contains("full stop")
        );
        assert!(
            errors("class 23 CrossDbIntegrityException T\nA  23505 no JAM-1 M.\n")[0]
                .contains("single spaces")
        );
        assert!(errors("class 23 Bad T\n")[0].contains("exception type"));
        assert!(errors("# only comments\n")[0].contains("no codes"));
    }

    #[test]
    fn a_name_appears_once_as_a_code_or_retired() {
        let e =
            errors("class 23 CrossDbIntegrityException T\nA 23505 no JAM-1 M.\nretired A JAM-2\n");
        assert!(e[0].contains("already appears on line 2"), "{e:?}");
    }

    #[test]
    fn history_allows_new_codes_and_retiring() {
        let base = reg(GOOD);
        let added = reg(&format!(
            "{GOOD}NotNullViolation 23502 no JAM-738 A null.\n"
        ));
        assert!(check_history(&base, &added).is_empty());
        let retired = reg(&GOOD.replace(
            "Deadlock 40P01 yes JAM-738 A deadlock victim.",
            "retired Deadlock JAM-9",
        ));
        assert!(check_history(&base, &retired).is_empty());
    }

    #[test]
    fn history_rejects_removing_renaming_reusing_and_changing() {
        let base = reg(GOOD);
        let renamed = reg(&GOOD.replace("Deadlock 40P01", "DeadlockDetected 40P01"));
        assert!(check_history(&base, &renamed)[0].contains("Deadlock was removed or renamed"));
        let moved = reg(&GOOD.replace("Deadlock 40P01", "Deadlock 40001"));
        assert!(check_history(&base, &moved)[0].contains("changed its SQLSTATE"));
        let flipped = reg(&GOOD.replace("Deadlock 40P01 yes", "Deadlock 40P01 no"));
        assert!(check_history(&base, &flipped)[0].contains("transient"));
        let retired = reg(&GOOD.replace(
            "Deadlock 40P01 yes JAM-738 A deadlock victim.",
            "retired Deadlock JAM-9",
        ));
        let reused = reg(GOOD);
        assert!(check_history(&retired, &reused)[0].contains("may not be reused"));
    }

    #[test]
    fn the_generated_tables_list_every_code() {
        let r = reg(GOOD);
        let rust = rust_table(&r);
        assert!(rust.contains("    Deadlock,\n"));
        assert!(rust.contains("Code::Deadlock => \"40P01\","));
        assert!(rust.contains("Code::Deadlock => true,"));
        let cs = csharp_table(&r);
        assert!(cs.contains("public const string UniqueViolation = \"UniqueViolation\";"));
        assert!(
            cs.contains("[Deadlock] = new(\"Deadlock\", \"40P01\", true, \"A deadlock victim.\"),")
        );
        assert!(cs.contains(
            "\"40\" => new CrossDbSerializationException(code, message, traceId, inner),"
        ));
        let wiki = wiki_page(&r);
        assert!(wiki.contains("## Class 40: Transaction rollback"));
        assert!(wiki.contains("| `Deadlock` | `40P01` | yes | JAM-738 | A deadlock victim. |"));
    }

    #[test]
    fn the_committed_registry_parses() {
        let text = include_str!("../../../errors.txt");
        let r = parse(text).unwrap_or_else(|p| panic!("{p:?}"));
        assert!(
            r.codes
                .iter()
                .any(|c| c.name == "PageChecksumMismatch" && c.sqlstate == "XX001")
        );
    }
}
