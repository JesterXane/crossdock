//! Spike JAM-951: the C ABI async transport. Test code; it never ships (rule 18).
//!
//! One C interface ([`ffi`]) puts the proven design, the platform option, four candidates and the OS rivals in
//! front of the same simulated engine core ([`engine`]), so `benchmarks/Crossdock.CrossDb.Transport.Spike` can
//! measure every round trip from .NET:
//!
//! | Design | Module | Kind |
//! | -- | -- | -- |
//! | Queue drained through `spike_q_poll` / `spike_q_wait` | [`queue`] | proven design |
//! | `[UnmanagedCallersOnly]` completion callbacks | [`queue`] | platform option |
//! | SQ/CQ rings, event wait | [`rings`] | candidate 1 |
//! | SQ/CQ rings, adaptive spin-then-park | [`rings`] | candidate 2 |
//! | In-place completion | [`inplace`] | candidate 3 (conjecture) |
//! | Caller pinned to the engine core's sibling hardware thread | [`topology`] + any design | candidate 4 (conjecture) |
//! | io_uring NOP / IOCP post, and a kernel hand-off | [`rivals`] | OS rivals |
//!
//! The Rust callers in [`rings`] and [`inplace`] speak the same shared-memory protocols as the .NET ones; the
//! tests in `tests/` drive every design under seeded random delays and out-of-order completion and check that every
//! statement completes exactly once with the right result.

pub mod clock;
pub mod engine;
pub mod ffi;
pub mod inplace;
pub mod mem;
pub mod queue;
pub mod rings;
pub mod rivals;
pub mod topology;
pub mod wake;
pub mod work;
