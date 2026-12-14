//! Generates each snapshot schema's Rust into `OUT_DIR`, as a crate using the ORM would (decision 3).

#![forbid(unsafe_code)]

fn main() {
    for schema in [
        "../../crates/orm-codegen/snapshots/types.cxs",
        "../../crates/orm-query/golden/orm-query/v1/queries-pipe.cxs",
        "../../crates/orm-query/golden/orm-query/v1/policies-pipe.cxs",
        "../../crates/orm-query/golden/orm-query/v1/query-returns-join.cxs",
        "../../../src/Modules/Crossdock.Pim/pim.cxs",
        "../../../src/Modules/Crossdock.Messaging/messaging.cxs",
    ] {
        orm_codegen::build(schema);
    }
}
