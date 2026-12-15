//! The page allocator over `ALLOC` pages (wiki: CrossDB-Storage-Format, "ALLOC pages"; DB 18 decisions 69 and 70).
//! Allocating sets a page's bit and freeing clears it, each a logged change in the caller's transaction, so they
//! commit and roll back with it. The allocator hands out the lowest index of the class that is free both as the
//! transaction sees it and as last committed (DB 18 decision 78): a transaction never gets back a page it freed
//! itself, so the new owner can format the page whatever its old type. Undo never compensates a format record
//! (decision 9), so formatting a page this transaction had changed would lose what its earlier records' undo needs;
//! a page freed by a committed transaction holds nothing a live structure reads, and pinned readers keep its old
//! versions in the page cache.

use crossdb_page::alloc::{
    AllocPage, BITMAP_AT, alloc_page_for, bit_of, bits_per_page, is_alloc_place,
};
use crossdb_page::{PageId, PageType};
use crossdb_wal::AllocOp;

use crate::error::AccessError;
use crate::pages::PagesMut;

/// The highest bit a log record can name: its slot is a `u32` (wiki: "ALLOC operations").
const MAX_BIT: u64 = u32::MAX as u64;

/// Allocates the lowest page of size class `class` that is free as `w` sees it and as last committed, formatting the
/// `ALLOC` page that covers it when that page was never written. The caller formats the page it gets.
pub fn allocate<W: PagesMut>(w: &mut W, class: u8) -> Result<PageId, AccessError> {
    let bits = bits_per_page(class);
    let mut k = 0u64;
    loop {
        let Some(place) = k.checked_mul(bits).and_then(|i| PageId::new(class, i)) else {
            return Err(AccessError::NoFreePage { class });
        };
        let free = match w.page(place)? {
            None => {
                w.apply(place, 0, AllocOp::Format)?;
                Some(1)
            }
            Some(bytes) => {
                if bytes[8..10] != (PageType::Alloc as u16).to_le_bytes() {
                    return Err(AccessError::corrupt(
                        place,
                        "an ALLOC page's place holds another page type",
                    ));
                }
                let mine = AllocPage::trusted(&bytes[..]);
                match w.committed(place)? {
                    // Free in both: no bit set in either map.
                    Some(c) => first_clear_in_both(&mine, &AllocPage::trusted(&c[..])),
                    None => mine.first_clear(),
                }
            }
        };
        if let Some(bit) = free.filter(|&b| b <= MAX_BIT) {
            let id =
                PageId::new(class, place.index() + bit).ok_or(AccessError::NoFreePage { class })?;
            w.apply(place, bit as u32, AllocOp::Set)?;
            return Ok(id);
        }
        k += 1;
    }
}

/// The lowest bit clear in both maps.
fn first_clear_in_both(a: &AllocPage<&[u8]>, b: &AllocPage<&[u8]>) -> Option<u64> {
    let (a, b) = (&a.bytes()[BITMAP_AT..], &b.bytes()[BITMAP_AT..]);
    let (a, b) = (a.as_chunks::<8>().0, b.as_chunks::<8>().0);
    a.iter().zip(b).enumerate().find_map(|(w, (x, y))| {
        let used = u64::from_le_bytes(*x) | u64::from_le_bytes(*y);
        (used != u64::MAX).then(|| w as u64 * 64 + u64::from((!used).trailing_zeros()))
    })
}

/// Frees page `id`: clears its bit. Its bytes are left as they are; the page cache keeps the versions pinned
/// readers still need.
pub fn free<W: PagesMut>(w: &mut W, id: PageId) -> Result<(), AccessError> {
    if is_alloc_place(id) {
        return Err(AccessError::Invalid {
            what: format!("page {id} is an ALLOC page and cannot be freed"),
        });
    }
    let bit = bit_of(id);
    if bit > MAX_BIT {
        return Err(AccessError::Invalid {
            what: format!("page {id}'s bit {bit} cannot be named in a log record"),
        });
    }
    w.apply(alloc_page_for(id), bit as u32, AllocOp::Clear)?;
    Ok(())
}

/// Whether page `id` is allocated, as `w` sees the `ALLOC` pages.
pub fn is_allocated<P: crate::pages::Pages>(p: &P, id: PageId) -> Result<bool, AccessError> {
    Ok(match p.page(alloc_page_for(id))? {
        None => false,
        Some(bytes) => AllocPage::trusted(&bytes[..]).is_set(bit_of(id)),
    })
}
