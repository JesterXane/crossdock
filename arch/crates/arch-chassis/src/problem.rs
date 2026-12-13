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

/// The `application/problem+json` response for `p`.
pub fn response(p: &dyn Problem) -> Response {
    let body = ProblemDetails {
        code: p.code().to_string(),
        title: p.title().to_string(),
        status: p.status(),
        detail: p.detail(),
    }
    .to_text();
    Response::with_body(p.status(), PROBLEM_JSON, body)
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
        "A route matches the path, but not the method. The `Allow` header field lists the methods that are.";
    REQUEST_TIMEOUT = "chassis-request-timeout", 408, "The request took too long to arrive",
        "The request's header section did not arrive within the header read limit (10 s by default). The connection is closed.";
    PAYLOAD_TOO_LARGE = "chassis-payload-too-large", 413, "The request content is too large",
        "The request content is larger than the body limit (1 MiB by default), by its declared length or while it was read.";
    URI_TOO_LONG = "chassis-uri-too-long", 414, "The request target is too long",
        "The request target is longer than 8 KiB. The connection is closed.";
    UNSUPPORTED_MEDIA_TYPE = "chassis-unsupported-media-type", 415, "The request content type is not supported",
        "A handler that reads JSON received a `Content-Type` other than `application/json`.";
    HEADER_FIELDS_TOO_LARGE = "chassis-header-fields-too-large", 431, "The request header fields are too large",
        "The header section is larger than its limit (16 KiB by default), or has more than 100 fields.";
    INTERNAL = "chassis-internal", 500, "The service failed to handle the request",
        "A handler panicked. The detail names its route, for example `the handler of GET /items/{id} panicked`.";
    NOT_IMPLEMENTED = "chassis-not-implemented", 501, "The transfer coding is not supported",
        "The request uses a transfer coding other than `chunked`.";
    VERSION_NOT_SUPPORTED = "chassis-version-not-supported", 505, "The HTTP version is not supported",
        "An HTTP/1.x request line named a major version other than 1. HTTP/2 is served with prior knowledge on the same port.";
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
    out.push_str("_Generated by `arch-fitness pages` from the chassis's problem table (ARCH 4, JAM-671) and each service's problem catalog, `problems.cxp` (ARCH 5, JAM-672; [ARCH-Problem-Catalog-Format](ARCH-Problem-Catalog-Format)). Do not edit by hand._\n\n");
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
