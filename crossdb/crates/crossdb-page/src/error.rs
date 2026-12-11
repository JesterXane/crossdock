use std::fmt;
use std::io;

use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field, io_code};
use crossdb_prims::format::{FormatError, Problem};

use crate::header::PageId;

/// Why a page, a data file or the doublewrite file could not be read or written.
#[derive(Debug)]
pub enum PageError {
    /// The bytes break the format: the byte offset (in the file) and the field are in `error`. `page` names the page
    /// when the bytes are one.
    Format {
        page: Option<PageId>,
        error: FormatError,
    },
    /// The page is internally valid but was written for another place: a misdirected write.
    Misdirected {
        expected: PageId,
        found: u64,
    },
    /// The page was never written: its bytes are all zero, or it lies past the end of its file.
    NeverWritten {
        page: PageId,
    },
    /// The page is in the quarantine log: it failed its checks and could not be repaired. It is not read again until
    /// it is released.
    Quarantined {
        page: PageId,
    },
    /// The ID cannot name a page (its class bits are out of range) or its file offset does not fit a `u64`.
    BadId {
        raw: u64,
    },
    Io(io::Error),
    /// The quarantine log could not be read or written, or a release named a page that is not quarantined
    /// (`UnitNotQuarantined`).
    QuarantineLog(crossdb_diag::Error),
    /// The page has a page LSN, but the store was opened without a write-ahead log, so the WAL rule cannot be kept
    /// (`PageLogMissing`, DB 16 decision 25).
    LogMissing {
        page: PageId,
        lsn: u64,
    },
    /// The write-ahead log could not be flushed past a page's LSN before the page was written.
    Log(crossdb_diag::Error),
}

impl PageError {
    pub(crate) fn format(page: Option<PageId>, error: FormatError) -> PageError {
        PageError::Format { page, error }
    }

    /// The page this error is about, if any.
    pub fn page(&self) -> Option<PageId> {
        match self {
            PageError::Format { page, .. } => *page,
            PageError::Misdirected { expected, .. } => Some(*expected),
            PageError::NeverWritten { page }
            | PageError::Quarantined { page }
            | PageError::LogMissing { page, .. } => Some(*page),
            PageError::BadId { .. }
            | PageError::Io(_)
            | PageError::QuarantineLog(_)
            | PageError::Log(_) => None,
        }
    }
}

impl fmt::Display for PageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PageError::Format {
                page: Some(page),
                error,
            } => write!(f, "page {page}: {error}"),
            PageError::Format { page: None, error } => write!(f, "{error}"),
            PageError::Misdirected { expected, found } => match PageId::from_raw(*found) {
                Some(found) => write!(
                    f,
                    "page {expected}: misdirected write, the bytes are page {found}"
                ),
                None => write!(
                    f,
                    "page {expected}: misdirected write, the bytes name page ID {found:#x}"
                ),
            },
            PageError::NeverWritten { page } => write!(f, "page {page}: never written"),
            PageError::Quarantined { page } => write!(f, "page {page}: quarantined"),
            PageError::BadId { raw } => write!(f, "{raw:#x} is not a page ID"),
            PageError::Io(e) => write!(f, "{e}"),
            PageError::QuarantineLog(e) => write!(f, "{e}"),
            PageError::LogMissing { page, lsn } => write!(
                f,
                "page {page}: page LSN {lsn} but the page store has no write-ahead log"
            ),
            PageError::Log(e) => write!(f, "write-ahead log: {e}"),
        }
    }
}

impl std::error::Error for PageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PageError::Format { error, .. } => Some(error),
            PageError::Io(e) => Some(e),
            PageError::QuarantineLog(e) | PageError::Log(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for PageError {
    fn from(e: io::Error) -> PageError {
        PageError::Io(e)
    }
}

/// Error codes (DB 13 decision 21): a page whose checksum fails is `PageChecksumMismatch`, a misdirected write
/// `PageMisdirected`, a page never written `PageNeverWritten`, a quarantined page `PageQuarantined`; any other broken
/// field has its `FormatError` code, a bad ID is `InvalidArgument`, and I/O has its `io_code`. A page LSN with no log
/// is `PageLogMissing` (DB 16 decision 26); a log failure keeps the log's code.
impl Diagnostic for PageError {
    fn code(&self) -> Code {
        match self {
            PageError::Format {
                page: Some(_),
                error:
                    FormatError {
                        problem: Problem::ChecksumMismatch { .. },
                        ..
                    },
            } => Code::PageChecksumMismatch,
            PageError::Format { error, .. } => Diagnostic::code(error),
            PageError::Misdirected { .. } => Code::PageMisdirected,
            PageError::NeverWritten { .. } => Code::PageNeverWritten,
            PageError::Quarantined { .. } => Code::PageQuarantined,
            PageError::BadId { .. } => Code::InvalidArgument,
            PageError::Io(e) => io_code(e),
            PageError::QuarantineLog(e) | PageError::Log(e) => e.code(),
            PageError::LogMissing { .. } => Code::PageLogMissing,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let Some(page) = self.page() {
            out.push(Field::new("page", page.to_string()));
        }
        match self {
            PageError::Format { error, .. } => error.fields(out),
            PageError::Misdirected { found, .. } => out.push(Field::new(
                "found",
                match PageId::from_raw(*found) {
                    Some(id) => id.to_string(),
                    None => format!("{found:#x}"),
                },
            )),
            PageError::BadId { raw } => out.push(Field::new("raw", format!("{raw:#x}"))),
            PageError::LogMissing { lsn, .. } => out.push(Field::new("lsn", *lsn)),
            _ => {}
        }
    }
}
