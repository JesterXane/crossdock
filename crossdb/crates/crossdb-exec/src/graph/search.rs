//! Running a path pattern's automaton from start nodes (DB 18 decision 241).
//!
//! The search is breadth-first by path length: each level takes every walk waiting at an edge step one edge
//! further, through the edge tables' adjacency, then follows the steps that move along no edge until each walk
//! waits at an edge step again or the pattern matched. So matches come out shortest first, which is what the
//! selective prefixes (`ANY`, `SHORTEST`) select from.
//!
//! Path modes prune as the walk grows: a path pattern's own mode, DIFFERENT EDGES (no edge twice in a path), and
//! the mode of each parenthesized path still open. When no mode applies and a selective prefix is given, walks
//! may repeat elements without end, so the search keeps, for each walk state that decides what can follow, only as
//! many walks as the selector can use (decision notes on JAM-745).

use std::collections::{BTreeSet, HashMap, HashSet};

use crossdb_ir::ColId;
use crossdb_ir::graph::{EdgeDir, PathMode};

use super::nfa::{Nfa, Step};
use super::{ElemRef, GraphDef, PlanGraphs};
use crate::error::Result;
use crate::source::AdjDir;

/// One event of a walk: an element bound, a parenthesized path opened or closed (with the path position of the node
/// it was at), or a multiset alternative taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ev {
    Node(usize, ElemRef),
    Edge(usize, ElemRef),
    Open(usize, usize),
    Close(usize, usize),
    Mark(u32, u32),
}

/// A match of one path pattern: its path (node, edge, node, …) and its events, in the pattern's order.
#[derive(Clone, Debug)]
pub struct Found {
    pub path: Vec<ElemRef>,
    pub trace: Vec<Ev>,
}

impl Found {
    /// The number of edges on the path.
    pub fn edges(&self) -> usize {
        self.path.len() / 2
    }

    pub fn ends(&self) -> (ElemRef, ElemRef) {
        (self.path[0], self.path[self.path.len() - 1])
    }
}

/// What the search asks of its caller: the filters, and the cancel check.
pub trait Checks {
    /// Whether element `elem`'s filter holds when it is bound to `at`, after the walk's events `trace`.
    fn element(&self, nfa: &Nfa, elem: usize, at: ElemRef, trace: &[Ev]) -> Result<bool>;
    /// Whether parenthesized path `p`'s filter holds; its events start at `trace[from]`.
    fn paren(&self, nfa: &Nfa, p: usize, trace: &[Ev], from: usize) -> Result<bool>;
    fn cancel(&self) -> Result<()>;
    /// The element a column already holds before the pattern binds it (a correlated `MATCH`'s input column):
    /// `Some(None)` when it holds NULL or an element of no graph here, which nothing matches.
    fn fixed(&self, col: ColId) -> Option<Option<ElemRef>> {
        let _ = col;
        None
    }
}

/// How many walks the search keeps for each walk state, when no mode prunes (see the module notes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// At most this many (`ANY k`, `ANY SHORTEST`, `SHORTEST k`).
    Visits(u64),
    /// Every walk of the first length that reaches it (`ALL SHORTEST`).
    FirstLevel,
    /// Every walk of the first this many lengths that reach it (`SHORTEST k GROUPS`).
    Levels(u64),
}

/// A path pattern's selection: by `(start, end)` pair, which of its matches are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sel {
    All,
    Any(u64),
    AnyShortest,
    AllShortest,
    Shortest(u64),
    Groups(u64),
}

impl Sel {
    /// The walk limit that keeps every match this selection can keep.
    pub fn limit(self) -> Option<Limit> {
        match self {
            Sel::All => None,
            Sel::Any(k) | Sel::Shortest(k) => Some(Limit::Visits(k)),
            Sel::AnyShortest => Some(Limit::Visits(1)),
            Sel::AllShortest => Some(Limit::FirstLevel),
            Sel::Groups(k) => Some(Limit::Levels(k)),
        }
    }
}

/// The search of one path pattern.
pub struct Search<'a> {
    pub nfa: &'a Nfa,
    pub g: &'a GraphDef,
    pub graphs: &'a PlanGraphs,
    pub checks: &'a dyn Checks,
    /// The path pattern's own mode.
    pub mode: Option<PathMode>,
    /// DIFFERENT EDGES: no edge twice in the path.
    pub different_edges: bool,
    /// Set when no mode prunes and the selection is selective.
    pub limit: Option<Limit>,
}

#[derive(Clone, Debug)]
struct Walk {
    state: usize,
    path: Vec<ElemRef>,
    trace: Vec<Ev>,
    /// Each open quantifier: its count, the path length when its iteration started, and the count past which an
    /// unbounded quantifier's count no longer changes what can follow (its minimum).
    counters: Vec<(u64, usize, Option<u64>)>,
    /// Each open parenthesized path: its index, its first path position and its first event.
    opens: Vec<(usize, usize, usize)>,
}

/// An open parenthesized path's part of a walk key: its index, the latest binding of each column inside it, and for
/// a restrictive mode the elements it holds.
type OpenKey = (usize, Vec<(ColId, ElemRef)>, Vec<ElemRef>);

/// What decides how a walk can go on: the key of the walk limit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    state: usize,
    node: ElemRef,
    counters: Vec<(u64, bool)>,
    singles: Vec<(ColId, ElemRef)>,
    opens: Vec<OpenKey>,
    marks: Vec<(u32, u32)>,
}

/// The adjacency directions an edge pattern's direction reads. Graphs over tables are directed, so `~[ ]~` reads none.
fn dirs(d: EdgeDir) -> &'static [AdjDir] {
    match d {
        EdgeDir::Right | EdgeDir::UndirectedOrRight => &[AdjDir::Out],
        EdgeDir::Left | EdgeDir::LeftOrUndirected => &[AdjDir::In],
        EdgeDir::Undirected => &[],
        EdgeDir::LeftOrRight | EdgeDir::Any => &[AdjDir::Out, AdjDir::In],
    }
}

/// Whether a path (node, edge, node, …) satisfies a path mode. Each mode is kept by every prefix of a path that
/// keeps it, so checking as the path grows prunes exactly.
pub fn mode_ok(mode: PathMode, path: &[ElemRef]) -> bool {
    fn distinct(xs: impl Iterator<Item = ElemRef>) -> bool {
        let mut seen = HashSet::new();
        xs.into_iter().all(|x| seen.insert(x))
    }
    match mode {
        PathMode::Walk => true,
        PathMode::Trail => distinct(path.iter().skip(1).step_by(2).copied()),
        PathMode::Acyclic => distinct(path.iter().step_by(2).copied()),
        PathMode::Simple => {
            let nodes: Vec<ElemRef> = path.iter().step_by(2).copied().collect();
            let n = nodes.len();
            distinct(nodes[1..].iter().copied())
                && distinct(nodes[..n.saturating_sub(1)].iter().copied())
        }
    }
}

impl Search<'_> {
    /// The last binding of singleton column `col` in `trace`.
    fn bound(&self, trace: &[Ev], col: ColId) -> Option<ElemRef> {
        trace.iter().rev().find_map(|ev| match ev {
            Ev::Node(e, r) | Ev::Edge(e, r) => {
                let el = &self.nfa.elems[*e];
                (!el.group && el.col == Some(col)).then_some(*r)
            }
            _ => None,
        })
    }

    /// Whether element `e` may bind `at`: its tables, a singleton's earlier binding, and its filter.
    fn binds(&self, e: usize, at: ElemRef, trace: &[Ev]) -> Result<bool> {
        let el = &self.nfa.elems[e];
        if !el.tables.contains(&at.table) {
            return Ok(false);
        }
        if !el.group
            && let Some(c) = el.col
        {
            if let Some(f) = self.checks.fixed(c)
                && f != Some(at)
            {
                return Ok(false);
            }
            if let Some(prev) = self.bound(trace, c)
                && prev != at
            {
                return Ok(false);
            }
        }
        if el.filter.is_some() {
            return self.checks.element(self.nfa, e, at, trace);
        }
        Ok(true)
    }

    /// Whether a walk's path keeps every mode in force.
    fn modes_ok(&self, w: &Walk) -> bool {
        if let Some(m) = self.mode
            && !mode_ok(m, &w.path)
        {
            return false;
        }
        if self.different_edges && !mode_ok(PathMode::Trail, &w.path) {
            return false;
        }
        w.opens
            .iter()
            .all(|(p, at, _)| match self.nfa.parens[*p].mode {
                Some(m) => mode_ok(m, &w.path[*at..]),
                None => true,
            })
    }

    /// Follows the steps that move along no edge, from `start`: walks waiting at an edge step go to `edges`,
    /// matches to `found`.
    fn close(&self, start: Walk, edges: &mut Vec<Walk>, found: &mut Vec<Found>) -> Result<()> {
        let mut stack = vec![start];
        while let Some(mut w) = stack.pop() {
            let st = &self.nfa.states[w.state];
            let edge_count = w.path.len() / 2;
            match st.step {
                Step::Pass => {}
                Step::Node(e) => {
                    let at = *w.path.last().expect("a walk is at a node");
                    if !self.binds(e, at, &w.trace)? {
                        continue;
                    }
                    w.trace.push(Ev::Node(e, at));
                }
                Step::Edge(..) => {
                    edges.push(w);
                    continue;
                }
                Step::Mark(s, b) => w.trace.push(Ev::Mark(s, b)),
                Step::Enter(min, max) => {
                    w.counters
                        .push((0, edge_count, max.is_none().then_some(min)))
                }
                Step::Iter(max) => {
                    let Some(c) = w.counters.last_mut() else {
                        continue;
                    };
                    if max.is_some_and(|m| c.0 >= m) {
                        continue;
                    }
                    c.1 = edge_count;
                }
                Step::Next(min, unbounded) => {
                    let Some(c) = w.counters.last_mut() else {
                        continue;
                    };
                    if unbounded && c.1 == edge_count && c.0 >= min {
                        continue;
                    }
                    c.0 += 1;
                }
                Step::Leave(min) => {
                    if w.counters.last().is_none_or(|c| c.0 < min) {
                        continue;
                    }
                    w.counters.pop();
                }
                Step::Open(p) => {
                    let at = w.path.len() - 1;
                    w.opens.push((p, at, w.trace.len()));
                    w.trace.push(Ev::Open(p, at));
                }
                Step::Close(p) => {
                    let Some((q, _, from)) = w.opens.pop() else {
                        continue;
                    };
                    if q != p {
                        continue;
                    }
                    if self.nfa.parens[p].filter.is_some()
                        && !self.checks.paren(self.nfa, p, &w.trace, from)?
                    {
                        continue;
                    }
                    w.trace.push(Ev::Close(p, w.path.len() - 1));
                }
                Step::Accept => {
                    found.push(self.normalize(w));
                    continue;
                }
            }
            for &n in st.next.iter().rev() {
                let mut x = w.clone();
                x.state = n;
                stack.push(x);
            }
        }
        Ok(())
    }

    /// A match in the pattern's order: a reversed search's path and events read backwards.
    fn normalize(&self, w: Walk) -> Found {
        let mut path = w.path;
        let mut trace = w.trace;
        if self.nfa.reversed {
            path.reverse();
            let last = path.len() - 1;
            trace.reverse();
            for ev in &mut trace {
                *ev = match *ev {
                    Ev::Open(p, at) => Ev::Close(p, last - at),
                    Ev::Close(p, at) => Ev::Open(p, last - at),
                    other => other,
                };
            }
        }
        Found { path, trace }
    }

    fn key(&self, w: &Walk) -> Key {
        let edge_count = w.path.len() / 2;
        let mut singles: HashMap<ColId, ElemRef> = HashMap::new();
        let mut marks: HashMap<u32, u32> = HashMap::new();
        for ev in &w.trace {
            match ev {
                Ev::Node(e, r) | Ev::Edge(e, r) => {
                    let el = &self.nfa.elems[*e];
                    if !el.group
                        && let Some(c) = el.col
                    {
                        singles.insert(c, *r);
                    }
                }
                Ev::Mark(s, b) => {
                    marks.insert(*s, *b);
                }
                _ => {}
            }
        }
        let mut singles: Vec<(ColId, ElemRef)> = singles.into_iter().collect();
        singles.sort_unstable();
        let mut marks: Vec<(u32, u32)> = marks.into_iter().collect();
        marks.sort_unstable();
        let opens = w
            .opens
            .iter()
            .map(|(p, at, from)| {
                let paren = &self.nfa.parens[*p];
                let mut inside: HashMap<ColId, ElemRef> = HashMap::new();
                for ev in &w.trace[*from..] {
                    if let Ev::Node(e, r) | Ev::Edge(e, r) = ev
                        && let Some(c) = self.nfa.elems[*e].col
                        && paren.cols.contains(&c)
                    {
                        inside.insert(c, *r);
                    }
                }
                let mut inside: Vec<(ColId, ElemRef)> = inside.into_iter().collect();
                inside.sort_unstable();
                let scope: Vec<ElemRef> = match paren.mode {
                    Some(m) if m != PathMode::Walk => {
                        let s: BTreeSet<ElemRef> = w.path[*at..].iter().copied().collect();
                        s.into_iter().collect()
                    }
                    _ => Vec::new(),
                };
                (*p, inside, scope)
            })
            .collect();
        Key {
            state: w.state,
            node: *w.path.last().expect("a walk is at a node"),
            counters: w
                .counters
                .iter()
                .map(|(c, at, cap)| (cap.map_or(*c, |m| (*c).min(m)), *at == edge_count))
                .collect(),
            singles,
            opens,
            marks,
        }
    }

    /// Every match of the pattern from each node of `starts`, shortest first for each start.
    pub fn run(&self, starts: &[ElemRef]) -> Result<Vec<Found>> {
        let mut found = Vec::new();
        for &s in starts {
            self.checks.cancel()?;
            let mut level = Vec::new();
            self.close(
                Walk {
                    state: self.nfa.start,
                    path: vec![s],
                    trace: Vec::new(),
                    counters: Vec::new(),
                    opens: Vec::new(),
                },
                &mut level,
                &mut found,
            )?;
            let mut seen: HashMap<Key, Vec<usize>> = HashMap::new();
            let mut depth = 0usize;
            while !level.is_empty() {
                self.checks.cancel()?;
                depth += 1;
                let mut next = Vec::new();
                for w in level {
                    let Step::Edge(e, d) = self.nfa.states[w.state].step else {
                        continue;
                    };
                    let at = *w.path.last().expect("a walk is at a node");
                    let mut cands = BTreeSet::new();
                    for &et in &self.nfa.elems[e].tables {
                        for &dir in dirs(d) {
                            cands.extend(self.graphs.neighbours(self.g, et, dir, at)?);
                        }
                    }
                    for (other, edge) in cands {
                        if !self.binds(e, edge, &w.trace)? {
                            continue;
                        }
                        let mut x = w.clone();
                        x.path.push(edge);
                        x.path.push(other);
                        x.trace.push(Ev::Edge(e, edge));
                        if !self.modes_ok(&x) {
                            continue;
                        }
                        for &n in &self.nfa.states[w.state].next {
                            let mut y = x.clone();
                            y.state = n;
                            if let Some(limit) = self.limit {
                                let levels = seen.entry(self.key(&y)).or_default();
                                let keep = match limit {
                                    Limit::Visits(k) => (levels.len() as u64) < k,
                                    Limit::FirstLevel => levels.iter().all(|l| *l == depth),
                                    Limit::Levels(k) => {
                                        levels.contains(&depth) || {
                                            let distinct: BTreeSet<&usize> =
                                                levels.iter().collect();
                                            (distinct.len() as u64) < k
                                        }
                                    }
                                };
                                if !keep {
                                    continue;
                                }
                                levels.push(depth);
                            }
                            self.close(y, &mut next, &mut found)?;
                        }
                    }
                }
                level = next;
            }
        }
        Ok(found)
    }
}

/// The identity of a match: its path, the named elements it binds in order, and the multiset alternatives it took.
/// Matches with the same identity are one match (`|` is a set union; `|+|` keeps each alternative).
pub fn dedupe(nfa: &Nfa, found: Vec<Found>) -> Vec<Found> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for f in found {
        let ids: Vec<(Option<ColId>, ElemRef, u32)> = f
            .trace
            .iter()
            .filter_map(|ev| match ev {
                Ev::Node(e, r) | Ev::Edge(e, r) if nfa.elems[*e].named => {
                    Some((nfa.elems[*e].col, *r, 0))
                }
                Ev::Mark(s, b) => Some((None, ElemRef { table: *s, row: 0 }, *b + 1)),
                _ => None,
            })
            .collect();
        if seen.insert((f.path.clone(), ids)) {
            out.push(f);
        }
    }
    out
}

/// The matches a selection keeps, by `(start, end)` pair, in their order. Matches come shortest first for each
/// start, so the first `k` of a pair are its `k` shortest.
pub fn select(found: Vec<Found>, sel: Sel) -> Vec<Found> {
    if sel == Sel::All {
        return found;
    }
    let mut by_pair: HashMap<(ElemRef, ElemRef), Vec<usize>> = HashMap::new();
    for (i, f) in found.iter().enumerate() {
        by_pair.entry(f.ends()).or_default().push(i);
    }
    let mut keep = vec![false; found.len()];
    for idx in by_pair.values() {
        let mut idx = idx.clone();
        idx.sort_by_key(|i| (found[*i].edges(), *i));
        let shortest = found[idx[0]].edges();
        let chosen: Vec<usize> = match sel {
            Sel::All => idx,
            Sel::Any(k) | Sel::Shortest(k) => idx.into_iter().take(k as usize).collect(),
            Sel::AnyShortest => idx.into_iter().take(1).collect(),
            Sel::AllShortest => idx
                .into_iter()
                .filter(|i| found[*i].edges() == shortest)
                .collect(),
            Sel::Groups(k) => {
                let lens: BTreeSet<usize> = idx.iter().map(|i| found[*i].edges()).collect();
                let kept: BTreeSet<usize> = lens.into_iter().take(k as usize).collect();
                idx.into_iter()
                    .filter(|i| kept.contains(&found[*i].edges()))
                    .collect()
            }
        };
        for i in chosen {
            keep[i] = true;
        }
    }
    found
        .into_iter()
        .zip(keep)
        .filter_map(|(f, k)| k.then_some(f))
        .collect()
}
