//! The page allocator over `ALLOC` pages (wiki: CrossDB-Storage-Format, "ALLOC pages"; DB 18 decisions 69 and 70).
//! Allocating sets a page's bit and freeing clears it, each a logged change in the caller's transaction, so they
//! commit and roll back with it. The allocator hands out the lowest free index of the class.

use crossdb_page::alloc::{AllocPage, alloc_page_for, bit_of, bits_per_page, is_alloc_place};
use crossdb_page::{PageId, PageType};
use crossdb_wal::AllocOp;

use crate::error::AccessError;
use crate::pages::PagesMut;

/// The highest bit a log record can name: its slot is a `u32` (wiki: "ALLOC operations").
const MAX_BIT: u64 = u32::MAX as u64;

/// Allocates the lowest free page of size class `class`, formatting the `ALLOC` page that covers it when that page
/// was never written.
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
                AllocPage::trusted(&bytes[..]).first_clear()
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
