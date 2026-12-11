//! Run log format 1 golden files (wiki ARCH-Run-Log-Format, "Golden files"), the line cutter and the writer. Each
//! `<name>.cxl` has a `.model` (its canonical text) or a `.error` (the code every reader reports). `ARCH_GOLDEN_WRITE=1`
//! writes the files that are missing; existing files are never rewritten, so they stay frozen (rule 14).
#![forbid(unsafe_code)]

use arch_run::api::Exit;
use arch_run::runlog::{
    self, Body, Header, Lines, MAX_PAYLOAD, MIN_MAX_BYTES, Record, Stream, Writer,
};
use std::fs;
use std::path::{Path, PathBuf};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/run-log/v1")
}

fn header() -> Header {
    Header {
        instance: [0x11; 16],
        start: 1,
        unit: "orders".into(),
        release: "2026.12.09-1".into(),
        node: "node-1.crossdock".into(),
    }
}

fn line(seq: u64, stream: Stream, bytes: &[u8], open: bool) -> Record {
    Record {
        seq,
        body: Body::Line {
            stream,
            open,
            bytes: bytes.to_vec(),
        },
    }
}

fn exit(seq: u64, e: Exit) -> Record {
    Record {
        seq,
        body: Body::Exit(e),
    }
}

fn file(h: &Header, records: &[Record]) -> Vec<u8> {
    runlog::encode(h, records).unwrap()
}

/// Two good records, the base the torn-tail files append to.
fn base() -> Vec<u8> {
    file(
        &header(),
        &[
            line(1, Stream::Stdout, b"starting", false),
            line(2, Stream::Stderr, b"warn: slow disk", false),
        ],
    )
}

fn cat(a: Vec<u8>, b: &[u8]) -> Vec<u8> {
    let mut a = a;
    a.extend_from_slice(b);
    a
}

/// Record 3's bytes with one byte replaced, its checksum recomputed unless `keep_crc`.
fn record3_with(at: usize, value: u8, keep_crc: bool) -> Vec<u8> {
    let mut r = line(3, Stream::Stdout, b"third", false).encode();
    r[at] = value;
    if !keep_crc {
        let n = r.len() - 4;
        let crc = crossdb_prims_crc(&r[..n]);
        r[n..].copy_from_slice(&crc.to_le_bytes());
    }
    r
}

fn crossdb_prims_crc(b: &[u8]) -> u32 {
    crossdb_prims::crc32c::crc32c(b)
}

/// (name, bytes) of files that read; their models are written from the reader's output and frozen.
fn valid() -> Vec<(&'static str, Vec<u8>)> {
    let h = header();
    let long = vec![b'a'; MAX_PAYLOAD];
    let mut max_texts = header();
    max_texts.unit = format!("a{}", "-".repeat(62));
    max_texts.release = "R".repeat(64);
    max_texts.node = format!("{}.x", "n".repeat(251));
    max_texts.start = u32::MAX;
    max_texts.instance = [0xff; 16];
    let mut restart = header();
    restart.start = 2;
    let mut interleaved = Vec::new();
    for i in 0..20u64 {
        let s = if i % 3 == 0 {
            Stream::Stderr
        } else {
            Stream::Stdout
        };
        interleaved.push(line(i + 1, s, format!("line {i}").as_bytes(), false));
    }
    interleaved.push(exit(21, Exit::Code(0)));
    let zero_tail = cat(base(), &[0u8; 64]);
    let mut cut = line(3, Stream::Stdout, b"third", false).encode();
    cut.truncate(10);
    vec![
        ("header-only", file(&h, &[])),
        (
            "every-kind",
            file(
                &h,
                &[
                    line(1, Stream::Stdout, b"hello", false),
                    line(2, Stream::Stderr, b"oops", false),
                    Record {
                        seq: 3,
                        body: Body::Dropped(7),
                    },
                    exit(4, Exit::Code(0)),
                ],
            ),
        ),
        (
            "empty-line",
            file(
                &h,
                &[line(1, Stream::Stdout, b"", false), exit(2, Exit::Code(1))],
            ),
        ),
        (
            "long-line-split",
            file(
                &h,
                &[
                    line(1, Stream::Stdout, &long, true),
                    line(2, Stream::Stdout, b"tail", false),
                ],
            ),
        ),
        (
            "max-line",
            file(&h, &[line(1, Stream::Stderr, &long, false)]),
        ),
        (
            "raw-bytes",
            file(
                &h,
                &[line(
                    1,
                    Stream::Stdout,
                    b"\xff\xfe not utf-8 \x1b[31mred\x1b[0m \x00nul\r",
                    false,
                )],
            ),
        ),
        (
            "unfinished-line-at-exit",
            file(
                &h,
                &[
                    line(1, Stream::Stdout, b"no newline", true),
                    exit(2, Exit::Signal(9)),
                ],
            ),
        ),
        ("exit-code-255", file(&h, &[exit(1, Exit::Code(255))])),
        ("exit-signal-64", file(&h, &[exit(1, Exit::Signal(64))])),
        ("max-texts", file(&max_texts, &[])),
        (
            "restart",
            file(&restart, &[line(1, Stream::Stdout, b"again", false)]),
        ),
        ("interleaved", file(&h, &interleaved)),
        (
            "dropped-then-exit",
            file(
                &h,
                &[
                    line(1, Stream::Stdout, b"x", false),
                    Record {
                        seq: 2,
                        body: Body::Dropped(u64::MAX),
                    },
                    exit(3, Exit::Code(137)),
                ],
            ),
        ),
        ("torn-cut-record", cat(base(), &cut)),
        ("torn-cut-length", cat(base(), &[5, 0])),
        (
            "torn-bad-checksum",
            cat(base(), &record3_with(16, b'T', true)),
        ),
        (
            "torn-wrong-sequence",
            cat(
                base(),
                &line(4, Stream::Stdout, b"skipped 3", false).encode(),
            ),
        ),
        ("torn-zero-tail", zero_tail),
        ("torn-bad-kind", cat(base(), &record3_with(4, 9, false))),
        ("torn-kind-zero", cat(base(), &record3_with(4, 0, false))),
        ("torn-unknown-flag", cat(base(), &record3_with(5, 2, false))),
        ("torn-reserved", cat(base(), &record3_with(6, 1, false))),
        ("torn-length-over-max", {
            let mut r = line(3, Stream::Stdout, b"x", false).encode();
            r[0..4].copy_from_slice(&(MAX_PAYLOAD as u32 + 1).to_le_bytes());
            cat(base(), &r)
        }),
        ("torn-exit-bad-kind", {
            let mut r = exit(3, Exit::Code(0)).encode();
            r[16] = 3;
            let n = r.len() - 4;
            let c = crossdb_prims_crc(&r[..n]);
            r[n..].copy_from_slice(&c.to_le_bytes());
            cat(base(), &r)
        }),
        ("torn-exit-signal-zero", {
            let mut r = exit(3, Exit::Signal(1)).encode();
            r[17] = 0;
            let n = r.len() - 4;
            let c = crossdb_prims_crc(&r[..n]);
            r[n..].copy_from_slice(&c.to_le_bytes());
            cat(base(), &r)
        }),
        ("torn-exit-open-flag", {
            let mut r = exit(3, Exit::Code(0)).encode();
            r[5] = 1;
            let n = r.len() - 4;
            let c = crossdb_prims_crc(&r[..n]);
            r[n..].copy_from_slice(&c.to_le_bytes());
            cat(base(), &r)
        }),
        ("torn-dropped-zero", {
            let mut r = Record {
                seq: 3,
                body: Body::Dropped(1),
            }
            .encode();
            r[16] = 0;
            let n = r.len() - 4;
            let c = crossdb_prims_crc(&r[..n]);
            r[n..].copy_from_slice(&c.to_le_bytes());
            cat(base(), &r)
        }),
        ("torn-then-good-record", {
            let mut b = cat(base(), &record3_with(16, b'T', true));
            b.extend_from_slice(&line(4, Stream::Stdout, b"after", false).encode());
            b
        }),
    ]
}

/// A header with its checksum recomputed after `edit`.
fn header_with(edit: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut b = header().encode().unwrap();
    b.truncate(b.len() - 4);
    edit(&mut b);
    let c = crossdb_prims_crc(&b);
    b.extend_from_slice(&c.to_le_bytes());
    b
}

/// Offsets in [`header`]'s encoding.
const UNIT_AT: usize = 30; // after magic 4, format 2, reserved 2, instance 16, start 4, length 2
const RELEASE_LEN_AT: usize = UNIT_AT + 6;

fn errors() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    let good = header().encode().unwrap();
    vec![
        ("empty", vec![], "truncated"),
        ("cut-magic", b"CXR".to_vec(), "truncated"),
        ("cut-in-texts", good[..UNIT_AT + 2].to_vec(), "truncated"),
        ("cut-checksum", good[..good.len() - 1].to_vec(), "truncated"),
        (
            "bad-magic",
            header_with(|b| b[0..4].copy_from_slice(b"CXRP")),
            "bad-magic",
        ),
        (
            "format-0",
            header_with(|b| b[4..6].copy_from_slice(&0u16.to_le_bytes())),
            "unsupported-format",
        ),
        (
            "format-2",
            header_with(|b| b[4..6].copy_from_slice(&2u16.to_le_bytes())),
            "unsupported-format",
        ),
        ("reserved", header_with(|b| b[6] = 1), "reserved-not-zero"),
        (
            "zero-instance",
            header_with(|b| b[8..24].fill(0)),
            "bad-value",
        ),
        (
            "start-zero",
            header_with(|b| b[24..28].fill(0)),
            "bad-value",
        ),
        ("unit-upper", header_with(|b| b[UNIT_AT] = b'O'), "bad-text"),
        (
            "unit-not-utf8",
            header_with(|b| b[UNIT_AT] = 0xff),
            "bad-text",
        ),
        (
            "unit-empty",
            header_with(|b| {
                b.drain(UNIT_AT..UNIT_AT + 6);
                b[UNIT_AT - 2..UNIT_AT].copy_from_slice(&0u16.to_le_bytes());
            }),
            "bad-text",
        ),
        (
            "unit-64-bytes",
            header_with(|b| {
                b.splice(UNIT_AT..UNIT_AT + 6, std::iter::repeat_n(b'a', 64));
                b[UNIT_AT - 2..UNIT_AT].copy_from_slice(&64u16.to_le_bytes());
            }),
            "bad-text",
        ),
        (
            "release-space",
            header_with(|b| b[RELEASE_LEN_AT + 2] = b' '),
            "bad-text",
        ),
        (
            "node-upper",
            header_with(|b| {
                let n = b.len();
                b[n - 1] = b'K';
            }),
            "bad-text",
        ),
        (
            "bad-checksum",
            {
                let mut b = good.clone();
                let n = b.len();
                b[n - 1] ^= 1;
                b
            },
            "bad-checksum",
        ),
        (
            "header-checksum-with-records",
            {
                let mut b = base();
                b[good.len() - 1] ^= 0x80;
                b
            },
            "bad-checksum",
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
        for (name, bytes) in valid() {
            let log = runlog::read(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
            write_missing(&d.join(format!("{name}.cxl")), &bytes);
            write_missing(
                &d.join(format!("{name}.model")),
                runlog::canonical(&log).as_bytes(),
            );
        }
        for (name, bytes, code) in errors() {
            write_missing(&d.join(format!("{name}.cxl")), &bytes);
            write_missing(
                &d.join(format!("{name}.error")),
                format!("{code}\n").as_bytes(),
            );
        }
    }
    let (mut valid_n, mut torn_n, mut error_n) = (0, 0, 0);
    let mut codes = std::collections::BTreeSet::new();
    for e in fs::read_dir(&d).unwrap() {
        let p = e.unwrap().path();
        if p.extension().and_then(|x| x.to_str()) != Some("cxl") {
            continue;
        }
        let bytes = fs::read(&p).unwrap();
        let got = runlog::read(&bytes);
        let model = p.with_extension("model");
        let error = p.with_extension("error");
        match (model.exists(), error.exists()) {
            (true, false) => {
                let log = got.unwrap_or_else(|e| panic!("{}: {e}", p.display()));
                assert_eq!(
                    runlog::canonical(&log),
                    fs::read_to_string(&model).unwrap().replace("\r\n", "\n"),
                    "{}",
                    p.display()
                );
                let good = bytes.len() - log.torn_tail;
                assert_eq!(
                    runlog::encode(&log.header, &log.records).unwrap(),
                    bytes[..good],
                    "{} does not re-encode to itself",
                    p.display()
                );
                valid_n += 1;
                if log.torn_tail > 0 {
                    torn_n += 1;
                }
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
        valid_n >= 25 && torn_n >= 12 && error_n >= 15,
        "{valid_n} valid ({torn_n} torn), {error_n} error files"
    );
    for c in runlog::CODES {
        assert!(codes.contains(*c), "no golden file pins {c}");
    }
}

#[test]
fn the_golden_inputs_still_read_as_frozen() {
    // Catches a change to the generators above that would leave the frozen files and the code disagreeing silently.
    for (name, bytes) in valid() {
        let p = dir().join(format!("{name}.cxl"));
        if p.exists() {
            assert_eq!(fs::read(&p).unwrap(), bytes, "{name}");
        }
    }
}

fn cut(chunks: &[&[u8]]) -> Vec<(Vec<u8>, bool)> {
    let mut l = Lines::default();
    let mut out: Vec<(Vec<u8>, bool)> = chunks.iter().flat_map(|c| l.feed(c)).collect();
    out.extend(l.finish());
    out
}

#[test]
fn lines_are_cut_at_newlines_whatever_the_chunking() {
    let text: &[u8] = b"one\n\ntwo\nthree";
    let want = vec![
        (b"one".to_vec(), false),
        (vec![], false),
        (b"two".to_vec(), false),
        (b"three".to_vec(), true),
    ];
    assert_eq!(cut(&[text]), want);
    let bytes: Vec<&[u8]> = text.chunks(1).collect();
    assert_eq!(cut(&bytes), want);
    assert_eq!(
        cut(&[&b"one\n"[..], &b""[..]]),
        vec![(b"one".to_vec(), false)]
    );
}

#[test]
fn long_lines_are_split_at_64_kib_with_the_open_flag() {
    let mut text = vec![b'x'; MAX_PAYLOAD * 2 + 5];
    text.push(b'\n');
    for chunk in [text.len(), 1000, 1] {
        let pieces: Vec<&[u8]> = text.chunks(chunk).collect();
        let got = cut(&pieces);
        assert_eq!(got.len(), 3, "chunk {chunk}");
        assert_eq!(
            (got[0].0.len(), got[0].1, got[1].0.len(), got[1].1),
            (MAX_PAYLOAD, true, MAX_PAYLOAD, true)
        );
        assert_eq!((got[2].0.len(), got[2].1), (5, false));
    }
    // A line of exactly 64 KiB followed by its newline is one closed record, even when the newline comes later.
    let exact = vec![b'y'; MAX_PAYLOAD];
    assert_eq!(
        cut(&[exact.as_slice(), &b"\n"[..]]),
        vec![(exact.clone(), false)]
    );
}

#[test]
fn the_writer_writes_what_the_reader_reads_and_caps_the_file() {
    let d = std::env::temp_dir().join(format!("arch-run-runlog-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    let p = d.join("1.cxl");
    let mut w = Writer::create(&p, &header(), 0).unwrap();
    assert!(
        Writer::create(&p, &header(), 0).is_err(),
        "never replaces a file"
    );
    let big = vec![b'z'; MAX_PAYLOAD];
    let mut written = 0;
    while w.dropped() == 0 {
        w.line(Stream::Stdout, big.clone(), true).unwrap();
        written += 1;
    }
    w.line(Stream::Stderr, b"also dropped".to_vec(), false)
        .unwrap();
    w.finish(Exit::Signal(9)).unwrap();
    let bytes = fs::read(&p).unwrap();
    let log = runlog::read(&bytes).unwrap();
    assert_eq!(log.torn_tail, 0);
    let n = log.records.len();
    assert_eq!(n, written - 1 + 2);
    assert_eq!(log.records[n - 2].body, Body::Dropped(2));
    assert_eq!(log.records[n - 1].body, Body::Exit(Exit::Signal(9)));
    // Every line record fit under the cap (a cap under the minimum is raised to it).
    let lines_end = bytes.len() - (20 + 8) - (20 + 5);
    assert!(lines_end as u64 <= MIN_MAX_BYTES);
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn a_writer_refuses_a_header_a_reader_would_refuse() {
    let mut h = header();
    h.node = "Not-A-Host".into();
    assert_eq!(h.encode().unwrap_err().code(), "bad-text");
    h = header();
    h.start = 0;
    assert_eq!(h.encode().unwrap_err().code(), "bad-value");
}
