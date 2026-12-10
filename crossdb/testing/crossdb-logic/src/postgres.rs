//! PostgreSQL as a reference engine, through our own test-only client for the frontend/backend protocol version 3.0
//! (decision 8): the startup message, `trust` login only (decision T), and the simple query protocol. Message
//! layouts follow the PostgreSQL documentation, "Frontend/Backend Protocol", chapters "Message Flow" and "Message
//! Formats" (<https://www.postgresql.org/docs/current/protocol.html>).
//!
//! Each connection works in its own schema, `crossdb_logic_<backend process ID>`, which [`Engine::reset`] drops and
//! creates again and closing the connection drops, so nothing outside it is touched and tests running in parallel
//! never share tables. The server sends the backend's process ID in BackendKeyData at login, and no two live
//! connections to one server share it.
//!
//! Configuration: `CROSSDB_PG_ADDR` (for example `127.0.0.1:5432`; unset means no PostgreSQL), `CROSSDB_PG_USER`
//! (default `postgres`) and `CROSSDB_PG_DB` (default: the user name).

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use crate::ast::{Dialect, Statement};
use crate::engine::{Engine, EngineError};
use crate::value::{Row, Value};

/// Protocol version 3.0: major 3 in the high 16 bits, minor 0 in the low.
pub const PROTOCOL_3_0: i32 = 196_608;
/// The prefix of each connection's working schema.
const SCHEMA_PREFIX: &str = "crossdb_logic";

/// Type OIDs from `pg_type` that the client maps to typed values; every other type is read as text.
mod oid {
    pub const BOOL: u32 = 16;
    pub const INT8: u32 = 20;
    pub const INT2: u32 = 21;
    pub const INT4: u32 = 23;
    pub const OID: u32 = 26;
    pub const FLOAT4: u32 = 700;
    pub const FLOAT8: u32 = 701;
    pub const NUMERIC: u32 = 1700;
}

/// A message from the server: its type byte and body (without the length).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub tag: u8,
    pub body: Vec<u8>,
}

/// The fields of an `ErrorResponse` or `NoticeResponse` the reports use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerError {
    pub severity: String,
    pub code: String,
    pub message: String,
}

/// The `StartupMessage`: length, protocol version, then `name\0value\0` pairs and a final `\0`.
pub fn startup_message(user: &str, database: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&PROTOCOL_3_0.to_be_bytes());
    for (k, v) in [
        ("user", user),
        ("database", database),
        ("client_encoding", "UTF8"),
        ("DateStyle", "ISO"),
    ] {
        body.extend_from_slice(k.as_bytes());
        body.push(0);
        body.extend_from_slice(v.as_bytes());
        body.push(0);
    }
    body.push(0);
    let mut out = ((body.len() + 4) as i32).to_be_bytes().to_vec();
    out.extend_from_slice(&body);
    out
}

/// A frontend message with a type byte: `tag`, a length that counts itself, and the body.
pub fn frontend_message(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// A `Query` message: the SQL text as a C string.
pub fn query_message(sql: &str) -> io::Result<Vec<u8>> {
    if sql.as_bytes().contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SQL text holds a NUL byte",
        ));
    }
    let mut body = sql.as_bytes().to_vec();
    body.push(0);
    Ok(frontend_message(b'Q', &body))
}

/// The longest server message accepted: a guard against a corrupt length, far above any result in the subset.
const MAX_MESSAGE: usize = 256 << 20;

/// Reads one backend message.
pub fn read_message(r: &mut impl Read) -> io::Result<Message> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = i32::from_be_bytes([head[1], head[2], head[3], head[4]]);
    if len < 4 || len as usize - 4 > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message {:?} with length {len}", head[0] as char),
        ));
    }
    let mut body = vec![0u8; len as usize - 4];
    r.read_exact(&mut body)?;
    Ok(Message { tag: head[0], body })
}

/// Reads a message body field by field.
struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(b: &'a [u8]) -> Cursor<'a> {
        Cursor { b, at: 0 }
    }

    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(short)?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn i16(&mut self) -> io::Result<i16> {
        Ok(i16::from_be_bytes(
            self.take(2)?.try_into().expect("2 bytes"),
        ))
    }

    fn i32(&mut self) -> io::Result<i32> {
        Ok(i32::from_be_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn cstr(&mut self) -> io::Result<&'a str> {
        let rest = &self.b[self.at..];
        let n = rest.iter().position(|&c| c == 0).ok_or_else(short)?;
        self.at += n + 1;
        std::str::from_utf8(&rest[..n]).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

fn short() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "message shorter than its fields",
    )
}

/// Parses an `ErrorResponse` or `NoticeResponse` body: `(code byte, C string)` fields ending with a zero byte.
pub fn parse_error(body: &[u8]) -> io::Result<ServerError> {
    let mut c = Cursor::new(body);
    let mut e = ServerError::default();
    loop {
        let kind = c.take(1)?[0];
        if kind == 0 {
            return Ok(e);
        }
        let v = c.cstr()?.to_string();
        match kind {
            b'S' => e.severity = v,
            b'C' => e.code = v,
            b'M' => e.message = v,
            _ => {}
        }
    }
}

/// Parses a `RowDescription` body into each column's type OID.
pub fn parse_row_description(body: &[u8]) -> io::Result<Vec<u32>> {
    let mut c = Cursor::new(body);
    let n = c.i16()?;
    let mut types = Vec::with_capacity(n.max(0) as usize);
    for _ in 0..n {
        c.cstr()?; // name
        c.i32()?; // table OID
        c.i16()?; // column number
        types.push(c.i32()? as u32); // type OID
        c.i16()?; // type size
        c.i32()?; // type modifier
        if c.i16()? != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a binary column in a simple query",
            ));
        }
    }
    Ok(types)
}

/// Parses a `DataRow` body (text format) into values typed by the row description.
pub fn parse_data_row(body: &[u8], types: &[u32]) -> io::Result<Row> {
    let mut c = Cursor::new(body);
    let n = c.i16()?;
    if n as usize != types.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a row of {n} columns for a description of {}", types.len()),
        ));
    }
    let mut row = Vec::with_capacity(types.len());
    for &t in types {
        let len = c.i32()?;
        if len == -1 {
            row.push(Value::Null);
            continue;
        }
        let text = std::str::from_utf8(c.take(len.max(0) as usize)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        row.push(typed(text, t)?);
    }
    Ok(row)
}

fn typed(text: &str, t: u32) -> io::Result<Value> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("type {t} value {text:?}"),
        )
    };
    Ok(match t {
        oid::INT2 | oid::INT4 | oid::INT8 | oid::OID => {
            Value::Int(text.parse().map_err(|_| bad())?)
        }
        oid::FLOAT4 | oid::FLOAT8 => Value::Real(match text {
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            "NaN" => f64::NAN,
            _ => text.parse().map_err(|_| bad())?,
        }),
        // `SUM(bigint)` is `numeric`: integral values stay integers, others become reals.
        oid::NUMERIC => match text.parse::<i64>() {
            Ok(i) => Value::Int(i),
            Err(_) => Value::Real(text.parse().map_err(|_| bad())?),
        },
        oid::BOOL => Value::Int(match text {
            "t" => 1,
            "f" => 0,
            _ => return Err(bad()),
        }),
        _ => Value::Text(text.to_string()),
    })
}

/// PostgreSQL over one connection.
pub struct Postgres {
    reader: BufReader<TcpStream>,
    writer: BufWriter<TcpStream>,
    /// This connection's working schema.
    schema: String,
}

impl Postgres {
    /// Connects to `addr` as `user` on `database`, logs in with `trust`, and creates the working schema.
    pub fn connect(addr: &str, user: &str, database: &str) -> Result<Postgres, EngineError> {
        let stream = TcpStream::connect(addr).map_err(|e| {
            EngineError::new(format!("could not connect to PostgreSQL at {addr}: {e}"))
        })?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        let mut pg = Postgres {
            reader: BufReader::new(stream.try_clone()?),
            writer: BufWriter::new(stream),
            schema: String::new(),
        };
        pg.writer.write_all(&startup_message(user, database))?;
        pg.writer.flush()?;
        loop {
            let m = read_message(&mut pg.reader)?;
            match m.tag {
                b'R' => {
                    let code = Cursor::new(&m.body).i32()?;
                    if code != 0 {
                        return Err(EngineError::new(format!(
                            "PostgreSQL asked for authentication method {code}; this client supports trust only \
                             (pg_hba.conf must trust 127.0.0.1 and ::1)"
                        )));
                    }
                }
                b'E' => {
                    let e = parse_error(&m.body)?;
                    return Err(EngineError::new(format!(
                        "{} {}: {}",
                        e.severity, e.code, e.message
                    )));
                }
                b'v' => {
                    return Err(EngineError::new("the server cannot speak protocol 3.0"));
                }
                b'K' => {
                    // BackendKeyData: the backend's process ID, then its secret key.
                    let pid = Cursor::new(&m.body).i32()?;
                    pg.schema = format!("{SCHEMA_PREFIX}_{pid}");
                }
                b'Z' => break,
                // ParameterStatus and notices are not needed.
                _ => {}
            }
        }
        if pg.schema.is_empty() {
            return Err(EngineError::new(
                "PostgreSQL sent no BackendKeyData, so the connection has no process ID to name its schema",
            ));
        }
        let schema = pg.schema.clone();
        pg.sql(&format!(
            "SET client_min_messages = warning; DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; \
             SET search_path TO {schema}"
        ))?;
        Ok(pg)
    }

    /// Connects with `CROSSDB_PG_ADDR`, `CROSSDB_PG_USER` and `CROSSDB_PG_DB`, or `None` when the address is unset.
    pub fn from_env() -> Option<Result<Postgres, EngineError>> {
        let addr = std::env::var("CROSSDB_PG_ADDR")
            .ok()
            .filter(|a| !a.is_empty())?;
        let user = std::env::var("CROSSDB_PG_USER").unwrap_or_else(|_| "postgres".into());
        let db = std::env::var("CROSSDB_PG_DB").unwrap_or_else(|_| user.clone());
        Some(Postgres::connect(&addr, &user, &db))
    }

    /// Runs SQL text with the simple query protocol and returns the last statement's rows. On an error the server
    /// skips the rest of the text; the error is returned after `ReadyForQuery`, so the connection stays usable.
    pub fn sql(&mut self, sql: &str) -> Result<Vec<Row>, EngineError> {
        self.writer.write_all(&query_message(sql)?)?;
        self.writer.flush()?;
        let mut types: Vec<u32> = Vec::new();
        let mut rows = Vec::new();
        let mut error = None;
        loop {
            let m = read_message(&mut self.reader)?;
            match m.tag {
                b'T' => {
                    types = parse_row_description(&m.body)?;
                    rows.clear();
                }
                b'D' => rows.push(parse_data_row(&m.body, &types)?),
                b'E' => error = Some(parse_error(&m.body)?),
                b'Z' => break,
                // CommandComplete, EmptyQueryResponse, notices and parameter changes.
                _ => {}
            }
        }
        match error {
            Some(e) => Err(EngineError::new(format!(
                "{} {}: {}",
                e.severity, e.code, e.message
            ))),
            None => Ok(rows),
        }
    }
}

impl Drop for Postgres {
    fn drop(&mut self) {
        // Best effort: drop the working schema, then Terminate. A schema left by a crash is dropped by the next
        // connection that gets the same backend process ID.
        if !self.schema.is_empty() {
            let schema = self.schema.clone();
            let _ = self.sql(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"));
        }
        let _ = self.writer.write_all(&frontend_message(b'X', &[]));
        let _ = self.writer.flush();
    }
}

impl Engine for Postgres {
    fn name(&self) -> &str {
        "postgres"
    }

    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    fn execute(&mut self, stmt: &Statement) -> Result<Vec<Row>, EngineError> {
        let text = self.text(stmt);
        self.sql(&text)
    }

    fn reset(&mut self) -> Result<(), EngineError> {
        let schema = self.schema.clone();
        self.sql(&format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; SET search_path TO {schema}"
        ))
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_and_query_messages_have_the_documented_layout() {
        let s = startup_message("u", "d");
        let len = i32::from_be_bytes(s[0..4].try_into().unwrap()) as usize;
        assert_eq!(len, s.len());
        assert_eq!(&s[4..8], &[0, 3, 0, 0], "protocol 3.0");
        assert!(s[8..].starts_with(b"user\0u\0database\0d\0"));
        assert_eq!(*s.last().unwrap(), 0);
        assert_eq!(query_message("SELECT 1").unwrap(), b"Q\0\0\0\x0dSELECT 1\0");
        assert!(query_message("a\0b").is_err());
        assert_eq!(frontend_message(b'X', &[]), b"X\0\0\0\x04");
    }

    /// A `RowDescription` field: name, table OID, column number, type OID, size, modifier, format.
    fn field(name: &str, ty: u32) -> Vec<u8> {
        let mut f = name.as_bytes().to_vec();
        f.push(0);
        f.extend_from_slice(&0i32.to_be_bytes());
        f.extend_from_slice(&0i16.to_be_bytes());
        f.extend_from_slice(&(ty as i32).to_be_bytes());
        f.extend_from_slice(&8i16.to_be_bytes());
        f.extend_from_slice(&(-1i32).to_be_bytes());
        f.extend_from_slice(&0i16.to_be_bytes());
        f
    }

    #[test]
    fn rows_are_read_with_their_types() {
        let mut desc = 5i16.to_be_bytes().to_vec();
        for (n, t) in [
            ("a", oid::INT8),
            ("b", oid::FLOAT8),
            ("c", 25),
            ("d", oid::NUMERIC),
            ("e", oid::BOOL),
        ] {
            desc.extend(field(n, t));
        }
        let types = parse_row_description(&desc).unwrap();
        let mut row = 5i16.to_be_bytes().to_vec();
        for v in [Some("-7"), Some("0.5"), Some("a,b"), Some("12"), None] {
            match v {
                Some(s) => {
                    row.extend_from_slice(&(s.len() as i32).to_be_bytes());
                    row.extend_from_slice(s.as_bytes());
                }
                None => row.extend_from_slice(&(-1i32).to_be_bytes()),
            }
        }
        assert_eq!(
            parse_data_row(&row, &types).unwrap(),
            vec![
                Value::Int(-7),
                Value::Real(0.5),
                Value::Text("a,b".into()),
                Value::Int(12),
                Value::Null
            ]
        );
        assert!(
            parse_data_row(&row[..row.len() - 2], &types).is_err(),
            "truncated"
        );
        assert!(
            parse_data_row(&3i16.to_be_bytes(), &types).is_err(),
            "wrong column count"
        );
    }

    #[test]
    fn errors_and_framing_are_checked() {
        let body = b"SERROR\0C42601\0Msyntax error at or near \"SELEC\"\0P1\0\0";
        let e = parse_error(body).unwrap();
        assert_eq!((e.severity.as_str(), e.code.as_str()), ("ERROR", "42601"));
        assert!(parse_error(b"SERROR").is_err());
        let mut framed: &[u8] = b"Z\0\0\0\x05I";
        assert_eq!(
            read_message(&mut framed).unwrap(),
            Message {
                tag: b'Z',
                body: b"I".to_vec()
            }
        );
        let mut bad: &[u8] = b"Z\0\0\0\x03";
        assert!(read_message(&mut bad).is_err(), "a length below 4");
    }
}
