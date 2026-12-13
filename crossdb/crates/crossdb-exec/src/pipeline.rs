//! Push-based pipelines (DB 41 decisions 6 and 9).
//!
//! A [`Flow`] is a pipeline being built: a [`Source`] that hands out morsels, then streaming [`Step`]s (filter,
//! project, constant columns) applied to each batch. A pipeline breaker (hash join, hash aggregation, sort, limit,
//! the result) runs the flow into a [`Sink`] with [`run`]: one task per worker, each taking morsels from a shared
//! [`Dispenser`], pushing each batch through the steps into its own [`LocalSink`]; the breaker then merges the
//! workers' parts.
//!
//! [`Rows`] are rows materialized by a breaker: batches in memory, under a memory grant, or in `exec-spill/1` files
//! once the grant runs out ([`Spool`]). A flow whose rows are ordered (a sort's output) runs on one worker, so its
//! order holds.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossdb_ir::ColId;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::cancel::CancelToken;
use crate::error::{ExecError, Result};
use crate::eval::expr::{Env, Program};
use crate::grant::{Grant, QueryMemory};
use crate::progress::{Progress, QueryStats};
use crate::sched::{Dispenser, WorkerOut, Workers};
use crate::source::{IndexRead, TableSource};
use crate::spill::{SpillDir, SpillFile, SpillWriter};
use crate::vector::{Batch, BatchBuilder, Elements, Vector};

/// What every pipeline of a query shares.
#[derive(Clone)]
pub struct Shared {
    pub env: Arc<Env>,
    pub memory: Arc<QueryMemory>,
    pub spill: SpillDir,
    pub cancel: CancelToken,
    pub progress: Arc<Progress>,
    pub stats: Arc<QueryStats>,
    /// Pipelines aren't listed in the progress handle (an inner side run once per outer row).
    pub quiet: bool,
    /// The workers the pipelines run on.
    pub workers: usize,
}

impl Shared {
    /// A worker's grant for an operator's working memory (hash tables, sort buffers, merges): at most its share of
    /// half the query's memory. The other half is for materialized rows ([`Spool`]), so concurrent workers and the
    /// rows waiting to be read don't starve each other.
    pub fn working_grant(&self) -> Grant {
        let cap = (self.memory.limit() / 2 / self.workers.max(1) as u64).max(1);
        self.memory.grant_capped(cap)
    }
}

/// One part of materialized rows.
#[derive(Debug)]
pub enum Part {
    Mem(Batch),
    File(SpillFile),
}

/// Rows a breaker materialized, with the grants that hold their memory.
#[derive(Debug)]
pub struct Rows {
    pub types: Vec<Type>,
    pub parts: Vec<Part>,
    _grants: Vec<Grant>,
}

impl Rows {
    pub fn new(types: Vec<Type>, parts: Vec<Part>, grants: Vec<Grant>) -> Rows {
        Rows {
            types,
            parts,
            _grants: grants,
        }
    }

    pub fn empty(types: Vec<Type>) -> Rows {
        Rows::new(types, Vec::new(), Vec::new())
    }

    /// The rows of each of `all`, in order, as one.
    pub fn concat(types: Vec<Type>, all: Vec<Rows>) -> Rows {
        let mut parts = Vec::new();
        let mut grants = Vec::new();
        for r in all {
            parts.extend(r.parts);
            grants.extend(r._grants);
        }
        Rows::new(types, parts, grants)
    }

    /// Part `i`'s batches.
    pub fn part(&self, i: usize) -> Result<Vec<Batch>> {
        match &self.parts[i] {
            Part::Mem(b) => Ok(vec![b.clone()]),
            Part::File(f) => {
                let mut r = f.reader()?;
                let mut out = Vec::new();
                while let Some(b) = r.next_batch()? {
                    out.push(b);
                }
                Ok(out)
            }
        }
    }

    /// Every batch, in order.
    pub fn batches(&self) -> Result<Vec<Batch>> {
        let mut out = Vec::new();
        for i in 0..self.parts.len() {
            out.extend(self.part(i)?);
        }
        Ok(out)
    }

    /// The live rows.
    pub fn row_count(&self) -> u64 {
        self.parts
            .iter()
            .map(|p| match p {
                Part::Mem(b) => b.len() as u64,
                Part::File(f) => f.rows(),
            })
            .sum()
    }

    /// Every row as values, in order.
    pub fn values(&self) -> Result<Vec<Vec<Option<Value>>>> {
        let mut out = Vec::new();
        for b in self.batches()? {
            out.extend(b.rows()?);
        }
        Ok(out)
    }
}

/// Where a pipeline's rows come from.
#[derive(Clone)]
pub enum Source {
    /// A table: a full scan in morsels, or one index read.
    Table {
        table: Arc<dyn TableSource>,
        cols: Vec<usize>,
        read: Option<Box<IndexRead>>,
    },
    /// Materialized rows: each part is a morsel.
    Rows(Arc<Rows>),
    /// Batches built by the plan (`VALUES`): each is a morsel.
    Batches(Arc<Vec<Batch>>),
}

impl Source {
    pub fn morsels(&self) -> usize {
        match self {
            Source::Table { read: Some(_), .. } => 1,
            Source::Table { table, .. } => table.morsels(),
            Source::Rows(r) => r.parts.len(),
            Source::Batches(b) => b.len(),
        }
    }

    pub fn morsel(&self, m: usize) -> Result<Vec<Batch>> {
        match self {
            Source::Table {
                table,
                cols,
                read: Some(read),
            } => table.read(read, cols),
            Source::Table {
                table, cols, read, ..
            } => {
                debug_assert!(read.is_none());
                table.scan(m, cols)
            }
            Source::Rows(r) => r.part(m),
            Source::Batches(b) => Ok(vec![b[m].clone()]),
        }
    }
}

/// One projected column: a column of the input, or an expression.
#[derive(Clone, Debug)]
pub enum Item {
    Col(usize),
    Expr(Program),
}

/// A streaming step.
#[derive(Clone, Debug)]
pub enum Step {
    /// Keeps the rows where the predicate is true.
    Filter(Program),
    /// Computes the output columns.
    Project(Vec<Item>),
    /// Appends constant columns: the outer row's values inside an `Apply` or an index nested-loop join.
    Append(Vec<(Type, Option<Value>)>),
    /// Casts columns to other types (a set operation's inputs to its result types): (position, target type).
    Cast(Vec<(usize, Type)>),
    /// `EXPLAIN ANALYZE`: counts the rows plan node `.1` produced (DB 46b); the batch passes unchanged.
    Count(Arc<crate::progress::NodeCounts>, usize),
}

impl Step {
    /// Applies the step to `batch`.
    pub fn apply(&self, mut batch: Batch, env: &Env) -> Result<Batch> {
        match self {
            Step::Filter(p) => {
                let sel = p.filter(&batch, env)?;
                batch.sel = Some(sel);
                Ok(batch)
            }
            Step::Project(items) => {
                if items.is_empty() {
                    return Ok(Batch::rows_only(batch.len()));
                }
                let mut els: Elements = (*batch.elements).clone();
                let mut cols = Vec::with_capacity(items.len());
                for it in items {
                    cols.push(match it {
                        Item::Col(i) => batch.columns[*i].clone(),
                        Item::Expr(p) => p.eval_batch(&batch, env, &mut els)?,
                    });
                }
                Ok(Batch::with_sel(
                    cols,
                    Arc::new(els),
                    batch.physical_len(),
                    batch.sel.clone(),
                ))
            }
            Step::Append(consts) => {
                let n = if batch.columns.is_empty() {
                    batch.len()
                } else {
                    batch.physical_len()
                };
                let sel = if batch.columns.is_empty() {
                    None
                } else {
                    batch.sel.clone()
                };
                let mut els: Elements = (*batch.elements).clone();
                let mut cols = std::mem::take(&mut batch.columns);
                for (ty, v) in consts {
                    let mut vec = Vector::with_capacity(ty.clone(), n);
                    for _ in 0..n {
                        vec.push(v.as_ref(), &mut els)?;
                    }
                    cols.push(vec);
                }
                if cols.is_empty() {
                    return Ok(Batch::rows_only(n));
                }
                Ok(Batch::with_sel(cols, Arc::new(els), n, sel))
            }
            Step::Cast(casts) => {
                let ce = env.cast_env();
                let mut els: Elements = (*batch.elements).clone();
                for (c, to) in casts {
                    let from = batch.columns[*c].ty.clone();
                    let n = batch.physical_len();
                    let mut v = Vector::with_capacity(to.clone(), n);
                    for r in 0..n {
                        let x = batch.value(*c, r)?;
                        let y = match x {
                            Some(x) => Some(crate::eval::cast::cast(&x, &from, to, &ce)?),
                            None => None,
                        };
                        v.push(y.as_ref(), &mut els)?;
                    }
                    batch.columns[*c] = v;
                }
                batch.elements = Arc::new(els);
                Ok(batch)
            }
            Step::Count(counts, node) => {
                counts.add(*node, batch.len() as u64);
                Ok(batch)
            }
        }
    }
}

/// A pipeline being built.
#[derive(Clone)]
pub struct Flow {
    pub source: Source,
    pub steps: Vec<Step>,
    /// The column each batch position holds.
    pub layout: Vec<ColId>,
    pub types: Vec<Type>,
    /// The rows are in an order that must be kept: the flow runs on one worker.
    pub ordered: bool,
    /// The order the rows are known to be in (DB 42 decision 17), which a merge join or sorted aggregation above
    /// relies on instead of sorting; empty when none is known. Only meaningful when `ordered` is set.
    pub sorted: crossdb_opt::Order,
    /// DB 37's cardinality of the rows, for progress.
    pub card: (u64, Option<u64>),
}

impl Flow {
    /// The batch position of column `c`.
    pub fn pos(&self, c: ColId) -> Option<usize> {
        self.layout.iter().position(|x| *x == c)
    }

    /// A flow over materialized rows.
    pub fn rows(rows: Arc<Rows>, layout: Vec<ColId>, ordered: bool) -> Flow {
        let types = rows.types.clone();
        let n = rows.row_count();
        Flow {
            source: Source::Rows(rows),
            steps: Vec::new(),
            layout,
            types,
            ordered,
            sorted: crossdb_opt::Order::new(),
            card: (n, Some(n)),
        }
    }

    /// Adds a projection to the columns `cols` (positions of the current layout).
    pub fn select(&mut self, cols: &[usize]) {
        if cols.len() == self.layout.len() && cols.iter().enumerate().all(|(i, c)| i == *c) {
            return;
        }
        self.steps
            .push(Step::Project(cols.iter().map(|c| Item::Col(*c)).collect()));
        self.layout = cols.iter().map(|c| self.layout[*c]).collect();
        self.types = cols.iter().map(|c| self.types[*c].clone()).collect();
        self.keep_sorted();
    }

    /// Cuts `sorted` at the first column the layout no longer holds.
    pub fn keep_sorted(&mut self) {
        let keep = self
            .sorted
            .iter()
            .take_while(|o| self.layout.contains(&o.col))
            .count();
        self.sorted.truncate(keep);
    }

    /// Whether the rows are known to be in an order that starts with `want`.
    pub fn sorted_on(&self, want: &[crossdb_opt::OrdCol]) -> bool {
        self.ordered && self.sorted.len() >= want.len() && self.sorted[..want.len()] == *want
    }
}

/// A pipeline breaker's per-worker part.
pub trait LocalSink: Send {
    /// Takes one batch; true when the sink needs no more input.
    fn push(&mut self, batch: Batch) -> Result<bool>;
    /// The worker's part, for the breaker to merge.
    fn finish(self: Box<Self>) -> Result<WorkerOut>;
}

/// A pipeline breaker.
pub trait Sink: Send + Sync {
    fn local(&self, worker: usize) -> Result<Box<dyn LocalSink>>;
}

/// Runs `flow` into `sink` on every worker and returns the workers' parts.
pub async fn run(
    flow: Flow,
    sink: Arc<dyn Sink>,
    shared: &Shared,
    workers: &dyn Workers,
    name: &str,
) -> Result<Vec<WorkerOut>> {
    shared.cancel.check()?;
    let morsels = flow.source.morsels();
    let progress = if shared.quiet {
        Progress::detached(name, morsels as u64, flow.card)
    } else {
        shared.progress.start(name, morsels as u64, flow.card)
    };
    // A node whose output this pipeline carries has run, even if it produces no rows (DB 46b decision 7).
    for s in &flow.steps {
        if let Step::Count(counts, node) = s {
            counts.started(*node);
        }
    }
    let dispenser = Dispenser::new(morsels);
    let ordered = flow.ordered;
    let source = flow.source;
    let steps = Arc::new(flow.steps);
    let env = Arc::clone(&shared.env);
    let cancel = shared.cancel.clone();
    let stats = Arc::clone(&shared.stats);
    let op = name.to_owned();
    let d = Arc::clone(&dispenser);
    let task: crate::sched::Task = Arc::new(move |w: usize| {
        let mut local = sink.local(w)?;
        if ordered && w != 0 {
            return local.finish();
        }
        let r = (|| -> Result<()> {
            while let Some(m) = d.take() {
                cancel.check()?;
                let mut rows = 0u64;
                let mut batches = 0u64;
                for b in source.morsel(m)? {
                    let mut b = b;
                    for s in steps.iter() {
                        if b.is_empty() {
                            break;
                        }
                        b = s.apply(b, &env)?;
                    }
                    if b.is_empty() {
                        continue;
                    }
                    rows += b.len() as u64;
                    batches += 1;
                    if local.push(b)? {
                        d.stop();
                    }
                }
                d.finished();
                progress.morsel_done(w);
                progress.add_rows(rows);
                stats.add(&op, |s| {
                    s.morsels += 1;
                    s.rows += rows;
                    s.batches += batches;
                });
            }
            Ok(())
        })();
        if let Err(e) = r {
            d.stop();
            return Err(e);
        }
        local.finish()
    });
    let out = workers.run(task).await;
    // A cancel seen by any worker wins over the errors it caused elsewhere.
    shared.cancel.check()?;
    out
}

/// Downcasts a worker's part.
pub fn take<T: 'static>(out: WorkerOut) -> Result<T> {
    out.downcast::<T>()
        .map(|b| *b)
        .map_err(|_| ExecError::internal("a worker returned another sink's part"))
}

/// Batches kept in memory under a grant; once the grant runs out, every later batch goes to one spill file, so
/// the order of the batches pushed is kept.
pub struct Spool {
    types: Vec<Type>,
    parts: Vec<Part>,
    grant: Grant,
    memory: Arc<QueryMemory>,
    spill: SpillDir,
    writer: Option<SpillWriter>,
    op: String,
    stats: Arc<QueryStats>,
}

impl Spool {
    pub fn new(types: Vec<Type>, shared: &Shared, op: &str) -> Spool {
        Spool {
            types,
            parts: Vec::new(),
            grant: shared.memory.grant(),
            memory: Arc::clone(&shared.memory),
            spill: shared.spill.clone(),
            writer: None,
            op: op.to_owned(),
            stats: Arc::clone(&shared.stats),
        }
    }

    pub fn push(&mut self, batch: Batch) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let batch = batch.compact()?;
        if let Some(w) = &mut self.writer {
            return w.push(&batch);
        }
        // Materialized rows keep in memory only while the query holds less than half its limit, so the working
        // memory of the hash tables and sorts that read them later isn't taken by rows waiting to be read.
        let bytes = batch.bytes() as u64;
        if self.memory.held().saturating_add(bytes) <= self.memory.limit() / 2
            && self.grant.try_use(bytes)
        {
            self.parts.push(Part::Mem(batch));
            return Ok(());
        }
        let mut w = self.spill.create(&self.types)?;
        w.push(&batch)?;
        self.writer = Some(w);
        Ok(())
    }

    /// Whether the spool has spilled.
    pub fn spilled(&self) -> bool {
        self.writer.is_some()
    }

    pub fn finish(mut self) -> Result<(Vec<Part>, Grant)> {
        if let Some(w) = self.writer.take() {
            let f = w.finish()?;
            let bytes = f.bytes();
            self.stats.add(&self.op, |s| {
                s.spill_bytes += bytes;
                s.spill_files += 1;
            });
            self.parts.push(Part::File(f));
        }
        Ok((self.parts, self.grant))
    }

    /// The spooled rows.
    pub fn into_rows(self) -> Result<Rows> {
        let types = self.types.clone();
        let (parts, grant) = self.finish()?;
        Ok(Rows::new(types, parts, vec![grant]))
    }
}

/// A [`Spool`] filled a row at a time.
pub struct RowSpool {
    builder: BatchBuilder,
    spool: Spool,
}

impl RowSpool {
    pub fn new(types: Vec<Type>, shared: &Shared, op: &str) -> RowSpool {
        RowSpool {
            builder: BatchBuilder::new(&types),
            spool: Spool::new(types, shared, op),
        }
    }

    pub fn push_values(&mut self, row: &[Option<Value>]) -> Result<()> {
        self.builder.push_values(row)?;
        self.flush_if_full()
    }

    /// Appends physical row `r` of `src` (same columns).
    pub fn push_row_from(&mut self, src: &Batch, r: usize) -> Result<()> {
        self.builder.push_row_from(src, r)?;
        self.flush_if_full()
    }

    /// Appends the cells `cols` of physical row `r` of `src`, then `extra` values.
    pub fn push_cells(
        &mut self,
        src: &Batch,
        cols: &[usize],
        r: usize,
        extra: &[Option<Value>],
    ) -> Result<()> {
        for (i, c) in cols.iter().enumerate() {
            self.builder.push_cell_from(i, src, *c, r)?;
        }
        for (k, v) in extra.iter().enumerate() {
            self.builder.push_value(cols.len() + k, v.as_ref())?;
        }
        self.builder.end_row();
        self.flush_if_full()
    }

    /// The builder, to push cells directly; call [`RowSpool::end_row`] after.
    pub fn builder(&mut self) -> &mut BatchBuilder {
        &mut self.builder
    }

    pub fn end_row(&mut self) -> Result<()> {
        self.builder.end_row();
        self.flush_if_full()
    }

    fn flush_if_full(&mut self) -> Result<()> {
        if self.builder.is_full() {
            let b = self.builder.finish();
            self.spool.push(b)?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<(Vec<Part>, Grant)> {
        if let Some(b) = self.builder.take() {
            self.spool.push(b)?;
        }
        self.spool.finish()
    }

    pub fn into_rows(mut self) -> Result<Rows> {
        if let Some(b) = self.builder.take() {
            self.spool.push(b)?;
        }
        self.spool.into_rows()
    }
}

/// The sink that materializes a flow's rows ([`Spool`] per worker), optionally stopping once `stop_after` rows
/// arrived (a `LIMIT` with no order).
pub struct Collect {
    pub types: Vec<Type>,
    pub shared: Shared,
    pub op: String,
    pub stop_after: Option<u64>,
    pub seen: Arc<AtomicU64>,
}

impl Collect {
    pub fn new(types: Vec<Type>, shared: &Shared, op: &str, stop_after: Option<u64>) -> Collect {
        Collect {
            types,
            shared: shared.clone(),
            op: op.to_owned(),
            stop_after,
            seen: Arc::new(AtomicU64::new(0)),
        }
    }
}

struct CollectLocal {
    spool: Spool,
    stop_after: Option<u64>,
    seen: Arc<AtomicU64>,
}

impl Sink for Collect {
    fn local(&self, _worker: usize) -> Result<Box<dyn LocalSink>> {
        Ok(Box::new(CollectLocal {
            spool: Spool::new(self.types.clone(), &self.shared, &self.op),
            stop_after: self.stop_after,
            seen: Arc::clone(&self.seen),
        }))
    }
}

impl LocalSink for CollectLocal {
    fn push(&mut self, batch: Batch) -> Result<bool> {
        let n = batch.len() as u64;
        self.spool.push(batch)?;
        let total = self.seen.fetch_add(n, Ordering::Relaxed) + n;
        Ok(self.stop_after.is_some_and(|s| total >= s))
    }

    fn finish(self: Box<Self>) -> Result<WorkerOut> {
        Ok(Box::new(self.spool.finish()?))
    }
}

/// Materializes `flow`.
pub async fn collect(
    flow: Flow,
    shared: &Shared,
    workers: &dyn Workers,
    name: &str,
    stop_after: Option<u64>,
) -> Result<Rows> {
    let types = flow.types.clone();
    let sink = Arc::new(Collect::new(types.clone(), shared, name, stop_after));
    let outs = run(flow, sink, shared, workers, name).await?;
    let mut parts = Vec::new();
    let mut grants = Vec::new();
    for o in outs {
        let (p, g): (Vec<Part>, Grant) = take(o)?;
        parts.extend(p);
        grants.push(g);
    }
    Ok(Rows::new(types, parts, grants))
}
