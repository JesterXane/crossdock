//! Typed errors (DB 23). DB 23b (JAM-1024) maps them into DB 11's error model and telemetry.

use std::fmt;

/// A value that can't be made: text that doesn't parse, a value out of its type's range, or arithmetic that can't
/// give an exact result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueError {
    /// `text` is not a valid literal of type `ty`; `reason` says why.
    Parse {
        ty: &'static str,
        text: String,
        reason: &'static str,
    },
    /// The value is outside type `ty`'s range.
    OutOfRange {
        ty: &'static str,
        reason: &'static str,
    },
    /// Arithmetic overflowed the type.
    Overflow { ty: &'static str },
    /// Division by zero.
    DivisionByZero,
    /// The exact result needs rounding, and the operation was asked to be exact.
    Inexact { ty: &'static str },
    /// The operation does not apply to these types.
    TypeMismatch { expected: String, found: String },
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ValueError::Parse { ty, text, reason } => {
                write!(f, "invalid {ty} literal {text:?}: {reason}")
            }
            ValueError::OutOfRange { ty, reason } => write!(f, "{ty} out of range: {reason}"),
            ValueError::Overflow { ty } => write!(f, "{ty} overflow"),
            ValueError::DivisionByZero => write!(f, "division by zero"),
            ValueError::Inexact { ty } => write!(f, "{ty} result is not exact"),
            ValueError::TypeMismatch { expected, found } => {
                write!(f, "expected {expected}, found {found}")
            }
        }
    }
}

impl std::error::Error for ValueError {}

/// Bytes that are not a valid encoding: the offset of the bad byte (counted from the start of the input the caller
/// gave), the field it belongs to, and the problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    pub offset: usize,
    pub field: &'static str,
    pub problem: String,
}

impl DecodeError {
    pub fn new(offset: usize, field: &'static str, problem: impl Into<String>) -> DecodeError {
        DecodeError {
            offset,
            field,
            problem: problem.into(),
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "offset {} ({}): {}",
            self.offset, self.field, self.problem
        )
    }
}

impl std::error::Error for DecodeError {}
