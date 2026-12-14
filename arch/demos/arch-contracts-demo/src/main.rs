//! The ARCH 2 visual demo (JAM-669, decision 23): per-context contract packages and the Kernel.
//!
//! 1. `arch-idlgen generate` builds the Kernel and PIM packages from `contracts/*.cxi`, byte-identical to the
//!    committed ones.
//! 2. A contract change without its version bump fails `arch-idlgen check`; a bump of the wrong size fails too; the
//!    right bump passes.
//! 3. A business type added to the Kernel needs a `kernel.changes` entry, and even with one the Kernel's .NET
//!    stability test refuses it.
//! 4. `arch-fitness` refuses a module that references another context's implementation, and allows its contract
//!    package.
//! 5. One `GetManyBySkuAsync` call for 200 SKUs runs the same 7 SQL queries as a call for one SKU (a .NET test).
//!
//! ```text
//! cd arch && cargo run -q -p arch-contracts-demo -- [all | --scene N]
//! ```
//!
//! Every scene works in temporary folders; the repository is never changed. A scene exits 0 when the tools did what
//! the scene expects, so the recording's exit code proves the demo. Scenes 3 and 5 run `dotnet`.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crossdb_policy::scratch::Scratch;

const SCENES: usize = 5;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let scenes: Vec<usize> = match args.as_slice() {
        [] => (1..=SCENES).collect(),
        [all] if all == "all" => (1..=SCENES).collect(),
        [flag, n] if flag == "--scene" => match n.parse::<usize>() {
            Ok(n) if (1..=SCENES).contains(&n) => vec![n],
            _ => usage(),
        },
        _ => usage(),
    };
    let mut ok = true;
    for n in scenes {
        ok &= scene(n);
    }
    std::process::exit(if ok { 0 } else { 1 });
}

fn usage() -> ! {
    eprintln!("usage: arch-contracts-demo [all | --scene 1..{SCENES}]");
    std::process::exit(2);
}

/// The repository root.
fn repo() -> PathBuf {
    crossdb_policy::workspace::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn title(t: &str) {
    println!("\n\x1b[1m== {t}\x1b[0m");
}

fn note(t: &str) {
    println!("\x1b[2m{t}\x1b[0m");
}

/// Prints the lines of `text` from the first one starting with `from` through the first line after it starting with
/// `to`.
fn excerpt(text: &str, from: &str, to: &str) {
    let mut on = false;
    for l in text.lines() {
        if !on && l.starts_with(from) {
            on = true;
        }
        if on {
            println!("  {l}");
            if l.starts_with(to) {
                return;
            }
        }
    }
}

/// Runs `arch-idlgen` with `args` on `root`, printing its output.
fn idlgen(command: &str, root: &Scratch) -> i32 {
    note(&format!("$ arch-idlgen {command}"));
    let args = vec![command.to_string(), "--root".to_string(), s(&root.root)];
    arch_idlgen::cli::run(&args, &mut std::io::stdout(), &mut std::io::stderr())
}

/// Runs `arch-idlgen` with `args` on `root`, printing nothing.
fn idlgen_quiet(command: &str, root: &Scratch) -> i32 {
    let args = vec![command.to_string(), "--root".to_string(), s(&root.root)];
    arch_idlgen::cli::run(&args, &mut std::io::sink(), &mut std::io::sink())
}

/// A scratch repository root holding the Kernel's and PIM's files from `contracts/`: their `.cxi` sources,
/// `kernel.changes` and their snapshots. Other packages (such as a service `arch-scaffold` created) are left out, so
/// the demo shows the same two packages in any checkout.
fn contracts_copy(label: &str) -> Scratch {
    let c = Scratch::empty(label).expect("scratch folder");
    for e in fs::read_dir(repo().join("contracts"))
        .expect("contracts/")
        .flatten()
    {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.path().is_file() && (name.starts_with("kernel.") || name.starts_with("pim.")) {
            c.write(
                &format!("contracts/{name}"),
                &fs::read_to_string(e.path()).expect("read"),
            );
        }
    }
    c
}

/// Copies the folder `rel` of the repository into `c`, without build output (`bin`, `obj`, `target`) and hidden
/// folders.
fn copy_tree(c: &Scratch, rel: &str) {
    let root = repo();
    let mut stack = vec![root.join(rel)];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).expect("folder").flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !(name == "bin" || name == "obj" || name == "target" || name.starts_with('.')) {
                    stack.push(p);
                }
            } else {
                let rel = crossdb_policy::workspace::relative(
                    &root,
                    &crossdb_policy::workspace::normalize(&p),
                );
                fs::create_dir_all(c.path(&rel).parent().expect("parent")).expect("mkdir");
                fs::copy(&p, c.path(&rel)).expect("copy");
            }
        }
    }
}

/// Copies one file of the repository into `c`.
fn copy_file(c: &Scratch, rel: &str) {
    fs::create_dir_all(c.path(rel).parent().expect("parent")).expect("mkdir");
    fs::copy(repo().join(rel), c.path(rel)).expect("copy");
}

/// Runs `dotnet` in `dir` with plain console output.
fn dotnet(dir: &Path, args: &[&str]) -> bool {
    note(&format!("$ dotnet {}", args.join(" ")));
    Command::new("dotnet")
        .args(args)
        .current_dir(dir)
        // The terminal logger redraws its lines in a terminal; plain lines record cleanly.
        .env("MSBUILDTERMINALLOGGER", "off")
        .env("DOTNET_NOLOGO", "1")
        .status()
        .is_ok_and(|s| s.success())
}

fn scene(n: usize) -> bool {
    match n {
        1 => generate(),
        2 => bump(),
        3 => {
            let c = contracts_copy("contracts-demo-kernel");
            // The .NET projects first, so the generated files written next replace their committed copies.
            for dir in [
                "src/Crossdock.Kernel",
                "src/Crossdock.Wire",
                "src/Crossdock.Pim.Contracts",
                "tests/Crossdock.ContractIdl.Tests",
            ] {
                copy_tree(&c, dir);
            }
            for file in [
                "global.json",
                "Directory.Build.props",
                "Crossdock.slnx",
                "arch/crates/arch-idl/golden/idl/v1/sample.cs",
                "arch/crates/arch-idl/golden/idl/v1/sample_base.cs",
            ] {
                copy_file(&c, file);
            }
            let idl = kernel_idl(&c);
            note(
                "\nThe Kernel's .NET stability test (tests/Crossdock.ContractIdl.Tests), on this copy, holds the Kernel's exact type list:",
            );
            let failed = !dotnet(
                &c.root,
                &[
                    "test",
                    "tests/Crossdock.ContractIdl.Tests",
                    "--nologo",
                    "-v",
                    "q",
                    "--filter",
                    "FullyQualifiedName~The_Kernel_holds_exactly_its_allowed_types",
                    "--logger",
                    "console;verbosity=normal",
                ],
            );
            idl && failed
        }
        4 => boundary(),
        5 => {
            title(
                "5. One GetManyBySkuAsync call for 200 SKUs: the same 7 SQL queries as for one SKU",
            );
            note(
                "20 seeded SKUs and 180 that match no item; an EF Core command interceptor counts the queries.",
            );
            dotnet(
                &repo(),
                &[
                    "test",
                    "tests/Crossdock.Pim.Tests",
                    "--nologo",
                    "-v",
                    "q",
                    "--filter",
                    "FullyQualifiedName~BatchLookupTests",
                    "--logger",
                    "console;verbosity=detailed",
                ],
            )
        }
        _ => false,
    }
}

/// Scene 1: the packages generated from `contracts/*.cxi` equal the committed ones.
fn generate() -> bool {
    title("1. arch-idlgen generate: the Kernel and PIM packages from contracts/*.cxi");
    let c = contracts_copy("contracts-demo-generate");
    let code = idlgen("generate", &c);
    note("\nIDL, contracts/pim.cxi:");
    excerpt(
        &c.read("contracts/pim.cxi"),
        "  /// Up to `max_page_size` SKUs",
        "  get_many_by_sku(",
    );
    note("\nC#, src/Crossdock.Pim.Contracts/Pim.g.cs:");
    excerpt(
        &c.read("src/Crossdock.Pim.Contracts/Pim.g.cs"),
        "    /// Up to `max_page_size` SKUs",
        "        [global::Crossdock.Kernel.ContractField(1)]",
    );
    note("\nRust, arch/contracts/pim/src/contract.rs:");
    excerpt(
        &c.read("arch/contracts/pim/src/contract.rs"),
        "    fn get_many_by_sku(",
        "    fn get_many_by_sku(",
    );
    // Every generated file equals the committed one.
    let mut same = 0;
    let mut total = 0;
    let mut stack = vec![c.root.clone()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).expect("scratch").flatten() {
            let p = e.path();
            if p.is_dir() {
                if p != c.path("contracts") {
                    stack.push(p);
                }
                continue;
            }
            let rel = crossdb_policy::workspace::relative(
                &c.root,
                &crossdb_policy::workspace::normalize(&p),
            );
            total += 1;
            let committed = fs::read_to_string(repo().join(&rel))
                .unwrap_or_default()
                .replace("\r\n", "\n");
            if fs::read_to_string(&p).expect("read") == committed {
                same += 1;
            }
        }
    }
    println!(
        "\n{same} of {total} generated files (2 packages, 12 files each: 6 contract files and 6 wire files, 3 Rust and 3 C#) are byte-identical to the committed ones."
    );
    note("\n$ arch-idlgen check (on this repository)");
    let args: Vec<String> = ["check", "--root", &s(&repo())]
        .iter()
        .map(|a| a.to_string())
        .collect();
    let checked = arch_idlgen::cli::run(&args, &mut std::io::stdout(), &mut std::io::stderr());
    code == 0 && same == total && total == 24 && checked == 0
}

/// Scene 2: a contract change needs exactly its version bump.
fn bump() -> bool {
    title("2. A contract change needs its version bump: PIM's Item gains an optional field");
    let c = contracts_copy("contracts-demo-bump");
    let generated = idlgen_quiet("generate", &c) == 0;
    c.replace(
        "contracts/pim.cxi",
        "  5: pack_levels: list<PackLevel>;\n}",
        "  5: pack_levels: list<PackLevel>;\n  /// The item's brand, when known.\n  6: brand: text?;\n}",
    );
    note(
        "Added `6: brand: text?;` to record Item in contracts/pim.cxi. The package is still pim 1.1.0.",
    );
    idlgen_quiet("generate", &c);
    let unbumped = idlgen("check", &c) == 1;

    note("\nA patch bump is too small: package pim 1.1.1;");
    c.replace(
        "contracts/pim.cxi",
        "package pim 1.1.0;",
        "package pim 1.1.1;",
    );
    idlgen_quiet("generate", &c);
    let patch = idlgen("snapshot", &c) == 1;

    note("\nThe minor bump an added optional field needs: package pim 1.2.0;");
    c.replace(
        "contracts/pim.cxi",
        "package pim 1.1.1;",
        "package pim 1.2.0;",
    );
    let regenerated = idlgen_quiet("generate", &c) == 0;
    let snapshot = idlgen("snapshot", &c) == 0;
    let passed = idlgen("check", &c) == 0;
    generated && unbumped && patch && regenerated && snapshot && passed
}

/// Scene 3, the arch-idlgen half: a business type added to the Kernel needs a bump and a `kernel.changes` entry.
/// Leaves the copy with the new type generated, for the .NET half.
fn kernel_idl(c: &Scratch) -> bool {
    title("3. A business type added to the Kernel: record Customer");
    c.append(
        "contracts/kernel.cxi",
        "\n/// A customer of the distributor.\nrecord Customer {\n  1: name: text;\n}\n",
    );
    c.replace(
        "contracts/kernel.cxi",
        "package kernel 1.0.0;",
        "package kernel 1.1.0;",
    );
    note("Added record Customer to contracts/kernel.cxi and bumped it to kernel 1.1.0.");
    let generated = idlgen_quiet("generate", c) == 0 && idlgen_quiet("snapshot", c) == 0;
    let no_reason = idlgen("check", c) == 1;
    note("\nA Kernel version needs its reason in contracts/kernel.changes:");
    let changes = c.read("contracts/kernel.changes");
    c.write(
        "contracts/kernel.changes",
        &format!("## 1.1.0 (2026-12-11)\n\nAdds Customer.\n\n{changes}"),
    );
    println!("  ## 1.1.0 (2026-12-11)\n\n  Adds Customer.");
    let passed = idlgen("check", c) == 0;
    generated && no_reason && passed
}

/// Scene 4: rule 1 by kind. A service may use another context's contract package, never its implementation.
fn boundary() -> bool {
    title("4. Rule 1: Orders may use PIM's contract package, never PIM's implementation");
    let c = fitness_copy();
    let csproj = "src/Modules/Crossdock.Orders/Crossdock.Orders.csproj";
    let cxd = "src/Modules/Crossdock.Orders/service.cxd";
    let kernel_ref =
        "    <ProjectReference Include=\"..\\..\\Crossdock.Kernel\\Crossdock.Kernel.csproj\" />\n";
    let pim_ref = "    <ProjectReference Include=\"..\\Crossdock.Pim\\Crossdock.Pim.csproj\" />\n";
    c.replace(csproj, kernel_ref, &format!("{kernel_ref}{pim_ref}"));
    c.replace(cxd, "  - kernel\n", "  - kernel\n  - pim\n");
    note(&format!(
        "Orders references Crossdock.Pim (the module) and declares `pim` in {cxd}."
    ));
    let refused = fitness(&c) == 1;

    let contracts_ref = "    <ProjectReference Include=\"..\\..\\Crossdock.Pim.Contracts\\Crossdock.Pim.Contracts.csproj\" />\n";
    c.replace(csproj, pim_ref, contracts_ref);
    c.replace(cxd, "  - pim\n", "  - pim-contracts\n");
    note(
        "\nOrders references Crossdock.Pim.Contracts (PIM's contract package) and declares `pim-contracts`.",
    );
    let allowed = fitness(&c) == 0;
    refused && allowed
}

fn fitness(c: &Scratch) -> i32 {
    note("$ arch-fitness check");
    let args = vec!["check".to_string(), "--root".to_string(), s(&c.root)];
    arch_fitness::cli::run(&args, &mut std::io::stdout(), &mut std::io::stderr())
}

/// A temporary copy of what arch-fitness reads: every `.csproj` and `service.cxd` under `src/`, and
/// `Directory.Build.props`, without the C# contract packages of Rust services.
fn fitness_copy() -> Scratch {
    let c = Scratch::empty("contracts-demo-fitness").expect("scratch folder");
    let root = repo();
    let mut stack = vec![root.join("src")];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).expect("src").flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !(name == "bin" || name == "obj" || name.starts_with('.')) {
                    stack.push(p);
                }
            } else if name.ends_with(".csproj") || name == "service.cxd" {
                let rel = crossdb_policy::workspace::relative(
                    &root,
                    &crossdb_policy::workspace::normalize(&p),
                );
                c.write(&rel, &fs::read_to_string(&p).expect("read"));
            }
        }
    }
    copy_file(&c, "Directory.Build.props");
    drop_rust_service_packages(&c);
    c
}

/// Removes from the copy `c` each C# contract package (`kind: contracts`) and its wire package (`kind: wire`, ARCH 7)
/// whose context has no descriptor under `src/`: the packages of a Rust service in `arch/services/` (ARCH 5), whose
/// own descriptor this C#-only copy does not hold. Descriptors are `key: value` lines (wiki ARCH-Service-Descriptor-Format), so a line scan finds the keys.
fn drop_rust_service_packages(c: &Scratch) {
    let mut descriptors = Vec::new();
    let mut stack = vec![c.path("src")];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).expect("src").flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if e.file_name() == "service.cxd" {
                descriptors.push((p.clone(), fs::read_to_string(&p).expect("read")));
            }
        }
    }
    let value = |text: &str, key: &str| -> Option<String> {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .map(|v| v.trim().to_string())
    };
    let names: Vec<String> = descriptors
        .iter()
        .filter_map(|(_, t)| value(t, "name:"))
        .collect();
    for (path, text) in &descriptors {
        let orphan = matches!(value(text, "kind:").as_deref(), Some("contracts" | "wire"))
            && value(text, "context:").is_some_and(|ctx| !names.contains(&ctx));
        if orphan {
            fs::remove_dir_all(path.parent().expect("project folder")).expect("remove");
        }
    }
}

#[cfg(test)]
mod tests {
    /// Every scene but the .NET parts, which CI's .NET job covers.
    #[test]
    fn the_rust_scenes_behave_as_shown() {
        assert!(super::generate(), "scene 1");
        assert!(super::bump(), "scene 2");
        let c = super::contracts_copy("contracts-demo-test");
        assert!(super::kernel_idl(&c), "scene 3, arch-idlgen half");
        assert!(super::boundary(), "scene 4");
    }
}
