//! OTLP protobuf encoding (DB 11 design decision 7): the three export requests of OpenTelemetry protocol
//! `opentelemetry-proto` v1.12.0, written and read by hand.
//!
//! - `ExportLogsServiceRequest`, `ExportTraceServiceRequest` and `ExportMetricsServiceRequest`
//!   (`opentelemetry/proto/collector/{logs,trace,metrics}/v1/*_service.proto`), each one resource and one
//!   instrumentation scope.
//! - Protobuf encoding (<https://protobuf.dev/programming-guides/encoding/>): a field is a varint tag
//!   `(number << 3) | wire type` (0 varint, 1 fixed 64-bit, 2 length-delimited, 5 fixed 32-bit) and its value;
//!   `sint32` is ZigZag-encoded; fixed-width values and doubles are little-endian; a packed repeated field is one
//!   length-delimited record.
//! - The decoder reads what the encoder writes (for `crossdb-diag dump` and the round-trip tests). It skips fields
//!   it does not know, never reads past its input, and nests at most [`MAX_DEPTH`] messages deep. An `AnyValue`
//!   array or key-value list is skipped (the encoder never writes one).
//!
//! CI also decodes the encoder's output with `protoc --decode` against the pinned `.proto` files, so a field number
//! or wire type that differs from the specification fails the build.

use crate::codes::Code;
use crate::error::{Error, Field, Value};
use crate::metrics::{ExplicitPoint, HistogramPoint, MetricValue, MetricsSnapshot};
use crate::telemetry::{LogRecord, Severity, SpanKind, SpanRecord, Status};
use crate::trace::{SpanId, TraceContext, TraceId};

/// The deepest message nesting the decoder follows.
pub const MAX_DEPTH: usize = 16;

/// Span flags (`trace.proto` `SpanFlags`): the low 8 bits are the W3C trace flags; bit 8 says whether bit 9 is
/// known; bit 9 says the parent was remote.
const HAS_IS_REMOTE: u32 = 0x100;
const IS_REMOTE: u32 = 0x200;

/// Attribute keys that carry a failed span's error code (CrossDB's own namespace).
const ERROR_CODE_KEY: &str = "crossdb.error.code";

/// Who produced the telemetry: the OTLP `Resource` attributes `service.name`, `service.version` and
/// `service.instance.id` (OpenTelemetry semantic conventions, service attributes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Origin {
    pub service_name: String,
    pub service_version: String,
    pub instance_id: String,
}

impl Origin {
    /// `crossdb`, this crate's version, and the given instance id.
    pub fn crossdb(instance_id: impl Into<String>) -> Origin {
        Origin {
            service_name: "crossdb".to_string(),
            service_version: env!("CARGO_PKG_VERSION").to_string(),
            instance_id: instance_id.into(),
        }
    }
}

const SCOPE_NAME: &str = "crossdb-diag";

// ---------------------------------------------------------------------------------------------------------------
// Writer

#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    fn tag(&mut self, field: u32, wire: u8) {
        self.varint((u64::from(field) << 3) | u64::from(wire));
    }

    fn int(&mut self, field: u32, v: i64) {
        // int32/int64/enum: two's complement as a 64-bit varint.
        if v != 0 {
            self.tag(field, 0);
            self.varint(v as u64);
        }
    }

    fn sint32(&mut self, field: u32, v: i32) {
        if v != 0 {
            self.tag(field, 0);
            self.varint(u64::from(((v << 1) ^ (v >> 31)) as u32));
        }
    }

    fn boolean(&mut self, field: u32, v: bool) {
        if v {
            self.tag(field, 0);
            self.varint(1);
        }
    }

    fn fixed64(&mut self, field: u32, v: u64) {
        if v != 0 {
            self.tag(field, 1);
            self.0.extend_from_slice(&v.to_le_bytes());
        }
    }

    fn fixed32(&mut self, field: u32, v: u32) {
        if v != 0 {
            self.tag(field, 5);
            self.0.extend_from_slice(&v.to_le_bytes());
        }
    }

    /// A double, written even when zero (for `optional double` fields, presence matters).
    fn double_always(&mut self, field: u32, v: f64) {
        self.tag(field, 1);
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn bytes(&mut self, field: u32, b: &[u8]) {
        if !b.is_empty() {
            self.bytes_always(field, b);
        }
    }

    fn bytes_always(&mut self, field: u32, b: &[u8]) {
        self.tag(field, 2);
        self.varint(b.len() as u64);
        self.0.extend_from_slice(b);
    }

    fn string(&mut self, field: u32, s: &str) {
        self.bytes(field, s.as_bytes());
    }

    fn message(&mut self, field: u32, f: impl FnOnce(&mut W)) {
        let mut inner = W::default();
        f(&mut inner);
        self.bytes_always(field, &inner.0);
    }
}

fn any_value(w: &mut W, v: &Value) {
    match v {
        Value::Str(s) => w.bytes_always(1, s.as_bytes()),
        Value::Bool(b) => {
            w.tag(2, 0);
            w.varint(u64::from(*b));
        }
        Value::I64(i) => {
            w.tag(3, 0);
            w.varint(*i as u64);
        }
        // AnyValue has no unsigned integer; values above i64::MAX are clamped.
        Value::U64(u) => {
            w.tag(3, 0);
            w.varint(i64::try_from(*u).unwrap_or(i64::MAX) as u64);
        }
        Value::F64(d) => w.double_always(4, *d),
        Value::Bytes(b) => w.bytes_always(7, b),
    }
}

fn key_value(w: &mut W, field: u32, key: &str, value: &Value) {
    w.message(field, |kv| {
        kv.string(1, key);
        kv.message(2, |av| any_value(av, value));
    });
}

fn attributes(w: &mut W, field: u32, fields: &[Field]) {
    for f in fields {
        key_value(w, field, f.key, &f.value);
    }
}

fn resource(w: &mut W, origin: &Origin) {
    // Resource { attributes = 1 }
    w.message(1, |r| {
        key_value(
            r,
            1,
            "service.name",
            &Value::from(origin.service_name.as_str()),
        );
        key_value(
            r,
            1,
            "service.version",
            &Value::from(origin.service_version.as_str()),
        );
        if !origin.instance_id.is_empty() {
            key_value(
                r,
                1,
                "service.instance.id",
                &Value::from(origin.instance_id.as_str()),
            );
        }
    });
}

fn scope(w: &mut W) {
    // InstrumentationScope { name = 1, version = 2 }
    w.message(1, |s| {
        s.string(1, SCOPE_NAME);
        s.string(2, env!("CARGO_PKG_VERSION"));
    });
}

/// Encodes log records as an `ExportLogsServiceRequest`.
pub fn encode_logs(origin: &Origin, logs: &[LogRecord]) -> Vec<u8> {
    let mut w = W::default();
    // ExportLogsServiceRequest { resource_logs = 1 } -> ResourceLogs { resource = 1, scope_logs = 2 }
    w.message(1, |rl| {
        resource(rl, origin);
        // ScopeLogs { scope = 1, log_records = 2 }
        rl.message(2, |sl| {
            scope(sl);
            for l in logs {
                sl.message(2, |m| {
                    m.fixed64(1, l.time_unix_nano);
                    m.int(2, i64::from(l.severity.number()));
                    m.string(3, l.severity.text());
                    if !l.body.is_empty() {
                        m.message(5, |av| any_value(av, &Value::from(l.body.as_str())));
                    }
                    attributes(m, 6, &l.fields);
                    if let Some(t) = &l.trace {
                        m.fixed32(8, u32::from(t.flags));
                        m.bytes(9, &t.trace_id.0);
                        m.bytes(10, &t.span_id.0);
                    }
                    m.fixed64(11, l.time_unix_nano);
                    m.string(12, &l.event_name);
                });
            }
        });
    });
    w.0
}

/// Encodes finished spans as an `ExportTraceServiceRequest`.
pub fn encode_spans(origin: &Origin, spans: &[SpanRecord]) -> Vec<u8> {
    let mut w = W::default();
    // ExportTraceServiceRequest { resource_spans = 1 } -> ResourceSpans { resource = 1, scope_spans = 2 }
    w.message(1, |rs| {
        resource(rs, origin);
        // ScopeSpans { scope = 1, spans = 2 }
        rs.message(2, |ss| {
            scope(ss);
            for s in spans {
                ss.message(2, |m| {
                    m.bytes(1, &s.trace_id.0);
                    m.bytes(2, &s.span_id.0);
                    if let Some(p) = &s.parent_span_id {
                        m.bytes(4, &p.0);
                    }
                    m.string(5, &s.name);
                    m.int(6, s.kind as i64);
                    m.fixed64(7, s.start_unix_nano);
                    m.fixed64(8, s.end_unix_nano);
                    attributes(m, 9, &s.fields);
                    if let Status::Error { code, .. } = &s.status {
                        key_value(m, 9, ERROR_CODE_KEY, &Value::from(code.name()));
                    }
                    for e in &s.events {
                        // Span.Event { time_unix_nano = 1, name = 2, attributes = 3 }
                        m.message(11, |em| {
                            em.fixed64(1, e.time_unix_nano);
                            em.string(2, &e.name);
                            attributes(em, 3, &e.fields);
                        });
                    }
                    // Status { message = 2, code = 3 }: UNSET 0, OK 1, ERROR 2.
                    match &s.status {
                        Status::Unset => {}
                        Status::Ok => m.message(15, |st| st.int(3, 1)),
                        Status::Error { message, .. } => m.message(15, |st| {
                            st.string(2, message);
                            st.int(3, 2);
                        }),
                    }
                    let mut flags = u32::from(s.flags);
                    if s.parent_span_id.is_some() {
                        flags |= HAS_IS_REMOTE | if s.parent_remote { IS_REMOTE } else { 0 };
                    }
                    m.fixed32(16, flags);
                });
            }
        });
    });
    w.0
}

/// Encodes a metrics snapshot as an `ExportMetricsServiceRequest`. Counters are cumulative monotonic sums, gauges
/// gauges, histograms cumulative exponential histograms.
pub fn encode_metrics(origin: &Origin, snapshot: &MetricsSnapshot) -> Vec<u8> {
    let (start, time) = (snapshot.start_unix_nano, snapshot.time_unix_nano);
    let mut w = W::default();
    // ExportMetricsServiceRequest { resource_metrics = 1 } -> ResourceMetrics { resource = 1, scope_metrics = 2 }
    w.message(1, |rm| {
        resource(rm, origin);
        // ScopeMetrics { scope = 1, metrics = 2 }
        rm.message(2, |sm| {
            scope(sm);
            for p in &snapshot.points {
                // Metric { name = 1, description = 2, unit = 3, gauge = 5, sum = 7, exponential_histogram = 10 }
                sm.message(2, |m| {
                    m.string(1, p.descriptor.name);
                    m.string(2, p.descriptor.description);
                    m.string(3, p.descriptor.unit);
                    // NumberDataPoint { start_time_unix_nano = 2, time_unix_nano = 3, as_int = 6 (sfixed64) }
                    let attrs = &p.attributes;
                    // NumberDataPoint.attributes = 7
                    let number = |dp: &mut W, v: i64| {
                        attributes(dp, 7, attrs);
                        dp.fixed64(2, start);
                        dp.fixed64(3, time);
                        dp.tag(6, 1);
                        dp.0.extend_from_slice(&v.to_le_bytes());
                    };
                    match &p.value {
                        MetricValue::Counter(v) => m.message(7, |sum| {
                            // Sum { data_points = 1, aggregation_temporality = 2 (CUMULATIVE = 2), is_monotonic = 3 }
                            sum.message(1, |dp| number(dp, i64::try_from(*v).unwrap_or(i64::MAX)));
                            sum.int(2, 2);
                            sum.boolean(3, true);
                        }),
                        MetricValue::Gauge(v) => {
                            m.message(5, |g| g.message(1, |dp| number(dp, *v)))
                        }
                        MetricValue::Histogram(h) => m.message(10, |eh| {
                            // ExponentialHistogram { data_points = 1, aggregation_temporality = 2 }
                            eh.message(1, |dp| {
                                // ExponentialHistogramDataPoint.attributes = 1
                                attributes(dp, 1, attrs);
                                dp.fixed64(2, start);
                                dp.fixed64(3, time);
                                dp.fixed64(4, h.count);
                                dp.double_always(5, h.sum as f64);
                                dp.sint32(6, i32::from(h.scale));
                                dp.fixed64(7, h.zero_count);
                                if !h.positive.is_empty() {
                                    // Buckets { offset = 1 (sint32), bucket_counts = 2 (packed uint64) }
                                    dp.message(8, |b| {
                                        b.sint32(1, h.offset);
                                        let mut packed = W::default();
                                        for c in &h.positive {
                                            packed.varint(*c);
                                        }
                                        b.bytes_always(2, &packed.0);
                                    });
                                }
                                if let (Some(min), Some(max)) = (h.min, h.max) {
                                    dp.double_always(12, min as f64);
                                    dp.double_always(13, max as f64);
                                }
                            });
                            eh.int(2, 2);
                        }),
                        MetricValue::Explicit(h) => m.message(9, |hist| {
                            // Histogram { data_points = 1, aggregation_temporality = 2 }
                            hist.message(1, |dp| {
                                // HistogramDataPoint { attributes = 9, start_time_unix_nano = 2,
                                // time_unix_nano = 3, count = 4, sum = 5, bucket_counts = 6 (packed fixed64),
                                // explicit_bounds = 7 (packed double), min = 11, max = 12 }
                                attributes(dp, 9, attrs);
                                dp.fixed64(2, start);
                                dp.fixed64(3, time);
                                dp.fixed64(4, h.count);
                                dp.double_always(5, h.sum as f64);
                                let mut counts = Vec::with_capacity(h.counts.len() * 8);
                                for c in &h.counts {
                                    counts.extend_from_slice(&c.to_le_bytes());
                                }
                                dp.bytes(6, &counts);
                                let mut bounds = Vec::with_capacity(h.bounds.len() * 8);
                                for b in &h.bounds {
                                    bounds.extend_from_slice(&(*b as f64).to_le_bytes());
                                }
                                dp.bytes(7, &bounds);
                                if let (Some(min), Some(max)) = (h.min, h.max) {
                                    dp.double_always(11, min as f64);
                                    dp.double_always(12, max as f64);
                                }
                            });
                            hist.int(2, 2);
                        }),
                    }
                });
            }
        });
    });
    w.0
}

// ---------------------------------------------------------------------------------------------------------------
// Reader

fn invalid(what: &str) -> Error {
    Error::new(Code::EncodingInvalid, format!("OTLP: {what}"))
}

/// One field read from a message.
enum Wire<'a> {
    Varint(u64),
    I64(u64),
    Len(&'a [u8]),
    I32(u32),
}

struct R<'a> {
    buf: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> R<'a> {
    fn new(buf: &'a [u8], depth: usize) -> Result<R<'a>, Error> {
        if depth > MAX_DEPTH {
            return Err(invalid("messages nested too deeply"));
        }
        Ok(R { buf, pos: 0, depth })
    }

    fn sub(&self, buf: &'a [u8]) -> Result<R<'a>, Error> {
        R::new(buf, self.depth + 1)
    }

    fn varint(&mut self) -> Result<u64, Error> {
        let mut v = 0u64;
        for i in 0..10 {
            let b = *self
                .buf
                .get(self.pos)
                .ok_or_else(|| invalid("truncated varint"))?;
            self.pos += 1;
            if i == 9 && b > 1 {
                return Err(invalid("varint longer than 64 bits"));
            }
            v |= u64::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(invalid("varint longer than 10 bytes"))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len());
        let end = end.ok_or_else(|| invalid("field runs past the end of its message"))?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    /// The next field, or `None` at the end.
    fn next(&mut self) -> Result<Option<(u32, Wire<'a>)>, Error> {
        if self.pos == self.buf.len() {
            return Ok(None);
        }
        let tag = self.varint()?;
        let field = u32::try_from(tag >> 3).map_err(|_| invalid("field number too large"))?;
        if field == 0 {
            return Err(invalid("field number 0"));
        }
        let wire = match tag & 7 {
            0 => Wire::Varint(self.varint()?),
            1 => Wire::I64(u64::from_le_bytes(
                self.take(8)?.try_into().map_err(|_| invalid("fixed64"))?,
            )),
            2 => {
                let n = usize::try_from(self.varint()?).map_err(|_| invalid("length too large"))?;
                Wire::Len(self.take(n)?)
            }
            5 => Wire::I32(u32::from_le_bytes(
                self.take(4)?.try_into().map_err(|_| invalid("fixed32"))?,
            )),
            w => return Err(invalid(&format!("unsupported wire type {w}"))),
        };
        Ok(Some((field, wire)))
    }
}

fn utf8(b: &[u8]) -> Result<String, Error> {
    String::from_utf8(b.to_vec()).map_err(|_| invalid("string field is not UTF-8"))
}

fn read_any(r: &R<'_>, b: &[u8]) -> Result<Option<Value>, Error> {
    let mut a = r.sub(b)?;
    let mut out = None;
    while let Some((f, w)) = a.next()? {
        out = match (f, w) {
            (1, Wire::Len(s)) => Some(Value::Str(utf8(s)?)),
            (2, Wire::Varint(v)) => Some(Value::Bool(v != 0)),
            (3, Wire::Varint(v)) => Some(Value::I64(v as i64)),
            (4, Wire::I64(v)) => Some(Value::F64(f64::from_bits(v))),
            (7, Wire::Len(s)) => Some(Value::Bytes(s.to_vec())),
            _ => out,
        };
    }
    Ok(out)
}

/// A decoded key-value; keys are owned because decoded records outlive the input.
fn read_kv(r: &R<'_>, b: &[u8]) -> Result<(String, Value), Error> {
    let mut kv = r.sub(b)?;
    let (mut key, mut value) = (String::new(), Value::Str(String::new()));
    while let Some((f, w)) = kv.next()? {
        match (f, w) {
            (1, Wire::Len(s)) => key = utf8(s)?,
            (2, Wire::Len(s)) => {
                if let Some(v) = read_any(&kv, s)? {
                    value = v;
                }
            }
            _ => {}
        }
    }
    Ok((key, value))
}

/// A decoded attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub key: String,
    pub value: Value,
}

fn read_origin(r: &R<'_>, b: &[u8]) -> Result<Origin, Error> {
    let mut res = r.sub(b)?;
    let mut o = Origin::default();
    while let Some((f, w)) = res.next()? {
        if let (1, Wire::Len(s)) = (f, w) {
            let (k, v) = read_kv(&res, s)?;
            let v = v.to_string();
            match k.as_str() {
                "service.name" => o.service_name = v,
                "service.version" => o.service_version = v,
                "service.instance.id" => o.instance_id = v,
                _ => {}
            }
        }
    }
    Ok(o)
}

/// Walks `request { 1: Resource* { 1: resource, 2: Scope* { 1: scope, 2: item* } } }` and calls `item` for each.
fn walk<'a>(
    bytes: &'a [u8],
    mut item: impl FnMut(&R<'a>, &'a [u8]) -> Result<(), Error>,
) -> Result<Origin, Error> {
    let mut top = R::new(bytes, 0)?;
    let mut origin = Origin::default();
    while let Some((f, w)) = top.next()? {
        let (1, Wire::Len(res_b)) = (f, w) else {
            continue;
        };
        let mut res = top.sub(res_b)?;
        while let Some((f, w)) = res.next()? {
            match (f, w) {
                (1, Wire::Len(s)) => origin = read_origin(&res, s)?,
                (2, Wire::Len(scope_b)) => {
                    let mut sc = res.sub(scope_b)?;
                    while let Some((f, w)) = sc.next()? {
                        if let (2, Wire::Len(s)) = (f, w) {
                            let child = sc.sub(s)?;
                            item(&child, s)?;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(origin)
}

/// A decoded log record.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedLog {
    pub time_unix_nano: u64,
    pub severity: Option<Severity>,
    pub event_name: String,
    pub body: String,
    pub attributes: Vec<Attribute>,
    pub trace: Option<TraceContext>,
}

fn id<const N: usize>(b: &[u8], what: &str) -> Result<[u8; N], Error> {
    b.try_into()
        .map_err(|_| invalid(&format!("{what} is not {N} bytes")))
}

/// Decodes an `ExportLogsServiceRequest`.
pub fn decode_logs(bytes: &[u8]) -> Result<(Origin, Vec<DecodedLog>), Error> {
    let mut out = Vec::new();
    let origin = walk(bytes, |r, b| {
        let mut m = r.sub(b)?;
        let mut l = DecodedLog {
            time_unix_nano: 0,
            severity: None,
            event_name: String::new(),
            body: String::new(),
            attributes: Vec::new(),
            trace: None,
        };
        let (mut trace_id, mut span_id, mut flags) = (None, None, 0u8);
        while let Some((f, w)) = m.next()? {
            match (f, w) {
                (1, Wire::I64(v)) => l.time_unix_nano = v,
                (2, Wire::Varint(v)) => l.severity = Severity::from_number(v as i32),
                (5, Wire::Len(s)) => {
                    l.body = read_any(&m, s)?.map(|v| v.to_string()).unwrap_or_default()
                }
                (6, Wire::Len(s)) => {
                    let (key, value) = read_kv(&m, s)?;
                    l.attributes.push(Attribute { key, value });
                }
                (8, Wire::I32(v)) => flags = v as u8,
                (9, Wire::Len(s)) if !s.is_empty() => trace_id = Some(TraceId(id(s, "trace_id")?)),
                (10, Wire::Len(s)) if !s.is_empty() => span_id = Some(SpanId(id(s, "span_id")?)),
                (12, Wire::Len(s)) => l.event_name = utf8(s)?,
                _ => {}
            }
        }
        if let (Some(trace_id), Some(span_id)) = (trace_id, span_id) {
            l.trace = Some(TraceContext {
                trace_id,
                span_id,
                flags,
                remote: false,
            });
        }
        out.push(l);
        Ok(())
    })?;
    Ok((origin, out))
}

/// A decoded span.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedSpan {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub parent_span_id: Option<SpanId>,
    pub parent_remote: Option<bool>,
    pub flags: u8,
    pub name: String,
    pub kind: i64,
    pub start_unix_nano: u64,
    pub end_unix_nano: u64,
    pub attributes: Vec<Attribute>,
    pub events: Vec<(u64, String, Vec<Attribute>)>,
    /// OTLP status code (0 unset, 1 ok, 2 error) and message.
    pub status: (i64, String),
}

/// Decodes an `ExportTraceServiceRequest`.
pub fn decode_spans(bytes: &[u8]) -> Result<(Origin, Vec<DecodedSpan>), Error> {
    let mut out = Vec::new();
    let origin = walk(bytes, |r, b| {
        let mut m = r.sub(b)?;
        let mut s = DecodedSpan {
            trace_id: TraceId([0; 16]),
            span_id: SpanId([0; 8]),
            parent_span_id: None,
            parent_remote: None,
            flags: 0,
            name: String::new(),
            kind: 0,
            start_unix_nano: 0,
            end_unix_nano: 0,
            attributes: Vec::new(),
            events: Vec::new(),
            status: (0, String::new()),
        };
        while let Some((f, w)) = m.next()? {
            match (f, w) {
                (1, Wire::Len(x)) => s.trace_id = TraceId(id(x, "trace_id")?),
                (2, Wire::Len(x)) => s.span_id = SpanId(id(x, "span_id")?),
                (4, Wire::Len(x)) if !x.is_empty() => {
                    s.parent_span_id = Some(SpanId(id(x, "parent_span_id")?))
                }
                (5, Wire::Len(x)) => s.name = utf8(x)?,
                (6, Wire::Varint(v)) => s.kind = v as i64,
                (7, Wire::I64(v)) => s.start_unix_nano = v,
                (8, Wire::I64(v)) => s.end_unix_nano = v,
                (9, Wire::Len(x)) => {
                    let (key, value) = read_kv(&m, x)?;
                    s.attributes.push(Attribute { key, value });
                }
                (11, Wire::Len(x)) => {
                    let mut e = m.sub(x)?;
                    let (mut t, mut name, mut attrs) = (0, String::new(), Vec::new());
                    while let Some((f, w)) = e.next()? {
                        match (f, w) {
                            (1, Wire::I64(v)) => t = v,
                            (2, Wire::Len(y)) => name = utf8(y)?,
                            (3, Wire::Len(y)) => {
                                let (key, value) = read_kv(&e, y)?;
                                attrs.push(Attribute { key, value });
                            }
                            _ => {}
                        }
                    }
                    s.events.push((t, name, attrs));
                }
                (15, Wire::Len(x)) => {
                    let mut st = m.sub(x)?;
                    while let Some((f, w)) = st.next()? {
                        match (f, w) {
                            (2, Wire::Len(y)) => s.status.1 = utf8(y)?,
                            (3, Wire::Varint(v)) => s.status.0 = v as i64,
                            _ => {}
                        }
                    }
                }
                (16, Wire::I32(v)) => {
                    s.flags = v as u8;
                    if v & HAS_IS_REMOTE != 0 {
                        s.parent_remote = Some(v & IS_REMOTE != 0);
                    }
                }
                _ => {}
            }
        }
        out.push(s);
        Ok(())
    })?;
    Ok((origin, out))
}

impl DecodedSpan {
    /// The span's status as the hub records it: an error's code comes from its `crossdb.error.code` attribute.
    pub fn status(&self) -> Status {
        match self.status.0 {
            1 => Status::Ok,
            2 => Status::Error {
                code: self
                    .attributes
                    .iter()
                    .find(|a| a.key == ERROR_CODE_KEY)
                    .and_then(|a| Code::from_name(&a.value.to_string()))
                    .unwrap_or(Code::InternalError),
                message: self.status.1.clone(),
            },
            _ => Status::Unset,
        }
    }
}

/// A decoded metric: one data point.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedMetric {
    pub name: String,
    pub description: String,
    pub unit: String,
    pub attributes: Vec<Attribute>,
    pub start_unix_nano: u64,
    pub time_unix_nano: u64,
    pub value: MetricValue,
}

/// The attributes of a data point, stored in field `field`.
fn point_attributes(r: &R<'_>, b: &[u8], field: u32) -> Result<Vec<Attribute>, Error> {
    let mut dp = r.sub(b)?;
    let mut out = Vec::new();
    while let Some((f, w)) = dp.next()? {
        if let (true, Wire::Len(x)) = (f == field, w) {
            let (key, value) = read_kv(&dp, x)?;
            out.push(Attribute { key, value });
        }
    }
    Ok(out)
}

fn packed_fixed64(b: &[u8]) -> Result<Vec<u64>, Error> {
    let (chunks, rest) = b.as_chunks::<8>();
    if !rest.is_empty() {
        return Err(invalid("packed fixed64 field is not a multiple of 8 bytes"));
    }
    Ok(chunks.iter().map(|c| u64::from_le_bytes(*c)).collect())
}

fn read_explicit(r: &R<'_>, b: &[u8]) -> Result<(u64, u64, ExplicitPoint), Error> {
    let mut dp = r.sub(b)?;
    let (mut start, mut time) = (0, 0);
    let mut h = ExplicitPoint {
        count: 0,
        sum: 0,
        bounds: Vec::new(),
        counts: Vec::new(),
        min: None,
        max: None,
    };
    while let Some((f, w)) = dp.next()? {
        match (f, w) {
            (2, Wire::I64(x)) => start = x,
            (3, Wire::I64(x)) => time = x,
            (4, Wire::I64(x)) => h.count = x,
            (5, Wire::I64(x)) => h.sum = f64::from_bits(x) as u64,
            (6, Wire::Len(x)) => h.counts.extend(packed_fixed64(x)?),
            (6, Wire::I64(x)) => h.counts.push(x),
            (7, Wire::Len(x)) => h.bounds.extend(
                packed_fixed64(x)?
                    .into_iter()
                    .map(|v| f64::from_bits(v) as u64),
            ),
            (7, Wire::I64(x)) => h.bounds.push(f64::from_bits(x) as u64),
            (11, Wire::I64(x)) => h.min = Some(f64::from_bits(x) as u64),
            (12, Wire::I64(x)) => h.max = Some(f64::from_bits(x) as u64),
            _ => {}
        }
    }
    Ok((start, time, h))
}

fn read_number(r: &R<'_>, b: &[u8]) -> Result<(u64, u64, i64), Error> {
    let mut dp = r.sub(b)?;
    let (mut start, mut time, mut v) = (0, 0, 0i64);
    while let Some((f, w)) = dp.next()? {
        match (f, w) {
            (2, Wire::I64(x)) => start = x,
            (3, Wire::I64(x)) => time = x,
            (6, Wire::I64(x)) => v = x as i64,
            (4, Wire::I64(x)) => v = f64::from_bits(x) as i64,
            _ => {}
        }
    }
    Ok((start, time, v))
}

fn unzigzag(v: u64) -> i32 {
    let v = v as u32;
    ((v >> 1) as i32) ^ -((v & 1) as i32)
}

fn read_exp_histogram(r: &R<'_>, b: &[u8]) -> Result<(u64, u64, HistogramPoint), Error> {
    let mut dp = r.sub(b)?;
    let (mut start, mut time) = (0, 0);
    let mut h = HistogramPoint {
        scale: 0,
        count: 0,
        sum: 0,
        zero_count: 0,
        offset: 0,
        positive: Vec::new(),
        min: None,
        max: None,
    };
    while let Some((f, w)) = dp.next()? {
        match (f, w) {
            (2, Wire::I64(x)) => start = x,
            (3, Wire::I64(x)) => time = x,
            (4, Wire::I64(x)) => h.count = x,
            (5, Wire::I64(x)) => h.sum = f64::from_bits(x) as u64,
            (6, Wire::Varint(x)) => {
                h.scale = u8::try_from(unzigzag(x))
                    .map_err(|_| invalid("histogram scale out of range"))?
            }
            (7, Wire::I64(x)) => h.zero_count = x,
            (8, Wire::Len(x)) => {
                let mut bk = dp.sub(x)?;
                while let Some((f, w)) = bk.next()? {
                    match (f, w) {
                        (1, Wire::Varint(v)) => h.offset = unzigzag(v),
                        (2, Wire::Len(p)) => {
                            let mut packed = bk.sub(p)?;
                            while packed.pos < p.len() {
                                h.positive.push(packed.varint()?);
                            }
                        }
                        (2, Wire::Varint(v)) => h.positive.push(v),
                        _ => {}
                    }
                }
            }
            (12, Wire::I64(x)) => h.min = Some(f64::from_bits(x) as u64),
            (13, Wire::I64(x)) => h.max = Some(f64::from_bits(x) as u64),
            _ => {}
        }
    }
    Ok((start, time, h))
}

/// Decodes an `ExportMetricsServiceRequest`: sums, gauges, exponential and explicit-bucket histograms; one
/// [`DecodedMetric`] per data point.
pub fn decode_metrics(bytes: &[u8]) -> Result<(Origin, Vec<DecodedMetric>), Error> {
    let mut out = Vec::new();
    let origin = walk(bytes, |r, b| {
        let mut m = r.sub(b)?;
        let mut d = DecodedMetric {
            name: String::new(),
            description: String::new(),
            unit: String::new(),
            attributes: Vec::new(),
            start_unix_nano: 0,
            time_unix_nano: 0,
            value: MetricValue::Counter(0),
        };
        while let Some((f, w)) = m.next()? {
            match (f, w) {
                (1, Wire::Len(x)) => d.name = utf8(x)?,
                (2, Wire::Len(x)) => d.description = utf8(x)?,
                (3, Wire::Len(x)) => d.unit = utf8(x)?,
                (5 | 7 | 9 | 10, Wire::Len(x)) => {
                    let mut body = m.sub(x)?;
                    while let Some((g, w)) = body.next()? {
                        if let (1, Wire::Len(dp)) = (g, w) {
                            let attr_field = match f {
                                5 | 7 => 7,
                                9 => 9,
                                _ => 1,
                            };
                            d.attributes = point_attributes(&body, dp, attr_field)?;
                            match f {
                                5 | 7 => {
                                    let (s, t, v) = read_number(&body, dp)?;
                                    (d.start_unix_nano, d.time_unix_nano) = (s, t);
                                    d.value = if f == 7 {
                                        MetricValue::Counter(v as u64)
                                    } else {
                                        MetricValue::Gauge(v)
                                    };
                                }
                                9 => {
                                    let (s, t, h) = read_explicit(&body, dp)?;
                                    (d.start_unix_nano, d.time_unix_nano) = (s, t);
                                    d.value = MetricValue::Explicit(h);
                                }
                                _ => {
                                    let (s, t, h) = read_exp_histogram(&body, dp)?;
                                    (d.start_unix_nano, d.time_unix_nano) = (s, t);
                                    d.value = MetricValue::Histogram(h);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        out.push(d);
        Ok(())
    })?;
    Ok((origin, out))
}

/// The kind of a decoded span, as a [`SpanKind`].
pub fn span_kind(v: i64) -> Option<SpanKind> {
    [
        SpanKind::Internal,
        SpanKind::Server,
        SpanKind::Client,
        SpanKind::Producer,
        SpanKind::Consumer,
    ]
    .into_iter()
    .find(|k| *k as i64 == v)
}

/// Decoded attributes as `(key, value)` pairs.
pub fn attribute_pairs(attrs: &[Attribute]) -> Vec<(String, Value)> {
    attrs
        .iter()
        .map(|a| (a.key.clone(), a.value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::MetricsRegistry;
    use crate::telemetry::SpanEvent;

    fn pairs(fields: &[Field]) -> Vec<(String, Value)> {
        fields
            .iter()
            .map(|f| (f.key.to_string(), f.value.clone()))
            .collect()
    }

    fn ctx() -> TraceContext {
        TraceContext::parse("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01").unwrap()
    }

    #[test]
    fn varints_and_zigzag_follow_the_protobuf_encoding_guide() {
        // The guide's examples: 150 is `96 01`; ZigZag maps -1 to 1, 1 to 2, -2 to 3.
        let mut w = W::default();
        w.varint(150);
        assert_eq!(w.0, [0x96, 0x01]);
        let mut w = W::default();
        w.sint32(1, -1);
        w.sint32(1, 1);
        w.sint32(1, -2);
        assert_eq!(w.0, [0x08, 1, 0x08, 2, 0x08, 3]);
        assert_eq!((unzigzag(1), unzigzag(2), unzigzag(3)), (-1, 1, -2));
        // Field 1 of type string "testing": `0a 07 74 65 73 74 69 6e 67`.
        let mut w = W::default();
        w.string(1, "testing");
        assert_eq!(w.0, b"\x0a\x07testing");
    }

    #[test]
    fn logs_round_trip() {
        let logs = vec![
            LogRecord {
                time_unix_nano: 1_700_000_000_000_000_000,
                severity: Severity::Warn,
                event_name: "storage.detected".into(),
                body: String::new(),
                fields: vec![
                    Field::new("dir", "/data"),
                    Field::new("remote", false),
                    Field::new("pages", 4096u64),
                    Field::new("ratio", 0.5f64),
                    Field::new("delta", -3i64),
                ],
                trace: Some(ctx()),
            },
            LogRecord {
                time_unix_nano: 5,
                severity: Severity::Info,
                event_name: String::new(),
                body: "free text".into(),
                fields: vec![],
                trace: None,
            },
        ];
        let origin = Origin::crossdb("node-1");
        let (o, back) = decode_logs(&encode_logs(&origin, &logs)).unwrap();
        assert_eq!(o, origin);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].time_unix_nano, logs[0].time_unix_nano);
        assert_eq!(back[0].severity, Some(Severity::Warn));
        assert_eq!(back[0].event_name, "storage.detected");
        let expected: Vec<(String, Value)> = pairs(&logs[0].fields)
            .into_iter()
            .map(|(k, v)| {
                (
                    k,
                    if let Value::U64(u) = v {
                        Value::I64(u as i64)
                    } else {
                        v
                    },
                )
            })
            .collect();
        assert_eq!(attribute_pairs(&back[0].attributes), expected);
        let t = back[0].trace.unwrap();
        assert_eq!(
            (t.trace_id, t.span_id, t.flags),
            (ctx().trace_id, ctx().span_id, 1)
        );
        assert_eq!(back[1].body, "free text");
        assert_eq!(back[1].trace, None);
    }

    #[test]
    fn spans_round_trip_with_status_events_and_remote_parent() {
        let span = SpanRecord {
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
        };
        let (_, back) = decode_spans(&encode_spans(
            &Origin::crossdb(""),
            std::slice::from_ref(&span),
        ))
        .unwrap();
        let b = &back[0];
        assert_eq!(
            (b.trace_id, b.span_id, b.parent_span_id),
            (span.trace_id, span.span_id, span.parent_span_id)
        );
        assert_eq!(b.parent_remote, Some(true));
        assert_eq!(b.flags, 1);
        assert_eq!(span_kind(b.kind), Some(SpanKind::Server));
        assert_eq!((b.start_unix_nano, b.end_unix_nano), (100, 250));
        assert_eq!(b.status(), span.status);
        assert_eq!(b.events[0].0, 200);
        assert_eq!(b.events[0].1, "page.read");
        assert_eq!(b.attributes[0].key, "rows");
    }

    #[test]
    fn a_root_span_says_nothing_about_a_remote_parent() {
        let mut span = SpanRecord {
            trace_id: ctx().trace_id,
            span_id: SpanId([9; 8]),
            parent_span_id: None,
            parent_remote: false,
            flags: 1,
            name: "q".into(),
            kind: SpanKind::Internal,
            start_unix_nano: 1,
            end_unix_nano: 2,
            fields: vec![],
            events: vec![],
            status: Status::Ok,
        };
        let (_, back) = decode_spans(&encode_spans(&Origin::default(), &[span.clone()])).unwrap();
        assert_eq!(back[0].parent_remote, None);
        assert_eq!(back[0].status(), Status::Ok);
        span.parent_span_id = Some(SpanId([3; 8]));
        let (_, back) = decode_spans(&encode_spans(&Origin::default(), &[span])).unwrap();
        assert_eq!(back[0].parent_remote, Some(false));
    }

    #[test]
    fn metrics_round_trip() {
        let r = MetricsRegistry::new(2, 10);
        r.counter("pages.read", "{page}", "Pages read.").add(1, 42);
        r.gauge("buffered", "{record}", "Records buffered.").set(-2);
        let h = r.histogram("read.ns", "ns", "Read time.", 3);
        for v in [0, 1, 5, 100, 100, 9000] {
            h.record(0, v);
        }
        r.add_source(|out| {
            out.push(crate::metrics::MetricPoint {
                descriptor: crate::metrics::Descriptor {
                    name: "runtime.core.poll_time",
                    unit: "ns",
                    description: "Poll time.",
                },
                attributes: vec![Field::new("core", 1i64)],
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
        let snap = r.snapshot(20);
        let (_, back) = decode_metrics(&encode_metrics(&Origin::crossdb("x"), &snap)).unwrap();
        assert_eq!(back.len(), 4);
        assert_eq!(
            attribute_pairs(&back[3].attributes),
            vec![("core".to_string(), Value::I64(1))]
        );
        for (d, p) in back.iter().zip(&snap.points) {
            assert_eq!(d.name, p.descriptor.name);
            assert_eq!(d.unit, p.descriptor.unit);
            assert_eq!(d.description, p.descriptor.description);
            assert_eq!((d.start_unix_nano, d.time_unix_nano), (10, 20));
            assert_eq!(d.value, p.value);
        }
    }

    #[test]
    fn malformed_input_is_an_encoding_error_never_a_panic() {
        let good = encode_logs(
            &Origin::crossdb("n"),
            &[LogRecord {
                time_unix_nano: 1,
                severity: Severity::Info,
                event_name: "e".into(),
                body: String::new(),
                fields: vec![Field::new("k", "v")],
                trace: Some(ctx()),
            }],
        );
        // Every truncation either decodes (a shorter valid message) or fails with EncodingInvalid.
        for n in 0..good.len() {
            if let Err(e) = decode_logs(&good[..n]) {
                assert_eq!(e.code(), Code::EncodingInvalid);
            }
        }
        for bad in [
            &[0x0a, 0x05][..],
            &[0x00],
            &[0x0b],
            &[0xff; 11],
            &[0x0a, 0xff, 0xff, 0xff, 0xff, 0x0f],
        ] {
            assert_eq!(
                decode_logs(bad).unwrap_err().code(),
                Code::EncodingInvalid,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn nesting_beyond_the_limit_is_refused() {
        assert!(R::new(&[], MAX_DEPTH).is_ok());
        assert_eq!(
            R::new(&[], MAX_DEPTH + 1).err().map(|e| e.code()),
            Some(Code::EncodingInvalid)
        );
    }
}
