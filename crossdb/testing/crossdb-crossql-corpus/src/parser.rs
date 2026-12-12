//! `check-parser`: every corpus setup and case through the CrossQL parser (`crossdb-crossql`, DB 35). A valid
//! query, a setup, and a query whose expected error comes after parsing (binding or running) must parse with no
//! diagnostic; a lex or parse error must be the parser's first diagnostic, with the same code and the exact span.
//! T-SQL cases wait for DB 50.

use crossdb_crossql::lex::Dialect as ParserDialect;
use crossdb_crossql::parse::parse;
use crossdb_crossql::print;
use crossdb_crossql::span::LineIndex;

use crate::catalogue::{Catalogue, Stage};
use crate::check::{Loaded, Run};
use crate::corpus::{Case, Expect, Item};
use crate::script::Dialect;

fn dialect(d: Dialect) -> Option<ParserDialect> {
    match d {
        Dialect::CrossQl1 => Some(ParserDialect::CrossQl1),
        Dialect::Gql => Some(ParserDialect::Gql),
        Dialect::Tsql => None,
    }
}

/// The parser's diagnostics for `text`, one per line, or `Ok` when it parses.
fn accept(text: &str, d: ParserDialect) -> Result<(), String> {
    let script = parse(text, d);
    if script.is_ok() {
        return round_trip(text, &script);
    }
    let lines = LineIndex::new(text);
    Err(script
        .diagnostics
        .iter()
        .map(|g| format!("{} {} {}", g.code.as_str(), lines.format(g.span), g.message))
        .collect::<Vec<_>>()
        .join("; "))
}

/// `s` with every span's offsets removed, so trees from two texts can be compared.
fn without_spans(s: &str) -> String {
    const OPEN: &str = "Span { start: ";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&rest[..i]);
        out.push_str("Span");
        match rest[i..].find('}') {
            Some(j) => rest = &rest[i + j + 1..],
            None => rest = "",
        }
    }
    out.push_str(rest);
    out
}

/// Every statement printed by `crossdb_crossql::print` parses back to the same tree, and printing that tree gives
/// the same text.
fn round_trip(text: &str, script: &crossdb_crossql::parse::Script) -> Result<(), String> {
    for st in &script.statements {
        let printed = print::statement(text, st);
        let again = parse(&printed, st.dialect);
        if !again.is_ok() || again.statements.len() != 1 {
            let d = again
                .diagnostics
                .first()
                .map(|g| format!("{} {}", g.code.as_str(), g.message))
                .unwrap_or_else(|| format!("{} statements", again.statements.len()));
            return Err(format!("printed text does not parse back: {d}: {printed}"));
        }
        let back = &again.statements[0];
        if without_spans(&format!("{:?}", st.ast)) != without_spans(&format!("{:?}", back.ast)) {
            return Err(format!(
                "printed text parses to a different tree: {printed}"
            ));
        }
        let twice = print::statement(&printed, back);
        if twice != printed {
            return Err(format!("printing is not stable: {printed} then {twice}"));
        }
    }
    Ok(())
}

/// Runs the corpus through the parser.
pub fn against_parser(files: &[Loaded], catalogue: &Catalogue, problems: &mut Vec<String>) -> Run {
    let mut run = Run::default();
    for f in files {
        for item in &f.file.items {
            match item {
                Item::Setup(s) => {
                    run.checked += 1;
                    if let Err(m) = accept(&s.statements, ParserDialect::CrossQl1) {
                        problems.push(format!("{}:{}: setup {}: {m}", f.name, s.line, s.id));
                    }
                }
                Item::Case(c) => match case(catalogue, c) {
                    None => run.skipped += 1,
                    Some(r) => {
                        run.checked += 1;
                        if let Err(m) = r {
                            problems.push(format!("{}:{}: case {}: {m}", f.name, c.line, c.id));
                        }
                    }
                },
                Item::Blank | Item::Comment(_) => {}
            }
        }
    }
    run
}

fn case(catalogue: &Catalogue, c: &Case) -> Option<Result<(), String>> {
    let Some(d) = Dialect::from_corpus(c.dialect()) else {
        return Some(Err(format!("unknown dialect {}", c.dialect())));
    };
    let d = dialect(d)?;
    let (code, span) = match &c.expect {
        Expect::Valid => return Some(accept(&c.query, d)),
        Expect::Error { code, span, .. } => (code, span),
        // Version 2 only: not a CrossQL error.
        Expect::Unspanned { .. } => return None,
    };
    // The catalogue check (check-corpus) reports unknown codes.
    let entry = catalogue.get(code)?;
    if !matches!(entry.stage, Stage::Lex | Stage::Parse) {
        return Some(accept(&c.query, d).map_err(|m| {
            format!(
                "{code} is a {} error, so the query must parse: {m}",
                entry.stage.name()
            )
        }));
    }
    let script = parse(&c.query, d);
    let lines = LineIndex::new(&c.query);
    let want = format!(
        "{}:{}-{}:{}",
        span.start.0, span.start.1, span.end.0, span.end.1
    );
    Some(match script.primary() {
        None => Err(format!("{code} expected at {want}, but the query parses")),
        Some(g) => {
            let got = lines.format(g.span);
            if g.code.as_str() == code && got == want {
                Ok(())
            } else {
                Err(format!(
                    "expected {code} at {want}, got {} at {got}: {}",
                    g.code.as_str(),
                    g.message
                ))
            }
        }
    })
}
