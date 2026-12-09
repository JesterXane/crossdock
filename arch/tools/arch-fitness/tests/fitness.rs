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
        &library("contracts", &[]),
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
        &library("eventing", &["contracts", "infrastructure"]),
    );
    s.write("src/Modules/A/A.csproj", &csproj(&[CONTRACTS]));
    s.write(
        "src/Modules/A/service.cxd",
        &service(
            "a",
            "Alpha",
            1,
            &["contracts"],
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
            &["contracts"],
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
        &format!(
            "{HDR}kind: host\nname: app\nlibraries:\n  - contracts\nservices:\n  - a\n  - b\n"
        ),
    );
    s
}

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
            &["contracts", "eventing"],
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

#[test]
fn rule_1_limits_declared_libraries() {
    let s = clean_repo();
    s.write(
        "src/Crossdock.Infrastructure/Crossdock.Infrastructure.csproj",
        &csproj(&["../Crossdock.Contracts/Crossdock.Contracts.csproj"]),
    );
    s.write(
        "src/Crossdock.Infrastructure/service.cxd",
        &library("infrastructure", &["contracts"]),
    );
    let f = only(&s, code::RULE_1);
    assert!(
        f.message.contains("Infrastructure references no project"),
        "{}",
        f.message
    );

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
            &["contracts", "extra"],
            "publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n",
        ),
    );
    let f = only(&s, code::RULE_1);
    assert!(
        f.message.contains("contracts, infrastructure, eventing"),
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
            &["contracts"],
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
            &["contracts"],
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
            &["contracts"],
            &format!("publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n{SYNC_B}"),
        ),
    );
    let f = only(&s, code::TIER);
    assert!(
        f.message.contains("a (Alpha) (tier 1)") && f.message.contains("b (Beta) (tier 3)"),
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
            &["contracts"],
            &format!("publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n{SYNC_B}"),
        ),
    );
    assert!(findings(&s).is_empty(), "{:#?}", findings(&s));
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
            &["contracts"],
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
            &["contracts"],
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
            &["contracts"],
            &SYNC_B.replace("from: b", "from: contracts"),
        ),
    );
    assert_eq!(codes(&s), [code::WRONG_KIND]);
}

#[test]
fn names_are_unique() {
    let s = clean_repo();
    s.write(
        "src/Modules/B/service.cxd",
        &service("a", "Beta", 3, &["contracts"], ""),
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
        &format!("{HDR}kind: host\nname: app\nlibraries:\n  - contracts\nservices:\n  - a\n"),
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
            &["contracts"],
            &format!("publishes:\n  - event: AEvent v1\n  - api: AApi v1 http\n{SYNC_B}"),
        ),
    );
    s.write(
        "src/Modules/B/service.cxd",
        &service("b", "Beta \"B\"", 3, &["contracts"], "publishes:\n  - event: BEvent v1\n  - api: BApi v1 http\nconsumes:\n  - from: a\n    mode: async\n    pattern: published-language\n    events: AEvent v1\n"),
    );
    s.write("docs/wiki/.keep", "");
    let root = s.root.to_string_lossy().into_owned();
    // a <-> b is a cycle, so `check` fails, but the pages still generate: they show what is declared.
    assert_eq!(run(&["pages", "--root", &root, "--check"]).0, 1);
    let (code, out) = run(&["pages", "--root", &root]);
    assert_eq!(code, 0, "{out}");
    let map = s.read("docs/wiki/Context-Map.md");
    assert!(map.contains("svc_a -->|\"ACL · sync\"| svc_b"), "{map}");
    assert!(
        map.contains("svc_b -.->|\"Published language · async\"| svc_a"),
        "{map}"
    );
    assert!(map.contains("svc_b[\"b<br/>Beta #quot;B#quot;\"]"), "{map}");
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
