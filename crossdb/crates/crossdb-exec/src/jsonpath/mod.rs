//! The SQL/JSON path language (ISO/IEC 9075-2; DB 41 decisions 31 and 41–49): the standard's syntax and item
//! methods only, in lax and strict modes, over DOCUMENT values.

pub mod eval;
pub mod num;
pub mod parse;
pub mod template;
