//! Rule 6's structure checks on policies (wiki ORM-Schema-Format, "Compilation", "Rule 6 checks"). The parser
//! accepts only the nine policy forms; this checks what each one names. Policy texts are ORM 4's (decision 11).

use crate::build::orderable;
use crate::model::{Model, TableModel};
use crate::{Error, code};
use orm_schema::ast::{Decl, GraphPart, Name, Partitioning, Policy, PolicyKind, Schema, Type};
use std::collections::HashSet;

pub fn check(s: &Schema, m: &Model) -> Result<(), Error> {
    for d in &s.decls {
        if let Decl::Policy(p) = d {
            one(p, m)?;
        }
    }
    Ok(())
}

fn bad(n: &Name, message: String) -> Error {
    Error::new(code::BAD_POLICY, n.loc.0, message)
}

fn table<'a>(m: &'a Model, n: &Name) -> &'a TableModel {
    m.table(&n.text).expect("the parser checked the table")
}

fn ty(t: &TableModel, n: &Name) -> Type {
    t.columns[t.column(&n.text).expect("the parser checked the column")].ty
}

fn keyable(ty: Type) -> bool {
    !matches!(
        ty,
        Type::Json | Type::Document | Type::Node | Type::Edge | Type::Hierarchy
    )
}

fn temporal(ty: Type) -> bool {
    matches!(ty, Type::Date | Type::Timestamp | Type::TimestampTz)
}

fn one(p: &Policy, m: &Model) -> Result<(), Error> {
    let word = p.kind.word();
    match &p.kind {
        PolicyKind::Partition { table: tn, by } => {
            let t = table(m, tn);
            match by {
                Partitioning::Range { column, .. } if !orderable(ty(t, column)) => {
                    return Err(bad(
                        column,
                        format!(
                            "{word} {}: a range partition needs a number, date or time column, and '{}' is {}",
                            p.name.text,
                            column.text,
                            ty(t, column).name()
                        ),
                    ));
                }
                Partitioning::List { column } if !keyable(ty(t, column)) => {
                    return Err(bad(
                        column,
                        format!(
                            "{word} {}: '{}' is {}, which can't be a partition key",
                            p.name.text,
                            column.text,
                            ty(t, column).name()
                        ),
                    ));
                }
                Partitioning::Hash { columns, .. } => {
                    if let Some(c) = columns.iter().find(|c| !keyable(ty(t, c))) {
                        return Err(bad(
                            c,
                            format!(
                                "{word} {}: '{}' is {}, which can't be a partition key",
                                p.name.text,
                                c.text,
                                ty(t, c).name()
                            ),
                        ));
                    }
                }
                _ => {}
            }
        }
        PolicyKind::Retain { table: tn, by, .. } | PolicyKind::Downsample { table: tn, by, .. } => {
            let t = table(m, tn);
            if !temporal(ty(t, by)) {
                return Err(bad(
                    by,
                    format!(
                        "{word} {}: '{}' is {}; it must be a date or timestamp column",
                        p.name.text,
                        by.text,
                        ty(t, by).name()
                    ),
                ));
            }
            if let PolicyKind::Downsample { into, .. } = &p.kind
                && into.text == tn.text
            {
                return Err(bad(
                    into,
                    format!(
                        "{word} {}: it downsamples '{}' into itself",
                        p.name.text, tn.text
                    ),
                ));
            }
        }
        PolicyKind::Graph { parts, .. } => {
            let mut nodes = HashSet::new();
            for part in parts {
                if let GraphPart::Node { table: tn, .. } = part
                    && !nodes.insert(tn.text.as_str())
                {
                    return Err(bad(
                        tn,
                        format!("{word} {}: '{}' is a node twice", p.name.text, tn.text),
                    ));
                }
            }
            for part in parts {
                if let GraphPart::Edge {
                    table: tn,
                    from,
                    to,
                    ..
                } = part
                {
                    for end in [from, to] {
                        if !nodes.contains(end.text.as_str()) {
                            return Err(bad(
                                end,
                                format!(
                                    "{word} {}: edge '{}' ends at '{}', which is not a node of this graph",
                                    p.name.text, tn.text, end.text
                                ),
                            ));
                        }
                    }
                    let t = table(m, tn);
                    let fks_to =
                        |target: &str| t.foreign_keys.iter().filter(|f| f.table == target).count();
                    let need_two = from.text == to.text;
                    let ok = if need_two {
                        fks_to(&from.text) >= 2
                    } else {
                        fks_to(&from.text) >= 1 && fks_to(&to.text) >= 1
                    };
                    if !ok {
                        return Err(bad(
                            tn,
                            format!(
                                "{word} {}: edge table '{}' needs a foreign key to '{}' and one to '{}'",
                                p.name.text, tn.text, from.text, to.text
                            ),
                        ));
                    }
                }
            }
        }
        PolicyKind::Publication { tables } => {
            let mut seen = HashSet::new();
            if let Some(dup) = tables.iter().find(|t| !seen.insert(t.text.as_str())) {
                return Err(bad(
                    dup,
                    format!("{word} {}: '{}' is listed twice", p.name.text, dup.text),
                ));
            }
        }
        PolicyKind::RowSecurity { .. }
        | PolicyKind::Mask { .. }
        | PolicyKind::Duality { .. }
        | PolicyKind::Projection { .. } => {}
    }
    Ok(())
}
