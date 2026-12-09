//! The artifact format for Crossdock's process runner (ARCH 59, JAM-727; wiki ARCH-Artifact-Format).
//!
//! - [`manifest`]: the manifest model and its canonical, strict encoding (format 1).
//! - [`signed`]: the signed artifact file: sealing with an Ed25519 key, and opening with the signature checked first.
//! - [`store`]: the content-addressed file store shared by a node and a directory source.
//! - [`build`]: a manifest from a folder, with its files copied into a source store.
//! - [`describe`]: a manifest's settings from a service descriptor's `run:` section.
//! - [`keyfile`]: the signing key file and the trusted-keys list.
#![forbid(unsafe_code)]

pub mod build;
pub mod describe;
pub mod keyfile;
pub mod manifest;
pub mod signed;
pub mod store;
