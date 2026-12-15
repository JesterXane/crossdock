//! Finds the descriptors and the projects they describe, and reads each project's references.
//!
//! - C#: every `.csproj` under `src/`. Its references are the static `ProjectReference` items of the project file
//!   and of the `Directory.Build.props` and `Directory.Build.targets` MSBuild imports for it: for each, the nearest
//!   one found walking up from the project's folder, here up to the repository root (MSBuild stops at the first one
//!   it finds; <https://learn.microsoft.com/en-us/visualstudio/msbuild/customize-by-directory>). `arch-msbuild`
//!   reads them and fails closed on anything it does not evaluate. An analyzer reference (`OutputItemType="Analyzer"`
//!   with `ReferenceOutputAssembly="false"`) must point to a project that exists, but is a build tool, not a
//!   dependency (ARCH 8, decision 37).
//! - Rust: every package of the Cargo workspaces `arch/`, `msg/`, `orm/` and `crossdb/` whose layer the workspace lists in
//!   `[workspace.metadata.arch] deployable-layers`. Its references are its `path` dependencies. Manifests are read
//!   with `crossdb-policy`'s TOML reader and workspace loader.
//!
//! Descriptors are the `service.cxd` files under `src/` and under those workspaces. Folders named `bin`, `obj`,
//! `target` or starting with `.` are skipped.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use arch_catalog_model::ServiceDescriptor;
use crossdb_policy::toml::{self, Value};
use crossdb_policy::workspace::{self as cargo_ws, normalize};

use crate::{Finding, Pos, code};

/// The Cargo workspaces that may hold deployable Rust packages, relative to the repository root.
/// `crossdb` was added in JAM-727 (ARCH 59, decision 36); its packages name their layer in `[package.metadata.crossdb]`.
pub const RUST_WORKSPACES: [&str; 4] = ["arch", "msg", "orm", "crossdb"];

/// The keys `[workspace.metadata.arch]` may hold.
pub const ARCH_KEYS: [&str; 1] = ["deployable-layers"];

/// A project's language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lang {
    CSharp,
    Rust,
}

/// A project that needs a descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Its folder, relative to the repository root, with `/`.
    pub dir: String,
    /// Its project file (`.csproj` or `Cargo.toml`), relative to the repository root.
    pub file: String,
    pub lang: Lang,
    /// Its references to other projects.
    pub refs: Vec<ProjectRef>,
}

/// One reference from a project to another project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRef {
    /// The referenced project's folder, relative to the repository root.
    pub target_dir: String,
    /// The file that declares the reference (the project file, or a `Directory.Build` file it imports).
    pub file: String,
    pub pos: Option<Pos>,
}

/// A descriptor that parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    /// The `service.cxd` file, relative to the repository root.
    pub file: String,
    /// Its folder.
    pub dir: String,
    pub desc: ServiceDescriptor,
}

/// What was read from the repository.
#[derive(Debug, Default)]
pub struct Repo {
    pub projects: Vec<Project>,
    pub descriptors: Vec<Described>,
    /// Folders of Rust packages in layers that are not deployable, with the package name and layer, so a descriptor
    /// next to one can be explained.
    pub not_deployable: BTreeMap<String, (String, String)>,
    /// The problem catalogs (`problems.cxp`, ARCH 5) that parsed, in file order.
    pub catalogs: Vec<CatalogFile>,
}

/// A problem catalog that parsed (wiki ARCH-Problem-Catalog-Format).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogFile {
    /// The `problems.cxp` file, relative to the repository root.
    pub file: String,
    /// Its folder.
    pub dir: String,
    /// Whether a `Cargo.toml` is next to it.
    pub beside_cargo: bool,
    pub catalog: arch_problems::Catalog,
}

/// Reads the repository at `root`. Problems reading it are findings; what could be read is returned.
pub fn load(root: &Path) -> (Repo, Vec<Finding>) {
    let root = normalize(&if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(root))
            .unwrap_or_else(|_| root.to_path_buf())
    });
    let mut repo = Repo::default();
    let mut findings = Vec::new();
    let mut cxd = Vec::new();

    let mut src_files = Vec::new();
    walk(&root.join("src"), &mut src_files);
    // Every file under src/, so existence checks there need no system call per lookup.
    let known = Known {
        root: root.clone(),
        src: root.join("src"),
        files: src_files.iter().cloned().collect(),
    };
    for f in &src_files {
        if f.extension().is_some_and(|e| e == "csproj") {
            repo.projects.push(csharp(&known, f, &mut findings));
        } else if is_descriptor(f) {
            cxd.push(f.clone());
        }
    }

    for ws in RUST_WORKSPACES {
        let dir = root.join(ws);
        if !dir.join("Cargo.toml").is_file() {
            continue;
        }
        let mut files = Vec::new();
        walk(&dir, &mut files);
        for f in files.iter().filter(|f| is_catalog(f)) {
            catalog(&root, f, &mut repo, &mut findings);
        }
        let found: Vec<PathBuf> = files.into_iter().filter(|f| is_descriptor(f)).collect();
        rust(&root, &dir, !found.is_empty(), &mut repo, &mut findings);
        cxd.extend(found);
    }

    for f in cxd {
        let file = rel(&root, &f);
        let dir = rel(&root, f.parent().unwrap_or(&root));
        match fs::read(&f) {
            Err(e) => findings.push(Finding::new(
                &file,
                None,
                code::PROJECT_FILE,
                format!("cannot be read: {e}"),
            )),
            Ok(bytes) => match arch_descriptor::parse(&bytes) {
                Ok(desc) => repo.descriptors.push(Described { file, dir, desc }),
                Err(e) => findings.push(Finding::new(&file, Some(e.pos), e.code, e.message)),
            },
        }
    }
    repo.projects.sort_by(|a, b| a.file.cmp(&b.file));
    repo.descriptors.sort_by(|a, b| a.file.cmp(&b.file));
    contract_crates(&mut repo);
    (repo, findings)
}

/// A Rust path dependency on a generated contract crate, `arch/contracts/<package>` (ARCH 7a), refers to that
/// package's descriptor, which sits next to its C# project: `<package>-contracts`, or `kernel` for the Kernel (ARCH
/// 5, JAM-672). A wire crate, `arch/contracts/<package>-wire` (ARCH 7), refers to the wire package's descriptor,
/// `<package>-wire`. So a Rust service declares its contracts under `libraries` as a C# one does.
fn contract_crates(repo: &mut Repo) {
    let dirs: BTreeMap<String, String> = repo
        .descriptors
        .iter()
        .filter(|d| {
            matches!(
                d.desc.kind(),
                arch_catalog_model::Kind::Contracts
                    | arch_catalog_model::Kind::Wire
                    | arch_catalog_model::Kind::Kernel
                    | arch_catalog_model::Kind::KernelWire
            )
        })
        .map(|d| (d.desc.name.name.clone(), d.dir.clone()))
        .collect();
    for p in &mut repo.projects {
        for r in &mut p.refs {
            let Some(package) = r.target_dir.strip_prefix("arch/contracts/") else {
                continue;
            };
            if package.contains('/') {
                continue;
            }
            // A wire crate, `arch/contracts/<package>-wire` (ARCH 7), is the wire package `<package>-wire`.
            let name = if package == "kernel" || package.ends_with("-wire") {
                package.to_string()
            } else {
                format!("{package}-contracts")
            };
            if let Some(dir) = dirs.get(&name) {
                r.target_dir = dir.clone();
            }
        }
    }
}

fn is_catalog(f: &Path) -> bool {
    f.file_name().is_some_and(|n| n == arch_problems::FILE_NAME)
}

/// Reads one problem catalog.
fn catalog(root: &Path, f: &Path, repo: &mut Repo, findings: &mut Vec<Finding>) {
    let file = rel(root, f);
    let parent = f.parent().unwrap_or(root);
    let dir = rel(root, parent);
    match fs::read(f) {
        Err(e) => findings.push(Finding::new(
            &file,
            None,
            code::PROJECT_FILE,
            format!("cannot be read: {e}"),
        )),
        Ok(bytes) => match arch_problems::parse(&bytes) {
            Ok(catalog) => repo.catalogs.push(CatalogFile {
                file,
                dir,
                beside_cargo: parent.join("Cargo.toml").is_file(),
                catalog,
            }),
            Err(e) => findings.push(Finding::new(&file, Some(e.pos), e.code, e.message)),
        },
    }
}

fn is_descriptor(f: &Path) -> bool {
    f.file_name()
        .is_some_and(|n| n == arch_descriptor::FILE_NAME)
}

/// Every file below `dir`, depth first, in name order; skips `bin`, `obj`, `target` and folders starting with `.`.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            if !(name.starts_with('.') || name == "bin" || name == "obj" || name == "target") {
                walk(&path, out);
            }
        } else if kind.is_file() {
            out.push(path);
        }
    }
}

/// `path` relative to `root`, with `/`.
pub fn rel(root: &Path, path: &Path) -> String {
    cargo_ws::relative(root, &normalize(path))
}

/// The files found by the walk of `src/`: a lookup under `src/` is answered from the set; anything else asks the
/// file system.
struct Known {
    root: PathBuf,
    src: PathBuf,
    files: BTreeSet<PathBuf>,
}

impl Known {
    fn is_file(&self, p: &Path) -> bool {
        if p.starts_with(&self.src) {
            self.files.contains(p)
        } else {
            p.is_file()
        }
    }
}

/// A C# project and its references.
fn csharp(known: &Known, file: &Path, findings: &mut Vec<Finding>) -> Project {
    let root = known.root.as_path();
    let dir = file.parent().unwrap_or(root).to_path_buf();
    let mut project = Project {
        dir: rel(root, &dir),
        file: rel(root, file),
        lang: Lang::CSharp,
        refs: Vec::new(),
    };
    let mut sources = vec![file.to_path_buf()];
    for name in ["Directory.Build.props", "Directory.Build.targets"] {
        if let Some(found) = nearest(known, &dir, name) {
            sources.push(found);
        }
    }
    for src in sources {
        let src_rel = rel(root, &src);
        let bytes = match fs::read(&src) {
            Ok(b) => b,
            Err(e) => {
                findings.push(Finding::new(
                    &src_rel,
                    None,
                    code::PROJECT_FILE,
                    format!("cannot be read: {e}"),
                ));
                continue;
            }
        };
        match arch_msbuild::references(&bytes) {
            Err(e) => findings.push(Finding::new(
                &src_rel,
                Some(e.pos),
                code::PROJECT_FILE,
                format!("{}: {}", e.code, e.message),
            )),
            Ok(refs) => {
                for r in refs {
                    // Relative to the project's folder, even in an imported file
                    // (https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-items), unless it starts with
                    // $(MSBuildThisFileDirectory), the declaring file's folder (ARCH 8, decision 37).
                    let base = if r.this_file_dir {
                        src.parent().unwrap_or(root).to_path_buf()
                    } else {
                        dir.clone()
                    };
                    let target = normalize(&base.join(r.path()));
                    if !known.is_file(&target) {
                        findings.push(Finding::new(
                            &src_rel,
                            Some(r.pos),
                            code::PROJECT_FILE,
                            format!(
                                "{} references {}, which does not exist",
                                project.file, r.include
                            ),
                        ));
                        continue;
                    }
                    // A compiler analyzer (OutputItemType="Analyzer", ReferenceOutputAssembly="false") is a build
                    // tool, not a dependency: no descriptor lists it (ARCH 8, decision 37).
                    if r.analyzer {
                        continue;
                    }
                    project.refs.push(ProjectRef {
                        target_dir: rel(root, target.parent().unwrap_or(root)),
                        file: src_rel.clone(),
                        pos: Some(r.pos),
                    });
                }
            }
        }
    }
    project
}

/// The nearest `name` in `dir` or a folder above it, up to and including `root`.
fn nearest(known: &Known, dir: &Path, name: &str) -> Option<PathBuf> {
    let root = known.root.as_path();
    let mut d = Some(dir);
    while let Some(here) = d {
        let candidate = here.join(name);
        if known.is_file(&candidate) {
            return Some(candidate);
        }
        if here == root {
            return None;
        }
        d = here.parent().filter(|p| p.starts_with(root));
    }
    None
}

/// The deployable packages of one Cargo workspace. Its members are loaded only when it lists a deployable layer or
/// holds a descriptor (`has_descriptors`), and never its `path-workspaces` siblings, which hold no deployable package
/// of this workspace.
fn rust(
    root: &Path,
    ws_dir: &Path,
    has_descriptors: bool,
    repo: &mut Repo,
    findings: &mut Vec<Finding>,
) {
    let ws_rel = rel(root, ws_dir);
    let manifest_file = format!("{ws_rel}/Cargo.toml");
    let manifest = match fs::read_to_string(ws_dir.join("Cargo.toml")).map(|t| toml::parse(&t)) {
        Ok(Ok(m)) => m,
        Ok(Err(e)) => {
            let pos = Some(Pos::new(u32::try_from(e.line).unwrap_or(u32::MAX), 1));
            findings.push(Finding::new(
                &manifest_file,
                pos,
                code::PROJECT_FILE,
                format!("cannot be parsed: {}", e.message),
            ));
            return;
        }
        Err(e) => {
            findings.push(Finding::new(
                &manifest_file,
                None,
                code::PROJECT_FILE,
                format!("cannot be read: {e}"),
            ));
            return;
        }
    };
    // Nothing to read when the table is absent or is exactly `deployable-layers = []`; anything else is loaded and
    // checked, so a bad setting still fails closed.
    let nothing_deployable = match toml::lookup(&manifest, &["workspace", "metadata", "arch"]) {
        None => true,
        Some(e) => e.value.as_table().is_some_and(|t| {
            t.len() == 1
                && t.get("deployable-layers")
                    .and_then(|d| d.value.as_array())
                    .is_some_and(<[Value]>::is_empty)
        }),
    };
    if nothing_deployable && !has_descriptors {
        return;
    }
    let mut report = crossdb_policy::report::Report::default();
    let loaded = cargo_ws::load_alone(ws_dir, &mut report);
    for f in &report.findings {
        let file = rel(root, &ws_dir.join(&f.file));
        let pos = f
            .line
            .map(|l| Pos::new(u32::try_from(l).unwrap_or(u32::MAX), 1));
        findings.push(Finding::new(
            file,
            pos,
            code::PROJECT_FILE,
            f.message.clone(),
        ));
    }
    let Some(ws) = loaded else { return };
    let deployable = deployable_layers(&ws, &manifest_file, findings);

    for m in &ws.members {
        let dir = rel(root, &m.dir);
        let layer = m.layer.as_ref().map(|(l, _)| l.clone()).unwrap_or_default();
        if !deployable.contains(&layer) {
            repo.not_deployable.insert(dir, (m.name.clone(), layer));
            continue;
        }
        let file = format!("{dir}/Cargo.toml");
        let mut project = Project {
            dir,
            file: file.clone(),
            lang: Lang::Rust,
            refs: Vec::new(),
        };
        for d in &m.dependencies {
            let pos = Some(Pos::new(u32::try_from(d.line).unwrap_or(u32::MAX), 1));
            let target = match path_of(&d.spec) {
                Some(p) => Some(normalize(&m.dir.join(p))),
                None if uses_workspace(&d.spec) => {
                    toml::lookup(&ws.manifest, &["workspace", "dependencies", &d.key])
                        .and_then(|e| path_of(&e.value))
                        .map(|p| normalize(&ws.root.join(p)))
                }
                None => None,
            };
            if let Some(t) = target {
                project.refs.push(ProjectRef {
                    target_dir: rel(root, &t),
                    file: file.clone(),
                    pos,
                });
            }
        }
        repo.projects.push(project);
    }
}

fn path_of(spec: &Value) -> Option<&str> {
    spec.as_table()?.get("path")?.value.as_str()
}

fn uses_workspace(spec: &Value) -> bool {
    spec.as_table()
        .and_then(|t| t.get("workspace"))
        .and_then(|e| e.value.as_bool())
        == Some(true)
}

/// `[workspace.metadata.arch] deployable-layers`. Fails closed: an unknown key, a value that is not an array of
/// layer names, or a name that is not one of the workspace's own layers is a finding.
fn deployable_layers(
    ws: &cargo_ws::Workspace,
    file: &str,
    findings: &mut Vec<Finding>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(entry) = toml::lookup(&ws.manifest, &["workspace", "metadata", "arch"]) else {
        return out;
    };
    let line = |l: usize| Some(Pos::new(u32::try_from(l).unwrap_or(u32::MAX), 1));
    let Some(table) = entry.value.as_table() else {
        findings.push(Finding::new(
            file,
            line(entry.line),
            code::PROJECT_FILE,
            "[workspace.metadata.arch] must be a table",
        ));
        return out;
    };
    for (key, e) in table {
        if !ARCH_KEYS.contains(&key.as_str()) {
            findings.push(Finding::new(
                file,
                line(e.line),
                code::PROJECT_FILE,
                format!(
                    "[workspace.metadata.arch] {key} is not a setting. Use one of: {}.",
                    ARCH_KEYS.join(", ")
                ),
            ));
        }
    }
    let Some(e) = table.get("deployable-layers") else {
        return out;
    };
    let names: Option<Vec<&str>> = e
        .value
        .as_array()
        .and_then(|a| a.iter().map(Value::as_str).collect());
    let Some(names) = names else {
        findings.push(Finding::new(
            file,
            line(e.line),
            code::PROJECT_FILE,
            "[workspace.metadata.arch] deployable-layers must be an array of layer names",
        ));
        return out;
    };
    // A workspace without its own layer list (crossdb/) has CrossDB's engine layers.
    let own: Vec<String> = ws.policy.layers.clone().unwrap_or_else(|| {
        crossdb_policy::layering::ENGINE_LAYERS
            .iter()
            .map(|l| (*l).to_string())
            .collect()
    });
    for n in names {
        if own.iter().any(|l| l == n) {
            out.insert(n.to_string());
        } else {
            findings.push(Finding::new(
                file,
                line(e.line),
                code::PROJECT_FILE,
                format!(
                    "[workspace.metadata.arch] deployable-layers: \"{n}\" is not one of the workspace's own layers ({})",
                    own.join(", ")
                ),
            ));
        }
    }
    out
}
