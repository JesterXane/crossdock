//! `MATCH_RECOGNIZE` (DB 41 decisions 32, 51, 58, 59 and 60).
//!
//! The input is sorted by the partition columns and the `ORDER BY` keys with the external sort, then read one
//! partition at a time, as the Window operator does. In each partition a match is tried from each row in turn
//! (row pattern recognition in a `FROM` clause, ISO/IEC 9075-2, as Oracle documents
//! [`MATCH_RECOGNIZE`](https://docs.oracle.com/en/database/oracle/oracle-database/23/dwhsg/sql-pattern-matching-data-warehouses.html)).
//!
//! **Matching** (decision 58). The pattern compiles to a program run by a Pike VM. Threads are kept in preference
//! order: a greedy quantifier prefers one more iteration, a reluctant one prefers one fewer, alternatives are
//! preferred in order, and `PERMUTE` prefers its permutations in lexicographic order of its items. When a thread
//! reaches the end of the pattern, the lower-preference threads are dropped, so the match found is the preferred
//! one. Two threads at the same instruction, with the same quantifier counters, merge when the `DEFINE` conditions
//! can't tell them apart: always when no condition reads a row mapped earlier, otherwise when they mapped the
//! same rows to the same variables.
//!
//! **Expressions.** Each `DEFINE` condition and measure is compiled with the expression compiler; its row-pattern
//! parts (`pattern_col`, `prev`, `next`, `first`, `last`, `classifier`, `match_number`, `pattern_agg`) are
//! replaced by extra input columns that the matcher fills for each evaluation. Conditions see the rows mapped so
//! far plus the row being tested (running semantics); `ONE ROW PER MATCH` measures see the whole match (final),
//! `ALL ROWS PER MATCH` measures the match up to their row (running), as ISO SQL says.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use crossdb_ir::expr::Arg;
use crossdb_ir::ir::Column;
use crossdb_ir::op::{RowPattern, RowsPerMatch};
use crossdb_ir::{ColId, Expr, ExprId, Func, Ir};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::agg::{AggDef, value_bytes};
use crate::error::{ExecError, Result};
use crate::eval::expr::{self, Env, Program};
use crate::eval::num;
use crate::keys::{SortCol, eq_key};
use crate::pipeline::{Flow, RowSpool, Rows, Shared};
use crate::sched::Workers;
use crate::sort::{SortSpec, sort};

const OP: &str = "match_recognize";

type Row = Vec<Option<Value>>;

// ---------------------------------------------------------------------------------------------------------------
// The pattern program.

#[derive(Clone, Debug)]
enum Inst {
    /// Maps the current row to a variable, if its condition holds, and moves to the next row.
    Var(u16),
    /// Tries each target in order of preference.
    Split(Vec<usize>),
    Jmp(usize),
    /// `^` and `$`.
    Start,
    End,
    /// `{-` and `-}`.
    ExclOn,
    ExclOff,
    /// Sets a counter to zero.
    Reset(usize),
    /// A quantifier's loop head: iterate (`body`) or leave (`exit`), by the counter and the bounds.
    Loop {
        slot: usize,
        min: u32,
        max: Option<u32>,
        reluctant: bool,
        body: usize,
        exit: usize,
    },
    /// The end of an iteration: counts it (an unbounded counter stops at `min`, so states repeat) and goes back.
    Inc {
        slot: usize,
        min: u32,
        bounded: bool,
        head: usize,
    },
    /// `PERMUTE`'s head: when every item is used, `exit`; otherwise each unused item in order (the counter is
    /// the used items' bitmask).
    Perm {
        slot: usize,
        items: Vec<usize>,
        exit: usize,
    },
    /// The end of a `PERMUTE` item: marks it used and goes back to the head.
    PermDone {
        slot: usize,
        bit: u32,
        head: usize,
    },
    Match,
}

struct Compiler<'a> {
    prog: Vec<Inst>,
    slots: usize,
    vars: &'a [String],
}

impl Compiler<'_> {
    fn var(&self, name: &str) -> Result<u16> {
        self.vars
            .iter()
            .position(|v| v == name)
            .map(|i| i as u16)
            .ok_or_else(|| ExecError::internal(format!("the pattern variable {name} is unknown")))
    }

    fn emit(&mut self, i: Inst) -> usize {
        self.prog.push(i);
        self.prog.len() - 1
    }

    fn compile(&mut self, p: &RowPattern) -> Result<()> {
        match p {
            RowPattern::Var(v) => {
                let v = self.var(v)?;
                self.emit(Inst::Var(v));
            }
            RowPattern::Start => {
                self.emit(Inst::Start);
            }
            RowPattern::End => {
                self.emit(Inst::End);
            }
            RowPattern::Empty => {}
            RowPattern::Seq(items) => {
                for i in items {
                    self.compile(i)?;
                }
            }
            RowPattern::Alt(alts) => {
                let split = self.emit(Inst::Split(Vec::new()));
                let mut starts = Vec::with_capacity(alts.len());
                let mut jumps = Vec::with_capacity(alts.len());
                for a in alts {
                    starts.push(self.prog.len());
                    self.compile(a)?;
                    jumps.push(self.emit(Inst::Jmp(0)));
                }
                let end = self.prog.len();
                for j in jumps {
                    self.prog[j] = Inst::Jmp(end);
                }
                self.prog[split] = Inst::Split(starts);
            }
            RowPattern::Permute(items) => {
                if items.len() > 32 {
                    return Err(ExecError::not_supported(
                        "PERMUTE with more than 32 items is not supported",
                    ));
                }
                let slot = self.slots;
                self.slots += 1;
                self.emit(Inst::Reset(slot));
                let head = self.emit(Inst::Perm {
                    slot,
                    items: Vec::new(),
                    exit: 0,
                });
                let mut starts = Vec::with_capacity(items.len());
                for (k, it) in items.iter().enumerate() {
                    starts.push(self.prog.len());
                    self.compile(it)?;
                    self.emit(Inst::PermDone {
                        slot,
                        bit: 1 << k,
                        head,
                    });
                }
                let exit = self.prog.len();
                self.prog[head] = Inst::Perm {
                    slot,
                    items: starts,
                    exit,
                };
            }
            RowPattern::Exclude(inner) => {
                self.emit(Inst::ExclOn);
                self.compile(inner)?;
                self.emit(Inst::ExclOff);
            }
            RowPattern::Repeat {
                item,
                min,
                max,
                reluctant,
            } => {
                let slot = self.slots;
                self.slots += 1;
                self.emit(Inst::Reset(slot));
                let head = self.emit(Inst::Jmp(0));
                let body = self.prog.len();
                self.compile(item)?;
                self.emit(Inst::Inc {
                    slot,
                    min: *min,
                    bounded: max.is_some(),
                    head,
                });
                let exit = self.prog.len();
                self.prog[head] = Inst::Loop {
                    slot,
                    min: *min,
                    max: *max,
                    reluctant: *reluctant,
                    body,
                    exit,
                };
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Labels: the rows mapped so far, as a shared list (newest first).

struct Label {
    row: usize,
    var: u16,
    excluded: bool,
    prev: Option<Rc<Label>>,
}

type Labels = Option<Rc<Label>>;

fn labels_vec(l: &Labels) -> Vec<(usize, u16, bool)> {
    let mut v = Vec::new();
    let mut at = l.as_ref();
    while let Some(n) = at {
        v.push((n.row, n.var, n.excluded));
        at = n.prev.as_ref();
    }
    v.reverse();
    v
}

// ---------------------------------------------------------------------------------------------------------------
// Expressions with row-pattern parts.

/// Which variables a qualified column or aggregate reads: one variable or a subset's.
type VarSet = Vec<u16>;

enum Slot {
    /// `pattern_col('v', e)`: `e` at the last row mapped to `v`.
    Col {
        vars: VarSet,
        inner: MExpr,
    },
    /// `prev(e, n)` and `next(e, n)`: `e` at `n` rows before or after the row `e` refers to.
    Nav {
        back: bool,
        inner: MExpr,
        count: Option<Box<MExpr>>,
    },
    /// `first(e)` and `last(e)`: `e` at the first or last row mapped to its variable (any row without one).
    Edge {
        first: bool,
        inner: MExpr,
    },
    Classifier,
    MatchNumber,
    /// `pattern_agg(func, var('v'), args)`.
    Agg {
        def: Box<AggDef>,
        vars: Option<VarSet>,
        args: Vec<MExpr>,
    },
}

/// An expression whose row-pattern parts are extra columns, after the input's.
struct MExpr {
    prog: Program,
    slots: Vec<Slot>,
}

/// What an evaluation sees.
struct Ctx<'a> {
    rows: &'a [Row],
    width: usize,
    /// The rows mapped so far, in order.
    labels: &'a [(usize, u16, bool)],
    /// The row unqualified columns read; `None` in an empty match.
    cur: Option<usize>,
    /// Inside `prev`, `next`, `first`, `last` or an aggregate's argument: every column reads this row.
    nav: Option<usize>,
    match_number: i64,
    vars: &'a [String],
    env: &'a Env,
}

impl Ctx<'_> {
    fn with_nav(&self, row: Option<usize>) -> Ctx<'_> {
        Ctx {
            rows: self.rows,
            width: self.width,
            labels: self.labels,
            cur: row,
            nav: row,
            match_number: self.match_number,
            vars: self.vars,
            env: self.env,
        }
    }

    fn last_of(&self, vars: &[u16]) -> Option<usize> {
        self.labels
            .iter()
            .rev()
            .find(|(_, v, _)| vars.contains(v))
            .map(|(r, _, _)| *r)
    }

    fn first_of(&self, vars: &[u16]) -> Option<usize> {
        self.labels
            .iter()
            .find(|(_, v, _)| vars.contains(v))
            .map(|(r, _, _)| *r)
    }
}

impl MExpr {
    /// The row this expression refers to, for `prev` and `next`: the row of its qualified column or of its
    /// `first`/`last`, else the current row.
    fn base_row(&self, cx: &Ctx<'_>) -> Option<usize> {
        if cx.nav.is_some() {
            return cx.nav;
        }
        for s in &self.slots {
            match s {
                Slot::Col { vars, .. } => return cx.last_of(vars),
                Slot::Edge { first, inner } => return edge_row(*first, inner, cx),
                _ => {}
            }
        }
        cx.cur
    }

    fn eval(&self, cx: &Ctx<'_>) -> Result<Option<Value>> {
        let mut row: Row = match cx.cur {
            Some(r) => cx.rows[r].clone(),
            None => vec![None; cx.width],
        };
        for s in &self.slots {
            row.push(slot_value(s, cx)?);
        }
        self.prog.eval(&row, cx.env)
    }

    fn test(&self, cx: &Ctx<'_>) -> Result<bool> {
        Ok(matches!(self.eval(cx)?, Some(Value::Boolean(true))))
    }
}

/// The variables `inner`'s qualified columns read, for `first` and `last`; `None` for every row of the match.
fn edge_row(first: bool, inner: &MExpr, cx: &Ctx<'_>) -> Option<usize> {
    let vars = inner.slots.iter().find_map(|s| match s {
        Slot::Col { vars, .. } => Some(vars.clone()),
        _ => None,
    });
    match vars {
        Some(v) if first => cx.first_of(&v),
        Some(v) => cx.last_of(&v),
        None if first => cx.labels.first().map(|l| l.0),
        None => cx.labels.last().map(|l| l.0),
    }
}

fn slot_value(s: &Slot, cx: &Ctx<'_>) -> Result<Option<Value>> {
    match s {
        Slot::Col { vars, inner } => {
            let row = match cx.nav {
                Some(r) => Some(r),
                None => cx.last_of(vars),
            };
            match row {
                Some(r) => inner.eval(&cx.with_nav(Some(r))),
                None => Ok(None),
            }
        }
        Slot::Nav { back, inner, count } => {
            let n = match count {
                None => 1,
                Some(c) => match c.eval(cx)? {
                    None => return Ok(None),
                    Some(v) => {
                        let n = num::to_i64(&v)
                            .ok_or_else(|| ExecError::out_of_range("the offset is out of range"))?;
                        if n < 0 {
                            return Err(ExecError::invalid_argument(
                                "PREV's and NEXT's offset must not be negative",
                            ));
                        }
                        n
                    }
                },
            };
            let Some(base) = inner.base_row(cx) else {
                return Ok(None);
            };
            let target = if *back {
                (base as i64).checked_sub(n)
            } else {
                (base as i64).checked_add(n)
            };
            match target {
                Some(t) if t >= 0 && (t as usize) < cx.rows.len() => {
                    inner.eval(&cx.with_nav(Some(t as usize)))
                }
                _ => Ok(None),
            }
        }
        Slot::Edge { first, inner } => {
            let row = if cx.nav.is_some() {
                cx.nav
            } else {
                edge_row(*first, inner, cx)
            };
            match row {
                Some(r) => inner.eval(&cx.with_nav(Some(r))),
                None => Ok(None),
            }
        }
        Slot::Classifier => {
            let row = cx.nav.or(cx.cur);
            Ok(row.and_then(|r| {
                cx.labels
                    .iter()
                    .find(|(x, _, _)| *x == r)
                    .map(|(_, v, _)| Value::Text(cx.vars[*v as usize].clone()))
            }))
        }
        Slot::MatchNumber => Ok(Some(Value::Int64(cx.match_number))),
        Slot::Agg { def, vars, args } => {
            let mut st = def.init()?;
            for (r, v, _) in cx.labels {
                if vars.as_ref().is_some_and(|vs| !vs.contains(v)) {
                    continue;
                }
                let sub = cx.with_nav(Some(*r));
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(a.eval(&sub)?);
                }
                def.update(&mut st, vals, Vec::new())?;
            }
            def.finish(st)
        }
    }
}

/// Whether an expression reads rows mapped before the one being tested, by the variable being defined: any
/// qualified column of another variable, any `first`, `last` or aggregate.
fn reads_history(m: &MExpr, var: u16) -> bool {
    m.slots.iter().any(|s| match s {
        Slot::Col { vars, inner } => vars.as_slice() != [var] || reads_history(inner, var),
        Slot::Nav { inner, count, .. } => {
            reads_history(inner, var) || count.as_ref().is_some_and(|c| reads_history(c, var))
        }
        Slot::Edge { .. } | Slot::Agg { .. } => true,
        Slot::Classifier | Slot::MatchNumber => false,
    })
}

/// Builds [`MExpr`]s over a copy of the IR, where each row-pattern part becomes a new column.
pub struct Builder<'a> {
    ir: Ir,
    layout: &'a [ColId],
    vars: &'a [String],
    subsets: &'a [(String, Vec<String>)],
}

fn is_pattern_func(f: &Func) -> bool {
    matches!(
        f,
        Func::PatternCol
            | Func::Prev
            | Func::Next
            | Func::First
            | Func::Last
            | Func::Classifier
            | Func::MatchNumber
            | Func::PatternAgg
    )
}

impl Builder<'_> {
    fn varset(&self, name: &str) -> Result<VarSet> {
        if let Some(i) = self.vars.iter().position(|v| v == name) {
            return Ok(vec![i as u16]);
        }
        if let Some((_, members)) = self.subsets.iter().find(|(s, _)| s == name) {
            let mut out = Vec::new();
            for m in members {
                if let Some(i) = self.vars.iter().position(|v| v == m) {
                    out.push(i as u16);
                }
            }
            return Ok(out);
        }
        // A variable that is neither in the pattern nor a subset maps no rows.
        Ok(Vec::new())
    }

    fn has_pattern(&self, e: ExprId) -> bool {
        match self.ir.expr(e) {
            Expr::Call { func, .. } if is_pattern_func(func) => true,
            other => crossdb_ir::ir::expr_children(other)
                .into_iter()
                .any(|c| self.has_pattern(c)),
        }
    }

    /// Compiles `e`.
    fn build(&mut self, e: ExprId) -> Result<MExpr> {
        let mut slots = Vec::new();
        let mut extra: Vec<ColId> = Vec::new();
        let root = self.rewrite(e, &mut slots, &mut extra)?;
        let layout = self.layout;
        let w = layout.len();
        let prog = expr::compile(&self.ir, root, &|c| {
            layout
                .iter()
                .position(|x| *x == c)
                .or_else(|| extra.iter().position(|x| *x == c).map(|k| w + k))
        })?;
        Ok(MExpr { prog, slots })
    }

    fn slot_col(&mut self, e: ExprId, extra: &mut Vec<ColId>) -> Result<ExprId> {
        let ty = self.ir.expr_type(e);
        let c = self
            .ir
            .add_col(Column {
                name: String::new(),
                ty,
                nullable: true,
                collation: None,
                base: None,
            })
            .map_err(|e| ExecError::internal(e.to_string()))?;
        extra.push(c);
        self.ir
            .add_expr(Expr::Col(c))
            .map_err(|e| ExecError::internal(e.to_string()))
    }

    fn rewrite(
        &mut self,
        e: ExprId,
        slots: &mut Vec<Slot>,
        extra: &mut Vec<ColId>,
    ) -> Result<ExprId> {
        if !self.has_pattern(e) {
            return Ok(e);
        }
        let node = self.ir.expr(e).clone();
        match node {
            Expr::Call { func, ty, args } if is_pattern_func(&func) => {
                let exprs: Vec<ExprId> = args.iter().filter_map(Arg::expr).collect();
                let slot = match func {
                    Func::PatternCol => {
                        let name = args
                            .iter()
                            .find_map(|a| match a {
                                Arg::Name(n) => Some(n.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        Slot::Col {
                            vars: self.varset(&name)?,
                            inner: self.build(exprs[0])?,
                        }
                    }
                    Func::Prev | Func::Next => Slot::Nav {
                        back: func == Func::Prev,
                        inner: self.build(exprs[0])?,
                        count: match exprs.get(1) {
                            Some(c) => Some(Box::new(self.build(*c)?)),
                            None => None,
                        },
                    },
                    Func::First | Func::Last => Slot::Edge {
                        first: func == Func::First,
                        inner: self.build(exprs[0])?,
                    },
                    Func::Classifier => Slot::Classifier,
                    Func::MatchNumber => Slot::MatchNumber,
                    _ => {
                        let fname = args
                            .iter()
                            .find_map(|a| a.word().map(str::to_owned))
                            .unwrap_or_default();
                        let vars = match args.iter().find_map(|a| match a {
                            Arg::Group(g, inner) if g == "var" => Some(inner.clone()),
                            _ => None,
                        }) {
                            Some(inner) => {
                                let name = inner
                                    .iter()
                                    .find_map(|a| match a {
                                        Arg::Name(n) => Some(n.clone()),
                                        _ => None,
                                    })
                                    .unwrap_or_default();
                                Some(self.varset(&name)?)
                            }
                            None => None,
                        };
                        let mut built = Vec::with_capacity(exprs.len());
                        for a in &exprs {
                            built.push(self.build(*a)?);
                        }
                        let coll: Option<Arc<Collation>> = match exprs.first() {
                            Some(x) => expr::collation_of(&self.ir, &[*x])?,
                            None => None,
                        };
                        Slot::Agg {
                            def: Box::new(AggDef {
                                func: fname.to_ascii_lowercase(),
                                ty: ty.clone(),
                                arg_tys: exprs.iter().map(|a| self.ir.expr_type(*a)).collect(),
                                words: Vec::new(),
                                distinct: false,
                                ordered: false,
                                coll,
                                col: None,
                            }),
                            vars,
                            args: built,
                        }
                    }
                };
                slots.push(slot);
                self.slot_col(e, extra)
            }
            Expr::Call { func, ty, args } => {
                let mut out = Vec::with_capacity(args.len());
                for a in args {
                    out.push(self.rewrite_arg(a, slots, extra)?);
                }
                self.add(Expr::Call {
                    func,
                    ty,
                    args: out,
                })
            }
            Expr::Cast { arg, ty } => {
                let arg = self.rewrite(arg, slots, extra)?;
                self.add(Expr::Cast { arg, ty })
            }
            Expr::Collate { arg, collation } => {
                let arg = self.rewrite(arg, slots, extra)?;
                self.add(Expr::Collate { arg, collation })
            }
            _ => Err(ExecError::not_supported(
                "a row-pattern function inside a document path is not supported",
            )),
        }
    }

    fn rewrite_arg(
        &mut self,
        a: Arg,
        slots: &mut Vec<Slot>,
        extra: &mut Vec<ColId>,
    ) -> Result<Arg> {
        Ok(match a {
            Arg::Expr(x) => Arg::Expr(self.rewrite(x, slots, extra)?),
            Arg::Group(g, inner) => {
                let mut out = Vec::with_capacity(inner.len());
                for i in inner {
                    out.push(self.rewrite_arg(i, slots, extra)?);
                }
                Arg::Group(g, out)
            }
            other => other,
        })
    }

    fn add(&mut self, e: Expr) -> Result<ExprId> {
        self.ir
            .add_expr(e)
            .map_err(|e| ExecError::internal(e.to_string()))
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The operator.

/// Where `AFTER MATCH SKIP` resumes.
#[derive(Clone, Debug)]
enum Skip {
    PastLastRow,
    ToNextRow,
    To {
        first: bool,
        vars: VarSet,
        name: String,
    },
}

/// A compiled `MATCH_RECOGNIZE`.
pub struct MatchSpec {
    /// The partition columns: positions in the input.
    pub partition: Vec<(usize, SortCol)>,
    pub order: Vec<(usize, SortCol)>,
    pub types: Vec<Type>,
    pub rows: RowsPerMatch,
    /// The output's types: the input's (`ALL ROWS`) or the partition columns', then the measures'.
    pub out_types: Vec<Type>,
    vars: Vec<String>,
    prog: Vec<Inst>,
    slots: usize,
    defines: Vec<Option<MExpr>>,
    measures: Vec<MExpr>,
    skip: Skip,
    history: bool,
}

/// The pieces of a `MatchRecognize` node, with positions in its input.
pub struct MatchParts<'a> {
    pub ir: &'a Ir,
    pub layout: &'a [ColId],
    pub types: Vec<Type>,
    pub partition: Vec<(usize, SortCol)>,
    pub order: Vec<(usize, SortCol)>,
    pub measures: Vec<(Type, ExprId)>,
    pub rows: RowsPerMatch,
    pub skip: &'a str,
    pub pattern: &'a RowPattern,
    pub subsets: &'a [(String, Vec<String>)],
    pub define: &'a [(String, ExprId)],
}

impl MatchSpec {
    pub fn new(p: MatchParts<'_>) -> Result<MatchSpec> {
        let mut vars: Vec<String> = Vec::new();
        for v in p.pattern.vars() {
            if !vars.contains(&v) {
                vars.push(v);
            }
        }
        for (v, _) in p.define {
            if !vars.contains(v) {
                vars.push(v.clone());
            }
        }
        if vars.len() > u16::MAX as usize {
            return Err(ExecError::not_supported("too many pattern variables"));
        }
        let mut c = Compiler {
            prog: Vec::new(),
            slots: 0,
            vars: &vars,
        };
        c.compile(p.pattern)?;
        c.emit(Inst::Match);
        let (prog, slots) = (c.prog, c.slots);
        let mut b = Builder {
            ir: p.ir.clone(),
            layout: p.layout,
            vars: &vars,
            subsets: p.subsets,
        };
        let mut defines: Vec<Option<MExpr>> = (0..vars.len()).map(|_| None).collect();
        let mut history = false;
        for (v, e) in p.define {
            let i = vars.iter().position(|x| x == v).unwrap_or(0);
            let m = b.build(*e)?;
            history |= reads_history(&m, i as u16);
            defines[i] = Some(m);
        }
        let mut measures = Vec::with_capacity(p.measures.len());
        for (_, e) in &p.measures {
            measures.push(b.build(*e)?);
        }
        let skip = match p.skip.trim() {
            "PAST LAST ROW" => Skip::PastLastRow,
            "TO NEXT ROW" => Skip::ToNextRow,
            s => {
                let (first, name) = if let Some(n) = s.strip_prefix("TO FIRST ") {
                    (true, n)
                } else if let Some(n) = s.strip_prefix("TO LAST ") {
                    (false, n)
                } else if let Some(n) = s.strip_prefix("TO ") {
                    (false, n)
                } else {
                    return Err(ExecError::internal(format!(
                        "unknown AFTER MATCH SKIP '{s}'"
                    )));
                };
                let name = name.trim().to_owned();
                Skip::To {
                    first,
                    vars: b.varset(&name)?,
                    name,
                }
            }
        };
        let mut out_types = if p.rows.all() {
            p.types.clone()
        } else {
            p.partition
                .iter()
                .map(|(i, _)| p.types[*i].clone())
                .collect()
        };
        out_types.extend(p.measures.iter().map(|(t, _)| t.clone()));
        Ok(MatchSpec {
            partition: p.partition,
            order: p.order,
            types: p.types,
            rows: p.rows,
            out_types,
            vars,
            prog,
            slots,
            defines,
            measures,
            skip,
            history,
        })
    }
}

/// What makes two threads the same: instruction, counters, exclusion depth and, when conditions read history,
/// the mapping so far.
type ThreadKey = (usize, Vec<u32>, u8, Vec<(u16, bool)>);

/// One thread of the Pike VM.
#[derive(Clone)]
struct Thread {
    pc: usize,
    counters: Vec<u32>,
    excl: u8,
    labels: Labels,
}

impl Thread {
    fn key(&self, history: bool) -> ThreadKey {
        let labels = if history {
            labels_vec(&self.labels)
                .into_iter()
                .map(|(_, v, x)| (v, x))
                .collect()
        } else {
            Vec::new()
        };
        (self.pc, self.counters.clone(), self.excl, labels)
    }
}

/// What the closure of a thread list yields, in preference order.
enum Event {
    Consume(Thread, u16),
    Match(Thread),
}

struct Matcher<'a> {
    spec: &'a MatchSpec,
    rows: &'a [Row],
    env: &'a Env,
    match_number: i64,
}

impl Matcher<'_> {
    /// Follows the instructions that consume no row from `t`, in preference order.
    fn closure(&self, t: Thread, pos: usize, seen: &mut HashSet<ThreadKey>, out: &mut Vec<Event>) {
        // An explicit stack, so deep patterns don't overflow the thread's stack; pushed in reverse preference.
        let mut stack = vec![t];
        while let Some(mut t) = stack.pop() {
            if !seen.insert(t.key(self.spec.history)) {
                continue;
            }
            match &self.spec.prog[t.pc] {
                Inst::Var(v) => out.push(Event::Consume(t.clone(), *v)),
                Inst::Match => out.push(Event::Match(t)),
                Inst::Jmp(x) => {
                    t.pc = *x;
                    stack.push(t);
                }
                Inst::Split(targets) => {
                    for x in targets.iter().rev() {
                        let mut u = t.clone();
                        u.pc = *x;
                        stack.push(u);
                    }
                }
                Inst::Start => {
                    if pos == 0 {
                        t.pc += 1;
                        stack.push(t);
                    }
                }
                Inst::End => {
                    if pos == self.rows.len() {
                        t.pc += 1;
                        stack.push(t);
                    }
                }
                Inst::ExclOn => {
                    t.excl = t.excl.saturating_add(1);
                    t.pc += 1;
                    stack.push(t);
                }
                Inst::ExclOff => {
                    t.excl = t.excl.saturating_sub(1);
                    t.pc += 1;
                    stack.push(t);
                }
                Inst::Reset(s) => {
                    t.counters[*s] = 0;
                    t.pc += 1;
                    stack.push(t);
                }
                Inst::Loop {
                    slot,
                    min,
                    max,
                    reluctant,
                    body,
                    exit,
                } => {
                    let c = t.counters[*slot];
                    let can_exit = c >= *min;
                    let can_loop = max.is_none_or(|m| c < m);
                    let mut order = Vec::with_capacity(2);
                    if *reluctant {
                        if can_exit {
                            order.push(*exit);
                        }
                        if can_loop {
                            order.push(*body);
                        }
                    } else {
                        if can_loop {
                            order.push(*body);
                        }
                        if can_exit {
                            order.push(*exit);
                        }
                    }
                    for x in order.into_iter().rev() {
                        let mut u = t.clone();
                        u.pc = x;
                        stack.push(u);
                    }
                }
                Inst::Inc {
                    slot,
                    min,
                    bounded,
                    head,
                } => {
                    let c = t.counters[*slot].saturating_add(1);
                    t.counters[*slot] = if *bounded { c } else { c.min(*min) };
                    t.pc = *head;
                    stack.push(t);
                }
                Inst::Perm { slot, items, exit } => {
                    let used = t.counters[*slot];
                    let all = if items.len() == 32 {
                        u32::MAX
                    } else {
                        (1u32 << items.len()) - 1
                    };
                    if used == all {
                        t.pc = *exit;
                        stack.push(t);
                    } else {
                        for (k, start) in items.iter().enumerate().rev() {
                            if used & (1 << k) == 0 {
                                let mut u = t.clone();
                                u.pc = *start;
                                stack.push(u);
                            }
                        }
                    }
                }
                Inst::PermDone { slot, bit, head } => {
                    t.counters[*slot] |= *bit;
                    t.pc = *head;
                    stack.push(t);
                }
            }
        }
    }

    /// Whether row `pos` can be mapped to `v` after `labels`.
    fn define(&self, v: u16, pos: usize, labels: &[(usize, u16, bool)]) -> Result<bool> {
        let Some(d) = &self.spec.defines[v as usize] else {
            return Ok(true);
        };
        let cx = Ctx {
            rows: self.rows,
            width: self.spec.types.len(),
            labels,
            cur: Some(pos),
            nav: None,
            match_number: self.match_number,
            vars: &self.spec.vars,
            env: self.env,
        };
        d.test(&cx)
    }

    /// The preferred match starting at `start`: its labels, or `None`.
    fn find(&self, start: usize, shared: &Shared) -> Result<Option<Vec<(usize, u16, bool)>>> {
        let mut threads = vec![Thread {
            pc: 0,
            counters: vec![0; self.spec.slots],
            excl: 0,
            labels: None,
        }];
        let mut found: Option<Labels> = None;
        let mut pos = start;
        // Condition results by (variable, row), when conditions read no history.
        let mut cache: std::collections::HashMap<(u16, usize), bool> =
            std::collections::HashMap::new();
        loop {
            shared.cancel.check()?;
            let mut events = Vec::new();
            let mut seen = HashSet::new();
            for t in threads.drain(..) {
                self.closure(t, pos, &mut seen, &mut events);
            }
            let mut next = Vec::new();
            for ev in events {
                match ev {
                    Event::Match(t) => {
                        found = Some(t.labels);
                        break;
                    }
                    Event::Consume(t, v) => {
                        if pos >= self.rows.len() {
                            continue;
                        }
                        let ok = if !self.spec.history {
                            match cache.get(&(v, pos)) {
                                Some(b) => *b,
                                None => {
                                    let mut l = labels_vec(&t.labels);
                                    l.push((pos, v, t.excl > 0));
                                    let b = self.define(v, pos, &l)?;
                                    cache.insert((v, pos), b);
                                    b
                                }
                            }
                        } else {
                            let mut l = labels_vec(&t.labels);
                            l.push((pos, v, t.excl > 0));
                            self.define(v, pos, &l)?
                        };
                        if ok {
                            let mut u = t;
                            u.labels = Some(Rc::new(Label {
                                row: pos,
                                var: v,
                                excluded: u.excl > 0,
                                prev: u.labels.take(),
                            }));
                            u.pc += 1;
                            next.push(u);
                        }
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            threads = next;
            pos += 1;
        }
        Ok(found.map(|l| labels_vec(&l)))
    }
}

/// Runs `MATCH_RECOGNIZE` over `flow`.
pub async fn match_recognize(
    spec: MatchSpec,
    flow: Flow,
    shared: &Shared,
    workers: &dyn Workers,
) -> Result<Rows> {
    let mut keys = spec.partition.clone();
    keys.extend(spec.order.iter().cloned());
    let sorted = if keys.is_empty() {
        crate::pipeline::collect(flow, shared, workers, OP, None).await?
    } else {
        sort(
            SortSpec {
                keys,
                types: spec.types.clone(),
            },
            flow,
            shared,
            workers,
        )
        .await?
    };
    let mut out = RowSpool::new(spec.out_types.clone(), shared, OP);
    let colls: Vec<Option<Arc<Collation>>> =
        spec.partition.iter().map(|(_, c)| c.coll.clone()).collect();
    let mut grant = shared.working_grant();
    let mut part: Vec<Row> = Vec::new();
    let mut held = 0u64;
    let mut part_key: Option<Vec<u8>> = None;
    for i in 0..sorted.parts.len() {
        for b in sorted.part(i)? {
            shared.cancel.check()?;
            for row in b.rows()? {
                let pvals: Row = spec
                    .partition
                    .iter()
                    .map(|(p, _)| row[*p].clone())
                    .collect();
                let key = eq_key(&pvals, &colls, true)?.unwrap_or_default();
                if part_key.as_ref().is_some_and(|k| *k != key) {
                    partition(&spec, &std::mem::take(&mut part), shared, &mut out)?;
                    grant.free(held);
                    held = 0;
                }
                part_key = Some(key);
                let bytes = row.iter().map(value_bytes).sum::<usize>() as u64 + 24;
                if !grant.try_use(bytes) {
                    return Err(ExecError::out_of_memory(
                        "a MATCH_RECOGNIZE partition doesn't fit in the query's memory grant",
                    ));
                }
                held += bytes;
                part.push(row);
            }
        }
    }
    if !part.is_empty() {
        partition(&spec, &part, shared, &mut out)?;
    }
    grant.free(held);
    let rows = out.into_rows()?;
    shared.stats.produced(OP, &rows);
    Ok(rows)
}

/// Matches one partition and writes its output rows.
fn partition(spec: &MatchSpec, rows: &[Row], shared: &Shared, out: &mut RowSpool) -> Result<()> {
    let env = shared.env.as_ref();
    let mut m = Matcher {
        spec,
        rows,
        env,
        match_number: 0,
    };
    let width = spec.types.len();
    let n = rows.len();
    let mut start = 0;
    // Rows before this one were part of a match (WITH UNMATCHED ROWS outputs the others).
    let mut covered = 0;
    let measure = |labels: &[(usize, u16, bool)], cur: Option<usize>, number: i64| -> Result<Row> {
        let cx = Ctx {
            rows,
            width,
            labels,
            cur,
            nav: None,
            match_number: number,
            vars: &spec.vars,
            env,
        };
        spec.measures.iter().map(|e| e.eval(&cx)).collect()
    };
    while start < n {
        m.match_number += 1;
        let found = m.find(start, shared)?;
        let Some(labels) = found else {
            m.match_number -= 1;
            if spec.rows == RowsPerMatch::AllWithUnmatched && start >= covered {
                let mut r = rows[start].clone();
                r.extend(std::iter::repeat_n(None, spec.measures.len()));
                out.push_values(&r)?;
            }
            start += 1;
            continue;
        };
        let number = m.match_number;
        if spec.rows.all() {
            if labels.is_empty() {
                if spec.rows != RowsPerMatch::AllOmitEmpty {
                    let mut r = rows[start].clone();
                    r.extend(measure(&[], None, number)?);
                    out.push_values(&r)?;
                }
            } else {
                for (k, (row, _, excluded)) in labels.iter().enumerate() {
                    if *excluded {
                        continue;
                    }
                    let mut r = rows[*row].clone();
                    r.extend(measure(&labels[..=k], Some(*row), number)?);
                    out.push_values(&r)?;
                }
            }
        } else {
            let mut r: Row = spec
                .partition
                .iter()
                .map(|(p, _)| rows[start][*p].clone())
                .collect();
            r.extend(measure(&labels, labels.last().map(|l| l.0), number)?);
            out.push_values(&r)?;
        }
        let end = labels.last().map_or(start, |l| l.0 + 1);
        covered = covered.max(end);
        start = match &spec.skip {
            Skip::PastLastRow => end.max(start + 1),
            Skip::ToNextRow => start + 1,
            Skip::To { first, vars, name } => {
                let mut it = labels.iter().filter(|(_, v, _)| vars.contains(v));
                let row = if *first { it.next() } else { it.next_back() };
                let Some((row, _, _)) = row else {
                    return Err(ExecError::skip_failed(format!(
                        "AFTER MATCH SKIP TO {}: the variable maps no row of the match",
                        name
                    )));
                };
                if *row == start {
                    return Err(ExecError::skip_failed(format!(
                        "AFTER MATCH SKIP TO {} would skip to the match's first row",
                        name
                    )));
                }
                *row
            }
        };
    }
    Ok(())
}
