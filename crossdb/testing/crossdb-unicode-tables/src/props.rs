//! The per-code-point property values every design stores (spike JAM-942).
//!
//! Each property is a flat `Vec<u32>` with one value per code point (U+0000 to U+10FFFF), built from the pinned
//! Unicode 18.0.0 data. These flat vectors are the source of truth: every design is built from them and the
//! differential tests compare every design's lookups with them.
//!
//! - Segmentation: `crossdb-unicode`'s generated tables (Grapheme/Word/Sentence_Break, InCB, Extended_Pictographic).
//! - Case: an index into a deduplicated table of each code point's simple mappings (as deltas) and flags.
//! - Normalization: Canonical_Combining_Class, an index into the deduplicated decompositions of `UnicodeData.txt`,
//!   and the quick-check flags of `DerivedNormalizationProps.txt`.
//! - Collation: DUCET (`allkeys.txt`): the primary weight of a code point with exactly one collation element and no
//!   contraction, or an index into the deduplicated multi-element and contraction entries.

use crossdb_unicode::generated::{case, props};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Number of code points, U+0000 to U+10FFFF.
pub const CODE_POINTS: usize = 0x11_0000;

/// One property: its name, the bits its values need, and one value per code point.
#[derive(Clone, Debug)]
pub struct Property {
    pub name: &'static str,
    /// The smallest width in bits that holds every value (8, 16 or 32).
    pub width: u32,
    pub values: Vec<u32>,
}

impl Property {
    fn new(name: &'static str, values: Vec<u32>) -> Property {
        let max = values.iter().copied().max().unwrap_or(0);
        let width = if max <= u8::MAX.into() {
            8
        } else if max <= u16::MAX.into() {
            16
        } else {
            32
        };
        Property {
            name,
            width,
            values,
        }
    }
}

/// Quick-check flag bits of the normalization property (`NFD_QC=N` and so on).
pub mod qc {
    pub const NFD_NO: u32 = 1;
    pub const NFKD_NO: u32 = 2;
    pub const NFC_NO: u32 = 4;
    pub const NFC_MAYBE: u32 = 8;
    pub const NFKC_NO: u32 = 16;
    pub const NFKC_MAYBE: u32 = 32;
}

/// Flags of the DUCET property value.
pub mod ducet {
    /// The primary weight is variable (`*` in `allkeys.txt`).
    pub const VARIABLE: u32 = 1 << 16;
    /// The low bits are an index into the expansion and contraction entries, not a primary weight.
    pub const EXPANSION: u32 = 1 << 31;
}

/// The pinned data directory, `crossdb/data/`.
pub fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("data")
}

fn ucd_file(name: &str) -> Result<String, String> {
    let path = data_dir()
        .join("unicode")
        .join(crossdb_unicode::UNICODE_VERSION)
        .join(name);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if text.starts_with("version https://git-lfs") {
        return Err(format!(
            "{} is a Git LFS pointer: run `git lfs pull --include=\"crossdb/data/**\"`",
            path.display()
        ));
    }
    Ok(text)
}

fn hex(s: &str) -> Result<u32, String> {
    let s = s.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("not a hex code point: {s:?}"));
    }
    u32::from_str_radix(s, 16).map_err(|e| format!("{s}: {e}"))
}

/// `XXXX` or `XXXX..YYYY`.
fn range(s: &str) -> Result<(u32, u32), String> {
    match s.trim().split_once("..") {
        Some((a, b)) => Ok((hex(a)?, hex(b)?)),
        None => {
            let c = hex(s)?;
            Ok((c, c))
        }
    }
}

/// Data lines: comments removed, blank lines skipped, fields split on `;` and trimmed.
fn records(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines().filter_map(|line| {
        let line = line.split('#').next().unwrap_or("").trim();
        (!line.is_empty()).then(|| line.split(';').map(str::trim).collect())
    })
}

fn from_ranges<T: Copy>(table: &[(u32, u32, T)], value: impl Fn(T) -> u32) -> Vec<u32> {
    let mut v = vec![0; CODE_POINTS];
    for &(a, b, val) in table {
        v[a as usize..=b as usize].fill(value(val));
    }
    v
}

fn from_set(table: &[(u32, u32)]) -> Vec<u32> {
    let mut v = vec![0; CODE_POINTS];
    for &(a, b) in table {
        v[a as usize..=b as usize].fill(1);
    }
    v
}

/// Dense IDs for distinct keys, in first-seen order, with key `K::default()` always ID 0.
struct Dedup<K> {
    ids: HashMap<K, u32>,
}

impl<K: std::hash::Hash + Eq + Default> Dedup<K> {
    fn new() -> Self {
        let mut ids = HashMap::new();
        ids.insert(K::default(), 0);
        Dedup { ids }
    }
    fn id(&mut self, key: K) -> u32 {
        let next = self.ids.len() as u32;
        *self.ids.entry(key).or_insert(next)
    }
}

fn case_values() -> Vec<u32> {
    // (lower delta, upper delta, title delta, flags), deltas as two's-complement u32.
    let mut keys = vec![(0u32, 0u32, 0u32, 0u32); CODE_POINTS];
    for &(c, lower, upper, title) in case::SIMPLE_CASE {
        let k = &mut keys[c as usize];
        k.0 = lower.wrapping_sub(c);
        k.1 = upper.wrapping_sub(c);
        k.2 = title.wrapping_sub(c);
    }
    const SPECIAL: u32 = 1;
    const CONDITIONAL: u32 = 2;
    const FOLD_FULL_DIFFERS: u32 = 4;
    const FOLD_SIMPLE: u32 = 8;
    const FOLD_TURKIC: u32 = 16;
    for &(c, ..) in case::SPECIAL_CASE {
        keys[c as usize].3 |= SPECIAL;
    }
    for m in case::CONDITIONAL_CASE {
        keys[m.code as usize].3 |= CONDITIONAL;
    }
    for &(c, _) in case::FOLD_FULL {
        keys[c as usize].3 |= FOLD_FULL_DIFFERS;
    }
    for &(c, _) in case::FOLD_SIMPLE {
        keys[c as usize].3 |= FOLD_SIMPLE;
    }
    for &(c, _) in case::FOLD_TURKIC {
        keys[c as usize].3 |= FOLD_TURKIC;
    }
    let mut d = Dedup::new();
    keys.into_iter().map(|k| d.id(k)).collect()
}

fn normalization_values() -> Result<(Vec<u32>, Vec<u32>), String> {
    let unicode_data = ucd_file("ucd/UnicodeData.txt")?;
    let mut decomposition = vec![0; CODE_POINTS];
    let mut d: Dedup<String> = Dedup::new();
    for f in records(&unicode_data) {
        if f.len() < 6 {
            return Err(format!("UnicodeData.txt: short record {f:?}"));
        }
        // Ranges (`<..., First>`) have no decompositions.
        if !f[5].is_empty() {
            decomposition[hex(f[0])? as usize] = d.id(f[5].to_string());
        }
    }
    let derived = ucd_file("ucd/DerivedNormalizationProps.txt")?;
    let mut quick_check = vec![0; CODE_POINTS];
    for f in records(&derived) {
        let bit = match (f.get(1).copied(), f.get(2).copied()) {
            (Some("NFD_QC"), Some("N")) => qc::NFD_NO,
            (Some("NFKD_QC"), Some("N")) => qc::NFKD_NO,
            (Some("NFC_QC"), Some("N")) => qc::NFC_NO,
            (Some("NFC_QC"), Some("M")) => qc::NFC_MAYBE,
            (Some("NFKC_QC"), Some("N")) => qc::NFKC_NO,
            (Some("NFKC_QC"), Some("M")) => qc::NFKC_MAYBE,
            (Some(p), Some(v)) if p.ends_with("_QC") => {
                return Err(format!("DerivedNormalizationProps.txt: unknown {p}={v}"));
            }
            _ => continue,
        };
        let (a, b) = range(f[0])?;
        for v in &mut quick_check[a as usize..=b as usize] {
            *v |= bit;
        }
    }
    Ok((decomposition, quick_check))
}

fn ducet_values() -> Result<Vec<u32>, String> {
    let allkeys = ucd_file("uca/allkeys.txt")?;
    let mut values = vec![0; CODE_POINTS];
    let mut contraction_starts = Vec::new();
    let mut d: Dedup<String> = Dedup::new();
    for line in allkeys.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('@') {
            continue;
        }
        let (cps, ces) = line
            .split_once(';')
            .ok_or_else(|| format!("allkeys.txt: no ';' in {line:?}"))?;
        let cps = cps
            .split_whitespace()
            .map(hex)
            .collect::<Result<Vec<_>, _>>()?;
        let ces = ces.trim();
        let first = *cps.first().ok_or("allkeys.txt: no code point")?;
        if cps.len() > 1 {
            contraction_starts.push((first, ces.to_string()));
            continue;
        }
        let elements: Vec<&str> = ces
            .split(']')
            .map(|s| s.trim().trim_start_matches('['))
            .filter(|s| !s.is_empty())
            .collect();
        values[first as usize] = match elements.as_slice() {
            [one] => {
                let variable = one.starts_with('*');
                let primary = one[1..].split('.').next().unwrap_or("");
                let primary = hex(primary)?;
                if primary > 0xFFFF {
                    return Err(format!("allkeys.txt: primary {primary:X} over 16 bits"));
                }
                primary | if variable { ducet::VARIABLE } else { 0 }
            }
            _ => ducet::EXPANSION | d.id(format!("{first:X};{ces}")),
        };
    }
    // A code point that starts a contraction needs the contraction table whatever its own entry is.
    for (first, ces) in contraction_starts {
        let v = &mut values[first as usize];
        if *v & ducet::EXPANSION == 0 {
            *v = ducet::EXPANSION | d.id(format!("{first:X}+;{ces}"));
        }
    }
    Ok(values)
}

/// Every property of the spike, in a fixed order.
pub fn all() -> Result<Vec<Property>, String> {
    let (decomposition, quick_check) = normalization_values()?;
    Ok(vec![
        Property::new(
            "gcb",
            from_ranges(props::GRAPHEME_CLUSTER_BREAK, |v| v as u32),
        ),
        Property::new("wb", from_ranges(props::WORD_BREAK, |v| v as u32)),
        Property::new("sb", from_ranges(props::SENTENCE_BREAK, |v| v as u32)),
        Property::new(
            "incb",
            from_ranges(props::INDIC_CONJUNCT_BREAK, |v| v as u32),
        ),
        Property::new("extpict", from_set(props::EXTENDED_PICTOGRAPHIC)),
        Property::new("case", case_values()),
        Property::new(
            "ccc",
            from_ranges(props::CANONICAL_COMBINING_CLASS, u32::from),
        ),
        Property::new("decomposition", decomposition),
        Property::new("quick_check", quick_check),
        Property::new("ducet", ducet_values()?),
    ])
}
