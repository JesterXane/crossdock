//! Failures and error records (wiki CrossDB-C-ABI, "Errors").
//!
//! A [`Failure`] is what a call failed with: its status, its DB 11 code, its SQLSTATE, its message, and for a CrossQL
//! error the CrossQL code and span. An [`ErrorRecord`] keeps the last failure of a handle and lays it out as a
//! `crossdb_error_info` whose pointers point into the record.

use crossdb_diag::{Code, TraceContext};

use crate::abi::{
    CROSSDB_ERROR, CROSSDB_INVALID_ARGUMENT, CROSSDB_MISUSE, CROSSDB_OK, CROSSDB_POISONED,
    crossdb_error_field, crossdb_error_info,
};

/// The CrossQL part of a failure: its catalogue code, its span as 1-based lines and columns, and (since C ABI 1.1)
/// the pipe step that holds the span's start and the code's model (JAM-1057 decisions 10, 25cd and 25ce).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossQlDetail {
    pub code: &'static str,
    pub start_line: u32,
    pub start_column: u32,
    pub end_line: u32,
    pub end_column: u32,
    /// 0 for no step.
    pub pipe_step: u32,
    /// The step's name; empty for none.
    pub pipe_step_keyword: &'static str,
    /// Empty for none.
    pub model: &'static str,
}

/// Why a call failed.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub status: i32,
    pub code: Code,
    /// Five ASCII characters.
    pub sqlstate: &'static str,
    pub message: String,
    pub crossql: Option<Box<CrossQlDetail>>,
    /// Key-value details, in order.
    pub fields: Vec<(String, String)>,
    pub transient: bool,
    pub trace: Option<Box<TraceContext>>,
}

impl Failure {
    /// A failure with `status` and `code`, whose SQLSTATE and transient flag come from the registry.
    pub fn new(status: i32, code: Code, message: impl Into<String>) -> Failure {
        Failure {
            status,
            code,
            sqlstate: code.sqlstate(),
            message: message.into(),
            crossql: None,
            fields: Vec::new(),
            transient: code.transient(),
            trace: None,
        }
    }

    /// `CROSSDB_INVALID_ARGUMENT` with `InvalidArgument`.
    pub fn invalid(message: impl Into<String>) -> Failure {
        Failure::new(CROSSDB_INVALID_ARGUMENT, Code::InvalidArgument, message)
    }

    /// `CROSSDB_ERROR` with `InvalidArgument`: the engine refused a value (a bad parameter, a bad command argument).
    pub fn refused(message: impl Into<String>) -> Failure {
        Failure::new(CROSSDB_ERROR, Code::InvalidArgument, message)
    }

    /// `CROSSDB_MISUSE` with `AbiMisuse`.
    pub fn misuse(message: impl Into<String>) -> Failure {
        Failure::new(CROSSDB_MISUSE, Code::AbiMisuse, message)
    }

    /// `CROSSDB_ERROR` with `FeatureNotSupported`.
    pub fn unsupported(message: impl Into<String>) -> Failure {
        Failure::new(CROSSDB_ERROR, Code::FeatureNotSupported, message)
    }

    /// `CROSSDB_POISONED` with `ConnectionPoisoned` or `DatabasePoisoned`.
    pub fn poisoned(database: bool, reason: &str) -> Failure {
        let (code, what) = if database {
            (
                Code::DatabasePoisoned,
                "the database handle is poisoned by an earlier panic in shared engine code",
            )
        } else {
            (
                Code::ConnectionPoisoned,
                "the connection is poisoned by an earlier panic in its code",
            )
        };
        Failure::new(
            CROSSDB_POISONED,
            code,
            format!("{what} ({reason}); only freeing it works"),
        )
    }

    /// A DB 11 boundary error, with its code, message and fields.
    pub fn from_diag(status: i32, e: &crossdb_diag::Error) -> Failure {
        let mut f = Failure::new(status, e.code(), e.message());
        f.fields = e
            .fields()
            .iter()
            .map(|fd| (fd.key.to_string(), fd.value.to_string()))
            .collect();
        f.trace = e.trace().copied().map(Box::new);
        f
    }

    /// A CrossQL refusal: code `CrossQlError`, the CrossQL code's own SQLSTATE, and its span located in `src`
    /// (decision 41).
    pub fn crossql(
        code: &'static str,
        sqlstate: &'static str,
        message: impl Into<String>,
        src: &str,
        span: crossdb_crossql::span::Span,
    ) -> Failure {
        let index = crossdb_crossql::span::LineIndex::new(src);
        let start = index.line_col(span.start);
        let end = index.line_col(span.end);
        let step = crossdb_crossql::locate::pipe_step_at(src, span.start);
        let mut f = Failure::new(CROSSDB_ERROR, Code::CrossQlError, message);
        f.sqlstate = sqlstate;
        f.crossql = Some(Box::new(CrossQlDetail {
            code,
            start_line: start.line,
            start_column: start.column,
            end_line: end.line,
            end_column: end.column,
            pipe_step: step.map_or(0, |s| s.index),
            pipe_step_keyword: step.map_or("", |s| s.name),
            model: crossdb_crossql::locate::model_of(code).unwrap_or(""),
        }));
        f
    }

    /// Adds a key-value detail.
    pub fn field(mut self, key: &str, value: impl ToString) -> Failure {
        self.fields.push((key.to_string(), value.to_string()));
        self
    }

    /// Attaches the call's trace context.
    pub fn traced(mut self, trace: Option<TraceContext>) -> Failure {
        if self.trace.is_none() {
            self.trace = trace.map(Box::new);
        }
        self
    }
}

/// A handle's last failure, laid out for `crossdb_error_info`.
#[derive(Default)]
pub struct ErrorRecord {
    failure: Option<Failure>,
    fields: Vec<crossdb_error_field>,
}

// SAFETY: the raw pointers in `fields` point into the strings of `failure`, which the record owns and never changes
// while they exist; they are only read through `&self`. Moving the record to another thread moves the strings with
// it (their heap buffers do not move).
unsafe impl Send for ErrorRecord {}

impl ErrorRecord {
    /// Keeps `failure` (`None` after a successful call).
    pub fn set(&mut self, failure: Option<Failure>) {
        self.fields.clear();
        if let Some(f) = &failure {
            self.fields = f
                .fields
                .iter()
                .map(|(k, v)| crossdb_error_field {
                    key: k.as_ptr(),
                    key_len: k.len() as u64,
                    value: v.as_ptr(),
                    value_len: v.len() as u64,
                })
                .collect();
        }
        self.failure = failure;
    }

    pub fn failure(&self) -> Option<&Failure> {
        self.failure.as_ref()
    }

    /// The record as a `crossdb_error_info`, whose pointers stay valid until the record changes or is dropped.
    pub fn info(&self) -> crossdb_error_info {
        let mut info = crossdb_error_info::zeroed();
        info.size = size_of::<crossdb_error_info>() as u32;
        let empty: &'static str = "";
        info.code = empty.as_ptr();
        info.message = empty.as_ptr();
        info.pipe_step_keyword = empty.as_ptr();
        info.model = empty.as_ptr();
        let Some(f) = &self.failure else {
            info.status = CROSSDB_OK;
            return info;
        };
        info.status = f.status;
        info.sqlstate[..5].copy_from_slice(&f.sqlstate.as_bytes()[..5]);
        let name = f.code.name();
        info.code = name.as_ptr();
        info.code_len = name.len() as u64;
        info.message = f.message.as_ptr();
        info.message_len = f.message.len() as u64;
        if let Some(c) = &f.crossql {
            info.crossql_code = c.code.as_ptr();
            info.crossql_code_len = c.code.len() as u64;
            info.span_start_line = c.start_line;
            info.span_start_column = c.start_column;
            info.span_end_line = c.end_line;
            info.span_end_column = c.end_column;
            info.pipe_step = c.pipe_step;
            info.pipe_step_keyword = c.pipe_step_keyword.as_ptr();
            info.pipe_step_keyword_len = c.pipe_step_keyword.len() as u64;
            info.model = c.model.as_ptr();
            info.model_len = c.model.len() as u64;
        }
        if !self.fields.is_empty() {
            info.fields = self.fields.as_ptr();
            info.field_count = self.fields.len() as u32;
        }
        info.transient = u32::from(f.transient);
        info
    }
}

/// The text of a panic's payload.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "a panic with a non-text payload".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_lays_out_its_failure() {
        let mut r = ErrorRecord::default();
        assert_eq!(r.info().status, CROSSDB_OK);
        assert_eq!(r.info().code_len, 0);
        r.set(Some(Failure::misuse("two threads").field("pid", 7)));
        let info = r.info();
        assert_eq!(info.status, CROSSDB_MISUSE);
        assert_eq!(&info.sqlstate, b"55000\0\0\0");
        assert_eq!(info.code_len, "AbiMisuse".len() as u64);
        assert_eq!(info.field_count, 1);
        assert_eq!(info.transient, 0);
    }

    #[test]
    fn a_crossql_failure_has_its_own_sqlstate_and_a_located_span() {
        let src = "SELECT\n  1 +";
        let f = Failure::crossql(
            "CQ-SYN-0001",
            "42601",
            "x",
            src,
            crossdb_crossql::span::Span::new(9, 12),
        );
        assert_eq!(f.code, Code::CrossQlError);
        assert_eq!(f.sqlstate, "42601");
        let c = f.crossql.expect("detail");
        assert_eq!(
            (c.start_line, c.start_column, c.end_line, c.end_column),
            (2, 3, 2, 6)
        );
    }
}
