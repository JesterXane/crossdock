//! UUIDv7 values from the server-side generator, shared with the .NET tests (`CrossDbUuidV7Tests`), which check that
//! they sort by their RFC 9562 bytes in the same order as `UuidV7.New(TimeProvider)` values from .NET (JAM-750).
//!
//! The file is `tests/data/uuidv7.txt`. It is written with `CROSSDB_TYPES_WRITE_GOLDEN=1 cargo test -p crossdb-types
//! --test uuid_vectors`; otherwise the committed file must equal what the generator produces now.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_types::uuid::{SeededSource, Uuid, UuidV7Generator};

const BASE: u64 = 1_796_800_000_000; // 2026-12-09T07:06:40Z in Unix milliseconds

/// (clock reading in Unix ms, how many values to generate at it), in order.
const STEPS: &[(u64, usize)] = &[
    (BASE, 4),      // several values in one millisecond: the counter path
    (BASE + 1, 1),  // the next millisecond
    (BASE + 1, 2),  // a stalled clock
    (BASE - 4, 2),  // the clock goes back 5 ms: the last timestamp is kept
    (BASE + 10, 1), // forward jumps
    (BASE + 1_000, 2),
    (BASE + 86_400_000, 1),
];

const HEADER: &str = "# UUIDv7 values from crossdb_types::uuid::UuidV7Generator with SeededSource::new(750, ...) (RFC 9562, 5.7 and 6.2 method 1).\n\
# One line per value: <unix ms the clock reported> <uuid>. Written by tests/uuid_vectors.rs; read by the .NET CrossDbUuidV7Tests.\n";

fn generate() -> Vec<(u64, Uuid)> {
    let mut g = UuidV7Generator::new(SeededSource::new(750, BASE));
    let mut out = Vec::new();
    for &(millis, count) in STEPS {
        g.source_mut().millis = millis;
        for _ in 0..count {
            out.push((millis, g.generate().unwrap()));
        }
    }
    out
}

fn path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("data")
        .join("uuidv7.txt")
}

#[test]
fn uuidv7_vector_file_matches_the_generator() {
    let values = generate();
    let mut text = String::from(HEADER);
    for (millis, u) in &values {
        text.push_str(&format!("{millis} {u}\n"));
    }
    if std::env::var_os("CROSSDB_TYPES_WRITE_GOLDEN").is_some() {
        std::fs::create_dir_all(path().parent().unwrap()).unwrap();
        std::fs::write(path(), &text).unwrap();
    }
    let committed = std::fs::read_to_string(path())
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(
        committed, text,
        "the UUIDv7 generator no longer produces tests/data/uuidv7.txt"
    );
}

#[test]
fn uuidv7_vectors_are_version_7_and_strictly_increase_by_bytes() {
    let values = generate();
    for w in values.windows(2) {
        assert!(w[0].1.0 < w[1].1.0, "{} then {}", w[0].1, w[1].1);
    }
    for (millis, u) in &values {
        assert_eq!(u.version(), 7);
        assert!(u.is_rfc_variant());
        // The timestamp is the clock's, except after the clock went back, where the last one is kept.
        assert!(u.unix_millis() >= *millis);
    }
}
