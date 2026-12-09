//! The artifact reader (format 1; wiki ARCH-Artifact-Format). Property (rule 19, for our own formats): every input is
//! refused with one of the format's error codes, or opens and round-trips: re-encoding the manifest gives the same
//! bytes. A mutated file almost never keeps a valid signature, so the target also feeds the manifest decoder
//! directly with the bytes before the signature block, and with the whole input.

use crate::Target;
use arch_artifact::manifest::{self, Manifest};
use arch_artifact::signed::{self, SIG_LEN, open};

/// The golden set's public key (`golden/artifact/v1/trusted-keys`): Ed25519 of the test seed `[0x47; 32]`.
fn trusted() -> [[u8; 32]; 1] {
    [crossdb_crypto::ed25519::SigningKey::from_seed(&[0x47; 32]).public_key()]
}

pub const TARGET: Target = Target {
    name: "artifact",
    run,
    accepts: |input| open(input, &trusted()).is_ok() || decode_body(input).is_ok(),
    dictionary: &[
        b"CXAM",
        b"CXAS",
        b"\x01\x00\x00\x00",
        b"\x00\x00",
        b"\x01\x00",
        b"\xff\xff",
        b"\x6d\x01",
        b"\x24\x01",
        b"/",
        b"..",
        b"./",
        b"bin/",
        b"\x00\x10\x00\x00\x00\x00\x00\x00",
        b"\xff\xff\xff\xff",
    ],
    values: &[],
    max_len: 1 << 16,
};

fn decode_body(input: &[u8]) -> Result<Manifest, manifest::Error> {
    Manifest::decode(&input[..input.len().saturating_sub(SIG_LEN)])
}

fn check(result: Result<Manifest, manifest::Error>, input: &[u8]) {
    match result {
        Err(e) => assert!(
            manifest::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        Ok(m) => assert_eq!(
            m.encode().expect("a decoded manifest re-encodes"),
            input,
            "decode then encode differs"
        ),
    }
}

pub fn run(input: &[u8]) {
    match open(input, &trusted()) {
        Err(e) => assert!(
            signed::CODES.contains(&e.code()) || manifest::CODES.contains(&e.code()),
            "unknown error code {:?}",
            e.code()
        ),
        Ok(o) => assert_eq!(
            o.manifest.encode().unwrap(),
            input[..input.len() - SIG_LEN],
            "opened manifest differs"
        ),
    }
    check(Manifest::decode(input), input);
    let body = &input[..input.len().saturating_sub(SIG_LEN)];
    check(Manifest::decode(body), body);
}
