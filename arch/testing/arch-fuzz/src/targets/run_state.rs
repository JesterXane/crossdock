//! The process runner's instance state file (`.cxs`, format 1; ARCH 59, JAM-727). Property (rule 19, for our own
//! formats): every input is refused with one of the format's codes, or decodes and round-trips: the state encodes back
//! to exactly the file's bytes.
//!
//! The file ends with a CRC-32C of everything before it, so mutations are mostly refused there. Each input therefore
//! also runs with its last 4 bytes made the checksum of the rest; `accepts` reports that second form.

use crate::Target;
use arch_run::state;
use crossdb_prims::crc32c::crc32c;

pub const TARGET: Target = Target {
    name: "run-state",
    run,
    accepts: |input| state::decode(&resealed(input), None).is_ok(),
    dictionary: &[
        b"CXRS",
        b"\x01\x00",
        b"\x00\x00",
        b"\x00\x00\x00\x00",
        b"\xff\xff",
        b"\xff\xff\xff\xff",
        b"\x00",
        b"\x01",
        b"\x02",
        b"\x03",
        b"/",
        b"/srv/data",
        b"..",
        b"\xc3\xa9",
    ],
    values: &[],
    max_len: 1 << 16,
};

/// The input with its last 4 bytes replaced by the CRC-32C of the bytes before them (unchanged if shorter than 4).
fn resealed(input: &[u8]) -> Vec<u8> {
    let mut b = input.to_vec();
    if b.len() >= 4 {
        let n = b.len() - 4;
        let crc = crc32c(&b[..n]);
        b[n..].copy_from_slice(&crc.to_le_bytes());
    }
    b
}

fn round_trips(bytes: &[u8]) {
    match state::decode(bytes, None) {
        Err(e) => assert!(
            state::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        Ok(s) => {
            let again = state::encode(&s)
                .unwrap_or_else(|e| panic!("a decoded state fails to encode: {e}"));
            assert_eq!(again, bytes, "the state does not re-encode to its bytes");
            // Named by its own ID, the file reads the same.
            assert_eq!(state::decode(bytes, Some(s.id)).as_ref(), Ok(&s));
        }
    }
}

pub fn run(input: &[u8]) {
    round_trips(input);
    round_trips(&resealed(input));
}
