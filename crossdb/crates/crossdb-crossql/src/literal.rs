//! Decodes the text of string, binary and delimited-name tokens into their values (DB 37 decision 36), next to the
//! lexer that owns their escape rules (wiki: CrossDB-CrossQL-Reference, "Lexical structure"):
//!
//! - `'...'` with `''` for a quote; a backslash is an ordinary character;
//! - `U&'...'` and `U&"..."` with `\XXXX`, `\+XXXXXX` and a doubled escape character, and an optional
//!   `UESCAPE 'c'`, as PostgreSQL's [Lexical Structure](https://www.postgresql.org/docs/current/sql-syntax-lexical.html)
//!   documents ("String Constants With Unicode Escapes");
//! - `X'...'`: pairs of hex digits, spaces ignored.
//!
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

/// The value of one character-string token: `'...'` or `U&'...'` (with its `UESCAPE`).
pub fn string(text: &str) -> Result<String, BadLiteral> {
    match text.as_bytes().first() {
        Some(b'U' | b'u') => unicode(text),
        _ => Ok(quoted(text)),
    }
}

/// The name in one delimited-identifier token: `"..."` or `U&"..."` (with its `UESCAPE`).
pub fn identifier(text: &str) -> Result<String, BadLiteral> {
    match text.as_bytes().first() {
        Some(b'U' | b'u') => unicode(text),
        _ => Ok(quoted(text)),
    }
}

/// The bytes of a binary string `X'...'`.
pub fn binary(text: &str) -> Result<Vec<u8>, BadLiteral> {
    let mut out = Vec::new();
    let mut high: Option<(u8, usize)> = None;
    for (i, c) in text.char_indices() {
        if i < 2 || i + 1 == text.len() || c == ' ' {
            continue;
        }
        let Some(d) = c.to_digit(16) else {
            return Err(BadLiteral::OddHex { at: i });
        };
        match high.take() {
            None => high = Some((d as u8, i)),
            Some((h, _)) => out.push(h << 4 | d as u8),
        }
    }
    match high {
        Some((_, at)) => Err(BadLiteral::OddHex { at }),
        None => Ok(out),
    }
}

/// `'...'` or `"..."`: a doubled quote is one quote.
fn quoted(text: &str) -> String {
    let q = text.chars().next().unwrap_or('\'');
    let body = &text[1..text.len().saturating_sub(1).max(1)];
    let mut out = String::with_capacity(body.len());
    let mut it = body.chars().peekable();
    while let Some(c) = it.next() {
        if c == q && it.peek() == Some(&q) {
            it.next();
        }
        out.push(c);
    }
    out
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
    fn strings() {
        assert_eq!(string("'a''b'").unwrap(), "a'b");
        assert_eq!(string(r"'C:\temp'").unwrap(), r"C:\temp");
        assert_eq!(string("''").unwrap(), "");
    }

    #[test]
    fn unicode_strings() {
        assert_eq!(string(r"U&'d\0061t\+000061'").unwrap(), "data");
        assert_eq!(string(r"U&'d!0061' UESCAPE '!'").unwrap(), "da");
        assert_eq!(string(r"u&'a\\b''c'").unwrap(), r"a\b'c");
        assert_eq!(string("U&'x!!' UESCAPE '!'").unwrap(), "x!");
        assert_eq!(string(r"U&'ab\zz00'"), Err(BadLiteral::Escape { at: 5 }));
        assert_eq!(string(r"U&'\D800'"), Err(BadLiteral::Escape { at: 3 }));
        assert_eq!(string(r"U&'\00'"), Err(BadLiteral::Escape { at: 3 }));
        assert_eq!(
            string("U&'a' UESCAPE '+'"),
            Err(BadLiteral::Escape { at: 15 })
        );
    }

    #[test]
    fn identifiers() {
        assert_eq!(identifier("\"a\"\"b\"").unwrap(), "a\"b");
        assert_eq!(identifier(r#""a\b""#).unwrap(), r"a\b");
        assert_eq!(identifier(r#"U&"d\0061t\+000061""#).unwrap(), "data");
        assert_eq!(identifier(r#"U&"d!0061" UESCAPE '!'"#).unwrap(), "da");
        assert_eq!(
            identifier(r#"U&"\DFFF""#),
            Err(BadLiteral::Escape { at: 3 })
        );
    }

    #[test]
    fn binary_strings() {
        assert_eq!(binary("X'0F a1'").unwrap(), vec![0x0F, 0xA1]);
        assert_eq!(binary("x''").unwrap(), Vec::<u8>::new());
        assert_eq!(binary("X'ABC'"), Err(BadLiteral::OddHex { at: 4 }));
    }
}
