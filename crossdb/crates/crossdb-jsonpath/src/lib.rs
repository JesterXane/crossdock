//! The SQL/JSON path language's parser (ISO/IEC 9075-2; DB 41 decisions 31 and 41–49), with its exact decimal
//! numbers and its datetime templates. The binder checks a path index's path with it, the planner reads the paths of
//! `JSON_EXISTS` predicates with it, and the executor evaluates the paths it parses (DB 18 decision 283).
#![forbid(unsafe_code)]

use std::fmt;

pub mod index;
pub mod num;
pub mod parse;
pub mod template;

/// Why a path, a number or a datetime template was refused: a code of the CrossQL error catalogue
/// (`crossdb-crossql/grammar/errors-1.txt`) with its SQLSTATE. The executor turns it into its own error unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathError {
    pub code: &'static str,
    pub sqlstate: &'static str,
    pub message: String,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.code, self.sqlstate, self.message)
    }
}

impl std::error::Error for PathError {}

pub type Result<T> = std::result::Result<T, PathError>;

macro_rules! codes {
    ($( $(#[$m:meta])* $fn:ident = $code:literal, $state:literal; )+) => {
        impl PathError {
            $(
                $(#[$m])*
                pub fn $fn(message: impl Into<String>) -> PathError {
                    PathError { code: $code, sqlstate: $state, message: message.into() }
                }
            )+
        }

        /// Every code this crate raises, with its SQLSTATE.
        pub const CODES: &[(&str, &str)] = &[$(($code, $state)),+];
    };
}

codes! {
    /// The SQL/JSON path text isn't valid.
    json_path_invalid = "CQ-JSON-0003", "42601";
    division_by_zero = "CQ-RUN-0001", "22012";
    out_of_range = "CQ-RUN-0002", "22003";
    invalid_datetime = "CQ-RUN-0004", "22007";
    datetime_field = "CQ-RUN-0005", "22008";
    /// A `like_regex` pattern or its flags aren't valid.
    invalid_regex = "CQ-RUN-0006", "2201B";
}
