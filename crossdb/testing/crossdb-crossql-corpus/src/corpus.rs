//! The `crossql-corpus/1` and `/2` file formats (wiki: CrossDB-CrossQL-Corpus-Format): [`read`] and [`write`].
//!
//! The reader is strict, so every file it accepts is in canonical form and `write(read(f)) == f`. It never panics,
//! and it uses memory bounded by its input: values nest at most [`crate::value::MAX_DEPTH`] deep. Every error names
//! the line, the byte offset and the field.
#![forbid(unsafe_code)]

use std::fmt;

use crate::value::{Ident, Scan, Value, is_regular};

/// The first line of every version 1 file.
pub const HEADER: &str = "crossql-corpus 1";
/// The first line of every version 2 file (DB 27, JAM-754).
pub const HEADER_V2: &str = "crossql-corpus 2";
/// The statement languages of version 2's `language` line.
pub const LANGUAGES: [&str; 2] = ["crossql", "command"];
/// Ends a case or a setup.
pub const END: &str = "====";
/// Starts a case's expected result.
pub const RESULT: &str = "----";
/// The dialects a case may name.
pub const DIALECTS: [&str; 3] = ["crossql-1", "gql", "tsql"];

/// A whole corpus file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct File {
    /// 1 or 2: the version on the first line. `Default` gives 0, which [`write`] writes as 1.
    pub version: u8,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Blank,
    /// The whole comment line, starting with `#`.
    Comment(String),
    Case(Box<Case>),
    Setup(Setup),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub id: String,
    pub statements: String,
    /// 1-based line of `setup`.
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case {
    pub id: String,
    /// `(page, anchor)`.
    pub specs: Vec<(String, String)>,
    pub dialect: Option<String>,
    /// Version 2: `language crossql` or `language command`, as written.
    pub language: Option<String>,
    /// Version 2: the connection the case runs on, as written.
    pub connection: Option<String>,
    pub given: Vec<String>,
    pub params: Vec<(String, Value)>,
    pub equiv: Option<String>,
    pub expect: Expect,
    pub query: String,
    pub result: Option<Expected>,
    /// 1-based line of `case`, and of the query's first line.
    pub line: usize,
    pub query_line: usize,
}

impl Case {
    pub fn dialect(&self) -> &str {
        self.dialect.as_deref().unwrap_or("crossql-1")
    }

    /// `crossql` or `command`.
    pub fn language(&self) -> &str {
        self.language.as_deref().unwrap_or("crossql")
    }

    /// The connection's name; `main` by default.
    pub fn connection(&self) -> &str {
        self.connection.as_deref().unwrap_or("main")
    }
}

/// Lines and columns from 1; the end is exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: (usize, usize),
    pub end: (usize, usize),
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}-{}:{}",
            self.start.0, self.start.1, self.end.0, self.end.1
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expect {
    Valid,
    Error {
        sqlstate: String,
        code: String,
        span: Span,
    },
    /// Version 2: an error with no span (`-`), such as a DB 11 code that is not a CrossQL one.
    Unspanned {
        sqlstate: String,
        code: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: Ident,
    pub ty: String,
    pub graph: Option<Ident>,
    pub labels: Vec<Ident>,
    pub shape: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    Rows {
        exact: bool,
        columns: Vec<Column>,
        rows: Vec<Vec<Value>>,
    },
    Affected(u64),
}

/// A problem in a corpus file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusError {
    /// 1-based line.
    pub line: usize,
    /// Byte offset in the file.
    pub offset: usize,
    pub field: String,
    pub message: String,
}

impl fmt::Display for CorpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}, offset {} ({}): {}",
            self.line, self.offset, self.field, self.message
        )
    }
}

impl std::error::Error for CorpusError {}

struct Lines<'a> {
    /// `(line text, byte offset of its start)`.
    lines: Vec<(&'a str, usize)>,
    i: usize,
    /// The file's version.
    version: u8,
}

impl<'a> Lines<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.lines.get(self.i).map(|&(l, _)| l)
    }

    fn line_no(&self) -> usize {
        self.i + 1
    }

    fn offset(&self) -> usize {
        self.lines.get(self.i).map_or_else(
            || self.lines.last().map_or(0, |&(l, o)| o + l.len() + 1),
            |&(_, o)| o,
        )
    }

    fn fail<T>(&self, field: &str, message: impl Into<String>) -> Result<T, CorpusError> {
        Err(CorpusError {
            line: self.line_no(),
            offset: self.offset(),
            field: field.into(),
            message: message.into(),
        })
    }

    /// Fails at a char column of the current line.
    fn fail_at<T>(
        &self,
        field: &str,
        col_chars: usize,
        message: impl Into<String>,
    ) -> Result<T, CorpusError> {
        let line = self.peek().unwrap_or("");
        let bytes: usize = line.chars().take(col_chars).map(char::len_utf8).sum();
        Err(CorpusError {
            line: self.line_no(),
            offset: self.offset() + bytes,
            field: field.into(),
            message: message.into(),
        })
    }

    fn next(&mut self) -> Option<&'a str> {
        let l = self.peek();
        if l.is_some() {
            self.i += 1;
        }
        l
    }

    /// The rest of the current line after `key `, if the line starts with it.
    fn keyed(&self, key: &str) -> Option<&'a str> {
        self.peek()?.strip_prefix(key)?.strip_prefix(' ')
    }
}

/// Case and setup ids: `[a-z][a-z0-9-]*`, 1 to 64 characters, not ending with `-`.
pub fn is_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_lowercase()
        && b[b.len() - 1] != b'-'
        && b.iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn is_page(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn is_anchor(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}

/// `CQ-<AREA>-<NNNN>`.
pub fn is_code(s: &str) -> bool {
    let p: Vec<&str> = s.split('-').collect();
    p.len() == 3
        && p[0] == "CQ"
        && !p[1].is_empty()
        && p[1].bytes().all(|c| c.is_ascii_uppercase())
        && p[2].len() == 4
        && p[2].bytes().all(|c| c.is_ascii_digit())
}

/// A DB 11 code name as `crossdb/errors.txt` writes it: an ASCII letter, uppercase, then letters and digits, at
/// most 64 characters. Whether it is in the registry is a check, not a reading rule.
pub fn is_registry_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_uppercase()
        && b.iter().all(|c| c.is_ascii_alphanumeric())
}

pub fn is_sqlstate(s: &str) -> bool {
    s.len() == 5
        && s.bytes()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
}

fn decimal(s: &str) -> Option<u64> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    s.parse().ok()
}

fn span(s: &str) -> Option<Span> {
    let (a, b) = s.split_once('-')?;
    let pos = |p: &str| -> Option<(usize, usize)> {
        let (l, c) = p.split_once(':')?;
        let (l, c) = (decimal(l)? as usize, decimal(c)? as usize);
        (l >= 1 && c >= 1).then_some((l, c))
    };
    let sp = Span {
        start: pos(a)?,
        end: pos(b)?,
    };
    // An empty span is only allowed at the end of the query, which the case reader checks.
    (sp.start <= sp.end).then_some(sp)
}

/// The position just after the last character of `query`: where an end-of-input error points.
fn end_of(query: &str) -> (usize, usize) {
    let last = query.rsplit('\n').next().unwrap_or("");
    (query.matches('\n').count() + 1, last.chars().count() + 1)
}

fn is_marker(m: &str) -> bool {
    if let Some(n) = m.strip_prefix('?') {
        return decimal(n).is_some_and(|n| n >= 1);
    }
    let Some(rest) = m.strip_prefix('$') else {
        return false;
    };
    decimal(rest).is_some_and(|n| n >= 1) || is_regular(rest)
}

/// Reads a whole file.
pub fn read(bytes: &[u8]) -> Result<File, CorpusError> {
    let fail = |offset: usize, message: &str| {
        let line = bytes[..offset.min(bytes.len())]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1;
        Err(CorpusError {
            line,
            offset,
            field: "file".into(),
            message: message.into(),
        })
    };
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => return fail(e.valid_up_to(), "not UTF-8"),
    };
    if text.starts_with('\u{FEFF}') {
        return fail(0, "byte-order mark");
    }
    if let Some(i) = text.find('\r') {
        return fail(i, "CR: lines end with LF only");
    }
    if !text.ends_with('\n') {
        return fail(text.len(), "the last line must end with LF");
    }
    let mut lines = Vec::new();
    let mut off = 0;
    for l in text[..text.len() - 1].split('\n') {
        lines.push((l, off));
        off += l.len() + 1;
    }
    let mut ls = Lines {
        lines,
        i: 0,
        version: 1,
    };
    let version = match ls.next() {
        Some(HEADER) => 1,
        Some(HEADER_V2) => 2,
        _ => {
            ls.i = 0;
            return ls.fail(
                "header",
                format!("the first line must be {HEADER:?} or {HEADER_V2:?}"),
            );
        }
    };
    ls.version = version;
    let mut file = File {
        version,
        items: Vec::new(),
    };
    while let Some(l) = ls.peek() {
        if l.is_empty() {
            ls.next();
            file.items.push(Item::Blank);
        } else if l == "#" || l.starts_with("# ") {
            ls.next();
            file.items.push(Item::Comment(l.to_string()));
        } else if let Some(id) = ls.keyed("case") {
            file.items.push(Item::Case(Box::new(case(&mut ls, id)?)));
        } else if let Some(id) = ls.keyed("setup") {
            if !is_id(id) {
                return ls.fail_at("setup", 6, format!("{id:?} is not an id"));
            }
            let line = ls.line_no();
            ls.next();
            let statements = verbatim(&mut ls, "setup", &[END])?.0;
            file.items.push(Item::Setup(Setup {
                id: id.to_string(),
                statements,
                line,
            }));
        } else {
            return ls.fail(
                "item",
                "expected a case, a setup, a comment or a blank line",
            );
        }
    }
    Ok(file)
}

/// Reads lines up to one of `fences`, which it consumes; returns the text and the fence.
fn verbatim(
    ls: &mut Lines<'_>,
    field: &str,
    fences: &[&str],
) -> Result<(String, &'static str), CorpusError> {
    let mut body: Vec<&str> = Vec::new();
    loop {
        match ls.next() {
            None => return ls.fail(field, format!("missing {}", fences.join(" or "))),
            Some(l) if fences.contains(&l) => {
                if body.iter().all(|l| l.is_empty()) {
                    ls.i -= 1;
                    return ls.fail(field, "empty text");
                }
                let fence = if l == END { END } else { RESULT };
                return Ok((body.join("\n"), fence));
            }
            Some(l) => body.push(l),
        }
    }
}

fn case(ls: &mut Lines<'_>, id: &str) -> Result<Case, CorpusError> {
    if !is_id(id) {
        return ls.fail_at("case", 5, format!("{id:?} is not an id"));
    }
    let line = ls.line_no();
    ls.next();
    let mut specs = Vec::new();
    while let Some(s) = ls.keyed("spec") {
        let ok = s
            .split_once('#')
            .filter(|(p, a)| is_page(p) && is_anchor(a));
        let Some((p, a)) = ok else {
            return ls.fail_at("spec", 5, "expected <page>#<anchor>");
        };
        specs.push((p.to_string(), a.to_string()));
        ls.next();
    }
    if specs.is_empty() {
        return ls.fail("spec", "a case needs at least one spec line");
    }
    let mut dialect = None;
    if let Some(d) = ls.keyed("dialect") {
        if !DIALECTS.contains(&d) {
            return ls.fail_at("dialect", 8, format!("dialect is one of {DIALECTS:?}"));
        }
        if d == "crossql-1" {
            return ls.fail_at("dialect", 8, "crossql-1 is the default: leave the line out");
        }
        dialect = Some(d.to_string());
        ls.next();
    }
    let mut language = None;
    let mut connection = None;
    if ls.version >= 2 {
        if let Some(l) = ls.keyed("language") {
            if !LANGUAGES.contains(&l) {
                return ls.fail_at("language", 9, format!("language is one of {LANGUAGES:?}"));
            }
            if l == "command" && dialect.is_some() {
                return ls.fail("language", "a command case has no dialect line");
            }
            language = Some(l.to_string());
            ls.next();
        }
        if let Some(c) = ls.keyed("connection") {
            if !is_id(c) {
                return ls.fail_at("connection", 11, format!("{c:?} is not an id"));
            }
            connection = Some(c.to_string());
            ls.next();
        }
    }
    let command = language.as_deref() == Some("command");
    let mut given = Vec::new();
    while let Some(g) = ls.keyed("given") {
        if !is_id(g) {
            return ls.fail_at("given", 6, format!("{g:?} is not an id"));
        }
        if command {
            return ls.fail("given", "a command case has no given line");
        }
        given.push(g.to_string());
        ls.next();
    }
    let mut params = Vec::new();
    while let Some(p) = ls.keyed("param") {
        let Some((m, v)) = p.split_once(' ') else {
            return ls.fail_at("param", 6, "expected <marker> <value>");
        };
        if !is_marker(m) {
            return ls.fail_at("param", 6, format!("{m:?} is not $name, $n or ?n"));
        }
        let col = 7 + m.chars().count();
        let value = crate::value::parse_versioned(v, ls.version)
            .or_else(|e| ls.fail_at("param", col + e.at, e.message))?;
        if ls.version >= 2
            && matches!(
                value,
                Value::Null | Value::Bool(_) | Value::Exact(_) | Value::Approx(_)
            )
        {
            return ls.fail_at(
                "param",
                col,
                "a version 2 parameter is typed, so the drivers know its type (for example INT32 '5')",
            );
        }
        params.push((m.to_string(), value));
        ls.next();
    }
    let mut equiv = None;
    if let Some(e) = ls.keyed("equiv") {
        if !is_id(e) || e == id {
            return ls.fail_at("equiv", 6, format!("{e:?} is not another case's id"));
        }
        if command {
            return ls.fail("equiv", "a command case has no equiv line");
        }
        equiv = Some(e.to_string());
        ls.next();
    }
    let expect = match ls.keyed("expect") {
        Some("valid") => Expect::Valid,
        Some(rest) => {
            let f: Vec<&str> = rest.split(' ').collect();
            let sp = f.get(3).and_then(|s| span(s));
            let v2 = ls.version >= 2;
            let code_ok = |c: &str| is_code(c) || (v2 && is_registry_name(c));
            match (f.as_slice(), sp) {
                (["error", st, code, _], Some(span)) if is_sqlstate(st) && code_ok(code) => {
                    Expect::Error {
                        sqlstate: st.to_string(),
                        code: code.to_string(),
                        span,
                    }
                }
                (["error", st, code, "-"], None) if v2 && is_sqlstate(st) && code_ok(code) => {
                    Expect::Unspanned {
                        sqlstate: st.to_string(),
                        code: code.to_string(),
                    }
                }
                _ if v2 => {
                    return ls.fail_at(
                        "expect",
                        7,
                        "expected 'valid' or 'error <sqlstate> <code> <line>:<col>-<line>:<col>|->'",
                    );
                }
                _ => {
                    return ls.fail_at(
                        "expect",
                        7,
                        "expected 'valid' or 'error <sqlstate> <CQ-AREA-NNNN> <line>:<col>-<line>:<col>'",
                    );
                }
            }
        }
        None => return ls.fail("expect", "expected the expect line"),
    };
    let expect_line = ls.i;
    ls.next();
    let query_line = ls.line_no();
    let (query, fence) = verbatim(ls, "query", &[RESULT, END])?;
    let result = if fence == RESULT {
        let r = expected(ls)?;
        if ls.next() != Some(END) {
            ls.i -= 1;
            return ls.fail("result", "expected ====");
        }
        Some(r)
    } else {
        None
    };
    if let (
        Some(Expected::Rows { .. } | Expected::Affected(_)),
        Expect::Error { .. } | Expect::Unspanned { .. },
    ) = (&result, &expect)
    {
        return ls.fail("result", "a case that expects an error has no result");
    }
    if let Expect::Error { span, .. } = &expect
        && span.start == span.end
        && span.start != end_of(&query)
    {
        ls.i = expect_line;
        return ls.fail_at(
            "expect",
            7,
            "an empty span is only allowed at the end of the query (an end-of-input error)",
        );
    }
    Ok(Case {
        id: id.to_string(),
        specs,
        dialect,
        language,
        connection,
        given,
        params,
        equiv,
        expect,
        query,
        result,
        line,
        query_line,
    })
}

fn expected(ls: &mut Lines<'_>) -> Result<Expected, CorpusError> {
    if let Some(n) = ls.keyed("affected") {
        let Some(n) = decimal(n) else {
            return ls.fail_at("affected", 9, "expected a count");
        };
        ls.next();
        return Ok(Expected::Affected(n));
    }
    let exact = match ls.keyed("order") {
        Some("exact") => true,
        Some("any") => false,
        _ => {
            return ls.fail(
                "result",
                "expected 'order exact', 'order any' or 'affected <n>'",
            );
        }
    };
    ls.next();
    let mut columns = Vec::new();
    while let Some(c) = ls.keyed("column") {
        columns.push(column(ls, c)?);
        ls.next();
    }
    if columns.is_empty() {
        return ls.fail("column", "a result needs at least one column");
    }
    let mut rows = Vec::new();
    while let Some(r) = ls.keyed("row") {
        let chars: Vec<char> = r.chars().collect();
        let mut sc = Scan::versioned(&chars, ls.version);
        let mut row = Vec::new();
        loop {
            let v = sc
                .value(0)
                .or_else(|e| ls.fail_at("row", 4 + e.at, e.message))?;
            row.push(v);
            if sc.done() {
                break;
            }
            if !sc.eat(", ") {
                return ls.fail_at("row", 4 + sc.i, "expected ', ' between values");
            }
        }
        if row.len() != columns.len() {
            return ls.fail(
                "row",
                format!("{} values for {} columns", row.len(), columns.len()),
            );
        }
        rows.push(row);
        ls.next();
    }
    Ok(Expected::Rows {
        exact,
        columns,
        rows,
    })
}

const META: [&str; 3] = [" graph=", " labels=", " shape="];

fn column(ls: &Lines<'_>, c: &str) -> Result<Column, CorpusError> {
    let chars: Vec<char> = c.chars().collect();
    let base = 7; // "column "
    let mut sc = Scan::new(&chars);
    let name = sc
        .ident()
        .or_else(|e| ls.fail_at("column", base + e.at, e.message))?;
    if !sc.eat(" ") {
        return ls.fail_at("column", base + sc.i, "expected a type after the name");
    }
    let rest: String = chars[sc.i..].iter().collect();
    let type_end = META
        .iter()
        .filter_map(|m| rest.find(m))
        .min()
        .unwrap_or(rest.len());
    let ty = rest[..type_end].to_string();
    let type_col = base + sc.i;
    if ty.is_empty()
        || ty.contains("  ")
        || ty.starts_with(' ')
        || ty.ends_with(' ')
        || ty.contains('=')
    {
        return ls.fail_at("column", type_col, "expected a type");
    }
    let meta: Vec<char> = rest[type_end..].chars().collect();
    let meta_col = type_col + ty.chars().count();
    let mut m = Scan::new(&meta);
    let (mut graph, mut labels, mut shape) = (None, Vec::new(), None);
    let fail = |at: usize, msg: String| ls.fail_at::<Column>("column", meta_col + at, msg);
    if m.eat(" graph=") {
        graph = Some(
            m.ident()
                .or_else(|e| fail(e.at, e.message).map(|_| unreachable_ident()))?,
        );
    }
    if m.eat(" labels=") {
        loop {
            labels.push(
                m.ident()
                    .or_else(|e| fail(e.at, e.message).map(|_| unreachable_ident()))?,
            );
            if !m.eat("|") {
                break;
            }
        }
    }
    if m.eat(" shape=") {
        shape = Some(
            m.text()
                .or_else(|e| fail(e.at, e.message).map(|_| String::new()))?,
        );
    }
    if !m.done() {
        return fail(
            m.i,
            "expected graph=, labels= or shape=, in that order".into(),
        );
    }
    Ok(Column {
        name,
        ty,
        graph,
        labels,
        shape,
    })
}

/// Placeholder for the `map` in an error path that never returns a value (`fail` always returns `Err`).
fn unreachable_ident() -> Ident {
    Ident::Regular(String::new())
}

/// Writes a file in canonical form.
pub fn write(f: &File) -> Vec<u8> {
    let mut out = String::new();
    out.push_str(if f.version >= 2 { HEADER_V2 } else { HEADER });
    out.push('\n');
    for item in &f.items {
        match item {
            Item::Blank => out.push('\n'),
            Item::Comment(c) => {
                out.push_str(c);
                out.push('\n');
            }
            Item::Setup(s) => {
                out.push_str(&format!("setup {}\n{}\n{END}\n", s.id, s.statements));
            }
            Item::Case(c) => write_case(&mut out, c),
        }
    }
    out.into_bytes()
}

fn write_case(out: &mut String, c: &Case) {
    out.push_str(&format!("case {}\n", c.id));
    for (p, a) in &c.specs {
        out.push_str(&format!("spec {p}#{a}\n"));
    }
    if let Some(d) = &c.dialect {
        out.push_str(&format!("dialect {d}\n"));
    }
    if let Some(l) = &c.language {
        out.push_str(&format!("language {l}\n"));
    }
    if let Some(n) = &c.connection {
        out.push_str(&format!("connection {n}\n"));
    }
    for g in &c.given {
        out.push_str(&format!("given {g}\n"));
    }
    for (m, v) in &c.params {
        out.push_str(&format!("param {m} {v}\n"));
    }
    if let Some(e) = &c.equiv {
        out.push_str(&format!("equiv {e}\n"));
    }
    match &c.expect {
        Expect::Valid => out.push_str("expect valid\n"),
        Expect::Error {
            sqlstate,
            code,
            span,
        } => out.push_str(&format!("expect error {sqlstate} {code} {span}\n")),
        Expect::Unspanned { sqlstate, code } => {
            out.push_str(&format!("expect error {sqlstate} {code} -\n"))
        }
    }
    out.push_str(&c.query);
    out.push('\n');
    match &c.result {
        None => {}
        Some(Expected::Affected(n)) => out.push_str(&format!("{RESULT}\naffected {n}\n")),
        Some(Expected::Rows {
            exact,
            columns,
            rows,
        }) => {
            out.push_str(&format!(
                "{RESULT}\norder {}\n",
                if *exact { "exact" } else { "any" }
            ));
            for col in columns {
                out.push_str(&format!("column {} {}", col.name, col.ty));
                if let Some(g) = &col.graph {
                    out.push_str(&format!(" graph={g}"));
                }
                if !col.labels.is_empty() {
                    let l: Vec<String> = col.labels.iter().map(ToString::to_string).collect();
                    out.push_str(&format!(" labels={}", l.join("|")));
                }
                if let Some(s) = &col.shape {
                    out.push_str(&format!(" shape={}", Value::Text(s.clone())));
                }
                out.push('\n');
            }
            for row in rows {
                let v: Vec<String> = row.iter().map(ToString::to_string).collect();
                out.push_str(&format!("row {}\n", v.join(", ")));
            }
        }
    }
    out.push_str(END);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "crossql-corpus 1
# Pipe steps.

setup orders-basic
CREATE TABLE orders (id BIGINT PRIMARY KEY, status TEXT NOT NULL);
INSERT INTO orders VALUES (10231, 'late');
====
case pipe-where
spec CrossDB-CrossQL-Reference#where
spec CrossDB-CrossQL-Reference#pipe-syntax
dialect gql
given orders-basic
param $status 'late'
param ?1 1
equiv other-case
expect valid
FROM orders

|> WHERE status = $status
----
order any
column id BIGINT
column \"ship to\" DOCUMENT shape='{}'
column route PATH graph=supply labels=Customer|\"Ware house\"
row 10231, DOCUMENT '{\"city\":\"Leeds\"}', PATH(NODE(supply, Customer, 'C-88'))
====
case bad-pipe
spec CrossDB-CrossQL-Reference#pipe-syntax
expect error 42601 CQ-SYN-0001 1:1-1:3
|> SELECT 1
====
case insert-one
spec CrossDB-CrossQL-Reference#insert
expect valid
INSERT INTO orders VALUES (1, 'x')
----
affected 1
====
";

    #[test]
    fn a_full_file_round_trips_byte_for_byte() {
        let f = read(SAMPLE.as_bytes()).unwrap();
        assert_eq!(f.items.len(), 6);
        let Item::Case(c) = &f.items[3] else { panic!() };
        assert_eq!(c.query, "FROM orders\n\n|> WHERE status = $status");
        assert_eq!(c.query_line, 17);
        assert_eq!(String::from_utf8(write(&f)).unwrap(), SAMPLE);
    }

    fn err(src: &str) -> CorpusError {
        read(src.as_bytes()).unwrap_err()
    }

    #[test]
    fn rejects_framing_problems() {
        assert_eq!(
            err("crossql-corpus 1").message,
            "the last line must end with LF"
        );
        assert_eq!(err("crossql-corpus 1\r\n").offset, 16);
        assert_eq!(err("\u{FEFF}crossql-corpus 1\n").message, "byte-order mark");
        assert_eq!(err("crossql-corpus 3\n").field, "header");
        assert_eq!(read(b"crossql-corpus 1\n\xff\n").unwrap_err().offset, 17);
        assert_eq!(err("crossql-corpus 1\nhello\n").line, 2);
        assert_eq!(err("crossql-corpus 1\n#comment\n").line, 2);
    }

    #[test]
    fn an_empty_span_points_at_the_end_of_the_query() {
        let text = "crossql-corpus 1\ncase a\nspec P#a\nexpect error 42601 CQ-SYN-0002 2:5-2:5\nx\nabcd\n====\n";
        let f = read(text.as_bytes()).unwrap();
        assert_eq!(write(&f), text.as_bytes());
        let e = err(
            "crossql-corpus 1\ncase a\nspec P#a\nexpect error 42601 CQ-SYN-0002 2:4-2:4\nx\nabcd\n====\n",
        );
        assert_eq!((e.line, e.field.as_str()), (4, "expect"));
    }

    #[test]
    fn rejects_bad_cases_with_line_and_field() {
        let cases = [
            ("case Bad\n", "case"),
            ("case a\nexpect valid\nx\n====\n", "spec"),
            ("case a\nspec P#a\nexpect valid\n====\n", "query"),
            ("case a\nspec P#a\nexpect valid\nx\n", "query"),
            (
                "case a\nspec P#a\ndialect crossql-1\nexpect valid\nx\n====\n",
                "dialect",
            ),
            (
                "case a\nspec P#a\nexpect error 4260 CQ-SYN-0001 1:1-1:2\nx\n====\n",
                "expect",
            ),
            (
                "case a\nspec P#a\nexpect error 42601 CQ-SYN-1 1:1-1:2\nx\n====\n",
                "expect",
            ),
            (
                "case a\nspec P#a\nexpect error 42601 CQ-SYN-0001 1:1-1:1\nx\n====\n",
                "expect",
            ),
            (
                "case a\nspec P#a\nparam $1x 1\nexpect valid\nx\n====\n",
                "param",
            ),
            (
                "case a\nspec P#a\nparam $x 01\nexpect valid\nx\n====\n",
                "param",
            ),
            (
                "case a\nspec P#a\nequiv a\nexpect valid\nx\n====\n",
                "equiv",
            ),
            (
                "case a\nspec P#a\nexpect valid\nx\n----\norder any\nrow 1\n====\n",
                "column",
            ),
            (
                "case a\nspec P#a\nexpect valid\nx\n----\norder any\ncolumn a INT\nrow 1, 2\n====\n",
                "row",
            ),
            (
                "case a\nspec P#a\nexpect valid\nx\n----\norder any\ncolumn a INT\nrow 1,2\n====\n",
                "row",
            ),
            (
                "case a\nspec P#a\nexpect valid\nx\n----\norder any\ncolumn a INT labels=A graph=g\n====\n",
                "column",
            ),
            (
                "case a\nspec P#a\nexpect valid\nx\n----\naffected 1\nrow 1\n====\n",
                "result",
            ),
            (
                "case a\nspec P#a\nexpect error 42601 CQ-SYN-0001 1:1-1:2\nx\n----\naffected 1\n====\n",
                "result",
            ),
            ("setup a\n====\n", "setup"),
        ];
        for (body, field) in cases {
            let e = err(&format!("crossql-corpus 1\n{body}"));
            assert_eq!(e.field, field, "{body:?}: {e}");
        }
    }

    const SAMPLE_V2: &str = "crossql-corpus 2
case abi-roundtrip
spec CrossDB-C-ABI#built-in-commands
language command
connection c1
param $1 INT128 '-170141183460469231731687303715884105728'
param $2 'text'
expect valid
roundtrip $1 $2
----
order exact
column p1 INT128
column p2 TEXT
row INT128 '-170141183460469231731687303715884105728', 'text'
====
case abi-poisoned
spec CrossDB-C-ABI#panics-and-poisoning
language command
connection c1
expect error XX000 ConnectionPoisoned -
roundtrip
====
case abi-syntax
spec CrossDB-C-ABI#statements
language crossql
expect error 42601 CQ-SYN-0001 1:1-1:4
FRO t
====
";

    #[test]
    fn a_version_2_file_round_trips() {
        let f = read(SAMPLE_V2.as_bytes()).unwrap();
        assert_eq!(f.version, 2);
        let Item::Case(c) = &f.items[0] else { panic!() };
        assert_eq!((c.language(), c.connection()), ("command", "c1"));
        let Item::Case(c) = &f.items[1] else { panic!() };
        assert!(
            matches!(&c.expect, Expect::Unspanned { code, .. } if code == "ConnectionPoisoned")
        );
        assert_eq!(String::from_utf8(write(&f)).unwrap(), SAMPLE_V2);
    }

    #[test]
    fn version_2_additions_are_refused_in_version_1_and_checked_in_version_2() {
        let v1 = [
            (
                "case a\nspec P#a\nlanguage command\nexpect valid\nx\n====\n",
                "expect",
            ),
            (
                "case a\nspec P#a\nexpect error XX000 ConnectionPoisoned -\nx\n====\n",
                "expect",
            ),
            (
                "case a\nspec P#a\nparam $1 INT32 '1'\nexpect valid\nx\n====\n",
                "param",
            ),
        ];
        for (body, field) in v1 {
            let e = err(&format!("crossql-corpus 1\n{body}"));
            assert_eq!(e.field, field, "{body:?}: {e}");
        }
        let v2 = [
            (
                "case a\nspec P#a\nlanguage sql\nexpect valid\nx\n====\n",
                "language",
            ),
            (
                "case a\nspec P#a\ndialect gql\nlanguage command\nexpect valid\nx\n====\n",
                "language",
            ),
            (
                "case a\nspec P#a\nlanguage command\ngiven s\nexpect valid\nx\n====\n",
                "given",
            ),
            (
                "case a\nspec P#a\nlanguage command\nequiv b\nexpect valid\nx\n====\n",
                "equiv",
            ),
            (
                "case a\nspec P#a\nconnection C1\nexpect valid\nx\n====\n",
                "connection",
            ),
            (
                "case a\nspec P#a\nparam $1 5\nexpect valid\nx\n====\n",
                "param",
            ),
            (
                "case a\nspec P#a\nexpect error XX000 bad -\nx\n====\n",
                "expect",
            ),
        ];
        for (body, field) in v2 {
            let e = err(&format!("crossql-corpus 2\n{body}"));
            assert_eq!(e.field, field, "{body:?}: {e}");
        }
    }

    #[test]
    fn ids_codes_and_markers() {
        assert!(is_id("pipe-where-1"));
        assert!(!is_id("1pipe") && !is_id("pipe-") && !is_id("Pipe") && !is_id(""));
        assert!(!is_id(&"a".repeat(65)));
        assert!(is_code("CQ-SYN-0001") && !is_code("CQ-syn-0001") && !is_code("XX-SYN-0001"));
        assert!(is_marker("$name") && is_marker("$1") && is_marker("?3"));
        assert!(!is_marker("$0") && !is_marker("?0") && !is_marker("$") && !is_marker("@x"));
    }
}
