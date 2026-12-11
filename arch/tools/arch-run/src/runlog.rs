//! The run log, format 1 (wiki ARCH-Run-Log-Format; JAM-727 decisions 16, 57 and 58): one file per start of an
//! instance, holding every line it printed byte for byte, each record checked by its own CRC-32C.
//!
//! - [`Header`], [`Record`] and [`read`]: the format, and a reader that stops at the first bad record (the torn tail).
//! - [`Lines`]: cuts a stream's bytes into line records (64 KiB parts, the `open` flag).
//! - [`Writer`]: appends records to a file under its size cap, then writes `dropped` and `exit` and syncs.

use crate::api::{Exit, InstanceId};
use arch_artifact::manifest::{name_ok, release_ok};
use crossdb_prims::crc32c::crc32c;
use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

pub const MAGIC: [u8; 4] = *b"CXRL";
pub const FORMAT: u16 = 1;
/// The largest payload, and the length at which a line is split.
pub const MAX_PAYLOAD: usize = 65_536;
/// A record's bytes besides its payload: 16 before it, 4 after.
pub const RECORD_OVERHEAD: usize = 20;
pub const DEFAULT_MAX_BYTES: u64 = 1 << 30;
pub const MIN_MAX_BYTES: u64 = 1 << 20;
const FLAG_OPEN: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub instance: InstanceId,
    pub start: u32,
    pub unit: String,
    pub release: String,
    pub node: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Stdout = 1,
    Stderr = 2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    Line {
        stream: Stream,
        open: bool,
        bytes: Vec<u8>,
    },
    Exit(Exit),
    Dropped(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u64,
    pub body: Body,
}

/// A header error (wiki table "Errors"). Record problems are never errors: they end the file as a torn tail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    BadMagic,
    UnsupportedFormat(u16),
    ReservedNotZero,
    BadValue(&'static str),
    BadText(&'static str),
    BadChecksum,
}

pub const CODES: &[&str] = &[
    "truncated",
    "bad-magic",
    "unsupported-format",
    "reserved-not-zero",
    "bad-value",
    "bad-text",
    "bad-checksum",
];

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Error::Truncated => "truncated",
            Error::BadMagic => "bad-magic",
            Error::UnsupportedFormat(_) => "unsupported-format",
            Error::ReservedNotZero => "reserved-not-zero",
            Error::BadValue(_) => "bad-value",
            Error::BadText(_) => "bad-text",
            Error::BadChecksum => "bad-checksum",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnsupportedFormat(v) => write!(
                f,
                "unsupported-format: format {v}; this reader reads format {FORMAT}"
            ),
            Error::BadValue(w) | Error::BadText(w) => write!(f, "{}: {w}", self.code()),
            _ => f.write_str(self.code()),
        }
    }
}

impl std::error::Error for Error {}

fn node_ok(s: &str) -> bool {
    (1..=253).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

fn text(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

impl Header {
    /// Checks the header's field rules, so a writer never writes a header a reader refuses.
    pub fn validate(&self) -> Result<(), Error> {
        if self.instance == [0; 16] {
            return Err(Error::BadValue("instance ID is all zero"));
        }
        if self.start == 0 {
            return Err(Error::BadValue("start is 0"));
        }
        if !name_ok(&self.unit, 1, 63) {
            return Err(Error::BadText("unit"));
        }
        if !release_ok(&self.release) {
            return Err(Error::BadText("release"));
        }
        if !node_ok(&self.node) {
            return Err(Error::BadText("node"));
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let mut b = Vec::with_capacity(64);
        b.extend_from_slice(&MAGIC);
        b.extend_from_slice(&FORMAT.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&self.instance);
        b.extend_from_slice(&self.start.to_le_bytes());
        text(&mut b, &self.unit);
        text(&mut b, &self.release);
        text(&mut b, &self.node);
        let crc = crc32c(&b);
        b.extend_from_slice(&crc.to_le_bytes());
        Ok(b)
    }
}

impl Record {
    /// The record's bytes. Panics on a payload over [`MAX_PAYLOAD`]; [`Lines`] never makes one.
    pub fn encode(&self) -> Vec<u8> {
        let (kind, flags, payload): (u8, u8, Vec<u8>) = match &self.body {
            Body::Line {
                stream,
                open,
                bytes,
            } => (
                *stream as u8,
                if *open { FLAG_OPEN } else { 0 },
                bytes.clone(),
            ),
            Body::Exit(e) => {
                let (k, v): (u8, i32) = match e {
                    Exit::Code(c) => (1, *c as i32),
                    Exit::Signal(s) => (2, *s as i32),
                    Exit::None => panic!("an exit record needs an exit"),
                };
                let mut p = vec![k];
                p.extend_from_slice(&v.to_le_bytes());
                (3, 0, p)
            }
            Body::Dropped(n) => (4, 0, n.to_le_bytes().to_vec()),
        };
        assert!(payload.len() <= MAX_PAYLOAD, "payload over 64 KiB");
        let mut b = Vec::with_capacity(RECORD_OVERHEAD + payload.len());
        b.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        b.push(kind);
        b.push(flags);
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&self.seq.to_le_bytes());
        b.extend_from_slice(&payload);
        let crc = crc32c(&b);
        b.extend_from_slice(&crc.to_le_bytes());
        b
    }
}

/// What a file reads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log {
    pub header: Header,
    pub records: Vec<Record>,
    /// Bytes after the last good record (wiki "Reading", step 2).
    pub torn_tail: usize,
}

struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.0.len() < n {
            return Err(Error::Truncated);
        }
        let (h, t) = self.0.split_at(n);
        self.0 = t;
        Ok(h)
    }
    fn text(&mut self, what: &'static str, ok: impl Fn(&str) -> bool) -> Result<String, Error> {
        let n = u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as usize;
        let s = std::str::from_utf8(self.take(n)?).map_err(|_| Error::BadText(what))?;
        if !ok(s) {
            return Err(Error::BadText(what));
        }
        Ok(s.to_string())
    }
}

/// One record at the start of `b`, with the sequence it must have; `None` if it is not a good record.
fn record(b: &[u8], seq: u64) -> Option<(Record, usize)> {
    if b.len() < 16 {
        return None;
    }
    let len = u32::from_le_bytes(b[0..4].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD || b.len() < RECORD_OVERHEAD + len {
        return None;
    }
    let end = 16 + len;
    let crc = u32::from_le_bytes(b[end..end + 4].try_into().unwrap());
    if crc32c(&b[..end]) != crc {
        return None;
    }
    let (kind, flags) = (b[4], b[5]);
    if b[6..8] != [0, 0] || u64::from_le_bytes(b[8..16].try_into().unwrap()) != seq {
        return None;
    }
    let p = &b[16..end];
    let body = match kind {
        1 | 2 if flags & !FLAG_OPEN == 0 => Body::Line {
            stream: if kind == 1 {
                Stream::Stdout
            } else {
                Stream::Stderr
            },
            open: flags == FLAG_OPEN,
            bytes: p.to_vec(),
        },
        3 if flags == 0 && len == 5 => {
            let v = i32::from_le_bytes(p[1..5].try_into().unwrap());
            Body::Exit(match (p[0], v) {
                (1, 0..=255) => Exit::Code(v as u8),
                (2, 1..=64) => Exit::Signal(v as u8),
                _ => return None,
            })
        }
        4 if flags == 0 && len == 8 => {
            let n = u64::from_le_bytes(p.try_into().unwrap());
            if n == 0 {
                return None;
            }
            Body::Dropped(n)
        }
        _ => return None,
    };
    Some((Record { seq, body }, end + 4))
}

/// Reads a whole file (wiki "Reading").
pub fn read(bytes: &[u8]) -> Result<Log, Error> {
    let mut c = Cur(bytes);
    if c.take(4)? != MAGIC {
        return Err(Error::BadMagic);
    }
    let format = u16::from_le_bytes(c.take(2)?.try_into().unwrap());
    if format != FORMAT {
        return Err(Error::UnsupportedFormat(format));
    }
    if c.take(2)? != [0, 0] {
        return Err(Error::ReservedNotZero);
    }
    let instance: InstanceId = c.take(16)?.try_into().unwrap();
    let start = u32::from_le_bytes(c.take(4)?.try_into().unwrap());
    let unit = c.text("unit", |s| name_ok(s, 1, 63))?;
    let release = c.text("release", release_ok)?;
    let node = c.text("node", node_ok)?;
    let header_len = bytes.len() - c.0.len();
    let crc = u32::from_le_bytes(c.take(4)?.try_into().unwrap());
    let header = Header {
        instance,
        start,
        unit,
        release,
        node,
    };
    header.validate()?;
    if crc32c(&bytes[..header_len]) != crc {
        return Err(Error::BadChecksum);
    }
    let mut rest = c.0;
    let mut records = Vec::new();
    while let Some((r, n)) = record(rest, records.len() as u64 + 1) {
        records.push(r);
        rest = &rest[n..];
    }
    Ok(Log {
        header,
        records,
        torn_tail: rest.len(),
    })
}

/// A file's bytes: the header, then each record. A reader reads them back to the same header and records with no torn
/// tail, provided the records are numbered 1, 2, 3 and so on.
pub fn encode(header: &Header, records: &[Record]) -> Result<Vec<u8>, Error> {
    let mut b = header.encode()?;
    for r in records {
        b.extend_from_slice(&r.encode());
    }
    Ok(b)
}

/// Reads the file at `path`.
pub fn read_file(path: &Path) -> io::Result<Result<Log, Error>> {
    Ok(read(&std::fs::read(path)?))
}

/// Cuts one stream's bytes into line payloads: complete lines (newline dropped), 64 KiB parts of longer lines with
/// `open` set, and at the end any unfinished line with `open` set.
#[derive(Default)]
pub struct Lines {
    pending: Vec<u8>,
}

impl Lines {
    /// Feeds bytes; returns the payloads they complete, each with its `open` flag.
    pub fn feed(&mut self, mut data: &[u8]) -> Vec<(Vec<u8>, bool)> {
        let mut out = Vec::new();
        while !data.is_empty() {
            let room = MAX_PAYLOAD - self.pending.len();
            match data.iter().take(room + 1).position(|&b| b == b'\n') {
                Some(i) => {
                    self.pending.extend_from_slice(&data[..i]);
                    out.push((std::mem::take(&mut self.pending), false));
                    data = &data[i + 1..];
                }
                None => {
                    let n = room.min(data.len());
                    self.pending.extend_from_slice(&data[..n]);
                    data = &data[n..];
                    if self.pending.len() == MAX_PAYLOAD && !data.is_empty() && data[0] != b'\n' {
                        out.push((std::mem::take(&mut self.pending), true));
                    }
                }
            }
        }
        out
    }

    /// The stream ended: an unfinished line, if any, with `open` set.
    pub fn finish(&mut self) -> Option<(Vec<u8>, bool)> {
        (!self.pending.is_empty()).then(|| (std::mem::take(&mut self.pending), true))
    }
}

/// Appends records to one run log file under its size cap. Init holds the only writer of its instance's file, behind a
/// lock its two stream readers share (decision 80).
pub struct Writer {
    file: File,
    size: u64,
    max: u64,
    seq: u64,
    dropped: u64,
}

impl Writer {
    /// Creates the file (never replacing one) and writes the header. The runner does this, then hands the open file
    /// to the instance's init stage, which appends the records (decision 80).
    pub fn create_file(path: &Path, header: &Header) -> io::Result<File> {
        let head = header
            .encode()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(&head)?;
        Ok(file)
    }

    /// Continues a file that holds only its header, positioned at its end: the first record gets sequence 1.
    pub fn after_header(file: File, max_bytes: u64) -> io::Result<Writer> {
        let size = file.metadata()?.len();
        Ok(Writer {
            file,
            size,
            max: max_bytes.max(MIN_MAX_BYTES),
            seq: 0,
            dropped: 0,
        })
    }

    /// Creates the file, writes the header and returns a writer for its records.
    pub fn create(path: &Path, header: &Header, max_bytes: u64) -> io::Result<Writer> {
        Writer::after_header(Writer::create_file(path, header)?, max_bytes)
    }

    fn append(&mut self, body: Body) -> io::Result<()> {
        self.seq += 1;
        let bytes = Record {
            seq: self.seq,
            body,
        }
        .encode();
        self.file.write_all(&bytes)?;
        self.size += bytes.len() as u64;
        Ok(())
    }

    /// Writes one line record, or counts it as dropped once the file is at its cap.
    pub fn line(&mut self, stream: Stream, bytes: Vec<u8>, open: bool) -> io::Result<()> {
        if self.dropped > 0 || self.size + (RECORD_OVERHEAD + bytes.len()) as u64 > self.max {
            self.dropped += 1;
            return Ok(());
        }
        self.append(Body::Line {
            stream,
            open,
            bytes,
        })
    }

    /// Ends the file: the `dropped` record if any line was dropped, the `exit` record, then `fsync`.
    pub fn finish(mut self, exit: Exit) -> io::Result<()> {
        if self.dropped > 0 {
            let n = self.dropped;
            self.append(Body::Dropped(n))?;
        }
        self.append(Body::Exit(exit))?;
        self.file.sync_all()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// The canonical text model of a log, for golden files: the header, one line per record (payloads in hex), and the
/// torn tail's length.
pub fn canonical(log: &Log) -> String {
    let h = &log.header;
    let hex = arch_artifact::signed::hex;
    let mut s = format!(
        "instance {}\nstart {}\nunit {}\nrelease {}\nnode {}\n",
        hex(&h.instance),
        h.start,
        h.unit,
        h.release,
        h.node
    );
    for r in &log.records {
        let line = match &r.body {
            Body::Line {
                stream,
                open,
                bytes,
            } => format!(
                "{} {}{} {}",
                r.seq,
                if *stream == Stream::Stdout {
                    "stdout"
                } else {
                    "stderr"
                },
                if *open { " open" } else { "" },
                if bytes.is_empty() {
                    "-".to_string()
                } else {
                    hex(bytes)
                }
            ),
            Body::Exit(Exit::Code(c)) => format!("{} exit code {c}", r.seq),
            Body::Exit(Exit::Signal(n)) => format!("{} exit signal {n}", r.seq),
            Body::Exit(Exit::None) => unreachable!("a read exit record has a code or a signal"),
            Body::Dropped(n) => format!("{} dropped {n}", r.seq),
        };
        s.push_str(&line);
        s.push('\n');
    }
    s.push_str(&format!("torn-tail {}\n", log.torn_tail));
    s
}
