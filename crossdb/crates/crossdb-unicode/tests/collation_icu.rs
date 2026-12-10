//! ICU's collation tests (`icu4c/source/test/testdata/collationtest.txt`, ICU 79.1, pinned in
//! `crossdb/data/icu/79.1/`), for the collators CrossDB has: the sections that use `@ root` or `@ locale` with a
//! collation name CrossDB resolves, and the attributes it supports.
//!
//! The file's format, from its header:
//! - `@ root` and `@ locale <tag>` choose a collator; `@ rules` builds one from rules, which CrossDB does not do at run
//!   time (its tailorings are compiled when it is built), so those sections are skipped.
//! - `% attribute=value` changes a setting until the next `@`.
//! - `* compare` starts a list of strings in order. The first string compares against "". A line is a relation, `=`,
//!   `<`, or `<1`, `<2`, `<c`, `<3`, `<4`, `<i` (the level of the difference), then the string; the rest of the line
//!   is a comment.
//!
//! In `uca-sortkey/1` the byte `01` occurs only between levels, so the level of a difference is the index of the
//! first level segment that differs.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_unicode::collation::Collation;

/// UnicodeString::unescape's escapes that the file uses: `\uhhhh`, `\Uhhhhhhhh`, `\xhh`, `\x{h...}`, `\t`, `\n`,
/// `\r` and `\\`. A surrogate pair written as two `\u` escapes is one code point, as in UTF-16.
fn unescape(s: &str) -> Vec<u32> {
    let c: Vec<char> = s.chars().collect();
    let mut units = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i] != '\\' || i + 1 == c.len() {
            units.push(c[i] as u32);
            i += 1;
            continue;
        }
        let hex = |from: usize, n: usize| -> u32 {
            u32::from_str_radix(&c[from..from + n].iter().collect::<String>(), 16).unwrap()
        };
        match c[i + 1] {
            'u' => {
                units.push(hex(i + 2, 4));
                i += 6;
            }
            'U' => {
                units.push(hex(i + 2, 8));
                i += 10;
            }
            'x' if c.get(i + 2) == Some(&'{') => {
                let end = c[i..].iter().position(|&x| x == '}').unwrap() + i;
                units.push(hex(i + 3, end - i - 3));
                i = end + 1;
            }
            'x' => {
                units.push(hex(i + 2, 2));
                i += 4;
            }
            't' => {
                units.push(9);
                i += 2;
            }
            'n' => {
                units.push(10);
                i += 2;
            }
            'r' => {
                units.push(13);
                i += 2;
            }
            other => {
                units.push(other as u32);
                i += 2;
            }
        }
    }
    // Join surrogate pairs.
    let mut out = Vec::new();
    let mut j = 0;
    while j < units.len() {
        let u = units[j];
        if (0xD800..0xDC00).contains(&u)
            && units
                .get(j + 1)
                .is_some_and(|v| (0xDC00..0xE000).contains(v))
        {
            out.push(0x10000 + ((u - 0xD800) << 10) + (units[j + 1] - 0xDC00));
            j += 2;
        } else {
            out.push(u);
            j += 1;
        }
    }
    out
}

/// A `%` attribute as a BCP 47 `-u-` key and value, or `None` if CrossDB does not support it.
fn attribute(line: &str) -> Option<(&'static str, &'static str)> {
    let (k, v) = line.split_once('=')?;
    Some(match (k.trim(), v.trim()) {
        ("strength", "primary") => ("ks", "level1"),
        ("strength", "secondary") => ("ks", "level2"),
        ("strength", "tertiary") => ("ks", "level3"),
        ("strength", "quaternary") => ("ks", "level4"),
        ("strength", "identical") => ("ks", "identic"),
        ("alternate", "shifted") => ("ka", "shifted"),
        ("alternate", "non-ignorable") => ("ka", "noignore"),
        ("caseFirst", "upper") => ("kf", "upper"),
        ("caseFirst", "lower") => ("kf", "lower"),
        ("caseFirst", "off") => ("kf", "false"),
        ("caseLevel", "on") => ("kc", "true"),
        ("caseLevel", "off") => ("kc", "false"),
        ("numeric", "on") => ("kn", "true"),
        ("numeric", "off") => ("kn", "false"),
        _ => return None,
    })
}

/// The collation name for a base tag and attributes: the attributes replace keys of the same name.
fn name(base: &str, attrs: &[(&str, &str)]) -> String {
    let (lang, ext) = match base.split_once("-u-") {
        Some((l, e)) => (l, e),
        None => (base, ""),
    };
    let mut keys: Vec<(String, String)> = Vec::new();
    let parts: Vec<&str> = ext.split('-').filter(|p| !p.is_empty()).collect();
    let mut i = 0;
    while i < parts.len() {
        let key = parts[i].to_lowercase();
        let mut vals = Vec::new();
        i += 1;
        while i < parts.len() && parts[i].len() > 2 {
            vals.push(parts[i]);
            i += 1;
        }
        keys.push((key, vals.join("-")));
    }
    for &(k, v) in attrs {
        keys.retain(|(x, _)| x != k);
        keys.push((k.to_string(), v.to_string()));
    }
    if keys.is_empty() {
        return lang.to_string();
    }
    let ext: Vec<String> = keys
        .into_iter()
        .map(|(k, v)| if v.is_empty() { k } else { format!("{k}-{v}") })
        .collect();
    format!("{lang}-u-{}", ext.join("-"))
}

/// The present levels of a collation, in key order, as the relation letters name them.
fn levels(name: &str) -> Vec<char> {
    let n = name.to_lowercase();
    let strength = ["level1", "level2", "level3", "level4", "identic"]
        .iter()
        .position(|s| n.contains(&format!("ks-{s}")))
        .unwrap_or(2);
    let shifted = n.contains("ka-shifted");
    let case_level = n.contains("kc-true")
        || n.ends_with("-kc")
        || n.contains("-kc-") && !n.contains("kc-false");
    let mut out = vec!['1'];
    if strength >= 1 {
        out.push('2');
    }
    if case_level {
        out.push('c');
    }
    if strength >= 2 {
        out.push('3');
    }
    if strength >= 3 && shifted {
        out.push('4');
    }
    if strength == 4 {
        out.push('i');
    }
    out
}

#[test]
fn icu_collationtest() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/icu/79.1/collationtest.txt");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut base: Option<String> = None;
    let mut attrs: Vec<(&str, &str)> = Vec::new();
    let mut unsupported_attr = false;
    let mut in_rules = false;
    let mut collator: Option<(Collation, Vec<char>)> = None;
    let mut prev: Option<(Vec<u32>, Vec<u8>)> = None;
    let mut test = String::new();
    let (mut checked, mut failures, mut skipped_lines) = (0usize, Vec::new(), 0usize);
    let mut skipped_sections = std::collections::BTreeSet::new();

    let resolve = |base: &Option<String>, attrs: &[(&str, &str)], unsupported: bool| {
        let b = base.as_ref()?;
        if unsupported {
            return None;
        }
        let n = name(b, attrs);
        Collation::resolve(&n).ok().map(|c| (c, levels(&n)))
    };

    for (no, raw) in text.lines().enumerate() {
        let line = raw.trim_start_matches('\u{FEFF}');
        if let Some(t) = line.strip_prefix("** test:") {
            test = t.trim().to_string();
            continue;
        }
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("@ ") {
            in_rules = false;
            attrs.clear();
            unsupported_attr = false;
            prev = None;
            base = match rest.trim() {
                "root" => Some("und".to_string()),
                "rules" => {
                    in_rules = true;
                    None
                }
                r => r.strip_prefix("locale ").map(|t| t.trim().to_string()),
            };
            collator = resolve(&base, &attrs, unsupported_attr);
            continue;
        }
        if let Some(rest) = line.strip_prefix("% ") {
            in_rules = false;
            match attribute(rest) {
                Some(kv) => attrs.push(kv),
                None => unsupported_attr = true,
            }
            collator = resolve(&base, &attrs, unsupported_attr);
            continue;
        }
        if line.starts_with("* compare") {
            in_rules = false;
            prev = None;
            continue;
        }
        if in_rules || line.starts_with(['&', '[', ' ', '\t']) && !line.starts_with(['<', '=']) {
            continue;
        }
        let (rel, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        if !rel.starts_with(['<', '=']) {
            continue;
        }
        let Some((collation, levels)) = &collator else {
            skipped_lines += 1;
            skipped_sections.insert(test.clone());
            continue;
        };
        let s = rest.split_whitespace().next().unwrap_or("");
        let cps = unescape(s);
        let key = collation.sort_key_of_code_points(&cps);
        let (pcps, pkey) = prev
            .clone()
            .unwrap_or_else(|| (Vec::new(), collation.sort_key_of_code_points(&[])));
        let segs = |k: &[u8]| k.split(|&b| b == 1).map(<[u8]>::to_vec).collect::<Vec<_>>();
        let (a, b) = (segs(&pkey), segs(&key));
        let differing = a.iter().zip(&b).position(|(x, y)| x != y);
        let ok = match rel {
            "=" => pkey == key,
            "<" => pkey < key,
            _ => {
                let want = rel.chars().nth(1).unwrap();
                pkey < key && differing.and_then(|d| levels.get(d)) == Some(&want)
            }
        };
        checked += 1;
        if !ok {
            failures.push(format!(
                "line {} ({test}, {}): {:X?} {rel} {:X?}\n  {pkey:02X?}\n  {key:02X?}",
                no + 1,
                collation.name,
                pcps,
                cps
            ));
        }
        prev = Some((cps, key));
    }
    eprintln!(
        "checked {checked} relations; skipped {skipped_lines} in sections CrossDB has no collator for: {skipped_sections:?}"
    );
    assert!(checked > 50, "only {checked} relations checked");
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
