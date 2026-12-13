//! Graph steps and GRAPH_TABLE (grammar: "Graphs"). MATCH binds start nodes, FOLLOW takes one hop, REACH searches
//! paths of many hops, and the graph writes become changes to the tables the graph maps. Labels and directions are
//! words, not arrows.

use super::{Exp, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

/// `name = value` pairs of a graph write.
type Properties = Vec<(Ident, Id<Expr>)>;

impl Parser<'_> {
    /// `MatchStep ::= 'MATCH' ('ON' Name)? 'NODE' Identifier NodeFilter`.
    pub(crate) fn match_step(&mut self) -> R<MatchStep> {
        let start = self.expect_kw(Kw::Match)?.start;
        let graph = if self.eat_kw(Kw::On) {
            Some(self.name()?)
        } else {
            None
        };
        self.expect_kw(Kw::Node)?;
        let node = self.ident()?;
        let filter = self.node_filter()?;
        Ok(MatchStep {
            span: self.since(start),
            graph,
            node,
            filter,
        })
    }

    /// `NodeFilter ::= ('IS' LabelExpression)? ('WHERE' Expr)?`.
    fn node_filter(&mut self) -> R<NodeFilter> {
        let labels = if self.eat_kw(Kw::Is) {
            Some(self.label_expression()?)
        } else {
            None
        };
        let where_ = self.where_opt()?;
        Ok(NodeFilter { labels, where_ })
    }

    fn where_opt(&mut self) -> R<Option<Id<Expr>>> {
        if self.eat_kw(Kw::Where) {
            Ok(Some(self.expr()?))
        } else {
            Ok(None)
        }
    }

    fn as_opt(&mut self) -> R<Option<Ident>> {
        if self.eat_kw(Kw::As) {
            Ok(Some(self.ident()?))
        } else {
            Ok(None)
        }
    }

    /// `Direction ::= 'OUT' | 'IN' | 'EITHER'`.
    fn direction_word(&mut self) -> R<Direction> {
        Ok(match self.expect_one_of(&[Kw::Out, Kw::In, Kw::Either])? {
            Kw::Out => Direction::Out,
            Kw::In => Direction::In,
            _ => Direction::Either,
        })
    }

    /// `Hop ::= Direction LabelExpression ('AS' Identifier)? ('WHERE' Expr)? 'TO' Identifier NodeFilter`.
    pub(crate) fn hop(&mut self) -> R<Hop> {
        let start = self.span().start;
        let direction = self.direction_word()?;
        let labels = self.label_expression()?;
        let edge = self.as_opt()?;
        let edge_where = self.where_opt()?;
        self.expect_kw(Kw::To)?;
        let to = self.ident()?;
        let to_filter = self.node_filter()?;
        Ok(Hop {
            span: self.since(start),
            direction,
            labels,
            edge,
            edge_where,
            to,
            to_filter,
        })
    }

    /// `ReachStep ::= 'REACH' PathSelection? PathRepetition? RepeatUnit Bounds EachFilter* 'TO' Identifier
    /// ('IS' LabelExpression)? ('AS' Identifier)? ('WHERE' Expr)?`.
    pub(crate) fn reach_step(&mut self) -> R<ReachStep> {
        let start = self.expect_kw(Kw::Reach)?.start;
        let selection = self.path_selection_opt()?;
        let repetition = self.path_repetition_opt()?;
        let unit = if self.eat_p(P::LParen) {
            let mut hops = Vec::new();
            self.expect_kw(Kw::Follow)?;
            hops.push(self.nest(|p| p.hop())?);
            while self.eat_p(P::PipeGt) {
                self.expect_kw(Kw::Follow)?;
                hops.push(self.nest(|p| p.hop())?);
            }
            self.expect_p(P::RParen)?;
            RepeatUnit::Hops(hops)
        } else {
            let direction = self.direction_word()?;
            let labels = self.label_expression()?;
            RepeatUnit::Edge { direction, labels }
        };
        let bounds = self.reach_bounds()?;
        let mut each = Vec::new();
        while self.eat_kw(Kw::Each) {
            let edge = self.expect_one_of(&[Kw::Edge, Kw::Node])? == Kw::Edge;
            let var = self.ident()?;
            self.expect_kw(Kw::Where)?;
            let where_ = self.expr()?;
            each.push(EachFilter { edge, var, where_ });
        }
        self.expect_kw(Kw::To)?;
        let to = self.ident()?;
        let to_labels = if self.eat_kw(Kw::Is) {
            Some(self.label_expression()?)
        } else {
            None
        };
        let path = self.as_opt()?;
        let where_ = self.where_opt()?;
        Ok(ReachStep {
            span: self.since(start),
            selection,
            repetition,
            unit,
            bounds,
            each,
            to,
            to_labels,
            path,
            where_,
        })
    }

    /// `Count ::= EXACT_NUMBER | PARAMETER`.
    fn count(&mut self) -> R<Count> {
        if self.peek() == Tok::Param {
            let span = self.span();
            return Ok(Count::Param(span, self.parameter()?));
        }
        Ok(Count::Number(self.exact_number()?))
    }

    fn at_count(&mut self) -> bool {
        if matches!(self.peek(), Tok::Exact | Tok::Param) {
            return true;
        }
        self.note(Exp::Number);
        self.note(Exp::Param);
        false
    }

    /// `Bounds ::= Count ('TO' Count | 'OR' 'MORE')? 'TIMES'`.
    fn reach_bounds(&mut self) -> R<Bounds> {
        let start = self.span().start;
        let min = self.count()?;
        let max = if self.eat_kw(Kw::To) {
            BoundMax::To(self.count()?)
        } else if self.eat_kw(Kw::Or) {
            self.expect_kw(Kw::More)?;
            BoundMax::OrMore
        } else {
            BoundMax::Same
        };
        self.expect_kw(Kw::Times)?;
        Ok(Bounds {
            span: self.since(start),
            min,
            max,
        })
    }

    /// `PathSelection?`.
    fn path_selection_opt(&mut self) -> R<Option<PathSelection>> {
        if self.eat_kw(Kw::All) {
            if self.eat_kw(Kw::Paths) {
                return Ok(Some(PathSelection::AllPaths));
            }
            self.expect_kw(Kw::Shortest)?;
            self.expect_kw(Kw::Paths)?;
            return Ok(Some(PathSelection::AllShortestPaths));
        }
        let any = if self.eat_kw(Kw::Any) {
            true
        } else if self.eat_kw(Kw::Shortest) {
            false
        } else {
            return Ok(None);
        };
        if self.eat_kw(Kw::Path) {
            return Ok(Some(if any {
                PathSelection::AnyPath
            } else {
                PathSelection::ShortestPath
            }));
        }
        if !self.at_count() {
            return Err(self.fail());
        }
        let n = self.count()?;
        self.expect_kw(Kw::Paths)?;
        Ok(Some(if any {
            PathSelection::AnyPaths(n)
        } else {
            PathSelection::ShortestPaths(n)
        }))
    }

    /// `PathRepetition?`.
    fn path_repetition_opt(&mut self) -> R<Option<PathRepetition>> {
        if self.eat_kw(Kw::No) {
            self.expect_kw(Kw::Repeated)?;
            return Ok(Some(
                if self.expect_one_of(&[Kw::Nodes, Kw::Edges])? == Kw::Nodes {
                    PathRepetition::NoRepeatedNodes
                } else {
                    PathRepetition::NoRepeatedEdges
                },
            ));
        }
        if self.eat_kw(Kw::Repeats) {
            self.expect_kw(Kw::Allowed)?;
            return Ok(Some(PathRepetition::RepeatsAllowed));
        }
        Ok(None)
    }

    /// `LabelExpression ::= LabelTerm ('OR' LabelTerm)*`.
    pub(crate) fn label_expression(&mut self) -> R<Id<LabelExpr>> {
        let start = self.span().start;
        let first = self.label_term()?;
        if !self.at_kw(Kw::Or) {
            return Ok(first);
        }
        let mut v = vec![first];
        while self.eat_kw(Kw::Or) {
            v.push(self.label_term()?);
        }
        Ok(self.ast.push(LabelExpr::Or(v), self.since(start)))
    }

    /// `LabelTerm ::= LabelFactor ('AND' LabelFactor)*`.
    fn label_term(&mut self) -> R<Id<LabelExpr>> {
        let start = self.span().start;
        let first = self.label_factor()?;
        if !self.at_kw(Kw::And) {
            return Ok(first);
        }
        let mut v = vec![first];
        while self.eat_kw(Kw::And) {
            v.push(self.label_factor()?);
        }
        Ok(self.ast.push(LabelExpr::And(v), self.since(start)))
    }

    /// `LabelFactor ::= 'NOT' LabelFactor | Identifier | 'ANY' 'LABEL' | '(' LabelExpression ')'`.
    fn label_factor(&mut self) -> R<Id<LabelExpr>> {
        self.nest(|p| p.label_factor_inner())
    }

    fn label_factor_inner(&mut self) -> R<Id<LabelExpr>> {
        let start = self.span().start;
        let l = if self.eat_kw(Kw::Not) {
            LabelExpr::Not(self.label_factor()?)
        } else if self.eat_kw(Kw::Any) {
            self.expect_kw(Kw::Label)?;
            LabelExpr::Any
        } else if self.eat_p(P::LParen) {
            let inner = self.label_expression()?;
            self.expect_p(P::RParen)?;
            LabelExpr::Parenthesized(inner)
        } else {
            LabelExpr::Name(self.ident()?)
        };
        Ok(self.ast.push(l, self.since(start)))
    }

    /// `GraphWriteStep`, at its first word.
    pub(crate) fn graph_write_step(&mut self) -> R<GraphWrite> {
        match self.expect_one_of(&[Kw::Add, Kw::Connect, Kw::Change, Kw::Disconnect, Kw::Remove])? {
            Kw::Add => {
                self.expect_kw(Kw::Node)?;
                Ok(GraphWrite::AddNode(self.add_node_rest()?))
            }
            Kw::Connect => {
                let from = self.ident()?;
                self.expect_kw(Kw::To)?;
                let to = self.ident()?;
                self.expect_kw(Kw::By)?;
                let label = self.ident()?;
                let table = self.in_table_opt()?;
                let properties = self.write_properties_opt()?;
                let alias = self.as_opt()?;
                Ok(GraphWrite::Connect {
                    from,
                    to,
                    label,
                    table,
                    properties,
                    alias,
                })
            }
            Kw::Change => {
                let var = self.ident()?;
                self.expect_kw(Kw::Set)?;
                let set = self.assignments()?;
                Ok(GraphWrite::Change { var, set })
            }
            Kw::Disconnect => Ok(GraphWrite::Disconnect(self.ident()?)),
            _ => {
                self.expect_kw(Kw::Node)?;
                Ok(GraphWrite::RemoveNode(self.ident()?))
            }
        }
    }

    /// `AddNodeRest ::= ('ON' Name)? Identifier 'IS' Identifier ('IN' 'TABLE' Name)? WriteProperties?`.
    pub(crate) fn add_node_rest(&mut self) -> R<AddNode> {
        let graph = if self.eat_kw(Kw::On) {
            Some(self.name()?)
        } else {
            None
        };
        let var = self.ident()?;
        self.expect_kw(Kw::Is)?;
        let label = self.ident()?;
        let table = self.in_table_opt()?;
        let properties = self.write_properties_opt()?;
        Ok(AddNode {
            graph,
            var,
            label,
            table,
            properties,
        })
    }

    /// `('IN' 'TABLE' Name)?`.
    fn in_table_opt(&mut self) -> R<Option<Name>> {
        if self.eat_kw(Kw::In) {
            self.expect_kw(Kw::Table)?;
            Ok(Some(self.name()?))
        } else {
            Ok(None)
        }
    }

    /// `WriteProperties?`: `'WITH' '(' Assignment (',' Assignment)* ')'`.
    fn write_properties_opt(&mut self) -> R<Option<Properties>> {
        if !self.eat_kw(Kw::With) {
            return Ok(None);
        }
        self.expect_p(P::LParen)?;
        let v = self.assignments()?;
        self.expect_p(P::RParen)?;
        Ok(Some(v))
    }

    /// `Assignment (',' Assignment)*`, with `Assignment ::= Identifier '=' Expr`.
    fn assignments(&mut self) -> R<Vec<(Ident, Id<Expr>)>> {
        let mut v = Vec::new();
        loop {
            let n = self.ident()?;
            self.expect_p(P::Eq)?;
            v.push((n, self.expr()?));
            if !self.eat_p(P::Comma) {
                return Ok(v);
            }
        }
    }

    /// `GraphTable ::= 'GRAPH_TABLE' '(' Name 'MATCH' 'NODE' Identifier NodeFilter PipeStep* 'COLUMNS' '(' ... ')' ')'`.
    pub(crate) fn graph_table(&mut self) -> R<Id<GraphTable>> {
        let start = self.expect_kw(Kw::GraphTable)?.start;
        self.expect_p(P::LParen)?;
        let graph = self.name()?;
        let mstart = self.expect_kw(Kw::Match)?.start;
        self.expect_kw(Kw::Node)?;
        let node = self.ident()?;
        let filter = self.node_filter()?;
        let start_step = MatchStep {
            span: self.since(mstart),
            graph: None,
            node,
            filter,
        };
        let pipes = self.nest(|p| p.pipe_steps())?;
        self.expect_kw(Kw::Columns)?;
        self.expect_p(P::LParen)?;
        let mut columns = Vec::new();
        loop {
            let e = self.expr()?;
            columns.push((e, self.as_opt()?));
            if !self.eat_p(P::Comma) {
                break;
            }
        }
        self.expect_p(P::RParen)?;
        self.expect_p(P::RParen)?;
        Ok(self.ast.push(
            GraphTable {
                graph,
                start: start_step,
                pipes,
                columns,
            },
            self.since(start),
        ))
    }
}
