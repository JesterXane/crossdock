//! `orm-gates`: the `orm/` workspace's proof that its gates hold (ORM 1, JAM-958 decision 2). The tests in
//! `tests/gates.rs` run `crossdb-policy`'s gates on the real workspace (it must pass) and on throwaway workspaces that
//! reuse `orm/`'s own root `Cargo.toml`, adding one breach each: a crates.io dependency (rule 12) and an `unsafe`
//! block with no `// SAFETY:` comment (rule 15). Each breach must be refused.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

/// The `orm/` workspace root.
pub fn orm_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
