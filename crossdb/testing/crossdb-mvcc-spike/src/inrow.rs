//! Candidate 1 (conjecture, not verified): an in-row version slot in front of the proven design's chain.
//!
//! Each row has one fixed slot beside it that holds the newest before-image of one field, with its timestamp. The
//! slot is the chain's virtual head; older versions live in the proven design's linked records ([`crate::chain`]).
//! The bet: in YCSB A an update changes one field, and most readers need at most the newest older version, so most
//! version reads and writes touch the row's own memory and allocate nothing.
//!
//! - **Update.** If the slot holds a version some listed snapshot still needs, the writer moves it into a new linked
//!   record (stamped with its resolved commit timestamp, owned by the writer) and runs Steam's eager pruning on the
//!   linked records. An obsolete slot is overwritten. The writer's before-image goes into the slot. A second field
//!   changed by the same transaction goes into a linked record of its own.
//! - **Commit.** The slot is stamped with a compare-and-swap, so a slot another writer already took is left alone.
//! - **Release.** When the transaction is released, a slot that still holds its commit timestamp is cleared, and its
//!   linked records are unlinked and freed, as in the proven design.
//! - **Abort.** The row is restored from the slot and from the transaction's own records, and the slot is cleared.
//!   Moved records that are still linked stay in the chain: they are handed to the worker's committed list and
//!   released like any other.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use crate::VersionStore;
use crate::chain::{self, Rec};
use crate::core::{
    ActiveList, Begun, Config, Latch, Padded, Rows, Schema, Stats, TxnError, Txns, Vis,
    apply_delta, delta_offset, merge_delta, record_max,
};

struct Meta {
    latch: Latch,
    /// The slot's timestamp: 0 when empty, a transaction ID until that transaction commits, then its commit timestamp.
    slot_ts: AtomicU64,
    /// The slot's field, as a one-bit mask. Written only under the exclusive latch.
    slot_mask: AtomicU64,
    /// The linked records behind the slot, newest first.
    head: AtomicPtr<Rec>,
}

/// A transaction's undo state, kept until it is released.
struct Undo {
    /// Rows whose slot this transaction filled.
    slots: Vec<u64>,
    /// Its own records (a second field of a row) and records it moved out of slots.
    recs: Vec<Box<Rec>>,
}

impl Undo {
    fn new() -> Undo {
        Undo {
            slots: Vec::new(),
            recs: Vec::new(),
        }
    }
}

struct Local {
    committed: VecDeque<(u64, Undo)>,
    list: Option<ActiveList>,
}

pub struct ITxn {
    b: Begun,
    undo: Undo,
}

pub struct InRow {
    schema: Schema,
    txns: Txns,
    rows: Rows,
    /// One field per row: the slots' data.
    slots: Rows,
    meta: Box<[Meta]>,
    locals: Box<[Padded<Mutex<Local>>]>,
    versions: AtomicU64,
    bytes: AtomicU64,
    longest: AtomicU64,
}

// SAFETY: as `Hyper`: records are dereferenced only under their row's latch and freed only after being unlinked
// under it and the latch taken again; slot data is read under the latch and written under the exclusive latch.
unsafe impl Sync for InRow {}
// SAFETY: as above.
unsafe impl Send for InRow {}
// SAFETY: as `HTxn`.
unsafe impl Send for ITxn {}

impl InRow {
    pub fn new(schema: Schema, workers: usize, config: Config) -> InRow {
        schema.check();
        InRow {
            schema,
            rows: Rows::new(&schema),
            slots: Rows::new(&Schema {
                rows: schema.rows,
                fields: 1,
                field_len: schema.field_len,
            }),
            meta: (0..schema.rows)
                .map(|_| Meta {
                    latch: Latch::new(),
                    slot_ts: AtomicU64::new(0),
                    slot_mask: AtomicU64::new(0),
                    head: AtomicPtr::new(std::ptr::null_mut()),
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

    fn release(&self, local: &mut Local, force: bool) {
        if force {
            local.list = None;
        }
        let w = self.list(local).min;
        while local.committed.front().is_some_and(|(c, _)| *c <= w) {
            let (c, undo) = local.committed.pop_front().unwrap();
            for row in undo.slots {
                let meta = &self.meta[row as usize];
                let _g = meta.latch.write();
                if meta.slot_ts.load(Ordering::Relaxed) == c {
                    meta.slot_ts.store(0, Ordering::Relaxed);
                    self.versions.fetch_sub(1, Ordering::Relaxed);
                }
            }
            self.free(undo.recs);
        }
    }

    /// Unlinks (if still linked) and frees records, taking each row's latch. Taking it even for an unlinked record
    /// orders the pruner's last access to it before the free.
    fn free(&self, recs: Vec<Box<Rec>>) {
        for rec in recs {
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

    fn add_rec(&self, meta: &Meta, rec: Box<Rec>, undo: &mut Undo) {
        // SAFETY: the record is new and not shared yet.
        let n = unsafe { rec.bytes() };
        self.bytes.fetch_add(n, Ordering::Relaxed);
        self.versions.fetch_add(1, Ordering::Relaxed);
        meta.head.store(rec.ptr(), Ordering::Release);
        undo.recs.push(rec);
    }
}

impl VersionStore for InRow {
    type Txn = ITxn;

    fn name(&self) -> &'static str {
        "in-row-slot"
    }

    fn schema(&self) -> &Schema {
        &self.schema
    }

    fn begin(&self, worker: usize) -> ITxn {
        ITxn {
            b: self.txns.begin(worker),
            undo: Undo::new(),
        }
    }

    fn read(&self, t: &mut ITxn, row: u64, out: &mut [u8]) -> Result<(), TxnError> {
        let fl = self.schema.field_len;
        let meta = &self.meta[row as usize];
        let _g = meta.latch.read();
        if self.txns.expired(&t.b) {
            return Err(TxnError::SnapshotTooOld);
        }
        // SAFETY: the latch is held.
        out.copy_from_slice(unsafe { self.rows.row(row) });
        let mut walked = 0;
        if meta.slot_ts.load(Ordering::Acquire) != 0 {
            walked = 1;
            match self.txns.resolve_atomic(&meta.slot_ts, t.b.id) {
                Vis::Mine => return Ok(()),
                Vis::Committed(c) if c <= t.b.start => return Ok(()),
                _ => {
                    // SAFETY: the latch is held.
                    let data = unsafe { self.slots.row(row) };
                    apply_delta(out, meta.slot_mask.load(Ordering::Relaxed), data, fl);
                }
            }
        }
        // SAFETY: the latch is held.
        let w = unsafe {
            chain::walk(
                &self.txns,
                meta.head.load(Ordering::Acquire),
                t.b.id,
                t.b.start,
                out,
                fl,
            )
        };
        record_max(&self.longest, walked + w.walked);
        Ok(())
    }

    fn update(&self, t: &mut ITxn, row: u64, field: usize, value: &[u8]) -> Result<(), TxnError> {
        let fl = self.schema.field_len;
        assert_eq!(value.len(), fl);
        let meta = &self.meta[row as usize];
        let _g = meta.latch.write();
        if self.txns.expired(&t.b) {
            return Err(TxnError::SnapshotTooOld);
        }
        // The virtual head: the slot if it is full, otherwise the newest linked record.
        let slot_full = meta.slot_ts.load(Ordering::Relaxed) != 0;
        let head = meta.head.load(Ordering::Relaxed);
        let head_vis = if slot_full {
            Some(self.txns.resolve_atomic(&meta.slot_ts, t.b.id))
        } else if !head.is_null() {
            // SAFETY: the latch is held; the head is linked.
            Some(self.txns.resolve_atomic(&unsafe { &*head }.ts, t.b.id))
        } else {
            None
        };
        let head_c = match head_vis {
            Some(Vis::Uncommitted) => return Err(TxnError::WriteConflict),
            Some(Vis::Committed(c)) if c > t.b.start => return Err(TxnError::WriteConflict),
            Some(Vis::Committed(c)) => Some(c),
            _ => None,
        };
        // SAFETY: the latch is held exclusively.
        let data = unsafe { self.rows.row_mut(row) };
        let field_bytes = &mut data[field * fl..(field + 1) * fl];
        if matches!(head_vis, Some(Vis::Mine)) {
            // The slot is this transaction's: its first write to a row always fills the slot.
            if meta.slot_mask.load(Ordering::Relaxed) != 1 << field {
                let head_ts = if head.is_null() {
                    0
                } else {
                    // SAFETY: the latch is held exclusively; a linked head is alive.
                    unsafe { (*head).ts.load(Ordering::Relaxed) }
                };
                let own_head = head_ts == t.b.id;
                if own_head {
                    // SAFETY: as above; the record is this transaction's.
                    let body = unsafe { &mut *(*head).body.get() };
                    if delta_offset(body.mask, field, fl).is_none() {
                        let before = body.data.capacity() as u64;
                        let (mask, d) =
                            merge_delta(body.mask, &body.data, 1 << field, field_bytes, fl);
                        body.mask = mask;
                        body.data = d;
                        self.bytes
                            .fetch_add(body.data.capacity() as u64, Ordering::Relaxed);
                        self.bytes.fetch_sub(before, Ordering::Relaxed);
                    }
                } else {
                    let rec = Rec::new(t.b.id, head, row, 1 << field, field_bytes.to_vec());
                    self.add_rec(meta, rec, &mut t.undo);
                }
            }
            field_bytes.copy_from_slice(value);
            return Ok(());
        }
        if slot_full {
            let c = head_c.expect("a full slot that is not ours is committed here");
            let mut local = self.locals[t.b.worker].0.lock().unwrap();
            let list = self.list(&mut local);
            // The slot's version leaves the slot: dropped, or counted again as the record it moves into.
            self.versions.fetch_sub(1, Ordering::Relaxed);
            // Obsolete when no listed snapshot needs it, and every snapshot not listed started after it.
            if !(c <= list.list_clock && list.applying(c) == 0) {
                // SAFETY: the latch is held exclusively.
                let old = unsafe { self.slots.row(row) }.to_vec();
                let rec = Rec::new(c, head, row, meta.slot_mask.load(Ordering::Relaxed), old);
                self.add_rec(meta, rec, &mut t.undo);
            }
            // SAFETY: the latch is held exclusively.
            unsafe { chain::prune(&self.txns, &meta.head, list, fl, &self.bytes) };
        }
        // SAFETY: the latch is held exclusively.
        unsafe { self.slots.row_mut(row) }.copy_from_slice(field_bytes);
        meta.slot_mask.store(1 << field, Ordering::Relaxed);
        meta.slot_ts.store(t.b.id, Ordering::Release);
        self.versions.fetch_add(1, Ordering::Relaxed);
        t.undo.slots.push(row);
        field_bytes.copy_from_slice(value);
        Ok(())
    }

    fn commit(&self, mut t: ITxn) -> u64 {
        if t.undo.slots.is_empty() {
            self.txns.end(&t.b);
            return t.b.start;
        }
        let c = self.txns.commit_ts(&t.b);
        for &row in &t.undo.slots {
            let _ = self.meta[row as usize].slot_ts.compare_exchange(
                t.b.id,
                c,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        }
        for r in &t.undo.recs {
            let _ =
                r.ts.compare_exchange(t.b.id, c, Ordering::AcqRel, Ordering::Relaxed);
        }
        self.txns.end(&t.b);
        let mut local = self.locals[t.b.worker].0.lock().unwrap();
        local
            .committed
            .push_back((c, std::mem::replace(&mut t.undo, Undo::new())));
        self.release(&mut local, false);
        c
    }

    fn abort(&self, t: ITxn) {
        let fl = self.schema.field_len;
        // Sorted while this transaction still holds every row it wrote, so no other writer is pruning them.
        let mut own = Vec::new();
        let mut moved_linked = Vec::new();
        let mut moved_unlinked = Vec::new();
        for rec in t.undo.recs {
            if rec.ts.load(Ordering::Relaxed) == t.b.id {
                own.push(rec);
            } else if rec.linked.load(Ordering::Relaxed) {
                moved_linked.push(rec);
            } else {
                moved_unlinked.push(rec);
            }
        }
        for rec in &own {
            let meta = &self.meta[rec.row as usize];
            let _g = meta.latch.write();
            // SAFETY: the latch is held exclusively; the record is this transaction's and linked.
            let body = unsafe { &*rec.body.get() };
            // SAFETY: as above.
            let data = unsafe { self.rows.row_mut(rec.row) };
            apply_delta(data, body.mask, &body.data, fl);
            // SAFETY: as above.
            unsafe { chain::unlink(&meta.head, rec.ptr()) };
        }
        for &row in &t.undo.slots {
            let meta = &self.meta[row as usize];
            let _g = meta.latch.write();
            // SAFETY: the latch is held exclusively.
            let data = unsafe { self.rows.row_mut(row) };
            // SAFETY: as above.
            let before = unsafe { self.slots.row(row) };
            apply_delta(data, meta.slot_mask.load(Ordering::Relaxed), before, fl);
            meta.slot_ts.store(0, Ordering::Release);
            self.versions.fetch_sub(1, Ordering::Relaxed);
        }
        self.txns.aborted(&t.b);
        self.txns.end(&t.b);
        self.free(own);
        self.free(moved_unlinked);
        if !moved_linked.is_empty() {
            // Other transactions' committed versions: released with the next batch, at or after the current clock.
            let mut local = self.locals[t.b.worker].0.lock().unwrap();
            local.committed.push_back((
                self.txns.current(),
                Undo {
                    slots: Vec::new(),
                    recs: moved_linked,
                },
            ));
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
            fixed_bytes: self.schema.rows
                * (self.schema.field_len + std::mem::size_of::<Meta>()) as u64,
            pinned_bytes: 0,
            longest_chain: self.longest.load(Ordering::Relaxed),
        }
    }
}
