//! DB 27's visual demo (JAM-754): CrossDB's embedded mode through its C ABI. Every call here goes through the
//! library's `extern "C"` exports, exactly as a C or C# caller's would; the demo reads results only from the
//! batches the library returns. `main.rs` runs the scenes and the interactive `shell`.

use std::path::Path;

use crossdb::abi::*;
use crossdb::exports::*;
use crossdb_types::ty::Type;

/// One failed call's status and its error record.
#[derive(Clone, Debug)]
pub struct Failure {
    pub status: i32,
    pub sqlstate: String,
    pub code: String,
    pub message: String,
    pub crossql_code: String,
    pub span: String,
    pub fields: Vec<(String, String)>,
    /// C ABI 1.1: the pipe step that holds the span's start (0 for none) and its keyword.
    pub pipe_step: u32,
    pub pipe_step_keyword: String,
    /// C ABI 1.1: the data model the error belongs to, or empty.
    pub model: String,
}

impl Failure {
    /// `CROSSDB_PANIC 55000 ConnectionPoisoned: …`, with the CrossQL code and span when the record has them.
    pub fn line(&self) -> String {
        let mut s = format!(
            "{} {} {}",
            status_name(self.status),
            self.sqlstate,
            self.code
        );
        if !self.crossql_code.is_empty() {
            s.push_str(&format!(" {} at {}", self.crossql_code, self.span));
        }
        s.push_str(&format!(": {}", self.message));
        s
    }

    pub fn field(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// The C name of a status code.
pub fn status_name(status: i32) -> &'static str {
    match status {
        CROSSDB_OK => "CROSSDB_OK",
        CROSSDB_DONE => "CROSSDB_DONE",
        CROSSDB_TIMEOUT => "CROSSDB_TIMEOUT",
        CROSSDB_ERROR => "CROSSDB_ERROR",
        CROSSDB_MISUSE => "CROSSDB_MISUSE",
        CROSSDB_INVALID_ARGUMENT => "CROSSDB_INVALID_ARGUMENT",
        CROSSDB_PANIC => "CROSSDB_PANIC",
        CROSSDB_POISONED => "CROSSDB_POISONED",
        CROSSDB_IN_USE => "CROSSDB_IN_USE",
        CROSSDB_VERSION_MISMATCH => "CROSSDB_VERSION_MISMATCH",
        CROSSDB_QUEUE_FULL => "CROSSDB_QUEUE_FULL",
        _ => "CROSSDB_?",
    }
}

fn text(ptr: *const u8, len: u64) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    // SAFETY: the library guarantees `len` readable bytes at `ptr` until the next call on the same handle, and
    // this copies them before any other call.
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len as usize) }).into_owned()
}

fn read_error(status: i32, info: &crossdb_error_info) -> Box<Failure> {
    let fields = (0..info.field_count as usize)
        .map(|n| {
            // SAFETY: `fields` holds `field_count` entries until the next call on the handle.
            let f = unsafe { &*info.fields.add(n) };
            (text(f.key, f.key_len), text(f.value, f.value_len))
        })
        .collect();
    let span = if info.span_start_line == 0 {
        String::new()
    } else {
        format!(
            "{}:{}-{}:{}",
            info.span_start_line, info.span_start_column, info.span_end_line, info.span_end_column
        )
    };
    Box::new(Failure {
        status,
        sqlstate: String::from_utf8_lossy(&info.sqlstate[..5]).into_owned(),
        code: text(info.code, info.code_len),
        message: text(info.message, info.message_len),
        crossql_code: text(info.crossql_code, info.crossql_code_len),
        span,
        fields,
        pipe_step: info.pipe_step,
        pipe_step_keyword: text(info.pipe_step_keyword, info.pipe_step_keyword_len),
        model: text(info.model, info.model_len),
    })
}

fn info() -> crossdb_error_info {
    let mut i = crossdb_error_info::zeroed();
    i.size = size_of::<crossdb_error_info>() as u32;
    i
}

/// The library's ABI version as `major.minor`.
pub fn abi_version() -> (u32, u32) {
    let v = crossdb_abi_version();
    (v >> 16, v & 0xFFFF)
}

/// A database handle.
pub struct Db(*mut crossdb_db);

impl Db {
    /// Opens `dir` as a caller built for this ABI.
    pub fn open(dir: &Path) -> Result<Db, Box<Failure>> {
        Db::open_as(dir, CROSSDB_ABI_MAJOR as u16, CROSSDB_ABI_MINOR as u16)
    }

    /// Opens `dir` as a caller built for `major.minor`.
    pub fn open_as(dir: &Path, major: u16, minor: u16) -> Result<Db, Box<Failure>> {
        let path = dir.to_string_lossy().into_owned();
        let mut o = crossdb_open_options::zeroed();
        o.size = size_of::<crossdb_open_options>() as u32;
        o.abi_major = major;
        o.abi_minor = minor;
        let mut db = std::ptr::null_mut();
        // SAFETY: the path, the options and `db` are live for the call.
        let s = unsafe { crossdb_open(path.as_ptr(), path.len() as u64, &o, &mut db) };
        let handle = Db(db);
        if s == CROSSDB_OK {
            return Ok(handle);
        }
        let f = handle.error(s);
        // A failed open still writes a handle; only crossdb_db_error and crossdb_close work on it.
        // SAFETY: `db` is the failed handle, freed once.
        unsafe { crossdb_close(db) };
        Err(f)
    }

    fn error(&self, status: i32) -> Box<Failure> {
        let mut i = info();
        // SAFETY: the handle is live and `i` writable.
        unsafe { crossdb_db_error(self.0, &mut i) };
        read_error(status, &i)
    }

    pub fn connect(&self) -> Result<Conn, Box<Failure>> {
        let mut c = std::ptr::null_mut();
        // SAFETY: the handle is live and `c` writable.
        let s = unsafe { crossdb_connect(self.0, &mut c) };
        if s == CROSSDB_OK {
            Ok(Conn(c))
        } else {
            Err(self.error(s))
        }
    }

    /// The process-wide metrics line (wiki CrossDB-C-ABI, "Metrics").
    pub fn metrics(&self) -> Result<String, Box<Failure>> {
        let mut need = 0u64;
        // SAFETY: the handle is live; a zero capacity asks for the length.
        let s = unsafe { crossdb_metrics(self.0, std::ptr::null_mut(), 0, &mut need) };
        if s != CROSSDB_OK && s != CROSSDB_INVALID_ARGUMENT {
            return Err(self.error(s));
        }
        let mut buf = vec![0u8; need as usize];
        // SAFETY: `buf` holds `need` writable bytes.
        let s = unsafe { crossdb_metrics(self.0, buf.as_mut_ptr(), need, &mut need) };
        if s != CROSSDB_OK {
            return Err(self.error(s));
        }
        buf.truncate(need as usize);
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    pub fn close(self) -> Result<(), Box<Failure>> {
        // SAFETY: the handle is live; on success it is freed.
        let s = unsafe { crossdb_close(self.0) };
        if s == CROSSDB_OK {
            Ok(())
        } else {
            Err(self.error(s))
        }
    }
}

/// A parameter, as its type name and canonical text. Types C holds no native form for go through
/// `crossdb_bind_text` (decision 35); the rest are encoded to their value bytes and go through `crossdb_bind`.
pub struct Param {
    pub ty: Type,
    pub text: String,
}

impl Param {
    pub fn new(type_name: &str, text: &str) -> Result<Param, String> {
        let ty = Type::parse(type_name).map_err(|e| format!("{type_name}: {e:?}"))?;
        Ok(Param {
            ty,
            text: text.to_string(),
        })
    }

    /// Whether it goes through `crossdb_bind_text`.
    pub fn by_text(&self) -> bool {
        matches!(
            self.ty.code(),
            0x06 | 0x07 | 0x0C | 0x0D | 0x0E | 0x0F | 0x12 | 0x13
        )
    }
}

/// One batch: its columns (name and type) and its rows, each value as its canonical text (`None` for NULL), read
/// with `crossdb_value_text`.
#[derive(Debug, Default)]
pub struct Batch {
    pub columns: Vec<(String, String)>,
    pub rows: Vec<Vec<Option<String>>>,
    pub graph: Vec<String>,
}

/// A connection handle.
pub struct Conn(*mut crossdb_conn);

impl Conn {
    fn error(&self, status: i32) -> Box<Failure> {
        let mut i = info();
        // SAFETY: the handle is live and `i` writable.
        unsafe { crossdb_conn_error(self.0, &mut i) };
        read_error(status, &i)
    }

    /// Prepares `text` in `language`, binds `params`, executes on the calling thread and reads every batch.
    pub fn run(
        &self,
        language: u32,
        text: &str,
        params: &[Param],
    ) -> Result<Vec<Batch>, Box<Failure>> {
        self.run_counted(language, text, params).map(|(b, _)| b)
    }

    /// As [`Conn::run`], with the rows the statement changed (`crossdb_changes`, C ABI 1.1).
    pub fn run_counted(
        &self,
        language: u32,
        text: &str,
        params: &[Param],
    ) -> Result<(Vec<Batch>, u64), Box<Failure>> {
        let mut stmt = std::ptr::null_mut();
        // SAFETY: the handle is live, the text is live for the call and `stmt` writable.
        let s = unsafe {
            crossdb_prepare(
                self.0,
                language,
                text.as_ptr(),
                text.len() as u64,
                &mut stmt,
            )
        };
        if s != CROSSDB_OK {
            return Err(self.error(s));
        }
        let result = self.bind_and_run(stmt, params);
        // On a poisoned connection only crossdb_disconnect frees the statement, so a refusal is expected here.
        // SAFETY: `stmt` is live and freed once.
        unsafe { crossdb_finalize(stmt) };
        result
    }

    fn bind_and_run(
        &self,
        stmt: *mut crossdb_stmt,
        params: &[Param],
    ) -> Result<(Vec<Batch>, u64), Box<Failure>> {
        for (n, p) in params.iter().enumerate() {
            let descriptor = p.ty.descriptor();
            let index = n as u32 + 1;
            let s = if p.by_text() {
                // SAFETY: the statement is live; the descriptor and text are live for the call.
                unsafe {
                    crossdb_bind_text(
                        stmt,
                        index,
                        descriptor.as_ptr(),
                        descriptor.len() as u64,
                        p.text.as_ptr(),
                        p.text.len() as u64,
                    )
                }
            } else {
                let value = crossdb_types::value::Value::parse(&p.ty, &p.text).map_err(|e| {
                    Box::new(Failure {
                        status: CROSSDB_INVALID_ARGUMENT,
                        sqlstate: "22023".into(),
                        code: "InvalidArgument".into(),
                        message: format!("{} is not a {}: {e:?}", p.text, p.ty.name()),
                        crossql_code: String::new(),
                        span: String::new(),
                        fields: Vec::new(),
                        pipe_step: 0,
                        pipe_step_keyword: String::new(),
                        model: String::new(),
                    })
                })?;
                let bytes = crossdb_types::record::encode_value(&p.ty, &value).map_err(|e| {
                    Box::new(Failure {
                        status: CROSSDB_INVALID_ARGUMENT,
                        sqlstate: "22023".into(),
                        code: "InvalidArgument".into(),
                        message: format!("{e:?}"),
                        crossql_code: String::new(),
                        span: String::new(),
                        fields: Vec::new(),
                        pipe_step: 0,
                        pipe_step_keyword: String::new(),
                        model: String::new(),
                    })
                })?;
                let mut v = crossdb_value::zeroed();
                v.size = size_of::<crossdb_value>() as u32;
                v.descriptor = descriptor.as_ptr();
                v.descriptor_len = descriptor.len() as u64;
                v.bytes = bytes.as_ptr();
                v.bytes_len = bytes.len() as u64;
                // SAFETY: the statement is live; `v` and the buffers it points to are live for the call.
                unsafe { crossdb_bind(stmt, index, &v) }
            };
            if s != CROSSDB_OK {
                return Err(self.error(s));
            }
        }
        // SAFETY: the statement is live; no options.
        let s = unsafe { crossdb_execute(stmt, std::ptr::null()) };
        if s != CROSSDB_OK {
            return Err(self.error(s));
        }
        let mut out = Vec::new();
        loop {
            let mut batch = std::ptr::null_mut();
            // SAFETY: the statement is live and `batch` writable.
            let s = unsafe { crossdb_fetch(stmt, &mut batch) };
            if s == CROSSDB_DONE {
                let mut changes = 0u64;
                // SAFETY: the statement is live and `changes` writable.
                let s = unsafe { crossdb_changes(stmt, &mut changes) };
                if s != CROSSDB_OK {
                    return Err(self.error(s));
                }
                return Ok((out, changes));
            }
            if s != CROSSDB_OK {
                return Err(self.error(s));
            }
            out.push(read_batch(batch));
        }
    }

    pub fn disconnect(self) -> Result<(), Box<Failure>> {
        // SAFETY: the handle is live; on success it is freed with its statements.
        let s = unsafe { crossdb_disconnect(self.0) };
        if s == CROSSDB_OK {
            Ok(())
        } else {
            Err(self.error(s))
        }
    }
}

/// Reads a batch's columns and values, then releases it.
fn read_batch(batch: *mut crossdb_batch) -> Batch {
    let mut header = std::ptr::null();
    // SAFETY: the batch is live and `header` writable.
    let s = unsafe { crossdb_batch_info(batch, &mut header) };
    assert_eq!(s, CROSSDB_OK, "crossdb_batch_info");
    // SAFETY: the header lives until the batch is released, below.
    let h = unsafe { &*header };
    let mut out = Batch::default();
    for c in 0..h.column_count as usize {
        // SAFETY: `columns` holds `column_count` entries.
        let col = unsafe { &*h.columns.add(c) };
        let descriptor = if col.descriptor_len == 0 {
            &[][..]
        } else {
            // SAFETY: the descriptor is `descriptor_len` bytes, live with the batch.
            unsafe { std::slice::from_raw_parts(col.descriptor, col.descriptor_len as usize) }
        };
        let ty = Type::decode_descriptor(descriptor, 0)
            .map(|(t, _)| t.name())
            .unwrap_or_else(|_| format!("type 0x{:02x}", col.type_code));
        out.columns.push((text(col.name, col.name_len), ty));
        if col.graph_len > 0 {
            let labels: Vec<String> = (0..col.label_count as usize)
                .map(|l| {
                    // SAFETY: `labels` holds `label_count` entries.
                    let s = unsafe { &*col.labels.add(l) };
                    text(s.ptr, s.len)
                })
                .collect();
            out.graph.push(format!(
                "{}: graph {}, labels {}",
                text(col.name, col.name_len),
                text(col.graph, col.graph_len),
                labels.join("|")
            ));
        }
    }
    for r in 0..h.row_count {
        let mut row = Vec::new();
        for c in 0..h.column_count {
            // SAFETY: `columns` holds `column_count` entries.
            let col = unsafe { &*h.columns.add(c as usize) };
            // SAFETY: the validity bitmask holds one bit per row.
            let valid = unsafe { *col.validity.add((r / 64) as usize) } >> (r % 64) & 1 == 1;
            row.push(valid.then(|| value_text(batch, c, r)));
        }
        out.rows.push(row);
    }
    // SAFETY: the batch is live and released once; nothing borrowed from it outlives this call.
    unsafe { crossdb_batch_release(batch) };
    out
}

fn value_text(batch: *mut crossdb_batch, column: u32, row: u64) -> String {
    let mut need = 0u64;
    // SAFETY: the batch is live; a zero capacity asks for the length.
    unsafe { crossdb_value_text(batch, column, row, std::ptr::null_mut(), 0, &mut need) };
    let mut buf = vec![0u8; need as usize];
    // SAFETY: `buf` holds `need` writable bytes.
    let s = unsafe { crossdb_value_text(batch, column, row, buf.as_mut_ptr(), need, &mut need) };
    assert_eq!(s, CROSSDB_OK, "crossdb_value_text");
    buf.truncate(need as usize);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Prints batches as a table, values shortened to `width` characters.
pub fn table(batches: &[Batch], width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rows = 0;
    for b in batches {
        if out.is_empty() {
            out.push(
                b.columns
                    .iter()
                    .map(|(n, t)| format!("{n} {t}"))
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
            for g in &b.graph {
                out.push(format!("  ({g})"));
            }
        }
        for r in &b.rows {
            rows += 1;
            out.push(
                r.iter()
                    .map(|v| match v {
                        None => "NULL".to_string(),
                        Some(s) if s.chars().count() > width => {
                            format!(
                                "{}… ({} chars)",
                                s.chars().take(width).collect::<String>(),
                                s.chars().count()
                            )
                        }
                        Some(s) => s.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
        }
    }
    out.push(format!(
        "({rows} row{}, {} batch{})",
        if rows == 1 { "" } else { "s" },
        batches.len(),
        if batches.len() == 1 { "" } else { "es" }
    ));
    out
}

/// Scene 3's values: one per DB 23 type a parameter can carry, as type name and canonical text.
pub const ROUND_TRIP: &[(&str, &str)] = &[
    ("BOOLEAN", "true"),
    ("INT8", "-128"),
    ("INT16", "-32768"),
    ("INT32", "2147483647"),
    ("INT64", "-9223372036854775808"),
    ("INT128", "-170141183460469231731687303715884105728"),
    (
        "INT256",
        "57896044618658097711785492504343953926634992332820282019728792003956564819967",
    ),
    ("UINT8", "255"),
    ("UINT16", "65535"),
    ("UINT32", "4294967295"),
    ("UINT64", "18446744073709551615"),
    ("UINT128", "340282366920938463463374607431768211455"),
    ("UINT256", "1"),
    ("DECIMAL(10,2)", "12345678.90"),
    ("FLOAT16", "1.5"),
    ("FLOAT32", "0.5"),
    ("FLOAT64", "-2.25"),
    ("FLOAT128", "0.25"),
    ("FLOAT256", "-3"),
    ("TEXT", "O'Brien says héllo"),
    ("BINARY", "\\x00ff10"),
    ("DATE", "2026-12-12"),
    ("TIME", "13:45:30"),
    ("TIME WITH TIME ZONE", "13:45:30+02:00"),
    ("TIMESTAMP", "2026-12-12 13:45:30"),
    ("TIMESTAMP WITH TIME ZONE", "2026-12-12 13:45:30+00:00"),
    ("INTERVAL YEAR TO MONTH", "1-6"),
    ("INTERVAL DAY TO SECOND", "2 03:04:05"),
    ("UUID", "123e4567-e89b-12d3-a456-426614174000"),
    ("JSON", "{\"a\":1}"),
    ("DOCUMENT", "{\"a\":[1,null]}"),
    ("HIERARCHY", "/1/3/"),
    ("INT ARRAY", "ARRAY[1, 2, 3]"),
    ("TEXT MULTISET", "MULTISET['a', 'b']"),
    ("ROW(a INT, b TEXT)", "ROW(1, 'x')"),
];
