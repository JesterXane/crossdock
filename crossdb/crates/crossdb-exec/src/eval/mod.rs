//! Expressions: the scalar functions over DB 23 values that the compiled expressions call (DB 41 decisions 17
//! and 24).
//! - [`num`]: exact integer, decimal and float arithmetic, conversion and comparison;
//! - [`time`]: the session time zone, datetime arithmetic, `EXTRACT` and `AT TIME ZONE`;
//! - [`cast`]: the conversions of `CAST`;
//! - [`text`]: `LIKE` and the string functions;
//! - [`doc`]: SQL values to and from JSON, and the JSON constructors;
//! - [`expr`]: the compiler from IR expressions to programs, and the evaluator.

pub mod cast;
pub mod doc;
pub mod expr;
pub mod num;
pub mod text;
pub mod time;
