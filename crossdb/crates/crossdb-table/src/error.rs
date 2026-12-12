use std::fmt;

use crossdb_access::AccessError;
use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field};
use crossdb_txn::TxnError;
use crossdb_types::{DecodeError, ValueError};

/// Why a table call failed.
#[derive(Debug)]
pub enum TableError {
    /// The transaction, the log, the pages or an access method failed (their own codes).
    Txn(TxnError),
    /// A table or index definition breaks a rule (`InvalidArgument`).
    Definition { what: String },
    /// A row or key does not fit the table: the wrong number of values, or a value of the wrong type
    /// (`InvalidArgument`).
    Row { what: String },
    /// A value can't be stored: it is out of its type's range or of the wrong type (`InvalidArgument`).
    Value(ValueError),
    /// A NOT NULL column was given NULL (`NotNullViolation`).
    NotNull { column: String },
    /// A row would repeat the primary key or a unique index's key (`UniqueViolation`). `index` is `None` for the
    /// primary key, else the index's position in the table.
    Unique { index: Option<usize> },
    /// A stored row or index entry does not decode (`EncodingInvalid`).
    Decode(DecodeError),
}

impl TableError {
    pub(crate) fn definition(what: impl Into<String>) -> TableError {
        TableError::Definition { what: what.into() }
    }

    pub(crate) fn row(what: impl Into<String>) -> TableError {
        TableError::Row { what: what.into() }
    }
}

impl fmt::Display for TableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TableError::Txn(e) => write!(f, "{e}"),
            TableError::Definition { what } => write!(f, "invalid table definition: {what}"),
            TableError::Row { what } => write!(f, "{what}"),
            TableError::Value(e) => write!(f, "{e}"),
            TableError::NotNull { column } => {
                write!(f, "column {column:?} is NOT NULL and was given NULL")
            }
            TableError::Unique { index: None } => {
                write!(f, "the table already holds a row with this primary key")
            }
            TableError::Unique { index: Some(i) } => {
                write!(f, "unique index {i} already holds this key")
            }
            TableError::Decode(e) => write!(f, "a stored row does not decode: {e}"),
        }
    }
}

impl std::error::Error for TableError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TableError::Txn(e) => Some(e),
            TableError::Value(e) => Some(e),
            TableError::Decode(e) => Some(e),
            _ => None,
        }
    }
}

impl From<TxnError> for TableError {
    fn from(e: TxnError) -> TableError {
        TableError::Txn(e)
    }
}

impl From<AccessError> for TableError {
    fn from(e: AccessError) -> TableError {
        TableError::Txn(e.into())
    }
}

impl From<ValueError> for TableError {
    fn from(e: ValueError) -> TableError {
        TableError::Value(e)
    }
}

impl From<DecodeError> for TableError {
    fn from(e: DecodeError) -> TableError {
        TableError::Decode(e)
    }
}

impl Diagnostic for TableError {
    fn code(&self) -> Code {
        match self {
            TableError::Txn(e) => e.code(),
            TableError::Definition { .. } | TableError::Row { .. } | TableError::Value(_) => {
                Code::InvalidArgument
            }
            TableError::NotNull { .. } => Code::NotNullViolation,
            TableError::Unique { .. } => Code::UniqueViolation,
            TableError::Decode(_) => Code::EncodingInvalid,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            TableError::Txn(e) => e.fields(out),
            TableError::NotNull { column } => out.push(Field::new("column", column.clone())),
            TableError::Unique { index: Some(i) } => out.push(Field::new("index", *i as u64)),
            TableError::Decode(e) => {
                out.push(Field::new("offset", e.offset as u64));
                out.push(Field::new("field", e.field.to_string()));
            }
            _ => {}
        }
    }
}

impl From<TableError> for crossdb_diag::Error {
    fn from(e: TableError) -> crossdb_diag::Error {
        crossdb_diag::Error::from_diagnostic(e)
    }
}
