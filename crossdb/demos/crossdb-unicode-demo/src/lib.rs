//! The DB 24a, DB 24b and DB 24 visual demo (JAM-947, JAM-1020, JAM-751): ten scenes over `crossdb-unicode`.
//!
//! 1. Case rules: language-specific and context-sensitive case mapping, and the three case-folding modes.
//! 2. Segmentation: one string split into UAX 29 graphemes, words and sentences, and the pass counts of the
//!    official break tests.
//! 3. Collation names: BCP 47 and SQL Server names resolved to their canonical form and settings, and rejected
//!    names with their reasons.
//! 4. Version flagging: the indexes whose recorded collation version no longer matches.
//! 5. Identifiers (DB 24b, JAM-1020): tokens checked with CrossQL's UAX 31 identifier rule, characters where the
//!    ID and XID properties differ, and the number of code points with ID_Start, ID_Continue, XID_Start,
//!    XID_Continue and Pc counted against the UCD's totals.
//!
//! 6. to 10. (DB 24, JAM-751, in [`db24`]): equality and normalization, language order, sort keys with the
//!    conformance files, collated row keys, and telemetry through DB 11's console exporter; scene 4 also shows
//!    version format 2. `--repl` reads words and a collation and prints their NFC form, sort keys and order.
//!
//! Each scene returns its rows, so the tests check what the demo shows.
#![forbid(unsafe_code)]

use std::path::Path;

use crossdb_unicode::case::{self, CaseLanguage, FoldMode, FoldOptions};
use crossdb_unicode::collation::{
    Base, Collation, CollationVersion, IndexCollation, affected, version::Change,
};
use crossdb_unicode::{ident, segment};

pub mod db24;

/// One row of a scene: a label, the input, the output, and whether it matched what the standard says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub label: String,
    pub input: String,
    pub output: String,
    pub expected: String,
}

impl Row {
    pub fn ok(&self) -> bool {
        self.output == self.expected
    }
}

fn row(label: &str, input: &str, output: String, expected: &str) -> Row {
    Row {
        label: label.into(),
        input: input.into(),
        output,
        expected: expected.into(),
    }
}

/// Scene 1. Each expected value is from SpecialCasing.txt, CaseFolding.txt or Unicode Standard section 3.13.
pub fn case_rules() -> Vec<Row> {
    let d = CaseLanguage::Default;
    let tr = CaseLanguage::Turkic;
    let lt = CaseLanguage::Lithuanian;
    let full = FoldOptions {
        mode: FoldMode::Full,
        turkic: false,
    };
    let simple = FoldOptions {
        mode: FoldMode::Simple,
        turkic: false,
    };
    let turkic = FoldOptions {
        mode: FoldMode::Full,
        turkic: true,
    };
    vec![
        row(
            "lower, default",
            "DİYARBAKIR",
            case::to_lowercase("DİYARBAKIR", d),
            "di\u{307}yarbakir",
        ),
        row(
            "lower, Turkish",
            "DİYARBAKIR",
            case::to_lowercase("DİYARBAKIR", tr),
            "diyarbakır",
        ),
        row(
            "upper, Turkish",
            "istanbul",
            case::to_uppercase("istanbul", tr),
            "İSTANBUL",
        ),
        row(
            "upper, ß",
            "Straße",
            case::to_uppercase("Straße", d),
            "STRASSE",
        ),
        row(
            "lower, final sigma",
            "ΟΔΟΣ ΟΔΟΣ",
            case::to_lowercase("ΟΔΟΣ ΟΔΟΣ", d),
            "οδος οδος",
        ),
        row(
            "lower, Lithuanian",
            "Ì",
            case::to_lowercase("Ì", lt),
            "i\u{307}\u{300}",
        ),
        row(
            "title",
            "ǆungla o'neil",
            case::to_titlecase("ǆungla o'neil", d),
            "ǅungla O'neil",
        ),
        row(
            "fold, full",
            "Straße",
            case::fold("Straße", full),
            "strasse",
        ),
        row(
            "fold, simple",
            "Straße",
            case::fold("Straße", simple),
            "straße",
        ),
        row("fold, Turkic", "Iİ", case::fold("Iİ", turkic), "ıi"),
    ]
}

/// The segments of `s` between consecutive boundaries.
fn pieces(s: &str, boundaries: &[usize]) -> Vec<String> {
    boundaries
        .windows(2)
        .map(|w| s[w[0]..w[1]].to_string())
        .collect()
}

/// The demo string of scene 2.
pub const SEGMENT_TEXT: &str = "Mr. Smith sent 👨‍👩‍👧 and 🇸🇪. नमस्ते!";

/// Scene 2: graphemes, words (without white space) and sentences of [`SEGMENT_TEXT`].
pub fn segmentation() -> (Vec<String>, Vec<String>, Vec<String>) {
    let s = SEGMENT_TEXT;
    let graphemes = pieces(s, &segment::grapheme_boundaries(s));
    let words = pieces(s, &segment::word_boundaries(s))
        .into_iter()
        .filter(|w| !w.trim().is_empty())
        .collect();
    let sentences = pieces(s, &segment::sentence_boundaries(s));
    (graphemes, words, sentences)
}

/// Runs one UAX 29 break test file: `(lines that pass, lines)`.
pub fn break_test(
    path: &Path,
    boundaries: fn(&str) -> Vec<usize>,
) -> Result<(usize, usize), String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let (mut pass, mut total) = (0, 0);
    for line in text.lines() {
        let body = line.split('#').next().unwrap_or("").trim();
        if body.is_empty() {
            continue;
        }
        let mut s = String::new();
        let mut expected = Vec::new();
        for token in body.split_whitespace() {
            match token {
                "÷" => expected.push(s.len()),
                "×" => {}
                hex => {
                    let c = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
                    s.push(c.ok_or_else(|| format!("{}: bad code point {hex}", path.display()))?);
                }
            }
        }
        total += 1;
        if boundaries(&s) == expected {
            pass += 1;
        }
    }
    Ok((pass, total))
}

/// The resolved form of a name, for scene 3.
pub fn describe(c: &Collation) -> String {
    let base = match c.base {
        Base::CodePoint => "code point order".to_string(),
        Base::Ducet => "DUCET".to_string(),
        Base::Cldr(None) => "CLDR root".to_string(),
        Base::Cldr(Some(t)) if t.rules.is_empty() => {
            format!("CLDR {} {} (root order)", t.locale, t.kind)
        }
        Base::Cldr(Some(t)) => format!("CLDR {} {}", t.locale, t.kind),
    };
    let s = c.settings;
    let mut parts = vec![base];
    if c.base != Base::CodePoint {
        match c.sql {
            Some(q) => {
                let flags: Vec<&str> = [
                    (q.case, "case"),
                    (q.accent, "accent"),
                    (q.kana, "kana"),
                    (q.width, "width"),
                    (q.variation_selectors, "variation selectors"),
                ]
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, n)| *n)
                .collect();
                parts.push(if flags.is_empty() {
                    "insensitive".into()
                } else {
                    format!("{}-sensitive", flags.join("+"))
                });
            }
            None => parts.push(format!("{:?}", s.strength).to_lowercase()),
        }
        if s.case_first != crossdb_unicode::collation::CaseFirst::Off {
            parts.push(format!("{:?} first", s.case_first).to_lowercase());
        }
        if s.numeric {
            parts.push("numeric".into());
        }
        if s.alternate == crossdb_unicode::collation::Alternate::Shifted {
            parts.push("shifted".into());
        }
    }
    parts.join(", ")
}

/// The names scene 3 resolves.
pub const NAMES: [&str; 9] = [
    "de-AT-u-ks-level1-co-phonebk",
    "sv-u-kn",
    "DA",
    "de-DD-u-ks-primary",
    "sv-u-co-phonebk",
    "und-u-co-ducet",
    "Finnish_Swedish_100_CS_AS_KS",
    "Danish_Norwegian_CI_AI",
    "Latin1_General_100_BIN2_UTF8",
];

/// The names scene 3 rejects.
pub const REJECTED: [&str; 4] = [
    "fr-CA",
    "de-ZY",
    "de-u-kr-grek",
    "Latin1_General_CI_AS_WS_KS",
];

/// A resolved name in scene 3: `Ok((canonical name, description))` or `Err(reason)`.
pub type Resolved = Result<(String, String), String>;

/// Scene 3: each name and how it resolves.
pub fn names() -> Vec<(&'static str, Resolved)> {
    NAMES
        .iter()
        .chain(REJECTED.iter())
        .map(|&n| {
            (
                n,
                Collation::resolve(n)
                    .map(|c| (c.name.clone(), describe(&c)))
                    .map_err(|e| e.reason),
            )
        })
        .collect()
}

/// Scene 4's result: the recorded indexes, the versions of `nb` and `no`, and the affected indexes.
pub type Flagging = (
    Vec<IndexCollation>,
    (CollationVersion, CollationVersion),
    Vec<(u64, Change)>,
);

/// Scene 4: indexes recorded on several collations. Index 2's recorded version is from an older table (its hash
/// is changed here to stand in for one), and index 5 names a collation that no longer resolves. Returns the
/// recorded indexes, the versions of `nb` and `no`, and the affected indexes.
pub fn version_flagging() -> Flagging {
    let v = |n: &str| {
        Collation::resolve(n)
            .map(|c| c.version())
            .expect("a shipped collation")
    };
    let older = CollationVersion {
        tables: v("sv").tables ^ 0x5eed,
        ..v("sv")
    };
    let recorded = vec![
        IndexCollation {
            index: 1,
            name: "de-u-co-phonebk".into(),
            version: v("de-u-co-phonebk"),
        },
        IndexCollation {
            index: 2,
            name: "sv".into(),
            version: older,
        },
        IndexCollation {
            index: 3,
            name: "nb".into(),
            version: v("no"),
        },
        IndexCollation {
            index: 4,
            name: "Finnish_Swedish_CI_AS".into(),
            version: v("Finnish_Swedish_CI_AS"),
        },
        IndexCollation {
            index: 5,
            name: "fr-CA".into(),
            version: v("fr"),
        },
    ];
    let flagged = affected(&recorded);
    (recorded, (v("nb"), v("no")), flagged)
}

/// CrossQL's identifier rule, `[\p{ID_Start}\p{Pc}] [\p{ID_Continue}]*` (`crossql-1.ebnf`), over the whole of `s`:
/// `Ok(())`, or the first character that breaks it, as `(character index, character)`.
pub fn identifier(s: &str) -> Result<(), (usize, char)> {
    for (i, c) in s.chars().enumerate() {
        let ok = if i == 0 {
            ident::is_id_start(c) || ident::is_pc(c)
        } else {
            ident::is_id_continue(c)
        };
        if !ok {
            return Err((i, c));
        }
    }
    if s.is_empty() {
        return Err((0, '\0'));
    }
    Ok(())
}

fn verdict(r: Result<(), (usize, char)>) -> String {
    match r {
        Ok(()) => "identifier".into(),
        Err((i, c)) => format!("stops at char {i}, U+{:04X}", c as u32),
    }
}

/// Scene 5's tokens: label, token, and what UAX 31's classes give. Each expected value is from
/// `DerivedCoreProperties.txt` (ID_Start, ID_Continue, and their derivations in its comments) and `UnicodeData.txt`
/// (General_Category).
pub const IDENTIFIERS: [(&str, &str, &str); 11] = [
    ("ASCII with _", "customer_id", "identifier"),
    ("starts with Pc _", "_private", "identifier"),
    ("starts with Pc U+203F", "\u{203F}tie", "identifier"),
    ("Latin-1 letters", "Größe", "identifier"),
    ("Greek", "ΣΤΟΙΧΕΙΟ", "identifier"),
    ("Han", "名前", "identifier"),
    ("combining mark (Mn)", "cafe\u{301}", "identifier"),
    ("U+00B7 continues", "l\u{B7}l", "identifier"),
    ("digit first (Nd)", "1st", "stops at char 0, U+0031"),
    ("hyphen (Pd)", "order-line", "stops at char 5, U+002D"),
    (
        "combining mark first",
        "\u{301}x",
        "stops at char 0, U+0301",
    ),
];

/// Scene 5, part 1: each token of [`IDENTIFIERS`] checked with `crossdb_unicode::ident`.
pub fn identifiers() -> Vec<Row> {
    IDENTIFIERS
        .iter()
        .map(|&(label, token, expected)| row(label, token, verdict(identifier(token)), expected))
        .collect()
}

/// Scene 5, part 2's characters: label, character, and its four identifier properties as `DerivedCoreProperties.txt`
/// lists them. UAX #31 section 5.1 removes these from the XID properties so identifiers stay closed under NFKC.
pub const XID_DIFFERENCES: [(&str, char, &str); 3] = [
    (
        "GREEK YPOGEGRAMMENI",
        '\u{037A}',
        "ID_Start y  XID_Start n  ID_Continue y  XID_Continue n",
    ),
    (
        "THAI CHARACTER SARA AM",
        '\u{0E33}',
        "ID_Start y  XID_Start n  ID_Continue y  XID_Continue y",
    ),
    (
        "LATIN SMALL LETTER A",
        'a',
        "ID_Start y  XID_Start y  ID_Continue y  XID_Continue y",
    ),
];

/// Scene 5, part 2: the four identifier properties of each character of [`XID_DIFFERENCES`].
pub fn xid_differences() -> Vec<Row> {
    let yn = |b: bool| if b { "y" } else { "n" };
    XID_DIFFERENCES
        .iter()
        .map(|&(label, c, expected)| {
            let output = format!(
                "ID_Start {}  XID_Start {}  ID_Continue {}  XID_Continue {}",
                yn(ident::is_id_start(c)),
                yn(ident::is_xid_start(c)),
                yn(ident::is_id_continue(c)),
                yn(ident::is_xid_continue(c))
            );
            row(label, &c.to_string(), output, expected)
        })
        .collect()
}

/// One line of scene 5, part 3: a property, how many Unicode scalar values the function says have it, and how many
/// code points the UCD says have it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyCount {
    pub property: &'static str,
    pub function: usize,
    pub ucd: usize,
}

/// Scene 5, part 3: every Unicode scalar value (U+0000 to U+10FFFF without the surrogates) through each function,
/// counted against the totals the UCD gives: the `# Total code points` lines of `DerivedCoreProperties.txt`, and
/// the `Pc` rows of `UnicodeData.txt`. The per-code-point comparison is `crossdb-unicode`'s `tests/ident_data.rs`.
pub fn property_counts(ucd_dir: &Path) -> Result<Vec<PropertyCount>, String> {
    let read = |name: &str| {
        std::fs::read_to_string(ucd_dir.join(name))
            .map_err(|e| format!("reading {}: {e}", ucd_dir.join(name).display()))
    };
    let derived = read("DerivedCoreProperties.txt")?;
    let total = |property: &str| -> Result<usize, String> {
        let header = format!("# Derived Property: {property}");
        let start = derived
            .lines()
            .position(|l| l.trim() == header)
            .ok_or_else(|| format!("no {property} in DerivedCoreProperties.txt"))?;
        derived
            .lines()
            .skip(start)
            .find_map(|l| l.strip_prefix("# Total code points: "))
            .and_then(|n| n.trim().parse().ok())
            .ok_or_else(|| format!("no total for {property}"))
    };
    let pc_rows = read("UnicodeData.txt")?
        .lines()
        .filter(|l| l.split(';').nth(2) == Some("Pc"))
        .count();
    let count = |f: fn(char) -> bool| {
        (0..=0x10_FFFFu32)
            .filter_map(char::from_u32)
            .filter(|&c| f(c))
            .count()
    };
    Ok(vec![
        PropertyCount {
            property: "ID_Start",
            function: count(ident::is_id_start),
            ucd: total("ID_Start")?,
        },
        PropertyCount {
            property: "ID_Continue",
            function: count(ident::is_id_continue),
            ucd: total("ID_Continue")?,
        },
        PropertyCount {
            property: "XID_Start",
            function: count(ident::is_xid_start),
            ucd: total("XID_Start")?,
        },
        PropertyCount {
            property: "XID_Continue",
            function: count(ident::is_xid_continue),
            ucd: total("XID_Continue")?,
        },
        PropertyCount {
            property: "Pc",
            function: count(ident::is_pc),
            ucd: pc_rows,
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_rows_match_the_standard() {
        for r in case_rules() {
            assert!(
                r.ok(),
                "{}: {:?} -> {:?}, expected {:?}",
                r.label,
                r.input,
                r.output,
                r.expected
            );
        }
    }

    #[test]
    fn segmentation_keeps_clusters_together() {
        let (g, w, s) = segmentation();
        assert!(g.contains(&"👨‍👩‍👧".to_string()), "{g:?}");
        assert!(g.contains(&"🇸🇪".to_string()), "{g:?}");
        assert!(
            g.contains(&"स्ते".to_string()) || g.contains(&"स्".to_string()),
            "{g:?}"
        );
        assert!(
            w.contains(&"Smith".to_string()) && w.contains(&"नमस्ते".to_string()),
            "{w:?}"
        );
        assert_eq!(s.len(), 3, "{s:?}");
        assert_eq!(s[0], "Mr. ");
    }

    #[test]
    fn break_tests_pass() {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/unicode/18.0.0/ucd/auxiliary");
        let (p, t) = break_test(
            &dir.join("GraphemeBreakTest.txt"),
            segment::grapheme_boundaries,
        )
        .unwrap();
        assert!(t > 0 && p == t, "{p}/{t}");
    }

    #[test]
    fn names_resolve_and_reject() {
        let all = names();
        assert!(all[..NAMES.len()].iter().all(|(_, r)| r.is_ok()), "{all:?}");
        assert!(
            all[NAMES.len()..].iter().all(|(_, r)| r.is_err()),
            "{all:?}"
        );
        assert_eq!(all[0].1.as_ref().unwrap().0, "de-AT-u-co-phonebk-ks-level1");
        assert_eq!(all[3].1.as_ref().unwrap().0, "de-DE-u-ks-level1");
        assert_eq!(all[8].1.as_ref().unwrap().0, "Latin1_General_BIN2");
    }

    #[test]
    fn flags_exactly_the_changed_indexes() {
        let (_, (nb, no), flagged) = version_flagging();
        assert_eq!(nb, no);
        let ids: Vec<u64> = flagged.iter().map(|f| f.0).collect();
        assert_eq!(ids, vec![2, 5]);
    }

    #[test]
    fn identifier_rows_match_the_standard() {
        for r in identifiers() {
            assert!(
                r.ok(),
                "{}: {:?} -> {:?}, expected {:?}",
                r.label,
                r.input,
                r.output,
                r.expected
            );
        }
        assert!(identifier("").is_err());
    }

    #[test]
    fn property_counts_match_the_ucd() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/unicode/18.0.0/ucd");
        let counts = property_counts(&dir).unwrap();
        assert_eq!(counts.len(), 5);
        for c in &counts {
            assert_eq!(c.function, c.ucd, "{}", c.property);
        }
        assert_eq!(counts[4].ucd, 10);
    }

    #[test]
    fn xid_rows_match_the_standard() {
        for r in xid_differences() {
            assert!(
                r.ok(),
                "{}: {:?}, expected {:?}",
                r.label,
                r.output,
                r.expected
            );
        }
    }
}
