//! Golden files of `bench-result/1` and `bench-accepts/1` (rule 14; wiki: CrossDB-Bench-Result-Format): every later
//! version of the parser must read them, and version 1's writer reproduces them byte for byte. crossdb-golden checks
//! them too. To regenerate after an intentional change of the *examples* (never of v1's syntax), run
//! `cargo test -p crossdb-bench --test golden -- --ignored write_golden_files`, delete the
//! changed files' lines from `DIGESTS`, run `cargo run -p crossdb-policy -- formats --write-digests`, and review the
//! diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_bench::harness::results::{
    Accepts, RunFile, example_accepts, example_minimal_run, example_run,
};

fn dir(kind: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join(kind)
        .join("v1")
}

fn read(kind: &str, name: &str) -> String {
    let bytes = std::fs::read(dir(kind).join(name)).unwrap();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn version_1_run_files_parse_to_the_examples_and_write_back_exactly() {
    for (name, expected) in [
        ("full.txt", example_run()),
        ("minimal.txt", example_minimal_run()),
    ] {
        let text = read("bench-result", name);
        let parsed = RunFile::parse(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(parsed, expected, "{name}");
        assert_eq!(parsed.write(), text, "{name}");
    }
}

#[test]
fn version_1_ledgers_parse_to_the_examples_and_write_back_exactly() {
    for (name, expected) in [
        ("empty.txt", Accepts::default()),
        ("entries.txt", example_accepts()),
    ] {
        let text = read("bench-accepts", name);
        let parsed = Accepts::parse(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(parsed, expected, "{name}");
        assert_eq!(parsed.write(), text, "{name}");
    }
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    let files: [(&str, &str, String); 4] = [
        ("bench-result", "full.txt", example_run().write()),
        ("bench-result", "minimal.txt", example_minimal_run().write()),
        ("bench-accepts", "empty.txt", Accepts::default().write()),
        ("bench-accepts", "entries.txt", example_accepts().write()),
    ];
    for (kind, name, text) in files {
        std::fs::create_dir_all(dir(kind)).unwrap();
        std::fs::write(dir(kind).join(name), text).unwrap();
    }
}
