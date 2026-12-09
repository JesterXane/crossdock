//! BCP 47 collation names: a language, an optional region, and Unicode `-u-` collation keys.
//!
//! Syntax: UTS 35 Part 1, "Unicode Language and Locale Identifiers" (`unicode_locale_id`). Subtags are separated
//! by `-` (or `_`, which UTS 35 also accepts) and are case-insensitive. Accepted, approved for DB 24 (2026-12-08):
//! - languages: `und` (CLDR root; `root` is an alias) and the shipped languages cs, da, de, es, fr, nb, no, pl, sv,
//!   tr;
//! - an optional region (two letters or three digits), canonicalized and validated with CLDR's data (an alias is
//!   replaced: `DD` becomes `DE`; a region not in `common/validity/region.xml` is rejected), then resolved by
//!   CLDR inheritance (`parentLocales`, else truncation), so `de-AT` uses CLDR's `de_AT` data, `de-CH` uses
//!   `de`'s and `es-AR` uses `es`'s through `es_419`; a region whose CLDR data needs an unsupported setting
//!   (`fr-CA`, which sets backwards secondary weights) is rejected. `root` takes no region;
//! - keys, with the values of CLDR `common/bcp47/collation.xml`; an LDML alias such as `ks-primary` is mapped to
//!   its canonical value: `co` (`standard`, `phonebk` where shipped, `ducet` with `und` only; a type the locale
//!   does not have in CLDR falls back to `standard`, UTS 35 Part 5), `ka`, `kc`, `kf`, `kn`, `ks`.
//!
//! Approved 2026-12-09 after JAM-947's independent review: region validation and inheritance, the type fallback
//! and alias mapping.
//!
//! Rejected with a reason: script and variant subtags, extensions other than `-u-`, private use, `-u-` attributes,
//! keys that are not collation keys, the unsupported collation keys `kb`, `kh`, `kk`, `kr`, `kv` and `vt`, and
//! repeated keys.
//!
//! The canonical form (UTS 35 Part 1, "Canonical Unicode Locale Identifiers"): lowercase language, uppercase
//! region, keys in alphabetical order, canonical values, and the value `true` omitted.

use super::{
    Alternate, Base, CaseFirst, Collation, Error, Settings, Strength, TAILORINGS, tailoring,
    tailoring_settings,
};
use crate::generated::locale::{
    AVAILABLE_TYPES, COLLATION_TYPES, LIKELY_REGIONS, PARENT_LOCALES, REGION_ALIASES, REGIONS,
    VALUE_ALIASES,
};

/// The value of a sorted `(key, value)` table.
fn lookup<V: Copy>(table: &[(&str, V)], key: &str) -> Option<V> {
    table
        .binary_search_by(|(k, _)| (*k).cmp(key))
        .ok()
        .map(|i| table[i].1)
}

/// The canonical region (UTS 35 Part 1, Annex C): an alias is replaced (`DD` becomes `DE`, `276` becomes `DE`);
/// an alias with several replacements takes the language's likely region if it is one of them, else the first
/// ("territory exception"). The result must be a region of `common/validity/region.xml`.
fn canonical_region(language: &str, region: &str) -> Result<String, String> {
    let region = match lookup(REGION_ALIASES, region) {
        None => region,
        Some([only]) => only,
        Some(list) => {
            let likely = lookup(LIKELY_REGIONS, language);
            likely
                .and_then(|l| list.iter().find(|r| **r == l))
                .unwrap_or(&list[0])
        }
    };
    if REGIONS.binary_search(&region).is_err() {
        return Err(format!(
            "region {region} is not a valid region (CLDR {} validity data)",
            super::CLDR_VERSION
        ));
    }
    Ok(region.to_string())
}

/// The shipped CLDR locale a name's language and region inherit their collations from: `language_REGION`, then
/// its parent locale (`parentLocales`, else truncation), up to the language (UTS 35 Part 1, "Parent Locales").
/// Every locale on the way that has CLDR collation data of its own is shipped (`crossdb/data/README.md`).
fn shipped_locale(language: &str, region: Option<&str>) -> String {
    let mut current = match region {
        Some(r) => format!("{language}_{r}"),
        None => return language.to_string(),
    };
    while current != language {
        if TAILORINGS.iter().any(|t| t.locale == current) {
            return current;
        }
        current = match lookup(PARENT_LOCALES, &current) {
            Some(p) => p.to_string(),
            None => match current.rfind('_') {
                Some(at) => current[..at].to_string(),
                None => return language.to_string(),
            },
        };
    }
    current
}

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
        Some("root") if subtags.len() > 1 && !matches!(subtags[1], "u" | "x") => {
            return Err(fail(
                "root is CLDR's root locale and takes no region or other subtags; use und".into(),
            ));
        }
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
            region = Some(canonical_region(language, &s.to_ascii_uppercase()).map_err(fail)?);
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
        // LDML value aliases map to their canonical value (UTS 35 Part 1, Annex C): `ks-primary` is `ks-level1`.
        let v = match VALUE_ALIASES
            .iter()
            .find(|(key, alias, _)| *key == k && *alias == v)
        {
            Some((_, _, canonical)) => canonical.to_string(),
            None => v,
        };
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
    // UTS 35 Part 5, "Collation Element": a type the locale does not have, even by inheritance, falls back to the
    // default type ("'da/phonebook' resolves to 'da/standard'"). A type CLDR has for the locale but CrossDB does
    // not ship is rejected. `ducet` is the plain DUCET order, offered with `und` only (approved for DB 24).
    let kind = lookup(COLLATION_TYPES, co)
        .ok_or_else(|| fail(format!("co-{co} is not a CLDR collation type")))?;
    let base = if co == "ducet" {
        if language != "und" {
            return Err(fail("co-ducet is only available with und".into()));
        }
        Base::Ducet
    } else if language == "und" {
        let root = lookup(AVAILABLE_TYPES, "root").unwrap_or(&[]);
        if kind != "standard" && root.contains(&kind) {
            return Err(fail(format!(
                "co-{co} is in CLDR's root collation but is not shipped; shipped: standard, ducet"
            )));
        }
        Base::Cldr(None)
    } else {
        let locale = shipped_locale(language, region.as_deref());
        let available = lookup(AVAILABLE_TYPES, &locale).unwrap_or(&[]);
        let found = match tailoring(&locale, kind) {
            Some(t) => t,
            None if available.contains(&kind) => {
                return Err(fail(format!(
                    "co-{co} is in CLDR for {locale} but is not shipped"
                )));
            }
            None => tailoring(&locale, "standard")
                .ok_or_else(|| fail(format!("{locale} has no standard collation")))?,
        };
        if let Some(reason) = found.unsupported {
            return Err(fail(format!(
                "CLDR's {} collation is not supported: {reason}",
                found.locale
            )));
        }
        Base::Cldr(Some(found))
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
    fn missing_types_fall_back_to_standard() {
        // UTS 35 Part 5: sv has no phonebook collation, even by inheritance, so it resolves to sv's standard.
        let sv = parse("sv-u-co-phonebk").unwrap();
        assert_eq!(sv.name, "sv-u-co-phonebk");
        assert_eq!(sv.base, parse("sv").unwrap().base);
        assert_eq!(sv.version(), parse("sv").unwrap().version());
        assert_eq!(parse("und-u-co-phonebk").unwrap().base, Base::Cldr(None));
        // fr-CA's fallback is fr_CA's standard, which is unsupported.
        assert!(reason("fr-CA-u-co-phonebk").contains("backwards"));
    }

    #[test]
    fn aliases_map_to_canonical_values() {
        assert_eq!(name("de-u-ks-primary"), "de-u-ks-level1");
        assert_eq!(name("de-u-kn-yes"), "de-u-kn");
    }

    #[test]
    fn regions_are_validated_and_canonical() {
        assert_eq!(name("de-DD"), "de-DE");
        assert_eq!(name("de-276"), "de-DE");
        // CS (Serbia and Montenegro) is RS or ME; German's likely region (DE) is neither, so the first.
        assert_eq!(name("de-CS"), "de-RS");
        assert_eq!(name("und-DE"), "und-DE");
        assert_eq!(name("root-u-ks-level1"), "und-u-ks-level1");
        // es-AR inherits through es_419 (parentLocales), which has no collation data of its own, to es.
        assert!(matches!(parse("es-AR").unwrap().base, Base::Cldr(Some(t)) if t.locale == "es"));
        // An alias to a region with its own data uses that data.
        assert!(
            matches!(parse("de-040").unwrap().base, Base::Cldr(Some(t)) if t.locale == "de_AT")
        );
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
        assert!(reason("de-u-co-ducet").contains("und"));
        assert!(reason("de-u-co-search").contains("not shipped"));
        assert!(reason("de--u").contains("empty"));
        assert!(reason("es-u-co-trad").contains("not shipped"));
        assert!(reason("und-u-co-search").contains("not shipped"));
        assert!(reason("de-u-co-xyz").contains("not a CLDR collation type"));
        assert!(reason("de-ZY").contains("not a valid region"));
        assert!(reason("root-DE").contains("root"));
        assert!(reason("de-u-attr-ks-level1").contains("attribute"));
    }
}
