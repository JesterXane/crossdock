//! Converts a run of the harness into a [`RunFile`] of the result format (crate `crossdb-bench-format`; wiki:
//! CrossDB-Bench-Result-Format). The format's records, parser and writer live in that crate, so crossdb-fuzz can fuzz
//! the parser without depending on the harness (DB 9 proof decision 25).

pub use crossdb_bench_format::*;

use crate::harness::clock::{ClockMeasure, ClockReport};
use crate::harness::machine::{Fingerprint, MachineState};
use crate::harness::runner::{Measured, Role, RunResult};

/// Everything about a run besides its results.
pub struct RunContext<'a> {
    pub labels: &'a RunLabels,
    pub fingerprint: &'a Fingerprint,
    pub before: &'a MachineState,
    pub after: &'a MachineState,
    pub cpu: usize,
    pub priority: Result<(), String>,
    pub noisy: Option<String>,
    pub round_us: u64,
    pub rounds: u64,
    pub suites: Vec<String>,
}

/// The `state` record of a machine state.
pub fn state_info(s: &MachineState) -> StateInfo {
    StateInfo {
        governor: s.governor.clone(),
        turbo: s.turbo.clone(),
        power_plan: s.power_plan.clone(),
        busy: s.busy,
        load1: s.load1,
        temperature_c: s.temperature_c,
    }
}

/// The `clock` record of a clock's measurement.
pub fn clock_info(m: &ClockMeasure) -> ClockInfo {
    ClockInfo {
        usable: m.unusable.is_none(),
        read_ns: Some(m.read_ns).filter(|v| v.is_finite()),
        resolution_ns: Some(m.resolution_ns).filter(|v| v.is_finite()),
        ticks_per_ns: m.ticks_per_ns,
        calibration_spread: m.calibration_spread,
        reason: m.unusable.clone(),
    }
}

/// The `bench` and `samples` records of a measured benchmark.
pub fn bench_record(m: &Measured) -> BenchRecord {
    let measured = m.refused.is_none() && !m.samples.is_empty();
    let ok = |v: f64| (measured && v.is_finite()).then_some(v);
    BenchRecord {
        name: m.full_name(),
        kind: m.kind.label().to_string(),
        role: match m.role {
            Role::Limit => "limit".to_string(),
            Role::Measure { .. } => "measure".to_string(),
        },
        bounded_by: match &m.role {
            Role::Measure { bounded_by } => bounded_by.clone(),
            Role::Limit => None,
        },
        elements: m.elements,
        bytes: m.bytes,
        median_ns: ok(m.median_ns),
        median_low: m.median_interval.and_then(|i| ok(i.low)),
        median_high: m.median_interval.and_then(|i| ok(i.high)),
        median_coverage: m.median_interval.and_then(|i| ok(i.coverage)),
        p99_ns: ok(m.p99_ns),
        p99_low: m.p99_interval.and_then(|i| ok(i.low)),
        p99_high: m.p99_interval.and_then(|i| ok(i.high)),
        p99_coverage: m.p99_interval.and_then(|i| ok(i.coverage)),
        p999_ns: m.p999_ns.and_then(ok),
        ops_per_round: m.ops_per_round,
        warmup_ms: m.warmup.as_millis() as u64,
        steady: m.steady,
        planted: m.planted,
        refused: m.refused.clone(),
        samples: if m.refused.is_some() {
            Vec::new()
        } else {
            m.samples.clone()
        },
    }
}

/// The run file of `run`.
pub fn run_file(run: &RunResult, ctx: &RunContext<'_>) -> RunFile {
    let ClockReport {
        instant,
        counter,
        chosen,
    } = &run.clock;
    let plant: Vec<String> = run
        .results
        .iter()
        .filter(|m| m.planted > 0.0)
        .map(|m| format!("{}={}", m.full_name(), num(m.planted * 100.0)))
        .collect();
    let f = ctx.fingerprint;
    RunFile {
        run: RunInfo {
            id: ctx.labels.id(),
            commit: ctx.labels.commit.clone(),
            date: ctx.labels.date.clone(),
            unix_s: ctx.labels.unix_s,
            seed: run.seed,
            rounds: ctx.rounds,
            round_us: ctx.round_us,
            clock: chosen.label().to_string(),
            overhead_ns: run.overhead_ns,
            cpu: ctx.cpu as u64,
            priority: match &ctx.priority {
                Ok(()) => "raised".to_string(),
                Err(e) => e.clone(),
            },
            noisy: ctx.noisy.clone(),
            plant: (!plant.is_empty()).then(|| plant.join(",")),
            suites: ctx.suites.join(","),
        },
        machine: MachineInfo {
            class: f.class(),
            cpu_model: f.cpu_model.clone(),
            cores: f.physical_cores as u64,
            threads: f.logical_cores as u64,
            memory_gib: f.memory_gib,
            disk: f.disk_model.clone(),
            os: f.os_family.to_string(),
            arch: f.arch.to_string(),
            os_build: f.os_build.clone(),
            rustc: f.rustc.clone(),
            microcode: f.microcode.clone(),
        },
        before: state_info(ctx.before),
        after: state_info(ctx.after),
        instant: clock_info(instant),
        counter: clock_info(counter),
        benches: run.results.iter().map(bench_record).collect(),
        verdicts: Vec::new(),
        gates: Vec::new(),
    }
}
