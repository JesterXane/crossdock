//! Types: type codes, descriptors, canonical names and the names CrossQL accepts (CrossDB-Storage-Format, "Type
//! codes"; CrossDB-CrossQL-Reference, "Types and conversions").

use std::fmt;

use crossdb_prims::varint;

use crate::error::{DecodeError, ValueError};
use crate::num::decimal::MAX_PRECISION;

/// A CrossDB type. Two types are the same exactly when their [descriptors](Type::descriptor) are equal.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    Boolean,
    Int8,
    Int16,
    Int32,
    Int64,
    Int128,
    Int256,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    UInt128,
    UInt256,
    /// `DECIMAL(p, s)`: p 1 to 38, s 0 to p.
    Decimal {
        precision: u8,
        scale: u8,
    },
    Float16,
    Float32,
    Float64,
    Float128,
    Float256,
    Text,
    Binary,
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
    IntervalYm,
    IntervalDs,
    Uuid,
    Json,
    Document,
    Hierarchy,
    Node,
    Edge,
    Path,
    /// `ARRAY` and its alias `LIST`.
    Array(Box<Type>),
    Multiset(Box<Type>),
    /// `ROW(name type, ...)`: at least one field, names unique.
    Row(Vec<(String, Type)>),
    Record,
    Any,
}

impl Type {
    /// The one-byte type code.
    pub fn code(&self) -> u8 {
        match self {
            Type::Boolean => 0x01,
            Type::Int8 => 0x02,
            Type::Int16 => 0x03,
            Type::Int32 => 0x04,
            Type::Int64 => 0x05,
            Type::Int128 => 0x06,
            Type::Int256 => 0x07,
            Type::UInt8 => 0x08,
            Type::UInt16 => 0x09,
            Type::UInt32 => 0x0A,
            Type::UInt64 => 0x0B,
            Type::UInt128 => 0x0C,
            Type::UInt256 => 0x0D,
            Type::Decimal { .. } => 0x0E,
            Type::Float16 => 0x0F,
            Type::Float32 => 0x10,
            Type::Float64 => 0x11,
            Type::Float128 => 0x12,
            Type::Float256 => 0x13,
            Type::Text => 0x14,
            Type::Binary => 0x15,
            Type::Date => 0x16,
            Type::Time => 0x17,
            Type::TimeTz => 0x18,
            Type::Timestamp => 0x19,
            Type::TimestampTz => 0x1A,
            Type::IntervalYm => 0x1B,
            Type::IntervalDs => 0x1C,
            Type::Uuid => 0x1D,
            Type::Json => 0x1E,
            Type::Document => 0x1F,
            Type::Hierarchy => 0x20,
            Type::Node => 0x21,
            Type::Edge => 0x22,
            Type::Path => 0x23,
            Type::Array(_) => 0x24,
            Type::Multiset(_) => 0x25,
            Type::Row(_) => 0x26,
            Type::Record => 0x27,
            Type::Any => 0x28,
        }
    }

    /// The width in a record's fixed part, or `None` for a variable-width type.
    pub fn fixed_width(&self) -> Option<usize> {
        Some(match self {
            Type::Boolean | Type::Int8 | Type::UInt8 => 1,
            Type::Int16 | Type::UInt16 | Type::Float16 => 2,
            Type::Int32 | Type::UInt32 | Type::Float32 | Type::Date | Type::IntervalYm => 4,
            Type::Int64
            | Type::UInt64
            | Type::Float64
            | Type::Time
            | Type::Timestamp
            | Type::IntervalDs => 8,
            Type::Int128
            | Type::UInt128
            | Type::Decimal { .. }
            | Type::Float128
            | Type::TimeTz
            | Type::TimestampTz
            | Type::Uuid => 16,
            Type::Int256 | Type::UInt256 | Type::Float256 => 32,
            _ => return None,
        })
    }

    /// Whether the type has a `row-key/1` encoding. `ANY` and `RECORD` are key-able when their values are, which is
    /// checked per value.
    pub fn is_keyable(&self) -> bool {
        match self {
            Type::Json | Type::Document => false,
            Type::Array(e) | Type::Multiset(e) => e.is_keyable(),
            Type::Row(fields) => fields.iter().all(|(_, t)| t.is_keyable()),
            _ => true,
        }
    }

    /// A value type that can't be a table column (rule 5), apart from a verbatim `DOCUMENT`/`JSON` column with a
    /// written reason, which the catalog (DB 22) checks.
    pub fn is_value_only(&self) -> bool {
        matches!(
            self,
            Type::Array(_)
                | Type::Multiset(_)
                | Type::Row(_)
                | Type::Record
                | Type::Any
                | Type::Path
                | Type::Document
        )
    }

    /// The type descriptor: the code followed by the parameters.
    pub fn descriptor(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_descriptor(&mut out);
        out
    }

    pub fn write_descriptor(&self, out: &mut Vec<u8>) {
        out.push(self.code());
        match self {
            Type::Decimal { precision, scale } => out.extend_from_slice(&[*precision, *scale]),
            Type::Array(e) | Type::Multiset(e) => e.write_descriptor(out),
            Type::Row(fields) => {
                varint::encode_to_vec(fields.len() as u64, out);
                for (name, t) in fields {
                    varint::encode_to_vec(name.len() as u64, out);
                    out.extend_from_slice(name.as_bytes());
                    t.write_descriptor(out);
                }
            }
            _ => {}
        }
    }

    /// Decodes one descriptor at the start of `input` (`base` is its offset, for errors). Returns the type and the
    /// bytes read.
    pub fn decode_descriptor(input: &[u8], base: usize) -> Result<(Type, usize), DecodeError> {
        Self::decode_descriptor_at(input, base, 0)
    }

    fn decode_descriptor_at(
        input: &[u8],
        base: usize,
        depth: usize,
    ) -> Result<(Type, usize), DecodeError> {
        const FIELD: &str = "type descriptor";
        if depth > MAX_NESTING {
            return Err(DecodeError::new(base, FIELD, "types are nested too deeply"));
        }
        let Some(&code) = input.first() else {
            return Err(DecodeError::new(
                base,
                FIELD,
                "the input ends before the type code",
            ));
        };
        let simple = match code {
            0x01 => Some(Type::Boolean),
            0x02 => Some(Type::Int8),
            0x03 => Some(Type::Int16),
            0x04 => Some(Type::Int32),
            0x05 => Some(Type::Int64),
            0x06 => Some(Type::Int128),
            0x07 => Some(Type::Int256),
            0x08 => Some(Type::UInt8),
            0x09 => Some(Type::UInt16),
            0x0A => Some(Type::UInt32),
            0x0B => Some(Type::UInt64),
            0x0C => Some(Type::UInt128),
            0x0D => Some(Type::UInt256),
            0x0F => Some(Type::Float16),
            0x10 => Some(Type::Float32),
            0x11 => Some(Type::Float64),
            0x12 => Some(Type::Float128),
            0x13 => Some(Type::Float256),
            0x14 => Some(Type::Text),
            0x15 => Some(Type::Binary),
            0x16 => Some(Type::Date),
            0x17 => Some(Type::Time),
            0x18 => Some(Type::TimeTz),
            0x19 => Some(Type::Timestamp),
            0x1A => Some(Type::TimestampTz),
            0x1B => Some(Type::IntervalYm),
            0x1C => Some(Type::IntervalDs),
            0x1D => Some(Type::Uuid),
            0x1E => Some(Type::Json),
            0x1F => Some(Type::Document),
            0x20 => Some(Type::Hierarchy),
            0x21 => Some(Type::Node),
            0x22 => Some(Type::Edge),
            0x23 => Some(Type::Path),
            0x27 => Some(Type::Record),
            0x28 => Some(Type::Any),
            _ => None,
        };
        if let Some(t) = simple {
            return Ok((t, 1));
        }
        match code {
            0x0E => {
                if input.len() < 3 {
                    return Err(DecodeError::new(
                        base + input.len(),
                        FIELD,
                        "the input ends inside DECIMAL's parameters",
                    ));
                }
                let (p, s) = (input[1], input[2]);
                if p == 0 || p > MAX_PRECISION {
                    return Err(DecodeError::new(
                        base + 1,
                        FIELD,
                        format!("DECIMAL precision {p} is not 1 to 38"),
                    ));
                }
                if s > p {
                    return Err(DecodeError::new(
                        base + 2,
                        FIELD,
                        format!("DECIMAL scale {s} is above its precision {p}"),
                    ));
                }
                Ok((
                    Type::Decimal {
                        precision: p,
                        scale: s,
                    },
                    3,
                ))
            }
            0x24 | 0x25 => {
                let (e, n) = Self::decode_descriptor_at(&input[1..], base + 1, depth + 1)?;
                let t = if code == 0x24 {
                    Type::Array(Box::new(e))
                } else {
                    Type::Multiset(Box::new(e))
                };
                Ok((t, 1 + n))
            }
            0x26 => {
                let mut at = 1;
                let (count, n) = varint::decode(&input[at..]).map_err(|e| {
                    DecodeError::new(base + at, FIELD, format!("ROW field count: {e}"))
                })?;
                at += n;
                if count == 0 {
                    return Err(DecodeError::new(
                        base + 1,
                        FIELD,
                        "a ROW type has no fields",
                    ));
                }
                let mut fields: Vec<(String, Type)> = Vec::new();
                for _ in 0..count {
                    let (len, n) = varint::decode(&input[at..]).map_err(|e| {
                        DecodeError::new(base + at, FIELD, format!("ROW field name length: {e}"))
                    })?;
                    at += n;
                    let len = usize::try_from(len)
                        .ok()
                        .filter(|&l| l <= input.len() - at)
                        .ok_or_else(|| {
                            DecodeError::new(
                                base + at,
                                FIELD,
                                "a ROW field name runs past the input",
                            )
                        })?;
                    let name = std::str::from_utf8(&input[at..at + len])
                        .map_err(|_| {
                            DecodeError::new(base + at, FIELD, "a ROW field name is not UTF-8")
                        })?
                        .to_owned();
                    if name.is_empty() || fields.iter().any(|(n, _)| *n == name) {
                        return Err(DecodeError::new(
                            base + at,
                            FIELD,
                            "ROW field names must be non-empty and unique",
                        ));
                    }
                    at += len;
                    let (t, n) = Self::decode_descriptor_at(&input[at..], base + at, depth + 1)?;
                    at += n;
                    fields.push((name, t));
                }
                Ok((Type::Row(fields), at))
            }
            _ => Err(DecodeError::new(
                base,
                FIELD,
                format!("type code {code:#04x} is reserved"),
            )),
        }
    }

    /// The canonical name, as `name()` writes it and [`Type::parse`] reads it.
    pub fn name(&self) -> String {
        self.to_string()
    }

    /// Parses a type name: the canonical names and every alias (CrossDB-CrossQL-Reference, "Types and
    /// conversions"). Keywords are case-insensitive. Length limits and precisions that are column constraints
    /// (`VARCHAR(10)`, `TIMESTAMP(3)`, `ARRAY[5]`) are accepted and not kept.
    pub fn parse(text: &str) -> Result<Type, ValueError> {
        let tokens = tokenize(text, false).map_err(|reason| parse_error(text, reason))?;
        let mut p = NameParser {
            tokens: &tokens,
            at: 0,
            prefix: false,
        };
        let t = p.ty(0).map_err(|reason| parse_error(text, reason))?;
        if p.at != tokens.len() {
            return Err(parse_error(text, "unexpected text after the type"));
        }
        Ok(t)
    }

    /// Parses a type name at the start of `text`, as an `ANY` value's text begins (`INT32 1`,
    /// `INT32 ARRAY ARRAY[1, 2]`). Returns the type and the bytes it took. The `ARRAY[n]` length form is not read
    /// here, so `ARRAY[` always starts the value.
    pub fn parse_prefix(text: &str) -> Result<(Type, usize), ValueError> {
        let tokens = tokenize(text, true).map_err(|reason| parse_error(text, reason))?;
        let mut p = NameParser {
            tokens: &tokens,
            at: 0,
            prefix: true,
        };
        let t = p.ty(0).map_err(|reason| parse_error(text, reason))?;
        let end = if p.at == 0 { 0 } else { tokens[p.at - 1].1 };
        Ok((t, end))
    }
}

/// The deepest nesting of types or values a decoder accepts, so hostile input can't exhaust the stack.
pub const MAX_NESTING: usize = 64;

fn parse_error(text: &str, reason: &'static str) -> ValueError {
    ValueError::Parse {
        ty: "type name",
        text: text.to_owned(),
        reason,
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Type::Boolean => "BOOLEAN",
            Type::Int8 => "INT8",
            Type::Int16 => "INT16",
            Type::Int32 => "INT32",
            Type::Int64 => "INT64",
            Type::Int128 => "INT128",
            Type::Int256 => "INT256",
            Type::UInt8 => "UINT8",
            Type::UInt16 => "UINT16",
            Type::UInt32 => "UINT32",
            Type::UInt64 => "UINT64",
            Type::UInt128 => "UINT128",
            Type::UInt256 => "UINT256",
            Type::Decimal { precision, scale } => {
                return write!(f, "DECIMAL({precision}, {scale})");
            }
            Type::Float16 => "FLOAT16",
            Type::Float32 => "FLOAT32",
            Type::Float64 => "FLOAT64",
            Type::Float128 => "FLOAT128",
            Type::Float256 => "FLOAT256",
            Type::Text => "TEXT",
            Type::Binary => "BINARY",
            Type::Date => "DATE",
            Type::Time => "TIME",
            Type::TimeTz => "TIME WITH TIME ZONE",
            Type::Timestamp => "TIMESTAMP",
            Type::TimestampTz => "TIMESTAMP WITH TIME ZONE",
            Type::IntervalYm => "INTERVAL YEAR TO MONTH",
            Type::IntervalDs => "INTERVAL DAY TO SECOND",
            Type::Uuid => "UUID",
            Type::Json => "JSON",
            Type::Document => "DOCUMENT",
            Type::Hierarchy => "HIERARCHY",
            Type::Node => "NODE",
            Type::Edge => "EDGE",
            Type::Path => "PATH",
            Type::Array(e) => return write!(f, "{e} ARRAY"),
            Type::Multiset(e) => return write!(f, "{e} MULTISET"),
            Type::Row(fields) => {
                write!(f, "ROW(")?;
                for (i, (name, t)) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{name} {t}")?;
                }
                return write!(f, ")");
            }
            Type::Record => "RECORD",
            Type::Any => "ANY",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Word(String),
    Number(u64),
    Punct(char),
}

/// Splits a type name into tokens, each with the byte offset where it ends. With `prefix`, stops quietly at the
/// first character that can't be part of a type name.
fn tokenize(text: &str, prefix: bool) -> Result<Vec<(Tok, usize)>, &'static str> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some(&(i, c)) = chars.peek() {
        if c.is_ascii_whitespace() {
            chars.next();
        } else if c.is_alphabetic() || c == '_' {
            let mut end = i;
            while let Some(&(j, d)) = chars.peek() {
                if d.is_alphanumeric() || d == '_' {
                    end = j + d.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            out.push((Tok::Word(text[i..end].to_owned()), end));
        } else if c.is_ascii_digit() {
            let mut n: u64 = 0;
            let mut end = i;
            let mut too_large = false;
            while let Some(&(j, d)) = chars.peek() {
                if let Some(v) = d.to_digit(10) {
                    match n.checked_mul(10).and_then(|n| n.checked_add(v as u64)) {
                        Some(m) => n = m,
                        None => too_large = true,
                    }
                    end = j + 1;
                    chars.next();
                } else {
                    break;
                }
            }
            if too_large {
                if prefix {
                    break;
                }
                return Err("a number is too large");
            }
            out.push((Tok::Number(n), end));
        } else if "(),<>[]".contains(c) {
            out.push((Tok::Punct(c), i + 1));
            chars.next();
        } else if prefix {
            break;
        } else {
            return Err("unexpected character");
        }
    }
    Ok(out)
}

struct NameParser<'a> {
    tokens: &'a [(Tok, usize)],
    at: usize,
    /// Reading the type at the start of an `ANY` value's text: `ARRAY[` starts the value.
    prefix: bool,
}

impl NameParser<'_> {
    fn peek_word(&self, k: usize) -> Option<String> {
        match self.tokens.get(self.at + k).map(|t| &t.0) {
            Some(Tok::Word(w)) => Some(w.to_ascii_uppercase()),
            _ => None,
        }
    }

    fn eat_word(&mut self, w: &str) -> bool {
        if self.peek_word(0).as_deref() == Some(w) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn eat_punct(&mut self, c: char) -> bool {
        if self.tokens.get(self.at).map(|t| &t.0) == Some(&Tok::Punct(c)) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, c: char) -> Result<(), &'static str> {
        if self.eat_punct(c) {
            Ok(())
        } else {
            Err("expected punctuation in the type name")
        }
    }

    fn number(&mut self) -> Result<u64, &'static str> {
        match self.tokens.get(self.at).map(|t| &t.0) {
            Some(Tok::Number(n)) => {
                self.at += 1;
                Ok(*n)
            }
            _ => Err("expected a number in the type name"),
        }
    }

    /// An optional `(n)` that is a column constraint, not part of the type.
    fn skip_length(&mut self) -> Result<(), &'static str> {
        if self.eat_punct('(') {
            self.number()?;
            self.expect_punct(')')?;
        }
        Ok(())
    }

    fn ty(&mut self, depth: usize) -> Result<Type, &'static str> {
        if depth > MAX_NESTING {
            return Err("the type is nested too deeply");
        }
        let mut t = self.base(depth)?;
        loop {
            let value_follows =
                self.prefix && self.tokens.get(self.at + 1).map(|t| &t.0) == Some(&Tok::Punct('['));
            if value_follows {
                return Ok(t);
            }
            if self.eat_word("ARRAY") {
                if self.eat_punct('[') {
                    self.number()?;
                    self.expect_punct(']')?;
                }
                t = Type::Array(Box::new(t));
            } else if self.eat_word("MULTISET") {
                t = Type::Multiset(Box::new(t));
            } else {
                return Ok(t);
            }
        }
    }

    fn with_time_zone(&mut self) -> Result<Option<bool>, &'static str> {
        if self.eat_word("WITH") {
            if self.eat_word("TIME") && self.eat_word("ZONE") {
                return Ok(Some(true));
            }
            return Err("expected TIME ZONE");
        }
        if self.eat_word("WITHOUT") {
            if self.eat_word("TIME") && self.eat_word("ZONE") {
                return Ok(Some(false));
            }
            return Err("expected TIME ZONE");
        }
        Ok(None)
    }

    /// An interval qualifier: true for YEAR TO MONTH (or YEAR, MONTH), false for the day-time kinds.
    fn interval_qualifier(&mut self) -> Result<Option<bool>, &'static str> {
        const FIELDS: [&str; 6] = ["YEAR", "MONTH", "DAY", "HOUR", "MINUTE", "SECOND"];
        let Some(first) = self.peek_word(0).filter(|w| FIELDS.contains(&w.as_str())) else {
            return Ok(None);
        };
        self.at += 1;
        self.skip_length()?;
        let mut last = first.clone();
        if self.eat_word("TO") {
            last = self
                .peek_word(0)
                .filter(|w| FIELDS.contains(&w.as_str()))
                .ok_or("expected an interval field")?;
            self.at += 1;
            self.skip_length()?;
        }
        let rank = |w: &str| FIELDS.iter().position(|f| *f == w).unwrap_or(0);
        if rank(&last) < rank(&first) {
            return Err("an interval qualifier must go from a larger field to a smaller one");
        }
        let ym = |w: &str| w == "YEAR" || w == "MONTH";
        match (ym(&first), ym(&last)) {
            (true, true) => Ok(Some(true)),
            (false, false) => Ok(Some(false)),
            _ => Err("an interval can't mix YEAR or MONTH with DAY to SECOND"),
        }
    }

    fn base(&mut self, depth: usize) -> Result<Type, &'static str> {
        let w = self.peek_word(0).ok_or("expected a type name")?;
        self.at += 1;
        Ok(match w.as_str() {
            "BOOLEAN" | "BOOL" => Type::Boolean,
            "INT8" => Type::Int8,
            "INT16" | "SMALLINT" => Type::Int16,
            "INT32" | "INTEGER" | "INT" => Type::Int32,
            "INT64" | "BIGINT" => Type::Int64,
            "INT128" => Type::Int128,
            "INT256" => Type::Int256,
            "UINT8" => Type::UInt8,
            "UINT16" | "USMALLINT" => Type::UInt16,
            "UINT32" | "UINT" => Type::UInt32,
            "UINT64" | "UBIGINT" => Type::UInt64,
            "UINT128" => Type::UInt128,
            "UINT256" => Type::UInt256,
            "DECIMAL" | "DEC" | "NUMERIC" => {
                let (mut p, mut s) = (u64::from(MAX_PRECISION), 0);
                if self.eat_punct('(') {
                    p = self.number()?;
                    if self.eat_punct(',') {
                        s = self.number()?;
                    }
                    self.expect_punct(')')?;
                }
                if p == 0 || p > u64::from(MAX_PRECISION) {
                    return Err("DECIMAL precision must be 1 to 38");
                }
                if s > p {
                    return Err("DECIMAL scale must not be above its precision");
                }
                Type::Decimal {
                    precision: p as u8,
                    scale: s as u8,
                }
            }
            "REAL" => Type::Float32,
            "DOUBLE" => {
                self.eat_word("PRECISION");
                Type::Float64
            }
            "FLOAT" => {
                if self.eat_punct('(') {
                    let p = self.number()?;
                    self.expect_punct(')')?;
                    match p {
                        1..=24 => Type::Float32,
                        25..=53 => Type::Float64,
                        54..=113 => Type::Float128,
                        114..=237 => Type::Float256,
                        _ => return Err("FLOAT(p) needs p from 1 to 237"),
                    }
                } else {
                    Type::Float64
                }
            }
            "FLOAT16" => Type::Float16,
            "FLOAT32" => Type::Float32,
            "FLOAT64" => Type::Float64,
            "FLOAT128" => Type::Float128,
            "FLOAT256" => Type::Float256,
            "TEXT" | "CLOB" => Type::Text,
            "STRING" | "VARCHAR" => {
                self.skip_length()?;
                Type::Text
            }
            "CHARACTER" | "CHAR" => {
                if self.eat_word("VARYING") {
                    self.skip_length()?;
                } else if self.eat_word("LARGE") {
                    if !self.eat_word("OBJECT") {
                        return Err("expected OBJECT");
                    }
                } else {
                    self.skip_length()?;
                }
                Type::Text
            }
            "BINARY" => {
                if self.eat_word("VARYING") {
                    self.skip_length()?;
                } else if self.eat_word("LARGE") {
                    if !self.eat_word("OBJECT") {
                        return Err("expected OBJECT");
                    }
                } else {
                    self.skip_length()?;
                }
                Type::Binary
            }
            "VARBINARY" | "BYTES" => {
                self.skip_length()?;
                Type::Binary
            }
            "BLOB" => Type::Binary,
            "DATE" => Type::Date,
            "TIME" | "TIMESTAMP" => {
                self.skip_length()?;
                let zoned = self.with_time_zone()? == Some(true);
                match (w.as_str(), zoned) {
                    ("TIME", false) => Type::Time,
                    ("TIME", true) => Type::TimeTz,
                    (_, false) => Type::Timestamp,
                    (_, true) => Type::TimestampTz,
                }
            }
            "ZONED" | "LOCAL" => {
                let zoned = w == "ZONED";
                if self.eat_word("DATETIME") {
                    if zoned {
                        Type::TimestampTz
                    } else {
                        Type::Timestamp
                    }
                } else if self.eat_word("TIME") {
                    if zoned { Type::TimeTz } else { Type::Time }
                } else {
                    return Err("expected DATETIME or TIME");
                }
            }
            "DATETIME" => Type::Timestamp,
            "INTERVAL" => match self.interval_qualifier()? {
                Some(true) => Type::IntervalYm,
                _ => Type::IntervalDs,
            },
            "DURATION" => {
                self.expect_punct('(')?;
                let ym = self
                    .interval_qualifier()?
                    .ok_or("expected an interval qualifier")?;
                self.expect_punct(')')?;
                if ym {
                    Type::IntervalYm
                } else {
                    Type::IntervalDs
                }
            }
            "UUID" => Type::Uuid,
            "JSON" => Type::Json,
            "DOCUMENT" => Type::Document,
            "HIERARCHY" => Type::Hierarchy,
            "NODE" | "VERTEX" => Type::Node,
            "EDGE" | "RELATIONSHIP" => Type::Edge,
            "PATH" => Type::Path,
            "LIST" => {
                self.expect_punct('<')?;
                let e = self.ty(depth + 1)?;
                self.expect_punct('>')?;
                Type::Array(Box::new(e))
            }
            "ROW" => {
                self.expect_punct('(')?;
                let mut fields: Vec<(String, Type)> = Vec::new();
                loop {
                    let name = match self.tokens.get(self.at).map(|t| &t.0) {
                        Some(Tok::Word(n)) => n.clone(),
                        _ => return Err("expected a ROW field name"),
                    };
                    self.at += 1;
                    if fields.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name)) {
                        return Err("ROW field names must be unique");
                    }
                    let t = self.ty(depth + 1)?;
                    fields.push((name, t));
                    if !self.eat_punct(',') {
                        break;
                    }
                }
                self.expect_punct(')')?;
                Type::Row(fields)
            }
            "RECORD" => Type::Record,
            "ANY" => Type::Any,
            _ => return Err("unknown type name"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_simple() -> Vec<Type> {
        vec![
            Type::Boolean,
            Type::Int8,
            Type::Int16,
            Type::Int32,
            Type::Int64,
            Type::Int128,
            Type::Int256,
            Type::UInt8,
            Type::UInt16,
            Type::UInt32,
            Type::UInt64,
            Type::UInt128,
            Type::UInt256,
            Type::Decimal {
                precision: 38,
                scale: 4,
            },
            Type::Float16,
            Type::Float32,
            Type::Float64,
            Type::Float128,
            Type::Float256,
            Type::Text,
            Type::Binary,
            Type::Date,
            Type::Time,
            Type::TimeTz,
            Type::Timestamp,
            Type::TimestampTz,
            Type::IntervalYm,
            Type::IntervalDs,
            Type::Uuid,
            Type::Json,
            Type::Document,
            Type::Hierarchy,
            Type::Node,
            Type::Edge,
            Type::Path,
            Type::Record,
            Type::Any,
        ]
    }

    #[test]
    fn codes_are_unique_and_descriptors_round_trip() {
        let mut types = all_simple();
        types.push(Type::Array(Box::new(Type::Int32)));
        types.push(Type::Multiset(Box::new(Type::Text)));
        types.push(Type::Row(vec![
            ("a".into(), Type::Int32),
            ("é".into(), Type::Array(Box::new(Type::Date))),
        ]));
        let mut codes: Vec<u8> = types.iter().map(Type::code).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), 0x28);
        for t in &types {
            let d = t.descriptor();
            assert_eq!(
                Type::decode_descriptor(&d, 0).unwrap(),
                (t.clone(), d.len()),
                "{t}"
            );
            assert_eq!(Type::parse(&t.name()).unwrap(), *t, "{t}");
        }
    }

    #[test]
    fn aliases_resolve_to_canonical_types() {
        let cases = [
            ("int", Type::Int32),
            ("BIGINT", Type::Int64),
            ("smallint", Type::Int16),
            ("UBIGINT", Type::UInt64),
            (
                "decimal",
                Type::Decimal {
                    precision: 38,
                    scale: 0,
                },
            ),
            (
                "NUMERIC(10)",
                Type::Decimal {
                    precision: 10,
                    scale: 0,
                },
            ),
            (
                "dec(12,2)",
                Type::Decimal {
                    precision: 12,
                    scale: 2,
                },
            ),
            ("REAL", Type::Float32),
            ("double precision", Type::Float64),
            ("FLOAT", Type::Float64),
            ("FLOAT(24)", Type::Float32),
            ("FLOAT(25)", Type::Float64),
            ("FLOAT(113)", Type::Float128),
            ("FLOAT(237)", Type::Float256),
            ("VARCHAR(20)", Type::Text),
            ("character varying(5)", Type::Text),
            ("CHAR(3)", Type::Text),
            ("CHARACTER LARGE OBJECT", Type::Text),
            ("STRING", Type::Text),
            ("VARBINARY(8)", Type::Binary),
            ("BINARY LARGE OBJECT", Type::Binary),
            ("BYTES", Type::Binary),
            ("TIMESTAMP(3) WITH TIME ZONE", Type::TimestampTz),
            ("TIMESTAMP WITHOUT TIME ZONE", Type::Timestamp),
            ("ZONED DATETIME", Type::TimestampTz),
            ("LOCAL DATETIME", Type::Timestamp),
            ("DATETIME", Type::Timestamp),
            ("ZONED TIME", Type::TimeTz),
            ("LOCAL TIME", Type::Time),
            ("INTERVAL", Type::IntervalDs),
            ("INTERVAL YEAR", Type::IntervalYm),
            ("INTERVAL MONTH", Type::IntervalYm),
            ("INTERVAL DAY TO SECOND(3)", Type::IntervalDs),
            ("INTERVAL HOUR TO MINUTE", Type::IntervalDs),
            ("DURATION(YEAR TO MONTH)", Type::IntervalYm),
            ("VERTEX", Type::Node),
            ("RELATIONSHIP", Type::Edge),
            ("LIST<INT>", Type::Array(Box::new(Type::Int32))),
            ("INT ARRAY[10]", Type::Array(Box::new(Type::Int32))),
            ("TEXT MULTISET", Type::Multiset(Box::new(Type::Text))),
        ];
        for (text, t) in cases {
            assert_eq!(Type::parse(text).unwrap(), t, "{text}");
        }
    }

    #[test]
    fn a_type_prefix_stops_where_the_value_starts() {
        let cases = [
            ("INT32 1", Type::Int32, "INT32"),
            (
                "DECIMAL(10, 2) -1.50",
                Type::Decimal {
                    precision: 10,
                    scale: 2,
                },
                "DECIMAL(10, 2)",
            ),
            (
                "INT32 ARRAY ARRAY[1, 2]",
                Type::Array(Box::new(Type::Int32)),
                "INT32 ARRAY",
            ),
            (
                "TIME WITH TIME ZONE '10:00:00+01:00'",
                Type::TimeTz,
                "TIME WITH TIME ZONE",
            ),
            ("RECORD RECORD{}", Type::Record, "RECORD"),
            ("FLOAT64 NaN", Type::Float64, "FLOAT64"),
            (
                "INT256 123456789012345678901234567890",
                Type::Int256,
                "INT256",
            ),
        ];
        for (text, t, name) in cases {
            assert_eq!(Type::parse_prefix(text).unwrap(), (t, name.len()), "{text}");
        }
    }

    #[test]
    fn bad_names_and_descriptors_are_rejected() {
        for bad in [
            "",
            "DECIMAL(39)",
            "DECIMAL(5,6)",
            "FLOAT(0)",
            "INTERVAL YEAR TO DAY",
            "INTERVAL SECOND TO DAY",
            "ROW()",
            "ROW(a INT, a INT)",
            "FOO",
            "INT INT",
        ] {
            assert!(Type::parse(bad).is_err(), "{bad}");
        }
        for bad in [
            &[0x00][..],
            &[0x29],
            &[0x0E, 0, 0],
            &[0x0E, 3, 4],
            &[0x24],
            &[0x26, 0x00],
            &[0x0E, 5],
        ] {
            assert!(Type::decode_descriptor(bad, 0).is_err(), "{bad:?}");
        }
    }
}
