//! The runtime trace, version 1: the record of one [`crate::SimRuntime`] run. The format is specified on the
//! `CrossDB-Runtime-Trace-Format` wiki page (`docs/wiki/CrossDB-Runtime-Trace-Format.md`); this module writes and
//! reads exactly that.
//!
//! A trace is a 64-byte header followed by 32-byte records, all little-endian, each structure ending in the
//! CRC32C of its other bytes. The last record is an end record.

use crossdb_prims::crc32c::crc32c;

pub const MAGIC: &[u8; 8] = b"CDBTRACE";
pub const VERSION: u32 = 1;
pub const HEADER_SIZE: usize = 64;
pub const RECORD_SIZE: usize = 32;
/// "No task" in a record's task field.
pub const NO_TASK: u32 = u32::MAX;

/// A record's kind (the wiki's "Record kinds" table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Spawn = 1,
    Poll = 2,
    Finish = 3,
    Drop = 4,
    TimerSet = 5,
    TimerFired = 6,
    IoSubmit = 7,
    IoComplete = 8,
    IoCancel = 9,
    Message = 10,
    End = 11,
}

impl Kind {
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            1 => Kind::Spawn,
            2 => Kind::Poll,
            3 => Kind::Finish,
            4 => Kind::Drop,
            5 => Kind::TimerSet,
            6 => Kind::TimerFired,
            7 => Kind::IoSubmit,
            8 => Kind::IoComplete,
            9 => Kind::IoCancel,
            10 => Kind::Message,
            11 => Kind::End,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Spawn => "spawn",
            Kind::Poll => "poll",
            Kind::Finish => "finish",
            Kind::Drop => "drop",
            Kind::TimerSet => "timer-set",
            Kind::TimerFired => "timer-fired",
            Kind::IoSubmit => "io-submit",
            Kind::IoComplete => "io-complete",
            Kind::IoCancel => "io-cancel",
            Kind::Message => "message",
            Kind::End => "end",
        }
    }
}

/// The drop record's `b`.
pub const DROP_ABORTED: u32 = 1;
pub const DROP_SHUTDOWN: u32 = 2;

/// The portable error codes of I/O completion records.
pub mod error_code {
    pub const NOT_FOUND: i32 = -1;
    pub const ALREADY_EXISTS: i32 = -2;
    pub const CONNECTION_REFUSED: i32 = -3;
    pub const CONNECTION_RESET: i32 = -4;
    pub const BROKEN_PIPE: i32 = -5;
    pub const INVALID_INPUT: i32 = -6;
    pub const ADDRESS_IN_USE: i32 = -7;
    pub const OTHER: i32 = -99;

    /// The code of an error kind.
    pub fn of(kind: std::io::ErrorKind) -> i32 {
        use std::io::ErrorKind as K;
        match kind {
            K::NotFound => NOT_FOUND,
            K::AlreadyExists => ALREADY_EXISTS,
            K::ConnectionRefused => CONNECTION_REFUSED,
            K::ConnectionReset => CONNECTION_RESET,
            K::BrokenPipe => BROKEN_PIPE,
            K::InvalidInput => INVALID_INPUT,
            K::AddrInUse => ADDRESS_IN_USE,
            _ => OTHER,
        }
    }
}

/// The header of a trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub seed: u64,
    pub cores: u32,
}

/// One record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub time: u64,
    pub kind: Kind,
    pub core: u16,
    pub task: u32,
    pub a: u64,
    pub b: u32,
}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_SIZE] {
        let mut h = [0u8; HEADER_SIZE];
        h[0..8].copy_from_slice(MAGIC);
        h[8..12].copy_from_slice(&VERSION.to_le_bytes());
        h[12..16].copy_from_slice(&(RECORD_SIZE as u32).to_le_bytes());
        h[16..24].copy_from_slice(&self.seed.to_le_bytes());
        h[24..28].copy_from_slice(&self.cores.to_le_bytes());
        let crc = crc32c(&h[..60]);
        h[60..64].copy_from_slice(&crc.to_le_bytes());
        h
    }
}

impl Record {
    pub fn encode(&self) -> [u8; RECORD_SIZE] {
        let mut r = [0u8; RECORD_SIZE];
        r[0..8].copy_from_slice(&self.time.to_le_bytes());
        r[8] = self.kind as u8;
        r[10..12].copy_from_slice(&self.core.to_le_bytes());
        r[12..16].copy_from_slice(&self.task.to_le_bytes());
        r[16..24].copy_from_slice(&self.a.to_le_bytes());
        r[24..28].copy_from_slice(&self.b.to_le_bytes());
        let crc = crc32c(&r[..28]);
        r[28..32].copy_from_slice(&crc.to_le_bytes());
        r
    }

    /// `b` read as a result code (the I/O complete record).
    pub fn result_code(&self) -> i32 {
        self.b as i32
    }
}

impl std::fmt::Display for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let task = if self.task == NO_TASK {
            "-".to_string()
        } else {
            self.task.to_string()
        };
        write!(
            f,
            "t={}ns core={} task={} {}",
            self.time,
            self.core,
            task,
            self.kind.name()
        )?;
        match self.kind {
            Kind::Spawn if self.a == u64::MAX => write!(f, " parent=-"),
            Kind::Spawn => write!(f, " parent={}", self.a),
            Kind::Poll => write!(f, " ready={} picked={}", self.a, self.b),
            Kind::Drop => write!(
                f,
                " reason={}",
                if self.b == DROP_ABORTED {
                    "aborted"
                } else {
                    "shutdown"
                }
            ),
            Kind::TimerSet | Kind::TimerFired => write!(f, " deadline={}ns", self.a),
            Kind::IoSubmit => write!(f, " op={} kind={}", self.a, self.b),
            Kind::IoComplete => write!(f, " op={} result={}", self.a, self.result_code()),
            Kind::IoCancel => write!(f, " op={}", self.a),
            Kind::Message => write!(f, " from_core={}", self.a),
            Kind::End => write!(f, " polls={} alive={}", self.a, self.b),
            Kind::Finish => Ok(()),
        }
    }
}

/// A trace being written, in memory.
#[derive(Debug, Clone)]
pub struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    pub fn new(header: Header) -> Writer {
        Writer {
            bytes: header.encode().to_vec(),
        }
    }

    pub fn push(&mut self, record: Record) {
        self.bytes.extend_from_slice(&record.encode());
    }

    pub fn records(&self) -> usize {
        (self.bytes.len() - HEADER_SIZE) / RECORD_SIZE
    }

    pub fn finish(self) -> Trace {
        Trace { bytes: self.bytes }
    }
}

/// A finished trace: its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    bytes: Vec<u8>,
}

impl Trace {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// The digest of the wiki page: the length, and the CRC32C of every byte except the structures' own checksum
    /// fields.
    pub fn digest(&self) -> Digest {
        digest(&self.bytes)
    }

    /// The decoded header and records. A trace made by [`Writer`] always decodes.
    pub fn decode(&self) -> Result<(Header, Vec<Record>), ReadError> {
        read(&self.bytes)
    }

    /// The text rendering of the wiki page ([`render_text`]).
    pub fn text(&self) -> Result<String, ReadError> {
        let (header, records) = self.decode()?;
        Ok(render_text(&header, &records))
    }
}

/// The text rendering of a version-1 trace (the wiki's "Text rendering"): the header line
/// `CDBTRACE text v1 seed=<seed> cores=<cores> records=<count>`, then one line per record as [`Record`]'s `Display`
/// writes it, each line ending in a single `\n` (LF). It is generated from the binary trace and holds the same
/// facts; the binary trace stays the stored form.
pub fn render_text(header: &Header, records: &[Record]) -> String {
    let mut out = format!(
        "CDBTRACE text v{VERSION} seed={} cores={} records={}\n",
        header.seed,
        header.cores,
        records.len()
    );
    for r in records {
        out.push_str(&r.to_string());
        out.push('\n');
    }
    out
}

/// The digest of a text rendering: its length in bytes and the CRC32C of all its bytes (it holds no checksum
/// fields), printed as `text v1 len=<bytes> crc32c=<8 lowercase hex digits>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextDigest {
    pub len: u64,
    pub crc32c: u32,
}

pub fn text_digest(bytes: &[u8]) -> TextDigest {
    TextDigest {
        len: bytes.len() as u64,
        crc32c: crc32c(bytes),
    }
}

impl std::fmt::Display for TextDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "text v{VERSION} len={} crc32c={:08x}",
            self.len, self.crc32c
        )
    }
}

/// The length of a trace and the CRC32C of its bytes without the checksum fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Digest {
    pub len: u64,
    pub crc32c: u32,
}

impl std::fmt::Display for Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "trace v{VERSION} len={} crc32c={:08x}",
            self.len, self.crc32c
        )
    }
}

/// The digest of `bytes`, laid out as a trace: the CRC32C runs over bytes 0..60 of the header and 0..28 of every
/// record, leaving out each structure's own checksum. A CRC over a block followed by that block's own CRC ends in
/// the same register value whatever the block held, so a CRC32C of the whole file would depend only on its length
/// (`a_whole_file_crc_would_only_see_the_length` shows it). Bytes past the last whole record are included as they
/// are.
pub fn digest(bytes: &[u8]) -> Digest {
    let mut crc = 0;
    let header = bytes.len().min(HEADER_SIZE);
    crc = crossdb_prims::crc32c::append(crc, &bytes[..header.min(60)]);
    let mut at = HEADER_SIZE;
    while at + RECORD_SIZE <= bytes.len() {
        crc = crossdb_prims::crc32c::append(crc, &bytes[at..at + 28]);
        at += RECORD_SIZE;
    }
    if at < bytes.len() {
        crc = crossdb_prims::crc32c::append(crc, &bytes[at..]);
    }
    Digest {
        len: bytes.len() as u64,
        crc32c: crc,
    }
}

/// Why a trace could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// Shorter than a header and one record, or not a whole number of records.
    BadLength(usize),
    BadHeader(&'static str),
    BadRecord {
        index: usize,
        reason: &'static str,
    },
    /// No end record, or one that is not last.
    BadEnd,
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::BadLength(n) => write!(f, "a trace cannot be {n} bytes long"),
            ReadError::BadHeader(why) => write!(f, "bad trace header: {why}"),
            ReadError::BadRecord { index, reason } => {
                write!(f, "bad trace record {index}: {reason}")
            }
            ReadError::BadEnd => f.write_str("the trace does not end with exactly one end record"),
        }
    }
}

impl std::error::Error for ReadError {}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

/// Reads a version-1 trace (the wiki's "Reading a trace").
pub fn read(bytes: &[u8]) -> Result<(Header, Vec<Record>), ReadError> {
    if bytes.len() < HEADER_SIZE + RECORD_SIZE
        || !(bytes.len() - HEADER_SIZE).is_multiple_of(RECORD_SIZE)
    {
        return Err(ReadError::BadLength(bytes.len()));
    }
    let h = &bytes[..HEADER_SIZE];
    if &h[0..8] != MAGIC {
        return Err(ReadError::BadHeader("magic"));
    }
    if u32_at(h, 60) != crc32c(&h[..60]) {
        return Err(ReadError::BadHeader("checksum"));
    }
    if u32_at(h, 8) != VERSION {
        return Err(ReadError::BadHeader("version"));
    }
    if u32_at(h, 12) != RECORD_SIZE as u32 {
        return Err(ReadError::BadHeader("record size"));
    }
    if h[28..60].iter().any(|&b| b != 0) {
        return Err(ReadError::BadHeader("reserved bytes"));
    }
    let header = Header {
        seed: u64_at(h, 16),
        cores: u32_at(h, 24),
    };
    let count = (bytes.len() - HEADER_SIZE) / RECORD_SIZE;
    let mut records = Vec::with_capacity(count);
    for index in 0..count {
        let r = &bytes[HEADER_SIZE + index * RECORD_SIZE..][..RECORD_SIZE];
        let bad = |reason| ReadError::BadRecord { index, reason };
        if u32_at(r, 28) != crc32c(&r[..28]) {
            return Err(bad("checksum"));
        }
        if r[9] != 0 {
            return Err(bad("reserved byte"));
        }
        let kind = Kind::from_u8(r[8]).ok_or(bad("unknown kind"))?;
        records.push(Record {
            time: u64_at(r, 0),
            kind,
            core: u16::from_le_bytes([r[10], r[11]]),
            task: u32_at(r, 12),
            a: u64_at(r, 16),
            b: u32_at(r, 24),
        });
    }
    let ends = records.iter().filter(|r| r.kind == Kind::End).count();
    if ends != 1 || records.last().map(|r| r.kind) != Some(Kind::End) {
        return Err(ReadError::BadEnd);
    }
    Ok((header, records))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Trace {
        let mut w = Writer::new(Header { seed: 7, cores: 2 });
        w.push(Record {
            time: 0,
            kind: Kind::Spawn,
            core: 0,
            task: 0,
            a: u64::MAX,
            b: 0,
        });
        w.push(Record {
            time: 5,
            kind: Kind::IoComplete,
            core: 1,
            task: 0,
            a: 3,
            b: error_code::BROKEN_PIPE as u32,
        });
        w.push(Record {
            time: 9,
            kind: Kind::End,
            core: 0,
            task: NO_TASK,
            a: 1,
            b: 0,
        });
        assert_eq!(w.records(), 3);
        w.finish()
    }

    #[test]
    fn traces_round_trip() {
        let t = sample();
        assert_eq!(t.bytes().len(), HEADER_SIZE + 3 * RECORD_SIZE);
        let (h, r) = t.decode().unwrap();
        assert_eq!(h, Header { seed: 7, cores: 2 });
        assert_eq!(r[1].result_code(), -5);
        assert_eq!(
            r[1].to_string(),
            "t=5ns core=1 task=0 io-complete op=3 result=-5"
        );
        assert_eq!(r[0].to_string(), "t=0ns core=0 task=0 spawn parent=-");
        assert_eq!(r[2].to_string(), "t=9ns core=0 task=- end polls=1 alive=0");
        let d = t.digest();
        assert_eq!(d.len, 160);
        assert!(d.to_string().starts_with("trace v1 len=160 crc32c="));
        assert_eq!(t.clone().into_bytes(), t.bytes());
    }

    #[test]
    fn damage_is_reported_by_place() {
        let good = sample().into_bytes();
        assert_eq!(read(&good[..100]), Err(ReadError::BadLength(100)));
        let mut b = good.clone();
        b[0] = b'X';
        assert_eq!(read(&b), Err(ReadError::BadHeader("magic")));
        let mut b = good.clone();
        b[20] ^= 1;
        assert_eq!(read(&b), Err(ReadError::BadHeader("checksum")));
        let mut b = good.clone();
        b[HEADER_SIZE + RECORD_SIZE + 3] ^= 1;
        assert_eq!(
            read(&b),
            Err(ReadError::BadRecord {
                index: 1,
                reason: "checksum"
            })
        );
        // A trace cut before its end record.
        let mut cut = good[..HEADER_SIZE + 2 * RECORD_SIZE].to_vec();
        assert_eq!(read(&cut), Err(ReadError::BadEnd));
        // Re-sign a record with an unknown kind.
        let r = &mut cut[HEADER_SIZE..HEADER_SIZE + RECORD_SIZE];
        r[8] = 99;
        let crc = crc32c(&r[..28]);
        r[28..32].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(
            read(&cut),
            Err(ReadError::BadRecord {
                index: 0,
                reason: "unknown kind"
            })
        );
        assert!(ReadError::BadEnd.to_string().contains("end record"));
        for v in 1..=11 {
            assert_eq!(Kind::from_u8(v).unwrap() as u8, v);
        }
        assert!(Kind::from_u8(0).is_none());
        assert_eq!(
            error_code::of(std::io::ErrorKind::TimedOut),
            error_code::OTHER
        );
        assert_eq!(error_code::of(std::io::ErrorKind::AddrInUse), -7);
    }

    #[test]
    fn a_whole_file_crc_would_only_see_the_length() {
        let make = |seed: u64, time: u64| {
            let mut w = Writer::new(Header { seed, cores: 1 });
            w.push(Record {
                time,
                kind: Kind::End,
                core: 0,
                task: NO_TASK,
                a: 0,
                b: 0,
            });
            w.finish()
        };
        let (a, b) = (make(1, 10), make(2, 99));
        assert_ne!(a.bytes(), b.bytes());
        // Two different traces of one length: the same CRC32C over all their bytes ...
        assert_eq!(crc32c(a.bytes()), crc32c(b.bytes()));
        // ... but different digests, which leave the checksum fields out.
        assert_ne!(a.digest(), b.digest());
        assert_eq!(a.digest().len, b.digest().len);
    }

    #[test]
    fn the_text_rendering_has_a_header_line_and_one_line_per_record() {
        let mut w = Writer::new(Header { seed: 7, cores: 2 });
        w.push(Record {
            time: 5,
            kind: Kind::Spawn,
            core: 1,
            task: 0,
            a: u64::MAX,
            b: 0,
        });
        w.push(Record {
            time: 9,
            kind: Kind::End,
            core: 0,
            task: NO_TASK,
            a: 0,
            b: 0,
        });
        let text = w.finish().text().unwrap();
        let lines: Vec<&str> = text.split_terminator('\n').collect();
        assert_eq!(lines[0], "CDBTRACE text v1 seed=7 cores=2 records=2");
        assert_eq!(lines[1], "t=5ns core=1 task=0 spawn parent=-");
        assert_eq!(lines.len(), 3);
        assert!(text.ends_with('\n') && !text.contains('\r'));
        let d = text_digest(text.as_bytes());
        assert_eq!(d.len, text.len() as u64);
        assert!(d.to_string().starts_with("text v1 len="));
    }

    #[test]
    fn version_two_headers_are_refused() {
        let mut b = sample().into_bytes();
        b[8] = 2;
        let crc = crc32c(&b[..60]);
        b[60..64].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(read(&b), Err(ReadError::BadHeader("version")));
        b[8] = 1;
        b[40] = 1;
        let crc = crc32c(&b[..60]);
        b[60..64].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(read(&b), Err(ReadError::BadHeader("reserved bytes")));
    }
}
