//! SHA-512 against NIST's CAVP response files (SHAVS, "The Secure Hash Algorithm Validation System"), pinned byte for
//! byte in `crossdb/data/nist-cavp/shs/` (see `crossdb/data/README.md`). CLAUDE.md rule 19: the official conformance
//! vectors for FIPS 180-4.
#![forbid(unsafe_code)]

use crossdb_crypto::sha512::Sha512;
use std::path::PathBuf;

fn data(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/nist-cavp/shs")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex digit"))
        .collect()
}

/// Every `Len`, `Msg`, `MD` triple in a short or long message file. `Len` is in bits; the byte-oriented files only use
/// multiples of 8, and `Len = 0` carries the placeholder message `00`.
fn msg_vectors(text: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    let (mut len, mut msg) = (None, None);
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("Len = ") {
            len = Some(v.parse::<usize>().expect("Len"));
        } else if let Some(v) = line.strip_prefix("Msg = ") {
            msg = Some(unhex(v));
        } else if let Some(v) = line.strip_prefix("MD = ") {
            let bits = len.take().expect("Len before MD");
            assert!(bits.is_multiple_of(8), "byte-oriented file");
            let mut m = msg.take().expect("Msg before MD");
            m.truncate(bits / 8);
            out.push((m, unhex(v)));
        }
    }
    out
}

fn check_file(name: &str, expect_count: usize) {
    let vectors = msg_vectors(&data(name));
    assert_eq!(vectors.len(), expect_count, "{name}: vector count");
    for (i, (msg, md)) in vectors.iter().enumerate() {
        assert_eq!(
            Sha512::digest(msg).as_slice(),
            md.as_slice(),
            "{name} vector {i}, {} bytes",
            msg.len()
        );
    }
}

#[test]
fn short_messages() {
    check_file("SHA512ShortMsg.rsp", 129);
}

#[test]
fn long_messages() {
    check_file("SHA512LongMsg.rsp", 128);
}

/// SHAVS section 6.4, the pseudorandomly generated messages (Monte Carlo) test: 100 checkpoints, each the result of
/// 1000 chained hashes of the previous three digests.
#[test]
fn monte_carlo() {
    let text = data("SHA512Monte.rsp");
    let mut seed = None;
    let mut expected = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("Seed = ") {
            seed = Some(unhex(v));
        } else if let Some(v) = line.strip_prefix("MD = ") {
            expected.push(unhex(v));
        }
    }
    assert_eq!(expected.len(), 100, "checkpoint count");
    let mut seed = seed.expect("Seed");
    for (j, want) in expected.iter().enumerate() {
        let (mut a, mut b, mut c) = (seed.clone(), seed.clone(), seed.clone());
        for _ in 3..1003 {
            let mut m = Vec::with_capacity(192);
            m.extend_from_slice(&a);
            m.extend_from_slice(&b);
            m.extend_from_slice(&c);
            let next = Sha512::digest(&m).to_vec();
            (a, b, c) = (b, c, next);
        }
        assert_eq!(&c, want, "checkpoint {j}");
        seed = c;
    }
}
