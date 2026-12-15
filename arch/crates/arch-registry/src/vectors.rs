//! The shared vectors, format `registry-vectors/1` (wiki ARCH-Registry-Format, "Shared vectors, format 1"): a
//! reader, and a runner that drives [`Node`]s and [`Cache`]s on a simulated clock and writes what they emit.

use std::collections::{BTreeMap, BTreeSet};

use arch_topology::Timings;

use crate::client::{Applied, Cache};
use crate::digest::show;
use crate::model::{ErrorCode, Instance, Override, Status, Uuid};
use crate::node::{Call, Event, Node, Snapshot};

/// The largest vector file, in bytes.
pub const MAX_LEN: usize = 64 * 1024;
/// The host of every short id's instance.
pub const HOST: &str = "127.0.0.1";

/// One step and the lines it must emit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Its 1-based line number.
    pub line: usize,
    pub t: u64,
    pub action: Action,
    pub expected: Vec<String>,
}

/// What a step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// A client's or an admin's call to a node (by position).
    Call(usize, Call),
    Deliver,
    Drop(usize, usize),
    Heal(usize, usize),
    FetchFull(String, usize),
    FetchDelta(String, usize),
    Pick(String, String),
    Tick,
}

/// A parsed vector file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vectors {
    pub nodes: usize,
    pub seed: u64,
    pub timings: Timings,
    pub steps: Vec<Step>,
}

/// An error at a line of a vector file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorError {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for VectorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

fn err<T>(line: usize, message: impl Into<String>) -> Result<T, VectorError> {
    Err(VectorError {
        line,
        message: message.into(),
    })
}

/// The full id of a short id: `a` is `a@127.0.0.1:1`, `a:2` is `a@127.0.0.1:2`.
pub fn full_id(short: &str) -> String {
    let (service, port) = short.split_once(':').unwrap_or((short, "1"));
    format!("{service}@{HOST}:{port}")
}

/// The short id of a full id of the vectors' form, else the id itself.
pub fn short_id(id: &str) -> String {
    match id.split_once('@').and_then(|(s, a)| {
        a.strip_prefix(HOST)
            .and_then(|p| p.strip_prefix(':'))
            .map(|p| (s, p))
    }) {
        Some((s, "1")) => s.to_string(),
        Some((s, p)) => format!("{s}:{p}"),
        None => id.to_string(),
    }
}

fn valid_short(s: &str) -> bool {
    let (service, port) = s.split_once(':').unwrap_or((s, "1"));
    let b = service.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && number(port).is_some_and(|p| (1..=65535).contains(&p))
}

fn number(s: &str) -> Option<u64> {
    let ok = !s.is_empty()
        && s.len() <= 20
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s == "0" || !s.starts_with('0'));
    if ok { s.parse().ok() } else { None }
}

/// The record a vector `register` describes.
pub fn instance(short: &str, incarnation: u64, revision: u64, status: Status) -> Instance {
    let id = full_id(short);
    let (service, address) = id.split_once('@').expect("a full id");
    Instance {
        service: service.to_string(),
        address: address.to_string(),
        id,
        zone: "default".into(),
        cell: "default".into(),
        build: "1".into(),
        incarnation: Uuid::vector(incarnation),
        revision,
        status,
        override_: None,
    }
}

/// Reads a vector file.
pub fn parse(text: &str) -> Result<Vectors, VectorError> {
    if text.len() > MAX_LEN {
        return err(1, format!("a vector file is at most {MAX_LEN} bytes"));
    }
    if text.contains('\r') {
        return err(1, "line endings are LF only");
    }
    let mut lines = text
        .split('\n')
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'))
        .peekable();
    let mut header = |key: &str| -> Result<(usize, String), VectorError> {
        match lines.next() {
            Some((n, l)) => match l.strip_prefix(&format!("{key}: ")) {
                Some(v) => Ok((n, v.to_string())),
                None => err(n, format!("expected '{key}: '")),
            },
            None => err(1, format!("expected '{key}: '")),
        }
    };
    let (n, v) = header("registry-vectors")?;
    if v != "1" {
        return err(n, "this reader knows registry-vectors 1 only");
    }
    let (n, v) = header("nodes")?;
    let nodes = number(&v)
        .filter(|k| (1..=16).contains(k))
        .ok_or_else(|| VectorError {
            line: n,
            message: "nodes is 1 to 16".into(),
        })? as usize;
    let (n, v) = header("seed")?;
    let seed = number(&v).ok_or_else(|| VectorError {
        line: n,
        message: "seed is a u64".into(),
    })?;
    let mut timings = Timings::default();
    let mut set_keys = BTreeSet::new();
    while let Some((n, l)) = lines.next_if(|(_, l)| l.starts_with("set ")) {
        let parts: Vec<&str> = l.split(' ').collect();
        let [_, key, value] = parts.as_slice() else {
            return err(n, "expected 'set <key> <value>'");
        };
        let Some(v) = number(value) else {
            return err(n, "a value is a decimal integer");
        };
        if !set_keys.insert(key.to_string()) {
            return err(n, format!("{key} is set twice"));
        }
        let mut entries = timings.entries();
        let Some(slot) = entries.iter_mut().find(|(k, _)| k == key) else {
            return err(n, format!("{key} is not a key of the registry block"));
        };
        slot.1 = v;
        timings = timings_from(&entries);
    }
    let mut steps: Vec<Step> = Vec::new();
    for (n, l) in lines {
        if let Some(e) = l.strip_prefix("  ") {
            let Some(step) = steps.last_mut() else {
                return err(n, "an expected line comes after a step");
            };
            step.expected.push(e.to_string());
            continue;
        }
        let w: Vec<&str> = l.split(' ').collect();
        let Some(t) = number(w[0]) else {
            return err(n, "a step starts with its time in milliseconds");
        };
        if steps.last().is_some_and(|s| s.t > t) {
            return err(n, "a step's time is never less than the previous step's");
        }
        let node = |s: &str| -> Result<usize, VectorError> {
            s.strip_prefix('n')
                .and_then(number)
                .filter(|k| (1..=nodes as u64).contains(k))
                .map(|k| k as usize - 1)
                .ok_or_else(|| VectorError {
                    line: n,
                    message: format!("{s} is not a node of this file"),
                })
        };
        let client = |s: &str| -> Result<String, VectorError> {
            if s.strip_prefix('c').and_then(number).is_some_and(|k| k >= 1) {
                Ok(s.to_string())
            } else {
                err(n, format!("{s} is not a client name"))
            }
        };
        let short = |s: &str| -> Result<String, VectorError> {
            if valid_short(s) {
                Ok(s.to_string())
            } else {
                err(n, format!("{s} is not a short id"))
            }
        };
        let num = |s: &str| {
            number(s).ok_or_else(|| VectorError {
                line: n,
                message: format!("{s} is not a number"),
            })
        };
        let action = match &w[1..] {
            ["deliver"] => Action::Deliver,
            ["tick"] => Action::Tick,
            ["drop", a, b] => Action::Drop(node(a)?, node(b)?),
            ["heal", a, b] => Action::Heal(node(a)?, node(b)?),
            [c, "fetch-full", x] => Action::FetchFull(client(c)?, node(x)?),
            [c, "fetch-delta", x] => Action::FetchDelta(client(c)?, node(x)?),
            [c, "pick", s] if valid_short(s) && !s.contains(':') => {
                Action::Pick(client(c)?, s.to_string())
            }
            [x, "register", id, inc, rev, st] => {
                let status = Status::from_name(st)
                    .filter(|s| *s != Status::OutOfService)
                    .ok_or_else(|| VectorError {
                        line: n,
                        message: format!("{st} is not STARTING, UP or DOWN"),
                    })?;
                Action::Call(
                    node(x)?,
                    Call::Register(instance(&short(id)?, num(inc)?, num(rev)?, status)),
                )
            }
            [x, "renew", id, inc, rev] => Action::Call(
                node(x)?,
                Call::Renew {
                    id: full_id(&short(id)?),
                    incarnation: Uuid::vector(num(inc)?),
                    revision: num(rev)?,
                },
            ),
            [x, "cancel", id, inc] => Action::Call(
                node(x)?,
                Call::Cancel {
                    id: full_id(&short(id)?),
                    incarnation: Uuid::vector(num(inc)?),
                },
            ),
            [x, "override", id, on] if *on == "on" || *on == "off" => Action::Call(
                node(x)?,
                Call::SetOverride {
                    id: full_id(&short(id)?),
                    out_of_service: *on == "on",
                    stamp: None,
                },
            ),
            _ => return err(n, format!("unknown step: {l}")),
        };
        steps.push(Step {
            line: n,
            t,
            action,
            expected: Vec::new(),
        });
    }
    Ok(Vectors {
        nodes,
        seed,
        timings,
        steps,
    })
}

fn timings_from(e: &[(&str, u64); 9]) -> Timings {
    Timings {
        renew: e[0].1,
        expire: e[1].1,
        eviction_interval: e[2].1,
        renewal_threshold: e[3].1,
        threshold_update_interval: e[4].1,
        fetch_interval: e[5].1,
        delta_retention: e[6].1,
        sync_empty_wait: e[7].1,
        stale_after: e[8].1,
    }
}

/// How a call is written in a step or a `forward` line.
pub fn show_call(c: &Call) -> String {
    let inc = |u: &Uuid| {
        u.vector_number()
            .map_or_else(|| u.to_string(), |k| k.to_string())
    };
    match c {
        Call::Register(i) => format!(
            "register {} {} {} {}",
            short_id(&i.id),
            inc(&i.incarnation),
            i.revision,
            i.status.name()
        ),
        Call::Renew {
            id,
            incarnation,
            revision,
        } => format!("renew {} {} {revision}", short_id(id), inc(incarnation)),
        Call::Cancel { id, incarnation } => format!("cancel {} {}", short_id(id), inc(incarnation)),
        Call::SetOverride {
            id,
            out_of_service,
            stamp,
        } => {
            let mut s = format!(
                "override {} {}",
                short_id(id),
                if *out_of_service { "on" } else { "off" }
            );
            if let Some(o) = stamp {
                s.push_str(&format!(" {} {}", o.revision, o.node));
            }
            s
        }
    }
}

/// A fetch answer's `record` line, without the node name.
pub fn show_record(i: &Instance) -> String {
    let inc = i
        .incarnation
        .vector_number()
        .map_or_else(|| i.incarnation.to_string(), |k| k.to_string());
    let mut s = format!(
        "record {} {inc} {} {}",
        short_id(&i.id),
        i.revision,
        i.status.name()
    );
    if let Some(o) = i.override_ {
        s.push_str(&format!(
            " override {} {} {}",
            if o.out_of_service { "on" } else { "off" },
            o.revision,
            o.node
        ));
    }
    s
}

/// Reads a `record` line's fields after `record ` back into an instance (what the C# twin does).
pub fn read_record(fields: &str) -> Option<Instance> {
    let w: Vec<&str> = fields.split(' ').collect();
    let (base, over) = match w.len() {
        4 => (&w[..], None),
        8 if w[4] == "override" && (w[5] == "on" || w[5] == "off") => (
            &w[..4],
            Some(Override {
                out_of_service: w[5] == "on",
                revision: number(w[6])?,
                node: u32::try_from(number(w[7])?).ok()?,
            }),
        ),
        _ => return None,
    };
    let mut i = instance(
        base[0],
        number(base[1])?,
        number(base[2])?,
        Status::from_name(base[3])?,
    );
    i.override_ = over;
    Some(i)
}

/// Runs the steps and returns, per step, the lines it emitted.
pub fn run(v: &Vectors) -> Vec<Vec<String>> {
    let mut nodes: Vec<Node> = (0..v.nodes)
        .map(|k| Node::new(v.timings, k as u32, 0, v.seed.wrapping_add(k as u64)))
        .collect();
    let mut clients: BTreeMap<String, Cache> = BTreeMap::new();
    let mut pending: Vec<(usize, usize, Call)> = Vec::new();
    let mut dropped: BTreeSet<(usize, usize)> = BTreeSet::new();
    let name = |k: usize| format!("n{}", k + 1);
    let mut out = Vec::new();
    for s in &v.steps {
        let mut lines = Vec::new();
        for (k, node) in nodes.iter_mut().enumerate() {
            for e in node.due(s.t) {
                lines.push(match e {
                    Event::Evicted(id) => format!("{} evict {}", name(k), short_id(&id)),
                    Event::SelfPreservation(on) => format!(
                        "{} self-preservation {}",
                        name(k),
                        if on { "on" } else { "off" }
                    ),
                });
            }
        }
        match &s.action {
            Action::Call(k, call) => match nodes[*k].handle(s.t, call.clone(), false) {
                Ok(r) => {
                    lines.push(format!("{} ok {}", name(*k), r.changed));
                    if let Some(f) = r.forward {
                        for to in (0..nodes.len()).filter(|to| to != k) {
                            lines.push(format!(
                                "{} forward {} {}",
                                name(*k),
                                name(to),
                                show_call(&f)
                            ));
                            pending.push((*k, to, f.clone()));
                        }
                    }
                }
                Err(e) => lines.push(format!("{} error {}", name(*k), e.name())),
            },
            Action::Deliver => {
                let mut queue: std::collections::VecDeque<(usize, usize, Call)> =
                    std::mem::take(&mut pending).into();
                while let Some((from, to, call)) = queue.pop_front() {
                    if dropped.contains(&(from, to)) {
                        continue;
                    }
                    match nodes[to].handle(s.t, call.clone(), true) {
                        Ok(r) => lines.push(format!("{} ok {}", name(to), r.changed)),
                        Err(e) => {
                            lines.push(format!("{} error {}", name(to), e.name()));
                            if let (ErrorCode::NotFound, Call::Renew { id, .. }) = (e, &call)
                                && let Some(rec) = nodes[from].record(id)
                            {
                                let again = Call::Register(rec);
                                lines.push(format!(
                                    "{} forward {} {}",
                                    name(from),
                                    name(to),
                                    show_call(&again)
                                ));
                                queue.push_back((from, to, again));
                            }
                        }
                    }
                }
            }
            Action::Drop(a, b) => {
                dropped.insert((*a, *b));
            }
            Action::Heal(a, b) => {
                dropped.remove(&(*a, *b));
            }
            Action::FetchFull(c, k) => {
                let cache = clients.entry(c.clone()).or_default();
                full(&mut nodes[*k], &name(*k), c, cache, s.t, &mut lines);
            }
            Action::FetchDelta(c, k) => {
                let cache = clients.entry(c.clone()).or_default();
                match nodes[*k].fetch_delta(s.t) {
                    Err(e) => lines.push(format!("{} error {}", name(*k), e.name())),
                    Ok(d) => {
                        for i in &d.changed {
                            lines.push(format!("{} {}", name(*k), show_record(i)));
                        }
                        for id in &d.removed {
                            lines.push(format!("{} removed {}", name(*k), short_id(id)));
                        }
                        lines.push(format!("{} digest {}", name(*k), show(d.digest)));
                        match cache.apply(&d.changed, &d.removed, d.digest) {
                            Applied::Matches => view(c, cache, &mut lines),
                            Applied::Mismatch => {
                                lines.push(format!("{c} mismatch"));
                                full(&mut nodes[*k], &name(*k), c, cache, s.t, &mut lines);
                            }
                        }
                    }
                }
            }
            Action::Pick(c, service) => {
                let cache = clients.entry(c.clone()).or_default();
                let picked = cache
                    .pick(service)
                    .map_or("none".to_string(), |i| short_id(&i.id));
                lines.push(format!("{c} picked {picked}"));
            }
            Action::Tick => {}
        }
        out.push(lines);
    }
    out
}

fn full(
    node: &mut Node,
    name: &str,
    c: &str,
    cache: &mut Cache,
    now: u64,
    lines: &mut Vec<String>,
) {
    match node.fetch_full(now) {
        Err(e) => lines.push(format!("{name} error {}", e.name())),
        Ok(Snapshot { instances, digest }) => {
            for i in &instances {
                lines.push(format!("{name} {}", show_record(i)));
            }
            lines.push(format!("{name} digest {}", show(digest)));
            cache.replace(&instances);
            view(c, cache, lines);
        }
    }
}

fn view(c: &str, cache: &Cache, lines: &mut Vec<String>) {
    for i in cache.records() {
        lines.push(format!(
            "{c} view {} {}",
            short_id(&i.id),
            i.effective().name()
        ));
    }
    lines.push(format!("{c} digest {}", show(cache.digest())));
}

/// Runs a file and compares: `Err` names the first step whose lines differ.
pub fn check(text: &str) -> Result<(), VectorError> {
    let v = parse(text)?;
    let got = run(&v);
    for (s, lines) in v.steps.iter().zip(got) {
        if lines != s.expected {
            return err(
                s.line,
                format!(
                    "expected:\n  {}\ngot:\n  {}",
                    s.expected.join("\n  "),
                    lines.join("\n  ")
                ),
            );
        }
    }
    Ok(())
}

/// A draft file with no expected lines, filled with what the runner emits, for a human to review before it is
/// committed (`ARCH_GOLDEN_WRITE=1`).
pub fn fill(text: &str) -> Result<String, VectorError> {
    let v = parse(text)?;
    if v.steps.iter().any(|s| !s.expected.is_empty()) {
        return err(1, "only a file with no expected lines is filled");
    }
    let got = run(&v);
    let mut by_line: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (s, lines) in v.steps.iter().zip(got) {
        by_line.insert(s.line, lines);
    }
    let mut out = String::new();
    for (i, l) in text.split_inclusive('\n').enumerate() {
        out.push_str(l);
        if let Some(lines) = by_line.get(&(i + 1)) {
            for e in lines {
                out.push_str("  ");
                out.push_str(e);
                out.push('\n');
            }
        }
    }
    Ok(out)
}
