//! The gates CI runs, on text in memory: `check-grammar`, `check-parser`, `check-corpus` and `render-grammar --check`. The
//! binary reads the files and calls these; the demo (`crossdb-crossql-demo`) calls them on edited copies.

use std::path::Path;

use crate::catalogue::Catalogue;
use crate::check::{self, Loaded, Run};
use crate::corpus::Item;
use crate::lex::{Lexer, Props};
use crate::{analysis, ebnf, keywords, render};

/// What a passing `check-grammar` counted.
#[derive(Debug)]
pub struct GrammarReport {
    pub rules: usize,
    /// Conflicts that `llK` exceptions cover.
    pub conflicts: usize,
    pub keywords: usize,
    pub reserved: usize,
    pub run: Run,
}

impl GrammarReport {
    /// The summary line `check-grammar` prints.
    pub fn summary(&self) -> String {
        format!(
            "{} rules, {} conflicts covered by exceptions; {} keywords ({} reserved); {} corpus queries accepted or rejected as expected, {} version 2 cases have no CrossQL error to check",
            self.rules,
            self.conflicts,
            self.keywords,
            self.reserved,
            self.run.checked,
            self.run.skipped
        )
    }
}

/// `check-grammar`: the grammar's own checks (LL(1) with its exceptions, reserved words), then every corpus query
/// through the lexer and the recognizer. On failure, the problems, one per line.
pub fn grammar(
    source: &str,
    catalogue: &Catalogue,
    files: &[Loaded],
) -> Result<GrammarReport, Vec<String>> {
    let g = ebnf::parse(source).map_err(|e| vec![e.to_string()])?;
    let a = analysis::analyse(&g);
    let mut problems: Vec<String> = a.problems.iter().map(ToString::to_string).collect();
    if !problems.is_empty() {
        return Err(problems);
    }
    problems.extend(keywords::check(&g).iter().map(ToString::to_string));
    let lexer = Lexer::new(&g, &a, Props::pinned()).map_err(|e| {
        problems.push(e.to_string());
        problems.clone()
    })?;
    let run = check::against_grammar(files, &lexer, &a, catalogue, &mut problems);
    if !problems.is_empty() {
        return Err(problems);
    }
    let words = keywords::keywords(&g);
    let free = keywords::non_reserved(&g);
    Ok(GrammarReport {
        rules: g.rules.len(),
        conflicts: a.conflicts.len(),
        keywords: words.len(),
        reserved: words.len() - free.len(),
        run,
    })
}

/// `check-parser`: every corpus setup and case through the CrossQL parser. On failure, the problems.
pub fn parser(catalogue: &Catalogue, files: &[Loaded]) -> Result<Run, Vec<String>> {
    let mut problems = Vec::new();
    let run = crate::parser::against_parser(files, catalogue, &mut problems);
    if problems.is_empty() {
        Ok(run)
    } else {
        Err(problems)
    }
}

/// The summary line `check-parser` prints.
pub fn parser_summary(run: &Run) -> String {
    format!(
        "{} corpus queries parsed or rejected with the expected code and span, {} version 2 cases have no CrossQL error to check",
        run.checked, run.skipped
    )
}

/// `check-binder`: every corpus case through the binder. On failure, the problems.
pub fn binder(catalogue: &Catalogue, files: &[Loaded]) -> Result<Run, Vec<String>> {
    let mut problems = Vec::new();
    let run = crate::binder::against_binder(files, catalogue, &mut problems);
    if problems.is_empty() {
        Ok(run)
    } else {
        Err(problems)
    }
}

/// The summary line `check-binder` prints.
pub fn binder_summary(run: &Run) -> String {
    format!(
        "{} corpus cases bound or rejected with the expected code and span, {} left to the lexer or the parser, or with no CrossQL error",
        run.checked, run.skipped
    )
}

/// `check-lower`: every corpus case that binds, through lowering (DB 37). On failure, the problems.
pub fn lower(catalogue: &Catalogue, files: &[Loaded]) -> Result<Run, Vec<String>> {
    let mut problems = Vec::new();
    let run = crate::lower::against_lower(files, catalogue, &mut problems);
    if problems.is_empty() {
        Ok(run)
    } else {
        Err(problems)
    }
}

/// The summary line `check-lower` prints.
pub fn lower_summary(run: &Run) -> String {
    format!(
        "{} corpus cases lowered to IR that reads back canonically, or rejected with the expected lower code; {} not bound (lexer, parser or binder errors, or no CrossQL error)",
        run.checked, run.skipped
    )
}

/// `check-corpus`: file names and families, ids, references, spec anchors (against the pages in `wiki`) and error
/// codes. On failure, the problems.
pub fn corpus(files: &[Loaded], wiki: &Path, catalogue: &Catalogue) -> Result<usize, Vec<String>> {
    let mut problems = Vec::new();
    check::structure(files, wiki, catalogue, &mut problems);
    if problems.is_empty() {
        Ok(cases(files))
    } else {
        Err(problems)
    }
}

/// `check-corpus` on version 2's directory (DB 27): see [`check::structure_v2`]. On failure, the problems.
pub fn corpus_v2(
    files: &[Loaded],
    wiki: &Path,
    catalogue: &Catalogue,
) -> Result<usize, Vec<String>> {
    let mut problems = Vec::new();
    check::structure_v2(files, wiki, catalogue, &mut problems);
    if problems.is_empty() {
        Ok(cases(files))
    } else {
        Err(problems)
    }
}

/// The number of cases in `files`.
pub fn cases(files: &[Loaded]) -> usize {
    files
        .iter()
        .flat_map(|f| &f.file.items)
        .filter(|i| matches!(i, Item::Case(_)))
        .count()
}

/// The reference page with its generated regions (grammar, exceptions, reserved words, error catalogue, functions)
/// rewritten from `source`, `errors` and `functions`. `render-grammar --check` fails when this differs from `page`.
pub fn page(source: &str, errors: &str, functions: &str, page: &str) -> Result<String, String> {
    let g = ebnf::parse(source).map_err(|e| format!("grammar: {e}"))?;
    let c = crate::catalogue::read(errors).map_err(|e| format!("error catalogue: {e}"))?;
    let f =
        crate::functions::read(functions).map_err(|e| format!("functions: {}", e.join("; ")))?;
    let regions = render::regions(source, &g, &c, &f)?;
    render::apply(page, &regions).map_err(|e| format!("reference page: {e}"))
}

/// The first line (1-based) where two texts differ, with the line of each.
pub fn first_difference<'a>(a: &'a str, b: &'a str) -> Option<(usize, &'a str, &'a str)> {
    let mut la = a.lines();
    let mut lb = b.lines();
    let mut n = 0;
    loop {
        n += 1;
        match (la.next(), lb.next()) {
            (None, None) => return None,
            (x, y) if x == y => {}
            (x, y) => return Some((n, x.unwrap_or(""), y.unwrap_or(""))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_difference_names_the_line() {
        assert_eq!(first_difference("a\nb\n", "a\nb\n"), None);
        assert_eq!(first_difference("a\nb\n", "a\nc\n"), Some((2, "b", "c")));
        assert_eq!(first_difference("a\n", "a\nc\n"), Some((2, "", "c")));
    }
}
