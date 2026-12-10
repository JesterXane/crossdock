//! Reads a grammar written in the W3C EBNF notation of XML 1.0 (Fifth Edition), section 6 "Notation"
//! (<https://www.w3.org/TR/xml/#sec-notation>), with CrossQL's two documented extensions (wiki: CrossDB-CrossQL-Reference,
//! "Grammar notation"):
//!
//! - `^'x'` or `^NAME`: the terminal must touch the token before it (no whitespace or comment between them);
//! - `\p{Name}` inside a character class: the Unicode property `Name` (`ID_Start`, `ID_Continue`, `Pc`).
//!
//! It also reads directives, comments that start with `/*@`:
//!
//! - `/*@ start Rule */`: the start symbol of the syntactic grammar;
//! - `/*@ skip NAME ... */`: lexical rules whose matches are dropped (whitespace, comments);
//! - `/*@ tokens NAME ... */`: the token rules of the default lexical mode, in priority order;
//! - `/*@ keywords NAME */`: the token rule whose matches are keywords when their text, in capitals, is one;
//! - `/*@ mode gql NAME=NAME ... */`: a lexical mode that replaces some token rules with others;
//! - `/*@ llK Rule: reason */` (K = 2, 3 or 4): the choices inside `Rule` may need K tokens of lookahead (an LL(1)
//!   exception).
//!
//! Rule names in capitals (`IDENTIFIER`, `CHARACTER_STRING_LITERAL`) are lexical: they match characters. Other rule
//! names (`QueryExpression`) are syntactic: they match tokens. Precedence, from loosest: `|`, concatenation, `-`,
//! then the postfix operators `?`, `*` and `+`.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// One item of a character class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassItem {
    /// An inclusive range of code points; a single character is a range of one.
    Range(u32, u32),
    /// A Unicode property, `\p{Name}`.
    Prop(String),
}

/// `[...]` or `[^...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Class {
    pub negated: bool,
    pub items: Vec<ClassItem>,
}

/// An expression of the notation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expr {
    /// `A B ...`
    Seq(Vec<Expr>),
    /// `A | B | ...`
    Alt(Vec<Expr>),
    /// `A?`
    Opt(Box<Expr>),
    /// `A*`
    Star(Box<Expr>),
    /// `A+`
    Plus(Box<Expr>),
    /// `A - B`
    Diff(Box<Expr>, Box<Expr>),
    /// `'text'` or `"text"`; `touch` is the `^` extension.
    Lit { text: String, touch: bool },
    /// A reference to a rule; `touch` is the `^` extension.
    Ref { name: String, touch: bool },
    /// `#xN`, `[...]`, `[^...]`.
    Class(Class),
}

/// One rule, `Name ::= expr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub name: String,
    pub expr: Expr,
    /// 1-based line of the rule's name.
    pub line: usize,
    /// The source text of the rule's right-hand side, trimmed, for rendering.
    pub source: String,
    /// The plain comments (not directives) directly before the rule, in order.
    pub doc: Vec<String>,
}

impl Rule {
    pub fn is_lexical(&self) -> bool {
        is_lexical_name(&self.name)
    }
}

/// A rule name in capitals, digits and `_` names a lexical rule.
pub fn is_lexical_name(name: &str) -> bool {
    name.bytes().any(|b| b.is_ascii_uppercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// An LL(1) exception, `/*@ llK Rule: reason */`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exception {
    pub rule: String,
    /// The tokens of lookahead allowed: 2 to 4.
    pub k: usize,
    pub reason: String,
    pub line: usize,
}

/// A whole grammar file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grammar {
    pub rules: Vec<Rule>,
    pub start: Option<String>,
    pub skip: Vec<String>,
    pub tokens: Vec<String>,
    /// The token rule whose matches become keywords.
    pub keyword_rule: Option<String>,
    /// `/*@ prefer-names W ... */`: keywords the non-reserved word search tries first, in order.
    pub prefer_names: Vec<String>,
    /// Mode name to `(replaced, replacement)` pairs.
    pub modes: BTreeMap<String, Vec<(String, String)>>,
    pub exceptions: Vec<Exception>,
    /// Plain comments that are not attached to a rule, with their line, for rendering section headings.
    pub sections: Vec<(usize, String)>,
}

impl Grammar {
    pub fn rule(&self, name: &str) -> Option<&Rule> {
        self.rules.iter().find(|r| r.name == name)
    }

    pub fn index(&self) -> BTreeMap<&str, usize> {
        self.rules
            .iter()
            .enumerate()
            .map(|(i, r)| (r.name.as_str(), i))
            .collect()
    }
}

/// A problem in a grammar file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EbnfError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for EbnfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

impl std::error::Error for EbnfError {}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Name(String),
    Define,
    Lit(String),
    Class(Class),
    Open,
    Close,
    Question,
    Star,
    Plus,
    Bar,
    Minus,
    Caret,
    Comment(String),
    Directive(String),
}

struct Lexed {
    tok: Tok,
    line: usize,
    column: usize,
    /// Byte offsets in the source.
    start: usize,
    end: usize,
}

fn err<T>(line: usize, column: usize, message: impl Into<String>) -> Result<T, EbnfError> {
    Err(EbnfError {
        line,
        column,
        message: message.into(),
    })
}

fn lex(src: &str) -> Result<Vec<Lexed>, EbnfError> {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let mut out = Vec::new();
    let (mut i, mut line, mut col) = (0usize, 1usize, 1usize);
    let at = |i: usize| chars.get(i).map(|&(_, c)| c);
    let off = |i: usize| chars.get(i).map_or(src.len(), |&(o, _)| o);
    while let Some(c) = at(i) {
        let (start_line, start_col, start) = (line, col, i);
        let advance = |i: &mut usize, line: &mut usize, col: &mut usize| {
            if at(*i) == Some('\n') {
                *line += 1;
                *col = 1;
            } else {
                *col += 1;
            }
            *i += 1;
        };
        if c.is_whitespace() {
            advance(&mut i, &mut line, &mut col);
            continue;
        }
        let tok = if c == '/' && at(i + 1) == Some('*') {
            advance(&mut i, &mut line, &mut col);
            advance(&mut i, &mut line, &mut col);
            let body_start = i;
            loop {
                match at(i) {
                    None => return err(start_line, start_col, "unterminated comment"),
                    Some('*') if at(i + 1) == Some('/') => break,
                    Some(_) => advance(&mut i, &mut line, &mut col),
                }
            }
            let body: String = chars[body_start..i].iter().map(|&(_, c)| c).collect();
            advance(&mut i, &mut line, &mut col);
            advance(&mut i, &mut line, &mut col);
            match body.strip_prefix('@') {
                Some(d) => Tok::Directive(d.trim().to_string()),
                None => Tok::Comment(body.trim().to_string()),
            }
        } else if c.is_ascii_alphabetic() || c == '_' {
            while at(i).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                advance(&mut i, &mut line, &mut col);
            }
            Tok::Name(chars[start..i].iter().map(|&(_, c)| c).collect())
        } else if c == ':' {
            if at(i + 1) != Some(':') || at(i + 2) != Some('=') {
                return err(line, col, "expected '::='");
            }
            for _ in 0..3 {
                advance(&mut i, &mut line, &mut col);
            }
            Tok::Define
        } else if c == '\'' || c == '"' {
            advance(&mut i, &mut line, &mut col);
            let body_start = i;
            loop {
                match at(i) {
                    None | Some('\n') => return err(start_line, start_col, "unterminated literal"),
                    Some(q) if q == c => break,
                    Some(_) => advance(&mut i, &mut line, &mut col),
                }
            }
            let text: String = chars[body_start..i].iter().map(|&(_, c)| c).collect();
            advance(&mut i, &mut line, &mut col);
            if text.is_empty() {
                return err(start_line, start_col, "empty literal");
            }
            Tok::Lit(text)
        } else if c == '#' {
            advance(&mut i, &mut line, &mut col);
            let cp = hex_char(&chars, &mut i, start_line, start_col)?;
            col += i - start - 1;
            Tok::Class(Class {
                negated: false,
                items: vec![ClassItem::Range(cp, cp)],
            })
        } else if c == '[' {
            advance(&mut i, &mut line, &mut col);
            let negated = at(i) == Some('^');
            if negated {
                advance(&mut i, &mut line, &mut col);
            }
            let mut items = Vec::new();
            loop {
                let item_start = i;
                let lo = match at(i) {
                    None | Some('\n') => return err(start_line, start_col, "unterminated class"),
                    Some(']') if !items.is_empty() => break,
                    Some('#') if at(i + 1) == Some('x') => {
                        i += 1;
                        hex_char(&chars, &mut i, start_line, start_col)?
                    }
                    Some('\\') if at(i + 1) == Some('p') && at(i + 2) == Some('{') => {
                        i += 3;
                        let name_start = i;
                        while at(i).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                            i += 1;
                        }
                        if at(i) != Some('}') || i == name_start {
                            return err(start_line, start_col, "bad \\p{...}");
                        }
                        let name: String = chars[name_start..i].iter().map(|&(_, c)| c).collect();
                        i += 1;
                        col += i - item_start;
                        items.push(ClassItem::Prop(name));
                        continue;
                    }
                    Some(c) => {
                        i += 1;
                        c as u32
                    }
                };
                let hi = if at(i) == Some('-') && at(i + 1).is_some_and(|c| c != ']') {
                    i += 1;
                    match at(i) {
                        Some('#') if at(i + 1) == Some('x') => {
                            i += 1;
                            hex_char(&chars, &mut i, start_line, start_col)?
                        }
                        Some(c) => {
                            i += 1;
                            c as u32
                        }
                        None => return err(start_line, start_col, "unterminated class"),
                    }
                } else {
                    lo
                };
                if hi < lo {
                    return err(start_line, start_col, "range end before start");
                }
                col += i - item_start;
                items.push(ClassItem::Range(lo, hi));
            }
            advance(&mut i, &mut line, &mut col);
            Tok::Class(Class { negated, items })
        } else {
            let t = match c {
                '(' => Tok::Open,
                ')' => Tok::Close,
                '?' => Tok::Question,
                '*' => Tok::Star,
                '+' => Tok::Plus,
                '|' => Tok::Bar,
                '-' => Tok::Minus,
                '^' => Tok::Caret,
                other => return err(line, col, format!("unexpected character {other:?}")),
            };
            advance(&mut i, &mut line, &mut col);
            t
        };
        out.push(Lexed {
            tok,
            line: start_line,
            column: start_col,
            start: off(start),
            end: off(i),
        });
    }
    Ok(out)
}

fn hex_char(
    chars: &[(usize, char)],
    i: &mut usize,
    line: usize,
    column: usize,
) -> Result<u32, EbnfError> {
    // `*i` is at the `x` of `#x`.
    if chars.get(*i).map(|&(_, c)| c) != Some('x') {
        return err(line, column, "expected #x");
    }
    *i += 1;
    let start = *i;
    while chars.get(*i).is_some_and(|&(_, c)| c.is_ascii_hexdigit()) {
        *i += 1;
    }
    let hex: String = chars[start..*i].iter().map(|&(_, c)| c).collect();
    match u32::from_str_radix(&hex, 16) {
        Ok(v) if !hex.is_empty() && char::from_u32(v).is_some() => Ok(v),
        _ => err(line, column, "bad #xN character"),
    }
}

struct Parser<'a> {
    toks: &'a [Lexed],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|l| &l.tok)
    }

    fn at_rule_start(&self) -> bool {
        matches!(self.peek(), Some(Tok::Name(_)))
            && matches!(
                self.toks.get(self.pos + 1).map(|l| &l.tok),
                Some(Tok::Define)
            )
    }

    fn where_(&self) -> (usize, usize) {
        self.toks
            .get(self.pos)
            .or(self.toks.last())
            .map_or((1, 1), |l| (l.line, l.column))
    }

    fn fail<T>(&self, message: &str) -> Result<T, EbnfError> {
        let (l, c) = self.where_();
        err(l, c, message)
    }

    fn alt(&mut self) -> Result<Expr, EbnfError> {
        let mut alts = vec![self.seq()?];
        while self.peek() == Some(&Tok::Bar) {
            self.pos += 1;
            alts.push(self.seq()?);
        }
        Ok(if alts.len() == 1 {
            alts.pop().unwrap_or(Expr::Seq(Vec::new()))
        } else {
            Expr::Alt(alts)
        })
    }

    fn starts_term(&self) -> bool {
        !self.at_rule_start()
            && matches!(
                self.peek(),
                Some(Tok::Name(_) | Tok::Lit(_) | Tok::Class(_) | Tok::Open | Tok::Caret)
            )
    }

    fn seq(&mut self) -> Result<Expr, EbnfError> {
        let mut items = Vec::new();
        while self.starts_term() {
            items.push(self.diff()?);
        }
        if items.is_empty() {
            return self.fail("expected an expression");
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap_or(Expr::Seq(Vec::new()))
        } else {
            Expr::Seq(items)
        })
    }

    fn diff(&mut self) -> Result<Expr, EbnfError> {
        let a = self.postfix()?;
        if self.peek() == Some(&Tok::Minus) {
            self.pos += 1;
            let b = self.postfix()?;
            return Ok(Expr::Diff(Box::new(a), Box::new(b)));
        }
        Ok(a)
    }

    fn postfix(&mut self) -> Result<Expr, EbnfError> {
        let mut e = self.primary()?;
        loop {
            e = match self.peek() {
                Some(Tok::Question) => Expr::Opt(Box::new(e)),
                Some(Tok::Star) => Expr::Star(Box::new(e)),
                Some(Tok::Plus) => Expr::Plus(Box::new(e)),
                _ => return Ok(e),
            };
            self.pos += 1;
        }
    }

    fn primary(&mut self) -> Result<Expr, EbnfError> {
        let touch = self.peek() == Some(&Tok::Caret);
        if touch {
            self.pos += 1;
        }
        let tok = self.peek().cloned();
        self.pos += 1;
        match tok {
            Some(Tok::Name(name)) => Ok(Expr::Ref { name, touch }),
            Some(Tok::Lit(text)) => Ok(Expr::Lit { text, touch }),
            Some(Tok::Class(c)) if !touch => Ok(Expr::Class(c)),
            Some(Tok::Open) if !touch => {
                let e = self.alt()?;
                if self.peek() != Some(&Tok::Close) {
                    return self.fail("expected ')'");
                }
                self.pos += 1;
                Ok(e)
            }
            _ => {
                self.pos -= 1;
                self.fail(if touch {
                    "'^' must come before a literal or a name"
                } else {
                    "expected an expression"
                })
            }
        }
    }
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

/// Parses a grammar file.
pub fn parse(src: &str) -> Result<Grammar, EbnfError> {
    let all = lex(src)?;
    let mut g = Grammar::default();
    // Comments and directives are taken out first, so that rules see only expression tokens.
    let mut body: Vec<Lexed> = Vec::new();
    let mut pending_doc: Vec<(usize, String)> = Vec::new();
    let mut docs_before: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for l in all {
        match &l.tok {
            Tok::Comment(text) => pending_doc.push((l.line, text.clone())),
            Tok::Directive(d) => directive(&mut g, d, l.line, l.column)?,
            _ => {
                let starts_rule = matches!(l.tok, Tok::Name(_));
                if starts_rule && !pending_doc.is_empty() {
                    docs_before.insert(
                        body.len(),
                        pending_doc.iter().map(|(_, t)| t.clone()).collect(),
                    );
                    for (line, text) in pending_doc.drain(..) {
                        g.sections.push((line, text));
                    }
                } else if !pending_doc.is_empty() {
                    for (line, text) in pending_doc.drain(..) {
                        g.sections.push((line, text));
                    }
                }
                body.push(l);
            }
        }
    }
    for (line, text) in pending_doc {
        g.sections.push((line, text));
    }
    let mut p = Parser {
        toks: &body,
        pos: 0,
    };
    let mut seen = BTreeSet::new();
    while p.pos < body.len() {
        if !p.at_rule_start() {
            return p.fail("expected 'Name ::='");
        }
        let Tok::Name(name) = &body[p.pos].tok else {
            return p.fail("expected a rule name");
        };
        let (line, column) = (body[p.pos].line, body[p.pos].column);
        let doc = docs_before.remove(&p.pos).unwrap_or_default();
        if !seen.insert(name.clone()) {
            return err(line, column, format!("rule {name} is defined twice"));
        }
        let name = name.clone();
        p.pos += 2;
        let rhs_start = p.pos;
        let expr = p.alt()?;
        let source = match (body.get(rhs_start), body.get(p.pos - 1)) {
            (Some(a), Some(b)) => src[a.start..b.end].to_string(),
            _ => String::new(),
        };
        // Section comments that sat between this rule's tokens belong to no rule; keep them as sections only.
        g.rules.push(Rule {
            name,
            expr,
            line,
            source: normalize_space(&source),
            doc,
        });
    }
    // Comments attached to rules are rule docs, not sections.
    let doc_lines: BTreeSet<&String> = g.rules.iter().flat_map(|r| r.doc.iter()).collect();
    let sections: Vec<(usize, String)> = g
        .sections
        .iter()
        .filter(|(_, t)| !doc_lines.contains(t))
        .cloned()
        .collect();
    g.sections = sections;
    Ok(g)
}

/// Collapses runs of whitespace outside literals to one space, so rendering is stable.
fn normalize_space(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut quote: Option<char> = None;
    let mut space = false;
    for c in s.chars() {
        match quote {
            Some(q) => {
                out.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c.is_whitespace() => space = true,
            None => {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                out.push(c);
            }
        }
    }
    out
}

fn directive(g: &mut Grammar, d: &str, line: usize, column: usize) -> Result<(), EbnfError> {
    let (head, rest) = d.split_once(char::is_whitespace).unwrap_or((d, ""));
    match head {
        "start" => g.start = Some(rest.trim().to_string()),
        "skip" => g.skip.extend(words(rest)),
        "tokens" => g.tokens.extend(words(rest)),
        "keywords" => g.keyword_rule = Some(rest.trim().to_string()),
        "prefer-names" => g
            .prefer_names
            .extend(words(rest).into_iter().map(|w| w.to_ascii_uppercase())),
        "mode" => {
            let mut w = words(rest);
            if w.is_empty() {
                return err(line, column, "mode needs a name");
            }
            let name = w.remove(0);
            let mut pairs = Vec::new();
            for pair in w {
                let Some((a, b)) = pair.split_once('=') else {
                    return err(line, column, format!("mode pair {pair:?} is not A=B"));
                };
                pairs.push((a.to_string(), b.to_string()));
            }
            g.modes.insert(name, pairs);
        }
        "ll2" | "ll3" | "ll4" => {
            let Some((rule, reason)) = rest.split_once(':') else {
                return err(line, column, format!("{head} needs 'Rule: reason'"));
            };
            g.exceptions.push(Exception {
                rule: rule.trim().to_string(),
                k: usize::from(head.as_bytes()[2] - b'0'),
                reason: reason.trim().to_string(),
                line,
            });
        }
        other => return err(line, column, format!("unknown directive {other:?}")),
    }
    Ok(())
}

impl fmt::Display for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn paren(e: &Expr) -> bool {
            matches!(e, Expr::Seq(_) | Expr::Alt(_) | Expr::Diff(..))
        }
        match self {
            Expr::Seq(items) => {
                for (i, e) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" ")?;
                    }
                    if matches!(e, Expr::Alt(_)) {
                        write!(f, "({e})")?;
                    } else {
                        write!(f, "{e}")?;
                    }
                }
                Ok(())
            }
            Expr::Alt(items) => {
                for (i, e) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "{e}")?;
                }
                Ok(())
            }
            Expr::Opt(e) | Expr::Star(e) | Expr::Plus(e) => {
                let op = match self {
                    Expr::Opt(_) => '?',
                    Expr::Star(_) => '*',
                    _ => '+',
                };
                if paren(e) {
                    write!(f, "({e}){op}")
                } else {
                    write!(f, "{e}{op}")
                }
            }
            Expr::Diff(a, b) => write!(f, "{a} - {b}"),
            Expr::Lit { text, touch } => {
                let q = if text.contains('\'') { '"' } else { '\'' };
                write!(f, "{}{q}{text}{q}", if *touch { "^" } else { "" })
            }
            Expr::Ref { name, touch } => write!(f, "{}{name}", if *touch { "^" } else { "" }),
            Expr::Class(c) => {
                if !c.negated
                    && c.items.len() == 1
                    && let ClassItem::Range(a, b) = c.items[0]
                    && a == b
                {
                    return write!(f, "#x{a:X}");
                }
                f.write_str(if c.negated { "[^" } else { "[" })?;
                for item in &c.items {
                    match item {
                        ClassItem::Range(a, b) if a == b => write!(f, "#x{a:X}")?,
                        ClassItem::Range(a, b) => write!(f, "#x{a:X}-#x{b:X}")?,
                        ClassItem::Prop(p) => write!(f, "\\p{{{p}}}")?,
                    }
                }
                f.write_str("]")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rules_classes_literals_and_precedence() {
        let g = parse(
            "/*@ start S */\n/* A section */\nS ::= 'a' B? | ^'-' C* - D\nB ::= [a-z#x41] | [^\\p{ID_Start}]\nC ::= #x20\nD ::= \"it's\"",
        )
        .unwrap();
        assert_eq!(g.start.as_deref(), Some("S"));
        assert_eq!(g.rules.len(), 4);
        assert_eq!(g.rules[0].doc, vec!["A section".to_string()]);
        let Expr::Alt(alts) = &g.rules[0].expr else {
            panic!("{:?}", g.rules[0].expr)
        };
        assert_eq!(alts.len(), 2);
        assert!(matches!(&alts[1], Expr::Seq(s) if matches!(&s[1], Expr::Diff(..))));
        assert_eq!(
            g.rules[1].expr.to_string(),
            "[#x61-#x7A#x41] | [^\\p{ID_Start}]"
        );
        assert_eq!(g.rules[2].expr.to_string(), "#x20");
        assert!(is_lexical_name("CHARACTER_STRING_LITERAL"));
        assert!(!is_lexical_name("QueryExpression"));
    }

    #[test]
    fn reads_directives() {
        let g = parse(
            "/*@ skip WS */ /*@ tokens A B */ /*@ mode gql A=C */ /*@ ll2 S: needs two */ S ::= 'x'",
        )
        .unwrap();
        assert_eq!(g.skip, vec!["WS"]);
        assert_eq!(g.tokens, vec!["A", "B"]);
        assert_eq!(g.modes["gql"], vec![("A".to_string(), "C".to_string())]);
        assert_eq!(g.exceptions[0].rule, "S");
        assert_eq!(g.exceptions[0].reason, "needs two");
    }

    #[test]
    fn rejects_bad_input_with_a_position() {
        for bad in [
            "S ::= ",
            "S ::= 'a' S ::= 'b' S ::= 'c'\nS ::= 'd'",
            "S ::= ('a'",
            "S ::= 'a",
            "S ::= [z-a]",
            "S ::= #xZZ",
            "S ::= ^[a]",
            "S ::= 'a' /* open",
            "S : 'a'",
            "/*@ bogus */ S ::= 'a'",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} parsed");
        }
    }
}
