//! The lexer: wiki ARCH-Contract-IDL-Format, "Lexical rules". It runs after `decl_lex::check_source` has checked the
//! size, the encoding and the line endings.

use crate::{Error, Pos, code};

/// One token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tok {
    /// A run of `[A-Za-z0-9_]` starting with a letter. Keywords are identifiers here; the parser tells them apart.
    Ident(String),
    /// A run of decimal digits, as written (leading zeros are checked in context).
    Num(String),
    /// Digits directly followed by letters, such as `60s`: the digits and the letters.
    Duration(String, String),
    /// A string literal's value, with its escapes applied.
    Str(String),
    /// One doc-comment line: the text after `///` and at most one space.
    Doc(String),
    /// `;` `:` `,` `.` `{` `}` `<` `>` `(` `)` `?` `!` `@` `=` `-` or `->`.
    Punct(&'static str),
    Eof,
}

#[derive(Debug, Clone)]
pub(crate) struct Token {
    pub tok: Tok,
    pub pos: Pos,
}

const PUNCT: [&str; 15] = [
    ";", ":", ",", ".", "{", "}", "<", ">", "(", ")", "?", "!", "@", "=", "-",
];

struct Lexer<'a> {
    b: &'a [u8],
    text: &'a str,
    i: usize,
    line: u32,
    line_start: usize,
}

impl Lexer<'_> {
    fn pos_at(&self, i: usize) -> Pos {
        Pos::new(self.line, sat(i - self.line_start + 1))
    }

    fn newline(&mut self) {
        self.line = self.line.saturating_add(1);
        self.line_start = self.i;
    }

    /// The rest of the line from `from`, without its line ending. Moves to the line feed (not past it).
    fn rest_of_line(&mut self, from: usize) -> &str {
        let mut end = from;
        while end < self.b.len() && self.b[end] != b'\n' {
            end += 1;
        }
        self.i = end;
        let line = &self.text[from..end];
        line.strip_suffix('\r').unwrap_or(line)
    }
}

pub(crate) fn lex(text: &str) -> Result<Vec<Token>, Error> {
    let mut l = Lexer {
        b: text.as_bytes(),
        text,
        i: 0,
        line: 1,
        line_start: 0,
    };
    let mut out = Vec::new();
    while l.i < l.b.len() {
        let c = l.b[l.i];
        let start = l.i;
        let pos = l.pos_at(start);
        match c {
            b'\n' => {
                l.i += 1;
                l.newline();
            }
            b' ' | b'\t' | b'\r' => l.i += 1,
            b'/' if l.b.get(l.i + 1) == Some(&b'/') => {
                if l.b.get(l.i + 2) == Some(&b'/') {
                    let body = l.rest_of_line(start + 3);
                    let body = body.strip_prefix(' ').unwrap_or(body).to_string();
                    out.push(Token {
                        tok: Tok::Doc(body),
                        pos,
                    });
                } else {
                    // An ordinary comment: outside doc comments and strings every byte is ASCII.
                    let end = {
                        let mut e = start;
                        while e < l.b.len() && l.b[e] != b'\n' {
                            e += 1;
                        }
                        e
                    };
                    if let Some(k) = (start..end).find(|&k| l.b[k] >= 0x80) {
                        return Err(non_ascii(l.pos_at(k)));
                    }
                    l.i = end;
                }
            }
            b'0'..=b'9' => {
                while l.i < l.b.len() && l.b[l.i].is_ascii_digit() {
                    l.i += 1;
                }
                let digits = text[start..l.i].to_string();
                if l.i < l.b.len() && l.b[l.i].is_ascii_alphabetic() {
                    let u = l.i;
                    while l.i < l.b.len() && l.b[l.i].is_ascii_alphanumeric() {
                        l.i += 1;
                    }
                    out.push(Token {
                        tok: Tok::Duration(digits, text[u..l.i].to_string()),
                        pos,
                    });
                } else {
                    out.push(Token {
                        tok: Tok::Num(digits),
                        pos,
                    });
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' => {
                while l.i < l.b.len() && (l.b[l.i].is_ascii_alphanumeric() || l.b[l.i] == b'_') {
                    l.i += 1;
                }
                out.push(Token {
                    tok: Tok::Ident(text[start..l.i].to_string()),
                    pos,
                });
            }
            b'"' => {
                l.i += 1;
                let mut s = String::new();
                loop {
                    let Some(&d) = l.b.get(l.i) else {
                        return Err(Error::new(
                            code::SYNTAX,
                            pos,
                            "a string must end with `\"` on the same line",
                        ));
                    };
                    match d {
                        b'"' => {
                            l.i += 1;
                            break;
                        }
                        b'\n' | b'\r' => {
                            return Err(Error::new(
                                code::SYNTAX,
                                pos,
                                "a string must end with `\"` on the same line",
                            ));
                        }
                        b'\\' => match l.b.get(l.i + 1) {
                            Some(&e @ (b'"' | b'\\')) => {
                                s.push(e as char);
                                l.i += 2;
                            }
                            _ => {
                                return Err(Error::new(
                                    code::SYNTAX,
                                    l.pos_at(l.i),
                                    "the only escapes in a string are `\\\"` and `\\\\`",
                                ));
                            }
                        },
                        _ => {
                            // Copy one whole UTF-8 character.
                            let ch = text[l.i..].chars().next().expect("valid UTF-8");
                            s.push(ch);
                            l.i += ch.len_utf8();
                        }
                    }
                }
                out.push(Token {
                    tok: Tok::Str(s),
                    pos,
                });
            }
            b'-' if l.b.get(l.i + 1) == Some(&b'>') => {
                l.i += 2;
                out.push(Token {
                    tok: Tok::Punct("->"),
                    pos,
                });
            }
            _ if c >= 0x80 => return Err(non_ascii(pos)),
            _ => {
                let Some(p) = PUNCT.iter().find(|p| p.as_bytes()[0] == c) else {
                    return Err(Error::new(
                        code::SYNTAX,
                        pos,
                        format!("unexpected character `{}`", c as char),
                    ));
                };
                l.i += 1;
                out.push(Token {
                    tok: Tok::Punct(p),
                    pos,
                });
            }
        }
    }
    out.push(Token {
        tok: Tok::Eof,
        pos: l.pos_at(l.i),
    });
    Ok(out)
}

fn non_ascii(pos: Pos) -> Error {
    Error::new(
        code::ENCODING,
        pos,
        "outside doc comments and strings every byte must be ASCII",
    )
}

/// A count as a `u32`, saturating; files are at most 1 MiB.
pub(crate) fn sat(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}
