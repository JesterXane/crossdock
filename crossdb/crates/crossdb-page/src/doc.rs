//! The `DOC` page, `page-doc/1` (wiki: CrossDB-Storage-Format, "DOC pages"; DB 18 decisions 44, 189 and 192).
//!
//! A document or `JSON` value too large to store inline is stored as a chain of `DOC` pages in its table's node size
//! class. Each page holds the next chunk of the value's stored bytes. The body is the next page (`u64`), the chain's
//! first page (`u64`), the page's sequence in the chain (`u32`) and its chunk length (`u32`), then the chunk from
//! byte 96 and zeros to the end of the page.

use crossdb_prims::format::{FormatError, Problem};

use crate::error::PageError;
use crate::header::{
    HEADER_LEN, PageHeader, PageId, PageType, fail, read_header, seal, set_lsn, u32_at, u64_at,
    write_header, zero,
};

/// Where the next page's ID is.
pub const NEXT_AT: usize = HEADER_LEN;
/// Where the first page's ID is.
pub const FIRST_AT: usize = 80;
/// Where the sequence is.
pub const SEQUENCE_AT: usize = 88;
/// Where the chunk length is.
pub const CHUNK_LEN_AT: usize = 92;
/// Where the chunk starts.
pub const CHUNK_AT: usize = 96;
/// The fields a format record carries before its chunk: next, first, sequence and chunk length.
pub const FIELDS_LEN: usize = CHUNK_AT - HEADER_LEN;

/// The size classes a `DOC` page may have: its table's node classes (decision 189).
pub fn class_allowed(class: u8) -> bool {
    (12..=16).contains(&class)
}

/// How many bytes one page of size class `class` holds.
pub fn capacity(class: u8) -> usize {
    (1usize << class) - CHUNK_AT
}

/// A `DOC` page's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocFields {
    /// The next page in the chain; `None` on the last page.
    pub next: Option<PageId>,
    /// The chain's first page.
    pub first: PageId,
    /// The page's position in the chain, from 0.
    pub sequence: u32,
}

/// A `DOC` page body as a WAL record carries it: bytes `72..96 + chunk length`.
pub fn encode_body(fields: &DocFields, chunk: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(FIELDS_LEN + chunk.len());
    b.extend_from_slice(&fields.next.map_or(0, PageId::raw).to_le_bytes());
    b.extend_from_slice(&fields.first.raw().to_le_bytes());
    b.extend_from_slice(&fields.sequence.to_le_bytes());
    b.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
    b.extend_from_slice(chunk);
    b
}

/// The `DOC` page over its bytes.
#[derive(Debug, Clone)]
pub struct DocPage<B> {
    buf: B,
}

impl<B: AsRef<[u8]>> DocPage<B> {
    /// Checks every rule of `page-doc/1` for page `expected`, read from byte `base` of its file.
    pub fn open(buf: B, expected: PageId, base: u64) -> Result<DocPage<B>, PageError> {
        let header = read_header(buf.as_ref(), expected, base)?;
        if header.page_type != PageType::Doc {
            return Err(PageError::format(
                Some(expected),
                fail(
                    base,
                    8,
                    "page type",
                    Problem::NotAllowed {
                        value: header.page_type as u64,
                    },
                ),
            ));
        }
        check_body(&buf.as_ref()[..expected.size()], expected, base)
            .map_err(|e| PageError::format(Some(expected), e))?;
        Ok(DocPage { buf })
    }

    /// Wraps bytes already known to be a valid `DOC` page.
    pub fn trusted(buf: B) -> DocPage<B> {
        DocPage { buf }
    }

    pub fn bytes(&self) -> &[u8] {
        self.buf.as_ref()
    }

    pub fn into_inner(self) -> B {
        self.buf
    }

    pub fn id(&self) -> PageId {
        PageId::from_raw(u64_at(self.bytes(), 24)).expect("a checked page")
    }

    pub fn header(&self) -> PageHeader {
        PageHeader {
            page_type: PageType::Doc,
            lsn: u64_at(self.bytes(), 16),
            id: self.id(),
        }
    }

    pub fn fields(&self) -> DocFields {
        let b = self.bytes();
        DocFields {
            next: Some(u64_at(b, NEXT_AT))
                .filter(|&raw| raw != 0)
                .and_then(PageId::from_raw),
            first: PageId::from_raw(u64_at(b, FIRST_AT)).expect("a checked page"),
            sequence: u32_at(b, SEQUENCE_AT),
        }
    }

    /// The chunk this page holds.
    pub fn chunk(&self) -> &[u8] {
        let n = u32_at(self.bytes(), CHUNK_LEN_AT) as usize;
        &self.bytes()[CHUNK_AT..CHUNK_AT + n]
    }

    /// Bytes `72..96 + chunk length`: what a format or rewrite record carries.
    pub fn body(&self) -> &[u8] {
        let n = u32_at(self.bytes(), CHUNK_LEN_AT) as usize;
        &self.bytes()[HEADER_LEN..CHUNK_AT + n]
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> DocPage<B> {
    /// Makes `buf` page `id` with page LSN `lsn` and body `body` ([`encode_body`]), which [`check_record_body`] has
    /// accepted for `id`. The checksum is left for [`DocPage::seal`].
    pub fn init(mut buf: B, id: PageId, lsn: u64, body: &[u8]) -> DocPage<B> {
        let b = buf.as_mut();
        assert_eq!(b.len(), id.size(), "page length");
        b.fill(0);
        write_header(b, PageType::Doc, id, lsn);
        b[HEADER_LEN..HEADER_LEN + body.len()].copy_from_slice(body);
        DocPage { buf }
    }

    /// Replaces the body, which must be `old` ([`DocPage::body`]), with `new`.
    pub fn rewrite(&mut self, old: &[u8], new: &[u8]) -> Result<(), String> {
        if self.body() != old {
            return Err("the DOC page does not hold the record's old body".into());
        }
        let b = self.buf.as_mut();
        b[HEADER_LEN..].fill(0);
        b[HEADER_LEN..HEADER_LEN + new.len()].copy_from_slice(new);
        Ok(())
    }

    pub fn set_lsn(&mut self, lsn: u64) {
        set_lsn(self.buf.as_mut(), lsn);
    }

    /// Writes the page's checksum.
    pub fn seal(&mut self) {
        seal(self.buf.as_mut());
    }
}

/// Checks a body a WAL record carries for page `id`: its fields and its chunk length (`base` is the body's offset,
/// for errors). Returns the problem's offset within the body and its field.
pub fn check_record_body(body: &[u8], id: PageId) -> Result<(), (usize, &'static str)> {
    if body.len() < FIELDS_LEN {
        return Err((0, "DOC body"));
    }
    let mut page = vec![0u8; HEADER_LEN];
    page.extend_from_slice(body);
    check_fields(&page, id).map_err(|(at, f)| (at.saturating_sub(HEADER_LEN), f))?;
    let n = u32_at(&page, CHUNK_LEN_AT) as usize;
    if body.len() != FIELDS_LEN + n {
        return Err((CHUNK_LEN_AT - HEADER_LEN, "chunk length"));
    }
    Ok(())
}

/// Checks the fields at bytes 72..96 of `page` for page `id`; returns the problem's offset and field.
fn check_fields(page: &[u8], id: PageId) -> Result<(), (usize, &'static str)> {
    let class = id.class();
    if !class_allowed(class) {
        return Err((24, "page ID"));
    }
    let same_class = |raw: u64| PageId::from_raw(raw).is_some_and(|p| p.class() == class);
    let next = u64_at(page, NEXT_AT);
    if next != 0 && !same_class(next) {
        return Err((NEXT_AT, "next page"));
    }
    let first = u64_at(page, FIRST_AT);
    let sequence = u32_at(page, SEQUENCE_AT);
    if !same_class(first) || (sequence == 0 && first != id.raw()) {
        return Err((FIRST_AT, "first page"));
    }
    let n = u32_at(page, CHUNK_LEN_AT) as usize;
    if n == 0 || n > capacity(class) {
        return Err((CHUNK_LEN_AT, "chunk length"));
    }
    Ok(())
}

/// Checks the `DOC` body of a page whose common header has passed. `page` is exactly the page.
fn check_body(page: &[u8], id: PageId, base: u64) -> Result<(), FormatError> {
    check_fields(page, id).map_err(|(at, field)| {
        fail(
            base,
            at,
            field,
            Problem::NotAllowed {
                value: u64_at(page, at - at % 8),
            },
        )
    })?;
    let n = u32_at(page, CHUNK_LEN_AT) as usize;
    zero(page, CHUNK_AT + n, page.len(), base, "after the chunk")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(i: u64) -> PageId {
        PageId::new(12, i).unwrap()
    }

    fn page(at: PageId, fields: DocFields, chunk: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; at.size()];
        let mut p = DocPage::init(&mut buf, at, 9, &encode_body(&fields, chunk));
        p.seal();
        buf
    }

    fn reject(buf: &[u8], at: PageId) -> (u64, &'static str) {
        match DocPage::open(buf, at, 0) {
            Err(PageError::Format { error, .. }) => (error.offset, error.field),
            r => panic!("{r:?}"),
        }
    }

    #[test]
    fn a_chain_page_round_trips_its_fields_and_chunk() {
        let f = DocFields {
            next: Some(id(8)),
            first: id(7),
            sequence: 0,
        };
        let buf = page(id(7), f, b"hello");
        let p = DocPage::open(&buf[..], id(7), 0).unwrap();
        assert_eq!(p.fields(), f);
        assert_eq!(p.chunk(), b"hello");
        assert_eq!(p.body(), &encode_body(&f, b"hello")[..]);
        assert_eq!(capacity(12), 4000);
        // The last page of the chain.
        let last = DocFields {
            next: None,
            first: id(7),
            sequence: 1,
        };
        let buf = page(id(8), last, &[1; 4000]);
        assert_eq!(DocPage::open(&buf[..], id(8), 0).unwrap().fields(), last);
    }

    #[test]
    fn rewrite_checks_the_old_body() {
        let f = DocFields {
            next: None,
            first: id(3),
            sequence: 0,
        };
        let mut buf = page(id(3), f, b"old");
        let mut p = DocPage::trusted(&mut buf[..]);
        assert!(
            p.rewrite(&encode_body(&f, b"other"), &encode_body(&f, b"x"))
                .is_err()
        );
        p.rewrite(&encode_body(&f, b"old"), &encode_body(&f, b"new!"))
            .unwrap();
        p.seal();
        assert_eq!(DocPage::open(&buf[..], id(3), 0).unwrap().chunk(), b"new!");
    }

    #[test]
    fn every_rule_is_checked_with_its_offset_and_field() {
        let f = DocFields {
            next: Some(id(5)),
            first: id(4),
            sequence: 0,
        };
        let good = page(id(4), f, b"abc");
        let edit = |at: usize, v: &[u8]| {
            let mut b = good.clone();
            b[at..at + v.len()].copy_from_slice(v);
            seal(&mut b);
            b
        };
        let me = id(4);
        // A next page of another class.
        let other = PageId::new(14, 1).unwrap().raw();
        assert_eq!(
            reject(&edit(72, &other.to_le_bytes()), me),
            (72, "next page")
        );
        // The first page of the chain is the page itself at sequence 0.
        assert_eq!(
            reject(&edit(80, &id(9).raw().to_le_bytes()), me),
            (80, "first page")
        );
        assert_eq!(
            reject(&edit(92, &0u32.to_le_bytes()), me),
            (92, "chunk length")
        );
        assert_eq!(
            reject(&edit(92, &4001u32.to_le_bytes()), me),
            (92, "chunk length")
        );
        assert_eq!(reject(&edit(99, &[1]), me), (99, "after the chunk"));
        assert!(check_record_body(&encode_body(&f, b"abc"), me).is_ok());
        let mut long = encode_body(&f, b"abc");
        long.push(0);
        assert!(check_record_body(&long, me).is_err());
        // A DOC page of a class larger than 64 KiB.
        let big = PageId::new(17, 1).unwrap();
        assert!(check_record_body(&encode_body(&f, b"abc"), big).is_err());
    }
}
