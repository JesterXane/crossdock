//! The DB 10 page header check (`crate::format`): each check case against the CRC32C of the same bytes at the
//! same page size, its limit. Names are `<case> [<crc tier>, <page size>]`, for example
//! `check + match [hw, 4KiB]`.

use crate::format;
use crate::harness::runner::Suite;
use crate::prims::Case;

/// A format case's name in the suite.
pub fn name(case: &str, tier: &str, size: &str) -> String {
    format!("{case} [{tier}, {size}]")
}

pub fn suite() -> Suite {
    let benchmarks = format::cases()
        .into_iter()
        .map(|c: Case| {
            let full = name(&c.name, c.tier, c.size);
            let limit = c.name == "crc32c only";
            let bound = (!limit && c.size != "-").then(|| name("crc32c only", c.tier, c.size));
            let b = c.into_named_benchmark(full);
            match bound {
                _ if limit => b.as_limit(),
                Some(l) => b.bounded_by(l),
                None => b,
            }
        })
        .collect();
    Suite {
        name: "format",
        benchmarks,
    }
}
