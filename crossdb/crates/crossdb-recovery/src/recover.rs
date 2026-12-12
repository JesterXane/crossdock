//! ARIES crash recovery (DB 17 decision 7; wiki: CrossDB-Storage-Format, "Where recovery starts") and rollback
//! (decision 9).
//!
//! 1. **Analysis** reads the log from the latest checkpoint's begin LSN (or the scan start without one), starting
//!    from the checkpoint's tables: it finds the transactions with no commit or abort record (the losers) and every
//!    page changed since (the dirty page table).
//! 2. **Redo** repeats history from the lowest recovery LSN: every change and CLR whose page is older than the
//!    record (page LSN below the record's LSN) is applied, the losers' included.
//! 3. **Undo** rolls the losers back together, always the record with the highest LSN next: each change is undone
//!    by its inverse, logged as a CLR whose undo-next LSN is the change's previous LSN; a CLR met on the way jumps to
//!    its undo-next LSN, so nothing is undone twice after a crash during undo. Each loser ends with an abort record.
//!
//! Then a checkpoint is taken, so the next recovery starts here.

use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossdb_diag::Telemetry;
use crossdb_page::{ActiveTxn, PageId};
use crossdb_sys::events::Event;
use crossdb_wal::{RecordBody, Wal, WalError};

use crate::apply::inverse;
use crate::cache::PageCache;
use crate::checkpoint::{Taken, Trigger, take};
use crate::error::RecoveryError;
use crate::stats::stats;

/// One transaction rolled back: the CLRs written and its abort record's LSN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Undone {
    pub txn: u64,
    pub clrs: u64,
    pub abort_lsn: u64,
}

/// What recovery found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    /// The latest checkpoint record's LSN; 0 when there was none.
    pub checkpoint: u64,
    /// Where analysis read from: the checkpoint's begin LSN, or the scan start.
    pub analysis_start: u64,
    /// Where redo read from: the lowest recovery LSN, or the analysis start if lower.
    pub redo_start: u64,
    /// The end of the log when recovery started.
    pub end: u64,
    /// Transactions whose commit record analysis read, in log order.
    pub committed: Vec<u64>,
    /// The losers, rolled back, in the order their abort records were written.
    pub losers: Vec<Undone>,
    /// Records redo applied.
    pub records_redone: u64,
    /// Pages redo changed.
    pub pages_redone: Vec<PageId>,
    /// Log bytes read by analysis and redo.
    pub log_bytes: u64,
    /// Time of analysis, redo and undo.
    pub phases: [Duration; 3],
    /// The checkpoint taken at the end; `None` while the log's end is in a `wal-segment/1` segment (decision 17).
    pub taken: Option<Taken>,
}

/// A log read at `lsn` that failed because the log no longer keeps it is a gap; anything else stays as it is.
fn gap(lsn: u64, e: WalError) -> RecoveryError {
    match e {
        WalError::InvalidArgument { what } => RecoveryError::LogGap { lsn, reason: what },
        WalError::SegmentMissing { file, .. } => RecoveryError::LogGap {
            lsn,
            reason: format!("{file} does not exist"),
        },
        e => RecoveryError::Wal(e),
    }
}

/// Undoes one record of transaction `txn`, the one at `lsn`: returns the next LSN to undo and whether a CLR was
/// written.
fn undo_step(
    wal: &Wal,
    cache: &PageCache,
    txn: u64,
    lsn: u64,
) -> Result<(u64, bool), RecoveryError> {
    let r = wal.read_at(lsn).map_err(|e| gap(lsn, e))?;
    if r.txn != txn {
        return Err(RecoveryError::LogGap {
            lsn,
            reason: format!(
                "the record there belongs to transaction {}, not {txn}",
                r.txn
            ),
        });
    }
    match r.body {
        RecordBody::Change(c) => match inverse(&c, undo_locator_empty(cache, txn, &c)?) {
            Some(inv) => {
                cache.compensate(txn, inv, r.prev_lsn)?;
                Ok((r.prev_lsn, true))
            }
            None => {
                cache.skip(txn, r.prev_lsn);
                Ok((r.prev_lsn, false))
            }
        },
        RecordBody::Clr { undo_next, .. } => {
            cache.skip(txn, undo_next);
            Ok((undo_next, false))
        }
        other => Err(RecoveryError::LogGap {
            lsn,
            reason: format!(
                "undo reached a {} record of transaction {txn}",
                other.kind_name()
            ),
        }),
    }
}

/// For a `LOCATOR` change, the empty entry of its page as `txn` sees it now; `None` for any other change.
fn undo_locator_empty(
    cache: &PageCache,
    txn: u64,
    c: &crossdb_wal::PageChange,
) -> Result<Option<u64>, RecoveryError> {
    if !matches!(c.op, crossdb_wal::PageOp::Locator(_)) {
        return Ok(None);
    }
    let page = cache.page_for(txn, c.page)?;
    match page.as_deref().and_then(crate::apply::locator_empty) {
        Some(empty) => Ok(Some(empty)),
        None => Err(RecoveryError::invalid(format!(
            "undo of a LOCATOR change: page {} is not a LOCATOR page",
            c.page
        ))),
    }
}

/// Rolls back transaction `txn`, active in `cache`, from `last_lsn` (its undo-next LSN) along its previous-LSN
/// chain (decision 9): a CLR per change undone, then its abort record. Runtime rollback (DB 28a) and recovery's undo
/// pass both use it.
pub fn rollback(
    wal: &Wal,
    cache: &PageCache,
    txn: u64,
    last_lsn: u64,
) -> Result<Undone, RecoveryError> {
    let mut next = last_lsn;
    let mut clrs = 0;
    while next != 0 {
        let (n, clr) = undo_step(wal, cache, txn, next)?;
        clrs += u64::from(clr);
        next = n;
    }
    let abort_lsn = cache.abort(txn)?;
    Ok(Undone {
        txn,
        clrs,
        abort_lsn,
    })
}

/// Recovers the data directory of `wal` and `cache` after a crash, or after a clean shutdown (then it finds nothing
/// to do). Call it once, after the log and the page store open and before anything else uses them. With
/// `telemetry`, the recovery metrics go to its registry.
pub fn recover(
    wal: &Arc<Wal>,
    cache: &PageCache,
    telemetry: Option<&Arc<Telemetry>>,
) -> Result<RecoveryReport, RecoveryError> {
    let stats = telemetry.map(stats);
    let events = wal.storage().events();
    let end = wal.flushed_lsn();

    // Analysis.
    let t0 = Instant::now();
    let (checkpoint, start, mut active, mut dirty) = match wal.latest_checkpoint()? {
        Some((lsn, c)) => (
            lsn,
            c.begin_lsn,
            c.txns
                .iter()
                .map(|t| {
                    (
                        t.txn,
                        ActiveTxn {
                            txn: t.txn,
                            first_lsn: t.first_lsn,
                            last_lsn: t.last_lsn,
                            undo_next: t.undo_next,
                        },
                    )
                })
                .collect::<BTreeMap<_, _>>(),
            c.pages
                .iter()
                .map(|p| (p.page, p.rec_lsn))
                .collect::<BTreeMap<_, _>>(),
        ),
        None => (0, wal.scan_start(), BTreeMap::new(), BTreeMap::new()),
    };
    events.emit(&Event::RecoveryStarted { checkpoint, start });
    let mut committed = Vec::new();
    let mut reader = wal.reader(start).map_err(|e| gap(start, e))?;
    while let Some(r) = reader.next() {
        let r = r?;
        let (lsn, txn) = (r.lsn, r.txn);
        let undo_next = match &r.body {
            RecordBody::Checkpoint(_) => continue,
            RecordBody::Commit | RecordBody::Abort => {
                active.remove(&txn);
                if matches!(r.body, RecordBody::Commit) {
                    committed.push(txn);
                }
                continue;
            }
            RecordBody::Change(_) => lsn,
            RecordBody::Clr { undo_next, .. } => *undo_next,
        };
        let t = active.entry(txn).or_insert(ActiveTxn {
            txn,
            first_lsn: lsn,
            last_lsn: lsn,
            undo_next,
        });
        t.last_lsn = lsn;
        t.undo_next = undo_next;
        let page = r.body.change().expect("a change or CLR").page;
        dirty.entry(page).or_insert(reader.batch());
    }
    let analysis = t0.elapsed();

    // Redo.
    let t1 = Instant::now();
    let redo_start = dirty
        .values()
        .copied()
        .chain([start])
        .min()
        .unwrap_or(start);
    let mut records_redone = 0;
    let mut pages_redone = BTreeSet::new();
    let mut reader = wal.reader(redo_start).map_err(|e| gap(redo_start, e))?;
    while let Some(r) = reader.next() {
        let r = r?;
        let Some(change) = r.body.change() else {
            continue;
        };
        let batch = reader.batch();
        match dirty.get(&change.page) {
            Some(&rec) if batch >= rec => {}
            _ => continue,
        }
        if cache.redo(r.lsn, batch, change)? {
            records_redone += 1;
            pages_redone.insert(change.page);
        }
    }
    let redo = t1.elapsed();

    // Undo.
    let t2 = Instant::now();
    cache.restore(active.values().copied());
    let mut heap: BinaryHeap<(u64, u64)> = active.values().map(|t| (t.undo_next, t.txn)).collect();
    let mut clrs: BTreeMap<u64, u64> = BTreeMap::new();
    let mut losers = Vec::new();
    while let Some((lsn, txn)) = heap.pop() {
        if lsn == 0 {
            let abort_lsn = cache.abort(txn)?;
            let u = Undone {
                txn,
                clrs: clrs.get(&txn).copied().unwrap_or(0),
                abort_lsn,
            };
            events.emit(&Event::RecoveryLoserUndone {
                txn,
                clrs: u.clrs,
                abort_lsn,
            });
            losers.push(u);
            continue;
        }
        let (next, clr) = undo_step(wal, cache, txn, lsn)?;
        *clrs.entry(txn).or_default() += u64::from(clr);
        heap.push((next, txn));
    }
    let undo = t2.elapsed();

    let log_bytes = (end - start.min(end)) + (end - redo_start.min(end));
    if let Some(s) = &stats {
        for (i, d) in [analysis, redo, undo].iter().enumerate() {
            s.phase(i, d.as_nanos() as u64);
        }
        s.recovered(log_bytes, pages_redone.len() as u64, losers.len() as u64);
    }
    events.emit(&Event::RecoveryFinished {
        losers: losers.len() as u64,
        records_redone,
        pages_redone: pages_redone.len() as u64,
        log_bytes,
        duration_us: (analysis + redo + undo).as_micros() as u64,
    });
    let taken = take(wal, cache, Trigger::Recovery, stats.as_deref())?;
    Ok(RecoveryReport {
        checkpoint,
        analysis_start: start,
        redo_start,
        end,
        committed,
        losers,
        records_redone,
        pages_redone: pages_redone.into_iter().collect(),
        log_bytes,
        phases: [analysis, redo, undo],
        taken,
    })
}
