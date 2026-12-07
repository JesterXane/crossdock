//! The std-only gate (rule 12): CrossDB uses the Rust standard library only, so every dependency is code in this
//! workspace.

use std::path::Path;

use crate::report::{Report, Rule};
use crate::toml::{Table, Value};
use crate::workspace::{Dependency, Member, Workspace, normalize, relative};

const RULE_12: &str = "Rule 12 (build from scratch): CrossDB uses the Rust standard library only, with no crates. \
                       Every dependency must be { path = \"...\" } to a member of the crossdb/ workspace.";

/// Keys that make Cargo fetch code from outside the workspace even when `path` is also set.
const REMOTE_KEYS: [&str; 6] = ["git", "registry", "registry-index", "branch", "tag", "rev"];

pub fn check(ws: &Workspace, report: &mut Report) {
    for member in &ws.members {
        for dep in &member.dependencies {
            check_dependency(ws, member, dep, report);
        }
        for key in ["patch", "replace"] {
            if let Some(e) = member.manifest.get(key) {
                report.add(
                    Rule::StdOnly,
                    member.manifest_file(),
                    Some(e.line),
                    format!("[{key}] is not allowed: it substitutes crates from outside the workspace. {RULE_12}"),
                );
            }
        }
    }
    check_root(ws, report);
    check_lock(ws, report);
    check_cargo_config(ws, report);
}

/// Where a path dependency points, if it is a valid in-workspace path dependency; otherwise the reason it is not.
fn resolve_path(ws: &Workspace, base: &Path, spec: &Table) -> Result<(), String> {
    for key in REMOTE_KEYS {
        if spec.contains_key(key) {
            return Err(format!(
                "it sets '{key}', which fetches code from outside the workspace"
            ));
        }
    }
    let Some(path) = spec.get("path").and_then(|e| e.value.as_str()) else {
        return Err("it has no 'path', so Cargo would fetch it from a registry".to_string());
    };
    let target = normalize(&base.join(path));
    if ws.members.iter().any(|m| m.dir == target) {
        Ok(())
    } else {
        Err(format!(
            "its path '{path}' ({}) is not a member of the workspace",
            relative(&ws.root, &target)
        ))
    }
}

fn check_dependency(ws: &Workspace, member: &Member, dep: &Dependency, report: &mut Report) {
    let problem = match &dep.spec {
        Value::String(version) => Some(format!(
            "it is the registry version \"{version}\", which Cargo would download from crates.io"
        )),
        Value::Table(spec) => {
            if spec.get("workspace").and_then(|e| e.value.as_bool()) == Some(true) {
                let inherited = ws
                    .manifest
                    .get("workspace")
                    .and_then(|e| e.value.as_table())
                    .and_then(|w| w.get("dependencies"))
                    .and_then(|e| e.value.as_table())
                    .and_then(|d| d.get(&dep.key));
                match inherited.map(|e| &e.value) {
                    // The root entry is checked (and reported) by `check_root`; here it only needs to exist.
                    Some(_) => None,
                    None => Some(
                        "it inherits from [workspace.dependencies], which does not define it"
                            .to_string(),
                    ),
                }
            } else {
                resolve_path(ws, &member.dir, spec).err()
            }
        }
        other => Some(format!(
            "it is a {}, not a dependency table",
            other.type_name()
        )),
    };
    if let Some(problem) = problem {
        report.add(
            Rule::StdOnly,
            member.manifest_file(),
            Some(dep.line),
            format!(
                "{} {} is not allowed: {problem}. {RULE_12}",
                dep.table, dep.key
            ),
        );
    }
}

fn check_root(ws: &Workspace, report: &mut Report) {
    let workspace = ws
        .manifest
        .get("workspace")
        .and_then(|e| e.value.as_table());
    if let Some(deps) = workspace
        .and_then(|w| w.get("dependencies"))
        .and_then(|e| e.value.as_table())
    {
        for (key, entry) in deps {
            let problem = match &entry.value {
                Value::Table(spec) => resolve_path(ws, &ws.root, spec).err(),
                Value::String(version) => Some(format!(
                    "it is the registry version \"{version}\", which Cargo would download from crates.io"
                )),
                other => Some(format!(
                    "it is a {}, not a dependency table",
                    other.type_name()
                )),
            };
            if let Some(problem) = problem {
                report.add(
                    Rule::StdOnly,
                    "Cargo.toml",
                    Some(entry.line),
                    format!("[workspace.dependencies] {key} is not allowed: {problem}. {RULE_12}"),
                );
            }
        }
    }
    for key in ["patch", "replace"] {
        if let Some(e) = ws.manifest.get(key) {
            report.add(
                Rule::StdOnly,
                "Cargo.toml",
                Some(e.line),
                format!("[{key}] is not allowed: it substitutes crates from outside the workspace. {RULE_12}"),
            );
        }
    }
}

fn check_lock(ws: &Workspace, report: &mut Report) {
    let Some(lock) = &ws.lock else { return };
    let Some(packages) = lock.get("package") else {
        return;
    };
    let Some(packages) = packages.value.as_array() else {
        report.add(
            Rule::Manifest,
            "Cargo.lock",
            Some(packages.line),
            "[[package]] is not an array of tables",
        );
        return;
    };
    for package in packages {
        let Some(p) = package.as_table() else {
            continue;
        };
        let name = p.get("name").and_then(|e| e.value.as_str()).unwrap_or("?");
        let version = p
            .get("version")
            .and_then(|e| e.value.as_str())
            .unwrap_or("?");
        let line = p.get("name").map(|e| e.line);
        if let Some(source) = p.get("source") {
            let from = source.value.as_str().unwrap_or("?");
            report.add(
                Rule::StdOnly,
                "Cargo.lock",
                Some(source.line),
                format!("lists the package {name} {version} from {from}. {RULE_12}"),
            );
        } else if ws.unreadable_members == 0 && !ws.members.iter().any(|m| m.name == name) {
            report.add(
                Rule::StdOnly,
                "Cargo.lock",
                line,
                format!("lists the package {name} {version}, which is not a member of the workspace. {RULE_12}"),
            );
        }
    }
}

fn check_cargo_config(ws: &Workspace, report: &mut Report) {
    let Some((file, config)) = &ws.cargo_config else {
        return;
    };
    for key in ["source", "patch", "registries", "registry"] {
        if let Some(e) = config.get(key) {
            report.add(
                Rule::StdOnly,
                file.clone(),
                Some(e.line),
                format!("[{key}] is not allowed: it configures where Cargo fetches crates from. {RULE_12}"),
            );
        }
    }
}
