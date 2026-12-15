//! `arch-chatty`: the Rust chatty-interface check (ARCH 8, JAM-675, decisions 9, 15, 35 and 36; wiki
//! ARCH-Contract-IDL-Format, "Chatty-interface checks at build time"). Written with the standard library only
//! (rule 12).
//!
//! It finds calls to a generated client method inside a loop, in the crates of the `arch/` workspace that depend on
//! a generated wire crate. With no type information, it matches by name and await:
//!
//! 1. the methods are the `pub async fn` of every `<Service>Client`, `<Service>Local` and `<Service>Caller` in the
//!    crates under `arch/contracts/` whose package name ends in `-wire`, without the `@batch` ones
//!    ([`scan::generated_methods`]);
//! 2. a call to one of them inside a `for`, `while` or `loop` body (and a `while` condition) or an iterator closure
//!    is a finding when it is awaited, collected (`push`, `push_back`, `insert`, `extend`) or the closure's final
//!    expression ([`scan::chatty_calls`]);
//! 3. `// arch-chatty: allow <reason>` above a call, in the same statement, allows it; without a reason, the comment
//!    is itself a finding.
#![forbid(unsafe_code)]

pub mod cli;
pub mod lex;
pub mod scan;

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crossdb_policy::report::Report;
use crossdb_policy::toml::{self, Value};
use crossdb_policy::workspace::{self as cargo_ws, normalize};

/// One finding: a file relative to the repository root, its line and the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub file: String,
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(l) => write!(f, "[chatty] {}:{l}: {}", self.file, self.message),
            None => write!(f, "[chatty] {}: {}", self.file, self.message),
        }
    }
}

/// What a clean run covered.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Summary {
    /// The wire crates read, by package name.
    pub wire_crates: Vec<String>,
    /// The generated methods checked (not `@batch`).
    pub methods: BTreeSet<String>,
    /// The `@batch` methods, exempt.
    pub batch: BTreeSet<String>,
    /// The crates checked, by package name.
    pub crates: Vec<String>,
    /// The Rust files checked.
    pub files: usize,
}

/// Checks the `arch/` workspace under the repository `root`. `Err` is an unusable workspace or an unreadable file.
pub fn check(root: &Path) -> Result<(Summary, Vec<Finding>), String> {
    let root = normalize(&if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(root)
    });
    let ws_dir = root.join("arch");
    let mut report = Report::default();
    let ws = cargo_ws::load_alone(&ws_dir, &mut report);
    if let Some(f) = report.findings.first() {
        return Err(format!("arch/{}: {}", f.file, f.message));
    }
    let ws = ws.ok_or_else(|| "arch/Cargo.toml: cannot be read".to_string())?;

    let mut summary = Summary::default();
    let mut wire_dirs: Vec<PathBuf> = Vec::new();
    for m in &ws.members {
        if m.rel_dir.starts_with("contracts/") && m.name.ends_with("-wire") {
            for file in rust_files(&m.dir.join("src"))? {
                let src = read(&file)?;
                let found = scan::generated_methods(&lex::lex(&src));
                summary.methods.extend(found.checked);
                summary.batch.extend(found.batch);
            }
            summary.wire_crates.push(m.name.clone());
            wire_dirs.push(normalize(&m.dir));
        }
    }

    let mut findings = Vec::new();
    for m in &ws.members {
        if wire_dirs.contains(&normalize(&m.dir)) {
            continue;
        }
        let uses_wire = m.dependencies.iter().any(|d| {
            let target = match path_of(&d.spec) {
                Some(p) => Some(normalize(&m.dir.join(p))),
                None if uses_workspace(&d.spec) => {
                    toml::lookup(&ws.manifest, &["workspace", "dependencies", &d.key])
                        .and_then(|e| path_of(&e.value))
                        .map(|p| normalize(&ws.root.join(p)))
                }
                None => None,
            };
            target.is_some_and(|t| wire_dirs.contains(&t))
        });
        if !uses_wire {
            continue;
        }
        summary.crates.push(m.name.clone());
        for file in rust_files(&m.dir)? {
            let src = read(&file)?;
            summary.files += 1;
            let rel = cargo_ws::relative(&root, &file);
            for hit in scan::chatty_calls(&lex::lex(&src), &summary.methods) {
                findings.push(Finding {
                    file: rel.clone(),
                    line: Some(hit.line),
                    message: hit.message,
                });
            }
        }
    }
    Ok((summary, findings))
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

fn read(file: &Path) -> Result<String, String> {
    fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))
}

/// Every `.rs` file under `dir`, sorted, skipping folders named `target` or starting with `.`.
fn rust_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = match fs::read_dir(&d) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{}: {e}", d.display())),
        };
        for entry in entries {
            let entry = entry.map_err(|e| format!("{}: {e}", d.display()))?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = entry
                .file_type()
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if kind.is_dir() {
                if name != "target" && !name.starts_with('.') {
                    stack.push(path);
                }
            } else if name.ends_with(".rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}
