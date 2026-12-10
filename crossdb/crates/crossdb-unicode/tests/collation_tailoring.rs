//! The shipped CLDR 49 tailorings, checked against their own rules: for every relation `A op B` of a rule string
//! (UTS 35 Part 5, "Orderings"), B sorts after A and the first difference is at op's level. Plus well-known orders
//! of each language, checked by hand.
//!
//! The checks run with `kf-false`, because a rule's `<<<` states the tertiary order before case ordering is applied
//! (Danish sets `[caseFirst upper]`, which then puts `AA` before `aa`; that is checked separately).

#![forbid(unsafe_code)]

use std::cmp::Ordering;

use crossdb_unicode::collation::{Collation, TAILORINGS};

/// The level of the first difference between two keys: 1-based index of the first differing level segment.
fn diff_level(a: &[u8], b: &[u8]) -> Option<usize> {
    let sa: Vec<&[u8]> = a.split(|&x| x == 1).collect();
    let sb: Vec<&[u8]> = b.split(|&x| x == 1).collect();
    sa.iter().zip(&sb).position(|(x, y)| x != y).map(|i| i + 1)
}

/// The relations of a rule string: `(A, strength, B)`, with A including B's extension. Settings are skipped.
/// The shipped rules use only resets, `[before 1]`, `<`, `<<`, `<<<`, extensions and plain text, which this
/// reads; the generator's full parser (`crossdb-ucdgen`, rules.rs) has already accepted them.
fn relations(rules: &str) -> Vec<(String, u8, String, bool)> {
    let token_end = |s: &str| {
        s.find(|ch: char| ch.is_whitespace() || "&<=/[".contains(ch))
            .unwrap_or(s.len())
    };
    let mut out = Vec::new();
    let mut prev = String::new();
    let mut before = false;
    let mut in_reset = false;
    let mut rest = rules;
    while let Some(c) = rest.chars().next() {
        if c.is_whitespace() {
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if let Some(r) = rest.strip_prefix('[') {
            let end = r.find(']').unwrap();
            let inner = &r[..end];
            rest = &r[end + 1..];
            if inner == "before 1" {
                before = true;
            }
            continue;
        }
        if in_reset {
            let e = token_end(rest);
            prev = rest[..e].to_string();
            rest = &rest[e..];
            in_reset = false;
            continue;
        }
        if let Some(r) = rest.strip_prefix('&') {
            let r = r.trim_start();
            if r.starts_with('[') {
                rest = r;
                in_reset = true;
                continue;
            }
            let e = token_end(r);
            prev = r[..e].to_string();
            rest = &r[e..];
            continue;
        }
        let level = rest.chars().take_while(|&ch| ch == '<').count();
        assert!(level > 0, "unexpected rule text {rest:?}");
        let r = rest[level..].trim_start();
        let e = token_end(r);
        let string = r[..e].to_string();
        rest = &r[e..];
        let mut a = prev.clone();
        if let Some(r) = rest.trim_start().strip_prefix('/') {
            let r = r.trim_start();
            let e = token_end(r);
            a.push_str(&r[..e]);
            rest = &r[e..];
        }
        out.push((a, level as u8, string.clone(), before));
        before = false;
        prev = string;
    }
    out
}

fn name(locale: &str, kind: &str) -> String {
    let tag = locale.replace('_', "-");
    let co = if kind == "phonebook" {
        "-co-phonebk"
    } else {
        ""
    };
    format!("{tag}-u{co}-kf-false")
}

#[test]
fn every_rule_relation_holds() {
    let mut checked = 0;
    for t in TAILORINGS
        .iter()
        .filter(|t| t.unsupported.is_none() && !t.rules.is_empty())
    {
        let collation = Collation::resolve(&name(t.locale, t.kind)).unwrap();
        for (a, level, b, before) in relations(t.rules) {
            let (ka, kb) = (
                collation.sort_key(&a).unwrap(),
                collation.sort_key(&b).unwrap(),
            );
            // `&[before 1] X < Y` puts Y before X, at the primary level.
            let (lo, hi) = if before { (&kb, &ka) } else { (&ka, &kb) };
            assert!(
                lo < hi,
                "{} {}: {a:?} <{level} {b:?} (before: {before})",
                t.locale,
                t.kind
            );
            assert_eq!(
                diff_level(lo, hi),
                Some(level as usize),
                "{} {}: {a:?} <{level} {b:?}: wrong level",
                t.locale,
                t.kind
            );
            checked += 1;
        }
    }
    assert!(checked > 100, "only {checked} relations");
}

fn sorted(name: &str, words: &[&str]) {
    let c = Collation::resolve(name).unwrap();
    for w in words.windows(2) {
        assert_eq!(
            c.compare(w[0], w[1]),
            Ordering::Less,
            "{name}: {:?} < {:?}",
            w[0],
            w[1]
        );
    }
}

#[test]
fn language_orders() {
    // Swedish: å, ä, ö are letters after z; w and v differ at the primary level.
    sorted("sv", &["zebra", "ål", "äng", "öra"]);
    sorted("und", &["äng", "zebra"]);
    // German phonebook: ä sorts as ae.
    sorted("de-u-co-phonebk", &["Mueller", "Müller", "Muff"]);
    sorted("de", &["Muff", "Müller", "Mullet"]);
    // Spanish: ñ is a letter after n.
    sorted("es", &["nube", "ñu", "oso"]);
    // Turkish: dotless ı before i; ç after c.
    sorted("tr", &["ılık", "ilik"]);
    sorted("tr", &["cam", "çam", "dam"]);
    // Czech: ch is a letter after h.
    sorted("cs", &["hrad", "chata", "id"]);
    // Polish: ł after l.
    sorted("pl", &["lato", "łata", "mama"]);
    // Danish and Norwegian: æ, ø, å after z; aa sorts as å.
    sorted("da", &["zoo", "æble", "øl", "ål", "aal"]);
    sorted("nb", &["zoo", "æble", "øl", "ål"]);
    // Danish sets caseFirst upper: AA, Aa, aa.
    sorted("da", &["AA", "Aa", "aa"]);
    sorted("da-u-kf-false", &["aa", "Aa", "AA"]);
}

#[test]
fn strengths_and_settings() {
    let eq = |name: &str, a: &str, b: &str| {
        assert_eq!(
            Collation::resolve(name).unwrap().compare(a, b),
            Ordering::Equal,
            "{name}: {a:?} = {b:?}"
        );
    };
    let lt = |name: &str, a: &str, b: &str| {
        assert_eq!(
            Collation::resolve(name).unwrap().compare(a, b),
            Ordering::Less,
            "{name}: {a:?} < {b:?}"
        );
    };
    eq("und-u-ks-level1", "Résumé", "resume");
    lt("und-u-ks-level2", "resume", "résumé");
    eq("und-u-ks-level2", "Résumé", "résumé");
    lt("und", "résumé", "Résumé");
    // NFC and NFD are canonically equivalent, so they are equal even at the identical level.
    eq("und-u-ks-identic", "\u{E9}", "e\u{301}");
    // Shifted ignores punctuation at levels 1-3.
    eq("und-u-ka-shifted", "co-op", "coop");
    // The hyphen's L4 weight is its primary, below the FFFF of a letter (UTS 10, Table 11).
    lt("und-u-ka-shifted-ks-level4", "co-op", "coop");
    // Case level: case matters, accents do not.
    eq("und-u-ks-level1-kc", "résumé", "resume");
    lt("und-u-ks-level1-kc", "resume", "Resume");
    lt("und-u-kf-upper", "Resume", "resume");
    lt("und-u-kf-lower", "resume", "Resume");
}

#[test]
fn sql_server_flags() {
    let cmp = |name: &str, a: &str, b: &str| Collation::resolve(name).unwrap().compare(a, b);
    assert_eq!(
        cmp("Latin1_General_CI_AI", "Résumé", "resume"),
        Ordering::Equal
    );
    assert_eq!(
        cmp("Latin1_General_CI_AS", "Résumé", "résumé"),
        Ordering::Equal
    );
    assert_ne!(
        cmp("Latin1_General_CI_AS", "resume", "résumé"),
        Ordering::Equal
    );
    assert_ne!(
        cmp("Latin1_General_CS_AI", "resume", "Resume"),
        Ordering::Equal
    );
    assert_eq!(
        cmp("Latin1_General_CS_AI", "resume", "résumé"),
        Ordering::Equal
    );
    // Case-insensitive removes tailored case distinctions too.
    assert_eq!(cmp("Czech_CI_AS_WS", "CHATA", "chata"), Ordering::Equal);
    assert_ne!(cmp("Czech_CS_AS_WS", "CHATA", "chata"), Ordering::Equal);
    // Width: fullwidth A equals A unless _WS.
    assert_eq!(
        cmp("Latin1_General_CS_AS_KS", "\u{FF21}", "A"),
        Ordering::Equal
    );
    assert_ne!(
        cmp("Latin1_General_CS_AS_KS_WS", "\u{FF21}", "A"),
        Ordering::Equal
    );
    // Kana: hiragana and katakana are equal unless _KS.
    assert_eq!(
        cmp("Latin1_General_CS_AS_WS", "\u{3042}", "\u{30A2}"),
        Ordering::Equal
    );
    assert_ne!(
        cmp("Latin1_General_CS_AS_KS_WS", "\u{3042}", "\u{30A2}"),
        Ordering::Equal
    );
    // Variation selectors count only with _VSS.
    assert_eq!(
        cmp("Latin1_General_CS_AS", "\u{845B}\u{E0100}", "\u{845B}"),
        Ordering::Equal
    );
    assert_ne!(
        cmp("Latin1_General_CS_AS_VSS", "\u{845B}\u{E0100}", "\u{845B}"),
        Ordering::Equal
    );
    // Binary names compare UTF-8 bytes.
    assert_eq!(cmp("Latin1_General_BIN2", "B", "a"), Ordering::Less);
}
