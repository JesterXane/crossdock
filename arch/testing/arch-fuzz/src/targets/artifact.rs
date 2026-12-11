//! The signed artifact (`.cxa`, format 1; ARCH 59, JAM-727). Property (rule 19, for our own formats): every input is
//! refused with one of the format's codes, or opens and round-trips: the manifest it opens to encodes back to exactly
//! the signed bytes.
//!
//! A mutation almost always breaks the Ed25519 signature, so the file is refused before its manifest is read. Each
//! input therefore runs twice: whole, through `open` with the golden files' trusted key, and with its signature block
//! removed, through `Manifest::decode`, which reaches every manifest check. `accepts` reports the second.

use crate::Target;
use arch_artifact::manifest::{self, Manifest};
use arch_artifact::signed::{self, SIG_LEN};

/// The golden files' trusted key (`crates/arch-artifact/golden/artifact/v1/trusted-keys`; a test key whose seed is
/// public).
const GOLDEN_KEY: [u8; 32] = [
    0xe2, 0x8a, 0x89, 0x70, 0x75, 0x33, 0x32, 0xbd, 0x72, 0xfe, 0xf4, 0x13, 0xe6, 0xb0, 0xb2, 0xef,
    0x1b, 0x4a, 0xad, 0xda, 0x7a, 0xa2, 0xc1, 0x41, 0xf2, 0x33, 0x71, 0x2a, 0x68, 0x76, 0xb3, 0x51,
];

pub const TARGET: Target = Target {
    name: "artifact",
    run,
    accepts: |input| Manifest::decode(body(input)).is_ok(),
    dictionary: &[
        b"CXAM",
        b"CXAS",
        b"\x01\x00",
        b"\x02\x00",
        b"\x00\x00",
        b"\x00\x00\x00\x00",
        b"\xff\xff",
        b"\xff\xff\xff\xff",
        b"\x01",
        b"\x02",
        b"\x03",
        b"/",
        b"..",
        b"bin/",
        b"\xc3\xa9",
    ],
    values: &[],
    max_len: 1 << 16,
};

/// The input without its signature block, or the whole input if it is shorter than one.
fn body(input: &[u8]) -> &[u8] {
    &input[..input.len().saturating_sub(SIG_LEN)]
}

fn manifest_round_trips(bytes: &[u8]) {
    match Manifest::decode(bytes) {
        Err(e) => assert!(
            manifest::CODES.contains(&e.code()),
            "unknown manifest error code {:?}",
            e.code()
        ),
        Ok(m) => {
            let again = m
                .encode()
                .unwrap_or_else(|e| panic!("a decoded manifest fails to encode: {e}"));
            assert_eq!(again, bytes, "the manifest does not re-encode to its bytes");
        }
    }
}

pub fn run(input: &[u8]) {
    match signed::open(input, &[GOLDEN_KEY]) {
        Err(e) => assert!(
            signed::CODES.contains(&e.code()) || manifest::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        // Its manifest is the body, which the round trip below checks.
        Ok(opened) => assert_eq!(opened.signer, GOLDEN_KEY),
    }
    manifest_round_trips(body(input));
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_key_is_the_golden_files_trusted_key() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/arch-artifact/golden/artifact/v1/trusted-keys"
        );
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text.trim(), arch_artifact::signed::hex(&super::GOLDEN_KEY));
    }
}
