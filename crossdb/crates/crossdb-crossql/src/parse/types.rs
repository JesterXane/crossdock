//! Types (grammar: "Types"). The names are syntax; DB 23 defines the type system.

use super::{Exp, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

/// The words that start a `BaseType`.
const TYPE_START: &[Kw] = &[
    Kw::Boolean,
    Kw::Bool,
    Kw::Smallint,
    Kw::Integer,
    Kw::Int,
    Kw::Bigint,
    Kw::Int8,
    Kw::Int16,
    Kw::Int32,
    Kw::Int64,
    Kw::Int128,
    Kw::Int256,
    Kw::Uint8,
    Kw::Uint16,
    Kw::Uint32,
    Kw::Uint64,
    Kw::Uint128,
    Kw::Uint256,
    Kw::Usmallint,
    Kw::Uint,
    Kw::Ubigint,
    Kw::Decimal,
    Kw::Dec,
    Kw::Numeric,
    Kw::Real,
    Kw::Double,
    Kw::Float,
    Kw::Float16,
    Kw::Float32,
    Kw::Float64,
    Kw::Float128,
    Kw::Float256,
    Kw::Character,
    Kw::Char,
    Kw::Varchar,
    Kw::Clob,
    Kw::Text,
    Kw::String,
    Kw::Binary,
    Kw::Varbinary,
    Kw::Blob,
    Kw::Bytes,
    Kw::Date,
    Kw::Time,
    Kw::Timestamp,
    Kw::Zoned,
    Kw::Local,
    Kw::Datetime,
    Kw::Interval,
    Kw::Duration,
    Kw::Uuid,
    Kw::Json,
    Kw::Document,
    Kw::Hierarchy,
    Kw::Node,
    Kw::Vertex,
    Kw::Edge,
    Kw::Relationship,
    Kw::Path,
    Kw::Row,
    Kw::Record,
    Kw::List,
    Kw::Any,
];

/// Single-word types with no arguments.
const SIMPLE: &[Kw] = &[
    Kw::Boolean,
    Kw::Bool,
    Kw::Smallint,
    Kw::Integer,
    Kw::Int,
    Kw::Bigint,
    Kw::Int8,
    Kw::Int16,
    Kw::Int32,
    Kw::Int64,
    Kw::Int128,
    Kw::Int256,
    Kw::Uint8,
    Kw::Uint16,
    Kw::Uint32,
    Kw::Uint64,
    Kw::Uint128,
    Kw::Uint256,
    Kw::Usmallint,
    Kw::Uint,
    Kw::Ubigint,
    Kw::Real,
    Kw::Float16,
    Kw::Float32,
    Kw::Float64,
    Kw::Float128,
    Kw::Float256,
    Kw::Clob,
    Kw::Text,
    Kw::Blob,
    Kw::Date,
    Kw::Datetime,
    Kw::Uuid,
    Kw::Json,
    Kw::Document,
    Kw::Hierarchy,
    Kw::Node,
    Kw::Vertex,
    Kw::Edge,
    Kw::Relationship,
    Kw::Path,
    Kw::Record,
    Kw::Any,
];

pub(crate) const DATETIME_FIELDS: &[Kw] = &[
    Kw::Year,
    Kw::Month,
    Kw::Day,
    Kw::Hour,
    Kw::Minute,
    Kw::Second,
    Kw::TimezoneHour,
    Kw::TimezoneMinute,
];

/// Whether `t` starts a type.
pub(crate) fn starts_type(t: Tok) -> bool {
    matches!(t, Tok::Kw(k) if TYPE_START.contains(&k))
}

impl Parser<'_> {
    /// `Type ::= BaseType ('ARRAY' ('[' EXACT_NUMBER ']')? | 'MULTISET')*`.
    pub(crate) fn ty(&mut self) -> R<Id<Type>> {
        self.nest(|p| p.ty_inner())
    }

    fn ty_inner(&mut self) -> R<Id<Type>> {
        let start = self.span().start;
        let base = self.base_type()?;
        let mut suffixes = Vec::new();
        loop {
            if self.eat_kw(Kw::Array) {
                if self.eat_p(P::LBracket) {
                    let n = self.exact_number()?;
                    self.expect_p(P::RBracket)?;
                    suffixes.push(Some(Some(n)));
                } else {
                    suffixes.push(Some(None));
                }
            } else if self.eat_kw(Kw::Multiset) {
                suffixes.push(None);
            } else {
                break;
            }
        }
        Ok(self.ast.push(Type { base, suffixes }, self.since(start)))
    }

    fn named(words: Vec<Kw>, args: Vec<crate::span::Span>) -> BaseType {
        BaseType::Named {
            words,
            args,
            time_zone: None,
        }
    }

    /// `'(' EXACT_NUMBER ')'`, if present.
    fn paren_number(&mut self) -> R<Option<crate::span::Span>> {
        if !self.eat_p(P::LParen) {
            return Ok(None);
        }
        let n = self.exact_number()?;
        self.expect_p(P::RParen)?;
        Ok(Some(n))
    }

    fn base_type(&mut self) -> R<BaseType> {
        let Tok::Kw(k) = self.peek() else {
            self.note(Exp::Type);
            return Err(self.fail());
        };
        if !TYPE_START.contains(&k) {
            self.note(Exp::Type);
            return Err(self.fail());
        }
        self.bump();
        if SIMPLE.contains(&k) {
            return Ok(Self::named(vec![k], Vec::new()));
        }
        Ok(match k {
            Kw::Decimal | Kw::Dec | Kw::Numeric => {
                let mut args = Vec::new();
                if self.eat_p(P::LParen) {
                    args.push(self.exact_number()?);
                    if self.eat_p(P::Comma) {
                        args.push(self.exact_number()?);
                    }
                    self.expect_p(P::RParen)?;
                }
                Self::named(vec![k], args)
            }
            Kw::Double => {
                let mut w = vec![k];
                if self.eat_kw(Kw::Precision) {
                    w.push(Kw::Precision);
                }
                Self::named(w, Vec::new())
            }
            Kw::Float => {
                let a = self.paren_number()?;
                Self::named(vec![k], a.into_iter().collect())
            }
            Kw::Character | Kw::Char | Kw::Binary => {
                if self.eat_kw(Kw::Varying) {
                    self.expect_p(P::LParen)?;
                    let n = self.exact_number()?;
                    self.expect_p(P::RParen)?;
                    Self::named(vec![k, Kw::Varying], vec![n])
                } else if self.eat_kw(Kw::Large) {
                    self.expect_kw(Kw::Object)?;
                    Self::named(vec![k, Kw::Large, Kw::Object], Vec::new())
                } else {
                    let a = self.paren_number()?;
                    Self::named(vec![k], a.into_iter().collect())
                }
            }
            Kw::Varchar | Kw::Varbinary => {
                self.expect_p(P::LParen)?;
                let n = self.exact_number()?;
                self.expect_p(P::RParen)?;
                Self::named(vec![k], vec![n])
            }
            Kw::String | Kw::Bytes => {
                let a = self.paren_number()?;
                Self::named(vec![k], a.into_iter().collect())
            }
            Kw::Time | Kw::Timestamp => {
                let a = self.paren_number()?;
                // ll2: WITH TIME ZONE vs a WITH that follows the type.
                let mut tz = None;
                if matches!(self.peek(), Tok::Kw(Kw::With | Kw::Without))
                    && self.nth(1) == Tok::Kw(Kw::Time)
                {
                    tz = Some(self.peek() == Tok::Kw(Kw::With));
                    self.bump();
                    self.bump();
                    self.expect_kw(Kw::Zone)?;
                } else {
                    self.note(Exp::Kw(Kw::With));
                    self.note(Exp::Kw(Kw::Without));
                }
                BaseType::Named {
                    words: vec![k],
                    args: a.into_iter().collect(),
                    time_zone: tz,
                }
            }
            Kw::Zoned | Kw::Local => {
                let w = self.expect_one_of(&[Kw::Datetime, Kw::Time])?;
                Self::named(vec![k, w], Vec::new())
            }
            Kw::Interval => {
                if matches!(self.peek(), Tok::Kw(f) if DATETIME_FIELDS.contains(&f)) {
                    BaseType::Interval(Some(self.interval_qualifier()?))
                } else {
                    BaseType::Interval(None)
                }
            }
            Kw::Duration => {
                self.expect_p(P::LParen)?;
                let a = self.datetime_field()?;
                self.expect_kw(Kw::To)?;
                let b = self.datetime_field()?;
                self.expect_p(P::RParen)?;
                BaseType::Duration(a, b)
            }
            Kw::Row => {
                self.expect_p(P::LParen)?;
                let mut fields = Vec::new();
                loop {
                    let n = self.ident()?;
                    let t = self.ty()?;
                    fields.push((n, t));
                    if !self.eat_p(P::Comma) {
                        break;
                    }
                }
                self.expect_p(P::RParen)?;
                BaseType::Row(fields)
            }
            Kw::List => {
                self.expect_p(P::Lt)?;
                let t = self.ty()?;
                self.expect_p(P::Gt)?;
                BaseType::List(t)
            }
            _ => unreachable!("every TYPE_START word has a branch"),
        })
    }

    /// `DatetimeField`.
    pub(crate) fn datetime_field(&mut self) -> R<Kw> {
        self.expect_one_of(DATETIME_FIELDS)
    }

    /// `IntervalQualifier ::= DatetimeField ('(' EXACT_NUMBER ')')? ('TO' DatetimeField ('(' EXACT_NUMBER ')')?)?`,
    /// with ll2 on TO: `TO` and a field ends the qualifier; `TO` and anything else is a subscript range.
    pub(crate) fn interval_qualifier(&mut self) -> R<IntervalQualifier> {
        let start = self.datetime_field()?;
        let start_precision = self.paren_number()?;
        let (mut end, mut end_precision) = (None, None);
        if self.peek() == Tok::Kw(Kw::To)
            && matches!(self.nth(1), Tok::Kw(f) if DATETIME_FIELDS.contains(&f))
        {
            self.bump();
            end = Some(self.datetime_field()?);
            end_precision = self.paren_number()?;
        } else {
            self.note(Exp::Kw(Kw::To));
        }
        Ok(IntervalQualifier {
            start,
            start_precision,
            end,
            end_precision,
        })
    }
}
