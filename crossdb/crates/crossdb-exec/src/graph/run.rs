//! A graph pattern's matches for one input row (DB 18 decisions 240, 247 and 248), and `Expand` and `PathSearch`.
//!
//! Each path pattern is searched from its start nodes; its matches are made distinct, its prefix selects, then
//! `KEEP`. The path patterns are then joined: a singleton variable they share binds one element, and under
//! DIFFERENT EDGES (the default) no edge is bound by two of them. The graph pattern's `WHERE` applies last, to the
//! row a match gives: the input's columns, then each element variable (a group variable's bindings as an array)
//! and each path variable.

use std::collections::{HashMap, HashSet};

use crossdb_ir::graph::PathMode;
use crossdb_ir::{ColId, ExprId};
use crossdb_types::ty::Type;
use crossdb_types::value::{GraphElement, Value};

use super::nfa::Nfa;
use super::search::{Checks, Ev, Found, Search, Sel, dedupe, mode_ok, select};
use super::{ElemRef, GraphDef, PlanGraphs};
use crate::cancel::CancelToken;
use crate::error::Result;
use crate::eval::expr::{Env, Program};
use crate::source::Row;

/// One path pattern, ready to search.
pub struct PathPlan {
    pub nfa: Nfa,
    /// The path variable.
    pub var: Option<ColId>,
    pub mode: Option<PathMode>,
    pub sel: Sel,
}

/// A graph pattern, ready to run for each input row.
pub struct MatchPlan<'a> {
    pub g: &'a GraphDef,
    pub graphs: &'a PlanGraphs,
    pub env: &'a Env,
    pub cancel: &'a CancelToken,
    pub paths: Vec<PathPlan>,
    /// `KEEP`: a mode and a selection applied to every path pattern after its own prefix.
    pub keep: Option<(Option<PathMode>, Sel)>,
    pub different_edges: bool,
    /// The columns a filter sees while the search runs: the input row's, then every pattern column.
    pub eval_layout: Vec<ColId>,
    /// How many of `eval_layout`'s columns the input row gives.
    pub input_len: usize,
    /// The element and parenthesized-path filters, compiled over `eval_layout`.
    pub filters: HashMap<ExprId, Program>,
    /// The filters that name another path pattern's variables: applied after the join, over `out_layout`.
    pub deferred: HashSet<ExprId>,
    pub deferred_filters: Vec<Program>,
    /// The match's output columns and their types.
    pub outputs: Vec<ColId>,
    pub out_types: Vec<Type>,
    /// The graph pattern's `WHERE`, compiled over the output row followed by the input row.
    pub filter: Option<Program>,
    pub optional: bool,
}

/// The value of an element.
fn value(graphs: &PlanGraphs, g: &GraphDef, e: ElemRef) -> Result<Option<Value>> {
    Ok(graphs.element(g, e)?.map(|(ge, _)| {
        if g.table(e.table).edge {
            Value::Edge(ge)
        } else {
            Value::Node(ge)
        }
    }))
}

fn path_value(graphs: &PlanGraphs, g: &GraphDef, path: &[ElemRef]) -> Result<Option<Value>> {
    let mut out: Vec<GraphElement> = Vec::with_capacity(path.len());
    for e in path {
        match graphs.element(g, *e)? {
            Some((ge, _)) => out.push(ge),
            None => return Ok(None),
        }
    }
    Ok(Some(Value::Path(out)))
}

/// The filter checks of one path pattern's search, for one input row.
struct RowChecks<'a> {
    plan: &'a MatchPlan<'a>,
    input: &'a [Option<Value>],
    /// The pattern's element columns the input row already holds, and the elements they hold.
    fixed: &'a HashMap<ColId, Option<ElemRef>>,
}

impl RowChecks<'_> {
    /// The row a filter sees: the input row, then each pattern column's binding from `bind`.
    fn row(&self, bind: &dyn Fn(ColId) -> Result<Option<Value>>) -> Result<Row> {
        let mut row: Row = self.input.to_vec();
        for c in &self.plan.eval_layout[self.plan.input_len..] {
            row.push(bind(*c)?);
        }
        Ok(row)
    }

    fn latest(&self, nfa: &Nfa, trace: &[Ev], col: ColId) -> Result<Option<Value>> {
        for ev in trace.iter().rev() {
            if let Ev::Node(e, r) | Ev::Edge(e, r) = ev
                && nfa.elems[*e].col == Some(col)
            {
                return value(self.plan.graphs, self.plan.g, *r);
            }
        }
        Ok(None)
    }

    fn test(&self, f: ExprId, row: &Row) -> Result<bool> {
        if self.plan.deferred.contains(&f) {
            return Ok(true);
        }
        let p =
            self.plan.filters.get(&f).ok_or_else(|| {
                crate::error::ExecError::internal("a graph filter wasn't compiled")
            })?;
        Ok(p.test(row, self.plan.env)? == Some(true))
    }
}

impl Checks for RowChecks<'_> {
    fn element(&self, nfa: &Nfa, elem: usize, at: ElemRef, trace: &[Ev]) -> Result<bool> {
        let el = &nfa.elems[elem];
        let Some(f) = el.filter else {
            return Ok(true);
        };
        let row = self.row(&|c| {
            if Some(c) == el.col {
                value(self.plan.graphs, self.plan.g, at)
            } else {
                self.latest(nfa, trace, c)
            }
        })?;
        self.test(f, &row)
    }

    fn paren(&self, nfa: &Nfa, p: usize, trace: &[Ev], from: usize) -> Result<bool> {
        let paren = &nfa.parens[p];
        let Some(f) = paren.filter else {
            return Ok(true);
        };
        let row = self.row(&|c| {
            if paren.cols.contains(&c) {
                self.latest(nfa, &trace[from..], c)
            } else {
                self.latest(nfa, trace, c)
            }
        })?;
        self.test(f, &row)
    }

    fn cancel(&self) -> Result<()> {
        self.plan.cancel.check()
    }

    fn fixed(&self, col: ColId) -> Option<Option<ElemRef>> {
        self.fixed.get(&col).copied()
    }
}

/// The singleton bindings of a match, by column.
fn singles(nfa: &Nfa, f: &Found) -> HashMap<ColId, ElemRef> {
    let mut out = HashMap::new();
    for ev in &f.trace {
        if let Ev::Node(e, r) | Ev::Edge(e, r) = ev {
            let el = &nfa.elems[*e];
            if !el.group
                && let Some(c) = el.col
            {
                out.insert(c, *r);
            }
        }
    }
    out
}

impl MatchPlan<'_> {
    /// The matches of path pattern `i` from `starts`, made distinct and selected.
    fn path_matches(
        &self,
        i: usize,
        starts: &[ElemRef],
        input: &[Option<Value>],
        fixed: &HashMap<ColId, Option<ElemRef>>,
    ) -> Result<Vec<Found>> {
        let pp = &self.paths[i];
        let checks = RowChecks {
            plan: self,
            input,
            fixed,
        };
        let restrictive = pp.mode.is_some_and(|m| m != PathMode::Walk)
            || self.different_edges
            || pp.nfa.restrictive
            || self
                .keep
                .is_some_and(|(m, _)| m.is_some_and(|m| m != PathMode::Walk));
        // Without a mode that prunes, a selective prefix bounds the search; KEEP's selection applies to what the
        // prefix kept, so only the prefix's selection can bound it (or KEEP's alone, without a prefix selection).
        let limit = if restrictive {
            None
        } else if pp.sel != Sel::All {
            pp.sel.limit()
        } else {
            self.keep.and_then(|(_, s)| s.limit())
        };
        let search = Search {
            nfa: &pp.nfa,
            g: self.g,
            graphs: self.graphs,
            checks: &checks,
            mode: pp.mode,
            different_edges: self.different_edges,
            limit,
        };
        let found = dedupe(&pp.nfa, search.run(starts)?);
        let mut found = select(found, pp.sel);
        if let Some((mode, sel)) = self.keep {
            if let Some(m) = mode {
                found.retain(|f| mode_ok(m, &f.path));
            }
            found = select(found, sel);
        }
        Ok(found)
    }

    /// The output row of one combination of path matches.
    fn output(
        &self,
        input_layout: &[ColId],
        input: &[Option<Value>],
        combo: &[&Found],
    ) -> Result<Row> {
        let mut row = Vec::with_capacity(self.outputs.len());
        for (k, c) in self.outputs.iter().enumerate() {
            if let Some(p) = input_layout.iter().position(|x| x == c) {
                row.push(input[p].clone());
                continue;
            }
            let array = matches!(self.out_types[k], Type::Array(_));
            let mut vals: Vec<Option<Value>> = Vec::new();
            for (pp, f) in self.paths.iter().zip(combo) {
                if pp.var == Some(*c) {
                    vals.push(path_value(self.graphs, self.g, &f.path)?);
                    continue;
                }
                let mut open: HashMap<usize, usize> = HashMap::new();
                for ev in &f.trace {
                    match ev {
                        Ev::Node(e, r) | Ev::Edge(e, r) if pp.nfa.elems[*e].col == Some(*c) => {
                            vals.push(value(self.graphs, self.g, *r)?);
                        }
                        Ev::Open(p, at) => {
                            open.insert(*p, *at);
                        }
                        Ev::Close(p, at) if pp.nfa.parens[*p].var == Some(*c) => {
                            let from = open.get(p).copied().unwrap_or(0);
                            vals.push(path_value(self.graphs, self.g, &f.path[from..=*at])?);
                        }
                        _ => {}
                    }
                }
                if !vals.is_empty() {
                    break;
                }
            }
            row.push(if array {
                Some(Value::Array(vals))
            } else {
                vals.pop().flatten()
            });
        }
        Ok(row)
    }

    /// Every output row of the graph pattern for one input row. `starts` gives each path pattern's start nodes.
    pub fn rows(
        &self,
        input_layout: &[ColId],
        input: &[Option<Value>],
        starts: &[Vec<ElemRef>],
    ) -> Result<Vec<Row>> {
        let mut fixed = HashMap::new();
        for pp in &self.paths {
            for el in &pp.nfa.elems {
                let Some(c) = el.col else { continue };
                let Some(p) = input_layout.iter().position(|x| *x == c) else {
                    continue;
                };
                let at = match &input[p] {
                    Some(Value::Node(ge) | Value::Edge(ge)) if ge.graph == self.g.id => {
                        self.graphs.resolve(ge)?.map(|(_, r, _)| r)
                    }
                    _ => None,
                };
                fixed.insert(c, at);
            }
        }
        let mut per_path = Vec::with_capacity(self.paths.len());
        for (i, s) in starts.iter().enumerate() {
            let found = self.path_matches(i, s, input, &fixed)?;
            if found.is_empty() {
                per_path.clear();
                break;
            }
            per_path.push(found);
        }
        let mut out = Vec::new();
        if per_path.len() == self.paths.len() {
            let mut combo: Vec<&Found> = Vec::new();
            self.join(&per_path, &mut combo, input_layout, input, &mut out)?;
        }
        if out.is_empty() && self.optional {
            let mut row = Vec::with_capacity(self.outputs.len());
            for c in &self.outputs {
                row.push(
                    input_layout
                        .iter()
                        .position(|x| x == c)
                        .and_then(|p| input[p].clone()),
                );
            }
            out.push(row);
        }
        Ok(out)
    }

    fn join<'f>(
        &self,
        per_path: &'f [Vec<Found>],
        combo: &mut Vec<&'f Found>,
        input_layout: &[ColId],
        input: &[Option<Value>],
        out: &mut Vec<Row>,
    ) -> Result<()> {
        let i = combo.len();
        if i == per_path.len() {
            let row = self.output(input_layout, input, combo)?;
            let mut full = row.clone();
            full.extend(input.iter().cloned());
            for p in &self.deferred_filters {
                if p.test(&full, self.env)? != Some(true) {
                    return Ok(());
                }
            }
            if let Some(p) = &self.filter
                && p.test(&full, self.env)? != Some(true)
            {
                return Ok(());
            }
            out.push(row);
            return Ok(());
        }
        let mut bound: HashMap<ColId, ElemRef> = HashMap::new();
        let mut edges: HashSet<ElemRef> = HashSet::new();
        for (k, f) in combo.iter().enumerate() {
            bound.extend(singles(&self.paths[k].nfa, f));
            edges.extend(f.path.iter().skip(1).step_by(2).copied());
        }
        for f in &per_path[i] {
            self.cancel.check()?;
            let mine = singles(&self.paths[i].nfa, f);
            if mine
                .iter()
                .any(|(c, r)| bound.get(c).is_some_and(|b| b != r))
            {
                continue;
            }
            if self.different_edges && f.path.iter().skip(1).step_by(2).any(|e| edges.contains(e)) {
                continue;
            }
            combo.push(f);
            self.join(per_path, combo, input_layout, input, out)?;
            combo.pop();
        }
        Ok(())
    }
}

/// The search behind `PathSearch` for one start node: its matches, selected.
#[allow(clippy::too_many_arguments)]
pub fn hop_search(
    g: &GraphDef,
    graphs: &PlanGraphs,
    env: &Env,
    cancel: &CancelToken,
    nfa: &Nfa,
    mode: PathMode,
    sel: Sel,
    start: ElemRef,
) -> Result<Vec<Found>> {
    struct NoFilters<'a>(&'a CancelToken);
    impl Checks for NoFilters<'_> {
        fn element(&self, _: &Nfa, _: usize, _: ElemRef, _: &[Ev]) -> Result<bool> {
            Ok(true)
        }
        fn paren(&self, _: &Nfa, _: usize, _: &[Ev], _: usize) -> Result<bool> {
            Ok(true)
        }
        fn cancel(&self) -> Result<()> {
            self.0.check()
        }
    }
    let _ = env;
    let checks = NoFilters(cancel);
    let search = Search {
        nfa,
        g,
        graphs,
        checks: &checks,
        mode: Some(mode),
        different_edges: false,
        limit: if mode == PathMode::Walk {
            sel.limit()
        } else {
            None
        },
    };
    Ok(select(dedupe(nfa, search.run(&[start])?), sel))
}

/// The output values `PathSearch` gives for one match: its end node and its path.
pub fn hop_values(
    graphs: &PlanGraphs,
    g: &GraphDef,
    f: &Found,
) -> Result<(Option<Value>, Option<Value>)> {
    let end = f.path[f.path.len() - 1];
    Ok((value(graphs, g, end)?, path_value(graphs, g, &f.path)?))
}

/// The latest binding of `col` in `trace`, as a value.
fn latest(
    graphs: &PlanGraphs,
    g: &GraphDef,
    nfa: &Nfa,
    trace: &[Ev],
    col: ColId,
) -> Result<Option<Value>> {
    for ev in trace.iter().rev() {
        if let Ev::Node(e, r) | Ev::Edge(e, r) = ev
            && nfa.elems[*e].col == Some(col)
        {
            return value(graphs, g, *r);
        }
    }
    Ok(None)
}

/// The checks of a CrossQL graph step's search (JAM-1057, decision 25az) for one input row: each automaton element's
/// conditions, each with the column it binds to the element being checked.
pub struct StepChecks<'a> {
    pub g: &'a GraphDef,
    pub graphs: &'a PlanGraphs,
    pub env: &'a Env,
    pub cancel: &'a CancelToken,
    /// The columns a condition sees: the input row's, then the step's own.
    pub eval_layout: &'a [ColId],
    pub input: &'a [Option<Value>],
    /// By automaton element: its conditions, compiled over `eval_layout`, and the column each binds.
    pub conds: &'a [Vec<(Option<ColId>, Program)>],
    /// The step's columns the input row already holds, and the elements they hold.
    pub fixed: &'a HashMap<ColId, Option<ElemRef>>,
}

impl Checks for StepChecks<'_> {
    fn element(&self, nfa: &Nfa, elem: usize, at: ElemRef, trace: &[Ev]) -> Result<bool> {
        let own = nfa.elems[elem].col;
        for (var, p) in &self.conds[elem] {
            let mut row: Row = self.input.to_vec();
            for c in &self.eval_layout[self.input.len()..] {
                row.push(if Some(*c) == own || Some(*c) == *var {
                    value(self.graphs, self.g, at)?
                } else {
                    latest(self.graphs, self.g, nfa, trace, *c)?
                });
            }
            if p.test(&row, self.env)? != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn paren(&self, _: &Nfa, _: usize, _: &[Ev], _: usize) -> Result<bool> {
        Ok(true)
    }

    fn cancel(&self) -> Result<()> {
        self.cancel.check()
    }

    fn fixed(&self, col: ColId) -> Option<Option<ElemRef>> {
        self.fixed.get(&col).copied()
    }
}

/// A CrossQL graph step's matches from `starts`, made distinct and selected. The conditions prune as the search
/// goes, so a path that fails one is never extended.
pub fn step_search(
    checks: &StepChecks<'_>,
    nfa: &Nfa,
    mode: Option<PathMode>,
    sel: Sel,
    starts: &[ElemRef],
) -> Result<Vec<Found>> {
    let search = Search {
        nfa,
        g: checks.g,
        graphs: checks.graphs,
        checks,
        mode,
        different_edges: false,
        limit: if mode.is_none_or(|m| m == PathMode::Walk) {
            sel.limit()
        } else {
            None
        },
    };
    Ok(select(dedupe(nfa, search.run(starts)?), sel))
}

/// The element value of `e`.
pub fn element_value(graphs: &PlanGraphs, g: &GraphDef, e: ElemRef) -> Result<Option<Value>> {
    value(graphs, g, e)
}
