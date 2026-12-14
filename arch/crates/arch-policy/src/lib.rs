//! `arch-policy`: the resilience policy catalog, `contracts/policies.cxr`, format `resilience-policy/1` (wiki
//! ARCH-Resilience-Policy-Format, approved 2026-12-14 in JAM-680 before this reader was written; rule 14).
//!
//! [`parse`] reads one file: the lexical rules and entry forms (through `decl-lex`, as for `service.cxd`), then the
//! schema, into a [`Catalog`]. It stops at the first error. [`print`] is the fixed text form the golden `.expected`
//! files hold. [`generate_rust`] and [`generate_csharp`] write the two generated files `arch-policygen` keeps in the
//! repo (wiki "Generated code"): nothing reads the catalog at runtime.
#![forbid(unsafe_code)]

pub use decl_lex::{Error, Pos};
use decl_lex::{Field, Node, Text};

/// The largest catalog file, in bytes.
pub const MAX_LEN: usize = 64 * 1024;
/// The repo's catalog, relative to the repository root.
pub const CATALOG_PATH: &str = "contracts/policies.cxr";
/// The most policies one file may list.
pub const MAX_POLICIES: usize = 256;
/// The longest policy name, in characters.
pub const MAX_NAME: usize = 64;
/// The longest duration, in milliseconds: one hour.
pub const MAX_DURATION_MS: u64 = 3_600_000;

/// The stable error codes: the lexical ones from `decl-lex`, and the schema's own.
pub mod code {
    pub use decl_lex::code::*;
    /// A key the format does not allow in that place.
    pub const UNKNOWN_KEY: &str = "unknown-key";
    /// A required key is absent, or not where the format puts it.
    pub const MISSING_KEY: &str = "missing-key";
    /// A value that does not match its type or range.
    pub const BAD_VALUE: &str = "bad-value";
    /// A policy name listed twice.
    pub const DUPLICATE_NAME: &str = "duplicate-name";
    /// A policy with no stage, or `retry` without `budget` or the other way round.
    pub const BAD_STAGES: &str = "bad-stages";
    /// A `format` this reader does not support.
    pub const FORMAT_VERSION: &str = "format-version";

    /// Every code.
    pub const ALL: [&str; 13] = [
        ENCODING,
        TOO_LARGE,
        LINE_ENDING,
        TAB,
        INDENT,
        SYNTAX,
        DUPLICATE_KEY,
        UNKNOWN_KEY,
        MISSING_KEY,
        BAD_VALUE,
        DUPLICATE_NAME,
        BAD_STAGES,
        FORMAT_VERSION,
    ];
}

/// The bulkhead stage (Resilience4j's SemaphoreBulkhead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bulkhead {
    pub max_concurrent: u32,
    pub max_wait_ms: u64,
}

/// The breaker's sliding window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    /// The last N recorded outcomes.
    Count(u32),
    /// The outcomes of the last N seconds, in one-second buckets.
    TimeSeconds(u32),
}

/// The circuit breaker stage (Resilience4j's CircuitBreaker).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Breaker {
    pub window: Window,
    pub minimum_calls: u32,
    /// Percent, 1 to 100.
    pub failure_rate: u32,
    /// Percent, 1 to 100.
    pub slow_call_rate: u32,
    pub slow_call_duration_ms: u64,
    pub open_wait_ms: u64,
    pub half_open_calls: u32,
}

/// The jitter kinds; format 1 has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jitter {
    Full,
}

/// The retry stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// Attempts in all, the first included: 2 to 10.
    pub max_attempts: u32,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    /// In hundredths: `2` is 200.
    pub multiplier_hundredths: u32,
    pub jitter: Jitter,
}

/// The retry budget (Finagle's RetryBudget, in integer arithmetic).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Percent, 0 to 100.
    pub percent: u32,
    pub min_per_second: u32,
    pub window_seconds: u32,
}

/// One policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub name: String,
    /// Where its `- name:` item starts.
    pub pos: Pos,
    pub attempt_timeout_ms: Option<u64>,
    pub bulkhead: Option<Bulkhead>,
    pub breaker: Option<Breaker>,
    pub retry: Option<Retry>,
    pub budget: Option<Budget>,
}

/// A parsed catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    pub policies: Vec<Policy>,
}

impl Catalog {
    /// The policy with this name.
    pub fn find(&self, name: &str) -> Option<&Policy> {
        self.policies.iter().find(|p| p.name == name)
    }
}

type R<T> = Result<T, Error>;

const ROOT_KEYS: [&str; 2] = ["format", "policies"];
const POLICY_KEYS: [&str; 6] = [
    "name",
    "attempt-timeout",
    "bulkhead",
    "breaker",
    "retry",
    "budget",
];
const BULKHEAD_KEYS: [&str; 2] = ["max-concurrent", "max-wait"];
const BREAKER_KEYS: [&str; 7] = [
    "window",
    "minimum-calls",
    "failure-rate",
    "slow-call-rate",
    "slow-call-duration",
    "open-wait",
    "half-open-calls",
];
const RETRY_KEYS: [&str; 5] = [
    "max-attempts",
    "initial-backoff",
    "max-backoff",
    "multiplier",
    "jitter",
];
const BUDGET_KEYS: [&str; 3] = ["percent", "min-per-second", "window"];

/// Parses one catalog file's bytes.
pub fn parse(bytes: &[u8]) -> Result<Catalog, Error> {
    let text = decl_lex::check_source(bytes, MAX_LEN)?;
    let root = decl_lex::parse(text)?;
    catalog(&root)
}

/// Whether `name` is a policy name: `[a-z][a-z0-9]*(-[a-z0-9]+)*`, 1 to 64 characters.
pub fn valid_name(name: &str) -> bool {
    (1..=MAX_NAME).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.ends_with('-')
        && !name.contains("--")
}

fn catalog(root: &Node<'_>) -> R<Catalog> {
    let start = Pos::new(1, 1);
    let Node::Map(fields) = root else {
        return Err(Error::new(
            code::BAD_VALUE,
            start,
            "a catalog is a block of 'key: value' entries, not a list",
        ));
    };
    let Some(first) = fields.first() else {
        return Err(Error::new(
            code::MISSING_KEY,
            start,
            "the file has no entries; it must start with 'format: 1'",
        ));
    };
    if first.key != "format" {
        return Err(Error::new(
            code::MISSING_KEY,
            first.pos,
            "the first entry must be 'format: 1'",
        ));
    }
    let ft = text(first)?;
    let format = plain(ft)
        .and_then(number)
        .ok_or_else(|| bad(ft, "format", "a format number"))?;
    if format != 1 {
        return Err(Error::new(
            code::FORMAT_VERSION,
            ft.pos,
            format!("format {format} is not supported by this reader (it reads format 1)"),
        ));
    }
    only(fields, &ROOT_KEYS, "a catalog")?;
    let pf = required(fields, "policies", start, "a catalog")?;
    let Node::List(items) = &pf.value else {
        return Err(Error::new(
            code::BAD_VALUE,
            pf.pos,
            format!(
                "'policies' takes a list of '- name:' items, not a {}",
                pf.value.kind()
            ),
        ));
    };
    if items.len() > MAX_POLICIES {
        return Err(Error::new(
            code::BAD_VALUE,
            items[MAX_POLICIES].pos,
            format!("a catalog lists at most {MAX_POLICIES} policies"),
        ));
    }
    let mut policies: Vec<Policy> = Vec::with_capacity(items.len());
    for item in items {
        let Node::Map(fields) = &item.value else {
            return Err(Error::new(
                code::BAD_VALUE,
                item.pos,
                format!(
                    "each 'policies' item is a block that starts with '- name:', not a {}",
                    item.value.kind()
                ),
            ));
        };
        match fields.first() {
            Some(f) if f.key == "name" => {}
            _ => {
                return Err(Error::new(
                    code::MISSING_KEY,
                    item.pos,
                    "each policy starts with '- name:'",
                ));
            }
        }
        only(fields, &POLICY_KEYS, "a policy")?;
        let nt = text(&fields[0])?;
        let name = plain(nt)
            .filter(|n| valid_name(n))
            .ok_or_else(|| {
                bad(
                    nt,
                    "name",
                    "a policy name: lowercase letters, digits and single '-', starting with a letter, at most 64 characters",
                )
            })?
            .to_string();
        if policies.iter().any(|p| p.name == name) {
            return Err(Error::new(
                code::DUPLICATE_NAME,
                nt.pos,
                format!("the policy {name} is listed twice"),
            ));
        }
        policies.push(policy(name, item.pos, fields)?);
    }
    if policies.is_empty() {
        return Err(Error::new(
            code::BAD_VALUE,
            pf.pos,
            "'policies' lists at least one policy",
        ));
    }
    Ok(Catalog { policies })
}

fn policy(name: String, pos: Pos, fields: &[Field<'_>]) -> R<Policy> {
    let attempt_timeout_ms = match field(fields, "attempt-timeout") {
        Some(f) => Some(duration(f, 1, MAX_DURATION_MS)?),
        None => None,
    };
    let bulkhead = match field(fields, "bulkhead") {
        Some(f) => {
            let b = block(f, &BULKHEAD_KEYS, "a bulkhead block")?;
            Some(Bulkhead {
                max_concurrent: count(req(b, f, "max-concurrent")?, 1, 10_000)?,
                max_wait_ms: duration(req(b, f, "max-wait")?, 0, MAX_DURATION_MS)?,
            })
        }
        None => None,
    };
    let breaker = match field(fields, "breaker") {
        Some(f) => {
            let b = block(f, &BREAKER_KEYS, "a breaker block")?;
            let wf = req(b, f, "window")?;
            let window = window(wf)?;
            let mf = req(b, f, "minimum-calls")?;
            let minimum_calls = count(mf, 1, 10_000)?;
            if let Window::Count(n) = window
                && minimum_calls > n
            {
                return Err(bad(
                    text(mf)?,
                    "minimum-calls",
                    &format!("at most the window's {n} calls"),
                ));
            }
            Some(Breaker {
                window,
                minimum_calls,
                failure_rate: percent(req(b, f, "failure-rate")?, 1)?,
                slow_call_rate: percent(req(b, f, "slow-call-rate")?, 1)?,
                slow_call_duration_ms: duration(
                    req(b, f, "slow-call-duration")?,
                    1,
                    MAX_DURATION_MS,
                )?,
                open_wait_ms: duration(req(b, f, "open-wait")?, 1, MAX_DURATION_MS)?,
                half_open_calls: count(req(b, f, "half-open-calls")?, 1, 1_000)?,
            })
        }
        None => None,
    };
    let retry = match field(fields, "retry") {
        Some(f) => {
            let b = block(f, &RETRY_KEYS, "a retry block")?;
            let initial_backoff_ms = duration(req(b, f, "initial-backoff")?, 0, MAX_DURATION_MS)?;
            let mf = req(b, f, "max-backoff")?;
            let max_backoff_ms = duration(mf, 0, MAX_DURATION_MS)?;
            if max_backoff_ms < initial_backoff_ms {
                return Err(bad(
                    text(mf)?,
                    "max-backoff",
                    "a duration at least 'initial-backoff'",
                ));
            }
            let jf = req(b, f, "jitter")?;
            let jt = text(jf)?;
            if plain(jt) != Some("full") {
                return Err(bad(jt, "jitter", "full"));
            }
            Some(Retry {
                max_attempts: count(req(b, f, "max-attempts")?, 2, 10)?,
                initial_backoff_ms,
                max_backoff_ms,
                multiplier_hundredths: multiplier(req(b, f, "multiplier")?)?,
                jitter: Jitter::Full,
            })
        }
        None => None,
    };
    let budget = match field(fields, "budget") {
        Some(f) => {
            let b = block(f, &BUDGET_KEYS, "a budget block")?;
            let wf = req(b, f, "window")?;
            let window_ms = duration(wf, 1_000, 60_000)?;
            if window_ms % 1_000 != 0 {
                return Err(bad(text(wf)?, "window", "whole seconds from 1s to 60s"));
            }
            Some(Budget {
                percent: percent(req(b, f, "percent")?, 0)?,
                min_per_second: count(req(b, f, "min-per-second")?, 0, 1_000)?,
                window_seconds: (window_ms / 1_000) as u32,
            })
        }
        None => None,
    };
    if attempt_timeout_ms.is_none()
        && bulkhead.is_none()
        && breaker.is_none()
        && retry.is_none()
        && budget.is_none()
    {
        return Err(Error::new(
            code::BAD_STAGES,
            pos,
            format!(
                "the policy {name} has no stage; give it at least one of attempt-timeout, bulkhead, breaker, retry"
            ),
        ));
    }
    match (retry.is_some(), budget.is_some()) {
        (true, false) => {
            return Err(Error::new(
                code::BAD_STAGES,
                field(fields, "retry").map_or(pos, |f| f.pos),
                format!(
                    "the policy {name} has 'retry' without 'budget'; every retry stage has a budget"
                ),
            ));
        }
        (false, true) => {
            return Err(Error::new(
                code::BAD_STAGES,
                field(fields, "budget").map_or(pos, |f| f.pos),
                format!("the policy {name} has 'budget' without 'retry'"),
            ));
        }
        _ => {}
    }
    Ok(Policy {
        name,
        pos,
        attempt_timeout_ms,
        bulkhead,
        breaker,
        retry,
        budget,
    })
}

fn field<'n, 'a>(fields: &'n [Field<'a>], key: &str) -> Option<&'n Field<'a>> {
    fields.iter().find(|f| f.key == key)
}

fn block<'n, 'a>(f: &'n Field<'a>, allowed: &[&str], place: &str) -> R<&'n [Field<'a>]> {
    let Node::Map(fields) = &f.value else {
        return Err(Error::new(
            code::BAD_VALUE,
            f.pos,
            format!(
                "'{}' takes a block of 'key: value' entries, not a {}",
                f.key,
                f.value.kind()
            ),
        ));
    };
    only(fields, allowed, place)?;
    Ok(fields)
}

fn req<'n, 'a>(fields: &'n [Field<'a>], parent: &Field<'_>, key: &str) -> R<&'n Field<'a>> {
    required(fields, key, parent.pos, &format!("a {} block", parent.key))
}

fn only(fields: &[Field<'_>], allowed: &[&str], place: &str) -> R<()> {
    for f in fields {
        if !allowed.contains(&f.key) {
            return Err(Error::new(
                code::UNKNOWN_KEY,
                f.pos,
                format!(
                    "'{}' is not allowed in {place}. Allowed: {}.",
                    f.key,
                    allowed.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

fn required<'n, 'a>(fields: &'n [Field<'a>], key: &str, pos: Pos, place: &str) -> R<&'n Field<'a>> {
    field(fields, key).ok_or_else(|| {
        Error::new(
            code::MISSING_KEY,
            pos,
            format!("'{key}' is required in {place}"),
        )
    })
}

fn text<'n, 'a>(f: &'n Field<'a>) -> R<&'n Text<'a>> {
    f.value.as_text().ok_or_else(|| {
        Error::new(
            code::BAD_VALUE,
            f.pos,
            format!(
                "'{}' takes a value on its own line, not a {}",
                f.key,
                f.value.kind()
            ),
        )
    })
}

/// An unquoted value: typed values are never quoted.
fn plain<'t>(t: &'t Text<'_>) -> Option<&'t str> {
    (!t.quoted).then_some(&*t.value)
}

/// A decimal integer with no leading zero (except `0`), at most 9 digits.
fn number(s: &str) -> Option<u64> {
    (!s.is_empty()
        && s.len() <= 9
        && s.bytes().all(|b| b.is_ascii_digit())
        && !(s.len() > 1 && s.starts_with('0')))
    .then(|| s.parse().ok())
    .flatten()
}

fn count(f: &Field<'_>, low: u32, high: u32) -> R<u32> {
    let t = text(f)?;
    plain(t)
        .and_then(number)
        .filter(|n| (u64::from(low)..=u64::from(high)).contains(n))
        .map(|n| n as u32)
        .ok_or_else(|| bad(t, f.key, &format!("a whole number from {low} to {high}")))
}

fn percent(f: &Field<'_>, low: u32) -> R<u32> {
    let t = text(f)?;
    plain(t)
        .and_then(|s| s.strip_suffix('%'))
        .and_then(number)
        .filter(|n| (u64::from(low)..=100).contains(n))
        .map(|n| n as u32)
        .ok_or_else(|| bad(t, f.key, &format!("a percent from {low}% to 100%")))
}

/// `<n>ms` or `<n>s`, in milliseconds.
pub fn parse_duration(s: &str) -> Option<u64> {
    let (digits, scale) = if let Some(d) = s.strip_suffix("ms") {
        (d, 1)
    } else {
        (s.strip_suffix('s')?, 1_000)
    };
    number(digits)
        .and_then(|n| n.checked_mul(scale))
        .filter(|&ms| ms <= MAX_DURATION_MS)
}

fn duration(f: &Field<'_>, low: u64, high: u64) -> R<u64> {
    let t = text(f)?;
    plain(t)
        .and_then(parse_duration)
        .filter(|ms| (low..=high).contains(ms))
        .ok_or_else(|| {
            bad(
                t,
                f.key,
                &format!(
                    "a duration ('<n>ms' or '<n>s') from {} to {}",
                    show_ms(low),
                    show_ms(high)
                ),
            )
        })
}

fn show_ms(ms: u64) -> String {
    if ms >= 1_000 && ms.is_multiple_of(1_000) {
        format!("{}s", ms / 1_000)
    } else {
        format!("{ms}ms")
    }
}

fn window(f: &Field<'_>) -> R<Window> {
    let t = text(f)?;
    let expected = "'count N' (N from 1 to 10000) or 'time N' (N whole seconds from 1s to 3600s)";
    let s = plain(t).ok_or_else(|| bad(t, "window", expected))?;
    if let Some(n) = s.strip_prefix("count ") {
        if let Some(n) = number(n).filter(|n| (1..=10_000).contains(n)) {
            return Ok(Window::Count(n as u32));
        }
    } else if let Some(d) = s.strip_prefix("time ")
        && let Some(ms) = parse_duration(d).filter(|ms| *ms >= 1_000 && ms % 1_000 == 0)
    {
        return Ok(Window::TimeSeconds((ms / 1_000) as u32));
    }
    Err(bad(t, "window", expected))
}

/// `2`, `1.5`, `2.25`: from 1 to 10 with at most two digits after the point, in hundredths.
pub fn parse_multiplier(s: &str) -> Option<u32> {
    let (whole, frac) = match s.split_once('.') {
        Some((w, f)) if (1..=2).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => {
            (w, f)
        }
        Some(_) => return None,
        None => (s, ""),
    };
    let w = number(whole)?;
    let f = match frac.len() {
        0 => 0,
        1 => u64::from(frac.as_bytes()[0] - b'0') * 10,
        _ => frac.parse::<u64>().ok()?,
    };
    let h = w.checked_mul(100)? + f;
    (100..=1_000).contains(&h).then_some(h as u32)
}

fn multiplier(f: &Field<'_>) -> R<u32> {
    let t = text(f)?;
    plain(t).and_then(parse_multiplier).ok_or_else(|| {
        bad(
            t,
            "multiplier",
            "a number from 1 to 10 with at most two digits after the point",
        )
    })
}

fn bad(t: &Text<'_>, key: &str, expected: &str) -> Error {
    let mut shown = if t.quoted {
        format!("\"{}\"", t.value)
    } else {
        t.value.to_string()
    };
    if shown.len() > 80 {
        let mut cut = 77;
        while !shown.is_char_boundary(cut) {
            cut -= 1;
        }
        shown.truncate(cut);
        shown.push_str("...");
    }
    Error::new(
        code::BAD_VALUE,
        t.pos,
        format!("'{key}: {shown}' is not valid: expected {expected}"),
    )
}

fn hundredths(h: u32) -> String {
    match h % 100 {
        0 => format!("{}", h / 100),
        f if f % 10 == 0 => format!("{}.{}", h / 100, f / 10),
        f => format!("{}.{f:02}", h / 100),
    }
}

/// The fixed text form of a catalog: the golden `.expected` files (wiki "Golden files"). Durations in milliseconds.
pub fn print(c: &Catalog) -> String {
    let mut out = String::new();
    for p in &c.policies {
        out.push_str(&format!("policy {}\n", p.name));
        if let Some(t) = p.attempt_timeout_ms {
            out.push_str(&format!("  attempt-timeout {t}ms\n"));
        }
        if let Some(b) = p.bulkhead {
            out.push_str(&format!(
                "  bulkhead max-concurrent={} max-wait={}ms\n",
                b.max_concurrent, b.max_wait_ms
            ));
        }
        if let Some(b) = p.breaker {
            let w = match b.window {
                Window::Count(n) => format!("count:{n}"),
                Window::TimeSeconds(n) => format!("time:{n}s"),
            };
            out.push_str(&format!(
                "  breaker window={w} minimum-calls={} failure-rate={}% slow-call-rate={}% slow-call-duration={}ms open-wait={}ms half-open-calls={}\n",
                b.minimum_calls,
                b.failure_rate,
                b.slow_call_rate,
                b.slow_call_duration_ms,
                b.open_wait_ms,
                b.half_open_calls
            ));
        }
        if let Some(r) = p.retry {
            out.push_str(&format!(
                "  retry max-attempts={} initial-backoff={}ms max-backoff={}ms multiplier={} jitter=full\n",
                r.max_attempts,
                r.initial_backoff_ms,
                r.max_backoff_ms,
                hundredths(r.multiplier_hundredths)
            ));
        }
        if let Some(b) = p.budget {
            out.push_str(&format!(
                "  budget percent={}% min-per-second={} window={}s\n",
                b.percent, b.min_per_second, b.window_seconds
            ));
        }
    }
    out
}

/// A Rust constant's name for a policy: upper case, `-` as `_`.
pub fn rust_name(name: &str) -> String {
    name.to_ascii_uppercase().replace('-', "_")
}

/// A C# property's name for a policy: PascalCase, each `-`-separated part capitalized (`outbox-publish` is
/// `OutboxPublish`).
pub fn csharp_name(name: &str) -> String {
    name.split('-')
        .map(|part| {
            let mut cs = part.chars();
            match cs.next() {
                Some(c) => c.to_ascii_uppercase().to_string() + cs.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

const HEADER: &str = "Generated by arch-policygen from contracts/policies.cxr (resilience-policy/1, wiki ARCH-Resilience-Policy-Format). Do not edit.";

/// `arch/crates/arch-resilience/src/policies.rs` (wiki "Generated code"). The same catalog gives the same bytes; the
/// layout is rustfmt's.
pub fn generate_rust(c: &Catalog) -> String {
    let mut out = format!(
        "// {HEADER}\n\nuse crate::policy::{{Breaker, Budget, Bulkhead, Jitter, Policy, Retry, Window}};\n"
    );
    for p in &c.policies {
        out.push_str(&format!(
            "\n/// The `{}` policy.\npub const {}: Policy = Policy {{\n    name: \"{}\",\n",
            p.name,
            rust_name(&p.name),
            p.name
        ));
        match p.attempt_timeout_ms {
            Some(t) => out.push_str(&format!("    attempt_timeout_ms: Some({t}),\n")),
            None => out.push_str("    attempt_timeout_ms: None,\n"),
        }
        match p.bulkhead {
            Some(b) => out.push_str(&format!(
                "    bulkhead: Some(Bulkhead {{\n        max_concurrent: {},\n        max_wait_ms: {},\n    }}),\n",
                b.max_concurrent, b.max_wait_ms
            )),
            None => out.push_str("    bulkhead: None,\n"),
        }
        match p.breaker {
            Some(b) => {
                let w = match b.window {
                    Window::Count(n) => format!("Window::Count({n})"),
                    Window::TimeSeconds(n) => format!("Window::TimeSeconds({n})"),
                };
                out.push_str(&format!(
                    "    breaker: Some(Breaker {{\n        window: {w},\n        minimum_calls: {},\n        failure_rate: {},\n        slow_call_rate: {},\n        slow_call_duration_ms: {},\n        open_wait_ms: {},\n        half_open_calls: {},\n    }}),\n",
                    b.minimum_calls,
                    b.failure_rate,
                    b.slow_call_rate,
                    b.slow_call_duration_ms,
                    b.open_wait_ms,
                    b.half_open_calls
                ));
            }
            None => out.push_str("    breaker: None,\n"),
        }
        match p.retry {
            Some(r) => out.push_str(&format!(
                "    retry: Some(Retry {{\n        max_attempts: {},\n        initial_backoff_ms: {},\n        max_backoff_ms: {},\n        multiplier_hundredths: {},\n        jitter: Jitter::Full,\n    }}),\n",
                r.max_attempts, r.initial_backoff_ms, r.max_backoff_ms, r.multiplier_hundredths
            )),
            None => out.push_str("    retry: None,\n"),
        }
        match p.budget {
            Some(b) => out.push_str(&format!(
                "    budget: Some(Budget {{\n        percent: {},\n        min_per_second: {},\n        window_seconds: {},\n    }}),\n",
                b.percent, b.min_per_second, b.window_seconds
            )),
            None => out.push_str("    budget: None,\n"),
        }
        out.push_str("};\n");
    }
    out.push_str(
        "\n/// Every policy in the catalog, in its order.\npub const ALL: &[&Policy] = &[",
    );
    let names: Vec<String> = c
        .policies
        .iter()
        .map(|p| format!("&{}", rust_name(&p.name)))
        .collect();
    out.push_str(&names.join(", "));
    out.push_str("];\n\n/// The policy with this name.\npub fn by_name(name: &str) -> Option<&'static Policy> {\n    ALL.iter().copied().find(|p| p.name == name)\n}\n");
    out
}

/// `src/Crossdock.Resilience/Policies.g.cs` (wiki "Generated code"). The same catalog gives the same bytes.
pub fn generate_csharp(c: &Catalog) -> String {
    generate_csharp_as(c, CATALOG_PATH, "Crossdock.Resilience", "Policies")
}

/// The same C# for the catalog at `source` (relative to the repository root), as the static class `class` in
/// `namespace`: the C# tests' copy of the shared vectors' frozen catalog is generated this way.
pub fn generate_csharp_as(c: &Catalog, source: &str, namespace: &str, class: &str) -> String {
    let header = HEADER.replace(CATALOG_PATH, source);
    let mut out = format!(
        "// <auto-generated>\n// {header}\n// </auto-generated>\n#nullable enable\n\nnamespace {namespace};\n\n/// <summary>The policies of the catalog <c>{source}</c>.</summary>\npublic static partial class {class}\n{{\n"
    );
    for p in &c.policies {
        out.push_str(&format!(
            "    /// <summary>The <c>{}</c> policy.</summary>\n    public static ResiliencePolicy {} {{ get; }} = new()\n    {{\n        Name = \"{}\",\n",
            p.name,
            csharp_name(&p.name),
            p.name
        ));
        if let Some(t) = p.attempt_timeout_ms {
            out.push_str(&format!("        AttemptTimeoutMs = {t},\n"));
        }
        if let Some(b) = p.bulkhead {
            out.push_str(&format!(
                "        Bulkhead = new BulkheadStage(MaxConcurrent: {}, MaxWaitMs: {}),\n",
                b.max_concurrent, b.max_wait_ms
            ));
        }
        if let Some(b) = p.breaker {
            let w = match b.window {
                Window::Count(n) => format!("BreakerWindow.Count({n})"),
                Window::TimeSeconds(n) => format!("BreakerWindow.TimeSeconds({n})"),
            };
            out.push_str(&format!(
                "        Breaker = new BreakerStage(Window: {w}, MinimumCalls: {}, FailureRate: {}, SlowCallRate: {}, SlowCallDurationMs: {}, OpenWaitMs: {}, HalfOpenCalls: {}),\n",
                b.minimum_calls,
                b.failure_rate,
                b.slow_call_rate,
                b.slow_call_duration_ms,
                b.open_wait_ms,
                b.half_open_calls
            ));
        }
        if let Some(r) = p.retry {
            out.push_str(&format!(
                "        Retry = new RetryStage(MaxAttempts: {}, InitialBackoffMs: {}, MaxBackoffMs: {}, MultiplierHundredths: {}),\n",
                r.max_attempts, r.initial_backoff_ms, r.max_backoff_ms, r.multiplier_hundredths
            ));
        }
        if let Some(b) = p.budget {
            out.push_str(&format!(
                "        Budget = new BudgetStage(Percent: {}, MinPerSecond: {}, WindowSeconds: {}),\n",
                b.percent, b.min_per_second, b.window_seconds
            ));
        }
        out.push_str("    };\n\n");
    }
    out.push_str("    /// <summary>Every policy in the catalog, in its order.</summary>\n    public static IReadOnlyList<ResiliencePolicy> All { get; } = [");
    let names: Vec<String> = c.policies.iter().map(|p| csharp_name(&p.name)).collect();
    out.push_str(&names.join(", "));
    out.push_str("];\n\n    /// <summary>The policy with this name, or null.</summary>\n    public static ResiliencePolicy? Find(string name) => All.FirstOrDefault(p => p.Name == name);\n}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_values() {
        assert!(valid_name("standard") && valid_name("outbox-publish") && valid_name("a1-b2"));
        assert!(!valid_name("1a") && !valid_name("a-") && !valid_name("a--b") && !valid_name("A"));
        assert_eq!(csharp_name("outbox-publish"), "OutboxPublish");
        assert_eq!(rust_name("outbox-publish"), "OUTBOX_PUBLISH");
        assert_eq!(parse_duration("0ms"), Some(0));
        assert_eq!(parse_duration("60s"), Some(60_000));
        assert_eq!(parse_duration("3601s"), None);
        assert_eq!(parse_duration("01s"), None);
        assert_eq!(parse_multiplier("2"), Some(200));
        assert_eq!(parse_multiplier("1.5"), Some(150));
        assert_eq!(parse_multiplier("2.25"), Some(225));
        assert_eq!(parse_multiplier("10"), Some(1_000));
        assert_eq!(parse_multiplier("10.01"), None);
        assert_eq!(parse_multiplier("0.5"), None);
        assert_eq!(parse_multiplier("1.234"), None);
        assert_eq!(parse_multiplier("1."), None);
        assert_eq!(hundredths(150), "1.5");
        assert_eq!(hundredths(225), "2.25");
        assert_eq!(hundredths(205), "2.05");
    }
}
