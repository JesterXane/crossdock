//! CrossDB query: the expression evaluator over DB 37's logical IR (DB 18, JAM-745, decisions 100–116).
//!
//! [`Evaluator`] computes one IR expression over one row of [`Bindings`]. [`IrFilter`] wraps a predicate as the
//! `crossdb-table` [`RowFilter`](crossdb_table::RowFilter) that a filtered index calls on every write (decision 103).
//!
//! What it runs today: columns, parameters, literals and `CAST` between the numeric types, `BOOLEAN` and text;
//! three-valued logic; comparisons, `IS [NOT] NULL`, `IS [NOT] DISTINCT FROM`, `IN`, `BETWEEN [SYMMETRIC]`;
//! arithmetic on every numeric type; `||`; `CASE`, `COALESCE`, `NULLIF`, `GREATEST`, `LEAST`; `ROW` and `ARRAY`
//! constructors; and the math functions of `grammar/functions-1.txt`. The text, date and time, regular-expression,
//! JSON and graph functions and the aggregates and windows return `FeatureNotSupported` until they are built.
//! Layer: query.
#![forbid(unsafe_code)]

mod big;
mod cast;
pub mod error;
pub mod eval;
pub mod filter;
pub mod math;
pub mod num;

pub use error::{EvalError, Unsupported};
pub use eval::{Bindings, Datum, Evaluator, NoBindings, RowBindings};
pub use filter::{IrFilter, check_filter};
