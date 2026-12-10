//! Golden files of lock-holder format version 1 (rule 14): every later decoder must read them as
//! [`crossdb_io::holder::golden_examples`] says. To regenerate after an intentional change of the *writer* (never of
//! v1's bytes), run `cargo test -p crossdb-io --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_io::HolderRecord;
use crossdb_io::holder::{MAX_LEN, golden_examples};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join("lock-holder")
        .join("v1")
}

#[test]
fn version_1_golden_files_decode_exactly_and_the_writer_still_writes_them() {
    for (name, record) in golden_examples() {
        let bytes = std::fs::read(golden_dir().join(name)).unwrap();
        assert_eq!(HolderRecord::decode(&bytes).unwrap(), record, "{name}");
        assert_eq!(record.encode(), bytes, "{name}");
    }
    let longest = std::fs::read(golden_dir().join("longest.lock")).unwrap();
    assert_eq!(longest.len(), MAX_LEN);
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    let dir = golden_dir();
    std::fs::create_dir_all(&dir).unwrap();
    for (name, record) in golden_examples() {
        std::fs::write(dir.join(name), record.encode()).unwrap();
    }
}
