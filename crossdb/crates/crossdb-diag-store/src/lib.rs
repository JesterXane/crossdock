//! The on-disk side of CrossDB diagnostics (DB 11, JAM-738), in the storage layer.
//!
//! - [`quarantine`]: the quarantine log, the registry of damaged units set aside (wiki
//!   CrossDB-Quarantine-Log-Format, `quarantine-log/1`).
//! - [`otlp_file`]: the OTLP file exporter and reader (wiki CrossDB-OTLP-File-Format, `otlp-file/1`).
//!
//! Both files start with DB 10's file prefix and frame each record with its own `crc32c/1` checksum.
#![forbid(unsafe_code)]

pub mod otlp_file;
pub mod quarantine;

use crossdb_diag::{Code, Error};
use crossdb_prims::format::{Checksum, FilePrefix, FormatError, Problem};

/// The boundary error for a file-format problem in `path`.
pub(crate) fn format_error(path: &std::path::Path, e: FormatError) -> Error {
    let code = match e.problem {
        Problem::Truncated { .. } => Code::FileTruncated,
        Problem::BadMagic { .. } => Code::FileBadMagic,
        Problem::ChecksumMismatch { .. } => Code::FormatChecksumMismatch,
        Problem::UnknownVersion { .. } => Code::FormatVersionUnknown,
        Problem::EpochTooNew { .. } => Code::FormatEpochTooNew,
        Problem::NotMultipleOf8 { .. }
        | Problem::TooSmall { .. }
        | Problem::NonZeroReserved { .. } => Code::FormatFieldInvalid,
    };
    Error::new(code, format!("{}: {e}", path.display()))
        .with_field("file", path.display().to_string())
        .with_field("offset", e.offset)
        .with_field("field", e.field)
}

/// Reads and checks a file prefix with `magic` and version 1 whose header is `header_len` bytes, and the file's
/// write epoch against this binary's.
pub(crate) fn read_prefix(
    path: &std::path::Path,
    bytes: &[u8],
    magic: &[u8; 8],
    header_len: u16,
) -> Result<FilePrefix, Error> {
    let p =
        FilePrefix::read(bytes, magic, Checksum::Crc32c, 0).map_err(|e| format_error(path, e))?;
    if p.version != 1 {
        return Err(format_error(
            path,
            FormatError {
                offset: 16,
                field: "file version",
                problem: Problem::UnknownVersion {
                    version: p.version.into(),
                    newest: 1,
                },
            },
        ));
    }
    if p.header_len != header_len {
        return Err(Error::new(
            Code::FormatFieldInvalid,
            format!(
                "{}: header_len is {}, version 1 has {header_len}",
                path.display(),
                p.header_len
            ),
        ));
    }
    crossdb_prims::format::access(p.write_epoch, crossdb_prims::format::CURRENT_EPOCH, 0)
        .map_err(|e| format_error(path, e))?;
    Ok(p)
}

/// Rounds `n` up to a multiple of 8.
pub(crate) fn pad8(n: usize) -> usize {
    n.div_ceil(8) * 8
}

/// Writes `bytes` at the end of `file` and flushes the data to storage.
pub(crate) fn append_durable(file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    file.seek(SeekFrom::End(0))?;
    file.write_all(bytes)?;
    file.sync_data()
}
