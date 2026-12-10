//! Golden files of `page-row/1`, `data-file/1` and `doublewrite/1` (rule 14): every later reader must decode them
//! to the summaries in [`crossdb_page::golden`], and the writer must still write them byte for byte. To regenerate
//! after an intentional change of the *writer* (never of v1's bytes), run
//! `cargo test -p crossdb-page --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_page::RowPage;
use crossdb_page::golden::{
    build_data_file, build_doublewrite, build_row, data_file_example, doublewrite_example,
    row_examples, summarize_data_file, summarize_doublewrite, summarize_row,
};

fn dir(format: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join(format)
        .join("v1")
}

#[test]
fn version_1_golden_files_decode_exactly_and_the_writer_still_writes_them() {
    for (name, s) in row_examples() {
        let bytes = std::fs::read(dir("page-row").join(name)).unwrap();
        let p = RowPage::open(&bytes[..], s.id, 0).unwrap();
        assert_eq!(summarize_row(&p), s, "{name}");
        assert_eq!(build_row(&s), bytes, "{name}");
    }
    let (name, d) = data_file_example();
    let bytes = std::fs::read(dir("data-file").join(name)).unwrap();
    assert_eq!(summarize_data_file(&bytes, d.class).unwrap(), d);
    assert_eq!(build_data_file(&d), bytes);
    let (name, w) = doublewrite_example();
    let bytes = std::fs::read(dir("doublewrite").join(name)).unwrap();
    assert_eq!(summarize_doublewrite(&bytes).unwrap(), w);
    assert_eq!(build_doublewrite(&w), bytes);
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    for format in ["page-row", "data-file", "doublewrite"] {
        std::fs::create_dir_all(dir(format)).unwrap();
    }
    for (name, s) in row_examples() {
        std::fs::write(dir("page-row").join(name), build_row(&s)).unwrap();
    }
    let (name, d) = data_file_example();
    std::fs::write(dir("data-file").join(name), build_data_file(&d)).unwrap();
    let (name, w) = doublewrite_example();
    std::fs::write(dir("doublewrite").join(name), build_doublewrite(&w)).unwrap();
}
