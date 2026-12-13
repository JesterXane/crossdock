//! `arch-scaffold` on scratch repositories: the rendered template against its snapshot, `new`'s name checks and
//! rollback, the edits to shared files, `drift`, and the command line. The full `new` (with `cargo update` and
//! `dotnet test`) runs on a copy of the repository in CI's scaffold step and in the demo (ARCH 5, decision 9).
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use arch_scaffold::{FileDrift, NewOptions, Params};
use crossdb_policy::scratch::Scratch;

fn snapshots() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("snapshots/foo")
}

/// The rendered template for `foo` with the defaults equals `snapshots/foo/`, file for file. Each snapshot file has
/// the suffix `.snap`, so no tool reads it as a real descriptor, catalog, manifest or Rust source.
/// `ARCH_SNAPSHOT_WRITE=1` rewrites the snapshot for review.
#[test]
fn the_rendered_template_matches_its_snapshot() {
    let files = arch_scaffold::render(&Params::defaults("foo")).unwrap();
    assert_eq!(files.len(), arch_scaffold::TEMPLATE.len());
    let write = std::env::var_os("ARCH_SNAPSHOT_WRITE").is_some();
    for (path, text) in &files {
        let snap = snapshots().join(format!("{path}.snap"));
        if write {
            fs::create_dir_all(snap.parent().unwrap()).unwrap();
            fs::write(&snap, text).unwrap();
            continue;
        }
        let want = fs::read_to_string(&snap)
            .unwrap_or_else(|e| panic!("{}: {e} (run with ARCH_SNAPSHOT_WRITE=1)", snap.display()))
            .replace("\r\n", "\n");
        assert_eq!(*text, want, "{path} differs from its snapshot");
        assert_eq!(
            arch_scaffold::header_version(text),
            Some(arch_scaffold::VERSION),
            "{path} has no template header"
        );
    }
}

#[test]
fn every_name_length_renders_and_every_placeholder_is_known() {
    for name in ["a", "foo", "abcdefghijklmnopqrstuvwxyz012345"] {
        let p = Params {
            context: "Some long context name with-dashes".into(),
            ..Params::defaults(name)
        };
        let files = arch_scaffold::render(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
        for (path, text) in files {
            assert!(
                !text.contains("%%"),
                "{name}: {path} has an unrendered placeholder"
            );
        }
    }
    let e = arch_scaffold::render_text("x %%nope%% y", &Default::default()).unwrap_err();
    assert!(
        e.contains("'%%nope%%' is not a template placeholder"),
        "{e}"
    );
}

#[test]
fn names_and_parameters_are_checked() {
    for bad in [
        "", "Foo", "1foo", "foo-bar", "foo_bar", "kernel", "chassis", "std", "fn", "self",
    ] {
        assert!(arch_scaffold::check_name(bad).is_err(), "{bad}");
    }
    assert!(arch_scaffold::check_name(&"a".repeat(33)).is_err());
    assert!(arch_scaffold::check_context("Order \"to\" cash").is_err());
    assert!(arch_scaffold::check_context(" lead").is_err());
    assert!(arch_scaffold::check_owner("team#1").is_err());
    let mut p = Params::defaults("foo");
    p.tier = 4;
    assert!(p.check().is_err());
    p.tier = 1;
    p.port = 0;
    assert!(p.check().is_err());
}

/// A scratch repository holding the files `new` edits.
fn edited_files(s: &Scratch, members: &str) {
    s.write("arch/Cargo.toml", &format!("[workspace]\n{members}\n"));
    s.write("arch/Cargo.lock", "version = 4\n");
    s.write(
        "Crossdock.slnx",
        "<Solution>\n  <Folder Name=\"/src/\">\n    <Project Path=\"src/Crossdock.Kernel/Crossdock.Kernel.csproj\" />\n  </Folder>\n  <Folder Name=\"/src/Modules/\">\n    <Project Path=\"src/Modules/Crossdock.Pim/Crossdock.Pim.csproj\" />\n  </Folder>\n</Solution>\n",
    );
    s.write(
        "tests/Crossdock.ContractIdl.Tests/Crossdock.ContractIdl.Tests.csproj",
        "<Project>\n  <ItemGroup>\n    <ProjectReference Include=\"..\\..\\src\\Crossdock.Kernel\\Crossdock.Kernel.csproj\" />\n  </ItemGroup>\n</Project>\n",
    );
    for page in ["Context-Map", "Services", "Problem-Types"] {
        s.write(&format!("docs/wiki/{page}.md"), "# page\n");
    }
}

#[test]
fn a_failure_part_way_undoes_every_change() {
    let s = Scratch::empty("arch-scaffold").unwrap();
    // No `members = [` line, so joining the workspace fails after the template files are written.
    edited_files(&s, "resolver = \"3\"");
    let before: Vec<String> = arch_scaffold::EDITED.iter().map(|e| s.read(e)).collect();
    let e = arch_scaffold::new(
        &s.path(""),
        &Params::defaults("foo"),
        NewOptions {
            dotnet: false,
            log: Box::new(|_| {}),
        },
    )
    .unwrap_err();
    assert!(e.contains("no 'members = [' line"), "{e}");
    assert!(e.contains("Nothing was changed"), "{e}");
    assert!(!s.path("arch/services/foo").exists());
    assert!(!s.path("contracts/foo.cxi").exists());
    let after: Vec<String> = arch_scaffold::EDITED.iter().map(|e| s.read(e)).collect();
    assert_eq!(before, after);
}

#[test]
fn a_taken_name_is_refused_before_anything_is_written() {
    let s = Scratch::empty("arch-scaffold").unwrap();
    edited_files(&s, "members = [\"crates/*\"]");
    s.write("contracts/foo.cxi", "package foo 1.0.0;\n");
    s.write("src/Crossdock.Foo.Contracts/x.txt", "");
    let e = arch_scaffold::new(
        &s.path(""),
        &Params::defaults("foo"),
        NewOptions {
            dotnet: false,
            log: Box::new(|_| {}),
        },
    )
    .unwrap_err();
    assert!(e.contains("the name foo is taken"), "{e}");
    assert!(e.contains("contracts/foo.cxi already exists"), "{e}");
    assert!(
        e.contains("src/Crossdock.Foo.Contracts already exists"),
        "{e}"
    );
    assert!(!s.path("arch/services").exists());
}

#[test]
fn the_shared_files_are_joined_once_in_the_right_place() {
    let s = Scratch::empty("arch-scaffold").unwrap();
    edited_files(&s, "members = [\"contracts/*\", \"crates/*\"]");
    let root = s.path("");
    for _ in 0..2 {
        arch_scaffold::join_workspace(&root).unwrap();
        arch_scaffold::join_solution(&root, "src/Crossdock.Foo.Contracts").unwrap();
        arch_scaffold::join_contract_tests(&root, "src/Crossdock.Foo.Contracts").unwrap();
    }
    assert!(
        s.read("arch/Cargo.toml")
            .contains("members = [\"contracts/*\", \"crates/*\", \"services/*\"]")
    );
    let slnx = s.read("Crossdock.slnx");
    let entry =
        "    <Project Path=\"src/Crossdock.Foo.Contracts/Crossdock.Foo.Contracts.csproj\" />\n";
    assert_eq!(slnx.matches(entry).count(), 1, "{slnx}");
    // In the /src/ folder, not /src/Modules/.
    assert!(
        slnx.find(entry).unwrap() < slnx.find("/src/Modules/").unwrap(),
        "{slnx}"
    );
    let csproj = s.read("tests/Crossdock.ContractIdl.Tests/Crossdock.ContractIdl.Tests.csproj");
    assert_eq!(
        csproj
            .matches("<ProjectReference Include=\"..\\..\\src\\Crossdock.Foo.Contracts\\Crossdock.Foo.Contracts.csproj\" />")
            .count(),
        1,
        "{csproj}"
    );
}

/// Writes the rendered template for `p` into the scratch repository, as `new` would.
fn scaffolded(p: &Params) -> Scratch {
    let s = Scratch::empty("arch-scaffold").unwrap();
    for (path, text) in arch_scaffold::render(p).unwrap() {
        s.write(&path, &text);
    }
    s
}

#[test]
fn drift_is_empty_for_a_fresh_service_and_reads_its_parameters() {
    let p = Params {
        context: "Returns".into(),
        owner: "returns-team".into(),
        tier: 2,
        port: 9090,
        ..Params::defaults("ret")
    };
    let s = scaffolded(&p);
    let d = arch_scaffold::drift(&s.path(""), "ret").unwrap();
    assert_eq!(d.params, p);
    assert!(!d.drifted(), "{}", d.report());
    assert!(
        d.report()
            .contains("0 of 10 template files differ; 0 extra files.")
    );
}

#[test]
fn drift_reports_edits_old_versions_missing_and_extra_files() {
    let s = scaffolded(&Params::defaults("foo"));
    // An older template version with one line changed.
    let lib = s.read("arch/services/foo/src/lib.rs");
    let old = lib
        .replacen("template service/1 ", "template service/0 ", 1)
        .replace("\"Sample item 1\"", "\"First item\"");
    s.write("arch/services/foo/src/lib.rs", &old);
    fs::remove_file(s.path("arch/services/foo/tests/contract.rs")).unwrap();
    s.write("arch/services/foo/README.md", "notes\n");
    s.write("arch/services/foo/target/debug/junk", "");
    let d = arch_scaffold::drift(&s.path(""), "foo").unwrap();
    assert!(d.drifted());
    let lib_drift = &d
        .files
        .iter()
        .find(|(p, _)| p == "arch/services/foo/src/lib.rs")
        .unwrap()
        .1;
    match lib_drift {
        FileDrift::Differs { version, diff } => {
            assert_eq!(*version, Some(0));
            assert!(
                diff.contains("-                name: \"Sample item 1\".to_string(),"),
                "{diff}"
            );
            assert!(
                diff.contains("+                name: \"First item\".to_string(),"),
                "{diff}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(d.files.contains(&(
        "arch/services/foo/tests/contract.rs".into(),
        FileDrift::Missing
    )));
    assert_eq!(d.extra, ["arch/services/foo/README.md"]);
    let r = d.report();
    assert!(
        r.contains("differs  arch/services/foo/src/lib.rs (generated from service/0; the current template is service/1)"),
        "{r}"
    );
    assert!(
        r.contains("missing  arch/services/foo/tests/contract.rs"),
        "{r}"
    );
    assert!(
        r.contains("extra    arch/services/foo/README.md (not in the template)"),
        "{r}"
    );
    assert!(
        r.contains("2 of 10 template files differ; 1 extra files."),
        "{r}"
    );
}

fn cli(args: &[&str]) -> (i32, String, String) {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = arch_scaffold::cli::run(&args, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn the_command_line_exit_codes() {
    assert_eq!(cli(&[]).0, 2);
    assert_eq!(cli(&["make", "foo"]).0, 2);
    assert_eq!(cli(&["new"]).0, 2);
    assert_eq!(cli(&["new", "Foo"]).0, 2);
    assert_eq!(cli(&["new", "foo", "--tier", "7"]).0, 2);
    let (code, _, err) = cli(&["drift", "foo", "--tier", "2"]);
    assert_eq!(code, 2);
    assert!(err.contains("--tier is an option of new only"), "{err}");

    let s = scaffolded(&Params::defaults("foo"));
    let root = s.path("");
    let root = root.to_str().unwrap();
    let (code, out, _) = cli(&["drift", "foo", "--root", root]);
    assert_eq!(code, 0, "{out}");
    s.write("arch/services/foo/README.md", "notes\n");
    assert_eq!(cli(&["drift", "foo", "--root", root]).0, 1);
    assert_eq!(cli(&["drift", "bar", "--root", root]).0, 2);
}
