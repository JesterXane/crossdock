//! Step 2: the compiled DDL bound into a catalog (wiki ORM-Schema-Format, "Query checking", "Steps").
//!
//! The DDL is the one `orm-compile` emits: with bare table names for the catalog the file's texts bind against
//! (decision 22), or schema-qualified for the one run texts bind against. CHECK expressions bind as part of
//! `CREATE TABLE`, so a refusal inside one is located in the CHECK's text (`check-bind`); any other refusal is a
//! compiler bug (`ddl-bind`).

use crossdb_bind::auth::AllowAll;
use crossdb_bind::bound::Kind;
use crossdb_bind::{Session, bind_statement};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::parse;
use orm_compile::Model;
use orm_compile::ddl::{emit, emit_unqualified, ident};
use orm_schema::Schema;
use orm_schema::ast::{Decl, Member};

use crate::{Error, code, text};

/// Binds the file's DDL into a new catalog. `qualified` picks the schema-qualified script.
pub fn bind(schema: &Schema, model: &Model, qualified: bool) -> Result<MemoryCatalog, Error> {
    let ddl = if qualified {
        emit(model)
    } else {
        emit_unqualified(model)
    };
    let mut cat = MemoryCatalog::new();
    let script = parse(&ddl, Dialect::CrossQl1);
    if let Some(d) = script.primary() {
        return Err(locate(
            schema,
            model,
            &ddl,
            qualified,
            d.span.start as usize,
            d.code.as_str(),
            &d.message,
        ));
    }
    let mut session = Session::default();
    for st in &script.statements {
        let bound = bind_statement(&ddl, st, &cat, &mut session, &[]).map_err(|e| {
            locate(
                schema,
                model,
                &ddl,
                qualified,
                e.span.start as usize,
                e.code.as_str(),
                &e.message,
            )
        })?;
        crossdb_bind::auth::authorize(&bound, &AllowAll).map_err(|e| {
            locate(
                schema,
                model,
                &ddl,
                qualified,
                e.span.start as usize,
                e.code.as_str(),
                &e.message,
            )
        })?;
        if let Kind::Ddl(d) = &bound.kind {
            crossdb_bind::apply::apply(&mut cat, d).map_err(|e| {
                locate(
                    schema,
                    model,
                    &ddl,
                    qualified,
                    st.span.start as usize,
                    "CQ-DDL-0001",
                    &format!("the catalog refused the change: {e}"),
                )
            })?;
        }
    }
    Ok(cat)
}

/// The error for a refusal at byte `at` of the DDL script.
fn locate(
    schema: &Schema,
    model: &Model,
    ddl: &str,
    qualified: bool,
    at: usize,
    crossql: &str,
    message: &str,
) -> Error {
    // The table whose CREATE TABLE statement holds `at`: the last one starting at or before it.
    let mut found = None;
    for t in &model.tables {
        let head = if qualified {
            format!("CREATE TABLE {}.{} (", ident(&model.schema), ident(&t.name))
        } else {
            format!("CREATE TABLE {} (", ident(&t.name))
        };
        if let Some(start) = ddl.find(&head)
            && start <= at
            && found.is_none_or(|(s, _)| start > s)
        {
            found = Some((start, t));
        }
    }
    let Some((start, t)) = found else {
        let pos = model
            .tables
            .first()
            .map(|t| t.pos)
            .unwrap_or(orm_schema::Pos::new(1, 1));
        return Error::crossql(
            code::DDL_BIND,
            crossql,
            pos,
            format!("the compiled DDL doesn't bind (a compiler bug): {message}"),
        );
    };
    let end = ddl[start..]
        .find(";\n")
        .map(|e| start + e)
        .unwrap_or(ddl.len());
    for c in &t.checks {
        let head = format!("CONSTRAINT {} CHECK (", ident(&c.name));
        if let Some(h) = ddl[start..end].find(&head) {
            let s = start + h + head.len();
            if (s..=s + c.expr.len()).contains(&at)
                && let Some(qt) = check_text(schema, &t.name, &c.name)
            {
                return Error::crossql(
                    code::CHECK_BIND,
                    crossql,
                    text::pos(qt, at - s),
                    format!("check {}: {message}", c.name),
                );
            }
        }
    }
    Error::crossql(
        code::DDL_BIND,
        crossql,
        t.pos,
        format!(
            "the compiled DDL of table {} doesn't bind (a compiler bug): {message}",
            t.name
        ),
    )
}

/// A CHECK's text in the parsed file.
fn check_text<'a>(
    schema: &'a Schema,
    table: &str,
    check: &str,
) -> Option<&'a orm_schema::ast::QueryText> {
    schema.decls.iter().find_map(|d| match d {
        Decl::Table(t) if t.name.text == table => t.members.iter().find_map(|m| match m {
            Member::Check { name, expr, .. } if name.text == check => Some(expr),
            _ => None,
        }),
        _ => None,
    })
}
