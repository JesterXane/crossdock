//! What one case returned through the C ABI, and its comparison with the case's expected outcome (DB 27
//! decisions 35, 42 and 44; JAM-1057 decision 25ct). The C ABI conformance suite reads it from a driver's transcript;
//! `check-results` builds it in process. Both compare it here, once.

use std::fmt::Write as _;

use crossdb_types::key::{KeyColumn, encode as key_encode};
use crossdb_types::record::decode_value;
use crossdb_types::ty::Type;
use crossdb_types::value::{GraphElement, Value};

use crate::corpus::{Case, Column, Expect, Expected};
use crate::value::{Ident, Value as CValue};

/// The decision 35 types: compared by canonical text, through `crossdb_value_text`, and bound by text.
pub fn by_text(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Int128
            | Type::Int256
            | Type::UInt128
            | Type::UInt256
            | Type::Float16
            | Type::Float128
            | Type::Float256
            | Type::Decimal { .. }
    )
}

/// Lowercase hex, or `-` for no bytes.
pub fn hex(b: &[u8]) -> String {
    if b.is_empty() {
        return "-".into();
    }
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

/// Reads [`hex`].
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s == "-" {
        return Some(Vec::new());
    }
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

pub fn ident(i: &Ident) -> &str {
    match i {
        Ident::Regular(s) | Ident::Delimited(s) => s,
    }
}

/// One column of a transcript batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TColumn {
    pub name: String,
    pub type_code: u8,
    pub layout: u8,
    pub descriptor: Vec<u8>,
    pub graph: String,
    pub labels: Vec<String>,
}

/// One value of a transcript batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TValue {
    Null,
    Bytes {
        bytes: Vec<u8>,
        text: Option<String>,
    },
    Element {
        graph: u64,
        label: u32,
        key: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TBatch {
    pub columns: Vec<TColumn>,
    pub rows: Vec<Vec<TValue>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TError {
    pub status: i32,
    pub sqlstate: String,
    pub code: String,
    pub crossql_code: Option<String>,
    pub span: Option<String>,
    /// The error's message, when the runner reads it (`check-results` does; the drivers' transcripts don't).
    pub message: Option<String>,
}

/// What a driver printed for one case.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TCase {
    pub id: String,
    pub error: Option<TError>,
    pub batches: Vec<TBatch>,
    /// `crossdb_changes` after the execute, when the runner reads it (`check-results` does; the drivers' transcripts
    /// don't carry it yet).
    pub affected: Option<u64>,
}

/// The expected column type.
fn column_type(c: &Column) -> Result<Type, String> {
    Type::parse(&c.ty).map_err(|e| format!("column {}: {e}", ident(&c.name)))
}

/// An expected scalar value, as a DB 23 value of the column's type (`None` is NULL).
fn expected_scalar(ty: &Type, v: &CValue) -> Result<Option<Value>, String> {
    let text = match v {
        CValue::Null => return Ok(None),
        CValue::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        CValue::Exact(s) | CValue::Approx(s) | CValue::Text(s) | CValue::Document(s) => s.clone(),
        CValue::Typed(_, t) => t.clone(),
        CValue::Binary(h) => {
            let b = unhex(&h.to_ascii_lowercase()).ok_or("bad binary")?;
            return Ok(Some(Value::Binary(b)));
        }
        other => return Err(format!("{other} is not a {ty} value")),
    };
    Value::parse(ty, &text)
        .map(Some)
        .map_err(|e| format!("{text:?} is not a {ty}: {e}"))
}

/// The `row-key/1` bytes of an expected graph key (decision 44): one ascending column of the value's type.
fn expected_key(v: &CValue) -> Result<Vec<u8>, String> {
    let (ty, text) = match v {
        CValue::Exact(s) => (Type::Int64, s.clone()),
        CValue::Text(s) => (Type::Text, s.clone()),
        CValue::Typed(k, t) => (Type::parse(k).map_err(|e| e.to_string())?, t.clone()),
        other => return Err(format!("{other} is not a graph key this suite encodes")),
    };
    let value = Value::parse(&ty, &text).map_err(|e| e.to_string())?;
    key_encode(&[KeyColumn::asc(ty)], &[Some(value)]).map_err(|e| e.to_string())
}

/// Checks one expected graph element against an actual one, by name through the column's metadata.
fn element_matches(col: &TColumn, expected: &CValue, actual: &GraphElement) -> Result<(), String> {
    let (graph, label, key) = match expected {
        CValue::Node { graph, label, key } | CValue::Edge { graph, label, key } => {
            (graph, label, key)
        }
        other => return Err(format!("{other} is not a graph element")),
    };
    if ident(graph) != col.graph {
        return Err(format!(
            "graph {} is not the column's graph {}",
            ident(graph),
            col.graph
        ));
    }
    // A pattern with no label test gives the column no labels (R1), and then any label fits.
    if !col.labels.is_empty() && !col.labels.iter().any(|l| l == ident(label)) {
        return Err(format!(
            "label {} is not one of the column's labels {:?}",
            ident(label),
            col.labels
        ));
    }
    let want = expected_key(key)?;
    if want != actual.key {
        return Err(format!(
            "key bytes {} differ from {}",
            hex(&actual.key),
            hex(&want)
        ));
    }
    Ok(())
}

/// Checks one value of one row.
fn value_matches(
    col: &TColumn,
    ty: &Type,
    expected: &CValue,
    actual: &TValue,
) -> Result<(), String> {
    match (expected, actual) {
        (CValue::Null, TValue::Null) => Ok(()),
        (CValue::Null, _) => Err("expected NULL".into()),
        (_, TValue::Null) => Err(format!("expected {expected}, got NULL")),
        (
            e @ (CValue::Node { .. } | CValue::Edge { .. }),
            TValue::Element { graph, label, key },
        ) => element_matches(
            col,
            e,
            &GraphElement {
                graph: *graph,
                label: *label,
                key: key.clone(),
            },
        ),
        (CValue::Path(items), TValue::Bytes { bytes, .. }) => {
            let Ok(Value::Path(elements)) = decode_value(ty, bytes) else {
                return Err(format!("{} is not PATH value bytes", hex(bytes)));
            };
            if elements.len() != items.len() {
                return Err(format!(
                    "the path has {} elements, not {}",
                    elements.len(),
                    items.len()
                ));
            }
            for (e, a) in items.iter().zip(&elements) {
                element_matches(col, e, a)?;
            }
            Ok(())
        }
        (_, TValue::Bytes { bytes, text }) => {
            let want = expected_scalar(ty, expected)?.ok_or("expected NULL")?;
            if by_text(ty) {
                let got = text.as_deref().ok_or("no text line for a by-text type")?;
                return if got == want.to_text() {
                    Ok(())
                } else {
                    Err(format!("text {got:?}, expected {:?}", want.to_text()))
                };
            }
            let got = decode_value(ty, bytes)
                .map_err(|e| format!("{} is not {ty} value bytes: {e}", hex(bytes)))?;
            if got.to_text() == want.to_text() {
                Ok(())
            } else {
                Err(format!(
                    "got {}, expected {}",
                    got.to_text(),
                    want.to_text()
                ))
            }
        }
        (_, TValue::Element { .. }) => Err(format!("expected {expected}, got a graph element")),
    }
}

/// Checks the columns of one batch against the expected ones.
fn columns_match(expected: &[Column], actual: &[TColumn]) -> Result<Vec<Type>, String> {
    if expected.len() != actual.len() {
        return Err(format!(
            "{} columns, expected {}",
            actual.len(),
            expected.len()
        ));
    }
    let mut types = Vec::new();
    for (e, a) in expected.iter().zip(actual) {
        let ty = column_type(e)?;
        if ident(&e.name) != a.name {
            return Err(format!("column {:?}, expected {}", a.name, ident(&e.name)));
        }
        let (got, used) = Type::decode_descriptor(&a.descriptor, 0)
            .map_err(|err| format!("column {}: bad descriptor: {err}", a.name))?;
        if got != ty || used != a.descriptor.len() || a.type_code != ty.code() {
            return Err(format!("column {} is {got}, expected {ty}", a.name));
        }
        let graph = e.graph.as_ref().map(ident).unwrap_or("");
        let labels: Vec<&str> = e.labels.iter().map(ident).collect();
        if graph != a.graph || labels != a.labels {
            return Err(format!(
                "column {}: graph {:?} labels {:?}, expected {graph:?} {labels:?}",
                a.name, a.graph, a.labels
            ));
        }
        types.push(ty);
    }
    Ok(types)
}

/// Checks one case.
pub fn compare_case(c: &Case, t: &TCase) -> Result<(), String> {
    let (want_state, want_code, want_span) = match &c.expect {
        Expect::Valid => {
            if let Some(e) = &t.error {
                return Err(format!(
                    "expected valid, got error {} {} {} {}{}",
                    e.status,
                    e.sqlstate,
                    e.crossql_code.as_deref().unwrap_or(&e.code),
                    e.span.as_deref().unwrap_or("-"),
                    e.message
                        .as_ref()
                        .map(|m| format!(": {m}"))
                        .unwrap_or_default()
                ));
            }
            return compare_result(c.result.as_ref(), &t.batches, t.affected);
        }
        Expect::Error {
            sqlstate,
            code,
            span,
        } => (sqlstate, code, Some(span.to_string())),
        Expect::Unspanned { sqlstate, code } => (sqlstate, code, None),
    };
    let Some(e) = &t.error else {
        return Err(format!(
            "expected error {want_state} {want_code}, got no error"
        ));
    };
    let got_code = if want_code.starts_with("CQ-") {
        e.crossql_code.as_deref().unwrap_or("-")
    } else {
        e.code.as_str()
    };
    if &e.sqlstate != want_state || got_code != want_code || e.span != want_span {
        return Err(format!(
            "expected error {want_state} {want_code} {}, got {} {got_code} {} (status {}, code {}){}",
            want_span.as_deref().unwrap_or("-"),
            e.sqlstate,
            e.span.as_deref().unwrap_or("-"),
            e.status,
            e.code,
            e.message
                .as_ref()
                .map(|m| format!(": {m}"))
                .unwrap_or_default()
        ));
    }
    Ok(())
}

fn compare_result(
    expected: Option<&Expected>,
    batches: &[TBatch],
    affected: Option<u64>,
) -> Result<(), String> {
    let Some(expected) = expected else {
        return if batches.is_empty() {
            Ok(())
        } else {
            Err(format!("expected no result, got {} batches", batches.len()))
        };
    };
    let (exact, columns, rows) = match expected {
        Expected::Rows {
            exact,
            columns,
            rows,
        } => (exact, columns, rows),
        Expected::Affected(n) => {
            return match affected {
                None => Err("this runner doesn't read affected counts".into()),
                Some(got) if got == *n && batches.is_empty() => Ok(()),
                Some(got) if got == *n => Err(format!(
                    "{got} rows changed as expected, but {} batches came back",
                    batches.len()
                )),
                Some(got) => Err(format!("{got} rows changed, expected {n}")),
            };
        }
    };
    if batches.is_empty() {
        return Err("expected rows, got no batch".into());
    }
    let mut actual: Vec<(&TBatch, &Vec<TValue>)> = Vec::new();
    let mut types = Vec::new();
    for b in batches {
        types = columns_match(columns, &b.columns)?;
        actual.extend(b.rows.iter().map(|r| (b, r)));
    }
    if actual.len() != rows.len() {
        return Err(format!("{} rows, expected {}", actual.len(), rows.len()));
    }
    let row_matches = |want: &[CValue], (b, got): (&TBatch, &Vec<TValue>)| -> Result<(), String> {
        for (i, (w, g)) in want.iter().zip(got).enumerate() {
            value_matches(&b.columns[i], &types[i], w, g)
                .map_err(|m| format!("column {}: {m}", b.columns[i].name))?;
        }
        Ok(())
    };
    if *exact {
        for (n, (w, a)) in rows.iter().zip(actual).enumerate() {
            row_matches(w, a).map_err(|m| format!("row {}: {m}", n + 1))?;
        }
        return Ok(());
    }
    // A multiset: each expected row takes the first unused actual row it matches.
    let mut used = vec![false; actual.len()];
    for (n, w) in rows.iter().enumerate() {
        let hit = (0..actual.len()).find(|&i| !used[i] && row_matches(w, actual[i]).is_ok());
        match hit {
            Some(i) => used[i] = true,
            None => return Err(format!("expected row {} has no match", n + 1)),
        }
    }
    Ok(())
}
