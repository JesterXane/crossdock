//! Rule 14: the shared vectors in `golden/registry-vectors/v1/` (wiki ARCH-Registry-Format, "Shared vectors,
//! format 1"). Every `*.vectors` file runs to its expected lines; `example.vectors` is the page's example.
//!
//! `ARCH_GOLDEN_WRITE=1` fills a file that has no expected lines yet, for a human to review before committing.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/registry-vectors/v1")
}

#[test]
fn every_vector_file_gives_its_lines() {
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let mut names: Vec<PathBuf> = fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "vectors"))
        .collect();
    names.sort();
    assert!(names.len() >= 8, "{} vector files", names.len());
    for p in names {
        let text = fs::read_to_string(&p).unwrap();
        if write && let Ok(filled) = arch_registry::vectors::fill(&text) {
            fs::write(&p, filled).unwrap();
            continue;
        }
        if let Err(e) = arch_registry::vectors::check(&text) {
            panic!("{}: {e}", p.display());
        }
    }
}

#[test]
fn the_wiki_example_is_the_golden_example() {
    let page = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/wiki/ARCH-Registry-Format.md"),
    )
    .unwrap()
    .replace("\r\n", "\n");
    let example = fs::read_to_string(dir().join("example.vectors")).unwrap();
    assert!(
        page.contains(&format!("```\n{example}```")),
        "the page's example differs from example.vectors"
    );
}

#[test]
fn a_file_that_breaks_the_grammar_is_an_error_with_its_line() {
    for (text, line) in [
        ("registry-vectors: 2\n", 1),
        ("registry-vectors: 1\nnodes: 17\n", 2),
        ("registry-vectors: 1\nnodes: 1\nseed: 1\nset lease 1\n", 4),
        (
            "registry-vectors: 1\nnodes: 1\nseed: 1\n5 tick\n4 tick\n",
            5,
        ),
        (
            "registry-vectors: 1\nnodes: 1\nseed: 1\n0 n2 renew a 1 1\n",
            4,
        ),
        (
            "registry-vectors: 1\nnodes: 1\nseed: 1\n0 n1 register a 1 1 OUT_OF_SERVICE\n",
            4,
        ),
        ("registry-vectors: 1\nnodes: 1\nseed: 1\n  n1 ok true\n", 4),
    ] {
        let e = arch_registry::vectors::parse(text).unwrap_err();
        assert_eq!(e.line, line, "{text:?}: {e}");
    }
}

#[test]
fn the_digest_of_an_empty_registry_is_xxh3_of_nothing() {
    assert_eq!(
        arch_registry::digest::show(arch_registry::digest::digest([])),
        "0x2d06800538d394c2"
    );
}

#[test]
fn uuids_print_and_parse_and_v7_sets_its_version_and_variant() {
    let u = arch_registry::Uuid::vector(1);
    assert_eq!(u.to_string(), "00000000-0000-7000-8000-000000000001");
    assert_eq!(arch_registry::Uuid::parse(&u.to_string()), Some(u));
    assert_eq!(u.vector_number(), Some(1));
    let v = arch_registry::Uuid::v7(0x0123_4567_89ab, [0xff; 10]);
    assert_eq!(v.to_string(), "01234567-89ab-7fff-bfff-ffffffffffff");
    assert!(arch_registry::Uuid::v7(2, [0; 10]) > arch_registry::Uuid::v7(1, [0xff; 10]));
}

#[test]
fn a_client_starts_at_its_hashed_node_and_fails_over_in_order() {
    let mut c = arch_registry::NodeChoice::new("pim@127.0.0.1:8101", 3);
    let start = c.current();
    assert_eq!(start as u64, crossdb_prims_xxh3("pim@127.0.0.1:8101") % 3);
    assert_eq!(c.failed(), (start + 1) % 3);
    assert_eq!(c.failed(), (start + 2) % 3);
    assert_eq!(c.failed(), start);
}

fn crossdb_prims_xxh3(s: &str) -> u64 {
    arch_registry::client::xxh3(s.as_bytes())
}
