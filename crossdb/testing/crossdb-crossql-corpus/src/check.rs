//! The corpus checks (wiki: CrossDB-CrossQL-Corpus-Format, "Checks"): [`structure`] for `check-corpus`, and
//! [`against_grammar`] for `check-grammar`.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::analysis::Analysis;
use crate::catalogue::{Catalogue, Stage};
use crate::corpus::{self, Case, Expect, File, Item};
use crate::lex::Lexer;
use crate::recognize::recognize;
use crate::script;

/// The corpus families, in the order of the format page's table.
pub const FAMILIES: [&str; 17] = [
    "lexical",
    "query",
    "expr",
    "dml",
    "ddl",
    "txn",
    "plan",
    "pipe",
    "match",
    "gql",
    "pgq",
    "document",
    "hierarchy",
    "result",
    "dialect",
    "error",
    "fixture",
];

/// The golden directory, relative to the workspace root.
pub const GOLDEN: &str = "testing/crossdb-crossql-corpus/golden/crossql-corpus/v1";

/// Version 2's families (DB 27, JAM-754): the C ABI's conformance cases.
pub const FAMILIES_V2: [&str; 1] = ["abi"];

/// Version 2's golden directory, relative to the workspace root.
pub const GOLDEN_V2: &str = "testing/crossdb-crossql-corpus/golden/crossql-corpus/v2";

/// One corpus file, read.
pub struct Loaded {
    pub name: String,
    pub file: File,
}

/// The family of a file name `<family>-<nn>.cqc`.
pub fn family(name: &str) -> Option<&'static str> {
    family_in(name, &FAMILIES)
}

/// The family of a file name `<family>-<nn>.cqc`, from `families`.
pub fn family_in(name: &str, families: &[&'static str]) -> Option<&'static str> {
    let stem = name.strip_suffix(".cqc")?;
    let (fam, nn) = stem.rsplit_once('-')?;
    let ok = nn.len() == 2 && nn.bytes().all(|b| b.is_ascii_digit()) && nn != "00";
    families.iter().copied().find(|f| *f == fam).filter(|_| ok)
}

/// Reads every `.cqc` file of `dir`, in name order. Problems go to `problems`; files that don't read are left out.
/// In version 1's and version 2's golden directories, the cases and setups on their withdrawn lists are checked and
/// left out ([`crate::withdrawn`]).
pub fn load(dir: &Path, problems: &mut Vec<String>) -> Vec<Loaded> {
    let mut names: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(e) => {
            problems.push(format!("{}: {e}", dir.display()));
            return Vec::new();
        }
    };
    names.sort();
    let mut out = Vec::new();
    for path in names {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !name.ends_with(".cqc") {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                problems.push(format!("{name}: {e}"));
                continue;
            }
        };
        match corpus::read(&bytes) {
            Ok(file) => {
                if corpus::write(&file) != bytes {
                    problems.push(format!("{name}: doesn't write back to the same bytes"));
                }
                out.push(Loaded { name, file });
            }
            Err(e) => problems.push(format!("{name}: {e}")),
        }
    }
    if dir.ends_with(GOLDEN) {
        crate::withdrawn::apply(&mut out, problems);
    }
    if dir.ends_with(GOLDEN_V2) {
        crate::withdrawn::apply_v2(&mut out, problems);
    }
    out
}

/// `check-corpus`: names, families, ids, references, spec anchors and error codes.
pub fn structure(files: &[Loaded], wiki: &Path, catalogue: &Catalogue, problems: &mut Vec<String>) {
    structure_of(1, files, wiki, catalogue, problems);
}

/// `check-corpus` on version 2's directory: the same checks, with version 2's families, and DB 11 code names
/// checked against the registry (`crossdb/errors.txt`, through `crossdb-diag`).
pub fn structure_v2(
    files: &[Loaded],
    wiki: &Path,
    catalogue: &Catalogue,
    problems: &mut Vec<String>,
) {
    structure_of(2, files, wiki, catalogue, problems);
}

fn structure_of(
    version: u8,
    files: &[Loaded],
    wiki: &Path,
    catalogue: &Catalogue,
    problems: &mut Vec<String>,
) {
    let all_families: &[&'static str] = if version >= 2 {
        &FAMILIES_V2
    } else {
        &FAMILIES
    };
    let mut families = BTreeSet::new();
    for f in files {
        if f.file.version != version {
            problems.push(format!(
                "{}: is crossql-corpus {}, but this is version {version}'s directory",
                f.name, f.file.version
            ));
        }
        match family_in(&f.name, all_families) {
            Some(fam) => {
                families.insert(fam);
            }
            None => problems.push(format!(
                "{}: not <family>-<nn>.cqc with a known family",
                f.name
            )),
        }
    }
    for fam in all_families {
        if !families.contains(fam) {
            problems.push(format!("family {fam} has no file"));
        }
    }
    let mut anchors: BTreeMap<String, Option<BTreeSet<String>>> = BTreeMap::new();
    // `given` resolves against every setup of the corpus, wherever it is.
    let all_setups: BTreeSet<&str> = files
        .iter()
        .flat_map(|f| &f.file.items)
        .filter_map(|i| match i {
            Item::Setup(s) => Some(s.id.as_str()),
            _ => None,
        })
        .collect();
    // `equiv` resolves against every case of the corpus, wherever it is, with whether it expects valid: a case that
    // names a withdrawn case's id names its replacement, which is in a later file (decision 25ap).
    let all_cases: BTreeMap<&str, bool> = files
        .iter()
        .flat_map(|f| &f.file.items)
        .filter_map(|i| match i {
            Item::Case(c) => Some((c.id.as_str(), matches!(c.expect, Expect::Valid))),
            _ => None,
        })
        .collect();
    // Every id seen so far: setups, and cases with whether they expect valid.
    let mut setups = BTreeSet::new();
    let mut cases: BTreeMap<String, bool> = BTreeMap::new();
    for f in files {
        for item in &f.file.items {
            let at = |line: usize| format!("{}:{line}", f.name);
            match item {
                Item::Setup(s) => {
                    if setups.contains(&s.id) || cases.contains_key(&s.id) {
                        problems.push(format!("{}: duplicate id {}", at(s.line), s.id));
                    }
                    setups.insert(s.id.clone());
                }
                Item::Case(c) => {
                    if setups.contains(&c.id) || cases.contains_key(&c.id) {
                        problems.push(format!("{}: duplicate id {}", at(c.line), c.id));
                    }
                    for g in &c.given {
                        if !all_setups.contains(g.as_str()) {
                            problems.push(format!("{}: given {g} names no setup", at(c.line)));
                        }
                    }
                    let valid = matches!(c.expect, Expect::Valid);
                    if let Some(e) = &c.equiv {
                        match all_cases.get(e.as_str()) {
                            None => {
                                problems.push(format!("{}: equiv {e} names no case", at(c.line)))
                            }
                            Some(_) if *e == c.id => problems
                                .push(format!("{}: equiv names the case itself", at(c.line))),
                            Some(false) => problems
                                .push(format!("{}: equiv {e} is not expect valid", at(c.line))),
                            Some(true) if !valid => problems.push(format!(
                                "{}: a case with equiv must be expect valid",
                                at(c.line)
                            )),
                            Some(true) => {}
                        }
                    }
                    cases.insert(c.id.clone(), valid);
                    for (page, anchor) in &c.specs {
                        let set = anchors.entry(page.clone()).or_insert_with(|| {
                            std::fs::read_to_string(wiki.join(format!("{page}.md")))
                                .ok()
                                .map(|t| crate::anchors::anchors(&t))
                        });
                        match set {
                            None => problems.push(format!("{}: no wiki page {page}", at(c.line))),
                            Some(set) if !set.contains(anchor) => problems
                                .push(format!("{}: {page} has no heading #{anchor}", at(c.line))),
                            Some(_) => {}
                        }
                    }
                    let error = match &c.expect {
                        Expect::Error { sqlstate, code, .. }
                        | Expect::Unspanned { sqlstate, code } => Some((sqlstate, code)),
                        Expect::Valid => None,
                    };
                    if let Some((sqlstate, code)) = error
                        && !corpus::is_code(code)
                    {
                        match crossdb_diag::codes::Code::from_name(code) {
                            None => problems.push(format!(
                                "{}: {code} is not a code in crossdb/errors.txt",
                                at(c.line)
                            )),
                            Some(k) if k.sqlstate() != sqlstate => problems.push(format!(
                                "{}: {code} has SQLSTATE {} in crossdb/errors.txt, not {sqlstate}",
                                at(c.line),
                                k.sqlstate()
                            )),
                            Some(_) => {}
                        }
                    } else if let Some((sqlstate, code)) = error {
                        match catalogue.get(code) {
                            None => problems.push(format!(
                                "{}: {code} is not in the error catalogue",
                                at(c.line)
                            )),
                            Some(e) if &e.sqlstate != sqlstate => problems.push(format!(
                                "{}: {code} has SQLSTATE {} in the catalogue, not {sqlstate}",
                                at(c.line),
                                e.sqlstate
                            )),
                            Some(_) => {}
                        }
                    }
                }
                Item::Blank | Item::Comment(_) => {}
            }
        }
    }
}

/// How the grammar run went.
#[derive(Debug, Default)]
pub struct Run {
    pub checked: usize,
    /// Cases this check has nothing to say about: version 2 cases whose error isn't a CrossQL error, and, for the
    /// binder and lowering, cases an earlier stage rejects.
    pub skipped: usize,
}

/// `check-grammar`: runs every setup and case through the lexer and the recognizer.
pub fn against_grammar(
    files: &[Loaded],
    lexer: &Lexer<'_>,
    a: &Analysis,
    catalogue: &Catalogue,
    problems: &mut Vec<String>,
) -> Run {
    let mut run = Run::default();
    for f in files {
        for item in &f.file.items {
            match item {
                Item::Setup(s) => {
                    run.checked += 1;
                    if let Err(m) = accept(lexer, a, &s.statements) {
                        problems.push(format!("{}:{}: setup {}: {m}", f.name, s.line, s.id));
                    }
                }
                Item::Case(c) => match case(lexer, a, catalogue, c) {
                    Outcome::Checked(Ok(())) => run.checked += 1,
                    Outcome::Checked(Err(m)) => {
                        run.checked += 1;
                        problems.push(format!("{}:{}: case {}: {m}", f.name, c.line, c.id));
                    }
                    Outcome::Skipped => run.skipped += 1,
                },
                Item::Blank | Item::Comment(_) => {}
            }
        }
    }
    run
}

enum Outcome {
    Checked(Result<(), String>),
    Skipped,
}

fn accept(lexer: &Lexer<'_>, a: &Analysis, text: &str) -> Result<(), String> {
    let toks = script::lex(lexer, a, text)
        .map_err(|e| format!("lex error at {}:{}: {}", e.line, e.column, e.message))?;
    recognize(a, &toks, None).map_err(|e| {
        let t = &toks[e.token];
        format!("syntax error at {}:{}: {}", t.line, t.column, e.message)
    })
}

fn case(lexer: &Lexer<'_>, a: &Analysis, catalogue: &Catalogue, c: &Case) -> Outcome {
    if let Err(m) = script::live_dialect(c.dialect()) {
        return Outcome::Checked(Err(m));
    }
    let (code, start) = match &c.expect {
        Expect::Valid => return Outcome::Checked(accept(lexer, a, &c.query)),
        Expect::Error { code, span, .. } => (code, span.start),
        // Version 2 only: not a CrossQL error, so the grammar has nothing to say.
        Expect::Unspanned { .. } => return Outcome::Skipped,
    };
    // The catalogue check (check-corpus) reports unknown codes.
    let Some(entry) = catalogue.get(code) else {
        return Outcome::Checked(Ok(()));
    };
    let lexed = script::lex(lexer, a, &c.query);
    Outcome::Checked(match entry.stage {
        Stage::Lex => match lexed {
            Ok(_) => Err(format!("{code} is a lex error, but the query lexes")),
            Err(e) if (e.line, e.column) != start => Err(format!(
                "the lexer stops at {}:{}, not at the span's start {}:{} ({})",
                e.line, e.column, start.0, start.1, e.message
            )),
            Err(_) => Ok(()),
        },
        Stage::Parse => match lexed {
            Err(e) => Err(format!(
                "{code} is a parse error, but lexing fails at {}:{}: {}",
                e.line, e.column, e.message
            )),
            Ok(toks) => match recognize(a, &toks, None) {
                Ok(()) => Err(format!(
                    "{code} is a parse error, but the grammar accepts the query"
                )),
                Err(e) => {
                    let t = &toks[e.token];
                    if (t.line, t.column) == start {
                        Ok(())
                    } else {
                        Err(format!(
                            "the recognizer stops at {}:{}, not at the span's start {}:{} ({})",
                            t.line, t.column, start.0, start.1, e.message
                        ))
                    }
                }
            },
        },
        Stage::Retired => Err(format!("{code} is retired: no live case expects it")),
        // Later stages need a query the grammar accepts.
        Stage::Bind | Stage::Lower | Stage::Plan | Stage::Run => accept(lexer, a, &c.query)
            .map_err(|m| {
                format!(
                    "{code} is a {} error, so the grammar must accept the query: {m}",
                    entry.stage.name()
                )
            }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_name_a_family_and_a_number() {
        assert_eq!(family("pipe-01.cqc"), Some("pipe"));
        assert_eq!(family("pipe-00.cqc"), None);
        assert_eq!(family("pipe-1.cqc"), None);
        assert_eq!(family("pipes-01.cqc"), None);
        assert_eq!(family("pipe-01.txt"), None);
    }
}
