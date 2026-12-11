use std::fmt;

use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field};
use crossdb_page::PageError;

/// Why a buffer pool call failed.
#[derive(Debug)]
pub enum BufferError {
    /// Reading or writing a page in a data file failed (DB 13's errors and codes).
    Page(PageError),
    /// A page needed room, and every frame that could be evicted is pinned by a live guard (`OutOfMemory`, SQLSTATE
    /// 53200; DB 14 decision 13).
    OutOfMemory {
        /// The bytes the page needed.
        needed: u64,
        /// The budget.
        budget: u64,
        /// The bytes held by pinned frames.
        pinned: u64,
    },
    /// A call passed a value outside what it accepts (`InvalidArgument`).
    InvalidArgument { what: String },
}

impl BufferError {
    pub(crate) fn invalid(what: impl Into<String>) -> BufferError {
        BufferError::InvalidArgument { what: what.into() }
    }
}

impl fmt::Display for BufferError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BufferError::Page(e) => write!(f, "{e}"),
            BufferError::OutOfMemory {
                needed,
                budget,
                pinned,
            } => write!(
                f,
                "the buffer pool has no room for a {needed}-byte page: {pinned} of its {budget}-byte budget is pinned"
            ),
            BufferError::InvalidArgument { what } => write!(f, "{what}"),
        }
    }
}

impl std::error::Error for BufferError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BufferError::Page(e) => Some(e),
            _ => None,
        }
    }
}

impl From<PageError> for BufferError {
    fn from(e: PageError) -> BufferError {
        BufferError::Page(e)
    }
}

impl From<std::io::Error> for BufferError {
    fn from(e: std::io::Error) -> BufferError {
        BufferError::Page(e.into())
    }
}

impl Diagnostic for BufferError {
    fn code(&self) -> Code {
        match self {
            BufferError::Page(e) => e.code(),
            BufferError::OutOfMemory { .. } => Code::OutOfMemory,
            BufferError::InvalidArgument { .. } => Code::InvalidArgument,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            BufferError::Page(e) => e.fields(out),
            BufferError::OutOfMemory {
                needed,
                budget,
                pinned,
            } => {
                out.push(Field::new("needed", *needed));
                out.push(Field::new("budget", *budget));
                out.push(Field::new("pinned", *pinned));
            }
            BufferError::InvalidArgument { .. } => {}
        }
    }
}

impl From<BufferError> for crossdb_diag::Error {
    fn from(e: BufferError) -> crossdb_diag::Error {
        crossdb_diag::Error::from_diagnostic(e)
    }
}
