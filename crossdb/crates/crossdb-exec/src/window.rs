//! The Window operator (DB 41 decisions 29, 50, 56 and 57).
//!
//! The input is sorted by the partition columns, then the window's `ORDER BY` keys, with the external sort (which
//! spills). The sorted rows are then read one partition at a time: rows that are equal on the order keys are
//! peers, and each function is computed for each row of the partition from its frame.
//!
//! - **Ranking** (`row_number`, `rank`, `dense_rank`, `percent_rank`, `cume_dist`, `ntile`) and **offset**
//!   (`lag`, `lead`) functions ignore the frame, as ISO SQL and PostgreSQL say
//!   ([Window Functions](https://www.postgresql.org/docs/current/functions-window.html)).
//! - **Value** functions (`first_value`, `last_value`, `nth_value`) and every **aggregate** read the frame's rows:
//!   `ROWS` counts rows, `GROUPS` counts peer groups, `RANGE` compares the single order key with the current row's
//!   value plus or minus the offset; `EXCLUDE` then removes the current row, its peer group or its other peers.
//!   Without a frame clause the frame is `RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW`.
//!
//! An aggregate over frames that don't start at the partition's first row reads each frame from a segment tree
//! over the partition (DB 42 decision 2) when its states merge exactly, and adds the frame's rows one by one
//! otherwise.
//!
//! A `RANGE` bound that overflows its type is unbounded in that direction, and a NULL order value only has its
//! peers in an offset frame, as in PostgreSQL. A partition is held in memory under the operator's grant; one that
//! doesn't fit is `CQ-EXEC-0002`.

use std::cmp::Ordering;
use std::sync::Arc;

use crossdb_ir::op::{FrameExclude, FrameUnits};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::agg::{AggDef, State, value_bytes};
use crate::error::{ExecError, Result};
use crate::eval::expr::{Env, Program};
use crate::eval::num::{self, Op};
use crate::eval::time::{self, TimeZone};
use crate::keys::{SortCol, eq_key, sort_key};
use crate::pipeline::{Flow, RowSpool, Rows, Shared};
use crate::sched::Workers;
use crate::sort::{SortSpec, sort};

const OP: &str = "window";

/// A frame offset, evaluated once per query.
#[derive(Clone, Debug)]
pub enum Offset {
    /// A `ROWS` or `GROUPS` count.
    Count(u64),
    /// A `RANGE` offset, in the order key's type (an interval for a date or time key).
    Range(Value),
}

/// A frame bound with its offset evaluated.
#[derive(Clone, Debug)]
pub enum Bound {
    UnboundedPreceding,
    Preceding(Offset),
    CurrentRow,
    Following(Offset),
    UnboundedFollowing,
}

/// A frame with its offsets evaluated.
#[derive(Clone, Debug)]
pub struct WinFrame {
    pub units: FrameUnits,
    pub start: Bound,
    pub end: Bound,
    pub exclude: Option<FrameExclude>,
}

impl WinFrame {
    /// The frame without a frame clause.
    pub fn default_frame() -> WinFrame {
        WinFrame {
            units: FrameUnits::Range,
            start: Bound::UnboundedPreceding,
            end: Bound::CurrentRow,
            exclude: None,
        }
    }
}

/// One window function.
pub struct WinFunc {
    /// The function's name, lower case.
    pub func: String,
    /// The arguments, compiled over the input's layout.
    pub args: Vec<Program>,
    /// The result type.
    pub ty: Type,
    pub frame: WinFrame,
    /// The aggregate, when the function is one.
    pub agg: Option<AggDef>,
}

/// The window functions that share a partitioning and an order.
pub struct WindowSpec {
    /// The partition columns: positions in the input, with their collations.
    pub partition: Vec<(usize, SortCol)>,
    /// The order keys: positions in the input.
    pub order: Vec<(usize, SortCol)>,
    pub funcs: Vec<WinFunc>,
    /// The input's types.
    pub types: Vec<Type>,
}

/// Whether `func` is a window function that isn't an aggregate.
pub fn is_window_function(func: &str) -> bool {
    matches!(
        func,
        "row_number"
            | "rank"
            | "dense_rank"
            | "percent_rank"
            | "cume_dist"
            | "ntile"
            | "lag"
            | "lead"
            | "first_value"
            | "last_value"
            | "nth_value"
    )
}

/// Runs the window functions over `flow`: the result is the input's columns, then one column per function.
pub async fn window(
    spec: WindowSpec,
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
    let mut out_types = spec.types.clone();
    out_types.extend(spec.funcs.iter().map(|f| f.ty.clone()));
    let mut out = RowSpool::new(out_types, shared, OP);
    let colls: Vec<Option<Arc<Collation>>> =
        spec.partition.iter().map(|(_, c)| c.coll.clone()).collect();
    let mut grant = shared.working_grant();
    let mut part: Vec<Vec<Option<Value>>> = Vec::new();
    let mut held = 0u64;
    let mut part_key: Option<Vec<u8>> = None;
    let mut trees = 0u64;
    for i in 0..sorted.parts.len() {
        for b in sorted.part(i)? {
            shared.cancel.check()?;
            for row in b.rows()? {
                let pvals: Vec<Option<Value>> = spec
                    .partition
                    .iter()
                    .map(|(p, _)| row[*p].clone())
                    .collect();
                let key = eq_key(&pvals, &colls, true)?.unwrap_or_default();
                if part_key.as_ref().is_some_and(|k| *k != key) {
                    finish_partition(
                        &spec,
                        std::mem::take(&mut part),
                        &shared.env,
                        &mut out,
                        &mut trees,
                    )?;
                    grant.free(held);
                    held = 0;
                }
                part_key = Some(key);
                let bytes = row.iter().map(value_bytes).sum::<usize>() as u64 + 24;
                if !grant.try_use(bytes) {
                    return Err(ExecError::out_of_memory(
                        "a window partition doesn't fit in the query's memory grant",
                    ));
                }
                held += bytes;
                part.push(row);
            }
        }
    }
    if !part.is_empty() {
        finish_partition(&spec, part, &shared.env, &mut out, &mut trees)?;
    }
    grant.free(held);
    let rows = out.into_rows()?;
    shared.stats.add(OP, |s| s.segment_trees += trees);
    shared.stats.produced(OP, &rows);
    Ok(rows)
}

/// The peer groups of a partition: each row's group, and each group's first row and end.
struct Peers {
    group: Vec<usize>,
    starts: Vec<usize>,
    ends: Vec<usize>,
}

impl Peers {
    fn of(spec: &WindowSpec, rows: &[Vec<Option<Value>>]) -> Result<Peers> {
        let cols: Vec<SortCol> = spec.order.iter().map(|(_, c)| c.clone()).collect();
        let mut group = Vec::with_capacity(rows.len());
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        let mut last: Option<Vec<u8>> = None;
        for (i, r) in rows.iter().enumerate() {
            let vals: Vec<Option<Value>> = spec.order.iter().map(|(p, _)| r[*p].clone()).collect();
            let k = sort_key(&vals, &cols)?;
            if last.as_ref() != Some(&k) {
                if !starts.is_empty() {
                    ends.push(i);
                }
                starts.push(i);
                last = Some(k);
            }
            group.push(starts.len() - 1);
        }
        if !starts.is_empty() {
            ends.push(rows.len());
        }
        Ok(Peers {
            group,
            starts,
            ends,
        })
    }
}

/// A `RANGE` comparison value: a value, or a time of day in ticks (bounds over `TIME` don't wrap at midnight).
enum RKey {
    V(Value),
    Ticks(i64),
}

fn rkey(v: &Value) -> RKey {
    match v {
        Value::Time(t) => RKey::Ticks(t.ticks()),
        Value::TimeTz(t) => RKey::Ticks(t.utc_ticks()),
        v => RKey::V(v.clone()),
    }
}

fn rcmp(a: &RKey, b: &RKey, zone: &TimeZone) -> Result<Ordering> {
    let o = match (a, b) {
        (RKey::Ticks(x), RKey::Ticks(y)) => Some(x.cmp(y)),
        (RKey::V(x), RKey::V(y)) if num::is_numeric_value(x) => num::cmp(x, y),
        (RKey::V(x), RKey::V(y)) => time::cmp(x, y, zone),
        _ => None,
    };
    o.ok_or_else(|| ExecError::internal("a RANGE frame compares values it can't order"))
}

/// `v + off` (or `- off`); `None` when the result overflows (the bound is then unbounded).
fn range_bound(v: &Value, off: &Value, add: bool, ty: &Type, zone: &TimeZone) -> Option<RKey> {
    let op = if add { Op::Add } else { Op::Sub };
    match (rkey(v), off) {
        (RKey::Ticks(t), Value::IntervalDs(i)) => {
            let d = if add {
                t.checked_add(i.0)
            } else {
                t.checked_sub(i.0)
            };
            d.map(RKey::Ticks)
        }
        (RKey::V(x), _) if num::is_numeric_value(&x) => {
            num::arith(op, &x, off, ty).ok().map(RKey::V)
        }
        (RKey::V(x), _) => {
            let rty = if matches!(x, Value::Date(_)) && matches!(off, Value::IntervalDs(_)) {
                Type::Timestamp
            } else {
                ty.clone()
            };
            time::arith(op, &x, off, &rty, zone).ok().map(RKey::V)
        }
        _ => None,
    }
}

/// Computes each function for the rows of one partition and writes the rows out.
fn finish_partition(
    spec: &WindowSpec,
    rows: Vec<Vec<Option<Value>>>,
    env: &Env,
    out: &mut RowSpool,
    trees: &mut u64,
) -> Result<()> {
    let n = rows.len();
    if n == 0 {
        return Ok(());
    }
    let peers = Peers::of(spec, &rows)?;
    let mut results: Vec<Vec<Option<Value>>> = Vec::with_capacity(spec.funcs.len());
    for f in &spec.funcs {
        // The arguments of every row.
        let mut args: Vec<Vec<Option<Value>>> = Vec::with_capacity(n);
        for r in &rows {
            let mut a = Vec::with_capacity(f.args.len());
            for p in &f.args {
                a.push(p.eval(r, env)?);
            }
            args.push(a);
        }
        results.push(compute(spec, f, &rows, &args, &peers, env, trees)?);
    }
    for (i, mut r) in rows.into_iter().enumerate() {
        for res in &results {
            r.push(res[i].clone());
        }
        out.push_values(&r)?;
    }
    Ok(())
}

/// A positive count argument (`ntile`, `nth_value`) or `None` for NULL.
fn count_arg(v: &Option<Value>, bad: fn(String) -> ExecError, what: &str) -> Result<Option<u64>> {
    let Some(v) = v else {
        return Ok(None);
    };
    let i =
        num::to_i64(v).ok_or_else(|| ExecError::out_of_range(format!("{what} is out of range")))?;
    if i <= 0 {
        return Err(bad(format!("{what} must be greater than zero")));
    }
    Ok(Some(i as u64))
}

fn compute(
    spec: &WindowSpec,
    f: &WinFunc,
    rows: &[Vec<Option<Value>>],
    args: &[Vec<Option<Value>>],
    peers: &Peers,
    env: &Env,
    trees: &mut u64,
) -> Result<Vec<Option<Value>>> {
    let n = rows.len();
    let ngroups = peers.starts.len();
    let int = |x: usize| Some(Value::Int64(x as i64));
    Ok(match f.func.as_str() {
        "row_number" => (0..n).map(|i| int(i + 1)).collect(),
        "rank" => (0..n)
            .map(|i| int(peers.starts[peers.group[i]] + 1))
            .collect(),
        "dense_rank" => (0..n).map(|i| int(peers.group[i] + 1)).collect(),
        "percent_rank" => (0..n)
            .map(|i| {
                let rank = peers.starts[peers.group[i]];
                let p = if n > 1 {
                    rank as f64 / (n - 1) as f64
                } else {
                    0.0
                };
                Some(Value::Float64(p))
            })
            .collect(),
        "cume_dist" => (0..n)
            .map(|i| Some(Value::Float64(peers.ends[peers.group[i]] as f64 / n as f64)))
            .collect(),
        "ntile" => {
            // PostgreSQL reads NTILE's argument once per partition, from its first row.
            let Some(k) = count_arg(&args[0][0], ExecError::invalid_ntile, "NTILE's argument")?
            else {
                return Ok(vec![None; n]);
            };
            let k = k as usize;
            let q = n / k;
            let r = n % k;
            (0..n)
                .map(|i| {
                    let b = if q == 0 {
                        i
                    } else if i < r * (q + 1) {
                        i / (q + 1)
                    } else {
                        r + (i - r * (q + 1)) / q
                    };
                    int(b + 1)
                })
                .collect()
        }
        "lag" | "lead" => {
            let mut out = Vec::with_capacity(n);
            for (i, a) in args.iter().enumerate() {
                // A negative offset reads the other way, as in PostgreSQL.
                let off = match a.get(1) {
                    None => 1,
                    Some(None) => {
                        out.push(None);
                        continue;
                    }
                    Some(Some(v)) => num::to_i64(v)
                        .ok_or_else(|| ExecError::out_of_range("the offset is out of range"))?,
                };
                let off = if f.func == "lag" {
                    off.checked_neg()
                } else {
                    Some(off)
                };
                let j = off.and_then(|o| (i as i64).checked_add(o));
                let v = match j {
                    Some(j) if j >= 0 && (j as usize) < n => args[j as usize][0].clone(),
                    _ => a.get(2).cloned().flatten(),
                };
                out.push(v);
            }
            out
        }
        _ => {
            let frames = Frames::new(spec, f, rows, peers, env)?;
            match f.func.as_str() {
                "first_value" | "last_value" | "nth_value" => {
                    let mut out = Vec::with_capacity(n);
                    for i in 0..n {
                        let nth = if f.func == "nth_value" {
                            match count_arg(
                                &args[i][1],
                                ExecError::invalid_nth,
                                "NTH_VALUE's argument",
                            )? {
                                None => {
                                    out.push(None);
                                    continue;
                                }
                                Some(k) => k as usize,
                            }
                        } else {
                            1
                        };
                        let ranges = frames.of(i)?;
                        let pick = if f.func == "last_value" {
                            ranges.iter().rev().find(|(a, b)| a < b).map(|(_, b)| b - 1)
                        } else {
                            let mut left = nth;
                            let mut found = None;
                            for (a, b) in &ranges {
                                let len = b.saturating_sub(*a);
                                if left <= len {
                                    found = Some(a + left - 1);
                                    break;
                                }
                                left -= len;
                            }
                            found
                        };
                        out.push(pick.and_then(|j| args[j][0].clone()));
                    }
                    out
                }
                _ => aggregate(f, args, &frames, n, ngroups, trees)?,
            }
        }
    })
}

/// Each row's frame, as row ranges of the partition.
struct Frames<'a> {
    frame: &'a WinFrame,
    peers: &'a Peers,
    n: usize,
    /// For `RANGE` with an offset: each row's order key, the rows whose key isn't NULL, and the key's direction.
    range: Option<RangeKeys>,
    zone: TimeZone,
}

struct RangeKeys {
    keys: Vec<Option<Value>>,
    nonnull: (usize, usize),
    desc: bool,
    ty: Type,
}

impl<'a> Frames<'a> {
    fn new(
        spec: &WindowSpec,
        f: &'a WinFunc,
        rows: &[Vec<Option<Value>>],
        peers: &'a Peers,
        env: &Env,
    ) -> Result<Frames<'a>> {
        let has_offset = |b: &Bound| matches!(b, Bound::Preceding(_) | Bound::Following(_));
        let range = if f.frame.units == FrameUnits::Range
            && (has_offset(&f.frame.start) || has_offset(&f.frame.end))
        {
            let [(p, col)] = spec.order.as_slice() else {
                return Err(ExecError::internal(
                    "a RANGE frame with an offset needs exactly one ORDER BY key",
                ));
            };
            let keys: Vec<Option<Value>> = rows.iter().map(|r| r[*p].clone()).collect();
            let lo = keys.iter().position(Option::is_some).unwrap_or(keys.len());
            let hi = keys.iter().rposition(Option::is_some).map_or(lo, |x| x + 1);
            Some(RangeKeys {
                keys,
                nonnull: (lo, hi),
                desc: col.desc,
                ty: col.ty.clone(),
            })
        } else {
            None
        };
        Ok(Frames {
            frame: &f.frame,
            peers,
            n: rows.len(),
            range,
            zone: env.zone,
        })
    }

    /// Row `i`'s frame before `EXCLUDE`: `[start, end)`.
    fn bounds(&self, i: usize) -> Result<(usize, usize)> {
        let n = self.n;
        let g = self.peers.group[i];
        let last = self.peers.starts.len() - 1;
        let count = |o: &Offset| match o {
            Offset::Count(k) => usize::try_from(*k).unwrap_or(usize::MAX),
            Offset::Range(_) => 0,
        };
        let start = match &self.frame.start {
            Bound::UnboundedPreceding => 0,
            Bound::UnboundedFollowing => n,
            Bound::CurrentRow => match self.frame.units {
                FrameUnits::Rows => i,
                _ => self.peers.starts[g],
            },
            Bound::Preceding(o) => match self.frame.units {
                FrameUnits::Rows => i.saturating_sub(count(o)),
                FrameUnits::Groups => self.peers.starts[g.saturating_sub(count(o))],
                FrameUnits::Range => self.range_edge(i, o, true, true)?,
            },
            Bound::Following(o) => match self.frame.units {
                FrameUnits::Rows => i.saturating_add(count(o)).min(n),
                FrameUnits::Groups => {
                    let t = g.saturating_add(count(o));
                    if t > last { n } else { self.peers.starts[t] }
                }
                FrameUnits::Range => self.range_edge(i, o, false, true)?,
            },
        };
        let end = match &self.frame.end {
            Bound::UnboundedPreceding => 0,
            Bound::UnboundedFollowing => n,
            Bound::CurrentRow => match self.frame.units {
                FrameUnits::Rows => i + 1,
                _ => self.peers.ends[g],
            },
            Bound::Preceding(o) => match self.frame.units {
                FrameUnits::Rows => (i + 1).saturating_sub(count(o)),
                FrameUnits::Groups => match g.checked_sub(count(o)) {
                    Some(t) => self.peers.ends[t],
                    None => 0,
                },
                FrameUnits::Range => self.range_edge(i, o, true, false)?,
            },
            Bound::Following(o) => match self.frame.units {
                FrameUnits::Rows => i.saturating_add(count(o)).saturating_add(1).min(n),
                FrameUnits::Groups => self.peers.ends[g.saturating_add(count(o)).min(last)],
                FrameUnits::Range => self.range_edge(i, o, false, false)?,
            },
        };
        Ok((start, end))
    }

    /// A `RANGE` offset bound of row `i`: the first row in the frame (`is_start`) or the end of the frame.
    fn range_edge(&self, i: usize, o: &Offset, preceding: bool, is_start: bool) -> Result<usize> {
        let rk = self
            .range
            .as_ref()
            .ok_or_else(|| ExecError::internal("a RANGE offset without its keys"))?;
        let Offset::Range(off) = o else {
            return Err(ExecError::internal("a RANGE frame with a row count"));
        };
        let g = self.peers.group[i];
        let Some(v) = &rk.keys[i] else {
            // A NULL order value: only its peers.
            return Ok(if is_start {
                self.peers.starts[g]
            } else {
                self.peers.ends[g]
            });
        };
        let (lo, hi) = rk.nonnull;
        // PRECEDING moves against the sort order: down for ascending keys, up for descending ones.
        let add = preceding == rk.desc;
        let Some(bound) = range_bound(v, off, add, &rk.ty, &self.zone) else {
            // Overflow: unbounded in that direction, over the non-NULL rows.
            return Ok(if preceding { lo } else { hi });
        };
        let dir = |j: usize| -> Result<Ordering> {
            let k = rk.keys[j].as_ref().map(rkey).ok_or_else(|| {
                ExecError::internal("a NULL key inside the non-NULL rows of a partition")
            })?;
            let o = rcmp(&k, &bound, &self.zone)?;
            Ok(if rk.desc { o.reverse() } else { o })
        };
        // The first row (in sort order) not before the bound, or the first row after it.
        let (mut a, mut b) = (lo, hi);
        while a < b {
            let m = a + (b - a) / 2;
            let o = dir(m)?;
            let before = if is_start {
                o == Ordering::Less
            } else {
                o != Ordering::Greater
            };
            if before {
                a = m + 1;
            } else {
                b = m;
            }
        }
        Ok(a)
    }

    /// Row `i`'s frame after `EXCLUDE`, as ranges in order.
    fn of(&self, i: usize) -> Result<Vec<(usize, usize)>> {
        let (s, e) = self.bounds(i)?;
        if s >= e {
            return Ok(Vec::new());
        }
        let g = self.peers.group[i];
        let (gs, ge) = (self.peers.starts[g], self.peers.ends[g]);
        let cut = |x: usize, y: usize| -> Vec<(usize, usize)> {
            let mut v = Vec::new();
            if s < x.min(e) {
                v.push((s, x.min(e)));
            }
            if y.max(s) < e {
                v.push((y.max(s), e));
            }
            v
        };
        Ok(match self.frame.exclude {
            None => vec![(s, e)],
            Some(FrameExclude::CurrentRow) => cut(i, i + 1),
            Some(FrameExclude::Group) => cut(gs, ge),
            Some(FrameExclude::Ties) => {
                let mut v = cut(gs, ge);
                if s <= i && i < e {
                    v.push((i, i + 1));
                    v.sort();
                }
                v
            }
        })
    }
}

/// A segment tree over one partition's rows for one aggregate (DB 42 decision 2): each leaf is one row's state,
/// each inner node the merge of its two children, so any frame's state is the merge of O(log n) nodes, left to
/// right. Built only for aggregates whose merge is exact ([`AggDef::merges_exactly`]), so it gives the same
/// results as adding the frame's rows one by one.
struct SegTree<'d> {
    def: &'d AggDef,
    size: usize,
    /// Node 1 is the root, node `k`'s children are `2k` and `2k + 1`, and the leaves start at `size`. `None` is the
    /// state of no rows.
    nodes: Vec<Option<State>>,
}

impl<'d> SegTree<'d> {
    fn new(def: &'d AggDef, args: &[Vec<Option<Value>>]) -> Result<SegTree<'d>> {
        let size = args.len().next_power_of_two().max(1);
        let mut t = SegTree {
            def,
            size,
            nodes: vec![None; 2 * size],
        };
        for (i, a) in args.iter().enumerate() {
            let mut st = def.init()?;
            def.update(&mut st, a.clone(), Vec::new())?;
            t.nodes[size + i] = Some(st);
        }
        for k in (1..size).rev() {
            t.nodes[k] = t.combine(t.nodes[2 * k].clone(), &t.nodes[2 * k + 1])?;
        }
        Ok(t)
    }

    /// `a` followed by `b`.
    fn combine(&self, a: Option<State>, b: &Option<State>) -> Result<Option<State>> {
        Ok(match (a, b) {
            (a, None) => a,
            (None, b) => b.clone(),
            (Some(mut a), Some(b)) => {
                self.def.merge(&mut a, b.clone())?;
                Some(a)
            }
        })
    }

    /// Adds the state of rows `a..b` to `acc`.
    fn add(&self, acc: Option<State>, a: usize, b: usize) -> Result<Option<State>> {
        let mut left = acc;
        let mut right = Vec::new();
        let (mut l, mut r) = (a + self.size, b + self.size);
        while l < r {
            if l & 1 == 1 {
                left = self.combine(left, &self.nodes[l])?;
                l += 1;
            }
            if r & 1 == 1 {
                r -= 1;
                right.push(r);
            }
            l >>= 1;
            r >>= 1;
        }
        for k in right.into_iter().rev() {
            left = self.combine(left, &self.nodes[k])?;
        }
        Ok(left)
    }

    /// The aggregate over the row ranges, in order.
    fn value(&self, ranges: &[(usize, usize)]) -> Result<Option<Value>> {
        let mut acc = None;
        for (a, b) in ranges {
            acc = self.add(acc, *a, *b)?;
        }
        let st = match acc {
            Some(st) => st,
            None => self.def.init()?,
        };
        self.def.finish(st)
    }
}

/// The aggregate over the row ranges, adding the rows one by one: the oracle the segment tree is tested against,
/// and the way for aggregates the tree doesn't serve.
fn recompute(
    def: &AggDef,
    args: &[Vec<Option<Value>>],
    ranges: &[(usize, usize)],
) -> Result<Option<Value>> {
    let mut st = def.init()?;
    for (a, b) in ranges {
        for row in &args[*a..*b] {
            def.update(&mut st, row.clone(), Vec::new())?;
        }
    }
    def.finish(st)
}

/// An aggregate over each row's frame. A frame that starts at the partition's first row and excludes nothing
/// grows as the rows go, so its state is carried from row to row. Other frames are read from a segment tree when
/// the aggregate merges exactly, and aggregated row by row otherwise; either way the last result is reused when
/// the frame doesn't change.
fn aggregate(
    f: &WinFunc,
    args: &[Vec<Option<Value>>],
    frames: &Frames<'_>,
    n: usize,
    _ngroups: usize,
    trees: &mut u64,
) -> Result<Vec<Option<Value>>> {
    let def = f.agg.as_ref().ok_or_else(|| {
        ExecError::not_supported(format!("the window function {} is not supported", f.func))
    })?;
    let mut out = Vec::with_capacity(n);
    let growing = matches!(f.frame.start, Bound::UnboundedPreceding) && f.frame.exclude.is_none();
    if growing {
        let mut st: State = def.init()?;
        let mut upto = 0usize;
        let mut last: Option<(usize, Option<Value>)> = None;
        for i in 0..n {
            let (_, e) = frames.bounds(i)?;
            if let Some((le, v)) = &last
                && *le == e
            {
                out.push(v.clone());
                continue;
            }
            if e < upto {
                // The frame shrank (an end before the current row): start again.
                st = def.init()?;
                upto = 0;
            }
            while upto < e {
                def.update(&mut st, args[upto].clone(), Vec::new())?;
                upto += 1;
            }
            let v = def.finish(st.clone())?;
            last = Some((e, v.clone()));
            out.push(v);
        }
        return Ok(out);
    }
    type Last = (Vec<(usize, usize)>, Option<Value>);
    let mut last: Option<Last> = None;
    let tree = if def.merges_exactly() {
        *trees += 1;
        Some(SegTree::new(def, args)?)
    } else {
        None
    };
    for i in 0..n {
        let ranges = frames.of(i)?;
        if let Some((lr, v)) = &last
            && *lr == ranges
        {
            out.push(v.clone());
            continue;
        }
        let v = match &tree {
            Some(t) => t.value(&ranges)?,
            None => recompute(def, args, &ranges)?,
        };
        last = Some((ranges, v.clone()));
        out.push(v);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(func: &str, ty: Type, arg: Type) -> AggDef {
        AggDef {
            func: func.into(),
            ty,
            arg_tys: vec![arg],
            words: Vec::new(),
            distinct: false,
            ordered: false,
            coll: None,
            col: None,
        }
    }

    /// A small deterministic generator (xorshift), so the test needs no crate.
    struct Gen(u64);

    impl Gen {
        fn next(&mut self, m: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % m
        }
    }

    /// The segment tree gives what adding the rows one by one gives, for every exact aggregate, over random
    /// frames of one to three ranges (frames with EXCLUDE have up to three), with NULL inputs.
    #[test]
    fn segment_trees_match_recomputation() {
        let defs = [
            def("count", Type::Int64, Type::Int32),
            def("sum", Type::Int64, Type::Int32),
            def(
                "avg",
                Type::Decimal {
                    precision: 38,
                    scale: 6,
                },
                Type::Int32,
            ),
            def("min", Type::Int32, Type::Int32),
            def("max", Type::Int32, Type::Int32),
            def("any_value", Type::Int32, Type::Int32),
        ];
        let mut g = Gen(0x9e37_79b9_7f4a_7c15);
        for n in [0usize, 1, 2, 3, 7, 8, 9, 100, 257] {
            let args: Vec<Vec<Option<Value>>> = (0..n)
                .map(|_| match g.next(5) {
                    0 => vec![None],
                    _ => vec![Some(Value::Int32(g.next(1000) as i32 - 500))],
                })
                .collect();
            for d in &defs {
                assert!(d.merges_exactly(), "{}", d.func);
                let t = SegTree::new(d, &args).unwrap();
                for _ in 0..200 {
                    let mut cuts: Vec<usize> = (0..1 + 2 * g.next(3) as usize)
                        .map(|_| g.next(n as u64 + 1) as usize)
                        .collect();
                    cuts.push(g.next(n as u64 + 1) as usize);
                    cuts.sort();
                    let ranges: Vec<(usize, usize)> = cuts
                        .chunks(2)
                        .filter(|c| c.len() == 2)
                        .map(|c| (c[0], c[1]))
                        .collect();
                    assert_eq!(
                        t.value(&ranges).unwrap(),
                        recompute(d, &args, &ranges).unwrap(),
                        "{} over {ranges:?} of {n}",
                        d.func
                    );
                }
            }
        }
        assert!(!def("sum", Type::Float64, Type::Float64).merges_exactly());
        assert!(!def("var_pop", Type::Float64, Type::Int32).merges_exactly());
        assert!(!def("array_agg", Type::Int32, Type::Int32).merges_exactly());
    }
}
