//! The schema of formats 1 and 3 (wiki: ARCH-Service-Descriptor-Format, "Schema, format 1" and "Schema, format 3"),
//! over `decl-lex`'s tree. Format 3 is format 1 plus the `run:` section; there is no format 2.

use arch_catalog_model::{
    Consumed, Fallback, Kind, Mode, Pattern, PortProtocol, Protocol, Published, Ref, Role, Run,
    Runtime, Service, ServiceDescriptor, Slo, Store, StoreKind, SyncCall, Versioned,
};
use decl_lex::{Error, Field, Node, Pos, Text};

use crate::code;
use crate::values;

type R<T> = Result<T, Error>;

const SERVICE_KEYS: [&str; 11] = [
    "format",
    "kind",
    "name",
    "context",
    "owner",
    "tier",
    "libraries",
    "stores",
    "publishes",
    "consumes",
    "slo",
];
const LIBRARY_KEYS: [&str; 5] = ["format", "kind", "name", "owner", "libraries"];
const CONTRACTS_KEYS: [&str; 6] = ["format", "kind", "name", "context", "owner", "libraries"];
const KERNEL_KEYS: [&str; 4] = ["format", "kind", "name", "owner"];
const HOST_KEYS: [&str; 6] = ["format", "kind", "name", "owner", "libraries", "services"];
const SYNC_KEYS: [&str; 9] = [
    "from",
    "mode",
    "pattern",
    "api",
    "reason",
    "deadline",
    "policy",
    "fallback",
    "no-fallback",
];
const ASYNC_KEYS: [&str; 4] = ["from", "mode", "pattern", "events"];
const SLO_KEYS: [&str; 2] = ["availability", "latency"];
const RUN_KEYS: [&str; 11] = [
    "runtime",
    "entry",
    "args",
    "env",
    "cpu",
    "memory",
    "io-weight",
    "pids",
    "ports",
    "identity",
    "syscalls",
];
const CPU_KEYS: [&str; 3] = ["weight", "quota", "period"];
const SYSCALL_KEYS: [&str; 2] = ["name", "reason"];

/// A mapping being checked: its fields, where it starts (for a missing key) and what to call it in messages.
struct Block<'n, 'a> {
    fields: &'n [Field<'a>],
    pos: Pos,
    place: &'static str,
}

impl<'n, 'a> Block<'n, 'a> {
    fn of(node: &'n Node<'a>, pos: Pos, place: &'static str, what: &str) -> R<Block<'n, 'a>> {
        match node {
            Node::Map(fields) => Ok(Block { fields, pos, place }),
            other => Err(Error::new(
                code::BAD_VALUE,
                pos,
                format!(
                    "{what} must be a block of 'key: value' entries, not a {}",
                    other.kind()
                ),
            )),
        }
    }

    fn only(&self, allowed: &[&str]) -> R<()> {
        for f in self.fields {
            if !allowed.contains(&f.key) {
                return Err(Error::new(
                    code::UNKNOWN_KEY,
                    f.pos,
                    format!(
                        "'{}' is not allowed in {}. Allowed: {}.",
                        f.key,
                        self.place,
                        allowed.join(", ")
                    ),
                ));
            }
        }
        Ok(())
    }

    fn get(&self, key: &str) -> Option<&'n Field<'a>> {
        self.fields.iter().find(|f| f.key == key)
    }

    fn required(&self, key: &str) -> R<&'n Field<'a>> {
        self.get(key).ok_or_else(|| {
            Error::new(
                code::MISSING_KEY,
                self.pos,
                format!("'{key}' is required in {}", self.place),
            )
        })
    }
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

/// A typed value: `parse` must accept the field's text, which is described as `expected` otherwise.
fn typed<T>(f: &Field<'_>, expected: &str, parse: impl Fn(&Text<'_>) -> Option<T>) -> R<T> {
    let t = text(f)?;
    parse(t).ok_or_else(|| bad(t, f.key, expected))
}

fn bad(t: &Text<'_>, key: &str, expected: &str) -> Error {
    let shown = if t.quoted {
        format!("\"{}\"", t.value)
    } else {
        t.value.to_string()
    };
    Error::new(
        code::BAD_VALUE,
        t.pos,
        format!("'{key}: {shown}' is not valid: expected {expected}"),
    )
}

/// Free text: unquoted or quoted, not empty.
fn words(f: &Field<'_>) -> R<String> {
    typed(f, "text", |t| {
        (!t.value.is_empty()).then(|| t.value.to_string())
    })
}

fn word(f: &Field<'_>, what: &str) -> R<String> {
    typed(f, what, values::word)
}

fn list<'n, 'a>(f: &'n Field<'a>) -> R<&'n [decl_lex::Item<'a>]> {
    f.value.as_list().ok_or_else(|| {
        Error::new(
            code::BAD_VALUE,
            f.pos,
            format!(
                "'{}' takes a list of '- ' items, not a {}",
                f.key,
                f.value.kind()
            ),
        )
    })
}

/// A list of words, each kept with its position.
fn word_list(f: &Field<'_>, what: &str) -> R<Vec<Ref>> {
    list(f)?
        .iter()
        .map(|item| match &item.value {
            Node::Text(t) => values::word(t)
                .map(|w| Ref::new(w, t.pos))
                .ok_or_else(|| bad(t, f.key, what)),
            other => Err(Error::new(
                code::BAD_VALUE,
                item.pos,
                format!(
                    "each '{}' item is a single {what}, not a {}",
                    f.key,
                    other.kind()
                ),
            )),
        })
        .collect()
}

pub fn descriptor(root: &Node<'_>) -> R<ServiceDescriptor> {
    let start = Pos::new(1, 1);
    let root = Block::of(root, start, "a descriptor", "a descriptor")?;
    let Some(first) = root.fields.first() else {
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
    let format = typed(first, "a format number", |t| {
        values::plain(t).and_then(|s| {
            let ok = !s.is_empty()
                && s.len() <= 9
                && s.bytes().all(|b| b.is_ascii_digit())
                && !(s.len() > 1 && s.starts_with('0'));
            ok.then(|| s.parse::<u32>().ok()).flatten()
        })
    })?;
    if !arch_catalog_model::FORMAT_VERSIONS.contains(&format) {
        return Err(Error::new(
            code::FORMAT_VERSION,
            text(first)?.pos,
            format!("format {format} is not supported by this reader (it reads formats 1 and 3)"),
        ));
    }

    let kind_field = root.required("kind")?;
    let kind = typed(
        kind_field,
        "service, library, host, contracts, wire, kernel or kernel-wire",
        |t| {
            let v = values::plain(t)?;
            Kind::ALL.into_iter().find(|k| k.as_str() == v)
        },
    )?;
    let mut allowed: Vec<&str> = match kind {
        Kind::Service => SERVICE_KEYS.to_vec(),
        Kind::Library | Kind::KernelWire => LIBRARY_KEYS.to_vec(),
        Kind::Host => HOST_KEYS.to_vec(),
        Kind::Contracts | Kind::Wire => CONTRACTS_KEYS.to_vec(),
        Kind::Kernel => KERNEL_KEYS.to_vec(),
    };
    // A `run:` section says how a process starts, so only the kinds that run as processes take one.
    if format >= 3 && matches!(kind, Kind::Service | Kind::Host) {
        allowed.push("run");
    }
    root.only(&allowed)?;

    let name_field = root.required("name")?;
    let name = Ref::new(
        word(
            name_field,
            "a name (a letter, then letters, digits, '_' and '-')",
        )?,
        text(name_field)?.pos,
    );
    if kind == Kind::Kernel && name.name != "kernel" {
        return Err(Error::new(
            code::BAD_VALUE,
            name.pos,
            format!("the Kernel is named 'kernel', not '{}'", name.name),
        ));
    }
    if kind == Kind::KernelWire && name.name != "kernel-wire" {
        return Err(Error::new(
            code::BAD_VALUE,
            name.pos,
            format!(
                "the Kernel's wire package is named 'kernel-wire', not '{}'",
                name.name
            ),
        ));
    }
    let owner = word(
        root.required("owner")?,
        "an owner name (a letter, then letters, digits, '_' and '-')",
    )?;
    let libraries = match root.get("libraries") {
        Some(f) => word_list(f, "a library name")?,
        None => Vec::new(),
    };
    let role = match kind {
        Kind::Library => Role::Library,
        Kind::Host => Role::Host {
            services: word_list(root.required("services")?, "a service name")?,
        },
        Kind::Service => Role::Service(service(&root)?),
        Kind::Contracts => {
            let f = root.required("context")?;
            Role::Contracts {
                context: Ref::new(
                    word(f, "the name of the service whose package it is")?,
                    text(f)?.pos,
                ),
            }
        }
        Kind::Wire => {
            let f = root.required("context")?;
            Role::Wire {
                context: Ref::new(
                    word(f, "the name of the service whose package it is")?,
                    text(f)?.pos,
                ),
            }
        }
        Kind::Kernel => Role::Kernel,
        Kind::KernelWire => Role::KernelWire,
    };
    let run = match root.get("run") {
        Some(f) => Some(run(f)?),
        None => None,
    };
    Ok(ServiceDescriptor {
        format,
        name,
        owner,
        libraries,
        role,
        run,
    })
}

/// A list with at most `max` items.
fn bounded<'n, 'a>(f: &'n Field<'a>, max: usize) -> R<&'n [decl_lex::Item<'a>]> {
    let items = list(f)?;
    if let Some(extra) = items.get(max) {
        return Err(Error::new(
            code::BAD_VALUE,
            extra.pos,
            format!("'{}' has more than {max} items", f.key),
        ));
    }
    Ok(items)
}

/// A list item that must be a single text value.
fn item_text<'n, 'a>(item: &'n decl_lex::Item<'a>, list: &str) -> R<&'n Text<'a>> {
    match &item.value {
        Node::Text(t) => Ok(t),
        other => Err(Error::new(
            code::BAD_VALUE,
            item.pos,
            format!(
                "each '{list}' item is a single value, not a {}",
                other.kind()
            ),
        )),
    }
}

fn integer_in(f: &Field<'_>, lo: u64, hi: u64) -> R<u64> {
    typed(f, &format!("an integer from {lo} to {hi}"), |t| {
        values::plain(t).and_then(|s| values::integer_in(s, lo, hi))
    })
}

fn run(f: &Field<'_>) -> R<Run> {
    let b = Block::of(&f.value, f.pos, "the run block", "'run'")?;
    b.only(&RUN_KEYS)?;
    let runtime = typed(
        b.required("runtime")?,
        "dotnet-self-contained or static-native",
        |t| {
            let v = values::plain(t)?;
            Runtime::ALL.into_iter().find(|r| r.as_str() == v)
        },
    )?;
    let entry = typed(
        b.required("entry")?,
        "a path (see ARCH-Artifact-Format, Files)",
        |t| {
            values::plain(t)
                .filter(|s| values::is_artifact_path(s))
                .map(str::to_string)
        },
    )?;
    let args = match b.get("args") {
        Some(f) => bounded(f, 256)?
            .iter()
            .map(|item| {
                let t = item_text(item, f.key)?;
                values::argument(&t.value, 0, 4096)
                    .map(str::to_string)
                    .ok_or_else(|| bad(t, f.key, "0 to 4096 bytes of printable ASCII"))
            })
            .collect::<R<Vec<_>>>()?,
        None => Vec::new(),
    };
    let mut env: Vec<(String, String)> = Vec::new();
    if let Some(f) = b.get("env") {
        for item in bounded(f, 256)? {
            let t = item_text(item, f.key)?;
            let (n, v) = values::env_entry(&t.value).ok_or_else(|| {
                bad(
                    t,
                    f.key,
                    "NAME=value, the name of A-Z, 0-9 and _ (not starting with a digit)",
                )
            })?;
            if env.iter().any(|(m, _)| m == n) {
                return Err(bad(t, f.key, "a name not already in 'env'"));
            }
            env.push((n.to_string(), v.to_string()));
        }
    }
    let cpu_field = b.required("cpu")?;
    let cpu = Block::of(&cpu_field.value, cpu_field.pos, "the cpu block", "'cpu'")?;
    cpu.only(&CPU_KEYS)?;
    let cpu_weight = integer_in(cpu.required("weight")?, 1, 10_000)? as u16;
    let cpu_period = typed(
        cpu.required("period")?,
        "a duration from 1ms to 1000ms",
        |t| {
            values::plain(t)
                .and_then(values::duration)
                .filter(|d| d.0 <= 1000)
        },
    )?;
    let cpu_quota = match cpu.get("quota") {
        Some(q) => Some(typed(
            q,
            "a duration from 1ms to 3600s, such as 200ms",
            |t| values::plain(t).and_then(values::duration),
        )?),
        None => None,
    };
    let memory_bytes = typed(
        b.required("memory")?,
        "a size such as 512MiB (KiB, MiB, GiB or TiB), a whole number of 4 KiB pages",
        |t| values::plain(t).and_then(values::size),
    )?;
    let io_weight = integer_in(b.required("io-weight")?, 1, 10_000)? as u16;
    let pids = integer_in(b.required("pids")?, 1, u64::from(u32::MAX))? as u32;
    let mut ports: Vec<(PortProtocol, u16)> = Vec::new();
    if let Some(f) = b.get("ports") {
        for item in bounded(f, 256)? {
            let t = item_text(item, f.key)?;
            let p = values::plain(t).and_then(values::port).ok_or_else(|| {
                bad(
                    t,
                    f.key,
                    "tcp or udp and a port from 1 to 65535, such as 'tcp 8080'",
                )
            })?;
            if ports.contains(&p) {
                return Err(bad(t, f.key, "a port not already in 'ports'"));
            }
            ports.push(p);
        }
    }
    let identity = typed(
        b.required("identity")?,
        "1 to 253 bytes of a-z, 0-9, '.' and '-'",
        |t| {
            values::plain(t)
                .filter(|s| values::is_identity(s))
                .map(str::to_string)
        },
    )?;
    let mut syscalls: Vec<(String, String)> = Vec::new();
    if let Some(f) = b.get("syscalls") {
        for item in bounded(f, 64)? {
            let sb = Block::of(
                &item.value,
                item.pos,
                "a syscalls item",
                "each 'syscalls' item",
            )?;
            sb.only(&SYSCALL_KEYS)?;
            if sb.fields[0].key != "name" {
                return Err(Error::new(
                    code::MISSING_KEY,
                    sb.fields[0].pos,
                    "a syscalls item starts with '- name: <system call>'",
                ));
            }
            let name_field = sb.required("name")?;
            let name = typed(
                name_field,
                "a system call name: 1 to 64 bytes of a-z, 0-9 and _",
                |t| {
                    values::plain(t)
                        .filter(|s| values::is_syscall(s))
                        .map(str::to_string)
                },
            )?;
            if syscalls.iter().any(|(m, _)| *m == name) {
                return Err(bad(
                    text(name_field)?,
                    "name",
                    "a system call not already in 'syscalls'",
                ));
            }
            let reason_field = sb.required("reason")?;
            let rt = text(reason_field)?;
            let reason = values::argument(&rt.value, 1, 512)
                .map(str::to_string)
                .ok_or_else(|| bad(rt, "reason", "1 to 512 bytes of printable ASCII"))?;
            syscalls.push((name, reason));
        }
    }
    Ok(Run {
        runtime,
        entry,
        args,
        env,
        cpu_weight,
        cpu_quota,
        cpu_period,
        memory_bytes,
        io_weight,
        pids,
        ports,
        identity,
        syscalls,
    })
}

fn service(root: &Block<'_, '_>) -> R<Service> {
    let context = words(root.required("context")?)?;
    let tier = typed(root.required("tier")?, "1, 2 or 3", values::tier)?;
    let stores = match root.get("stores") {
        Some(f) => list(f)?
            .iter()
            .map(|item| {
                let field = single(item, f.key, &StoreKind::ALL.map(StoreKind::as_str))?;
                let kind = StoreKind::ALL
                    .into_iter()
                    .find(|k| k.as_str() == field.key)
                    .expect("single() returns only allowed keys");
                Ok(Store {
                    kind,
                    name: word(field, "a store name")?,
                })
            })
            .collect::<R<Vec<_>>>()?,
        None => Vec::new(),
    };
    let publishes = match root.get("publishes") {
        Some(f) => list(f)?
            .iter()
            .map(|item| {
                let field = single(item, f.key, &["event", "api"])?;
                if field.key == "event" {
                    Ok(Published::Event(typed(
                        field,
                        "a versioned name, such as 'ItemCreated v1'",
                        |t| values::plain(t).and_then(values::versioned),
                    )?))
                } else {
                    typed(
                        field,
                        "a versioned name and a protocol, such as 'PimHttp v1 http'",
                        |t| {
                            let s = values::plain(t)?;
                            let (contract, protocol) = s.rsplit_once(' ')?;
                            let protocol = match protocol {
                                "http" => Protocol::Http,
                                _ => return None,
                            };
                            Some(Published::Api {
                                contract: values::versioned(contract)?,
                                protocol,
                            })
                        },
                    )
                }
            })
            .collect::<R<Vec<_>>>()?,
        None => Vec::new(),
    };
    let consumes = match root.get("consumes") {
        Some(f) => list(f)?.iter().map(consumed).collect::<R<Vec<_>>>()?,
        None => Vec::new(),
    };
    let slo = match root.get("slo") {
        Some(f) => Some(slo(f)?),
        None => None,
    };
    Ok(Service {
        context,
        tier,
        stores,
        publishes,
        consumes,
        slo,
    })
}

/// A list item that must be a block of exactly one entry whose key is one of `allowed`.
fn single<'n, 'a>(item: &'n decl_lex::Item<'a>, list: &str, allowed: &[&str]) -> R<&'n Field<'a>> {
    let fields = match &item.value {
        Node::Map(fields) => fields,
        other => {
            return Err(Error::new(
                code::BAD_VALUE,
                item.pos,
                format!(
                    "each '{list}' item is '- <kind>: <value>' with a kind of {}, not a {}",
                    allowed.join(", "),
                    other.kind()
                ),
            ));
        }
    };
    let first = &fields[0];
    if !allowed.contains(&first.key) {
        return Err(Error::new(
            code::UNKNOWN_KEY,
            first.pos,
            format!(
                "'{}' is not allowed in a '{list}' item. Allowed: {}.",
                first.key,
                allowed.join(", ")
            ),
        ));
    }
    if let Some(extra) = fields.get(1) {
        return Err(Error::new(
            code::UNKNOWN_KEY,
            extra.pos,
            format!(
                "a '{list}' item has exactly one entry; '{}' is a second one",
                extra.key
            ),
        ));
    }
    Ok(first)
}

fn consumed(item: &decl_lex::Item<'_>) -> R<Consumed> {
    let b = Block::of(
        &item.value,
        item.pos,
        "a consumes item",
        "each 'consumes' item",
    )?;
    if b.fields[0].key != "from" {
        return Err(Error::new(
            code::MISSING_KEY,
            b.fields[0].pos,
            "a consumes item starts with '- from: <service name>'",
        ));
    }
    let from_field = &b.fields[0];
    let from = Ref::new(word(from_field, "a service name")?, text(from_field)?.pos);
    let is_sync = typed(
        b.required("mode")?,
        "sync or async",
        |t| match values::plain(t)? {
            "sync" => Some(true),
            "async" => Some(false),
            _ => None,
        },
    )?;
    b.only(if is_sync { &SYNC_KEYS } else { &ASYNC_KEYS })?;
    let pattern = typed(
        b.required("pattern")?,
        "acl, ohs, conformist, partnership or published-language",
        |t| {
            let v = values::plain(t)?;
            Pattern::ALL.into_iter().find(|p| p.as_str() == v)
        },
    )?;
    let mode = if is_sync {
        let api_field = b.required("api")?;
        let api = typed(
            api_field,
            "a versioned name, such as 'PartnerLookup v1'",
            |t| values::plain(t).and_then(values::versioned),
        )?;
        let fallback = match (b.get("fallback"), b.get("no-fallback")) {
            (Some(f), None) => Fallback::Fallback(words(f)?),
            (None, Some(f)) => Fallback::NoFallback(words(f)?),
            (Some(a), Some(b2)) => {
                return Err(Error::new(
                    code::BAD_VALUE,
                    a.pos.max(b2.pos),
                    "give either 'fallback' or 'no-fallback', not both",
                ));
            }
            (None, None) => {
                return Err(Error::new(
                    code::MISSING_KEY,
                    b.pos,
                    "a sync consumes item needs 'fallback' (what happens when the call fails) or 'no-fallback' (why there is none); rule 10",
                ));
            }
        };
        Mode::Sync(SyncCall {
            api,
            api_pos: text(api_field)?.pos,
            reason: words(b.required("reason")?)?,
            deadline: typed(
                b.required("deadline")?,
                "a duration from 1ms to 3600s, such as 200ms",
                |t| values::plain(t).and_then(values::duration),
            )?,
            policy: word(b.required("policy")?, "a policy name")?,
            fallback,
        })
    } else {
        let f = b.required("events")?;
        let t = text(f)?;
        let s =
            values::plain(t).ok_or_else(|| bad(t, f.key, "versioned names separated by ', '"))?;
        let mut events: Vec<(Versioned, Pos)> = Vec::new();
        let mut offset = 0u32;
        for part in s.split(", ") {
            let pos = Pos::new(t.pos.line, t.pos.column + offset);
            offset += u32::try_from(part.len() + 2).unwrap_or(u32::MAX);
            let v = values::versioned(part).ok_or_else(|| {
                bad(t, f.key, "versioned names separated by ', ', such as 'OrderPlaced v1, OrderCancelled v1'")
            })?;
            events.push((v, pos));
        }
        Mode::Async { events }
    };
    Ok(Consumed {
        from,
        pattern,
        mode,
    })
}

fn slo(f: &Field<'_>) -> R<Slo> {
    let b = Block::of(&f.value, f.pos, "the slo block", "'slo'")?;
    b.only(&SLO_KEYS)?;
    Ok(Slo {
        availability: match b.get("availability") {
            Some(a) => Some(typed(a, "a percentage up to 100%, such as 99.9%", |t| {
                values::plain(t).and_then(values::percent)
            })?),
            None => None,
        },
        latency: match b.get("latency") {
            Some(l) => Some(typed(
                l,
                "a percentile (p50, p90, p95, p99 or p99.9) and a duration, such as 'p99 50ms'",
                |t| values::plain(t).and_then(values::latency),
            )?),
            None => None,
        },
    })
}
