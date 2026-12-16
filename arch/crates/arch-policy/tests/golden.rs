//! Rule 14: the golden files in `golden/resilience-policy/v1/` (wiki ARCH-Resilience-Policy-Format, "Golden files").
//! Every `<name>.cxr` has exactly one of `<name>.expected` (the catalog's fixed text form, [`arch_policy::print`],
//! which every later reader must produce) or `<name>.error` (the error code and position every later reader must
//! report). Committed golden files are frozen by `crossdb-policy formats`.
//!
//! `ARCH_GOLDEN_WRITE=1` writes a missing `.expected` file, or for a file named `bad-*` a missing `.error` file, from
//! the current reader (never overwrites one), for a human to review before committing.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/resilience-policy/v1")
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn version_1_golden_files_print_their_policies_or_error() {
    let dir = dir();
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let mut names: Vec<String> = fs::read_dir(&dir)
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxr").map(str::to_string))
        .collect();
    names.sort();
    let mut codes_seen = BTreeSet::new();
    let (mut ok, mut failed) = (0, 0);
    for name in &names {
        let bytes = fs::read(dir.join(format!("{name}.cxr"))).unwrap();
        let expected_path = dir.join(format!("{name}.expected"));
        let error_path = dir.join(format!("{name}.error"));
        let result = arch_policy::parse(&bytes);
        if write && name.starts_with("bad-") && !expected_path.exists() && !error_path.exists() {
            let e = result.as_ref().expect_err(name);
            fs::write(&error_path, format!("{} {}\n", e.code, e.pos)).unwrap();
        }
        match (expected_path.exists(), error_path.exists()) {
            (true, true) => panic!("{name} has both an .expected and an .error file"),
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
            (has, false) => {
                assert!(
                    !name.starts_with("bad-"),
                    "{name} is named bad- but has no .error file"
                );
                let c = result.unwrap_or_else(|e| panic!("{name}: {e}"));
                let text = arch_policy::print(&c);
                if !has && write {
                    fs::write(&expected_path, &text).unwrap();
                } else {
                    assert!(has, "{name} has neither an .expected nor an .error file");
                    assert_eq!(text, read_text(&expected_path), "{name}");
                }
                ok += 1;
            }
        }
    }
    assert!(
        ok >= 5 && failed >= 25,
        "{ok} valid and {failed} invalid files"
    );
    for c in arch_policy::code::ALL {
        assert!(
            codes_seen.contains(c),
            "no golden file pins the error code {c}"
        );
    }
}

#[test]
fn the_crlf_copy_prints_the_same() {
    let lf = arch_policy::parse(&fs::read(dir().join("example.cxr")).unwrap()).unwrap();
    let crlf = arch_policy::parse(&fs::read(dir().join("example-crlf.cxr")).unwrap()).unwrap();
    assert_eq!(arch_policy::print(&lf), arch_policy::print(&crlf));
}

const REPO_CATALOG_NOTE: &str = "The Example above is the golden file `example.cxr`, frozen by rule 14. The repo's own catalog, `contracts/policies.cxr`, has grown since: ARCH 11 (JAM-678, decision 38) added `registry`. Its current text, which a test keeps equal to the file:";

#[test]
fn the_wiki_shows_the_golden_example_and_the_repo_catalog() {
    let page = read_text(&repo().join("docs/wiki/ARCH-Resilience-Policy-Format.md"));
    let example = read_text(&dir().join("example.cxr"));
    assert!(
        page.contains(&format!("### Example\n\n```\n{example}```")),
        "the page's Example differs from example.cxr"
    );
    // The Example is frozen (rule 14); the repo's catalog has its own section, which must equal the file (ARCH 11).
    let catalog = read_text(&repo().join(arch_policy::CATALOG_PATH));
    arch_policy::parse(catalog.as_bytes()).expect("contracts/policies.cxr parses");
    assert!(
        page.contains(&format!(
            "### The repo's catalog\n\n{}\n\n```\n{catalog}```",
            REPO_CATALOG_NOTE
        )),
        "the page's \"The repo's catalog\" differs from contracts/policies.cxr; update both"
    );
}
