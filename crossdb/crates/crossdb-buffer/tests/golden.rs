//! Golden files of `spill/1` (rule 14): every later reader must decode them to the summaries in
//! [`crossdb_buffer::golden`], and the writer must still write them byte for byte. To regenerate after an intentional
//! change of the *writer* (never of v1's bytes), run
//! `cargo test -p crossdb-buffer --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_buffer::golden::{build_spill, spill_examples, summarize_spill};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/spill/v1")
}

#[test]
fn version_1_golden_files_decode_exactly_and_the_writer_still_writes_them() {
    for (name, s) in spill_examples() {
        let bytes = std::fs::read(dir().join(name)).unwrap();
        let slots: Vec<_> = s.slots.iter().map(|(n, p)| (*n, p.id)).collect();
        assert_eq!(summarize_spill(&bytes, &slots).unwrap(), s, "{name}");
        assert_eq!(build_spill(&s), bytes, "{name}");
    }
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    std::fs::create_dir_all(dir()).unwrap();
    for (name, s) in spill_examples() {
        std::fs::write(dir().join(name), build_spill(&s)).unwrap();
    }
}
