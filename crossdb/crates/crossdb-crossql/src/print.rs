//! Canonical CrossQL text from the AST.
//!
//! [`statement`] prints a parsed statement back as CrossQL: keywords in capitals, one space between tokens, names and
//! literals as written. The text parses to the same tree (`tests/print.rs` checks this for every corpus query). Optional
//! words the AST does not keep are printed in one canonical form (`INNER JOIN` as `JOIN`, `RENAME a b` as `RENAME a AS
//! b`, an alias with `AS`).
//!
//! With `mask` set the printer writes the statement's fingerprint text (user decision 7): literals and parameters
//! become `?`, a list of only literals and parameters becomes `?...`, unquoted names are case-folded (default case
//! folding, The Unicode Standard section 3.13, as names compare, DB 24) apart from the JSON keys of `NAVIGATE` and `HAS` paths, which match exactly
//! and keep their case (user decision 16).

use crossdb_unicode::case::{FoldOptions, fold};

use crate::ast::*;
use crate::keywords::Kw;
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
        Clause::NodeTable(t) => p.node_table(t),
        Clause::EdgeTable(t) => p.edge_table(t),
        Clause::IndexKey(k) => p.index_key(k),
        Clause::DocumentPath(d) => p.document_path(d),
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
    NodeTable(&'a NodeTable),
    EdgeTable(&'a EdgeTable),
    /// An index key part: a column or a path in one, and its direction.
    IndexKey(&'a IndexKeyPart),
    /// A document path, as `NAVIGATE` and `HAS` print it: an index's path part (JAM-1057 decision 250).
    DocumentPath(&'a DocumentPath),
}

struct Printer<'a> {
    src: &'a str,
    ast: &'a Ast,
    mask: bool,
    out: String,
    /// The next token touches the one before it.
    tight: bool,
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

    fn literal(&mut self, l: &Literal) {
        if self.mask {
            self.w("?");
            return;
        }
        let t = self.text(l.span);
        self.w(t);
    }

    fn param(&mut self, p: &Param) {
        if self.mask {
            self.w("?");
            return;
        }
        match p {
            Param::Named(name) => {
                let t = format!("${name}");
                self.w(&t);
            }
            Param::Positional => self.w("?"),
        }
    }

    fn number(&mut self, s: Span) {
        let t = self.text(s);
        self.w(t);
    }

    // -----------------------------------------------------------------------------------------------------------
    // Statements

    fn statement(&mut self, id: Id<Statement>) {
        let ast = self.ast;
        match &ast[id] {
            Statement::Query(q) => self.query(*q),
            Statement::AddNode { node, pipes } => {
                self.kws(&[Kw::Add, Kw::Node]);
                self.add_node_rest(node);
                self.pipes(pipes);
            }
            Statement::Truncate(n) => {
                self.kws(&[Kw::Truncate, Kw::Table]);
                self.name(n);
            }
            Statement::CreateTable(t) => self.create_table(*t),
            Statement::CreateIndex(i) => {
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
            Statement::CreatePropertyGraph(g) => {
                self.kws(&[Kw::Create, Kw::Property, Kw::Graph]);
                self.if_not_exists(g.if_not_exists);
                self.name(&g.name);
                self.kws(&[Kw::Node, Kw::Tables]);
                self.node_tables(&g.nodes);
                if !g.edges.is_empty() {
                    self.kws(&[Kw::Edge, Kw::Tables]);
                    self.edge_tables(&g.edges);
                }
            }
            Statement::CreateSchema {
                if_not_exists,
                name,
            } => {
                self.kws(&[Kw::Create, Kw::Schema]);
                self.if_not_exists(*if_not_exists);
                self.name(name);
            }
            Statement::CreateJsonSchema {
                if_not_exists,
                text,
            } => {
                self.kws(&[Kw::Create, Kw::Json, Kw::Schema]);
                self.if_not_exists(*if_not_exists);
                self.literal(text);
            }
            Statement::AlterTable { name, actions } => {
                self.kws(&[Kw::Alter, Kw::Table]);
                self.name(name);
                self.comma(actions, |p, a| p.alter_table_action(a));
            }
            Statement::AlterPropertyGraph { name, action } => {
                self.kws(&[Kw::Alter, Kw::Property, Kw::Graph]);
                self.name(name);
                self.alter_graph_action(action);
            }
            Statement::Drop(d) => self.drop(d),
            Statement::StartTransaction(modes) => {
                self.kws(&[Kw::Start, Kw::Transaction]);
                self.transaction_modes(modes);
            }
            Statement::Commit { chain } => {
                self.kw(Kw::Commit);
                self.chain(*chain);
            }
            Statement::Rollback {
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
            Statement::Savepoint(s) => {
                self.kw(Kw::Savepoint);
                self.ident(s);
            }
            Statement::Release(s) => {
                self.kws(&[Kw::Release, Kw::Savepoint]);
                self.ident(s);
            }
            Statement::SetSessionCharacteristics(m) => {
                self.kws(&[
                    Kw::Set,
                    Kw::Session,
                    Kw::Characteristics,
                    Kw::As,
                    Kw::Transaction,
                ]);
                self.transaction_modes(m);
            }
            Statement::SetSessionScanPolicy { forbid } => {
                self.kws(&[Kw::Set, Kw::Session, Kw::Scan, Kw::Policy]);
                self.kw(if *forbid { Kw::Forbid } else { Kw::Allow });
            }
            Statement::SetTransaction(m) => {
                self.kws(&[Kw::Set, Kw::Transaction]);
                self.transaction_modes(m);
            }
            Statement::Explain { analyze, body, .. } => {
                self.kw(Kw::Explain);
                if *analyze {
                    self.kw(Kw::Analyze);
                }
                self.statement(*body);
            }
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

    fn change_step(&mut self, c: &ChangeStep) {
        match c {
            ChangeStep::Insert { table, columns } => {
                self.kws(&[Kw::Insert, Kw::Into]);
                self.name(table);
                if !columns.is_empty() {
                    self.paren_idents(columns);
                }
            }
            ChangeStep::Update(set) => {
                self.kws(&[Kw::Update, Kw::Set]);
                self.set_clauses(set);
            }
            ChangeStep::Delete => self.kw(Kw::Delete),
            ChangeStep::Merge {
                target,
                alias,
                on,
                whens,
            } => {
                self.kws(&[Kw::Merge, Kw::Into]);
                self.name(target);
                self.alias(alias);
                self.kw(Kw::On);
                self.expr(*on);
                for w in whens {
                    self.merge_when(w);
                }
            }
            ChangeStep::Upsert { table, key } => {
                self.kws(&[Kw::Upsert, Kw::Into]);
                self.name(table);
                if let Some(k) = key {
                    self.kws(&[Kw::On, Kw::Key]);
                    self.paren_idents(k);
                }
            }
        }
    }

    fn merge_when(&mut self, w: &MergeWhen) {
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

    // -----------------------------------------------------------------------------------------------------------
    // Queries

    fn query(&mut self, id: Id<Query>) {
        let ast = self.ast;
        let q = &ast[id];
        if !q.with.is_empty() {
            self.kw(Kw::With);
            self.common_tables(&q.with);
        }
        match &q.source {
            QuerySource::From(t) => {
                self.kw(Kw::From);
                self.table_ref(*t);
            }
            QuerySource::Values(rows) => {
                self.kw(Kw::Values);
                self.values_rows(rows);
            }
            QuerySource::Match(m) => self.match_step(m),
        }
        self.pipes(&q.pipes);
    }

    /// `VALUES` rows. When masking, rows of only constants with no names become one `(?...)`, so a statement's
    /// fingerprint does not depend on how many rows it inserts.
    fn values_rows(&mut self, rows: &[ValuesRow]) {
        let constant = |p: &Self, r: &ValuesRow| {
            r.items
                .iter()
                .all(|(e, n)| n.is_none() && p.is_constant(*e))
        };
        if self.mask && rows.iter().all(|r| constant(self, r)) {
            self.w("(?...)");
            return;
        }
        self.comma(rows, |p, r| {
            p.w("(");
            p.comma(&r.items, |p, (e, n)| {
                p.expr(*e);
                if let Some(n) = n {
                    p.kw(Kw::As);
                    p.ident(n);
                }
            });
            p.w(")");
        });
    }

    fn table_ref(&mut self, id: Id<TableRef>) {
        let ast = self.ast;
        match &ast[id] {
            TableRef::Named { name, alias } => {
                self.name(name);
                self.alias(alias);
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
            TableRef::GraphTable { table, alias } => {
                let g = &ast[*table];
                self.kw(Kw::GraphTable);
                self.g("(");
                self.name(&g.graph);
                self.match_step(&g.start);
                self.pipes(&g.pipes);
                self.kw(Kw::Columns);
                self.w("(");
                self.expr_as_list(&g.columns);
                self.w(")");
                self.w(")");
                self.alias(alias);
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------
    // Graphs

    fn node_filter(&mut self, f: &NodeFilter) {
        if let Some(l) = f.labels {
            self.kw(Kw::Is);
            self.label_expr(l);
        }
        self.where_(f.where_);
    }

    fn match_step(&mut self, m: &MatchStep) {
        self.kw(Kw::Match);
        if let Some(g) = &m.graph {
            self.kw(Kw::On);
            self.name(g);
        }
        self.kw(Kw::Node);
        self.ident(&m.node);
        self.node_filter(&m.filter);
    }

    fn direction_word(&mut self, d: Direction) {
        self.kw(match d {
            Direction::Out => Kw::Out,
            Direction::In => Kw::In,
            Direction::Either => Kw::Either,
        });
    }

    fn hop(&mut self, h: &Hop) {
        self.direction_word(h.direction);
        self.label_expr(h.labels);
        if let Some(e) = &h.edge {
            self.kw(Kw::As);
            self.ident(e);
        }
        self.where_(h.edge_where);
        self.kw(Kw::To);
        self.ident(&h.to);
        self.node_filter(&h.to_filter);
    }

    fn count(&mut self, c: &Count) {
        match c {
            Count::Number(s) => {
                if self.mask {
                    self.w("?");
                } else {
                    self.number(*s);
                }
            }
            Count::Param(_, p) => self.param(p),
        }
    }

    fn reach_step(&mut self, r: &ReachStep) {
        self.kw(Kw::Reach);
        match &r.selection {
            None => {}
            Some(PathSelection::AllPaths) => self.kws(&[Kw::All, Kw::Paths]),
            Some(PathSelection::AllShortestPaths) => self.kws(&[Kw::All, Kw::Shortest, Kw::Paths]),
            Some(PathSelection::AnyPath) => self.kws(&[Kw::Any, Kw::Path]),
            Some(PathSelection::ShortestPath) => self.kws(&[Kw::Shortest, Kw::Path]),
            Some(PathSelection::AnyPaths(n)) => {
                self.kw(Kw::Any);
                self.count(n);
                self.kw(Kw::Paths);
            }
            Some(PathSelection::ShortestPaths(n)) => {
                self.kw(Kw::Shortest);
                self.count(n);
                self.kw(Kw::Paths);
            }
        }
        match r.repetition {
            None => {}
            Some(PathRepetition::NoRepeatedNodes) => self.kws(&[Kw::No, Kw::Repeated, Kw::Nodes]),
            Some(PathRepetition::NoRepeatedEdges) => self.kws(&[Kw::No, Kw::Repeated, Kw::Edges]),
            Some(PathRepetition::RepeatsAllowed) => self.kws(&[Kw::Repeats, Kw::Allowed]),
        }
        match &r.unit {
            RepeatUnit::Edge { direction, labels } => {
                self.direction_word(*direction);
                self.label_expr(*labels);
            }
            RepeatUnit::Hops(hops) => {
                self.w("(");
                for (i, h) in hops.iter().enumerate() {
                    if i > 0 {
                        self.w("|>");
                    }
                    self.kw(Kw::Follow);
                    self.hop(h);
                }
                self.w(")");
            }
        }
        self.count(&r.bounds.min);
        match &r.bounds.max {
            BoundMax::Same => {}
            BoundMax::To(c) => {
                self.kw(Kw::To);
                self.count(c);
            }
            BoundMax::OrMore => self.kws(&[Kw::Or, Kw::More]),
        }
        self.kw(Kw::Times);
        for e in &r.each {
            self.kw(Kw::Each);
            self.kw(if e.edge { Kw::Edge } else { Kw::Node });
            self.ident(&e.var);
            self.kw(Kw::Where);
            self.expr(e.where_);
        }
        self.kw(Kw::To);
        self.ident(&r.to);
        if let Some(l) = r.to_labels {
            self.kw(Kw::Is);
            self.label_expr(l);
        }
        if let Some(p) = &r.path {
            self.kw(Kw::As);
            self.ident(p);
        }
        self.where_(r.where_);
    }

    fn label_expr(&mut self, id: Id<LabelExpr>) {
        let ast = self.ast;
        match &ast[id] {
            LabelExpr::Or(v) => {
                for (i, e) in v.iter().enumerate() {
                    if i > 0 {
                        self.kw(Kw::Or);
                    }
                    self.label_expr(*e);
                }
            }
            LabelExpr::And(v) => {
                for (i, e) in v.iter().enumerate() {
                    if i > 0 {
                        self.kw(Kw::And);
                    }
                    self.label_expr(*e);
                }
            }
            LabelExpr::Not(e) => {
                self.kw(Kw::Not);
                self.label_expr(*e);
            }
            LabelExpr::Name(n) => self.ident(n),
            LabelExpr::Any => self.kws(&[Kw::Any, Kw::Label]),
            LabelExpr::Parenthesized(e) => {
                self.w("(");
                self.label_expr(*e);
                self.w(")");
            }
        }
    }

    fn assignments(&mut self, v: &[(Ident, Id<Expr>)]) {
        self.comma(v, |p, (n, e)| {
            p.ident(n);
            p.w("=");
            p.expr(*e);
        });
    }

    fn write_properties(&mut self, v: &Option<Vec<(Ident, Id<Expr>)>>) {
        if let Some(v) = v {
            self.kw(Kw::With);
            self.w("(");
            self.assignments(v);
            self.w(")");
        }
    }

    fn in_table(&mut self, t: &Option<Name>) {
        if let Some(t) = t {
            self.kws(&[Kw::In, Kw::Table]);
            self.name(t);
        }
    }

    fn add_node_rest(&mut self, a: &AddNode) {
        if let Some(g) = &a.graph {
            self.kw(Kw::On);
            self.name(g);
        }
        self.ident(&a.var);
        self.kw(Kw::Is);
        self.ident(&a.label);
        self.in_table(&a.table);
        self.write_properties(&a.properties);
    }

    fn graph_write(&mut self, w: &GraphWrite) {
        match w {
            GraphWrite::AddNode(a) => {
                self.kws(&[Kw::Add, Kw::Node]);
                self.add_node_rest(a);
            }
            GraphWrite::Connect {
                from,
                to,
                label,
                table,
                properties,
                alias,
            } => {
                self.kw(Kw::Connect);
                self.ident(from);
                self.kw(Kw::To);
                self.ident(to);
                self.kw(Kw::By);
                self.ident(label);
                self.in_table(table);
                self.write_properties(properties);
                if let Some(a) = alias {
                    self.kw(Kw::As);
                    self.ident(a);
                }
            }
            GraphWrite::Change { var, set } => {
                self.kw(Kw::Change);
                self.ident(var);
                self.kw(Kw::Set);
                self.assignments(set);
            }
            GraphWrite::Disconnect(v) => {
                self.kw(Kw::Disconnect);
                self.ident(v);
            }
            GraphWrite::RemoveNode(v) => {
                self.kws(&[Kw::Remove, Kw::Node]);
                self.ident(v);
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
                self.name(name);
                self.opt_kw(*behavior);
            }
            Drop::Schema { if_exists, name } => {
                self.kw(Kw::Schema);
                self.if_exists(*if_exists);
                self.name(name);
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
            AlterGraphAction::AddNodeTables(v) => {
                self.kws(&[Kw::Add, Kw::Node, Kw::Tables]);
                self.node_tables(v);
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
                self.kw(if *edges { Kw::Edge } else { Kw::Node });
                self.kw(Kw::Tables);
                self.w("(");
                self.comma(tables, |p, n| p.name(n));
                self.w(")");
                self.opt_kw(*behavior);
            }
        }
    }

    fn node_tables(&mut self, v: &[NodeTable]) {
        self.w("(");
        self.comma(v, |p, t| p.node_table(t));
        self.w(")");
    }

    fn node_table(&mut self, t: &NodeTable) {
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
        });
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
            GroupingElement::Item(i) => self.aggregate_item(i),
            GroupingElement::Empty => self.w("()"),
        }
    }

    fn window_spec(&mut self, w: &WindowSpec) {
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

    /// `IndexKeyPart`: the column, its `NAVIGATE path AS type` and its direction.
    fn index_key(&mut self, k: &IndexKeyPart) {
        self.ident(&k.column);
        if let Some(p) = &k.path {
            self.kw(Kw::Navigate);
            self.document_path(&p.path);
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

    fn aggregate_item(&mut self, i: &AggregateItem) {
        self.expr(i.expr);
        if let Some(a) = &i.alias {
            self.kw(Kw::As);
            self.ident(a);
        }
        self.direction(i.ascending);
        self.nulls(i.nulls_first);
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
                self.comma(items, |p, i| p.aggregate_item(i));
                if !group_by.is_empty() {
                    self.kw(Kw::Group);
                    if *and_order {
                        self.kws(&[Kw::And, Kw::Order]);
                    }
                    self.kw(Kw::By);
                    self.comma(group_by, |p, e| p.grouping_element(e));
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
                if let Some(q) = s.quantifier {
                    self.w(quantifier(q));
                }
                if let Some(cols) = &s.by_name {
                    self.kws(&[Kw::By, Kw::Name]);
                    if !cols.is_empty() {
                        self.kw(Kw::On);
                        self.paren_idents(cols);
                    }
                }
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
            PipeStep::Match { optional, step } => {
                if *optional {
                    self.kw(Kw::Optional);
                }
                self.match_step(step);
            }
            PipeStep::Follow { optional, hop } => {
                if *optional {
                    self.kw(Kw::Optional);
                }
                self.kw(Kw::Follow);
                self.hop(hop);
            }
            PipeStep::Reach { optional, step } => {
                if *optional {
                    self.kw(Kw::Optional);
                }
                self.reach_step(step);
            }
            PipeStep::Use(g) => {
                self.kw(Kw::Use);
                self.name(g);
            }
            PipeStep::GraphWrite(w) => self.graph_write(w),
            PipeStep::Change(c) => self.change_step(c),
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

    fn field_map(&mut self, v: &[(Ident, Id<Expr>)]) {
        self.w("{");
        self.comma(v, |p, (k, e)| {
            p.ident(k);
            p.g(":");
            p.expr(*e);
        });
        self.w("}");
    }

    // -----------------------------------------------------------------------------------------------------------
    // Expressions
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
        if let Some(s) = &c.over {
            self.kw(Kw::Over);
            self.w("(");
            self.window_spec(s);
            self.w(")");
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
            IsTest::Labeled(l) => self.label_expr(*l),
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
            Expr::List(items) => {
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
            Expr::Record(fields) => self.field_map(fields),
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
            Expr::Cast {
                expr,
                ty,
                colons: false,
            } => {
                self.kw(Kw::Cast);
                self.g("(");
                self.expr(*expr);
                self.kw(Kw::As);
                self.ty(*ty);
                self.w(")");
            }
            Expr::Cast { expr, ty, .. } => {
                self.expr(*expr);
                self.g("::");
                self.tight = true;
                self.ty(*ty);
            }
            Expr::Document(e) => {
                self.kw(Kw::Document);
                self.g("(");
                self.expr(*e);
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
            Expr::Exists(q) => {
                self.kw(Kw::Exists);
                self.w("(");
                self.query(*q);
                self.w(")");
            }
            Expr::Default => self.kw(Kw::Default),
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
            BaseType::Row(fields) => {
                self.kw(Kw::Row);
                self.g("(");
                self.comma(fields, |p, (n, t)| {
                    p.ident(n);
                    p.ty(*t);
                });
                self.w(")");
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
}
