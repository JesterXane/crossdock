//! Uses every type the generator wrote for `sample.cxi` and `sample_base.cxi`: values of each record and enum, the
//! derives, the enum discriminants (the IDL's numbers), the cache-hint, command and IDL constants, and the service trait
//! implemented and called through `dyn`.
#![forbid(unsafe_code)]

use std::collections::HashMap;

use arch_idl_compile::{
    AllScalars, ENABLED, Empty, GREETING, ITEM_STORE_DEFAULT_LIMIT,
    ITEM_STORE_GET_MANY_CACHE_MAX_AGE_SECONDS, ITEM_STORE_PING_CACHE_MAX_AGE_SECONDS,
    ITEM_STORE_PUT_IS_COMMAND, Item, ItemKind, ItemStore, MAX_ITEMS, MIN_TEMPERATURE, Pair,
    SampleError, SampleErrorCode,
};
use contract_kernel::IdempotencyKey;
use contract_sample_base::{Money, Page};
use crossdb_types::num::Decimal;
use crossdb_types::time::{Date, IntervalDs, Time, TimestampTz};
use crossdb_types::uuid::Uuid;

fn money(cents: i128) -> Money {
    Money {
        amount: Decimal::new(cents, 2).unwrap(),
        currency_code: "EUR".into(),
    }
}

fn item(n: u8) -> Item {
    Item {
        id: Uuid([n; 16]),
        sku: format!("SKU-{n}"),
        retired_on: None,
        tags: vec!["cold".into()],
        stock_by_site: HashMap::from([(Uuid([9; 16]), 12)]),
        price: Some(money(1250)),
        r#type: ItemKind::Stock,
        children: Vec::new(),
        ratings: vec![Some(5), None],
        prices_by_code: HashMap::from([("EUR".to_string(), vec![money(1250)])]),
    }
}

#[test]
fn records_hold_every_scalar_and_compare_by_value() {
    let all = AllScalars {
        flag: true,
        tiny: -1,
        small: -2,
        medium: -3,
        large: -4,
        utiny: 1,
        usmall: 2,
        umedium: 3,
        ularge: 4,
        single: 1.5,
        double: 2.5,
        price: Decimal::new(1999, 2).unwrap(),
        name: "name".into(),
        blob: vec![0, 1],
        id: Uuid([1; 16]),
        day: Date::new(0).unwrap(),
        clock: Time::new(0).unwrap(),
        at: TimestampTz::new(0, 0).unwrap(),
        wait: IntervalDs(10_000_000),
    };
    assert_eq!(all.clone(), all);
    let mut parent = item(1);
    parent.children.push(item(2));
    assert_ne!(parent, item(1));
    assert!(format!("{parent:?}").contains("SKU-2"));
}

#[test]
fn enum_discriminants_are_the_idl_numbers() {
    assert_eq!(ItemKind::Stock as u32, 1);
    assert_eq!(ItemKind::Labor as u32, 3);
    assert_eq!(SampleErrorCode::NotFound as u32, 1);
    assert_eq!(SampleErrorCode::Invalid as u32, 2);
}

#[test]
fn cache_hints_are_constants_in_seconds() {
    assert_eq!(ITEM_STORE_GET_MANY_CACHE_MAX_AGE_SECONDS, 60);
    assert_eq!(ITEM_STORE_PING_CACHE_MAX_AGE_SECONDS, 86_400);
}

#[test]
fn idl_constants_and_the_command_marker_are_typed_constants() {
    let max: u16 = MAX_ITEMS;
    let min: i8 = MIN_TEMPERATURE;
    let greeting: &str = GREETING;
    let enabled: bool = ENABLED;
    let limit: i32 = ITEM_STORE_DEFAULT_LIMIT;
    assert_eq!(
        (max, min, greeting, enabled, limit),
        (1000, -40, "hello \"world\"", true, 100)
    );
    const { assert!(ITEM_STORE_PUT_IS_COMMAND) };
}

/// An in-memory implementation of the generated trait.
struct Store(Vec<Item>);

impl ItemStore for Store {
    fn get(&self, id: Uuid) -> Result<Item, SampleError> {
        self.0
            .iter()
            .find(|i| i.id == id)
            .cloned()
            .ok_or(SampleError {
                code: SampleErrorCode::NotFound,
                message: "no such item".into(),
            })
    }

    fn get_many(&self, ids: Vec<Uuid>) -> Result<Vec<Item>, SampleErrorCode> {
        ids.into_iter()
            .map(|id| self.get(id).map_err(|e| e.code))
            .collect()
    }

    fn find(&self, sku: String) -> Option<Item> {
        self.0.iter().find(|i| i.sku == sku).cloned()
    }

    fn list_page(&self, cursor: Option<String>, limit: i32) -> Result<Page<Item>, SampleError> {
        let start: usize = cursor.map_or(0, |c| c.parse().unwrap());
        let end = (start + usize::try_from(limit).unwrap()).min(self.0.len());
        Ok(Page {
            items: self.0[start..end].to_vec(),
            next_cursor: (end < self.0.len()).then(|| end.to_string()),
        })
    }

    fn pair(&self, r#ref: String, class: i32) -> Pair<Money, Empty> {
        Pair {
            first: money(i128::from(class) * 100 + i128::try_from(r#ref.len()).unwrap()),
            second: Empty {},
        }
    }

    fn ping(&self) -> Empty {
        Empty {}
    }

    fn put(&self, key: IdempotencyKey, item: Item) -> Result<Item, SampleError> {
        if key.value == Uuid([0; 16]) {
            return Err(SampleError {
                code: SampleErrorCode::Invalid,
                message: "the nil key".into(),
            });
        }
        Ok(item)
    }
}

#[test]
fn the_service_trait_is_implementable_and_dyn_compatible() {
    let store: Box<dyn ItemStore> = Box::new(Store(vec![item(1), item(2), item(3)]));
    assert_eq!(store.get(Uuid([2; 16])).unwrap().sku, "SKU-2");
    assert_eq!(
        store.get(Uuid([7; 16])).unwrap_err().code,
        SampleErrorCode::NotFound
    );
    assert_eq!(
        store.get_many(vec![Uuid([1; 16]), Uuid([7; 16])]),
        Err(SampleErrorCode::NotFound)
    );
    assert_eq!(
        store.find("SKU-3".into()).map(|i| i.id),
        Some(Uuid([3; 16]))
    );
    let first = store.list_page(None, 2).unwrap();
    assert_eq!(first.items.len(), 2);
    let second = store.list_page(first.next_cursor, 2).unwrap();
    assert_eq!((second.items.len(), second.next_cursor), (1, None));
    assert_eq!(store.pair("ab".into(), 3).first, money(302));
    assert_eq!(store.ping(), Empty {});
    let key = IdempotencyKey {
        value: Uuid([4; 16]),
    };
    assert_eq!(store.put(key.clone(), item(4)).unwrap().sku, "SKU-4");
    assert_eq!(
        store
            .put(
                IdempotencyKey {
                    value: Uuid([0; 16])
                },
                item(4)
            )
            .unwrap_err()
            .code,
        SampleErrorCode::Invalid
    );
}
