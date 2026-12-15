//! Format `chassis-http/1` (wiki ARCH-Chassis-HTTP-Format, "Bodies"): the liveness, readiness and problem details
//! bodies, their canonical writer and their reader. Golden files: `golden/chassis-http/v1/`.

use arch_json::{Limits, Value};

/// The base of every problem type URI (decision 14); the problem code is the fragment.
pub const PROBLEM_TYPE_BASE: &str = "https://github.com/JesterXane/crossdock/wiki/Problem-Types#";

/// `application/json`.
pub const JSON: &str = "application/json";
/// `application/problem+json` (RFC 9457 §3).
pub const PROBLEM_JSON: &str = "application/problem+json";

/// The liveness body: `{"status":"live"}`.
pub fn liveness() -> String {
    Value::Object(vec![("status".into(), Value::str("live"))]).to_text()
}

/// One readiness check's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckState {
    pub name: String,
    pub ready: bool,
    /// Present only when `ready` is false.
    pub detail: Option<String>,
}

/// The readiness body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Readiness {
    pub checks: Vec<CheckState>,
}

impl Readiness {
    /// Ready when every check passes.
    pub fn ready(&self) -> bool {
        self.checks.iter().all(|c| c.ready)
    }

    /// 200 when ready, 503 otherwise.
    pub fn status_code(&self) -> u16 {
        if self.ready() { 200 } else { 503 }
    }

    /// The canonical text.
    pub fn to_text(&self) -> String {
        let checks = self
            .checks
            .iter()
            .map(|c| {
                let mut m = vec![
                    ("name".to_string(), Value::str(&c.name)),
                    ("ready".to_string(), Value::Bool(c.ready)),
                ];
                if let (false, Some(d)) = (c.ready, &c.detail) {
                    m.push(("detail".into(), Value::str(d)));
                }
                Value::Object(m)
            })
            .collect();
        Value::Object(vec![
            (
                "status".into(),
                Value::str(if self.ready() { "ready" } else { "not-ready" }),
            ),
            ("checks".into(), Value::Array(checks)),
        ])
        .to_text()
    }

    /// Reads a readiness body. Unknown members are ignored (wiki "Versioning").
    pub fn parse(bytes: &[u8]) -> Result<Readiness, String> {
        let v = arch_json::parse(bytes, &Limits::default()).map_err(|e| e.to_string())?;
        let status = v
            .get("status")
            .and_then(Value::as_str)
            .ok_or("status is missing or not a string")?;
        let checks = v
            .get("checks")
            .and_then(Value::as_array)
            .ok_or("checks is missing or not an array")?;
        let mut out = Vec::new();
        for c in checks {
            let name = c
                .get("name")
                .and_then(Value::as_str)
                .ok_or("a check has no name")?;
            let ready = c
                .get("ready")
                .and_then(Value::as_bool)
                .ok_or("a check has no ready flag")?;
            let detail = match c.get("detail") {
                None => None,
                Some(d) => Some(
                    d.as_str()
                        .ok_or("a check's detail is not a string")?
                        .to_string(),
                ),
            };
            if ready && detail.is_some() {
                return Err(format!("check {name} is ready but has a detail"));
            }
            out.push(CheckState {
                name: name.into(),
                ready,
                detail,
            });
        }
        let r = Readiness { checks: out };
        let want = if r.ready() { "ready" } else { "not-ready" };
        if status != want {
            return Err(format!("status is {status:?} but the checks say {want:?}"));
        }
        Ok(r)
    }
}

/// A problem details object (RFC 9457) with the chassis's `code` extension member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemDetails {
    pub code: String,
    pub title: String,
    pub status: u16,
    pub detail: Option<String>,
}

impl ProblemDetails {
    /// The `type` member: the problem code as an anchor on the Problem-Types wiki page.
    pub fn type_uri(&self) -> String {
        format!("{PROBLEM_TYPE_BASE}{}", self.code)
    }

    /// The canonical text: type, title, status, detail (if any), code.
    pub fn to_text(&self) -> String {
        self.to_value().to_text()
    }

    /// The object, members in the canonical order.
    pub fn to_value(&self) -> Value {
        let mut m = vec![
            ("type".to_string(), Value::str(self.type_uri())),
            ("title".to_string(), Value::str(&self.title)),
            ("status".to_string(), Value::uint(u64::from(self.status))),
        ];
        if let Some(d) = &self.detail {
            m.push(("detail".into(), Value::str(d)));
        }
        m.push(("code".into(), Value::str(&self.code)));
        Value::Object(m)
    }

    /// Reads a problem details body. Unknown members are ignored (RFC 9457 §3.2).
    pub fn parse(bytes: &[u8]) -> Result<ProblemDetails, String> {
        let v = arch_json::parse(bytes, &Limits::default()).map_err(|e| e.to_string())?;
        let s = |name: &str| v.get(name).and_then(Value::as_str).map(str::to_string);
        let code = s("code").ok_or("code is missing or not a string")?;
        let ty = s("type").ok_or("type is missing or not a string")?;
        let title = s("title").ok_or("title is missing or not a string")?;
        let status = v
            .get("status")
            .and_then(Value::as_u64)
            .filter(|s| (100..=599).contains(s))
            .ok_or("status is not a status code")? as u16;
        let detail = match v.get("detail") {
            None => None,
            Some(d) => Some(d.as_str().ok_or("detail is not a string")?.to_string()),
        };
        if !valid_code(&code) {
            return Err(format!("{code:?} is not a problem code"));
        }
        let p = ProblemDetails {
            code,
            title,
            status,
            detail,
        };
        if ty != p.type_uri() {
            return Err(format!("type {ty:?} does not match code {:?}", p.code));
        }
        Ok(p)
    }
}

/// Whether `code` is a problem code: 3 to 64 characters, lowercase ASCII letters, digits and `-`, a module name
/// (starting with a letter), a `-`, and the rest (wiki ARCH-Chassis-HTTP-Format, "Problem details").
pub fn valid_code(code: &str) -> bool {
    (3..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && code.as_bytes()[0].is_ascii_lowercase()
        && code
            .split_once('-')
            .is_some_and(|(m, rest)| !m.is_empty() && !rest.is_empty())
        && !code.ends_with('-')
        && !code.contains("--")
}

/// Whether `name` is a readiness check or telemetry name: 1 to 64 characters, lowercase ASCII letters, digits and
/// `-`.
pub fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn golden(name: &str) -> Vec<u8> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("golden/chassis-http/v1")
            .join(name);
        std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    fn not_ready() -> Readiness {
        Readiness {
            checks: vec![
                CheckState {
                    name: "startup".into(),
                    ready: true,
                    detail: None,
                },
                CheckState {
                    name: "warm-up".into(),
                    ready: false,
                    detail: Some("cache is loading".into()),
                },
                CheckState {
                    name: "broker".into(),
                    ready: false,
                    detail: None,
                },
            ],
        }
    }

    fn with_detail() -> ProblemDetails {
        ProblemDetails {
            code: "chassis-not-found".into(),
            title: "No route matches the request path".into(),
            status: 404,
            detail: Some("no route for /items/42/parts".into()),
        }
    }

    fn plain() -> ProblemDetails {
        ProblemDetails {
            code: "chassis-payload-too-large".into(),
            title: "The request content is too large".into(),
            status: 413,
            detail: None,
        }
    }

    fn escapes() -> ProblemDetails {
        ProblemDetails {
            code: "chassis-bad-request".into(),
            title: "The request is malformed".into(),
            status: 400,
            detail: Some(
                "quote \" backslash \\ newline \n tab \t nul \u{0} unit \u{1f} é 𝄞".into(),
            ),
        }
    }

    #[test]
    fn writer_matches_the_golden_files() {
        assert_eq!(liveness().as_bytes(), golden("live.json"));
        let ready = Readiness {
            checks: vec![CheckState {
                name: "startup".into(),
                ready: true,
                detail: None,
            }],
        };
        assert_eq!(ready.to_text().as_bytes(), golden("ready.json"));
        assert_eq!(not_ready().to_text().as_bytes(), golden("not-ready.json"));
        assert_eq!(
            with_detail().to_text().as_bytes(),
            golden("problem-detail.json")
        );
        assert_eq!(plain().to_text().as_bytes(), golden("problem-plain.json"));
        assert_eq!(
            escapes().to_text().as_bytes(),
            golden("problem-escapes.json")
        );
    }

    #[test]
    fn reader_reads_the_golden_files() {
        assert_eq!(
            Readiness::parse(&golden("not-ready.json")).unwrap(),
            not_ready()
        );
        assert!(Readiness::parse(&golden("ready.json")).unwrap().ready());
        assert_eq!(
            ProblemDetails::parse(&golden("problem-detail.json")).unwrap(),
            with_detail()
        );
        assert_eq!(
            ProblemDetails::parse(&golden("problem-plain.json")).unwrap(),
            plain()
        );
        assert_eq!(
            ProblemDetails::parse(&golden("problem-escapes.json")).unwrap(),
            escapes()
        );
        let live = arch_json::parse(&golden("live.json"), &Limits::default()).unwrap();
        assert_eq!(live.get("status").and_then(Value::as_str), Some("live"));
    }

    #[test]
    fn reader_ignores_unknown_members_and_checks_the_rest() {
        let later = br#"{"type":"https://github.com/JesterXane/crossdock/wiki/Problem-Types#chassis-not-found","title":"t","status":404,"code":"chassis-not-found","instance":"/x","retry":3}"#;
        assert_eq!(ProblemDetails::parse(later).unwrap().status, 404);
        let wrong_type =
            br#"{"type":"about:blank","title":"t","status":404,"code":"chassis-not-found"}"#;
        assert!(ProblemDetails::parse(wrong_type).is_err());
        assert!(
            Readiness::parse(br#"{"status":"ready","checks":[{"name":"a","ready":false}]}"#)
                .is_err()
        );
        assert!(
            Readiness::parse(
                br#"{"status":"not-ready","checks":[{"name":"a","ready":false}],"since":1}"#
            )
            .is_ok()
        );
    }

    #[test]
    fn codes_and_names() {
        for ok in ["chassis-not-found", "demo-x", "a1-b2"] {
            assert!(valid_code(ok), "{ok}");
        }
        for bad in [
            "chassis",
            "-x",
            "x-",
            "Chassis-x",
            "a--b",
            "1a-b",
            "chassis_not",
            "",
        ] {
            assert!(!valid_code(bad), "{bad}");
        }
        assert!(valid_name("warm-up"));
        assert!(!valid_name("Warm"));
        assert!(!valid_name(""));
    }
}
