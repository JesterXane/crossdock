//! Rule 14: the format-1 golden files in `golden/artifact/v1/`. Every `<name>.cxa` has exactly one of `<name>.model`
//! (the canonical model it opens to, `arch_artifact::manifest::canonical`) or `<name>.error` (the error code every
//! later reader must report). `trusted-keys` lists the public keys a reader trusts, one hex key per line. Committed
//! golden files are frozen by `crossdb-policy formats --root arch`.
//!
//! `ARCH_GOLDEN_WRITE=1` writes every missing file of the set below (never overwrites one), for a human to review
//! before committing. Ed25519 signing is deterministic (RFC 8032), so the set's bytes are the same on every run.
#![forbid(unsafe_code)]

use arch_artifact::manifest::{
    self, ExtraSyscall, FileEntry, Manifest, Protocol, Resources, Runtime,
};
use arch_artifact::signed::{self, hex, open, seal};
use crossdb_crypto::ed25519::SigningKey;
use crossdb_crypto::sha512::Sha512;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/artifact/v1")
}

/// The golden signing key, and a key no reader trusts. Test keys only: their seeds are public.
fn golden_key() -> SigningKey {
    SigningKey::from_seed(&[0x47; 32])
}
fn stranger_key() -> SigningKey {
    SigningKey::from_seed(&[0x55; 32])
}

fn file(path: &str, executable: bool, content: &[u8]) -> FileEntry {
    FileEntry {
        path: path.into(),
        executable,
        size: content.len() as u64,
        sha512: Sha512::digest(content),
    }
}

fn resources() -> Resources {
    Resources {
        cpu_weight: 100,
        cpu_quota_us: 200_000,
        cpu_period_us: 100_000,
        memory_max: 512 << 20,
        io_weight: 100,
        pids_max: 256,
    }
}

/// The example of the wiki page's tables: a static native server.
fn server() -> Manifest {
    Manifest {
        unit: "crossdb-server".into(),
        release: "2026.12.09-1".into(),
        runtime: Runtime::StaticNative,
        entry: "bin/crossdb-server".into(),
        args: vec![
            "--data".into(),
            "/data".into(),
            String::new(),
            "a b ~ \"q\"".into(),
        ],
        env: vec![
            ("CROSSDB_LOG".into(), "info".into()),
            ("TZ".into(), "UTC".into()),
        ],
        resources: resources(),
        ports: vec![
            (Protocol::Tcp, 7400),
            (Protocol::Udp, 7400),
            (Protocol::Udp, 7401),
        ],
        identity: "crossdb-server.crossdock".into(),
        extra_syscalls: vec![
            ExtraSyscall {
                name: "io_uring_enter".into(),
                reason: "DB 3 runtime submits I/O".into(),
            },
            ExtraSyscall {
                name: "io_uring_setup".into(),
                reason: "DB 3 runtime creates its rings".into(),
            },
        ],
        files: vec![
            file("bin/crossdb-server", true, b"server"),
            file("etc/crossdb.conf", false, b"conf"),
        ],
    }
}

fn minimal() -> Manifest {
    Manifest {
        unit: "a".into(),
        release: "1".into(),
        runtime: Runtime::StaticNative,
        entry: "a".into(),
        args: vec![],
        env: vec![],
        resources: Resources {
            cpu_weight: 1,
            cpu_quota_us: 0,
            cpu_period_us: 1000,
            memory_max: 4096,
            io_weight: 1,
            pids_max: 1,
        },
        ports: vec![],
        identity: "a".into(),
        extra_syscalls: vec![],
        files: vec![file("a", true, b"")],
    }
}

fn dotnet() -> Manifest {
    let mut m = server();
    m.unit = "crossdock-app".into();
    m.release = "1.0.0_rc.2".into();
    m.runtime = Runtime::DotnetSelfContained;
    m.entry = "Crossdock.App".into();
    m.args = vec![];
    m.env = vec![
        ("ASPNETCORE_URLS".into(), "http://0.0.0.0:8080".into()),
        ("DOTNET_gcServer".to_uppercase(), "1".into()),
    ];
    m.ports = vec![(Protocol::Tcp, 8080)];
    m.identity = "crossdock-app.crossdock".into();
    m.extra_syscalls = vec![];
    m.files = vec![
        file("Crossdock.App", true, b"apphost"),
        file("Crossdock.App.dll", false, b"app"),
        file("Crossdock.App.runtimeconfig.json", false, b"{}"),
        file("System.Private.CoreLib.dll", false, b"corelib"),
        file("libSystem.Native.so", false, b"native"),
        file("runtimes/linux-x64/native/libclrjit.so", false, b"jit"),
        file("wwwroot/css/site+v2@1x.css", false, b"css"),
    ];
    m
}

fn largest() -> Manifest {
    let mut m = minimal();
    m.unit = format!("z{}", "9".repeat(62));
    m.release = "R".repeat(64);
    m.resources = Resources {
        cpu_weight: 10000,
        cpu_quota_us: u32::MAX,
        cpu_period_us: 1_000_000,
        memory_max: u64::MAX - 4095,
        io_weight: 10000,
        pids_max: u32::MAX,
    };
    m.ports = vec![(Protocol::Tcp, 1), (Protocol::Udp, 65535)];
    m.identity = "x".repeat(253);
    m.files[0].size = u64::MAX;
    m
}

/// Signs arbitrary manifest bytes with `key`, building the signature block by hand.
fn sign_raw(body: &[u8], key: &SigningKey) -> Vec<u8> {
    let mut out = body.to_vec();
    out.extend_from_slice(&signed::SIG_MAGIC);
    out.extend_from_slice(&[1, 0, 0, 0]);
    out.extend_from_slice(&key.public_key());
    out.extend_from_slice(&key.sign(&Sha512::digest(body)));
    out
}

fn bad(change: impl FnOnce(&mut Manifest)) -> Vec<u8> {
    let mut m = server();
    change(&mut m);
    sign_raw(&m.encode_unchecked(), &golden_key())
}

fn patched(at: usize, bytes: &[u8]) -> Vec<u8> {
    let mut b = server().encode_unchecked();
    b[at..at + bytes.len()].copy_from_slice(bytes);
    sign_raw(&b, &golden_key())
}

/// The golden set: name, artifact bytes, and `Ok(())` for a valid file or `Err(code)`.
fn golden_set() -> Vec<(&'static str, Vec<u8>, Result<(), &'static str>)> {
    let k = golden_key();
    let ok = |name, m: Manifest| (name, seal(&m, &k).unwrap(), Ok(()));
    let mut flipped = seal(&server(), &k).unwrap();
    flipped[30] ^= 0x01;
    let mut block = seal(&server(), &k).unwrap();
    let n = block.len();
    block[n - 104] = b'X';
    let mut block_format = seal(&server(), &k).unwrap();
    block_format[n - 100] = 2;
    let body = server().encode_unchecked();
    let runtime_at = 8 + 2 + server().unit.len() + 2 + server().release.len();
    let mut trailing = body.clone();
    trailing.push(0);
    let mut too_many_args = body.clone();
    let args_at = runtime_at + 1 + 2 + server().entry.len();
    too_many_args[args_at..args_at + 2].copy_from_slice(&257u16.to_le_bytes());
    let mut non_ascii = server();
    non_ascii.release = "caf\u{e9}".into();
    vec![
        ok("server", server()),
        ok("minimal", minimal()),
        ok("dotnet", dotnet()),
        ok("largest", largest()),
        ("too-small", vec![0; signed::MIN_LEN - 1], Err("bad-size")),
        ("bad-block-magic", block, Err("bad-signature-block")),
        ("bad-block-format", block_format, Err("bad-signature-block")),
        (
            "untrusted-key",
            seal(&server(), &stranger_key()).unwrap(),
            Err("untrusted-key"),
        ),
        ("tampered-manifest", flipped, Err("bad-signature")),
        (
            "truncated",
            sign_raw(&body[..body.len() - 1], &k),
            Err("truncated"),
        ),
        ("bad-magic", patched(0, b"CXAX"), Err("bad-magic")),
        ("format-2", patched(4, &[2, 0]), Err("unsupported-format")),
        (
            "reserved-set",
            patched(6, &[0, 1]),
            Err("reserved-not-zero"),
        ),
        (
            "unit-uppercase",
            bad(|m| m.unit = "Crossdb".into()),
            Err("bad-text"),
        ),
        (
            "release-non-ascii",
            sign_raw(&non_ascii.encode_unchecked(), &k),
            Err("bad-text"),
        ),
        (
            "env-name-digit-first",
            bad(|m| m.env[0].0 = "1X".into()),
            Err("bad-text"),
        ),
        ("args-257", sign_raw(&too_many_args, &k), Err("too-many")),
        ("no-files", bad(|m| m.files.clear()), Err("too-many")),
        ("runtime-3", patched(runtime_at, &[3]), Err("out-of-range")),
        (
            "cpu-weight-0",
            bad(|m| m.resources.cpu_weight = 0),
            Err("out-of-range"),
        ),
        (
            "memory-not-pages",
            bad(|m| m.resources.memory_max = 4097),
            Err("out-of-range"),
        ),
        ("port-0", bad(|m| m.ports[0].1 = 0), Err("out-of-range")),
        ("env-unsorted", bad(|m| m.env.reverse()), Err("not-sorted")),
        (
            "ports-duplicate",
            bad(|m| m.ports[1] = m.ports[0]),
            Err("not-sorted"),
        ),
        (
            "syscalls-unsorted",
            bad(|m| m.extra_syscalls.reverse()),
            Err("not-sorted"),
        ),
        (
            "files-unsorted",
            bad(|m| m.files.reverse()),
            Err("not-sorted"),
        ),
        (
            "path-dot-dot",
            bad(|m| m.files[1].path = "etc/../x".into()),
            Err("bad-path"),
        ),
        (
            "path-absolute",
            bad(|m| m.files[1].path = "/etc".into()),
            Err("bad-path"),
        ),
        (
            "path-prefix",
            bad(|m| {
                m.files = vec![
                    file("a", true, b"a"),
                    file("a-x", false, b"b"),
                    file("a/b", false, b"c"),
                ];
                m.entry = "a".into();
            }),
            Err("path-prefix"),
        ),
        (
            "entry-not-executable",
            bad(|m| m.entry = "etc/crossdb.conf".into()),
            Err("bad-entry"),
        ),
        (
            "entry-missing",
            bad(|m| m.entry = "bin/other".into()),
            Err("bad-entry"),
        ),
        (
            "trailing-byte",
            sign_raw(&trailing, &k),
            Err("trailing-bytes"),
        ),
    ]
}

fn trusted() -> Vec<[u8; 32]> {
    let text = fs::read_to_string(dir().join("trusted-keys")).expect("trusted-keys");
    text.lines()
        .map(|l| {
            let l = l.trim();
            assert_eq!(l.len(), 64, "a trusted key is 64 hex digits");
            let mut k = [0u8; 32];
            for (i, b) in k.iter_mut().enumerate() {
                *b = u8::from_str_radix(&l[2 * i..2 * i + 2], 16).unwrap();
            }
            k
        })
        .collect()
}

fn write_missing(path: &Path, bytes: &[u8]) {
    if !path.exists() {
        fs::write(path, bytes).unwrap();
    }
}

#[test]
fn version_1_golden_files_open_to_their_model_or_error() {
    if std::env::var_os("ARCH_GOLDEN_WRITE").is_some() {
        fs::create_dir_all(dir()).unwrap();
        write_missing(
            &dir().join("trusted-keys"),
            format!("{}\n", hex(&golden_key().public_key())).as_bytes(),
        );
        for (name, bytes, outcome) in golden_set() {
            write_missing(&dir().join(format!("{name}.cxa")), &bytes);
            match outcome {
                Ok(()) => {
                    let m = open(&bytes, &[golden_key().public_key()]).unwrap().manifest;
                    write_missing(
                        &dir().join(format!("{name}.model")),
                        manifest::canonical(&m).as_bytes(),
                    );
                }
                Err(code) => write_missing(
                    &dir().join(format!("{name}.error")),
                    format!("{code}\n").as_bytes(),
                ),
            }
        }
    }
    let keys = trusted();
    let mut names: Vec<String> = fs::read_dir(dir())
        .expect("golden directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|n| n.strip_suffix(".cxa").map(str::to_string))
        .collect();
    names.sort();
    let mut codes_seen = BTreeSet::new();
    let (mut ok, mut failed) = (0, 0);
    for name in &names {
        let bytes = fs::read(dir().join(format!("{name}.cxa"))).unwrap();
        let model = dir().join(format!("{name}.model"));
        let error = dir().join(format!("{name}.error"));
        match (model.exists(), error.exists()) {
            (true, false) => {
                let opened = open(&bytes, &keys).unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(
                    manifest::canonical(&opened.manifest),
                    fs::read_to_string(&model).unwrap(),
                    "{name}"
                );
                // Every valid file is exactly what sealing its manifest with the golden key writes.
                assert_eq!(
                    seal(&opened.manifest, &golden_key()).unwrap(),
                    bytes,
                    "{name} re-seals differently"
                );
                ok += 1;
            }
            (false, true) => {
                let e = open(&bytes, &keys).expect_err(name);
                assert_eq!(
                    format!("{}\n", e.code()),
                    fs::read_to_string(&error).unwrap(),
                    "{name}: {e}"
                );
                codes_seen.insert(e.code());
                failed += 1;
            }
            _ => panic!("{name} needs exactly one of a .model and an .error file"),
        }
    }
    assert!(
        ok >= 4 && failed >= 28,
        "{ok} valid and {failed} invalid files"
    );
    // Every error code is pinned by a golden file, except not-canonical, which no format 1 input can reach: the
    // encoding has one form per manifest (wiki "Errors").
    let all: BTreeSet<&str> = signed::CODES
        .iter()
        .chain(manifest::CODES)
        .copied()
        .filter(|c| *c != "not-canonical")
        .collect();
    assert_eq!(codes_seen, all);
}
