//! Expressions: the scalar functions over DB 23 values that the compiled expressions call (DB 41 decisions 17
//! and 24).
//! - [`num`]: exact integer, decimal and float arithmetic, conversion and comparison;
//! - [`time`]: the session time zone, datetime arithmetic, `EXTRACT` and `AT TIME ZONE`;
//! - [`cast`]: the conversions of `CAST`;
//! - [`text`]: `LIKE` and the string functions.

pub mod cast;
pub mod num;
pub mod text;
pub mod time;
