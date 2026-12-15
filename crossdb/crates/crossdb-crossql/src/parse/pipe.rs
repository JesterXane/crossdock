//! Pipe steps (grammar: "Pipe steps"; GoogleSQL pipe syntax, Shute et al., PVLDB 17(12), 2024).

use super::{Exp, Fail, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

/// A row pattern exclusion's brackets, `{-` and `-}`, named in CQ-SYN-0003's message.
const EXCLUSION: &str = "a row pattern exclusion ({- and -})";

impl Parser<'_> {
    /// `PipeStep*`. An error in a step resynchronises at the next `|>`.
    pub(crate) fn pipe_steps(&mut self) -> R<Vec<Id<PipeStep>>> {
        let mut steps = Vec::new();
        while self.at_p(P::PipeGt) {
            let start = self.bump().start;
            match self.pipe_operator() {
                Ok(s) => {
                    let span = self.since(start);
                    steps.push(self.ast.push(s, span));
                }
                Err(Fail) => {
                    if !self.can_recover() {
                        return Err(Fail);
                    }
                    self.skip_to(&[], &[P::PipeGt]);
                }
            }
        }
        Ok(steps)
    }

    /// `Subpipeline ::= '(' PipeStep* ')'`.
    fn subpipeline(&mut self) -> R<Vec<Id<PipeStep>>> {
        self.expect_p(P::LParen)?;
        let v = self.nest(|p| p.pipe_steps())?;
        self.expect_p(P::RParen)?;
        Ok(v)
    }

    fn subpipelines(&mut self) -> R<Vec<Vec<Id<PipeStep>>>> {
        let mut v = vec![self.subpipeline()?];
        while self.eat_p(P::Comma) {
            v.push(self.subpipeline()?);
        }
        Ok(v)
    }

    /// The end of a step: what may follow its optional parts.
    fn at_step_end(&self) -> bool {
        matches!(
            self.peek(),
            Tok::Eof | Tok::Punct(P::Semi | P::PipeGt | P::RParen)
        )
    }

    /// `AggregateItem ::= Expr ('AS'? Identifier)? ('ASC' | 'DESC')? ('NULLS' ('FIRST' | 'LAST'))?`.
    pub(crate) fn aggregate_item(&mut self) -> R<AggregateItem> {
        let expr = self.expr()?;
        let alias = self.alias_name()?;
        let ascending = self.direction();
        let nulls_first = self.nulls_order()?;
        Ok(AggregateItem {
            expr,
            alias,
            ascending,
            nulls_first,
        })
    }

    /// `PipeSetOperation`.
    fn pipe_set_operation(&mut self, outer: Option<Kw>) -> R<PipeSetOperation> {
        let op = match self.expect_one_of(&[Kw::Union, Kw::Intersect, Kw::Except])? {
            Kw::Union => SetOp::Union,
            Kw::Intersect => SetOp::Intersect,
            _ => SetOp::Except,
        };
        let quantifier = self.set_quantifier();
        let by_name = if self.eat_kw(Kw::By) {
            self.expect_kw(Kw::Name)?;
            if self.eat_kw(Kw::On) {
                Some(self.paren_ident_list()?)
            } else {
                Some(Vec::new())
            }
        } else {
            None
        };
        let mut queries = Vec::new();
        loop {
            self.expect_p(P::LParen)?;
            queries.push(self.query()?);
            self.expect_p(P::RParen)?;
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        Ok(PipeSetOperation {
            op,
            outer,
            quantifier,
            by_name,
            queries,
        })
    }

    /// `'JOIN' JoinSource JoinSpecification?` (no specification after CROSS or NATURAL).
    fn pipe_join(&mut self, kind: JoinKind, natural: bool, outer: bool) -> R<PipeStep> {
        self.expect_kw(Kw::Join)?;
        let table = self.join_source()?;
        let spec = if kind == JoinKind::Cross || natural {
            None
        } else {
            self.join_spec()?
        };
        Ok(PipeStep::Join {
            kind,
            natural,
            outer,
            table,
            spec,
        })
    }

    fn expr_alias_list(&mut self, alias_needs_as: bool) -> R<Vec<(Id<Expr>, Option<Ident>)>> {
        let mut v = Vec::new();
        loop {
            let e = self.expr()?;
            let a = if alias_needs_as {
                if self.eat_kw(Kw::As) {
                    Some(self.ident()?)
                } else {
                    None
                }
            } else {
                self.alias_name()?
            };
            v.push((e, a));
            if !self.eat_p(P::Comma) {
                return Ok(v);
            }
        }
    }

    /// `PipeOperator`.
    fn pipe_operator(&mut self) -> R<PipeStep> {
        let t = self.peek();
        let Tok::Kw(k) = t else {
            return Err(self.pipe_operator_fail());
        };
        Ok(match k {
            Kw::Select => {
                self.bump();
                let quantifier = self.set_quantifier();
                PipeStep::Select {
                    quantifier,
                    items: self.select_list()?,
                }
            }
            Kw::Extend => {
                self.bump();
                PipeStep::Extend(self.select_list()?)
            }
            Kw::Set => self.set_step()?,
            Kw::Drop => {
                self.bump();
                PipeStep::Drop(self.ident_list()?)
            }
            Kw::Rename => self.rename_step()?,
            Kw::As => {
                self.bump();
                PipeStep::As(self.ident()?)
            }
            Kw::Where => {
                self.bump();
                PipeStep::Where(self.expr()?)
            }
            Kw::Aggregate => self.aggregate_step()?,
            Kw::Distinct => {
                self.bump();
                PipeStep::Distinct
            }
            Kw::Join => self.pipe_join(JoinKind::Inner, false, false)?,
            Kw::Inner => {
                self.bump();
                self.pipe_join(JoinKind::Inner, false, false)?
            }
            Kw::Cross => {
                self.bump();
                self.pipe_join(JoinKind::Cross, false, false)?
            }
            Kw::Natural => {
                self.bump();
                let kind = match self.eat_one_of(&[Kw::Inner, Kw::Left, Kw::Right, Kw::Full]) {
                    Some(Kw::Left) => JoinKind::Left,
                    Some(Kw::Right) => JoinKind::Right,
                    Some(Kw::Full) => JoinKind::Full,
                    _ => JoinKind::Inner,
                };
                let outer = kind != JoinKind::Inner && self.eat_kw(Kw::Outer);
                self.pipe_join(kind, true, outer)?
            }
            Kw::Right => {
                self.bump();
                let outer = self.eat_kw(Kw::Outer);
                self.pipe_join(JoinKind::Right, false, outer)?
            }
            Kw::Left | Kw::Full => {
                self.bump();
                let outer = self.eat_kw(Kw::Outer);
                if self.at_kw(Kw::Join) {
                    let kind = if k == Kw::Left {
                        JoinKind::Left
                    } else {
                        JoinKind::Full
                    };
                    self.pipe_join(kind, false, outer)?
                } else {
                    PipeStep::SetOperation(self.pipe_set_operation(Some(k))?)
                }
            }
            Kw::Union | Kw::Intersect | Kw::Except => {
                PipeStep::SetOperation(self.pipe_set_operation(None)?)
            }
            Kw::Order => PipeStep::OrderBy(self.order_by()?),
            Kw::Limit => {
                self.bump();
                let limit = self.expr()?;
                let offset = if self.eat_kw(Kw::Offset) {
                    Some(self.expr()?)
                } else {
                    None
                };
                PipeStep::Limit { limit, offset }
            }
            Kw::Versions => {
                self.bump();
                PipeStep::Versions(self.expr()?)
            }
            Kw::Tablesample => PipeStep::TableSample(self.table_sample()?),
            Kw::With => {
                self.bump();
                PipeStep::With(self.common_tables()?)
            }
            Kw::Pivot => self.pivot_step()?,
            Kw::Unpivot => self.unpivot_step()?,
            Kw::MatchRecognize => self.match_recognize_step()?,
            Kw::Optional | Kw::Match | Kw::Follow | Kw::Reach => self.graph_read_step()?,
            Kw::Use => {
                self.bump();
                PipeStep::Use(self.name()?)
            }
            Kw::Add | Kw::Connect | Kw::Change | Kw::Disconnect | Kw::Remove => {
                PipeStep::GraphWrite(self.graph_write_step()?)
            }
            Kw::Outer | Kw::Unnest => self.unnest_step()?,
            Kw::Ancestors | Kw::Descendants => self.hierarchy_step(k)?,
            Kw::Recursive => self.recursive_union_step()?,
            Kw::Assert => {
                self.bump();
                PipeStep::Assert(self.expr_list()?)
            }
            Kw::Describe => {
                self.bump();
                PipeStep::Describe
            }
            Kw::If => self.if_step()?,
            Kw::Tee => {
                self.bump();
                if self.at_p(P::LParen) {
                    PipeStep::Tee(self.subpipelines()?)
                } else {
                    PipeStep::Tee(Vec::new())
                }
            }
            Kw::Fork => {
                self.bump();
                PipeStep::Fork(self.subpipelines()?)
            }
            Kw::Finish => {
                self.bump();
                PipeStep::Finish
            }
            Kw::Create => {
                let start = self.bump().start;
                PipeStep::CreateTable(self.create_table_rest(start, true)?)
            }
            Kw::Insert | Kw::Update | Kw::Delete | Kw::Merge | Kw::Upsert => {
                PipeStep::Change(self.change_step()?)
            }
            Kw::Export => self.export_step()?,
            _ => return Err(self.pipe_operator_fail()),
        })
    }

    fn set_step(&mut self) -> R<PipeStep> {
        self.bump();
        let mut v = Vec::new();
        loop {
            let n = self.ident()?;
            self.expect_p(P::Eq)?;
            v.push((n, self.expr()?));
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        Ok(PipeStep::Set(v))
    }

    fn rename_step(&mut self) -> R<PipeStep> {
        self.bump();
        let mut v = Vec::new();
        loop {
            let a = self.ident()?;
            self.eat_kw(Kw::As);
            v.push((a, self.ident()?));
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        Ok(PipeStep::Rename(v))
    }

    fn aggregate_step(&mut self) -> R<PipeStep> {
        self.bump();
        let mut items = Vec::new();
        if !self.at_kw(Kw::Group) && !self.at_step_end() {
            items.push(self.aggregate_item()?);
            while self.eat_p(P::Comma) {
                items.push(self.aggregate_item()?);
            }
        }
        let (group_by, and_order) = if self.eat_kw(Kw::Group) {
            let and_order = if self.eat_kw(Kw::And) {
                self.expect_kw(Kw::Order)?;
                true
            } else {
                false
            };
            self.expect_kw(Kw::By)?;
            let mut v = vec![self.grouping_element(true)?];
            while self.eat_p(P::Comma) {
                v.push(self.grouping_element(true)?);
            }
            (v, and_order)
        } else {
            (Vec::new(), false)
        };
        Ok(PipeStep::Aggregate {
            items,
            group_by,
            and_order,
        })
    }

    fn pivot_step(&mut self) -> R<PipeStep> {
        self.bump();
        self.expect_p(P::LParen)?;
        let aggregates = self.expr_alias_list(true)?;
        self.expect_kw(Kw::For)?;
        let for_ = self.additive(false)?;
        self.expect_kw(Kw::In)?;
        self.expect_p(P::LParen)?;
        let values = self.expr_alias_list(true)?;
        self.expect_p(P::RParen)?;
        self.expect_p(P::RParen)?;
        Ok(PipeStep::Pivot {
            aggregates,
            for_,
            values,
            alias: self.alias()?,
        })
    }

    fn unpivot_step(&mut self) -> R<PipeStep> {
        self.bump();
        let include_nulls = match self.eat_one_of(&[Kw::Include, Kw::Exclude]) {
            Some(w) => {
                self.expect_kw(Kw::Nulls)?;
                Some(w == Kw::Include)
            }
            None => None,
        };
        self.expect_p(P::LParen)?;
        let columns = if self.at_p(P::LParen) {
            self.paren_ident_list()?
        } else {
            vec![self.ident()?]
        };
        self.expect_kw(Kw::For)?;
        let name = self.ident()?;
        self.expect_kw(Kw::In)?;
        self.expect_p(P::LParen)?;
        let mut sources = Vec::new();
        loop {
            let columns = if self.at_p(P::LParen) {
                self.paren_ident_list()?
            } else {
                vec![self.ident()?]
            };
            let label = if self.eat_kw(Kw::As) {
                Some(self.literal()?)
            } else {
                None
            };
            sources.push(UnpivotSource { columns, label });
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.expect_p(P::RParen)?;
        self.expect_p(P::RParen)?;
        Ok(PipeStep::Unpivot {
            include_nulls,
            columns,
            name,
            sources,
            alias: self.alias()?,
        })
    }

    fn match_recognize_step(&mut self) -> R<PipeStep> {
        self.bump();
        self.expect_p(P::LParen)?;
        let spec = self.row_pattern_recognition()?;
        self.expect_p(P::RParen)?;
        Ok(PipeStep::MatchRecognize {
            spec: Box::new(spec),
            alias: self.alias()?,
        })
    }

    fn graph_read_step(&mut self) -> R<PipeStep> {
        let optional = self.eat_kw(Kw::Optional);
        Ok(if self.at_kw(Kw::Match) {
            PipeStep::Match {
                optional,
                step: self.match_step()?,
            }
        } else if self.eat_kw(Kw::Follow) {
            PipeStep::Follow {
                optional,
                hop: self.hop()?,
            }
        } else if self.at_kw(Kw::Reach) {
            PipeStep::Reach {
                optional,
                step: Box::new(self.reach_step()?),
            }
        } else {
            return Err(self.fail());
        })
    }

    fn unnest_step(&mut self) -> R<PipeStep> {
        let outer = self.eat_kw(Kw::Outer);
        self.expect_kw(Kw::Unnest)?;
        let expr = self.expr()?;
        self.expect_kw(Kw::As)?;
        let alias = self.ident()?;
        let ordinality = if self.eat_kw(Kw::With) {
            self.expect_kw(Kw::Ordinality)?;
            self.expect_kw(Kw::As)?;
            Some(self.ident()?)
        } else {
            None
        };
        Ok(PipeStep::Unnest {
            outer,
            expr,
            alias,
            ordinality,
        })
    }

    fn hierarchy_step(&mut self, k: Kw) -> R<PipeStep> {
        self.bump();
        self.expect_kw(Kw::Of)?;
        let of = self.expr()?;
        let inclusive = self.eat_kw(Kw::Inclusive);
        self.expect_kw(Kw::As)?;
        let alias = self.ident()?;
        let depth_alias = if self.eat_kw(Kw::With) {
            self.expect_kw(Kw::Depth)?;
            self.expect_kw(Kw::As)?;
            Some(self.ident()?)
        } else {
            None
        };
        let max_depth = if self.eat_kw(Kw::Max) {
            self.expect_kw(Kw::Depth)?;
            Some(self.expr()?)
        } else {
            None
        };
        Ok(PipeStep::Hierarchy {
            ancestors: k == Kw::Ancestors,
            of,
            inclusive,
            alias,
            depth_alias,
            max_depth,
        })
    }

    fn recursive_union_step(&mut self) -> R<PipeStep> {
        self.bump();
        self.expect_kw(Kw::Union)?;
        let Some(quantifier) = self.set_quantifier() else {
            return Err(self.fail());
        };
        let by_name = if self.eat_kw(Kw::By) {
            self.expect_kw(Kw::Name)?;
            true
        } else {
            false
        };
        self.expect_p(P::LParen)?;
        let body = if self.at_p(P::PipeGt) || self.at_p(P::RParen) {
            RecursiveBody::Steps(self.pipe_steps()?)
        } else {
            RecursiveBody::Query(self.query()?)
        };
        self.expect_p(P::RParen)?;
        let alias = if self.eat_kw(Kw::As) {
            Some(self.ident()?)
        } else {
            None
        };
        Ok(PipeStep::RecursiveUnion {
            quantifier,
            by_name,
            body,
            alias,
        })
    }

    fn if_step(&mut self) -> R<PipeStep> {
        self.bump();
        let mut branches = Vec::new();
        let c = self.expr()?;
        self.expect_kw(Kw::Then)?;
        branches.push((c, self.subpipeline()?));
        while self.eat_kw(Kw::Elseif) {
            let c = self.expr()?;
            self.expect_kw(Kw::Then)?;
            branches.push((c, self.subpipeline()?));
        }
        let else_ = if self.eat_kw(Kw::Else) {
            Some(self.subpipeline()?)
        } else {
            None
        };
        Ok(PipeStep::If { branches, else_ })
    }

    fn export_step(&mut self) -> R<PipeStep> {
        self.bump();
        self.expect_kw(Kw::Data)?;
        self.expect_kw(Kw::To)?;
        let to = match self.peek() {
            Tok::String => ExportTarget::String(self.literal()?),
            Tok::Param => ExportTarget::Param(self.parameter()?),
            Tok::Punct(P::Question) => {
                self.bump();
                ExportTarget::Param(Param::Positional)
            }
            _ => {
                self.note(Exp::String);
                self.note(Exp::Param);
                self.note(Exp::P(P::Question));
                return Err(self.fail());
            }
        };
        self.expect_kw(Kw::Format)?;
        let format = if self.at_kw(Kw::Json) {
            let t = self.token();
            self.bump();
            self.make_ident(t, Tok::Ident)
        } else {
            self.ident()?
        };
        let overwrite = self.eat_kw(Kw::Overwrite);
        let compression = if self.eat_kw(Kw::Compression) {
            Some(self.ident()?)
        } else {
            None
        };
        Ok(PipeStep::ExportData {
            to,
            format,
            overwrite,
            compression,
        })
    }

    /// The error for a token that starts no pipe operator: named as a class.
    fn pipe_operator_fail(&mut self) -> Fail {
        self.expected.clear();
        self.note(Exp::Kw(Kw::Select));
        self.note(Exp::Kw(Kw::Where));
        self.note(Exp::Kw(Kw::Aggregate));
        self.note(Exp::Kw(Kw::Join));
        self.note(Exp::Kw(Kw::Order));
        self.note(Exp::Kw(Kw::Limit));
        self.note(Exp::Kw(Kw::Match));
        self.fail_with_class("a pipe operator")
    }

    /// Every word a pipe step starts with, for "did you mean" on a misspelt step (decision 25ax).
    const STEP_STARTS: &'static [Kw] = &[
        Kw::Select,
        Kw::Extend,
        Kw::Set,
        Kw::Drop,
        Kw::Rename,
        Kw::As,
        Kw::Where,
        Kw::Aggregate,
        Kw::Distinct,
        Kw::Join,
        Kw::Inner,
        Kw::Cross,
        Kw::Natural,
        Kw::Left,
        Kw::Right,
        Kw::Full,
        Kw::Union,
        Kw::Intersect,
        Kw::Except,
        Kw::Order,
        Kw::Limit,
        Kw::Tablesample,
        Kw::With,
        Kw::Pivot,
        Kw::Unpivot,
        Kw::MatchRecognize,
        Kw::Optional,
        Kw::Match,
        Kw::Follow,
        Kw::Reach,
        Kw::Use,
        Kw::Add,
        Kw::Connect,
        Kw::Change,
        Kw::Disconnect,
        Kw::Remove,
        Kw::Outer,
        Kw::Unnest,
        Kw::Ancestors,
        Kw::Descendants,
        Kw::Recursive,
        Kw::Assert,
        Kw::Describe,
        Kw::If,
        Kw::Tee,
        Kw::Fork,
        Kw::Finish,
        Kw::Create,
        Kw::Insert,
        Kw::Update,
        Kw::Delete,
        Kw::Merge,
        Kw::Upsert,
        Kw::Export,
    ];

    /// A failure whose expected set is summarised as `class`, the few most common starts listed in the hint.
    fn fail_with_class(&mut self, class: &str) -> Fail {
        let examples: Vec<String> = self
            .expected
            .iter()
            .filter_map(|e| match e {
                Exp::Kw(k) => Some(k.text().to_string()),
                _ => None,
            })
            .collect();
        self.expected.clear();
        let before = self.diags.len();
        let f = self.fail();
        if self.diags.len() > before
            && let Some(d) = self.diags.last_mut()
            && let Some(found) = d.message.strip_prefix("unexpected ")
        {
            d.message = format!("expected {class}, found {found}");
            if d.suggestion.is_none() {
                let word = d.span.text(self.src);
                d.suggestion = crate::suggest::closest(word, Self::STEP_STARTS.iter().copied())
                    .map(|k| k.text().to_string());
            }
            d.expected = vec![class.to_string()];
            if d.hint.is_none() && !examples.is_empty() {
                d.hint = Some(format!("pipe operators include {}", examples.join(", ")));
            }
        }
        f
    }

    /// `RowPatternRecognition`.
    fn row_pattern_recognition(&mut self) -> R<RowPatternRecognition> {
        let partition_by = if self.eat_kw(Kw::Partition) {
            self.expect_kw(Kw::By)?;
            self.expr_list()?
        } else {
            Vec::new()
        };
        let order_by = if self.at_kw(Kw::Order) {
            self.order_by()?
        } else {
            Vec::new()
        };
        let mut measures = Vec::new();
        if self.eat_kw(Kw::Measures) {
            loop {
                let e = self.expr()?;
                self.expect_kw(Kw::As)?;
                measures.push((e, self.ident()?));
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
        }
        let rows_per_match = if self.eat_kw(Kw::One) {
            self.expect_kw(Kw::Row)?;
            self.expect_kw(Kw::Per)?;
            self.expect_kw(Kw::Match)?;
            Some(RowsPerMatch::One)
        } else if self.eat_kw(Kw::All) {
            self.expect_kw(Kw::Rows)?;
            self.expect_kw(Kw::Per)?;
            self.expect_kw(Kw::Match)?;
            let w = if let Some(w) = self.eat_one_of(&[Kw::Show, Kw::Omit]) {
                self.expect_kw(Kw::Empty)?;
                self.expect_kw(Kw::Matches)?;
                Some(w)
            } else if self.eat_kw(Kw::With) {
                self.expect_kw(Kw::Unmatched)?;
                self.expect_kw(Kw::Rows)?;
                Some(Kw::With)
            } else {
                None
            };
            Some(RowsPerMatch::All(w))
        } else {
            None
        };
        let after_match = if self.eat_kw(Kw::After) {
            self.expect_kw(Kw::Match)?;
            self.expect_kw(Kw::Skip)?;
            if self.eat_kw(Kw::Past) {
                self.expect_kw(Kw::Last)?;
                self.expect_kw(Kw::Row)?;
                Some(AfterMatchSkip::PastLastRow)
            } else {
                self.expect_kw(Kw::To)?;
                // ll2: NEXT ROW, FIRST x, LAST x vs a variable named next, first or last.
                if self.peek() == Tok::Kw(Kw::Next) && self.nth(1) == Tok::Kw(Kw::Row) {
                    self.bump();
                    self.bump();
                    Some(AfterMatchSkip::ToNextRow)
                } else {
                    let position = if matches!(self.peek(), Tok::Kw(Kw::First | Kw::Last))
                        && Self::is_name(self.nth(1))
                    {
                        let Tok::Kw(k) = self.peek() else {
                            unreachable!()
                        };
                        self.bump();
                        Some(k)
                    } else {
                        None
                    };
                    Some(AfterMatchSkip::To {
                        position,
                        variable: self.ident()?,
                    })
                }
            }
        } else {
            None
        };
        let mode = self.eat_one_of(&[Kw::Initial, Kw::Seek]);
        self.expect_kw(Kw::Pattern)?;
        self.expect_p(P::LParen)?;
        let pattern = self.row_pattern()?;
        self.expect_p(P::RParen)?;
        let mut subsets = Vec::new();
        if self.eat_kw(Kw::Subset) {
            loop {
                let n = self.ident()?;
                self.expect_p(P::Eq)?;
                subsets.push((n, self.paren_ident_list()?));
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
        }
        self.expect_kw(Kw::Define)?;
        let mut define = Vec::new();
        loop {
            let n = self.ident()?;
            self.expect_kw(Kw::As)?;
            define.push((n, self.expr()?));
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        Ok(RowPatternRecognition {
            partition_by,
            order_by,
            measures,
            rows_per_match,
            after_match,
            mode,
            pattern,
            subsets,
            define,
        })
    }

    fn starts_row_item(&mut self) -> bool {
        if Self::is_name(self.peek()) {
            return true;
        }
        self.note(Exp::Name);
        let mut any = false;
        for p in [
            P::Dollar,
            P::Caret,
            P::LParen,
            P::Star,
            P::Plus,
            P::Question,
            P::LBrace,
        ] {
            any |= self.at_p(p);
        }
        any | self.at_kw(Kw::Permute)
    }

    /// `RowPattern ::= RowPatternItem+ ('|' RowPatternItem+)*`.
    fn row_pattern(&mut self) -> R<RowPattern> {
        self.nest(|p| p.row_pattern_inner())
    }

    fn row_pattern_inner(&mut self) -> R<RowPattern> {
        let start = self.span().start;
        let mut alternatives = Vec::new();
        loop {
            let mut items = vec![self.row_pattern_item()?];
            while self.starts_row_item() {
                items.push(self.row_pattern_item()?);
            }
            alternatives.push(items);
            if !self.eat_p(P::Pipe) {
                break;
            }
        }
        Ok(RowPattern {
            span: self.since(start),
            alternatives,
        })
    }

    fn row_pattern_item(&mut self) -> R<RowPatternItem> {
        let t = self.peek();
        if Self::is_name(t) {
            return Ok(RowPatternItem::Variable(self.ident()?));
        }
        let span = self.span();
        Ok(match t {
            Tok::Punct(P::Dollar) => {
                self.bump();
                RowPatternItem::End(span)
            }
            Tok::Punct(P::Caret) => {
                self.bump();
                RowPatternItem::Start(span)
            }
            Tok::Punct(P::LParen) => {
                self.bump();
                let inner = if self.at_p(P::RParen) {
                    None
                } else {
                    Some(self.row_pattern()?)
                };
                self.expect_p(P::RParen)?;
                RowPatternItem::Group(inner)
            }
            Tok::Kw(Kw::Permute) => {
                self.bump();
                self.expect_p(P::LParen)?;
                let mut v = vec![self.row_pattern()?];
                while self.eat_p(P::Comma) {
                    v.push(self.row_pattern()?);
                }
                self.expect_p(P::RParen)?;
                RowPatternItem::Permute(v)
            }
            Tok::Punct(p @ (P::Star | P::Plus | P::Question)) => {
                self.bump();
                RowPatternItem::Quantifier(span, p.text().chars().next().unwrap_or('*'))
            }
            Tok::Punct(P::LBrace) => {
                self.bump();
                if self.eat_touch_in(P::Minus, EXCLUSION)? {
                    let inner = self.row_pattern()?;
                    self.expect_p(P::Minus)?;
                    self.expect_touch(P::RBrace, EXCLUSION)?;
                    RowPatternItem::Exclusion(inner)
                } else {
                    let (min, comma, max) = self.bounds()?;
                    self.expect_p(P::RBrace)?;
                    RowPatternItem::Bounds {
                        span: self.since(span.start),
                        min,
                        comma,
                        max,
                    }
                }
            }
            _ => {
                self.starts_row_item();
                return Err(self.fail());
            }
        })
    }

    /// `EXACT_NUMBER (',' EXACT_NUMBER?)? | ',' EXACT_NUMBER`, inside braces.
    #[allow(clippy::type_complexity)]
    pub(crate) fn bounds(
        &mut self,
    ) -> R<(Option<crate::span::Span>, bool, Option<crate::span::Span>)> {
        if self.eat_p(P::Comma) {
            let max = self.exact_number()?;
            return Ok((None, true, Some(max)));
        }
        let min = self.exact_number()?;
        if self.eat_p(P::Comma) {
            let max = if self.peek() == Tok::Exact {
                Some(self.bump())
            } else {
                self.note(Exp::Number);
                None
            };
            return Ok((Some(min), true, max));
        }
        Ok((Some(min), false, None))
    }
}
