//! The single-version ceiling (decision 11): rows updated in place under their latch, with no versions, no
//! timestamps and no snapshots. It is not snapshot isolation, and is not a candidate. It measures what YCSB A costs
//! on this table layout and these latches with MVCC taken away, so each design's gap to it is MVCC's cost.

use crate::VersionStore;
use crate::core::{Latch, Rows, Schema, Stats, TxnError};

pub struct Single {
    schema: Schema,
    rows: Rows,
    latches: Box<[Latch]>,
}

/// A transaction of the ceiling: nothing to track.
pub struct STxn;

impl Single {
    pub fn new(schema: Schema) -> Single {
        schema.check();
        Single {
            schema,
            rows: Rows::new(&schema),
            latches: (0..schema.rows).map(|_| Latch::new()).collect(),
        }
    }
}

impl VersionStore for Single {
    type Txn = STxn;

    fn name(&self) -> &'static str {
        "single-version"
    }

    fn schema(&self) -> &Schema {
        &self.schema
    }

    fn begin(&self, _worker: usize) -> STxn {
        STxn
    }

    fn read(&self, _t: &mut STxn, row: u64, out: &mut [u8]) -> Result<(), TxnError> {
        let _g = self.latches[row as usize].read();
        // SAFETY: the row's latch is held.
        out.copy_from_slice(unsafe { self.rows.row(row) });
        Ok(())
    }

    fn update(&self, _t: &mut STxn, row: u64, field: usize, value: &[u8]) -> Result<(), TxnError> {
        let fl = self.schema.field_len;
        let _g = self.latches[row as usize].write();
        // SAFETY: the row's latch is held exclusively.
        let data = unsafe { self.rows.row_mut(row) };
        data[field * fl..(field + 1) * fl].copy_from_slice(value);
        Ok(())
    }

    fn commit(&self, _t: STxn) -> u64 {
        0
    }

    fn abort(&self, _t: STxn) {}

    fn collect(&self, _worker: usize) {}

    fn stats(&self) -> Stats {
        Stats::default()
    }
}
