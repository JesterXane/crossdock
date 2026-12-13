//! The tables of ECMA-262's Unicode property escapes (`\p{…}`, ECMA-262 2026, section 22.2.2.9,
//! UnicodeMatchProperty and UnicodeMatchPropertyValue; DB 18 decisions 213 and 218 to 221): every binary property of
//! table 68 (`table-binary-unicode-properties`), General_Category with its groups, Script and Script_Extensions, and
//! the property and value aliases of `PropertyAliases.txt` and `PropertyValueAliases.txt`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use crate::emit::{hex, read, rust_str};
use crate::ucd::{self, RangeMap};

/// ECMA-262 2026, table 68: each binary property's canonical name and the UCD file that defines it. `ASCII`, `Any`
/// and `Assigned` are defined by ECMA-262 itself (section 22.2.2.9) and computed here.
const BINARY: &[(&str, &str)] = &[
    ("ASCII", ""),
    ("ASCII_Hex_Digit", "PropList.txt"),
    ("Alphabetic", "DerivedCoreProperties.txt"),
    ("Any", ""),
    ("Assigned", ""),
    ("Bidi_Control", "PropList.txt"),
    ("Bidi_Mirrored", "extracted/DerivedBinaryProperties.txt"),
    ("Case_Ignorable", "DerivedCoreProperties.txt"),
    ("Cased", "DerivedCoreProperties.txt"),
    ("Changes_When_Casefolded", "DerivedCoreProperties.txt"),
    ("Changes_When_Casemapped", "DerivedCoreProperties.txt"),
    ("Changes_When_Lowercased", "DerivedCoreProperties.txt"),
    (
        "Changes_When_NFKC_Casefolded",
        "DerivedNormalizationProps.txt",
    ),
    ("Changes_When_Titlecased", "DerivedCoreProperties.txt"),
    ("Changes_When_Uppercased", "DerivedCoreProperties.txt"),
    ("Dash", "PropList.txt"),
    ("Default_Ignorable_Code_Point", "DerivedCoreProperties.txt"),
    ("Deprecated", "PropList.txt"),
    ("Diacritic", "PropList.txt"),
    ("Emoji", "emoji/emoji-data.txt"),
    ("Emoji_Component", "emoji/emoji-data.txt"),
    ("Emoji_Modifier", "emoji/emoji-data.txt"),
    ("Emoji_Modifier_Base", "emoji/emoji-data.txt"),
    ("Emoji_Presentation", "emoji/emoji-data.txt"),
    ("Extended_Pictographic", "emoji/emoji-data.txt"),
    ("Extender", "PropList.txt"),
    ("Grapheme_Base", "DerivedCoreProperties.txt"),
    ("Grapheme_Extend", "DerivedCoreProperties.txt"),
    ("Hex_Digit", "PropList.txt"),
    ("IDS_Binary_Operator", "PropList.txt"),
    ("IDS_Trinary_Operator", "PropList.txt"),
    ("ID_Continue", "DerivedCoreProperties.txt"),
    ("ID_Start", "DerivedCoreProperties.txt"),
    ("Ideographic", "PropList.txt"),
    ("Join_Control", "PropList.txt"),
    ("Logical_Order_Exception", "PropList.txt"),
    ("Lowercase", "DerivedCoreProperties.txt"),
    ("Math", "DerivedCoreProperties.txt"),
    ("Noncharacter_Code_Point", "PropList.txt"),
    ("Pattern_Syntax", "PropList.txt"),
    ("Pattern_White_Space", "PropList.txt"),
    ("Quotation_Mark", "PropList.txt"),
    ("Radical", "PropList.txt"),
    ("Regional_Indicator", "PropList.txt"),
    ("Sentence_Terminal", "PropList.txt"),
    ("Soft_Dotted", "PropList.txt"),
    ("Terminal_Punctuation", "PropList.txt"),
    ("Unified_Ideograph", "PropList.txt"),
    ("Uppercase", "DerivedCoreProperties.txt"),
    ("Variation_Selector", "PropList.txt"),
    ("White_Space", "PropList.txt"),
    ("XID_Continue", "DerivedCoreProperties.txt"),
    ("XID_Start", "DerivedCoreProperties.txt"),
];

/// ECMA-262 2026, table 68's aliases column, one of `PropertyAliases.txt`'s aliases; checked against the file.
const BINARY_ALIASES: &[(&str, &str)] = &[
    ("ASCII_Hex_Digit", "AHex"),
    ("Alphabetic", "Alpha"),
    ("Bidi_Control", "Bidi_C"),
    ("Bidi_Mirrored", "Bidi_M"),
    ("Case_Ignorable", "CI"),
    ("Changes_When_Casefolded", "CWCF"),
    ("Changes_When_Casemapped", "CWCM"),
    ("Changes_When_Lowercased", "CWL"),
    ("Changes_When_NFKC_Casefolded", "CWKCF"),
    ("Changes_When_Titlecased", "CWT"),
    ("Changes_When_Uppercased", "CWU"),
    ("Default_Ignorable_Code_Point", "DI"),
    ("Deprecated", "Dep"),
    ("Diacritic", "Dia"),
    ("Emoji_Component", "EComp"),
    ("Emoji_Modifier", "EMod"),
    ("Emoji_Modifier_Base", "EBase"),
    ("Emoji_Presentation", "EPres"),
    ("Extended_Pictographic", "ExtPict"),
    ("Extender", "Ext"),
    ("Grapheme_Base", "Gr_Base"),
    ("Grapheme_Extend", "Gr_Ext"),
    ("Hex_Digit", "Hex"),
    ("IDS_Binary_Operator", "IDSB"),
    ("IDS_Trinary_Operator", "IDST"),
    ("ID_Continue", "IDC"),
    ("ID_Start", "IDS"),
    ("Ideographic", "Ideo"),
    ("Join_Control", "Join_C"),
    ("Logical_Order_Exception", "LOE"),
    ("Lowercase", "Lower"),
    ("Noncharacter_Code_Point", "NChar"),
    ("Pattern_Syntax", "Pat_Syn"),
    ("Pattern_White_Space", "Pat_WS"),
    ("Quotation_Mark", "QMark"),
    ("Regional_Indicator", "RI"),
    ("Sentence_Terminal", "STerm"),
    ("Soft_Dotted", "SD"),
    ("Terminal_Punctuation", "Term"),
    ("Unified_Ideograph", "UIdeo"),
    ("Uppercase", "Upper"),
    ("Variation_Selector", "VS"),
    ("White_Space", "space"),
    ("XID_Continue", "XIDC"),
    ("XID_Start", "XIDS"),
];

fn ranges_line(out: &mut String, ranges: &[(u32, u32)]) {
    out.push_str("&[");
    for (i, (lo, hi)) in ranges.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "({}, {})", hex(*lo), hex(*hi));
    }
    out.push(']');
}

fn merged(map: &RangeMap<String>) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (lo, hi, _) in map.merged() {
        match out.last_mut() {
            Some(last) if last.1 + 1 == lo => last.1 = hi,
            _ => out.push((lo, hi)),
        }
    }
    out
}

fn from_set(set: &BTreeSet<u32>) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &cp in set {
        match out.last_mut() {
            Some(last) if last.1 + 1 == cp => last.1 = cp,
            _ => out.push((cp, cp)),
        }
    }
    out
}

/// `PropertyAliases.txt`: short name by long name.
fn property_aliases(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for (_, f) in ucd::records(text) {
        if f.len() >= 2 {
            out.insert(f[1].to_string(), f.iter().map(|s| s.to_string()).collect());
        }
    }
    out
}

/// `PropertyValueAliases.txt`'s records for one property: every field after the property, with the line's comment
/// (which lists a General_Category group's members).
fn value_aliases(text: &str, property: &str) -> Vec<(Vec<String>, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let (data, comment) = match line.find('#') {
            Some(at) => (&line[..at], line[at + 1..].trim()),
            None => (line, ""),
        };
        let f: Vec<&str> = data.split(';').map(str::trim).collect();
        if f.len() >= 3 && f[0] == property {
            out.push((
                f[1..].iter().map(|s| s.to_string()).collect(),
                comment.to_string(),
            ));
        }
    }
    out
}

pub fn regex_file(ucd_dir: &Path, header: &str) -> Result<String, String> {
    let mut out = format!(
        "{header}\n//! The tables of ECMA-262's Unicode property escapes (`\\p{{…}}`, ECMA-262 2026, section 22.2.2.9): the binary\n\
         //! properties of its table 68, General_Category with its groups, Script and Script_Extensions, with the aliases of\n\
         //! `PropertyAliases.txt` and `PropertyValueAliases.txt`.\n\n\
         /// A property's names: its canonical name first, then its aliases.\n\
         pub type Names = &'static [&'static str];\n\n\
         /// Code point ranges, sorted and disjoint.\n\
         pub type Ranges = &'static [(u32, u32)];\n\n"
    );
    let aliases = property_aliases(&read(ucd_dir, "PropertyAliases.txt")?);
    let pva = read(ucd_dir, "PropertyValueAliases.txt")?;
    let data = ucd::unicode_data(&read(ucd_dir, "UnicodeData.txt")?)?;

    // Binary properties.
    let mut files: BTreeMap<&str, String> = BTreeMap::new();
    out.push_str(
        "/// The binary properties: their names (canonical first, then the alias) and their code point ranges.\n\
         pub static BINARY_PROPERTIES: &[(Names, Ranges)] = &[\n",
    );
    for (name, file) in BINARY {
        let ranges = match *name {
            "ASCII" => vec![(0, 0x7F)],
            "Any" => vec![(0, ucd::MAX_CODE_POINT)],
            "Assigned" => {
                let mut set = BTreeSet::new();
                for row in &data {
                    if row.general_category != "Cn" {
                        set.extend(row.first..=row.last);
                    }
                }
                from_set(&set)
            }
            _ => {
                if !files.contains_key(file) {
                    files.insert(file, read(ucd_dir, file)?);
                }
                let map = ucd::property_file(&files[file], Some(name))?;
                let r = merged(&map);
                if r.is_empty() {
                    return Err(format!("{file} lists no code point for {name}"));
                }
                r
            }
        };
        let alias = BINARY_ALIASES.iter().find(|(n, _)| n == name).map(|a| a.1);
        if let Some(a) = alias {
            let file_aliases = aliases.get(*name).cloned().unwrap_or_default();
            if !file_aliases.iter().any(|f| f == a) {
                return Err(format!(
                    "PropertyAliases.txt gives {name} the aliases {file_aliases:?}, without ECMA-262's table 68 {a}"
                ));
            }
        }
        let names = match alias {
            Some(a) => format!("&[{}, {}]", rust_str(name), rust_str(a)),
            None => format!("&[{}]", rust_str(name)),
        };
        let _ = write!(out, "    ({names}, ");
        ranges_line(&mut out, &ranges);
        out.push_str("),\n");
    }
    out.push_str("];\n\n");

    // General_Category: every alias of every value and group, with the short categories it stands for.
    let gc_values = value_aliases(&pva, "gc");
    let mut by_short: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for row in &data {
        by_short
            .entry(row.general_category.clone())
            .or_default()
            .extend(row.first..=row.last);
    }
    // Cn: every code point UnicodeData.txt does not list.
    let listed: BTreeSet<u32> = by_short.values().flatten().copied().collect();
    let cn: BTreeSet<u32> = (0..=ucd::MAX_CODE_POINT)
        .filter(|cp| !listed.contains(cp))
        .collect();
    by_short.insert("Cn".to_string(), cn);
    out.push_str(
        "/// General_Category values and groups: every alias (`PropertyValueAliases.txt`) and the code point ranges.\n\
         pub static GENERAL_CATEGORIES: &[(Names, Ranges)] = &[\n",
    );
    for (names, comment) in &gc_values {
        let short = &names[0];
        let members: Vec<String> = if by_short.contains_key(short) {
            vec![short.clone()]
        } else {
            comment.split('|').map(|m| m.trim().to_string()).collect()
        };
        let mut set = BTreeSet::new();
        for m in &members {
            let Some(s) = by_short.get(m) else {
                return Err(format!(
                    "PropertyValueAliases.txt: gc {short} lists {m}, which UnicodeData.txt doesn't use"
                ));
            };
            set.extend(s.iter().copied());
        }
        let list: Vec<String> = names.iter().map(|n| rust_str(n)).collect();
        let _ = write!(out, "    (&[{}], ", list.join(", "));
        ranges_line(&mut out, &from_set(&set));
        out.push_str("),\n");
    }
    out.push_str("];\n\n");

    // Script and Script_Extensions.
    let sc_values = value_aliases(&pva, "sc");
    let scripts = ucd::property_file(&read(ucd_dir, "Scripts.txt")?, None)?;
    let scx = read(ucd_dir, "ScriptExtensions.txt")?;
    let long_of: BTreeMap<String, String> = sc_values
        .iter()
        .map(|(n, _)| (n[0].clone(), n[1].clone()))
        .collect();
    let mut sc_sets: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for (lo, hi, long) in scripts.merged() {
        sc_sets.entry(long).or_default().extend(lo..=hi);
    }
    let all_listed: BTreeSet<u32> = sc_sets.values().flatten().copied().collect();
    let unknown: BTreeSet<u32> = (0..=ucd::MAX_CODE_POINT)
        .filter(|cp| !all_listed.contains(cp))
        .collect();
    sc_sets
        .entry("Unknown".to_string())
        .or_default()
        .extend(unknown);
    // Script_Extensions: the listed sets; a code point not listed has its Script value (UAX 24, section 5.1).
    let mut explicit: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    for (line, f) in ucd::records(&scx) {
        if f.len() != 2 {
            return Err(format!(
                "ScriptExtensions.txt line {line}: expected 2 fields"
            ));
        }
        let (lo, hi) = ucd::code_range(f[0])?;
        let mut longs = Vec::new();
        for short in f[1].split_whitespace() {
            let Some(long) = long_of.get(short) else {
                return Err(format!(
                    "ScriptExtensions.txt line {line}: unknown script {short}"
                ));
            };
            longs.push(long.clone());
        }
        for cp in lo..=hi {
            explicit.insert(cp, longs.clone());
        }
    }
    let mut scx_sets: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for (long, set) in &sc_sets {
        let entry = scx_sets.entry(long.clone()).or_default();
        entry.extend(set.iter().filter(|cp| !explicit.contains_key(cp)));
    }
    for (cp, longs) in &explicit {
        for long in longs {
            scx_sets.entry(long.clone()).or_default().insert(*cp);
        }
    }
    out.push_str(
        "/// Scripts: every alias (`PropertyValueAliases.txt`, short name first), the Script ranges and the\n\
         /// Script_Extensions ranges (a code point `ScriptExtensions.txt` doesn't list has its Script value).\n\
         pub static SCRIPTS: &[(Names, Ranges, Ranges)] = &[\n",
    );
    for (names, _) in &sc_values {
        let long = &names[1];
        let empty = BTreeSet::new();
        let sc = sc_sets.get(long).unwrap_or(&empty);
        let x = scx_sets.get(long).unwrap_or(&empty);
        let list: Vec<String> = names.iter().map(|n| rust_str(n)).collect();
        let _ = write!(out, "    (&[{}], ", list.join(", "));
        ranges_line(&mut out, &from_set(sc));
        out.push_str(", ");
        ranges_line(&mut out, &from_set(x));
        out.push_str("),\n");
    }
    out.push_str("];\n\n");

    // The non-binary property names ECMA-262's table 67 accepts, with PropertyAliases.txt's aliases.
    out.push_str("/// The names of General_Category, Script and Script_Extensions (ECMA-262 2026, table 67).\n");
    for (constant, long) in [
        ("GENERAL_CATEGORY_NAMES", "General_Category"),
        ("SCRIPT_NAMES", "Script"),
        ("SCRIPT_EXTENSIONS_NAMES", "Script_Extensions"),
    ] {
        let Some(names) = aliases.get(long) else {
            return Err(format!("PropertyAliases.txt has no {long}"));
        };
        let list: Vec<String> = names.iter().map(|n| rust_str(n)).collect();
        let _ = writeln!(
            out,
            "pub static {constant}: &[&str] = &[{}];",
            list.join(", ")
        );
    }
    Ok(out)
}
