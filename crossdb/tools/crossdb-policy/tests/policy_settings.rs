//! `[workspace.metadata.policy]` (ARCH 1, JAM-668): a workspace's own layer list and sibling workspaces for path
//! dependencies. Each test builds small workspaces from scratch, so none copies the real `crossdb/` workspace.
#![forbid(unsafe_code)]

use crossdb_policy::report::Rule;
use crossdb_policy::scratch::Scratch;

/// Writes a workspace at `dir` (relative to the scratch root) with the given root-manifest extra text and crates
/// `(name, layer, dependencies text)`. Each crate's layer goes under `[package.metadata.<key>]`.
fn workspace(s: &Scratch, dir: &str, root_extra: &str, key: &str, crates: &[(&str, &str, &str)]) {
    s.write(
        &format!("{dir}/Cargo.toml"),
        &format!("[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n{root_extra}"),
    );
    let mut lock = String::from("version = 4\n");
    for (name, layer, deps) in crates {
        s.write(
            &format!("{dir}/crates/{name}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[package.metadata.{key}]\nlayer = \"{layer}\"\n\n[dependencies]\n{deps}"
            ),
        );
        s.write(
            &format!("{dir}/crates/{name}/src/lib.rs"),
            "//! A crate.\n#![forbid(unsafe_code)]\n",
        );
        lock.push_str(&format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\n"
        ));
    }
    s.write(&format!("{dir}/Cargo.lock"), &lock);
}

const ARCH_LAYERS: &str = "\n[workspace.metadata.policy]\nlayers = [\"foundation\", \"model\", \"catalog\", \"checks\"]\n";

#[test]
fn a_workspace_with_its_own_layers_passes_when_dependencies_point_down() {
    let s = Scratch::empty("policy-layers-ok").unwrap();
    workspace(
        &s,
        "arch",
        ARCH_LAYERS,
        "policy",
        &[
            ("lex", "foundation", ""),
            ("model", "model", "lex = { path = \"../lex\" }\n"),
            ("fit", "checks", "model = { path = \"../model\" }\n"),
            ("fuzz", "test", "fit = { path = \"../fit\" }\n"),
        ],
    );
    let report = crossdb_policy::check(&s.path("arch"));
    assert!(report.is_clean(), "{:#?}", report.findings);
    assert_eq!(report.crates, 4);
}

#[test]
fn a_workspace_with_its_own_layers_fails_an_upward_dependency_and_names_its_layers() {
    let s = Scratch::empty("policy-layers-up").unwrap();
    workspace(
        &s,
        "arch",
        ARCH_LAYERS,
        "policy",
        &[
            ("lex", "foundation", "fit = { path = \"../fit\" }\n"),
            ("fit", "checks", ""),
        ],
    );
    let report = crossdb_policy::check(&s.path("arch"));
    let f = report.of(Rule::Layering);
    assert_eq!(f.len(), 1, "{:#?}", report.findings);
    assert_eq!(f[0].file, "crates/lex/Cargo.toml");
    assert!(
        f[0].message
            .contains("lex (foundation, layer 0) depends on fit (checks, layer 3)"),
        "{}",
        f[0].message
    );
    assert!(
        f[0].message
            .contains("foundation < model < catalog < checks")
    );
}

#[test]
fn with_its_own_layers_a_crate_must_use_the_policy_key_and_a_listed_layer() {
    let s = Scratch::empty("policy-layers-key").unwrap();
    workspace(
        &s,
        "arch",
        ARCH_LAYERS,
        "crossdb",
        &[("lex", "platform", "")],
    );
    let report = crossdb_policy::check(&s.path("arch"));
    let f = report.of(Rule::Layering);
    assert_eq!(f.len(), 1, "{:#?}", report.findings);
    assert!(
        f[0].message
            .contains("Add [package.metadata.policy] layer = \"...\" with one of: foundation, model, catalog, checks, test, tool, demo"),
        "{}",
        f[0].message
    );

    let s = Scratch::empty("policy-layers-unknown").unwrap();
    workspace(
        &s,
        "arch",
        ARCH_LAYERS,
        "policy",
        &[("lex", "platform", "")],
    );
    let report = crossdb_policy::check(&s.path("arch"));
    let f = report.of(Rule::Layering);
    assert_eq!(f.len(), 1, "{:#?}", report.findings);
    assert!(
        f[0].message
            .contains("declares the unknown layer \"platform\"")
    );
}

#[test]
fn bad_policy_settings_fail_closed() {
    let s = Scratch::empty("policy-bad").unwrap();
    workspace(
        &s,
        "arch",
        "\n[workspace.metadata.policy]\nlayers = [\"core\", \"test\", \"core\", \"Up\"]\npath-workspaces = [\"../nowhere\"]\nlayer = \"x\"\n",
        "policy",
        &[("lex", "tool", "")],
    );
    let report = crossdb_policy::check(&s.path("arch"));
    let messages: Vec<&str> = report
        .of(Rule::Manifest)
        .iter()
        .map(|f| f.message.as_str())
        .collect();
    for needle in [
        "\"test\" is built in",
        "\"core\" is listed twice",
        "\"Up\" must be lowercase",
        "path-workspaces: \"../nowhere\" must be a relative path",
        "layer is not a policy setting",
    ] {
        assert!(
            messages.iter().any(|m| m.contains(needle)),
            "no finding contains {needle:?}: {messages:#?}"
        );
    }
}

#[test]
fn a_path_dependency_into_a_listed_sibling_workspace_passes() {
    let s = Scratch::empty("policy-sibling-ok").unwrap();
    workspace(
        &s,
        "crossdb",
        "",
        "crossdb",
        &[("crossdb-fuzz", "test", "")],
    );
    workspace(
        &s,
        "arch",
        &format!("{ARCH_LAYERS}path-workspaces = [\"../crossdb\"]\n"),
        "policy",
        &[(
            "arch-fuzz",
            "test",
            "crossdb-fuzz = { path = \"../../../crossdb/crates/crossdb-fuzz\" }\n",
        )],
    );
    // Cargo.lock lists the sibling's crate too, with no source.
    s.append(
        "arch/Cargo.lock",
        "\n[[package]]\nname = \"crossdb-fuzz\"\nversion = \"0.1.0\"\n",
    );
    let report = crossdb_policy::check(&s.path("arch"));
    assert!(report.is_clean(), "{:#?}", report.findings);
}

#[test]
fn a_path_dependency_into_an_unlisted_workspace_fails() {
    let s = Scratch::empty("policy-sibling-unlisted").unwrap();
    workspace(
        &s,
        "crossdb",
        "",
        "crossdb",
        &[("crossdb-fuzz", "test", "")],
    );
    workspace(
        &s,
        "arch",
        ARCH_LAYERS,
        "policy",
        &[(
            "arch-fuzz",
            "test",
            "crossdb-fuzz = { path = \"../../../crossdb/crates/crossdb-fuzz\" }\n",
        )],
    );
    let report = crossdb_policy::check(&s.path("arch"));
    let f = report.of(Rule::StdOnly);
    assert_eq!(f.len(), 1, "{:#?}", report.findings);
    assert!(f[0].message.contains("is not a member of the workspace"));
}

#[test]
fn a_registry_dependency_in_a_sibling_workspace_fails_with_its_path() {
    let s = Scratch::empty("policy-sibling-registry").unwrap();
    workspace(
        &s,
        "crossdb",
        "",
        "crossdb",
        &[("crossdb-fuzz", "test", "serde = \"1\"\n")],
    );
    workspace(
        &s,
        "arch",
        &format!("{ARCH_LAYERS}path-workspaces = [\"../crossdb\"]\n"),
        "policy",
        &[("lex", "foundation", "")],
    );
    let report = crossdb_policy::check(&s.path("arch"));
    let f = report.of(Rule::StdOnly);
    assert_eq!(f.len(), 1, "{:#?}", report.findings);
    assert_eq!(f[0].file, "../crossdb/crates/crossdb-fuzz/Cargo.toml");
    assert!(f[0].message.contains("registry version \"1\""));
}

#[test]
fn sibling_workspaces_are_followed_transitively_and_cycles_end() {
    let s = Scratch::empty("policy-sibling-chain").unwrap();
    workspace(
        &s,
        "crossdb",
        "\n[workspace.metadata.policy]\npath-workspaces = [\"../orm\"]\n",
        "crossdb",
        &[("crossdb-fuzz", "test", "")],
    );
    workspace(
        &s,
        "arch",
        &format!("{ARCH_LAYERS}path-workspaces = [\"../crossdb\"]\n"),
        "policy",
        &[(
            "arch-fuzz",
            "test",
            "crossdb-fuzz = { path = \"../../../crossdb/crates/crossdb-fuzz\" }\n",
        )],
    );
    s.append(
        "arch/Cargo.lock",
        "\n[[package]]\nname = \"crossdb-fuzz\"\nversion = \"0.1.0\"\n",
    );
    workspace(
        &s,
        "orm",
        &format!("{ARCH_LAYERS}path-workspaces = [\"../arch\"]\n"),
        "policy",
        &[(
            "orm-schema",
            "foundation",
            "arch-fuzz = { path = \"../../../arch/crates/arch-fuzz\" }\n",
        )],
    );
    // orm's lock lists arch-fuzz and, through it, crossdb-fuzz.
    s.append(
        "orm/Cargo.lock",
        "\n[[package]]\nname = \"arch-fuzz\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"crossdb-fuzz\"\nversion = \"0.1.0\"\n",
    );
    let report = crossdb_policy::check(&s.path("orm"));
    assert!(report.is_clean(), "{:#?}", report.findings);
}

#[test]
fn an_empty_layer_list_allows_only_the_built_in_layers() {
    // ORM 1 (JAM-958): `orm/` starts with `layers = []`; each later ticket adds its own layer.
    let s = Scratch::empty("policy-layers-empty").unwrap();
    let empty = "\n[workspace.metadata.policy]\nlayers = []\n";
    workspace(
        &s,
        "orm",
        empty,
        "policy",
        &[("gates", "test", ""), ("tool", "tool", "")],
    );
    let report = crossdb_policy::check(&s.path("orm"));
    assert!(report.is_clean(), "{:#?}", report.findings);
    let s = Scratch::empty("policy-layers-empty-bad").unwrap();
    workspace(&s, "orm", empty, "policy", &[("core", "model", "")]);
    let report = crossdb_policy::check(&s.path("orm"));
    assert!(
        !report.is_clean(),
        "a crate in a layer the empty list doesn't name is refused"
    );
}
