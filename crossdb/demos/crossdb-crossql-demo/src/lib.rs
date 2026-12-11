//! The DB 167 (JAM-894) visual demo. It runs the three CrossQL gates CI runs, on copies in memory of the grammar,
//! the error catalogue, the conformance corpus and the reference page, so it never changes the checkout:
//!
//! 1. [`Inputs::pass`]: the grammar passes `check-grammar` (LL(1) apart from its listed exceptions, reserved words,
//!    every corpus query through the recognizer), the corpus passes `check-corpus`, and the reference page's
//!    generated regions match the grammar files. [`Inputs::families`] counts the cases per construct family.
//! 2. Three breakages, each caught by one gate:
//!    - [`Inputs::conflict`]: PostgreSQL's `DISTINCT ON (...)` added as a second `DISTINCT` branch of
//!      `SetQuantifier` is an LL(1) conflict;
//!    - [`Inputs::wrong_code`]: the reject case `error-syn-unexpected-token` given the lex code CQ-LEX-0001 instead
//!      of the parse code CQ-SYN-0001 (both SQLSTATE 42601, so only the grammar run can tell);
//!    - [`Inputs::out_of_sync`]: a changed message in the error catalogue, with the page not regenerated.
//! 3. [`Inputs::unchanged`]: the files on disk are byte for byte what they were before the demo.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crossdb_crossql_corpus::catalogue::{self, Catalogue};
use crossdb_crossql_corpus::check::{self, Loaded};
use crossdb_crossql_corpus::corpus::{Expect, Item};
use crossdb_crossql_corpus::gates::{self, GrammarReport};

/// The grammar edit of breakage 1: the line as committed, and as edited.
pub const CONFLICT: (&str, &str) = (
    "SetQuantifier ::= 'ALL' | 'DISTINCT'\n",
    "SetQuantifier ::= 'ALL' | 'DISTINCT' | 'DISTINCT' 'ON' '(' Expr (',' Expr)* ')'\n",
);

/// The case and the codes of breakage 2.
pub const WRONG_CODE: (&str, &str, &str) =
    ("error-syn-unexpected-token", "CQ-SYN-0001", "CQ-LEX-0001");

/// The catalogue edit of breakage 3: the line as committed, and as edited.
pub const OUT_OF_SYNC: (&str, &str) = (
    "CQ-PIPE-0004 P0004 run - ASSERT: the condition is FALSE or NULL for a row\n",
    "CQ-PIPE-0004 P0004 run - ASSERT: a row failed the condition\n",
);

/// Breakage 2's outcome: `check-corpus`'s result, and `check-grammar`'s problems.
pub type WrongCode = (Result<usize, Vec<String>>, Vec<String>);

/// Everything the gates read, as it was on disk when the demo started.
pub struct Inputs {
    pub root: PathBuf,
    pub grammar: String,
    pub errors: String,
    /// The built-in function list (DB 36), for the reference page's function table.
    pub functions: String,
    pub page: String,
    pub files: Vec<Loaded>,
    /// Every file the demo reads, with its bytes, for [`Inputs::unchanged`].
    snapshot: Vec<(PathBuf, Vec<u8>)>,
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

impl Inputs {
    /// Reads the inputs from the `crossdb/` workspace at `root`.
    pub fn load(root: &Path) -> Result<Inputs, String> {
        let grammar_path = root.join("crates/crossdb-crossql/grammar/crossql-1.ebnf");
        let errors_path = root.join("crates/crossdb-crossql/grammar/errors-1.txt");
        let functions_path = root.join("crates/crossdb-crossql/grammar/functions-1.txt");
        let page_path = Self::wiki(root).join("CrossDB-CrossQL-Reference.md");
        let golden = root.join(check::GOLDEN);
        let mut problems = Vec::new();
        let files = check::load(&golden, &mut problems);
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
        let mut paths = vec![
            grammar_path.clone(),
            errors_path.clone(),
            functions_path.clone(),
            page_path.clone(),
        ];
        paths.extend(files.iter().map(|f| golden.join(&f.name)));
        let snapshot = paths
            .into_iter()
            .map(|p| {
                std::fs::read(&p)
                    .map(|b| (p.clone(), b))
                    .map_err(|e| format!("{}: {e}", p.display()))
            })
            .collect::<Result<_, _>>()?;
        Ok(Inputs {
            root: root.to_path_buf(),
            grammar: read(&grammar_path)?,
            errors: read(&errors_path)?,
            functions: read(&functions_path)?,
            page: read(&page_path)?,
            files,
            snapshot,
        })
    }

    fn wiki(root: &Path) -> PathBuf {
        root.join("../docs/wiki")
    }

    fn catalogue(&self, errors: &str) -> Result<Catalogue, String> {
        catalogue::read(errors)
    }

    /// Part 1: `check-grammar`, `check-corpus` and `render-grammar --check` on the inputs as they are.
    pub fn pass(&self) -> Result<(GrammarReport, usize), Vec<String>> {
        let c = self.catalogue(&self.errors).map_err(|e| vec![e])?;
        let report = gates::grammar(&self.grammar, &c, &self.files)?;
        let cases = gates::corpus(&self.files, &Self::wiki(&self.root), &c)?;
        let page = gates::page(&self.grammar, &self.errors, &self.functions, &self.page)
            .map_err(|e| vec![e])?;
        if let Some((line, _, _)) = gates::first_difference(&self.page, &page) {
            return Err(vec![format!("the reference page differs from line {line}")]);
        }
        Ok((report, cases))
    }

    /// The cases per construct family, in family order, leaving out families with no case.
    pub fn families(&self) -> BTreeMap<&'static str, usize> {
        let mut out = BTreeMap::new();
        for f in &self.files {
            if let Some(fam) = check::family(&f.name) {
                let n = f
                    .file
                    .items
                    .iter()
                    .filter(|i| matches!(i, Item::Case(_)))
                    .count();
                *out.entry(fam).or_insert(0) += n;
            }
        }
        out.retain(|_, n| *n > 0);
        out
    }

    /// The number of setups in the corpus (the `fixture` family holds only setups).
    pub fn setups(&self) -> usize {
        self.files
            .iter()
            .flat_map(|f| &f.file.items)
            .filter(|i| matches!(i, Item::Setup(_)))
            .count()
    }

    /// Breakage 1: the grammar with `DISTINCT ON`. `check-grammar`'s problems.
    pub fn conflict(&self) -> Result<Vec<String>, String> {
        let edited = replace_once(&self.grammar, CONFLICT.0, CONFLICT.1)?;
        let c = self.catalogue(&self.errors)?;
        match gates::grammar(&edited, &c, &self.files) {
            Ok(_) => Err("the grammar with DISTINCT ON passes check-grammar".into()),
            Err(problems) => Ok(problems),
        }
    }

    /// Breakage 2: the case with the lex code. `check-corpus`'s result (it passes: the code exists and has the
    /// case's SQLSTATE) and `check-grammar`'s problems.
    pub fn wrong_code(&self) -> Result<WrongCode, String> {
        let (id, from, to) = WRONG_CODE;
        let mut files = check::load(&self.root.join(check::GOLDEN), &mut Vec::new());
        let mut found = false;
        for f in &mut files {
            for item in &mut f.file.items {
                if let Item::Case(c) = item
                    && c.id == id
                    && let Expect::Error { code, .. } = &mut c.expect
                    && code == from
                {
                    *code = to.to_string();
                    found = true;
                }
            }
        }
        if !found {
            return Err(format!("no case {id} expecting {from}"));
        }
        let c = self.catalogue(&self.errors)?;
        let corpus = gates::corpus(&files, &Self::wiki(&self.root), &c);
        match gates::grammar(&self.grammar, &c, &files) {
            Ok(_) => Err("the edited case passes check-grammar".into()),
            Err(problems) => Ok((corpus, problems)),
        }
    }

    /// Breakage 3: the catalogue with a new message, the page as committed. The first line that differs: its
    /// number, the committed text and the text the gate expects.
    pub fn out_of_sync(&self) -> Result<(usize, String, String), String> {
        let edited = replace_once(&self.errors, OUT_OF_SYNC.0, OUT_OF_SYNC.1)?;
        let page = gates::page(&self.grammar, &edited, &self.functions, &self.page)?;
        gates::first_difference(&self.page, &page)
            .map(|(n, a, b)| (n, a.to_string(), b.to_string()))
            .ok_or_else(|| "the page still matches".into())
    }

    /// Part 3: the files on disk are unchanged. The files that differ.
    pub fn unchanged(&self) -> Vec<PathBuf> {
        self.snapshot
            .iter()
            .filter(|(p, b)| std::fs::read(p).ok().as_ref() != Some(b))
            .map(|(p, _)| p.clone())
            .collect()
    }

    /// The number of files [`Inputs::unchanged`] compares.
    pub fn files_watched(&self) -> usize {
        self.snapshot.len()
    }
}

fn replace_once(text: &str, from: &str, to: &str) -> Result<String, String> {
    match text.matches(from).count() {
        1 => Ok(text.replacen(from, to, 1)),
        n => Err(format!("expected one {from:?}, found {n}")),
    }
}
