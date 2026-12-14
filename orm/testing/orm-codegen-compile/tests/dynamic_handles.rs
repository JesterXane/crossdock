//! ORM 4's dynamic builder takes ORM 5's generated handles (JAM-962 decision 11): a query built from handles is the
//! same query as one built from strings, and a handle of the wrong schema is refused like a wrong string.

#![forbid(unsafe_code)]

use orm_codegen_compile::{golden_queries as pim, kinds};
use orm_query::{Cmp, Dir, Dynamic, check_source};

/// Runs `f` on the checked golden `queries-pipe.cxs`, on a thread with the stack CrossDB's parser needs.
fn with_checked(f: impl FnOnce(&orm_query::Checked) + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || {
            let path = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/orm-query/golden/orm-query/v1/queries-pipe.cxs"
            );
            let checked = check_source(&std::fs::read(path).unwrap()).unwrap();
            f(&checked);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn handles_build_the_same_query_as_strings() {
    with_checked(|c| {
        let typed = Dynamic::from(c, pim::item::TABLE)
            .and_then(|d| d.join(pim::item::FK_ITEM_BRAND_ID))
            .and_then(|d| d.filter(pim::item::SKU, Cmp::Eq))
            .and_then(|d| d.order_by(pim::item::NAME, Dir::Asc))
            .and_then(|d| d.select(&[&pim::item::NAME, &pim::brand::NAME, &"item.sku"]))
            .unwrap();
        let strings = Dynamic::from(c, "item")
            .and_then(|d| d.join("fk_item_brand_id"))
            .and_then(|d| d.filter("item.sku", Cmp::Eq))
            .and_then(|d| d.order_by("item.name", Dir::Asc))
            .and_then(|d| d.select(&[&"item.name", &"brand.name", &"item.sku"]))
            .unwrap();
        assert_eq!(typed.text(), strings.text());
        assert_eq!(typed.prepare().unwrap(), strings.prepare().unwrap());
    });
}

#[test]
fn a_handle_of_another_schema_is_refused() {
    with_checked(|c| {
        let e = Dynamic::from(c, kinds::sample::TABLE).unwrap_err();
        assert!(e.message.contains("has no table sample"), "{}", e.message);
    });
}
