//! Queries and tables (grammar: "Queries").

use super::{Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

impl Parser<'_> {
    /// Whether the current token starts a `Query`: `WITH`, `FROM`, `VALUES` or `MATCH`.
    pub(crate) fn starts_query(&mut self) -> bool {
        let mut any = false;
        for k in [Kw::With, Kw::From, Kw::Values, Kw::Match] {
            any |= self.at_kw(k);
        }
        any
    }

    /// `Query ::= WithClause? QuerySource PipeStep*`.
    pub(crate) fn query(&mut self) -> R<Id<Query>> {
        self.nest(|p| p.query_inner())
    }

    fn query_inner(&mut self) -> R<Id<Query>> {
        let start = self.span().start;
        let with = if self.eat_kw(Kw::With) {
            self.common_tables()?
        } else {
            Vec::new()
        };
        let source = self.query_source()?;
        let pipes = self.pipe_steps()?;
        Ok(self.ast.push(
            Query {
                with,
                source,
                pipes,
            },
            self.since(start),
        ))
    }

    /// `QuerySource`.
    fn query_source(&mut self) -> R<QuerySource> {
        if self.eat_kw(Kw::From) {
            return Ok(QuerySource::From(self.table_source()?));
        }
        if self.at_kw(Kw::Values) {
            self.bump();
            let mut rows = vec![self.values_row()?];
            while self.eat_p(P::Comma) {
                rows.push(self.values_row()?);
            }
            return Ok(QuerySource::Values(rows));
        }
        if self.at_kw(Kw::Match) {
            return Ok(QuerySource::Match(self.match_step()?));
        }
        Err(self.fail())
    }

    /// `ValuesRow ::= '(' ValuesItem (',' ValuesItem)* ')'`.
    fn values_row(&mut self) -> R<ValuesRow> {
        let start = self.expect_p(P::LParen)?.start;
        let mut items = Vec::new();
        loop {
            let e = self.expr()?;
            let name = if self.eat_kw(Kw::As) {
                Some(self.ident()?)
            } else {
                None
            };
            items.push((e, name));
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.expect_p(P::RParen)?;
        Ok(ValuesRow {
            span: self.since(start),
            items,
        })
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

    pub(crate) fn common_tables(&mut self) -> R<Vec<CommonTable>> {
        let mut v = vec![self.common_table()?];
        while self.eat_p(P::Comma) {
            v.push(self.common_table()?);
        }
        Ok(v)
    }

    /// `CommonTable ::= Identifier ('(' IdentifierList ')')? 'AS' '(' Query ')'`.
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
        Ok(CommonTable {
            name,
            columns,
            query,
        })
    }

    /// `FromSource ::= Name Alias? | '(' Query ')' Alias? | GraphTable Alias?`.
    pub(crate) fn table_source(&mut self) -> R<Id<TableRef>> {
        let start = self.span().start;
        let t = if self.at_p(P::LParen) {
            self.bump();
            let query = self.query()?;
            self.expect_p(P::RParen)?;
            TableRef::Derived {
                lateral: false,
                query,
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
            TableRef::Named {
                name,
                alias: self.alias()?,
            }
        } else {
            return Err(self.fail());
        };
        Ok(self.ast.push(t, self.since(start)))
    }

    /// `JoinSource ::= FromSource | 'LATERAL' '(' Query ')' Alias?`.
    pub(crate) fn join_source(&mut self) -> R<Id<TableRef>> {
        if !self.at_kw(Kw::Lateral) {
            return self.table_source();
        }
        let start = self.bump().start;
        self.expect_p(P::LParen)?;
        let query = self.query()?;
        self.expect_p(P::RParen)?;
        let alias = self.alias()?;
        Ok(self.ast.push(
            TableRef::Derived {
                lateral: true,
                query,
                alias,
            },
            self.since(start),
        ))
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

    /// `'TABLESAMPLE' Identifier '(' Expr ('PERCENT' | 'ROWS')? ')' ('REPEATABLE' '(' Expr ')')?`.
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

    /// `GroupingElement`, or `GroupItem` when `item`: a key is an `AggregateItem` there, an `Expr` here. ll2: `( )` is
    /// the empty grouping set, and `GROUPING SETS` vs the GROUPING function.
    pub(crate) fn grouping_element(&mut self, item: bool) -> R<GroupingElement> {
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
        if self.peek() == Tok::Kw(Kw::Grouping) && self.nth(1) == Tok::Kw(Kw::Sets) {
            self.bump();
            self.bump();
            self.expect_p(P::LParen)?;
            let mut v = vec![self.nest(|p| p.grouping_element(false))?];
            while self.eat_p(P::Comma) {
                v.push(self.nest(|p| p.grouping_element(false))?);
            }
            self.expect_p(P::RParen)?;
            return Ok(GroupingElement::Sets(v));
        }
        if self.peek() == Tok::Punct(P::LParen) && self.nth(1) == Tok::Punct(P::RParen) {
            self.expect_p(P::LParen)?;
            self.expect_p(P::RParen)?;
            return Ok(GroupingElement::Empty);
        }
        if item {
            return Ok(GroupingElement::Item(self.aggregate_item()?));
        }
        Ok(GroupingElement::Item(AggregateItem {
            expr: self.expr()?,
            alias: None,
            ascending: None,
            nulls_first: None,
        }))
    }

    /// `WindowSpecification`.
    pub(crate) fn window_spec(&mut self) -> R<WindowSpec> {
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

    /// `('ASC' | 'DESC')?`.
    pub(crate) fn direction(&mut self) -> Option<bool> {
        match self.eat_one_of(&[Kw::Asc, Kw::Desc]) {
            Some(Kw::Asc) => Some(true),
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
}
