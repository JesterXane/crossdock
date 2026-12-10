//! `orm-gates`: the `orm/` workspace's proof that its gates hold (ORM 1, JAM-958 decision 2). The tests in
//! `tests/gates.rs` run `crossdb-policy`'s gates on the real workspace (it must pass) and on throwaway workspaces that
//! reuse `orm/`'s own root `Cargo.toml`, adding one breach each: a crates.io dependency (rule 12) and an `unsafe`
//! block with no `// SAFETY:` comment (rule 15). Each breach must be refused. The demo `orm-gates-demo` shows the
//! same steps.
#![forbid(unsafe_code)]

use crossdb_policy::scratch::Scratch;
use std::fs;
use std::path::{Path, PathBuf};

/// The `orm/` workspace root.
pub fn orm_root() -> PathBuf {
    crossdb_policy::workspace::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

/// A probe `lib.rs` with no `unsafe`.
pub const CLEAN_LIB: &str = "//! A probe.\n#![forbid(unsafe_code)]\n";

/// A probe `lib.rs` with an `unsafe` block and no `// SAFETY:` comment.
pub const UNJUSTIFIED_LIB: &str =
    "//! A probe.\n\npub fn first(v: &[u8]) -> u8 {\n    unsafe { *v.as_ptr() }\n}\n";

/// The same block with its justification.
pub const JUSTIFIED_LIB: &str = "//! A probe.\n\npub fn first(v: &[u8]) -> u8 {\n    assert!(!v.is_empty());\n    // SAFETY: `v` is not empty, so its first element is in bounds and initialized.\n    unsafe { *v.as_ptr() }\n}\n";

/// The probe manifest's extra text for a crates.io dependency.
pub const REGISTRY_DEPENDENCY: &str = "\n[dependencies]\nserde = \"1.0\"\n";

/// A throwaway copy of `orm/`'s configuration in the temp folder: its real root `Cargo.toml`, an empty stand-in for
/// the `crossdb/` sibling it names in `path-workspaces`, and one member crate `probe` (layer `test`) with the given
/// extra manifest text and `lib.rs`. The workspace is at `path("orm")`; it is deleted when dropped.
pub fn orm_with_probe(label: &str, manifest_extra: &str, lib_rs: &str) -> Scratch {
    let s = Scratch::empty(label).expect("a temp folder");
    let root = fs::read_to_string(orm_root().join("Cargo.toml")).expect("orm/Cargo.toml");
    let members = root
        .lines()
        .find(|l| l.starts_with("members = "))
        .expect("a members line");
    s.write(
        "orm/Cargo.toml",
        &root.replace(members, "members = [\"probe\"]"),
    );
    s.write(
        "orm/Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"probe\"\nversion = \"0.1.0\"\n",
    );
    s.write(
        "orm/probe/Cargo.toml",
        &format!(
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.policy]\nlayer = \"test\"\n{manifest_extra}"
        ),
    );
    s.write("orm/probe/src/lib.rs", lib_rs);
    s.write(
        "crossdb/Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = []\n",
    );
    s.write("crossdb/Cargo.lock", "version = 4\n");
    s
}
