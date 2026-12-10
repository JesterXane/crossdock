//! Self-test targets: one per crash kind that a panic does not cover, for the supervisor's own tests (DB 6, JAM-733).
//! Each misbehaves only on an input that starts with `!`, and `list` hides them (`crossdb_fuzz::cli::HIDDEN_PREFIX`).

use crossdb_fuzz::target::{Target, no_seeds};

const fn target(name: &'static str, run: fn(&[u8])) -> Target {
    Target {
        name,
        run,
        dictionary: &[],
        layout: None,
        seeds: no_seeds,
        max_len: 64,
    }
}

/// Never returns.
pub const HANG: Target = target("selftest-hang", |d| {
    if d.first() == Some(&b'!') {
        loop {
            std::hint::spin_loop();
        }
    }
});

/// Allocates 256 MiB, past any test's heap limit.
pub const OOM: Target = target("selftest-oom", |d| {
    if d.first() == Some(&b'!') {
        let v: Vec<u8> = Vec::with_capacity(256 << 20);
        std::hint::black_box(v);
    }
});

/// Aborts the process.
pub const ABORT: Target = target("selftest-abort", |d| {
    if d.first() == Some(&b'!') {
        std::process::abort();
    }
});
