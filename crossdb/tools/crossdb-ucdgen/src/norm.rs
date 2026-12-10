//! The normalization tables (UAX 15, Unicode Normalization Forms): full decompositions and the primary composites.
//!
//! - Canonical and compatibility decompositions are stored fully decomposed (UAX 15, section 3: "the full
//!   decomposition" applies the mappings recursively), so the engine never recurses. Hangul syllables are left out:
//!   the Unicode Standard decomposes and composes them algorithmically (section 3.12).
//! - A primary composite is a character with a two-character canonical decomposition mapping that is not in
//!   Full_Composition_Exclusion (UAX 15, definition D114 in the Unicode Standard, section 3.11).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use crate::emit::{hex, read, rust_str};
use crate::ucd;

/// One Decomposition_Mapping: canonical or compatibility, and its code points.
pub struct Mapping {
    pub canonical: bool,
    pub to: Vec<u32>,
}

pub fn mappings(rows: &[ucd::UnicodeDataRow]) -> Result<BTreeMap<u32, Mapping>, String> {
    let mut out = BTreeMap::new();
    for row in rows {
        if row.decomposition.is_empty() {
            continue;
        }
        if row.first != row.last {
            return Err(format!(
                "UnicodeData.txt: a range {:04X}..{:04X} has a decomposition",
                row.first, row.last
            ));
        }
        let (canonical, fields) = match row.decomposition.strip_prefix('<') {
            Some(rest) => {
                let end = rest
                    .find('>')
                    .ok_or_else(|| format!("{:04X}: unclosed decomposition tag", row.first))?;
                (false, &rest[end + 1..])
            }
            None => (true, row.decomposition.as_str()),
        };
        let to = fields
            .split_whitespace()
            .map(ucd::code_point)
            .collect::<Result<Vec<_>, _>>()?;
        out.insert(row.first, Mapping { canonical, to });
    }
    Ok(out)
}

/// The full decomposition of `cp`: canonical only, or canonical and compatibility.
pub fn full(map: &BTreeMap<u32, Mapping>, cp: u32, compat: bool, out: &mut Vec<u32>) {
    match map.get(&cp) {
        Some(m) if m.canonical || compat => {
            for &c in &m.to {
                full(map, c, compat, out);
            }
        }
        _ => out.push(cp),
    }
}

fn chars(cps: &[u32]) -> String {
    cps.iter()
        .map(|&c| char::from_u32(c).expect("a decomposition is made of scalar values"))
        .collect()
}

pub fn norm_file(ucd_dir: &Path, header: &str) -> Result<String, String> {
    let rows = ucd::unicode_data(&read(ucd_dir, "UnicodeData.txt")?)?;
    let map = mappings(&rows)?;
    let exclusions = ucd::property_file(
        &read(ucd_dir, "DerivedNormalizationProps.txt")?,
        Some("Full_Composition_Exclusion"),
    )?
    .merged();
    let excluded = |cp: u32| exclusions.iter().any(|&(lo, hi, _)| lo <= cp && cp <= hi);

    let mut out = format!(
        "{header}\n//! Normalization tables (UAX 15) from UnicodeData.txt and DerivedNormalizationProps.txt. Hangul syllables \
         are\n//! decomposed and composed algorithmically and are not listed.\n\n"
    );

    out.push_str("/// The full canonical decomposition (NFD) of each code point that has one, sorted by code point.\n");
    out.push_str("pub static CANONICAL: &[(u32, &str)] = &[\n");
    for (&cp, m) in &map {
        if !m.canonical {
            continue;
        }
        let mut d = Vec::new();
        full(&map, cp, false, &mut d);
        let _ = writeln!(out, "    ({}, {}),", hex(cp), rust_str(&chars(&d)));
    }
    out.push_str("];\n\n");

    out.push_str(
        "/// The full compatibility decomposition (NFKD) of each code point whose NFKD differs from its NFD, sorted \
         by code point.\n",
    );
    out.push_str("pub static COMPATIBILITY: &[(u32, &str)] = &[\n");
    for &cp in map.keys() {
        let mut k = Vec::new();
        full(&map, cp, true, &mut k);
        let mut c = Vec::new();
        full(&map, cp, false, &mut c);
        if k != c {
            let _ = writeln!(out, "    ({}, {}),", hex(cp), rust_str(&chars(&k)));
        }
    }
    out.push_str("];\n\n");

    out.push_str(
        "/// The primary composites `(first, second, composite)`, sorted by `(first, second)`: canonical \
         decompositions\n/// of two code points, less Full_Composition_Exclusion.\n",
    );
    out.push_str("pub static COMPOSITIONS: &[(u32, u32, u32)] = &[\n");
    let mut pairs: Vec<(u32, u32, u32)> = map
        .iter()
        .filter(|(cp, m)| m.canonical && m.to.len() == 2 && !excluded(**cp))
        .map(|(&cp, m)| (m.to[0], m.to[1], cp))
        .collect();
    pairs.sort_unstable();
    for (a, b, c) in pairs {
        let _ = writeln!(out, "    ({}, {}, {}),", hex(a), hex(b), hex(c));
    }
    out.push_str("];\n");
    Ok(out)
}
