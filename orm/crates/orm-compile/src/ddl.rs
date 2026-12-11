//! The CrossQL DDL a compiled schema emits (wiki ORM-Schema-Format, "Compilation", "DDL"; the rule 5 clauses are
//! on CrossDB-CrossQL-Reference, "Rule 5 declarations").

use crate::model::*;
use crate::reserved::is_reserved;
use orm_schema::ast::{Literal, Type};
use std::collections::HashSet;
use std::fmt::Write;

/// An identifier as CrossQL reads it: a CrossQL reserved word is written as a delimited identifier.
pub fn ident(name: &str) -> String {
    if is_reserved(name) {
        format!("\"{name}\"")
    } else {
        name.to_string()
    }
}

fn idents(m: &TableModel, cols: &[usize]) -> String {
    m.names(cols)
        .into_iter()
        .map(ident)
        .collect::<Vec<_>>()
        .join(", ")
}

fn string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// A column's type in DB 23's canonical CrossQL names, with its length or precision option.
pub fn crossql_type(c: &ColumnModel) -> String {
    let p = |base: &str, tz: bool| -> String {
        let head = match c.precision {
            Some(p) => format!("{base}({p})"),
            None => base.to_string(),
        };
        if tz {
            format!("{head} WITH TIME ZONE")
        } else {
            head
        }
    };
    match c.ty {
        Type::Boolean => "BOOLEAN".into(),
        Type::Int(w) => format!("INT{w}"),
        Type::Uint(w) => format!("UINT{w}"),
        Type::Decimal(pr, s) => format!("DECIMAL({pr}, {s})"),
        Type::Float(w) => format!("FLOAT{w}"),
        Type::Text => match (c.max, c.fixed) {
            (Some(n), _) => format!("CHARACTER VARYING({n})"),
            (_, Some(n)) => format!("CHARACTER({n})"),
            _ => "TEXT".into(),
        },
        Type::Binary => match c.max {
            Some(n) => format!("BINARY VARYING({n})"),
            None => "BINARY".into(),
        },
        Type::Date => "DATE".into(),
        Type::Time => p("TIME", false),
        Type::TimeTz => p("TIME", true),
        Type::Timestamp => p("TIMESTAMP", false),
        Type::TimestampTz => p("TIMESTAMP", true),
        Type::IntervalYearToMonth => "INTERVAL YEAR TO MONTH".into(),
        Type::IntervalDayToSecond => "INTERVAL DAY TO SECOND".into(),
        Type::Uuid => "UUID".into(),
        Type::Hierarchy => "HIERARCHY".into(),
        Type::Node => "NODE".into(),
        Type::Edge => "EDGE".into(),
        Type::Json => "JSON".into(),
        Type::Document => "DOCUMENT".into(),
    }
}

fn literal(l: &Literal) -> String {
    match l {
        Literal::Str(s) => string(s),
        Literal::Int(n) => n.to_string(),
        Literal::Dec(d) => d.clone(),
        Literal::Bool(true) => "TRUE".into(),
        Literal::Bool(false) => "FALSE".into(),
    }
}

/// The tables in foreign-key order: each after the tables it references, ties in file order. When the rest form a
/// cycle, the first remaining table in file order goes next; its foreign keys to tables not yet created are returned
/// as deferred, to be added at the end of the script.
pub fn order(m: &Model) -> (Vec<usize>, Vec<(usize, usize)>) {
    let n = m.tables.len();
    let index = |name: &str| m.tables.iter().position(|t| t.name == name);
    let mut done = vec![false; n];
    let mut out = Vec::with_capacity(n);
    let mut deferred = Vec::new();
    while out.len() < n {
        let ready = (0..n).find(|&i| {
            !done[i]
                && m.tables[i].foreign_keys.iter().all(|fk| {
                    let j = index(&fk.table).expect("a table");
                    j == i || done[j]
                })
        });
        let i = match ready {
            Some(i) => i,
            None => {
                let i = (0..n).find(|&i| !done[i]).expect("a table left");
                for (k, fk) in m.tables[i].foreign_keys.iter().enumerate() {
                    let j = index(&fk.table).expect("a table");
                    if j != i && !done[j] {
                        deferred.push((i, k));
                    }
                }
                i
            }
        };
        done[i] = true;
        out.push(i);
    }
    (out, deferred)
}

/// A table's name in the DDL: schema-qualified, or bare for [`emit_unqualified`].
fn table_name(m: &Model, name: &str, qualified: bool) -> String {
    if qualified {
        format!("{}.{}", ident(&m.schema), ident(name))
    } else {
        ident(name)
    }
}

fn foreign_key(m: &Model, t: &TableModel, fk: &ForeignKey, qualified: bool) -> String {
    let target = m.table(&fk.table).expect("a table");
    format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
        ident(&fk.name),
        idents(t, &fk.columns),
        table_name(m, &target.name, qualified),
        idents(target, &fk.targets)
    )
}

/// The whole file's DDL script.
pub fn emit(m: &Model) -> String {
    emit_with(m, true)
}

/// The same script with every table name bare, so texts that name the module's tables unqualified bind against it.
/// CrossQL has no default schema yet (planned: DB 25), and ORM 4 binds declared queries against this script
/// (JAM-961 decision 22).
pub fn emit_unqualified(m: &Model) -> String {
    emit_with(m, false)
}

fn emit_with(m: &Model, qualified: bool) -> String {
    let (order, deferred) = order(m);
    let deferred_set: HashSet<(usize, usize)> = deferred.iter().copied().collect();
    let mut out = String::new();
    for (n, &i) in order.iter().enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let t = &m.tables[i];
        let q = table_name(m, &t.name, qualified);
        let mut lines: Vec<String> = Vec::new();
        for c in &t.columns {
            let mut l = format!("{} {}", ident(&c.name), crossql_type(c));
            l.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
            if let Some(co) = &c.collate {
                let _ = write!(l, " COLLATE \"{co}\"");
            }
            if let Some(d) = &c.default {
                let _ = write!(l, " DEFAULT {}", literal(d));
            }
            if let Some(r) = &c.nullable_reason {
                let _ = write!(l, " NULLABLE REASON {}", string(r));
            }
            if let Some(r) = &c.atomic_reason {
                let _ = write!(l, " ATOMIC REASON {}", string(r));
            }
            lines.push(l);
        }
        let pk_index = t
            .indexes
            .iter()
            .find(|ix| ix.kind == IndexKind::PrimaryKey)
            .map(|ix| ix.name.clone())
            .unwrap_or_else(|| crate::build::fit_name(format!("ix_{}_pk", t.name)));
        lines.push(format!(
            "CONSTRAINT {} PRIMARY KEY ({})",
            ident(&pk_index),
            idents(t, &t.primary_key)
        ));
        for u in &t.uniques {
            if let Some(ix) = t
                .indexes
                .iter()
                .find(|ix| ix.kind == IndexKind::Unique && &ix.columns == u)
            {
                lines.push(format!(
                    "CONSTRAINT {} UNIQUE ({})",
                    ident(&ix.name),
                    idents(t, u)
                ));
            }
            lines.push(format!("BUSINESS KEY ({})", idents(t, u)));
        }
        for (k, fk) in t.foreign_keys.iter().enumerate() {
            if !deferred_set.contains(&(i, k)) {
                lines.push(foreign_key(m, t, fk, qualified));
            }
        }
        for c in &t.checks {
            lines.push(format!("CONSTRAINT {} CHECK ({})", ident(&c.name), c.expr));
        }
        for d in &t.fds {
            lines.push(format!(
                "FUNCTIONAL DEPENDENCY ({}) -> ({})",
                idents(t, &d.from),
                idents(t, &d.to)
            ));
        }
        for d in &t.mvds {
            lines.push(format!(
                "MULTIVALUED DEPENDENCY ({}) ->> ({})",
                idents(t, &d.from),
                idents(t, &d.to)
            ));
        }
        for jd in &t.jds {
            let parts: Vec<String> = jd.iter().map(|p| format!("({})", idents(t, p))).collect();
            lines.push(format!("JOIN DEPENDENCY {}", parts.join(", ")));
        }
        for p in &t.paths {
            let mut l = format!("PATH {} ({})", ident(&p.name), idents(t, &p.columns));
            if let Some(r) = &p.allow_scan {
                let _ = write!(l, " ALLOW SCAN {}", string(r));
            }
            lines.push(l);
        }
        let _ = writeln!(out, "CREATE TABLE {q} (\n  {}\n);", lines.join(",\n  "));
        for ix in t.indexes.iter().filter(|ix| !ix.unique) {
            let _ = writeln!(
                out,
                "CREATE INDEX {} ON {q} ({});",
                ident(&ix.name),
                idents(t, &ix.columns)
            );
        }
    }
    if !deferred.is_empty() {
        out.push('\n');
        for &(i, k) in &deferred {
            let t = &m.tables[i];
            let _ = writeln!(
                out,
                "ALTER TABLE {} ADD {};",
                table_name(m, &t.name, qualified),
                foreign_key(m, t, &t.foreign_keys[k], qualified)
            );
        }
    }
    out
}
