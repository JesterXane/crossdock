//! The modules' schema files check (ORM 4, JAM-961, decision 13): every CHECK constraint and declared text in
//! `pim.cxs` and `messaging.cxs` binds against the DDL the compiler emits for them.
#![forbid(unsafe_code)]

use orm_query::Item;

const PIM: &str = include_str!("../../../../src/Modules/Crossdock.Pim/pim.cxs");
const MESSAGING: &str = include_str!("../../../../src/Modules/Crossdock.Messaging/messaging.cxs");

/// CrossDB's parser needs up to 4 MiB of stack (wiki CrossDB-CrossQL-Reference, "Stack").
const STACK: usize = 4 << 20;

fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

/// Checks `src`, returning the number of CHECK constraints it holds.
fn checks(file: &str, src: &str) -> usize {
    let checked =
        orm_query::check_source(src.as_bytes()).unwrap_or_else(|r| panic!("{}", r.located(file)));
    for item in &checked.signatures.items {
        if let Item::Check(c) = item {
            assert_eq!(c.ty.name(), "BOOLEAN", "{file}: {}.{}", c.table, c.name);
        }
    }
    checked
        .signatures
        .items
        .iter()
        .filter(|i| matches!(i, Item::Check(_)))
        .count()
}

#[test]
fn pim_checks() {
    on_big_stack(|| assert_eq!(checks("pim.cxs", PIM), 3));
}

#[test]
fn messaging_checks() {
    on_big_stack(|| assert_eq!(checks("messaging.cxs", MESSAGING), 53));
}
