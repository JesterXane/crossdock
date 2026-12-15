//! `arch-fitness` on small scratch repositories: one test per check, the Rust discovery, the pages and the command
//! line. The last tests run it on this repository itself.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use arch_fitness::{Finding, code};
use crossdb_policy::scratch::Scratch;

const HDR: &str = "format: 1\nowner: crossdock-core\n";

fn csproj(refs: &[&str]) -> String {
    let mut s = String::from("<Project Sdk=\"Microsoft.NET.Sdk\">\n  <ItemGroup>\n");
    for r in refs {
        s.push_str(&format!("    <ProjectReference Include=\"{r}\" />\n"));
    }
    s.push_str("  </ItemGroup>\n</Project>\n");
    s
}

fn service(name: &str, context: &str, tier: u8, libs: &[&str], extra: &str) -> String {
    let mut s = format!("{HDR}kind: service\nname: {name}\ncontext: {context}\ntier: {tier}\n");
    if !libs.is_empty() {
        s.push_str("libraries:\n");
        for l in libs {
            s.push_str(&format!("  - {l}\n"));
        }
    }
    s.push_str(extra);
    s
}

fn library(name: &str, libs: &[&str]) -> String {
    let mut s = format!("{HDR}kind: library\nname: {name}\n");
    if !libs.is_empty() {
        s.push_str("libraries:\n");
        for l in libs {
            s.push_str(&format!("  - {l}\n"));
        }
    }
    s
}

const CONTRACTS: &str = "../../Crossdock.Contracts/Crossdock.Contracts.csproj";

/// A small repository that passes: three libraries, services `a` (Alpha, tier 1) and `b` (Beta, tier 3), and a host.
fn clean_repo() -> Scratch {
    let s = Scratch::empty("arch-fitness").unwrap();
    s.write(
        "src/Crossdock.Contracts/Crossdock.Contracts.csproj",
        &csproj(&[]),
    );
    s.write(
        "src/Crossdock.Contracts/service.cxd",
        &format!("{HDR}kind: kernel\nname: kernel\n"),
    );
    s.write(
        "src/Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        &csproj(&[]),
    );
    s.write(
        "src/Crossdock.Infrastructure/service.cxd",
        &library("infrastructure", &[]),
    );
    s.write(
        "src/Crossdock.Eventing/Crossdock.Eventing.csproj",
        &csproj(&[
            "..\\Crossdock.Contracts\\Crossdock.Contracts.csproj",
            "../Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        ]),
    );
    s.write(
        "src/Crossdock.Eventing/service.cxd",
        &library("eventing", &["kernel", "infrastructure"]),
    );
    s.write("src/Modules/A/A.csproj", &csproj(&[CONTRACTS]));
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            1,
            &["kernel"],
            "publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n",
        ),
    );
    s.write("src/Modules/B/B.csproj", &csproj(&[CONTRACTS]));
    s.write(
        "src/Modules/B/service.cxd",
        &service(
            "b",
            "Beta",
            3,
            &["kernel"],
            "publishes:\n  - event: BEvent v1\n  - api: BApi v1 http\n",
        ),
    );
    s.write(
        "src/Crossdock.App/Crossdock.App.csproj",
        &csproj(&[
            "../Modules/A/A.csproj",
            "../Modules/B/B.csproj",
            "../Crossdock.Contracts/Crossdock.Contracts.csproj",
        ]),
    );
    s.write(
        "src/Crossdock.App/service.cxd",
        &format!("{HDR}kind: host\nname: app\nlibraries:\n  - kernel\nservices:\n  - a\n  - b\n"),
    );
    s.write(arch_fitness::POLICY_CATALOG, POLICIES);
    s
}

/// The policy catalog of the scratch repositories: one policy, `standard`.
const POLICIES: &str = "format: 1\npolicies:\n  - name: standard\n    attempt-timeout: 1s\n";

fn findings(s: &Scratch) -> Vec<Finding> {
    arch_fitness::check(&s.root).1
}

fn codes(s: &Scratch) -> Vec<&'static str> {
    findings(s).iter().map(|f| f.code).collect()
}

/// The single finding, which must have `code`.
fn only(s: &Scratch, code: &str) -> Finding {
    let f = findings(s);
    assert_eq!(f.len(), 1, "expected one {code} finding, got: {f:#?}");
    assert_eq!(f[0].code, code, "{f:#?}");
    f[0].clone()
}

const SYNC_B: &str = "consumes:\n  - from: b\n    mode: sync\n    pattern: acl\n    api: BApi v1\n    reason: Needs it now\n    deadline: 200ms\n    policy: standard\n    no-fallback: There is no other source\n";

#[test]
fn a_clean_repo_passes() {
    let s = clean_repo();
    let (repo, f) = arch_fitness::check(&s.root);
    assert!(f.is_empty(), "{f:#?}");
    assert_eq!(repo.descriptors.len(), 6);
    assert_eq!(repo.projects.len(), 6);
}

#[test]
fn an_undeclared_reference_fails_naming_both_sides() {
    let s = clean_repo();
    s.write(
        "src/Modules/A/A.csproj",
        &csproj(&[
            CONTRACTS,
            "../../Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        ]),
    );
    let f = only(&s, code::UNDECLARED);
    assert_eq!(f.file, "src/Modules/A/A.csproj");
    assert_eq!(f.pos.unwrap().line, 4);
    assert!(
        f.message.contains("a (Alpha)") && f.message.contains("library infrastructure"),
        "{}",
        f.message
    );
}

#[test]
fn a_declared_dependency_that_is_not_referenced_fails() {
    let s = clean_repo();
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            1,
            &["kernel", "eventing"],
            "publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n",
        ),
    );
    let f = only(&s, code::NOT_REFERENCED);
    assert_eq!(f.file, "src/Modules/A/service.cxd");
    assert!(
        f.message.contains("a (Alpha)") && f.message.contains("library eventing"),
        "{}",
        f.message
    );
}

#[test]
fn a_module_referencing_another_module_breaks_rule_1_naming_both_contexts() {
    let s = clean_repo();
    s.write(
        "src/Modules/A/A.csproj",
        &csproj(&[CONTRACTS, "../B/B.csproj"]),
    );
    let f = only(&s, code::RULE_1);
    assert!(
        f.message.contains("a (Alpha)") && f.message.contains("b (Beta)"),
        "{}",
        f.message
    );
}

/// A contract package `a-contracts` of service `a` at `src/A.Contracts`, using `libs`, and `a`'s project and
/// descriptor using it too.
fn with_a_contracts(s: &Scratch, libs: &[&str], refs: &[&str]) {
    let mut d = format!("{HDR}kind: contracts\nname: a-contracts\ncontext: a\n");
    if !libs.is_empty() {
        d.push_str("libraries:\n");
        for l in libs {
            d.push_str(&format!("  - {l}\n"));
        }
    }
    s.write("src/A.Contracts/A.Contracts.csproj", &csproj(refs));
    s.write("src/A.Contracts/service.cxd", &d);
    s.write(
        "src/Modules/A/A.csproj",
        &csproj(&[CONTRACTS, "../../A.Contracts/A.Contracts.csproj"]),
    );
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            1,
            &["kernel", "a-contracts"],
            "publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n",
        ),
    );
}

#[test]
fn services_use_contract_packages_and_contract_packages_use_the_kernel() {
    let s = clean_repo();
    with_a_contracts(&s, &["kernel"], &[CONTRACTS_FROM_SRC]);
    // Another context's service may use a's contract package too.
    s.write(
        "src/Modules/B/B.csproj",
        &csproj(&[CONTRACTS, "../../A.Contracts/A.Contracts.csproj"]),
    );
    s.write(
        "src/Modules/B/service.cxd",
        &service(
            "b",
            "Beta",
            3,
            &["kernel", "a-contracts"],
            "publishes:\n  - event: BEvent v1\n  - api: BApi v1 http\n",
        ),
    );
    assert_eq!(findings(&s), Vec::new());
    let pages = arch_fitness::pages::render(&arch_fitness::check(&s.root).0);
    let services = &pages[1].1;
    assert!(
        services.contains("| [a-contracts](#a-contracts) | contracts | Alpha ([a](#a)) | – |"),
        "{services}"
    );
    assert!(
        services.contains("- **Contract packages it owns:** [a-contracts](#a-contracts)"),
        "{services}"
    );
}

const CONTRACTS_FROM_SRC: &str = "../Crossdock.Contracts/Crossdock.Contracts.csproj";

#[test]
fn rule_1_limits_what_each_kind_uses() {
    // A contract package may not use a Chassis library.
    let s = clean_repo();
    with_a_contracts(
        &s,
        &["kernel", "infrastructure"],
        &[
            CONTRACTS_FROM_SRC,
            "../Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        ],
    );
    let f = only(&s, code::RULE_1);
    assert!(
        f.message
            .contains("contracts a-contracts (a) lists library infrastructure")
            && f.message
                .contains("a contracts uses only the Kernel and contract packages"),
        "{}",
        f.message
    );

    // A Chassis library may not use a contract package.
    let s = clean_repo();
    with_a_contracts(&s, &["kernel"], &[CONTRACTS_FROM_SRC]);
    s.write(
        "src/Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        &csproj(&["../A.Contracts/A.Contracts.csproj"]),
    );
    s.write(
        "src/Crossdock.Infrastructure/service.cxd",
        &library("infrastructure", &["a-contracts"]),
    );
    let f = only(&s, code::RULE_1);
    assert!(
        f.message
            .contains("a library uses only the Kernel and Chassis libraries"),
        "{}",
        f.message
    );

    // A reference rule 1 forbids is reported as rule 1 even when it is not declared.
    let s = clean_repo();
    with_a_contracts(&s, &["kernel"], &[CONTRACTS_FROM_SRC]);
    s.write(
        "src/Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        &csproj(&["../A.Contracts/A.Contracts.csproj"]),
    );
    let f = only(&s, code::RULE_1);
    assert_eq!(
        f.file,
        "src/Crossdock.Infrastructure/Crossdock.Infrastructure.csproj"
    );

    // The Kernel uses nothing: its descriptor has no `libraries` key, so a reference from its project is rule 1.
    let s = clean_repo();
    s.write(
        "src/Crossdock.Contracts/Crossdock.Contracts.csproj",
        &csproj(&["../Crossdock.Infrastructure/Crossdock.Infrastructure.csproj"]),
    );
    let f = only(&s, code::RULE_1);
    assert!(f.message.contains("a kernel uses nothing"), "{}", f.message);

    // A Chassis library may use another Chassis library and the Kernel; a service may use any Chassis library.
    let s = clean_repo();
    s.write("src/Lib/Lib.csproj", &csproj(&[]));
    s.write("src/Lib/service.cxd", &library("extra", &[]));
    s.write(
        "src/Modules/A/A.csproj",
        &csproj(&[CONTRACTS, "../../Lib/Lib.csproj"]),
    );
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            1,
            &["kernel", "extra"],
            "publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n",
        ),
    );
    assert_eq!(findings(&s), Vec::new());
}

#[test]
fn a_contract_package_names_a_service_as_its_context() {
    let s = clean_repo();
    with_a_contracts(&s, &["kernel"], &[CONTRACTS_FROM_SRC]);
    s.replace(
        "src/A.Contracts/service.cxd",
        "context: a",
        "context: eventing",
    );
    let f = only(&s, code::WRONG_KIND);
    assert!(
        f.message.contains("which must name a service"),
        "{}",
        f.message
    );
}

/// A wire package `a-wire` of service `a` at `src/A.Contracts.Wire` (ARCH 7), using `libs`, on top of
/// [`with_a_contracts`]; service `a` uses it.
fn with_a_wire(s: &Scratch, libs: &[&str], refs: &[&str]) {
    with_a_contracts(s, &["kernel"], &[CONTRACTS_FROM_SRC]);
    let mut d = format!("{HDR}kind: wire\nname: a-wire\ncontext: a\n");
    if !libs.is_empty() {
        d.push_str("libraries:\n");
        for l in libs {
            d.push_str(&format!("  - {l}\n"));
        }
    }
    s.write(
        "src/A.Contracts.Wire/A.Contracts.Wire.csproj",
        &csproj(refs),
    );
    s.write("src/A.Contracts.Wire/service.cxd", &d);
    s.write(
        "src/Modules/A/A.csproj",
        &csproj(&[
            CONTRACTS,
            "../../A.Contracts/A.Contracts.csproj",
            "../../A.Contracts.Wire/A.Contracts.Wire.csproj",
        ]),
    );
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            1,
            &["kernel", "a-contracts", "a-wire"],
            "publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n",
        ),
    );
}

/// Adds the Kernel's wire package (decision 55), `src/Crossdock.Contracts.Wire`, using `libs` through `refs`.
fn with_kernel_wire(s: &Scratch, libs: &[&str], refs: &[&str]) {
    let mut d = format!("{HDR}kind: kernel-wire\nname: kernel-wire\n");
    if !libs.is_empty() {
        d.push_str("libraries:\n");
        for l in libs {
            d.push_str(&format!("  - {l}\n"));
        }
    }
    s.write(
        "src/Crossdock.Contracts.Wire/Crossdock.Contracts.Wire.csproj",
        &csproj(refs),
    );
    s.write("src/Crossdock.Contracts.Wire/service.cxd", &d);
}

#[test]
fn the_kernel_wire_package_uses_the_kernel_and_libraries_and_wire_packages_use_it() {
    // It may use the Kernel and Chassis libraries, and a context's wire package may use it.
    let s = clean_repo();
    with_kernel_wire(
        &s,
        &["kernel", "infrastructure"],
        &[
            CONTRACTS_FROM_SRC,
            "../Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        ],
    );
    let mut refs = WIRE_REFS.to_vec();
    refs.push("../Crossdock.Contracts.Wire/Crossdock.Contracts.Wire.csproj");
    with_a_wire(
        &s,
        &["kernel", "a-contracts", "infrastructure", "kernel-wire"],
        &refs,
    );
    assert_eq!(findings(&s), Vec::new());
    let pages = arch_fitness::pages::render(&arch_fitness::check(&s.root).0);
    assert!(
        pages[1]
            .1
            .contains("[kernel-wire](#kernel-wire) | kernel-wire |"),
        "{}",
        pages[1].1
    );

    // It may not use a contract package.
    let s = clean_repo();
    with_a_contracts(&s, &["kernel"], &[CONTRACTS_FROM_SRC]);
    with_kernel_wire(
        &s,
        &["kernel", "a-contracts"],
        &[CONTRACTS_FROM_SRC, "../A.Contracts/A.Contracts.csproj"],
    );
    let f = findings(&s);
    assert!(
        f.iter().any(|f| f.code == code::RULE_1
            && f.message
                .contains("the Kernel's wire package lists contracts a-contracts")
            && f.message
                .contains("a kernel-wire uses only the Kernel and Chassis libraries")),
        "{f:#?}"
    );
}

const WIRE_REFS: [&str; 3] = [
    CONTRACTS_FROM_SRC,
    "../A.Contracts/A.Contracts.csproj",
    "../Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
];

#[test]
fn a_wire_package_uses_contracts_and_chassis_libraries_and_services_use_it() {
    // A wire package may use the Kernel, contract packages and Chassis libraries; its service uses it.
    let s = clean_repo();
    with_a_wire(&s, &["kernel", "a-contracts", "infrastructure"], &WIRE_REFS);
    assert_eq!(findings(&s), Vec::new());
    let pages = arch_fitness::pages::render(&arch_fitness::check(&s.root).0);
    let services = &pages[1].1;
    assert!(
        services.contains("| [a-wire](#a-wire) | wire | Alpha ([a](#a)) | – |"),
        "{services}"
    );
    assert!(
        services.contains("- **Kind:** wire. **Context:** Alpha ([a](#a))."),
        "{services}"
    );

    // A wire package may not use a service.
    let s = clean_repo();
    with_a_wire(
        &s,
        &["kernel", "a-contracts", "infrastructure", "b"],
        &WIRE_REFS,
    );
    s.write(
        "src/A.Contracts.Wire/A.Contracts.Wire.csproj",
        &csproj(&[
            CONTRACTS_FROM_SRC,
            "../A.Contracts/A.Contracts.csproj",
            "../Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
            "../Modules/B/B.csproj",
        ]),
    );
    let f = findings(&s);
    assert!(
        f.iter().any(|f| f.code == code::RULE_1
            && f.message.contains("wire a-wire (a) lists")
            && f.message.contains(
                "a wire uses only the Kernel, Chassis libraries, contract packages, wire packages and the Kernel's wire package"
            )),
        "{f:#?}"
    );

    // A contract package may not use a wire package.
    let s = clean_repo();
    with_a_wire(&s, &["kernel", "a-contracts", "infrastructure"], &WIRE_REFS);
    s.write("src/Modules/B/B.csproj", &csproj(&[CONTRACTS]));
    s.write(
        "src/B.Contracts/B.Contracts.csproj",
        &csproj(&[
            CONTRACTS_FROM_SRC,
            "../A.Contracts.Wire/A.Contracts.Wire.csproj",
        ]),
    );
    s.write(
        "src/B.Contracts/service.cxd",
        &format!("{HDR}kind: contracts\nname: b-contracts\ncontext: b\nlibraries:\n  - kernel\n  - a-wire\n"),
    );
    let f = only(&s, code::RULE_1);
    assert!(
        f.message
            .contains("a contracts uses only the Kernel and contract packages"),
        "{}",
        f.message
    );

    // A wire package's context names a service.
    let s = clean_repo();
    with_a_wire(&s, &["kernel", "a-contracts", "infrastructure"], &WIRE_REFS);
    s.replace(
        "src/A.Contracts.Wire/service.cxd",
        "context: a",
        "context: eventing",
    );
    let f = only(&s, code::WRONG_KIND);
    assert!(
        f.message.contains("which must name a service"),
        "{}",
        f.message
    );
}

#[test]
fn a_cycle_through_libraries_fails() {
    let s = clean_repo();
    s.write(
        "src/Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        &csproj(&["../Crossdock.Eventing/Crossdock.Eventing.csproj"]),
    );
    s.write(
        "src/Crossdock.Infrastructure/service.cxd",
        &library("infrastructure", &["eventing"]),
    );
    let f = only(&s, code::CYCLE);
    assert!(
        f.message
            .contains("library eventing -> library infrastructure -> library eventing"),
        "{}",
        f.message
    );
}

#[test]
fn a_cycle_through_consumes_fails_naming_every_context() {
    let s = clean_repo();
    let consume = |from: &str, ev: &str| {
        format!(
            "consumes:\n  - from: {from}\n    mode: async\n    pattern: conformist\n    events: {ev}\n"
        )
    };
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            1,
            &["kernel"],
            &format!(
                "publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n{}",
                consume("b", "BEvent v1")
            ),
        ),
    );
    s.write(
        "src/Modules/B/service.cxd",
        &service(
            "b",
            "Beta",
            3,
            &["kernel"],
            &format!(
                "publishes:\n  - event: BEvent v1\n  - api: BApi v1 http\n{}",
                consume("a", "AEvent v1")
            ),
        ),
    );
    let f = only(&s, code::CYCLE);
    assert_eq!(f.file, "src/Modules/A/service.cxd");
    assert!(
        f.message.ends_with("a (Alpha) -> b (Beta) -> a (Alpha)"),
        "{}",
        f.message
    );
}

#[test]
fn a_tier_1_sync_call_to_tier_3_fails() {
    let s = clean_repo();
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            1,
            &["kernel"],
            &format!("publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n{SYNC_B}"),
        ),
    );
    let f = only(&s, code::TIER);
    assert!(
        f.message.contains("a (Alpha, tier 1)") && f.message.contains("b (Beta, tier 3)"),
        "{}",
        f.message
    );

    // Events from tier 3 are fine, and so is a sync call from tier 2.
    let s = clean_repo();
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            2,
            &["kernel"],
            &format!("publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n{SYNC_B}"),
        ),
    );
    assert!(findings(&s).is_empty(), "{:#?}", findings(&s));
}

/// ARCH 13 (JAM-680, decision 5): a sync consume's policy must be in `contracts/policies.cxr`.
#[test]
fn a_sync_consume_names_a_policy_in_the_catalog() {
    let with_sync = |s: &Scratch, policy: &str| {
        s.write(
            "src/Modules/A/service.cxd",
            &service(
                "a",
                "Alpha",
                2,
                &["kernel"],
                &format!(
                    "publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n{}",
                    SYNC_B.replace("policy: standard", &format!("policy: {policy}"))
                ),
            ),
        );
    };
    let s = clean_repo();
    with_sync(&s, "standard");
    assert!(findings(&s).is_empty(), "{:#?}", findings(&s));

    with_sync(&s, "fast");
    let f = only(&s, code::UNKNOWN_POLICY);
    assert_eq!(f.file, "src/Modules/A/service.cxd");
    assert!(
        f.message.contains("policy fast") && f.message.contains("has no policy of that name"),
        "{}",
        f.message
    );

    // A catalog that does not parse is reported with the format's code.
    s.write(
        arch_fitness::POLICY_CATALOG,
        "format: 1\npolicies:\n  - name: standard\n    colour: red\n",
    );
    let f = only(&s, "unknown-key");
    assert_eq!(f.file, "contracts/policies.cxr");

    // With no catalog, no name is known.
    std::fs::remove_file(s.root.join(arch_fitness::POLICY_CATALOG)).unwrap();
    with_sync(&s, "standard");
    let f = only(&s, code::UNKNOWN_POLICY);
    assert!(
        f.message.contains("there is no policy catalog"),
        "{}",
        f.message
    );
}

#[test]
fn references_must_resolve_to_the_right_kind_and_published_contracts() {
    let s = clean_repo();
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            2,
            &["kernel"],
            &SYNC_B.replace("BApi v1", "BApi v2"),
        ),
    );
    let f = only(&s, code::UNKNOWN_CONTRACT);
    assert!(
        f.message.contains("BApi v2") && f.message.contains("b (Beta)"),
        "{}",
        f.message
    );

    let s = clean_repo();
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            2,
            &["kernel"],
            &SYNC_B.replace("from: b", "from: nobody"),
        ),
    );
    assert_eq!(codes(&s), [code::UNKNOWN_NAME]);

    let s = clean_repo();
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            2,
            &["kernel"],
            &SYNC_B.replace("from: b", "from: kernel"),
        ),
    );
    assert_eq!(codes(&s), [code::WRONG_KIND]);
}

#[test]
fn names_are_unique() {
    let s = clean_repo();
    s.write(
        "src/Modules/B/service.cxd",
        &service("a", "Beta", 3, &["kernel"], ""),
    );
    assert!(
        codes(&s).contains(&code::DUPLICATE_NAME),
        "{:#?}",
        findings(&s)
    );
}

#[test]
fn every_project_has_one_descriptor_and_every_descriptor_one_project() {
    let s = clean_repo();
    std::fs::remove_file(s.path("src/Modules/B/service.cxd")).unwrap();
    s.write(
        "src/Crossdock.App/service.cxd",
        &format!("{HDR}kind: host\nname: app\nlibraries:\n  - kernel\nservices:\n  - a\n"),
    );
    let f = findings(&s);
    assert_eq!(
        f.iter().map(|f| f.code).collect::<Vec<_>>(),
        [code::MISSING_DESCRIPTOR],
        "{f:#?}"
    );

    let s = clean_repo();
    s.write("src/Stray/service.cxd", &library("stray", &[]));
    assert_eq!(codes(&s), [code::ORPHAN_DESCRIPTOR]);

    let s = clean_repo();
    s.write("src/Modules/B/B2.csproj", &csproj(&[]));
    assert!(
        codes(&s).contains(&code::ORPHAN_DESCRIPTOR),
        "{:#?}",
        findings(&s)
    );
}

#[test]
fn a_descriptor_that_does_not_parse_reports_the_format_code() {
    let s = clean_repo();
    s.write(
        "src/Modules/B/service.cxd",
        "format: 1\nkind: service\n\tname: b\n",
    );
    let f = findings(&s);
    assert!(
        f.iter()
            .any(|f| f.code == "tab" && f.file == "src/Modules/B/service.cxd"),
        "{f:#?}"
    );
}

#[test]
fn project_files_fail_closed_and_directory_build_files_count() {
    let s = clean_repo();
    s.write(
        "src/Modules/A/A.csproj",
        "<Project><ItemGroup Condition=\"'$(X)'=='1'\"><ProjectReference Include=\"../B/B.csproj\"/></ItemGroup></Project>",
    );
    let f = findings(&s);
    assert!(
        f.iter()
            .any(|f| f.code == code::PROJECT_FILE && f.message.starts_with("unsupported")),
        "{f:#?}"
    );

    // A reference in the nearest Directory.Build.props applies to the projects below it, relative to each project.
    let s = clean_repo();
    s.write(
        "src/Modules/Directory.Build.props",
        "<Project><ItemGroup><ProjectReference Include=\"../../Crossdock.Eventing/Crossdock.Eventing.csproj\"/></ItemGroup></Project>",
    );
    let f = findings(&s);
    assert_eq!(f.len(), 2, "{f:#?}");
    assert!(
        f.iter()
            .all(|f| f.code == code::UNDECLARED && f.file == "src/Modules/Directory.Build.props"),
        "{f:#?}"
    );

    let s = clean_repo();
    s.write(
        "src/Modules/A/A.csproj",
        &csproj(&[CONTRACTS, "../Missing/Missing.csproj"]),
    );
    let f = only(&s, code::PROJECT_FILE);
    assert!(f.message.contains("does not exist"), "{}", f.message);

    // ARCH 8, decision 37: a reference that starts with $(MSBuildThisFileDirectory) resolves against the declaring
    // file's folder; an analyzer reference is a build tool, not a dependency, so the clean repo stays clean.
    let s = clean_repo();
    s.write(
        "src/Directory.Build.props",
        "<Project><ItemGroup><ProjectReference Include=\"$(MSBuildThisFileDirectory)Crossdock.Eventing/Crossdock.Eventing.csproj\" OutputItemType=\"Analyzer\" ReferenceOutputAssembly=\"false\"/></ItemGroup></Project>",
    );
    assert_eq!(findings(&s), Vec::<Finding>::new());
    // The same reference without the analyzer metadata is a dependency every project must declare.
    s.write(
        "src/Directory.Build.props",
        "<Project><ItemGroup><ProjectReference Include=\"$(MSBuildThisFileDirectory)Crossdock.Eventing/Crossdock.Eventing.csproj\"/></ItemGroup></Project>",
    );
    let f = findings(&s);
    assert!(!f.is_empty(), "{f:#?}");
    assert!(
        f.iter()
            .all(|f| f.file == "src/Directory.Build.props" && f.code != code::PROJECT_FILE),
        "{f:#?}"
    );
    // An analyzer reference must still point to a project that exists.
    s.write(
        "src/Directory.Build.props",
        "<Project><ItemGroup><ProjectReference Include=\"$(MSBuildThisFileDirectory)Missing/Missing.csproj\" OutputItemType=\"Analyzer\" ReferenceOutputAssembly=\"false\"/></ItemGroup></Project>",
    );
    assert!(
        findings(&s)
            .iter()
            .any(|f| f.code == code::PROJECT_FILE && f.message.contains("does not exist"))
    );
}

/// A Cargo workspace `arch/` in the scratch repository, with layers `core` and `svc`.
fn rust_workspace(s: &Scratch, deployable: &str) {
    s.write(
        "arch/Cargo.toml",
        &format!(
            "[workspace]\nresolver = \"3\"\nmembers = [\"crates/x\", \"crates/y\", \"crates/z\"]\n\n[workspace.metadata.policy]\nlayers = [\"core\", \"svc\"]\n\n[workspace.metadata.arch]\n{deployable}\n"
        ),
    );
    let krate = |name: &str, layer: &str, deps: &str| {
        s.write(
            &format!("arch/crates/{name}/Cargo.toml"),
            &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.policy]\nlayer = \"{layer}\"\n\n[dependencies]\n{deps}"),
        );
        s.write(
            &format!("arch/crates/{name}/src/lib.rs"),
            "#![forbid(unsafe_code)]\n",
        );
    };
    s.write("arch/Cargo.lock", "version = 4\n");
    krate(
        "x",
        "svc",
        "y = { path = \"../y\" }\nz = { path = \"../z\" }\n",
    );
    krate("y", "svc", "");
    krate("z", "core", "");
}

#[test]
fn rust_packages_need_descriptors_only_in_deployable_layers() {
    let s = clean_repo();
    rust_workspace(&s, "deployable-layers = [\"svc\"]");
    let f = findings(&s);
    let missing: Vec<&str> = f
        .iter()
        .filter(|f| f.code == code::MISSING_DESCRIPTOR)
        .map(|f| f.file.as_str())
        .collect();
    assert_eq!(
        missing,
        ["arch/crates/x/Cargo.toml", "arch/crates/y/Cargo.toml"],
        "{f:#?}"
    );

    // With descriptors: x's path dependency on y must be declared; z (layer core) is not described, so it is not a
    // reference to check.
    s.write("arch/crates/x/service.cxd", &service("x", "Ex", 2, &[], ""));
    s.write("arch/crates/y/service.cxd", &library("y", &[]));
    let f = only(&s, code::UNDECLARED);
    assert_eq!(f.file, "arch/crates/x/Cargo.toml");
    assert_eq!(f.pos.unwrap().line, 10);
    assert!(
        f.message.contains("x (Ex)") && f.message.contains("library y"),
        "{}",
        f.message
    );

    // A descriptor next to a package in a layer that is not deployable is explained.
    s.write("arch/crates/z/service.cxd", &library("z", &[]));
    let f = findings(&s);
    let orphan = f
        .iter()
        .find(|f| f.code == code::ORPHAN_DESCRIPTOR)
        .expect("orphan");
    assert!(
        orphan.message.contains("\"core\" is not in"),
        "{}",
        orphan.message
    );
}

/// A Rust service whose path dependency is a generated contract crate, arch/contracts/<package> (ARCH 5, JAM-672).
fn rust_service_with_contracts(s: &Scratch, libs: &[&str]) {
    s.write(
        "arch/Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"contracts/*\", \"services/*\"]\n\n[workspace.metadata.policy]\nlayers = [\"contract\", \"service\"]\n\n[workspace.metadata.arch]\ndeployable-layers = [\"service\"]\n",
    );
    s.write("arch/Cargo.lock", "version = 4\n");
    s.write(
        "arch/contracts/foo/Cargo.toml",
        "[package]\nname = \"contract-foo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.policy]\nlayer = \"contract\"\n",
    );
    s.write("arch/contracts/foo/src/lib.rs", "#![forbid(unsafe_code)]\n");
    s.write(
        "arch/services/foo/Cargo.toml",
        "[package]\nname = \"foo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.policy]\nlayer = \"service\"\n\n[dependencies]\ncontract-foo = { path = \"../../contracts/foo\" }\n",
    );
    s.write("arch/services/foo/src/lib.rs", "#![forbid(unsafe_code)]\n");
    s.write(
        "arch/services/foo/service.cxd",
        &service("foo", "Foo", 3, libs, ""),
    );
    s.write(
        "src/Crossdock.Foo.Contracts/Crossdock.Foo.Contracts.csproj",
        &csproj(&[]),
    );
    s.write(
        "src/Crossdock.Foo.Contracts/service.cxd",
        &format!("{HDR}kind: contracts\nname: foo-contracts\ncontext: foo\n"),
    );
}

#[test]
fn a_rust_contract_crate_counts_as_its_contract_package() {
    let s = clean_repo();
    rust_service_with_contracts(&s, &["foo-contracts"]);
    assert!(findings(&s).is_empty(), "{:#?}", findings(&s));

    // Without the declaration, the path dependency is an undeclared reference to the package.
    let s = clean_repo();
    rust_service_with_contracts(&s, &[]);
    let f = only(&s, code::UNDECLARED);
    assert_eq!(f.file, "arch/services/foo/Cargo.toml");
    assert!(f.message.contains("foo-contracts"), "{}", f.message);
}

#[test]
fn a_rust_wire_crate_counts_as_its_wire_package() {
    let s = clean_repo();
    rust_service_with_contracts(&s, &["foo-contracts", "foo-wire"]);
    s.write(
        "arch/contracts/foo-wire/Cargo.toml",
        "[package]\nname = \"contract-foo-wire\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.policy]\nlayer = \"contract\"\n",
    );
    s.write(
        "arch/contracts/foo-wire/src/lib.rs",
        "#![forbid(unsafe_code)]\n",
    );
    s.replace(
        "arch/services/foo/Cargo.toml",
        "contract-foo = { path = \"../../contracts/foo\" }\n",
        "contract-foo = { path = \"../../contracts/foo\" }\ncontract-foo-wire = { path = \"../../contracts/foo-wire\" }\n",
    );
    s.write(
        "src/Crossdock.Foo.Contracts.Wire/Crossdock.Foo.Contracts.Wire.csproj",
        &csproj(&["../Crossdock.Foo.Contracts/Crossdock.Foo.Contracts.csproj"]),
    );
    s.write(
        "src/Crossdock.Foo.Contracts.Wire/service.cxd",
        &format!("{HDR}kind: wire\nname: foo-wire\ncontext: foo\nlibraries:\n  - foo-contracts\n"),
    );
    assert!(findings(&s).is_empty(), "{:#?}", findings(&s));

    // Without the declaration, the path dependency is an undeclared reference to the wire package.
    s.write(
        "arch/services/foo/service.cxd",
        &service("foo", "Foo", 3, &["foo-contracts"], ""),
    );
    let f = only(&s, code::UNDECLARED);
    assert_eq!(f.file, "arch/services/foo/Cargo.toml");
    assert!(f.message.contains("foo-wire"), "{}", f.message);
}

#[test]
fn problem_catalogs_are_checked_and_listed_on_the_problem_types_page() {
    let cxp = |module: &str| {
        format!(
            "format: 1\nmodule: {module}\ntypes:\n  - code: {module}-gone\n    status: 410\n    title: Gone\n    description: It is gone.\n"
        )
    };
    let s = clean_repo();
    rust_service_with_contracts(&s, &["foo-contracts"]);
    s.write("arch/services/foo/problems.cxp", &cxp("foo"));
    assert!(findings(&s).is_empty(), "{:#?}", findings(&s));
    let (repo, _) = arch_fitness::check(&s.path(""));
    let page = arch_fitness::pages::render(&repo)
        .into_iter()
        .find(|(p, _)| *p == arch_fitness::pages::PROBLEM_TYPES)
        .unwrap()
        .1;
    let chassis = page.find("## Module `chassis`").unwrap();
    let foo = page.find("## Module `foo`").expect("the catalog's module");
    assert!(
        chassis < foo && page.contains("### foo-gone\n\n**410 Gone.** Gone"),
        "{page}"
    );

    // The module must be the service's name.
    s.write("arch/services/foo/problems.cxp", &cxp("bar"));
    let f = only(&s, code::PROBLEM_CATALOG);
    assert!(f.message.contains("named foo"), "{}", f.message);
    assert_eq!(f.pos.unwrap().line, 2);

    // Not next to a Cargo.toml, and a module already used (by the chassis here).
    s.write("arch/services/foo/problems.cxp", &cxp("foo"));
    s.write("arch/stray/problems.cxp", &cxp("chassis"));
    let f = findings(&s);
    let msgs: Vec<&str> = f
        .iter()
        .filter(|f| f.code == code::PROBLEM_CATALOG)
        .map(|f| f.message.as_str())
        .collect();
    assert_eq!(msgs.len(), 2, "{f:#?}");
    assert!(
        msgs.iter().any(|m| m.contains("not next to a Cargo.toml")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("already used by the chassis")),
        "{msgs:#?}"
    );

    // A catalog that does not parse reports the format's code.
    s.write("arch/stray/problems.cxp", "format: 2\n");
    let f = findings(&s);
    assert!(
        f.iter()
            .any(|f| f.code == "format-version" && f.file == "arch/stray/problems.cxp"),
        "{f:#?}"
    );
}

#[test]
fn deployable_layers_fail_closed() {
    let s = clean_repo();
    rust_workspace(&s, "deployable-layers = [\"nope\"]\nother = 1");
    let f = findings(&s);
    let msgs: Vec<&str> = f
        .iter()
        .filter(|f| f.code == code::PROJECT_FILE)
        .map(|f| f.message.as_str())
        .collect();
    assert_eq!(msgs.len(), 2, "{f:#?}");
    assert!(
        msgs.iter().any(|m| m.contains("\"nope\" is not one of")),
        "{msgs:#?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("other is not a setting")),
        "{msgs:#?}"
    );

    let s = clean_repo();
    rust_workspace(&s, "deployable-layers = []");
    assert!(findings(&s).is_empty(), "{:#?}", findings(&s));
}

fn run(args: &[&str]) -> (i32, String) {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = arch_fitness::cli::run(&args, &mut out, &mut err);
    (
        code,
        String::from_utf8_lossy(&out).into_owned() + &String::from_utf8_lossy(&err),
    )
}

#[test]
fn pages_show_relationships_and_check_detects_stale_pages() {
    let s = clean_repo();
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            2,
            &["kernel"],
            &format!("publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n{SYNC_B}"),
        ),
    );
    s.write(
        "src/Modules/B/service.cxd",
        &service("b", "Beta \"B\"", 3, &["kernel"], "publishes:\n  - event: BEvent v1\n  - api: BApi v1 http\nconsumes:\n  - from: a\n    mode: async\n    pattern: published-language\n    events: AEvent v1\n"),
    );
    s.write("docs/wiki/.keep", "");
    let root = s.root.to_string_lossy().into_owned();
    // a <-> b is a cycle, so `check` fails, but the pages still generate: they show what is declared.
    assert_eq!(run(&["pages", "--root", &root, "--check"]).0, 1);
    let (code, out) = run(&["pages", "--root", &root]);
    assert_eq!(code, 0, "{out}");
    let map = s.read("docs/wiki/Context-Map.md");
    assert!(map.contains("svc_a -->|ACL, sync| svc_b"), "{map}");
    assert!(
        map.contains("svc_b -. Published language, async .-> svc_a"),
        "{map}"
    );
    assert!(map.contains("svc_b[\"b: Beta #quot;B#quot;\"]"), "{map}");
    assert!(
        map.contains("| a | b | ACL | sync, deadline 200ms, policy standard | `BApi v1` |"),
        "{map}"
    );
    let services = s.read("docs/wiki/Services.md");
    assert!(
        services.contains("no fallback: There is no other source"),
        "{services}"
    );

    // Up to date, also with CRLF line endings (a Windows checkout).
    assert_eq!(run(&["pages", "--root", &root, "--check"]).0, 0);
    s.write("docs/wiki/Context-Map.md", &map.replace('\n', "\r\n"));
    assert_eq!(run(&["pages", "--root", &root, "--check"]).0, 0);
    s.write("docs/wiki/Context-Map.md", &map.replace("Alpha", "Alfa"));
    let (code, out) = run(&["pages", "--root", &root, "--check", "--github"]);
    assert_eq!(code, 1);
    assert!(
        out.contains("stale-page") && out.contains("::error file=docs/wiki/Context-Map.md"),
        "{out}"
    );
}

#[test]
fn the_command_line_exit_codes() {
    let s = clean_repo();
    let root = s.root.to_string_lossy().into_owned();
    let (code, out) = run(&["check", "--root", &root]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("6 descriptors (2 services) and 6 projects"),
        "{out}"
    );
    s.write(
        "src/Modules/A/A.csproj",
        &csproj(&[CONTRACTS, "../B/B.csproj"]),
    );
    let (code, out) = run(&["check", "--root", &root, "--github"]);
    assert_eq!(code, 1);
    assert!(
        out.contains("FAIL src/Modules/A/A.csproj:4:")
            && out.contains("::error file=src/Modules/A/A.csproj,line=4"),
        "{out}"
    );
    assert_eq!(run(&[]).0, 2);
    assert_eq!(run(&["check", "--bogus"]).0, 2);
    assert_eq!(run(&["nope"]).0, 2);
    assert_eq!(run(&["--help"]).0, 0);
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

#[test]
fn this_repository_passes() {
    let (repo, f) = arch_fitness::check(&repo_root());
    assert!(
        f.is_empty(),
        "{}",
        f.iter()
            .map(|f| f.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(repo.descriptors.len() >= 11);
}

#[test]
fn this_repositorys_wiki_pages_are_up_to_date() {
    let root = repo_root().to_string_lossy().into_owned();
    let (code, out) = run(&["pages", "--root", &root, "--check"]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn codes_are_unique() {
    let mut all = code::ALL.to_vec();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), code::ALL.len());
    for c in arch_descriptor::code::ALL {
        assert!(!code::ALL.contains(&c), "{c}");
    }
}

#[test]
fn an_empty_deployable_list_with_an_unknown_key_still_fails() {
    let s = clean_repo();
    rust_workspace(&s, "deployable-layers = []\nother = 1");
    assert_eq!(codes(&s), [code::PROJECT_FILE]);
}

/// ARCH 9 (JAM-676, decision 22): every `topology/*.cxt` gets the manifest and descriptor checks; subfolders don't.
#[test]
fn topology_manifests_are_checked_against_the_descriptors() {
    let s = clean_repo();
    let manifest = "format: 1\nname: t\n\nrouter:\n  listen: 127.0.0.1:8080\n\nunits:\n  - service: a\n    listen: 127.0.0.1:8101\n  - service: nope\n    listen: 127.0.0.1:8102\n";
    s.write("topology/invalid/t.cxt", manifest);
    assert!(findings(&s).is_empty(), "{:#?}", findings(&s));
    s.write("topology/t.cxt", manifest);
    let f = findings(&s);
    assert_eq!(
        f.iter().map(|f| f.code).collect::<Vec<_>>(),
        ["unknown-service"],
        "{f:#?}"
    );
    assert_eq!(f[0].file, "topology/t.cxt");
}
