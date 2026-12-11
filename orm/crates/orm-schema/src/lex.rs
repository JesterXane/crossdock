//! The lexer: the wiki page ORM-Schema-Format, "Lexical rules".

use crate::{Error, Pos, code};

/// Largest file, in bytes.
pub const MAX_FILE: usize = 1 << 20;
/// Longest identifier, in bytes.
pub const MAX_IDENT: usize = 63;
/// Longest string literal, in bytes, between the quotes and before unescaping.
pub const MAX_STRING: usize = 4096;
/// Longest query text, in bytes, between the backticks.
pub const MAX_QUERY: usize = 65_536;
/// Most digits in a decimal literal.
pub const MAX_DECIMAL_DIGITS: usize = 38;

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// A lower-case word: an identifier, a reserved word or a contextual keyword.
    Word(String),
    Int(i64),
    /// A decimal literal, as written (an optional `-`, digits, `.`, digits).
    Dec(String),
    Str(String),
    /// Query text between backticks, byte for byte.
    Query(String),
    /// One `///` line: its text after `///` and one optional space.
    Doc(String),
    /// One `//` line: its text after `//`.
    Comment(String),
    LBrace,
    RBrace,
    LParen,
    RParen,
    Comma,
    Dot,
    Arrow,
    /// `->>`, a multi-valued dependency's arrow.
    DoubleArrow,
    Question,
    Equals,
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
}

/// Checks the size, encoding and line endings, then splits the source into tokens.
pub fn lex(src: &[u8]) -> Result<Vec<Token>, Error> {
    if src.len() > MAX_FILE {
        return Err(Error::new(
            code::TOO_LARGE,
            Pos::new(1, 1),
            format!("the file is {} bytes; the limit is 1 MiB", src.len()),
        ));
    }
    if src.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(Error::new(
            code::ENCODING,
            Pos::new(1, 1),
            "the file starts with a byte-order mark",
        ));
    }
    if let Err(e) = std::str::from_utf8(src) {
        let at = e.valid_up_to();
        return Err(Error::new(code::ENCODING, pos_of(src, at), "invalid UTF-8"));
    }
    let mut l = Lexer {
        src,
        i: 0,
        line: 1,
        line_start: 0,
        out: Vec::new(),
    };
    l.run()?;
    Ok(l.out)
}

/// The position of byte `at`, counting lines by LF.
pub fn pos_of(src: &[u8], at: usize) -> Pos {
    let mut line = 1u32;
    let mut start = 0usize;
    for (i, b) in src[..at].iter().enumerate() {
        if *b == b'\n' {
            line += 1;
            start = i + 1;
        }
    }
    Pos::new(line, (at - start + 1) as u32)
}

struct Lexer<'a> {
    src: &'a [u8],
    i: usize,
    line: u32,
    line_start: usize,
    out: Vec<Token>,
}

impl Lexer<'_> {
    fn pos(&self) -> Pos {
        Pos::new(self.line, (self.i - self.line_start + 1) as u32)
    }

    fn peek(&self, k: usize) -> Option<u8> {
        self.src.get(self.i + k).copied()
    }

    fn push(&mut self, tok: Tok, pos: Pos) {
        self.out.push(Token { tok, pos });
    }

    /// Consumes a line ending at `self.i` (LF, or CR LF); a lone CR is an error.
    fn newline(&mut self) -> Result<bool, Error> {
        match self.peek(0) {
            Some(b'\n') => {
                self.i += 1;
                self.line += 1;
                self.line_start = self.i;
                Ok(true)
            }
            Some(b'\r') => {
                if self.peek(1) == Some(b'\n') {
                    self.i += 2;
                    self.line += 1;
                    self.line_start = self.i;
                    Ok(true)
                } else {
                    Err(Error::new(
                        code::LINE_ENDING,
                        self.pos(),
                        "a carriage return not followed by a line feed",
                    ))
                }
            }
            _ => Ok(false),
        }
    }

    /// The rest of the line from `self.i`, without its line ending, which is left in place.
    fn rest_of_line(&mut self) -> Result<String, Error> {
        let start = self.i;
        while let Some(b) = self.peek(0) {
            if b == b'\n' {
                break;
            }
            if b == b'\r' {
                if self.peek(1) == Some(b'\n') {
                    break;
                }
                return Err(Error::new(
                    code::LINE_ENDING,
                    self.pos(),
                    "a carriage return not followed by a line feed",
                ));
            }
            self.i += 1;
        }
        // The whole file is valid UTF-8 and line endings are ASCII, so this slice is too.
        Ok(String::from_utf8_lossy(&self.src[start..self.i]).into_owned())
    }

    fn run(&mut self) -> Result<(), Error> {
        while let Some(b) = self.peek(0) {
            let pos = self.pos();
            match b {
                b' ' | b'\t' => self.i += 1,
                b'\n' | b'\r' => {
                    self.newline()?;
                }
                b'/' if self.peek(1) == Some(b'/') => {
                    if self.peek(2) == Some(b'/') {
                        self.i += 3;
                        if self.peek(0) == Some(b' ') {
                            self.i += 1;
                        }
                        let text = self.rest_of_line()?;
                        self.push(Tok::Doc(text), pos);
                    } else {
                        self.i += 2;
                        let text = self.rest_of_line()?;
                        self.push(Tok::Comment(text), pos);
                    }
                }
                b'a'..=b'z' => self.word(pos)?,
                b'0'..=b'9' => self.number(pos, false)?,
                b'-' => match self.peek(1) {
                    Some(b'>') if self.peek(2) == Some(b'>') => {
                        self.i += 3;
                        self.push(Tok::DoubleArrow, pos);
                    }
                    Some(b'>') => {
                        self.i += 2;
                        self.push(Tok::Arrow, pos);
                    }
                    Some(b'0'..=b'9') => {
                        self.i += 1;
                        self.number(pos, true)?;
                    }
                    _ => {
                        return Err(Error::new(
                            code::TOKEN,
                            pos,
                            "'-' must start '->' or a negative number",
                        ));
                    }
                },
                b'"' => self.string(pos)?,
                b'`' => self.query(pos)?,
                b'{' | b'}' | b'(' | b')' | b',' | b'.' | b'?' | b'=' => {
                    self.i += 1;
                    let tok = match b {
                        b'{' => Tok::LBrace,
                        b'}' => Tok::RBrace,
                        b'(' => Tok::LParen,
                        b')' => Tok::RParen,
                        b',' => Tok::Comma,
                        b'.' => Tok::Dot,
                        b'?' => Tok::Question,
                        _ => Tok::Equals,
                    };
                    self.push(tok, pos);
                }
                0x80..=0xFF => {
                    return Err(Error::new(
                        code::ENCODING,
                        pos,
                        "a non-ASCII character outside a string, doc text, comment or query text",
                    ));
                }
                b'A'..=b'Z' => {
                    return Err(Error::new(
                        code::TOKEN,
                        pos,
                        "identifiers and keywords are lower case",
                    ));
                }
                _ => {
                    return Err(Error::new(
                        code::TOKEN,
                        pos,
                        format!("'{}' starts no token", b as char),
                    ));
                }
            }
        }
        let pos = self.pos();
        self.push(Tok::Eof, pos);
        Ok(())
    }

    fn word(&mut self, pos: Pos) -> Result<(), Error> {
        let start = self.i;
        while let Some(b'a'..=b'z' | b'0'..=b'9' | b'_') = self.peek(0) {
            self.i += 1;
        }
        if let Some(b'A'..=b'Z') = self.peek(0) {
            return Err(Error::new(
                code::TOKEN,
                self.pos(),
                "identifiers and keywords are lower case",
            ));
        }
        let len = self.i - start;
        if len > MAX_IDENT {
            return Err(Error::new(
                code::TOO_LARGE,
                pos,
                format!("an identifier of {len} bytes; the limit is {MAX_IDENT}"),
            ));
        }
        let w = String::from_utf8_lossy(&self.src[start..self.i]).into_owned();
        self.push(Tok::Word(w), pos);
        Ok(())
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while let Some(b'0'..=b'9') = self.peek(0) {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self, pos: Pos, negative: bool) -> Result<(), Error> {
        let start = self.i;
        let int_digits = self.digits();
        if int_digits > 1 && self.src[start] == b'0' {
            return Err(Error::new(code::TOKEN, pos, "a number with a leading zero"));
        }
        let int_text = String::from_utf8_lossy(&self.src[start..self.i]).into_owned();
        if self.peek(0) == Some(b'.') && matches!(self.peek(1), Some(b'0'..=b'9')) {
            self.i += 1;
            let frac_start = self.i;
            let frac_digits = self.digits();
            if int_digits + frac_digits > MAX_DECIMAL_DIGITS {
                return Err(Error::new(
                    code::TOKEN,
                    pos,
                    format!("a decimal of more than {MAX_DECIMAL_DIGITS} digits"),
                ));
            }
            let frac = String::from_utf8_lossy(&self.src[frac_start..self.i]).into_owned();
            let text = format!("{}{int_text}.{frac}", if negative { "-" } else { "" });
            self.after_number()?;
            self.push(Tok::Dec(text), pos);
            return Ok(());
        }
        let value: i64 = if negative {
            format!("-{int_text}").parse()
        } else {
            int_text.parse()
        }
        .map_err(|_| {
            Error::new(
                code::TOKEN,
                pos,
                "an integer outside the signed 64-bit range",
            )
        })?;
        self.after_number()?;
        self.push(Tok::Int(value), pos);
        Ok(())
    }

    /// A number must not run straight into a word (`12abc`).
    fn after_number(&self) -> Result<(), Error> {
        if let Some(b'a'..=b'z' | b'A'..=b'Z' | b'_') = self.peek(0) {
            return Err(Error::new(
                code::TOKEN,
                self.pos(),
                "a letter straight after a number",
            ));
        }
        Ok(())
    }

    fn string(&mut self, pos: Pos) -> Result<(), Error> {
        self.i += 1;
        let start = self.i;
        let mut out = Vec::new();
        loop {
            match self.peek(0) {
                None | Some(b'\n') | Some(b'\r') => {
                    return Err(Error::new(
                        code::TOKEN,
                        pos,
                        "a string not closed on its line",
                    ));
                }
                Some(b'"') => {
                    self.i += 1;
                    break;
                }
                Some(b'\\') => {
                    let at = self.pos();
                    match self.peek(1) {
                        Some(c @ (b'"' | b'\\')) => {
                            out.push(c);
                            self.i += 2;
                        }
                        _ => {
                            return Err(Error::new(
                                code::TOKEN,
                                at,
                                "the only escapes are \\\" and \\\\",
                            ));
                        }
                    }
                }
                Some(b) => {
                    out.push(b);
                    self.i += 1;
                }
            }
            if self.i - start > MAX_STRING {
                return Err(Error::new(
                    code::TOO_LARGE,
                    pos,
                    format!("a string over {MAX_STRING} bytes"),
                ));
            }
        }
        let text =
            String::from_utf8(out).map_err(|_| Error::new(code::ENCODING, pos, "invalid UTF-8"))?;
        self.push(Tok::Str(text), pos);
        Ok(())
    }

    fn query(&mut self, pos: Pos) -> Result<(), Error> {
        self.i += 1;
        let start = self.i;
        loop {
            match self.peek(0) {
                None => {
                    return Err(Error::new(
                        code::TOKEN,
                        pos,
                        "query text not closed with a backtick",
                    ));
                }
                Some(b'`') => break,
                Some(b'\n' | b'\r') => {
                    self.newline()?;
                }
                Some(_) => self.i += 1,
            }
            if self.i - start > MAX_QUERY {
                return Err(Error::new(
                    code::TOO_LARGE,
                    pos,
                    format!("query text over {MAX_QUERY} bytes"),
                ));
            }
        }
        let text = String::from_utf8_lossy(&self.src[start..self.i]).into_owned();
        self.i += 1;
        self.push(Tok::Query(text), pos);
        Ok(())
    }
}
