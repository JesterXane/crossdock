//! Rule 14: the golden files in `golden/topology/v1/` (wiki ARCH-Topology-Format, "Golden files"). Every
//! `<name>.cxt` has exactly one of `<name>.plans` (the plan of every unit, in the order of `units`, separated by one
//! blank line, with the manifest's folder taken as `/topology`) or `<name>.error` (the error code and position every
//! later reader must report). Committed golden files are frozen by `crossdb-policy formats`.
//!
//! `ARCH_GOLDEN_WRITE=1` writes a missing `.plans` file, or for a file named `bad-*` a missing `.error` file, from
//! the current reader (never overwrites one), for a human to review before committing.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/topology/v1")
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

fn plans(t: &arch_topology::Topology) -> String {
    t.units
        .iter()
        .map(|u| arch_topology::plan_with(t, &u.service, "/topology", '/').unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn version_1_golden_files_give_their_plans_or_error() {
    let dir = dir();
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let mut names: Vec<String> = fs::read_dir(&dir)
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxt").map(str::to_string))
        .collect();
    names.sort();
    let mut codes_seen = BTreeSet::new();
    let (mut ok, mut failed) = (0, 0);
    for name in &names {
        let bytes = fs::read(dir.join(format!("{name}.cxt"))).unwrap();
        let plans_path = dir.join(format!("{name}.plans"));
        let error_path = dir.join(format!("{name}.error"));
        let result = arch_topology::parse(&bytes);
        if write && name.starts_with("bad-") && !plans_path.exists() && !error_path.exists() {
            let e = result.as_ref().expect_err(name);
            fs::write(&error_path, format!("{} {}\n", e.code, e.pos)).unwrap();
        }
        match (plans_path.exists(), error_path.exists()) {
            (true, true) => panic!("{name} has both a .plans and an .error file"),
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
            (has_plans, false) => {
                let t = result.unwrap_or_else(|e| panic!("{name}: {e}"));
                let text = plans(&t);
                if !has_plans && write {
                    fs::write(&plans_path, &text).unwrap();
                } else {
                    assert!(has_plans, "{name} has neither a .plans nor an .error file");
                    assert_eq!(text, read_text(&plans_path), "{name}");
                }
                ok += 1;
            }
        }
    }
    assert!(
        ok >= 5 && failed >= 25,
        "{ok} valid and {failed} invalid files"
    );
    for c in arch_topology::code::MANIFEST {
        if c == arch_topology::code::UNKNOWN_UNIT {
            continue;
        }
        assert!(
            codes_seen.contains(c),
            "no golden file pins the error code {c}"
        );
    }
}

#[test]
fn a_unit_the_manifest_lacks_is_unknown_unit_at_1_1() {
    let t = arch_topology::parse(&fs::read(dir().join("example.cxt")).unwrap()).unwrap();
    let e = arch_topology::plan_with(&t, "billing", "/topology", '/').unwrap_err();
    assert_eq!(
        (e.code, e.pos.to_string().as_str()),
        ("unknown-unit", "1:1")
    );
    assert_eq!(
        e.message,
        "the topology full-split has no unit billing; its units are pim, messaging, orders"
    );
}

#[test]
fn the_crlf_copy_gives_the_same_plans() {
    let lf = arch_topology::parse(&fs::read(dir().join("example.cxt")).unwrap()).unwrap();
    let crlf = arch_topology::parse(&fs::read(dir().join("example-crlf.cxt")).unwrap()).unwrap();
    assert_eq!(plans(&lf), plans(&crlf));
}

#[test]
fn the_wiki_example_is_the_golden_example() {
    let page = read_text(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/wiki/ARCH-Topology-Format.md"),
    );
    let example = read_text(&dir().join("example.cxt"));
    assert!(
        page.contains(&format!("```\n{example}```")),
        "the page's Example differs from example.cxt"
    );
}
