//! The console exporter (DB 11 design decision 11): one of two styles, chosen by configuration.
//!
//! - [`Style::KeyValue`]: one line per record, `event=<name> key=value ...`, byte-identical to the lines
//!   crossdb-sys's `Event::kv_line` wrote before DB 11 (values with whitespace, `"`, `=` or `\`, and empty values,
//!   are quoted with `"` and `\` escapes). Spans are `span=<name> ...` lines and metrics `metric=<name> ...` lines.
//! - [`Style::Pretty`]: for people at a terminal: the severity and name on one line, then each field indented on
//!   its own line.
//!
//! Timestamps are not printed in either style: the console is for reading order and content; the OTLP exporters
//! carry the times.

use std::fmt::Write as _;
use std::io::Write;
use std::sync::Mutex;

use crate::error::{Error, Field};
use crate::metrics::{MetricValue, MetricsSnapshot};
use crate::telemetry::{Batch, Exporter, LogRecord, SpanRecord, Status};

/// How the console prints records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    KeyValue,
    Pretty,
}

impl Style {
    /// `kv` or `pretty`, as written in configuration.
    pub fn parse(s: &str) -> Option<Style> {
        match s {
            "kv" => Some(Style::KeyValue),
            "pretty" => Some(Style::Pretty),
            _ => None,
        }
    }
}

/// Quotes a value for a key=value line: plain if it is non-empty and has no whitespace, `"`, `=` or `\`;
/// otherwise in `"` with `"` and `\` escaped.
pub fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '=' || c == '\\');
    if plain {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn kv_fields(line: &mut String, fields: &[Field]) {
    for f in fields {
        let _ = write!(line, " {}={}", f.key, quote(&f.value.to_string()));
    }
}

/// The key=value line of a log record.
pub fn log_line(record: &LogRecord) -> String {
    let mut line = if record.event_name.is_empty() {
        format!("log={}", quote(&record.body))
    } else {
        format!("event={}", record.event_name)
    };
    kv_fields(&mut line, &record.fields);
    line
}

fn status_text(status: &Status) -> String {
    match status {
        Status::Unset => "unset".to_string(),
        Status::Ok => "ok".to_string(),
        Status::Error { code, .. } => format!("error:{}", code.name()),
    }
}

/// The key=value line of a span.
pub fn span_line(span: &SpanRecord) -> String {
    let mut line = format!(
        "span={} trace_id={} span_id={} duration_ns={} status={}",
        quote(&span.name),
        span.trace_id,
        span.span_id,
        span.end_unix_nano.saturating_sub(span.start_unix_nano),
        status_text(&span.status)
    );
    kv_fields(&mut line, &span.fields);
    line
}

/// The key=value lines of a metrics snapshot, one per series: `metric=<name>`, the series' attributes, then its
/// value (`value=` for counters and gauges; `count= sum=` and `min= max=` for histograms).
pub fn metric_lines(snapshot: &MetricsSnapshot) -> Vec<String> {
    snapshot
        .points
        .iter()
        .map(|p| {
            let mut l = format!("metric={}", p.descriptor.name);
            kv_fields(&mut l, &p.attributes);
            let min_max = |l: &mut String, min: Option<u64>, max: Option<u64>| {
                if let (Some(min), Some(max)) = (min, max) {
                    let _ = write!(l, " min={min} max={max}");
                }
            };
            match &p.value {
                MetricValue::Counter(v) => {
                    let _ = write!(l, " value={v}");
                }
                MetricValue::Gauge(v) => {
                    let _ = write!(l, " value={v}");
                }
                MetricValue::Histogram(h) => {
                    let _ = write!(l, " count={} sum={}", h.count, h.sum);
                    min_max(&mut l, h.min, h.max);
                }
                MetricValue::Explicit(h) => {
                    let _ = write!(l, " count={} sum={}", h.count, h.sum);
                    min_max(&mut l, h.min, h.max);
                }
            }
            l
        })
        .collect()
}

fn pretty(batch: &Batch, out: &mut String) {
    let fields = |out: &mut String, fields: &[Field]| {
        for f in fields {
            let _ = writeln!(out, "    {}: {}", f.key, f.value);
        }
    };
    for l in &batch.logs {
        let what = if l.event_name.is_empty() {
            &l.body
        } else {
            &l.event_name
        };
        let _ = writeln!(out, "{:<5} {what}", l.severity.text());
        fields(out, &l.fields);
    }
    for s in &batch.spans {
        let _ = writeln!(
            out,
            "SPAN  {} ({} ns, {})",
            s.name,
            s.end_unix_nano.saturating_sub(s.start_unix_nano),
            status_text(&s.status)
        );
        fields(out, &s.fields);
    }
    if let Some(m) = &batch.metrics {
        for line in metric_lines(m) {
            let _ = writeln!(out, "METRIC {}", line.trim_start_matches("metric="));
        }
    }
}

/// Writes records to a writer (normally stderr) in one [`Style`]. Metrics are printed only if `metrics` is set.
pub struct ConsoleExporter<W: Write + Send> {
    writer: Mutex<W>,
    style: Style,
    metrics: bool,
    map: Box<dyn Fn(String) -> String + Send + Sync>,
}

impl<W: Write + Send> ConsoleExporter<W> {
    pub fn new(writer: W, style: Style) -> ConsoleExporter<W> {
        ConsoleExporter {
            writer: Mutex::new(writer),
            style,
            metrics: false,
            map: Box::new(|v| v),
        }
    }

    /// Also prints the metrics snapshot of each full flush.
    pub fn with_metrics(mut self) -> ConsoleExporter<W> {
        self.metrics = true;
        self
    }

    /// Passes every log field value through `map` before quoting (what `Event::kv_line_mapped` did, for example to
    /// shorten paths in a demo).
    pub fn with_value_map(
        mut self,
        map: impl Fn(String) -> String + Send + Sync + 'static,
    ) -> ConsoleExporter<W> {
        self.map = Box::new(map);
        self
    }

    pub fn into_inner(self) -> W {
        self.writer.into_inner().unwrap_or_else(|p| p.into_inner())
    }

    fn render(&self, batch: &Batch) -> String {
        let mut b = batch.clone();
        for l in &mut b.logs {
            for f in &mut l.fields {
                f.value = (self.map)(f.value.to_string()).into();
            }
        }
        if !self.metrics {
            b.metrics = None;
        }
        let mut out = String::new();
        match self.style {
            Style::KeyValue => {
                for l in &b.logs {
                    out.push_str(&log_line(l));
                    out.push('\n');
                }
                for s in &b.spans {
                    out.push_str(&span_line(s));
                    out.push('\n');
                }
                if let Some(m) = &b.metrics {
                    for line in metric_lines(m) {
                        out.push_str(&line);
                        out.push('\n');
                    }
                }
            }
            Style::Pretty => pretty(&b, &mut out),
        }
        out
    }
}

impl ConsoleExporter<std::io::Stderr> {
    pub fn stderr(style: Style) -> ConsoleExporter<std::io::Stderr> {
        ConsoleExporter::new(std::io::stderr(), style)
    }
}

impl<W: Write + Send> Exporter for ConsoleExporter<W> {
    fn name(&self) -> &str {
        "console"
    }

    fn export(&self, batch: &Batch) -> Result<(), Error> {
        let text = self.render(batch);
        if text.is_empty() {
            return Ok(());
        }
        let mut w = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        w.write_all(text.as_bytes())?;
        w.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes::Code;
    use crate::metrics::MetricsRegistry;
    use crate::telemetry::{Severity, SpanKind};
    use crate::trace::{SpanId, TraceId};

    fn event(name: &str, fields: Vec<Field>) -> LogRecord {
        LogRecord {
            time_unix_nano: 0,
            severity: Severity::Info,
            event_name: name.to_string(),
            body: String::new(),
            fields,
            trace: None,
        }
    }

    #[test]
    fn key_value_lines_quote_like_crossdb_sys() {
        let l = event(
            "storage.detected",
            vec![
                Field::new("dir", "C:\\data dir"),
                Field::new("fs", "ext4"),
                Field::new("empty", ""),
                Field::new("eq", "a=b"),
                Field::new("q", "say \"hi\""),
                Field::new("n", 4096u64),
                Field::new("remote", false),
            ],
        );
        assert_eq!(
            log_line(&l),
            "event=storage.detected dir=\"C:\\\\data dir\" fs=ext4 empty=\"\" eq=\"a=b\" q=\"say \\\"hi\\\"\" n=4096 remote=false"
        );
    }

    fn batch(logs: Vec<LogRecord>) -> Batch {
        Batch {
            logs,
            spans: vec![],
            metrics: None,
        }
    }

    #[test]
    fn the_exporter_writes_one_line_per_record_and_maps_values() {
        let c = ConsoleExporter::new(Vec::new(), Style::KeyValue)
            .with_value_map(|v| v.replace("/long/path", "~"));
        c.export(&batch(vec![
            event("a", vec![Field::new("dir", "/long/path/x")]),
            event("b", vec![]),
        ]))
        .unwrap();
        assert_eq!(
            String::from_utf8(c.into_inner()).unwrap(),
            "event=a dir=~/x\nevent=b\n"
        );
    }

    #[test]
    fn pretty_style_puts_each_field_on_its_own_line() {
        let c = ConsoleExporter::new(Vec::new(), Style::Pretty);
        let mut l = event(
            "selftest.failed",
            vec![Field::new("dir", "/d"), Field::new("action", "refuse")],
        );
        l.severity = Severity::Error;
        c.export(&batch(vec![l])).unwrap();
        assert_eq!(
            String::from_utf8(c.into_inner()).unwrap(),
            "ERROR selftest.failed\n    dir: /d\n    action: refuse\n"
        );
    }

    #[test]
    fn spans_and_metrics_have_their_own_lines() {
        let span = SpanRecord {
            trace_id: TraceId([1; 16]),
            span_id: SpanId([2; 8]),
            parent_span_id: None,
            parent_remote: false,
            flags: 1,
            name: "page.read".into(),
            kind: SpanKind::Internal,
            start_unix_nano: 100,
            end_unix_nano: 350,
            fields: vec![Field::new("page", 7u64)],
            events: vec![],
            status: Status::Error {
                code: Code::PageChecksumMismatch,
                message: "m".into(),
            },
        };
        assert_eq!(
            span_line(&span),
            "span=page.read trace_id=01010101010101010101010101010101 span_id=0202020202020202 duration_ns=250 \
             status=error:PageChecksumMismatch page=7"
        );
        let r = MetricsRegistry::new(1, 0);
        r.counter("pages.read", "{page}", "Pages read.").add(0, 5);
        let h = r.histogram("read.ns", "ns", "Read time.", 3);
        h.record(0, 10);
        h.record(0, 30);
        assert_eq!(
            metric_lines(&r.snapshot(1)),
            vec![
                "metric=pages.read value=5",
                "metric=read.ns count=2 sum=40 min=10 max=30"
            ]
        );
    }

    #[test]
    fn metrics_are_printed_only_when_asked() {
        let r = MetricsRegistry::new(1, 0);
        r.counter("c", "1", "C.").add(0, 1);
        let b = Batch {
            logs: vec![],
            spans: vec![],
            metrics: Some(r.snapshot(1)),
        };
        let quiet = ConsoleExporter::new(Vec::new(), Style::KeyValue);
        quiet.export(&b).unwrap();
        assert!(quiet.into_inner().is_empty());
        let loud = ConsoleExporter::new(Vec::new(), Style::KeyValue).with_metrics();
        loud.export(&b).unwrap();
        assert_eq!(
            String::from_utf8(loud.into_inner()).unwrap(),
            "metric=c value=1\n"
        );
    }

    #[test]
    fn styles_parse_from_configuration() {
        assert_eq!(Style::parse("kv"), Some(Style::KeyValue));
        assert_eq!(Style::parse("pretty"), Some(Style::Pretty));
        assert_eq!(Style::parse("json"), None);
    }
}
