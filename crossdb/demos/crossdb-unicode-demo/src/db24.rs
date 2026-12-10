//! The DB 24 scenes (JAM-751): equality and normalization, language order, sort keys and conformance, collated
//! row keys and telemetry, and the REPL's commands. Version flagging is scene 4.

use std::cmp::Ordering;
use std::path::Path;

use crossdb_sys::events::Event;
use crossdb_types::key::{self, KeyColumn};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::{Collation, telemetry};
use crossdb_unicode::normalize::{Form, normalize};

use crate::version_flagging;

fn resolve(name: &str) -> Collation {
    Collation::resolve(name).expect("a shipped collation")
}

/// One equality check: two strings, a collation, and whether they compare equal under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Equality {
    pub a: String,
    pub b: String,
    pub collation: &'static str,
    /// Whether the UTF-8 bytes are equal.
    pub bytes_equal: bool,
    /// Whether the NFC forms are equal.
    pub nfc_equal: bool,
    pub equal: bool,
    pub expected: bool,
}

impl Equality {
    pub fn ok(&self) -> bool {
        self.equal == self.expected
    }
}

/// `(a, b, collation, equal?)`. Each expectation follows from UTS 10 and the collation's settings: canonically
/// equivalent strings are equal at every level (UTS 10 section 1.5); the ligature fi differs from "fi" only at the
/// tertiary level; `_CI`/`_AI` drop case and accent differences, and without `_WS` width is removed.
pub const EQUALITIES: [(&str, &str, &str, bool); 9] = [
    ("\u{E9}", "e\u{301}", "und", true),
    ("\u{212B}", "\u{C5}", "und", true),
    ("\u{E9}", "e\u{301}", "und-u-ks-identic", true),
    ("\u{FB01}le", "file", "und", false),
    ("\u{FB01}le", "file", "und-u-ks-level2", true),
    ("R\u{E9}sum\u{E9}", "resume", "Latin1_General_CI_AS", false),
    ("R\u{E9}sum\u{E9}", "resume", "Latin1_General_CI_AI", true),
    ("\u{FF37}ide", "wide", "Latin1_General_CI_AS", true),
    ("\u{FF37}ide", "wide", "Latin1_General_CI_AS_WS", false),
];

/// Scene 6.
pub fn equality() -> Vec<Equality> {
    EQUALITIES
        .iter()
        .map(|&(a, b, collation, expected)| Equality {
            a: a.into(),
            b: b.into(),
            collation,
            bytes_equal: a == b,
            nfc_equal: normalize(a, Form::Nfc) == normalize(b, Form::Nfc),
            equal: resolve(collation).compare(a, b) == Ordering::Equal,
            expected,
        })
        .collect()
}

/// One language's order of a word list, beside the CLDR root's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanguageOrder {
    pub collation: &'static str,
    pub rule: &'static str,
    pub root: Vec<String>,
    pub sorted: Vec<String>,
    pub expected: Vec<&'static str>,
}

impl LanguageOrder {
    pub fn ok(&self) -> bool {
        self.sorted == self.expected
    }
}

/// `(collation, the CLDR rule that decides it, words, expected order)`. The rules are from each locale's CLDR 49
/// collation data (`crossdb/data/cldr/49/common/collation/`).
pub const LANGUAGES: [(&str, &str, &[&str], &[&str]); 6] = [
    (
        "de",
        "the root order: u-umlaut is u plus an accent",
        &["M\u{FC}ller", "Muff", "Mueller"],
        &["Mueller", "Muff", "M\u{FC}ller"],
    ),
    (
        "de-u-co-phonebk",
        "&UE<<\u{FC}: u-umlaut sorts as ue",
        &["M\u{FC}ller", "Muff", "Mueller"],
        &["Mueller", "M\u{FC}ller", "Muff"],
    ),
    (
        "sv",
        "&Z<\u{E5}<\u{E4}<\u{F6}: three letters after z",
        &["\u{F6}l", "zon", "\u{E4}ng", "\u{E5}r", "ost"],
        &["ost", "zon", "\u{E5}r", "\u{E4}ng", "\u{F6}l"],
    ),
    (
        "da",
        "\u{E5}<<<aa: aa sorts as \u{E5}, after z",
        &["Aarhus", "zone", "Odense"],
        &["Odense", "zone", "Aarhus"],
    ),
    (
        "es",
        "&N<\u{F1}: \u{F1} is a letter after n",
        &["\u{F1}u", "nube", "ocho"],
        &["nube", "\u{F1}u", "ocho"],
    ),
    (
        "cs",
        "&H<ch: ch is a letter after h",
        &["chata", "hrad", "id"],
        &["hrad", "chata", "id"],
    ),
];

fn sorted(words: &[&str], c: &Collation) -> Vec<String> {
    let mut v: Vec<String> = words.iter().map(|w| w.to_string()).collect();
    v.sort_by(|a, b| c.compare(a, b));
    v
}

/// Scene 7.
pub fn language_order() -> Vec<LanguageOrder> {
    let root = resolve("und");
    LANGUAGES
        .iter()
        .map(|&(collation, rule, words, expected)| LanguageOrder {
            collation,
            rule,
            root: sorted(words, &root),
            sorted: sorted(words, &resolve(collation)),
            expected: expected.to_vec(),
        })
        .collect()
}

/// A sort key in hex, with the level separator `01` set apart.
pub fn key_hex(key: &[u8]) -> String {
    let mut out = String::new();
    for (i, b) in key.iter().enumerate() {
        if *b == 1 {
            out.push_str(" 01 ");
        } else {
            if i > 0 && key[i - 1] != 1 && !out.ends_with(' ') {
                out.push('.');
            }
            out.push_str(&format!("{b:02X}"));
        }
    }
    out.trim().replace(". ", " ")
}

/// Scene 8's sort keys: `(text, collation, key in hex)`.
pub fn sort_keys() -> Vec<(&'static str, &'static str, String)> {
    [
        ("a", "und"),
        ("A", "und"),
        ("\u{E1}", "und"),
        ("b", "und"),
        ("\u{E4}", "sv"),
        ("a10", "und-u-kn"),
        ("a9", "und-u-kn"),
    ]
    .into_iter()
    .map(|(t, c)| {
        let k = resolve(c).sort_key(t).expect("not a binary collation");
        (t, c, key_hex(&k))
    })
    .collect()
}

/// One conformance file: lines checked and lines that pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conformance {
    pub file: &'static str,
    pub collation: &'static str,
    pub pass: usize,
    pub total: usize,
}

/// The four collation conformance files (UTS 10 "Conformance Tests"; UTS 35 Part 5 "Root Data Files") and the
/// collation each is run with. Strength identical breaks ties by NFD code points, as the files assume.
pub const COLLATION_TESTS: [(&str, &str); 4] = [
    (
        "unicode/18.0.0/uca/CollationTest_NON_IGNORABLE.txt",
        "und-u-co-ducet-ks-identic",
    ),
    (
        "unicode/18.0.0/uca/CollationTest_SHIFTED.txt",
        "und-u-co-ducet-ka-shifted-ks-identic",
    ),
    (
        "cldr/49/common/uca/CollationTest_CLDR_NON_IGNORABLE.txt",
        "und-u-ks-identic",
    ),
    (
        "cldr/49/common/uca/CollationTest_CLDR_SHIFTED.txt",
        "und-u-ka-shifted-ks-identic",
    ),
];

/// A collation test file: a line passes when its sort key is not less than the previous line's.
pub fn collation_test(
    data: &Path,
    file: &'static str,
    collation: &'static str,
) -> Result<Conformance, String> {
    let text = std::fs::read_to_string(data.join(file)).map_err(|e| format!("{file}: {e}"))?;
    let c = resolve(collation);
    let (mut pass, mut total) = (0, 0);
    let mut prev: Option<Vec<u8>> = None;
    for line in text.lines() {
        let body = line.split(';').next().unwrap_or("").trim();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        let cps: Vec<u32> = body
            .split_whitespace()
            .map(|h| u32::from_str_radix(h, 16).map_err(|_| format!("{file}: {h} is not hex")))
            .collect::<Result<_, _>>()?;
        let key = c.sort_key_of_code_points(&cps);
        total += 1;
        if prev.as_ref().is_none_or(|p| *p <= key) {
            pass += 1;
        }
        prev = Some(key);
    }
    Ok(Conformance {
        file,
        collation,
        pass,
        total,
    })
}

/// UAX 15's `NormalizationTest.txt`: a line passes when all the invariants in the file's header hold.
pub fn normalization_test(data: &Path) -> Result<Conformance, String> {
    let file = "unicode/18.0.0/ucd/NormalizationTest.txt";
    let text = std::fs::read_to_string(data.join(file)).map_err(|e| format!("{file}: {e}"))?;
    let field = |s: &str| -> String {
        s.split_whitespace()
            .filter_map(|h| u32::from_str_radix(h, 16).ok().and_then(char::from_u32))
            .collect()
    };
    let (mut pass, mut total) = (0, 0);
    for line in text.lines() {
        let body = line.split('#').next().unwrap_or("").trim();
        if body.is_empty() || body.starts_with('@') {
            continue;
        }
        let c: Vec<String> = body.split(';').take(5).map(field).collect();
        if c.len() != 5 {
            return Err(format!("{file}: a line without five columns"));
        }
        let checks: [(Form, usize, &[usize]); 6] = [
            (Form::Nfc, 1, &[0, 1, 2]),
            (Form::Nfc, 3, &[3, 4]),
            (Form::Nfd, 2, &[0, 1, 2]),
            (Form::Nfd, 4, &[3, 4]),
            (Form::Nfkc, 3, &[0, 1, 2, 3, 4]),
            (Form::Nfkd, 4, &[0, 1, 2, 3, 4]),
        ];
        total += 1;
        if checks
            .iter()
            .all(|(form, want, from)| from.iter().all(|&i| normalize(&c[i], *form) == c[*want]))
        {
            pass += 1;
        }
    }
    Ok(Conformance {
        file,
        collation: "NFC, NFD, NFKC, NFKD",
        pass,
        total,
    })
}

/// One index on a `TEXT` column: the words in the order of their encoded row keys, and whether that is the
/// collation's own order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowKeys {
    pub collation: &'static str,
    pub by_key: Vec<String>,
    pub by_compare: Vec<String>,
    /// The number of distinct keys: fewer than the words when the collation makes some equal.
    pub distinct: usize,
}

impl RowKeys {
    pub fn ok(&self) -> bool {
        self.by_key == self.by_compare
    }
}

pub const ROW_KEY_WORDS: [&str; 6] = ["apple", "Apple", "\u{C4}pfel", "zebra", "\u{F6}l", "ost"];

/// `None` is a `TEXT` column with no collation: UTF-8 byte order.
pub const ROW_KEY_COLLATIONS: [&str; 4] = ["binary", "de", "sv", "Latin1_General_CI_AS"];

/// Scene 9: each word encoded as a one-column row key (row-key/1 with `uca-sortkey/1` inside), sorted by its bytes.
pub fn row_keys() -> Vec<RowKeys> {
    ROW_KEY_COLLATIONS
        .iter()
        .map(|&name| {
            let collation = (name != "binary").then(|| resolve(name));
            let column = KeyColumn {
                collation: collation.clone(),
                ..KeyColumn::asc(Type::Text)
            };
            let mut keyed: Vec<(Vec<u8>, String)> = ROW_KEY_WORDS
                .iter()
                .map(|w| {
                    let k = key::encode(
                        std::slice::from_ref(&column),
                        &[Some(Value::Text((*w).into()))],
                    )
                    .expect("a TEXT key");
                    (k, w.to_string())
                })
                .collect();
            // Stable sorts on both sides: words with equal keys keep their input order.
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
            let mut distinct: Vec<&Vec<u8>> = keyed.iter().map(|(k, _)| k).collect();
            distinct.dedup();
            let mut by_compare: Vec<String> = ROW_KEY_WORDS.iter().map(|w| w.to_string()).collect();
            by_compare.sort_by(|a, b| match &collation {
                Some(c) => c.compare(a, b),
                None => a.as_bytes().cmp(b.as_bytes()),
            });
            let by_key: Vec<String> = keyed.iter().map(|(_, w)| w.clone()).collect();
            RowKeys {
                collation: name,
                distinct: distinct.len(),
                by_key,
                by_compare,
            }
        })
        .collect()
}

/// Scene 10: what DB 24 reports through DB 11 for scene 4's indexes.
pub fn telemetry_events() -> Vec<Event> {
    telemetry::events(&version_flagging().0)
}

/// The REPL's state: the collation words are compared under.
pub struct Repl {
    pub name: String,
    collation: Collation,
}

impl Default for Repl {
    fn default() -> Repl {
        Repl {
            name: "und".into(),
            collation: resolve("und"),
        }
    }
}

pub const REPL_HELP: &str = "type words separated by spaces to see their NFC form, sort keys and order; \
`:c <name>` sets the collation (a BCP 47 tag or a SQL Server name); `:help`; `:q` quits";

impl Repl {
    /// Runs one line; returns the lines to print, or `None` to quit.
    pub fn line(&mut self, input: &str) -> Option<Vec<String>> {
        let input = input.trim();
        if input == ":q" || input == ":quit" {
            return None;
        }
        if input.is_empty() {
            return Some(Vec::new());
        }
        if input == ":help" {
            return Some(vec![REPL_HELP.into()]);
        }
        if let Some(name) = input.strip_prefix(":c") {
            let name = name.trim();
            return Some(match Collation::resolve(name) {
                Ok(c) => {
                    let line = format!(
                        "collation {} (version {})",
                        c.name,
                        telemetry::version_text(c.version())
                    );
                    self.name = name.into();
                    self.collation = c;
                    vec![line]
                }
                Err(e) => vec![format!("rejected: {}", e.reason)],
            });
        }
        let words: Vec<&str> = input.split_whitespace().collect();
        let mut out = Vec::new();
        for w in &words {
            let nfc = normalize(w, Form::Nfc);
            let key = match self.collation.sort_key(w) {
                Some(k) => key_hex(&k),
                None => format!("(binary: UTF-8 {})", key_hex(w.as_bytes())),
            };
            let changed = if nfc == *w { "" } else { " (changed by NFC)" };
            out.push(format!("{w}  nfc={nfc}{changed}  key={key}"));
        }
        let mut order: Vec<&str> = words.clone();
        order.sort_by(|a, b| self.collation.compare(a, b));
        let mut line = String::from("order:");
        for (i, w) in order.iter().enumerate() {
            if i > 0 {
                let eq = self.collation.compare(order[i - 1], w) == Ordering::Equal;
                line.push_str(if eq { " =" } else { " <" });
            }
            line.push(' ');
            line.push_str(w);
        }
        out.push(line);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
    }

    #[test]
    fn equality_rows_match_the_standard() {
        for r in equality() {
            assert!(r.ok(), "{r:?}");
        }
    }

    #[test]
    fn language_orders_match_cldr() {
        for r in language_order() {
            assert!(r.ok(), "{r:?}");
            if r.collation == "de" {
                assert_eq!(r.root, r.sorted, "de standard is the root order");
            } else {
                assert_ne!(
                    r.root, r.sorted,
                    "{} should differ from the root",
                    r.collation
                );
            }
        }
    }

    #[test]
    fn numeric_and_case_keys() {
        let keys = sort_keys();
        let get = |t: &str| keys.iter().find(|k| k.0 == t).unwrap().2.clone();
        assert!(get("a9") < get("a10"), "numeric ordering");
        assert!(get("a") < get("A"));
        assert!(get("a").starts_with(&get("A")[..5]), "same primary");
    }

    #[test]
    fn conformance_files_pass() {
        for (file, c) in COLLATION_TESTS {
            let r = collation_test(&data(), file, c).unwrap();
            assert!(r.total > 100_000 && r.pass == r.total, "{r:?}");
        }
        let n = normalization_test(&data()).unwrap();
        assert!(n.total > 10_000 && n.pass == n.total, "{n:?}");
    }

    #[test]
    fn row_keys_sort_as_the_collation() {
        let all = row_keys();
        for r in &all {
            assert!(r.ok(), "{r:?}");
        }
        let ci = all
            .iter()
            .find(|r| r.collation == "Latin1_General_CI_AS")
            .unwrap();
        assert_eq!(
            ci.distinct,
            ROW_KEY_WORDS.len() - 1,
            "apple and Apple share a key"
        );
        let binary = &all[0];
        assert_eq!(binary.by_key[0], "Apple", "upper case first in UTF-8");
        let sv = all.iter().find(|r| r.collation == "sv").unwrap();
        assert_eq!(sv.by_key.last().unwrap(), "\u{F6}l");
    }

    #[test]
    fn telemetry_reports_tables_versions_and_two_stale_indexes() {
        let names: Vec<&str> = telemetry_events().iter().map(|e| e.name()).collect();
        assert_eq!(
            names,
            [
                "unicode.tables",
                "collation.versions",
                "collation.index_stale",
                "collation.index_stale"
            ]
        );
    }

    #[test]
    fn repl_commands() {
        let mut r = Repl::default();
        let out = r.line("zon \u{E5}r").unwrap();
        assert_eq!(out.last().unwrap(), "order: \u{E5}r < zon");
        assert!(r.line(":c sv").unwrap()[0].starts_with("collation sv"));
        assert_eq!(
            r.line("zon \u{E5}r").unwrap().last().unwrap(),
            "order: zon < \u{E5}r"
        );
        r.line(":c Latin1_General_CI_AS").unwrap();
        assert_eq!(
            r.line("Apple apple").unwrap().last().unwrap(),
            "order: Apple = apple"
        );
        assert!(r.line(":c xx-u-co-none").unwrap()[0].starts_with("rejected"));
        assert!(r.line("e\u{301}").unwrap()[0].contains("changed by NFC"));
        assert!(r.line(":q").is_none());
    }
}
