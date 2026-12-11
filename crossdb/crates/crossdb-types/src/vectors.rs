//! The golden vector files of `row-record/1` and `row-key/1` (rule 14): a text format that lists the values and the
//! exact bytes, read by `crossdb-golden`, by this crate's tests and by the .NET tests.
//!
//! A file is blocks separated by blank lines; `#` starts a comment line. A record block:
//!
//! ```text
//! row <name>
//! schema-version <u32>
//! column <type> | <element text>
//! bytes <lowercase hex>
//! ```
//!
//! A key block:
//!
//! ```text
//! key <name>
//! column <ASC|DESC> <NULLS FIRST|NULLS LAST> <type> | <element text>
//! bytes <lowercase hex>
//! ```
//!
//! `<element text>` is [`crate::value::element_text`]: `NULL`, a bare number or boolean, a quoted scalar or a
//! composite.

use std::fmt::Write as _;

use crate::key::{self, KeyColumn};
use crate::record;
use crate::ty::Type;
use crate::value::{Value, element_text, parse_element};

/// One record vector.
#[derive(Debug, Clone, PartialEq)]
pub struct RowVector {
    pub name: String,
    pub schema_version: u32,
    pub columns: Vec<(Type, Option<Value>)>,
    pub bytes: Vec<u8>,
}

/// One key vector.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyVector {
    pub name: String,
    pub columns: Vec<(KeyColumn, Option<Value>)>,
    pub bytes: Vec<u8>,
}

/// A problem in a vector file, at a 1-based line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorError {
    pub line: usize,
    pub problem: String,
}

fn verr(line: usize, problem: impl Into<String>) -> VectorError {
    VectorError {
        line,
        problem: problem.into(),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 * bytes.len());
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn unhex(line: usize, s: &str) -> Result<Vec<u8>, VectorError> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(verr(line, "bytes are lowercase hex digit pairs"));
    }
    Ok((0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("checked"))
        .collect())
}

/// `<type> | <element text>`.
fn column_value(line: usize, s: &str) -> Result<(Type, Option<Value>), VectorError> {
    let (t, v) = s
        .split_once(" | ")
        .ok_or_else(|| verr(line, "expected `<type> | <value>`"))?;
    let ty = Type::parse(t).map_err(|e| verr(line, e.to_string()))?;
    let v = parse_element(&ty, v).map_err(|e| verr(line, e.to_string()))?;
    Ok((ty, v))
}

/// Splits a file into blocks of (line number, line).
fn blocks(text: &str) -> Vec<Vec<(usize, &str)>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.starts_with('#') {
            continue;
        }
        if line.is_empty() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push((i + 1, line));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Parses a record vector file.
pub fn parse_rows(text: &str) -> Result<Vec<RowVector>, VectorError> {
    let mut out = Vec::new();
    for block in blocks(text) {
        let (l0, first) = block[0];
        let name = first
            .strip_prefix("row ")
            .ok_or_else(|| verr(l0, "a block starts with `row <name>`"))?;
        let (l1, sv) = *block
            .get(1)
            .ok_or_else(|| verr(l0, "expected schema-version"))?;
        let schema_version = sv
            .strip_prefix("schema-version ")
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| verr(l1, "expected `schema-version <u32>`"))?;
        let mut columns = Vec::new();
        let mut bytes = None;
        for &(l, line) in &block[2..] {
            if let Some(c) = line.strip_prefix("column ") {
                columns.push(column_value(l, c)?);
            } else if let Some(h) = line.strip_prefix("bytes ") {
                bytes = Some(unhex(l, h)?);
            } else {
                return Err(verr(l, "expected `column` or `bytes`"));
            }
        }
        let bytes = bytes.ok_or_else(|| verr(l0, "the block has no `bytes` line"))?;
        out.push(RowVector {
            name: name.to_owned(),
            schema_version,
            columns,
            bytes,
        });
    }
    Ok(out)
}

/// Writes a record vector file (with `header` as its comment lines).
pub fn write_rows(header: &str, rows: &[RowVector]) -> String {
    let mut s = String::from(header);
    for r in rows {
        let _ = writeln!(s, "\nrow {}\nschema-version {}", r.name, r.schema_version);
        for (t, v) in &r.columns {
            let _ = writeln!(s, "column {t} | {}", element_text(v.as_ref()));
        }
        let _ = writeln!(s, "bytes {}", hex(&r.bytes));
    }
    s
}

fn parse_key_column(line: usize, s: &str) -> Result<(KeyColumn, Option<Value>), VectorError> {
    let (descending, s) = if let Some(r) = s.strip_prefix("ASC ") {
        (false, r)
    } else if let Some(r) = s.strip_prefix("DESC ") {
        (true, r)
    } else {
        return Err(verr(line, "expected ASC or DESC"));
    };
    let (nulls_last, s) = if let Some(r) = s.strip_prefix("NULLS FIRST ") {
        (false, r)
    } else if let Some(r) = s.strip_prefix("NULLS LAST ") {
        (true, r)
    } else {
        return Err(verr(line, "expected NULLS FIRST or NULLS LAST"));
    };
    let (ty, v) = column_value(line, s)?;
    Ok((
        KeyColumn {
            ty,
            descending,
            nulls_last,
            collation: None,
        },
        v,
    ))
}

/// Parses a key vector file.
pub fn parse_keys(text: &str) -> Result<Vec<KeyVector>, VectorError> {
    let mut out = Vec::new();
    for block in blocks(text) {
        let (l0, first) = block[0];
        let name = first
            .strip_prefix("key ")
            .ok_or_else(|| verr(l0, "a block starts with `key <name>`"))?;
        let mut columns = Vec::new();
        let mut bytes = None;
        for &(l, line) in &block[1..] {
            if let Some(c) = line.strip_prefix("column ") {
                columns.push(parse_key_column(l, c)?);
            } else if let Some(h) = line.strip_prefix("bytes ") {
                bytes = Some(unhex(l, h)?);
            } else {
                return Err(verr(l, "expected `column` or `bytes`"));
            }
        }
        let bytes = bytes.ok_or_else(|| verr(l0, "the block has no `bytes` line"))?;
        out.push(KeyVector {
            name: name.to_owned(),
            columns,
            bytes,
        });
    }
    Ok(out)
}

/// Writes a key vector file.
pub fn write_keys(header: &str, keys: &[KeyVector]) -> String {
    let mut s = String::from(header);
    for k in keys {
        let _ = writeln!(s, "\nkey {}", k.name);
        for (c, v) in &k.columns {
            let _ = writeln!(
                s,
                "column {} {} {} | {}",
                if c.descending { "DESC" } else { "ASC" },
                if c.nulls_last {
                    "NULLS LAST"
                } else {
                    "NULLS FIRST"
                },
                c.ty,
                element_text(v.as_ref())
            );
        }
        let _ = writeln!(s, "bytes {}", hex(&k.bytes));
    }
    s
}

/// Checks a record vector: the values encode to the bytes, and the bytes decode to the values.
pub fn check_row(r: &RowVector) -> Result<(), String> {
    let types: Vec<Type> = r.columns.iter().map(|(t, _)| t.clone()).collect();
    let values: Vec<Option<Value>> = r.columns.iter().map(|(_, v)| v.clone()).collect();
    let encoded = record::encode(&types, &values, r.schema_version)
        .map_err(|e| format!("{}: encode: {e}", r.name))?;
    if encoded != r.bytes {
        return Err(format!(
            "{}: encodes to {}, the file says {}",
            r.name,
            hex(&encoded),
            hex(&r.bytes)
        ));
    }
    let (version, back) =
        record::decode(&types, &r.bytes).map_err(|e| format!("{}: decode: {e}", r.name))?;
    let same = back
        .iter()
        .zip(&values)
        .all(|(a, b)| element_text(a.as_ref()) == element_text(b.as_ref()));
    if version != r.schema_version || !same {
        return Err(format!("{}: the bytes decode to other values", r.name));
    }
    Ok(())
}

/// Checks a key vector: the values encode to the bytes, and the bytes decode to values with the same key.
pub fn check_key(k: &KeyVector) -> Result<(), String> {
    let cols: Vec<KeyColumn> = k.columns.iter().map(|(c, _)| c.clone()).collect();
    let values: Vec<Option<Value>> = k.columns.iter().map(|(_, v)| v.clone()).collect();
    let encoded = key::encode(&cols, &values).map_err(|e| format!("{}: encode: {e}", k.name))?;
    if encoded != k.bytes {
        return Err(format!(
            "{}: encodes to {}, the file says {}",
            k.name,
            hex(&encoded),
            hex(&k.bytes)
        ));
    }
    let back = key::decode(&cols, &k.bytes).map_err(|e| format!("{}: decode: {e}", k.name))?;
    if key::encode(&cols, &back).map_err(|e| format!("{}: re-encode: {e}", k.name))? != k.bytes {
        return Err(format!("{}: the decoded values have another key", k.name));
    }
    Ok(())
}
