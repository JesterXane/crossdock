//! The demo's scenes behave as the demo says. Scene 1 (Linux-only coverage fuzzing) is checked through its output
//! parser here and end to end when the demo is recorded.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_fuzz_demo::{parse_run, shrink_a_property, tlp_catches_a_logic_bug};

#[test]
fn the_property_shrinks_to_two_to_the_63() {
    let report = shrink_a_property();
    assert!(
        report.contains("values = [9223372036854775808]"),
        "{report}"
    );
    assert!(
        report.contains("9223372036854775808 encodes to 10 bytes"),
        "{report}"
    );
}

#[test]
#[cfg_attr(miri, ignore = "searches thousands of cases")]
fn tlp_catches_the_planted_bug() {
    let report = tlp_catches_a_logic_bug();
    assert!(report.contains("tlp mismatch on tiny"), "{report}");
}

#[test]
fn a_run_is_parsed() {
    let out = "crossdb-fuzz: target=planted execs=150812\n\
               crossdb-fuzz: crash kind=panic at=testing/crossdb-fuzz/src/targets/planted.rs:80:27 input=113 bytes shrunk=63 bytes saved=/w/regressions/planted/85af35b5af3868fa\n";
    let r = parse_run(out, 0);
    assert_eq!(r.execs, Some(150_812));
    let c = r.crash.unwrap();
    assert_eq!(c.kind, "panic");
    assert_eq!(c.at, "testing/crossdb-fuzz/src/targets/planted.rs:80:27");
    assert_eq!((c.input, c.shrunk), (113, 63));
    assert_eq!(
        c.saved,
        PathBuf::from("/w/regressions/planted/85af35b5af3868fa")
    );
    let none = parse_run("crossdb-fuzz: target=planted execs=9\n", 0);
    assert_eq!((none.execs, none.crash), (Some(9), None));
}
