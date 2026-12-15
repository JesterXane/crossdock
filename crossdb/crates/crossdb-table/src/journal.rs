//! The scheduler's decision journal (DB 18 decisions 40 and 176 to 180), for rule 16: every automatic physical
//! change is recorded and can be undone.
//!
//! Each scheduler step that changed something, each undo, and each switch of the scheduler off or on is an
//! [`Entry`] with an ID that only grows. The journal keeps the last `capacity` entries in memory (default 4,096); an
//! entry that dropped out can no longer be undone by ID. Every entry is also emitted as a `crossdb.decisions` event,
//! the permanent record that DB 88's decision log reads.
//!
//! Each entry carries its [`Inverse`] (decision 177): merge the two leaves of a pre-split back, expand the leaves a
//! compression made, put a re-placed region's records back at their old coordinates, or nothing for a change-buffer
//! merge, which keeps the same entries in the same page. An undo runs the inverse in a system transaction of its own
//! and is an entry itself.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use crossdb_access::Object;
use crossdb_page::PageId;
use crossdb_sys::events::Event;

use crate::schedule::JobKind;

/// What an entry records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A scheduler job step.
    Job(JobKind),
    /// An undo of another entry.
    Undo,
    /// The scheduler was switched off (`false`) or on (`true`).
    Switch(bool),
}

impl EntryKind {
    /// The event's `kind`.
    pub fn label(self) -> &'static str {
        match self {
            EntryKind::Job(JobKind::Presplit) => "presplit",
            EntryKind::Job(JobKind::MergeDeltas) => "merge_deltas",
            EntryKind::Job(JobKind::Compress) => "compress",
            EntryKind::Job(JobKind::Replace) => "replace",
            EntryKind::Job(JobKind::RebuildCsr) => "rebuild_csr",
            EntryKind::Undo => "undo",
            EntryKind::Switch(_) => "switch",
        }
    }
}

/// How an entry's change is undone (decision 177).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inverse {
    /// Merge leaf `leaf` of `object` with its right sibling: a pre-split's two halves.
    MergeBack { object: Object, leaf: PageId },
    /// Expand the compressed leaves `leaves` of `object`: a compression's result.
    Expand { object: Object, leaves: Vec<PageId> },
    /// Put the records of placement group `group` back at their old coordinates, `(uid, coordinate)`.
    Restore {
        group: u64,
        records: Vec<(u64, u64)>,
    },
    /// Nothing to undo: a change-buffer merge keeps the same entries in the same page.
    Nothing,
    /// Not undoable by ID: an undo or a switch (switch the scheduler back instead).
    None,
}

/// One journal entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: u64,
    pub kind: EntryKind,
    /// The pages it changed.
    pub pages: Vec<PageId>,
    /// The records it moved (a re-placement's region; 0 otherwise).
    pub records: u64,
    /// A short reason code.
    pub reason: &'static str,
    /// The job's urgency in periods; infinite for the fixed low priority, 0 for undos and switches.
    pub urgency: f64,
    /// The rate that triggered it: net bytes per period for a pre-split, entry bytes written per period for a merge,
    /// the record's drift for a re-placement; 0 otherwise.
    pub rate: f64,
    /// That rate's forecast error.
    pub error: f64,
    /// Its system transaction's commit LSN; `None` when it wrote nothing (a switch).
    pub lsn: Option<u64>,
    /// The entry an undo reverses.
    pub undoes: Option<u64>,
    pub inverse: Inverse,
    /// Whether it has been undone.
    pub undone: bool,
}

impl Entry {
    /// The `crossdb.decisions` event for this entry.
    pub fn event(&self) -> Event {
        let milli = |x: f64| (x * 1000.0).round();
        Event::Decision {
            id: self.id,
            kind: self.kind.label(),
            pages: self.pages.iter().map(|p| p.raw()).collect(),
            records: self.records,
            reason: self.reason,
            urgency_milli: self
                .urgency
                .is_finite()
                .then(|| milli(self.urgency.max(0.0)) as u64),
            rate_milli: milli(self.rate) as i64,
            error_milli: milli(self.error.max(0.0)) as u64,
            lsn: self.lsn.unwrap_or(0),
            undoes: self.undoes,
        }
    }
}

/// The journal's options (decision 176), an engine option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalOptions {
    /// Entries kept. Default 4,096.
    pub capacity: usize,
}

impl Default for JournalOptions {
    fn default() -> JournalOptions {
        JournalOptions { capacity: 4_096 }
    }
}

struct Ring {
    entries: VecDeque<Entry>,
    next: u64,
}

/// The decision journal.
pub struct Journal {
    options: JournalOptions,
    ring: Mutex<Ring>,
}

impl Journal {
    pub fn new(options: JournalOptions) -> Journal {
        Journal {
            options,
            ring: Mutex::new(Ring {
                entries: VecDeque::new(),
                next: 1,
            }),
        }
    }

    fn ring(&self) -> std::sync::MutexGuard<'_, Ring> {
        self.ring.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records `entry` under the next ID (its own `id` is ignored), dropping the oldest entry when full, and returns
    /// it with its ID.
    pub fn record(&self, mut entry: Entry) -> Entry {
        let mut r = self.ring();
        entry.id = r.next;
        r.next += 1;
        if r.entries.len() >= self.options.capacity.max(1) {
            r.entries.pop_front();
        }
        r.entries.push_back(entry.clone());
        entry
    }

    /// Entry `id`, while the ring still holds it.
    pub fn get(&self, id: u64) -> Option<Entry> {
        let r = self.ring();
        let first = r.entries.front()?.id;
        let i = usize::try_from(id.checked_sub(first)?).ok()?;
        r.entries.get(i).cloned()
    }

    /// Marks entry `id` undone; `false` when the ring no longer holds it.
    pub(crate) fn mark_undone(&self, id: u64) -> bool {
        let mut r = self.ring();
        let Some(first) = r.entries.front().map(|e| e.id) else {
            return false;
        };
        let Some(i) = id.checked_sub(first).and_then(|d| usize::try_from(d).ok()) else {
            return false;
        };
        match r.entries.get_mut(i) {
            Some(e) => {
                e.undone = true;
                true
            }
            None => false,
        }
    }

    /// The entries held, oldest first.
    pub fn entries(&self) -> Vec<Entry> {
        self.ring().entries.iter().cloned().collect()
    }

    /// The entries' size in memory, for the memory cap: each entry's own size plus its pages and records.
    pub fn memory_bytes(&self) -> u64 {
        self.ring()
            .entries
            .iter()
            .map(|e| {
                let extra = match &e.inverse {
                    Inverse::Expand { leaves, .. } => leaves.len() * size_of::<PageId>(),
                    Inverse::Restore { records, .. } => records.len() * 16,
                    _ => 0,
                };
                (size_of::<Entry>() + e.pages.len() * size_of::<PageId>() + extra) as u64
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Entry {
        Entry {
            id: 0,
            kind: EntryKind::Job(JobKind::Presplit),
            pages: vec![PageId::new(12, 4).unwrap()],
            records: 0,
            reason: "presplit-forecast",
            urgency: 1.25,
            rate: 840.0,
            error: 12.5,
            lsn: Some(9),
            undoes: None,
            inverse: Inverse::Nothing,
            undone: false,
        }
    }

    #[test]
    fn ids_grow_and_the_oldest_drop_out() {
        let j = Journal::new(JournalOptions { capacity: 3 });
        let ids: Vec<u64> = (0..5).map(|_| j.record(entry()).id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5]);
        assert!(j.get(1).is_none() && j.get(2).is_none());
        assert_eq!(j.get(3).unwrap().id, 3);
        assert_eq!(j.get(5).unwrap().id, 5);
        assert!(j.get(6).is_none());
        assert_eq!(j.entries().len(), 3);
        assert!(j.mark_undone(4) && j.get(4).unwrap().undone);
        assert!(!j.mark_undone(1));
        assert!(j.memory_bytes() > 0);
    }

    #[test]
    fn the_event_carries_the_entry_in_thousandths() {
        let e = Journal::new(JournalOptions::default()).record(entry());
        assert_eq!(
            e.event(),
            Event::Decision {
                id: 1,
                kind: "presplit",
                pages: vec![PageId::new(12, 4).unwrap().raw()],
                records: 0,
                reason: "presplit-forecast",
                urgency_milli: Some(1_250),
                rate_milli: 840_000,
                error_milli: 12_500,
                lsn: 9,
                undoes: None,
            }
        );
        let low = Entry {
            urgency: f64::INFINITY,
            ..entry()
        };
        assert!(matches!(
            low.event(),
            Event::Decision {
                urgency_milli: None,
                ..
            }
        ));
    }
}
