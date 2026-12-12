//! Expressions (grammar: "Expressions"). Precedence, loosest first: OR, XOR, AND, NOT, predicates, `+ - ||`,
//! `* / %`, unary signs and `LEVEL OF`, NAVIGATE, postfix.
//!
//! CAST's operand uses the same rules except that a NAVIGATE path takes no `AS type` there (CAST's own `AS`
//! follows): the `cast` flag selects the grammar's `Cast*` copies of the rules.

use super::types::{DATETIME_FIELDS, starts_type};
use super::{Exp, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::span::Span;
use crate::token::{P, Tok};

impl Parser<'_> {
    fn node(&mut self, e: Expr, start: u32) -> Id<Expr> {
        let span = self.since(start);
        self.ast.push(e, span)
    }

    fn binary(&mut self, op: BinaryOp, left: Id<Expr>, right: Id<Expr>) -> Id<Expr> {
        let span = self.ast.span(left).to(self.ast.span(right));
        self.ast.push(Expr::Binary { op, left, right }, span)
    }

    /// `Expr`.
    pub(crate) fn expr(&mut self) -> R<Id<Expr>> {
        self.or_expr(false)
    }

    /// `CastOperand`.
    fn cast_operand(&mut self) -> R<Id<Expr>> {
        self.or_expr(true)
    }

    /// `Expr (',' Expr)*`.
    pub(crate) fn expr_list(&mut self) -> R<Vec<Id<Expr>>> {
        let mut v = vec![self.expr()?];
        while self.eat_p(P::Comma) {
            v.push(self.expr()?);
        }
        Ok(v)
    }

    fn or_expr(&mut self, cast: bool) -> R<Id<Expr>> {
        self.nest(|p| p.or_expr_inner(cast))
    }

    fn or_expr_inner(&mut self, cast: bool) -> R<Id<Expr>> {
        let mut l = self.xor_expr(cast)?;
        while self.eat_kw(Kw::Or) {
            let r = self.xor_expr(cast)?;
            l = self.binary(BinaryOp::Or, l, r);
        }
        Ok(l)
    }

    fn xor_expr(&mut self, cast: bool) -> R<Id<Expr>> {
        let mut l = self.and_expr(cast)?;
        while self.eat_kw(Kw::Xor) {
            let r = self.and_expr(cast)?;
            l = self.binary(BinaryOp::Xor, l, r);
        }
        Ok(l)
    }

    fn and_expr(&mut self, cast: bool) -> R<Id<Expr>> {
        let mut l = self.not_expr(cast)?;
        while self.eat_kw(Kw::And) {
            let r = self.not_expr(cast)?;
            l = self.binary(BinaryOp::And, l, r);
        }
        Ok(l)
    }

    fn not_expr(&mut self, cast: bool) -> R<Id<Expr>> {
        if self.at_kw(Kw::Not) {
            let start = self.bump().start;
            let operand = self.nest(|p| p.not_expr(cast))?;
            return Ok(self.node(
                Expr::Unary {
                    op: UnaryOp::Not,
                    operand,
                },
                start,
            ));
        }
        self.predicate(cast)
    }

    fn comparison_op(&mut self) -> Option<BinaryOp> {
        let op = match self.peek() {
            Tok::Punct(P::Eq) => BinaryOp::Eq,
            Tok::Punct(P::LtGt) => BinaryOp::NotEq,
            Tok::Punct(P::BangEq) => BinaryOp::BangEq,
            Tok::Punct(P::Lt) => BinaryOp::Lt,
            Tok::Punct(P::Gt) => BinaryOp::Gt,
            Tok::Punct(P::LtEq) => BinaryOp::LtEq,
            Tok::Punct(P::GtEq) => BinaryOp::GtEq,
            _ => {
                for p in [P::Eq, P::LtGt, P::BangEq, P::Lt, P::Gt, P::LtEq, P::GtEq] {
                    self.note(Exp::P(p));
                }
                return None;
            }
        };
        self.bump();
        Some(op)
    }

    /// `Predicate ::= Additive PredicateTail*`.
    fn predicate(&mut self, cast: bool) -> R<Id<Expr>> {
        let start = self.span().start;
        let mut e = self.additive(cast)?;
        loop {
            if let Some(op) = self.comparison_op() {
                if let Some(q) = self.eat_one_of(&[Kw::All, Kw::Any, Kw::Some]) {
                    self.expect_p(P::LParen)?;
                    let query = self.query()?;
                    self.expect_p(P::RParen)?;
                    e = self.node(
                        Expr::Quantified {
                            op,
                            left: e,
                            quantifier: q,
                            query,
                        },
                        start,
                    );
                } else {
                    let r = self.additive(cast)?;
                    e = self.binary(op, e, r);
                }
                continue;
            }
            if self.eat_kw(Kw::Is) {
                let not = self.eat_kw(Kw::Not);
                let test = self.is_test(cast)?;
                e = self.node(Expr::Is { expr: e, not, test }, start);
                continue;
            }
            if self.at_kw(Kw::Not) {
                self.bump();
                e = self.negatable(e, true, start, cast)?;
                continue;
            }
            if self.starts_negatable() {
                e = self.negatable(e, false, start, cast)?;
                continue;
            }
            if self.eat_p(P::Colon) {
                let labels = self.label_expression()?;
                e = self.node(Expr::LabelTest { expr: e, labels }, start);
                continue;
            }
            if self.eat_kw(Kw::Overlaps) {
                let r = self.additive(cast)?;
                e = self.binary(BinaryOp::Overlaps, e, r);
                continue;
            }
            return Ok(e);
        }
    }

    fn starts_negatable(&mut self) -> bool {
        let mut any = false;
        for k in [
            Kw::Between,
            Kw::In,
            Kw::Like,
            Kw::Similar,
            Kw::LikeRegex,
            Kw::Has,
        ] {
            any |= self.at_kw(k);
        }
        any
    }

    /// `NegatablePredicate`.
    fn negatable(&mut self, expr: Id<Expr>, not: bool, start: u32, cast: bool) -> R<Id<Expr>> {
        let k = self.expect_one_of(&[
            Kw::Between,
            Kw::In,
            Kw::Like,
            Kw::Similar,
            Kw::LikeRegex,
            Kw::Has,
        ])?;
        let e = match k {
            Kw::Between => {
                let symmetry = self.eat_one_of(&[Kw::Asymmetric, Kw::Symmetric]);
                let low = self.additive(cast)?;
                self.expect_kw(Kw::And)?;
                let high = self.additive(cast)?;
                Expr::Between {
                    expr,
                    not,
                    symmetry,
                    low,
                    high,
                }
            }
            Kw::In => Expr::In {
                expr,
                not,
                set: self.additive(cast)?,
            },
            Kw::Like | Kw::Similar | Kw::LikeRegex => {
                if k == Kw::Similar {
                    self.expect_kw(Kw::To)?;
                }
                let pattern = self.additive(cast)?;
                let tail = if k == Kw::LikeRegex {
                    Kw::Flag
                } else {
                    Kw::Escape
                };
                let escape = if self.eat_kw(tail) {
                    Some(self.additive(cast)?)
                } else {
                    None
                };
                Expr::Like {
                    expr,
                    not,
                    op: k,
                    pattern,
                    escape,
                }
            }
            _ => Expr::Has {
                expr,
                not,
                path: self.document_path()?,
            },
        };
        Ok(self.node(e, start))
    }

    /// `IsTest` (or `CastIsTest`).
    fn is_test(&mut self, cast: bool) -> R<IsTest> {
        let words = [
            Kw::Null,
            Kw::True,
            Kw::False,
            Kw::Unknown,
            Kw::Json,
            Kw::Labeled,
            Kw::Directed,
            Kw::Typed,
            Kw::Distinct,
            Kw::Source,
            Kw::Destination,
            Kw::Ancestor,
            Kw::Descendant,
        ];
        let k = self.expect_one_of(&words)?;
        Ok(match k {
            Kw::Null => IsTest::Null,
            Kw::True => IsTest::True,
            Kw::False => IsTest::False,
            Kw::Unknown => IsTest::Unknown,
            Kw::Json => {
                // ll3: IS JSON VALUE, unless VALUE starts a GQL binding `VALUE name =`.
                let kind = if self.peek() == Tok::Kw(Kw::Value)
                    && Self::is_name(self.nth(1))
                    && self.nth(2) == Tok::Punct(P::Eq)
                {
                    None
                } else {
                    self.eat_one_of(&[Kw::Value, Kw::Array, Kw::Object, Kw::Scalar])
                };
                let unique = if let Some(w) = self.eat_one_of(&[Kw::With, Kw::Without]) {
                    self.expect_kw(Kw::Unique)?;
                    self.eat_kw(Kw::Keys);
                    Some(w == Kw::With)
                } else {
                    None
                };
                IsTest::Json { kind, unique }
            }
            Kw::Labeled => IsTest::Labeled(self.label_expression()?),
            Kw::Directed => IsTest::Directed,
            Kw::Typed => IsTest::Typed(self.ty()?),
            Kw::Distinct => {
                self.expect_kw(Kw::From)?;
                IsTest::DistinctFrom(self.additive(cast)?)
            }
            w => {
                self.expect_kw(Kw::Of)?;
                IsTest::Of(w, self.additive(cast)?)
            }
        })
    }

    /// `Additive`.
    pub(crate) fn additive(&mut self, cast: bool) -> R<Id<Expr>> {
        let mut l = self.multiplicative(cast)?;
        loop {
            let op = match self.peek() {
                Tok::Punct(P::Plus) => BinaryOp::Add,
                Tok::Punct(P::Minus) => BinaryOp::Sub,
                Tok::Punct(P::PipePipe) => BinaryOp::Concat,
                _ => {
                    self.note(Exp::P(P::Plus));
                    self.note(Exp::P(P::Minus));
                    self.note(Exp::P(P::PipePipe));
                    return Ok(l);
                }
            };
            self.bump();
            let r = self.multiplicative(cast)?;
            l = self.binary(op, l, r);
        }
    }

    fn multiplicative(&mut self, cast: bool) -> R<Id<Expr>> {
        let mut l = self.unary(cast)?;
        loop {
            let op = match self.peek() {
                Tok::Punct(P::Star) => BinaryOp::Mul,
                Tok::Punct(P::Slash) => BinaryOp::Div,
                Tok::Punct(P::Percent) => BinaryOp::Mod,
                _ => {
                    self.note(Exp::P(P::Star));
                    self.note(Exp::P(P::Slash));
                    self.note(Exp::P(P::Percent));
                    return Ok(l);
                }
            };
            self.bump();
            let r = self.unary(cast)?;
            l = self.binary(op, l, r);
        }
    }

    /// `Unary ::= ('+' | '-') Unary | 'LEVEL' 'OF' Unary | Navigated` (ll2 on LEVEL OF).
    fn unary(&mut self, cast: bool) -> R<Id<Expr>> {
        let start = self.span().start;
        let op = match self.peek() {
            Tok::Punct(P::Plus) => Some(UnaryOp::Plus),
            Tok::Punct(P::Minus) => Some(UnaryOp::Minus),
            Tok::Kw(Kw::Level) if self.nth(1) == Tok::Kw(Kw::Of) => {
                self.bump();
                Some(UnaryOp::LevelOf)
            }
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            let operand = self.nest(|p| p.unary(cast))?;
            return Ok(self.node(Expr::Unary { op, operand }, start));
        }
        self.navigated(cast)
    }

    /// `Navigated ::= Postfix ('NAVIGATE' DocumentPath ('AS' Type)?)*`, with ll2 on AS: AS and a type word is the
    /// path's type, AS and a name is an alias after the expression.
    fn navigated(&mut self, cast: bool) -> R<Id<Expr>> {
        let start = self.span().start;
        let mut e = self.postfix()?;
        while self.eat_kw(Kw::Navigate) {
            let path = self.document_path()?;
            let ty = if !cast && self.peek() == Tok::Kw(Kw::As) && starts_type(self.nth(1)) {
                self.bump();
                Some(self.ty()?)
            } else {
                if !cast {
                    self.note(Exp::Kw(Kw::As));
                }
                None
            };
            e = self.node(Expr::Navigate { base: e, path, ty }, start);
        }
        Ok(e)
    }

    /// `DocumentPath`.
    pub(crate) fn document_path(&mut self) -> R<DocumentPath> {
        let start = self.span().start;
        let mode = self.eat_one_of(&[Kw::Lax, Kw::Strict]);
        let mut steps = Vec::new();
        // DocumentFirstStep
        if self.eat_p(P::Star) {
            steps.push(DocumentStep::Wildcard);
        } else if self.at_p(P::LBracket) {
            steps.push(DocumentStep::Subscript(self.document_subscript()?));
        } else {
            steps.push(DocumentStep::Member(self.ident()?));
        }
        loop {
            if self.eat_p(P::Dot) {
                if self.eat_p(P::Star) {
                    steps.push(DocumentStep::Wildcard);
                } else {
                    steps.push(DocumentStep::Member(self.ident()?));
                }
            } else if self.at_p(P::LBracket) {
                steps.push(DocumentStep::Subscript(self.document_subscript()?));
            } else {
                break;
            }
        }
        Ok(DocumentPath {
            span: self.since(start),
            mode,
            steps,
        })
    }

    /// `'[' DocumentSubscript ']'`.
    fn document_subscript(&mut self) -> R<DocumentSubscript> {
        self.expect_p(P::LBracket)?;
        let indexes = if self.eat_p(P::Star) {
            None
        } else {
            let mut v = Vec::new();
            loop {
                let a = self.additive(false)?;
                let b = if self.eat_kw(Kw::To) {
                    Some(self.additive(false)?)
                } else {
                    None
                };
                v.push((a, b));
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
            Some(v)
        };
        let filter = if self.eat_kw(Kw::Where) {
            Some(self.expr()?)
        } else {
            None
        };
        self.expect_p(P::RBracket)?;
        Ok(DocumentSubscript { indexes, filter })
    }

    /// `Postfix ::= Primary PostfixOperator* ('COLLATE' Name)?`.
    fn postfix(&mut self) -> R<Id<Expr>> {
        let start = self.span().start;
        let mut e = self.primary()?;
        loop {
            if self.eat_p(P::Dot) {
                if self.eat_p(P::Star) {
                    e = self.node(Expr::MemberStar(e), start);
                    continue;
                }
                let name = self.ident()?;
                if self.at_p(P::LParen) {
                    let call = self.call_tail(Some(e), name)?;
                    e = self.node(Expr::Call(Box::new(call)), start);
                } else {
                    e = self.node(
                        Expr::Member {
                            base: e,
                            field: name,
                        },
                        start,
                    );
                }
            } else if self.eat_p(P::LBracket) {
                let index = self.expr()?;
                self.expect_p(P::RBracket)?;
                e = self.node(Expr::Subscript { base: e, index }, start);
            } else if self.eat_kw(Kw::At) {
                let zone = if self.eat_kw(Kw::Local) {
                    None
                } else {
                    self.expect_kw(Kw::Time)?;
                    self.expect_kw(Kw::Zone)?;
                    Some(self.primary()?)
                };
                e = self.node(Expr::AtTimeZone { base: e, zone }, start);
            } else {
                break;
            }
        }
        if self.eat_kw(Kw::Collate) {
            let collation = self.name()?;
            e = self.node(Expr::Collate { base: e, collation }, start);
        }
        Ok(e)
    }

    /// `CallTail ::= '(' CallArguments? ')' CallModifier*`.
    fn call_tail(&mut self, target: Option<Id<Expr>>, name: Ident) -> R<Call> {
        self.expect_p(P::LParen)?;
        let args = if self.eat_p(P::Star) {
            CallArgs::Star
        } else if self.at_p(P::RParen) {
            CallArgs::List {
                quantifier: None,
                args: Vec::new(),
                order_by: Vec::new(),
            }
        } else {
            let quantifier = self.set_quantifier();
            let args = self.expr_list()?;
            let order_by = if self.at_kw(Kw::Order) {
                self.order_by()?
            } else {
                Vec::new()
            };
            CallArgs::List {
                quantifier,
                args,
                order_by,
            }
        };
        self.expect_p(P::RParen)?;
        let mut call = Call {
            target,
            name,
            args,
            filter: None,
            within_group: Vec::new(),
            over: None,
            respect_nulls: None,
        };
        loop {
            // ll3: FILTER ( WHERE is an aggregate filter; FILTER ( and a condition is GQL's FILTER statement.
            if self.peek() == Tok::Kw(Kw::Filter)
                && self.nth(1) == Tok::Punct(P::LParen)
                && self.nth(2) == Tok::Kw(Kw::Where)
            {
                self.bump();
                self.bump();
                self.bump();
                call.filter = Some(self.expr()?);
                self.expect_p(P::RParen)?;
            } else if self.eat_kw(Kw::Within) {
                self.expect_kw(Kw::Group)?;
                self.expect_p(P::LParen)?;
                call.within_group = self.order_by()?;
                self.expect_p(P::RParen)?;
            } else if self.eat_kw(Kw::Over) {
                call.over = Some(if self.eat_p(P::LParen) {
                    let spec = self.window_spec()?;
                    self.expect_p(P::RParen)?;
                    Over::Spec(Box::new(spec))
                } else {
                    Over::Named(self.ident()?)
                });
            } else if let Some(w) = self.eat_one_of(&[Kw::Respect, Kw::Ignore]) {
                self.expect_kw(Kw::Nulls)?;
                call.respect_nulls = Some(w == Kw::Respect);
            } else {
                self.note(Exp::Kw(Kw::Filter));
                break;
            }
        }
        Ok(call)
    }

    /// `SetQuantifier?`.
    pub(crate) fn set_quantifier(&mut self) -> Option<SetQuantifier> {
        if self.eat_kw(Kw::All) {
            Some(SetQuantifier::All)
        } else if self.eat_kw(Kw::Distinct) {
            Some(SetQuantifier::Distinct)
        } else {
            None
        }
    }

    /// `'[' (Expr (',' Expr)*)? ']'`.
    fn bracket_list(&mut self) -> R<Vec<Id<Expr>>> {
        self.expect_p(P::LBracket)?;
        if self.eat_p(P::RBracket) {
            return Ok(Vec::new());
        }
        let v = self.expr_list()?;
        self.expect_p(P::RBracket)?;
        Ok(v)
    }

    /// `'{' (Identifier ':' Expr (',' Identifier ':' Expr)*)? '}'` (also GQL's `PropertyMap`).
    pub(crate) fn field_map(&mut self) -> R<Vec<(Ident, Id<Expr>)>> {
        self.expect_p(P::LBrace)?;
        let mut v = Vec::new();
        if !self.eat_p(P::RBrace) {
            loop {
                let n = self.ident()?;
                self.expect_p(P::Colon)?;
                v.push((n, self.expr()?));
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
            self.expect_p(P::RBrace)?;
        }
        Ok(v)
    }

    /// `Primary`.
    fn primary(&mut self) -> R<Id<Expr>> {
        let start = self.span().start;
        let t = self.peek();
        let e = match t {
            Tok::String
            | Tok::NationalString
            | Tok::UnicodeString
            | Tok::BinaryString
            | Tok::Exact
            | Tok::Approx
            | Tok::Kw(Kw::True | Kw::False | Kw::Unknown | Kw::Null) => {
                Expr::Literal(self.literal()?)
            }
            Tok::Param => Expr::Param(self.parameter()?),
            Tok::Punct(P::Question) => {
                self.bump();
                Expr::Param(Param::Positional)
            }
            Tok::Punct(P::At) => {
                self.bump();
                Expr::At
            }
            Tok::Punct(P::LParen) => {
                self.bump();
                let e = self.parenthesized_expr(start)?;
                self.expect_p(P::RParen)?;
                e
            }
            Tok::Punct(P::LBracket) => Expr::List {
                keyword: false,
                items: self.bracket_list()?,
            },
            Tok::Punct(P::LBrace) => Expr::Record {
                keyword: false,
                fields: self.field_map()?,
            },
            Tok::Kw(Kw::List) => {
                self.bump();
                Expr::List {
                    keyword: true,
                    items: self.bracket_list()?,
                }
            }
            Tok::Kw(Kw::Array) => {
                self.bump();
                if self.eat_p(P::LParen) {
                    let q = self.query()?;
                    self.expect_p(P::RParen)?;
                    Expr::ArrayQuery(q)
                } else {
                    if !self.at_p(P::LBracket) {
                        return Err(self.fail());
                    }
                    Expr::Array(self.bracket_list()?)
                }
            }
            Tok::Kw(Kw::Path) => {
                self.bump();
                self.expect_p(P::LBracket)?;
                let v = self.expr_list()?;
                self.expect_p(P::RBracket)?;
                Expr::Path(v)
            }
            Tok::Kw(Kw::Record) => {
                self.bump();
                Expr::Record {
                    keyword: true,
                    fields: self.field_map()?,
                }
            }
            Tok::Kw(Kw::Row) => {
                self.bump();
                self.expect_p(P::LParen)?;
                let v = self.expr_list()?;
                self.expect_p(P::RParen)?;
                Expr::Row(v)
            }
            Tok::Kw(Kw::Case) => self.case()?,
            Tok::Kw(Kw::Cast) => {
                self.bump();
                self.expect_p(P::LParen)?;
                let expr = self.cast_operand()?;
                self.expect_kw(Kw::As)?;
                let ty = self.ty()?;
                self.expect_p(P::RParen)?;
                Expr::Cast { expr, ty }
            }
            Tok::Kw(Kw::Extract) => {
                self.bump();
                self.expect_p(P::LParen)?;
                let field = self.expect_one_of(DATETIME_FIELDS)?;
                self.expect_kw(Kw::From)?;
                let from = self.expr()?;
                self.expect_p(P::RParen)?;
                Expr::Extract { field, from }
            }
            Tok::Kw(Kw::Substring) => {
                self.bump();
                self.expect_p(P::LParen)?;
                let expr = self.expr()?;
                self.expect_kw(Kw::From)?;
                let from = self.expr()?;
                let for_ = if self.eat_kw(Kw::For) {
                    Some(self.expr()?)
                } else {
                    None
                };
                self.expect_p(P::RParen)?;
                Expr::Substring { expr, from, for_ }
            }
            Tok::Kw(Kw::Trim) => self.trim()?,
            Tok::Kw(Kw::Overlay) => {
                self.bump();
                self.expect_p(P::LParen)?;
                let expr = self.expr()?;
                self.expect_kw(Kw::Placing)?;
                let placing = self.expr()?;
                self.expect_kw(Kw::From)?;
                let from = self.expr()?;
                let for_ = if self.eat_kw(Kw::For) {
                    Some(self.expr()?)
                } else {
                    None
                };
                self.expect_p(P::RParen)?;
                Expr::Overlay {
                    expr,
                    placing,
                    from,
                    for_,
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
            Tok::Kw(k @ (Kw::Date | Kw::Time | Kw::Timestamp | Kw::Datetime | Kw::Duration)) => {
                self.bump();
                let value = if self.peek() == Tok::String {
                    Some(self.string_literal()?)
                } else {
                    self.note(Exp::String);
                    None
                };
                Expr::Typed { ty: k, value }
            }
            Tok::Kw(Kw::Interval) => {
                self.bump();
                let value = self.string_literal()?;
                let qualifier = self.interval_qualifier()?;
                Expr::Interval { value, qualifier }
            }
            Tok::Kw(Kw::Exists) => self.exists()?,
            Tok::Kw(Kw::Grouping) if self.nth(1) == Tok::Punct(P::LParen) => {
                self.bump();
                self.expect_p(P::LParen)?;
                let args = self.expr_list()?;
                self.expect_p(P::RParen)?;
                Expr::Grouping(args)
            }
            Tok::Kw(Kw::Value) => {
                self.bump();
                self.expect_p(P::LBrace)?;
                let body = self.gql_procedure_body()?;
                self.expect_p(P::RBrace)?;
                Expr::ValueBlock(Box::new(body))
            }
            Tok::Kw(Kw::Default) => {
                self.bump();
                Expr::Default
            }
            Tok::Kw(k) if super::json::is_json_function(k) => Expr::Json(self.json_function()?),
            t if Self::is_name(t) => {
                let tok = self.token();
                self.bump();
                let name = self.make_ident(tok, t);
                if self.at_p(P::LParen) {
                    let call = self.call_tail(None, name)?;
                    Expr::Call(Box::new(call))
                } else {
                    Expr::Name(name)
                }
            }
            _ => {
                self.note(Exp::Expr);
                // Name the class: the individual starts of an expression would make a long list.
                self.expected.retain(|e| {
                    !matches!(e, Exp::Name | Exp::String | Exp::Number | Exp::Param)
                        && !matches!(e, Exp::Kw(k) if matches!(k, Kw::True | Kw::False | Kw::Unknown | Kw::Null))
                });
                return Err(self.fail());
            }
        };
        Ok(self.node(e, start))
    }

    /// `ParenthesizedExpr ::= WithClause? SimpleQuery QueryRest | Expr (',' Expr)* QueryRest`, after the `(`.
    fn parenthesized_expr(&mut self, start: u32) -> R<Expr> {
        if self.starts_simple_query_or_with() {
            return Ok(Expr::Subquery(self.query()?));
        }
        let items = self.expr_list()?;
        let left_span = self.since(start + 1);
        if !self.starts_query_rest() {
            return Ok(Expr::Parenthesized(items));
        }
        let left = self.ast.push(SetExpr::Exprs(items), left_span);
        Ok(Expr::Subquery(self.query_rest(None, left, start + 1)?))
    }

    fn case(&mut self) -> R<Expr> {
        self.bump();
        let operand = if self.at_kw(Kw::When) {
            None
        } else {
            Some(self.expr()?)
        };
        let mut whens = Vec::new();
        loop {
            self.expect_kw(Kw::When)?;
            let w = self.expr()?;
            self.expect_kw(Kw::Then)?;
            let t = self.expr()?;
            whens.push((w, t));
            if !self.at_kw(Kw::When) {
                break;
            }
        }
        let else_ = if self.eat_kw(Kw::Else) {
            Some(self.expr()?)
        } else {
            None
        };
        self.expect_kw(Kw::End)?;
        Ok(Expr::Case {
            operand,
            whens,
            else_,
        })
    }

    fn trim(&mut self) -> R<Expr> {
        self.bump();
        self.expect_p(P::LParen)?;
        let e = if let Some(side) = self.eat_one_of(&[Kw::Leading, Kw::Trailing, Kw::Both]) {
            let chars = if self.at_kw(Kw::From) {
                None
            } else {
                Some(self.expr()?)
            };
            self.expect_kw(Kw::From)?;
            let from = self.expr()?;
            Expr::Trim {
                side: Some(side),
                chars,
                from,
            }
        } else {
            let first = self.expr()?;
            if self.eat_kw(Kw::From) {
                let from = self.expr()?;
                Expr::Trim {
                    side: None,
                    chars: Some(first),
                    from,
                }
            } else {
                Expr::Trim {
                    side: None,
                    chars: None,
                    from: first,
                }
            }
        };
        self.expect_p(P::RParen)?;
        Ok(e)
    }

    /// `'EXISTS' ('(' (Query | MatchStatement+) ')' | '{' (GraphPattern | GqlProcedureBody) '}')`.
    fn exists(&mut self) -> R<Expr> {
        self.bump();
        if self.eat_p(P::LParen) {
            let body = if self.at_kw(Kw::Match) {
                let mut v = Vec::new();
                while self.at_kw(Kw::Match) {
                    v.push(self.match_statement()?);
                }
                ExistsBody::Matches(v)
            } else {
                ExistsBody::Query(self.query()?)
            };
            self.expect_p(P::RParen)?;
            return Ok(Expr::Exists(body));
        }
        if !self.at_p(P::LBrace) {
            return Err(self.fail());
        }
        self.bump();
        let body = if self.starts_gql_procedure_body() {
            ExistsBody::Gql(Box::new(self.gql_procedure_body()?))
        } else {
            ExistsBody::Pattern(self.graph_pattern()?)
        };
        self.expect_p(P::RBrace)?;
        Ok(Expr::Exists(body))
    }

    /// An empty span at the current token, for nodes with no tokens of their own.
    #[allow(dead_code)]
    pub(crate) fn here(&self) -> Span {
        Span::at(self.span().start)
    }
}
