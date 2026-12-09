//! The CrossQL lexer, driven by the lexical rules of the grammar file (wiki: CrossDB-CrossQL-Reference, "Lexical
//! structure"). Test-only: it is the reference the corpus is checked with, not the engine's lexer (DB 35).
//!
//! At each position it tries every token rule of the active mode, every skip rule and every punctuation literal of
//! the syntactic grammar, and takes the **longest** match. A tie goes to the first token rule in `/*@ tokens */`
//! order, and a punctuation literal loses a tie to a rule. A match of the `/*@ keywords */` rule whose text, in
//! capitals, is a keyword of the syntactic grammar becomes that keyword. Skip matches are dropped; the token after one
//! does not **touch** the token before it.
//!
//! Lexical rules are matched by a small interpreter of the notation that returns every position a rule can end at,
//! memoised per rule and position, so recursion (nested comments) and `A - B` work. The Unicode properties
//! `ID_Start`, `ID_Continue` and `Pc` come from the pinned UCD files in `crossdb/data/unicode/18.0.0/ucd/`.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

use crate::analysis::{Analysis, Term, TermId};
use crate::ebnf::{Class, ClassItem, Expr, Grammar};

/// The Unicode version whose properties the lexer uses.
pub const UNICODE_VERSION: &str = "18.0.0";

/// Code point ranges of the properties lexical rules may name.
#[derive(Debug, Default)]
pub struct Props {
    ranges: BTreeMap<String, Vec<(u32, u32)>>,
}

impl Props {
    /// Loads `ID_Start` and `ID_Continue` from DerivedCoreProperties.txt and `Pc` from UnicodeData.txt.
    pub fn load(ucd: &Path) -> Result<Props, String> {
        let mut ranges: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
        let read = |name: &str| {
            std::fs::read_to_string(ucd.join(name))
                .map_err(|e| format!("{}: {e}", ucd.join(name).display()))
        };
        for line in read("DerivedCoreProperties.txt")?.lines() {
            let line = line.split('#').next().unwrap_or("");
            let mut f = line.split(';').map(str::trim);
            let (Some(cps), Some(prop)) = (f.next(), f.next()) else {
                continue;
            };
            if prop != "ID_Start" && prop != "ID_Continue" {
                continue;
            }
            let (lo, hi) = match cps.split_once("..") {
                Some((a, b)) => (a, b),
                None => (cps, cps),
            };
            let lo = u32::from_str_radix(lo, 16).map_err(|e| e.to_string())?;
            let hi = u32::from_str_radix(hi, 16).map_err(|e| e.to_string())?;
            ranges.entry(prop.to_string()).or_default().push((lo, hi));
        }
        for line in read("UnicodeData.txt")?.lines() {
            let f: Vec<&str> = line.split(';').collect();
            if f.len() > 2 && f[2] == "Pc" {
                let cp = u32::from_str_radix(f[0], 16).map_err(|e| e.to_string())?;
                ranges.entry("Pc".into()).or_default().push((cp, cp));
            }
        }
        for v in ranges.values_mut() {
            v.sort_unstable();
        }
        for p in ["ID_Start", "ID_Continue", "Pc"] {
            if ranges.get(p).is_none_or(Vec::is_empty) {
                return Err(format!("no code points for {p} in {}", ucd.display()));
            }
        }
        Ok(Props { ranges })
    }

    /// The pinned UCD of this workspace.
    pub fn pinned() -> &'static Props {
        static PROPS: OnceLock<Props> = OnceLock::new();
        PROPS.get_or_init(|| {
            let ucd = crate::workspace_root()
                .join("data/unicode")
                .join(UNICODE_VERSION)
                .join("ucd");
            Props::load(&ucd).unwrap_or_else(|e| panic!("Unicode properties: {e}"))
        })
    }

    pub fn has(&self, prop: &str, c: char) -> Option<bool> {
        let r = self.ranges.get(prop)?;
        let cp = c as u32;
        let i = r.partition_point(|&(lo, _)| lo <= cp);
        Some(i > 0 && r[i - 1].1 >= cp)
    }
}

/// One token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub term: TermId,
    /// The token rule that matched, or the punctuation.
    pub text: String,
    /// Positions in Unicode scalar values from the start of the input.
    pub start: usize,
    pub end: usize,
    /// 1-based line and column (in scalar values) of the start.
    pub line: usize,
    pub column: usize,
    /// No whitespace or comment between this token and the one before it.
    pub touches: bool,
}

/// A lexical error: no rule matches at a position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub start: usize,
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for LexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

/// A lexer for one grammar.
pub struct Lexer<'g> {
    g: &'g Grammar,
    a: &'g Analysis,
    props: &'g Props,
    rules: BTreeMap<&'g str, usize>,
    keywords: BTreeSet<String>,
    punctuation: Vec<Vec<char>>,
}

/// One token rule of a mode: the rule that matches, and the token it produces.
struct ModeRule<'g> {
    matcher: &'g str,
    token: &'g str,
}

impl<'g> Lexer<'g> {
    pub fn new(g: &'g Grammar, a: &'g Analysis, props: &'g Props) -> Result<Lexer<'g>, String> {
        let rules = g
            .rules
            .iter()
            .enumerate()
            .map(|(i, r)| (r.name.as_str(), i))
            .collect::<BTreeMap<_, _>>();
        for name in g.tokens.iter().chain(&g.skip).chain(&g.keyword_rule) {
            if !rules.contains_key(name.as_str()) {
                return Err(format!("lexical rule {name} is not defined"));
            }
        }
        for (mode, pairs) in &g.modes {
            for (a_, b) in pairs {
                if !g.tokens.contains(a_) || !rules.contains_key(b.as_str()) {
                    return Err(format!("mode {mode}: {a_}={b} names an unknown rule"));
                }
            }
        }
        for t in a.token_rules() {
            if !g.tokens.contains(&t) {
                return Err(format!(
                    "token {t} is used by the grammar but not listed in /*@ tokens */"
                ));
            }
        }
        let mut punctuation: Vec<Vec<char>> = a
            .punctuation()
            .iter()
            .map(|p| p.chars().collect())
            .collect();
        punctuation.sort_by_key(|p| std::cmp::Reverse(p.len()));
        Ok(Lexer {
            g,
            a,
            props,
            rules,
            keywords: a.keywords(),
            punctuation,
        })
    }

    fn mode_rules(&self, mode: Option<&str>) -> Vec<ModeRule<'g>> {
        let pairs = mode.and_then(|m| self.g.modes.get(m));
        self.g
            .tokens
            .iter()
            .map(|t| {
                let replaced = pairs
                    .and_then(|p| p.iter().find(|(a, _)| a == t))
                    .map(|(_, b)| b.as_str());
                ModeRule {
                    matcher: replaced.unwrap_or(t.as_str()),
                    token: t.as_str(),
                }
            })
            .collect()
    }

    /// Splits `input` into tokens in `mode` (`None` for the default mode), ending with the end-of-input token.
    pub fn tokenize(&self, input: &str, mode: Option<&str>) -> Result<Vec<Token>, LexError> {
        if let Some(m) = mode
            && !self.g.modes.contains_key(m)
        {
            return Err(LexError {
                start: 0,
                line: 1,
                column: 1,
                message: format!("unknown lexical mode {m}"),
            });
        }
        let chars: Vec<char> = input.chars().collect();
        let mode_rules = self.mode_rules(mode);
        let mut m = Matcher {
            lexer: self,
            input: &chars,
            memo: HashMap::new(),
        };
        let mut out = Vec::new();
        let (mut pos, mut line, mut col) = (0usize, 1usize, 1usize);
        let mut touches = false;
        let step = |from: usize, to: usize, line: &mut usize, col: &mut usize| {
            for &c in &chars[from..to] {
                if c == '\n' {
                    *line += 1;
                    *col = 1;
                } else {
                    *col += 1;
                }
            }
        };
        while pos < chars.len() {
            // (end, priority, kind): a longer match wins; then the lower priority number.
            let mut best: Option<(usize, usize, Option<&str>, bool)> = None;
            let mut consider = |end: usize, prio: usize, token: Option<&'g str>, skip: bool| {
                if end > pos && best.is_none_or(|(e, p, _, _)| end > e || (end == e && prio < p)) {
                    best = Some((end, prio, token, skip));
                }
            };
            for (i, r) in mode_rules.iter().enumerate() {
                if let Some(end) = m.longest(r.matcher, pos) {
                    consider(end, i, Some(r.token), false);
                }
            }
            for (i, s) in self.g.skip.iter().enumerate() {
                if let Some(end) = m.longest(s, pos) {
                    consider(end, mode_rules.len() + i, None, true);
                }
            }
            let mut punct: Option<usize> = None;
            for p in &self.punctuation {
                if chars[pos..].starts_with(p) {
                    punct = Some(pos + p.len());
                    break;
                }
            }
            // A punctuation literal wins only when it is strictly longer than every rule's match.
            let choice: Option<(usize, Option<&str>, bool)> = match (best, punct) {
                (Some((e, ..)), Some(pe)) if pe > e => Some((pe, None, false)),
                (Some((e, _, t, s)), _) => Some((e, t, s)),
                (None, Some(pe)) => Some((pe, None, false)),
                (None, None) => None,
            };
            let Some((end, token, skip)) = choice else {
                return Err(LexError {
                    start: pos,
                    line,
                    column: col,
                    message: format!("no token starts with {:?}", chars[pos]),
                });
            };
            if skip {
                step(pos, end, &mut line, &mut col);
                pos = end;
                touches = false;
                continue;
            }
            let text: String = chars[pos..end].iter().collect();
            let term = match token {
                None => self.a.term_id(&Term::Punct(text.clone())),
                Some(t) => {
                    let upper = text.to_ascii_uppercase();
                    if self.g.keyword_rule.as_deref() == Some(t) && self.keywords.contains(&upper) {
                        self.a.term_id(&Term::Kw(upper))
                    } else {
                        self.a.term_id(&Term::Token(t.to_string()))
                    }
                }
            };
            let Some(term) = term else {
                return Err(LexError {
                    start: pos,
                    line,
                    column: col,
                    message: format!("{text:?} is not a token of the grammar"),
                });
            };
            out.push(Token {
                term,
                text,
                start: pos,
                end,
                line,
                column: col,
                touches: touches && !out.is_empty(),
            });
            step(pos, end, &mut line, &mut col);
            pos = end;
            touches = true;
        }
        out.push(Token {
            term: self.a.eof,
            text: String::new(),
            start: pos,
            end: pos,
            line,
            column: col,
            touches: false,
        });
        Ok(out)
    }
}

struct Matcher<'l, 'g> {
    lexer: &'l Lexer<'g>,
    input: &'l [char],
    memo: HashMap<(usize, usize), Vec<usize>>,
}

impl Matcher<'_, '_> {
    fn longest(&mut self, rule: &str, pos: usize) -> Option<usize> {
        let i = *self.lexer.rules.get(rule)?;
        self.rule_ends(i, pos).last().copied()
    }

    fn rule_ends(&mut self, rule: usize, pos: usize) -> Vec<usize> {
        if let Some(v) = self.memo.get(&(rule, pos)) {
            return v.clone();
        }
        // A rule that reaches itself at the same position without consuming input matches nothing there.
        self.memo.insert((rule, pos), Vec::new());
        let expr = &self.lexer.g.rules[rule].expr;
        let ends: Vec<usize> = self.ends(expr, pos).into_iter().collect();
        self.memo.insert((rule, pos), ends.clone());
        ends
    }

    fn class(&self, c: &Class, ch: char) -> bool {
        let hit = c.items.iter().any(|item| match item {
            ClassItem::Range(lo, hi) => (*lo..=*hi).contains(&(ch as u32)),
            ClassItem::Prop(p) => self.lexer.props.has(p, ch).unwrap_or(false),
        });
        hit != c.negated
    }

    fn ends(&mut self, e: &Expr, pos: usize) -> BTreeSet<usize> {
        match e {
            Expr::Seq(items) => {
                let mut cur = BTreeSet::from([pos]);
                for item in items {
                    let mut next = BTreeSet::new();
                    for p in cur {
                        next.extend(self.ends(item, p));
                    }
                    if next.is_empty() {
                        return next;
                    }
                    cur = next;
                }
                cur
            }
            Expr::Alt(items) => {
                let mut out = BTreeSet::new();
                for item in items {
                    out.extend(self.ends(item, pos));
                }
                out
            }
            Expr::Opt(b) => {
                let mut out = self.ends(b, pos);
                out.insert(pos);
                out
            }
            Expr::Star(b) | Expr::Plus(b) => {
                let mut out = BTreeSet::new();
                if matches!(e, Expr::Star(_)) {
                    out.insert(pos);
                }
                let mut frontier: Vec<usize> = self.ends(b, pos).into_iter().collect();
                while let Some(p) = frontier.pop() {
                    if out.insert(p) {
                        frontier.extend(self.ends(b, p).into_iter().filter(|&q| q > p));
                    }
                }
                out
            }
            Expr::Diff(a, b) => {
                let ea = self.ends(a, pos);
                let eb = self.ends(b, pos);
                ea.difference(&eb).copied().collect()
            }
            Expr::Lit { text, .. } => {
                let t: Vec<char> = text.chars().collect();
                if self.input[pos..].starts_with(&t) {
                    BTreeSet::from([pos + t.len()])
                } else {
                    BTreeSet::new()
                }
            }
            Expr::Ref { name, .. } => match self.lexer.rules.get(name.as_str()) {
                Some(&i) => self.rule_ends(i, pos).into_iter().collect(),
                None => BTreeSet::new(),
            },
            Expr::Class(c) => match self.input.get(pos) {
                Some(&ch) if self.class(c, ch) => BTreeSet::from([pos + 1]),
                _ => BTreeSet::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyse;
    use crate::ebnf::parse;

    const G: &str = r#"
/*@ start Top */
/*@ tokens IDENT NUMBER STRING */
/*@ keywords IDENT */
/*@ skip WS COMMENT */
/*@ mode alt STRING=ALT_STRING */
Top ::= ('SELECT' | IDENT | NUMBER | STRING | '<' | '-' | '<=' | '|>' | '[' | ']')*
IDENT ::= [\p{ID_Start}\p{Pc}] [\p{ID_Continue}]*
NUMBER ::= [0-9]+
STRING ::= "'" ([^'] | "''")* "'"
ALT_STRING ::= "'" ([^'\] | '\' [^#xA])* "'"
WS ::= [#x20#x9#xA]+
COMMENT ::= '/*' (COMMENT | [^*/] | '*' [^/] | '/' [^*])* '*/'
"#;

    fn lex(input: &str, mode: Option<&str>) -> Result<Vec<(String, bool)>, LexError> {
        let g = parse(G).unwrap();
        let a = analyse(&g);
        let lexer = Lexer::new(&g, &a, Props::pinned()).unwrap();
        let toks = lexer.tokenize(input, mode)?;
        Ok(toks
            .iter()
            .map(|t| (a.term(t.term).to_string(), t.touches))
            .collect())
    }

    #[test]
    fn keywords_identifiers_and_touching() {
        let t = lex("select Sélect a<-1 x<=y |>", None).unwrap();
        let names: Vec<&str> = t.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "SELECT",
                "IDENT",
                "IDENT",
                "'<'",
                "'-'",
                "NUMBER",
                "IDENT",
                "'<='",
                "IDENT",
                "'|>'",
                "end of input"
            ]
        );
        // `a<-1`: the '<' and '-' touch their neighbours; `|>` follows a space.
        assert!(t[3].1 && t[4].1 && t[5].1);
        assert!(!t[9].1);
    }

    #[test]
    fn longest_match_strings_and_nested_comments() {
        let t = lex("'it''s' /* a /* nested */ comment */ 7", None).unwrap();
        assert_eq!(t[0].0, "STRING");
        assert_eq!(t[1].0, "NUMBER");
        assert!(!t[1].1);
    }

    #[test]
    fn a_mode_replaces_a_token_rule() {
        assert!(lex(r"'a\'b'", None).is_err());
        let t = lex(r"'a\'b'", Some("alt")).unwrap();
        assert_eq!(t[0].0, "STRING");
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn an_unknown_character_is_a_lexical_error_with_its_position() {
        let e = lex("select\n  #", None).unwrap_err();
        assert_eq!((e.line, e.column, e.start), (2, 3, 9));
    }

    #[test]
    fn unicode_properties_come_from_the_pinned_ucd() {
        let p = Props::pinned();
        assert_eq!(p.has("ID_Start", 'é'), Some(true));
        assert_eq!(p.has("ID_Start", '1'), Some(false));
        assert_eq!(p.has("ID_Continue", '1'), Some(true));
        assert_eq!(p.has("Pc", '_'), Some(true));
        assert_eq!(p.has("Nope", 'a'), None);
    }
}
