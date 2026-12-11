//! Unicode normalization: NFD, NFC, NFKD and NFKC (UAX 15, Unicode Normalization Forms; the algorithm is the
//! Unicode Standard, section 3.11).
//!
//! The proven design (rule 22: spike JAM-943 waits until after the MVP): full decomposition from generated tables,
//! the Canonical Ordering Algorithm (a stable sort of each run of non-starters by Canonical_Combining_Class), then,
//! for the composed forms, the Canonical Composition Algorithm. Hangul syllables are decomposed and composed
//! algorithmically (section 3.12, "Conjoining Jamo Behavior").
//!
//! Text is not forced into any form on write (DB 24 decision, 2026-12-08); callers normalize when they need to.

use crate::generated::norm::{CANONICAL, COMPATIBILITY, COMPOSITIONS};
use crate::table::{ccc, keyed};

/// A normalization form.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    /// Canonical decomposition.
    Nfd,
    /// Canonical decomposition, then canonical composition.
    Nfc,
    /// Compatibility decomposition.
    Nfkd,
    /// Compatibility decomposition, then canonical composition.
    Nfkc,
}

impl Form {
    fn compat(self) -> bool {
        matches!(self, Form::Nfkd | Form::Nfkc)
    }

    fn composed(self) -> bool {
        matches!(self, Form::Nfc | Form::Nfkc)
    }
}

// Hangul constants: the Unicode Standard, section 3.12, "Common Constants".
const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

fn scalar(cp: u32) -> char {
    char::from_u32(cp).expect("the Hangul arithmetic stays inside the Hangul blocks")
}

/// Appends the full decomposition of `c` to `out` (not yet canonically ordered).
fn decompose_char(c: char, compat: bool, out: &mut Vec<char>) {
    let cp = c as u32;
    if (S_BASE..S_BASE + S_COUNT).contains(&cp) {
        let s = cp - S_BASE;
        out.push(scalar(L_BASE + s / N_COUNT));
        out.push(scalar(V_BASE + (s % N_COUNT) / T_COUNT));
        let t = s % T_COUNT;
        if t != 0 {
            out.push(scalar(T_BASE + t));
        }
        return;
    }
    let mapped = if compat {
        keyed(COMPATIBILITY, cp).or_else(|| keyed(CANONICAL, cp))
    } else {
        keyed(CANONICAL, cp)
    };
    match mapped {
        Some(d) => out.extend(d.chars()),
        None => out.push(c),
    }
}

/// The Canonical Ordering Algorithm: each maximal run of characters with a non-zero combining class is sorted,
/// stably, by combining class.
fn reorder(chars: &mut [char]) {
    let mut i = 0;
    while i < chars.len() {
        if ccc(chars[i]) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && ccc(chars[i]) != 0 {
            i += 1;
        }
        chars[start..i].sort_by_key(|&c| ccc(c));
    }
}

/// The full, canonically ordered decomposition of `s`: NFD, or NFKD when `compat` is set.
pub fn decompose(s: &str, compat: bool) -> Vec<char> {
    let mut out = Vec::with_capacity(s.len());
    for c in s.chars() {
        decompose_char(c, compat, &mut out);
    }
    reorder(&mut out);
    out
}

/// The NFD of a sequence of code points that may include surrogates, which pass through unchanged (they have no
/// decomposition and combining class 0). Collation needs this for the ill-formed strings of UTS 10's conformance
/// files (UTS 10, section 10.1.1).
pub(crate) fn nfd_code_points(cps: &[u32]) -> Vec<u32> {
    let mut chars = Vec::with_capacity(cps.len());
    let mut out = Vec::with_capacity(cps.len());
    for &cp in cps {
        match char::from_u32(cp) {
            Some(c) => decompose_char(c, false, &mut chars),
            None => {
                reorder(&mut chars);
                out.extend(chars.drain(..).map(|c| c as u32));
                out.push(cp);
            }
        }
    }
    reorder(&mut chars);
    out.extend(chars.into_iter().map(|c| c as u32));
    out
}

/// The primary composite of `a` followed by `b`, if there is one.
fn compose_pair(a: char, b: char) -> Option<char> {
    let (a, b) = (a as u32, b as u32);
    // Hangul: L + V gives LV; LV + T gives LVT.
    if (L_BASE..L_BASE + L_COUNT).contains(&a) && (V_BASE..V_BASE + V_COUNT).contains(&b) {
        return Some(scalar(
            S_BASE + ((a - L_BASE) * V_COUNT + (b - V_BASE)) * T_COUNT,
        ));
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&a)
        && (a - S_BASE).is_multiple_of(T_COUNT)
        && (T_BASE + 1..T_BASE + T_COUNT).contains(&b)
    {
        return Some(scalar(a + (b - T_BASE)));
    }
    COMPOSITIONS
        .binary_search_by(|&(x, y, _)| (x, y).cmp(&(a, b)))
        .ok()
        .map(|i| scalar(COMPOSITIONS[i].2))
}

/// The Canonical Composition Algorithm over a canonically ordered decomposition.
fn compose(chars: Vec<char>) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    // The last starter in `out`, and the combining class of the last character after it (`None`: nothing after it).
    let mut starter: Option<usize> = None;
    let mut last_class: Option<u8> = None;
    for c in chars {
        let class = ccc(c);
        if let Some(at) = starter {
            // `c` is blocked from the starter if a character between them is a starter or has a class >= c's.
            let blocked = matches!(last_class, Some(l) if l == 0 || l >= class);
            if !blocked && let Some(composite) = compose_pair(out[at], c) {
                out[at] = composite;
                continue;
            }
        }
        if class == 0 {
            starter = Some(out.len());
            last_class = None;
        } else {
            last_class = Some(class);
        }
        out.push(c);
    }
    out
}

/// `s` in normalization form `form`.
pub fn normalize(s: &str, form: Form) -> String {
    let d = decompose(s, form.compat());
    if form.composed() {
        compose(d).into_iter().collect()
    } else {
        d.into_iter().collect()
    }
}

/// Whether `s` is already in normalization form `form`.
pub fn is_normalized(s: &str, form: Form) -> bool {
    normalize(s, form) == s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_four_forms() {
        // U+1E9B LATIN SMALL LETTER LONG S WITH DOT ABOVE + U+0323: UAX 15's Figure 6 example.
        let s = "\u{1E9B}\u{0323}";
        assert_eq!(normalize(s, Form::Nfd), "\u{017F}\u{0323}\u{0307}");
        assert_eq!(normalize(s, Form::Nfc), "\u{1E9B}\u{0323}");
        assert_eq!(normalize(s, Form::Nfkd), "s\u{0323}\u{0307}");
        assert_eq!(normalize(s, Form::Nfkc), "\u{1E69}");
    }

    #[test]
    fn hangul() {
        assert_eq!(normalize("\u{AC01}", Form::Nfd), "\u{1100}\u{1161}\u{11A8}");
        assert_eq!(normalize("\u{1100}\u{1161}\u{11A8}", Form::Nfc), "\u{AC01}");
        assert_eq!(normalize("\u{1100}\u{1161}", Form::Nfc), "\u{AC00}");
    }

    #[test]
    fn blocked_marks_do_not_compose() {
        // a + U+0301 composes to á; a second U+0301 is blocked by the first (same class).
        assert_eq!(
            normalize("a\u{0301}\u{0301}", Form::Nfc),
            "\u{00E1}\u{0301}"
        );
        // Marks are reordered: U+0323 (class 220) moves before U+0301 (230), and both compose in turn.
        assert_eq!(
            normalize("e\u{0301}\u{0323}", Form::Nfd),
            "e\u{0323}\u{0301}"
        );
        assert!(is_normalized("caf\u{00E9}", Form::Nfc));
        assert!(!is_normalized("cafe\u{0301}", Form::Nfc));
    }
}
