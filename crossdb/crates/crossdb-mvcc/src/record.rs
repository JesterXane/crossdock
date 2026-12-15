//! `version-record/2` (DB 18 decision 95; wiki: CrossDB-Storage-Format, "Version records (DB 28)"): one row version,
//! the tuple a `ROW` slot held, or the value a `BTREE` node held for a key, just before commit `seq` replaced it.
//! Kinds 1 and 2 are `version-record/1`'s (DB 28 decision 17) byte for byte, so every version 1 record is a valid
//! version 2 record; kinds 3 and 4 name a node's entry by its whole key (DB 18 decision 93).
//!
//! The record lives in memory in DB 28. DB 32 persists exactly these bytes (DB 28 decision 3), so the layout is fixed
//! now. All integers are little-endian.
//!
//! | Bytes | Field |
//! | -- | -- |
//! | 0..8 | `seq` (`u64`): the commit sequence number of the commit that replaced this version |
//! | 8..16 | `page` (`u64`): the page ID, as stored in a page header |
//! | 16..20 | `slot` (`u32`), kinds 1 and 2; the key's length k (`u32`), kinds 3 and 4 |
//! | 20 | `kind` (`u8`): 1 = before-image (the slot held `tuple`), 2 = absent (the slot held no live tuple), 3 = entry before-image (the node held `key` with `value`), 4 = entry absent (the node held no entry with `key`) |
//! | 21..25 | `len` (`u32`): the tuple's or the value's length; 0 for kinds 2 and 4 |
//! | 25.. | kind 1: the whole tuple, header included, its has-older-versions flag clear (`page-row/1`); kind 3: the key, then the value; kind 4: the key |
//! | end − 4..end | CRC-32C (`u32`) of every byte before it |
//!
//! The chain link to the next older version is not part of the record: it is in memory only (DB 28 decision 17).

use crossdb_page::PageId;
use crossdb_page::row::{HAS_OLDER_VERSIONS, check_tuple};
use crossdb_prims::crc32c::crc32c;
use crossdb_prims::format::{FormatError, Problem};
pub use crossdb_recovery::Name;

/// The bytes of a record before its tuple.
pub const HEADER_LEN: usize = 25;
/// The bytes of a record without its tuple: the header and the CRC-32C.
pub const FIXED_LEN: usize = HEADER_LEN + 4;
/// `kind` of a before-image.
pub const KIND_BEFORE_IMAGE: u8 = 1;
/// `kind` of a slot that held no live tuple.
pub const KIND_ABSENT: u8 = 2;
/// `kind` of a node entry's before-image (version 2).
pub const KIND_ENTRY_BEFORE_IMAGE: u8 = 3;
/// `kind` of a key the node held no entry for (version 2).
pub const KIND_ENTRY_ABSENT: u8 = 4;

/// One row version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionRecord {
    /// The commit that replaced this version.
    pub seq: u64,
    pub page: PageId,
    /// The slot or key the record is for.
    pub name: Name,
    /// The tuple the slot held (header included, flag clear) or the value the key had, or `None` when the slot held
    /// no live tuple or the node no entry with the key.
    pub before: Option<Vec<u8>>,
}

/// The encoded length of a record for `name` holding `before`.
pub fn encoded_len(name: &Name, before: Option<&[u8]>) -> usize {
    let key = match name {
        Name::Slot(_) => 0,
        Name::Key(k) => k.len(),
    };
    FIXED_LEN + key + before.map_or(0, <[u8]>::len)
}

impl VersionRecord {
    /// The record's `version-record/1` bytes.
    pub fn encode(&self) -> Vec<u8> {
        let body = self.before.as_deref().unwrap_or(&[]);
        let mut b = Vec::with_capacity(encoded_len(&self.name, self.before.as_deref()));
        b.extend_from_slice(&self.seq.to_le_bytes());
        b.extend_from_slice(&self.page.raw().to_le_bytes());
        let (field, kind, key): (u32, u8, &[u8]) = match (&self.name, self.before.is_some()) {
            (Name::Slot(n), true) => (*n, KIND_BEFORE_IMAGE, &[]),
            (Name::Slot(n), false) => (*n, KIND_ABSENT, &[]),
            (Name::Key(k), true) => (k.len() as u32, KIND_ENTRY_BEFORE_IMAGE, k),
            (Name::Key(k), false) => (k.len() as u32, KIND_ENTRY_ABSENT, k),
        };
        b.extend_from_slice(&field.to_le_bytes());
        b.push(kind);
        b.extend_from_slice(&(body.len() as u32).to_le_bytes());
        b.extend_from_slice(key);
        b.extend_from_slice(body);
        let crc = crc32c(&b);
        b.extend_from_slice(&crc.to_le_bytes());
        b
    }

    /// Decodes one record that fills `bytes` exactly; `base` is the offset of its first byte in the caller's input,
    /// for the error. Reads versions 1 and 2. Rejects a short or long input, an unknown kind, an absent record with a
    /// tuple or value, a tuple that is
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
        if !(KIND_BEFORE_IMAGE..=KIND_ENTRY_ABSENT).contains(&bytes[20]) {
            return Err(fail(
                20,
                "kind",
                Problem::NotAllowed {
                    value: bytes[20].into(),
                },
            ));
        }
        let len = u32_at(21) as usize;
        let keyed = matches!(bytes[20], KIND_ENTRY_BEFORE_IMAGE | KIND_ENTRY_ABSENT);
        let key_len = if keyed { u32_at(16) as usize } else { 0 };
        let total = FIXED_LEN as u64 + key_len as u64 + len as u64;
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
        let end = HEADER_LEN + key_len + len;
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
        let mut name = Name::Slot(u32_at(16));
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
            KIND_ENTRY_BEFORE_IMAGE => {
                name = Name::Key(bytes[HEADER_LEN..HEADER_LEN + key_len].to_vec());
                Some(bytes[HEADER_LEN + key_len..end].to_vec())
            }
            KIND_ENTRY_ABSENT => {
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
                name = Name::Key(bytes[HEADER_LEN..end].to_vec());
                None
            }
            k => return Err(fail(20, "kind", Problem::NotAllowed { value: k.into() })),
        };
        Ok(VersionRecord {
            seq: u64_at(0),
            page,
            name,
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
        let cases = [
            (Name::Slot(4), Some(tuple(b"hello"))),
            (Name::Slot(4), None),
            (Name::Key(b"key".to_vec()), Some(b"value".to_vec())),
            (Name::Key(b"key".to_vec()), Some(Vec::new())),
            (Name::Key(b"key".to_vec()), None),
            (Name::Key(Vec::new()), None),
        ];
        for (name, before) in cases {
            let r = VersionRecord {
                seq: 7,
                page: page(),
                name,
                before,
            };
            let b = r.encode();
            assert_eq!(b.len(), encoded_len(&r.name, r.before.as_deref()));
            assert_eq!(VersionRecord::decode(&b, 0).unwrap(), r);
        }
    }

    #[test]
    fn damaged_records_are_rejected_with_their_field() {
        let good = VersionRecord {
            seq: 1,
            page: page(),
            name: Name::Slot(0),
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
        let entry = VersionRecord {
            seq: 1,
            page: page(),
            name: Name::Key(b"k".to_vec()),
            before: Some(b"v".to_vec()),
        }
        .encode();
        let mut b = entry.clone();
        b[16] = 5;
        assert_eq!(field(&reseal(b)), "len");
        let mut b = entry.clone();
        b[20] = KIND_ENTRY_ABSENT;
        assert_eq!(field(&reseal(b)), "len");
        let mut b = entry;
        b[20] = 5;
        assert_eq!(field(&reseal(b)), "kind");
    }
}
