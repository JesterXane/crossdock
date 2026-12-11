//! Applying a logged `ROW` change to a page, and its inverse (wiki: CrossDB-Storage-Format, "Records"): redo applies
//! a change or a CLR's change; undo applies a change's inverse and logs it as a CLR.

use crossdb_page::row::{HAS_OLDER_VERSIONS, RowPage};
use crossdb_page::{PageId, PutError};
use crossdb_wal::{PageChange, RowOp};

/// `tuple` (header included) with its has-older-versions flag clear. The flag is an in-memory hint of DB 28's version
/// store (decision 8): it is never logged, and a page read from its data file has it cleared, so logged images and
/// the comparisons below ignore it.
pub fn clear_version_flag(tuple: &[u8]) -> Vec<u8> {
    let mut t = tuple.to_vec();
    if t.len() >= 2 {
        let flags = u16::from_le_bytes([t[0], t[1]]) & !HAS_OLDER_VERSIONS;
        t[..2].copy_from_slice(&flags.to_le_bytes());
    }
    t
}

/// Whether two whole tuples are the same once their has-older-versions flags are ignored.
pub(crate) fn same_tuple(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.len() >= 2
        && (a[0] & !(HAS_OLDER_VERSIONS as u8)) == (b[0] & !(HAS_OLDER_VERSIONS as u8))
        && a[1..] == b[1..]
}

/// Applies `op` to page `id`'s bytes (`bytes` is empty for a page that does not exist yet). The page LSN is left for
/// the caller to set. On error the bytes are unchanged.
pub(crate) fn apply(id: PageId, bytes: &mut Vec<u8>, change: &PageChange) -> Result<(), String> {
    if let RowOp::Format = change.op {
        let mut fresh = vec![0u8; id.size()];
        RowPage::init(&mut fresh[..], id, 0);
        *bytes = fresh;
        return Ok(());
    }
    if bytes.is_empty() {
        return Err("the page does not exist and this is not its format record".into());
    }
    let mut page = RowPage::trusted(&mut bytes[..]);
    let slot = change.slot;
    let put = |e: PutError| format!("{e:?}");
    match &change.op {
        RowOp::Format => unreachable!("handled above"),
        RowOp::Insert { new } => page.put(slot, new).map_err(put),
        RowOp::Delete { old } => {
            if !page.tuple_bytes(slot).is_some_and(|t| same_tuple(t, old)) {
                return Err(format!(
                    "slot {slot} does not hold the tuple the record deletes"
                ));
            }
            page.delete(slot);
            Ok(())
        }
        RowOp::Replace { old, new } => {
            if !page.tuple_bytes(slot).is_some_and(|t| same_tuple(t, old)) {
                return Err(format!(
                    "slot {slot} does not hold the tuple the record replaces"
                ));
            }
            page.replace(slot, new).map_err(put)
        }
    }
}

/// The change that undoes `change`, or `None` for a format record: undoing a format changes nothing and logs no CLR
/// (the formatted page is left empty and unreferenced).
pub(crate) fn inverse(change: &PageChange) -> Option<PageChange> {
    let op = match &change.op {
        RowOp::Format => return None,
        RowOp::Insert { new } => RowOp::Delete { old: new.clone() },
        RowOp::Delete { old } => RowOp::Insert { new: old.clone() },
        RowOp::Replace { old, new } => RowOp::Replace {
            old: new.clone(),
            new: old.clone(),
        },
    };
    Some(PageChange {
        page: change.page,
        slot: change.slot,
        op,
    })
}

/// The page LSN of a page's bytes; 0 for a page that does not exist.
pub(crate) fn page_lsn(bytes: &[u8]) -> u64 {
    if bytes.is_empty() {
        0
    } else {
        RowPage::trusted(bytes).header().lsn
    }
}

pub(crate) fn set_lsn(bytes: &mut [u8], lsn: u64) {
    RowPage::trusted(bytes).set_lsn(lsn);
}
