//! The probe journal (DB 2, JAM-729): a small, checksummed, append-only log used only by tests and the DB 2 demo, to
//! prove that a failed flush loses no acknowledged record and keeps no torn one. It never ships (rule 13 applies to
//! features that store data in the product; this crate is layer `test`). The engine's real write-ahead log is
//! planned (`crossdb-wal`).
//!
//! # Format, version 1
//!
//! All integers are little-endian; every checksum is CRC32C ([`crossdb_prims::crc32c`]). The format is specified on
//! the wiki page `CrossDB-Probe-Journal-Format`, and `golden/probe-journal/v1/` holds files every later version must read
//! (rule 14).
//!
//! | Offset | Size | Content |
//! | -- | -- | -- |
//! | 0 | 64 | header: magic `CDBPROBE`, version `u32` = 1, record size `u32` = 64, zeros, CRC32C of bytes 0..60 |
//! | 64 | 64 | marker slot A |
//! | 128 | 64 | marker slot B |
//! | 192 | 64 × n | records |
//!
//! A marker is: magic `CDBMARK1`, generation `u64`, committed record count `u64`, zeros, CRC32C of bytes 0..60.
//! Generation `g` is written to slot `g % 2`, so a torn marker write never damages the newest valid marker.
//!
//! A record is: sequence number `u64` (its index), 48 payload bytes, a `u32` of zeros, CRC32C of bytes 0..60.
//!
//! # Protocol
//!
//! [`Journal::append`] writes the records after the committed ones, flushes (`sync_data`), writes the next marker,
//! and flushes again. Only then are the records acknowledged. [`Journal::recover`] reads the newest valid marker,
//! checks every committed record, then cuts the file back to the committed length (dropping any unflushed or torn
//! tail) and flushes.
#![forbid(unsafe_code)]

use std::fmt;
use std::io;

use crossdb_prims::crc32c::crc32c;
use crossdb_sys::FileIo;

pub const MAGIC: &[u8; 8] = b"CDBPROBE";
pub const MARKER_MAGIC: &[u8; 8] = b"CDBMARK1";
pub const VERSION: u32 = 1;
pub const SLOT: u64 = 64;
pub const RECORD_SIZE: u64 = 64;
pub const PAYLOAD_SIZE: usize = 48;
pub const MARKER_A: u64 = 64;
pub const MARKER_B: u64 = 128;
pub const RECORDS_START: u64 = 192;

pub type Payload = [u8; PAYLOAD_SIZE];

/// A recovered record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub seq: u64,
    pub payload: Payload,
}

/// Why a journal could not be recovered.
#[derive(Debug)]
pub enum RecoverError {
    Io(io::Error),
    /// The header is missing, has the wrong magic or checksum, or an unknown version.
    BadHeader(String),
    /// Neither marker slot holds a valid marker.
    NoMarker,
    /// A committed (acknowledged) record is missing or damaged: the storage lost data it had confirmed.
    CommittedRecordDamaged {
        seq: u64,
        reason: String,
    },
}

impl fmt::Display for RecoverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecoverError::Io(error) => write!(f, "I/O error during recovery: {error}"),
            RecoverError::BadHeader(reason) => write!(f, "bad journal header: {reason}"),
            RecoverError::NoMarker => write!(f, "no valid commit marker"),
            RecoverError::CommittedRecordDamaged { seq, reason } => {
                write!(f, "committed record {seq} is damaged: {reason}")
            }
        }
    }
}

impl std::error::Error for RecoverError {}

impl From<io::Error> for RecoverError {
    fn from(error: io::Error) -> RecoverError {
        RecoverError::Io(error)
    }
}

/// What recovery found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovery {
    pub records: Vec<Record>,
    pub generation: u64,
    /// Bytes past the committed records that were cut off.
    pub truncated_bytes: u64,
}

fn seal(block: &mut [u8; 64]) {
    let crc = crc32c(&block[..60]);
    block[60..].copy_from_slice(&crc.to_le_bytes());
}

fn sealed(block: &[u8; 64]) -> bool {
    crc32c(&block[..60]).to_le_bytes() == block[60..]
}

fn u64_at(block: &[u8; 64], at: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&block[at..at + 8]);
    u64::from_le_bytes(bytes)
}

fn u32_at(block: &[u8; 64], at: usize) -> u32 {
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&block[at..at + 4]);
    u32::from_le_bytes(bytes)
}

pub fn encode_header() -> [u8; 64] {
    let mut block = [0u8; 64];
    block[..8].copy_from_slice(MAGIC);
    block[8..12].copy_from_slice(&VERSION.to_le_bytes());
    block[12..16].copy_from_slice(&(RECORD_SIZE as u32).to_le_bytes());
    seal(&mut block);
    block
}

pub fn encode_marker(generation: u64, committed: u64) -> [u8; 64] {
    let mut block = [0u8; 64];
    block[..8].copy_from_slice(MARKER_MAGIC);
    block[8..16].copy_from_slice(&generation.to_le_bytes());
    block[16..24].copy_from_slice(&committed.to_le_bytes());
    seal(&mut block);
    block
}

/// `(generation, committed)` if the block is a valid marker.
pub fn decode_marker(block: &[u8; 64]) -> Option<(u64, u64)> {
    (&block[..8] == MARKER_MAGIC && sealed(block)).then(|| (u64_at(block, 8), u64_at(block, 16)))
}

pub fn encode_record(seq: u64, payload: &Payload) -> [u8; 64] {
    let mut block = [0u8; 64];
    block[..8].copy_from_slice(&seq.to_le_bytes());
    block[8..56].copy_from_slice(payload);
    seal(&mut block);
    block
}

pub fn decode_record(block: &[u8; 64]) -> Option<Record> {
    if !sealed(block) {
        return None;
    }
    let mut payload = [0u8; PAYLOAD_SIZE];
    payload.copy_from_slice(&block[8..56]);
    Some(Record {
        seq: u64_at(block, 0),
        payload,
    })
}

fn marker_slot(generation: u64) -> u64 {
    if generation.is_multiple_of(2) {
        MARKER_A
    } else {
        MARKER_B
    }
}

fn read_block<F: FileIo>(file: &F, at: u64) -> io::Result<Option<[u8; 64]>> {
    let mut block = [0u8; 64];
    match file.read_exact_at(&mut block, at) {
        Ok(()) => Ok(Some(block)),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(error) => Err(error),
    }
}

/// An open probe journal over any [`FileIo`] (normally a `crossdb_io::DurableFile`).
pub struct Journal<F: FileIo> {
    file: F,
    generation: u64,
    committed: u64,
}

impl<F: FileIo> Journal<F> {
    /// Writes a new, empty journal (header and marker generation 0) and flushes it.
    pub fn create(file: F) -> io::Result<Journal<F>> {
        file.set_len(0)?;
        file.write_all_at(&encode_header(), 0)?;
        file.write_all_at(&encode_marker(0, 0), marker_slot(0))?;
        file.sync_data()?;
        Ok(Journal {
            file,
            generation: 0,
            committed: 0,
        })
    }

    /// Recovers an existing journal: the newest valid marker says how many records are acknowledged; every one of
    /// them must be intact; anything after them is cut off and the cut is flushed.
    pub fn recover(file: F) -> Result<(Journal<F>, Recovery), RecoverError> {
        let header = read_block(&file, 0)?
            .ok_or_else(|| RecoverError::BadHeader("the file is shorter than its header".into()))?;
        if &header[..8] != MAGIC || !sealed(&header) {
            return Err(RecoverError::BadHeader("wrong magic or checksum".into()));
        }
        let version = u32_at(&header, 8);
        if version != VERSION || u32_at(&header, 12) as u64 != RECORD_SIZE {
            return Err(RecoverError::BadHeader(format!(
                "unsupported version {version}"
            )));
        }

        let mut best: Option<(u64, u64)> = None;
        for slot in [MARKER_A, MARKER_B] {
            if let Some(block) = read_block(&file, slot)?
                && let Some((generation, committed)) = decode_marker(&block)
                && marker_slot(generation) == slot
                && best.is_none_or(|(g, _)| generation > g)
            {
                best = Some((generation, committed));
            }
        }
        let (generation, committed) = best.ok_or(RecoverError::NoMarker)?;

        // `committed` comes from the file, so it is not trusted for the allocation: reserve at most what the file can
        // hold (a larger count is then reported as a missing record by the loop). Found by fuzzing (DB 6, JAM-733).
        let fits = file.len()?.saturating_sub(RECORDS_START) / RECORD_SIZE;
        let mut records = Vec::with_capacity(committed.min(fits) as usize);
        for seq in 0..committed {
            let at = RECORDS_START + seq * RECORD_SIZE;
            let damaged = |reason: &str| RecoverError::CommittedRecordDamaged {
                seq,
                reason: reason.to_string(),
            };
            let block = read_block(&file, at)?.ok_or_else(|| damaged("missing"))?;
            let record = decode_record(&block).ok_or_else(|| damaged("checksum mismatch"))?;
            if record.seq != seq {
                return Err(damaged("out of sequence"));
            }
            records.push(record);
        }

        let end = RECORDS_START + committed * RECORD_SIZE;
        let len = file.len()?;
        let truncated_bytes = len.saturating_sub(end);
        if truncated_bytes > 0 {
            file.set_len(end)?;
            file.sync_data()?;
        }
        Ok((
            Journal {
                file,
                generation,
                committed,
            },
            Recovery {
                records,
                generation,
                truncated_bytes,
            },
        ))
    }

    /// Appends `payloads` and makes them durable. When this returns `Ok`, every record is acknowledged: recovery will
    /// return it. On `Err`, none is acknowledged; recovery returns either all or none of this batch, never a torn
    /// record.
    ///
    /// A journal whose generation is `u64::MAX` (only a damaged or crafted marker claims it) has no next generation:
    /// `append` returns `InvalidData` and writes nothing.
    pub fn append(&mut self, payloads: &[Payload]) -> io::Result<u64> {
        let Some(generation) = self.generation.checked_add(1) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "generation exhausted",
            ));
        };
        let mut at = RECORDS_START + self.committed * RECORD_SIZE;
        for (i, payload) in payloads.iter().enumerate() {
            self.file
                .write_all_at(&encode_record(self.committed + i as u64, payload), at)?;
            at += RECORD_SIZE;
        }
        self.file.sync_data()?;
        let committed = self.committed + payloads.len() as u64;
        self.file.write_all_at(
            &encode_marker(generation, committed),
            marker_slot(generation),
        )?;
        self.file.sync_data()?;
        self.generation = generation;
        self.committed = committed;
        Ok(committed)
    }

    pub fn committed(&self) -> u64 {
        self.committed
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn into_inner(self) -> F {
        self.file
    }
}

/// A payload whose bytes are derived from `n`, so tests can check content, not just count.
pub fn payload(n: u64) -> Payload {
    let mut out = [0u8; PAYLOAD_SIZE];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = (n.wrapping_mul(31).wrapping_add(i as u64 * 7) & 0xFF) as u8;
    }
    out[..8].copy_from_slice(&n.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_round_trip_and_reject_any_flipped_bit() {
        let record = encode_record(7, &payload(7));
        assert_eq!(
            decode_record(&record),
            Some(Record {
                seq: 7,
                payload: payload(7)
            })
        );
        let marker = encode_marker(3, 9);
        assert_eq!(decode_marker(&marker), Some((3, 9)));
        for bit in 0..512 {
            let mut r = record;
            r[bit / 8] ^= 1 << (bit % 8);
            assert_eq!(decode_record(&r), None, "bit {bit}");
            let mut m = marker;
            m[bit / 8] ^= 1 << (bit % 8);
            assert_eq!(decode_marker(&m), None, "bit {bit}");
        }
        assert_eq!(&encode_header()[..8], MAGIC);
        assert_eq!(marker_slot(4), MARKER_A);
        assert_eq!(marker_slot(5), MARKER_B);
    }
}
