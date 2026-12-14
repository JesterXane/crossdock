//! `check-results` (JAM-1057 decisions 15 and 25ct; wiki CrossDB-CrossQL-Corpus-Format, "Running results"): every
//! live version 1 case runs in process through crossdb-ffi's C ABI exports, on a fresh database, and its outcome is
//! compared with the case's by [`crate::outcome::compare_case`], the comparison the C ABI conformance suite uses.
//! The calls follow the C driver (`crossdb-abi-conformance/driver/conformance.c`): prepare, bind, execute, fetch,
//! and every value read from the batch's own buffers.
#![allow(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb::abi::*;
use crossdb::exports::*;
use crossdb_crossql::parse::parse;
use crossdb_types::record::encode_value;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::binder::param_type;
use crate::corpus::Case;
use crate::outcome::{TBatch, TCase, TColumn, TError, TValue, by_text, unhex};
use crate::value::Value as CValue;

/// A database open through the C ABI, with one connection, closed and removed on drop.
pub struct Db {
    dir: PathBuf,
    db: *mut crossdb_db,
    conn: *mut crossdb_conn,
}

/// What a statement run returned: its batches and changed-row count, or its error.
type Ran = Result<(Vec<TBatch>, u64), Box<TError>>;

/// The bytes at `ptr`, or none for a null pointer.
///
/// # Safety
///
/// `ptr` is null or points at `len` readable bytes.
unsafe fn bytes<'a>(ptr: *const u8, len: u64) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        return &[];
    }
    // SAFETY: the caller's contract.
    unsafe { std::slice::from_raw_parts(ptr, len as usize) }
}

/// The text at `ptr`, lossily.
///
/// # Safety
///
/// As [`bytes`].
unsafe fn text(ptr: *const u8, len: u64) -> String {
    // SAFETY: the caller's contract.
    String::from_utf8_lossy(unsafe { bytes(ptr, len) }).into_owned()
}

// SAFETY: the C ABI lets a database handle be shared and a connection move between threads between calls (wiki
// CrossDB-C-ABI, "Handles and threads"). `Db` owns both and is not `Sync`, so only the thread that holds it calls
// through it, one call at a time.
unsafe impl Send for Db {}

impl Db {
    /// Opens a fresh database in `dir` (emptied first).
    pub fn open(dir: &Path) -> Result<Db, String> {
        let _ = std::fs::remove_dir_all(dir);
        let path = dir.to_string_lossy().into_owned();
        let mut o = crossdb_open_options::zeroed();
        o.size = std::mem::size_of::<crossdb_open_options>() as u32;
        o.abi_major = 1;
        o.abi_minor = 1;
        let mut db = std::ptr::null_mut();
        // SAFETY: the path, the options and `db` are live for the call.
        let s = unsafe { crossdb_open(path.as_ptr(), path.len() as u64, &o, &mut db) };
        if s != CROSSDB_OK {
            return Err(format!("crossdb_open {}: status {s}", dir.display()));
        }
        let mut conn = std::ptr::null_mut();
        // SAFETY: `db` is live and `conn` writable.
        let s = unsafe { crossdb_connect(db, &mut conn) };
        if s != CROSSDB_OK {
            // SAFETY: `db` is live and not used again.
            unsafe { crossdb_close(db) };
            return Err(format!("crossdb_connect: status {s}"));
        }
        Ok(Db {
            dir: dir.to_path_buf(),
            db,
            conn,
        })
    }

    /// The connection's last error, as the C driver prints it.
    fn error(&self, status: i32) -> Box<TError> {
        let mut e = crossdb_error_info::zeroed();
        e.size = std::mem::size_of::<crossdb_error_info>() as u32;
        // SAFETY: `conn` is live and `e` writable, with its size set.
        let s = unsafe { crossdb_conn_error(self.conn, &mut e) };
        if s != CROSSDB_OK {
            return Box::new(TError {
                status,
                sqlstate: "-".into(),
                code: format!("crossdb_conn_error failed with {s}"),
                crossql_code: None,
                span: None,
                message: None,
            });
        }
        let end = e.sqlstate.iter().position(|b| *b == 0).unwrap_or(5).min(5);
        // SAFETY: the record's pointers stay valid until the next call on the connection.
        let (code, crossql, message) = unsafe {
            (
                text(e.code, e.code_len),
                text(e.crossql_code, e.crossql_code_len),
                text(e.message, e.message_len),
            )
        };
        Box::new(TError {
            status: e.status,
            sqlstate: String::from_utf8_lossy(&e.sqlstate[..end]).into_owned(),
            code,
            crossql_code: (!crossql.is_empty()).then_some(crossql),
            span: (e.span_start_line != 0).then(|| {
                format!(
                    "{}:{}-{}:{}",
                    e.span_start_line, e.span_start_column, e.span_end_line, e.span_end_column
                )
            }),
            message: Some(message),
        })
    }

    /// Prepares, binds, executes and fetches one statement.
    pub fn run(&self, statement: &str, params: &[(String, CValue)]) -> Ran {
        let mut st = std::ptr::null_mut();
        // SAFETY: `conn` is live, the text is live for the call and `st` writable.
        let s = unsafe {
            crossdb_prepare(
                self.conn,
                CROSSDB_LANG_CROSSQL,
                statement.as_ptr(),
                statement.len() as u64,
                &mut st,
            )
        };
        if s != CROSSDB_OK {
            return Err(self.error(s));
        }
        let r = self.bind_and_run(st, params);
        // SAFETY: `st` is live and not used again.
        unsafe { crossdb_finalize(st) };
        r
    }

    fn bind_and_run(&self, st: *mut crossdb_stmt, params: &[(String, CValue)]) -> Ran {
        for (marker, v) in params {
            // Decision 25cw: the C ABI binds by number only, so a named marker is left unbound and execute refuses
            // the statement, naming it.
            if marker.starts_with('$') && !marker[1..].starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            let s = bind(st, marker, v).map_err(|m| {
                Box::new(TError {
                    status: CROSSDB_INVALID_ARGUMENT,
                    sqlstate: "-".into(),
                    code: format!("the runner can't bind {marker}: {m}"),
                    crossql_code: None,
                    span: None,
                    message: None,
                })
            })?;
            if s != CROSSDB_OK {
                return Err(self.error(s));
            }
        }
        // SAFETY: `st` is live; null options are allowed.
        let s = unsafe { crossdb_execute(st, std::ptr::null()) };
        if s != CROSSDB_OK {
            return Err(self.error(s));
        }
        let mut batches = Vec::new();
        loop {
            let mut b = std::ptr::null_mut();
            // SAFETY: `st` is live and `b` writable.
            let s = unsafe { crossdb_fetch(st, &mut b) };
            if s == CROSSDB_DONE {
                break;
            }
            if s != CROSSDB_OK {
                return Err(self.error(s));
            }
            let read = read_batch(b);
            // SAFETY: `b` is live and not used again.
            unsafe { crossdb_batch_release(b) };
            batches.push(read.map_err(|m| {
                Box::new(TError {
                    status: CROSSDB_INVALID_ARGUMENT,
                    sqlstate: "-".into(),
                    code: format!("a batch doesn't read: {m}"),
                    crossql_code: None,
                    span: None,
                    message: None,
                })
            })?);
        }
        let mut changes = 0u64;
        // SAFETY: `st` is live and `changes` writable.
        let s = unsafe { crossdb_changes(st, &mut changes) };
        if s != CROSSDB_OK {
            return Err(self.error(s));
        }
        Ok((batches, changes))
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: both handles are live and not used again.
        unsafe {
            crossdb_disconnect(self.conn);
            crossdb_close(self.db);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The ABI index of a marker: `$<n>` and `?<n>` are index n.
fn marker_index(m: &str) -> Result<u32, String> {
    m.strip_prefix('$')
        .or_else(|| m.strip_prefix('?'))
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| "the C ABI binds by number only (decision 22)".to_string())
}

/// Binds one parameter, typed as the binder gate types it ([`param_type`]).
fn bind(st: *mut crossdb_stmt, marker: &str, v: &CValue) -> Result<i32, String> {
    let index = marker_index(marker)?;
    let Some(ty) = param_type(v) else {
        let mut value = crossdb_value::zeroed();
        value.size = std::mem::size_of::<crossdb_value>() as u32;
        value.is_null = 1;
        // SAFETY: `st` is live and `value` is live for the call.
        return Ok(unsafe { crossdb_bind(st, index, &value) });
    };
    let d = ty.descriptor();
    let text = match v {
        CValue::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        CValue::Exact(t) | CValue::Approx(t) | CValue::Text(t) | CValue::Document(t) => t.clone(),
        CValue::Typed(_, t) => t.clone(),
        CValue::Binary(h) => {
            let b = unhex(&h.to_ascii_lowercase()).ok_or("bad binary")?;
            let bytes = encode_value(&ty, &Value::Binary(b)).map_err(|e| e.to_string())?;
            return Ok(bind_bytes(st, index, &d, &bytes));
        }
        other => return Err(format!("{other} isn't a parameter value")),
    };
    if by_text(&ty) {
        // SAFETY: `st` is live; the descriptor and text are live for the call.
        return Ok(unsafe {
            crossdb_bind_text(
                st,
                index,
                d.as_ptr(),
                d.len() as u64,
                text.as_ptr(),
                text.len() as u64,
            )
        });
    }
    let value = Value::parse(&ty, &text).map_err(|e| format!("{ty} {text:?}: {e}"))?;
    let bytes = encode_value(&ty, &value).map_err(|e| e.to_string())?;
    Ok(bind_bytes(st, index, &d, &bytes))
}

fn bind_bytes(st: *mut crossdb_stmt, index: u32, d: &[u8], bytes: &[u8]) -> i32 {
    let mut value = crossdb_value::zeroed();
    value.size = std::mem::size_of::<crossdb_value>() as u32;
    value.descriptor = d.as_ptr();
    value.descriptor_len = d.len() as u64;
    value.bytes = bytes.as_ptr();
    value.bytes_len = bytes.len() as u64;
    // SAFETY: `st` is live and `value`'s buffers are live for the call.
    unsafe { crossdb_bind(st, index, &value) }
}

/// One value's canonical text, through `crossdb_value_text` (DB 27 decision 35).
fn value_text(b: *mut crossdb_batch, column: u32, row: u64) -> Result<String, String> {
    let mut need = 0u64;
    let mut probe = [0u8; 1];
    // SAFETY: `b` is live; the probe buffer has capacity 0 and `need` is writable.
    let s = unsafe { crossdb_value_text(b, column, row, probe.as_mut_ptr(), 0, &mut need) };
    if s != CROSSDB_OK && s != CROSSDB_INVALID_ARGUMENT {
        return Err(format!("crossdb_value_text: status {s}"));
    }
    let mut buf = vec![0u8; need as usize + 1];
    // SAFETY: `b` is live and `buf` has `need` writable bytes.
    let s = unsafe { crossdb_value_text(b, column, row, buf.as_mut_ptr(), need, &mut need) };
    if s != CROSSDB_OK {
        return Err(format!("crossdb_value_text with room: status {s}"));
    }
    buf.truncate(need as usize);
    String::from_utf8(buf).map_err(|_| "canonical text isn't UTF-8".to_string())
}

/// Reads one batch from its own buffers, as the C driver's `put_batch` does.
fn read_batch(b: *mut crossdb_batch) -> Result<TBatch, String> {
    let mut h: *const crossdb_batch_header = std::ptr::null();
    // SAFETY: `b` is live and `h` writable.
    let s = unsafe { crossdb_batch_info(b, &mut h) };
    if s != CROSSDB_OK || h.is_null() {
        return Err(format!("crossdb_batch_info: status {s}"));
    }
    // SAFETY: the header is valid until the batch is released.
    let h = unsafe { &*h };
    let cols: &[crossdb_column] = if h.column_count == 0 {
        &[]
    } else {
        // SAFETY: `columns` points at `column_count` columns while the batch lives.
        unsafe { std::slice::from_raw_parts(h.columns, h.column_count as usize) }
    };
    let mut out = TBatch {
        columns: Vec::new(),
        rows: Vec::new(),
    };
    for c in cols {
        let labels: &[crossdb_str] = if c.label_count == 0 {
            &[]
        } else {
            // SAFETY: `labels` points at `label_count` strings while the batch lives.
            unsafe { std::slice::from_raw_parts(c.labels, c.label_count as usize) }
        };
        // SAFETY: every pointer of the column is valid for its length while the batch lives.
        out.columns.push(unsafe {
            TColumn {
                name: text(c.name, c.name_len),
                type_code: c.type_code,
                layout: c.layout,
                descriptor: bytes(c.descriptor, c.descriptor_len).to_vec(),
                graph: text(c.graph, c.graph_len),
                labels: labels.iter().map(|l| text(l.ptr, l.len)).collect(),
            }
        });
    }
    for r in 0..h.row_count {
        let mut row = Vec::with_capacity(cols.len());
        for (i, c) in cols.iter().enumerate() {
            // SAFETY: the validity bitmap has a bit for every row.
            let valid = unsafe { (*c.validity.add((r / 64) as usize) >> (r % 64)) & 1 } == 1;
            if !valid {
                row.push(TValue::Null);
                continue;
            }
            let v = match c.layout {
                CROSSDB_LAYOUT_FIXED => {
                    let w = c.width as u64;
                    // SAFETY: fixed-width data holds `width` bytes per row.
                    let b = unsafe { bytes(c.data.add((r * w) as usize), w) };
                    TValue::Bytes {
                        bytes: b.to_vec(),
                        text: None,
                    }
                }
                CROSSDB_LAYOUT_VARIABLE => {
                    // SAFETY: the offsets array has one end offset per row.
                    let (start, end) = unsafe {
                        (
                            if r == 0 {
                                0
                            } else {
                                *c.offsets.add(r as usize - 1)
                            },
                            *c.offsets.add(r as usize),
                        )
                    };
                    // SAFETY: the row's bytes lie between its offsets in `data`.
                    let b = unsafe { bytes(c.data.add(start as usize), end - start) };
                    TValue::Bytes {
                        bytes: b.to_vec(),
                        text: None,
                    }
                }
                CROSSDB_LAYOUT_ELEMENT => {
                    let mut index = [0u8; 4];
                    // SAFETY: element data holds a 4-byte index per row.
                    index.copy_from_slice(unsafe { bytes(c.data.add((r * 4) as usize), 4) });
                    let index = u32::from_le_bytes(index) as u64;
                    let edge = c.type_code == Type::Edge.code();
                    let (table, count) = if edge {
                        (h.edges, h.edge_count)
                    } else {
                        (h.nodes, h.node_count)
                    };
                    if index >= count {
                        return Err("an element index is past its table".into());
                    }
                    // SAFETY: `table` holds `count` elements while the batch lives.
                    let e = unsafe { &*table.add(index as usize) };
                    TValue::Element {
                        graph: e.graph,
                        label: e.label,
                        // SAFETY: the element's key is valid for its length while the batch lives.
                        key: unsafe { bytes(e.key, e.key_len) }.to_vec(),
                    }
                }
                CROSSDB_LAYOUT_HANDLE => {
                    let mut handle = [0u8; 8];
                    // SAFETY: handle data holds an 8-byte handle per row.
                    handle.copy_from_slice(unsafe { bytes(c.data.add((r * 8) as usize), 8) });
                    let (mut p, mut len) = (std::ptr::null(), 0u64);
                    // SAFETY: `b` is live and both outputs are writable.
                    let s = unsafe {
                        crossdb_value_fetch(b, u64::from_le_bytes(handle), &mut p, &mut len)
                    };
                    if s != CROSSDB_OK {
                        return Err(format!("crossdb_value_fetch: status {s}"));
                    }
                    TValue::Bytes {
                        // SAFETY: the fetched bytes are valid until the batch is released.
                        bytes: unsafe { bytes(p, len) }.to_vec(),
                        text: None,
                    }
                }
                other => return Err(format!("unknown layout {other}")),
            };
            let v = match v {
                TValue::Bytes { bytes, .. } if type_by_text(c.type_code) => TValue::Bytes {
                    bytes,
                    text: Some(value_text(b, i as u32, r)?),
                },
                v => v,
            };
            row.push(v);
        }
        out.rows.push(row);
    }
    Ok(out)
}

/// The C driver's `by_text`, by type code.
fn type_by_text(code: u8) -> bool {
    [
        Type::Int128,
        Type::Int256,
        Type::UInt128,
        Type::UInt256,
        Type::Float16,
        Type::Float128,
        Type::Float256,
        Type::Decimal {
            precision: 10,
            scale: 0,
        },
    ]
    .iter()
    .any(|t| t.code() == code)
}

/// The 1-based line and column of byte `at` in `text`.
fn line_col(text: &str, at: usize) -> (usize, usize) {
    let before = &text[..at];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

/// Moves a `l:c-l:c` span of a statement that starts at `(line, col)` of the case text into the case text's terms.
fn shift_span(span: &str, (line, col): (usize, usize)) -> String {
    let shift = |p: &str| -> Option<String> {
        let (l, c) = p.split_once(':')?;
        let (l, c): (usize, usize) = (l.parse().ok()?, c.parse().ok()?);
        Some(if l == 1 {
            format!("{line}:{}", c + col - 1)
        } else {
            format!("{}:{c}", l + line - 1)
        })
    };
    match span.split_once('-') {
        Some((a, b)) => match (shift(a), shift(b)) {
            (Some(a), Some(b)) => format!("{a}-{b}"),
            _ => span.to_string(),
        },
        None => span.to_string(),
    }
}

/// Splits CrossQL text into its statements' texts, each with where it starts; a text that doesn't parse stays whole,
/// so its error comes back from `crossdb_prepare` with its span in the text's own terms.
pub fn statements(text: &str) -> Vec<(&str, (usize, usize))> {
    let script = parse(text);
    if !script.is_ok() || script.statements.is_empty() {
        return vec![(text, (1, 1))];
    }
    script
        .statements
        .iter()
        .map(|s| {
            let (a, b) = (s.span.start as usize, s.span.end as usize);
            (&text[a..b], line_col(text, a))
        })
        .collect()
}

/// Runs one case on `db` (its setups already run): each statement in order, the last with the case's parameters.
/// The outcome is the first error, or the last statement's batches and changed-row count.
pub fn run_case(db: &Db, c: &Case) -> TCase {
    let parts = statements(&c.query);
    let mut out = TCase {
        id: c.id.clone(),
        ..TCase::default()
    };
    for (n, (st, at)) in parts.iter().enumerate() {
        let last = n + 1 == parts.len();
        let params = if last { c.params.as_slice() } else { &[] };
        match db.run(st, params) {
            Ok((batches, changes)) => {
                if last {
                    out.batches = batches;
                    out.affected = Some(changes);
                }
            }
            Err(mut e) => {
                e.span = e.span.map(|s| shift_span(&s, *at));
                out.error = Some(*e);
                return out;
            }
        }
    }
    out
}

/// Runs a setup's statements; the first failure names the statement.
pub fn run_setup(db: &Db, id: &str, text: &str) -> Result<(), String> {
    for (st, _) in statements(text) {
        if let Err(e) = db.run(st, &[]) {
            return Err(format!(
                "setup {id}: `{st}` failed: {} {} {}: {}",
                e.sqlstate,
                e.crossql_code.as_deref().unwrap_or(&e.code),
                e.span.as_deref().unwrap_or("-"),
                e.message.as_deref().unwrap_or("")
            ));
        }
    }
    Ok(())
}

/// What `check-results` ran.
#[derive(Debug, Default)]
pub struct Results {
    /// Cases run and matched.
    pub matched: usize,
    /// Equivalence pairs whose two outcomes matched.
    pub pairs: usize,
}

/// A frozen case whose expected run-time error is wrong, with the error it runs to and the reason. A later corpus
/// file adds the corrected case (user decision 31, as [`crate::binder::OVERRIDES`] does for bind errors).
struct Correction {
    case: &'static str,
    code: &'static str,
    span: &'static str,
    #[allow(dead_code)]
    reason: &'static str,
}

const CORRECTIONS: &[Correction] = &[Correction {
    case: "ddl-create-or-replace-with-dependents",
    code: "CQ-DDL-0003",
    span: "1:1-1:67",
    reason: "the statement is 66 characters, so its exclusive end is column 67, not 68. The corrected case is \
             ddl-04.cqc's ddl-create-or-replace-with-dependents-span",
}];

/// Compares a version 1 case's outcome: decision 25cv (a valid case with no result block must only succeed), the
/// binder's overrides and the corrections of frozen cases, and the known list.
fn compare(c: &Case, t: &TCase) -> Result<(), String> {
    if let Some(k) = crate::known::find(&c.id) {
        return k.check(t);
    }
    if let Some(r) = CORRECTIONS.iter().find(|r| r.case == c.id) {
        return match &t.error {
            Some(e)
                if e.crossql_code.as_deref() == Some(r.code)
                    && e.span.as_deref() == Some(r.span) =>
            {
                Ok(())
            }
            _ => Err(format!(
                "the correction expects {} {}, got {}",
                r.code,
                r.span,
                describe(t)
            )),
        };
    }
    if let Some(o) = crate::binder::OVERRIDES.iter().find(|o| o.case == c.id) {
        return match (o.code, &t.error) {
            (None, None) => Ok(()),
            (Some(code), Some(e))
                if e.crossql_code.as_deref() == Some(code) && e.span.as_deref() == Some(o.span) =>
            {
                Ok(())
            }
            _ => Err(format!(
                "the binder's override expects {} {}, got {}",
                o.code.unwrap_or("success"),
                o.span,
                describe(t)
            )),
        };
    }
    if matches!(c.expect, crate::corpus::Expect::Valid) && c.result.is_none() {
        return match &t.error {
            None => Ok(()),
            Some(_) => Err(format!("expected valid, got {}", describe(t))),
        };
    }
    crate::outcome::compare_case(c, t)
}

/// An outcome in one line, for a problem message.
pub(crate) fn describe(t: &TCase) -> String {
    match &t.error {
        None => format!("success with {} batches", t.batches.len()),
        Some(e) => format!(
            "error {} {} {} {}{}",
            e.status,
            e.sqlstate,
            e.crossql_code.as_deref().unwrap_or(&e.code),
            e.span.as_deref().unwrap_or("-"),
            e.message
                .as_ref()
                .map(|m| format!(": {m}"))
                .unwrap_or_default()
        ),
    }
}

/// One batch's column types (type code and descriptor) and its rows.
type Meaning = (Vec<(u8, Vec<u8>)>, Vec<Vec<TValue>>);

/// A batch list with names left out and each batch's rows sorted: equal for two queries with the same meaning.
fn meaning(batches: &[TBatch]) -> Vec<Meaning> {
    batches
        .iter()
        .map(|b| {
            let mut rows = b.rows.clone();
            rows.sort_by_key(|r| format!("{r:?}"));
            (
                b.columns
                    .iter()
                    .map(|c| (c.type_code, c.descriptor.clone()))
                    .collect(),
                rows,
            )
        })
        .collect()
}

/// Runs every live case of `files` (version 1) through the C ABI and compares each outcome; `scratch` holds the
/// fresh databases.
pub fn against_results(
    files: &[crate::check::Loaded],
    scratch: &Path,
    problems: &mut Vec<String>,
) -> Results {
    use std::collections::BTreeMap;

    use crate::corpus::Item;
    let setups: BTreeMap<&str, &str> = files
        .iter()
        .flat_map(|f| &f.file.items)
        .filter_map(|i| match i {
            Item::Setup(s) => Some((s.id.as_str(), s.statements.as_str())),
            _ => None,
        })
        .collect();
    let mut outcomes: BTreeMap<&str, TCase> = BTreeMap::new();
    let mut results = Results::default();
    for f in files {
        for item in &f.file.items {
            let Item::Case(c) = item else { continue };
            let at = format!("{}:{}: case {}", f.name, c.line, c.id);
            let db = match Db::open(&scratch.join(&c.id)) {
                Ok(db) => db,
                Err(m) => {
                    problems.push(format!("{at}: {m}"));
                    continue;
                }
            };
            // Decision 25cu: the corpus checks results, not plans, so full scans are allowed.
            let ready =
                run_setup(&db, "scan-policy", "SET SESSION SCAN POLICY ALLOW").and_then(|()| {
                    c.given
                        .iter()
                        .try_for_each(|g| match setups.get(g.as_str()) {
                            Some(text) => run_setup(&db, g, text),
                            None => Err(format!("given {g} names no setup")),
                        })
                });
            if let Err(m) = ready {
                problems.push(format!("{at}: {m}"));
                continue;
            }
            let t = run_case(&db, c);
            match compare(c, &t) {
                Ok(()) => results.matched += 1,
                Err(m) => problems.push(format!("{at}: {m}")),
            }
            // A pair with a side on the known list has nothing to compare yet.
            if let Some(e) = &c.equiv
                && let Some(other) = outcomes.get(e.as_str())
                && crate::known::find(e).is_none()
                && crate::known::find(&c.id).is_none()
            {
                if meaning(&other.batches) == meaning(&t.batches)
                    && other.error.is_none()
                    && t.error.is_none()
                {
                    results.pairs += 1;
                } else {
                    problems.push(format!(
                        "{at}: its result differs from its equivalent case {e}'s"
                    ));
                }
            }
            outcomes.insert(c.id.as_str(), t);
        }
    }
    results
}
