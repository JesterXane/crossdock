//! The evaluator's errors (DB 18 decisions 106, 111 and 115). Each run error carries the CrossQL catalogue code
//! (`grammar/errors-1.txt`, stage `run`) as its `cq` field, and its registry code has the same SQLSTATE.

use crossdb_diag::{Code, Diagnostic, Field};
use crossdb_types::ValueError;
use std::fmt;

/// Why an expression can't be evaluated here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsupported {
    /// The evaluator does not implement it yet.
    NotBuilt,
    /// It is code under CLAUDE.md rule 19 (regular expressions, dates, times and time zones, Unicode collation,
    /// case mapping and text, JSON parsing) that does not ship until DB 18a meets that rule (decision 107).
    Rule19,
    /// Its result depends on when or where it runs (`CURRENT_TIMESTAMP`, …), so a stored filter can't use it.
    NotDeterministic,
}

/// An evaluation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalError {
    /// CQ-RUN-0001, 22012.
    DivisionByZero,
    /// CQ-RUN-0002, 22003: a number out of its type's range, or a float operation that overflowed or underflowed.
    OutOfRange { ty: String, reason: String },
    /// CQ-RUN-0003, 22P02.
    InvalidText {
        ty: String,
        text: String,
        reason: String,
    },
    /// CQ-RUN-0004, 22007.
    InvalidDatetime {
        ty: String,
        text: String,
        reason: String,
    },
    /// CQ-RUN-0005, 22008.
    DatetimeOverflow { ty: String, reason: String },
    /// CQ-RUN-0009, 2201E.
    Logarithm { reason: &'static str },
    /// CQ-RUN-0010, 2201F.
    Power { reason: &'static str },
    /// 0A000: the expression uses something this evaluator can't run, and why.
    Unsupported { what: String, why: Unsupported },
    /// 22023: a column or parameter the expression reads was not given, or an expression is not a predicate.
    Unbound { what: String },
    /// XX000: the IR holds a shape the binder never produces (for example `add` on two texts).
    Invalid { reason: String },
}

impl EvalError {
    pub(crate) fn out_of_range(ty: impl fmt::Display, reason: impl Into<String>) -> EvalError {
        EvalError::OutOfRange {
            ty: ty.to_string(),
            reason: reason.into(),
        }
    }

    pub(crate) fn invalid(reason: impl Into<String>) -> EvalError {
        EvalError::Invalid {
            reason: reason.into(),
        }
    }

    pub(crate) fn not_built(what: impl Into<String>) -> EvalError {
        EvalError::Unsupported {
            what: what.into(),
            why: Unsupported::NotBuilt,
        }
    }

    /// A [`ValueError`] from arithmetic or a conversion to `ty`.
    pub(crate) fn from_value(e: ValueError, ty: impl fmt::Display) -> EvalError {
        match e {
            ValueError::DivisionByZero => EvalError::DivisionByZero,
            ValueError::Parse { text, reason, .. } => EvalError::InvalidText {
                ty: ty.to_string(),
                text,
                reason: reason.to_string(),
            },
            other => EvalError::out_of_range(ty, other.to_string()),
        }
    }

    /// The CrossQL catalogue code, for the run errors.
    pub fn cq_code(&self) -> Option<&'static str> {
        Some(match self {
            EvalError::DivisionByZero => "CQ-RUN-0001",
            EvalError::OutOfRange { .. } => "CQ-RUN-0002",
            EvalError::InvalidText { .. } => "CQ-RUN-0003",
            EvalError::InvalidDatetime { .. } => "CQ-RUN-0004",
            EvalError::DatetimeOverflow { .. } => "CQ-RUN-0005",
            EvalError::Logarithm { .. } => "CQ-RUN-0009",
            EvalError::Power { .. } => "CQ-RUN-0010",
            _ => return None,
        })
    }

    /// The error at the engine boundary.
    pub fn to_diag(&self) -> crossdb_diag::Error {
        crossdb_diag::Error::from_diagnostic(self.clone())
    }
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EvalError::DivisionByZero => write!(f, "division by zero"),
            EvalError::OutOfRange { ty, reason } => write!(f, "{ty} out of range: {reason}"),
            EvalError::InvalidText { ty, text, reason } => {
                write!(f, "invalid {ty} text {text:?}: {reason}")
            }
            EvalError::InvalidDatetime { ty, text, reason } => {
                write!(f, "invalid {ty} text {text:?}: {reason}")
            }
            EvalError::DatetimeOverflow { ty, reason } => {
                write!(f, "{ty} field out of range: {reason}")
            }
            EvalError::Logarithm { reason } | EvalError::Power { reason } => f.write_str(reason),
            EvalError::Unsupported { what, why } => match why {
                Unsupported::NotBuilt => write!(f, "{what} is not built yet"),
                Unsupported::Rule19 => {
                    write!(f, "{what} is rule 19 code that does not ship until DB 18a")
                }
                Unsupported::NotDeterministic => {
                    write!(
                        f,
                        "{what} is not deterministic, so a stored filter can't use it"
                    )
                }
            },
            EvalError::Unbound { what } => write!(f, "{what} was not given"),
            EvalError::Invalid { reason } => write!(f, "invalid expression: {reason}"),
        }
    }
}

impl std::error::Error for EvalError {}

impl Diagnostic for EvalError {
    fn code(&self) -> Code {
        match self {
            EvalError::DivisionByZero => Code::DivisionByZero,
            EvalError::OutOfRange { .. } => Code::NumericValueOutOfRange,
            EvalError::InvalidText { .. } => Code::InvalidTextRepresentation,
            EvalError::InvalidDatetime { .. } => Code::InvalidDatetimeFormat,
            EvalError::DatetimeOverflow { .. } => Code::DatetimeFieldOverflow,
            EvalError::Logarithm { .. } => Code::InvalidArgumentForLogarithm,
            EvalError::Power { .. } => Code::InvalidArgumentForPowerFunction,
            EvalError::Unsupported { .. } => Code::FeatureNotSupported,
            EvalError::Unbound { .. } => Code::InvalidArgument,
            EvalError::Invalid { .. } => Code::InternalError,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let Some(cq) = self.cq_code() {
            out.push(Field::new("cq", cq));
        }
        match self {
            EvalError::OutOfRange { ty, .. }
            | EvalError::InvalidText { ty, .. }
            | EvalError::InvalidDatetime { ty, .. }
            | EvalError::DatetimeOverflow { ty, .. } => out.push(Field::new("type", ty.clone())),
            EvalError::Unsupported { what, .. } => out.push(Field::new("feature", what.clone())),
            _ => {}
        }
    }
}
