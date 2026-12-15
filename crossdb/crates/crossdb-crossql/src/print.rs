//! Canonical CrossQL text from the AST.
//!
//! [`statement`] prints a parsed statement back as CrossQL: keywords in capitals, one space between tokens, names and
//! literals as written. The text parses to the same tree (`tests/print.rs` checks this for every corpus query). Optional
//! words the AST does not keep are printed in one canonical form (`INNER JOIN` as `JOIN`, `SKIP` as `OFFSET`, `IS` before
//! a label as `:`).
//!
//! With `mask` set the printer writes the statement's fingerprint text (user decision 7): literals and parameters
//! become `?`, a list of only literals and parameters becomes `?...`, unquoted names are case-folded (default case
//! folding, The Unicode Standard section 3.13, as names compare, DB 24) apart from the JSON keys of `NAVIGATE` and `HAS` paths, which match exactly
//! and keep their case (user decision 16), and the `DIALECT` header is left out because the fingerprint keeps the
//! dialect separately.

use crossdb_unicode::case::{FoldOptions, fold};

use crate::ast::*;
use crate::keywords::Kw;
use crate::lex::Dialect;
use crate::parse::ParsedStatement;
use crate::span::Span;

/// The canonical text of `stmt`, whose source is `src`.
pub fn statement(src: &str, stmt: &ParsedStatement) -> String {
    let mut p = Printer::new(src, &stmt.ast, false);
    p.statement(stmt.root);
    p.out
}

/// The fingerprint text of `stmt`: [`statement`] with literals and parameters masked and names case-folded.
pub fn masked(src: &str, stmt: &ParsedStatement) -> String {
    let mut p = Printer::new(src, &stmt.ast, true);
    p.statement(stmt.root);
    p.out
}

/// The canonical text of one clause of `ast`, whose source is `src`, as [`statement`] prints it inside its statement.
/// DB 37 decision 55: the IR's DDL operators keep their clauses as this text.
pub fn clause(src: &str, ast: &Ast, c: Clause<'_>) -> String {
    let mut p = Printer::new(src, ast, false);
    match c {
        Clause::Column(id) => p.column_definition(id),
        Clause::Constraint(id) => p.table_constraint(id),
        Clause::AlterTable(a) => p.alter_table_action(a),
        Clause::AlterGraph(a) => p.alter_graph_action(a),
        Clause::VertexTable(t) => p.vertex_table(t),
        Clause::EdgeTable(t) => p.edge_table(t),
        Clause::IndexKey(k) => p.index_key(k),
    }
    p.out
}

/// A clause [`clause`] prints.
#[derive(Debug, Clone, Copy)]
pub enum Clause<'a> {
    Column(Id<ColumnDefinition>),
    Constraint(Id<TableConstraint>),
    AlterTable(&'a AlterTableAction),
    AlterGraph(&'a AlterGraphAction),
    VertexTable(&'a VertexTable),
    EdgeTable(&'a EdgeTable),
    /// An index key part: a column or a path in one, and its direction.
    IndexKey(&'a IndexKeyPart),
}

struct Printer<'a> {
    src: &'a str,
    ast: &'a Ast,
    mask: bool,
    out: String,
    /// The next token touches the one before it.
    tight: bool,
}

/// The pieces of an edge arrow around its filler or contents, by direction.
fn arrow(d: EdgeDirection) -> (&'static str, &'static str) {
    match d {
        EdgeDirection::Right => ("-", "->"),
        EdgeDirection::Left => ("<-", "-"),
        EdgeDirection::Undirected => ("~", "~"),
        EdgeDirection::LeftOrRight => ("<-", "->"),
        EdgeDirection::LeftOrUndirected => ("<~", "~"),
        EdgeDirection::UndirectedOrRight => ("~", "~>"),
        EdgeDirection::Any => ("-", "-"),
    }
}

/// An abbreviated edge.
fn short_arrow(d: EdgeDirection) -> &'static str {
    match d {
        EdgeDirection::Right => "->",
        EdgeDirection::Left => "<-",
        EdgeDirection::Undirected => "~",
        EdgeDirection::LeftOrRight => "<->",
        EdgeDirection::LeftOrUndirected => "<~",
        EdgeDirection::UndirectedOrRight => "~>",
        EdgeDirection::Any => "-",
    }
}

fn set_op(op: SetOp) -> &'static str {
    match op {
        SetOp::Union => "UNION",
        SetOp::Except => "EXCEPT",
        SetOp::Intersect => "INTERSECT",
    }
}

fn quantifier(q: SetQuantifier) -> &'static str {
    match q {
        SetQuantifier::All => "ALL",
        SetQuantifier::Distinct => "DISTINCT",
    }
}

impl<'a> Printer<'a> {
    fn new(src: &'a str, ast: &'a Ast, mask: bool) -> Self {
        Printer {
            src,
            ast,
            mask,
            out: String::new(),
            tight: false,
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Tokens

    /// Writes a token, with a space before it unless it follows an opening bracket, is a closing bracket or a comma,
    /// or must touch. A space is always kept where touching would make a comment (`--`, `/*`, `//`).
    fn w(&mut self, s: &str) {
        let Some(first) = s.chars().next() else {
            return;
        };
        let last = self.out.chars().last();
        let hazard = matches!((last, first), (Some('-'), '-') | (Some('/'), '*' | '/'));
        let space = match last {
            None => false,
            Some(c) => {
                hazard
                    || !(self.tight
                        || matches!(c, '(' | '[' | '{' | ' ' | '\n')
                        || matches!(first, ')' | ']' | '}' | ','))
            }
        };
        if space {
            self.out.push(' ');
        }
        self.out.push_str(s);
        self.tight = false;
    }

    /// Writes a token that touches the one before it.
    fn g(&mut self, s: &str) {
        self.tight = true;
        self.w(s);
    }

    fn kw(&mut self, k: Kw) {
        self.w(k.text());
    }

    fn kws(&mut self, ks: &[Kw]) {
        for &k in ks {
            self.kw(k);
        }
    }

    fn text(&self, s: Span) -> &'a str {
        s.text(self.src)
    }

    fn comma<T>(&mut self, items: &[T], mut f: impl FnMut(&mut Self, &T)) {
        for (i, x) in items.iter().enumerate() {
            if i > 0 {
                self.w(",");
            }
            f(self, x);
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Names and literals

    fn ident(&mut self, i: &Ident) {
        if !self.mask {
            let t = self.text(i.span);
            self.w(t);
        } else if i.quoted {
            let q = format!("\"{}\"", i.value.replace('"', "\"\""));
            self.w(&q);
        } else {
            let f = fold(&i.value, FoldOptions::default());
            self.w(&f);
        }
    }

    fn idents(&mut self, v: &[Ident]) {
        self.comma(v, |p, i| p.ident(i));
    }

    fn paren_idents(&mut self, v: &[Ident]) {
        self.w("(");
        self.idents(v);
        self.w(")");
    }

    fn name(&mut self, n: &Name) {
        for (i, part) in n.parts.iter().enumerate() {
            if i > 0 {
                self.g(".");
                self.tight = true;
            }
            self.ident(part);
        }
    }

    fn catalog(&mut self, c: &CatalogRef) {
        match c {
            CatalogRef::Name(n) => self.name(n),
            CatalogRef::Path { parts, .. } => self.path(parts),
            CatalogRef::Special { word, .. } => self.kw(*word),
        }
    }

    /// `/a/b`, or `/` alone.
    fn path(&mut self, parts: &[Ident]) {
        self.w("/");
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                self.g("/");
            }
            self.tight = true;
            self.ident(part);
        }
    }

    fn literal(&mut self, l: &Literal) {
        if self.mask {
            self.w("?");
            return;
        }
        // Adjacent strings: the binder requires a line break between them.
        let parts: Vec<&str> = l.parts.iter().map(|s| self.text(*s)).collect();
        let t = parts.join("\n");
        self.w(&t);
    }

    fn param(&mut self, p: &Param) {
        if self.mask {
            self.w("?");
            return;
        }
        match p {
            Param::Named { name, substituted } => {
                let t = format!("{}{name}", if *substituted { "$$" } else { "$" });
                self.w(&t);
            }
            Param::Positional => self.w("?"),
        }
    }

    fn number(&mut self, s: Span) {
        let t = self.text(s);
        self.w(t);
    }

    fn opt_number(&mut self, s: Option<Span>) {
        if let Some(s) = s {
            self.number(s);
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Statements

    fn statement(&mut self, id: Id<Statement>) {
        let ast = self.ast;
        let s = &ast[id];
        if let Some(h) = &s.header
            && !self.mask
        {
            self.kw(Kw::Dialect);
            self.dialect(h.dialect, h.version);
        }
        self.body(&s.body);
    }

    fn dialect(&mut self, d: Dialect, version: Option<Span>) {
        match d {
            Dialect::CrossQl1 => {
                self.kw(Kw::Crossql);
                match version {
                    Some(v) => self.number(v),
                    None => self.w("1"),
                }
            }
            Dialect::Gql => self.kw(Kw::Gql),
            Dialect::Tsql => self.kw(Kw::Tsql),
        }
    }

    fn body(&mut self, b: &StatementBody) {
        match b {
            StatementBody::Query(q) => self.query(*q),
            StatementBody::Gql(g) => self.gql_program(*g),
            StatementBody::Insert(Insert::Sql {
                table,
                alias,
                columns,
                source,
            }) => {
                self.kws(&[Kw::Insert, Kw::Into]);
                self.name(table);
                if let Some(a) = alias {
                    self.kw(Kw::As);
                    self.ident(a);
                }
                if !columns.is_empty() {
                    self.paren_idents(columns);
                }
                match source {
                    InsertSource::DefaultValues => self.kws(&[Kw::Default, Kw::Values]),
                    InsertSource::Query(q) => self.query(*q),
                }
            }
            StatementBody::Update(u) => {
                self.kw(Kw::Update);
                self.name(&u.table);
                self.alias(&u.alias);
                self.kw(Kw::Set);
                self.set_clauses(&u.set);
                self.where_(u.where_);
            }
            StatementBody::Delete(d) => {
                self.kws(&[Kw::Delete, Kw::From]);
                self.name(&d.table);
                self.alias(&d.alias);
                self.where_(d.where_);
            }
            StatementBody::Merge(m) => self.merge(m),
            StatementBody::Truncate(n) => {
                self.kws(&[Kw::Truncate, Kw::Table]);
                self.name(n);
            }
            StatementBody::CreateTable(t) => self.create_table(*t),
            StatementBody::CreateIndex(i) => {
                self.kw(Kw::Create);
                if i.unique {
                    self.kw(Kw::Unique);
                }
                if i.inverted {
                    self.kw(Kw::Inverted);
                }
                self.kw(Kw::Index);
                self.if_not_exists(i.if_not_exists);
                self.ident(&i.name);
                self.kw(Kw::On);
                self.name(&i.table);
                self.w("(");
                self.comma(&i.columns, |p, k| p.index_key(k));
                self.w(")");
            }
            StatementBody::CreatePropertyGraph(g) => {
                self.kws(&[Kw::Create, Kw::Property, Kw::Graph]);
                self.if_not_exists(g.if_not_exists);
                self.catalog(&g.name);
                self.kws(&[Kw::Vertex, Kw::Tables]);
                self.vertex_tables(&g.vertices);
                if !g.edges.is_empty() {
                    self.kws(&[Kw::Edge, Kw::Tables]);
                    self.edge_tables(&g.edges);
                }
            }
            StatementBody::CreateGqlGraph(g) => {
                self.kw(Kw::Create);
                if g.or_replace {
                    self.kws(&[Kw::Or, Kw::Replace]);
                }
                if g.property {
                    self.kw(Kw::Property);
                }
                self.kw(Kw::Graph);
                self.if_not_exists(g.if_not_exists);
                self.catalog(&g.name);
                self.gql_graph_spec(&g.spec);
            }
            StatementBody::CreateGraphType(t) => {
                self.kw(Kw::Create);
                if t.or_replace {
                    self.kws(&[Kw::Or, Kw::Replace]);
                }
                if t.property {
                    self.kw(Kw::Property);
                }
                self.kws(&[Kw::Graph, Kw::Type]);
                self.if_not_exists(t.if_not_exists);
                self.catalog(&t.name);
                match &t.source {
                    GraphTypeSource::CopyOf(c) => {
                        self.kws(&[Kw::As, Kw::Copy, Kw::Of]);
                        self.catalog(c);
                    }
                    GraphTypeSource::Nested(v) => {
                        self.kw(Kw::As);
                        self.nested_graph_type(v);
                    }
                    GraphTypeSource::Like(c) => {
                        self.kw(Kw::Like);
                        self.catalog(c);
                    }
                }
            }
            StatementBody::CreateSchema {
                if_not_exists,
                path,
            } => {
                self.kws(&[Kw::Create, Kw::Schema]);
                self.if_not_exists(*if_not_exists);
                self.path(path);
            }
            StatementBody::CreateJsonSchema {
                if_not_exists,
                text,
            } => {
                self.kws(&[Kw::Create, Kw::Json, Kw::Schema]);
                self.if_not_exists(*if_not_exists);
                self.literal(text);
            }
            StatementBody::AlterTable { name, actions } => {
                self.kws(&[Kw::Alter, Kw::Table]);
                self.name(name);
                self.comma(actions, |p, a| p.alter_table_action(a));
            }
            StatementBody::AlterPropertyGraph { name, action } => {
                self.kws(&[Kw::Alter, Kw::Property, Kw::Graph]);
                self.name(name);
                self.alter_graph_action(action);
            }
            StatementBody::Drop(d) => self.drop(d),
            StatementBody::StartTransaction { modes, then } => {
                self.kws(&[Kw::Start, Kw::Transaction]);
                self.transaction_modes(modes);
                if let Some(g) = then {
                    self.gql_program(*g);
                }
            }
            StatementBody::Commit { chain } => {
                self.kw(Kw::Commit);
                self.chain(*chain);
            }
            StatementBody::Rollback {
                chain,
                to_savepoint,
            } => {
                self.kw(Kw::Rollback);
                self.chain(*chain);
                if let Some(s) = to_savepoint {
                    self.kws(&[Kw::To, Kw::Savepoint]);
                    self.ident(s);
                }
            }
            StatementBody::Savepoint(s) => {
                self.kw(Kw::Savepoint);
                self.ident(s);
            }
            StatementBody::Release(s) => {
                self.kws(&[Kw::Release, Kw::Savepoint]);
                self.ident(s);
            }
            StatementBody::SetSessionDialect { dialect, version } => {
                self.kws(&[Kw::Set, Kw::Session, Kw::Dialect]);
                self.dialect(*dialect, *version);
            }
            StatementBody::SetSessionCharacteristics(m) => {
                self.kws(&[
                    Kw::Set,
                    Kw::Session,
                    Kw::Characteristics,
                    Kw::As,
                    Kw::Transaction,
                ]);
                self.transaction_modes(m);
            }
            StatementBody::SetSessionScanPolicy { forbid } => {
                self.kws(&[Kw::Set, Kw::Session, Kw::Scan, Kw::Policy]);
                self.kw(if *forbid { Kw::Forbid } else { Kw::Allow });
            }
            StatementBody::Explain { analyze, body, .. } => {
                self.kw(Kw::Explain);
                if *analyze {
                    self.kw(Kw::Analyze);
                }
                self.body(body);
            }
            StatementBody::SetTransaction(m) => {
                self.kws(&[Kw::Set, Kw::Transaction]);
                self.transaction_modes(m);
            }
            StatementBody::Session(cmds) => {
                for c in cmds {
                    self.session_command(c);
                }
            }
        }
    }

    fn opt_kw(&mut self, k: Option<Kw>) {
        if let Some(k) = k {
            self.kw(k);
        }
    }

    fn if_not_exists(&mut self, b: bool) {
        if b {
            self.kws(&[Kw::If, Kw::Not, Kw::Exists]);
        }
    }

    fn if_exists(&mut self, b: bool) {
        if b {
            self.kws(&[Kw::If, Kw::Exists]);
        }
    }

    fn chain(&mut self, c: Option<bool>) {
        if let Some(c) = c {
            self.kw(Kw::And);
            if !c {
                self.kw(Kw::No);
            }
            self.kw(Kw::Chain);
        }
    }

    fn where_(&mut self, e: Option<Id<Expr>>) {
        if let Some(e) = e {
            self.kw(Kw::Where);
            self.expr(e);
        }
    }

    fn set_clauses(&mut self, v: &[SetClause]) {
        self.comma(v, |p, c| match c {
            SetClause::Path { target, value } => {
                for (i, t) in target.iter().enumerate() {
                    if i > 0 {
                        p.g(".");
                        p.tight = true;
                    }
                    p.ident(t);
                }
                p.w("=");
                p.expr(*value);
            }
            SetClause::Row { targets, value } => {
                p.paren_idents(targets);
                p.w("=");
                p.expr(*value);
            }
        });
    }

    fn merge(&mut self, m: &Merge) {
        self.kws(&[Kw::Merge, Kw::Into]);
        self.name(&m.target);
        self.alias(&m.alias);
        self.kw(Kw::Using);
        self.table_ref(m.source);
        self.kw(Kw::On);
        self.expr(m.on);
        for w in &m.whens {
            self.kw(Kw::When);
            if !w.matched {
                self.kw(Kw::Not);
            }
            self.kw(Kw::Matched);
            if let Some(a) = w.and {
                self.kw(Kw::And);
                self.expr(a);
            }
            self.kw(Kw::Then);
            match &w.action {
                MergeAction::Update(s) => {
                    self.kws(&[Kw::Update, Kw::Set]);
                    self.set_clauses(s);
                }
                MergeAction::Delete => self.kw(Kw::Delete),
                MergeAction::Insert { columns, values } => {
                    self.kw(Kw::Insert);
                    if !columns.is_empty() {
                        self.paren_idents(columns);
                    }
                    match values {
                        None => self.kws(&[Kw::Default, Kw::Values]),
                        Some(v) => {
                            self.kw(Kw::Values);
                            self.paren_list(v);
                        }
                    }
                }
            }
        }
    }

    fn transaction_modes(&mut self, modes: &[TransactionMode]) {
        self.comma(modes, |p, m| match m {
            TransactionMode::Isolation(k) => {
                p.kws(&[Kw::Isolation, Kw::Level]);
                match k {
                    Kw::Uncommitted | Kw::Committed => p.kws(&[Kw::Read, *k]),
                    Kw::Repeatable => p.kws(&[Kw::Repeatable, Kw::Read]),
                    k => p.kw(*k),
                }
            }
            TransactionMode::ReadOnly => p.kws(&[Kw::Read, Kw::Only]),
            TransactionMode::ReadWrite => p.kws(&[Kw::Read, Kw::Write]),
        });
    }

    fn typed_value(&mut self, ty: Option<Id<Type>>) {
        if let Some(t) = ty {
            self.kw(Kw::Typed);
            self.ty(t);
        }
    }

    fn session_command(&mut self, c: &SessionCommand) {
        self.kw(Kw::Session);
        match c {
            SessionCommand::Close => self.kw(Kw::Close),
            SessionCommand::Reset { words, parameter } => {
                self.kw(Kw::Reset);
                self.kws(words);
                if let Some(p) = parameter {
                    self.param(p);
                }
            }
            SessionCommand::Set(s) => {
                self.kw(Kw::Set);
                match s {
                    SessionSet::Schema(c) => {
                        self.kw(Kw::Schema);
                        self.catalog(c);
                    }
                    SessionSet::Graph {
                        property,
                        parameter,
                        graph,
                    } => {
                        if *property {
                            self.kw(Kw::Property);
                        }
                        self.kw(Kw::Graph);
                        if let Some((ine, p)) = parameter {
                            self.if_not_exists(*ine);
                            self.param(p);
                            self.w("=");
                        }
                        self.catalog(graph);
                    }
                    SessionSet::TimeZone(l) => {
                        self.kws(&[Kw::Time, Kw::Zone]);
                        self.literal(l);
                    }
                    SessionSet::Value {
                        if_not_exists,
                        parameter,
                        ty,
                        value,
                    } => {
                        self.kw(Kw::Value);
                        self.if_not_exists(*if_not_exists);
                        self.param(parameter);
                        self.typed_value(*ty);
                        self.w("=");
                        self.expr(*value);
                    }
                    SessionSet::Table {
                        if_not_exists,
                        parameter,
                        body,
                    } => {
                        self.kws(&[Kw::Binding, Kw::Table]);
                        self.if_not_exists(*if_not_exists);
                        self.param(parameter);
                        self.w("=");
                        self.w("{");
                        self.procedure_body(body);
                        self.w("}");
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Schema definition

    fn create_table(&mut self, id: Id<CreateTable>) {
        let ast = self.ast;
        let t = &ast[id];
        self.kw(Kw::Create);
        if t.or_replace {
            self.kws(&[Kw::Or, Kw::Replace]);
        }
        if t.temporary {
            self.kw(Kw::Temporary);
        }
        self.kw(Kw::Table);
        self.if_not_exists(t.if_not_exists);
        self.name(&t.name);
        if !t.elements.is_empty() {
            self.w("(");
            self.comma(&t.elements, |p, e| match e {
                TableElement::Column(c) => p.column_definition(*c),
                TableElement::Constraint(c) => p.table_constraint(*c),
            });
            self.w(")");
        }
        if !t.options.is_empty() {
            self.kw(Kw::With);
            self.w("(");
            self.comma(&t.options, |p, o| {
                p.ident(&o.name);
                p.w("=");
                match &o.value {
                    TableOptionValue::Name(v) => p.ident(v),
                    TableOptionValue::Number(s) => p.w(p.text(*s)),
                }
            });
            self.w(")");
        }
        if let Some(preserve) = t.on_commit_preserve {
            self.kws(&[Kw::On, Kw::Commit]);
            self.kw(if preserve { Kw::Preserve } else { Kw::Delete });
            self.kw(Kw::Rows);
        }
    }

    fn column_definition(&mut self, id: Id<ColumnDefinition>) {
        let ast = self.ast;
        let c = &ast[id];
        self.ident(&c.name);
        self.ty(c.ty);
        for o in &c.options {
            match o {
                ColumnOption::Default(e) => {
                    self.kw(Kw::Default);
                    self.expr(*e);
                }
                ColumnOption::Generated { always, expr } => {
                    self.kw(Kw::Generated);
                    if *always {
                        self.kw(Kw::Always);
                    } else {
                        self.kws(&[Kw::By, Kw::Default]);
                    }
                    self.kw(Kw::As);
                    match expr {
                        None => self.kw(Kw::Identity),
                        Some(e) => {
                            self.w("(");
                            self.expr(*e);
                            self.w(")");
                        }
                    }
                }
                ColumnOption::Collate(n) => {
                    self.kw(Kw::Collate);
                    self.name(n);
                }
                ColumnOption::Reason { kind, text } => {
                    self.kw(match kind {
                        ReasonKind::Nullable => Kw::Nullable,
                        ReasonKind::Atomic => Kw::Atomic,
                    });
                    self.kw(Kw::Reason);
                    // Masked as `?` like every literal (user decision, ORM 3).
                    self.literal(text);
                }
                ColumnOption::Constraint { name, constraint } => {
                    if let Some(n) = name {
                        self.kw(Kw::Constraint);
                        self.ident(n);
                    }
                    match constraint {
                        ColumnConstraint::NotNull => self.kws(&[Kw::Not, Kw::Null]),
                        ColumnConstraint::Null => self.kw(Kw::Null),
                        ColumnConstraint::PrimaryKey => self.kws(&[Kw::Primary, Kw::Key]),
                        ColumnConstraint::Unique => self.kw(Kw::Unique),
                        ColumnConstraint::References(r) => {
                            self.kw(Kw::References);
                            self.references(r);
                        }
                        ColumnConstraint::Check(e) => {
                            self.kw(Kw::Check);
                            self.w("(");
                            self.expr(*e);
                            self.w(")");
                        }
                        ColumnConstraint::JsonSchema(id) => {
                            self.kws(&[Kw::Json, Kw::Schema]);
                            self.literal(id);
                        }
                    }
                }
            }
        }
    }

    fn references(&mut self, r: &References) {
        self.name(&r.table);
        if !r.columns.is_empty() {
            self.paren_idents(&r.columns);
        }
        for a in &r.actions {
            self.kw(Kw::On);
            self.kw(a.on);
            match a.action {
                Kw::No => self.kws(&[Kw::No, Kw::Action]),
                k @ (Kw::Null | Kw::Default) => self.kws(&[Kw::Set, k]),
                k => self.kw(k),
            }
        }
    }

    fn table_constraint(&mut self, id: Id<TableConstraint>) {
        let ast = self.ast;
        let c = &ast[id];
        if let Some(n) = &c.name {
            self.kw(Kw::Constraint);
            self.ident(n);
        }
        match &c.kind {
            TableConstraintKind::PrimaryKey(v) => {
                self.kws(&[Kw::Primary, Kw::Key]);
                self.w("(");
                self.comma(v, |p, (c, asc)| {
                    p.ident(c);
                    p.direction(*asc);
                });
                self.w(")");
            }
            TableConstraintKind::Unique(v) => {
                self.kw(Kw::Unique);
                self.paren_idents(v);
            }
            TableConstraintKind::ForeignKey {
                columns,
                references,
            } => {
                self.kws(&[Kw::Foreign, Kw::Key]);
                self.paren_idents(columns);
                self.kw(Kw::References);
                self.references(references);
            }
            TableConstraintKind::Check(e) => {
                self.kw(Kw::Check);
                self.w("(");
                self.expr(*e);
                self.w(")");
            }
            TableConstraintKind::Rule5(d) => self.rule5(d),
        }
    }

    fn rule5(&mut self, d: &Rule5Declaration) {
        match d {
            Rule5Declaration::BusinessKey(v) => {
                self.kws(&[Kw::Business, Kw::Key]);
                self.paren_idents(v);
            }
            Rule5Declaration::FunctionalDependency { from, to } => {
                self.kws(&[Kw::Functional, Kw::Dependency]);
                self.paren_idents(from);
                self.w("->");
                self.paren_idents(to);
            }
            Rule5Declaration::MultivaluedDependency { from, to } => {
                self.kws(&[Kw::Multivalued, Kw::Dependency]);
                self.paren_idents(from);
                self.w("->>");
                self.paren_idents(to);
            }
            Rule5Declaration::Path {
                name,
                columns,
                allow_scan,
            } => {
                self.kw(Kw::Path);
                self.ident(name);
                self.paren_idents(columns);
                if let Some(r) = allow_scan {
                    self.kws(&[Kw::Allow, Kw::Scan]);
                    self.literal(r);
                }
            }
            Rule5Declaration::JoinDependency(components) => {
                self.kws(&[Kw::Join, Kw::Dependency]);
                self.comma(components, |p, c| p.paren_idents(c));
            }
        }
    }

    fn alter_table_action(&mut self, a: &AlterTableAction) {
        match a {
            AlterTableAction::AddColumn(c) => {
                self.kws(&[Kw::Add, Kw::Column]);
                self.column_definition(*c);
            }
            AlterTableAction::AddConstraint(c) => {
                self.kw(Kw::Add);
                self.table_constraint(*c);
            }
            AlterTableAction::Drop {
                constraint,
                name,
                behavior,
            } => {
                self.kw(Kw::Drop);
                self.kw(if *constraint {
                    Kw::Constraint
                } else {
                    Kw::Column
                });
                self.ident(name);
                self.opt_kw(*behavior);
            }
            AlterTableAction::SetDefault { column, default } => {
                self.alter_column(column);
                self.kws(&[Kw::Set, Kw::Default]);
                self.expr(*default);
            }
            AlterTableAction::SetNotNull(c) => {
                self.alter_column(c);
                self.kws(&[Kw::Set, Kw::Not, Kw::Null]);
            }
            AlterTableAction::SetType { column, ty } => {
                self.alter_column(column);
                self.kws(&[Kw::Set, Kw::Data, Kw::Type]);
                self.ty(*ty);
            }
            AlterTableAction::DropDefault(c) => {
                self.alter_column(c);
                self.kws(&[Kw::Drop, Kw::Default]);
            }
            AlterTableAction::DropNotNull(c) => {
                self.alter_column(c);
                self.kws(&[Kw::Drop, Kw::Not, Kw::Null]);
            }
            AlterTableAction::RenameColumn { from, to } => {
                self.kws(&[Kw::Rename, Kw::Column]);
                self.ident(from);
                self.kw(Kw::To);
                self.ident(to);
            }
            AlterTableAction::RenameTable(n) => {
                self.kws(&[Kw::Rename, Kw::To]);
                self.name(n);
            }
            AlterTableAction::RenameConstraint { from, to } => {
                self.kws(&[Kw::Rename, Kw::Constraint]);
                self.ident(from);
                self.kw(Kw::To);
                self.ident(to);
            }
        }
    }

    fn alter_column(&mut self, c: &Ident) {
        self.kws(&[Kw::Alter, Kw::Column]);
        self.ident(c);
    }

    fn drop(&mut self, d: &Drop) {
        self.kw(Kw::Drop);
        match d {
            Drop::Table {
                if_exists,
                name,
                behavior,
            } => {
                self.kw(Kw::Table);
                self.if_exists(*if_exists);
                self.name(name);
                self.opt_kw(*behavior);
            }
            Drop::Index { if_exists, name } => {
                self.kw(Kw::Index);
                self.if_exists(*if_exists);
                self.name(name);
            }
            Drop::PropertyGraph {
                if_exists,
                name,
                behavior,
            } => {
                self.kws(&[Kw::Property, Kw::Graph]);
                self.if_exists(*if_exists);
                self.catalog(name);
                self.opt_kw(*behavior);
            }
            Drop::Graph { if_exists, name } => {
                self.kw(Kw::Graph);
                self.if_exists(*if_exists);
                self.catalog(name);
            }
            Drop::GraphType {
                property,
                if_exists,
                name,
            } => {
                if *property {
                    self.kw(Kw::Property);
                }
                self.kws(&[Kw::Graph, Kw::Type]);
                self.if_exists(*if_exists);
                self.catalog(name);
            }
            Drop::Schema { if_exists, path } => {
                self.kw(Kw::Schema);
                self.if_exists(*if_exists);
                self.path(path);
            }
            Drop::JsonSchema { if_exists, id } => {
                self.kws(&[Kw::Json, Kw::Schema]);
                self.if_exists(*if_exists);
                self.literal(id);
            }
        }
    }

    fn alter_graph_action(&mut self, action: &AlterGraphAction) {
        match action {
            AlterGraphAction::AddVertexTables(v) => {
                self.kws(&[Kw::Add, Kw::Vertex, Kw::Tables]);
                self.vertex_tables(v);
            }
            AlterGraphAction::AddEdgeTables(v) => {
                self.kws(&[Kw::Add, Kw::Edge, Kw::Tables]);
                self.edge_tables(v);
            }
            AlterGraphAction::DropTables {
                edges,
                tables,
                behavior,
            } => {
                self.kw(Kw::Drop);
                self.kw(if *edges { Kw::Edge } else { Kw::Vertex });
                self.kw(Kw::Tables);
                self.w("(");
                self.comma(tables, |p, n| p.name(n));
                self.w(")");
                self.opt_kw(*behavior);
            }
        }
    }

    fn vertex_tables(&mut self, v: &[VertexTable]) {
        self.w("(");
        self.comma(v, |p, t| p.vertex_table(t));
        self.w(")");
    }

    fn vertex_table(&mut self, t: &VertexTable) {
        self.element_table_head(&t.table, &t.alias, &t.key);
        self.element_labels(&t.labels);
    }

    fn edge_tables(&mut self, v: &[EdgeTable]) {
        self.w("(");
        self.comma(v, |p, t| p.edge_table(t));
        self.w(")");
    }

    fn edge_table(&mut self, t: &EdgeTable) {
        self.element_table_head(&t.table, &t.alias, &t.key);
        self.kw(Kw::Source);
        self.edge_endpoint(&t.source);
        self.kw(Kw::Destination);
        self.edge_endpoint(&t.destination);
        self.element_labels(&t.labels);
    }

    fn element_table_head(&mut self, table: &Name, alias: &Option<Ident>, key: &[Ident]) {
        self.name(table);
        if let Some(a) = alias {
            self.kw(Kw::As);
            self.ident(a);
        }
        if !key.is_empty() {
            self.kw(Kw::Key);
            self.paren_idents(key);
        }
    }

    fn edge_endpoint(&mut self, e: &EdgeEndpoint) {
        if !e.key.is_empty() {
            self.kw(Kw::Key);
            self.paren_idents(&e.key);
            self.kw(Kw::References);
        }
        self.name(&e.table);
        if !e.columns.is_empty() {
            self.paren_idents(&e.columns);
        }
    }

    fn element_labels(&mut self, l: &ElementLabels) {
        for (label, props) in &l.labels {
            match label {
                Some(n) => {
                    self.kw(Kw::Label);
                    self.ident(n);
                }
                None => self.kws(&[Kw::Default, Kw::Label]),
            }
            if let Some(p) = props {
                self.element_properties(p);
            }
        }
        if let Some(p) = &l.properties {
            self.element_properties(p);
        }
    }

    fn element_properties(&mut self, p: &ElementProperties) {
        match p {
            ElementProperties::None => self.kws(&[Kw::No, Kw::Properties]),
            ElementProperties::AllColumns { except } => {
                self.kws(&[Kw::Properties, Kw::All, Kw::Columns]);
                if !except.is_empty() {
                    self.kw(Kw::Except);
                    self.paren_idents(except);
                }
            }
            ElementProperties::List(v) => {
                self.kw(Kw::Properties);
                self.w("(");
                self.expr_as_list(v);
                self.w(")");
            }
        }
    }

    fn expr_as_list(&mut self, v: &[(Id<Expr>, Option<Ident>)]) {
        self.comma(v, |p, (e, a)| {
            p.expr(*e);
            if let Some(a) = a {
                p.kw(Kw::As);
                p.ident(a);
            }
        });
    }

    fn gql_graph_spec(&mut self, s: &GqlGraphSpec) {
        if let Some(l) = &s.like {
            self.kw(Kw::Like);
            self.catalog(l);
        } else {
            if s.typed {
                self.kw(Kw::Typed);
            }
            match &s.ty {
                Some(GraphTypeRef::Any) => self.kw(Kw::Any),
                Some(GraphTypeRef::Nested(v)) => self.nested_graph_type(v),
                Some(GraphTypeRef::Named(c)) => self.catalog(c),
                None => {}
            }
        }
        if let Some(c) = &s.copy_of {
            self.kws(&[Kw::As, Kw::Copy, Kw::Of]);
            self.catalog(c);
        }
    }

    fn nested_graph_type(&mut self, v: &[Id<GraphTypeElement>]) {
        self.w("{");
        self.comma(v, |p, e| p.graph_type_element(*e));
        self.w("}");
    }

    fn labels_and_properties(&mut self, l: &LabelsAndProperties) {
        if !l.labels.is_empty() {
            self.g(":");
            for (i, n) in l.labels.iter().enumerate() {
                if i > 0 {
                    self.g("&");
                }
                self.tight = true;
                self.ident(n);
            }
        }
        if let Some(props) = &l.properties {
            self.w("{");
            self.comma(props, |p, t| {
                p.ident(&t.name);
                p.ty(t.ty);
                if t.not_null {
                    p.kws(&[Kw::Not, Kw::Null]);
                }
            });
            self.w("}");
        }
    }

    /// A node type as a reference, `(alias labels)`.
    fn node_type_reference(&mut self, id: Id<GraphTypeElement>) {
        let ast = self.ast;
        if let GraphTypeElement::Node { labels, alias, .. } = &ast[id] {
            self.w("(");
            if let Some(a) = alias {
                self.ident(a);
            }
            self.labels_and_properties(labels);
            self.w(")");
        }
    }

    fn edge_type_arc(&mut self, d: EdgeDirection, labels: &LabelsAndProperties) {
        let (open, close) = arrow(d);
        self.w(open);
        self.g("[");
        self.labels_and_properties(labels);
        self.w("]");
        self.g(close);
    }

    fn graph_type_element(&mut self, id: Id<GraphTypeElement>) {
        let ast = self.ast;
        match &ast[id] {
            GraphTypeElement::Node { name: None, .. } => self.node_type_reference(id),
            GraphTypeElement::Node {
                name: Some(n),
                labels,
                alias,
            } => {
                self.kws(&[Kw::Node, Kw::Type]);
                self.ident(n);
                if let Some(a) = alias {
                    self.w("(");
                    self.ident(a);
                    self.labels_and_properties(labels);
                    self.w(")");
                } else {
                    self.labels_and_properties(labels);
                }
            }
            GraphTypeElement::Edge {
                direction,
                name,
                labels,
                endpoints,
                connecting,
            } => {
                if let Some((l, r)) = endpoints {
                    if let Some(n) = name {
                        self.kws(&[Kw::Edge, Kw::Type]);
                        self.ident(n);
                    }
                    self.node_type_reference(*l);
                    self.edge_type_arc(direction.unwrap_or(EdgeDirection::Right), labels);
                    self.node_type_reference(*r);
                    return;
                }
                match direction {
                    Some(EdgeDirection::Right) => self.kw(Kw::Directed),
                    Some(_) => self.kw(Kw::Undirected),
                    None => {}
                }
                self.kws(&[Kw::Edge, Kw::Type]);
                if let Some(n) = name {
                    self.ident(n);
                }
                self.labels_and_properties(labels);
                if let Some((a, d, b)) = connecting {
                    self.kw(Kw::Connecting);
                    self.w("(");
                    self.ident(a);
                    self.w(match d {
                        EdgeDirection::Left => "<-",
                        EdgeDirection::Undirected => "~",
                        _ => "->",
                    });
                    self.ident(b);
                    self.w(")");
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Queries

    fn query(&mut self, id: Id<Query>) {
        let ast = self.ast;
        let q = &ast[id];
        if let Some(w) = &q.with {
            self.with(w);
        }
        self.set_expr(q.body);
        if !q.order_by.is_empty() {
            self.order_by(&q.order_by);
        }
        if let Some(p) = &q.paging {
            match p {
                Paging::Limit { limit, offset } => {
                    self.kw(Kw::Limit);
                    self.expr(*limit);
                    if let Some(o) = offset {
                        self.kw(Kw::Offset);
                        self.expr(*o);
                    }
                }
                Paging::Offset { offset, fetch } => {
                    self.kw(Kw::Offset);
                    self.expr(*offset);
                    if let Some(f) = fetch {
                        self.fetch(f);
                    }
                }
                Paging::Fetch(f) => self.fetch(f),
            }
        }
        self.pipes(&q.pipes);
    }

    fn fetch(&mut self, f: &Fetch) {
        self.kws(&[Kw::Fetch, Kw::First]);
        if let Some(c) = f.count {
            self.expr(c);
        }
        self.kw(Kw::Rows);
        if f.with_ties {
            self.kws(&[Kw::With, Kw::Ties]);
        } else {
            self.kw(Kw::Only);
        }
    }

    fn with(&mut self, w: &With) {
        self.kw(Kw::With);
        if w.recursive {
            self.kw(Kw::Recursive);
        }
        self.common_tables(&w.tables);
    }

    fn common_tables(&mut self, v: &[CommonTable]) {
        self.comma(v, |p, c| {
            p.ident(&c.name);
            if !c.columns.is_empty() {
                p.paren_idents(&c.columns);
            }
            p.kw(Kw::As);
            p.w("(");
            p.query(c.query);
            p.w(")");
            if let Some(s) = &c.search {
                p.kw(Kw::Search);
                p.kw(if s.depth_first {
                    Kw::Depth
                } else {
                    Kw::Breadth
                });
                p.kws(&[Kw::First, Kw::By]);
                p.idents(&s.by);
                p.kw(Kw::Set);
                p.ident(&s.set);
            }
            if let Some(cy) = &c.cycle {
                p.kw(Kw::Cycle);
                p.idents(&cy.columns);
                p.kw(Kw::Set);
                p.ident(&cy.set);
                if let Some((a, b)) = &cy.values {
                    p.kw(Kw::To);
                    p.literal(a);
                    p.kw(Kw::Default);
                    p.literal(b);
                }
                p.kw(Kw::Using);
                p.ident(&cy.using);
            }
        });
    }

    fn corresponding(&mut self, c: &Option<Corresponding>) {
        match c {
            None => {}
            Some(Corresponding::ByName { on }) => {
                self.kws(&[Kw::By, Kw::Name]);
                if !on.is_empty() {
                    self.kw(Kw::On);
                    self.paren_idents(on);
                }
            }
            Some(Corresponding::Corresponding { strict, by }) => {
                if *strict {
                    self.kw(Kw::Strict);
                }
                self.kw(Kw::Corresponding);
                if !by.is_empty() {
                    self.kw(Kw::By);
                    self.paren_idents(by);
                }
            }
        }
    }

    fn set_expr(&mut self, id: Id<SetExpr>) {
        let ast = self.ast;
        match &ast[id] {
            SetExpr::Select(s) => self.select(*s),
            SetExpr::From(t) => {
                self.kw(Kw::From);
                self.comma(t, |p, t| p.table_ref(*t));
            }
            SetExpr::Values(v) => {
                self.kw(Kw::Values);
                self.values_rows(v);
            }
            SetExpr::Table(n) => {
                self.kw(Kw::Table);
                self.name(n);
            }
            SetExpr::Nested(q) => {
                self.w("(");
                self.query(*q);
                self.w(")");
            }
            SetExpr::Exprs(v) => self.exprs(v),
            SetExpr::SetOp {
                op,
                quantifier: q,
                corresponding,
                left,
                right,
            } => {
                self.set_expr(*left);
                self.w(set_op(*op));
                if let Some(q) = q {
                    self.w(quantifier(*q));
                }
                self.corresponding(corresponding);
                self.set_expr(*right);
            }
        }
    }

    /// The rows of `VALUES`: when masking, rows that mask to the same text are written once.
    fn values_rows(&mut self, v: &[Id<Expr>]) {
        if self.mask && v.len() > 1 {
            let texts: Vec<String> = v
                .iter()
                .map(|e| {
                    let mut p = Printer::new(self.src, self.ast, true);
                    p.expr(*e);
                    p.out
                })
                .collect();
            if texts.iter().all(|t| *t == texts[0]) {
                self.expr(v[0]);
                return;
            }
        }
        self.exprs(v);
    }

    fn select(&mut self, id: Id<SelectQuery>) {
        let ast = self.ast;
        let s = &ast[id];
        self.kw(Kw::Select);
        if let Some(q) = s.quantifier {
            self.w(quantifier(q));
        }
        self.select_items(&s.items);
        if !s.from.is_empty() {
            self.kw(Kw::From);
            self.comma(&s.from, |p, t| p.table_ref(*t));
        }
        self.where_(s.where_);
        if let Some(g) = &s.group_by {
            self.group_by(g);
        }
        if let Some(h) = s.having {
            self.kw(Kw::Having);
            self.expr(h);
        }
        if !s.windows.is_empty() {
            self.kw(Kw::Window);
            self.comma(&s.windows, |p, w| {
                p.ident(&w.name);
                p.kw(Kw::As);
                p.w("(");
                p.window_spec(&w.spec);
                p.w(")");
            });
        }
    }

    fn select_items(&mut self, v: &[SelectItem]) {
        self.comma(v, |p, i| match i {
            SelectItem::Star(_) => p.w("*"),
            SelectItem::Expr { expr, alias } => {
                p.expr(*expr);
                if let Some(a) = alias {
                    p.kw(Kw::As);
                    p.ident(a);
                }
            }
        });
    }

    fn group_by(&mut self, g: &GroupBy) {
        self.kws(&[Kw::Group, Kw::By]);
        if let Some(q) = g.quantifier {
            self.w(quantifier(q));
        }
        self.comma(&g.elements, |p, e| p.grouping_element(e));
    }

    fn grouping_element(&mut self, e: &GroupingElement) {
        match e {
            GroupingElement::Rollup(v) => {
                self.kw(Kw::Rollup);
                self.g("(");
                self.exprs(v);
                self.w(")");
            }
            GroupingElement::Cube(v) => {
                self.kw(Kw::Cube);
                self.g("(");
                self.exprs(v);
                self.w(")");
            }
            GroupingElement::Sets(v) => {
                self.kws(&[Kw::Grouping, Kw::Sets]);
                self.w("(");
                self.comma(v, |p, e| p.grouping_element(e));
                self.w(")");
            }
            GroupingElement::Expr(e) => self.expr(*e),
            GroupingElement::Empty => self.w("()"),
        }
    }

    fn window_spec(&mut self, w: &WindowSpec) {
        if let Some(b) = &w.base {
            self.ident(b);
        }
        if !w.partition_by.is_empty() {
            self.kws(&[Kw::Partition, Kw::By]);
            self.exprs(&w.partition_by);
        }
        if !w.order_by.is_empty() {
            self.order_by(&w.order_by);
        }
        if let Some(f) = &w.frame {
            self.kw(f.units);
            if let Some(end) = &f.end {
                self.kw(Kw::Between);
                self.frame_bound(&f.start);
                self.kw(Kw::And);
                self.frame_bound(end);
            } else {
                self.frame_bound(&f.start);
            }
            if let Some(x) = f.exclude {
                self.kw(Kw::Exclude);
                match x {
                    Kw::Current => self.kws(&[Kw::Current, Kw::Row]),
                    Kw::No => self.kws(&[Kw::No, Kw::Others]),
                    k => self.kw(k),
                }
            }
        }
    }

    fn frame_bound(&mut self, b: &FrameBound) {
        match b {
            FrameBound::UnboundedPreceding => self.kws(&[Kw::Unbounded, Kw::Preceding]),
            FrameBound::UnboundedFollowing => self.kws(&[Kw::Unbounded, Kw::Following]),
            FrameBound::CurrentRow => self.kws(&[Kw::Current, Kw::Row]),
            FrameBound::Preceding(e) => {
                self.expr(*e);
                self.kw(Kw::Preceding);
            }
            FrameBound::Following(e) => {
                self.expr(*e);
                self.kw(Kw::Following);
            }
        }
    }

    fn order_by(&mut self, v: &[SortSpec]) {
        self.kws(&[Kw::Order, Kw::By]);
        self.sort_specs(v);
    }

    fn sort_specs(&mut self, v: &[SortSpec]) {
        self.comma(v, |p, s| {
            p.expr(s.expr);
            p.direction(s.ascending);
            p.nulls(s.nulls_first);
        });
    }

    /// `IndexKeyPart`: the column, its `PATH '…' AS type` and its direction.
    fn index_key(&mut self, k: &IndexKeyPart) {
        self.ident(&k.column);
        if let Some(p) = &k.path {
            self.kw(Kw::Path);
            self.literal(&p.path);
            self.kw(Kw::As);
            self.ty(p.ty);
        }
        self.direction(k.asc);
    }

    fn direction(&mut self, asc: Option<bool>) {
        match asc {
            Some(true) => self.kw(Kw::Asc),
            Some(false) => self.kw(Kw::Desc),
            None => {}
        }
    }

    fn nulls(&mut self, first: Option<bool>) {
        if let Some(f) = first {
            self.kw(Kw::Nulls);
            self.kw(if f { Kw::First } else { Kw::Last });
        }
    }

    fn alias(&mut self, a: &Option<Alias>) {
        if let Some(a) = a {
            self.kw(Kw::As);
            self.ident(&a.name);
            if !a.columns.is_empty() {
                self.paren_idents(&a.columns);
            }
        }
    }

    fn table_sample(&mut self, s: &TableSample) {
        self.kw(Kw::Tablesample);
        self.ident(&s.method);
        self.w("(");
        self.expr(s.size);
        self.opt_kw(s.unit);
        self.w(")");
        if let Some(r) = s.repeatable {
            self.kw(Kw::Repeatable);
            self.w("(");
            self.expr(r);
            self.w(")");
        }
    }

    fn join_words(&mut self, kind: JoinKind, natural: bool, outer: bool) {
        if natural {
            self.kw(Kw::Natural);
        }
        match kind {
            JoinKind::Inner => {}
            JoinKind::Cross => self.kw(Kw::Cross),
            JoinKind::Left => self.kw(Kw::Left),
            JoinKind::Right => self.kw(Kw::Right),
            JoinKind::Full => self.kw(Kw::Full),
        }
        if outer {
            self.kw(Kw::Outer);
        }
        self.kw(Kw::Join);
    }

    fn join_spec(&mut self, s: &Option<JoinSpec>) {
        match s {
            None => {}
            Some(JoinSpec::On(e)) => {
                self.kw(Kw::On);
                self.expr(*e);
            }
            Some(JoinSpec::Using { columns, alias }) => {
                self.kw(Kw::Using);
                self.paren_idents(columns);
                if let Some(a) = alias {
                    self.kw(Kw::As);
                    self.ident(a);
                }
            }
        }
    }

    fn table_ref(&mut self, id: Id<TableRef>) {
        let ast = self.ast;
        match &ast[id] {
            TableRef::Named {
                name,
                alias,
                sample,
            } => {
                self.name(name);
                self.alias(alias);
                if let Some(s) = sample {
                    self.table_sample(s);
                }
            }
            TableRef::Derived {
                lateral,
                query,
                alias,
            } => {
                if *lateral {
                    self.kw(Kw::Lateral);
                }
                self.w("(");
                self.query(*query);
                self.w(")");
                self.alias(alias);
            }
            TableRef::Parenthesized { inner, alias } => {
                self.w("(");
                self.table_ref(*inner);
                self.w(")");
                self.alias(alias);
            }
            TableRef::Unnest {
                exprs,
                ordinality,
                alias,
            } => {
                self.kw(Kw::Unnest);
                self.g("(");
                self.exprs(exprs);
                self.w(")");
                if *ordinality {
                    self.kws(&[Kw::With, Kw::Ordinality]);
                }
                self.alias(alias);
            }
            TableRef::JsonTable { table, alias } => {
                self.json_table(*table);
                self.alias(alias);
            }
            TableRef::GraphTable { table, alias } => {
                let g = &ast[*table];
                self.kw(Kw::GraphTable);
                self.g("(");
                self.catalog(&g.graph);
                self.kw(Kw::Match);
                self.graph_pattern(g.pattern);
                self.kw(Kw::Columns);
                self.w("(");
                self.expr_as_list(&g.columns);
                self.w(")");
                self.w(")");
                self.alias(alias);
            }
            TableRef::Join {
                left,
                kind,
                natural,
                outer,
                right,
                spec,
            } => {
                self.table_ref(*left);
                self.join_words(*kind, *natural, *outer);
                self.table_ref(*right);
                self.join_spec(spec);
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Pipe steps

    fn pipes(&mut self, v: &[Id<PipeStep>]) {
        for s in v {
            self.w("|>");
            self.pipe_step(*s);
        }
    }

    fn subpipeline(&mut self, v: &[Id<PipeStep>]) {
        self.w("(");
        self.pipes(v);
        self.w(")");
    }

    fn aggregate_items(&mut self, v: &[AggregateItem]) {
        self.comma(v, |p, i| {
            p.expr(i.expr);
            if let Some(a) = &i.alias {
                p.kw(Kw::As);
                p.ident(a);
            }
            p.direction(i.ascending);
            p.nulls(i.nulls_first);
        });
    }

    fn unpivot_columns(&mut self, v: &[Ident]) {
        if v.len() == 1 {
            self.ident(&v[0]);
        } else {
            self.paren_idents(v);
        }
    }

    fn pipe_step(&mut self, id: Id<PipeStep>) {
        let ast = self.ast;
        match &ast[id] {
            PipeStep::Select {
                quantifier: q,
                items,
            } => {
                self.kw(Kw::Select);
                if let Some(q) = q {
                    self.w(quantifier(*q));
                }
                self.select_items(items);
            }
            PipeStep::Extend(items) => {
                self.kw(Kw::Extend);
                self.select_items(items);
            }
            PipeStep::Set(v) => {
                self.kw(Kw::Set);
                self.comma(v, |p, (n, e)| {
                    p.ident(n);
                    p.w("=");
                    p.expr(*e);
                });
            }
            PipeStep::Drop(v) => {
                self.kw(Kw::Drop);
                self.idents(v);
            }
            PipeStep::Rename(v) => {
                self.kw(Kw::Rename);
                self.comma(v, |p, (a, b)| {
                    p.ident(a);
                    p.kw(Kw::As);
                    p.ident(b);
                });
            }
            PipeStep::As(n) => {
                self.kw(Kw::As);
                self.ident(n);
            }
            PipeStep::Where(e) => {
                self.kw(Kw::Where);
                self.expr(*e);
            }
            PipeStep::Aggregate {
                items,
                group_by,
                and_order,
            } => {
                self.kw(Kw::Aggregate);
                self.aggregate_items(items);
                if !group_by.is_empty() {
                    self.kw(Kw::Group);
                    if *and_order {
                        self.kws(&[Kw::And, Kw::Order]);
                    }
                    self.kw(Kw::By);
                    self.aggregate_items(group_by);
                }
            }
            PipeStep::Distinct => self.kw(Kw::Distinct),
            PipeStep::Join {
                kind,
                natural,
                outer,
                table,
                spec,
            } => {
                self.join_words(*kind, *natural, *outer);
                self.table_ref(*table);
                self.join_spec(spec);
            }
            PipeStep::SetOperation(s) => {
                self.opt_kw(s.outer);
                self.w(set_op(s.op));
                self.w(quantifier(s.quantifier));
                self.corresponding(&s.corresponding);
                self.comma(&s.queries, |p, q| {
                    p.w("(");
                    p.query(*q);
                    p.w(")");
                });
            }
            PipeStep::OrderBy(v) => self.order_by(v),
            PipeStep::Limit { limit, offset } => {
                self.kw(Kw::Limit);
                self.expr(*limit);
                if let Some(o) = offset {
                    self.kw(Kw::Offset);
                    self.expr(*o);
                }
            }
            PipeStep::Versions(n) => {
                self.kw(Kw::Versions);
                self.expr(*n);
            }
            PipeStep::TableSample(s) => self.table_sample(s),
            PipeStep::With(v) => {
                self.kw(Kw::With);
                self.common_tables(v);
            }
            PipeStep::Pivot {
                aggregates,
                for_,
                values,
                alias,
            } => {
                self.kw(Kw::Pivot);
                self.w("(");
                self.expr_as_list(aggregates);
                self.kw(Kw::For);
                self.expr(*for_);
                self.kw(Kw::In);
                self.w("(");
                self.expr_as_list(values);
                self.w(")");
                self.w(")");
                self.alias(alias);
            }
            PipeStep::Unpivot {
                include_nulls,
                columns,
                name,
                sources,
                alias,
            } => {
                self.kw(Kw::Unpivot);
                if let Some(i) = include_nulls {
                    self.kw(if *i { Kw::Include } else { Kw::Exclude });
                    self.kw(Kw::Nulls);
                }
                self.w("(");
                self.unpivot_columns(columns);
                self.kw(Kw::For);
                self.ident(name);
                self.kw(Kw::In);
                self.w("(");
                self.comma(sources, |p, s| {
                    p.unpivot_columns(&s.columns);
                    if let Some(l) = &s.label {
                        p.kw(Kw::As);
                        p.literal(l);
                    }
                });
                self.w(")");
                self.w(")");
                self.alias(alias);
            }
            PipeStep::MatchRecognize { spec, alias } => {
                self.kw(Kw::MatchRecognize);
                self.w("(");
                self.row_pattern_recognition(spec);
                self.w(")");
                self.alias(alias);
            }
            PipeStep::Match {
                optional,
                graph,
                pattern,
            } => {
                if *optional {
                    self.kw(Kw::Optional);
                }
                self.kw(Kw::Match);
                if let Some(g) = graph {
                    self.kw(Kw::On);
                    self.catalog(g);
                }
                self.graph_pattern(*pattern);
            }
            PipeStep::Use(g) => {
                self.kw(Kw::Use);
                self.catalog(g);
            }
            PipeStep::Unnest {
                outer,
                expr,
                alias,
                ordinality,
            } => {
                if *outer {
                    self.kw(Kw::Outer);
                }
                self.kw(Kw::Unnest);
                self.expr(*expr);
                self.kw(Kw::As);
                self.ident(alias);
                if let Some(o) = ordinality {
                    self.kws(&[Kw::With, Kw::Ordinality, Kw::As]);
                    self.ident(o);
                }
            }
            PipeStep::Hierarchy {
                ancestors,
                of,
                inclusive,
                alias,
                depth_alias,
                max_depth,
            } => {
                self.kw(if *ancestors {
                    Kw::Ancestors
                } else {
                    Kw::Descendants
                });
                self.kw(Kw::Of);
                self.expr(*of);
                if *inclusive {
                    self.kw(Kw::Inclusive);
                }
                self.kw(Kw::As);
                self.ident(alias);
                if let Some(d) = depth_alias {
                    self.kws(&[Kw::With, Kw::Depth, Kw::As]);
                    self.ident(d);
                }
                if let Some(m) = max_depth {
                    self.kws(&[Kw::Max, Kw::Depth]);
                    self.expr(*m);
                }
            }
            PipeStep::RecursiveUnion {
                quantifier: q,
                by_name,
                body,
                alias,
            } => {
                self.kws(&[Kw::Recursive, Kw::Union]);
                self.w(quantifier(*q));
                if *by_name {
                    self.kws(&[Kw::By, Kw::Name]);
                }
                match body {
                    RecursiveBody::Steps(v) => self.subpipeline(v),
                    RecursiveBody::Query(q) => {
                        self.w("(");
                        self.query(*q);
                        self.w(")");
                    }
                }
                if let Some(a) = alias {
                    self.kw(Kw::As);
                    self.ident(a);
                }
            }
            PipeStep::Assert(v) => {
                self.kw(Kw::Assert);
                self.exprs(v);
            }
            PipeStep::Describe => self.kw(Kw::Describe),
            PipeStep::If { branches, else_ } => {
                for (i, (c, steps)) in branches.iter().enumerate() {
                    self.kw(if i == 0 { Kw::If } else { Kw::Elseif });
                    self.expr(*c);
                    self.kw(Kw::Then);
                    self.subpipeline(steps);
                }
                if let Some(e) = else_ {
                    self.kw(Kw::Else);
                    self.subpipeline(e);
                }
            }
            PipeStep::Tee(v) => {
                self.kw(Kw::Tee);
                self.comma(v, |p, s| p.subpipeline(s));
            }
            PipeStep::Fork(v) => {
                self.kw(Kw::Fork);
                self.comma(v, |p, s| p.subpipeline(s));
            }
            PipeStep::Finish => self.kw(Kw::Finish),
            PipeStep::CreateTable(t) => self.create_table(*t),
            PipeStep::InsertInto { table, columns } => {
                self.kws(&[Kw::Insert, Kw::Into]);
                self.name(table);
                if !columns.is_empty() {
                    self.paren_idents(columns);
                }
            }
            PipeStep::ExportData {
                to,
                format,
                overwrite,
                compression,
            } => {
                self.kws(&[Kw::Export, Kw::Data, Kw::To]);
                match to {
                    ExportTarget::String(l) => self.literal(l),
                    ExportTarget::Param(p) => self.param(p),
                }
                self.kw(Kw::Format);
                self.ident(format);
                if *overwrite {
                    self.kw(Kw::Overwrite);
                }
                if let Some(c) = compression {
                    self.kw(Kw::Compression);
                    self.ident(c);
                }
            }
        }
    }

    fn row_pattern_recognition(&mut self, r: &RowPatternRecognition) {
        if !r.partition_by.is_empty() {
            self.kws(&[Kw::Partition, Kw::By]);
            self.exprs(&r.partition_by);
        }
        if !r.order_by.is_empty() {
            self.order_by(&r.order_by);
        }
        if !r.measures.is_empty() {
            self.kw(Kw::Measures);
            self.comma(&r.measures, |p, (e, n)| {
                p.expr(*e);
                p.kw(Kw::As);
                p.ident(n);
            });
        }
        match &r.rows_per_match {
            None => {}
            Some(RowsPerMatch::One) => self.kws(&[Kw::One, Kw::Row, Kw::Per, Kw::Match]),
            Some(RowsPerMatch::All(w)) => {
                self.kws(&[Kw::All, Kw::Rows, Kw::Per, Kw::Match]);
                match w {
                    Some(Kw::With) => self.kws(&[Kw::With, Kw::Unmatched, Kw::Rows]),
                    Some(k) => self.kws(&[*k, Kw::Empty, Kw::Matches]),
                    None => {}
                }
            }
        }
        match &r.after_match {
            None => {}
            Some(a) => {
                self.kws(&[Kw::After, Kw::Match, Kw::Skip]);
                match a {
                    AfterMatchSkip::PastLastRow => self.kws(&[Kw::Past, Kw::Last, Kw::Row]),
                    AfterMatchSkip::ToNextRow => self.kws(&[Kw::To, Kw::Next, Kw::Row]),
                    AfterMatchSkip::To { position, variable } => {
                        self.kw(Kw::To);
                        self.opt_kw(*position);
                        self.ident(variable);
                    }
                }
            }
        }
        self.opt_kw(r.mode);
        self.kw(Kw::Pattern);
        self.w("(");
        self.row_pattern(&r.pattern);
        self.w(")");
        if !r.subsets.is_empty() {
            self.kw(Kw::Subset);
            self.comma(&r.subsets, |p, (n, v)| {
                p.ident(n);
                p.w("=");
                p.paren_idents(v);
            });
        }
        self.kw(Kw::Define);
        self.comma(&r.define, |p, (n, e)| {
            p.ident(n);
            p.kw(Kw::As);
            p.expr(*e);
        });
    }

    fn row_pattern(&mut self, r: &RowPattern) {
        for (i, alt) in r.alternatives.iter().enumerate() {
            if i > 0 {
                self.w("|");
            }
            for item in alt {
                self.row_pattern_item(item);
            }
        }
    }

    fn row_pattern_item(&mut self, i: &RowPatternItem) {
        match i {
            RowPatternItem::Variable(v) => self.ident(v),
            RowPatternItem::End(_) => self.w("$"),
            RowPatternItem::Start(_) => self.w("^"),
            RowPatternItem::Group(p) => {
                self.w("(");
                if let Some(p) = p {
                    self.row_pattern(p);
                }
                self.w(")");
            }
            RowPatternItem::Permute(v) => {
                self.kw(Kw::Permute);
                self.g("(");
                self.comma(v, |p, r| p.row_pattern(r));
                self.w(")");
            }
            RowPatternItem::Quantifier(_, c) => {
                let s = c.to_string();
                self.g(&s);
            }
            RowPatternItem::Exclusion(p) => {
                self.w("{-");
                self.row_pattern(p);
                self.w("-");
                self.g("}");
            }
            RowPatternItem::Bounds {
                min, comma, max, ..
            } => {
                self.g("{");
                self.bounds(*min, *comma, *max);
                self.w("}");
            }
        }
    }

    fn bounds(&mut self, min: Option<Span>, comma: bool, max: Option<Span>) {
        if let Some(m) = min {
            self.tight = true;
            self.number(m);
        }
        if comma {
            self.g(",");
        }
        if let Some(m) = max {
            self.tight = true;
            self.number(m);
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Graph patterns

    fn graph_pattern(&mut self, id: Id<GraphPattern>) {
        let ast = self.ast;
        let g = &ast[id];
        if let Some((a, b)) = g.match_mode {
            self.kws(&[a, b]);
        }
        self.comma(&g.paths, |p, path| p.path_pattern(*path));
        if let Some(k) = &g.keep {
            self.kw(Kw::Keep);
            self.path_prefix(k);
        }
        self.where_(g.where_);
    }

    fn path_pattern(&mut self, id: Id<PathPattern>) {
        let ast = self.ast;
        let p = &ast[id];
        if let Some(v) = &p.variable {
            self.ident(v);
            self.w("=");
        }
        if let Some(pre) = &p.prefix {
            self.path_prefix(pre);
        }
        self.path_expr(p.expr);
    }

    fn path_prefix(&mut self, p: &PathPrefix) {
        self.opt_kw(p.search);
        if p.shortest {
            self.kw(Kw::Shortest);
        }
        self.opt_number(p.count);
        self.opt_kw(p.mode);
        if p.search.is_some() || p.mode.is_some() {
            self.kw(Kw::Paths);
        }
        if p.groups {
            self.kw(Kw::Groups);
        }
    }

    fn quantifier(&mut self, q: &GraphQuantifier) {
        match q {
            GraphQuantifier::Star => self.g("*"),
            GraphQuantifier::Plus => self.g("+"),
            GraphQuantifier::Question => self.g("?"),
            GraphQuantifier::Bounds { min, comma, max } => {
                self.g("{");
                self.bounds(*min, *comma, *max);
                self.w("}");
            }
        }
    }

    fn path_expr(&mut self, id: Id<PathExpr>) {
        let ast = self.ast;
        match &ast[id] {
            PathExpr::Union { terms, multiset } => {
                for (i, t) in terms.iter().enumerate() {
                    if i > 0 {
                        self.w(if multiset[i - 1] { "|+|" } else { "|" });
                    }
                    self.path_expr(*t);
                }
            }
            PathExpr::Concat(v) => {
                for e in v {
                    self.path_expr(*e);
                }
            }
            PathExpr::Quantified { inner, quantifier } => {
                self.path_expr(*inner);
                self.quantifier(quantifier);
            }
            PathExpr::Node(f) => {
                self.w("(");
                self.element_filler(f);
                self.w(")");
            }
            PathExpr::Edge { direction, filler } => match filler {
                None => self.w(short_arrow(*direction)),
                Some(f) => {
                    let (open, close) = arrow(*direction);
                    self.w(open);
                    self.g("[");
                    self.element_filler(f);
                    self.w("]");
                    self.g(close);
                }
            },
            PathExpr::SimplifiedEdge {
                direction,
                contents,
            } => {
                let (open, close) = arrow(*direction);
                self.w(open);
                self.g("/");
                self.simplified(*contents);
                self.w("/");
                self.g(close);
            }
            PathExpr::Parenthesized {
                variable,
                mode,
                expr,
                where_,
            } => {
                self.w("(");
                if let Some(v) = variable {
                    self.ident(v);
                    self.w("=");
                }
                if let Some((m, p)) = mode {
                    self.kw(*m);
                    self.opt_kw(*p);
                }
                self.path_expr(*expr);
                self.where_(*where_);
                self.w(")");
            }
        }
    }

    fn element_filler(&mut self, f: &ElementFiller) {
        if let Some(v) = &f.variable {
            self.ident(v);
        }
        if let Some(l) = f.labels {
            self.g(":");
            self.tight = true;
            self.label_expr(l, 0);
        }
        self.where_(f.where_);
        if let Some(p) = &f.properties {
            self.field_map(p);
        }
    }

    fn field_map(&mut self, v: &[(Ident, Id<Expr>)]) {
        self.w("{");
        self.comma(v, |p, (k, e)| {
            p.ident(k);
            p.g(":");
            p.expr(*e);
        });
        self.w("}");
    }

    /// A label expression; `level` is 0 inside `|`, 1 inside `&`, 2 inside `!`.
    fn label_expr(&mut self, id: Id<LabelExpr>, level: u8) {
        let ast = self.ast;
        let (own, parens) = match &ast[id] {
            LabelExpr::Or(_) => (0, level > 0),
            LabelExpr::And(_) => (1, level > 1),
            _ => (2, false),
        };
        if parens {
            self.w("(");
        }
        match &ast[id] {
            LabelExpr::Or(v) | LabelExpr::And(v) => {
                let sep = if own == 0 { "|" } else { "&" };
                for (i, e) in v.iter().enumerate() {
                    if i > 0 {
                        self.g(sep);
                        self.tight = true;
                    }
                    self.label_expr(*e, own + 1);
                }
            }
            LabelExpr::Not(e) => {
                self.w("!");
                self.tight = true;
                self.label_expr(*e, 2);
            }
            LabelExpr::Name(n) => self.ident(n),
            LabelExpr::Wildcard => self.w("%"),
        }
        if parens {
            self.w(")");
        }
    }

    fn simplified(&mut self, id: Id<Simplified>) {
        let ast = self.ast;
        match &ast[id] {
            Simplified::Union { terms, multiset } => {
                for (i, t) in terms.iter().enumerate() {
                    if i > 0 {
                        self.w(if multiset[i - 1] { "|+|" } else { "|" });
                    }
                    self.simplified(*t);
                }
            }
            Simplified::Concat(v) => {
                for e in v {
                    self.simplified(*e);
                }
            }
            Simplified::Conjunction(v) => {
                for (i, e) in v.iter().enumerate() {
                    if i > 0 {
                        self.w("&");
                    }
                    self.simplified(*e);
                }
            }
            Simplified::Quantified { inner, quantifier } => {
                self.simplified(*inner);
                self.quantifier(quantifier);
            }
            Simplified::Tertiary {
                prefix,
                negated,
                label,
                group,
                right,
            } => {
                let pre = match prefix {
                    Some(EdgeDirection::Left) => "<",
                    Some(EdgeDirection::LeftOrUndirected) => "<~",
                    Some(EdgeDirection::Undirected) => "~",
                    Some(_) => "-",
                    None => "",
                };
                let mut started = false;
                if !pre.is_empty() {
                    self.w(pre);
                    started = true;
                }
                if *negated {
                    if started {
                        self.g("!");
                    } else {
                        self.w("!");
                    }
                    started = true;
                }
                if started {
                    self.tight = true;
                }
                if let Some(l) = label {
                    self.ident(l);
                } else if let Some(g) = group {
                    self.w("(");
                    self.simplified(*g);
                    self.w(")");
                }
                if *right {
                    self.g(">");
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // GQL

    fn gql_program(&mut self, id: Id<GqlProgram>) {
        let ast = self.ast;
        let g = &ast[id];
        if let Some(a) = &g.at {
            self.kw(Kw::At);
            self.catalog(a);
        }
        for b in &g.bindings {
            self.binding(b);
        }
        self.block(&g.block);
        self.pipes(&g.pipes);
        self.opt_kw(g.end);
    }

    fn procedure_body(&mut self, b: &GqlProcedureBody) {
        if let Some(a) = &b.at {
            self.kw(Kw::At);
            self.catalog(a);
        }
        for d in &b.bindings {
            self.binding(d);
        }
        self.block(&b.block);
    }

    fn binding(&mut self, b: &BindingDefinition) {
        match b {
            BindingDefinition::Graph {
                property,
                name,
                graph,
            } => {
                if *property {
                    self.kw(Kw::Property);
                }
                self.kw(Kw::Graph);
                self.ident(name);
                self.w("=");
                self.catalog(graph);
            }
            BindingDefinition::Table { name, body } => {
                self.kws(&[Kw::Binding, Kw::Table]);
                self.ident(name);
                self.w("=");
                self.w("{");
                self.procedure_body(body);
                self.w("}");
            }
            BindingDefinition::Value { name, ty, value } => {
                self.kw(Kw::Value);
                self.ident(name);
                self.typed_value(*ty);
                self.w("=");
                self.expr(*value);
            }
        }
    }

    fn block(&mut self, b: &GqlBlock) {
        for (i, s) in b.segments.iter().enumerate() {
            if i > 0 {
                self.kw(Kw::Next);
                if !s.yield_.is_empty() {
                    self.kw(Kw::Yield);
                    self.comma(&s.yield_, |p, (a, b)| {
                        p.ident(a);
                        if let Some(b) = b {
                            p.kw(Kw::As);
                            p.ident(b);
                        }
                    });
                }
            }
            for part in &s.first {
                self.gql_part(*part);
            }
            for (c, parts) in &s.rest {
                match c {
                    QueryConjunction::Otherwise => self.kw(Kw::Otherwise),
                    QueryConjunction::Set(op, q) => {
                        self.w(set_op(*op));
                        if let Some(q) = q {
                            self.w(quantifier(*q));
                        }
                    }
                }
                for part in parts {
                    self.gql_part(*part);
                }
            }
        }
    }

    fn match_statement(&mut self, m: &MatchStatement) {
        self.kw(Kw::Match);
        self.graph_pattern(m.pattern);
        if !m.yield_.is_empty() {
            self.kw(Kw::Yield);
            self.idents(&m.yield_);
        }
    }

    fn call_statement(&mut self, c: &CallStatement) {
        self.kw(Kw::Call);
        if let Some(s) = &c.scope {
            self.paren_idents(s);
        }
        self.w("{");
        self.procedure_body(&c.body);
        self.w("}");
    }

    fn gql_part(&mut self, id: Id<GqlPart>) {
        let ast = self.ast;
        match &ast[id] {
            GqlPart::Use(g) => {
                self.kw(Kw::Use);
                self.catalog(g);
            }
            GqlPart::Match(m) => self.match_statement(m),
            GqlPart::OptionalMatch(v) => {
                self.kw(Kw::Optional);
                if v.len() == 1 {
                    self.match_statement(&v[0]);
                } else {
                    self.w("{");
                    for m in v {
                        self.match_statement(m);
                    }
                    self.w("}");
                }
            }
            GqlPart::OptionalCall(c) => {
                self.kw(Kw::Optional);
                self.call_statement(c);
            }
            GqlPart::Let(v) => {
                self.kw(Kw::Let);
                self.comma(v, |p, d| match d {
                    LetDefinition::Value { name, ty, value } => {
                        p.kw(Kw::Value);
                        p.ident(name);
                        p.typed_value(*ty);
                        p.w("=");
                        p.expr(*value);
                    }
                    LetDefinition::Plain { name, value } => {
                        p.ident(name);
                        p.w("=");
                        p.expr(*value);
                    }
                });
            }
            GqlPart::For { var, source, with } => {
                self.kw(Kw::For);
                self.ident(var);
                self.kw(Kw::In);
                self.expr(*source);
                if let Some((k, n)) = with {
                    self.kws(&[Kw::With, *k]);
                    self.ident(n);
                }
            }
            GqlPart::Filter(e) => {
                self.kws(&[Kw::Filter, Kw::Where]);
                self.expr(*e);
            }
            GqlPart::OrderBy(v) => self.order_by(v),
            GqlPart::Offset(e) => {
                self.kw(Kw::Offset);
                self.expr(*e);
            }
            GqlPart::Limit(e) => {
                self.kw(Kw::Limit);
                self.expr(*e);
            }
            GqlPart::Return(r) => {
                self.kw(Kw::Return);
                match r {
                    ReturnItems::NoBindings => self.kws(&[Kw::No, Kw::Bindings]),
                    ReturnItems::Items {
                        quantifier: q,
                        items,
                        group_by,
                    } => {
                        if let Some(q) = q {
                            self.w(quantifier(*q));
                        }
                        match items {
                            None => self.w("*"),
                            Some(v) => self.expr_as_list(v),
                        }
                        if let Some(g) = group_by {
                            self.group_by(g);
                        }
                    }
                }
            }
            GqlPart::Finish => self.kw(Kw::Finish),
            GqlPart::Remove(v) => {
                self.kw(Kw::Remove);
                self.comma(v, |p, r| match r {
                    RemoveItem::Property { var, prop } => {
                        p.ident(var);
                        p.g(".");
                        p.tight = true;
                        p.ident(prop);
                    }
                    RemoveItem::Label { var, label } => {
                        p.ident(var);
                        p.g(":");
                        p.tight = true;
                        p.ident(label);
                    }
                });
            }
            GqlPart::Delete { detach, items } => {
                self.opt_kw(*detach);
                self.kw(Kw::Delete);
                self.exprs(items);
            }
            GqlPart::Call(c) => self.call_statement(c),
            GqlPart::Nested(b) => {
                self.w("{");
                self.procedure_body(b);
                self.w("}");
            }
            GqlPart::Insert(paths) => {
                self.kw(Kw::Insert);
                self.comma(paths, |p, path| {
                    p.insert_node(&path.nodes[0]);
                    for (i, (d, f)) in path.edges.iter().enumerate() {
                        let (open, close) = arrow(*d);
                        p.w(open);
                        p.g("[");
                        p.element_filler(f);
                        p.w("]");
                        p.g(close);
                        p.insert_node(&path.nodes[i + 1]);
                    }
                });
            }
            GqlPart::Set(v) => {
                self.kw(Kw::Set);
                self.comma(v, |p, item| match item {
                    SetGraphItem::Property { var, prop, value } => {
                        p.ident(var);
                        p.g(".");
                        p.tight = true;
                        p.ident(prop);
                        p.w("=");
                        p.expr(*value);
                    }
                    SetGraphItem::AllProperties { var, map } => {
                        p.ident(var);
                        p.w("=");
                        p.field_map(map);
                    }
                    SetGraphItem::Label { var, label } => {
                        p.ident(var);
                        p.g(":");
                        p.tight = true;
                        p.ident(label);
                    }
                });
            }
        }
    }

    fn insert_node(&mut self, f: &ElementFiller) {
        self.w("(");
        self.element_filler(f);
        self.w(")");
    }

    // -----------------------------------------------------------------------------------------------------------
    // Expressions

    fn exprs(&mut self, v: &[Id<Expr>]) {
        self.comma(v, |p, e| p.expr(*e));
    }

    /// Whether `e` is a literal, a parameter, or a signed literal: what masking writes as `?`.
    fn is_constant(&self, e: Id<Expr>) -> bool {
        match &self.ast[e] {
            Expr::Literal(_) | Expr::Param(_) => true,
            Expr::Unary {
                op: UnaryOp::Plus | UnaryOp::Minus,
                operand,
            } => matches!(self.ast[*operand], Expr::Literal(_) | Expr::Param(_)),
            _ => false,
        }
    }

    /// A list of expressions inside brackets the caller writes: `?...` when masking a list of constants.
    fn list(&mut self, v: &[Id<Expr>]) {
        if self.mask && !v.is_empty() && v.iter().all(|e| self.is_constant(*e)) {
            self.w("?...");
        } else {
            self.exprs(v);
        }
    }

    fn paren_list(&mut self, v: &[Id<Expr>]) {
        self.w("(");
        self.list(v);
        self.w(")");
    }

    fn document_path(&mut self, p: &DocumentPath) {
        self.opt_kw(p.mode);
        for (i, s) in p.steps.iter().enumerate() {
            match s {
                DocumentStep::Member(n) => {
                    if i > 0 {
                        self.g(".");
                        self.tight = true;
                    }
                    if self.mask {
                        // A JSON key matches exactly (user decision 16): quoted or not, it keeps its case, written
                        // as a delimited identifier so both spellings give one fingerprint.
                        let q = format!("\"{}\"", n.value.replace('"', "\"\""));
                        self.w(&q);
                    } else {
                        self.ident(n);
                    }
                }
                DocumentStep::Wildcard => {
                    if i > 0 {
                        self.g(".*");
                    } else {
                        self.w("*");
                    }
                }
                DocumentStep::Subscript(sub) => {
                    if i > 0 {
                        self.g("[");
                    } else {
                        self.w("[");
                    }
                    match &sub.indexes {
                        None => self.w("*"),
                        Some(v) => self.comma(v, |p, (a, b)| {
                            p.expr(*a);
                            if let Some(b) = b {
                                p.kw(Kw::To);
                                p.expr(*b);
                            }
                        }),
                    }
                    self.where_(sub.filter);
                    self.w("]");
                }
            }
        }
    }

    fn call(&mut self, c: &Call) {
        if let Some(t) = c.target {
            self.expr(t);
            self.g(".");
            self.tight = true;
        }
        self.ident(&c.name);
        self.g("(");
        match &c.args {
            CallArgs::Star => self.w("*"),
            CallArgs::List {
                quantifier: q,
                args,
                order_by,
            } => {
                if let Some(q) = q {
                    self.w(quantifier(*q));
                }
                self.exprs(args);
                if !order_by.is_empty() {
                    self.order_by(order_by);
                }
            }
        }
        self.w(")");
        if let Some(f) = c.filter {
            self.kw(Kw::Filter);
            self.w("(");
            self.kw(Kw::Where);
            self.expr(f);
            self.w(")");
        }
        if !c.within_group.is_empty() {
            self.kws(&[Kw::Within, Kw::Group]);
            self.w("(");
            self.order_by(&c.within_group);
            self.w(")");
        }
        match &c.over {
            None => {}
            Some(Over::Named(n)) => {
                self.kw(Kw::Over);
                self.ident(n);
            }
            Some(Over::Spec(s)) => {
                self.kw(Kw::Over);
                self.w("(");
                self.window_spec(s);
                self.w(")");
            }
        }
        if let Some(r) = c.respect_nulls {
            self.kw(if r { Kw::Respect } else { Kw::Ignore });
            self.kw(Kw::Nulls);
        }
    }

    fn is_test(&mut self, t: &IsTest) {
        match t {
            IsTest::Null => self.kw(Kw::Null),
            IsTest::True => self.kw(Kw::True),
            IsTest::False => self.kw(Kw::False),
            IsTest::Unknown => self.kw(Kw::Unknown),
            IsTest::Json { kind, unique } => {
                self.kw(Kw::Json);
                self.opt_kw(*kind);
                self.unique_keys(*unique);
            }
            IsTest::Labeled(l) => {
                self.kw(Kw::Labeled);
                self.label_expr(*l, 0);
            }
            IsTest::Directed => self.kw(Kw::Directed),
            IsTest::Typed(ty) => {
                self.kw(Kw::Typed);
                self.ty(*ty);
            }
            IsTest::DistinctFrom(e) => {
                self.kws(&[Kw::Distinct, Kw::From]);
                self.expr(*e);
            }
            IsTest::Of(k, e) => {
                self.kws(&[*k, Kw::Of]);
                self.expr(*e);
            }
        }
    }

    fn unique_keys(&mut self, u: Option<bool>) {
        if let Some(u) = u {
            self.kw(if u { Kw::With } else { Kw::Without });
            self.kws(&[Kw::Unique, Kw::Keys]);
        }
    }

    fn not(&mut self, not: bool) {
        if not {
            self.kw(Kw::Not);
        }
    }

    fn expr(&mut self, id: Id<Expr>) {
        let ast = self.ast;
        if self.mask && self.is_constant(id) {
            self.w("?");
            return;
        }
        match &ast[id] {
            Expr::Literal(l) => self.literal(l),
            Expr::Param(p) => self.param(p),
            Expr::At => self.w("@"),
            Expr::Name(n) => self.ident(n),
            Expr::Call(c) => self.call(c),
            Expr::Grouping(v) => {
                self.kw(Kw::Grouping);
                self.g("(");
                self.exprs(v);
                self.w(")");
            }
            Expr::Member { base, field } => {
                self.expr(*base);
                self.g(".");
                self.tight = true;
                self.ident(field);
            }
            Expr::MemberStar(base) => {
                self.expr(*base);
                self.g(".*");
            }
            Expr::Subscript { base, index } => {
                self.expr(*base);
                self.g("[");
                self.expr(*index);
                self.w("]");
            }
            Expr::AtTimeZone { base, zone } => {
                self.expr(*base);
                self.kw(Kw::At);
                match zone {
                    None => self.kw(Kw::Local),
                    Some(z) => {
                        self.kws(&[Kw::Time, Kw::Zone]);
                        self.expr(*z);
                    }
                }
            }
            Expr::Collate { base, collation } => {
                self.expr(*base);
                self.kw(Kw::Collate);
                self.name(collation);
            }
            Expr::Unary { op, operand } => {
                match op {
                    UnaryOp::Plus => self.w("+"),
                    UnaryOp::Minus => self.w("-"),
                    UnaryOp::Not => self.kw(Kw::Not),
                    UnaryOp::LevelOf => self.kws(&[Kw::Level, Kw::Of]),
                }
                if matches!(op, UnaryOp::Plus | UnaryOp::Minus) {
                    self.tight = true;
                }
                self.expr(*operand);
            }
            Expr::Binary { op, left, right } => {
                self.expr(*left);
                self.w(op.text());
                self.expr(*right);
            }
            Expr::Quantified {
                op,
                left,
                quantifier: q,
                query,
            } => {
                self.expr(*left);
                self.w(op.text());
                self.kw(*q);
                self.w("(");
                self.query(*query);
                self.w(")");
            }
            Expr::Is { expr, not, test } => {
                self.expr(*expr);
                self.kw(Kw::Is);
                self.not(*not);
                self.is_test(test);
            }
            Expr::Between {
                expr,
                not,
                symmetry,
                low,
                high,
            } => {
                self.expr(*expr);
                self.not(*not);
                self.kw(Kw::Between);
                self.opt_kw(*symmetry);
                self.expr(*low);
                self.kw(Kw::And);
                self.expr(*high);
            }
            Expr::In { expr, not, set } => {
                self.expr(*expr);
                self.not(*not);
                self.kw(Kw::In);
                // `IN (x)` parses as a parenthesized expression; as an IN list of one constant it masks like any
                // other constant list.
                match &ast[*set] {
                    Expr::Parenthesized(v) if self.mask => self.paren_list(v),
                    _ => self.expr(*set),
                }
            }
            Expr::Like {
                expr,
                not,
                op,
                pattern,
                escape,
            } => {
                self.expr(*expr);
                self.not(*not);
                self.kw(*op);
                if *op == Kw::Similar {
                    self.kw(Kw::To);
                }
                self.expr(*pattern);
                if let Some(e) = escape {
                    self.kw(if *op == Kw::LikeRegex {
                        Kw::Flag
                    } else {
                        Kw::Escape
                    });
                    self.expr(*e);
                }
            }
            Expr::Has { expr, not, path } => {
                self.expr(*expr);
                self.not(*not);
                self.kw(Kw::Has);
                self.document_path(path);
            }
            Expr::LabelTest { expr, labels } => {
                self.expr(*expr);
                self.g(":");
                self.tight = true;
                self.label_expr(*labels, 0);
            }
            Expr::Navigate { base, path, ty } => {
                self.expr(*base);
                self.kw(Kw::Navigate);
                self.document_path(path);
                if let Some(t) = ty {
                    self.kw(Kw::As);
                    self.ty(*t);
                }
            }
            Expr::Parenthesized(v) => {
                if v.len() > 1 {
                    self.paren_list(v);
                } else {
                    self.w("(");
                    self.exprs(v);
                    self.w(")");
                }
            }
            Expr::Subquery(q) => {
                self.w("(");
                self.query(*q);
                self.w(")");
            }
            Expr::List { keyword, items } => {
                if *keyword {
                    self.kw(Kw::List);
                }
                self.w("[");
                self.list(items);
                self.w("]");
            }
            Expr::Array(v) => {
                self.kw(Kw::Array);
                self.g("[");
                self.list(v);
                self.w("]");
            }
            Expr::ArrayQuery(q) => {
                self.kw(Kw::Array);
                self.g("(");
                self.query(*q);
                self.w(")");
            }
            Expr::Path(v) => {
                self.kw(Kw::Path);
                self.g("[");
                self.exprs(v);
                self.w("]");
            }
            Expr::Record { keyword, fields } => {
                if *keyword {
                    self.kw(Kw::Record);
                }
                self.field_map(fields);
            }
            Expr::Row(v) => {
                self.kw(Kw::Row);
                self.g("(");
                self.list(v);
                self.w(")");
            }
            Expr::Case {
                operand,
                whens,
                else_,
            } => {
                self.kw(Kw::Case);
                if let Some(o) = operand {
                    self.expr(*o);
                }
                for (w, t) in whens {
                    self.kw(Kw::When);
                    self.expr(*w);
                    self.kw(Kw::Then);
                    self.expr(*t);
                }
                if let Some(e) = else_ {
                    self.kw(Kw::Else);
                    self.expr(*e);
                }
                self.kw(Kw::End);
            }
            Expr::Cast { expr, ty } => {
                self.kw(Kw::Cast);
                self.g("(");
                self.expr(*expr);
                self.kw(Kw::As);
                self.ty(*ty);
                self.w(")");
            }
            Expr::Extract { field, from } => {
                self.kw(Kw::Extract);
                self.g("(");
                self.kw(*field);
                self.kw(Kw::From);
                self.expr(*from);
                self.w(")");
            }
            Expr::Substring { expr, from, for_ } => {
                self.kw(Kw::Substring);
                self.g("(");
                self.expr(*expr);
                self.kw(Kw::From);
                self.expr(*from);
                if let Some(f) = for_ {
                    self.kw(Kw::For);
                    self.expr(*f);
                }
                self.w(")");
            }
            Expr::Trim { side, chars, from } => {
                self.kw(Kw::Trim);
                self.g("(");
                self.opt_kw(*side);
                if let Some(c) = chars {
                    self.expr(*c);
                }
                if side.is_some() || chars.is_some() {
                    self.kw(Kw::From);
                }
                self.expr(*from);
                self.w(")");
            }
            Expr::Overlay {
                expr,
                placing,
                from,
                for_,
            } => {
                self.kw(Kw::Overlay);
                self.g("(");
                self.expr(*expr);
                self.kw(Kw::Placing);
                self.expr(*placing);
                self.kw(Kw::From);
                self.expr(*from);
                if let Some(f) = for_ {
                    self.kw(Kw::For);
                    self.expr(*f);
                }
                self.w(")");
            }
            Expr::CurrentDatetime(k) => self.kw(*k),
            Expr::Typed { ty, value } => {
                self.kw(*ty);
                if let Some(v) = value {
                    self.literal(v);
                }
            }
            Expr::Interval { value, qualifier } => {
                self.kw(Kw::Interval);
                self.literal(value);
                self.interval_qualifier(qualifier);
            }
            Expr::Exists(b) => {
                self.kw(Kw::Exists);
                match b {
                    ExistsBody::Query(q) => {
                        self.w("(");
                        self.query(*q);
                        self.w(")");
                    }
                    ExistsBody::Matches(v) => {
                        self.w("(");
                        for m in v {
                            self.match_statement(m);
                        }
                        self.w(")");
                    }
                    ExistsBody::Pattern(g) => {
                        self.w("{");
                        self.graph_pattern(*g);
                        self.w("}");
                    }
                    ExistsBody::Gql(b) => {
                        self.w("{");
                        self.procedure_body(b);
                        self.w("}");
                    }
                }
            }
            Expr::ValueBlock(b) => {
                self.kw(Kw::Value);
                self.w("{");
                self.procedure_body(b);
                self.w("}");
            }
            Expr::Default => self.kw(Kw::Default),
            Expr::Json(j) => self.json_function(*j),
        }
    }

    fn interval_qualifier(&mut self, q: &IntervalQualifier) {
        self.kw(q.start);
        if let Some(p) = q.start_precision {
            self.g("(");
            self.number(p);
            self.w(")");
        }
        if let Some(e) = q.end {
            self.kw(Kw::To);
            self.kw(e);
            if let Some(p) = q.end_precision {
                self.g("(");
                self.number(p);
                self.w(")");
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Types

    fn ty(&mut self, id: Id<Type>) {
        let ast = self.ast;
        let t = &ast[id];
        match &t.base {
            BaseType::Named {
                words,
                args,
                time_zone,
            } => {
                self.kws(words);
                if !args.is_empty() {
                    self.g("(");
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            self.w(",");
                        }
                        self.number(*a);
                    }
                    self.w(")");
                }
                if let Some(tz) = time_zone {
                    self.kw(if *tz { Kw::With } else { Kw::Without });
                    self.kws(&[Kw::Time, Kw::Zone]);
                }
            }
            BaseType::Interval(q) => {
                self.kw(Kw::Interval);
                if let Some(q) = q {
                    self.interval_qualifier(q);
                }
            }
            BaseType::Duration(a, b) => {
                self.kw(Kw::Duration);
                self.g("(");
                self.kws(&[*a, Kw::To, *b]);
                self.w(")");
            }
            BaseType::Row(fields) => {
                self.kw(Kw::Row);
                self.g("(");
                self.comma(fields, |p, (n, t)| {
                    p.ident(n);
                    p.ty(*t);
                });
                self.w(")");
            }
            BaseType::List(t) => {
                self.kw(Kw::List);
                self.g("<");
                self.tight = true;
                self.ty(*t);
                self.g(">");
            }
        }
        for s in &t.suffixes {
            match s {
                Some(bound) => {
                    self.kw(Kw::Array);
                    if let Some(n) = bound {
                        self.g("[");
                        self.number(*n);
                        self.w("]");
                    }
                }
                None => self.kw(Kw::Multiset),
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // SQL/JSON

    fn json_context(&mut self, c: &JsonContext) {
        self.expr(c.expr);
        self.format_json(c.format_json);
    }

    fn format_json(&mut self, f: bool) {
        if f {
            self.kws(&[Kw::Format, Kw::Json]);
        }
    }

    fn passing(&mut self, v: &[(Id<Expr>, Ident)]) {
        if !v.is_empty() {
            self.kw(Kw::Passing);
            self.comma(v, |p, (e, n)| {
                p.expr(*e);
                p.kw(Kw::As);
                p.ident(n);
            });
        }
    }

    fn behavior(&mut self, b: &JsonBehavior) {
        match b.default {
            Some(e) => {
                self.kw(Kw::Default);
                self.expr(e);
            }
            None => {
                self.kw(b.kind);
                self.opt_kw(b.empty);
            }
        }
        self.kws(&[Kw::On, b.on]);
    }

    fn output_type(&mut self, o: &Option<JsonOutputType>) {
        if let Some(o) = o {
            self.kw(Kw::Returning);
            self.kws(&o.words);
            if let Some(l) = o.length {
                self.g("(");
                self.number(l);
                self.w(")");
            }
            self.format_json(o.format_json);
        }
    }

    fn wrapper(&mut self, w: &Option<JsonWrapper>) {
        if let Some(w) = w {
            if w.with {
                self.kw(Kw::With);
                self.opt_kw(w.condition);
            } else {
                self.kw(Kw::Without);
            }
            self.kws(&[Kw::Array, Kw::Wrapper]);
        }
    }

    fn quotes(&mut self, q: &Option<JsonQuotes>) {
        if let Some(q) = q {
            self.kw(if q.keep { Kw::Keep } else { Kw::Omit });
            self.kw(Kw::Quotes);
            if q.on_scalar_string {
                self.kws(&[Kw::On, Kw::Scalar, Kw::String]);
            }
        }
    }

    fn options(&mut self, o: &JsonOptions) {
        if let Some(n) = o.null_on_null {
            self.kw(if n { Kw::Null } else { Kw::Absent });
            self.kws(&[Kw::On, Kw::Null]);
        }
        self.unique_keys(o.unique_keys);
        self.output_type(&o.returning);
    }

    fn key_value(&mut self, kv: &JsonKeyValue) {
        if kv.key_keyword {
            self.kw(Kw::Key);
        }
        self.expr(kv.key);
        if kv.value_keyword {
            self.kw(Kw::Value);
        } else {
            self.w(":");
        }
        self.expr(kv.value);
        self.format_json(kv.format_json);
    }

    fn json_function(&mut self, id: Id<JsonFunction>) {
        let ast = self.ast;
        match &ast[id] {
            JsonFunction::Value {
                context,
                path,
                passing,
                returning,
                behaviors,
            } => {
                self.kw(Kw::JsonValue);
                self.g("(");
                self.json_context(context);
                self.w(",");
                self.expr(*path);
                self.passing(passing);
                if let Some(t) = returning {
                    self.kw(Kw::Returning);
                    self.ty(*t);
                }
                for b in behaviors {
                    self.behavior(b);
                }
            }
            JsonFunction::Query {
                context,
                path,
                passing,
                returning,
                wrapper,
                quotes,
                behaviors,
            } => {
                self.kw(Kw::JsonQuery);
                self.g("(");
                self.json_context(context);
                self.w(",");
                self.expr(*path);
                self.passing(passing);
                self.output_type(returning);
                self.wrapper(wrapper);
                self.quotes(quotes);
                for b in behaviors {
                    self.behavior(b);
                }
            }
            JsonFunction::Exists {
                context,
                path,
                passing,
                behavior,
            } => {
                self.kw(Kw::JsonExists);
                self.g("(");
                self.json_context(context);
                self.w(",");
                self.expr(*path);
                self.passing(passing);
                if let Some(b) = behavior {
                    self.behavior(b);
                }
            }
            JsonFunction::Object { members, options } => {
                self.kw(Kw::JsonObject);
                self.g("(");
                self.comma(members, |p, kv| p.key_value(kv));
                self.options(options);
            }
            JsonFunction::Array { elements, options } => {
                self.kw(Kw::JsonArray);
                self.g("(");
                self.comma(elements, |p, (e, f)| {
                    p.expr(*e);
                    p.format_json(*f);
                });
                self.options(options);
            }
            JsonFunction::ArrayQuery { query, returning } => {
                self.kw(Kw::JsonArray);
                self.g("(");
                self.query(*query);
                self.output_type(returning);
            }
            JsonFunction::ObjectAgg { member, options } => {
                self.kw(Kw::JsonObjectagg);
                self.g("(");
                self.key_value(member);
                self.options(options);
            }
            JsonFunction::ArrayAgg {
                expr,
                format_json,
                order_by,
                options,
            } => {
                self.kw(Kw::JsonArrayagg);
                self.g("(");
                self.expr(*expr);
                self.format_json(*format_json);
                if !order_by.is_empty() {
                    self.order_by(order_by);
                }
                self.options(options);
            }
            JsonFunction::Serialize {
                expr,
                format_json,
                returning,
            } => {
                self.kw(Kw::JsonSerialize);
                self.g("(");
                self.expr(*expr);
                self.format_json(*format_json);
                self.output_type(returning);
            }
            JsonFunction::Scalar(e) => {
                self.kw(Kw::JsonScalar);
                self.g("(");
                self.expr(*e);
            }
            JsonFunction::Parse {
                expr,
                format_json,
                unique_keys,
            } => {
                self.kw(Kw::Json);
                self.g("(");
                self.expr(*expr);
                self.format_json(*format_json);
                self.unique_keys(*unique_keys);
            }
        }
        self.w(")");
    }

    fn json_table_path(&mut self, p: &JsonTablePath) {
        match p {
            JsonTablePath::String(l) => self.literal(l),
            JsonTablePath::Param(p) => self.param(p),
        }
    }

    fn json_table(&mut self, id: Id<JsonTable>) {
        let ast = self.ast;
        let t = &ast[id];
        self.kw(Kw::JsonTable);
        self.g("(");
        self.json_context(&t.context);
        self.w(",");
        self.json_table_path(&t.path);
        if let Some(n) = &t.path_name {
            self.kw(Kw::As);
            self.ident(n);
        }
        self.passing(&t.passing);
        self.json_table_columns(&t.columns);
        if let Some(k) = t.on_error {
            self.kws(&[k, Kw::On, Kw::Error]);
        }
        self.w(")");
    }

    fn json_table_columns(&mut self, v: &[JsonTableColumn]) {
        self.kw(Kw::Columns);
        self.w("(");
        self.comma(v, |p, c| match c {
            JsonTableColumn::Ordinality(n) => {
                p.ident(n);
                p.kws(&[Kw::For, Kw::Ordinality]);
            }
            JsonTableColumn::Regular {
                name,
                ty,
                format_json,
                exists,
                path,
                wrapper,
                quotes,
                behaviors,
            } => {
                p.ident(name);
                p.ty(*ty);
                p.format_json(*format_json);
                if *exists {
                    p.kw(Kw::Exists);
                }
                if let Some(path) = path {
                    p.kw(Kw::Path);
                    p.json_table_path(path);
                }
                p.wrapper(wrapper);
                p.quotes(quotes);
                for b in behaviors {
                    p.behavior(b);
                }
            }
            JsonTableColumn::Nested {
                path,
                name,
                columns,
            } => {
                p.kws(&[Kw::Nested, Kw::Path]);
                p.json_table_path(path);
                if let Some(n) = name {
                    p.kw(Kw::As);
                    p.ident(n);
                }
                p.json_table_columns(columns);
            }
        });
        self.w(")");
    }
}
