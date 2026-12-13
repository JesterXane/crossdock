//! Rule 14: the golden files in `golden/problem-catalog/v1/` (wiki ARCH-Problem-Catalog-Format, "Golden files").
//! Every `<name>.cxp` has exactly one of `<name>.rs` (the Rust `generate` writes for it, which every later reader
//! must produce) or `<name>.error` (the error code and position every later reader must report). Committed golden
//! files are frozen by `crossdb-policy formats`.
//!
//! `ARCH_GOLDEN_WRITE=1` writes a missing `.rs` file, or for a file named `bad-*` a missing `.error` file, from the
//! current reader (never overwrites one), for a human to review before committing.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/problem-catalog/v1")
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn version_1_golden_files_generate_their_rust_or_error() {
    let dir = dir();
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let mut names: Vec<String> = fs::read_dir(&dir)
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxp").map(str::to_string))
        .collect();
    names.sort();
    let mut codes_seen = BTreeSet::new();
    let (mut ok, mut failed) = (0, 0);
    for name in &names {
        let bytes = fs::read(dir.join(format!("{name}.cxp"))).unwrap();
        let rs_path = dir.join(format!("{name}.rs"));
        let error_path = dir.join(format!("{name}.error"));
        let result = arch_problems::parse(&bytes);
        if write && name.starts_with("bad-") && !rs_path.exists() && !error_path.exists() {
            let e = result.as_ref().expect_err(name);
            fs::write(&error_path, format!("{} {}\n", e.code, e.pos)).unwrap();
        }
        match (rs_path.exists(), error_path.exists()) {
            (true, true) => panic!("{name} has both a .rs and an .error file"),
            (false, true) => {
                let e = result.expect_err(name);
                assert_eq!(
                    format!("{} {}\n", e.code, e.pos),
                    read_text(&error_path),
                    "{name}: {e}"
                );
                codes_seen.insert(e.code);
                failed += 1;
            }
            (has_rs, false) => {
                let c = result.unwrap_or_else(|e| panic!("{name}: {e}"));
                let text = arch_problems::generate(&c);
                if !has_rs && write {
                    fs::write(&rs_path, &text).unwrap();
                } else {
                    assert!(has_rs, "{name} has neither a .rs nor an .error file");
                    assert_eq!(text, read_text(&rs_path), "{name}");
                }
                ok += 1;
            }
        }
    }
    assert!(
        ok >= 5 && failed >= 20,
        "{ok} valid and {failed} invalid files"
    );
    for c in arch_problems::code::ALL {
        assert!(
            codes_seen.contains(c),
            "no golden file pins the error code {c}"
        );
    }
}

#[test]
fn the_crlf_copy_generates_the_same_rust() {
    let lf = arch_problems::parse(&fs::read(dir().join("example.cxp")).unwrap()).unwrap();
    let crlf = arch_problems::parse(&fs::read(dir().join("example-crlf.cxp")).unwrap()).unwrap();
    assert_eq!(arch_problems::generate(&lf), arch_problems::generate(&crlf));
}

#[test]
fn the_wiki_example_is_the_golden_example() {
    let page = read_text(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/wiki/ARCH-Problem-Catalog-Format.md"),
    );
    let example = read_text(&dir().join("example.cxp"));
    assert!(
        page.contains(&format!("```\n{example}```")),
        "the page's Example differs from example.cxp"
    );
    let generated = arch_problems::generate(&arch_problems::parse(example.as_bytes()).unwrap());
    let first = generated
        .lines()
        .skip(1)
        .take(6)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        page.contains(&first),
        "the page's Generated Rust differs:\n{first}"
    );
}
