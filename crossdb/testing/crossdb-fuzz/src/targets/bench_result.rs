//! `bench-result`: the benchmark harness's run file, version 1, from `crossdb-bench-format` (DB 9, JAM-736; wiki
//! CrossDB-Bench-Result-Format, "Run file (bench-result/1)"). Added in DB 6 (JAM-733), which makes every registered
//! format name a target that exists (approved 2026-12-09).
//!
//! [`RunFile::parse`] must reject or accept every input without panicking. An accepted file must write back
//! ([`RunFile::write`]) to text that parses to the same run, and writing that run again gives the same text.
//!
//! The format is text, so there is no byte layout: the dictionary holds its line types and field names, and the
//! golden files are the seeds.

use crossdb_bench_format::RunFile;
use crossdb_fuzz::target::Target;

/// The target.
pub const TARGET: Target = Target {
    name: "bench-result",
    run,
    dictionary: DICTIONARY,
    layout: None,
    seeds,
    max_len: 64 * 1024,
};

/// The header, line types, field names and the words the format gives meaning to.
pub const DICTIONARY: &[&[u8]] = &[
    b"crossdb-bench-result 1\n",
    b"\nrun ",
    b"\nmachine ",
    b"\nstate ",
    b"\nclock ",
    b"\nbench ",
    b"\nsamples ",
    b"\nverdict ",
    b"\ngate ",
    b" id=",
    b" commit=",
    b" date=",
    b" unix_s=",
    b" seed=",
    b" rounds=",
    b" round_us=",
    b" overhead_ns=",
    b" plant=",
    b" suites=",
    b" class=",
    b" name=",
    b" kind=",
    b" role=",
    b" bounded_by=",
    b" median_ns=",
    b" median_low=",
    b" median_high=",
    b" p99_ns=",
    b" values=",
    b" result=",
    b" when=",
    b" usable=",
    b"none",
    b"\"none\"",
    b"true",
    b"false",
    b"throughput",
    b"latency",
    b"limit",
    b"measure",
    b"\\\"",
    b"1e308",
    b"-0",
];

/// The golden files of version 1 (rule 14), used as seeds.
pub const GOLDEN: [&[u8]; 2] = [
    include_bytes!("../../../crossdb-bench-format/golden/bench-result/v1/full.txt"),
    include_bytes!("../../../crossdb-bench-format/golden/bench-result/v1/minimal.txt"),
];

fn seeds() -> Vec<Vec<u8>> {
    GOLDEN.iter().map(|g| g.to_vec()).collect()
}

fn run(d: &[u8]) {
    let Ok(text) = std::str::from_utf8(d) else {
        return;
    };
    let Ok(file) = RunFile::parse(text) else {
        return;
    };
    let written = file.write();
    let again = RunFile::parse(&written)
        .unwrap_or_else(|e| panic!("an accepted run file writes text its parser rejects: {e}"));
    assert_eq!(again, file, "an accepted run file does not round-trip");
    assert_eq!(again.write(), written, "writing a run file is not stable");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_seeds_are_accepted_and_round_trip() {
        for g in GOLDEN {
            let text = std::str::from_utf8(g).unwrap();
            assert!(RunFile::parse(text).is_ok());
            run(g);
        }
    }

    #[test]
    fn rejected_and_non_utf8_inputs_pass() {
        for d in [
            &b""[..],
            b"\xff\xfe",
            b"crossdb-bench-result 2\n",
            b"crossdb-bench-result 1\nbench name=\"x",
        ] {
            run(d);
        }
    }
}
