//! Text segmentation: extended grapheme clusters, words and sentences, as UAX 29 (revision 49, Unicode 18.0.0)
//! defines them in sections 3.1.1, 4.1.1 and 5.1.1. No tailoring is applied.
//!
//! Each `*_boundaries` function returns every boundary as a byte offset into the text, including 0 and the text's
//! length (rules GB1/GB2, WB1/WB2, SB1/SB2); empty text has no boundaries. The rules are applied in order at each
//! position, and the first rule that matches decides.

use crate::generated::props::{Gcb, InCb, Sb, Wb};
use crate::table;

fn split<'a>(s: &'a str, bounds: Vec<usize>) -> impl Iterator<Item = &'a str> + 'a {
    let pairs: Vec<(usize, usize)> = bounds.windows(2).map(|w| (w[0], w[1])).collect();
    pairs.into_iter().map(move |(a, b)| &s[a..b])
}

fn chars_of(s: &str) -> Vec<(usize, char)> {
    s.char_indices().collect()
}

fn finish(s: &str, mut bounds: Vec<usize>) -> Vec<usize> {
    if !s.is_empty() {
        bounds.insert(0, 0);
        bounds.push(s.len());
    }
    bounds
}

// ---------------------------------------------------------------------------------------------------------------
// Grapheme clusters (section 3.1.1)
// ---------------------------------------------------------------------------------------------------------------

/// Extended grapheme cluster boundaries.
pub fn grapheme_boundaries(s: &str) -> Vec<usize> {
    let cs = chars_of(s);
    let props: Vec<Gcb> = cs.iter().map(|&(_, c)| table::gcb(c)).collect();
    let ri = ri_runs(&props, |x| x == Gcb::RegionalIndicator);
    let mut bounds = Vec::new();
    for i in 1..cs.len() {
        if grapheme_break(&cs, &props, &ri, i) {
            bounds.push(cs[i].0);
        }
    }
    finish(s, bounds)
}

/// `runs[i]` is the number of consecutive values ending at `i` (inclusive) for which `is_ri` holds. One pass, so
/// the regional-indicator rules (GB12/GB13, WB15/WB16) cost O(1) per position instead of rescanning the run.
fn ri_runs<P: Copy>(props: &[P], is_ri: impl Fn(P) -> bool) -> Vec<usize> {
    let mut runs = Vec::with_capacity(props.len());
    let mut run = 0;
    for &x in props {
        run = if is_ri(x) { run + 1 } else { 0 };
        runs.push(run);
    }
    runs
}

/// Is there a boundary between `cs[i - 1]` and `cs[i]`? `ri` is [`ri_runs`] of `p`.
fn grapheme_break(cs: &[(usize, char)], p: &[Gcb], ri: &[usize], i: usize) -> bool {
    use Gcb::*;
    let (a, b) = (p[i - 1], p[i]);
    // GB3: CR × LF
    if a == CR && b == LF {
        return false;
    }
    // GB4: (Control | CR | LF) ÷    GB5: ÷ (Control | CR | LF)
    if matches!(a, Control | CR | LF) || matches!(b, Control | CR | LF) {
        return true;
    }
    // GB6: L × (L | V | LV | LVT)
    if a == L && matches!(b, L | V | LV | LVT) {
        return false;
    }
    // GB7: (LV | V) × (V | T)
    if matches!(a, LV | V) && matches!(b, V | T) {
        return false;
    }
    // GB8: (LVT | T) × T
    if matches!(a, LVT | T) && b == T {
        return false;
    }
    // GB9: × (Extend | ZWJ)    GB9a: × SpacingMark    GB9b: Prepend ×
    if matches!(b, Extend | ZWJ | SpacingMark) || a == Prepend {
        return false;
    }
    // GB9c: \p{InCB=Linker} \p{InCB=Extend}* × \p{InCB=Consonant}
    if table::incb(cs[i].1) == InCb::Consonant {
        let mut j = i;
        while j > 0 && table::incb(cs[j - 1].1) == InCb::Extend {
            j -= 1;
        }
        if j > 0 && table::incb(cs[j - 1].1) == InCb::Linker {
            return false;
        }
    }
    // GB11: \p{Extended_Pictographic} Extend* ZWJ × \p{Extended_Pictographic}
    if a == ZWJ && table::extended_pictographic(cs[i].1) {
        let mut j = i - 1;
        while j > 0 && p[j - 1] == Extend {
            j -= 1;
        }
        if j > 0 && table::extended_pictographic(cs[j - 1].1) {
            return false;
        }
    }
    // GB12, GB13: do not break between regional indicators if an odd number of them precede the break point.
    if a == RegionalIndicator && b == RegionalIndicator && ri[i - 1] % 2 == 1 {
        return false;
    }
    // GB999: Any ÷ Any
    true
}

/// Extended grapheme clusters.
pub fn graphemes(s: &str) -> impl Iterator<Item = &str> {
    split(s, grapheme_boundaries(s))
}

// ---------------------------------------------------------------------------------------------------------------
// Ignore rules WB4 and SB5 (section 6.2): `X (Extend | Format | ...)* → X`.
// ---------------------------------------------------------------------------------------------------------------

/// The characters that the ignore rule keeps, in order: `kept[k]` is an index into the text's characters. A
/// character is absorbed (ignored) when it is ignorable and the character before it is not one of the rule's
/// exceptions (`sot` is handled by the first character always being kept).
fn kept<P: Copy>(
    props: &[P],
    ignorable: impl Fn(P) -> bool,
    exception: impl Fn(P) -> bool,
) -> Vec<usize> {
    let mut kept = Vec::with_capacity(props.len());
    for i in 0..props.len() {
        if i == 0 || !ignorable(props[i]) || exception(props[i - 1]) {
            kept.push(i);
        }
    }
    kept
}

// ---------------------------------------------------------------------------------------------------------------
// Words (section 4.1.1)
// ---------------------------------------------------------------------------------------------------------------

/// Word boundaries.
pub fn word_boundaries(s: &str) -> Vec<usize> {
    use Wb::*;
    let cs = chars_of(s);
    let p: Vec<Wb> = cs.iter().map(|&(_, c)| table::wb(c)).collect();
    let keep = kept(
        &p,
        |x| matches!(x, Extend | Format | ZWJ),
        |x| matches!(x, CR | LF | Newline),
    );
    // For each character, the position in `keep` of the kept character that it is, or that absorbed it.
    let mut owner = vec![0usize; cs.len()];
    let mut k = 0;
    for (i, o) in owner.iter_mut().enumerate() {
        if k + 1 < keep.len() && keep[k + 1] == i {
            k += 1;
        }
        *o = k;
    }
    let kp = |k: usize| p[keep[k]];
    let kept_props: Vec<Wb> = keep.iter().map(|&i| p[i]).collect();
    let ri = ri_runs(&kept_props, |x| x == RegionalIndicator);
    let ah = |x: Wb| matches!(x, ALetter | HebrewLetter);
    let mid_num_let_q = |x: Wb| matches!(x, MidNumLet | SingleQuote);

    let mut bounds = Vec::new();
    for i in 1..cs.len() {
        let (raw_a, b) = (p[i - 1], p[i]);
        // WB3: CR × LF
        if raw_a == CR && b == LF {
            continue;
        }
        // WB3a: (Newline | CR | LF) ÷    WB3b: ÷ (Newline | CR | LF)
        if matches!(raw_a, Newline | CR | LF) || matches!(b, Newline | CR | LF) {
            bounds.push(cs[i].0);
            continue;
        }
        // WB3c: ZWJ × \p{Extended_Pictographic}
        if raw_a == ZWJ && table::extended_pictographic(cs[i].1) {
            continue;
        }
        // WB3d: WSegSpace × WSegSpace
        if raw_a == WSegSpace && b == WSegSpace {
            continue;
        }
        // WB4: X (Extend | Format | ZWJ)* → X, which also gives Any × (Format | Extend | ZWJ).
        if keep[owner[i]] != i {
            continue;
        }
        // From here, `ka` is the kept character before this one, and `kb` this one.
        let kb = owner[i];
        let ka = kb - 1;
        let a = kp(ka);
        let before_a = if ka > 0 { Some(kp(ka - 1)) } else { None };
        let after_b = if kb + 1 < keep.len() {
            Some(kp(kb + 1))
        } else {
            None
        };
        let no_break =
            // WB5: AHLetter × AHLetter
            (ah(a) && ah(b))
            // WB6: AHLetter × (MidLetter | MidNumLetQ) AHLetter
            || (ah(a) && (b == MidLetter || mid_num_let_q(b)) && after_b.is_some_and(ah))
            // WB7: AHLetter (MidLetter | MidNumLetQ) × AHLetter
            || ((a == MidLetter || mid_num_let_q(a)) && ah(b) && before_a.is_some_and(ah))
            // WB7a: Hebrew_Letter × Single_Quote
            || (a == HebrewLetter && b == SingleQuote)
            // WB7b: Hebrew_Letter × Double_Quote Hebrew_Letter
            || (a == HebrewLetter && b == DoubleQuote && after_b == Some(HebrewLetter))
            // WB7c: Hebrew_Letter Double_Quote × Hebrew_Letter
            || (a == DoubleQuote && b == HebrewLetter && before_a == Some(HebrewLetter))
            // WB8: Numeric × Numeric    WB9: AHLetter × Numeric    WB10: Numeric × AHLetter
            || ((a == Numeric || ah(a)) && (b == Numeric || ah(b)) && (a == Numeric || b == Numeric))
            // WB11: Numeric (MidNum | MidNumLetQ) × Numeric
            || ((a == MidNum || mid_num_let_q(a)) && b == Numeric && before_a == Some(Numeric))
            // WB12: Numeric × (MidNum | MidNumLetQ) Numeric
            || (a == Numeric && (b == MidNum || mid_num_let_q(b)) && after_b == Some(Numeric))
            // WB13: Katakana × Katakana
            || (a == Katakana && b == Katakana)
            // WB13a: (AHLetter | Numeric | Katakana | ExtendNumLet) × ExtendNumLet
            || ((ah(a) || matches!(a, Numeric | Katakana | ExtendNumLet)) && b == ExtendNumLet)
            // WB13b: ExtendNumLet × (AHLetter | Numeric | Katakana)
            || (a == ExtendNumLet && (ah(b) || matches!(b, Numeric | Katakana)))
            // WB15, WB16: an odd number of regional indicators before the break point.
            || (a == RegionalIndicator && b == RegionalIndicator && ri[ka] % 2 == 1);
        // WB999: Any ÷ Any
        if !no_break {
            bounds.push(cs[i].0);
        }
    }
    finish(s, bounds)
}

/// Words: the text between word boundaries, including the segments of spaces and punctuation between words.
pub fn words(s: &str) -> impl Iterator<Item = &str> {
    split(s, word_boundaries(s))
}

// ---------------------------------------------------------------------------------------------------------------
// Sentences (section 5.1.1)
// ---------------------------------------------------------------------------------------------------------------

/// Sentence boundaries.
pub fn sentence_boundaries(s: &str) -> Vec<usize> {
    use Sb::*;
    let cs = chars_of(s);
    let p: Vec<Sb> = cs.iter().map(|&(_, c)| table::sb(c)).collect();
    let para_sep = |x: Sb| matches!(x, Sep | CR | LF);
    let sa_term = |x: Sb| matches!(x, STerm | ATerm);
    // SB5: X (Extend | Format)* → X, except after sot, ParaSep, and within CRLF.
    let keep = kept(&p, |x| matches!(x, Extend | Format), para_sep);
    let kp = |k: usize| p[keep[k]];

    // The contexts of SB8 to SB11, for each kept index `k`, computed in one forward pass so that every rule costs
    // O(1) per position (a backward rescan per position is quadratic on long runs of Close or Sp):
    // - `close[k]`: the terminator (STerm or ATerm) of a `SATerm Close*` that ends at `k`, or None;
    // - `close_sp[k]`: the same for `SATerm Close* Sp*`;
    // - `close_sp_para[k]`: the same for `SATerm Close* Sp* ParaSep?`.
    let n = keep.len();
    let (mut close, mut close_sp, mut close_sp_para) =
        (vec![None; n], vec![None; n], vec![None; n]);
    for k in 0..n {
        let x = kp(k);
        let prev = |v: &Vec<Option<Sb>>| if k > 0 { v[k - 1] } else { None };
        close[k] = if sa_term(x) {
            Some(x)
        } else if x == Close {
            prev(&close)
        } else {
            None
        };
        close_sp[k] = if x == Sp { prev(&close_sp) } else { close[k] };
        close_sp_para[k] = if para_sep(x) {
            prev(&close_sp)
        } else {
            close_sp[k]
        };
    }
    // `next_stop[k]`: the first kept index at or after `k` whose value is OLetter, Upper, Lower, ParaSep or SATerm
    // (the characters SB8's `( ¬(OLetter | Upper | Lower | ParaSep | SATerm) )*` cannot skip), or `n`. One backward
    // pass, so SB8's look-ahead is O(1) per position.
    let mut next_stop = vec![n; n + 1];
    for k in (0..n).rev() {
        let x = kp(k);
        next_stop[k] = if matches!(x, OLetter | Upper | Lower) || para_sep(x) || sa_term(x) {
            k
        } else {
            next_stop[k + 1]
        };
    }

    let mut bounds = Vec::new();
    let mut k = 0;
    for i in 1..cs.len() {
        let (raw_a, b) = (p[i - 1], p[i]);
        // SB3: CR × LF
        if raw_a == CR && b == LF {
            k += 1;
            continue;
        }
        // SB4: ParaSep ÷
        if para_sep(raw_a) {
            bounds.push(cs[i].0);
            k += 1;
            continue;
        }
        // SB5: absorbed Extend and Format characters: Any × (Format | Extend)
        if k + 1 >= keep.len() || keep[k + 1] != i {
            continue;
        }
        k += 1;
        let (ka, kb) = (k - 1, k);
        let a = kp(ka);
        let before_a = if ka > 0 { Some(kp(ka - 1)) } else { None };
        // SB6: ATerm × Numeric
        if a == ATerm && b == Numeric {
            continue;
        }
        // SB7: (Upper | Lower) ATerm × Upper
        if a == ATerm && b == Upper && matches!(before_a, Some(Upper | Lower)) {
            continue;
        }
        // SB8: ATerm Close* Sp* × ( ¬(OLetter | Upper | Lower | ParaSep | SATerm) )* Lower
        if close_sp[ka] == Some(ATerm) {
            let j = next_stop[kb];
            if j < n && kp(j) == Lower {
                continue;
            }
        }
        // SB8a: SATerm Close* Sp* × (SContinue | SATerm)
        if close_sp[ka].is_some() && (b == SContinue || sa_term(b)) {
            continue;
        }
        // SB9: SATerm Close* × (Close | Sp | ParaSep)
        if close[ka].is_some() && (matches!(b, Close | Sp) || para_sep(b)) {
            continue;
        }
        // SB10: SATerm Close* Sp* × (Sp | ParaSep)
        if close_sp[ka].is_some() && (b == Sp || para_sep(b)) {
            continue;
        }
        // SB11: SATerm Close* Sp* ParaSep? ÷
        if close_sp_para[ka].is_some() {
            bounds.push(cs[i].0);
            continue;
        }
        // SB998: Any × Any
    }
    finish(s, bounds)
}

/// Sentences.
pub fn sentences(s: &str) -> impl Iterator<Item = &str> {
    split(s, sentence_boundaries(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_has_no_boundaries() {
        assert!(grapheme_boundaries("").is_empty());
        assert!(word_boundaries("").is_empty());
        assert!(sentence_boundaries("").is_empty());
    }

    #[test]
    fn examples() {
        assert_eq!(
            graphemes("e\u{301}x").collect::<Vec<_>>(),
            ["e\u{301}", "x"]
        );
        assert_eq!(graphemes("🇸🇪🇩🇪").collect::<Vec<_>>(), ["🇸🇪", "🇩🇪"]);
        assert_eq!(
            words("e.g. can't 3.14").collect::<Vec<_>>(),
            ["e.g", ".", " ", "can't", " ", "3.14"]
        );
        // The default rules break after "Mr. ": SB8 only keeps a lowercase continuation together.
        assert_eq!(
            sentences("Mr. Smith left. he was late.").collect::<Vec<_>>(),
            ["Mr. ", "Smith left. he was late."]
        );
    }
}
