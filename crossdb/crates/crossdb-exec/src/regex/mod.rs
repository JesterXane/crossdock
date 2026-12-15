//! Regular expressions for `LIKE_REGEX` and `SIMILAR TO` (DB 41, decisions 30 and 36 to 40).
//!
//! Both pattern languages parse into one [`hir::Hir`], compile into one [`prog::Prog`] (a Thompson NFA), and run
//! on finite automata only, so matching takes time linear in the text for a given pattern and no pattern can make
//! it backtrack exponentially: the lazily built [`dfa::Dfa`] answers match tests, and the Pike VM
//! ([`prog::pike`]) finds where a match is and what its groups captured. Back-references, which no finite automaton
//! can match, are refused.
//!
//! - [`xquery`]: XQuery's regular expressions (XSD 1.1 Part 2 with F&O 3.1's additions), for `LIKE_REGEX`.
//! - [`similar`]: SQL's `SIMILAR TO` patterns.
//! - [`set`]: sets of code points and case-variants.
//!
//! Characters are compared by code point; a collation on the operand is ignored (decision 39).

pub mod dfa;
pub mod ecma;
pub mod hir;
pub mod prog;
pub mod set;
pub mod similar;
pub mod xquery;

use std::fmt;
use std::sync::Mutex;

use crate::error::Result;
use dfa::Dfa;
use prog::Prog;

/// A compiled regular expression, shareable between threads.
pub struct Regex {
    prog: Prog,
    /// The DFA cache. A thread that finds it busy runs the Pike VM instead of waiting.
    dfa: Mutex<Dfa>,
}

impl fmt::Debug for Regex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Regex")
            .field("insts", &self.prog.insts.len())
            .field("anchored", &self.prog.anchored)
            .finish()
    }
}

impl Regex {
    fn new(prog: Prog) -> Regex {
        let dfa = Mutex::new(Dfa::new(&prog));
        Regex { prog, dfa }
    }

    /// A `LIKE_REGEX` pattern with its flags (`s`, `m`, `i`, `x`, `q`). It matches if it matches any part of the
    /// text (F&O 3.1, `fn:matches`).
    pub fn xquery(pattern: &str, flags: &str) -> Result<Regex> {
        let flags = xquery::Flags::parse(flags)?;
        let (hir, groups) = xquery::parse(pattern, flags)?;
        Ok(Regex::new(Prog::compile(&hir, groups, false)?))
    }

    /// A `SIMILAR TO` pattern with its optional escape character. It matches only the whole text.
    pub fn similar(pattern: &str, escape: Option<&str>) -> Result<Regex> {
        let hir = similar::parse(pattern, escape)?;
        Ok(Regex::new(Prog::compile(&hir, 0, true)?))
    }

    /// Whether the pattern matches `text`.
    pub fn is_match(&self, text: &str) -> bool {
        match self.dfa.try_lock() {
            Ok(mut dfa) => dfa.is_match(&self.prog, text),
            Err(_) => prog::pike(&self.prog, text).is_some(),
        }
    }

    /// The byte range of the leftmost match, with leftmost-first priority.
    pub fn find(&self, text: &str) -> Option<(usize, usize)> {
        self.captures(text)
            .and_then(|c| c.first().copied().flatten())
    }

    /// The byte range of the whole match (index 0) and of each capturing group (from 1); a group that took no part
    /// in the match is `None`.
    pub fn captures(&self, text: &str) -> Option<Vec<Option<(usize, usize)>>> {
        let slots = prog::pike(&self.prog, text)?;
        Some(
            slots
                .chunks(2)
                .map(|p| match (p[0], p[1]) {
                    (Some(a), Some(b)) => Some((a, b)),
                    _ => None,
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(p: &str, flags: &str, text: &str) -> bool {
        let r = Regex::xquery(p, flags).unwrap();
        let dfa = r.is_match(text);
        let pike = prog::pike(&r.prog, text).is_some();
        assert_eq!(
            dfa, pike,
            "DFA and Pike VM disagree on {p:?} /{flags} against {text:?}"
        );
        dfa
    }

    fn s(p: &str, esc: Option<&str>, text: &str) -> bool {
        let r = Regex::similar(p, esc).unwrap();
        let dfa = r.is_match(text);
        assert_eq!(
            dfa,
            prog::pike(&r.prog, text).is_some(),
            "{p:?} against {text:?}"
        );
        dfa
    }

    #[test]
    fn xquery_matches_anywhere() {
        assert!(m("b", "", "abc"));
        assert!(!m("d", "", "abc"));
        assert!(m("^a", "", "abc") && !m("^b", "", "abc"));
        assert!(m("c$", "", "abc") && !m("b$", "", "abc"));
        assert!(m("a.c", "", "abc") && !m("a.c", "", "a\nc") && m("a.c", "s", "a\nc"));
        assert!(m("(ab)+c", "", "xxababcx"));
        assert!(m("a{2,3}", "", "baab") && !m("^a{2,3}$", "", "aaaa"));
        assert!(m("^$", "", "") && m("", "", "abc"));
        assert!(m("colou?r", "", "color") && m("colou?r", "", "colour"));
        assert!(m("a|b|c", "", "zzc") && !m("a|b", "", "zzc"));
        assert!(m("\\d+", "", "x\u{0663}y")); // ARABIC-INDIC DIGIT THREE is Nd
        assert!(m("^\\p{Lu}\\p{Ll}+$", "", "Hello"));
        assert!(m("[\\p{IsGreekandCoptic}]", "", "\u{03B1}"));
        assert!(m("^[a-z-[aeiou]]+$", "", "bcd") && !m("^[a-z-[aeiou]]+$", "", "bad"));
    }

    #[test]
    fn xquery_flags_follow_f_and_o() {
        // m: ^ after a newline that is not the last character; $ before a newline.
        assert!(m("^b", "m", "a\nb") && !m("^b", "", "a\nb"));
        assert!(m("a$", "m", "a\nb") && !m("a$", "", "a\nb"));
        assert!(!m("^$", "m", "a\n")); // the final newline starts no line
        assert!(m("a$", "m", "a\n") && !m("a\n$", "m", "a\n"));
        // i: characters and ranges, not \p{..}.
        assert!(m("^HELLO$", "i", "hello") && !m("^HELLO$", "", "hello"));
        assert!(m("^[A-Z]+$", "i", "abc") && m("k", "i", "\u{212A}"));
        assert!(m("^[^Q]$", "i", "a") && !m("^[^Q]$", "i", "q"));
        assert!(!m("\\p{Lu}", "i", "abc"));
        assert!(m("^[A-Z-[IO]]$", "i", "b") && !m("^[A-Z-[IO]]$", "i", "i"));
        // x: whitespace removed outside classes.
        assert!(m("hello world", "x", "helloworld") && !m("hello[ ]world", "x", "helloworld"));
        assert!(m("hello\\ sworld", "x", "hello world"));
        // q: everything literal; i still applies.
        assert!(!m(".*", "q", "abcd") && m("B. OBAMA", "iq", "Mr. B. Obama"));
    }

    #[test]
    fn reluctant_and_captures() {
        let r = Regex::xquery("a(b+?)(b*)", "").unwrap();
        assert_eq!(
            r.captures("xabbb"),
            Some(vec![Some((1, 5)), Some((2, 3)), Some((3, 5))])
        );
        let r = Regex::xquery("(?:a|(b))+", "").unwrap();
        assert_eq!(r.captures("ab"), Some(vec![Some((0, 2)), Some((1, 2))]));
        assert_eq!(Regex::xquery("b+", "").unwrap().find("abbc"), Some((1, 3)));
        assert_eq!(Regex::xquery("b+?", "").unwrap().find("abbc"), Some((1, 2)));
        assert_eq!(Regex::xquery("x", "").unwrap().find("abbc"), None);
    }

    #[test]
    fn linear_time_on_pathological_patterns() {
        // (a*)*b against many a's backtracks exponentially in a backtracking engine.
        let text = "a".repeat(10_000);
        assert!(!m("(a*)*b", "", &text));
        assert!(!m("^(a|aa)+$", "", &format!("{text}b")));
    }

    #[test]
    fn size_limit() {
        let e = Regex::xquery("(a{1000}){2000}", "").unwrap_err();
        assert!(e.to_string().contains("too large"));
    }

    #[test]
    fn similar_matches_whole_text() {
        assert!(s("abc", None, "abc") && !s("a", None, "abc"));
        assert!(s("%(b|d)%", None, "abc") && !s("(b|c)%", None, "abc"));
        assert!(s("a_c", None, "abc") && s("a_c", None, "a\nc"));
        assert!(s("a.c", None, "a.c") && !s("a.c", None, "abc"));
        assert!(s("[a-c]+", None, "abcabc") && !s("[a-c]+", None, "abd"));
        assert!(s("[^a-c]*", None, "xyz") && !s("[^a-c]*", None, "xaz"));
        assert!(s("[]a]+", None, "]a]") && s("[a-]+", None, "a-a"));
        assert!(s("[[:alpha:]]+[[:digit:]]{2}", None, "ab12"));
        assert!(s("a{2,}", None, "aaa") && !s("a{2,}", None, "a"));
        assert!(s("100!%", Some("!"), "100%") && !s("100!%", Some("!"), "1000"));
        assert!(s("a\\b", None, "a\\b")); // no escape character without ESCAPE
        assert!(s("[!]]", Some("!"), "]"));
        assert!(s("", None, "") && !s("", None, "a"));
    }

    #[test]
    fn dfa_cache_stays_bounded() {
        // Many distinct states: (a|b)*a(a|b){12} needs 2^13 DFA states.
        let r = Regex::xquery("^(a|b)*a(a|b){12}$", "").unwrap();
        let mut text = String::new();
        for i in 0..20_000u32 {
            text.push(if i.wrapping_mul(2_654_435_761) >> 31 == 1 {
                'a'
            } else {
                'b'
            });
        }
        let expected = text.as_bytes()[text.len() - 13] == b'a';
        assert_eq!(r.is_match(&text), expected);
        assert_eq!(prog::pike(&r.prog, &text).is_some(), expected);
        assert!(r.dfa.lock().unwrap().states() <= dfa::MAX_STATES);
    }
}
