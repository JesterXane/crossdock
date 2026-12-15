//! Rule 14: the golden files in `golden/topology/v1/` and `v3/` (wiki ARCH-Topology-Format, "Golden files"). Every
//! `<name>.cxt` has exactly one of `<name>.plans` (the plan of every process, separated by one blank line, with the
//! manifest's folder taken as `/topology`: in format 1 every unit in the order of `units`, in format 3 the registry's
//! nodes and then every unit's instances, each asked for by its instance id) or `<name>.error` (the error code and
//! position every later reader must report). Committed golden files are frozen by `crossdb-policy formats`.
//!
//! `ARCH_GOLDEN_WRITE=1` writes a missing `.plans` file, or for a file named `bad-*` a missing `.error` file, from
//! the current reader (never overwrites one), for a human to review before committing.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    version_dir(1)
}

fn version_dir(v: u32) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("golden/topology/v{v}"))
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .replace("\r\n", "\n")
}

fn plans(t: &arch_topology::Topology) -> String {
    t.processes()
        .iter()
        .map(|(service, i)| {
            let ask = if t.format == 1 {
                service
            } else {
                i.id.as_str()
            };
            arch_topology::plan_with(t, ask, "/topology", '/').unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn version_1_golden_files_give_their_plans_or_error() {
    let codes_seen = golden(1, 5, 25);
    for c in arch_topology::code::MANIFEST {
        if c == arch_topology::code::UNKNOWN_UNIT || c == arch_topology::code::AMBIGUOUS_UNIT {
            continue;
        }
        assert!(
            codes_seen.contains(c),
            "no golden file pins the error code {c}"
        );
    }
}

#[test]
fn version_3_golden_files_give_their_plans_or_error() {
    let codes_seen = golden(3, 3, 15);
    for c in [
        arch_topology::code::UNKNOWN_KEY,
        arch_topology::code::MISSING_KEY,
        arch_topology::code::BAD_VALUE,
        arch_topology::code::DUPLICATE_SERVICE,
        arch_topology::code::DUPLICATE_ADDRESS,
    ] {
        assert!(
            codes_seen.contains(c),
            "no format 3 golden file pins the error code {c}"
        );
    }
}

/// Checks every file of `v<version>/`; at least `min_ok` valid and `min_failed` invalid ones. Returns the codes seen.
fn golden(version: u32, min_ok: usize, min_failed: usize) -> BTreeSet<&'static str> {
    let dir = version_dir(version);
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    let mut names: Vec<String> = fs::read_dir(&dir)
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxt").map(str::to_string))
        .collect();
    names.sort();
    let mut codes_seen = BTreeSet::new();
    let (mut ok, mut failed) = (0, 0);
    for name in &names {
        let bytes = fs::read(dir.join(format!("{name}.cxt"))).unwrap();
        let plans_path = dir.join(format!("{name}.plans"));
        let error_path = dir.join(format!("{name}.error"));
        let result = arch_topology::parse(&bytes);
        if write && name.starts_with("bad-") && !plans_path.exists() && !error_path.exists() {
            let e = result.as_ref().expect_err(name);
            fs::write(&error_path, format!("{} {}\n", e.code, e.pos)).unwrap();
        }
        match (plans_path.exists(), error_path.exists()) {
            (true, true) => panic!("{name} has both a .plans and an .error file"),
            (false, true) => {
                let e = result.expect_err(name);
                assert_eq!(
                    format!("{} {}\n", e.code, e.pos),
                    read_text(&error_path),
                    "{name}: {e}"
                );
                codes_seen.insert(e.code);
                failed += 1;
            }
            (has_plans, false) => {
                let t = result.unwrap_or_else(|e| panic!("{name}: {e}"));
                let text = plans(&t);
                if !has_plans && write {
                    fs::write(&plans_path, &text).unwrap();
                } else {
                    assert!(has_plans, "{name} has neither a .plans nor an .error file");
                    assert_eq!(text, read_text(&plans_path), "{name}");
                }
                ok += 1;
            }
        }
    }
    assert!(
        ok >= min_ok && failed >= min_failed,
        "v{version}: {ok} valid and {failed} invalid files"
    );
    codes_seen
}

#[test]
fn a_service_with_several_instances_is_ambiguous_unit_at_1_1() {
    let t = arch_topology::parse(&fs::read(version_dir(3).join("example.cxt")).unwrap()).unwrap();
    let e = arch_topology::plan_with(&t, "sample", "/topology", '/').unwrap_err();
    assert_eq!(
        (e.code, e.pos.to_string().as_str()),
        ("ambiguous-unit", "1:1")
    );
    assert_eq!(
        e.message,
        "sample has 2 instances; ask for one by its instance id: sample@127.0.0.1:8201, sample@127.0.0.1:8202"
    );
    let e = arch_topology::plan_with(&t, "registry", "/topology", '/').unwrap_err();
    assert_eq!(e.code, "ambiguous-unit");
    let e = arch_topology::plan_with(&t, "pim@127.0.0.1:9999", "/topology", '/').unwrap_err();
    assert_eq!(e.code, "unknown-unit");
    assert!(arch_topology::plan_with(&t, "pim", "/topology", '/').is_ok());
}

#[test]
fn the_wiki_format_3_example_is_the_golden_example() {
    let page = read_text(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/wiki/ARCH-Topology-Format.md"),
    );
    let example = read_text(&version_dir(3).join("example.cxt"));
    assert!(
        page.contains(&format!("```\n{example}```")),
        "the page's format 3 example differs from v3/example.cxt"
    );
    let t = arch_topology::parse(example.as_bytes()).unwrap();
    let plan = arch_topology::plan_with(&t, "sample@127.0.0.1:8202", "/topology", '/').unwrap();
    assert!(
        page.contains(&format!("```\n{plan}```")),
        "the page's plan 2 example differs from the reader's plan:\n{plan}"
    );
}

#[test]
fn a_unit_the_manifest_lacks_is_unknown_unit_at_1_1() {
    let t = arch_topology::parse(&fs::read(dir().join("example.cxt")).unwrap()).unwrap();
    let e = arch_topology::plan_with(&t, "billing", "/topology", '/').unwrap_err();
    assert_eq!(
        (e.code, e.pos.to_string().as_str()),
        ("unknown-unit", "1:1")
    );
    assert_eq!(
        e.message,
        "the topology full-split has no unit billing; its units are pim, messaging, orders"
    );
}

#[test]
fn the_crlf_copy_gives_the_same_plans() {
    let lf = arch_topology::parse(&fs::read(dir().join("example.cxt")).unwrap()).unwrap();
    let crlf = arch_topology::parse(&fs::read(dir().join("example-crlf.cxt")).unwrap()).unwrap();
    assert_eq!(plans(&lf), plans(&crlf));
}

#[test]
fn the_wiki_example_is_the_golden_example() {
    let page = read_text(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/wiki/ARCH-Topology-Format.md"),
    );
    let example = read_text(&dir().join("example.cxt"));
    assert!(
        page.contains(&format!("```\n{example}```")),
        "the page's Example differs from example.cxt"
    );
}
