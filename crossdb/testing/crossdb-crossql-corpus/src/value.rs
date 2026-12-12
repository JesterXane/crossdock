//! The value notation of `crossql-corpus/1` (wiki: CrossDB-CrossQL-Corpus-Format, "Value notation"): reading,
//! writing and the canonical-form checks.
#![forbid(unsafe_code)]

use std::fmt;

use crate::json;

/// The deepest nesting of values (`PATH(NODE(..., PATH(...)))`) and of JSON in documents.
pub const MAX_DEPTH: usize = 64;

/// The type keywords of typed literals.
pub const TYPED: [&str; 7] = [
    "DATE",
    "TIME",
    "TIMESTAMP",
    "TIMESTAMPTZ",
    "INTERVAL",
    "UUID",
    "HIERARCHY",
];

/// The type keywords that version 2 adds for typed number and boolean literals (wiki:
/// CrossDB-CrossQL-Corpus-Format, "Version 2"). `DECIMAL` is followed by `(<p>,<s>)`.
pub const TYPED_V2: [&str; 19] = [
    "INT8", "INT16", "INT32", "INT64", "INT128", "INT256", "UINT8", "UINT16", "UINT32", "UINT64",
    "UINT128", "UINT256", "FLOAT16", "FLOAT32", "FLOAT64", "FLOAT128", "FLOAT256", "BOOLEAN",
    "DECIMAL",
];

/// An identifier: regular (`[A-Za-z_][A-Za-z0-9_]*`) or `"`-delimited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ident {
    Regular(String),
    Delimited(String),
}

impl fmt::Display for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ident::Regular(s) => f.write_str(s),
            Ident::Delimited(s) => write!(f, "\"{}\"", s.replace('"', "\"\"")),
        }
    }
}

/// A value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Bool(bool),
    /// An exact number, as written.
    Exact(String),
    /// An approximate number, as written.
    Approx(String),
    Text(String),
    /// A typed literal: the type keyword and its text.
    Typed(String, String),
    /// Binary, as uppercase hex digits.
    Binary(String),
    /// A JSON text.
    Document(String),
    Node {
        graph: Ident,
        label: Ident,
        key: Box<Value>,
    },
    Edge {
        graph: Ident,
        label: Ident,
        key: Box<Value>,
    },
    Path(Vec<Value>),
}

/// A problem reading a value: a char offset in the text being read, and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueError {
    pub at: usize,
    pub message: String,
}

fn text_needs_unicode_form(s: &str) -> bool {
    s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7F)
}

fn write_text(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    if !text_needs_unicode_form(s) {
        return write!(f, "'{}'", s.replace('\'', "''"));
    }
    f.write_str("U&'")?;
    for c in s.chars() {
        let cp = c as u32;
        if cp < 0x20 || cp == 0x7F || c == '\\' {
            if cp <= 0xFFFF {
                write!(f, "\\{cp:04X}")?;
            } else {
                write!(f, "\\+{cp:06X}")?;
            }
        } else if c == '\'' {
            f.write_str("''")?;
        } else {
            write!(f, "{c}")?;
        }
    }
    f.write_str("'")
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Bool(true) => f.write_str("TRUE"),
            Value::Bool(false) => f.write_str("FALSE"),
            Value::Exact(s) | Value::Approx(s) => f.write_str(s),
            Value::Text(s) => write_text(f, s),
            Value::Typed(k, s) => {
                write!(f, "{k} ")?;
                write_text(f, s)
            }
            Value::Binary(h) => write!(f, "X'{h}'"),
            Value::Document(j) => {
                f.write_str("DOCUMENT ")?;
                write_text(f, j)
            }
            Value::Node { graph, label, key } => write!(f, "NODE({graph}, {label}, {key})"),
            Value::Edge { graph, label, key } => write!(f, "EDGE({graph}, {label}, {key})"),
            Value::Path(items) => {
                f.write_str("PATH(")?;
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{v}")?;
                }
                f.write_str(")")
            }
        }
    }
}

/// A scanner over one line of a corpus file, shared by values and the other fields that use identifiers.
pub struct Scan<'a> {
    pub s: &'a [char],
    pub i: usize,
    /// Accepts version 2's typed number and boolean literals.
    pub v2: bool,
}

impl<'a> Scan<'a> {
    pub fn new(s: &'a [char]) -> Scan<'a> {
        Scan { s, i: 0, v2: false }
    }

    /// A scanner that reads the value notation of the file's `version` (1 or 2).
    pub fn versioned(s: &'a [char], version: u8) -> Scan<'a> {
        Scan {
            s,
            i: 0,
            v2: version >= 2,
        }
    }

    pub fn done(&self) -> bool {
        self.i >= self.s.len()
    }

    pub fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    pub fn fail<T>(&self, message: impl Into<String>) -> Result<T, ValueError> {
        Err(ValueError {
            at: self.i,
            message: message.into(),
        })
    }

    pub fn eat(&mut self, lit: &str) -> bool {
        let t: Vec<char> = lit.chars().collect();
        if self.s[self.i..].starts_with(&t) {
            self.i += t.len();
            true
        } else {
            false
        }
    }

    pub fn expect(&mut self, lit: &str) -> Result<(), ValueError> {
        if self.eat(lit) {
            Ok(())
        } else {
            self.fail(format!("expected {lit:?}"))
        }
    }

    fn word(&mut self) -> String {
        let start = self.i;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            self.i += 1;
        }
        self.s[start..self.i].iter().collect()
    }

    /// An identifier: regular or `"`-delimited (with `""` for a quote, non-empty).
    pub fn ident(&mut self) -> Result<Ident, ValueError> {
        if self.eat("\"") {
            let mut out = String::new();
            loop {
                match self.peek() {
                    None => return self.fail("unterminated delimited identifier"),
                    Some('"') if self.s.get(self.i + 1) == Some(&'"') => {
                        out.push('"');
                        self.i += 2;
                    }
                    Some('"') => {
                        self.i += 1;
                        break;
                    }
                    Some(c) => {
                        out.push(c);
                        self.i += 1;
                    }
                }
            }
            if out.is_empty() {
                return self.fail("empty delimited identifier");
            }
            // Canonical: a delimited identifier is used only when the regular form can't be.
            if is_regular(&out) {
                return self.fail(format!("write {out} without quotes"));
            }
            return Ok(Ident::Delimited(out));
        }
        let start = self.i;
        let w = self.word();
        if !is_regular(&w) {
            self.i = start;
            return self.fail("expected an identifier");
        }
        Ok(Ident::Regular(w))
    }

    /// A text value: `'...'` or `U&'...'`, in canonical form.
    pub fn text(&mut self) -> Result<String, ValueError> {
        let start = self.i;
        let unicode = self.eat("U&'");
        if !unicode && !self.eat("'") {
            return self.fail("expected a text value");
        }
        let mut out = String::new();
        let mut escaped_any = false;
        loop {
            match self.peek() {
                None => return self.fail("unterminated text"),
                Some('\'') if self.s.get(self.i + 1) == Some(&'\'') => {
                    out.push('\'');
                    self.i += 2;
                }
                Some('\'') => {
                    self.i += 1;
                    break;
                }
                Some('\\') if unicode => {
                    let at = self.i;
                    self.i += 1;
                    let six = self.eat("+");
                    let n = if six { 6 } else { 4 };
                    let digits: String = self
                        .s
                        .get(self.i..self.i + n)
                        .unwrap_or(&[])
                        .iter()
                        .collect();
                    if digits.len() != n
                        || !digits
                            .chars()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
                    {
                        self.i = at;
                        return self.fail("expected \\XXXX or \\+XXXXXX with uppercase hex digits");
                    }
                    self.i += n;
                    let cp = u32::from_str_radix(&digits, 16).unwrap_or(u32::MAX);
                    let Some(c) = char::from_u32(cp) else {
                        self.i = at;
                        return self.fail("escape is not a Unicode scalar value");
                    };
                    if (cp <= 0xFFFF) == six || !(cp < 0x20 || cp == 0x7F || c == '\\') {
                        self.i = at;
                        return self.fail("not the canonical escape for this character");
                    }
                    escaped_any = true;
                    out.push(c);
                }
                Some(c) => {
                    if unicode && ((c as u32) < 0x20 || c as u32 == 0x7F) {
                        return self.fail("control character must be escaped");
                    }
                    if !unicode && ((c as u32) < 0x20 || c as u32 == 0x7F) {
                        return self.fail("control character: use the U&'...' form");
                    }
                    out.push(c);
                    self.i += 1;
                }
            }
        }
        if unicode && (!text_needs_unicode_form(&out) || !escaped_any) {
            self.i = start;
            return self.fail("U&'...' is only for text with control characters");
        }
        Ok(out)
    }

    pub fn value(&mut self, depth: usize) -> Result<Value, ValueError> {
        if depth >= MAX_DEPTH {
            return self.fail("values nested too deep");
        }
        let start = self.i;
        match self.peek() {
            Some('\'') => return Ok(Value::Text(self.text()?)),
            Some('-' | '0'..='9') => return self.number(),
            None => return self.fail("expected a value"),
            _ => {}
        }
        if self.s[self.i..].starts_with(&['U', '&', '\'']) {
            return Ok(Value::Text(self.text()?));
        }
        if self.s[self.i..].starts_with(&['X', '\'']) {
            self.i += 2;
            let h_start = self.i;
            while self
                .peek()
                .is_some_and(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))
            {
                self.i += 1;
            }
            let h: String = self.s[h_start..self.i].iter().collect();
            if !self.eat("'") || !h.len().is_multiple_of(2) {
                return self.fail("expected an even number of uppercase hex digits and '");
            }
            return Ok(Value::Binary(h));
        }
        let w = self.word();
        let v = match w.as_str() {
            "NULL" => Value::Null,
            "TRUE" => Value::Bool(true),
            "FALSE" => Value::Bool(false),
            "NaN" | "Infinity" => Value::Approx(w),
            "DOCUMENT" => {
                self.expect(" ")?;
                let at = self.i;
                let j = self.text()?;
                if let Err(e) = json::validate(&j) {
                    self.i = at;
                    return self.fail(format!("not a JSON text at byte {}: {}", e.at, e.message));
                }
                Value::Document(j)
            }
            "NODE" | "EDGE" => {
                self.expect("(")?;
                let graph = self.ident()?;
                self.expect(", ")?;
                let label = self.ident()?;
                self.expect(", ")?;
                let key = Box::new(self.value(depth + 1)?);
                self.expect(")")?;
                if w == "NODE" {
                    Value::Node { graph, label, key }
                } else {
                    Value::Edge { graph, label, key }
                }
            }
            "PATH" => {
                self.expect("(")?;
                let mut items = vec![self.value(depth + 1)?];
                while self.eat(", ") {
                    items.push(self.value(depth + 1)?);
                }
                self.expect(")")?;
                let shape_ok = items.len() % 2 == 1
                    && items.iter().enumerate().all(|(i, v)| {
                        if i % 2 == 0 {
                            matches!(v, Value::Node { .. })
                        } else {
                            matches!(v, Value::Edge { .. })
                        }
                    });
                if !shape_ok {
                    self.i = start;
                    return self
                        .fail("a PATH alternates NODE and EDGE, starting and ending with a NODE");
                }
                Value::Path(items)
            }
            k if self.v2 && TYPED_V2.contains(&k) => {
                let mut kind = w.clone();
                if k == "DECIMAL" {
                    let p_start = self.i;
                    self.expect("(")?;
                    let p = self.digits();
                    self.expect(",")?;
                    let sc = self.digits();
                    self.expect(")")?;
                    if p.is_empty() || sc.is_empty() {
                        self.i = p_start;
                        return self.fail("DECIMAL is written DECIMAL(<p>,<s>)");
                    }
                    kind = format!("DECIMAL({p},{sc})");
                }
                self.expect(" ")?;
                let at = self.i;
                let t = self.text()?;
                if let Err(m) = check_typed_number(&kind, &t) {
                    self.i = at;
                    return self.fail(m);
                }
                Value::Typed(kind, t)
            }
            k if TYPED.contains(&k) => {
                self.expect(" ")?;
                let at = self.i;
                let t = self.text()?;
                if let Err(m) = check_typed(k, &t) {
                    self.i = at;
                    return self.fail(m);
                }
                Value::Typed(w, t)
            }
            _ => {
                self.i = start;
                return self.fail("expected a value");
            }
        };
        Ok(v)
    }

    /// Decimal digits with no leading zero (a single `0` is allowed).
    fn digits(&mut self) -> String {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let d: String = self.s[start..self.i].iter().collect();
        if d.len() > 1 && d.starts_with('0') {
            return String::new();
        }
        d
    }

    fn number(&mut self) -> Result<Value, ValueError> {
        let start = self.i;
        if self.eat("-Infinity") {
            return Ok(Value::Approx("-Infinity".into()));
        }
        let neg = self.eat("-");
        let int_start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        let int: String = self.s[int_start..self.i].iter().collect();
        let mut frac = String::new();
        if self.eat(".") {
            let f_start = self.i;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
            frac = self.s[f_start..self.i].iter().collect();
            if frac.is_empty() {
                return self.fail("expected a digit after '.'");
            }
        }
        if int.is_empty() || (int.len() > 1 && int.starts_with('0')) {
            self.i = start;
            return self.fail("expected digits without leading zeros");
        }
        let all_zero = int.chars().chain(frac.chars()).all(|c| c == '0');
        if self.eat("E") {
            let e_neg = self.eat("-");
            let e_start = self.i;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
            let exp: String = self.s[e_start..self.i].iter().collect();
            // Normalized scientific form: one non-zero digit before the point (or exactly 0E0), no trailing
            // fraction zeros, an exponent without leading zeros or a '+' (and not -0).
            let ok_exp =
                !exp.is_empty() && (exp == "0" || !exp.starts_with('0')) && !(e_neg && exp == "0");
            let ok_mant = if all_zero {
                int == "0" && frac.is_empty() && exp == "0"
            } else {
                int.len() == 1 && int != "0" && !frac.ends_with('0')
            };
            if !ok_exp || !ok_mant {
                self.i = start;
                return self.fail(
                    "approximate numbers are written in normalized scientific form, like 1.5E-3",
                );
            }
            let s: String = self.s[start..self.i].iter().collect();
            let _ = neg;
            return Ok(Value::Approx(s));
        }
        if neg && all_zero {
            self.i = start;
            return self.fail("an exact zero has no sign");
        }
        Ok(Value::Exact(self.s[start..self.i].iter().collect()))
    }
}

/// `[A-Za-z_][A-Za-z0-9_]*`
pub fn is_regular(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn check_typed(kind: &str, t: &str) -> Result<(), String> {
    if t.is_empty() {
        return Err(format!("{kind} needs a non-empty text"));
    }
    match kind {
        "DATE" => {
            let b = t.as_bytes();
            let ok = b.len() == 10
                && b[4] == b'-'
                && b[7] == b'-'
                && b.iter()
                    .enumerate()
                    .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
            if !ok {
                return Err("DATE is 'YYYY-MM-DD'".into());
            }
            let y: u32 = t[0..4].parse().unwrap_or(0);
            let m: u32 = t[5..7].parse().unwrap_or(0);
            let d: u32 = t[8..10].parse().unwrap_or(0);
            let leap = (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400);
            let days = match m {
                1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
                4 | 6 | 9 | 11 => 30,
                2 if leap => 29,
                2 => 28,
                _ => 0,
            };
            if y == 0 || d == 0 || d > days {
                return Err("DATE is not a calendar date".into());
            }
            Ok(())
        }
        "UUID" => {
            let ok = t.len() == 36
                && t.char_indices().all(|(i, c)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        c == '-'
                    } else {
                        c.is_ascii_digit() || ('a'..='f').contains(&c)
                    }
                });
            if ok {
                Ok(())
            } else {
                Err("UUID is 8-4-4-4-12 lowercase hex digits".into())
            }
        }
        _ => Ok(()),
    }
}

/// A version 2 typed number or boolean: the text must be the type's canonical text (DB 23), so that each value has
/// one written form.
fn check_typed_number(kind: &str, t: &str) -> Result<(), String> {
    let ty = crossdb_types::ty::Type::parse(kind).map_err(|e| format!("{kind}: {e}"))?;
    let v = crossdb_types::value::Value::parse(&ty, t)
        .map_err(|e| format!("not a {kind} value: {e}"))?;
    let canonical = v.to_text();
    if canonical != t {
        return Err(format!(
            "{kind} values are written in canonical text: {canonical:?}"
        ));
    }
    Ok(())
}

/// Reads one whole value from `s`, in version 1's notation.
pub fn parse(s: &str) -> Result<Value, ValueError> {
    parse_versioned(s, 1)
}

/// Reads one whole value from `s`, in the notation of corpus `version` (1 or 2).
pub fn parse_versioned(s: &str, version: u8) -> Result<Value, ValueError> {
    let chars: Vec<char> = s.chars().collect();
    let mut sc = Scan::versioned(&chars, version);
    let v = sc.value(0)?;
    if !sc.done() {
        return sc.fail("text after the value");
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_round_trips() {
        for s in [
            "NULL",
            "TRUE",
            "FALSE",
            "0",
            "-12.50",
            "10231",
            "1.5E-3",
            "0E0",
            "-2E10",
            "NaN",
            "Infinity",
            "-Infinity",
            "'O''Brien'",
            "''",
            "U&'a\\000Ab'",
            "U&'\\005C\\000A'",
            "DATE '2024-02-29'",
            "UUID '0193a5b0-7c1e-7f00-8000-000000000001'",
            "HIERARCHY '/1/3/'",
            "X''",
            "X'00FF'",
            "DOCUMENT '{\"a\":[1,null],\"b\":\"it''s\"}'",
            "NODE(supply, Customer, 'C-88')",
            "EDGE(\"my graph\", SHIPS_FROM, 1)",
            "PATH(NODE(s, A, 1), EDGE(s, E, 2), NODE(s, B, 3))",
            "PATH(NODE(s, A, 1))",
        ] {
            let v = parse(s).unwrap_or_else(|e| panic!("{s}: {e:?}"));
            assert_eq!(v.to_string(), s);
        }
    }

    #[test]
    fn non_canonical_and_bad_values_are_rejected() {
        for s in [
            "null",
            "+1",
            "01",
            "-0",
            "-0.0",
            "1.",
            "15E-4",
            "1.50E2",
            "1E+2",
            "1E01",
            "0.0E0",
            "1E-0",
            "'a\nb'",
            "U&'abc'",
            "U&'\\000a'",
            "U&'\\+00000A'",
            "U&'\\0041\\000A'",
            "DATE '2023-02-29'",
            "DATE '2024-2-29'",
            "UUID '0193A5B0-7C1E-7F00-8000-000000000001'",
            "X'0'",
            "X'ff'",
            "DOCUMENT '{a:1}'",
            "NODE(supply,Customer,1)",
            "NODE(\"supply\", A, 1)",
            "PATH(NODE(s, A, 1), NODE(s, B, 2))",
            "PATH(EDGE(s, E, 1))",
            "1 2",
            "DATE ''",
        ] {
            assert!(parse(s).is_err(), "{s} was accepted");
        }
    }

    #[test]
    fn version_2_adds_typed_numbers() {
        for s in [
            "INT32 '-5'",
            "INT128 '170141183460469231731687303715884105727'",
            "UINT8 '255'",
            "FLOAT64 '1.5'",
            "BOOLEAN 'true'",
            "DECIMAL(10,2) '12.50'",
        ] {
            let v = parse_versioned(s, 2).unwrap_or_else(|e| panic!("{s}: {e:?}"));
            assert_eq!(v.to_string(), s);
            assert!(parse(s).is_err(), "{s} is version 2 only");
        }
        for s in [
            "INT8 '300'",
            "INT32 '05'",
            "BOOLEAN 'TRUE'",
            "DECIMAL(10,2) '12.5'",
            "DECIMAL(010,2) '1.00'",
            "DECIMAL '1'",
            "INT32 ''",
        ] {
            assert!(parse_versioned(s, 2).is_err(), "{s} was accepted");
        }
    }

    #[test]
    fn nesting_is_bounded() {
        let mut s = String::from("1");
        for _ in 0..MAX_DEPTH {
            s = format!("NODE(g, l, {s})");
        }
        assert_eq!(parse(&s).unwrap_err().message, "values nested too deep");
    }
}
