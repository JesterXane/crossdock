//! The `construct` attribute of the CrossQL duration metrics (JAM-1057 decisions 16, 25cp, 25cq and 25cr; wiki
//! CrossDB-CrossQL-Reference, "The `construct` attribute"): what a statement does, from its parsed tree, so the
//! parse, bind, lowering and planning metrics record the same value for one statement.

use std::sync::OnceLock;

use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue};

use crate::ast::{ChangeStep, PipeStep, Statement};
use crate::parse::{ParsedStatement, Script};

/// The closed list of `construct` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Construct {
    Query,
    Insert,
    Update,
    Delete,
    Merge,
    Upsert,
    GraphWrite,
    CreateTableAs,
    Truncate,
    Ddl,
    Session,
    Transaction,
    Explain,
    /// A parse with a lex or parse error (decision 25cq).
    Unknown,
    /// A parse of two or more statements without error (decision 25cr).
    Script,
}

impl Construct {
    /// Every value, in the order of the wiki's table.
    pub const ALL: [Construct; 15] = [
        Construct::Query,
        Construct::Insert,
        Construct::Update,
        Construct::Delete,
        Construct::Merge,
        Construct::Upsert,
        Construct::GraphWrite,
        Construct::CreateTableAs,
        Construct::Truncate,
        Construct::Ddl,
        Construct::Session,
        Construct::Transaction,
        Construct::Explain,
        Construct::Unknown,
        Construct::Script,
    ];

    /// The attribute's value.
    pub fn as_str(self) -> &'static str {
        match self {
            Construct::Query => "query",
            Construct::Insert => "insert",
            Construct::Update => "update",
            Construct::Delete => "delete",
            Construct::Merge => "merge",
            Construct::Upsert => "upsert",
            Construct::GraphWrite => "graph_write",
            Construct::CreateTableAs => "create_table_as",
            Construct::Truncate => "truncate",
            Construct::Ddl => "ddl",
            Construct::Session => "session",
            Construct::Transaction => "transaction",
            Construct::Explain => "explain",
            Construct::Unknown => "unknown",
            Construct::Script => "script",
        }
    }

    /// The value's position in [`Construct::ALL`].
    pub fn index(self) -> usize {
        self as usize
    }

    /// What one parsed statement does.
    pub fn of(st: &ParsedStatement) -> Construct {
        let ast = &st.ast;
        let pipes = match &ast[st.root] {
            Statement::Query(q) => &ast[*q].pipes,
            Statement::AddNode { .. } => return Construct::GraphWrite,
            Statement::Truncate(_) => return Construct::Truncate,
            Statement::CreateTable(_)
            | Statement::CreateIndex(_)
            | Statement::CreatePropertyGraph(_)
            | Statement::CreateSchema { .. }
            | Statement::CreateJsonSchema { .. }
            | Statement::AlterTable { .. }
            | Statement::AlterPropertyGraph { .. }
            | Statement::Drop(_) => return Construct::Ddl,
            Statement::StartTransaction(_)
            | Statement::Commit { .. }
            | Statement::Rollback { .. }
            | Statement::Savepoint(_)
            | Statement::Release(_)
            | Statement::SetTransaction(_) => return Construct::Transaction,
            Statement::SetSessionCharacteristics(_) | Statement::SetSessionScanPolicy { .. } => {
                return Construct::Session;
            }
            Statement::Explain { .. } => return Construct::Explain,
        };
        // A statement has at most one change step, in its own pipeline (decisions 25t and 25bg), so the
        // statement's own steps decide; a change step comes before a final CREATE TABLE.
        let mut found = Construct::Query;
        for p in pipes {
            match &ast[*p] {
                PipeStep::Change(c) => {
                    return match c {
                        ChangeStep::Insert { .. } => Construct::Insert,
                        ChangeStep::Update(_) => Construct::Update,
                        ChangeStep::Delete => Construct::Delete,
                        ChangeStep::Merge { .. } => Construct::Merge,
                        ChangeStep::Upsert { .. } => Construct::Upsert,
                    };
                }
                PipeStep::GraphWrite(_) => return Construct::GraphWrite,
                PipeStep::CreateTable(_) => found = Construct::CreateTableAs,
                _ => {}
            }
        }
        found
    }

    /// What a parse records: [`Construct::Unknown`] with an error, [`Construct::Script`] for two or more
    /// statements, else the one statement's value.
    pub fn of_script(script: &Script) -> Construct {
        match script.statements.as_slice() {
            [st] if script.is_ok() => Construct::of(st),
            [_, _, ..] if script.is_ok() => Construct::Script,
            _ => Construct::Unknown,
        }
    }
}

/// One detached histogram per construct, created when first recorded, for a registry source to report.
pub struct ConstructHistograms {
    scale: u8,
    shards: usize,
    histograms: [OnceLock<Histogram>; Construct::ALL.len()],
}

impl ConstructHistograms {
    pub fn new(scale: u8, shards: usize) -> ConstructHistograms {
        ConstructHistograms {
            scale,
            shards,
            histograms: std::array::from_fn(|_| OnceLock::new()),
        }
    }

    /// Records `value` for `construct` on shard `shard` (modulo the shard count).
    pub fn record(&self, construct: Construct, shard: usize, value: u64) {
        self.histograms[construct.index()]
            .get_or_init(|| Histogram::new(self.scale, self.shards))
            .record(shard, value);
    }

    /// Adds one point per construct recorded so far, with `attributes` and then `construct`.
    pub fn points(
        &self,
        descriptor: &Descriptor,
        attributes: &[Field],
        out: &mut Vec<MetricPoint>,
    ) {
        for (c, h) in Construct::ALL.iter().zip(&self.histograms) {
            if let Some(h) = h.get() {
                let mut a = attributes.to_vec();
                a.push(Field::new("construct", c.as_str()));
                out.push(MetricPoint {
                    descriptor: descriptor.clone(),
                    attributes: a,
                    value: MetricValue::Histogram(h.snapshot()),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    fn of(text: &str) -> &'static str {
        let script = parse(text);
        Construct::of_script(&script).as_str()
    }

    #[test]
    fn every_value_is_given_by_its_statement() {
        for (text, want) in [
            ("FROM t |> WHERE a = 1", "query"),
            ("VALUES (1) |> INSERT INTO t", "insert"),
            ("FROM t |> WHERE a = 1 |> UPDATE SET b = 2", "update"),
            ("FROM t |> DELETE |> SELECT a", "delete"),
            (
                "FROM s |> MERGE INTO t ON t.a = s.a WHEN MATCHED THEN DELETE",
                "merge",
            ),
            ("VALUES (1) |> UPSERT INTO t", "upsert"),
            (
                "ADD NODE ON supply c IS Customer WITH (id = 'C-99')",
                "graph_write",
            ),
            (
                "MATCH ON supply NODE c IS Customer WHERE c.id = 'C-99' |> REMOVE NODE c",
                "graph_write",
            ),
            ("FROM t |> CREATE TABLE u", "create_table_as"),
            ("TRUNCATE t", "truncate"),
            ("CREATE TABLE t (a INT32)", "ddl"),
            ("DROP TABLE t", "ddl"),
            ("SET SESSION SCAN POLICY ALLOW", "session"),
            ("COMMIT", "transaction"),
            ("EXPLAIN FROM t |> DELETE", "explain"),
            ("EXPLAIN ANALYZE FROM t", "explain"),
            ("FROM t; FROM u", "script"),
            ("FROM t |>", "unknown"),
            ("FROM t; FROM", "unknown"),
            ("", "unknown"),
        ] {
            assert_eq!(of(text), want, "{text}");
        }
    }

    #[test]
    fn values_are_in_the_order_of_all() {
        for (i, c) in Construct::ALL.iter().enumerate() {
            assert_eq!(c.index(), i);
        }
    }
}
