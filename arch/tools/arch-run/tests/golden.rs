//! Run API format 1 golden files (wiki ARCH-Run-API-Format, "Golden files"). Each `<name>.msg` is one whole frame and
//! has a `.model` (its canonical text) or a `.error` (the code every reader reports). `ARCH_GOLDEN_WRITE=1` writes the
//! files that are missing; existing files are never rewritten, so they stay frozen (rule 14).
#![forbid(unsafe_code)]

use arch_run::api::{
    self, Event, EventKind, Exit, Message, Reply, Request, Secret, State, StatusEntry, Volume,
};
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/run-api/v1")
}

const A: [u8; 16] = [0x11; 16];
const B: [u8; 16] = [0x22; 16];

fn frame(body: &[u8]) -> Vec<u8> {
    let mut f = (body.len() as u32).to_le_bytes().to_vec();
    f.extend_from_slice(body);
    f
}

fn start(volumes: Vec<Volume>, secrets: Vec<Secret>) -> Message {
    Message::Request(Request::Start {
        id: A,
        unit: "orders".into(),
        release: "2026.12.09-1".into(),
        volumes,
        secrets,
    })
}

fn vol(host: &str, mount: &str, ro: bool) -> Volume {
    Volume {
        host: host.into(),
        mount: mount.into(),
        read_only: ro,
    }
}

fn entry(id: [u8; 16], state: State, pid: u32, exit: Exit) -> StatusEntry {
    StatusEntry {
        id,
        unit: "crossdb-server".into(),
        release: "r1".into(),
        state,
        pid,
        exit,
        restarts: 2,
        oom_kills: 1,
        memory_current: 268_435_456,
        cpu_usage_us: 1_500_000,
    }
}

/// Valid messages: every request, reply, event and event kind, smallest and largest values.
fn valid() -> Vec<(&'static str, Message)> {
    let big_secrets: Vec<Secret> = (0..256)
        .map(|i| Secret {
            name: format!("s{i:03}"),
            value: vec![(i % 251) as u8; (1 << 20) / 256],
        })
        .collect();
    let big_volumes: Vec<Volume> = (0..64)
        .map(|i| {
            vol(
                &format!("/var/lib/crossdock/v{i:02}"),
                &format!("/data/v{i:02}"),
                i % 2 == 0,
            )
        })
        .collect();
    vec![
        ("start-minimal", start(vec![], vec![])),
        (
            "start-volumes-secrets",
            start(
                vec![
                    vol("/var/lib/crossdock/orders", "/data", false),
                    vol("/srv/ref", "/data-ref", true),
                ],
                vec![
                    Secret {
                        name: "db-password".into(),
                        value: b"hunter2".to_vec(),
                    },
                    Secret {
                        name: "tls.key".into(),
                        value: vec![0, 1, 2, 255],
                    },
                ],
            ),
        ),
        ("start-at-limits", start(big_volumes, big_secrets)),
        (
            "stop",
            Message::Request(Request::Stop {
                id: A,
                grace_ms: 30_000,
            }),
        ),
        (
            "stop-kill-now",
            Message::Request(Request::Stop { id: A, grace_ms: 0 }),
        ),
        (
            "restart-max-grace",
            Message::Request(Request::Restart {
                id: A,
                grace_ms: 3_600_000,
            }),
        ),
        ("status-all", Message::Request(Request::Status(None))),
        ("status-one", Message::Request(Request::Status(Some(B)))),
        (
            "watch-from-start",
            Message::Request(Request::Watch { after: 0 }),
        ),
        (
            "watch-max",
            Message::Request(Request::Watch { after: u64::MAX }),
        ),
        ("remove", Message::Request(Request::Remove { id: A })),
        ("reply-ok", Message::Reply(Reply::Ok(A))),
        (
            "reply-started",
            Message::Reply(Reply::Started {
                id: A,
                pid: 4242,
                first_uid: 1_000_000,
                address: [10, 88, 0, 2],
            }),
        ),
        ("reply-status-empty", Message::Reply(Reply::Status(vec![]))),
        (
            "reply-status",
            Message::Reply(Reply::Status(vec![
                entry(A, State::Running, 4242, Exit::None),
                entry(B, State::Exited, 0, Exit::Signal(9)),
                entry([0x33; 16], State::Exited, 0, Exit::Code(255)),
                entry([0x44; 16], State::Starting, 7, Exit::None),
                entry([0x55; 16], State::Stopping, 8, Exit::None),
            ])),
        ),
        (
            "reply-error",
            Message::Reply(Reply::Error {
                code: "artifact-refused".into(),
                message: "bad-signature: the Ed25519 signature does not verify".into(),
            }),
        ),
        (
            "reply-error-empty-message",
            Message::Reply(Reply::Error {
                code: "x".into(),
                message: String::new(),
            }),
        ),
        (
            "event-started",
            Message::Event(Event {
                seq: 1,
                id: A,
                kind: EventKind::Started { pid: 4242 },
            }),
        ),
        (
            "event-exited-code",
            Message::Event(Event {
                seq: 2,
                id: A,
                kind: EventKind::Exited(Exit::Code(0)),
            }),
        ),
        (
            "event-exited-signal",
            Message::Event(Event {
                seq: 3,
                id: A,
                kind: EventKind::Exited(Exit::Signal(64)),
            }),
        ),
        (
            "event-oom-killed",
            Message::Event(Event {
                seq: u64::MAX,
                id: A,
                kind: EventKind::OomKilled { count: 1 },
            }),
        ),
        (
            "event-start-failed",
            Message::Event(Event {
                seq: 9,
                id: B,
                kind: EventKind::StartFailed {
                    code: "start-failed".into(),
                    message: "pivot_root: EINVAL".into(),
                },
            }),
        ),
        ("gap", Message::Gap { oldest: 4097 }),
    ]
}

fn body(m: &Message) -> Vec<u8> {
    api::encode_body_unchecked(m)
}

fn with(mut b: Vec<u8>, at: usize, bytes: &[u8]) -> Vec<u8> {
    b[at..at + bytes.len()].copy_from_slice(bytes);
    b
}

/// Refused frames, each with the code a reader must report.
fn errors() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    let stop = body(&Message::Request(Request::Stop { id: A, grace_ms: 1 }));
    let mut out = vec![
        (
            "bad-frame-short-length",
            7u32.to_le_bytes().to_vec(),
            "bad-frame",
        ),
        (
            "bad-frame-too-long",
            ((4u32 << 20) + 1).to_le_bytes().to_vec(),
            "bad-frame",
        ),
        ("bad-frame-cut-length", vec![8, 0], "bad-frame"),
        (
            "bad-frame-cut-body",
            frame(&stop)[..12].to_vec(),
            "bad-frame",
        ),
        (
            "bad-magic",
            frame(&with(stop.clone(), 0, b"CXRQ")),
            "bad-magic",
        ),
        (
            "unsupported-format-0",
            frame(&with(stop.clone(), 4, &0u16.to_le_bytes())),
            "unsupported-format",
        ),
        (
            "unsupported-format-2",
            frame(&with(stop.clone(), 4, &2u16.to_le_bytes())),
            "unsupported-format",
        ),
        (
            "unknown-kind-0",
            frame(&with(stop.clone(), 6, &[0])),
            "unknown-kind",
        ),
        (
            "unknown-kind-7",
            frame(&with(stop.clone(), 6, &[7])),
            "unknown-kind",
        ),
        (
            "unknown-kind-134",
            frame(&with(stop.clone(), 6, &[134])),
            "unknown-kind",
        ),
        (
            "reserved-not-zero",
            frame(&with(stop.clone(), 7, &[1])),
            "reserved-not-zero",
        ),
        ("truncated-id", frame(&stop[..20]), "truncated"),
        (
            "trailing-bytes",
            frame(&[stop.clone(), vec![0]].concat()),
            "trailing-bytes",
        ),
        (
            "bad-value-zero-id",
            frame(&with(stop.clone(), 8, &[0; 16])),
            "bad-value",
        ),
        (
            "bad-value-grace",
            frame(&with(stop.clone(), 24, &3_600_001u32.to_le_bytes())),
            "bad-value",
        ),
        (
            "bad-value-selector",
            frame(&[&body(&Message::Request(Request::Status(None)))[..8], &[2]].concat()),
            "bad-value",
        ),
        (
            "bad-value-seq-zero",
            frame(&body(&Message::Event(Event {
                seq: 0,
                id: A,
                kind: EventKind::OomKilled { count: 1 },
            }))),
            "bad-value",
        ),
        (
            "bad-value-gap-zero",
            frame(&body(&Message::Gap { oldest: 0 })),
            "bad-value",
        ),
        (
            "bad-value-exit-signal-65",
            frame(&body(&Message::Event(Event {
                seq: 1,
                id: A,
                kind: EventKind::Exited(Exit::Signal(65)),
            }))),
            "bad-value",
        ),
        (
            "bad-value-exited-none",
            frame(&body(&Message::Event(Event {
                seq: 1,
                id: A,
                kind: EventKind::Exited(Exit::None),
            }))),
            "bad-value",
        ),
        (
            "bad-value-running-pid-zero",
            frame(&body(&Message::Reply(Reply::Status(vec![entry(
                A,
                State::Running,
                0,
                Exit::None,
            )])))),
            "bad-value",
        ),
        (
            "bad-value-exited-with-pid",
            frame(&body(&Message::Reply(Reply::Status(vec![entry(
                A,
                State::Exited,
                5,
                Exit::Code(1),
            )])))),
            "bad-value",
        ),
        (
            "bad-value-mount-proc",
            frame(&body(&start(vec![vol("/x", "/proc/x", false)], vec![]))),
            "bad-value",
        ),
        (
            "bad-value-mount-secrets",
            frame(&body(&start(
                vec![vol("/x", "/run/secrets", false)],
                vec![],
            ))),
            "bad-value",
        ),
        (
            "bad-value-nested-mount",
            frame(&body(&start(
                vec![
                    vol("/x", "/a", false),
                    vol("/y", "/a-b", false),
                    vol("/z", "/a/b", false),
                ],
                vec![],
            ))),
            "bad-value",
        ),
        (
            "bad-value-read-only-2",
            frame(&with(
                body(&start(vec![vol("/x", "/d", false)], vec![])),
                56,
                &[2],
            )),
            "bad-value",
        ),
        (
            "bad-text-unit-upper",
            frame(&body(&Message::Request(Request::Start {
                id: A,
                unit: "Orders".into(),
                release: "r".into(),
                volumes: vec![],
                secrets: vec![],
            }))),
            "bad-text",
        ),
        (
            "bad-text-relative-path",
            frame(&body(&start(vec![vol("x/y", "/d", false)], vec![]))),
            "bad-text",
        ),
        (
            "bad-text-dotdot",
            frame(&body(&start(vec![vol("/x/../y", "/d", false)], vec![]))),
            "bad-text",
        ),
        (
            "bad-text-trailing-slash",
            frame(&body(&start(vec![vol("/x/", "/d", false)], vec![]))),
            "bad-text",
        ),
        (
            "bad-text-secret-dot",
            frame(&body(&start(
                vec![],
                vec![Secret {
                    name: "..".into(),
                    value: vec![],
                }],
            ))),
            "bad-text",
        ),
        (
            "bad-text-error-code",
            frame(&body(&Message::Reply(Reply::Error {
                code: "Bad".into(),
                message: String::new(),
            }))),
            "bad-text",
        ),
        (
            "bad-text-message-newline",
            frame(&body(&Message::Reply(Reply::Error {
                code: "x".into(),
                message: "a\nb".into(),
            }))),
            "bad-text",
        ),
        (
            "not-sorted-volumes",
            frame(&body(&start(
                vec![vol("/x", "/b", false), vol("/y", "/a", false)],
                vec![],
            ))),
            "not-sorted",
        ),
        (
            "not-sorted-secrets-duplicate",
            frame(&body(&start(
                vec![],
                vec![
                    Secret {
                        name: "a".into(),
                        value: vec![],
                    },
                    Secret {
                        name: "a".into(),
                        value: vec![],
                    },
                ],
            ))),
            "not-sorted",
        ),
        (
            "not-sorted-status",
            frame(&body(&Message::Reply(Reply::Status(vec![
                entry(B, State::Running, 1, Exit::None),
                entry(A, State::Running, 2, Exit::None),
            ])))),
            "not-sorted",
        ),
        (
            "too-many-volumes",
            frame(&body(&start(
                (0..65)
                    .map(|i| vol("/x", &format!("/v{i:02}"), false))
                    .collect(),
                vec![],
            ))),
            "too-many",
        ),
        (
            "too-many-secret-bytes",
            frame(&body(&start(
                vec![],
                vec![
                    Secret {
                        name: "a".into(),
                        value: vec![1; 1 << 19],
                    },
                    Secret {
                        name: "b".into(),
                        value: vec![2; (1 << 19) + 1],
                    },
                ],
            ))),
            "too-many",
        ),
    ];
    // A count larger than the bytes left: 1,000 status entries announced, none present.
    let mut st = body(&Message::Reply(Reply::Status(vec![])));
    st[8..12].copy_from_slice(&1000u32.to_le_bytes());
    out.push(("truncated-status-count", frame(&st), "truncated"));
    out.push((
        "too-many-status",
        frame(&with(st, 8, &65_537u32.to_le_bytes())),
        "too-many",
    ));
    out
}

fn write_missing(p: &Path, bytes: &[u8]) {
    if !p.exists() {
        fs::write(p, bytes).unwrap();
    }
}

#[test]
fn version_1_golden_files_decode_to_their_model_or_error() {
    let d = dir();
    if std::env::var_os("ARCH_GOLDEN_WRITE").is_some() {
        fs::create_dir_all(&d).unwrap();
        for (name, m) in valid() {
            write_missing(&d.join(format!("{name}.msg")), &api::encode(&m).unwrap());
            write_missing(
                &d.join(format!("{name}.model")),
                api::canonical(&m).as_bytes(),
            );
        }
        for (name, bytes, code) in errors() {
            write_missing(&d.join(format!("{name}.msg")), &bytes);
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
        if p.extension().and_then(|x| x.to_str()) != Some("msg") {
            continue;
        }
        let bytes = fs::read(&p).unwrap();
        let got = api::decode_frame(&bytes, None);
        let model = p.with_extension("model");
        let error = p.with_extension("error");
        match (model.exists(), error.exists()) {
            (true, false) => {
                let m = got.unwrap_or_else(|e| panic!("{}: {e}", p.display()));
                assert_eq!(
                    api::canonical(&m),
                    fs::read_to_string(&model).unwrap().replace("\r\n", "\n"),
                    "{}",
                    p.display()
                );
                assert_eq!(
                    api::encode(&m).unwrap(),
                    bytes,
                    "{} does not re-encode to itself",
                    p.display()
                );
                valid_n += 1;
            }
            (false, true) => {
                let want = fs::read_to_string(&error).unwrap().trim().to_string();
                let e = got.err().unwrap_or_else(|| {
                    panic!("{} decoded but should fail with {want}", p.display())
                });
                assert_eq!(e.code(), want, "{}: {e}", p.display());
                codes.insert(want);
                error_n += 1;
            }
            _ => panic!("{} needs exactly one of .model and .error", p.display()),
        }
    }
    assert!(
        valid_n >= 20 && error_n >= 30,
        "{valid_n} valid, {error_n} error files"
    );
    for c in api::CODES {
        assert!(codes.contains(*c), "no golden file pins {c}");
    }
}

#[test]
fn every_valid_message_round_trips_and_directions_are_enforced() {
    for (name, m) in valid() {
        let f = api::encode(&m).unwrap();
        assert_eq!(api::decode_frame(&f, None).unwrap(), m, "{name}");
        let from = if matches!(m, Message::Request(_)) {
            api::Side::Client
        } else {
            api::Side::Runner
        };
        let wrong = if from == api::Side::Client {
            api::Side::Runner
        } else {
            api::Side::Client
        };
        assert!(api::decode_frame(&f, Some(from)).is_ok(), "{name}");
        assert_eq!(
            api::decode_frame(&f, Some(wrong)).unwrap_err().code(),
            "unknown-kind",
            "{name}"
        );
    }
}

#[test]
fn encode_refuses_what_a_reader_refuses() {
    let bad = start(vec![vol("/x", "/proc", false)], vec![]);
    assert_eq!(api::encode(&bad).unwrap_err().code(), "bad-value");
    let long = Message::Reply(Reply::Error {
        code: "x".into(),
        message: "a".repeat(1025),
    });
    assert_eq!(api::encode(&long).unwrap_err().code(), "bad-text");
}

#[test]
fn a_secret_value_never_appears_in_debug_output() {
    let s = Secret {
        name: "db-password".into(),
        value: b"hunter2".to_vec(),
    };
    let d = format!("{s:?}");
    assert!(!d.contains("hunter2") && d.contains("7 bytes"), "{d}");
}
