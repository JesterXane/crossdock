//! Rule 14: the golden files in `golden/service-descriptor/v1/` (format 1) and `v3/` (format 3; there is no format 2). Every `<name>.cxd` has exactly one of
//! `<name>.model` (its canonical model, which every later reader must produce) or `<name>.error` (the error code and
//! position every later reader must report). Committed golden files are frozen by `crossdb-policy formats`.
//!
//! `ARCH_GOLDEN_WRITE=1` writes a missing `.model` file, or for a file named `bad-*` a missing `.error` file, from
//! the current parser (never overwrites one), for a human to review before committing.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    version_dir("v1")
}

fn version_dir(v: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("golden/service-descriptor")
        .join(v)
}

/// Expected files are compared with LF line endings, whatever the checkout did to them.
fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

/// Checks every file of one version's directory; returns the valid and invalid counts and the error codes seen.
fn check_dir(dir: &Path) -> (usize, usize, BTreeSet<&'static str>) {
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxd").map(str::to_string))
        .collect();
    names.sort();
    let mut codes_seen = BTreeSet::new();
    let (mut ok, mut failed) = (0, 0);
    for name in &names {
        let bytes = fs::read(dir.join(format!("{name}.cxd"))).unwrap();
        let model_path = dir.join(format!("{name}.model"));
        let error_path = dir.join(format!("{name}.error"));
        let result = arch_descriptor::parse(&bytes);
        if write && name.starts_with("bad-") && !model_path.exists() && !error_path.exists() {
            let e = result.as_ref().expect_err(name);
            fs::write(&error_path, format!("{} {}\n", e.code, e.pos)).unwrap();
        }
        match (model_path.exists(), error_path.exists()) {
            (true, true) => panic!("{name} has both a .model and an .error file"),
            (false, true) => {
                let expected = read_text(&error_path);
                let e = result.expect_err(name);
                assert_eq!(format!("{} {}\n", e.code, e.pos), expected, "{name}: {e}");
                codes_seen.insert(e.code);
                failed += 1;
            }
            (has_model, false) => {
                let d = result.unwrap_or_else(|e| panic!("{name}: {e}"));
                let text = arch_descriptor::canonical(&d);
                if !has_model && write {
                    fs::write(&model_path, &text).unwrap();
                } else {
                    assert!(has_model, "{name} has neither a .model nor an .error file");
                    assert_eq!(text, read_text(&model_path), "{name}");
                }
                ok += 1;
            }
        }
    }
    (ok, failed, codes_seen)
}

#[test]
fn version_1_golden_files_parse_to_their_model_or_error() {
    let (ok, failed, codes_seen) = check_dir(&dir());
    assert!(
        ok >= 8 && failed >= 11,
        "{ok} valid and {failed} invalid files"
    );
    // Every error code of the format is pinned by at least one golden file.
    let all: BTreeSet<&str> = arch_descriptor::code::ALL.into_iter().collect();
    assert_eq!(codes_seen, all);
}

#[test]
fn version_3_golden_files_parse_to_their_model_or_error() {
    let (ok, failed, codes_seen) = check_dir(&version_dir("v3"));
    assert!(
        ok >= 5 && failed >= 20,
        "{ok} valid and {failed} invalid files"
    );
    // The run: section's errors use format 1's codes (wiki "Schema, format 3").
    for code in ["format-version", "unknown-key", "missing-key", "bad-value"] {
        assert!(codes_seen.contains(code), "no v3 golden file pins {code}");
    }
}

#[test]
fn crlf_and_lf_copies_of_the_wiki_example_read_to_the_same_model() {
    let lf = arch_descriptor::parse(&fs::read(dir().join("wiki-example.cxd")).unwrap()).unwrap();
    let crlf =
        arch_descriptor::parse(&fs::read(dir().join("wiki-example-crlf.cxd")).unwrap()).unwrap();
    assert_eq!(lf, crlf);
}

#[test]
fn every_valid_golden_file_round_trips_through_the_writer() {
    for e in fs::read_dir(dir())
        .unwrap()
        .chain(fs::read_dir(version_dir("v3")).unwrap())
    {
        let path = e.unwrap().path();
        if path.extension().and_then(|x| x.to_str()) != Some("cxd") {
            continue;
        }
        let Ok(mut d) = arch_descriptor::parse(&fs::read(&path).unwrap()) else {
            continue;
        };
        let written = arch_descriptor::write(&d);
        let mut again = arch_descriptor::parse(written.as_bytes())
            .unwrap_or_else(|e| panic!("{}: written text fails: {e}\n{written}", path.display()));
        d.clear_positions();
        again.clear_positions();
        assert_eq!(d, again, "{}", path.display());
        // Writing is a fixed point.
        assert_eq!(arch_descriptor::write(&again), written);
    }
}
