//! Parent and child fuzz processes (DB 6, JAM-733; design decisions 3, H, K, L and M, 2026-12-08).
//!
//! The parent never runs the target. It starts one child per job, each running the fuzz loop ([`crate::engine`]) with
//! its own seed on the shared corpus folder, and watches them through a **slot**: a small file both processes map
//! ([`crossdb_sys::SharedFileMapping`]). Before every execution the child copies the input into its slot and bumps a
//! heartbeat, so whatever kills the child, the input that did it is already in the file:
//!
//! | Crash kind | How the parent knows |
//! | -- | -- |
//! | `panic` | the child's panic hook wrote the message and location into the slot and set its state |
//! | `oom` | the counting allocator ([`crate::alloc`]) set the state before aborting |
//! | `timeout` | the heartbeat did not move for the time limit; the parent kills the child |
//! | `abort` | the child died any other way (abort, stack overflow, a fatal signal) |
//!
//! The parent then shrinks the input (in its own process for a panic, in a fresh child per attempt otherwise), keeping
//! only candidates that fail the same way (same kind, and for a panic the same location), saves it under
//! `regressions/<target>/<hash>`, emits `fuzz.crash` and stops every child (stop at the first crash, decision K).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossdb_sys::SharedFileMapping;
use crossdb_sys::events::{Event, EventSink, FuzzCrashKind};

use crate::corpus;
use crate::engine::{Fuzzer, Options, Outcome};
use crate::prop::{install_quiet_hook, last_panic_location, quietly};
use crate::shrink::shrink_bytes;
use crate::target::Target;

/// Word indices in a slot.
const HEARTBEAT: usize = 0;
const INPUT_LEN: usize = 1;
const STATE: usize = 2;
const MESSAGE_LEN: usize = 3;
const HEADER_WORDS: usize = 4;
/// Room for the panic message and location.
const MESSAGE_BYTES: usize = 1024;

const STATE_RUNNING: u64 = 0;
const STATE_DONE: u64 = 1;
const STATE_PANIC: u64 = 2;
const STATE_OOM: u64 = 3;

/// The slot's size for inputs of up to `max_len` bytes.
pub fn slot_len(max_len: usize) -> usize {
    8 * (HEADER_WORDS + max_len.div_ceil(8) + MESSAGE_BYTES / 8)
}

fn put_bytes(words: &[AtomicU64], first: usize, bytes: &[u8]) {
    for (k, chunk) in bytes.chunks(8).enumerate() {
        let mut w = [0u8; 8];
        w[..chunk.len()].copy_from_slice(chunk);
        words[first + k].store(u64::from_le_bytes(w), Ordering::Relaxed);
    }
}

fn get_bytes(words: &[AtomicU64], first: usize, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    for k in 0..len.div_ceil(8) {
        out.extend_from_slice(&words[first + k].load(Ordering::Relaxed).to_le_bytes());
    }
    out.truncate(len);
    out
}

fn message_first(max_len: usize) -> usize {
    HEADER_WORDS + max_len.div_ceil(8)
}

/// The child's side of its slot.
struct ChildSlot {
    map: SharedFileMapping,
    max_len: usize,
}

static CHILD_SLOT: OnceLock<ChildSlot> = OnceLock::new();

impl ChildSlot {
    fn write_input(&self, data: &[u8]) {
        let w = self.map.words();
        let n = data.len().min(self.max_len);
        put_bytes(w, HEADER_WORDS, &data[..n]);
        w[INPUT_LEN].store(n as u64, Ordering::Relaxed);
        // Release: the parent that sees the new heartbeat also sees the input.
        w[HEARTBEAT].fetch_add(1, Ordering::Release);
    }

    fn write_message(&self, text: &str) {
        let w = self.map.words();
        let bytes = &text.as_bytes()[..text.len().min(MESSAGE_BYTES)];
        put_bytes(w, message_first(self.max_len), bytes);
        w[MESSAGE_LEN].store(bytes.len() as u64, Ordering::Release);
    }
}

fn on_oom() {
    if let Some(slot) = CHILD_SLOT.get() {
        slot.map.words()[STATE].store(STATE_OOM, Ordering::SeqCst);
    }
}

/// What a child is told to do.
#[derive(Debug, Clone)]
pub struct ChildArgs {
    pub slot: PathBuf,
    pub options: Options,
    pub memory_bytes: usize,
}

/// Maps the slot, installs the panic hook that records a panic's location and message in it (then, when
/// `print_panics`, prints it as the default hook does) and sets the heap limit. Returns the slot, or an exit code.
fn setup_child(
    target: &Target,
    slot: &Path,
    memory_bytes: usize,
    print_panics: bool,
) -> Result<&'static ChildSlot, i32> {
    let map = match SharedFileMapping::open(slot, slot_len(target.max_len)) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("crossdb-fuzz child: cannot map {}: {e}", slot.display());
            return Err(2);
        }
    };
    if CHILD_SLOT
        .set(ChildSlot {
            map,
            max_len: target.max_len,
        })
        .is_err()
    {
        eprintln!("crossdb-fuzz child: the slot is already set");
        return Err(2);
    }
    let slot = CHILD_SLOT.get().expect("just set");
    slot.map.words()[STATE].store(STATE_RUNNING, Ordering::SeqCst);
    // A panic then ends the process with Rust's exit code 101; the slot already says why.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(slot) = CHILD_SLOT.get() {
            let at = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_default();
            let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                String::new()
            };
            slot.write_message(&format!("{at}\n{msg}"));
            slot.map.words()[STATE].store(STATE_PANIC, Ordering::SeqCst);
        }
        if print_panics {
            previous(info);
        }
    }));
    crate::alloc::set_on_limit(on_oom);
    crate::alloc::set_limit(memory_bytes);
    Ok(slot)
}

/// Runs the fuzz loop as a supervised child. Returns the process exit code (0 when the budget ran out).
pub fn child_main(target: &Target, args: ChildArgs, sink: &dyn EventSink) -> i32 {
    let slot = match setup_child(target, &args.slot, args.memory_bytes, true) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let hook = |data: &[u8]| slot.write_input(data);
    let options = Options {
        catch_panics: false,
        ..args.options
    };
    let mut fuzzer = Fuzzer::new(target, options, sink);
    fuzzer.set_before_exec(&hook);
    match fuzzer.run() {
        Outcome::Finished(_) => {
            slot.map.words()[STATE].store(STATE_DONE, Ordering::SeqCst);
            0
        }
        // Not reachable with `catch_panics: false`; kept total.
        Outcome::Crashed { .. } => 1,
    }
}

/// Runs one input once as a supervised child (`__exec`: replay, and shrinking crashes that end the process).
pub fn exec_main(target: &Target, slot: &Path, input: &[u8], memory_bytes: usize) -> i32 {
    let slot = match setup_child(target, slot, memory_bytes, false) {
        Ok(s) => s,
        Err(code) => return code,
    };
    slot.write_input(input);
    (target.run)(input);
    slot.map.words()[STATE].store(STATE_DONE, Ordering::SeqCst);
    0
}

/// How one input is run in its own process.
#[derive(Debug, Clone)]
pub struct Isolation {
    /// The `crossdb-fuzz` binary.
    pub exe: PathBuf,
    /// Where the slot and input files go.
    pub work_dir: PathBuf,
    pub timeout: Duration,
    pub memory_bytes: usize,
}

/// How one isolated run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    /// `None` when the input ran to completion.
    pub kind: Option<FuzzCrashKind>,
    /// `file:line:column` of a panic.
    pub location: Option<String>,
    pub message: String,
}

/// Runs `input` once in a fresh `__exec` child and classifies how it ended.
pub fn exec_isolated(
    target: &Target,
    iso: &Isolation,
    input: &[u8],
) -> std::io::Result<ExecResult> {
    std::fs::create_dir_all(&iso.work_dir)?;
    let tag = format!("{}-exec", std::process::id());
    let slot_path = iso.work_dir.join(format!("slot-{tag}"));
    let input_path = iso.work_dir.join(format!("input-{tag}"));
    let _ = std::fs::remove_file(&slot_path);
    let slot = SharedFileMapping::open(&slot_path, slot_len(target.max_len))?;
    std::fs::write(&input_path, input)?;
    let mut child = Command::new(&iso.exe)
        .arg("__exec")
        .arg(target.name)
        .arg(&input_path)
        .args(["--slot", &slot_path.display().to_string()])
        .args(["--memory-bytes", &iso.memory_bytes.to_string()])
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let started = Instant::now();
    let (status, timed_out) = loop {
        if let Some(s) = child.try_wait()? {
            break (Some(s), false);
        }
        if started.elapsed() > iso.timeout {
            let _ = child.kill();
            let _ = child.wait();
            break (None, true);
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let words = slot.words();
    let kind = read_crash_kind(status, words[STATE].load(Ordering::SeqCst), timed_out);
    let (location, message) = if kind == Some(FuzzCrashKind::Panic) {
        slot_message(words, target.max_len)
    } else {
        (None, String::new())
    };
    drop(slot);
    let _ = std::fs::remove_file(&slot_path);
    let _ = std::fs::remove_file(&input_path);
    Ok(ExecResult {
        kind,
        location,
        message,
    })
}

/// How the parent runs a fuzz campaign.
#[derive(Debug, Clone)]
pub struct Campaign {
    pub jobs: usize,
    pub seed: u64,
    pub runs: Option<u64>,
    pub duration: Option<Duration>,
    pub corpus_dir: Option<PathBuf>,
    pub regressions_dir: PathBuf,
    pub timeout: Duration,
    pub memory_bytes: usize,
    pub blind: bool,
    /// Where slot files go.
    pub work_dir: PathBuf,
}

/// What a campaign produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CampaignResult {
    pub crash: Option<Crash>,
    /// Executions started across all children (their heartbeats).
    pub execs: u64,
}

/// A crash the parent recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crash {
    pub kind: FuzzCrashKind,
    /// `file:line:column` of a panic.
    pub location: Option<String>,
    pub message: String,
    pub input: Vec<u8>,
    pub shrunk: Vec<u8>,
    pub saved: PathBuf,
}

struct Running {
    child: Child,
    job: usize,
    slot: SharedFileMapping,
    last_beat: u64,
    beat_at: Instant,
}

fn read_crash_kind(
    status: Option<ExitStatus>,
    state: u64,
    timed_out: bool,
) -> Option<FuzzCrashKind> {
    if timed_out {
        return Some(FuzzCrashKind::Timeout);
    }
    match state {
        STATE_PANIC => Some(FuzzCrashKind::Panic),
        STATE_OOM => Some(FuzzCrashKind::OutOfMemory),
        STATE_DONE if status.is_some_and(|s| s.success()) => None,
        _ => Some(FuzzCrashKind::Abort),
    }
}

fn slot_message(words: &[AtomicU64], max_len: usize) -> (Option<String>, String) {
    let n = (words[MESSAGE_LEN].load(Ordering::Acquire) as usize).min(MESSAGE_BYTES);
    let text = String::from_utf8_lossy(&get_bytes(words, message_first(max_len), n)).into_owned();
    match text.split_once('\n') {
        Some((at, msg)) if !at.is_empty() => (Some(at.to_string()), msg.to_string()),
        Some((_, msg)) => (None, msg.to_string()),
        None => (None, text),
    }
}

fn child_command(exe: &Path, target: &str, args: &[String]) -> Command {
    let mut c = Command::new(exe);
    c.arg("__child").arg(target).args(args);
    c
}

fn spawn_job(
    target: &Target,
    c: &Campaign,
    exe: &Path,
    job: usize,
    generation: u64,
) -> std::io::Result<Running> {
    let slot_path = c
        .work_dir
        .join(format!("slot-{}-{job}", std::process::id()));
    let _ = std::fs::remove_file(&slot_path);
    let slot = SharedFileMapping::open(&slot_path, slot_len(target.max_len))?;
    // A restarted job gets a new seed, so it does not walk straight back into the same input.
    let seed = c
        .seed
        .wrapping_add(job as u64)
        .wrapping_add(generation.wrapping_mul(0x9E37_79B9));
    let mut args = vec![
        "--slot".to_string(),
        slot_path.display().to_string(),
        "--seed".to_string(),
        seed.to_string(),
        "--memory-bytes".to_string(),
        c.memory_bytes.to_string(),
    ];
    if let Some(r) = c.runs {
        args.extend(["--runs".to_string(), r.to_string()]);
    }
    if let Some(d) = c.duration {
        args.extend(["--millis".to_string(), d.as_millis().to_string()]);
    }
    if let Some(dir) = &c.corpus_dir {
        args.extend(["--corpus".to_string(), dir.display().to_string()]);
    }
    if c.blind {
        args.push("--blind".to_string());
    }
    let child = child_command(exe, target.name, &args).spawn()?;
    Ok(Running {
        child,
        slot,
        job,
        last_beat: 0,
        beat_at: Instant::now(),
    })
}

/// Runs a campaign: starts the children and watches them. A child that dies or stops beating has its last input
/// re-run once in a fresh process; only a crash that reproduces there counts (anything else is reported as
/// unreproduced, and the job is restarted). On the first real crash every child is stopped and the input is shrunk
/// and saved.
pub fn supervise(
    target: &Target,
    c: &Campaign,
    sink: &dyn EventSink,
) -> std::io::Result<CampaignResult> {
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(&c.work_dir)?;
    let iso = Isolation {
        exe: exe.clone(),
        work_dir: c.work_dir.clone(),
        timeout: c.timeout,
        memory_bytes: c.memory_bytes,
    };
    let started = Instant::now();
    let mut running = Vec::new();
    for job in 0..c.jobs.max(1) {
        running.push(spawn_job(target, c, &exe, job, 0)?);
    }
    let mut restarts = 0u64;

    let mut found: Option<(FuzzCrashKind, Vec<u8>, Option<String>, String)> = None;
    let mut finished_execs = 0u64;
    while !running.is_empty() && found.is_none() {
        std::thread::sleep(Duration::from_millis(20));
        let mut i = 0;
        while i < running.len() {
            let r = &mut running[i];
            let words = r.slot.words();
            let beat = words[HEARTBEAT].load(Ordering::Acquire);
            if beat != r.last_beat {
                r.last_beat = beat;
                r.beat_at = Instant::now();
            }
            let exited = r.child.try_wait()?;
            let timed_out = exited.is_none() && r.beat_at.elapsed() > c.timeout;
            if timed_out {
                let _ = r.child.kill();
                let _ = r.child.wait();
            }
            if exited.is_some() || timed_out {
                let state = words[STATE].load(Ordering::SeqCst);
                finished_execs += r.last_beat.max(words[HEARTBEAT].load(Ordering::Acquire));
                if let Some(kind) = read_crash_kind(exited, state, timed_out) {
                    let len =
                        (words[INPUT_LEN].load(Ordering::Acquire) as usize).min(target.max_len);
                    let input = get_bytes(words, HEADER_WORDS, len);
                    let (location, message) = slot_message(words, target.max_len);
                    let again = exec_isolated(target, &iso, &input)?;
                    if again.kind == Some(kind) && again.location == location {
                        found = Some((kind, input, location, message));
                        break;
                    }
                    let hash =
                        corpus::save(&c.work_dir.join("unreproduced").join(target.name), &input)?;
                    println!(
                        "crossdb-fuzz: job {} stopped ({}) but its last input does not reproduce it in a fresh \
                         process (it gave {}); input kept as target/fuzz/work/unreproduced/{}/{}; restarting the job",
                        r.job,
                        kind.label(),
                        again.kind.map_or("no crash", FuzzCrashKind::label),
                        target.name,
                        corpus::file_name(hash)
                    );
                    let remaining = c.duration.map(|d| d.saturating_sub(started.elapsed()));
                    if remaining.is_none_or(|d| !d.is_zero()) {
                        restarts += 1;
                        let job = r.job;
                        let mut c2 = c.clone();
                        c2.duration = remaining;
                        running[i] = spawn_job(target, &c2, &exe, job, restarts)?;
                        i += 1;
                        continue;
                    }
                }
                running.swap_remove(i);
                continue;
            }
            i += 1;
        }
    }
    let mut execs = finished_execs;
    for mut r in running {
        let _ = r.child.kill();
        let _ = r.child.wait();
        execs += r.slot.words()[HEARTBEAT].load(Ordering::Acquire);
    }
    let Some((kind, input, location, message)) = found else {
        return Ok(CampaignResult { crash: None, execs });
    };

    let shrunk = shrink_input(target, &iso, kind, location.as_deref(), &input);
    let dir = c.regressions_dir.join(target.name);
    let hash = corpus::save(&dir, &shrunk)?;
    let saved = dir.join(corpus::file_name(hash));
    sink.emit(&Event::FuzzCrash {
        target: target.name,
        kind,
        input_hash: hash,
        minimized_size: shrunk.len() as u64,
    });
    Ok(CampaignResult {
        crash: Some(Crash {
            kind,
            location,
            message,
            input,
            shrunk,
            saved,
        }),
        execs,
    })
}

/// Shrinks an input on which `fails` returns true. When the target has a layout, every candidate is repaired with the
/// layout's fix-up (its checksums recomputed) before it runs, so deleting or lowering bytes does not merely break a
/// checksum. A layout's `LenOf` fields also get their own pass ([`shrink_lengths`]): bytes deleted from the measured
/// field with the length lowered in the same candidate. The passes alternate until neither helps or `budget` calls are
/// spent; the result is returned repaired.
pub fn shrink_repairing(
    target: &Target,
    input: &[u8],
    budget: u64,
    mut fails: impl FnMut(&[u8]) -> bool,
) -> Vec<u8> {
    let repair = |d: &[u8]| {
        let mut c = d.to_vec();
        if let Some(layout) = target.layout {
            (layout.fix)(&mut c);
        }
        c
    };
    let mut best = input.to_vec();
    let mut runs = 0u64;
    while runs < budget {
        let before = best.clone();
        let s = shrink_bytes(&best, budget - runs, |d| fails(&repair(d)));
        runs += s.runs;
        best = s.buf;
        if let Some(layout) = target.layout {
            best = shrink_lengths(&layout, &best, budget, &mut runs, |d| fails(&repair(d)));
        }
        if best == before {
            break;
        }
    }
    let repaired = repair(&best);
    if fails(&repaired) {
        repaired
    } else {
        input.to_vec()
    }
}

/// The `LenOf` pass: for each length field that measures another field, deletes the last `k` bytes of the measured
/// field and lowers the length by `k` in the same candidate, for `k` from the whole field down by halves. Counts its
/// calls in `runs`, up to `budget`.
pub fn shrink_lengths(
    layout: &crate::mutate::Layout,
    input: &[u8],
    budget: u64,
    runs: &mut u64,
    mut fails: impl FnMut(&[u8]) -> bool,
) -> Vec<u8> {
    use crate::mutate::{FieldKind, Mutator};
    let mut best = input.to_vec();
    // The n-th `LenOf` field of the current best; fields are found again after every accepted step.
    let mut n = 0;
    while *runs < budget {
        let fields = (layout.fields)(&best);
        let Some((len, endian, measured)) = fields
            .iter()
            .filter_map(|f| match f.kind {
                FieldKind::LenOf { endian, of } => fields.get(of).map(|m| (*f, endian, *m)),
                _ => None,
            })
            .nth(n)
        else {
            break;
        };
        let width = len.end - len.start;
        let valid = |f: &crate::mutate::Field| f.start <= f.end && f.end <= best.len();
        if width == 0 || width > 8 || !valid(&len) || !valid(&measured) {
            n += 1;
            continue;
        }
        let current = Mutator::get_int(&best, len.start, width, endian);
        let mut k =
            (measured.end - measured.start).min(usize::try_from(current).unwrap_or(usize::MAX));
        let mut improved = false;
        while k > 0 && *runs < budget {
            let cut = measured.end - k..measured.end;
            let mut c = Vec::with_capacity(best.len() - k);
            c.extend_from_slice(&best[..cut.start]);
            c.extend_from_slice(&best[cut.end..]);
            // A length field after the deleted bytes has moved back by `k`.
            let at = if len.start >= cut.end {
                len.start - k
            } else {
                len.start
            };
            Mutator::put_int(&mut c, at, width, current - k as u64, endian);
            *runs += 1;
            if fails(&c) {
                best = c;
                improved = true;
                break;
            }
            k /= 2;
        }
        if !improved {
            n += 1;
        }
    }
    best
}

/// How long the panic shrinker may run before the parent keeps its best result so far.
const SHRINK_LIMIT: Duration = Duration::from_secs(120);

/// Shrinks a crashing input, keeping only candidates that crash the same way (same kind; for a panic, the same
/// location). The parent never runs the target itself: a panic is shrunk in one `__shrink` child (fast, in-process
/// attempts, under the heap limit), which saves each improvement, so if a candidate aborts, hangs or exhausts memory
/// the parent keeps the best so far; other kinds are shrunk with one fresh child per attempt. The result is
/// confirmed in a fresh child; if it does not crash the same way, the original input is kept.
pub fn shrink_input(
    target: &Target,
    iso: &Isolation,
    kind: FuzzCrashKind,
    location: Option<&str>,
    input: &[u8],
) -> Vec<u8> {
    let same = |d: &[u8]| {
        exec_isolated(target, iso, d)
            .is_ok_and(|r| r.kind == Some(kind) && r.location.as_deref() == location)
    };
    let shrunk = if kind == FuzzCrashKind::Panic {
        shrink_in_child(target, iso, location, input).unwrap_or_else(|| input.to_vec())
    } else {
        // Each attempt is a process (and a timeout costs the whole limit), so the budget is smaller.
        let budget = if kind == FuzzCrashKind::Timeout {
            20
        } else {
            2_000
        };
        shrink_repairing(target, input, budget, same)
    };
    if shrunk != input && !same(&shrunk) {
        return input.to_vec();
    }
    shrunk
}

fn shrink_in_child(
    target: &Target,
    iso: &Isolation,
    location: Option<&str>,
    input: &[u8],
) -> Option<Vec<u8>> {
    let tag = format!("{}-shrink", std::process::id());
    let input_path = iso.work_dir.join(format!("input-{tag}"));
    let out_path = iso.work_dir.join(format!("best-{tag}"));
    std::fs::write(&input_path, input).ok()?;
    let _ = std::fs::remove_file(&out_path);
    let mut child = Command::new(&iso.exe)
        .arg("__shrink")
        .arg(target.name)
        .arg(&input_path)
        .args(["--out", &out_path.display().to_string()])
        .args(["--location", location.unwrap_or("")])
        .args(["--memory-bytes", &iso.memory_bytes.to_string()])
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        if started.elapsed() > SHRINK_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let best = std::fs::read(&out_path).ok();
    let _ = std::fs::remove_file(&input_path);
    let _ = std::fs::remove_file(&out_path);
    best
}

/// The `__shrink` child: shrinks a panicking input in this process, writing every improvement to `out` (by rename,
/// so the parent never reads a half-written file). Returns the exit code.
pub fn shrink_main(
    target: &Target,
    input: &[u8],
    out: &Path,
    location: Option<&str>,
    memory_bytes: usize,
) -> i32 {
    install_quiet_hook();
    crate::alloc::set_limit(memory_bytes);
    let tmp = out.with_extension("tmp");
    let save = |d: &[u8]| {
        if std::fs::write(&tmp, d).is_ok() {
            let _ = std::fs::rename(&tmp, out);
        }
    };
    let run = target.run;
    let same = |d: &[u8]| {
        let failed = quietly(|| run(d)).is_err() && last_panic_location().as_deref() == location;
        if failed {
            // Every accepted candidate is smaller than the last, so the newest is always the best.
            save(d);
        }
        failed
    };
    if !same(input) {
        return 1;
    }
    let best = shrink_repairing(target, input, 20_000, same);
    save(&best);
    0
}

/// The files to replay: each path is a file, or a folder whose files are all replayed.
pub fn replay_files(paths: &[PathBuf]) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for p in paths {
        if p.is_dir() {
            files.extend(corpus::list(p)?);
        } else if p.exists() {
            files.push(p.clone());
        } else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} does not exist", p.display()),
            ));
        }
    }
    Ok(files)
}

/// Runs every input in `paths`, each in its own process, so hangs, aborts and running out of memory are caught and
/// classified as well as panics. Returns each file with how it ended.
pub fn replay(
    target: &Target,
    iso: &Isolation,
    paths: &[PathBuf],
) -> std::io::Result<Vec<(PathBuf, ExecResult)>> {
    let mut out = Vec::new();
    for f in replay_files(paths)? {
        let data = std::fs::read(&f)?;
        out.push((f, exec_isolated(target, iso, &data)?));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "Miri: it maps a file through the OS")]
    fn bytes_round_trip_through_slot_words() {
        let dir = std::env::temp_dir().join(format!("crossdb-fuzz-slot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("slot");
        let _ = std::fs::remove_file(&path);
        let map = SharedFileMapping::open(&path, slot_len(100)).unwrap();
        let w = map.words();
        let data: Vec<u8> = (0..=99).collect();
        put_bytes(w, HEADER_WORDS, &data);
        assert_eq!(get_bytes(w, HEADER_WORDS, 100), data);
        assert_eq!(get_bytes(w, HEADER_WORDS, 13), &data[..13]);
        put_bytes(w, message_first(100), b"src/x.rs:1:2\nboom");
        w[MESSAGE_LEN].store(17, Ordering::SeqCst);
        assert_eq!(
            slot_message(w, 100),
            (Some("src/x.rs:1:2".to_string()), "boom".to_string())
        );
        drop(map);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_kinds_are_classified() {
        assert_eq!(
            read_crash_kind(None, STATE_RUNNING, true),
            Some(FuzzCrashKind::Timeout)
        );
        assert_eq!(
            read_crash_kind(None, STATE_PANIC, false),
            Some(FuzzCrashKind::Panic)
        );
        assert_eq!(
            read_crash_kind(None, STATE_OOM, false),
            Some(FuzzCrashKind::OutOfMemory)
        );
        assert_eq!(
            read_crash_kind(None, STATE_RUNNING, false),
            Some(FuzzCrashKind::Abort)
        );
    }

    /// A length placed after the field it measures: the pass deletes from the value, moves the length back with it,
    /// and lowers it.
    #[test]
    fn a_length_after_its_value_is_shrunk_with_it() {
        use crate::mutate::{Endian, Field, FieldKind, Layout};
        // Format: value bytes, then a 1-byte length of the value.
        fn fields(d: &[u8]) -> Vec<Field> {
            if d.is_empty() {
                return Vec::new();
            }
            let n = d.len() - 1;
            vec![
                Field {
                    start: 0,
                    end: n,
                    kind: FieldKind::Bytes,
                },
                Field {
                    start: n,
                    end: d.len(),
                    kind: FieldKind::LenOf {
                        endian: Endian::Little,
                        of: 0,
                    },
                },
            ]
        }
        let layout = Layout {
            fields,
            fix: |_| {},
        };
        let mut input = vec![0u8; 40];
        input[3] = 0xAA;
        input.push(40);
        // Fails while the length is right and the value still starts with 3 zeros and 0xAA.
        let fails = |d: &[u8]| {
            let n = d.len() - 1;
            usize::from(d[n]) == n && n >= 4 && d[..4] == [0, 0, 0, 0xAA]
        };
        assert!(fails(&input));
        let mut runs = 0;
        let out = shrink_lengths(&layout, &input, 1_000, &mut runs, fails);
        assert_eq!(out, vec![0, 0, 0, 0xAA, 4]);
        assert!(runs <= 1_000);
    }
}
