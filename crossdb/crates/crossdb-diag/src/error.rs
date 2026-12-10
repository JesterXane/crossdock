//! The engine-boundary error (DB 11 design decision 13).
//!
//! Crates keep their own precise error enums for their own logic. Each implements [`Diagnostic`], which gives its
//! registry [`Code`] and its structured fields. At an engine boundary (the C ABI, the wire, a public engine call) it
//! becomes an [`Error`]: code, message, fields, optional source and the trace id of the operation that failed.

use std::fmt;
use std::io;

use crate::codes::Code;
use crate::trace::TraceContext;

/// A field value: the subset of OTLP's `AnyValue` that errors and telemetry use.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    I64(i64),
    U64(u64),
    F64(f64),
    Bool(bool),
    Bytes(Vec<u8>),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Str(s) => f.write_str(s),
            Value::I64(v) => write!(f, "{v}"),
            Value::U64(v) => write!(f, "{v}"),
            Value::F64(v) => write!(f, "{v}"),
            Value::Bool(v) => write!(f, "{v}"),
            Value::Bytes(b) => {
                for byte in b {
                    write!(f, "{byte:02x}")?;
                }
                Ok(())
            }
        }
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Value {
        Value::Str(v.to_string())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Value {
        Value::Str(v)
    }
}
impl From<u64> for Value {
    fn from(v: u64) -> Value {
        Value::U64(v)
    }
}
impl From<u32> for Value {
    fn from(v: u32) -> Value {
        Value::U64(v.into())
    }
}
impl From<usize> for Value {
    fn from(v: usize) -> Value {
        Value::U64(v as u64)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Value {
        Value::I64(v)
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Value {
        Value::F64(v)
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Value {
        Value::Bool(v)
    }
}

/// A named field of an error or a telemetry signal.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub key: &'static str,
    pub value: Value,
}

impl Field {
    pub fn new(key: &'static str, value: impl Into<Value>) -> Field {
        Field {
            key,
            value: value.into(),
        }
    }
}

/// Implemented by every crate's error enum: its registry code and its structured fields.
pub trait Diagnostic: fmt::Display {
    /// The registry code for this error.
    fn code(&self) -> Code;

    /// The error's structured fields (for example a page id or a byte offset), appended to `out`.
    fn fields(&self, out: &mut Vec<Field>) {
        let _ = out;
    }
}

/// An error at an engine boundary.
pub struct Error {
    code: Code,
    message: String,
    fields: Vec<Field>,
    source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
    trace: Option<TraceContext>,
}

impl Error {
    /// An error with a code and a message.
    pub fn new(code: Code, message: impl Into<String>) -> Error {
        Error {
            code,
            message: message.into(),
            fields: Vec::new(),
            source: None,
            trace: None,
        }
    }

    /// The boundary error for a crate's error: its code, its `Display` text as the message, its fields, and the
    /// error itself as the source.
    pub fn from_diagnostic<D>(d: D) -> Error
    where
        D: Diagnostic + std::error::Error + Send + Sync + 'static,
    {
        let mut fields = Vec::new();
        d.fields(&mut fields);
        Error {
            code: d.code(),
            message: d.to_string(),
            fields,
            source: Some(Box::new(d)),
            trace: None,
        }
    }

    /// Adds a field.
    pub fn with_field(mut self, key: &'static str, value: impl Into<Value>) -> Error {
        self.fields.push(Field::new(key, value));
        self
    }

    /// Sets the source.
    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Error {
        self.source = Some(Box::new(source));
        self
    }

    /// Records the trace context of the operation that failed.
    pub fn with_trace(mut self, trace: TraceContext) -> Error {
        self.trace = Some(trace);
        self
    }

    pub fn code(&self) -> Code {
        self.code
    }

    pub fn sqlstate(&self) -> &'static str {
        self.code.sqlstate()
    }

    pub fn transient(&self) -> bool {
        self.code.transient()
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    pub fn trace(&self) -> Option<&TraceContext> {
        self.trace.as_ref()
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Error")
            .field("code", &self.code)
            .field("message", &self.message)
            .field("fields", &self.fields)
            .field("source", &self.source)
            .field("trace", &self.trace)
            .finish()
    }
}

impl fmt::Display for Error {
    /// `<Name> (<SQLSTATE>): <message>`, then ` [key=value ...]` when there are fields.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}): {}",
            self.code.name(),
            self.code.sqlstate(),
            self.message
        )?;
        if !self.fields.is_empty() {
            f.write_str(" [")?;
            for (i, field) in self.fields.iter().enumerate() {
                if i > 0 {
                    f.write_str(" ")?;
                }
                write!(f, "{}={}", field.key, field.value)?;
            }
            f.write_str("]")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|s| s as &(dyn std::error::Error + 'static))
    }
}

/// The code for an operating-system I/O error: a full volume and an allocation failure have their own codes.
pub fn io_code(e: &io::Error) -> Code {
    match e.kind() {
        io::ErrorKind::StorageFull => Code::DiskFull,
        io::ErrorKind::OutOfMemory => Code::OutOfMemory,
        _ => Code::IoError,
    }
}

impl Diagnostic for io::Error {
    fn code(&self) -> Code {
        io_code(self)
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if let Some(os) = self.raw_os_error() {
            out.push(Field::new("os_error", i64::from(os)));
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::from_diagnostic(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct PageBad {
        page: u64,
    }
    impl fmt::Display for PageBad {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "page {} failed its checksum", self.page)
        }
    }
    impl std::error::Error for PageBad {}
    impl Diagnostic for PageBad {
        fn code(&self) -> Code {
            Code::PageChecksumMismatch
        }
        fn fields(&self, out: &mut Vec<Field>) {
            out.push(Field::new("page", self.page));
        }
    }

    #[test]
    fn a_crate_error_becomes_a_boundary_error_with_its_code_fields_and_source() {
        let e = Error::from_diagnostic(PageBad { page: 7 });
        assert_eq!(e.code(), Code::PageChecksumMismatch);
        assert_eq!(e.sqlstate(), "XX001");
        assert!(!e.transient());
        assert_eq!(e.fields(), &[Field::new("page", 7u64)]);
        assert_eq!(
            e.to_string(),
            "PageChecksumMismatch (XX001): page 7 failed its checksum [page=7]"
        );
        let source = std::error::Error::source(&e).unwrap();
        assert_eq!(source.to_string(), "page 7 failed its checksum");
    }

    #[test]
    fn io_errors_get_disk_full_out_of_memory_or_io_error() {
        let full: Error = io::Error::from(io::ErrorKind::StorageFull).into();
        assert_eq!(full.code(), Code::DiskFull);
        let oom: Error = io::Error::from(io::ErrorKind::OutOfMemory).into();
        assert_eq!(oom.code(), Code::OutOfMemory);
        let other: Error = io::Error::from_raw_os_error(5).into();
        assert_eq!(other.code(), Code::IoError);
        assert_eq!(other.fields(), &[Field::new("os_error", 5i64)]);
    }

    #[test]
    fn transient_codes_say_so() {
        assert!(Error::new(Code::Deadlock, "victim").transient());
        assert!(Error::new(Code::SerializationFailure, "retry").transient());
        assert!(!Error::new(Code::UniqueViolation, "dup").transient());
    }

    #[test]
    fn every_code_has_a_unique_name_that_round_trips() {
        let mut names = std::collections::BTreeSet::new();
        for &c in Code::ALL {
            assert!(names.insert(c.name()), "{} twice", c.name());
            assert_eq!(Code::from_name(c.name()), Some(c));
            assert_eq!(c.sqlstate().len(), 5);
        }
        assert_eq!(Code::from_name("NoSuchCode"), None);
    }
}
