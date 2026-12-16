//! Data change and schema definition (grammar: "Data change", "Schema definition").

use super::{Exp, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

impl Parser<'_> {
    // -----------------------------------------------------------------------------------------------------------
    // Data change

    /// `ChangeStep`, at its first word.
    pub(crate) fn change_step(&mut self) -> R<ChangeStep> {
        match self.peek() {
            Tok::Kw(Kw::Insert) => {
                self.bump();
                self.expect_kw(Kw::Into)?;
                let table = self.name()?;
                let columns = if self.at_p(P::LParen) {
                    self.paren_ident_list()?
                } else {
                    Vec::new()
                };
                Ok(ChangeStep::Insert { table, columns })
            }
            Tok::Kw(Kw::Update) => {
                self.bump();
                self.expect_kw(Kw::Set)?;
                Ok(ChangeStep::Update(self.set_clauses()?))
            }
            Tok::Kw(Kw::Delete) => {
                self.bump();
                Ok(ChangeStep::Delete)
            }
            Tok::Kw(Kw::Merge) => {
                self.bump();
                self.expect_kw(Kw::Into)?;
                let target = self.name()?;
                let alias = if self.at_kw(Kw::On) {
                    None
                } else {
                    self.alias()?
                };
                self.expect_kw(Kw::On)?;
                let on = self.expr()?;
                let mut whens = vec![self.merge_when()?];
                while self.at_kw(Kw::When) {
                    whens.push(self.merge_when()?);
                }
                Ok(ChangeStep::Merge {
                    target,
                    alias,
                    on,
                    whens,
                })
            }
            _ => {
                self.expect_kw(Kw::Upsert)?;
                self.expect_kw(Kw::Into)?;
                let table = self.name()?;
                let key = if self.eat_kw(Kw::On) {
                    self.expect_kw(Kw::Key)?;
                    Some(self.paren_ident_list()?)
                } else {
                    None
                };
                Ok(ChangeStep::Upsert { table, key })
            }
        }
    }

    /// `SetClause (',' SetClause)*`.
    fn set_clauses(&mut self) -> R<Vec<SetClause>> {
        let mut v = Vec::new();
        loop {
            if self.eat_p(P::LParen) {
                let targets = self.ident_list()?;
                self.expect_p(P::RParen)?;
                self.expect_p(P::Eq)?;
                v.push(SetClause::Row {
                    targets,
                    value: self.expr()?,
                });
            } else {
                let mut target = vec![self.ident()?];
                while self.eat_p(P::Dot) {
                    target.push(self.ident()?);
                }
                self.expect_p(P::Eq)?;
                v.push(SetClause::Path {
                    target,
                    value: self.expr()?,
                });
            }
            if !self.eat_p(P::Comma) {
                return Ok(v);
            }
        }
    }

    fn merge_when(&mut self) -> R<MergeWhen> {
        self.expect_kw(Kw::When)?;
        let matched = !self.eat_kw(Kw::Not);
        self.expect_kw(Kw::Matched)?;
        let and = if self.eat_kw(Kw::And) {
            Some(self.expr()?)
        } else {
            None
        };
        self.expect_kw(Kw::Then)?;
        let action = match self.expect_one_of(&[Kw::Update, Kw::Delete, Kw::Insert])? {
            Kw::Update => {
                self.expect_kw(Kw::Set)?;
                MergeAction::Update(self.set_clauses()?)
            }
            Kw::Delete => MergeAction::Delete,
            _ => {
                let columns = if self.at_p(P::LParen) {
                    self.paren_ident_list()?
                } else {
                    Vec::new()
                };
                let values = if self.eat_kw(Kw::Default) {
                    self.expect_kw(Kw::Values)?;
                    None
                } else {
                    self.expect_kw(Kw::Values)?;
                    self.expect_p(P::LParen)?;
                    let v = self.expr_list()?;
                    self.expect_p(P::RParen)?;
                    Some(v)
                };
                MergeAction::Insert { columns, values }
            }
        };
        Ok(MergeWhen {
            matched,
            and,
            action,
        })
    }

    // -----------------------------------------------------------------------------------------------------------
    // CREATE

    fn if_exists(&mut self) -> R<bool> {
        if self.eat_kw(Kw::If) {
            self.expect_kw(Kw::Exists)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn if_not_exists_opt(&mut self) -> R<bool> {
        if self.eat_kw(Kw::If) {
            self.expect_kw(Kw::Not)?;
            self.expect_kw(Kw::Exists)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// `CreateStatement`.
    pub(crate) fn create(&mut self) -> R<Statement> {
        let start = self.expect_kw(Kw::Create)?.start;
        match self.peek() {
            Tok::Kw(Kw::Or) => {
                self.bump();
                self.expect_kw(Kw::Replace)?;
                Ok(Statement::CreateTable(
                    self.create_table_body(start, true, false)?,
                ))
            }
            Tok::Kw(Kw::Temporary | Kw::Temp | Kw::Table) => Ok(Statement::CreateTable(
                self.create_table_body(start, false, false)?,
            )),
            Tok::Kw(Kw::Unique) => {
                self.bump();
                self.expect_kw(Kw::Index)?;
                Ok(Statement::CreateIndex(self.index_rest(true)?))
            }
            Tok::Kw(Kw::Index) => {
                self.bump();
                Ok(Statement::CreateIndex(self.index_rest(false)?))
            }
            Tok::Kw(Kw::Inverted) => {
                self.bump();
                self.expect_kw(Kw::Index)?;
                Ok(Statement::CreateIndex(self.inverted_index_rest()?))
            }
            Tok::Kw(Kw::Property) => {
                self.bump();
                self.expect_kw(Kw::Graph)?;
                let if_not_exists = self.if_not_exists_opt()?;
                let name = self.name()?;
                let (nodes, edges) = self.property_graph_tables()?;
                Ok(Statement::CreatePropertyGraph(CreatePropertyGraph {
                    if_not_exists,
                    name,
                    nodes,
                    edges,
                }))
            }
            Tok::Kw(Kw::Schema) => {
                self.bump();
                let if_not_exists = self.if_not_exists_opt()?;
                let name = self.name()?;
                Ok(Statement::CreateSchema {
                    if_not_exists,
                    name,
                })
            }
            Tok::Kw(Kw::Json) => {
                self.bump();
                self.expect_kw(Kw::Schema)?;
                let if_not_exists = self.if_not_exists_opt()?;
                Ok(Statement::CreateJsonSchema {
                    if_not_exists,
                    text: self.character_string()?,
                })
            }
            _ => {
                for k in [
                    Kw::Temporary,
                    Kw::Temp,
                    Kw::Table,
                    Kw::Unique,
                    Kw::Index,
                    Kw::Property,
                    Kw::Or,
                    Kw::Schema,
                    Kw::Json,
                ] {
                    self.note(Exp::Kw(k));
                }
                Err(self.fail())
            }
        }
    }

    /// The pipe step's `CREATE CreateTableHead ('(' TableElement (',' TableElement)* ')')? OnCommit?`, after
    /// `CREATE`.
    pub(crate) fn create_table_rest(&mut self, start: u32, pipe: bool) -> R<Id<CreateTable>> {
        let or_replace = if self.eat_kw(Kw::Or) {
            self.expect_kw(Kw::Replace)?;
            true
        } else {
            false
        };
        self.create_table_body(start, or_replace, pipe)
    }

    /// `TemporaryWord? 'TABLE' IfNotExists? Name` (no IF NOT EXISTS after OR REPLACE), its elements (optional in
    /// the pipe form), `TableOptions?` and `OnCommit?`.
    fn create_table_body(
        &mut self,
        start: u32,
        or_replace: bool,
        pipe: bool,
    ) -> R<Id<CreateTable>> {
        let temporary = self.eat_one_of(&[Kw::Temporary, Kw::Temp]).is_some();
        self.expect_kw(Kw::Table)?;
        let if_not_exists = if or_replace {
            false
        } else {
            self.if_not_exists_opt()?
        };
        let name = self.name()?;
        let mut elements = Vec::new();
        if !pipe || self.at_p(P::LParen) {
            self.expect_p(P::LParen)?;
            loop {
                elements.push(self.table_element()?);
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
            self.expect_p(P::RParen)?;
        }
        let mut options = Vec::new();
        if self.eat_kw(Kw::With) {
            self.expect_p(P::LParen)?;
            loop {
                let name = self.ident()?;
                self.expect_p(P::Eq)?;
                let value = if self.peek() == Tok::Exact {
                    TableOptionValue::Number(self.exact_number()?)
                } else {
                    TableOptionValue::Name(self.ident()?)
                };
                options.push(TableOption { name, value });
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
            self.expect_p(P::RParen)?;
        }
        let on_commit_preserve = if self.eat_kw(Kw::On) {
            self.expect_kw(Kw::Commit)?;
            let w = self.expect_one_of(&[Kw::Preserve, Kw::Delete])?;
            self.expect_kw(Kw::Rows)?;
            Some(w == Kw::Preserve)
        } else {
            None
        };
        Ok(self.ast.push(
            CreateTable {
                or_replace,
                temporary,
                if_not_exists,
                name,
                elements,
                options,
                on_commit_preserve,
            },
            self.since(start),
        ))
    }

    /// Whether a table constraint starts here (ll2: `UNIQUE (` is a constraint, `UNIQUE` then a type is a column
    /// named unique; likewise `BUSINESS KEY`, `FUNCTIONAL DEPENDENCY` and `MULTIVALUED DEPENDENCY`, whose first
    /// words are non-reserved).
    fn starts_table_constraint(&mut self) -> bool {
        let mut any = false;
        for k in [
            Kw::Constraint,
            Kw::Primary,
            Kw::Foreign,
            Kw::Check,
            Kw::Path,
            Kw::Join,
        ] {
            any |= self.at_kw(k);
        }
        for (first, second) in [
            (Kw::Business, Kw::Key),
            (Kw::Functional, Kw::Dependency),
            (Kw::Multivalued, Kw::Dependency),
        ] {
            any |= self.at_kw(first) && self.nth(1) == Tok::Kw(second);
        }
        any || (self.peek() == Tok::Kw(Kw::Unique) && self.nth(1) == Tok::Punct(P::LParen))
    }

    /// `TableElement ::= ColumnDefinition | TableConstraint`.
    fn table_element(&mut self) -> R<TableElement> {
        if self.starts_table_constraint() {
            return Ok(TableElement::Constraint(self.table_constraint()?));
        }
        Ok(TableElement::Column(self.column_definition()?))
    }

    /// `ColumnDefinition ::= Identifier Type ColumnOption*`.
    fn column_definition(&mut self) -> R<Id<ColumnDefinition>> {
        let start = self.span().start;
        let name = self.ident()?;
        let ty = self.ty()?;
        let mut options = Vec::new();
        while let Some(o) = self.column_option()? {
            options.push(o);
        }
        Ok(self
            .ast
            .push(ColumnDefinition { name, ty, options }, self.since(start)))
    }

    fn column_option(&mut self) -> R<Option<ColumnOption>> {
        if self.eat_kw(Kw::Default) {
            return Ok(Some(ColumnOption::Default(self.default_value()?)));
        }
        if self.eat_kw(Kw::Generated) {
            let always = if self.eat_kw(Kw::Always) {
                true
            } else {
                self.expect_kw(Kw::By)?;
                self.expect_kw(Kw::Default)?;
                false
            };
            self.expect_kw(Kw::As)?;
            let expr = if self.eat_kw(Kw::Identity) {
                None
            } else {
                self.expect_p(P::LParen)?;
                let e = self.expr()?;
                self.expect_p(P::RParen)?;
                Some(e)
            };
            return Ok(Some(ColumnOption::Generated { always, expr }));
        }
        if self.eat_kw(Kw::Collate) {
            return Ok(Some(ColumnOption::Collate(self.name()?)));
        }
        if let Some(k) = self.eat_one_of(&[Kw::Nullable, Kw::Atomic]) {
            self.expect_kw(Kw::Reason)?;
            let kind = if k == Kw::Nullable {
                ReasonKind::Nullable
            } else {
                ReasonKind::Atomic
            };
            return Ok(Some(ColumnOption::Reason {
                kind,
                text: self.character_string()?,
            }));
        }
        let name = if self.eat_kw(Kw::Constraint) {
            Some(self.ident()?)
        } else {
            None
        };
        match self.column_constraint_opt()? {
            Some(constraint) => Ok(Some(ColumnOption::Constraint { name, constraint })),
            None if name.is_some() => Err(self.fail()),
            None => Ok(None),
        }
    }

    fn column_constraint_opt(&mut self) -> R<Option<ColumnConstraint>> {
        Ok(Some(match self.peek() {
            Tok::Kw(Kw::Not) => {
                self.bump();
                self.expect_kw(Kw::Null)?;
                ColumnConstraint::NotNull
            }
            Tok::Kw(Kw::Null) => {
                self.bump();
                ColumnConstraint::Null
            }
            Tok::Kw(Kw::Primary) => {
                self.bump();
                self.expect_kw(Kw::Key)?;
                ColumnConstraint::PrimaryKey
            }
            Tok::Kw(Kw::Unique) => {
                self.bump();
                ColumnConstraint::Unique
            }
            Tok::Kw(Kw::References) => {
                self.bump();
                ColumnConstraint::References(self.references_rest()?)
            }
            Tok::Kw(Kw::Check) => {
                self.bump();
                ColumnConstraint::Check(self.paren_expr()?)
            }
            Tok::Kw(Kw::Json) => {
                self.bump();
                self.expect_kw(Kw::Schema)?;
                ColumnConstraint::JsonSchema(self.character_string()?)
            }
            _ => {
                for k in [
                    Kw::Default,
                    Kw::Generated,
                    Kw::Collate,
                    Kw::Nullable,
                    Kw::Atomic,
                    Kw::Constraint,
                    Kw::Not,
                    Kw::Null,
                    Kw::Primary,
                    Kw::Unique,
                    Kw::References,
                    Kw::Check,
                    Kw::Json,
                ] {
                    self.note(Exp::Kw(k));
                }
                return Ok(None);
            }
        }))
    }

    /// One `CHARACTER_STRING`.
    fn character_string(&mut self) -> R<Literal> {
        self.string_literal()
    }

    fn paren_expr(&mut self) -> R<Id<Expr>> {
        self.expect_p(P::LParen)?;
        let e = self.expr()?;
        self.expect_p(P::RParen)?;
        Ok(e)
    }

    /// `DefaultValue`: a literal, a signed number, a datetime function, or a parenthesized expression.
    fn default_value(&mut self) -> R<Id<Expr>> {
        let start = self.span().start;
        let e = match self.peek() {
            Tok::Punct(p @ (P::Plus | P::Minus)) => {
                self.bump();
                if !matches!(self.peek(), Tok::Exact | Tok::Approx) {
                    self.note(Exp::Number);
                    return Err(self.fail());
                }
                let lstart = self.span().start;
                let lit = self.literal()?;
                let operand = self.ast.push(Expr::Literal(lit), self.since(lstart));
                Expr::Unary {
                    op: if p == P::Plus {
                        UnaryOp::Plus
                    } else {
                        UnaryOp::Minus
                    },
                    operand,
                }
            }
            Tok::Kw(
                k @ (Kw::CurrentDate
                | Kw::CurrentTime
                | Kw::CurrentTimestamp
                | Kw::Localtime
                | Kw::Localtimestamp),
            ) => {
                self.bump();
                Expr::CurrentDatetime(k)
            }
            Tok::Punct(P::LParen) => {
                let e = self.paren_expr()?;
                Expr::Parenthesized(vec![e])
            }
            _ => {
                for k in [
                    Kw::CurrentDate,
                    Kw::CurrentTime,
                    Kw::CurrentTimestamp,
                    Kw::Localtime,
                    Kw::Localtimestamp,
                ] {
                    self.note(Exp::Kw(k));
                }
                self.note(Exp::P(P::Plus));
                self.note(Exp::P(P::Minus));
                self.note(Exp::P(P::LParen));
                Expr::Literal(self.literal()?)
            }
        };
        Ok(self.ast.push(e, self.since(start)))
    }

    /// `REFERENCES` already read: `Name ('(' IdentifierList ')')? ReferentialAction*`.
    fn references_rest(&mut self) -> R<References> {
        let table = self.name()?;
        let columns = if self.at_p(P::LParen) {
            self.paren_ident_list()?
        } else {
            Vec::new()
        };
        let mut actions = Vec::new();
        while self.eat_kw(Kw::On) {
            let on = self.expect_one_of(&[Kw::Delete, Kw::Update])?;
            let action = match self.expect_one_of(&[Kw::Cascade, Kw::Restrict, Kw::No, Kw::Set])? {
                Kw::No => {
                    self.expect_kw(Kw::Action)?;
                    Kw::No
                }
                Kw::Set => self.expect_one_of(&[Kw::Null, Kw::Default])?,
                k => k,
            };
            actions.push(ReferentialAction { on, action });
        }
        Ok(References {
            table,
            columns,
            actions,
        })
    }

    /// `TableConstraint`.
    fn table_constraint(&mut self) -> R<Id<TableConstraint>> {
        let start = self.span().start;
        let name = if self.eat_kw(Kw::Constraint) {
            Some(self.ident()?)
        } else {
            None
        };
        let kind = match self.expect_one_of(&[
            Kw::Primary,
            Kw::Unique,
            Kw::Foreign,
            Kw::Check,
            Kw::Business,
            Kw::Functional,
            Kw::Multivalued,
            Kw::Path,
            Kw::Join,
        ])? {
            Kw::Primary => {
                self.expect_kw(Kw::Key)?;
                self.expect_p(P::LParen)?;
                let mut columns = Vec::new();
                loop {
                    let c = self.ident()?;
                    columns.push((c, self.direction()));
                    if !self.eat_p(P::Comma) {
                        break;
                    }
                }
                self.expect_p(P::RParen)?;
                TableConstraintKind::PrimaryKey(columns)
            }
            Kw::Unique => TableConstraintKind::Unique(self.paren_ident_list()?),
            Kw::Foreign => {
                self.expect_kw(Kw::Key)?;
                let columns = self.paren_ident_list()?;
                self.expect_kw(Kw::References)?;
                TableConstraintKind::ForeignKey {
                    columns,
                    references: self.references_rest()?,
                }
            }
            Kw::Check => TableConstraintKind::Check(self.paren_expr()?),
            k => TableConstraintKind::Rule5(self.rule5_rest(k)?),
        };
        Ok(self
            .ast
            .push(TableConstraint { name, kind }, self.since(start)))
    }

    /// `Rule5Declaration`, its first word `k` already read.
    fn rule5_rest(&mut self, k: Kw) -> R<Rule5Declaration> {
        Ok(match k {
            Kw::Business => {
                self.expect_kw(Kw::Key)?;
                Rule5Declaration::BusinessKey(self.paren_ident_list()?)
            }
            Kw::Functional | Kw::Multivalued => {
                self.expect_kw(Kw::Dependency)?;
                let from = self.paren_ident_list()?;
                let multivalued = k == Kw::Multivalued;
                self.dependency_arrow(if multivalued { 2 } else { 1 })?;
                let to = self.paren_ident_list()?;
                if multivalued {
                    Rule5Declaration::MultivaluedDependency { from, to }
                } else {
                    Rule5Declaration::FunctionalDependency { from, to }
                }
            }
            Kw::Path => {
                let name = self.ident()?;
                let columns = self.paren_ident_list()?;
                let allow_scan = if self.eat_kw(Kw::Allow) {
                    self.expect_kw(Kw::Scan)?;
                    Some(self.character_string()?)
                } else {
                    None
                };
                Rule5Declaration::Path {
                    name,
                    columns,
                    allow_scan,
                }
            }
            _ => {
                self.expect_kw(Kw::Dependency)?;
                let mut components = vec![self.paren_ident_list()?];
                // ll2: `, (` is another component; `,` then anything else is the next table element. The
                // grammar asks for at least two components, so the first comma is required.
                self.expect_p(P::Comma)?;
                components.push(self.paren_ident_list()?);
                while self.peek() == Tok::Punct(P::Comma) && self.nth(1) == Tok::Punct(P::LParen) {
                    self.bump();
                    components.push(self.paren_ident_list()?);
                }
                Rule5Declaration::JoinDependency(components)
            }
        })
    }

    /// `'-' ^'>'` (`gts` = 1) or `'-' ^'>' ^'>'` (`gts` = 2): each `>` touches the token before it.
    fn dependency_arrow(&mut self, gts: usize) -> R<()> {
        self.expect_p(P::Minus)?;
        for _ in 0..gts {
            if !self.eat_touch_in(P::Gt, "a dependency arrow (-> or ->>)")? {
                return Err(self.fail());
            }
        }
        Ok(())
    }

    /// `IndexRest`.
    fn index_rest(&mut self, unique: bool) -> R<CreateIndex> {
        let if_not_exists = self.if_not_exists_opt()?;
        let name = self.ident()?;
        self.expect_kw(Kw::On)?;
        let table = self.name()?;
        self.expect_p(P::LParen)?;
        let mut columns = Vec::new();
        loop {
            let column = self.ident()?;
            // `IndexPath ::= 'NAVIGATE' DocumentPath 'AS' Type`.
            let path = if self.eat_kw(Kw::Navigate) {
                let path = self.document_path()?;
                self.expect_kw(Kw::As)?;
                Some(IndexPath {
                    path,
                    ty: self.ty()?,
                })
            } else {
                None
            };
            columns.push(IndexKeyPart {
                column,
                path,
                asc: self.direction(),
            });
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.expect_p(P::RParen)?;
        Ok(CreateIndex {
            unique,
            inverted: false,
            if_not_exists,
            name,
            table,
            columns,
        })
    }

    /// `InvertedIndexRest ::= IfNotExists? Identifier 'ON' Name '(' Identifier ')'`.
    fn inverted_index_rest(&mut self) -> R<CreateIndex> {
        let if_not_exists = self.if_not_exists_opt()?;
        let name = self.ident()?;
        self.expect_kw(Kw::On)?;
        let table = self.name()?;
        self.expect_p(P::LParen)?;
        let column = self.ident()?;
        self.expect_p(P::RParen)?;
        Ok(CreateIndex {
            unique: false,
            inverted: true,
            if_not_exists,
            name,
            table,
            columns: vec![IndexKeyPart {
                column,
                path: None,
                asc: None,
            }],
        })
    }

    // -----------------------------------------------------------------------------------------------------------
    // Property graphs

    /// `PropertyGraphTables`.
    fn property_graph_tables(&mut self) -> R<(Vec<NodeTable>, Vec<EdgeTable>)> {
        self.expect_kw(Kw::Node)?;
        let nodes = self.node_tables()?;
        let edges = if self.eat_kw(Kw::Edge) {
            self.edge_tables()?
        } else {
            Vec::new()
        };
        Ok((nodes, edges))
    }

    /// `'TABLES' '(' NodeTable (',' NodeTable)* ')'`.
    fn node_tables(&mut self) -> R<Vec<NodeTable>> {
        self.expect_kw(Kw::Tables)?;
        self.expect_p(P::LParen)?;
        let mut v = Vec::new();
        loop {
            let (table, alias, key) = self.element_table_head()?;
            let labels = self.element_labels()?;
            v.push(NodeTable {
                table,
                alias,
                key,
                labels,
            });
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.expect_p(P::RParen)?;
        Ok(v)
    }

    fn edge_tables(&mut self) -> R<Vec<EdgeTable>> {
        self.expect_kw(Kw::Tables)?;
        self.expect_p(P::LParen)?;
        let mut v = Vec::new();
        loop {
            let (table, alias, key) = self.element_table_head()?;
            self.expect_kw(Kw::Source)?;
            let source = self.edge_endpoint()?;
            self.expect_kw(Kw::Destination)?;
            let destination = self.edge_endpoint()?;
            let labels = self.element_labels()?;
            v.push(EdgeTable {
                table,
                alias,
                key,
                source,
                destination,
                labels,
            });
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.expect_p(P::RParen)?;
        Ok(v)
    }

    /// `Name ('AS' Identifier)? ('KEY' '(' IdentifierList ')')?`.
    fn element_table_head(&mut self) -> R<(Name, Option<Ident>, Vec<Ident>)> {
        let table = self.name()?;
        let alias = if self.eat_kw(Kw::As) {
            Some(self.ident()?)
        } else {
            None
        };
        let key = if self.eat_kw(Kw::Key) {
            self.paren_ident_list()?
        } else {
            Vec::new()
        };
        Ok((table, alias, key))
    }

    /// `EdgeEndpoint ::= ('KEY' '(' IdentifierList ')' 'REFERENCES')? Name ('(' IdentifierList ')')?`.
    fn edge_endpoint(&mut self) -> R<EdgeEndpoint> {
        let key = if self.eat_kw(Kw::Key) {
            let k = self.paren_ident_list()?;
            self.expect_kw(Kw::References)?;
            k
        } else {
            Vec::new()
        };
        let table = self.name()?;
        let columns = if self.at_p(P::LParen) {
            self.paren_ident_list()?
        } else {
            Vec::new()
        };
        Ok(EdgeEndpoint {
            key,
            table,
            columns,
        })
    }

    /// `ElementLabels?`.
    fn element_labels(&mut self) -> R<ElementLabels> {
        let mut out = ElementLabels::default();
        loop {
            let label = if self.eat_kw(Kw::Label) {
                Some(self.ident()?)
            } else if self.eat_kw(Kw::Default) {
                self.expect_kw(Kw::Label)?;
                None
            } else {
                break;
            };
            let props = self.element_properties_opt()?;
            out.labels.push((label, props));
        }
        if out.labels.is_empty() {
            out.properties = self.element_properties_opt()?;
        }
        Ok(out)
    }

    /// `ElementProperties?`.
    fn element_properties_opt(&mut self) -> R<Option<ElementProperties>> {
        if self.eat_kw(Kw::No) {
            self.expect_kw(Kw::Properties)?;
            return Ok(Some(ElementProperties::None));
        }
        if !self.eat_kw(Kw::Properties) {
            return Ok(None);
        }
        if self.eat_kw(Kw::All) {
            self.expect_kw(Kw::Columns)?;
            let except = if self.eat_kw(Kw::Except) {
                self.paren_ident_list()?
            } else {
                Vec::new()
            };
            return Ok(Some(ElementProperties::AllColumns { except }));
        }
        self.expect_p(P::LParen)?;
        let mut v = Vec::new();
        loop {
            let e = self.expr()?;
            let a = if self.eat_kw(Kw::As) {
                Some(self.ident()?)
            } else {
                None
            };
            v.push((e, a));
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.expect_p(P::RParen)?;
        Ok(Some(ElementProperties::List(v)))
    }

    // -----------------------------------------------------------------------------------------------------------
    // ALTER and DROP

    fn drop_behavior(&mut self) -> Option<Kw> {
        self.eat_one_of(&[Kw::Cascade, Kw::Restrict])
    }

    /// `COLUMN` as a keyword (ll2): followed by a name, it is the keyword; otherwise it is a column named column.
    fn eat_column_word(&mut self) -> bool {
        if self.peek() == Tok::Kw(Kw::Column) && Self::is_name(self.nth(1)) {
            self.bump();
            return true;
        }
        false
    }

    /// `AlterStatement`.
    pub(crate) fn alter(&mut self) -> R<Statement> {
        self.expect_kw(Kw::Alter)?;
        if self.eat_kw(Kw::Property) {
            self.expect_kw(Kw::Graph)?;
            let name = self.name()?;
            let action = self.alter_graph_action()?;
            return Ok(Statement::AlterPropertyGraph { name, action });
        }
        self.expect_kw(Kw::Table)?;
        let name = self.name()?;
        let mut actions = vec![self.alter_table_action()?];
        while self.eat_p(P::Comma) {
            actions.push(self.alter_table_action()?);
        }
        Ok(Statement::AlterTable { name, actions })
    }

    /// `AlterTableAction`.
    fn alter_table_action(&mut self) -> R<AlterTableAction> {
        match self.expect_one_of(&[Kw::Add, Kw::Drop, Kw::Alter, Kw::Rename])? {
            Kw::Add => {
                if self.eat_column_word() {
                    return Ok(AlterTableAction::AddColumn(self.column_definition()?));
                }
                if self.starts_table_constraint() {
                    return Ok(AlterTableAction::AddConstraint(self.table_constraint()?));
                }
                Ok(AlterTableAction::AddColumn(self.column_definition()?))
            }
            Kw::Drop => {
                let constraint = if self.eat_column_word() {
                    false
                } else {
                    self.eat_kw(Kw::Constraint)
                };
                let name = self.ident()?;
                Ok(AlterTableAction::Drop {
                    constraint,
                    name,
                    behavior: self.drop_behavior(),
                })
            }
            Kw::Alter => {
                self.eat_column_word();
                let column = self.ident()?;
                if self.eat_kw(Kw::Set) {
                    match self.expect_one_of(&[Kw::Default, Kw::Not, Kw::Data])? {
                        Kw::Default => Ok(AlterTableAction::SetDefault {
                            column,
                            default: self.default_value()?,
                        }),
                        Kw::Not => {
                            self.expect_kw(Kw::Null)?;
                            Ok(AlterTableAction::SetNotNull(column))
                        }
                        _ => {
                            self.expect_kw(Kw::Type)?;
                            Ok(AlterTableAction::SetType {
                                column,
                                ty: self.ty()?,
                            })
                        }
                    }
                } else {
                    self.expect_kw(Kw::Drop)?;
                    if self.eat_kw(Kw::Default) {
                        return Ok(AlterTableAction::DropDefault(column));
                    }
                    self.expect_kw(Kw::Not)?;
                    self.expect_kw(Kw::Null)?;
                    Ok(AlterTableAction::DropNotNull(column))
                }
            }
            _ => {
                if self.eat_kw(Kw::To) {
                    return Ok(AlterTableAction::RenameTable(self.name()?));
                }
                if self.eat_kw(Kw::Constraint) {
                    let from = self.ident()?;
                    self.expect_kw(Kw::To)?;
                    return Ok(AlterTableAction::RenameConstraint {
                        from,
                        to: self.ident()?,
                    });
                }
                self.eat_column_word();
                let from = self.ident()?;
                self.expect_kw(Kw::To)?;
                Ok(AlterTableAction::RenameColumn {
                    from,
                    to: self.ident()?,
                })
            }
        }
    }

    /// `AlterGraphAction`.
    fn alter_graph_action(&mut self) -> R<AlterGraphAction> {
        if self.expect_one_of(&[Kw::Add, Kw::Drop])? == Kw::Add {
            let k = self.expect_one_of(&[Kw::Node, Kw::Edge])?;
            if k == Kw::Node {
                return Ok(AlterGraphAction::AddNodeTables(self.node_tables()?));
            }
            return Ok(AlterGraphAction::AddEdgeTables(self.edge_tables()?));
        }
        let k = self.expect_one_of(&[Kw::Node, Kw::Edge])?;
        self.expect_kw(Kw::Tables)?;
        self.expect_p(P::LParen)?;
        let mut tables = vec![self.name()?];
        while self.eat_p(P::Comma) {
            tables.push(self.name()?);
        }
        self.expect_p(P::RParen)?;
        Ok(AlterGraphAction::DropTables {
            edges: k == Kw::Edge,
            tables,
            behavior: self.drop_behavior(),
        })
    }

    /// `DropStatement`.
    pub(crate) fn drop(&mut self) -> R<Statement> {
        self.expect_kw(Kw::Drop)?;
        let d = match self.expect_one_of(&[
            Kw::Table,
            Kw::Index,
            Kw::Property,
            Kw::Schema,
            Kw::Json,
        ])? {
            Kw::Table => {
                let if_exists = self.if_exists()?;
                let name = self.name()?;
                Drop::Table {
                    if_exists,
                    name,
                    behavior: self.drop_behavior(),
                }
            }
            Kw::Index => {
                let if_exists = self.if_exists()?;
                Drop::Index {
                    if_exists,
                    name: self.name()?,
                }
            }
            Kw::Property => {
                self.expect_kw(Kw::Graph)?;
                let if_exists = self.if_exists()?;
                let name = self.name()?;
                Drop::PropertyGraph {
                    if_exists,
                    name,
                    behavior: self.drop_behavior(),
                }
            }
            Kw::Json => {
                self.expect_kw(Kw::Schema)?;
                let if_exists = self.if_exists()?;
                Drop::JsonSchema {
                    if_exists,
                    id: self.character_string()?,
                }
            }
            _ => {
                let if_exists = self.if_exists()?;
                Drop::Schema {
                    if_exists,
                    name: self.name()?,
                }
            }
        };
        Ok(Statement::Drop(d))
    }
}

impl Parser<'_> {
    // -----------------------------------------------------------------------------------------------------------
    // Transactions and sessions

    /// `TransactionModes`.
    pub(crate) fn transaction_modes(&mut self) -> R<Vec<TransactionMode>> {
        let mut v = vec![self.transaction_mode()?];
        while self.eat_p(P::Comma) {
            v.push(self.transaction_mode()?);
        }
        Ok(v)
    }

    fn transaction_mode(&mut self) -> R<TransactionMode> {
        if self.eat_kw(Kw::Isolation) {
            self.expect_kw(Kw::Level)?;
            let k = self.expect_one_of(&[Kw::Read, Kw::Repeatable, Kw::Serializable])?;
            return Ok(TransactionMode::Isolation(match k {
                Kw::Read => self.expect_one_of(&[Kw::Uncommitted, Kw::Committed])?,
                Kw::Repeatable => {
                    self.expect_kw(Kw::Read)?;
                    Kw::Repeatable
                }
                k => k,
            }));
        }
        self.expect_kw(Kw::Read)?;
        Ok(if self.expect_one_of(&[Kw::Only, Kw::Write])? == Kw::Only {
            TransactionMode::ReadOnly
        } else {
            TransactionMode::ReadWrite
        })
    }

    /// `StartTransaction ::= 'START' 'TRANSACTION' TransactionModes?`.
    pub(crate) fn start_transaction(&mut self) -> R<Statement> {
        self.expect_kw(Kw::Start)?;
        self.expect_kw(Kw::Transaction)?;
        let modes = if self.at_kw(Kw::Isolation) || self.at_kw(Kw::Read) {
            self.transaction_modes()?
        } else {
            Vec::new()
        };
        Ok(Statement::StartTransaction(modes))
    }

    /// `('AND' 'NO'? 'CHAIN')?`: `Some(true)` for AND CHAIN.
    fn chain(&mut self) -> R<Option<bool>> {
        if self.eat_kw(Kw::And) {
            let no = self.eat_kw(Kw::No);
            self.expect_kw(Kw::Chain)?;
            return Ok(Some(!no));
        }
        Ok(None)
    }

    /// `CommitStatement ::= 'COMMIT' 'WORK'? ('AND' 'NO'? 'CHAIN')?`.
    pub(crate) fn commit(&mut self) -> R<Statement> {
        self.expect_kw(Kw::Commit)?;
        self.eat_kw(Kw::Work);
        Ok(Statement::Commit {
            chain: self.chain()?,
        })
    }

    /// `RollbackStatement ::= 'ROLLBACK' 'WORK'? ('AND' 'NO'? 'CHAIN' | 'TO' 'SAVEPOINT' Identifier)?`.
    pub(crate) fn rollback(&mut self) -> R<Statement> {
        self.expect_kw(Kw::Rollback)?;
        self.eat_kw(Kw::Work);
        if self.eat_kw(Kw::To) {
            self.expect_kw(Kw::Savepoint)?;
            return Ok(Statement::Rollback {
                chain: None,
                to_savepoint: Some(self.ident()?),
            });
        }
        Ok(Statement::Rollback {
            chain: self.chain()?,
            to_savepoint: None,
        })
    }

    /// `SessionSettings`, after `SET SESSION`.
    pub(crate) fn session_settings(&mut self) -> R<Statement> {
        if self.eat_kw(Kw::Scan) {
            self.expect_kw(Kw::Policy)?;
            if self.eat_kw(Kw::Forbid) {
                return Ok(Statement::SetSessionScanPolicy { forbid: true });
            }
            self.expect_kw(Kw::Allow)?;
            return Ok(Statement::SetSessionScanPolicy { forbid: false });
        }
        self.expect_kw(Kw::Characteristics)?;
        self.expect_kw(Kw::As)?;
        self.expect_kw(Kw::Transaction)?;
        Ok(Statement::SetSessionCharacteristics(
            self.transaction_modes()?,
        ))
    }
}
