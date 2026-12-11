use std::fmt;

use crossdb_buffer::BufferError;
use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field};
use crossdb_page::{PageError, PageId};
use crossdb_wal::WalError;

/// Why recovery, a rollback, a checkpoint or a logged change failed.
#[derive(Debug)]
pub enum RecoveryError {
    Wal(WalError),
    Page(PageError),
    /// The buffer pool failed: a page could not be read, written or spilled, or did not fit (`OutOfMemory`).
    Buffer(BufferError),
    /// Redo or undo needs a log record that is no longer kept, or a missing page has no format record before its
    /// first change in the redo range (`RecoveryLogGap`, DB 17 decisions 8 and 11).
    LogGap {
        lsn: u64,
        reason: String,
    },
    /// A logged change does not apply to its page: the page and the log disagree (`FormatFieldInvalid`).
    Apply {
        lsn: u64,
        page: PageId,
        reason: String,
    },
    /// A call passed a value outside what it accepts (`InvalidArgument`).
    InvalidArgument {
        what: String,
    },
}

impl RecoveryError {
    pub(crate) fn invalid(what: impl Into<String>) -> RecoveryError {
        RecoveryError::InvalidArgument { what: what.into() }
    }
}

impl fmt::Display for RecoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecoveryError::Wal(e) => write!(f, "{e}"),
            RecoveryError::Page(e) => write!(f, "{e}"),
            RecoveryError::Buffer(e) => write!(f, "{e}"),
            RecoveryError::LogGap { lsn, reason } => {
                write!(f, "recovery needs the log at LSN {lsn:#x}, but {reason}")
            }
            RecoveryError::Apply { lsn, page, reason } => write!(
                f,
                "the record at LSN {lsn:#x} does not apply to page {page}: {reason}"
            ),
            RecoveryError::InvalidArgument { what } => write!(f, "{what}"),
        }
    }
}

impl std::error::Error for RecoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RecoveryError::Wal(e) => Some(e),
            RecoveryError::Page(e) => Some(e),
            RecoveryError::Buffer(e) => Some(e),
            _ => None,
        }
    }
}

impl From<WalError> for RecoveryError {
    fn from(e: WalError) -> RecoveryError {
        RecoveryError::Wal(e)
    }
}

impl From<PageError> for RecoveryError {
    fn from(e: PageError) -> RecoveryError {
        RecoveryError::Page(e)
    }
}

impl From<BufferError> for RecoveryError {
    fn from(e: BufferError) -> RecoveryError {
        match e {
            BufferError::Page(e) => RecoveryError::Page(e),
            e => RecoveryError::Buffer(e),
        }
    }
}

impl Diagnostic for RecoveryError {
    fn code(&self) -> Code {
        match self {
            RecoveryError::Wal(e) => e.code(),
            RecoveryError::Page(e) => e.code(),
            RecoveryError::Buffer(e) => e.code(),
            RecoveryError::LogGap { .. } => Code::RecoveryLogGap,
            RecoveryError::Apply { .. } => Code::FormatFieldInvalid,
            RecoveryError::InvalidArgument { .. } => Code::InvalidArgument,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            RecoveryError::Wal(e) => e.fields(out),
            RecoveryError::Page(e) => e.fields(out),
            RecoveryError::Buffer(e) => e.fields(out),
            RecoveryError::LogGap { lsn, .. } => out.push(Field::new("lsn", *lsn)),
            RecoveryError::Apply { lsn, page, .. } => {
                out.push(Field::new("lsn", *lsn));
                out.push(Field::new("page", page.to_string()));
            }
            RecoveryError::InvalidArgument { .. } => {}
        }
    }
}

impl From<RecoveryError> for crossdb_diag::Error {
    fn from(e: RecoveryError) -> crossdb_diag::Error {
        crossdb_diag::Error::from_diagnostic(e)
    }
}
