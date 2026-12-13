//! The CrossQL lexer (wiki: CrossDB-CrossQL-Reference, "Lexical structure").
//!
//! It implements the lexical rules of `grammar/crossql-1.ebnf` by hand, with the same choice the grammar's reference
//! lexer makes (`crossdb-crossql-corpus`'s `lex.rs`): at each position the **longest** match wins, a tie goes to the
//! first rule in `/*@ tokens */` order, and punctuation wins only when it is strictly longer. Whitespace and
//! comments are skipped; the token after one does not **touch** the token before it.
//!
//! Unlike the reference, the lexer does not stop at the first error: text that no rule matches becomes a
//! [`Tok::Error`] token and lexing goes on, so the parser can report later errors too.

use crossdb_unicode::ident::{is_id_continue, is_id_start, is_pc};

use crate::keywords::Kw;
use crate::span::Span;
use crate::token::{LexErrorKind, P, Tok, Token};

/// Lexes `text`. The tokens end with one [`Tok::Eof`].
pub fn lex_script(text: &str) -> Vec<Token> {
    let mut cur = Cursor::new(text);
    let mut out = Vec::new();
    loop {
        let t = cur.next();
        out.push(t);
        if t.kind == Tok::Eof {
            return out;
        }
    }
}

/// `WHITESPACE`.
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

    fn token(&mut self, kind: Tok, start: usize, end: usize, touches: bool) -> Token {
        self.pos = end;
        self.started = true;
        Token {
            kind,
            span: Span::new(start as u32, end as u32),
            touches,
        }
    }

    /// Skips whitespace and comments; whether anything was skipped.
    fn skip(&mut self) -> bool {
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
            if rest.starts_with(b"--") {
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
                && let Some(e) = self.block_comment(p)
            {
                self.pos = e;
                continue;
            }
            return self.pos > start;
        }
    }

    /// The end of the block comment at `p`, or `None` if it never closes (then `/` and `*` are punctuation).
    fn block_comment(&self, p: usize) -> Option<usize> {
        let mut i = p + 2;
        let mut depth = 1usize;
        while i < self.b.len() {
            if self.b[i..].starts_with(b"*/") {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return Some(i);
                }
            } else if self.b[i..].starts_with(b"/*") {
                depth += 1;
                i += 2;
            } else {
                i += 1;
            }
        }
        None
    }

    /// The next token, or [`Tok::Eof`] (again and again) at the end.
    fn next(&mut self) -> Token {
        let skipped = self.skip();
        let touches = self.started && !skipped;
        let p = self.pos;
        let Some(c) = self.char_at(p) else {
            return self.token(Tok::Eof, p, p, touches);
        };
        // Prefixed strings and identifiers: U&'..', U&"..", X'..'.
        let prefixed = match c {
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
            return self.token(k, p, e, touches);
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
            return self.token(kind, p, e, touches);
        }
        let scan = match c {
            '\'' => Some((Tok::String, self.string(p))),
            '"' => Some((Tok::Delimited, self.delimited(p))),
            '0'..='9' | '.' => self
                .sql_number(p)
                .map(|(e, approx)| (if approx { Tok::Approx } else { Tok::Exact }, Scan::Ok(e))),
            '$' => self.parameter(p).map(|e| (Tok::Param, Scan::Ok(e))),
            _ => None,
        };
        match scan {
            Some((k, Scan::Ok(e))) => return self.token(k, p, e, touches),
            Some((_, Scan::Err(kind, e))) => {
                return self.token(Tok::Error(kind), p, e, touches);
            }
            None => {}
        }
        for punct in P::ALL {
            if self.b[p..].starts_with(punct.text().as_bytes()) {
                return self.token(Tok::Punct(punct), p, p + punct.text().len(), touches);
            }
        }
        let e = p + c.len_utf8();
        self.token(Tok::Error(LexErrorKind::NoToken), p, e, touches)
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

    fn string(&self, q: usize) -> Scan {
        match self.sql_string(q) {
            Some(e) => Scan::Ok(e),
            None => Scan::Err(LexErrorKind::UnterminatedString, self.b.len()),
        }
    }

    fn delimited(&self, q: usize) -> Scan {
        match self.sql_delimited_scan(q) {
            Ok(e) => Scan::Ok(e),
            Err(true) => Scan::Err(LexErrorKind::UnterminatedIdentifier, self.b.len()),
            Err(false) => Scan::Err(LexErrorKind::NoToken, q + 1),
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

    /// `PARAMETER`: its end, or `None` (then `$` is punctuation).
    fn parameter(&self, p: usize) -> Option<usize> {
        let i = p + 1;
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

    fn kinds(src: &str) -> Vec<(Tok, &str)> {
        lex_script(src)
            .into_iter()
            .filter(|t| t.kind != Tok::Eof)
            .map(|t| (t.kind, t.span.text(src)))
            .collect()
    }

    #[test]
    fn keywords_names_and_case() {
        let k = kinds("select Orders FROM \"From\" _x Ünïcode");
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
        let k = kinds(r"'a''b' 'C:\t' N'x' U&'d\0061' UESCAPE '\' X'0F a' X'zz' U&x");
        assert_eq!(k[0], (Tok::String, "'a''b'"));
        assert_eq!(k[1], (Tok::String, r"'C:\t'"));
        // There are no national strings: the identifier N, then a string.
        assert_eq!(k[2], (Tok::Ident, "N"));
        assert_eq!(k[3], (Tok::String, "'x'"));
        assert_eq!(k[4], (Tok::UnicodeString, r"U&'d\0061' UESCAPE '\'"));
        assert_eq!(k[5], (Tok::BinaryString, "X'0F a'"));
        // Not hex: the identifier X, then a string.
        assert_eq!(k[6], (Tok::Ident, "X"));
        assert_eq!(k[7], (Tok::String, "'zz'"));
        assert_eq!(k[8], (Tok::Ident, "U"));
        assert_eq!(k[9], (Tok::Error(LexErrorKind::NoToken), "&"));
    }

    #[test]
    fn numbers() {
        let k = kinds("12 12.5 .5 1. 1.5E3 1e 1.2.3 1_000");
        assert_eq!(
            k,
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
                (Tok::Exact, "1"),
                (Tok::Ident, "_000"),
            ]
        );
    }

    #[test]
    fn comments_nest() {
        assert_eq!(kinds("1 /* a /* b */ c */ 2").len(), 2);
        assert_eq!(kinds("1 -- x\n2").len(), 2);
        // `//` is not a comment.
        assert_eq!(kinds("1 // x").len(), 4);
        // An unclosed block comment is `/` and `*`, as the grammar says.
        let u = kinds("1 /* x");
        assert_eq!(u[1], (Tok::Punct(P::Slash), "/"));
        assert_eq!(u[2], (Tok::Punct(P::Star), "*"));
    }

    #[test]
    fn touching_tokens() {
        let t = lex_script("(a)->(b) - >");
        let touches: Vec<bool> = t.iter().map(|t| t.touches).collect();
        assert_eq!(
            touches,
            vec![
                false, true, true, true, true, true, true, true, false, false, true
            ]
        );
        assert_eq!(t[3].kind, Tok::Punct(P::Minus));
        assert_eq!(t[8].kind, Tok::Punct(P::Minus));
    }

    #[test]
    fn punctuation_takes_the_longest() {
        let k: Vec<Tok> = kinds("|> || | <> <= < != :: a<-1")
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
        let k = kinds("$name $1 $ $$x");
        assert_eq!(k[0], (Tok::Param, "$name"));
        assert_eq!(k[1], (Tok::Param, "$1"));
        assert_eq!(k[2], (Tok::Punct(P::Dollar), "$"));
        assert_eq!(k[3], (Tok::Punct(P::Dollar), "$"));
        assert_eq!(k[4], (Tok::Param, "$x"));
    }

    #[test]
    fn errors_go_on_lexing() {
        let k = kinds("VALUES (1 # 2)");
        assert_eq!(k[3], (Tok::Error(LexErrorKind::NoToken), "#"));
        assert_eq!(k[4], (Tok::Exact, "2"));
        let k = kinds("VALUES ('abc");
        assert_eq!(k[2], (Tok::Error(LexErrorKind::UnterminatedString), "'abc"));
        let k = kinds("VALUES (\"abc");
        assert_eq!(
            k[2],
            (Tok::Error(LexErrorKind::UnterminatedIdentifier), "\"abc")
        );
        // Backticks, `!` and `~` are not tokens.
        for c in ["`a`", "!", "~"] {
            assert_eq!(kinds(c)[0].0, Tok::Error(LexErrorKind::NoToken), "{c}");
        }
        // A backslash is an ordinary character, so the string ends at the second quote.
        assert_eq!(kinds(r"'a\'b'")[0], (Tok::String, r"'a\'"));
    }
}
