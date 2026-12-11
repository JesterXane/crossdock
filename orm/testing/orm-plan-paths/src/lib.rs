//! Plans a module's declared query paths (DB 46, JAM-773, decision 11).
//!
//! A module's `.cxs` file is compiled with `orm-compile`, its CrossQL DDL is bound into a fresh catalog, and each
//! declared path becomes the lookup `SELECT * FROM <table> WHERE <c1> = $1 AND …`, planned under
//! `SCAN POLICY FORBID`. Rule 5 says every declared query path has an index; this proves the planner finds it.

#![forbid(unsafe_code)]

use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_bind::{ScanPolicy, Session};
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;
use crossdb_opt::{Method, Planned, ScanCheck, plan_statement};
use orm_compile::Model;
use orm_compile::ddl::ident;

/// One declared path's lookup and how it was planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPlan {
    /// `table.path`.
    pub path: String,
    pub statement: String,
    /// The index the lookup reads, or the refusal's code and message.
    pub outcome: Result<String, String>,
}

/// Compiles `.cxs` bytes, panicking with the located refusal.
pub fn compile(file: &str, src: &[u8]) -> Model {
    orm_compile::compile_source(src).unwrap_or_else(|e| panic!("{}", e.located(file)))
}

/// Binds `ddl` into a new catalog.
pub fn catalog(ddl: &str) -> MemoryCatalog {
    let mut cat = MemoryCatalog::new();
    let mut session = Session::default();
    bind_script(
        ddl,
        Dialect::CrossQl1,
        &mut cat,
        &mut session,
        &[],
        &AllowAll,
    )
    .unwrap_or_else(|e| panic!("the DDL doesn't bind: {e:?}"));
    cat
}

/// The lookup statement of each declared path, in file order: (`table.path`, statement).
pub fn lookups(model: &Model) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for t in &model.tables {
        for p in &t.paths {
            let conds: Vec<String> = p
                .columns
                .iter()
                .enumerate()
                .map(|(i, &c)| format!("{} = ${}", ident(&t.columns[c].name), i + 1))
                .collect();
            let statement = format!(
                "SELECT * FROM {}.{} WHERE {}",
                ident(&model.schema),
                ident(&t.name),
                conds.join(" AND ")
            );
            out.push((format!("{}.{}", t.name, p.name), statement));
        }
    }
    out
}

/// Plans each declared path's lookup against `cat` under `SCAN POLICY FORBID`.
pub fn plan_paths(model: &Model, cat: &MemoryCatalog) -> Vec<PathPlan> {
    lookups(model)
        .into_iter()
        .map(|(path, statement)| {
            let mut c = cat.clone();
            let mut session = Session::default();
            let st = bind_script(
                &statement,
                Dialect::CrossQl1,
                &mut c,
                &mut session,
                &[],
                &AllowAll,
            )
            .unwrap_or_else(|e| panic!("{statement}: {e:?}"))
            .pop()
            .expect("one statement");
            let ir = crossdb_lower::lower(&st, Dialect::CrossQl1)
                .unwrap_or_else(|e| panic!("{statement}: {e}"));
            let outcome = match plan_statement(&st, &ir, cat, ScanPolicy::Forbid) {
                Ok(Planned::Run(plan)) => {
                    let acc = plan.accesses();
                    match acc.as_slice() {
                        [a] if a.check == ScanCheck::Indexed && a.method != Method::FullScan => {
                            Ok(a.index.clone().unwrap_or_default())
                        }
                        _ => Err(format!("not one index access: {acc:?}")),
                    }
                }
                Ok(other) => Err(format!("not a plan to run: {other:?}")),
                Err(e) => Err(format!("{}: {}", e.code, e.message)),
            };
            PathPlan {
                path,
                statement,
                outcome,
            }
        })
        .collect()
}
