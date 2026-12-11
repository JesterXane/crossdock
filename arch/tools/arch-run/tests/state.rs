//! Run state format 1 golden files (wiki ARCH-Run-State-Format, "Golden files"), and the instances directory. Each
//! `<name>.cxs` has a `.model` (its canonical text) or a `.error` (the code every reader reports). `ARCH_GOLDEN_WRITE=1`
//! writes the files that are missing; existing files are never rewritten, so they stay frozen (rule 14).
#![forbid(unsafe_code)]

use arch_run::api::{Exit, State, Volume};
use arch_run::state::{self, Dir, InstanceState};
use crossdb_prims::crc32c::crc32c;
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/run-state/v1")
}

fn base() -> InstanceState {
    InstanceState {
        id: [0x11; 16],
        unit: "orders".into(),
        release: "r1".into(),
        slot: 0,
        uid_base: 100_000,
        address: [10, 200, 0, 1],
        start: 1,
        restarts: 0,
        state: State::Running,
        init_pid: 4242,
        exit: Exit::None,
        oom_kills: 0,
        volumes: vec![],
    }
}

fn exited(exit: Exit) -> InstanceState {
    InstanceState {
        state: State::Exited,
        init_pid: 0,
        exit,
        ..base()
    }
}

fn vol(host: &str, mount: &str, ro: bool) -> Volume {
    Volume {
        host: host.into(),
        mount: mount.into(),
        read_only: ro,
    }
}

/// Valid states: every state, every exit kind, no volumes and 64 volumes, the largest value of every field.
fn valid() -> Vec<(&'static str, InstanceState)> {
    let long_path = format!("/{}", vec!["a".repeat(255); 16].join("/"));
    let max_volumes: Vec<Volume> = (0..64)
        .map(|i| vol(&long_path, &format!("/data/v{i:02}"), i % 2 == 1))
        .collect();
    vec![
        ("running", base()),
        (
            "starting",
            InstanceState {
                state: State::Starting,
                start: 0,
                ..base()
            },
        ),
        (
            "stopping",
            InstanceState {
                state: State::Stopping,
                ..base()
            },
        ),
        ("exited-unknown", exited(Exit::None)),
        ("exited-code-0", exited(Exit::Code(0))),
        ("exited-code-255", exited(Exit::Code(255))),
        ("exited-signal-1", exited(Exit::Signal(1))),
        ("exited-signal-64", exited(Exit::Signal(64))),
        (
            "volumes",
            InstanceState {
                volumes: vec![
                    vol("/var/lib/crossdock/orders", "/data", false),
                    vol("/srv/ref", "/data-ref", true),
                ],
                ..base()
            },
        ),
        (
            "max-values",
            InstanceState {
                id: [0xff; 16],
                unit: "a".repeat(63),
                release: "9".repeat(64),
                slot: u32::MAX,
                uid_base: u32::MAX,
                address: [255; 4],
                start: u32::MAX,
                restarts: u32::MAX,
                state: State::Running,
                init_pid: u32::MAX,
                exit: Exit::None,
                oom_kills: u64::MAX,
                volumes: max_volumes,
            },
        ),
    ]
}

fn bytes(s: &InstanceState) -> Vec<u8> {
    state::encode(s).unwrap()
}

/// `b` with `at..` overwritten and the checksum made good again, so the file is wrong in exactly one way.
fn edit(mut b: Vec<u8>, at: usize, with: &[u8]) -> Vec<u8> {
    b[at..at + with.len()].copy_from_slice(with);
    reseal(b)
}

fn reseal(mut b: Vec<u8>) -> Vec<u8> {
    let n = b.len() - 4;
    let crc = crc32c(&b[..n]);
    b[n..].copy_from_slice(&crc.to_le_bytes());
    b
}

/// The base file with its volume list replaced by raw bytes (count included), resealed.
fn with_volumes(raw: &[u8]) -> Vec<u8> {
    let b = bytes(&base());
    let at = b.len() - 4 - 2;
    let mut out = b[..at].to_vec();
    out.extend_from_slice(raw);
    out.extend_from_slice(&[0; 4]);
    reseal(out)
}

fn raw_volume(host: &str, mount: &str, ro: u8) -> Vec<u8> {
    let mut v = (host.len() as u16).to_le_bytes().to_vec();
    v.extend_from_slice(host.as_bytes());
    v.extend_from_slice(&(mount.len() as u16).to_le_bytes());
    v.extend_from_slice(mount.as_bytes());
    v.push(ro);
    v
}

// Offsets in the base file: unit "orders" and release "r1" put the fixed fields after them at these places.
const SLOT: usize = 36;
const STATE: usize = 56;
const PID: usize = 57;
const EXIT_KIND: usize = 61;

/// Refused files, each with the code a reader must report.
fn errors() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    let b = bytes(&base());
    let ex = bytes(&exited(Exit::Code(3)));
    let count = |n: u16| n.to_le_bytes().to_vec();
    vec![
        ("empty", vec![], "truncated"),
        ("cut-magic", b[..3].to_vec(), "truncated"),
        ("cut-in-unit", b[..28].to_vec(), "truncated"),
        (
            "cut-before-checksum",
            b[..b.len() - 4].to_vec(),
            "truncated",
        ),
        ("cut-checksum", b[..b.len() - 1].to_vec(), "truncated"),
        ("bad-magic", edit(b.clone(), 0, b"CXRL"), "bad-magic"),
        (
            "format-0",
            edit(b.clone(), 4, &0u16.to_le_bytes()),
            "unsupported-format",
        ),
        (
            "format-2",
            edit(b.clone(), 4, &2u16.to_le_bytes()),
            "unsupported-format",
        ),
        (
            "reserved-not-zero",
            edit(b.clone(), 6, &1u16.to_le_bytes()),
            "reserved-not-zero",
        ),
        ("zero-id", edit(b.clone(), 8, &[0; 16]), "bad-value"),
        ("state-0", edit(b.clone(), STATE, &[0]), "bad-value"),
        ("state-5", edit(b.clone(), STATE, &[5]), "bad-value"),
        (
            "running-pid-zero",
            edit(b.clone(), PID, &0u32.to_le_bytes()),
            "bad-value",
        ),
        (
            "exited-with-pid",
            edit(ex.clone(), PID, &7u32.to_le_bytes()),
            "bad-value",
        ),
        (
            "exit-kind-3",
            edit(ex.clone(), EXIT_KIND, &[3]),
            "bad-value",
        ),
        (
            "exit-while-stopping",
            edit(edit(b.clone(), STATE, &[3]), EXIT_KIND, &[1]),
            "bad-value",
        ),
        (
            "exit-signal-0",
            edit(ex.clone(), EXIT_KIND, &[2, 0]),
            "bad-value",
        ),
        (
            "exit-signal-65",
            edit(ex.clone(), EXIT_KIND, &[2, 65]),
            "bad-value",
        ),
        (
            "exit-none-with-value",
            edit(ex.clone(), EXIT_KIND, &[0, 1]),
            "bad-value",
        ),
        (
            "exit-while-running",
            edit(b.clone(), EXIT_KIND, &[1, 0]),
            "bad-value",
        ),
        (
            "read-only-2",
            with_volumes(&[count(1), raw_volume("/x", "/d", 2)].concat()),
            "bad-value",
        ),
        (
            "volumes-65",
            with_volumes(
                &[
                    count(65),
                    (0..65)
                        .flat_map(|i| raw_volume("/x", &format!("/v{i:02}"), 0))
                        .collect(),
                ]
                .concat(),
            ),
            "bad-value",
        ),
        (
            "volume-reserved-mount",
            with_volumes(&[count(1), raw_volume("/x", "/proc", 0)].concat()),
            "bad-value",
        ),
        (
            "volume-nested-mount",
            with_volumes(
                &[
                    count(3),
                    raw_volume("/x", "/a", 0),
                    raw_volume("/y", "/a-b", 0),
                    raw_volume("/z", "/a/b", 0),
                ]
                .concat(),
            ),
            "bad-value",
        ),
        ("unit-upper", edit(b.clone(), 26, b"Orders"), "bad-text"),
        (
            "unit-empty",
            {
                let mut v = b[..24].to_vec();
                v.extend_from_slice(&0u16.to_le_bytes());
                v.extend_from_slice(&b[32..]);
                reseal(v)
            },
            "bad-text",
        ),
        ("release-not-utf8", edit(b.clone(), 34, &[0xff]), "bad-text"),
        (
            "volume-relative-path",
            with_volumes(&[count(1), raw_volume("x", "/d", 0)].concat()),
            "bad-text",
        ),
        (
            "volume-dotdot",
            with_volumes(&[count(1), raw_volume("/x/../y", "/d", 0)].concat()),
            "bad-text",
        ),
        (
            "volumes-unsorted",
            with_volumes(
                &[
                    count(2),
                    raw_volume("/x", "/b", 0),
                    raw_volume("/y", "/a", 0),
                ]
                .concat(),
            ),
            "bad-order",
        ),
        (
            "volumes-repeated",
            with_volumes(
                &[
                    count(2),
                    raw_volume("/x", "/a", 0),
                    raw_volume("/y", "/a", 1),
                ]
                .concat(),
            ),
            "bad-order",
        ),
        (
            "bad-checksum",
            {
                let mut v = b.clone();
                v[SLOT] ^= 1;
                v
            },
            "bad-checksum",
        ),
        (
            "trailing-byte",
            [b.clone(), vec![0]].concat(),
            "trailing-bytes",
        ),
        (
            "trailing-copy",
            [b.clone(), b.clone()].concat(),
            "trailing-bytes",
        ),
    ]
}

fn write_missing(p: &Path, bytes: &[u8]) {
    if !p.exists() {
        fs::write(p, bytes).unwrap();
    }
}

#[test]
fn version_1_golden_files_read_to_their_model_or_error() {
    let d = dir();
    if std::env::var_os("ARCH_GOLDEN_WRITE").is_some() {
        fs::create_dir_all(&d).unwrap();
        for (name, s) in valid() {
            write_missing(&d.join(format!("{name}.cxs")), &bytes(&s));
            write_missing(
                &d.join(format!("{name}.model")),
                state::canonical(&s).as_bytes(),
            );
        }
        for (name, b, code) in errors() {
            write_missing(&d.join(format!("{name}.cxs")), &b);
            write_missing(
                &d.join(format!("{name}.error")),
                format!("{code}\n").as_bytes(),
            );
        }
    }
    let (mut valid_n, mut error_n) = (0, 0);
    let mut codes = std::collections::BTreeSet::new();
    for e in fs::read_dir(&d).unwrap() {
        let p = e.unwrap().path();
        if p.extension().and_then(|x| x.to_str()) != Some("cxs") {
            continue;
        }
        let b = fs::read(&p).unwrap();
        let got = state::decode(&b, None);
        let model = p.with_extension("model");
        let error = p.with_extension("error");
        match (model.exists(), error.exists()) {
            (true, false) => {
                let s = got.unwrap_or_else(|e| panic!("{}: {e}", p.display()));
                assert_eq!(
                    state::canonical(&s),
                    fs::read_to_string(&model).unwrap().replace("\r\n", "\n"),
                    "{}",
                    p.display()
                );
                assert_eq!(state::encode(&s).unwrap(), b, "{}", p.display());
                valid_n += 1;
            }
            (false, true) => {
                let want = fs::read_to_string(&error).unwrap().trim().to_string();
                let e = got
                    .err()
                    .unwrap_or_else(|| panic!("{} read but should fail with {want}", p.display()));
                assert_eq!(e.code(), want, "{}: {e}", p.display());
                codes.insert(want);
                error_n += 1;
            }
            _ => panic!("{} needs exactly one of .model and .error", p.display()),
        }
    }
    assert!(
        valid_n >= 10 && error_n >= 30,
        "{valid_n} valid, {error_n} error files"
    );
    for c in state::CODES {
        assert!(codes.contains(*c), "no golden file pins {c}");
    }
}

#[test]
fn the_golden_inputs_still_read_as_frozen() {
    for (name, s) in valid() {
        let p = dir().join(format!("{name}.cxs"));
        if p.exists() {
            assert_eq!(fs::read(&p).unwrap(), bytes(&s), "{name}");
        }
    }
    for (name, b, _) in errors() {
        let p = dir().join(format!("{name}.cxs"));
        if p.exists() {
            assert_eq!(fs::read(&p).unwrap(), b, "{name}");
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("arch-run-state-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    d
}

#[test]
fn the_directory_saves_loads_and_deletes_atomically() {
    let d = scratch("save");
    let dir = Dir::open(&d).unwrap();
    let mut a = base();
    let b = InstanceState {
        id: [0x22; 16],
        ..exited(Exit::Signal(9))
    };
    dir.save(&b).unwrap();
    dir.save(&a).unwrap();
    a.restarts = 5;
    dir.save(&a).unwrap();
    fs::write(d.join(format!("{}.cxs.tmp", state::id_hex(&a.id))), b"half").unwrap();
    let (good, broken) = dir.load().unwrap();
    assert!(broken.is_empty());
    assert_eq!(good, vec![a.clone(), b.clone()], "in ID order, latest save");
    assert!(
        fs::read_dir(&d).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")),
        "leftover .tmp files are deleted"
    );
    dir.delete(&a.id).unwrap();
    dir.delete(&a.id).unwrap();
    assert_eq!(dir.load().unwrap().0, vec![b]);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn unreadable_files_move_to_broken_with_their_code() {
    let d = scratch("broken");
    let dir = Dir::open(&d).unwrap();
    dir.save(&base()).unwrap();
    let wrong_name = d.join(format!("{}.cxs", state::id_hex(&[0x33; 16])));
    fs::copy(dir.file(&base().id), &wrong_name).unwrap();
    fs::write(d.join("not-an-id.cxs"), bytes(&base())).unwrap();
    let mut cut = bytes(&base());
    cut.truncate(10);
    fs::write(d.join(format!("{}.cxs", state::id_hex(&[0x44; 16]))), cut).unwrap();
    let (good, broken) = dir.load().unwrap();
    assert_eq!(good, vec![base()]);
    let codes: Vec<&str> = broken.iter().map(|b| b.error.code()).collect();
    assert_eq!(codes, ["bad-value", "truncated", "bad-value"]);
    for b in &broken {
        assert!(b.moved_to.exists() && !b.file.exists());
        let note = fs::read_to_string(format!("{}.error", b.moved_to.display())).unwrap();
        assert!(note.starts_with(b.error.code()), "{note}");
    }
    assert_eq!(
        dir.load().unwrap().1.len(),
        0,
        "moved files are not read again"
    );
    fs::remove_dir_all(&d).unwrap();
}
