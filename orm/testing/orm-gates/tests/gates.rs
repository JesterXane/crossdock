//! The `orm/` workspace's gates (ORM 1, JAM-958): the real workspace passes, and a crate dependency or an unjustified
//! `unsafe` block is refused.
#![forbid(unsafe_code)]

use crossdb_policy::report::{Report, Rule};
use crossdb_policy::scratch::Scratch;
use std::fs;

/// A throwaway copy of `orm/`'s configuration: its real root `Cargo.toml`, an empty stand-in for the `crossdb/`
/// sibling it names in `path-workspaces`, and one member crate `probe` (layer `test`) with the given extra
/// manifest text and `lib.rs`.
fn orm_with_probe(label: &str, manifest_extra: &str, lib_rs: &str) -> Scratch {
    let s = Scratch::empty(label).unwrap();
    let root = fs::read_to_string(orm_gates::orm_root().join("Cargo.toml")).unwrap();
    s.write(
        "orm/Cargo.toml",
        &root.replace("members = [\"testing/*\"]", "members = [\"probe\"]"),
    );
    s.write(
        "orm/Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"probe\"\nversion = \"0.1.0\"\n",
    );
    s.write("orm/probe/Cargo.toml", &format!(
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.policy]\nlayer = \"test\"\n{manifest_extra}"
    ));
    s.write("orm/probe/src/lib.rs", lib_rs);
    s.write(
        "crossdb/Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = []\n",
    );
    s.write("crossdb/Cargo.lock", "version = 4\n");
    s
}

fn findings(report: &Report, rule: Rule) -> Vec<String> {
    report
        .of(rule)
        .iter()
        .map(|f| format!("{}: {}", f.file, f.message))
        .collect()
}

const CLEAN_LIB: &str = "//! A probe.\n#![forbid(unsafe_code)]\n";

#[test]
fn the_real_orm_workspace_passes_every_gate() {
    let report = crossdb_policy::check(&orm_gates::orm_root());
    assert!(report.is_clean(), "{:#?}", report.findings);
    assert!(report.crates >= 1);
}

#[test]
fn the_throwaway_copy_passes_before_any_breach() {
    let s = orm_with_probe("orm-gates-clean", "", CLEAN_LIB);
    let report = crossdb_policy::check(&s.path("orm"));
    assert!(report.is_clean(), "{:#?}", report.findings);
}

#[test]
fn a_crates_io_dependency_is_refused() {
    let s = orm_with_probe(
        "orm-gates-registry",
        "\n[dependencies]\nserde = \"1.0\"\n",
        CLEAN_LIB,
    );
    let report = crossdb_policy::check(&s.path("orm"));
    let f = findings(&report, Rule::StdOnly);
    assert!(
        f.iter().any(|m| m.contains("probe/Cargo.toml")
            && m.contains("serde")
            && m.contains("Rule 12")),
        "{f:#?}"
    );
}

#[test]
fn an_unsafe_block_without_a_safety_comment_is_refused() {
    let lib = "//! A probe.\n\npub fn first(v: &[u8]) -> u8 {\n    unsafe { *v.as_ptr() }\n}\n";
    let s = orm_with_probe("orm-gates-unsafe", "", lib);
    let report = crossdb_policy::check(&s.path("orm"));
    let f = findings(&report, Rule::Safety);
    assert!(
        f.iter()
            .any(|m| m.contains("probe/src/lib.rs") && m.contains("SAFETY")),
        "{f:#?}"
    );
}

#[test]
fn the_same_block_with_its_safety_comment_passes() {
    // What makes the block above a breach is the missing justification, not `unsafe` itself.
    let lib = "//! A probe.\n\npub fn first(v: &[u8]) -> u8 {\n    assert!(!v.is_empty());\n    // SAFETY: `v` is not empty, so its first element is in bounds and initialized.\n    unsafe { *v.as_ptr() }\n}\n";
    let s = orm_with_probe("orm-gates-justified", "", lib);
    let report = crossdb_policy::check(&s.path("orm"));
    assert!(report.is_clean(), "{:#?}", report.findings);
}
