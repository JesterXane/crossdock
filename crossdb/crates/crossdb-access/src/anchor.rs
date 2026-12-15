//! The anchor, page `12:1` (wiki: CrossDB-Storage-Format, "ANCHOR pages"; DB 18 decisions 76 and 81): creating it
//! with the database, reading and setting its fields, and handing out object IDs.

use crossdb_page::anchor::{AnchorField, AnchorPage, anchor_id};
use crossdb_page::{PageId, PageType};
use crossdb_wal::AnchorOp;

use crate::alloc::allocate;
use crate::error::AccessError;
use crate::pages::{Pages, PagesMut};

/// Object IDs stay below this, so a table's object ID is a `u32` table ID (decision 81).
pub const OBJECT_ID_LIMIT: u64 = 1 << 32;

/// Creates the anchor in a database that has no pages yet: the first page the allocator hands out in size class 12
/// is `12:1`, which is then formatted as the anchor. Refused when the anchor exists or `12:1` is taken.
pub fn create<W: PagesMut>(w: &mut W) -> Result<(), AccessError> {
    let id = anchor_id();
    if w.page(id)?.is_some() {
        return Err(AccessError::Invalid {
            what: "the database already has its anchor".into(),
        });
    }
    let got = allocate(w, id.class())?;
    if got != id {
        return Err(AccessError::corrupt(
            got,
            "the anchor's place 12:1 is taken, so the database cannot get its anchor",
        ));
    }
    w.apply(id, 0, AnchorOp::Format)?;
    Ok(())
}

/// Whether the database has its anchor.
pub fn exists<P: Pages>(p: &P) -> Result<bool, AccessError> {
    Ok(p.page(anchor_id())?.is_some())
}

/// Field `field`'s value.
pub fn get<P: Pages>(p: &P, field: AnchorField) -> Result<u64, AccessError> {
    let id = anchor_id();
    let bytes = p
        .page(id)?
        .ok_or_else(|| AccessError::corrupt(id, "the database has no anchor"))?;
    if bytes[8..10] != (PageType::Anchor as u16).to_le_bytes() {
        return Err(AccessError::corrupt(id, "page 12:1 is not the ANCHOR page"));
    }
    Ok(AnchorPage::trusted(&bytes[..]).get(field))
}

/// Sets field `field` to `new`, logged in `w`'s transaction. Nothing is logged when it already holds `new`.
pub fn set<W: PagesMut>(w: &mut W, field: AnchorField, new: u64) -> Result<(), AccessError> {
    let old = get(w, field)?;
    if old != new {
        w.apply(anchor_id(), field.slot(), AnchorOp::Set { old, new })?;
    }
    Ok(())
}

/// A page ID field (the Locator root or the object directory root): `None` while it is 0.
pub fn root<P: Pages>(p: &P, field: AnchorField) -> Result<Option<PageId>, AccessError> {
    let raw = get(p, field)?;
    if raw == 0 {
        return Ok(None);
    }
    PageId::from_raw(raw)
        .map(Some)
        .ok_or_else(|| AccessError::corrupt(anchor_id(), "a root field holds no page ID"))
}

/// Hands out the next object ID, in `w`'s transaction (decision 81): it rolls back with it.
pub fn new_object_id<W: PagesMut>(w: &mut W) -> Result<u64, AccessError> {
    let next = get(w, AnchorField::NextObjectId)?;
    // The field may reach 2^32 after the last ID, 2^32 − 1, is handed out; no later call hands that out.
    if next >= OBJECT_ID_LIMIT {
        return Err(AccessError::Exhausted {
            what: "object IDs",
            limit: OBJECT_ID_LIMIT,
        });
    }
    set(w, AnchorField::NextObjectId, next + 1)?;
    Ok(next)
}
