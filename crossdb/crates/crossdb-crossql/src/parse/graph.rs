//! Graph patterns (grammar: "Graph patterns"), shared by GQL's MATCH, CrossQL's MATCH step and SQL/PGQ's
//! GRAPH_TABLE. Arrows are single-character tokens that must touch (`^` in the grammar); a space inside an arrow is
//! CQ-SYN-0003.

use super::{Exp, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

const PATH_MODES: &[Kw] = &[Kw::Walk, Kw::Trail, Kw::Simple, Kw::Acyclic];

impl Parser<'_> {
    /// `GraphPattern`.
    pub(crate) fn graph_pattern(&mut self) -> R<Id<GraphPattern>> {
        let start = self.span().start;
        let match_mode = if self.eat_kw(Kw::Repeatable) {
            let w = self.expect_one_of(&[Kw::Element, Kw::Elements])?;
            if w == Kw::Element {
                self.eat_kw(Kw::Bindings);
            }
            Some((Kw::Repeatable, w))
        } else if self.eat_kw(Kw::Different) {
            let w =
                self.expect_one_of(&[Kw::Edge, Kw::Edges, Kw::Relationship, Kw::Relationships])?;
            if matches!(w, Kw::Edge | Kw::Relationship) {
                self.eat_kw(Kw::Bindings);
            }
            Some((Kw::Different, w))
        } else {
            None
        };
        let mut paths = vec![self.path_pattern()?];
        while self.eat_p(P::Comma) {
            paths.push(self.path_pattern()?);
        }
        let keep = if self.eat_kw(Kw::Keep) {
            Some(match self.path_prefix_opt()? {
                Some(p) => p,
                None => return Err(self.fail()),
            })
        } else {
            None
        };
        let where_ = if self.eat_kw(Kw::Where) {
            Some(self.expr()?)
        } else {
            None
        };
        Ok(self.ast.push(
            GraphPattern {
                match_mode,
                paths,
                keep,
                where_,
            },
            self.since(start),
        ))
    }

    /// `PathPattern ::= (Identifier '=')? PathPrefix? PathPatternExpression`.
    fn path_pattern(&mut self) -> R<Id<PathPattern>> {
        let start = self.span().start;
        let variable = if self.at_name() {
            let v = self.ident()?;
            self.expect_p(P::Eq)?;
            Some(v)
        } else {
            None
        };
        let prefix = self.path_prefix_opt()?;
        let expr = self.path_expression()?;
        Ok(self.ast.push(
            PathPattern {
                variable,
                prefix,
                expr,
            },
            self.since(start),
        ))
    }

    fn path_count(&mut self) -> Option<crate::span::Span> {
        if matches!(self.peek(), Tok::Exact | Tok::Param) {
            return Some(self.bump());
        }
        self.note(Exp::Number);
        self.note(Exp::Param);
        None
    }

    fn path_or_paths(&mut self) {
        self.eat_one_of(&[Kw::Path, Kw::Paths]);
    }

    /// `PathPrefix?`.
    fn path_prefix_opt(&mut self) -> R<Option<PathPrefix>> {
        let start = self.span().start;
        let mut p = PathPrefix {
            span: self.span(),
            search: None,
            shortest: false,
            count: None,
            mode: None,
            groups: false,
        };
        if let Some(m) = self.eat_one_of(PATH_MODES) {
            p.mode = Some(m);
            self.path_or_paths();
        } else if self.eat_kw(Kw::All) {
            p.search = Some(Kw::All);
            p.shortest = self.eat_kw(Kw::Shortest);
            p.mode = self.eat_one_of(PATH_MODES);
            self.path_or_paths();
        } else if self.eat_kw(Kw::Any) {
            p.search = Some(Kw::Any);
            p.shortest = self.eat_kw(Kw::Shortest);
            if !p.shortest {
                p.count = self.path_count();
            }
            p.mode = self.eat_one_of(PATH_MODES);
            self.path_or_paths();
        } else if self.eat_kw(Kw::Shortest) {
            p.search = Some(Kw::Shortest);
            p.count = self.path_count();
            p.mode = self.eat_one_of(PATH_MODES);
            self.path_or_paths();
            p.groups = self.eat_one_of(&[Kw::Group, Kw::Groups]).is_some();
        } else {
            return Ok(None);
        }
        p.span = self.since(start);
        Ok(Some(p))
    }

    fn starts_path_primary(&mut self) -> bool {
        let mut any = false;
        for p in [P::LParen, P::Minus, P::Lt, P::Tilde] {
            any |= self.at_p(p);
        }
        any
    }

    /// `PathPatternExpression ::= PathTerm ('|' (^'+' ^'|')? PathTerm)*`.
    fn path_expression(&mut self) -> R<Id<PathExpr>> {
        self.nest(|p| p.path_expression_inner())
    }

    fn path_expression_inner(&mut self) -> R<Id<PathExpr>> {
        let start = self.span().start;
        let first = self.path_term()?;
        let mut terms = vec![first];
        let mut multiset = Vec::new();
        while self.eat_p(P::Pipe) {
            let m = self.eat_touch(P::Plus)?;
            if m {
                self.expect_touch(P::Pipe)?;
            }
            multiset.push(m);
            terms.push(self.path_term()?);
        }
        if terms.len() == 1 {
            return Ok(first);
        }
        Ok(self
            .ast
            .push(PathExpr::Union { terms, multiset }, self.since(start)))
    }

    /// `PathTerm ::= PathFactor+`.
    fn path_term(&mut self) -> R<Id<PathExpr>> {
        let start = self.span().start;
        let mut v = vec![self.path_factor()?];
        while self.starts_path_primary() {
            v.push(self.path_factor()?);
        }
        if v.len() == 1 {
            return Ok(v[0]);
        }
        Ok(self.ast.push(PathExpr::Concat(v), self.since(start)))
    }

    /// `PathFactor ::= PathPrimary GraphQuantifier?`.
    fn path_factor(&mut self) -> R<Id<PathExpr>> {
        let start = self.span().start;
        let inner = self.path_primary()?;
        match self.graph_quantifier_opt()? {
            Some(quantifier) => Ok(self.ast.push(
                PathExpr::Quantified { inner, quantifier },
                self.since(start),
            )),
            None => Ok(inner),
        }
    }

    /// `GraphQuantifier?` (ll2 on `{`: a number or `,` after it is a quantifier).
    pub(crate) fn graph_quantifier_opt(&mut self) -> R<Option<GraphQuantifier>> {
        Ok(Some(match self.peek() {
            Tok::Punct(P::Star) => {
                self.bump();
                GraphQuantifier::Star
            }
            Tok::Punct(P::Plus) => {
                self.bump();
                GraphQuantifier::Plus
            }
            Tok::Punct(P::Question) => {
                self.bump();
                GraphQuantifier::Question
            }
            Tok::Punct(P::LBrace) if matches!(self.nth(1), Tok::Exact | Tok::Punct(P::Comma)) => {
                self.bump();
                let (min, comma, max) = self.bounds()?;
                self.expect_p(P::RBrace)?;
                GraphQuantifier::Bounds { min, comma, max }
            }
            _ => {
                for p in [P::Star, P::Plus, P::Question, P::LBrace] {
                    self.note(Exp::P(p));
                }
                return Ok(None);
            }
        }))
    }

    /// `PathPrimary ::= '(' ParenthesizedPathContent ')' | EdgePattern`.
    fn path_primary(&mut self) -> R<Id<PathExpr>> {
        let start = self.span().start;
        if self.eat_p(P::LParen) {
            let e = self.parenthesized_path_content()?;
            self.expect_p(P::RParen)?;
            return Ok(self.ast.push(e, self.since(start)));
        }
        let e = self.edge_pattern()?;
        Ok(self.ast.push(e, self.since(start)))
    }

    fn path_mode_opt(&mut self) -> Option<(Kw, Option<Kw>)> {
        let m = self.eat_one_of(PATH_MODES)?;
        let p = self.eat_one_of(&[Kw::Path, Kw::Paths]);
        Some((m, p))
    }

    /// `ParenthesizedPathContent`.
    fn parenthesized_path_content(&mut self) -> R<PathExpr> {
        if self.at_name() {
            let v = self.ident()?;
            if self.eat_p(P::Eq) {
                // SubpathBody
                let mode = self.path_mode_opt();
                let expr = self.path_expression()?;
                let where_ = self.where_opt()?;
                return Ok(PathExpr::Parenthesized {
                    variable: Some(v),
                    mode,
                    expr,
                    where_,
                });
            }
            return Ok(PathExpr::Node(self.node_filler(Some(v))?));
        }
        if let Some(mode) = self.path_mode_opt() {
            let expr = self.path_expression()?;
            let where_ = self.where_opt()?;
            return Ok(PathExpr::Parenthesized {
                variable: None,
                mode: Some(mode),
                expr,
                where_,
            });
        }
        if self.starts_path_primary() {
            let expr = self.path_expression()?;
            let where_ = self.where_opt()?;
            return Ok(PathExpr::Parenthesized {
                variable: None,
                mode: None,
                expr,
                where_,
            });
        }
        Ok(PathExpr::Node(self.node_filler(None)?))
    }

    fn where_opt(&mut self) -> R<Option<Id<Expr>>> {
        if self.eat_kw(Kw::Where) {
            Ok(Some(self.expr()?))
        } else {
            Ok(None)
        }
    }

    /// `NodeFillerAfterVariable ::= ((':' | 'IS') LabelExpression)? ('WHERE' Expr | PropertyMap)?`.
    fn node_filler(&mut self, variable: Option<Ident>) -> R<ElementFiller> {
        let labels = if self.eat_p(P::Colon) || self.eat_kw(Kw::Is) {
            Some(self.label_expression()?)
        } else {
            None
        };
        let mut f = ElementFiller {
            variable,
            labels,
            where_: None,
            properties: None,
        };
        if self.eat_kw(Kw::Where) {
            f.where_ = Some(self.expr()?);
        } else if self.at_p(P::LBrace) {
            f.properties = Some(self.field_map()?);
        }
        Ok(f)
    }

    /// `ElementFiller ::= Identifier? NodeFillerAfterVariable`.
    fn element_filler(&mut self) -> R<ElementFiller> {
        let v = if self.at_name() {
            Some(self.ident()?)
        } else {
            None
        };
        self.node_filler(v)
    }

    /// `[` filler `]` after an arrow's first piece, closing with `close` (touching).
    fn bracket_filler(&mut self, close: P) -> R<ElementFiller> {
        let f = self.element_filler()?;
        self.expect_p(P::RBracket)?;
        self.expect_touch(close)?;
        Ok(f)
    }

    /// `/` simplified contents `/`, closing with `close` (touching).
    fn slash_contents(&mut self, close: P) -> R<Id<Simplified>> {
        let c = self.simplified_contents()?;
        self.expect_p(P::Slash)?;
        self.expect_touch(close)?;
        Ok(c)
    }

    /// `EdgePattern`.
    fn edge_pattern(&mut self) -> R<PathExpr> {
        if self.eat_p(P::Minus) {
            if self.eat_touch(P::LBracket)? {
                let f = self.bracket_filler(P::Minus)?;
                let right = self.eat_touch(P::Gt)?;
                return Ok(PathExpr::Edge {
                    direction: if right {
                        EdgeDirection::Right
                    } else {
                        EdgeDirection::Any
                    },
                    filler: Some(f),
                });
            }
            if self.eat_touch(P::Slash)? {
                let c = self.slash_contents(P::Minus)?;
                let right = self.eat_touch(P::Gt)?;
                return Ok(PathExpr::SimplifiedEdge {
                    direction: if right {
                        EdgeDirection::Right
                    } else {
                        EdgeDirection::Any
                    },
                    contents: c,
                });
            }
            let right = self.eat_touch(P::Gt)?;
            return Ok(PathExpr::Edge {
                direction: if right {
                    EdgeDirection::Right
                } else {
                    EdgeDirection::Any
                },
                filler: None,
            });
        }
        if self.eat_p(P::Lt) {
            if self.eat_touch(P::Minus)? {
                if self.eat_touch(P::LBracket)? {
                    let f = self.bracket_filler(P::Minus)?;
                    let right = self.eat_touch(P::Gt)?;
                    return Ok(PathExpr::Edge {
                        direction: if right {
                            EdgeDirection::LeftOrRight
                        } else {
                            EdgeDirection::Left
                        },
                        filler: Some(f),
                    });
                }
                if self.eat_touch(P::Slash)? {
                    let c = self.slash_contents(P::Minus)?;
                    let right = self.eat_touch(P::Gt)?;
                    return Ok(PathExpr::SimplifiedEdge {
                        direction: if right {
                            EdgeDirection::LeftOrRight
                        } else {
                            EdgeDirection::Left
                        },
                        contents: c,
                    });
                }
                let right = self.eat_touch(P::Gt)?;
                return Ok(PathExpr::Edge {
                    direction: if right {
                        EdgeDirection::LeftOrRight
                    } else {
                        EdgeDirection::Left
                    },
                    filler: None,
                });
            }
            self.expect_touch(P::Tilde)?;
            if self.eat_touch(P::LBracket)? {
                let f = self.bracket_filler(P::Tilde)?;
                return Ok(PathExpr::Edge {
                    direction: EdgeDirection::LeftOrUndirected,
                    filler: Some(f),
                });
            }
            if self.eat_touch(P::Slash)? {
                let c = self.slash_contents(P::Tilde)?;
                return Ok(PathExpr::SimplifiedEdge {
                    direction: EdgeDirection::LeftOrUndirected,
                    contents: c,
                });
            }
            return Ok(PathExpr::Edge {
                direction: EdgeDirection::LeftOrUndirected,
                filler: None,
            });
        }
        if self.eat_p(P::Tilde) {
            if self.eat_touch(P::LBracket)? {
                let f = self.bracket_filler(P::Tilde)?;
                let right = self.eat_touch(P::Gt)?;
                return Ok(PathExpr::Edge {
                    direction: if right {
                        EdgeDirection::UndirectedOrRight
                    } else {
                        EdgeDirection::Undirected
                    },
                    filler: Some(f),
                });
            }
            if self.eat_touch(P::Slash)? {
                let c = self.slash_contents(P::Tilde)?;
                let right = self.eat_touch(P::Gt)?;
                return Ok(PathExpr::SimplifiedEdge {
                    direction: if right {
                        EdgeDirection::UndirectedOrRight
                    } else {
                        EdgeDirection::Undirected
                    },
                    contents: c,
                });
            }
            let right = self.eat_touch(P::Gt)?;
            return Ok(PathExpr::Edge {
                direction: if right {
                    EdgeDirection::UndirectedOrRight
                } else {
                    EdgeDirection::Undirected
                },
                filler: None,
            });
        }
        self.starts_path_primary();
        Err(self.fail())
    }

    /// `LabelExpression ::= LabelTerm ('|' LabelTerm)*`.
    pub(crate) fn label_expression(&mut self) -> R<Id<LabelExpr>> {
        let start = self.span().start;
        let mut v = vec![self.label_term()?];
        while self.eat_p(P::Pipe) {
            v.push(self.label_term()?);
        }
        if v.len() == 1 {
            return Ok(v[0]);
        }
        Ok(self.ast.push(LabelExpr::Or(v), self.since(start)))
    }

    fn label_term(&mut self) -> R<Id<LabelExpr>> {
        let start = self.span().start;
        let mut v = vec![self.label_factor()?];
        while self.eat_p(P::Amp) {
            v.push(self.label_factor()?);
        }
        if v.len() == 1 {
            return Ok(v[0]);
        }
        Ok(self.ast.push(LabelExpr::And(v), self.since(start)))
    }

    fn label_factor(&mut self) -> R<Id<LabelExpr>> {
        self.nest(|p| p.label_factor_inner())
    }

    fn label_factor_inner(&mut self) -> R<Id<LabelExpr>> {
        let start = self.span().start;
        let e = if self.eat_p(P::Bang) {
            LabelExpr::Not(self.label_factor()?)
        } else if self.eat_p(P::Percent) {
            LabelExpr::Wildcard
        } else if self.eat_p(P::LParen) {
            let e = self.label_expression()?;
            self.expect_p(P::RParen)?;
            return Ok(e);
        } else {
            LabelExpr::Name(self.ident()?)
        };
        Ok(self.ast.push(e, self.since(start)))
    }

    /// `SimplifiedContents ::= SimplifiedTerm ('|' (^'+' ^'|')? SimplifiedTerm)*`.
    fn simplified_contents(&mut self) -> R<Id<Simplified>> {
        self.nest(|p| p.simplified_contents_inner())
    }

    fn simplified_contents_inner(&mut self) -> R<Id<Simplified>> {
        let start = self.span().start;
        let first = self.simplified_term()?;
        let mut terms = vec![first];
        let mut multiset = Vec::new();
        while self.eat_p(P::Pipe) {
            let m = self.eat_touch(P::Plus)?;
            if m {
                self.expect_touch(P::Pipe)?;
            }
            multiset.push(m);
            terms.push(self.simplified_term()?);
        }
        if terms.len() == 1 {
            return Ok(first);
        }
        Ok(self
            .ast
            .push(Simplified::Union { terms, multiset }, self.since(start)))
    }

    fn starts_tertiary(&mut self) -> bool {
        if Self::is_name(self.peek()) {
            return true;
        }
        self.note(Exp::Name);
        let mut any = false;
        for p in [P::Lt, P::Tilde, P::Minus, P::Bang, P::LParen] {
            any |= self.at_p(p);
        }
        any
    }

    fn simplified_term(&mut self) -> R<Id<Simplified>> {
        let start = self.span().start;
        let mut v = vec![self.simplified_conjunction()?];
        while self.starts_tertiary() {
            v.push(self.simplified_conjunction()?);
        }
        if v.len() == 1 {
            return Ok(v[0]);
        }
        Ok(self.ast.push(Simplified::Concat(v), self.since(start)))
    }

    fn simplified_quantified(&mut self) -> R<Id<Simplified>> {
        let start = self.span().start;
        let t = self.simplified_tertiary()?;
        match self.graph_quantifier_opt()? {
            Some(quantifier) => Ok(self.ast.push(
                Simplified::Quantified {
                    inner: t,
                    quantifier,
                },
                self.since(start),
            )),
            None => Ok(t),
        }
    }

    fn simplified_conjunction(&mut self) -> R<Id<Simplified>> {
        let start = self.span().start;
        let mut v = vec![self.simplified_quantified()?];
        while self.eat_p(P::Amp) {
            v.push(self.simplified_quantified()?);
        }
        if v.len() == 1 {
            return Ok(v[0]);
        }
        Ok(self.ast.push(Simplified::Conjunction(v), self.since(start)))
    }

    /// `SimplifiedTertiary ::= ('<' ^'~'? | '~' | '-')? '!'? (Identifier | '(' SimplifiedContents ')') '>'?`.
    fn simplified_tertiary(&mut self) -> R<Id<Simplified>> {
        let start = self.span().start;
        let prefix = if self.eat_p(P::Lt) {
            if self.eat_touch(P::Tilde)? {
                Some(EdgeDirection::LeftOrUndirected)
            } else {
                Some(EdgeDirection::Left)
            }
        } else if self.eat_p(P::Tilde) {
            Some(EdgeDirection::Undirected)
        } else if self.eat_p(P::Minus) {
            Some(EdgeDirection::Any)
        } else {
            None
        };
        let negated = self.eat_p(P::Bang);
        let (label, group) = if self.eat_p(P::LParen) {
            let g = self.simplified_contents()?;
            self.expect_p(P::RParen)?;
            (None, Some(g))
        } else {
            (Some(self.ident()?), None)
        };
        let right = self.eat_p(P::Gt);
        Ok(self.ast.push(
            Simplified::Tertiary {
                prefix,
                negated,
                label,
                group,
                right,
            },
            self.since(start),
        ))
    }

    /// `GraphTable`.
    pub(crate) fn graph_table(&mut self) -> R<Id<GraphTable>> {
        let start = self.expect_kw(Kw::GraphTable)?.start;
        self.expect_p(P::LParen)?;
        let graph = self.graph_reference()?;
        self.expect_kw(Kw::Match)?;
        let pattern = self.graph_pattern()?;
        self.expect_kw(Kw::Columns)?;
        self.expect_p(P::LParen)?;
        let mut columns = Vec::new();
        loop {
            let e = self.expr()?;
            let a = if self.eat_kw(Kw::As) {
                Some(self.ident()?)
            } else {
                None
            };
            columns.push((e, a));
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.expect_p(P::RParen)?;
        self.expect_p(P::RParen)?;
        Ok(self.ast.push(
            GraphTable {
                graph,
                pattern,
                columns,
            },
            self.since(start),
        ))
    }
}
