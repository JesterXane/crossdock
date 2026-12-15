//! DDL, transaction and session statements (wiki: CrossDB-IR-Text-Format, "Lowering", "Schema"). Each DDL operator
//! keeps its clauses as the binder recorded them (DB 37 decision 55).

use crossdb_bind::bound::{
    Ddl, RelOp, SessionAction as BSession, SessionItem, Transaction, TxnAction as BTxn,
};
use crossdb_ir::op::{Access, OnCommit, SessionAction, TxnAction};
use crossdb_ir::{NodeId, Op};

use crate::{Lowerer, Result, qname};

impl Lowerer<'_> {
    pub fn ddl(&mut self, d: &Ddl) -> Result<NodeId> {
        let span = self.st.span;
        let (op, inputs) = match d {
            Ddl::CreateTable {
                table,
                or_replace,
                if_not_exists,
                columns,
                constraints,
            } => {
                // A pipe `CREATE TABLE` fills the table with its input's rows.
                let mut inputs = Vec::new();
                if let Some(r) = self.st.root {
                    let rel = self.st.tree.rel(r);
                    if matches!(rel.op, RelOp::CreateTableAs { .. }) {
                        inputs.push(self.rel(rel.inputs[0])?);
                    }
                }
                (
                    Op::CreateTable {
                        table: qname(&table.name),
                        temporary: table.temporary,
                        replace: *or_replace,
                        if_not_exists: *if_not_exists,
                        on_commit: table.on_commit_preserve.map(|p| {
                            if p {
                                OnCommit::Preserve
                            } else {
                                OnCommit::Delete
                            }
                        }),
                        columns: columns.clone(),
                        constraints: constraints.clone(),
                        model: match table.model {
                            crossdb_catalog::TableModel::Relational => None,
                            crossdb_catalog::TableModel::KeyValue => {
                                Some(crossdb_ir::op::TableModel::KeyValue)
                            }
                            crossdb_catalog::TableModel::WideColumn { .. } => {
                                Some(crossdb_ir::op::TableModel::WideColumn)
                            }
                        },
                        max_versions: match table.model {
                            crossdb_catalog::TableModel::WideColumn { max_versions } => {
                                max_versions
                            }
                            _ => None,
                        },
                    },
                    inputs,
                )
            }
            Ddl::AlterTable { from, actions, .. } => (
                Op::AlterTable {
                    table: qname(from),
                    actions: actions.clone(),
                },
                vec![],
            ),
            Ddl::DropTable {
                name,
                if_exists,
                cascade,
            } => (
                Op::DropTable {
                    name: qname(name),
                    if_exists: *if_exists,
                    cascade: *cascade,
                },
                vec![],
            ),
            Ddl::CreateIndex {
                index,
                if_not_exists,
                keys,
            } => (
                Op::CreateIndex {
                    name: qname(&index.name),
                    table: qname(&index.table),
                    keys: keys.clone(),
                    unique: index.unique,
                    if_not_exists: *if_not_exists,
                    include: vec![],
                    filter: None,
                    inverted: matches!(index.kind, crossdb_catalog::IndexKind::Inverted { .. }),
                },
                vec![],
            ),
            Ddl::DropIndex { name, if_exists } => (
                Op::DropIndex {
                    name: qname(name),
                    if_exists: *if_exists,
                    cascade: false,
                },
                vec![],
            ),
            Ddl::CreateGraph {
                graph,
                if_not_exists,
                nodes,
                edges,
            } => (
                Op::CreatePropertyGraph {
                    name: qname(&graph.name),
                    if_not_exists: *if_not_exists,
                    nodes: nodes.clone(),
                    edges: edges.clone(),
                },
                vec![],
            ),
            Ddl::AlterGraph { graph, actions } => (
                Op::AlterPropertyGraph {
                    name: qname(&graph.name),
                    actions: actions.clone(),
                },
                vec![],
            ),
            Ddl::DropGraph {
                name,
                if_exists,
                cascade,
            } => (
                Op::DropPropertyGraph {
                    name: qname(name),
                    if_exists: *if_exists,
                    cascade: *cascade,
                },
                vec![],
            ),
            Ddl::CreateSchema {
                name,
                if_not_exists,
            } => (
                Op::CreateSchema {
                    name: qname(name),
                    if_not_exists: *if_not_exists,
                },
                vec![],
            ),
            Ddl::DropSchema {
                name,
                if_exists,
                cascade,
            } => (
                Op::DropSchema {
                    name: qname(name),
                    if_exists: *if_exists,
                    cascade: *cascade,
                },
                vec![],
            ),
            Ddl::CreateJsonSchema {
                text,
                if_not_exists,
            } => (
                Op::CreateJsonSchema {
                    text: text.clone(),
                    if_not_exists: *if_not_exists,
                },
                vec![],
            ),
            Ddl::DropJsonSchema { id, if_exists } => (
                Op::DropJsonSchema {
                    id: id.clone(),
                    if_exists: *if_exists,
                },
                vec![],
            ),
        };
        self.node(op, inputs, span)
    }

    pub fn transaction(&mut self, t: &Transaction) -> Result<NodeId> {
        let action = match t.action {
            BTxn::Start => TxnAction::Start,
            BTxn::Commit => TxnAction::Commit,
            BTxn::Rollback => TxnAction::Rollback,
            BTxn::Savepoint => TxnAction::Savepoint,
            BTxn::Release => TxnAction::Release,
            BTxn::Set => TxnAction::Set,
        };
        self.node(
            Op::Transaction {
                action,
                name: t.name.as_ref().map(|n| n.text.clone()),
                isolation: t.isolation.clone(),
                access: t.read_only.map(|r| {
                    if r {
                        Access::ReadOnly
                    } else {
                        Access::ReadWrite
                    }
                }),
                chain: t.chain,
            },
            vec![],
            self.st.span,
        )
    }

    /// One `Session` node per command; `SET TABLE`'s query is its input (DB 37 decision 57).
    pub fn session(&mut self, items: &[SessionItem]) -> Result<Vec<NodeId>> {
        let mut out = Vec::new();
        for it in items {
            let value = it.value.map(|v| self.free_expr(v)).transpose()?;
            let inputs = match it.table {
                Some(r) => vec![self.rel(r)?],
                None => vec![],
            };
            out.push(self.node(
                Op::Session {
                    action: match it.action {
                        BSession::Set => SessionAction::Set,
                        BSession::Reset => SessionAction::Reset,
                        BSession::Close => SessionAction::Close,
                    },
                    item: it.item.clone(),
                    value,
                },
                inputs,
                self.st.span,
            )?);
        }
        Ok(out)
    }
}
