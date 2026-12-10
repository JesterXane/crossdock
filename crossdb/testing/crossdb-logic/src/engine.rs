//! What an engine under test, or a reference engine, offers the oracles.

use std::fmt;

use crate::ast::{Dialect, Printer, Statement};
use crate::value::Row;

/// An error from an engine: the statement was refused, or the engine could not be reached.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineError {
    pub message: String,
}

impl EngineError {
    pub fn new(message: impl Into<String>) -> EngineError {
        EngineError {
            message: message.into(),
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for EngineError {}

impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> EngineError {
        EngineError::new(format!("I/O: {e}"))
    }
}

/// An engine that runs the subset's statements.
pub trait Engine {
    /// The name used in reports and `logic.mismatch` events: `tiny`, `sqlite`, `postgres`, later `crossdb`.
    fn name(&self) -> &str;

    /// The dialect the engine reads, for reports.
    fn dialect(&self) -> Dialect;

    /// Runs one statement; a query returns its rows, other statements return none.
    fn execute(&mut self, stmt: &Statement) -> Result<Vec<Row>, EngineError>;

    /// Drops every table, so the next test case starts empty.
    fn reset(&mut self) -> Result<(), EngineError>;

    /// The statement's text in this engine's dialect.
    fn text(&self, stmt: &Statement) -> String {
        Printer::new(self.dialect()).statement(stmt)
    }
}
