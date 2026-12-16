//! Key-value tables through CrossQL (DB 18 decisions 236 and 253 to 256): `CREATE TABLE ... WITH (MODEL =
//! KEY_VALUE)` bound into the catalog, lowered with the IR's `model(key-value)`, and queried with the ordinary forms.
//! A key equality plans as a primary-key seek and a key range as a primary-key range read; the pipe change steps
//! run on the executor's in-memory tables as on any table.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

mod common;

use common::*;
use crossdb_catalog::{Catalog, Name, TableModel};

const SCHEMA: &str = "CREATE TABLE sessions (id TEXT PRIMARY KEY, state TEXT NOT NULL, hits BIGINT) \
                      WITH (MODEL = KEY_VALUE)";

#[test]
fn the_catalog_and_the_ir_carry_the_model() {
    let db = Db::new(SCHEMA);
    let t = db
        .cat
        .table(&Name::new(vec![crossdb_catalog::Ident::new("sessions")]))
        .unwrap();
    assert_eq!(t.model, TableModel::KeyValue);
    let ir = ir_text(
        &db,
        "CREATE TABLE plain (k BIGINT PRIMARY KEY) WITH (MODEL = RELATIONAL)",
    );
    assert!(!ir.contains("model("), "{ir}");
    let ir = ir_text(
        &db,
        "CREATE TABLE cache (k BIGINT PRIMARY KEY, v TEXT) WITH (model = key_value)",
    );
    assert!(ir.contains(" model(key-value)"), "{ir}");
}

#[test]
fn gets_and_key_ranges_read_the_primary_key() {
    let db = Db::new(SCHEMA);
    db.insert(
        "sessions",
        (1..=20)
            .map(|n| vec![t(&format!("s{n:02}")), t("open"), l(n)])
            .collect(),
    );
    let get = "FROM sessions |> WHERE id = 's07' |> SELECT state, hits";
    let plan = plan_ops(&db, get);
    assert!(
        plan.iter().any(|o| o.starts_with("Scan index-seek")),
        "{plan:?}"
    );
    assert_eq!(q(&db, get), vec![vec![t("open"), l(7)]]);
    let range = "FROM sessions |> WHERE id >= 's05' AND id < 's08' |> SELECT hits |> ORDER BY hits";
    let plan = plan_ops(&db, range);
    assert!(
        plan.iter().any(|o| o.starts_with("Scan index-range")),
        "{plan:?}"
    );
    assert_eq!(q(&db, range), vec![vec![l(5)], vec![l(6)], vec![l(7)]]);
}

#[test]
fn inserts_updates_and_deletes_run_as_on_any_table() {
    let db = Db::new(SCHEMA);
    assert_eq!(
        change(
            &db,
            "VALUES ('a', 'open', 1), ('b', 'open', 2) |> INSERT INTO sessions"
        ),
        2
    );
    assert!(try_change(&db, "VALUES ('a', 'dup', 9) |> INSERT INTO sessions").is_err());
    assert_eq!(
        change(
            &db,
            "FROM sessions |> WHERE id = 'a' |> UPDATE SET state = 'closed'"
        ),
        1
    );
    assert_eq!(change(&db, "FROM sessions |> WHERE id = 'b' |> DELETE"), 1);
    assert_eq!(
        q(&db, "FROM sessions |> SELECT id, state, hits"),
        vec![vec![t("a"), t("closed"), l(1)]]
    );
}
