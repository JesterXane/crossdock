//! Decodes the text of string, binary and delimited-name tokens into their values (DB 37 decision 36), next to the
//! lexer that owns their escape rules (wiki: CrossDB-CrossQL-Reference, "Lexical structure"):
//!
//! - `'...'` with `''` for a quote; in GQL also the backslash escapes of `GQL_ESCAPE`;
//! - `N'...'`, read like an SQL string;
//! - `U&'...'` and `U&"..."` with `\XXXX`, `\+XXXXXX` and a doubled escape character, and an optional
//!   `UESCAPE 'c'`, as PostgreSQL's [Lexical Structure](https://www.postgresql.org/docs/current/sql-syntax-lexical.html)
//!   documents ("String Constants With Unicode Escapes");
//! - GQL's `@'...'`, `@"..."` and `` @`...` ``: no escapes, a doubled quote for a quote;
//! - `X'...'`: pairs of hex digits, spaces ignored.
//!
//! A string made of adjacent parts is the parts' values joined; each part is decoded by its own form.
//! An escape that names no Unicode scalar value (a surrogate, above U+10FFFF, or not hex) is [`BadLiteral::Escape`]
//! (DB 37 decision 40); a binary string with an odd number of hex digits is [`BadLiteral::OddHex`] (decision 41).

/// Why a token's text has no value. `at` is the byte offset in the token's text where the problem starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadLiteral {
    /// An escape that names no Unicode scalar value, or a `UESCAPE` character that can't be one.
    Escape { at: usize },
    /// A binary string whose hex digits don't pair up.
    OddHex { at: usize },
}

/// The value of one character-string token: `'...'`, `N'...'`, `U&'...'` (with its `UESCAPE`) or GQL's `@'...'`.
/// `gql`: the token was lexed with the GQL rules, where a backslash starts an escape.
pub fn string(text: &str, gql: bool) -> Result<String, BadLiteral> {
    let b = text.as_bytes();
    match b.first() {
        Some(b'N' | b'n') => quoted(text, 1, false),
        Some(b'U' | b'u') => unicode(text),
        Some(b'@') => raw(text, 1),
        _ => quoted(text, 0, gql),
    }
}

/// The value of the parts of one string literal, joined.
pub fn string_parts<'a>(
    parts: impl IntoIterator<Item = &'a str>,
    gql: bool,
) -> Result<String, BadLiteral> {
    let mut out = String::new();
    for p in parts {
        out.push_str(&string(p, gql)?);
    }
    Ok(out)
}

/// The name in one delimited-identifier token: `"..."`, `U&"..."` (with its `UESCAPE`), or GQL's `` `...` ``,
/// `@"..."` and `` @`...` ``.
pub fn identifier(text: &str, gql: bool) -> Result<String, BadLiteral> {
    match text.as_bytes().first() {
        Some(b'U' | b'u') => unicode(text),
        Some(b'@') => raw(text, 1),
        _ => quoted(text, 0, gql),
    }
}

/// The bytes of a binary string: its first part `X'...'` and any continuation parts `'...'`. The hex digits of all
/// the parts are read as one sequence of pairs.
pub fn binary<'a>(parts: impl IntoIterator<Item = &'a str>) -> Result<Vec<u8>, BadLiteral> {
    let mut out = Vec::new();
    let mut high: Option<(u8, usize)> = None;
    let mut offset = 0;
    for p in parts {
        let body_start = if matches!(p.as_bytes().first(), Some(b'X' | b'x')) {
            2
        } else {
            1
        };
        for (i, c) in p.char_indices() {
            if i < body_start || i + 1 == p.len() || c == ' ' {
                continue;
            }
            let Some(d) = c.to_digit(16) else {
                return Err(BadLiteral::OddHex { at: offset + i });
            };
            match high.take() {
                None => high = Some((d as u8, offset + i)),
                Some((h, _)) => out.push(h << 4 | d as u8),
            }
        }
        offset += p.len();
    }
    match high {
        Some((_, at)) => Err(BadLiteral::OddHex { at }),
        None => Ok(out),
    }
}

/// `'...'`, `"..."` or `` `...` `` starting at `open`: a doubled quote is one quote; with `gql`, backslash escapes.
fn quoted(text: &str, open: usize, gql: bool) -> Result<String, BadLiteral> {
    let q = text[open..].chars().next().unwrap_or('\'');
    let body = &text[open + 1..text.len().saturating_sub(1).max(open + 1)];
    let base = open + 1;
    let mut out = String::with_capacity(body.len());
    let mut it = body.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c == q && it.peek().map(|x| x.1) == Some(q) {
            it.next();
            out.push(q);
        } else if c == '\\' && gql {
            let Some((_, e)) = it.next() else {
                return Err(BadLiteral::Escape { at: base + i });
            };
            let ch = match e {
                '\\' | '\'' | '"' | '`' => e,
                't' => '\t',
                'b' => '\u{8}',
                'n' => '\n',
                'r' => '\r',
                'f' => '\u{c}',
                'u' | 'U' => {
                    let n = if e == 'u' { 4 } else { 6 };
                    let start = base + i + 2;
                    let hex = text.get(start..start + n);
                    for _ in 0..n {
                        it.next();
                    }
                    scalar(hex, n).ok_or(BadLiteral::Escape { at: base + i })?
                }
                _ => return Err(BadLiteral::Escape { at: base + i }),
            };
            out.push(ch);
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

/// GQL's `@'...'`, `@"..."`, `` @`...` ``: a doubled quote is one quote, nothing else is special.
fn raw(text: &str, open: usize) -> Result<String, BadLiteral> {
    quoted(text, open, false)
}

/// `U&'...'` or `U&"..."`, with an optional `UESCAPE 'c'` after the closing quote.
fn unicode(text: &str) -> Result<String, BadLiteral> {
    let q = text[2..].chars().next().unwrap_or('\'');
    // The closing quote: the first quote that isn't doubled.
    let b = text.as_bytes();
    let mut close = 3;
    while close < b.len() {
        if b[close] == q as u8 {
            if b.get(close + 1) == Some(&(q as u8)) {
                close += 2;
                continue;
            }
            break;
        }
        close += 1;
    }
    let tail = &text[(close + 1).min(text.len())..];
    let escape = match tail.rfind('\'') {
        // `UESCAPE 'c'`: the character between the last two quotes.
        Some(end) if end > 0 => {
            let open = tail[..end].rfind('\'').unwrap_or(0);
            let c = tail[open + 1..end].chars().next().unwrap_or('\\');
            let at = close + 1 + open + 1;
            // PostgreSQL's Lexical Structure: "any single character other than a hexadecimal digit, the plus sign,
            // a single quote, a double quote, or a whitespace character".
            if c.is_ascii_hexdigit() || matches!(c, '+' | '\'' | '"') || c.is_whitespace() {
                return Err(BadLiteral::Escape { at });
            }
            c
        }
        _ => '\\',
    };
    let body = &text[3..close.min(text.len())];
    let mut out = String::with_capacity(body.len());
    let mut it = body.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let at = 3 + i;
        if c == q && it.peek().map(|x| x.1) == Some(q) {
            it.next();
            out.push(q);
            continue;
        }
        if c != escape {
            out.push(c);
            continue;
        }
        if it.peek().map(|x| x.1) == Some(escape) {
            it.next();
            out.push(escape);
            continue;
        }
        let (start, n) = if it.peek().map(|x| x.1) == Some('+') {
            it.next();
            (at + c.len_utf8() + 1, 6)
        } else {
            (at + c.len_utf8(), 4)
        };
        let ch = scalar(text.get(start..start + n), n).ok_or(BadLiteral::Escape { at })?;
        for _ in 0..n {
            it.next();
        }
        out.push(ch);
    }
    Ok(out)
}

/// `n` hex digits naming a Unicode scalar value.
fn scalar(hex: Option<&str>, n: usize) -> Option<char> {
    let hex = hex?;
    if hex.len() != n || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_strings() {
        assert_eq!(string("'a''b'", false).unwrap(), "a'b");
        assert_eq!(string(r"'C:\temp'", false).unwrap(), r"C:\temp");
        assert_eq!(string("N'x'", false).unwrap(), "x");
        assert_eq!(string("''", false).unwrap(), "");
        assert_eq!(string_parts(["'ab'", "'cd'"], false).unwrap(), "abcd");
    }

    #[test]
    fn gql_strings() {
        assert_eq!(string(r"'a\'b\tc'", true).unwrap(), "a'b\tc");
        assert_eq!(string(r"'\u0041\U01F600'", true).unwrap(), "A\u{1F600}");
        assert_eq!(
            string(r"'\b\f\n\r\\\`'", true).unwrap(),
            "\u{8}\u{c}\n\r\\`"
        );
        assert_eq!(string(r"@'C:\temp'", true).unwrap(), r"C:\temp");
        assert_eq!(string("@'it''s'", true).unwrap(), "it's");
        assert_eq!(string(r"'\uD800'", true), Err(BadLiteral::Escape { at: 1 }));
        assert_eq!(
            string(r"'x\U110000'", true),
            Err(BadLiteral::Escape { at: 2 })
        );
    }

    #[test]
    fn unicode_strings() {
        assert_eq!(string(r"U&'d\0061t\+000061'", false).unwrap(), "data");
        assert_eq!(string(r"U&'d!0061' UESCAPE '!'", false).unwrap(), "da");
        assert_eq!(string(r"u&'a\\b''c'", false).unwrap(), r"a\b'c");
        assert_eq!(string("U&'x!!' UESCAPE '!'", false).unwrap(), "x!");
        assert_eq!(
            string(r"U&'ab\zz00'", false),
            Err(BadLiteral::Escape { at: 5 })
        );
        assert_eq!(
            string(r"U&'\D800'", false),
            Err(BadLiteral::Escape { at: 3 })
        );
        assert_eq!(string(r"U&'\00'", false), Err(BadLiteral::Escape { at: 3 }));
        assert_eq!(
            string("U&'a' UESCAPE '+'", false),
            Err(BadLiteral::Escape { at: 15 })
        );
    }

    #[test]
    fn identifiers() {
        assert_eq!(identifier("\"a\"\"b\"", false).unwrap(), "a\"b");
        assert_eq!(identifier("`a``b`", true).unwrap(), "a`b");
        assert_eq!(identifier("@\"C:\\x\"", true).unwrap(), "C:\\x");
        assert_eq!(identifier(r#""a\"b""#, true).unwrap(), "a\"b");
        assert_eq!(identifier(r#""a\b""#, false).unwrap(), r"a\b");
        assert_eq!(identifier(r#"U&"d\0061t\+000061""#, false).unwrap(), "data");
        assert_eq!(
            identifier(r#"U&"d!0061" UESCAPE '!'"#, false).unwrap(),
            "da"
        );
        assert_eq!(
            identifier(r#"U&"\DFFF""#, false),
            Err(BadLiteral::Escape { at: 3 })
        );
    }

    #[test]
    fn binary_strings() {
        assert_eq!(binary(["X'0F a1'"]).unwrap(), vec![0x0F, 0xA1]);
        assert_eq!(binary(["x''"]).unwrap(), Vec::<u8>::new());
        assert_eq!(binary(["X'0'", "'F'"]).unwrap(), vec![0x0F]);
        assert_eq!(binary(["X'ABC'"]), Err(BadLiteral::OddHex { at: 4 }));
    }
}
