//! The ARCH 7a visual demo (JAM-1031): the golden sample package written in the contract IDL, generated into C# and
//! Rust that are byte-identical to the golden files, both compiled and tested, then a broken `.cxi` and a hand-edited
//! generated file each caught by `arch-idlgen check`.
//!
//! ```text
//! cd arch && cargo run -q -p arch-idlgen-demo -- [all|idl|generate|compile|broken|hand-edit]
//! ```
//!
//! Every step works in temporary folders; the repository is never changed. A step exits 0 when the tools did what
//! the step expects, so the recording's exit code proves the demo.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crossdb_policy::scratch::Scratch;

const STEPS: [&str; 5] = ["idl", "generate", "compile", "broken", "hand-edit"];

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_else(|| "all".to_string());
    let steps: Vec<&str> = if arg == "all" {
        STEPS.to_vec()
    } else if let Some(s) = STEPS.iter().find(|s| **s == arg) {
        vec![*s]
    } else {
        eprintln!("usage: arch-idlgen-demo [all|{}]", STEPS.join("|"));
        std::process::exit(2);
    };
    let mut ok = true;
    for s in steps {
        ok &= step(s);
    }
    std::process::exit(if ok { 0 } else { 1 });
}

/// The repository root.
fn repo() -> PathBuf {
    crossdb_policy::workspace::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
}

/// The golden directory of format 1.
fn golden() -> PathBuf {
    repo().join("arch/crates/arch-idl/golden/idl/v1")
}

fn title(t: &str) {
    println!("\n\x1b[1m== {t}\x1b[0m");
}

fn note(t: &str) {
    println!("\x1b[2m{t}\x1b[0m");
}

fn idlgen(args: &[&str]) -> i32 {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    arch_idlgen::cli::run(&args, &mut std::io::stdout(), &mut std::io::stderr())
}

/// Prints the lines of `text` from the one starting with `from` through the first line after it that is exactly
/// `to`.
fn excerpt(text: &str, from: &str, to: &str) {
    let mut on = false;
    for l in text.lines() {
        if l.starts_with(from) {
            on = true;
        }
        if on {
            println!("  {l}");
            if l == to {
                return;
            }
        }
    }
}

/// The golden packages the demo uses: the sample, the package it builds on, and the golden Kernel.
const PACKAGES: [&str; 3] = ["sample", "sample_base", "kernel"];

/// Writes the golden packages into `dir` under `prefix`, with a `kernel.changes` for the golden Kernel's version, as
/// `arch-idlgen check` requires (ARCH 2).
fn write_packages(dir: &Scratch, prefix: &str) {
    for p in PACKAGES {
        dir.write(
            &format!("{prefix}{p}.cxi"),
            &fs::read_to_string(golden().join(format!("{p}.cxi"))).expect("golden file"),
        );
    }
    let kernel = arch_idl::read_case(&golden(), "kernel").expect("golden kernel");
    dir.write(
        &format!("{prefix}kernel.changes"),
        &format!(
            "## {} (2026-12-11)\n\nThe golden Kernel.\n",
            kernel.files[0].version_text()
        ),
    );
}

/// A scratch repository root and, beside it, a contracts folder holding the golden packages. The contracts folder is
/// outside the root, so the generated headers name `sample.cxi` as the golden files do.
fn sample_folders() -> (Scratch, Scratch) {
    let root = Scratch::empty("idlgen-demo-root").expect("scratch folder");
    let contracts = Scratch::empty("idlgen-demo-contracts").expect("scratch folder");
    write_packages(&contracts, "");
    (root, contracts)
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn step(name: &str) -> bool {
    match name {
        "idl" => {
            title(
                "1. A contract package in the IDL: sample_base.cxi, and part of sample.cxi, which uses it",
            );
            print!(
                "{}",
                fs::read_to_string(golden().join("sample_base.cxi")).unwrap()
            );
            println!();
            let sample = fs::read_to_string(golden().join("sample.cxi")).unwrap();
            excerpt(&sample, "/// Composite types", "}");
            println!();
            excerpt(&sample, "/// Reads items.", "}");
            true
        }
        "generate" => {
            title(
                "2. arch-idlgen generate: three packages, nine files each (six contract files, three wire files)",
            );
            let (root, contracts) = sample_folders();
            let code = idlgen(&[
                "generate",
                "--root",
                &s(&root.root),
                "--contracts",
                &s(&contracts.root),
            ]);
            let cs = root.read("src/Crossdock.Sample.Contracts/Sample.g.cs");
            let rs = root.read("arch/contracts/sample/src/contract.rs");
            note(
                "\nC#, src/Crossdock.Sample.Contracts/Sample.g.cs (field 2 is written before field 1 in the IDL):",
            );
            excerpt(
                &cs,
                "public sealed record Item(",
                "    [property: global::Crossdock.Kernel.ContractField(2)] string Sku,",
            );
            note("\nRust, arch/contracts/sample/src/contract.rs (`type` is a Rust keyword):");
            excerpt(&rs, "pub struct Item {", "}");
            // Each generated file equals its golden file.
            let mut same = 0;
            let mut total = 0;
            for name in PACKAGES {
                let m = &arch_idl::read_case(&golden(), name).unwrap();
                let outputs = arch_idlgen::package_outputs(m, &m.files[0], &format!("{name}.cxi"));
                for (o, (_, suffix)) in outputs.iter().zip(arch_idlgen::KINDS) {
                    total += 1;
                    let written = root.read(&o.path);
                    let golden = fs::read_to_string(golden().join(format!("{name}{suffix}")))
                        .unwrap()
                        .replace("\r\n", "\n");
                    if written == golden {
                        same += 1;
                    }
                }
            }
            println!(
                "\n{same} of {total} generated files are byte-identical to the golden files in arch/crates/arch-idl/golden/idl/v1/."
            );
            code == 0 && same == total && total == 18
        }
        "compile" => {
            title("3. The golden C# and Rust compile, and their tests use every generated type");
            note("$ cargo test -q -p arch-idl-compile");
            let cargo = Command::new("cargo")
                .args(["test", "-q", "-p", "arch-idl-compile"])
                .current_dir(repo().join("arch"))
                .status()
                .is_ok_and(|s| s.success());
            note("\n$ dotnet test tests/Crossdock.ContractIdl.Tests");
            let dotnet = Command::new("dotnet")
                .args([
                    "test",
                    "tests/Crossdock.ContractIdl.Tests",
                    "--nologo",
                    "-v",
                    "q",
                ])
                .current_dir(repo())
                // The terminal logger redraws its lines in a terminal; plain lines record cleanly.
                .env("MSBUILDTERMINALLOGGER", "off")
                .status()
                .is_ok_and(|s| s.success());
            cargo && dotnet
        }
        "broken" => {
            title(
                "4. A broken .cxi: field `ratings` reuses number 8, which `children` already has",
            );
            let root = Scratch::empty("idlgen-demo-broken").expect("scratch folder");
            write_packages(&root, "contracts/");
            root.replace(
                "contracts/sample.cxi",
                "  9: ratings: list<int32?>;",
                "  8: ratings: list<int32?>;",
            );
            note("  8: children: list<Item>;\n  8: ratings: list<int32?>;");
            idlgen(&["check", "--root", &s(&root.root)]) == 1
        }
        "hand-edit" => {
            title("5. A generated file edited by hand, then regenerated");
            let (root, contracts) = sample_folders();
            let args = ["--root", &s(&root.root), "--contracts", &s(&contracts.root)];
            let quiet = |cmd: &str| {
                let mut a = vec![cmd.to_string()];
                a.extend(args.iter().map(|x| x.to_string()));
                arch_idlgen::cli::run(&a, &mut std::io::sink(), &mut std::io::sink())
            };
            let generated = quiet("generate") == 0 && quiet("snapshot") == 0;
            root.replace(
                "arch/contracts/sample/src/contract.rs",
                "    pub sku: ::std::string::String,\n",
                "    pub sku: ::std::string::String,\n    pub note: ::std::string::String,\n",
            );
            note(
                "Added `pub note: String` to struct Item in arch/contracts/sample/src/contract.rs.",
            );
            let mut check = vec!["check"];
            check.extend(args);
            let failed = idlgen(&check) == 1;
            note("\n$ arch-idlgen generate, then check again:");
            let mut gen_args = vec!["generate"];
            gen_args.extend(args);
            let regenerated = idlgen(&gen_args) == 0;
            let passed = idlgen(&check) == 0;
            generated && failed && regenerated && passed
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    /// Every step but `compile`, which runs cargo and dotnet themselves.
    #[test]
    fn every_step_behaves_as_shown() {
        for s in super::STEPS.iter().filter(|s| **s != "compile") {
            assert!(super::step(s), "step {s}");
        }
    }
}
