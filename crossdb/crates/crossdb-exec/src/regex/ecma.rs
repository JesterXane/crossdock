//! ECMA-262 regular expressions, for JSON Schema's `pattern` and `patternProperties` (DB 18, JAM-745, decisions
//! 213 and 218 to 222).
//!
//! The pattern language is ECMA-262 2026, section 22.2 (<https://tc39.es/ecma262/2026/#sec-regexp-regular-expression-objects>),
//! in Unicode mode (`u` flag; decision 219): characters are code points, `\p{…}` property escapes are allowed, and
//! the syntax is strict (no Annex B extensions). No flags are set; the modifiers `(?ims-ims:…)` set them for a group.
//! A pattern matches if it matches any part of the text, as `RegExp.prototype.test` does without the `y` flag.
//!
//! Two matchers (decision 218):
//! - A pattern without back-references or lookaround lowers to the shared [`Hir`] and runs on the linear-time
//!   automata of this module's parent (the lazy DFA and the Pike VM). Which strings such a pattern matches doesn't
//!   depend on ECMA-262's backtracking order, so the automaton's answer is the same.
//! - Any other pattern runs on [`Backtracker`], a backtracking VM that follows section 22.2.2's semantics: ordered
//!   alternation, greedy and lazy quantifiers with the empty-iteration check (RepeatMatcher), captures reset on
//!   each iteration, back-references (with case folding under `i`), and atomic lookahead and lookbehind (which
//!   matches backwards). Each match may take at most [`STEP_BUDGET`] steps; running out is an error, so a pattern
//!   can't make a write hang (decision 222).
//!
//! Case-insensitive matching (`i`) uses Canonicalize for Unicode mode (section 22.2.2.7.3): simple case folding,
//! `CaseFolding.txt`'s C and S mappings (`crossdb_unicode::generated::case::FOLD_SIMPLE`).

use std::sync::Mutex;

use crossdb_unicode::generated::case::FOLD_SIMPLE;

use super::dfa::Dfa;
use super::hir::{Hir, Look};
use super::prog::{self, Prog};
use super::set::CharSet;
use crate::error::{ExecError, Result};

/// The most steps one match may take on the backtracking matcher (decision 222).
pub const STEP_BUDGET: u64 = 1_000_000;

/// The deepest nesting of groups, classes and lookarounds a pattern may have; deeper patterns are refused, so
/// parsing and compiling never run out of stack.
pub const MAX_DEPTH: usize = 256;

/// The most instructions a backtracking program may have, as for the automaton ([`prog::MAX_INSTS`]).
const MAX_OPS: usize = prog::MAX_INSTS;

/// A parsed pattern.
#[derive(Clone, Debug)]
enum Node {
    Empty,
    /// One character in the set (already closed under case folding when `i` applies).
    Set(CharSet),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
        /// The capturing groups inside, `first..end` (numbered from 1), which each iteration resets.
        groups: (u32, u32),
    },
    Group {
        node: Box<Node>,
        index: u32,
    },
    Look(Look),
    Around {
        node: Box<Node>,
        behind: bool,
        negate: bool,
    },
    /// A back-reference to one group, or to every group of a duplicated name (at most one of them takes part).
    BackRef {
        groups: Vec<u32>,
        icase: bool,
    },
}

impl Node {
    fn needs_backtracking(&self) -> bool {
        match self {
            Node::Empty | Node::Set(_) | Node::Look(_) => false,
            Node::Around { .. } | Node::BackRef { .. } => true,
            Node::Concat(v) | Node::Alt(v) => v.iter().any(Node::needs_backtracking),
            Node::Repeat { node, .. } | Node::Group { node, .. } => node.needs_backtracking(),
        }
    }
}

/// The flags a group's modifiers can change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Flags {
    icase: bool,
    multiline: bool,
    dot_all: bool,
}

/// A named group: its name, its number, and the alternatives it sits in, as (disjunction, alternative) pairs from the
/// outside in, to decide whether two groups of one name might both take part (section 22.2.1.1, early errors,
/// MightBothParticipate).
struct Named {
    name: String,
    index: u32,
    path: Vec<(u32, u32)>,
}

/// A back-reference waiting for the whole pattern: by number or by name.
enum Pending {
    Number(u32),
    Name(String),
}

struct Parser {
    cs: Vec<char>,
    i: usize,
    flags: Flags,
    groups: u32,
    named: Vec<Named>,
    path: Vec<(u32, u32)>,
    disjunctions: u32,
    depth: usize,
    /// Back-references in order of appearance; resolved once every group is known.
    pending: Vec<(Pending, bool)>,
}

fn syntax(what: impl std::fmt::Display, at: usize) -> ExecError {
    ExecError::invalid_regex(format!(
        "{what} (at character {} of the ECMA-262 pattern)",
        at + 1
    ))
}

fn is_syntax_char(c: char) -> bool {
    matches!(
        c,
        '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
    )
}

/// Canonicalize (section 22.2.2.7.3) in Unicode mode: the simple case folding of `c`, or `c`.
pub fn canonicalize(c: u32) -> u32 {
    match FOLD_SIMPLE.binary_search_by_key(&c, |&(from, _)| from) {
        Ok(k) => FOLD_SIMPLE[k].1,
        Err(_) => c,
    }
}

/// The characters that match some member of `set` under case folding: those whose canonical form is the canonical
/// form of a member (CharacterSetMatcher with `i`, section 22.2.2.7.1).
fn case_closure(set: &CharSet) -> CharSet {
    // canon(set): members that fold to themselves, plus the targets of members that fold elsewhere.
    let folded = CharSet::from_ranges(
        FOLD_SIMPLE
            .iter()
            .filter(|&&(from, _)| set.contains(from))
            .map(|&(_, to)| (to, to)),
    );
    let sources = CharSet::from_ranges(FOLD_SIMPLE.iter().map(|&(from, _)| (from, from)));
    let canon = set.subtract(&sources).union(&folded);
    // Every character whose fold is in canon: canon's fixed points, and the sources folding into canon.
    let extra = CharSet::from_ranges(
        FOLD_SIMPLE
            .iter()
            .filter(|&&(_, to)| canon.contains(to))
            .map(|&(from, _)| (from, from)),
    );
    canon.subtract(&sources).union(&extra)
}

fn digits() -> CharSet {
    CharSet::range('0' as u32, '9' as u32)
}

/// WordCharacters (section 22.2.2.6.1): `[A-Za-z0-9_]`, plus, under `i`, the characters whose canonical form is one
/// of those.
fn word_chars(icase: bool) -> CharSet {
    let basic = CharSet::from_ranges([
        ('a' as u32, 'z' as u32),
        ('A' as u32, 'Z' as u32),
        ('0' as u32, '9' as u32),
        ('_' as u32, '_' as u32),
    ]);
    if !icase {
        return basic;
    }
    let extra = CharSet::from_ranges(
        FOLD_SIMPLE
            .iter()
            .filter(|&&(_, to)| basic.contains(to))
            .map(|&(from, _)| (from, from)),
    );
    basic.union(&extra)
}

/// LineTerminator (section 12.3).
fn line_terminators() -> CharSet {
    CharSet::from_ranges([(0x0A, 0x0A), (0x0D, 0x0D), (0x2028, 0x2029)])
}

/// `\s`: WhiteSpace (section 12.2: TAB, VT, FF, ZWNBSP and General_Category Zs) and LineTerminator.
fn spaces() -> CharSet {
    let zs = crossdb_unicode::ecma::property(None, "Zs").unwrap_or(&[]);
    CharSet::from_ranges(
        [(0x09, 0x09), (0x0B, 0x0C), (0xFEFF, 0xFEFF)]
            .into_iter()
            .chain(zs.iter().copied()),
    )
    .union(&line_terminators())
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.cs.get(self.i).copied()
    }

    fn peek_at(&self, k: usize) -> Option<char> {
        self.cs.get(self.i + k).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn err(&self, what: impl std::fmt::Display) -> ExecError {
        syntax(what, self.i)
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err(format!("the pattern nests deeper than {MAX_DEPTH} levels")));
        }
        Ok(())
    }

    /// The set an atom matches, closed under case folding when `i` applies.
    fn set(&self, set: CharSet) -> Node {
        Node::Set(if self.flags.icase {
            case_closure(&set)
        } else {
            set
        })
    }

    /// `Disjunction :: Alternative ( | Alternative )*`
    fn disjunction(&mut self) -> Result<Node> {
        let id = self.disjunctions;
        self.disjunctions += 1;
        let mut alt = 0;
        self.path.push((id, alt));
        let mut alts = vec![self.alternative()?];
        while self.eat('|') {
            alt += 1;
            if let Some(last) = self.path.last_mut() {
                *last = (id, alt);
            }
            alts.push(self.alternative()?);
        }
        self.path.pop();
        Ok(if alts.len() == 1 {
            alts.pop().unwrap_or(Node::Empty)
        } else {
            Node::Alt(alts)
        })
    }

    /// `Alternative :: Term*`
    fn alternative(&mut self) -> Result<Node> {
        let mut terms = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            terms.push(self.term()?);
        }
        Ok(match terms.len() {
            0 => Node::Empty,
            1 => terms.pop().unwrap_or(Node::Empty),
            _ => Node::Concat(terms),
        })
    }

    /// `Term :: Assertion | Atom Quantifier?`. In Unicode mode no assertion takes a quantifier.
    fn term(&mut self) -> Result<Node> {
        let start = self.i;
        let groups_before = self.groups;
        let (atom, quantifiable) = self.atom()?;
        let Some((min, max)) = self.quantifier()? else {
            return Ok(atom);
        };
        if !quantifiable {
            return Err(syntax(
                "nothing to repeat: an assertion can't take a quantifier",
                start,
            ));
        }
        let greedy = !self.eat('?');
        Ok(Node::Repeat {
            node: Box::new(atom),
            min,
            max,
            greedy,
            groups: (groups_before + 1, self.groups + 1),
        })
    }

    /// `Quantifier :: QuantifierPrefix ?`, the prefix only; `None` when no quantifier follows.
    fn quantifier(&mut self) -> Result<Option<(u32, Option<u32>)>> {
        let q = match self.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => {
                let at = self.i;
                self.i += 1;
                let Some(min) = self.decimal()? else {
                    return Err(syntax("a '{' that doesn't start a {n,m} quantifier", at));
                };
                let max = if self.eat(',') {
                    if self.peek() == Some('}') {
                        None
                    } else {
                        match self.decimal()? {
                            Some(m) => Some(m),
                            None => {
                                return Err(syntax(
                                    "a '{' that doesn't start a {n,m} quantifier",
                                    at,
                                ));
                            }
                        }
                    }
                } else {
                    Some(min)
                };
                if self.peek() != Some('}') {
                    return Err(syntax("a '{' that doesn't start a {n,m} quantifier", at));
                }
                if max.is_some_and(|m| m < min) {
                    return Err(syntax("the quantifier's numbers are out of order", at));
                }
                (min, max)
            }
            _ => return Ok(None),
        };
        self.i += 1;
        Ok(Some(q))
    }

    /// `DecimalDigits`, saturating at `u32::MAX` (section 22.2.1.1 allows any size; a count that large can't be
    /// compiled anyway).
    fn decimal(&mut self) -> Result<Option<u32>> {
        let start = self.i;
        let mut n: u32 = 0;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            n = n.saturating_mul(10).saturating_add(d);
            self.i += 1;
        }
        Ok((self.i > start).then_some(n))
    }

    /// An `Atom` or an `Assertion`, and whether a quantifier may follow it.
    fn atom(&mut self) -> Result<(Node, bool)> {
        let at = self.i;
        let Some(c) = self.peek() else {
            return Err(self.err("the pattern ends early"));
        };
        self.i += 1;
        Ok(match c {
            '^' => (
                Node::Look(if self.flags.multiline {
                    Look::EcmaLineStart
                } else {
                    Look::Start
                }),
                false,
            ),
            '$' => (
                Node::Look(if self.flags.multiline {
                    Look::EcmaLineEnd
                } else {
                    Look::End
                }),
                false,
            ),
            '.' => {
                let set = if self.flags.dot_all {
                    CharSet::all()
                } else {
                    line_terminators().negate()
                };
                (self.set(set), true)
            }
            '(' => self.group(at)?,
            '[' => (self.class(at)?, true),
            '\\' => self.atom_escape(at)?,
            '*' | '+' | '?' => return Err(syntax("nothing to repeat", at)),
            '{' => return Err(syntax("a lone '{' (escape it as \\{ in Unicode mode)", at)),
            '}' | ']' => {
                return Err(syntax(
                    format!("a lone '{c}' (escape it as \\{c} in Unicode mode)"),
                    at,
                ));
            }
            ')' => return Err(syntax("an unmatched ')'", at)),
            c => (self.set(CharSet::single(c as u32)), true),
        })
    }

    /// Everything after `(`: a capturing group, `(?:…)`, modifiers, or a lookaround.
    fn group(&mut self, at: usize) -> Result<(Node, bool)> {
        self.enter()?;
        let result = if self.eat('?') {
            match self.peek() {
                Some(':') => {
                    self.i += 1;
                    (self.disjunction()?, true)
                }
                Some('=') | Some('!') => {
                    let negate = self.peek() == Some('!');
                    self.i += 1;
                    let node = self.disjunction()?;
                    (
                        Node::Around {
                            node: Box::new(node),
                            behind: false,
                            negate,
                        },
                        false,
                    )
                }
                Some('<') if matches!(self.peek_at(1), Some('=') | Some('!')) => {
                    let negate = self.peek_at(1) == Some('!');
                    self.i += 2;
                    let node = self.disjunction()?;
                    (
                        Node::Around {
                            node: Box::new(node),
                            behind: true,
                            negate,
                        },
                        false,
                    )
                }
                Some('<') => {
                    self.i += 1;
                    let name = self.group_name()?;
                    self.groups += 1;
                    let index = self.groups;
                    self.check_duplicate(&name, at)?;
                    self.named.push(Named {
                        name,
                        index,
                        path: self.path.clone(),
                    });
                    let node = self.disjunction()?;
                    (
                        Node::Group {
                            node: Box::new(node),
                            index,
                        },
                        true,
                    )
                }
                _ => (self.modified(at)?, true),
            }
        } else {
            self.groups += 1;
            let index = self.groups;
            let node = self.disjunction()?;
            (
                Node::Group {
                    node: Box::new(node),
                    index,
                },
                true,
            )
        };
        if !self.eat(')') {
            return Err(syntax("an unclosed group", at));
        }
        self.depth -= 1;
        Ok(result)
    }

    /// `(? RegularExpressionModifiers : …)` and `(? Modifiers - Modifiers : …)` (section 22.2.1, with the early
    /// errors of 22.2.1.1): the flags `i`, `m` and `s`, each at most once, none both added and removed, and not both
    /// lists empty around a `-`.
    fn modified(&mut self, at: usize) -> Result<Node> {
        let mut add = Vec::new();
        while let Some(c @ ('i' | 'm' | 's')) = self.peek() {
            add.push(c);
            self.i += 1;
        }
        let mut remove = Vec::new();
        let dash = self.eat('-');
        if dash {
            while let Some(c @ ('i' | 'm' | 's')) = self.peek() {
                remove.push(c);
                self.i += 1;
            }
        }
        if !self.eat(':') {
            return Err(syntax(
                "an invalid group: '(?' must be followed by ':', '=', '!', '<' or modifiers and ':'",
                at,
            ));
        }
        if dash && add.is_empty() && remove.is_empty() {
            return Err(syntax("'(?-:' names no modifier", at));
        }
        let all: Vec<char> = add.iter().chain(&remove).copied().collect();
        for (k, c) in all.iter().enumerate() {
            if all[..k].contains(c) {
                return Err(syntax(format!("the modifier '{c}' appears twice"), at));
            }
        }
        let saved = self.flags;
        for (list, on) in [(&add, true), (&remove, false)] {
            for c in list {
                match c {
                    'i' => self.flags.icase = on,
                    'm' => self.flags.multiline = on,
                    _ => self.flags.dot_all = on,
                }
            }
        }
        let node = self.disjunction();
        self.flags = saved;
        node
    }

    /// Duplicate group names are allowed only in alternatives that can't both take part.
    fn check_duplicate(&self, name: &str, at: usize) -> Result<()> {
        for other in self.named.iter().filter(|n| n.name == name) {
            let separate = other
                .path
                .iter()
                .zip(&self.path)
                .find(|(a, b)| a != b)
                .is_some_and(|(a, b)| a.0 == b.0 && a.1 != b.1);
            if !separate {
                return Err(syntax(
                    format!(
                        "the group name '{name}' is used twice where both groups might take part"
                    ),
                    at,
                ));
            }
        }
        Ok(())
    }

    /// `GroupName :: < RegExpIdentifierName >`, after the `<`.
    fn group_name(&mut self) -> Result<String> {
        let at = self.i;
        let mut name = String::new();
        loop {
            let c = match self.peek() {
                Some('>') => {
                    self.i += 1;
                    break;
                }
                Some('\\') => {
                    self.i += 1;
                    if !self.eat('u') {
                        return Err(self.err("a group name may only use \\u escapes"));
                    }
                    let cp = self.unicode_escape()?;
                    char::from_u32(cp)
                        .ok_or_else(|| self.err("a group name can't hold a surrogate"))?
                }
                Some(c) => {
                    self.i += 1;
                    c
                }
                None => return Err(syntax("an unclosed group name", at)),
            };
            let ok = if name.is_empty() {
                c == '$' || c == '_' || crossdb_unicode::ident::is_id_start(c)
            } else {
                c == '$'
                    || c == '\u{200C}'
                    || c == '\u{200D}'
                    || crossdb_unicode::ident::is_id_continue(c)
            };
            if !ok {
                return Err(syntax(format!("{c:?} can't be part of a group name"), at));
            }
            name.push(c);
        }
        if name.is_empty() {
            return Err(syntax("an empty group name", at));
        }
        Ok(name)
    }

    /// `AtomEscape`, after the `\`.
    fn atom_escape(&mut self, at: usize) -> Result<(Node, bool)> {
        let Some(c) = self.peek() else {
            return Err(syntax("the pattern ends with '\\'", at));
        };
        match c {
            'b' | 'B' => {
                self.i += 1;
                let icase = self.flags.icase;
                Ok((
                    Node::Look(if c == 'b' {
                        Look::WordBoundary { icase }
                    } else {
                        Look::NotWordBoundary { icase }
                    }),
                    false,
                ))
            }
            '1'..='9' => {
                let n = self.decimal()?.unwrap_or(0);
                self.pending.push((Pending::Number(n), self.flags.icase));
                Ok((
                    Node::BackRef {
                        groups: vec![n],
                        icase: self.flags.icase,
                    },
                    true,
                ))
            }
            'k' => {
                self.i += 1;
                if !self.eat('<') {
                    return Err(syntax("\\k must be followed by <name>", at));
                }
                let name = self.group_name()?;
                self.pending.push((Pending::Name(name), self.flags.icase));
                Ok((
                    Node::BackRef {
                        groups: Vec::new(),
                        icase: self.flags.icase,
                    },
                    true,
                ))
            }
            _ => {
                let set = self.class_escape(at, false)?;
                Ok((self.set(set), true))
            }
        }
    }

    /// `\d \D \s \S \w \W \p{…} \P{…}` or a `CharacterEscape`, after the `\`, as a set. In a class, `\b` is U+0008
    /// and `\-` is `-`.
    fn class_escape(&mut self, at: usize, in_class: bool) -> Result<CharSet> {
        let Some(c) = self.peek() else {
            return Err(syntax("the pattern ends with '\\'", at));
        };
        self.i += 1;
        let icase = self.flags.icase;
        Ok(match c {
            'd' => digits(),
            'D' => digits().negate(),
            's' => spaces(),
            'S' => spaces().negate(),
            'w' => word_chars(icase),
            'W' => word_chars(icase).negate(),
            'p' | 'P' => {
                let set = self.property(at)?;
                if c == 'P' { set.negate() } else { set }
            }
            'b' if in_class => CharSet::single(0x08),
            '-' if in_class => CharSet::single('-' as u32),
            _ => {
                self.i -= 1;
                CharSet::single(self.character_escape(at)?)
            }
        })
    }

    /// `\p{…}` after the `p`: `{Name=Value}` or `{Value}` (section 22.2.2.9).
    fn property(&mut self, at: usize) -> Result<CharSet> {
        if !self.eat('{') {
            return Err(syntax("\\p and \\P need {…} in Unicode mode", at));
        }
        let mut text = String::new();
        loop {
            match self.peek() {
                Some('}') => {
                    self.i += 1;
                    break;
                }
                Some(c) if c.is_ascii_alphanumeric() || c == '_' || c == '=' => {
                    text.push(c);
                    self.i += 1;
                }
                _ => return Err(syntax("an invalid \\p{…} property", at)),
            }
        }
        let (name, value) = match text.split_once('=') {
            Some((n, v)) => (Some(n), v),
            None => (None, text.as_str()),
        };
        match crossdb_unicode::ecma::property(name, value) {
            Some(ranges) if !value.contains('=') => {
                Ok(CharSet::from_ranges(ranges.iter().copied()))
            }
            _ => Err(syntax(
                format!("unknown Unicode property \\p{{{text}}}"),
                at,
            )),
        }
    }

    /// `CharacterEscape` (section 22.2.1), after the `\`, as a code point.
    fn character_escape(&mut self, at: usize) -> Result<u32> {
        let Some(c) = self.peek() else {
            return Err(syntax("the pattern ends with '\\'", at));
        };
        self.i += 1;
        Ok(match c {
            'f' => 0x0C,
            'n' => 0x0A,
            'r' => 0x0D,
            't' => 0x09,
            'v' => 0x0B,
            'c' => match self.peek() {
                Some(l) if l.is_ascii_alphabetic() => {
                    self.i += 1;
                    l as u32 % 32
                }
                _ => return Err(syntax("\\c must be followed by an ASCII letter", at)),
            },
            '0' => {
                if self.peek().is_some_and(|d| d.is_ascii_digit()) {
                    return Err(syntax(
                        "\\0 can't be followed by a digit in Unicode mode",
                        at,
                    ));
                }
                0
            }
            'x' => {
                let hi = self.hex_digit();
                let lo = self.hex_digit();
                match (hi, lo) {
                    (Some(h), Some(l)) => h * 16 + l,
                    _ => return Err(syntax("\\x must be followed by two hex digits", at)),
                }
            }
            'u' => self.unicode_escape()?,
            c if is_syntax_char(c) || c == '/' => c as u32,
            c => {
                return Err(syntax(
                    format!("'\\{c}' is not a valid escape in Unicode mode"),
                    at,
                ));
            }
        })
    }

    fn hex_digit(&mut self) -> Option<u32> {
        let d = self.peek()?.to_digit(16)?;
        self.i += 1;
        Some(d)
    }

    fn hex4(&mut self) -> Option<u32> {
        let save = self.i;
        let mut v = 0;
        for _ in 0..4 {
            match self.hex_digit() {
                Some(d) => v = v * 16 + d,
                None => {
                    self.i = save;
                    return None;
                }
            }
        }
        Some(v)
    }

    /// `RegExpUnicodeEscapeSequence[+UnicodeMode]`, after the `u`: `XXXX`, a surrogate pair `XXXX\uXXXX`, or
    /// `{X…}` up to U+10FFFF.
    fn unicode_escape(&mut self) -> Result<u32> {
        let at = self.i;
        if self.eat('{') {
            let mut v: u32 = 0;
            let mut n = 0;
            while let Some(d) = self.hex_digit() {
                v = v.saturating_mul(16).saturating_add(d);
                n += 1;
            }
            if n == 0 || !self.eat('}') || v > 0x10FFFF {
                return Err(syntax("an invalid \\u{…} escape", at));
            }
            return Ok(v);
        }
        let Some(first) = self.hex4() else {
            return Err(syntax("\\u must be followed by four hex digits or {…}", at));
        };
        if (0xD800..0xDC00).contains(&first)
            && self.peek() == Some('\\')
            && self.peek_at(1) == Some('u')
        {
            let save = self.i;
            self.i += 2;
            match self.hex4() {
                Some(second) if (0xDC00..0xE000).contains(&second) => {
                    return Ok(0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00));
                }
                _ => self.i = save,
            }
        }
        Ok(first)
    }

    /// `CharacterClass`, after the `[` (section 22.2.1, ClassContents in Unicode mode, not UnicodeSets mode).
    fn class(&mut self, at: usize) -> Result<Node> {
        self.enter()?;
        let invert = self.eat('^');
        let mut set = CharSet::empty();
        loop {
            match self.peek() {
                None => return Err(syntax("an unclosed character class", at)),
                Some(']') => {
                    self.i += 1;
                    break;
                }
                _ => {}
            }
            let first_at = self.i;
            let (first, single) = self.class_atom(at)?;
            if self.peek() == Some('-') && self.peek_at(1).is_some_and(|c| c != ']') {
                self.i += 1;
                let (second, second_single) = self.class_atom(at)?;
                let (Some(lo), Some(hi)) = (single, second_single) else {
                    return Err(syntax(
                        "a class escape can't be a range's end in Unicode mode",
                        first_at,
                    ));
                };
                if lo > hi {
                    return Err(syntax("the range is out of order", first_at));
                }
                let _ = second;
                set = set.union(&CharSet::range(lo, hi));
            } else {
                set = set.union(&first);
            }
        }
        self.depth -= 1;
        // CharacterSetMatcher: under `i`, a character matches if its canonical form is a member's; then `^` inverts.
        let set = if self.flags.icase {
            case_closure(&set)
        } else {
            set
        };
        Ok(Node::Set(if invert { set.negate() } else { set }))
    }

    /// `ClassAtom`: its set, and the code point when it is a single character (a range end).
    fn class_atom(&mut self, at: usize) -> Result<(CharSet, Option<u32>)> {
        let Some(c) = self.peek() else {
            return Err(syntax("an unclosed character class", at));
        };
        self.i += 1;
        if c != '\\' {
            return Ok((CharSet::single(c as u32), Some(c as u32)));
        }
        let esc_at = self.i - 1;
        let single = matches!(self.peek(), Some(e) if !matches!(e, 'd' | 'D' | 's' | 'S' | 'w' | 'W' | 'p' | 'P'));
        let set = self.class_escape(esc_at, true)?;
        let cp = if single {
            set.ranges().first().map(|r| r.0)
        } else {
            None
        };
        Ok((set, cp))
    }

    /// Resolves the back-references once every group is numbered and named.
    fn resolve(
        &self,
        node: &mut Node,
        refs: &mut std::slice::Iter<'_, (Pending, bool)>,
    ) -> Result<()> {
        match node {
            Node::BackRef { groups, .. } => {
                let Some((pending, _)) = refs.next() else {
                    return Err(ExecError::internal(
                        "a back-reference without its pending entry",
                    ));
                };
                *groups = match pending {
                    Pending::Number(n) => {
                        if *n == 0 || *n > self.groups {
                            return Err(syntax(
                                format!("\\{n} refers to a group the pattern doesn't have"),
                                0,
                            ));
                        }
                        vec![*n]
                    }
                    Pending::Name(name) => {
                        let found: Vec<u32> = self
                            .named
                            .iter()
                            .filter(|g| &g.name == name)
                            .map(|g| g.index)
                            .collect();
                        if found.is_empty() {
                            return Err(syntax(
                                format!(
                                    "\\k<{name}> refers to a group name the pattern doesn't have"
                                ),
                                0,
                            ));
                        }
                        found
                    }
                };
                Ok(())
            }
            Node::Concat(v) | Node::Alt(v) => v.iter_mut().try_for_each(|n| self.resolve(n, refs)),
            Node::Repeat { node, .. } | Node::Group { node, .. } | Node::Around { node, .. } => {
                self.resolve(node, refs)
            }
            Node::Empty | Node::Set(_) | Node::Look(_) => Ok(()),
        }
    }
}

/// Parses an ECMA-262 pattern in Unicode mode; returns the tree and its number of capturing groups.
fn parse(pattern: &str) -> Result<(Node, u32)> {
    let mut p = Parser {
        cs: pattern.chars().collect(),
        i: 0,
        flags: Flags::default(),
        groups: 0,
        named: Vec::new(),
        path: Vec::new(),
        disjunctions: 0,
        depth: 0,
        pending: Vec::new(),
    };
    let mut node = p.disjunction()?;
    if p.i < p.cs.len() {
        return Err(p.err("an unmatched ')'"));
    }
    // A pattern with a named group may refer to it by \k only; without one, \k is not an escape (Annex B), but
    // Unicode mode always parses \k<…> as a named reference.
    let pending = std::mem::take(&mut p.pending);
    let mut refs = pending.iter();
    p.resolve(&mut node, &mut refs)?;
    Ok((node, p.groups))
}

/// Lowers a pattern without back-references or lookaround to the automaton's tree.
fn lower(node: &Node) -> Hir {
    match node {
        Node::Empty => Hir::Empty,
        Node::Set(s) => Hir::Class(s.clone()),
        Node::Concat(v) => Hir::Concat(v.iter().map(lower).collect()),
        Node::Alt(v) => Hir::Alt(v.iter().map(lower).collect()),
        Node::Repeat {
            node,
            min,
            max,
            greedy,
            ..
        } => Hir::Repeat {
            hir: Box::new(lower(node)),
            min: *min,
            max: *max,
            greedy: *greedy,
        },
        Node::Group { node, .. } => lower(node),
        Node::Look(l) => Hir::Look(*l),
        // needs_backtracking() routes these to the backtracker.
        Node::Around { .. } | Node::BackRef { .. } => Hir::Empty,
    }
}

/// A backtracking program's instruction.
#[derive(Clone, Debug)]
enum Op {
    /// Consume one character in `sets[i]`, forwards or (in a lookbehind) backwards.
    Set(u32),
    /// Try the first target, then the second.
    Split(u32, u32),
    Jmp(u32),
    Save(u32),
    Look(Look),
    BackRef {
        groups: Vec<u32>,
        icase: bool,
    },
    /// Run sub-program `prog` here; it is atomic.
    Around {
        prog: u32,
        negate: bool,
    },
    /// Record the position in register `r` (an iteration's start).
    Mark(u32),
    /// Fail if the position equals register `r` (an optional iteration that matched the empty string).
    Progress(u32),
    /// Reset capture slots `from..to`.
    Clear(u32, u32),
    Match,
}

struct Program {
    ops: Vec<Op>,
    backward: bool,
}

/// The backtracking matcher's compiled form: the main program and the lookaround sub-programs.
pub struct Backtracker {
    progs: Vec<Program>,
    sets: Vec<CharSet>,
    slots: usize,
    regs: usize,
}

struct Compiler {
    progs: Vec<Program>,
    sets: Vec<CharSet>,
    regs: u32,
    total: usize,
}

impl Compiler {
    fn push(&mut self, ops: &mut Vec<Op>, op: Op) -> Result<u32> {
        self.total += 1;
        if self.total > MAX_OPS {
            return Err(ExecError::invalid_regex(format!(
                "the regular expression is too large (more than {MAX_OPS} instructions)"
            )));
        }
        ops.push(op);
        Ok(ops.len() as u32 - 1)
    }

    fn program(&mut self, node: &Node, backward: bool) -> Result<u32> {
        let mut ops = Vec::new();
        self.emit(&mut ops, node, backward)?;
        self.push(&mut ops, Op::Match)?;
        self.progs.push(Program { ops, backward });
        Ok(self.progs.len() as u32 - 1)
    }

    fn emit(&mut self, ops: &mut Vec<Op>, node: &Node, backward: bool) -> Result<()> {
        match node {
            Node::Empty => {}
            Node::Set(s) => {
                self.sets.push(s.clone());
                let k = self.sets.len() as u32 - 1;
                self.push(ops, Op::Set(k))?;
            }
            Node::Concat(v) => {
                if backward {
                    for n in v.iter().rev() {
                        self.emit(ops, n, backward)?;
                    }
                } else {
                    for n in v {
                        self.emit(ops, n, backward)?;
                    }
                }
            }
            Node::Alt(v) => {
                let mut jumps = Vec::new();
                for (k, n) in v.iter().enumerate() {
                    if k + 1 < v.len() {
                        let split = self.push(ops, Op::Split(0, 0))?;
                        self.emit(ops, n, backward)?;
                        jumps.push(self.push(ops, Op::Jmp(0))?);
                        let next = ops.len() as u32;
                        ops[split as usize] = Op::Split(split + 1, next);
                    } else {
                        self.emit(ops, n, backward)?;
                    }
                }
                let end = ops.len() as u32;
                for j in jumps {
                    ops[j as usize] = Op::Jmp(end);
                }
            }
            Node::Group { node, index } => {
                let (open, close) = (2 * index, 2 * index + 1);
                let (first, second) = if backward {
                    (close, open)
                } else {
                    (open, close)
                };
                self.push(ops, Op::Save(first))?;
                self.emit(ops, node, backward)?;
                self.push(ops, Op::Save(second))?;
            }
            Node::Look(l) => {
                self.push(ops, Op::Look(*l))?;
            }
            Node::BackRef { groups, icase } => {
                self.push(
                    ops,
                    Op::BackRef {
                        groups: groups.clone(),
                        icase: *icase,
                    },
                )?;
            }
            Node::Around {
                node,
                behind,
                negate,
            } => {
                let prog = self.program(node, *behind)?;
                self.push(
                    ops,
                    Op::Around {
                        prog,
                        negate: *negate,
                    },
                )?;
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
                groups,
            } => {
                let clear = (2 * groups.0, 2 * groups.1);
                for _ in 0..*min {
                    if clear.0 < clear.1 {
                        self.push(ops, Op::Clear(clear.0, clear.1))?;
                    }
                    self.emit(ops, node, backward)?;
                }
                let reg = self.regs;
                self.regs += 1;
                let optional = |c: &mut Compiler, ops: &mut Vec<Op>| -> Result<u32> {
                    let split = c.push(ops, Op::Split(0, 0))?;
                    c.push(ops, Op::Mark(reg))?;
                    if clear.0 < clear.1 {
                        c.push(ops, Op::Clear(clear.0, clear.1))?;
                    }
                    c.emit(ops, node, backward)?;
                    c.push(ops, Op::Progress(reg))?;
                    Ok(split)
                };
                match max {
                    None => {
                        let split = optional(self, ops)?;
                        self.push(ops, Op::Jmp(split))?;
                        let exit = ops.len() as u32;
                        ops[split as usize] = if *greedy {
                            Op::Split(split + 1, exit)
                        } else {
                            Op::Split(exit, split + 1)
                        };
                    }
                    Some(m) => {
                        let mut splits = Vec::new();
                        for _ in *min..*m {
                            splits.push(optional(self, ops)?);
                        }
                        let exit = ops.len() as u32;
                        for s in splits {
                            ops[s as usize] = if *greedy {
                                Op::Split(s + 1, exit)
                            } else {
                                Op::Split(exit, s + 1)
                            };
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// An undo record on the backtracking stack.
enum Undo {
    /// A choice point: resume at `pc` with position `pos`.
    Branch {
        pc: u32,
        pos: usize,
    },
    Slot {
        slot: u32,
        old: Option<usize>,
    },
    Reg {
        reg: u32,
        old: usize,
    },
}

impl Backtracker {
    fn compile(node: &Node, groups: u32) -> Result<Backtracker> {
        let mut c = Compiler {
            progs: Vec::new(),
            sets: Vec::new(),
            regs: 0,
            total: 0,
        };
        // Program 0 is the main program; lookaround sub-programs are added as they are met, so compile into a
        // placeholder first.
        c.progs.push(Program {
            ops: Vec::new(),
            backward: false,
        });
        let mut ops = Vec::new();
        let whole = Node::Group {
            node: Box::new(node.clone()),
            index: 0,
        };
        c.emit(&mut ops, &whole, false)?;
        c.push(&mut ops, Op::Match)?;
        c.progs[0] = Program {
            ops,
            backward: false,
        };
        Ok(Backtracker {
            progs: c.progs,
            sets: c.sets,
            slots: 2 * (groups as usize + 1),
            regs: c.regs as usize,
        })
    }

    /// Whether the pattern matches somewhere in `text`, taking at most [`STEP_BUDGET`] steps.
    pub fn is_match(&self, text: &str) -> Result<bool> {
        let mut steps = 0u64;
        let mut slots = vec![None; self.slots];
        let mut regs = vec![0usize; self.regs];
        let mut pos = 0;
        loop {
            slots.iter_mut().for_each(|s| *s = None);
            if self
                .run(0, text, pos, &mut slots, &mut regs, &mut steps)?
                .is_some()
            {
                return Ok(true);
            }
            match text[pos..].chars().next() {
                Some(c) => pos += c.len_utf8(),
                None => return Ok(false),
            }
        }
    }

    /// Runs program `prog` from `start`; the end position of the first match, with `slots` holding its captures.
    fn run(
        &self,
        prog: u32,
        text: &str,
        start: usize,
        slots: &mut [Option<usize>],
        regs: &mut [usize],
        steps: &mut u64,
    ) -> Result<Option<usize>> {
        let program = &self.progs[prog as usize];
        let ops = &program.ops;
        let backward = program.backward;
        let mut stack: Vec<Undo> = Vec::new();
        let mut pc: u32 = 0;
        let mut pos = start;
        loop {
            *steps += 1;
            if *steps > STEP_BUDGET {
                return Err(ExecError::regex_budget(format!(
                    "the ECMA-262 regular expression used up its budget of {STEP_BUDGET} steps"
                )));
            }
            let ok = match &ops[pc as usize] {
                Op::Match => return Ok(Some(pos)),
                Op::Set(k) => {
                    let c = if backward {
                        text[..pos].chars().next_back()
                    } else {
                        text[pos..].chars().next()
                    };
                    match c {
                        Some(c) if self.sets[*k as usize].contains(c as u32) => {
                            if backward {
                                pos -= c.len_utf8();
                            } else {
                                pos += c.len_utf8();
                            }
                            pc += 1;
                            true
                        }
                        _ => false,
                    }
                }
                Op::Split(a, b) => {
                    stack.push(Undo::Branch { pc: *b, pos });
                    pc = *a;
                    true
                }
                Op::Jmp(t) => {
                    pc = *t;
                    true
                }
                Op::Save(s) => {
                    stack.push(Undo::Slot {
                        slot: *s,
                        old: slots[*s as usize],
                    });
                    slots[*s as usize] = Some(pos);
                    pc += 1;
                    true
                }
                Op::Look(l) => {
                    if prog::Context::at(text, pos).holds(*l) {
                        pc += 1;
                        true
                    } else {
                        false
                    }
                }
                Op::Mark(r) => {
                    stack.push(Undo::Reg {
                        reg: *r,
                        old: regs[*r as usize],
                    });
                    regs[*r as usize] = pos;
                    pc += 1;
                    true
                }
                Op::Progress(r) => {
                    if regs[*r as usize] == pos {
                        false
                    } else {
                        pc += 1;
                        true
                    }
                }
                Op::Clear(from, to) => {
                    for s in *from..*to {
                        if slots[s as usize].is_some() {
                            stack.push(Undo::Slot {
                                slot: s,
                                old: slots[s as usize],
                            });
                            slots[s as usize] = None;
                        }
                    }
                    pc += 1;
                    true
                }
                Op::BackRef { groups, icase } => {
                    // At most one of the groups has taken part (section 22.2.2.7.2, BackreferenceMatcher).
                    let captured = groups.iter().find_map(|&g| {
                        match (slots[2 * g as usize], slots[2 * g as usize + 1]) {
                            (Some(a), Some(b)) => Some((a.min(b), a.max(b))),
                            _ => None,
                        }
                    });
                    match captured {
                        None => {
                            pc += 1;
                            true
                        }
                        Some((a, b)) => match backref(text, &text[a..b], pos, backward, *icase) {
                            Some(next) => {
                                pos = next;
                                pc += 1;
                                true
                            }
                            None => false,
                        },
                    }
                }
                Op::Around { prog: sub, negate } => {
                    let mut inner = slots.to_vec();
                    let found = self
                        .run(*sub, text, pos, &mut inner, regs, steps)?
                        .is_some();
                    if found == *negate {
                        false
                    } else {
                        if !*negate {
                            for (k, v) in inner.into_iter().enumerate() {
                                if slots[k] != v {
                                    stack.push(Undo::Slot {
                                        slot: k as u32,
                                        old: slots[k],
                                    });
                                    slots[k] = v;
                                }
                            }
                        }
                        pc += 1;
                        true
                    }
                }
            };
            if ok {
                continue;
            }
            // Backtrack to the latest choice point, undoing what was done since.
            loop {
                match stack.pop() {
                    None => return Ok(None),
                    Some(Undo::Branch { pc: p, pos: q }) => {
                        pc = p;
                        pos = q;
                        break;
                    }
                    Some(Undo::Slot { slot, old }) => slots[slot as usize] = old,
                    Some(Undo::Reg { reg, old }) => regs[reg as usize] = old,
                }
            }
        }
    }
}

/// Matches the captured text `cap` at `pos` (backwards in a lookbehind), comparing canonical forms under `i`; the
/// position after it.
fn backref(text: &str, cap: &str, pos: usize, backward: bool, icase: bool) -> Option<usize> {
    let eq = |a: char, b: char| {
        if icase {
            canonicalize(a as u32) == canonicalize(b as u32)
        } else {
            a == b
        }
    };
    if backward {
        let mut p = pos;
        for c in cap.chars().rev() {
            let t = text[..p].chars().next_back()?;
            if !eq(c, t) {
                return None;
            }
            p -= t.len_utf8();
        }
        Some(p)
    } else {
        let mut p = pos;
        for c in cap.chars() {
            let t = text[p..].chars().next()?;
            if !eq(c, t) {
                return None;
            }
            p += t.len_utf8();
        }
        Some(p)
    }
}

enum Engine {
    Automaton { prog: Prog, dfa: Mutex<Dfa> },
    Backtrack(Backtracker),
}

/// A compiled ECMA-262 pattern, shareable between threads.
pub struct EcmaRegex {
    engine: Engine,
    source: String,
}

impl std::fmt::Debug for EcmaRegex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EcmaRegex")
            .field("source", &self.source)
            .field("backtracking", &matches!(self.engine, Engine::Backtrack(_)))
            .finish()
    }
}

impl EcmaRegex {
    /// Compiles `pattern` as `/pattern/u`. A pattern ECMA-262 rejects (a `SyntaxError`) is `invalid_regex`.
    pub fn new(pattern: &str) -> Result<EcmaRegex> {
        let (node, groups) = parse(pattern)?;
        let engine = if node.needs_backtracking() {
            Engine::Backtrack(Backtracker::compile(&node, groups)?)
        } else {
            let prog = Prog::compile(&lower(&node), 0, false)?;
            let dfa = Mutex::new(Dfa::new(&prog));
            Engine::Automaton { prog, dfa }
        };
        Ok(EcmaRegex {
            engine,
            source: pattern.to_string(),
        })
    }

    /// The pattern's text.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Whether the pattern runs on the backtracking matcher.
    pub fn backtracks(&self) -> bool {
        matches!(self.engine, Engine::Backtrack(_))
    }

    /// Whether the pattern matches some part of `text`. Only the backtracking matcher can fail, when it uses up its
    /// step budget.
    pub fn is_match(&self, text: &str) -> Result<bool> {
        match &self.engine {
            Engine::Automaton { prog, dfa } => Ok(match dfa.try_lock() {
                Ok(mut d) => d.is_match(prog, text),
                Err(_) => prog::pike(prog, text).is_some(),
            }),
            Engine::Backtrack(b) => b.is_match(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(p: &str, t: &str) -> bool {
        EcmaRegex::new(p).unwrap().is_match(t).unwrap()
    }

    #[test]
    fn closure_under_case_folding() {
        let s = case_closure(&CharSet::single('k' as u32));
        assert!(s.contains('K' as u32) && s.contains(0x212A) && s.contains('k' as u32));
        let w = word_chars(true);
        assert!(w.contains(0x17F) && w.contains(0x212A));
    }

    #[test]
    fn both_matchers_agree_on_simple_cases() {
        assert!(m("^a+$", "aaa"));
        assert!(!m("^a+$", "aab"));
        assert!(m(r"(a)\1", "xaax"));
        assert!(!m(r"^(a)\1$", "ab"));
        assert!(m(r"(?<=\$)\d+", "cost $42"));
        assert!(!m(r"(?<!\$)\b\d+", "$42"));
    }
}
