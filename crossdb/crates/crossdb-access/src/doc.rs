//! Document chains (wiki: CrossDB-Storage-Format, "DOC pages"; DB 18 decisions 44, 188, 189, 192 and 193): a value
//! too large to store inline in its row is written once as a chain of `DOC` pages, read back by following the chain,
//! and freed when the row's value changes or the row is deleted.

use crossdb_page::doc::{DocFields, DocPage, capacity, class_allowed, encode_body};
use crossdb_page::{PageId, PageType};
use crossdb_wal::DocOp;

use crate::alloc::{allocate, free as free_page};
use crate::error::AccessError;
use crate::pages::{Pages, PagesMut};

/// Writes `bytes` (not empty) as a new chain of `DOC` pages of size class `class` (12 to 16), in `w`'s transaction.
/// Every page is newly allocated and formatted (decision 193). Returns the chain's first page.
pub fn write<W: PagesMut>(w: &mut W, class: u8, bytes: &[u8]) -> Result<PageId, AccessError> {
    if !class_allowed(class) {
        return Err(AccessError::Invalid {
            what: format!("a document chain cannot use size class {class}"),
        });
    }
    if bytes.is_empty() {
        return Err(AccessError::Invalid {
            what: "a document chain holds at least one byte".into(),
        });
    }
    let chunks: Vec<&[u8]> = bytes.chunks(capacity(class)).collect();
    if u32::try_from(chunks.len()).is_err() {
        return Err(AccessError::Invalid {
            what: "a document chain is longer than 2^32 pages".into(),
        });
    }
    let mut ids = Vec::with_capacity(chunks.len());
    for _ in &chunks {
        ids.push(allocate(w, class)?);
    }
    for (i, chunk) in chunks.iter().enumerate() {
        let fields = DocFields {
            next: ids.get(i + 1).copied(),
            first: ids[0],
            sequence: i as u32,
        };
        w.apply(
            ids[i],
            0,
            DocOp::Format {
                body: encode_body(&fields, chunk),
            },
        )?;
    }
    Ok(ids[0])
}

/// Visits the pages of the chain starting at `first`, which must hold exactly `len` bytes, checking each link: every
/// page is a `DOC` page of `first`'s class that names `first` as its chain's first page, the sequence counts up from
/// 0, every page but the last is full, and the last holds the rest.
fn walk<P: Pages>(
    p: &P,
    first: PageId,
    len: u64,
    mut visit: impl FnMut(PageId, &[u8]) -> Result<(), AccessError>,
) -> Result<(), AccessError> {
    let class = first.class();
    if !class_allowed(class) {
        return Err(AccessError::corrupt(
            first,
            "a document chain's first page is not in a node size class",
        ));
    }
    let cap = capacity(class) as u64;
    let pages = len.div_ceil(cap).max(1);
    let mut at = Some(first);
    let mut seen = 0u64;
    let mut sequence = 0u64;
    while let Some(id) = at {
        if sequence >= pages {
            return Err(AccessError::corrupt(
                id,
                "a document chain is longer than its value",
            ));
        }
        let bytes = p
            .page(id)?
            .ok_or_else(|| AccessError::corrupt(id, "a document chain's page does not exist"))?;
        if bytes[8..10] != (PageType::Doc as u16).to_le_bytes() {
            return Err(AccessError::corrupt(
                id,
                "a document chain's page is not a DOC page",
            ));
        }
        let page = DocPage::trusted(&bytes[..]);
        let f = page.fields();
        let chunk = page.chunk();
        let last = sequence + 1 == pages;
        let want = if last { len - seen } else { cap };
        if id.class() != class
            || f.first != first
            || u64::from(f.sequence) != sequence
            || chunk.len() as u64 != want
            || f.next.is_some() == last
        {
            return Err(AccessError::corrupt(
                id,
                "a document chain's page does not continue its chain",
            ));
        }
        visit(id, chunk)?;
        seen += chunk.len() as u64;
        sequence += 1;
        at = f.next;
    }
    if seen != len {
        return Err(AccessError::corrupt(
            first,
            "a document chain is shorter than its value",
        ));
    }
    Ok(())
}

/// Reads the `len` bytes of the chain starting at `first`.
pub fn read<P: Pages>(p: &P, first: PageId, len: u64) -> Result<Vec<u8>, AccessError> {
    let mut out = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    walk(p, first, len, |_, chunk| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

/// Frees every page of the chain starting at `first`, which holds `len` bytes, in `w`'s transaction. Returns the
/// number of pages freed.
pub fn free<W: PagesMut>(w: &mut W, first: PageId, len: u64) -> Result<u64, AccessError> {
    let mut ids = Vec::new();
    walk(w, first, len, |id, _| {
        ids.push(id);
        Ok(())
    })?;
    for &id in &ids {
        free_page(w, id)?;
    }
    Ok(ids.len() as u64)
}

/// The pages of the chain starting at `first` that holds `len` bytes, in order.
pub fn pages<P: Pages>(p: &P, first: PageId, len: u64) -> Result<Vec<PageId>, AccessError> {
    let mut ids = Vec::new();
    walk(p, first, len, |id, _| {
        ids.push(id);
        Ok(())
    })?;
    Ok(ids)
}
