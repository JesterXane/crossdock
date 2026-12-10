//! The quarantine log (`quarantine-log/1`, wiki CrossDB-Quarantine-Log-Format; DB 11 design decisions 2 and 12).
//!
//! An append-only file of quarantine and release records after DB 10's file prefix. Each record is flushed before
//! [`QuarantineLog::quarantine`] or [`QuarantineLog::release`] returns. On open, the first invalid record ends the
//! log: the tail from it is cut, flushed and reported.

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use crossdb_diag::error::Field;
use crossdb_diag::telemetry::Severity;
use crossdb_diag::{Code, Error, Telemetry};
use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FILE_PREFIX_LEN, FilePrefix};

/// The file name in the database directory.
pub const FILE_NAME: &str = "quarantine.cdbq";
/// The file prefix's magic.
pub const MAGIC: &[u8; 8] = b"CDBQUAR_";
/// The fixed part of a record, before its strings.
pub const RECORD_FIXED: usize = 48;
/// The largest record.
pub const MAX_RECORD: usize = 65_536;
const CHECKSUM_AT: usize = 8;

/// What a record does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Quarantine = 1,
    Release = 2,
}

/// One record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub time_unix_nano: u64,
    /// The data file, relative to the database directory.
    pub file: String,
    /// The unit's number in its file (a page number).
    pub unit: u64,
    /// The error code's name. Kept as text so a code added by a newer engine still reads.
    pub code: String,
    pub reason: String,
}

/// The bytes of one record.
pub fn encode(e: &Entry) -> Result<Vec<u8>, Error> {
    let (file, code, reason) = (e.file.as_bytes(), e.code.as_bytes(), e.reason.as_bytes());
    let len = crate::pad8(RECORD_FIXED + file.len() + code.len() + reason.len());
    if len > MAX_RECORD || file.len() > usize::from(u16::MAX) || code.len() > usize::from(u16::MAX)
    {
        return Err(Error::new(
            Code::FormatFieldInvalid,
            format!("a quarantine record of {len} bytes is over the {MAX_RECORD}-byte limit"),
        ));
    }
    let mut r = vec![0u8; len];
    r[0..4].copy_from_slice(&(len as u32).to_le_bytes());
    r[4..6].copy_from_slice(&(e.kind as u16).to_le_bytes());
    r[16..24].copy_from_slice(&e.time_unix_nano.to_le_bytes());
    r[24..32].copy_from_slice(&e.unit.to_le_bytes());
    r[32..34].copy_from_slice(&(file.len() as u16).to_le_bytes());
    r[34..36].copy_from_slice(&(code.len() as u16).to_le_bytes());
    r[36..40].copy_from_slice(&(reason.len() as u32).to_le_bytes());
    let mut at = RECORD_FIXED;
    for s in [file, code, reason] {
        r[at..at + s.len()].copy_from_slice(s);
        at += s.len();
    }
    Checksum::Crc32c.seal(&mut r, CHECKSUM_AT);
    Ok(r)
}

fn u16_at(b: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([b[at], b[at + 1]]))
}

fn u32_at(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(w)
}

/// The record at the start of `b`, and its length; `None` if it is not a valid record.
pub fn decode_one(b: &[u8]) -> Option<(Entry, usize)> {
    if b.len() < RECORD_FIXED {
        return None;
    }
    let len = u32_at(b, 0);
    if !(RECORD_FIXED..=MAX_RECORD).contains(&len) || !len.is_multiple_of(8) || len > b.len() {
        return None;
    }
    let r = &b[..len];
    Checksum::Crc32c.verify(r, CHECKSUM_AT, 0).ok()?;
    let kind = match u16_at(r, 4) {
        1 => Kind::Quarantine,
        2 => Kind::Release,
        _ => return None,
    };
    if r[6..8] != [0, 0] || r[40..48] != [0; 8] {
        return None;
    }
    let (fl, cl, rl) = (u16_at(r, 32), u16_at(r, 34), u32_at(r, 36));
    let end = RECORD_FIXED
        .checked_add(fl)?
        .checked_add(cl)?
        .checked_add(rl)?;
    if crate::pad8(end) != len || r[end..].iter().any(|&x| x != 0) {
        return None;
    }
    let text = |from: usize, n: usize| String::from_utf8(r[from..from + n].to_vec()).ok();
    Some((
        Entry {
            kind,
            time_unix_nano: u64_at(r, 16),
            unit: u64_at(r, 24),
            file: text(RECORD_FIXED, fl)?,
            code: text(RECORD_FIXED + fl, cl)?,
            reason: text(RECORD_FIXED + fl + cl, rl)?,
        },
        len,
    ))
}

/// What reading a whole log found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    pub prefix: FilePrefix,
    pub entries: Vec<Entry>,
    /// Where the valid records end.
    pub valid_len: u64,
    /// Bytes after the last valid record.
    pub tail: u64,
}

/// Reads a whole log's bytes. A bad prefix is an error; the first invalid record ends the records.
pub fn read(path: &Path, bytes: &[u8]) -> Result<Contents, Error> {
    let prefix = crate::read_prefix(path, bytes, MAGIC, FILE_PREFIX_LEN as u16)?;
    let mut at = FILE_PREFIX_LEN;
    let mut entries = Vec::new();
    while let Some((e, n)) = decode_one(&bytes[at..]) {
        entries.push(e);
        at += n;
    }
    Ok(Contents {
        prefix,
        entries,
        valid_len: at as u64,
        tail: (bytes.len() - at) as u64,
    })
}

/// The file prefix of a new log.
pub fn new_header() -> Vec<u8> {
    let mut h = vec![0u8; FILE_PREFIX_LEN];
    FilePrefix {
        magic: *MAGIC,
        version: 1,
        header_len: FILE_PREFIX_LEN as u16,
        write_epoch: CURRENT_EPOCH,
    }
    .write(&mut h, Checksum::Crc32c);
    h
}

/// An open quarantine log.
pub struct QuarantineLog {
    path: PathBuf,
    file: File,
    entries: Vec<Entry>,
    cut: u64,
}

fn io(path: &Path, what: &str, e: std::io::Error) -> Error {
    let code = crossdb_diag::error::io_code(&e);
    Error::new(code, format!("{what} {}: {e}", path.display()))
        .with_field("file", path.display().to_string())
        .with_source(e)
}

impl QuarantineLog {
    /// Opens the log in `dir`, creating it if it does not exist. A torn or damaged tail is cut, flushed and, with
    /// `telemetry`, reported as a `quarantine.log_cut` event.
    pub fn open(dir: &Path, telemetry: Option<&Telemetry>) -> Result<QuarantineLog, Error> {
        let path = dir.join(FILE_NAME);
        if !path.exists() {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| io(&path, "creating", e))?;
            crate::append_durable(&mut f, &new_header()).map_err(|e| io(&path, "writing", e))?;
            crossdb_sys::sync_dir(dir).map_err(|e| io(dir, "flushing the directory of", e))?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| io(&path, "opening", e))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| io(&path, "reading", e))?;
        let c = read(&path, &bytes)?;
        if c.tail > 0 {
            file.set_len(c.valid_len)
                .map_err(|e| io(&path, "cutting", e))?;
            file.sync_data().map_err(|e| io(&path, "flushing", e))?;
            if let Some(t) = telemetry {
                t.event(
                    Severity::Warn,
                    "quarantine.log_cut",
                    vec![
                        Field::new("file", path.display().to_string()),
                        Field::new("at", c.valid_len),
                        Field::new("bytes", c.tail),
                    ],
                    None,
                );
            }
        }
        Ok(QuarantineLog {
            path,
            file,
            entries: c.entries,
            cut: c.tail,
        })
    }

    fn append(&mut self, e: Entry) -> Result<(), Error> {
        let bytes = encode(&e)?;
        crate::append_durable(&mut self.file, &bytes)
            .map_err(|err| io(&self.path, "appending to", err))?;
        self.entries.push(e);
        Ok(())
    }

    /// Records that `unit` of `file` is quarantined for `code`. Returns once the record is durable.
    pub fn quarantine(
        &mut self,
        file: &str,
        unit: u64,
        code: Code,
        reason: &str,
        time_unix_nano: u64,
    ) -> Result<(), Error> {
        self.append(Entry {
            kind: Kind::Quarantine,
            time_unix_nano,
            file: file.to_string(),
            unit,
            code: code.name().to_string(),
            reason: reason.to_string(),
        })
    }

    /// Records that `unit` of `file` is released. Returns once the record is durable; an error if it is not
    /// quarantined.
    pub fn release(
        &mut self,
        file: &str,
        unit: u64,
        reason: &str,
        time_unix_nano: u64,
    ) -> Result<(), Error> {
        let Some(code) = self
            .last(file, unit)
            .filter(|e| e.kind == Kind::Quarantine)
            .map(|e| e.code.clone())
        else {
            return Err(Error::new(
                Code::UnitNotQuarantined,
                format!("{file} unit {unit} is not quarantined"),
            )
            .with_field("file", file)
            .with_field("unit", unit));
        };
        self.append(Entry {
            kind: Kind::Release,
            time_unix_nano,
            file: file.to_string(),
            unit,
            code,
            reason: reason.to_string(),
        })
    }

    fn last(&self, file: &str, unit: u64) -> Option<&Entry> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.file == file && e.unit == unit)
    }

    /// Whether `unit` of `file` is quarantined now.
    pub fn is_quarantined(&self, file: &str, unit: u64) -> bool {
        self.last(file, unit)
            .is_some_and(|e| e.kind == Kind::Quarantine)
    }

    /// The units quarantined now, each with the record that quarantined it, in the order they were quarantined.
    pub fn quarantined(&self) -> Vec<&Entry> {
        quarantined(&self.entries)
    }

    /// Every record, in order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Bytes cut from the end when the log was opened.
    pub fn cut(&self) -> u64 {
        self.cut
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The units `entries` leave quarantined, each with the record that quarantined it, in the order they were
/// quarantined.
pub fn quarantined(entries: &[Entry]) -> Vec<&Entry> {
    let mut out: Vec<&Entry> = Vec::new();
    for e in entries {
        out.retain(|x| !(x.file == e.file && x.unit == e.unit));
        if e.kind == Kind::Quarantine {
            out.push(e);
        }
    }
    out
}

/// The units quarantined in database directory `dir`, read without writing: a torn tail is ignored, not cut, so
/// this is safe while an engine has the directory open. A directory with no log has none.
pub fn list(dir: &Path) -> Result<Vec<Entry>, Error> {
    let path = dir.join(FILE_NAME);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io(&path, "reading", e)),
    };
    let c = read(&path, &bytes)?;
    Ok(quarantined(&c.entries).into_iter().cloned().collect())
}

/// Releases a unit from outside the engine (the `crossdb-diag quarantine release` command; user decision, 2026-12-09):
/// it first opens the directory with [`crossdb_io::Storage::open`], which takes DB 17a's data-directory lock, so a
/// release never races an engine that has the directory open. While one does, this fails with `DirectoryInUse`
/// naming the holder; a running engine releases through its own API instead (DB 13's `PageStore::release`).
pub fn release_offline(
    dir: &Path,
    file: &str,
    unit: u64,
    reason: &str,
    time_unix_nano: u64,
) -> Result<(), Error> {
    use crossdb_io::{Mode, Storage, StorageOptions};
    let _storage = Storage::open(
        dir,
        StorageOptions::new(Mode::Embedded),
        std::sync::Arc::new(crossdb_sys::events::NoopSink),
    )
    .map_err(Error::from_diagnostic)?;
    let mut log = QuarantineLog::open(dir, None)?;
    log.release(file, unit, reason, time_unix_nano)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: Kind, unit: u64, reason: &str) -> Entry {
        Entry {
            kind,
            time_unix_nano: 1_700_000_000_000_000_000 + unit,
            file: "data/orders.cdb".into(),
            unit,
            code: "PageChecksumMismatch".into(),
            reason: reason.into(),
        }
    }

    #[test]
    fn records_round_trip_and_are_padded_to_8() {
        let e = entry(Kind::Quarantine, 7, "checksum 0x1 != 0x2");
        let b = encode(&e).unwrap();
        assert_eq!(b.len() % 8, 0);
        assert_eq!(b.len(), crate::pad8(48 + 15 + 20 + 19));
        assert_eq!(decode_one(&b), Some((e, b.len())));
    }

    #[test]
    fn every_single_bit_flip_is_rejected() {
        let b = encode(&entry(Kind::Release, 9, "rebuilt")).unwrap();
        for i in 0..b.len() * 8 {
            let mut c = b.clone();
            c[i / 8] ^= 1 << (i % 8);
            assert_eq!(decode_one(&c), None, "bit {i}");
        }
    }

    #[test]
    fn a_record_over_the_limit_is_refused() {
        let e = entry(Kind::Quarantine, 1, &"x".repeat(MAX_RECORD));
        assert_eq!(encode(&e).unwrap_err().code(), Code::FormatFieldInvalid);
    }

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("crossdb-quarantine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn quarantine_release_and_reopen() {
        let dir = tmp("cycle");
        let mut log = QuarantineLog::open(&dir, None).unwrap();
        log.quarantine("data/orders.cdb", 7, Code::PageChecksumMismatch, "bad", 1)
            .unwrap();
        log.quarantine("data/orders.cdb", 9, Code::PageChecksumMismatch, "bad", 2)
            .unwrap();
        log.release("data/orders.cdb", 7, "rebuilt from replica", 3)
            .unwrap();
        assert!(log.release("data/orders.cdb", 7, "again", 4).is_err());
        drop(log);
        let log = QuarantineLog::open(&dir, None).unwrap();
        assert!(!log.is_quarantined("data/orders.cdb", 7));
        assert!(log.is_quarantined("data/orders.cdb", 9));
        assert_eq!(log.quarantined().len(), 1);
        assert_eq!(log.entries().len(), 3);
        assert_eq!(log.cut(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_torn_tail_is_cut_reported_and_appends_continue() {
        let dir = tmp("torn");
        let mut log = QuarantineLog::open(&dir, None).unwrap();
        log.quarantine("f", 1, Code::PageChecksumMismatch, "bad", 1)
            .unwrap();
        drop(log);
        let path = dir.join(FILE_NAME);
        let good = std::fs::metadata(&path).unwrap().len();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(&encode(&entry(Kind::Quarantine, 2, "torn")).unwrap()[..20]);
        std::fs::write(&path, &bytes).unwrap();

        let t = crossdb_diag::Telemetry::new(crossdb_diag::telemetry::Config::default());
        let rec = std::sync::Arc::new(crossdb_diag::telemetry::RecordingExporter::new());
        t.add_exporter(rec.clone());
        let mut log = QuarantineLog::open(&dir, Some(&t)).unwrap();
        assert_eq!(log.cut(), 20);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), good);
        t.flush();
        assert_eq!(rec.logs()[0].event_name, "quarantine.log_cut");
        log.quarantine("f", 3, Code::PageChecksumMismatch, "bad", 2)
            .unwrap();
        drop(log);
        assert_eq!(QuarantineLog::open(&dir, None).unwrap().entries().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bad_prefix_is_an_error_with_its_code() {
        let dir = tmp("prefix");
        std::fs::write(dir.join(FILE_NAME), b"CDBNOPE_xxxxxxxxxxxxxxxxxxxxxxxx").unwrap();
        assert_eq!(
            QuarantineLog::open(&dir, None).err().map(|e| e.code()),
            Some(Code::FileBadMagic)
        );
        let mut h = new_header();
        h[8] ^= 1;
        std::fs::write(dir.join(FILE_NAME), &h).unwrap();
        assert_eq!(
            QuarantineLog::open(&dir, None).err().map(|e| e.code()),
            Some(Code::FormatChecksumMismatch)
        );
        std::fs::write(dir.join(FILE_NAME), &h[..10]).unwrap();
        assert_eq!(
            QuarantineLog::open(&dir, None).err().map(|e| e.code()),
            Some(Code::FileTruncated)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
