//! Golden files of `version-record/1` (rule 14): every later reader must decode them to the records in
//! [`crossdb_mvcc::golden`], and the encoder must still write them byte for byte. To regenerate after an intentional
//! change of the *encoder* (never of v1's bytes), run
//! `cargo test -p crossdb-mvcc --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_mvcc::VersionRecord;
use crossdb_mvcc::golden::examples;

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/version-record/v1")
}

#[test]
fn version_1_golden_files_decode_exactly_and_the_encoder_still_writes_them() {
    for (name, record) in examples() {
        let bytes = std::fs::read(dir().join(name)).unwrap();
        assert_eq!(VersionRecord::decode(&bytes, 0).unwrap(), record, "{name}");
        assert_eq!(record.encode(), bytes, "{name}");
    }
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    std::fs::create_dir_all(dir()).unwrap();
    for (name, record) in examples() {
        std::fs::write(dir().join(name), record.encode()).unwrap();
    }
}
