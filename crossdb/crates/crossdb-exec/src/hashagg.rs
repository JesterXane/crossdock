//! The radix-partitioned hash aggregation (DB 41 decisions 14, 18 and 25).
//!
//! Each worker keeps its groups in [`FANOUT`] partitions by bits of the group key's hash. When its grant runs out,
//! it writes its largest partition's groups (the group values and each aggregate's partial state) to that
//! partition's spill file and empties it; the partition then fills again. After every input, each partition is
//! merged on its own, on the workers: the workers' groups in memory and the partial states in its files, merged
//! with [`AggDef::merge`]. A partition whose merged groups don't fit the grant is split by the next bits of the hash
//! into files and merged part by part (recursively, up to [`MAX_DEPTH`] levels).
//!
//! One aggregation can read several inputs with the same group columns (the set operations count each input's
//! rows): each input has its own aggregate arguments, and an input may skip an aggregate.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_unicode::collation::Collation;

use crate::agg::{AggDef, State, decode_state, encode_state};
use crate::error::{ExecError, Result};
use crate::eval::expr::{Env, Program};
use crate::grant::Grant;
use crate::keys::{SortCol, eq_key, hash, sort_key};
use crate::pipeline::{Flow, LocalSink, Part, RowSpool, Rows, Shared, Sink, run, take};
use crate::sched::{Dispenser, WorkerOut, Workers};
use crate::spill::{SpillFile, SpillWriter};
use crate::vector::{Batch, Vector};

pub const FANOUT: usize = 16;
const BITS: u32 = 4;
pub const MAX_DEPTH: u32 = 8;
const OP: &str = "hash aggregate";

fn partition_of(h: u64, depth: u32) -> usize {
    ((h >> (depth * BITS)) as usize) & (FANOUT - 1)
}

/// One aggregate's inputs, over one input flow.
#[derive(Clone, Debug)]
pub struct AggInput {
    /// The value arguments.
    pub args: Vec<Program>,
    pub filter: Option<Program>,
    /// The call's `ORDER BY` (or `WITHIN GROUP`) keys: input positions.
    pub order: Vec<(usize, SortCol)>,
    /// An ordered-set aggregate: the first order key's value is passed as the last argument.
    pub within_group: bool,
}

/// One input of an aggregation.
pub struct AggSource {
    pub flow: Flow,
    /// The group columns: positions in the flow.
    pub group: Vec<usize>,
    /// Per aggregate, its inputs; `None`: this input doesn't feed it.
    pub aggs: Vec<Option<AggInput>>,
}

/// What an aggregation computes.
pub struct AggSpec {
    pub group_types: Vec<Type>,
    pub colls: Vec<Option<Arc<Collation>>>,
    pub defs: Vec<AggDef>,
    /// No group columns: one row even with no input rows.
    pub global: bool,
}

impl AggSpec {
    pub fn out_types(&self) -> Vec<Type> {
        let mut t = self.group_types.clone();
        t.extend(self.defs.iter().map(|d| d.ty.clone()));
        t
    }

    /// The columns of a spilled group: the group values, then each state as bytes.
    fn spill_types(&self) -> Vec<Type> {
        let mut t = self.group_types.clone();
        t.extend(self.defs.iter().map(|_| Type::Binary));
        t
    }
}

/// One group.
struct Group {
    vals: Vec<Option<Value>>,
    states: Vec<State>,
}

fn value_bytes(v: &Option<Value>) -> u64 {
    match v {
        None => 1,
        Some(Value::Text(s)) => 24 + s.len() as u64,
        Some(Value::Binary(b)) => 24 + b.len() as u64,
        Some(_) => 32,
    }
}

fn group_bytes(key: &[u8], g: &Group) -> u64 {
    64 + key.len() as u64
        + g.vals.iter().map(value_bytes).sum::<u64>()
        + g.states
            .iter()
            .map(|s| AggDef::state_bytes(s) as u64)
            .sum::<u64>()
}

/// Groups with their keys.
type Chunk = Vec<(Vec<u8>, Group)>;
/// One partition's input to the merge: chunks in memory and spill files.
type MergeInput = (Vec<Chunk>, Vec<SpillFile>);

/// One partition's groups in memory.
#[derive(Default)]
struct Groups {
    map: HashMap<Vec<u8>, usize>,
    groups: Vec<(Vec<u8>, Group)>,
    bytes: u64,
}

impl Groups {
    fn clear(&mut self) -> Vec<(Vec<u8>, Group)> {
        self.map.clear();
        self.bytes = 0;
        std::mem::take(&mut self.groups)
    }
}

/// Writes groups as spill rows.
fn write_groups(
    spec: &AggSpec,
    w: &mut SpillWriter,
    groups: impl IntoIterator<Item = (Vec<u8>, Group)>,
) -> Result<()> {
    let mut b = crate::vector::BatchBuilder::new(&spec.spill_types());
    for (_, g) in groups {
        let mut row = g.vals;
        for s in &g.states {
            row.push(Some(Value::Binary(encode_state(s)?)));
        }
        b.push_values(&row)?;
        if b.is_full() {
            w.push(&b.finish())?;
        }
    }
    if let Some(last) = b.take() {
        w.push(&last)?;
    }
    Ok(())
}

/// Reads spill rows back as groups.
fn read_groups(spec: &AggSpec, batch: &Batch) -> Result<Vec<(Vec<u8>, Group)>> {
    let ng = spec.group_types.len();
    let mut out = Vec::with_capacity(batch.len());
    for row in batch.rows()? {
        let vals: Vec<Option<Value>> = row[..ng].to_vec();
        let mut states = Vec::with_capacity(spec.defs.len());
        for v in &row[ng..] {
            match v {
                Some(Value::Binary(b)) => states.push(decode_state(b)?),
                _ => return Err(ExecError::spill_io("a spilled aggregate state is missing")),
            }
        }
        let key = eq_key(&vals, &spec.colls, true)?
            .ok_or_else(|| ExecError::internal("a group key with NULLs equal is never NULL"))?;
        out.push((key, Group { vals, states }));
    }
    Ok(out)
}

struct AggSink {
    spec: Arc<AggSpec>,
    shared: Shared,
    group: Arc<Vec<usize>>,
    aggs: Arc<Vec<Option<AggInput>>>,
}

struct AggLocal {
    spec: Arc<AggSpec>,
    env: Arc<Env>,
    group: Arc<Vec<usize>>,
    aggs: Arc<Vec<Option<AggInput>>>,
    parts: Vec<Groups>,
    writers: Vec<Option<SpillWriter>>,
    grant: Grant,
    shared: Shared,
    spilled: u64,
}

/// A worker's part: its partitions in memory, its spill files, its grant.
type AggPart = (Vec<Groups>, Vec<Option<SpillFile>>, Grant);

impl Sink for AggSink {
    fn local(&self, _w: usize) -> Result<Box<dyn LocalSink>> {
        Ok(Box::new(AggLocal {
            spec: Arc::clone(&self.spec),
            env: Arc::clone(&self.shared.env),
            group: Arc::clone(&self.group),
            aggs: Arc::clone(&self.aggs),
            parts: (0..FANOUT).map(|_| Groups::default()).collect(),
            writers: (0..FANOUT).map(|_| None).collect(),
            grant: self.shared.working_grant(),
            shared: self.shared.clone(),
            spilled: 0,
        }))
    }
}

/// Evaluates `progs` over `batch`: one vector each.
fn eval_all(
    progs: &[Program],
    batch: &Batch,
    env: &Env,
) -> Result<(Vec<Vector>, crate::vector::Elements)> {
    let mut els = (*batch.elements).clone();
    let mut out = Vec::with_capacity(progs.len());
    for p in progs {
        out.push(p.eval_batch(batch, env, &mut els)?);
    }
    Ok((out, els))
}

impl AggLocal {
    fn spill_largest(&mut self) -> Result<bool> {
        let Some(p) = (0..FANOUT)
            .filter(|p| !self.parts[*p].groups.is_empty())
            .max_by_key(|p| self.parts[*p].bytes)
        else {
            return Ok(false);
        };
        self.spilled += 1;
        if self.writers[p].is_none() {
            self.writers[p] = Some(self.shared.spill.create(&self.spec.spill_types())?);
        }
        let bytes = self.parts[p].bytes;
        let groups = self.parts[p].clear();
        if let Some(w) = self.writers[p].as_mut() {
            write_groups(&self.spec, w, groups)?;
        }
        self.grant.free(bytes);
        Ok(true)
    }
}

/// Each aggregate's evaluated inputs over one batch: argument vectors, their elements and the filter's selection.
pub(crate) type Evaluated = Vec<Option<(Vec<Vector>, crate::vector::Elements, Option<Vec<u32>>)>>;

/// Evaluates each aggregate's arguments and filter over `batch`.
pub(crate) fn eval_inputs(
    aggs: &[Option<AggInput>],
    batch: &Batch,
    env: &Env,
) -> Result<Evaluated> {
    let mut inputs = Vec::with_capacity(aggs.len());
    for a in aggs {
        inputs.push(match a {
            None => None,
            Some(a) => {
                let (args, aels) = eval_all(&a.args, batch, env)?;
                let sel = match &a.filter {
                    Some(f) => Some(f.filter(batch, env)?),
                    None => None,
                };
                Some((args, aels, sel))
            }
        });
    }
    Ok(inputs)
}

/// Adds row `r` of `batch` to one group's `states`; returns how many bytes the states grew.
pub(crate) fn add_row(
    aggs: &[Option<AggInput>],
    defs: &[AggDef],
    inputs: &Evaluated,
    batch: &Batch,
    r: usize,
    states: &mut [State],
) -> Result<u64> {
    let mut grow = 0u64;
    for (ai, inp) in inputs.iter().enumerate() {
        let Some((args, aels, sel)) = inp else {
            continue;
        };
        if let Some(sel) = sel
            && sel.binary_search(&(r as u32)).is_err()
        {
            continue;
        }
        let Some(a) = aggs[ai].as_ref() else {
            continue;
        };
        let mut argv = Vec::with_capacity(args.len() + 1);
        for v in args {
            argv.push(v.get(r, aels)?);
        }
        let mut key = Vec::new();
        if !a.order.is_empty() {
            let mut ov = Vec::with_capacity(a.order.len());
            for (c, _) in &a.order {
                ov.push(batch.value(*c, r)?);
            }
            let cols: Vec<SortCol> = a.order.iter().map(|(_, c)| c.clone()).collect();
            key = sort_key(&ov, &cols)?;
            if a.within_group {
                argv.push(ov[0].clone());
            }
        }
        let st = &mut states[ai];
        let before = AggDef::state_bytes(st);
        defs[ai].update(st, argv, key)?;
        grow += AggDef::state_bytes(st).saturating_sub(before) as u64;
    }
    Ok(grow)
}

impl LocalSink for AggLocal {
    fn push(&mut self, batch: Batch) -> Result<bool> {
        let env = Arc::clone(&self.env);
        let inputs = eval_inputs(&self.aggs, &batch, &env)?;
        let spec = Arc::clone(&self.spec);
        let defs = &spec.defs;
        for r in batch.live() {
            let mut vals = Vec::with_capacity(self.group.len());
            for c in self.group.iter() {
                vals.push(batch.value(*c, r)?);
            }
            let key = eq_key(&vals, &self.spec.colls, true)?
                .ok_or_else(|| ExecError::internal("a group key with NULLs equal is never NULL"))?;
            let p = partition_of(hash(&key), 0);
            let idx = match self.parts[p].map.get(&key) {
                Some(i) => *i,
                None => {
                    let mut states = Vec::with_capacity(defs.len());
                    for d in defs {
                        states.push(d.init()?);
                    }
                    let g = Group { vals, states };
                    let bytes = group_bytes(&key, &g);
                    while !self.grant.try_use(bytes) {
                        if !self.spill_largest()? {
                            return Err(ExecError::out_of_memory(
                                "one aggregation group doesn't fit the query's memory",
                            ));
                        }
                    }
                    let part = &mut self.parts[p];
                    part.bytes += bytes;
                    part.map.insert(key.clone(), part.groups.len());
                    part.groups.push((key, g));
                    part.groups.len() - 1
                }
            };
            let grow = add_row(
                &self.aggs,
                defs,
                &inputs,
                &batch,
                r,
                &mut self.parts[p].groups[idx].1.states,
            )?;
            if grow > 0 {
                self.parts[p].bytes += grow;
                // A collecting state grew: make room by spilling, which may write this group out too.
                while !self.grant.try_use(grow) {
                    if !self.spill_largest()? || self.parts[p].groups.len() <= idx {
                        break;
                    }
                }
            }
        }
        Ok(false)
    }

    fn finish(mut self: Box<Self>) -> Result<WorkerOut> {
        let mut files = Vec::with_capacity(FANOUT);
        let mut bytes = 0;
        let mut n = 0;
        for w in self.writers.iter_mut() {
            files.push(match w.take() {
                Some(w) => {
                    let f = w.finish()?;
                    bytes += f.bytes();
                    n += 1;
                    Some(f)
                }
                None => None,
            });
        }
        let spilled = self.spilled;
        self.shared.stats.add(OP, |s| {
            s.spill_bytes += bytes;
            s.spill_files += n;
            s.spilled += spilled;
        });
        let parts = std::mem::take(&mut self.parts);
        let grant = std::mem::replace(&mut self.grant, self.shared.working_grant());
        let out: AggPart = (parts, files, grant);
        Ok(Box::new(out))
    }
}

/// Merges one partition's groups and writes the result rows.
fn merge_partition(
    spec: &AggSpec,
    mem: Vec<Chunk>,
    files: Vec<SpillFile>,
    depth: u32,
    shared: &Shared,
    out: &mut RowSpool,
) -> Result<u64> {
    shared.cancel.check()?;
    let mut grant = shared.working_grant();
    let mut map: HashMap<Vec<u8>, Group> = HashMap::new();
    let mut overflow: Option<Vec<Option<SpillWriter>>> = None;
    let mut add = |key: Vec<u8>,
                   g: Group,
                   map: &mut HashMap<Vec<u8>, Group>,
                   overflow: &mut Option<Vec<Option<SpillWriter>>>|
     -> Result<()> {
        if let Some(ws) = overflow {
            let p = partition_of(hash(&key), depth);
            if ws[p].is_none() {
                ws[p] = Some(shared.spill.create(&spec.spill_types())?);
            }
            if let Some(w) = ws[p].as_mut() {
                write_groups(spec, w, [(key, g)])?;
            }
            return Ok(());
        }
        if let Some(cur) = map.get_mut(&key) {
            for (i, s) in g.states.into_iter().enumerate() {
                spec.defs[i].merge(&mut cur.states[i], s)?;
            }
            return Ok(());
        }
        let bytes = group_bytes(&key, &g);
        if grant.try_use(bytes) {
            map.insert(key, g);
            return Ok(());
        }
        if depth >= MAX_DEPTH {
            return Err(ExecError::out_of_memory(format!(
                "an aggregation partition doesn't fit the query's memory after {MAX_DEPTH} levels of partitioning"
            )));
        }
        // Split: everything merged so far and every later group goes to the next level's files.
        let mut ws: Vec<Option<SpillWriter>> = (0..FANOUT).map(|_| None).collect();
        for (k, v) in map.drain().chain(std::iter::once((key, g))) {
            let p = partition_of(hash(&k), depth);
            if ws[p].is_none() {
                ws[p] = Some(shared.spill.create(&spec.spill_types())?);
            }
            if let Some(w) = ws[p].as_mut() {
                write_groups(spec, w, [(k, v)])?;
            }
        }
        *overflow = Some(ws);
        Ok(())
    };
    for chunk in mem {
        for (k, g) in chunk {
            add(k, g, &mut map, &mut overflow)?;
        }
    }
    for f in &files {
        let mut r = f.reader()?;
        while let Some(b) = r.next_batch()? {
            shared.cancel.check()?;
            for (k, g) in read_groups(spec, &b)? {
                add(k, g, &mut map, &mut overflow)?;
            }
        }
    }
    drop(files);
    // The groups merged here went to the next level's files: free their memory before merging those.
    drop(add);
    grant.release();
    if let Some(ws) = overflow {
        shared.stats.add(OP, |s| s.spilled += 1);
        let mut n = 0;
        for w in ws.into_iter().flatten() {
            let f = w.finish()?;
            shared.stats.add(OP, |s| {
                s.spill_bytes += f.bytes();
                s.spill_files += 1;
            });
            n += merge_partition(spec, Vec::new(), vec![f], depth + 1, shared, out)?;
        }
        return Ok(n);
    }
    let mut n = 0;
    for (_, g) in map {
        let mut row = g.vals;
        for (i, s) in g.states.into_iter().enumerate() {
            row.push(spec.defs[i].finish(s)?);
        }
        out.push_values(&row)?;
        n += 1;
    }
    Ok(n)
}

/// Runs an aggregation over `sources`.
pub async fn hash_aggregate(
    spec: AggSpec,
    sources: Vec<AggSource>,
    shared: &Shared,
    workers: &dyn Workers,
) -> Result<Rows> {
    let spec = Arc::new(spec);
    let mut mem: Vec<Vec<Chunk>> = (0..FANOUT).map(|_| Vec::new()).collect();
    let mut files: Vec<Vec<SpillFile>> = (0..FANOUT).map(|_| Vec::new()).collect();
    let mut grants: Vec<Grant> = Vec::new();
    for src in sources {
        let sink = Arc::new(AggSink {
            spec: Arc::clone(&spec),
            shared: shared.clone(),
            group: Arc::new(src.group),
            aggs: Arc::new(src.aggs),
        });
        for o in run(src.flow, sink, shared, workers, OP).await? {
            let (parts, fs, g): AggPart = take(o)?;
            for (p, mut gs) in parts.into_iter().enumerate() {
                mem[p].push(gs.clear());
            }
            for (p, f) in fs.into_iter().enumerate() {
                files[p].extend(f);
            }
            grants.push(g);
        }
    }
    // The groups now move into the merge, which accounts for them as it inserts them.
    drop(grants);
    // Merge each partition on the workers.
    let slots: Arc<Vec<Mutex<Option<MergeInput>>>> = Arc::new(
        mem.into_iter()
            .zip(files)
            .map(|(m, f)| Mutex::new(Some((m, f))))
            .collect(),
    );
    let d = Dispenser::new(FANOUT);
    let spec2 = Arc::clone(&spec);
    let sh = shared.clone();
    let slots2 = Arc::clone(&slots);
    let task: crate::sched::Task = Arc::new(move |_w| {
        let mut out = RowSpool::new(spec2.out_types(), &sh, OP);
        let mut groups = 0u64;
        while let Some(p) = d.take() {
            let Some((m, f)) = slots2[p].lock().unwrap_or_else(|e| e.into_inner()).take() else {
                continue;
            };
            groups += merge_partition(&spec2, m, f, 1, &sh, &mut out)?;
        }
        let (parts, grant) = out.finish()?;
        Ok(Box::new((parts, grant, groups)) as WorkerOut)
    });
    let outs = workers.run(task).await?;
    shared.cancel.check()?;
    let mut parts: Vec<Part> = Vec::new();
    let mut gs = Vec::new();
    let mut total = 0u64;
    for o in outs {
        let (p, g, n): (Vec<Part>, Grant, u64) = take(o)?;
        parts.extend(p);
        gs.push(g);
        total += n;
    }
    shared.stats.add(OP, |s| s.hash_entries += total);
    if total == 0 && spec.global {
        let mut out = RowSpool::new(spec.out_types(), shared, OP);
        let mut row = Vec::with_capacity(spec.defs.len());
        for d in &spec.defs {
            row.push(d.finish(d.init()?)?);
        }
        out.push_values(&row)?;
        let (p, g) = out.finish()?;
        parts.extend(p);
        gs.push(g);
    }
    let rows = Rows::new(spec.out_types(), parts, gs);
    shared.stats.produced(OP, &rows);
    Ok(rows)
}
