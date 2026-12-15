//! Rule 14: the format-1 golden files in `golden/idl/v1/` the format-2 ones (streams, ARCH 7) in `golden/idl/v2/` and the format-3
//! ones (`@batch`, ARCH 8) in `golden/idl/v3/`. Every `<name>.cxi` has exactly one of `<name>.model` (the
//! canonical model of its package, which every later reader must produce) or `<name>.error` (the error code and
//! position every later reader must report). A golden file's `use` is read from `<package>.cxi` beside it. The
//! generated code of each valid file is checked by `arch-idlgen`'s golden test. Committed golden files are frozen by
//! `crossdb-policy formats`.
//!
//! `ARCH_GOLDEN_WRITE=1` writes a missing `.model` or `.error` file from the current reader (never overwrites one),
//! for a human to review before committing.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    version_dir(1)
}

fn version_dir(v: u32) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("golden/idl/v{v}"))
}

/// Expected files are compared with LF line endings, whatever the checkout did to them.
fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

fn cases(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxi").map(str::to_string))
        .collect();
    names.sort();
    names
}

/// Reads every case of one golden directory against its expected file. Returns the counts of valid and invalid
/// cases and the error codes seen.
fn run(dir: &Path) -> (usize, usize, BTreeSet<&'static str>) {
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let names = cases(dir);
    let mut codes_seen = BTreeSet::new();
    let (mut ok, mut failed) = (0, 0);
    for name in &names {
        let model_path = dir.join(format!("{name}.model"));
        let error_path = dir.join(format!("{name}.error"));
        let result = arch_idl::read_case(dir, name);
        match (model_path.exists(), error_path.exists()) {
            (true, true) => panic!("{name} has both a .model and an .error file"),
            (has_model, false) if result.is_ok() => {
                let model = result.unwrap();
                let text = arch_idl::canonical(&model, &model.files[0]);
                if !has_model && write {
                    fs::write(&model_path, &text).unwrap();
                } else {
                    assert!(has_model, "{name} reads cleanly but has no .model file");
                    assert_eq!(text, read_text(&model_path), "{name}");
                }
                ok += 1;
            }
            (false, has_error) => {
                let e = match result {
                    Err(arch_idl::LoadError::Idl(path, e)) => {
                        assert_eq!(
                            path.file_stem().unwrap().to_string_lossy(),
                            name.as_str(),
                            "{name}: the error is in another file: {e}"
                        );
                        e
                    }
                    Err(other) => panic!("{name}: {other}"),
                    Ok(_) => panic!("{name} has an .error file but reads cleanly"),
                };
                let line = format!("{} {}\n", e.code, e.pos);
                if !has_error && write {
                    fs::write(&error_path, &line).unwrap();
                } else {
                    assert!(has_error, "{name} fails ({e}) but has no .error file");
                    assert_eq!(line, read_text(&error_path), "{name}: {e}");
                }
                codes_seen.insert(e.code);
                failed += 1;
            }
            (true, false) => panic!(
                "{name} has a .model file but fails: {}",
                result.unwrap_err()
            ),
        }
    }
    (ok, failed, codes_seen)
}

#[test]
fn version_1_golden_files_read_to_their_model_or_error() {
    let (ok, failed, codes_seen) = run(&dir());
    assert!(
        ok >= 6 && failed >= 40,
        "{ok} valid and {failed} invalid files"
    );
    // Every error code of format 1 is pinned by at least one format-1 golden file.
    let all: BTreeSet<&str> = arch_idl::code::ALL
        .into_iter()
        .filter(|c| *c != arch_idl::code::BAD_STREAM)
        .collect();
    assert_eq!(codes_seen, all);
}

/// Format 2 (ARCH 7, streams): its cases, and every `bad-stream` rule, pinned in `golden/idl/v2/`. Format-1 files
/// are still read by the test above.
#[test]
fn version_2_golden_files_read_to_their_model_or_error() {
    let (ok, failed, codes_seen) = run(&version_dir(2));
    assert!(
        ok >= 2 && failed >= 8,
        "{ok} valid and {failed} invalid files"
    );
    assert!(
        codes_seen.contains(arch_idl::code::BAD_STREAM),
        "{codes_seen:?}"
    );
}

/// Format 3 (ARCH 8, `@batch`): its cases pinned in `golden/idl/v3/`. Format-1 and format-2 files are still read by
/// the tests above.
#[test]
fn version_3_golden_files_read_to_their_model_or_error() {
    let (ok, failed, codes_seen) = run(&version_dir(3));
    assert!(
        ok >= 1 && failed >= 4,
        "{ok} valid and {failed} invalid files"
    );
    assert!(
        codes_seen.contains(arch_idl::code::BAD_ANNOTATION),
        "{codes_seen:?}"
    );
}

#[test]
fn crlf_and_lf_copies_of_the_sample_read_to_the_same_model() {
    let lf = arch_idl::read_case(&dir(), "sample").unwrap();
    let crlf = arch_idl::read_case(&dir(), "sample-crlf").unwrap();
    assert_eq!(
        arch_idl::canonical(&lf, &lf.files[0]),
        arch_idl::canonical(&crlf, &crlf.files[0])
    );
}

#[test]
fn the_wiki_example_is_a_golden_file() {
    let page = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/wiki/ARCH-Contract-IDL-Format.md"),
    )
    .expect("the wiki page")
    .replace("\r\n", "\n");
    let start = page
        .find("## Example\n\n```\n")
        .expect("the Example section")
        + "## Example\n\n```\n".len();
    let len = page[start..].find("```").expect("the end of the example");
    assert_eq!(
        &page[start..start + len],
        read_text(&dir().join("wiki-example.cxi"))
    );
}

#[test]
fn a_contracts_folder_needs_each_file_named_after_its_package() {
    let tmp = std::env::temp_dir().join(format!("arch-idl-contracts-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    fs::copy(dir().join("minimal.cxi"), tmp.join("other.cxi")).unwrap();
    let e = arch_idl::read_contracts(&tmp).unwrap_err();
    assert!(
        matches!(&e, arch_idl::LoadError::Idl(_, e) if e.code == arch_idl::code::DUPLICATE_NAME),
        "{e}"
    );
    fs::rename(tmp.join("other.cxi"), tmp.join("minimal.cxi")).unwrap();
    let (model, paths) = arch_idl::read_contracts(&tmp).unwrap();
    assert_eq!((model.files.len(), paths.len()), (1, 1));
    // A missing folder is an empty set.
    let (none, _) = arch_idl::read_contracts(&tmp.join("absent")).unwrap();
    assert!(none.files.is_empty());
    let _ = fs::remove_dir_all(&tmp);
}
