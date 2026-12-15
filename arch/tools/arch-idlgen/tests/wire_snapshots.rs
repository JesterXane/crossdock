//! The wire code generated from the rpc/v1 golden contracts (`sample.cxi`, `kernel.cxi`, `sample-next.cxi`), kept in
//! `snapshots/wire/` (decision 32). `ARCH_SNAPSHOT_WRITE=1 cargo test -p arch-idlgen` rewrites them for review.
//! `testing/arch-wire-compile` compiles them and runs every rpc/v1 golden file through them.
//!
//! Each package has its contract code (`<pkg>.contract.rs`, which the compile crates need) and its Rust wire package's
//! three files (`<pkg>.wire.Cargo.toml`, `<pkg>.wire.lib.rs`, `<pkg>.wire.rs`); then its C# contract code
//! (`<pkg>.contract.cs`, which `tests/Crossdock.Rpc.Tests` compiles) and its C# wire package's three files
//! (`<pkg>.wire.csproj`, `<pkg>.wire.service.cxd`, `<pkg>.wire.cs`). `sample-next.cxi` (sample 1.1.0) has only its
//! Rust contract and wire code, which `testing/arch-wire-compile-next` compiles for `arch-rpc-demo`'s v1 and v2 scene.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/arch-wire/golden/rpc/v1")
}

fn snapshots() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("snapshots/wire")
}

#[test]
fn the_wire_snapshots_are_current() {
    let model = arch_idl::read_case(&golden(), "sample").expect("sample.cxi");
    let write = std::env::var_os("ARCH_SNAPSHOT_WRITE").is_some();
    let mut stale = Vec::new();
    for pkg in ["kernel", "sample"] {
        let file = model.package(pkg).expect("the package");
        let source = format!("{pkg}.cxi");
        let wire = arch_idlgen::wire_outputs(&model, file, &source);
        let files = vec![
            (
                format!("{pkg}.contract.rs"),
                arch_idlgen::rs::contract(&model, file, &source),
            ),
            (format!("{pkg}.wire.Cargo.toml"), wire[0].text.clone()),
            (format!("{pkg}.wire.lib.rs"), wire[1].text.clone()),
            (format!("{pkg}.wire.rs"), wire[2].text.clone()),
            (
                format!("{pkg}.contract.cs"),
                arch_idlgen::cs::generate(&model, file, &source),
            ),
            (format!("{pkg}.wire.csproj"), wire[3].text.clone()),
            (format!("{pkg}.wire.service.cxd"), wire[4].text.clone()),
            (format!("{pkg}.wire.cs"), wire[5].text.clone()),
        ];
        compare(files, write, &mut stale);
    }

    let next = arch_idl::read_case(&golden(), "sample-next").expect("sample-next.cxi");
    let file = next.package("sample").expect("the package");
    let source = "sample-next.cxi";
    let wire = arch_idlgen::wire_outputs(&next, file, source);
    compare(
        vec![
            (
                "sample-next.contract.rs".to_string(),
                arch_idlgen::rs::contract(&next, file, source),
            ),
            ("sample-next.wire.rs".to_string(), wire[2].text.clone()),
        ],
        write,
        &mut stale,
    );
    assert!(
        stale.is_empty(),
        "stale wire snapshots {stale:?}: run `ARCH_SNAPSHOT_WRITE=1 cargo test -p arch-idlgen` and review the diff"
    );
}

/// Compares each file with its snapshot, or writes it when `write` is set.
fn compare(files: Vec<(String, String)>, write: bool, stale: &mut Vec<String>) {
    for (name, text) in files {
        let path = snapshots().join(&name);
        let old = fs::read_to_string(&path)
            .ok()
            .map(|t| t.replace("\r\n", "\n"));
        if old.as_deref() == Some(text.as_str()) {
            continue;
        }
        if write {
            fs::create_dir_all(snapshots()).unwrap();
            fs::write(&path, &text).unwrap();
        } else {
            stale.push(name);
        }
    }
}
