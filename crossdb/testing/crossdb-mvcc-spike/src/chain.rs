//! Linked before-image chains, newest first: the record type, the visibility walk, Steam's eager pruning and
//! unlinking. Used by [`crate::hyper`] (the whole chain) and [`crate::inrow`] (the overflow chain behind the slot).
//!
//! Every function here is called with the owning row's latch held: shared for [`walk`], exclusive for the rest.
//! Records are freed only by their owner, after they have been unlinked under that latch.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};

use crate::core::{ActiveList, Txns, Vis, apply_delta, merge_delta};

/// One before-image delta.
pub(crate) struct Rec {
    /// The timestamp of the transaction whose change this record undoes: its ID until it commits.
    pub ts: AtomicU64,
    /// The next older record. Written only under the row's exclusive latch.
    pub next: AtomicPtr<Rec>,
    pub row: u64,
    /// Whether the record is still in its row's chain. Written only under the row's exclusive latch.
    pub linked: AtomicBool,
    /// Written only under the row's exclusive latch; read under its latch.
    pub body: UnsafeCell<Body>,
}

pub(crate) struct Body {
    pub mask: u64,
    pub data: Vec<u8>,
}

impl Rec {
    pub fn new(ts: u64, next: *mut Rec, row: u64, mask: u64, data: Vec<u8>) -> Box<Rec> {
        Box::new(Rec {
            ts: AtomicU64::new(ts),
            next: AtomicPtr::new(next),
            row,
            linked: AtomicBool::new(true),
            body: UnsafeCell::new(Body { mask, data }),
        })
    }

    /// Bytes this record holds: its header and its data's capacity.
    ///
    /// # Safety
    ///
    /// The caller holds the row's latch, or owns an unlinked record.
    pub unsafe fn bytes(&self) -> u64 {
        // SAFETY: per the caller's contract no writer is changing the body.
        (std::mem::size_of::<Rec>() + unsafe { &*self.body.get() }.data.capacity()) as u64
    }

    /// The record's address, for linking. Records are boxed so it stays fixed while the record is linked.
    pub fn ptr(&self) -> *mut Rec {
        self as *const Rec as *mut Rec
    }
}

/// Outcome of a visibility walk.
pub(crate) struct Walk {
    pub walked: u64,
    pub applied: u64,
    /// The walk stopped at a record whose change the snapshot sees (or its own); nothing older matters.
    pub stopped: bool,
}

/// Applies to `out` every record from `p` on that the snapshot `(me, start)` must undo, stopping at the first change
/// it sees (HyPer, SIGMOD 2015, §3.1).
///
/// # Safety
///
/// The caller holds the row's latch.
pub(crate) unsafe fn walk(
    txns: &Txns,
    mut p: *mut Rec,
    me: u64,
    start: u64,
    out: &mut [u8],
    fl: usize,
) -> Walk {
    let mut w = Walk {
        walked: 0,
        applied: 0,
        stopped: false,
    };
    while !p.is_null() {
        // SAFETY: linked records are alive while the caller holds the latch (module docs).
        let r = unsafe { &*p };
        w.walked += 1;
        match txns.resolve_atomic(&r.ts, me) {
            Vis::Mine => {
                w.stopped = true;
                break;
            }
            Vis::Committed(c) if c <= start => {
                w.stopped = true;
                break;
            }
            _ => {
                // SAFETY: the body is written only under the exclusive latch, which the caller's latch excludes.
                let body = unsafe { &*r.body.get() };
                apply_delta(out, body.mask, &body.data, fl);
                w.applied += 1;
            }
        }
        p = r.next.load(Ordering::Acquire);
    }
    w
}

/// Steam's eager pruning (PVLDB 13(2) §4.3) of the chain that `link` points into. Every record that `link` reaches is
/// a candidate; callers that must keep the chain's head (for the write-conflict check) pass the head's `next`.
///
/// - Records not committed, or committed after the list's counter value, are kept as they are.
/// - Of the rest, records that the same number of listed snapshots apply form a group and are merged into the
///   group's oldest record (the oldest value of each field wins).
/// - Records no listed snapshot applies are unlinked.
///
/// `bytes` tracks the memory merging adds or frees.
///
/// # Safety
///
/// The caller holds the row's latch exclusively.
pub(crate) unsafe fn prune(
    txns: &Txns,
    link: &AtomicPtr<Rec>,
    list: &ActiveList,
    fl: usize,
    bytes: &AtomicU64,
) {
    // SAFETY (every dereference below): the exclusive latch is held, so linked records are alive and no reader is
    // walking the chain.
    let mut prev: &AtomicPtr<Rec> = link;
    let mut p = prev.load(Ordering::Relaxed);
    while !p.is_null() {
        // SAFETY: the exclusive latch is held, so linked records are alive and no reader is walking the chain.
        let r = unsafe { &*p };
        match txns.resolve_atomic(&r.ts, 0) {
            Vis::Committed(c) if c <= list.list_clock => break,
            _ => {
                prev = &r.next;
                p = r.next.load(Ordering::Relaxed);
            }
        }
    }
    let mut group: Vec<*mut Rec> = Vec::new();
    let mut group_k = usize::MAX;
    while !p.is_null() {
        // SAFETY: the exclusive latch is held, so linked records are alive and no reader is walking the chain.
        let r = unsafe { &*p };
        let c = match txns.resolve_atomic(&r.ts, 0) {
            Vis::Committed(c) => c,
            v => unreachable!("a record behind a committed one is committed, found {v:?}"),
        };
        let next = r.next.load(Ordering::Relaxed);
        let k = list.applying(c);
        if k == 0 {
            // SAFETY: as this function's own contract.
            prev = unsafe { flush(&mut group, prev, fl, bytes) };
            let mut q = p;
            while !q.is_null() {
                // SAFETY: the exclusive latch is held, so linked records are alive and no reader is walking the chain.
                let qr = unsafe { &*q };
                let qn = qr.next.load(Ordering::Relaxed);
                qr.linked.store(false, Ordering::Relaxed);
                q = qn;
            }
            prev.store(std::ptr::null_mut(), Ordering::Release);
            return;
        }
        if k != group_k {
            // SAFETY: as this function's own contract.
            prev = unsafe { flush(&mut group, prev, fl, bytes) };
            group_k = k;
        }
        group.push(p);
        p = next;
    }
    // SAFETY: as this function's own contract.
    unsafe { flush(&mut group, prev, fl, bytes) };
}

/// Merges a group into its oldest record, links it after `prev`, and returns the survivor's `next` link.
///
/// # Safety
///
/// As [`prune`].
unsafe fn flush<'a>(
    group: &mut Vec<*mut Rec>,
    prev: &'a AtomicPtr<Rec>,
    fl: usize,
    bytes: &AtomicU64,
) -> &'a AtomicPtr<Rec> {
    let Some(&survivor) = group.last() else {
        return prev;
    };
    // SAFETY: as `prune`. The survivor stays linked, so the returned reference stays valid while the latch is held.
    let s: &'a Rec = unsafe { &*survivor };
    // SAFETY: the exclusive latch is held, so no one else reads or writes the survivor's body.
    let sb = unsafe { &mut *s.body.get() };
    for &m in group[..group.len() - 1].iter().rev() {
        // SAFETY: the exclusive latch is held, so linked records are alive and no reader is walking the chain.
        let mr = unsafe { &*m };
        // SAFETY: as above; `m` is not the survivor, so this does not alias `sb`.
        let mb = unsafe { &*mr.body.get() };
        if mb.mask & !sb.mask != 0 {
            let before = sb.data.capacity() as u64;
            let (mask, data) = merge_delta(sb.mask, &sb.data, mb.mask, &mb.data, fl);
            sb.mask = mask;
            sb.data = data;
            bytes.fetch_add(sb.data.capacity() as u64, Ordering::Relaxed);
            bytes.fetch_sub(before, Ordering::Relaxed);
        }
        mr.linked.store(false, Ordering::Relaxed);
    }
    prev.store(survivor, Ordering::Release);
    group.clear();
    &s.next
}

/// Removes `rec` from the chain starting at `head`.
///
/// # Safety
///
/// The caller holds the row's latch exclusively and `rec` is linked in this chain.
pub(crate) unsafe fn unlink(head: &AtomicPtr<Rec>, rec: *mut Rec) {
    // SAFETY: the exclusive latch is held and `rec` is linked, so it is alive.
    let r = unsafe { &*rec };
    let next = r.next.load(Ordering::Relaxed);
    let mut link = head;
    loop {
        let q = link.load(Ordering::Relaxed);
        assert!(!q.is_null(), "a linked record is in its row's chain");
        if q == rec {
            link.store(next, Ordering::Release);
            break;
        }
        // SAFETY: `q` is linked in this chain, so it is alive while the latch is held.
        let qr = unsafe { &*q };
        link = &qr.next;
    }
    r.linked.store(false, Ordering::Relaxed);
}
