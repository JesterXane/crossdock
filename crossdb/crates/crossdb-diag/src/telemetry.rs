//! The telemetry hub (DB 11 design decisions 7, 8 and 16): log records and spans go into a bounded buffer and are
//! handed to exporters in batches; metrics are read from the [`MetricsRegistry`] at each flush.
//!
//! - **Bounded, never blocking.** When the buffer is full a record is dropped and counted
//!   (`telemetry.dropped` with the signal as a field in [`Telemetry::health`]); the engine never waits for an
//!   exporter.
//! - **Exporter health.** Each exporter's exported batches, failed batches and last error are kept; a failing
//!   exporter never stops the others.
//! - **Synchronous mode.** With [`Config::flush_each_record`], every record is flushed as it is emitted, so console
//!   lines keep their order with the program's own output (what crossdb-sys's `WriterSink` does today).
//! - **Trace context is explicit.** Every call that records takes the [`TraceContext`] it belongs to, if any.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::codes::Code;
use crate::error::{Error, Field, Value};
use crate::metrics::{MetricsRegistry, MetricsSnapshot};
use crate::trace::{IdSource, RandomIds, SpanId, TraceContext, TraceId};

/// A log severity, with its OTLP `SeverityNumber` (opentelemetry-proto `logs.proto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Trace = 1,
    Debug = 5,
    Info = 9,
    Warn = 13,
    Error = 17,
    Fatal = 21,
}

impl Severity {
    /// The OTLP `SeverityNumber`.
    pub fn number(self) -> i32 {
        self as i32
    }

    /// The upper-case short name, used as OTLP `severity_text`.
    pub fn text(self) -> &'static str {
        match self {
            Severity::Trace => "TRACE",
            Severity::Debug => "DEBUG",
            Severity::Info => "INFO",
            Severity::Warn => "WARN",
            Severity::Error => "ERROR",
            Severity::Fatal => "FATAL",
        }
    }

    pub fn from_number(n: i32) -> Option<Severity> {
        [
            Severity::Trace,
            Severity::Debug,
            Severity::Info,
            Severity::Warn,
            Severity::Error,
            Severity::Fatal,
        ]
        .into_iter()
        .find(|s| s.number() == n)
    }
}

/// One log record: an engine event (named, with fields) or free text.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRecord {
    pub time_unix_nano: u64,
    pub severity: Severity,
    /// The stable dotted event name, for example `storage.detected` (OTLP `event_name`). Empty for free text.
    pub event_name: String,
    /// Free text (OTLP `body`); empty for an engine event, whose content is its fields.
    pub body: String,
    pub fields: Vec<Field>,
    pub trace: Option<TraceContext>,
}

/// What a span represents (OTLP `Span.SpanKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    Internal = 1,
    Server = 2,
    Client = 3,
    Producer = 4,
    Consumer = 5,
}

/// A span's outcome (OTLP `Status.StatusCode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Unset,
    Ok,
    /// Failed, with the error code and message.
    Error {
        code: Code,
        message: String,
    },
}

/// An event inside a span.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanEvent {
    pub time_unix_nano: u64,
    pub name: String,
    pub fields: Vec<Field>,
}

/// A finished span.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanRecord {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub parent_span_id: Option<SpanId>,
    /// The parent was in another process (it came from a `traceparent` header).
    pub parent_remote: bool,
    pub flags: u8,
    pub name: String,
    pub kind: SpanKind,
    pub start_unix_nano: u64,
    pub end_unix_nano: u64,
    pub fields: Vec<Field>,
    pub events: Vec<SpanEvent>,
    pub status: Status,
}

/// What one flush hands to every exporter.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    pub logs: Vec<LogRecord>,
    pub spans: Vec<SpanRecord>,
    /// `None` when the flush did not include metrics.
    pub metrics: Option<MetricsSnapshot>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.logs.is_empty() && self.spans.is_empty() && self.metrics.is_none()
    }
}

/// Where telemetry goes: the console, an OTLP file, an OTLP endpoint (OBS), or a test recorder.
pub trait Exporter: Send + Sync {
    /// A short name for health reports, for example `console` or `otlp-file`.
    fn name(&self) -> &str;

    /// Exports one batch. An error is counted in the exporter's health; it never reaches the engine.
    fn export(&self, batch: &Batch) -> Result<(), Error>;
}

/// The time source. The deterministic simulator passes its own.
pub trait Clock: Send + Sync {
    fn now_unix_nano(&self) -> u64;
}

/// The system clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix_nano(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }
}

/// The hub's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The most log records held between flushes; more are dropped and counted.
    pub max_logs: usize,
    /// The most finished spans held between flushes.
    pub max_spans: usize,
    /// Flush after every record (console order), instead of only when [`Telemetry::flush`] is called.
    pub flush_each_record: bool,
    /// Records below this severity are not kept.
    pub min_severity: Severity,
    /// Metric shards (normally one per runtime core).
    pub shards: usize,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            max_logs: 4096,
            max_spans: 4096,
            flush_each_record: false,
            min_severity: Severity::Info,
            shards: 1,
        }
    }
}

/// One exporter's health.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExporterHealth {
    pub name: String,
    pub exported_batches: u64,
    pub failed_batches: u64,
    /// The last failure, as `<Code> (<SQLSTATE>): <message>`.
    pub last_error: Option<String>,
}

/// The hub's own health.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Health {
    pub dropped_logs: u64,
    pub dropped_spans: u64,
    pub exporters: Vec<ExporterHealth>,
}

struct Buffers {
    logs: VecDeque<LogRecord>,
    spans: VecDeque<SpanRecord>,
}

struct Slot {
    exporter: Arc<dyn Exporter>,
    health: Mutex<ExporterHealth>,
}

/// The telemetry hub. Cheap to share: crates hold an `Arc<Telemetry>`.
pub struct Telemetry {
    config: Config,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdSource + Send + Sync>,
    metrics: MetricsRegistry,
    buffers: Mutex<Buffers>,
    exporters: Mutex<Vec<Arc<Slot>>>,
    /// Serializes flushes, so batches reach each exporter in order.
    flushing: Mutex<()>,
    dropped_logs: AtomicU64,
    dropped_spans: AtomicU64,
}

impl Telemetry {
    /// A hub with the system clock and random ids.
    pub fn new(config: Config) -> Telemetry {
        Telemetry::with_sources(config, Arc::new(SystemClock), Arc::new(RandomIds::new()))
    }

    /// A hub with the given clock and id source (the deterministic simulator's, or a test's).
    pub fn with_sources(
        config: Config,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdSource + Send + Sync>,
    ) -> Telemetry {
        let start = clock.now_unix_nano();
        Telemetry {
            metrics: MetricsRegistry::new(config.shards, start),
            config,
            clock,
            ids,
            buffers: Mutex::new(Buffers {
                logs: VecDeque::new(),
                spans: VecDeque::new(),
            }),
            exporters: Mutex::new(Vec::new()),
            flushing: Mutex::new(()),
            dropped_logs: AtomicU64::new(0),
            dropped_spans: AtomicU64::new(0),
        }
    }

    /// A hub that keeps nothing and exports nothing.
    pub fn disabled() -> Telemetry {
        Telemetry::new(Config {
            max_logs: 0,
            max_spans: 0,
            ..Config::default()
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn metrics(&self) -> &MetricsRegistry {
        &self.metrics
    }

    pub fn now(&self) -> u64 {
        self.clock.now_unix_nano()
    }

    pub fn ids(&self) -> &dyn IdSource {
        &*self.ids
    }

    /// Adds an exporter.
    pub fn add_exporter(&self, exporter: Arc<dyn Exporter>) {
        let name = exporter.name().to_string();
        self.exporters
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Arc::new(Slot {
                exporter,
                health: Mutex::new(ExporterHealth {
                    name,
                    ..ExporterHealth::default()
                }),
            }));
    }

    /// Records an engine event: a named log record with fields.
    pub fn event(
        &self,
        severity: Severity,
        name: &str,
        fields: Vec<Field>,
        trace: Option<&TraceContext>,
    ) {
        self.log(LogRecord {
            time_unix_nano: self.now(),
            severity,
            event_name: name.to_string(),
            body: String::new(),
            fields,
            trace: trace.copied(),
        });
    }

    /// Records an error as an `error` event: its code, SQLSTATE, message and fields.
    pub fn error(&self, e: &Error, trace: Option<&TraceContext>) {
        let mut fields = vec![
            Field::new("code", e.code().name()),
            Field::new("sqlstate", e.sqlstate()),
            Field::new("message", e.message()),
        ];
        fields.extend(e.fields().iter().cloned());
        self.event(Severity::Error, "error", fields, trace.or(e.trace()));
    }

    /// Records a log record.
    pub fn log(&self, record: LogRecord) {
        if record.severity < self.config.min_severity {
            return;
        }
        {
            let mut b = self.buffers.lock().unwrap_or_else(|p| p.into_inner());
            if b.logs.len() >= self.config.max_logs {
                self.dropped_logs.fetch_add(1, Ordering::Relaxed);
                return;
            }
            b.logs.push_back(record);
        }
        if self.config.flush_each_record {
            self.flush_records();
        }
    }

    fn finish_span(&self, span: SpanRecord) {
        {
            let mut b = self.buffers.lock().unwrap_or_else(|p| p.into_inner());
            if b.spans.len() >= self.config.max_spans {
                self.dropped_spans.fetch_add(1, Ordering::Relaxed);
                return;
            }
            b.spans.push_back(span);
        }
        if self.config.flush_each_record {
            self.flush_records();
        }
    }

    /// Starts a span. With a parent, it joins the parent's trace; without, it starts a new trace. Sampling follows
    /// the parent's sampled flag; a new trace is sampled.
    pub fn span(&self, name: &str, kind: SpanKind, parent: Option<&TraceContext>) -> Span<'_> {
        let (context, parent_span_id, parent_remote) = match parent {
            Some(p) => (p.child(self.ids()), Some(p.span_id), p.remote),
            None => (TraceContext::root(self.ids(), true), None, false),
        };
        Span {
            hub: self,
            context,
            record: Some(SpanRecord {
                trace_id: context.trace_id,
                span_id: context.span_id,
                parent_span_id,
                parent_remote,
                flags: context.flags,
                name: name.to_string(),
                kind,
                start_unix_nano: self.now(),
                end_unix_nano: 0,
                fields: Vec::new(),
                events: Vec::new(),
                status: Status::Unset,
            }),
        }
    }

    fn take(&self, with_metrics: bool) -> Batch {
        let (logs, spans) = {
            let mut b = self.buffers.lock().unwrap_or_else(|p| p.into_inner());
            (b.logs.drain(..).collect(), b.spans.drain(..).collect())
        };
        Batch {
            logs,
            spans,
            metrics: with_metrics.then(|| self.metrics.snapshot(self.now())),
        }
    }

    fn deliver(&self, batch: &Batch) {
        if batch.is_empty() {
            return;
        }
        let slots: Vec<Arc<Slot>> = self
            .exporters
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        for slot in slots {
            let result = slot.exporter.export(batch);
            let mut h = slot.health.lock().unwrap_or_else(|p| p.into_inner());
            match result {
                Ok(()) => h.exported_batches += 1,
                Err(e) => {
                    h.failed_batches += 1;
                    h.last_error = Some(e.to_string());
                }
            }
        }
    }

    fn flush_records(&self) {
        let _order = self.flushing.lock().unwrap_or_else(|p| p.into_inner());
        let batch = self.take(false);
        self.deliver(&batch);
    }

    /// Hands every buffered record and a metrics snapshot to every exporter.
    pub fn flush(&self) {
        let _order = self.flushing.lock().unwrap_or_else(|p| p.into_inner());
        let batch = self.take(true);
        self.deliver(&batch);
    }

    /// Dropped-record counts and every exporter's health.
    pub fn health(&self) -> Health {
        Health {
            dropped_logs: self.dropped_logs.load(Ordering::Relaxed),
            dropped_spans: self.dropped_spans.load(Ordering::Relaxed),
            exporters: self
                .exporters
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .map(|s| s.health.lock().unwrap_or_else(|p| p.into_inner()).clone())
                .collect(),
        }
    }
}

/// A span in progress. It is recorded when [`Span::end`] is called or when it is dropped.
pub struct Span<'a> {
    hub: &'a Telemetry,
    context: TraceContext,
    record: Option<SpanRecord>,
}

impl Span<'_> {
    /// This span's context: pass it to calls made inside the span, and to child spans.
    pub fn context(&self) -> &TraceContext {
        &self.context
    }

    pub fn field(&mut self, key: &'static str, value: impl Into<Value>) {
        if let Some(r) = &mut self.record {
            r.fields.push(Field::new(key, value));
        }
    }

    /// Adds a timed event inside the span.
    pub fn event(&mut self, name: &str, fields: Vec<Field>) {
        let time_unix_nano = self.hub.now();
        if let Some(r) = &mut self.record {
            r.events.push(SpanEvent {
                time_unix_nano,
                name: name.to_string(),
                fields,
            });
        }
    }

    /// Marks the span failed with `e`.
    pub fn fail(&mut self, e: &Error) {
        if let Some(r) = &mut self.record {
            r.status = Status::Error {
                code: e.code(),
                message: e.message().to_string(),
            };
        }
    }

    /// Marks the span successful.
    pub fn ok(&mut self) {
        if let Some(r) = &mut self.record {
            r.status = Status::Ok;
        }
    }

    /// Ends the span now.
    pub fn end(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        if let Some(mut r) = self.record.take() {
            r.end_unix_nano = self.hub.now();
            if self.context.sampled() {
                self.hub.finish_span(r);
            }
        }
    }
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Keeps every batch, for tests.
#[derive(Default)]
pub struct RecordingExporter {
    batches: Mutex<Vec<Batch>>,
}

impl RecordingExporter {
    pub fn new() -> RecordingExporter {
        RecordingExporter::default()
    }

    pub fn batches(&self) -> Vec<Batch> {
        self.batches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn logs(&self) -> Vec<LogRecord> {
        self.batches().into_iter().flat_map(|b| b.logs).collect()
    }

    pub fn spans(&self) -> Vec<SpanRecord> {
        self.batches().into_iter().flat_map(|b| b.spans).collect()
    }
}

impl Exporter for RecordingExporter {
    fn name(&self) -> &str {
        "recording"
    }

    fn export(&self, batch: &Batch) -> Result<(), Error> {
        self.batches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(batch.clone());
        Ok(())
    }
}

type KeepFn = Box<dyn Fn(&LogRecord) -> bool + Send + Sync>;
type ReplaceFn = Box<dyn Fn(&str, &Value) -> Option<Value> + Send + Sync>;

/// Wraps an exporter: drops log records `keep` rejects and passes every field value through `replace` (for
/// example, to mask a secret or shorten a path) before the inner exporter sees it.
pub struct Filtered<E> {
    inner: E,
    keep: KeepFn,
    replace: ReplaceFn,
}

impl<E: Exporter> Filtered<E> {
    pub fn new(inner: E) -> Filtered<E> {
        Filtered {
            inner,
            keep: Box::new(|_| true),
            replace: Box::new(|_, _| None),
        }
    }

    /// Keeps only the log records for which `keep` is true.
    pub fn keep(
        mut self,
        keep: impl Fn(&LogRecord) -> bool + Send + Sync + 'static,
    ) -> Filtered<E> {
        self.keep = Box::new(keep);
        self
    }

    /// Replaces a field's value when `replace(key, value)` returns `Some`.
    pub fn replace(
        mut self,
        replace: impl Fn(&str, &Value) -> Option<Value> + Send + Sync + 'static,
    ) -> Filtered<E> {
        self.replace = Box::new(replace);
        self
    }

    fn fix(&self, fields: &mut [Field]) {
        for f in fields {
            if let Some(v) = (self.replace)(f.key, &f.value) {
                f.value = v;
            }
        }
    }
}

impl<E: Exporter> Exporter for Filtered<E> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn export(&self, batch: &Batch) -> Result<(), Error> {
        let mut b = batch.clone();
        b.logs.retain(|l| (self.keep)(l));
        for l in &mut b.logs {
            self.fix(&mut l.fields);
        }
        for s in &mut b.spans {
            self.fix(&mut s.fields);
            for e in &mut s.events {
                self.fix(&mut e.fields);
            }
        }
        if b.is_empty() {
            return Ok(());
        }
        self.inner.export(&b)
    }
}

impl<E: Exporter + ?Sized> Exporter for Arc<E> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn export(&self, batch: &Batch) -> Result<(), Error> {
        (**self).export(batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trace::CountingIds;

    struct FixedClock(AtomicU64);
    impl Clock for FixedClock {
        fn now_unix_nano(&self) -> u64 {
            self.0.fetch_add(10, Ordering::Relaxed)
        }
    }

    fn hub(config: Config) -> (Telemetry, Arc<RecordingExporter>) {
        let t = Telemetry::with_sources(
            config,
            Arc::new(FixedClock(AtomicU64::new(1000))),
            Arc::new(CountingIds::new(1)),
        );
        let rec = Arc::new(RecordingExporter::new());
        t.add_exporter(rec.clone());
        (t, rec)
    }

    #[test]
    fn events_are_buffered_until_a_flush_with_metrics() {
        let (t, rec) = hub(Config::default());
        t.event(
            Severity::Info,
            "storage.detected",
            vec![Field::new("fs", "ext4")],
            None,
        );
        t.metrics()
            .counter("pages.read", "{page}", "Pages read.")
            .add(0, 3);
        assert!(rec.batches().is_empty());
        t.flush();
        let b = &rec.batches()[0];
        assert_eq!(b.logs[0].event_name, "storage.detected");
        assert_eq!(b.logs[0].fields, vec![Field::new("fs", "ext4")]);
        assert_eq!(b.metrics.as_ref().unwrap().points.len(), 1);
    }

    #[test]
    fn synchronous_mode_flushes_each_record_without_metrics() {
        let (t, rec) = hub(Config {
            flush_each_record: true,
            ..Config::default()
        });
        t.event(Severity::Warn, "a", vec![], None);
        t.event(Severity::Warn, "b", vec![], None);
        let batches = rec.batches();
        assert_eq!(batches.len(), 2);
        assert!(batches.iter().all(|b| b.metrics.is_none()));
    }

    #[test]
    fn a_full_buffer_drops_and_counts() {
        let (t, rec) = hub(Config {
            max_logs: 2,
            ..Config::default()
        });
        for _ in 0..5 {
            t.event(Severity::Info, "x", vec![], None);
        }
        assert_eq!(t.health().dropped_logs, 3);
        t.flush();
        assert_eq!(rec.logs().len(), 2);
    }

    #[test]
    fn records_below_the_minimum_severity_are_not_kept() {
        let (t, rec) = hub(Config::default());
        t.event(Severity::Debug, "noise", vec![], None);
        t.flush();
        assert!(rec.logs().is_empty());
        assert_eq!(t.health().dropped_logs, 0);
    }

    #[test]
    fn spans_nest_through_explicit_context_and_record_their_status() {
        let (t, rec) = hub(Config::default());
        let incoming =
            TraceContext::parse("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01").unwrap();
        let mut outer = t.span("query", SpanKind::Server, Some(&incoming));
        let outer_ctx = *outer.context();
        {
            let mut inner = t.span("page.read", SpanKind::Internal, Some(&outer_ctx));
            inner.field("page", 7u64);
            inner.fail(&Error::new(Code::PageChecksumMismatch, "bad page"));
        }
        outer.event("rows", vec![Field::new("n", 3u64)]);
        outer.ok();
        outer.end();
        t.flush();
        let spans = rec.spans();
        assert_eq!(spans.len(), 2);
        let (inner, outer) = (&spans[0], &spans[1]);
        assert_eq!(outer.trace_id, incoming.trace_id);
        assert_eq!(outer.parent_span_id, Some(incoming.span_id));
        assert!(outer.parent_remote);
        assert_eq!(inner.parent_span_id, Some(outer.span_id));
        assert!(!inner.parent_remote);
        assert_eq!(inner.fields, vec![Field::new("page", 7u64)]);
        assert!(matches!(
            inner.status,
            Status::Error {
                code: Code::PageChecksumMismatch,
                ..
            }
        ));
        assert_eq!(outer.status, Status::Ok);
        assert!(outer.end_unix_nano > outer.start_unix_nano);
    }

    #[test]
    fn unsampled_spans_are_not_kept() {
        let (t, rec) = hub(Config::default());
        let incoming =
            TraceContext::parse("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-00").unwrap();
        t.span("q", SpanKind::Server, Some(&incoming)).end();
        t.flush();
        assert!(rec.spans().is_empty());
    }

    #[test]
    fn errors_become_error_events_with_code_and_trace() {
        let (t, rec) = hub(Config::default());
        let ctx = TraceContext::root(&CountingIds::new(5), true);
        let e = Error::new(Code::DiskFull, "no space")
            .with_field("dir", "/data")
            .with_trace(ctx);
        t.error(&e, None);
        t.flush();
        let l = &rec.logs()[0];
        assert_eq!(l.event_name, "error");
        assert_eq!(l.severity, Severity::Error);
        assert_eq!(l.fields[0], Field::new("code", "DiskFull"));
        assert_eq!(l.fields[1], Field::new("sqlstate", "53100"));
        assert_eq!(l.fields[3], Field::new("dir", "/data"));
        assert_eq!(l.trace, Some(ctx));
    }

    struct Failing;
    impl Exporter for Failing {
        fn name(&self) -> &str {
            "failing"
        }
        fn export(&self, _: &Batch) -> Result<(), Error> {
            Err(Error::new(Code::TelemetryExportFailed, "collector down"))
        }
    }

    #[test]
    fn a_failing_exporter_is_counted_and_does_not_stop_the_others() {
        let (t, rec) = hub(Config::default());
        t.add_exporter(Arc::new(Failing));
        t.event(Severity::Info, "x", vec![], None);
        t.flush();
        t.flush();
        let h = t.health();
        assert_eq!(h.exporters[0].exported_batches, 2);
        assert_eq!(h.exporters[1].failed_batches, 2);
        assert_eq!(
            h.exporters[1].last_error.as_deref(),
            Some("TelemetryExportFailed (58030): collector down")
        );
        assert_eq!(rec.logs().len(), 1);
    }

    #[test]
    fn a_filtered_exporter_drops_and_replaces() {
        let t = Telemetry::with_sources(
            Config::default(),
            Arc::new(SystemClock),
            Arc::new(CountingIds::new(1)),
        );
        let rec = Arc::new(RecordingExporter::new());
        t.add_exporter(Arc::new(
            Filtered::new(rec.clone())
                .keep(|l| l.event_name != "noise")
                .replace(|k, _| (k == "secret").then(|| Value::from("***"))),
        ));
        t.event(Severity::Info, "noise", vec![], None);
        t.event(
            Severity::Info,
            "login",
            vec![Field::new("secret", "hunter2")],
            None,
        );
        t.flush();
        let logs = rec.logs();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].fields, vec![Field::new("secret", "***")]);
    }
}
