//! DB 3's 4 KiB direct random read as a macro benchmark (`crate::randread::RandReadDriver`): 1 GiB file, 32 reads
//! in flight on one pinned core, 5 s warm-up and 30 s measured per phase; a closed loop for the peak, then open
//! loops at 50% and 90% of it (decisions 14 and 30).

use std::path::PathBuf;
use std::time::Duration;

use crate::gate::PairedGate;
use crate::harness::driver::{MacroBenchmark, OPEN_FRACTIONS};
use crate::harness::runner::{Benchmark, Suite};
use crate::randread::RandReadDriver;

/// The paired fio gate (`crate::gate`, decision 32), added to this suite by `crossdb-bench run --fio <path>`.
pub fn gate(fio: PathBuf) -> Benchmark {
    Benchmark::composite("paired fio gate", 1, 4096, PairedGate::new(fio))
}

pub fn suite() -> Suite {
    let driver = RandReadDriver::new();
    let workload = driver.workload(1);
    Suite {
        name: "randread",
        benchmarks: vec![Benchmark::macro_bench(MacroBenchmark {
            name: "4KiB direct random read".into(),
            elements: 1,
            bytes: 4096,
            driver: Box::new(driver),
            workload,
            in_flight: 32,
            warmup: Duration::from_secs(5),
            duration: Duration::from_secs(30),
            open_fractions: OPEN_FRACTIONS.to_vec(),
        })],
    }
}
