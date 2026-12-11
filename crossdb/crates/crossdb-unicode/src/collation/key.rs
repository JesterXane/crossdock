//! Collation elements and sort keys: UTS 10 (the Unicode Collation Algorithm, revision 55) with the CLDR 49 root and
//! tailorings (UTS 35 Part 5), written in the `uca-sortkey/1` format (wiki CrossDB-Sort-Key-Format).
//!
//! The steps follow UTS 10 section 7:
//! - S1: the text is converted to NFD ([`crate::normalize`]). SQL Server names first case-fold and remove width
//!   (wiki, "SQL Server names").
//! - S2: the longest contiguous match is found in the tailoring's and the root's mapping tables, then extended by
//!   unblocked non-starters (discontiguous matching, S2.1.1 to S2.1.3). Code points with no mapping get implicit
//!   weights (section 10.1.3). With numeric ordering, each run of decimal digits becomes one element.
//! - Variable weighting (section 4) applies for `ka-shifted`.
//! - S3: the sort key is formed level by level, in the byte layout of the format.
//!
//! The tables already hold every weight in the format's bytes (`crossdb-ucdgen`, `generated/uca.rs`).

use std::cmp::Ordering;
use std::sync::OnceLock;

use super::{Alternate, Base, CaseFirst, Collation, Strength};
use crate::case::{FoldMode, FoldOptions, fold};
use crate::generated::uca::{
    CLDR_LAST_VARIABLE, COMMON, CORE_HAN, DECIMAL, DUCET_LAST_VARIABLE, KANA_FOLD, NUMERIC_GAP,
    OTHER_HAN, ROOT_CES, ROOT_CONTRACTIONS, ROOT_SINGLE, SINIFORM, TAILORING_TABLES, WIDTH,
};
use crate::normalize::nfd_code_points;
use crate::table::{ccc, keyed};

/// Case values, as the tables store them in the low byte of a tertiary weight.
const MIXED: u8 = 1;
const UPPER: u8 = 2;

/// The primary of U+FFFE (UTS 10, section 10.1.5), the single byte `02`.
const FFFE_PRIMARY: u32 = 0x0200_0000;

/// A primary that is written from [`Elements::numbers`] instead of its own bytes. `01` never starts a primary.
const NUMERIC: u32 = 0x0100_0000;

/// One collation element: weights left-aligned in `u32`s (0: none at that level), and the case value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Ce {
    p: u32,
    s: u32,
    t: u32,
    case: u8,
    /// For a numeric primary, its index in [`Elements::numbers`].
    number: u32,
}

impl Ce {
    fn from_row(&(p, s, t): &(u32, u32, u32)) -> Ce {
        Ce {
            p,
            s,
            t: t & 0xFFFF_FF00,
            case: (t & 0xFF) as u8,
            number: 0,
        }
    }
}

/// A mapping table: the root's, or a tailoring's.
struct Table {
    ces: &'static [(u32, u32, u32)],
    single: &'static [(u32, u32)],
    contractions: &'static [(&'static [u32], u32)],
}

impl Table {
    fn get(&self, key: &[u32]) -> Option<&'static [(u32, u32, u32)]> {
        let v = if key.len() == 1 {
            keyed(self.single, key[0])?
        } else {
            let i = self
                .contractions
                .binary_search_by(|(k, _)| (*k).cmp(key))
                .ok()?;
            self.contractions[i].1
        };
        let (start, len) = ((v >> 5) as usize, (v & 31) as usize);
        Some(&self.ces[start..start + len])
    }

    fn max_len(&self) -> usize {
        self.contractions
            .iter()
            .map(|(k, _)| k.len())
            .max()
            .unwrap_or(1)
    }
}

const ROOT: Table = Table {
    ces: ROOT_CES,
    single: ROOT_SINGLE,
    contractions: ROOT_CONTRACTIONS,
};

fn root_max() -> usize {
    static MAX: OnceLock<usize> = OnceLock::new();
    *MAX.get_or_init(|| ROOT.max_len())
}

/// The `uca-sortkey/1` primary of an implicit weight pair (wiki, "Implicit weights").
fn implicit_primary(aaaa: u32, bbbb: u32) -> u32 {
    let x = bbbb & 0x7FFF;
    let (b1, b2) = (2 + x / 254, 2 + x % 254);
    match aaaa {
        0xFB00..=0xFB3F => 0xE400_0000 | (2 + aaaa - 0xFB00) << 16 | b1 << 8 | b2,
        0xFB40 => 0xE500_0000 | b1 << 16 | b2 << 8,
        0xFB41 => 0xE600_0000 | b1 << 16 | b2 << 8,
        0xFB42..=0xFBBF => 0xE700_0000 | (2 + aaaa - 0xFB42) << 16 | b1 << 8 | b2,
        _ => 0xE800_0000 | (2 + aaaa - 0xFBC0) << 16 | b1 << 8 | b2,
    }
}

fn in_ranges(table: &[(u32, u32)], cp: u32) -> bool {
    crate::table::in_ranges(table, cp)
}

/// The implicit weights of a code point with no mapping (UTS 10, section 10.1.3, Table 16).
fn implicit(cp: u32) -> Ce {
    let (aaaa, bbbb) = if let Some(&(_, _, base, offset)) = SINIFORM
        .iter()
        .find(|&&(lo, hi, _, _)| lo <= cp && cp <= hi)
    {
        (base, (cp - offset) | 0x8000)
    } else if in_ranges(CORE_HAN, cp) {
        (0xFB40 + (cp >> 15), (cp & 0x7FFF) | 0x8000)
    } else if in_ranges(OTHER_HAN, cp) {
        (0xFB80 + (cp >> 15), (cp & 0x7FFF) | 0x8000)
    } else {
        (0xFBC0 + (cp >> 15), (cp & 0x7FFF) | 0x8000)
    };
    Ce {
        p: implicit_primary(aaaa, bbbb),
        s: COMMON,
        t: COMMON,
        case: 0,
        number: 0,
    }
}

fn class(cp: u32) -> u8 {
    char::from_u32(cp).map_or(0, ccc)
}

/// The collation elements of a string, with the bytes of its numeric primaries.
struct Elements {
    ces: Vec<Ce>,
    numbers: Vec<Vec<u8>>,
}

/// The tables and options that produce collation elements.
struct Source {
    tailoring: Option<Table>,
    numeric: bool,
}

impl Source {
    fn get(&self, key: &[u32]) -> Option<&'static [(u32, u32, u32)]> {
        self.tailoring
            .as_ref()
            .and_then(|t| t.get(key))
            .or_else(|| ROOT.get(key))
    }

    fn max_len(&self) -> usize {
        root_max().max(self.tailoring.as_ref().map_or(1, Table::max_len))
    }

    /// UTS 10, S2: the collation elements of an NFD string.
    fn elements(&self, mut cps: Vec<u32>) -> Elements {
        let mut out = Elements {
            ces: Vec::with_capacity(cps.len()),
            numbers: Vec::new(),
        };
        let max = self.max_len();
        let mut i = 0;
        while i < cps.len() {
            if self.numeric && keyed(DECIMAL, cps[i]).is_some() {
                let start = i;
                while i < cps.len() && keyed(DECIMAL, cps[i]).is_some() {
                    i += 1;
                }
                let digits: Vec<u8> = cps[start..i]
                    .iter()
                    .map(|&c| keyed(DECIMAL, c).unwrap_or(0))
                    .collect();
                numeric(&digits, &mut out);
                continue;
            }
            // S2.1: the longest initial substring with a mapping.
            let mut found = None;
            for len in (1..=max.min(cps.len() - i)).rev() {
                if let Some(ces) = self.get(&cps[i..i + len]) {
                    found = Some((len, ces));
                    break;
                }
            }
            let Some((len, mut ces)) = found else {
                out.ces.push(implicit(cps[i]));
                i += 1;
                continue;
            };
            // S2.1.1 to S2.1.3: extend the match by unblocked non-starters that follow it.
            let mut key: Vec<u32> = cps[i..i + len].to_vec();
            let mut j = i + len;
            let mut last_skipped = 0u8;
            while j < cps.len() {
                let c = class(cps[j]);
                if c == 0 {
                    break;
                }
                // C is blocked if a skipped character between S and C has a class of zero or >= C's.
                if last_skipped < c {
                    key.push(cps[j]);
                    if let Some(longer) = self.get(&key) {
                        ces = longer;
                        cps.remove(j);
                        continue;
                    }
                    key.pop();
                }
                last_skipped = c;
                j += 1;
            }
            out.ces.extend(ces.iter().map(Ce::from_row));
            i += len;
        }
        out
    }
}

/// A numeric-ordering element for a run of decimal digits (wiki, "Numeric ordering").
fn numeric(digits: &[u8], out: &mut Elements) {
    let mut rest = digits;
    loop {
        let first = rest.iter().position(|&d| d != 0);
        let sig: &[u8] = match first {
            Some(f) => &rest[f..],
            None => &[0],
        };
        let take = sig.len().min(253);
        let (now, later) = sig.split_at(take);
        let mut bytes = vec![
            (NUMERIC_GAP >> 24) as u8,
            (NUMERIC_GAP >> 16) as u8,
            2 + now.len() as u8,
        ];
        let mut pairs = Vec::with_capacity(now.len() + 1);
        if now.len() % 2 == 1 {
            pairs.push(0);
        }
        pairs.extend_from_slice(now);
        for pair in pairs.chunks(2) {
            bytes.push(2 + 10 * pair[0] + pair[1]);
        }
        out.ces.push(Ce {
            p: NUMERIC,
            s: COMMON,
            t: COMMON,
            case: 0,
            number: out.numbers.len() as u32,
        });
        out.numbers.push(bytes);
        if later.is_empty() || first.is_none() {
            return;
        }
        rest = later;
    }
}

/// Which levels a key has, and how they are written.
#[derive(Clone, Copy, Debug)]
struct Plan {
    l2: bool,
    case_level: bool,
    l3: bool,
    l4: bool,
    identical: bool,
    variation_selectors: bool,
    case_first: CaseFirst,
    /// For `ka-shifted`: the largest variable primary.
    last_variable: Option<u32>,
    kana_fold: bool,
    case_fold: bool,
    width_fold: bool,
}

fn plan(c: &Collation) -> Plan {
    let last = match c.base {
        Base::Ducet => DUCET_LAST_VARIABLE,
        _ => CLDR_LAST_VARIABLE,
    };
    if let Some(sql) = c.sql {
        let l3 = sql.kana || sql.width;
        return Plan {
            l2: sql.accent,
            case_level: sql.case && !l3,
            l3,
            l4: false,
            identical: false,
            variation_selectors: sql.variation_selectors,
            case_first: CaseFirst::Off,
            last_variable: None,
            kana_fold: l3 && !sql.kana,
            case_fold: l3 && !sql.case,
            width_fold: l3 && !sql.width,
        };
    }
    let s = c.settings;
    let shifted = s.alternate == Alternate::Shifted;
    Plan {
        l2: s.strength != Strength::Primary,
        case_level: s.case_level,
        l3: !matches!(s.strength, Strength::Primary | Strength::Secondary),
        l4: shifted && matches!(s.strength, Strength::Quaternary | Strength::Identical),
        identical: s.strength == Strength::Identical,
        variation_selectors: false,
        case_first: s.case_first,
        last_variable: shifted.then_some(last),
        kana_fold: false,
        case_fold: false,
        width_fold: false,
    }
}

/// Writes a weight's bytes: a left-aligned `u32` up to its first zero byte.
fn push_weight(out: &mut Vec<u8>, w: u32) {
    for shift in [24, 16, 8, 0] {
        let b = (w >> shift) as u8;
        if b == 0 {
            return;
        }
        out.push(b);
    }
}

/// UTS 10, 9.1.4: a run of `m` common weights of L2 or L3, followed by a higher weight or not.
fn push_run(out: &mut Vec<u8>, m: usize, higher: bool) {
    if m == 0 {
        return;
    }
    let q = (m - 1) / 64;
    let r = (m - 64 * q) as u8;
    for _ in 0..q {
        out.push(if higher { 0x46 } else { 0x45 });
    }
    out.push(if higher { 0x86 - r } else { 0x05 + r });
}

/// Writes an L2 or L3 level with common-weight compression.
fn push_compressed(out: &mut Vec<u8>, weights: impl Iterator<Item = u32>) {
    let mut run = 0usize;
    for w in weights {
        if w == COMMON {
            run += 1;
            continue;
        }
        push_run(out, run, w > COMMON);
        run = 0;
        push_weight(out, w);
    }
    push_run(out, run, false);
}

/// The case weight `c` (UTS 35 Part 5, "Compute Modified Collation Elements").
fn case_weight(case: u8, first: CaseFirst) -> u8 {
    match (first, case) {
        (CaseFirst::Upper, UPPER) => 1,
        (CaseFirst::Upper, MIXED) => 2,
        (CaseFirst::Upper, _) => 3,
        (_, UPPER) => 3,
        (_, MIXED) => 2,
        _ => 1,
    }
}

/// The identical level's encoding of one code point (wiki, "LI: the identical level").
fn push_code_point(out: &mut Vec<u8>, cp: u32) {
    if cp == 0xFFFE {
        // U+FFFE has the lowest identical-level weight (UTS 10, section 10.1.5).
        out.push(2);
    } else if cp < 0xBF {
        out.push(3 + cp as u8);
    } else if cp < 0x1E83 {
        let v = cp - 0xBF;
        out.extend_from_slice(&[(0xC2 + v / 254) as u8, (2 + v % 254) as u8]);
    } else {
        let v = cp - 0x1E83;
        out.extend_from_slice(&[
            (0xE0 + v / 64516) as u8,
            (2 + (v / 254) % 254) as u8,
            (2 + v % 254) as u8,
        ]);
    }
}

fn is_variation_selector(cp: u32) -> bool {
    (0xFE00..=0xFE0F).contains(&cp) || (0xE0100..=0xE01EF).contains(&cp)
}

/// A collation element after variable weighting: its L1, L2, L3 and case-relevant parts, and its L4 weight.
struct Weighted {
    ce: Ce,
    /// 0: none; `u32::MAX`: the common L4 weight (FFFF); otherwise a moved primary.
    l4: u32,
}

/// UTS 10, section 4: variable weighting.
fn weigh(ces: &[Ce], last_variable: Option<u32>) -> Vec<Weighted> {
    let mut out = Vec::with_capacity(ces.len());
    let mut after_variable = false;
    for &ce in ces {
        let Some(last) = last_variable else {
            out.push(Weighted { ce, l4: 0 });
            continue;
        };
        let variable = ce.p > FFFE_PRIMARY && ce.p != NUMERIC && ce.p <= last;
        if ce.p == FFFE_PRIMARY {
            // U+FFFE is not variable, and its L4 weight is the lowest (UTS 10, section 10.1.5).
            after_variable = false;
            out.push(Weighted {
                ce,
                l4: FFFE_PRIMARY,
            });
        } else if variable {
            after_variable = true;
            out.push(Weighted {
                ce: Ce {
                    p: 0,
                    s: 0,
                    t: 0,
                    ..ce
                },
                l4: ce.p,
            });
        } else if ce.p == 0 && after_variable {
            out.push(Weighted {
                ce: Ce { s: 0, t: 0, ..ce },
                l4: 0,
            });
        } else {
            if ce.p != 0 {
                after_variable = false;
            }
            out.push(Weighted { ce, l4: u32::MAX });
        }
    }
    out
}

impl Collation {
    fn source(&self) -> Source {
        let tailoring = match self.base {
            Base::Cldr(Some(t)) => TAILORING_TABLES
                .iter()
                .find(|x| x.locale == t.locale && x.kind == t.kind)
                .map(|x| Table {
                    ces: x.ces,
                    single: x.single,
                    contractions: x.contractions,
                }),
            _ => None,
        };
        Source {
            tailoring,
            numeric: self.sql.is_none() && self.settings.numeric,
        }
    }

    /// The `uca-sortkey/1` sort key of `text`, or `None` for a code point (binary) collation, whose order is the
    /// order of the UTF-8 bytes.
    pub fn sort_key(&self, text: &str) -> Option<Vec<u8>> {
        if self.base == Base::CodePoint {
            return None;
        }
        let original: Vec<u32> = text.chars().map(|c| c as u32).collect();
        let plan = plan(self);
        let mut prepared = text.to_string();
        if plan.case_fold {
            prepared = fold(
                &prepared,
                FoldOptions {
                    mode: FoldMode::Simple,
                    turkic: false,
                },
            );
        }
        if plan.width_fold {
            prepared = prepared
                .chars()
                .map(|c| keyed(WIDTH, c as u32).and_then(char::from_u32).unwrap_or(c))
                .collect();
        }
        let cps: Vec<u32> = prepared.chars().map(|c| c as u32).collect();
        Some(self.key_of(&cps, &original, plan))
    }

    /// The sort key of a sequence of code points that may contain surrogates (UTS 10, section 10.1.1: they get
    /// implicit weights). For the conformance files; [`Collation::sort_key`] is the API.
    #[doc(hidden)]
    pub fn sort_key_of_code_points(&self, cps: &[u32]) -> Vec<u8> {
        self.key_of(cps, cps, plan(self))
    }

    fn key_of(&self, cps: &[u32], original: &[u32], plan: Plan) -> Vec<u8> {
        let nfd = nfd_code_points(cps);
        let elements = self.source().elements(nfd.clone());
        let weighted = weigh(&elements.ces, plan.last_variable);
        let mut key = Vec::with_capacity(nfd.len() * 4);

        // L1.
        for w in &weighted {
            match w.ce.p {
                0 => {}
                NUMERIC => key.extend_from_slice(&elements.numbers[w.ce.number as usize]),
                p => push_weight(&mut key, p),
            }
        }
        // L2.
        if plan.l2 {
            key.push(1);
            push_compressed(
                &mut key,
                weighted.iter().map(|w| w.ce.s).filter(|&s| s != 0),
            );
        }
        // LC: the case level (UTS 35 Part 5, "Case Parameters").
        if plan.case_level {
            key.push(1);
            for w in &weighted {
                let counts = if plan.l2 {
                    w.ce.p != 0 || w.ce.s != 0
                } else {
                    w.ce.p != 0
                };
                if counts {
                    key.push(1 + case_weight(w.ce.case, plan.case_first));
                }
            }
        }
        // L3.
        if plan.l3 {
            key.push(1);
            let with_case = !plan.case_level && plan.case_first != CaseFirst::Off;
            let common_case = if plan.case_first == CaseFirst::Upper {
                3
            } else {
                1
            };
            let tertiaries = weighted.iter().filter(|w| w.ce.t != 0).map(|w| {
                let mut t = w.ce.t;
                if plan.kana_fold
                    && let Some(&(_, to)) = KANA_FOLD.iter().find(|&&(from, _)| from == t)
                {
                    t = to;
                }
                if !with_case {
                    return t;
                }
                // A tertiary element (0.0.T) always gets c = 3.
                let c = if w.ce.p == 0 && w.ce.s == 0 {
                    3
                } else {
                    case_weight(w.ce.case, plan.case_first)
                };
                if c == common_case {
                    return t;
                }
                let block: u32 = match (plan.case_first, c) {
                    (CaseFirst::Upper, 1) => 0x02,
                    (CaseFirst::Upper, _) => 0x03,
                    (_, 2) => 0x87,
                    _ => 0x88,
                };
                block << 24 | (t & 0x00FF_FFFF)
            });
            push_compressed(&mut key, tertiaries);
        }
        // L4.
        if plan.l4 {
            key.push(1);
            let mut run = 0usize;
            let flush = |key: &mut Vec<u8>, run: usize| {
                if run == 0 {
                    return;
                }
                let q = (run - 1) / 64;
                let r = (run - 64 * q) as u8;
                key.extend(std::iter::repeat_n(0xFF, q));
                key.push(0xBF + r);
            };
            for w in &weighted {
                match w.l4 {
                    0 => {}
                    u32::MAX => run += 1,
                    p => {
                        flush(&mut key, run);
                        run = 0;
                        push_weight(&mut key, p);
                    }
                }
            }
            flush(&mut key, run);
        }
        // LI.
        if plan.identical {
            key.push(1);
            for &cp in &nfd {
                push_code_point(&mut key, cp);
            }
        }
        // LV.
        if plan.variation_selectors {
            key.push(1);
            for &cp in original.iter().filter(|&&c| is_variation_selector(c)) {
                push_code_point(&mut key, cp);
            }
        }
        key
    }

    /// Compares two strings by this collation.
    pub fn compare(&self, a: &str, b: &str) -> Ordering {
        match (self.sort_key(a), self.sort_key(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            _ => a.as_bytes().cmp(b.as_bytes()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, s: &str) -> Vec<u8> {
        Collation::resolve(name).unwrap().sort_key(s).unwrap()
    }

    #[test]
    fn no_zero_bytes_and_levels() {
        let k = key("und-u-ks-identic", "Résumé 42");
        assert!(!k.contains(&0));
        assert_eq!(k.iter().filter(|&&b| b == 1).count(), 3, "{k:02X?}");
    }

    #[test]
    fn identical_level_code_points_are_ordered_and_prefix_free() {
        let mut prev = Vec::new();
        for cp in [
            0xFFFEu32, 0, 0xBE, 0xBF, 0x1E82, 0x1E83, 0xFFFD, 0xFFFF, 0x10FFFF,
        ] {
            let mut b = Vec::new();
            push_code_point(&mut b, cp);
            assert!(b > prev, "{cp:X}");
            assert!(!b.contains(&0) && !b.contains(&1));
            prev = b;
        }
    }

    #[test]
    fn compression_keeps_order() {
        // common^m followed by lower/end < common^(m+1) < common^m followed by higher.
        let enc = |ws: &[u32]| {
            let mut v = Vec::new();
            push_compressed(&mut v, ws.iter().copied());
            v
        };
        let hi = 0x8604_0000;
        for m in [1usize, 2, 63, 64, 65, 129] {
            let run = vec![COMMON; m];
            let longer = vec![COMMON; m + 1];
            let mut then_hi = run.clone();
            then_hi.push(hi);
            assert!(enc(&run) < enc(&longer), "{m}");
            assert!(enc(&longer) < enc(&then_hi), "{m}");
        }
    }

    #[test]
    fn numeric_ordering() {
        let c = Collation::resolve("und-u-kn").unwrap();
        assert_eq!(c.compare("A-21", "A-123"), Ordering::Less);
        assert_eq!(c.compare("007", "7"), Ordering::Equal);
        let plain = Collation::resolve("und").unwrap();
        assert_eq!(plain.compare("A-21", "A-123"), Ordering::Greater);
    }
}
