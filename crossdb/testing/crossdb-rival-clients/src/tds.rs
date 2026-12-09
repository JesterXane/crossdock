//! A SQL Server client for the Tabular Data Stream protocol, version 7.4 (Microsoft, "[MS-TDS]: Tabular Data
//! Stream Protocol", Open Specifications; section numbers below are that document's). Test-only, local servers
//! only.
//!
//! What it speaks:
//!
//! - **Packets** (2.2.3.1): an 8-byte header (type, status, big-endian length and SPID, packet ID, window); a
//!   message is split into packets of the negotiated packet size, the last one marked end of message.
//! - **PRELOGIN** (2.2.6.5) with the `VERSION`, `ENCRYPTION`, `INSTOPT`, `THREADID` and `MARS` options, then
//!   **LOGIN7** (2.2.6.4) with SQL Server authentication. The encryption the client offers is a parameter; this
//!   module has no TLS, so it refuses any answer that would need it.
//! - **SQL batches** (2.2.6.7), **bulk loads** (2.2.6.1, `INSERT BULK` then a streamed `BULK_LOAD` message) and
//!   **RPC requests** (2.2.6.6), by procedure name or by the well-known procedure IDs
//!   (`sp_prepare`, `sp_execute`), each with the transaction-descriptor header of `ALL_HEADERS` (2.2.5.3).
//! - The **token stream** of the response (2.2.7): `COLMETADATA`, `ROW`, `NBCROW`, `RETURNSTATUS`, `RETURNVALUE`,
//!   `ERROR`, `INFO`, `ENVCHANGE`, `LOGINACK`, `FEATUREEXTACK`, `ORDER` and the three `DONE` tokens. Column and
//!   parameter types are the integer, binary and character types the spike's workload uses (2.2.5.4); any other
//!   type is an error.
//!
//! An `ERROR` token becomes [`Error::Server`] with its error number; the connection stays usable once the whole
//! response has been read, which every call does.

use std::io::{self, Read, Write};

use crate::stream::Stream;

/// Packet types (2.2.3.1.1).
mod packet {
    pub const SQL_BATCH: u8 = 0x01;
    pub const BULK_LOAD: u8 = 0x07;
    pub const RPC: u8 = 0x03;
    pub const LOGIN7: u8 = 0x10;
    pub const PRELOGIN: u8 = 0x12;
}

/// The end-of-message bit of the packet header's status (2.2.3.1.2).
const EOM: u8 = 0x01;
const HEADER: usize = 8;
/// The packet size the client asks for in LOGIN7 until the server's `ENVCHANGE` says otherwise; 4096 is the
/// protocol's default (2.2.6.4, `PacketSize`).
pub const DEFAULT_PACKET_SIZE: usize = 4096;
/// TDS 7.4 (2.2.6.4, `TDSVersion`).
const TDS_7_4: u32 = 0x7400_0004;

/// PRELOGIN `ENCRYPTION` values (2.2.6.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Encryption {
    Off = 0x00,
    On = 0x01,
    NotSupported = 0x02,
    Required = 0x03,
}

impl Encryption {
    fn from_byte(b: u8) -> Option<Encryption> {
        Some(match b {
            0x00 => Encryption::Off,
            0x01 => Encryption::On,
            0x02 => Encryption::NotSupported,
            0x03 => Encryption::Required,
            _ => return None,
        })
    }
}

/// The well-known stored procedure IDs an RPC request can name instead of a procedure name (2.2.6.6, `ProcID`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum ProcId {
    ExecuteSql = 10,
    Prepare = 11,
    Execute = 12,
    Unprepare = 15,
}

/// The procedure an RPC request calls.
#[derive(Debug, Clone, Copy)]
pub enum Proc<'a> {
    Id(ProcId),
    Name(&'a str),
}

/// An RPC parameter (2.2.6.6, `ParameterData`), unnamed.
#[derive(Debug, Clone, Copy)]
pub enum Param<'a> {
    /// `bigint`, sent as `INTNTYPE` of length 8; `None` is NULL.
    BigInt(Option<i64>),
    /// `int`, sent as `INTNTYPE` of length 4; `None` is NULL.
    Int(Option<i32>),
    /// An `int OUTPUT` parameter, sent as NULL.
    IntOut,
    /// `varbinary(8000)` (`BIGVARBINARYTYPE`); `None` is NULL. At most 8000 bytes.
    VarBinary(Option<&'a [u8]>),
    /// `nvarchar`: `nvarchar(4000)` up to 4000 UTF-16 code units, otherwise `nvarchar(max)` sent as a single PLP
    /// chunk (2.2.5.2.3).
    NVarChar(&'a str),
}

/// A server error: the fields of an `ERROR` token (2.2.7.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    pub number: i32,
    pub state: u8,
    pub class: u8,
    pub message: String,
}

impl ServerError {
    /// Errors after which the transaction should be run again (Microsoft Learn, "Transactions with
    /// Memory-Optimized Tables", section "Conflict detection and retry logic", and "Snapshot isolation in SQL
    /// Server"): 1205 deadlock victim; 3960 snapshot isolation update conflict (disk tables); 41302 update
    /// conflict, 41301 dependency failure, 41305 repeatable-read validation failure and 41325 serializable
    /// validation failure (memory-optimized tables).
    pub fn is_retryable(&self) -> bool {
        matches!(self.number, 1205 | 3960 | 41301 | 41302 | 41305 | 41325)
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
            Error::Io(e) => write!(f, "sql server i/o: {e}"),
            Error::Server(e) => write!(f, "sql server error {}: {}", e.number, e.message),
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
            Error::Server(s) => {
                io::Error::other(format!("sql server error {}: {}", s.number, s.message))
            }
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

fn bad(what: impl Into<String>) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, what.into()))
}

fn unsupported(what: impl Into<String>) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::Unsupported, what.into()))
}

/// How the bytes of one value are laid out (2.2.5.2 and 2.2.5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Fixed-length types: exactly this many bytes, never NULL.
    Fixed(usize),
    /// `BYTELEN_TYPE`s: a one-byte length, 0 is NULL.
    ByteLen,
    /// `USHORTLEN_TYPE`s: a two-byte length, 0xFFFF is NULL.
    UShortLen,
    /// Partially length-prefixed (2.2.5.2.3): the `max` types.
    Plp,
}

/// One column of a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// The type token (2.2.5.4.1 to 2.2.5.4.3).
    pub ty: u8,
    pub name: String,
    layout: Layout,
}

/// Where a value of the current row is.
#[derive(Debug, Clone, Copy)]
enum Cell {
    Null,
    /// In the response message.
    Msg(usize, usize),
    /// In the scratch buffer (PLP values, which arrive in chunks).
    Scratch(usize, usize),
}

/// One row of a result, as raw values in the server's encoding (little-endian integers, UTF-16LE text).
pub struct Row<'a> {
    pub columns: &'a [Column],
    cells: &'a [Cell],
    msg: &'a [u8],
    scratch: &'a [u8],
}

impl<'a> Row<'a> {
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Column `i`'s bytes; `None` is NULL.
    pub fn get(&self, i: usize) -> Option<&'a [u8]> {
        match self.cells[i] {
            Cell::Null => None,
            Cell::Msg(a, b) => Some(&self.msg[a..b]),
            Cell::Scratch(a, b) => Some(&self.scratch[a..b]),
        }
    }

    /// Column `i` as a signed integer of any width; `None` is NULL.
    pub fn int(&self, i: usize) -> Option<i64> {
        self.get(i).map(le_int)
    }

    /// Column `i` as text (character columns, decoded from UTF-16LE or, for `char`/`varchar`, taken as ASCII).
    pub fn text(&self, i: usize) -> Option<String> {
        let b = self.get(i)?;
        Some(match self.columns[i].ty {
            0xEF | 0xE7 => utf16le(b),
            _ => String::from_utf8_lossy(b).into_owned(),
        })
    }
}

fn le_int(b: &[u8]) -> i64 {
    match b.len() {
        1 => i64::from(b[0]),
        2 => i64::from(i16::from_le_bytes([b[0], b[1]])),
        4 => i64::from(i32::from_le_bytes(b.try_into().expect("4 bytes"))),
        8 => i64::from_le_bytes(b.try_into().expect("8 bytes")),
        n => panic!("not an integer of 1, 2, 4 or 8 bytes: {n}"),
    }
}

fn utf16le(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
}

/// What an RPC call returned besides its rows.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RpcOut {
    /// The procedure's `RETURNSTATUS` (2.2.7.18), if it sent one.
    pub status: Option<i32>,
    /// The output parameters (`RETURNVALUE`, 2.2.7.19) in order, as integers; non-integer outputs are `None`.
    pub outputs: Vec<Option<i64>>,
    /// The row count of the last `DONE`/`DONEPROC`/`DONEINPROC` token that carried one.
    pub rows: Option<u64>,
}

/// A connection.
pub struct Tds {
    stream: Stream,
    packet_size: usize,
    /// The transaction descriptor of the open transaction, 0 outside one (2.2.5.3.2; set by `ENVCHANGE` types 8, 9
    /// and 10, 2.2.7.9).
    txn: u64,
    /// The server's default collation (`ENVCHANGE` type 7), sent with character parameters.
    collation: [u8; 5],
    /// What the server answered in PRELOGIN.
    pub encryption: Encryption,
    wbuf: Vec<u8>,
    /// `wbuf` split into packets.
    pbuf: Vec<u8>,
    msg: Vec<u8>,
    scratch: Vec<u8>,
    columns: Vec<Column>,
    cells: Vec<Cell>,
    /// The last `COLMETADATA` token as received, for a bulk load to send back.
    colmetadata: Vec<u8>,
    packet_id: u8,
}

/// The LOGIN7 fields the client sets.
#[derive(Debug, Clone, Copy)]
pub struct Login<'a> {
    pub user: &'a str,
    pub password: &'a str,
    pub database: &'a str,
    pub app: &'a str,
    /// The encryption offered in PRELOGIN. This module has no TLS: anything the server answers that would need it
    /// is an error.
    pub encryption: Encryption,
    pub packet_size: usize,
}

impl Tds {
    /// Connects over TCP to `addr` (for example `127.0.0.1:1433`) and logs in.
    pub fn connect(addr: &str, login: &Login<'_>) -> Result<Tds> {
        let stream = Stream::tcp(addr)?;
        let mut tds = Tds {
            stream,
            packet_size: DEFAULT_PACKET_SIZE,
            txn: 0,
            collation: [0; 5],
            encryption: Encryption::NotSupported,
            wbuf: Vec::with_capacity(DEFAULT_PACKET_SIZE),
            pbuf: Vec::with_capacity(DEFAULT_PACKET_SIZE),
            msg: Vec::with_capacity(64 * 1024),
            scratch: Vec::new(),
            columns: Vec::new(),
            cells: Vec::new(),
            colmetadata: Vec::new(),
            packet_id: 1,
        };
        tds.wbuf.clear();
        prelogin(&mut tds.wbuf, login.encryption);
        tds.send(packet::PRELOGIN)?;
        tds.receive()?;
        let answer = prelogin_encryption(&tds.msg)?;
        tds.encryption = answer;
        if needs_tls(login.encryption, answer) {
            return Err(unsupported(format!(
                "the server answered encryption {answer:?} to {:?}; this client has no TLS",
                login.encryption
            )));
        }
        tds.wbuf.clear();
        login7(&mut tds.wbuf, login);
        tds.send(packet::LOGIN7)?;
        tds.receive()?;
        let mut acked = false;
        tds.tokens(&mut |_| {}, &mut RpcOut::default(), &mut acked)?;
        if !acked {
            return Err(bad("the server sent no LOGINACK"));
        }
        Ok(tds)
    }

    /// Whether a transaction is open on the connection.
    pub fn in_transaction(&self) -> bool {
        self.txn != 0
    }

    /// The negotiated packet size.
    pub fn packet_size(&self) -> usize {
        self.packet_size
    }

    /// Runs `sql` as a SQL batch and discards any rows.
    pub fn batch(&mut self, sql: &str) -> Result<RpcOut> {
        self.batch_rows(sql, |_| {})
    }

    /// Runs `sql` as a SQL batch, handing each row to `on_row`.
    pub fn batch_rows(&mut self, sql: &str, mut on_row: impl FnMut(&Row<'_>)) -> Result<RpcOut> {
        self.wbuf.clear();
        all_headers(&mut self.wbuf, self.txn);
        utf16(&mut self.wbuf, sql);
        self.send(packet::SQL_BATCH)?;
        self.response(&mut on_row)
    }

    /// Calls `proc` with `params`, handing each row to `on_row`.
    pub fn rpc(
        &mut self,
        proc: Proc<'_>,
        params: &[Param<'_>],
        mut on_row: impl FnMut(&Row<'_>),
    ) -> Result<RpcOut> {
        self.wbuf.clear();
        all_headers(&mut self.wbuf, self.txn);
        rpc_request(&mut self.wbuf, proc, params, self.collation)?;
        self.send(packet::RPC)?;
        self.response(&mut on_row)
    }

    /// Prepares `sql`, whose parameters are declared by `decl` (for example `@k bigint`), with `sp_prepare`;
    /// returns the statement handle for [`Tds::execute`].
    pub fn prepare(&mut self, decl: &str, sql: &str) -> Result<i32> {
        let out = self.rpc(
            Proc::Id(ProcId::Prepare),
            &[Param::IntOut, Param::NVarChar(decl), Param::NVarChar(sql)],
            |_| {},
        )?;
        match out.outputs.first() {
            Some(Some(h)) => Ok(*h as i32),
            _ => Err(bad("sp_prepare returned no handle")),
        }
    }

    /// Runs a statement prepared by [`Tds::prepare`] with `sp_execute`.
    pub fn execute(
        &mut self,
        handle: i32,
        params: &[Param<'_>],
        on_row: impl FnMut(&Row<'_>),
    ) -> Result<RpcOut> {
        // sp_execute's first parameter is the handle; a fixed array avoids allocating on the hot path for up to
        // 15 statement parameters.
        let mut all = [Param::Int(None); 16];
        if params.len() >= all.len() {
            return Err(unsupported("more than 15 statement parameters"));
        }
        all[0] = Param::Int(Some(handle));
        all[1..=params.len()].copy_from_slice(params);
        self.rpc(Proc::Id(ProcId::Execute), &all[..=params.len()], on_row)
    }

    /// Loads rows into `table` with a bulk load (2.2.6.1, "Bulk Load BCP"): the SQL batch `INSERT BULK table
    /// (columns)`, then one `BULK_LOAD` message of `COLMETADATA`, `ROW` tokens and `DONE`. The column metadata is
    /// the server's own, from `SELECT TOP 0` of the same columns. `columns` pairs each column name with its SQL type
    /// as `INSERT BULK` takes it, for example `("k", "bigint")`. `fill` appends one row to the [`BulkRow`] per call
    /// and returns `false` when there are no more rows; the message is sent in packets as it grows. Returns the
    /// number of rows the server loaded.
    pub fn bulk_load(
        &mut self,
        table: &str,
        columns: &[(&str, &str)],
        mut fill: impl FnMut(&mut BulkRow<'_>) -> Result<bool>,
    ) -> Result<u64> {
        let names: Vec<&str> = columns.iter().map(|c| c.0).collect();
        self.batch(&format!("SELECT TOP 0 {} FROM {table}", names.join(", ")))?;
        if self.columns.len() != columns.len() {
            return Err(bad("SELECT TOP 0 returned other columns than asked for"));
        }
        let decl: Vec<String> = columns.iter().map(|(n, t)| format!("{n} {t}")).collect();
        self.batch(&format!("INSERT BULK {table} ({})", decl.join(", ")))?;
        let layouts: Vec<Layout> = self.columns.iter().map(|c| c.layout).collect();
        self.wbuf.clear();
        self.wbuf.extend_from_slice(&self.colmetadata);
        loop {
            let more = {
                let mut row = BulkRow {
                    out: &mut self.wbuf,
                    layouts: &layouts,
                    next: 0,
                };
                row.out.push(0xD1); // ROW
                let more = fill(&mut row)?;
                if row.next != layouts.len() {
                    return Err(bad(format!(
                        "a bulk-load row has {} of {} columns",
                        row.next,
                        layouts.len()
                    )));
                }
                more
            };
            if self.wbuf.len() >= 256 * 1024 {
                self.flush(packet::BULK_LOAD, false)?;
            }
            if !more {
                break;
            }
        }
        // DONE: status 0, CurCmd 0, row count 0.
        self.wbuf.extend_from_slice(&[0xFD, 0, 0, 0, 0]);
        self.wbuf.extend_from_slice(&0u64.to_le_bytes());
        self.send(packet::BULK_LOAD)?;
        let out = self.response(&mut |_| {})?;
        Ok(out.rows.unwrap_or(0))
    }

    /// Writes `wbuf` as one message of packet type `ty`.
    fn send(&mut self, ty: u8) -> Result<()> {
        self.flush(ty, true)
    }

    /// Writes `wbuf` as packets of type `ty`. With `last`, everything is sent and the final packet ends the message;
    /// otherwise only whole packets are sent, keeping at least one byte back for the final packet, and the rest stays
    /// in `wbuf`. This lets a bulk load stream a message of any size.
    fn flush(&mut self, ty: u8, last: bool) -> Result<()> {
        let max = self.packet_size - HEADER;
        let n = if last {
            self.wbuf.len()
        } else if self.wbuf.len() <= max {
            return Ok(());
        } else {
            (self.wbuf.len() - 1) / max * max
        };
        let mut packets = std::mem::take(&mut self.pbuf);
        packets.clear();
        if last && n == 0 {
            // An empty message is still one packet.
            header(&mut packets, ty, EOM, HEADER, self.packet_id);
            self.packet_id = self.packet_id.wrapping_add(1);
        }
        let mut chunks = self.wbuf[..n].chunks(max).peekable();
        while let Some(c) = chunks.next() {
            let status = if last && chunks.peek().is_none() {
                EOM
            } else {
                0
            };
            header(&mut packets, ty, status, HEADER + c.len(), self.packet_id);
            packets.extend_from_slice(c);
            self.packet_id = self.packet_id.wrapping_add(1);
        }
        let r = self.stream.write_all(&packets);
        self.pbuf = packets;
        self.wbuf.drain(..n);
        Ok(r?)
    }

    /// Reads one whole message into `msg`.
    fn receive(&mut self) -> Result<()> {
        self.msg.clear();
        loop {
            let mut h = [0u8; HEADER];
            self.stream.read_exact(&mut h)?;
            let len = usize::from(u16::from_be_bytes([h[2], h[3]]));
            if len < HEADER {
                return Err(bad(format!(
                    "packet length {len} is shorter than its header"
                )));
            }
            let at = self.msg.len();
            self.msg.resize(at + len - HEADER, 0);
            self.stream.read_exact(&mut self.msg[at..])?;
            if h[1] & EOM != 0 {
                return Ok(());
            }
        }
    }

    fn response(&mut self, on_row: &mut dyn FnMut(&Row<'_>)) -> Result<RpcOut> {
        self.receive()?;
        let mut out = RpcOut::default();
        self.tokens(on_row, &mut out, &mut false)?;
        Ok(out)
    }

    /// Walks the token stream of `msg`. Returns the first `ERROR` token as the result, after reading everything.
    fn tokens(
        &mut self,
        on_row: &mut dyn FnMut(&Row<'_>),
        out: &mut RpcOut,
        acked: &mut bool,
    ) -> Result<()> {
        let msg = std::mem::take(&mut self.msg);
        let r = self.walk(&msg, on_row, out, acked);
        self.msg = msg;
        r
    }

    fn walk(
        &mut self,
        msg: &[u8],
        on_row: &mut dyn FnMut(&Row<'_>),
        out: &mut RpcOut,
        acked: &mut bool,
    ) -> Result<()> {
        let mut r = Reader { b: msg, at: 0 };
        let mut first_error: Option<ServerError> = None;
        while r.at < msg.len() {
            let token = r.u8()?;
            match token {
                // COLMETADATA (2.2.7.4)
                0x81 => {
                    let start = r.at - 1;
                    let n = r.u16()?;
                    self.columns.clear();
                    if n != 0xFFFF {
                        for _ in 0..n {
                            let _user_type = r.u32()?;
                            let _flags = r.u16()?;
                            let (ty, layout) = type_info(&mut r)?;
                            let name = r.b_varchar()?;
                            self.columns.push(Column { ty, name, layout });
                        }
                    }
                    self.colmetadata.clear();
                    self.colmetadata.extend_from_slice(&msg[start..r.at]);
                }
                // ROW (2.2.7.20) and NBCROW (2.2.7.15)
                0xD1 | 0xD2 => {
                    self.cells.clear();
                    self.scratch.clear();
                    let bitmap = if token == 0xD2 {
                        let n = self.columns.len().div_ceil(8);
                        Some(r.take(n)?)
                    } else {
                        None
                    };
                    for i in 0..self.columns.len() {
                        let null = bitmap.is_some_and(|m| m[i / 8] & (1 << (i % 8)) != 0);
                        let cell = if null {
                            Cell::Null
                        } else {
                            value(&mut r, self.columns[i].layout, &mut self.scratch)?
                        };
                        self.cells.push(cell);
                    }
                    on_row(&Row {
                        columns: &self.columns,
                        cells: &self.cells,
                        msg,
                        scratch: &self.scratch,
                    });
                }
                // RETURNSTATUS (2.2.7.18)
                0x79 => out.status = Some(r.u32()? as i32),
                // RETURNVALUE (2.2.7.19)
                0xAC => {
                    let _ordinal = r.u16()?;
                    let _name = r.b_varchar()?;
                    let _status = r.u8()?;
                    let _user_type = r.u32()?;
                    let _flags = r.u16()?;
                    let (ty, layout) = type_info(&mut r)?;
                    self.scratch.clear();
                    let v = match value(&mut r, layout, &mut self.scratch)? {
                        Cell::Null => None,
                        Cell::Msg(a, b) if is_int(ty) => Some(le_int(&msg[a..b])),
                        _ => None,
                    };
                    out.outputs.push(v);
                }
                // ERROR (2.2.7.10) and INFO (2.2.7.13)
                0xAA | 0xAB => {
                    let len = usize::from(r.u16()?);
                    let mut t = Reader {
                        b: r.take(len)?,
                        at: 0,
                    };
                    let number = t.u32()? as i32;
                    let state = t.u8()?;
                    let class = t.u8()?;
                    let message = t.us_varchar()?;
                    if token == 0xAA && first_error.is_none() {
                        first_error = Some(ServerError {
                            number,
                            state,
                            class,
                            message,
                        });
                    }
                }
                // ENVCHANGE (2.2.7.9)
                0xE3 => {
                    let len = usize::from(r.u16()?);
                    self.env_change(r.take(len)?)?;
                }
                // LOGINACK (2.2.7.14)
                0xAD => {
                    let len = usize::from(r.u16()?);
                    r.take(len)?;
                    *acked = true;
                }
                // ORDER (2.2.7.17), TABNAME (2.2.7.22), COLINFO (2.2.7.3), SSPI (2.2.7.21): skipped by length.
                0xA9 | 0xA4 | 0xA5 | 0xED => {
                    let len = usize::from(r.u16()?);
                    r.take(len)?;
                }
                // FEATUREEXTACK (2.2.7.11): FeatureId, then a DWORD length and data, until 0xFF.
                0xAE => loop {
                    if r.u8()? == 0xFF {
                        break;
                    }
                    let len = r.u32()? as usize;
                    r.take(len)?;
                },
                // DONE, DONEPROC, DONEINPROC (2.2.7.6 to 2.2.7.8)
                0xFD..=0xFF => {
                    let status = r.u16()?;
                    let _cur_cmd = r.u16()?;
                    let count = r.u64()?;
                    if status & 0x0010 != 0 {
                        out.rows = Some(count);
                    }
                }
                t => return Err(unsupported(format!("token 0x{t:02X}"))),
            }
        }
        match first_error {
            Some(e) => Err(Error::Server(e)),
            None => Ok(()),
        }
    }

    /// Applies an `ENVCHANGE` body (2.2.7.9): its type, then its new and old values.
    fn env_change(&mut self, body: &[u8]) -> Result<()> {
        let mut r = Reader { b: body, at: 0 };
        match r.u8()? {
            // Packet size, as text.
            4 => {
                let size = r.b_varchar()?;
                self.packet_size = size
                    .parse()
                    .map_err(|_| bad(format!("packet size {size:?}")))?;
            }
            // SQL collation: B_VARBYTE of 5 bytes.
            7 => {
                let n = usize::from(r.u8()?);
                if n == 5 {
                    self.collation.copy_from_slice(r.take(5)?);
                }
            }
            // Begin transaction: the new descriptor, a B_VARBYTE of 8 bytes.
            8 => {
                let n = usize::from(r.u8()?);
                if n != 8 {
                    return Err(bad(format!("transaction descriptor of {n} bytes")));
                }
                self.txn = u64::from_le_bytes(r.take(8)?.try_into().expect("8 bytes"));
            }
            // Commit, rollback, and transaction ended (types 9, 10 and 17).
            9 | 10 | 17 => self.txn = 0,
            _ => {}
        }
        Ok(())
    }
}

/// One row of a bulk load, filled column by column in the table's order, each value encoded as the server's
/// column metadata says (2.2.5.2.3).
pub struct BulkRow<'a> {
    out: &'a mut Vec<u8>,
    layouts: &'a [Layout],
    next: usize,
}

impl BulkRow<'_> {
    fn layout(&mut self) -> Result<Layout> {
        let l = *self
            .layouts
            .get(self.next)
            .ok_or_else(|| bad("more bulk-load values than columns"))?;
        self.next += 1;
        Ok(l)
    }

    /// An integer column of 1, 2, 4 or 8 bytes (the low bytes of `v`).
    pub fn int(&mut self, v: i64) -> Result<()> {
        let b = v.to_le_bytes();
        match self.layout()? {
            Layout::Fixed(n) if matches!(n, 1 | 2 | 4 | 8) => self.out.extend_from_slice(&b[..n]),
            Layout::ByteLen => {
                // INTN: the metadata's length decides the width; a bulk load of bigint columns uses 8.
                self.out.push(8);
                self.out.extend_from_slice(&b);
            }
            l => return Err(unsupported(format!("an integer value for a {l:?} column"))),
        }
        Ok(())
    }

    /// A binary or character column's bytes (character columns in the column's own encoding).
    pub fn bytes(&mut self, v: &[u8]) -> Result<()> {
        match self.layout()? {
            Layout::UShortLen if v.len() < 0xFFFF => {
                self.out.extend_from_slice(&(v.len() as u16).to_le_bytes());
                self.out.extend_from_slice(v);
            }
            Layout::Plp => {
                self.out.extend_from_slice(&(v.len() as u64).to_le_bytes());
                if !v.is_empty() {
                    self.out.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    self.out.extend_from_slice(v);
                }
                self.out.extend_from_slice(&0u32.to_le_bytes());
            }
            l => {
                return Err(unsupported(format!(
                    "a {}-byte value for a {l:?} column",
                    v.len()
                )));
            }
        }
        Ok(())
    }
}

fn is_int(ty: u8) -> bool {
    matches!(ty, 0x26 | 0x30 | 0x34 | 0x38 | 0x7F)
}

/// Whether the client must start TLS after PRELOGIN (2.2.6.5, the second encryption table): anything but "no
/// encryption" does.
fn needs_tls(sent: Encryption, answer: Encryption) -> bool {
    !(answer == Encryption::NotSupported
        || (sent == Encryption::NotSupported && answer == Encryption::Off))
}

/// A packet header (2.2.3.1): type, status, length (big-endian), SPID 0, packet ID, window 0.
fn header(b: &mut Vec<u8>, ty: u8, status: u8, len: usize, id: u8) {
    b.push(ty);
    b.push(status);
    b.extend_from_slice(&(len as u16).to_be_bytes());
    b.extend_from_slice(&[0, 0, id, 0]);
}

/// The PRELOGIN body (2.2.6.5): the option table, big-endian offsets from the start of the body, then the data.
fn prelogin(b: &mut Vec<u8>, encryption: Encryption) {
    let version = [0u8, 0, 0, 0, 0, 0]; // UL_VERSION and US_SUBBUILD: the client's own version, informational
    let options: [(u8, &[u8]); 5] = [
        (0x00, &version),                          // VERSION
        (0x01, &[encryption as u8]),               // ENCRYPTION
        (0x02, &[0]),                              // INSTOPT: the default instance
        (0x03, &std::process::id().to_le_bytes()), // THREADID
        (0x04, &[0]),                              // MARS off
    ];
    let mut offset = options.len() * 5 + 1;
    for (token, data) in options {
        b.push(token);
        b.extend_from_slice(&(offset as u16).to_be_bytes());
        b.extend_from_slice(&(data.len() as u16).to_be_bytes());
        offset += data.len();
    }
    b.push(0xFF);
    for (_, data) in options {
        b.extend_from_slice(data);
    }
}

/// The server's PRELOGIN answer's `ENCRYPTION` value.
fn prelogin_encryption(body: &[u8]) -> Result<Encryption> {
    let mut at = 0;
    while at + 5 <= body.len() && body[at] != 0xFF {
        let (token, off, len) = (
            body[at],
            usize::from(u16::from_be_bytes([body[at + 1], body[at + 2]])),
            usize::from(u16::from_be_bytes([body[at + 3], body[at + 4]])),
        );
        if token == 0x01 {
            if len != 1 || off >= body.len() {
                return Err(bad("malformed ENCRYPTION option"));
            }
            return Encryption::from_byte(body[off])
                .ok_or_else(|| bad(format!("encryption value 0x{:02X}", body[off])));
        }
        at += 5;
    }
    Err(bad("the PRELOGIN answer has no ENCRYPTION option"))
}

/// The LOGIN7 password obfuscation (2.2.6.4, `Password`): every byte of the UTF-16LE password has its nibbles
/// swapped and is XORed with 0xA5. This is not encryption.
fn obfuscate(b: &mut [u8]) {
    for x in b {
        *x = x.rotate_left(4) ^ 0xA5;
    }
}

/// The LOGIN7 body (2.2.6.4).
fn login7(b: &mut Vec<u8>, l: &Login<'_>) {
    // Fixed part: 36 bytes of fields, 58 bytes of offsets and lengths: 94 in all, where the variable data starts.
    const FIXED: usize = 94;
    let strings: [(&str, bool); 9] = [
        ("localhost", false),             // HostName
        (l.user, false),                  // UserName
        (l.password, true),               // Password
        (l.app, false),                   // AppName
        ("", false),                      // ServerName
        ("", false),                      // Unused (no extension)
        ("crossdb-rival-clients", false), // CltIntName
        ("", false),                      // Language
        (l.database, false),              // Database
    ];
    let mut data = Vec::new();
    let mut offsets = Vec::with_capacity(58);
    for (s, password) in strings {
        let at = FIXED + data.len();
        let start = data.len();
        utf16(&mut data, s);
        if password {
            obfuscate(&mut data[start..]);
        }
        let chars = (data.len() - start) / 2;
        offsets.extend_from_slice(&(at as u16).to_le_bytes());
        offsets.extend_from_slice(&(chars as u16).to_le_bytes());
    }
    offsets.extend_from_slice(&[0; 6]); // ClientID (MAC address): zeros
    let end = (FIXED + data.len()) as u16;
    for _ in 0..3 {
        // SSPI, AtchDBFile, ChangePassword: empty
        offsets.extend_from_slice(&end.to_le_bytes());
        offsets.extend_from_slice(&0u16.to_le_bytes());
    }
    offsets.extend_from_slice(&0u32.to_le_bytes()); // cbSSPILong
    debug_assert_eq!(36 + offsets.len(), FIXED);
    let total = FIXED + data.len();
    b.extend_from_slice(&(total as u32).to_le_bytes());
    b.extend_from_slice(&TDS_7_4.to_le_bytes());
    b.extend_from_slice(&(l.packet_size as u32).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes()); // ClientProgVer
    b.extend_from_slice(&std::process::id().to_le_bytes()); // ClientPID
    b.extend_from_slice(&0u32.to_le_bytes()); // ConnectionID
    // OptionFlags1: fUseDB (0x20), fDatabase fatal (0x40), fSetLang (0x80); little-endian, ASCII, IEEE floats.
    b.push(0xE0);
    // OptionFlags2: fLanguage fatal (0x01), fODBC (0x02); SQL Server authentication (fIntSecurity 0).
    b.push(0x03);
    b.push(0x00); // TypeFlags
    b.push(0x00); // OptionFlags3: no extension
    b.extend_from_slice(&0i32.to_le_bytes()); // ClientTimeZone
    b.extend_from_slice(&0x0409u32.to_le_bytes()); // ClientLCID: en-US
    b.extend_from_slice(&offsets);
    b.extend_from_slice(&data);
}

/// `ALL_HEADERS` (2.2.5.3) with only the transaction-descriptor header (2.2.5.3.2), required in SQL batch and RPC
/// requests from TDS 7.2 on.
fn all_headers(b: &mut Vec<u8>, txn: u64) {
    b.extend_from_slice(&22u32.to_le_bytes()); // TotalLength
    b.extend_from_slice(&18u32.to_le_bytes()); // HeaderLength
    b.extend_from_slice(&2u16.to_le_bytes()); // HeaderType: transaction descriptor
    b.extend_from_slice(&txn.to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes()); // OutstandingRequestCount
}

/// One RPC request (2.2.6.6): the procedure, option flags 0, then each parameter.
fn rpc_request(
    b: &mut Vec<u8>,
    proc: Proc<'_>,
    params: &[Param<'_>],
    collation: [u8; 5],
) -> Result<()> {
    match proc {
        Proc::Id(id) => {
            b.extend_from_slice(&0xFFFFu16.to_le_bytes());
            b.extend_from_slice(&(id as u16).to_le_bytes());
        }
        Proc::Name(name) => {
            let at = b.len();
            b.extend_from_slice(&[0, 0]);
            utf16(b, name);
            let chars = (b.len() - at - 2) / 2;
            b[at..at + 2].copy_from_slice(&(chars as u16).to_le_bytes());
        }
    }
    b.extend_from_slice(&0u16.to_le_bytes()); // OptionFlags
    for p in params {
        b.push(0); // unnamed
        match *p {
            Param::BigInt(v) => int_param(b, 0, 8, v.map(|v| v.to_le_bytes().to_vec())),
            Param::Int(v) => int_param(b, 0, 4, v.map(|v| v.to_le_bytes().to_vec())),
            Param::IntOut => int_param(b, 1, 4, None),
            Param::VarBinary(v) => {
                b.push(0); // status
                b.push(0xA5); // BIGVARBINARYTYPE
                b.extend_from_slice(&8000u16.to_le_bytes());
                match v {
                    Some(v) if v.len() > 8000 => {
                        return Err(unsupported("varbinary parameters longer than 8000 bytes"));
                    }
                    Some(v) => {
                        b.extend_from_slice(&(v.len() as u16).to_le_bytes());
                        b.extend_from_slice(v);
                    }
                    None => b.extend_from_slice(&0xFFFFu16.to_le_bytes()),
                }
            }
            Param::NVarChar(s) => {
                b.push(0); // status
                b.push(0xE7); // NVARCHARTYPE
                let units = s.encode_utf16().count();
                if units <= 4000 {
                    b.extend_from_slice(&8000u16.to_le_bytes());
                    b.extend_from_slice(&collation);
                    b.extend_from_slice(&((units * 2) as u16).to_le_bytes());
                    utf16(b, s);
                } else {
                    b.extend_from_slice(&0xFFFFu16.to_le_bytes()); // nvarchar(max)
                    b.extend_from_slice(&collation);
                    let bytes = (units * 2) as u64;
                    b.extend_from_slice(&bytes.to_le_bytes()); // PLP total length
                    b.extend_from_slice(&(bytes as u32).to_le_bytes()); // one chunk
                    utf16(b, s);
                    b.extend_from_slice(&0u32.to_le_bytes()); // PLP terminator
                }
            }
        }
    }
    Ok(())
}

/// An `INTNTYPE` parameter of `width` bytes.
fn int_param(b: &mut Vec<u8>, status: u8, width: u8, v: Option<Vec<u8>>) {
    b.push(status);
    b.push(0x26);
    b.push(width);
    match v {
        Some(v) => {
            b.push(width);
            b.extend_from_slice(&v);
        }
        None => b.push(0),
    }
}

fn utf16(b: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16() {
        b.extend_from_slice(&u.to_le_bytes());
    }
}

/// A `TYPE_INFO` (2.2.5.6): the type token and how its values are laid out.
fn type_info(r: &mut Reader<'_>) -> Result<(u8, Layout)> {
    let ty = r.u8()?;
    let layout = match ty {
        // Fixed-length types (2.2.5.4.1): NULLTYPE, INT1, BIT, INT2, INT4, DATETIM4, FLT4, MONEY, DATETIME,
        // FLT8, MONEY4, INT8.
        0x1F => Layout::Fixed(0),
        0x30 | 0x32 => Layout::Fixed(1),
        0x34 => Layout::Fixed(2),
        0x38 | 0x3A | 0x3B | 0x7A => Layout::Fixed(4),
        0x3C | 0x3D | 0x3E | 0x7F => Layout::Fixed(8),
        // BYTELEN types with a length byte: GUID, INTN, BITN, FLTN, MONEYN, DATETIMN.
        0x24 | 0x26 | 0x68 | 0x6D | 0x6E | 0x6F => {
            r.u8()?;
            Layout::ByteLen
        }
        // DECIMALN, NUMERICN: length, precision, scale.
        0x6A | 0x6C => {
            r.take(3)?;
            Layout::ByteLen
        }
        // DATEN: no extra data. TIMEN, DATETIME2N, DATETIMEOFFSETN: a scale byte.
        0x28 => Layout::ByteLen,
        0x29..=0x2B => {
            r.u8()?;
            Layout::ByteLen
        }
        // BIGVARBINARY, BIGBINARY: a two-byte maximum length; 0xFFFF is `max`.
        0xA5 | 0xAD => {
            if r.u16()? == 0xFFFF {
                Layout::Plp
            } else {
                Layout::UShortLen
            }
        }
        // BIGVARCHAR, BIGCHAR, NVARCHAR, NCHAR: a maximum length and a collation.
        0xA7 | 0xAF | 0xE7 | 0xEF => {
            let max = r.u16()?;
            r.take(5)?;
            if max == 0xFFFF {
                Layout::Plp
            } else {
                Layout::UShortLen
            }
        }
        t => return Err(unsupported(format!("column type 0x{t:02X}"))),
    };
    Ok((ty, layout))
}

/// One value (`TYPE_VARBYTE`, 2.2.5.2.3).
fn value(r: &mut Reader<'_>, layout: Layout, scratch: &mut Vec<u8>) -> Result<Cell> {
    Ok(match layout {
        Layout::Fixed(n) => {
            let at = r.at;
            r.take(n)?;
            Cell::Msg(at, at + n)
        }
        Layout::ByteLen => {
            let n = usize::from(r.u8()?);
            if n == 0 {
                Cell::Null
            } else {
                let at = r.at;
                r.take(n)?;
                Cell::Msg(at, at + n)
            }
        }
        Layout::UShortLen => {
            let n = r.u16()?;
            if n == 0xFFFF {
                Cell::Null
            } else {
                let at = r.at;
                r.take(usize::from(n))?;
                Cell::Msg(at, at + usize::from(n))
            }
        }
        Layout::Plp => {
            let total = r.u64()?;
            if total == u64::MAX {
                Cell::Null
            } else {
                let start = scratch.len();
                loop {
                    let n = r.u32()? as usize;
                    if n == 0 {
                        break;
                    }
                    scratch.extend_from_slice(r.take(n)?);
                }
                Cell::Scratch(start, scratch.len())
            }
        }
    })
}

/// A bounds-checked little-endian reader over a token stream.
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| bad("the token stream ends early"))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("2 bytes"),
        ))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    /// `B_VARCHAR`: a one-byte count of UTF-16 code units, then the text.
    fn b_varchar(&mut self) -> Result<String> {
        let n = usize::from(self.u8()?);
        Ok(utf16le(self.take(n * 2)?))
    }

    /// `US_VARCHAR`: a two-byte count of UTF-16 code units, then the text.
    fn us_varchar(&mut self) -> Result<String> {
        let n = usize::from(self.u16()?);
        Ok(utf16le(self.take(n * 2)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_obfuscation_swaps_nibbles_then_xors() {
        // 'a' in UTF-16LE is 61 00: 0x61 -> 0x16 ^ 0xA5 = 0xB3; 0x00 -> 0xA5.
        let mut b = vec![0x61, 0x00];
        obfuscate(&mut b);
        assert_eq!(b, [0xB3, 0xA5]);
    }

    #[test]
    fn prelogin_offsets_point_at_the_data() {
        let mut b = Vec::new();
        prelogin(&mut b, Encryption::NotSupported);
        // Five options of 5 bytes and the terminator: data starts at 26.
        assert_eq!(b[25], 0xFF);
        assert_eq!(&b[0..5], &[0x00, 0, 26, 0, 6]);
        assert_eq!(&b[5..10], &[0x01, 0, 32, 0, 1]);
        assert_eq!(b[32], 0x02);
        assert_eq!(prelogin_encryption(&b).unwrap(), Encryption::NotSupported);
    }

    #[test]
    fn only_answers_without_tls_are_accepted() {
        use Encryption::*;
        assert!(!needs_tls(NotSupported, NotSupported));
        assert!(!needs_tls(NotSupported, Off));
        assert!(!needs_tls(Off, NotSupported));
        assert!(needs_tls(Off, Off)); // the login packet is encrypted
        assert!(needs_tls(NotSupported, Required));
        assert!(needs_tls(On, On));
    }

    #[test]
    fn login7_lengths_and_offsets() {
        let mut b = Vec::new();
        login7(
            &mut b,
            &Login {
                user: "sa",
                password: "a",
                database: "db",
                app: "x",
                encryption: Encryption::NotSupported,
                packet_size: 4096,
            },
        );
        let total = u32::from_le_bytes(b[0..4].try_into().unwrap()) as usize;
        assert_eq!(total, b.len());
        assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), TDS_7_4);
        // ibHostName is the first offset, at byte 36, and points just past the fixed part.
        assert_eq!(u16::from_le_bytes([b[36], b[37]]), 94);
        // The password ("a", one code unit) is obfuscated in place.
        let ib = usize::from(u16::from_le_bytes([b[44], b[45]]));
        assert_eq!(u16::from_le_bytes([b[46], b[47]]), 1);
        assert_eq!(&b[ib..ib + 2], &[0xB3, 0xA5]);
    }

    #[test]
    fn rpc_by_id_with_int_and_binary_params() {
        let mut b = Vec::new();
        rpc_request(
            &mut b,
            Proc::Id(ProcId::Execute),
            &[Param::Int(Some(7)), Param::VarBinary(Some(&[1, 2]))],
            [0; 5],
        )
        .unwrap();
        assert_eq!(
            b,
            [
                0xFF, 0xFF, 12, 0, // ProcID sp_execute
                0, 0, // OptionFlags
                0, 0, 0x26, 4, 4, 7, 0, 0, 0, // unnamed int 7
                0, 0, 0xA5, 0x40, 0x1F, 2, 0, 1, 2, // unnamed varbinary(8000) 0x0102
            ]
        );
    }

    /// A response with COLMETADATA (bigint, nvarchar(10)), an NBCROW with the second column NULL, a ROW, a
    /// RETURNVALUE, an ERROR and a DONE.
    #[test]
    fn token_stream_rows_outputs_and_errors() {
        let mut m = vec![0x81, 2, 0];
        m.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0x7F, 1, b'k', 0]); // bigint "k"
        m.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0xE7, 20, 0, 0, 0, 0, 0, 0, 1, b'v', 0]); // nvarchar "v"
        m.push(0xD2);
        m.push(0b10); // column 1 NULL
        m.extend_from_slice(&5i64.to_le_bytes());
        m.push(0xD1);
        m.extend_from_slice(&6i64.to_le_bytes());
        m.extend_from_slice(&[4, 0, b'h', 0, b'i', 0]);
        // RETURNVALUE: ordinal 0, name "", status 1, usertype, flags, INTN(4), value 42
        m.extend_from_slice(&[0xAC, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x26, 4, 4, 42, 0, 0, 0]);
        // ERROR 3960, state 2, class 16, message "x", server "", proc "", line 1
        let mut e = Vec::new();
        e.extend_from_slice(&3960i32.to_le_bytes());
        e.extend_from_slice(&[2, 16, 1, 0, b'x', 0, 0, 0]);
        e.extend_from_slice(&1i32.to_le_bytes());
        m.push(0xAA);
        m.extend_from_slice(&(e.len() as u16).to_le_bytes());
        m.extend_from_slice(&e);
        m.extend_from_slice(&[0xFD, 0x12, 0, 0, 0]);
        m.extend_from_slice(&2u64.to_le_bytes());

        let mut tds = offline();
        let mut rows = Vec::new();
        let mut out = RpcOut::default();
        let r = tds.walk(
            &m,
            &mut |row| rows.push((row.int(0), row.text(1))),
            &mut out,
            &mut false,
        );
        assert_eq!(
            rows,
            vec![(Some(5), None), (Some(6), Some("hi".to_string()))]
        );
        assert_eq!(out.outputs, vec![Some(42)]);
        assert_eq!(out.rows, Some(2));
        match r {
            Err(Error::Server(e)) => {
                assert_eq!(e.number, 3960);
                assert!(e.is_retryable());
            }
            other => panic!("expected the 3960 error, got {other:?}"),
        }
    }

    #[test]
    fn env_change_tracks_the_transaction_descriptor() {
        let mut tds = offline();
        let mut begin = vec![8, 8];
        begin.extend_from_slice(&0x1122u64.to_le_bytes());
        begin.push(0);
        tds.env_change(&begin).unwrap();
        assert!(tds.in_transaction());
        tds.env_change(&[9, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert!(!tds.in_transaction());
        tds.env_change(&[4, 4, b'8', 0, b'1', 0, b'9', 0, b'2', 0, 0])
            .unwrap();
        assert_eq!(tds.packet_size(), 8192);
    }

    #[test]
    fn truncated_streams_are_errors_not_panics() {
        let mut tds = offline();
        for m in [&[0x81, 1][..], &[0xFD, 0], &[0xAA, 10, 0, 1], &[0x79, 1]] {
            assert!(
                tds.walk(m, &mut |_| {}, &mut RpcOut::default(), &mut false)
                    .is_err()
            );
        }
    }

    /// Needs a running server: `CROSSDB_MSSQL_ADDR` (for example `127.0.0.1:1433`) and
    /// `CROSSDB_MSSQL_SA_PASSWORD_FILE`, the path of a file holding the `sa` password (never the password itself).
    fn live() -> Option<Tds> {
        let addr = std::env::var("CROSSDB_MSSQL_ADDR").ok()?;
        let file = std::env::var("CROSSDB_MSSQL_SA_PASSWORD_FILE").ok()?;
        let password = std::fs::read_to_string(file).expect("read the password file");
        let login = Login {
            user: "sa",
            password: password.trim(),
            database: "master",
            app: "crossdb-rival-clients test",
            encryption: Encryption::NotSupported,
            packet_size: DEFAULT_PACKET_SIZE,
        };
        Some(Tds::connect(&addr, &login).expect("connect"))
    }

    #[test]
    #[ignore = "needs a SQL Server (see `live`)"]
    fn batches_prepared_statements_transactions_and_errors_against_a_server() {
        let mut t = live().expect("set CROSSDB_MSSQL_* to a server");
        t.batch(
            "IF OBJECT_ID('tempdb..#rc') IS NOT NULL DROP TABLE #rc; \
             CREATE TABLE #rc (k bigint PRIMARY KEY, v varbinary(100))",
        )
        .unwrap();
        let ins = t
            .prepare(
                "@k bigint, @v varbinary(100)",
                "INSERT INTO #rc VALUES (@k, @v)",
            )
            .unwrap();
        for k in 0..100i64 {
            let out = t
                .execute(
                    ins,
                    &[
                        Param::BigInt(Some(k)),
                        Param::VarBinary(Some(&[k as u8; 3])),
                    ],
                    |_| {},
                )
                .unwrap();
            assert_eq!(out.rows, Some(1));
        }
        let get = t
            .prepare("@k bigint", "SELECT v FROM #rc WHERE k = @k")
            .unwrap();
        let mut got = Vec::new();
        t.execute(get, &[Param::BigInt(Some(7))], |r| {
            got.push(r.get(0).unwrap().to_vec())
        })
        .unwrap();
        assert_eq!(got, vec![vec![7u8; 3]]);
        let mut n = None;
        t.batch_rows("SELECT count(*) FROM #rc", |r| n = r.int(0))
            .unwrap();
        assert_eq!(n, Some(100));
        // An explicit transaction carries its descriptor in later requests.
        t.batch("BEGIN TRANSACTION").unwrap();
        assert!(t.in_transaction());
        t.execute(get, &[Param::BigInt(Some(8))], |_| {}).unwrap();
        t.batch("COMMIT").unwrap();
        assert!(!t.in_transaction());
        match t.batch("SELECT * FROM no_such_table") {
            Err(Error::Server(e)) => assert_eq!(e.number, 208),
            other => panic!("expected error 208, got {other:?}"),
        }
        // Still usable after the error.
        t.batch("DROP TABLE #rc").unwrap();
    }

    #[test]
    fn messages_stream_as_packets_and_only_the_last_ends_the_message() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut tds = offline_to(&l);
        let (mut peer, _) = l.accept().unwrap();
        tds.packet_size = HEADER + 8;
        tds.wbuf.extend(0u8..20);
        tds.flush(packet::BULK_LOAD, false).unwrap();
        // Two whole packets went out; 4 bytes stay for the final packet.
        assert_eq!(tds.wbuf, [16, 17, 18, 19]);
        tds.send(packet::BULK_LOAD).unwrap();
        let mut got = vec![0u8; 3 * HEADER + 20];
        peer.read_exact(&mut got).unwrap();
        assert_eq!(&got[..HEADER], &[0x07, 0, 0, 16, 0, 0, 1, 0]);
        assert_eq!(&got[HEADER..16], &[0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(&got[16..16 + HEADER], &[0x07, 0, 0, 16, 0, 0, 2, 0]);
        assert_eq!(&got[32..32 + HEADER], &[0x07, EOM, 0, 12, 0, 0, 3, 0]);
        assert_eq!(&got[40..], &[16, 17, 18, 19]);
    }

    #[test]
    fn bulk_rows_follow_the_column_layouts() {
        let mut out = Vec::new();
        let layouts = [Layout::Fixed(8), Layout::ByteLen, Layout::UShortLen];
        let mut row = BulkRow {
            out: &mut out,
            layouts: &layouts,
            next: 0,
        };
        row.int(1).unwrap();
        row.int(2).unwrap();
        row.bytes(&[7, 7]).unwrap();
        assert!(row.bytes(&[1]).is_err(), "one value too many");
        let mut want = 1i64.to_le_bytes().to_vec();
        want.push(8);
        want.extend_from_slice(&2i64.to_le_bytes());
        want.extend_from_slice(&[2, 0, 7, 7]);
        assert_eq!(out, want);
    }

    /// Needs a running server (see `live`): bulk-loads a disk table and reads it back.
    #[test]
    #[ignore = "needs a SQL Server (see `live`)"]
    fn bulk_load_against_a_server() {
        let mut t = live().expect("set CROSSDB_MSSQL_* to a server");
        t.batch(
            "IF OBJECT_ID('dbo.rc_bulk') IS NOT NULL DROP TABLE dbo.rc_bulk; \
             CREATE TABLE dbo.rc_bulk (k bigint NOT NULL PRIMARY KEY, v binary(100) NOT NULL)",
        )
        .unwrap();
        let mut k = 0i64;
        let n = t
            .bulk_load(
                "dbo.rc_bulk",
                &[("k", "bigint"), ("v", "binary(100)")],
                |row| {
                    row.int(k)?;
                    row.bytes(&[k as u8; 100])?;
                    k += 1;
                    Ok(k < 50_000)
                },
            )
            .unwrap();
        assert_eq!(n, 50_000);
        let mut count = None;
        t.batch_rows("SELECT count_big(*) FROM dbo.rc_bulk", |r| count = r.int(0))
            .unwrap();
        assert_eq!(count, Some(50_000));
        t.batch("DROP TABLE dbo.rc_bulk").unwrap();
    }

    /// A connection object with no server behind it, for the token-stream tests: a TCP listener on loopback that
    /// is never written to.
    fn offline() -> Tds {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        offline_to(&l)
    }

    fn offline_to(l: &std::net::TcpListener) -> Tds {
        let stream = Stream::tcp(&l.local_addr().unwrap().to_string()).unwrap();
        Tds {
            stream,
            packet_size: DEFAULT_PACKET_SIZE,
            txn: 0,
            collation: [0; 5],
            encryption: Encryption::NotSupported,
            wbuf: Vec::new(),
            pbuf: Vec::new(),
            msg: Vec::new(),
            scratch: Vec::new(),
            columns: Vec::new(),
            cells: Vec::new(),
            colmetadata: Vec::new(),
            packet_id: 1,
        }
    }
}
