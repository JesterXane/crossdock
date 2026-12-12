//! The signature dump, format `orm-query/1` (wiki ORM-Schema-Format, "The signature dump"; decision 21).

use std::fmt::Write;

use crate::{ColumnSig, Item, Rows, Signatures};

/// The canonical text of a file's signatures.
pub fn dump(s: &Signatures) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "schema {}", s.schema);
    for item in &s.items {
        match item {
            Item::Query(q) => {
                let _ = writeln!(out, "query {} @{}", q.name, q.pos);
                let _ = writeln!(out, "  statement {}", q.statement.word());
                let rows = match &q.rows {
                    Rows::Entity(t) => format!("entity {t}"),
                    Rows::View => "view".into(),
                    Rows::None => "none".into(),
                };
                let _ = writeln!(out, "  rows {rows}");
                for p in &q.params {
                    let null = if p.nullable { " nullable" } else { "" };
                    let _ = writeln!(out, "  param {} {}{null}", p.name, p.ty.name());
                }
                columns(&mut out, &q.columns);
                for r in &q.reads {
                    let _ = write!(
                        out,
                        "  read {} {} {} ({})",
                        r.table,
                        r.access,
                        r.index.as_deref().unwrap_or("-"),
                        r.columns.join(", ")
                    );
                    if let Some(p) = &r.exempt {
                        let _ = write!(out, " exempt {p}");
                    }
                    out.push('\n');
                }
                let _ = writeln!(out, "  run {}", quote(&q.run));
            }
            Item::Check(c) => {
                let _ = writeln!(
                    out,
                    "check {}.{} @{} {}",
                    c.table,
                    c.name,
                    c.pos,
                    c.ty.name()
                );
            }
            Item::Policy(p) => {
                let _ = write!(out, "policy {} {} @{}", p.kind, p.name, p.pos);
                if let Some(t) = &p.ty {
                    let _ = write!(out, " {}", t.name());
                }
                out.push('\n');
                columns(&mut out, &p.columns);
            }
        }
    }
    out
}

fn columns(out: &mut String, cols: &[ColumnSig]) {
    for c in cols {
        let _ = write!(
            out,
            "  column {} {}",
            c.name.as_deref().unwrap_or("?"),
            c.ty.name()
        );
        if c.nullable {
            out.push_str(" nullable");
        }
        if let Some(co) = &c.collation {
            let _ = write!(out, " collate {}", quote(co));
        }
        out.push('\n');
    }
}

/// A double-quoted string with `\"`, `\\` and `\n` escapes.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
