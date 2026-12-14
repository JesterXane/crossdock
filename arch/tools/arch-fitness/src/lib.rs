//! `arch-fitness`: Crossdock's architecture fitness functions (ARCH 1, JAM-668), with the standard library only.
//!
//! It reads every `service.cxd` descriptor (wiki ARCH-Service-Descriptor-Format) and every project it describes,
//! then checks the set, as the format page's "Checks after parsing" section lists:
//!
//! - every `.csproj` under `src/`, and every Cargo package in a deployable layer of `arch/`, `msg/` or `orm/`, has
//!   exactly one descriptor next to it, and every descriptor has exactly one such project next to it;
//! - names are unique, and every name a descriptor refers to exists with the right kind;
//! - declared equals actual: a project's references to other described projects are exactly its `libraries`, plus
//!   a host's `services`;
//! - CLAUDE.md rule 1: what C# services and the shared libraries may use; no service references another;
//! - no cycles between services through `consumes`;
//! - no synchronous consume from a tier-1 service to a tier-3 service.
//!
//! It also writes the generated wiki pages Context Map, Services and Problem Types ([`pages`]). The command line is in [`cli`].
#![forbid(unsafe_code)]

pub mod checks;
pub mod cli;
pub mod discover;
pub mod pages;

use std::fmt;
use std::path::Path;

pub use arch_descriptor::Pos;

/// The stable codes of `arch-fitness`'s own findings. A descriptor that does not parse is reported with the
/// format's code (wiki ARCH-Service-Descriptor-Format, Errors), and a project file that cannot be read exactly with
/// `project-file`.
pub mod code {
    /// A project with no descriptor next to it.
    pub const MISSING_DESCRIPTOR: &str = "missing-descriptor";
    /// A descriptor with no project next to it, or with more than one.
    pub const ORPHAN_DESCRIPTOR: &str = "orphan-descriptor";
    /// Two descriptors with the same name.
    pub const DUPLICATE_NAME: &str = "duplicate-name";
    /// A reference to a name no descriptor has.
    pub const UNKNOWN_NAME: &str = "unknown-name";
    /// A reference to a descriptor of the wrong kind (for example a service listed under `libraries`).
    pub const WRONG_KIND: &str = "wrong-kind";
    /// A consumed API or event the upstream service does not publish.
    pub const UNKNOWN_CONTRACT: &str = "unknown-contract";
    /// A project reference the descriptor does not declare.
    pub const UNDECLARED: &str = "undeclared-reference";
    /// A declared library or service the project does not reference.
    pub const NOT_REFERENCED: &str = "not-referenced";
    /// A reference CLAUDE.md rule 1 forbids.
    pub const RULE_1: &str = "rule-1";
    /// A cycle between services through `consumes`.
    pub const CYCLE: &str = "cycle";
    /// A synchronous consume from a tier-1 service to a tier-3 service.
    pub const TIER: &str = "tier";
    /// A project file or Cargo manifest that cannot be read exactly, or a reference to a project that does not
    /// exist or has no descriptor.
    pub const PROJECT_FILE: &str = "project-file";
    /// A generated wiki page that is not up to date (`pages --check`).
    pub const STALE_PAGE: &str = "stale-page";
    /// A problem catalog (`problems.cxp`, ARCH 5) that is not next to a `Cargo.toml`, whose module is not its
    /// service's name, or whose module another catalog or the chassis already uses. A catalog that does not parse
    /// is reported with the format's code (wiki ARCH-Problem-Catalog-Format, Errors).
    pub const PROBLEM_CATALOG: &str = "problem-catalog";
    /// A `sync` consume whose `policy` is not in the policy catalog `contracts/policies.cxr` (ARCH 13, JAM-680,
    /// decision 5; wiki ARCH-Resilience-Policy-Format). A catalog that does not parse is reported with the format's
    /// code.
    pub const UNKNOWN_POLICY: &str = "unknown-policy";

    /// Every code of `arch-fitness`'s own, in the order above.
    pub const ALL: [&str; 15] = [
        MISSING_DESCRIPTOR,
        ORPHAN_DESCRIPTOR,
        DUPLICATE_NAME,
        UNKNOWN_NAME,
        WRONG_KIND,
        UNKNOWN_CONTRACT,
        UNDECLARED,
        NOT_REFERENCED,
        RULE_1,
        CYCLE,
        TIER,
        PROJECT_FILE,
        STALE_PAGE,
        PROBLEM_CATALOG,
        UNKNOWN_POLICY,
    ];
}

/// One problem: a file relative to the repository root (with `/`), a position when known, a stable code and a
/// message.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub file: String,
    pub pos: Option<Pos>,
    pub code: &'static str,
    pub message: String,
}

impl Finding {
    pub fn new(
        file: impl Into<String>,
        pos: Option<Pos>,
        code: &'static str,
        message: impl Into<String>,
    ) -> Finding {
        Finding {
            file: file.into(),
            pos,
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for Finding {
    /// `file:line:column: code: message`, or `file: code: message` with no position.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pos {
            Some(p) => write!(f, "{}:{}: {}: {}", self.file, p, self.code, self.message),
            None => write!(f, "{}: {}: {}", self.file, self.code, self.message),
        }
    }
}

/// The manifest and descriptor checks of every `topology/*.cxt` (ARCH 9, JAM-676, decision 22; wiki
/// ARCH-Topology-Format, "Checks"). Only that folder's own files: manifests in its subfolders, such as the demo's
/// invalid ones, are not checked.
fn topologies(root: &Path, repo: &discover::Repo) -> Vec<Finding> {
    let Ok(entries) = std::fs::read_dir(root.join("topology")) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".cxt"))
        .collect();
    files.sort();
    let descriptors: Vec<arch_catalog_model::ServiceDescriptor> =
        repo.descriptors.iter().map(|d| d.desc.clone()).collect();
    let mut out = Vec::new();
    for name in files {
        let file = format!("topology/{name}");
        let errors = match arch_topology::read(&root.join(&file)) {
            Ok(t) => arch_topology::check_descriptors(&t, &descriptors),
            Err(e) => vec![e],
        };
        out.extend(
            errors
                .into_iter()
                .map(|e| Finding::new(&file, Some(e.pos), e.code, e.message)),
        );
    }
    out
}

/// The policy catalog, relative to the repository root (ARCH 13, JAM-680; wiki ARCH-Resilience-Policy-Format).
pub const POLICY_CATALOG: &str = "contracts/policies.cxr";

/// Every `sync` consume names a policy in [`POLICY_CATALOG`] (ARCH 13, JAM-680, decision 5). A missing catalog has
/// no policies; one that does not parse is reported with the format's code and checks nothing else.
fn policies(root: &Path, repo: &discover::Repo) -> Vec<Finding> {
    let mut out = Vec::new();
    let catalog = match std::fs::read(root.join(POLICY_CATALOG)) {
        Ok(bytes) => match arch_policy::parse(&bytes) {
            Ok(c) => Some(c),
            Err(e) => {
                out.push(Finding::new(POLICY_CATALOG, Some(e.pos), e.code, e.message));
                return out;
            }
        },
        Err(_) => None,
    };
    for d in &repo.descriptors {
        let Some(s) = d.desc.service() else { continue };
        for c in &s.consumes {
            let arch_catalog_model::Mode::Sync(call) = &c.mode else {
                continue;
            };
            if catalog
                .as_ref()
                .is_some_and(|k| k.find(&call.policy).is_some())
            {
                continue;
            }
            let why = if catalog.is_some() {
                format!("{POLICY_CATALOG} has no policy of that name")
            } else {
                format!("there is no policy catalog {POLICY_CATALOG}")
            };
            out.push(Finding::new(
                &d.file,
                Some(call.api_pos),
                code::UNKNOWN_POLICY,
                format!(
                    "{} calls {} of {} with the resilience policy {}, but {why}",
                    d.desc.name.name, call.api, c.from.name, call.policy
                ),
            ));
        }
    }
    out
}

/// Reads the repository at `root` and runs every check. Returns the catalog read and the findings, sorted.
pub fn check(root: &Path) -> (discover::Repo, Vec<Finding>) {
    let (repo, mut findings) = discover::load(root);
    findings.extend(checks::run(&repo));
    findings.extend(topologies(root, &repo));
    findings.extend(policies(root, &repo));
    findings.sort();
    findings.dedup();
    (repo, findings)
}
