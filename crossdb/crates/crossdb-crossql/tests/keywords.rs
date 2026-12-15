//! The keyword table (`src/keywords_table.rs`) is generated from the grammar, `grammar/crossql-1.ebnf`.
//!
//! A keyword is an alphabetic literal of a syntactic rule (a rule whose name is not in capitals); it is reserved
//! unless the rule `NonReservedWord` lists it. These are the definitions `crossdb-crossql-corpus check-grammar` uses
//! (wiki: CrossDB-CrossQL-Reference, "Reserved words"). The test fails when the table and the grammar differ;
//! `UPDATE_KEYWORDS=1 cargo test -p crossdb-crossql --test keywords` rewrites the table.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, PartialEq)]
enum Tok {
    Name(String),
    Define,
    Lit(String),
    Other,
}

/// The grammar's tokens, without comments and character classes.
fn tokens(src: &str) -> Vec<Tok> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if b[i..].starts_with(b"/*") {
            i += src[i + 2..].find("*/").map_or(b.len(), |j| i + 2 + j + 2) - i;
        } else if c == b'\'' || c == b'"' {
            let end = src[i + 1..].find(c as char).map_or(b.len(), |j| i + 1 + j);
            out.push(Tok::Lit(src[i + 1..end].to_string()));
            i = end + 1;
        } else if c == b'[' {
            i += 1;
            while i < b.len() && b[i] != b']' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
            out.push(Tok::Other);
        } else if b[i..].starts_with(b"::=") {
            out.push(Tok::Define);
            i += 3;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Name(src[start..i].to_string()));
        } else {
            if !c.is_ascii_whitespace() {
                out.push(Tok::Other);
            }
            i += 1;
        }
    }
    out
}

fn is_lexical(name: &str) -> bool {
    name.chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn is_word(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Each keyword, in capitals, and whether it is reserved.
fn keywords(src: &str) -> BTreeMap<String, bool> {
    let toks = tokens(src);
    let mut rule: Option<&str> = None;
    let mut words = BTreeSet::new();
    let mut non_reserved = BTreeSet::new();
    for (i, t) in toks.iter().enumerate() {
        if let Tok::Name(n) = t
            && toks.get(i + 1) == Some(&Tok::Define)
        {
            rule = Some(n);
            continue;
        }
        let (Some(r), Tok::Lit(text)) = (rule, t) else {
            continue;
        };
        if is_lexical(r) || !is_word(text) {
            continue;
        }
        let w = text.to_ascii_uppercase();
        if r == "NonReservedWord" {
            non_reserved.insert(w);
        } else {
            words.insert(w);
        }
    }
    for w in &non_reserved {
        assert!(
            words.contains(w),
            "NonReservedWord lists {w}, which no other rule uses"
        );
    }
    words
        .into_iter()
        .map(|w| {
            let reserved = !non_reserved.contains(&w);
            (w, reserved)
        })
        .collect()
}

/// `GRAPH_TABLE` → `GraphTable`.
fn variant(word: &str) -> String {
    word.split('_')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let lower = p.to_ascii_lowercase();
            let mut cs = lower.chars();
            match cs.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + cs.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn render(kws: &BTreeMap<String, bool>) -> String {
    let mut s = String::new();
    s.push_str("// Generated from grammar/crossql-1.ebnf by the keyword test in tests/keywords.rs; do not edit by hand.\n");
    s.push_str("// `cargo test -p crossdb-crossql --test keywords` fails when this table and the grammar differ.\n\n");
    s.push_str("/// Every keyword of CrossQL 1, in ASCII order of its text.\n");
    s.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]\n#[repr(u16)]\npub enum Kw {\n");
    for w in kws.keys() {
        s.push_str(&format!("    {},\n", variant(w)));
    }
    s.push_str("}\n\n/// The number of keywords.\n");
    s.push_str(&format!("pub const COUNT: usize = {};\n\n", kws.len()));
    s.push_str("/// The keywords in [`Kw`] order: text and whether the word is reserved.\n");
    s.push_str("pub(crate) const TABLE: [(&str, Kw, bool); COUNT] = [\n");
    for (w, r) in kws {
        s.push_str(&format!("    (\"{w}\", Kw::{}, {r}),\n", variant(w)));
    }
    s.push_str("];\n");
    s
}

#[test]
fn keyword_table_matches_the_grammar() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let grammar = std::fs::read_to_string(root.join("grammar/crossql-1.ebnf")).unwrap();
    let want = render(&keywords(&grammar));
    let path = root.join("src/keywords_table.rs");
    let have = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\r\n", "\n");
    if std::env::var_os("UPDATE_KEYWORDS").is_some() {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    if have != want {
        let first = have
            .lines()
            .zip(want.lines())
            .position(|(a, b)| a != b)
            .unwrap_or(have.lines().count().min(want.lines().count()));
        panic!(
            "src/keywords_table.rs differs from the grammar at line {}: have {:?}, want {:?}. \
             Run UPDATE_KEYWORDS=1 cargo test -p crossdb-crossql --test keywords",
            first + 1,
            have.lines().nth(first),
            want.lines().nth(first)
        );
    }
}

#[test]
fn counts_match_the_reference() {
    // CrossDB-CrossQL-Reference, "Reserved words": 314 keywords, 137 of them reserved (the pipe-only grammar of DB 46b,
    // decisions 24 and 25, plus DB 18's non-reserved INVERTED and VERSIONS).
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let grammar = std::fs::read_to_string(root.join("grammar/crossql-1.ebnf")).unwrap();
    let k = keywords(&grammar);
    assert_eq!(k.len(), 314);
    assert_eq!(k.values().filter(|r| **r).count(), 137);
}
