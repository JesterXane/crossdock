//! The SQL regular expression language of `SIMILAR TO` (DB 41, decision 30).
//!
//! The metacharacters follow PostgreSQL's description of the SQL standard's syntax ("9.7.2. SIMILAR TO Regular
//! Expressions", <https://www.postgresql.org/docs/current/functions-matching.html>): `%` (any string), `_` (any
//! character), `|`, `*`, `+`, `?`, `{m}`, `{m,}`, `{m,n}`, parentheses and bracket expressions; `.` is an ordinary
//! character. The pattern must match the whole text. Two choices differ from PostgreSQL:
//!
//! - without `ESCAPE` there is no escape character, as the SQL standard says and PostgreSQL's page notes
//!   (decision 37); the escape character makes the next character ordinary, in or out of a bracket expression;
//! - the named classes `[:alpha:]` and the rest have UTS #18's Unicode meanings (Annex C, "Standard" column,
//!   <https://www.unicode.org/reports/tr18/#Compatibility_Properties>), not the locale's (decision 38).

use crossdb_unicode::category::{self, BinaryProperty, GeneralCategory};

use super::hir::{Hir, Look};
use super::set::CharSet;
use crate::error::{ExecError, Result};

/// Parses `pattern` with the optional one-character `escape`. The result is anchored at both ends.
pub fn parse(pattern: &str, escape: Option<&str>) -> Result<Hir> {
    let esc = match escape {
        None => None,
        Some(e) => {
            let mut cs = e.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) => Some(c),
                _ => {
                    return Err(ExecError::invalid_regex(
                        "the SIMILAR TO escape must be one character",
                    ));
                }
            }
        }
    };
    let mut p = Parser {
        cs: pattern.chars().collect(),
        i: 0,
        esc,
        depth: 0,
    };
    let hir = p.alternation()?;
    if p.i < p.cs.len() {
        return Err(p.error("a ')' has no matching '('"));
    }
    Ok(Hir::Concat(vec![
        Hir::Look(Look::Start),
        hir,
        Hir::Look(Look::End),
    ]))
}

struct Parser {
    cs: Vec<char>,
    i: usize,
    esc: Option<char>,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.cs.get(self.i).copied()
    }

    fn error(&self, what: &str) -> ExecError {
        ExecError::invalid_regex(format!(
            "{what} (at character {} of the SIMILAR TO pattern)",
            self.i + 1
        ))
    }

    fn alternation(&mut self) -> Result<Hir> {
        let mut alts = vec![self.sequence()?];
        while self.peek() == Some('|') {
            self.i += 1;
            alts.push(self.sequence()?);
        }
        Ok(if alts.len() == 1 {
            alts.pop().unwrap_or(Hir::Empty)
        } else {
            Hir::Alt(alts)
        })
    }

    fn sequence(&mut self) -> Result<Hir> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || (c == ')' && self.depth > 0 && Some(c) != self.esc) {
                break;
            }
            let atom = self.atom()?;
            items.push(self.quantified(atom)?);
        }
        Ok(Hir::Concat(items))
    }

    fn quantified(&mut self, atom: Hir) -> Result<Hir> {
        let mut hir = atom;
        loop {
            let (min, max) = match self.peek() {
                Some('*') => (0, None),
                Some('+') => (1, None),
                Some('?') => (0, Some(1)),
                Some('{') => {
                    self.i += 1;
                    let q = self.bounds()?;
                    self.i -= 1;
                    q
                }
                _ => return Ok(hir),
            };
            self.i += 1;
            hir = Hir::Repeat {
                hir: Box::new(hir),
                min,
                max,
                greedy: true,
            };
        }
    }

    /// `{m}`, `{m,}` or `{m,n}` after the `{`; leaves `i` after the `}`.
    fn bounds(&mut self) -> Result<(u32, Option<u32>)> {
        let m = self
            .number()?
            .ok_or_else(|| self.error("a '{' needs a number"))?;
        let max = if self.peek() == Some(',') {
            self.i += 1;
            match self.number()? {
                Some(n) if n < m => return Err(self.error("{m,n} needs m <= n")),
                n => n,
            }
        } else {
            Some(m)
        };
        if self.peek() != Some('}') {
            return Err(self.error("a '{' has no '}'"));
        }
        self.i += 1;
        Ok((m, max))
    }

    fn number(&mut self) -> Result<Option<u32>> {
        let start = self.i;
        let mut n: u32 = 0;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            n = n
                .checked_mul(10)
                .and_then(|n| n.checked_add(d))
                .ok_or_else(|| self.error("a repetition count is too large"))?;
            self.i += 1;
        }
        Ok((self.i > start).then_some(n))
    }

    fn atom(&mut self) -> Result<Hir> {
        let Some(c) = self.peek() else {
            return Err(self.error("the pattern ends where an item was expected"));
        };
        self.i += 1;
        if Some(c) == self.esc {
            return match self.peek() {
                Some(n) => {
                    self.i += 1;
                    Ok(Hir::Class(CharSet::single(n as u32)))
                }
                None => Err(self.error("the pattern ends with the escape character")),
            };
        }
        Ok(match c {
            '%' => Hir::Repeat {
                hir: Box::new(Hir::Class(CharSet::all())),
                min: 0,
                max: None,
                greedy: true,
            },
            '_' => Hir::Class(CharSet::all()),
            '(' => {
                self.depth += 1;
                let inner = self.alternation()?;
                self.depth -= 1;
                if self.peek() != Some(')') {
                    return Err(self.error("a '(' has no matching ')'"));
                }
                self.i += 1;
                Hir::Group {
                    hir: Box::new(inner),
                    index: None,
                }
            }
            '[' => Hir::Class(self.bracket()?),
            ')' => {
                self.i -= 1;
                return Err(self.error("a ')' has no matching '('"));
            }
            '*' | '+' | '?' | '{' => {
                self.i -= 1;
                return Err(self.error("a repetition has nothing to repeat"));
            }
            c => Hir::Class(CharSet::single(c as u32)),
        })
    }

    /// A bracket expression after the `[`: an optional `^`, then characters, ranges `a-z` and named classes
    /// `[:name:]`. A `]` first, or a `-` first or last, is an ordinary character (POSIX bracket expressions).
    fn bracket(&mut self) -> Result<CharSet> {
        let negated = if self.peek() == Some('^') {
            self.i += 1;
            true
        } else {
            false
        };
        let mut set = CharSet::empty();
        let mut first = true;
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error("a '[' has no matching ']'"));
            };
            if c == ']' && !first {
                self.i += 1;
                break;
            }
            first = false;
            if c == '[' && self.cs.get(self.i + 1) == Some(&':') {
                set = set.union(&self.named_class()?);
                continue;
            }
            let lo = self.bracket_char()?;
            if self.peek() == Some('-') && self.cs.get(self.i + 1).is_some_and(|&n| n != ']') {
                self.i += 1;
                if self.peek() == Some('[') && self.cs.get(self.i + 1) == Some(&':') {
                    return Err(self.error("a named class can't end a range"));
                }
                let hi = self.bracket_char()?;
                if hi < lo {
                    return Err(self.error("a range's end is before its start"));
                }
                set = set.union(&CharSet::range(lo, hi));
            } else {
                set = set.union(&CharSet::single(lo));
            }
        }
        Ok(if negated { set.negate() } else { set })
    }

    fn bracket_char(&mut self) -> Result<u32> {
        let Some(c) = self.peek() else {
            return Err(self.error("a '[' has no matching ']'"));
        };
        self.i += 1;
        if Some(c) == self.esc {
            let Some(n) = self.peek() else {
                return Err(self.error("the pattern ends with the escape character"));
            };
            self.i += 1;
            return Ok(n as u32);
        }
        Ok(c as u32)
    }

    /// `[:name:]`, at the `[`.
    fn named_class(&mut self) -> Result<CharSet> {
        self.i += 2;
        let start = self.i;
        while self.peek().is_some_and(|c| c != ':') {
            self.i += 1;
        }
        let name: String = self.cs[start..self.i].iter().collect();
        if self.peek() != Some(':') || self.cs.get(self.i + 1) != Some(&']') {
            return Err(self.error("a '[:' has no ':]'"));
        }
        self.i += 2;
        compatibility_class(&name)
            .ok_or_else(|| self.error(&format!("[:{name}:] is not a character class")))
    }
}

fn prop(p: BinaryProperty) -> CharSet {
    CharSet::from_ranges(p.ranges().iter().copied())
}

fn gc(g: GeneralCategory) -> CharSet {
    CharSet::from_ranges(category::general_category_ranges(g))
}

fn major(m: char) -> CharSet {
    crossdb_unicode::generated::props::GENERAL_CATEGORY_NAMES
        .iter()
        .filter(|(g, _, _)| g.major() == m)
        .fold(CharSet::empty(), |s, (g, _, _)| s.union(&gc(*g)))
}

/// UTS #18 Annex C's compatibility properties, "Standard" column (decision 38).
fn compatibility_class(name: &str) -> Option<CharSet> {
    use GeneralCategory as G;
    let alpha = || prop(BinaryProperty::Alphabetic);
    let digit = || gc(G::Nd);
    let space = || prop(BinaryProperty::WhiteSpace);
    let blank = || gc(G::Zs).union(&CharSet::single(0x09));
    let cntrl = || gc(G::Cc);
    let graph = || {
        space()
            .union(&gc(G::Cc))
            .union(&gc(G::Cs))
            .union(&gc(G::Cn))
            .negate()
    };
    Some(match name {
        "alpha" => alpha(),
        "lower" => prop(BinaryProperty::Lowercase),
        "upper" => prop(BinaryProperty::Uppercase),
        "punct" => major('P'),
        "digit" => digit(),
        "xdigit" => digit().union(&prop(BinaryProperty::HexDigit)),
        "alnum" => alpha().union(&digit()),
        "space" => space(),
        "blank" => blank(),
        "cntrl" => cntrl(),
        "graph" => graph(),
        "print" => graph().union(&blank()).subtract(&cntrl()),
        "word" => alpha()
            .union(&major('M'))
            .union(&digit())
            .union(&gc(G::Pc))
            .union(&prop(BinaryProperty::JoinControl)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(p: &str, e: Option<&str>) -> String {
        parse(p, e).unwrap_err().to_string()
    }

    #[test]
    fn named_classes() {
        let s = compatibility_class("word").unwrap();
        assert!(s.contains('_' as u32) && s.contains('\u{0301}' as u32) && s.contains(0x200D));
        let p = compatibility_class("print").unwrap();
        assert!(p.contains(' ' as u32) && !p.contains(0x07) && !p.contains('\n' as u32));
        let g = compatibility_class("graph").unwrap();
        assert!(!g.contains(' ' as u32) && g.contains('!' as u32));
        assert!(compatibility_class("xdigit").unwrap().contains(0xFF21));
        assert!(compatibility_class("ALPHA").is_none());
    }

    #[test]
    fn errors() {
        assert!(err("a(b", None).contains("no matching ')'"));
        assert!(err("ab)", None).contains("no matching '('"));
        assert!(err("*a", None).contains("nothing to repeat"));
        assert!(err("[a", None).contains("no matching ']'"));
        assert!(err("[[:nope:]]", None).contains("not a character class"));
        assert!(err("a!", Some("!")).contains("ends with the escape"));
        assert!(err("a", Some("!!")).contains("one character"));
        assert!(err("a{3,2}", None).contains("m <= n"));
        assert!(err("[z-a]", None).contains("before its start"));
    }
}
