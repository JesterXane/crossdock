//! Property tests: run a property on many generated cases and shrink the first failure (DB 6, JAM-733).
//!
//! ```
//! use crossdb_fuzz::prop;
//!
//! prop::check("addition commutes", |c| {
//!     let (a, b) = (c.int_in(0, 1000), c.int_in(0, 1000));
//!     c.note(|| format!("a={a} b={b}"));
//!     if a + b == b + a { Ok(()) } else { Err("not commutative".into()) }
//! });
//! ```
//!
//! A property fails when it returns `Err` or panics. The runner then shrinks the failing choice buffer
//! ([`crate::shrink`]), emits a `prop.failed` event (rule 8), and panics with a report that holds the seed, the shrunk
//! buffer in hex, the property's notes for that buffer and its error.
//!
//! Cases are reproducible. The seed of case `i` is derived from the property's seed and `i`; the property's seed is
//! `CROSSDB_PROP_SEED` if set, otherwise a hash of the property's name, so a plain `cargo test` always runs the same
//! cases. Environment variables:
//!
//! - `CROSSDB_PROP_CASES`: cases per property (default: the [`Config`] value, 256 unless the test sets it).
//! - `CROSSDB_PROP_SEED`: the base seed for every property (nightly runs set a fresh one).
//! - `CROSSDB_PROP_REPLAY`: a hex buffer from a failure report; the property runs on it alone.

use std::cell::{Cell, RefCell};
use std::panic::{self, AssertUnwindSafe};
use std::sync::Once;

use crossdb_prims::rng::SplitMix64;
use crossdb_prims::xxhash::xxh3_64;
use crossdb_sys::events::{Event, EventSink, WriterSink};

use crate::choice::Choices;
use crate::shrink::shrink;

/// How a property is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Generated cases to run.
    pub cases: u64,
    /// The most bytes one case may draw.
    pub max_len: usize,
    /// The most test runs shrinking may spend.
    pub shrink_runs: u64,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            // Miri interprets every instruction, so its runs check a small sample.
            cases: if cfg!(miri) { 8 } else { 256 },
            max_len: 64 * 1024,
            shrink_runs: 100_000,
        }
    }
}

thread_local! {
    static QUIET: Cell<bool> = const { Cell::new(false) };
    static LOCATION: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Installs, once per process, a panic hook that records where each panic happened ([`last_panic_location`]), stays
/// silent while this thread runs code [`quietly`], and otherwise defers to the previous hook.
pub fn install_quiet_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let at = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
            LOCATION.with(|l| *l.borrow_mut() = at);
            if !QUIET.with(Cell::get) {
                previous(info);
            }
        }));
    });
}

/// Where the last panic on this thread happened (`file:line:column`), if the hook saw one.
pub fn last_panic_location() -> Option<String> {
    LOCATION.with(|l| l.borrow().clone())
}

/// Runs `f` with this thread's panic output silenced; a panic becomes `Err` with its message.
pub fn quietly<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    install_quiet_hook();
    LOCATION.with(|l| *l.borrow_mut() = None);
    let was = QUIET.with(|q| q.replace(true));
    let result = panic::catch_unwind(AssertUnwindSafe(f));
    QUIET.with(|q| q.set(was));
    result.map_err(|payload| panic_message(payload.as_ref()))
}

/// The text of a panic payload.
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic with a non-text payload".to_string()
    }
}

fn env_u64(name: &str) -> Option<u64> {
    let v = std::env::var(name).ok()?;
    let v = v.trim();
    if let Some(hex) = v.strip_prefix("0x") {
        u64::from_str_radix(hex, 16).ok()
    } else {
        v.parse().ok()
    }
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex(text: &str) -> Option<Vec<u8>> {
    let t = text.trim();
    if !t.len().is_multiple_of(2) {
        return None;
    }
    (0..t.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&t[i..i + 2], 16).ok())
        .collect()
}

/// One run of the property on a stream; `Err` when it fails or panics.
fn run_case<F>(property: &F, choices: &mut Choices) -> Result<(), String>
where
    F: Fn(&mut Choices) -> Result<(), String>,
{
    match quietly(|| property(choices)) {
        Ok(result) => result,
        Err(panic) => Err(format!("panicked: {panic}")),
    }
}

/// Checks `property` with the default [`Config`], reporting a failure to stderr as a `prop.failed` event line.
pub fn check<F>(name: &str, property: F)
where
    F: Fn(&mut Choices) -> Result<(), String>,
{
    check_with(name, Config::default(), &WriterSink::stderr(), property);
}

/// Checks `property` on `cases` cases (still overridden by `CROSSDB_PROP_CASES`), with the rest of the default
/// [`Config`]. For tests that keep a case count of their own, such as the randomized tests moved from DB 4.
pub fn check_cases<F>(name: &str, cases: u64, property: F)
where
    F: Fn(&mut Choices) -> Result<(), String>,
{
    let config = Config {
        cases,
        ..Config::default()
    };
    check_with(name, config, &WriterSink::stderr(), property);
}

/// Checks `property` with `config`, emitting `prop.failed` to `sink` on failure. Panics with the failure report.
pub fn check_with<F>(name: &str, config: Config, sink: &dyn EventSink, property: F)
where
    F: Fn(&mut Choices) -> Result<(), String>,
{
    if let Err(report) = find_failure(name, config, sink, &property) {
        panic!("{report}");
    }
}

/// The search and shrink behind [`check_with`]; returns the failure report instead of panicking.
pub fn find_failure<F>(
    name: &str,
    config: Config,
    sink: &dyn EventSink,
    property: &F,
) -> Result<(), String>
where
    F: Fn(&mut Choices) -> Result<(), String>,
{
    let cases = env_u64("CROSSDB_PROP_CASES").unwrap_or(config.cases);
    search(name, config, sink, property, |case, _| case < cases).map(|_| ())
}

/// Checks `property` until the cases together cover `inputs` inputs: the property returns how many inputs its case
/// covered (for example the elements of one column chunk). Returns the inputs covered, at least `inputs`.
/// `config.cases` is ignored; a failure is shrunk, emitted and reported as in [`check_with`].
pub fn check_until<F>(
    name: &str,
    config: Config,
    sink: &dyn EventSink,
    inputs: u64,
    property: F,
) -> u64
where
    F: Fn(&mut Choices) -> Result<u64, String>,
{
    match search(name, config, sink, &property, |_, covered| covered < inputs) {
        Ok(covered) => covered,
        Err(report) => panic!("{report}"),
    }
}

/// The base seed a property named `name` runs with: `CROSSDB_PROP_SEED` if set, otherwise a hash of the name.
pub fn seed_of(name: &str) -> u64 {
    env_u64("CROSSDB_PROP_SEED").unwrap_or_else(|| xxh3_64(name.as_bytes(), 0))
}

/// A property's outcome for one case: `Ok` with the inputs it covered.
trait Outcome {
    fn covered(self) -> Result<u64, String>;
}

impl Outcome for Result<(), String> {
    fn covered(self) -> Result<u64, String> {
        self.map(|()| 1)
    }
}

impl Outcome for Result<u64, String> {
    fn covered(self) -> Result<u64, String> {
        self
    }
}

/// Generates cases while `go(cases run, inputs covered)` holds (or replays `CROSSDB_PROP_REPLAY`), then shrinks and
/// reports the first failure. Returns the inputs covered.
fn search<F, R>(
    name: &str,
    config: Config,
    sink: &dyn EventSink,
    property: &F,
    go: impl Fn(u64, u64) -> bool,
) -> Result<u64, String>
where
    F: Fn(&mut Choices) -> R,
    R: Outcome,
{
    let unit = |c: &mut Choices| property(c).covered().map(|_| ());
    let seed = seed_of(name);
    let mut covered = 0u64;

    let failing = if let Ok(hex) = std::env::var("CROSSDB_PROP_REPLAY") {
        let buf = from_hex(&hex).ok_or("CROSSDB_PROP_REPLAY is not a hex string")?;
        let mut c = Choices::replay(&buf);
        match run_case(&unit, &mut c) {
            Ok(()) => return Ok(0),
            Err(_) => Some(("replayed".to_string(), c.consumed().to_vec())),
        }
    } else {
        let mut seeds = SplitMix64::new(seed);
        let mut found = None;
        let mut case = 0u64;
        while go(case, covered) {
            let mut c = Choices::generate(seeds.next_u64(), config.max_len);
            let outcome = match quietly(|| property(&mut c).covered()) {
                Ok(outcome) => outcome,
                Err(panic) => Err(format!("panicked: {panic}")),
            };
            match outcome {
                Ok(n) => covered += n,
                Err(_) => {
                    found = Some((format!("case {case}"), c.consumed().to_vec()));
                    break;
                }
            }
            case += 1;
        }
        found
    };
    let Some((case, failing)) = failing else {
        return Ok(covered);
    };

    let shrunk = shrink(&failing, config.shrink_runs, |c| {
        run_case(&unit, c).is_err()
    });
    let mut last = Choices::replay(&shrunk.buf);
    last.keep_notes();
    let error = run_case(&unit, &mut last).err().unwrap_or_else(|| {
        "the shrunk case passed on its final run: the property is not deterministic".into()
    });

    sink.emit(&Event::PropFailed {
        property: name.to_string(),
        seed,
        shrunk_size: shrunk.buf.len() as u64,
    });
    let mut report = format!(
        "property `{name}` failed ({case}, seed {seed:#x}); shrunk from {} to {} bytes in {} runs
",
        failing.len(),
        shrunk.buf.len(),
        shrunk.runs
    );
    for note in last.notes() {
        report.push_str(&format!(
            "  {note}
"
        ));
    }
    report.push_str(&format!(
        "  error: {error}
"
    ));
    report.push_str(&format!(
        "  replay: CROSSDB_PROP_REPLAY={}
",
        to_hex(&shrunk.buf)
    ));
    Err(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_sys::events::RecordingSink;

    #[test]
    fn a_true_property_passes() {
        check("commutes", |c| {
            let (a, b) = (c.int_in(0, 1000), c.int_in(0, 1000));
            if a + b == b + a {
                Ok(())
            } else {
                Err("no".into())
            }
        });
    }

    #[test]
    fn a_failure_is_shrunk_reported_and_emitted() {
        let sink = RecordingSink::new();
        let property = |c: &mut Choices| {
            let v = c.list(0, 50, 8, |c| c.int_in(0, 10_000));
            c.note(|| format!("v={v:?}"));
            if v.iter().sum::<u64>() > 1000 {
                Err("sum too large".to_string())
            } else {
                Ok(())
            }
        };
        let report = find_failure("sum stays small", Config::default(), &sink, &property)
            .expect_err("the property is false");
        assert!(report.contains("v=[1001]"), "{report}");
        assert!(report.contains("error: sum too large"), "{report}");
        let events = sink.events();
        assert_eq!(events.len(), 1);
        let Event::PropFailed {
            property: p,
            shrunk_size,
            ..
        } = &events[0]
        else {
            panic!("{events:?}");
        };
        assert_eq!(p, "sum stays small");
        let hex = report.split("CROSSDB_PROP_REPLAY=").nth(1).unwrap().trim();
        assert_eq!(*shrunk_size as usize * 2, hex.len());
    }

    #[test]
    fn a_panic_counts_as_a_failure_and_is_silenced_while_searching() {
        let sink = RecordingSink::new();
        let property = |c: &mut Choices| {
            let x = c.int_in(0, 255) as u8;
            assert!(x < 200, "x was {x}");
            Ok(())
        };
        let report = find_failure("x stays small", Config::default(), &sink, &property)
            .expect_err("the property is false");
        assert!(report.contains("panicked: x was 200"), "{report}");
    }

    #[test]
    fn check_until_runs_cases_until_the_inputs_are_covered() {
        let runs = Cell::new(0u64);
        let covered = check_until(
            "chunks",
            Config::default(),
            &RecordingSink::new(),
            1000,
            |c| {
                runs.set(runs.get() + 1);
                Ok(c.int_in(1, 100))
            },
        );
        assert!(covered >= 1000, "{covered}");
        assert!(runs.get() >= 10, "{}", runs.get());
    }

    #[test]
    fn check_until_shrinks_a_failing_chunk() {
        let sink = RecordingSink::new();
        let failure = quietly(|| {
            check_until(
                "no chunk holds 77",
                Config::default(),
                &sink,
                1_000_000,
                |c| {
                    let chunk = c.list(0, 200, 100, |c| c.int_in(0, 255));
                    if chunk.contains(&77) {
                        c.note(|| format!("chunk={chunk:?}"));
                        return Err("77".into());
                    }
                    Ok(chunk.len() as u64)
                },
            )
        })
        .expect_err("some chunk holds 77");
        assert!(failure.contains("chunk=[77]"), "{failure}");
        assert_eq!(sink.events().len(), 1);
    }

    #[test]
    fn hex_round_trips() {
        let b = vec![0u8, 1, 0xAB, 0xFF];
        assert_eq!(from_hex(&to_hex(&b)).unwrap(), b);
        assert!(from_hex("abc").is_none());
        assert!(from_hex("zz").is_none());
    }
}
