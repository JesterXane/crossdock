//! `probe-journal`: the probe journal format, version 1, from `crossdb-probe` (DB 2, JAM-729; wiki
//! CrossDB-Probe-Journal-Format).
//!
//! The input is a whole journal file, held in memory. Recovery must accept or reject it without panicking. When it
//! accepts:
//!
//! - it returns exactly the committed records, in sequence, and cuts the file to their end;
//! - appending a record and recovering again returns the same records plus the new one, under the next generation.
//!
//! The layout follows the wiki: 64-byte blocks (header, marker slots A and B, records), each ending in the CRC32C of
//! its first 60 bytes, which the fix-up recomputes.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crossdb_fuzz::mutate::{Endian, Field, FieldKind, Layout};
use crossdb_fuzz::target::Target;
use crossdb_prims::crc32c::crc32c;
use crossdb_probe::{Journal, MAGIC, MARKER_MAGIC, RECORD_SIZE, RECORDS_START, payload};
use crossdb_sys::FileIo;

/// The target.
pub const TARGET: Target = Target {
    name: "probe-journal",
    run,
    dictionary: &[MAGIC, MARKER_MAGIC],
    layout: Some(Layout { fields, fix }),
    seeds,
    max_len: 4096,
};

/// The golden files of version 1 (rule 14), used as seeds.
pub const GOLDEN: [&[u8]; 3] = [
    include_bytes!("../../../crossdb-probe/golden/probe-journal/v1/empty.journal"),
    include_bytes!("../../../crossdb-probe/golden/probe-journal/v1/three-records.journal"),
    include_bytes!("../../../crossdb-probe/golden/probe-journal/v1/torn-tail.journal"),
];

fn seeds() -> Vec<Vec<u8>> {
    GOLDEN.iter().map(|g| g.to_vec()).collect()
}

/// A file in memory.
pub struct MemFile {
    path: PathBuf,
    bytes: Mutex<Vec<u8>>,
}

impl MemFile {
    pub fn new(bytes: &[u8]) -> MemFile {
        MemFile {
            path: PathBuf::from("probe-journal.mem"),
            bytes: Mutex::new(bytes.to_vec()),
        }
    }

    fn bytes(&self) -> std::sync::MutexGuard<'_, Vec<u8>> {
        self.bytes.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl FileIo for MemFile {
    fn path(&self) -> &Path {
        &self.path
    }

    fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        let b = self.bytes();
        let at = usize::try_from(at).unwrap_or(usize::MAX).min(b.len());
        let n = buf.len().min(b.len() - at);
        buf[..n].copy_from_slice(&b[at..at + n]);
        Ok(n)
    }

    fn write_at(&self, buf: &[u8], at: u64) -> io::Result<usize> {
        let mut b = self.bytes();
        let at = usize::try_from(at).map_err(|_| io::Error::other("offset too large"))?;
        if b.len() < at + buf.len() {
            b.resize(at + buf.len(), 0);
        }
        b[at..at + buf.len()].copy_from_slice(buf);
        Ok(buf.len())
    }

    fn sync_data(&self) -> io::Result<()> {
        Ok(())
    }

    fn sync_all(&self) -> io::Result<()> {
        Ok(())
    }

    fn allocate(&self, _at: u64, _len: u64) -> io::Result<()> {
        Ok(())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        let len = usize::try_from(len).map_err(|_| io::Error::other("length too large"))?;
        self.bytes().resize(len, 0);
        Ok(())
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.bytes().len() as u64)
    }
}

fn run(d: &[u8]) {
    let Ok((journal, first)) = Journal::recover(MemFile::new(d)) else {
        return;
    };
    let committed = journal.committed();
    assert_eq!(first.generation, journal.generation());
    assert_eq!(first.records.len() as u64, committed);
    for (i, r) in first.records.iter().enumerate() {
        assert_eq!(r.seq, i as u64, "records come back in sequence");
    }
    let end = RECORDS_START + committed * RECORD_SIZE;
    let len = d.len() as u64;
    assert_eq!(first.truncated_bytes, len.saturating_sub(end));
    let file = journal.into_inner();
    assert_eq!(
        file.len().expect("memory"),
        len.min(end),
        "recovery cuts the file to the committed records"
    );

    // Recovering the recovered file changes nothing.
    let recovered = file.bytes().clone();
    let (mut journal, again) = Journal::recover(file).expect("a recovered journal recovers");
    assert_eq!(again.records, first.records);
    assert_eq!(again.truncated_bytes, 0);

    if journal.generation() == u64::MAX {
        // No next generation: append refuses and writes nothing (CrossDB-Probe-Journal-Format, Append).
        let error = journal.append(&[payload(committed)]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(
            *journal.into_inner().bytes(),
            recovered,
            "a refused append writes nothing"
        );
        return;
    }
    journal
        .append(&[payload(committed)])
        .expect("memory never fails");
    let (_, second) =
        Journal::recover(journal.into_inner()).expect("a journal we just wrote recovers");
    assert_eq!(second.generation, first.generation + 1);
    assert_eq!(second.records.len() as u64, committed + 1);
    assert_eq!(second.records[..first.records.len()], first.records[..]);
    assert_eq!(
        second.records.last().map(|r| r.payload),
        Some(payload(committed))
    );
}

fn fields(d: &[u8]) -> Vec<Field> {
    let mut f = Vec::new();
    let int = FieldKind::Int(Endian::Little);
    for b in 0..d.len() / 64 {
        let at = b * 64;
        let mut add = |s: usize, e: usize, kind| {
            f.push(Field {
                start: at + s,
                end: at + e,
                kind,
            })
        };
        match b {
            0 => {
                add(0, 8, FieldKind::Magic);
                add(8, 12, FieldKind::Magic);
                add(12, 16, FieldKind::Magic);
                add(16, 60, FieldKind::Bytes);
            }
            1 | 2 => {
                add(0, 8, FieldKind::Magic);
                add(8, 16, int);
                add(16, 24, FieldKind::Len(Endian::Little));
                add(24, 60, FieldKind::Bytes);
            }
            _ => {
                add(0, 8, int);
                add(8, 56, FieldKind::Bytes);
                add(56, 60, FieldKind::Bytes);
            }
        }
        add(60, 64, FieldKind::Checksum);
    }
    let whole = d.len() / 64 * 64;
    if whole < d.len() {
        f.push(Field {
            start: whole,
            end: d.len(),
            kind: FieldKind::Bytes,
        });
    }
    f
}

fn fix(d: &mut [u8]) {
    for block in d.as_chunks_mut::<64>().0 {
        let crc = crc32c(&block[..60]);
        block[60..].copy_from_slice(&crc.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::check_layout;

    #[test]
    fn the_golden_files_recover_and_the_layout_matches_them() {
        for g in GOLDEN {
            run(g);
            assert!(Journal::recover(MemFile::new(g)).is_ok());
        }
        // The torn tail's last block is torn on purpose, so the fix-up would change it; the two whole files are
        // checked exactly.
        check_layout(&TARGET, GOLDEN[0]);
        check_layout(&TARGET, GOLDEN[1]);
    }
}
