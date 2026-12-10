//! Part 2 of the demo on the fixture files in `tests/fixtures/`. Their numbers are invented (the run file's
//! machine and ID say so); they exist to test the tables, the verdict and the TSV, not to report anything.
#![forbid(unsafe_code)]

use crossdb_bench::mvcc::Design;
use crossdb_bench_format::RunFile;
use crossdb_mvcc_spike_demo::{DECISION_GROUP, Verdict, groups, parse_log, peak_tsv, rows, rule18};

fn fixture() -> (RunFile, Vec<crossdb_mvcc_spike_demo::LogLine>) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let run =
        RunFile::parse(&std::fs::read_to_string(dir.join("FIXTURE-run.txt")).unwrap()).unwrap();
    assert!(run.machine.cpu_model.starts_with("FIXTURE"));
    let log = parse_log(&std::fs::read_to_string(dir.join("FIXTURE-bench.log")).unwrap()).unwrap();
    (run, log)
}

#[test]
fn the_log_lines_are_read_wherever_they_start() {
    let (_, log) = fixture();
    assert_eq!(log.len(), 15);
    let capped = &log[0];
    assert_eq!(capped.name, "YCSB-A 10M 5w+reader hyper-no-epo");
    assert_eq!(capped.capped_after_s, Some(41.2));
    assert_eq!(capped.peak_bytes, Some(32_000_000_123));
    assert!(
        log.iter()
            .any(|l| l.name.ends_with("postgresql") && l.peak_bytes.is_none())
    );
}

#[test]
fn rows_join_the_run_and_the_log() {
    let (run, log) = fixture();
    let rows = rows(&run, &log);
    assert_eq!(groups(&rows), [DECISION_GROUP, "YCSB-A 1M 2w+reader"]);
    let proven = rows
        .iter()
        .find(|r| r.group == DECISION_GROUP && r.design == "hyper-steam")
        .unwrap();
    let t = proven.tps.unwrap();
    // 1000 ns per transaction, interval [990, 1012] ns: one million per second, interval swapped.
    assert!((t.median - 1e6).abs() < 1e-6);
    assert!((t.low - 1e9 / 1012.0).abs() < 1e-6 && (t.high - 1e9 / 990.0).abs() < 1e-6);
    assert_eq!(proven.old_read_p99_ns, Some(900.0));
    assert_eq!(proven.peak_bytes, Some(410_000_000));
    assert_eq!(proven.aborts, Some(2380));
    let no_epo = rows.iter().find(|r| r.design == "hyper-no-epo").unwrap();
    assert!(no_epo.tps.is_none());
    assert!(no_epo.refused.as_deref().unwrap().contains("32 GB"));
    assert!(
        rows.iter()
            .any(|r| r.limit && r.design == "single-version ceiling")
    );
}

#[test]
fn rule_18_needs_both_the_margin_and_separated_intervals() {
    let (run, log) = fixture();
    let rows = rows(&run, &log);
    let v = rule18(&rows, DECISION_GROUP).unwrap();
    // copy-on-pin: 4.2% faster with separated intervals, below the margin.
    assert!(
        matches!(&v[0], (Design::CopyOnPin, Verdict::NotRecommended { why, .. }) if why.contains("margin") && !why.contains("overlap"))
    );
    // in-row: 17.6% faster, intervals separated.
    assert!(
        matches!(&v[1], (Design::InRow, Verdict::Recommended { gain }) if (gain - (1000.0 / 850.0 - 1.0)).abs() < 1e-9)
    );
    // version arrays: 10.5% faster, but its interval reaches into the proven design's.
    assert!(
        matches!(&v[2], (Design::Arrays, Verdict::NotRecommended { why, .. }) if why == "the 99% intervals overlap")
    );
    // The 1M cell has no copy-on-pin result.
    let small = rule18(&rows, "YCSB-A 1M 2w+reader").unwrap();
    assert!(matches!(&small[0].1, Verdict::NotMeasured { why } if why == "not in this run"));
    assert!(rule18(&rows, "YCSB-A 100K 1w+reader").is_err());
}

#[test]
fn the_tsv_is_what_termrecord_chart_values_reads() {
    let (run, log) = fixture();
    let tsv = peak_tsv(&rows(&run, &log), DECISION_GROUP);
    assert_eq!(
        tsv,
        "# peak version-store bytes, YCSB-A 10M 5w+reader\nhyper-steam\t410000000\nhyper-no-epo\t32000000123\n\
         copy-on-pin\t120000000\nin-row-slot\t380000000\nversion-arrays\t305000000\npostgresql\t-\nsqlserver-disk\t-\n"
    );
}
