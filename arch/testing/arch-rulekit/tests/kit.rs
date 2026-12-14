//! The kit's own tests: a clean service passes every schema rule, and one break per rule fails with a located
//! message. Each runs in a fresh folder under the system's temporary directory. `boundary` runs on this repository's
//! own services in each service's `tests/rules.rs`, and on a fresh scaffold in CI (ARCH 5, decision 9).
#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const CXD: &str = "format: 1\nkind: service\nname: foo\ncontext: Foo\nowner: crossdock-core\ntier: 3\n\nstores:\n  - relational: foo\n";

const CLEAN: &str = "format 1\n\nschema foo\n\n/// An item.\ntable items {\n  id    text  key\n  name  text\n\n  path by_name (name)\n}\n\nquery item_by_id(id text) = `FROM items |> WHERE id = $id |> SELECT name`\n";

/// A fresh folder holding `service.cxd` and the given files.
fn service(files: &[(&str, &str)]) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "arch-rulekit-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("service.cxd"), CXD).unwrap();
    for (name, text) in files {
        fs::write(dir.join(name), text).unwrap();
    }
    dir
}

#[test]
fn a_clean_service_passes_every_schema_rule() {
    let dir = service(&[("foo.cxs", CLEAN)]);
    assert_eq!(arch_rulekit::check_normalization(&dir), Ok(1));
    assert_eq!(arch_rulekit::check_no_database_code(&dir), Ok(1));
    assert_eq!(arch_rulekit::check_query_plans(&dir), Ok(1));
    arch_rulekit::normalization(dir.to_str().unwrap());
}

#[test]
fn a_non_key_determinant_fails_rule_5_at_its_line() {
    let broken = CLEAN.replace(
        "  name  text\n",
        "  name  text\n  brand_id    text\n  brand_name  text\n\n  fd brand_id -> brand_name\n",
    );
    let dir = service(&[("foo.cxs", &broken)]);
    let e = arch_rulekit::check_normalization(&dir).unwrap_err();
    assert!(
        e.starts_with("foo.cxs:12:3: error[not-bcnf] (rule 5)"),
        "{e}"
    );
    // Rule 6 cannot be judged on a file rule 5 refuses, and says so.
    let e = arch_rulekit::check_no_database_code(&dir).unwrap_err();
    assert!(
        e.contains("rule 5 refusal, so rule 6 cannot be checked"),
        "{e}"
    );
}

#[test]
fn a_policy_outside_its_restricted_language_fails_rule_6() {
    let broken = format!(
        "{CLEAN}\n/// Reads the clock.\nrow_security now on items for read using `CURRENT_DATE IS NOT NULL`\n"
    );
    let dir = service(&[("foo.cxs", &broken)]);
    let e = arch_rulekit::check_no_database_code(&dir).unwrap_err();
    assert!(e.contains("error[policy-restricted] (rule 6)"), "{e}");
    assert_eq!(arch_rulekit::check_normalization(&dir), Ok(1));
}

#[test]
fn a_declared_query_that_needs_a_full_scan_fails_the_query_plan_rule() {
    let broken = CLEAN.replace("WHERE id = $id", "WHERE name <> $id");
    let dir = service(&[("foo.cxs", &broken)]);
    let e = arch_rulekit::check_query_plans(&dir).unwrap_err();
    assert!(e.starts_with("foo.cxs:"), "{e}");
    assert!(
        e.contains("query-scan") || e.contains("CQ-PLAN-0001"),
        "{e}"
    );
}

#[test]
fn schemas_must_match_the_relational_stores() {
    let dir = service(&[]);
    let e = arch_rulekit::check_normalization(&dir).unwrap_err();
    assert!(
        e.contains("'relational: foo' in service.cxd has no schema file foo.cxs"),
        "{e}"
    );

    let dir = service(&[("foo.cxs", CLEAN), ("bar.cxs", CLEAN)]);
    let e = arch_rulekit::check_normalization(&dir).unwrap_err();
    assert!(
        e.contains("bar.cxs is not the schema of a relational store"),
        "{e}"
    );

    let dir = service(&[("foo.cxs", &CLEAN.replace("schema foo", "schema other"))]);
    let e = arch_rulekit::check_normalization(&dir).unwrap_err();
    assert!(
        e.contains("declares schema other, but its store is foo"),
        "{e}"
    );
}

#[test]
#[should_panic(expected = "rule 5 (normalization) failed:\nfoo.cxs:")]
fn the_test_functions_panic_with_the_rule_and_the_location() {
    let dir = service(&[(
        "foo.cxs",
        &CLEAN.replace("  id    text  key\n", "  id    text\n"),
    )]);
    arch_rulekit::normalization(dir.to_str().unwrap());
}
