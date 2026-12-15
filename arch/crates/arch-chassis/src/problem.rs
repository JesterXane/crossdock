//! Problem details (RFC 9457; decision 14): the [`Problem`] trait, each module's table of problem types, and the
//! generated wiki page Problem-Types.

use crate::wire::{PROBLEM_JSON, ProblemDetails, valid_code};
use arch_http::{ProtocolError, Response};

/// An error a handler returns. Its code must be in its module's [`ProblemTable`].
pub trait Problem {
    /// The problem code (wiki ARCH-Chassis-HTTP-Format, "Problem details"), for example `chassis-not-found`.
    fn code(&self) -> &str;
    fn status(&self) -> u16;
    /// The problem type's fixed summary.
    fn title(&self) -> &str;
    /// This occurrence's explanation.
    fn detail(&self) -> Option<String> {
        None
    }
}

/// One problem type in a module's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProblemType {
    pub code: &'static str,
    pub status: u16,
    pub title: &'static str,
    /// When it happens and what a client can do, for the wiki page.
    pub description: &'static str,
}

/// A module's problem types (decision 14: the Problem-Types page is generated from these tables).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProblemTable {
    pub module: &'static str,
    pub types: &'static [ProblemType],
}

impl ProblemTable {
    pub fn get(&self, code: &str) -> Option<&'static ProblemType> {
        self.types.iter().find(|t| t.code == code)
    }

    /// Every code is a valid problem code that starts with the module's name, and codes are unique.
    pub fn check(&self) -> Result<(), String> {
        for (i, t) in self.types.iter().enumerate() {
            if !valid_code(t.code) || !t.code.starts_with(&format!("{}-", self.module)) {
                return Err(format!(
                    "{}: {} is not a problem code of module {}",
                    self.module, t.code, self.module
                ));
            }
            if !(400..=599).contains(&t.status) {
                return Err(format!(
                    "{}: {} has status {}, not an error status",
                    self.module, t.code, t.status
                ));
            }
            if self.types[..i].iter().any(|o| o.code == t.code) {
                return Err(format!("{}: {} is listed twice", self.module, t.code));
            }
        }
        Ok(())
    }
}

/// A problem of a known type, with an optional detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Raised {
    pub kind: &'static ProblemType,
    pub detail: Option<String>,
}

impl Raised {
    pub fn new(kind: &'static ProblemType, detail: impl Into<String>) -> Raised {
        Raised {
            kind,
            detail: Some(detail.into()),
        }
    }

    pub fn plain(kind: &'static ProblemType) -> Raised {
        Raised { kind, detail: None }
    }
}

impl Problem for Raised {
    fn code(&self) -> &str {
        self.kind.code
    }
    fn status(&self) -> u16 {
        self.kind.status
    }
    fn title(&self) -> &str {
        self.kind.title
    }
    fn detail(&self) -> Option<String> {
        self.detail.clone()
    }
}

/// The problem details object for `p`.
fn details(p: &dyn Problem) -> arch_json::Value {
    ProblemDetails {
        code: p.code().to_string(),
        title: p.title().to_string(),
        status: p.status(),
        detail: p.detail(),
    }
    .to_value()
}

/// The `application/problem+json` response for `p`.
pub fn response(p: &dyn Problem) -> Response {
    Response::with_body(p.status(), PROBLEM_JSON, details(p).to_text())
}

macro_rules! chassis_types {
    ($($name:ident = $code:literal, $status:literal, $title:literal, $desc:literal;)*) => {
        $(
            #[doc = $title]
            pub const $name: ProblemType = ProblemType { code: $code, status: $status, title: $title, description: $desc };
        )*
        /// The chassis's own problem types (wiki ARCH-Chassis-HTTP-Format, "Protocol errors").
        pub const CHASSIS: ProblemTable = ProblemTable { module: "chassis", types: &[$($name),*] };
    };
}

chassis_types! {
    BAD_REQUEST = "chassis-bad-request", 400, "The request is malformed",
        "The request line, a header field, the content's framing or the `Host` field is invalid, or the path is not valid percent-encoded UTF-8. The detail names what. Fix the request; on HTTP/1.1 the connection is closed.";
    INVALID_JSON = "chassis-invalid-json", 400, "The request content is not valid JSON",
        "A handler that reads JSON received content that is not valid JSON (RFC 8259) within the parser's limits: 128 levels of nesting and the body limit. The detail gives the error and its byte offset.";
    NOT_FOUND = "chassis-not-found", 404, "No route matches the request path",
        "No route of the service matches the path. Check the path against the service's API.";
    METHOD_NOT_ALLOWED = "chassis-method-not-allowed", 405, "The method is not allowed for this path",
        "A route matches the path, but not the method, or an RPC method was called with a method other than `POST`. The `Allow` header field lists the methods that are.";
    REQUEST_TIMEOUT = "chassis-request-timeout", 408, "The request took too long to arrive",
        "The request's header section did not arrive within the header read limit (10 s by default). The connection is closed.";
    PAYLOAD_TOO_LARGE = "chassis-payload-too-large", 413, "The request content is too large",
        "The request content is larger than the body limit (1 MiB by default), by its declared length or while it was read.";
    URI_TOO_LONG = "chassis-uri-too-long", 414, "The request target is too long",
        "The request target is longer than 8 KiB. The connection is closed.";
    UNSUPPORTED_MEDIA_TYPE = "chassis-unsupported-media-type", 415, "The request content type is not supported",
        "A handler that reads JSON received a `Content-Type` other than `application/json`; or an RPC method was called with a content type other than `application/grpc+cxw` or `application/json`, or a streaming RPC method was called in the JSON debug mode, which serves unary methods only ([ARCH-RPC-Format](ARCH-RPC-Format)).";
    HEADER_FIELDS_TOO_LARGE = "chassis-header-fields-too-large", 431, "The request header fields are too large",
        "The header section is larger than its limit (16 KiB by default), or has more than 100 fields.";
    INTERNAL = "chassis-internal", 500, "The service failed to handle the request",
        "A handler panicked. The detail names its route, for example `the handler of GET /items/{id} panicked`.";
    NOT_IMPLEMENTED = "chassis-not-implemented", 501, "The transfer coding is not supported",
        "The request uses a transfer coding other than `chunked`.";
    VERSION_NOT_SUPPORTED = "chassis-version-not-supported", 505, "The HTTP version is not supported",
        "An HTTP/1.x request line named a major version other than 1, or an RPC method was called in the binary mode (`application/grpc+cxw`) over HTTP/1.1, which serves only the JSON debug mode. HTTP/2 is served with prior knowledge on the same port.";
}

macro_rules! rpc_types {
    ($($name:ident = $code:literal, $status:literal, $title:literal, $desc:literal;)*) => {
        $(
            #[doc = $title]
            pub const $name: ProblemType = ProblemType { code: $code, status: $status, title: $title, description: $desc };
        )*
        /// The problem types of RPC calls in the JSON debug mode (wiki ARCH-RPC-Format, "JSON debug mode"; JAM-674
        /// decisions 42 and 45): the contract error, and one per gRPC status.
        pub const RPC: ProblemTable = ProblemTable { module: "rpc", types: &[$($name),*] };
    };
}

rpc_types! {
    RPC_CONTRACT_ERROR = "rpc-contract-error", 422, "Contract error",
        "The method failed with its contract error (`! E` in its contract). The extension member `error` holds the error's JSON.";
    RPC_CANCELLED = "rpc-cancelled", 400, "The call was cancelled",
        "gRPC status 1 (`CANCELLED`): the call was cancelled before it ended.";
    RPC_UNKNOWN = "rpc-unknown", 500, "The call failed with an unknown error",
        "gRPC status 2 (`UNKNOWN`), or a status code outside 1 to 16, which a gRPC client reads as `UNKNOWN`.";
    RPC_INVALID_ARGUMENT = "rpc-invalid-argument", 400, "The request is not valid",
        "gRPC status 3 (`INVALID_ARGUMENT`): the request body is not the request record's JSON (an unknown or repeated member, a missing required field or a value of the wrong type), the `grpc-timeout` is not valid, or the method refused an argument. The detail says which.";
    RPC_DEADLINE_EXCEEDED = "rpc-deadline-exceeded", 504, "The deadline passed",
        "gRPC status 4 (`DEADLINE_EXCEEDED`): the call did not end before the deadline its `grpc-timeout` set.";
    RPC_NOT_FOUND = "rpc-not-found", 404, "Not found",
        "gRPC status 5 (`NOT_FOUND`): something the call needs does not exist.";
    RPC_ALREADY_EXISTS = "rpc-already-exists", 409, "Already exists",
        "gRPC status 6 (`ALREADY_EXISTS`): something the call creates already exists.";
    RPC_PERMISSION_DENIED = "rpc-permission-denied", 403, "Permission denied",
        "gRPC status 7 (`PERMISSION_DENIED`): the caller may not make this call.";
    RPC_RESOURCE_EXHAUSTED = "rpc-resource-exhausted", 413, "A resource is exhausted",
        "gRPC status 8 (`RESOURCE_EXHAUSTED`): for example, the request body is larger than the message limit (4 MiB by default).";
    RPC_FAILED_PRECONDITION = "rpc-failed-precondition", 400, "A precondition failed",
        "gRPC status 9 (`FAILED_PRECONDITION`): the system is not in the state the call needs.";
    RPC_ABORTED = "rpc-aborted", 409, "The call was aborted",
        "gRPC status 10 (`ABORTED`): the call was aborted, for example by a concurrency conflict.";
    RPC_OUT_OF_RANGE = "rpc-out-of-range", 400, "Out of range",
        "gRPC status 11 (`OUT_OF_RANGE`): an argument is past the valid range.";
    RPC_UNIMPLEMENTED = "rpc-unimplemented", 404, "The method is not implemented",
        "gRPC status 12 (`UNIMPLEMENTED`): the service does not implement the method.";
    RPC_INTERNAL = "rpc-internal", 500, "The service failed",
        "gRPC status 13 (`INTERNAL`): for example, the method's handler panicked.";
    RPC_UNAVAILABLE = "rpc-unavailable", 503, "The service is unavailable",
        "gRPC status 14 (`UNAVAILABLE`): the service, or one it calls, cannot serve the call now. A client may retry.";
    RPC_DATA_LOSS = "rpc-data-loss", 500, "Data was lost",
        "gRPC status 15 (`DATA_LOSS`): data was lost or corrupted.";
    RPC_UNAUTHENTICATED = "rpc-unauthenticated", 401, "Not authenticated",
        "gRPC status 16 (`UNAUTHENTICATED`): the call has no valid credentials.";
}

/// The response for an RPC problem (decisions 42, 45 and 46): a contract error is `rpc-contract-error` with the
/// member `error`; a failed call is the `rpc-` type of its status, with its message as the detail; a refusal is the
/// chassis's type for its HTTP status.
pub fn rpc_response(p: arch_rpc::RpcProblem) -> Response {
    use arch_rpc::RpcProblem;
    match p {
        RpcProblem::Contract(error) => {
            let mut v = details(&Raised::plain(&RPC_CONTRACT_ERROR));
            if let arch_json::Value::Object(m) = &mut v {
                m.push(("error".into(), error));
            }
            Response::with_body(RPC_CONTRACT_ERROR.status, PROBLEM_JSON, v.to_text())
        }
        RpcProblem::Failed(f) => {
            let code = arch_rpc::problem_code(f.status);
            let kind = RPC.get(&code).unwrap_or(&RPC_UNKNOWN);
            // A code with no name is named in the detail, since its type is `rpc-unknown`.
            let detail = if (1..=16).contains(&f.status.0) {
                f.message
            } else {
                format!("status {}: {}", f.status.0, f.message)
            };
            response(&Raised::new(kind, detail))
        }
        RpcProblem::Refused { status, detail } => {
            let kind = match status {
                405 => &METHOD_NOT_ALLOWED,
                415 => &UNSUPPORTED_MEDIA_TYPE,
                505 => &VERSION_NOT_SUPPORTED,
                _ => &BAD_REQUEST,
            };
            response(&Raised::new(kind, detail))
        }
    }
}

/// The problem for a request the HTTP server answered itself.
pub fn protocol_problem(e: &ProtocolError) -> Raised {
    let kind = match e {
        ProtocolError::BadRequest(_) => &BAD_REQUEST,
        ProtocolError::RequestTimeout => &REQUEST_TIMEOUT,
        ProtocolError::PayloadTooLarge { .. } => &PAYLOAD_TOO_LARGE,
        ProtocolError::UriTooLong { .. } => &URI_TOO_LONG,
        ProtocolError::HeaderFieldsTooLarge(_) => &HEADER_FIELDS_TOO_LARGE,
        ProtocolError::NotImplemented(_) => &NOT_IMPLEMENTED,
        ProtocolError::VersionNotSupported(_) => &VERSION_NOT_SUPPORTED,
    };
    Raised::new(kind, e.to_string())
}

/// One problem type as the Problem-Types page lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageType<'a> {
    pub code: &'a str,
    pub status: u16,
    pub title: &'a str,
    pub description: &'a str,
}

/// One module's section of the Problem-Types page: a [`ProblemTable`] in code (the chassis's), or a service's
/// problem catalog file (ARCH 5; wiki ARCH-Problem-Catalog-Format), which `arch-fitness` reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageModule<'a> {
    pub module: &'a str,
    pub types: Vec<PageType<'a>>,
}

impl<'a> From<&'a ProblemTable> for PageModule<'a> {
    fn from(t: &'a ProblemTable) -> PageModule<'a> {
        PageModule {
            module: t.module,
            types: t
                .types
                .iter()
                .map(|p| PageType {
                    code: p.code,
                    status: p.status,
                    title: p.title,
                    description: p.description,
                })
                .collect(),
        }
    }
}

/// The wiki page Problem-Types, generated from `modules` (decision 14), in the order given. Each code is a level-3
/// heading, which GitHub turns into the anchor the problem type URI names.
pub fn problem_types_page(modules: &[PageModule<'_>]) -> String {
    let mut out = String::new();
    out.push_str("# Problem Types\n\n");
    out.push_str("_Generated by `arch-fitness pages` from the chassis's problem tables (ARCH 4, JAM-671; its RPC types, ARCH 7, JAM-674) and each service's problem catalog, `problems.cxp` (ARCH 5, JAM-672; [ARCH-Problem-Catalog-Format](ARCH-Problem-Catalog-Format)). Do not edit by hand._\n\n");
    out.push_str("Every error a chassis service returns is a problem details object (RFC 9457) whose `type` is this page with the problem code as its anchor, and whose `code` member is the code itself. The format is on [ARCH-Chassis-HTTP-Format](ARCH-Chassis-HTTP-Format).\n");
    for t in modules {
        out.push_str(&format!("\n## Module `{}`\n\n", t.module));
        out.push_str("| Code | Status | Title |\n| -- | -- | -- |\n");
        for p in &t.types {
            out.push_str(&format!(
                "| [`{}`](#{}) | {} | {} |\n",
                p.code, p.code, p.status, p.title
            ));
        }
        for p in &t.types {
            let status = match arch_http::reason(p.status) {
                "" => p.status.to_string(),
                phrase => format!("{} {phrase}", p.status),
            };
            out.push_str(&format!(
                "\n### {}\n\n**{status}.** {}\n\n{}\n",
                p.code, p.title, p.description
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chassis_table_is_valid_and_matches_the_status_codes() {
        CHASSIS.check().unwrap();
        RPC.check().unwrap();
        // Every named gRPC status has its type, with the HTTP status arch-rpc gives it.
        for c in 1..=16 {
            let s = arch_wire::Status(c);
            let t = RPC.get(&arch_rpc::problem_code(s)).unwrap();
            assert_eq!(t.status, arch_rpc::http_status(s), "{}", t.code);
        }
        for e in [
            ProtocolError::BadRequest("x".into()),
            ProtocolError::RequestTimeout,
            ProtocolError::PayloadTooLarge { limit: 1 },
            ProtocolError::UriTooLong { limit: 1 },
            ProtocolError::HeaderFieldsTooLarge("x".into()),
            ProtocolError::NotImplemented("x".into()),
            ProtocolError::VersionNotSupported("x".into()),
        ] {
            assert_eq!(protocol_problem(&e).status(), e.status());
        }
    }

    #[test]
    fn bad_tables_are_refused() {
        const T: &[ProblemType] = &[ProblemType {
            code: "other-x",
            status: 400,
            title: "t",
            description: "d",
        }];
        assert!(
            ProblemTable {
                module: "demo",
                types: T
            }
            .check()
            .is_err()
        );
        const D: &[ProblemType] = &[
            ProblemType {
                code: "demo-x",
                status: 400,
                title: "t",
                description: "d",
            },
            ProblemType {
                code: "demo-x",
                status: 400,
                title: "t",
                description: "d",
            },
        ];
        assert!(
            ProblemTable {
                module: "demo",
                types: D
            }
            .check()
            .is_err()
        );
        const S: &[ProblemType] = &[ProblemType {
            code: "demo-x",
            status: 200,
            title: "t",
            description: "d",
        }];
        assert!(
            ProblemTable {
                module: "demo",
                types: S
            }
            .check()
            .is_err()
        );
    }

    #[test]
    fn response_is_problem_json() {
        let r = response(&Raised::new(&NOT_FOUND, "no route for /x"));
        assert_eq!(r.status, 404);
        assert_eq!(r.headers.get_str("content-type"), Some(PROBLEM_JSON));
    }

    #[test]
    fn page_has_an_anchor_per_code() {
        let page = problem_types_page(&[PageModule::from(&CHASSIS)]);
        assert!(page.contains("\n### chassis-not-found\n"));
        assert!(page.contains("[`chassis-not-found`](#chassis-not-found)"));
    }
}
