//! The `arch-artifact` binary end to end: keygen, build from a format 3 descriptor, show, verify, and the refusals.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("arch-artifact-cli-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn tool(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arch-artifact"))
        .args(args)
        .output()
        .unwrap()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

const DESCRIPTOR: &str = "format: 3
kind: service
name: probe
context: Testing
owner: arch
tier: 3
run:
  runtime: static-native
  entry: bin/probe
  env:
    - Z=1
    - A=2
  cpu:
    weight: 100
    quota: 50ms
    period: 100ms
  memory: 64MiB
  io-weight: 100
  pids: 16
  ports:
    - udp 9
    - tcp 9
  identity: probe.crossdock
";

#[test]
fn keygen_build_show_verify_and_refusals() {
    let d = scratch("e2e");
    let key = d.join("signing.key");
    let out = tool(&["keygen", "--out", s(&key)]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let public = String::from_utf8(out.stdout).unwrap();
    let trusted = d.join("trusted-keys");
    fs::write(&trusted, &public).unwrap();
    // keygen never overwrites.
    assert_eq!(tool(&["keygen", "--out", s(&key)]).status.code(), Some(2));

    let app = d.join("app");
    fs::create_dir_all(app.join("bin")).unwrap();
    fs::write(app.join("bin/probe"), b"probe binary").unwrap();
    fs::write(app.join("README"), b"notes").unwrap();
    let desc = d.join("service.cxd");
    fs::write(&desc, DESCRIPTOR).unwrap();
    let source = d.join("source");
    let build = |release: &str| {
        tool(&[
            "build",
            "--descriptor",
            s(&desc),
            "--dir",
            s(&app),
            "--release",
            release,
            "--key",
            s(&key),
            "--source",
            s(&source),
        ])
    };
    let out = build("r1");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let artifact = source.join("artifacts/probe/r1.cxa");
    assert!(artifact.is_file());
    // Rebuilding the same release with the same files writes the same bytes (Ed25519 is deterministic): accepted.
    assert!(build("r1").status.success());

    let out = tool(&["show", "--trusted", s(&trusted), s(&artifact)]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    for line in [
        "unit probe",
        "release r1",
        "entry bin/probe",
        "env A=2",
        "cpu-quota-us 50000",
        "cpu-period-us 100000",
        "memory-max 67108864",
        "port tcp 9",
        "identity probe.crossdock",
    ] {
        assert!(text.contains(line), "missing {line:?} in\n{text}");
    }
    // Sorted for the manifest: A before Z, tcp before udp.
    assert!(text.find("env A=2").unwrap() < text.find("env Z=1").unwrap());
    assert!(text.find("port tcp 9").unwrap() < text.find("port udp 9").unwrap());
    // The entry is executable even though the folder's file has no execute bit (it is the entry).
    assert!(text.contains(" bin/probe\n") && text.contains("file 555 12 "));

    let out = tool(&[
        "verify",
        "--trusted",
        s(&trusted),
        "--source",
        s(&source),
        s(&artifact),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A tampered blob in the source is refused by verify.
    let blobs: Vec<PathBuf> = walk(&source.join("blobs"));
    let blob = blobs
        .iter()
        .find(|p| fs::read(p).unwrap() == b"notes")
        .unwrap();
    set_writable(blob);
    fs::write(blob, b"NOTES").unwrap();
    let out = tool(&[
        "verify",
        "--trusted",
        s(&trusted),
        "--source",
        s(&source),
        s(&artifact),
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A key nobody trusts, and a flipped byte, are refused by show.
    let other = d.join("other-trusted");
    fs::write(&other, format!("{}\n", "ab".repeat(32))).unwrap();
    assert_eq!(
        tool(&["show", "--trusted", s(&other), s(&artifact)])
            .status
            .code(),
        Some(1)
    );
    let mut bytes = fs::read(&artifact).unwrap();
    bytes[10] ^= 1;
    let bad = d.join("bad.cxa");
    fs::write(&bad, bytes).unwrap();
    let out = tool(&["show", "--trusted", s(&trusted), s(&bad)]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("bad-signature"));

    // A different file under an existing release is refused: releases are immutable.
    fs::write(app.join("README"), b"changed").unwrap();
    let out = build("r1");
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn build_refuses_a_descriptor_without_run_and_usage_errors_exit_2() {
    let d = scratch("norun");
    let key = d.join("k");
    assert!(tool(&["keygen", "--out", s(&key)]).status.success());
    let desc = d.join("service.cxd");
    fs::write(&desc, "format: 1\nkind: library\nname: x\nowner: y\n").unwrap();
    fs::create_dir_all(d.join("app")).unwrap();
    let out = tool(&[
        "build",
        "--descriptor",
        s(&desc),
        "--dir",
        s(&d.join("app")),
        "--release",
        "1",
        "--key",
        s(&key),
        "--source",
        s(&d.join("src")),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no run: section"));
    assert_eq!(tool(&[]).status.code(), Some(2));
    assert_eq!(tool(&["build", "--bogus", "x"]).status.code(), Some(2));
    assert_eq!(tool(&["show"]).status.code(), Some(2));
}

#[test]
fn key_files_are_read_strictly() {
    use arch_artifact::keyfile;
    let d = scratch("keys");
    let good = format!("{}{}", keyfile::PREFIX, "0f".repeat(32));
    for (name, text, ok) in [
        ("lf", format!("{good}\n"), true),
        ("bare", good.clone(), true),
        ("crlf", format!("{good}\r\n"), false),
        (
            "upper",
            format!("{}{}\n", keyfile::PREFIX, "0F".repeat(32)),
            false,
        ),
        (
            "short",
            format!("{}{}\n", keyfile::PREFIX, "0f".repeat(31)),
            false,
        ),
        ("two-lines", format!("{good}\n{good}\n"), false),
        (
            "prefix",
            format!("cxa-ed25519-seed-2 {}\n", "0f".repeat(32)),
            false,
        ),
    ] {
        let p = d.join(name);
        fs::write(&p, text).unwrap();
        restrict(&p);
        assert_eq!(keyfile::read(&p).is_ok(), ok, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_key_file_others_can_read_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let d = scratch("mode");
    let p = d.join("k");
    let key = arch_artifact::keyfile::create(&p).unwrap();
    assert_eq!(
        fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        arch_artifact::keyfile::read(&p).unwrap().public_key(),
        key.public_key()
    );
    fs::set_permissions(&p, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(arch_artifact::keyfile::read(&p).is_err());
}

#[cfg(unix)]
fn restrict(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(0o600)).unwrap();
}
#[cfg(not(unix))]
fn restrict(_: &Path) {}

#[allow(clippy::permissions_set_readonly_false)]
fn set_writable(p: &Path) {
    let mut perm = fs::metadata(p).unwrap().permissions();
    perm.set_readonly(false);
    fs::set_permissions(p, perm).unwrap();
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}
