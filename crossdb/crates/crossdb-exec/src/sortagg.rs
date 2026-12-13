//! The sorted (streaming) aggregation (DB 42 decisions 1 and 17): its input arrives ordered so that rows of one
//! group are adjacent, as DB 46's planner proves from an index's key order or a sort below. It keeps one group's
//! states at a time and emits the group when the key changes, so it needs no hash table and never spills its
//! groups; its output spools like any other.
//!
//! It shares the per-row update with the hash aggregation ([`crate::hashagg::add_row`]), so every aggregate,
//! `FILTER`, `DISTINCT` and ordered call behaves the same on both paths.

use std::sync::{Arc, Mutex};

use crossdb_types::value::Value;

use crate::agg::State;
use crate::error::{ExecError, Result};
use crate::eval::expr::Env;
use crate::grant::Grant;
use crate::hashagg::{AggInput, AggSource, AggSpec, add_row, eval_inputs};
use crate::keys::eq_key;
use crate::pipeline::{LocalSink, RowSpool, Rows, Shared, Sink, run, take};
use crate::sched::{WorkerOut, Workers};
use crate::vector::Batch;

const OP: &str = "sorted aggregate";

/// The group being aggregated: its key, its group values and its aggregate states.
type OpenGroup = (Vec<u8>, Vec<Option<Value>>, Vec<State>);

struct SortAggSink {
    spec: Arc<AggSpec>,
    group: Arc<Vec<usize>>,
    aggs: Arc<Vec<Option<AggInput>>>,
    shared: Shared,
    /// Groups seen, for the metrics.
    groups: Arc<Mutex<u64>>,
}

struct SortAggLocal {
    spec: Arc<AggSpec>,
    env: Arc<Env>,
    group: Arc<Vec<usize>>,
    aggs: Arc<Vec<Option<AggInput>>>,
    /// The open group: its equality key, values and states.
    open: Option<OpenGroup>,
    out: RowSpool,
    grant: Grant,
    held: u64,
    groups: u64,
    total: Arc<Mutex<u64>>,
}

impl Sink for SortAggSink {
    fn local(&self, _w: usize) -> Result<Box<dyn LocalSink>> {
        Ok(Box::new(SortAggLocal {
            spec: Arc::clone(&self.spec),
            env: Arc::clone(&self.shared.env),
            group: Arc::clone(&self.group),
            aggs: Arc::clone(&self.aggs),
            open: None,
            out: RowSpool::new(self.spec.out_types(), &self.shared, OP),
            grant: self.shared.working_grant(),
            held: 0,
            groups: 0,
            total: Arc::clone(&self.groups),
        }))
    }
}

impl SortAggLocal {
    /// Emits the open group, if any.
    fn close(&mut self) -> Result<()> {
        if let Some((_, vals, states)) = self.open.take() {
            let mut row = vals;
            for (d, st) in self.spec.defs.iter().zip(states) {
                row.push(d.finish(st)?);
            }
            self.out.push_values(&row)?;
            self.grant.free(self.held);
            self.held = 0;
            self.groups += 1;
        }
        Ok(())
    }
}

impl LocalSink for SortAggLocal {
    fn push(&mut self, batch: Batch) -> Result<bool> {
        let inputs = eval_inputs(&self.aggs, &batch, &self.env)?;
        for r in batch.live() {
            let mut vals = Vec::with_capacity(self.group.len());
            for c in self.group.iter() {
                vals.push(batch.value(*c, r)?);
            }
            let key = eq_key(&vals, &self.spec.colls, true)?
                .ok_or_else(|| ExecError::internal("a group key with NULLs equal is never NULL"))?;
            if self.open.as_ref().is_none_or(|(k, _, _)| *k != key) {
                self.close()?;
                let mut states = Vec::with_capacity(self.spec.defs.len());
                for d in &self.spec.defs {
                    states.push(d.init()?);
                }
                self.open = Some((key, vals, states));
            }
            let (_, _, states) = self.open.as_mut().expect("opened above");
            let grow = add_row(&self.aggs, &self.spec.defs, &inputs, &batch, r, states)?;
            if grow > 0 {
                if !self.grant.try_use(grow) {
                    return Err(ExecError::out_of_memory(
                        "one aggregation group doesn't fit the query's memory",
                    ));
                }
                self.held += grow;
            }
        }
        Ok(false)
    }

    fn finish(mut self: Box<Self>) -> Result<WorkerOut> {
        self.close()?;
        *self.total.lock().unwrap_or_else(|p| p.into_inner()) += self.groups;
        let (parts, grant) = self.out.finish()?;
        Ok(Box::new((parts, grant)))
    }
}

/// Aggregates `source`, whose flow must be ordered with each group's rows adjacent. Returns the rows (group values,
/// then aggregates) in the input's group order, and the number of groups.
pub async fn sorted_aggregate(
    spec: AggSpec,
    source: AggSource,
    shared: &Shared,
    workers: &dyn Workers,
) -> Result<(Rows, u64)> {
    let mut flow = source.flow;
    // Adjacent groups need one worker in input order.
    flow.ordered = true;
    let spec = Arc::new(spec);
    let groups = Arc::new(Mutex::new(0u64));
    let sink = Arc::new(SortAggSink {
        spec: Arc::clone(&spec),
        group: Arc::new(source.group),
        aggs: Arc::new(source.aggs),
        shared: shared.clone(),
        groups: Arc::clone(&groups),
    });
    let outs = run(flow, sink, shared, workers, OP).await?;
    let mut parts = Vec::new();
    let mut grants = Vec::new();
    for o in outs {
        let (p, g): (Vec<crate::pipeline::Part>, Grant) = take(o)?;
        parts.extend(p);
        grants.push(g);
    }
    let n = *groups.lock().unwrap_or_else(|p| p.into_inner());
    if n == 0 && spec.global {
        let mut out = RowSpool::new(spec.out_types(), shared, OP);
        let mut row = Vec::with_capacity(spec.defs.len());
        for d in &spec.defs {
            row.push(d.finish(d.init()?)?);
        }
        out.push_values(&row)?;
        let (p, g) = out.finish()?;
        parts.extend(p);
        grants.push(g);
    }
    let rows = Rows::new(spec.out_types(), parts, grants);
    shared.stats.produced(OP, &rows);
    Ok((rows, n))
}
