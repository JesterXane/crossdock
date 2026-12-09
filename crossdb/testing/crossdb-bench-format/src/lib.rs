//! CrossDB testing: the benchmark harness's result files, `bench-result/1` (one run) and `bench-accepts/1` (a
//! class's accepted regressions), as specified on the wiki page CrossDB-Bench-Result-Format (DB 9, JAM-736; proof
//! decisions 13, 23 and 25). Layer: test; never ships. It depends on std only, so crossdb-bench (which writes the
//! files) and crossdb-fuzz's targets (which fuzz the parser) can both depend on it.
//!
//! [`RunFile::write`] and [`Accepts::write`] produce the text; [`RunFile::parse`] and [`Accepts::parse`] read it
//! and reject anything the specification does not allow with a [`ParseError`] naming the line, the field and the
//! reason. The parser never panics (its fuzz target checks that) and holds at most the input in memory.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt;

pub const RESULT_HEADER: &str = "crossdb-bench-result 1";
pub const ACCEPTS_HEADER: &str = "crossdb-bench-accepts 1";

/// Why a file was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based line number (0 when the problem is the file as a whole).
    pub line: usize,
    /// The record type and key, `record.key`, when the problem is in one field.
    pub field: Option<String>,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.field {
            Some(field) => write!(f, "line {} ({field}): {}", self.line, self.message),
            None => write!(f, "line {}: {}", self.line, self.message),
        }
    }
}

impl std::error::Error for ParseError {}

fn err(line: usize, field: Option<String>, message: impl Into<String>) -> ParseError {
    ParseError {
        line,
        field,
        message: message.into(),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Values.

fn is_bare(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| !(c == ' ' || c == '"' || c == '\\' || c.is_control()))
}

/// A text value, bare when it can be, quoted otherwise. Control characters become spaces (the format has none).
pub fn text(s: &str) -> String {
    let clean: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if is_bare(&clean) {
        return clean;
    }
    let mut out = String::with_capacity(clean.len() + 2);
    out.push('"');
    for c in clean.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// An optional text as the format writes it: `none` when absent; the text otherwise, quoted when it is the word
/// `none`, so that it is not read back as absent (wiki: "Syntax", optional).
fn opt_text(s: Option<&str>) -> String {
    match s {
        None => "none".to_string(),
        Some("none") => "\"none\"".to_string(),
        Some(v) => text(v),
    }
}

/// A number as the format writes it: Rust's `Display` for `f64` (wiki: "Syntax", number).
pub fn num(x: f64) -> String {
    debug_assert!(x.is_finite(), "the format has finite numbers only");
    if x.is_finite() {
        format!("{x}")
    } else {
        "0".to_string()
    }
}

/// An optional number as the format writes it: the number, or `none`.
pub fn opt_num(x: Option<f64>) -> String {
    match x {
        Some(v) if v.is_finite() => format!("{v}"),
        _ => "none".to_string(),
    }
}

/// One parsed line: its type, and its fields with the values unquoted and whether each was quoted.
struct Line {
    number: usize,
    kind: String,
    fields: Vec<(String, String, bool)>,
}

/// Splits a record line into its type and fields (wiki: "Syntax").
fn tokenize(number: usize, line: &str) -> Result<Line, ParseError> {
    let (kind, mut rest) = match line.split_once(' ') {
        Some((k, r)) => (k, r),
        None => (line, ""),
    };
    if kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(err(number, None, format!("bad record type {kind:?}")));
    }
    let mut fields = Vec::new();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else {
            return Err(err(number, None, format!("field without '=' in {rest:?}")));
        };
        let key = &rest[..eq];
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(err(number, None, format!("bad key {key:?}")));
        }
        let field = Some(format!("{kind}.{key}"));
        let after = &rest[eq + 1..];
        let (value, next, quoted) = if let Some(quoted) = after.strip_prefix('"') {
            let mut value = String::new();
            let mut chars = quoted.char_indices();
            let mut end = None;
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => {
                        end = Some(i + 1);
                        break;
                    }
                    '\\' => match chars.next() {
                        Some((_, e @ ('"' | '\\'))) => value.push(e),
                        _ => return Err(err(number, field, "bad escape (only \\\" and \\\\)")),
                    },
                    c if c.is_control() => {
                        return Err(err(number, field, "control character in a value"));
                    }
                    c => value.push(c),
                }
            }
            let Some(end) = end else {
                return Err(err(number, field, "unterminated quoted value"));
            };
            (value, &quoted[end..], true)
        } else {
            let end = after.find(' ').unwrap_or(after.len());
            let v = &after[..end];
            if !is_bare(v) {
                return Err(err(number, field, format!("bad bare value {v:?}")));
            }
            (v.to_string(), &after[end..], false)
        };
        fields.push((key.to_string(), value, quoted));
        rest = match next.strip_prefix(' ') {
            Some(r) if r.starts_with(' ') => {
                return Err(err(number, None, "fields must be separated by one space"));
            }
            Some(r) if !r.is_empty() => r,
            Some(_) => return Err(err(number, None, "trailing space")),
            None if next.is_empty() => "",
            None => return Err(err(number, None, "fields must be separated by one space")),
        };
    }
    Ok(Line {
        number,
        kind: kind.to_string(),
        fields,
    })
}

/// Typed access to a line's fields after checking it has exactly `keys`, in order.
struct Fields<'a> {
    line: &'a Line,
}

impl<'a> Fields<'a> {
    fn new(line: &'a Line, kind: &str, keys: &[&str]) -> Result<Fields<'a>, ParseError> {
        if line.kind != kind {
            return Err(err(
                line.number,
                None,
                format!("expected a {kind} record, found {}", line.kind),
            ));
        }
        let got: Vec<&str> = line.fields.iter().map(|(k, _, _)| k.as_str()).collect();
        if got != keys {
            return Err(err(
                line.number,
                None,
                format!(
                    "{kind} needs the keys {} in that order, found {}",
                    keys.join(" "),
                    got.join(" ")
                ),
            ));
        }
        Ok(Fields { line })
    }

    fn raw(&self, i: usize) -> (&str, Option<String>) {
        let (k, v, _) = &self.line.fields[i];
        (v.as_str(), Some(format!("{}.{k}", self.line.kind)))
    }

    /// Whether the field is the bare word `none`: an absent optional value. A quoted `"none"` is the text none.
    fn absent(&self, i: usize) -> bool {
        let (_, v, quoted) = &self.line.fields[i];
        !quoted && v == "none"
    }

    fn text(&self, i: usize) -> String {
        self.raw(i).0.to_string()
    }

    fn opt_text(&self, i: usize) -> Option<String> {
        (!self.absent(i)).then(|| self.text(i))
    }

    fn int(&self, i: usize) -> Result<u64, ParseError> {
        let (v, field) = self.raw(i);
        let canonical = !v.is_empty()
            && v.bytes().all(|b| b.is_ascii_digit())
            && (v == "0" || !v.starts_with('0'));
        match v.parse::<u64>() {
            Ok(n) if canonical => Ok(n),
            _ => Err(err(
                self.line.number,
                field,
                format!("{v:?} is not an integer"),
            )),
        }
    }

    fn number(&self, i: usize) -> Result<f64, ParseError> {
        let (v, field) = self.raw(i);
        parse_number(v).ok_or_else(|| {
            err(
                self.line.number,
                field,
                format!("{v:?} is not a finite number"),
            )
        })
    }

    fn opt_number(&self, i: usize) -> Result<Option<f64>, ParseError> {
        if self.absent(i) {
            Ok(None)
        } else {
            self.number(i).map(Some)
        }
    }

    fn bool(&self, i: usize) -> Result<bool, ParseError> {
        let (v, field) = self.raw(i);
        match v {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(err(
                self.line.number,
                field,
                format!("{v:?} is not true or false"),
            )),
        }
    }

    fn one_of(&self, i: usize, allowed: &[&str]) -> Result<String, ParseError> {
        let (v, field) = self.raw(i);
        if allowed.contains(&v) {
            Ok(v.to_string())
        } else {
            Err(err(
                self.line.number,
                field,
                format!("{v:?} is not one of {}", allowed.join(", ")),
            ))
        }
    }
}

fn parse_number(v: &str) -> Option<f64> {
    v.parse::<f64>().ok().filter(|x| x.is_finite())
}

/// Splits `text` into lines, checking the header, the line feeds and the absence of carriage returns.
fn lines<'a>(text: &'a str, header: &str) -> Result<Vec<(usize, &'a str)>, ParseError> {
    if let Some(at) = text.find('\r') {
        let line = text[..at].matches('\n').count() + 1;
        return Err(err(
            line,
            None,
            "carriage return (lines end with a line feed only)",
        ));
    }
    let Some(body) = text.strip_suffix('\n') else {
        return Err(err(0, None, "the file does not end with a line feed"));
    };
    let all: Vec<(usize, &str)> = body
        .split('\n')
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .collect();
    match all.first() {
        Some((_, first)) if *first == header => Ok(all[1..].to_vec()),
        Some((_, first)) => Err(err(
            1,
            None,
            format!("expected the header {header:?}, found {first:?}"),
        )),
        None => Err(err(1, None, "empty file")),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Run files.

#[derive(Debug, Clone, PartialEq)]
pub struct RunInfo {
    pub id: String,
    pub commit: Option<String>,
    pub date: Option<String>,
    pub unix_s: u64,
    pub seed: u64,
    pub rounds: u64,
    pub round_us: u64,
    pub clock: String,
    pub overhead_ns: f64,
    pub cpu: u64,
    pub priority: String,
    pub noisy: Option<String>,
    pub plant: Option<String>,
    pub suites: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MachineInfo {
    pub class: String,
    pub cpu_model: String,
    pub cores: u64,
    pub threads: u64,
    pub memory_gib: u64,
    pub disk: String,
    pub os: String,
    pub arch: String,
    pub os_build: String,
    pub rustc: String,
    pub microcode: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StateInfo {
    pub governor: String,
    pub turbo: String,
    pub power_plan: String,
    pub busy: Option<f64>,
    pub load1: Option<f64>,
    pub temperature_c: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClockInfo {
    pub usable: bool,
    pub read_ns: Option<f64>,
    pub resolution_ns: Option<f64>,
    pub ticks_per_ns: Option<f64>,
    pub calibration_spread: Option<f64>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BenchRecord {
    pub name: String,
    pub kind: String,
    pub role: String,
    pub bounded_by: Option<String>,
    pub elements: u64,
    pub bytes: u64,
    pub median_ns: Option<f64>,
    pub median_low: Option<f64>,
    pub median_high: Option<f64>,
    pub median_coverage: Option<f64>,
    pub p99_ns: Option<f64>,
    pub p99_low: Option<f64>,
    pub p99_high: Option<f64>,
    pub p99_coverage: Option<f64>,
    pub p999_ns: Option<f64>,
    pub ops_per_round: u64,
    pub warmup_ms: u64,
    pub steady: bool,
    pub planted: f64,
    pub refused: Option<String>,
    /// The `samples` record.
    pub samples: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerdictRecord {
    pub name: String,
    pub result: String,
    pub baseline_runs: u64,
    pub baseline_median_ns: Option<f64>,
    pub change: Option<f64>,
    pub p_value: Option<f64>,
    pub threshold: f64,
}

/// A gate's pass or fail (wiki: "`gate`").
#[derive(Debug, Clone, PartialEq)]
pub struct GateRecord {
    pub name: String,
    pub limit: String,
    pub ratio: f64,
    pub threshold: f64,
    pub p_value: Option<f64>,
    pub result: String,
}

/// One run, as stored (wiki: "Run file").
#[derive(Debug, Clone, PartialEq)]
pub struct RunFile {
    pub run: RunInfo,
    pub machine: MachineInfo,
    pub before: StateInfo,
    pub after: StateInfo,
    pub instant: ClockInfo,
    pub counter: ClockInfo,
    pub benches: Vec<BenchRecord>,
    pub verdicts: Vec<VerdictRecord>,
    pub gates: Vec<GateRecord>,
}

const RUN_KEYS: [&str; 14] = [
    "id",
    "commit",
    "date",
    "unix_s",
    "seed",
    "rounds",
    "round_us",
    "clock",
    "overhead_ns",
    "cpu",
    "priority",
    "noisy",
    "plant",
    "suites",
];
const MACHINE_KEYS: [&str; 11] = [
    "class",
    "cpu_model",
    "cores",
    "threads",
    "memory_gib",
    "disk",
    "os",
    "arch",
    "os_build",
    "rustc",
    "microcode",
];
const STATE_KEYS: [&str; 7] = [
    "when",
    "governor",
    "turbo",
    "power_plan",
    "busy",
    "load1",
    "temperature_c",
];
const CLOCK_KEYS: [&str; 7] = [
    "kind",
    "usable",
    "read_ns",
    "resolution_ns",
    "ticks_per_ns",
    "calibration_spread",
    "reason",
];
const BENCH_KEYS: [&str; 20] = [
    "name",
    "kind",
    "role",
    "bounded_by",
    "elements",
    "bytes",
    "median_ns",
    "median_low",
    "median_high",
    "median_coverage",
    "p99_ns",
    "p99_low",
    "p99_high",
    "p99_coverage",
    "p999_ns",
    "ops_per_round",
    "warmup_ms",
    "steady",
    "planted",
    "refused",
];
const SAMPLES_KEYS: [&str; 2] = ["name", "values"];
const VERDICT_KEYS: [&str; 7] = [
    "name",
    "result",
    "baseline_runs",
    "baseline_median_ns",
    "change",
    "p_value",
    "threshold",
];
const GATE_KEYS: [&str; 6] = ["name", "limit", "ratio", "threshold", "p_value", "result"];
pub const GATE_RESULTS: [&str; 2] = ["pass", "fail"];
pub const VERDICTS: [&str; 6] = [
    "pass",
    "watch",
    "regression",
    "faster",
    "no-baseline",
    "noisy",
];

fn record(kind: &str, keys: &[&str], values: &[String]) -> String {
    debug_assert_eq!(keys.len(), values.len());
    let mut s = kind.to_string();
    for (k, v) in keys.iter().zip(values) {
        s.push(' ');
        s.push_str(k);
        s.push('=');
        s.push_str(v);
    }
    s.push('\n');
    s
}

impl StateInfo {
    fn write(&self, when: &str) -> String {
        record(
            "state",
            &STATE_KEYS,
            &[
                text(when),
                text(&self.governor),
                text(&self.turbo),
                text(&self.power_plan),
                opt_num(self.busy),
                opt_num(self.load1),
                opt_num(self.temperature_c),
            ],
        )
    }

    fn parse(line: &Line, when: &str) -> Result<StateInfo, ParseError> {
        let f = Fields::new(line, "state", &STATE_KEYS)?;
        f.one_of(0, &[when])?;
        Ok(StateInfo {
            governor: f.text(1),
            turbo: f.text(2),
            power_plan: f.text(3),
            busy: f.opt_number(4)?,
            load1: f.opt_number(5)?,
            temperature_c: f.opt_number(6)?,
        })
    }
}

impl ClockInfo {
    fn write(&self, kind: &str) -> String {
        record(
            "clock",
            &CLOCK_KEYS,
            &[
                text(kind),
                self.usable.to_string(),
                opt_num(self.read_ns),
                opt_num(self.resolution_ns),
                opt_num(self.ticks_per_ns),
                opt_num(self.calibration_spread),
                opt_text(self.reason.as_deref()),
            ],
        )
    }

    fn parse(line: &Line, kind: &str) -> Result<ClockInfo, ParseError> {
        let f = Fields::new(line, "clock", &CLOCK_KEYS)?;
        f.one_of(0, &[kind])?;
        Ok(ClockInfo {
            usable: f.bool(1)?,
            read_ns: f.opt_number(2)?,
            resolution_ns: f.opt_number(3)?,
            ticks_per_ns: f.opt_number(4)?,
            calibration_spread: f.opt_number(5)?,
            reason: f.opt_text(6),
        })
    }
}

impl BenchRecord {
    fn write(&self) -> String {
        let mut s = record(
            "bench",
            &BENCH_KEYS,
            &[
                text(&self.name),
                text(&self.kind),
                text(&self.role),
                opt_text(self.bounded_by.as_deref()),
                self.elements.to_string(),
                self.bytes.to_string(),
                opt_num(self.median_ns),
                opt_num(self.median_low),
                opt_num(self.median_high),
                opt_num(self.median_coverage),
                opt_num(self.p99_ns),
                opt_num(self.p99_low),
                opt_num(self.p99_high),
                opt_num(self.p99_coverage),
                opt_num(self.p999_ns),
                self.ops_per_round.to_string(),
                self.warmup_ms.to_string(),
                self.steady.to_string(),
                num(self.planted),
                opt_text(self.refused.as_deref()),
            ],
        );
        let values = if self.samples.is_empty() {
            "none".to_string()
        } else {
            self.samples
                .iter()
                .map(|&v| num(v))
                .collect::<Vec<_>>()
                .join(",")
        };
        s.push_str(&record(
            "samples",
            &SAMPLES_KEYS,
            &[text(&self.name), values],
        ));
        s
    }

    fn parse(bench: &Line, samples: &Line) -> Result<BenchRecord, ParseError> {
        let f = Fields::new(bench, "bench", &BENCH_KEYS)?;
        let mut b = BenchRecord {
            name: f.text(0),
            kind: f.one_of(1, &["throughput", "latency"])?,
            role: f.one_of(2, &["measure", "limit"])?,
            bounded_by: f.opt_text(3),
            elements: f.int(4)?,
            bytes: f.int(5)?,
            median_ns: f.opt_number(6)?,
            median_low: f.opt_number(7)?,
            median_high: f.opt_number(8)?,
            median_coverage: f.opt_number(9)?,
            p99_ns: f.opt_number(10)?,
            p99_low: f.opt_number(11)?,
            p99_high: f.opt_number(12)?,
            p99_coverage: f.opt_number(13)?,
            p999_ns: f.opt_number(14)?,
            ops_per_round: f.int(15)?,
            warmup_ms: f.int(16)?,
            steady: f.bool(17)?,
            planted: f.number(18)?,
            refused: f.opt_text(19),
            samples: Vec::new(),
        };
        let stats = [
            b.median_ns,
            b.median_low,
            b.median_high,
            b.median_coverage,
            b.p99_ns,
            b.p99_low,
            b.p99_high,
            b.p99_coverage,
            b.p999_ns,
        ];
        if b.refused.is_some() && stats.iter().any(Option::is_some) {
            return Err(err(
                bench.number,
                Some("bench.refused".into()),
                "a refused benchmark has no statistics",
            ));
        }
        let s = Fields::new(samples, "samples", &SAMPLES_KEYS)?;
        if s.text(0) != b.name {
            return Err(err(
                samples.number,
                Some("samples.name".into()),
                format!(
                    "{:?} does not follow its bench record {:?}",
                    s.text(0),
                    b.name
                ),
            ));
        }
        if let Some(values) = s.opt_text(1) {
            for (i, v) in values.split(',').enumerate() {
                b.samples.push(parse_number(v).ok_or_else(|| {
                    err(
                        samples.number,
                        Some("samples.values".into()),
                        format!("value {i}, {v:?}, is not a finite number"),
                    )
                })?);
            }
        }
        if b.refused.is_some() != b.samples.is_empty() {
            return Err(err(
                samples.number,
                Some("samples.values".into()),
                "a measured benchmark has samples and a refused one has none",
            ));
        }
        Ok(b)
    }
}

impl VerdictRecord {
    fn write(&self) -> String {
        record(
            "verdict",
            &VERDICT_KEYS,
            &[
                text(&self.name),
                text(&self.result),
                self.baseline_runs.to_string(),
                opt_num(self.baseline_median_ns),
                opt_num(self.change),
                opt_num(self.p_value),
                num(self.threshold),
            ],
        )
    }

    fn parse(line: &Line) -> Result<VerdictRecord, ParseError> {
        let f = Fields::new(line, "verdict", &VERDICT_KEYS)?;
        Ok(VerdictRecord {
            name: f.text(0),
            result: f.one_of(1, &VERDICTS)?,
            baseline_runs: f.int(2)?,
            baseline_median_ns: f.opt_number(3)?,
            change: f.opt_number(4)?,
            p_value: f.opt_number(5)?,
            threshold: f.number(6)?,
        })
    }
}

impl GateRecord {
    fn write(&self) -> String {
        record(
            "gate",
            &GATE_KEYS,
            &[
                text(&self.name),
                text(&self.limit),
                num(self.ratio),
                num(self.threshold),
                opt_num(self.p_value),
                text(&self.result),
            ],
        )
    }

    fn parse(line: &Line) -> Result<GateRecord, ParseError> {
        let f = Fields::new(line, "gate", &GATE_KEYS)?;
        Ok(GateRecord {
            name: f.text(0),
            limit: f.text(1),
            ratio: f.number(2)?,
            threshold: f.number(3)?,
            p_value: f.opt_number(4)?,
            result: f.one_of(5, &GATE_RESULTS)?,
        })
    }
}

/// What a caller knows about a run that the harness doesn't: the commit and date (passed in by the nightly).
#[derive(Debug, Clone, Default)]
pub struct RunLabels {
    pub commit: Option<String>,
    pub date: Option<String>,
    pub unix_s: u64,
}

impl RunLabels {
    /// The run's ID (wiki: `run.id`).
    pub fn id(&self) -> String {
        match (&self.date, &self.commit) {
            (Some(d), Some(c)) => {
                let short: String = c.chars().take(12).collect();
                let date: String = d
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '-' {
                            c
                        } else {
                            '-'
                        }
                    })
                    .collect();
                format!("{date}-{short}")
            }
            _ => format!("local-{}", self.unix_s),
        }
    }
}

impl RunFile {
    pub fn bench(&self, name: &str) -> Option<&BenchRecord> {
        self.benches.iter().find(|b| b.name == name)
    }

    /// The file's text (wiki: "Run file").
    pub fn write(&self) -> String {
        let r = &self.run;
        let m = &self.machine;
        let mut s = String::new();
        s.push_str(RESULT_HEADER);
        s.push('\n');
        s.push_str(&record(
            "run",
            &RUN_KEYS,
            &[
                text(&r.id),
                opt_text(r.commit.as_deref()),
                opt_text(r.date.as_deref()),
                r.unix_s.to_string(),
                r.seed.to_string(),
                r.rounds.to_string(),
                r.round_us.to_string(),
                text(&r.clock),
                num(r.overhead_ns),
                r.cpu.to_string(),
                text(&r.priority),
                opt_text(r.noisy.as_deref()),
                opt_text(r.plant.as_deref()),
                text(&r.suites),
            ],
        ));
        s.push_str(&record(
            "machine",
            &MACHINE_KEYS,
            &[
                text(&m.class),
                text(&m.cpu_model),
                m.cores.to_string(),
                m.threads.to_string(),
                m.memory_gib.to_string(),
                text(&m.disk),
                text(&m.os),
                text(&m.arch),
                text(&m.os_build),
                text(&m.rustc),
                text(&m.microcode),
            ],
        ));
        s.push_str(&self.before.write("before"));
        s.push_str(&self.after.write("after"));
        s.push_str(&self.instant.write("instant"));
        s.push_str(&self.counter.write("counter"));
        for b in &self.benches {
            s.push_str(&b.write());
        }
        for v in &self.verdicts {
            s.push_str(&v.write());
        }
        for g in &self.gates {
            s.push_str(&g.write());
        }
        s.push_str(&record(
            "end",
            &["benches"],
            &[self.benches.len().to_string()],
        ));
        s
    }

    /// Reads a run file (wiki: "Run file"), rejecting anything the specification does not allow.
    pub fn parse(text: &str) -> Result<RunFile, ParseError> {
        let raw = lines(text, RESULT_HEADER)?;
        let mut parsed = Vec::with_capacity(raw.len());
        for (n, l) in raw {
            parsed.push(tokenize(n, l)?);
        }
        let mut it = parsed.iter().peekable();
        let mut next = |what: &str| {
            it.next()
                .ok_or_else(|| err(0, None, format!("the file ends before its {what} record")))
        };

        let l = next("run")?;
        let f = Fields::new(l, "run", &RUN_KEYS)?;
        let run = RunInfo {
            id: f.text(0),
            commit: f.opt_text(1),
            date: f.opt_text(2),
            unix_s: f.int(3)?,
            seed: f.int(4)?,
            rounds: f.int(5)?,
            round_us: f.int(6)?,
            clock: f.one_of(7, &["instant", "counter"])?,
            overhead_ns: f.number(8)?,
            cpu: f.int(9)?,
            priority: f.text(10),
            noisy: f.opt_text(11),
            plant: f.opt_text(12),
            suites: f.text(13),
        };
        let l = next("machine")?;
        let f = Fields::new(l, "machine", &MACHINE_KEYS)?;
        let machine = MachineInfo {
            class: f.text(0),
            cpu_model: f.text(1),
            cores: f.int(2)?,
            threads: f.int(3)?,
            memory_gib: f.int(4)?,
            disk: f.text(5),
            os: f.text(6),
            arch: f.text(7),
            os_build: f.text(8),
            rustc: f.text(9),
            microcode: f.text(10),
        };
        let before = StateInfo::parse(next("state")?, "before")?;
        let after = StateInfo::parse(next("state")?, "after")?;
        let instant = ClockInfo::parse(next("clock")?, "instant")?;
        let counter = ClockInfo::parse(next("clock")?, "counter")?;

        let mut benches: Vec<BenchRecord> = Vec::new();
        // The names so far, so the duplicate and reference checks are linear in the file.
        let mut names: HashSet<String> = HashSet::new();
        let mut verdicts = Vec::new();
        let mut gates: Vec<GateRecord> = Vec::new();
        let end = loop {
            let l = next("end")?;
            match l.kind.as_str() {
                "bench" if verdicts.is_empty() && gates.is_empty() => {
                    let s = next("samples")?;
                    let b = BenchRecord::parse(l, s)?;
                    if !names.insert(b.name.clone()) {
                        return Err(err(
                            l.number,
                            Some("bench.name".into()),
                            format!("{:?} appears twice", b.name),
                        ));
                    }
                    benches.push(b);
                }
                "verdict" if gates.is_empty() => {
                    let v = VerdictRecord::parse(l)?;
                    if !names.contains(&v.name) {
                        return Err(err(
                            l.number,
                            Some("verdict.name".into()),
                            format!("{:?} is not a benchmark of this run", v.name),
                        ));
                    }
                    verdicts.push(v);
                }
                "gate" => {
                    let g = GateRecord::parse(l)?;
                    for (field, bench) in [("gate.name", &g.name), ("gate.limit", &g.limit)] {
                        if !names.contains(bench) {
                            return Err(err(
                                l.number,
                                Some(field.into()),
                                format!("{bench:?} is not a benchmark of this run"),
                            ));
                        }
                    }
                    gates.push(g);
                }
                "end" => break l,
                other => {
                    return Err(err(l.number, None, format!("unexpected {other} record")));
                }
            }
        };
        let f = Fields::new(end, "end", &["benches"])?;
        if f.int(0)? != benches.len() as u64 {
            return Err(err(
                end.number,
                Some("end.benches".into()),
                format!("says {}, the file has {}", f.text(0), benches.len()),
            ));
        }
        if let Some(extra) = it.next() {
            return Err(err(extra.number, None, "a record after the end record"));
        }
        Ok(RunFile {
            run,
            machine,
            before,
            after,
            instant,
            counter,
            benches,
            verdicts,
            gates,
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Accepts ledgers.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accept {
    pub run: String,
    pub name: String,
    pub ticket: String,
    /// `accepted` or `not-a-regression`.
    pub decision: String,
}

/// A class's accepted regressions (wiki: "Accepts ledger").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Accepts {
    pub entries: Vec<Accept>,
}

const ACCEPT_KEYS: [&str; 4] = ["run", "name", "ticket", "decision"];

impl Accepts {
    pub fn write(&self) -> String {
        let mut s = format!("{ACCEPTS_HEADER}\n");
        for a in &self.entries {
            s.push_str(&record(
                "accept",
                &ACCEPT_KEYS,
                &[
                    text(&a.run),
                    text(&a.name),
                    text(&a.ticket),
                    text(&a.decision),
                ],
            ));
        }
        s
    }

    pub fn parse(text: &str) -> Result<Accepts, ParseError> {
        let mut entries = Vec::new();
        for (n, l) in lines(text, ACCEPTS_HEADER)? {
            let line = tokenize(n, l)?;
            let f = Fields::new(&line, "accept", &ACCEPT_KEYS)?;
            entries.push(Accept {
                run: f.text(0),
                name: f.text(1),
                ticket: f.text(2),
                decision: f.one_of(3, &["accepted", "not-a-regression"])?,
            });
        }
        Ok(Accepts { entries })
    }

    /// The decision recorded for `name` in run `run`, if any.
    pub fn decision(&self, run: &str, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .find(|a| a.run == run && a.name == name)
            .map(|a| a.decision.as_str())
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Examples (golden files and tests).

/// A small, fully populated run file: two benchmarks (one refused), one verdict, one gate. It is the golden file
/// `golden/bench-result/v1/full.txt` and the parser tests' starting point.
pub fn example_run() -> RunFile {
    RunFile {
        run: RunInfo {
            id: "2026-12-09T03-17-00Z-0123456789ab".into(),
            commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
            date: Some("2026-12-09T03:17:00Z".into()),
            unix_s: 1_796_786_220,
            seed: 14_352_393,
            rounds: 3,
            round_us: 1000,
            clock: "counter".into(),
            overhead_ns: 35.16,
            cpu: 2,
            priority: "raised".into(),
            noisy: None,
            plant: Some("demo/b c=10".into()),
            suites: "demo".into(),
        },
        machine: MachineInfo {
            class: "linux-x86_64-4c8t-16g-0a1b2c3d".into(),
            cpu_model: "Example CPU @ 3.00GHz".into(),
            cores: 4,
            threads: 8,
            memory_gib: 16,
            disk: "virtual".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            os_build: "6.8.0-1017-azure".into(),
            rustc: "rustc 1.100.1 (0000000 2026-11-01)".into(),
            microcode: "0xffffffff".into(),
        },
        before: StateInfo {
            governor: "performance".into(),
            turbo: "intel_pstate no_turbo=0".into(),
            power_plan: "n/a".into(),
            busy: Some(0.015),
            load1: Some(0.21),
            temperature_c: None,
        },
        after: StateInfo {
            governor: "performance".into(),
            turbo: "intel_pstate no_turbo=0".into(),
            power_plan: "n/a".into(),
            busy: Some(0.02),
            load1: Some(0.9),
            temperature_c: Some(51.5),
        },
        instant: ClockInfo {
            usable: true,
            read_ns: Some(20.5),
            resolution_ns: Some(1.0),
            ticks_per_ns: None,
            calibration_spread: None,
            reason: None,
        },
        counter: ClockInfo {
            usable: false,
            read_ns: None,
            resolution_ns: None,
            ticks_per_ns: None,
            calibration_spread: None,
            reason: Some(
                "the time-stamp counter is not invariant (CPUID 8000_0007h EDX bit 8 is clear)"
                    .into(),
            ),
        },
        benches: vec![
            BenchRecord {
                name: "demo/a".into(),
                kind: "throughput".into(),
                role: "limit".into(),
                bounded_by: None,
                elements: 1,
                bytes: 4096,
                median_ns: Some(46.25),
                median_low: Some(46.0),
                median_high: Some(46.5),
                median_coverage: Some(0.75),
                p99_ns: Some(46.5),
                p99_low: None,
                p99_high: None,
                p99_coverage: None,
                p999_ns: None,
                ops_per_round: 21_000,
                warmup_ms: 203,
                steady: true,
                planted: 0.0,
                refused: None,
                samples: vec![46.0, 46.25, 46.5],
            },
            BenchRecord {
                name: "demo/b c".into(),
                kind: "latency".into(),
                role: "measure".into(),
                bounded_by: Some("a".into()),
                elements: 1,
                bytes: 0,
                median_ns: None,
                median_low: None,
                median_high: None,
                median_coverage: None,
                p99_ns: None,
                p99_low: None,
                p99_high: None,
                p99_coverage: None,
                p999_ns: None,
                ops_per_round: 64,
                warmup_ms: 20,
                steady: false,
                planted: 0.1,
                refused: Some("operation takes 3.0 ns, below the \"latency floor\"".into()),
                samples: vec![],
            },
        ],
        verdicts: vec![VerdictRecord {
            name: "demo/a".into(),
            result: "pass".into(),
            baseline_runs: 7,
            baseline_median_ns: Some(46.1),
            change: Some(0.0032537960954446845),
            p_value: Some(0.2731),
            threshold: 0.05,
        }],
        gates: vec![GateRecord {
            name: "demo/a".into(),
            limit: "demo/b c".into(),
            ratio: 0.75,
            threshold: 0.8,
            p_value: Some(0.000020567667626491157),
            result: "fail".into(),
        }],
    }
}

/// [`example_run`] with no benchmarks, verdicts or gates: the golden file `golden/bench-result/v1/minimal.txt`.
pub fn example_minimal_run() -> RunFile {
    let mut r = example_run();
    r.benches.clear();
    r.verdicts.clear();
    r.gates.clear();
    r.run.commit = None;
    r.run.date = None;
    r.run.id = "local-1796786220".into();
    r.run.plant = None;
    r.run.noisy = Some("machine 45% busy before the run".into());
    r
}

/// A ledger with both decisions: the golden file `golden/bench-accepts/v1/entries.txt`.
pub fn example_accepts() -> Accepts {
    Accepts {
        entries: vec![
            Accept {
                run: "2026-12-09T03-17-00Z-0123456789ab".into(),
                name: "demo/a".into(),
                ticket: "JAM-950".into(),
                decision: "accepted".into(),
            },
            Accept {
                run: "2026-12-10T03-17-00Z-89abcdef0123".into(),
                name: "demo/b c".into(),
                ticket: "JAM-951".into(),
                decision: "not-a-regression".into(),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_file_round_trips_byte_for_byte() {
        let r = example_run();
        let text = r.write();
        let back = RunFile::parse(&text).unwrap();
        assert_eq!(back, r);
        assert_eq!(back.write(), text);
        assert!(text.ends_with("end benches=2\n"), "{text}");
        assert!(text.contains(r#"refused="operation takes 3.0 ns, below the \"latency floor\"""#));
    }

    #[test]
    fn an_accepts_ledger_round_trips() {
        let a = Accepts {
            entries: vec![Accept {
                run: "r1".into(),
                name: "s/b c".into(),
                ticket: "JAM-950".into(),
                decision: "accepted".into(),
            }],
        };
        let text = a.write();
        assert_eq!(Accepts::parse(&text).unwrap(), a);
        assert_eq!(a.decision("r1", "s/b c"), Some("accepted"));
        assert_eq!(a.decision("r2", "s/b c"), None);
        assert_eq!(Accepts::parse(ACCEPTS_HEADER).unwrap_err().line, 0);
    }

    #[test]
    fn optional_text_holding_the_word_none_round_trips_and_only_bare_none_is_absent() {
        let mut r = example_run();
        r.run.commit = Some("none".into());
        r.run.noisy = Some("none".into());
        r.benches[1].refused = Some("none".into());
        let text = r.write();
        assert!(text.contains(r#"commit="none""#), "{text}");
        let back = RunFile::parse(&text).unwrap();
        assert_eq!(back, r);
        assert_eq!(back.write(), text);
        // A quoted none is the text; the bare word is absent.
        assert_eq!(back.run.commit.as_deref(), Some("none"));
        let bare = RunFile::parse(&text.replacen(r#"commit="none""#, "commit=none", 1)).unwrap();
        assert_eq!(bare.run.commit, None);
    }

    #[test]
    fn a_refused_benchmark_has_no_optional_number() {
        let good = example_run().write();
        let line = good.lines().find(|l| l.contains("refused=\"")).unwrap();
        for key in [
            "median_low",
            "median_coverage",
            "p99_ns",
            "p99_high",
            "p999_ns",
        ] {
            let bad_line = line.replacen(&format!("{key}=none"), &format!("{key}=1"), 1);
            assert_ne!(bad_line, line, "{key}");
            let e = RunFile::parse(&good.replacen(line, &bad_line, 1)).expect_err(key);
            assert_eq!(e.field.as_deref(), Some("bench.refused"), "{e}");
        }
    }

    /// `text` with the first `from` replaced by `to`, which must be present.
    fn edit(text: &str, from: &str, to: &str) -> String {
        assert!(text.contains(from), "{from:?} not in the text");
        text.replacen(from, to, 1)
    }

    #[test]
    fn bad_files_are_rejected_with_line_field_and_reason() {
        let good = example_run().write();
        let cases: Vec<(String, usize, Option<&str>, &str)> = vec![
            (
                edit(&good, "crossdb-bench-result 1", "crossdb-bench-result 2"),
                1,
                None,
                "header",
            ),
            (
                edit(&good, "\nmachine ", "\r\nmachine "),
                2,
                None,
                "carriage return",
            ),
            (
                good.trim_end_matches('\n').to_string(),
                0,
                None,
                "line feed",
            ),
            (
                edit(&good, "seed=14352393", "seed=014352393"),
                2,
                Some("run.seed"),
                "not an integer",
            ),
            (
                edit(&good, "overhead_ns=35.16", "overhead_ns=inf"),
                2,
                Some("run.overhead_ns"),
                "finite",
            ),
            (
                edit(&good, "clock=counter", "clock=sundial"),
                2,
                Some("run.clock"),
                "not one of",
            ),
            (
                edit(&good, " cores=4", " cores=-4"),
                3,
                Some("machine.cores"),
                "not an integer",
            ),
            (
                edit(&good, "state when=before", "state when=after"),
                4,
                Some("state.when"),
                "not one of",
            ),
            (
                edit(&good, "usable=true", "usable=yes"),
                6,
                Some("clock.usable"),
                "true or false",
            ),
            (
                edit(&good, "values=46,46.25,46.5", "values=46,x,46.5"),
                9,
                Some("samples.values"),
                "value 1",
            ),
            (
                edit(&good, "samples name=demo/a", "samples name=demo/z"),
                9,
                Some("samples.name"),
                "does not follow",
            ),
            (
                edit(&good, "result=pass", "result=fine"),
                12,
                Some("verdict.result"),
                "not one of",
            ),
            (
                edit(&good, r#"limit="demo/b c""#, "limit=demo/z"),
                13,
                Some("gate.limit"),
                "not a benchmark of this run",
            ),
            (
                edit(&good, "result=fail", "result=maybe"),
                13,
                Some("gate.result"),
                "not one of",
            ),
            (
                edit(
                    &good,
                    "\nend ",
                    "\nverdict name=demo/a result=pass baseline_runs=0 baseline_median_ns=none change=none p_value=none threshold=0.05\nend ",
                ),
                14,
                None,
                "unexpected verdict record",
            ),
            (
                edit(&good, "end benches=2", "end benches=3"),
                14,
                Some("end.benches"),
                "says 3",
            ),
            (
                edit(&good, " elements=1 bytes=4096", " bytes=4096 elements=1"),
                8,
                None,
                "in that order",
            ),
            (
                edit(&good, r#"\"latency floor\""#, r#"\qlatency floor\""#),
                10,
                Some("bench.refused"),
                "bad escape",
            ),
            (
                edit(
                    &good,
                    "governor=performance turbo",
                    "governor=performance  turbo",
                ),
                4,
                None,
                "one space",
            ),
            (format!("{good}extra x=1\n"), 15, None, "after the end"),
        ];
        for (text, line, field, msg) in cases {
            let e = RunFile::parse(&text).expect_err(msg);
            assert_eq!(e.line, line, "{e} (wanted line {line}, {msg})");
            assert_eq!(e.field.as_deref(), field, "{e}");
            assert!(e.to_string().contains(msg), "{e} lacks {msg:?}");
        }
        let truncated: String = good.lines().take(9).map(|l| format!("{l}\n")).collect();
        assert!(
            RunFile::parse(&truncated)
                .unwrap_err()
                .message
                .contains("ends before")
        );
    }

    #[test]
    fn the_parser_never_panics_on_damaged_input() {
        // Every single-byte change and every truncation of a valid file is either parsed or rejected; the fuzz
        // target (crossdb-fuzz, `bench-result`) goes further.
        let good = example_run().write().into_bytes();
        for i in 0..good.len() {
            let _ = RunFile::parse(&String::from_utf8_lossy(&good[..i]));
            for b in [b' ', b'"', b'\\', b'=', b'\n', b'0', b'x', 0x00, 0xff] {
                let mut d = good.clone();
                d[i] = b;
                let _ = RunFile::parse(&String::from_utf8_lossy(&d));
            }
        }
    }
}
