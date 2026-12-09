//! The reference model: snapshot isolation written as plainly as possible, for the differential tests (decision 7).
//!
//! Each row keeps every committed image with its commit timestamp, oldest first, and nothing is ever reclaimed. A
//! read returns the transaction's own write if it has one, otherwise the newest image committed at or before its
//! start. Timestamps follow the same counter rules as [`crate::core`], so every design must return the same commit
//! timestamps, values and errors for the same sequence of calls.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::VersionStore;
use crate::core::{Config, FIRST_TS, Schema, Stats, TxnError, initial_byte};

pub struct Model {
    schema: Schema,
    config: Config,
    inner: Mutex<Inner>,
}

struct Inner {
    clock: u64,
    /// Committed images per row, oldest first. Empty means the row still holds its initial value.
    rows: HashMap<u64, Vec<(u64, Vec<u8>)>>,
    /// Which worker holds an uncommitted write on each row.
    writers: HashMap<u64, usize>,
    open: Vec<bool>,
}

pub struct MTxn {
    worker: usize,
    start: u64,
    start_nanos: u64,
    writes: HashMap<u64, Vec<u8>>,
}

impl Model {
    pub fn new(schema: Schema, workers: usize, config: Config) -> Model {
        schema.check();
        Model {
            schema,
            config,
            inner: Mutex::new(Inner {
                clock: FIRST_TS,
                rows: HashMap::new(),
                writers: HashMap::new(),
                open: vec![false; workers],
            }),
        }
    }

    fn initial(&self, row: u64) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.schema.row_len());
        for f in 0..self.schema.fields {
            v.extend(std::iter::repeat_n(
                initial_byte(row, f),
                self.schema.field_len,
            ));
        }
        v
    }

    fn committed_at(&self, inner: &Inner, row: u64, at: u64) -> Vec<u8> {
        match inner.rows.get(&row) {
            Some(v) => match v.iter().rev().find(|(c, _)| *c <= at) {
                Some((_, img)) => img.clone(),
                None => self.initial(row),
            },
            None => self.initial(row),
        }
    }

    fn expired(&self, t: &MTxn) -> bool {
        match self.config.age_limit {
            Some(l) => (self.config.clock)().saturating_sub(t.start_nanos) > l.as_nanos() as u64,
            None => false,
        }
    }
}

impl VersionStore for Model {
    type Txn = MTxn;

    fn name(&self) -> &'static str {
        "model"
    }

    fn schema(&self) -> &Schema {
        &self.schema
    }

    fn begin(&self, worker: usize) -> MTxn {
        let mut inner = self.inner.lock().unwrap();
        assert!(
            !inner.open[worker],
            "worker {worker} already has a transaction open"
        );
        inner.open[worker] = true;
        MTxn {
            worker,
            start: inner.clock,
            start_nanos: (self.config.clock)(),
            writes: HashMap::new(),
        }
    }

    fn read(&self, txn: &mut MTxn, row: u64, out: &mut [u8]) -> Result<(), TxnError> {
        if self.expired(txn) {
            return Err(TxnError::SnapshotTooOld);
        }
        let inner = self.inner.lock().unwrap();
        match txn.writes.get(&row) {
            Some(img) => out.copy_from_slice(img),
            None => out.copy_from_slice(&self.committed_at(&inner, row, txn.start)),
        }
        Ok(())
    }

    fn update(&self, txn: &mut MTxn, row: u64, field: usize, value: &[u8]) -> Result<(), TxnError> {
        if self.expired(txn) {
            return Err(TxnError::SnapshotTooOld);
        }
        let mut inner = self.inner.lock().unwrap();
        if !txn.writes.contains_key(&row) {
            if let Some(&w) = inner.writers.get(&row)
                && w != txn.worker
            {
                return Err(TxnError::WriteConflict);
            }
            let last = inner
                .rows
                .get(&row)
                .and_then(|v| v.last())
                .map(|(c, _)| *c)
                .unwrap_or(0);
            if last > txn.start {
                return Err(TxnError::WriteConflict);
            }
            inner.writers.insert(row, txn.worker);
            let img = self.committed_at(&inner, row, txn.start);
            txn.writes.insert(row, img);
        }
        let fl = self.schema.field_len;
        txn.writes.get_mut(&row).unwrap()[field * fl..(field + 1) * fl].copy_from_slice(value);
        Ok(())
    }

    fn commit(&self, txn: MTxn) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        inner.open[txn.worker] = false;
        if txn.writes.is_empty() {
            return txn.start;
        }
        inner.clock += 1;
        let c = inner.clock;
        for (row, img) in txn.writes {
            inner.writers.remove(&row);
            inner.rows.entry(row).or_default().push((c, img));
        }
        c
    }

    fn abort(&self, txn: MTxn) {
        let mut inner = self.inner.lock().unwrap();
        inner.open[txn.worker] = false;
        for row in txn.writes.keys() {
            inner.writers.remove(row);
        }
    }

    fn collect(&self, _worker: usize) {}

    fn stats(&self) -> Stats {
        Stats::default()
    }
}
