//! [`VersionStore`]: the hook through which the page cache keeps row-level before-images for readers (DB 28
//! decisions 7, 11 and 15).
//!
//! The page cache lives in the storage layer and the version store in crossdb-mvcc, in the transactions layer above
//! it, so the cache names only this trait. Without a store the cache keeps DB 28a's whole-page copies for every
//! commit a reader can still see. With one, each published page chooses (decision 11): a **page copy** when the
//! commit formatted the page or when its row undo would pass the store's threshold, else **row undo**: one record
//! per changed slot, holding the tuple the slot had before the commit (or that it had none). A `BTREE` node keeps row
//! undo by key (DB 18 decisions 91, 93 and 94): one record per changed key, holding the value the node had for it
//! before the commit (or that it had none).

use crossdb_page::PageId;

/// What a record names on its page: a `ROW` page's slot, or a `BTREE` node's entry by its whole key (DB 18 decision
/// 93). Slots order before keys; keys order by their bytes, as in the node.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Name {
    Slot(u32),
    Key(Vec<u8>),
}

/// The version store the page cache keeps row undo in.
///
/// Sequence numbers are the cache's commit sequence numbers (decision 13). A record of commit `S` holds the tuple a
/// slot had just before `S`: the slot's value for every pin `n` with `n < S` back to the slot's previous record.
/// A pin at `n` therefore takes, per slot, the record with the smallest `S > n` (below the base version's bound),
/// and the base page's tuple when there is none.
///
/// The cache calls [`VersionStore::keep`] under its lock, before the old page version is dropped, so a reader never
/// finds neither. The store keeps every record some pin may still need: a record of commit `S` is needed while a
/// pin lies in `[S', S)`, where `S'` is the slot's previous record's commit.
pub trait VersionStore: Send + Sync {
    /// The bytes one record takes (the `version-record/2` encoding), for the hybrid's choice.
    fn record_len(&self, name: &Name, before: Option<&[u8]>) -> usize;

    /// The most row-undo bytes one commit may keep for one page of `page_size` bytes before the page gets a page
    /// copy instead (decision 11).
    fn copy_threshold(&self, page_size: usize) -> usize;

    /// Keeps commit `seq`'s records for `page`: each changed slot and the tuple it held before (header included,
    /// flags clear), or each changed key and the value it had; `None` when the slot held no live tuple or the node no
    /// entry with the key.
    fn keep(&self, seq: u64, page: PageId, records: &[(Name, Option<&[u8]>)]);

    /// Whether `name` on `page` has a record.
    fn chained(&self, page: PageId, name: &Name) -> bool;

    /// Whether anything on `page` has a record.
    fn has_page(&self, page: PageId) -> bool;

    /// What `name` on `page` held for a pin at `n`, from the record of the smallest commit `S` with `n < S < end`:
    /// `Some(Some(bytes))`, `Some(None)` (no live tuple or no entry), or `None` when there is no such record.
    fn before(&self, page: PageId, name: &Name, n: u64, end: u64) -> Option<Option<Vec<u8>>>;

    /// [`VersionStore::before`] for every name on `page` that has such a record, in name order.
    fn before_all(&self, page: PageId, n: u64, end: u64) -> Vec<(Name, Option<Vec<u8>>)>;

    /// The pins changed (a reader began or ended, or a commit published): `pins` are the pinned sequence numbers,
    /// ascending, and `current` is the latest commit's. Frees every record no pin can need (inline GC, decision 9).
    fn collect(&self, pins: &[u64], current: u64);

    /// The bytes the cache's page copies take now, for the size alert (decision 10).
    fn page_copies(&self, bytes: u64);

    /// The hybrid chose for one page of one commit: a page copy, or row undo (for the counters).
    fn chose(&self, page_copy: bool);
}
