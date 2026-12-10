//! Loads the workspace: the root manifest, every member's manifest and its dependencies, and `Cargo.lock`.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::report::{Report, Rule};
use crate::toml::{self, Entry, Table, Value};

/// The dependency tables Cargo reads, including the legacy underscore spellings
/// (<https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html>).
pub const DEPENDENCY_TABLES: [&str; 5] = [
    "dependencies",
    "dev-dependencies",
    "dev_dependencies",
    "build-dependencies",
    "build_dependencies",
];

/// The workspace's own policy settings, from `[workspace.metadata.policy]` in the root `Cargo.toml` (ARCH 1,
/// JAM-668). A workspace without the table (such as `crossdb/`) gets the defaults: CrossDB's engine layers, read
/// from `[package.metadata.crossdb] layer`, and no sibling workspaces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    /// `layers`: the workspace's own layers, lowest first. `None` means CrossDB's engine layers. An empty list means
    /// the workspace has only the built-in `test`, `tool` and `demo` layers (ORM 1, JAM-958: `orm/` starts so, and each
    /// later ticket adds the layer of the crate it creates).
    pub layers: Option<Vec<String>>,
    /// `path-workspaces`: the sibling workspace roots, lexically normalized, whose members a path dependency may
    /// point into. The std-only gate checks each of them too.
    pub path_workspaces: Vec<PathBuf>,
    /// `fuzz-targets`: the folder of the workspace's fuzz targets, relative to the root (read by the fuzz gate).
    pub fuzz_targets: Option<String>,
}

impl Policy {
    /// The `[package.metadata.<key>]` table each member declares its layer in.
    pub fn layer_key(&self) -> &'static str {
        if self.layers.is_some() {
            "policy"
        } else {
            "crossdb"
        }
    }
}

/// The keys `[workspace.metadata.policy]` may hold. Any other key fails closed.
pub const POLICY_KEYS: [&str; 3] = ["layers", "path-workspaces", "fuzz-targets"];

/// The layers every workspace has, whatever its own list.
pub const BUILT_IN_LAYERS: [&str; 3] = ["test", "tool", "demo"];

/// The loaded workspace.
pub struct Workspace {
    /// The folder holding the workspace `Cargo.toml`.
    pub root: PathBuf,
    /// The root manifest.
    pub manifest: Table,
    /// `[workspace.metadata.policy]`.
    pub policy: Policy,
    /// Every workspace reachable through `path-workspaces`, transitively, each loaded once. Empty in the
    /// sibling workspaces themselves: the workspace the gates were run on holds the whole set.
    pub siblings: Vec<Workspace>,
    pub members: Vec<Member>,
    /// `Cargo.lock`, if present and readable.
    pub lock: Option<Table>,
    /// `.cargo/config.toml` (or the legacy `.cargo/config`), if present.
    pub cargo_config: Option<(String, Table)>,
    /// Members whose manifest could not be read or parsed (already reported); later checks skip what they would
    /// cascade into.
    pub unreadable_members: usize,
}

/// One workspace member.
pub struct Member {
    pub name: String,
    /// The member's folder, lexically normalized.
    pub dir: PathBuf,
    /// The member's folder relative to the workspace root, with `/`.
    pub rel_dir: String,
    pub manifest: Table,
    /// `[package.metadata.<key>] layer`, with its line, where the key is [`Policy::layer_key`].
    pub layer: Option<(String, usize)>,
    pub dependencies: Vec<Dependency>,
}

impl Member {
    pub fn manifest_file(&self) -> String {
        format!("{}/Cargo.toml", self.rel_dir)
    }
}

/// One declared dependency.
pub struct Dependency {
    /// The key in the dependency table (the crate name, or its rename).
    pub key: String,
    /// Where it is declared, such as `[dependencies]` or `[target.'cfg(windows)'.dev-dependencies]`.
    pub table: String,
    pub line: usize,
    pub spec: Value,
}

/// Lexically normalizes a path: removes `.` and resolves `..` against earlier components, without touching the
/// file system (so it also works for paths that do not exist).
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A path relative to `root`, with `/` separators, for messages.
pub fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn read_toml(path: &Path, rel: &str, report: &mut Report) -> Option<Table> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            report.add(Rule::Manifest, rel, None, format!("cannot be read: {e}"));
            return None;
        }
    };
    match toml::parse(&text) {
        Ok(t) => Some(t),
        Err(e) => {
            report.add(
                Rule::Manifest,
                rel,
                Some(e.line),
                format!("cannot be parsed: {}. crossdb-policy fails closed on TOML it does not understand.", e.message),
            );
            None
        }
    }
}

/// Loads the workspace and, transitively, the sibling workspaces its `path-workspaces` lists. Problems become
/// `Manifest` findings (a sibling's with paths relative to this workspace's root, such as `../crossdb/Cargo.toml`);
/// returns `None` only if the root manifest is unusable.
pub fn load(root: &Path, report: &mut Report) -> Option<Workspace> {
    let root = normalize(&if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(root)
    });
    let mut ws = load_one(&root, report)?;
    let mut seen: Vec<PathBuf> = vec![root.clone()];
    let mut queue: Vec<PathBuf> = ws.policy.path_workspaces.clone();
    let mut siblings = Vec::new();
    while let Some(dir) = queue.pop() {
        if seen.contains(&dir) {
            continue;
        }
        seen.push(dir.clone());
        let mut sub = Report::default();
        let sibling = load_one(&dir, &mut sub);
        let prefix = relative_from(&root, &dir);
        for f in sub.findings {
            report.add(f.rule, format!("{prefix}/{}", f.file), f.line, f.message);
        }
        if let Some(sibling) = sibling {
            queue.extend(sibling.policy.path_workspaces.iter().cloned());
            siblings.push(sibling);
        }
    }
    siblings.sort_by(|a, b| a.root.cmp(&b.root));
    ws.siblings = siblings;
    Some(ws)
}

/// Loads one workspace without its `path-workspaces` siblings (`siblings` stays empty), for tools that read only
/// this workspace's members, such as `arch-fitness` (ARCH 1, JAM-668).
pub fn load_alone(root: &Path, report: &mut Report) -> Option<Workspace> {
    let root = normalize(&if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(root)
    });
    load_one(&root, report)
}

/// The path from `from` to `to`, with `/` and `..`, for messages about sibling workspaces.
pub fn relative_from(from: &Path, to: &Path) -> String {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); f.len() - common];
    parts.extend(
        t[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// Reads `[workspace.metadata.policy]`. Anything it does not understand fails closed as a `Manifest` finding.
fn read_policy(root: &Path, workspace: &Table, report: &mut Report) -> Policy {
    let mut policy = Policy::default();
    let Some(entry) = toml::lookup(workspace, &["metadata", "policy"]) else {
        return policy;
    };
    let Some(table) = entry.value.as_table() else {
        report.add(
            Rule::Manifest,
            "Cargo.toml",
            Some(entry.line),
            "[workspace.metadata.policy] must be a table",
        );
        return policy;
    };
    for (key, e) in table {
        if !POLICY_KEYS.contains(&key.as_str()) {
            report.add(
                Rule::Manifest,
                "Cargo.toml",
                Some(e.line),
                format!(
                    "[workspace.metadata.policy] {key} is not a policy setting. Use one of: {}.",
                    POLICY_KEYS.join(", ")
                ),
            );
        }
    }
    if let Some(e) = table.get("layers") {
        match string_array(&e.value) {
            Some(names) => {
                let mut ok = true;
                for (i, n) in names.iter().enumerate() {
                    let bad = if BUILT_IN_LAYERS.contains(&n.as_str()) {
                        Some("is built in; list only the workspace's own layers")
                    } else if names[..i].contains(n) {
                        Some("is listed twice")
                    } else if n.is_empty()
                        || !n
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    {
                        Some("must be lowercase letters, digits and '-'")
                    } else {
                        None
                    };
                    if let Some(why) = bad {
                        ok = false;
                        report.add(
                            Rule::Manifest,
                            "Cargo.toml",
                            Some(e.line),
                            format!("[workspace.metadata.policy] layers: \"{n}\" {why}"),
                        );
                    }
                }
                if ok {
                    policy.layers = Some(names);
                }
            }
            _ => report.add(
                Rule::Manifest,
                "Cargo.toml",
                Some(e.line),
                "[workspace.metadata.policy] layers must be an array of strings, lowest layer first",
            ),
        }
    }
    if let Some(e) = table.get("path-workspaces") {
        match string_array(&e.value) {
            Some(paths) => {
                for p in paths {
                    let dir = normalize(&root.join(&p));
                    let is_workspace = fs::read_to_string(dir.join("Cargo.toml"))
                        .ok()
                        .and_then(|t| toml::parse(&t).ok())
                        .is_some_and(|t| t.contains_key("workspace"));
                    if p.contains('\\')
                        || Path::new(&p).is_absolute()
                        || dir == root
                        || !is_workspace
                    {
                        report.add(
                            Rule::Manifest,
                            "Cargo.toml",
                            Some(e.line),
                            format!(
                                "[workspace.metadata.policy] path-workspaces: \"{p}\" must be a relative path, with '/', to another folder whose Cargo.toml has a [workspace] table"
                            ),
                        );
                    } else if !policy.path_workspaces.contains(&dir) {
                        policy.path_workspaces.push(dir);
                    }
                }
            }
            None => report.add(
                Rule::Manifest,
                "Cargo.toml",
                Some(e.line),
                "[workspace.metadata.policy] path-workspaces must be an array of strings",
            ),
        }
    }
    if let Some(e) = table.get("fuzz-targets") {
        // A relative path with '/', made of plain names only (no `.` or `..`), naming a folder that exists (DB 6,
        // JAM-733). Anything else is reported, and the fuzz gate uses its default folder.
        let mut bad = |msg: String| {
            report.add(
                Rule::Manifest,
                "Cargo.toml",
                Some(e.line),
                format!("[workspace.metadata.policy] fuzz-targets {msg}"),
            )
        };
        match e.value.as_str() {
            None => bad(format!("must be a string, not a {}", e.value.type_name())),
            Some(s)
                if s.is_empty()
                    || s.contains('\\')
                    || Path::new(s).is_absolute()
                    || Path::new(s)
                        .components()
                        .any(|c| !matches!(c, std::path::Component::Normal(_))) =>
            {
                bad(format!(
                    "must be a relative path inside the workspace, with '/' and no `.` or `..`, not {s:?}"
                ))
            }
            Some(s) if !root.join(s).is_dir() => bad(format!("names {s:?}, which is not a folder")),
            Some(s) => policy.fuzz_targets = Some(s.trim_end_matches('/').to_string()),
        }
    }
    policy
}

fn string_array(v: &Value) -> Option<Vec<String>> {
    v.as_array()?
        .iter()
        .map(|i| i.as_str().map(str::to_string))
        .collect()
}

/// Loads one workspace, without its siblings.
fn load_one(root: &Path, report: &mut Report) -> Option<Workspace> {
    let root = root.to_path_buf();
    let manifest = read_toml(&root.join("Cargo.toml"), "Cargo.toml", report)?;
    let Some(workspace) = manifest.get("workspace").and_then(|e| e.value.as_table()) else {
        report.add(
            Rule::Manifest,
            "Cargo.toml",
            None,
            "has no [workspace] table; it must be the workspace root",
        );
        return None;
    };
    if let Some(pkg) = manifest.get("package") {
        report.add(
            Rule::Manifest,
            "Cargo.toml",
            Some(pkg.line),
            "the workspace root must be a virtual manifest (no [package]); put code in a member crate",
        );
    }
    for key in ["exclude", "default-members"] {
        if let Some(e) = workspace.get(key) {
            report.add(
                Rule::Manifest,
                "Cargo.toml",
                Some(e.line),
                format!("workspace.{key} is not supported by crossdb-policy; every crate must be a member"),
            );
        }
    }

    let mut member_dirs: Vec<PathBuf> = Vec::new();
    match workspace.get("members") {
        Some(Entry {
            value: Value::Array(items),
            line,
        }) => {
            for item in items {
                let Some(pattern) = item.as_str() else {
                    report.add(
                        Rule::Manifest,
                        "Cargo.toml",
                        Some(*line),
                        "workspace.members must list strings",
                    );
                    continue;
                };
                expand_member_pattern(&root, pattern, *line, &mut member_dirs, report);
            }
        }
        _ => report.add(
            Rule::Manifest,
            "Cargo.toml",
            None,
            "workspace.members must be an array",
        ),
    }
    let policy = read_policy(&root, workspace, report);
    let layer_key = policy.layer_key();
    member_dirs.sort();
    member_dirs.dedup();

    let mut members = Vec::new();
    for dir in member_dirs.iter().cloned() {
        let rel_dir = relative(&root, &dir);
        let rel_manifest = format!("{rel_dir}/Cargo.toml");
        let Some(manifest) = read_toml(&dir.join("Cargo.toml"), &rel_manifest, report) else {
            continue;
        };
        let Some(name) =
            toml::lookup(&manifest, &["package", "name"]).and_then(|e| e.value.as_str())
        else {
            report.add(Rule::Manifest, rel_manifest, None, "has no [package] name");
            continue;
        };
        let name = name.to_string();
        let layer = match toml::lookup(&manifest, &["package", "metadata", layer_key, "layer"]) {
            Some(Entry {
                value: Value::String(s),
                line,
            }) => Some((s.clone(), *line)),
            Some(e) => {
                report.add(
                    Rule::Manifest,
                    &rel_manifest,
                    Some(e.line),
                    format!(
                        "[package.metadata.{layer_key}] layer must be a string, not a {}",
                        e.value.type_name()
                    ),
                );
                None
            }
            None => None,
        };
        let dependencies = collect_dependencies(&manifest);
        members.push(Member {
            name,
            dir,
            rel_dir,
            manifest,
            layer,
            dependencies,
        });
    }

    let unreadable_members = member_dirs.len() - members.len();
    find_stray_manifests(&root, &root, &member_dirs, report);

    let lock = if root.join("Cargo.lock").exists() {
        read_toml(&root.join("Cargo.lock"), "Cargo.lock", report)
    } else {
        report.add(
            Rule::Manifest,
            "Cargo.lock",
            None,
            "is missing. Commit Cargo.lock: CI builds with --locked, and the std-only gate reads it.",
        );
        None
    };

    let mut cargo_config = None;
    for name in [".cargo/config.toml", ".cargo/config"] {
        let path = root.join(name);
        if path.is_file() {
            if let Some(t) = read_toml(&path, name, report) {
                cargo_config = Some((name.to_string(), t));
            }
            break;
        }
    }

    Some(Workspace {
        root,
        manifest,
        policy,
        siblings: Vec::new(),
        members,
        lock,
        cargo_config,
        unreadable_members,
    })
}

/// Expands one `workspace.members` entry. Supported: a plain folder, or `folder/*` (every subfolder with a
/// `Cargo.toml`). Other glob forms fail closed.
fn expand_member_pattern(
    root: &Path,
    pattern: &str,
    line: usize,
    out: &mut Vec<PathBuf>,
    report: &mut Report,
) {
    if let Some(parent) = pattern.strip_suffix("/*") {
        if parent.contains(['*', '?', '[']) {
            report.add(
                Rule::Manifest,
                "Cargo.toml",
                Some(line),
                format!("member pattern '{pattern}' is not supported; use 'folder' or 'folder/*'"),
            );
            return;
        }
        let dir = normalize(&root.join(parent));
        let Ok(entries) = fs::read_dir(&dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.join("Cargo.toml").is_file() {
                out.push(normalize(&path));
            }
        }
    } else if pattern.contains(['*', '?', '[']) {
        report.add(
            Rule::Manifest,
            "Cargo.toml",
            Some(line),
            format!("member pattern '{pattern}' is not supported; use 'folder' or 'folder/*'"),
        );
    } else {
        let dir = normalize(&root.join(pattern));
        if dir.join("Cargo.toml").is_file() {
            out.push(dir);
        } else {
            report.add(
                Rule::Manifest,
                "Cargo.toml",
                Some(line),
                format!("member '{pattern}' has no Cargo.toml"),
            );
        }
    }
}

/// Every `Cargo.toml` under the workspace (outside `target/` and hidden folders) must be the root or a member, so
/// no crate escapes the gates.
fn find_stray_manifests(root: &Path, dir: &Path, members: &[PathBuf], report: &mut Report) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path.is_dir() {
            if name == "target" || name.starts_with('.') {
                continue;
            }
            find_stray_manifests(root, &path, members, report);
        } else if name == "Cargo.toml"
            && dir != root
            && !members.iter().any(|m| *m == normalize(dir))
        {
            report.add(
                Rule::Manifest,
                relative(root, &path),
                None,
                "is not a workspace member. Every crate under the workspace folder must be a member, so the gates check it.",
            );
        }
    }
}

/// Collects the dependencies from every dependency table, including `[target.<cfg>.*]`.
fn collect_dependencies(manifest: &Table) -> Vec<Dependency> {
    let mut out = Vec::new();
    for table_name in DEPENDENCY_TABLES {
        if let Some(t) = manifest.get(table_name).and_then(|e| e.value.as_table()) {
            push_dependencies(&format!("[{table_name}]"), t, &mut out);
        }
    }
    if let Some(targets) = manifest.get("target").and_then(|e| e.value.as_table()) {
        for (cfg, entry) in targets {
            let Some(target) = entry.value.as_table() else {
                continue;
            };
            for table_name in DEPENDENCY_TABLES {
                if let Some(t) = target.get(table_name).and_then(|e| e.value.as_table()) {
                    push_dependencies(&format!("[target.'{cfg}'.{table_name}]"), t, &mut out);
                }
            }
        }
    }
    out
}

fn push_dependencies(table: &str, deps: &Table, out: &mut Vec<Dependency>) {
    for (key, entry) in deps {
        out.push(Dependency {
            key: key.clone(),
            table: table.to_string(),
            line: entry.line,
            spec: entry.value.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_paths_lexically() {
        assert_eq!(normalize(Path::new("a/b/../c/./d")), PathBuf::from("a/c/d"));
        assert_eq!(normalize(Path::new("../x")), PathBuf::from("../x"));
        assert_eq!(
            relative(Path::new("/w"), Path::new("/w/crates/a")),
            "crates/a"
        );
    }
}
