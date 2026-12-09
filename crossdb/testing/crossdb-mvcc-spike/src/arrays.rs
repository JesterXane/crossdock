//! Candidate 3 (conjecture, not verified): each row's versions in contiguous arrays, searched with SIMD.
//!
//! A row's versions live in one heap block of parallel arrays, oldest first: timestamps, attribute masks, offsets,
//! and the before-image bytes. A reader finds where to stop with one `crossdb-prims` SIMD compare over the
//! timestamps (no pointer chasing), then applies the newer deltas from the newest down. The bet: one cache-friendly
//! block beats a linked chain once readers walk more than a version or two, and pruning frees memory at once
//! instead of when the owning transaction is released.
//!
//! - **Order.** Commit timestamps grow along the array, because a row's next version is added only after its newest
//!   one committed. Only the newest entry can hold a transaction ID; a writer stamps the previous newest entry with
//!   its resolved commit timestamp before adding its own, and a committer stamps its own entry under the latch.
//! - **Pruning.** Before adding a version, the writer compacts the row's arrays with its active list: Steam's rules
//!   ([`crate::chain::prune`]), applied to the array. The memory is freed at once.
//! - **Release.** When a transaction is released at watermark `w`, every row it wrote drops its entries committed
//!   at or before `w`.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crossdb_prims::simd::compare::compare_const;
use crossdb_prims::simd::{FloatOrder, Op, mask_words};

use crate::VersionStore;
use crate::core::{
    ActiveList, Begun, Config, Latch, Padded, Rows, Schema, Stats, TxnError, Txns, Vis,
    apply_delta, delta_offset, merge_delta, record_max,
};

/// One row's versions, oldest first.
#[derive(Default)]
struct Vers {
    ts: Vec<u64>,
    masks: Vec<u64>,
    offs: Vec<u32>,
    data: Vec<u8>,
}

impl Vers {
    fn len(&self) -> usize {
        self.ts.len()
    }

    fn delta(&self, i: usize) -> &[u8] {
        let end = if i + 1 < self.len() {
            self.offs[i + 1] as usize
        } else {
            self.data.len()
        };
        &self.data[self.offs[i] as usize..end]
    }

    fn push(&mut self, ts: u64, mask: u64, delta: &[u8]) {
        self.ts.push(ts);
        self.masks.push(mask);
        self.offs.push(self.data.len() as u32);
        self.data.extend_from_slice(delta);
    }

    fn bytes(&self) -> u64 {
        (std::mem::size_of::<Vers>()
            + self.ts.capacity() * 8
            + self.masks.capacity() * 8
            + self.offs.capacity() * 4
            + self.data.capacity()) as u64
    }

    /// Steam's pruning rules on the array (all entries committed and stamped): entries committed after the list's
    /// counter value are kept; of the rest, entries no listed snapshot applies are dropped, and runs that the same
    /// listed snapshots apply are merged into their oldest entry.
    fn prune(&mut self, list: &ActiveList, fl: usize) {
        let n = self.len();
        let cut = self.ts.partition_point(|&c| c <= list.list_clock);
        let mut out = Vers::default();
        let mut i = 0;
        while i < cut {
            let k = list.applying(self.ts[i]);
            let mut j = i + 1;
            while j < cut && list.applying(self.ts[j]) == k {
                j += 1;
            }
            if k != 0 {
                let (mut mask, mut data) = (self.masks[i], self.delta(i).to_vec());
                for m in i + 1..j {
                    if self.masks[m] & !mask != 0 {
                        (mask, data) = merge_delta(mask, &data, self.masks[m], self.delta(m), fl);
                    }
                }
                out.push(self.ts[i], mask, &data);
            }
            i = j;
        }
        if out.len() == cut {
            return;
        }
        for m in cut..n {
            out.push(self.ts[m], self.masks[m], self.delta(m));
        }
        *self = out;
    }
}

struct Meta {
    latch: Latch,
    /// Read under the latch, written under the exclusive latch.
    vers: UnsafeCell<Option<Box<Vers>>>,
}

struct Local {
    committed: VecDeque<(u64, Vec<u64>)>,
    list: Option<ActiveList>,
}

pub struct ATxn {
    b: Begun,
    /// Rows this transaction added a version to.
    rows: Vec<u64>,
}

pub struct Arrays {
    schema: Schema,
    txns: Txns,
    rows: Rows,
    meta: Box<[Meta]>,
    locals: Box<[Padded<Mutex<Local>>]>,
    versions: AtomicU64,
    bytes: AtomicU64,
    longest: AtomicU64,
}

// SAFETY: each row's `vers` is read only under its latch and written only under its exclusive latch.
unsafe impl Sync for Arrays {}

impl Arrays {
    pub fn new(schema: Schema, workers: usize, config: Config) -> Arrays {
        schema.check();
        Arrays {
            schema,
            rows: Rows::new(&schema),
            meta: (0..schema.rows)
                .map(|_| Meta {
                    latch: Latch::new(),
                    vers: UnsafeCell::new(None),
                })
                .collect(),
            txns: Txns::new(workers, config),
            locals: (0..workers)
                .map(|_| {
                    Padded(Mutex::new(Local {
                        committed: VecDeque::new(),
                        list: None,
                    }))
                })
                .collect(),
            versions: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            longest: AtomicU64::new(0),
        }
    }

    fn list<'a>(&self, local: &'a mut Local) -> &'a ActiveList {
        let now = self.txns.now();
        let refresh = self.txns.config.list_refresh.as_nanos() as u64;
        let stale = match &local.list {
            Some(l) => refresh == 0 || now.saturating_sub(l.taken) >= refresh,
            None => true,
        };
        if stale {
            local.list = Some(self.txns.active_list());
        }
        local.list.as_ref().unwrap()
    }

    /// Runs `f` on a row's versions and keeps the counters right. The caller holds the row's latch exclusively.
    fn change(&self, meta: &Meta, f: impl FnOnce(&mut Vers)) {
        // SAFETY: the caller holds the exclusive latch.
        let slot = unsafe { &mut *meta.vers.get() };
        let v = slot.get_or_insert_with(Box::default);
        let (n0, b0) = (v.len() as u64, if v.len() == 0 { 0 } else { v.bytes() });
        f(v);
        let (n1, b1) = (v.len() as u64, if v.len() == 0 { 0 } else { v.bytes() });
        if v.len() == 0 {
            *slot = None;
        }
        self.versions.fetch_add(n1, Ordering::Relaxed);
        self.versions.fetch_sub(n0, Ordering::Relaxed);
        self.bytes.fetch_add(b1, Ordering::Relaxed);
        self.bytes.fetch_sub(b0, Ordering::Relaxed);
    }

    fn release(&self, local: &mut Local, force: bool) {
        if force {
            local.list = None;
        }
        let w = self.list(local).min;
        while local.committed.front().is_some_and(|(c, _)| *c <= w) {
            let (_, rows) = local.committed.pop_front().unwrap();
            for row in rows {
                let meta = &self.meta[row as usize];
                let _g = meta.latch.write();
                self.change(meta, |v| {
                    let cut = v.ts.partition_point(|&c| c <= w);
                    if cut == 0 {
                        return;
                    }
                    let mut out = Vers::default();
                    for m in cut..v.len() {
                        out.push(v.ts[m], v.masks[m], v.delta(m));
                    }
                    *v = out;
                });
            }
        }
    }
}

impl VersionStore for Arrays {
    type Txn = ATxn;

    fn name(&self) -> &'static str {
        "version-arrays"
    }

    fn schema(&self) -> &Schema {
        &self.schema
    }

    fn begin(&self, worker: usize) -> ATxn {
        ATxn {
            b: self.txns.begin(worker),
            rows: Vec::new(),
        }
    }

    fn read(&self, t: &mut ATxn, row: u64, out: &mut [u8]) -> Result<(), TxnError> {
        let fl = self.schema.field_len;
        let meta = &self.meta[row as usize];
        let _g = meta.latch.read();
        if self.txns.expired(&t.b) {
            return Err(TxnError::SnapshotTooOld);
        }
        // SAFETY: the latch is held.
        out.copy_from_slice(unsafe { self.rows.row(row) });
        // SAFETY: the latch is held.
        let Some(v) = (unsafe { &*meta.vers.get() }) else {
            return Ok(());
        };
        let last = v.len() - 1;
        match self.txns.resolve(v.ts[last], t.b.id) {
            Vis::Mine => return Ok(()),
            Vis::Committed(c) if c <= t.b.start => return Ok(()),
            Vis::Retry => {
                unreachable!("a committer stamps its entry under the latch before it ends")
            }
            _ => apply_delta(out, v.masks[last], v.delta(last), fl),
        }
        // Every older entry is committed and stamped, in ascending order: find the first one newer than the snapshot.
        let mut small = [0u64; 8];
        let mut big = Vec::new();
        let words = mask_words(last);
        let mask: &mut [u64] = if words <= small.len() {
            &mut small[..words]
        } else {
            big.resize(words, 0);
            &mut big
        };
        compare_const(&v.ts[..last], Op::Gt, t.b.start, FloatOrder::Ieee, mask)
            .expect("the compare kernel runs");
        let first = mask
            .iter()
            .enumerate()
            .find(|(_, w)| **w != 0)
            .map(|(i, w)| i * 64 + w.trailing_zeros() as usize)
            .unwrap_or(last);
        for i in (first..last).rev() {
            apply_delta(out, v.masks[i], v.delta(i), fl);
        }
        record_max(&self.longest, (last - first + 1) as u64);
        Ok(())
    }

    fn update(&self, t: &mut ATxn, row: u64, field: usize, value: &[u8]) -> Result<(), TxnError> {
        let fl = self.schema.field_len;
        assert_eq!(value.len(), fl);
        let meta = &self.meta[row as usize];
        let _g = meta.latch.write();
        if self.txns.expired(&t.b) {
            return Err(TxnError::SnapshotTooOld);
        }
        // SAFETY: the latch is held exclusively.
        let newest = unsafe { &*meta.vers.get() }
            .as_ref()
            .map(|v| v.ts[v.len() - 1]);
        let vis = newest.map(|ts| self.txns.resolve(ts, t.b.id));
        let stamp = match vis {
            Some(Vis::Uncommitted) => return Err(TxnError::WriteConflict),
            Some(Vis::Committed(c)) if c > t.b.start => return Err(TxnError::WriteConflict),
            Some(Vis::Committed(c)) => Some(c),
            Some(Vis::Retry) => {
                unreachable!("a committer stamps its entry under the latch before it ends")
            }
            _ => None,
        };
        // SAFETY: the latch is held exclusively.
        let data = unsafe { self.rows.row_mut(row) };
        let field_bytes = &mut data[field * fl..(field + 1) * fl];
        if matches!(vis, Some(Vis::Mine)) {
            self.change(meta, |v| {
                let last = v.len() - 1;
                if delta_offset(v.masks[last], field, fl).is_none() {
                    let (mask, d) =
                        merge_delta(v.masks[last], v.delta(last), 1 << field, field_bytes, fl);
                    v.data.truncate(v.offs[last] as usize);
                    v.data.extend_from_slice(&d);
                    v.masks[last] = mask;
                }
            });
        } else {
            let mut local = self.locals[t.b.worker].0.lock().unwrap();
            let list = self.list(&mut local);
            let id = t.b.id;
            let before: &[u8] = field_bytes;
            self.change(meta, |v| {
                if let Some(c) = stamp {
                    let last = v.len() - 1;
                    v.ts[last] = c;
                    v.prune(list, fl);
                }
                v.push(id, 1 << field, before);
            });
            drop(local);
            t.rows.push(row);
        }
        field_bytes.copy_from_slice(value);
        Ok(())
    }

    fn commit(&self, mut t: ATxn) -> u64 {
        if t.rows.is_empty() {
            self.txns.end(&t.b);
            return t.b.start;
        }
        let c = self.txns.commit_ts(&t.b);
        for &row in &t.rows {
            let meta = &self.meta[row as usize];
            let _g = meta.latch.write();
            // SAFETY: the latch is held exclusively.
            if let Some(v) = unsafe { &mut *meta.vers.get() }
                && let Some(e) = v.ts.iter_mut().rev().find(|e| **e == t.b.id)
            {
                *e = c;
            }
        }
        self.txns.end(&t.b);
        let mut local = self.locals[t.b.worker].0.lock().unwrap();
        local.committed.push_back((c, std::mem::take(&mut t.rows)));
        self.release(&mut local, false);
        c
    }

    fn abort(&self, t: ATxn) {
        let fl = self.schema.field_len;
        for &row in &t.rows {
            let meta = &self.meta[row as usize];
            let _g = meta.latch.write();
            // SAFETY: the latch is held exclusively.
            let data = unsafe { self.rows.row_mut(row) };
            self.change(meta, |v| {
                let last = v.len() - 1;
                debug_assert_eq!(
                    v.ts[last], t.b.id,
                    "an uncommitted version is the row's newest"
                );
                apply_delta(data, v.masks[last], v.delta(last), fl);
                v.data.truncate(v.offs[last] as usize);
                v.ts.pop();
                v.masks.pop();
                v.offs.pop();
            });
        }
        self.txns.aborted(&t.b);
        self.txns.end(&t.b);
    }

    fn collect(&self, worker: usize) {
        let mut local = self.locals[worker].0.lock().unwrap();
        self.release(&mut local, true);
    }

    fn stats(&self) -> Stats {
        Stats {
            versions: self.versions.load(Ordering::Relaxed),
            version_bytes: self.bytes.load(Ordering::Relaxed),
            fixed_bytes: self.schema.rows * std::mem::size_of::<Meta>() as u64,
            pinned_bytes: 0,
            longest_chain: self.longest.load(Ordering::Relaxed),
        }
    }
}
