//! The canonical text of a parsed descriptor: one fact per line, in a fixed order, with positions. The golden files'
//! `.model` files hold it, so every later reader can be checked to read format 1 to the same model (rule 14). It is
//! written here, not derived from `Debug`, so it never changes with the compiler.

use std::fmt::Write;

use arch_catalog_model::{Fallback, Mode, Published, Role, ServiceDescriptor};

/// Text in double quotes, with `"` and `\` escaped as in the format.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The canonical text. Every line ends with `\n`.
pub fn canonical(d: &ServiceDescriptor) -> String {
    let mut o = String::new();
    let mut line = |s: String| {
        o.push_str(&s);
        o.push('\n');
    };
    line(format!("format {}", d.format));
    line(format!("kind {}", d.kind()));
    line(format!("name {} @{}", d.name.name, d.name.pos));
    line(format!("owner {}", d.owner));
    for l in &d.libraries {
        line(format!("library {} @{}", l.name, l.pos));
    }
    match &d.role {
        Role::Library | Role::Kernel | Role::KernelWire => {}
        Role::Contracts { context } | Role::Wire { context } => {
            line(format!("context {} @{}", context.name, context.pos));
        }
        Role::Host { services } => {
            for s in services {
                line(format!("service {} @{}", s.name, s.pos));
            }
        }
        Role::Service(s) => {
            line(format!("context {}", quoted(&s.context)));
            line(format!("tier {}", s.tier.number()));
            for st in &s.stores {
                line(format!("store {} {}", st.kind.as_str(), st.name));
            }
            for p in &s.publishes {
                match p {
                    Published::Event(v) => line(format!("publish event {v}")),
                    Published::Api { contract, protocol } => {
                        line(format!("publish api {contract} {}", protocol.as_str()))
                    }
                }
            }
            for c in &s.consumes {
                let mut t = format!(
                    "consume from {} @{} pattern {}",
                    c.from.name,
                    c.from.pos,
                    c.pattern.as_str()
                );
                match &c.mode {
                    Mode::Sync(call) => {
                        let _ = write!(
                            t,
                            " sync api {} @{} deadline {}ms policy {} reason {}",
                            call.api,
                            call.api_pos,
                            call.deadline.0,
                            call.policy,
                            quoted(&call.reason)
                        );
                        match &call.fallback {
                            Fallback::Fallback(f) => {
                                let _ = write!(t, " fallback {}", quoted(f));
                            }
                            Fallback::NoFallback(r) => {
                                let _ = write!(t, " no-fallback {}", quoted(r));
                            }
                        }
                    }
                    Mode::Async { events } => {
                        t.push_str(" async");
                        for (v, pos) in events {
                            let _ = write!(t, " event {v} @{pos}");
                        }
                    }
                }
                line(t);
            }
            if let Some(slo) = &s.slo {
                if let Some(a) = slo.availability {
                    line(format!("slo availability {} ({} per million)", a, a.0));
                }
                if let Some((p, ms)) = slo.latency {
                    line(format!("slo latency {} {}ms", p.as_str(), ms.0));
                }
            }
        }
    }
    if let Some(r) = &d.run {
        line(format!("run runtime {}", r.runtime.as_str()));
        line(format!("run entry {}", quoted(&r.entry)));
        for (i, a) in r.args.iter().enumerate() {
            line(format!("run arg {i} {}", quoted(a)));
        }
        for (n, v) in &r.env {
            line(format!("run env {n} {}", quoted(v)));
        }
        let quota = match r.cpu_quota {
            Some(q) => format!("{}ms", q.0),
            None => "none".into(),
        };
        line(format!(
            "run cpu weight {} period {}ms quota {quota}",
            r.cpu_weight, r.cpu_period.0
        ));
        line(format!("run memory {} bytes", r.memory_bytes));
        line(format!("run io-weight {}", r.io_weight));
        line(format!("run pids {}", r.pids));
        for (p, n) in &r.ports {
            line(format!("run port {} {n}", p.as_str()));
        }
        line(format!("run identity {}", r.identity));
        for (n, why) in &r.syscalls {
            line(format!("run syscall {n} {}", quoted(why)));
        }
    }
    o
}
