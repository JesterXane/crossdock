//! The generated files are current, the Rust one is in rustfmt's layout, and it holds the catalog's values.
#![forbid(unsafe_code)]

use std::path::Path;

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

#[test]
fn the_committed_files_are_current() {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = arch_policygen::run(
        &[
            "check".into(),
            "--root".into(),
            root().display().to_string(),
        ],
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
}

#[test]
fn the_rust_file_is_rustfmt_clean() {
    let status = std::process::Command::new("rustfmt")
        .args(["--check", "--edition", "2024"])
        .arg(root().join(arch_policygen::RUST_PATH))
        .status()
        .expect("rustfmt runs");
    assert!(status.success(), "policies.rs is not in rustfmt's layout");
}

#[test]
fn the_generated_policies_hold_the_approved_values() {
    use arch_resilience::policies::{OUTBOX_PUBLISH, STANDARD, by_name};
    assert_eq!(by_name("standard"), Some(&STANDARD));
    assert_eq!(by_name("outbox-publish"), Some(&OUTBOX_PUBLISH));
    assert_eq!(by_name("missing"), None);
    let b = STANDARD.breaker.unwrap();
    assert_eq!(
        (
            b.minimum_calls,
            b.failure_rate,
            b.slow_call_rate,
            b.slow_call_duration_ms,
            b.open_wait_ms,
            b.half_open_calls
        ),
        (100, 50, 100, 60_000, 60_000, 10)
    );
    assert_eq!(STANDARD.attempt_timeout_ms, Some(1_000));
    assert_eq!(
        STANDARD.bulkhead.map(|b| (b.max_concurrent, b.max_wait_ms)),
        Some((25, 0))
    );
    let r = STANDARD.retry.unwrap();
    assert_eq!(
        (
            r.max_attempts,
            r.initial_backoff_ms,
            r.max_backoff_ms,
            r.multiplier_hundredths
        ),
        (3, 100, 1_000, 200)
    );
    assert_eq!(
        STANDARD
            .budget
            .map(|b| (b.percent, b.min_per_second, b.window_seconds)),
        Some((10, 10, 10))
    );
    assert!(OUTBOX_PUBLISH.retry.is_none() && OUTBOX_PUBLISH.budget.is_none());
    assert_eq!(OUTBOX_PUBLISH.breaker, STANDARD.breaker);
    assert_eq!(OUTBOX_PUBLISH.bulkhead, STANDARD.bulkhead);
}
