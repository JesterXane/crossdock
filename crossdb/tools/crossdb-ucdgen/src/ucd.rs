//! Parsers for the Unicode Character Database file formats (UAX 44, section 4.2 "File Format Conventions").
//!
//! Every UCD file this tool reads has one record per line, fields separated by `;`, and comments from `#` to the end
//! of the line. A code point field is either one hexadecimal code point or a range `XXXX..YYYY`.

use std::collections::BTreeMap;

/// The highest Unicode code point.
pub const MAX_CODE_POINT: u32 = 0x10_FFFF;

/// One data line: its fields, trimmed, with the comment removed.
pub fn records(text: &str) -> impl Iterator<Item = (usize, Vec<&str>)> {
    text.lines().enumerate().filter_map(|(i, line)| {
        let data = match line.find('#') {
            Some(at) => &line[..at],
            None => line,
        };
        if data.trim().is_empty() {
            None
        } else {
            Some((i + 1, data.split(';').map(str::trim).collect()))
        }
    })
}

/// Parses one hexadecimal code point.
pub fn code_point(field: &str) -> Result<u32, String> {
    let digits = field.trim();
    // Every one must be an ASCII hex digit: `from_str_radix` alone also accepts a leading `+`.
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("bad code point {field:?}"));
    }
    let cp =
        u32::from_str_radix(digits, 16).map_err(|e| format!("bad code point {field:?}: {e}"))?;
    if cp > MAX_CODE_POINT {
        return Err(format!("code point {field:?} is above U+10FFFF"));
    }
    Ok(cp)
}

/// Parses `XXXX` or `XXXX..YYYY` into an inclusive range.
pub fn code_range(field: &str) -> Result<(u32, u32), String> {
    match field.split_once("..") {
        Some((a, b)) => {
            let (a, b) = (code_point(a)?, code_point(b)?);
            if a > b {
                return Err(format!("empty range {field:?}"));
            }
            Ok((a, b))
        }
        None => {
            let cp = code_point(field)?;
            Ok((cp, cp))
        }
    }
}

/// Parses a space-separated sequence of code points (possibly empty) into a string.
pub fn code_string(field: &str) -> Result<String, String> {
    let mut s = String::new();
    for part in field.split_whitespace() {
        let cp = code_point(part)?;
        s.push(char::from_u32(cp).ok_or_else(|| format!("{part} is a surrogate"))?);
    }
    Ok(s)
}

/// A property value per code point, built from range records. Later records may not overlap earlier ones.
#[derive(Default)]
pub struct RangeMap<V> {
    starts: BTreeMap<u32, (u32, V)>,
}

impl<V: Clone + PartialEq> RangeMap<V> {
    pub fn insert(&mut self, (lo, hi): (u32, u32), value: V) -> Result<(), String> {
        if let Some((&s, &(e, _))) = self.starts.range(..=hi).next_back()
            && e >= lo
        {
            return Err(format!(
                "range {lo:04X}..{hi:04X} overlaps {s:04X}..{e:04X}"
            ));
        }
        self.starts.insert(lo, (hi, value));
        Ok(())
    }

    /// Sorted, non-overlapping ranges, with adjacent ranges of equal value merged.
    pub fn merged(&self) -> Vec<(u32, u32, V)> {
        let mut out: Vec<(u32, u32, V)> = Vec::new();
        for (&lo, (hi, v)) in &self.starts {
            if let Some(last) = out.last_mut()
                && last.1 + 1 == lo
                && last.2 == *v
            {
                last.1 = *hi;
                continue;
            }
            out.push((lo, *hi, v.clone()));
        }
        out
    }
}

/// Reads an enumerated or binary property file: records `range ; Value` (two fields), or `range ; Property ; Value`
/// (three fields) when `property` is given. A two-field record matches a binary `property` by its value.
pub fn property_file(text: &str, property: Option<&str>) -> Result<RangeMap<String>, String> {
    let mut map = RangeMap::default();
    for (line, f) in records(text) {
        let value = match (property, f.len()) {
            (None, 2) => f[1],
            (Some(p), 2) if f[1] == p => p,
            (Some(p), 3) if f[1] == p => f[2],
            (Some(_), _) => continue,
            _ => return Err(format!("line {line}: expected 2 fields, found {}", f.len())),
        };
        map.insert(
            code_range(f[0]).map_err(|e| format!("line {line}: {e}"))?,
            value.to_string(),
        )
        .map_err(|e| format!("line {line}: {e}"))?;
    }
    Ok(map)
}

/// One record of `UnicodeData.txt` (UAX 44, section 5.3), with the fields this tool uses.
pub struct UnicodeDataRow {
    pub first: u32,
    pub last: u32,
    /// The General_Category value (field 2), for example `Pc`.
    pub general_category: String,
    pub ccc: u8,
    /// The Decomposition_Mapping field (field 5): empty, `cp cp...` (canonical) or `<tag> cp cp...`
    /// (compatibility).
    pub decomposition: String,
    /// The decimal digit value (field 6), set for General_Category Nd.
    pub decimal: Option<u8>,
    pub upper: Option<u32>,
    pub lower: Option<u32>,
    pub title: Option<u32>,
}

/// Parses `UnicodeData.txt`, joining `<..., First>` and `<..., Last>` pairs into one range.
pub fn unicode_data(text: &str) -> Result<Vec<UnicodeDataRow>, String> {
    let mut rows = Vec::new();
    let mut pending_first: Option<u32> = None;
    for (line, f) in records(text) {
        if f.len() != 15 {
            return Err(format!(
                "UnicodeData.txt line {line}: expected 15 fields, found {}",
                f.len()
            ));
        }
        let cp = code_point(f[0])?;
        let opt = |s: &str| {
            if s.is_empty() {
                Ok(None)
            } else {
                code_point(s).map(Some)
            }
        };
        let ccc: u8 = f[3]
            .parse()
            .map_err(|e| format!("line {line}: ccc {:?}: {e}", f[3]))?;
        let (first, last) = if f[1].ends_with(", First>") {
            pending_first = Some(cp);
            continue;
        } else if f[1].ends_with(", Last>") {
            let first = pending_first
                .take()
                .ok_or_else(|| format!("line {line}: Last without First"))?;
            (first, cp)
        } else {
            (cp, cp)
        };
        rows.push(UnicodeDataRow {
            first,
            last,
            general_category: f[2].to_string(),
            ccc,
            decomposition: f[5].to_string(),
            decimal: if f[6].is_empty() {
                None
            } else {
                Some(
                    f[6].parse()
                        .map_err(|e| format!("line {line}: decimal {:?}: {e}", f[6]))?,
                )
            },
            upper: opt(f[12])?,
            lower: opt(f[13])?,
            title: opt(f[14])?,
        });
    }
    if pending_first.is_some() {
        return Err("UnicodeData.txt ends inside a First/Last range".into());
    }
    Ok(rows)
}

/// One record of `SpecialCasing.txt`.
pub struct SpecialCasingRow {
    pub code: u32,
    pub lower: String,
    pub title: String,
    pub upper: String,
    /// The language ID (`tr`, `az`, `lt`) or empty.
    pub language: String,
    /// The casing context, without a `Not_` prefix, or empty.
    pub context: String,
    /// True when the context had a `Not_` prefix.
    pub negated: bool,
}

/// Parses `SpecialCasing.txt`: `<code>; <lower>; <title>; <upper>; (<condition_list>;)?`.
pub fn special_casing(text: &str) -> Result<Vec<SpecialCasingRow>, String> {
    let mut rows = Vec::new();
    for (line, f) in records(text) {
        // A record ends with ';', so split yields an empty last field.
        let f: Vec<&str> = if f.last() == Some(&"") {
            f[..f.len() - 1].to_vec()
        } else {
            f
        };
        if f.len() != 4 && f.len() != 5 {
            return Err(format!(
                "SpecialCasing.txt line {line}: expected 4 or 5 fields, found {}",
                f.len()
            ));
        }
        let (mut language, mut context, mut negated) = (String::new(), String::new(), false);
        if f.len() == 5 {
            for token in f[4].split_whitespace() {
                if token.chars().all(|c| c.is_ascii_lowercase()) && token.len() == 2 {
                    language = token.to_string();
                } else if !context.is_empty() {
                    return Err(format!(
                        "SpecialCasing.txt line {line}: more than one context"
                    ));
                } else if let Some(rest) = token.strip_prefix("Not_") {
                    context = rest.to_string();
                    negated = true;
                } else {
                    context = token.to_string();
                }
            }
        }
        rows.push(SpecialCasingRow {
            code: code_point(f[0])?,
            lower: code_string(f[1])?,
            title: code_string(f[2])?,
            upper: code_string(f[3])?,
            language,
            context,
            negated,
        });
    }
    Ok(rows)
}

/// One record of `CaseFolding.txt`: `<code>; <status>; <mapping>;`.
pub struct CaseFoldingRow {
    pub code: u32,
    pub status: char,
    pub mapping: String,
}

pub fn case_folding(text: &str) -> Result<Vec<CaseFoldingRow>, String> {
    let mut rows = Vec::new();
    for (line, f) in records(text) {
        if f.len() < 3 {
            return Err(format!(
                "CaseFolding.txt line {line}: expected 3 fields, found {}",
                f.len()
            ));
        }
        let status = match f[1] {
            "C" | "F" | "S" | "T" => f[1].chars().next().unwrap_or('C'),
            other => {
                return Err(format!(
                    "CaseFolding.txt line {line}: unknown status {other:?}"
                ));
            }
        };
        rows.push(CaseFoldingRow {
            code: code_point(f[0])?,
            status,
            mapping: code_string(f[2])?,
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ranges_and_comments() {
        let text = "# header\n0041..005A    ; ALetter # L&  [26]\n\n00AA          ; ALetter # Lo\n";
        let map = property_file(text, None).unwrap();
        assert_eq!(
            map.merged(),
            vec![
                (0x41, 0x5A, "ALetter".to_string()),
                (0xAA, 0xAA, "ALetter".to_string())
            ]
        );
    }

    #[test]
    fn merges_adjacent_equal_ranges_and_rejects_overlap() {
        let mut map = RangeMap::default();
        map.insert((1, 2), 7u8).unwrap();
        map.insert((3, 5), 7u8).unwrap();
        map.insert((6, 6), 8u8).unwrap();
        assert_eq!(map.merged(), vec![(1, 5, 7), (6, 6, 8)]);
        assert!(map.insert((5, 9), 1u8).is_err());
    }

    #[test]
    fn filters_three_field_properties() {
        let text = "094D ; InCB; Linker # Mn\n0915..0939 ; InCB; Consonant\n0041 ; Cased\n";
        let incb = property_file(text, Some("InCB")).unwrap().merged();
        assert_eq!(incb.len(), 2);
        let cased = property_file(text, Some("Cased")).unwrap().merged();
        assert_eq!(cased, vec![(0x41, 0x41, "Cased".to_string())]);
    }

    #[test]
    fn joins_first_last_ranges() {
        let text = "3400;<CJK Ideograph Extension A, First>;Lo;0;L;;;;;N;;;;;\n\
                    4DBF;<CJK Ideograph Extension A, Last>;Lo;0;L;;;;;N;;;;;\n\
                    0041;LATIN CAPITAL LETTER A;Lu;0;L;;;;;N;;;;0061;\n";
        let rows = unicode_data(text).unwrap();
        assert_eq!((rows[0].first, rows[0].last), (0x3400, 0x4DBF));
        assert_eq!(rows[0].general_category, "Lo");
        assert_eq!(rows[1].lower, Some(0x61));
        assert_eq!(rows[1].general_category, "Lu");
    }

    #[test]
    fn parses_special_casing_conditions() {
        let text = "0049; 0131; 0049; 0049; tr Not_Before_Dot; # LATIN CAPITAL LETTER I\n\
                    00DF; 00DF; 0053 0073; 0053 0053; # LATIN SMALL LETTER SHARP S\n";
        let rows = special_casing(text).unwrap();
        assert_eq!(
            (
                rows[0].language.as_str(),
                rows[0].context.as_str(),
                rows[0].negated
            ),
            ("tr", "Before_Dot", true)
        );
        assert_eq!(rows[1].upper, "SS");
        assert!(rows[1].language.is_empty() && rows[1].context.is_empty());
    }
}
