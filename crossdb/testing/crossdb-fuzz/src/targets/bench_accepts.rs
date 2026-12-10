//! `bench-accepts`: a machine class's ledger of accepted regressions, version 1, from `crossdb-bench-format` (DB 9,
//! JAM-736; wiki CrossDB-Bench-Result-Format, "Accepts ledger (bench-accepts/1)"). Added in DB 6 (JAM-733), which
//! makes every registered format name a target that exists (approved 2026-12-09).
//!
//! [`Accepts::parse`] must reject or accept every input without panicking. An accepted ledger must write back
//! ([`Accepts::write`]) to text that parses to the same ledger, and writing that ledger again gives the same text.
//!
//! The format is text, so there is no byte layout: the dictionary holds its line type and field names, and the
//! golden files are the seeds.

use crossdb_bench_format::Accepts;
use crossdb_fuzz::target::Target;

/// The target.
pub const TARGET: Target = Target {
    name: "bench-accepts",
    run,
    dictionary: DICTIONARY,
    layout: None,
    seeds,
    max_len: 16 * 1024,
};

/// The header, the line type, its field names and the words the format gives meaning to.
pub const DICTIONARY: &[&[u8]] = &[
    b"crossdb-bench-accepts 1\n",
    b"\naccept ",
    b" run=",
    b" name=",
    b" ticket=",
    b" decision=",
    b"accepted",
    b"not-a-regression",
    b"JAM-",
    b"none",
    b"\\\"",
];

/// The golden files of version 1 (rule 14), used as seeds.
pub const GOLDEN: [&[u8]; 2] = [
    include_bytes!("../../../crossdb-bench-format/golden/bench-accepts/v1/empty.txt"),
    include_bytes!("../../../crossdb-bench-format/golden/bench-accepts/v1/entries.txt"),
];

fn seeds() -> Vec<Vec<u8>> {
    GOLDEN.iter().map(|g| g.to_vec()).collect()
}

fn run(d: &[u8]) {
    let Ok(text) = std::str::from_utf8(d) else {
        return;
    };
    let Ok(ledger) = Accepts::parse(text) else {
        return;
    };
    let written = ledger.write();
    let again = Accepts::parse(&written)
        .unwrap_or_else(|e| panic!("an accepted ledger writes text its parser rejects: {e}"));
    assert_eq!(again, ledger, "an accepted ledger does not round-trip");
    assert_eq!(again.write(), written, "writing a ledger is not stable");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seeds_are_accepted_and_round_trip() {
        for g in GOLDEN {
            let text = std::str::from_utf8(g).unwrap();
            assert!(Accepts::parse(text).is_ok());
            run(g);
        }
    }

    #[test]
    fn rejected_and_non_utf8_inputs_pass() {
        for d in [
            &b""[..],
            b"\xff",
            b"crossdb-bench-accepts 9\n",
            b"crossdb-bench-accepts 1\naccept run=",
        ] {
            run(d);
        }
    }
}
