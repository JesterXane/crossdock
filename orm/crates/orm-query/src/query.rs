//! Step 3: each declared query (wiki ORM-Schema-Format, "Query checking", "Steps"): parse, statement kind,
//! parameters, bind, `returns`, plan under `SCAN POLICY FORBID`, signature.

use crossdb_bind::bound::{Column, Kind, RelOp, Statement};
use crossdb_bind::{ScanPolicy, Session, bind_statement};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::ast::{Param, StatementBody};
use crossdb_crossql::lex::{Dialect, lex_script};
use crossdb_crossql::parse::{ParsedStatement, param_of, parse};
use crossdb_crossql::token::{P, Tok};
use crossdb_opt::{Method, Planned, plan_statement};
use crossdb_types::ty::Type;
use orm_compile::Model;
use orm_schema::Schema;
use orm_schema::ast::{Query, QueryText};

use crate::{
    ColumnSig, Error, ParamSig, QuerySig, ReadSig, Rows, StatementKind, code, origin, render, text,
};

/// What every step reads: the parsed file, its model and the catalog with bare table names.
pub struct Context<'a> {
    pub schema: &'a Schema,
    pub model: &'a Model,
    pub catalog: &'a MemoryCatalog,
}

/// A header parameter, as the steps need it.
#[derive(Debug, Clone)]
pub struct Header {
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
    /// Where the header names it, for an unused parameter's error.
    pub pos: orm_schema::Pos,
}

/// The canonical CrossQL type of a schema type (a column type name with no options).
pub fn crossql_type(t: &orm_schema::ast::Type) -> Type {
    Type::parse(&t.name().to_uppercase()).expect("every schema type name is a CrossQL type name")
}

/// Checks one declared query and returns its signature.
pub fn check(cx: &Context, q: &Query) -> Result<QuerySig, Error> {
    let header: Vec<Header> = q
        .params
        .iter()
        .map(|p| Header {
            name: p.name.text.clone(),
            ty: crossql_type(&p.ty),
            nullable: p.nullable,
            pos: p.name.loc.0,
        })
        .collect();
    let returns = q.returns.as_ref().map(|t| t.text.as_str());
    check_text(cx, &q.name.text, q.name.loc.0, &header, returns, &q.text)
}

/// The steps over one text, shared by declared queries and the dynamic builder.
pub fn check_text(
    cx: &Context,
    name: &str,
    pos: orm_schema::Pos,
    header: &[Header],
    returns: Option<&str>,
    qt: &QueryText,
) -> Result<QuerySig, Error> {
    let src = qt.text.as_str();
    let at = |offset: u32| text::pos(qt, offset as usize);
    // 1. Parse: exactly one statement, of an allowed kind.
    let parsed = parse_one(qt)?;
    if !allowed_body(&parsed.ast[parsed.root].body) {
        return Err(Error::new(
            code::QUERY_KIND,
            at(parsed.span.start),
            "a declared query is one query, INSERT, UPDATE, DELETE or MERGE",
        ));
    }
    // 2. Parameters: named markers, each in the header; every header parameter used.
    let used = markers(qt)?;
    for (m, offset) in &used {
        if !header.iter().any(|h| &h.name == m) {
            return Err(Error::new(
                code::QUERY_PARAMS,
                at(*offset),
                format!("${m} is not a parameter of {name}"),
            ));
        }
    }
    for h in header {
        if !used.iter().any(|(m, _)| m == &h.name) {
            return Err(Error::new(
                code::QUERY_PARAMS,
                h.pos,
                format!("parameter {} is never used in the text", h.name),
            ));
        }
    }
    // 3. Bind, with the header's types.
    let given: Vec<(String, Type)> = header
        .iter()
        .map(|h| (format!("${}", h.name), h.ty.clone()))
        .collect();
    let st =
        bind_statement(src, &parsed, cx.catalog, &mut Session::default(), &given).map_err(|e| {
            Error::crossql(
                code::QUERY_BIND,
                e.code.as_str(),
                at(e.span.start),
                e.message.clone(),
            )
        })?;
    let statement = kind_of(&st).ok_or_else(|| {
        Error::new(
            code::QUERY_KIND,
            at(parsed.span.start),
            "a declared query is one query, INSERT, UPDATE, DELETE or MERGE",
        )
    })?;
    // 4. `returns t`.
    let rows = match (returns, statement) {
        (Some(t), StatementKind::Query) => {
            check_returns(cx, &st, t, pos)?;
            Rows::Entity(t.to_string())
        }
        (Some(_), _) => {
            return Err(Error::new(
                code::QUERY_RETURNS,
                pos,
                format!("{name} changes data, so it can't have `returns`"),
            ));
        }
        (None, StatementKind::Query) => Rows::View,
        (None, _) => Rows::None,
    };
    // 5. Plan under FORBID.
    let ir = crossdb_lower::lower(&st, Dialect::CrossQl1).map_err(|e| {
        Error::crossql(
            code::QUERY_PLAN,
            e.code,
            at(e.span.start),
            e.message.clone(),
        )
    })?;
    let plan = match plan_statement(&st, &ir, cx.catalog, ScanPolicy::Forbid) {
        Ok(Planned::Run(p)) => p,
        Ok(Planned::Explain(_)) => {
            return Err(Error::new(
                code::QUERY_KIND,
                pos,
                "EXPLAIN can't be declared",
            ));
        }
        Err(e) if e.code == "CQ-PLAN-0001" => {
            return Err(Error::crossql(
                code::QUERY_SCAN,
                e.code,
                pos,
                format!("{name}: {}", e.message),
            ));
        }
        Err(e) => {
            return Err(Error::crossql(
                code::QUERY_PLAN,
                e.code,
                pos,
                format!("{name}: {}", e.message),
            ));
        }
    };
    // 6. Signature.
    let columns = match statement {
        StatementKind::Query => st
            .results
            .first()
            .map(|r| columns(&st.tree.rels[r.0 as usize].columns))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    let reads = plan
        .accesses()
        .into_iter()
        .map(|a| ReadSig {
            table: a.table.last().cloned().unwrap_or_default(),
            access: a.method.name(),
            index: a.index.clone(),
            columns: a.seek_names.clone(),
            exempt: if a.method == Method::FullScan {
                a.exemption.as_ref().map(|(p, _)| p.clone())
            } else {
                None
            },
        })
        .collect();
    Ok(QuerySig {
        name: name.to_string(),
        pos,
        statement,
        rows,
        params: header
            .iter()
            .map(|h| ParamSig {
                name: h.name.clone(),
                ty: h.ty.clone(),
                nullable: h.nullable,
            })
            .collect(),
        columns,
        reads,
        run: render::run_text(cx, src, &parsed),
    })
}

/// Parses `qt` as exactly one statement.
pub fn parse_one(qt: &QueryText) -> Result<ParsedStatement, Error> {
    let at = |offset: u32| text::pos(qt, offset as usize);
    let script = parse(&qt.text, Dialect::CrossQl1);
    if let Some(d) = script.primary() {
        return Err(Error::crossql(
            code::QUERY_SYNTAX,
            d.code.as_str(),
            at(d.span.start),
            d.message.clone(),
        ));
    }
    match script.statements.len() {
        0 => Err(Error::new(
            code::QUERY_KIND,
            at(0),
            "the text holds no statement",
        )),
        1 => Ok(script.statements.into_iter().next().expect("one")),
        _ => Err(Error::new(
            code::QUERY_KIND,
            at(script.statements[1].span.start),
            "the text holds more than one statement",
        )),
    }
}

fn allowed_body(b: &StatementBody) -> bool {
    matches!(
        b,
        StatementBody::Query(_)
            | StatementBody::Gql(_)
            | StatementBody::Insert(_)
            | StatementBody::Update(_)
            | StatementBody::Delete(_)
            | StatementBody::Merge(_)
    )
}

/// The parameter markers of the text, in order: each named marker's name and offset. A positional marker (`?`,
/// `$1`) or a substituted one (`$$name`) is `query-params`.
pub fn markers(qt: &QueryText) -> Result<Vec<(String, u32)>, Error> {
    let mut out = Vec::new();
    for t in lex_script(&qt.text, Dialect::CrossQl1) {
        let s = t.span.start as usize..t.span.end as usize;
        let positional = || {
            Error::new(
                code::QUERY_PARAMS,
                text::pos(qt, t.span.start as usize),
                "parameters are named: $name (a positional marker can't be declared)",
            )
        };
        match t.kind {
            Tok::Param => match param_of(&qt.text[s]) {
                Param::Named {
                    name,
                    substituted: false,
                } if !name.bytes().all(|b| b.is_ascii_digit()) => {
                    out.push((name.to_string(), t.span.start));
                }
                _ => return Err(positional()),
            },
            Tok::Punct(P::Question) => return Err(positional()),
            _ => {}
        }
    }
    Ok(out)
}

/// The statement kind of a bound statement, or `None` for one a declared query can't be.
pub fn kind_of(st: &Statement) -> Option<StatementKind> {
    if st.explain.is_some() {
        return None;
    }
    match st.kind {
        Kind::Query if st.results.len() == 1 => Some(StatementKind::Query),
        Kind::Change => match &st.tree.rels[st.root?.0 as usize].op {
            RelOp::Insert { .. } => Some(StatementKind::Insert),
            RelOp::Update { .. } => Some(StatementKind::Update),
            RelOp::Delete { .. } => Some(StatementKind::Delete),
            RelOp::Merge { .. } => Some(StatementKind::Merge),
            _ => None,
        },
        _ => None,
    }
}

/// The signature columns of a relation's output.
pub fn columns(cols: &[Column]) -> Vec<ColumnSig> {
    cols.iter()
        .map(|c| ColumnSig {
            name: c.name.as_ref().map(|n| n.text.clone()),
            ty: c.ty.clone(),
            nullable: c.nullable,
            collation: c
                .collation
                .as_ref()
                .and_then(|k| k.name().map(str::to_string)),
        })
        .collect()
}

/// Decision 18: the result is every column of `t`, in schema order, each read straight from `t`.
fn check_returns(cx: &Context, st: &Statement, t: &str, pos: orm_schema::Pos) -> Result<(), Error> {
    let table = cx
        .model
        .table(t)
        .expect("orm-schema checked the table exists");
    let root = st.results[0];
    let out = &st.tree.rels[root.0 as usize].columns;
    let fail = |why: String| Err(Error::new(code::QUERY_RETURNS, pos, why));
    if out.len() != table.columns.len() {
        return fail(format!(
            "returns {t}, but the result has {} column(s) and {t} has {}",
            out.len(),
            table.columns.len()
        ));
    }
    for (i, c) in table.columns.iter().enumerate() {
        let straight = origin::origin(&st.tree, root, i).is_some_and(|(from, col)| {
            col == i && from.name.last().matches(&crossdb_catalog::Ident::new(t))
        });
        let named = out[i]
            .name
            .as_ref()
            .is_some_and(|n| n.matches(&crossdb_catalog::Ident::new(c.name.as_str())));
        if !straight || !named {
            return fail(format!(
                "returns {t}, but result column {} isn't {t}.{} read straight from {t}",
                i + 1,
                c.name
            ));
        }
    }
    let (entity, _) = origin::source(&st.tree, root, 0).expect("checked above");
    check_joins(cx, st, root, entity, t).map_err(|why| Error::new(code::QUERY_RETURNS, pos, why))
}

/// Decision 18: under `returns t`, every join only filters. Its other side is one table, and its `ON` equates every
/// column of one of that table's candidate keys (the primary key or a unique key) with a column of the rest, a
/// parameter or a literal, so it
/// matches at most one row and never repeats a row of `t`.
fn check_joins(
    cx: &Context,
    st: &Statement,
    rel: crossdb_bind::bound::RelId,
    entity: crossdb_bind::bound::RelId,
    t: &str,
) -> Result<(), String> {
    let tree = &st.tree;
    let r = &tree.rels[rel.0 as usize];
    if let RelOp::Join { kind, lateral } = &r.op {
        let (left, right) = (r.inputs[0], r.inputs[1]);
        let (mine, other) = if origin::contains(tree, left, entity) {
            (left, right)
        } else {
            (right, left)
        };
        let fail = |why: &str| Err(format!("returns {t}, but {why}"));
        if *kind != crossdb_bind::bound::JoinKind::Inner || *lateral {
            return fail("only an inner join that matches at most one row may join it");
        }
        let Some(table_rel) = origin::single_table(tree, other) else {
            return fail("a join's other side isn't a single table");
        };
        let RelOp::Table(other_table) = &tree.rels[table_rel.0 as usize].op else {
            unreachable!("single_table returns a table scan")
        };
        let name = other_table.name.last().text.clone();
        let model = cx.model.tables.iter().find(|m| {
            crossdb_catalog::Ident::new(m.name.as_str()).matches(other_table.name.last())
        });
        let mut pairs = Vec::new();
        let all_eq = r
            .exprs
            .first()
            .is_some_and(|&on| crate::policy::conjuncts(tree, on, &mut pairs));
        let side = |e: &crossdb_bind::bound::Expr| match e.kind {
            crossdb_bind::bound::ExprKind::Column {
                levels: 0,
                rel,
                index,
            } => origin::source(tree, rel, index),
            _ => None,
        };
        let mut bound = Vec::new();
        for (a, b) in pairs {
            for (x, y) in [(a, b), (b, a)] {
                // The other operand is a column of the rest of the query, a parameter or a literal.
                let fixed = match y.kind {
                    crossdb_bind::bound::ExprKind::Param(_)
                    | crossdb_bind::bound::ExprKind::Literal(_) => true,
                    _ => side(y).is_some_and(|(yr, _)| yr != table_rel),
                };
                if let Some((xr, xc)) = side(x)
                    && xr == table_rel
                    && fixed
                {
                    bound.push(xc);
                }
            }
        }
        let keyed = all_eq
            && model.is_some_and(|m| {
                m.candidate_keys()
                    .any(|k| !k.is_empty() && k.iter().all(|c| bound.contains(c)))
            });
        if !keyed {
            return Err(format!(
                "returns {t}, but its join to {name} doesn't equate every column of a key of {name}, so it can repeat rows"
            ));
        }
        return check_joins(cx, st, mine, entity, t);
    }
    match &r.op {
        RelOp::Filter
        | RelOp::Sort(_)
        | RelOp::Limit { .. }
        | RelOp::Extend
        | RelOp::Project { .. } => r
            .inputs
            .first()
            .map_or(Ok(()), |&i| check_joins(cx, st, i, entity, t)),
        _ => Ok(()),
    }
}
