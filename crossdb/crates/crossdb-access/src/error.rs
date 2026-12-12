use std::fmt;

use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field};
use crossdb_page::PageId;
use crossdb_recovery::RecoveryError;

/// Why an access-method call failed.
#[derive(Debug)]
pub enum AccessError {
    /// The page cache, the log or a page read failed.
    Recovery(RecoveryError),
    /// An insert names a key the tree already holds (`UniqueViolation`).
    Duplicate { key: Vec<u8> },
    /// An entry is larger than the quarter of a node one entry may take (`IndexEntryTooLarge`, DB 18 decision 72).
    TooLarge { len: usize, max: usize },
    /// A size class has no free page the allocator can hand out (`DiskFull`).
    NoFreePage { class: u8 },
    /// An ID space ran out: record UIDs at `K³` or object IDs at `2^32` (`IdSpaceExhausted`, DB 18 decisions 75 and 81).
    Exhausted { what: &'static str, limit: u64 },
    /// A call passed a value outside what it accepts (`InvalidArgument`).
    Invalid { what: String },
    /// A page the tree reaches is missing or breaks a rule the tree keeps (`InternalError`).
    Corrupt { page: PageId, what: String },
}

impl AccessError {
    pub(crate) fn corrupt(page: PageId, what: impl Into<String>) -> AccessError {
        AccessError::Corrupt {
            page,
            what: what.into(),
        }
    }
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AccessError::Recovery(e) => write!(f, "{e}"),
            AccessError::Duplicate { key } => {
                write!(f, "the tree already holds key {}", hex(key))
            }
            AccessError::TooLarge { len, max } => write!(
                f,
                "a B+tree entry of {len} bytes is larger than the {max} bytes one entry may take in this node size"
            ),
            AccessError::NoFreePage { class } => {
                write!(f, "size class {class} has no free page to allocate")
            }
            AccessError::Exhausted { what, limit } => {
                write!(f, "no {what} is left to hand out: they stop below {limit}")
            }
            AccessError::Invalid { what } => write!(f, "{what}"),
            AccessError::Corrupt { page, what } => write!(f, "B+tree page {page}: {what}"),
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl std::error::Error for AccessError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AccessError::Recovery(e) => Some(e),
            _ => None,
        }
    }
}

impl From<RecoveryError> for AccessError {
    fn from(e: RecoveryError) -> AccessError {
        AccessError::Recovery(e)
    }
}

impl Diagnostic for AccessError {
    fn code(&self) -> Code {
        match self {
            AccessError::Recovery(e) => e.code(),
            AccessError::Duplicate { .. } => Code::UniqueViolation,
            AccessError::TooLarge { .. } => Code::IndexEntryTooLarge,
            AccessError::NoFreePage { .. } => Code::DiskFull,
            AccessError::Exhausted { .. } => Code::IdSpaceExhausted,
            AccessError::Invalid { .. } => Code::InvalidArgument,
            AccessError::Corrupt { .. } => Code::InternalError,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            AccessError::Recovery(e) => e.fields(out),
            AccessError::TooLarge { len, max } => {
                out.push(Field::new("length", *len as u64));
                out.push(Field::new("max", *max as u64));
            }
            AccessError::NoFreePage { class } => out.push(Field::new("class", u64::from(*class))),
            AccessError::Corrupt { page, .. } => out.push(Field::new("page", page.to_string())),
            AccessError::Exhausted { what, limit } => {
                out.push(Field::new("space", what.to_string()));
                out.push(Field::new("limit", *limit));
            }
            AccessError::Duplicate { .. } | AccessError::Invalid { .. } => {}
        }
    }
}

impl From<AccessError> for crossdb_diag::Error {
    fn from(e: AccessError) -> crossdb_diag::Error {
        crossdb_diag::Error::from_diagnostic(e)
    }
}
