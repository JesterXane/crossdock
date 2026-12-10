//! The `orm/` workspace's gates (ORM 1, JAM-958): the real workspace passes, and a crate dependency or an unjustified
//! `unsafe` block is refused.
#![forbid(unsafe_code)]

use crossdb_policy::report::{Report, Rule};
use orm_gates::{
    CLEAN_LIB, JUSTIFIED_LIB, REGISTRY_DEPENDENCY, UNJUSTIFIED_LIB, orm_root, orm_with_probe,
};

fn findings(report: &Report, rule: Rule) -> Vec<String> {
    report
        .of(rule)
        .iter()
        .map(|f| format!("{}: {}", f.file, f.message))
        .collect()
}

#[test]
fn the_real_orm_workspace_passes_every_gate() {
    let report = crossdb_policy::check(&orm_root());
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
    let s = orm_with_probe("orm-gates-registry", REGISTRY_DEPENDENCY, CLEAN_LIB);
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
    let s = orm_with_probe("orm-gates-unsafe", "", UNJUSTIFIED_LIB);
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
    let s = orm_with_probe("orm-gates-justified", "", JUSTIFIED_LIB);
    let report = crossdb_policy::check(&s.path("orm"));
    assert!(report.is_clean(), "{:#?}", report.findings);
}
