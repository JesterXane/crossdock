//! A demo native library (ARCH 8, JAM-675; wiki ARCH-RPC-FFI-Format): the golden sample `Catalog` 1.0 server of the
//! ARCH 7 demo, exported through `rpc-ffi/1`. `tests/Crossdock.Rpc.Native.Tests` loads it as `libarch_rpc_demo_sample_native.so`
//! (Linux) or `arch_rpc_demo_sample_native.dll` (Windows) and runs the generated C# client over `NativeRpcChannel`.

#![forbid(unsafe_code)]

arch_rpc_ffi::export!(sample_v1_wire::CatalogService(
    arch_rpc_demo::sample::ShopV1(std::sync::Arc::default())
));
