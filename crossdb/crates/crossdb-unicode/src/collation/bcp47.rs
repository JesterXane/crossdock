//! BCP 47 collation names: a language, an optional region, and Unicode `-u-` collation keys.
//!
//! Syntax: UTS 35 Part 1, "Unicode Language and Locale Identifiers" (`unicode_locale_id`). Subtags are separated
//! by `-` (or `_`, which UTS 35 also accepts) and are case-insensitive. Accepted, approved for DB 24 (2026-12-08):
//! - languages: `und` (CLDR root; `root` is an alias) and the shipped languages cs, da, de, es, fr, nb, no, pl, sv,
//!   tr;
//! - an optional region (two letters or three digits): resolved by CLDR inheritance, so `de-AT` uses CLDR's
//!   `de_AT` data and `de-CH` uses `de`'s; a region whose CLDR data needs an unsupported setting (`fr-CA`, which
//!   sets backwards secondary weights) is rejected;
//! - keys, with the canonical values of CLDR `common/bcp47/collation.xml` (an LDML alias such as `ks-primary`
//!   is rejected, naming the canonical value): `co` (`standard`, `phonebk` where
//!   shipped, `ducet` with `und` only), `ka`, `kc`, `kf`, `kn`, `ks`.
//!
//! Rejected with a reason: script and variant subtags, extensions other than `-u-`, private use, `-u-` attributes,
//! keys that are not collation keys, the unsupported collation keys `kb`, `kh`, `kk`, `kr`, `kv` and `vt`, and
//! repeated keys.
//!
//! The canonical form (UTS 35 Part 1, "Canonical Unicode Locale Identifiers"): lowercase language, uppercase
//! region, keys in alphabetical order, canonical values, and the value `true` omitted.

use super::{
    Alternate, Base, CaseFirst, Collation, Error, Settings, Strength, tailoring, tailoring_settings,
};

/// The shipped languages, besides `und`.
const LANGUAGES: [&str; 10] = ["cs", "da", "de", "es", "fr", "nb", "no", "pl", "sv", "tr"];

/// Applies one canonical key and value to `settings`. `Err` names the problem.
pub(super) fn apply(settings: &mut Settings, key: &str, value: &str) -> Result<(), String> {
    let flag = |v: &str| match v {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("{key} must be true or false, not {v:?}")),
    };
    match key {
        "ks" => {
            settings.strength = match value {
                "level1" => Strength::Primary,
                "level2" => Strength::Secondary,
                "level3" => Strength::Tertiary,
                "level4" => Strength::Quaternary,
                "identic" => Strength::Identical,
                _ => {
                    return Err(format!(
                        "ks must be level1 to level4 or identic, not {value:?}"
                    ));
                }
            }
        }
        "ka" => {
            settings.alternate = match value {
                "noignore" => Alternate::NonIgnorable,
                "shifted" => Alternate::Shifted,
                _ => return Err(format!("ka must be noignore or shifted, not {value:?}")),
            }
        }
        "kf" => {
            settings.case_first = match value {
                "upper" => CaseFirst::Upper,
                "lower" => CaseFirst::Lower,
                "false" => CaseFirst::Off,
                _ => return Err(format!("kf must be upper, lower or false, not {value:?}")),
            }
        }
        "kc" => settings.case_level = flag(value)?,
        "kn" => settings.numeric = flag(value)?,
        _ => return Err(format!("unknown key {key}")),
    }
    Ok(())
}

/// The canonical value of an alias in CLDR `common/bcp47/collation.xml` (`alias` attributes). The aliases are the
/// older LDML keyword names; only canonical values are accepted in a tag, and an alias gets an error naming the
/// canonical value. Only aliases that can reach here are listed: a value must be 3 to 8 characters to be read as a
/// value (a 2-character subtag is a key, so `no` is never a value), and `phonebook` is 9.
fn alias_of(key: &str, value: &str) -> Option<&'static str> {
    Some(match (key, value) {
        ("kc" | "kn" | "kb" | "kh" | "kk", "yes") => "true",
        ("ks", "primary") => "level1",
        ("ks", "tertiary") => "level3",
        _ => return None,
    })
}

fn is_alpha(s: &str, lengths: std::ops::RangeInclusive<usize>) -> bool {
    lengths.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic())
}

fn is_alphanum(s: &str, lengths: std::ops::RangeInclusive<usize>) -> bool {
    lengths.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Parses and resolves a BCP 47 collation name.
pub fn parse(name: &str) -> Result<Collation, Error> {
    let fail = |reason: String| Error::new(name, reason);
    let lower = name.to_ascii_lowercase();
    let subtags: Vec<&str> = lower.split(['-', '_']).collect();
    if subtags.iter().any(|s| s.is_empty()) {
        return Err(fail("empty subtag".into()));
    }
    let mut it = subtags.iter().copied().peekable();
    let language = match it.next() {
        Some("root" | "und") => "und",
        Some(l) if LANGUAGES.contains(&l) => l,
        Some(l) if is_alpha(l, 2..=3) || is_alpha(l, 5..=8) => {
            return Err(fail(format!(
                "language {l:?} has no shipped collation; shipped: und, {}",
                LANGUAGES.join(", ")
            )));
        }
        _ => return Err(fail("not a BCP 47 language tag".into())),
    };
    let mut region = None;
    if let Some(&s) = it.peek() {
        if is_alpha(s, 4..=4) {
            return Err(fail(format!("script subtag {s:?} is not supported")));
        }
        if is_alpha(s, 2..=2) || (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit())) {
            region = Some(s.to_ascii_uppercase());
            it.next();
        }
    }
    let mut keys: Vec<(String, String)> = Vec::new();
    match it.next() {
        None => {}
        Some("u") => {
            let mut current: Option<(String, Vec<String>)> = None;
            let mut first = true;
            for s in it.by_ref() {
                let is_key = s.len() == 2
                    && s.as_bytes()[0].is_ascii_alphanumeric()
                    && s.as_bytes()[1].is_ascii_alphabetic();
                if is_key {
                    if let Some((k, v)) = current.take() {
                        keys.push((k, v.join("-")));
                    }
                    current = Some((s.to_string(), Vec::new()));
                } else if is_alphanum(s, 3..=8) {
                    match current.as_mut() {
                        Some((_, values)) => values.push(s.to_string()),
                        None if first => {
                            return Err(fail(format!("-u- attribute {s:?} is not supported")));
                        }
                        None => unreachable!(),
                    }
                } else if s.len() == 1 {
                    return Err(fail(format!(
                        "extension -{s}- is not supported; only -u- collation keys are"
                    )));
                } else {
                    return Err(fail(format!("malformed subtag {s:?}")));
                }
                first = false;
            }
            match current {
                Some((k, v)) => keys.push((k, v.join("-"))),
                None => return Err(fail("empty -u- extension".into())),
            }
        }
        Some(s) if s.len() == 1 => {
            return Err(fail(format!(
                "extension -{s}- is not supported; only -u- collation keys are"
            )));
        }
        // A variant is 5 to 8 alphanumerics, or 4 starting with a digit (BCP 47, section 2.1).
        Some(s) if is_alphanum(s, 5..=8) || (s.len() == 4 && s.as_bytes()[0].is_ascii_digit()) => {
            return Err(fail(format!("variant subtag {s:?} is not supported")));
        }
        Some(s) => {
            return Err(fail(format!(
                "subtag {s:?} is not valid here; after the language and region only -u- collation keys are"
            )));
        }
    }

    // Canonical values, `true` for a key with no value, and no repeated keys.
    let mut canonical: Vec<(String, String)> = Vec::new();
    for (k, v) in keys {
        if canonical.iter().any(|(c, _)| *c == k) {
            return Err(fail(format!("key {k} is repeated")));
        }
        if let Some(canonical) = alias_of(&k, &v) {
            return Err(fail(format!(
                "{k}-{v} is an LDML alias; use {k}-{canonical}"
            )));
        }
        let v = if v.is_empty() { "true".to_string() } else { v };
        match k.as_str() {
            "co" | "ka" | "kc" | "kf" | "kn" | "ks" => {}
            "kb" => {
                return Err(fail(
                    "kb (backwards secondary weights) is not supported".into(),
                ));
            }
            "kh" => {
                return Err(fail(
                    "kh (Hiragana quaternary, deprecated by CLDR) is not supported".into(),
                ));
            }
            "kk" => return Err(fail("kk (normalization setting) is not supported".into())),
            "kr" => return Err(fail("kr (script reordering) is not supported".into())),
            "kv" | "vt" => return Err(fail(format!("{k} (variable top) is not supported"))),
            _ => return Err(fail(format!("key {k} is not a collation key"))),
        }
        canonical.push((k, v));
    }
    canonical.sort();

    let co = canonical
        .iter()
        .find(|(k, _)| k == "co")
        .map_or("standard", |(_, v)| v.as_str());
    let base = match (language, co) {
        ("und", "ducet") => Base::Ducet,
        (_, "ducet") => return Err(fail("co-ducet is only available with und".into())),
        ("und", "standard") => Base::Cldr(None),
        (_, "standard" | "phonebk") => {
            let kind = if co == "phonebk" {
                "phonebook"
            } else {
                "standard"
            };
            let regional = region.as_ref().map(|r| format!("{language}_{r}"));
            let found = regional
                .as_deref()
                .filter(|l| super::TAILORINGS.iter().any(|t| t.locale == *l))
                .and_then(|l| tailoring(l, kind))
                .or_else(|| tailoring(language, kind));
            match found {
                Some(t) => {
                    if let Some(reason) = t.unsupported {
                        return Err(fail(format!(
                            "CLDR's {} collation is not supported: {reason}",
                            t.locale
                        )));
                    }
                    Base::Cldr(Some(t))
                }
                None => return Err(fail(format!("co-{co} is not shipped for {language}"))),
            }
        }
        _ => {
            return Err(fail(format!(
                "co-{co} is not shipped; shipped: standard, phonebk (de), ducet (und)"
            )));
        }
    };

    let mut settings = match base {
        Base::Cldr(t) => tailoring_settings(t),
        _ => Settings::default(),
    };
    for (k, v) in &canonical {
        if k != "co" {
            apply(&mut settings, k, v).map_err(fail)?;
        }
    }

    let mut out = language.to_string();
    if let Some(r) = &region {
        out.push('-');
        out.push_str(r);
    }
    if !canonical.is_empty() {
        out.push_str("-u");
        for (k, v) in &canonical {
            out.push('-');
            out.push_str(k);
            if v != "true" {
                out.push('-');
                out.push_str(v);
            }
        }
    }
    Ok(Collation {
        name: out,
        base,
        settings,
        sql: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> String {
        parse(s).unwrap_or_else(|e| panic!("{e}")).name
    }

    fn reason(s: &str) -> String {
        parse(s).unwrap_err().reason
    }

    #[test]
    fn canonical_form() {
        assert_eq!(
            name("DE_at-U-KS-Level1-CO-phonebk"),
            "de-AT-u-co-phonebk-ks-level1"
        );
        assert_eq!(name("root"), "und");
        assert_eq!(name("sv-u-kn"), "sv-u-kn");
        assert_eq!(name("sv-u-kn-true"), "sv-u-kn");
        assert_eq!(name("es-419"), "es-419");
    }

    #[test]
    fn bases_and_inheritance() {
        assert_eq!(parse("und-u-co-ducet").unwrap().base, Base::Ducet);
        assert_eq!(parse("und").unwrap().base, Base::Cldr(None));
        let at = parse("de-AT-u-co-phonebk").unwrap();
        assert!(matches!(at.base, Base::Cldr(Some(t)) if t.locale == "de_AT"));
        let ch = parse("de-CH-u-co-phonebk").unwrap();
        assert!(
            matches!(ch.base, Base::Cldr(Some(t)) if t.locale == "de" && t.kind == "phonebook")
        );
        // de_AT has no standard collation of its own; it inherits de's (root order).
        assert!(matches!(parse("de-AT").unwrap().base, Base::Cldr(Some(t)) if t.rules.is_empty()));
        let nb = parse("nb").unwrap();
        assert!(matches!(nb.base, Base::Cldr(Some(t)) if !t.rules.is_empty()));
    }

    #[test]
    fn settings() {
        let s = parse("sv-u-ka-shifted-kc-kf-lower-kn-ks-level4")
            .unwrap()
            .settings;
        assert_eq!(s.alternate, Alternate::Shifted);
        assert!(s.case_level && s.numeric);
        assert_eq!(s.case_first, CaseFirst::Lower);
        assert_eq!(s.strength, Strength::Quaternary);
        assert_eq!(parse("sv").unwrap().settings, Settings::default());
    }

    #[test]
    fn rejections() {
        assert!(reason("fr-CA").contains("backwards"));
        assert!(reason("en").contains("no shipped collation"));
        assert!(reason("de-Latn").contains("script"));
        assert!(reason("de-1996").contains("variant"));
        assert!(reason("de-AT-CH").contains("not valid here"));
        assert!(reason("de-fonipa").contains("variant"));
        assert!(reason("de-x-foo").contains("extension"));
        assert!(reason("de-u-kb").contains("backwards"));
        assert!(reason("de-u-kr-grek").contains("reordering"));
        assert!(reason("de-u-ca-gregory").contains("not a collation key"));
        assert!(reason("de-u-ks-level2-ks-level3").contains("repeated"));
        assert!(reason("de-u-ks-level9").contains("level1"));
        assert!(reason("sv-u-co-phonebk").contains("not shipped"));
        assert!(reason("de-u-co-ducet").contains("und"));
        assert!(reason("de-u-co-search").contains("not shipped"));
        assert!(reason("de--u").contains("empty"));
        assert!(reason("de-u-ks-primary").contains("use ks-level1"));
        assert!(reason("de-u-kn-yes").contains("use kn-true"));
        assert!(reason("de-u-attr-ks-level1").contains("attribute"));
    }
}
