//! `arch-topology check`, `plan` and the refusals of `up`, on the repository's own manifests (ARCH 9, JAM-676).
//! Starting the topology needs the .NET hosts built; CI runs that through the demo, `arch-topology-demo --scene all`.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn run(args: &[&str]) -> (i32, String, String) {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = arch_topology_cli::run(&args, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn manifest(name: &str) -> String {
    root()
        .join("topology")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

#[test]
fn the_full_split_is_valid() {
    let root = root().to_string_lossy().into_owned();
    let (code, out, err) = run(&["check", &manifest("full-split.cxt"), "--root", &root]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("topology full-split is valid: 7 units"),
        "{out}"
    );
}

#[test]
fn every_invalid_manifest_is_refused_with_its_location() {
    let root = root().to_string_lossy().into_owned();
    for (name, located) in [
        ("service-twice.cxt", ":14:14: duplicate-service: "),
        ("same-address.cxt", ":20:13: duplicate-address: "),
        ("same-route.cxt", ":20:9: duplicate-route: "),
    ] {
        let path = manifest(&format!("invalid/{name}"));
        for command in ["check", "up"] {
            let (code, out, err) = run(&[command, &path, "--root", &root]);
            assert_eq!(code, 1, "{command} {name}: {err}");
            assert!(
                err.starts_with(&format!("{path}{located}")),
                "{command} {name}: {err}"
            );
            assert!(
                !out.contains("ready"),
                "{command} {name} started something: {out}"
            );
        }
    }
}

#[test]
fn plan_prints_a_units_plan() {
    let (code, out, err) = run(&["plan", &manifest("full-split.cxt"), "--unit", "orders"]);
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[..5],
        [
            "plan 1",
            "topology full-split",
            "unit orders",
            "listen 127.0.0.1:8103",
            "router 127.0.0.1:8080"
        ]
    );
    assert_eq!(lines.iter().filter(|l| l.starts_with("peer ")).count(), 6);

    let (code, _, err) = run(&["plan", &manifest("full-split.cxt"), "--unit", "inventory"]);
    assert_eq!(code, 1);
    assert!(err.contains(": unknown-unit: "), "{err}");
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(run(&[]).0, 2);
    assert_eq!(run(&["deploy", &manifest("full-split.cxt")]).0, 2);
    assert_eq!(run(&["plan", &manifest("full-split.cxt")]).0, 2);
}
