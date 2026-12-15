//! The engine's tests over `ROW` pages (DB 28a, DB 28, DB 14), kept inside the crate since the `ROW` page and slot
//! methods became crate-private (DB 18 decision 86). Tables in B+trees are tested through `crossdb-table`.

mod buffer;
mod mvcc;
mod txn;
