//! The checks that span a file (wiki ORM-Schema-Format, "Tables", "Types", "Policies" and "Errors"): unique names,
//! one primary key per table, reasons, column options, and the columns and tables that keys, foreign keys,
//! dependencies, paths and policies name. It stops at the first error, in file order.

use crate::ast::*;
use crate::{Error, code};
use std::collections::HashSet;

/// Largest `max` or `fixed` length: 2^31 - 1.
pub const MAX_LENGTH: i64 = i32::MAX as i64;
/// Largest fractional-seconds precision: 7 digits, DB 23's 100 ns ticks.
pub const MAX_PRECISION: i64 = 7;

pub fn check(s: &Schema) -> Result<(), Error> {
    let mut names = HashSet::new();
    for d in &s.decls {
        let n = d.name();
        if !names.insert(n.text.as_str()) {
            return Err(dup(n, "declaration"));
        }
        // Index names share the file's namespace (wiki ORM-Schema-Format, "Indexes").
        if let Decl::Table(t) = d {
            for m in &t.members {
                if let Member::Index { name, .. } | Member::Check { name, .. } = m
                    && !names.insert(name.text.as_str())
                {
                    return Err(dup(name, "declaration or index"));
                }
            }
        }
    }
    let tables: Vec<&Table> = s
        .decls
        .iter()
        .filter_map(|d| match d {
            Decl::Table(t) => Some(t),
            _ => None,
        })
        .collect();
    let find = |n: &Name| -> Result<&Table, Error> {
        tables
            .iter()
            .copied()
            .find(|t| t.name.text == n.text)
            .ok_or_else(|| {
                Error::new(
                    code::UNKNOWN_TABLE,
                    n.loc.0,
                    format!("no table '{}' in this file", n.text),
                )
            })
    };
    for d in &s.decls {
        match d {
            Decl::Table(t) => table(t, &find)?,
            Decl::Query(q) => {
                let mut seen = HashSet::new();
                for p in &q.params {
                    if !seen.insert(p.name.text.as_str()) {
                        return Err(dup(&p.name, "parameter"));
                    }
                }
                if let Some(t) = &q.returns {
                    find(t)?;
                }
            }
            Decl::Policy(p) => policy(p, &find)?,
        }
    }
    Ok(())
}

fn dup(n: &Name, what: &str) -> Error {
    Error::new(
        code::DUPLICATE_NAME,
        n.loc.0,
        format!("a second {what} named '{}'", n.text),
    )
}

fn column_of(t: &Table, n: &Name) -> Result<(), Error> {
    if t.column(&n.text).is_some() {
        Ok(())
    } else {
        Err(Error::new(
            code::UNKNOWN_COLUMN,
            n.loc.0,
            format!("table '{}' has no column '{}'", t.name.text, n.text),
        ))
    }
}

fn columns_of(t: &Table, ns: &[Name]) -> Result<(), Error> {
    ns.iter().try_for_each(|n| column_of(t, n))
}

fn table<'a>(t: &'a Table, find: &dyn Fn(&Name) -> Result<&'a Table, Error>) -> Result<(), Error> {
    let mut cols = HashSet::new();
    let mut paths = HashSet::new();
    for m in &t.members {
        match m {
            Member::Column(c) if !cols.insert(c.name.text.as_str()) => {
                return Err(dup(&c.name, "column"));
            }
            Member::Path { name, .. } if !paths.insert(name.text.as_str()) => {
                return Err(dup(name, "path"));
            }
            _ => {}
        }
    }
    let mut keys = 0;
    for m in &t.members {
        match m {
            Member::Column(c) => {
                if c.key {
                    keys += 1;
                    if keys > 1 {
                        return Err(Error::new(
                            code::KEY,
                            c.name.loc.0,
                            format!("table '{}' has a second primary key", t.name.text),
                        ));
                    }
                }
                column(c)?;
                if let Some((tn, cn)) = &c.references {
                    column_of(find(tn)?, cn)?;
                }
            }
            Member::Key { columns, loc, .. } => {
                keys += 1;
                if keys > 1 {
                    return Err(Error::new(
                        code::KEY,
                        loc.0,
                        format!("table '{}' has a second primary key", t.name.text),
                    ));
                }
                columns_of(t, columns)?;
            }
            Member::Unique { columns, .. } => columns_of(t, columns)?,
            Member::ForeignKey {
                columns,
                table: target,
                targets,
                loc,
                ..
            } => {
                columns_of(t, columns)?;
                let tt = find(target)?;
                columns_of(tt, targets)?;
                if columns.len() != targets.len() {
                    return Err(Error::new(
                        code::SYNTAX,
                        loc.0,
                        format!(
                            "a foreign key of {} columns refers to {} columns",
                            columns.len(),
                            targets.len()
                        ),
                    ));
                }
            }
            Member::Fd { from, to, .. } => {
                columns_of(t, from)?;
                columns_of(t, to)?;
            }
            Member::Index { columns, .. } => columns_of(t, columns)?,
            Member::Check { .. } => {}
            Member::Mvd { from, to, .. } => {
                columns_of(t, from)?;
                columns_of(t, to)?;
            }
            Member::Jd { parts, .. } => {
                for p in parts {
                    columns_of(t, p)?;
                }
            }
            Member::Path { columns, .. } => columns_of(t, columns)?,
        }
    }
    if keys == 0 {
        return Err(Error::new(
            code::KEY,
            t.name.loc.0,
            format!("table '{}' has no primary key", t.name.text),
        ));
    }
    Ok(())
}

fn column(c: &Column) -> Result<(), Error> {
    let at = c.name.loc.0;
    let needs_reason = c.nullable || c.ty.needs_reason();
    match (&c.reason, needs_reason) {
        (None, true) => {
            let why = if c.nullable {
                "a nullable column"
            } else {
                "a json or document column"
            };
            return Err(Error::new(
                code::MISSING_REASON,
                at,
                format!("'{}' is {why} and needs a reason (rule 5)", c.name.text),
            ));
        }
        (Some(_), false) if !c.is_list_like() => {
            return Err(Error::new(
                code::UNEXPECTED_REASON,
                at,
                format!(
                    "'{}' is neither nullable, json or document, nor named like a list, so it takes no reason",
                    c.name.text
                ),
            ));
        }
        _ => {}
    }
    let bad = |m: String| Err(Error::new(code::BAD_OPTION, at, m));
    let ty = c.ty.name();
    if c.collate.is_some() && c.ty != Type::Text {
        return bad(format!("'collate' applies to text, not {ty}"));
    }
    if let Some(n) = c.max {
        if !matches!(c.ty, Type::Text | Type::Binary) {
            return bad(format!("'max' applies to text and binary, not {ty}"));
        }
        if !(1..=MAX_LENGTH).contains(&n) {
            return bad(format!("'max {n}' is outside 1 to {MAX_LENGTH}"));
        }
    }
    if let Some(n) = c.fixed {
        if c.ty != Type::Text {
            return bad(format!("'fixed' applies to text, not {ty}"));
        }
        if !(1..=MAX_LENGTH).contains(&n) {
            return bad(format!("'fixed {n}' is outside 1 to {MAX_LENGTH}"));
        }
        if c.max.is_some() {
            return bad("'max' and 'fixed' can't both be given".into());
        }
    }
    if let Some(p) = c.precision {
        if !c.ty.takes_precision() {
            return bad(format!(
                "'precision' applies to time and timestamp types, not {ty}"
            ));
        }
        if p > MAX_PRECISION {
            return bad(format!("'precision {p}' is outside 0 to {MAX_PRECISION}"));
        }
    }
    if let Some(d) = &c.default {
        default(c, d)?;
    }
    Ok(())
}

/// A `default` fits its column (ORM 4, decisions 26 and 28): `true` and `false` only a boolean column, a number only
/// a numeric column, and the value must be one DB 23's parser makes for the column's CrossQL type (in range, at its
/// scale, a valid date or uuid, and so on). A text value is at most `max` or `fixed` characters, counted as Unicode
/// code points (decision 29; a shorter `fixed` value is padded on assignment), and a binary value at most `max` bytes.
fn default(c: &Column, d: &Literal) -> Result<(), Error> {
    use crossdb_types::ty::Type as Cq;
    use crossdb_types::value::Value;
    let name = c.crossql_type();
    let ty = Cq::parse(&name).expect("every column type is a CrossQL type");
    let numeric = matches!(
        c.ty,
        Type::Int(_) | Type::Uint(_) | Type::Decimal(..) | Type::Float(_)
    );
    let (text, fits_kind) = match d {
        Literal::Bool(b) => (b.to_string(), c.ty == Type::Boolean),
        Literal::Int(n) => (n.to_string(), numeric),
        Literal::Dec(x) => (x.clone(), numeric),
        Literal::Str(s) => (s.clone(), true),
    };
    let refuse = |why: String| {
        Err(Error::new(
            code::BAD_DEFAULT,
            c.name.loc.0,
            format!("the default of '{}' doesn't fit {name}: {why}", c.name.text),
        ))
    };
    if !fits_kind {
        let kind = match d {
            Literal::Bool(_) => "a boolean",
            _ => "a number",
        };
        return refuse(format!("{kind} is not a value of this type"));
    }
    let limit = c.max.or(c.fixed);
    match Value::parse(&ty, &text) {
        Ok(Value::Text(t)) if limit.is_some_and(|n| t.chars().count() as i64 > n) => {
            refuse(format!(
                "{} characters, more than {}",
                t.chars().count(),
                limit.unwrap_or_default()
            ))
        }
        Ok(Value::Binary(b)) if limit.is_some_and(|n| b.len() as i64 > n) => refuse(format!(
            "{} bytes, more than {}",
            b.len(),
            limit.unwrap_or_default()
        )),
        Ok(_) => Ok(()),
        Err(e) => refuse(e.to_string()),
    }
}

fn policy<'a>(
    p: &'a Policy,
    find: &dyn Fn(&Name) -> Result<&'a Table, Error>,
) -> Result<(), Error> {
    match &p.kind {
        PolicyKind::Partition { table, by } => {
            let t = find(table)?;
            match by {
                Partitioning::Range { column, .. } | Partitioning::List { column } => {
                    column_of(t, column)
                }
                Partitioning::Hash { columns, .. } => columns_of(t, columns),
            }
        }
        PolicyKind::Retain { table, by, .. } => column_of(find(table)?, by),
        PolicyKind::Downsample {
            table, by, into, ..
        } => {
            column_of(find(table)?, by)?;
            find(into).map(|_| ())
        }
        PolicyKind::RowSecurity { table, verbs, .. } => {
            find(table)?;
            let mut seen = HashSet::new();
            for v in verbs {
                if !seen.insert(*v) {
                    return Err(Error::new(
                        code::DUPLICATE_OPTION,
                        p.name.loc.0,
                        format!("'{}' is listed twice in '{}'", v.word(), p.name.text),
                    ));
                }
            }
            Ok(())
        }
        PolicyKind::Mask { table, column, .. } => column_of(find(table)?, column),
        PolicyKind::Graph { parts, .. } => {
            for part in parts {
                match part {
                    GraphPart::Node { table, .. } => {
                        find(table)?;
                    }
                    GraphPart::Edge {
                        table, from, to, ..
                    } => {
                        find(table)?;
                        find(from)?;
                        find(to)?;
                    }
                }
            }
            Ok(())
        }
        PolicyKind::Publication { tables } => tables.iter().try_for_each(|t| find(t).map(|_| ())),
        PolicyKind::Duality { .. } | PolicyKind::Projection { .. } => Ok(()),
    }
}
