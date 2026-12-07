//! CrossDB platform: own async runtime, io_uring, IOCP and a thread-per-core executor (planned: DB 3).
//!
//! An empty shell of the layered design, created by DB 1 (JAM-728). Layer: platform.
#![forbid(unsafe_code)]
