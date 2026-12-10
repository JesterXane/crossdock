//! The OTLP file exporter and reader (`otlp-file/1`, wiki CrossDB-OTLP-File-Format; DB 11 design decision 7).
//!
//! Each hub flush becomes up to three checksummed records (logs, traces, metrics), each holding the unchanged OTLP
//! export request, appended to `otlp-<sequence>.cdbotlp` and flushed to storage before the export returns. Files
//! rotate by size and count.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crossdb_diag::otlp::{Origin, encode_logs, encode_metrics, encode_spans};
use crossdb_diag::telemetry::{Batch, Exporter};
use crossdb_diag::{Code, Error};
use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FilePrefix};

/// The file prefix's magic.
pub const MAGIC: &[u8; 8] = b"CDBOTLP_";
/// The header length: the file prefix and 32 bytes.
pub const HEADER_LEN: usize = 64;
/// A record's fixed part, before the payload.
pub const RECORD_FIXED: usize = 16;
/// The largest payload.
pub const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
const CHECKSUM_AT: usize = 8;
const EXTENSION: &str = "cdbotlp";

/// Which export request a record holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Logs = 1,
    Traces = 2,
    Metrics = 3,
}

impl Signal {
    pub fn from_u8(v: u8) -> Option<Signal> {
        match v {
            1 => Some(Signal::Logs),
            2 => Some(Signal::Traces),
            3 => Some(Signal::Metrics),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Signal::Logs => "logs",
            Signal::Traces => "traces",
            Signal::Metrics => "metrics",
        }
    }
}

/// The header's own fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub created_unix_nano: u64,
    pub sequence: u64,
}

/// The 64 header bytes of a new file.
pub fn encode_header(h: Header) -> Vec<u8> {
    let mut b = vec![0u8; HEADER_LEN];
    b[32..40].copy_from_slice(&h.created_unix_nano.to_le_bytes());
    b[40..48].copy_from_slice(&h.sequence.to_le_bytes());
    FilePrefix {
        magic: *MAGIC,
        version: 1,
        header_len: HEADER_LEN as u16,
        write_epoch: CURRENT_EPOCH,
    }
    .write(&mut b, Checksum::Crc32c);
    b
}

/// The bytes of one record. `payload` is 1 to [`MAX_PAYLOAD`] bytes.
pub fn encode_record(signal: Signal, payload: &[u8]) -> Result<Vec<u8>, Error> {
    if payload.is_empty() || payload.len() > MAX_PAYLOAD {
        return Err(Error::new(
            Code::FormatFieldInvalid,
            format!(
                "an OTLP file record holds 1 to {MAX_PAYLOAD} bytes, not {}",
                payload.len()
            ),
        ));
    }
    let mut r = vec![0u8; crate::pad8(RECORD_FIXED + payload.len())];
    r[0..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    r[4] = signal as u8;
    r[RECORD_FIXED..RECORD_FIXED + payload.len()].copy_from_slice(payload);
    Checksum::Crc32c.seal(&mut r, CHECKSUM_AT);
    Ok(r)
}

/// The record at the start of `b`: its signal, payload and length; `None` if it is not a valid record.
pub fn decode_record(b: &[u8]) -> Option<(Signal, &[u8], usize)> {
    if b.len() < RECORD_FIXED {
        return None;
    }
    let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
    if n == 0 || n > MAX_PAYLOAD {
        return None;
    }
    let len = crate::pad8(RECORD_FIXED + n);
    if len > b.len() {
        return None;
    }
    let r = &b[..len];
    Checksum::Crc32c.verify(r, CHECKSUM_AT, 0).ok()?;
    let signal = Signal::from_u8(r[4])?;
    if r[5..8] != [0, 0, 0] || r[RECORD_FIXED + n..].iter().any(|&x| x != 0) {
        return None;
    }
    Some((signal, &r[RECORD_FIXED..RECORD_FIXED + n], len))
}

/// What reading one file found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    pub header: Header,
    pub records: Vec<(Signal, Vec<u8>)>,
    /// Bytes after the last valid record.
    pub tail: u64,
}

/// Reads one file's bytes. A bad header is an error; the first invalid record ends the records.
pub fn read(path: &Path, bytes: &[u8]) -> Result<Contents, Error> {
    crate::read_prefix(path, bytes, MAGIC, HEADER_LEN as u16)?;
    let u64_at = |at: usize| {
        let mut w = [0u8; 8];
        w.copy_from_slice(&bytes[at..at + 8]);
        u64::from_le_bytes(w)
    };
    if bytes[48..64].iter().any(|&x| x != 0) {
        return Err(Error::new(
            Code::FormatFieldInvalid,
            format!("{}: header bytes 48..64 are not zero", path.display()),
        ));
    }
    let header = Header {
        created_unix_nano: u64_at(32),
        sequence: u64_at(40),
    };
    let mut at = HEADER_LEN;
    let mut records = Vec::new();
    while let Some((s, p, n)) = decode_record(&bytes[at..]) {
        records.push((s, p.to_vec()));
        at += n;
    }
    Ok(Contents {
        header,
        records,
        tail: (bytes.len() - at) as u64,
    })
}

/// The file name of sequence `seq`.
pub fn file_name(seq: u64) -> String {
    format!("otlp-{seq:020}.{EXTENSION}")
}

/// The OTLP files in `dir`, by sequence.
pub fn list(dir: &Path) -> std::io::Result<Vec<(u64, PathBuf)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let path = e?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let seq = name
            .strip_prefix("otlp-")
            .and_then(|r| r.strip_suffix(".cdbotlp"))
            .filter(|d| d.len() == 20 && d.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|d| d.parse::<u64>().ok());
        if let Some(seq) = seq {
            out.push((seq, path));
        }
    }
    out.sort();
    Ok(out)
}

/// The exporter's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rotation {
    pub max_file_bytes: u64,
    pub max_files: usize,
}

impl Default for Rotation {
    fn default() -> Rotation {
        Rotation {
            max_file_bytes: 64 * 1024 * 1024,
            max_files: 8,
        }
    }
}

struct Current {
    file: File,
    seq: u64,
    len: u64,
}

/// Writes every hub flush to OTLP files in one directory.
pub struct OtlpFileExporter {
    dir: PathBuf,
    origin: Origin,
    rotation: Rotation,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
    state: Mutex<(u64, Option<Current>)>,
}

fn failed(what: &str, path: &Path, e: std::io::Error) -> Error {
    Error::new(
        Code::TelemetryExportFailed,
        format!("{what} {}: {e}", path.display()),
    )
    .with_field("file", path.display().to_string())
    .with_source(e)
}

impl OtlpFileExporter {
    /// An exporter into `dir` (created if missing). It never appends to a file it finds there: its first file is
    /// the next sequence after the highest one present. `clock` gives each new file's creation time.
    pub fn new(
        dir: &Path,
        origin: Origin,
        rotation: Rotation,
        clock: impl Fn() -> u64 + Send + Sync + 'static,
    ) -> Result<OtlpFileExporter, Error> {
        std::fs::create_dir_all(dir).map_err(|e| failed("creating", dir, e))?;
        let last = list(dir)
            .map_err(|e| failed("listing", dir, e))?
            .last()
            .map_or(0, |(s, _)| *s);
        Ok(OtlpFileExporter {
            dir: dir.to_path_buf(),
            origin,
            rotation: Rotation {
                max_files: rotation.max_files.max(1),
                ..rotation
            },
            clock: Box::new(clock),
            state: Mutex::new((last, None)),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn start_file(&self, last_seq: &mut u64) -> Result<Current, Error> {
        let seq = *last_seq + 1;
        let path = self.dir.join(file_name(seq));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| failed("creating", &path, e))?;
        let header = encode_header(Header {
            created_unix_nano: (self.clock)(),
            sequence: seq,
        });
        crate::append_durable(&mut file, &header).map_err(|e| failed("writing", &path, e))?;
        *last_seq = seq;
        // Keep at most max_files, the new one included.
        let files = list(&self.dir).map_err(|e| failed("listing", &self.dir, e))?;
        let excess = files.len().saturating_sub(self.rotation.max_files);
        for (_, old) in files.iter().take(excess) {
            std::fs::remove_file(old).map_err(|e| failed("deleting", old, e))?;
        }
        crossdb_sys::sync_dir(&self.dir)
            .map_err(|e| failed("flushing the directory", &self.dir, e))?;
        Ok(Current {
            file,
            seq,
            len: HEADER_LEN as u64,
        })
    }

    /// Appends records, rotating as needed, then flushes the file they ended in.
    fn write(&self, records: &[Vec<u8>]) -> Result<(), Error> {
        use std::io::Write;
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (last_seq, current) = &mut *guard;
        for r in records {
            let full = current.as_ref().is_none_or(|c| {
                c.len > HEADER_LEN as u64 && c.len + r.len() as u64 > self.rotation.max_file_bytes
            });
            if full {
                if let Some(c) = current.take() {
                    c.file
                        .sync_data()
                        .map_err(|e| failed("flushing", &self.dir.join(file_name(c.seq)), e))?;
                }
                *current = Some(self.start_file(last_seq)?);
            }
            let c = current
                .as_mut()
                .ok_or_else(|| Error::new(Code::InternalError, "no current OTLP file"))?;
            let path = self.dir.join(file_name(c.seq));
            c.file
                .write_all(r)
                .map_err(|e| failed("appending to", &path, e))?;
            c.len += r.len() as u64;
        }
        if let Some(c) = current.as_ref() {
            c.file
                .sync_data()
                .map_err(|e| failed("flushing", &self.dir.join(file_name(c.seq)), e))?;
        }
        Ok(())
    }
}

impl Exporter for OtlpFileExporter {
    fn name(&self) -> &str {
        "otlp-file"
    }

    fn export(&self, batch: &Batch) -> Result<(), Error> {
        let mut records = Vec::new();
        if !batch.logs.is_empty() {
            records.push(encode_record(
                Signal::Logs,
                &encode_logs(&self.origin, &batch.logs),
            )?);
        }
        if !batch.spans.is_empty() {
            records.push(encode_record(
                Signal::Traces,
                &encode_spans(&self.origin, &batch.spans),
            )?);
        }
        if let Some(m) = batch.metrics.as_ref().filter(|m| !m.points.is_empty()) {
            records.push(encode_record(
                Signal::Metrics,
                &encode_metrics(&self.origin, m),
            )?);
        }
        if records.is_empty() {
            return Ok(());
        }
        self.write(&records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_diag::error::Field;
    use crossdb_diag::otlp::{decode_logs, decode_metrics};
    use crossdb_diag::telemetry::{Config, Severity};
    use crossdb_diag::{SpanKind, Telemetry};
    use std::sync::Arc;

    fn tmp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("crossdb-otlpfile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn records_round_trip_and_every_bit_flip_is_rejected() {
        let r = encode_record(Signal::Traces, b"hello otlp").unwrap();
        assert_eq!(r.len(), 32);
        assert_eq!(
            decode_record(&r),
            Some((Signal::Traces, &b"hello otlp"[..], 32))
        );
        for i in 0..r.len() * 8 {
            let mut c = r.clone();
            c[i / 8] ^= 1 << (i % 8);
            assert_eq!(decode_record(&c), None, "bit {i}");
        }
        assert!(encode_record(Signal::Logs, b"").is_err());
    }

    #[test]
    fn the_exporter_writes_every_signal_and_the_reader_reads_them_back() {
        let dir = tmp("signals");
        let t = Telemetry::new(Config::default());
        let x =
            OtlpFileExporter::new(&dir, Origin::crossdb("n1"), Rotation::default(), || 42).unwrap();
        t.add_exporter(Arc::new(x));
        t.event(
            Severity::Info,
            "storage.detected",
            vec![Field::new("fs", "ext4")],
            None,
        );
        t.span("q", SpanKind::Internal, None).end();
        t.metrics().counter("c", "1", "C.").add(0, 3);
        t.flush();
        assert!(
            t.health().exporters[0].failed_batches == 0,
            "{:?}",
            t.health()
        );
        let files = list(&dir).unwrap();
        assert_eq!(files.len(), 1);
        let c = read(&files[0].1, &std::fs::read(&files[0].1).unwrap()).unwrap();
        assert_eq!(
            c.header,
            Header {
                created_unix_nano: 42,
                sequence: 1
            }
        );
        assert_eq!(c.tail, 0);
        let signals: Vec<Signal> = c.records.iter().map(|r| r.0).collect();
        assert_eq!(signals, [Signal::Logs, Signal::Traces, Signal::Metrics]);
        let (origin, logs) = decode_logs(&c.records[0].1).unwrap();
        assert_eq!(origin.instance_id, "n1");
        assert_eq!(logs[0].event_name, "storage.detected");
        assert_eq!(decode_metrics(&c.records[2].1).unwrap().1[0].name, "c");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_rotate_by_size_and_keep_the_newest() {
        let dir = tmp("rotate");
        let x = OtlpFileExporter::new(
            &dir,
            Origin::crossdb(""),
            Rotation {
                max_file_bytes: 200,
                max_files: 3,
            },
            || 1,
        )
        .unwrap();
        for i in 0..6u8 {
            x.write(&[encode_record(Signal::Logs, &[i + 1; 100]).unwrap()])
                .unwrap();
        }
        let files = list(&dir).unwrap();
        assert_eq!(files.iter().map(|f| f.0).collect::<Vec<_>>(), [4, 5, 6]);
        for (seq, p) in &files {
            let c = read(p, &std::fs::read(p).unwrap()).unwrap();
            assert_eq!(c.records.len(), 1);
            assert_eq!(c.records[0].1, vec![*seq as u8; 100]);
        }
        // A new exporter never appends to an existing file.
        let y =
            OtlpFileExporter::new(&dir, Origin::crossdb(""), Rotation::default(), || 1).unwrap();
        y.write(&[encode_record(Signal::Logs, b"x").unwrap()])
            .unwrap();
        assert_eq!(list(&dir).unwrap().last().unwrap().0, 7);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_torn_tail_ends_the_records() {
        let mut b = encode_header(Header {
            created_unix_nano: 1,
            sequence: 1,
        });
        b.extend(encode_record(Signal::Logs, b"one").unwrap());
        b.extend(&encode_record(Signal::Logs, b"two").unwrap()[..12]);
        let c = read(Path::new("t"), &b).unwrap();
        assert_eq!(c.records, vec![(Signal::Logs, b"one".to_vec())]);
        assert_eq!(c.tail, 12);
    }

    #[test]
    fn a_bad_header_is_an_error_with_its_code() {
        let mut b = encode_header(Header {
            created_unix_nano: 1,
            sequence: 1,
        });
        b[40] ^= 1;
        assert_eq!(
            read(Path::new("t"), &b).unwrap_err().code(),
            Code::FormatChecksumMismatch
        );
        assert_eq!(
            read(Path::new("t"), &b[..40]).unwrap_err().code(),
            Code::FileTruncated
        );
        let q = crate::quarantine::new_header();
        assert_eq!(
            read(Path::new("t"), &q).unwrap_err().code(),
            Code::FileBadMagic
        );
    }
}
