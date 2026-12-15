//! `arch-wire`: the message layer of ARCH's RPC protocol (ARCH 7, JAM-674; wiki ARCH-RPC-Format).
//!
//! - [`cxw`]: the cxw encoding's primitives: Protocol Buffers' wire format with shortest-form varints and the
//!   limits of "Limits".
//! - [`codec`]: codec values for every IDL type (decision 28), with the record, list, map and optional rules and the
//!   JSON mapping. Generated wire packages (`contract-<package>-wire`) are built on them.
//! - [`frame`]: gRPC's length-prefixed messages, status codes and `grpc-timeout`.
//! - [`text`]: the text forms of decimals, binary, UUIDs, dates, times, instants and durations.
//! - [`error`]: the stable refusal codes of "Reader errors".
//! - [`call`]: the call context, the `Channel` and `Call` traits, item sinks and streams, the `Service` trait and
//!   the helpers generated clients and dispatch call (decisions 33 to 38), and an in-memory channel ([`call::mem`]).
//! - [`meta`]: the metadata header fields: `traceparent`, `priority`, `idempotency-key`, `crossdock-identity`, and
//!   since revision 1.1 (ARCH 8) `baggage`, `crossdock-actor`, `crossdock-correlation-id`, `crossdock-tenant` and
//!   `crossdock-cell`.
//! - [`local`]: the in-process adapter's runtime (ARCH 8): the minimum budget, strict mode and the command key.
//! - [`bindings`]: the host's binding table (ARCH 8): local or remote, per service.
//!
//! Rule 19 covers every reader here (untrusted input). Its fuzz targets, conformance work and independent review are
//! ARCH 7m (JAM-1078), deferred until the MVP ships (rule 22).
#![forbid(unsafe_code)]

pub mod bindings;
pub mod call;
pub mod codec;
pub mod cxw;
pub mod error;
pub mod frame;
pub mod local;
pub mod meta;
pub mod text;

pub use bindings::{Binding, BindingError, BindingProblem, Bindings};
pub use call::{
    Call, CallContext, CallError, CallScope, CallStart, Cancel, Channel, ClientStream, Clock,
    ItemSink, ItemStream, JsonOutcome, LocalBoxFuture, MethodInfo, MethodKind, Service,
};
pub use codec::{Codec, Field, RecordCodec, WireEnum};
pub use cxw::{Reader, WireType, Writer};
pub use error::{Code, Error};
pub use frame::{Failure, RETRY_PUSHBACK_FIELD, RetryPushback, Status};
pub use local::{LocalChannel, LocalOptions};
pub use meta::{Metadata, Priority, TraceParent};
