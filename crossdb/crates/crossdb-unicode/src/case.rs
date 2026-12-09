//! Case mapping and case folding: the default case algorithms of the Unicode Standard, section 3.13.
//!
//! - [`to_lowercase`], [`to_uppercase`] and [`to_titlecase`] are R2, R1 and R3 ("Default Case Conversion"), using
//!   the full mappings of `SpecialCasing.txt` and `UnicodeData.txt`, with the casing contexts of Table 3-17.
//! - [`fold`] is R4 (`toCasefold`) with `CaseFolding.txt`: full folding (status C + F), simple folding (C + S), and
//!   the Turkic mappings (status T) as an option.
//!
//! Language-specific mappings are chosen by [`CaseLanguage`]: Turkish and Azerbaijani share the dotted and dotless i
//! rules; Lithuanian keeps the dot above i when accents follow.

use crate::generated::case::{
    CONDITIONAL_CASE, CaseContext, FOLD_FULL, FOLD_SIMPLE, FOLD_TURKIC, SIMPLE_CASE, SPECIAL_CASE,
};
use crate::segment;
use crate::table;

/// The language whose case rules apply. Every other language uses [`CaseLanguage::Default`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CaseLanguage {
    #[default]
    Default,
    /// Turkish (`tr`) and Azerbaijani (`az`).
    Turkic,
    /// Lithuanian (`lt`).
    Lithuanian,
}

impl CaseLanguage {
    /// The case language of a BCP 47 language subtag (`tr`, `az`, `lt`; anything else is the default).
    pub fn from_language(language: &str) -> CaseLanguage {
        match language.to_ascii_lowercase().as_str() {
            "tr" | "az" => CaseLanguage::Turkic,
            "lt" => CaseLanguage::Lithuanian,
            _ => CaseLanguage::Default,
        }
    }

    fn matches(self, id: &str) -> bool {
        match id {
            "" => true,
            "tr" | "az" => self == CaseLanguage::Turkic,
            "lt" => self == CaseLanguage::Lithuanian,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Lower,
    Upper,
    Title,
}

/// Table 3-17 "Context Specification for Casing". `chars[i]` is the character C being mapped. Each `*` in the
/// table is possessive: it consumes as many characters as it can, with no backup.
fn in_context(chars: &[char], i: usize, context: CaseContext) -> bool {
    // Neither class 0 nor class 230 (Above): the characters that may intervene in the ccc-based contexts.
    let skippable = |c: char| !matches!(table::ccc(c), 0 | 230);
    match context {
        CaseContext::None => true,
        CaseContext::FinalSigma => {
            // Before C: \p{cased} (\p{Case_Ignorable})*
            let mut j = i;
            while j > 0 && table::case_ignorable(chars[j - 1]) {
                j -= 1;
            }
            let before = j > 0 && table::cased(chars[j - 1]);
            // After C: !( (\p{Case_Ignorable})* \p{cased} )
            let mut k = i + 1;
            while k < chars.len() && table::case_ignorable(chars[k]) {
                k += 1;
            }
            let after = !(k < chars.len() && table::cased(chars[k]));
            before && after
        }
        CaseContext::AfterSoftDotted | CaseContext::AfterI => {
            // Before C: [\p{Soft_Dotted}] or [I], then ([^\p{ccc=230} \p{ccc=0}])*
            let mut j = i;
            while j > 0 && skippable(chars[j - 1]) {
                j -= 1;
            }
            j > 0
                && if context == CaseContext::AfterI {
                    chars[j - 1] == 'I'
                } else {
                    table::soft_dotted(chars[j - 1])
                }
        }
        CaseContext::MoreAbove | CaseContext::BeforeDot => {
            // After C: [^\p{ccc=230}\p{ccc=0}]* then [\p{ccc=230}] or U+0307
            let mut k = i + 1;
            while k < chars.len() && skippable(chars[k]) {
                k += 1;
            }
            k < chars.len()
                && if context == CaseContext::MoreAbove {
                    table::ccc(chars[k]) == 230
                } else {
                    chars[k] == '\u{307}'
                }
        }
    }
}

/// The simple mapping of `c` (`UnicodeData.txt`); `SIMPLE_CASE` rows are (code, lower, upper, title).
fn push_simple(out: &mut String, c: char, op: Op) {
    let mapped = SIMPLE_CASE
        .binary_search_by_key(&(c as u32), |r| r.0)
        .ok()
        .map(|i| {
            let r = SIMPLE_CASE[i];
            match op {
                Op::Lower => r.1,
                Op::Upper => r.2,
                Op::Title => r.3,
            }
        })
        .and_then(char::from_u32)
        .unwrap_or(c);
    out.push(mapped);
}

/// Appends the full mapping of `chars[i]`: a conditional mapping that applies, else an unconditional special
/// mapping, else the simple mapping.
fn push_mapped(out: &mut String, chars: &[char], i: usize, op: Op, language: CaseLanguage) {
    let c = chars[i];
    let pick = |lower: &'static str, title: &'static str, upper: &'static str| match op {
        Op::Lower => lower,
        Op::Upper => upper,
        Op::Title => title,
    };
    for rule in CONDITIONAL_CASE.iter().filter(|r| r.code == c as u32) {
        if language.matches(rule.language) && in_context(chars, i, rule.context) != rule.negated {
            out.push_str(pick(rule.lower, rule.title, rule.upper));
            return;
        }
    }
    if let Ok(at) = SPECIAL_CASE.binary_search_by_key(&(c as u32), |r| r.0) {
        let (_, lower, title, upper) = SPECIAL_CASE[at];
        out.push_str(pick(lower, title, upper));
        return;
    }
    push_simple(out, c, op);
}

fn map(s: &str, op: Op, language: CaseLanguage) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for i in 0..chars.len() {
        push_mapped(&mut out, &chars, i, op, language);
    }
    out
}

/// R2 `toLowercase`: maps each character to its full lowercase mapping.
pub fn to_lowercase(s: &str, language: CaseLanguage) -> String {
    map(s, Op::Lower, language)
}

/// R1 `toUppercase`: maps each character to its full uppercase mapping.
pub fn to_uppercase(s: &str, language: CaseLanguage) -> String {
    map(s, Op::Upper, language)
}

/// R3 `toTitlecase`: in each word (UAX 29 word boundaries), the first cased character F is mapped to its titlecase
/// mapping and every character after F up to the next word boundary to its lowercase mapping. Characters before F
/// are unchanged.
pub fn to_titlecase(s: &str, language: CaseLanguage) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut char_index = 0;
    for word in segment::words(s) {
        let n = word.chars().count();
        let mut seen_cased = false;
        for i in char_index..char_index + n {
            if seen_cased {
                push_mapped(&mut out, &chars, i, Op::Lower, language);
            } else if table::cased(chars[i]) {
                seen_cased = true;
                push_mapped(&mut out, &chars, i, Op::Title, language);
            } else {
                out.push(chars[i]);
            }
        }
        char_index += n;
    }
    out
}

/// Which `CaseFolding.txt` mappings [`fold`] uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FoldMode {
    /// Full folding, status C and F: may change length (`ß` folds to `ss`). The default.
    #[default]
    Full,
    /// Simple folding, status C and S: one code point to one code point.
    Simple,
}

/// Case folding options.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FoldOptions {
    pub mode: FoldMode,
    /// Apply the Turkic mappings (status T): `I` folds to dotless `ı`, and `İ` to `i`.
    pub turkic: bool,
}

/// R4 `toCasefold`: maps each character to its case folding.
pub fn fold(s: &str, options: FoldOptions) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let cp = c as u32;
        if options.turkic
            && let Some(m) = table::keyed(FOLD_TURKIC, cp).and_then(char::from_u32)
        {
            out.push(m);
            continue;
        }
        match options.mode {
            FoldMode::Full => match table::keyed(FOLD_FULL, cp) {
                Some(m) => out.push_str(m),
                None => out.push(c),
            },
            FoldMode::Simple => out.push(
                table::keyed(FOLD_SIMPLE, cp)
                    .and_then(char::from_u32)
                    .unwrap_or(c),
            ),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: CaseLanguage = CaseLanguage::Default;
    const TR: CaseLanguage = CaseLanguage::Turkic;
    const LT: CaseLanguage = CaseLanguage::Lithuanian;

    #[test]
    fn full_mappings_change_length() {
        assert_eq!(to_uppercase("straße", D), "STRASSE");
        assert_eq!(to_titlecase("ǆemal", D), "ǅemal");
        assert_eq!(to_lowercase("İ", D), "i\u{307}");
    }

    #[test]
    fn final_sigma() {
        assert_eq!(to_lowercase("ΟΔΟΣ", D), "οδος");
        assert_eq!(to_lowercase("ΟΔΟΣ ΟΔΟΣ", D), "οδος οδος");
        // Not final: a cased letter follows.
        assert_eq!(to_lowercase("ΣΑ", D), "σα");
        // A lone sigma has no cased letter before it.
        assert_eq!(to_lowercase("Σ", D), "σ");
        // Case-ignorable characters may intervene.
        assert_eq!(to_lowercase("ΑΣ'", D), "ας'");
    }

    #[test]
    fn turkic_dotted_and_dotless_i() {
        assert_eq!(to_lowercase("I", TR), "ı");
        assert_eq!(to_lowercase("İ", TR), "i");
        assert_eq!(to_uppercase("i", TR), "İ");
        assert_eq!(to_uppercase("ı", TR), "I");
        // Before_Dot: I followed by U+0307 lowercases to i, and After_I removes the U+0307.
        assert_eq!(to_lowercase("I\u{307}", TR), "i");
        assert_eq!(to_lowercase("I", D), "i");
    }

    #[test]
    fn lithuanian_keeps_the_dot_with_accents() {
        // More_Above: I followed by an accent above keeps a combining dot above.
        assert_eq!(to_lowercase("I\u{300}", LT), "i\u{307}\u{300}");
        assert_eq!(to_lowercase("Ì", LT), "i\u{307}\u{300}");
        // After_Soft_Dotted: uppercasing removes the dot.
        assert_eq!(to_uppercase("i\u{307}", LT), "I");
        assert_eq!(to_uppercase("i\u{307}", D), "I\u{307}");
    }

    #[test]
    fn titlecase_per_word() {
        assert_eq!(to_titlecase("hello wORLD", D), "Hello World");
        assert_eq!(to_titlecase("'quoted'", D), "'Quoted'");
        // "3rd" is one word (WB10), and R3 titlecases its first cased character, the r.
        assert_eq!(to_titlecase("3rd", D), "3Rd");
        assert_eq!(to_titlecase("istanbul", TR), "İstanbul");
    }

    #[test]
    fn folding_modes() {
        let full = FoldOptions::default();
        let simple = FoldOptions {
            mode: FoldMode::Simple,
            turkic: false,
        };
        assert_eq!(fold("Straße", full), "strasse");
        assert_eq!(fold("Straße", simple), "straße");
        assert_eq!(fold("ΣΊΣΥΦΟΣ", full), "σίσυφοσ");
        assert_eq!(fold("İ", full), "i\u{307}");
        assert_eq!(
            fold(
                "I İ",
                FoldOptions {
                    mode: FoldMode::Full,
                    turkic: true
                }
            ),
            "ı i"
        );
        assert_eq!(fold("ﬃ", full), "ffi");
    }
}
