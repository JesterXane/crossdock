//! ARCH 8's native demo library (JAM-675; wiki ARCH-RPC-FFI-Format, "Packaging"): PIM's `ItemCatalog`, served from
//! the ARCH 7 demo's in-memory item, exported through `rpc-ffi/1`. The C# `NativeRpcChannel` loads it as
//! `libarch_rpc_demo_native.so` (Linux) or `arch_rpc_demo_native.dll` (Windows).

#![forbid(unsafe_code)]

arch_rpc_ffi::export!(contract_pim_wire::ItemCatalogService(
    arch_rpc_demo::pim::Catalog
));
