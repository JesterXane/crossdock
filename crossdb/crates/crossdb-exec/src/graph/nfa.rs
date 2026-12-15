//! A path pattern as an automaton (DB 18 decision 241): node checks, edge steps and the markers that bound
//! quantifiers, scope parenthesized paths and tell multiset alternatives apart.
//!
//! The search is always at a node. A node check tests the current node; an edge step moves along one edge to the
//! node at its other end. A quantifier `t{min,max}` keeps a counter rather than being unrolled: `Enter` starts it,
//! each iteration passes `Iter` (allowed while the count is below `max`) and `Next` (which counts it), and `Leave`
//! is allowed once the count is at least `min`. A parenthesized path is between `Open` and `Close`, where its mode
//! is checked and its `WHERE` applied. Compiled `reversed`, the automaton reads the pattern from its last element,
//! with each edge's direction flipped; the search reverses what it found.

use crossdb_ir::graph::{EdgeDir, PathMode, PathTerm};
use crossdb_ir::{ColId, ExprId, Ir};

use super::GraphDef;

/// A node or edge pattern of the automaton.
#[derive(Clone, Debug)]
pub struct Elem {
    /// The column it binds; `None` for the elements an `Expand` or `PathSearch` adds.
    pub col: Option<ColId>,
    /// Whether its column has a name: anonymous elements are not part of a match's identity.
    pub named: bool,
    pub edge: bool,
    /// The element tables (positions in the graph) whose labels match.
    pub tables: Vec<u32>,
    pub filter: Option<ExprId>,
    /// Inside a quantifier: a group variable, bound once per iteration.
    pub group: bool,
}

/// A parenthesized path of the automaton.
#[derive(Clone, Debug)]
pub struct Paren {
    pub var: Option<ColId>,
    pub mode: Option<PathMode>,
    pub filter: Option<ExprId>,
    pub group: bool,
    /// The element columns inside it: what its `WHERE` sees as bound within it.
    pub cols: Vec<ColId>,
}

/// What a state does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing: a branch or join point.
    Pass,
    /// Checks the current node against element `.0`.
    Node(usize),
    /// Moves along an edge matching element `.0`, in direction `.1` from the current node.
    Edge(usize, EdgeDir),
    /// Records that branch `.1` of multiset alternation `.0` was taken.
    Mark(u32, u32),
    /// Starts a counter for a quantifier with bounds `.0` and `.1`.
    Enter(u64, Option<u64>),
    /// Starts an iteration: allowed while the count is below the bound.
    Iter(Option<u64>),
    /// Ends an iteration and counts it. For an unbounded quantifier (`.1`), an iteration that moved along no edge
    /// is refused once the count has reached the minimum `.0`, so that node-only iterations end.
    Next(u64, bool),
    /// Leaves the quantifier: allowed once the count is at least `.0`.
    Leave(u64),
    /// Opens parenthesized path `.0`.
    Open(usize),
    /// Closes parenthesized path `.0`.
    Close(usize),
    /// The pattern matched.
    Accept,
}

#[derive(Clone, Debug)]
pub struct State {
    pub step: Step,
    pub next: Vec<usize>,
}

/// A compiled path pattern.
#[derive(Clone, Debug)]
pub struct Nfa {
    pub states: Vec<State>,
    pub start: usize,
    pub elems: Vec<Elem>,
    pub parens: Vec<Paren>,
    /// Compiled from the last element.
    pub reversed: bool,
    /// Some parenthesized path has a restrictive mode (TRAIL, ACYCLIC, SIMPLE).
    pub restrictive: bool,
}

/// The direction of an edge pattern read backwards.
pub fn flip(d: EdgeDir) -> EdgeDir {
    match d {
        EdgeDir::Right => EdgeDir::Left,
        EdgeDir::Left => EdgeDir::Right,
        EdgeDir::LeftOrUndirected => EdgeDir::UndirectedOrRight,
        EdgeDir::UndirectedOrRight => EdgeDir::LeftOrUndirected,
        other => other,
    }
}

struct Builder<'a> {
    ir: &'a Ir,
    g: &'a GraphDef,
    reversed: bool,
    nfa: Nfa,
    sites: u32,
}

impl Builder<'_> {
    fn push(&mut self, step: Step) -> usize {
        self.nfa.states.push(State {
            step,
            next: Vec::new(),
        });
        self.nfa.states.len() - 1
    }

    fn link(&mut self, from: usize, to: usize) {
        self.nfa.states[from].next.push(to);
    }

    fn elem(&mut self, e: &crossdb_ir::graph::Element, edge: bool, group: bool) -> usize {
        self.nfa.elems.push(Elem {
            col: Some(e.col),
            named: !self.ir.column(e.col).name.is_empty(),
            edge,
            tables: self.g.matching(e.labels.as_ref(), edge),
            filter: e.filter,
            group,
        });
        self.nfa.elems.len() - 1
    }

    /// Compiles `t`; returns its entry and exit states.
    fn term(&mut self, t: &PathTerm, group: bool) -> (usize, usize) {
        match t {
            PathTerm::Node(e) => {
                let i = self.elem(e, false, group);
                let s = self.push(Step::Node(i));
                (s, s)
            }
            PathTerm::Edge(e, d) => {
                let i = self.elem(e, true, group);
                let d = if self.reversed { flip(*d) } else { *d };
                let s = self.push(Step::Edge(i, d));
                (s, s)
            }
            PathTerm::Concat(ts) => {
                let order: Vec<&PathTerm> = if self.reversed {
                    ts.iter().rev().collect()
                } else {
                    ts.iter().collect()
                };
                let mut entry = None;
                let mut exit: Option<usize> = None;
                for t in order {
                    let (a, z) = self.term(t, group);
                    match exit {
                        Some(x) => self.link(x, a),
                        None => entry = Some(a),
                    }
                    exit = Some(z);
                }
                match (entry, exit) {
                    (Some(a), Some(z)) => (a, z),
                    _ => {
                        let s = self.push(Step::Pass);
                        (s, s)
                    }
                }
            }
            PathTerm::Union(ts) | PathTerm::Multiset(ts) => {
                let multiset = matches!(t, PathTerm::Multiset(_));
                let site = self.sites;
                self.sites += 1;
                let split = self.push(Step::Pass);
                let join = self.push(Step::Pass);
                for (b, t) in ts.iter().enumerate() {
                    let (a, z) = self.term(t, group);
                    if multiset {
                        let m = self.push(Step::Mark(site, b as u32));
                        self.link(split, m);
                        self.link(m, a);
                    } else {
                        self.link(split, a);
                    }
                    self.link(z, join);
                }
                (split, join)
            }
            PathTerm::Quantified { term, min, max } => {
                let enter = self.push(Step::Enter(*min, *max));
                let lp = self.push(Step::Pass);
                let iter = self.push(Step::Iter(*max));
                let (a, z) = self.term(term, true);
                let next = self.push(Step::Next(*min, max.is_none()));
                let leave = self.push(Step::Leave(*min));
                self.link(enter, lp);
                self.link(lp, iter);
                self.link(lp, leave);
                self.link(iter, a);
                self.link(z, next);
                self.link(next, lp);
                (enter, leave)
            }
            PathTerm::Paren {
                var,
                mode,
                term,
                filter,
            } => {
                let mut cols = Vec::new();
                term.cols(&mut cols);
                if mode.is_some_and(|m| m != PathMode::Walk) {
                    self.nfa.restrictive = true;
                }
                self.nfa.parens.push(Paren {
                    var: *var,
                    mode: *mode,
                    filter: *filter,
                    group,
                    cols,
                });
                let p = self.nfa.parens.len() - 1;
                let open = self.push(Step::Open(p));
                let (a, z) = self.term(term, group);
                let close = self.push(Step::Close(p));
                self.link(open, a);
                self.link(z, close);
                (open, close)
            }
        }
    }
}

impl Nfa {
    /// Compiles a path pattern's term over graph `g`, from its last element when `reversed`.
    pub fn compile(ir: &Ir, g: &GraphDef, t: &PathTerm, reversed: bool) -> Nfa {
        let mut b = Builder {
            ir,
            g,
            reversed,
            nfa: Nfa {
                states: Vec::new(),
                start: 0,
                elems: Vec::new(),
                parens: Vec::new(),
                reversed,
                restrictive: false,
            },
            sites: 0,
        };
        let (a, z) = b.term(t, false);
        let acc = b.push(Step::Accept);
        b.link(z, acc);
        b.nfa.start = a;
        b.nfa
    }

    /// The automaton of `PathSearch`: a start node, `min..max` edges with label `label` in direction `dir`, and an
    /// end node bound to `to`.
    pub fn hops(
        g: &GraphDef,
        label: Option<&str>,
        dir: EdgeDir,
        min: u64,
        max: Option<u64>,
        to: ColId,
    ) -> Nfa {
        let labels = label.map(|l| crossdb_ir::graph::LabelExpr::Name(l.to_owned()));
        let edge_tables = g.matching(labels.as_ref(), true);
        let mut nfa = Nfa {
            states: Vec::new(),
            start: 0,
            elems: vec![
                Elem {
                    col: None,
                    named: false,
                    edge: true,
                    tables: edge_tables,
                    filter: None,
                    group: true,
                },
                Elem {
                    col: Some(to),
                    named: true,
                    edge: false,
                    tables: g.matching(None, false),
                    filter: None,
                    group: false,
                },
            ],
            parens: Vec::new(),
            reversed: false,
            restrictive: false,
        };
        let mut push = |step: Step, next: Vec<usize>| {
            nfa.states.push(State { step, next });
            nfa.states.len() - 1
        };
        // 0 enter, 1 loop, 2 iter, 3 edge, 4 next, 5 leave, 6 end node, 7 accept.
        push(Step::Enter(min, max), vec![1]);
        push(Step::Pass, vec![2, 5]);
        push(Step::Iter(max), vec![3]);
        push(Step::Edge(0, dir), vec![4]);
        push(Step::Next(min, max.is_none()), vec![1]);
        push(Step::Leave(min), vec![6]);
        push(Step::Node(1), vec![7]);
        push(Step::Accept, Vec::new());
        nfa
    }

    /// The automaton of a CrossQL graph step (JAM-1057, decision 25az): a check of the start node when `start` is
    /// given, then `unit`'s hops, repeated `min..max` times when `bounds` is given, then a check of the last node
    /// when `last` is given. Its elements are, in order, `start`, each hop's edge and node, then `last`.
    pub fn steps(
        start: Option<Elem>,
        unit: Vec<StepHop>,
        bounds: Option<(u64, Option<u64>)>,
        last: Option<Elem>,
    ) -> Nfa {
        let mut nfa = Nfa {
            states: Vec::new(),
            start: 0,
            elems: Vec::new(),
            parens: Vec::new(),
            reversed: false,
            restrictive: false,
        };
        let push = |nfa: &mut Nfa, step: Step| {
            nfa.states.push(State {
                step,
                next: Vec::new(),
            });
            nfa.states.len() - 1
        };
        fn link(nfa: &mut Nfa, from: usize, to: usize) {
            nfa.states[from].next.push(to);
        }
        let entry = push(&mut nfa, Step::Pass);
        let mut exit = entry;
        if let Some(e) = start {
            nfa.elems.push(e);
            let s = {
                let i = nfa.elems.len() - 1;
                push(&mut nfa, Step::Node(i))
            };
            link(&mut nfa, exit, s);
            exit = s;
        }
        let lp = match bounds {
            Some((min, max)) => {
                let enter = push(&mut nfa, Step::Enter(min, max));
                let lp = push(&mut nfa, Step::Pass);
                let iter = push(&mut nfa, Step::Iter(max));
                link(&mut nfa, exit, enter);
                link(&mut nfa, enter, lp);
                link(&mut nfa, lp, iter);
                exit = iter;
                Some((lp, min, max))
            }
            None => None,
        };
        for h in unit {
            nfa.elems.push(h.edge);
            let e = {
                let i = nfa.elems.len() - 1;
                push(&mut nfa, Step::Edge(i, h.dir))
            };
            nfa.elems.push(h.node);
            let v = {
                let i = nfa.elems.len() - 1;
                push(&mut nfa, Step::Node(i))
            };
            link(&mut nfa, exit, e);
            link(&mut nfa, e, v);
            exit = v;
        }
        if let Some((lp, min, max)) = lp {
            let next = push(&mut nfa, Step::Next(min, max.is_none()));
            let leave = push(&mut nfa, Step::Leave(min));
            link(&mut nfa, exit, next);
            link(&mut nfa, next, lp);
            link(&mut nfa, lp, leave);
            exit = leave;
        }
        if let Some(e) = last {
            nfa.elems.push(e);
            let s = {
                let i = nfa.elems.len() - 1;
                push(&mut nfa, Step::Node(i))
            };
            link(&mut nfa, exit, s);
            exit = s;
        }
        let acc = push(&mut nfa, Step::Accept);
        link(&mut nfa, exit, acc);
        nfa.start = entry;
        nfa
    }
}

/// One hop of [`Nfa::steps`]: the edge it moves along, in direction `dir` from the current node, and the node it
/// reaches.
pub struct StepHop {
    pub edge: Elem,
    pub dir: EdgeDir,
    pub node: Elem,
}
