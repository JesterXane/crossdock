//! `arch-scaffold`: the golden-path service template (ARCH 5, JAM-672).
//!
//! - [`new`] creates a Rust service in `arch/services/<name>`, ready for `cargo build` and `cargo test` with no edits:
//!   the crate, its descriptor, problem catalog, schema, sample endpoint, rule tests and consumer contract test, and
//!   its contract `contracts/<name>.cxi`, generated into a Rust crate and a C# project by `arch-idlgen`. It joins the
//!   service to the `arch/` workspace, `Crossdock.slnx` and the C# contract tests, updates `arch/Cargo.lock` and the
//!   generated wiki pages, and writes the C# surface snapshot with `dotnet test`. Any failure undoes every change.
//! - [`drift`] renders the current template with the parameters read from a service's `service.cxd` and reports, per
//!   file, how the service differs (decision 7).
//!
//! The template is the files under `template/service/`, built into the binary with `include_str!`. Each starts with
//! a header comment naming the template version ([`VERSION`]). Placeholders are `%%key%%`.
#![forbid(unsafe_code)]

pub mod cli;
pub mod diff;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The template's version, in every generated file's header: `template service/<VERSION>`.
pub const VERSION: u32 = 1;

/// The marker before the version in a generated file's header.
pub const MARKER: &str = "arch-scaffold template service/";

/// One template file: its source, and where it goes, from the repository root (`%%name%%` is replaced).
pub struct TemplateFile {
    pub source: &'static str,
    pub output: &'static str,
    pub text: &'static str,
}

macro_rules! template {
    ($src:literal => $out:literal) => {
        TemplateFile {
            source: $src,
            output: $out,
            text: include_str!(concat!("../template/service/", $src)),
        }
    };
}

/// Every template file, in the order `new` lists them.
pub const TEMPLATE: [TemplateFile; 10] = [
    template!("Cargo.toml.tmpl" => "arch/services/%%name%%/Cargo.toml"),
    template!("service.cxd.tmpl" => "arch/services/%%name%%/service.cxd"),
    template!("problems.cxp.tmpl" => "arch/services/%%name%%/problems.cxp"),
    template!("schema.cxs.tmpl" => "arch/services/%%name%%/%%name%%.cxs"),
    template!("build.rs.tmpl" => "arch/services/%%name%%/build.rs"),
    template!("src/lib.rs.tmpl" => "arch/services/%%name%%/src/lib.rs"),
    template!("src/main.rs.tmpl" => "arch/services/%%name%%/src/main.rs"),
    template!("tests/rules.rs.tmpl" => "arch/services/%%name%%/tests/rules.rs"),
    template!("tests/contract.rs.tmpl" => "arch/services/%%name%%/tests/contract.rs"),
    template!("contract.cxi.tmpl" => "contracts/%%name%%.cxi"),
];

/// What a service is generated from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Params {
    pub name: String,
    pub context: String,
    pub owner: String,
    pub tier: u8,
    pub port: u16,
}

/// Names a service may not take: the Kernel's package, the chassis's problem module, the generated contract crates'
/// alias, crates every Rust program can name (`std`, `core`, `alloc`, `proc_macro`, `test`), and Rust's strict,
/// reserved and weak keywords (The Rust Reference, "Keywords":
/// <https://doc.rust-lang.org/reference/keywords.html>), since the name is used as a crate path (`foo::Service`).
pub const RESERVED: [&str; 59] = [
    "kernel", "chassis", "contract", "std", "core", "alloc", "test", "as", "break", "const",
    "continue", "crate", "else", "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let",
    "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "static", "struct",
    "super", "trait", "true", "type", "unsafe", "use", "where", "while", "async", "await", "dyn",
    "abstract", "become", "box", "do", "final", "macro", "override", "priv", "typeof", "unsized",
    "virtual", "yield", "try", "gen", "union",
];

/// Checks a service name: `[a-z][a-z0-9]*`, 1 to 32 characters (a problem catalog's module name, a contract package
/// name, a crate name and a descriptor word at once), and not [`RESERVED`].
pub fn check_name(name: &str) -> Result<(), String> {
    if !arch_problems::valid_module(name) {
        return Err(format!(
            "'{name}' is not a service name: use a lowercase letter, then lowercase letters and digits, at most 32 characters"
        ));
    }
    if RESERVED.contains(&name) || name == "proc_macro" {
        return Err(format!("'{name}' is reserved; choose another name"));
    }
    Ok(())
}

/// Checks a context: 1 to 64 characters, ASCII letters, digits, spaces and `-`, starting with a letter or digit, so it
/// is valid text in the descriptor, a Cargo description and a Rust comment unchanged.
pub fn check_context(context: &str) -> Result<(), String> {
    let ok = (1..=64).contains(&context.len())
        && context.as_bytes()[0].is_ascii_alphanumeric()
        && !context.ends_with(' ')
        && context
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b' ' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "'{context}' is not a context: use 1 to 64 ASCII letters, digits, spaces and '-', starting with a letter or digit"
        ))
    }
}

/// Checks an owner: a descriptor word, `[A-Za-z][A-Za-z0-9_-]*`, at most 64 characters.
pub fn check_owner(owner: &str) -> Result<(), String> {
    let ok = (1..=64).contains(&owner.len())
        && owner.as_bytes()[0].is_ascii_alphabetic()
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "'{owner}' is not an owner: use a letter, then letters, digits, '_' and '-'"
        ))
    }
}

impl Params {
    /// The defaults for `name` (decision 13): context = the name with its first letter capitalized, owner
    /// `crossdock-core`, tier 3, port 8080.
    pub fn defaults(name: &str) -> Params {
        Params {
            name: name.to_string(),
            context: pascal(name),
            owner: "crossdock-core".to_string(),
            tier: 3,
            port: 8080,
        }
    }

    /// Checks every parameter.
    pub fn check(&self) -> Result<(), String> {
        check_name(&self.name)?;
        check_context(&self.context)?;
        check_owner(&self.owner)?;
        if !(1..=3).contains(&self.tier) {
            return Err(format!("tier {} is not 1, 2 or 3", self.tier));
        }
        if self.port == 0 {
            return Err("port 0 is not a port; use 1 to 65535".into());
        }
        Ok(())
    }

    fn values(&self) -> BTreeMap<&'static str, String> {
        BTreeMap::from([
            ("name", self.name.clone()),
            ("Name", pascal(&self.name)),
            ("NAME", self.name.to_ascii_uppercase()),
            ("context", self.context.clone()),
            ("owner", self.owner.clone()),
            ("tier", self.tier.to_string()),
            ("port", self.port.to_string()),
            (
                "header",
                format!(
                    "Generated from {MARKER}{VERSION} for {}. Edit freely: `arch-scaffold drift {}` compares it with the current template.",
                    self.name, self.name
                ),
            ),
        ])
    }
}

/// `name` with its first letter in upper case: `foo` → `Foo`.
pub fn pascal(name: &str) -> String {
    let mut c = name.chars();
    match c.next() {
        Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
        None => String::new(),
    }
}

/// Replaces every `%%key%%` in `text`. An unknown key, or a `%%` with no closing `%%`, is an error.
pub fn render_text(text: &str, values: &BTreeMap<&'static str, String>) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("%%") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find("%%")
            .ok_or_else(|| "a '%%' placeholder is not closed".to_string())?;
        let key = &after[..end];
        let v = values
            .get(key)
            .ok_or_else(|| format!("'%%{key}%%' is not a template placeholder"))?;
        out.push_str(v);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The rendered template: (path from the repository root, contents), in [`TEMPLATE`] order. Rust files are formatted
/// with `rustfmt --edition 2024`, so a generated service passes `cargo fmt --check` whatever its name's length.
pub fn render(p: &Params) -> Result<Vec<(String, String)>, String> {
    let values = p.values();
    let mut out = Vec::new();
    for t in &TEMPLATE {
        let path = render_text(t.output, &values)?;
        let mut text = render_text(t.text, &values).map_err(|e| format!("{}: {e}", t.source))?;
        if path.ends_with(".rs") {
            text = rustfmt(&text).map_err(|e| format!("{path}: {e}"))?;
        }
        out.push((path, text));
    }
    Ok(out)
}

/// Formats Rust source with the toolchain's `rustfmt`.
fn rustfmt(src: &str) -> Result<String, String> {
    let mut child = Command::new("rustfmt")
        .args(["--edition", "2024", "--emit", "stdout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run rustfmt (it comes with the Rust toolchain): {e}"))?;
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(src.as_bytes())
        .map_err(|e| format!("rustfmt: {e}"))?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("rustfmt: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "rustfmt failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("rustfmt: {e}"))
}

/// The template version a generated file's header names, if it has one.
pub fn header_version(text: &str) -> Option<u32> {
    let first = text.lines().next()?;
    let at = first.find(MARKER)? + MARKER.len();
    let digits: String = first[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

// ---------------------------------------------------------------------------------------------------------------
// new
// ---------------------------------------------------------------------------------------------------------------

/// The files outside the template that `new` edits, from the repository root. Each is restored if `new` fails.
pub const EDITED: [&str; 7] = [
    "arch/Cargo.toml",
    "arch/Cargo.lock",
    "Crossdock.slnx",
    "tests/Crossdock.ContractIdl.Tests/Crossdock.ContractIdl.Tests.csproj",
    "docs/wiki/Context-Map.md",
    "docs/wiki/Services.md",
    "docs/wiki/Problem-Types.md",
];

/// What `new` did.
#[derive(Debug, Default)]
pub struct Created {
    /// Files and folders it created, from the repository root.
    pub created: Vec<String>,
    /// Files it changed.
    pub edited: Vec<String>,
}

/// Options for [`new`].
pub struct NewOptions {
    /// Run `dotnet test` to write the C# surface snapshot (always true from the command line; tests that cannot
    /// run .NET turn it off and check the rest).
    pub dotnet: bool,
    /// Where progress lines go.
    pub log: Box<dyn FnMut(&str)>,
}

/// The reasons `name` cannot be used in the repository at `root`, if any.
pub fn taken(root: &Path, p: &Params) -> Vec<String> {
    let name = &p.name;
    let mut why = Vec::new();
    for path in [
        format!("arch/services/{name}"),
        format!("contracts/{name}.cxi"),
        format!("arch/contracts/{name}"),
        format!("src/Crossdock.{}.Contracts", pascal(name)),
    ] {
        if root.join(&path).exists() {
            why.push(format!("{path} already exists"));
        }
    }
    let (repo, _) = arch_fitness::discover::load(root);
    for d in &repo.descriptors {
        let n = &d.desc.name.name;
        if *n == *name || *n == format!("{name}-contracts") {
            why.push(format!("the descriptor {} is named {n}", d.file));
        }
    }
    for c in &repo.catalogs {
        if c.catalog.module == *name {
            why.push(format!(
                "the problem catalog {} has the module {name}",
                c.file
            ));
        }
    }
    for (pkg, file) in arch_packages(root) {
        if pkg == *name || pkg == format!("contract-{name}") {
            why.push(format!("{file} is the Cargo package {pkg}"));
        }
    }
    why
}

/// Every Cargo package name in `arch/` with its manifest, from the repository root.
fn arch_packages(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for group in [
        "contracts",
        "crates",
        "testing",
        "tools",
        "demos",
        "services",
    ] {
        let Ok(entries) = fs::read_dir(root.join("arch").join(group)) else {
            continue;
        };
        for e in entries.filter_map(Result::ok) {
            let manifest = e.path().join("Cargo.toml");
            let Ok(text) = fs::read_to_string(&manifest) else {
                continue;
            };
            let Ok(parsed) = crossdb_policy::toml::parse(&text) else {
                continue;
            };
            if let Some(n) = crossdb_policy::toml::lookup(&parsed, &["package", "name"])
                .and_then(|e| e.value.as_str().map(str::to_string))
            {
                out.push((
                    n,
                    format!(
                        "arch/{group}/{}/Cargo.toml",
                        e.file_name().to_string_lossy()
                    ),
                ));
            }
        }
    }
    out
}

/// Creates the service `p.name` in the repository at `root` (decisions 1 to 9, 13 and 14).
pub fn new(root: &Path, p: &Params, mut opts: NewOptions) -> Result<Created, String> {
    p.check()?;
    let why = taken(root, p);
    if !why.is_empty() {
        return Err(format!(
            "the name {} is taken:\n  {}",
            p.name,
            why.join("\n  ")
        ));
    }
    let files = render(p)?;
    let mut saved = BTreeMap::new();
    for e in EDITED {
        let bytes = fs::read(root.join(e)).map_err(|err| format!("{e}: {err}"))?;
        saved.insert(e, bytes);
    }
    let pkg_dir = format!("arch/contracts/{}", p.name);
    let cs_dir = format!("src/{}", arch_idlgen::project::cs_project(&p.name));
    let mut created = vec![
        format!("arch/services/{}", p.name),
        format!("contracts/{}.cxi", p.name),
        format!("contracts/{}.api", p.name),
        format!("contracts/{}.cs.api", p.name),
        pkg_dir,
        cs_dir.clone(),
    ];
    let result = (|| -> Result<(), String> {
        for (path, text) in &files {
            let full = root.join(path);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("{path}: {e}"))?;
            }
            fs::write(&full, text).map_err(|e| format!("{path}: {e}"))?;
        }
        (opts.log)(&format!("wrote the {} template files", files.len()));
        join_workspace(root)?;
        join_solution(root, &cs_dir)?;
        join_contract_tests(root, &cs_dir)?;
        tool(
            "arch-idlgen generate",
            arch_idlgen::cli::run,
            root,
            &["generate"],
        )?;
        tool(
            "arch-idlgen snapshot",
            arch_idlgen::cli::run,
            root,
            &["snapshot"],
        )?;
        (opts.log)(
            "generated the contract package with arch-idlgen (Rust crate, C# project, snapshot)",
        );
        run(
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
                .args(["update", "--workspace", "--offline"])
                .current_dir(root.join("arch")),
            "cargo update --workspace --offline",
        )?;
        (opts.log)("added the two crates to arch/Cargo.lock");
        tool(
            "arch-fitness pages",
            arch_fitness::cli::run,
            root,
            &["pages"],
        )?;
        (opts.log)("regenerated the Context Map, Services and Problem Types pages");
        if opts.dotnet {
            (opts.log)(
                "writing the C# surface snapshot with dotnet test (this builds the solution's test project)",
            );
            run(
                Command::new("dotnet")
                    .args([
                        "test",
                        "tests/Crossdock.ContractIdl.Tests",
                        "--nologo",
                        "--filter",
                        "FullyQualifiedName~SurfaceSnapshotTests",
                    ])
                    .env("CROSSDOCK_SNAPSHOT_WRITE", "1")
                    .env("DOTNET_NOLOGO", "1")
                    .current_dir(root),
                "dotnet test (the C# surface snapshot; .NET is required: see the wiki Setup-and-Run page)",
            )?;
            if !root.join(format!("contracts/{}.cs.api", p.name)).is_file() {
                return Err(format!(
                    "dotnet test ran but wrote no contracts/{}.cs.api; is the package listed by SurfaceSnapshotTests?",
                    p.name
                ));
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            created.retain(|c| root.join(c).exists());
            let edited = saved
                .iter()
                .filter(|(e, bytes)| fs::read(root.join(e)).ok().as_ref() != Some(*bytes))
                .map(|(e, _)| e.to_string())
                .collect();
            Ok(Created { created, edited })
        }
        Err(e) => {
            for c in &created {
                let full = root.join(c);
                if full.is_dir() {
                    let _ = fs::remove_dir_all(&full);
                } else {
                    let _ = fs::remove_file(&full);
                }
            }
            for (path, bytes) in &saved {
                let _ = fs::write(root.join(path), bytes);
            }
            Err(format!(
                "{e}\nNothing was changed: every file written was removed and every edited file restored."
            ))
        }
    }
}

type ToolFn = fn(&[String], &mut dyn std::io::Write, &mut dyn std::io::Write) -> i32;

/// Runs another arch tool's command line in this process, with `--root`.
fn tool(label: &str, f: ToolFn, root: &Path, args: &[&str]) -> Result<(), String> {
    let mut a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    a.push("--root".into());
    a.push(root.to_string_lossy().into_owned());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    match f(&a, &mut out, &mut err) {
        0 => Ok(()),
        _ => Err(format!(
            "{label} failed:\n{}{}",
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err)
        )),
    }
}

fn run(cmd: &mut Command, label: &str) -> Result<(), String> {
    let out = cmd
        .output()
        .map_err(|e| format!("cannot run {label}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{label} failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// Adds `"services/*"` to `arch/Cargo.toml`'s `members` if it is not there (decision 15: Cargo rejects a member
/// glob that matches nothing, so it arrives with the first service).
pub fn join_workspace(root: &Path) -> Result<(), String> {
    let path = root.join("arch/Cargo.toml");
    let text = fs::read_to_string(&path).map_err(|e| format!("arch/Cargo.toml: {e}"))?;
    let Some(line) = text.lines().find(|l| l.starts_with("members = [")) else {
        return Err("arch/Cargo.toml has no 'members = [' line".into());
    };
    if line.contains("\"services/*\"") {
        return Ok(());
    }
    let Some(new_line) = line
        .strip_suffix(']')
        .map(|l| format!("{l}, \"services/*\"]"))
    else {
        return Err("arch/Cargo.toml's members list is not on one line".into());
    };
    fs::write(&path, text.replacen(line, &new_line, 1)).map_err(|e| format!("arch/Cargo.toml: {e}"))
}

/// Adds the contract package's C# project to `Crossdock.slnx`, in the `/src/` folder: after the last project directly
/// under `src/` (not `src/Modules/`).
pub fn join_solution(root: &Path, cs_dir: &str) -> Result<(), String> {
    let project = format!("{cs_dir}/{}.csproj", cs_dir.trim_start_matches("src/"));
    let entry = format!("<Project Path=\"{project}\" />");
    let path = root.join("Crossdock.slnx");
    let text = fs::read_to_string(&path).map_err(|e| format!("Crossdock.slnx: {e}"))?;
    if text.contains(&entry) {
        return Ok(());
    }
    let lines: Vec<&str> = text.lines().collect();
    let last = lines
        .iter()
        .rposition(|l| l.trim_start().starts_with("<Project Path=\"src/Crossdock."))
        .ok_or("Crossdock.slnx lists no project directly under src/")?;
    let indent: String = lines[last]
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    out.insert(last + 1, format!("{indent}{entry}"));
    let mut joined = out.join(if text.contains("\r\n") { "\r\n" } else { "\n" });
    if text.ends_with('\n') {
        joined.push_str(if text.contains("\r\n") { "\r\n" } else { "\n" });
    }
    fs::write(&path, joined).map_err(|e| format!("Crossdock.slnx: {e}"))
}

/// Adds a `ProjectReference` to the contract package's C# project in the C# contract tests, whose surface snapshot
/// test loads every package's assembly.
pub fn join_contract_tests(root: &Path, cs_dir: &str) -> Result<(), String> {
    let rel = "tests/Crossdock.ContractIdl.Tests/Crossdock.ContractIdl.Tests.csproj";
    let name = cs_dir.trim_start_matches("src/");
    let entry = format!("<ProjectReference Include=\"..\\..\\src\\{name}\\{name}.csproj\" />");
    let path = root.join(rel);
    let text = fs::read_to_string(&path).map_err(|e| format!("{rel}: {e}"))?;
    if text.contains(&entry) {
        return Ok(());
    }
    let lines: Vec<&str> = text.lines().collect();
    let last = lines
        .iter()
        .rposition(|l| {
            l.trim_start()
                .starts_with("<ProjectReference Include=\"..\\..\\src\\")
        })
        .ok_or_else(|| format!("{rel} has no ProjectReference to src/"))?;
    let indent: String = lines[last]
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    out.insert(last + 1, format!("{indent}{entry}"));
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut joined = out.join(eol);
    if text.ends_with('\n') {
        joined.push_str(eol);
    }
    fs::write(&path, joined).map_err(|e| format!("{rel}: {e}"))
}

// ---------------------------------------------------------------------------------------------------------------
// drift
// ---------------------------------------------------------------------------------------------------------------

/// How one file of a service compares with the current template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileDrift {
    Same,
    /// The service's file differs: the template version its header names, if any, and a unified diff.
    Differs {
        version: Option<u32>,
        diff: String,
    },
    /// The template has the file; the service does not.
    Missing,
}

/// A service's drift report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift {
    pub params: Params,
    /// Every template file, in [`TEMPLATE`] order: (path from the repository root, how it compares).
    pub files: Vec<(String, FileDrift)>,
    /// Files in the service's folder that the template does not have (`target/` is skipped).
    pub extra: Vec<String>,
}

impl Drift {
    /// Whether the service differs from the template in any way.
    pub fn drifted(&self) -> bool {
        !self.extra.is_empty() || self.files.iter().any(|(_, f)| *f != FileDrift::Same)
    }

    /// The report `arch-scaffold drift` prints.
    pub fn report(&self) -> String {
        let mut out = format!(
            "arch-scaffold drift {}: compared with template service/{VERSION} rendered for name {}, context {}, owner {}, tier {}, port {} (from its service.cxd)\n",
            self.params.name,
            self.params.name,
            self.params.context,
            self.params.owner,
            self.params.tier,
            self.params.port
        );
        let mut differ = 0;
        for (path, f) in &self.files {
            match f {
                FileDrift::Same => out.push_str(&format!("  same     {path}\n")),
                FileDrift::Missing => {
                    differ += 1;
                    out.push_str(&format!("  missing  {path}\n"));
                }
                FileDrift::Differs { version, .. } => {
                    differ += 1;
                    let from = match version {
                        Some(v) if *v == VERSION => {
                            format!("generated from service/{v}, edited since")
                        }
                        Some(v) => format!(
                            "generated from service/{v}; the current template is service/{VERSION}"
                        ),
                        None => "no template header".to_string(),
                    };
                    out.push_str(&format!("  differs  {path} ({from})\n"));
                }
            }
        }
        for e in &self.extra {
            out.push_str(&format!("  extra    {e} (not in the template)\n"));
        }
        for (_, f) in &self.files {
            if let FileDrift::Differs { diff, .. } = f {
                out.push('\n');
                out.push_str(diff);
            }
        }
        out.push_str(&format!(
            "\n{differ} of {} template files differ; {} extra files.\n",
            self.files.len(),
            self.extra.len()
        ));
        out
    }
}

/// The parameters of the service in `arch/services/<name>`, read from its `service.cxd`.
pub fn params_of(root: &Path, name: &str) -> Result<Params, String> {
    check_name(name)?;
    let rel = format!("arch/services/{name}/service.cxd");
    let bytes = fs::read(root.join(&rel)).map_err(|e| format!("{rel}: {e}"))?;
    let d = arch_descriptor::parse(&bytes).map_err(|e| format!("{rel}:{e}"))?;
    let svc = d
        .service()
        .ok_or_else(|| format!("{rel} does not describe a service"))?;
    let port = d
        .run
        .as_ref()
        .and_then(|r| {
            r.ports
                .iter()
                .find(|(p, _)| *p == arch_catalog_model::PortProtocol::Tcp)
        })
        .map(|(_, n)| *n)
        .ok_or_else(|| format!("{rel} has no run: section with a tcp port"))?;
    let tier = match svc.tier {
        arch_catalog_model::Tier::One => 1,
        arch_catalog_model::Tier::Two => 2,
        arch_catalog_model::Tier::Three => 3,
    };
    Ok(Params {
        name: d.name.name.clone(),
        context: svc.context.clone(),
        owner: d.owner.clone(),
        tier,
        port,
    })
}

/// Compares the service `name` with the current template (decision 7).
pub fn drift(root: &Path, name: &str) -> Result<Drift, String> {
    let params = params_of(root, name)?;
    let rendered = render(&params)?;
    let mut files = Vec::new();
    for (path, want) in &rendered {
        let f = match fs::read_to_string(root.join(path)) {
            Err(_) => FileDrift::Missing,
            Ok(have) => {
                match diff::unified(&format!("template service/{VERSION}"), want, path, &have) {
                    None => FileDrift::Same,
                    Some(d) => FileDrift::Differs {
                        version: header_version(&have),
                        diff: d,
                    },
                }
            }
        };
        files.push((path.clone(), f));
    }
    let dir = root.join(format!("arch/services/{name}"));
    let mut found = Vec::new();
    walk(&dir, &mut found);
    let known: Vec<&String> = rendered.iter().map(|(p, _)| p).collect();
    let extra = found
        .into_iter()
        .map(|f| arch_fitness::discover::rel(root, &f))
        .filter(|f| !known.contains(&f))
        .collect();
    Ok(Drift {
        params,
        files,
        extra,
    })
}

/// Every file under `dir`, in name order, skipping `target/`.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            if e.file_name() != "target" {
                walk(&p, out);
            }
        } else {
            out.push(p);
        }
    }
}
