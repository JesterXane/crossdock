//! `arch-resilience`: the unified resilience pipeline (ARCH 13, JAM-680; wiki ARCH-Resilience-Policy-Format).
//!
//! - [`policy`]: a policy's values; [`policies`]: the repo's policies, generated from `contracts/policies.cxr` by
//!   `arch-policygen` (never edit it by hand).
//! - [`engine`]: the pipeline's decisions for one dependency, with no I/O: the breaker, the bulkhead, retries, the
//!   budget, backoff with full jitter, the attempt timeout and the deadline. The shared vectors and the C# twin
//!   (`src/Crossdock.Resilience`) pin it.
//! - [`ResilientChannel`]: an [`arch_wire::Channel`] that runs every call through a dependency's engine.
#![forbid(unsafe_code)]

pub mod channel;
pub mod engine;
pub mod policies;
pub mod policy;

pub use channel::{Metrics, ResilientChannel};
pub use engine::{BreakerState, CallId, Emit, Engine, Pushback, Reason};
pub use policy::Policy;
