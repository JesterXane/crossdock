//! GQL (grammar: "GQL"; ISO/IEC 39075:2024 as given by the opengql grammar), and transactions and sessions
//! (grammar: "Transactions and sessions").

use super::{Exp, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

/// The words that start a `GqlPartCommon`.
const PART_COMMON: &[Kw] = &[
    Kw::Use,
    Kw::Match,
    Kw::Optional,
    Kw::Let,
    Kw::For,
    Kw::Filter,
    Kw::Order,
    Kw::Offset,
    Kw::Skip,
    Kw::Limit,
    Kw::Return,
    Kw::Finish,
    Kw::Remove,
    Kw::Detach,
    Kw::Nodetach,
    Kw::Call,
];

const BINDING_START: &[Kw] = &[Kw::Property, Kw::Graph, Kw::Binding, Kw::Value];

impl Parser<'_> {
    fn starts_part_common(&mut self) -> bool {
        let mut any = false;
        for &k in PART_COMMON {
            any |= self.at_kw(k);
        }
        any | self.at_p(P::LBrace)
    }

    fn starts_gql_part(&mut self) -> bool {
        let mut any = self.starts_part_common();
        for k in [Kw::Insert, Kw::Set, Kw::Delete] {
            any |= self.at_kw(k);
        }
        any
    }

    fn starts_binding(&mut self) -> bool {
        let mut any = false;
        for &k in BINDING_START {
            any |= self.at_kw(k);
        }
        any
    }

    pub(crate) fn starts_gql_top(&mut self) -> bool {
        self.at_kw(Kw::At) | self.starts_binding() | self.starts_part_common()
    }

    pub(crate) fn starts_gql_procedure_body(&mut self) -> bool {
        self.at_kw(Kw::At) | self.starts_binding() | self.starts_gql_part()
    }

    /// `GqlTop`.
    pub(crate) fn gql_top(&mut self) -> R<Id<GqlProgram>> {
        let start = self.span().start;
        let (at, bindings, block) = if self.at_kw(Kw::At) || self.starts_binding() {
            let at = if self.eat_kw(Kw::At) {
                Some(self.schema_reference()?)
            } else {
                None
            };
            let mut bindings = Vec::new();
            while self.starts_binding() {
                bindings.push(self.binding_definition()?);
            }
            if at.is_none() && bindings.is_empty() {
                return Err(self.fail());
            }
            (at, bindings, self.statement_block()?)
        } else {
            let first = self.gql_part_common()?;
            (None, Vec::new(), self.block_rest(vec![first])?)
        };
        self.gql_after(start, at, bindings, block)
    }

    /// The rest of a GQL program whose first part is `first` (the statement forms that start with INSERT, SET or
    /// DELETE): `GqlBlockRest GqlAfter`.
    pub(crate) fn gql_after_first(&mut self, start: u32, first: Id<GqlPart>) -> R<Id<GqlProgram>> {
        let block = self.block_rest(vec![first])?;
        self.gql_after(start, None, Vec::new(), block)
    }

    /// `GqlAfter ::= PipeStep* ('COMMIT' | 'ROLLBACK')?`.
    fn gql_after(
        &mut self,
        start: u32,
        at: Option<CatalogRef>,
        bindings: Vec<BindingDefinition>,
        block: GqlBlock,
    ) -> R<Id<GqlProgram>> {
        let pipes = self.pipe_steps()?;
        let end = self.eat_one_of(&[Kw::Commit, Kw::Rollback]);
        Ok(self.ast.push(
            GqlProgram {
                at,
                bindings,
                block,
                pipes,
                end,
            },
            self.since(start),
        ))
    }

    /// `GqlProcedureBody ::= ('AT' SchemaReference)? BindingDefinition* GqlStatementBlock`.
    pub(crate) fn gql_procedure_body(&mut self) -> R<GqlProcedureBody> {
        self.nest(|p| p.gql_procedure_body_inner())
    }

    fn gql_procedure_body_inner(&mut self) -> R<GqlProcedureBody> {
        let at = if self.eat_kw(Kw::At) {
            Some(self.schema_reference()?)
        } else {
            None
        };
        let mut bindings = Vec::new();
        while self.starts_binding() {
            bindings.push(self.binding_definition()?);
        }
        let block = self.statement_block()?;
        Ok(GqlProcedureBody {
            at,
            bindings,
            block,
        })
    }

    /// `('TYPED' | '::')?`.
    fn typed_marker(&mut self) -> bool {
        self.eat_kw(Kw::Typed) || self.eat_p(P::ColonColon)
    }

    /// `BindingDefinition`.
    fn binding_definition(&mut self) -> R<BindingDefinition> {
        if self.eat_kw(Kw::Binding) {
            self.expect_kw(Kw::Table)?;
            let name = self.ident()?;
            self.expect_p(P::Eq)?;
            self.expect_p(P::LBrace)?;
            let body = self.gql_procedure_body()?;
            self.expect_p(P::RBrace)?;
            return Ok(BindingDefinition::Table {
                name,
                body: Box::new(body),
            });
        }
        if self.eat_kw(Kw::Value) {
            let name = self.ident()?;
            let ty = self.typed_value_type()?;
            self.expect_p(P::Eq)?;
            let value = self.expr()?;
            return Ok(BindingDefinition::Value { name, ty, value });
        }
        let property = self.eat_kw(Kw::Property);
        self.expect_kw(Kw::Graph)?;
        let name = self.ident()?;
        self.typed_marker();
        self.expect_p(P::Eq)?;
        let graph = self.graph_reference()?;
        Ok(BindingDefinition::Graph {
            property,
            name,
            graph,
        })
    }

    /// `(('TYPED' | '::')? Type)?` before `=`.
    fn typed_value_type(&mut self) -> R<Option<Id<Type>>> {
        if self.typed_marker() {
            return Ok(Some(self.ty()?));
        }
        if self.at_p(P::Eq) {
            return Ok(None);
        }
        Ok(Some(self.ty()?))
    }

    /// `GqlStatementBlock ::= GqlPart GqlBlockRest`.
    fn statement_block(&mut self) -> R<GqlBlock> {
        let first = self.gql_part()?;
        self.block_rest(vec![first])
    }

    fn query_conjunction(&mut self) -> Option<QueryConjunction> {
        if self.eat_kw(Kw::Otherwise) {
            return Some(QueryConjunction::Otherwise);
        }
        let op = match self.eat_one_of(&[Kw::Union, Kw::Except, Kw::Intersect])? {
            Kw::Union => SetOp::Union,
            Kw::Except => SetOp::Except,
            _ => SetOp::Intersect,
        };
        Some(QueryConjunction::Set(op, self.set_quantifier()))
    }

    fn parts_plus(&mut self) -> R<Vec<Id<GqlPart>>> {
        let mut v = vec![self.gql_part()?];
        while self.starts_gql_part() {
            v.push(self.gql_part()?);
        }
        Ok(v)
    }

    /// `GqlBlockRest`, after the parts in `first`.
    fn block_rest(&mut self, mut first: Vec<Id<GqlPart>>) -> R<GqlBlock> {
        while self.starts_gql_part() {
            first.push(self.gql_part()?);
        }
        let mut segment = GqlSegment {
            yield_: Vec::new(),
            first,
            rest: Vec::new(),
        };
        let mut segments = Vec::new();
        loop {
            while let Some(c) = self.query_conjunction() {
                let parts = self.parts_plus()?;
                segment.rest.push((c, parts));
            }
            if !self.eat_kw(Kw::Next) {
                break;
            }
            segments.push(segment);
            let mut yield_ = Vec::new();
            if self.eat_kw(Kw::Yield) {
                loop {
                    let a = self.ident()?;
                    let b = if self.eat_kw(Kw::As) {
                        Some(self.ident()?)
                    } else {
                        None
                    };
                    yield_.push((a, b));
                    if !self.eat_p(P::Comma) {
                        break;
                    }
                }
            }
            segment = GqlSegment {
                yield_,
                first: self.parts_plus()?,
                rest: Vec::new(),
            };
        }
        segments.push(segment);
        Ok(GqlBlock { segments })
    }

    /// `GqlPart`.
    fn gql_part(&mut self) -> R<Id<GqlPart>> {
        let start = self.span().start;
        if self.at_kw(Kw::Insert) {
            self.bump();
            return self.insert_graph_body(start);
        }
        if self.at_kw(Kw::Set) {
            self.bump();
            return self.set_graph_items(start);
        }
        if self.at_kw(Kw::Delete) {
            self.bump();
            return self.delete_items_part(start, None);
        }
        if !self.starts_part_common() {
            for k in [Kw::Insert, Kw::Set, Kw::Delete] {
                self.note(Exp::Kw(k));
            }
            return Err(self.fail());
        }
        self.gql_part_common()
    }

    /// `MatchStatement`.
    pub(crate) fn match_statement(&mut self) -> R<MatchStatement> {
        self.expect_kw(Kw::Match)?;
        let pattern = self.graph_pattern()?;
        let mut yield_ = Vec::new();
        if self.eat_kw(Kw::Yield) {
            yield_ = self.ident_list()?;
        }
        Ok(MatchStatement { pattern, yield_ })
    }

    /// `CallStatement`.
    fn call_statement(&mut self) -> R<CallStatement> {
        self.expect_kw(Kw::Call)?;
        let scope = if self.eat_p(P::LParen) {
            let v = if self.at_p(P::RParen) {
                Vec::new()
            } else {
                self.ident_list()?
            };
            self.expect_p(P::RParen)?;
            Some(v)
        } else {
            None
        };
        self.expect_p(P::LBrace)?;
        let body = self.gql_procedure_body()?;
        self.expect_p(P::RBrace)?;
        Ok(CallStatement {
            scope,
            body: Box::new(body),
        })
    }

    /// `GqlPartCommon`.
    fn gql_part_common(&mut self) -> R<Id<GqlPart>> {
        let start = self.span().start;
        let part = match self.peek() {
            Tok::Kw(Kw::Use) => {
                self.bump();
                GqlPart::Use(self.graph_reference()?)
            }
            Tok::Kw(Kw::Match) => GqlPart::Match(self.match_statement()?),
            Tok::Kw(Kw::Optional) => {
                self.bump();
                if self.at_kw(Kw::Match) {
                    GqlPart::OptionalMatch(vec![self.match_statement()?])
                } else if self.at_kw(Kw::Call) {
                    GqlPart::OptionalCall(self.call_statement()?)
                } else {
                    let close = if self.eat_p(P::LBrace) {
                        P::RBrace
                    } else {
                        self.expect_p(P::LParen)?;
                        P::RParen
                    };
                    let mut v = vec![self.match_statement()?];
                    while self.at_kw(Kw::Match) {
                        v.push(self.match_statement()?);
                    }
                    self.expect_p(close)?;
                    GqlPart::OptionalMatch(v)
                }
            }
            Tok::Kw(Kw::Let) => {
                self.bump();
                let mut v = Vec::new();
                loop {
                    if self.eat_kw(Kw::Value) {
                        let name = self.ident()?;
                        let ty = self.typed_value_type()?;
                        self.expect_p(P::Eq)?;
                        let value = self.expr()?;
                        v.push(LetDefinition::Value { name, ty, value });
                    } else {
                        let name = self.ident()?;
                        self.expect_p(P::Eq)?;
                        let value = self.expr()?;
                        v.push(LetDefinition::Plain { name, value });
                    }
                    if !self.eat_p(P::Comma) {
                        break;
                    }
                }
                GqlPart::Let(v)
            }
            Tok::Kw(Kw::For) => {
                self.bump();
                let var = self.ident()?;
                self.expect_kw(Kw::In)?;
                let source = self.additive(false)?;
                let with = if self.eat_kw(Kw::With) {
                    let k = self.expect_one_of(&[Kw::Ordinality, Kw::Offset])?;
                    Some((k, self.ident()?))
                } else {
                    None
                };
                GqlPart::For { var, source, with }
            }
            Tok::Kw(Kw::Filter) => {
                self.bump();
                self.eat_kw(Kw::Where);
                GqlPart::Filter(self.expr()?)
            }
            Tok::Kw(Kw::Order) => GqlPart::OrderBy(self.order_by()?),
            Tok::Kw(Kw::Offset | Kw::Skip) => {
                self.bump();
                GqlPart::Offset(self.expr()?)
            }
            Tok::Kw(Kw::Limit) => {
                self.bump();
                GqlPart::Limit(self.expr()?)
            }
            Tok::Kw(Kw::Return) => {
                self.bump();
                // ll2: RETURN NO BINDINGS vs a returned column named no.
                if self.peek() == Tok::Kw(Kw::No) && self.nth(1) == Tok::Kw(Kw::Bindings) {
                    self.bump();
                    self.bump();
                    GqlPart::Return(ReturnItems::NoBindings)
                } else {
                    let quantifier = self.set_quantifier();
                    let items = if self.eat_p(P::Star) {
                        None
                    } else {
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
                        Some(v)
                    };
                    let group_by = if self.at_kw(Kw::Group) {
                        Some(self.group_by()?)
                    } else {
                        None
                    };
                    GqlPart::Return(ReturnItems::Items {
                        quantifier,
                        items,
                        group_by,
                    })
                }
            }
            Tok::Kw(Kw::Finish) => {
                self.bump();
                GqlPart::Finish
            }
            Tok::Kw(Kw::Remove) => {
                self.bump();
                let mut v = Vec::new();
                loop {
                    let var = self.ident()?;
                    if self.eat_p(P::Dot) {
                        v.push(RemoveItem::Property {
                            var,
                            prop: self.ident()?,
                        });
                    } else {
                        if !(self.eat_p(P::Colon) || self.eat_kw(Kw::Is)) {
                            return Err(self.fail());
                        }
                        v.push(RemoveItem::Label {
                            var,
                            label: self.ident()?,
                        });
                    }
                    if !self.eat_p(P::Comma) {
                        break;
                    }
                }
                GqlPart::Remove(v)
            }
            Tok::Kw(k @ (Kw::Detach | Kw::Nodetach)) => {
                self.bump();
                self.expect_kw(Kw::Delete)?;
                return self.delete_items_part(start, Some(k));
            }
            Tok::Kw(Kw::Call) => GqlPart::Call(self.call_statement()?),
            Tok::Punct(P::LBrace) => {
                self.bump();
                let body = self.gql_procedure_body()?;
                self.expect_p(P::RBrace)?;
                GqlPart::Nested(Box::new(body))
            }
            _ => {
                self.starts_part_common();
                return Err(self.fail());
            }
        };
        Ok(self.ast.push(part, self.since(start)))
    }

    /// `DeleteItems`, after `DELETE`, as a part.
    pub(crate) fn delete_items_part(&mut self, start: u32, detach: Option<Kw>) -> R<Id<GqlPart>> {
        let items = self.expr_list()?;
        Ok(self
            .ast
            .push(GqlPart::Delete { detach, items }, self.since(start)))
    }

    /// `InsertGraphBody`, after `INSERT`, as a part.
    pub(crate) fn insert_graph_body(&mut self, start: u32) -> R<Id<GqlPart>> {
        let mut paths = vec![self.insert_path()?];
        while self.eat_p(P::Comma) {
            paths.push(self.insert_path()?);
        }
        Ok(self.ast.push(GqlPart::Insert(paths), self.since(start)))
    }

    fn insert_path(&mut self) -> R<InsertPath> {
        let mut nodes = vec![self.insert_node()?];
        let mut edges = Vec::new();
        loop {
            let dir = if self.eat_p(P::Minus) {
                self.expect_touch(P::LBracket)?;
                let f = self.insert_filler()?;
                self.expect_p(P::RBracket)?;
                self.expect_touch(P::Minus)?;
                self.expect_touch(P::Gt)?;
                (EdgeDirection::Right, f)
            } else if self.eat_p(P::Lt) {
                self.expect_touch(P::Minus)?;
                self.expect_touch(P::LBracket)?;
                let f = self.insert_filler()?;
                self.expect_p(P::RBracket)?;
                self.expect_touch(P::Minus)?;
                (EdgeDirection::Left, f)
            } else if self.eat_p(P::Tilde) {
                self.expect_touch(P::LBracket)?;
                let f = self.insert_filler()?;
                self.expect_p(P::RBracket)?;
                self.expect_touch(P::Tilde)?;
                (EdgeDirection::Undirected, f)
            } else {
                return Ok(InsertPath { nodes, edges });
            };
            edges.push(dir);
            nodes.push(self.insert_node()?);
        }
    }

    fn insert_node(&mut self) -> R<ElementFiller> {
        self.expect_p(P::LParen)?;
        let f = self.insert_filler()?;
        self.expect_p(P::RParen)?;
        Ok(f)
    }

    /// `InsertFiller ::= Identifier? ((':' | 'IS') LabelSet)? PropertyMap?`.
    fn insert_filler(&mut self) -> R<ElementFiller> {
        let variable = if self.at_name() {
            Some(self.ident()?)
        } else {
            None
        };
        let labels = if self.eat_p(P::Colon) || self.eat_kw(Kw::Is) {
            Some(self.label_set_expr()?)
        } else {
            None
        };
        let properties = if self.at_p(P::LBrace) {
            Some(self.field_map()?)
        } else {
            None
        };
        Ok(ElementFiller {
            variable,
            labels,
            where_: None,
            properties,
        })
    }

    /// `LabelSet ::= Identifier ('&' Identifier)*`, as a label expression.
    fn label_set_expr(&mut self) -> R<Id<LabelExpr>> {
        let start = self.span().start;
        let mut v = Vec::new();
        loop {
            let s = self.span().start;
            let n = self.ident()?;
            v.push(self.ast.push(LabelExpr::Name(n), self.since(s)));
            if !self.eat_p(P::Amp) {
                break;
            }
        }
        if v.len() == 1 {
            return Ok(v[0]);
        }
        Ok(self.ast.push(LabelExpr::And(v), self.since(start)))
    }

    /// `LabelSet` as names.
    pub(crate) fn label_set(&mut self) -> R<Vec<Ident>> {
        let mut v = vec![self.ident()?];
        while self.eat_p(P::Amp) {
            v.push(self.ident()?);
        }
        Ok(v)
    }

    /// `SetGraphItems`, after `SET`, as a part.
    pub(crate) fn set_graph_items(&mut self, start: u32) -> R<Id<GqlPart>> {
        let mut v = Vec::new();
        loop {
            let var = self.ident()?;
            if self.eat_p(P::Dot) {
                let prop = self.ident()?;
                self.expect_p(P::Eq)?;
                let value = self.expr()?;
                v.push(SetGraphItem::Property { var, prop, value });
            } else if self.eat_p(P::Eq) {
                let map = self.field_map()?;
                v.push(SetGraphItem::AllProperties { var, map });
            } else if self.eat_p(P::Colon) || self.eat_kw(Kw::Is) {
                let label = self.ident()?;
                v.push(SetGraphItem::Label { var, label });
            } else {
                return Err(self.fail());
            }
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        Ok(self.ast.push(GqlPart::Set(v), self.since(start)))
    }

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

    /// `StartTransaction ::= 'START' 'TRANSACTION' TransactionModes? GqlTop?`.
    pub(crate) fn start_transaction(&mut self) -> R<StatementBody> {
        self.expect_kw(Kw::Start)?;
        self.expect_kw(Kw::Transaction)?;
        let modes = if self.at_kw(Kw::Isolation) || self.at_kw(Kw::Read) {
            self.transaction_modes()?
        } else {
            Vec::new()
        };
        let then = if self.starts_gql_top() {
            Some(self.gql_top()?)
        } else {
            None
        };
        Ok(StatementBody::StartTransaction { modes, then })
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

    pub(crate) fn commit(&mut self) -> R<StatementBody> {
        self.expect_kw(Kw::Commit)?;
        self.eat_kw(Kw::Work);
        Ok(StatementBody::Commit {
            chain: self.chain()?,
        })
    }

    pub(crate) fn rollback(&mut self) -> R<StatementBody> {
        self.expect_kw(Kw::Rollback)?;
        self.eat_kw(Kw::Work);
        if self.eat_kw(Kw::To) {
            self.expect_kw(Kw::Savepoint)?;
            return Ok(StatementBody::Rollback {
                chain: None,
                to_savepoint: Some(self.ident()?),
            });
        }
        Ok(StatementBody::Rollback {
            chain: self.chain()?,
            to_savepoint: None,
        })
    }

    /// `SessionSettings`, after `SET SESSION`.
    pub(crate) fn session_settings(
        &mut self,
        next: &mut Option<crate::lex::Dialect>,
    ) -> R<StatementBody> {
        if self.eat_kw(Kw::Dialect) {
            let (dialect, version) = self.dialect_name()?;
            *next = Some(dialect);
            return Ok(StatementBody::SetSessionDialect { dialect, version });
        }
        if self.eat_kw(Kw::Scan) {
            self.expect_kw(Kw::Policy)?;
            if self.eat_kw(Kw::Forbid) {
                return Ok(StatementBody::SetSessionScanPolicy { forbid: true });
            }
            self.expect_kw(Kw::Allow)?;
            return Ok(StatementBody::SetSessionScanPolicy { forbid: false });
        }
        self.expect_kw(Kw::Characteristics)?;
        self.expect_kw(Kw::As)?;
        self.expect_kw(Kw::Transaction)?;
        Ok(StatementBody::SetSessionCharacteristics(
            self.transaction_modes()?,
        ))
    }

    fn if_not_exists(&mut self) -> R<bool> {
        if self.eat_kw(Kw::If) {
            self.expect_kw(Kw::Not)?;
            self.expect_kw(Kw::Exists)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// `SessionStatement ::= SessionCommand+`.
    pub(crate) fn session_statement(&mut self) -> R<StatementBody> {
        let mut v = Vec::new();
        while self.eat_kw(Kw::Session) {
            if self.eat_kw(Kw::Close) {
                v.push(SessionCommand::Close);
            } else if self.eat_kw(Kw::Reset) {
                v.push(self.session_reset()?);
            } else {
                self.expect_kw(Kw::Set)?;
                v.push(SessionCommand::Set(self.session_set()?));
            }
        }
        if v.is_empty() {
            return Err(self.fail());
        }
        Ok(StatementBody::Session(v))
    }

    fn session_set(&mut self) -> R<SessionSet> {
        if self.eat_kw(Kw::Schema) {
            return Ok(SessionSet::Schema(self.schema_reference()?));
        }
        if self.eat_kw(Kw::Time) {
            self.expect_kw(Kw::Zone)?;
            if self.peek() != Tok::String {
                self.note(Exp::String);
                return Err(self.fail());
            }
            let s = self.bump();
            return Ok(SessionSet::TimeZone(Literal {
                kind: LiteralKind::String,
                parts: vec![s],
            }));
        }
        if self.eat_kw(Kw::Value) {
            let if_not_exists = self.if_not_exists()?;
            let parameter = self.parameter()?;
            let ty = self.typed_value_type()?;
            self.expect_p(P::Eq)?;
            let value = self.expr()?;
            return Ok(SessionSet::Value {
                if_not_exists,
                parameter,
                ty,
                value,
            });
        }
        let binding = self.eat_kw(Kw::Binding);
        if binding || self.at_kw(Kw::Table) {
            self.expect_kw(Kw::Table)?;
            let if_not_exists = self.if_not_exists()?;
            let parameter = self.parameter()?;
            self.expect_p(P::Eq)?;
            self.expect_p(P::LBrace)?;
            let body = self.gql_procedure_body()?;
            self.expect_p(P::RBrace)?;
            return Ok(SessionSet::Table {
                if_not_exists,
                parameter,
                body: Box::new(body),
            });
        }
        let property = self.eat_kw(Kw::Property);
        self.expect_kw(Kw::Graph)?;
        if self.at_kw(Kw::If) || self.peek() == Tok::Param {
            let ine = self.if_not_exists()?;
            let p = self.parameter()?;
            self.typed_marker();
            self.expect_p(P::Eq)?;
            let graph = self.graph_reference()?;
            return Ok(SessionSet::Graph {
                property,
                parameter: Some((ine, p)),
                graph,
            });
        }
        Ok(SessionSet::Graph {
            property,
            parameter: None,
            graph: self.graph_reference()?,
        })
    }

    /// `SessionReset?`.
    fn session_reset(&mut self) -> R<SessionCommand> {
        let mut words = Vec::new();
        let mut parameter = None;
        if self.eat_kw(Kw::All) {
            words.push(Kw::All);
            words.push(self.expect_one_of(&[Kw::Parameters, Kw::Characteristics])?);
        } else if let Some(k) = self.eat_one_of(&[Kw::Parameters, Kw::Characteristics, Kw::Schema])
        {
            words.push(k);
        } else if self.eat_kw(Kw::Property) {
            words.push(Kw::Property);
            self.expect_kw(Kw::Graph)?;
            words.push(Kw::Graph);
        } else if self.eat_kw(Kw::Graph) {
            words.push(Kw::Graph);
        } else if self.eat_kw(Kw::Time) {
            self.expect_kw(Kw::Zone)?;
            words.extend([Kw::Time, Kw::Zone]);
        } else if self.eat_kw(Kw::Parameter) {
            words.push(Kw::Parameter);
            parameter = Some(self.parameter()?);
        } else if self.peek() == Tok::Param {
            parameter = Some(self.parameter()?);
        }
        Ok(SessionCommand::Reset { words, parameter })
    }
}
