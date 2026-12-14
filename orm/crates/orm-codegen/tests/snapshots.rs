//! The generated Rust for every input schema, compared byte for byte with `snapshots/<name>.rs` (decision 12).
//! `ORM_SNAPSHOT_WRITE=1 cargo test -p orm-codegen` rewrites them for review. Each snapshot also passes
//! `rustfmt --check`, so the emitter writes rustfmt's layout itself.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// Each input schema and the snapshot it generates.
fn inputs() -> Vec<(PathBuf, &'static str)> {
    let golden = root().join("../orm-query/golden/orm-query/v1");
    let modules = root().join("../../../src/Modules");
    vec![
        (root().join("snapshots/types.cxs"), "types"),
        (golden.join("queries-pipe.cxs"), "queries"),
        (golden.join("policies-pipe.cxs"), "policies"),
        (golden.join("query-returns-join.cxs"), "query-returns-join"),
        (modules.join("Crossdock.Pim/pim.cxs"), "pim"),
        (
            modules.join("Crossdock.Messaging/messaging.cxs"),
            "messaging",
        ),
    ]
}

fn rustfmt_check(path: &Path) -> Result<(), String> {
    let out = Command::new("rustfmt")
        .args(["--edition", "2024", "--check"])
        .arg(path)
        .output()
        .map_err(|e| format!("rustfmt: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[test]
fn snapshots() {
    let write = std::env::var_os("ORM_SNAPSHOT_WRITE").is_some();
    let mut failures = Vec::new();
    for (input, name) in inputs() {
        let got = match orm_codegen::generate_file(&input) {
            Ok(code) => code,
            Err(e) => {
                failures.push(format!("{name}: refused: {e}"));
                continue;
            }
        };
        let snap = root().join(format!("snapshots/{name}.rs"));
        if write {
            std::fs::write(&snap, &got).unwrap();
        }
        match std::fs::read_to_string(&snap) {
            Ok(want) if want == got => {}
            Ok(_) => failures.push(format!("{name}: differs from {}", snap.display())),
            Err(e) => failures.push(format!("{name}: {}: {e}", snap.display())),
        }
        if let Err(diff) = rustfmt_check(&snap) {
            failures.push(format!("{name}: not in rustfmt's layout:\n{diff}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The namespace of a C# snapshot: `Crossdock.Orm.Snapshots.<Stem>` (JAM-963 decision 33).
fn csharp_namespace(name: &str) -> String {
    let stem = orm_codegen::csharp::pascal(&name.replace('-', "_"));
    format!("Crossdock.Orm.Snapshots.{stem}")
}

/// The generated C# for every input schema, compared byte for byte with `snapshots/<name>.cs` (JAM-963 decision 18).
/// `tests/Crossdock.Orm.Tests` compiles them with warnings as errors.
#[test]
fn csharp_snapshots() {
    let write = std::env::var_os("ORM_SNAPSHOT_WRITE").is_some();
    let mut failures = Vec::new();
    for (input, name) in inputs() {
        let src = std::fs::read(&input).unwrap();
        let got = match orm_codegen::generate_csharp_file(src, &csharp_namespace(name)).unwrap() {
            Ok(code) => code,
            Err(e) => {
                failures.push(format!("{name}: refused: {}", e.msbuild(name)));
                continue;
            }
        };
        let snap = root().join(format!("snapshots/{name}.cs"));
        if write {
            std::fs::write(&snap, &got).unwrap();
        }
        match std::fs::read_to_string(&snap) {
            Ok(want) if want == got => {}
            Ok(_) => failures.push(format!("{name}: differs from {}", snap.display())),
            Err(e) => failures.push(format!("{name}: {}: {e}", snap.display())),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
