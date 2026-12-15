use std::fmt;
use std::time::Duration;

use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field};
use crossdb_page::PageError;
use crossdb_recovery::RecoveryError;
use crossdb_wal::WalError;

/// Why opening the engine, beginning a transaction, a read or a write failed.
#[derive(Debug)]
pub enum TxnError {
    /// The log, the pages, recovery or a logged change failed (their own codes).
    Recovery(RecoveryError),
    /// A write transaction waited `waited` for the writer's turn and gave up (`WriterBusy`, decision 2).
    WriterBusy { waited: Duration },
    /// A read transaction `age` old passed the age limit `limit`; its snapshot was released (`SnapshotTooOld`,
    /// decision 5).
    SnapshotTooOld { age: Duration, limit: Duration },
    /// An access method (the B+tree, the Locator, the anchor) failed (its own codes, DB 18).
    Access(crossdb_access::AccessError),
    /// A call passed a value outside what it accepts (`InvalidArgument`).
    InvalidArgument { what: String },
}

impl TxnError {
    pub(crate) fn invalid(what: impl Into<String>) -> TxnError {
        TxnError::InvalidArgument { what: what.into() }
    }
}

impl fmt::Display for TxnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TxnError::Recovery(e) => write!(f, "{e}"),
            TxnError::WriterBusy { waited } => write!(
                f,
                "another write transaction held the writer's turn for {} ms; this one did not start",
                waited.as_millis()
            ),
            TxnError::SnapshotTooOld { age, limit } => write!(
                f,
                "the read transaction is {} ms old, past the snapshot age limit of {} ms; its snapshot was released",
                age.as_millis(),
                limit.as_millis()
            ),
            TxnError::Access(e) => write!(f, "{e}"),
            TxnError::InvalidArgument { what } => write!(f, "{what}"),
        }
    }
}

impl From<crossdb_access::AccessError> for TxnError {
    fn from(e: crossdb_access::AccessError) -> TxnError {
        match e {
            crossdb_access::AccessError::Recovery(r) => TxnError::Recovery(r),
            e => TxnError::Access(e),
        }
    }
}

impl std::error::Error for TxnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TxnError::Recovery(e) => Some(e),
            TxnError::Access(e) => Some(e),
            _ => None,
        }
    }
}

impl From<RecoveryError> for TxnError {
    fn from(e: RecoveryError) -> TxnError {
        TxnError::Recovery(e)
    }
}

impl From<WalError> for TxnError {
    fn from(e: WalError) -> TxnError {
        TxnError::Recovery(e.into())
    }
}

impl From<PageError> for TxnError {
    fn from(e: PageError) -> TxnError {
        TxnError::Recovery(e.into())
    }
}

impl From<crossdb_buffer::BufferError> for TxnError {
    fn from(e: crossdb_buffer::BufferError) -> TxnError {
        TxnError::Recovery(e.into())
    }
}

impl Diagnostic for TxnError {
    fn code(&self) -> Code {
        match self {
            TxnError::Recovery(e) => e.code(),
            TxnError::WriterBusy { .. } => Code::WriterBusy,
            TxnError::SnapshotTooOld { .. } => Code::SnapshotTooOld,
            TxnError::Access(e) => e.code(),
            TxnError::InvalidArgument { .. } => Code::InvalidArgument,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            TxnError::Recovery(e) => e.fields(out),
            TxnError::WriterBusy { waited } => {
                out.push(Field::new("waited_ms", waited.as_millis() as u64))
            }
            TxnError::SnapshotTooOld { age, limit } => {
                out.push(Field::new("age_ms", age.as_millis() as u64));
                out.push(Field::new("limit_ms", limit.as_millis() as u64));
            }
            TxnError::Access(e) => e.fields(out),
            TxnError::InvalidArgument { .. } => {}
        }
    }
}

impl From<TxnError> for crossdb_diag::Error {
    fn from(e: TxnError) -> crossdb_diag::Error {
        crossdb_diag::Error::from_diagnostic(e)
    }
}
