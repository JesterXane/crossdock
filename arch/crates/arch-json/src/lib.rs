//! `arch-json`: JSON for the service chassis (ARCH 4, JAM-671; decision 11).
//!
//! - [`parse`]: a strict parser of [RFC 8259](https://www.rfc-editor.org/rfc/rfc8259). It accepts exactly the
//!   grammar of RFC 8259 §2 to §7 over UTF-8 input (§8.1), with no extensions: no comments, no trailing commas, no
//!   byte order mark, no single quotes, no `NaN`. It also refuses what RFC 8259 leaves open, so every accepted text
//!   has one meaning: duplicate member names (§4 says names SHOULD be unique), and `\u` escapes that do not form a
//!   Unicode scalar value (§8.2: unpaired surrogates). Nesting depth and input size are limited ([`Limits`]) before
//!   anything is allocated for them.
//! - [`Value::write`]: the canonical writer of wiki ARCH-Chassis-HTTP-Format, "Bodies": no whitespace, members in
//!   insertion order, and only `"`, `\` and U+0000 to U+001F escaped.
//!
//! Numbers keep their text ([`Number`]), so reading and writing never changes a number's digits.
//!
//! Rule 19 covers this parser (untrusted input). Its fuzz target and independent review are on ARCH 4m (JAM-1067).
#![forbid(unsafe_code)]

use std::fmt;

/// A JSON value. Objects keep their members in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

/// A JSON number, kept as its validated text (RFC 8259 §6 grammar).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Number(String);

impl Number {
    /// The number whose text is `text`, if `text` is exactly one number of RFC 8259 §6's grammar (no whitespace).
    pub fn parse(text: &str) -> Option<Number> {
        if text.bytes().any(|b| b.is_ascii_whitespace()) {
            return None;
        }
        match parse(text.as_bytes(), &Limits::default()) {
            Ok(Value::Number(n)) => Some(n),
            _ => None,
        }
    }

    /// The number's text, as it appeared in the input or as it was made.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The number as an unsigned integer, if it is one without fraction or exponent and fits.
    pub fn as_u64(&self) -> Option<u64> {
        if self.0.bytes().all(|b| b.is_ascii_digit()) {
            self.0.parse().ok()
        } else {
            None
        }
    }

    /// The number as a signed integer, if it is one without fraction or exponent and fits.
    pub fn as_i64(&self) -> Option<i64> {
        let digits = self.0.strip_prefix('-').unwrap_or(&self.0);
        if digits.bytes().all(|b| b.is_ascii_digit()) {
            self.0.parse().ok()
        } else {
            None
        }
    }

    /// The number as the nearest `f64` (Rust's `str::parse`, correctly rounded). Infinite for out-of-range values.
    pub fn as_f64(&self) -> f64 {
        // The text matches RFC 8259's grammar, which Rust's float grammar includes.
        self.0.parse().unwrap_or(f64::NAN)
    }
}

impl From<u64> for Number {
    fn from(v: u64) -> Number {
        Number(v.to_string())
    }
}

impl From<i64> for Number {
    fn from(v: i64) -> Number {
        Number(v.to_string())
    }
}

impl Value {
    /// A string value.
    pub fn str(s: impl Into<String>) -> Value {
        Value::String(s.into())
    }

    /// An unsigned integer value.
    pub fn uint(v: u64) -> Value {
        Value::Number(Number::from(v))
    }

    /// The member `name` of an object, or `None` for a missing member or a value that is not an object.
    pub fn get(&self, name: &str) -> Option<&Value> {
        match self {
            Value::Object(members) => members.iter().find(|(n, _)| n == name).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Number(n) => n.as_u64(),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    /// Appends the canonical text of this value to `out`.
    pub fn write(&self, out: &mut String) {
        match self {
            Value::Null => out.push_str("null"),
            Value::Bool(true) => out.push_str("true"),
            Value::Bool(false) => out.push_str("false"),
            Value::Number(n) => out.push_str(&n.0),
            Value::String(s) => write_string(s, out),
            Value::Array(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            Value::Object(members) => {
                out.push('{');
                for (i, (n, v)) in members.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_string(n, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }

    /// The canonical text of this value.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }
}

/// Appends `s` as a JSON string: `"` and `\` escaped, the control characters U+0000 to U+001F escaped with their
/// short form where RFC 8259 §7 has one and `\u00xx` (lowercase hex) otherwise, everything else as is.
pub fn write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let v = c as u32;
                out.push_str("\\u00");
                out.push(HEX[(v >> 4) as usize] as char);
                out.push(HEX[(v & 15) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The parser's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The deepest nesting of arrays and objects; a scalar at the top level is depth 0.
    pub max_depth: usize,
    /// The largest input, in bytes.
    pub max_bytes: usize,
}

impl Default for Limits {
    /// 128 levels and 1 MiB, the chassis's request body limit (wiki ARCH-Chassis-HTTP-Format, "Limits").
    fn default() -> Limits {
        Limits {
            max_depth: 128,
            max_bytes: 1 << 20,
        }
    }
}

/// Why a text was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    TooLarge,
    TooDeep,
    /// The input ended inside a value.
    UnexpectedEnd,
    /// A byte that the grammar does not allow here.
    Unexpected,
    /// Bytes after the top-level value (other than whitespace).
    Trailing,
    InvalidUtf8,
    InvalidNumber,
    InvalidEscape,
    /// A `\u` escape that is an unpaired surrogate.
    UnpairedSurrogate,
    /// An unescaped control character (U+0000 to U+001F) in a string.
    ControlCharacter,
    DuplicateName,
}

/// A refused text: what was wrong, and the byte offset where it was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub offset: usize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            ErrorKind::TooLarge => "the text is larger than the limit",
            ErrorKind::TooDeep => "arrays and objects are nested deeper than the limit",
            ErrorKind::UnexpectedEnd => "the text ends inside a value",
            ErrorKind::Unexpected => "unexpected character",
            ErrorKind::Trailing => "text after the value",
            ErrorKind::InvalidUtf8 => "invalid UTF-8",
            ErrorKind::InvalidNumber => "invalid number",
            ErrorKind::InvalidEscape => "invalid escape",
            ErrorKind::UnpairedSurrogate => "an escape is an unpaired surrogate",
            ErrorKind::ControlCharacter => "a control character in a string must be escaped",
            ErrorKind::DuplicateName => "duplicate member name",
        };
        write!(f, "{what} at byte {}", self.offset)
    }
}

impl std::error::Error for Error {}

/// Parses one JSON text (RFC 8259 §2: whitespace, one value, whitespace).
pub fn parse(input: &[u8], limits: &Limits) -> Result<Value, Error> {
    if input.len() > limits.max_bytes {
        return Err(Error {
            kind: ErrorKind::TooLarge,
            offset: limits.max_bytes,
        });
    }
    if let Err(e) = std::str::from_utf8(input) {
        return Err(Error {
            kind: ErrorKind::InvalidUtf8,
            offset: e.valid_up_to(),
        });
    }
    let mut p = Parser {
        s: input,
        i: 0,
        max_depth: limits.max_depth,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(p.err(ErrorKind::Trailing));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    max_depth: usize,
}

impl Parser<'_> {
    fn err(&self, kind: ErrorKind) -> Error {
        Error {
            kind,
            offset: self.i,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.i += 1;
        }
    }

    fn expect(&mut self, b: u8) -> Result<(), Error> {
        match self.peek() {
            Some(c) if c == b => {
                self.i += 1;
                Ok(())
            }
            Some(_) => Err(self.err(ErrorKind::Unexpected)),
            None => Err(self.err(ErrorKind::UnexpectedEnd)),
        }
    }

    fn literal(&mut self, word: &[u8], v: Value) -> Result<Value, Error> {
        for &b in word {
            self.expect(b)?;
        }
        Ok(v)
    }

    fn value(&mut self, depth: usize) -> Result<Value, Error> {
        match self.peek() {
            None => Err(self.err(ErrorKind::UnexpectedEnd)),
            Some(b'n') => self.literal(b"null", Value::Null),
            Some(b't') => self.literal(b"true", Value::Bool(true)),
            Some(b'f') => self.literal(b"false", Value::Bool(false)),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b'[') => {
                if depth >= self.max_depth {
                    return Err(self.err(ErrorKind::TooDeep));
                }
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.peek() == Some(b']') {
                    self.i += 1;
                    return Ok(Value::Array(items));
                }
                loop {
                    self.ws();
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Value::Array(items));
                        }
                        Some(_) => return Err(self.err(ErrorKind::Unexpected)),
                        None => return Err(self.err(ErrorKind::UnexpectedEnd)),
                    }
                }
            }
            Some(b'{') => {
                if depth >= self.max_depth {
                    return Err(self.err(ErrorKind::TooDeep));
                }
                self.i += 1;
                let mut members: Vec<(String, Value)> = Vec::new();
                let mut names = std::collections::HashSet::new();
                self.ws();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                    return Ok(Value::Object(members));
                }
                loop {
                    self.ws();
                    let at = self.i;
                    if self.peek() != Some(b'"') {
                        return Err(if self.peek().is_none() {
                            self.err(ErrorKind::UnexpectedEnd)
                        } else {
                            self.err(ErrorKind::Unexpected)
                        });
                    }
                    let name = self.string()?;
                    if !names.insert(name.clone()) {
                        return Err(Error {
                            kind: ErrorKind::DuplicateName,
                            offset: at,
                        });
                    }
                    self.ws();
                    self.expect(b':')?;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    members.push((name, v));
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Value::Object(members));
                        }
                        Some(_) => return Err(self.err(ErrorKind::Unexpected)),
                        None => return Err(self.err(ErrorKind::UnexpectedEnd)),
                    }
                }
            }
            Some(_) => Err(self.err(ErrorKind::Unexpected)),
        }
    }

    /// RFC 8259 §6: `[ minus ] int [ frac ] [ exp ]`, where int is `0` or a nonzero digit followed by digits.
    fn number(&mut self) -> Result<Value, Error> {
        let start = self.i;
        let bad = |p: &Parser<'_>| {
            if p.i >= p.s.len() {
                p.err(ErrorKind::UnexpectedEnd)
            } else {
                p.err(ErrorKind::InvalidNumber)
            }
        };
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                while let Some(b'0'..=b'9') = self.peek() {
                    self.i += 1;
                }
            }
            _ => return Err(bad(self)),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(bad(self));
            }
            while let Some(b'0'..=b'9') = self.peek() {
                self.i += 1;
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.i += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.i += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(bad(self));
            }
            while let Some(b'0'..=b'9') = self.peek() {
                self.i += 1;
            }
        }
        // A digit or letter straight after a number (for example `01` or `1x`) is not part of any value.
        if let Some(b'0'..=b'9') = self.peek() {
            return Err(self.err(ErrorKind::InvalidNumber));
        }
        let text = std::str::from_utf8(&self.s[start..self.i])
            .map_err(|_| self.err(ErrorKind::InvalidNumber))?;
        Ok(Value::Number(Number(text.to_string())))
    }

    fn hex4(&mut self) -> Result<u32, Error> {
        let mut v = 0u32;
        for _ in 0..4 {
            let d = match self.peek() {
                Some(c @ b'0'..=b'9') => c - b'0',
                Some(c @ b'a'..=b'f') => c - b'a' + 10,
                Some(c @ b'A'..=b'F') => c - b'A' + 10,
                Some(_) => return Err(self.err(ErrorKind::InvalidEscape)),
                None => return Err(self.err(ErrorKind::UnexpectedEnd)),
            };
            v = v * 16 + u32::from(d);
            self.i += 1;
        }
        Ok(v)
    }

    /// RFC 8259 §7. The input is already known to be UTF-8, so unescaped runs are copied whole.
    fn string(&mut self) -> Result<String, Error> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let run = self.i;
            while let Some(c) = self.peek() {
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.i += 1;
            }
            // Safe split: the run stops only at ASCII bytes, which are never inside a UTF-8 sequence.
            out.push_str(
                std::str::from_utf8(&self.s[run..self.i])
                    .map_err(|_| self.err(ErrorKind::InvalidUtf8))?,
            );
            match self.peek() {
                None => return Err(self.err(ErrorKind::UnexpectedEnd)),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    let c = match self.peek() {
                        None => return Err(self.err(ErrorKind::UnexpectedEnd)),
                        Some(c) => c,
                    };
                    let esc_at = self.i - 1;
                    self.i += 1;
                    match c {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi) {
                                if self.s.get(self.i) != Some(&b'\\')
                                    || self.s.get(self.i + 1) != Some(&b'u')
                                {
                                    return Err(Error {
                                        kind: ErrorKind::UnpairedSurrogate,
                                        offset: esc_at,
                                    });
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(Error {
                                        kind: ErrorKind::UnpairedSurrogate,
                                        offset: esc_at,
                                    });
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return Err(Error {
                                    kind: ErrorKind::UnpairedSurrogate,
                                    offset: esc_at,
                                });
                            } else {
                                hi
                            };
                            // Every value here is a scalar value: surrogates were handled above.
                            out.push(char::from_u32(code).ok_or(Error {
                                kind: ErrorKind::InvalidEscape,
                                offset: esc_at,
                            })?);
                        }
                        _ => {
                            return Err(Error {
                                kind: ErrorKind::InvalidEscape,
                                offset: esc_at,
                            });
                        }
                    }
                }
                Some(_) => return Err(self.err(ErrorKind::ControlCharacter)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Value, Error> {
        parse(s.as_bytes(), &Limits::default())
    }

    fn kind(s: &str) -> ErrorKind {
        p(s).unwrap_err().kind
    }

    #[test]
    fn scalars_and_whitespace() {
        assert_eq!(p(" null ").unwrap(), Value::Null);
        assert_eq!(p("\t\r\ntrue").unwrap(), Value::Bool(true));
        assert_eq!(p("false").unwrap(), Value::Bool(false));
        assert_eq!(p("\"a\"").unwrap(), Value::str("a"));
        assert_eq!(p("0").unwrap().as_u64(), Some(0));
    }

    #[test]
    fn a_number_is_made_only_from_number_text() {
        assert_eq!(
            Number::parse("-1.5")
                .map(|n| n.as_str().to_owned())
                .as_deref(),
            Some("-1.5")
        );
        assert_eq!(Number::parse("100").map(|n| n.as_u64()), Some(Some(100)));
        for bad in [
            "", " 1", "1 ", "01", "1.", ".5", "+1", "NaN", "\"1\"", "[1]",
        ] {
            assert_eq!(Number::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn numbers_follow_rfc_8259_section_6() {
        for ok in [
            "0",
            "-0",
            "12",
            "-12",
            "1.5",
            "1e9",
            "1E+9",
            "1e-9",
            "0.0e0",
            "123456789012345678901234567890",
        ] {
            match p(ok).unwrap() {
                Value::Number(n) => assert_eq!(n.as_str(), ok),
                v => panic!("{ok}: {v:?}"),
            }
        }
        for bad in [
            "01", "-", "+1", "1.", ".5", "1e", "1e+", "0x10", "NaN", "Infinity", "-01",
        ] {
            assert!(p(bad).is_err(), "{bad} was accepted");
        }
        assert_eq!(p("18446744073709551615").unwrap().as_u64(), Some(u64::MAX));
        assert_eq!(p("18446744073709551616").unwrap().as_u64(), None);
        match p("-7").unwrap() {
            Value::Number(n) => {
                assert_eq!(n.as_i64(), Some(-7));
                assert_eq!(n.as_u64(), None);
                assert_eq!(n.as_f64(), -7.0);
            }
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn strings_and_escapes() {
        assert_eq!(
            p(r#""\"\\\/\b\f\n\r\t""#).unwrap(),
            Value::str("\"\\/\u{8}\u{c}\n\r\t")
        );
        assert_eq!(p(r#""é€""#).unwrap(), Value::str("é€"));
        // RFC 8259 §7's example: G clef, U+1D11E, as a surrogate pair.
        assert_eq!(p(r#""𝄞""#).unwrap(), Value::str("\u{1D11E}"));
        assert_eq!(p("\"é𝄞\"").unwrap(), Value::str("é𝄞"));
        assert_eq!(kind(r#""\uD834""#), ErrorKind::UnpairedSurrogate);
        assert_eq!(kind(r#""\uDD1E""#), ErrorKind::UnpairedSurrogate);
        assert_eq!(kind(r#""\uD834A""#), ErrorKind::UnpairedSurrogate);
        assert_eq!(kind(r#""\x""#), ErrorKind::InvalidEscape);
        assert_eq!(kind(r#""\u12G4""#), ErrorKind::InvalidEscape);
        assert_eq!(kind("\"a\u{1}\""), ErrorKind::ControlCharacter);
        assert_eq!(kind("\"abc"), ErrorKind::UnexpectedEnd);
    }

    #[test]
    fn structures() {
        let v = p(r#"{"a":[1,{"b":null}],"c":"d"}"#).unwrap();
        assert_eq!(v.get("c").and_then(Value::as_str), Some("d"));
        assert_eq!(
            v.get("a").and_then(Value::as_array).map(<[Value]>::len),
            Some(2)
        );
        assert_eq!(p("[]").unwrap(), Value::Array(vec![]));
        assert_eq!(p("{ }").unwrap(), Value::Object(vec![]));
        for bad in [
            "[1,]",
            "{\"a\":1,}",
            "[1 2]",
            "{\"a\" 1}",
            "{a:1}",
            "{'a':1}",
            "[",
            "{\"a\":",
            "{1:2}",
        ] {
            assert!(p(bad).is_err(), "{bad} was accepted");
        }
        assert_eq!(kind(r#"{"a":1,"a":2}"#), ErrorKind::DuplicateName);
        assert_eq!(p(r#"{"a":1,"a":2}"#).unwrap_err().offset, 7);
    }

    #[test]
    fn extensions_are_refused() {
        assert_eq!(kind("1 2"), ErrorKind::Trailing);
        assert_eq!(kind("\u{feff}1"), ErrorKind::Unexpected);
        assert_eq!(kind("// c\n1"), ErrorKind::Unexpected);
        assert_eq!(kind(""), ErrorKind::UnexpectedEnd);
        assert_eq!(kind("nul"), ErrorKind::UnexpectedEnd);
        assert_eq!(kind("nulx"), ErrorKind::Unexpected);
        assert_eq!(kind("\u{a0}1"), ErrorKind::Unexpected);
    }

    #[test]
    fn invalid_utf8_is_refused() {
        let e = parse(b"\"a\xff\"", &Limits::default()).unwrap_err();
        assert_eq!(
            e,
            Error {
                kind: ErrorKind::InvalidUtf8,
                offset: 2
            }
        );
        assert_eq!(
            parse(b"\"\xed\xa0\x80\"", &Limits::default())
                .unwrap_err()
                .kind,
            ErrorKind::InvalidUtf8
        );
    }

    #[test]
    fn limits() {
        let small = Limits {
            max_depth: 2,
            max_bytes: 8,
        };
        assert!(parse(b"[[1]]", &small).is_ok());
        assert_eq!(
            parse(b"[[[1]]]", &small).unwrap_err().kind,
            ErrorKind::TooDeep
        );
        assert_eq!(
            parse(
                b"{\"a\":{\"b\":{}}}",
                &Limits {
                    max_depth: 2,
                    max_bytes: 100
                }
            )
            .unwrap_err()
            .kind,
            ErrorKind::TooDeep
        );
        assert_eq!(
            parse(b"\"123456789\"", &small).unwrap_err().kind,
            ErrorKind::TooLarge
        );
        // Deep input within the size limit does not exhaust the stack: it stops at the depth limit.
        let deep = "[".repeat(100_000);
        assert_eq!(p(&deep).unwrap_err().kind, ErrorKind::TooDeep);
    }

    #[test]
    fn writer_is_canonical_and_round_trips() {
        let v = Value::Object(vec![
            ("s".into(), Value::str("q\"b\\n\n\u{1}\u{1f}é")),
            ("n".into(), Value::uint(42)),
            (
                "a".into(),
                Value::Array(vec![Value::Null, Value::Bool(true), Value::Bool(false)]),
            ),
            ("o".into(), Value::Object(vec![])),
        ]);
        let text = v.to_text();
        assert_eq!(
            text,
            r#"{"s":"q\"b\\n\n\u0001\u001fé","n":42,"a":[null,true,false],"o":{}}"#
        );
        assert_eq!(p(&text).unwrap(), v);
        let mut all = String::new();
        write_string("\u{8}\u{c}\r\t/", &mut all);
        assert_eq!(all, r#""\b\f\r\t/""#);
    }
}
