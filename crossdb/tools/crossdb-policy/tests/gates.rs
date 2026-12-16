//! The gates against the real workspace and against scratch copies of it with one rule broken each.
//!
//! `the_real_workspace_passes_every_gate` is the crate-layering test (the CrossDB counterpart of the .NET
//! `ModuleBoundaryTests`), the std-only test and the SAFETY source scan, run on every `cargo test`.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_policy::scratch::Scratch;
use crossdb_policy::{Report, Rule, check, unsafe_crates};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy() -> Scratch {
    Scratch::copy_of(&workspace_root(), "policy-test").expect("copy the workspace")
}

/// Asserts that the report has exactly one finding, of `rule`, at `file` (and `line`), whose message contains
/// every `needle`.
fn only(report: &Report, rule: Rule, file: &str, line: Option<usize>, needles: &[&str]) {
    assert_eq!(
        report.findings.len(),
        1,
        "expected one finding, got {:#?}",
        report.findings
    );
    let f = &report.findings[0];
    assert_eq!((f.rule, f.file.as_str()), (rule, file), "{f}");
    if line.is_some() {
        assert_eq!(f.line, line, "{f}");
    }
    for needle in needles {
        assert!(f.message.contains(needle), "{needle:?} not in: {f}");
    }
}

fn line_of(scratch: &Scratch, rel: &str, needle: &str) -> usize {
    scratch
        .read(rel)
        .lines()
        .position(|l| l.contains(needle))
        .expect(needle)
        + 1
}

#[test]
fn the_real_workspace_passes_every_gate() {
    let report = check(&workspace_root());
    assert!(report.is_clean(), "{:#?}", report.findings);
    // 37 engine crates (crossdb-lower, DB 37; crossdb-table, DB 18; crossdb-jsonpath, DB 18, removed by JAM-1057
    // decision 25dm), 15 test crates
    // (crossdb-abigen and crossdb-abi-conformance, DB 27), 5 tools and 31 demos (crossdb-mvcc-demo, DB 28;
    // crossdb-plan-demo, DB 46; crossdb-ffi-demo, DB 27; crossdb-exec-demo, DB 41; crossdb-operators-demo, DB 42;
    // crossdb-btree-demo, crossdb-placement-demo, crossdb-demo-shell, crossdb-doc-demo and crossdb-graph-demo, DB 18;
    // crossdb-crossql-e2e-demo, JAM-1057).
    assert_eq!(report.crates, 88);
    assert!(report.source_files >= 41);
}

/// DB 2 (JAM-729) brought the first `unsafe`: CRC32C's hardware path and the OS bindings. DB 4 (JAM-731) added the
/// SIMD kernels, the arena and epoch reclamation in crossdb-prims, and the prims demo, which retires raw pointers as
/// a lock-free structure does. DB 6 (JAM-733) added crossdb-fuzz's coverage-counter scan and its counting allocator.
/// Spike JAM-951's test crate crossdb-ffi-spike shares memory across the C ABI, and DB 27 (JAM-754) gave crossdb-ffi
/// the C ABI's exports, which its demo, crossdb-ffi-demo, and JAM-1057's corpus runner, crossdb-crossql-corpus, call as
/// a C caller would. Every other crate forbids it.
/// Nightly Miri tests exactly this list.
#[test]
fn only_the_platform_bindings_use_unsafe() {
    assert_eq!(
        unsafe_crates(&workspace_root()).unwrap(),
        vec![
            "crossdb-crossql-corpus".to_string(),
            "crossdb-ffi".to_string(),
            "crossdb-ffi-demo".to_string(),
            "crossdb-ffi-spike".to_string(),
            "crossdb-fuzz".to_string(),
            "crossdb-prims".to_string(),
            "crossdb-prims-demo".to_string(),
            "crossdb-sys".to_string()
        ]
    );
}

// ---- std-only (rule 12) ----

#[test]
fn a_registry_dependency_fails() {
    let s = copy();
    s.append(
        "crates/crossdb-diag/Cargo.toml",
        "\n[dependencies]\nserde = \"1.0\"\n",
    );
    let line = line_of(&s, "crates/crossdb-diag/Cargo.toml", "serde");
    only(
        &check(&s.root),
        Rule::StdOnly,
        "crates/crossdb-diag/Cargo.toml",
        Some(line),
        &[
            "[dependencies] serde",
            "registry version \"1.0\"",
            "Rule 12",
            "standard library only",
        ],
    );
}

#[test]
fn a_git_dependency_fails_even_with_a_path() {
    let s = copy();
    s.append(
        "crates/crossdb-page/Cargo.toml",
        "\n[dev-dependencies]\nx = { git = \"https://example.invalid/x\", path = \"../crossdb-sys\" }\n",
    );
    only(
        &check(&s.root),
        Rule::StdOnly,
        "crates/crossdb-page/Cargo.toml",
        None,
        &["[dev-dependencies] x", "'git'"],
    );
}

#[test]
fn a_target_specific_registry_dependency_fails() {
    let s = copy();
    s.append(
        "crates/crossdb-diag/Cargo.toml",
        "\n[target.'cfg(windows)'.dependencies]\nwindows-sys = { version = \"0.59\" }\n",
    );
    only(
        &check(&s.root),
        Rule::StdOnly,
        "crates/crossdb-diag/Cargo.toml",
        None,
        &[
            "[target.'cfg(windows)'.dependencies] windows-sys",
            "no 'path'",
        ],
    );
}

#[test]
fn a_path_dependency_outside_the_workspace_fails() {
    let s = copy();
    s.write("vendor/serde/src/lib.rs", "");
    s.append(
        "crates/crossdb-diag/Cargo.toml",
        "\n[dependencies]\nserde = { path = \"../../vendor/serde\" }\n",
    );
    only(
        &check(&s.root),
        Rule::StdOnly,
        "crates/crossdb-diag/Cargo.toml",
        None,
        &["vendor/serde", "not a member of the workspace"],
    );
}

#[test]
fn a_workspace_dependency_from_a_registry_fails_at_the_root() {
    let s = copy();
    s.append("Cargo.toml", "\n[workspace.dependencies]\nlibc = \"0.2\"\n");
    s.append(
        "crates/crossdb-diag/Cargo.toml",
        "\n[dependencies]\nlibc = { workspace = true }\n",
    );
    only(
        &check(&s.root),
        Rule::StdOnly,
        "Cargo.toml",
        None,
        &["[workspace.dependencies] libc", "\"0.2\""],
    );
}

#[test]
fn an_inherited_dependency_the_root_does_not_define_fails() {
    let s = copy();
    s.append(
        "crates/crossdb-diag/Cargo.toml",
        "\n[dependencies]\nlibc = { workspace = true }\n",
    );
    only(
        &check(&s.root),
        Rule::StdOnly,
        "crates/crossdb-diag/Cargo.toml",
        None,
        &["does not define it"],
    );
}

#[test]
fn a_registry_package_in_cargo_lock_fails() {
    let s = copy();
    s.append(
        "Cargo.lock",
        "\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"00\"\n",
    );
    let line = line_of(&s, "Cargo.lock", "source = \"registry+");
    only(
        &check(&s.root),
        Rule::StdOnly,
        "Cargo.lock",
        Some(line),
        &["serde 1.0.0 from registry+https://github.com/rust-lang/crates.io-index"],
    );
}

#[test]
fn patch_replace_and_registry_configuration_fail() {
    let s = copy();
    s.append(
        "Cargo.toml",
        "\n[patch.crates-io]\nserde = { path = \"x\" }\n",
    );
    s.append(
        ".cargo/config.toml",
        "\n[source.crates-io]\nreplace-with = \"mirror\"\n",
    );
    let report = check(&s.root);
    let files: Vec<&str> = report
        .of(Rule::StdOnly)
        .iter()
        .map(|f| f.file.as_str())
        .collect();
    assert_eq!(
        files,
        vec!["Cargo.toml", ".cargo/config.toml"],
        "{:#?}",
        report.findings
    );
    assert_eq!(report.findings.len(), 2);
}

#[test]
fn a_missing_lock_file_fails() {
    let s = copy();
    s.remove("Cargo.lock");
    only(
        &check(&s.root),
        Rule::Manifest,
        "Cargo.lock",
        None,
        &["is missing"],
    );
}

// ---- crate layering ----

#[test]
fn a_lower_layer_depending_on_a_higher_one_fails() {
    let s = copy();
    s.replace(
        "crates/crossdb-access/Cargo.toml",
        "\n[dependencies]\n",
        "\n[dependencies]\ncrossdb-exec = { path = \"../crossdb-exec\" }\n",
    );
    let line = line_of(&s, "crates/crossdb-access/Cargo.toml", "crossdb-exec");
    only(
        &check(&s.root),
        Rule::Layering,
        "crates/crossdb-access/Cargo.toml",
        Some(line),
        &[
            "crossdb-access (storage, layer 1) depends on crossdb-exec (query, layer 4) in [dependencies]",
            "platform < storage < transactions",
        ],
    );
}

#[test]
fn same_and_lower_layer_dependencies_pass() {
    let s = copy();
    s.append(
        "crates/crossdb-tls/Cargo.toml",
        "\n[dependencies]\ncrossdb-crypto = { path = \"../crossdb-crypto\" }\n",
    );
    s.append(
        "crates/crossdb-server/Cargo.toml",
        "\n[dependencies]\ncrossdb-wire = { path = \"../crossdb-wire\" }\ncrossdb-sys = { path = \"../crossdb-sys\" }\n",
    );
    s.append(
        "testing/crossdb-sim/Cargo.toml",
        "\n[dependencies]\ncrossdb-server = { path = \"../../crates/crossdb-server\" }\n",
    );
    let report = check(&s.root);
    assert!(report.is_clean(), "{:#?}", report.findings);
}

#[test]
fn a_dev_dependency_on_a_higher_engine_layer_also_fails() {
    let s = copy();
    s.append(
        "crates/crossdb-sys/Cargo.toml",
        "\n[dev-dependencies]\ncrossdb-exec = { path = \"../crossdb-exec\" }\n",
    );
    only(
        &check(&s.root),
        Rule::Layering,
        "crates/crossdb-sys/Cargo.toml",
        None,
        &[
            "crossdb-sys (platform, layer 0) depends on crossdb-exec (query, layer 4) in [dev-dependencies]",
        ],
    );
}

/// An engine crate may use a test crate in its own tests (DB 6: the property helper), but never ship with one.
#[test]
fn a_test_crate_is_allowed_as_a_dev_dependency_only() {
    let s = copy();
    s.append(
        "crates/crossdb-sys/Cargo.toml",
        "\n[dev-dependencies]\ncrossdb-sim = { path = \"../../testing/crossdb-sim\" }\n",
    );
    s.append(
        "crates/crossdb-page/Cargo.toml",
        "\n[target.'cfg(unix)'.dev-dependencies]\ncrossdb-sim = { path = \"../../testing/crossdb-sim\" }\n",
    );
    let report = check(&s.root);
    assert!(report.is_clean(), "{:#?}", report.findings);

    s.replace(
        "crates/crossdb-access/Cargo.toml",
        "\n[dependencies]\n",
        "\n[dependencies]\ncrossdb-sim = { path = \"../../testing/crossdb-sim\" }\n",
    );
    only(
        &check(&s.root),
        Rule::Layering,
        "crates/crossdb-access/Cargo.toml",
        None,
        &[
            "crossdb-access (storage, layer 1) depends on crossdb-sim (test) in [dependencies]",
            "on test crates only under [dev-dependencies]",
        ],
    );
}

#[test]
fn engine_crates_cannot_use_tools_and_tools_cannot_use_the_engine() {
    let s = copy();
    s.append(
        "crates/crossdb-cli/Cargo.toml",
        "\n[dependencies]\ncrossdb-policy = { path = \"../../tools/crossdb-policy\" }\n",
    );
    s.append(
        "tools/crossdb-testreport/Cargo.toml",
        "\n[dependencies]\ncrossdb-sys = { path = \"../../crates/crossdb-sys\" }\n",
    );
    let report = check(&s.root);
    let got: Vec<&str> = report
        .of(Rule::Layering)
        .iter()
        .map(|f| f.file.as_str())
        .collect();
    assert_eq!(
        got,
        vec![
            "crates/crossdb-cli/Cargo.toml",
            "tools/crossdb-testreport/Cargo.toml"
        ]
    );
    assert!(
        report.findings[1].message.contains("never on the engine"),
        "{}",
        report.findings[1]
    );
}

#[test]
fn a_layer_violation_through_workspace_dependencies_fails() {
    let s = copy();
    s.append(
        "Cargo.toml",
        "\n[workspace.dependencies]\ncrossdb-raft = { path = \"crates/crossdb-raft\" }\n",
    );
    s.replace(
        "crates/crossdb-access/Cargo.toml",
        "\n[dependencies]\n",
        "\n[dependencies]\ncrossdb-raft = { workspace = true }\n",
    );
    only(
        &check(&s.root),
        Rule::Layering,
        "crates/crossdb-access/Cargo.toml",
        None,
        &["depends on crossdb-raft (distribution, layer 6)"],
    );
}

#[test]
fn a_missing_or_unknown_layer_fails() {
    let s = copy();
    s.replace(
        "crates/crossdb-io/Cargo.toml",
        "\n[package.metadata.crossdb]\nlayer = \"platform\"\n",
        "\n",
    );
    s.replace(
        "crates/crossdb-ir/Cargo.toml",
        "layer = \"query\"",
        "layer = \"middleware\"",
    );
    let report = check(&s.root);
    let got: Vec<(&str, bool)> = report
        .of(Rule::Layering)
        .iter()
        .map(|f| {
            (
                f.file.as_str(),
                f.message.contains("unknown layer \"middleware\""),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("crates/crossdb-io/Cargo.toml", false),
            ("crates/crossdb-ir/Cargo.toml", true)
        ]
    );
    assert!(report.findings[0].message.contains("declares no layer"));
}

// ---- unsafe (rule 15) ----

#[test]
fn an_unsafe_block_without_safety_fails() {
    let s = copy();
    s.write(
        "crates/crossdb-page/src/lib.rs",
        "//! Page.\n\npub fn first(v: &[u8]) -> u8 {\n    unsafe { *v.as_ptr() }\n}\n",
    );
    only(
        &check(&s.root),
        Rule::Safety,
        "crates/crossdb-page/src/lib.rs",
        Some(4),
        &["an `unsafe` block has no `// SAFETY:` comment", "Rule 15"],
    );
}

#[test]
fn a_justified_unsafe_block_passes_and_is_listed_for_miri() {
    let s = copy();
    s.write(
        "crates/crossdb-page/src/lib.rs",
        "//! Page.\n\npub fn first(v: &[u8]) -> u8 {\n    assert!(!v.is_empty());\n    // SAFETY: `v` is not empty, so its pointer is valid for one read.\n    unsafe { *v.as_ptr() }\n}\n",
    );
    let report = check(&s.root);
    assert!(report.is_clean(), "{:#?}", report.findings);
    assert_eq!(
        unsafe_crates(&s.root).unwrap(),
        vec![
            "crossdb-crossql-corpus".to_string(),
            "crossdb-ffi".to_string(),
            "crossdb-ffi-demo".to_string(),
            "crossdb-ffi-spike".to_string(),
            "crossdb-fuzz".to_string(),
            "crossdb-page".to_string(),
            "crossdb-prims".to_string(),
            "crossdb-prims-demo".to_string(),
            "crossdb-sys".to_string()
        ]
    );
}

#[test]
fn a_crate_without_unsafe_must_forbid_it() {
    let s = copy();
    s.replace(
        "crates/crossdb-cli/src/main.rs",
        "#![forbid(unsafe_code)]\n",
        "",
    );
    only(
        &check(&s.root),
        Rule::Safety,
        "crates/crossdb-cli/src/main.rs",
        Some(1),
        &["#![forbid(unsafe_code)]"],
    );
}

#[test]
fn integration_test_roots_are_checked_too() {
    let s = copy();
    s.write(
        "crates/crossdb-wal/tests/smoke.rs",
        "#[test]\nfn smoke() {}\n",
    );
    only(
        &check(&s.root),
        Rule::Safety,
        "crates/crossdb-wal/tests/smoke.rs",
        Some(1),
        &["crossdb-wal has no `unsafe` code"],
    );
}

// ---- workspace shape ----

#[test]
fn a_crate_outside_the_workspace_members_fails() {
    let s = copy();
    s.write("extras/sneaky/Cargo.toml", "[package]\nname = \"sneaky\"\n");
    only(
        &check(&s.root),
        Rule::Manifest,
        "extras/sneaky/Cargo.toml",
        None,
        &["is not a workspace member"],
    );
}

#[test]
fn a_manifest_the_reader_cannot_parse_fails_closed() {
    let s = copy();
    s.append(
        "crates/crossdb-lock/Cargo.toml",
        "\n[package.metadata.other]\nwhen = 1979-05-27\n",
    );
    only(
        &check(&s.root),
        Rule::Manifest,
        "crates/crossdb-lock/Cargo.toml",
        None,
        &["cannot be parsed", "fails closed"],
    );
}

// ---- command line ----

fn run(args: &[&str]) -> (i32, String, String) {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = crossdb_policy::cli::run(&args, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn the_cli_reports_ok_findings_and_annotations() {
    let root = workspace_root();
    let (code, out, _) = run(&["check", "--root", root.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.starts_with("crossdb-policy: OK. 88 crates"), "{out}");

    let s = copy();
    s.append(
        "crates/crossdb-diag/Cargo.toml",
        "\n[dependencies]\nserde = \"1.0\"\n",
    );
    let (code, out, _) = run(&[
        "check",
        "--root",
        s.root.to_str().unwrap(),
        "--github",
        "crossdb/",
    ]);
    assert_eq!(code, 1);
    assert!(
        out.contains("FAIL [std-only] crates/crossdb-diag/Cargo.toml:"),
        "{out}"
    );
    assert!(
        out.contains("::error file=crossdb/crates/crossdb-diag/Cargo.toml,line="),
        "{out}"
    );
    assert!(out.contains("crossdb-policy: 1 finding(s)"), "{out}");
}

/// Decision AL (DB 6): `formats` accepts a pending fuzz target and lists it; `formats --release` fails on it.
#[test]
fn the_release_flag_fails_on_a_pending_format() {
    // The format gate reads the wiki beside the workspace, so the scratch holds both: crossdb/ and docs/wiki/.
    let s = Scratch::empty("policy-release").expect("scratch");
    s.copy_into(&workspace_root(), "crossdb")
        .expect("copy the workspace");
    s.copy_into(&workspace_root().join("../docs/wiki"), "docs/wiki")
        .expect("copy the wiki");
    let line = line_of(&s, "crossdb/formats.txt", "crc32c 1 ");
    // Formats already pending in the real registry (for example crossql-corpus/1 until JAM-1003), plus crc32c/1.
    let pending = s
        .read("crossdb/formats.txt")
        .lines()
        .filter(|l| !l.starts_with('#') && l.contains(" pending:JAM-"))
        .count()
        + 1;
    s.replace(
        "crossdb/formats.txt",
        "crates/crossdb-prims/src/crc32c.rs hashes
",
        "crates/crossdb-prims/src/crc32c.rs pending:JAM-976
",
    );
    let ws = s.path("crossdb");
    let ws = ws.to_str().unwrap();

    let (code, out, _) = run(&["formats", "--root", ws, "--github", "crossdb/"]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(&format!(
            "PENDING crc32c/1 fuzz target: JAM-976 (formats.txt:{line};"
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!("::warning file=crossdb/formats.txt,line={line},")),
        "{out}"
    );
    assert!(
        out.contains(&format!("{pending} fuzz target(s) pending.")),
        "{out}"
    );

    let (code, out, _) = run(&["formats", "--root", ws, "--release"]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "FAIL [fuzz] formats.txt:{line}: crc32c/1: fuzz target pending (JAM-976)."
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "crossdb-policy formats: {pending} finding(s), release gate."
        )),
        "{out}"
    );
    assert!(!out.contains("PENDING"), "{out}");

    // The real workspace: its release gate passes when nothing is pending, and otherwise fails on pending targets
    // only.
    let root = workspace_root();
    let (code, out, _) = run(&["formats", "--root", root.to_str().unwrap(), "--release"]);
    if pending == 1 {
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("release gate: no fuzz target pending."),
            "{out}"
        );
    } else {
        assert_eq!(code, 1, "{out}");
        let fails: Vec<&str> = out.lines().filter(|l| l.starts_with("FAIL")).collect();
        assert_eq!(fails.len(), pending - 1, "{out}");
        assert!(
            fails
                .iter()
                .all(|l| l.contains("fuzz target pending (JAM-")),
            "{out}"
        );
    }
}

#[test]
fn the_cli_lists_unsafe_crates_and_rejects_bad_usage() {
    let root = workspace_root();
    assert_eq!(
        run(&["unsafe-crates", "--root", root.to_str().unwrap()]),
        (
            0,
            "crossdb-crossql-corpus
crossdb-ffi
crossdb-ffi-demo
crossdb-ffi-spike
crossdb-fuzz
crossdb-prims
crossdb-prims-demo
crossdb-sys
"
            .to_string(),
            String::new()
        )
    );
    assert_eq!(run(&[]).0, 2);
    assert_eq!(run(&["frobnicate"]).0, 2);
    assert_eq!(run(&["check", "--bogus", "x"]).0, 2);
    assert_eq!(run(&["unsafe-crates", "--github", "x"]).0, 2);
}
