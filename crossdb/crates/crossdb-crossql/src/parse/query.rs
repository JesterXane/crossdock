//! Queries and tables (grammar: "Queries").

use super::{Exp, Fail, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

/// What `( ... )` in FROM turned out to be.
enum ParenTable {
    Query(Id<Query>),
    Table(Id<TableRef>),
}

impl Parser<'_> {
    pub(crate) fn starts_query(&mut self) -> bool {
        self.at_p(P::LParen) | self.starts_simple_query_or_with()
    }

    /// `WithClause? SimpleQuery`'s first tokens.
    pub(crate) fn starts_simple_query_or_with(&mut self) -> bool {
        let mut any = false;
        for k in [Kw::With, Kw::Select, Kw::From, Kw::Values, Kw::Table] {
            any |= self.at_kw(k);
        }
        any
    }

    pub(crate) fn starts_query_rest(&mut self) -> bool {
        let mut any = false;
        for k in [
            Kw::Intersect,
            Kw::Union,
            Kw::Except,
            Kw::Order,
            Kw::Limit,
            Kw::Offset,
            Kw::Skip,
            Kw::Fetch,
        ] {
            any |= self.at_kw(k);
        }
        any | self.at_p(P::PipeGt)
    }

    /// `Query ::= WithClause? QueryPrimary QueryRest`.
    pub(crate) fn query(&mut self) -> R<Id<Query>> {
        let start = self.span().start;
        let with = if self.at_kw(Kw::With) {
            Some(self.with_clause()?)
        } else {
            None
        };
        let left = self.query_primary()?;
        self.query_rest(with, left, start)
    }

    /// `QueryPrimary ::= SimpleQuery | '(' Query ')'`.
    fn query_primary(&mut self) -> R<Id<SetExpr>> {
        let start = self.span().start;
        if self.eat_p(P::LParen) {
            let q = self.nest(|p| p.query())?;
            self.expect_p(P::RParen)?;
            return Ok(self.ast.push(SetExpr::Nested(q), self.since(start)));
        }
        self.simple_query()
    }

    /// `SimpleQuery ::= SelectQuery | FromClause | ValuesQuery | 'TABLE' Name`.
    pub(crate) fn simple_query(&mut self) -> R<Id<SetExpr>> {
        let start = self.span().start;
        let e = if self.at_kw(Kw::Select) {
            SetExpr::Select(self.select_query()?)
        } else if self.at_kw(Kw::From) {
            SetExpr::From(self.table_list()?)
        } else if self.eat_kw(Kw::Values) {
            SetExpr::Values(self.expr_list()?)
        } else if self.eat_kw(Kw::Table) {
            SetExpr::Table(self.name()?)
        } else {
            return Err(self.fail());
        };
        Ok(self.ast.push(e, self.since(start)))
    }

    /// `QueryRest ::= IntersectPart* UnionPart* QueryTail`, applied to `left`.
    pub(crate) fn query_rest(
        &mut self,
        with: Option<With>,
        left: Id<SetExpr>,
        start: u32,
    ) -> R<Id<Query>> {
        let mut body = self.intersect_parts(left, start)?;
        loop {
            let op = if self.eat_kw(Kw::Union) {
                SetOp::Union
            } else if self.eat_kw(Kw::Except) {
                SetOp::Except
            } else {
                break;
            };
            let quantifier = self.set_quantifier();
            let corresponding = self.corresponding()?;
            let rstart = self.span().start;
            let r = self.query_primary()?;
            let right = self.intersect_parts(r, rstart)?;
            body = self.ast.push(
                SetExpr::SetOp {
                    op,
                    quantifier,
                    corresponding,
                    left: body,
                    right,
                },
                self.since(start),
            );
        }
        self.query_tail(with, body, start)
    }

    fn intersect_parts(&mut self, mut left: Id<SetExpr>, start: u32) -> R<Id<SetExpr>> {
        while self.eat_kw(Kw::Intersect) {
            let quantifier = self.set_quantifier();
            let corresponding = self.corresponding()?;
            let right = self.query_primary()?;
            left = self.ast.push(
                SetExpr::SetOp {
                    op: SetOp::Intersect,
                    quantifier,
                    corresponding,
                    left,
                    right,
                },
                self.since(start),
            );
        }
        Ok(left)
    }

    /// `QueryTail ::= OrderByClause? PagingClause? PipeStep*`.
    fn query_tail(&mut self, with: Option<With>, body: Id<SetExpr>, start: u32) -> R<Id<Query>> {
        let order_by = if self.at_kw(Kw::Order) {
            self.order_by()?
        } else {
            Vec::new()
        };
        let paging = self.paging_opt()?;
        let pipes = self.pipe_steps()?;
        Ok(self.ast.push(
            Query {
                with,
                body,
                order_by,
                paging,
                pipes,
            },
            self.since(start),
        ))
    }

    /// `Corresponding?`.
    pub(crate) fn corresponding(&mut self) -> R<Option<Corresponding>> {
        if self.eat_kw(Kw::By) {
            self.expect_kw(Kw::Name)?;
            let on = if self.eat_kw(Kw::On) {
                self.paren_ident_list()?
            } else {
                Vec::new()
            };
            return Ok(Some(Corresponding::ByName { on }));
        }
        let strict = self.eat_kw(Kw::Strict);
        if strict || self.at_kw(Kw::Corresponding) {
            self.expect_kw(Kw::Corresponding)?;
            let by = if self.eat_kw(Kw::By) {
                self.paren_ident_list()?
            } else {
                Vec::new()
            };
            return Ok(Some(Corresponding::Corresponding { strict, by }));
        }
        Ok(None)
    }

    /// Runs one clause of a SELECT query; on an error, resynchronises at the next clause.
    fn clause<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<Option<T>> {
        match f(self) {
            Ok(v) => Ok(Some(v)),
            Err(Fail) => {
                self.recover_clause()?;
                Ok(None)
            }
        }
    }

    /// `SelectQuery`.
    fn select_query(&mut self) -> R<Id<SelectQuery>> {
        let start = self.expect_kw(Kw::Select)?.start;
        let quantifier = self.set_quantifier();
        let items = self.clause(|p| p.select_list())?.unwrap_or_default();
        let from = if self.at_kw(Kw::From) {
            self.clause(|p| p.table_list())?.unwrap_or_default()
        } else {
            Vec::new()
        };
        let where_ = if self.at_kw(Kw::Where) {
            self.clause(|p| {
                p.bump();
                p.expr()
            })?
        } else {
            None
        };
        let group_by = if self.at_kw(Kw::Group) {
            self.clause(|p| p.group_by())?
        } else {
            None
        };
        let having = if self.at_kw(Kw::Having) {
            self.clause(|p| {
                p.bump();
                p.expr()
            })?
        } else {
            None
        };
        let windows = if self.at_kw(Kw::Window) {
            self.clause(|p| p.window_clause())?.unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(self.ast.push(
            SelectQuery {
                quantifier,
                items,
                from,
                where_,
                group_by,
                having,
                windows,
            },
            self.since(start),
        ))
    }

    /// `SelectList ::= SelectItem (',' SelectItem)*`.
    pub(crate) fn select_list(&mut self) -> R<Vec<SelectItem>> {
        let mut v = vec![self.select_item()?];
        while self.eat_p(P::Comma) {
            v.push(self.select_item()?);
        }
        Ok(v)
    }

    /// `SelectItem ::= '*' | Expr ('AS'? Identifier)?`.
    fn select_item(&mut self) -> R<SelectItem> {
        if self.at_p(P::Star) {
            return Ok(SelectItem::Star(self.bump()));
        }
        let expr = self.expr()?;
        let alias = self.alias_name()?;
        Ok(SelectItem::Expr { expr, alias })
    }

    /// `('AS'? Identifier)?`.
    pub(crate) fn alias_name(&mut self) -> R<Option<Ident>> {
        if self.eat_kw(Kw::As) {
            return Ok(Some(self.ident()?));
        }
        if self.at_name() {
            return Ok(Some(self.ident()?));
        }
        Ok(None)
    }

    /// `WithClause`.
    pub(crate) fn with_clause(&mut self) -> R<With> {
        let start = self.expect_kw(Kw::With)?.start;
        let recursive = self.eat_kw(Kw::Recursive);
        let tables = self.common_tables()?;
        Ok(With {
            span: self.since(start),
            recursive,
            tables,
        })
    }

    pub(crate) fn common_tables(&mut self) -> R<Vec<CommonTable>> {
        let mut v = vec![self.common_table()?];
        while self.eat_p(P::Comma) {
            v.push(self.common_table()?);
        }
        Ok(v)
    }

    /// `CommonTable`.
    fn common_table(&mut self) -> R<CommonTable> {
        let name = self.ident()?;
        let columns = if self.at_p(P::LParen) {
            self.paren_ident_list()?
        } else {
            Vec::new()
        };
        self.expect_kw(Kw::As)?;
        self.expect_p(P::LParen)?;
        let query = self.query()?;
        self.expect_p(P::RParen)?;
        let search = if self.eat_kw(Kw::Search) {
            let depth_first = self.expect_one_of(&[Kw::Depth, Kw::Breadth])? == Kw::Depth;
            self.expect_kw(Kw::First)?;
            self.expect_kw(Kw::By)?;
            let by = self.ident_list()?;
            self.expect_kw(Kw::Set)?;
            let set = self.ident()?;
            Some(SearchClause {
                depth_first,
                by,
                set,
            })
        } else {
            None
        };
        let cycle = if self.eat_kw(Kw::Cycle) {
            let columns = self.ident_list()?;
            self.expect_kw(Kw::Set)?;
            let set = self.ident()?;
            let values = if self.eat_kw(Kw::To) {
                let a = self.literal()?;
                self.expect_kw(Kw::Default)?;
                let b = self.literal()?;
                Some((a, b))
            } else {
                None
            };
            self.expect_kw(Kw::Using)?;
            let using = self.ident()?;
            Some(CycleClause {
                columns,
                set,
                values,
                using,
            })
        } else {
            None
        };
        Ok(CommonTable {
            name,
            columns,
            query,
            search,
            cycle,
        })
    }

    /// `FromClause ::= 'FROM' TableReference (',' TableReference)*`.
    pub(crate) fn table_list(&mut self) -> R<Vec<Id<TableRef>>> {
        self.expect_kw(Kw::From)?;
        let mut v = vec![self.table_reference()?];
        while self.eat_p(P::Comma) {
            v.push(self.table_reference()?);
        }
        Ok(v)
    }

    /// `TableReference ::= TablePrimary JoinPart*`.
    fn table_reference(&mut self) -> R<Id<TableRef>> {
        let start = self.span().start;
        let t = self.table_primary()?;
        self.join_parts(t, start)
    }

    fn join_parts(&mut self, mut left: Id<TableRef>, start: u32) -> R<Id<TableRef>> {
        loop {
            let (kind, natural, outer) = if self.eat_kw(Kw::Cross) {
                (JoinKind::Cross, false, false)
            } else if self.eat_kw(Kw::Natural) {
                let (k, o) = self.join_type()?.unwrap_or((JoinKind::Inner, false));
                (k, true, o)
            } else if let Some((k, o)) = self.join_type()? {
                (k, false, o)
            } else if self.at_kw(Kw::Join) {
                (JoinKind::Inner, false, false)
            } else {
                return Ok(left);
            };
            self.expect_kw(Kw::Join)?;
            let right = self.table_primary()?;
            let spec = if kind == JoinKind::Cross || natural {
                None
            } else {
                self.join_spec()?
            };
            left = self.ast.push(
                TableRef::Join {
                    left,
                    kind,
                    natural,
                    outer,
                    right,
                    spec,
                },
                self.since(start),
            );
        }
    }

    /// `JoinType?`: the kind and whether `OUTER` was written.
    pub(crate) fn join_type(&mut self) -> R<Option<(JoinKind, bool)>> {
        if self.eat_kw(Kw::Inner) {
            return Ok(Some((JoinKind::Inner, false)));
        }
        let kind = if self.eat_kw(Kw::Left) {
            JoinKind::Left
        } else if self.eat_kw(Kw::Right) {
            JoinKind::Right
        } else if self.eat_kw(Kw::Full) {
            JoinKind::Full
        } else {
            return Ok(None);
        };
        let outer = self.eat_kw(Kw::Outer);
        Ok(Some((kind, outer)))
    }

    /// `JoinSpecification?`.
    pub(crate) fn join_spec(&mut self) -> R<Option<JoinSpec>> {
        if self.eat_kw(Kw::On) {
            return Ok(Some(JoinSpec::On(self.expr()?)));
        }
        if self.eat_kw(Kw::Using) {
            let columns = self.paren_ident_list()?;
            let alias = if self.eat_kw(Kw::As) {
                Some(self.ident()?)
            } else {
                None
            };
            return Ok(Some(JoinSpec::Using { columns, alias }));
        }
        Ok(None)
    }

    /// `TablePrimary`.
    pub(crate) fn table_primary(&mut self) -> R<Id<TableRef>> {
        let start = self.span().start;
        let lateral = self.eat_kw(Kw::Lateral);
        if lateral || self.at_p(P::LParen) {
            self.expect_p(P::LParen)?;
            let inner = self.nest(|p| p.parenthesized_table())?;
            self.expect_p(P::RParen)?;
            let alias = self.alias()?;
            let t = match inner {
                ParenTable::Query(query) => TableRef::Derived {
                    lateral,
                    query,
                    alias,
                },
                ParenTable::Table(inner) => TableRef::Parenthesized { inner, alias },
            };
            return Ok(self.ast.push(t, self.since(start)));
        }
        self.table_primary_unparenthesized(start)
    }

    /// `TablePrimaryUnparenthesized` (the LATERAL form is handled by [`Self::table_primary`]).
    fn table_primary_unparenthesized(&mut self, start: u32) -> R<Id<TableRef>> {
        let t = if self.eat_kw(Kw::Unnest) {
            self.expect_p(P::LParen)?;
            let exprs = self.expr_list()?;
            self.expect_p(P::RParen)?;
            let ordinality = if self.eat_kw(Kw::With) {
                self.expect_kw(Kw::Ordinality)?;
                true
            } else {
                false
            };
            TableRef::Unnest {
                exprs,
                ordinality,
                alias: self.alias()?,
            }
        } else if self.at_kw(Kw::JsonTable) {
            let table = self.json_table()?;
            TableRef::JsonTable {
                table,
                alias: self.alias()?,
            }
        } else if self.at_kw(Kw::GraphTable) {
            let table = self.graph_table()?;
            TableRef::GraphTable {
                table,
                alias: self.alias()?,
            }
        } else if self.at_name() {
            let name = self.name()?;
            let alias = self.alias()?;
            let sample = if self.at_kw(Kw::Tablesample) {
                Some(self.table_sample()?)
            } else {
                None
            };
            TableRef::Named {
                name,
                alias,
                sample,
            }
        } else {
            return Err(self.fail());
        };
        Ok(self.ast.push(t, self.since(start)))
    }

    /// `ParenthesizedTable`, after its `(`.
    fn parenthesized_table(&mut self) -> R<ParenTable> {
        let start = self.span().start;
        if self.starts_simple_query_or_with() {
            let with = if self.at_kw(Kw::With) {
                Some(self.with_clause()?)
            } else {
                None
            };
            let left = self.simple_query()?;
            return Ok(ParenTable::Query(self.query_rest(with, left, start)?));
        }
        if self.eat_p(P::LParen) {
            let inner = self.nest(|p| p.parenthesized_table())?;
            self.expect_p(P::RParen)?;
            // ParenthesizedTail: more of a query, or an alias and joins.
            if self.starts_query_rest() {
                let span = self.since(start);
                let left = match inner {
                    ParenTable::Query(q) => self.ast.push(SetExpr::Nested(q), span),
                    ParenTable::Table(t) => self.ast.push(SetExpr::From(vec![t]), span),
                };
                return Ok(ParenTable::Query(self.query_rest(None, left, start)?));
            }
            let alias = self.alias()?;
            let base = match inner {
                ParenTable::Query(query) => TableRef::Derived {
                    lateral: false,
                    query,
                    alias,
                },
                ParenTable::Table(inner) => TableRef::Parenthesized { inner, alias },
            };
            let base = self.ast.push(base, self.since(start));
            return Ok(ParenTable::Table(self.join_parts(base, start)?));
        }
        let t = if self.eat_kw(Kw::Lateral) {
            self.expect_p(P::LParen)?;
            let inner = self.nest(|p| p.parenthesized_table())?;
            self.expect_p(P::RParen)?;
            let alias = self.alias()?;
            let t = match inner {
                ParenTable::Query(query) => TableRef::Derived {
                    lateral: true,
                    query,
                    alias,
                },
                ParenTable::Table(inner) => TableRef::Parenthesized { inner, alias },
            };
            self.ast.push(t, self.since(start))
        } else {
            self.table_primary_unparenthesized(start)?
        };
        Ok(ParenTable::Table(self.join_parts(t, start)?))
    }

    /// `Alias?`.
    pub(crate) fn alias(&mut self) -> R<Option<Alias>> {
        let Some(name) = self.alias_name()? else {
            return Ok(None);
        };
        let columns = if self.at_p(P::LParen) {
            self.paren_ident_list()?
        } else {
            Vec::new()
        };
        Ok(Some(Alias { name, columns }))
    }

    /// `TableSample`.
    pub(crate) fn table_sample(&mut self) -> R<TableSample> {
        self.expect_kw(Kw::Tablesample)?;
        let method = self.ident()?;
        self.expect_p(P::LParen)?;
        let size = self.expr()?;
        let unit = self.eat_one_of(&[Kw::Percent, Kw::Rows]);
        self.expect_p(P::RParen)?;
        let repeatable = if self.eat_kw(Kw::Repeatable) {
            self.expect_p(P::LParen)?;
            let e = self.expr()?;
            self.expect_p(P::RParen)?;
            Some(e)
        } else {
            None
        };
        Ok(TableSample {
            method,
            size,
            unit,
            repeatable,
        })
    }

    /// `GroupByClause`.
    pub(crate) fn group_by(&mut self) -> R<GroupBy> {
        self.expect_kw(Kw::Group)?;
        self.expect_kw(Kw::By)?;
        let quantifier = self.set_quantifier();
        let mut elements = vec![self.grouping_element()?];
        while self.eat_p(P::Comma) {
            elements.push(self.grouping_element()?);
        }
        Ok(GroupBy {
            quantifier,
            elements,
        })
    }

    fn grouping_element(&mut self) -> R<GroupingElement> {
        if self.eat_kw(Kw::Rollup) {
            self.expect_p(P::LParen)?;
            let v = self.expr_list()?;
            self.expect_p(P::RParen)?;
            return Ok(GroupingElement::Rollup(v));
        }
        if self.eat_kw(Kw::Cube) {
            self.expect_p(P::LParen)?;
            let v = self.expr_list()?;
            self.expect_p(P::RParen)?;
            return Ok(GroupingElement::Cube(v));
        }
        if self.eat_kw(Kw::Grouping) {
            self.expect_kw(Kw::Sets)?;
            self.expect_p(P::LParen)?;
            let mut v = vec![self.nest(|p| p.grouping_element())?];
            while self.eat_p(P::Comma) {
                v.push(self.nest(|p| p.grouping_element())?);
            }
            self.expect_p(P::RParen)?;
            return Ok(GroupingElement::Sets(v));
        }
        if self.peek() == Tok::Punct(P::LParen) && self.nth(1) == Tok::Punct(P::RParen) {
            self.expect_p(P::LParen)?;
            self.expect_p(P::RParen)?;
            return Ok(GroupingElement::Empty);
        }
        Ok(GroupingElement::Expr(self.expr()?))
    }

    /// `WindowClause`.
    fn window_clause(&mut self) -> R<Vec<WindowDefinition>> {
        self.expect_kw(Kw::Window)?;
        let mut v = Vec::new();
        loop {
            let name = self.ident()?;
            self.expect_kw(Kw::As)?;
            self.expect_p(P::LParen)?;
            let spec = self.window_spec()?;
            self.expect_p(P::RParen)?;
            v.push(WindowDefinition { name, spec });
            if !self.eat_p(P::Comma) {
                return Ok(v);
            }
        }
    }

    /// `WindowSpecification`.
    pub(crate) fn window_spec(&mut self) -> R<WindowSpec> {
        let base = if self.at_name() {
            Some(self.ident()?)
        } else {
            None
        };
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
        let frame = if let Some(units) = self.eat_one_of(&[Kw::Rows, Kw::Range, Kw::Groups]) {
            let (start, end) = if self.eat_kw(Kw::Between) {
                let a = self.frame_bound()?;
                self.expect_kw(Kw::And)?;
                let b = self.frame_bound()?;
                (a, Some(b))
            } else {
                (self.frame_bound()?, None)
            };
            let exclude = if self.eat_kw(Kw::Exclude) {
                let k = self.expect_one_of(&[Kw::Current, Kw::Group, Kw::Ties, Kw::No])?;
                match k {
                    Kw::Current => {
                        self.expect_kw(Kw::Row)?;
                    }
                    Kw::No => {
                        self.expect_kw(Kw::Others)?;
                    }
                    _ => {}
                }
                Some(k)
            } else {
                None
            };
            Some(Frame {
                units,
                start,
                end,
                exclude,
            })
        } else {
            None
        };
        Ok(WindowSpec {
            base,
            partition_by,
            order_by,
            frame,
        })
    }

    /// `FrameBound` (ll2 on CURRENT ROW).
    fn frame_bound(&mut self) -> R<FrameBound> {
        if self.eat_kw(Kw::Unbounded) {
            return Ok(
                if self.expect_one_of(&[Kw::Preceding, Kw::Following])? == Kw::Preceding {
                    FrameBound::UnboundedPreceding
                } else {
                    FrameBound::UnboundedFollowing
                },
            );
        }
        if self.peek() == Tok::Kw(Kw::Current) && self.nth(1) == Tok::Kw(Kw::Row) {
            self.bump();
            self.bump();
            return Ok(FrameBound::CurrentRow);
        }
        let e = self.additive(false)?;
        Ok(
            if self.expect_one_of(&[Kw::Preceding, Kw::Following])? == Kw::Preceding {
                FrameBound::Preceding(e)
            } else {
                FrameBound::Following(e)
            },
        )
    }

    /// `OrderByClause`.
    pub(crate) fn order_by(&mut self) -> R<Vec<SortSpec>> {
        self.expect_kw(Kw::Order)?;
        self.expect_kw(Kw::By)?;
        self.sort_specs()
    }

    pub(crate) fn sort_specs(&mut self) -> R<Vec<SortSpec>> {
        let mut v = vec![self.sort_spec()?];
        while self.eat_p(P::Comma) {
            v.push(self.sort_spec()?);
        }
        Ok(v)
    }

    fn sort_spec(&mut self) -> R<SortSpec> {
        let expr = self.expr()?;
        let ascending = self.direction();
        let nulls_first = self.nulls_order()?;
        Ok(SortSpec {
            expr,
            ascending,
            nulls_first,
        })
    }

    /// `('ASC' | 'ASCENDING' | 'DESC' | 'DESCENDING')?`.
    pub(crate) fn direction(&mut self) -> Option<bool> {
        match self.eat_one_of(&[Kw::Asc, Kw::Ascending, Kw::Desc, Kw::Descending]) {
            Some(Kw::Asc | Kw::Ascending) => Some(true),
            Some(_) => Some(false),
            None => None,
        }
    }

    /// `('NULLS' ('FIRST' | 'LAST'))?`.
    pub(crate) fn nulls_order(&mut self) -> R<Option<bool>> {
        if self.eat_kw(Kw::Nulls) {
            return Ok(Some(
                self.expect_one_of(&[Kw::First, Kw::Last])? == Kw::First,
            ));
        }
        Ok(None)
    }

    /// `PagingClause?`.
    fn paging_opt(&mut self) -> R<Option<Paging>> {
        if self.eat_kw(Kw::Limit) {
            let limit = self.expr()?;
            let offset = if self.eat_kw(Kw::Offset) {
                Some(self.expr()?)
            } else {
                None
            };
            return Ok(Some(Paging::Limit { limit, offset }));
        }
        if self.eat_kw(Kw::Offset) || self.eat_kw(Kw::Skip) {
            let offset = self.expr()?;
            self.eat_one_of(&[Kw::Row, Kw::Rows]);
            let fetch = if self.at_kw(Kw::Fetch) {
                Some(self.fetch()?)
            } else {
                None
            };
            return Ok(Some(Paging::Offset { offset, fetch }));
        }
        if self.at_kw(Kw::Fetch) {
            return Ok(Some(Paging::Fetch(self.fetch()?)));
        }
        Ok(None)
    }

    /// `FetchClause` (ll2 on FetchCount: ROW ONLY / ROW WITH have no count).
    fn fetch(&mut self) -> R<Fetch> {
        self.expect_kw(Kw::Fetch)?;
        self.expect_one_of(&[Kw::First, Kw::Next])?;
        let no_count = matches!(self.peek(), Tok::Kw(Kw::Row | Kw::Rows))
            && matches!(self.nth(1), Tok::Kw(Kw::Only | Kw::With));
        let count = if no_count { None } else { Some(self.expr()?) };
        self.expect_one_of(&[Kw::Row, Kw::Rows])?;
        let with_ties = if self.eat_kw(Kw::With) {
            self.expect_kw(Kw::Ties)?;
            true
        } else {
            self.expect_kw(Kw::Only)?;
            false
        };
        Ok(Fetch { count, with_ties })
    }

    /// A placeholder so expected sets after a query can name what may end it.
    #[allow(dead_code)]
    pub(crate) fn note_query_end(&mut self) {
        self.note(Exp::EndOfStatement);
    }
}
