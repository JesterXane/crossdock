//! Each oracle passes on the tiny engine with every bug off, and finds the bug planted for it (decision U).
#![forbid(unsafe_code)]

use crossdb_fuzz::Choices;
use crossdb_fuzz::prop::Config;
use crossdb_logic::oracle::{self, Failure};
use crossdb_logic::tiny::{Bugs, Tiny};
use crossdb_sys::events::{Event, NoopSink, RecordingSink};

type OracleFn = fn(&mut Tiny, &mut Choices) -> Result<(), Failure>;

fn tlp(e: &mut Tiny, c: &mut Choices) -> Result<(), Failure> {
    oracle::tlp(e, c)
}
fn norec(e: &mut Tiny, c: &mut Choices) -> Result<(), Failure> {
    oracle::norec(e, c)
}
fn pqs(e: &mut Tiny, c: &mut Choices) -> Result<(), Failure> {
    oracle::pqs(e, c)
}

fn run(
    name: &str,
    bugs: Bugs,
    cases: u64,
    f: OracleFn,
    sink: &dyn crossdb_sys::events::EventSink,
) -> Result<(), String> {
    let config = Config {
        cases,
        ..Config::default()
    };
    oracle::check(name, config, sink, |c| {
        let mut engine = Tiny::new(bugs);
        f(&mut engine, c)
    })
}

/// Cases for the clean runs: fewer under Miri.
fn clean_cases() -> u64 {
    if cfg!(miri) { 4 } else { 2_000 }
}

#[test]
fn every_oracle_passes_on_the_correct_engine() {
    for (name, f) in [("tlp", tlp as OracleFn), ("norec", norec), ("pqs", pqs)] {
        if let Err(report) = run(
            &format!("logic.clean.{name}"),
            Bugs::NONE,
            clean_cases(),
            f,
            &NoopSink,
        ) {
            panic!("{name} reported a mismatch on the correct engine:\n{report}");
        }
    }
}

fn finds(name: &str, bugs: Bugs, f: OracleFn, oracle_name: &str) {
    let sink = RecordingSink::new();
    let report = run(name, bugs, 20_000, f, &sink).expect_err("the planted bug was not found");
    assert!(
        report.contains(&format!("{oracle_name} mismatch on tiny")),
        "{report}"
    );
    let events = sink.events();
    assert!(
        events.iter().any(|e| matches!(e, Event::LogicMismatch { oracle, engine, .. } if *oracle == oracle_name && engine == "tiny")),
        "no logic.mismatch event: {events:?}"
    );
}

#[test]
#[cfg_attr(miri, ignore = "searches thousands of cases")]
fn tlp_finds_not_unknown_is_true() {
    finds(
        "logic.bug.tlp",
        Bugs {
            not_null_true: true,
            ..Bugs::NONE
        },
        tlp,
        "tlp",
    );
}

#[test]
#[cfg_attr(miri, ignore = "searches thousands of cases")]
fn norec_finds_the_equality_fast_path() {
    finds(
        "logic.bug.norec",
        Bugs {
            eq_fast_path: true,
            ..Bugs::NONE
        },
        norec,
        "norec",
    );
}

#[test]
#[cfg_attr(miri, ignore = "searches thousands of cases")]
fn pqs_finds_coalesce_skipping_zero() {
    finds(
        "logic.bug.pqs",
        Bugs {
            coalesce_skips_zero: true,
            ..Bugs::NONE
        },
        pqs,
        "pqs",
    );
}
