//! Every declared query path of the Messaging schema is an index access under `SCAN POLICY FORBID`, and removing
//! a path's index makes its lookup a refused full scan (DB 46, JAM-773, decision 11).

#![forbid(unsafe_code)]

use orm_compile::model::IndexKind;
use orm_plan_paths::{catalog, compile, plan_paths};

const FILE: &str = "../../../src/Modules/Crossdock.Messaging/messaging.cxs";

fn source() -> Vec<u8> {
    std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(FILE)).unwrap()
}

#[test]
fn every_declared_path_is_an_index_access() {
    let model = compile(FILE, &source());
    let ddl = orm_compile::ddl::emit(&model);
    let plans = plan_paths(&model, &catalog(&ddl));
    let declared: usize = model.tables.iter().map(|t| t.paths.len()).sum();
    assert_eq!(plans.len(), declared);
    assert!(declared >= 100, "{declared} paths");
    let bad: Vec<_> = plans.iter().filter(|p| p.outcome.is_err()).collect();
    assert!(
        bad.is_empty(),
        "{} of {declared} paths aren't index accesses: {bad:#?}",
        bad.len()
    );
}

#[test]
fn removing_a_paths_index_refuses_its_lookup() {
    let model = compile(FILE, &source());
    let ddl = orm_compile::ddl::emit(&model);
    // The first index the compiler derived for a path alone: no key or foreign key covers its columns.
    let (table, ix) = model
        .tables
        .iter()
        .find_map(|t| {
            t.indexes
                .iter()
                .find(|ix| ix.kind == IndexKind::Path)
                .map(|ix| (t, ix))
        })
        .expect("a path index");
    let line = ddl
        .lines()
        .find(|l| l.starts_with(&format!("CREATE INDEX {} ", ix.name)))
        .unwrap_or_else(|| panic!("no CREATE INDEX {}", ix.name));
    let without = ddl.replace(&format!("{line}\n"), "");
    let plans = plan_paths(&model, &catalog(&without));
    let path = table
        .paths
        .iter()
        .find(|p| p.columns == ix.columns)
        .expect("the index's path");
    let name = format!("{}.{}", table.name, path.name);
    let p = plans.iter().find(|p| p.path == name).unwrap();
    let e = p.outcome.as_ref().unwrap_err();
    assert!(e.starts_with("CQ-PLAN-0001: "), "{name}: {e}");
    assert!(e.contains(&format!("messaging.{}", table.name)), "{e}");
    // Every other path still has its index.
    assert!(
        plans
            .iter()
            .filter(|q| q.path != name)
            .all(|q| q.outcome.is_ok())
    );
}
