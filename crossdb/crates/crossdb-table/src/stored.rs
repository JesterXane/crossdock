//! Stored rows (DB 18 decisions 44, 188, 189, 193 and 194): a row's `row-record/2` record, with each top-level
//! `DOCUMENT` or `JSON` value too large to store inline written to a chain of `DOC` pages of the table's node class.

use crossdb_access::tree::entry_size;
use crossdb_access::{AccessError, Btree, Pages, PagesMut, doc};
use crossdb_page::PageId;
use crossdb_types::record::{self, Overflowed};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_types::{DecodeError, ValueError};

use crate::error::TableError;

/// The longest record an entry of `tree` with key `key` can hold after `fixed` bytes of its value (decision 194):
/// the largest `r` with `entry_size(key, fixed + r)` within the tree's largest entry; 0 when none fits.
pub fn max_record(tree: &Btree, key: &[u8], fixed: usize) -> usize {
    let max = tree.max_entry();
    let zeros = vec![0u8; fixed + max];
    let fits = |r: usize| entry_size(key, &zeros[..fixed + r]) <= max;
    if !fits(0) {
        return 0;
    }
    // The largest r in 0..=max that fits: entry sizes grow with the value's length.
    let (mut lo, mut hi) = (0usize, max);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Encodes `row` for a table of node class `class` as a record of at most `max_len` bytes where it can (decision
/// 194). With a writer, each value moved to overflow is written to a new `DOC` chain in its transaction; without one
/// (a probe whose record is only measured and never stored), the record names page 0.
pub(crate) fn encode<W: PagesMut>(
    types: &[Type],
    row: &[Option<Value>],
    schema_version: u32,
    class: u8,
    max_len: usize,
    mut w: Option<&mut W>,
) -> Result<Vec<u8>, TableError> {
    let mut failed: Option<AccessError> = None;
    let mut store = |bytes: &[u8]| -> Result<u64, ValueError> {
        let Some(w) = w.as_deref_mut() else {
            return Ok(0);
        };
        doc::write(w, class, bytes).map(PageId::raw).map_err(|e| {
            failed = Some(e);
            ValueError::OutOfRange {
                ty: "DOCUMENT",
                reason: "its DOC page chain could not be written",
            }
        })
    };
    let out = record::encode_stored(types, row, schema_version, max_len, &mut store);
    if let Some(e) = failed {
        return Err(e.into());
    }
    Ok(out?)
}

/// Decodes a stored record of a table of node class `class`, reading each overflowed value's chain through `p`.
/// Each chain read is added to `chains` when given. A chain must start in the table's node class.
pub(crate) fn decode<P: Pages>(
    types: &[Type],
    body: &[u8],
    class: u8,
    p: &P,
    mut chains: Option<&mut Vec<Overflowed>>,
) -> Result<Vec<Option<Value>>, TableError> {
    let mut failed: Option<AccessError> = None;
    let mut fetch = |o: Overflowed| -> Result<Vec<u8>, DecodeError> {
        let first = PageId::from_raw(o.first)
            .filter(|id| o.first != 0 && id.class() == class)
            .ok_or_else(|| {
                DecodeError::new(
                    0,
                    "first page",
                    format!(
                        "an overflow value's first page {:#x} is not a page of the table's node class {class}",
                        o.first
                    ),
                )
            })?;
        let bytes = doc::read(p, first, o.len).map_err(|e| {
            failed = Some(e);
            DecodeError::new(
                0,
                "first page",
                "the overflow value's DOC chain could not be read",
            )
        })?;
        if let Some(c) = chains.as_deref_mut() {
            c.push(o);
        }
        Ok(bytes)
    };
    let out = record::decode_stored(types, body, &mut fetch);
    if let Some(e) = failed {
        return Err(e.into());
    }
    let (_, values) = out?;
    if values.len() != types.len() {
        return Err(TableError::row(
            "a stored row has the wrong number of values",
        ));
    }
    Ok(values)
}

/// Frees the `DOC` chains of a stored record that is replaced or deleted, in `w`'s transaction.
pub(crate) fn free<W: PagesMut>(w: &mut W, chains: &[Overflowed]) -> Result<(), TableError> {
    for o in chains {
        let first = PageId::from_raw(o.first)
            .ok_or_else(|| TableError::row("an overflow value names no page"))?;
        doc::free(w, first, o.len)?;
    }
    Ok(())
}
