//! A PostgreSQL client for the frontend/backend protocol version 3.0 (PostgreSQL documentation, chapter
//! "Frontend/Backend Protocol": sections "Message Flow" and "Message Formats"). Test-only, local servers only.
//!
//! What it speaks:
//!
//! - **Startup** with `user` and `database`, then `AuthenticationOk` only: the spike's server uses `trust`
//!   authentication (decision 5). Any other authentication request is an error.
//! - **Simple query** (`Query`), for setup statements.
//! - **Extended query** with prepared statements: `Parse` once, then `Bind`, `Execute` and `Sync` in one write per
//!   call. Parameters and results are in binary format; rows are handed to a callback as borrowed column slices, so
//!   the hot path allocates nothing.
//! - **COPY FROM STDIN** in binary format (section "COPY" of the SQL reference, "Binary Format"), for loading.
//!
//! An `ErrorResponse` becomes [`Error::Server`] with its SQLSTATE; the connection stays usable once the server's
//! `ReadyForQuery` has been read, which every call waits for.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use crate::stream::Stream;

/// Where the server listens.
#[derive(Debug, Clone)]
pub enum Target {
    /// A Unix-domain socket: the server's `unix_socket_directories` entry and its port, which names the socket file
    /// `.s.PGSQL.<port>` (documentation, `unix_socket_directories`).
    Unix { dir: PathBuf, port: u16 },
    /// TCP, for example `127.0.0.1:5432`.
    Tcp(String),
}

/// A server error: the fields of an `ErrorResponse` (documentation, "Error and Notice Message Fields").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    /// `C`: the SQLSTATE code.
    pub code: String,
    /// `M`: the primary message.
    pub message: String,
}

impl ServerError {
    /// SQLSTATE 40001 `serialization_failure` or 40P01 `deadlock_detected` (documentation, "PostgreSQL Error
    /// Codes"): the transaction should be retried.
    pub fn is_retryable(&self) -> bool {
        self.code == "40001" || self.code == "40P01"
    }
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Server(ServerError),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "postgres i/o: {e}"),
            Error::Server(e) => write!(f, "postgres {}: {}", e.code, e.message),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e)
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> io::Error {
        match e {
            Error::Io(e) => e,
            Error::Server(s) => io::Error::other(format!("postgres {}: {}", s.code, s.message)),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// One row of a result: the body of a `DataRow` message.
pub struct Row<'a> {
    body: &'a [u8],
}

impl<'a> Row<'a> {
    /// The columns in order; `None` is SQL NULL.
    pub fn columns(&self) -> Columns<'a> {
        let n = u16::from_be_bytes([self.body[0], self.body[1]]);
        Columns {
            rest: &self.body[2..],
            left: n,
        }
    }
}

pub struct Columns<'a> {
    rest: &'a [u8],
    left: u16,
}

impl<'a> Iterator for Columns<'a> {
    type Item = Option<&'a [u8]>;

    fn next(&mut self) -> Option<Option<&'a [u8]>> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let len = i32::from_be_bytes(self.rest[..4].try_into().expect("4 bytes"));
        self.rest = &self.rest[4..];
        if len < 0 {
            return Some(None);
        }
        let (v, rest) = self.rest.split_at(len as usize);
        self.rest = rest;
        Some(Some(v))
    }
}

/// A connection.
pub struct Pg {
    stream: Stream,
    rbuf: Vec<u8>,
    rpos: usize,
    wbuf: Vec<u8>,
    /// The transaction status of the last `ReadyForQuery`: `I` idle, `T` in a transaction, `E` failed.
    pub status: u8,
}

/// The binary COPY header: signature, flags, header-extension length (SQL reference, COPY, "Binary Format").
const COPY_HEADER: &[u8] = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0";

impl Pg {
    /// Connects and logs in as `user` to `database`.
    pub fn connect(target: &Target, user: &str, database: &str) -> Result<Pg> {
        let stream = match target {
            Target::Unix { dir, port } => Stream::unix(&dir.join(format!(".s.PGSQL.{port}")))?,
            Target::Tcp(addr) => Stream::tcp(addr)?,
        };
        let mut pg = Pg {
            stream,
            rbuf: Vec::with_capacity(64 * 1024),
            rpos: 0,
            wbuf: Vec::new(),
            status: b'I',
        };
        // StartupMessage: Int32 length, Int32 196608 (protocol 3.0), name/value pairs, a final NUL.
        let mut body = Vec::new();
        body.extend_from_slice(&196_608i32.to_be_bytes());
        for (k, v) in [("user", user), ("database", database)] {
            cstr(&mut body, k);
            cstr(&mut body, v);
        }
        body.push(0);
        pg.wbuf
            .extend_from_slice(&(body.len() as i32 + 4).to_be_bytes());
        pg.wbuf.extend_from_slice(&body);
        pg.send()?;
        loop {
            let (ty, body) = pg.message()?;
            match ty {
                b'R' => {
                    let code = i32::from_be_bytes(body[..4].try_into().expect("4 bytes"));
                    if code != 0 {
                        return Err(Error::Io(io::Error::new(
                            io::ErrorKind::Unsupported,
                            format!(
                                "the server asked for authentication method {code}; only trust is supported"
                            ),
                        )));
                    }
                }
                b'E' => {
                    let e = server_error(body);
                    return Err(Error::Server(e));
                }
                b'Z' => {
                    pg.status = body[0];
                    return Ok(pg);
                }
                _ => {} // ParameterStatus, BackendKeyData, NoticeResponse
            }
        }
    }

    /// Which transport the connection uses.
    pub fn transport(&self) -> &'static str {
        self.stream.transport()
    }

    /// Runs `sql` as a simple query and discards any rows.
    pub fn simple(&mut self, sql: &str) -> Result<()> {
        self.simple_rows(sql, |_| {})
    }

    /// Runs `sql` as a simple query; rows come back in text format.
    pub fn simple_rows(&mut self, sql: &str, mut on_row: impl FnMut(&Row<'_>)) -> Result<()> {
        self.frame(b'Q', |b| cstr(b, sql));
        self.send()?;
        self.until_ready(&mut on_row)
    }

    /// Prepares `sql` as the named statement `name`, with parameter types `oids` (0 lets the server infer one).
    pub fn prepare(&mut self, name: &str, sql: &str, oids: &[u32]) -> Result<()> {
        self.frame(b'P', |b| {
            cstr(b, name);
            cstr(b, sql);
            b.extend_from_slice(&(oids.len() as i16).to_be_bytes());
            for o in oids {
                b.extend_from_slice(&o.to_be_bytes());
            }
        });
        self.frame(b'S', |_| {});
        self.send()?;
        self.until_ready(&mut |_| {})
    }

    /// Executes the prepared statement `name` with binary parameters (`None` is NULL), all result columns in binary
    /// format. Returns once the server is ready again.
    pub fn execute(
        &mut self,
        name: &str,
        params: &[Option<&[u8]>],
        mut on_row: impl FnMut(&Row<'_>),
    ) -> Result<()> {
        self.frame(b'B', |b| {
            cstr(b, ""); // unnamed portal
            cstr(b, name);
            b.extend_from_slice(&1i16.to_be_bytes()); // one format code for every parameter:
            b.extend_from_slice(&1i16.to_be_bytes()); // binary
            b.extend_from_slice(&(params.len() as i16).to_be_bytes());
            for p in params {
                match p {
                    Some(v) => {
                        b.extend_from_slice(&(v.len() as i32).to_be_bytes());
                        b.extend_from_slice(v);
                    }
                    None => b.extend_from_slice(&(-1i32).to_be_bytes()),
                }
            }
            b.extend_from_slice(&1i16.to_be_bytes()); // one result format code for every column:
            b.extend_from_slice(&1i16.to_be_bytes()); // binary
        });
        self.frame(b'E', |b| {
            cstr(b, "");
            b.extend_from_slice(&0i32.to_be_bytes()); // no row limit
        });
        self.frame(b'S', |_| {});
        self.send()?;
        self.until_ready(&mut on_row)
    }

    /// Loads rows with `COPY <table> FROM STDIN (FORMAT binary)`. `fill` is called with a buffer to append rows to
    /// with [`copy_row`]; it returns `false` when there are no more rows. Data is sent in chunks of about 1 MiB.
    pub fn copy_in(
        &mut self,
        table_and_columns: &str,
        mut fill: impl FnMut(&mut Vec<u8>) -> bool,
    ) -> Result<()> {
        self.frame(b'Q', |b| {
            cstr(
                b,
                &format!("COPY {table_and_columns} FROM STDIN (FORMAT binary)"),
            )
        });
        self.send()?;
        loop {
            let (ty, body) = self.message()?;
            match ty {
                b'G' => break, // CopyInResponse
                b'E' => {
                    let e = server_error(body);
                    self.until_ready(&mut |_| {})?;
                    return Err(Error::Server(e));
                }
                _ => {}
            }
        }
        let mut chunk = Vec::with_capacity(1 << 20);
        chunk.extend_from_slice(COPY_HEADER);
        loop {
            let more = fill(&mut chunk);
            if !more {
                chunk.extend_from_slice(&(-1i16).to_be_bytes()); // file trailer
            }
            if chunk.len() >= 1 << 20 || !more {
                let data = std::mem::take(&mut chunk);
                self.frame(b'd', |b| b.extend_from_slice(&data));
                self.send()?;
                chunk = data;
                chunk.clear();
            }
            if !more {
                break;
            }
        }
        self.frame(b'c', |_| {});
        self.send()?;
        self.until_ready(&mut |_| {})
    }

    /// Appends one message: its type byte, its length and the body `body` writes.
    fn frame(&mut self, ty: u8, body: impl FnOnce(&mut Vec<u8>)) {
        self.wbuf.push(ty);
        let at = self.wbuf.len();
        self.wbuf.extend_from_slice(&[0; 4]);
        body(&mut self.wbuf);
        let len = (self.wbuf.len() - at) as i32;
        self.wbuf[at..at + 4].copy_from_slice(&len.to_be_bytes());
    }

    fn send(&mut self) -> io::Result<()> {
        self.stream.write_all(&self.wbuf)?;
        self.wbuf.clear();
        Ok(())
    }

    /// Reads messages until `ReadyForQuery`, handing `DataRow`s to `on_row`. The first `ErrorResponse` is returned
    /// after the server is ready again.
    fn until_ready(&mut self, on_row: &mut dyn FnMut(&Row<'_>)) -> Result<()> {
        let mut err = None;
        loop {
            let (ty, body) = self.message()?;
            match ty {
                b'D' => on_row(&Row { body }),
                b'E' => {
                    if err.is_none() {
                        err = Some(server_error(body));
                    }
                }
                b'Z' => {
                    self.status = body[0];
                    return match err {
                        Some(e) => Err(Error::Server(e)),
                        None => Ok(()),
                    };
                }
                _ => {} // ParseComplete, BindComplete, RowDescription, CommandComplete, NoData, notices...
            }
        }
    }

    /// The next backend message: its type and body. The body borrows the read buffer until the next call.
    fn message(&mut self) -> io::Result<(u8, &[u8])> {
        self.fill(5)?;
        let ty = self.rbuf[self.rpos];
        let len = i32::from_be_bytes(
            self.rbuf[self.rpos + 1..self.rpos + 5]
                .try_into()
                .expect("4 bytes"),
        );
        if len < 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a message length below 4",
            ));
        }
        let total = 1 + len as usize;
        self.fill(total)?;
        let start = self.rpos + 5;
        self.rpos += total;
        Ok((ty, &self.rbuf[start..start + total - 5]))
    }

    /// Ensures at least `n` unread bytes are buffered.
    fn fill(&mut self, n: usize) -> io::Result<()> {
        if self.rbuf.len() - self.rpos >= n {
            return Ok(());
        }
        if self.rpos > 0 {
            self.rbuf.drain(..self.rpos);
            self.rpos = 0;
        }
        while self.rbuf.len() < n {
            let have = self.rbuf.len();
            let want = (n - have).max(64 * 1024);
            self.rbuf.resize(have + want, 0);
            let got = self.stream.read(&mut self.rbuf[have..])?;
            self.rbuf.truncate(have + got);
            if got == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the server closed the connection",
                ));
            }
        }
        Ok(())
    }
}

/// Appends one binary-COPY tuple: its field count, then each field's length and bytes (`None` is NULL).
pub fn copy_row(buf: &mut Vec<u8>, fields: &[Option<&[u8]>]) {
    buf.extend_from_slice(&(fields.len() as i16).to_be_bytes());
    for f in fields {
        match f {
            Some(v) => {
                buf.extend_from_slice(&(v.len() as i32).to_be_bytes());
                buf.extend_from_slice(v);
            }
            None => buf.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
}

fn cstr(b: &mut Vec<u8>, s: &str) {
    b.extend_from_slice(s.as_bytes());
    b.push(0);
}

/// Parses an `ErrorResponse` body: one-byte field codes, each followed by a NUL-terminated string, then a NUL.
fn server_error(body: &[u8]) -> ServerError {
    let mut e = ServerError {
        code: String::new(),
        message: String::new(),
    };
    let mut rest = body;
    while let Some((&code, tail)) = rest.split_first() {
        if code == 0 {
            break;
        }
        let end = tail.iter().position(|&c| c == 0).unwrap_or(tail.len());
        let value = String::from_utf8_lossy(&tail[..end]).into_owned();
        match code {
            b'C' => e.code = value,
            b'M' => e.message = value,
            _ => {}
        }
        rest = tail.get(end + 1..).unwrap_or(&[]);
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_fields_are_parsed() {
        let body = b"SERROR\0C40001\0Mcould not serialize access\0\0";
        let e = server_error(body);
        assert_eq!(e.code, "40001");
        assert_eq!(e.message, "could not serialize access");
        assert!(e.is_retryable());
    }

    #[test]
    fn data_row_columns_include_nulls() {
        // Two columns: "ab", then NULL.
        let body = [0, 2, 0, 0, 0, 2, b'a', b'b', 0xff, 0xff, 0xff, 0xff];
        let cols: Vec<_> = Row { body: &body }.columns().collect();
        assert_eq!(cols, vec![Some(&b"ab"[..]), None]);
    }

    #[test]
    fn copy_rows_are_length_prefixed() {
        let mut b = Vec::new();
        copy_row(&mut b, &[Some(&[1, 2, 3]), None]);
        assert_eq!(b, [0, 2, 0, 0, 0, 3, 1, 2, 3, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(COPY_HEADER.len(), 19);
    }

    /// Needs a running server: `CROSSDB_PG_SOCKET_DIR` and `CROSSDB_PG_PORT` (or `CROSSDB_PG_TCP`), user `postgres`,
    /// trust authentication.
    fn live() -> Option<Pg> {
        let target = match (
            std::env::var("CROSSDB_PG_SOCKET_DIR"),
            std::env::var("CROSSDB_PG_PORT"),
        ) {
            (Ok(dir), Ok(port)) => Target::Unix {
                dir: dir.into(),
                port: port.parse().ok()?,
            },
            _ => Target::Tcp(std::env::var("CROSSDB_PG_TCP").ok()?),
        };
        Some(Pg::connect(&target, "postgres", "postgres").expect("connect"))
    }

    #[test]
    #[ignore = "needs a PostgreSQL server (see `live`)"]
    fn prepared_statements_copy_and_errors_against_a_server() {
        let mut pg = live().expect("set CROSSDB_PG_* to a server");
        eprintln!("transport: {}", pg.transport());
        pg.simple(
            "DROP TABLE IF EXISTS rc_test; CREATE TABLE rc_test (k bigint PRIMARY KEY, v bytea)",
        )
        .unwrap();
        let mut n = 0i64;
        pg.copy_in("rc_test (k, v)", |b| {
            copy_row(b, &[Some(&n.to_be_bytes()), Some(&[n as u8; 3])]);
            n += 1;
            n < 1000
        })
        .unwrap();
        pg.prepare("get", "SELECT v FROM rc_test WHERE k = $1", &[20])
            .unwrap();
        let mut got = Vec::new();
        pg.execute("get", &[Some(&7i64.to_be_bytes())], |r| {
            got.extend(r.columns().map(|c| c.unwrap().to_vec()))
        })
        .unwrap();
        assert_eq!(got, vec![vec![7u8; 3]]);
        let mut count = String::new();
        pg.simple_rows("SELECT count(*) FROM rc_test", |r| {
            count = String::from_utf8(r.columns().next().unwrap().unwrap().to_vec()).unwrap()
        })
        .unwrap();
        assert_eq!(count, "1000");
        match pg.simple("SELECT * FROM no_such_table") {
            Err(Error::Server(e)) => assert_eq!(e.code, "42P01"),
            other => panic!("expected undefined_table, got {other:?}"),
        }
        // Still usable after the error.
        pg.simple("DROP TABLE rc_test").unwrap();
    }
}
