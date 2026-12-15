//! The ARCH 1 visual demo (JAM-668 decision 11): `arch-fitness` passes on this repository, then fails on temporary
//! copies of its project files and descriptors, one per kind of break, each message naming both contexts; then the
//! Context Map generated from a copy with two example relationships.
//!
//! ```text
//! cd arch && cargo run -q -p arch-fitness-demo -- [all|green|undeclared|removed|cycle|tier|map]
//! ```
//!
//! Each step prints what it changes, then the output of `arch-fitness check` (or `pages`) on that copy. A step
//! exits 0 when arch-fitness did what the step expects (passed on the repository, failed on a broken copy), so the
//! recording's exit code proves the demo. The copies are deleted afterwards; the repository is never changed.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use crossdb_policy::scratch::Scratch;

const STEPS: [&str; 6] = ["green", "undeclared", "removed", "cycle", "tier", "map"];

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_else(|| "all".to_string());
    let steps: Vec<&str> = if arg == "all" {
        STEPS.to_vec()
    } else if let Some(s) = STEPS.iter().find(|s| **s == arg) {
        vec![*s]
    } else {
        eprintln!("usage: arch-fitness-demo [all|{}]", STEPS.join("|"));
        std::process::exit(2);
    };
    let mut ok = true;
    for s in steps {
        ok &= step(s);
    }
    std::process::exit(if ok { 0 } else { 1 });
}

/// The repository root.
pub fn repo() -> PathBuf {
    crossdb_policy::workspace::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
}

/// Runs one step; true when arch-fitness behaved as the step expects.
pub fn step(name: &str) -> bool {
    match name {
        "green" => {
            title("1. arch-fitness on this repository: 13 descriptors, 13 projects");
            run(&["check", "--root", &repo().to_string_lossy()]) == 0
        }
        "undeclared" => {
            title("2. An undeclared dependency: Orders' project references Billing's");
            let c = copy();
            edit(
                &c,
                "src/Modules/Crossdock.Orders/Crossdock.Orders.csproj",
                |s| {
                    s.replace(
                    "    <ProjectReference Include=\"..\\..\\Crossdock.Kernel\\Crossdock.Kernel.csproj\" />",
                    "    <ProjectReference Include=\"..\\..\\Crossdock.Kernel\\Crossdock.Kernel.csproj\" />\n    <ProjectReference Include=\"..\\Crossdock.Billing\\Crossdock.Billing.csproj\" />",
                )
                },
            );
            check(&c) == 1
        }
        "removed" => {
            title(
                "3. A declared dependency removed: pim's descriptor drops infrastructure, which Pim still references",
            );
            let c = copy();
            edit(&c, "src/Modules/Crossdock.Pim/service.cxd", |s| {
                s.replace("  - infrastructure\n", "")
            });
            check(&c) == 1
        }
        "cycle" => {
            title("4. A cycle: orders consumes billing's events, and billing consumes orders'");
            let c = copy();
            edit(&c, "src/Modules/Crossdock.Orders/service.cxd", |s| {
                s + "\npublishes:\n  - event: OrderPlaced v1\n\nconsumes:\n  - from: billing\n    mode: async\n    pattern: conformist\n    events: InvoiceIssued v1\n"
            });
            edit(&c, "src/Modules/Crossdock.Billing/service.cxd", |s| {
                s + "\npublishes:\n  - event: InvoiceIssued v1\n\nconsumes:\n  - from: orders\n    mode: async\n    pattern: conformist\n    events: OrderPlaced v1\n"
            });
            check(&c) == 1
        }
        "tier" => {
            title("5. Tier 1 calling tier 3 synchronously: orders calls simulation's API");
            let c = copy();
            edit(&c, "src/Modules/Crossdock.Simulation/service.cxd", |s| {
                s + "\npublishes:\n  - api: SimulationHttp v1 http\n"
            });
            edit(&c, "src/Modules/Crossdock.Orders/service.cxd", |s| {
                s + "\nconsumes:\n  - from: simulation\n    mode: sync\n    pattern: acl\n    api: SimulationHttp v1\n    reason: Ask the simulator for a test order\n    deadline: 200ms\n    policy: standard\n    no-fallback: Demo only\n"
            });
            check(&c) == 1
        }
        "map" => {
            title("6. The generated Context Map, on a copy with two example relationships");
            let c = copy();
            edit(&c, "src/Modules/Crossdock.Partners/service.cxd", |s| {
                s + "\npublishes:\n  - api: PartnerLookup v1 http\n"
            });
            edit(&c, "src/Modules/Crossdock.Orders/service.cxd", |s| {
                s + "\npublishes:\n  - event: OrderPlaced v1\n  - event: OrderCancelled v1\n"
            });
            edit(&c, "src/Modules/Crossdock.Pim/service.cxd", |s| {
                s + "\nconsumes:\n  - from: partners\n    mode: sync\n    pattern: acl\n    api: PartnerLookup v1\n    reason: Check the supplier when an item is created\n    deadline: 200ms\n    policy: standard\n    fallback: Use the last supplier record read\n  - from: orders\n    mode: async\n    pattern: conformist\n    events: OrderPlaced v1, OrderCancelled v1\n"
            });
            fs::create_dir_all(c.path("docs/wiki")).expect("docs/wiki");
            let root = c.root.to_string_lossy().into_owned();
            if check(&c) != 0 || run(&["pages", "--root", &root]) != 0 {
                return false;
            }
            let map = c.read("docs/wiki/Context-Map.md");
            let from = map.find("```mermaid").unwrap_or(0);
            println!("\n{}", &map[from..]);
            true
        }
        _ => false,
    }
}

fn title(t: &str) {
    println!("\n\x1b[1m== {t}\x1b[0m");
}

fn run(args: &[&str]) -> i32 {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    arch_fitness::cli::run(&args, &mut std::io::stdout(), &mut std::io::stderr())
}

fn check(c: &Scratch) -> i32 {
    run(&["check", "--root", &c.root.to_string_lossy()])
}

fn edit(c: &Scratch, rel: &str, f: impl FnOnce(String) -> String) {
    let before = c.read(rel).replace("\r\n", "\n");
    let after = f(before.clone());
    assert_ne!(before, after, "the demo's edit of {rel} changed nothing");
    c.write(rel, &after);
    println!("  changed {rel}");
}

/// A temporary copy of what arch-fitness reads: every `.csproj` and `service.cxd` under `src/`, and
/// `Directory.Build.props` and the policy catalog `contracts/policies.cxr` (ARCH 13), without the C# contract
/// packages of Rust services.
pub fn copy() -> Scratch {
    let c = Scratch::empty("arch-demo").expect("temp folder");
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
    let props =
        fs::read_to_string(root.join("Directory.Build.props")).expect("Directory.Build.props");
    c.write("Directory.Build.props", &props);
    let policies = arch_fitness::POLICY_CATALOG;
    c.write(
        policies,
        &fs::read_to_string(root.join(policies)).expect(policies),
    );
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
    use super::*;

    #[test]
    fn every_step_behaves_as_shown() {
        for s in STEPS {
            assert!(step(s), "step {s}");
        }
    }
}
