//! The proven design: HyPer's version storage (Neumann, Mühlbauer and Kemper, SIGMOD 2015, §3) with Steam's garbage
//! collection (Böttcher, Leis, Neumann and Kemper, PVLDB 13(2), 2019, §4). Two variants share the code:
//!
//! - `epo = false`: HyPer's collection alone. A committed transaction's undo buffer is released once every active
//!   snapshot started at or after its commit. This is the ablation the demo shows (decision 1).
//! - `pin_after = Some(_)`: copy-on-pin for long readers, candidate 2 (a conjecture).
//!
//! # Versions
//!
//! An update writes the row in place and keeps the before-image of the changed fields (a delta with a 64-bit
//! attribute mask, Steam §4.4) in a record owned by the transaction's undo buffer. Records form a chain from the row,
//! newest first ([`crate::chain`]).
//!
//! # Collection
//!
//! - **Release** (HyPer and Steam): after each commit, a worker releases its own committed transactions whose commit
//!   timestamp is at or below the watermark, unlinking any of their records still in a chain. Their memory is freed
//!   only then (Steam §3, "Version Storage").
//! - **Eager pruning, EPO** (Steam §4.3): whenever an update makes a chain longer, the worker prunes it with its
//!   active list ([`crate::chain::prune`]). The chain's head is never merged, so its timestamp stays exact for the
//!   write-conflict check. Only records committed at or before the list's counter value are touched, so a snapshot
//!   that started after the list was taken stops before any merged record. Steam §4.3.1 reuses lists for up to a few
//!   milliseconds; it does not state this rule, so it is ours.
//!
//! # Copy-on-pin (candidate 2, conjecture)
//!
//! A read-only reader older than `pin_after` copies, once, every row whose chain has a record it must apply into a
//! side map, then publishes itself as pinned, and collection ignores it from then on. From the moment the pin is
//! listed, every update first copies the pinned snapshot's view of the row into the map if it isn't there yet. A
//! pinned reader reads the map, or the row in place: a row not in the map hasn't changed since the snapshot.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::VersionStore;
use crate::chain::{self, Rec};
use crate::core::{
    ActiveList, Begun, Config, Latch, Padded, Rows, Schema, Stats, TxnError, Txns, Vis,
    apply_delta, delta_offset, merge_delta, record_max,
};

struct Meta {
    latch: Latch,
    head: AtomicPtr<Rec>,
    /// The row's newest commit timestamp. Kept only with copy-on-pin: a pinned reader is invisible to collection, so
    /// if it writes, the versions that would show a newer commit may already be gone, and this is what its
    /// write-conflict check reads instead.
    last: AtomicU64,
}

struct Local {
    /// This worker's committed transactions, oldest first, with their undo buffers.
    committed: VecDeque<(u64, Vec<Box<Rec>>)>,
    list: Option<ActiveList>,
}

/// A copy-on-pin side map for one pinned reader.
struct Pin {
    start: u64,
    me: u64,
    shards: Box<[Shard]>,
    bytes: AtomicU64,
}

const PIN_SHARDS: usize = 64;

/// One shard of a pin's side map: row to the pinned snapshot's image.
type Shard = Mutex<HashMap<u64, Box<[u8]>>>;

impl Pin {
    fn shard(&self, row: u64) -> &Shard {
        &self.shards[(row as usize) % PIN_SHARDS]
    }
}

pub struct HTxn {
    b: Begun,
    recs: Vec<Box<Rec>>,
    pin: Option<Arc<Pin>>,
}

pub struct Hyper {
    name: &'static str,
    schema: Schema,
    txns: Txns,
    rows: Rows,
    meta: Box<[Meta]>,
    epo: bool,
    pin_after: Option<u64>,
    locals: Box<[Padded<Mutex<Local>>]>,
    versions: AtomicU64,
    bytes: AtomicU64,
    longest: AtomicU64,
    pins: RwLock<Vec<Arc<Pin>>>,
    pin_count: AtomicUsize,
    pinned_bytes: AtomicU64,
}

// SAFETY: the raw `Rec` pointers in `meta` are dereferenced only under the row's latch, and a record is freed only
// after it was unlinked under that row's exclusive latch and the latch was taken once more (`release`), so no thread
// holds a pointer to freed memory. Nothing in the store is tied to the thread that created it.
unsafe impl Sync for Hyper {}
// SAFETY: as above.
unsafe impl Send for Hyper {}
// SAFETY: other threads reach a transaction's records only through their row's chain, under the row's latch; the
// owner touches them only to stamp `ts` (atomic), to add a field under the exclusive latch, or after unlinking.
unsafe impl Send for HTxn {}

impl Hyper {
    /// The proven design: HyPer plus Steam's eager pruning.
    pub fn proven(schema: Schema, workers: usize, config: Config) -> Hyper {
        Hyper::build("hyper-steam", schema, workers, config, true, false)
    }

    /// The ablation: HyPer's collection without eager pruning.
    pub fn no_epo(schema: Schema, workers: usize, config: Config) -> Hyper {
        Hyper::build("hyper-no-epo", schema, workers, config, false, false)
    }

    /// Candidate 2: the proven design plus copy-on-pin. Needs `config.pin_after`.
    pub fn copy_on_pin(schema: Schema, workers: usize, config: Config) -> Hyper {
        assert!(
            config.pin_after.is_some(),
            "copy-on-pin needs config.pin_after"
        );
        Hyper::build("copy-on-pin", schema, workers, config, true, true)
    }

    fn build(
        name: &'static str,
        schema: Schema,
        workers: usize,
        config: Config,
        epo: bool,
        pin: bool,
    ) -> Hyper {
        schema.check();
        let pin_after = if pin {
            config.pin_after.map(|d| d.as_nanos() as u64)
        } else {
            None
        };
        Hyper {
            name,
            schema,
            rows: Rows::new(&schema),
            meta: (0..schema.rows)
                .map(|_| Meta {
                    latch: Latch::new(),
                    head: AtomicPtr::new(std::ptr::null_mut()),
                    last: AtomicU64::new(0),
                })
                .collect(),
            txns: Txns::new(workers, config),
            epo,
            pin_after,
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
            pins: RwLock::new(Vec::new()),
            pin_count: AtomicUsize::new(0),
            pinned_bytes: AtomicU64::new(0),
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

    /// Releases this worker's committed transactions at or below the watermark.
    fn release(&self, local: &mut Local, force: bool) {
        if force {
            local.list = None;
        }
        let w = self.list(local).min;
        while local.committed.front().is_some_and(|(c, _)| *c <= w) {
            let (_, recs) = local.committed.pop_front().unwrap();
            for rec in recs {
                // Take the latch even for a record pruning already unlinked: the pruner's last access to it happened
                // under this latch, so acquiring it orders that access before the free.
                let meta = &self.meta[rec.row as usize];
                let _g = meta.latch.write();
                if rec.linked.load(Ordering::Relaxed) {
                    // SAFETY: the exclusive latch is held and the record is linked in this row's chain.
                    unsafe { chain::unlink(&meta.head, rec.ptr()) };
                }
                // SAFETY: the latch is held.
                let n = unsafe { rec.bytes() };
                self.bytes.fetch_sub(n, Ordering::Relaxed);
                self.versions.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    /// Copies, for every pin that lacks it, the pinned snapshot's view of the row. The caller holds the row's latch
    /// exclusively and has not changed the row yet.
    fn capture(&self, row: u64, meta: &Meta) {
        let pins = self.pins.read().unwrap();
        for p in pins.iter() {
            let mut shard = p.shard(row).lock().unwrap();
            if shard.contains_key(&row) {
                continue;
            }
            // SAFETY: the caller holds the latch.
            let mut img = unsafe { self.rows.row(row) }.to_vec();
            // SAFETY: as above.
            unsafe {
                chain::walk(
                    &self.txns,
                    meta.head.load(Ordering::Relaxed),
                    p.me,
                    p.start,
                    &mut img,
                    self.schema.field_len,
                )
            };
            let n = img.len() as u64;
            shard.insert(row, img.into_boxed_slice());
            p.bytes.fetch_add(n, Ordering::Relaxed);
            self.pinned_bytes.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Pins a long read-only transaction (see the module docs).
    fn pin(&self, t: &mut HTxn) {
        let pin = Arc::new(Pin {
            start: t.b.start,
            me: t.b.id,
            shards: (0..PIN_SHARDS)
                .map(|_| Mutex::new(HashMap::new()))
                .collect(),
            bytes: AtomicU64::new(0),
        });
        {
            let mut pins = self.pins.write().unwrap();
            pins.push(pin.clone());
            self.pin_count.fetch_add(1, Ordering::SeqCst);
        }
        for row in 0..self.schema.rows {
            let meta = &self.meta[row as usize];
            let _g = meta.latch.read();
            let head = meta.head.load(Ordering::Acquire);
            if head.is_null() {
                continue;
            }
            let mut shard = pin.shard(row).lock().unwrap();
            if shard.contains_key(&row) {
                continue;
            }
            // SAFETY: the latch is held.
            let mut img = unsafe { self.rows.row(row) }.to_vec();
            // SAFETY: the latch is held.
            let w = unsafe {
                chain::walk(
                    &self.txns,
                    head,
                    pin.me,
                    pin.start,
                    &mut img,
                    self.schema.field_len,
                )
            };
            if w.applied > 0 {
                let n = img.len() as u64;
                shard.insert(row, img.into_boxed_slice());
                pin.bytes.fetch_add(n, Ordering::Relaxed);
                self.pinned_bytes.fetch_add(n, Ordering::Relaxed);
            }
        }
        self.txns.set_pinned(&t.b);
        t.pin = Some(pin);
    }

    fn unpin(&self, t: &mut HTxn) {
        if let Some(p) = t.pin.take() {
            let mut pins = self.pins.write().unwrap();
            pins.retain(|q| !Arc::ptr_eq(q, &p));
            self.pin_count.fetch_sub(1, Ordering::SeqCst);
            self.pinned_bytes
                .fetch_sub(p.bytes.load(Ordering::Relaxed), Ordering::Relaxed);
        }
    }
}

impl VersionStore for Hyper {
    type Txn = HTxn;

    fn name(&self) -> &'static str {
        self.name
    }

    fn schema(&self) -> &Schema {
        &self.schema
    }

    fn begin(&self, worker: usize) -> HTxn {
        HTxn {
            b: self.txns.begin(worker),
            recs: Vec::new(),
            pin: None,
        }
    }

    fn read(&self, t: &mut HTxn, row: u64, out: &mut [u8]) -> Result<(), TxnError> {
        if let Some(after) = self.pin_after
            && t.pin.is_none()
            && t.recs.is_empty()
            && self.txns.now().saturating_sub(t.b.start_nanos) > after
        {
            self.pin(t);
        }
        let meta = &self.meta[row as usize];
        let _g = meta.latch.read();
        if self.txns.expired(&t.b) {
            return Err(TxnError::SnapshotTooOld);
        }
        // SAFETY: the latch is held.
        out.copy_from_slice(unsafe { self.rows.row(row) });
        let head = meta.head.load(Ordering::Acquire);
        if let Some(p) = &t.pin {
            // SAFETY: the latch is held; the head is linked.
            let own = !head.is_null() && unsafe { &*head }.ts.load(Ordering::Acquire) == t.b.id;
            if !own {
                if let Some(img) = p.shard(row).lock().unwrap().get(&row) {
                    out.copy_from_slice(img);
                }
                return Ok(());
            }
        }
        // SAFETY: the latch is held.
        let w = unsafe {
            chain::walk(
                &self.txns,
                head,
                t.b.id,
                t.b.start,
                out,
                self.schema.field_len,
            )
        };
        record_max(&self.longest, w.walked);
        Ok(())
    }

    fn update(&self, t: &mut HTxn, row: u64, field: usize, value: &[u8]) -> Result<(), TxnError> {
        let fl = self.schema.field_len;
        assert_eq!(value.len(), fl);
        let meta = &self.meta[row as usize];
        let _g = meta.latch.write();
        if self.txns.expired(&t.b) {
            return Err(TxnError::SnapshotTooOld);
        }
        let head = meta.head.load(Ordering::Relaxed);
        let mut mine = false;
        if !head.is_null() {
            // SAFETY: the latch is held; the head is linked.
            match self.txns.resolve_atomic(&unsafe { &*head }.ts, t.b.id) {
                Vis::Mine => mine = true,
                Vis::Uncommitted => return Err(TxnError::WriteConflict),
                Vis::Committed(c) if c > t.b.start => return Err(TxnError::WriteConflict),
                _ => {}
            }
        }
        if t.pin.is_some() && !mine && meta.last.load(Ordering::SeqCst) > t.b.start {
            return Err(TxnError::WriteConflict);
        }
        if self.pin_count.load(Ordering::SeqCst) > 0 {
            self.capture(row, meta);
        }
        // SAFETY: the latch is held exclusively.
        let data = unsafe { self.rows.row_mut(row) };
        let field_bytes = &mut data[field * fl..(field + 1) * fl];
        if mine {
            // SAFETY: the latch is held exclusively; the head is this transaction's record.
            let body = unsafe { &mut *(*head).body.get() };
            if delta_offset(body.mask, field, fl).is_none() {
                let before = body.data.capacity() as u64;
                let (mask, d) = merge_delta(body.mask, &body.data, 1 << field, field_bytes, fl);
                body.mask = mask;
                body.data = d;
                self.bytes
                    .fetch_add(body.data.capacity() as u64, Ordering::Relaxed);
                self.bytes.fetch_sub(before, Ordering::Relaxed);
            }
        } else {
            let rec = Rec::new(t.b.id, head, row, 1 << field, field_bytes.to_vec());
            // SAFETY: the record is new and not shared yet.
            let n = unsafe { rec.bytes() };
            self.bytes.fetch_add(n, Ordering::Relaxed);
            self.versions.fetch_add(1, Ordering::Relaxed);
            let p = rec.ptr();
            meta.head.store(p, Ordering::Release);
            t.recs.push(rec);
            if self.epo && !head.is_null() {
                let mut local = self.locals[t.b.worker].0.lock().unwrap();
                let list = self.list(&mut local);
                // SAFETY: the latch is held exclusively; `p` is the head, which is kept.
                unsafe { chain::prune(&self.txns, &(*p).next, list, fl, &self.bytes) };
            }
        }
        field_bytes.copy_from_slice(value);
        Ok(())
    }

    fn commit(&self, mut t: HTxn) -> u64 {
        self.unpin(&mut t);
        if t.recs.is_empty() {
            self.txns.end(&t.b);
            return t.b.start;
        }
        let c = self.txns.commit_ts(&t.b);
        for r in &t.recs {
            if self.pin_after.is_some() {
                self.meta[r.row as usize]
                    .last
                    .fetch_max(c, Ordering::SeqCst);
            }
            r.ts.store(c, Ordering::Release);
        }
        self.txns.end(&t.b);
        let mut local = self.locals[t.b.worker].0.lock().unwrap();
        local.committed.push_back((c, std::mem::take(&mut t.recs)));
        self.release(&mut local, false);
        c
    }

    fn abort(&self, mut t: HTxn) {
        self.unpin(&mut t);
        for rec in t.recs.iter().rev() {
            let meta = &self.meta[rec.row as usize];
            let _g = meta.latch.write();
            // SAFETY: the latch is held exclusively; the record is this transaction's and is the row's head.
            let body = unsafe { &*rec.body.get() };
            // SAFETY: as above.
            let data = unsafe { self.rows.row_mut(rec.row) };
            apply_delta(data, body.mask, &body.data, self.schema.field_len);
            // SAFETY: as above.
            unsafe { chain::unlink(&meta.head, rec.ptr()) };
        }
        self.txns.aborted(&t.b);
        self.txns.end(&t.b);
        for rec in t.recs.drain(..) {
            // SAFETY: the record is unlinked and owned here.
            let n = unsafe { rec.bytes() };
            self.bytes.fetch_sub(n, Ordering::Relaxed);
            self.versions.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn collect(&self, worker: usize) {
        let mut local = self.locals[worker].0.lock().unwrap();
        self.release(&mut local, true);
    }

    fn stats(&self) -> Stats {
        Stats {
            versions: self.versions.load(Ordering::Relaxed),
            version_bytes: self.bytes.load(Ordering::Relaxed),
            fixed_bytes: 0,
            pinned_bytes: self.pinned_bytes.load(Ordering::Relaxed),
            longest_chain: self.longest.load(Ordering::Relaxed),
        }
    }
}
