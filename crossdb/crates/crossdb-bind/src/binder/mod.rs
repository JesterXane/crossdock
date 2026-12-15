//! The binder: walks one parsed statement and builds its [`Statement`].
//!
//! - this module: the [`Binder`] state, scopes and name resolution, parameters and privileges;
//! - [`expr`]: expressions, types and collations;
//! - [`query`]: queries, `FROM` items, joins, set operations, `WITH`, grouping and windows;
//! - [`pipe`]: pipe steps;
//! - [`graph`]: graph patterns, `MATCH`, `GRAPH_TABLE` and GQL programs;
//! - [`stmt`]: data change, schema, transaction and session statements;
//! - [`rules`]: the binder rules that are about the text (adjacent strings, row-pattern quantifiers).

mod expr;
mod graph;
mod pipe;
mod query;
mod rules;
mod stmt;

use std::collections::BTreeMap;
use std::sync::Arc;

use crossdb_catalog::{Catalog, Ident, Name, PropertyGraph, Table};
use crossdb_crossql::ast::{self, Ast};
use crossdb_crossql::lex::Dialect;
use crossdb_crossql::parse::ParsedStatement;
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;

use crate::bound::{
    Action, Column, Explain, ExprId, Kind, Model, ObjectRef, Param, Privilege, Rel, RelId, RelOp,
    SessionAction, SessionItem, Statement, Tree, TxnAction,
};
use crate::error::{BindError, Code};
use crate::types::Ty;

pub type Result<T> = std::result::Result<T, BindError>;

/// What a session keeps between statements: its dialect, graph and scan policy.
#[derive(Debug, Clone, Default)]
pub struct Session {
    /// `SESSION SET GRAPH g`: the graph a `MATCH` with no `ON` or `USE` reads.
    pub graph: Option<Name>,
    /// `SET SESSION SCAN POLICY` (DB 46): `FORBID` unless the session set `ALLOW`.
    pub scan_policy: ScanPolicy,
}

/// The session's scan policy (DB 46 decision 6; wiki CrossDB-CrossQL-Reference, "Scan policy").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScanPolicy {
    /// A full scan of a permanent table with no exempt path is refused (`CQ-PLAN-0001`).
    #[default]
    Forbid,
    /// Full scans run.
    Allow,
}

/// One column the current query can name.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub name: Option<Ident>,
    pub qualifier: Option<Ident>,
    /// The relation that produces it, and its position there.
    pub rel: RelId,
    pub index: usize,
    pub col: Column,
    /// The right-hand copy of a `USING` or `NATURAL` join column: named only with its qualifier.
    pub hidden: bool,
    /// The catalog table it is a column of, for privileges.
    pub table: Option<Arc<Table>>,
    /// For a graph variable: its graph and the element tables it can come from.
    pub elems: Option<(Arc<PropertyGraph>, Vec<usize>)>,
    /// A MATCH_RECOGNIZE input column qualified by this pattern variable (`d.qty`), its name folded as the IR
    /// prints it (DB 41 decision 51).
    pub pattern_var: Option<String>,
}

/// A query level's names.
#[derive(Debug, Clone, Default)]
pub(crate) struct Scope {
    pub entries: Vec<Entry>,
    /// A pipe step's scope: an unknown column is `CQ-PIPE-0002`.
    pub pipe: bool,
}

/// A common table expression that later `FROM` items can name.
#[derive(Debug, Clone)]
pub(crate) struct Cte {
    pub name: Ident,
    pub rel: RelId,
}

/// Where an expression is, for the rules on aggregates, windows and `@`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Cx {
    pub aggregates: bool,
    pub windows: bool,
    /// Inside a NAVIGATE or HAS filter: bare names are fields, `@` is the element.
    pub navigate: bool,
    /// Inside MATCH_RECOGNIZE's MEASURES or DEFINE.
    pub rowpattern: bool,
    /// Inside an aggregate's arguments.
    pub in_aggregate: bool,
}

impl Cx {
    pub fn plain() -> Cx {
        Cx::default()
    }

    pub fn projection() -> Cx {
        Cx {
            aggregates: true,
            windows: true,
            ..Cx::default()
        }
    }
}

pub(crate) struct Binder<'a> {
    pub catalog: &'a dyn Catalog,
    pub src: &'a str,
    pub ast: &'a Ast,
    pub dialect: Dialect,
    pub session: &'a mut Session,
    pub given: &'a [(String, Type)],
    pub tree: Tree,
    pub params: Vec<Param>,
    /// The first parameter's style (`true` for named) and span.
    pub param_style: Option<bool>,
    pub positional: usize,
    pub scopes: Vec<Scope>,
    pub ctes: Vec<Vec<Cte>>,
    /// The privileges seen, with the span of their first use.
    pub privileges: BTreeMap<Privilege, Span>,
    /// Results that `TEE` and `FORK` add, in order.
    pub results: Vec<RelId>,
    /// Pipe nesting: 0 at the statement's own pipeline.
    pub depth: u32,
    /// Window definitions of the SELECT being bound.
    pub windows: Vec<(Ident, ast::WindowSpec)>,
    /// The aggregates bound in the current grouping context.
    pub aggregates: Vec<ExprId>,
    /// How many graph data changes (GQL `INSERT`, `SET`, `REMOVE`, `DELETE`) the statement makes.
    pub graph_changes: u32,
    /// The table a pipe `CREATE TABLE` defines.
    pub created: Option<crate::bound::Ddl>,
}

/// Converts an AST identifier.
pub(crate) fn ident(i: &ast::Ident) -> Ident {
    Ident {
        text: i.value.to_string(),
        quoted: i.quoted,
    }
}

pub(crate) fn name(n: &ast::Name) -> Name {
    Name::new(n.parts.iter().map(ident).collect())
}

impl<'a> Binder<'a> {
    pub fn err(&self, code: Code, span: Span, message: impl Into<String>) -> BindError {
        BindError::new(code, span, message)
    }

    pub fn text(&self, span: Span) -> &'a str {
        span.text(self.src)
    }

    pub fn rel(
        &mut self,
        op: RelOp,
        inputs: Vec<RelId>,
        exprs: Vec<ExprId>,
        columns: Vec<Column>,
        span: Span,
    ) -> RelId {
        self.tree.push_rel(Rel {
            op,
            inputs,
            exprs,
            columns,
            span,
        })
    }

    pub fn columns(&self, rel: RelId) -> &[Column] {
        &self.tree.rel(rel).columns
    }

    /// The entries for every column of `rel`, keeping each column's qualifier unless `qualifier` replaces it.
    pub fn entries(
        &self,
        rel: RelId,
        qualifier: Option<&Ident>,
        table: Option<&Arc<Table>>,
    ) -> Vec<Entry> {
        self.columns(rel)
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let mut col = c.clone();
                if let Some(q) = qualifier {
                    col.qualifier = Some(q.clone());
                }
                Entry {
                    name: col.name.clone(),
                    qualifier: col.qualifier.clone(),
                    rel,
                    index: i,
                    col,
                    hidden: false,
                    table: table.cloned(),
                    elems: None,
                    pattern_var: None,
                }
            })
            .collect()
    }

    pub fn scope(&self) -> &Scope {
        self.scopes.last().expect("a scope is open")
    }

    pub fn scope_mut(&mut self) -> &mut Scope {
        self.scopes.last_mut().expect("a scope is open")
    }

    /// Runs `f` with a new scope on top, and removes it after.
    pub fn with_scope<T>(&mut self, s: Scope, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.scopes.push(s);
        let r = f(self);
        self.scopes.pop();
        r
    }

    /// The pipe step's scope over `rel`'s columns.
    pub fn pipe_scope(&self, rel: RelId) -> Scope {
        Scope {
            entries: self.entries(rel, None, None),
            pipe: true,
        }
    }

    /// The common table expression `n`, innermost first.
    pub fn cte(&self, n: &Name) -> Option<RelId> {
        if n.parts.len() != 1 {
            return None;
        }
        self.ctes
            .iter()
            .rev()
            .flat_map(|l| l.iter().rev())
            .find(|c| c.name.matches(&n.parts[0]))
            .map(|c| c.rel)
    }

    pub fn graph_named(&self, n: &Name, span: Span) -> Result<Arc<PropertyGraph>> {
        self.catalog
            .graph(n)
            .ok_or_else(|| self.err(Code::Graph0001, span, format!("no graph is named {n}")))
    }

    /// The graph a `CatalogRef` names (`CURRENT_GRAPH` and its synonyms are the session graph).
    pub fn graph_ref(&self, r: &ast::CatalogRef) -> Result<Arc<PropertyGraph>> {
        match r {
            ast::CatalogRef::Name(n) => self.graph_named(&name(n), n.span),
            ast::CatalogRef::Path { span, parts } => {
                self.graph_named(&Name::new(parts.iter().map(ident).collect()), *span)
            }
            ast::CatalogRef::Special { span, word } => match &self.session.graph {
                Some(g) => self.graph_named(&g.clone(), *span),
                None => Err(self.err(
                    Code::Graph0002,
                    *span,
                    format!(
                        "{} names the session graph, and the session has none",
                        word.text()
                    ),
                )),
            },
        }
    }

    /// Records that the statement needs `action` on `object` (with `columns`), first used at `span`.
    pub fn need(&mut self, object: ObjectRef, action: Action, columns: Vec<String>, span: Span) {
        self.privileges
            .entry(Privilege {
                object,
                action,
                columns,
            })
            .or_insert(span);
    }

    /// A parameter's index, adding it on first use, and checking one statement doesn't mix styles.
    pub fn param(&mut self, p: &ast::Param, span: Span) -> Result<usize> {
        let (named, key) = match p {
            ast::Param::Named { name, .. } => (true, format!("${name}")),
            ast::Param::Positional => {
                self.positional += 1;
                (false, format!("?{}", self.positional))
            }
        };
        match self.param_style {
            Some(s) if s != named => {
                return Err(self.err(
                    Code::Param0001,
                    span,
                    "a statement can't mix named ($name, $1) and positional (?) parameters",
                ));
            }
            _ => self.param_style = Some(named),
        }
        if let Some(i) = self.params.iter().position(|q| q.name == key) {
            return Ok(i);
        }
        let ty = self
            .given
            .iter()
            .find(|(n, _)| *n == key)
            .map(|(_, t)| Ty::Known(t.clone()))
            .unwrap_or(Ty::Unknown);
        self.params.push(Param {
            name: key,
            ty,
            span,
        });
        Ok(self.params.len() - 1)
    }

    /// A column for a value of type `ty`.
    pub fn column(name: Option<Ident>, ty: Type, nullable: bool) -> Column {
        let collation = (ty == Type::Text).then_some(crate::collation::Coll::Default);
        Column {
            name,
            qualifier: None,
            ty,
            nullable,
            collation,
            model: Model::default(),
        }
    }

    /// The output column of expression `e`, named `name`.
    pub fn column_of(&self, e: ExprId, name: Option<Ident>) -> Column {
        let x = self.tree.expr(e);
        let ty = x.ty.resolved();
        let collation = if ty == Type::Text {
            Some(
                x.collation
                    .clone()
                    .unwrap_or(crate::collation::Coll::Default),
            )
        } else {
            None
        };
        Column {
            name,
            qualifier: None,
            ty,
            nullable: x.nullable,
            collation,
            model: x.model.clone(),
        }
    }
}

/// Binds one parsed statement of the script `src` against `catalog`. `given` gives parameter types by name (`$name`,
/// `$1`, or `?1` for the first `?`); the rest are inferred (user decision 26).
pub fn bind_statement(
    src: &str,
    st: &ParsedStatement,
    catalog: &dyn Catalog,
    session: &mut Session,
    given: &[(String, Type)],
) -> Result<Statement> {
    rules::check(src, st.dialect == Dialect::Gql, &st.ast)?;
    let mut b = Binder {
        catalog,
        src,
        ast: &st.ast,
        dialect: st.dialect,
        session,
        given,
        tree: Tree::default(),
        params: Vec::new(),
        param_style: None,
        positional: 0,
        scopes: vec![Scope::default()],
        ctes: Vec::new(),
        privileges: BTreeMap::new(),
        results: Vec::new(),
        depth: 0,
        windows: Vec::new(),
        aggregates: Vec::new(),
        graph_changes: 0,
        created: None,
    };
    let root_stmt = &st.ast[st.root];
    if let Some(h) = &root_stmt.header {
        b.header(h)?;
    }
    let (explain, body) = match &root_stmt.body {
        ast::StatementBody::Explain {
            analyze,
            span,
            body,
        } => {
            if let ast::StatementBody::Explain { span: inner, .. } = &**body {
                return Err(b.err(
                    Code::Plan0004,
                    *inner,
                    "EXPLAIN can't explain another EXPLAIN: remove one",
                ));
            }
            if *analyze {
                return Err(b.err(
                    Code::Plan0003,
                    *span,
                    "EXPLAIN ANALYZE isn't available yet (DB 46b): use EXPLAIN",
                ));
            }
            (
                Some(Explain {
                    analyze: false,
                    span: *span,
                }),
                &**body,
            )
        }
        body => (None, body),
    };
    // An explained statement doesn't change the session (DB 46 decision 18).
    let saved = explain.map(|_| b.session.clone());
    let (kind, root) = b.statement(body, st.span)?;
    if let Some(s) = saved {
        *b.session = s;
    }
    // Parameters that never met a context.
    for i in 0..b.tree.exprs.len() {
        if let crate::bound::ExprKind::Param(p) = b.tree.exprs[i].kind
            && b.tree.exprs[i].ty == Ty::Unknown
        {
            b.tree.exprs[i].ty = b.params[p].ty.clone();
        }
    }
    if let Some(p) = b.params.iter().find(|p| p.ty == Ty::Unknown) {
        return Err(b.err(
            Code::Type0002,
            p.span,
            format!(
                "the type of parameter {} can't be inferred: give it a CAST",
                p.name
            ),
        ));
    }
    let mut results = std::mem::take(&mut b.results);
    if matches!(kind, Kind::Query)
        && let Some(r) = root
        && !matches!(b.tree.rel(r).op, RelOp::Finish | RelOp::Fork)
    {
        results.push(r);
    }
    if let Some(r) = root
        && matches!(b.tree.rel(r).op, RelOp::Fork)
    {
        results.extend(b.tree.rel(r).inputs.clone());
    }
    Ok(Statement {
        kind,
        tree: b.tree,
        root,
        results,
        params: b.params,
        privileges: b.privileges.into_keys().collect(),
        span: st.span,
        explain,
    })
}

impl Binder<'_> {
    fn header(&mut self, h: &ast::DialectHeader) -> Result<()> {
        match h.dialect {
            Dialect::Tsql => Err(self.err(
                Code::Dial0002,
                h.span,
                "the T-SQL dialect isn't available yet (DB 50)",
            )),
            Dialect::CrossQl1 => match h.version {
                Some(v) if self.text(v) != "1" => Err(self.err(
                    Code::Dial0001,
                    h.span,
                    format!(
                        "CrossQL {} doesn't exist; DIALECT CROSSQL 1 is the only version",
                        self.text(v)
                    ),
                )),
                _ => Ok(()),
            },
            Dialect::Gql => Ok(()),
        }
    }

    /// A statement's kind and root relation.
    fn statement(
        &mut self,
        body: &ast::StatementBody,
        span: Span,
    ) -> Result<(Kind, Option<RelId>)> {
        use ast::StatementBody as S;
        Ok(match body {
            S::Query(q) => {
                let r = self.query(*q, true)?;
                let kind = match &self.tree.rel(r).op {
                    RelOp::Insert { .. } => Kind::Change,
                    RelOp::CreateTableAs { .. } => self.pipe_create_ddl(r)?,
                    _ => Kind::Query,
                };
                (kind, Some(r))
            }
            S::Gql(p) => self.gql_statement(*p)?,
            S::Insert(i) => (Kind::Change, Some(self.insert(i, span)?)),
            S::Update(u) => (Kind::Change, Some(self.update(u, span)?)),
            S::Delete(d) => (Kind::Change, Some(self.delete(d, span)?)),
            S::Merge(m) => (Kind::Change, Some(self.merge(m, span)?)),
            S::Truncate(n) => (Kind::Change, Some(self.truncate(n)?)),
            S::CreateTable(c) => (Kind::ddl(self.create_table(*c)?), None),
            S::CreateIndex(c) => (Kind::ddl(self.create_index(c)?), None),
            S::CreatePropertyGraph(c) => (Kind::ddl(self.create_graph(c)?), None),
            S::CreateGqlGraph(_) | S::CreateGraphType(_) => {
                return Err(self.err(
                    Code::Graph0003,
                    span,
                    "GQL catalog statements aren't supported: use CREATE PROPERTY GRAPH over tables",
                ));
            }
            S::CreateSchema {
                if_not_exists,
                path,
            } => {
                self.need(
                    ObjectRef::Schema(String::new()),
                    Action::Create,
                    vec![],
                    span,
                );
                (
                    Kind::ddl(crate::bound::Ddl::CreateSchema {
                        name: crossdb_catalog::Name::new(path.iter().map(ident).collect()),
                        if_not_exists: *if_not_exists,
                    }),
                    None,
                )
            }
            S::CreateJsonSchema {
                if_not_exists,
                text,
            } => {
                self.need(
                    ObjectRef::JsonSchema(String::new()),
                    Action::Create,
                    vec![],
                    span,
                );
                (
                    Kind::ddl(crate::bound::Ddl::CreateJsonSchema {
                        text: stmt::string_value(self.src, text),
                        if_not_exists: *if_not_exists,
                    }),
                    None,
                )
            }
            S::AlterTable { name, actions } => (Kind::ddl(self.alter_table(name, actions)?), None),
            S::AlterPropertyGraph { name, action } => {
                (Kind::ddl(self.alter_graph(name, action)?), None)
            }
            S::Drop(d) => (Kind::ddl(self.drop(d, span)?), None),
            S::StartTransaction { modes, then } => {
                if let Some(p) = then {
                    let _ = self.gql_statement(*p)?;
                }
                (
                    Kind::Transaction(self.transaction(TxnAction::Start, None, modes, false)),
                    None,
                )
            }
            S::Commit { chain } => (
                Kind::Transaction(self.transaction(
                    TxnAction::Commit,
                    None,
                    &[],
                    *chain == Some(true),
                )),
                None,
            ),
            S::Rollback {
                chain,
                to_savepoint,
            } => (
                Kind::Transaction(self.transaction(
                    TxnAction::Rollback,
                    to_savepoint.as_ref(),
                    &[],
                    *chain == Some(true),
                )),
                None,
            ),
            S::Savepoint(n) => (
                Kind::Transaction(self.transaction(TxnAction::Savepoint, Some(n), &[], false)),
                None,
            ),
            S::Release(n) => (
                Kind::Transaction(self.transaction(TxnAction::Release, Some(n), &[], false)),
                None,
            ),
            S::SetTransaction(modes) => (
                Kind::Transaction(self.transaction(TxnAction::Set, None, modes, false)),
                None,
            ),
            S::SetSessionDialect { dialect, version } => {
                let item = match dialect {
                    Dialect::Tsql => {
                        return Err(self.err(
                            Code::Dial0002,
                            span,
                            "the T-SQL dialect isn't available yet (DB 50)",
                        ));
                    }
                    Dialect::CrossQl1 => {
                        if let Some(v) = version
                            && self.text(*v) != "1"
                        {
                            return Err(self.err(
                                Code::Dial0001,
                                span,
                                "DIALECT CROSSQL 1 is the only version",
                            ));
                        }
                        "DIALECT CROSSQL 1"
                    }
                    Dialect::Gql => "DIALECT GQL",
                };
                (
                    Kind::Session(vec![SessionItem {
                        action: SessionAction::Set,
                        item: Some(item.into()),
                        value: None,
                        table: None,
                    }]),
                    None,
                )
            }
            S::SetSessionCharacteristics(modes) => {
                let t = self.transaction(TxnAction::Set, None, modes, false);
                let mut words = Vec::new();
                if let Some(i) = t.isolation {
                    words.push(format!("ISOLATION LEVEL {i}"));
                }
                if let Some(ro) = t.read_only {
                    words.push(if ro { "READ ONLY" } else { "READ WRITE" }.to_owned());
                }
                (
                    Kind::Session(vec![SessionItem {
                        action: SessionAction::Set,
                        item: Some(format!(
                            "CHARACTERISTICS AS TRANSACTION {}",
                            words.join(", ")
                        )),
                        value: None,
                        table: None,
                    }]),
                    None,
                )
            }
            S::SetSessionScanPolicy { forbid } => {
                self.session.scan_policy = if *forbid {
                    ScanPolicy::Forbid
                } else {
                    ScanPolicy::Allow
                };
                (
                    Kind::Session(vec![SessionItem {
                        action: SessionAction::Set,
                        item: Some(
                            if *forbid {
                                "SCAN POLICY FORBID"
                            } else {
                                "SCAN POLICY ALLOW"
                            }
                            .into(),
                        ),
                        value: None,
                        table: None,
                    }]),
                    None,
                )
            }
            S::Explain { span, .. } => {
                return Err(self.err(
                    Code::Plan0004,
                    *span,
                    "EXPLAIN is only valid at the start of a statement",
                ));
            }
            S::Session(cmds) => (Kind::Session(self.session_commands(cmds)?), None),
        })
    }

    /// Binds a subquery or a common table's query in a scope of its own, outer scopes visible.
    pub fn subquery(&mut self, q: ast::Id<ast::Query>) -> Result<RelId> {
        self.depth += 1;
        let r = self.query(q, false);
        self.depth -= 1;
        r
    }
}
