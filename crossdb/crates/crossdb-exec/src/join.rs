//! The radix-partitioned hash join (DB 41 decisions 14 and 18).
//!
//! The build side's rows are split into [`FANOUT`] partitions by bits of their key's hash. Each worker keeps its
//! partitions in memory under its grant; when the grant runs out it writes its largest partition to a spill file,
//! and every later row of that partition goes to the file too. After the build, each partition held wholly in
//! memory gets a hash table. Probe rows of those partitions are joined at once; probe rows of a spilled partition
//! are written to that partition's probe file. Each spilled partition is then joined on its own: its build rows are
//! loaded into a hash table if they fit the grant, or both its sides are split again by the next bits of the hash
//! (recursively, up to [`MAX_DEPTH`] levels).
//!
//! Every join kind runs on either build side: the probe side's unmatched rows are emitted as they are probed, and
//! the build side's matched or unmatched rows (outer joins, semi and anti joins with the left side as build) once
//! every probe row has been seen, from flags set as rows match.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crossdb_ir::op::JoinKind;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::error::{ExecError, Result};
use crate::eval::expr::{Env, Program};
use crate::grant::Grant;
use crate::keys::{eq_key, hash};
use crate::pipeline::{Flow, LocalSink, Part, RowSpool, Rows, Shared, Sink, Spool, run, take};
use crate::sched::{Dispenser, WorkerOut, Workers};
use crate::spill::{SpillFile, SpillWriter};
use crate::vector::{Batch, BatchBuilder};

/// Partitions per level: 4 bits of the hash.
pub const FANOUT: usize = 16;
const BITS: u32 = 4;
/// The most levels of partitioning: a partition still too large after them is an out-of-memory error.
pub const MAX_DEPTH: u32 = 8;

const OP: &str = "hash join";

fn partition_of(h: u64, depth: u32) -> usize {
    ((h >> (depth * BITS)) as usize) & (FANOUT - 1)
}

/// What a hash join computes.
pub struct JoinSpec {
    pub kind: JoinKind,
    /// The left input is the build side.
    pub build_left: bool,
    /// The key expressions of each side, over that side's flow.
    pub left_keys: Vec<Program>,
    pub right_keys: Vec<Program>,
    /// The collation of each key.
    pub colls: Vec<Option<Arc<Collation>>>,
    /// The rest of the join condition's conjuncts, over the left columns then the right ones.
    pub residual: Vec<Program>,
    pub left_types: Vec<Type>,
    pub right_types: Vec<Type>,
}

impl JoinSpec {
    fn build_keys(&self) -> &[Program] {
        if self.build_left {
            &self.left_keys
        } else {
            &self.right_keys
        }
    }

    fn probe_keys(&self) -> &[Program] {
        if self.build_left {
            &self.right_keys
        } else {
            &self.left_keys
        }
    }

    fn build_types(&self) -> &[Type] {
        if self.build_left {
            &self.left_types
        } else {
            &self.right_types
        }
    }

    fn probe_types(&self) -> &[Type] {
        if self.build_left {
            &self.right_types
        } else {
            &self.left_types
        }
    }

    /// The output columns: both sides, or the left one for semi and anti joins.
    pub fn out_types(&self) -> Vec<Type> {
        let mut t = self.left_types.clone();
        if !matches!(self.kind, JoinKind::Semi | JoinKind::Anti) {
            t.extend(self.right_types.iter().cloned());
        }
        t
    }

    /// The probe side's unmatched rows are emitted.
    fn probe_keeps_unmatched(&self) -> bool {
        match self.kind {
            JoinKind::Full => true,
            JoinKind::Left | JoinKind::Anti => !self.build_left,
            JoinKind::Right => self.build_left,
            _ => false,
        }
    }

    /// The build side's rows are emitted at the end: unmatched (outer, anti) or matched (semi).
    fn build_emits(&self) -> Option<bool> {
        match self.kind {
            JoinKind::Full => Some(false),
            JoinKind::Left | JoinKind::Anti if self.build_left => Some(false),
            JoinKind::Right if !self.build_left => Some(false),
            JoinKind::Semi if self.build_left => Some(true),
            _ => None,
        }
    }
}

/// The equality keys of the live rows of `batch`: `None` for a row with a NULL key, which matches nothing.
fn keys_of(
    batch: &Batch,
    progs: &[Program],
    colls: &[Option<Arc<Collation>>],
    env: &Env,
) -> Result<Vec<(usize, Option<Vec<u8>>)>> {
    let mut els = (*batch.elements).clone();
    let mut cols = Vec::with_capacity(progs.len());
    for p in progs {
        cols.push(p.eval_batch(batch, env, &mut els)?);
    }
    let mut out = Vec::with_capacity(batch.len());
    for r in batch.live() {
        let mut vals = Vec::with_capacity(cols.len());
        for c in &cols {
            vals.push(c.get(r, &els)?);
        }
        out.push((r, eq_key(&vals, colls, false)?));
    }
    Ok(out)
}

/// The rows `rows` (physical) of `batch`, densely.
fn subset(batch: &Batch, rows: &[usize]) -> Result<Batch> {
    let types: Vec<Type> = batch.columns.iter().map(|c| c.ty.clone()).collect();
    if types.is_empty() {
        return Ok(Batch::rows_only(rows.len()));
    }
    let mut b = BatchBuilder::new(&types);
    for r in rows {
        b.push_row_from(batch, *r)?;
    }
    Ok(b.finish())
}

/// One partition's rows: batches in memory and spill files.
#[derive(Default)]
struct PartRows {
    mem: Vec<Batch>,
    files: Vec<SpillFile>,
}

impl PartRows {
    fn bytes(&self) -> u64 {
        self.mem.iter().map(|b| b.bytes() as u64).sum::<u64>()
            + self.files.iter().map(SpillFile::bytes).sum::<u64>()
    }

    fn batches(&self) -> Result<Vec<Batch>> {
        let mut out = self.mem.clone();
        for f in &self.files {
            let mut r = f.reader()?;
            while let Some(b) = r.next_batch()? {
                out.push(b);
            }
        }
        Ok(out)
    }
}

/// Rows split into partitions by key hash, held in memory under a grant until it runs out.
struct Partitioner {
    types: Vec<Type>,
    depth: u32,
    mem: Vec<Vec<Batch>>,
    mem_bytes: Vec<u64>,
    writers: Vec<Option<SpillWriter>>,
    grant: Option<Grant>,
    shared: Shared,
    spilled: u64,
}

impl Partitioner {
    /// `grant`: `None` writes every partition straight to its file (a probe side's rows of spilled partitions,
    /// or a repartition).
    fn new(types: Vec<Type>, depth: u32, grant: Option<Grant>, shared: &Shared) -> Partitioner {
        Partitioner {
            types,
            depth,
            mem: (0..FANOUT).map(|_| Vec::new()).collect(),
            mem_bytes: vec![0; FANOUT],
            writers: (0..FANOUT).map(|_| None).collect(),
            grant,
            shared: shared.clone(),
            spilled: 0,
        }
    }

    fn write(&mut self, p: usize, b: &Batch) -> Result<()> {
        if self.writers[p].is_none() {
            self.writers[p] = Some(self.shared.spill.create(&self.types)?);
        }
        self.writers[p].as_mut().map_or(Ok(()), |w| w.push(b))
    }

    /// Writes partition `p`'s rows in memory to its file and frees their memory.
    fn spill(&mut self, p: usize) -> Result<()> {
        self.spilled += 1;
        let batches = std::mem::take(&mut self.mem[p]);
        if self.writers[p].is_none() {
            self.writers[p] = Some(self.shared.spill.create(&self.types)?);
        }
        for b in &batches {
            self.write(p, b)?;
        }
        if let Some(g) = &mut self.grant {
            g.free(self.mem_bytes[p]);
        }
        self.mem_bytes[p] = 0;
        Ok(())
    }

    fn push(&mut self, p: usize, b: Batch) -> Result<()> {
        if self.writers[p].is_some() || self.grant.is_none() {
            return self.write(p, &b);
        }
        let bytes = b.bytes() as u64;
        loop {
            let ok = self.grant.as_mut().is_some_and(|g| g.try_use(bytes));
            if ok {
                self.mem_bytes[p] += bytes;
                self.mem[p].push(b);
                return Ok(());
            }
            // Spill the largest partition in memory; if that is this one, its rows go to the file.
            let largest = (0..FANOUT)
                .filter(|q| self.writers[*q].is_none())
                .max_by_key(|q| self.mem_bytes[*q]);
            match largest {
                Some(q) if self.mem_bytes[q] > 0 => {
                    self.spill(q)?;
                    if q == p {
                        return self.write(p, &b);
                    }
                }
                _ => {
                    self.spill(p)?;
                    return self.write(p, &b);
                }
            }
        }
    }

    /// Pushes the rows of `batch` by key; rows with a NULL key go to `nulls`.
    fn push_batch(
        &mut self,
        batch: &Batch,
        keys: &[(usize, Option<Vec<u8>>)],
        nulls: &mut Vec<usize>,
    ) -> Result<()> {
        let mut by: Vec<Vec<usize>> = (0..FANOUT).map(|_| Vec::new()).collect();
        for (r, k) in keys {
            match k {
                Some(k) => by[partition_of(hash(k), self.depth)].push(*r),
                None => nulls.push(*r),
            }
        }
        for (p, rows) in by.into_iter().enumerate() {
            if !rows.is_empty() {
                self.push(p, subset(batch, &rows)?)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(Vec<PartRows>, Option<Grant>, u64, u64)> {
        let mut out: Vec<PartRows> = (0..FANOUT).map(|_| PartRows::default()).collect();
        let mut bytes = 0;
        let mut files = 0;
        for p in 0..FANOUT {
            out[p].mem = std::mem::take(&mut self.mem[p]);
            if let Some(w) = self.writers[p].take() {
                let f = w.finish()?;
                bytes += f.bytes();
                files += 1;
                out[p].files.push(f);
            }
        }
        let spilled = self.spilled;
        self.shared.stats.add(OP, |s| {
            s.spill_bytes += bytes;
            s.spill_files += files;
            s.spilled += spilled;
        });
        Ok((out, self.grant.take(), bytes, files))
    }
}

/// One partition's hash table.
struct Table {
    batches: Vec<Batch>,
    map: HashMap<Vec<u8>, Vec<(u32, u32)>>,
    /// Per batch, per physical row: matched yet.
    matched: Vec<Vec<AtomicBool>>,
}

impl Table {
    fn build(batches: Vec<Batch>, spec: &JoinSpec, env: &Env) -> Result<Table> {
        let mut map: HashMap<Vec<u8>, Vec<(u32, u32)>> = HashMap::new();
        let mut matched = Vec::with_capacity(batches.len());
        for (bi, b) in batches.iter().enumerate() {
            for (r, k) in keys_of(b, spec.build_keys(), &spec.colls, env)? {
                if let Some(k) = k {
                    map.entry(k).or_default().push((bi as u32, r as u32));
                }
            }
            matched.push(
                (0..b.physical_len())
                    .map(|_| AtomicBool::new(false))
                    .collect(),
            );
        }
        Ok(Table {
            batches,
            map,
            matched,
        })
    }

    /// Estimated bytes of a table over `bytes` of rows (keys and entries).
    fn overhead(rows: u64) -> u64 {
        rows * 48
    }
}

/// Emits joined rows.
struct Emitter<'a> {
    spec: &'a JoinSpec,
    env: &'a Env,
}

impl Emitter<'_> {
    /// Values of physical row `r` of `b`.
    fn values(b: &Batch, r: usize) -> Result<Vec<Option<Value>>> {
        (0..b.columns.len()).map(|c| b.value(c, r)).collect()
    }

    /// Whether the residual holds for the pair.
    fn residual(&self, left: (&Batch, usize), right: (&Batch, usize)) -> Result<bool> {
        if self.spec.residual.is_empty() {
            return Ok(true);
        }
        let mut row = Emitter::values(left.0, left.1)?;
        row.extend(Emitter::values(right.0, right.1)?);
        for p in &self.spec.residual {
            if p.test(&row, self.env)? != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Emits a row from a left row and a right row, either of which may be missing (NULLs).
    fn emit(
        &self,
        out: &mut RowSpool,
        left: Option<(&Batch, usize)>,
        right: Option<(&Batch, usize)>,
    ) -> Result<()> {
        let nl = self.spec.left_types.len();
        let both = !matches!(self.spec.kind, JoinKind::Semi | JoinKind::Anti);
        let bld = out.builder();
        match left {
            Some((b, r)) => {
                for c in 0..nl {
                    bld.push_cell_from(c, b, c, r)?;
                }
            }
            None => {
                for c in 0..nl {
                    bld.push_value(c, None)?;
                }
            }
        }
        if both {
            match right {
                Some((b, r)) => {
                    for c in 0..self.spec.right_types.len() {
                        bld.push_cell_from(nl + c, b, c, r)?;
                    }
                }
                None => {
                    for c in 0..self.spec.right_types.len() {
                        bld.push_value(nl + c, None)?;
                    }
                }
            }
        }
        out.end_row()
    }

    /// Emits a probe row against a build row (either side may be missing).
    fn emit_pb(
        &self,
        out: &mut RowSpool,
        probe: Option<(&Batch, usize)>,
        build: Option<(&Batch, usize)>,
    ) -> Result<()> {
        if self.spec.build_left {
            self.emit(out, build, probe)
        } else {
            self.emit(out, probe, build)
        }
    }

    fn residual_pb(&self, probe: (&Batch, usize), build: (&Batch, usize)) -> Result<bool> {
        if self.spec.build_left {
            self.residual(build, probe)
        } else {
            self.residual(probe, build)
        }
    }

    /// Probes the live rows of `batch` (with their keys) against `table`.
    fn probe(
        &self,
        table: &Table,
        batch: &Batch,
        keys: &[(usize, Option<Vec<u8>>)],
        out: &mut RowSpool,
    ) -> Result<()> {
        let kind = self.spec.kind;
        let probe_semi = !self.spec.build_left && kind == JoinKind::Semi;
        let probe_anti = !self.spec.build_left && kind == JoinKind::Anti;
        let build_side_only =
            self.spec.build_left && matches!(kind, JoinKind::Semi | JoinKind::Anti);
        for (r, k) in keys {
            let mut matched = false;
            if let Some(k) = k
                && let Some(cands) = table.map.get(k)
            {
                for (bi, br) in cands {
                    let bb = &table.batches[*bi as usize];
                    let br = *br as usize;
                    if !self.residual_pb((batch, *r), (bb, br))? {
                        continue;
                    }
                    matched = true;
                    table.matched[*bi as usize][br].store(true, Ordering::Relaxed);
                    if probe_semi || probe_anti {
                        break;
                    }
                    if !build_side_only {
                        self.emit_pb(out, Some((batch, *r)), Some((bb, br)))?;
                    }
                }
            }
            if probe_semi && matched {
                self.emit(out, Some((batch, *r)), None)?;
            } else if !matched && self.spec.probe_keeps_unmatched() {
                self.emit_pb(out, Some((batch, *r)), None)?;
            }
        }
        Ok(())
    }

    /// Emits the build rows the join keeps at the end.
    fn finish_table(&self, table: &Table, out: &mut RowSpool) -> Result<()> {
        let Some(want) = self.spec.build_emits() else {
            return Ok(());
        };
        for (bi, b) in table.batches.iter().enumerate() {
            for r in b.live() {
                if table.matched[bi][r].load(Ordering::Relaxed) == want {
                    self.emit_pb(out, None, Some((b, r)))?;
                }
            }
        }
        Ok(())
    }

    /// Emits the probe rows of `batch` with NULL keys, which match nothing.
    fn unmatched_probe(&self, batch: &Batch, rows: &[usize], out: &mut RowSpool) -> Result<()> {
        if self.spec.probe_keeps_unmatched() {
            for r in rows {
                self.emit_pb(out, Some((batch, *r)), None)?;
            }
        }
        Ok(())
    }
}

struct BuildSink {
    spec: Arc<JoinSpec>,
    shared: Shared,
}

struct BuildLocal {
    spec: Arc<JoinSpec>,
    env: Arc<Env>,
    parts: Partitioner,
    /// Build rows with a NULL key (kept only when the join emits unmatched build rows).
    nulls: Spool,
}

impl Sink for BuildSink {
    fn local(&self, _w: usize) -> Result<Box<dyn LocalSink>> {
        Ok(Box::new(BuildLocal {
            spec: Arc::clone(&self.spec),
            env: Arc::clone(&self.shared.env),
            parts: Partitioner::new(
                self.spec.build_types().to_vec(),
                0,
                Some(self.shared.working_grant()),
                &self.shared,
            ),
            nulls: Spool::new(self.spec.build_types().to_vec(), &self.shared, OP),
        }))
    }
}

impl LocalSink for BuildLocal {
    fn push(&mut self, batch: Batch) -> Result<bool> {
        let keys = keys_of(&batch, self.spec.build_keys(), &self.spec.colls, &self.env)?;
        let mut nulls = Vec::new();
        self.parts.push_batch(&batch, &keys, &mut nulls)?;
        if !nulls.is_empty() && self.spec.build_emits() == Some(false) {
            self.nulls.push(subset(&batch, &nulls)?)?;
        }
        Ok(false)
    }

    fn finish(self: Box<Self>) -> Result<WorkerOut> {
        let (parts, grant, _, _) = self.parts.finish()?;
        let nulls = self.nulls.into_rows()?;
        Ok(Box::new((parts, grant, nulls)))
    }
}

struct ProbeSink {
    spec: Arc<JoinSpec>,
    shared: Shared,
    tables: Arc<Vec<Option<Table>>>,
}

struct ProbeLocal {
    spec: Arc<JoinSpec>,
    env: Arc<Env>,
    tables: Arc<Vec<Option<Table>>>,
    out: RowSpool,
    /// Probe rows of spilled partitions.
    deferred: Partitioner,
}

impl Sink for ProbeSink {
    fn local(&self, _w: usize) -> Result<Box<dyn LocalSink>> {
        Ok(Box::new(ProbeLocal {
            spec: Arc::clone(&self.spec),
            env: Arc::clone(&self.shared.env),
            tables: Arc::clone(&self.tables),
            out: RowSpool::new(self.spec.out_types(), &self.shared, OP),
            deferred: Partitioner::new(self.spec.probe_types().to_vec(), 0, None, &self.shared),
        }))
    }
}

impl LocalSink for ProbeLocal {
    fn push(&mut self, batch: Batch) -> Result<bool> {
        let keys = keys_of(&batch, self.spec.probe_keys(), &self.spec.colls, &self.env)?;
        let em = Emitter {
            spec: &self.spec,
            env: &self.env,
        };
        let mut here: Vec<Vec<(usize, Option<Vec<u8>>)>> =
            (0..FANOUT).map(|_| Vec::new()).collect();
        let mut nulls = Vec::new();
        let mut later: Vec<Vec<usize>> = (0..FANOUT).map(|_| Vec::new()).collect();
        for (r, k) in keys {
            match k {
                None => nulls.push(r),
                Some(k) => {
                    let p = partition_of(hash(&k), 0);
                    if self.tables[p].is_some() {
                        here[p].push((r, Some(k)));
                    } else {
                        later[p].push(r);
                    }
                }
            }
        }
        for (p, ks) in here.iter().enumerate() {
            if let Some(t) = &self.tables[p]
                && !ks.is_empty()
            {
                em.probe(t, &batch, ks, &mut self.out)?;
            }
        }
        em.unmatched_probe(&batch, &nulls, &mut self.out)?;
        for (p, rows) in later.into_iter().enumerate() {
            if !rows.is_empty() {
                self.deferred.push(p, subset(&batch, &rows)?)?;
            }
        }
        Ok(false)
    }

    fn finish(self: Box<Self>) -> Result<WorkerOut> {
        let (deferred, _, _, _) = self.deferred.finish()?;
        let (parts, grant) = self.out.finish()?;
        Ok(Box::new((parts, grant, deferred)))
    }
}

/// Runs the hash join of `left` and `right`.
pub async fn hash_join(
    spec: JoinSpec,
    left: Flow,
    right: Flow,
    shared: &Shared,
    workers: &dyn Workers,
) -> Result<Rows> {
    let spec = Arc::new(spec);
    let (build, probe) = if spec.build_left {
        (left, right)
    } else {
        (right, left)
    };
    // Build.
    let build_start = std::time::Instant::now();
    let outs = run(
        build,
        Arc::new(BuildSink {
            spec: Arc::clone(&spec),
            shared: shared.clone(),
        }),
        shared,
        workers,
        "hash join build",
    )
    .await?;
    let mut parts: Vec<PartRows> = (0..FANOUT).map(|_| PartRows::default()).collect();
    let mut grants: Vec<Grant> = Vec::new();
    let mut build_grants: Vec<Grant> = Vec::new();
    let mut null_rows: Vec<Rows> = Vec::new();
    for o in outs {
        let (ps, g, nulls): (Vec<PartRows>, Option<Grant>, Rows) = take(o)?;
        for (p, pr) in ps.into_iter().enumerate() {
            parts[p].mem.extend(pr.mem);
            parts[p].files.extend(pr.files);
        }
        build_grants.extend(g);
        null_rows.push(nulls);
    }
    let entries: u64 = parts
        .iter()
        .map(|p| {
            p.mem.iter().map(|b| b.len() as u64).sum::<u64>()
                + p.files.iter().map(|f| f.rows()).sum::<u64>()
        })
        .sum();
    // Hash tables for the partitions held wholly in memory (built in parallel).
    let spilled: Vec<bool> = parts.iter().map(|p| !p.files.is_empty()).collect();
    let mut table_grant = shared.working_grant();
    let mut slots: Vec<Mutex<Option<Vec<Batch>>>> = Vec::with_capacity(FANOUT);
    let mut deferred_build: Vec<Option<PartRows>> = Vec::with_capacity(FANOUT);
    for (p, pr) in parts.into_iter().enumerate() {
        let rows: u64 = pr.mem.iter().map(|b| b.len() as u64).sum();
        if !spilled[p] && table_grant.try_use(Table::overhead(rows)) {
            slots.push(Mutex::new(Some(pr.mem)));
            deferred_build.push(None);
        } else {
            slots.push(Mutex::new(None));
            deferred_build.push(Some(pr));
        }
    }
    let built: Arc<Vec<Mutex<Option<Table>>>> =
        Arc::new((0..FANOUT).map(|_| Mutex::new(None)).collect());
    {
        let slots = Arc::new(slots);
        let d = Dispenser::new(FANOUT);
        let built2 = Arc::clone(&built);
        let spec2 = Arc::clone(&spec);
        let env = Arc::clone(&shared.env);
        let cancel = shared.cancel.clone();
        let task: crate::sched::Task = Arc::new(move |_w| {
            while let Some(p) = d.take() {
                cancel.check()?;
                let batches = slots[p].lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(bs) = batches {
                    let t = Table::build(bs, &spec2, &env)?;
                    *built2[p].lock().unwrap_or_else(|e| e.into_inner()) = Some(t);
                }
            }
            Ok(Box::new(()) as WorkerOut)
        });
        workers.run(task).await?;
    }
    let tables: Vec<Option<Table>> = built
        .iter()
        .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()).take())
        .collect();
    let tables = Arc::new(tables);
    let build_ns = crate::progress::nanos_since(build_start);
    // Probe (the spilled partitions' build and probe count here too).
    let probe_start = std::time::Instant::now();
    let outs = run(
        probe,
        Arc::new(ProbeSink {
            spec: Arc::clone(&spec),
            shared: shared.clone(),
            tables: Arc::clone(&tables),
        }),
        shared,
        workers,
        "hash join probe",
    )
    .await?;
    let mut out_parts: Vec<Part> = Vec::new();
    let mut deferred_probe: Vec<PartRows> = (0..FANOUT).map(|_| PartRows::default()).collect();
    for o in outs {
        let (ps, g, d): (Vec<Part>, Grant, Vec<PartRows>) = take(o)?;
        out_parts.extend(ps);
        grants.push(g);
        for (p, pr) in d.into_iter().enumerate() {
            deferred_probe[p].mem.extend(pr.mem);
            deferred_probe[p].files.extend(pr.files);
        }
    }
    // The build rows kept at the end, then the spilled partitions.
    let env = Arc::clone(&shared.env);
    let em = Emitter {
        spec: &spec,
        env: &env,
    };
    let mut tail = RowSpool::new(spec.out_types(), shared, OP);
    for t in tables.iter().flatten() {
        shared.cancel.check()?;
        em.finish_table(t, &mut tail)?;
    }
    if spec.build_emits() == Some(false) {
        for nr in &null_rows {
            for b in nr.batches()? {
                for r in b.live() {
                    em.emit_pb(&mut tail, None, Some((&b, r)))?;
                }
            }
        }
    }
    // The in-memory partitions are done: their memory goes to the spilled ones.
    drop(tables);
    drop(table_grant);
    drop(build_grants);
    for (p, build) in deferred_build.into_iter().enumerate() {
        if let Some(build) = build {
            let probe = std::mem::take(&mut deferred_probe[p]);
            join_spilled(&em, build, probe, 1, shared, &mut tail)?;
        }
    }
    let (tp, tg) = tail.finish()?;
    out_parts.extend(tp);
    grants.push(tg);
    let rows = Rows::new(spec.out_types(), out_parts, grants);
    let probe_ns = crate::progress::nanos_since(probe_start);
    shared.stats.add(OP, |s| {
        s.hash_entries += entries;
        s.build_ns += build_ns;
        s.probe_ns += probe_ns;
    });
    shared.stats.produced(OP, &rows);
    Ok(rows)
}

/// Joins one spilled partition: in memory if its build rows fit, else split again by the next bits.
fn join_spilled(
    em: &Emitter<'_>,
    build: PartRows,
    probe: PartRows,
    depth: u32,
    shared: &Shared,
    out: &mut RowSpool,
) -> Result<()> {
    shared.cancel.check()?;
    let spec = em.spec;
    let mut grant = shared.working_grant();
    let bytes = build.bytes();
    let rows_est = build.mem.iter().map(|b| b.len() as u64).sum::<u64>()
        + build.files.iter().map(SpillFile::rows).sum::<u64>();
    if grant.try_use(bytes + Table::overhead(rows_est)) {
        let table = Table::build(build.batches()?, spec, em.env)?;
        for b in probe.batches()? {
            shared.cancel.check()?;
            let keys = keys_of(&b, spec.probe_keys(), &spec.colls, em.env)?;
            em.probe(&table, &b, &keys, out)?;
        }
        return em.finish_table(&table, out);
    }
    if depth >= MAX_DEPTH {
        return Err(ExecError::out_of_memory(format!(
            "a hash join partition of {bytes} bytes doesn't fit the query's memory after {MAX_DEPTH} levels of \
             partitioning (its rows share key values)"
        )));
    }
    let split = |rows: PartRows, types: &[Type], keys: &[Program]| -> Result<Vec<PartRows>> {
        let mut p = Partitioner::new(types.to_vec(), depth, None, shared);
        let mut nulls = Vec::new();
        for b in rows.batches()? {
            let ks = keys_of(&b, keys, &spec.colls, em.env)?;
            p.push_batch(&b, &ks, &mut nulls)?;
        }
        Ok(p.finish()?.0)
    };
    let bs = split(build, spec.build_types(), spec.build_keys())?;
    let ps = split(probe, spec.probe_types(), spec.probe_keys())?;
    for (b, p) in bs.into_iter().zip(ps) {
        join_spilled(em, b, p, depth + 1, shared, out)?;
    }
    Ok(())
}
