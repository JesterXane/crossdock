//! Graph patterns and graph changes (DB 37 decisions 28 and 30; wiki CrossDB-IR-Text-Format, "Graph" and "Data
//! change"). Patterns keep GQL's structure (ISO/IEC 39075:2024, "Graph pattern"); every variable is the column it
//! defines and every filter an IR expression.

use crate::id::{ColId, ExprId};

/// A GQL path mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathMode {
    Walk,
    Trail,
    Simple,
    Acyclic,
}

impl PathMode {
    pub const ALL: [PathMode; 4] = [
        PathMode::Walk,
        PathMode::Trail,
        PathMode::Simple,
        PathMode::Acyclic,
    ];

    pub fn word(self) -> &'static str {
        match self {
            PathMode::Walk => "walk",
            PathMode::Trail => "trail",
            PathMode::Simple => "simple",
            PathMode::Acyclic => "acyclic",
        }
    }

    pub fn from_word(w: &str) -> Option<PathMode> {
        PathMode::ALL.into_iter().find(|m| m.word() == w)
    }
}

/// A GQL path search prefix. A count is an `INT64` literal or a parameter (DB 37 decision 35).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Search {
    /// `all`.
    All,
    /// `any` or `any k`.
    Any(Option<ExprId>),
    /// `all-shortest`.
    AllShortest,
    /// `any-shortest`.
    AnyShortest,
    /// `shortest k`.
    Shortest(ExprId),
    /// `shortest k groups`.
    ShortestGroups(ExprId),
}

impl PathPrefix {
    /// The search's count expression, if it has one.
    pub fn count(&self) -> Option<ExprId> {
        match self.search {
            Some(Search::Any(k)) => k,
            Some(Search::Shortest(k) | Search::ShortestGroups(k)) => Some(k),
            _ => None,
        }
    }
}

/// A path pattern prefix: a search, a path mode, or both. At least one is present.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PathPrefix {
    pub search: Option<Search>,
    pub mode: Option<PathMode>,
}

/// One of GQL's seven edge directions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeDir {
    /// `-[ ]->`.
    Right,
    /// `<-[ ]-`.
    Left,
    /// `~[ ]~`.
    Undirected,
    /// `<-[ ]->`.
    LeftOrRight,
    /// `<~[ ]~`.
    LeftOrUndirected,
    /// `~[ ]~>`.
    UndirectedOrRight,
    /// `-[ ]-`.
    Any,
}

impl EdgeDir {
    pub const ALL: [EdgeDir; 7] = [
        EdgeDir::Right,
        EdgeDir::Left,
        EdgeDir::Undirected,
        EdgeDir::LeftOrRight,
        EdgeDir::LeftOrUndirected,
        EdgeDir::UndirectedOrRight,
        EdgeDir::Any,
    ];

    /// The text before and after the bracketed filler.
    pub fn delims(self) -> (&'static str, &'static str) {
        match self {
            EdgeDir::Right => ("-[", "]->"),
            EdgeDir::Left => ("<-[", "]-"),
            EdgeDir::Undirected => ("~[", "]~"),
            EdgeDir::LeftOrRight => ("<-[", "]->"),
            EdgeDir::LeftOrUndirected => ("<~[", "]~"),
            EdgeDir::UndirectedOrRight => ("~[", "]~>"),
            EdgeDir::Any => ("-[", "]-"),
        }
    }
}

/// A GQL label expression.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LabelExpr {
    Name(String),
    /// `%`: any label.
    Wildcard,
    Not(Box<LabelExpr>),
    /// Two or more conjuncts.
    And(Vec<LabelExpr>),
    /// Two or more disjuncts.
    Or(Vec<LabelExpr>),
}

/// A node or edge pattern: the column it binds, its labels and its filter.
#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    pub col: ColId,
    pub labels: Option<LabelExpr>,
    pub filter: Option<ExprId>,
}

/// A path pattern term.
#[derive(Clone, Debug, PartialEq)]
pub enum PathTerm {
    Node(Element),
    Edge(Element, EdgeDir),
    /// Two or more terms in a row. No member is a `Concat`, `Union` or `Multiset`.
    Concat(Vec<PathTerm>),
    /// `a | b`: two or more alternatives, none a `Union` or `Multiset`.
    Union(Vec<PathTerm>),
    /// `a |+| b`: two or more alternatives, none a `Union` or `Multiset`.
    Multiset(Vec<PathTerm>),
    /// `t{min,max}`, `max` of `None` meaning `inf`. The term is an `Edge` or a `Paren`.
    Quantified {
        term: Box<PathTerm>,
        min: u64,
        max: Option<u64>,
    },
    /// `[#p = ]([mode ]term[ where(e)])`.
    Paren {
        var: Option<ColId>,
        mode: Option<PathMode>,
        term: Box<PathTerm>,
        filter: Option<ExprId>,
    },
}

/// A path pattern: `[#p = ][prefix ]term`.
#[derive(Clone, Debug, PartialEq)]
pub struct PathPattern {
    pub var: Option<ColId>,
    pub prefix: Option<PathPrefix>,
    pub term: PathTerm,
}

impl PathTerm {
    /// Every column the term names (element and path variables), in printed order, repeats included.
    pub fn cols(&self, out: &mut Vec<ColId>) {
        match self {
            PathTerm::Node(e) | PathTerm::Edge(e, _) => out.push(e.col),
            PathTerm::Concat(ts) | PathTerm::Union(ts) | PathTerm::Multiset(ts) => {
                ts.iter().for_each(|t| t.cols(out))
            }
            PathTerm::Quantified { term, .. } => term.cols(out),
            PathTerm::Paren { var, term, .. } => {
                out.extend(var);
                term.cols(out);
            }
        }
    }

    /// Every expression the term holds, in printed order.
    pub fn exprs(&self, out: &mut Vec<ExprId>) {
        match self {
            PathTerm::Node(e) | PathTerm::Edge(e, _) => out.extend(e.filter),
            PathTerm::Concat(ts) | PathTerm::Union(ts) | PathTerm::Multiset(ts) => {
                ts.iter().for_each(|t| t.exprs(out))
            }
            PathTerm::Quantified { term, .. } => term.exprs(out),
            PathTerm::Paren { term, filter, .. } => {
                term.exprs(out);
                out.extend(filter);
            }
        }
    }

    /// Checks the shape rules the text form relies on.
    pub fn check(&self) -> Result<(), String> {
        match self {
            PathTerm::Node(_) | PathTerm::Edge(..) => Ok(()),
            PathTerm::Concat(ts) => {
                if ts.len() < 2 {
                    return Err("a concatenation has two or more terms".into());
                }
                for t in ts {
                    if matches!(
                        t,
                        PathTerm::Concat(_) | PathTerm::Union(_) | PathTerm::Multiset(_)
                    ) {
                        return Err(
                            "an alternation inside a concatenation needs parentheses".into()
                        );
                    }
                    t.check()?;
                }
                Ok(())
            }
            PathTerm::Union(ts) | PathTerm::Multiset(ts) => {
                if ts.len() < 2 {
                    return Err("an alternation has two or more terms".into());
                }
                for t in ts {
                    if matches!(t, PathTerm::Union(_) | PathTerm::Multiset(_)) {
                        return Err("`|` and `|+|` don't mix without parentheses".into());
                    }
                    t.check()?;
                }
                Ok(())
            }
            PathTerm::Quantified { term, min, max } => {
                if !matches!(**term, PathTerm::Edge(..) | PathTerm::Paren { .. }) {
                    return Err("a quantifier goes on an edge or a parenthesized pattern".into());
                }
                if max.is_some_and(|m| m < *min) {
                    return Err(format!(
                        "quantifier {{{min},{}}} has max below min",
                        max.unwrap_or(0)
                    ));
                }
                term.check()
            }
            PathTerm::Paren { term, .. } => term.check(),
        }
    }
}

/// `GraphChange`'s `action`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GraphAction {
    Insert,
    Set,
    Remove,
    Delete,
}

impl GraphAction {
    pub fn word(self) -> &'static str {
        match self {
            GraphAction::Insert => "insert",
            GraphAction::Set => "set",
            GraphAction::Remove => "remove",
            GraphAction::Delete => "delete",
        }
    }

    pub fn from_word(w: &str) -> Option<GraphAction> {
        [
            GraphAction::Insert,
            GraphAction::Set,
            GraphAction::Remove,
            GraphAction::Delete,
        ]
        .into_iter()
        .find(|a| a.word() == w)
    }
}

/// An element of an insert path: `(#v :A&B {p := e})`, or an edge with its direction.
#[derive(Clone, Debug, PartialEq)]
pub struct InsertElement {
    pub col: ColId,
    /// `None` for a node; `Right`, `Left` or `Undirected` for an edge.
    pub dir: Option<EdgeDir>,
    pub labels: Vec<String>,
    pub props: Vec<(String, ExprId)>,
}

/// One item of `GraphChange`'s `items`.
#[derive(Clone, Debug, PartialEq)]
pub enum GraphItem {
    /// `insert`: a node, then edge and node in turn.
    InsertPath(Vec<InsertElement>),
    /// `set`: `#v.p := e`.
    SetProperty {
        var: ColId,
        prop: String,
        value: ExprId,
    },
    /// `set`: `#v := {p := e, …}`.
    SetAll {
        var: ColId,
        props: Vec<(String, ExprId)>,
    },
    /// `set`: `#v :L`.
    SetLabel { var: ColId, label: String },
    /// `remove`: `#v.p`.
    RemoveProperty { var: ColId, prop: String },
    /// `remove`: `#v :L`.
    RemoveLabel { var: ColId, label: String },
    /// `delete`: an expression.
    Delete(ExprId),
}

impl GraphItem {
    /// The action the item belongs to.
    pub fn action(&self) -> GraphAction {
        match self {
            GraphItem::InsertPath(_) => GraphAction::Insert,
            GraphItem::SetProperty { .. }
            | GraphItem::SetAll { .. }
            | GraphItem::SetLabel { .. } => GraphAction::Set,
            GraphItem::RemoveProperty { .. } | GraphItem::RemoveLabel { .. } => GraphAction::Remove,
            GraphItem::Delete(_) => GraphAction::Delete,
        }
    }

    /// The columns the item names, in printed order.
    pub fn cols(&self, out: &mut Vec<ColId>) {
        match self {
            GraphItem::InsertPath(es) => out.extend(es.iter().map(|e| e.col)),
            GraphItem::SetProperty { var, .. }
            | GraphItem::SetAll { var, .. }
            | GraphItem::SetLabel { var, .. }
            | GraphItem::RemoveProperty { var, .. }
            | GraphItem::RemoveLabel { var, .. } => out.push(*var),
            GraphItem::Delete(_) => {}
        }
    }

    /// The expressions the item holds, in printed order.
    pub fn exprs(&self, out: &mut Vec<ExprId>) {
        match self {
            GraphItem::InsertPath(es) => {
                for e in es {
                    out.extend(e.props.iter().map(|p| p.1));
                }
            }
            GraphItem::SetProperty { value, .. } => out.push(*value),
            GraphItem::SetAll { props, .. } => out.extend(props.iter().map(|p| p.1)),
            GraphItem::Delete(e) => out.push(*e),
            _ => {}
        }
    }

    /// Checks the item's shape.
    pub fn check(&self) -> Result<(), String> {
        if let GraphItem::InsertPath(es) = self {
            if es.len() % 2 == 0 {
                return Err("an insert path is a node, then edge and node in turn".into());
            }
            for (i, e) in es.iter().enumerate() {
                let edge = i % 2 == 1;
                match e.dir {
                    None if edge => {
                        return Err("an insert path is a node, then edge and node in turn".into());
                    }
                    Some(_) if !edge => {
                        return Err("an insert path is a node, then edge and node in turn".into());
                    }
                    Some(EdgeDir::Right | EdgeDir::Left | EdgeDir::Undirected) | None => {}
                    Some(_) => {
                        return Err("an inserted edge is `-[ ]->`, `<-[ ]-` or `~[ ]~`".into());
                    }
                }
            }
        }
        Ok(())
    }
}
