//! Rule 14: the generated code of every valid format-1 golden file (`arch/crates/arch-idl/golden/idl/v1/`). For each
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
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/arch-idl/golden/idl/v1")
}

fn valid_cases() -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir())
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".model").map(str::to_string))
        .collect();
    names.sort();
    names
}

#[test]
fn every_valid_golden_file_generates_its_golden_code() {
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let names = valid_cases();
    assert!(names.len() >= 6, "{names:?}");
    for name in &names {
        let model = arch_idl::read_case(&dir(), name).unwrap_or_else(|e| panic!("{name}: {e}"));
        let outputs = arch_idlgen::package_outputs(&model, &model.files[0], &format!("{name}.cxi"));
        assert_eq!(outputs.len(), arch_idlgen::KINDS.len());
        for (o, (kind, suffix)) in outputs.iter().zip(arch_idlgen::KINDS) {
            let path = dir().join(format!("{name}{suffix}"));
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

/// A scratch repository with `contracts/sample.cxi` and `contracts/sample_base.cxi`.
fn scratch(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("arch-idlgen-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("contracts")).unwrap();
    for f in ["sample.cxi", "sample_base.cxi"] {
        fs::copy(dir().join(f), root.join("contracts").join(f)).unwrap();
    }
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
    assert!(out.contains("2 package(s), 12 file(s) written"), "{out}");
    let (code, out) = run(&["check", "--root", r]);
    assert_eq!(code, 0, "{out}");
    // The header names the source relative to the root.
    let cs = fs::read_to_string(root.join("src/Crossdock.Sample.Contracts/Sample.g.cs")).unwrap();
    assert!(cs.contains("from contracts/sample.cxi"), "{cs}");
    // A second run writes nothing.
    assert!(
        run(&["generate", "--root", r])
            .1
            .contains("0 file(s) written, 12 unchanged")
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
fn usage_errors_exit_2() {
    assert_eq!(run(&[]).0, 2);
    assert_eq!(run(&["build"]).0, 2);
    assert_eq!(run(&["check", "--bogus"]).0, 2);
}
