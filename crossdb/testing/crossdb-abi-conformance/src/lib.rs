//! The C ABI conformance suite's Rust side (wiki CrossDB-C-ABI, "Conformance protocol"; DB 27 decisions 42 to 44).
//!
//! - [`plan`] turns the `abi` cases of `crossql-corpus/2` into a step script for one run (one mode, one database).
//! - [`Transcript::read`] reads what a driver printed.
//! - [`compare`] checks every case's transcript against its expected outcome.
//!
//! The drivers (C in `driver/conformance.c`, C# in `src/Crossdock.CrossDb.Native`) only run steps and print what
//! the ABI returned; the corpus reader and the comparison live here, once.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crossdb_crossql_corpus::check::{self, Loaded};
use crossdb_crossql_corpus::corpus::{Case, Column, Expect, Expected, Item};
use crossdb_crossql_corpus::value::{Ident, Value as CValue};
use crossdb_types::key::{KeyColumn, encode as key_encode};
use crossdb_types::record::{decode_value, encode_value};
use crossdb_types::ty::Type;
use crossdb_types::value::{GraphElement, Value};

/// `CROSSDB_LANG_CROSSQL` and `CROSSDB_LANG_COMMAND`.
const LANG_CROSSQL: u32 = 1;
const LANG_COMMAND: u32 = 2;

/// The two ways every case runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// `crossdb_execute` and `crossdb_fetch`.
    Execute,
    /// `crossdb_submit`, `crossdb_wait`, `crossdb_poll` and the reply.
    Queue,
}

impl Mode {
    pub const ALL: [Mode; 2] = [Mode::Execute, Mode::Queue];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Execute => "execute",
            Mode::Queue => "queue",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.name() == s)
    }
}

/// The workspace root (`crossdb/`).
pub fn workspace_root() -> PathBuf {
    canonical(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

/// `path` canonicalized, without the verbatim prefix Windows adds (`\\?\C:\...` becomes `C:\...`, and
/// `\\?\UNC\server\share` becomes `\\server\share`), because `cl.exe` and `cmd` can't open verbatim paths.
/// Falls back to `path` itself when it can't be canonicalized.
pub fn canonical(path: &Path) -> PathBuf {
    match path.canonicalize() {
        Ok(c) => strip_verbatim(&c),
        Err(_) => path.to_path_buf(),
    }
}

/// `path` without a Windows verbatim prefix (`\\?\` or `\\?\UNC\`); any other path unchanged.
pub fn strip_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// The `abi` cases: every file of version 2's golden directory, read. Problems are the reader's.
pub fn load() -> Result<Vec<Loaded>, Vec<String>> {
    let mut problems = Vec::new();
    let files = check::load(&workspace_root().join(check::GOLDEN_V2), &mut problems);
    if problems.is_empty() {
        Ok(files)
    } else {
        Err(problems)
    }
}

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

fn ident(i: &Ident) -> &str {
    match i {
        Ident::Regular(s) | Ident::Delimited(s) => s,
    }
}

/// Every case of `files`, in reading order, with every setup by id.
pub struct Cases<'a> {
    pub cases: Vec<&'a Case>,
    pub setups: BTreeMap<&'a str, &'a str>,
}

impl<'a> Cases<'a> {
    pub fn of(files: &'a [Loaded]) -> Cases<'a> {
        let mut cases = Vec::new();
        let mut setups = BTreeMap::new();
        for f in files {
            for item in &f.file.items {
                match item {
                    Item::Case(c) => cases.push(&**c),
                    Item::Setup(s) => {
                        setups.insert(s.id.as_str(), s.statements.as_str());
                    }
                    Item::Blank | Item::Comment(_) => {}
                }
            }
        }
        Cases { cases, setups }
    }
}

/// A parameter's type, from its written value.
fn param_type(v: &CValue) -> Result<Type, String> {
    match v {
        CValue::Typed(kind, _) => Type::parse(kind).map_err(|e| format!("{kind}: {e}")),
        CValue::Text(_) => Ok(Type::Text),
        CValue::Binary(_) => Ok(Type::Binary),
        CValue::Document(_) => Ok(Type::Document),
        other => Err(format!("{other} has no type of its own")),
    }
}

/// The step lines that bind one parameter.
fn bind_line(index: u32, v: &CValue) -> Result<String, String> {
    let ty = param_type(v)?;
    let d = hex(&ty.descriptor());
    let text = match v {
        CValue::Typed(_, t) | CValue::Text(t) | CValue::Document(t) => t.clone(),
        CValue::Binary(h) => {
            let bytes = unhex(&h.to_ascii_lowercase()).ok_or("bad binary")?;
            return Ok(format!(
                "bind {index} {d} {}",
                hex(&encode_value(&ty, &Value::Binary(bytes)).map_err(|e| e.to_string())?)
            ));
        }
        _ => unreachable!("param_type refused it"),
    };
    if by_text(&ty) {
        return Ok(format!("bindtext {index} {d} {}", hex(text.as_bytes())));
    }
    let value = Value::parse(&ty, &text).map_err(|e| format!("{ty} {text:?}: {e}"))?;
    let bytes = encode_value(&ty, &value).map_err(|e| e.to_string())?;
    Ok(format!("bind {index} {d} {}", hex(&bytes)))
}

/// The parameter index of a marker: `$<n>` or `?<n>`.
fn marker_index(m: &str) -> Result<u32, String> {
    m.strip_prefix('$')
        .or_else(|| m.strip_prefix('?'))
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| format!("parameter {m}: the C ABI binds by number ($1, ?1)"))
}

/// The step script of one run over `cases`, against a fresh database directory `dir`.
pub fn plan(cases: &Cases<'_>, mode: Mode, dir: &Path) -> Result<String, String> {
    let mut out = String::new();
    let _ = writeln!(out, "open {}", hex(dir.to_string_lossy().as_bytes()));
    let _ = writeln!(out, "mode {}", mode.name());
    let mut applied: BTreeSet<&str> = BTreeSet::new();
    for c in &cases.cases {
        let _ = writeln!(out, "case {} {}", c.id, c.connection());
        for g in &c.given {
            if !applied.insert(g.as_str()) {
                continue;
            }
            let text = cases
                .setups
                .get(g.as_str())
                .ok_or_else(|| format!("{}: given {g} names no setup", c.id))?;
            for st in text.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let _ = writeln!(out, "setup {LANG_CROSSQL} {}", hex(st.as_bytes()));
            }
        }
        let lang = if c.language() == "command" {
            LANG_COMMAND
        } else {
            LANG_CROSSQL
        };
        let _ = writeln!(out, "prepare {lang} {}", hex(c.query.as_bytes()));
        for (m, v) in &c.params {
            let line = bind_line(marker_index(m)?, v).map_err(|e| format!("{}: {e}", c.id))?;
            out.push_str(&line);
            out.push('\n');
        }
        out.push_str("run\n");
    }
    out.push_str("close\n");
    Ok(out)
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
}

/// What a driver printed for one case.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TCase {
    pub id: String,
    pub error: Option<TError>,
    pub batches: Vec<TBatch>,
}

/// A whole transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Transcript {
    pub cases: Vec<TCase>,
}

fn text_field(s: &str) -> Result<String, String> {
    String::from_utf8(unhex(s).ok_or_else(|| format!("bad hex {s:?}"))?)
        .map_err(|_| format!("not UTF-8: {s:?}"))
}

impl Transcript {
    /// Reads a driver's output. Fails on any line it doesn't expect, with its line number.
    pub fn read(text: &str) -> Result<Transcript, String> {
        let mut t = Transcript::default();
        let mut cur: Option<TCase> = None;
        for (n, line) in text.lines().enumerate() {
            let fail = |m: &str| format!("transcript line {}: {m}: {line:?}", n + 1);
            let f: Vec<&str> = line.split(' ').collect();
            if let ["case", id] = f.as_slice() {
                if cur.is_some() {
                    return Err(fail("case before end"));
                }
                cur = Some(TCase {
                    id: (*id).into(),
                    ..TCase::default()
                });
                continue;
            }
            let c = cur.as_mut().ok_or_else(|| fail("outside a case"))?;
            match f.as_slice() {
                ["end"] => {
                    let c = cur.take().ok_or_else(|| fail("end outside a case"))?;
                    check_shape(&c).map_err(|m| fail(&m))?;
                    t.cases.push(c);
                }
                ["error", status, st, code, cq, span] => {
                    c.error = Some(TError {
                        status: status.parse().map_err(|_| fail("bad status"))?,
                        sqlstate: (*st).into(),
                        code: (*code).into(),
                        crossql_code: (*cq != "-").then(|| (*cq).to_string()),
                        span: (*span != "-").then(|| (*span).to_string()),
                    });
                }
                ["batch"] => c.batches.push(TBatch {
                    columns: Vec::new(),
                    rows: Vec::new(),
                }),
                ["column", name, code, layout, d, graph, labels] => {
                    let b = c
                        .batches
                        .last_mut()
                        .ok_or_else(|| fail("column outside a batch"))?;
                    if !b.rows.is_empty() {
                        return Err(fail("column after a row"));
                    }
                    let labels = if *labels == "-" {
                        Vec::new()
                    } else {
                        labels
                            .split(',')
                            .map(text_field)
                            .collect::<Result<_, _>>()?
                    };
                    b.columns.push(TColumn {
                        name: text_field(name)?,
                        type_code: code.parse().map_err(|_| fail("bad type code"))?,
                        layout: layout.parse().map_err(|_| fail("bad layout"))?,
                        descriptor: unhex(d).ok_or_else(|| fail("bad descriptor"))?,
                        graph: text_field(graph)?,
                        labels,
                    });
                }
                ["row"] => c
                    .batches
                    .last_mut()
                    .ok_or_else(|| fail("row outside a batch"))?
                    .rows
                    .push(Vec::new()),
                ["text", s] => {
                    let last = c
                        .batches
                        .last_mut()
                        .and_then(|b| b.rows.last_mut())
                        .and_then(|r| r.last_mut());
                    match last {
                        Some(TValue::Bytes { text, .. }) if text.is_none() => {
                            *text = Some(text_field(s)?)
                        }
                        _ => return Err(fail("text without a value")),
                    }
                }
                _ => {
                    let v = match f.as_slice() {
                        ["null"] => TValue::Null,
                        ["value", b] => TValue::Bytes {
                            bytes: unhex(b).ok_or_else(|| fail("bad hex"))?,
                            text: None,
                        },
                        ["element", g, l, k] => TValue::Element {
                            graph: g.parse().map_err(|_| fail("bad graph id"))?,
                            label: l.parse().map_err(|_| fail("bad label id"))?,
                            key: unhex(k).ok_or_else(|| fail("bad key"))?,
                        },
                        _ => return Err(fail("unexpected line")),
                    };
                    c.batches
                        .last_mut()
                        .and_then(|b| b.rows.last_mut())
                        .ok_or_else(|| fail("value outside a row"))?
                        .push(v);
                }
            }
        }
        if cur.is_some() {
            return Err("transcript ends inside a case".into());
        }
        Ok(t)
    }
}

/// Every row of every batch has one value per column, and an error case has no batch.
fn check_shape(c: &TCase) -> Result<(), String> {
    if c.error.is_some() && !c.batches.is_empty() {
        return Err("a case with an error has batches".into());
    }
    for b in &c.batches {
        if b.columns.is_empty() {
            return Err("a batch with no column".into());
        }
        if let Some(r) = b.rows.iter().find(|r| r.len() != b.columns.len()) {
            return Err(format!(
                "a row has {} values for {} columns",
                r.len(),
                b.columns.len()
            ));
        }
    }
    Ok(())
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
    if !col.labels.iter().any(|l| l == ident(label)) {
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
                    "expected valid, got error {} {} {} {}",
                    e.status,
                    e.sqlstate,
                    e.crossql_code.as_deref().unwrap_or(&e.code),
                    e.span.as_deref().unwrap_or("-")
                ));
            }
            return compare_result(c.result.as_ref(), &t.batches);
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
            "expected error {want_state} {want_code} {}, got {} {got_code} {} (status {}, code {})",
            want_span.as_deref().unwrap_or("-"),
            e.sqlstate,
            e.span.as_deref().unwrap_or("-"),
            e.status,
            e.code
        ));
    }
    Ok(())
}

fn compare_result(expected: Option<&Expected>, batches: &[TBatch]) -> Result<(), String> {
    let Some(expected) = expected else {
        return if batches.is_empty() {
            Ok(())
        } else {
            Err(format!("expected no result, got {} batches", batches.len()))
        };
    };
    let Expected::Rows {
        exact,
        columns,
        rows,
    } = expected
    else {
        return Err("affected counts are not run by the C ABI suite yet".into());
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

/// Checks a whole run: every case in order, one transcript case each. Returns one problem per failing case.
pub fn compare(cases: &Cases<'_>, mode: Mode, t: &Transcript) -> Vec<String> {
    let mut problems = Vec::new();
    if t.cases.len() != cases.cases.len() {
        problems.push(format!(
            "{}: the transcript has {} cases, the corpus {}",
            mode.name(),
            t.cases.len(),
            cases.cases.len()
        ));
    }
    for (c, tc) in cases.cases.iter().zip(&t.cases) {
        if c.id != tc.id {
            problems.push(format!(
                "{}: case {} came back as {}",
                mode.name(),
                c.id,
                tc.id
            ));
            continue;
        }
        if let Err(m) = compare_case(c, tc) {
            problems.push(format!("{}: {}: {m}", mode.name(), c.id));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefixes_are_stripped() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\D:\a\crossdb\driver\conformance.c")),
            PathBuf::from(r"D:\a\crossdb\driver\conformance.c")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\server\share\crossdb")),
            PathBuf::from(r"\\server\share\crossdb")
        );
        assert_eq!(
            strip_verbatim(Path::new("/home/u/crossdb")),
            PathBuf::from("/home/u/crossdb")
        );
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(hex(&[]), "-");
        assert_eq!(hex(&[0, 0xab]), "00ab");
        assert_eq!(unhex("00ab"), Some(vec![0, 0xab]));
        assert_eq!(unhex("-"), Some(vec![]));
        assert_eq!(unhex("0"), None);
    }

    #[test]
    fn a_transcript_reads_batches_rows_and_text() {
        let t = Transcript::read(
            "case a\nbatch\ncolumn 7031 9 1 09 - -\ncolumn 7032 2 1 02 - -\nrow\nvalue 01\ntext 31\nnull\nrow\nvalue 02\ntext 32\nvalue 05\nend\ncase b\nerror -1 22023 InvalidArgument - -\nend\n",
        )
        .expect("reads");
        assert_eq!(t.cases.len(), 2);
        let b = &t.cases[0].batches[0];
        assert_eq!(b.columns[0].name, "p1");
        assert_eq!(b.rows.len(), 2);
        assert_eq!(
            b.rows[1],
            vec![
                TValue::Bytes {
                    bytes: vec![2],
                    text: Some("2".into())
                },
                TValue::Bytes {
                    bytes: vec![5],
                    text: None
                }
            ]
        );
        assert_eq!(t.cases[1].error.as_ref().map(|e| e.status), Some(-1));
    }

    #[test]
    fn a_bad_transcript_is_refused() {
        assert!(Transcript::read("end\n").is_err());
        assert!(Transcript::read("case a\n").is_err());
        assert!(Transcript::read("case a\nbatch\nend\n").is_err());
        assert!(Transcript::read("case a\nbatch\ncolumn 61 2 1 02 - -\nrow\nend\n").is_err());
    }

    #[test]
    fn the_corpus_plans_in_both_modes() {
        let files = load().expect("the abi cases read");
        let cases = Cases::of(&files);
        assert!(!cases.cases.is_empty());
        for mode in Mode::ALL {
            let script = plan(&cases, mode, Path::new("/tmp/x")).expect("plans");
            assert!(script.starts_with("open "));
            assert!(script.ends_with("close\n"));
            assert_eq!(script.matches("\nrun\n").count(), cases.cases.len());
        }
    }
}
