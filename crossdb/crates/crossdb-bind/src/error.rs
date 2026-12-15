//! The errors the binder reports: the `bind` stage of the CrossQL 1 error catalogue (`crossdb-crossql`'s
//! `grammar/errors-1.txt`; wiki: CrossDB-CrossQL-Reference, "Error catalogue"), and `CQ-RUN-0002` for a numeric
//! literal no type can hold. A test checks every code, SQLSTATE and message against the catalogue.

use std::fmt;

use crossdb_crossql::span::{LineIndex, Span};

macro_rules! codes {
    ($($v:ident $code:literal $state:literal $model:literal $msg:literal;)*) => {
        /// A code the binder reports.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Code { $($v),* }

        impl Code {
            pub const ALL: &'static [Code] = &[$(Code::$v),*];

            /// The catalogue code, `CQ-<AREA>-<NNNN>`.
            pub fn as_str(self) -> &'static str { match self { $(Code::$v => $code),* } }
            pub fn sqlstate(self) -> &'static str { match self { $(Code::$v => $state),* } }
            /// The model the catalogue gives it: relational, graph, document, hierarchy, or `-`.
            pub fn model(self) -> &'static str { match self { $(Code::$v => $model),* } }
            pub fn catalogue_message(self) -> &'static str { match self { $(Code::$v => $msg),* } }
        }
    };
}

codes! {
    Auth0001 "CQ-AUTH-0001" "42501" "-" "the session isn't allowed this access to the object";
    Coll0001 "CQ-COLL-0001" "42P21" "-" "the operands have different explicit collations";
    Coll0002 "CQ-COLL-0002" "42P22" "-" "the operands have different implicit collations: add COLLATE";
    Coll0003 "CQ-COLL-0003" "42704" "-" "no collation has this name";
    Ddl0001 "CQ-DDL-0001" "42P07" "relational" "a table with this name already exists";
    Ddl0002 "CQ-DDL-0002" "42710" "-" "an index or graph with this name already exists";
    Ddl0004 "CQ-DDL-0004" "42P16" "relational" "ON COMMIT is only for a TEMPORARY table";
    Ddl0005 "CQ-DDL-0005" "42P16" "relational" "a column of the pipe's CREATE TABLE list isn't a column of its input";
    Ddl0006 "CQ-DDL-0006" "42P17" "document" "a JSON Schema isn't valid: it fails its meta-schema, names an unknown $schema or reference, or loops while evaluating";
    Ddl0007 "CQ-DDL-0007" "42710" "document" "a JSON Schema with this $id already exists";
    Ddl0008 "CQ-DDL-0008" "2BP01" "document" "a column declares the JSON Schema: DROP JSON SCHEMA refuses";
    Ddl0009 "CQ-DDL-0009" "42804" "document" "JSON SCHEMA is only for a DOCUMENT or JSON column";
    Ddl0010 "CQ-DDL-0010" "42P16" "relational" "a KEY_VALUE table has only its primary key and values: it needs a PRIMARY KEY, and takes no index, no UNIQUE constraint or business key beyond its key, and no part in a property graph";
    Ddl0011 "CQ-DDL-0011" "22023" "relational" "an unknown or repeated table option, or an unknown MODEL: WITH takes MODEL = RELATIONAL or KEY_VALUE";
    Ddl0012 "CQ-DDL-0012" "42P16" "document" "a path or inverted index needs a DOCUMENT or JSON column, at most one PATH part and a key-able type";
    Dial0001 "CQ-DIAL-0001" "0A000" "-" "this CrossQL version doesn't exist; DIALECT CROSSQL 1 is the only version";
    Dial0002 "CQ-DIAL-0002" "0A000" "-" "the T-SQL dialect isn't available yet (DB 50)";
    Dml0001 "CQ-DML-0001" "42601" "relational" "INSERT has a different number of values than target columns";
    Doc0006 "CQ-DOC-0006" "42804" "document" "NAVIGATE needs a DOCUMENT or JSON operand";
    Doc0007 "CQ-DOC-0007" "42601" "document" "`@` is only valid inside a NAVIGATE filter";
    Graph0001 "CQ-GRAPH-0001" "42704" "graph" "no graph has this name";
    Graph0002 "CQ-GRAPH-0002" "42704" "graph" "MATCH has no graph: give MATCH ON, USE, or a session graph";
    Graph0003 "CQ-GRAPH-0003" "0A000" "graph" "GQL catalog statements aren't supported: use CREATE PROPERTY GRAPH over tables";
    Graph0004 "CQ-GRAPH-0004" "42804" "graph" "a variable bound to a node is used as an edge, or the other way round";
    Graph0005 "CQ-GRAPH-0005" "42712" "graph" "a MATCH pattern variable has the name of a column or alias visible to the step";
    Graph0006 "CQ-GRAPH-0006" "42704" "graph" "no element table of the graph has this label";
    Graph0007 "CQ-GRAPH-0007" "42601" "graph" "a simplified path pattern has a form with no rewrite into edge patterns";
    Graph0008 "CQ-GRAPH-0008" "42601" "graph" "a graph quantifier's lower bound is greater than its upper bound";
    Graph0009 "CQ-GRAPH-0009" "42601" "graph" "an unbounded graph quantifier needs a search prefix (ANY, SHORTEST) or a restrictive path mode (TRAIL, ACYCLIC, SIMPLE)";
    Hier0001 "CQ-HIER-0001" "42804" "hierarchy" "the operand isn't a HIERARCHY value";
    Json0003 "CQ-JSON-0003" "42601" "document" "the SQL/JSON path text isn't valid";
    Name0001 "CQ-NAME-0001" "42P01" "relational" "no table has this name";
    Name0002 "CQ-NAME-0002" "42703" "-" "no column has this name";
    Name0003 "CQ-NAME-0003" "42702" "-" "the column name matches more than one column";
    Name0004 "CQ-NAME-0004" "42883" "-" "no function has this name and these argument types";
    Name0005 "CQ-NAME-0005" "42704" "-" "no index has this name";
    Name0006 "CQ-NAME-0006" "42704" "document" "no JSON Schema has this $id";
    Param0001 "CQ-PARAM-0001" "42601" "-" "a statement can't mix named ($name, $1) and positional (?) parameters";
    Pipe0001 "CQ-PIPE-0001" "42803" "relational" "AGGREGATE: the expression is neither aggregated nor grouped";
    Pipe0002 "CQ-PIPE-0002" "42703" "relational" "the pipe step names a column its input doesn't have";
    Pipe0003 "CQ-PIPE-0003" "42601" "relational" "the queries of a set operation have different numbers of columns";
    Pipe0005 "CQ-PIPE-0005" "42601" "-" "FORK, FINISH, CREATE TABLE, INSERT and EXPORT DATA must be the last step, outside subqueries";
    Pipe0006 "CQ-PIPE-0006" "42601" "-" "an IF condition is TRUE, FALSE, a BOOLEAN parameter, or NOT of one of those";
    Pipe0007 "CQ-PIPE-0007" "0A000" "-" "EXPORT DATA needs CrossDB FS (DB 127) and the file formats (DB 85)";
    Pipe0008 "CQ-PIPE-0008" "42704" "-" "no file format or compression codec has this name";
    Pipe0009 "CQ-PIPE-0009" "42601" "relational" "VERSIONS needs a wide-column table's rows, with only WHERE steps before it";
    Plan0003 "CQ-PLAN-0003" "0A000" "-" "EXPLAIN ANALYZE isn't available yet (DB 46b)";
    Plan0004 "CQ-PLAN-0004" "42601" "-" "EXPLAIN can't explain another EXPLAIN";
    Qry0001 "CQ-QRY-0001" "42803" "relational" "the column must be grouped or used in an aggregate";
    Qry0002 "CQ-QRY-0002" "42601" "relational" "the queries of a set operation have different numbers of columns";
    Qry0003 "CQ-QRY-0003" "42P19" "relational" "WITH RECURSIVE: the query isn't of the form base UNION [ALL] recursive part";
    Qry0004 "CQ-QRY-0004" "42P20" "relational" "a window function is used where windows aren't allowed";
    Qry0005 "CQ-QRY-0005" "42P10" "relational" "ORDER BY position is out of range";
    Qry0006 "CQ-QRY-0006" "42803" "relational" "an aggregate function is used where aggregates aren't allowed";
    Qry0007 "CQ-QRY-0007" "42P10" "relational" "the column list names more columns than the query has";
    Qry0008 "CQ-QRY-0008" "42P20" "relational" "the window frame is invalid";
    Qry0009 "CQ-QRY-0009" "42803" "relational" "GROUPING takes at most 31 arguments, each a grouping key of its query";
    Run0002 "CQ-RUN-0002" "22003" "-" "the number is out of range for its type";
    Syn0005 "CQ-SYN-0005" "42601" "-" "adjacent string literals must be separated by a line break";
    Syn0006 "CQ-SYN-0006" "42601" "-" "a MATCH_RECOGNIZE quantifier must follow a pattern primary";
    Syn0008 "CQ-SYN-0008" "42601" "-" "a path pattern mixes | and |+| without parentheses";
    Syn0009 "CQ-SYN-0009" "42601" "-" "an escape names no Unicode character";
    Syn0010 "CQ-SYN-0010" "42601" "-" "a binary string needs an even number of hex digits";
    Type0001 "CQ-TYPE-0001" "42804" "-" "the types don't match";
    Type0002 "CQ-TYPE-0002" "42P18" "-" "the parameter's type can't be inferred";
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One bind error: its code, the span of the text it is about, and a message naming what was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindError {
    pub code: Code,
    pub span: Span,
    pub message: String,
}

impl BindError {
    pub fn new(code: Code, span: Span, message: impl Into<String>) -> BindError {
        BindError {
            code,
            span,
            message: message.into(),
        }
    }

    /// An error whose message is the catalogue's.
    pub fn plain(code: Code, span: Span) -> BindError {
        BindError::new(code, span, code.catalogue_message())
    }

    /// The error as text: position, code and SQLSTATE, message, and the source line with a caret under the span.
    pub fn render(&self, src: &str) -> String {
        let ix = LineIndex::new(src);
        let at = ix.line_col(self.span.start);
        let end = ix.line_col(self.span.end);
        let line = ix.line_text(at.line);
        let gutter = at.line.to_string();
        let pad: String = line
            .chars()
            .take(at.column as usize - 1)
            .map(|c| if c == '\t' { '\t' } else { ' ' })
            .collect();
        let width = if end.line == at.line {
            (end.column - at.column).max(1)
        } else {
            (line.chars().count() as u32 + 1 - at.column).max(1)
        };
        format!(
            "error {} ({}) at {}: {}\n{gutter} | {line}\n{} | {pad}{}\n",
            self.code,
            self.code.sqlstate(),
            ix.format(self.span),
            self.message,
            " ".repeat(gutter.len()),
            "^".repeat(width as usize)
        )
    }
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({}): {}",
            self.code,
            self.code.sqlstate(),
            self.message
        )
    }
}

impl std::error::Error for BindError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every code matches its catalogue line, and every bind-stage line of the catalogue has a code.
    #[test]
    fn codes_match_the_catalogue() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../crossdb-crossql/grammar/errors-1.txt"
        );
        let text = std::fs::read_to_string(path).unwrap();
        let mut bind_lines = 0;
        for line in text
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
        {
            let mut f = line.splitn(5, ' ');
            let (code, state, stage, model, msg) = (
                f.next().unwrap(),
                f.next().unwrap(),
                f.next().unwrap(),
                f.next().unwrap(),
                f.next().unwrap(),
            );
            let ours = Code::ALL.iter().find(|c| c.as_str() == code);
            if stage == "bind" {
                bind_lines += 1;
                assert!(ours.is_some(), "{code} is a bind code with no Code");
            }
            if let Some(c) = ours {
                assert_eq!(
                    (c.sqlstate(), c.model(), c.catalogue_message()),
                    (state, model, msg),
                    "{code}"
                );
            }
        }
        // CQ-DDL-0006 to 0008 are the catalog's refusals when a script applies JSON Schema DDL (DB 18).
        assert_eq!(
            bind_lines + 4,
            Code::ALL.len(),
            "the bind codes, CQ-RUN-0002 and CQ-DDL-0006 to 0008"
        );
    }

    #[test]
    fn render_points_at_the_span() {
        let e = BindError::plain(Code::Name0001, Span::new(14, 21));
        assert_eq!(
            e.render("SELECT * FROM nowhere"),
            "error CQ-NAME-0001 (42P01) at 1:15-1:22: no table has this name\n1 | SELECT * FROM nowhere\n  |               ^^^^^^^\n"
        );
    }
}
