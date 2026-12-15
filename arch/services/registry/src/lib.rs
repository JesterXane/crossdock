// Generated from arch-scaffold template service/1 for registry. Edit freely: `arch-scaffold drift registry` compares it with the current template.
//! The service registry (Service discovery) on the ARCH service chassis (wiki ARCH-Chassis-HTTP-Format).
//!
//! - `GET /registry/v1/items/{id}` returns an item as JSON, or the problem `registry-item-missing` (404).
//! - The items are the [`Items`] provider of the generated contract `contract-registry` (contracts/registry.cxi),
//!   kept in memory until the chassis has data wiring (ARCH 4b, JAM-1065), which reads them from the store
//!   `registry` (schema registry.cxs).
//! - The event `RegistryItemCreated` is in the contract and the descriptor; it is sent once Rust services have a
//!   broker client (MSG on CrossDB, JAM-910).
#![forbid(unsafe_code)]

use std::sync::Arc;

use arch_chassis::problem::Raised;
use arch_chassis::{Ctx, Descriptor, Json, ServiceModule, Setup, StoreDecl, descriptor};
use arch_json::Value;
use contract_kernel::Error;

use contract::{Item, ItemErrorCode, RegistryApi, RegistryItemCreated};
use contract_registry as contract;

// The service's problem types, generated from problems.cxp by build.rs: `REGISTRY_ITEM_MISSING` and `PROBLEMS`.
include!(concat!(env!("OUT_DIR"), "/problems.rs"));

/// The service's items.
pub struct Items {
    items: Vec<Item>,
}

impl Items {
    /// The sample items every new service starts with.
    pub fn sample() -> Items {
        Items {
            items: vec![Item {
                id: "sample-1".to_string(),
                name: "Sample item 1".to_string(),
            }],
        }
    }
}

impl RegistryApi for Items {
    fn get_item(&self, id: String) -> Result<Item, Error<ItemErrorCode>> {
        self.items
            .iter()
            .find(|i| i.id == id)
            .cloned()
            .ok_or_else(|| Error {
                code: ItemErrorCode::ItemNotFound,
                message: format!("no item has the id {id}"),
            })
    }
}

/// The event published when `item` is created.
pub fn item_created(item: &Item) -> RegistryItemCreated {
    RegistryItemCreated { item: item.clone() }
}

/// An item as the HTTP API writes it.
pub fn item_json(item: &Item) -> Value {
    Value::Object(vec![
        ("id".into(), Value::String(item.id.clone())),
        ("name".into(), Value::String(item.name.clone())),
    ])
}

/// The service module. It is `Send`, because `arch_chassis::run` moves it to the runtime's thread.
pub struct Service {
    items: Arc<Items>,
}

impl Service {
    pub fn new(items: Items) -> Service {
        Service {
            items: Arc::new(items),
        }
    }
}

impl ServiceModule for Service {
    fn descriptor(&self) -> Descriptor {
        descriptor!("../service.cxd")
    }

    fn stores(&self) -> Vec<StoreDecl> {
        vec![StoreDecl::relational("registry")]
    }

    fn configure(&self, setup: &mut Setup) {
        let lookups = setup.counter("registry-item-lookups");
        let items = Arc::clone(&self.items);
        setup.route("GET", "/registry/v1/items/{id}", move |ctx: Ctx| {
            lookups.inc();
            let found = items.get_item(ctx.param("id").unwrap_or_default().to_string());
            async move {
                match found {
                    Ok(item) => Ok(Json(200, item_json(&item))),
                    Err(e) => Err(Raised::new(&REGISTRY_ITEM_MISSING, e.message)),
                }
            }
        });
    }
}
