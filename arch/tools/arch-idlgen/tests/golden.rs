//! Rule 14: the generated code of every valid golden file of format 1 (`arch/crates/arch-idl/golden/idl/v1/`) and
//! format 2 (`v2/`, streams, ARCH 7) and format 3 (`v3/`, `@batch`, ARCH 8). For each
//! `<name>.cxi` with a `.model` file, the generator's six files must equal `<name>.csproj`, `<name>.service.cxd`,
//! `<name>.cs`, `<name>.Cargo.toml`, `<name>.lib.rs` and `<name>.rs`. The C# and Rust of `sample` and `sample_base`
//! are compiled by `tests/Crossdock.ContractIdl.Tests` and `arch/testing/arch-idl-compile`.
//!
//! `ARCH_GOLDEN_WRITE=1` writes a missing expected file from the current generator (never overwrites one), for a
//! human to review before committing.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    version_dir(1)
}

fn version_dir(v: u32) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../crates/arch-idl/golden/idl/v{v}"))
}

fn valid_cases(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".model").map(str::to_string))
        .collect();
    names.sort();
    names
}

#[test]
fn every_valid_golden_file_generates_its_golden_code() {
    check_generated(&dir(), 6);
}

#[test]
fn every_valid_format_2_golden_file_generates_its_golden_code() {
    check_generated(&version_dir(2), 3);
}

#[test]
fn every_valid_format_3_golden_file_generates_its_golden_code() {
    check_generated(&version_dir(3), 2);
}

fn check_generated(dir: &Path, at_least: usize) {
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let names = valid_cases(dir);
    assert!(names.len() >= at_least, "{names:?}");
    for name in &names {
        let model = arch_idl::read_case(dir, name).unwrap_or_else(|e| panic!("{name}: {e}"));
        let outputs = arch_idlgen::package_outputs(&model, &model.files[0], &format!("{name}.cxi"));
        assert_eq!(outputs.len(), arch_idlgen::KINDS.len());
        for (o, (kind, suffix)) in outputs.iter().zip(arch_idlgen::KINDS) {
            let path = dir.join(format!("{name}{suffix}"));
            if !path.exists() && write {
                fs::write(&path, &o.text).unwrap();
                continue;
            }
            let expected = fs::read_to_string(&path)
                .unwrap_or_else(|e| {
                    panic!("{name}: the {kind} golden file {}: {e}", path.display())
                })
                .replace("\r\n", "\n");
            assert_eq!(o.text, expected, "{name}: {kind} ({})", o.path);
        }
    }
}

#[test]
fn crlf_and_lf_copies_of_the_sample_generate_the_same_code() {
    let lf = arch_idl::read_case(&dir(), "sample").unwrap();
    let crlf = arch_idl::read_case(&dir(), "sample-crlf").unwrap();
    assert_eq!(
        arch_idlgen::package_outputs(&lf, &lf.files[0], "x.cxi"),
        arch_idlgen::package_outputs(&crlf, &crlf.files[0], "x.cxi")
    );
}

/// A scratch repository with `contracts/sample.cxi`, `contracts/sample_base.cxi`, `contracts/kernel.cxi` and a
/// `contracts/kernel.changes` for the golden Kernel's version.
fn scratch(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("arch-idlgen-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("contracts")).unwrap();
    for f in ["sample.cxi", "sample_base.cxi", "kernel.cxi"] {
        fs::copy(dir().join(f), root.join("contracts").join(f)).unwrap();
    }
    let kernel = arch_idl::read_case(&dir(), "kernel").unwrap();
    let version = kernel.files[0].version_text();
    fs::write(
        root.join("contracts/kernel.changes"),
        format!("## {version} (2026-12-11)\n\nThe golden Kernel.\n"),
    )
    .unwrap();
    root
}

fn run(args: &[&str]) -> (i32, String) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = arch_idlgen::cli::run(&args, &mut out, &mut err);
    (
        code,
        String::from_utf8_lossy(&out).into_owned() + &String::from_utf8_lossy(&err),
    )
}

#[test]
fn generate_then_check_passes_and_a_hand_edit_or_a_removed_package_fails() {
    let root = scratch("cli");
    let r = root.to_str().unwrap();
    assert_eq!(run(&["check", "--root", r]).0, 1, "nothing generated yet");
    let (code, out) = run(&["generate", "--root", r]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("3 package(s), 36 file(s) written"), "{out}");
    let (code, out) = run(&["check", "--root", r]);
    assert_eq!(code, 1, "no snapshots yet: {out}");
    assert!(
        out.contains("package `sample` has no snapshot contracts/sample.api"),
        "{out}"
    );
    let (code, out) = run(&["snapshot", "--root", r]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("3 snapshot(s) written, 0 unchanged, 0 refused"),
        "{out}"
    );
    let (code, out) = run(&["check", "--root", r]);
    assert_eq!(code, 0, "{out}");
    // A package's C# reflection snapshot, contracts/<package>.cs.api, belongs to the .NET test, not to check.
    fs::write(root.join("contracts/sample.cs.api"), "version 1.0.0\n").unwrap();
    let (code, out) = run(&["check", "--root", r]);
    assert_eq!(code, 0, "{out}");
    // The header names the source relative to the root.
    let cs = fs::read_to_string(root.join("src/Crossdock.Sample.Contracts/Sample.g.cs")).unwrap();
    assert!(cs.contains("from contracts/sample.cxi"), "{cs}");
    // A second run writes nothing.
    assert!(
        run(&["generate", "--root", r])
            .1
            .contains("0 file(s) written, 36 unchanged")
    );
    // CRLF in a checkout is not a difference.
    let lib = root.join("arch/contracts/sample/src/lib.rs");
    let crlf = fs::read_to_string(&lib).unwrap().replace('\n', "\r\n");
    fs::write(&lib, crlf).unwrap();
    assert_eq!(run(&["check", "--root", r]).0, 0);
    // A hand edit fails the check.
    let rs = root.join("arch/contracts/sample/src/contract.rs");
    let edited = fs::read_to_string(&rs).unwrap() + "// edited by hand\n";
    fs::write(&rs, edited).unwrap();
    let (code, out) = run(&["check", "--root", r, "--github"]);
    assert_eq!(code, 1);
    assert!(
        out.contains("arch/contracts/sample/src/contract.rs: differs"),
        "{out}"
    );
    assert!(
        out.contains("::error file=arch/contracts/sample/src/contract.rs::"),
        "{out}"
    );
    run(&["generate", "--root", r]);
    // Removing a package leaves stale files that check reports.
    fs::remove_file(root.join("contracts/sample.cxi")).unwrap();
    let (code, out) = run(&["check", "--root", r]);
    assert_eq!(code, 1);
    assert!(out.contains("src/Crossdock.Sample.Contracts/Sample.g.cs: generated from a package that no longer exists"), "{out}");
    assert!(
        out.contains("the snapshot contracts/sample.api has no package"),
        "{out}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_idl_error_is_reported_with_its_file_and_position() {
    let root = scratch("err");
    fs::write(
        root.join("contracts/sample_base.cxi"),
        "@owner(team: \"crossdock-core\")\npackage sample_base 1.0.0;\n\nrecord Money {\n  1: amount: text;\n  1: code: text;\n}\n\nrecord Page<T> {\n  1: items: list<T>;\n}\n",
    )
    .unwrap();
    let (code, out) = run(&["check", "--root", root.to_str().unwrap(), "--github"]);
    assert_eq!(code, 1);
    assert!(
        out.contains("arch-idlgen: contracts/sample_base.cxi:6:3: duplicate-number:"),
        "{out}"
    );
    assert!(
        out.contains("::error file=contracts/sample_base.cxi,line=6,col=3::duplicate-number:"),
        "{out}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn check_and_snapshot_hold_each_change_to_its_version_bump() {
    let root = scratch("bump");
    let r = root.to_str().unwrap();
    run(&["generate", "--root", r]);
    assert_eq!(run(&["snapshot", "--root", r]).0, 0);
    let path = root.join("contracts/sample_base.cxi");
    let base = fs::read_to_string(&path).unwrap();
    let version = arch_idl::parse(base.as_bytes()).unwrap().version;
    let [a, b, c]: [u64; 3] = version.map(|n| n.value().unwrap());
    let edit = |from: &str, to: &str, v: [u64; 3]| {
        assert!(base.contains(from), "{from}");
        let text = base.replacen(from, to, 1).replacen(
            &format!("{a}.{b}.{c};"),
            &format!("{}.{}.{};", v[0], v[1], v[2]),
            1,
        );
        fs::write(&path, text).unwrap();
        run(&["generate", "--root", r]);
        run(&["check", "--root", r])
    };
    let record = "record Money {";
    let added = "record Extra {\n  1: x: int32;\n}\n\nrecord Money {";
    // A new record without a bump fails, naming the bump and the change.
    let (code, out) = edit(record, added, [a, b, c]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains(&format!(
            "need a minor bump to {a}.{}.0: `Extra` was added",
            b + 1
        )),
        "{out}"
    );
    // The snapshot refuses it too, and leaves the old snapshot.
    let before = fs::read_to_string(root.join("contracts/sample_base.api")).unwrap();
    let (code, out) = run(&["snapshot", "--root", r]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("refused: package `sample_base`"), "{out}");
    assert_eq!(
        fs::read_to_string(root.join("contracts/sample_base.api")).unwrap(),
        before
    );
    // A major bump is not the one a minor change needs.
    assert_eq!(edit(record, added, [a + 1, 0, 0]).0, 1);
    // The minor bump passes, and snapshot then records it.
    let (code, out) = edit(record, added, [a, b + 1, 0]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(run(&["snapshot", "--root", r]).0, 0);
    assert!(
        fs::read_to_string(root.join("contracts/sample_base.api"))
            .unwrap()
            .contains("record Extra {")
    );
    // A version bumped with no change fails.
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replacen(
            &format!("{a}.{}.0;", b + 1),
            &format!("{a}.{}.1;", b + 1),
            1,
        ),
    )
    .unwrap();
    run(&["generate", "--root", r]);
    let (code, out) = run(&["check", "--root", r]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("nothing changed since its snapshot"), "{out}");
    // The Kernel's change log must have a block for the Kernel's version.
    fs::write(
        root.join("contracts/kernel.changes"),
        "## 0.0.1 (2026-12-11)\n\nOld.\n",
    )
    .unwrap();
    let (_, out) = run(&["check", "--root", r]);
    assert!(
        out.contains("contracts/kernel.changes: has no block for the Kernel's version"),
        "{out}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(run(&[]).0, 2);
    assert_eq!(run(&["build"]).0, 2);
    assert_eq!(run(&["check", "--bogus"]).0, 2);
    assert_eq!(run(&["snapshot", "--out", "x"]).0, 2);
    assert_eq!(run(&["snapshot", "--github"]).0, 2);
}
