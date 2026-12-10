//! The harness's own suite (DB 9, JAM-736; proof decision 18): what timing costs, against its hardware limit.
//!
//! - `clock read pair` (the limit): two back-to-back reads of the chosen clock, timed alone. Nothing the harness
//!   does around a sample can cost less.
//! - `timed empty batch`: one throughput round's own work with nothing in it: two clock reads around a call of an
//!   empty body through the same boxed closure the runner uses.
//!
//! Both are throughput benchmarks of one operation each, so the runner's own overhead subtraction applies to them
//! like to any other benchmark; the comparison of interest is their difference.

use std::hint::black_box;

use crate::harness::clock;
use crate::harness::runner::{Benchmark, Suite};

pub fn suite() -> Suite {
    let (c, _) = clock::choose(std::time::Duration::from_millis(10));
    let mut body: Box<dyn FnMut(u64)> = Box::new(|n| {
        black_box(n);
    });
    Suite {
        name: "harness",
        benchmarks: vec![
            Benchmark::throughput("clock read pair", 1, 0, move |n| {
                for _ in 0..n {
                    let a = c.now();
                    let b = c.now();
                    black_box(c.nanos(a, b));
                }
            })
            .as_limit(),
            Benchmark::throughput("timed empty batch", 1, 0, move |n| {
                for _ in 0..n {
                    let a = c.now();
                    body(0);
                    let b = c.now();
                    black_box(c.nanos(a, b));
                }
            })
            .bounded_by("clock read pair"),
        ],
    }
}
