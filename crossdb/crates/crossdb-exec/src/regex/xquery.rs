//! The XQuery regular expression language of `LIKE_REGEX` (DB 41, decision 30).
//!
//! The syntax is XML Schema 1.1 Part 2's regular expressions (<https://www.w3.org/TR/xmlschema11-2/>, Appendix G)
//! with the additions of XQuery and XPath Functions and Operators 3.1 (<https://www.w3.org/TR/xpath-functions-31/>,
//! section 5.6.1): `^` and `$`, reluctant quantifiers, non-capturing groups `(?:...)` and back-references, and the
//! flags of section 5.6.2 (`s`, `m`, `i`, `x`, `q`). Back-references are recognized and refused with
//! `CQ-EXEC-0005`: a back-reference cannot be matched by a finite automaton, and decision 30 keeps matching linear.

use crossdb_unicode::category::{self, GeneralCategory};

use super::hir::{Hir, Look};
use super::set::CharSet;
use crate::error::{ExecError, Result};

/// The flags of F&O 3.1 section 5.6.2.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// `s`: `.` matches every character.
    pub dot_all: bool,
    /// `m`: `^` and `$` match at line boundaries.
    pub multi_line: bool,
    /// `i`: characters and ranges also match their case-variants.
    pub case_insensitive: bool,
    /// `x`: whitespace outside character class expressions is removed before parsing.
    pub extended: bool,
    /// `q`: every character stands for itself.
    pub literal: bool,
}

impl Flags {
    /// Parses a flags string: letters in any order, repeated or not; any other character is an error
    /// (F&O 3.1 error FORX0001).
    pub fn parse(flags: &str) -> Result<Flags> {
        let mut f = Flags::default();
        for c in flags.chars() {
            match c {
                's' => f.dot_all = true,
                'm' => f.multi_line = true,
                'i' => f.case_insensitive = true,
                'x' => f.extended = true,
                'q' => f.literal = true,
                _ => {
                    return Err(ExecError::invalid_regex(format!(
                        "{c:?} is not a regular expression flag (the flags are s, m, i, x and q)"
                    )));
                }
            }
        }
        Ok(f)
    }
}

/// Parses `pattern` under `flags`: the expression and its number of capturing groups.
pub fn parse(pattern: &str, flags: Flags) -> Result<(Hir, u32)> {
    if flags.literal {
        // With `q`, the `m`, `s` and `x` flags have no effect (F&O 3.1 section 5.6.2).
        let chars = pattern
            .chars()
            .map(|c| Hir::Class(literal(c as u32, flags.case_insensitive)))
            .collect();
        return Ok((Hir::Concat(chars), 0));
    }
    let chars: Vec<char> = if flags.extended {
        strip_whitespace(pattern)
    } else {
        pattern.chars().collect()
    };
    let mut p = Parser {
        cs: chars,
        i: 0,
        flags,
        groups: 0,
        closed: Vec::new(),
    };
    let hir = p.reg_exp()?;
    if p.i < p.cs.len() {
        // reg_exp stops only at the end or at a ')' with no group open.
        return Err(p.error("a ')' has no matching '('"));
    }
    Ok((hir, p.groups))
}

fn literal(c: u32, case_insensitive: bool) -> CharSet {
    let s = CharSet::single(c);
    if case_insensitive {
        s.with_case_variants()
    } else {
        s
    }
}

/// The `x` flag: removes #x9, #xA, #xD and #x20 except inside character class expressions. The removal comes before
/// parsing, so an escaped space is removed too (F&O 3.1 section 5.6.2's example: `hello\ sworld` is `hello\sworld`).
fn strip_whitespace(pattern: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(pattern.len());
    let mut depth = 0usize;
    let mut escaped = false;
    for c in pattern.chars() {
        let space = matches!(c, '\t' | '\n' | '\r' | ' ');
        if depth == 0 && space {
            continue;
        }
        out.push(c);
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '[' {
            depth += 1;
        } else if c == ']' && depth > 0 {
            depth -= 1;
        }
    }
    out
}

/// One part of a character group.
enum Part {
    /// A single character, and whether it was an unescaped hyphen.
    Single(u32, bool),
    /// A character class escape.
    Class(CharSet),
}

struct Parser {
    cs: Vec<char>,
    i: usize,
    flags: Flags,
    groups: u32,
    /// The capturing groups closed so far (for back-reference checks).
    closed: Vec<u32>,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.cs.get(self.i).copied()
    }

    fn peek_at(&self, k: usize) -> Option<char> {
        self.cs.get(self.i + k).copied()
    }

    fn error(&self, what: &str) -> ExecError {
        ExecError::invalid_regex(format!(
            "{what} (at character {} of the pattern)",
            self.i + 1
        ))
    }

    /// `regExp ::= branch ('|' branch)*`
    fn reg_exp(&mut self) -> Result<Hir> {
        let mut alts = vec![self.branch()?];
        while self.peek() == Some('|') {
            self.i += 1;
            alts.push(self.branch()?);
        }
        Ok(if alts.len() == 1 {
            alts.pop().unwrap_or(Hir::Empty)
        } else {
            Hir::Alt(alts)
        })
    }

    /// `branch ::= piece*`
    fn branch(&mut self) -> Result<Hir> {
        let mut pieces = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            pieces.push(self.piece()?);
        }
        Ok(match pieces.len() {
            0 => Hir::Empty,
            1 => pieces.pop().unwrap_or(Hir::Empty),
            _ => Hir::Concat(pieces),
        })
    }

    /// `piece ::= atom quantifier?`, with F&O's reluctant `?` after a quantifier.
    fn piece(&mut self) -> Result<Hir> {
        let atom = self.atom()?;
        let (min, max) = match self.peek() {
            Some('?') => (0, Some(1)),
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('{') => {
                self.i += 1;
                let q = self.quantity()?;
                self.i -= 1; // the closing brace, consumed below
                q
            }
            _ => return Ok(atom),
        };
        self.i += 1;
        let greedy = if self.peek() == Some('?') {
            self.i += 1;
            false
        } else {
            true
        };
        Ok(Hir::Repeat {
            hir: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    /// `quantity ::= quantRange | quantMin | QuantExact`, after the `{`; leaves `i` after the `}`.
    fn quantity(&mut self) -> Result<(u32, Option<u32>)> {
        let n = self
            .number()?
            .ok_or_else(|| self.error("a '{' quantifier needs a number"))?;
        let max = if self.peek() == Some(',') {
            self.i += 1;
            match self.number()? {
                Some(m) if m < n => {
                    return Err(self.error("a {n,m} quantifier needs n <= m"));
                }
                m => m,
            }
        } else {
            Some(n)
        };
        if self.peek() != Some('}') {
            return Err(self.error("a quantifier is missing its '}'"));
        }
        self.i += 1;
        Ok((n, max))
    }

    fn number(&mut self) -> Result<Option<u32>> {
        let start = self.i;
        let mut n: u32 = 0;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            n = n
                .checked_mul(10)
                .and_then(|n| n.checked_add(d))
                .ok_or_else(|| self.error("a quantifier is too large"))?;
            self.i += 1;
        }
        Ok((self.i > start).then_some(n))
    }

    fn atom(&mut self) -> Result<Hir> {
        let Some(c) = self.peek() else {
            return Err(self.error("the pattern ends where an atom was expected"));
        };
        self.i += 1;
        Ok(match c {
            '(' => {
                let index = if self.peek() == Some('?') && self.peek_at(1) == Some(':') {
                    self.i += 2;
                    None
                } else {
                    self.groups += 1;
                    Some(self.groups)
                };
                let inner = self.reg_exp()?;
                if self.peek() != Some(')') {
                    return Err(self.error("a '(' has no matching ')'"));
                }
                self.i += 1;
                if let Some(n) = index {
                    self.closed.push(n);
                }
                Hir::Group {
                    hir: Box::new(inner),
                    index,
                }
            }
            '.' => Hir::Class(if self.flags.dot_all {
                CharSet::all()
            } else {
                CharSet::from_ranges([(0x0A, 0x0A), (0x0D, 0x0D)]).negate()
            }),
            '^' => Hir::Look(if self.flags.multi_line {
                Look::LineStart
            } else {
                Look::Start
            }),
            '$' => Hir::Look(if self.flags.multi_line {
                Look::LineEnd
            } else {
                Look::End
            }),
            '[' => Hir::Class(self.class_expr()?),
            '\\' => match self.escape(false)? {
                Part::Single(c, _) => Hir::Class(CharSet::single(c)),
                Part::Class(s) => Hir::Class(s),
            },
            '?' | '*' | '+' | '{' => {
                self.i -= 1;
                return Err(self.error("a quantifier has nothing to repeat"));
            }
            '}' | ']' => {
                self.i -= 1;
                return Err(self.error(&format!("{c:?} must be escaped")));
            }
            c => Hir::Class(literal(c as u32, self.flags.case_insensitive)),
        })
    }

    /// After a `\`: a single-character escape, a multi-character escape or a category escape. A digit outside a
    /// character class is a back-reference.
    fn escape(&mut self, in_class: bool) -> Result<Part> {
        let Some(c) = self.peek() else {
            return Err(self.error("the pattern ends with '\\'"));
        };
        self.i += 1;
        let single = |c: char| Ok(Part::Single(c as u32, false));
        match c {
            'n' => single('\n'),
            'r' => single('\r'),
            't' => single('\t'),
            '\\' | '|' | '.' | '?' | '*' | '+' | '(' | ')' | '{' | '}' | '$' | '-' | '[' | ']'
            | '^' => single(c),
            's' | 'S' | 'i' | 'I' | 'c' | 'C' | 'd' | 'D' | 'w' | 'W' => {
                Ok(Part::Class(multi_char_escape(c)))
            }
            'p' | 'P' => {
                let set = self.category()?;
                Ok(Part::Class(if c == 'P' { set.negate() } else { set }))
            }
            '1'..='9' if !in_class => {
                // F&O 3.1 section 5.6.1.4: further digits belong to the reference only while the number names a
                // group closed before it.
                let mut n = c.to_digit(10).unwrap_or(0);
                while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
                    match n.checked_mul(10).and_then(|n| n.checked_add(d)) {
                        Some(m) if self.closed.contains(&m) => {
                            n = m;
                            self.i += 1;
                        }
                        _ => break,
                    }
                }
                if !self.closed.contains(&n) {
                    return Err(self.error(&format!(
                        "the back-reference \\{n} names no capturing group closed before it"
                    )));
                }
                Err(ExecError::regex_backref(format!(
                    "the back-reference \\{n} is not supported: LIKE_REGEX matches with finite automata"
                )))
            }
            _ => {
                self.i -= 1;
                Err(self.error(&format!("'\\{c}' is not a valid escape")))
            }
        }
    }

    /// `\p{..}` or `\P{..}` after the letter: a General_Category value (XSD 1.1 Part 2, G.4.2.2) or a block
    /// (`IsX`, G.4.2.3).
    fn category(&mut self) -> Result<CharSet> {
        if self.peek() != Some('{') {
            return Err(self.error("'\\p' and '\\P' need a '{'"));
        }
        self.i += 1;
        let start = self.i;
        while self.peek().is_some_and(|c| c != '}') {
            self.i += 1;
        }
        if self.peek() != Some('}') {
            return Err(self.error("a '\\p{' has no '}'"));
        }
        let name: String = self.cs[start..self.i].iter().collect();
        self.i += 1;
        if let Some(block) = name.strip_prefix("Is") {
            // `IsBlock ::= 'Is' [a-zA-Z0-9#x2D]+`; the normalized block name strips white space and underscores,
            // keeping hyphens and case (G.4.2.3).
            let valid =
                !block.is_empty() && block.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            let found = valid
                .then(|| {
                    category::blocks().iter().find(|b| {
                        b.2.chars()
                            .filter(|c| !c.is_whitespace() && *c != '_')
                            .eq(block.chars())
                    })
                })
                .flatten();
            return match found {
                Some(&(lo, hi, _)) => Ok(CharSet::range(lo, hi)),
                // F&O 3.1 section 5.6.1.5: an unknown block name makes the pattern invalid.
                None => Err(self.error(&format!("{name:?} is not a Unicode block"))),
            };
        }
        general_category_set(&name).ok_or_else(|| {
            self.error(&format!(
                "{name:?} is not a General_Category value or block"
            ))
        })
    }

    /// `charClassExpr ::= '[' charGroup ']'`, after the `[`.
    fn class_expr(&mut self) -> Result<CharSet> {
        let negated = if self.peek() == Some('^') {
            self.i += 1;
            true
        } else {
            false
        };
        let mut set = CharSet::empty();
        let mut parts = 0;
        loop {
            let Some(c) = self.peek() else {
                return Err(self.error("a '[' has no matching ']'"));
            };
            if c == ']' {
                if parts == 0 {
                    return Err(self.error("a character group is empty"));
                }
                self.i += 1;
                break;
            }
            if c == '-' && self.peek_at(1) == Some('[') {
                if parts == 0 {
                    return Err(self.error("a subtraction needs a character group before it"));
                }
                self.i += 2;
                let sub = self.class_expr()?;
                if self.peek() != Some(']') {
                    return Err(self.error("a subtraction must end its character class"));
                }
                self.i += 1;
                let base = if negated { set.negate() } else { set };
                return Ok(base.subtract(&sub));
            }
            parts += 1;
            match self.group_part()? {
                Part::Class(s) => set = set.union(&s),
                Part::Single(lo, lo_hyphen) => {
                    let range = if self.peek() == Some('-')
                        && !matches!(self.peek_at(1), Some('[') | Some(']'))
                        && !(self.peek_at(1) == Some('-') && self.peek_at(2) == Some('['))
                    {
                        self.i += 1;
                        let hi = match self.group_part()? {
                            Part::Single(_, true) => {
                                return Err(self.error("a range can't end with an unescaped '-'"));
                            }
                            Part::Single(hi, false) => hi,
                            Part::Class(_) => {
                                return Err(self.error("a range can't end with a class escape"));
                            }
                        };
                        if lo_hyphen {
                            return Err(self.error("a range can't start with an unescaped '-'"));
                        }
                        if hi < lo {
                            return Err(self.error("a range's end is before its start"));
                        }
                        CharSet::range(lo, hi)
                    } else {
                        CharSet::single(lo)
                    };
                    let range = if self.flags.case_insensitive {
                        range.with_case_variants()
                    } else {
                        range
                    };
                    set = set.union(&range);
                }
            }
        }
        Ok(if negated { set.negate() } else { set })
    }

    /// One `singleChar` or `charClassEsc` inside a character group.
    fn group_part(&mut self) -> Result<Part> {
        let Some(c) = self.peek() else {
            return Err(self.error("a '[' has no matching ']'"));
        };
        self.i += 1;
        match c {
            '\\' => self.escape(true),
            // `SingleCharNoEsc ::= [^\#x5B#x5D]`
            '[' | ']' => {
                self.i -= 1;
                Err(self.error(&format!("{c:?} must be escaped inside a character group")))
            }
            c => Ok(Part::Single(c as u32, c == '-')),
        }
    }
}

/// `\s \S \i \I \c \C \d \D \w \W` (XSD 1.1 Part 2, G.4.2.5).
fn multi_char_escape(c: char) -> CharSet {
    let set = match c.to_ascii_lowercase() {
        's' => CharSet::from_ranges([(0x20, 0x20), (0x09, 0x0A), (0x0D, 0x0D)]),
        'i' => name_start_chars(),
        'c' => name_chars(),
        'd' => category_set(GeneralCategory::Nd),
        // `[#x0000-#x10FFFF]-[\p{P}\p{Z}\p{C}]`
        _ => major_set('P')
            .union(&major_set('Z'))
            .union(&major_set('C'))
            .negate(),
    };
    if c.is_ascii_uppercase() {
        set.negate()
    } else {
        set
    }
}

/// XML 1.0 (Fifth Edition), production [4] NameStartChar (<https://www.w3.org/TR/xml/#NT-NameStartChar>).
fn name_start_chars() -> CharSet {
    CharSet::from_ranges([
        (':' as u32, ':' as u32),
        ('A' as u32, 'Z' as u32),
        ('_' as u32, '_' as u32),
        ('a' as u32, 'z' as u32),
        (0xC0, 0xD6),
        (0xD8, 0xF6),
        (0xF8, 0x2FF),
        (0x370, 0x37D),
        (0x37F, 0x1FFF),
        (0x200C, 0x200D),
        (0x2070, 0x218F),
        (0x2C00, 0x2FEF),
        (0x3001, 0xD7FF),
        (0xF900, 0xFDCF),
        (0xFDF0, 0xFFFD),
        (0x10000, 0xEFFFF),
    ])
}

/// XML 1.0 (Fifth Edition), production [4a] NameChar.
fn name_chars() -> CharSet {
    name_start_chars().union(&CharSet::from_ranges([
        ('-' as u32, '.' as u32),
        ('0' as u32, '9' as u32),
        (0xB7, 0xB7),
        (0x300, 0x36F),
        (0x203F, 0x2040),
    ]))
}

fn category_set(gc: GeneralCategory) -> CharSet {
    CharSet::from_ranges(category::general_category_ranges(gc))
}

/// Every value whose short name starts with `major`. XSD's `C` excludes `Cs` (XSD 1.1 Part 2, G.4.2.2).
fn major_set(major: char) -> CharSet {
    let mut set = CharSet::empty();
    for gc in all_categories() {
        if gc.major() == major && gc != GeneralCategory::Cs {
            set = set.union(&category_set(gc));
        }
    }
    set
}

fn all_categories() -> impl Iterator<Item = GeneralCategory> {
    crossdb_unicode::generated::props::GENERAL_CATEGORY_NAMES
        .iter()
        .map(|(gc, _, _)| *gc)
}

/// `IsCategory` (XSD 1.1 Part 2, productions [88] to [95]): `L`, `Lu` and the rest, without `Cs`.
fn general_category_set(name: &str) -> Option<CharSet> {
    let mut cs = name.chars();
    let major = cs.next()?;
    match cs.next() {
        None => "LMNPZSC".contains(major).then(|| major_set(major)),
        Some(_) if name.chars().count() == 2 && name != "Cs" => {
            category::general_category_named(name).map(category_set)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(p: &str) -> Hir {
        parse(p, Flags::default()).unwrap().0
    }

    fn err(p: &str, flags: &str) -> String {
        parse(p, Flags::parse(flags).unwrap())
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn flags() {
        let f = Flags::parse("smixqi").unwrap();
        assert!(f.dot_all && f.multi_line && f.case_insensitive && f.extended && f.literal);
        assert!(
            Flags::parse("g")
                .unwrap_err()
                .to_string()
                .contains("CQ-RUN-0006")
        );
    }

    #[test]
    fn hyphen_rules_of_xsd_1_1() {
        let class = |p: &str| match ok(p) {
            Hir::Class(s) => s,
            h => panic!("{h:?}"),
        };
        assert_eq!(class("[a-c]").ranges(), &[(0x61, 0x63)]);
        // '-' first or last is a character.
        assert!(class("[-a]").contains('-' as u32) && class("[a-]").contains('-' as u32));
        // [a-k-z]: the range a-k, then the characters '-' and 'z'.
        assert_eq!(
            class("[a-k-z]").ranges(),
            &[(0x2D, 0x2D), (0x61, 0x6B), (0x7A, 0x7A)]
        );
        assert!(err("[--z]", "").contains("CQ-RUN-0006"));
        assert_eq!(
            class("[a-z-[aeiou]]"),
            CharSet::range(0x61, 0x7A).subtract(&CharSet::from_ranges(
                "aeiou".chars().map(|c| (c as u32, c as u32))
            ))
        );
        assert!(class("[a--[a]]").contains('-' as u32));
        assert!(err("[z-a]", "").contains("before its start"));
        assert!(err("[[]", "").contains("must be escaped"));
        assert!(err("[]", "").contains("empty"));
    }

    #[test]
    fn escapes_categories_and_blocks() {
        let class = |p: &str| match ok(p) {
            Hir::Class(s) => s,
            h => panic!("{h:?}"),
        };
        assert!(class("\\p{Lu}").contains('A' as u32) && !class("\\p{Lu}").contains('a' as u32));
        assert!(class("\\p{L}").contains('a' as u32));
        assert!(class("\\P{L}").contains('1' as u32));
        assert!(class("\\p{IsBasicLatin}").contains('z' as u32));
        assert!(class("\\p{IsLatin-1Supplement}").contains(0xE9));
        assert!(!class("\\w").contains('_' as u32));
        assert!(class("\\w").contains('a' as u32) && class("\\w").contains('9' as u32));
        assert!(class("\\i").contains(':' as u32) && !class("\\i").contains('1' as u32));
        assert!(class("\\c").contains('1' as u32));
        assert!(err("\\p{IsNoSuchBlock}", "").contains("not a Unicode block"));
        assert!(err("\\p{Cs}", "").contains("CQ-RUN-0006"));
        assert!(err("\\p{latin}", "").contains("CQ-RUN-0006"));
        assert!(err("\\k", "").contains("not a valid escape"));
        assert!(err("(a)\\1", "").contains("CQ-EXEC-0005"));
        assert!(err("\\1(a)", "").contains("CQ-RUN-0006"));
        assert!(err("a{2,1}", "").contains("n <= m"));
        assert!(err("*a", "").contains("nothing to repeat"));
        assert!(err("(a", "").contains("no matching ')'"));
        assert!(err("a)", "").contains("no matching '('"));
        assert!(err("{", "").contains("nothing to repeat"));
    }

    #[test]
    fn x_strips_outside_classes() {
        assert_eq!(
            strip_whitespace("a b [ c ]\td"),
            "ab[ c ]d".chars().collect::<Vec<_>>()
        );
        assert_eq!(
            strip_whitespace("hello\\ sworld"),
            "hello\\sworld".chars().collect::<Vec<_>>()
        );
    }
}
