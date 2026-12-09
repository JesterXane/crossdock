//! YCSB workload A on the MVCC spike's version stores (JAM-954, rule 18), as one composite benchmark per cell.
//!
//! **Workload** (spike decisions 8 and 13): YCSB core workload A, `readproportion=0.5`, `updateproportion=0.5`,
//! `requestdistribution=zipfian` (YCSB's scrambled Zipfian, [`Keys::ScrambledZipfian`]), 10 fields of 100 bytes;
//! a read fetches every field, an update writes one field chosen uniformly (YCSB's `writeallfields=false`). Each
//! operation is one transaction. A transaction that hits a write conflict is aborted and run again on the same key
//! until it commits (user decision, 2026-12-09); its latency includes the retries and the aborts are counted.
//!
//! **Threads** (decisions 3 and 13, as amended 2026-12-09): `writers` threads, each pinned to its own physical
//! P-core, and, when the cell has one, the long reader on one more P-core: a read-only transaction opened before
//! the writers start and kept open for the whole run, issuing point reads at its snapshot with the same key
//! distribution.
//!
//! **Runs** (decision 14): each run builds a fresh table, warms up until DB 9's steady-state rule holds, and
//! measures for the cell's duration. The throughput result has one sample per run (nanoseconds per committed
//! transaction), so its 99% interval is across runs, as rule 18 asks. The long reader's point-read latencies are a
//! seeded reservoir per run, pooled. The peak version-store size of each run (sampled every 10 ms) and the abort
//! count are printed as `bench:` lines, because bench-result/1 holds times only.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crossdb_mvcc_spike::arrays::Arrays;
use crossdb_mvcc_spike::hyper::Hyper;
use crossdb_mvcc_spike::inrow::InRow;
use crossdb_mvcc_spike::single::Single;
use crossdb_mvcc_spike::{Config, Schema, TxnError, VersionStore};
use crossdb_prims::rng::Xoshiro256StarStar;

use crate::harness::driver::{Keys, MacroRun, Plan, Recorder, Shape, Workload, summarize};
use crate::harness::runner::{Kind, Measured, Role};

/// The designs a cell can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Design {
    /// HyPer plus Steam: the proven design.
    Proven,
    /// HyPer's collection without Steam's eager pruning: the demo's ablation.
    NoEpo,
    /// Candidate: copy-on-pin for long readers.
    CopyOnPin,
    /// Candidate: an in-row version slot.
    InRow,
    /// Candidate: contiguous per-row version arrays.
    Arrays,
    /// The single-version ceiling (a limit, not snapshot isolation).
    Single,
    /// Rival: PostgreSQL, an UNLOGGED table, REPEATABLE READ ([`crate::mvcc_rivals`]).
    Postgres,
    /// Rival: SQL Server, a disk-based table, SNAPSHOT isolation, delayed durability forced.
    SqlServerDisk,
    /// Rival: SQL Server In-Memory OLTP, a SCHEMA_ONLY memory-optimized table and natively compiled procedures.
    SqlServerInMemory,
    /// Rival: DuckDB in-process, an in-memory database.
    DuckDb,
}

impl Design {
    pub const CANDIDATES: [Design; 5] = [
        Design::Proven,
        Design::NoEpo,
        Design::CopyOnPin,
        Design::InRow,
        Design::Arrays,
    ];

    /// The rival products (user decisions 2026-12-09, Q4 to Q9): context only, no "faster than" claim.
    pub const RIVALS: [Design; 4] = [
        Design::Postgres,
        Design::SqlServerDisk,
        Design::SqlServerInMemory,
        Design::DuckDb,
    ];

    pub fn is_rival(self) -> bool {
        Design::RIVALS.contains(&self)
    }

    pub fn label(self) -> &'static str {
        match self {
            Design::Proven => "hyper-steam",
            Design::NoEpo => "hyper-no-epo",
            Design::CopyOnPin => "copy-on-pin",
            Design::InRow => "in-row-slot",
            Design::Arrays => "version-arrays",
            Design::Single => "single-version ceiling",
            Design::Postgres => "postgresql",
            Design::SqlServerDisk => "sqlserver-disk",
            Design::SqlServerInMemory => "sqlserver-inmemory",
            Design::DuckDb => "duckdb",
        }
    }
}

/// When a copy-on-pin reader pins itself (user decision, 2026-12-09).
pub const PIN_AFTER: Duration = Duration::from_millis(10);

/// The most version memory (versions plus copy-on-pin side maps) a run may hold (user decision, 2026-12-09). With
/// the long reader open, designs that free memory only when transactions are released grow for the whole run; a
/// run that passes the cap stops, and its cell is recorded as refused, so paging never distorts a result.
pub const MEMORY_CAP: u64 = 32_000_000_000;

/// One cell of the spike's matrix, for one design.
#[derive(Debug, Clone)]
pub struct Cell {
    pub design: Design,
    pub records: u64,
    pub writers: usize,
    pub long_reader: bool,
    pub runs: usize,
    pub warmup: Duration,
    pub duration: Duration,
}

impl Cell {
    /// The cell's name, without the design: `YCSB-A 10M 5w+reader`.
    pub fn group(&self) -> String {
        format!(
            "YCSB-A {} {}w{}",
            count(self.records),
            self.writers,
            if self.long_reader { "+reader" } else { "" }
        )
    }

    /// The throughput result's name.
    pub fn name(&self) -> String {
        format!("{} {}", self.group(), self.design.label())
    }

    fn workload(&self, seed: u64) -> Workload {
        Workload {
            mix: vec![("read", 50), ("update", 50)],
            keys: Keys::ScrambledZipfian { n: self.records },
            seed,
        }
    }
}

/// `100K`, `1M`, `10M`.
pub fn count(n: u64) -> String {
    match n {
        n if n >= 1_000_000 && n % 1_000_000 == 0 => format!("{}M", n / 1_000_000),
        n if n >= 1_000 && n % 1_000 == 0 => format!("{}K", n / 1_000),
        n => n.to_string(),
    }
}

/// The CPUs to pin to: one per physical P-core, writers first and the long reader last.
///
/// Stand-in until crossdb-sys detects P-cores (requested from its owner, 2026-12-09): the comma-separated
/// logical CPU indices in `CROSSDB_PCORES`.
pub fn performance_cores() -> io::Result<Vec<usize>> {
    let v = std::env::var("CROSSDB_PCORES").map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "set CROSSDB_PCORES to one logical CPU per physical P-core, comma-separated",
        )
    })?;
    v.split(',')
        .map(|s| {
            s.trim()
                .parse::<usize>()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
        })
        .collect()
}

/// What [`Cell`]'s driver runs: a version store of the spike, or a rival product ([`crate::mvcc_rivals`]).
pub trait Driven: Send + Sync {
    type Txn: Send;

    fn schema(&self) -> &Schema;

    /// Starts a transaction on `worker` (writers `0..writers`; the long reader, when there is one, is `writers`).
    fn begin(&self, worker: usize) -> io::Result<Self::Txn>;

    /// Reads every field of `row` into `out`.
    fn read(&self, txn: &mut Self::Txn, row: u64, out: &mut [u8]) -> Result<(), OpError>;

    /// Overwrites one field of `row`.
    fn update(
        &self,
        txn: &mut Self::Txn,
        row: u64,
        field: usize,
        value: &[u8],
    ) -> Result<(), OpError>;

    fn commit(&self, txn: Self::Txn) -> io::Result<()>;

    fn abort(&self, txn: Self::Txn) -> io::Result<()>;

    /// Version memory (versions plus copy-on-pin side maps) now, or `None` when it is not measured.
    fn version_bytes(&self) -> Option<u64>;
}

/// Why an operation failed.
#[derive(Debug)]
pub enum OpError {
    /// A write conflict: the transaction is aborted and run again on the same key.
    Conflict,
    /// Anything else ends the run.
    Fatal(io::Error),
}

impl OpError {
    pub fn into_io(self) -> io::Error {
        match self {
            OpError::Conflict => io::Error::other("unexpected write conflict"),
            OpError::Fatal(e) => e,
        }
    }
}

/// A spike version store as a [`Driven`].
pub struct Store<S>(pub S);

impl<S: VersionStore> Driven for Store<S> {
    type Txn = S::Txn;

    fn schema(&self) -> &Schema {
        self.0.schema()
    }

    fn begin(&self, worker: usize) -> io::Result<S::Txn> {
        Ok(self.0.begin(worker))
    }

    fn read(&self, txn: &mut S::Txn, row: u64, out: &mut [u8]) -> Result<(), OpError> {
        self.0.read(txn, row, out).map_err(op_error)
    }

    fn update(
        &self,
        txn: &mut S::Txn,
        row: u64,
        field: usize,
        value: &[u8],
    ) -> Result<(), OpError> {
        self.0.update(txn, row, field, value).map_err(op_error)
    }

    fn commit(&self, txn: S::Txn) -> io::Result<()> {
        self.0.commit(txn);
        Ok(())
    }

    fn abort(&self, txn: S::Txn) -> io::Result<()> {
        self.0.abort(txn);
        Ok(())
    }

    fn version_bytes(&self) -> Option<u64> {
        let st = self.0.stats();
        Some(st.version_bytes + st.pinned_bytes)
    }
}

fn op_error(e: TxnError) -> OpError {
    match e {
        TxnError::WriteConflict => OpError::Conflict,
        e => OpError::Fatal(io::Error::other(e)),
    }
}

/// What one run measured.
struct RunOut {
    committed: u64,
    aborts: u64,
    steady: bool,
    warmup: Duration,
    reader: Vec<f64>,
    /// `None` for the rivals, whose version memory is not measured.
    peak_bytes: Option<u64>,
    /// When the run passed [`MEMORY_CAP`], from its start.
    capped_at: Option<Duration>,
}

impl MacroRun for Cell {
    fn run_all(
        &mut self,
        suite: &str,
        seed: u64,
        plant: f64,
        warmup: Option<Duration>,
        duration: Option<Duration>,
    ) -> io::Result<Vec<Measured>> {
        let quick = warmup.is_some() || duration.is_some();
        let warmup = warmup.unwrap_or(self.warmup);
        let duration = duration.unwrap_or(self.duration);
        let runs = if quick { self.runs.min(2) } else { self.runs };
        if let Err(why) = crate::mvcc_rivals::available(self.design) {
            return Ok(refused(suite, self, why));
        }
        let cores = performance_cores()?;
        let threads = self.writers + usize::from(self.long_reader);
        if cores.len() < threads {
            return Ok(refused(
                suite,
                self,
                format!("needs {threads} P-cores, the machine has {}", cores.len()),
            ));
        }
        let mut per_txn = Vec::with_capacity(runs);
        let (mut committed, mut steady, mut reader, mut warm) =
            (0, true, Vec::new(), Duration::ZERO);
        for r in 0..runs {
            let run_seed = seed ^ (r as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let out = self.run_once(run_seed, plant, warmup, duration, &cores)?;
            if let Some(at) = out.capped_at {
                println!(
                    "bench: group=mvcc name=\"{}\" run={r} capped_after_s={:.1} peak_version_bytes={}",
                    self.name(),
                    at.as_secs_f64(),
                    out.peak_bytes.unwrap_or(0)
                );
                return Ok(refused(
                    suite,
                    self,
                    format!(
                        "version memory passed {} GB after {:.1} s of run {r}",
                        MEMORY_CAP / 1_000_000_000,
                        at.as_secs_f64()
                    ),
                ));
            }
            per_txn.push(duration.as_nanos() as f64 / out.committed.max(1) as f64);
            committed += out.committed;
            steady &= out.steady;
            warm = warm.max(out.warmup);
            reader.extend(out.reader);
            println!(
                "bench: group=mvcc name=\"{}\" run={r} committed={} aborts={} peak_version_bytes={}",
                self.name(),
                out.committed,
                out.aborts,
                match out.peak_bytes {
                    Some(b) => b.to_string(),
                    None => "not-measured".to_string(),
                }
            );
        }
        let shape = Shape {
            suite,
            elements: 1,
            bytes: 0,
            warmup,
            planted: plant,
        };
        let mut tput = summarize(
            &shape,
            self.name(),
            Kind::Throughput,
            per_txn,
            committed,
            steady,
        );
        tput.warmup = warm;
        if self.design == Design::Single {
            tput.role = Role::Limit;
        } else if self.design.is_rival() {
            // Context: a full engine with SQL, not bounded by the version store's ceiling.
            tput.role = Role::Measure { bounded_by: None };
        } else {
            tput.role = Role::Measure {
                bounded_by: Some(
                    Cell {
                        design: Design::Single,
                        ..self.clone()
                    }
                    .name(),
                ),
            };
        }
        let mut out = vec![tput];
        if self.long_reader && self.design != Design::Single {
            let n = reader.len() as u64;
            let mut m = summarize(
                &shape,
                format!("{} old-snapshot read", self.name()),
                Kind::Latency,
                reader,
                n,
                steady,
            );
            m.warmup = warm;
            out.push(m);
        }
        Ok(out)
    }
}

fn refused(suite: &str, cell: &Cell, why: String) -> Vec<Measured> {
    let shape = Shape {
        suite,
        elements: 1,
        bytes: 0,
        warmup: cell.warmup,
        planted: 0.0,
    };
    let mut m = summarize(&shape, cell.name(), Kind::Throughput, vec![], 0, false);
    m.refused = Some(why);
    vec![m]
}

impl Cell {
    fn run_once(
        &self,
        seed: u64,
        plant: f64,
        warmup: Duration,
        duration: Duration,
        cores: &[usize],
    ) -> io::Result<RunOut> {
        let schema = Schema::ycsb(self.records);
        let workers = self.writers + 1;
        let config = || Config {
            pin_after: Some(PIN_AFTER),
            ..Config::new()
        };
        match self.design {
            Design::Proven => self.drive(
                Store(Hyper::proven(schema, workers, config())),
                seed,
                plant,
                warmup,
                duration,
                cores,
            ),
            Design::NoEpo => self.drive(
                Store(Hyper::no_epo(schema, workers, config())),
                seed,
                plant,
                warmup,
                duration,
                cores,
            ),
            Design::CopyOnPin => self.drive(
                Store(Hyper::copy_on_pin(schema, workers, config())),
                seed,
                plant,
                warmup,
                duration,
                cores,
            ),
            Design::InRow => self.drive(
                Store(InRow::new(schema, workers, config())),
                seed,
                plant,
                warmup,
                duration,
                cores,
            ),
            Design::Arrays => self.drive(
                Store(Arrays::new(schema, workers, config())),
                seed,
                plant,
                warmup,
                duration,
                cores,
            ),
            Design::Single => self.drive(
                Store(Single::new(schema)),
                seed,
                plant,
                warmup,
                duration,
                cores,
            ),
            Design::Postgres
            | Design::SqlServerDisk
            | Design::SqlServerInMemory
            | Design::DuckDb => {
                let rival =
                    crate::mvcc_rivals::Rival::open(self.design, schema, self.writers, cores)?;
                self.drive(rival, seed, plant, warmup, duration, cores)
            }
        }
    }

    fn drive<S: Driven + 'static>(
        &self,
        store: S,
        seed: u64,
        plant: f64,
        warmup: Duration,
        duration: Duration,
        cores: &[usize],
    ) -> io::Result<RunOut> {
        let store = Arc::new(store);
        let workload = self.workload(seed);
        let plan = Plan::Closed {
            in_flight: self.writers,
            warmup,
            duration,
        };
        let rec = Arc::new(Recorder::new(&plan, seed, plant));
        let reader_plan = Plan::Closed {
            in_flight: 1,
            warmup,
            duration,
        };
        let reader_rec = Arc::new(Recorder::new(&reader_plan, seed ^ 1, 0.0));
        let stop = Arc::new(AtomicBool::new(false));
        let aborts = Arc::new(AtomicU64::new(0));
        let peak = Arc::new(AtomicU64::new(0));
        let capped = Arc::new(AtomicBool::new(false));
        let capped_at = Arc::new(AtomicU64::new(0));
        let started = std::time::Instant::now();
        let reader_open = Arc::new(AtomicBool::new(!self.long_reader));
        std::thread::scope(|s| -> io::Result<()> {
            let mut handles = Vec::new();
            if self.long_reader {
                let (store, rec, stop, open) = (
                    store.clone(),
                    reader_rec.clone(),
                    stop.clone(),
                    reader_open.clone(),
                );
                let (cpu, w, mut keys) = (
                    cores[self.writers],
                    self.writers,
                    Workload {
                        seed: seed ^ 2,
                        ..workload.clone()
                    }
                    .sampler(),
                );
                handles.push(s.spawn(move || -> io::Result<()> {
                    crossdb_sys::thread::pin_current_thread(cpu)?;
                    let mut buf = vec![0u8; store.schema().row_len()];
                    // A failure to open the reader still releases the writers, which then stop on `stop`.
                    let t = store.begin(w);
                    open.store(true, Ordering::Release);
                    let mut t = t?;
                    while !stop.load(Ordering::Relaxed) {
                        let at = rec.next();
                        store
                            .read(&mut t, keys.key(), &mut buf)
                            .map_err(OpError::into_io)?;
                        if let Some(at) = at {
                            rec.done(at);
                        }
                    }
                    store.commit(t)
                }));
            }
            while !reader_open.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            for (w, &cpu) in cores.iter().enumerate().take(self.writers) {
                let (store, rec, aborts, capped) =
                    (store.clone(), rec.clone(), aborts.clone(), capped.clone());
                let mut ops = Workload {
                    seed: seed ^ (0x100 + w as u64),
                    ..workload.clone()
                }
                .sampler();
                handles.push(s.spawn(move || -> io::Result<()> {
                    crossdb_sys::thread::pin_current_thread(cpu)?;
                    let schema = *store.schema();
                    let mut buf = vec![0u8; schema.row_len()];
                    let mut value = vec![0u8; schema.field_len];
                    let mut rng = Xoshiro256StarStar::seed_from_u64(seed ^ (0x200 + w as u64));
                    while !capped.load(Ordering::Relaxed)
                        && let Some(at) = rec.next()
                    {
                        let (op, key) = ops.draw();
                        let field = rng.below(schema.fields as u64) as usize;
                        rng.fill_bytes(&mut value);
                        loop {
                            let mut t = store.begin(w)?;
                            let r = if op == 0 {
                                store.read(&mut t, key, &mut buf)
                            } else {
                                store.update(&mut t, key, field, &value)
                            };
                            match r {
                                Ok(()) => {
                                    store.commit(t)?;
                                    break;
                                }
                                Err(OpError::Conflict) => {
                                    store.abort(t)?;
                                    aborts.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(OpError::Fatal(e)) => return Err(e),
                            }
                        }
                        rec.done(at);
                    }
                    Ok(())
                }));
            }
            let monitor = {
                let (store, stop, peak, capped, capped_at) = (
                    store.clone(),
                    stop.clone(),
                    peak.clone(),
                    capped.clone(),
                    capped_at.clone(),
                );
                s.spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let Some(bytes) = store.version_bytes() else {
                            break;
                        };
                        peak.fetch_max(bytes, Ordering::Relaxed);
                        if bytes > MEMORY_CAP && !capped.swap(true, Ordering::Relaxed) {
                            capped_at.store(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                })
            };
            let readers = if self.long_reader {
                handles.remove(0)
            } else {
                s.spawn(|| Ok(()))
            };
            let mut result = Ok(());
            for h in handles {
                if let Err(e) = h.join().expect("a writer panicked") {
                    result = Err(e);
                }
            }
            stop.store(true, Ordering::Relaxed);
            readers.join().expect("the long reader panicked")?;
            monitor.join().expect("the monitor panicked");
            result
        })?;
        Ok(RunOut {
            committed: rec.measured(),
            aborts: aborts.load(Ordering::Relaxed),
            steady: rec.steady(),
            warmup: rec.warmup(),
            reader: reader_rec.sample(),
            peak_bytes: store.version_bytes().map(|_| peak.load(Ordering::Relaxed)),
            capped_at: capped
                .load(Ordering::Relaxed)
                .then(|| Duration::from_nanos(capped_at.load(Ordering::Relaxed))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_counts() {
        assert_eq!(count(100_000), "100K");
        assert_eq!(count(10_000_000), "10M");
        let c = Cell {
            design: Design::Proven,
            records: 10_000_000,
            writers: 5,
            long_reader: true,
            runs: 1,
            warmup: Duration::ZERO,
            duration: Duration::ZERO,
        };
        assert_eq!(c.name(), "YCSB-A 10M 5w+reader hyper-steam");
    }

    #[test]
    #[ignore = "timing-sensitive (DB 9 decision 52): runs real threads for about a second per design"]
    fn every_design_completes_a_short_cell() {
        // Needs `CROSSDB_PCORES` with at least two CPUs; without it every cell fails with `NotFound`.
        for design in Design::CANDIDATES.into_iter().chain([Design::Single]) {
            let mut c = Cell {
                design,
                records: 10_000,
                writers: 1,
                long_reader: true,
                runs: 1,
                warmup: Duration::from_millis(200),
                duration: Duration::from_millis(300),
            };
            let out = c.run_all("mvcc", 1, 0.0, None, None).unwrap();
            assert!(
                out[0].refused.is_some() || !out[0].samples.is_empty(),
                "{}",
                c.name()
            );
        }
    }
}
