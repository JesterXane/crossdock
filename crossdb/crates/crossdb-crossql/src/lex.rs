//! The CrossQL lexer (wiki: CrossDB-CrossQL-Reference, "Lexical structure" and "Dialects").
//!
//! It implements the lexical rules of `grammar/crossql-1.ebnf` by hand, with the same choice the grammar's reference
//! lexer makes (`crossdb-crossql-corpus`'s `lex.rs`): at each position the **longest** match wins, a tie goes to the
//! first rule in `/*@ tokens */` order, and punctuation wins only when it is strictly longer. Whitespace and
//! comments are skipped; the token after one does not **touch** the token before it.
//!
//! Unlike the reference, the lexer does not stop at the first error: text that no rule matches becomes a
//! [`Tok::Error`] token and lexing goes on, so the parser can report later errors too.
//!
//! A script is lexed statement by statement in its dialect ([`lex_script`]): a `DIALECT GQL` or `DIALECT CROSSQL n`
//! header switches the rest of its statement; `SET SESSION DIALECT ...` switches the session from the next statement
//! on; `;` ends a statement. Only GQL has lexical rules of its own (the grammar's `gql` mode).

use crossdb_unicode::ident::{is_id_continue, is_id_start, is_pc};

use crate::keywords::Kw;
use crate::span::Span;
use crate::token::{LexErrorKind, P, Tok, Token};

/// The dialect a statement is read in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Dialect {
    #[default]
    CrossQl1,
    Gql,
    /// T-SQL (DB 50). Until then a T-SQL statement lexes with the CrossQL rules and the binder rejects it.
    Tsql,
}

impl Dialect {
    pub fn name(self) -> &'static str {
        match self {
            Dialect::CrossQl1 => "CROSSQL 1",
            Dialect::Gql => "GQL",
            Dialect::Tsql => "TSQL",
        }
    }

    fn gql_rules(self) -> bool {
        self == Dialect::Gql
    }
}

/// Lexes `text` as a script whose session dialect is `session`. The tokens end with one [`Tok::Eof`].
pub fn lex_script(text: &str, session: Dialect) -> Vec<Token> {
    let mut cur = Cursor::new(text);
    let mut session = session;
    let mut pending: Option<Dialect> = None;
    let mut current = session;
    let mut head: Vec<Tok> = Vec::with_capacity(4);
    let mut out = Vec::new();
    loop {
        let t = cur.next(current.gql_rules());
        out.push(t);
        match t.kind {
            Tok::Eof => return out,
            Tok::Punct(P::Semi) => {
                if let Some(d) = pending.take() {
                    session = d;
                }
                current = session;
                head.clear();
                continue;
            }
            k => {
                if head.len() < 4 {
                    head.push(k);
                }
            }
        }
        match head.as_slice() {
            [Tok::Kw(Kw::Dialect), name] => {
                if let Some(d) = named(*name) {
                    current = d;
                }
            }
            [
                Tok::Kw(Kw::Set),
                Tok::Kw(Kw::Session),
                Tok::Kw(Kw::Dialect),
                name,
            ] => pending = named(*name),
            _ => {}
        }
    }
}

fn named(t: Tok) -> Option<Dialect> {
    match t {
        Tok::Kw(Kw::Gql) => Some(Dialect::Gql),
        Tok::Kw(Kw::Crossql) => Some(Dialect::CrossQl1),
        Tok::Kw(Kw::Tsql) => Some(Dialect::Tsql),
        _ => None,
    }
}

/// Lexes `text` in one mode, with no dialect switching (`gql`: the GQL rules).
pub fn lex_all(text: &str, gql: bool) -> Vec<Token> {
    let mut cur = Cursor::new(text);
    let mut out = Vec::new();
    loop {
        let t = cur.next(gql);
        out.push(t);
        if t.kind == Tok::Eof {
            return out;
        }
    }
}

/// `WHITESPACE`: the same characters in both modes.
pub fn is_whitespace(c: char) -> bool {
    matches!(c as u32,
        0x20 | 0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x1C..=0x1F | 0xA0 | 0x1680 | 0x180E | 0x2000..=0x200A
        | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000)
}

fn ident_start(c: char) -> bool {
    is_id_start(c) || is_pc(c)
}

fn is_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

/// A position in the text, lexing one token at a time.
struct Cursor<'s> {
    s: &'s str,
    b: &'s [u8],
    pos: usize,
    started: bool,
}

/// A match of one rule: where it ends, or the error it is.
enum Scan {
    Ok(usize),
    Err(LexErrorKind, usize),
}

impl<'s> Cursor<'s> {
    fn new(s: &'s str) -> Cursor<'s> {
        Cursor {
            s,
            b: s.as_bytes(),
            pos: 0,
            started: false,
        }
    }

    fn char_at(&self, i: usize) -> Option<char> {
        self.s.get(i..).and_then(|r| r.chars().next())
    }

    fn byte(&self, i: usize) -> Option<u8> {
        self.b.get(i).copied()
    }

    fn token(&mut self, kind: Tok, start: usize, end: usize, touches: bool, gql: bool) -> Token {
        self.pos = end;
        self.started = true;
        Token {
            kind,
            span: Span::new(start as u32, end as u32),
            touches,
            gql,
        }
    }

    /// Skips whitespace and comments; whether anything was skipped.
    fn skip(&mut self, gql: bool) -> bool {
        let start = self.pos;
        loop {
            let p = self.pos;
            if let Some(c) = self.char_at(p)
                && is_whitespace(c)
            {
                let mut e = p;
                while let Some(c) = self.char_at(e) {
                    if !is_whitespace(c) {
                        break;
                    }
                    e += c.len_utf8();
                }
                self.pos = e;
                continue;
            }
            let rest = &self.b[p..];
            if rest.starts_with(b"--") || (gql && rest.starts_with(b"//")) {
                let mut e = p + 2;
                while let Some(b) = self.byte(e) {
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                    e += 1;
                }
                self.pos = e;
                continue;
            }
            if rest.starts_with(b"/*")
                && let Some(e) = self.block_comment(p, gql)
            {
                self.pos = e;
                continue;
            }
            return self.pos > start;
        }
    }

    /// The end of the block comment at `p`, or `None` if it never closes (then `/` and `*` are punctuation).
    fn block_comment(&self, p: usize, gql: bool) -> Option<usize> {
        let mut i = p + 2;
        let mut depth = 1usize;
        while i < self.b.len() {
            if self.b[i..].starts_with(b"*/") {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return Some(i);
                }
            } else if !gql && self.b[i..].starts_with(b"/*") {
                depth += 1;
                i += 2;
            } else {
                i += 1;
            }
        }
        None
    }

    /// The next token, or [`Tok::Eof`] (again and again) at the end.
    fn next(&mut self, gql: bool) -> Token {
        let skipped = self.skip(gql);
        let touches = self.started && !skipped;
        let p = self.pos;
        let Some(c) = self.char_at(p) else {
            return self.token(Tok::Eof, p, p, touches, gql);
        };
        // Prefixed strings and identifiers: N'..', U&'..', U&"..", X'..', and GQL's @'..', @"..", @`..`.
        let prefixed = match c {
            'N' | 'n' if self.byte(p + 1) == Some(b'\'') => {
                self.sql_string(p + 1).map(|e| (Tok::NationalString, e))
            }
            'U' | 'u' if self.byte(p + 1) == Some(b'&') => match self.byte(p + 2) {
                Some(b'\'') => self
                    .sql_string(p + 2)
                    .map(|e| (Tok::UnicodeString, self.uescape(e))),
                Some(b'"') => self
                    .sql_delimited(p + 2)
                    .map(|e| (Tok::UnicodeDelimited, self.uescape(e))),
                _ => None,
            },
            'X' | 'x' if self.byte(p + 1) == Some(b'\'') => {
                self.binary_string(p + 1).map(|e| (Tok::BinaryString, e))
            }
            _ => None,
        };
        if let Some((k, e)) = prefixed {
            return self.token(k, p, e, touches, gql);
        }
        if ident_start(c) {
            let mut e = p + c.len_utf8();
            while let Some(c) = self.char_at(e) {
                if !is_id_continue(c) {
                    break;
                }
                e += c.len_utf8();
            }
            let kind = Kw::lookup(&self.s[p..e]).map_or(Tok::Ident, Tok::Kw);
            return self.token(kind, p, e, touches, gql);
        }
        let scan = match c {
            '\'' => Some((Tok::String, self.string(p, gql))),
            '"' => Some((Tok::Delimited, self.delimited(p, gql))),
            '`' if gql => Some((Tok::Delimited, self.gql_delimited(p, b'`'))),
            '@' if gql => match self.byte(p + 1) {
                Some(b'\'') => Some((Tok::String, self.gql_raw(p + 1, b'\'', false))),
                Some(q @ (b'"' | b'`')) => Some((Tok::Delimited, self.gql_raw(p + 1, q, true))),
                _ => None,
            },
            '0'..='9' | '.' => {
                let n = if gql {
                    self.gql_number(p)
                } else {
                    self.sql_number(p)
                };
                n.map(|(e, approx)| (if approx { Tok::Approx } else { Tok::Exact }, Scan::Ok(e)))
            }
            '$' => self.parameter(p, gql).map(|e| (Tok::Param, Scan::Ok(e))),
            _ => None,
        };
        match scan {
            Some((k, Scan::Ok(e))) => return self.token(k, p, e, touches, gql),
            Some((_, Scan::Err(kind, e))) => {
                return self.token(Tok::Error(kind), p, e, touches, gql);
            }
            None => {}
        }
        for punct in P::ALL {
            if self.b[p..].starts_with(punct.text().as_bytes()) {
                return self.token(Tok::Punct(punct), p, p + punct.text().len(), touches, gql);
            }
        }
        let e = p + c.len_utf8();
        self.token(Tok::Error(LexErrorKind::NoToken), p, e, touches, gql)
    }

    /// `'...'` with `''` for a quote, starting at the quote `q`: its end, or `None` if it never closes.
    fn sql_string(&self, q: usize) -> Option<usize> {
        let mut i = q + 1;
        while i < self.b.len() {
            if self.b[i] == b'\'' {
                if self.byte(i + 1) == Some(b'\'') {
                    i += 2;
                    continue;
                }
                return Some(i + 1);
            }
            i += 1;
        }
        None
    }

    /// `"..."` with `""` for a quote and at least one character: its end, `Err(true)` if it never closes,
    /// `Err(false)` if it is empty.
    fn sql_delimited_scan(&self, q: usize) -> Result<usize, bool> {
        let mut i = q + 1;
        while i < self.b.len() {
            if self.b[i] == b'"' {
                if self.byte(i + 1) == Some(b'"') {
                    i += 2;
                    continue;
                }
                return if i == q + 1 { Err(false) } else { Ok(i + 1) };
            }
            i += 1;
        }
        Err(true)
    }

    fn sql_delimited(&self, q: usize) -> Option<usize> {
        self.sql_delimited_scan(q).ok()
    }

    /// `UESCAPE 'c'` after a Unicode string or identifier, with whitespace before and between: part of the token.
    fn uescape(&self, e: usize) -> usize {
        let ws = |i: &mut usize| {
            while matches!(
                self.byte(*i),
                Some(b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r')
            ) {
                *i += 1;
            }
        };
        let mut i = e;
        ws(&mut i);
        if !self
            .b
            .get(i..i + 7)
            .is_some_and(|w| w.eq_ignore_ascii_case(b"UESCAPE"))
        {
            return e;
        }
        i += 7;
        ws(&mut i);
        if self.byte(i) != Some(b'\'') {
            return e;
        }
        match self.char_at(i + 1) {
            Some(c) if c != '\'' && self.byte(i + 1 + c.len_utf8()) == Some(b'\'') => {
                i + 2 + c.len_utf8()
            }
            _ => e,
        }
    }

    /// `X'...'`: hex digits and spaces.
    fn binary_string(&self, q: usize) -> Option<usize> {
        let mut i = q + 1;
        while let Some(b) = self.byte(i) {
            match b {
                b'\'' => return Some(i + 1),
                b' ' => {}
                b if is_hex(b) => {}
                _ => return None,
            }
            i += 1;
        }
        None
    }

    fn string(&self, q: usize, gql: bool) -> Scan {
        if !gql {
            return match self.sql_string(q) {
                Some(e) => Scan::Ok(e),
                None => Scan::Err(LexErrorKind::UnterminatedString, self.b.len()),
            };
        }
        self.gql_quoted(q, b'\'', LexErrorKind::UnterminatedString, true)
    }

    fn delimited(&self, q: usize, gql: bool) -> Scan {
        if gql {
            return self.gql_delimited(q, b'"');
        }
        match self.sql_delimited_scan(q) {
            Ok(e) => Scan::Ok(e),
            Err(true) => Scan::Err(LexErrorKind::UnterminatedIdentifier, self.b.len()),
            Err(false) => Scan::Err(LexErrorKind::NoToken, q + 1),
        }
    }

    fn gql_delimited(&self, q: usize, quote: u8) -> Scan {
        self.gql_quoted(q, quote, LexErrorKind::UnterminatedIdentifier, false)
    }

    /// GQL's quoted forms: backslash escapes, a doubled quote for a quote, no line breaks. `may_be_empty` for strings.
    fn gql_quoted(
        &self,
        q: usize,
        quote: u8,
        unterminated: LexErrorKind,
        may_be_empty: bool,
    ) -> Scan {
        let mut i = q + 1;
        loop {
            match self.byte(i) {
                None | Some(b'\n' | b'\r') => return Scan::Err(unterminated, i),
                Some(b'\\') => match self.gql_escape(i) {
                    Some(e) => i = e,
                    None => return Scan::Err(LexErrorKind::NoToken, q + 1),
                },
                Some(b) if b == quote => {
                    if self.byte(i + 1) == Some(quote) {
                        i += 2;
                        continue;
                    }
                    if i == q + 1 && !may_be_empty {
                        return Scan::Err(LexErrorKind::NoToken, q + 1);
                    }
                    return Scan::Ok(i + 1);
                }
                Some(_) => i += self.char_at(i).map_or(1, char::len_utf8),
            }
        }
    }

    /// `GQL_ESCAPE` at the backslash `i`: its end.
    fn gql_escape(&self, i: usize) -> Option<usize> {
        match self.byte(i + 1)? {
            b'\\' | b'\'' | b'"' | b'`' | b't' | b'b' | b'n' | b'r' | b'f' => Some(i + 2),
            b'u' => (i + 2..i + 6)
                .all(|j| self.byte(j).is_some_and(is_hex))
                .then_some(i + 6),
            b'U' => (i + 2..i + 8)
                .all(|j| self.byte(j).is_some_and(is_hex))
                .then_some(i + 8),
            _ => None,
        }
    }

    /// GQL's `@'...'`, `@"..."` and `` @`...` ``: no escapes, a doubled quote for a quote, no line breaks.
    fn gql_raw(&self, q: usize, quote: u8, ident: bool) -> Scan {
        let unterminated = if ident {
            LexErrorKind::UnterminatedIdentifier
        } else {
            LexErrorKind::UnterminatedString
        };
        let mut i = q + 1;
        loop {
            match self.byte(i) {
                None | Some(b'\n' | b'\r') => return Scan::Err(unterminated, i),
                Some(b) if b == quote => {
                    if self.byte(i + 1) == Some(quote) {
                        i += 2;
                        continue;
                    }
                    if ident && i == q + 1 {
                        return Scan::Err(LexErrorKind::NoToken, q);
                    }
                    return Scan::Ok(i + 1);
                }
                Some(_) => i += self.char_at(i).map_or(1, char::len_utf8),
            }
        }
    }

    fn digits(&self, mut i: usize) -> usize {
        while self.byte(i).is_some_and(|b| b.is_ascii_digit()) {
            i += 1;
        }
        i
    }

    /// `EXACT_NUMBER` or `APPROXIMATE_NUMBER`: the end, and whether it is approximate.
    fn sql_number(&self, p: usize) -> Option<(usize, bool)> {
        let mut e = self.digits(p);
        if e == p {
            // `.` DIGITS
            let d = self.digits(p + 1);
            if self.byte(p) != Some(b'.') || d == p + 1 {
                return None;
            }
            e = d;
        } else if self.byte(e) == Some(b'.') {
            e = self.digits(e + 1);
        }
        if matches!(self.byte(e), Some(b'e' | b'E')) {
            let mut x = e + 1;
            if matches!(self.byte(x), Some(b'+' | b'-')) {
                x += 1;
            }
            let d = self.digits(x);
            if d > x {
                return Some((d, true));
            }
        }
        Some((e, false))
    }

    /// `GQL_DIGITS`: a digit, then digits with single underscores between.
    fn gql_digits(&self, p: usize) -> Option<usize> {
        if !self.byte(p)?.is_ascii_digit() {
            return None;
        }
        let mut e = p + 1;
        loop {
            match self.byte(e) {
                Some(b) if b.is_ascii_digit() => e += 1,
                Some(b'_') if self.byte(e + 1).is_some_and(|b| b.is_ascii_digit()) => e += 2,
                _ => return Some(e),
            }
        }
    }

    /// GQL's numbers: the longest of the exact and approximate forms, exact on a tie.
    fn gql_number(&self, p: usize) -> Option<(usize, bool)> {
        // GQL_COMMON
        let common = match self.gql_digits(p) {
            Some(e) => {
                if self.byte(e) == Some(b'.') {
                    self.gql_digits(e + 1).unwrap_or(e + 1)
                } else {
                    e
                }
            }
            None if self.byte(p) == Some(b'.') => self.gql_digits(p + 1)?,
            None => return None,
        };
        let exp = if matches!(self.byte(common), Some(b'e' | b'E')) {
            let mut x = common + 1;
            if matches!(self.byte(x), Some(b'+' | b'-')) {
                x += 1;
            }
            self.gql_digits(x)
        } else {
            None
        };
        let is = |i: usize, set: &[u8]| self.byte(i).is_some_and(|b| set.contains(&b));
        let mut best = (common, false);
        let mut take = |e: usize, approx: bool| {
            if e > best.0 {
                best = (e, approx);
            }
        };
        // GQL_EXACT_NUMBER: COMMON EXP? [Mm]
        let base = exp.unwrap_or(common);
        if is(base, b"Mm") {
            take(base + 1, false);
        }
        // Hexadecimal, octal and binary integers.
        if self.byte(p) == Some(b'0') {
            let digit: Option<fn(u8) -> bool> = match self.byte(p + 1) {
                Some(b'x') => Some(|b: u8| b.is_ascii_hexdigit()),
                Some(b'o') => Some(|b: u8| (b'0'..=b'7').contains(&b)),
                Some(b'b') => Some(|b: u8| b == b'0' || b == b'1'),
                _ => None,
            };
            if let Some(ok) = digit {
                let mut e = p + 2;
                loop {
                    match self.byte(e) {
                        Some(b) if ok(b) => e += 1,
                        Some(b'_') if self.byte(e + 1).is_some_and(ok) => e += 2,
                        _ => break,
                    }
                }
                if e > p + 2 {
                    take(e, false);
                }
            }
        }
        // GQL_APPROXIMATE_NUMBER: COMMON EXP [FfDd]? | COMMON [FfDd]
        if let Some(x) = exp {
            take(if is(x, b"FfDd") { x + 1 } else { x }, true);
        }
        if is(common, b"FfDd") {
            take(common + 1, true);
        }
        Some(best)
    }

    /// `PARAMETER` (or GQL's): its end, or `None` (then `$` is punctuation).
    fn parameter(&self, p: usize, gql: bool) -> Option<usize> {
        let mut i = p + 1;
        if gql {
            if self.byte(i) == Some(b'$') {
                i += 1;
            }
            if matches!(self.byte(i), Some(b'"' | b'`')) {
                let q = self.byte(i)?;
                return match self.gql_delimited(i, q) {
                    Scan::Ok(e) => Some(e),
                    _ => None,
                };
            }
            let mut e = i;
            while let Some(c) = self.char_at(e) {
                if !is_id_continue(c) {
                    break;
                }
                e += c.len_utf8();
            }
            return (e > i).then_some(e);
        }
        match self.char_at(i) {
            Some(c) if ident_start(c) => {
                let mut e = i + c.len_utf8();
                while let Some(c) = self.char_at(e) {
                    if !is_id_continue(c) {
                        break;
                    }
                    e += c.len_utf8();
                }
                Some(e)
            }
            Some('0'..='9') => Some(self.digits(i)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str, gql: bool) -> Vec<(Tok, &str)> {
        lex_all(src, gql)
            .into_iter()
            .filter(|t| t.kind != Tok::Eof)
            .map(|t| (t.kind, t.span.text(src)))
            .collect()
    }

    #[test]
    fn keywords_names_and_case() {
        let k = kinds("select Orders FROM \"From\" _x Ünïcode", false);
        assert_eq!(
            k,
            vec![
                (Tok::Kw(Kw::Select), "select"),
                (Tok::Ident, "Orders"),
                (Tok::Kw(Kw::From), "FROM"),
                (Tok::Delimited, "\"From\""),
                (Tok::Ident, "_x"),
                (Tok::Ident, "Ünïcode"),
            ]
        );
    }

    #[test]
    fn strings_and_prefixed_forms() {
        let k = kinds(
            r"'a''b' 'C:\t' N'x' U&'d\0061' UESCAPE '\' X'0F a' X'zz' U&x",
            false,
        );
        assert_eq!(k[0], (Tok::String, "'a''b'"));
        assert_eq!(k[1], (Tok::String, r"'C:\t'"));
        assert_eq!(k[2], (Tok::NationalString, "N'x'"));
        assert_eq!(k[3], (Tok::UnicodeString, r"U&'d\0061' UESCAPE '\'"));
        assert_eq!(k[4], (Tok::BinaryString, "X'0F a'"));
        // Not hex: the identifier X, then a string.
        assert_eq!(k[5], (Tok::Ident, "X"));
        assert_eq!(k[6], (Tok::String, "'zz'"));
        assert_eq!(k[7], (Tok::Ident, "U"));
        assert_eq!(k[8], (Tok::Punct(P::Amp), "&"));
    }

    #[test]
    fn numbers() {
        let k = kinds("12 12.5 .5 1. 1.5E3 1e 1.2.3", false);
        let t: Vec<_> = k.iter().map(|(k, s)| (*k, *s)).collect();
        assert_eq!(
            t,
            vec![
                (Tok::Exact, "12"),
                (Tok::Exact, "12.5"),
                (Tok::Exact, ".5"),
                (Tok::Exact, "1."),
                (Tok::Approx, "1.5E3"),
                (Tok::Exact, "1"),
                (Tok::Ident, "e"),
                (Tok::Exact, "1.2"),
                (Tok::Exact, ".3"),
            ]
        );
        let g = kinds("1_000 0x1F 0b1_0 1.5e3f 2M 3d 1e5 1_", true);
        let t: Vec<_> = g.iter().map(|(k, s)| (*k, *s)).collect();
        assert_eq!(
            t,
            vec![
                (Tok::Exact, "1_000"),
                (Tok::Exact, "0x1F"),
                (Tok::Exact, "0b1_0"),
                (Tok::Approx, "1.5e3f"),
                (Tok::Exact, "2M"),
                (Tok::Approx, "3d"),
                (Tok::Approx, "1e5"),
                (Tok::Exact, "1"),
                (Tok::Ident, "_"),
            ]
        );
    }

    #[test]
    fn comments_nest_in_sql_only() {
        assert_eq!(kinds("1 /* a /* b */ c */ 2", false).len(), 2);
        // In GQL the first */ closes the comment.
        let g = kinds("1 /* a /* b */ c */ 2", true);
        assert_eq!(g[1], (Tok::Ident, "c"));
        assert_eq!(kinds("1 // x", true).len(), 1);
        assert_eq!(kinds("1 // x", false).len(), 4);
        // An unclosed block comment is `/` and `*`, as the grammar says.
        let u = kinds("1 /* x", false);
        assert_eq!(u[1], (Tok::Punct(P::Slash), "/"));
        assert_eq!(u[2], (Tok::Punct(P::Star), "*"));
    }

    #[test]
    fn touching_tokens_for_arrows() {
        let t = lex_all("(a)-[e]->(b) - >", false);
        let touches: Vec<bool> = t.iter().map(|t| t.touches).collect();
        assert_eq!(
            touches,
            vec![
                false, true, true, true, true, true, true, true, true, true, true, true, false,
                false, true
            ]
        );
        assert_eq!(t[3].kind, Tok::Punct(P::Minus));
        assert_eq!(t[12].kind, Tok::Punct(P::Minus));
    }

    #[test]
    fn punctuation_takes_the_longest() {
        let k: Vec<Tok> = kinds("|> || | <> <= < != :: a<-1", false)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(
            k,
            vec![
                Tok::Punct(P::PipeGt),
                Tok::Punct(P::PipePipe),
                Tok::Punct(P::Pipe),
                Tok::Punct(P::LtGt),
                Tok::Punct(P::LtEq),
                Tok::Punct(P::Lt),
                Tok::Punct(P::BangEq),
                Tok::Punct(P::ColonColon),
                Tok::Ident,
                Tok::Punct(P::Lt),
                Tok::Punct(P::Minus),
                Tok::Exact,
            ]
        );
    }

    #[test]
    fn parameters() {
        let k = kinds("$name $1 $ $$x", false);
        assert_eq!(k[0], (Tok::Param, "$name"));
        assert_eq!(k[1], (Tok::Param, "$1"));
        assert_eq!(k[2], (Tok::Punct(P::Dollar), "$"));
        let g = kinds("$$x $`a b` $1x", true);
        assert_eq!(g[0], (Tok::Param, "$$x"));
        assert_eq!(g[1], (Tok::Param, "$`a b`"));
        assert_eq!(g[2], (Tok::Param, "$1x"));
    }

    #[test]
    fn errors_go_on_lexing() {
        let src = "SELECT 1 # 2";
        let k = kinds(src, false);
        assert_eq!(k[2], (Tok::Error(LexErrorKind::NoToken), "#"));
        assert_eq!(k[3], (Tok::Exact, "2"));
        let k = kinds("SELECT 'abc", false);
        assert_eq!(k[1], (Tok::Error(LexErrorKind::UnterminatedString), "'abc"));
        let k = kinds("SELECT \"abc", false);
        assert_eq!(
            k[1],
            (Tok::Error(LexErrorKind::UnterminatedIdentifier), "\"abc")
        );
        // Backticks quote only in GQL.
        assert_eq!(
            kinds("`a`", false)[0],
            (Tok::Error(LexErrorKind::NoToken), "`")
        );
        assert_eq!(kinds("`a`", true)[0], (Tok::Delimited, "`a`"));
        // GQL strings end at a line break.
        let k = kinds("'ab\ncd'", true);
        assert_eq!(k[0], (Tok::Error(LexErrorKind::UnterminatedString), "'ab"));
    }

    #[test]
    fn gql_strings_have_escapes() {
        let k = kinds(r"'a\'b' @'C:\temp' @`x`", true);
        assert_eq!(k[0], (Tok::String, r"'a\'b'"));
        assert_eq!(k[1], (Tok::String, r"@'C:\temp'"));
        assert_eq!(k[2], (Tok::Delimited, "@`x`"));
        // In SQL the backslash is ordinary and the string ends at the second quote.
        let s = kinds(r"'a\'b'", false);
        assert_eq!(s[0], (Tok::String, r"'a\'"));
    }

    #[test]
    fn dialect_headers_and_session_switches() {
        let src = r"DIALECT GQL SELECT 'a\'b'; SET SESSION DIALECT GQL; SELECT 'c\'d'; DIALECT CROSSQL 1 SELECT 'e\'";
        let t = lex_script(src, Dialect::CrossQl1);
        let strings: Vec<&str> = t
            .iter()
            .filter(|t| t.kind == Tok::String)
            .map(|t| t.span.text(src))
            .collect();
        assert_eq!(strings, vec![r"'a\'b'", r"'c\'d'", r"'e\'"]);
    }
}
