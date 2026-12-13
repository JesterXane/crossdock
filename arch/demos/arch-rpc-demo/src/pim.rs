//! PIM's real `ItemCatalog` contract, served from one in-memory item, and the checks `call pim` runs.
//!
//! The C# demo (`demos/Crossdock.Rpc.Demo`) serves the same item with the same rules, so either client can check
//! either server (scene 6 and the cross-language tests).

use arch_rpc::RpcChannel;
use arch_wire::{CallContext, CallError};
use contract_kernel::{Error, Page};
use contract_pim::{
    CatalogErrorCode, ConversionErrorCode, ConversionResult, Dimensions, Item, ItemBatch,
    ItemDescription, ItemId, PackLevel, PackLevelContents, Weight,
};
use contract_pim_wire::{ItemCatalogClient, ItemCatalogServer};
use crossdb_rt::Runtime;
use crossdb_types::num::{Decimal, RoundingMode};
use crossdb_types::uuid::Uuid;

/// The demo item's id and SKU.
pub const ITEM_ID: &str = "0190f1b2-0000-7000-8000-000000000002";
pub const SKU: &str = "WIDGET-12";

/// The largest page and batch, `ItemCatalog.max_page_size`.
const MAX_PAGE_SIZE: i32 = 1000;

fn dec(s: &str) -> Decimal {
    Decimal::parse(s).expect("a valid decimal")
}

fn item_id() -> ItemId {
    ItemId {
        value: Uuid::parse(ITEM_ID).expect("a valid uuid"),
    }
}

/// A widget sold by the each (BASE) and in cases of 12.
pub fn item() -> Item {
    Item {
        id: item_id(),
        sku: SKU.into(),
        base_unit_code: "EA".into(),
        descriptions: vec![ItemDescription {
            locale_code: "en-US".into(),
            channel_code: "WEB".into(),
            description: "Steel widget, 12 per case".into(),
        }],
        pack_levels: vec![
            PackLevel {
                level_role_code: "BASE".into(),
                package_type_code: None,
                gtin: Some("00012345678905".into()),
                contents: None,
                pallet_config: None,
                base_unit_quantity: dec("1"),
                dimensions: Dimensions {
                    length: dec("2"),
                    width: dec("1"),
                    height: dec("1"),
                    unit_code: "IN".into(),
                },
                weight: Weight {
                    gross: dec("0.25"),
                    net: dec("0.2"),
                    unit_code: "LB".into(),
                },
            },
            PackLevel {
                level_role_code: "CASE".into(),
                package_type_code: Some("BOX".into()),
                gtin: Some("10012345678902".into()),
                contents: Some(PackLevelContents {
                    contained_level_role_code: "BASE".into(),
                    quantity: dec("12"),
                }),
                pallet_config: None,
                base_unit_quantity: dec("12"),
                dimensions: Dimensions {
                    length: dec("12"),
                    width: dec("8"),
                    height: dec("4"),
                    unit_code: "IN".into(),
                },
                weight: Weight {
                    gross: dec("3.5"),
                    net: dec("3"),
                    unit_code: "LB".into(),
                },
            },
        ],
    }
}

/// One line about an item: its SKU, base unit and pack levels.
pub fn show_item(i: &Item) -> String {
    let levels: Vec<String> = i
        .pack_levels
        .iter()
        .map(|l| format!("{} x{}", l.level_role_code, l.base_unit_quantity))
        .collect();
    format!(
        "Item {} ({}, base unit {}): {}",
        i.sku,
        i.id.value,
        i.base_unit_code,
        levels.join(", ")
    )
}

fn catalog_error(code: CatalogErrorCode, message: String) -> CallError<Error<CatalogErrorCode>> {
    CallError::Contract(Error { code, message })
}

fn conversion_error(
    code: ConversionErrorCode,
    message: String,
) -> CallError<Error<ConversionErrorCode>> {
    CallError::Contract(Error { code, message })
}

/// The in-memory catalog.
pub struct Catalog;

impl Catalog {
    fn by_sku(sku: &str) -> Result<Item, CallError<Error<CatalogErrorCode>>> {
        if sku == SKU {
            Ok(item())
        } else {
            Err(catalog_error(
                CatalogErrorCode::ItemNotFound,
                format!("No item has the SKU {sku}."),
            ))
        }
    }
}

/// The base units in one unit of `role`, as PIM's `PackConversion` resolves a unit code: EA is BASE, an unknown code
/// is `unknown_unit`, and a known role the item lacks is `unit_not_supported_by_item`.
fn base_units(
    code: &str,
) -> Result<(&'static str, Decimal), CallError<Error<ConversionErrorCode>>> {
    match code {
        "BASE" | "EA" => Ok(("BASE", dec("1"))),
        "CASE" => Ok(("CASE", dec("12"))),
        "INNER" | "PALLET" => Err(conversion_error(
            ConversionErrorCode::UnitNotSupportedByItem,
            format!("Item {SKU} has no {code} level. Its levels are BASE, CASE."),
        )),
        _ => Err(conversion_error(
            ConversionErrorCode::UnknownUnit,
            format!(
                "Unknown unit '{code}'. Use a pack level role (BASE, INNER, CASE, PALLET) or EA for BASE."
            ),
        )),
    }
}

/// Converts as PIM's `PackConversion` does, with the quantities at the contract's scale 6 (rounded to even).
fn convert(
    quantity: Decimal,
    from: &str,
    to: &str,
) -> Result<ConversionResult, CallError<Error<ConversionErrorCode>>> {
    let (from_role, from_base) = base_units(from)?;
    let (to_role, to_base) = base_units(to)?;
    let out_of_range = |_| {
        conversion_error(
            ConversionErrorCode::QuantityOutOfRange,
            format!("Converting {quantity} {from} to {to} is out of range."),
        )
    };
    let base = quantity.checked_mul(from_base).map_err(out_of_range)?;
    let converted = base
        .checked_div(to_base, 6, RoundingMode::ToEven)
        .map_err(out_of_range)?;
    let whole = base
        .checked_div(to_base, 0, RoundingMode::ToZero)
        .map_err(out_of_range)?;
    let remainder_in_base = base
        .checked_sub(whole.checked_mul(to_base).map_err(out_of_range)?)
        .map_err(out_of_range)?;
    let remainder = remainder_in_base
        .checked_div(from_base, 6, RoundingMode::ToEven)
        .map_err(out_of_range)?;
    Ok(ConversionResult {
        item_id: item_id(),
        sku: SKU.into(),
        quantity,
        from_level_role_code: from_role.into(),
        to_level_role_code: to_role.into(),
        converted_quantity: converted,
        is_whole_units: remainder_in_base.is_zero(),
        whole_quantity: whole,
        remainder,
    })
}

impl ItemCatalogServer for Catalog {
    async fn get_by_id(
        &self,
        _ctx: &CallContext,
        id: ItemId,
    ) -> Result<Item, CallError<Error<CatalogErrorCode>>> {
        if id == item_id() {
            Ok(item())
        } else {
            Err(catalog_error(
                CatalogErrorCode::ItemNotFound,
                format!("No item has the id {}.", id.value),
            ))
        }
    }

    async fn get_by_sku(
        &self,
        _ctx: &CallContext,
        sku: String,
    ) -> Result<Item, CallError<Error<CatalogErrorCode>>> {
        Catalog::by_sku(&sku)
    }

    async fn get_many_by_sku(
        &self,
        _ctx: &CallContext,
        skus: Vec<String>,
    ) -> Result<ItemBatch, CallError<Error<CatalogErrorCode>>> {
        if skus.len() > MAX_PAGE_SIZE as usize {
            return Err(catalog_error(
                CatalogErrorCode::InvalidLimit,
                format!("At most {MAX_PAGE_SIZE} SKUs can be asked for at once."),
            ));
        }
        let (mut items, mut missing) = (Vec::new(), Vec::new());
        for s in skus {
            match Catalog::by_sku(&s) {
                Ok(i) => items.push(i),
                Err(_) => missing.push(s),
            }
        }
        Ok(ItemBatch { items, missing })
    }

    async fn list_items(
        &self,
        _ctx: &CallContext,
        cursor: Option<String>,
        limit: i32,
    ) -> Result<Page<Item>, CallError<Error<CatalogErrorCode>>> {
        if !(1..=MAX_PAGE_SIZE).contains(&limit) {
            return Err(catalog_error(
                CatalogErrorCode::InvalidLimit,
                format!("The limit must be 1 to {MAX_PAGE_SIZE}, not {limit}."),
            ));
        }
        if let Some(c) = cursor {
            return Err(catalog_error(
                CatalogErrorCode::InvalidCursor,
                format!("The cursor {c} is not valid."),
            ));
        }
        Ok(Page {
            items: vec![item()],
            next_cursor: None,
        })
    }

    async fn convert(
        &self,
        _ctx: &CallContext,
        item_id: ItemId,
        quantity: Decimal,
        from: String,
        to: String,
    ) -> Result<ConversionResult, CallError<Error<ConversionErrorCode>>> {
        if item_id != self::item_id() {
            return Err(conversion_error(
                ConversionErrorCode::ItemNotFound,
                format!("No item has the id {}.", item_id.value),
            ));
        }
        convert(quantity, &from, &to)
    }

    async fn convert_by_sku(
        &self,
        _ctx: &CallContext,
        sku: String,
        quantity: Decimal,
        from: String,
        to: String,
    ) -> Result<ConversionResult, CallError<Error<ConversionErrorCode>>> {
        if sku != SKU {
            return Err(conversion_error(
                ConversionErrorCode::ItemNotFound,
                format!("No item has the SKU {sku}."),
            ));
        }
        convert(quantity, &from, &to)
    }
}

/// Checks one outcome, printing it; an unexpected one is an error.
fn check(what: &str, shown: String, ok: bool) -> Result<(), String> {
    println!("{} {what} -> {shown}", if ok { "ok  " } else { "FAIL" });
    if ok {
        Ok(())
    } else {
        Err(format!("{what} gave {shown}"))
    }
}

fn contract_code<T: std::fmt::Debug, C: std::fmt::Debug + PartialEq>(
    r: &Result<T, CallError<Error<C>>>,
    want: C,
) -> (String, bool) {
    match r {
        Err(CallError::Contract(e)) => (format!("{:?}: {}", e.code, e.message), e.code == want),
        other => (format!("{other:?}"), false),
    }
}

/// The checks `call pim` runs against any `ItemCatalog` server of the demo item, in Rust or C#.
pub async fn calls<R: Runtime>(client: &ItemCatalogClient<RpcChannel<R>>) -> Result<(), String> {
    let ctx = CallContext::new();
    let want = item();

    let r = client.get_by_sku(&ctx, SKU.into()).await;
    let shown = r.as_ref().map(show_item).map_err(|e| format!("{e:?}"));
    check(
        &format!("get_by_sku({SKU:?})"),
        format!("{shown:?}"),
        r.as_ref() == Ok(&want),
    )?;

    let r = client.get_by_id(&ctx, item_id()).await;
    check(
        "get_by_id(the item's id)",
        r.as_ref()
            .map(show_item)
            .unwrap_or_else(|e| format!("{e:?}")),
        r.as_ref() == Ok(&want),
    )?;

    let r = client.get_by_sku(&ctx, "NOPE".into()).await;
    let (shown, ok) = contract_code(&r, CatalogErrorCode::ItemNotFound);
    check("get_by_sku(\"NOPE\")", shown, ok)?;

    let r = client
        .get_many_by_sku(&ctx, vec![SKU.into(), "NOPE".into()])
        .await;
    let ok = matches!(&r, Ok(b) if b.items == vec![want.clone()] && b.missing == vec!["NOPE".to_string()]);
    let shown = match &r {
        Ok(b) => format!("{} item(s), missing {:?}", b.items.len(), b.missing),
        Err(e) => format!("{e:?}"),
    };
    check("get_many_by_sku([WIDGET-12, NOPE])", shown, ok)?;

    let r = client.list_items(&ctx, None, 100).await;
    let ok = matches!(&r, Ok(p) if p.items == vec![want.clone()] && p.next_cursor.is_none());
    let shown = match &r {
        Ok(p) => format!("{} item(s), next cursor {:?}", p.items.len(), p.next_cursor),
        Err(e) => format!("{e:?}"),
    };
    check("list_items(no cursor, 100)", shown, ok)?;

    let r = client.list_items(&ctx, Some("x".into()), 100).await;
    let (shown, ok) = contract_code(&r, CatalogErrorCode::InvalidCursor);
    check("list_items(\"x\", 100)", shown, ok)?;

    let r = client
        .convert(&ctx, item_id(), dec("37"), "EA".into(), "CASE".into())
        .await;
    let ok = matches!(&r, Ok(c) if c.converted_quantity == dec("3.083333")
        && c.whole_quantity == dec("3")
        && c.remainder == dec("1")
        && !c.is_whole_units
        && c.from_level_role_code == "BASE");
    let shown = match &r {
        Ok(c) => format!(
            "{} {} = {} {} (whole {}, remainder {} {}, whole units: {})",
            c.quantity,
            c.from_level_role_code,
            c.converted_quantity,
            c.to_level_role_code,
            c.whole_quantity,
            c.remainder,
            c.from_level_role_code,
            c.is_whole_units
        ),
        Err(e) => format!("{e:?}"),
    };
    check("convert(37, EA, CASE)", shown, ok)?;

    let r = client
        .convert(&ctx, item_id(), dec("1"), "BOX".into(), "CASE".into())
        .await;
    let (shown, ok) = contract_code(&r, ConversionErrorCode::UnknownUnit);
    check("convert(1, BOX, CASE)", shown, ok)?;

    let r = client
        .convert_by_sku(&ctx, SKU.into(), dec("1"), "PALLET".into(), "BASE".into())
        .await;
    let (shown, ok) = contract_code(&r, ConversionErrorCode::UnitNotSupportedByItem);
    check("convert_by_sku(WIDGET-12, 1, PALLET, BASE)", shown, ok)?;

    let r = client.list_items(&ctx, None, 0).await;
    let (shown, ok) = contract_code(&r, CatalogErrorCode::InvalidLimit);
    check("list_items(no cursor, 0)", shown, ok)?;
    Ok(())
}
