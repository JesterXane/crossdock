//! Generates the Rust the demo runs, as a crate using the ORM would (JAM-962 decision 3).

#![forbid(unsafe_code)]

fn main() {
    for schema in [
        "../../crates/orm-query/golden/orm-query/v1/queries-pipe.cxs",
        "../../../src/Modules/Crossdock.Pim/pim.cxs",
        "../../../src/Modules/Crossdock.Messaging/messaging.cxs",
    ] {
        orm_codegen::build(schema);
    }
}
