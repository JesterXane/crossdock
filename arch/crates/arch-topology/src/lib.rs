//! `arch-topology`: the topology manifest format, `topology/*.cxt`, formats 1 and 3 (wiki ARCH-Topology-Format,
//! approved 2026-12-14 in JAM-676 and, for format 3 and its service registry, 2026-12-15 in JAM-678, before this
//! reader was written; rule 14). There is no format 2 (ARCH 11 decision 39).
//!
//! - [`parse`] reads one file: the lexical rules and entry forms (through `decl-lex`, as for `service.cxd`), the
//!   schema, then the manifest checks (a service in two units, a duplicate address or route), into a [`Topology`].
//!   It stops at the first error.
//! - [`plan`] writes one process's plan, which it starts from: `plan/1` for format 1, `plan/2` for format 3 (wiki
//!   sections "The plan" and "Plan 2").
//! - [`check_descriptors`] runs the checks that need the repository's service descriptors (decision 22).
#![forbid(unsafe_code)]

use std::path::Path;

use arch_catalog_model::{Role, ServiceDescriptor};
pub use decl_lex::{Error, Pos};
use decl_lex::{Field, Node, Text};

/// The largest manifest file, in bytes.
pub const MAX_LEN: usize = 64 * 1024;
/// The most units one manifest may list.
pub const MAX_UNITS: usize = 256;
/// The most routes one unit may list.
pub const MAX_ROUTES: usize = 64;
/// The longest data path, in bytes.
pub const MAX_DATA: usize = 4096;
/// The longest route, in bytes.
pub const MAX_ROUTE: usize = 256;

/// The stable error codes: the lexical ones from `decl-lex`, the schema's, and the checks'.
pub mod code {
    pub use decl_lex::code::*;
    /// A key the format does not allow in that place.
    pub const UNKNOWN_KEY: &str = "unknown-key";
    /// A required key is absent, or not where the format puts it.
    pub const MISSING_KEY: &str = "missing-key";
    /// A value that does not match its type.
    pub const BAD_VALUE: &str = "bad-value";
    /// A `format` this reader does not support.
    pub const FORMAT_VERSION: &str = "format-version";
    /// A service in more than one unit.
    pub const DUPLICATE_SERVICE: &str = "duplicate-service";
    /// Two units, or a unit and the router, with the same address.
    pub const DUPLICATE_ADDRESS: &str = "duplicate-address";
    /// A route listed twice in the manifest.
    pub const DUPLICATE_ROUTE: &str = "duplicate-route";
    /// A plan asked for a unit the manifest does not have.
    pub const UNKNOWN_UNIT: &str = "unknown-unit";
    /// A plan asked for a unit with several instances by its service name (format 3).
    pub const AMBIGUOUS_UNIT: &str = "ambiguous-unit";
    /// A unit's service is not a `kind: service` descriptor.
    pub const UNKNOWN_SERVICE: &str = "unknown-service";
    /// No `kind: host` descriptor lists the unit's service.
    pub const NO_HOST: &str = "no-host";
    /// More than one `kind: host` descriptor lists the unit's service.
    pub const MANY_HOSTS: &str = "many-hosts";
    /// A service the unit consumes has no unit in the manifest.
    pub const MISSING_PROVIDER: &str = "missing-provider";

    /// Every code that needs only the manifest, in the order of the wiki page's Errors section.
    pub const MANIFEST: [&str; 16] = [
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
        FORMAT_VERSION,
        DUPLICATE_SERVICE,
        DUPLICATE_ADDRESS,
        DUPLICATE_ROUTE,
        UNKNOWN_UNIT,
        AMBIGUOUS_UNIT,
    ];
    /// The descriptor checks' codes.
    pub const DESCRIPTORS: [&str; 4] = [UNKNOWN_SERVICE, NO_HOST, MANY_HOSTS, MISSING_PROVIDER];
}

/// One process of a unit (format 3; a format 1 unit has exactly one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    /// `<service>@<address>` (wiki ARCH-Topology-Format, "Instances and instance ids").
    pub id: String,
    /// Where its `listen` value starts.
    pub pos: Pos,
    /// Where its host listens.
    pub listen: String,
    /// Its data folder as written: absolute, or relative to the manifest's folder.
    pub data: Option<String>,
    /// Its zone, `default` when not set.
    pub zone: String,
    /// Its cell, `default` when not set.
    pub cell: String,
}

/// One unit: exactly one service, in one or more processes (CLAUDE.md rule 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// The `name` of a `kind: service` descriptor.
    pub service: String,
    /// Where its `service` value starts.
    pub pos: Pos,
    /// Its instances, in the manifest's order: one in the one-instance form.
    pub instances: Vec<Instance>,
    /// The public path prefixes `arch-router` sends to it.
    pub routes: Vec<String>,
}

impl Unit {
    /// The address of its first instance.
    pub fn listen(&self) -> &str {
        &self.instances[0].listen
    }
}

/// The registry's timings, in whole milliseconds (`renewal_threshold` in whole percent), every one set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timings {
    pub renew: u64,
    pub expire: u64,
    pub eviction_interval: u64,
    pub renewal_threshold: u64,
    pub threshold_update_interval: u64,
    pub fetch_interval: u64,
    pub delta_retention: u64,
    pub sync_empty_wait: u64,
    pub stale_after: u64,
}

impl Default for Timings {
    /// Netflix Eureka's defaults, and `stale-after` 3 minutes (wiki ARCH-Topology-Format, "`registry` block").
    fn default() -> Self {
        Timings {
            renew: 30_000,
            expire: 90_000,
            eviction_interval: 60_000,
            renewal_threshold: 85,
            threshold_update_interval: 900_000,
            fetch_interval: 30_000,
            delta_retention: 180_000,
            sync_empty_wait: 300_000,
            stale_after: 180_000,
        }
    }
}

impl Timings {
    /// Every key and its value, in the order of the `registry` block's table.
    pub fn entries(&self) -> [(&'static str, u64); 9] {
        [
            ("renew", self.renew),
            ("expire", self.expire),
            ("eviction-interval", self.eviction_interval),
            ("renewal-threshold", self.renewal_threshold),
            ("threshold-update-interval", self.threshold_update_interval),
            ("fetch-interval", self.fetch_interval),
            ("delta-retention", self.delta_retention),
            ("sync-empty-wait", self.sync_empty_wait),
            ("stale-after", self.stale_after),
        ]
    }

    fn set(&mut self, key: &str, v: u64) {
        match key {
            "renew" => self.renew = v,
            "expire" => self.expire = v,
            "eviction-interval" => self.eviction_interval = v,
            "renewal-threshold" => self.renewal_threshold = v,
            "threshold-update-interval" => self.threshold_update_interval = v,
            "fetch-interval" => self.fetch_interval = v,
            "delta-retention" => self.delta_retention = v,
            "sync-empty-wait" => self.sync_empty_wait = v,
            "stale-after" => self.stale_after = v,
            _ => unreachable!("a key of REGISTRY_KEYS"),
        }
    }
}

/// The service registry of a format 3 manifest (ARCH 11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    /// Its nodes, in the manifest's order: the instances of the unit `registry`.
    pub nodes: Vec<Instance>,
    pub timings: Timings,
}

/// A parsed, manifest-checked topology.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topology {
    /// The manifest's `format`: 1 or 3.
    pub format: u32,
    pub name: String,
    /// Where `arch-router` listens.
    pub router: String,
    /// The registry, in format 3.
    pub registry: Option<Registry>,
    pub units: Vec<Unit>,
}

/// The service name of the registry's nodes.
pub const REGISTRY_SERVICE: &str = "registry";
/// The most registry nodes.
pub const MAX_NODES: usize = 16;
/// The most instances of one unit.
pub const MAX_INSTANCES: usize = 64;

impl Topology {
    /// The unit of `service`, if the manifest has one.
    pub fn unit(&self, service: &str) -> Option<&Unit> {
        self.units.iter().find(|u| u.service == service)
    }

    /// The unit a request path is routed to: the longest route that equals the path or is followed in it by `/`
    /// (wiki section "Routing"). `path` excludes the query.
    pub fn route(&self, path: &str) -> Option<&Unit> {
        let mut best: Option<(&Unit, usize)> = None;
        for u in &self.units {
            for r in &u.routes {
                let hit = path == r
                    || (path.len() > r.len()
                        && path.starts_with(r.as_str())
                        && path.as_bytes()[r.len()] == b'/');
                if hit && best.is_none_or(|(_, n)| r.len() > n) {
                    best = Some((u, r.len()));
                }
            }
        }
        best.map(|(u, _)| u)
    }

    /// Every process the topology starts apart from the router: the registry's nodes, then every unit's instances,
    /// in the manifest's order, each with its service name.
    pub fn processes(&self) -> Vec<(&str, &Instance)> {
        let mut out: Vec<(&str, &Instance)> = Vec::new();
        if let Some(r) = &self.registry {
            out.extend(r.nodes.iter().map(|n| (REGISTRY_SERVICE, n)));
        }
        for u in &self.units {
            out.extend(u.instances.iter().map(|i| (u.service.as_str(), i)));
        }
        out
    }
}

type R<T> = Result<T, Error>;

const ROOT_KEYS: [&str; 4] = ["format", "name", "router", "units"];
const ROOT_KEYS_3: [&str; 5] = ["format", "name", "router", "registry", "units"];
const ROUTER_KEYS: [&str; 1] = ["listen"];
const UNIT_KEYS: [&str; 4] = ["service", "listen", "data", "routes"];
const UNIT_KEYS_3: [&str; 6] = ["service", "listen", "data", "zone", "cell", "routes"];
const LISTED_UNIT_KEYS: [&str; 3] = ["service", "routes", "instances"];
const INSTANCE_KEYS: [&str; 4] = ["listen", "data", "zone", "cell"];
const REGISTRY_KEYS: [&str; 10] = [
    "nodes",
    "renew",
    "expire",
    "eviction-interval",
    "renewal-threshold",
    "threshold-update-interval",
    "fetch-interval",
    "delta-retention",
    "sync-empty-wait",
    "stale-after",
];
const DEFAULT_PLACE: &str = "default";

/// Parses one manifest file's bytes and runs the manifest checks.
pub fn parse(bytes: &[u8]) -> Result<Topology, Error> {
    let text = decl_lex::check_source(bytes, MAX_LEN)?;
    let root = decl_lex::parse(text)?;
    topology(&root)
}

/// Reads and parses the manifest at `path`. A file that cannot be read is the code `io` at `1:1`.
pub fn read(path: &Path) -> Result<Topology, Error> {
    let bytes = std::fs::read(path).map_err(|e| {
        Error::new(
            "io",
            Pos::new(1, 1),
            format!("cannot read the manifest: {e}"),
        )
    })?;
    parse(&bytes)
}

fn topology(root: &Node<'_>) -> R<Topology> {
    let start = Pos::new(1, 1);
    let Node::Map(fields) = root else {
        return Err(Error::new(
            code::BAD_VALUE,
            start,
            "a manifest is a block of 'key: value' entries, not a list",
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
        .filter(|s| decimal(s, 9))
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| bad(ft, "format", "a format number"))?;
    if format != 1 && format != 3 {
        return Err(Error::new(
            code::FORMAT_VERSION,
            ft.pos,
            format!("format {format} is not supported by this reader (it reads formats 1 and 3)"),
        ));
    }
    let v3 = format == 3;
    only(
        fields,
        if v3 { &ROOT_KEYS_3[..] } else { &ROOT_KEYS[..] },
        "a manifest",
    )?;
    let nt = text(required(fields, "name", start, "a manifest")?)?;
    let name = plain(nt)
        .filter(|s| valid_word(s))
        .ok_or_else(|| {
            bad(
                nt,
                "name",
                "a word: a letter, then letters, digits, '_' and '-'",
            )
        })?
        .to_string();

    let rf = required(fields, "router", start, "a manifest")?;
    let Node::Map(router_fields) = &rf.value else {
        return Err(Error::new(
            code::BAD_VALUE,
            rf.pos,
            format!(
                "'router' takes a block with 'listen:', not a {}",
                rf.value.kind()
            ),
        ));
    };
    only(router_fields, &ROUTER_KEYS, "the router block")?;
    let rl = text(required(
        router_fields,
        "listen",
        rf.pos,
        "the router block",
    )?)?;
    let router = address(rl, "listen")?;
    let mut addresses: Vec<String> = vec![router.clone()];

    let registry = if v3 {
        let f = required(fields, "registry", start, "a format 3 manifest")?;
        Some(registry_block(f, &mut addresses)?)
    } else {
        None
    };

    let uf = required(fields, "units", start, "a manifest")?;
    let Node::List(items) = &uf.value else {
        return Err(Error::new(
            code::BAD_VALUE,
            uf.pos,
            format!(
                "'units' takes a list of '- service:' items, not a {}",
                uf.value.kind()
            ),
        ));
    };
    if items.is_empty() {
        return Err(Error::new(
            code::BAD_VALUE,
            uf.pos,
            "'units' lists at least one unit",
        ));
    }
    if items.len() > MAX_UNITS {
        return Err(Error::new(
            code::BAD_VALUE,
            items[MAX_UNITS].pos,
            format!("a manifest lists at most {MAX_UNITS} units"),
        ));
    }
    let mut units: Vec<Unit> = Vec::with_capacity(items.len());
    for item in items {
        let Node::Map(fields) = &item.value else {
            return Err(Error::new(
                code::BAD_VALUE,
                item.pos,
                format!(
                    "each 'units' item is a block that starts with '- service:', not a {}",
                    item.value.kind()
                ),
            ));
        };
        let place = "a unit";
        if fields.first().is_none_or(|f| f.key != "service") {
            return Err(Error::new(
                code::MISSING_KEY,
                item.pos,
                "each unit starts with '- service:'",
            ));
        }
        let listed = v3 && fields.iter().any(|f| f.key == "instances");
        let allowed: &[&str] = match (v3, listed) {
            (false, _) => &UNIT_KEYS,
            (true, false) => &UNIT_KEYS_3,
            (true, true) => &LISTED_UNIT_KEYS,
        };
        only(fields, allowed, place)?;
        let st = text(&fields[0])?;
        let service = plain(st)
            .filter(|s| valid_word(s))
            .ok_or_else(|| {
                bad(
                    st,
                    "service",
                    "a service name: a letter, then letters, digits, '_' and '-'",
                )
            })?
            .to_string();
        if units.iter().any(|u| u.service == service) {
            return Err(Error::new(
                code::DUPLICATE_SERVICE,
                st.pos,
                format!("{service} is in two units; every service runs in exactly one unit"),
            ));
        }
        if v3 && service == REGISTRY_SERVICE {
            return Err(Error::new(
                code::DUPLICATE_SERVICE,
                st.pos,
                "registry is the unit of the registry's nodes; no unit in 'units' may be named registry",
            ));
        }
        let instances = if listed {
            let f = fields
                .iter()
                .find(|f| f.key == "instances")
                .expect("listed");
            let Node::List(iitems) = &f.value else {
                return Err(Error::new(
                    code::BAD_VALUE,
                    f.pos,
                    format!(
                        "'instances' takes a list of '- listen:' items, not a {}",
                        f.value.kind()
                    ),
                ));
            };
            if iitems.is_empty() || iitems.len() > MAX_INSTANCES {
                return Err(Error::new(
                    code::BAD_VALUE,
                    f.pos,
                    format!("'instances' lists 1 to {MAX_INSTANCES} instances"),
                ));
            }
            let mut out = Vec::with_capacity(iitems.len());
            for ii in iitems {
                let Node::Map(ifields) = &ii.value else {
                    return Err(Error::new(
                        code::BAD_VALUE,
                        ii.pos,
                        format!(
                            "each 'instances' item is a block that starts with '- listen:', not a {}",
                            ii.value.kind()
                        ),
                    ));
                };
                if ifields.first().is_none_or(|f| f.key != "listen") {
                    return Err(Error::new(
                        code::MISSING_KEY,
                        ii.pos,
                        "each instance starts with '- listen:'",
                    ));
                }
                only(ifields, &INSTANCE_KEYS, "an instance")?;
                out.push(instance(
                    &service,
                    ifields,
                    ii.pos,
                    "an instance",
                    true,
                    &mut addresses,
                )?);
            }
            out
        } else {
            vec![instance(
                &service,
                fields,
                item.pos,
                place,
                v3,
                &mut addresses,
            )?]
        };
        let mut routes = Vec::new();
        if let Some(f) = fields.iter().find(|f| f.key == "routes") {
            let Node::List(ritems) = &f.value else {
                return Err(Error::new(
                    code::BAD_VALUE,
                    f.pos,
                    format!(
                        "'routes' takes a list of '- /path' items, not a {}",
                        f.value.kind()
                    ),
                ));
            };
            if ritems.is_empty() || ritems.len() > MAX_ROUTES {
                return Err(Error::new(
                    code::BAD_VALUE,
                    f.pos,
                    format!("'routes' lists 1 to {MAX_ROUTES} routes"),
                ));
            }
            for ri in ritems {
                let Node::Text(rt) = &ri.value else {
                    return Err(Error::new(
                        code::BAD_VALUE,
                        ri.pos,
                        format!(
                            "a route is a path such as /api/pim, not a {}",
                            ri.value.kind()
                        ),
                    ));
                };
                let route = plain(rt).filter(|s| valid_route(s)).ok_or_else(|| {
                    bad(
                        rt,
                        "routes",
                        "a route: '/' and 1 to 16 segments of lowercase letters, digits and '-', joined by '/'",
                    )
                })?;
                if routes.iter().any(|r: &String| r == route)
                    || units.iter().any(|u| u.routes.iter().any(|r| r == route))
                {
                    return Err(Error::new(
                        code::DUPLICATE_ROUTE,
                        rt.pos,
                        format!("{route} is listed twice; every route goes to exactly one unit"),
                    ));
                }
                routes.push(route.to_string());
            }
        }
        units.push(Unit {
            service,
            pos: st.pos,
            instances,
            routes,
        });
    }
    Ok(Topology {
        format,
        name,
        router,
        registry,
        units,
    })
}

/// One instance from the fields of a one-instance unit or of an `instances` item. `zoned` allows `zone` and `cell`
/// (format 3); the caller has checked the keys.
fn instance(
    service: &str,
    fields: &[Field<'_>],
    pos: Pos,
    place: &str,
    zoned: bool,
    addresses: &mut Vec<String>,
) -> R<Instance> {
    let lf = required(fields, "listen", pos, place)?;
    let lt = text(lf)?;
    let listen = unique_address(lt, "listen", addresses)?;
    let data = match fields.iter().find(|f| f.key == "data") {
        None => None,
        Some(f) => Some(data_path(text(f)?)?),
    };
    let place_word = |key: &str| -> R<String> {
        match fields.iter().find(|f| f.key == key) {
            Some(f) if zoned => {
                let t = text(f)?;
                plain(t)
                    .filter(|s| valid_place(s))
                    .map(str::to_string)
                    .ok_or_else(|| {
                        bad(
                            t,
                            key,
                            "a word: a lowercase letter, then lowercase letters and digits, in parts joined by single '-'",
                        )
                    })
            }
            _ => Ok(DEFAULT_PLACE.to_string()),
        }
    };
    let zone = place_word("zone")?;
    let cell = place_word("cell")?;
    Ok(Instance {
        id: format!("{service}@{listen}"),
        pos: lt.pos,
        listen,
        data,
        zone,
        cell,
    })
}

fn unique_address(t: &Text<'_>, key: &str, addresses: &mut Vec<String>) -> R<String> {
    let a = address(t, key)?;
    if addresses.contains(&a) {
        return Err(Error::new(
            code::DUPLICATE_ADDRESS,
            t.pos,
            format!("{a} is already used by the router, a registry node or another instance"),
        ));
    }
    addresses.push(a.clone());
    Ok(a)
}

fn registry_block(f: &Field<'_>, addresses: &mut Vec<String>) -> R<Registry> {
    let Node::Map(fields) = &f.value else {
        return Err(Error::new(
            code::BAD_VALUE,
            f.pos,
            format!(
                "'registry' takes a block with 'nodes:', not a {}",
                f.value.kind()
            ),
        ));
    };
    only(fields, &REGISTRY_KEYS, "the registry block")?;
    let nf = required(fields, "nodes", f.pos, "the registry block")?;
    let Node::List(nitems) = &nf.value else {
        return Err(Error::new(
            code::BAD_VALUE,
            nf.pos,
            format!(
                "'nodes' takes a list of '- <address>' items, not a {}",
                nf.value.kind()
            ),
        ));
    };
    if nitems.is_empty() || nitems.len() > MAX_NODES {
        return Err(Error::new(
            code::BAD_VALUE,
            nf.pos,
            format!("'nodes' lists 1 to {MAX_NODES} addresses"),
        ));
    }
    let mut nodes = Vec::with_capacity(nitems.len());
    for ni in nitems {
        let Node::Text(t) = &ni.value else {
            return Err(Error::new(
                code::BAD_VALUE,
                ni.pos,
                format!(
                    "a node is an address such as 127.0.0.1:8761, not a {}",
                    ni.value.kind()
                ),
            ));
        };
        let listen = unique_address(t, "nodes", addresses)?;
        nodes.push(Instance {
            id: format!("{REGISTRY_SERVICE}@{listen}"),
            pos: t.pos,
            listen,
            data: None,
            zone: DEFAULT_PLACE.to_string(),
            cell: DEFAULT_PLACE.to_string(),
        });
    }
    let mut timings = Timings::default();
    for key in &REGISTRY_KEYS[1..] {
        let Some(kf) = fields.iter().find(|x| x.key == *key) else {
            continue;
        };
        let t = text(kf)?;
        let v = if *key == "renewal-threshold" {
            plain(t)
                .and_then(|s| s.strip_suffix('%'))
                .filter(|s| decimal(s, 3))
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|n| (1..=100).contains(n))
                .ok_or_else(|| bad(t, key, "a percent from 1% to 100%"))?
        } else {
            let low = if *key == "sync-empty-wait" || *key == "delta-retention" {
                0
            } else {
                1
            };
            plain(t)
                .and_then(arch_policy::parse_duration)
                .filter(|ms| (low..=arch_policy::MAX_DURATION_MS).contains(ms))
                .ok_or_else(|| {
                    bad(
                        t,
                        key,
                        &format!("a duration ('<n>ms' or '<n>s') from {low}ms to 3600s"),
                    )
                })?
        };
        timings.set(key, v);
    }
    let pair_check = |first: &str, second: &str, ok: bool, need: &str| -> R<()> {
        if ok {
            return Ok(());
        }
        let at = fields
            .iter()
            .find(|x| x.key == second)
            .or_else(|| fields.iter().find(|x| x.key == first))
            .expect("one of the two keys is written when the defaults pass");
        Err(Error::new(
            code::BAD_VALUE,
            at.value.as_text().map_or(at.pos, |t| t.pos),
            format!("'{second}' must be {need} '{first}'"),
        ))
    };
    pair_check(
        "renew",
        "expire",
        timings.expire > timings.renew,
        "more than",
    )?;
    pair_check(
        "fetch-interval",
        "delta-retention",
        timings.delta_retention >= timings.fetch_interval,
        "at least",
    )?;
    Ok(Registry { nodes, timings })
}

/// Whether `s` is a zone or cell word: `[a-z][a-z0-9]*(-[a-z0-9]+)*`, 1 to 64 characters (the resilience catalog's
/// name form).
pub fn valid_place(s: &str) -> bool {
    arch_policy::valid_name(s)
}

/// Whether `s` is a word (wiki ARCH-Service-Descriptor-Format, "Value types"): `[A-Za-z][A-Za-z0-9_-]*`.
pub fn valid_word(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_alphabetic()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

/// Whether `s` is a route: `/`, then 1 to 16 segments of 1 to 64 `a`–`z`, `0`–`9`, `-`, joined by `/`; at most 256
/// bytes.
pub fn valid_route(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('/') else {
        return false;
    };
    s.len() <= MAX_ROUTE && {
        let segs: Vec<&str> = rest.split('/').collect();
        (1..=16).contains(&segs.len())
            && segs.iter().all(|g| {
                (1..=64).contains(&g.len())
                    && g.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            })
    }
}

/// Whether `s` is an address: a host (dotted IPv4, bracketed IPv6 or a lowercase DNS name), `:` and a port 1 to
/// 65535 with no leading zero.
pub fn valid_address(s: &str) -> bool {
    let Some((host, port)) = s.rsplit_once(':') else {
        return false;
    };
    let port_ok = decimal(port, 5) && port.parse::<u32>().is_ok_and(|p| (1..=65535).contains(&p));
    let host_ok = if let Some(inner) = host.strip_prefix('[') {
        inner.strip_suffix(']').is_some_and(valid_ipv6)
    } else {
        valid_ipv4(host) || (valid_dns(host) && !looks_numeric(host))
    };
    port_ok && host_ok
}

/// Dotted-decimal IPv4: four decimal integers 0 to 255 with no leading zero.
fn valid_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| decimal(p, 3) && p.parse::<u16>().is_ok_and(|n| n <= 255))
}

/// A host whose labels are all digits is not a DNS name here: it is a mistyped IPv4 address.
fn looks_numeric(s: &str) -> bool {
    s.split('.').all(|l| l.bytes().all(|c| c.is_ascii_digit()))
}

/// A DNS name: 1 to 253 bytes of labels of 1 to 63 `a`–`z`, `0`–`9`, `-`, not starting or ending with `-`, joined
/// by `.`.
fn valid_dns(s: &str) -> bool {
    (1..=253).contains(&s.len())
        && s.split('.').all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
}

/// The text form of an IPv6 address (RFC 4291, section 2.2), in lowercase: eight groups of 1 to 4 hex digits, at
/// most one `::` standing for one or more zero groups, and an optional dotted IPv4 address in place of the last two
/// groups.
fn valid_ipv6(s: &str) -> bool {
    fn groups(part: &str, allow_v4: bool) -> Option<usize> {
        if part.is_empty() {
            return Some(0);
        }
        let gs: Vec<&str> = part.split(':').collect();
        let mut n = 0;
        for (i, g) in gs.iter().enumerate() {
            if allow_v4 && i == gs.len() - 1 && g.contains('.') {
                if !valid_ipv4(g) {
                    return None;
                }
                n += 2;
            } else if (1..=4).contains(&g.len())
                && g.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            {
                n += 1;
            } else {
                return None;
            }
        }
        Some(n)
    }
    match s.split_once("::") {
        Some((a, b)) => {
            !b.contains("::")
                && matches!((groups(a, false), groups(b, true)), (Some(x), Some(y)) if x + y <= 7)
        }
        None => groups(s, true) == Some(8),
    }
}

/// Whether a data path is absolute: it starts with `/`, `\\`, or a drive letter, `:` and `\` or `/`.
pub fn is_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    p.starts_with('/')
        || p.starts_with("\\\\")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/'))
}

fn address(t: &Text<'_>, key: &str) -> R<String> {
    plain(t)
        .filter(|s| valid_address(s))
        .map(str::to_string)
        .ok_or_else(|| {
            bad(
                t,
                key,
                "an address: a host (IPv4, [IPv6] or a lowercase DNS name), ':' and a port from 1 to 65535",
            )
        })
}

fn data_path(t: &Text<'_>) -> R<String> {
    let v = &*t.value;
    let ok = !v.is_empty() && v.len() <= MAX_DATA && !v.split(['/', '\\']).any(|seg| seg == "..");
    if !ok {
        return Err(bad(
            t,
            "data",
            "a data path of 1 to 4096 bytes with no '..' segment",
        ));
    }
    Ok(v.to_string())
}

/// Writes the plan of `unit` (wiki ARCH-Topology-Format, "The plan" and "Plan 2"): `plan/1` text for a format 1
/// manifest, `plan/2` text for format 3. `unit` is a unit's service name, or in format 3 an instance id.
/// `manifest_dir` is the folder that holds the manifest; a relative data path is joined to it with the platform's
/// separator.
pub fn plan(t: &Topology, unit: &str, manifest_dir: &Path) -> Result<String, Error> {
    plan_with(
        t,
        unit,
        &manifest_dir.to_string_lossy(),
        std::path::MAIN_SEPARATOR,
    )
}

/// The process a plan asks for: its service and instance, or `unknown-unit` or `ambiguous-unit` at `1:1`.
pub fn find<'t>(t: &'t Topology, unit: &str) -> Result<(&'t str, &'t Instance), Error> {
    let processes = t.processes();
    let by_service: Vec<&(&str, &Instance)> =
        processes.iter().filter(|(s, _)| *s == unit).collect();
    match by_service.as_slice() {
        [one] => return Ok(**one),
        [] => {}
        many => {
            let ids: Vec<&str> = many.iter().map(|(_, i)| i.id.as_str()).collect();
            return Err(Error::new(
                code::AMBIGUOUS_UNIT,
                Pos::new(1, 1),
                format!(
                    "{unit} has {} instances; ask for one by its instance id: {}",
                    ids.len(),
                    ids.join(", ")
                ),
            ));
        }
    }
    if t.format == 3
        && let Some(p) = processes.iter().find(|(_, i)| i.id == unit)
    {
        return Ok(*p);
    }
    let mut known: Vec<&str> = Vec::new();
    if t.registry.is_some() {
        known.push(REGISTRY_SERVICE);
    }
    known.extend(t.units.iter().map(|u| u.service.as_str()));
    Err(Error::new(
        code::UNKNOWN_UNIT,
        Pos::new(1, 1),
        format!(
            "the topology {} has no unit {unit}; its units are {}",
            t.name,
            known.join(", ")
        ),
    ))
}

/// [`plan`] with the manifest's folder and the separator given, as the golden files need (`/topology` and `/`).
pub fn plan_with(t: &Topology, unit: &str, manifest_dir: &str, sep: char) -> Result<String, Error> {
    let (service, inst) = find(t, unit)?;
    let mut out = if t.format == 1 {
        format!(
            "plan 1\ntopology {}\nunit {}\nlisten {}\n",
            t.name, service, inst.listen
        )
    } else {
        format!(
            "plan 2\ntopology {}\nunit {}\ninstance {}\nlisten {}\nzone {}\ncell {}\n",
            t.name, service, inst.id, inst.listen, inst.zone, inst.cell
        )
    };
    if let Some(d) = &inst.data {
        out.push_str("data ");
        out.push_str(&resolve(manifest_dir, d, sep));
        out.push('\n');
    }
    out.push_str("router ");
    out.push_str(&t.router);
    out.push('\n');
    if let Some(r) = &t.registry {
        for n in &r.nodes {
            out.push_str(&format!("registry {}\n", n.listen));
        }
        for (k, v) in r.timings.entries() {
            out.push_str(&format!("{k} {v}\n"));
        }
    }
    let mut peers: Vec<(&str, &str)> = t
        .units
        .iter()
        .filter(|p| p.service != service)
        .flat_map(|p| {
            p.instances
                .iter()
                .map(|i| (p.service.as_str(), i.listen.as_str()))
        })
        .collect();
    peers.sort_by(|a, b| {
        a.0.as_bytes()
            .cmp(b.0.as_bytes())
            .then_with(|| a.1.as_bytes().cmp(b.1.as_bytes()))
    });
    for (s, a) in peers {
        out.push_str(&format!("peer {s} {a}\n"));
    }
    Ok(out)
}

/// An absolute data path exactly as written; a relative one joined to `dir` with `sep`, its empty and `.` segments
/// removed.
fn resolve(dir: &str, data: &str, sep: char) -> String {
    if is_absolute(data) {
        return data.to_string();
    }
    let mut out = dir.to_string();
    while out.len() > 1 && (out.ends_with('/') || out.ends_with('\\')) {
        out.pop();
    }
    for seg in data.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if !out.ends_with(['/', '\\']) {
            out.push(sep);
        }
        out.push_str(seg);
    }
    out
}

/// Runs the checks that need the repository's service descriptors (wiki ARCH-Topology-Format, "Checks"): every
/// unit's service is a `kind: service` descriptor listed by exactly one `kind: host` descriptor, and every service it
/// consumes has a unit. Returns every error, in the order of `units`.
pub fn check_descriptors(t: &Topology, descriptors: &[ServiceDescriptor]) -> Vec<Error> {
    let mut errors = Vec::new();
    if let Some(r) = &t.registry
        && !descriptors
            .iter()
            .any(|d| d.name.name == REGISTRY_SERVICE && d.service().is_some())
    {
        errors.push(Error::new(
            code::UNKNOWN_SERVICE,
            r.nodes[0].pos,
            "registry is not the name of a 'kind: service' descriptor, so nothing can run the registry's nodes",
        ));
    }
    for u in &t.units {
        let Some(svc) = descriptors
            .iter()
            .find(|d| d.name.name == u.service)
            .and_then(|d| d.service())
        else {
            errors.push(Error::new(
                code::UNKNOWN_SERVICE,
                u.pos,
                format!(
                    "{} is not the name of a 'kind: service' descriptor",
                    u.service
                ),
            ));
            continue;
        };
        let hosts: Vec<&str> = descriptors
            .iter()
            .filter(|d| matches!(&d.role, Role::Host { services } if services.iter().any(|s| s.name == u.service)))
            .map(|d| d.name.name.as_str())
            .collect();
        match hosts.len() {
            1 => {}
            0 => errors.push(Error::new(
                code::NO_HOST,
                u.pos,
                format!(
                    "no 'kind: host' descriptor lists {}, so nothing can run it",
                    u.service
                ),
            )),
            _ => errors.push(Error::new(
                code::MANY_HOSTS,
                u.pos,
                format!(
                    "{} is listed by more than one host: {}",
                    u.service,
                    hosts.join(", ")
                ),
            )),
        }
        for c in &svc.consumes {
            let registry = t.registry.is_some() && c.from.name == REGISTRY_SERVICE;
            if !registry && t.unit(&c.from.name).is_none() {
                errors.push(Error::new(
                    code::MISSING_PROVIDER,
                    u.pos,
                    format!(
                        "{} consumes {}, which has no unit in this topology",
                        u.service, c.from.name
                    ),
                ));
            }
        }
    }
    errors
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
    fields.iter().find(|f| f.key == key).ok_or_else(|| {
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

/// An unquoted value: typed values (numbers, names, addresses, routes) are never quoted.
fn plain<'t>(t: &'t Text<'_>) -> Option<&'t str> {
    (!t.quoted).then_some(&*t.value)
}

/// A decimal integer of at most `max` digits with no leading zero.
fn decimal(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes().all(|b| b.is_ascii_digit())
        && !(s.len() > 1 && s.starts_with('0'))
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
        format!("'{key}' must be {expected}; found {shown}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for ok in [
            "127.0.0.1:8080",
            "0.0.0.0:1",
            "pim.internal:65535",
            "[::1]:80",
            "[fe80::1:2]:80",
            "[::ffff:10.0.0.1]:9",
            "[1:2:3:4:5:6:7:8]:9",
        ] {
            assert!(valid_address(ok), "{ok}");
        }
        for bad in [
            "127.0.0.1",
            "127.0.0.1:0",
            "127.0.0.1:65536",
            "127.0.0.1:080",
            "1.2.3:80",
            "256.0.0.1:80",
            "01.0.0.1:80",
            "Pim:80",
            "-pim:80",
            "[::1::2]:80",
            "[1:2:3:4:5:6:7:8:9]:80",
            "[FE80::1]:80",
            "::1:80",
        ] {
            assert!(!valid_address(bad), "{bad}");
        }
    }

    #[test]
    fn routes() {
        assert!(valid_route("/api/pim"));
        assert!(valid_route("/a"));
        for bad in ["", "/", "api", "/api/", "/api//pim", "/Api", "/api/p_m"] {
            assert!(!valid_route(bad), "{bad}");
        }
    }

    #[test]
    fn data_paths_resolve() {
        assert_eq!(resolve("/topology", "data/pim", '/'), "/topology/data/pim");
        assert_eq!(
            resolve("/topology/", "./data/./pim", '/'),
            "/topology/data/pim"
        );
        assert_eq!(resolve("/x", "/var/lib/pim", '/'), "/var/lib/pim");
        assert_eq!(resolve("C:\\t", "data/pim", '\\'), "C:\\t\\data\\pim");
        assert_eq!(resolve("/x", "C:\\data\\pim", '/'), "C:\\data\\pim");
        assert_eq!(resolve("/x", "/var/./lib", '\\'), "/var/./lib");
        assert_eq!(resolve("/", "data", '/'), "/data");
    }

    #[test]
    fn longest_route_wins() {
        let t = parse(
            b"format: 1\nname: t\nrouter:\n  listen: 127.0.0.1:1\nunits:\n  - service: a\n    listen: 127.0.0.1:2\n    routes:\n      - /api\n  - service: b\n    listen: 127.0.0.1:3\n    routes:\n      - /api/b\n",
        )
        .unwrap();
        assert_eq!(t.route("/api/b/x").unwrap().service, "b");
        assert_eq!(t.route("/api/b").unwrap().service, "b");
        assert_eq!(t.route("/api/bb").unwrap().service, "a");
        assert_eq!(t.route("/api").unwrap().service, "a");
        assert!(t.route("/apix").is_none());
        assert!(t.route("/").is_none());
    }
}
