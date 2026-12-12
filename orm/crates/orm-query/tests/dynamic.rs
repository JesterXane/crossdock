//! The dynamic builder (wiki ORM-Schema-Format, "Dynamic queries"; decisions 11, 24 and 30), over the golden file
//! `queries.cxs`: brand, unit and item, with item.brand_id -> brand.id.
#![forbid(unsafe_code)]

use orm_query::dynamic::{Cmp, Dir, Dynamic};
use orm_query::{Checked, Rows, StatementKind, code, dump};

const FILE: &str = include_str!("../golden/orm-query/v1/queries.cxs");

fn on_big_stack(f: impl FnOnce(&Checked) + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || {
            let checked = orm_query::check_source(FILE.as_bytes()).unwrap();
            f(&checked)
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn the_wiki_example_prepares_to_a_signature() {
    on_big_stack(|c| {
        let q = Dynamic::from(c, "item")
            .unwrap()
            .join("fk_item_brand_id")
            .unwrap()
            .filter("brand.name", Cmp::Eq)
            .unwrap()
            .filter("item.discontinued_on", Cmp::IsNull)
            .unwrap()
            .order_by("item.sku", Dir::Asc)
            .unwrap()
            .limit(50)
            .returns_entity();
        assert_eq!(
            q.text(),
            "FROM item\n\
             |> JOIN brand ON brand.id = item.brand_id\n\
             |> WHERE brand.name = $p1 AND item.discontinued_on IS NULL\n\
             |> ORDER BY item.sku ASC\n\
             |> LIMIT 50\n\
             |> SELECT item.id, item.sku, item.name, item.brand_id, item.discontinued_on"
        );
        let sig = q.prepare().unwrap();
        assert_eq!(sig.name, "dynamic");
        assert_eq!(sig.statement, StatementKind::Query);
        assert_eq!(sig.rows, Rows::Entity("item".into()));
        assert_eq!(sig.params.len(), 1);
        assert_eq!(sig.params[0].name, "p1");
        assert_eq!(sig.params[0].ty.name(), "TEXT");
        assert!(!sig.params[0].nullable);
        assert_eq!(sig.columns.len(), 5);
        let reads: Vec<_> = sig
            .reads
            .iter()
            .map(|r| format!("{} {} {:?} {:?}", r.table, r.access, r.index, r.columns))
            .collect();
        // Both reads seek an index: item by its foreign key's index, brand by its unique name.
        assert_eq!(
            reads,
            [
                "item index-seek Some(\"ix_item_fk_brand_id\") [\"brand_id\"]",
                "brand index-seek Some(\"ix_brand_uq_name\") [\"name\"]",
            ]
        );
        assert!(sig.run.starts_with("FROM pim.item\n|> JOIN pim.brand ON"));
    });
}

#[test]
fn select_lists_columns_and_numbers_parameters_in_filter_order() {
    on_big_stack(|c| {
        let sig = Dynamic::from(c, "item")
            .unwrap()
            .filter("item.sku", Cmp::Eq)
            .unwrap()
            .filter("item.discontinued_on", Cmp::GtEq)
            .unwrap()
            .select(&[&"item.sku", &"item.name"])
            .unwrap()
            .prepare()
            .unwrap();
        assert_eq!(sig.rows, Rows::View);
        let params: Vec<_> = sig
            .params
            .iter()
            .map(|p| (p.name.as_str(), p.ty.name()))
            .collect();
        assert_eq!(
            params,
            [("p1", "TEXT".to_string()), ("p2", "DATE".to_string())]
        );
        let cols: Vec<_> = sig.columns.iter().map(|c| c.name.as_deref()).collect();
        assert_eq!(cols, [Some("sku"), Some("name")]);
    });
}

#[test]
fn a_join_from_the_referenced_side_follows_the_key_backwards() {
    on_big_stack(|c| {
        let q = Dynamic::from(c, "brand")
            .unwrap()
            .join("fk_item_brand_id")
            .unwrap()
            .filter("brand.id", Cmp::Eq)
            .unwrap()
            .select(&[&"item.sku"])
            .unwrap();
        assert!(
            q.text()
                .contains("|> JOIN item ON item.brand_id = brand.id")
        );
        q.prepare().unwrap();
    });
}

#[test]
fn each_step_is_checked_when_it_is_called() {
    on_big_stack(|c| {
        let step = |e: orm_query::Error| {
            assert_eq!(e.code, code::QUERY_BIND);
            assert_eq!(e.crossql, None);
            e.message
        };
        assert_eq!(
            step(Dynamic::from(c, "items").unwrap_err()),
            "from(\"items\"): schema pim has no table items"
        );
        let item = Dynamic::from(c, "item").unwrap();
        assert_eq!(
            step(item.clone().filter("item.nme", Cmp::Eq).unwrap_err()),
            "filter(\"item.nme\"): item has no column nme"
        );
        assert_eq!(
            step(item.clone().filter("brand.name", Cmp::Eq).unwrap_err()),
            "filter(\"brand.name\"): brand is not a table of this query"
        );
        assert_eq!(
            step(item.clone().order_by("sku", Dir::Asc).unwrap_err()),
            "order_by(\"sku\"): name a column as table.column"
        );
        assert_eq!(
            step(item.clone().join("fk_nope").unwrap_err()),
            "join(\"fk_nope\"): schema pim has no foreign key fk_nope"
        );
        let joined = item.join("fk_item_brand_id").unwrap();
        assert_eq!(
            step(joined.join("fk_item_brand_id").unwrap_err()),
            "join(\"fk_item_brand_id\"): item and brand are both in the query already"
        );
        assert_eq!(
            step(
                Dynamic::from(c, "unit")
                    .unwrap()
                    .join("fk_item_brand_id")
                    .unwrap_err()
            ),
            "join(\"fk_item_brand_id\"): neither item nor brand is in the query yet"
        );
    });
}

#[test]
fn prepare_gives_a_declared_querys_errors() {
    on_big_stack(|c| {
        // item.name has no index or path: a full scan, refused as in a declared query.
        let e = Dynamic::from(c, "item")
            .unwrap()
            .filter("item.name", Cmp::Eq)
            .unwrap()
            .prepare()
            .unwrap_err();
        assert_eq!(e.code, code::QUERY_SCAN);
        assert_eq!(e.crossql.as_deref(), Some("CQ-PLAN-0001"));
        // returns_entity after a join that selects nothing else still returns the entity.
        let sig = Dynamic::from(c, "item")
            .unwrap()
            .filter("item.id", Cmp::Eq)
            .unwrap()
            .returns_entity()
            .prepare()
            .unwrap();
        assert_eq!(sig.rows, Rows::Entity("item".into()));
    });
}

#[test]
fn a_prepared_signature_dumps_like_a_declared_one() {
    on_big_stack(|c| {
        let sig = Dynamic::from(c, "unit")
            .unwrap()
            .filter("unit.kind", Cmp::Eq)
            .unwrap()
            .prepare()
            .unwrap();
        let text = dump(&orm_query::Signatures {
            schema: "pim".into(),
            items: vec![orm_query::Item::Query(sig)],
        });
        assert_eq!(
            text,
            "schema pim\n\
             query dynamic @1:1\n\
             \x20 statement query\n\
             \x20 rows view\n\
             \x20 param p1 TEXT\n\
             \x20 column code TEXT\n\
             \x20 column kind TEXT\n\
             \x20 read unit index-seek ix_unit_path_by_kind (kind)\n\
             \x20 run \"FROM pim.unit\\n|> WHERE unit.kind = $p1\"\n"
        );
    });
}

#[test]
fn the_run_text_binds_against_the_schema_qualified_catalog() {
    use crossdb_bind::{Session, bind_statement};
    use crossdb_crossql::lex::Dialect;
    use crossdb_crossql::parse::parse;
    on_big_stack(|c| {
        let sig = Dynamic::from(c, "item")
            .unwrap()
            .join("fk_item_brand_id")
            .unwrap()
            .filter("brand.name", Cmp::Eq)
            .unwrap()
            .order_by("item.sku", Dir::Desc)
            .unwrap()
            .returns_entity()
            .prepare()
            .unwrap();
        let script = parse(&sig.run, Dialect::CrossQl1);
        assert!(script.is_ok(), "{:?}", script.primary());
        let given: Vec<_> = sig
            .params
            .iter()
            .map(|p| (format!("${}", p.name), p.ty.clone()))
            .collect();
        bind_statement(
            &sig.run,
            &script.statements[0],
            &c.qualified,
            &mut Session::default(),
            &given,
        )
        .unwrap_or_else(|e| panic!("{}: {e:?}", sig.run));
    });
}
