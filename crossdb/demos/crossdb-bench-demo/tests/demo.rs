//! The DB 9 demo's parts behave as the demo says. Timing isn't asserted here (the agreement depends on the
//! machine); the planted run's verdict is, with the harness's quick settings.
#![forbid(unsafe_code)]

use crossdb_bench::harness::runner::Config;
use crossdb_bench_demo::{PLANT, PLANTED, agreement, machine, run, tally};

#[test]
fn part_1_names_a_class_and_both_clocks() {
    let (fp, clocks) = machine();
    assert!(!fp.class().is_empty());
    assert!(clocks.instant.kv().contains("clock="));
    assert!(clocks.counter.kv().contains("clock="));
}

#[test]
fn parts_2_and_3_store_five_runs_and_judge_the_last_against_a_baseline() {
    let dir = std::env::temp_dir().join(format!("crossdb-bench-demo-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cfg = Config::quick();
    let first = run(&dir, &cfg, 0.0, None).unwrap();
    let second = run(&dir, &cfg, 0.0, Some(first.file.run.unix_s)).unwrap();
    let rows = agreement(&first.file, &second.file);
    assert!(rows.iter().any(|r| r.name == PLANTED));
    assert!(rows.iter().all(|r| r.first_ns > 0.0 && r.second_ns > 0.0));
    let mut last = second.file.run.unix_s;
    for _ in 0..2 {
        last = run(&dir, &cfg, 0.0, Some(last)).unwrap().file.run.unix_s;
    }
    let planted = run(&dir, &cfg, PLANT, Some(last)).unwrap();

    let class = dir.join(&planted.file.machine.class);
    assert_eq!(std::fs::read_dir(&class).unwrap().count(), 5);
    let b = planted.file.bench(PLANTED).unwrap();
    assert!((b.planted - PLANT).abs() < 1e-12);
    // Every benchmark got a verdict; with fewer than 3 quiet earlier runs that is no-baseline or noisy.
    let total: usize = tally(&planted.file).iter().map(|(_, n)| n).sum();
    assert_eq!(total, planted.file.benches.len());
    std::fs::remove_dir_all(&dir).unwrap();
}
