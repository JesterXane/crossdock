//! Run-time errors: the `run` stage of the CrossQL error catalogue (`crossdb-crossql/grammar/errors-1.txt`; wiki
//! CrossDB-CrossQL-Reference, "Error catalogue"), plus the executor's own `CQ-EXEC` codes.

use std::fmt;

use crossdb_ir::{ColId, ExprId, NodeId};

/// Why a query stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecError {
    /// A catalogue code (`CQ-RUN-0001`), or `XX000` for an internal error.
    pub code: &'static str,
    pub sqlstate: &'static str,
    pub message: String,
    /// What in the IR raised it, when the executor knows (JAM-1057 decision 25dc): the caller turns it into a
    /// span of the statement's text through lowering's span map.
    pub at: Option<At>,
}

/// The IR item a run-time error is about (JAM-1057 decision 25dc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
    /// The expression whose evaluation failed: the innermost one.
    Expr(ExprId),
    /// The aggregate or window call that defines this column.
    Agg(ColId),
    /// The operator that failed, such as an `Assert`, or a `Merge`'s source.
    Node(NodeId),
    /// Row `row` of a `Values` node: the row a change refused.
    Row { node: NodeId, row: usize },
    /// Cell `col` of row `row` of a `Values` node: the value a column refused.
    Cell {
        node: NodeId,
        row: usize,
        col: usize,
    },
    /// The `k`-th row a table write was given, updates first, then inserts: a key the row store refused. The
    /// executor turns it into the `Values` row it came from, where it knows one.
    Changed(usize),
}

impl ExecError {
    /// The error, about `at` unless it already names something more precise.
    pub fn at(mut self, at: At) -> ExecError {
        if self.at.is_none() {
            self.at = Some(at);
        }
        self
    }
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.code, self.sqlstate, self.message)
    }
}

impl std::error::Error for ExecError {}

impl From<crossdb_jsonpath::PathError> for ExecError {
    /// The path crate's codes are the catalogue's, so they carry over unchanged.
    fn from(e: crossdb_jsonpath::PathError) -> ExecError {
        ExecError {
            code: e.code,
            sqlstate: e.sqlstate,
            message: e.message,
            at: None,
        }
    }
}

macro_rules! codes {
    ($( $(#[$m:meta])* $fn:ident = $code:literal, $state:literal; )+) => {
        impl ExecError {
            $(
                $(#[$m])*
                pub fn $fn(message: impl Into<String>) -> ExecError {
                    ExecError { code: $code, sqlstate: $state, message: message.into(), at: None }
                }
            )+
        }

        /// Every code this crate raises, with its SQLSTATE (checked against the catalogue by a test).
        pub const CODES: &[(&str, &str)] = &[$(($code, $state)),+];
    };
}

codes! {
    /// A bug: an invariant the executor relies on doesn't hold.
    internal = "XX000", "XX000";
    doc_member = "CQ-DOC-0001", "2203A";
    doc_subscript = "CQ-DOC-0002", "22033";
    doc_many = "CQ-DOC-0003", "22034";
    doc_not_scalar = "CQ-DOC-0004", "2203F";
    doc_convert = "CQ-DOC-0005", "2203G";
    /// `ERROR ON EMPTY`: the SQL/JSON path found no item.
    /// The query was cancelled, or its deadline passed.
    cancelled = "CQ-EXEC-0001", "57014";
    /// The query needs more memory than its grant gives, and the operator can't spill.
    out_of_memory = "CQ-EXEC-0002", "53200";
    /// The plan has an operator the executor doesn't run yet.
    not_supported = "CQ-EXEC-0003", "0A000";
    /// A spill file couldn't be written or read back.
    spill_io = "CQ-EXEC-0004", "58030";
    /// A regular expression uses a back-reference, which the linear-time engine refuses (decision 30).
    regex_backref = "CQ-EXEC-0005", "0A000";
    hier_negative_depth = "CQ-HIER-0002", "22023";
    json_duplicate_key = "CQ-JSON-0001", "22030";
    json_invalid = "CQ-JSON-0002", "22032";
    /// The SQL/JSON path text isn't valid.
    /// A `strict` SQL/JSON path found an item of the wrong type, or the path's item method can't apply.
    param_missing = "CQ-PARAM-0002", "42P02";
    assert_failed = "CQ-PIPE-0004", "P0004";
    division_by_zero = "CQ-RUN-0001", "22012";
    out_of_range = "CQ-RUN-0002", "22003";
    invalid_text = "CQ-RUN-0003", "22P02";
    invalid_datetime = "CQ-RUN-0004", "22007";
    datetime_field = "CQ-RUN-0005", "22008";
    invalid_regex = "CQ-RUN-0006", "2201B";
    like_escape = "CQ-RUN-0007", "22025";
    scalar_many_rows = "CQ-RUN-0008", "21000";
    /// LN, LOG or LOG10 of zero or a negative number.
    invalid_log = "CQ-RUN-0009", "2201E";
    /// POWER of zero to a negative power, or of a negative number to a fractional power.
    invalid_power = "CQ-RUN-0010", "2201F";
    /// An argument outside the function's domain (SQRT of a negative, ACOS of 2, an unknown time zone, a
    /// negative LPAD length is not one: it gives '').
    invalid_argument = "CQ-RUN-0011", "22023";
    /// NTILE's argument is zero or negative.
    invalid_ntile = "CQ-RUN-0012", "22014";
    /// NTH_VALUE's, LAG's or LEAD's offset is zero or negative where it must be positive.
    invalid_nth = "CQ-RUN-0013", "22016";
    /// A PERCENTILE fraction outside 0 to 1.
    invalid_percentile = "CQ-RUN-0014", "22003";
    /// A value too long for its type, or a string function's result too long.
    too_long = "CQ-RUN-0015", "22001";
    /// LIMIT or OFFSET is negative.
    invalid_limit = "CQ-RUN-0016", "2201W";
    /// The TABLESAMPLE percentage is outside 0 to 100.
    invalid_sample = "CQ-RUN-0017", "2202H";
    /// A window frame's PRECEDING or FOLLOWING offset is negative (DB 41 decision 56).
    negative_frame_offset = "CQ-RUN-0018", "22013";
    /// A window frame's PRECEDING or FOLLOWING offset is NULL (DB 41 decision 57).
    null_frame_offset = "CQ-RUN-0019", "22004";
    /// `AFTER MATCH SKIP TO` names a variable that maps no row of the match, or the match's first row (DB 41
    /// decision 59).
    skip_failed = "CQ-RUN-0020", "22000";
    /// An ECMA-262 regular expression's backtracking matcher used up its step budget (DB 18 decision 222).
    regex_budget = "CQ-RUN-0021", "54001";
    /// A path search count (`ANY k`, `SHORTEST k`) is negative or NULL (DB 18 decision 249).
    path_count = "CQ-RUN-0022", "22023";
    /// A JSON Schema isn't valid: it fails its meta-schema, names an unknown `$schema` or reference, or loops while
    /// evaluating (DB 18 decision 225).
    invalid_json_schema = "CQ-DDL-0006", "42P17";
    /// A NOT NULL column would get a null.
    not_null_violation = "CQ-DML-0002", "23502";
    /// A primary or unique key would be duplicated.
    unique_violation = "CQ-DML-0003", "23505";
    /// A foreign key would reference no row, or a referenced row would be removed.
    foreign_key_violation = "CQ-DML-0004", "23503";
    /// A CHECK constraint would be false.
    check_violation = "CQ-DML-0005", "23514";
    /// A document doesn't match the JSON Schema its column declares (DB 18 decision 223).
    json_schema_violation = "CQ-DML-0009", "23514";
    /// MERGE matched one target row with more than one source row.
    merge_many = "CQ-DML-0006", "21000";
    /// An identity column `GENERATED ALWAYS` or a generated column was given a value.
    generated_assigned = "CQ-DML-0007", "428C9";
    /// One statement would change the same row more than once (an UPDATE whose source matches a row twice).
    changed_twice = "CQ-DML-0008", "21000";
}

impl From<crossdb_types::error::ValueError> for ExecError {
    fn from(e: crossdb_types::error::ValueError) -> ExecError {
        use crossdb_types::error::ValueError as V;
        match &e {
            V::Parse { .. } => ExecError::invalid_text(e.to_string()),
            V::DivisionByZero => ExecError::division_by_zero(e.to_string()),
            V::TypeMismatch { .. } => ExecError::internal(e.to_string()),
            _ => ExecError::out_of_range(e.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, ExecError>;

#[cfg(test)]
mod tests {
    use super::CODES;

    #[test]
    fn every_code_is_in_the_catalogue_as_a_run_error() {
        let cat = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../crossdb-crossql/grammar/errors-1.txt"
        ));
        // The path crate's codes reach callers as the executor's, so they are checked here too.
        let all = CODES.iter().chain(crossdb_jsonpath::CODES.iter());
        for (code, state) in all.filter(|(c, _)| *c != "XX000") {
            let line = cat
                .lines()
                .find(|l| l.split_whitespace().next() == Some(code))
                .unwrap_or_else(|| panic!("{code} isn't in errors-1.txt"));
            let f: Vec<&str> = line.split_whitespace().collect();
            assert_eq!(f[1], *state, "{code}");
            // CQ-JSON-0003 is caught at bind for an index's path (DB 18 decision 285) and still raised at run for a
            // path given as a value; the catalogue lists one stage, the first.
            let stage = if *code == "CQ-JSON-0003" {
                "bind"
            } else {
                "run"
            };
            assert_eq!(f[2], stage, "{code}");
        }
    }
}
