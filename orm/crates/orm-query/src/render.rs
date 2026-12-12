//! The run text (wiki ORM-Schema-Format, "Signatures"; decision 22): the text written, with `schema.` inserted
//! before every name of one part that names one of the module's tables. CrossQL has no default schema yet
//! (planned: DB 25), so this is what CrossDB receives at run time.

use crossdb_catalog::Ident;
use crossdb_crossql::ast::{Insert, Name, Node, PipeStep, SetExpr, StatementBody, TableRef};
use crossdb_crossql::parse::ParsedStatement;
use orm_compile::ddl::ident;

use crate::query::Context;

/// `src` with each table name the statement reads or changes schema-qualified.
pub fn run_text(cx: &Context, src: &str, st: &ParsedStatement) -> String {
    let mut ctes: Vec<&crossdb_crossql::ast::Ident> = Vec::new();
    let mut names: Vec<&Name> = Vec::new();
    for n in st.ast.nodes() {
        match n {
            Node::TableRef(TableRef::Named { name, .. }) => names.push(name),
            Node::SetExpr(SetExpr::Table(name)) => names.push(name),
            Node::PipeStep(PipeStep::InsertInto { table, .. }) => names.push(table),
            Node::Statement(s) => match &s.body {
                StatementBody::Insert(Insert::Sql { table, .. }) => names.push(table),
                StatementBody::Update(u) => names.push(&u.table),
                StatementBody::Delete(d) => names.push(&d.table),
                StatementBody::Merge(m) => names.push(&m.target),
                _ => {}
            },
            Node::Query(q) => {
                if let Some(w) = &q.with {
                    ctes.extend(w.tables.iter().map(|t| &t.name));
                }
            }
            _ => {}
        }
    }
    let as_ident = |i: &crossdb_crossql::ast::Ident| Ident {
        text: i.value.to_string(),
        quoted: i.quoted,
    };
    let mut at: Vec<u32> = names
        .into_iter()
        .filter(|n| n.parts.len() == 1)
        .filter(|n| {
            let id = as_ident(&n.parts[0]);
            cx.model
                .tables
                .iter()
                .any(|t| id.matches(&Ident::new(t.name.as_str())))
                && !ctes.iter().any(|c| as_ident(c).matches(&id))
        })
        .map(|n| n.span.start)
        .collect();
    at.sort_unstable();
    at.dedup();
    let prefix = format!("{}.", ident(&cx.model.schema));
    let mut out = String::with_capacity(src.len() + at.len() * prefix.len());
    let mut last = 0;
    for a in at {
        let a = a as usize;
        out.push_str(&src[last..a]);
        out.push_str(&prefix);
        last = a;
    }
    out.push_str(&src[last..]);
    out
}
