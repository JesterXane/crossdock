//! The bound tree as indented text, for the demo's REPL and for tests: each relation with its operator and output
//! columns (name, type, nullability, collation, graph model), and each expression with its type.

use std::fmt::Write;

use crate::bound::{Column, ExprId, ExprKind, GraphWrite, RelId, RelOp, Statement};
use crate::collation::Coll;

/// A column as `name TYPE [NOT NULL] [COLLATE c] [graph=g labels=a|b]`.
pub fn column(c: &Column) -> String {
    let mut s = String::new();
    if let Some(q) = &c.qualifier {
        let _ = write!(s, "{q}.");
    }
    match &c.name {
        Some(n) => s.push_str(&n.to_string()),
        None => s.push_str("?column?"),
    }
    let _ = write!(s, " {}", c.ty.name());
    if !c.nullable {
        s.push_str(" NOT NULL");
    }
    match &c.collation {
        Some(Coll::Implicit(k) | Coll::Explicit(k)) => {
            let _ = write!(s, " COLLATE \"{k}\"");
        }
        Some(Coll::Indeterminate) => s.push_str(" COLLATE ?"),
        _ => {}
    }
    if let Some(g) = &c.model.graph {
        let _ = write!(s, " graph={g}");
        if !c.model.labels.is_empty() {
            let _ = write!(s, " labels={}", c.model.labels.join("|"));
        }
    }
    s
}

fn opt(optional: bool) -> &'static str {
    if optional { "Optional" } else { "" }
}

fn op_name(op: &RelOp) -> String {
    match op {
        RelOp::Table(t) => format!("Table {}", t.name),
        RelOp::Cte {
            name, recursive, ..
        } => {
            format!("Cte {name}{}", if *recursive { " RECURSIVE" } else { "" })
        }
        RelOp::Insert { table, .. } => format!("Insert {}", table.name),
        RelOp::Update { table, .. } => format!("Update {}", table.name),
        RelOp::Delete { table } => format!("Delete {}", table.name),
        RelOp::Truncate { table } => format!("Truncate {}", table.name),
        RelOp::Merge { table, .. } => format!("Merge {}", table.name),
        RelOp::NodeScan {
            graph, optional, ..
        } => format!("{}NodeScan {}", opt(*optional), graph.name),
        RelOp::Expand {
            graph, optional, ..
        } => format!("{}Expand {}", opt(*optional), graph.name),
        RelOp::PathSearch {
            graph, optional, ..
        } => format!("{}PathSearch {}", opt(*optional), graph.name),
        RelOp::GraphWrite { graph, write, .. } => format!(
            "GraphWrite {} {}",
            match write {
                GraphWrite::AddNode { .. } => "ADD NODE",
                GraphWrite::Connect { .. } => "CONNECT",
                GraphWrite::Change { .. } => "CHANGE",
                GraphWrite::Disconnect { .. } => "DISCONNECT",
                GraphWrite::RemoveNode { .. } => "REMOVE NODE",
            },
            graph.name
        ),
        RelOp::CreateTableAs { name } => format!("CreateTableAs {name}"),
        RelOp::Join { kind, lateral } => {
            format!("Join {kind:?}{}", if *lateral { " LATERAL" } else { "" })
        }
        RelOp::SetOp {
            kind, all, by_name, ..
        } => {
            format!(
                "{kind:?}{}{}",
                if *all { " ALL" } else { "" },
                if *by_name { " BY NAME" } else { "" }
            )
        }
        RelOp::Project { distinct: true } => "Project DISTINCT".into(),
        other => {
            let d = format!("{other:?}");
            d.split([' ', '{', '(']).next().unwrap_or("").to_string()
        }
    }
}

/// An expression as text: its source text and its type.
pub fn expr(st: &Statement, src: &str, e: ExprId) -> String {
    let x = st.tree.expr(e);
    // A column reference is shown by the column's name: a step that passes its input through has no text of its
    // own for each column.
    let text = match &x.kind {
        ExprKind::Column { rel, index, .. } => {
            let c = &st.tree.rel(*rel).columns[*index];
            match (&c.qualifier, &c.name) {
                (Some(q), Some(n)) => format!("{q}.{n}"),
                (None, Some(n)) => n.to_string(),
                (_, None) => "?column?".to_string(),
            }
        }
        _ => x.span.text(src).to_string(),
    };
    let kind = match &x.kind {
        ExprKind::Column { levels, rel, index } => {
            let outer = if *levels > 0 {
                format!(" outer {levels}")
            } else {
                String::new()
            };
            format!("column #{}.{index}{outer}", rel.0)
        }
        ExprKind::Call { function, .. } => format!("call {}", function.name),
        ExprKind::Cast { implicit: true, .. } => "implicit cast".into(),
        ExprKind::Param(p) => format!("parameter {}", st.params[*p].name),
        _ => String::new(),
    };
    let sep = if kind.is_empty() { "" } else { ", " };
    format!("{text}  -- {}{sep}{kind}", x.ty.name())
}

fn rel(st: &Statement, src: &str, r: RelId, depth: usize, out: &mut String) {
    let x = st.tree.rel(r);
    let pad = "  ".repeat(depth);
    let _ = writeln!(out, "{pad}#{} {}", r.0, op_name(&x.op));
    for c in &x.columns {
        let _ = writeln!(out, "{pad}  : {}", column(c));
    }
    for e in &x.exprs {
        let _ = writeln!(out, "{pad}  = {}", expr(st, src, *e));
    }
    for i in &x.inputs {
        if *i == r {
            continue;
        }
        rel(st, src, *i, depth + 1, out);
    }
}

/// The statement as text: its kind, results, parameters and privileges, then its relations from the root.
pub fn statement(st: &Statement, src: &str) -> String {
    let mut out = String::new();
    let kind = match &st.kind {
        crate::bound::Kind::Ddl(d) => {
            let s = format!("{d:?}");
            format!("DDL {}", s.split([' ', '{', '(']).next().unwrap_or(""))
        }
        k => format!("{k:?}"),
    };
    let _ = writeln!(out, "{kind}");
    for (i, cols) in st.result_columns().iter().enumerate() {
        let names: Vec<String> = cols.iter().map(column).collect();
        let _ = writeln!(out, "result {}: {}", i + 1, names.join(", "));
    }
    for p in &st.params {
        let _ = writeln!(out, "parameter {}: {}", p.name, p.ty.name());
    }
    for p in &st.privileges {
        let cols = if p.columns.is_empty() {
            String::new()
        } else {
            format!(" ({})", p.columns.join(", "))
        };
        let _ = writeln!(out, "needs {:?}{cols} on {:?}", p.action, p.object);
    }
    if let Some(r) = st.root {
        rel(st, src, r, 0, &mut out);
    }
    out
}
