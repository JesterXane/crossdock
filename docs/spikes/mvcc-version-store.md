# Spike: MVCC version storage and garbage collection (JAM-954)

Rule 18 spike for DB 28 ([JAM-755](https://linear.app/jgodowns/issue/JAM-755)): how `crossdb-mvcc` stores row versions and reclaims them. Lane 4. Proof: [`docs/proof/JAM-954.md`](../proof/JAM-954.md).

> **Status:** built; **numbers pending the cloud job's run.** Every section that needs a measurement says so. No result, comparison or recommendation is stated until the run file exists.

## Question and decision rule

DB 28 needs a version store: where a row's older versions live, how a reader finds the one its snapshot sees, and when a version can be freed. The spike decides between our own from-scratch implementation of the best proven design and a new design of our own.

- **Primary metric** (user-approved 2026-12-09): committed transactions per second on YCSB workload A while one read-only transaction stays open for the whole run.
- **Secondary metrics:** peak version-store bytes; p99 latency of a point read at the old snapshot; YCSB A throughput with no long reader.
- **Decision cell** (amended 2026-12-09): 10M records, 5 writers plus the long reader, each thread on its own P-core; 20 runs of 60 s after DB 9's steady-state warm-up. Its 99% interval for the median is the 4th to 17th sorted run (`crossdb-bench/src/suites/mvcc.rs`).
- **Decision rule** (CLAUDE.md rule 18): a new design is recommended only if, with all correctness tests passing, it beats the proven design by at least 10% on the primary metric **and** the 99% confidence intervals across the 20 runs do not overlap. The user decides either way.

## Baseline (rule 18 step 1)

**The proven design** is HyPer's version storage with Steam's garbage collection:

- **HyPer** (Neumann, Mühlbauer and Kemper, "Fast Serializable Multi-Version Concurrency Control for Main-Memory Database Systems", SIGMOD 2015, [author PDF](https://db.in.tum.de/~muehlbau/papers/mvcc.pdf)). Updates are made in place, and "storing versions as before-image deltas in undo buffers" keeps the scan speed of a single-version system (abstract); a row's chain of deltas runs "newest-to-oldest" (§2.1).
- **Steam** (Böttcher, Leis, Neumann and Kemper, "Scalable Garbage Collection for In-Memory MVCC Systems", PVLDB 13(2):128–141, 2019, [PDF](https://www.vldb.org/pvldb/vol13/p128-bottcher.pdf)). "Eager Pruning of Obsolete Versions (EPO) … removes all versions that are not required by any active transaction" (§4.3), so "a chain will never grow to more versions than the current number of active transactions" (§4.3.2). The chain is "a linked list using the Next Pointer field" (§4.4).

Our implementation is `crossdb/testing/crossdb-mvcc-spike/src/hyper.rs` (with `chain.rs`). The ablation without eager pruning (HyPer's collection alone, `epo = false`) is shown in the demo; it is not a candidate.

**Baseline products** (context only, user-approved 2026-12-09): PostgreSQL 19.0, SQL Server 2025 Enterprise Developer (disk tables, and In-Memory OLTP memory-optimized tables) and DuckDB 2.0.1, each driven by our own std-only client (`crossdb/testing/crossdb-rival-clients`) at its lowest-overhead documented settings; the settings are listed in the proof's decisions Q4 and A13. Their numbers include SQL parsing, a round trip and a full engine, so **no "faster than" claim is made against them**; no source was found that ranks these engines on this workload.

## Workload

- **YCSB workload A** (Cooper, Silberstein, Tam, Ramakrishnan and Sears, "Benchmarking Cloud Serving Systems with YCSB", SoCC 2010, [PDF](https://courses.cs.duke.edu/fall13/cps296.4/838-CloudPapers/ycsb.pdf), a course-hosted copy): "Read: 50% Update: 50% | Zipfian" (§4.2, Table 2); "updates modified one of the fields (out of ten)" (§6.1). Records are YCSB's defaults: 10 fields of 100 bytes.
- **Keys:** YCSB's scrambled Zipfian (θ = 0.99 over 10^10 items, mapped through `fnvhash64` modulo the record count), copied exactly from YCSB commit `ae02b31` with its Apache-2.0 notice (proof decision A8). YCSB's data is synthetic; the user approved it for this spike.
- **Long reader:** one read-only transaction, opened before the writers start, issues continuous point reads at its original snapshot with the same keys, on its own P-core. The age limit is off in benchmark runs.
- **Conflicts:** a write conflict aborts the transaction, which is run again on the same key until it commits (decision A3); aborts are counted.
- **Matrix:** 100K, 1M and 10M records × 1, 2, 4 and 5 writers, every design and the single-version ceiling. The nightly (`mvcc-nightly`) runs the 1M cells, 3 runs of 10 s.

## Method

- **Machine:** the full `mvcc` suite, with the decision cell, runs in the nightly Claude cloud job (a scheduled Claude Code task, `trig_011cE97S114xyFqBTYBUAzEF`, 01:00 America/New_York), which builds and runs `crossdb-bench run --suite mvcc` in its own sandbox and posts the log and run file on JAM-954; GitHub's hosted runners have 2 (x86-64) or 4 (Arm) cores, too few for the 2-, 4- and 5-writer cells (run 48483915027, 2026-12-10). `mvcc-nightly` still runs on the GitHub runners of `crossdb-bench.yml`. User decision A15. *Pending: the cloud machine's CPU, P-cores and class, from the job's first comment.*
- **Runner:** DB 9's macro runner (`Driver`), closed loop, one pinned P-core per thread; a run whose version memory passes 32 GB stops and its cell is refused (decision A5).
- **Correctness first:** every design passes the seeded differential tests against a sequential snapshot-isolation model, the real-thread bank-transfer stress test and the GC-safety checks (`crossdb-mvcc-spike/tests/`) before its numbers count.

## Assumptions of the baseline (rule 18 step 2)

| Assumption in HyPer + Steam | True for CrossDB? |
| -- | -- |
| Versions are in memory only (both papers describe main-memory systems) | Not for long: DB 28 decision 2 makes the undo buffers the hot tier of one store that DB 32 persists. Every candidate must keep a layout that can be persisted (rule 14). |
| One global counter supplies start and commit timestamps (spike decision 1) | True in DB 28's ticket; the contended `fetch_add` limit measures its cost. Hardware clocks (Ordo) were not chosen; a "DB perf" ticket follows. |
| A row's older versions are reached through pointers, newest first | Questioned by candidates 1 and 3. |
| A long reader keeps every version it may need, so collection waits for it ("performance drops in the presence of long-running transactions", Wu et al. §5.3, below) | Questioned by candidate 2; DB 28 also adds the age limit and `SnapshotTooOld`. |
| An update changes few attributes, so a delta with a 64-bit attribute mask is small (Steam §4.4) | True for YCSB A (one field of ten). |

## Candidates (rule 18 step 3)

| # | Design | Code | Kind |
| -- | -- | -- | -- |
| 1 | In-row version slot in front of the proven chain | `inrow.rs` | design |
| 2 | Copy-on-pin for long readers | `hyper.rs` with `pin_after = 10 ms` | conjecture |
| 3 | Contiguous per-row version arrays searched with SIMD | `arrays.rs` | conjecture |
| – | Single-version ceiling (no MVCC; not snapshot isolation) | `single.rs` | hardware ceiling |

1. **In-row slot.** Each row has one fixed slot that holds the newest before-image of one field with its timestamp; older versions live in the proven design's linked records. The bet: in YCSB A an update changes one field, and most readers need at most the newest older version, so most version reads and writes touch the row's own memory and allocate nothing. *Falsified if* its decision-cell throughput is not at least 10% above the proven design's with non-overlapping 99% intervals.
2. **Copy-on-pin** (conjecture, not verified). A read-only reader older than 10 ms copies, once, every row its snapshot needs an older version of into a side map, then publishes itself as pinned, and collection ignores it from then on; later updates copy the pinned view first. The bet: the writers' chains stay as short as with no long reader. *Falsified if* the decision cell's throughput is not 10% above the proven design's with non-overlapping intervals, or its peak version bytes are not below the proven design's.
3. **Version arrays** (conjecture, not verified). A row's versions live in one heap block of parallel arrays, oldest first; a reader finds where to stop with one SIMD compare over the timestamps (`crossdb-prims`), with no pointer chasing, and pruning frees memory at once. *Falsified if* the decision-cell throughput is not 10% above the proven design's with non-overlapping intervals, or its old-snapshot p99 is not below the proven design's.

*Pending: each candidate's verdict against its falsification test.*

## Bounds (rule 18 step 4)

Measured on the same runner in the same run (`crossdb-bench/src/mvcc_limits.rs`, decision 11):

| Limit | What it bounds | Value |
| -- | -- | -- |
| DRAM pointer chase (one dependent load missing every cache, over a 1 GiB random cycle) | one hop of a version-chain walk | *pending the cloud job's run* |
| Contended `fetch_add` on one 64-bit counter, 1 to 6 P-cores | the commit-timestamp counter every writer increments | *pending the cloud job's run* |
| Allocator cost per version-sized block, 1 to 6 threads (a 4,096-deep FIFO) | a design that allocates a version per update | *pending the cloud job's run* |
| DB 9's read bandwidth and cache-line ping-pong | scans of version arrays; latch and counter hand-offs | *pending the cloud job's run* |
| Single-version YCSB A | the ceiling for any MVCC design on this table and these threads | *pending the cloud job's run* |

## Results

*Pending the cloud job's run.* This section will hold, per cell: throughput with the 99% interval, old-snapshot p99, peak version bytes and aborts (from the run's `bench: group=mvcc` log lines, which `bench-result/1` cannot hold), each design's ratio to the proven design, and the rivals as context.

## Bug found by the stress test

The active-transaction list that eager pruning works from recorded a transaction that had published `BEGINNING` but not yet its start as start 0. Its real start could be below the list's counter value, so pruning could merge two versions that transaction needed to tell apart. The list now waits for the start. Only the designs that prune failed, about 1 run in 30; there were no failures in 310 runs after the fix. Steam §4.3.1 reuses lists for up to a few milliseconds but does not state the rule that a list may only touch records committed at or before its counter value; that rule is ours (`hyper.rs`, module docs).

## Prior-art search (rule 18 step 3)

Each quote was checked against the paper's text.

- **Design space.** Wu, Arulraj, Lin, Xian and Pavlo, "An Empirical Evaluation of In-Memory Multi-Version Concurrency Control", PVLDB 10(7):781–792, 2017 ([PDF](https://www.vldb.org/pvldb/vol10/p781-Wu.pdf)): with 100 attributes "the delta scheme achieves 2× better performance than append-only and time-travel schemes because it uses less memory" (§7.3); "The DBMS's performance drops in the presence of long-running transactions" (§5.3); "a transaction-level GC provided the best performance with the smallest memory footprint" (§8).
- **Hekaton.** Larson, Blanas, Diaconu, Freedman, Patel and Zwilling, PVLDB 5(4):298–309, 2011 ([PDF](https://vldb.org/pvldb/vol5/p298_per-akelarson_vldb2012.pdf)): "Every update creates a new version" (§2.3), each with Begin and End timestamps (§2.1).
- **Candidate 1.** Cicada (Lim, Kaminsky and Andersen, SIGMOD 2017, [author PDF](https://hyeontaek.com/papers/cicada-sigmod2017.pdf)) preallocates space for an inlined version in the record head and takes it with a compare-and-swap (§3.3); "the inlined version does not have to be the latest version" (§3.3). Cicada does not update in place, and its inlined slot holds a full version, not a before-image. vDriver (Kim, Cho, Kim, Yu, Kang and Jung, "Long-lived Transactions Made Less Harmful", SIGMOD 2020; read in the authors' [technical report](https://raw.githubusercontent.com/hyu-scslab/vDriver/master/vdriver_techreport.pdf), not the ACM version) "keeps the first old version together with a record and moves other versions to off-row space" (§1.3), in disk-based MySQL and PostgreSQL. SQL Server's persistent version store "stores row versions either directly on data pages being modified, or in a separate system table" ([Microsoft Learn, Accelerated database recovery](https://learn.microsoft.com/en-us/sql/relational-databases/accelerated-database-recovery-concepts)). Oracle: not searched.
- **Candidate 2.** No paper was found in which a long reader copies the versions it needs so that collection can ignore it. The nearest: SAP HANA's interval garbage collection (Lee et al., SIGMOD 2016, [PDF](https://15721.courses.cs.cmu.edu/spring2020/papers/05-mvcc3/p1307-lee.pdf), a course-hosted copy), because "long-lived queries … often block garbage collection" (§1); vDriver's separate cluster for versions long-lived transactions need (§3.3), on the writers' side; and whole-database snapshots for long transactions (Mühe, Kemper and Neumann, CIDR 2013, [PDF](https://www.cidrdb.org/cidr2013/Papers/CIDR13_Paper49.pdf), §1).
- **Candidate 3.** No paper was found that searches a row's version timestamps with SIMD. TVA (Li et al., PVLDB 19(10), 2026, [arXiv](https://arxiv.org/pdf/2607.00406)) stores a vertex's versions as entries after a header (§4) and compares up to 16 slots at once with SIMD (§5.2), but in a temporal graph store, over hash control bytes, not timestamps.

## Rule 19

The PostgreSQL and TDS clients parse what a server sends, but they are test-only and never ship, so rule 19's shipping conditions do not apply to them. Nothing in this spike ships.

## Limitations

- Shared machines: the cloud job's sandbox and GitHub's runners are not dedicated; a dedicated Linux server re-run is a tech-debt ticket (decision 3).
- The rivals are full engines driven over a protocol; the prototypes are bare version stores. The comparison is context only.
- SQL Server runs on the Windows leg only (SQL Server 2025 on Linux supports Ubuntu 22.04/24.04 and RHEL 9/10 on x86-64; `ubuntu-latest` is 26.04, and there is no Arm build).
- The TDS client has no TLS (JAM-1014).
- *Pending: anything the run shows (refused cells, noisy runs).*

## Recommendation and decision

*Pending the cloud job's run.* The rule 18 verdict for each candidate, then the user's decision, recorded here and in the proof's Decisions section.
