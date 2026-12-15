//! The Locator (wiki: CrossDB-Storage-Format, "LOCATOR pages"; DB 18 decisions 31 to 34 and 75): each record's UID to
//! its coordinate, through a root, level-1 pages and array pages, all 64 KiB. Pages are allocated when a UID first
//! needs them and freed when they empty, each change logged in the caller's transaction.

use crossdb_page::anchor::AnchorField;
use crossdb_page::locator::{
    HOLE, LOCATOR_CLASS, LocatorPage, ROOT_LEVEL, UID_LIMIT, empty_entry, first_for, slot_for,
};
use crossdb_page::{PageId, PageType};
use crossdb_wal::LocatorOp;

use crate::alloc::{allocate, free};
use crate::anchor;
use crate::error::AccessError;
use crate::pages::{Pages, PagesMut};

/// The Locator of a database, reached through the anchor's field 1.
pub struct Locator;

/// A checked `LOCATOR` page's level, live count and one entry.
fn read<P: Pages>(p: &P, id: PageId, slot: usize) -> Result<(u8, u32, u64), AccessError> {
    let bytes = p
        .page(id)?
        .ok_or_else(|| AccessError::corrupt(id, "a Locator page the Locator names is missing"))?;
    if bytes[8..10] != (PageType::Locator as u16).to_le_bytes() {
        return Err(AccessError::corrupt(
            id,
            "a Locator entry names a page that is not a LOCATOR page",
        ));
    }
    let page = LocatorPage::trusted(&bytes[..]);
    Ok((page.level(), page.live(), page.entry(slot)))
}

fn check_uid(uid: u64) -> Result<(), AccessError> {
    if uid == 0 {
        return Err(AccessError::Invalid {
            what: "UID 0 is never handed out".into(),
        });
    }
    if uid >= UID_LIMIT {
        return Err(AccessError::Exhausted {
            what: "record UIDs",
            limit: UID_LIMIT,
        });
    }
    Ok(())
}

/// A child page ID read from a directory entry.
fn child(at: PageId, raw: u64) -> Result<PageId, AccessError> {
    PageId::from_raw(raw)
        .filter(|c| c.class() == LOCATOR_CLASS)
        .ok_or_else(|| {
            AccessError::corrupt(at, "a Locator directory entry holds no 64 KiB page ID")
        })
}

impl Locator {
    /// The coordinate of UID `uid`; `None` when it has no live record.
    pub fn get<P: Pages>(p: &P, uid: u64) -> Result<Option<u64>, AccessError> {
        check_uid(uid)?;
        let Some(mut page) = anchor::root(p, AnchorField::LocatorRoot)? else {
            return Ok(None);
        };
        for level in (0..=ROOT_LEVEL).rev() {
            let (stored, _, entry) = read(p, page, slot_for(uid, level))?;
            if stored != level {
                return Err(AccessError::corrupt(
                    page,
                    "a Locator page is at the wrong level",
                ));
            }
            if entry == empty_entry(level) {
                return Ok(None);
            }
            if level == 0 {
                return Ok(Some(entry));
            }
            page = child(page, entry)?;
        }
        unreachable!("level 0 returns")
    }

    /// Sets UID `uid`'s coordinate to `coordinate` (not `u64::MAX`), allocating the root, level-1 page and array page
    /// it needs. Returns the old coordinate, if any: a record that moves changes only its entry.
    pub fn set<W: PagesMut>(
        w: &mut W,
        uid: u64,
        coordinate: u64,
    ) -> Result<Option<u64>, AccessError> {
        check_uid(uid)?;
        if coordinate == HOLE {
            return Err(AccessError::Invalid {
                what: "a coordinate cannot be 0xFFFF_FFFF_FFFF_FFFF, the Locator's hole".into(),
            });
        }
        let mut page = match anchor::root(w, AnchorField::LocatorRoot)? {
            Some(root) => root,
            None => {
                let root = new_page(w, ROOT_LEVEL, 0)?;
                anchor::set(w, AnchorField::LocatorRoot, root.raw())?;
                root
            }
        };
        for level in (1..=ROOT_LEVEL).rev() {
            let slot = slot_for(uid, level);
            let (_, _, entry) = read(w, page, slot)?;
            page = if entry == 0 {
                let next = new_page(w, level - 1, first_for(uid, level - 1))?;
                w.apply(
                    page,
                    slot as u32,
                    LocatorOp::Set {
                        old: 0,
                        new: next.raw(),
                    },
                )?;
                next
            } else {
                child(page, entry)?
            };
        }
        let slot = slot_for(uid, 0);
        let (_, _, old) = read(w, page, slot)?;
        if old != coordinate {
            w.apply(
                page,
                slot as u32,
                LocatorOp::Set {
                    old,
                    new: coordinate,
                },
            )?;
        }
        Ok((old != HOLE).then_some(old))
    }

    /// Makes UID `uid` a hole and returns its old coordinate; `None` (and no change) when it had none. An array page
    /// left empty is freed and its entry cleared, and so is a level-1 page left with no children; the root stays.
    pub fn clear<W: PagesMut>(w: &mut W, uid: u64) -> Result<Option<u64>, AccessError> {
        check_uid(uid)?;
        let Some(root) = anchor::root(w, AnchorField::LocatorRoot)? else {
            return Ok(None);
        };
        // The path: (page, slot) from the root down to the array page.
        let mut path = Vec::with_capacity(3);
        let mut page = root;
        for level in (0..=ROOT_LEVEL).rev() {
            let slot = slot_for(uid, level);
            let (_, _, entry) = read(w, page, slot)?;
            if entry == empty_entry(level) {
                return Ok(None);
            }
            path.push((page, slot, entry));
            if level > 0 {
                page = child(page, entry)?;
            }
        }
        let old = path[2].2;
        // Clear from the bottom up while pages empty; the root is never freed.
        for (depth, &(page, slot, entry)) in path.iter().enumerate().rev() {
            w.apply(page, slot as u32, LocatorOp::Clear { old: entry })?;
            let (_, live, _) = read(w, page, slot)?;
            if live > 0 || depth == 0 {
                break;
            }
            free(w, page)?;
        }
        Ok(Some(old))
    }
}

/// Allocates a 64 KiB page and formats it as an empty `LOCATOR` page of `level` covering UIDs from `first`.
fn new_page<W: PagesMut>(w: &mut W, level: u8, first: u64) -> Result<PageId, AccessError> {
    let id = allocate(w, LOCATOR_CLASS)?;
    w.apply(id, 0, LocatorOp::Format { level, first })?;
    Ok(id)
}
