//! `arch-rpc`: the transport of ARCH's RPC protocol (ARCH 7, JAM-674; wiki ARCH-RPC-Format, "Transport" and "JSON
//! debug mode"). gRPC's HTTP/2 wire protocol, implemented on `arch-http` with no gRPC library (CLAUDE.md rule 12).
//!
//! - [`RpcServer`] routes [`arch_wire::Service`] objects (the generated `<Service>Service<S>` dispatch) by path,
//!   and answers an `arch-http` request in the binary mode (`application/grpc+cxw`, length-prefixed cxw messages,
//!   `grpc-status` in trailers or Trailers-Only) or the JSON debug mode (`application/json`, unary calls). It
//!   enforces the deadline from `grpc-timeout` and cancels the handler when the client resets the stream. The chassis
//!   mounts one (`Setup::rpc`, decision 42) and renders its problems.
//! - [`RpcChannel`] is an [`arch_wire::Channel`] over `arch_http::h2::Client`: it sends a call's metadata, enforces
//!   the context's deadline and cancellation itself (RST_STREAM CANCEL), and reads the status from the trailers.
//!   Since revision 1.1 (ARCH 8) it also refuses, unsent, a call with less time left than its minimum budget.
//! - [`Bindings`] (re-exported from `arch-wire`) is a host's binding table (ARCH 8): local or remote, per service.
//!   [`RuntimeClock`] gives a generated `<Service>Local` the runtime's clock.
//!
//! Rule 19 covers the framing and header readers here (untrusted input). Their fuzz targets, conformance work and
//! independent review are ARCH 7m (JAM-1078), deferred until the MVP ships (rule 22).
#![forbid(unsafe_code)]

mod client;
mod server;

use std::time::Duration;

use arch_json::Value;
use arch_wire::frame::DEFAULT_MAX_MESSAGE_BYTES;
use arch_wire::{Clock, Failure, Status};
use crossdb_rt::Runtime;

pub use arch_wire::bindings::{Binding, BindingError, BindingProblem, Bindings};
pub use client::RpcChannel;
pub use server::RpcServer;

/// The binary mode's content type (wiki ARCH-RPC-Format, "Request").
pub const GRPC_CXW: &str = "application/grpc+cxw";
/// The JSON debug mode's content type.
pub const JSON: &str = "application/json";

/// Settings shared by the server and the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The largest message, in bytes (wiki ARCH-RPC-Format, "Framing"): 4 MiB by default. A longer one is refused with
    /// `RESOURCE_EXHAUSTED` before its bytes are read.
    pub max_message_bytes: usize,
    /// The channel's minimum remaining budget (revision 1.1, ARCH 8 decisions 6 and 20): a call with less time left
    /// fails with `DEADLINE_EXCEEDED` before it is sent. 0 by default. The server ignores it.
    pub min_budget: Duration,
    /// Strict mode (ARCH 8, decision 21): the server gives each handler a fresh chatty-call count, so a handler that
    /// calls a method that is not `@batch` twice fails with `FAILED_PRECONDITION`. Off by default; test hosts turn it
    /// on. The channel ignores it.
    pub strict: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
            min_budget: Duration::ZERO,
            strict: false,
        }
    }
}

/// A runtime's monotonic clock, as the call model's [`Clock`]: what a host passes to a generated `<Service>Local`.
#[derive(Debug, Clone)]
pub struct RuntimeClock<R: Runtime>(pub R);

impl<R: Runtime> Clock for RuntimeClock<R> {
    fn now(&self) -> Duration {
        self.0.now()
    }
}

/// A problem details response the JSON debug mode or an HTTP-level refusal needs (wiki ARCH-RPC-Format, "JSON debug
/// mode" and "HTTP-level refusals"). The chassis renders it (decision 42).
#[derive(Debug, Clone, PartialEq)]
pub enum RpcProblem {
    /// A contract error (`! E`): status 422, type `rpc-contract-error`, with E's JSON as the member `error`.
    Contract(Value),
    /// A call that failed with a gRPC status: type `rpc-<status name>`, with the HTTP status of [`http_status`].
    Failed(Failure),
    /// The request is refused before a call starts: 405 (a method other than `POST`), 415 (a content type that is
    /// not served, or a streaming method in the JSON debug mode) or 505 (the binary mode over HTTP/1.1).
    Refused { status: u16, detail: String },
}

/// Builds the response for an [`RpcProblem`].
pub type ProblemRenderer = std::rc::Rc<dyn Fn(RpcProblem) -> arch_http::Response>;

/// The problem type code of a gRPC status in the JSON debug mode: `rpc-` and the status name in lowercase with
/// hyphens, for example `rpc-deadline-exceeded`. A code outside 1 to 16 has no name and is `rpc-unknown`, as a gRPC
/// client reads an unknown code as `UNKNOWN`.
pub fn problem_code(status: Status) -> String {
    match status.name() {
        Some(_) if status != Status::OK => format!("rpc-{}", status.slug()),
        _ => "rpc-unknown".to_string(),
    }
}

/// The HTTP status of a failed call in the JSON debug mode (wiki ARCH-RPC-Format, "JSON debug mode"; decision 45):
/// the spec's table for the statuses it lists, and the HTTP mapping of `google/rpc/code.proto` for the others. A code
/// with no name is 500, as `UNKNOWN` is.
pub fn http_status(status: Status) -> u16 {
    match status {
        Status::INVALID_ARGUMENT
        | Status::CANCELLED
        | Status::FAILED_PRECONDITION
        | Status::OUT_OF_RANGE => 400,
        Status::UNAUTHENTICATED => 401,
        Status::PERMISSION_DENIED => 403,
        Status::UNIMPLEMENTED | Status::NOT_FOUND => 404,
        Status::ALREADY_EXISTS | Status::ABORTED => 409,
        Status::RESOURCE_EXHAUSTED => 413,
        Status::UNAVAILABLE => 503,
        Status::DEADLINE_EXCEEDED => 504,
        _ => 500,
    }
}

/// The status a client reports when the stream is reset instead of ending with trailers (wiki ARCH-RPC-Format,
/// "Status codes", as gRPC's PROTOCOL-HTTP2.md maps RST_STREAM codes): CANCEL is `CANCELLED`, REFUSED_STREAM is
/// `UNAVAILABLE`, and every other code is `INTERNAL`.
pub fn reset_status(code: u32) -> Status {
    match code {
        arch_http::h2::code::CANCEL => Status::CANCELLED,
        arch_http::h2::code::REFUSED_STREAM => Status::UNAVAILABLE,
        _ => Status::INTERNAL,
    }
}

/// The status a client reports for a response that is not a gRPC response: its HTTP status mapped as gRPC's
/// http-grpc-status-mapping.md does (400 `INTERNAL`, 401 `UNAUTHENTICATED`, 403 `PERMISSION_DENIED`, 404
/// `UNIMPLEMENTED`, 429, 502, 503 and 504 `UNAVAILABLE`, anything else `UNKNOWN`).
pub fn http_to_status(http: u16) -> Status {
    match http {
        400 => Status::INTERNAL,
        401 => Status::UNAUTHENTICATED,
        403 => Status::PERMISSION_DENIED,
        404 => Status::UNIMPLEMENTED,
        429 | 502 | 503 | 504 => Status::UNAVAILABLE,
        _ => Status::UNKNOWN,
    }
}

/// Encodes `grpc-message` as gRPC's `Percent-Encoded` production does: the UTF-8 bytes of the text, with every byte
/// outside 0x20 to 0x7E, and `%` itself, written as `%XX` in uppercase hex.
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if (0x20..=0x7e).contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decodes `grpc-message`. A `%` not followed by two hex digits is kept as it is, and invalid UTF-8 is replaced, as
/// gRPC asks of a receiver ("must not fail"), so a bad message never hides the status.
pub fn percent_decode(text: &[u8]) -> String {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i] == b'%'
            && i + 2 < text.len()
            && let (Some(h), Some(l)) = (hex(text[i + 1]), hex(text[i + 2]))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(text[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grpc_message_percent_encoding() {
        assert_eq!(
            percent_encode("no 100% match: é"),
            "no 100%25 match: %C3%A9"
        );
        assert_eq!(
            percent_decode(b"no 100%25 match: %C3%A9"),
            "no 100% match: é"
        );
        // A broken escape and invalid UTF-8 are kept or replaced, never refused.
        assert_eq!(percent_decode(b"50%"), "50%");
        assert_eq!(percent_decode(b"%zz%4"), "%zz%4");
        assert_eq!(percent_decode(b"%FF"), "\u{fffd}");
        assert_eq!(percent_encode("a\nb"), "a%0Ab");
    }

    #[test]
    fn status_mappings() {
        assert_eq!(http_status(Status::DEADLINE_EXCEEDED), 504);
        assert_eq!(http_status(Status::NOT_FOUND), 404);
        assert_eq!(http_status(Status::ABORTED), 409);
        assert_eq!(http_status(Status::DATA_LOSS), 500);
        assert_eq!(http_status(Status(99)), 500);
        assert_eq!(problem_code(Status(99)), "rpc-unknown");
        assert_eq!(reset_status(8), Status::CANCELLED);
        assert_eq!(reset_status(7), Status::UNAVAILABLE);
        assert_eq!(reset_status(2), Status::INTERNAL);
        assert_eq!(http_to_status(503), Status::UNAVAILABLE);
        assert_eq!(http_to_status(415), Status::UNKNOWN);
        assert_eq!(
            problem_code(Status::DEADLINE_EXCEEDED),
            "rpc-deadline-exceeded"
        );
    }
}
