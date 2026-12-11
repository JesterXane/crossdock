//! The process runner's local API (format 1; ARCH 59, JAM-727). Property (rule 19, for our own formats): every input
//! is refused with one of the format's codes, or decodes and round-trips: the message encodes back to exactly the
//! frame's bytes. Read from either side, a frame decodes to the same message or is refused.
//!
//! A frame is a 4-byte length and a body. Mutations mostly break the length, so each input also runs with its length
//! set to the bytes that follow it; `accepts` reports that second form.

use crate::Target;
use arch_run::api::{self, Side};

pub const TARGET: Target = Target {
    name: "run-api",
    run,
    accepts: |input| api::decode_frame(&reframed(input), None).is_ok(),
    dictionary: &[
        b"CXRP",
        b"\x01\x00",
        b"\x00\x00",
        b"\x00\x00\x00\x00",
        b"\xff\xff",
        b"\xff\xff\xff\xff",
        b"\x01",
        b"\x02",
        b"\x03",
        b"\x04",
        b"/",
        b"/srv/data",
        b"..",
        b"\xc3\xa9",
    ],
    values: &[],
    max_len: 1 << 16,
};

/// The input with its first four bytes replaced by the length of the rest (unchanged if it is shorter than four).
fn reframed(input: &[u8]) -> Vec<u8> {
    let mut b = input.to_vec();
    if b.len() >= 4 {
        let n = (b.len() - 4) as u32;
        b[..4].copy_from_slice(&n.to_le_bytes());
    }
    b
}

fn round_trips(frame: &[u8]) {
    let any = api::decode_frame(frame, None);
    match &any {
        Err(e) => assert!(
            api::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        Ok(m) => {
            let again =
                api::encode(m).unwrap_or_else(|e| panic!("a decoded message fails to encode: {e}"));
            assert_eq!(again, frame, "the message does not re-encode to its frame");
        }
    }
    for side in [Side::Client, Side::Runner] {
        match api::decode_frame(frame, Some(side)) {
            Ok(m) => assert_eq!(any.as_ref().ok(), Some(&m), "a side read another message"),
            Err(e) => assert!(
                api::CODES.contains(&e.code()),
                "unknown error code {:?}",
                e.code()
            ),
        }
    }
}

pub fn run(input: &[u8]) {
    round_trips(input);
    round_trips(&reframed(input));
}
