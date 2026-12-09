//! The DB 24a visual demo (JAM-947): four scenes over `crossdb-unicode`.
//!
//! 1. Case rules: language-specific and context-sensitive case mapping, and the three case-folding modes.
//! 2. Segmentation: one string split into UAX 29 graphemes, words and sentences, and the pass counts of the
//!    official break tests.
//! 3. Collation names: BCP 47 and SQL Server names resolved to their canonical form and settings, and rejected
//!    names with their reasons.
//! 4. Version flagging: the indexes whose recorded collation version no longer matches.
//!
//! Each scene returns its rows, so the tests check what the demo shows.
#![forbid(unsafe_code)]

use std::path::Path;

use crossdb_unicode::case::{self, CaseLanguage, FoldMode, FoldOptions};
use crossdb_unicode::collation::{
    Base, Collation, CollationVersion, IndexCollation, affected, version::Change,
};
use crossdb_unicode::segment;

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
}
