//! Sets of code points as sorted, disjoint, non-adjacent ranges.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use crossdb_unicode::case::{self, CaseLanguage};
use crossdb_unicode::generated::case::{SIMPLE_CASE, SPECIAL_CASE};

/// The largest code point.
pub const MAX: u32 = 0x10FFFF;

/// A set of code points.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CharSet {
    ranges: Vec<(u32, u32)>,
}

impl CharSet {
    pub fn empty() -> CharSet {
        CharSet::default()
    }

    pub fn all() -> CharSet {
        CharSet {
            ranges: vec![(0, MAX)],
        }
    }

    pub fn single(c: u32) -> CharSet {
        CharSet {
            ranges: vec![(c, c)],
        }
    }

    pub fn range(lo: u32, hi: u32) -> CharSet {
        CharSet::from_ranges([(lo, hi)])
    }

    /// The set of any ranges, in any order, overlapping or not.
    pub fn from_ranges(ranges: impl IntoIterator<Item = (u32, u32)>) -> CharSet {
        let mut v: Vec<(u32, u32)> = ranges.into_iter().filter(|r| r.0 <= r.1).collect();
        v.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(v.len());
        for (lo, hi) in v {
            match out.last_mut() {
                Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
                _ => out.push((lo, hi)),
            }
        }
        CharSet { ranges: out }
    }

    pub fn ranges(&self) -> &[(u32, u32)] {
        &self.ranges
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn contains(&self, cp: u32) -> bool {
        let i = self.ranges.partition_point(|r| r.1 < cp);
        self.ranges.get(i).is_some_and(|r| r.0 <= cp)
    }

    pub fn union(&self, other: &CharSet) -> CharSet {
        CharSet::from_ranges(self.ranges.iter().chain(&other.ranges).copied())
    }

    /// Every code point not in the set.
    pub fn negate(&self) -> CharSet {
        let mut out = Vec::with_capacity(self.ranges.len() + 1);
        let mut next = 0u32;
        for &(lo, hi) in &self.ranges {
            if lo > next {
                out.push((next, lo - 1));
            }
            next = hi + 1;
        }
        if next <= MAX {
            out.push((next, MAX));
        }
        CharSet { ranges: out }
    }

    pub fn intersect(&self, other: &CharSet) -> CharSet {
        let (mut i, mut j) = (0, 0);
        let mut out = Vec::new();
        while i < self.ranges.len() && j < other.ranges.len() {
            let (a, b) = (self.ranges[i], other.ranges[j]);
            let lo = a.0.max(b.0);
            let hi = a.1.min(b.1);
            if lo <= hi {
                out.push((lo, hi));
            }
            if a.1 < b.1 {
                i += 1;
            } else {
                j += 1;
            }
        }
        CharSet { ranges: out }
    }

    /// The code points in `self` and not in `other`.
    pub fn subtract(&self, other: &CharSet) -> CharSet {
        self.intersect(&other.negate())
    }

    /// The set with every case-variant of its members added: XQuery F&O 3.1 section 5.6.2, flag `i` ("C2 is a
    /// case-variant of C1 if lower-case(C1) eq lower-case(C2) or upper-case(C1) eq upper-case(C2)").
    pub fn with_case_variants(&self) -> CharSet {
        let mut extra = Vec::new();
        for (c, variants) in case_variants() {
            if self.contains(*c) {
                extra.extend(variants.iter().map(|&v| (v, v)));
            }
        }
        if extra.is_empty() {
            return self.clone();
        }
        CharSet::from_ranges(self.ranges.iter().copied().chain(extra))
    }
}

/// Every code point that has a case-variant other than itself, with its case-variants, sorted by code point.
///
/// Only a code point with a case mapping, or the single-character target of one, can have a case-variant: a code
/// point that maps to itself under both lower-case and upper-case shares those results only with code points that
/// map to it. So the candidates are the code points and single-character targets of `UnicodeData.txt`'s simple
/// mappings and `SpecialCasing.txt`'s unconditional mappings; each is grouped by its full lower-case and its full
/// upper-case string (the default, language-independent mappings that `fn:lower-case` and `fn:upper-case` use).
fn case_variants() -> &'static [(u32, Vec<u32>)] {
    static TABLE: OnceLock<Vec<(u32, Vec<u32>)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut candidates: Vec<u32> = Vec::new();
        for &(cp, lower, upper, title) in SIMPLE_CASE {
            candidates.extend([cp, lower, upper, title]);
        }
        for &(cp, lower, title, upper) in SPECIAL_CASE {
            candidates.push(cp);
            for s in [lower, title, upper] {
                let mut it = s.chars();
                if let (Some(c), None) = (it.next(), it.next()) {
                    candidates.push(c as u32);
                }
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        let keyed: Vec<(u32, String, String)> = candidates
            .iter()
            .filter_map(|&cp| char::from_u32(cp))
            .map(|c| {
                let s = c.to_string();
                (
                    c as u32,
                    case::to_lowercase(&s, CaseLanguage::Default),
                    case::to_uppercase(&s, CaseLanguage::Default),
                )
            })
            .collect();
        let mut by_lower: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
        let mut by_upper: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
        for (cp, lo, up) in &keyed {
            by_lower.entry(lo.as_str()).or_default().push(*cp);
            by_upper.entry(up.as_str()).or_default().push(*cp);
        }
        let mut out = Vec::new();
        for (cp, lo, up) in &keyed {
            let mut v: Vec<u32> = by_lower[lo.as_str()]
                .iter()
                .chain(&by_upper[up.as_str()])
                .copied()
                .filter(|x| x != cp)
                .collect();
            v.sort_unstable();
            v.dedup();
            if !v.is_empty() {
                out.push((*cp, v));
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_algebra() {
        let a = CharSet::from_ranges([(10, 20), (5, 9), (30, 40)]);
        assert_eq!(a.ranges(), &[(5, 20), (30, 40)]);
        assert!(a.contains(5) && a.contains(20) && !a.contains(21) && a.contains(35));
        let n = a.negate();
        assert_eq!(n.ranges(), &[(0, 4), (21, 29), (41, MAX)]);
        assert_eq!(n.negate(), a);
        let b = CharSet::range(15, 32);
        assert_eq!(a.intersect(&b).ranges(), &[(15, 20), (30, 32)]);
        assert_eq!(a.subtract(&b).ranges(), &[(5, 14), (33, 40)]);
        assert_eq!(a.union(&b).ranges(), &[(5, 40)]);
        assert!(CharSet::empty().negate() == CharSet::all());
    }

    #[test]
    fn case_variants_follow_lower_and_upper_case() {
        let k = CharSet::single('k' as u32).with_case_variants();
        // KELVIN SIGN lower-cases to "k".
        assert_eq!(k.ranges(), &[(0x4B, 0x4B), (0x6B, 0x6B), (0x212A, 0x212A)]);
        let s = CharSet::single('s' as u32).with_case_variants();
        // LATIN SMALL LETTER LONG S upper-cases to "S".
        assert!(s.contains('S' as u32) && s.contains(0x17F));
        let digits = CharSet::range('0' as u32, '9' as u32);
        assert_eq!(digits.with_case_variants(), digits);
        let az = CharSet::range('A' as u32, 'Z' as u32).with_case_variants();
        assert!(az.contains('q' as u32) && az.contains(0x212A));
    }
}
