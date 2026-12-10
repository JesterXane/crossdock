//! The corpus generator: the UnicodeSet parser, every modern locale's exemplars, and reproducibility.
#![forbid(unsafe_code)]

use crossdb_unicode_tables::corpus::{self, parse_unicode_set};

#[test]
fn unicode_set_syntax() {
    assert_eq!(parse_unicode_set("[a b c]").unwrap(), ["a", "b", "c"]);
    assert_eq!(parse_unicode_set("[a-c]").unwrap(), ["a", "b", "c"]);
    assert_eq!(parse_unicode_set("[{ch} {dž}]").unwrap(), ["ch", "dž"]);
    assert_eq!(
        parse_unicode_set(r"[\u0301 \U0001F600]").unwrap(),
        ["\u{301}", "\u{1F600}"]
    );
    assert_eq!(parse_unicode_set(r"[\x{1F600}]").unwrap(), ["\u{1F600}"]);
    assert_eq!(
        parse_unicode_set(r"[\- \[ \] \{]").unwrap(),
        ["-", "[", "]", "{"]
    );
    assert_eq!(parse_unicode_set("[- ‐]").unwrap(), ["-", "‐"]);
    assert_eq!(parse_unicode_set("[]").unwrap(), Vec::<String>::new());
    assert!(parse_unicode_set("[[:L:]]").is_err());
    assert!(parse_unicode_set("a b").is_err());
    assert!(parse_unicode_set(r"[\q]").is_err());
    assert!(parse_unicode_set("[z-a]").is_err());
}

#[test]
fn every_modern_locale_has_exemplars() {
    let locales = corpus::modern_locales().unwrap();
    assert_eq!(locales.len(), 100, "CLDR 49 rates 100 locales modern");
    for (l, ex) in corpus::modern_exemplars().unwrap() {
        assert!(!ex.main.is_empty(), "{l}: empty main set");
        assert!(ex.main.iter().all(|e| !e.is_empty()), "{l}: empty element");
    }
}

#[test]
fn corpora_are_reproducible_and_mix_scripts() {
    let ex = corpus::modern_exemplars().unwrap();
    let a = corpus::mixed(42, 1 << 16, &ex);
    let b = corpus::mixed(42, 1 << 16, &ex);
    assert_eq!(a, b, "same seed, same corpus");
    assert_ne!(
        a,
        corpus::mixed(43, 1 << 16, &ex),
        "another seed, another corpus"
    );
    assert!(a.len() >= 1 << 16);
    for probe in ['a', 'а', 'α', 'ا', 'א', 'ক'] {
        // Latin, Cyrillic, Greek, Arabic, Hebrew and Bengali letters are all in the mixed corpus.
        assert!(a.contains(probe), "missing {probe}");
    }
    let ascii = corpus::ascii_heavy(42, 1 << 16, &ex);
    let share = ascii.bytes().filter(u8::is_ascii).count() as f64 / ascii.len() as f64;
    assert!(share > 0.8, "ASCII share {share}");
    for (_, l) in corpus::SCRIPTS {
        assert!(!corpus::single(1, 1 << 10, &ex, l).is_empty());
    }
    let u = corpus::uniform_assigned(1, 1 << 16).unwrap();
    assert!(
        u.chars().any(|c| c as u32 > 0xFFFF),
        "supplementary planes present"
    );
}
