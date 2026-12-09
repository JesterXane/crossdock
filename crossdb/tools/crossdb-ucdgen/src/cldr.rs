//! Reads the parts of the pinned CLDR XML files that the generator needs. This is not a general XML parser: it
//! reads the fixed shapes CLDR uses for these elements, and fails loudly on anything else, so a CLDR upgrade that
//! changes the shape stops the generator instead of being misread.

use std::collections::BTreeMap;
use std::path::Path;

use crate::rules::{self, Item, Setting};

/// The pinned CLDR release: the directory under `crossdb/data/cldr/`.
pub const CLDR_VERSION: &str = "49";

/// The locales whose collations ship: the languages approved for DB 24 (2026-12-08), and the region locales that
/// CLDR 49 gives their own collation data (`de_AT`, `fr_CA`; approved 2026-12-08: follow CLDR inheritance, ship
/// `de_AT`, and reject a locale whose data needs a setting DB 24 does not support).
pub const LOCALES: [&str; 12] = [
    "cs", "da", "de", "de_AT", "es", "fr", "fr_CA", "nb", "no", "pl", "sv", "tr",
];

/// The CLDR collation types that ship: `standard` everywhere, and `phonebook` for German.
fn types(locale: &str) -> &'static [&'static str] {
    if locale == "de" || locale.starts_with("de_") {
        &["phonebook", "standard"]
    } else {
        &["standard"]
    }
}

/// The rule strings of `<collation type="...">` elements, by type, from one `common/collation/*.xml` file. A type
/// whose data is draft (unconfirmed or provisional) maps to `Err` with the reason, so it fails only if it is used.
pub fn collation_rules(xml: &str) -> Result<BTreeMap<String, Result<String, String>>, String> {
    let mut out = BTreeMap::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<collation ") {
        rest = &rest[at..];
        let tag_end = rest.find('>').ok_or("unterminated <collation> tag")?;
        let tag = &rest[..tag_end];
        if tag.ends_with('/') {
            return Err(format!(
                "self-closing {tag}/> is not a shape this reader handles"
            ));
        }
        let ty =
            attribute(tag, "type").ok_or_else(|| format!("<collation> without type: {tag}"))?;
        let close = end_tag(rest, "collation").ok_or("missing </collation>")?;
        // An element with `alt` (for example alt="proposed") is an alternative, not the locale's data.
        if attribute(tag, "alt").is_some() {
            rest = &rest[close..];
            continue;
        }
        // Draft status (UTS 35 Part 1, "Attribute draft"): unconfirmed and provisional data is not shipped.
        let draft = attribute(tag, "draft").filter(|d| matches!(*d, "unconfirmed" | "provisional"));
        let body = &rest[tag_end + 1..close];
        // Only a bare `<cr>` is read; `<cr` with attributes, or self-closing, stops the reader.
        if let Some(at) = body.find("<cr")
            && !body[at..].starts_with("<cr>")
        {
            return Err(format!(
                "<cr> of type {ty} has a shape this reader does not handle"
            ));
        }
        if body.matches("<cr>").count() > 1 {
            return Err(format!("<collation type=\"{ty}\"> has more than one <cr>"));
        }
        let rules = match body.find("<cr>") {
            Some(cr) => {
                let after = &body[cr + 4..];
                let inner = end_tag(after, "cr")
                    .map(|e| &after[..e])
                    .ok_or("missing </cr>")?;
                let inner = inner.trim();
                inner
                    .strip_prefix("<![CDATA[")
                    .and_then(|s| s.strip_suffix("]]>"))
                    .ok_or_else(|| format!("<cr> of type {ty} is not one CDATA section"))?
                    .to_string()
            }
            None => String::new(),
        };
        let entry = match draft {
            Some(d) => Err(format!("<collation type=\"{ty}\"> is draft=\"{d}\"")),
            None => Ok(rules),
        };
        if out.insert(ty.to_string(), entry).is_some() {
            return Err(format!("two <collation type=\"{ty}\"> elements"));
        }
        rest = &rest[close..];
    }
    Ok(out)
}

/// The offset of the first end tag `</name>`, allowing white space before `>` (XML 1.0, section 3.1, ETag).
fn end_tag(s: &str, name: &str) -> Option<usize> {
    let open = format!("</{name}");
    let mut from = 0;
    while let Some(at) = s[from..].find(&open) {
        let at = from + at;
        let rest = s[at + open.len()..].trim_start();
        if rest.starts_with('>') {
            return Some(at);
        }
        from = at + open.len();
    }
    None
}

/// An attribute value in double or single quotes (XML 1.0, section 3.1).
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let key = format!(" {name}={quote}");
        if let Some(at) = tag.find(&key) {
            let at = at + key.len();
            let end = tag[at..].find(quote)?;
            return Some(&tag[at..at + end]);
        }
    }
    None
}

/// The default `parentLocales` of `supplementalData.xml` (the element without a `component` attribute): child
/// locale to parent.
pub fn parent_locales(xml: &str) -> Result<BTreeMap<String, String>, String> {
    let start = xml
        .find("<parentLocales>")
        .ok_or("no default <parentLocales>")?;
    let end = xml[start..]
        .find("</parentLocales>")
        .ok_or("unterminated <parentLocales>")?
        + start;
    let mut out = BTreeMap::new();
    for line in xml[start..end].lines() {
        let line = line.trim();
        if let Some(tag) = line.strip_prefix("<parentLocale ") {
            let tag = format!(" {tag}");
            let parent = attribute(&tag, "parent")
                .ok_or_else(|| format!("bad {line}"))?
                .to_string();
            let locales = attribute(&tag, "locales").ok_or_else(|| format!("bad {line}"))?;
            for l in locales.split_whitespace() {
                out.insert(l.to_string(), parent.clone());
            }
        }
    }
    Ok(out)
}

/// The `<parentLocales component="...">` element whose component list includes `component`: child locale to
/// parent. Empty if there is none.
pub fn component_parent_locales(
    xml: &str,
    component: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<parentLocales component=") {
        rest = &rest[at..];
        let tag_end = rest.find('>').ok_or("unterminated <parentLocales>")?;
        let tag = &rest[..tag_end];
        let end = rest
            .find("</parentLocales>")
            .ok_or("unterminated <parentLocales>")?;
        let components = attribute(tag, "component").ok_or_else(|| format!("bad {tag}"))?;
        if components.split_whitespace().any(|c| c == component) {
            for line in rest[tag_end + 1..end].lines() {
                let line = line.trim();
                if let Some(t) = line.strip_prefix("<parentLocale ") {
                    let t = format!(" {t}");
                    let parent = attribute(&t, "parent").ok_or_else(|| format!("bad {line}"))?;
                    let locales = attribute(&t, "locales").ok_or_else(|| format!("bad {line}"))?;
                    for l in locales.split_whitespace() {
                        out.insert(l.to_string(), parent.to_string());
                    }
                }
            }
        }
        rest = &rest[end..];
    }
    Ok(out)
}

/// The parent of a locale: its `parentLocales` entry, else the locale with its last subtag removed, else root
/// (UTS 35 Part 1, "Inheritance and Validity").
pub fn parent(parents: &BTreeMap<String, String>, locale: &str) -> String {
    if let Some(p) = parents.get(locale) {
        return p.clone();
    }
    match locale.rfind('_') {
        Some(at) => locale[..at].to_string(),
        None => "root".to_string(),
    }
}

/// The rule string of `locale`'s collation `ty`. A locale without this type inherits it from its parent, up to
/// root (UTS 35 Part 5, "Collation Element"); a locale with no file of its own in the pinned data is skipped the
/// same way. `None` means the root collation order.
pub fn rules_for(data: &Path, locale: &str, ty: &str) -> Result<Option<String>, String> {
    let dir = data.join("cldr").join(CLDR_VERSION).join("common");
    let supplemental = read(&dir.join("supplemental/supplementalData.xml"))?;
    let parents = parent_locales(&supplemental)?;
    // UTS 35 Part 1, "Parent Locales", does not say exactly how a component's own list combines with the default
    // list. CLDR 49's `component="collations"` list names none of the shipped locales (only yue); if an upgrade
    // puts one on its inheritance path, the generator stops instead of guessing.
    let collation_parents = component_parent_locales(&supplemental, "collations")?;
    let mut probe = locale.to_string();
    while probe != "root" {
        if collation_parents.contains_key(&probe) {
            return Err(format!(
                "{probe} (on {locale}'s inheritance path) has a collations-specific parentLocale; not handled"
            ));
        }
        probe = parent(&parents, &probe);
    }
    let mut current = locale.to_string();
    while current != "root" {
        let path = dir.join("collation").join(format!("{current}.xml"));
        if path.exists()
            && let Some(r) = collation_rules(&read(&path)?)?.get(ty)
        {
            return r
                .clone()
                .map(Some)
                .map_err(|e| format!("{}: {e}", path.display()));
        }
        current = parent(&parents, &current);
    }
    Ok(None)
}

/// A shipped collation, as the generator emits it.
pub struct Shipped {
    pub locale: &'static str,
    pub ty: &'static str,
    /// The rule string, trimmed; empty for the root order.
    pub rules: String,
    /// The rules' settings as BCP 47 `-u-` key and value (UTS 35 Part 5, "Collation Settings").
    pub settings: Vec<(&'static str, &'static str)>,
    /// Why CrossDB rejects this collation, if it needs a setting DB 24 does not support.
    pub unsupported: Option<String>,
}

/// The BCP 47 key and value of a supported setting, or `Err` with the reason a setting is not supported.
fn bcp47(setting: &Setting) -> Result<(&'static str, &'static str), String> {
    Ok(match setting {
        Setting::Strength(1) => ("ks", "level1"),
        Setting::Strength(2) => ("ks", "level2"),
        Setting::Strength(3) => ("ks", "level3"),
        Setting::Strength(4) => ("ks", "level4"),
        Setting::Strength(_) => ("ks", "identic"),
        Setting::AlternateShifted(false) => ("ka", "noignore"),
        Setting::AlternateShifted(true) => ("ka", "shifted"),
        Setting::CaseLevel(on) => ("kc", if *on { "true" } else { "false" }),
        Setting::CaseFirst(Some(true)) => ("kf", "upper"),
        Setting::CaseFirst(Some(false)) => ("kf", "lower"),
        Setting::CaseFirst(None) => ("kf", "false"),
        Setting::NumericOrdering(on) => ("kn", if *on { "true" } else { "false" }),
        Setting::Backwards => {
            return Err("it sets [backwards 2] (backwards secondary weights)".into());
        }
        other => return Err(format!("it sets {other:?}")),
    })
}

/// The collations that ship, sorted by locale then type. Each tailoring is parsed, so a CLDR upgrade whose rules
/// this parser cannot read stops the generator.
pub fn shipped(data: &Path) -> Result<Vec<Shipped>, String> {
    let mut out = Vec::new();
    for locale in LOCALES {
        for &ty in types(locale) {
            let rules = rules_for(data, locale, ty)?
                .unwrap_or_default()
                .trim()
                .to_string();
            let items = rules::parse(&rules)
                .map_err(|e| format!("CLDR {CLDR_VERSION} {locale} {ty}: {e:?}"))?;
            let mut settings = Vec::new();
            let mut unsupported = None;
            for item in &items {
                if let Item::Setting(s) = item {
                    match bcp47(s) {
                        Ok(kv) => settings.push(kv),
                        Err(reason) => unsupported = Some(reason),
                    }
                }
            }
            out.push(Shipped {
                locale,
                ty,
                rules,
                settings,
                unsupported,
            });
        }
    }
    Ok(out)
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
    }

    fn find<'a>(all: &'a [Shipped], locale: &str, ty: &str) -> &'a Shipped {
        all.iter()
            .find(|s| s.locale == locale && s.ty == ty)
            .unwrap()
    }

    #[test]
    fn reads_collation_elements() {
        let xml = "<collations><collation type=\"standard\"><cr><![CDATA[&N<ñ]]></cr></collation>\
                   <collation type=\"search\" draft=\"x\"><cr><![CDATA[ [import und-u-co-search] ]]></cr></collation></collations>";
        let rules = collation_rules(xml).unwrap();
        assert_eq!(rules["standard"].as_deref(), Ok("&N<ñ"));
        assert_eq!(
            rules["search"].as_deref().map(str::trim),
            Ok("[import und-u-co-search]")
        );
    }

    #[test]
    fn unexpected_xml_shapes_stop_the_reader() {
        let bad = [
            "<collation type=\"a\"/><collation type=\"b\"><cr><![CDATA[&b<c]]></cr></collation>",
            "<collation type=\"a\"><cr draft=\"x\"><![CDATA[&b<c]]></cr></collation>",
            "<collation type=\"a\"><cr/></collation>",
            "<collation type=\"a\"><cr><![CDATA[&b<c]]></cr><cr><![CDATA[&d<e]]></cr></collation>",
        ];
        for xml in bad {
            assert!(collation_rules(xml).is_err(), "{xml}");
        }
        // draft="contributed" is shipped, and an alt element is skipped whatever its draft status.
        let ok = "<collation type=\"a\" draft=\"contributed\"><cr><![CDATA[&b<c]]></cr></collation>\
                  <collation draft=\"unconfirmed\" alt=\"proposed\" type=\"a\"><cr><![CDATA[&x<y]]></cr></collation>";
        assert_eq!(collation_rules(ok).unwrap()["a"].as_deref(), Ok("&b<c"));
        // An unconfirmed type is read, and is an error only where it is used.
        let draft =
            "<collation type=\"a\" draft=\"unconfirmed\"><cr><![CDATA[&b<c]]></cr></collation>";
        assert!(collation_rules(draft).unwrap()["a"].is_err());
    }

    #[test]
    fn collation_component_parents() {
        let xml = read(&data().join("cldr/49/common/supplemental/supplementalData.xml")).unwrap();
        let c = component_parent_locales(&xml, "collations").unwrap();
        assert_eq!(c.get("yue").map(String::as_str), Some("zh_Hant"));
        assert!(LOCALES.iter().all(|l| !c.contains_key(*l)));
    }

    #[test]
    fn inheritance() {
        let parents = parent_locales(
            &read(&data().join("cldr/49/common/supplemental/supplementalData.xml")).unwrap(),
        )
        .unwrap();
        assert_eq!(parents.get("nb").map(String::as_str), Some("no"));
        assert_eq!(parent(&parents, "de_AT"), "de");
        assert_eq!(parent(&parents, "de"), "root");
        // nb has no rules of its own and inherits no's.
        assert_eq!(
            rules_for(&data(), "nb", "standard").unwrap(),
            rules_for(&data(), "no", "standard").unwrap()
        );
        // de_AT has only a phonebook collation; its standard inherits de's, which is the root order.
        assert_eq!(rules_for(&data(), "de_AT", "standard").unwrap(), None);
        assert_ne!(
            rules_for(&data(), "de_AT", "phonebook").unwrap(),
            rules_for(&data(), "de", "phonebook").unwrap()
        );
        assert_eq!(rules_for(&data(), "fr", "standard").unwrap(), None);
    }

    #[test]
    fn shipped_tailorings() {
        let all = shipped(&data()).unwrap();
        assert_eq!(all.len(), 14);
        assert_eq!(find(&all, "da", "standard").settings, vec![("kf", "upper")]);
        let fr_ca = find(&all, "fr_CA", "standard");
        assert!(
            fr_ca.unsupported.as_deref().unwrap().contains("backwards"),
            "{:?}",
            fr_ca.unsupported
        );
        assert!(
            all.iter()
                .filter(|s| s.locale != "fr_CA")
                .all(|s| s.unsupported.is_none())
        );
        assert!(
            find(&all, "sv", "standard")
                .rules
                .contains("&[before 1]ǀ<å")
        );
        assert!(find(&all, "de", "standard").rules.is_empty());
    }
}
