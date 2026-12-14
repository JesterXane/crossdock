//! The CrossQL error catalogue, `crates/crossdb-crossql/grammar/errors-1.txt` (wiki: CrossDB-CrossQL-Reference,
//! "Error catalogue", which is rendered from it).
//!
//! One error per line: `<code> <sqlstate> <stage> <model> <message>`, fields separated by one space, the message
//! running to the end of the line. Lines that are empty or start with `#` are skipped. Codes are unique and in
//! ascending order, so the file reads like the table it renders to.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use crate::corpus::{is_code, is_sqlstate};

/// When an error is raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// While splitting the text into tokens.
    Lex,
    /// While matching the tokens against the grammar.
    Parse,
    /// While resolving names and types against the catalog.
    Bind,
    /// While lowering the bound statement to the logical IR.
    Lower,
    /// While choosing access paths and checking the scan policy (DB 46).
    Plan,
    /// While running.
    Run,
    /// Never raised: the CrossQL redesign made it unreachable, and the code stays so it is never reused (JAM-1057,
    /// decision 25aw).
    Retired,
}

impl Stage {
    pub fn name(self) -> &'static str {
        match self {
            Stage::Lex => "lex",
            Stage::Parse => "parse",
            Stage::Bind => "bind",
            Stage::Lower => "lower",
            Stage::Plan => "plan",
            Stage::Run => "run",
            Stage::Retired => "retired",
        }
    }

    fn parse(s: &str) -> Option<Stage> {
        [
            Stage::Lex,
            Stage::Parse,
            Stage::Bind,
            Stage::Lower,
            Stage::Plan,
            Stage::Run,
            Stage::Retired,
        ]
        .into_iter()
        .find(|st| st.name() == s)
    }
}

/// The data models an error can belong to; `-` is none in particular.
pub const MODELS: [&str; 5] = ["relational", "graph", "document", "hierarchy", "-"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub code: String,
    pub sqlstate: String,
    pub stage: Stage,
    pub model: String,
    pub message: String,
    pub line: usize,
}

/// The catalogue, by code.
#[derive(Debug, Clone, Default)]
pub struct Catalogue {
    pub entries: BTreeMap<String, Entry>,
}

impl Catalogue {
    pub fn get(&self, code: &str) -> Option<&Entry> {
        self.entries.get(code)
    }
}

/// Reads the catalogue. Every problem names its line.
pub fn read(text: &str) -> Result<Catalogue, String> {
    let mut entries = BTreeMap::new();
    let mut last: Option<String> = None;
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut f = line.splitn(5, ' ');
        let (Some(code), Some(sqlstate), Some(stage), Some(model), Some(message)) =
            (f.next(), f.next(), f.next(), f.next(), f.next())
        else {
            return Err(format!(
                "line {n}: expected <code> <sqlstate> <stage> <model> <message>"
            ));
        };
        if !is_code(code) {
            return Err(format!("line {n}: {code:?} is not a CrossQL error code"));
        }
        if !is_sqlstate(sqlstate) {
            return Err(format!("line {n}: {sqlstate:?} is not a SQLSTATE"));
        }
        let Some(stage) = Stage::parse(stage) else {
            return Err(format!(
                "line {n}: {stage:?} is not a stage (lex, parse, bind, lower, run)"
            ));
        };
        if !MODELS.contains(&model) {
            return Err(format!(
                "line {n}: {model:?} is not a model ({})",
                MODELS.join(", ")
            ));
        }
        if message.is_empty() || message.trim() != message {
            return Err(format!(
                "line {n}: the message is empty or has spaces at its ends"
            ));
        }
        if last.as_deref().is_some_and(|l| l >= code) {
            return Err(format!("line {n}: {code} is out of order or repeated"));
        }
        last = Some(code.to_string());
        entries.insert(
            code.to_string(),
            Entry {
                code: code.into(),
                sqlstate: sqlstate.into(),
                stage,
                model: model.into(),
                message: message.into(),
                line: n,
            },
        );
    }
    Ok(Catalogue { entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_entries_and_skips_comments() {
        let c = read("# x\n\nCQ-LEX-0001 42601 lex - unterminated string\nCQ-SYN-0001 42601 parse - unexpected token\n")
            .unwrap();
        assert_eq!(c.entries.len(), 2);
        let e = c.get("CQ-LEX-0001").unwrap();
        assert_eq!(
            (e.stage, e.message.as_str(), e.line),
            (Stage::Lex, "unterminated string", 3)
        );
    }

    #[test]
    fn rejects_bad_lines() {
        for bad in [
            "CQ-LEX-0001 42601 lex -",
            "CQ-LEX-1 42601 lex - m",
            "CQ-LEX-0001 4260 lex - m",
            "CQ-LEX-0001 42601 later - m",
            "CQ-LEX-0001 42601 lex tables m",
            "CQ-LEX-0001 42601 lex - m ",
            "CQ-SYN-0001 42601 parse - m\nCQ-LEX-0001 42601 lex - m",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }
}
