//! The run API reader (format 1; wiki ARCH-Run-API-Format). Property (rule 19, for our own formats): every input is
//! refused with one of the format's error codes, or decodes and re-encodes to the same bytes. The target reads each
//! input as a whole frame, and also as a bare body, so mutations past the length prefix reach the message decoder.

use crate::Target;
use arch_run::api;

pub const TARGET: Target = Target {
    name: "run-api",
    run,
    accepts: |input| api::decode_frame(input, None).is_ok() || api::decode(input, None).is_ok(),
    dictionary: &[
        b"CXRP",
        b"\x01\x00",
        b"\x00\x00\x00\x00",
        b"\xff\xff\xff\xff",
        b"\x80",
        b"\x84",
        b"\x85",
        b"/proc",
        b"/run/secrets",
        b"/..",
        b"//",
        b"\x40\x00",
        b"\x41\x00",
        b"\x00\x00\x10\x00",
        b"\x80\xee\x36\x00",
        b"\x81\xee\x36\x00",
    ],
    values: &[],
    max_len: 1 << 16,
};

pub fn run(input: &[u8]) {
    match api::decode_frame(input, None) {
        Err(e) => assert!(
            api::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        Ok(m) => assert_eq!(
            api::encode(&m).expect("a decoded message re-encodes"),
            input,
            "frame round trip differs"
        ),
    }
    match api::decode(input, None) {
        Err(e) => assert!(
            api::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        Ok(m) => assert_eq!(
            api::encode_body_unchecked(&m),
            input,
            "body round trip differs"
        ),
    }
}
