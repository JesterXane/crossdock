//! Data change (`INSERT`, `UPDATE`, `DELETE`, `MERGE`, `TRUNCATE`), schema statements and session commands.

use std::sync::Arc;

use crossdb_catalog::{
    Check, Column as CatColumn, ElementTable, Endpoint, ForeignKey, Generated, Ident, Index,
    IndexKind, Key, Label, Name, PathPart, Property, PropertyGraph, QueryPath, Table, TableModel,
};
use crossdb_crossql::ast::{self, ColumnConstraint, ColumnOption, TableConstraintKind};
use crossdb_crossql::keywords::Kw;
use crossdb_crossql::print::Clause;
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use super::{Binder, Cx, Result, Scope, ident, name};
use crate::bound::{
    Action, Column, Ddl, ExprId, Kind, MergeAction, MergeWhen, ObjectRef, RelId, RelOp,
    SessionAction, SessionItem, SetItem, Transaction, TxnAction,
};
use crate::error::Code;
use crate::types::{self, Ty};

/// The text of a string literal: its parts joined, quotes removed and doubled quotes undone.
pub(crate) fn string_value(src: &str, l: &ast::Literal) -> String {
    let mut out = String::new();
    for p in &l.parts {
        let t = p.text(src);
        let start = t.find('\'').map_or(0, |i| i + 1);
        let end = t.rfind('\'').filter(|&e| e >= start).unwrap_or(t.len());
        out.push_str(&t[start..end].replace("''", "'"));
    }
    out
}

/// The span of a literal's strings.
fn literal_span(l: &ast::Literal) -> Span {
    l.parts.iter().copied().reduce(Span::to).unwrap_or_default()
}

impl Binder<'_> {
    fn table_named(&self, n: &ast::Name) -> Result<Arc<Table>> {
        let nm = name(n);
        self.catalog
            .table(&nm)
            .ok_or_else(|| self.err(Code::Name0001, n.span, format!("no table is named {nm}")))
    }

    /// The column of `t` named `c`, or `CQ-NAME-0002`.
    fn table_column(&self, t: &Table, c: &ast::Ident) -> Result<usize> {
        let i = ident(c);
        match t.find(&i)[..] {
            [k] => Ok(k),
            [] => Err(self.err(
                Code::Name0002,
                c.span,
                format!("{} has no column {i}", t.name),
            )),
            _ => Err(self.err(
                Code::Name0003,
                c.span,
                format!("{i} matches more than one column of {}", t.name),
            )),
        }
    }

    fn table_columns(&self, t: &Table, cs: &[ast::Ident]) -> Result<Vec<usize>> {
        cs.iter().map(|c| self.table_column(t, c)).collect()
    }

    /// A scan of `t` whose columns, qualified by `alias` or the table's name, form the current scope's entries.
    fn scan_scope(
        &mut self,
        t: &Arc<Table>,
        alias: Option<&ast::Alias>,
        span: Span,
    ) -> Result<RelId> {
        let q = alias.map(|a| ident(&a.name));
        let (r, _) = self.named_table(&t.name, span, q)?;
        self.add_entries(r, alias, Some(t))?;
        Ok(r)
    }

    /// A scope over a table being defined (for `CHECK` and generated columns).
    fn definition_scope(&mut self, t: &Table, span: Span) -> Scope {
        let cols: Vec<Column> = t
            .columns
            .iter()
            .map(|c| Column {
                name: Some(c.name.clone()),
                qualifier: Some(t.name.last().clone()),
                ty: c.ty.clone(),
                nullable: c.nullable,
                collation: (c.ty == Type::Text).then(|| match &c.collation {
                    Some(k) => crate::collation::Coll::Implicit(k.clone()),
                    None => crate::collation::Coll::Default,
                }),
                model: Default::default(),
            })
            .collect();
        let r = self.rel(RelOp::Values { rows: 0 }, vec![], vec![], cols, span);
        Scope {
            entries: self.entries(r, None, None),
            ..Scope::default()
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Data change

    pub fn insert(&mut self, i: &ast::Insert, span: Span) -> Result<RelId> {
        let ast::Insert::Sql {
            table,
            columns,
            source,
            ..
        } = i;
        let t = self.table_named(table)?;
        let targets: Vec<usize> = if columns.is_empty() {
            (0..t.columns.len()).collect()
        } else {
            self.table_columns(&t, columns)?
        };
        let rows = match source {
            ast::InsertSource::DefaultValues => {
                self.need(
                    ObjectRef::Table(t.name.to_string()),
                    Action::Insert,
                    vec![],
                    span,
                );
                let v = self.rel(RelOp::Values { rows: 1 }, vec![], vec![], vec![], span);
                return Ok(self.rel(
                    RelOp::Insert {
                        table: t,
                        columns: vec![],
                    },
                    vec![v],
                    vec![],
                    vec![],
                    span,
                ));
            }
            ast::InsertSource::Query(q) => {
                let qq = &self.ast[*q];
                if let ast::SetExpr::Values(rows) = &self.ast[qq.body]
                    && qq.with.is_none()
                    && qq.order_by.is_empty()
                    && qq.paging.is_none()
                    && qq.pipes.is_empty()
                {
                    self.insert_values(&t, &targets, rows, self.ast.span(*q))?
                } else {
                    self.subquery(*q)?
                }
            }
        };
        let arity_span = match source {
            ast::InsertSource::Query(q) => self.ast.span(*q),
            ast::InsertSource::DefaultValues => span,
        };
        self.insert_rows(rows, &t.name, table.span, columns, span, arity_span)
    }

    /// `INSERT ... VALUES`: each row has one value per target column (`CQ-DML-0001` at the row), converted to it.
    fn insert_values(
        &mut self,
        t: &Table,
        targets: &[usize],
        rows: &[ast::Id<ast::Expr>],
        span: Span,
    ) -> Result<RelId> {
        let mut exprs = Vec::new();
        for r in rows {
            let vals: Vec<ast::Id<ast::Expr>> = match &self.ast[*r] {
                ast::Expr::Parenthesized(l) | ast::Expr::Row(l) => l.clone(),
                _ => vec![*r],
            };
            if vals.len() != targets.len() {
                return Err(self.err(
                    Code::Dml0001,
                    self.ast.span(*r),
                    format!(
                        "INSERT has {} values for {} target columns",
                        vals.len(),
                        targets.len()
                    ),
                ));
            }
            for (v, k) in vals.iter().zip(targets) {
                let x = self.expr(*v, Cx::plain())?;
                exprs.push(self.assign(x, &t.columns[*k].ty)?);
            }
        }
        let cols = targets
            .iter()
            .map(|k| {
                let c = &t.columns[*k];
                Self::column(Some(c.name.clone()), c.ty.clone(), true)
            })
            .collect();
        Ok(self.rel(
            RelOp::Values { rows: rows.len() },
            vec![],
            exprs,
            cols,
            span,
        ))
    }

    /// Converts a value for storing in a column of type `to` (`DEFAULT` takes the column's type).
    fn assign(&mut self, x: ExprId, to: &Type) -> Result<ExprId> {
        match self.ty(x).clone() {
            Ty::Unknown => {
                self.set_type(x, to);
                Ok(x)
            }
            Ty::Known(t) if t == *to => Ok(x),
            Ty::Known(t) if types::assignable(&t, to) => Ok(self.cast(x, to, true)),
            Ty::Known(t) => Err(self.err(
                Code::Type0001,
                self.span_of(x),
                format!(
                    "a {} value can't be stored in a {} column",
                    t.name(),
                    to.name()
                ),
            )),
        }
    }

    fn set_clauses(
        &mut self,
        t: &Table,
        set: &[ast::SetClause],
        exprs: &mut Vec<ExprId>,
        cols: &mut Vec<usize>,
    ) -> Result<Vec<SetItem>> {
        let mut items = Vec::new();
        for s in set {
            match s {
                ast::SetClause::Path { target, value } => {
                    let k = self.table_column(t, &target[0])?;
                    let x = self.expr(*value, Cx::plain())?;
                    let x = if target.len() == 1 {
                        self.assign(x, &t.columns[k].ty)?
                    } else {
                        x
                    };
                    exprs.push(x);
                    cols.push(k);
                    items.push(SetItem {
                        columns: vec![k],
                        path: target[1..].iter().map(|i| i.value.to_string()).collect(),
                        value: x,
                    });
                }
                ast::SetClause::Row { targets, value } => {
                    let ks = self.table_columns(t, targets)?;
                    let x = self.expr(*value, Cx::plain())?;
                    exprs.push(x);
                    cols.extend(ks.iter().copied());
                    items.push(SetItem {
                        columns: ks,
                        path: vec![],
                        value: x,
                    });
                }
            }
        }
        Ok(items)
    }

    pub fn update(&mut self, u: &ast::Update, span: Span) -> Result<RelId> {
        let t = self.table_named(&u.table)?;
        self.with_scope(Scope::default(), |b| {
            let mut r = b.scan_scope(&t, u.alias.as_ref(), u.table.span)?;
            if let Some(w) = u.where_ {
                let c = b.boolean(w, Cx::plain())?;
                r = b.filter(r, c);
            }
            let mut exprs = Vec::new();
            let mut cols = Vec::new();
            let set = b.set_clauses(&t, &u.set, &mut exprs, &mut cols)?;
            b.need(
                ObjectRef::Table(t.name.to_string()),
                Action::Update,
                cols.iter()
                    .map(|k| t.columns[*k].name.text.clone())
                    .collect(),
                span,
            );
            Ok(b.rel(
                RelOp::Update {
                    table: t.clone(),
                    set,
                },
                vec![r],
                exprs,
                vec![],
                span,
            ))
        })
    }

    pub fn delete(&mut self, d: &ast::Delete, span: Span) -> Result<RelId> {
        let t = self.table_named(&d.table)?;
        self.with_scope(Scope::default(), |b| {
            let mut r = b.scan_scope(&t, d.alias.as_ref(), d.table.span)?;
            if let Some(w) = d.where_ {
                let c = b.boolean(w, Cx::plain())?;
                r = b.filter(r, c);
            }
            b.need(
                ObjectRef::Table(t.name.to_string()),
                Action::Delete,
                vec![],
                span,
            );
            Ok(b.rel(
                RelOp::Delete { table: t.clone() },
                vec![r],
                vec![],
                vec![],
                span,
            ))
        })
    }

    pub fn merge(&mut self, m: &ast::Merge, span: Span) -> Result<RelId> {
        let t = self.table_named(&m.target)?;
        self.with_scope(Scope::default(), |b| {
            let target = b.scan_scope(&t, m.alias.as_ref(), m.target.span)?;
            let source = b.table_ref(m.source)?;
            let on = b.boolean(m.on, Cx::plain())?;
            let j = b.join_rels(
                target,
                source,
                crate::bound::JoinKind::Full,
                false,
                Some(on),
                span,
            );
            let mut exprs = Vec::new();
            let mut whens = Vec::new();
            for w in &m.whens {
                let cond = match w.and {
                    Some(a) => {
                        let c = b.boolean(a, Cx::plain())?;
                        exprs.push(c);
                        Some(c)
                    }
                    None => None,
                };
                let action = match &w.action {
                    ast::MergeAction::Update(set) => {
                        let mut cols = Vec::new();
                        let items = b.set_clauses(&t, set, &mut exprs, &mut cols)?;
                        b.need(
                            ObjectRef::Table(t.name.to_string()),
                            Action::Update,
                            cols.iter()
                                .map(|k| t.columns[*k].name.text.clone())
                                .collect(),
                            span,
                        );
                        MergeAction::Update(items)
                    }
                    ast::MergeAction::Delete => {
                        b.need(
                            ObjectRef::Table(t.name.to_string()),
                            Action::Delete,
                            vec![],
                            span,
                        );
                        MergeAction::Delete
                    }
                    ast::MergeAction::Insert { columns, values } => {
                        let targets: Vec<usize> = if columns.is_empty() {
                            (0..t.columns.len()).collect()
                        } else {
                            b.table_columns(&t, columns)?
                        };
                        let mut bound = None;
                        if let Some(vs) = values {
                            if vs.len() != targets.len() {
                                let s = b.ast.span(vs[0]).to(b.ast.span(*vs.last().expect("one")));
                                return Err(b.err(
                                    Code::Dml0001,
                                    s,
                                    format!(
                                        "INSERT has {} values for {} target columns",
                                        vs.len(),
                                        targets.len()
                                    ),
                                ));
                            }
                            let mut xs = Vec::new();
                            for (v, k) in vs.iter().zip(&targets) {
                                let x = b.expr(*v, Cx::plain())?;
                                let x = b.assign(x, &t.columns[*k].ty)?;
                                exprs.push(x);
                                xs.push(x);
                            }
                            bound = Some(xs);
                        }
                        b.need(
                            ObjectRef::Table(t.name.to_string()),
                            Action::Insert,
                            targets
                                .iter()
                                .map(|k| t.columns[*k].name.text.clone())
                                .collect(),
                            span,
                        );
                        MergeAction::Insert {
                            columns: targets,
                            values: bound,
                        }
                    }
                };
                whens.push(MergeWhen {
                    matched: w.matched,
                    cond,
                    action,
                });
            }
            Ok(b.rel(
                RelOp::Merge {
                    table: t.clone(),
                    on,
                    whens,
                },
                vec![j],
                exprs,
                vec![],
                span,
            ))
        })
    }

    pub fn truncate(&mut self, n: &ast::Name) -> Result<RelId> {
        let t = self.table_named(n)?;
        self.need(
            ObjectRef::Table(t.name.to_string()),
            Action::Truncate,
            vec![],
            n.span,
        );
        Ok(self.rel(RelOp::Truncate { table: t }, vec![], vec![], vec![], n.span))
    }

    // -----------------------------------------------------------------------------------------------------------
    // Tables

    /// The span of `ON COMMIT ... ROWS` after a table's elements.
    fn on_commit_span(&self, from: u32, to: u32) -> Span {
        let commit = self.word_between(from, to, "COMMIT");
        match commit {
            Some(c) => {
                let on = self.word_between(from, c.start, "ON").unwrap_or(c);
                let rows = self.word_between(c.end, to, "ROWS").unwrap_or(c);
                on.to(rows)
            }
            None => Span::new(from, to),
        }
    }

    /// A column definition's catalog column. `base`: the input column a pipe `CREATE TABLE` refines.
    fn column_definition(
        &mut self,
        d: ast::Id<ast::ColumnDefinition>,
        base: Option<&Column>,
        t: &mut Table,
    ) -> Result<()> {
        let ast = self.ast;
        let def = &ast[d];
        let ty = self.ast_type(def.ty)?;
        if let Some(b) = base
            && b.ty != ty
            && !types::assignable(&b.ty, &ty)
        {
            return Err(self.err(
                Code::Type0001,
                self.ast.span(d),
                format!(
                    "the input column {} is {}, which can't be stored as {}",
                    ident(&def.name),
                    b.ty.name(),
                    ty.name()
                ),
            ));
        }
        let mut c = CatColumn::new(ident(&def.name), ty.clone());
        c.nullable = base.is_none_or(|b| b.nullable);
        let k = t.columns.len();
        let mut pending: Vec<ast::ColumnConstraint> = Vec::new();
        for o in &def.options {
            match o {
                ColumnOption::Default(e) => {
                    let x = self.with_scope(Scope::default(), |b| b.expr(*e, Cx::plain()))?;
                    self.assign(x, &ty)?;
                    c.default = Some(self.text(self.ast.span(*e)).to_string());
                }
                ColumnOption::Generated { always, expr } => {
                    c.generated = match expr {
                        None => Generated::Identity { always: *always },
                        Some(e) => Generated::Expression {
                            text: self.text(self.ast.span(*e)).to_string(),
                        },
                    };
                }
                ColumnOption::Collate(n) => {
                    if ty != Type::Text {
                        return Err(self.err(
                            Code::Type0001,
                            n.span,
                            format!(
                                "COLLATE needs a TEXT column, and {} is {}",
                                c.name,
                                ty.name()
                            ),
                        ));
                    }
                    let written = n
                        .parts
                        .last()
                        .map(|p| p.value.to_string())
                        .unwrap_or_default();
                    let canonical = crate::collation::resolve(&written).map_err(|why| {
                        self.err(
                            Code::Coll0003,
                            n.span,
                            format!("no collation is named \"{written}\": {why}"),
                        )
                    })?;
                    c.collation = Some(canonical);
                }
                ColumnOption::Reason { kind, text } => {
                    let s = string_value(self.src, text);
                    match kind {
                        ast::ReasonKind::Nullable => c.nullable_reason = Some(s),
                        ast::ReasonKind::Atomic => c.atomic_reason = Some(s),
                    }
                }
                ColumnOption::Constraint {
                    name: cn,
                    constraint,
                } => match constraint {
                    ColumnConstraint::NotNull => c.nullable = false,
                    ColumnConstraint::Null => c.nullable = true,
                    ColumnConstraint::PrimaryKey => {
                        c.nullable = false;
                        t.primary_key = Some(Key {
                            name: cn.as_ref().map(ident),
                            columns: vec![k],
                            descending: Vec::new(),
                        });
                    }
                    ColumnConstraint::Unique => t.unique.push(Key {
                        name: cn.as_ref().map(ident),
                        columns: vec![k],
                        descending: Vec::new(),
                    }),
                    ColumnConstraint::JsonSchema(l) => {
                        c.json_schema = Some(self.column_json_schema(&ty, l)?);
                    }
                    other => pending.push(other.clone()),
                },
            }
        }
        t.columns.push(c);
        for p in pending {
            match p {
                ColumnConstraint::References(r) => {
                    let fk = self.foreign_key(t, None, vec![k], &r)?;
                    t.foreign_keys.push(fk);
                }
                ColumnConstraint::Check(e) => {
                    let check = self.check(t, None, e)?;
                    t.checks.push(check);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn foreign_key(
        &mut self,
        t: &Table,
        n: Option<&ast::Ident>,
        columns: Vec<usize>,
        r: &ast::References,
    ) -> Result<ForeignKey> {
        let target = name(&r.table);
        let referenced: Vec<Ident> = r.columns.iter().map(ident).collect();
        // A missing target is DB 25's to check (decision 20); an existing one must have the columns.
        let found = if target.matches(&t.name) {
            Some(Arc::new(t.clone()))
        } else {
            self.catalog.table(&target)
        };
        if let Some(rt) = found {
            let rcols = if r.columns.is_empty() {
                rt.primary_key
                    .as_ref()
                    .map(|k| k.columns.clone())
                    .unwrap_or_default()
            } else {
                self.table_columns(&rt, &r.columns)?
            };
            if rcols.len() != columns.len() {
                return Err(self.err(
                    Code::Type0001,
                    r.table.span,
                    format!(
                        "the foreign key has {} columns, and the referenced key {}",
                        columns.len(),
                        rcols.len()
                    ),
                ));
            }
            for (a, b) in columns.iter().zip(&rcols) {
                let (x, y) = (&t.columns[*a].ty, &rt.columns[*b].ty);
                if types::common(x, y).is_none() {
                    return Err(self.err(
                        Code::Type0001,
                        r.table.span,
                        format!(
                            "{} is {}, and the column it references is {}",
                            t.columns[*a].name,
                            x.name(),
                            y.name()
                        ),
                    ));
                }
            }
            self.need(
                ObjectRef::Table(rt.name.to_string()),
                Action::References,
                vec![],
                r.table.span,
            );
        }
        Ok(ForeignKey {
            name: n.map(ident),
            columns,
            table: target,
            referenced,
        })
    }

    fn check(&mut self, t: &Table, n: Option<&ast::Ident>, e: ast::Id<ast::Expr>) -> Result<Check> {
        let span = self.ast.span(e);
        let s = self.definition_scope(t, span);
        self.with_scope(s, |b| b.boolean(e, Cx::plain()))?;
        Ok(Check {
            name: n.map(ident),
            text: self.text(span).to_string(),
        })
    }

    fn table_constraint(&mut self, c: ast::Id<ast::TableConstraint>, t: &mut Table) -> Result<()> {
        let ast = self.ast;
        let tc = &ast[c];
        let n = tc.name.as_ref().map(ident);
        match &tc.kind {
            TableConstraintKind::PrimaryKey(cols) => {
                let names: Vec<ast::Ident> = cols.iter().map(|(c, _)| c.clone()).collect();
                let ks = self.table_columns(t, &names)?;
                for k in &ks {
                    t.columns[*k].nullable = false;
                }
                let descending = if cols.iter().any(|(_, asc)| *asc == Some(false)) {
                    cols.iter().map(|(_, asc)| *asc == Some(false)).collect()
                } else {
                    Vec::new()
                };
                t.primary_key = Some(Key {
                    name: n,
                    columns: ks,
                    descending,
                });
            }
            TableConstraintKind::Unique(cols) => {
                let ks = self.table_columns(t, cols)?;
                t.unique.push(Key {
                    name: n,
                    columns: ks,
                    descending: Vec::new(),
                });
            }
            TableConstraintKind::ForeignKey {
                columns,
                references,
            } => {
                let ks = self.table_columns(t, columns)?;
                let fk = self.foreign_key(t, tc.name.as_ref(), ks, references)?;
                t.foreign_keys.push(fk);
            }
            TableConstraintKind::Check(e) => {
                let ch = self.check(t, tc.name.as_ref(), *e)?;
                t.checks.push(ch);
            }
            TableConstraintKind::Rule5(d) => match d {
                ast::Rule5Declaration::BusinessKey(cols) => {
                    let ks = self.table_columns(t, cols)?;
                    t.rule5.business_keys.push(Key {
                        name: n,
                        columns: ks,
                        descending: Vec::new(),
                    });
                }
                ast::Rule5Declaration::FunctionalDependency { from, to } => {
                    let f = self.table_columns(t, from)?;
                    let g = self.table_columns(t, to)?;
                    t.rule5.functional.push((f, g));
                }
                ast::Rule5Declaration::MultivaluedDependency { from, to } => {
                    let f = self.table_columns(t, from)?;
                    let g = self.table_columns(t, to)?;
                    t.rule5.multivalued.push((f, g));
                }
                ast::Rule5Declaration::Path {
                    name: pn,
                    columns,
                    allow_scan,
                } => {
                    let ks = self.table_columns(t, columns)?;
                    t.rule5.paths.push(QueryPath {
                        name: ident(pn),
                        columns: ks,
                        allow_scan: allow_scan.as_ref().map(|r| string_value(self.src, r)),
                    });
                }
                ast::Rule5Declaration::JoinDependency(parts) => {
                    let mut out = Vec::new();
                    for p in parts {
                        out.push(self.table_columns(t, p)?);
                    }
                    t.rule5.join.push(out);
                }
            },
        }
        Ok(())
    }

    /// A `CREATE TABLE`'s table. `input`: the pipe's input, whose columns the table takes (refined by the list).
    fn table_definition(
        &mut self,
        c: ast::Id<ast::CreateTable>,
        input: Option<RelId>,
    ) -> Result<Table> {
        let ast = self.ast;
        let ct = &ast[c];
        let span = self.ast.span(c);
        let mut t = Table::new(name(&ct.name), Vec::new());
        t.temporary = ct.temporary;
        t.on_commit_preserve = ct.on_commit_preserve;
        if ct.on_commit_preserve.is_some() && !ct.temporary {
            let from = ct
                .elements
                .last()
                .map(|e| match e {
                    ast::TableElement::Column(d) => self.ast.span(*d).end,
                    ast::TableElement::Constraint(k) => self.ast.span(*k).end,
                })
                .unwrap_or(ct.name.span.end);
            // The clause's span starts where the element list's `)` ends.
            let close = self
                .text(Span::new(from, span.end))
                .find(')')
                .map_or(from, |i| from + i as u32 + 1);
            let at = self.on_commit_span(close, span.end);
            return Err(self.err(
                Code::Ddl0004,
                Span::new(close, at.end),
                "ON COMMIT is only for a TEMPORARY table",
            ));
        }
        let defs: Vec<ast::Id<ast::ColumnDefinition>> = ct
            .elements
            .iter()
            .filter_map(|e| match e {
                ast::TableElement::Column(d) => Some(*d),
                ast::TableElement::Constraint(_) => None,
            })
            .collect();
        match input {
            None => {
                for d in &defs {
                    self.column_definition(*d, None, &mut t)?;
                }
            }
            Some(r) => {
                let incols = self.columns(r).to_vec();
                for d in &defs {
                    let n = ident(&ast[*d].name);
                    if !incols
                        .iter()
                        .any(|c| c.name.as_ref().is_some_and(|x| x.matches(&n)))
                    {
                        return Err(self.err(
                            Code::Ddl0005,
                            self.ast.span(*d),
                            format!("{n} isn't a column of the pipe's input"),
                        ));
                    }
                }
                for c in &incols {
                    let Some(n) = &c.name else {
                        return Err(self.err(Code::Ddl0005, span, "every column of the pipe's input needs a name to become a table column"));
                    };
                    match defs.iter().find(|d| ident(&ast[**d].name).matches(n)) {
                        Some(d) => self.column_definition(*d, Some(c), &mut t)?,
                        None => {
                            let mut col = CatColumn::new(n.clone(), c.ty.clone());
                            col.nullable = c.nullable;
                            if let Some(
                                crate::collation::Coll::Explicit(k)
                                | crate::collation::Coll::Implicit(k),
                            ) = &c.collation
                            {
                                col.collation = Some(k.clone());
                            }
                            t.columns.push(col);
                        }
                    }
                }
            }
        }
        for e in &ct.elements {
            if let ast::TableElement::Constraint(k) = e {
                self.table_constraint(*k, &mut t)?;
            }
        }
        self.table_options(ct, &mut t)?;
        self.check_key_value(&t, span)?;
        Ok(t)
    }

    /// `WITH (name = value, ...)` (DB 18 decisions 236, 253, 256, 257 and 263): `MODEL` as `RELATIONAL`, `KEY_VALUE`
    /// or `WIDE_COLUMN`, and `MAX_VERSIONS` as a whole number from 1 to 2^32 - 1 on a `WIDE_COLUMN` table, each at
    /// most once. Any other name or value, or a repeated option, is `CQ-DDL-0011`. Names and values are matched as
    /// identifiers, so `model = key_value` is the same.
    fn table_options(&self, ct: &ast::CreateTable, t: &mut Table) -> Result<()> {
        const TAKES: &str =
            "WITH takes MODEL = RELATIONAL, KEY_VALUE or WIDE_COLUMN, and MAX_VERSIONS = n";
        let mut model: Option<TableModel> = None;
        let mut max_versions: Option<(u32, Span)> = None;
        for o in &ct.options {
            let (value_span, word) = match &o.value {
                ast::TableOptionValue::Name(v) => (v.span, Some(ident(v))),
                ast::TableOptionValue::Number(s) => (*s, None),
            };
            let at = Span::new(o.name.span.start, value_span.end);
            let name = ident(&o.name);
            if Ident::new("MODEL").matches(&name) {
                if model.is_some() {
                    return Err(self.err(Code::Ddl0011, at, "MODEL is given twice"));
                }
                let m = match &word {
                    Some(v) if Ident::new("RELATIONAL").matches(v) => TableModel::Relational,
                    Some(v) if Ident::new("KEY_VALUE").matches(v) => TableModel::KeyValue,
                    Some(v) if Ident::new("WIDE_COLUMN").matches(v) => {
                        TableModel::WideColumn { max_versions: None }
                    }
                    _ => {
                        return Err(self.err(
                            Code::Ddl0011,
                            value_span,
                            format!(
                                "{} isn't a table model: MODEL takes RELATIONAL, KEY_VALUE or WIDE_COLUMN",
                                self.text(value_span)
                            ),
                        ));
                    }
                };
                model = Some(m);
            } else if Ident::new("MAX_VERSIONS").matches(&name) {
                if max_versions.is_some() {
                    return Err(self.err(Code::Ddl0011, at, "MAX_VERSIONS is given twice"));
                }
                let n = match word {
                    None => self.text(value_span).parse::<u32>().ok().filter(|n| *n > 0),
                    Some(_) => None,
                };
                let Some(n) = n else {
                    return Err(self.err(
                        Code::Ddl0011,
                        value_span,
                        format!(
                            "{} isn't a version count: MAX_VERSIONS takes a whole number from 1 to 4294967295",
                            self.text(value_span)
                        ),
                    ));
                };
                max_versions = Some((n, at));
            } else {
                return Err(self.err(
                    Code::Ddl0011,
                    o.name.span,
                    format!("{name} isn't a table option: {TAKES}"),
                ));
            }
        }
        t.model = model.unwrap_or_default();
        if let Some((n, at)) = max_versions {
            match &mut t.model {
                TableModel::WideColumn { max_versions } => *max_versions = Some(n),
                _ => {
                    return Err(self.err(
                        Code::Ddl0011,
                        at,
                        "MAX_VERSIONS needs MODEL = WIDE_COLUMN",
                    ));
                }
            }
        }
        Ok(())
    }

    /// `CQ-DDL-0010` when `t` is a `KEY_VALUE` or `WIDE_COLUMN` table (DB 18 decisions 252 and 261): it has no UIDs,
    /// which indexes and graph adjacency name rows by.
    fn not_key_value(&self, t: &Table, span: Span, what: &str) -> Result<()> {
        if t.model.is_keyed() {
            return Err(self.err(
                Code::Ddl0010,
                span,
                format!("{} table {} {what}", model_word(t.model), t.name),
            ));
        }
        Ok(())
    }

    /// A `KEY_VALUE` or `WIDE_COLUMN` table's limits (DB 18 decisions 252, 255, 258, 259, 261 and 264): a primary key,
    /// no `UNIQUE` constraint and no business key other than the primary key's columns; a `WIDE_COLUMN` table's shape
    /// besides (`CQ-DDL-0010`).
    pub(super) fn check_key_value(&self, t: &Table, span: Span) -> Result<()> {
        if !t.model.is_keyed() {
            return Ok(());
        }
        let m = model_word(t.model);
        let refuse = |msg: String| Err(self.err(Code::Ddl0010, span, msg));
        let Some(pk) = &t.primary_key else {
            return refuse(format!("{m} table {} needs a PRIMARY KEY", t.name));
        };
        let same = |cols: &[usize]| {
            let mut a = cols.to_vec();
            let mut b = pk.columns.clone();
            a.sort_unstable();
            b.sort_unstable();
            a == b
        };
        if t.unique.iter().any(|k| !same(&k.columns)) {
            return refuse(format!(
                "{m} table {} takes no UNIQUE constraint beyond its primary key",
                t.name
            ));
        }
        if t.rule5.business_keys.iter().any(|k| !same(&k.columns)) {
            return refuse(format!(
                "{m} table {} takes no business key other than its primary key",
                t.name
            ));
        }
        if matches!(t.model, TableModel::WideColumn { .. }) {
            let n = pk.columns.len();
            if n < 3 {
                return refuse(format!(
                    "WIDE_COLUMN table {}'s primary key is (row key columns, qualifier, version DESC): it needs at least three columns",
                    t.name
                ));
            }
            let version = &t.columns[pk.columns[n - 1]];
            if pk.descending.get(n - 1) != Some(&true) {
                return refuse(format!(
                    "WIDE_COLUMN table {}'s version column {} must be the primary key's last column, sorted DESC",
                    t.name, version.name
                ));
            }
            if !matches!(version.ty, Type::Timestamp | Type::TimestampTz) {
                return refuse(format!(
                    "WIDE_COLUMN table {}'s version column {} must be a TIMESTAMP or TIMESTAMP WITH TIME ZONE",
                    t.name, version.name
                ));
            }
            let values = t.columns.len() - n;
            if values != 1 {
                return refuse(format!(
                    "WIDE_COLUMN table {} needs exactly one column besides its primary key, not {values}",
                    t.name
                ));
            }
        }
        Ok(())
    }

    /// Checks that `CREATE TABLE` may create `t` (`CQ-DDL-0001`).
    fn check_create(&self, t: &Table, ct: &ast::CreateTable) -> Result<()> {
        if ct.or_replace || ct.if_not_exists {
            return Ok(());
        }
        if let Some(old) = self.catalog.table(&t.name)
            && old.temporary == t.temporary
        {
            return Err(self.err(
                Code::Ddl0001,
                ct.name.span,
                format!("a table named {} already exists", t.name),
            ));
        }
        Ok(())
    }

    pub fn create_table(&mut self, c: ast::Id<ast::CreateTable>) -> Result<Ddl> {
        let t = self.table_definition(c, None)?;
        let ct = &self.ast[c];
        self.check_create(&t, ct)?;
        self.need(
            ObjectRef::Table(t.name.to_string()),
            Action::Create,
            vec![],
            ct.name.span,
        );
        let (columns, constraints) = self.table_elements(ct);
        Ok(Ddl::CreateTable {
            table: t,
            or_replace: ct.or_replace,
            if_not_exists: ct.if_not_exists,
            columns,
            constraints,
        })
    }

    pub fn pipe_create_table(
        &mut self,
        rel: RelId,
        c: ast::Id<ast::CreateTable>,
        span: Span,
    ) -> Result<RelId> {
        let t = self.table_definition(c, Some(rel))?;
        let ct = &self.ast[c];
        self.check_create(&t, ct)?;
        self.need(
            ObjectRef::Table(t.name.to_string()),
            Action::Create,
            vec![],
            ct.name.span,
        );
        let n = t.name.last().clone();
        let (columns, constraints) = self.table_elements(ct);
        self.created = Some(Ddl::CreateTable {
            table: t,
            or_replace: ct.or_replace,
            if_not_exists: ct.if_not_exists,
            columns,
            constraints,
        });
        Ok(self.rel(
            RelOp::CreateTableAs { name: n },
            vec![rel],
            vec![],
            vec![],
            span,
        ))
    }

    /// A `CREATE TABLE`'s column definitions and table constraints as CrossQL text (DB 37 decision 55).
    fn table_elements(&self, ct: &ast::CreateTable) -> (Vec<String>, Vec<String>) {
        let mut columns = Vec::new();
        let mut constraints = Vec::new();
        for e in &ct.elements {
            match e {
                ast::TableElement::Column(c) => columns.push(self.clause(Clause::Column(*c))),
                ast::TableElement::Constraint(c) => {
                    constraints.push(self.clause(Clause::Constraint(*c)))
                }
            }
        }
        (columns, constraints)
    }

    /// A clause as the canonical CrossQL printer writes it.
    fn clause(&self, c: Clause<'_>) -> String {
        crossdb_crossql::print::clause(self.src, self.ast, c)
    }

    /// The kind of a query that ends in a pipe `CREATE TABLE`.
    pub fn pipe_create_ddl(&mut self, _r: RelId) -> Result<Kind> {
        Ok(Kind::ddl(
            self.created
                .take()
                .expect("the pipe CREATE TABLE step set it"),
        ))
    }

    pub fn create_index(&mut self, c: &ast::CreateIndex) -> Result<Ddl> {
        let t = self.table_named(&c.table)?;
        self.not_key_value(&t, c.table.span, "takes no index")?;
        let mut columns = Vec::new();
        let mut kind = IndexKind::Columns;
        for (at, k) in c.columns.iter().enumerate() {
            let col = self.table_column(&t, &k.column)?;
            let asc = k.asc.unwrap_or(true);
            if c.inverted {
                self.document_column(&t, col, k.column.span, "an inverted index")?;
                kind = IndexKind::Inverted { column: col };
                continue;
            }
            let Some(p) = &k.path else {
                columns.push((col, asc));
                continue;
            };
            // Decisions 278, 284 and 285: a DOCUMENT or JSON column, one path part, a valid path, a key-able type.
            let span = literal_span(&p.path);
            self.document_column(&t, col, k.column.span, "a PATH key part")?;
            if kind != IndexKind::Columns {
                return Err(self.err(
                    Code::Ddl0012,
                    span,
                    "an index has at most one PATH key part".to_owned(),
                ));
            }
            let path = string_value(self.src, &p.path);
            if let Err(e) = crossdb_jsonpath::parse::parse(&path) {
                return Err(self.err(Code::Json0003, span, e.message));
            }
            let ty = self.ast_type(p.ty)?;
            if !ty.is_keyable() {
                return Err(self.err(
                    Code::Ddl0012,
                    span,
                    format!("a PATH key part's type must be key-able, and {ty} isn't"),
                ));
            }
            kind = IndexKind::Path(PathPart {
                at,
                column: col,
                path,
                ty,
                asc,
            });
        }
        let iname = Name::new(vec![ident(&c.name)]);
        if !c.if_not_exists && self.catalog.index(&iname).is_some() {
            return Err(self.err(
                Code::Ddl0002,
                c.name.span,
                format!("an index named {iname} already exists"),
            ));
        }
        self.need(
            ObjectRef::Index(iname.to_string()),
            Action::Create,
            vec![],
            c.name.span,
        );
        Ok(Ddl::CreateIndex {
            index: Index {
                name: iname,
                table: t.name.clone(),
                unique: c.unique,
                columns,
                kind,
            },
            if_not_exists: c.if_not_exists,
            keys: c
                .columns
                .iter()
                .map(|k| self.clause(Clause::IndexKey(k)))
                .collect(),
        })
    }

    fn catalog_name(&self, r: &ast::CatalogRef) -> (Name, Span) {
        match r {
            ast::CatalogRef::Name(n) => (name(n), n.span),
            ast::CatalogRef::Path { span, parts } => {
                (Name::new(parts.iter().map(ident).collect()), *span)
            }
            ast::CatalogRef::Special { span, word } => (Name::simple(word.text()), *span),
        }
    }

    /// The properties an element table exposes: its columns by default, or as listed.
    fn element_properties(
        &mut self,
        t: &Table,
        p: Option<&ast::ElementProperties>,
        span: Span,
    ) -> Result<Vec<Property>> {
        let all = |t: &Table, except: &[usize]| {
            t.columns
                .iter()
                .enumerate()
                .filter(|(i, _)| !except.contains(i))
                .map(|(i, c)| Property {
                    name: c.name.clone(),
                    ty: c.ty.clone(),
                    column: Some(i),
                })
                .collect::<Vec<_>>()
        };
        Ok(match p {
            None => all(t, &[]),
            Some(ast::ElementProperties::None) => Vec::new(),
            Some(ast::ElementProperties::AllColumns { except }) => {
                let ks = self.table_columns(t, except)?;
                all(t, &ks)
            }
            Some(ast::ElementProperties::List(items)) => {
                let s = self.definition_scope(t, span);
                let mut out = Vec::new();
                for (e, a) in items {
                    let (ty, column) = self.with_scope(s.clone(), |b| {
                        let x = b.expr(*e, Cx::plain())?;
                        let column = match b.tree.expr(x).kind {
                            crate::bound::ExprKind::Column { index, .. } => Some(index),
                            _ => None,
                        };
                        Ok((b.ty(x).resolved(), column))
                    })?;
                    let n = a
                        .as_ref()
                        .map(ident)
                        .or_else(|| self.derived_name(*e))
                        .ok_or_else(|| {
                            self.err(
                                Code::Name0002,
                                self.ast.span(*e),
                                "a property expression needs AS name",
                            )
                        })?;
                    out.push(Property {
                        name: n,
                        ty,
                        column,
                    });
                }
                out
            }
        })
    }

    fn element_labels(
        &mut self,
        t: &Table,
        alias: &Ident,
        l: &ast::ElementLabels,
        span: Span,
    ) -> Result<Vec<Label>> {
        if l.labels.is_empty() {
            let props = self.element_properties(t, l.properties.as_ref(), span)?;
            return Ok(vec![Label {
                name: alias.clone(),
                properties: props,
            }]);
        }
        let mut out = Vec::new();
        for (n, p) in &l.labels {
            let props = self.element_properties(t, p.as_ref().or(l.properties.as_ref()), span)?;
            out.push(Label {
                name: n.as_ref().map(ident).unwrap_or_else(|| alias.clone()),
                properties: props,
            });
        }
        Ok(out)
    }

    fn element_key(&self, t: &Table, key: &[ast::Ident], span: Span) -> Result<Vec<usize>> {
        if key.is_empty() {
            return t
                .primary_key
                .as_ref()
                .map(|k| k.columns.clone())
                .ok_or_else(|| {
                    self.err(
                        Code::Name0002,
                        span,
                        format!(
                            "{} has no primary key: give the element table a KEY",
                            t.name
                        ),
                    )
                });
        }
        self.table_columns(t, key)
    }

    fn vertex_table(&mut self, v: &ast::VertexTable) -> Result<ElementTable> {
        let t = self.table_named(&v.table)?;
        self.not_key_value(&t, v.table.span, "can't be a vertex table")?;
        let alias = v
            .alias
            .as_ref()
            .map(ident)
            .unwrap_or_else(|| t.name.last().clone());
        let key = self.element_key(&t, &v.key, v.table.span)?;
        let labels = self.element_labels(&t, &alias, &v.labels, v.table.span)?;
        self.need(
            ObjectRef::Table(t.name.to_string()),
            Action::Select,
            vec![],
            v.table.span,
        );
        Ok(ElementTable {
            alias,
            table: t.name.clone(),
            key,
            labels,
            endpoints: None,
        })
    }

    fn endpoint(
        &self,
        edge: &Table,
        e: &ast::EdgeEndpoint,
        vertices: &[ElementTable],
        used: Option<usize>,
    ) -> Result<(Endpoint, Option<usize>)> {
        let n = name(&e.table);
        let v = vertices
            .iter()
            .find(|v| (n.parts.len() == 1 && v.alias.matches(&n.parts[0])) || v.table.matches(&n))
            .ok_or_else(|| {
                self.err(
                    Code::Name0001,
                    e.table.span,
                    format!("the graph has no vertex table {n}"),
                )
            })?;
        let vt = self.catalog.table(&v.table).ok_or_else(|| {
            self.err(
                Code::Name0001,
                e.table.span,
                format!("no table is named {}", v.table),
            )
        })?;
        if !e.key.is_empty() {
            let columns = self.table_columns(edge, &e.key)?;
            let referenced = if e.columns.is_empty() {
                v.key.clone()
            } else {
                self.table_columns(&vt, &e.columns)?
            };
            return Ok((
                Endpoint {
                    vertex: v.alias.clone(),
                    columns,
                    referenced,
                },
                None,
            ));
        }
        // No KEY: the edge table's foreign key to the vertex table (SQL/PGQ, ISO/IEC 9075-16).
        let (i, fk) = edge
            .foreign_keys
            .iter()
            .enumerate()
            .find(|(i, fk)| Some(*i) != used && fk.table.matches(&vt.name))
            .ok_or_else(|| {
                self.err(
                    Code::Name0002,
                    e.table.span,
                    format!(
                        "{} has no foreign key to {}: give the endpoint a KEY",
                        edge.name, vt.name
                    ),
                )
            })?;
        let referenced = if fk.referenced.is_empty() {
            v.key.clone()
        } else {
            fk.referenced.iter().filter_map(|c| vt.column(c)).collect()
        };
        Ok((
            Endpoint {
                vertex: v.alias.clone(),
                columns: fk.columns.clone(),
                referenced,
            },
            Some(i),
        ))
    }

    fn edge_table(
        &mut self,
        e: &ast::EdgeTable,
        vertices: &[ElementTable],
    ) -> Result<ElementTable> {
        let t = self.table_named(&e.table)?;
        self.not_key_value(&t, e.table.span, "can't be an edge table")?;
        let alias = e
            .alias
            .as_ref()
            .map(ident)
            .unwrap_or_else(|| t.name.last().clone());
        let key = self.element_key(&t, &e.key, e.table.span)?;
        let (src, used) = self.endpoint(&t, &e.source, vertices, None)?;
        let (dst, _) = self.endpoint(&t, &e.destination, vertices, used)?;
        let labels = self.element_labels(&t, &alias, &e.labels, e.table.span)?;
        self.need(
            ObjectRef::Table(t.name.to_string()),
            Action::Select,
            vec![],
            e.table.span,
        );
        Ok(ElementTable {
            alias,
            table: t.name.clone(),
            key,
            labels,
            endpoints: Some((src, dst)),
        })
    }

    pub fn create_graph(&mut self, c: &ast::CreatePropertyGraph) -> Result<Ddl> {
        let (gname, gspan) = self.catalog_name(&c.name);
        if !c.if_not_exists
            && (self.catalog.graph(&gname).is_some() || self.catalog.index(&gname).is_some())
        {
            return Err(self.err(
                Code::Ddl0002,
                gspan,
                format!("a graph named {gname} already exists"),
            ));
        }
        let mut vertices = Vec::new();
        for v in &c.vertices {
            vertices.push(self.vertex_table(v)?);
        }
        let mut edges = Vec::new();
        for e in &c.edges {
            edges.push(self.edge_table(e, &vertices)?);
        }
        self.need(
            ObjectRef::Graph(gname.to_string()),
            Action::Create,
            vec![],
            gspan,
        );
        Ok(Ddl::CreateGraph {
            graph: PropertyGraph {
                name: gname,
                vertices,
                edges,
            },
            if_not_exists: c.if_not_exists,
            nodes: c
                .vertices
                .iter()
                .map(|v| self.clause(Clause::VertexTable(v)))
                .collect(),
            edges: c
                .edges
                .iter()
                .map(|e| self.clause(Clause::EdgeTable(e)))
                .collect(),
        })
    }

    pub fn alter_graph(&mut self, n: &ast::Name, action: &ast::AlterGraphAction) -> Result<Ddl> {
        let g = self.graph_named(&name(n), n.span)?;
        let mut g = (*g).clone();
        match action {
            ast::AlterGraphAction::AddVertexTables(vs) => {
                for v in vs {
                    let et = self.vertex_table(v)?;
                    g.vertices.push(et);
                }
            }
            ast::AlterGraphAction::AddEdgeTables(es) => {
                for e in es {
                    let et = self.edge_table(e, &g.vertices.clone())?;
                    g.edges.push(et);
                }
            }
            ast::AlterGraphAction::DropTables { edges, tables, .. } => {
                for t in tables {
                    let tn = name(t);
                    let list = if *edges {
                        &mut g.edges
                    } else {
                        &mut g.vertices
                    };
                    let before = list.len();
                    list.retain(|e| {
                        !(e.table.matches(&tn)
                            || (tn.parts.len() == 1 && e.alias.matches(&tn.parts[0])))
                    });
                    if list.len() == before {
                        return Err(self.err(
                            Code::Name0001,
                            t.span,
                            format!("the graph has no element table {tn}"),
                        ));
                    }
                }
            }
        }
        self.need(
            ObjectRef::Graph(g.name.to_string()),
            Action::Alter,
            vec![],
            n.span,
        );
        Ok(Ddl::AlterGraph {
            graph: g,
            actions: vec![self.clause(Clause::AlterGraph(action))],
        })
    }

    pub fn alter_table(&mut self, n: &ast::Name, actions: &[ast::AlterTableAction]) -> Result<Ddl> {
        let old = self.table_named(n)?;
        let mut t = (*old).clone();
        for a in actions {
            match a {
                ast::AlterTableAction::AddColumn(d) => self.column_definition(*d, None, &mut t)?,
                ast::AlterTableAction::AddConstraint(c) => self.table_constraint(*c, &mut t)?,
                ast::AlterTableAction::Drop {
                    constraint: false,
                    name: c,
                    ..
                } => {
                    let k = self.table_column(&t, c)?;
                    drop_column(&mut t, k);
                }
                ast::AlterTableAction::Drop {
                    constraint: true,
                    name: c,
                    ..
                } => {
                    let cn = ident(c);
                    let is = |k: &Option<Ident>| k.as_ref().is_some_and(|x| x.matches(&cn));
                    let before = constraint_count(&t);
                    if t.primary_key.as_ref().is_some_and(|k| is(&k.name)) {
                        t.primary_key = None;
                    }
                    t.unique.retain(|k| !is(&k.name));
                    t.foreign_keys.retain(|k| !is(&k.name));
                    t.checks.retain(|k| !is(&k.name));
                    t.rule5.business_keys.retain(|k| !is(&k.name));
                    t.rule5.paths.retain(|p| !p.name.matches(&cn));
                    if constraint_count(&t) == before {
                        return Err(self.err(
                            Code::Name0002,
                            c.span,
                            format!("{} has no constraint {cn}", t.name),
                        ));
                    }
                }
                ast::AlterTableAction::SetDefault { column, default } => {
                    let k = self.table_column(&t, column)?;
                    let ty = t.columns[k].ty.clone();
                    let x = self.with_scope(Scope::default(), |b| b.expr(*default, Cx::plain()))?;
                    self.assign(x, &ty)?;
                    t.columns[k].default = Some(self.text(self.ast.span(*default)).to_string());
                }
                ast::AlterTableAction::DropDefault(c) => {
                    let k = self.table_column(&t, c)?;
                    t.columns[k].default = None;
                }
                ast::AlterTableAction::SetNotNull(c) => {
                    let k = self.table_column(&t, c)?;
                    t.columns[k].nullable = false;
                }
                ast::AlterTableAction::DropNotNull(c) => {
                    let k = self.table_column(&t, c)?;
                    t.columns[k].nullable = true;
                }
                ast::AlterTableAction::SetType { column, ty } => {
                    let k = self.table_column(&t, column)?;
                    let to = self.ast_type(*ty)?;
                    let from = t.columns[k].ty.clone();
                    if !types::castable(&from, &to) {
                        return Err(self.err(
                            Code::Type0001,
                            self.ast.span(*ty),
                            format!(
                                "{} can't change from {} to {}",
                                t.columns[k].name,
                                from.name(),
                                to.name()
                            ),
                        ));
                    }
                    t.columns[k].ty = to;
                }
                ast::AlterTableAction::RenameColumn { from, to } => {
                    let k = self.table_column(&t, from)?;
                    t.columns[k].name = ident(to);
                }
                ast::AlterTableAction::RenameTable(to) => {
                    let nn = name(to);
                    if self.catalog.table(&nn).is_some() {
                        return Err(self.err(
                            Code::Ddl0001,
                            to.span,
                            format!("a table named {nn} already exists"),
                        ));
                    }
                    t.name = nn;
                }
                ast::AlterTableAction::RenameConstraint { from, to } => {
                    let cn = ident(from);
                    let mut done = false;
                    let mut rename = |k: &mut Option<Ident>| {
                        if !done && k.as_ref().is_some_and(|x| x.matches(&cn)) {
                            *k = Some(ident(to));
                            done = true;
                        }
                    };
                    if let Some(pk) = &mut t.primary_key {
                        rename(&mut pk.name);
                    }
                    t.unique.iter_mut().for_each(|k| rename(&mut k.name));
                    t.foreign_keys.iter_mut().for_each(|k| rename(&mut k.name));
                    t.checks.iter_mut().for_each(|k| rename(&mut k.name));
                    t.rule5
                        .business_keys
                        .iter_mut()
                        .for_each(|k| rename(&mut k.name));
                    if !done {
                        return Err(self.err(
                            Code::Name0002,
                            from.span,
                            format!("{} has no constraint {cn}", t.name),
                        ));
                    }
                }
            }
        }
        self.check_key_value(&t, n.span)?;
        self.need(
            ObjectRef::Table(old.name.to_string()),
            Action::Alter,
            vec![],
            n.span,
        );
        Ok(Ddl::AlterTable {
            from: old.name.clone(),
            table: t,
            actions: actions
                .iter()
                .map(|a| self.clause(Clause::AlterTable(a)))
                .collect(),
        })
    }

    pub fn drop(&mut self, d: &ast::Drop, span: Span) -> Result<Ddl> {
        Ok(match d {
            ast::Drop::Table {
                if_exists,
                name: n,
                behavior,
            } => {
                let cascade = *behavior == Some(Kw::Cascade);
                let nm = name(n);
                match self.catalog.table(&nm) {
                    Some(t) => {
                        self.need(
                            ObjectRef::Table(t.name.to_string()),
                            Action::Drop,
                            vec![],
                            n.span,
                        );
                        Ddl::DropTable {
                            name: t.name.clone(),
                            if_exists: *if_exists,
                            cascade,
                        }
                    }
                    None if *if_exists => Ddl::DropTable {
                        name: nm,
                        if_exists: true,
                        cascade,
                    },
                    None => {
                        return Err(self.err(
                            Code::Name0001,
                            n.span,
                            format!("no table is named {nm}"),
                        ));
                    }
                }
            }
            ast::Drop::Index { if_exists, name: n } => {
                let nm = name(n);
                if self.catalog.index(&nm).is_none() && !*if_exists {
                    return Err(self.err(
                        Code::Name0005,
                        n.span,
                        format!("no index is named {nm}"),
                    ));
                }
                self.need(
                    ObjectRef::Index(nm.to_string()),
                    Action::Drop,
                    vec![],
                    n.span,
                );
                Ddl::DropIndex {
                    name: nm,
                    if_exists: *if_exists,
                }
            }
            ast::Drop::PropertyGraph {
                if_exists,
                name: r,
                behavior,
            } => self.drop_graph(*if_exists, r, *behavior == Some(Kw::Cascade))?,
            ast::Drop::Graph { if_exists, name: r } => self.drop_graph(*if_exists, r, false)?,
            ast::Drop::GraphType { .. } => {
                return Err(self.err(
                    Code::Graph0003,
                    span,
                    "GQL catalog statements aren't supported: use CREATE PROPERTY GRAPH over tables",
                ));
            }
            ast::Drop::Schema { if_exists, path } => Ddl::DropSchema {
                name: Name::new(path.iter().map(ident).collect()),
                if_exists: *if_exists,
                cascade: false,
            },
            ast::Drop::JsonSchema { if_exists, id: l } => {
                let id = string_value(self.src, l);
                if self.catalog.json_schema(&id).is_none() && !*if_exists {
                    return Err(self.err(
                        Code::Name0006,
                        literal_span(l),
                        format!("no JSON Schema has $id '{id}'"),
                    ));
                }
                self.need(
                    ObjectRef::JsonSchema(id.clone()),
                    Action::Drop,
                    vec![],
                    literal_span(l),
                );
                Ddl::DropJsonSchema {
                    id,
                    if_exists: *if_exists,
                }
            }
        })
    }

    /// Refuses a column that isn't DOCUMENT or JSON for a path or inverted index (decision 284).
    fn document_column(&self, t: &Table, col: usize, span: Span, what: &str) -> Result<()> {
        let ty = &t.columns[col].ty;
        if matches!(ty, Type::Document | Type::Json) {
            return Ok(());
        }
        Err(self.err(
            Code::Ddl0012,
            span,
            format!(
                "{what} reads a DOCUMENT or JSON column, and {} is {ty}",
                t.columns[col].name
            ),
        ))
    }

    /// A column's `JSON SCHEMA '<$id>'` (DB 18 decision 227): only on a `DOCUMENT` or `JSON` column, and naming a
    /// registered schema.
    fn column_json_schema(&mut self, ty: &Type, l: &ast::Literal) -> Result<String> {
        let span = literal_span(l);
        if !matches!(ty, Type::Document | Type::Json) {
            return Err(self.err(
                Code::Ddl0009,
                span,
                format!("JSON SCHEMA is only for a DOCUMENT or JSON column, not {ty}"),
            ));
        }
        let id = string_value(self.src, l);
        if self.catalog.json_schema(&id).is_none() {
            return Err(self.err(
                Code::Name0006,
                span,
                format!("no JSON Schema has $id '{id}'"),
            ));
        }
        Ok(id)
    }

    fn drop_graph(&mut self, if_exists: bool, r: &ast::CatalogRef, cascade: bool) -> Result<Ddl> {
        let (nm, s) = self.catalog_name(r);
        if self.catalog.graph(&nm).is_none() && !if_exists {
            return Err(self.err(Code::Graph0001, s, format!("no graph is named {nm}")));
        }
        self.need(ObjectRef::Graph(nm.to_string()), Action::Drop, vec![], s);
        Ok(Ddl::DropGraph {
            name: nm,
            if_exists,
            cascade,
        })
    }

    // -----------------------------------------------------------------------------------------------------------
    // Session

    /// A transaction statement's detail (DB 37 decision 26). The last isolation and access mode written win.
    pub fn transaction(
        &self,
        action: TxnAction,
        name: Option<&ast::Ident>,
        modes: &[ast::TransactionMode],
        chain: bool,
    ) -> Transaction {
        let mut isolation = None;
        let mut read_only = None;
        for m in modes {
            match m {
                ast::TransactionMode::Isolation(k) => {
                    isolation = Some(
                        match k.text() {
                            "UNCOMMITTED" => "READ UNCOMMITTED",
                            "COMMITTED" => "READ COMMITTED",
                            "REPEATABLE" => "REPEATABLE READ",
                            _ => "SERIALIZABLE",
                        }
                        .to_owned(),
                    )
                }
                ast::TransactionMode::ReadOnly => read_only = Some(true),
                ast::TransactionMode::ReadWrite => read_only = Some(false),
            }
        }
        Transaction {
            action,
            name: name.map(super::ident),
            isolation,
            read_only,
            chain,
        }
    }

    fn catalog_ref_text(&self, r: &ast::CatalogRef) -> String {
        let span = match r {
            ast::CatalogRef::Name(n) => n.span,
            ast::CatalogRef::Path { span, .. } | ast::CatalogRef::Special { span, .. } => *span,
        };
        self.text(span).to_owned()
    }

    fn param_text(p: &ast::Param) -> String {
        match p {
            ast::Param::Named { name, substituted } => {
                format!("{}{name}", if *substituted { "$$" } else { "$" })
            }
            ast::Param::Positional => "?".into(),
        }
    }

    /// Binds GQL session commands, applying the session graph to the session, and returns each command's detail.
    pub fn session_commands(&mut self, cmds: &[ast::SessionCommand]) -> Result<Vec<SessionItem>> {
        let mut items = Vec::new();
        for c in cmds {
            let item = |action, item: Option<String>| SessionItem {
                action,
                item,
                value: None,
                table: None,
            };
            let ine = |b: bool| if b { "IF NOT EXISTS " } else { "" };
            items.push(match c {
                ast::SessionCommand::Set(s) => match s {
                    ast::SessionSet::Graph {
                        property,
                        parameter,
                        graph,
                    } => {
                        let g = self.graph_ref(graph)?;
                        let word = if *property { "PROPERTY GRAPH" } else { "GRAPH" };
                        let what = match parameter {
                            None => {
                                self.session.graph = Some(g.name.clone());
                                format!("{word} {}", self.catalog_ref_text(graph))
                            }
                            Some((if_not_exists, p)) => format!(
                                "{word} {}{} = {}",
                                ine(*if_not_exists),
                                Self::param_text(p),
                                self.catalog_ref_text(graph)
                            ),
                        };
                        item(SessionAction::Set, Some(what))
                    }
                    ast::SessionSet::Schema(r) => item(
                        SessionAction::Set,
                        Some(format!("SCHEMA {}", self.catalog_ref_text(r))),
                    ),
                    ast::SessionSet::TimeZone(l) => {
                        let text: Vec<&str> = l.parts.iter().map(|p| self.text(*p)).collect();
                        item(
                            SessionAction::Set,
                            Some(format!("TIME ZONE {}", text.join(" "))),
                        )
                    }
                    ast::SessionSet::Value {
                        if_not_exists,
                        parameter,
                        ty,
                        value,
                    } => {
                        let x =
                            self.with_scope(Scope::default(), |b| b.expr(*value, Cx::plain()))?;
                        if let Some(t) = ty {
                            let t = self.ast_type(*t)?;
                            self.assign(x, &t)?;
                        } else if *self.ty(x) == Ty::Unknown {
                            self.set_type(x, &Type::Text);
                        }
                        SessionItem {
                            action: SessionAction::Set,
                            item: Some(format!(
                                "VALUE {}{}",
                                ine(*if_not_exists),
                                Self::param_text(parameter)
                            )),
                            value: Some(x),
                            table: None,
                        }
                    }
                    ast::SessionSet::Table {
                        if_not_exists,
                        parameter,
                        body,
                    } => {
                        let r = self.with_scope(Scope::default(), |b| b.gql_body(body))?;
                        SessionItem {
                            action: SessionAction::Set,
                            item: Some(format!(
                                "TABLE {}{}",
                                ine(*if_not_exists),
                                Self::param_text(parameter)
                            )),
                            value: None,
                            table: Some(r),
                        }
                    }
                },
                ast::SessionCommand::Reset { words, parameter } => {
                    let graph = words.iter().any(|w| w.text() == "GRAPH");
                    let all = parameter.is_none()
                        && (words.is_empty()
                            || words
                                .iter()
                                .any(|w| matches!(w.text(), "ALL" | "CHARACTERISTICS")));
                    if graph || all {
                        self.session.graph = None;
                    }
                    let mut parts: Vec<String> =
                        words.iter().map(|w| w.text().to_owned()).collect();
                    parts.extend(parameter.iter().map(Self::param_text));
                    item(
                        SessionAction::Reset,
                        (!parts.is_empty()).then(|| parts.join(" ")),
                    )
                }
                ast::SessionCommand::Close => {
                    self.session.graph = None;
                    item(SessionAction::Close, None)
                }
            });
        }
        Ok(items)
    }
}

fn constraint_count(t: &Table) -> usize {
    usize::from(t.primary_key.is_some())
        + t.unique.len()
        + t.foreign_keys.len()
        + t.checks.len()
        + t.rule5.business_keys.len()
        + t.rule5.paths.len()
}

/// Removes column `k` and every key, dependency and path that names it; later columns move down one place.
fn drop_column(t: &mut Table, k: usize) {
    t.columns.remove(k);
    let shift = |cs: &[usize]| -> Option<Vec<usize>> {
        if cs.contains(&k) {
            None
        } else {
            Some(cs.iter().map(|&c| if c > k { c - 1 } else { c }).collect())
        }
    };
    let keys = |ks: &mut Vec<Key>| {
        let kept: Vec<Key> = ks
            .drain(..)
            .filter_map(|key| {
                shift(&key.columns).map(|columns| Key {
                    name: key.name,
                    columns,
                    descending: key.descending,
                })
            })
            .collect();
        *ks = kept;
    };
    if let Some(pk) = t.primary_key.take() {
        t.primary_key = shift(&pk.columns).map(|columns| Key {
            name: pk.name,
            columns,
            descending: pk.descending,
        });
    }
    keys(&mut t.unique);
    keys(&mut t.rule5.business_keys);
    let fks: Vec<ForeignKey> = t
        .foreign_keys
        .drain(..)
        .filter_map(|f| shift(&f.columns).map(|columns| ForeignKey { columns, ..f }))
        .collect();
    t.foreign_keys = fks;
    let deps = |ds: &mut Vec<(Vec<usize>, Vec<usize>)>| {
        let kept: Vec<_> = ds
            .drain(..)
            .filter_map(|(a, b)| Some((shift(&a)?, shift(&b)?)))
            .collect();
        *ds = kept;
    };
    deps(&mut t.rule5.functional);
    deps(&mut t.rule5.multivalued);
    let paths: Vec<_> = t
        .rule5
        .paths
        .drain(..)
        .filter_map(|p| {
            Some(QueryPath {
                columns: shift(&p.columns)?,
                ..p
            })
        })
        .collect();
    t.rule5.paths = paths;
    let joins: Vec<_> = t
        .rule5
        .join
        .drain(..)
        .filter_map(|parts| parts.iter().map(|p| shift(p)).collect::<Option<Vec<_>>>())
        .collect();
    t.rule5.join = joins;
}

/// The `MODEL` word of a table model, for messages.
fn model_word(m: TableModel) -> &'static str {
    match m {
        TableModel::Relational => "RELATIONAL",
        TableModel::KeyValue => "KEY_VALUE",
        TableModel::WideColumn { .. } => "WIDE_COLUMN",
    }
}
