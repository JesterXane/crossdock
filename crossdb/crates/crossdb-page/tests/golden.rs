//! Golden files of `page-row/1`, `page-btree/1`, `page-alloc/1`, `page-locator/1`, `page-anchor/1`, `page-doc/1`, `page-csr/1`, `data-file/1` and `doublewrite/1` (rule 14): every later reader must decode them
//! to the summaries in [`crossdb_page::golden`], and the writer must still write them byte for byte. To regenerate
//! after an intentional change of the *writer* (never of v1's bytes), run
//! `cargo test -p crossdb-page --test golden -- --ignored write_golden_files` and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_prims::xxhash::xxh64;

use crossdb_page::anchor::anchor_id;
use crossdb_page::golden::{
    alloc_examples, anchor_examples, btree_compressed_examples, btree_examples, build_alloc,
    build_anchor, build_btree, build_compressed_btree, build_csr, build_data_file, build_doc,
    build_doublewrite, build_locator, build_row, csr_examples, data_file_example, doc_examples,
    doublewrite_example, locator_examples, row_examples, summarize_alloc, summarize_anchor,
    summarize_btree, summarize_compressed_btree, summarize_csr, summarize_data_file, summarize_doc,
    summarize_doublewrite, summarize_locator, summarize_row,
};
use crossdb_page::{AllocPage, AnchorPage, BtreePage, CsrPage, DocPage, LocatorPage, RowPage};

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
    for (name, s) in btree_examples() {
        let bytes = std::fs::read(dir("page-btree").join(name)).unwrap();
        let p = BtreePage::open(&bytes[..], s.id, 0).unwrap();
        assert_eq!(summarize_btree(&p), s, "{name}");
        assert_eq!(build_btree(&s), bytes, "{name}");
    }
    for (name, s) in btree_compressed_examples() {
        let bytes = std::fs::read(dir("page-btree").join(name)).unwrap();
        let p = BtreePage::open(&bytes[..], s.leaf.id, 0).unwrap();
        assert_eq!(summarize_compressed_btree(&p), s, "{name}");
        assert_eq!(build_compressed_btree(&s), bytes, "{name}");
    }
    for (name, s) in alloc_examples() {
        let bytes = std::fs::read(dir("page-alloc").join(name)).unwrap();
        let p = AllocPage::open(&bytes[..], s.id, 0).unwrap();
        assert_eq!(summarize_alloc(&p), s, "{name}");
        assert_eq!(build_alloc(&s), bytes, "{name}");
    }
    for (name, s) in locator_examples() {
        let bytes = std::fs::read(dir("page-locator").join(name)).unwrap();
        let p = LocatorPage::open(&bytes[..], s.id, 0).unwrap();
        assert_eq!(summarize_locator(&p), s, "{name}");
        assert_eq!(build_locator(&s), bytes, "{name}");
    }
    for (name, s) in anchor_examples() {
        let bytes = std::fs::read(dir("page-anchor").join(name)).unwrap();
        let p = AnchorPage::open(&bytes[..], anchor_id(), 0).unwrap();
        assert_eq!(summarize_anchor(&p), s, "{name}");
        assert_eq!(build_anchor(&s), bytes, "{name}");
    }
    for (name, s) in doc_examples() {
        let bytes = std::fs::read(dir("page-doc").join(name)).unwrap();
        let p = DocPage::open(&bytes[..], s.id, 0).unwrap();
        assert_eq!(summarize_doc(&p), s, "{name}");
        assert_eq!(build_doc(&s), bytes, "{name}");
    }
    for (name, s) in csr_examples() {
        let bytes = std::fs::read(dir("page-csr").join(name)).unwrap();
        let p = CsrPage::open(&bytes[..], s.id, 0).unwrap();
        assert_eq!(summarize_csr(&p), s, "{name}");
        assert_eq!(build_csr(&s), bytes, "{name}");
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

/// Writes the `page-btree/1`, `page-alloc/1`, `page-locator/1`, `page-anchor/1`, `page-doc/1` and `page-csr/1` files that are missing, never overwriting one (wiki: "Golden files"). Run with
/// `CROSSDB_WRITE_GOLDEN=1`.
#[test]
fn write_missing_new_golden_files() {
    if std::env::var_os("CROSSDB_WRITE_GOLDEN").is_none() {
        return;
    }
    let btree: Vec<_> = btree_examples()
        .into_iter()
        .map(|(n, s)| (n, build_btree(&s)))
        .chain(
            btree_compressed_examples()
                .into_iter()
                .map(|(n, s)| (n, build_compressed_btree(&s))),
        )
        .collect();
    let alloc: Vec<_> = alloc_examples()
        .into_iter()
        .map(|(n, s)| (n, build_alloc(&s)))
        .collect();
    let locator: Vec<_> = locator_examples()
        .into_iter()
        .map(|(n, s)| (n, build_locator(&s)))
        .collect();
    let anchor: Vec<_> = anchor_examples()
        .into_iter()
        .map(|(n, s)| (n, build_anchor(&s)))
        .collect();
    let doc: Vec<_> = doc_examples()
        .into_iter()
        .map(|(n, s)| (n, build_doc(&s)))
        .collect();
    for (format, files) in [
        ("page-btree", btree),
        ("page-alloc", alloc),
        ("page-locator", locator),
        ("page-anchor", anchor),
        ("page-doc", doc),
        (
            "page-csr",
            csr_examples()
                .into_iter()
                .map(|(n, s)| (n, build_csr(&s)))
                .collect(),
        ),
    ] {
        let d = dir(format);
        std::fs::create_dir_all(&d).unwrap();
        let mut digests = std::fs::read_to_string(d.join("DIGESTS")).unwrap_or_default();
        for (name, bytes) in files {
            let path = d.join(name);
            if !path.exists() {
                std::fs::write(path, &bytes).unwrap();
                digests.push_str(&format!(
                    "{name} len={} xxh64={:016x}\n",
                    bytes.len(),
                    xxh64(&bytes, 0)
                ));
            }
        }
        std::fs::write(d.join("DIGESTS"), digests).unwrap();
    }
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
