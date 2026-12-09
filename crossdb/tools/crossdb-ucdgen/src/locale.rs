//! Locale data for resolving the language and region of a collation name (UTS 35 Part 1): valid regions, region
//! aliases, likely regions, parent locales; and the `-u-` collation key data of CLDR `common/bcp47/collation.xml`
//! (collation types and value aliases). Approved 2026-12-09 after JAM-947's independent review: validate regions
//! and follow CLDR, fall back to the default collation type as UTS 35 Part 5 says, and map LDML aliases.
//!
//! As in `cldr.rs`, this reads the fixed shapes CLDR uses and stops on anything else.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

use crate::cldr::{self, CLDR_VERSION, LOCALES};

/// The `-u-` keys whose data the generator emits: the collation keys of `common/bcp47/collation.xml`.
const COLLATION_KEYS: [&str; 12] = [
    "co", "ka", "kb", "kc", "kf", "kh", "kk", "kn", "kr", "ks", "kv", "vt",
];

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| {
        format!(
            "reading {}: {e} (Git LFS files need `git lfs pull`)",
            path.display()
        )
    })
}

/// An attribute value in double or single quotes.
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

/// Every start or empty-element tag `<name ...>` in `xml`, as the text between `<` and `>`.
fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let open = format!("<{name} ");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find(&open) {
        rest = &rest[at..];
        let end = rest.find('>').unwrap_or(rest.len());
        out.push(&rest[1..end]);
        rest = &rest[end..];
    }
    out
}

/// Expands one item of a validity list: `AC`, or a range `AC~G` / `001~3`, whose last character runs from the
/// first code's last character to the given one (UTS 35 Part 1, "Validity Data").
fn expand(item: &str) -> Result<Vec<String>, String> {
    let Some((first, last)) = item.split_once('~') else {
        return Ok(vec![item.to_string()]);
    };
    let (stem, from) = first.split_at(first.len() - 1);
    let (from, to) = (from.as_bytes()[0], last.as_bytes());
    if to.len() != 1 || to[0] < from {
        return Err(format!("bad validity range {item:?}"));
    }
    Ok((from..=to[0])
        .map(|b| format!("{stem}{}", b as char))
        .collect())
}

/// Every region code in `common/validity/region.xml`, whatever its status: UTS 35 Part 1 defines a valid
/// `unicode_region_subtag` as one listed there ("Subtags in the region.xml file"), and says deprecated codes are
/// valid (they are replaced when canonicalizing).
pub fn regions(xml: &str) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<id type='region'") {
        rest = &rest[at..];
        let body_start = rest.find('>').ok_or("unterminated <id>")? + 1;
        let body_end = rest.find("</id>").ok_or("missing </id>")?;
        for line in rest[body_start..body_end].lines() {
            let line = line.split("<!--").next().unwrap_or("");
            for item in line.split_whitespace() {
                for code in expand(item)? {
                    let ok = (code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase()))
                        || (code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()));
                    if !ok {
                        return Err(format!("bad region code {code:?}"));
                    }
                    out.insert(code);
                }
            }
        }
        rest = &rest[body_end..];
    }
    if out.is_empty() {
        return Err("no region ids in validity/region.xml".into());
    }
    Ok(out)
}

/// `territoryAlias` of `supplementalMetadata.xml`: alias to its replacement regions, in order.
pub fn region_aliases(xml: &str) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut out = BTreeMap::new();
    for tag in tags(xml, "territoryAlias") {
        let ty = attribute(tag, "type").ok_or_else(|| format!("bad <{tag}>"))?;
        let replacement = attribute(tag, "replacement").ok_or_else(|| format!("bad <{tag}>"))?;
        let list: Vec<String> = replacement.split_whitespace().map(String::from).collect();
        if list.is_empty() || out.insert(ty.to_string(), list).is_some() {
            return Err(format!("bad or repeated <{tag}>"));
        }
    }
    if out.is_empty() {
        return Err("no territoryAlias in supplementalMetadata.xml".into());
    }
    Ok(out)
}

/// The likely region of each language in `languages` (`likelySubtags.xml`, `from="de" to="de_Latn_DE"`).
pub fn likely_regions(xml: &str, languages: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for tag in tags(xml, "likelySubtag") {
        let (Some(from), Some(to)) = (attribute(tag, "from"), attribute(tag, "to")) else {
            return Err(format!("bad <{tag}>"));
        };
        if languages.contains(&from) {
            let region = to.rsplit('_').next().unwrap_or("");
            if region.len() != 2 && region.len() != 3 {
                return Err(format!("no region in <{tag}>"));
            }
            out.insert(from.to_string(), region.to_string());
        }
    }
    for l in languages {
        if !out.contains_key(*l) {
            return Err(format!("no likely subtags for {l}"));
        }
    }
    Ok(out)
}

/// One `-u-` collation key of `common/bcp47/collation.xml`: its values (BCP 47 name, LDML name) and value aliases.
#[derive(Default)]
pub struct Key {
    /// (BCP 47 value, LDML name: the first `alias` if there is one, else the value).
    pub values: Vec<(String, String)>,
    /// (alias, canonical value).
    pub aliases: Vec<(String, String)>,
}

/// The collation keys of `common/bcp47/collation.xml`.
pub fn collation_keys(xml: &str) -> Result<BTreeMap<String, Key>, String> {
    let mut out: BTreeMap<String, Key> = BTreeMap::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<key ") {
        rest = &rest[at..];
        let tag_end = rest.find('>').ok_or("unterminated <key>")?;
        let name = attribute(&rest[..tag_end], "name").ok_or("<key> without name")?;
        let end = rest.find("</key>").ok_or("missing </key>")?;
        let mut key = Key::default();
        for tag in tags(&rest[..end], "type") {
            let value = attribute(tag, "name").ok_or_else(|| format!("bad <{tag}>"))?;
            let aliases: Vec<&str> = attribute(tag, "alias")
                .map(|a| a.split_whitespace().collect())
                .unwrap_or_default();
            key.values.push((
                value.to_string(),
                aliases.first().copied().unwrap_or(value).to_string(),
            ));
            for a in aliases {
                key.aliases.push((a.to_string(), value.to_string()));
            }
        }
        out.insert(name.to_string(), key);
        rest = &rest[end..];
    }
    for k in COLLATION_KEYS {
        if !out.contains_key(k) {
            return Err(format!("bcp47/collation.xml has no key {k}"));
        }
    }
    Ok(out)
}

/// The CLDR collation types available to `locale` through inheritance: its own and its ancestors', up to root
/// (UTS 35 Part 5, "Collation Element"). Elements with `alt` are not data of the locale.
pub fn available_types(data: &Path, locale: &str) -> Result<BTreeSet<String>, String> {
    let dir = data.join("cldr").join(CLDR_VERSION).join("common");
    let parents = cldr::parent_locales(&read(&dir.join("supplemental/supplementalData.xml"))?)?;
    let mut out = BTreeSet::new();
    let mut current = locale.to_string();
    loop {
        let path = dir.join("collation").join(format!("{current}.xml"));
        if path.exists() {
            out.extend(cldr::collation_rules(&read(&path)?)?.into_keys());
        }
        if current == "root" {
            break;
        }
        current = cldr::parent(&parents, &current);
    }
    Ok(out)
}

fn s(v: &str) -> String {
    format!("{v:?}")
}

/// `locale.rs`: the tables above, for the shipped languages.
pub fn locale_file(data: &Path, header: &str) -> Result<String, String> {
    let dir = data.join("cldr").join(CLDR_VERSION).join("common");
    let languages: Vec<&str> = LOCALES
        .iter()
        .copied()
        .filter(|l| !l.contains('_'))
        .collect();
    let valid = regions(&read(&dir.join("validity/region.xml"))?)?;
    let aliases = region_aliases(&read(&dir.join("supplemental/supplementalMetadata.xml"))?)?;
    let mut with_und = languages.clone();
    with_und.push("und");
    let likely = likely_regions(
        &read(&dir.join("supplemental/likelySubtags.xml"))?,
        &with_und,
    )?;
    let parents = cldr::parent_locales(&read(&dir.join("supplemental/supplementalData.xml"))?)?;
    let keys = collation_keys(&read(&dir.join("bcp47/collation.xml"))?)?;

    let mut out = format!(
        "{header}\n//! CLDR {CLDR_VERSION} locale data for collation names (UTS 35 Part 1): valid regions, region aliases, likely\n\
         //! regions and parent locales of the shipped languages, and the `-u-` collation keys' types and aliases.\n\n"
    );
    let _ = writeln!(
        out,
        "/// Every region in `common/validity/region.xml`, sorted.\npub const REGIONS: &[&str] = &["
    );
    for chunk in valid.iter().collect::<Vec<_>>().chunks(16) {
        let row: Vec<String> = chunk.iter().map(|r| s(r)).collect();
        let _ = writeln!(out, "    {},", row.join(", "));
    }
    out.push_str("];\n\n");
    out.push_str("/// `territoryAlias` of `supplementalMetadata.xml`: alias to its replacement regions, sorted by alias.\npub const REGION_ALIASES: &[(&str, &[&str])] = &[\n");
    for (alias, list) in &aliases {
        let row: Vec<String> = list.iter().map(|r| s(r)).collect();
        let _ = writeln!(out, "    ({}, &[{}]),", s(alias), row.join(", "));
    }
    out.push_str("];\n\n");
    out.push_str("/// The likely region of each shipped language and `und` (`likelySubtags.xml`), sorted.\npub const LIKELY_REGIONS: &[(&str, &str)] = &[\n");
    for (l, r) in &likely {
        let _ = writeln!(out, "    ({}, {}),", s(l), s(r));
    }
    out.push_str("];\n\n");
    out.push_str("/// The default `parentLocales` of `supplementalData.xml` whose child is a shipped language or one of its\n/// locales, sorted. Other locales inherit by truncation.\npub const PARENT_LOCALES: &[(&str, &str)] = &[\n");
    for (child, parent) in &parents {
        let language = child.split('_').next().unwrap_or("");
        if languages.contains(&language) {
            let _ = writeln!(out, "    ({}, {}),", s(child), s(parent));
        }
    }
    out.push_str("];\n\n");
    let co = &keys["co"];
    out.push_str("/// The `co` values of `common/bcp47/collation.xml` and their CLDR collation type names, sorted.\npub const COLLATION_TYPES: &[(&str, &str)] = &[\n");
    let mut co_values = co.values.clone();
    co_values.sort();
    for (bcp47, ldml) in &co_values {
        let _ = writeln!(out, "    ({}, {}),", s(bcp47), s(ldml));
    }
    out.push_str("];\n\n");
    out.push_str("/// LDML value aliases of the collation keys (key, alias, canonical value), sorted. Mapped to the canonical\n/// value when a name is read (UTS 35 Part 1, Annex C).\npub const VALUE_ALIASES: &[(&str, &str, &str)] = &[\n");
    let mut all: Vec<(&str, &str, &str)> = Vec::new();
    for k in COLLATION_KEYS {
        for (a, c) in &keys[k].aliases {
            all.push((k, a, c));
        }
    }
    all.sort();
    for (k, a, c) in all {
        let _ = writeln!(out, "    ({}, {}, {}),", s(k), s(a), s(c));
    }
    out.push_str("];\n\n");
    out.push_str("/// The CLDR collation types available to each shipped locale through inheritance (its own and its\n/// ancestors' up to root), and of `root`, sorted by locale.\npub const AVAILABLE_TYPES: &[(&str, &[&str])] = &[\n");
    let mut locales: Vec<&str> = LOCALES.to_vec();
    locales.push("root");
    locales.sort();
    for locale in locales {
        let types: Vec<String> = available_types(data, locale)?
            .iter()
            .map(|t| s(t))
            .collect();
        let _ = writeln!(out, "    ({}, &[{}]),", s(locale), types.join(", "));
    }
    out.push_str("];\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
    }

    fn file(rel: &str) -> String {
        read(&data().join("cldr/49/common").join(rel)).unwrap()
    }

    #[test]
    fn validity_ranges_expand() {
        assert_eq!(expand("AC~E").unwrap(), vec!["AC", "AD", "AE"]);
        assert_eq!(expand("001~3").unwrap(), vec!["001", "002", "003"]);
        assert!(expand("AE~C").is_err());
        let r = regions(&file("validity/region.xml")).unwrap();
        for code in ["DE", "AT", "419", "001", "DD", "ZZ", "QO", "XA"] {
            assert!(r.contains(code), "{code}");
        }
        assert!(!r.contains("ZY"));
    }

    #[test]
    fn region_aliases_and_likely_regions() {
        let a = region_aliases(&file("supplemental/supplementalMetadata.xml")).unwrap();
        assert_eq!(a["DD"], vec!["DE"]);
        assert_eq!(a["276"], vec!["DE"]);
        assert_eq!(a["CS"], vec!["RS", "ME"]);
        let l = likely_regions(&file("supplemental/likelySubtags.xml"), &["de", "und"]).unwrap();
        assert_eq!(l["de"], "DE");
        assert_eq!(l["und"], "US");
    }

    #[test]
    fn collation_keys_and_types() {
        let k = collation_keys(&file("bcp47/collation.xml")).unwrap();
        assert!(
            k["co"]
                .values
                .contains(&("phonebk".into(), "phonebook".into()))
        );
        assert!(
            k["ks"]
                .aliases
                .contains(&("primary".into(), "level1".into()))
        );
        assert!(
            k["ks"]
                .aliases
                .contains(&("quarternary".into(), "level4".into()))
        );
        let sv = available_types(&data(), "sv").unwrap();
        assert!(sv.contains("standard") && sv.contains("search") && !sv.contains("phonebook"));
        assert!(
            available_types(&data(), "de_AT")
                .unwrap()
                .contains("phonebook")
        );
    }
}
