//! Text functions: `LIKE`, `SUBSTRING`, `TRIM`, `OVERLAY`, `POSITION`, padding, case mapping and lengths. A
//! character is a Unicode code point, as in PostgreSQL
//! ([String Functions](https://www.postgresql.org/docs/current/functions-string.html)).

use std::cmp::Ordering;

use crossdb_unicode::case::{self, CaseLanguage};
use crossdb_unicode::collation::Collation;

use crate::error::{ExecError, Result};

/// The longest text a string function builds: 1 GiB, PostgreSQL's limit for one field value
/// ([Appendix K. PostgreSQL Limits](https://www.postgresql.org/docs/current/limits.html)).
pub const MAX_TEXT: usize = 1 << 30;

fn check_len(n: usize) -> Result<()> {
    if n > MAX_TEXT {
        return Err(ExecError::too_long(format!(
            "the text would be {n} bytes, above the 1 GiB limit"
        )));
    }
    Ok(())
}

/// Whether two characters are equal: by code point, or under a collation by their sort keys.
fn char_eq(a: char, b: char, coll: Option<&Collation>) -> bool {
    a == b
        || coll.is_some_and(|c| {
            let (mut x, mut y) = ([0u8; 4], [0u8; 4]);
            c.compare(a.encode_utf8(&mut x), b.encode_utf8(&mut y)) == Ordering::Equal
        })
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Char(char),
    One,
    Any,
}

/// A compiled `LIKE` pattern.
#[derive(Clone, Debug)]
pub struct LikePattern {
    toks: Vec<Tok>,
}

impl LikePattern {
    /// Compiles `pattern` with the optional one-character `escape`. `CQ-RUN-0007` for an escape that is not one
    /// character, or a pattern that ends with the escape character (PostgreSQL's rule, [Pattern Matching](https://www.postgresql.org/docs/current/functions-matching.html)).
    pub fn new(pattern: &str, escape: Option<&str>) -> Result<LikePattern> {
        let esc = match escape {
            None => None,
            Some(e) => {
                let mut cs = e.chars();
                match (cs.next(), cs.next()) {
                    (Some(c), None) => Some(c),
                    _ => return Err(ExecError::like_escape("the escape must be one character")),
                }
            }
        };
        let mut toks = Vec::new();
        let mut cs = pattern.chars();
        while let Some(c) = cs.next() {
            if Some(c) == esc {
                match cs.next() {
                    Some(n) => toks.push(Tok::Char(n)),
                    None => {
                        return Err(ExecError::like_escape(
                            "the pattern ends with the escape character",
                        ));
                    }
                }
            } else if c == '%' {
                if toks.last() != Some(&Tok::Any) {
                    toks.push(Tok::Any);
                }
            } else if c == '_' {
                toks.push(Tok::One);
            } else {
                toks.push(Tok::Char(c));
            }
        }
        Ok(LikePattern { toks })
    }

    /// Whether `text` matches. Linear in |text| × |pattern| at worst: the classic greedy matcher that backtracks
    /// only to the last `%`.
    pub fn matches(&self, text: &str, coll: Option<&Collation>) -> bool {
        let t: Vec<char> = text.chars().collect();
        let p = &self.toks;
        let (mut i, mut j) = (0usize, 0usize);
        let mut star: Option<(usize, usize)> = None;
        while i < t.len() {
            if j < p.len() {
                match &p[j] {
                    Tok::Any => {
                        star = Some((j, i));
                        j += 1;
                        continue;
                    }
                    Tok::One => {
                        i += 1;
                        j += 1;
                        continue;
                    }
                    Tok::Char(c) if char_eq(*c, t[i], coll) => {
                        i += 1;
                        j += 1;
                        continue;
                    }
                    Tok::Char(_) => {}
                }
            }
            match star {
                Some((sj, si)) => {
                    j = sj + 1;
                    i = si + 1;
                    star = Some((sj, si + 1));
                }
                None => return false,
            }
        }
        p[j..].iter().all(|t| *t == Tok::Any)
    }
}

/// `SUBSTRING(s FROM start [FOR len])` with 1-based positions, as PostgreSQL documents it: a start before 1 shortens
/// the length, and a negative length is an error (`CQ-RUN-0011`).
pub fn substring(s: &str, start: i64, len: Option<i64>) -> Result<String> {
    let end = match len {
        Some(l) if l < 0 => {
            return Err(ExecError::invalid_argument(
                "SUBSTRING's length is negative",
            ));
        }
        Some(l) => Some(start.saturating_add(l)),
        None => None,
    };
    let from = start.max(1);
    Ok(s.chars()
        .enumerate()
        .filter(|(i, _)| {
            let pos = *i as i64 + 1;
            pos >= from && end.is_none_or(|e| pos < e)
        })
        .map(|(_, c)| c)
        .collect())
}

/// `TRIM([BOTH | LEADING | TRAILING] [chars] FROM s)`; `chars` defaults to a space.
pub fn trim(side: &str, s: &str, chars: Option<&str>) -> String {
    let set: Vec<char> = chars.unwrap_or(" ").chars().collect();
    let hit = |c: char| set.contains(&c);
    match side {
        "leading" => s.trim_start_matches(hit).to_owned(),
        "trailing" => s.trim_end_matches(hit).to_owned(),
        _ => s.trim_matches(hit).to_owned(),
    }
}

/// `OVERLAY(s PLACING r FROM start [FOR len])`: `SUBSTRING(s FROM 1 FOR start − 1) || r || SUBSTRING(s FROM start
/// + len)`, `len` defaulting to the length of `r`, as PostgreSQL documents it.
pub fn overlay(s: &str, r: &str, start: i64, len: Option<i64>) -> Result<String> {
    let n = len.unwrap_or(r.chars().count() as i64);
    let mut out = substring(s, 1, Some((start - 1).max(0)))?;
    out.push_str(r);
    out.push_str(&substring(s, start.saturating_add(n), None)?);
    check_len(out.len())?;
    Ok(out)
}

/// `POSITION(needle IN s)`: the 1-based character position of the first match, 0 when there is none, 1 for an
/// empty needle.
pub fn position(needle: &str, s: &str) -> i64 {
    match s.find(needle) {
        Some(b) => s[..b].chars().count() as i64 + 1,
        None => 0,
    }
}

/// `LPAD` and `RPAD`: pad to `len` characters with `fill` (a space by default), or cut to `len`. A length of zero
/// or less, or an empty fill that would be needed, gives `''` or the cut text, as PostgreSQL does.
pub fn pad(s: &str, len: i64, fill: Option<&str>, left: bool) -> Result<String> {
    if len <= 0 {
        return Ok(String::new());
    }
    let len = len as usize;
    let chars: Vec<char> = s.chars().collect();
    if chars.len() >= len {
        return Ok(chars[..len].iter().collect());
    }
    let fill: Vec<char> = fill.unwrap_or(" ").chars().collect();
    if fill.is_empty() {
        return Ok(s.to_owned());
    }
    let need = len - chars.len();
    check_len(len.saturating_mul(4))?;
    let pad: String = fill.iter().cycle().take(need).collect();
    Ok(if left { pad + s } else { s.to_owned() + &pad })
}

/// `REPLACE(s, from, to)`: every non-overlapping `from` replaced, left to right; an empty `from` changes nothing.
pub fn replace(s: &str, from: &str, to: &str) -> Result<String> {
    if from.is_empty() {
        return Ok(s.to_owned());
    }
    let r = s.replace(from, to);
    check_len(r.len())?;
    Ok(r)
}

/// `LOWER` and `UPPER`: full Unicode case mapping (Unicode 16 SpecialCasing included), in the collation's
/// language when it has Turkic or Lithuanian rules.
pub fn change_case(s: &str, upper: bool, coll: Option<&Collation>) -> String {
    let lang = coll
        .map(|c| CaseLanguage::from_language(c.name.split(['-', '_']).next().unwrap_or("")))
        .unwrap_or_default();
    if upper {
        case::to_uppercase(s, lang)
    } else {
        case::to_lowercase(s, lang)
    }
}

/// Concatenation with the 1 GiB limit.
pub fn concat(parts: &[&str]) -> Result<String> {
    let n: usize = parts.iter().map(|p| p.len()).sum();
    check_len(n)?;
    Ok(parts.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_matches_with_escapes_and_wildcards() {
        let p = LikePattern::new("a%b_c", None).unwrap();
        assert!(p.matches("axxbyc", None));
        assert!(p.matches("abyc", None));
        assert!(!p.matches("abc", None));
        let p = LikePattern::new("100!%", Some("!")).unwrap();
        assert!(p.matches("100%", None));
        assert!(!p.matches("1000", None));
        assert!(LikePattern::new("a!", Some("!")).is_err());
        assert!(LikePattern::new("a", Some("!!")).is_err());
        let ci = Collation::resolve("Latin1_General_CI_AS").unwrap();
        assert!(
            LikePattern::new("AB%", None)
                .unwrap()
                .matches("abc", Some(&ci))
        );
        assert!(LikePattern::new("%é", None).unwrap().matches("café", None));
    }

    #[test]
    fn string_functions_follow_the_standard() {
        assert_eq!(substring("hello", 2, Some(3)).unwrap(), "ell");
        assert_eq!(substring("hello", 0, Some(3)).unwrap(), "he");
        assert_eq!(substring("hello", -5, None).unwrap(), "hello");
        assert!(substring("hello", 1, Some(-1)).is_err());
        assert_eq!(trim("both", "xxhixx", Some("x")), "hi");
        assert_eq!(trim("leading", "  hi ", None), "hi ");
        assert_eq!(overlay("Txxxxas", "hom", 2, Some(4)).unwrap(), "Thomas");
        assert_eq!(position("om", "Thomas"), 3);
        assert_eq!(position("z", "Thomas"), 0);
        assert_eq!(pad("hi", 5, Some("xy"), true).unwrap(), "xyxhi");
        assert_eq!(pad("hello", 2, None, false).unwrap(), "he");
        assert_eq!(pad("hi", -1, None, false).unwrap(), "");
        assert_eq!(replace("abcabc", "b", "XX").unwrap(), "aXXcaXXc");
        assert_eq!(change_case("straße", true, None), "STRASSE");
    }
}
