//! `planted`: a small checksummed type-length-value parser with a bug planted deep inside it (DB 6, JAM-733; design
//! decision F, 2026-12-08). It is not a CrossDB format; it exists so the fuzzer's own tests, its benchmarks and the
//! demo can show a bug being found, shrunk and saved.
//!
//! ```text
//! offset  size  field
//! 0       4     magic "PTLV"
//! 4       1     version (1)
//! 5       2     record count, little-endian
//! 7       ...   records: tag (1), length (2, little-endian), value (length bytes)
//! end-4   4     CRC-32C of every byte before it, little-endian
//! ```
//!
//! The bug: a record with tag `0x30` that directly follows tags `0x10` and `0x20` indexes a 4-entry table by its value
//! length, which the parser wrongly assumes is below 4. Reaching it takes the magic, the version, a correct count, three
//! records in order, a value of 4 bytes or more, and a correct checksum.

use crossdb_fuzz::mutate::{Endian, Field, FieldKind, Layout};
use crossdb_fuzz::target::{Target, no_seeds};
use crossdb_prims::crc32c::crc32c;

const MAGIC: &[u8; 4] = b"PTLV";
const HEADER: usize = 7;

/// The target.
pub const TARGET: Target = Target {
    name: "planted",
    run,
    dictionary: &[MAGIC, &[0x10], &[0x20], &[0x30]],
    layout: Some(Layout { fields, fix }),
    seeds,
    max_len: 4096,
};

fn seeds() -> Vec<Vec<u8>> {
    let mut v = no_seeds();
    v.push(encode(&[(0x10, b"ab")]));
    v
}

/// Encodes records into a valid input.
pub fn encode(records: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.push(1);
    out.extend_from_slice(&(records.len() as u16).to_le_bytes());
    for (tag, value) in records {
        out.push(*tag);
        out.extend_from_slice(&(value.len() as u16).to_le_bytes());
        out.extend_from_slice(value);
    }
    let crc = crc32c(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

fn run(data: &[u8]) {
    let _ = parse(data);
}

/// Parses an input; `None` for every input it rejects. Panics on the planted bug.
pub fn parse(data: &[u8]) -> Option<Vec<(u8, Vec<u8>)>> {
    if data.len() < HEADER + 4 || &data[..4] != MAGIC || data[4] != 1 {
        return None;
    }
    let (body, sum) = data.split_at(data.len() - 4);
    if crc32c(body) != u32::from_le_bytes(sum.try_into().ok()?) {
        return None;
    }
    let count = u16::from_le_bytes([body[5], body[6]]) as usize;
    let mut at = HEADER;
    let mut records: Vec<(u8, Vec<u8>)> = Vec::with_capacity(count.min(64));
    let table = [1u8, 2, 4, 8];
    for _ in 0..count {
        let tag = *body.get(at)?;
        let len = u16::from_le_bytes([*body.get(at + 1)?, *body.get(at + 2)?]) as usize;
        let value = body.get(at + 3..at + 3 + len)?;
        let n = records.len();
        if tag == 0x30 && n >= 2 && records[n - 2].0 == 0x10 && records[n - 1].0 == 0x20 {
            // The planted bug: `len` is not checked against the table.
            let _weight = table[len];
        }
        records.push((tag, value.to_vec()));
        at += 3 + len;
    }
    (at == body.len()).then_some(records)
}

fn fields(data: &[u8]) -> Vec<Field> {
    let mut f = Vec::new();
    let field = |start: usize, end: usize, kind| Field { start, end, kind };
    if data.len() < HEADER + 4 {
        return f;
    }
    let end = data.len() - 4;
    f.push(field(0, 4, FieldKind::Magic));
    f.push(field(4, 5, FieldKind::Magic));
    f.push(field(5, 7, FieldKind::Len(Endian::Little)));
    let mut at = HEADER;
    while at + 3 <= end {
        let len = u16::from_le_bytes([data[at + 1], data[at + 2]]) as usize;
        f.push(field(at, at + 1, FieldKind::Int(Endian::Little)));
        let v_end = (at + 3 + len).min(end);
        if v_end > at + 3 {
            // The length measures the value, the next field.
            let of = f.len() + 1;
            f.push(field(
                at + 1,
                at + 3,
                FieldKind::LenOf {
                    endian: Endian::Little,
                    of,
                },
            ));
            f.push(field(at + 3, v_end, FieldKind::Bytes));
        } else {
            f.push(field(at + 1, at + 3, FieldKind::Len(Endian::Little)));
        }
        at = at + 3 + len;
    }
    f.push(field(end, data.len(), FieldKind::Checksum));
    f
}

fn fix(data: &mut [u8]) {
    if data.len() < HEADER + 4 {
        return;
    }
    let end = data.len() - 4;
    let crc = crc32c(&data[..end]);
    data[end..].copy_from_slice(&crc.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_inputs_parse_and_damaged_ones_are_rejected() {
        let good = encode(&[(0x10, b"ab"), (0x20, b"")]);
        assert_eq!(parse(&good).unwrap().len(), 2);
        let mut bad = good.clone();
        bad[10] ^= 1; // a value byte
        assert!(parse(&bad).is_none());
        fix(&mut bad);
        assert!(parse(&bad).is_some());
        assert!(parse(&encode(&[(0x10, b""), (0x20, b""), (0x30, b"abc")])).is_some());
    }

    #[test]
    #[should_panic(expected = "index out of bounds")]
    fn the_planted_bug_panics() {
        parse(&encode(&[(0x10, b""), (0x20, b""), (0x30, b"abcd")]));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "Miri: thousands of shrink attempts; the shrinker itself is checked under Miri in the library"
    )]
    fn a_crash_shrinks_through_the_checksum() {
        let mut long: Vec<(u8, &[u8])> = vec![(0x41, b"padding padding"); 20];
        long.extend([(0x10, &b"xy"[..]), (0x20, b"z"), (0x30, b"abcdefgh")]);
        long.extend(vec![(0x42, &b"tail"[..]); 10]);
        let input = encode(&long);
        let fails = |d: &[u8]| crossdb_fuzz::prop::quietly(|| run(d)).is_err();
        assert!(fails(&input));
        let shrunk = crossdb_fuzz::supervise::shrink_repairing(&TARGET, &input, 20_000, fails);
        assert!(fails(&shrunk));
        // Header 7, three 3-byte record heads, a 4-byte value, a 4-byte checksum.
        assert_eq!(shrunk.len(), 7 + 9 + 4 + 4, "{shrunk:02x?}");
    }

    /// The crash's own records carry long values: shrinking them needs the record length lowered in the same step as
    /// the value bytes are deleted, which the layout's `LenOf` link allows (approved 2026-12-09).
    #[test]
    #[cfg_attr(
        miri,
        ignore = "Miri: thousands of shrink attempts; the shrinker itself is checked under Miri in the library"
    )]
    fn long_values_inside_the_crash_records_shrink_away() {
        let (a, b, c) = (vec![0u8; 200], vec![0u8; 120], vec![7u8; 60]);
        let input = encode(&[(0x10, &a), (0x20, &b), (0x30, &c)]);
        let fails = |d: &[u8]| crossdb_fuzz::prop::quietly(|| run(d)).is_err();
        assert!(fails(&input));
        let shrunk = crossdb_fuzz::supervise::shrink_repairing(&TARGET, &input, 20_000, fails);
        assert!(fails(&shrunk));
        assert_eq!(shrunk.len(), 7 + 9 + 4 + 4, "{shrunk:02x?}");
    }

    #[test]
    fn the_layout_covers_the_input() {
        let good = encode(&[(0x10, b"ab")]);
        let f = fields(&good);
        assert_eq!(f.first().unwrap().kind, FieldKind::Magic);
        assert_eq!(f.last().unwrap().kind, FieldKind::Checksum);
        assert!(f.iter().all(|x| x.end <= good.len()));
    }
}
