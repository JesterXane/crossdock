use std::fmt;
use std::io;

use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field, io_code};
use crossdb_prims::format::FormatError;

/// Why the write-ahead log could not be opened, written or read.
#[derive(Debug)]
pub enum WalError {
    /// The bytes break `wal-segment/1` or `wal-control/1`. `file` names the file; in a batch or record the error's
    /// offset is an LSN.
    Format {
        file: String,
        error: FormatError,
    },
    Io(io::Error),
    /// A segment's log ID, segment size or start LSN does not match the control file (`WalForeignSegment`).
    ForeignSegment {
        file: String,
        field: &'static str,
        expected: u64,
        found: u64,
    },
    /// Segments exist but the control file does not (`WalControlMissing`).
    ControlMissing {
        segments: usize,
    },
    /// The segment holding a needed part of the log does not exist (`FileTruncated`).
    SegmentMissing {
        file: String,
        lsn: u64,
    },
    /// No hold has this name (`WalHoldUnknown`).
    HoldUnknown {
        name: String,
    },
    /// The log already has [`crate::format::MAX_HOLDS`] holds (`WalHoldLimitReached`).
    HoldLimitReached {
        limit: usize,
    },
    /// A call passed a value outside what it accepts: a bad hold name, an LSN the log no longer keeps or has not
    /// reached, or a hold moved backward (`InvalidArgument`).
    InvalidArgument {
        what: String,
    },
    /// An earlier flush failed. A failed flush is never retried (DB 2's policy), so every later write fails too.
    Failed {
        reason: String,
    },
}

impl WalError {
    pub(crate) fn format(file: impl Into<String>, error: FormatError) -> WalError {
        WalError::Format {
            file: file.into(),
            error,
        }
    }

    pub(crate) fn invalid(what: impl Into<String>) -> WalError {
        WalError::InvalidArgument { what: what.into() }
    }
}

impl fmt::Display for WalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WalError::Format { file, error } => write!(f, "{file}: {error}"),
            WalError::Io(e) => write!(f, "{e}"),
            WalError::ForeignSegment {
                file,
                field,
                expected,
                found,
            } => write!(
                f,
                "{file}: the segment's {field} is {found:#x}, the log's is {expected:#x}: it belongs to another log"
            ),
            WalError::ControlMissing { segments } => write!(
                f,
                "{segments} write-ahead log segment(s) exist but the control file wal/crossdb.walctl does not"
            ),
            WalError::SegmentMissing { file, lsn } => {
                write!(f, "{file}, which holds LSN {lsn:#x}, does not exist")
            }
            WalError::HoldUnknown { name } => write!(f, "no retention hold is named {name:?}"),
            WalError::HoldLimitReached { limit } => {
                write!(
                    f,
                    "the log already has {limit} retention holds, the most it allows"
                )
            }
            WalError::InvalidArgument { what } => write!(f, "{what}"),
            WalError::Failed { reason } => {
                write!(
                    f,
                    "the write-ahead log failed earlier and refuses writes: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for WalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WalError::Format { error, .. } => Some(error),
            WalError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for WalError {
    fn from(e: io::Error) -> WalError {
        WalError::Io(e)
    }
}

/// Error codes (decision 26): decode failures keep their format codes, I/O its `io_code`.
impl Diagnostic for WalError {
    fn code(&self) -> Code {
        match self {
            WalError::Format { error, .. } => Diagnostic::code(error),
            WalError::Io(e) => io_code(e),
            WalError::ForeignSegment { .. } => Code::WalForeignSegment,
            WalError::ControlMissing { .. } => Code::WalControlMissing,
            WalError::SegmentMissing { .. } => Code::FileTruncated,
            WalError::HoldUnknown { .. } => Code::WalHoldUnknown,
            WalError::HoldLimitReached { .. } => Code::WalHoldLimitReached,
            WalError::InvalidArgument { .. } => Code::InvalidArgument,
            WalError::Failed { .. } => Code::IoError,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            WalError::Format { file, error } => {
                out.push(Field::new("file", file.clone()));
                error.fields(out);
            }
            WalError::ForeignSegment {
                file,
                field,
                expected,
                found,
            } => {
                out.push(Field::new("file", file.clone()));
                out.push(Field::new("field", *field));
                out.push(Field::new("expected", *expected));
                out.push(Field::new("found", *found));
            }
            WalError::SegmentMissing { file, lsn } => {
                out.push(Field::new("file", file.clone()));
                out.push(Field::new("lsn", *lsn));
            }
            WalError::HoldUnknown { name } => out.push(Field::new("hold", name.clone())),
            WalError::HoldLimitReached { limit } => out.push(Field::new("limit", *limit as u64)),
            _ => {}
        }
    }
}

impl From<WalError> for crossdb_diag::Error {
    fn from(e: WalError) -> crossdb_diag::Error {
        crossdb_diag::Error::from_diagnostic(e)
    }
}
