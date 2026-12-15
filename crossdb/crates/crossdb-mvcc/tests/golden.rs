//! Golden files of `version-record/1` and `/2` (rule 14): every later reader must decode them to the records in
//! [`crossdb_mvcc::golden`], and the encoder must still write them byte for byte. To regenerate after an intentional
//! change of the *encoder* (never of v1's bytes), run
//! `cargo test -p crossdb-mvcc --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_mvcc::VersionRecord;
use crossdb_mvcc::golden::examples_for;

fn dir(version: u32) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("golden/version-record/v{version}"))
}

#[test]
fn golden_files_decode_exactly_and_the_encoder_still_writes_them() {
    for version in [1, 2] {
        for (name, record) in examples_for(version) {
            let bytes = std::fs::read(dir(version).join(name)).unwrap();
            assert_eq!(
                VersionRecord::decode(&bytes, 0).unwrap(),
                record,
                "v{version} {name}"
            );
            assert_eq!(record.encode(), bytes, "v{version} {name}");
        }
    }
}

#[test]
fn version_2_holds_version_1_byte_for_byte() {
    for (name, _) in examples_for(1) {
        assert_eq!(
            std::fs::read(dir(1).join(name)).unwrap(),
            std::fs::read(dir(2).join(name)).unwrap(),
            "{name}"
        );
    }
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    for version in [1, 2] {
        std::fs::create_dir_all(dir(version)).unwrap();
        for (name, record) in examples_for(version) {
            std::fs::write(dir(version).join(name), record.encode()).unwrap();
        }
    }
}
