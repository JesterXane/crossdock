//! `version-record/1` (DB 28 decision 17; wiki: CrossDB-Storage-Format, "Version records (DB 28)"): one row
//! version, the tuple a slot held just before commit `seq` replaced it.
//!
//! The record lives in memory in DB 28. DB 32 persists exactly these bytes (DB 28 decision 3), so the layout is fixed
//! now. All integers are little-endian.
//!
//! | Bytes | Field |
//! | -- | -- |
//! | 0..8 | `seq` (`u64`): the commit sequence number of the commit that replaced this version |
//! | 8..16 | `page` (`u64`): the page ID, as stored in a page header |
//! | 16..20 | `slot` (`u32`) |
//! | 20 | `kind` (`u8`): 1 = before-image (the slot held `tuple`), 2 = absent (the slot held no live tuple) |
//! | 21..25 | `len` (`u32`): the tuple's length; 0 for kind 2 |
//! | 25..25 + len | `tuple`: the whole tuple, header included, its has-older-versions flag clear (`page-row/1`) |
//! | 25 + len..29 + len | CRC-32C (`u32`) of bytes `0..25 + len` |
//!
//! The chain link to the next older version is not part of the record: it is in memory only (DB 28 decision 17).

use crossdb_page::PageId;
use crossdb_page::row::{HAS_OLDER_VERSIONS, check_tuple};
use crossdb_prims::crc32c::crc32c;
use crossdb_prims::format::{FormatError, Problem};

/// The bytes of a record before its tuple.
pub const HEADER_LEN: usize = 25;
/// The bytes of a record without its tuple: the header and the CRC-32C.
pub const FIXED_LEN: usize = HEADER_LEN + 4;
/// `kind` of a before-image.
pub const KIND_BEFORE_IMAGE: u8 = 1;
/// `kind` of a slot that held no live tuple.
pub const KIND_ABSENT: u8 = 2;

/// One row version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionRecord {
    /// The commit that replaced this version.
    pub seq: u64,
    pub page: PageId,
    pub slot: u32,
    /// The tuple the slot held (header included, flag clear), or `None` when it held no live tuple.
    pub before: Option<Vec<u8>>,
}

/// The encoded length of a record holding `before`.
pub fn encoded_len(before: Option<&[u8]>) -> usize {
    FIXED_LEN + before.map_or(0, <[u8]>::len)
}

impl VersionRecord {
    /// The record's `version-record/1` bytes.
    pub fn encode(&self) -> Vec<u8> {
        let tuple = self.before.as_deref().unwrap_or(&[]);
        let mut b = Vec::with_capacity(encoded_len(self.before.as_deref()));
        b.extend_from_slice(&self.seq.to_le_bytes());
        b.extend_from_slice(&self.page.raw().to_le_bytes());
        b.extend_from_slice(&self.slot.to_le_bytes());
        b.push(if self.before.is_some() {
            KIND_BEFORE_IMAGE
        } else {
            KIND_ABSENT
        });
        b.extend_from_slice(&(tuple.len() as u32).to_le_bytes());
        b.extend_from_slice(tuple);
        let crc = crc32c(&b);
        b.extend_from_slice(&crc.to_le_bytes());
        b
    }

    /// Decodes one record that fills `bytes` exactly; `base` is the offset of its first byte in the caller's input,
    /// for the error. Rejects a short or long input, an unknown kind, an absent record with a tuple, a tuple that is
    /// not a valid `page-row/1` tuple or has its has-older-versions flag set, a page ID with no size class, and a
    /// checksum that does not match.
    pub fn decode(bytes: &[u8], base: u64) -> Result<VersionRecord, FormatError> {
        let fail = |at: usize, field: &'static str, problem: Problem| FormatError {
            offset: base + at as u64,
            field,
            problem,
        };
        if bytes.len() < FIXED_LEN {
            return Err(fail(
                0,
                "version record",
                Problem::Truncated {
                    needed: FIXED_LEN as u64,
                    available: bytes.len() as u64,
                },
            ));
        }
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"));
        let len = u32_at(21) as usize;
        let total = FIXED_LEN as u64 + len as u64;
        if bytes.len() as u64 != total {
            return Err(fail(
                21,
                "len",
                Problem::LengthMismatch {
                    stored: total,
                    computed: bytes.len() as u64,
                },
            ));
        }
        let end = HEADER_LEN + len;
        let stored = u32_at(end);
        let computed = crc32c(&bytes[..end]);
        if stored != computed {
            return Err(fail(
                end,
                "crc32c",
                Problem::ChecksumMismatch {
                    stored: stored.into(),
                    computed: computed.into(),
                },
            ));
        }
        let page = PageId::from_raw(u64_at(8))
            .ok_or_else(|| fail(8, "page", Problem::NotAllowed { value: u64_at(8) }))?;
        let tuple = &bytes[HEADER_LEN..end];
        let before = match bytes[20] {
            KIND_BEFORE_IMAGE => {
                check_tuple(tuple, base + HEADER_LEN as u64)?;
                let flags = u16::from_le_bytes([tuple[0], tuple[1]]);
                if flags & HAS_OLDER_VERSIONS != 0 {
                    return Err(fail(
                        HEADER_LEN,
                        "tuple flags",
                        Problem::NotAllowed {
                            value: flags.into(),
                        },
                    ));
                }
                Some(tuple.to_vec())
            }
            KIND_ABSENT => {
                if len != 0 {
                    return Err(fail(
                        21,
                        "len",
                        Problem::LengthMismatch {
                            stored: len as u64,
                            computed: 0,
                        },
                    ));
                }
                None
            }
            k => return Err(fail(20, "kind", Problem::NotAllowed { value: k.into() })),
        };
        Ok(VersionRecord {
            seq: u64_at(0),
            page,
            slot: u32_at(16),
            before,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> PageId {
        PageId::new(12, 3).unwrap()
    }

    fn tuple(body: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; 8 + body.len()];
        t[2] = 1;
        t[4..8].copy_from_slice(&(body.len() as u32).to_le_bytes());
        t[8..].copy_from_slice(body);
        t
    }

    #[test]
    fn records_round_trip() {
        for before in [Some(tuple(b"hello")), None] {
            let r = VersionRecord {
                seq: 7,
                page: page(),
                slot: 4,
                before,
            };
            let b = r.encode();
            assert_eq!(b.len(), encoded_len(r.before.as_deref()));
            assert_eq!(VersionRecord::decode(&b, 0).unwrap(), r);
        }
    }

    #[test]
    fn damaged_records_are_rejected_with_their_field() {
        let good = VersionRecord {
            seq: 1,
            page: page(),
            slot: 0,
            before: Some(tuple(b"x")),
        }
        .encode();
        let field = |b: &[u8]| VersionRecord::decode(b, 100).unwrap_err().field;
        assert_eq!(field(&good[..10]), "version record");
        let mut b = good.clone();
        b.push(0);
        assert_eq!(field(&b), "len");
        let mut b = good.clone();
        b[30] ^= 1;
        assert_eq!(field(&b), "crc32c");
        let reseal = |mut b: Vec<u8>| {
            let end = b.len() - 4;
            let crc = crc32c(&b[..end]);
            b[end..].copy_from_slice(&crc.to_le_bytes());
            b
        };
        let mut b = good.clone();
        b[20] = 9;
        assert_eq!(field(&reseal(b)), "kind");
        let mut b = good.clone();
        b[20] = KIND_ABSENT;
        assert_eq!(field(&reseal(b)), "len");
        let mut b = good.clone();
        b[HEADER_LEN] |= 1;
        assert_eq!(field(&reseal(b)), "tuple flags");
        let mut b = good.clone();
        b[15] = 0xff;
        assert_eq!(field(&reseal(b)), "page");
        let e = VersionRecord::decode(&good[..10], 100).unwrap_err();
        assert_eq!(e.offset, 100);
    }
}
