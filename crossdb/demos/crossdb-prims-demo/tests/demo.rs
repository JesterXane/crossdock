//! The demo's steps, on small inputs.
#![forbid(unsafe_code)]

use std::time::Duration;

use crossdb_prims_demo::{check_vectors, epoch_run, splitmix_bytes, throughput};

#[test]
#[cfg_attr(
    miri,
    ignore = "3508 vectors, some of them megabytes, are too slow under Miri; the crate's own tests cover them"
)]
fn the_committed_vectors_all_match() {
    let text = include_str!("../../../vectors/hashes-v1.txt");
    let r = check_vectors(text).unwrap();
    assert_eq!(
        r.keys().map(String::as_str).collect::<Vec<_>>(),
        ["crc32c", "leb128", "xxh3-128", "xxh3-64", "xxh64"]
    );
    assert!(r.values().all(|v| v.failed.is_empty() && v.passed > 0));
    assert_eq!(r.values().map(|v| v.passed).sum::<usize>(), 3508);
}

#[test]
fn a_wrong_line_is_reported() {
    let r = check_vectors("xxh64 0000000000000000 sm:3 0000000000000000\n").unwrap();
    assert_eq!(r["xxh64"].failed.len(), 1);
    assert!(check_vectors("md5 0 sm:1 00").is_err());
    assert_eq!(splitmix_bytes(3).len(), 3);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "a timing loop; under Miri only the scalar tier exists and the crate's tests cover it"
)]
fn throughput_covers_every_kernel_on_every_tier() {
    let t = throughput(4096, Duration::from_millis(1));
    for tier in crossdb_prims::simd::Tier::available() {
        assert!(t.iter().filter(|x| x.tier == tier).count() >= 8, "{tier}");
    }
    assert!(t.iter().all(|x| x.elements > 0.0));
}

#[test]
fn the_epoch_run_frees_every_node_once() {
    let rounds = if cfg!(miri) { 50 } else { 2_000 };
    let r = epoch_run(2, 2, rounds);
    assert_eq!(r.dropped_total, r.swaps + 1);
    assert_eq!(r.reads, 2 * rounds);
    assert_eq!(r.stats.retired, r.swaps);
}
