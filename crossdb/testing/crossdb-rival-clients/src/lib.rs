//! Our own std-only clients for the rival products the MVCC spike (JAM-954, rule 18) compares against. Test-only:
//! the crate is never a dependency of anything that ships (rule 12), and the products are test-only tools on
//! `docs/allowed-dependencies.md`.
//!
//! | Module | Product | Interface |
//! | -- | -- | -- |
//! | [`duckdb`] | DuckDB | its C API, from the shared library loaded at run time (`CROSSDB_DUCKDB_LIB`) |
//! | [`pg`] | PostgreSQL | frontend/backend protocol 3.0 over a Unix-domain socket or TCP |
//! | [`tds`] | SQL Server | Tabular Data Stream 7.4 over TCP: SQL batches and RPC calls |
//! | [`process`] | - | restricting a server process (a PostgreSQL backend) to given CPUs |
//! | [`stream`] | - | the transport: TCP, or a Unix-domain socket (Winsock `AF_UNIX` on Windows) |
//!
//! Every client speaks only what the spike's workload needs, against local servers configured by the spike.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod duckdb;
pub mod pg;
pub mod process;
pub mod stream;
pub mod tds;
