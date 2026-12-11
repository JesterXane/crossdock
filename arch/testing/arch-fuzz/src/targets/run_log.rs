//! The process runner's run log (`.cxl`, format 1; ARCH 59, JAM-727). Property (rule 19, for our own formats): every
//! input is refused with one of the format's codes, or reads and round-trips: its header and records encode back to
//! exactly the bytes before the torn tail, which read again to the same log with no torn tail.
//!
//! The header and every record carry a CRC-32C, so mutations mostly end the log at the first record they touch. Each
//! input therefore also runs with every checksum made good again; `accepts` reports that second form.

use crate::Target;
use arch_run::runlog;
use crossdb_prims::crc32c::crc32c;

pub const TARGET: Target = Target {
    name: "run-log",
    run,
    accepts: |input| runlog::read(&resealed(input)).is_ok(),
    dictionary: &[
        b"CXRL",
        b"\x01\x00",
        b"\x00\x00",
        b"\x00\x00\x00\x00",
        b"\x05\x00\x00\x00",
        b"\x08\x00\x00\x00",
        b"\xff\xff",
        b"\xff\xff\xff\xff",
        b"\x01",
        b"\x02",
        b"\x03",
        b"\x04",
        b"\n",
        b"\xc3\xa9",
    ],
    values: &[],
    max_len: 1 << 18,
};

/// Overwrites the 4 bytes at `end` with the CRC-32C of `b[from..end]`; false if they are not there.
fn seal(b: &mut [u8], from: usize, end: usize) -> bool {
    if end + 4 > b.len() {
        return false;
    }
    let crc = crc32c(&b[from..end]);
    b[end..end + 4].copy_from_slice(&crc.to_le_bytes());
    true
}

/// The input with the header's and each record's checksum recomputed, as far as their lengths lead (wiki "Header"
/// and "Records": the header is 28 fixed bytes and three texts with 2-byte lengths; a record's payload length is its
/// first 4 bytes, and its checksum follows the 16-byte record header and the payload).
fn resealed(input: &[u8]) -> Vec<u8> {
    let mut b = input.to_vec();
    let mut at = 28;
    for _ in 0..3 {
        if at + 2 > b.len() {
            return b;
        }
        at += 2 + u16::from_le_bytes([b[at], b[at + 1]]) as usize;
    }
    if !seal(&mut b, 0, at) {
        return b;
    }
    at += 4;
    while at + 16 <= b.len() {
        let len = u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        if len > runlog::MAX_PAYLOAD || !seal(&mut b, at, at + 16 + len) {
            break;
        }
        at += runlog::RECORD_OVERHEAD + len;
    }
    b
}

fn round_trips(bytes: &[u8]) {
    match runlog::read(bytes) {
        Err(e) => assert!(
            runlog::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        Ok(log) => {
            let again = runlog::encode(&log.header, &log.records)
                .unwrap_or_else(|e| panic!("a read header fails to encode: {e}"));
            assert_eq!(
                again,
                &bytes[..bytes.len() - log.torn_tail],
                "the log does not re-encode to its bytes"
            );
            let back = runlog::read(&again).expect("the re-encoded log reads");
            assert_eq!(back.torn_tail, 0);
            assert_eq!((back.header, back.records), (log.header, log.records));
        }
    }
}

pub fn run(input: &[u8]) {
    round_trips(input);
    round_trips(&resealed(input));
}
