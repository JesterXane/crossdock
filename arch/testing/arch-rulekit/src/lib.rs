//! The rule test kit (ARCH 5, JAM-672, decisions 5 and 6). A Rust service's `tests/rules.rs` calls one function per
//! rule, so each rule is its own cargo test, run against the service's own schema files and descriptor:
//!
//! ```text
//! #[test] fn rule_5_normalization() { arch_rulekit::normalization(env!("CARGO_MANIFEST_DIR")); }
//! ```
//!
//! - [`normalization`]: rule 5. Every `.cxs` schema compiles with no rule 5 refusal (`orm-compile`: keys, 1NF,
//!   declared functional dependencies in BCNF, nullable and atomic reasons, indexes).
//! - [`no_database_code`]: rule 6. No schema has a rule 6 refusal (`orm-compile`), and every CHECK and policy text is
//!   in its restricted language (`orm-query`'s `policy-restricted`).
//! - [`query_plans`]: rule 5's "no API query does a full scan". Every declared query binds and plans under
//!   CrossDB's `SCAN POLICY FORBID` (`orm-query`), and every declared query path's lookup is one index access
//!   (`orm-plan-paths`).
//! - [`boundary`]: rule 1. `arch-fitness` reports nothing for the service's descriptor, its `Cargo.toml` or its
//!   problem catalog.
//!
//! The schemas a service checks are the `.cxs` files next to its `service.cxd`: one per `relational` store, named
//! `<store>.cxs`, declaring `schema <store>`, and no others. The tests run on the files, before the service has data
//! wiring (ARCH 4b), through CrossDB's own binder and planner. Rule 7's change log (DB 56), rule 8's observability
//! opt-in (OBS 3) and mode equivalence (ARCH 10) are added to the kit by those tickets.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use arch_catalog_model::StoreKind;

/// CrossDB's parser needs more stack than a test thread's default (wiki ORM-Code-Guide, ORM 4), so schema checks run
/// on a thread with this much.
const STACK: usize = 16 * 1024 * 1024;

/// One schema file of a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaFile {
    /// The path from the service's folder, for messages: `foo.cxs`.
    pub name: String,
    pub bytes: Vec<u8>,
}

/// The service's schema files, one per `relational` store in its descriptor. Fails if the descriptor does not
/// parse, a store has no `<store>.cxs`, or a `.cxs` file is not a store's.
pub fn schemas(dir: &Path) -> Result<Vec<SchemaFile>, String> {
    let cxd = dir.join(arch_descriptor::FILE_NAME);
    let bytes = fs::read(&cxd).map_err(|e| format!("{}: {e}", cxd.display()))?;
    let desc = arch_descriptor::parse(&bytes)
        .map_err(|e| format!("{}:{e}", arch_descriptor::FILE_NAME))?;
    let stores: Vec<String> = desc
        .service()
        .map(|s| {
            s.stores
                .iter()
                .filter(|s| s.kind == StoreKind::Relational)
                .map(|s| s.name.clone())
                .collect()
        })
        .unwrap_or_default();
    let mut found: Vec<String> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".cxs"))
        .collect();
    found.sort();
    for f in &found {
        let store = f.trim_end_matches(".cxs");
        if !stores.iter().any(|s| s == store) {
            return Err(format!(
                "{f} is not the schema of a relational store: the service.cxd lists no 'relational: {store}'"
            ));
        }
    }
    let mut out = Vec::new();
    for s in &stores {
        let name = format!("{s}.cxs");
        if !found.contains(&name) {
            return Err(format!(
                "the store 'relational: {s}' in service.cxd has no schema file {name} next to it"
            ));
        }
        let bytes = fs::read(dir.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        out.push(SchemaFile { name, bytes });
    }
    Ok(out)
}

/// Runs `f` on a thread with [`STACK`] bytes of stack and returns its result.
fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(f)
        .expect("a checker thread")
        .join()
        .unwrap_or_else(|p| std::panic::resume_unwind(p))
}

/// Rule 5 on the service at `dir`; see [`normalization`].
pub fn check_normalization(dir: &Path) -> Result<usize, String> {
    let files = schemas(dir)?;
    let n = files.len();
    for f in files {
        match orm_compile::compile_source(&f.bytes) {
            Ok(model) => {
                let expected = f.name.trim_end_matches(".cxs");
                if model.schema != expected {
                    return Err(format!(
                        "{}: declares schema {}, but its store is {expected}",
                        f.name, model.schema
                    ));
                }
            }
            Err(orm_compile::Refusal::Compile(e)) if e.rule == 6 => {
                return Err(format!(
                    "{} has a rule 6 refusal, so rule 5 cannot be checked until it is fixed: {}",
                    f.name,
                    e.located(&f.name)
                ));
            }
            Err(r) => return Err(r.located(&f.name)),
        }
    }
    Ok(n)
}

/// Rule 6 on the service at `dir`; see [`no_database_code`].
pub fn check_no_database_code(dir: &Path) -> Result<usize, String> {
    let files = schemas(dir)?;
    on_big_stack(move || {
        let n = files.len();
        for f in files {
            match orm_query::check_source(&f.bytes) {
                Ok(_) => {}
                Err(orm_query::Refusal::Compile(orm_compile::Refusal::Compile(e)))
                    if e.rule == 5 =>
                {
                    return Err(format!(
                        "{} has a rule 5 refusal, so rule 6 cannot be checked until it is fixed: {}",
                        f.name,
                        e.located(&f.name)
                    ));
                }
                Err(r @ orm_query::Refusal::Check(_))
                    if r.code() != orm_query::code::POLICY_RESTRICTED =>
                {
                    return Err(format!(
                        "{} has a query refusal, so its CHECK and policy texts cannot all be checked until it is fixed: {}",
                        f.name,
                        r.located(&f.name)
                    ));
                }
                Err(r) => return Err(r.located(&f.name)),
            }
        }
        Ok(n)
    })
}

/// Query plans on the service at `dir`; see [`query_plans`]. Returns the number of declared paths planned.
pub fn check_query_plans(dir: &Path) -> Result<usize, String> {
    let files = schemas(dir)?;
    on_big_stack(move || {
        let mut planned = 0;
        for f in files {
            let checked = orm_query::check_source(&f.bytes).map_err(|r| r.located(&f.name))?;
            let ddl = orm_compile::ddl::emit(&checked.model);
            let cat = orm_plan_paths::catalog(&ddl);
            for p in orm_plan_paths::plan_paths(&checked.model, &cat) {
                if let Err(e) = &p.outcome {
                    return Err(format!(
                        "{}: the declared path {} is not one index access under SCAN POLICY FORBID ({}): {e}",
                        f.name, p.path, p.statement
                    ));
                }
                planned += 1;
            }
        }
        Ok(planned)
    })
}

/// The repository root above a service's folder: the first folder that holds `Crossdock.slnx` and `arch/`.
pub fn repo_root(dir: &Path) -> Result<PathBuf, String> {
    dir.ancestors()
        .find(|d| d.join("Crossdock.slnx").is_file() && d.join("arch").is_dir())
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("{} is not inside the Crossdock repository", dir.display()))
}

/// Rule 1 on the service at `dir`; see [`boundary`]. Returns the number of descriptors `arch-fitness` read.
pub fn check_boundary(dir: &Path) -> Result<usize, String> {
    let root = repo_root(dir)?;
    let canon = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()));
    let rel = arch_fitness::discover::rel(&canon(&root)?, &canon(dir)?);
    let prefix = format!("{rel}/");
    let (repo, findings) = arch_fitness::check(&root);
    let mine: Vec<String> = findings
        .iter()
        .filter(|f| f.file.starts_with(&prefix))
        .map(ToString::to_string)
        .collect();
    if !repo.descriptors.iter().any(|d| d.dir == rel) {
        return Err(format!("arch-fitness found no service.cxd in {rel}"));
    }
    if mine.is_empty() {
        Ok(repo.descriptors.len())
    } else {
        Err(mine.join("\n"))
    }
}

fn run(rule: &str, dir: &str, check: impl FnOnce(&Path) -> Result<usize, String>) {
    if let Err(e) = check(Path::new(dir)) {
        panic!("{rule} failed:\n{e}");
    }
}

/// CLAUDE.md rule 5: every schema of the service at `dir` is normalized. Panics with the located refusal.
pub fn normalization(dir: &str) {
    run("rule 5 (normalization)", dir, check_normalization);
}

/// CLAUDE.md rule 6: no database code in the service at `dir`. Panics with the located refusal.
pub fn no_database_code(dir: &str) {
    run("rule 6 (no database code)", dir, check_no_database_code);
}

/// CLAUDE.md rule 5's query rule: every declared query and query path of the service at `dir` plans without a full
/// scan. Panics naming the query.
pub fn query_plans(dir: &str) {
    run("rule 5 (query plans)", dir, check_query_plans);
}

/// CLAUDE.md rule 1: `arch-fitness` reports nothing for the service at `dir`. Panics with its findings.
pub fn boundary(dir: &str) {
    run("rule 1 (boundaries)", dir, check_boundary);
}
