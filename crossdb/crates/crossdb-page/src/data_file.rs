//! Data files, `data-file/1` (wiki: CrossDB-Storage-Format, "Data files").
//!
//! `crossdb.data.<n>` holds the pages of size class `n`. Its first 4 KiB are the header: DB 10's file prefix (magic
//! `CDBDATA1`, `crc32c/1`, file version 1, header length 40), the size class (`u8`), 7 reserved bytes and zero padding
//! to 4096. Page `i` starts at `4096 + i × 2^n`.

use crossdb_prims::format::{CURRENT_EPOCH, Checksum, FilePrefix, FormatError, Problem};

use crate::header::{FIRST_PAGE_AT, MAX_CLASS, MIN_CLASS, fail, zero};

/// The magic of data files.
pub const MAGIC: &[u8; 8] = b"CDBDATA1";
/// The file version this binary writes and reads.
pub const VERSION: u16 = 1;
/// The header's checksum.
pub const CHECKSUM: Checksum = Checksum::Crc32c;
/// The header length in the file prefix: the prefix, the class and 7 reserved bytes.
pub const HEADER_LEN: u16 = 40;

/// The file name of size class `class`'s data file.
pub fn file_name(class: u8) -> String {
    format!("crossdb.data.{class}")
}

/// The size class a data file's name is for: the inverse of [`file_name`].
pub fn class_of(name: &str) -> Option<u8> {
    let class: u8 = name.strip_prefix("crossdb.data.")?.parse().ok()?;
    (file_name(class) == name).then_some(class)
}

/// The 4 KiB header of a data file of size class `class`.
pub fn encode_header(class: u8) -> Vec<u8> {
    assert!((MIN_CLASS..=MAX_CLASS).contains(&class), "size class");
    let mut out = vec![0u8; FIRST_PAGE_AT as usize];
    out[32] = class;
    FilePrefix {
        magic: *MAGIC,
        version: VERSION,
        header_len: HEADER_LEN,
        write_epoch: CURRENT_EPOCH,
    }
    .write(&mut out[..usize::from(HEADER_LEN)], CHECKSUM);
    out
}

/// Checks a data file's header (its first 4096 bytes) and that it belongs to size class `class`.
pub fn decode_header(bytes: &[u8], class: u8) -> Result<(), FormatError> {
    let prefix = FilePrefix::read(bytes, MAGIC, CHECKSUM, 0)?;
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
    if bytes.len() < FIRST_PAGE_AT as usize {
        return Err(fail(
            0,
            bytes.len(),
            "header",
            Problem::Truncated {
                needed: FIRST_PAGE_AT,
                available: bytes.len() as u64,
            },
        ));
    }
    if bytes[32] != class {
        return Err(fail(
            0,
            32,
            "size class",
            Problem::NotAllowed {
                value: bytes[32].into(),
            },
        ));
    }
    zero(bytes, 33, 40, 0, "reserved")?;
    zero(bytes, 40, FIRST_PAGE_AT as usize, 0, "padding")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_round_trip_and_name_their_class() {
        let h = encode_header(16);
        assert_eq!(h.len(), 4096);
        assert_eq!(&h[..8], b"CDBDATA1");
        decode_header(&h, 16).unwrap();
        assert_eq!(decode_header(&h, 17).unwrap_err().field, "size class");
        assert_eq!(file_name(16), "crossdb.data.16");
    }

    #[test]
    fn every_header_rule_is_checked() {
        let h = encode_header(16);
        let field = |b: &[u8]| decode_header(b, 16).unwrap_err().field;
        let mut b = h.clone();
        b[0] = b'X';
        assert_eq!(field(&b), "magic");
        let mut b = h.clone();
        b[33] = 1;
        assert_eq!(field(&b), "checksum");
        let mut b = h.clone();
        b[100] = 1;
        assert_eq!(field(&b), "padding");
        assert_eq!(field(&h[..1000]), "header");
        // A resealed header with a non-zero reserved byte.
        let mut b = h.clone();
        b[34] = 1;
        Checksum::Crc32c.seal(&mut b[..40], 8);
        assert_eq!(field(&b), "reserved");
    }
}
