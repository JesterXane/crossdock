//! SQL Server Windows collation names as aliases of CrossDB collations.
//!
//! Grammar (Microsoft Learn, "Windows collation name (Transact-SQL)"):
//!
//! ```text
//! <CollationDesignator>_<ComparisonStyle>
//! <ComparisonStyle> ::= { <CaseSensitivity>_<AccentSensitivity> [_<KanatypeSensitive>] [_<WidthSensitive>]
//!                         [_<VariationSelectorSensitive>] } | { _UTF8 } | { _BIN | _BIN2 }
//! ```
//!
//! with a version number after the designator (none for version 80, then 90, 100, 140), and the `_SC` and
//! `_UTF8` suffixes of "Collation and Unicode support" (for example `Latin1_General_100_CI_AS_SC_UTF8`).
//!
//! Decisions (approved 2026-12-08, recorded in JAM-751):
//! - the flags are kept exactly ([`SqlSensitivity`]), through CrossDB options (wiki CrossDB-Sort-Key-Format, "SQL
//!   Server names");
//! - every version maps to CrossDB's current tables (Unicode 18.0.0, CLDR 49), not Microsoft's version tables;
//! - `_BIN` and `_BIN2` both map to code point order; `_BIN`'s legacy order (the first character compared as a
//!   UTF-16 code unit, then bytes) is not reproduced;
//! - `_SC` and `_UTF8` are accepted and change nothing: CrossDB is always UTF-8 and covers every code point;
//! - designators map to the shipped CLDR collations listed in [`DESIGNATORS`].
//!
//! CrossDB extensions (approved 2026-12-09, after JAM-947's independent review): every designator takes every
//! version and every flag combination of the grammar above, including combinations SQL Server rejects. Microsoft
//! Learn, "Collation and Unicode support": `_VSS` exists only on `Japanese_Bushu_Kakusu_140` and
//! `Japanese_XJIS_140`; `_UTF8` cannot be applied to a collation without `_SC` or `_VSS` support, nor to `_BIN`.
//! So `Latin1_General_CI_AS_VSS`, `Latin1_General_CI_AS_UTF8` and `Latin1_General_BIN_UTF8` resolve here but not
//! in SQL Server. The CrossDB SQL Reference wiki page lists them.
//!
//! Matching is ASCII case-insensitive. The canonical name uses Microsoft's spelling of the designator and drops
//! the version, `_SC` and `_UTF8`, since none of them changes the order; `_BIN` becomes `_BIN2`.

use super::{Base, Collation, Error, SqlSensitivity, tailoring, tailoring_settings};

/// SQL Server designator, CLDR locale, CLDR collation type. `None` is the CLDR root order.
pub const DESIGNATORS: [(&str, Option<(&str, &str)>); 11] = [
    ("Latin1_General", None),
    ("German_PhoneBook", Some(("de", "phonebook"))),
    ("Finnish_Swedish", Some(("sv", "standard"))),
    ("Modern_Spanish", Some(("es", "standard"))),
    ("French", Some(("fr", "standard"))),
    ("Polish", Some(("pl", "standard"))),
    ("Turkish", Some(("tr", "standard"))),
    ("Czech", Some(("cs", "standard"))),
    ("Norwegian", Some(("no", "standard"))),
    ("Danish_Norwegian", Some(("da", "standard"))),
    ("Danish_Greenlandic", Some(("da", "standard"))),
];

const VERSIONS: [&str; 3] = ["90", "100", "140"];

/// Parses a SQL Server name. `None` if `name` does not start with a known designator followed by `_`, so the
/// caller can try BCP 47; `Some(Err)` if it does but the rest is malformed.
pub fn parse(name: &str) -> Option<Result<Collation, Error>> {
    let (designator, target, rest) = DESIGNATORS
        .iter()
        // Longest first, so `Danish_Norwegian` is not taken for a shorter designator.
        .filter_map(|&(d, t)| {
            let head = name.get(..d.len())?;
            let rest = name.get(d.len()..)?.strip_prefix('_')?;
            head.eq_ignore_ascii_case(d).then_some((d, t, rest))
        })
        .max_by_key(|(d, _, _)| d.len())?;
    Some(resolve(name, designator, target, rest))
}

fn resolve(
    name: &str,
    designator: &str,
    target: Option<(&str, &str)>,
    rest: &str,
) -> Result<Collation, Error> {
    let fail = |reason: &str| Error::new(name, reason);
    let upper = rest.to_ascii_uppercase();
    let mut parts: Vec<&str> = upper.split('_').collect();
    if parts.first().is_some_and(|p| p.is_empty()) {
        return Err(fail("empty part between underscores"));
    }
    if parts.first().is_some_and(|p| VERSIONS.contains(p)) {
        parts.remove(0);
    } else if parts
        .first()
        .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(fail("unknown version; known: none (80), 90, 100, 140"));
    }
    if parts.last() == Some(&"UTF8") {
        parts.pop();
    }
    let base_tailoring = match target {
        None => None,
        Some((locale, kind)) => Some(
            tailoring(locale, kind).ok_or_else(|| fail("designator's collation is not shipped"))?,
        ),
    };
    if matches!(parts.as_slice(), ["BIN"] | ["BIN2"]) {
        return Ok(Collation {
            name: format!("{designator}_BIN2"),
            base: Base::CodePoint,
            settings: Default::default(),
            sql: None,
        });
    }
    let mut it = parts.into_iter().peekable();
    let case = match it.next() {
        Some("CI") => false,
        Some("CS") => true,
        _ => {
            return Err(fail(
                "expected CI or CS (or BIN, BIN2) after the designator and version",
            ));
        }
    };
    let accent = match it.next() {
        Some("AI") => false,
        Some("AS") => true,
        _ => return Err(fail("expected AI or AS after CI or CS")),
    };
    let mut flag = |s: &str| {
        let present = it.peek() == Some(&s);
        if present {
            it.next();
        }
        present
    };
    let kana = flag("KS");
    let width = flag("WS");
    let variation_selectors = flag("VSS");
    flag("SC");
    if let Some(extra) = it.next() {
        return Err(fail(&format!(
            "unexpected _{extra}; the order is CI|CS, AI|AS, KS, WS, VSS, SC, UTF8"
        )));
    }
    let sensitivity = SqlSensitivity {
        case,
        accent,
        kana,
        width,
        variation_selectors,
    };
    let mut canonical = format!(
        "{designator}_{}_{}",
        if case { "CS" } else { "CI" },
        if accent { "AS" } else { "AI" }
    );
    for (on, suffix) in [(kana, "_KS"), (width, "_WS"), (variation_selectors, "_VSS")] {
        if on {
            canonical.push_str(suffix);
        }
    }
    Ok(Collation {
        name: canonical,
        base: Base::Cldr(base_tailoring),
        settings: tailoring_settings(base_tailoring),
        sql: Some(sensitivity),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Collation {
        parse(s)
            .expect("a SQL Server name")
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn flags_and_canonical_names() {
        let c = ok("Latin1_General_100_CI_AS_SC_UTF8");
        assert_eq!(c.name, "Latin1_General_CI_AS");
        assert_eq!(c.base, Base::Cldr(None));
        assert_eq!(
            c.sql,
            Some(SqlSensitivity {
                case: false,
                accent: true,
                kana: false,
                width: false,
                variation_selectors: false
            })
        );
        let k = ok("finnish_swedish_140_cs_ai_ks_ws_vss");
        assert_eq!(k.name, "Finnish_Swedish_CS_AI_KS_WS_VSS");
        let s = k.sql.unwrap();
        assert!(s.case && !s.accent && s.kana && s.width && s.variation_selectors);
        assert!(matches!(k.base, Base::Cldr(Some(t)) if t.locale == "sv"));
    }

    #[test]
    fn designators() {
        assert!(
            matches!(ok("Danish_Norwegian_CI_AS").base, Base::Cldr(Some(t)) if t.locale == "da")
        );
        assert!(
            matches!(ok("Danish_Greenlandic_100_CI_AS").base, Base::Cldr(Some(t)) if t.locale == "da")
        );
        assert!(matches!(ok("Norwegian_100_CI_AS").base, Base::Cldr(Some(t)) if t.locale == "no"));
        assert!(
            matches!(ok("German_PhoneBook_CI_AS").base, Base::Cldr(Some(t)) if t.kind == "phonebook")
        );
        // Danish keeps its own CLDR setting.
        assert_eq!(
            ok("Danish_Norwegian_CI_AS").settings.case_first,
            super::super::CaseFirst::Upper
        );
    }

    #[test]
    fn binary() {
        for n in [
            "Latin1_General_BIN",
            "Latin1_General_100_BIN2",
            "Latin1_General_100_BIN2_UTF8",
        ] {
            let c = ok(n);
            assert_eq!(c.base, Base::CodePoint, "{n}");
            assert_eq!(c.name, "Latin1_General_BIN2");
        }
    }

    #[test]
    fn rejections_and_fallthrough() {
        assert!(parse("de-u-co-phonebk").is_none());
        assert!(parse("Latin1_General").is_none());
        assert!(parse("Latin1_General_80_CI_AS").unwrap().is_err());
        assert!(parse("Latin1_General_CI").unwrap().is_err());
        assert!(
            parse("Latin1_General_CI_AS_WS_KS").unwrap().is_err(),
            "flags out of order"
        );
        assert!(parse("Latin1_General_CI_AS_XX").unwrap().is_err());
        let empty = parse("Latin1_General__CI_AS").unwrap().unwrap_err();
        assert!(empty.reason.contains("empty"), "{empty}");
    }

    #[test]
    fn extensions_sql_server_rejects_are_accepted() {
        // Approved 2026-12-09: kept as documented CrossDB extensions.
        for name in [
            "Latin1_General_CI_AS_VSS",
            "Latin1_General_CI_AS_UTF8",
            "Latin1_General_BIN_UTF8",
            "Latin1_General_140_CI_AS",
        ] {
            assert!(parse(name).unwrap().is_ok(), "{name}");
        }
    }
}
