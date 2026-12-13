//! The wire code generated from the rpc/v1 golden contracts (`sample.cxi`, `kernel.cxi`), kept in `snapshots/wire/`
//! (decision 32). `ARCH_SNAPSHOT_WRITE=1 cargo test -p arch-idlgen` rewrites them for review. `testing/arch-wire-compile`
//! compiles them and runs every rpc/v1 golden file through them.
//!
//! Each package has its contract code (`<pkg>.contract.rs`, which the compile crates need) and its Rust wire package's
//! three files (`<pkg>.wire.Cargo.toml`, `<pkg>.wire.lib.rs`, `<pkg>.wire.rs`); then its C# contract code
//! (`<pkg>.contract.cs`, which `tests/Crossdock.Rpc.Tests` compiles) and its C# wire package's three files
//! (`<pkg>.wire.csproj`, `<pkg>.wire.service.cxd`, `<pkg>.wire.cs`).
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
        let files = [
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
    assert!(
        stale.is_empty(),
        "stale wire snapshots {stale:?}: run `ARCH_SNAPSHOT_WRITE=1 cargo test -p arch-idlgen` and review the diff"
    );
}
