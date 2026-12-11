//! A cursor over one line (or a bracketed part of one), with located errors.

use super::ReadError;

/// Brackets and quotes nest at most this deep inside one line, so a hostile line can't use unbounded stack.
const MAX_DEPTH: usize = 512;

#[derive(Clone, Copy)]
pub(crate) struct Cursor<'a> {
    pub s: &'a str,
    pub at: usize,
    pub line: usize,
    /// The column (from 1, in scalar values) of `s`'s first character.
    pub col0: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(s: &'a str, line: usize, col0: usize) -> Cursor<'a> {
        Cursor {
            s,
            at: 0,
            line,
            col0,
        }
    }

    pub fn col(&self) -> usize {
        self.col0 + self.s[..self.at].chars().count()
    }

    pub fn err<T>(&self, m: impl Into<String>) -> Result<T, ReadError> {
        Err(self.error(m))
    }

    pub fn error(&self, m: impl Into<String>) -> ReadError {
        ReadError {
            line: self.line,
            col: self.col(),
            message: m.into(),
        }
    }

    pub fn rest(&self) -> &'a str {
        &self.s[self.at..]
    }

    pub fn at_end(&self) -> bool {
        self.at >= self.s.len()
    }

    pub fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    pub fn eat(&mut self, t: &str) -> bool {
        if self.rest().starts_with(t) {
            self.at += t.len();
            true
        } else {
            false
        }
    }

    pub fn expect(&mut self, t: &str) -> Result<(), ReadError> {
        if self.eat(t) {
            Ok(())
        } else {
            self.err(format!("expected `{t}`"))
        }
    }

    pub fn end(&self) -> Result<(), ReadError> {
        if self.at_end() {
            Ok(())
        } else {
            self.err("unexpected text")
        }
    }

    /// A word: a letter or `_`, then letters, digits, `_`, `-` and `.`.
    pub fn word(&mut self) -> Result<&'a str, ReadError> {
        let r = self.rest();
        let mut end = 0;
        for (i, c) in r.char_indices() {
            let ok = if i == 0 {
                c.is_ascii_alphabetic() || c == '_'
            } else {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
            };
            if !ok {
                break;
            }
            end = i + c.len_utf8();
        }
        if end == 0 {
            return self.err("expected a word");
        }
        self.at += end;
        Ok(&r[..end])
    }

    /// A decimal number with no sign and no leading zero (except `0` itself).
    pub fn number(&mut self) -> Result<u64, ReadError> {
        let r = self.rest();
        let end = r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len());
        if end == 0 || (end > 1 && r.starts_with('0')) {
            return self.err("expected a number");
        }
        let n = r[..end]
            .parse::<u64>()
            .map_err(|_| self.error("number out of range"))?;
        self.at += end;
        Ok(n)
    }

    /// `#<n>`.
    pub fn col_num(&mut self) -> Result<u64, ReadError> {
        self.expect("#")?;
        self.number()
    }

    /// `%<n>`.
    pub fn node_num(&mut self) -> Result<u64, ReadError> {
        self.expect("%")?;
        self.number()
    }

    /// A string in `q` quotes, with the quote doubled inside.
    pub fn quoted(&mut self, q: char) -> Result<String, ReadError> {
        if self.peek() != Some(q) {
            return self.err(format!("expected a {q}-quoted string"));
        }
        self.at += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return self.err("unterminated string");
            };
            self.at += c.len_utf8();
            if c == q {
                if self.peek() == Some(q) {
                    self.at += 1;
                    out.push(q);
                } else {
                    return Ok(out);
                }
            } else {
                out.push(c);
            }
        }
    }

    pub fn squoted(&mut self) -> Result<String, ReadError> {
        self.quoted('\'')
    }

    pub fn dquoted(&mut self) -> Result<String, ReadError> {
        self.quoted('"')
    }

    /// An identifier: plain lowercase, or double-quoted.
    pub fn ident(&mut self) -> Result<String, ReadError> {
        if self.peek() == Some('"') {
            let s = self.dquoted()?;
            return Ok(s);
        }
        let r = self.rest();
        let end = r
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
            .unwrap_or(r.len());
        if end == 0 || r.starts_with(|c: char| c.is_ascii_digit()) {
            return self.err("expected an identifier");
        }
        self.at += end;
        Ok(r[..end].to_owned())
    }

    /// The text up to the first of `stops` at bracket depth 0 and outside quotes, not consumed.
    pub fn raw_until(&mut self, stops: &[char]) -> Result<Cursor<'a>, ReadError> {
        let start = *self;
        let mut depth = 0usize;
        let mut quote: Option<char> = None;
        let r = self.rest();
        let mut chars = r.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if let Some(q) = quote {
                if c == q {
                    if chars.peek().map(|x| x.1) == Some(q) {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
                continue;
            }
            if depth == 0 && stops.contains(&c) {
                self.at += i;
                return Ok(start.slice(start.at, self.at));
            }
            match c {
                '\'' | '"' => quote = Some(c),
                '(' | '[' | '{' => {
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return self.err("brackets nest too deep");
                    }
                }
                ')' | ']' | '}' => {
                    if depth == 0 {
                        self.at += i;
                        return self.err("unbalanced bracket");
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        if quote.is_some() {
            return self.err("unterminated string");
        }
        if depth != 0 {
            return self.err("unbalanced bracket");
        }
        self.at = self.s.len();
        Ok(start.slice(start.at, self.at))
    }

    /// `(` content `)`: returns a cursor over the content and moves past the `)`.
    pub fn group(&mut self) -> Result<Cursor<'a>, ReadError> {
        self.expect("(")?;
        let inner = self.raw_until(&[')'])?;
        self.expect(")")?;
        Ok(inner)
    }

    /// A sub-cursor over `s[from..to]`.
    pub fn slice(&self, from: usize, to: usize) -> Cursor<'a> {
        Cursor {
            s: &self.s[from..to],
            at: 0,
            line: self.line,
            col0: self.col0 + self.s[..from].chars().count(),
        }
    }

    /// Items separated by `, ` up to the end, each read by `item`. An empty cursor is an empty list.
    pub fn list<T>(
        &mut self,
        mut item: impl FnMut(&mut Cursor<'a>) -> Result<T, ReadError>,
    ) -> Result<Vec<T>, ReadError> {
        let mut out = Vec::new();
        if self.at_end() {
            return Ok(out);
        }
        loop {
            let mut part = self.raw_until(&[','])?;
            out.push(item(&mut part)?);
            part.end()?;
            if self.at_end() {
                return Ok(out);
            }
            self.expect(", ")?;
        }
    }
}
