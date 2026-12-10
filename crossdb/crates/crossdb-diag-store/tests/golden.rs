//! Golden files of `quarantine-log/1` and `otlp-file/1` (rule 14; wiki: CrossDB-Quarantine-Log-Format and
//! CrossDB-OTLP-File-Format): every later version must read them as below. crossdb-golden checks their digests too.
//! To regenerate after an intentional change of the *examples* (never of version 1's layout), run
//! `cargo test -p crossdb-diag-store --test golden -- --ignored write_golden_files`, delete the changed files' lines
//! from `DIGESTS`, run `cargo run -p crossdb-policy -- formats --write-digests`, and review the diff.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use crossdb_diag::Code;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{MetricValue, MetricsRegistry};
use crossdb_diag::otlp::{
    Origin, decode_logs, decode_metrics, decode_spans, encode_logs, encode_metrics, encode_spans,
};
use crossdb_diag::telemetry::{LogRecord, Severity, SpanKind, SpanRecord, Status};
use crossdb_diag::trace::{SpanId, TraceContext};
use crossdb_diag_store::otlp_file::{self, Header, Signal};
use crossdb_diag_store::quarantine::{self, Entry, Kind};

fn dir(kind: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("golden")
        .join(kind)
        .join("v1")
}

fn entry(kind: Kind, unit: u64, time: u64, reason: &str) -> Entry {
    Entry {
        kind,
        time_unix_nano: time,
        file: "data/orders.cdb".into(),
        unit,
        code: "PageChecksumMismatch".into(),
        reason: reason.into(),
    }
}

fn two_pages() -> Vec<Entry> {
    vec![
        entry(
            Kind::Quarantine,
            7,
            1_765_000_000_000_000_001,
            "page checksum 0x1a2b3c4d, computed 0x00c0ffee",
        ),
        entry(
            Kind::Quarantine,
            9,
            1_765_000_000_000_000_002,
            "page checksum 0x00000000, computed 0x5eed5eed",
        ),
        entry(
            Kind::Release,
            7,
            1_765_000_000_000_000_003,
            "rebuilt from the WAL",
        ),
    ]
}

fn quarantine_bytes(entries: &[Entry]) -> Vec<u8> {
    let mut b = quarantine::new_header();
    for e in entries {
        b.extend(quarantine::encode(e).unwrap());
    }
    b
}

fn origin() -> Origin {
    Origin {
        service_name: "crossdb".into(),
        service_version: "golden".into(),
        instance_id: "golden-1".into(),
    }
}

fn ctx() -> TraceContext {
    TraceContext::parse("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01").unwrap()
}

/// The three payloads of `three-signals.cdbotlp`, as written when the file was made.
fn payloads() -> Vec<(Signal, Vec<u8>)> {
    let logs = encode_logs(
        &origin(),
        &[LogRecord {
            time_unix_nano: 1_765_000_000_000_000_010,
            severity: Severity::Error,
            event_name: "error".into(),
            body: String::new(),
            fields: vec![
                Field::new("code", "PageChecksumMismatch"),
                Field::new("sqlstate", "XX001"),
                Field::new("page", 7u64),
            ],
            trace: Some(ctx()),
        }],
    );
    let spans = encode_spans(
        &origin(),
        &[SpanRecord {
            trace_id: ctx().trace_id,
            span_id: SpanId([0x11; 8]),
            parent_span_id: Some(ctx().span_id),
            parent_remote: true,
            flags: 1,
            name: "page.read".into(),
            kind: SpanKind::Internal,
            start_unix_nano: 1_765_000_000_000_000_000,
            end_unix_nano: 1_765_000_000_000_000_020,
            fields: vec![Field::new("page", 7u64)],
            events: vec![],
            status: Status::Error {
                code: Code::PageChecksumMismatch,
                message: "page 7".into(),
            },
        }],
    );
    let r = MetricsRegistry::new(1, 1_765_000_000_000_000_000);
    r.counter("crossdb.pages.read", "{page}", "Pages read.")
        .add(0, 12);
    let h = r.histogram("crossdb.page.read.duration", "ns", "Page read time.", 3);
    for v in [900, 1_000, 1_100, 25_000] {
        h.record(0, v);
    }
    let metrics = encode_metrics(&origin(), &r.snapshot(1_765_000_000_000_000_030));
    vec![
        (Signal::Logs, logs),
        (Signal::Traces, spans),
        (Signal::Metrics, metrics),
    ]
}

fn otlp_bytes(records: &[(Signal, Vec<u8>)]) -> Vec<u8> {
    let mut b = otlp_file::encode_header(Header {
        created_unix_nano: 1_765_000_000_000_000_000,
        sequence: 1,
    });
    for (s, p) in records {
        b.extend(otlp_file::encode_record(*s, p).unwrap());
    }
    b
}

#[test]
fn version_1_quarantine_logs_open_as_specified() {
    let d = dir("quarantine-log");
    let read = |name: &str| {
        let p = d.join(name);
        quarantine::read(&p, &std::fs::read(&p).unwrap()).unwrap()
    };
    let empty = read("empty.cdbq");
    assert_eq!((empty.entries.len(), empty.tail), (0, 0));
    let two = read("two-pages.cdbq");
    assert_eq!(two.entries, two_pages());
    assert_eq!(two.tail, 0);
    let torn = read("torn-tail.cdbq");
    assert_eq!(torn.entries, two_pages());
    assert_eq!(torn.tail, 20);
    // Version 1's writer reproduces the files byte for byte.
    assert_eq!(
        std::fs::read(d.join("two-pages.cdbq")).unwrap(),
        quarantine_bytes(&two_pages())
    );
    assert_eq!(
        std::fs::read(d.join("empty.cdbq")).unwrap(),
        quarantine::new_header()
    );
}

#[test]
fn version_1_otlp_files_read_as_specified() {
    let d = dir("otlp-file");
    let file = |name: &str| {
        let p = d.join(name);
        let bytes = std::fs::read(&p).unwrap();
        (otlp_file::read(&p, &bytes).unwrap(), bytes)
    };
    let (c, bytes) = file("three-signals.cdbotlp");
    assert_eq!(
        c.header,
        Header {
            created_unix_nano: 1_765_000_000_000_000_000,
            sequence: 1
        }
    );
    assert_eq!(c.tail, 0);
    assert_eq!(
        c.records.iter().map(|r| r.0).collect::<Vec<_>>(),
        [Signal::Logs, Signal::Traces, Signal::Metrics]
    );
    // Framing the payloads again gives the same bytes.
    assert_eq!(otlp_bytes(&c.records), bytes);
    // The payloads decode to what was written.
    let (o, logs) = decode_logs(&c.records[0].1).unwrap();
    assert_eq!(o, origin());
    assert_eq!(logs[0].event_name, "error");
    assert_eq!(logs[0].trace.map(|t| t.trace_id), Some(ctx().trace_id));
    let spans = decode_spans(&c.records[1].1).unwrap().1;
    assert_eq!(spans[0].name, "page.read");
    assert_eq!(spans[0].parent_remote, Some(true));
    let metrics = decode_metrics(&c.records[2].1).unwrap().1;
    assert_eq!(metrics[0].value, MetricValue::Counter(12));
    match &metrics[1].value {
        MetricValue::Histogram(h) => assert_eq!(
            (h.count, h.sum, h.min, h.max),
            (4, 28_000, Some(900), Some(25_000))
        ),
        other => panic!("{other:?}"),
    }
    let (torn, _) = file("torn-tail.cdbotlp");
    assert_eq!(torn.records, c.records);
    assert_eq!(torn.tail, 12);
}

#[test]
#[ignore = "regenerates the golden files; run by hand only"]
fn write_golden_files() {
    let q = dir("quarantine-log");
    std::fs::create_dir_all(&q).unwrap();
    std::fs::write(q.join("empty.cdbq"), quarantine::new_header()).unwrap();
    let two = quarantine_bytes(&two_pages());
    std::fs::write(q.join("two-pages.cdbq"), &two).unwrap();
    let mut torn = two;
    torn.extend_from_slice(
        &quarantine::encode(&entry(Kind::Quarantine, 11, 4, "torn")).unwrap()[..20],
    );
    std::fs::write(q.join("torn-tail.cdbq"), torn).unwrap();

    let o = dir("otlp-file");
    std::fs::create_dir_all(&o).unwrap();
    let three = otlp_bytes(&payloads());
    std::fs::write(o.join("three-signals.cdbotlp"), &three).unwrap();
    let mut torn = three;
    torn.extend_from_slice(&otlp_file::encode_record(Signal::Logs, b"torn").unwrap()[..12]);
    std::fs::write(o.join("torn-tail.cdbotlp"), torn).unwrap();
}
