//! `arch-wire-ref`: the reference codec of the rpc/v1 golden files (ARCH 7, JAM-674; decision 25). It encodes and
//! decodes any value straight from the arch-idl model, in cxw and in JSON, and reads and prints the golden files'
//! value notation (wiki ARCH-RPC-Format, "Golden files").
//!
//! The generated codecs (`contract-<package>-wire`, on `arch_wire::codec`) must agree with it byte for byte on every
//! golden file, so the rules have two independent implementations.
#![forbid(unsafe_code)]

pub mod codec;
pub mod ty;
pub mod value;
