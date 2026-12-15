//! `arch-http`: our own HTTP server and minimal client for the service chassis (ARCH 4, JAM-671), on crossdb-rt.
//!
//! - HTTP/1.1 ([RFC 9112](https://www.rfc-editor.org/rfc/rfc9112)) and HTTP/2 ([RFC 9113](https://www.rfc-editor.org/rfc/rfc9113))
//!   with HPACK ([RFC 7541](https://www.rfc-editor.org/rfc/rfc7541)) on one port: [`server::serve`] reads each
//!   connection's first bytes and serves HTTP/2 if they are the connection preface, HTTP/1.1 otherwise (decision 5).
//! - Content is streamed both ways ([`Body`], decision 18).
//! - Limits and timeouts are [`Limits`] (decision 17); shutdown drains connections ([`Shutdown`], decision 20).
//! - [`client`]: a minimal HTTP/1.1 and HTTP/2 client, for the demo and tests.
//!
//! Everything runs on one crossdb-rt core: a server's connections and handlers stay on the core that accepted them.
//! The wire behavior is specified on the wiki page ARCH-Chassis-HTTP-Format.
//!
//! Rule 19 covers the parsers here (untrusted input). Their fuzz targets, HTTP/2 conformance runs and independent
//! review are on ARCH 4m (JAM-1067), deferred until the MVP ships.
#![forbid(unsafe_code)]

mod body;
pub mod client;
pub mod date;
mod h1;
pub mod h2;
pub mod hpack;
mod io;
pub mod local;
pub mod server;

use std::fmt;
use std::rc::Rc;
use std::time::Duration;

pub use body::{Body, BodyError, BodySender, BodySource, ReceiverGone};
pub use local::{LocalBoxFuture, Shutdown};

/// The protocol a request arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    Http10,
    Http11,
    Http2,
}

impl Version {
    pub fn as_str(self) -> &'static str {
        match self {
            Version::Http10 => "HTTP/1.0",
            Version::Http11 => "HTTP/1.1",
            Version::Http2 => "HTTP/2",
        }
    }
}

/// Header fields in order. Names are lowercase ASCII; values are the field's bytes, which RFC 9110 §5.5 allows to
/// hold `obs-text` octets that are not UTF-8.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Headers {
    fields: Vec<(String, Vec<u8>)>,
}

impl Headers {
    pub fn new() -> Headers {
        Headers::default()
    }

    /// Adds a field. `name` is lowercased.
    pub fn append(&mut self, name: &str, value: impl Into<Vec<u8>>) {
        self.fields.push((name.to_ascii_lowercase(), value.into()));
    }

    /// Replaces every field named `name` with one field.
    pub fn set(&mut self, name: &str, value: impl Into<Vec<u8>>) {
        self.remove(name);
        self.append(name, value);
    }

    pub fn remove(&mut self, name: &str) {
        self.fields.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
    }

    /// The first field named `name`.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.fields
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }

    /// The first field named `name`, if its value is UTF-8.
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(|v| std::str::from_utf8(v).ok())
    }

    /// Every field named `name`, in order.
    pub fn get_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [u8]> + 'a {
        self.fields
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.fields.iter().map(|(n, v)| (n.as_str(), v.as_slice()))
    }

    pub fn len(&self) -> usize {
        self.fields.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// A request as a handler sees it.
#[derive(Debug)]
pub struct Request {
    pub method: String,
    /// The path, still percent-encoded, starting with `/` (or `*` for `OPTIONS *`).
    pub path: String,
    /// The query, without its `?`.
    pub query: Option<String>,
    /// The `Host` field (HTTP/1.1) or `:authority` (HTTP/2), if present.
    pub authority: Option<String>,
    pub version: Version,
    pub headers: Headers,
    pub body: Body,
}

/// A response a handler returns.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Headers,
    pub body: Body,
}

impl Response {
    pub fn new(status: u16) -> Response {
        Response {
            status,
            headers: Headers::new(),
            body: Body::empty(),
        }
    }

    /// A response with content and its `Content-Type`.
    pub fn with_body(status: u16, content_type: &str, body: impl Into<Body>) -> Response {
        let mut r = Response::new(status);
        r.headers.set("content-type", content_type);
        r.body = body.into();
        r
    }
}

/// The reason phrase for a status code (RFC 9110 §15; 428, 429 and 511 from RFC 6585, 425 from RFC 8470, 451 from
/// RFC 7725), or "" for codes without one here. HTTP/2 has no reason
/// phrase; HTTP/1.1 clients ignore it (RFC 9112 §4).
pub fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        421 => "Misdirected Request",
        422 => "Unprocessable Content",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        511 => "Network Authentication Required",
        _ => "",
    }
}

/// A request the server answers itself, without calling the handler (wiki ARCH-Chassis-HTTP-Format, "Protocol
/// errors").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    BadRequest(String),
    RequestTimeout,
    PayloadTooLarge { limit: u64 },
    UriTooLong { limit: usize },
    HeaderFieldsTooLarge(String),
    NotImplemented(String),
    VersionNotSupported(String),
}

impl ProtocolError {
    pub fn status(&self) -> u16 {
        match self {
            ProtocolError::BadRequest(_) => 400,
            ProtocolError::RequestTimeout => 408,
            ProtocolError::PayloadTooLarge { .. } => 413,
            ProtocolError::UriTooLong { .. } => 414,
            ProtocolError::HeaderFieldsTooLarge(_) => 431,
            ProtocolError::NotImplemented(_) => 501,
            ProtocolError::VersionNotSupported(_) => 505,
        }
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtocolError::BadRequest(m) => f.write_str(m),
            ProtocolError::RequestTimeout => {
                f.write_str("the request's header section did not arrive in time")
            }
            ProtocolError::PayloadTooLarge { limit } => {
                write!(f, "the content is larger than {limit} bytes")
            }
            ProtocolError::UriTooLong { limit } => {
                write!(f, "the request target is longer than {limit} bytes")
            }
            ProtocolError::HeaderFieldsTooLarge(m) => f.write_str(m),
            ProtocolError::NotImplemented(m) => f.write_str(m),
            ProtocolError::VersionNotSupported(m) => f.write_str(m),
        }
    }
}

/// Limits and timeouts (wiki ARCH-Chassis-HTTP-Format, "Limits"; decision 17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub header_bytes: usize,
    pub target_bytes: usize,
    pub header_count: usize,
    pub body_bytes: u64,
    pub header_read: Duration,
    pub idle: Duration,
    pub h2_max_streams: u32,
    pub h2_initial_window: u32,
    pub h2_max_frame: u32,
    pub h2_header_table: u32,
    pub h2_max_header_list: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            header_bytes: 16 * 1024,
            target_bytes: 8 * 1024,
            header_count: 100,
            body_bytes: 1 << 20,
            header_read: Duration::from_secs(10),
            idle: Duration::from_secs(60),
            h2_max_streams: 100,
            h2_initial_window: 65_536,
            h2_max_frame: 16_384,
            h2_header_table: 4_096,
            h2_max_header_list: 16_384,
        }
    }
}

/// What answers requests.
pub type Handler = Rc<dyn Fn(Request) -> LocalBoxFuture<'static, Response>>;

/// Builds the response for a [`ProtocolError`]; the chassis renders problem details.
pub type ErrorRenderer = Rc<dyn Fn(&ProtocolError) -> Response>;

/// A request's content limit from its method, path (without the query) and header fields: `Some(bytes)`, or `None`
/// for no total limit (JAM-674 decision 43). The chassis gives RPC calls no total limit; their messages are limited
/// one by one.
pub type BodyLimit = Rc<dyn Fn(&str, &str, &Headers) -> Option<u64>>;

/// A server's configuration.
#[derive(Clone)]
pub struct ServerConfig {
    pub limits: Limits,
    pub handler: Handler,
    pub errors: ErrorRenderer,
    /// Seconds since the Unix epoch, for the `Date` field.
    pub wall_secs: Rc<dyn Fn() -> u64>,
    /// How long shutdown waits for connections to close (decision 20: 30 s).
    pub drain: Duration,
    /// Each request's content limit; without it, every request has [`Limits::body_bytes`].
    pub body_limit: Option<BodyLimit>,
}

impl ServerConfig {
    /// A configuration with the default limits, plain-text error bodies and a 30 s drain.
    pub fn new(handler: Handler, wall_secs: Rc<dyn Fn() -> u64>) -> ServerConfig {
        ServerConfig {
            limits: Limits::default(),
            handler,
            errors: Rc::new(|e: &ProtocolError| {
                Response::with_body(e.status(), "text/plain; charset=utf-8", e.to_string())
            }),
            wall_secs,
            drain: Duration::from_secs(30),
            body_limit: None,
        }
    }

    /// The content limit of a request with this method, path and header fields; `u64::MAX` for none.
    pub fn body_limit_for(&self, method: &str, path: &str, headers: &Headers) -> u64 {
        match &self.body_limit {
            None => self.limits.body_bytes,
            Some(f) => f(method, path, headers).unwrap_or(u64::MAX),
        }
    }
}

/// Whether `b` is a `tchar` (RFC 9110 §5.6.2).
pub(crate) fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Whether `v` is a valid field value after trimming (RFC 9110 §5.5): VCHAR, obs-text, SP and HTAB, not starting
/// or ending with whitespace.
pub(crate) fn valid_field_value(v: &[u8]) -> bool {
    v.iter()
        .all(|&b| b == b'\t' || b == b' ' || (0x21..=0x7e).contains(&b) || b >= 0x80)
        && !v.first().is_some_and(|b| *b == b' ' || *b == b'\t')
        && !v.last().is_some_and(|b| *b == b' ' || *b == b'\t')
}
