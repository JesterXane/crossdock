//! Rule 14: the format-1 golden files in `golden/orm-schema/v1/`. Every `<name>.cxs` has either a `<name>.tree` (the
//! tree every later reader must build, with positions) and a `<name>.print` (its canonical print), or a
//! `<name>.error` (the error code and position every later reader must report). Committed golden files are frozen by
//! `crossdb-policy formats`.
//!
//! `ORM_GOLDEN_WRITE=1` writes missing expected files from the current parser (never overwrites one), for a person to
//! review before committing.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/orm-schema/v1")
}

fn names() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir())
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxs").map(str::to_string))
        .collect();
    names.sort();
    names
}

/// Compares `actual` with the expected file, or writes the file if it is missing and writing is on.
fn expect_file(path: &Path, actual: &str, write: bool, name: &str) {
    if !path.exists() && write {
        fs::write(path, actual).unwrap();
        return;
    }
    let expected =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("{name}: read {}: {e}", path.display()));
    assert_eq!(actual, expected, "{name}: {}", path.display());
}

#[test]
fn version_1_golden_files_read_to_their_tree_and_print_or_their_error() {
    let write = std::env::var_os("ORM_GOLDEN_WRITE").is_some();
    let names = names();
    let (mut ok, mut failed) = (0, 0);
    let mut codes_seen = BTreeSet::new();
    for name in &names {
        let bytes = fs::read(dir().join(format!("{name}.cxs"))).unwrap();
        let error_path = dir().join(format!("{name}.error"));
        let tree_path = dir().join(format!("{name}.tree"));
        match orm_schema::read(&bytes) {
            Err(e) => {
                assert!(
                    !tree_path.exists(),
                    "{name} fails ({e}) but has a .tree file"
                );
                assert!(
                    error_path.exists() || write,
                    "{name} fails with {e} but has no .error file"
                );
                expect_file(&error_path, &format!("{} {}\n", e.code, e.pos), write, name);
                codes_seen.insert(e.code);
                failed += 1;
            }
            Ok(s) => {
                assert!(!error_path.exists(), "{name} reads, but has an .error file");
                expect_file(&tree_path, &orm_schema::dump(&s), write, name);
                expect_file(
                    &dir().join(format!("{name}.print")),
                    &orm_schema::print(&s),
                    write,
                    name,
                );
                ok += 1;
            }
        }
    }
    assert!(
        ok >= 5 && failed >= 40,
        "{ok} valid and {failed} invalid files"
    );
    // Every error code but `too-large`'s file limit is pinned by a golden file; that one is tested in
    // `limits.rs`, so the repo holds no 1 MiB file.
    let all: BTreeSet<&str> = orm_schema::code::ALL.into_iter().collect();
    assert_eq!(codes_seen, all);
}

#[test]
fn every_valid_golden_file_round_trips_through_the_printer() {
    for name in names() {
        let Ok(s) = orm_schema::read(&fs::read(dir().join(format!("{name}.cxs"))).unwrap()) else {
            continue;
        };
        let printed = orm_schema::print(&s);
        let again = orm_schema::read(printed.as_bytes())
            .unwrap_or_else(|e| panic!("{name}: the print fails to read: {e}\n{printed}"));
        assert_eq!(s, again, "{name}: parse(print(x)) != x");
        assert_eq!(
            orm_schema::print(&again),
            printed,
            "{name}: printing is not a fixed point"
        );
    }
}
