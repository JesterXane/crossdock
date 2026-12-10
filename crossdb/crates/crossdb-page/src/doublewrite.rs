//! The doublewrite file, `doublewrite/1` (wiki: CrossDB-Storage-Format, "The doublewrite file").
//!
//! `crossdb.dwb` is a 4 KiB header (DB 10's file prefix with magic `CDBDWB01` and `crc32c/1`, file version 1, header
//! length 48, then the ring size as a `u64` and 8 reserved bytes, padded with zeros), followed by a ring of
//! batches. A batch starts at a multiple of 4096 within the ring:
//!
//! | Bytes | Field |
//! | -- | -- |
//! | 0..8 | checksum: `xxh3-64/1`, seed 0, of bytes `8..batch length` |
//! | 8..16 | sequence (`u64`, from 1) |
//! | 16..24 | batch length (`u64`, a multiple of 4096) |
//! | 24..28 | page count `c` (`u32`, at least 1) |
//! | 28..32 | reserved, zero |
//! | 32..32 + 8c | page IDs |
//! | .. | zero padding to a multiple of 4096 |
//! | .. | the `c` page images, one after another |

use std::collections::BTreeMap;
use std::io;

use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FilePrefix, FormatError, Problem};

use crate::error::PageError;
use crate::header::{PageId, fail, read_header, u32_at, u64_at, zero};

/// The doublewrite file's name, in the data directory's root.
pub const FILE_NAME: &str = "crossdb.dwb";
/// Its magic.
pub const MAGIC: &[u8; 8] = b"CDBDWB01";
/// The file version this binary writes and reads.
pub const VERSION: u16 = 1;
/// The header's checksum.
pub const HEADER_CHECKSUM: Checksum = Checksum::Crc32c;
/// Every batch's checksum.
pub const BATCH_CHECKSUM: Checksum = Checksum::Xxh3_64;
/// The header length in the file prefix.
pub const HEADER_LEN: u16 = 48;
/// Where the ring starts.
pub const RING_AT: u64 = 4096;
/// The ring's size when the file is created: 64 MiB.
pub const DEFAULT_RING: u64 = 64 << 20;
/// Batches start at, and their lengths are, multiples of this.
pub const BLOCK: u64 = 4096;
/// The fixed fields of a batch header.
pub const BATCH_FIXED: usize = 32;

/// The 4 KiB header of a doublewrite file whose ring is `ring` bytes.
pub fn encode_header(ring: u64) -> Vec<u8> {
    assert!(ring > 0 && ring.is_multiple_of(BLOCK), "ring size");
    let mut out = vec![0u8; RING_AT as usize];
    out[32..40].copy_from_slice(&ring.to_le_bytes());
    FilePrefix {
        magic: *MAGIC,
        version: VERSION,
        header_len: HEADER_LEN,
        write_epoch: CURRENT_EPOCH,
    }
    .write(&mut out[..usize::from(HEADER_LEN)], HEADER_CHECKSUM);
    out
}

/// Checks a doublewrite file's header (its first 4096 bytes) and returns the ring size.
pub fn decode_header(bytes: &[u8]) -> Result<u64, FormatError> {
    let prefix = FilePrefix::read(bytes, MAGIC, HEADER_CHECKSUM, 0)?;
    if prefix.version != VERSION {
        return Err(fail(
            0,
            16,
            "file version",
            Problem::UnknownVersion {
                version: prefix.version.into(),
                newest: VERSION.into(),
            },
        ));
    }
    if prefix.header_len != HEADER_LEN {
        return Err(fail(
            0,
            18,
            "header_len",
            Problem::LengthMismatch {
                stored: prefix.header_len.into(),
                computed: HEADER_LEN.into(),
            },
        ));
    }
    if bytes.len() < RING_AT as usize {
        return Err(fail(
            0,
            bytes.len(),
            "header",
            Problem::Truncated {
                needed: RING_AT,
                available: bytes.len() as u64,
            },
        ));
    }
    let ring = u64_at(bytes, 32);
    if ring == 0 || !ring.is_multiple_of(BLOCK) {
        return Err(fail(
            0,
            32,
            "ring size",
            Problem::NotAllowed { value: ring },
        ));
    }
    zero(bytes, 40, 48, 0, "reserved")?;
    zero(bytes, 48, RING_AT as usize, 0, "padding")?;
    Ok(ring)
}

/// Where the images of a batch of `count` pages start, relative to the batch.
pub fn images_at(count: usize) -> u64 {
    ((BATCH_FIXED + 8 * count) as u64).next_multiple_of(BLOCK)
}

/// The length of a batch holding `pages`.
pub fn batch_len(pages: &[&[u8]]) -> u64 {
    images_at(pages.len()) + pages.iter().map(|p| p.len() as u64).sum::<u64>()
}

/// Writes the batch of sequence `sequence` holding `pages` into `out`, which is exactly [`batch_len`] bytes.
/// `ids[i]` is the page ID of `pages[i]`; each page is a sealed page of that ID.
pub fn encode_batch(out: &mut [u8], sequence: u64, ids: &[PageId], pages: &[&[u8]]) {
    assert_eq!(ids.len(), pages.len());
    assert!(!pages.is_empty(), "a batch holds at least one page");
    assert_eq!(out.len() as u64, batch_len(pages), "batch length");
    let head = images_at(pages.len()) as usize;
    out[..head].fill(0);
    out[8..16].copy_from_slice(&sequence.to_le_bytes());
    let total = out.len() as u64;
    out[16..24].copy_from_slice(&total.to_le_bytes());
    out[24..28].copy_from_slice(&(pages.len() as u32).to_le_bytes());
    for (i, id) in ids.iter().enumerate() {
        let at = BATCH_FIXED + 8 * i;
        out[at..at + 8].copy_from_slice(&id.raw().to_le_bytes());
    }
    let mut at = head;
    for p in pages {
        out[at..at + p.len()].copy_from_slice(p);
        at += p.len();
    }
    BATCH_CHECKSUM.seal(out, 0);
}

/// A batch's fixed fields, read before its images are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchHead {
    pub sequence: u64,
    pub len: u64,
    pub count: u32,
}

/// Reads the fixed fields of a batch that starts `room` bytes before the ring's end, from its first 4096 bytes.
/// `None` when they cannot start a batch: the scan then moves on by 4096 bytes.
pub fn read_head(block: &[u8], room: u64) -> Option<BatchHead> {
    let sequence = u64_at(block, 8);
    let len = u64_at(block, 16);
    let count = u32_at(block, 24);
    let fits = sequence != 0
        && count != 0
        && u32_at(block, 28) == 0
        && len.is_multiple_of(BLOCK)
        && len <= room
        && len > images_at(count as usize);
    fits.then_some(BatchHead {
        sequence,
        len,
        count,
    })
}

/// A checked batch: its sequence and each page's ID with the range of its image in the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub sequence: u64,
    pub pages: Vec<(PageId, std::ops::Range<usize>)>,
}

/// Checks a whole batch that starts at byte `base` of the file: its checksum, its fixed fields, its page IDs, its
/// padding and its length against its pages' sizes. The images themselves are checked by the caller, one by one.
pub fn decode_batch(batch: &[u8], base: u64) -> Result<Batch, FormatError> {
    if batch.len() < BATCH_FIXED {
        return Err(fail(
            base,
            batch.len(),
            "batch",
            Problem::Truncated {
                needed: BATCH_FIXED as u64,
                available: batch.len() as u64,
            },
        ));
    }
    let len = u64_at(batch, 16);
    if len != batch.len() as u64 {
        return Err(fail(
            base,
            16,
            "batch length",
            Problem::LengthMismatch {
                stored: len,
                computed: batch.len() as u64,
            },
        ));
    }
    BATCH_CHECKSUM.verify(batch, 0, base)?;
    let sequence = u64_at(batch, 8);
    if sequence == 0 {
        return Err(fail(
            base,
            8,
            "sequence",
            Problem::TooSmall {
                value: 0,
                minimum: 1,
            },
        ));
    }
    let count = u32_at(batch, 24) as usize;
    if count == 0 {
        return Err(fail(
            base,
            24,
            "page count",
            Problem::TooSmall {
                value: 0,
                minimum: 1,
            },
        ));
    }
    zero(batch, 28, 32, base, "reserved")?;
    let head = images_at(count) as usize;
    if head > batch.len() {
        return Err(fail(
            base,
            24,
            "page count",
            Problem::NotAllowed {
                value: count as u64,
            },
        ));
    }
    let mut pages = Vec::with_capacity(count);
    let mut at = head;
    for i in 0..count {
        let id_at = BATCH_FIXED + 8 * i;
        let raw = u64_at(batch, id_at);
        let Some(id) = PageId::from_raw(raw) else {
            return Err(fail(
                base,
                id_at,
                "page ID",
                Problem::NotAllowed { value: raw },
            ));
        };
        let end = at.checked_add(id.size()).filter(|&e| e <= batch.len());
        let Some(end) = end else {
            return Err(fail(
                base,
                16,
                "batch length",
                Problem::LengthMismatch {
                    stored: len,
                    computed: (at + id.size()) as u64,
                },
            ));
        };
        pages.push((id, at..end));
        at = end;
    }
    if at != batch.len() {
        return Err(fail(
            base,
            16,
            "batch length",
            Problem::LengthMismatch {
                stored: len,
                computed: at as u64,
            },
        ));
    }
    zero(batch, BATCH_FIXED + 8 * count, head, base, "padding")?;
    Ok(Batch { sequence, pages })
}

/// A page image found in the ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// The sequence of the batch holding it.
    pub sequence: u64,
    pub bytes: Vec<u8>,
}

/// What a scan of the ring found.
#[derive(Debug, Default)]
pub struct Scan {
    /// For each page ID, the image from the accepted batch with the highest sequence (step 2 of the wiki's
    /// recovery).
    pub images: BTreeMap<PageId, Image>,
    /// The accepted batches: (sequence, ring offset, length), in ring order.
    pub batches: Vec<(u64, u64, u64)>,
}

impl Scan {
    /// The highest sequence accepted, and where the batch after it starts (relative to the ring).
    pub fn tail(&self) -> Option<(u64, u64)> {
        self.batches
            .iter()
            .max_by_key(|b| b.0)
            .map(|&(seq, at, len)| (seq, at + len))
    }
}

/// Scans a ring of `ring` bytes, read through `read(at, buf)` where `at` is relative to the ring's start, in steps of
/// 4096 bytes. A batch is accepted when its fixed fields fit and the whole batch decodes; the scan then continues
/// after it. Images that fail their own page checks are ignored.
pub fn scan(
    ring: u64,
    read: &mut dyn FnMut(u64, &mut [u8]) -> io::Result<()>,
) -> Result<Scan, PageError> {
    let mut found = Scan::default();
    let mut best: BTreeMap<PageId, Image> = BTreeMap::new();
    let mut block = vec![0u8; BLOCK as usize];
    let mut at = 0u64;
    while at < ring {
        read(at, &mut block)?;
        let Some(head) = read_head(&block, ring - at) else {
            at += BLOCK;
            continue;
        };
        let mut batch = vec![0u8; head.len as usize];
        read(at, &mut batch)?;
        let Ok(decoded) = decode_batch(&batch, RING_AT + at) else {
            at += BLOCK;
            continue;
        };
        for (id, range) in decoded.pages {
            let image = &batch[range];
            if read_header(image, id, 0).is_err() {
                continue;
            }
            let newer = best
                .get(&id)
                .is_none_or(|old| old.sequence < decoded.sequence);
            if newer {
                best.insert(
                    id,
                    Image {
                        sequence: decoded.sequence,
                        bytes: image.to_vec(),
                    },
                );
            }
        }
        found.batches.push((decoded.sequence, at, head.len));
        at += head.len;
    }
    found.images = best;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::row::RowPage;

    fn page(class: u8, index: u64, fill: u8) -> (PageId, Vec<u8>) {
        let id = PageId::new(class, index).unwrap();
        let mut p = RowPage::init(vec![0u8; id.size()], id, u64::from(fill));
        p.insert(&[fill; 10], 0).unwrap();
        p.seal();
        (id, p.into_inner())
    }

    fn batch(seq: u64, pages: &[(PageId, Vec<u8>)]) -> Vec<u8> {
        let ids: Vec<PageId> = pages.iter().map(|p| p.0).collect();
        let imgs: Vec<&[u8]> = pages.iter().map(|p| &p.1[..]).collect();
        let mut out = vec![0u8; batch_len(&imgs) as usize];
        encode_batch(&mut out, seq, &ids, &imgs);
        out
    }

    #[test]
    fn headers_round_trip() {
        let h = encode_header(DEFAULT_RING);
        assert_eq!(decode_header(&h), Ok(DEFAULT_RING));
        let mut b = h.clone();
        b[32] = 1;
        HEADER_CHECKSUM.seal(&mut b[..48], 8);
        assert_eq!(decode_header(&b).unwrap_err().field, "ring size");
        let mut b = h.clone();
        b[4000] = 1;
        assert_eq!(decode_header(&b).unwrap_err().field, "padding");
    }

    #[test]
    fn batches_round_trip_and_every_byte_is_covered() {
        let pages = vec![page(12, 1, 1), page(13, 0, 2)];
        let b = batch(5, &pages);
        assert_eq!(b.len() as u64, 4096 + 4096 + 8192);
        let d = decode_batch(&b, 0).unwrap();
        assert_eq!(d.sequence, 5);
        assert_eq!(d.pages.len(), 2);
        assert_eq!(&b[d.pages[1].1.clone()], &pages[1].1[..]);
        for at in [0, 8, 20, 30, 40, 4000, 5000, 16383] {
            let mut x = b.clone();
            x[at] ^= 1;
            assert!(decode_batch(&x, 0).is_err(), "byte {at}");
        }
    }

    fn ring_of(blocks: &[(u64, Vec<u8>)], ring: u64) -> Vec<u8> {
        let mut r = vec![0u8; ring as usize];
        for (at, b) in blocks {
            r[*at as usize..*at as usize + b.len()].copy_from_slice(b);
        }
        r
    }

    #[test]
    fn a_scan_keeps_the_newest_image_of_each_page() {
        let a = page(12, 1, 1);
        let a2 = page(12, 1, 9);
        let c = page(12, 2, 3);
        let b1 = batch(1, &[a.clone(), c.clone()]);
        let b2 = batch(2, std::slice::from_ref(&a2));
        // Batch 2 wrapped to the ring's start; batch 1 sits after it.
        let ring = ring_of(&[(0, b2.clone()), (8192, b1.clone())], 32768);
        let s = scan(32768, &mut |at, buf: &mut [u8]| {
            buf.copy_from_slice(&ring[at as usize..at as usize + buf.len()]);
            Ok(())
        })
        .unwrap();
        assert_eq!(s.batches, vec![(2, 0, 8192), (1, 8192, 12288)]);
        assert_eq!(s.images[&a.0].bytes, a2.1);
        assert_eq!(s.images[&c.0].bytes, c.1);
        assert_eq!(s.tail(), Some((2, 8192)));
    }

    #[test]
    fn a_torn_batch_and_bad_images_are_ignored() {
        let a = page(12, 1, 1);
        let mut bad = page(12, 2, 2);
        bad.1[100] ^= 1; // fails its page checksum
        let b1 = batch(1, &[a.clone(), bad.clone()]);
        let mut b2 = batch(2, &[page(12, 1, 7)]);
        b2[5000] ^= 1; // torn: fails the batch checksum
        let ring = ring_of(&[(0, b1), (12288, b2)], 32768);
        let s = scan(32768, &mut |at, buf: &mut [u8]| {
            buf.copy_from_slice(&ring[at as usize..at as usize + buf.len()]);
            Ok(())
        })
        .unwrap();
        assert_eq!(s.batches.len(), 1);
        assert_eq!(s.images.len(), 1);
        assert_eq!(s.images[&a.0].bytes, a.1);
    }
}
