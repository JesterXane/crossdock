//! `arch-resilience`: the unified resilience pipeline (ARCH 13, JAM-680; wiki ARCH-Resilience-Policy-Format).
//!
//! - [`policy`]: a policy's values; [`policies`]: the repo's policies, generated from `contracts/policies.cxr` by
//!   `arch-policygen` (never edit it by hand).
//! - [`pipeline`]: the pipeline's decisions for one dependency, with no I/O: the breaker, the bulkhead, retries, the
//!   budget, backoff with full jitter, the attempt timeout and the deadline. The shared vectors and the C# twin
//!   (`src/Crossdock.Resilience`) pin it.
//! - [`ResilientChannel`]: an [`arch_wire::Channel`] that runs every call through a dependency's pipeline.
#![forbid(unsafe_code)]

pub mod channel;
pub mod pipeline;
pub mod policies;
pub mod policy;

pub use channel::{Metrics, ResilientChannel};
pub use pipeline::{BreakerState, CallId, Emit, Pipeline, Pushback, Reason};
pub use policy::Policy;
