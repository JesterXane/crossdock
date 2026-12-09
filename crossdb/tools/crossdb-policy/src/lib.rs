//! `crossdb-policy`: the CrossDB build gates, written with the standard library only.
//!
//! - **std-only** (rule 12): every dependency is a `path` dependency on a workspace member, no `[patch]`,
//!   `[replace]` or registry configuration, and `Cargo.lock` lists only workspace members, with no `source`.
//! - **crate layering**: a crate depends only on crates in its own layer or a lower one. It is the CrossDB
//!   counterpart of the .NET `ModuleBoundaryTests`.
//! - **unsafe** (rule 15): every `unsafe` block, `unsafe impl`, `unsafe extern` block and `#[unsafe(...)]`
//!   attribute has a `// SAFETY:` comment directly above it; every `unsafe fn` and `unsafe trait` has a
//!   `# Safety` doc section; a crate with no `unsafe` declares `#![forbid(unsafe_code)]` in every crate root.
//! - **formats** (rule 14, `crossdb-policy formats`): the format registry `formats.txt`, the golden directories and
//!   their `DIGESTS`, and, against a base commit, frozen golden files and the format-change checklist (see
//!   [`formats`]).
//!
//! The gates run on any std-only Cargo workspace given with `--root`, such as `arch/` (ARCH 1, JAM-668). A workspace
//! may set `[workspace.metadata.policy]` in its root `Cargo.toml`: `layers` (its own layer list, lowest first, read
//! from `[package.metadata.policy] layer`; `crossdb/` sets none and keeps the engine layers), `path-workspaces`
//! (sibling workspaces whose members a path dependency may point into; the std-only gate checks them too) and
//! `fuzz-targets` (the fuzz-target folder). See [`workspace::Policy`].
//!
//! CI compiles this crate with plain `rustc` and runs `crossdb-policy check` before any cargo command, so an
//! external crate fails the build before cargo can download it (`.github/workflows/crossdb.yml`).
#![forbid(unsafe_code)]

pub mod cli;
pub mod formats;
pub mod layering;
pub mod report;
pub mod safety;
pub mod scratch;
pub mod stdonly;
pub mod toml;
pub mod workspace;

use std::path::Path;

pub use report::{Finding, Report, Rule};

/// Runs every gate against the workspace rooted at `root` (the folder holding the workspace `Cargo.toml`).
pub fn check(root: &Path) -> Report {
    let mut report = Report::default();
    let Some(ws) = workspace::load(root, &mut report) else {
        return report;
    };
    report.crates = ws.members.len();
    stdonly::check(&ws, &mut report);
    layering::check(&ws, &mut report);
    safety::check(&ws, &mut report);
    report
}

/// The workspace members whose sources use `unsafe` in any form, sorted by name. These are the crates the nightly
/// Miri run tests. Fails with the report if the workspace cannot be loaded.
pub fn unsafe_crates(root: &Path) -> Result<Vec<String>, Report> {
    let mut report = Report::default();
    let Some(ws) = workspace::load(root, &mut report) else {
        return Err(report);
    };
    let mut names: Vec<String> = ws
        .members
        .iter()
        .filter(|m| {
            !safety::scan_member(&ws, m, &mut Report::default())
                .uses
                .is_empty()
        })
        .map(|m| m.name.clone())
        .collect();
    names.sort();
    Ok(names)
}
