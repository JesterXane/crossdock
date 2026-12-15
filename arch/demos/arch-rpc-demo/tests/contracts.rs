//! Round trips of every Kernel type and every PIM contract type through their generated wire packages
//! (`contract-kernel-wire`, `contract-pim-wire`), in cxw and in the JSON debug mapping (ARCH 7, JAM-674, Done when:
//! "a round-trip test covers every Kernel type and every contract"). The golden `sample.cxi` covers every IDL type;
//! this covers the real contracts. The C# twin is `tests/Crossdock.Rpc.Demo.Tests/Contracts.cs`.
#![forbid(unsafe_code)]

use arch_wire::codec::{self as wc, RecordCodec};
use contract_kernel::{Error, IdempotencyKey, Money, Page, Quantity};
use contract_kernel_wire::{ErrorCodec, IdempotencyKeyCodec, MoneyCodec, PageCodec, QuantityCodec};
use contract_pim::{
    CatalogErrorCode, ConversionErrorCode, ConversionResult, Dimensions, Item, ItemBatch,
    ItemDescription, ItemId, PackLevel, PackLevelContents, PalletConfig, Weight,
};
use contract_pim_wire::*;
use crossdb_types::num::Decimal;
use crossdb_types::uuid::Uuid;
use std::fmt::Debug;

fn dec(s: &str) -> Decimal {
    Decimal::parse(s).expect("a valid decimal")
}

fn uuid(s: &str) -> Uuid {
    Uuid::parse(s).expect("a valid uuid")
}

/// Encodes `v` in cxw and in JSON, reads both back, and checks each equals `v`. A second encoding of the value read
/// back must give the same bytes (one encoding per value).
fn round_trip<T: PartialEq + Debug, R: RecordCodec<T>>(name: &str, codec: &R, v: &T) {
    let bytes = wc::encode(codec, v).unwrap_or_else(|e| panic!("{name}: cxw encode: {e}"));
    let back = wc::decode(codec, &bytes).unwrap_or_else(|e| panic!("{name}: cxw decode: {e}"));
    assert_eq!(&back, v, "{name}: cxw round trip");
    assert_eq!(
        wc::encode(codec, &back).unwrap(),
        bytes,
        "{name}: cxw bytes are canonical"
    );

    let json = wc::encode_json(codec, v).unwrap_or_else(|e| panic!("{name}: JSON encode: {e}"));
    let back = wc::decode_json(codec, json.as_bytes(), &wc::json_limits())
        .unwrap_or_else(|e| panic!("{name}: JSON decode of {json}: {e}"));
    assert_eq!(&back, v, "{name}: JSON round trip of {json}");
    assert_eq!(
        wc::encode_json(codec, &back).unwrap(),
        json,
        "{name}: JSON is canonical"
    );
}

fn item_id() -> ItemId {
    ItemId {
        value: uuid("0190f1b2-0000-7000-8000-000000000002"),
    }
}

fn pack_level(role: &str, full: bool) -> PackLevel {
    PackLevel {
        level_role_code: role.into(),
        package_type_code: full.then(|| "BOX".into()),
        gtin: full.then(|| "10012345678902".into()),
        contents: full.then(|| PackLevelContents {
            contained_level_role_code: "BASE".into(),
            quantity: dec("12.000000"),
        }),
        pallet_config: full.then(|| PalletConfig {
            contained_level_role_code: "CASE".into(),
            ti: 10,
            hi: 5,
            quantity: 50,
        }),
        base_unit_quantity: dec("12.000000"),
        dimensions: Dimensions {
            length: dec("12.500000"),
            width: dec("8.000000"),
            height: dec("4.250000"),
            unit_code: "IN".into(),
        },
        weight: Weight {
            gross: dec("3.500000"),
            net: dec("3.000000"),
            unit_code: "LB".into(),
        },
    }
}

fn item() -> Item {
    Item {
        id: item_id(),
        sku: "WIDGET-12".into(),
        base_unit_code: "EA".into(),
        descriptions: vec![
            ItemDescription {
                locale_code: "en-US".into(),
                channel_code: "WEB".into(),
                description: "Steel widget, 12 per case".into(),
            },
            ItemDescription {
                locale_code: "de-DE".into(),
                channel_code: "WEB".into(),
                description: "Stahl-Widget, 12 pro Karton \u{1F4E6}".into(),
            },
        ],
        pack_levels: vec![pack_level("BASE", false), pack_level("CASE", true)],
    }
}

#[test]
fn every_kernel_type_round_trips() {
    // decimal(28, 4) and decimal(28, 6) are wider than 18 digits, so they use the two's complement form; both the
    // largest and the smallest values of their precision, and a small one, round trip.
    for amount in [
        "1.5000",
        "-0.0001",
        "999999999999999999999999.9999",
        "-999999999999999999999999.9999",
    ] {
        let v = Money {
            amount: dec(amount),
            currency: "EUR".into(),
        };
        round_trip("Money", &MoneyCodec, &v);
    }
    for value in ["0.000000", "12.000000", "9999999999999999999999.999999"] {
        let v = Quantity {
            value: dec(value),
            unit: "KGM".into(),
        };
        round_trip("Quantity", &QuantityCodec, &v);
    }
    let key = IdempotencyKey {
        value: uuid("0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70"),
    };
    round_trip("IdempotencyKey", &IdempotencyKeyCodec, &key);

    let error = Error {
        code: CatalogErrorCode::InvalidCursor,
        message: "The cursor x is not valid.".into(),
    };
    let codec = ErrorCodec(wc::Plain(wc::Enum::<CatalogErrorCodeCodec>::new()));
    round_trip("Error<CatalogErrorCode>", &codec, &error);

    let page = Page {
        items: vec![item(), item()],
        next_cursor: Some("next".into()),
    };
    round_trip(
        "Page<Item>",
        &PageCodec(wc::Plain(wc::Rec(ItemCodec))),
        &page,
    );
    let last = Page::<Item> {
        items: vec![],
        next_cursor: None,
    };
    round_trip(
        "Page<Item> (empty)",
        &PageCodec(wc::Plain(wc::Rec(ItemCodec))),
        &last,
    );
}

#[test]
fn every_pim_type_round_trips() {
    round_trip("ItemId", &ItemIdCodec, &item_id());
    round_trip("Item", &ItemCodec, &item());
    round_trip(
        "ItemDescription",
        &ItemDescriptionCodec,
        &item().descriptions[0],
    );
    round_trip(
        "PackLevel (all optionals)",
        &PackLevelCodec,
        &pack_level("CASE", true),
    );
    round_trip(
        "PackLevel (none)",
        &PackLevelCodec,
        &pack_level("BASE", false),
    );
    let full = pack_level("CASE", true);
    round_trip(
        "PackLevelContents",
        &PackLevelContentsCodec,
        &full.contents.unwrap(),
    );
    round_trip(
        "PalletConfig",
        &PalletConfigCodec,
        &full.pallet_config.unwrap(),
    );
    round_trip("Dimensions", &DimensionsCodec, &full.dimensions);
    round_trip("Weight", &WeightCodec, &full.weight);
    round_trip(
        "ConversionResult",
        &ConversionResultCodec,
        &ConversionResult {
            item_id: item_id(),
            sku: "WIDGET-12".into(),
            quantity: dec("37.000000"),
            from_level_role_code: "BASE".into(),
            to_level_role_code: "CASE".into(),
            converted_quantity: dec("3.083333"),
            is_whole_units: false,
            whole_quantity: dec("3.000000"),
            remainder: dec("1.000000"),
        },
    );
    round_trip(
        "ItemBatch",
        &ItemBatchCodec,
        &ItemBatch {
            items: vec![item()],
            missing: vec!["NOPE".into()],
        },
    );
    for code in [
        CatalogErrorCode::ItemNotFound,
        CatalogErrorCode::InvalidCursor,
        CatalogErrorCode::InvalidLimit,
    ] {
        let v = Error {
            code,
            message: "m".into(),
        };
        let codec = ErrorCodec(wc::Plain(wc::Enum::<CatalogErrorCodeCodec>::new()));
        round_trip("Error<CatalogErrorCode>", &codec, &v);
    }
    for code in [
        ConversionErrorCode::ItemNotFound,
        ConversionErrorCode::UnknownUnit,
        ConversionErrorCode::UnitNotSupportedByItem,
        ConversionErrorCode::QuantityOutOfRange,
    ] {
        let v = Error {
            code,
            message: "m".into(),
        };
        let codec = ErrorCodec(wc::Plain(wc::Enum::<ConversionErrorCodeCodec>::new()));
        round_trip("Error<ConversionErrorCode>", &codec, &v);
    }
}

#[test]
fn every_pim_request_round_trips() {
    round_trip(
        "get_by_id",
        &ItemCatalogGetByIdRequestCodec,
        &ItemCatalogGetByIdRequest { id: item_id() },
    );
    round_trip(
        "get_by_sku",
        &ItemCatalogGetBySkuRequestCodec,
        &ItemCatalogGetBySkuRequest {
            sku: "WIDGET-12".into(),
        },
    );
    round_trip(
        "get_many_by_sku",
        &ItemCatalogGetManyBySkuRequestCodec,
        &ItemCatalogGetManyBySkuRequest {
            skus: vec!["WIDGET-12".into(), "NOPE".into()],
        },
    );
    for cursor in [None, Some("c".to_string())] {
        round_trip(
            "list_items",
            &ItemCatalogListItemsRequestCodec,
            &ItemCatalogListItemsRequest { cursor, limit: 100 },
        );
    }
    round_trip(
        "convert",
        &ItemCatalogConvertRequestCodec,
        &ItemCatalogConvertRequest {
            item_id: item_id(),
            quantity: dec("37.000000"),
            from: "EA".into(),
            to: "CASE".into(),
        },
    );
    round_trip(
        "convert_by_sku",
        &ItemCatalogConvertBySkuRequestCodec,
        &ItemCatalogConvertBySkuRequest {
            sku: "WIDGET-12".into(),
            quantity: dec("1.000000"),
            from: "PALLET".into(),
            to: "BASE".into(),
        },
    );
}
