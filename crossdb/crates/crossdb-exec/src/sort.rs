//! The external sort and top-N (DB 41 decisions 14 and 19).
//!
//! Each worker buffers its rows with their normalized, memcmp-comparable sort keys ([`crate::keys::sort_key`]).
//! When its grant runs out, it sorts what it holds and writes it to a spill file as a sorted run, with the key as
//! an extra column. At the end, the workers' runs in memory and in files are merged with a loser tree, [`FAN_IN`]
//! runs at a time: when there are more, groups of runs are merged into longer runs first (merge passes). Equal keys
//! keep their input order within a worker.
//!
//! Top-N (`LIMIT` over `ORDER BY`) keeps only the rows that can still be in the result, sorting and trimming its
//! buffer as it grows; it never spills.

use std::sync::Arc;

use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::error::{ExecError, Result};
use crate::eval::expr::Env;
use crate::grant::Grant;
use crate::keys::{SortCol, sort_key};
use crate::pipeline::{Flow, LocalSink, Part, RowSpool, Rows, Shared, Sink, run, take};
use crate::sched::{WorkerOut, Workers};
use crate::spill::{SpillFile, SpillReader};
use crate::vector::{Batch, BatchBuilder};

/// Runs merged at once.
pub const FAN_IN: usize = 64;
const OP: &str = "sort";

/// The sort keys, over the input flow.
#[derive(Clone)]
pub struct SortSpec {
    /// The key columns: positions in the input.
    pub keys: Vec<(usize, SortCol)>,
    pub types: Vec<Type>,
}

impl SortSpec {
    fn run_types(&self) -> Vec<Type> {
        let mut t = self.types.clone();
        t.push(Type::Binary);
        t
    }

    /// The sort key of each live row of `batch`.
    fn keys_of(&self, batch: &Batch, _env: &Env) -> Result<Vec<(usize, Vec<u8>)>> {
        let sc: Vec<SortCol> = self.keys.iter().map(|(_, c)| c.clone()).collect();
        let mut out = Vec::with_capacity(batch.len());
        for r in batch.live() {
            let mut vals = Vec::with_capacity(self.keys.len());
            for (c, _) in &self.keys {
                vals.push(batch.value(*c, r)?);
            }
            out.push((r, sort_key(&vals, &sc)?));
        }
        Ok(out)
    }
}

/// A sorted run.
enum Run {
    /// Sorted batches whose last column is the key.
    Mem(Vec<Batch>),
    File(SpillFile),
}

/// Rows buffered in memory: batches and (key, batch, row) entries.
#[derive(Default)]
struct Buffer {
    batches: Vec<Batch>,
    entries: Vec<(Vec<u8>, u32, u32)>,
    bytes: u64,
}

impl Buffer {
    /// The buffer's rows sorted, as batches with the key as the last column.
    fn sorted(&mut self, spec: &SortSpec) -> Result<Vec<Batch>> {
        let mut entries = std::mem::take(&mut self.entries);
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let n = spec.types.len();
        let mut b = BatchBuilder::new(&spec.run_types());
        let mut out = Vec::new();
        for (k, bi, r) in entries {
            let src = &self.batches[bi as usize];
            for c in 0..n {
                b.push_cell_from(c, src, c, r as usize)?;
            }
            b.push_value(n, Some(&Value::Binary(k)))?;
            b.end_row();
            if b.is_full() {
                out.push(b.finish());
            }
        }
        if let Some(last) = b.take() {
            out.push(last);
        }
        self.batches.clear();
        self.bytes = 0;
        Ok(out)
    }
}

struct SortSink {
    spec: Arc<SortSpec>,
    shared: Shared,
}

struct SortLocal {
    spec: Arc<SortSpec>,
    shared: Shared,
    buf: Buffer,
    runs: Vec<Run>,
    grant: Grant,
}

impl Sink for SortSink {
    fn local(&self, _w: usize) -> Result<Box<dyn LocalSink>> {
        Ok(Box::new(SortLocal {
            spec: Arc::clone(&self.spec),
            shared: self.shared.clone(),
            buf: Buffer::default(),
            runs: Vec::new(),
            grant: self.shared.working_grant(),
        }))
    }
}

impl SortLocal {
    /// Writes the buffer as a sorted run.
    fn spill(&mut self) -> Result<()> {
        if self.buf.entries.is_empty() {
            return Ok(());
        }
        let bytes = self.buf.bytes;
        let sorted = self.buf.sorted(&self.spec)?;
        let mut w = self.shared.spill.create(&self.spec.run_types())?;
        for b in &sorted {
            self.shared.cancel.check()?;
            w.push(b)?;
        }
        let f = w.finish()?;
        let fb = f.bytes();
        self.shared.stats.add(OP, |s| {
            s.spill_bytes += fb;
            s.spill_files += 1;
            s.spilled += 1;
        });
        self.runs.push(Run::File(f));
        self.grant.free(bytes);
        Ok(())
    }
}

impl LocalSink for SortLocal {
    fn push(&mut self, batch: Batch) -> Result<bool> {
        let batch = batch.compact()?;
        let keys = self.spec.keys_of(&batch, &self.shared.env)?;
        let bytes =
            batch.bytes() as u64 + keys.iter().map(|(_, k)| k.len() as u64 + 32).sum::<u64>();
        if !self.grant.try_use(bytes) {
            self.spill()?;
            if !self.grant.try_use(bytes) {
                // Even an empty buffer can't hold this batch: it becomes a run of its own.
                let mut one = Buffer::default();
                one.batches.push(batch);
                one.entries = keys.into_iter().map(|(r, k)| (k, 0, r as u32)).collect();
                let sorted = one.sorted(&self.spec)?;
                let mut w = self.shared.spill.create(&self.spec.run_types())?;
                for b in &sorted {
                    w.push(b)?;
                }
                let f = w.finish()?;
                let fb = f.bytes();
                self.shared.stats.add(OP, |s| {
                    s.spill_bytes += fb;
                    s.spill_files += 1;
                    s.spilled += 1;
                });
                self.runs.push(Run::File(f));
                return Ok(false);
            }
        }
        let bi = self.buf.batches.len() as u32;
        self.buf.batches.push(batch);
        self.buf
            .entries
            .extend(keys.into_iter().map(|(r, k)| (k, bi, r as u32)));
        self.buf.bytes += bytes;
        Ok(false)
    }

    fn finish(mut self: Box<Self>) -> Result<WorkerOut> {
        if !self.buf.entries.is_empty() {
            let spec = Arc::clone(&self.spec);
            let sorted = self.buf.sorted(&spec)?;
            self.runs.push(Run::Mem(sorted));
        }
        let runs = std::mem::take(&mut self.runs);
        let grant = std::mem::replace(&mut self.grant, self.shared.working_grant());
        Ok(Box::new((runs, grant)))
    }
}

/// Reads one run's rows in order.
struct Cursor {
    src: CursorSrc,
    batch: Option<Batch>,
    row: usize,
}

enum CursorSrc {
    Mem(std::vec::IntoIter<Batch>),
    /// The reader, and the file it reads (deleted when the cursor is done).
    File(SpillReader, #[allow(dead_code)] SpillFile),
}

impl Cursor {
    fn new(run: Run) -> Result<Cursor> {
        let src = match run {
            Run::Mem(b) => CursorSrc::Mem(b.into_iter()),
            Run::File(f) => CursorSrc::File(f.reader()?, f),
        };
        let mut c = Cursor {
            src,
            batch: None,
            row: 0,
        };
        c.load()?;
        Ok(c)
    }

    fn load(&mut self) -> Result<()> {
        loop {
            let next = match &mut self.src {
                CursorSrc::Mem(it) => it.next(),
                CursorSrc::File(r, _) => r.next_batch()?,
            };
            match next {
                Some(b) if b.is_empty() => continue,
                Some(b) => {
                    self.batch = Some(b);
                    self.row = 0;
                    return Ok(());
                }
                None => {
                    self.batch = None;
                    return Ok(());
                }
            }
        }
    }

    /// The current row's key, or `None` when the run is done.
    fn key(&self) -> Option<&[u8]> {
        let b = self.batch.as_ref()?;
        let kc = b.columns.len() - 1;
        Some(b.columns[kc].view_bytes(b.row(self.row)))
    }

    fn advance(&mut self) -> Result<()> {
        self.row += 1;
        if let Some(b) = &self.batch
            && self.row >= b.len()
        {
            self.load()?;
        }
        Ok(())
    }
}

/// A loser tree over cursors (Knuth, TAOCP vol. 3, 5.4.1): `tree[0]` is the current winner, `tree[1..k]` the
/// losers of each match. A finished cursor loses to every other; equal keys go to the lower cursor.
struct LoserTree {
    tree: Vec<usize>,
    k: usize,
}

fn less(cs: &[Cursor], a: usize, b: usize) -> bool {
    match (cs[a].key(), cs[b].key()) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(x), Some(y)) => x < y || (x == y && a < b),
    }
}

impl LoserTree {
    fn new(cs: &[Cursor]) -> LoserTree {
        let k = cs.len();
        let mut tree = vec![0; k.max(1)];
        if k > 1 {
            let mut win = vec![0usize; 2 * k];
            for i in 0..k {
                win[k + i] = i;
            }
            for t in (1..k).rev() {
                let (a, b) = (win[2 * t], win[2 * t + 1]);
                if less(cs, a, b) {
                    win[t] = a;
                    tree[t] = b;
                } else {
                    win[t] = b;
                    tree[t] = a;
                }
            }
            tree[0] = win[1];
        }
        LoserTree { tree, k }
    }

    fn winner(&self) -> usize {
        self.tree[0]
    }

    /// Replays the matches of cursor `i` after it advanced.
    fn replay(&mut self, cs: &[Cursor], i: usize) {
        let mut win = i;
        let mut t = (i + self.k) / 2;
        while t >= 1 {
            if less(cs, self.tree[t], win) {
                std::mem::swap(&mut self.tree[t], &mut win);
            }
            t /= 2;
        }
        self.tree[0] = win;
    }
}

/// Merges `runs` into `emit`, row by row: `emit(batch, physical row)`.
fn merge(
    runs: Vec<Run>,
    shared: &Shared,
    mut emit: impl FnMut(&Batch, usize) -> Result<()>,
) -> Result<()> {
    let mut cs = Vec::with_capacity(runs.len());
    for r in runs {
        cs.push(Cursor::new(r)?);
    }
    if cs.is_empty() {
        return Ok(());
    }
    let mut lt = LoserTree::new(&cs);
    let mut n = 0u64;
    loop {
        let w = lt.winner();
        if cs[w].key().is_none() {
            return Ok(());
        }
        n += 1;
        if n.is_multiple_of(crate::vector::VECTOR_SIZE as u64) {
            shared.cancel.check()?;
        }
        {
            let c = &cs[w];
            let b = c
                .batch
                .as_ref()
                .ok_or_else(|| ExecError::internal("merge cursor"))?;
            emit(b, b.row(c.row))?;
        }
        cs[w].advance()?;
        lt.replay(&cs, w);
    }
}

/// Merges groups of runs into longer runs until at most [`FAN_IN`] remain.
fn merge_passes(mut runs: Vec<Run>, spec: &SortSpec, shared: &Shared) -> Result<Vec<Run>> {
    while runs.len() > FAN_IN {
        let mut next = Vec::new();
        let mut it = runs.into_iter().peekable();
        while it.peek().is_some() {
            let group: Vec<Run> = it.by_ref().take(FAN_IN).collect();
            let mut w = shared.spill.create(&spec.run_types())?;
            let mut b = BatchBuilder::new(&spec.run_types());
            merge(group, shared, |src, r| {
                b.push_row_from(src, r)?;
                if b.is_full() {
                    w.push(&b.finish())?;
                }
                Ok(())
            })?;
            if let Some(last) = b.take() {
                w.push(&last)?;
            }
            let f = w.finish()?;
            let fb = f.bytes();
            shared.stats.add(OP, |s| {
                s.spill_bytes += fb;
                s.spill_files += 1;
            });
            next.push(Run::File(f));
        }
        runs = next;
    }
    Ok(runs)
}

/// Sorts `flow`'s rows; the result is ordered.
pub async fn sort(
    spec: SortSpec,
    flow: Flow,
    shared: &Shared,
    workers: &dyn Workers,
) -> Result<Rows> {
    let spec = Arc::new(spec);
    let outs = run(
        flow,
        Arc::new(SortSink {
            spec: Arc::clone(&spec),
            shared: shared.clone(),
        }),
        shared,
        workers,
        OP,
    )
    .await?;
    let mut runs = Vec::new();
    let mut grants = Vec::new();
    for o in outs {
        let (r, g): (Vec<Run>, Grant) = take(o)?;
        runs.extend(r);
        grants.push(g);
    }
    let formed = runs.len() as u64;
    shared.stats.add(OP, |s| s.sort_runs += formed);
    let runs = merge_passes(runs, &spec, shared)?;
    let n = spec.types.len();
    let cols: Vec<usize> = (0..n).collect();
    let mut out = RowSpool::new(spec.types.clone(), shared, OP);
    merge(runs, shared, |b, r| out.push_cells(b, &cols, r, &[]))?;
    drop(grants);
    let (parts, g): (Vec<Part>, Grant) = out.finish()?;
    let rows = Rows::new(spec.types.clone(), parts, vec![g]);
    shared.stats.produced(OP, &rows);
    Ok(rows)
}

/// What top-N keeps.
#[derive(Clone, Copy, Debug)]
pub struct TopN {
    /// Rows to skip, then rows to return.
    pub offset: u64,
    pub count: u64,
    /// Rows equal to the last one on the sort keys are kept too (`WITH TIES`).
    pub ties: bool,
}

impl TopN {
    fn keep(&self) -> usize {
        usize::try_from(self.offset.saturating_add(self.count)).unwrap_or(usize::MAX)
    }
}

type Keyed = (Vec<u8>, u64, Vec<Option<Value>>);

/// Sorts `rows` and keeps the first `n` (and the rows tied with the n-th when `ties`).
fn trim(rows: &mut Vec<Keyed>, n: usize, ties: bool) {
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    if rows.len() <= n {
        return;
    }
    if n == 0 {
        rows.clear();
        return;
    }
    let mut end = n;
    if ties {
        while end < rows.len() && rows[end].0 == rows[n - 1].0 {
            end += 1;
        }
    }
    rows.truncate(end);
}

struct TopSink {
    spec: Arc<SortSpec>,
    shared: Shared,
    top: TopN,
}

struct TopLocal {
    spec: Arc<SortSpec>,
    env: Arc<Env>,
    top: TopN,
    rows: Vec<Keyed>,
    seq: u64,
    worker: u64,
}

impl Sink for TopSink {
    fn local(&self, w: usize) -> Result<Box<dyn LocalSink>> {
        Ok(Box::new(TopLocal {
            spec: Arc::clone(&self.spec),
            env: Arc::clone(&self.shared.env),
            top: self.top,
            rows: Vec::new(),
            seq: 0,
            worker: w as u64,
        }))
    }
}

impl LocalSink for TopLocal {
    fn push(&mut self, batch: Batch) -> Result<bool> {
        let n = self.top.keep();
        for (r, k) in self.spec.keys_of(&batch, &self.env)? {
            let mut row = Vec::with_capacity(batch.columns.len());
            for c in 0..batch.columns.len() {
                row.push(batch.value(c, r)?);
            }
            self.rows.push((k, (self.worker << 48) | self.seq, row));
            self.seq += 1;
        }
        if self.rows.len() > n.saturating_mul(2).max(crate::vector::VECTOR_SIZE) {
            trim(&mut self.rows, n, self.top.ties);
        }
        Ok(false)
    }

    fn finish(mut self: Box<Self>) -> Result<WorkerOut> {
        trim(&mut self.rows, self.top.keep(), self.top.ties);
        Ok(Box::new(self.rows))
    }
}

/// The first rows of `flow` in sort order; the result is ordered.
pub async fn top_n(
    spec: SortSpec,
    top: TopN,
    flow: Flow,
    shared: &Shared,
    workers: &dyn Workers,
) -> Result<Rows> {
    let spec = Arc::new(spec);
    let outs = run(
        flow,
        Arc::new(TopSink {
            spec: Arc::clone(&spec),
            shared: shared.clone(),
            top,
        }),
        shared,
        workers,
        "top-n",
    )
    .await?;
    let mut all: Vec<Keyed> = Vec::new();
    for o in outs {
        all.extend(take::<Vec<Keyed>>(o)?);
    }
    trim(&mut all, top.keep(), top.ties);
    let mut out = RowSpool::new(spec.types.clone(), shared, "top-n");
    let skip = usize::try_from(top.offset).unwrap_or(usize::MAX);
    for (_, _, row) in all.into_iter().skip(skip) {
        out.push_values(&row)?;
    }
    let rows = out.into_rows()?;
    shared.stats.produced("top-n", &rows);
    Ok(rows)
}
