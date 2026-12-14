//! SQLite's sqllogictest scripts (decision 9): a reader for the script format, and a runner that checks an engine's
//! results against the scripts' expected results.
//!
//! The format is specified in the repository's `about.wiki` (committed beside the scripts in
//! `data/sqllogictest/`). A script is a list of records separated by blank lines; `#` starts a comment line:
//!
//! - `statement ok` or `statement error`, then the SQL;
//! - `query <types> <sort> [<label>]`, then the SQL, `----`, and the expected values one per line, or one line
//!   `N values hashing to <md5>`. `<types>` has one letter per column: `I` integer, `R` real, `T` text. `<sort>` is
//!   `nosort`, `rowsort` (rows sorted) or `valuesort` (every value sorted on its own);
//! - `hash-threshold N` and `halt`;
//! - before any record, `skipif <db>` and `onlyif <db>` lines limit it to some engines.
//!
//! One extension of our own (JAM-1057 decision 25f, wiki CrossDB-Architecture): in a paired script, a `statement` or
//! `query` record's CrossQL text may be followed by a line `==== sql` and the SQL text of the same statement.
//! [`run_paired`] gives CrossDB the CrossQL text and SQLite and PostgreSQL the SQL text, and skips a record without
//! one on the SQL engines. SQLite's own scripts never contain the line.
//!
//! Values are compared as the reference runner prints them: `NULL`; an integer column in decimal; a real column with
//! three decimals as SQLite's own `printf("%.3f")` writes them ([`crate::sqlite_printf`]); a text column as is, with `(empty)` for the empty string and `@` for every byte outside
//! printable ASCII. The hash is the MD5 of every value followed by a newline, after sorting.

use std::collections::BTreeMap;
use std::fmt;

use crossdb_md5::{Md5, hex};

use crate::engine::EngineError;
use crate::value::{Row, Value};

/// A record's condition: run only on, or skip, an engine (`sqlite`, `postgresql`, `mysql`, `mssql`, `oracle`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    SkipIf(String),
    OnlyIf(String),
}

/// How a query's results are ordered before comparing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    None,
    Rows,
    Values,
}

/// A query's expected results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    Values(Vec<String>),
    Hash { count: usize, md5: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Statement {
        ok: bool,
        sql: String,
        /// The SQL text after `==== sql`, in a paired script.
        paired: Option<String>,
    },
    Query {
        types: String,
        sort: Sort,
        label: Option<String>,
        sql: String,
        /// The SQL text after `==== sql`, in a paired script.
        paired: Option<String>,
        expected: Expected,
    },
    HashThreshold(usize),
    Halt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The 1-based line of the record's first line (after its conditions).
    pub line: usize,
    pub conditions: Vec<Condition>,
    pub kind: Kind,
}

impl Record {
    /// Whether the record runs on the engine named `db`.
    pub fn applies_to(&self, db: &str) -> bool {
        self.conditions.iter().all(|c| match c {
            Condition::SkipIf(d) => d != db,
            Condition::OnlyIf(d) => d == db,
        })
    }
}

/// A script that cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

/// The words of a control line, without a trailing `#` comment.
fn words(line: &str) -> Vec<&str> {
    line.split('#')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect()
}

/// The line that starts a record's SQL text in a paired script.
pub const PAIRED: &str = "==== sql";

/// Reads a script.
pub fn parse(text: &str) -> Result<Vec<Record>, ParseError> {
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let mut records = Vec::new();
    let mut i = 0;
    let err = |line: usize, message: String| ParseError { line, message };
    while i < lines.len() {
        // Skip blank lines and comments between records.
        if lines[i].trim().is_empty() || lines[i].starts_with('#') {
            i += 1;
            continue;
        }
        let mut conditions = Vec::new();
        loop {
            let w = words(lines[i]);
            match w.as_slice() {
                ["skipif", db] => conditions.push(Condition::SkipIf(db.to_string())),
                ["onlyif", db] => conditions.push(Condition::OnlyIf(db.to_string())),
                _ => break,
            }
            i += 1;
            if i == lines.len() {
                return Err(err(i, "a condition without its record".into()));
            }
        }
        let line = i + 1;
        let head = words(lines[i]);
        i += 1;
        // The SQL: every line up to a blank line or, for a query, `----`.
        // A paired script's SQL text follows `==== sql`, up to the same end.
        let mut sql_lines = Vec::new();
        let mut paired_lines: Option<Vec<String>> = None;
        let body = |i: &mut usize,
                    sql: &mut Vec<String>,
                    paired: &mut Option<Vec<String>>,
                    query: bool|
         -> Result<(), ParseError> {
            while *i < lines.len()
                && !lines[*i].trim().is_empty()
                && !(query && lines[*i] == "----")
            {
                if lines[*i] == PAIRED {
                    if paired.is_some() {
                        return Err(err(*i + 1, format!("a second {PAIRED:?}")));
                    }
                    *paired = Some(Vec::new());
                } else {
                    match paired {
                        Some(p) => p.push(lines[*i].to_string()),
                        None => sql.push(lines[*i].to_string()),
                    }
                }
                *i += 1;
            }
            if paired.as_ref().is_some_and(Vec::is_empty) {
                return Err(err(*i, format!("{PAIRED:?} without its SQL text")));
            }
            Ok(())
        };
        let kind = match head.as_slice() {
            ["statement", what] => {
                let ok = match *what {
                    "ok" => true,
                    "error" => false,
                    other => return Err(err(line, format!("statement {other}"))),
                };
                body(&mut i, &mut sql_lines, &mut paired_lines, false)?;
                Kind::Statement {
                    ok,
                    sql: sql_lines.join("\n"),
                    paired: paired_lines.as_ref().map(|p| p.join("\n")),
                }
            }
            ["query", types, rest @ ..] => {
                if types.is_empty() || !types.chars().all(|c| matches!(c, 'I' | 'R' | 'T')) {
                    return Err(err(line, format!("query types {types:?}")));
                }
                let sort = match rest.first() {
                    None | Some(&"nosort") => Sort::None,
                    Some(&"rowsort") => Sort::Rows,
                    Some(&"valuesort") => Sort::Values,
                    Some(other) => return Err(err(line, format!("sort mode {other:?}"))),
                };
                let label = rest.get(1).map(|l| l.to_string());
                body(&mut i, &mut sql_lines, &mut paired_lines, true)?;
                let mut values = Vec::new();
                if i < lines.len() && lines[i] == "----" {
                    i += 1;
                    while i < lines.len() && !lines[i].is_empty() {
                        values.push(lines[i].to_string());
                        i += 1;
                    }
                }
                let expected = match values.as_slice() {
                    [one] if one.contains(" values hashing to ") => {
                        let mut p = one.split(" values hashing to ");
                        let count = p.next().and_then(|n| n.trim().parse().ok());
                        let md5 = p
                            .next()
                            .map(str::trim)
                            .filter(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()));
                        match (count, md5) {
                            (Some(count), Some(md5)) => Expected::Hash {
                                count,
                                md5: md5.to_ascii_lowercase(),
                            },
                            _ => return Err(err(line, format!("bad hash line {one:?}"))),
                        }
                    }
                    _ => Expected::Values(values),
                };
                Kind::Query {
                    types: types.to_string(),
                    sort,
                    label,
                    sql: sql_lines.join("\n"),
                    paired: paired_lines.as_ref().map(|p| p.join("\n")),
                    expected,
                }
            }
            ["hash-threshold", n] => Kind::HashThreshold(
                n.parse()
                    .map_err(|_| err(line, format!("hash-threshold {n:?}")))?,
            ),
            ["halt"] => Kind::Halt,
            other => return Err(err(line, format!("unknown record {other:?}"))),
        };
        if sql_lines.is_empty() && matches!(kind, Kind::Statement { .. } | Kind::Query { .. }) {
            return Err(err(line, "a record without SQL".into()));
        }
        records.push(Record {
            line,
            conditions,
            kind,
        });
    }
    Ok(records)
}

/// Formats one value as the reference runner prints it for a column of type `ty` (`I`, `R` or `T`).
pub fn format_value(v: &Value, ty: char) -> String {
    match (v, ty) {
        (Value::Null, _) => "NULL".into(),
        (v, 'I') => match v {
            Value::Int(i) => i.to_string(),
            // SQLite's conversion of a real to an integer truncates toward zero.
            Value::Real(r) => (*r as i64).to_string(),
            Value::Text(t) => (numeric_prefix(t) as i64).to_string(),
            Value::Null => unreachable!("handled above"),
        },
        (v, 'R') => {
            let r = match v {
                Value::Int(i) => *i as f64,
                Value::Real(r) => *r,
                Value::Text(t) => numeric_prefix(t),
                Value::Null => unreachable!("handled above"),
            };
            crate::sqlite_printf::fixed3(r)
        }
        (v, _) => {
            let text = match v {
                Value::Int(i) => i.to_string(),
                Value::Real(r) => format!("{r}"),
                Value::Text(t) => t.clone(),
                Value::Null => unreachable!("handled above"),
            };
            if text.is_empty() {
                "(empty)".into()
            } else {
                text.bytes()
                    .map(|b| {
                        if (b' '..=b'~').contains(&b) {
                            b as char
                        } else {
                            '@'
                        }
                    })
                    .collect()
            }
        }
    }
}

/// The number at the start of a text, as SQLite reads text in a numeric context (0 when there is none).
fn numeric_prefix(t: &str) -> f64 {
    let t = t.trim_start();
    let mut end = 0;
    for i in (1..=t.len()).rev() {
        if t.is_char_boundary(i)
            && t[..i].parse::<f64>().is_ok()
            && !t[..i].ends_with(['e', 'E', '+', '-'])
        {
            end = i;
            break;
        }
    }
    t[..end].parse().unwrap_or(0.0)
}

/// The values of a result, formatted and ordered by the query's sort mode, ready to compare or hash.
pub fn result_values(rows: &[Row], types: &str, sort: Sort) -> Result<Vec<String>, String> {
    let tys: Vec<char> = types.chars().collect();
    let mut formatted: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for r in rows {
        if r.len() != tys.len() {
            return Err(format!("a row of {} columns for types {types}", r.len()));
        }
        formatted.push(
            r.iter()
                .zip(&tys)
                .map(|(v, &t)| format_value(v, t))
                .collect(),
        );
    }
    if sort == Sort::Rows {
        formatted.sort();
    }
    let mut values: Vec<String> = formatted.into_iter().flatten().collect();
    if sort == Sort::Values {
        values.sort();
    }
    Ok(values)
}

/// The MD5 of the values, each followed by a newline.
pub fn hash_values(values: &[String]) -> String {
    let mut m = Md5::new();
    for v in values {
        m.update(v.as_bytes());
        m.update(b"\n");
    }
    hex(&m.finish())
}

/// An engine that runs SQL text.
pub trait SqlEngine {
    /// The name in `skipif` and `onlyif`: `sqlite` or `postgresql` (later `crossdb`).
    fn slt_name(&self) -> &'static str;
    fn run_sql(&mut self, sql: &str) -> Result<Vec<Row>, EngineError>;
    /// Starts a fresh, empty database for the next script.
    fn fresh(&mut self) -> Result<(), EngineError>;
}

impl SqlEngine for crate::sqlite::Sqlite {
    fn slt_name(&self) -> &'static str {
        "sqlite"
    }

    fn run_sql(&mut self, sql: &str) -> Result<Vec<Row>, EngineError> {
        self.sql(sql)
    }

    fn fresh(&mut self) -> Result<(), EngineError> {
        crate::Engine::reset(self)
    }
}

impl SqlEngine for crate::postgres::Postgres {
    fn slt_name(&self) -> &'static str {
        "postgresql"
    }

    fn run_sql(&mut self, sql: &str) -> Result<Vec<Row>, EngineError> {
        self.sql(sql)
    }

    fn fresh(&mut self) -> Result<(), EngineError> {
        crate::Engine::reset(self)
    }
}

/// The outcome of running a script.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub statements: usize,
    pub queries: usize,
    /// Records whose conditions exclude this engine, or that follow a `halt`.
    pub skipped: usize,
    pub failures: Vec<String>,
}

/// Runs a parsed script on a fresh database, giving every engine each record's first text.
pub fn run(records: &[Record], db: &mut dyn SqlEngine) -> Result<Report, EngineError> {
    run_with(records, db, false)
}

/// Runs a parsed paired script on a fresh database: CrossDB runs each record's CrossQL text, and the other engines
/// its SQL text after `==== sql`, skipping a record that has none.
pub fn run_paired(records: &[Record], db: &mut dyn SqlEngine) -> Result<Report, EngineError> {
    run_with(records, db, true)
}

fn run_with(
    records: &[Record],
    db: &mut dyn SqlEngine,
    paired: bool,
) -> Result<Report, EngineError> {
    db.fresh()?;
    let name = db.slt_name();
    let sql_engine = paired && name != "crossdb";
    let mut report = Report::default();
    let mut labels: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for (n, r) in records.iter().enumerate() {
        if !r.applies_to(name) {
            report.skipped += 1;
            continue;
        }
        // The text this engine runs.
        let text = match &r.kind {
            Kind::Statement { sql, paired, .. } | Kind::Query { sql, paired, .. } => {
                match (sql_engine, paired) {
                    (false, _) => Some(sql),
                    (true, Some(p)) => Some(p),
                    (true, None) => {
                        report.skipped += 1;
                        continue;
                    }
                }
            }
            _ => None,
        };
        let sql = text.map(String::as_str).unwrap_or("");
        match &r.kind {
            Kind::Halt => {
                report.skipped += records.len() - n - 1;
                break;
            }
            Kind::HashThreshold(_) => {}
            Kind::Statement { ok, .. } => {
                report.statements += 1;
                match (db.run_sql(sql), ok) {
                    (Ok(_), true) | (Err(_), false) => {}
                    (Ok(_), false) => report.failures.push(format!(
                        "line {}: the statement succeeded but should fail:\n{sql}",
                        r.line
                    )),
                    (Err(e), true) => report
                        .failures
                        .push(format!("line {}: the statement failed: {e}\n{sql}", r.line)),
                }
            }
            Kind::Query {
                types,
                sort,
                label,
                expected,
                ..
            } => {
                report.queries += 1;
                let values = match db
                    .run_sql(sql)
                    .map_err(|e| e.to_string())
                    .and_then(|rows| result_values(&rows, types, *sort))
                {
                    Ok(v) => v,
                    Err(e) => {
                        report
                            .failures
                            .push(format!("line {}: the query failed: {e}\n{sql}", r.line));
                        continue;
                    }
                };
                let hash = hash_values(&values);
                let ok = match expected {
                    Expected::Values(want) => &values == want,
                    Expected::Hash { count, md5 } => values.len() == *count && &hash == md5,
                };
                if !ok {
                    let got = if values.len() <= 16 {
                        values.join(" ")
                    } else {
                        format!("{} values hashing to {hash}", values.len())
                    };
                    report.failures.push(format!(
                        "line {}: wrong result: got {got}, expected {expected:?}\n{sql}",
                        r.line
                    ));
                }
                // Queries with the same label must give the same result.
                if let Some(l) = label {
                    match labels.get(l) {
                        Some((h, line)) if *h != hash => report.failures.push(format!(
                            "line {}: label {l} differs from its result at line {line}",
                            r.line
                        )),
                        Some(_) => {}
                        None => {
                            labels.insert(l.clone(), (hash, r.line));
                        }
                    }
                }
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCRIPT: &str = "\
# a comment\nhash-threshold 8\n\nstatement ok\nCREATE TABLE t1(a INTEGER, b TEXT)\n\nonlyif mssql # not this one\nstatement ok\nSELECT 1\n\nskipif sqlite\nquery I nosort label-1\nSELECT a\nFROM t1\n----\n1\n2\n\nquery IT rowsort\nSELECT a, b FROM t1\n----\n3 values hashing to 0123456789ABCDEF0123456789abcdef\n\nstatement error\nSELEC\n";

    #[test]
    fn records_are_read_with_their_conditions() {
        let r = parse(SCRIPT).unwrap();
        assert_eq!(r.len(), 6);
        assert_eq!(r[0].kind, Kind::HashThreshold(8));
        assert_eq!(r[2].conditions, vec![Condition::OnlyIf("mssql".into())]);
        assert!(!r[2].applies_to("sqlite"));
        assert!(!r[3].applies_to("sqlite") && r[3].applies_to("postgresql"));
        assert_eq!(
            r[3].kind,
            Kind::Query {
                types: "I".into(),
                sort: Sort::None,
                label: Some("label-1".into()),
                sql: "SELECT a\nFROM t1".into(),
                paired: None,
                expected: Expected::Values(vec!["1".into(), "2".into()]),
            }
        );
        assert!(
            matches!(&r[4].kind, Kind::Query { expected: Expected::Hash { count: 3, md5 }, .. }
            if md5 == "0123456789abcdef0123456789abcdef")
        );
        assert_eq!(r[4].line, 19);
        assert_eq!(
            r[5].kind,
            Kind::Statement {
                ok: false,
                sql: "SELEC".into(),
                paired: None,
            }
        );
        assert!(parse("query X nosort\nSELECT 1\n").is_err());
        assert!(parse("statement maybe\nSELECT 1\n").is_err());
        assert!(parse("onlyif sqlite\n").is_err());
        assert!(parse("query I nosort\n----\n1\n").is_err(), "no SQL");
    }

    #[test]
    fn a_paired_record_holds_its_sql_text_after_the_marker() {
        let r = parse(
            "statement ok\nVALUES (1) |> INSERT INTO t\n==== sql\nINSERT INTO t VALUES (1)\n\nquery I rowsort\nFROM t\n|> SELECT a\n==== sql\nSELECT a\nFROM t\n----\n1\n\nquery I\nFROM t |> SELECT a\n----\n1\n",
        )
        .unwrap();
        assert!(
            matches!(&r[0].kind, Kind::Statement { sql, paired: Some(p), .. }
            if sql == "VALUES (1) |> INSERT INTO t" && p == "INSERT INTO t VALUES (1)")
        );
        assert!(
            matches!(&r[1].kind, Kind::Query { sql, paired: Some(p), expected: Expected::Values(v), .. }
            if sql == "FROM t\n|> SELECT a" && p == "SELECT a\nFROM t" && v == &["1"])
        );
        assert!(matches!(&r[2].kind, Kind::Query { paired: None, .. }));
        // The marker twice, or with no text after it, is refused.
        assert_eq!(
            parse("statement ok\nX\n==== sql\nY\n==== sql\nZ\n")
                .unwrap_err()
                .line,
            5
        );
        assert!(parse("query I\nX\n==== sql\n----\n1\n").is_err());
    }

    #[test]
    fn values_are_formatted_sorted_and_hashed_as_the_reference_runner_does() {
        assert_eq!(format_value(&Value::Real(2.5), 'I'), "2");
        assert_eq!(format_value(&Value::Real(-2.5), 'I'), "-2");
        assert_eq!(format_value(&Value::Int(3), 'R'), "3.000");
        assert_eq!(format_value(&Value::Real(-0.0004), 'R'), "-0.000");
        assert_eq!(format_value(&Value::Text(String::new()), 'T'), "(empty)");
        assert_eq!(format_value(&Value::Text("a\tb".into()), 'T'), "a@b");
        assert_eq!(format_value(&Value::Text("12abc".into()), 'I'), "12");
        assert_eq!(format_value(&Value::Null, 'T'), "NULL");
        let rows = vec![
            vec![Value::Int(2), Value::Text("b".into())],
            vec![Value::Int(10), Value::Text("a".into())],
        ];
        assert_eq!(
            result_values(&rows, "IT", Sort::None).unwrap(),
            ["2", "b", "10", "a"]
        );
        assert_eq!(
            result_values(&rows, "IT", Sort::Rows).unwrap(),
            ["10", "a", "2", "b"],
            "text order"
        );
        assert_eq!(
            result_values(&rows, "IT", Sort::Values).unwrap(),
            ["10", "2", "a", "b"]
        );
        assert!(result_values(&rows, "I", Sort::None).is_err());
        // MD5("1\n2\n"), by `printf '1\n2\n' | openssl dgst -md5`.
        assert_eq!(
            hash_values(&["1".into(), "2".into()]),
            "6ddb4095eb719e2a9f0a3f95677d24e0"
        );
    }
}
