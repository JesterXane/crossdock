//! The checks across descriptors and projects (wiki ARCH-Service-Descriptor-Format, "Checks after parsing").

use std::collections::{BTreeMap, BTreeSet};

use arch_catalog_model::{Kind, Mode, Published, Role, ServiceDescriptor, Tier};

use crate::discover::{Described, Project, Repo};
use crate::{Finding, code};

/// The kinds a descriptor of kind `user` may list under `libraries` (CLAUDE.md rule 1, ARCH 2; wiki
/// ARCH-Service-Descriptor-Format, "Checks after parsing"). A service uses only the Kernel, Chassis libraries (every
/// `library` until ARCH 4) and contract packages; a contract package only the Kernel and contract packages; a Chassis
/// library only the Kernel and Chassis libraries; a wire package (ARCH 7) the Kernel, Chassis libraries, contract
/// packages, other wire packages and the Kernel's wire package; the Kernel's wire package (decision 55) the Kernel and
/// Chassis libraries; the Kernel nothing; a host anything.
pub fn may_use(user: Kind) -> &'static [Kind] {
    match user {
        Kind::Service => &[
            Kind::Kernel,
            Kind::Library,
            Kind::Contracts,
            Kind::Wire,
            Kind::KernelWire,
        ],
        Kind::Contracts => &[Kind::Kernel, Kind::Contracts],
        Kind::Wire => &[
            Kind::Kernel,
            Kind::Library,
            Kind::Contracts,
            Kind::Wire,
            Kind::KernelWire,
        ],
        Kind::KernelWire => &[Kind::Kernel, Kind::Library],
        Kind::Library => &[Kind::Kernel, Kind::Library],
        Kind::Kernel => &[],
        Kind::Host => &[
            Kind::Kernel,
            Kind::Library,
            Kind::Contracts,
            Kind::Wire,
            Kind::KernelWire,
            Kind::Service,
        ],
    }
}

/// The packages every Chassis library may use besides [`may_use`]'s kinds: the service registry's contract and wire
/// packages, since discovery is part of the platform (CLAUDE.md rule 1; JAM-678 decision 49).
pub const DISCOVERY_PACKAGES: [&str; 2] = ["registry-contracts", "registry-wire"];

/// Whether a descriptor of kind `user` may use `target` under rule 1: [`may_use`], plus [`DISCOVERY_PACKAGES`] for a
/// Chassis library.
pub fn allowed(user: Kind, target: &ServiceDescriptor) -> bool {
    may_use(user).contains(&target.kind())
        || (user == Kind::Library
            && matches!(target.kind(), Kind::Contracts | Kind::Wire)
            && DISCOVERY_PACKAGES.contains(&target.name.name.as_str()))
}

/// `may_use(user)` in words, for messages.
fn may_use_text(user: Kind) -> String {
    let words: Vec<&str> = may_use(user)
        .iter()
        .map(|k| match k {
            Kind::Kernel => "the Kernel",
            Kind::Library => "Chassis libraries",
            Kind::Contracts => "contract packages",
            Kind::Wire => "wire packages",
            Kind::KernelWire => "the Kernel's wire package",
            Kind::Service => "services",
            Kind::Host => "hosts",
        })
        .collect();
    let text = match words.as_slice() {
        [] => "nothing".to_string(),
        [one] => format!("only {one}"),
        [rest @ .., last] => format!("only {} and {last}", rest.join(", ")),
    };
    if user == Kind::Library {
        format!("{text}, and the registry's contract and wire packages (JAM-678 decision 49)")
    } else {
        text
    }
}

/// `a` or `an`, then the kind.
fn a_kind(k: Kind) -> String {
    let s = k.as_str();
    if s.starts_with(['a', 'e', 'i', 'o', 'u']) {
        format!("an {s}")
    } else {
        format!("a {s}")
    }
}

/// How a descriptor is named in messages: a service with its context, so a dependency error names both contexts.
pub fn label(d: &ServiceDescriptor) -> String {
    match &d.role {
        Role::Service(s) => format!("{} ({})", d.name.name, s.context),
        Role::Library => format!("library {}", d.name.name),
        Role::Host { .. } => format!("host {}", d.name.name),
        Role::Contracts { context } => format!("contracts {} ({})", d.name.name, context.name),
        Role::Wire { context } => format!("wire {} ({})", d.name.name, context.name),
        Role::Kernel => "the Kernel".to_string(),
        Role::KernelWire => "the Kernel's wire package".to_string(),
    }
}

/// Runs every check on what [`crate::discover::load`] read.
pub fn run(repo: &Repo) -> Vec<Finding> {
    let mut out = Vec::new();
    pairing(repo, &mut out);
    let names = names(repo, &mut out);
    for d in &repo.descriptors {
        references(d, &names, &mut out);
    }
    declared_equals_actual(repo, &names, &mut out);
    rule_1(repo, &names, &mut out);
    cycles(&names, &mut out);
    library_cycles(&names, &mut out);
    tiers(repo, &names, &mut out);
    catalogs(repo, &mut out);
    out
}

/// Problem catalogs (ARCH 5; wiki ARCH-Problem-Catalog-Format, "Checks after parsing"): each is next to a
/// `Cargo.toml`, its module is the name of the service described next to it, and modules are unique, `chassis`
/// and `rpc` included.
fn catalogs(repo: &Repo, out: &mut Vec<Finding>) {
    let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
    seen.insert(
        arch_chassis::problem::CHASSIS.module,
        "the chassis (arch-chassis)",
    );
    seen.insert(
        arch_chassis::problem::RPC.module,
        "the chassis's RPC problem types (arch-chassis)",
    );
    for c in &repo.catalogs {
        let module = c.catalog.module.as_str();
        let at = Some(c.catalog.module_pos);
        if !c.beside_cargo {
            out.push(Finding::new(
                &c.file,
                None,
                code::PROBLEM_CATALOG,
                format!(
                    "{} is not next to a Cargo.toml; a problem catalog belongs to a Rust crate",
                    c.file
                ),
            ));
        }
        if let Some(d) = descriptor_of(repo, &c.dir)
            && d.desc.name.name != module
        {
            out.push(Finding::new(
                &c.file,
                at,
                code::PROBLEM_CATALOG,
                format!(
                    "the module is {module}, but the service described next to it ({}) is named {}",
                    d.file, d.desc.name.name
                ),
            ));
        }
        match seen.get(module) {
            Some(first) => out.push(Finding::new(
                &c.file,
                at,
                code::PROBLEM_CATALOG,
                format!("the module {module} is already used by {first}"),
            )),
            None => {
                seen.insert(module, &c.file);
            }
        }
    }
}

/// Every project has exactly one descriptor next to it, and every descriptor exactly one project.
fn pairing(repo: &Repo, out: &mut Vec<Finding>) {
    let mut projects: BTreeMap<&str, Vec<&Project>> = BTreeMap::new();
    for p in &repo.projects {
        projects.entry(p.dir.as_str()).or_default().push(p);
    }
    let described: BTreeSet<&str> = repo.descriptors.iter().map(|d| d.dir.as_str()).collect();
    for p in &repo.projects {
        if !described.contains(p.dir.as_str()) {
            out.push(Finding::new(
                &p.file,
                None,
                code::MISSING_DESCRIPTOR,
                format!(
                    "{} has no {} next to it",
                    p.file,
                    arch_descriptor::FILE_NAME
                ),
            ));
        }
    }
    for d in &repo.descriptors {
        match projects.get(d.dir.as_str()).map(Vec::as_slice) {
            Some([_]) => {}
            Some(many) => out.push(Finding::new(
                &d.file,
                None,
                code::ORPHAN_DESCRIPTOR,
                format!(
                    "there are {} projects next to it ({}); a descriptor describes exactly one",
                    many.len(),
                    many.iter()
                        .map(|p| p.file.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )),
            None => {
                let why = match repo.not_deployable.get(&d.dir) {
                    Some((name, layer)) => format!(
                        "it is next to the Cargo package {name}, whose layer \"{layer}\" is not in its workspace's [workspace.metadata.arch] deployable-layers"
                    ),
                    None => {
                        "there is no .csproj or deployable Cargo package next to it".to_string()
                    }
                };
                out.push(Finding::new(&d.file, None, code::ORPHAN_DESCRIPTOR, why));
            }
        }
    }
}

/// Unique names. Returns each name's first descriptor.
fn names<'a>(repo: &'a Repo, out: &mut Vec<Finding>) -> BTreeMap<&'a str, &'a Described> {
    let mut map: BTreeMap<&str, &Described> = BTreeMap::new();
    for d in &repo.descriptors {
        let n = d.desc.name.name.as_str();
        match map.get(n) {
            Some(first) => out.push(Finding::new(
                &d.file,
                Some(d.desc.name.pos),
                code::DUPLICATE_NAME,
                format!("the name {n} is already used by {}", first.file),
            )),
            None => {
                map.insert(n, d);
            }
        }
    }
    map
}

/// Every name a descriptor refers to exists, with the right kind, and every consumed contract is published.
fn references(d: &Described, names: &BTreeMap<&str, &Described>, out: &mut Vec<Finding>) {
    let me = label(&d.desc);
    let want = |r: &arch_catalog_model::Ref,
                kinds: &[Kind],
                place: &str,
                out: &mut Vec<Finding>|
     -> Option<&Described> {
        match names.get(r.name.as_str()) {
            None => {
                out.push(Finding::new(
                    &d.file,
                    Some(r.pos),
                    code::UNKNOWN_NAME,
                    format!(
                        "{me} lists {} under {place}, but no descriptor has that name",
                        r.name
                    ),
                ));
                None
            }
            Some(t) if !kinds.contains(&t.desc.kind()) => {
                let wanted: Vec<String> = kinds.iter().map(|k| a_kind(*k)).collect();
                out.push(Finding::new(
                    &d.file,
                    Some(r.pos),
                    code::WRONG_KIND,
                    format!(
                        "{me} lists {} under {place}, which must name {}; {} is {} ({})",
                        r.name,
                        wanted.join(" or "),
                        r.name,
                        a_kind(t.desc.kind()),
                        t.file
                    ),
                ));
                None
            }
            Some(t) => Some(t),
        }
    };
    for l in &d.desc.libraries {
        want(
            l,
            &[
                Kind::Library,
                Kind::Contracts,
                Kind::Wire,
                Kind::Kernel,
                Kind::KernelWire,
            ],
            "libraries",
            out,
        );
    }
    match &d.desc.role {
        Role::Library | Role::Kernel | Role::KernelWire => {}
        Role::Contracts { context } | Role::Wire { context } => {
            want(context, &[Kind::Service], "context", out);
        }
        Role::Host { services } => {
            for s in services {
                want(s, &[Kind::Service], "services", out);
            }
        }
        Role::Service(svc) => {
            for c in &svc.consumes {
                let Some(up) = want(&c.from, &[Kind::Service], "consumes", out) else {
                    continue;
                };
                let up_label = label(&up.desc);
                let published = up
                    .desc
                    .service()
                    .map(|s| s.publishes.as_slice())
                    .unwrap_or(&[]);
                match &c.mode {
                    Mode::Sync(call) => {
                        let ok = published
                            .iter()
                            .any(|p| matches!(p, Published::Api { contract, .. } if *contract == call.api));
                        if !ok {
                            out.push(Finding::new(
                                &d.file,
                                Some(call.api_pos),
                                code::UNKNOWN_CONTRACT,
                                format!("{me} calls the API {} of {up_label}, which does not publish it", call.api),
                            ));
                        }
                    }
                    Mode::Async { events } => {
                        for (e, pos) in events {
                            let ok = published
                                .iter()
                                .any(|p| matches!(p, Published::Event(v) if v == e));
                            if !ok {
                                out.push(Finding::new(
                                    &d.file,
                                    Some(*pos),
                                    code::UNKNOWN_CONTRACT,
                                    format!("{me} consumes the event {e} from {up_label}, which does not publish it"),
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The descriptor at a project's folder, if exactly one project is there.
fn descriptor_of<'a>(repo: &'a Repo, dir: &str) -> Option<&'a Described> {
    repo.descriptors.iter().find(|d| d.dir == dir)
}

/// A project's references to other described projects are exactly its `libraries`, plus a host's `services`.
fn declared_equals_actual(repo: &Repo, names: &BTreeMap<&str, &Described>, out: &mut Vec<Finding>) {
    for p in &repo.projects {
        let Some(d) = descriptor_of(repo, &p.dir) else {
            continue;
        };
        if repo.projects.iter().filter(|q| q.dir == p.dir).count() != 1 {
            continue;
        }
        let me = label(&d.desc);
        let mut declared: BTreeMap<&str, (&arch_catalog_model::Ref, &str)> = BTreeMap::new();
        for l in &d.desc.libraries {
            declared.insert(&l.name, (l, "libraries"));
        }
        if let Role::Host { services } = &d.desc.role {
            for s in services {
                declared.insert(&s.name, (s, "services"));
            }
        }
        let mut actual: BTreeSet<&str> = BTreeSet::new();
        for r in &p.refs {
            let Some(t) = descriptor_of(repo, &r.target_dir) else {
                continue;
            };
            let tn = t.desc.name.name.as_str();
            if !actual.insert(tn) {
                continue;
            }
            if declared.contains_key(tn) {
                continue;
            }
            // A reference rule 1 forbids is a rule 1 finding, not an undeclared one.
            let kind = d.desc.kind();
            if !allowed(kind, &t.desc) {
                out.push(Finding::new(
                    &r.file,
                    r.pos,
                    code::RULE_1,
                    format!(
                        "{me} references {} ({}). Under CLAUDE.md rule 1, {} uses {}",
                        label(&t.desc),
                        t.file
                            .trim_end_matches(arch_descriptor::FILE_NAME)
                            .trim_end_matches('/'),
                        a_kind(kind),
                        may_use_text(kind)
                    ),
                ));
                continue;
            }
            let place = if t.desc.kind() == Kind::Service {
                "services"
            } else {
                "libraries"
            };
            out.push(Finding::new(
                &r.file,
                r.pos,
                code::UNDECLARED,
                format!(
                    "{me} references {} in {}, but {} does not list {tn} under {place}",
                    label(&t.desc),
                    p.file,
                    d.file
                ),
            ));
        }
        for (name, (r, place)) in declared {
            if actual.contains(name) {
                continue;
            }
            let Some(t) = names.get(name) else { continue };
            out.push(Finding::new(
                &d.file,
                Some(r.pos),
                code::NOT_REFERENCED,
                format!(
                    "{me} lists {} under {place}, but {} does not reference {}",
                    label(&t.desc),
                    p.file,
                    t.dir
                ),
            ));
        }
    }
}

/// CLAUDE.md rule 1 on every descriptor's declared `libraries` (ARCH 2): see [`may_use`].
fn rule_1(repo: &Repo, names: &BTreeMap<&str, &Described>, out: &mut Vec<Finding>) {
    for d in &repo.descriptors {
        let kind = d.desc.kind();
        for l in &d.desc.libraries {
            let Some(t) = names.get(l.name.as_str()) else {
                continue;
            };
            if !allowed(kind, &t.desc) {
                out.push(Finding::new(
                    &d.file,
                    Some(l.pos),
                    code::RULE_1,
                    format!(
                        "{} lists {} under libraries. Under CLAUDE.md rule 1, {} uses {}",
                        label(&d.desc),
                        label(&t.desc),
                        a_kind(kind),
                        may_use_text(kind)
                    ),
                ));
            }
        }
    }
}

/// No cycles between libraries, contract packages, wire packages and the Kernel through `libraries`. One finding per cycle group,
/// at the alphabetically first member's entry for the next member on the cycle.
fn library_cycles(names: &BTreeMap<&str, &Described>, out: &mut Vec<Finding>) {
    let shared = |k: Kind| {
        matches!(
            k,
            Kind::Library | Kind::Contracts | Kind::Wire | Kind::Kernel | Kind::KernelWire
        )
    };
    let mut graph: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (&n, d) in names {
        if !shared(d.desc.kind()) {
            continue;
        }
        let edges = graph.entry(n).or_default();
        for l in &d.desc.libraries {
            if names
                .get(l.name.as_str())
                .is_some_and(|t| shared(t.desc.kind()))
            {
                edges.push(l.name.as_str());
            }
        }
    }
    for group in strongly_connected(&graph) {
        let first = group[0];
        if group.len() == 1 && !graph[first].contains(&first) {
            continue;
        }
        let members: BTreeSet<&str> = group.iter().copied().collect();
        let path = cycle_path(&graph, first, &members);
        let d = names[first];
        let next = path.get(1).copied().unwrap_or(first);
        let pos = d
            .desc
            .libraries
            .iter()
            .find(|l| l.name == next)
            .map(|l| l.pos);
        let shown: Vec<String> = path.iter().map(|n| label(&names[n].desc)).collect();
        out.push(Finding::new(
            &d.file,
            pos,
            code::CYCLE,
            format!(
                "libraries use each other in a cycle: {}",
                shown.join(" -> ")
            ),
        ));
    }
}

/// No cycles between services through `consumes`. One finding per cycle group (strongly connected component), at
/// the first consume of its alphabetically first service that stays in the group.
fn cycles(names: &BTreeMap<&str, &Described>, out: &mut Vec<Finding>) {
    // The graph: service -> the services it consumes from.
    let mut graph: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (&n, d) in names {
        if let Some(s) = d.desc.service() {
            let edges = graph.entry(n).or_default();
            for c in &s.consumes {
                if names
                    .get(c.from.name.as_str())
                    .is_some_and(|t| t.desc.kind() == Kind::Service)
                {
                    edges.push(c.from.name.as_str());
                }
            }
        }
    }
    for group in strongly_connected(&graph) {
        let first = group[0];
        let self_loop = graph[first].contains(&first);
        if group.len() == 1 && !self_loop {
            continue;
        }
        let members: BTreeSet<&str> = group.iter().copied().collect();
        let path = cycle_path(&graph, first, &members);
        let d = names[first];
        let next = path.get(1).copied().unwrap_or(first);
        let pos = d
            .desc
            .service()
            .and_then(|s| s.consumes.iter().find(|c| c.from.name == next))
            .map(|c| c.from.pos);
        let shown: Vec<String> = path.iter().map(|n| label(&names[n].desc)).collect();
        out.push(Finding::new(
            &d.file,
            pos,
            code::CYCLE,
            format!(
                "services consume each other in a cycle: {}",
                shown.join(" -> ")
            ),
        ));
    }
}

/// Tarjan's strongly connected components (Tarjan 1972, "Depth-first search and linear graph algorithms"), each
/// sorted, iteratively so a deep graph cannot overflow the stack.
fn strongly_connected<'a>(graph: &BTreeMap<&'a str, Vec<&'a str>>) -> Vec<Vec<&'a str>> {
    let mut index: BTreeMap<&str, usize> = BTreeMap::new();
    let mut low: BTreeMap<&str, usize> = BTreeMap::new();
    let mut on_stack: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut groups = Vec::new();
    let mut next = 0;
    for &start in graph.keys() {
        if index.contains_key(start) {
            continue;
        }
        // (node, next edge to visit)
        let mut work: Vec<(&str, usize)> = vec![(start, 0)];
        index.insert(start, next);
        low.insert(start, next);
        next += 1;
        stack.push(start);
        on_stack.insert(start);
        while let Some(&mut (v, ref mut i)) = work.last_mut() {
            let edges = graph.get(v).map(Vec::as_slice).unwrap_or(&[]);
            if let Some(&w) = edges.get(*i) {
                *i += 1;
                if !index.contains_key(w) {
                    index.insert(w, next);
                    low.insert(w, next);
                    next += 1;
                    stack.push(w);
                    on_stack.insert(w);
                    work.push((w, 0));
                } else if on_stack.contains(w) {
                    let lw = index[w];
                    let lv = low[v];
                    low.insert(v, lv.min(lw));
                }
                continue;
            }
            work.pop();
            if let Some(&(parent, _)) = work.last() {
                let lv = low[v];
                let lp = low[parent];
                low.insert(parent, lp.min(lv));
            }
            if low[v] == index[v] {
                let mut group = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack.remove(w);
                    group.push(w);
                    if w == v {
                        break;
                    }
                }
                group.sort_unstable();
                groups.push(group);
            }
        }
    }
    groups.sort();
    groups
}

/// A cycle from `start` back to `start` inside `members`, by breadth-first search (so the shortest), with `start`
/// at both ends.
fn cycle_path<'a>(
    graph: &BTreeMap<&'a str, Vec<&'a str>>,
    start: &'a str,
    members: &BTreeSet<&str>,
) -> Vec<&'a str> {
    let mut prev: BTreeMap<&str, &str> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::from([start]);
    let mut seen = BTreeSet::from([start]);
    while let Some(v) = queue.pop_front() {
        for &w in graph.get(v).map(Vec::as_slice).unwrap_or(&[]) {
            if !members.contains(w) {
                continue;
            }
            if w == start {
                // Walk back from v to start, then reverse: start, ..., v; then close the cycle.
                let mut path = vec![v];
                let mut at = v;
                while at != start {
                    at = prev[at];
                    path.push(at);
                }
                path.reverse();
                path.push(start);
                return path;
            }
            if seen.insert(w) {
                prev.insert(w, v);
                queue.push_back(w);
            }
        }
    }
    vec![start, start]
}

/// No synchronous consume from a tier-1 service to a tier-3 service.
fn tiers(repo: &Repo, names: &BTreeMap<&str, &Described>, out: &mut Vec<Finding>) {
    for d in &repo.descriptors {
        let Some(s) = d.desc.service() else { continue };
        if s.tier != Tier::One {
            continue;
        }
        for c in &s.consumes {
            let Mode::Sync(call) = &c.mode else { continue };
            let Some(up) = names.get(c.from.name.as_str()) else {
                continue;
            };
            if up.desc.service().is_some_and(|u| u.tier == Tier::Three) {
                out.push(Finding::new(
                    &d.file,
                    Some(c.from.pos),
                    code::TIER,
                    format!(
                        "{} ({}, tier 1) calls {} ({}, tier 3) synchronously through {}; a tier-1 service may not depend synchronously on a tier-3 service. Consume its events instead, or change a tier",
                        d.desc.name.name,
                        s.context,
                        up.desc.name.name,
                        up.desc.service().map_or("", |u| u.context.as_str()),
                        call.api
                    ),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph<'a>(
        edges: &[(&'a str, &'a str)],
        nodes: &[&'a str],
    ) -> BTreeMap<&'a str, Vec<&'a str>> {
        let mut g: BTreeMap<&str, Vec<&str>> = nodes.iter().map(|n| (*n, Vec::new())).collect();
        for (a, b) in edges {
            g.get_mut(a).unwrap().push(b);
        }
        g
    }

    #[test]
    fn finds_components_and_shortest_cycles() {
        let g = graph(
            &[("a", "b"), ("b", "c"), ("c", "a"), ("c", "d"), ("e", "e")],
            &["a", "b", "c", "d", "e"],
        );
        let groups = strongly_connected(&g);
        assert_eq!(groups, vec![vec!["a", "b", "c"], vec!["d"], vec!["e"]]);
        let members = BTreeSet::from(["a", "b", "c"]);
        assert_eq!(cycle_path(&g, "a", &members), vec!["a", "b", "c", "a"]);
        assert_eq!(cycle_path(&g, "e", &BTreeSet::from(["e"])), vec!["e", "e"]);
    }

    #[test]
    fn deep_chains_do_not_overflow() {
        let names: Vec<String> = (0..100_000).map(|i| format!("n{i:06}")).collect();
        let mut g: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for w in names.windows(2) {
            g.entry(w[0].as_str()).or_default().push(w[1].as_str());
        }
        g.entry(names.last().unwrap().as_str())
            .or_default()
            .push(names[0].as_str());
        let groups = strongly_connected(&g);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 100_000);
    }
}
