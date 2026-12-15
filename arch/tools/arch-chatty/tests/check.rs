//! `arch-chatty check` end to end, on throwaway repositories, and on this repository.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

const WIRE: &str = "pub struct ShopClient<C> {\n    channel: C,\n}\n\nimpl<C: ::arch_wire::Channel> ShopClient<C> {\n    pub fn new(channel: C) -> ShopClient<C> {\n        ShopClient { channel }\n    }\n\n    pub async fn get_by_sku(&self, ctx: &Ctx, sku: String) -> Item {\n        todo!()\n    }\n\n    /// Batch API (`@batch`): exempt from the chatty-interface check.\n    pub async fn get_many_by_sku(&self, ctx: &Ctx, skus: Vec<String>) -> Items {\n        todo!()\n    }\n}\n";

const CHATTY: &str = "pub async fn prices(c: &ShopClient<Ch>, ctx: &Ctx, skus: Vec<String>) {\n    for sku in skus {\n        let _ = c.get_by_sku(ctx, sku).await;\n    }\n    let _ = c.get_many_by_sku(ctx, vec![]).await;\n}\n";

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, text).expect("write");
}

fn package(name: &str, deps: &str) -> String {
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.policy]\nlayer = \"test\"\n\n[dependencies]\n{deps}"
    )
}

/// A repository whose `arch/` has one wire crate, a crate that uses it and one that does not, both with the same
/// chatty loop.
fn repo(tag: &str, user_src: &str) -> Repo {
    let root = std::env::temp_dir().join(format!("arch-chatty-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    write(
        &root,
        "arch/Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"contracts/*\", \"crates/*\"]\n",
    );
    write(&root, "arch/Cargo.lock", "version = 4\n");
    write(
        &root,
        "arch/contracts/shop-wire/Cargo.toml",
        &package("contract-shop-wire", ""),
    );
    write(&root, "arch/contracts/shop-wire/src/wire.rs", WIRE);
    write(&root, "arch/contracts/shop-wire/src/lib.rs", "mod wire;\n");
    write(
        &root,
        "arch/crates/user/Cargo.toml",
        &package(
            "user",
            "shop = { package = \"contract-shop-wire\", path = \"../../contracts/shop-wire\" }\n",
        ),
    );
    write(&root, "arch/crates/user/src/lib.rs", user_src);
    write(&root, "arch/crates/other/Cargo.toml", &package("other", ""));
    write(&root, "arch/crates/other/src/lib.rs", CHATTY);
    Repo(root)
}

fn run(root: &Path, extra: &[&str]) -> (i32, String) {
    let mut args = vec![
        "check".to_string(),
        "--root".into(),
        root.display().to_string(),
    ];
    args.extend(extra.iter().map(|s| s.to_string()));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = arch_chatty::cli::run(&args, &mut out, &mut err);
    let mut text = String::from_utf8(out).expect("utf-8");
    text.push_str(&String::from_utf8(err).expect("utf-8"));
    (code, text)
}

#[test]
fn a_loop_in_a_crate_that_uses_a_wire_crate_fails() {
    let r = repo("fail", CHATTY);
    let (code, out) = run(&r.0, &["--github"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("FAIL [chatty] arch/crates/user/src/lib.rs:3: chatty call: `get_by_sku` (a generated client method, not @batch) is awaited inside a `for` loop"),
        "{out}"
    );
    assert!(
        out.contains("::error file=arch/crates/user/src/lib.rs,line=3,title=arch-chatty::"),
        "{out}"
    );
    // The crate with no wire dependency, and the @batch call, are not findings.
    assert!(!out.contains("crates/other"), "{out}");
    assert_eq!(out.matches("FAIL").count(), 1, "{out}");
}

#[test]
fn an_allowed_call_passes() {
    let src = CHATTY.replace(
        "        let _ = c.get_by_sku",
        "        // arch-chatty: allow one call per page of a cursor\n        let _ = c.get_by_sku",
    );
    let r = repo("allow", &src);
    let (code, out) = run(&r.0, &[]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("arch-chatty: OK. 1 crates (1 files)"), "{out}");
}

#[test]
fn usage_and_io_errors() {
    assert_eq!(run(Path::new("/nonexistent/arch-chatty"), &[]).0, 2);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        arch_chatty::cli::run(&["scan".into()], &mut out, &mut err),
        2
    );
    assert_eq!(arch_chatty::cli::run(&[], &mut out, &mut err), 2);
}

/// This repository passes, and the check reads PIM's generated methods.
#[test]
fn this_repository_passes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let (summary, findings) = arch_chatty::check(&root).expect("check");
    assert!(findings.is_empty(), "{findings:?}");
    assert!(summary.methods.contains("get_by_sku"));
    assert!(summary.batch.contains("get_many_by_sku"));
    assert!(!summary.methods.contains("get_many_by_sku"));
}
