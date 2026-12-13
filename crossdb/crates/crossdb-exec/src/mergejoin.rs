//! The merge join (DB 42 decisions 1 and 17): both inputs arrive ordered on the join's equality keys, ascending
//! with the same collations, as DB 46's planner proves from index key order or a sort. The join walks the two
//! inputs side by side, comparing each row's keys as `row-key/1` sort-key bytes (the same bytes the order was
//! made with), and pairs each run of equal left keys with the run of equal right keys, which it keeps in memory.
//! A key with a NULL matches nothing (SQL equality) but its row is still kept by an outer or anti join.
//!
//! Every join kind runs: inner, left, right, full, semi and anti, with the rest of the condition as a residual
//! tested on each pair. An input found out of order is an internal error rather than a wrong result.

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::sync::Arc;

use crossdb_ir::op::JoinKind;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::error::{ExecError, Result};
use crate::eval::expr::{Env, Program};
use crate::keys::{SortCol, sort_key};
use crate::pipeline::{RowSpool, Rows, Shared};

const OP: &str = "merge join";

type Row = Vec<Option<Value>>;

/// What a merge join computes.
pub struct MergeSpec {
    pub kind: JoinKind,
    /// The key columns of each side (positions), pairwise equal, in the order both inputs are sorted by.
    pub left_keys: Vec<usize>,
    pub right_keys: Vec<usize>,
    /// Each key's sort column: its type, collation and where the inputs put NULLs.
    pub cols: Vec<SortCol>,
    /// The rest of the condition, over the left columns then the right ones.
    pub residual: Vec<Program>,
    pub left_types: Vec<Type>,
    pub right_types: Vec<Type>,
}

/// What a merge join did, for the metrics.
#[derive(Clone, Copy, Debug, Default)]
pub struct MergeStats {
    /// Runs of equal keys found on both sides.
    pub matched_runs: u64,
    /// The longest right-side run held in memory.
    pub longest_run: u64,
}

/// Reads a materialized input row by row, part by part, checking that its keys never go down.
struct Cursor<'a> {
    rows: &'a Rows,
    part: usize,
    buf: VecDeque<Row>,
    keys: &'a [usize],
    cols: &'a [SortCol],
    last: Option<Vec<u8>>,
    side: &'static str,
}

/// A row with its sort key, or `None` as the key when a key value is NULL.
type Keyed = (Row, Option<Vec<u8>>);

impl<'a> Cursor<'a> {
    fn new(rows: &'a Rows, keys: &'a [usize], cols: &'a [SortCol], side: &'static str) -> Self {
        Cursor {
            rows,
            part: 0,
            buf: VecDeque::new(),
            keys,
            cols,
            last: None,
            side,
        }
    }

    fn next(&mut self) -> Result<Option<Keyed>> {
        while self.buf.is_empty() {
            if self.part >= self.rows.parts.len() {
                return Ok(None);
            }
            for b in self.rows.part(self.part)? {
                self.buf.extend(b.rows()?);
            }
            self.part += 1;
        }
        let row = self.buf.pop_front().expect("filled above");
        let vals: Row = self.keys.iter().map(|k| row[*k].clone()).collect();
        let key = sort_key(&vals, self.cols)?;
        if let Some(prev) = &self.last
            && key < *prev
        {
            return Err(ExecError::internal(format!(
                "the merge join's {} input isn't ordered on its keys",
                self.side
            )));
        }
        self.last = Some(key.clone());
        let key = (!vals.iter().any(Option::is_none)).then_some(key);
        Ok(Some((row, key)))
    }
}

struct Out<'a> {
    spec: &'a MergeSpec,
    spool: RowSpool,
}

impl Out<'_> {
    fn pair(&mut self, l: &Row, r: &Row) -> Result<()> {
        let mut row = l.clone();
        row.extend(r.iter().cloned());
        self.spool.push_values(&row)
    }

    /// A left row that matched nothing: kept by left, full and anti joins.
    fn unmatched_left(&mut self, l: &Row) -> Result<()> {
        match self.spec.kind {
            JoinKind::Left | JoinKind::Full => {
                let mut row = l.clone();
                row.extend(std::iter::repeat_n(None, self.spec.right_types.len()));
                self.spool.push_values(&row)
            }
            JoinKind::Anti => self.spool.push_values(l),
            _ => Ok(()),
        }
    }

    /// A right row that matched nothing: kept by right and full joins.
    fn unmatched_right(&mut self, r: &Row) -> Result<()> {
        if matches!(self.spec.kind, JoinKind::Right | JoinKind::Full) {
            let mut row: Row = vec![None; self.spec.left_types.len()];
            row.extend(r.iter().cloned());
            return self.spool.push_values(&row);
        }
        Ok(())
    }
}

/// Joins `left` and `right`, both ordered on their keys as `spec` says.
pub fn merge_join(
    spec: &MergeSpec,
    left: &Rows,
    right: &Rows,
    shared: &Shared,
) -> Result<(Rows, MergeStats)> {
    let env: Arc<Env> = Arc::clone(&shared.env);
    let mut out_types = spec.left_types.clone();
    let semi_anti = matches!(spec.kind, JoinKind::Semi | JoinKind::Anti);
    if !semi_anti {
        out_types.extend(spec.right_types.iter().cloned());
    }
    let mut out = Out {
        spec,
        spool: RowSpool::new(out_types, shared, OP),
    };
    let mut stats = MergeStats::default();
    let mut lc = Cursor::new(left, &spec.left_keys, &spec.cols, "left");
    let mut rc = Cursor::new(right, &spec.right_keys, &spec.cols, "right");
    let mut l = lc.next()?;
    let mut r = rc.next()?;
    let mut combined: Row = Vec::new();
    loop {
        shared.cancel.check()?;
        match (&l, &r) {
            (None, None) => break,
            (Some((lrow, _)), None) => {
                out.unmatched_left(lrow)?;
                l = lc.next()?;
            }
            (None, Some((rrow, _))) => {
                out.unmatched_right(rrow)?;
                r = rc.next()?;
            }
            (Some((lrow, None)), _) => {
                out.unmatched_left(lrow)?;
                l = lc.next()?;
            }
            (_, Some((rrow, None))) => {
                out.unmatched_right(rrow)?;
                r = rc.next()?;
            }
            (Some((lrow, Some(lk))), Some((rrow, Some(rk)))) => match lk.cmp(rk) {
                Ordering::Less => {
                    out.unmatched_left(lrow)?;
                    l = lc.next()?;
                }
                Ordering::Greater => {
                    out.unmatched_right(rrow)?;
                    r = rc.next()?;
                }
                Ordering::Equal => {
                    let key = lk.clone();
                    // The right run of this key, with a matched flag per row.
                    let mut run: Vec<(Row, bool)> = Vec::new();
                    while let Some((rrow, Some(rk))) = &r
                        && *rk == key
                    {
                        run.push((rrow.clone(), false));
                        r = rc.next()?;
                    }
                    stats.matched_runs += 1;
                    stats.longest_run = stats.longest_run.max(run.len() as u64);
                    while let Some((lrow, Some(lk))) = &l
                        && *lk == key
                    {
                        let mut matched = false;
                        for (rrow, flag) in run.iter_mut() {
                            combined.clear();
                            combined.extend(lrow.iter().cloned());
                            combined.extend(rrow.iter().cloned());
                            let mut ok = true;
                            for p in &spec.residual {
                                if p.test(&combined, &env)? != Some(true) {
                                    ok = false;
                                    break;
                                }
                            }
                            if !ok {
                                continue;
                            }
                            matched = true;
                            *flag = true;
                            match spec.kind {
                                JoinKind::Semi | JoinKind::Anti => break,
                                _ => out.pair(lrow, rrow)?,
                            }
                        }
                        match spec.kind {
                            JoinKind::Semi if matched => out.spool.push_values(lrow)?,
                            _ if !matched => out.unmatched_left(lrow)?,
                            _ => {}
                        }
                        l = lc.next()?;
                    }
                    for (rrow, flag) in &run {
                        if !flag {
                            out.unmatched_right(rrow)?;
                        }
                    }
                }
            },
        }
    }
    let rows = out.spool.into_rows()?;
    shared.stats.add(OP, |s| s.merge_runs += stats.matched_runs);
    shared.stats.produced(OP, &rows);
    Ok((rows, stats))
}
