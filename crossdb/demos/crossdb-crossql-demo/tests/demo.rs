//! The parts of the DB 167 demo behave as the demo says. Each test runs the whole grammar analysis and corpus, which
//! takes minutes in a debug build, so they are `#[ignore]`d in the normal run; crossdb.yml runs them in release with
//! `--ignored`.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_crossql_demo::Inputs;

fn inputs() -> Inputs {
    Inputs::load(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

#[test]
#[ignore = "minutes in debug; run by CI in release with --ignored"]
fn part_1_everything_passes_and_every_family_has_cases() {
    let i = inputs();
    let (report, cases) = i.pass().unwrap();
    assert!(report.run.checked >= cases);
    let fams = i.families();
    assert_eq!(
        fams.len(),
        15,
        "every family but fixture, which holds setups"
    );
    assert!(i.setups() > 0);
    assert!(fams.values().all(|&n| n > 0));
    assert_eq!(fams.values().sum::<usize>(), cases);
}

#[test]
#[ignore = "minutes in debug; run by CI in release with --ignored"]
fn the_three_breakages_are_caught_by_their_gates() {
    let i = inputs();
    let conflict = i.conflict().unwrap();
    assert!(
        conflict.iter().any(|p| p.contains("SetQuantifier")),
        "{conflict:?}"
    );

    let (corpus, grammar) = i.wrong_code().unwrap();
    assert!(corpus.is_ok(), "check-corpus alone can't tell: {corpus:?}");
    assert!(
        grammar
            .iter()
            .any(|p| p.contains("CQ-LEX-0001 is a lex error, but the query lexes")),
        "{grammar:?}"
    );

    let (_, page, want) = i.out_of_sync().unwrap();
    assert!(
        page.contains("the condition is FALSE or NULL for a row"),
        "{page}"
    );
    assert!(want.contains("a row failed the condition"), "{want}");

    assert!(i.unchanged().is_empty());
}
