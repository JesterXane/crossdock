//! `arch-registry`: the service registry's sans-IO core (ARCH 11, JAM-678; wiki ARCH-Registry-Format, approved
//! 2026-12-15 before this code was written; rule 14).
//!
//! - [`model`]: instances, statuses, overrides and the UUIDv7 incarnation.
//! - [`node`]: a node's leases, eviction, self-preservation, replication and deltas (after Netflix Eureka).
//! - [`client`]: a client's cache, round robin over UP instances, node choice and staleness. The C# twin is
//!   `src/Crossdock.Registry`.
//! - [`convert`]: the contract's records to the core's and back.
//! - [`digest`]: XXH3-64 over the canonical records.
//! - [`vectors`]: the shared vectors, format `registry-vectors/1`.
#![forbid(unsafe_code)]

pub mod client;
pub mod convert;
pub mod digest;
pub mod model;
pub mod node;
pub mod vectors;

pub use client::{Applied, Cache, Freshness, NodeChoice};
pub use model::{ErrorCode, Instance, Override, Status, Uuid};
pub use node::{Call, Delta, Event, Node, NodeStatus, Reply, Snapshot};
