//! What the ARCH 7 demo shares with other crates: PIM's `ItemCatalog` served from one in-memory item, and the golden
//! sample `Catalog` servers. ARCH 8's native libraries (wiki ARCH-RPC-FFI-Format) export them through `rpc-ffi/1`:
//! `demos/arch-rpc-demo-native` the PIM catalog, `demos/arch-rpc-demo-sample-native` the sample 1.0 server, so the C#
//! client reaches the same services over HTTP/2 and as native libraries.
#![forbid(unsafe_code)]

pub mod pim;
pub mod sample;
