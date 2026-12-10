use std::fmt;
use std::io;

use crossdb_prims::format::FormatError;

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
    /// The ID cannot name a page (its class bits are out of range) or its file offset does not fit a `u64`.
    BadId {
        raw: u64,
    },
    Io(io::Error),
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
            PageError::NeverWritten { page } => Some(*page),
            PageError::BadId { .. } | PageError::Io(_) => None,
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
            PageError::BadId { raw } => write!(f, "{raw:#x} is not a page ID"),
            PageError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for PageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PageError::Format { error, .. } => Some(error),
            PageError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for PageError {
    fn from(e: io::Error) -> PageError {
        PageError::Io(e)
    }
}
