//! Record UIDs (DB 18 decision 31; wiki: CrossDB-Storage-Format, "ANCHOR pages"): handed out from blocks of 4,096.
//! Taking a block first raises the anchor's high-water mark in the caller's transaction, so after a crash the next
//! block starts at the mark and a UID is never reused, though some may be skipped.

use crossdb_page::anchor::AnchorField;
use crossdb_page::locator::UID_LIMIT;

use crate::anchor;
use crate::error::AccessError;
use crate::pages::PagesMut;

/// How many UIDs one block holds.
pub const UID_BLOCK: u64 = 4_096;

/// The block of UIDs being handed out, in memory: `next..end`.
///
/// The block is good only while the anchor's high-water mark is `end`. A transaction that took the block and rolled
/// back put the mark back; the next call sees the difference and takes a fresh block from the mark, so the UIDs the
/// rolled-back transaction used, which nothing durable names, are handed out again rather than past the mark.
#[derive(Debug, Default)]
pub struct UidBlocks {
    next: u64,
    end: u64,
}

impl UidBlocks {
    pub fn new() -> UidBlocks {
        UidBlocks::default()
    }

    /// Hands out the next UID, taking a block in `w`'s transaction when needed.
    pub fn take<W: PagesMut>(&mut self, w: &mut W) -> Result<u64, AccessError> {
        let mark = anchor::get(w, AnchorField::UidHighWater)?;
        if mark != self.end || self.next == self.end {
            let end = mark
                .checked_add(UID_BLOCK)
                .filter(|&e| e <= UID_LIMIT)
                .ok_or(AccessError::Exhausted {
                    what: "record UIDs",
                    limit: UID_LIMIT,
                })?;
            anchor::set(w, AnchorField::UidHighWater, end)?;
            self.next = mark;
            self.end = end;
        }
        let uid = self.next;
        self.next += 1;
        Ok(uid)
    }
}
