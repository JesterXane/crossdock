//! Reads the parts of the pinned CLDR XML files that the generator needs. This is not a general XML parser: it
//! reads the fixed shapes CLDR uses for these elements, and fails loudly on anything else, so a CLDR upgrade that
//! changes the shape stops the generator instead of being misread.

use std::collections::BTreeMap;
use std::path::Path;

/// The pinned CLDR release: the directory under `crossdb/data/cldr/`.
pub const CLDR_VERSION: &str = "49";

/// The languages whose tailorings ship (DB 24, user-approved 2026-12-08), and German phonebook.
pub const LANGUAGES: [&str; 10] = ["cs", "da", "de", "es", "fr", "nb", "no", "pl", "sv", "tr"];

/// The rule strings of `<collation type="...">` elements, by type, from one `common/collation/*.xml` file.
pub fn collation_rules(xml: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<collation ") {
        rest = &rest[at..];
        let tag_end = rest.find('>').ok_or("unterminated <collation> tag")?;
        let tag = &rest[..tag_end];
        let ty =
            attribute(tag, "type").ok_or_else(|| format!("<collation> without type: {tag}"))?;
        let close = end_tag(rest, "collation").ok_or("missing </collation>")?;
        // An element with `alt` (for example alt="proposed") is an alternative, not the locale's data.
        if attribute(tag, "alt").is_some() {
            rest = &rest[close..];
            continue;
        }
        let body = &rest[tag_end + 1..close];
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
        if out.insert(ty.to_string(), rules).is_some() {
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

/// The rule string of `language`'s collation `ty`, following the parent locale when the language has no collation
/// data of its own (UTS 35 Part 5, "Collation Element"). `None` means the root collation order is used.
pub fn rules_for(data: &Path, language: &str, ty: &str) -> Result<Option<String>, String> {
    let dir = data.join("cldr").join(CLDR_VERSION).join("common");
    let parents = parent_locales(&read(&dir.join("supplemental/supplementalData.xml"))?)?;
    let mut lang = language.to_string();
    loop {
        if lang == "root" {
            // The root collation order: no tailoring.
            return Ok(None);
        }
        let rules = collation_rules(&read(&dir.join("collation").join(format!("{lang}.xml")))?)?;
        if let Some(r) = rules.get(ty) {
            return Ok(Some(r.clone()));
        }
        if !rules.is_empty() {
            // The locale has collation data but not this type: root order applies.
            return Ok(None);
        }
        lang = parents
            .get(&lang)
            .cloned()
            .unwrap_or_else(|| "root".to_string());
    }
}

/// A shipped collation: language, CLDR collation type, and its rules (`None` for the root order).
pub type Shipped = (&'static str, &'static str, Option<String>);

/// The collations that ship: each language's `standard` and German `phonebook`.
pub fn shipped(data: &Path) -> Result<Vec<Shipped>, String> {
    let mut out = Vec::new();
    for lang in LANGUAGES {
        out.push((lang, "standard", rules_for(data, lang, "standard")?));
    }
    out.push(("de", "phonebook", rules_for(data, "de", "phonebook")?));
    Ok(out)
}

/// Parses every shipped tailoring, so a CLDR upgrade whose rules this parser cannot read stops the generator.
pub fn check_tailorings(data: &Path) -> Result<(), String> {
    for (lang, ty, rules) in shipped(data)? {
        if let Some(r) = rules {
            crate::rules::parse(&r)
                .map_err(|e| format!("CLDR {CLDR_VERSION} {lang} {ty}: {e:?}"))?;
        }
    }
    Ok(())
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules;

    fn data() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
    }

    #[test]
    fn reads_collation_elements() {
        let xml = "<collations><collation type=\"standard\"><cr><![CDATA[&N<ñ]]></cr></collation>\
                   <collation type=\"search\" draft=\"x\"><cr><![CDATA[ [import und-u-co-search] ]]></cr></collation></collations>";
        let rules = collation_rules(xml).unwrap();
        assert_eq!(rules["standard"], "&N<ñ");
        assert_eq!(rules["search"].trim(), "[import und-u-co-search]");
    }

    #[test]
    fn nb_inherits_from_no() {
        let parents = parent_locales(
            &read(&data().join("cldr/49/common/supplemental/supplementalData.xml")).unwrap(),
        )
        .unwrap();
        assert_eq!(parents.get("nb").map(String::as_str), Some("no"));
        let nb = rules_for(&data(), "nb", "standard").unwrap().unwrap();
        let no = rules_for(&data(), "no", "standard").unwrap().unwrap();
        assert_eq!(nb, no);
    }

    #[test]
    fn french_uses_root_order() {
        assert_eq!(rules_for(&data(), "fr", "standard").unwrap(), None);
    }

    /// Every shipped tailoring parses, and has the relations we expect.
    #[test]
    fn every_shipped_tailoring_parses() {
        let mut shipped = Vec::new();
        for lang in LANGUAGES {
            if let Some(r) = rules_for(&data(), lang, "standard").unwrap() {
                shipped.push((lang, "standard", r));
            }
        }
        shipped.push((
            "de",
            "phonebook",
            rules_for(&data(), "de", "phonebook").unwrap().unwrap(),
        ));
        // de and fr standard are root order; every other language has its own rules.
        assert_eq!(
            shipped.len(),
            9,
            "{:?}",
            shipped.iter().map(|s| (s.0, s.1)).collect::<Vec<_>>()
        );
        for (lang, ty, r) in &shipped {
            let items = rules::parse(r).unwrap_or_else(|e| panic!("{lang} {ty}: {e:?}"));
            let relations = items
                .iter()
                .filter(|i| matches!(i, rules::Item::Relation { .. }))
                .count();
            assert!(relations > 0, "{lang} {ty} has no relations");
        }
        let sv = rules::parse(&rules_for(&data(), "sv", "standard").unwrap().unwrap()).unwrap();
        assert!(sv.contains(&rules::Item::Reset {
            before: Some(rules::Strength::Primary),
            position: rules::Position::Text("ǀ".into())
        }));
        let da = rules::parse(&rules_for(&data(), "da", "standard").unwrap().unwrap()).unwrap();
        assert_eq!(
            da[0],
            rules::Item::Setting(rules::Setting::CaseFirst(Some(true)))
        );
    }
}
