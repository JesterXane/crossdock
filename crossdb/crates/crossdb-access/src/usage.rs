//! Space accounting for the memory cap (DB 18 decisions 15 and 181 to 183): the bytes of every allocated page, read
//! from the `ALLOC` pages' allocated counts, and the bytes of the Locator's pages, found by walking it from the anchor.

use crossdb_page::alloc::{AllocPage, bits_per_page};
use crossdb_page::locator::{K, LOCATOR_CLASS, LocatorPage};
use crossdb_page::{PageId, PageType};

use crossdb_page::anchor::AnchorField;

use crate::anchor;
use crate::error::AccessError;
use crate::pages::Pages;

/// Allocated pages, as the `ALLOC` pages count them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Allocated {
    /// Bytes of every allocated page, `ALLOC` pages included.
    pub bytes: u64,
    /// Bytes of the `ALLOC` pages themselves.
    pub alloc_bytes: u64,
}

/// The size classes pages are allocated from: B+tree nodes are 4 KiB to 64 KiB (DB 18 decision 20), the Locator's
/// pages 64 KiB and the anchor 4 KiB. Larger classes are not read: a page of class 28 is 256 MiB, which the buffer
/// pool would have to hold to find it absent.
pub const ALLOCATING_CLASSES: std::ops::RangeInclusive<u8> = 12..=16;

/// The allocated pages of every class in [`ALLOCATING_CLASSES`]. A class's `ALLOC` pages are read in order until the first one never
/// written: the allocator hands out the lowest free index, so none lies beyond it.
pub fn allocated<P: Pages>(p: &P) -> Result<Allocated, AccessError> {
    let mut out = Allocated::default();
    for class in ALLOCATING_CLASSES {
        let size = 1u64 << class;
        let bits = bits_per_page(class);
        let mut k = 0u64;
        while let Some(place) = k.checked_mul(bits).and_then(|i| PageId::new(class, i)) {
            let Some(bytes) = p.page(place)? else {
                break;
            };
            if bytes[8..10] != (PageType::Alloc as u16).to_le_bytes() {
                return Err(AccessError::corrupt(
                    place,
                    "an ALLOC page's place holds another page type",
                ));
            }
            let n = u64::from(AllocPage::trusted(&bytes[..]).allocated());
            out.bytes = out.bytes.saturating_add(n.saturating_mul(size));
            out.alloc_bytes = out.alloc_bytes.saturating_add(size);
            k += 1;
        }
    }
    Ok(out)
}

/// Bytes of the Locator's pages: its root, level-1 and array pages.
pub fn locator_bytes<P: Pages>(p: &P) -> Result<u64, AccessError> {
    let Some(root) = anchor::root(p, AnchorField::LocatorRoot)? else {
        return Ok(0);
    };
    let mut pages = 0u64;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let bytes = p.page(id)?.ok_or_else(|| {
            AccessError::corrupt(id, "a Locator page the Locator names is missing")
        })?;
        if bytes[8..10] != (PageType::Locator as u16).to_le_bytes() {
            return Err(AccessError::corrupt(
                id,
                "a Locator entry names a page that is not a LOCATOR page",
            ));
        }
        pages += 1;
        let page = LocatorPage::trusted(&bytes[..]);
        if page.level() == 0 {
            continue;
        }
        for slot in 0..K as usize {
            let raw = page.entry(slot);
            if raw == 0 {
                continue;
            }
            let child = PageId::from_raw(raw)
                .filter(|c| c.class() == LOCATOR_CLASS)
                .ok_or_else(|| {
                    AccessError::corrupt(id, "a Locator directory entry holds no 64 KiB page ID")
                })?;
            stack.push(child);
        }
    }
    Ok(pages << LOCATOR_CLASS)
}
