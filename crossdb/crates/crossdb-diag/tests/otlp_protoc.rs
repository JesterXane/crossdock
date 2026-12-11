//! The OTLP encoder against the specification's own `.proto` files (DB 11 design decision 17).
//!
//! Google's `protoc --decode` reads our bytes with the pinned opentelemetry-proto v1.12.0 messages and prints them
//! as protobuf text. The test fails if `protoc` rejects the bytes, if it prints any field as a bare number (a field
//! number the message does not define, or a known number with the wrong wire type, which protoc keeps as an unknown
//! field), or if an expected field name and value is missing.
//!
//! It needs `CROSSDB_PROTOC` (the `protoc` binary) and `CROSSDB_OTLP_PROTO` (the opentelemetry-proto checkout).
//! CI's Linux legs set both and `CROSSDB_REQUIRE_PROTOC=1`, so a missing tool fails there; elsewhere the test says
//! it was skipped and passes.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;

use crossdb_diag::Code;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, ExplicitPoint, MetricPoint, MetricValue, MetricsRegistry};
use crossdb_diag::otlp::{Origin, encode_logs, encode_metrics, encode_spans};
use crossdb_diag::telemetry::{LogRecord, Severity, SpanEvent, SpanKind, SpanRecord, Status};
use crossdb_diag::trace::{SpanId, TraceContext};

fn tools() -> Option<(PathBuf, PathBuf)> {
    let protoc = std::env::var_os("CROSSDB_PROTOC").map(PathBuf::from);
    let proto = std::env::var_os("CROSSDB_OTLP_PROTO").map(PathBuf::from);
    match (protoc, proto) {
        (Some(a), Some(b)) => Some((a, b)),
        _ => {
            assert!(
                std::env::var_os("CROSSDB_REQUIRE_PROTOC").is_none(),
                "CROSSDB_REQUIRE_PROTOC is set but CROSSDB_PROTOC or CROSSDB_OTLP_PROTO is not"
            );
            eprintln!("skipped: set CROSSDB_PROTOC and CROSSDB_OTLP_PROTO to run the protoc check");
            None
        }
    }
}

/// Decodes `bytes` as `message` from `file` and returns protoc's text.
fn decode(bytes: &[u8], message: &str, file: &str) -> Option<String> {
    let (protoc, root) = tools()?;
    let dir = std::env::temp_dir().join(format!("crossdb-otlp-protoc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = dir.join(format!("{message}.bin"));
    std::fs::write(&input, bytes).unwrap();
    let out = Command::new(protoc)
        .arg(format!("--decode={message}"))
        .arg(format!("--proto_path={}", root.display()))
        .arg(file)
        .stdin(std::fs::File::open(&input).unwrap())
        .output()
        .expect("run protoc");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "protoc failed: {}\n{text}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in text.lines() {
        let t = line.trim_start();
        let unknown = t
            .split_once(':')
            .is_some_and(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
            || t.split_once(" {")
                .is_some_and(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()));
        assert!(!unknown, "protoc printed an unknown field: {line}\n{text}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    Some(text)
}

fn has(text: &str, expected: &[&str]) {
    for e in expected {
        assert!(text.contains(e), "missing `{e}` in:\n{text}");
    }
}

fn ctx() -> TraceContext {
    TraceContext::parse("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01").unwrap()
}

#[test]
fn logs_decode_as_export_logs_service_request() {
    let bytes = encode_logs(
        &Origin::crossdb("node-1"),
        &[LogRecord {
            time_unix_nano: 1_700_000_000_000_000_001,
            severity: Severity::Warn,
            event_name: "storage.detected".into(),
            body: "body text".into(),
            fields: vec![
                Field::new("fs", "ext4"),
                Field::new("remote", true),
                Field::new("pages", 4096u64),
                Field::new("ratio", 0.5f64),
            ],
            trace: Some(ctx()),
        }],
    );
    let Some(text) = decode(
        &bytes,
        "opentelemetry.proto.collector.logs.v1.ExportLogsServiceRequest",
        "opentelemetry/proto/collector/logs/v1/logs_service.proto",
    ) else {
        return;
    };
    has(
        &text,
        &[
            "resource_logs {",
            "scope_logs {",
            "log_records {",
            "key: \"service.name\"",
            "string_value: \"crossdb\"",
            "key: \"service.instance.id\"",
            "name: \"crossdb-diag\"",
            "time_unix_nano: 1700000000000000001",
            "observed_time_unix_nano: 1700000000000000001",
            "severity_number: SEVERITY_NUMBER_WARN",
            "severity_text: \"WARN\"",
            "string_value: \"body text\"",
            "bool_value: true",
            "int_value: 4096",
            "double_value: 0.5",
            "flags: 1",
            "event_name: \"storage.detected\"",
        ],
    );
}

#[test]
fn spans_decode_as_export_trace_service_request() {
    let bytes = encode_spans(
        &Origin::crossdb(""),
        &[SpanRecord {
            trace_id: ctx().trace_id,
            span_id: SpanId([9; 8]),
            parent_span_id: Some(ctx().span_id),
            parent_remote: true,
            flags: 1,
            name: "query".into(),
            kind: SpanKind::Server,
            start_unix_nano: 100,
            end_unix_nano: 250,
            fields: vec![Field::new("rows", 3u64)],
            events: vec![SpanEvent {
                time_unix_nano: 200,
                name: "page.read".into(),
                fields: vec![Field::new("page", 7u64)],
            }],
            status: Status::Error {
                code: Code::PageChecksumMismatch,
                message: "page 7".into(),
            },
        }],
    );
    let Some(text) = decode(
        &bytes,
        "opentelemetry.proto.collector.trace.v1.ExportTraceServiceRequest",
        "opentelemetry/proto/collector/trace/v1/trace_service.proto",
    ) else {
        return;
    };
    has(
        &text,
        &[
            "resource_spans {",
            "scope_spans {",
            "spans {",
            "trace_id: ",
            "parent_span_id: ",
            "name: \"query\"",
            "kind: SPAN_KIND_SERVER",
            "start_time_unix_nano: 100",
            "end_time_unix_nano: 250",
            "key: \"crossdb.error.code\"",
            "string_value: \"PageChecksumMismatch\"",
            "events {",
            "time_unix_nano: 200",
            "name: \"page.read\"",
            "status {",
            "message: \"page 7\"",
            "code: STATUS_CODE_ERROR",
            // Trace flags 0x01, HAS_IS_REMOTE 0x100, IS_REMOTE 0x200.
            "flags: 769",
        ],
    );
}

#[test]
fn metrics_decode_as_export_metrics_service_request() {
    let r = MetricsRegistry::new(1, 10);
    r.counter("pages.read", "{page}", "Pages read.").add(0, 42);
    r.gauge("buffered", "{record}", "Records buffered.").set(-2);
    let h = r.histogram("read.ns", "ns", "Read time.", 3);
    for v in [0, 1, 5, 100, 9000] {
        h.record(0, v);
    }
    r.add_source(|out| {
        out.push(MetricPoint {
            descriptor: Descriptor {
                name: "runtime.core.poll_time",
                unit: "ns",
                description: "Poll time.",
            },
            attributes: vec![Field::new("core", 3i64)],
            value: MetricValue::Explicit(ExplicitPoint {
                count: 3,
                sum: 12,
                bounds: vec![1, 3, 7],
                counts: vec![0, 1, 2, 0],
                min: Some(2),
                max: Some(5),
            }),
        })
    });
    let bytes = encode_metrics(&Origin::crossdb("x"), &r.snapshot(20));
    let Some(text) = decode(
        &bytes,
        "opentelemetry.proto.collector.metrics.v1.ExportMetricsServiceRequest",
        "opentelemetry/proto/collector/metrics/v1/metrics_service.proto",
    ) else {
        return;
    };
    has(
        &text,
        &[
            "resource_metrics {",
            "scope_metrics {",
            "name: \"pages.read\"",
            "unit: \"{page}\"",
            "description: \"Pages read.\"",
            "sum {",
            "as_int: 42",
            "aggregation_temporality: AGGREGATION_TEMPORALITY_CUMULATIVE",
            "is_monotonic: true",
            "gauge {",
            "as_int: -2",
            "exponential_histogram {",
            "count: 5",
            "sum: 9106",
            "scale: 3",
            "zero_count: 1",
            "positive {",
            "offset: -1",
            "bucket_counts: 1",
            "min: 0",
            "max: 9000",
            "start_time_unix_nano: 10",
            "time_unix_nano: 20",
            "histogram {",
            "key: \"core\"",
            "int_value: 3",
            "explicit_bounds: 1",
            "explicit_bounds: 7",
            "bucket_counts: 2",
            "count: 3",
        ],
    );
}
