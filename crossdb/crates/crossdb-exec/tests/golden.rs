//! Golden files of `exec-spill/1` (rule 14): every later reader must decode them to the rows in
//! [`crossdb_exec::golden`], and the encoder must still write them byte for byte. To regenerate after an intentional
//! change of the *encoder* (never of v1's bytes), run
//! `cargo test -p crossdb-exec --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_exec::golden::examples;
use crossdb_exec::spill::decode_file;

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/exec-spill/v1")
}

#[test]
fn version_1_golden_files_decode_exactly_and_the_encoder_still_writes_them() {
    for ex in examples() {
        let bytes = std::fs::read(dir().join(ex.name)).unwrap();
        let (header, batches) = decode_file(&ex.types, &bytes).unwrap();
        assert_eq!(
            (header.query, header.file, header.columns as usize),
            (ex.query, ex.file, ex.types.len()),
            "{}",
            ex.name
        );
        let mut rows = Vec::new();
        for b in &batches {
            rows.extend(b.rows().unwrap());
        }
        assert_eq!(rows, ex.rows().unwrap(), "{}", ex.name);
        assert_eq!(ex.encode().unwrap(), bytes, "{}", ex.name);
    }
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    std::fs::create_dir_all(dir()).unwrap();
    for ex in examples() {
        std::fs::write(dir().join(ex.name), ex.encode().unwrap()).unwrap();
    }
}
