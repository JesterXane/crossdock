//! `JSON` and `DOCUMENT` (CrossDB-Storage-Format, "Document values").
//!
//! JSON text is parsed by [RFC 8259](https://www.rfc-editor.org/rfc/rfc8259). A `DOCUMENT` keeps the parsed value:
//! numbers as exact decimals, objects with their members sorted by name bytes and a repeated name keeping its last
//! value, as PostgreSQL's `jsonb` does ([JSON Types](https://www.postgresql.org/docs/current/datatype-json.html)).
//! Its encoding is canonical, so equal documents have equal bytes.

use std::fmt::Write as _;

use crossdb_prims::varint;

use crate::error::{DecodeError, ValueError};
use crate::ty::MAX_NESTING;

/// A parsed JSON value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Document {
    Null,
    Bool(bool),
    /// An exact number: zero, or ±0.d1…dn × 10^exponent with d1 ≠ 0 and dn ≠ 0.
    Number(JsonNumber),
    String(String),
    Array(Vec<Document>),
    /// Members sorted by name bytes, names unique.
    Object(Vec<(String, Document)>),
}

/// An exact JSON number.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum JsonNumber {
    Zero,
    /// `digits` are ASCII, first and last not `0`.
    NonZero {
        negative: bool,
        digits: String,
        exponent: i64,
    },
}

const TAG_NULL: u8 = 0x00;
const TAG_FALSE: u8 = 0x01;
const TAG_TRUE: u8 = 0x02;
const TAG_NUMBER: u8 = 0x03;
const TAG_ZERO: u8 = 0x04;
const TAG_STRING: u8 = 0x05;
const TAG_ARRAY: u8 = 0x06;
const TAG_OBJECT: u8 = 0x07;

/// Checks that `text` is a JSON text (RFC 8259, section 2), for `JSON` values.
pub fn validate_json(text: &str) -> Result<(), ValueError> {
    Document::parse(text).map(|_| ())
}

impl Document {
    /// Parses a JSON text (RFC 8259): one value, with optional whitespace around it.
    pub fn parse(text: &str) -> Result<Document, ValueError> {
        Document::read(text, None).map(|(d, _)| d)
    }

    /// Parses a JSON text as [`Document::parse`] does, and also gives the first member name repeated in one object
    /// (CrossQL decision 25at: converting JSON text to DOCUMENT refuses a repeated member, where `parse` keeps the
    /// last value, as PostgreSQL's jsonb does).
    pub fn parse_unique(text: &str) -> Result<(Document, Option<String>), ValueError> {
        Document::read(text, Some(None))
    }

    fn read(
        text: &str,
        repeated: Option<Option<String>>,
    ) -> Result<(Document, Option<String>), ValueError> {
        let mut p = Parser {
            s: text.as_bytes(),
            at: 0,
            text,
            repeated,
        };
        p.ws();
        let v = p.value(0)?;
        p.ws();
        if p.at != p.s.len() {
            return Err(p.err("unexpected text after the JSON value"));
        }
        Ok((v, p.repeated.flatten()))
    }

    /// The canonical bytes.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Document::Null => out.push(TAG_NULL),
            Document::Bool(false) => out.push(TAG_FALSE),
            Document::Bool(true) => out.push(TAG_TRUE),
            Document::Number(JsonNumber::Zero) => out.push(TAG_ZERO),
            Document::Number(JsonNumber::NonZero {
                negative,
                digits,
                exponent,
            }) => {
                out.push(TAG_NUMBER);
                out.push(*negative as u8);
                varint::encode_to_vec(digits.len() as u64, out);
                varint::encode_signed_to_vec(*exponent, out);
                out.extend_from_slice(digits.as_bytes());
            }
            Document::String(s) => {
                out.push(TAG_STRING);
                varint::encode_to_vec(s.len() as u64, out);
                out.extend_from_slice(s.as_bytes());
            }
            Document::Array(items) => {
                out.push(TAG_ARRAY);
                varint::encode_to_vec(items.len() as u64, out);
                for item in items {
                    item.encode(out);
                }
            }
            Document::Object(members) => {
                out.push(TAG_OBJECT);
                varint::encode_to_vec(members.len() as u64, out);
                for (name, v) in members {
                    varint::encode_to_vec(name.len() as u64, out);
                    out.extend_from_slice(name.as_bytes());
                    v.encode(out);
                }
            }
        }
    }

    /// Decodes a whole document from `input` (`base` is its offset, for errors). Rejects every non-canonical form.
    pub fn decode(input: &[u8], base: usize) -> Result<Document, DecodeError> {
        let mut d = Decoder {
            s: input,
            at: 0,
            base,
        };
        let v = d.node(0)?;
        if d.at != input.len() {
            return Err(DecodeError::new(
                base + d.at,
                "document",
                "bytes left after the root node",
            ));
        }
        Ok(v)
    }

    /// The canonical text: compact JSON, members in stored order, numbers in their canonical form
    /// ([`JsonNumber::to_text`]).
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        self.write_text(&mut out);
        out
    }

    fn write_text(&self, out: &mut String) {
        match self {
            Document::Null => out.push_str("null"),
            Document::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Document::Number(n) => out.push_str(&n.to_text()),
            Document::String(s) => write_json_string(s, out),
            Document::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_text(out);
                }
                out.push(']');
            }
            Document::Object(members) => {
                out.push('{');
                for (i, (name, v)) in members.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(name, out);
                    out.push(':');
                    v.write_text(out);
                }
                out.push('}');
            }
        }
    }
}

impl JsonNumber {
    /// The canonical text, with ECMAScript's `Number::toString` layout (ECMA-262, section 6.1.6.1.20): with the
    /// value 0.d1…dn × 10^e, plain digits when −6 < e ≤ 21, otherwise `d1.d2…dne±(e−1)`.
    pub fn to_text(&self) -> String {
        let JsonNumber::NonZero {
            negative,
            digits,
            exponent,
        } = self
        else {
            return "0".to_owned();
        };
        let mut out = String::new();
        if *negative {
            out.push('-');
        }
        let n = digits.len() as i64;
        let e = *exponent;
        if n <= e && e <= 21 {
            out.push_str(digits);
            out.extend(std::iter::repeat_n('0', (e - n) as usize));
        } else if 0 < e && e <= 21 {
            out.push_str(&digits[..e as usize]);
            out.push('.');
            out.push_str(&digits[e as usize..]);
        } else if -6 < e && e <= 0 {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', (-e) as usize));
            out.push_str(digits);
        } else {
            out.push_str(&digits[..1]);
            if n > 1 {
                out.push('.');
                out.push_str(&digits[1..]);
            }
            let _ = write!(
                out,
                "e{}{}",
                if e > 0 { "+" } else { "-" },
                (e - 1).unsigned_abs()
            );
        }
        out
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
    text: &'a str,
    /// Set by [`Document::parse_unique`]: the first member name found twice in one object.
    repeated: Option<Option<String>>,
}

impl Parser<'_> {
    fn err(&self, reason: &'static str) -> ValueError {
        ValueError::Parse {
            ty: "JSON",
            text: self.text.to_owned(),
            reason,
        }
    }

    /// RFC 8259 section 2: whitespace is space, tab, line feed and carriage return.
    fn ws(&mut self) {
        while self.at < self.s.len() && matches!(self.s[self.at], b' ' | b'\t' | b'\n' | b'\r') {
            self.at += 1;
        }
    }

    fn lit(&mut self, word: &[u8], v: Document) -> Result<Document, ValueError> {
        if self.s[self.at..].starts_with(word) {
            self.at += word.len();
            Ok(v)
        } else {
            Err(self.err("invalid literal"))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Document, ValueError> {
        if depth > MAX_NESTING {
            return Err(self.err("the JSON value is nested too deeply"));
        }
        match self.s.get(self.at) {
            None => Err(self.err("the text ends before a value")),
            Some(b'n') => self.lit(b"null", Document::Null),
            Some(b't') => self.lit(b"true", Document::Bool(true)),
            Some(b'f') => self.lit(b"false", Document::Bool(false)),
            Some(b'"') => Ok(Document::String(self.string()?)),
            Some(b'[') => {
                self.at += 1;
                self.ws();
                let mut items = Vec::new();
                if self.s.get(self.at) == Some(&b']') {
                    self.at += 1;
                    return Ok(Document::Array(items));
                }
                loop {
                    self.ws();
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    match self.s.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b']') => {
                            self.at += 1;
                            return Ok(Document::Array(items));
                        }
                        _ => return Err(self.err("expected ',' or ']'")),
                    }
                }
            }
            Some(b'{') => {
                self.at += 1;
                self.ws();
                let mut members: Vec<(String, Document)> = Vec::new();
                if self.s.get(self.at) == Some(&b'}') {
                    self.at += 1;
                    return Ok(Document::Object(members));
                }
                loop {
                    self.ws();
                    if self.s.get(self.at) != Some(&b'"') {
                        return Err(self.err("expected a member name"));
                    }
                    let name = self.string()?;
                    self.ws();
                    if self.s.get(self.at) != Some(&b':') {
                        return Err(self.err("expected ':'"));
                    }
                    self.at += 1;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    members.push((name, v));
                    self.ws();
                    match self.s.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {
                            self.at += 1;
                            break;
                        }
                        _ => return Err(self.err("expected ',' or '}'")),
                    }
                }
                // Last value wins for a repeated name (as jsonb), then sort by name bytes.
                let mut kept: Vec<(String, Document)> = Vec::with_capacity(members.len());
                for (name, v) in members.into_iter().rev() {
                    if !kept.iter().any(|(n, _)| *n == name) {
                        kept.push((name, v));
                    } else if let Some(first @ None) = &mut self.repeated {
                        *first = Some(name);
                    }
                }
                kept.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
                Ok(Document::Object(kept))
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err("unexpected character")),
        }
    }

    fn hex4(&mut self) -> Result<u32, ValueError> {
        let h = self
            .s
            .get(self.at..self.at + 4)
            .ok_or_else(|| self.err("short \\u escape"))?;
        let mut v = 0;
        for &b in h {
            v = v * 16
                + (b as char)
                    .to_digit(16)
                    .ok_or_else(|| self.err("bad \\u escape"))?;
        }
        self.at += 4;
        Ok(v)
    }

    /// RFC 8259 section 7: a string; unpaired surrogate escapes are rejected, because a `TEXT` value is valid UTF-8.
    fn string(&mut self) -> Result<String, ValueError> {
        self.at += 1; // opening quote
        let mut out = String::new();
        loop {
            let start = self.at;
            while self.at < self.s.len()
                && !matches!(self.s[self.at], b'"' | b'\\')
                && self.s[self.at] >= 0x20
            {
                self.at += 1;
            }
            out.push_str(&self.text[start..self.at]);
            match self.s.get(self.at) {
                None => return Err(self.err("the string is not closed")),
                Some(b'"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.at += 1;
                    let c = *self
                        .s
                        .get(self.at)
                        .ok_or_else(|| self.err("the string ends in an escape"))?;
                    self.at += 1;
                    match c {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let cp = if (0xD800..0xDC00).contains(&hi) {
                                if self.s.get(self.at..self.at + 2) != Some(b"\\u") {
                                    return Err(self.err("an unpaired surrogate escape"));
                                }
                                self.at += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(self.err("an unpaired surrogate escape"));
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return Err(self.err("an unpaired surrogate escape"));
                            } else {
                                hi
                            };
                            out.push(char::from_u32(cp).ok_or_else(|| self.err("bad \\u escape"))?);
                        }
                        _ => return Err(self.err("unknown escape")),
                    }
                }
                Some(_) => return Err(self.err("a control character must be escaped in a string")),
            }
        }
    }

    /// RFC 8259 section 6: `-? int frac? exp?`, kept exactly.
    fn number(&mut self) -> Result<Document, ValueError> {
        let negative = self.s[self.at] == b'-';
        if negative {
            self.at += 1;
        }
        let int_start = self.at;
        match self.s.get(self.at) {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                while self.s.get(self.at).is_some_and(u8::is_ascii_digit) {
                    self.at += 1;
                }
            }
            _ => return Err(self.err("a number needs digits")),
        }
        let int_digits = &self.text[int_start..self.at];
        let mut frac_digits = "";
        if self.s.get(self.at) == Some(&b'.') {
            self.at += 1;
            let start = self.at;
            while self.s.get(self.at).is_some_and(u8::is_ascii_digit) {
                self.at += 1;
            }
            if start == self.at {
                return Err(self.err("a fraction needs digits"));
            }
            frac_digits = &self.text[start..self.at];
        }
        let mut exp: i64 = 0;
        if matches!(self.s.get(self.at), Some(b'e' | b'E')) {
            self.at += 1;
            let neg = match self.s.get(self.at) {
                Some(b'-') => {
                    self.at += 1;
                    true
                }
                Some(b'+') => {
                    self.at += 1;
                    false
                }
                _ => false,
            };
            let start = self.at;
            while self.s.get(self.at).is_some_and(u8::is_ascii_digit) {
                let d = (self.s[self.at] - b'0') as i64;
                exp = exp
                    .checked_mul(10)
                    .and_then(|e| e.checked_add(d))
                    .ok_or_else(|| self.err("the exponent is too large"))?;
                self.at += 1;
            }
            if start == self.at {
                return Err(self.err("an exponent needs digits"));
            }
            if neg {
                exp = -exp;
            }
        }
        // value = 0.(int frac) × 10^(len(int) + exp), then strip zeros.
        let all: String = format!("{int_digits}{frac_digits}");
        let lead = all.bytes().take_while(|&b| b == b'0').count();
        if lead == all.len() {
            return Ok(Document::Number(JsonNumber::Zero));
        }
        let digits = all[lead..].trim_end_matches('0').to_owned();
        let exponent = (int_digits.len() as i64 - lead as i64)
            .checked_add(exp)
            .ok_or_else(|| self.err("the exponent is too large"))?;
        Ok(Document::Number(JsonNumber::NonZero {
            negative,
            digits,
            exponent,
        }))
    }
}

struct Decoder<'a> {
    s: &'a [u8],
    at: usize,
    base: usize,
}

impl Decoder<'_> {
    fn err(&self, at: usize, problem: impl Into<String>) -> DecodeError {
        DecodeError::new(self.base + at, "document", problem)
    }

    fn varint(&mut self) -> Result<u64, DecodeError> {
        let (v, n) = varint::decode(&self.s[self.at..])
            .map_err(|e| self.err(self.at, format!("length: {e}")))?;
        self.at += n;
        Ok(v)
    }

    fn bytes(&mut self, len: u64) -> Result<&[u8], DecodeError> {
        let len = usize::try_from(len)
            .ok()
            .filter(|&l| l <= self.s.len() - self.at);
        let len = len.ok_or_else(|| self.err(self.at, "a length runs past the input"))?;
        let b = &self.s[self.at..self.at + len];
        self.at += len;
        Ok(b)
    }

    fn utf8(&mut self, len: u64) -> Result<String, DecodeError> {
        let at = self.at;
        let b = self.bytes(len)?;
        std::str::from_utf8(b)
            .map(str::to_owned)
            .map_err(|_| self.err(at, "a string is not valid UTF-8"))
    }

    /// A count that can't be larger than the bytes left (every node is at least one byte), so a hostile count can't
    /// make the decoder reserve memory it was not given.
    fn count(&mut self) -> Result<usize, DecodeError> {
        let at = self.at;
        let n = self.varint()?;
        usize::try_from(n)
            .ok()
            .filter(|&n| n <= self.s.len() - self.at)
            .ok_or_else(|| self.err(at, "a count is larger than the bytes left"))
    }

    fn node(&mut self, depth: usize) -> Result<Document, DecodeError> {
        if depth > MAX_NESTING {
            return Err(self.err(self.at, "the document is nested too deeply"));
        }
        let at = self.at;
        let tag = *self
            .s
            .get(at)
            .ok_or_else(|| self.err(at, "the input ends before a node"))?;
        self.at += 1;
        Ok(match tag {
            TAG_NULL => Document::Null,
            TAG_FALSE => Document::Bool(false),
            TAG_TRUE => Document::Bool(true),
            TAG_ZERO => Document::Number(JsonNumber::Zero),
            TAG_NUMBER => {
                let sign_at = self.at;
                let negative = match self.s.get(sign_at) {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Err(self.err(sign_at, "a number's sign byte is not 0 or 1")),
                };
                self.at += 1;
                let n_at = self.at;
                let n = self.varint()?;
                if n == 0 {
                    return Err(self.err(n_at, "a non-zero number has no digits"));
                }
                let e_at = self.at;
                let (exponent, len) = varint::decode_signed(&self.s[self.at..])
                    .map_err(|e| self.err(e_at, format!("exponent: {e}")))?;
                self.at += len;
                let d_at = self.at;
                let digits = self.bytes(n)?;
                if !digits.iter().all(u8::is_ascii_digit)
                    || digits[0] == b'0'
                    || digits[digits.len() - 1] == b'0'
                {
                    return Err(self.err(d_at, "a number's digits are not canonical"));
                }
                let digits = String::from_utf8(digits.to_vec()).expect("ASCII digits");
                Document::Number(JsonNumber::NonZero {
                    negative,
                    digits,
                    exponent,
                })
            }
            TAG_STRING => {
                let n = self.varint()?;
                Document::String(self.utf8(n)?)
            }
            TAG_ARRAY => {
                let n = self.count()?;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(self.node(depth + 1)?);
                }
                Document::Array(items)
            }
            TAG_OBJECT => {
                let n = self.count()?;
                let mut members: Vec<(String, Document)> = Vec::with_capacity(n);
                for _ in 0..n {
                    let name_at = self.at;
                    let len = self.varint()?;
                    let name = self.utf8(len)?;
                    if members
                        .last()
                        .is_some_and(|(prev, _)| prev.as_bytes() >= name.as_bytes())
                    {
                        return Err(self.err(name_at, "member names are not sorted and unique"));
                    }
                    let v = self.node(depth + 1)?;
                    members.push((name, v));
                }
                Document::Object(members)
            }
            _ => return Err(self.err(at, format!("node tag {tag:#04x} is not valid"))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(text: &str) -> String {
        let d = Document::parse(text).unwrap();
        let mut b = Vec::new();
        d.encode(&mut b);
        assert_eq!(Document::decode(&b, 0).unwrap(), d, "{text}");
        d.to_text()
    }

    #[test]
    fn documents_round_trip_to_canonical_text() {
        assert_eq!(
            round(r#" {"b": 1, "a": [true, false, null], "b": "x"} "#),
            r#"{"a":[true,false,null],"b":"x"}"#
        );
        assert_eq!(round("0"), "0");
        assert_eq!(round("-0.0e5"), "0");
        assert_eq!(round("12.50"), "12.5");
        assert_eq!(round("1e20"), "100000000000000000000");
        assert_eq!(round("1e21"), "1e+21"); // ECMAScript: (1e21).toString() is "1e+21"
        assert_eq!(round("1e22"), "1e+22");
        assert_eq!(round("0.000001"), "0.000001");
        assert_eq!(round("0.0000001"), "1e-7");
        assert_eq!(round("-123.456e-2"), "-1.23456");
        assert_eq!(
            round("123456789012345678901234567890.5"),
            "1.234567890123456789012345678905e+29"
        );
        assert_eq!(round(r#""a\u00e9\ud83d\ude00\n\"""#), "\"aé😀\\n\\\"\"");
        assert_eq!(round("[]"), "[]");
        assert_eq!(round("{}"), "{}");
    }

    #[test]
    fn numbers_compare_by_value() {
        assert_eq!(
            Document::parse("1.0").unwrap(),
            Document::parse("1").unwrap()
        );
        assert_eq!(
            Document::parse("100").unwrap(),
            Document::parse("1e2").unwrap()
        );
        assert_ne!(
            Document::parse("1").unwrap(),
            Document::parse("-1").unwrap()
        );
    }

    #[test]
    fn invalid_json_is_rejected() {
        for bad in [
            "",
            "01",
            "1.",
            ".5",
            "+1",
            "1e",
            "[1,]",
            "{\"a\"}",
            "{a:1}",
            "tru",
            "\"\\ud800\"",
            "\"\u{1}\"",
            "1 2",
            "NaN",
            "[",
            "\"abc",
        ] {
            assert!(Document::parse(bad).is_err(), "{bad:?}");
        }
        let deep = "[".repeat(100) + &"]".repeat(100);
        assert!(Document::parse(&deep).is_err());
    }

    #[test]
    fn non_canonical_bytes_are_rejected() {
        let cases: [&[u8]; 8] = [
            &[0x08],                                           // unknown tag
            &[0x03, 0x00, 0x01, 0x00, b'0'],                   // digit 0
            &[0x03, 0x00, 0x00, 0x00],                         // no digits
            &[0x03, 0x02, 0x01, 0x00, b'1'],                   // sign 2
            &[0x07, 0x02, 0x01, b'b', 0x00, 0x01, b'a', 0x00], // unsorted names
            &[0x06, 0xFF, 0xFF, 0xFF, 0x0F],                   // huge count
            &[0x05, 0x01, 0xFF],                               // invalid UTF-8
            &[0x00, 0x00],                                     // trailing bytes
        ];
        for c in cases {
            assert!(Document::decode(c, 0).is_err(), "{c:?}");
        }
    }
}
