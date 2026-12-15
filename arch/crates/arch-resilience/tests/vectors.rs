//! Rule 14: the shared vectors in `golden/resilience-vectors/v1/` (wiki ARCH-Resilience-Policy-Format, "Shared
//! vectors, format 1"). Every `*.vectors` file is replayed through [`arch_resilience::Pipeline`], and every expected
//! line must be emitted, in order. The C# twin replays the same files (`tests/Crossdock.Resilience.Tests`).
//!
//! Drafting: `ARCH_VECTORS_DRAFT=<dir> cargo test -p arch-resilience --test vectors` reads each `<dir>/<name>.steps`
//! (a vector file without expected lines) and writes `<name>.vectors` with the lines the pipeline emits, unless that
//! file exists. A human reviews every line before committing; committed files are frozen by `crossdb-policy formats`.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use arch_resilience::pipeline::{Emit, Pipeline, Pushback};
use arch_resilience::policy::{Breaker, Budget, Bulkhead, Jitter, Policy, Retry, Window};
use arch_wire::{RetryPushback, Status};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/resilience-vectors/v1")
}

/// The frozen catalog the vectors name, as runtime policies.
fn policies() -> BTreeMap<String, Policy> {
    let bytes = fs::read(dir().join("policies.cxr")).expect("policies.cxr");
    let catalog = arch_policy::parse(&bytes).expect("the vectors' catalog parses");
    catalog
        .policies
        .iter()
        .map(|p| {
            let name: &'static str = Box::leak(p.name.clone().into_boxed_str());
            let policy = Policy {
                name,
                attempt_timeout_ms: p.attempt_timeout_ms,
                bulkhead: p.bulkhead.map(|b| Bulkhead {
                    max_concurrent: b.max_concurrent,
                    max_wait_ms: b.max_wait_ms,
                }),
                breaker: p.breaker.map(|b| Breaker {
                    window: match b.window {
                        arch_policy::Window::Count(n) => Window::Count(n),
                        arch_policy::Window::TimeSeconds(n) => Window::TimeSeconds(n),
                    },
                    minimum_calls: b.minimum_calls,
                    failure_rate: b.failure_rate,
                    slow_call_rate: b.slow_call_rate,
                    slow_call_duration_ms: b.slow_call_duration_ms,
                    open_wait_ms: b.open_wait_ms,
                    half_open_calls: b.half_open_calls,
                }),
                retry: p.retry.map(|r| Retry {
                    max_attempts: r.max_attempts,
                    initial_backoff_ms: r.initial_backoff_ms,
                    max_backoff_ms: r.max_backoff_ms,
                    multiplier_hundredths: r.multiplier_hundredths,
                    jitter: Jitter::Full,
                }),
                budget: p.budget.map(|b| Budget {
                    percent: b.percent,
                    min_per_second: b.min_per_second,
                    window_seconds: b.window_seconds,
                }),
            };
            (p.name.clone(), policy)
        })
        .collect()
}

fn status_named(name: &str) -> Option<Status> {
    (0..=16).map(Status).find(|s| s.name() == Some(name))
}

fn status_name(s: Status) -> String {
    s.name().map_or_else(|| s.0.to_string(), str::to_string)
}

/// One vector file: its header and its steps, each with its expected lines.
struct Vectors {
    policy: String,
    seed: u64,
    steps: Vec<(usize, String, Vec<String>)>,
}

fn parse(name: &str, text: &str) -> Vectors {
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.is_empty() && !l.starts_with('#'));
    let mut header = |key: &str| {
        let (i, l) = lines
            .next()
            .unwrap_or_else(|| panic!("{name}: no '{key}' line"));
        l.strip_prefix(&format!("{key}: "))
            .unwrap_or_else(|| panic!("{name}:{}: expected '{key}: '", i + 1))
            .to_string()
    };
    assert_eq!(header("resilience-vectors"), "1", "{name}: format");
    let policy = header("policy");
    let seed = header("seed")
        .parse()
        .unwrap_or_else(|_| panic!("{name}: seed"));
    let mut steps: Vec<(usize, String, Vec<String>)> = Vec::new();
    for (i, l) in lines {
        if let Some(expected) = l.strip_prefix("  ") {
            let step = steps
                .last_mut()
                .unwrap_or_else(|| panic!("{name}:{}: an expected line before any step", i + 1));
            step.2.push(expected.to_string());
        } else {
            steps.push((i + 1, l.to_string(), Vec::new()));
        }
    }
    Vectors {
        policy,
        seed,
        steps,
    }
}

fn line(e: &Emit, names: &BTreeMap<u64, String>) -> String {
    let n = |c: &u64| names[c].clone();
    match e {
        Emit::Attempt { call, n: k } => format!("attempt {} {k}", n(call)),
        Emit::Queued { call, n: k } => format!("queued {} {k}", n(call)),
        Emit::Timeout { call, n: k } => format!("timeout {} {k}", n(call)),
        Emit::Wait { call, ms } => format!("wait {} {ms}", n(call)),
        Emit::Reject { call, reason } => format!("reject {} {}", n(call), reason.as_str()),
        Emit::Done {
            call,
            status,
            budget_exhausted,
        } => format!(
            "done {} {}{}",
            n(call),
            status_name(*status),
            if *budget_exhausted {
                " budget-exhausted"
            } else {
                ""
            }
        ),
        Emit::Breaker(s) => format!("breaker {}", s.as_str()),
    }
}

/// Replays the steps; returns, for each step, the lines the pipeline emitted.
fn replay(name: &str, v: &Vectors, policies: &BTreeMap<String, Policy>) -> Vec<Vec<String>> {
    let policy = policies
        .get(&v.policy)
        .unwrap_or_else(|| panic!("{name}: no policy {} in policies.cxr", v.policy));
    let mut pipeline = Pipeline::new(*policy, v.seed);
    let mut ids: BTreeMap<String, u64> = BTreeMap::new();
    let mut names: BTreeMap<u64, String> = BTreeMap::new();
    let mut last = 0u64;
    let mut out = Vec::new();
    for (lineno, step, _) in &v.steps {
        let at = |what: &str| format!("{name}:{lineno}: {what}: {step}");
        let words: Vec<&str> = step.split(' ').collect();
        let t: u64 = words[0]
            .parse()
            .unwrap_or_else(|_| panic!("{}", at("a time")));
        assert!(t >= last, "{}", at("time goes back"));
        last = t;
        let id_of = |ids: &BTreeMap<String, u64>, w: &str| -> u64 {
            *ids.get(w)
                .unwrap_or_else(|| panic!("{}", at("unknown call")))
        };
        match words.get(1).copied() {
            Some("start") => {
                let call = words[2].to_string();
                assert!(!ids.contains_key(&call), "{}", at("call id used twice"));
                let id = ids.len() as u64 + 1;
                ids.insert(call.clone(), id);
                names.insert(id, call);
                let mut deadline = None;
                let mut stream = false;
                let mut i = 3;
                while i < words.len() {
                    match words[i] {
                        "deadline" => {
                            deadline = Some(
                                words[i + 1]
                                    .parse()
                                    .unwrap_or_else(|_| panic!("{}", at("deadline"))),
                            );
                            i += 2;
                        }
                        "stream" => {
                            stream = true;
                            i += 1;
                        }
                        _ => panic!("{}", at("unknown start option")),
                    }
                }
                pipeline.start(id, t, deadline, stream);
            }
            Some("end") => {
                let id = id_of(&ids, words[2]);
                let n: u32 = words[3]
                    .parse()
                    .unwrap_or_else(|_| panic!("{}", at("attempt")));
                let status = status_named(words[4]).unwrap_or_else(|| panic!("{}", at("status")));
                let pushback = match (words.get(5), words.get(6)) {
                    (Some(&"pushback"), Some(v)) => Some(RetryPushback::read(v.as_bytes())),
                    (None, None) => None,
                    _ => panic!("{}", at("pushback")),
                };
                let pushback: Option<Pushback> = pushback;
                pipeline.end(id, n, status, pushback, t);
            }
            Some("message") => {
                let id = id_of(&ids, words[2]);
                let n: u32 = words[3]
                    .parse()
                    .unwrap_or_else(|_| panic!("{}", at("attempt")));
                pipeline.message(id, n, t);
            }
            Some("cancel") => {
                let id = id_of(&ids, words[2]);
                pipeline.cancel(id, t);
            }
            Some("tick") => pipeline.advance(t),
            _ => panic!("{}", at("unknown event")),
        }
        out.push(pipeline.take().iter().map(|e| line(e, &names)).collect());
    }
    out
}

fn vector_files() -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = fs::read_dir(dir())
        .expect("golden directory")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "vectors"))
        .map(|p| {
            (
                p.file_stem().unwrap().to_string_lossy().into_owned(),
                fs::read_to_string(&p).unwrap().replace("\r\n", "\n"),
            )
        })
        .collect();
    files.sort();
    files
}

#[test]
fn version_1_vectors_replay_exactly() {
    let policies = policies();
    if let Some(draft) = std::env::var_os("ARCH_VECTORS_DRAFT") {
        for e in fs::read_dir(&draft).expect("draft directory") {
            let p = e.unwrap().path();
            if p.extension().is_none_or(|x| x != "steps") {
                continue;
            }
            let name = p.file_stem().unwrap().to_string_lossy().into_owned();
            let target = dir().join(format!("{name}.vectors"));
            if target.exists() {
                continue;
            }
            let text = fs::read_to_string(&p).unwrap();
            let v = parse(&name, &text);
            let got = replay(&name, &v, &policies);
            let mut out = String::new();
            let mut step = 0;
            for l in text.lines() {
                out.push_str(l);
                out.push('\n');
                if !l.is_empty()
                    && !l.starts_with('#')
                    && !l.starts_with("  ")
                    && l.as_bytes()[0].is_ascii_digit()
                {
                    for e in &got[step] {
                        out.push_str(&format!("  {e}\n"));
                    }
                    step += 1;
                }
            }
            fs::write(&target, out).unwrap();
        }
    }
    let files = vector_files();
    assert!(files.len() >= 15, "{} vector files", files.len());
    let mut lines = 0;
    for (name, text) in &files {
        let v = parse(name, text);
        let got = replay(name, &v, &policies);
        for ((lineno, step, expected), got) in v.steps.iter().zip(&got) {
            assert_eq!(got, expected, "{name}:{lineno}: {step}");
            lines += expected.len();
        }
    }
    assert!(lines >= 100, "{lines} expected lines in all");
}

#[test]
fn the_wiki_example_is_a_golden_vector_file() {
    let page = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/wiki/ARCH-Resilience-Policy-Format.md"),
    )
    .unwrap()
    // A Windows checkout may convert the page's line endings; the golden file keeps LF.
    .replace("\r\n", "\n");
    let start = page
        .find("```\n# Policy tiny")
        .expect("the vectors example");
    let example = &page[start + 4..];
    let example = &example[..example.find("```").unwrap()];
    let golden = fs::read_to_string(dir().join("example.vectors")).unwrap();
    assert_eq!(
        example, golden,
        "the page's vector Example differs from example.vectors"
    );
}
