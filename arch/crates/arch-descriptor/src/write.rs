//! The writer: a model back to format 1 or 3 text, in the key order of the wiki page's example. Parsing what it writes
//! gives the same model apart from positions; the fuzz target checks that for every input the parser accepts.

use arch_catalog_model::{Fallback, Mode, Published, Role, ServiceDescriptor};

/// Text as an entry value: unquoted when that reads back the same, quoted otherwise.
fn text(s: &str) -> String {
    let needs_quotes = s.is_empty()
        || s.starts_with('"')
        || s.starts_with('#')
        || s.starts_with(' ')
        || s.ends_with(' ')
        || s.contains(" #")
        // In a list item, `key: value` or `key:` would read back as a mapping, and a leading `-` as a nested item.
        || s.contains(": ")
        || s.ends_with(':')
        || s.starts_with('-')
        || s.contains('\t')
        || s.contains(['\n', '\r']);
    if needs_quotes {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

/// Format-1 text for `d`, with LF line endings. Text that holds a line break cannot be written (the format has no
/// multi-line strings); the parser never produces such text.
pub fn write(d: &ServiceDescriptor) -> String {
    let mut o = String::new();
    let mut l = |s: String| {
        o.push_str(&s);
        o.push('\n');
    };
    l(format!("format: {}", d.format));
    l(format!("kind: {}", d.kind()));
    l(format!("name: {}", d.name.name));
    match &d.role {
        Role::Service(s) => l(format!("context: {}", text(&s.context))),
        Role::Contracts { context } | Role::Wire { context } => {
            l(format!("context: {}", context.name))
        }
        _ => {}
    }
    l(format!("owner: {}", d.owner));
    if let Role::Service(s) = &d.role {
        l(format!("tier: {}", s.tier.number()));
    }
    if !d.libraries.is_empty() {
        l("libraries:".into());
        for x in &d.libraries {
            l(format!("  - {}", x.name));
        }
    }
    match &d.role {
        Role::Library
        | Role::Contracts { .. }
        | Role::Wire { .. }
        | Role::Kernel
        | Role::KernelWire => {}
        Role::Host { services } => {
            l("services:".into());
            for x in services {
                l(format!("  - {}", x.name));
            }
        }
        Role::Service(s) => {
            if !s.stores.is_empty() {
                l("stores:".into());
                for st in &s.stores {
                    l(format!("  - {}: {}", st.kind.as_str(), st.name));
                }
            }
            if !s.publishes.is_empty() {
                l("publishes:".into());
                for p in &s.publishes {
                    match p {
                        Published::Event(v) => l(format!("  - event: {v}")),
                        Published::Api { contract, protocol } => {
                            l(format!("  - api: {contract} {}", protocol.as_str()))
                        }
                    }
                }
            }
            if !s.consumes.is_empty() {
                l("consumes:".into());
                for c in &s.consumes {
                    l(format!("  - from: {}", c.from.name));
                    match &c.mode {
                        Mode::Sync(call) => {
                            l("    mode: sync".into());
                            l(format!("    pattern: {}", c.pattern.as_str()));
                            l(format!("    api: {}", call.api));
                            l(format!("    reason: {}", text(&call.reason)));
                            l(format!("    deadline: {}ms", call.deadline.0));
                            l(format!("    policy: {}", call.policy));
                            match &call.fallback {
                                Fallback::Fallback(f) => l(format!("    fallback: {}", text(f))),
                                Fallback::NoFallback(r) => {
                                    l(format!("    no-fallback: {}", text(r)))
                                }
                            }
                        }
                        Mode::Async { events } => {
                            l("    mode: async".into());
                            l(format!("    pattern: {}", c.pattern.as_str()));
                            let list: Vec<String> =
                                events.iter().map(|(v, _)| v.to_string()).collect();
                            l(format!("    events: {}", list.join(", ")));
                        }
                    }
                }
            }
            if let Some(slo) = &s.slo {
                l("slo:".into());
                if let Some(a) = slo.availability {
                    l(format!("  availability: {a}"));
                }
                if let Some((p, ms)) = slo.latency {
                    l(format!("  latency: {} {}ms", p.as_str(), ms.0));
                }
            }
        }
    }
    if let Some(r) = &d.run {
        l("run:".into());
        l(format!("  runtime: {}", r.runtime.as_str()));
        l(format!("  entry: {}", r.entry));
        if !r.args.is_empty() {
            l("  args:".into());
            for a in &r.args {
                l(format!("    - {}", text(a)));
            }
        }
        if !r.env.is_empty() {
            l("  env:".into());
            for (n, v) in &r.env {
                l(format!("    - {}", text(&format!("{n}={v}"))));
            }
        }
        l("  cpu:".into());
        l(format!("    weight: {}", r.cpu_weight));
        if let Some(q) = r.cpu_quota {
            l(format!("    quota: {}ms", q.0));
        }
        l(format!("    period: {}ms", r.cpu_period.0));
        l(format!("  memory: {}", size(r.memory_bytes)));
        l(format!("  io-weight: {}", r.io_weight));
        l(format!("  pids: {}", r.pids));
        if !r.ports.is_empty() {
            l("  ports:".into());
            for (p, n) in &r.ports {
                l(format!("    - {} {n}", p.as_str()));
            }
        }
        l(format!("  identity: {}", r.identity));
        if !r.syscalls.is_empty() {
            l("  syscalls:".into());
            for (n, why) in &r.syscalls {
                l(format!("    - name: {n}"));
                l(format!("      reason: {}", text(why)));
            }
        }
    }
    o
}

/// A byte count in the largest binary unit that divides it exactly (it is always a whole number of KiB).
fn size(bytes: u64) -> String {
    for (unit, shift) in [("TiB", 40), ("GiB", 30), ("MiB", 20)] {
        if bytes.is_multiple_of(1 << shift) {
            return format!("{}{unit}", bytes >> shift);
        }
    }
    format!("{}KiB", bytes >> 10)
}
