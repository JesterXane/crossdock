//! The SQL/JSON path parser (DB 41 decision 41: the standard's syntax only).
//!
//! The lexical rules follow PostgreSQL 17's `jsonpath_scan.l` (REL_17_STABLE; the docs' section 8.14.7): numbers by
//! ECMAScript's rules (`.1`, `1.`, `1_000`, `0x1F`, `0o17`, `0b101`; a number directly followed by a letter is an
//! error), double-quoted strings with `\b \f \n \r \t \v \xNN \uNNNN \u{N…}` escapes, `$name` and `$"name"`
//! variables, and lower-case keywords. The grammar is `jsonpath_gram.y`'s without PostgreSQL's extensions: no `.**`,
//! no string methods, no predicate as a whole path, no comments.

use std::any::Any;
use std::sync::Arc;

use super::num::BigDec;
use super::template::Template;
use crate::{PathError, Result};

/// The deepest nesting a path may have (parentheses, filters, subscripts), against stack exhaustion.
pub const MAX_DEPTH: usize = 200;

/// A parsed path: its mode and its expression.
#[derive(Clone, Debug)]
pub struct Path {
    pub strict: bool,
    pub expr: Expr,
}

#[derive(Clone, Debug)]
pub enum Expr {
    Null,
    Bool(bool),
    Num(BigDec),
    Str(String),
    /// `$`: the context item.
    Root,
    /// `@`: the item a filter tests.
    Current,
    /// `$name`.
    Var(String),
    /// `last`: the innermost array's last index.
    Last,
    Member(Box<Expr>, String),
    AnyMember(Box<Expr>),
    /// `[i, a to b, …]`.
    Index(Box<Expr>, Vec<(Expr, Option<Expr>)>),
    AnyIndex(Box<Expr>),
    Filter(Box<Expr>, Box<Pred>),
    Method(Box<Expr>, Method),
    Plus(Box<Expr>),
    Minus(Box<Expr>),
    Arith(Arith, Box<Expr>, Box<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

impl Arith {
    pub fn symbol(self) -> &'static str {
        match self {
            Arith::Add => "+",
            Arith::Sub => "-",
            Arith::Mul => "*",
            Arith::Div => "/",
            Arith::Mod => "%",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Debug)]
pub enum Pred {
    And(Box<Pred>, Box<Pred>),
    Or(Box<Pred>, Box<Pred>),
    Not(Box<Pred>),
    IsUnknown(Box<Pred>),
    Exists(Box<Expr>),
    Cmp(Cmp, Box<Expr>, Box<Expr>),
    LikeRegex(Box<Expr>, Arc<LikeRegex>),
    StartsWith(Box<Expr>, Box<Expr>),
}

/// An item method (decision 41's list).
#[derive(Clone, Debug)]
pub enum Method {
    Type,
    Size,
    Double,
    Ceiling,
    Floor,
    Abs,
    KeyValue,
    Bigint,
    Boolean,
    Integer,
    Number,
    String,
    /// `.decimal([precision [, scale]])`.
    Decimal(Option<i64>, Option<i64>),
    /// `.datetime([template])`.
    Datetime(Option<Arc<Template>>),
    Date,
    Time(Option<i64>),
    TimeTz(Option<i64>),
    Timestamp(Option<i64>),
    TimestampTz(Option<i64>),
}

impl Method {
    pub fn name(&self) -> &'static str {
        match self {
            Method::Type => "type",
            Method::Size => "size",
            Method::Double => "double",
            Method::Ceiling => "ceiling",
            Method::Floor => "floor",
            Method::Abs => "abs",
            Method::KeyValue => "keyvalue",
            Method::Bigint => "bigint",
            Method::Boolean => "boolean",
            Method::Integer => "integer",
            Method::Number => "number",
            Method::String => "string",
            Method::Decimal(..) => "decimal",
            Method::Datetime(_) => "datetime",
            Method::Date => "date",
            Method::Time(_) => "time",
            Method::TimeTz(_) => "time_tz",
            Method::Timestamp(_) => "timestamp",
            Method::TimestampTz(_) => "timestamp_tz",
        }
    }
}

/// A `like_regex` predicate's pattern and flags, as written, and the regex the parser's caller compiled from them.
/// The regex engine is the executor's, so this crate holds what it compiled as `Any` (decision 283).
#[derive(Clone)]
pub struct LikeRegex {
    pub pattern: String,
    pub flags: String,
    /// What [`parse_with`]'s compiler returned; `None` from [`parse`], which only checks the path's syntax.
    pub compiled: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for LikeRegex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LikeRegex")
            .field("pattern", &self.pattern)
            .field("flags", &self.flags)
            .field("compiled", &self.compiled.is_some())
            .finish()
    }
}

/// Compiles a `like_regex` pattern with its flags: the executor's regex engine.
pub type RegexCompiler<'a> = &'a dyn Fn(&str, &str) -> Result<Arc<dyn Any + Send + Sync>>;

/// Parses path text. A `like_regex` predicate keeps its pattern and flags uncompiled.
pub fn parse(text: &str) -> Result<Path> {
    parse_inner(text, None)
}

/// Parses path text, compiling each `like_regex` pattern with `compile`: a pattern it refuses refuses the path.
pub fn parse_with(text: &str, compile: RegexCompiler<'_>) -> Result<Path> {
    parse_inner(text, Some(compile))
}

fn parse_inner(text: &str, compile: Option<RegexCompiler<'_>>) -> Result<Path> {
    let toks = lex(text)?;
    let mut p = Parser {
        compile,
        toks,
        at: 0,
        depth: 0,
        in_filter: 0,
        in_subscript: 0,
    };
    let strict = if p.word("strict") {
        true
    } else {
        p.word("lax");
        false
    };
    if p.peek() == &Tok::End {
        return Err(err("the path is empty"));
    }
    let expr = p.expr()?;
    if p.peek() != &Tok::End {
        return Err(p.unexpected());
    }
    Ok(Path { strict, expr })
}

fn err(msg: impl Into<String>) -> PathError {
    PathError::json_path_invalid(format!("invalid SQL/JSON path: {}", msg.into()))
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    /// An unquoted word: a keyword or a member name.
    Word(String),
    Str(String),
    Num(BigDec),
    /// `$name` or `$"name"`.
    Var(String),
    /// Punctuation: `$ @ . [ ] ( ) , ? * + - / % == != <> < <= > >= && || ! **` and the lone characters
    /// PostgreSQL scans but its grammar refuses (`{ } # : & | =`).
    P(&'static str),
    End,
}

const SPECIAL: &str = "?%$.[]{}()|&!=<>@#,*:-+/";

/// PostgreSQL's `other`: anything that is not special, blank, a backslash or a double quote.
fn is_other(c: char) -> bool {
    !SPECIAL.contains(c) && !is_blank(c) && c != '\\' && c != '"'
}

fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

fn lex(text: &str) -> Result<Vec<Tok>> {
    let cs: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < cs.len() {
        let c = cs[i];
        if is_blank(c) {
            i += 1;
            continue;
        }
        let two: String = cs[i..(i + 2).min(cs.len())].iter().collect();
        if let Some(p) = ["&&", "||", "**", "<=", "==", "<>", "!=", ">="]
            .into_iter()
            .find(|p| *p == two)
        {
            out.push(Tok::P(p));
            i += 2;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && cs.get(i + 1).is_some_and(char::is_ascii_digit)) {
            let (n, len) = number(&cs[i..])?;
            out.push(Tok::Num(n));
            i += len;
            continue;
        }
        if c == '"' {
            let (s, len) = quoted(&cs[i + 1..])?;
            out.push(Tok::Str(s));
            i += 1 + len;
            continue;
        }
        if c == '$' {
            if cs.get(i + 1) == Some(&'"') {
                let (s, len) = quoted(&cs[i + 2..])?;
                out.push(Tok::Var(s));
                i += 2 + len;
                continue;
            }
            if cs.get(i + 1).is_some_and(|&c| is_other(c) || c == '\\') {
                let (s, len) = word(&cs[i + 1..])?;
                out.push(Tok::Var(s));
                i += 1 + len;
                continue;
            }
            out.push(Tok::P("$"));
            i += 1;
            continue;
        }
        if let Some(k) = SPECIAL.find(c) {
            out.push(Tok::P(&SPECIAL[k..k + c.len_utf8()]));
            i += 1;
            continue;
        }
        let (s, len) = word(&cs[i..])?;
        out.push(Tok::Word(s));
        i += len;
    }
    out.push(Tok::End);
    Ok(out)
}

/// An ECMAScript numeric literal at the start of `cs`, and its length.
fn number(cs: &[char]) -> Result<(BigDec, usize)> {
    let junk = || err("trailing junk after numeric literal");
    let digits = |cs: &[char], i: &mut usize, ok: fn(char) -> bool| -> Result<String> {
        // Digits with single underscores between them.
        let mut s = String::new();
        while *i < cs.len() && ok(cs[*i]) {
            s.push(cs[*i]);
            *i += 1;
            if *i + 1 < cs.len() && cs[*i] == '_' && ok(cs[*i + 1]) {
                *i += 1;
            }
        }
        Ok(s)
    };
    let mut i = 0;
    // Non-decimal integers: 0x, 0o, 0b, with no underscore right after the prefix.
    if cs[0] == '0' && cs.len() > 2 && matches!(cs[1], 'x' | 'X' | 'o' | 'O' | 'b' | 'B') {
        let radix = match cs[1] {
            'x' | 'X' => 16,
            'o' | 'O' => 8,
            _ => 2,
        };
        if cs[2].is_digit(radix) {
            i = 2;
            let ok: fn(char) -> bool = match radix {
                16 => |c| c.is_ascii_hexdigit(),
                8 => |c| ('0'..='7').contains(&c),
                _ => |c| c == '0' || c == '1',
            };
            let ds = digits(cs, &mut i, ok)?;
            if cs.get(i).is_some_and(|&c| is_other(c)) {
                return Err(junk());
            }
            // value = Σ d × radix^k, exactly.
            let mut v = BigDec::zero();
            let r = BigDec::from_i64(i64::from(radix));
            for d in ds.chars() {
                v = v
                    .mul(&r)?
                    .add(&BigDec::from_i64(i64::from(d.to_digit(radix).unwrap_or(0))))?;
            }
            return Ok((v, i));
        }
    }
    let mut int = String::new();
    if cs[0] != '.' {
        if cs[0] == '0' {
            int.push('0');
            i = 1;
        } else {
            int = digits(cs, &mut i, |c| c.is_ascii_digit())?;
        }
    }
    let mut frac = String::new();
    if cs.get(i) == Some(&'.') {
        i += 1;
        frac = digits(cs, &mut i, |c| c.is_ascii_digit())?;
        if int.is_empty() && frac.is_empty() {
            return Err(junk());
        }
    }
    let mut exp = String::new();
    if matches!(cs.get(i), Some('e' | 'E')) {
        let mut j = i + 1;
        let mut sign = String::new();
        if matches!(cs.get(j), Some('+' | '-')) {
            sign.push(cs[j]);
            j += 1;
        }
        if !cs.get(j).is_some_and(char::is_ascii_digit) {
            return Err(err("invalid numeric literal"));
        }
        let ds = digits(cs, &mut j, |c| c.is_ascii_digit())?;
        exp = format!("e{sign}{ds}");
        i = j;
    }
    if cs.get(i).is_some_and(|&c| is_other(c)) {
        return Err(junk());
    }
    let text = format!(
        "{}.{}{}",
        if int.is_empty() { "0" } else { &int },
        frac,
        exp
    );
    let text = text.replace(".e", ".0e");
    let v =
        BigDec::parse(text.trim_end_matches('.')).ok_or_else(|| err("invalid numeric literal"))?;
    Ok((v, i))
}

/// One escape sequence after a backslash at `cs[0]`: the characters it stands for and its length.
fn escape(cs: &[char], out: &mut String) -> Result<usize> {
    let hex = |s: &[char]| -> Option<u32> {
        if s.is_empty() {
            return None;
        }
        let t: String = s.iter().collect();
        u32::from_str_radix(&t, 16).ok()
    };
    let push = |out: &mut String, cp: u32| -> Result<()> {
        if cp == 0 {
            return Err(err("\\u0000 cannot be converted to text"));
        }
        out.push(char::from_u32(cp).ok_or_else(|| err("invalid Unicode escape value"))?);
        Ok(())
    };
    let Some(&c) = cs.get(1) else {
        return Err(err("unexpected end after backslash"));
    };
    Ok(match c {
        'b' => {
            out.push('\x08');
            2
        }
        'f' => {
            out.push('\x0c');
            2
        }
        'n' => {
            out.push('\n');
            2
        }
        'r' => {
            out.push('\r');
            2
        }
        't' => {
            out.push('\t');
            2
        }
        'v' => {
            out.push('\x0b');
            2
        }
        'x' => {
            let v = (cs.len() >= 4 && cs[2].is_ascii_hexdigit() && cs[3].is_ascii_hexdigit())
                .then(|| hex(&cs[2..4]))
                .flatten()
                .ok_or_else(|| err("invalid hexadecimal character sequence"))?;
            push(out, v)?;
            4
        }
        'u' => {
            let (cp, len) = unicode(cs)?;
            if (0xD800..0xDC00).contains(&cp) {
                // A high surrogate needs a low one right after it.
                if cs.get(len) == Some(&'\\') && cs.get(len + 1) == Some(&'u') {
                    let (lo, len2) = unicode(&cs[len..])?;
                    if (0xDC00..0xE000).contains(&lo) {
                        push(out, 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00))?;
                        return Ok(len + len2);
                    }
                }
                return Err(err(
                    "Unicode high surrogate must not follow a high surrogate",
                ));
            }
            if (0xDC00..0xE000).contains(&cp) {
                return Err(err("Unicode low surrogate must follow a high surrogate"));
            }
            push(out, cp)?;
            len
        }
        c => {
            out.push(c);
            2
        }
    })
}

/// `\uNNNN` or `\u{N…}` at `cs[0]`: the code point and the length.
fn unicode(cs: &[char]) -> Result<(u32, usize)> {
    let bad = || err("invalid Unicode escape sequence");
    if cs.get(2) == Some(&'{') {
        let end = cs[3..].iter().position(|&c| c == '}').ok_or_else(bad)? + 3;
        let ds = &cs[3..end];
        if ds.is_empty() || ds.len() > 6 || !ds.iter().all(char::is_ascii_hexdigit) {
            return Err(bad());
        }
        let v = u32::from_str_radix(&ds.iter().collect::<String>(), 16).map_err(|_| bad())?;
        return Ok((v, end + 1));
    }
    if cs.len() < 6 || !cs[2..6].iter().all(char::is_ascii_hexdigit) {
        return Err(bad());
    }
    let v = u32::from_str_radix(&cs[2..6].iter().collect::<String>(), 16).map_err(|_| bad())?;
    Ok((v, 6))
}

/// A double-quoted string's body (after the opening quote): its value and length including the closing quote.
fn quoted(cs: &[char]) -> Result<(String, usize)> {
    let mut s = String::new();
    let mut i = 0;
    loop {
        match cs.get(i) {
            None => return Err(err("unterminated quoted string")),
            Some('"') => return Ok((s, i + 1)),
            Some('\\') => i += escape(&cs[i..], &mut s)?,
            Some(&c) => {
                s.push(c);
                i += 1;
            }
        }
    }
}

/// An unquoted word (with escapes, as PostgreSQL's scanner allows) and its length.
fn word(cs: &[char]) -> Result<(String, usize)> {
    let mut s = String::new();
    let mut i = 0;
    while let Some(&c) = cs.get(i) {
        if c == '\\' {
            i += escape(&cs[i..], &mut s)?;
        } else if is_other(c) {
            s.push(c);
            i += 1;
        } else {
            break;
        }
    }
    Ok((s, i))
}

struct Parser<'c> {
    compile: Option<RegexCompiler<'c>>,
    toks: Vec<Tok>,
    at: usize,
    depth: usize,
    in_filter: usize,
    in_subscript: usize,
}

const METHODS: &[&str] = &[
    "type",
    "size",
    "double",
    "ceiling",
    "floor",
    "abs",
    "keyvalue",
    "bigint",
    "boolean",
    "integer",
    "number",
    "string",
    "decimal",
    "datetime",
    "date",
    "time",
    "time_tz",
    "timestamp",
    "timestamp_tz",
];

impl Parser<'_> {
    fn peek(&self) -> &Tok {
        &self.toks[self.at]
    }

    fn peek2(&self) -> &Tok {
        &self.toks[(self.at + 1).min(self.toks.len() - 1)]
    }

    fn bump(&mut self) -> Tok {
        let t = self.toks[self.at].clone();
        if self.at + 1 < self.toks.len() {
            self.at += 1;
        }
        t
    }

    fn is_punct(&self, p: &str) -> bool {
        matches!(self.peek(), Tok::P(q) if *q == p)
    }

    fn word(&mut self, w: &str) -> bool {
        if matches!(self.peek(), Tok::Word(x) if x == w) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, p: &str) -> Result<()> {
        if self.is_punct(p) {
            self.bump();
            Ok(())
        } else {
            Err(self.unexpected())
        }
    }

    fn unexpected(&self) -> PathError {
        match self.peek() {
            Tok::End => err("syntax error at end of path"),
            Tok::Word(w) => err(format!("syntax error at or near \"{w}\"")),
            Tok::Str(s) => err(format!("syntax error at or near the string \"{s}\"")),
            Tok::Num(n) => err(format!("syntax error at or near {}", n.to_plain())),
            Tok::Var(v) => err(format!("syntax error at or near \"${v}\"")),
            Tok::P(p) => err(format!("syntax error at or near \"{p}\"")),
        }
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(err(format!(
                "the path nests deeper than {MAX_DEPTH} levels"
            )));
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    // expr := additive
    fn expr(&mut self) -> Result<Expr> {
        self.enter()?;
        let r = self.additive();
        self.leave();
        r
    }

    fn additive(&mut self) -> Result<Expr> {
        let mut l = self.multiplicative()?;
        loop {
            let op = if self.is_punct("+") {
                Arith::Add
            } else if self.is_punct("-") {
                Arith::Sub
            } else {
                return Ok(l);
            };
            self.bump();
            let r = self.multiplicative()?;
            l = Expr::Arith(op, Box::new(l), Box::new(r));
        }
    }

    fn multiplicative(&mut self) -> Result<Expr> {
        let mut l = self.unary()?;
        loop {
            let op = if self.is_punct("*") {
                Arith::Mul
            } else if self.is_punct("/") {
                Arith::Div
            } else if self.is_punct("%") {
                Arith::Mod
            } else {
                return Ok(l);
            };
            self.bump();
            let r = self.unary()?;
            l = Expr::Arith(op, Box::new(l), Box::new(r));
        }
    }

    fn unary(&mut self) -> Result<Expr> {
        if self.is_punct("+") || self.is_punct("-") {
            let minus = self.is_punct("-");
            self.bump();
            self.enter()?;
            let e = self.unary();
            self.leave();
            let e = Box::new(e?);
            return Ok(if minus { Expr::Minus(e) } else { Expr::Plus(e) });
        }
        self.accessor_expr()
    }

    fn accessor_expr(&mut self) -> Result<Expr> {
        let mut e = self.primary()?;
        loop {
            if self.is_punct(".") {
                self.bump();
                e = self.dot(e)?;
            } else if self.is_punct("[") {
                self.bump();
                e = self.subscript(e)?;
            } else if self.is_punct("?") {
                self.bump();
                self.expect("(")?;
                self.enter()?;
                self.in_filter += 1;
                let p = self.pred();
                self.in_filter -= 1;
                self.leave();
                let p = p?;
                self.expect(")")?;
                e = Expr::Filter(Box::new(e), Box::new(p));
            } else {
                return Ok(e);
            }
        }
    }

    fn primary(&mut self) -> Result<Expr> {
        Ok(match self.bump() {
            Tok::Num(n) => Expr::Num(n),
            Tok::Str(s) => Expr::Str(s),
            Tok::Var(v) => Expr::Var(v),
            Tok::Word(w) if w == "null" => Expr::Null,
            Tok::Word(w) if w == "true" => Expr::Bool(true),
            Tok::Word(w) if w == "false" => Expr::Bool(false),
            Tok::Word(w) if w == "last" => {
                if self.in_subscript == 0 {
                    return Err(err("LAST is allowed only in array subscripts"));
                }
                Expr::Last
            }
            Tok::P("$") => Expr::Root,
            Tok::P("@") => {
                if self.in_filter == 0 {
                    return Err(err("@ is not allowed in root expressions"));
                }
                Expr::Current
            }
            Tok::P("(") => {
                let e = self.expr()?;
                self.expect(")")?;
                e
            }
            _ => {
                self.at -= 1;
                return Err(self.unexpected());
            }
        })
    }

    fn dot(&mut self, base: Expr) -> Result<Expr> {
        let b = Box::new(base);
        match self.bump() {
            Tok::P("*") => Ok(Expr::AnyMember(b)),
            Tok::P("**") => Err(err(
                "the .** accessor is a PostgreSQL extension that CrossQL doesn't support",
            )),
            Tok::Str(s) => Ok(Expr::Member(b, s)),
            Tok::Word(w) => {
                if !self.is_punct("(") {
                    return Ok(Expr::Member(b, w));
                }
                if !METHODS.contains(&w.as_str()) {
                    return Err(err(format!("unknown item method .{w}()")));
                }
                self.bump();
                let m = self.method(&w)?;
                self.expect(")")?;
                Ok(Expr::Method(b, m))
            }
            _ => {
                self.at -= 1;
                Err(self.unexpected())
            }
        }
    }

    /// A method's arguments, after `(`.
    fn method(&mut self, name: &str) -> Result<Method> {
        let int = |p: &mut Parser, signed: bool| -> Result<Option<i64>> {
            let neg = if signed && (p.is_punct("-") || p.is_punct("+")) {
                matches!(p.bump(), Tok::P("-"))
            } else {
                false
            };
            match p.peek().clone() {
                Tok::Num(n) if n.is_integer() => {
                    p.bump();
                    let v = n.to_i64().ok_or_else(|| {
                        err(format!(
                            "the argument of .{name}() is out of range for type integer"
                        ))
                    })?;
                    if v > i64::from(i32::MAX) {
                        return Err(err(format!(
                            "the argument of .{name}() is out of range for type integer"
                        )));
                    }
                    Ok(Some(if neg { -v } else { v }))
                }
                _ if neg => Err(p.unexpected()),
                _ => Ok(None),
            }
        };
        Ok(match name {
            "decimal" => {
                let p = int(self, true)?;
                let s = if p.is_some() && self.is_punct(",") {
                    self.bump();
                    Some(int(self, true)?.ok_or_else(|| self.unexpected())?)
                } else {
                    None
                };
                Method::Decimal(p, s)
            }
            "datetime" => match self.peek().clone() {
                Tok::Str(t) => {
                    self.bump();
                    Method::Datetime(Some(Arc::new(Template::parse(&t)?)))
                }
                _ => Method::Datetime(None),
            },
            "time" => Method::Time(int(self, false)?),
            "time_tz" => Method::TimeTz(int(self, false)?),
            "timestamp" => Method::Timestamp(int(self, false)?),
            "timestamp_tz" => Method::TimestampTz(int(self, false)?),
            "type" => Method::Type,
            "size" => Method::Size,
            "double" => Method::Double,
            "ceiling" => Method::Ceiling,
            "floor" => Method::Floor,
            "abs" => Method::Abs,
            "keyvalue" => Method::KeyValue,
            "bigint" => Method::Bigint,
            "boolean" => Method::Boolean,
            "integer" => Method::Integer,
            "number" => Method::Number,
            "string" => Method::String,
            _ => Method::Date,
        })
    }

    /// `[*]` or `[i, a to b, …]`, after `[`.
    fn subscript(&mut self, base: Expr) -> Result<Expr> {
        if self.is_punct("*") && matches!(self.peek2(), Tok::P("]")) {
            self.bump();
            self.bump();
            return Ok(Expr::AnyIndex(Box::new(base)));
        }
        self.in_subscript += 1;
        let r = self.subscripts();
        self.in_subscript -= 1;
        let subs = r?;
        Ok(Expr::Index(Box::new(base), subs))
    }

    fn subscripts(&mut self) -> Result<Vec<(Expr, Option<Expr>)>> {
        let mut subs = Vec::new();
        loop {
            let a = self.expr()?;
            let b = if self.word("to") {
                Some(self.expr()?)
            } else {
                None
            };
            subs.push((a, b));
            if self.is_punct(",") {
                self.bump();
                continue;
            }
            self.expect("]")?;
            return Ok(subs);
        }
    }

    // pred := and ('||' and)*
    fn pred(&mut self) -> Result<Pred> {
        let mut l = self.pred_and()?;
        while self.is_punct("||") {
            self.bump();
            let r = self.pred_and()?;
            l = Pred::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn pred_and(&mut self) -> Result<Pred> {
        let mut l = self.pred_unary()?;
        while self.is_punct("&&") {
            self.bump();
            let r = self.pred_unary()?;
            l = Pred::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn pred_unary(&mut self) -> Result<Pred> {
        if self.is_punct("!") {
            // `!` applies only to a delimited predicate: `( … )` or `exists ( … )`.
            self.bump();
            self.enter()?;
            let p = if matches!(self.peek(), Tok::Word(w) if w == "exists") {
                self.exists()
            } else {
                self.expect("(")
                    .and_then(|()| self.pred())
                    .and_then(|p| self.expect(")").map(|()| p))
            };
            self.leave();
            return Ok(Pred::Not(Box::new(p?)));
        }
        self.pred_primary()
    }

    fn exists(&mut self) -> Result<Pred> {
        self.bump();
        self.expect("(")?;
        let e = self.expr()?;
        self.expect(")")?;
        Ok(Pred::Exists(Box::new(e)))
    }

    fn pred_primary(&mut self) -> Result<Pred> {
        if matches!(self.peek(), Tok::Word(w) if w == "exists") && self.peek2() == &Tok::P("(") {
            return self.exists();
        }
        if self.is_punct("(") {
            // `( predicate )` or an expression that starts with `(`: try the predicate first.
            let save = self.at;
            self.bump();
            self.enter()?;
            let tried = self.pred().and_then(|p| self.expect(")").map(|()| p));
            self.leave();
            if let Ok(p) = tried {
                if self.word("is") {
                    if !self.word("unknown") {
                        return Err(self.unexpected());
                    }
                    return Ok(Pred::IsUnknown(Box::new(p)));
                }
                if !self.continues_expr() {
                    return Ok(p);
                }
            }
            self.at = save;
        }
        let l = self.expr()?;
        let cmp = match self.peek() {
            Tok::P("==") => Some(Cmp::Eq),
            Tok::P("!=") | Tok::P("<>") => Some(Cmp::Ne),
            Tok::P("<") => Some(Cmp::Lt),
            Tok::P("<=") => Some(Cmp::Le),
            Tok::P(">") => Some(Cmp::Gt),
            Tok::P(">=") => Some(Cmp::Ge),
            _ => None,
        };
        if let Some(c) = cmp {
            self.bump();
            let r = self.expr()?;
            return Ok(Pred::Cmp(c, Box::new(l), Box::new(r)));
        }
        if self.word("starts") {
            if !self.word("with") {
                return Err(self.unexpected());
            }
            let r = match self.bump() {
                Tok::Str(s) => Expr::Str(s),
                Tok::Var(v) => Expr::Var(v),
                _ => {
                    self.at -= 1;
                    return Err(self.unexpected());
                }
            };
            return Ok(Pred::StartsWith(Box::new(l), Box::new(r)));
        }
        if self.word("like_regex") {
            let Tok::Str(pattern) = self.bump() else {
                self.at -= 1;
                return Err(self.unexpected());
            };
            let flags = if self.word("flag") {
                let Tok::Str(f) = self.bump() else {
                    self.at -= 1;
                    return Err(self.unexpected());
                };
                f
            } else {
                String::new()
            };
            let compiled = match self.compile {
                Some(c) => Some(c(&pattern, &flags)?),
                None => None,
            };
            return Ok(Pred::LikeRegex(
                Box::new(l),
                Arc::new(LikeRegex {
                    pattern,
                    flags,
                    compiled,
                }),
            ));
        }
        Err(self.unexpected())
    }

    /// Whether the next token continues an expression after a parenthesized one (so `(…)` was an operand).
    fn continues_expr(&self) -> bool {
        match self.peek() {
            Tok::P(p) => matches!(
                *p,
                "." | "["
                    | "?"
                    | "+"
                    | "-"
                    | "*"
                    | "/"
                    | "%"
                    | "=="
                    | "!="
                    | "<>"
                    | "<"
                    | "<="
                    | ">"
                    | ">="
            ),
            Tok::Word(w) => w == "starts" || w == "like_regex",
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Path {
        parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn bad(s: &str) -> String {
        let e = parse(s).expect_err(s);
        assert_eq!(e.code, "CQ-JSON-0003", "{s}");
        e.message
    }

    #[test]
    fn accepts_the_standard() {
        assert!(!ok("$").strict);
        assert!(ok("strict $.a").strict);
        assert!(!ok("lax $.a").strict);
        ok("$.track.segments[*].location");
        ok("$.\"start time\"");
        ok("$.a[0, 2 to last, last - 1]");
        ok("$.* ? (@ > 1 && @ < 5 || !(@ == 3))");
        ok("$[*] ? ((@ > 0) is unknown)");
        ok("$ ? (exists(@.a ? (@[*] > 2)))");
        ok("$[*] ? (@ like_regex \"^ab.*c\" flag \"i\")");
        ok("$[*] ? (@ starts with \"John\")");
        ok("$[*] ? (@ starts with $x)");
        ok("$.a.size() + 3 * -$.b % 2");
        ok("($.a + 1).type()");
        ok("$[*] ? ((@ + 1) * 2 > 3)");
        ok("$.decimal(6, 2)");
        ok("$.decimal(6, -2)");
        ok("$.datetime(\"HH24:MI\")");
        ok("$.timestamp_tz(2)");
        ok("$.type");
        ok("$.datetime");
        ok("$var.a");
        ok("$\"my var\"");
        ok("$.a ? (@ == null || @ == true || @ == false)");
        let Expr::Num(n) = ok("1_000.5e1").expr else {
            panic!()
        };
        assert_eq!(n, BigDec::parse("10005").unwrap());
        let Expr::Num(n) = ok("0x1F").expr else {
            panic!()
        };
        assert_eq!(n, BigDec::from_i64(31));
        let Expr::Num(n) = ok(".5").expr else {
            panic!()
        };
        assert_eq!(n, BigDec::parse("0.5").unwrap());
        let Expr::Str(s) = ok("\"a\\u00e9\\u{1F600}\\x41\\n\\\"\"").expr else {
            panic!()
        };
        assert_eq!(s, "a\u{e9}\u{1F600}A\n\"");
        let Expr::Str(s) = ok("\"\\uD83D\\uDE00\"").expr else {
            panic!()
        };
        assert_eq!(s, "\u{1F600}");
    }

    #[test]
    fn refuses_extensions_and_bad_text() {
        bad("");
        bad("strict");
        bad("$.**");
        bad("$.a.lower()");
        bad("$.a.unknownmethod()");
        bad("$.a > 1");
        bad("@.a");
        bad("last");
        bad("$.a ? (last > 1)");
        bad("1.type()");
        bad("01");
        bad("1a");
        bad("0x");
        bad("$.a[1");
        bad("\"abc");
        bad("\"\\u00\"");
        bad("\"\\u0000\"");
        bad("\"\\uDE00\"");
        bad("$.datetime(\"HH24xMI\")");
        bad("$ /* comment */");
        bad("STRICT $");
        let deep = format!("{}1{}", "(".repeat(300), ")".repeat(300));
        assert!(bad(&deep).contains("deeper"));
    }
}
