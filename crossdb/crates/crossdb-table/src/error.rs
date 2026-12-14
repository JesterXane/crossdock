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
    /// An edge names a node that does not exist, or a node that edges still name was deleted or re-keyed
    /// (`ForeignKeyViolation`, decision 237).
    ForeignKey { what: String },
    /// A row would repeat the primary key or a unique index's key (`UniqueViolation`). `index` is `None` for the
    /// primary key, else the index's position in the table.
    Unique { index: Option<usize> },
    /// A stored row or index entry does not decode (`EncodingInvalid`).
    Decode(DecodeError),
    /// A filtered index's filter failed on a row, so the write fails (decision 106). Its code is the filter
    /// error's own (for example `DivisionByZero`); `index` is the index's position in the table.
    Filter {
        index: usize,
        error: crossdb_diag::Error,
    },
    /// A path index's path failed on a row, or found an item it can't convert to its type, so the write fails
    /// (decision 201). Its code is the path error's own; `index` is the index's position in the table.
    Path {
        index: usize,
        error: crossdb_diag::Error,
    },
    /// A column's check refused a value, so the write fails (decision 210). Its code is the check's own (for a JSON
    /// Schema, `JsonSchemaViolation`).
    Check {
        column: String,
        error: crossdb_diag::Error,
    },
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
            TableError::ForeignKey { what } => write!(f, "{what}"),
            TableError::Unique { index: None } => {
                write!(f, "the table already holds a row with this primary key")
            }
            TableError::Unique { index: Some(i) } => {
                write!(f, "unique index {i} already holds this key")
            }
            TableError::Decode(e) => write!(f, "a stored row does not decode: {e}"),
            TableError::Filter { index, error } => {
                write!(f, "the filter of index {index} failed: {}", error.message())
            }
            TableError::Path { index, error } => {
                write!(f, "the path of index {index} failed: {}", error.message())
            }
            TableError::Check { column, error } => {
                write!(f, "column {column:?}: {}", error.message())
            }
        }
    }
}

impl std::error::Error for TableError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TableError::Txn(e) => Some(e),
            TableError::Value(e) => Some(e),
            TableError::Decode(e) => Some(e),
            TableError::Filter { error, .. }
            | TableError::Path { error, .. }
            | TableError::Check { error, .. } => Some(error),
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
            TableError::ForeignKey { .. } => Code::ForeignKeyViolation,
            TableError::Unique { .. } => Code::UniqueViolation,
            TableError::Decode(_) => Code::EncodingInvalid,
            TableError::Filter { error, .. }
            | TableError::Path { error, .. }
            | TableError::Check { error, .. } => error.code(),
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            TableError::Txn(e) => e.fields(out),
            TableError::NotNull { column } | TableError::Check { column, .. } => {
                out.push(Field::new("column", column.clone()))
            }
            TableError::Unique { index: Some(i) } => out.push(Field::new("index", *i as u64)),
            TableError::Decode(e) => {
                out.push(Field::new("offset", e.offset as u64));
                out.push(Field::new("field", e.field.to_string()));
            }
            TableError::Filter { index, .. } | TableError::Path { index, .. } => {
                out.push(Field::new("index", *index as u64))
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
