# Setup and Run

_Last updated: 2026-12-14, during JAM-680 (ARCH 13)._

## Prerequisites

- .NET SDK 10.0.100 or later in the 10.0 band. `global.json` pins it with `rollForward: latestFeature`.
- For CrossDB (`crossdb/`) and ARCH (`arch/`): [rustup](https://rustup.rs/). `crossdb/rust-toolchain.toml` and `arch/rust-toolchain.toml` pin Rust 1.100.1 with clippy and rustfmt, and rustup installs it the first time a cargo command runs in either folder. On Windows, Rust's MSVC target needs the Visual Studio C++ build tools. For the nightly Miri run, also `rustup toolchain install nightly-2026-12-06 --profile minimal -c miri -c rust-src`.
- For the ORM (`orm/`), and for `dotnet build` itself since ORM 6 (JAM-963): the same rustup. `Crossdock.Pim`, `Crossdock.Messaging`, `tests/Crossdock.Orm.Generated.Tests` and `demos/Crossdock.Orm.Demo` list `.cxs` schema files as `OrmSchema` items, and the MSBuild target in `Directory.Build.targets` runs the ORM's compiler through cargo to generate their C# (wiki [ORM C# Output](ORM-CSharp-Output)). Without Rust, building them fails with one error `ORM-toolchain`. `orm/rust-toolchain.toml` pins the same Rust 1.100.1. On a new machine, run `cargo --version` once in `orm/` before the first `dotnet build`: it installs the pinned toolchain, which the parallel build would otherwise have several projects install at once. The first build also compiles the ORM's compiler (`orm-codegen-cli`, release mode); later builds skip any schema file whose hashes match its stamp.
- Git, with Git LFS. The CrossDB tests and `crossdb-ucdgen` read the pinned Unicode and CLDR files in `crossdb/data/`, and the large ones are LFS files: run `git lfs install` once, then `git lfs pull --include="crossdb/data/**"`. The proof-of-done media in `docs/proof/media/` are LFS files too, but the build and tests never read them.

On Windows:

```
winget install --id Microsoft.DotNet.SDK.10 -e --source winget
```

## Build and test

```
git clone https://github.com/JesterXane/crossdock.git
cd crossdock
dotnet build
dotnet test
```

Expected: build succeeds with 0 warnings and 0 errors, and all 993 tests pass: 26 app and global-rule tests (`Crossdock.Tests`), 91 PIM tests (`Crossdock.Pim.Tests`), 637 messaging tests (`Crossdock.Messaging.Tests`), 44 messaging demo tests (`Crossdock.Messaging.Demo.Tests`), 60 post-merge tool tests (`Crossdock.PostMerge.Tests`), 83 terminal recorder tests (`Crossdock.TermRecord.Tests`) and 52 benchmark result format tests (`Crossdock.BenchFormat.Tests`). The messaging tests include the crash test, which appends 1,000,000 records from a child process and kills it six times, and the topic tests: 100,000 messages over 1,000 keys and 8 partitions read back in order per key, and a live split from 8 to 16 partitions and a merge back to 8 while a producer and a consumer run. The exchange tests (MSG 3) include a second crash test: a child process publishes 8,000 messages to a fanout exchange bound to 8 queues and is killed six times at random points, and every queue must end up with every message exactly once, in order. The consumer group tests (MSG 4) include a third: a child process joins a group, leases 600 messages, acks two in three and is killed mid-batch, and the restarted broker must redeliver exactly the unacked ones and no acked one. The dead-letter tests (MSG 5) add two more, three runs each: a member process is killed as it gives a poisoned message up (between the dead-letter append and the source ack), and as it acks a redriven letter; after a restart there is exactly one letter, no message lost or duplicated, and the parked key's messages processed once, in order. The replay tests (MSG 6) add six more: a child process runs a rewind or a promotion and is killed at each of its steps (before the switch, after it, after the audit or database step); the restarted broker finds it finished, audit included, or never started, with no message lost or processed twice. The scheduling tests (MSG 7) add five more: a child process releases a scheduled message to a topic or a queue and is killed after the intent or after the publish, or cancels one and is killed after the cancel record; the restarted broker delivers the released message exactly once (found by its release marker when it was published) and never the cancelled one, and the audit matches. The request/reply tests (MSG 8) add three more: a child process is killed right after it logs a cancel, right after its inbox is created (inside its first send), and right after a responder appends a reply (before the ack). The restarted broker still skips the cancelled request and writes its CANCELLED row (by the caller) from the cancel log; it keeps the inbox nobody came back for one session timeout and then deletes it; and it keeps the reply that survived the kill, delivers the unacked request again, and records both replies as INBOX_EXPIRED when the inbox expires. The outbox tests (MSG 9) add two more: a child process commits an order and is killed (the whole process tree) when its dispatcher reaches the publish, or after the broker has the event and before its outbox row is deleted; a host restarted on the same files has the event handled once (`OutboxKillTests`). The request/reply tests run on a fake clock too: a request with a 2-minute timeout (one tick is one minute) still waits at 1 ms before tick 2 and gets a typed TimedOut at exactly tick 2, and a reply sent at tick 3 is recorded as late with its responder. A reply delivered before a restart is not read again after it (the inbox's read position is in `__consumer_offsets`), and a failed audit batch is retried after 100 ms, doubling up to 30 s on the fake clock, and written once. The scheduled-delivery, TTL and priority tests run on a fake clock where one tick is one minute: a message scheduled for tick 100 is delivered at tick 100 and not before, also after a restart at tick 50. The auto-scaler, retention-hold and most consumer group tests (one slow key among 999 fast ones, session and visibility timeouts, nacks, rebalances, lag) and the retry and dead-letter tests (backoff, parks, redrive, release and discard, splits while parked), and the rewind, start-position, shadow and promotion tests run on a fake clock. The messaging tests take about 100 seconds; the other projects under 10 seconds each. Warnings fail the build (`Directory.Build.props`).

Run the same steps CI runs, including the test summary and coverage:

```
dotnet tool restore
dotnet build -c Release
dotnet test --no-build -c Release --logger "trx;LogFilePrefix=results" --collect "XPlat Code Coverage" --results-directory TestResults
dotnet reportgenerator -reports:"TestResults/**/coverage.cobertura.xml" -targetdir:CoverageReport -reporttypes:"MarkdownSummaryGithub;Cobertura"
```

## CrossDB

CrossDB is a separate Cargo workspace in `crossdb/` ([CrossDB Architecture](CrossDB-Architecture)). Most of the engine is planned. Today the workspace holds the crate shells, the policy gates, the test reporter, the gates demo (DB 1), and the platform layer: `crossdb-sys`, `crossdb-prims` (CRC32C, then the rest of the primitives in DB 4), `crossdb-io` (the durability self-test), the test-only `crossdb-probe` journal and the durability demo (DB 2); the async runtime `crossdb-rt`, the random-read benchmark in `crossdb-bench` and the runtime demo (DB 3); and the primitives (hashes, SIMD kernels, varints, bit packing, bitsets, arena, epoch reclamation), their benchmarks and the primitives demo (DB 4); the fuzzer, property tests, logic oracles and reference oracles (`crossdb-fuzz`, `crossdb-logic`, `crossdb-md5`) the fuzz demo and the `fuzz` benchmark suite (DB 6); and the format policy's registry (`crossdb/formats.txt`), framing module (`crossdb-prims::format`), golden-file harness (`crossdb-golden`), format gate, header-check benchmark and format demo (DB 10). Supported targets are x86_64 and aarch64 Linux (glibc) and x86_64 Windows; `crossdb-sys` stops the build on any other target. From `crossdb/`:

```
cargo run -p crossdb-policy -- check                              # std-only, crate-layering and unsafe gates
cargo run -p crossdb-policy -- formats [--base origin/main]       # the format gate (rule 14, DB 10; see below)
cargo build --workspace --all-targets --all-features --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy -p crossdb-prims -p crossdb-sys -p crossdb-io --lib --locked -- -D warnings   # without fault injection
cargo fmt --all --check
cargo test --workspace --all-features --locked
cargo run -p crossdb-testreport -- run -- cargo test --workspace --all-features --locked   # the same tests, with the CI report
cargo run -p crossdb-gates-demo                                    # the DB 1 demo: each gate failing, then passing
cargo run -p crossdb-durability-demo                               # the DB 2 demo (see below)
cargo run -p crossdb-lock-demo                                     # the DB 17a demo: a held data directory refused, then reopened after a kill
cargo run -p crossdb-lock-demo -- hold <dir>                       # DB 17a by hand: hold <dir> until Enter (run `open <dir>` in a second terminal)
cargo run -p crossdb-lock-demo -- open <dir>                       # DB 17a by hand: try once; says "refused: in use by PID ..." or "opened"
cargo run -p crossdb-page-demo                                     # the DB 13 demo: 64 KiB, 1 MiB and 64 MiB pages; quarantine and release, a misdirected write and a torn write repaired, metrics
cargo run -p crossdb-page-demo -- write <dir> <class> <index> <text>  # DB 13 by hand: write a one-tuple ROW page (class 12 to 31) through the doublewrite file
cargo run -p crossdb-page-demo -- read <dir> <class> <index>       # DB 13 by hand: open <dir> (recovery runs), read the page (repairing it from the doublewrite file, or quarantining it) or say why it is refused
cargo run -p crossdb-page-demo -- flip <dir> <class> <index> <byte>  # DB 13 by hand: flip one bit of a page on disk
cargo run -p crossdb-page-demo -- tear <dir> <class> <index> <text>  # DB 13 by hand: write a new version torn in half; the next `read` repairs it
cargo run -p crossdb-page-demo -- release <dir> <class> <index> <reason>  # DB 13 by hand: release a quarantined page so it can be written again
cargo run -p crossdb-wal-demo                                      # the DB 16 demo: group commit across eight threads, the WAL rule, a relaxed commit, a torn tail cut, a retention hold, metrics
cargo run -p crossdb-wal-demo -- commit <dir> <text> [relaxed]     # DB 16 by hand: log an insert of <text> in a new transaction and commit it (durable, or relaxed)
cargo run -p crossdb-wal-demo -- dump <dir>                        # DB 16 by hand: open the log (the scan runs) and print its holds, segments and every record kept
cargo run -p crossdb-wal-demo -- tear <dir>                        # DB 16 by hand: damage the last record on disk; the next open cuts the log before its batch
cargo run -p crossdb-wal-demo -- hold <dir> <name>                 # DB 16 by hand: set a retention hold at the scan start
cargo run -p crossdb-wal-demo -- release <dir> <name>              # DB 16 by hand: release a hold, so segments behind the scan start are recycled
cargo run -p crossdb-recovery-demo                                 # the DB 17 demo, on a table of orders since DB 18: a writer killed with a loser open and a checkpoint taken; recovery's three phases; every acknowledged order back; metrics
cargo run -p crossdb-recovery-demo -- write <dir> <count>          # DB 17 by hand: commit <count> orders, then shut down cleanly (a checkpoint)
cargo run -p crossdb-recovery-demo -- kill-during <dir>            # DB 17 by hand: run the demo's writer on <dir> and kill it with a transaction open
cargo run -p crossdb-recovery-demo -- checkpoint <dir>             # DB 17 by hand: take a checkpoint on request
cargo run -p crossdb-recovery-demo -- recover <dir>                # DB 17 by hand: recover <dir> and print the report (LSNs, winners, losers, counts, phase times)
cargo run -p crossdb-recovery-demo -- dump <dir>                   # DB 17 by hand: print the orders and the log from the latest checkpoint
cargo run -p crossdb-txn-demo                                       # the DB 28a demo: a commit survives a restart and a crash; a rollback leaves no trace; a reader keeps its snapshot; a second writer times out with WriterBusy
cargo run -p crossdb-txn-demo -- shell <dir>                       # DB 28a by hand, on orders by id: begin, insert <id> <status>, replace, delete <id>, commit, rollback, snapshots, a second writer, crash (help lists them)
cargo run -p crossdb-txn-demo -- rows <dir>                        # DB 28a by hand: recover <dir> and print its orders
cargo run -p crossdb-buffer-demo                                    # the DB 14 demo, on a table of orders since DB 18: a data set 10x the budget; the background writer and the WAL rule; spilling; OutOfMemory
cargo run -p crossdb-buffer-demo -- shell <dir> [pages]            # DB 14 by hand, on orders by id: write, hold, commit, rollback, read <id>, scan, snapshots, leaves, pin <leaf>, unpin, stats, spill, flush, crash (help lists them)
cargo run -p crossdb-mvcc-demo                                      # the DB 28 demo: snapshots at several commits; the size alert; SnapshotTooOld; GC; row undo or a page copy, and the pruner
cargo run -p crossdb-mvcc-demo -- shell <dir>                      # DB 28 by hand, on orders by id: write transactions, snapshots, order reads, stats, chains by order, prune (help lists them)
cargo run --release -p crossdb-runtime-demo                        # the DB 3 demo (see below)
cargo run --release -p crossdb-bench -- gate --file <path>         # the DB 3 random-read gate against fio
cargo run --release -p crossdb-bench -- run [--suite <name>]... [--results <dir>] [--fio <path>]   # DB 9: suites on the harness, judged against the class's baseline
cargo run --release -p crossdb-bench -- clocks                     # DB 9: what each clock costs to read on this machine
cargo run --release -p crossdb-bench-demo                          # the DB 9 demo (see below)
cargo run --release -p crossdb-prims-demo                          # the DB 4 demo (see below)
cargo test --release -p crossdb-prims --locked --test differential -- --ignored --nocapture   # 10^8 inputs per kernel
cargo run --release -p crossdb-bench -- prims [--cpu 0] [--quick] [--only <group>]           # DB 4 hot paths and hardware limits
cargo run --release -p crossdb-bench -- format [--cpu 0] [--quick] [--summary <file>]        # DB 10 page header check against CRC32C
cargo run -p crossdb-policy -- formats --release                  # release fuzz gate: fails while a format's target is pending (DB 6)
cargo run -p crossdb-fuzz -- list                                  # the fuzz targets (DB 6)
cargo run -p crossdb-fuzz -- run <target> [--seconds N] [--jobs N]  # coverage-guided fuzzing, Linux only (see below)
cargo run -p crossdb-fuzz -- replay <target>                        # replay its corpus and regressions
cargo run -q -p crossdb-logic --bin crossdb-oracles --locked -- sqlite   # build the pinned sqlite3 oracle (DB 6)
cargo run --release -p crossdb-fuzz-demo                           # the DB 6 demo (scene 1 on Linux only)
cargo test -p crossdb-golden                                        # every registered format version reads its golden files
cargo run --release -p crossdb-format-demo                         # the DB 10 demo (see below)
cargo run -p crossdb-ucdgen -- check                               # the Unicode tables match the pinned data (DB 24a)
cargo run -p crossdb-ucdgen -- generate                            # regenerate them after changing the data or the generator
cargo run --release -p crossdb-unicode-demo                        # the DB 24a, 24b and 24 demo (see below)
cargo run --release -p crossdb-unicode-demo -- --repl              # DB 24 by hand: a collation REPL
cargo run -p crossdb-tzgen -- check                                # the time zone tables match the pinned tzdata (DB 23)
cargo run -p crossdb-tzgen -- generate                             # regenerate them after a new tzdata release
cargo run --release -p crossdb-types-demo                          # the DB 23 demo (see below)
cargo run --release -p crossdb-crossql-demo                        # the DB 167 demo (see below)
cargo run -p crossdb-crossql-corpus -- check-parser                # every corpus case through the parser (DB 35)
cargo run --release -p crossdb-parse-demo                          # the DB 35 demo: five scenes (see below)
cargo run --release -p crossdb-parse-demo -- --repl                # DB 35 by hand: a CrossQL REPL
cargo run -p crossdb-crossql-corpus -- check-binder                # every corpus case through the binder (DB 36)
cargo run --release -p crossdb-bind-demo                           # the DB 36 demo: five scenes (see below)
cargo run --release -p crossdb-bind-demo -- --repl                 # DB 36 by hand: a binder REPL
cargo run -p crossdb-crossql-corpus -- check-lower                 # every bound corpus case lowered to the IR (DB 37)
cargo run -p crossdb-crossql-corpus -- check-results               # every live case run through the C ABI (JAM-1057)
cargo run --release -p crossdb-ir-demo                             # the DB 37 demo: five scenes (see below)
cargo run --release -p crossdb-ir-demo -- --repl                   # DB 37 by hand: CrossQL to IR
cargo run --release -p crossdb-plan-demo                           # the DB 46 demo: five scenes (see below)
cargo run --release -p crossdb-plan-demo -- --paths <ddl file>     # scene 4 over a DDL script's declared query paths
cargo run --release -p crossdb-plan-demo -- --repl                 # DB 46 by hand: EXPLAIN and the scan policy
cargo run -p crossdb-abigen -- check                               # crossdb.h, abi.rs and CrossDbNative.g.cs match crossdb.abi (DB 27)
cargo run -p crossdb-abigen -- generate                            # regenerate them after changing crossdb.abi
cargo run -p crossdb-ffi-demo                                      # the DB 27 demo: scenes 1 to 4 (see below)
cargo run -p crossdb-ffi-demo -- --scene 5                         # the C and C# conformance drivers (needs a C compiler and .NET)
cargo run -p crossdb-ffi-demo -- shell [<dir>]                     # DB 27 by hand: a shell over the C ABI
cargo run --release -p crossdb-exec-demo                           # the DB 41 demo: four scenes (see below)
cargo run --release -p crossdb-exec-demo -- --repl                 # DB 41 by hand: run queries, force spills and cancels
cargo run -p crossdb-crossql-e2e-demo                              # the JAM-1057 demo: five scenes through the C ABI
cargo run -p crossdb-crossql-e2e-demo -- --repl                    # JAM-1057 by hand: CrossQL through the C ABI
cargo run --release -p crossdb-operators-demo                      # the DB 42 demo: six scenes (see below)
cargo run --release -p crossdb-operators-demo -- --repl            # DB 42 by hand: joins, grouping sets, changes, RETURNING
cargo run --release -p crossdb-btree-demo                          # the DB 18 B+tree demo: five scenes (see below)
cargo run --release -p crossdb-btree-demo -- shell <dir>           # DB 18 by hand: writes, reads, range scans, index lookups, tree shapes, a crash
cargo run --release -p crossdb-placement-demo                      # the DB 18 predictive placement demo: four scenes (see below)
cargo run --release -p crossdb-placement-demo -- shell <dir>       # DB 18 by hand: the placement group, tracker, scheduler and journal
cargo run --release -p crossdb-doc-demo [-- --scene <1-4>]         # the DB 18 documents demo: four scenes (see below)
cargo run --release -p crossdb-doc-demo -- shell                   # DB 18 by hand: SQL/JSON, path and inverted indexes, JSON Schema
cargo run --release -p crossdb-graph-demo [-- --scene <1-4>]       # the DB 18 graph, key-value and wide-column demo: four scenes (see below)
cargo run --release -p crossdb-graph-demo -- shell                 # DB 18 by hand: MATCH, GRAPH_TABLE, key-value and wide-column tables
```

`--all-features` turns on the `fault-injection` feature of `crossdb-sys` and `crossdb-io`, which the flush-failure tests need; a product build leaves it off.

Warnings are errors in every build (`crossdb/.cargo/config.toml`). Expected: the policy check prints `crossdb-policy: OK. 82 crates and 698 Rust source files pass ...`; `crossdb-policy formats` prints one `PENDING <format>/<version> fuzz target: JAM-...` line for each format whose fuzz target is deferred (34: `lock-holder/1` JAM-1012, `crossql-corpus/1` JAM-1003, `row-record/1` and `row-key/1` JAM-1013, `quarantine-log/1` and `otlp-file/1` JAM-1008, `page-row/1`, `data-file/1` and `doublewrite/1` JAM-1022, `uca-sortkey/1` JAM-948, `wal-segment/1` and `wal-control/1` JAM-1034, `wal-segment/2` and `wal-control/2` JAM-1035, `spill/1` JAM-1043, `crossdb-ir-text/1` JAM-1039, `version-record/1` JAM-1054, `crossdb-plan/1` JAM-1058, `crossql-corpus/2` and `c-abi/1` JAM-1011, `crossdb-ir-text/2` JAM-1039, `exec-spill/1` JAM-1069, `crossdb-plan/2` JAM-1058, `page-btree/1`, `page-alloc/1`, `page-locator/1`, `page-anchor/1`, `page-doc/1`, `wal-segment/3`, `version-record/2`, `lz4-block/1`, `doc-binary/1`, `row-record/2` and `row-key/2` JAM-1053), then `OK. 48 format versions ...`; `crossdb-errgen check` prints `OK. 76 codes in 13 classes (0 retired)`; `crossdb-ucdgen check` prints `8 generated files match the pinned data`; `crossdb-tzgen check` prints `... generated_tz.rs matches the pinned tzdata 2026f`. The tests report 1436 passed, 0 failed, 29 ignored on Linux (x86_64, a cloud container, for JAM-769, with a local PostgreSQL 16 server (`CROSSDB_PG_ADDR`) and with the Git LFS data fetched: `git lfs pull`); CI's counts are in its run summary. The counts differ by OS and architecture because some tests exist on one only. The ignored tests: 7 are the 10^8-input SIMD differential tests (run them with `cargo test --release -p crossdb-prims --test differential -- --ignored`); 2 are `crossdb-crossql-demo`'s tests, minutes long in debug, which CI runs in release with `--ignored`; one is `crossdb-md5`'s 512 MiB test against OpenSSL (`cargo test --release -p crossdb-md5 --test rfc1321 -- --ignored`); 6 are `crossdb-bench`'s timing and direct-I/O tests, which the benchmark nightly runs alone (`cargo test -p crossdb-bench --lib -- --ignored --test-threads=1`); one is a helper that `crossdb-testreport`'s own tests run; one is `crossdb-recovery`'s `child`, the process its kill tests start and kill (`tests/kill.rs`); one is `crossdb-lower`'s `print`, a helper that prints a statement's lowering by hand (`tests/lower.rs`); one is `crossdb-ffi`'s `child_open`, the second process its in-use test starts (`tests/lifecycle.rs`); and 9 are `write_golden_files` tests, which regenerate the probe journal's, the bench result files', the lock holder record's, DB 11's quarantine log and OTLP file, DB 13's page, the WAL (DB 16 and DB 17), the spill file (DB 14), the version record (DB 28) and the executor spill file (DB 41) golden files and must not run by accident. Run the commands inside `crossdb/` so rustup and Cargo pick up `rust-toolchain.toml` and `.cargo/config.toml`.

**Fuzzing and the reference oracles (DB 6).** Coverage-guided fuzzing runs on Linux only: rustc's coverage counters do not link on Windows MSVC, where `cargo test` still replays every corpus and regression file. `run` builds the fuzz binary itself into `crossdb/target/fuzz`. The logic and differential tests use three test-only tools when present and skip with a message otherwise: the `sqlite3` built by `crossdb-oracles sqlite` (it needs the platform C compiler and `openssl`, which checks the download's SHA3-256), the sqllogictest scripts (`git lfs pull --include="crossdb/testing/crossdb-logic/data/sqllogictest/**"`, then `sha1sum -c SHA1SUMS` in that folder), and a PostgreSQL server with `trust` login, found through `CROSSDB_PG_ADDR` (for example `127.0.0.1:5439`), `CROSSDB_PG_USER` and `CROSSDB_PG_DB`. `CROSSDB_ORACLES_REQUIRED=1` and `CROSSDB_PG_REQUIRED=1` turn those skips into failures, as CI does. How to reproduce a crash is on [CrossDB Architecture](CrossDB-Architecture#reproducing-a-crash).

To run Miri the way the nightly workflow does: `cargo run -p crossdb-policy -- unsafe-crates` lists the crates that use `unsafe` (`crossdb-prims` and `crossdb-sys` since DB 2; DB 3's new `unsafe` code, the io_uring, IOCP and socket bindings and the SPSC ring, is in those two crates); for each, `cargo +nightly-2026-12-06 miri test -p <crate>`. The workflow then runs them a second time with `RUSTFLAGS="-C target-feature=+sse4.2"`, so Miri also interprets the SSE4.2 CRC32C path. Tests that call the OS are skipped under Miri, which cannot call foreign functions.

### Network storage tests

The durability self-test must refuse network storage. Two tests read these environment variables:

- `CROSSDB_TEST_NETWORK_DIR`: a writable directory on an NFS mount (Linux) or an SMB share (Windows). Without it, `network_storage_is_refused` passes without checking anything; with `CROSSDB_REQUIRE_NETWORK_TESTS=1` it fails instead, which is how CI makes sure the check really ran.
- The demo takes the same directory as `--network <dir>`, and `--network-label <text>` to print a label instead of the path.

CI creates the storage on the runner itself: on Linux it installs `nfs-kernel-server`, exports `/srv/crossdb-nfs` to 127.0.0.1 and mounts it at `/mnt/crossdb-nfs` (NFS version 4; `stat -f` reports `f_type=0x6969`); on Windows it shares `C:\crossdb-smb` as `\\localhost\crossdb` with `New-SmbShare`. On your own Windows machine, an administrator can use the built-in administrative share, for example `\\localhost\C$\<a folder>`. On Linux, `/dev/shm` (tmpfs) is refused as volatile storage; `tmpfs_is_refused_as_volatile` checks it.

### The durability demo

`cargo run -p crossdb-durability-demo [-- --work <dir>] [--network <dir> [--network-label <text>]]` runs four parts, in `durability-demo/` under the current directory by default:

1. the self-test on a local directory, which passes;
2. the self-test on network storage, which is refused (skipped without `--network`);
3. a flush failure injected into the real flush call: (a) embedded mode poisons the instance, the reopen recovers; (b) server mode: a child process aborts, the restart recovers. Both check that no acknowledged record is lost and no torn record kept. Since DB 18, (c) and (d) run the same two scripts on the engine and a table of orders: the poisoned engine refuses the next commit and any read, and every acknowledged order is read back after the restart;
4. a count of the typed events.

It exits 0 only if every part behaved as expected. It needs the fault-injection feature, which the demo crate turns on itself.

### The runtime demo and the random-read benchmark

`cargo run --release -p crossdb-runtime-demo [-- --work <dir>] [--fio <path>] [--size 256m] [--ramp 1] [--runtime 5] [--cores 4]` runs four parts, in `runtime-demo/` under the current directory by default:

1. the probe: which completion interface the machine has (io_uring on Linux 6.1 or later, IOCP on Windows), and forcing the other one is refused;
2. 4 KiB direct random reads, 32 in flight on one pinned core, on the native reactor and the fallback, then fio for the same job and the ratio (if fio is not installed, the part says so and passes);
3. the seeded simulation of the `mixed` workload run twice, equal to its golden trace; another seed; a deadlock caught;
4. the same workload on the real runtime and each core's metrics.

`crossdb-runtime-demo digests` prints the digest of every golden trace from a fresh run; `crossdb-runtime-demo traces --out <dir>` also writes the files (CI compares them across the three legs).

`cargo run --release -p crossdb-bench -- gate --file <path> [--size 1g] [--ramp 5] [--runtime 30] [--fio fio] [--threshold 0.80] [--summary <file>]` creates the file with random data if needed, runs fio (`randread`, 4 KiB, `direct=1`, `iodepth=32`, `numjobs=1`; `io_uring` on Linux, `windowsaio` on Windows), then CrossDB's benchmark, and exits 1 below the threshold. `crossdb-bench randread --file <path> [--reactor auto|io_uring|iocp|fallback]` runs CrossDB's side alone. fio is a test-only reference tool (CLAUDE.md rule 12): on Ubuntu `sudo apt-get install fio`; on Windows the official MSI from the [axboe/fio releases](https://github.com/axboe/fio/releases). The file must be on a local disk that supports direct I/O.

Golden traces live in `crossdb/crates/crossdb-rt/golden/runtime-trace/v1/`. A missing one is written only by `CROSSDB_WRITE_GOLDEN=1 cargo test -p crossdb-rt --test trace_golden`; existing files are never overwritten.

### Formats: the registry, golden files and the format gate (DB 10)

The policy is on [CrossDB Storage Format, "Format policy"](CrossDB-Storage-Format#format-policy). From `crossdb/`:

- `cargo run -p crossdb-policy -- formats` runs the static checks: every line of `formats.txt`, its crate, wiki page and anchor, golden directory and source files, every golden directory's `DIGESTS`, and golden files outside a registered directory. `--root <dir>` points at another workspace, and `--github` adds GitHub annotations.
- `--base <commit>` (for example `--base origin/main`) also compares with that commit through `git`. A changed or deleted golden file fails; a moved one with the same bytes passes, and so does a `DIGESTS` file that only grew. A change to a format's source files fails unless the wiki page and the golden directory change too, or a commit since the base carries the trailer `Format-unchanged: <id>/<version> <reason>`. CI runs it with the PR's base commit.
- `--write-digests` appends a `<file> len=<n> xxh64=<hex>` line to `DIGESTS` for every golden file that has none. It never rewrites an existing line.
- `cargo test -p crossdb-golden` decodes every registered format version's golden files.
- `cargo run --release -p crossdb-bench -- format` times the page header check (`PagePrefix::read` and the version dispatch) and the CRC32C of the same bytes at 4–64 KiB, in 31 interleaved rounds on a pinned CPU. For each case it prints the overhead over the CRC32C with a 99% interval (`overhead: ...` lines). `--summary <file>` appends a markdown table.
- `cargo run --release -p crossdb-format-demo` runs three parts and exits 1 if one does not behave as expected: the registry and corpus with the per-version counters; a deliberately broken `seq-pack/1` decoder, caught with its file, offset and field; and an edit to a committed golden file, rejected by the gate. The edit is made in a temporary `git worktree` in the system temp folder, which is removed afterwards. The demo needs `git` on the `PATH`.

The pull request template (`.github/pull_request_template.md`) has the format-change checklist.

### Benchmarks and the regression gate (DB 9)

How the harness works is on [CrossDB Architecture](CrossDB-Architecture#the-benchmark-harness-and-regression-gate-db-9); the result files are specified on [CrossDB Bench Result Format](CrossDB-Bench-Result-Format). From `crossdb/`:

- `cargo run --release -p crossdb-bench -- run` runs every suite (`harness`, `prims`, `format`, `randread`, `fuzz`); `--suite <name>` picks one, and can be repeated. It prints one line per benchmark and the rule 8 `metric=bench.result` lines. The harness flags are `--cpu 0`, `--quick` (31 shorter rounds), `--rounds N`, `--seed N`, `--plant <suite/name>=<percent>` (a planted slowdown, repeatable), `--busy-limit 0.10` and `--threshold 0.05`.
- `--results <dir>` judges the run against the earlier runs of this machine's class in `<dir>/<class>/` and stores the run file there; it prints a `bench.verdict` line per benchmark and exits 1 on a regression. `--commit <sha> --date <text>` name the run as the nightly does; without them it is `local-<unix seconds>`. A checkout of the `bench-results` branch (`git worktree add <dir> bench-results`) is the nightly's tree.
- `--fio <path>` adds the paired fio gate to the `randread` suite (9 pairs, about 10.5 minutes); it exits 1 when the gate fails. fio must be installed (see the runtime demo above), and the 1 GiB file goes in the system temp folder, which must support direct I/O.
- A benchmark run needs a quiet machine: one that is more than 10% busy before or after the run makes it noisy, and a noisy run is stored but not judged.
- `cargo run --release -p crossdb-bench-demo [-- --results <dir>] [--quick]` runs four parts and exits 1 if the planted slowdown is not flagged: the machine's fingerprint, class and clock costs; the `format` suite run twice, with each benchmark's two medians and how many agree within 2%; two more runs to make a baseline, then a run with 10% planted in `format/check + match [hw, 4KiB]`, judged against it; and the command that charts the result. It takes about 3 minutes; the results tree is in the system temp folder unless `--results` is given.

From the repository root, `tools/Crossdock.TermRecord` draws the charts, as SVG and PNG:

```
dotnet run --project tools/Crossdock.TermRecord -- chart history --results <tree> --class <class> --bench "<suite/name>" --out <path> [--last 30]
dotnet run --project tools/Crossdock.TermRecord -- chart bars --run <run file> [--suite <name>] --out <path>
```

`history` shows one benchmark on one class across its stored runs (the last 30): each run's median with its 99% interval, the pass zone (the newest baseline median plus or minus its threshold), points coloured by verdict, flagged runs ringed and accepted runs marked "A". `bars` shows every benchmark of one run against the median of the hardware limit that bounds it.

The nightly (`.github/workflows/crossdb-bench.yml`) needs the `LINEAR_API_KEY` secret (see [Repository automation](#repository-automation)) for its `store` job, and, to add the self-hosted runner, the repository variable `CROSSDB_BENCH_SELF_HOSTED` set to `true` with a runner labelled `self-hosted`, `linux`, `crossdb-bench`. Its `store` job runs `tools/Crossdock.PostMerge`:

```
dotnet run --project tools/Crossdock.PostMerge -- bench-decisions --results <tree>             # closed tickets -> accepts.txt
dotnet run --project tools/Crossdock.PostMerge -- bench-triage --results <tree> --new <dir>    # flagged runs -> Linear tickets
```

Both need `LINEAR_API_KEY` and `REPO_URL` in the environment. To accept a regression, close its ticket ("DB perf: regression in <benchmark> on <class>", under JAM-725) as Done with the label "Accepted regression"; close it as Canceled if it is not a regression, or as plain Done once fixed in code. The next nightly writes the accept records.

### Unicode: data, tables and the demo (DB 24a)

The design is on [CrossDB Architecture, "Unicode"](CrossDB-Architecture#unicode-db-24a) and the accepted collation names on [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference#collations). From `crossdb/`:

- `cargo run -p crossdb-ucdgen -- generate` reads `data/unicode/18.0.0/` and `data/cldr/49/` and writes `crates/crossdb-unicode/src/generated/`. It stops with an error if a file is missing or does not parse (an LFS pointer left in place of a file does not parse; the read error suggests `git lfs pull`), if the UCD is not final, or if it meets a casing context or tailoring rule it does not understand.
- `cargo run -p crossdb-ucdgen -- check` regenerates the files in memory and fails, naming the file, if a committed one differs. CI runs it on every leg.
- `cargo test -p crossdb-unicode` runs the conformance tests: every line of the three UAX 29 break test files, CaseFolding.txt and the simple mappings of UnicodeData.txt, (DB 24b) the identifier classes ID_Start, ID_Continue, XID_Start, XID_Continue and Pc for every code point from U+0000 to U+10FFFF (`tests/ident_data.rs`), and (DB 24) every line of NormalizationTest.txt, the four UCA and CLDR CollationTest files, each tailoring's rules, ICU 79.1's `collationtest.txt` relations, and the `uca-sortkey/1` golden files. `CROSSDB_UNICODE_WRITE_GOLDEN=1 cargo test -p crossdb-unicode --test golden` rewrites the golden files and their DIGESTS; a format version's committed files are frozen (rule 14), so this is only for a new version.
- `cargo run --release -p crossdb-unicode-demo` prints ten scenes (`--scene N` prints one) and exits 1 if a row does not match the standard. DB 24 added scenes 6 to 10: equality under collations beside byte and NFC equality, with the NormalizationTest count; language order under six CLDR tailorings beside the root; sort keys and the four CollationTest files; one `TEXT` index's rows in key byte order under four collations; and the telemetry through DB 11's console exporter. `--repl` reads words and `:c <collation>` lines and prints each word's NFC form and sort key, then their order. The first five scenes: case rules, segmentation (with the break test pass counts), collation names (resolved and rejected), version flagging, and (DB 24b) identifiers: tokens checked with CrossQL's UAX 31 identifier rule, characters whose ID and XID properties differ, and the number of scalar values with each identifier class against the UCD's totals. Characters the recorder's font cannot draw (emoji, Devanagari, combining marks) are printed as `{U+XXXX ...}`.

### Types, records and keys (DB 23)

The design is on [CrossDB Architecture, "Types and record encoding"](CrossDB-Architecture#types-and-record-encoding-db-23) and the formats on [CrossDB Storage Format](CrossDB-Storage-Format#values-and-types-db-23).

- `cargo test -p crossdb-types` runs the unit tests, the float core against the hardware, every binary16 pattern, the time zone transitions and the golden files (`tests/golden.rs`). The wide-float tests take about 40 seconds in a debug build (38 s on the Windows machine used for JAM-750).
- `cargo run -p crossdb-tzgen -- generate` reads `data/tz/2026f/` and writes `crates/crossdb-types/src/time/generated_tz.rs`; `check` regenerates it in memory and fails if the committed file differs. CI runs `check` on every leg. A new tzdata release is a new folder under `data/tz/`, its checksum in `data/README.md`, and a changed path in the generator.
- `cargo run --release -p crossdb-types-demo` prints six steps: type names, exact numbers, a row byte by byte (with one byte damaged), values sorted by key bytes, a New York gap and overlap under each policy, and UUIDv7 values through a clock that goes back.
- Interactive: `cargo run -q -p crossdb-types-demo -- encode "<type>" "<value>"` prints the canonical text, the `row-record/1` bytes of a one-column row and the `row-key/1` bytes ascending and descending, each decoded back. Try `encode "DECIMAL(10,2)" 1.5`, `encode FLOAT64 -0`, `encode "TEXT ARRAY" "ARRAY['a', NULL]"`, `encode "TIMESTAMP WITH TIME ZONE" "2026-12-09T10:00:00Z"`, or a bad value such as `encode INT8 128`. `cargo run -q -p crossdb-types-demo -- zone Europe/London "2026-03-29 01:30:00"` converts a local time under each gap and overlap policy.
- The .NET value types (`ExactDecimal`, `Int256`, `Float128`, ...) are tested with `dotnet test --filter "FullyQualifiedName~Crossdock.Tests.Types"`, including against the Rust golden files.

### Errors and telemetry demo (DB 11)

The design is on [CrossDB Architecture, "Errors, diagnostics and telemetry"](CrossDB-Architecture#errors-diagnostics-and-telemetry-db-11) and the codes on [CrossDB Error Codes](CrossDB-Error-Codes). From `crossdb/`:

- `cargo run -p crossdb-errgen -- generate` rewrites the Rust table, `src/Crossdock.Infrastructure/CrossDb/CrossDbCodes.g.cs` and `docs/wiki/CrossDB-Error-Codes.md` after `errors.txt` changes. `cargo run -p crossdb-errgen -- check` fails if they differ; `check --base origin/main` also fails if a code was removed, renamed, reused or changed. To retire a code, replace its line with `retired <Name> <JAM-N>`.
- `cargo run -p crossdb-diag-demo -- --dir <scratch>` prints three scenes and exits 1 if one does not behave as specified:
  1. a file of four checksummed pages with one bit flipped: the read fails with `PageChecksumMismatch (XX001)` and the file, page and both checksums; the page is quarantined; a second read is refused with `PageQuarantined`; after reopening the log the page is still quarantined;
  2. a workload under an incoming W3C `traceparent`: console `key=value` lines (an event, nine spans sharing the caller's trace id, a counter and a histogram), written to an OTLP file and read back;
  3. the error-code registry, and the check refusing a renamed code.

  `<scratch>` (default: a new folder in the system temp directory) keeps the files, so you can then try the tool by hand:
  - `cargo run -p crossdb-diag-store -- dump <scratch>/scene-1` prints the quarantine log;
  - `cargo run -p crossdb-diag-store -- quarantine list <scratch>/scene-1`, then `quarantine release <scratch>/scene-1 orders.cdb 2 "restored from backup"` and `list` again. `release` takes the directory's data-directory lock (`crossdb.lock`, DB 17a) first, so while another process holds the directory it is refused with `DirectoryInUse (55006)` naming the holder; `list` only reads and works either way;
  - `cargo run -p crossdb-diag-store -- dump <scratch>/scene-2/telemetry` prints every record of the OTLP file;
  - with `protoc` and an opentelemetry-proto v1.12.0 checkout at `<proto>`: `protoc -I <proto> --decode=opentelemetry.proto.collector.trace.v1.ExportTraceServiceRequest opentelemetry/proto/collector/trace/v1/trace_service.proto < <scratch>/scene-2/telemetry/traces.pb` decodes the same trace payload with Google's tool.
- `cargo test -p crossdb-diag --test otlp_protoc` checks the encoder against `protoc` when `CROSSDB_PROTOC` and `CROSSDB_OTLP_PROTO` are set, and skips otherwise (CI sets `CROSSDB_REQUIRE_PROTOC=1` on Linux, so it cannot skip there).
- .NET: `dotnet test --filter "FullyQualifiedName~CrossDbExceptionTests"` checks the generated C# code table and the exception mapping.

### CrossQL: grammar, corpus and reference page (DB 167)

The specification is [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference). From `crossdb/`:

- `cargo run --release -p crossdb-crossql-corpus -- check-grammar` checks `crates/crossdb-crossql/grammar/crossql-1.ebnf` (LL(1) with its listed exceptions, the reserved words) and runs every corpus case through the grammar. It took 11 seconds in a release build on the development machine (Windows 11, measured once with `time`); a debug build is much slower.
- `cargo run -p crossdb-crossql-corpus -- check-corpus` checks the corpus files in `testing/crossdb-crossql-corpus/golden/crossql-corpus/v1/`.
- `cargo run -p crossdb-crossql-corpus -- render-grammar` rewrites the generated sections of the reference page after the grammar or the error catalogue changes; `render-grammar --check` fails if they differ. CI runs the check.
- While editing the grammar: `keywords` prints the NonReservedWord rule to paste into the grammar, `why-conflict RULE` shows the token sequences that still predict more than one branch, `why-follow RULE TOKEN` where a token enters a rule's FOLLOW set, and `why-reserved WORD...` the conflicts that keep words reserved.
- `cargo run --release -p crossdb-crossql-demo` runs the three checks above on copies in memory and prints five parts: the checks passing (with the cases per family), then three breakages, each caught by one check (an LL(1) conflict from PostgreSQL's `DISTINCT ON` added to `SetQuantifier`, a reject case given a lex error code instead of its parse error code, the reference page out of sync with a changed catalogue message), and last, that every file it read is unchanged. It exits 1 if a breakage is not caught. Its tests take minutes in a debug build, so they are ignored in a normal `cargo test`; run them with `cargo test --release -p crossdb-crossql-demo -- --ignored`, as CI does.

### CrossQL parser (DB 35)

From `crossdb/`:

- `cargo test -p crossdb-crossql` runs the parser's tests: the lexer, the parser and its errors (`tests/parse.rs`), the 50 common mistakes, the printer and fingerprints (`tests/print.rs`), the keyword table (`tests/keywords.rs`; `UPDATE_KEYWORDS=1` regenerates it) and the nesting limit (`tests/depth.rs`).
- `cargo run -p crossdb-crossql-corpus -- check-parser` runs every corpus setup and case through the parser, including the round trip (parse, print, parse again, compare the trees). CI runs it.
- `cargo run --release -p crossdb-parse-demo` prints five scenes and exits 1 if one does not behave as it should: one multi-model query's tree with the span of each node; fingerprints (the same shape gives the same fingerprint); a script of six statements with five mistakes, each reported and recovered from; the whole corpus through the parser; and the parse metrics: 2,200 scripts through `parse_observed`, exported by DB 11's console exporter as `key=value` lines, then checked against what the parser returned (errors by code, statements by dialect, and each distinct-fingerprint estimate within 5% of the exact count). `--scene <1-5>` prints one scene.
- `cargo run --release -p crossdb-parse-demo -- --repl` reads statements and prints, for each, its canonical text, fingerprint and tree, or its errors with their hints. End a statement with `;` or an empty line. `\gql` and `\crossql` set the session dialect, `\metrics` prints the parse metrics of the statements entered so far (through DB 11's console exporter), `\q` quits. Try `SELECT id FORM orders;` (a misspelt `FROM`), `SELECT TOP 5 id FROM t;` (T-SQL), `SELECT * FROM t WHERE a BETWEEN 1 OR 2;`, and two statements that differ only in their values, to compare fingerprints.
- `cargo run -p crossdb-crossql-corpus -- check-binder` binds every corpus case's setups into an in-memory catalog, then binds the case: bind errors must get their code and exact span, other cases must bind with their listed result columns. `gen-functions --check` checks the binder's overload table against `grammar/functions-1.txt` (`gen-functions` without `--check` rewrites it). CI runs both.
- `cargo run -p crossdb-crossql-corpus -- check-lower` lowers every corpus case that binds to DB 37's IR (`crossdb-lower`) and checks that the IR's text reads back canonically; a case that expects a lowering error must get its code. CI runs it.
- `cargo run -p crossdb-crossql-corpus -- check-results` runs every live version 1 case through crossdb-ffi's C ABI exports on a fresh database and compares its outcome with the case's: rows, affected count, or error code and exact span (wiki [CrossDB-CrossQL-Corpus-Format](CrossDB-CrossQL-Corpus-Format#running-results)). A case on the known list must be refused as the list says. CI runs it.
- `cargo run --release -p crossdb-ir-demo` prints five scenes and exits 1 if one does not behave as it should: a pipe query over tables and a property graph lowered to one IR, with each node's properties; four pipe queries whose IR prints the same bytes as their nested SQL with `--no-names`; the golden IR file `graph-03.cxir`, and every golden file read and printed back unchanged, covering all 52 operators; the corpus through lowering (`check-lower`); and 300 statements through `lower_observed`, their `crossql.lower.*` metrics exported by DB 11's console exporter by statement kind and model family. `--scene N` runs one scene. CI runs it.
- `cargo run --release -p crossdb-ir-demo -- --repl` binds and lowers statements against a catalog that starts with the demo's schema (`customers`, `warehouses`, `ships_to`, `customer_orders`, `notes` and the graph `supply`) and keeps each `CREATE`, `ALTER` and `DROP`. For each statement it prints its IR in `crossdb-ir-text/2`, or its error. End a statement with `;` or an empty line. `\gql` and `\crossql` set the dialect, `\metrics` prints the lowering metrics of the statements entered so far, `\q` quits. Try `USE supply MATCH (c:Customer)-[:SHIPS_TO]->(w) RETURN w.city AS city;`, then `FROM customers |> WHERE name = 'Acme' |> SELECT id;`.
- `cargo run --release -p crossdb-plan-demo` prints five scenes and exits 1 if one does not behave as it should: `EXPLAIN` of a join and of a graph `MATCH`, as `crossdb-plan/1` rows and as a tree, every read an index seek; `SCAN POLICY FORBID` refusing a lookup by an unindexed column with `CQ-PLAN-0001`, `SCAN POLICY ALLOW` running it, and `FORBID` planning an index seek after `CREATE INDEX`; an exempt path's lookup reading its table whole, and a query it doesn't cover refused; every declared query path of a DDL script planned under `FORBID`; and the planning metrics of a workload through DB 11's console exporter. Scene 4 needs `--paths <file>`: CI and the recording give it the Messaging schema's DDL, `cargo run --manifest-path ../orm/Cargo.toml -p orm-compile-demo -- check ../src/Modules/Crossdock.Messaging/messaging.cxs --ddl > messaging.ddl` (the summary lines before the first `CREATE` are skipped); without it the scene says how and passes.
- `cargo run --release -p crossdb-plan-demo -- --repl` binds and plans statements against a catalog that starts with the demo's schema (`item`, `stock`, `codes` with its exempt path `by_kind`, `customers`, `warehouses`, `ships_to` and the graph `supply`) and keeps each `CREATE`, `ALTER` and `DROP`. The prompt shows the session's scan policy (`forbid >` or `allow >`). `EXPLAIN` prints the plan as a tree; a query or data change prints its reads (table, access, index and scan check) or its refusal, and any other statement `ok`. End a statement with `;` or an empty line. `\rows` toggles `EXPLAIN` between the tree and its text rows, `\metrics` prints the planning metrics, `\q` quits. Try `SELECT id FROM item WHERE name = 'bolt';` (refused), then `CREATE INDEX item_name ON item (name);` and the same query again, then `EXPLAIN USE supply MATCH (c:Customer WHERE c.id = 'c1')-[:SHIPS_TO]->(w) RETURN w.city;`.
- `cargo run --release -p crossdb-exec-demo` prints four scenes and exits 1 if one does not behave as it should. It fills in-memory tables (`items`, 300,000 `order_lines`, `shipments`, `stock_days`) and runs CrossQL through the binder, lowering, DB 46's planner and DB 41's executor: (1) one query per operator (scan, filter, project and limit; hash join; hash aggregation; sort; window; `MATCH_RECOGNIZE`) on one worker per core, with each result's first rows and the morsels each worker took; (2) a hash join, a hash aggregation and a sort, first with plenty of memory, then with a 256 KiB grant: the same rows either way, each operator's spill bytes and files, the grant never exceeded, and no memory or file left afterwards; (3) a spilling sort on another thread while this one prints its progress (morsels done out of total, rows); (4) the same sort cancelled after 3 of its morsels were read (`CQ-EXEC-0001`, 57014) and again by a 1 ms deadline, each leaving no grant or spill file. `--scene <1-4>` runs one scene.
- `cargo run --release -p crossdb-exec-demo -- --repl` runs typed queries on the same tables. End a query with `;` (it may span lines). Each prints up to 20 rows, the time, the morsels per worker, the peak grant, what spilled (operator, bytes, files) and what was left after the query (always 0 granted and 0 spill files). Commands: `\tables`, `\memory <bytes>`, `\workers <n>`, `\timeout <ms>|off`, `\settings`, `\help`, `\quit`. To test it by hand: `SELECT id, note FROM order_lines ORDER BY note, id;` (no spill), then `\memory 262144` and the same query again (the sort spills runs); `SELECT o.id, s.carrier FROM order_lines o JOIN shipments s ON s.order_no = o.order_no;` (the hash join spills partitions); `SELECT id % 50000 AS b, SUM(qty) FROM order_lines GROUP BY id % 50000;` (the aggregation spills); `\timeout 1` and the sort again (`CQ-EXEC-0001`); `\timeout off` and `\workers 1` to compare the morsels per worker.
- `cargo run -p crossdb-crossql-e2e-demo` prints five scenes and exits 1 if a step does not do what it shows. Every statement goes through crossdb-ffi's C ABI exports (prepare, bind, execute, fetch, `crossdb_changes`) on a fresh database with DB 42's in-memory tables (the `mem-rows` feature) until DB 18's durable storage exists: (1) two tables, an index and rows piped from `VALUES` into `INSERT`, with the rows each changed; (2) an index lookup, a parameter bound by number, a join with an aggregate and a sort, and an `UPDATE` whose changed rows a `SELECT` reads; (3) `EXPLAIN ANALYZE` of a join, with each plan node's `actual_rows`, and of a `DELETE`, which is applied; (4) the default scan policy refusing a full scan and its `EXPLAIN ANALYZE` (`CQ-PLAN-0001`), and an index lookup that runs; (5) errors with their span, pipe step and model: a division by zero at its expression, a key violation at its `VALUES` row, a `NOT NULL` violation at its `NULL`, `START TRANSACTION` refused as not yet built (`CQ-EXEC-0006`) and a misspelt column. `--scene <1-5>` runs one scene, after scene 1's tables. CI runs it.
- `cargo run -p crossdb-crossql-e2e-demo -- --repl` runs typed CrossQL statements through the C ABI on scene 1's tables. End a statement with `;` (it may span lines). Each prints its result table and the rows it changed, or its error with the span, pipe step, model and SQLSTATE. The session forbids full scans, as every session does by default; `SET SESSION SCAN POLICY ALLOW;` allows them. `\help` shows the help and `\q` quits.
- `cargo run --release -p crossdb-operators-demo` prints six scenes and exits 1 if one does not behave as it should. It fills in-memory tables (12 `items`, 3,000 `order_lines` with every 97th item NULL, 400 `stock_days`, a 3-row `price_feed`) and runs CrossQL through the binder, lowering, the planner and the executor, on 4 workers, printing each result's first rows, its plan and its per-operator counters: (1) the same join as a merge join (inputs ordered on the key) and as a hash join, with the same 2,970 rows; (2) `ROLLUP`, `CUBE` and `GROUPING SETS` with `GROUPING()`; (3) `IN`, `NOT IN` and `EXISTS` as values, where the NULL items make `NOT IN` unknown and never true; (4) a moving 7-day `SUM` and `MIN` read from 2 segment trees, matching a self-join that recomputes them; (5) `INSERT` with a default and a generated column, `UPDATE`, `MERGE` and `DELETE` with `RETURNING *`, and a duplicate key refused with 23505 that changes no table; (6) TLP, NoREC and PQS on 100 generated cases each, and the differential runs against SQLite and, with `CROSSDB_PG_ADDR` set, PostgreSQL. `--scene <1-6>` runs one scene.
- `cargo run --release -p crossdb-operators-demo -- --repl` runs typed statements on the same tables, which keep their changes between statements. End a statement with `;` (it may span lines); `UPDATE`, `DELETE` and `MERGE` take a trailing `RETURNING *`. Each prints up to 20 rows, the plan and the per-operator counters (rows in and out, hash entries, build and probe time, sort and merge runs, segment trees, rows written). Commands: `\tables`, `\plan`, `\metrics`, `\help`, `\q`. To test it by hand: `SELECT region, COUNT(*) FROM order_lines GROUP BY ROLLUP (region);` (a grand-total row); `SELECT o.id, i.sku FROM (SELECT id, item FROM order_lines ORDER BY item) o JOIN (SELECT id, sku FROM items ORDER BY id) i ON o.item = i.id;` (a `MergeJoin` in the plan); `UPDATE items SET price = 1 WHERE id = 5 RETURNING *;` (`with_tax` recomputed); `INSERT INTO items (id, sku, category) VALUES (1, 'x', 'gears');` (23505, and `\tables` shows no change).
- `cargo run --release -p crossdb-btree-demo` prints five scenes on one data directory (`--work <dir>`, default `btree-demo`) and exits 1 if one does not behave as it should: splits and tree shape over 20,000 orders in 4 KiB nodes; unique, `INCLUDE` and filtered secondary indexes and range scans both ways; a sorted bulk load against one-at-a-time inserts; an online build while another thread commits, ending identical to an offline build; and a rollback, a crash and recovery, then a prefetched scan. `shell <dir>` reads commands from standard input; `help` lists them.
- `cargo run --release -p crossdb-placement-demo` prints four scenes and exits 1 if one does not behave as it should: an order family read in one leaf of a placement group against about three with separate tables; the co-access tracker and graph bisection bringing pairs read together into one leaf; Holt's forecasts, a scheduler pre-split recorded in the decision journal and undone; and cold leaves compressed with LZ4, with inserts going to their change buffers. `shell <dir>` builds the group in `<dir>/placement-shell`; `help` lists its commands.
- `cargo run --release -p crossdb-doc-demo` prints four scenes and exits 1 if one does not behave as it should: documents stored inline and in `DOC` page chains, surviving a crash; SQL/JSON queries; path and inverted indexes under `SCAN POLICY FORBID`, each query checked against an unindexed copy; and a JSON Schema checking a column. `--scene <n>` runs one. `shell` starts with scene 3's tables, indexes and schema (`SCAN POLICY ALLOW`); end a statement with `;`, and `\help` lists the commands (`\tables`, `\plan`, `\q`).
- `cargo run --release -p crossdb-graph-demo` prints four scenes and exits 1 if one does not behave as it should: `MATCH` and `GRAPH_TABLE` over a property graph, each path mode's count checked against the demo's own enumeration; the CSR adjacency index on disk (a delta, a crash, a rebuild); key-value tables; and wide-column `MAX_VERSIONS` and `|> VERSIONS n`. `--scene <n>` runs one. `shell` starts with scenes 1, 3 and 4's tables and graph (`SCAN POLICY ALLOW`); `\help` lists its commands.
- `cargo run --release -p crossdb-bind-demo` prints five scenes and exits 1 if one does not behave as it should: a pipe query over tables and a property graph, bound, with its result columns, parameter, privileges and relations; twelve expressions and the types the binder gives them, and a collation that follows its column; nine statements with one semantic mistake each, reported with code, SQLSTATE, span and caret; the whole corpus through the binder; and an authorizer that refuses `UPDATE` of one column, then 1,050 statements through `bind_observed`, their bind metrics exported by DB 11's console exporter and checked against what the binder returned. `--scene <1-5>` prints one scene.
- `cargo run --release -p crossdb-bind-demo -- --repl` binds statements against a catalog that starts with the demo's schema (`customers`, `warehouses`, `ships_to`, `customer_orders` and the graph `supply`) and keeps each `CREATE`, `ALTER` and `DROP`. For each statement it prints its kind, result columns, parameter types, privileges and bound relations, or its error. End a statement with `;` or an empty line. `\gql` and `\crossql` set the dialect, `\metrics` prints the bind metrics, `\q` quits. Try `SELECT customer_id, COUNT(*) AS n FROM customer_orders;` (`CQ-QRY-0001`), then add `GROUP BY customer_id`; `SELECT $1 AS x;` (`CQ-TYPE-0002`); and `CREATE TABLE notes (id BIGINT PRIMARY KEY, body TEXT NOT NULL);` followed by a query on `notes`.

### Embedded mode: the C ABI (DB 27)

The library is `crossdb/crates/crossdb-ffi`, built as `libcrossdb.so` (Linux) or `crossdb.dll` (Windows) in Cargo's target directory: `cargo build -p crossdb-ffi` in `crossdb/` writes `crossdb/target/debug/libcrossdb.so`. Its specification is [CrossDB-C-ABI](CrossDB-C-ABI). The C header is `crossdb/crates/crossdb-ffi/include/crossdb.h`. The `test-hooks` feature adds the built-in commands `panic`, `panic shared` and `sleep`; the tests and the demo turn it on, and a product build leaves it off.

- **C driver:** `cargo test -p crossdb-abi-conformance` builds the library with `test-hooks`, compiles `driver/conformance.c` and `driver/header_check.c` against the header (GCC with `-std=c11 -Wall -Wextra -Werror -pedantic` on Linux; MSVC `cl.exe` with `/std:c11 /W4 /WX` on Windows, found through `vswhere`), and runs every `abi` case in both modes.
- **C# driver:** `dotnet test tests/Crossdock.CrossDb.Native.Tests --filter "Toolchain=Rust"`. The test runs `cargo build -p crossdb-ffi --features test-hooks --locked` itself, so cargo must be on `PATH` or named by the `CARGO` variable; it loads the library from `crossdb/target/debug` (or `$CARGO_TARGET_DIR/debug`) through `NativeLibrary.SetDllImportResolver`. `dotnet build` never runs cargo. The layout test needs no library. The .NET job in CI leaves out `Toolchain=Rust`; the CrossDB job runs it on every runner.
- **Lifecycle tests:** `cargo test -p crossdb-ffi --features test-hooks --test lifecycle`.

The demo, `crossdb-ffi-demo`, calls the exports as a C caller would. With no arguments it runs scenes 1 to 4: the version handshake and a refused 2.0 and 1.2 caller; a second process refused with `CROSSDB_IN_USE` and the holder's PID, then opening once this one closes; 35 values, one per DB 23 type a parameter can carry, round-tripped through `roundtrip $1`, and the graph and document kinds from `kinds`; and a panic poisoning one connection while another keeps working, then `panic shared` poisoning the database, with the metrics line. Each scene ends "behaved as it should", and the demo exits 1 otherwise. `--scene 5` runs the two drivers' tests above. CI runs scenes 1 to 4.

`shell [<dir>]` opens `<dir>` (default: a fresh temporary directory, removed on exit) and reads commands: `roundtrip <TYPE> <text>` (the text is the last word, so it can't contain a space), `cmd <built-in command>`, `sql <CrossQL>`, `conn <name>` (switches connection, connecting the first time; the start is `main`), `status`, `help` and `quit`.

### The primitives demo, benchmarks and rivals (DB 4)

`cargo run --release -p crossdb-prims-demo [-- --vectors <file>] [--elements <n>]` prints four parts and exits 1 if a check fails:

1. the SIMD dispatch: the CPU features found and missing, the tiers available, the tier each kernel family uses, and the `prims.dispatch` event line;
2. the shared vector file `crossdb/vectors/hashes-v1.txt` (written by .NET) checked by Rust, line by line per algorithm;
3. throughput per kernel and tier (best of 3 runs of at least 100 ms);
4. an epoch-reclamation run (4 readers, 4 writers) that checks every replaced node is freed exactly once and never while readable.

The 10^8-input differential tests are ignored in a normal `cargo test`, which runs a smaller sample on every tier; run them with the command above. Each prints `differential: <kernel> <type> <tier> inputs=<n> seed=<seed>`; CI runs them on all three legs and puts those lines in the run summary.

`crossdb-bench prims` benchmarks every hot path on each tier and the hardware limits that bound them (memory read bandwidth from L1 to DRAM, the `crc32` instruction's throughput, a cross-core ping-pong), with interleaved rounds on a pinned CPU. `--only` takes a group name; `--summary <file>` appends a markdown table.

The head-to-head against the approved rivals (CLAUDE.md rule 17) is outside the workspace, in `benchmarks/crossdb-rivals/`, and runs on Linux (WSL Ubuntu 24.04 was used) with g++, clang, cmake, make and NASM installed:

```
bash benchmarks/crossdb-rivals/fetch.sh      # pinned rival sources into vendor/ (git-ignored); DuckDB's prebuilt library too
bash benchmarks/crossdb-rivals/run.sh [--cpu 0] [--quick] [--only hash|unpack|varint|bitset|column|memory] [--summary <file>]
```

`run.sh` builds the rivals once (`build.sh`, each with `-O3 -march=native`, its strongest build), builds the harness and CrossDB for the baseline x86-64 CPU, as CrossDB ships (its kernels pick their tier at run time), checks that every rival returns the same output as CrossDB, then times them on DB 9's runner (since JAM-999): each case warms up until steady, then 11 rounds of about 4 ms (5 of 1 ms with `--quick`) run in a seeded shuffled order, with the clock's own cost subtracted. It prints one `bench:` line per case, ending in `steady=` (`false` when the warm-up reached its cap first) and `warmup_ms=`, and a table with CrossDB, the fastest rival and the speed-up. Rows labelled `crossdb@<tier>` time one CrossDB tier on its own. `CROSSDB_RIVALS_NATIVE=1 bash benchmarks/crossdb-rivals/run.sh` builds the harness with `-C target-cpu=native` instead, in its own target directory; the varint-simd crate only uses SIMD when its target features are enabled at compile time, so its rows count only in that build. `sweep-crc32.sh` reruns the sweep that chose the CRC32C variant in `crc32-variant.txt`.

### Unicode table spike: designs and the ICU head-to-head (JAM-942)

The table design prototypes are in `crossdb/testing/crossdb-unicode-tables`. `cargo test -p crossdb-unicode-tables` checks every design against the property tables for all 1,114,112 code points, and checks that the corpus generator reads the 100 "modern" CLDR 49 locales.

The head-to-head against ICU4C 79.1 and ICU4X 2.4 (test-only, never shipped) is outside the workspace, in `benchmarks/crossdb-unicode-rivals/`, and runs on Linux with clang and make installed (WSL Ubuntu 24.04 and the GitHub runner images were used):

```
bash benchmarks/crossdb-unicode-rivals/fetch.sh             # ICU4C at release-79.1 (pinned commit) into vendor/ (git-ignored)
bash benchmarks/crossdb-unicode-rivals/run.sh [--cpu 1] [--quick] [--seed <n>] [--run <k>] [--out <raw file>]
bash benchmarks/crossdb-unicode-rivals/runs.sh <out dir> [cpu] [runs]   # the spike protocol: 10 processes, then the summary
```

`run.sh` builds ICU4C once (`build.sh`: static, clang `-O3 -march=native`, its strongest build) with a small C shim that builds each CodePointTrie with ICU's own builder from our values. It then builds the Rust harness for the baseline CPU, as CrossDB ships, and times every case on the pinned CPU with DB 9's runner (`crossdb_bench::harness::runner`): warm-up until steady, rounds in a seeded shuffled order, the clock's read cost subtracted; 7 rounds of a 4 ms target per process (3 of 1 ms with `--quick`). Each line of the raw file is one case of one process. `summarize <raw file> [--chart <csv>]` prints the mean of the per-process medians per case, Student-t 99% confidence intervals, and the speed-up over the proven design; `--chart` also writes the input of TermRecord's `chart` command, and a last section gives paired speed-ups: per process, the baseline's time over the design's (both measured in the same process, so differences between runner CPUs cancel).

`bash benchmarks/crossdb-unicode-rivals/demo.sh quick` runs the harness with 1 MiB corpora and prints the primary case's rates; `demo.sh summary <x86-64|arm64>` prints the GitHub run's primary case and paired speed-ups from `docs/proof/media/JAM-942/raw-<arch>.txt`. They are the steps of the spike's visual demo.

The spike's own runs were made on GitHub: `.github/workflows/unicode-rivals.yml` runs the 10 processes as 10 parallel jobs on x86-64 (`ubuntu-latest`) and 10 on Arm (`ubuntu-24.04-arm`), each on its own runner VM and each building ICU4C itself, and a summary job writes `summary-x86-64.md` and `summary-arm64.md` into the artifact `unicode-rivals-summary`. It runs every night at 05:17 UTC and on demand, never on a push (JAM-1001). It is not a required check.

**Result (run 48354803789 at `ba304e6`, 2026-12-09, timed with DB 4's loop before the move to DB 9's runner; not rerun):** the combined record (one 12-byte record per distinct set of the ten properties) met rule 18 on both architectures, 1.65× (x86-64) and 1.93× (Arm) the proven design, and the user adopted it. See the [spike report](https://github.com/JesterXane/crossdock/blob/main/docs/spikes/unicode-tables.md).

### The C ABI transport spike (JAM-951)

Spike JAM-951 compares ways for a .NET caller to reach a CrossDB engine core through the C ABI. Its report is [`docs/spikes/ffi-async-transport.md`](https://github.com/JesterXane/crossdock/blob/main/docs/spikes/ffi-async-transport.md).

- **Rust side:** the test crate `crossdb/testing/crossdb-ffi-spike`, a `cdylib`. `cargo test -p crossdb-ffi-spike` runs its exactly-once tests. Miri runs them only in the nightly GitHub workflow `crossdb-nightly.yml` (rule 21), which picks the crate up from `crossdb-policy unsafe-crates`; never run it locally.
- **.NET side:** `benchmarks/Crossdock.CrossDb.Transport.Spike`. It is not in `Crossdock.slnx`, so `dotnet build` at the root and CI skip it.
  - Building it runs `cargo build -p crossdb-ffi-spike --release --locked` in `crossdb/` and copies the library next to the program.
  - It finds cargo on `PATH` or in `~/.cargo/bin`. Set `-p:CargoExe=<path>` to use another one.
  - It uses Disruptor-net 6.0.1, which is on rule 12's list for this spike only.

```
dotnet run -c Release --project benchmarks/Crossdock.CrossDb.Transport.Spike -- check   # .NET-side correctness of every protocol
dotnet run -c Release --project benchmarks/Crossdock.CrossDb.Transport.Spike -- info    # CPUs picked, counter rate, stamp cost, hardware limit
dotnet run -c Release --project benchmarks/Crossdock.CrossDb.Transport.Spike -- demo    # 5 short rounds of the 1x1 shape, a table and a verdict
dotnet run -c Release --project benchmarks/Crossdock.CrossDb.Transport.Spike -- run [--runs 30] [--ops 1000000] [--warmup 50000] [--scenarios 1x1,64x1,1x8,1x64,64x8,64x64] [--designs key,key] [--seed 951] [--max-payload 64] [--spin-ns 50000] [--engine-cpu N --caller-cpu N --sibling-cpu N] [--out DIR] [--label NAME]
dotnet run -c Release --project benchmarks/Crossdock.CrossDb.Transport.Spike -- merge --in DIR --out DIR [--seed 951]   # one report per runner from many jobs' files
```

`run` writes `summary.md` (the tables, with 99% bootstrap intervals and the rule 18 verdict against the proven design), `runs.csv` (one line per design, shape and run) and `meta.txt` (the machine, its counter, stamp cost and hardware limit, under `--label`) to `--out`, which defaults to `./transport-spike-results`. `merge` reads every folder under `--in` holding `runs.csv` and `meta.txt` and writes one report per label. A build with `-p:CrossDbSpikeSkipNative=true` skips cargo, which is enough for `merge`.

- **Measurements run on GitHub, never on the dev machine,** where other agent sessions build at the same time: `.github/workflows/crossdb-transport-spike.yml` (see [Continuous integration](#continuous-integration)). A local `run` or `demo` is a smoke test only; its numbers are not results.
- On Linux the same commands work; the kernel rivals use io_uring and `eventfd` there.
- Under rule 20 the final measurement and transport choice are deferred to the final-phase ticket JAM-997.

## ARCH

ARCH is a separate Cargo workspace in `arch/` ([Architecture](Architecture#service-catalog-and-fitness-functions-arch-1)). Today it holds the service descriptor format and the architecture fitness functions (ARCH 1), the contract IDL with its C# and Rust generator (ARCH 7a), the service chassis (ARCH 4), the golden-path service template with its rule test kit (ARCH 5), and the internal RPC protocol with its Rust and C# codecs (ARCH 7). From `arch/`, the checks CI runs:

```
cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- check --root ../arch
cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- formats --root ../arch
cargo build --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
cargo test --workspace --locked
cargo run -p arch-fitness -- check --root ..
cargo run -p arch-fitness -- pages --root .. --check
cargo run -p arch-idlgen -- check --root ..
```

- `arch-fitness check --root <repo> [--github]` checks every `service.cxd` against the real `.csproj` and Cargo references. It prints one line per finding, `file:line:column: code: message`, and exits 0 when there is none, 1 when there are findings and 2 on a usage or I/O error. `--github` also prints GitHub error annotations.
- `arch-fitness pages --root <repo>` rewrites `docs/wiki/Context-Map.md` and `docs/wiki/Services.md` from the descriptors, and `docs/wiki/Problem-Types.md` from the chassis's problem tables (ARCH 4) and every `problems.cxp` catalog (ARCH 5). With `--check` it writes nothing and exits 1 if any is out of date. After changing a descriptor or a problem table, run it without `--check` and commit the pages.
- **Adding a project under `src/`:** add a `service.cxd` next to its `.csproj` ([ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format)), then run both commands.
- **The demo:** `cargo run -q --release -p arch-fitness-demo -- [all|green|undeclared|removed|cycle|tier|map]` runs `arch-fitness` on the repository, then on temporary copies of its project files and descriptors with one break each (an undeclared dependency, a declared one removed, a cycle, a tier-1-to-tier-3 sync call), then prints the Context Map of a copy with two example relationships. It exits 0 when every step behaves as shown; the repository is never changed.
- **Contracts** ([ARCH Contract IDL Format](ARCH-Contract-IDL-Format)): a contract package is one `contracts/<package>.cxi` file. After adding or changing one, run `cargo run -p arch-idlgen -- generate --root ..` from `arch/` and commit what it writes: for each package, `src/Crossdock.<Package>.Contracts/` (the `.csproj`, `service.cxd` and `<Package>.g.cs`) and `arch/contracts/<package>/` (`Cargo.toml`, `src/lib.rs`, `src/contract.rs`). It writes only the files that change. `arch-idlgen check --root .. [--github]` writes nothing and exits 1 if a `.cxi` file has an error (`path:line:column: code: message`), or if a generated file differs, is missing, or belongs to a package that no longer exists; CI runs it in the ARCH job. `--contracts <dir>` and `--out <dir>` read and write elsewhere. `contracts/` holds `kernel.cxi` and `pim.cxi` (ARCH 2); `arch/Cargo.toml` lists `"contracts/*"` as members.
- **Versions and snapshots (ARCH 2):** after changing a package, bump its version (`package pim 1.2.0;`) by the size its changes need (major, minor or patch; the table is on [ARCH Contract IDL Format](ARCH-Contract-IDL-Format)), run `generate`, then `cargo run -p arch-idlgen -- snapshot --root ..`, which writes `contracts/<package>.api` and refuses a wrong version. `check` fails on a missing or stale snapshot, a wrong version, or a Kernel version with no block in `contracts/kernel.changes` (`## 1.1.0 (YYYY-MM-DD)`, then the reason). If the change touches a package's hand-written C#, or Wire's, `dotnet test tests/Crossdock.ContractIdl.Tests` fails until the C# surface snapshot is rewritten: run it once with `CROSSDOCK_SNAPSHOT_WRITE=1` and commit `contracts/<package>.cs.api` (or `src/Crossdock.Wire/wire.cs.api`). A new Kernel type also fails `The_Kernel_holds_exactly_its_allowed_types`; the Kernel holds no business types.
- **The ARCH 2 demo:** `cargo run -q -p arch-contracts-demo -- [all | --scene N]` runs five scenes in temporary folders: 1, the Kernel and PIM packages generated from `contracts/*.cxi`, byte-identical to the committed ones; 2, an optional field added to PIM's `Item` failing `check` until the minor bump; 3, a business type added to the Kernel needing a `kernel.changes` block and then failing the .NET stability test; 4, `arch-fitness` refusing Orders' reference to the PIM module and allowing `Crossdock.Pim.Contracts`; 5, `BatchLookupTests` printing 7 SQL queries for 1 SKU and for 200. Scenes 3 and 5 need `dotnet` on the `PATH`. CI runs scenes 1 to 4 in the Linux ARCH job. It exits 0 when every scene behaves as shown; the repository is never changed.
- **The contract IDL's golden files:** `cargo test -p arch-idl -p arch-idlgen` checks every `.cxi` in `arch/crates/arch-idl/golden/idl/v1/` against its `.model` or `.error` file and its six generated files. `cargo test -p arch-idl-compile` and `dotnet test tests/Crossdock.ContractIdl.Tests` compile and use the generated sample. After a deliberate change, `ARCH_GOLDEN_WRITE=1` writes missing expected files (never overwrites one); then run `crossdb-policy formats --root ../arch --write-digests`.
- **The ARCH 7a demo:** `cargo run -q --release -p arch-idlgen-demo -- [all|idl|generate|compile|broken|hand-edit]` prints the sample package, generates it into a temporary folder (12 files, each byte-identical to its golden file), runs both compile tests, then shows `arch-idlgen check` rejecting a reused field number and a hand-edited generated file. It exits 0 when every step behaves as shown; the repository is never changed. The `compile` step needs `cargo` and `dotnet` on the `PATH`.
- **The service chassis (ARCH 4):** a Rust service implements `arch_chassis::ServiceModule` and calls `arch_chassis::run`, which listens on the single `tcp` port of its descriptor's `run: ports` (on `0.0.0.0`), or on `CROSSDOCK_LISTEN` (`ip:port`) when set, and stops on SIGTERM, SIGINT or Ctrl+C after draining for up to 30 s ([ARCH Chassis HTTP Format](ARCH-Chassis-HTTP-Format)).
- **The ARCH 4 demo:** build it with `cd arch && cargo build -q -p arch-chassis-demo`. `target/debug/arch-chassis-demo --scene N` (1 to 5, or `all`) starts the demo service in the same process on `127.0.0.1` and a free port and sends real requests: 1, a path parameter over HTTP/1.1 and HTTP/2; 2, problem details (the module's own 404, the chassis's 404 and 405); 3, 413 for content over 1 MiB; 4, readiness 503 then 200 after the 3-second warm-up; 5, a day passing in the simulator in milliseconds. It exits 0 when every response is the expected one. To try it by hand: `target/debug/arch-chassis-demo serve` in one terminal (port 8080), then in another `target/debug/arch-chassis-demo request [--h2] [--addr 127.0.0.1:8080] <METHOD> <PATH> [<JSON>]`, for example `request --h2 POST /items '{"sku":"A-1"}'` or `request GET /health/ready`; Ctrl+C in the first terminal drains and stops it. Any HTTP client works too, for example `curl -i http://127.0.0.1:8080/items/1` or, for HTTP/2, `curl -i --http2-prior-knowledge http://127.0.0.1:8080/items/1` (curl is not part of the project).
- **A new Rust service (ARCH 5):** from `arch/`, `cargo run -p arch-scaffold -- new <name> --root ..` (optional `--context <Name>`, `--owner <team>`, `--tier 1|2|3`, `--port <n>`; defaults: the PascalCase name, `crossdock-core`, 3 and 8080). `<name>` is a lowercase letter, then lowercase letters and digits, at most 32 characters, not taken and not reserved. It writes `arch/services/<name>/` (the crate, `service.cxd`, `problems.cxp`, `<name>.cxs`, `build.rs`, `src/`, `tests/rules.rs` and `tests/contract.rs`) and `contracts/<name>.cxi`, generates the contract package and its snapshots (`.api`, and `.cs.api` through `dotnet test`), adds `"services/*"` to the workspace members with the first service, adds the C# project to `Crossdock.slnx` and to the contract tests, updates `arch/Cargo.lock` offline and regenerates the wiki pages. A failure undoes everything it did. It needs `cargo`, `rustfmt` and `dotnet` on the `PATH`. Then `cargo build` and `cargo test` pass with no edits; `cargo run -p <name>` serves it on its port (or on `CROSSDOCK_LISTEN`). Commit everything it wrote.
- **Drift (ARCH 5):** `cargo run -p arch-scaffold -- drift <name> --root ..` renders the current template with the parameters in the service's `service.cxd` and prints, for each template file, `same`, `differs` (with the template version in the file's first line) or `missing`, then a unified diff per differing file and any extra files. It exits 0 with no differences, 1 with differences and 2 on an error.
- **The rule test kit (ARCH 5):** each scaffolded service's `tests/rules.rs` calls `arch_rulekit::normalization`, `no_database_code`, `query_plans` and `boundary` on its own folder. They check every `<store>.cxs` (one per relational store in its descriptor) with the ORM's compiler (rules 5 and 6) and query checker and planner, and run `arch-fitness` on the repository for the service's own findings (rule 1).
- **The template's snapshot:** `cargo test -p arch-scaffold` compares the template rendered for `foo` with `arch/tools/arch-scaffold/snapshots/foo/` (each file with a `.snap` suffix). After a deliberate template change, bump `VERSION` in `arch/tools/arch-scaffold/src/lib.rs`, run `ARCH_SNAPSHOT_WRITE=1 cargo test -p arch-scaffold` and review the diff. CI also scaffolds `foo` on a clean worktree on x86_64 Linux and runs every ARCH check and `drift` there.
- **The ARCH 5 demo:** `cargo run -q -p arch-scaffold-demo -- [all | --scene N]` works on a copy of the repository in the system's temporary folder (`arch-scaffold-demo/repo`, with its build output in `arch-scaffold-demo/target`): 1, `arch-scaffold new foo`; 2, `cargo build` and `cargo test` of the whole workspace, then `foo`'s rule and contract tests by name; 3, a non-key determinant added to `foo.cxs` failing the normalization test at `foo.cxs:14:3`; 4, the drift report of `foo` made outdated (one file from template `service/0`, one edited by hand), exit code 1; 5, `foo` started on a free port answering `GET /foo/v1/items/sample-1` (200) and `/foo/v1/items/nope` (404 problem details). Scene 1 needs `dotnet`. It exits 0 when every scene behaves as shown; the repository is never changed. To try it by hand afterwards: `cd <temp>/arch-scaffold-demo/repo/arch`, then `CARGO_TARGET_DIR=../../target cargo run -p foo` and, in another terminal, `curl -i http://127.0.0.1:8080/foo/v1/items/sample-1` (curl is not part of the project), or edit `services/foo/foo.cxs` and run `cargo test -p foo --test rules`, or edit any file and run `cargo run -p arch-scaffold -- drift foo --root ..`.
- **RPC (ARCH 7):** [ARCH RPC Format](ARCH-RPC-Format) is the protocol. `arch-idlgen generate` also writes each package's wire code: the Rust crate `arch/contracts/<package>-wire/` (on `arch-wire` and `arch-rpc`) and the C# project `src/Crossdock.<Ctx>.Contracts.Wire/` (on `src/Crossdock.Rpc`), plus `kernel-wire` and `src/Crossdock.Kernel.Wire/` for the Kernel. A Rust service serves a contract with `setup.rpc(Rc::new(<Service>Service(handler)))` in its `ServiceModule::configure`; a C# host registers its implementation of the contract interface in the service container (for example `builder.Services.AddSingleton<IItemCatalog, MyCatalog>()`) and maps it with the generated `app.MapItemCatalog()` (on `RpcEndpoints.Map`), on a Kestrel endpoint with HTTP/2 enabled. The golden files are in `arch/crates/arch-wire/golden/rpc/v1/`: `cargo test -p arch-wire-ref -p arch-wire-compile` and `dotnet test tests/Crossdock.Rpc.Tests` read them all. The real contracts (every Kernel type, every PIM record and request) round-trip through their generated wire packages in `cargo test -p arch-rpc-demo --test contracts` and `dotnet test tests/Crossdock.Rpc.Demo.Tests --filter ContractRoundTripTests`.
- **The C# tests that need Rust:** the cross-language tests in `tests/Crossdock.Rpc.Tests` and `tests/Crossdock.Rpc.Demo.Tests` carry `[Trait("Toolchain", "Rust")]` and run `arch/target/debug/arch-rpc-demo` (or the file `CROSSDOCK_ARCH_RPC_DEMO` names). Build it first with `cd arch && cargo build -p arch-rpc-demo`. Without the binary they are skipped, unless `CROSSDOCK_REQUIRE_RUST_DEMO=1` is set, which makes a missing binary a failure. CI's .NET job leaves them out (`--filter "Toolchain!=Rust"`), and the Linux ARCH job runs them with `--filter "Toolchain=Rust"` after building the binary.
- **The ARCH 7 demo:** build both sides: `cd arch && cargo build -q -p arch-rpc-demo`, and `dotnet build demos/Crossdock.Rpc.Demo` from the repository root (only scene 6 needs it). `target/debug/arch-rpc-demo --scene N` (1 to 6, or `all`) starts the demo service on `127.0.0.1` and a free port and calls it: 1, PIM's `ItemCatalog` from Rust to Rust, with each message printed in hex; 2, the JSON debug mode, a 200 and a problem details answer; 3, a v1 client against a v2 server and the other way round (`sample.cxi` and `sample-next.cxi`); 4, a server stream, a contract error before a stream, and a client stream; 5, a missed deadline and a cancelled call, each dropping the server's handler; 6, the C# demo calling the Rust service and the Rust demo calling the C# service. It exits 0 when every call behaves as shown. CI runs `--scene all` in the Linux ARCH job.
- **Trying the RPC demo by hand:** in one terminal, `target/debug/arch-rpc-demo serve` (port 8080, or `CROSSDOCK_LISTEN`). In another:
  - `curl -s -H 'content-type: application/json' -d '{"sku":"WIDGET-12"}' http://127.0.0.1:8080/pim.ItemCatalog/get_by_sku` prints the item as JSON; `"sku":"NOPE"` gives a 422 problem details answer with the error code `item_not_found` (curl is not part of the project);
  - `target/debug/arch-rpc-demo call pim --addr 127.0.0.1:8080` and `call sample --addr 127.0.0.1:8080` run the Rust client's checks over the binary mode;
  - `dotnet run --project demos/Crossdock.Rpc.Demo -- call --addr http://127.0.0.1:8080` runs the C# client's checks against it.

  The other way round: `dotnet run --project demos/Crossdock.Rpc.Demo -- serve [--port N]` serves `pim.ItemCatalog` from C#, the binary mode over HTTP/2 on port N (default 8081) and the JSON mode over HTTP/1.1 on N+1. Then `target/debug/arch-rpc-demo call pim --addr 127.0.0.1:8081`, or curl on port 8082. Ctrl+C stops either server.
- **Location-transparent clients (ARCH 8):** a host binds each service in an `RpcBindings` table: `new RpcBindings().Local("pim.ItemCatalog")`, `.Remote("pim.ItemCatalog", new Uri("http://127.0.0.1:8081"))`, or `.UseNativeRpc().Native("pim.ItemCatalog", "<path to the Rust service library>")`. Then `services.AddItemCatalogImplementation<MyCatalog>()` (for a local binding) and `services.AddItemCatalog(bindings)` register `IItemCatalog`. The native path needs the library: `cd arch && cargo build -p arch-rpc-demo-native` builds `target/debug/libarch_rpc_demo_native.so` (`.dll` on Windows, `.dylib` on macOS); `CROSSDOCK_ARCH_RPC_DEMO_NATIVE` names it elsewhere. The C# tests that load it are in `tests/Crossdock.Rpc.Native.Tests` and `tests/Crossdock.Rpc.Demo.Tests` (`Toolchain=Rust`).
- **The chatty-interface checks (ARCH 8):** every C# build runs the CXRPC001 analyzer (`src/Crossdock.Rpc.Analyzers`, from the root `Directory.Build.props`), so a loop over a generated contract method that is not `@batch` fails `dotnet build`. For Rust, run `cargo run -p arch-chatty -- check --root ..` from `arch/` (exit 0 clean, 1 on findings, 2 on a usage or read error); CI runs it with `--github`.
- **The ARCH 8 demo:** build `arch-rpc-demo-native` as above and `dotnet build demos/Crossdock.Rpc.Demo`, then `dotnet run --no-build --project demos/Crossdock.Rpc.Demo -- location --scene N` (1 to 3, or `all`): 1, the same `IItemCatalog` checks bound local (strict), remote over loopback and native, with identical output; 2, a call with 5 ms left against a 10 ms minimum budget, refused remotely and locally with no connection opened and no call reaching the implementation; 3, a loop over `GetBySkuAsync` failing `dotnet build` with CXRPC001 and failing `arch-chatty`, while the batch call passes both (it needs `dotnet` and `cargo`). The change-log hop runs as a test: `dotnet test tests/Crossdock.Rpc.Tests --filter ChangeLogHop --logger "console;verbosity=detailed"` prints the callee's change set with the caller's actor and correlation ID, in-process and remotely. CI runs `location --scene all` in the Linux ARCH job.
- **Resilience policies (ARCH 13):** the catalog is `contracts/policies.cxr` ([ARCH Resilience Policy Format](ARCH-Resilience-Policy-Format)). After changing it, run `cd arch && cargo run -p arch-policygen -- generate --root ..`, which rewrites `src/Crossdock.Resilience/Policies.g.cs`, `arch/crates/arch-resilience/src/policies.rs` and `tests/Crossdock.Resilience.Tests/VectorPolicies.g.cs`; `check` fails when they are stale (CI runs it). The shared vectors are replayed by `cargo test -p arch-resilience` and `dotnet test tests/Crossdock.Resilience.Tests`.
- **The ARCH 13 demo:** `cd arch && cargo build -q -p arch-resilience-demo`, then `target/debug/arch-resilience-demo --scene N` (1 to 5, or `all`). Scenes 1 to 4 serve the golden sample catalog on `127.0.0.1` and call it through `ResilientChannel` on the real clock: 1, a dependency that is down opens the breaker and later calls fail fast, without a request, in under 1 ms; 2, after the 2 s open wait, three half-open probes reach the healed dependency and close the breaker; 3, 1,000 failing calls get at most 200 retries, the budget of `standard`; 4, a slow dependency fills its bulkhead of 5 while calls to another dependency go on. Scene 5 runs `dotnet test tests/Crossdock.Resilience.Tests` and MSG 5's `RetryTests`, so it needs `dotnet`. It exits 0 when every check holds. CI runs `--scene all` in the Linux ARCH job.
- **Fuzzing:** `cargo test -p arch-fuzz` runs each target (`service-descriptor`, `msbuild-references`) on 20,000 seeded inputs. `ARCH_FUZZ_ITERS=<n>` and `ARCH_FUZZ_SEED=<n>` change the count and the first seed.
- **Artifacts (ARCH 59):** on a build machine, `arch-artifact keygen --out <key file>` makes a signing key (mode 600) and prints its public key; put that key, one per line, in the node's trusted-keys file. `arch-artifact build --descriptor <service.cxd> --dir <folder> --release <release> --key <key file> --source <dir>` copies the folder's files into a directory source and writes the signed `<dir>/artifacts/<unit>/<release>.cxa` from the descriptor's `run:` section ([ARCH Artifact Format](ARCH-Artifact-Format)). `show` and `verify` (both with `--trusted <file>`) check one. Exit codes: 0 ok, 1 refused, 2 usage or I/O error.
- **The process runner (ARCH 59), Linux only, as root.** `arch-run serve --trusted-keys F --store D --source D --state D --instance-subnet CIDR --first-uid N --max-instances N --socket S --instances-cgroup D [--log-max-bytes N]` is the daemon, meant to run under systemd as two units. The instances live in `arch-run-instances.service`, whose only process is `arch-run hold`, with `Delegate=yes` and `DelegateSubgroup=hold` (systemd 254 or later); `--instances-cgroup` names its cgroup, `/sys/fs/cgroup/system.slice/arch-run-instances.service`. The runner's own unit is plain, with `Wants=` and `After=arch-run-instances.service`, so systemd can start it again while instances run. Stopping the instances unit stops every instance. Before it listens it checks that it is root, that the store and state directories are on one file system, that `/run/arch-run/secrets` is a tmpfs, that it can take over the instances' delegated cgroup with the cpu, io, memory and pids controllers, and that the kernel applies `io.weight` on the disks of the store and state directories (iocost enabled or BFQ); for a device-mapper or md volume, such as LVM or dm-crypt, that means every disk under it, found through `/sys/block/<dev>/slaves`. It refuses to start otherwise. It sets `<state>` and `<state>/roots` to mode 0711 (pass through, no listing: each instance's init passes through to mount its root) and `<state>/instances` and `<state>/logs` to 0700. It reattaches to the instances in `<state>/instances/` ([ARCH Run State Format](ARCH-Run-State-Format)) and writes its metrics as OpenMetrics text to `<state>/metrics.om` every 5 seconds and at exit. SIGTERM or SIGINT stops it and leaves the instances running.
- **The client commands** speak the run API on the socket ([ARCH Run API Format](ARCH-Run-API-Format)): `arch-run start --socket S --id <32 hex> --unit U --release R [--volume /host:/mount[:ro]]... [--secret NAME=/file]...` (a secret's value is read from its file), `stop` and `restart` with `--id` and `--grace-ms N`, `status [--id]` (a table), `watch [--after N]` (one line per event, until the connection ends) and `remove --id`. `start`, `stop`, `restart` and `remove` print one line. A refused request prints its error code and message on standard error and exits 1.
- **The ARCH 59 demo:** `arch-run-demo` (JAM-727) runs the real `arch-artifact` and `arch-run` commands in `/var/tmp/arch-run-demo`. Build it with `cd arch && cargo build -q -p arch-run-demo`, then run `target/debug/arch-run-demo setup` as your own user (it needs cargo with the musl target and the .NET SDK, and builds the static runner, artifact tool, probe and crossdb-server and the self-contained app with its pinned libraries), then `sudo target/debug/arch-run-demo --scene N` for scenes 1 to 8 in order (or `all`), and `sudo target/debug/arch-run-demo clean` at the end. The scenes need root, systemd and cgroup v2 (on WSL, enable systemd in `/etc/wsl.conf`): 1, no container runtime, and BFQ on the demo's disks (the disks under it, for a device-mapper or md volume); 2, a signing key and signed artifacts; 3, the instances unit (`arch-run hold`, `Delegate=yes`, `DelegateSubgroup=hold`) and `serve`'s own unit, started by `systemd-run`; 4, crossdb-server and the app started, with their namespaces, cgroup limits and two HTTP 200 answers; 5, a tampered artifact refused; 6, an OOM kill reported; 7, two instances that see only themselves; 8, the last lines before a crash read with `arch-run log`. Each scene exits 0 only when every command did what it expects.
- **Reading a run log:** `arch-run log --state D --id <32 hex> [--start N]`, as root on the node, prints an instance's run logs ([ARCH Run Log Format](ARCH-Run-Log-Format)) without the runner: each start's unit, instance, start, release and node, then one row per record (`stdout` or `stderr` and the line, `exit` and how the entry ended, `dropped` and the count), and the size of a torn tail, which it never prints. Control characters in a line are printed escaped (`\x1b`). Without `--start` it prints every start in order. Until the logs are shipped to OBS (JAM-727 decision 16), this is how they are read.
- **Recording a seccomp allow-list:** `arch-run record --trusted-keys F --store D --source D --state D --instance-subnet CIDR --first-uid N --unit U --release R --out FILE [--volume ...] [--secret ...]` starts one instance in its own cgroup `/sys/fs/cgroup/arch-run-record/`, lets every system call run while noting it, writes the names to `--out` when the entry exits, and prints the names added to and missing from `arch/tools/arch-run/seccomp/<profile>.<arch>.list`, one list per runtime profile and architecture (`x86_64`, `aarch64`), since each architecture has its own calls. Copy the reviewed names into that list by hand. All four lists are recorded and reviewed (JAM-727 decisions 119, 120 and 126); `serve` refuses a start whose list is empty. Ctrl-C stops the entry; a second Ctrl-C kills it. CI's ARCH job records them on both Linux legs (crossdb-server, the test probe, and the app while it answers `GET /` and `GET /api/pim/v1/items`) and uploads them as the workflow artifacts `seccomp-recorded-lists-x86_64` and `seccomp-recorded-lists-aarch64`. The static-native lists hold crossdb-server's calls only; the isolation tests name the probe's extra calls in its manifests.
- **A host as an artifact** (the PIM host since ARCH 9): an instance's root holds only its artifact's files, so a `dotnet-self-contained` artifact carries the C runtime, the C++ runtime and ICU. After `dotnet publish src/Hosts/Crossdock.Pim.Host -c Release -r linux-x64 --self-contained -o <folder>`, run `arch/tools/arch-run/dotnet-runtime-libs.sh --arch x86_64 <folder>` (or `-r linux-arm64` and `--arch aarch64`): it downloads five pinned Ubuntu 24.04 packages for that architecture, checks their SHA-256 and copies the ten libraries, the program interpreter (`lib64/ld-linux-x86-64.so.2`, or `lib/ld-linux-aarch64.so.1`) and the packages' copyright notices into the folder as regular files ([allowed dependencies](https://github.com/JesterXane/crossdock/blob/main/docs/allowed-dependencies.md), Platform). Then `arch-artifact build --descriptor src/Hosts/Crossdock.Pim.Host/service.cxd --dir <folder> ...` builds the artifact. Needs curl, sha256sum and dpkg-deb.
- **The isolation tests** need root, the musl target (`rustup target add x86_64-unknown-linux-musl`) and a kernel that applies `io.weight`: `cargo build --target x86_64-unknown-linux-musl -p arch-run-probe`, then `sudo ARCH_RUN_PROBE=<that binary> cargo test -p arch-run --test isolation -- --ignored --test-threads 1`. CI runs them last in the Linux ARCH job, after enabling iocost on the runner's disk.
- **The benchmark:** `cargo run --release -p arch-bench` times a full `arch-fitness check` on the repository and on synthetic repositories of 10, 100 and 1,000 modules (5 warm-up runs, 30 measured; median and 99% confidence interval of the median), against reading the same files with `std::fs::read`, and against listing the same folders and then reading them. It is run by hand, not in CI.

## ORM

The ORM's Rust core is a separate Cargo workspace in `orm/` (ORM 1, JAM-958; see [Architecture](Architecture#languages)). So far it holds the gate-proof crate `orm-gates` and its demo (ORM 1), `orm-schema`, the parser and canonical printer of the schema language ([ORM Schema Format](ORM-Schema-Format)), with its demo (ORM 2); and `orm-compile`, the schema compiler (rule 5 and rule 6 checks, the intermediate model and the CrossQL DDL), with its demo (ORM 3). From `orm/`, the checks CI runs (`.github/workflows/orm.yml`):

```
cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- check --root ../orm
cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- formats --root ../orm
cargo build --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
cargo test --workspace --locked
```

- **The demo:** `cargo run -q --release -p orm-gates-demo -- [all|green|registry|unsafe|justified]` runs the gates on the real `orm/` workspace, then on throwaway workspaces in the temp folder built from `orm/`'s own root `Cargo.toml`: one with a crates.io dependency, one with an `unsafe` block and no `// SAFETY:` comment, and one with the same block justified. It exits 0 when every step behaves as shown; `orm/` is never changed.
- **The schema language:** `cargo test -p orm-schema` reads every golden file in `crates/orm-schema/golden/orm-schema/v1/` and compares it with its expected tree and canonical print, or its expected error; checks that every valid file round-trips through the printer; and tests the size, length, depth and number limits. After adding a golden input, `ORM_GOLDEN_WRITE=1 cargo test -p orm-schema` writes its missing expected files (it never overwrites one); review them, then `cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- formats --root . --write-digests` adds their `DIGESTS` lines.
- **The schema demo:** `cargo run -q --release -p orm-schema-demo -- [all|parse|errors|round-trip]` reads the wiki's example file and lists what it declares, refuses five broken files at their line and column, and prints a carelessly written file in the canonical layout and checks `parse(print(x)) == x`. It exits 0 when every step behaves as shown.
- **Checking a schema file:** `cargo run -q --release -p orm-schema-demo -- check <file.cxs>` prints a summary and exits 0, or prints the error as `file:line:column: code: message` with the line and a caret under the column, and exits 1 (2 if the file can't be opened).
- **The schema compiler:** `cargo test -p orm-compile` compiles every golden file in `crates/orm-compile/golden/orm-compile/v1/` (the format `orm-compile 1`) and compares it with its expected model and DDL, or its expected error; every compiler error code must have a failing file. `tests/reserved.rs` checks the copy of CrossQL's reserved words against [CrossQL Reference](CrossDB-CrossQL-Reference). `ORM_GOLDEN_WRITE=1 cargo test -p orm-compile` writes missing expected files, as for `orm-schema`.
- **The compiler demo:** `cargo run -q --release -p orm-compile-demo -- [all|modules|errors|ddl]` compiles PIM's and Messaging's schema files, refuses one schema per check with its located error and rule, and prints the wiki example's DDL. It exits 0 when every step behaves as shown.
- **Compiling a schema file:** `cargo run -q --release -p orm-compile-demo -- check <file.cxs> [--ddl]` prints a summary (and the DDL) and exits 0, or prints `file:line:column: error[code] (rule N): message` with a caret and exits 1 (2 if the file can't be read).
- **The query checker:** `cargo test -p orm-query` checks every golden file in `crates/orm-query/golden/orm-query/v1/` (the format `orm-query 1`) against its expected signatures or error, binds each run text against the schema-qualified catalog, checks `pim.cxs` and `messaging.cxs`, and tests the dynamic builder. `ORM_GOLDEN_WRITE=1 cargo test -p orm-query` writes missing expected files, as for `orm-schema`.
- **The query demo:** `cargo run -q --release -p orm-query-demo -- [all|signatures|errors|policies|modules|dynamic]` prints a schema's declared queries and their typed signatures, refuses a misspelled column, a type mismatch and a full scan at their line and column, refuses policy texts outside their restricted languages, checks the module files, and builds a query at run time. It exits 0 when every step behaves as shown.
- **The code generation demo (ORM 5):** `cargo run -q --release -p orm-codegen-demo -- [all|generate|dirty|views|queries|modules]` shows a schema's table and queries and the Rust generated from them, the dirty bits of loaded entities, views reading rows in place from batches, the typed query functions on an in-memory executor, and PIM's and Messaging's schema files generated and compiled. It exits 0 when every scene behaves as shown; the `scenes` test runs every scene in CI.
- **Generating a schema file's Rust:** `cargo run -q --release -p orm-codegen-demo -- generate <file.cxs>` prints the Rust and exits 0, or prints the located error and exits 1 (2 if the file can't be read). `ORM_SNAPSHOT_WRITE=1 cargo test -p orm-codegen` rewrites the generated-code snapshots for review.
- **Checking a schema file's queries:** `cargo run -q --release -p orm-query-demo -- check <file.cxs>` prints the `orm-query/1` signatures and exits 0, or prints `file:line:column: error[code] (CQ-…): message` with a caret and exits 1 (2 if the file can't be read).

## Continuous integration

[![CI](https://github.com/JesterXane/crossdock/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/JesterXane/crossdock/actions/workflows/ci.yml)

`.github/workflows/ci.yml` runs on every PR into `main` and every push to `main`, once per push (JAM-1001). Its **.NET** job, on Ubuntu:

1. Scan every commit for secrets with [Gitleaks](https://github.com/gitleaks/gitleaks), pinned to a version and checked against its SHA-256. A finding fails the check. `.gitleaks.toml` keeps Gitleaks' default rules and allows one path, `crossdb/data/rfc/rfc8032.txt` (RFC 8032 as published, whose section 7.1 lists Ed25519 test-vector keys; JAM-1021). The scan reads every fetched branch, so a finding on any pushed branch fails every run.
1. Restore, with NuGet packages cached between runs.
2. Build in Release. Warnings are errors.
3. Test. Results appear in the run summary through `GitHubActionsTestLogger`, and coverage is collected with coverlet.
4. Add a coverage summary (ReportGenerator) to the run summary.
5. Upload the TRX results and the coverage report as the `test-results` artifact.

In parallel, the same workflow calls `.github/workflows/crossdb.yml` (the **CrossDB** job) on Ubuntu x86_64, Ubuntu aarch64 (`ubuntu-24.04-arm`) and Windows: install the pinned Rust toolchain (a pinned `rustup-init` checked against its SHA-256), run the CrossDB policy gates compiled with `rustc` alone, build with `--locked --all-features`, clippy (with all features, and the platform crates again without them) and `cargo fmt --check` with warnings as errors, mount network storage on the runner (see [Network storage tests](#network-storage-tests)), run the tests through `crossdb-testreport`, which writes the results and durations per test binary to the run summary and uploads the log as the `crossdb-test-log-<os>` artifact, and run the durability demo against the network storage. **Build and test** needs the .NET, CrossDB, ARCH and ORM jobs, runs unless the run is cancelled, and its steps **.NET result**, **CrossDB result**, **ARCH result** and **ORM result** fail it if any of them did not succeed (GitHub reports a job skipped by a failed `needs:` as a success).

The workflow also calls, in parallel, `.github/workflows/arch.yml` (the **ARCH** job) on Ubuntu x86_64 and Windows: install the pinned Rust toolchain the same way, run `crossdb-policy check` and `formats` against `arch/`, then build, clippy and `cargo fmt --check` with warnings as errors, test, `arch-fitness check`, `arch-fitness pages --check` and `arch-idlgen check` (since ARCH 7a), all with `--github` annotations. On Linux it also builds the C# RPC demo, runs `arch-rpc-demo --scene all` and runs the C# tests that need the Rust demo (`--filter "Toolchain=Rust"`, ARCH 7). The workflow also calls `.github/workflows/orm.yml` (the **ORM** job, since ORM 1) on Ubuntu x86_64, Ubuntu aarch64 and Windows: the pinned toolchain the same way, `crossdb-policy check` and `formats` against `orm/`, then build, clippy, `cargo fmt --check` and the tests (see [ORM](#orm)). `.github/workflows/arch-nightly.yml` runs the ARCH fuzz targets with 10,000,000 inputs each every night at 03:41 UTC and on demand, with a first seed from the date; it is not a required check.

`.github/workflows/crossdb-nightly.yml` runs Miri (twice: plain, then with SSE4.2 enabled) every night at 03:17 UTC and on demand. A failed scheduled run is filed in Linear as "DB nightly failed: CrossDB nightly" (`dotnet run --project tools/Crossdock.PostMerge -- nightly-failure`). It is not a required check.

`.github/workflows/crossdb-bench.yml` runs the CrossDB benchmarks every night at 04:17 UTC and on demand, stores the run files on the `bench-results` branch and files regression tickets in Linear (see [Benchmarks and the regression gate](#benchmarks-and-the-regression-gate-db-9)). Each leg also runs the DB 3 runtime demo, with its random reads against fio. A manual run also records the visual demo on a fresh runner and uploads it as the `crossdb-bench-demo` artifact. A failed scheduled run is filed in Linear as "DB nightly failed: CrossDB benchmarks". It is not a required check.

`.github/workflows/crossdb-transport-spike.yml` (JAM-996) runs the C ABI transport spike's harness, `benchmarks/Crossdock.CrossDb.Transport.Spike` (JAM-951), on GitHub-hosted runners. Benchmarks are not run on the dev machine, where other agent sessions build at the same time. It runs only by hand: `gh workflow run crossdb-transport-spike.yml --ref <branch>`, with optional inputs `runs`, `ops`, `warmup`, `seed`, `shapes`, `designs` and `runners` (`-f name=value`). Until JAM-951 merges, the harness exists only on JAM-951's branch, so the workflow is run against that branch. Its jobs:

- **plan** builds the matrix: each runner asked for (`linux-x86_64` on `ubuntu-latest`, `linux-aarch64` on `ubuntu-24.04-arm`, `windows-x86_64` on `windows-latest`) × each shape. By default that is 3 × 6 = 18 jobs.
- **measure**, one job per runner and shape, builds the harness (its MSBuild target builds `crossdb-ffi-spike` with the pinned Rust toolchain), prints `info`, runs the exactly-once `check`, then `run` for its one shape with every design interleaved. It uploads `summary.md`, `runs.csv` and `meta.txt` (the runner's CPU, counter rate, stamp cost and hardware limit) as the artifact `spike-<runner>-<shape>`. Rule 18 compares designs within a shape, so within one VM; shapes are never compared across jobs.
- **merge** runs the harness's `merge` command over every job's files, recorded with TermRecord. It writes one report per runner to the run summary and uploads the reports and the recording as `spike-reports`. The upload runs even when `merge` fails (`if: always()`), so the recording, which shows the error, is kept (JAM-996 follow-up fix).
- **demo** records the harness's short `demo` with TermRecord on `windows-latest` and uploads it as `spike-demo`.

It is not a required check and stores nothing outside its artifacts.

**Build and test** is a required check on `main`. A PR can merge only when it is green and the branch is up to date with `main`. It checks the build and the tests only and runs no benchmark; the nightly workflows above never start on a push (JAM-1001). A manual run of one can start on any branch once the workflow is on `main`: `gh workflow run <file> --ref <branch>`.

## Secrets

The Claude API key lives in .NET user secrets on your machine, never in the repo. The key will be read as `Anthropic:ApiKey` by the host of the agent module, which does not exist yet (CLAUDE.md rule 3); `Crossdock.App`, which had the `UserSecretsId`, was removed in ARCH 9. Set it from a terminal outside any AI chat, so the key doesn't end up in a transcript:

```
dotnet user-secrets set "Anthropic:ApiKey" "<your key>" --project <the agent module's host>
```

The key is not used yet. Model calls arrive with the agent work (planned).

Two guards keep keys out of the repo. GitHub secret scanning with push protection rejects a push that contains a known key format, and the CI secret scan fails the build if one ever reaches a commit.

## Run

Every module runs as its own process (ARCH 9, [Deployment Modes](Deployment-Modes)). Build the hosts, then start the topology:

```
dotnet build
cd arch && cargo build -p arch-topology-cli -p arch-router
target/debug/arch-topology up ../topology/full-split.cxt --root ..
```

`up` starts the seven hosts from `bin/Debug/net10.0` and arch-router, waits until each is ready, prints a table and runs until Ctrl+C. The PIM API is then at `http://127.0.0.1:8080/api/pim/v1/items` through the router, and its OpenAPI document at `/api/pim/openapi/v1.json`. Each host's output is in `topology/logs/<unit>.log`. `arch-topology check <manifest>` checks a manifest without starting anything; `-- <command>` runs a command once everything is ready and then stops the topology. Ctrl+C or SIGTERM to `up` at any point stops every process it started. The visual demo is `target/debug/arch-topology-demo --scene all`.

A host also runs alone, without a topology, with ASP.NET Core's own configuration, for example `dotnet run --project src/Hosts/Crossdock.Pim.Host`.

On startup the PIM host applies the database migrations. The database is a SQLite file: under the topology, `pim.db` in the unit's data folder (`topology/data/pim/`, git-ignored); alone, `crossdock.db` next to the host's content root; set `ConnectionStrings:Crossdock` to use another file. The first start creates it with the reference data and the 20 demo items. `crossdock.db*` files are git-ignored.

The message broker (the Messaging host) keeps its partition logs as files in `Messaging:DataDirectory`: under the topology, `segments` in the unit's data folder (`topology/data/messaging/`); alone, `data/messaging`, resolved against the content root. The app creates the directory at startup; `data/messaging/` is git-ignored. Each segment file is created at its full size (1 GiB by default), sparse where the file system allows. Compaction memory is capped by `Messaging:Cleaner:OffsetMapBytes` (default 134217728, 128 MiB, in `appsettings.json`): the log cleaner allocates one key map of that size for the whole broker, and compacts in several passes when a log has more keys than fit (about 3.3 million keys per pass at 128 MiB). Allowed values are 640 bytes up to about 2 GiB; the app refuses to start with anything else. Each topic has a directory there, with one directory per partition (see [Messaging Storage Format](Messaging-Storage-Format)). Topics are created through internal commands only: the app has no HTTP endpoint for them yet, so a plain `dotnet run` creates none. Three background services run with the app: the log cleaner (consumed retention, retention and compaction every 5 minutes), the partition auto-scaler (once a second; it only acts on topics that have auto-scaling turned on, and none do by default) and the consumer group coordinator (once a second: session and lease timeouts, rebalances). Consumer groups are created through internal commands only, too; the `__consumer_offsets` topic is created when a group first stores an ack.


### Outbox and inbox settings (MSG 9)

The transactional outbox and inbox (`src/Crossdock.Eventing`) are opt-in per module. No production module uses them yet, so a plain `dotnet run` reads none of these keys; the tests and the messaging demo use them with test-only modules. When a module calls `AddOutbox` or `AddEventHandler`, its settings are read from `<Module>:Outbox:*` and `<Module>:Inbox:*`, where `<Module>` is the module name it passes (`src/Crossdock.Eventing/EventingOptions.cs`). A key that is not set takes its default.

| Key | Default | What it does |
| -- | -- | -- |
| `<Module>:Outbox:PollInterval` | `00:00:01` | How long the dispatcher waits without a commit signal before it looks at the outbox anyway. |
| `<Module>:Outbox:BatchSize` | `500` | Outbox rows read per page, and the most events of one aggregate published in one pass. |
| `<Module>:Outbox:InitialBackoff` | `00:00:00.1` | How long an aggregate is held after its first failed publish; the hold doubles after each failure in a row. |
| `<Module>:Outbox:MaxBackoff` | `00:00:30` | The longest hold. It may not be below `InitialBackoff`. |
| `<Module>:Inbox:MaxAttempts` | `5` | Attempts before a failing event goes to the handler's dead-letter queue (1 to 1,000, the broker's retry-policy limit). |
| `<Module>:Inbox:PruneInterval` | `00:01:00` | How often each handler prunes its inbox: it deletes the positions its queue and dead-letter queue can no longer deliver again, then forgets the messages with no position left that are older than the prune grace. |
| `<Module>:Inbox:PruneGrace` | not set: the handler queue's time retention (`retention.ms`), read from the broker at each prune | How long after handling a message the inbox keeps it at least, even with no position left, so a copy that was in the queue but not yet delivered is still skipped. A queue that deletes nothing by age keeps every message. Retention is a minimum age, so a copy that waits undelivered longer than the grace can still run the handler twice (a known limit; see [Messaging Code Guide](Messaging-Code-Guide#flow-6-pruning-the-inbox)). |
| `<Module>:Inbox:PollBatch` | `10` | The most deliveries a handler takes per poll. |
| `<Module>:Inbox:PollWait` | `00:00:01` | How long a poll waits for a delivery. |
| `<Module>:Inbox:InitialBackoff` | `00:00:00.1` | How long a handler runner waits after a failure that is not the handler's (the database or the broker threw); the wait doubles after each failure in a row. |
| `<Module>:Inbox:MaxBackoff` | `00:00:30` | The longest wait. It may not be below `InitialBackoff`. |

Durations use the .NET "c" (constant) `TimeSpan` format and must be positive; counts are whole numbers from 1 to 100,000. Any other value throws an error that names the key when the setting is first read, which is when the dispatcher or the handler runner is created at host start (`EventingOptions.cs:28-29, 62-63, 73-74, 92-114`; `EventingServiceCollectionExtensions.cs:28, 55`).

### PIM API (`/api/pim/v1`)

| Request | Returns |
| -- | -- |
| `GET /api/pim/v1/items?limit=100&cursor=…` | A page of items in Id order and `nextCursor` (null on the last page). `limit` defaults to 100, maximum 1000. Pass `nextCursor` back as `cursor` for the next page. |
| `GET /api/pim/v1/items/{id}` | One item with its descriptions and pack levels |
| `GET /api/pim/v1/items/by-sku/{sku}` | The same, by SKU |
| `GET /api/pim/v1/items/{id}/conversions?qty=3&from=CASE&to=EA` | The quantity converted between two of the item's levels |
| `GET /api/pim/v1/items/by-sku/{sku}/conversions?qty=3&from=CASE&to=EA` | The same, by SKU |

Every failure is a Problem Details response (RFC 9457) with a `code` and a `traceId`: `ItemNotFound` (404), `InvalidLimit`, `InvalidCursor`, `InvalidItemId`, `InvalidQuantity` and `UnknownUnit` (400), `UnitNotSupportedByItem` and `QuantityOutOfRange` (422). Anywhere in the app, an unmatched route is `RouteNotFound` (404) and an unhandled exception is `InternalError` (500), with no exception details.

Example:

```
curl "http://localhost:5000/api/pim/v1/items/by-sku/HK-1001/conversions?qty=3&from=CASE&to=EA"
```

The port depends on your launch profile; `dotnet run` prints it.

### Database migrations

Migrations live in each module (`src/Modules/Crossdock.Pim/Data/Migrations`, `src/Modules/Crossdock.Messaging/Data/Migrations`). `dotnet-ef` is a local tool. To add a PIM migration (for Messaging, use `src/Modules/Crossdock.Messaging` for both projects):

```
dotnet tool restore
dotnet ef migrations add <Name> --project src/Modules/Crossdock.Pim --startup-project src/Modules/Crossdock.Pim --output-dir Data/Migrations
```

Migrations hold schema only: rule 6's test refuses any `.Sql(` call under `src/`, so a migration cannot rewrite rows. Messaging's `MessagingRetryMultiplierHundredths` (ARCH 13) changes `BackoffMultiplier` from REAL to integer hundredths with a check of 100 to 1,000, and fails on a database that already has retry-policy rows. Delete such a development database (`messaging.db` in the unit's data folder, `topology/data/messaging/` under the topology) and let the host create it again. Nothing is deployed yet.

### Benchmarks

`benchmarks/Crossdock.Pim.Benchmarks` times the PIM catalog queries (get by id, get by SKU, a keyset page of 100, a conversion) against 1,000,000 items in a temporary SQLite file. CI builds it but never runs it. Run it by hand, in Release:

```
dotnet run -c Release --project benchmarks/Crossdock.Pim.Benchmarks -- --filter '*'
```

Seeding takes about 40 seconds and the short run about a minute. Set `CROSSDOCK_BENCH_ITEMS` to use another number of items. Results are written to `BenchmarkDotNet.Artifacts/` (git-ignored).

`benchmarks/Crossdock.Messaging.Benchmarks` times the storage engine: append throughput (100,000 records of an 8-byte key and a 100-byte value, in batches of 1, 10 and 100, into a fresh log), sequential read throughput (100,000 records in 1 MiB fetches, CRC32C checked) a read at a random offset in a log of 1,000,000 records, and cleaning throughput (one compaction run over 100,000 records, 10 versions of 10,000 keys, with the default 128 MiB key map and with a 256 KiB one that needs many passes). A second mode times every single append and prints p50, p99, p99.9 and max latency, with fsync left to the OS and with fsync before acknowledgement; it also writes them as a report in BenchmarkDotNet's GitHub Markdown layout, `BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.AppendLatency-report-github.md`. Logs go to temporary directories with 256 MiB segments and are deleted afterwards.

```
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- --filter "*"
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- latency
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- --filter "*PublishBenchmarks*"
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- split-latency
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- --filter "*ExchangePublish*" "*TopicTrie*" "*FanOut*"
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- store-once-bytes
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- groups
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- dead-letters
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- --filter "*TimeLookup*"
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- replay
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- scheduling
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- request-reply
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- outbox
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- outbox-bdn
```

Since MSG 2 the project also times the broker: publish throughput (100,000 records of an 8-byte key and a 100-byte value, published 100 at a time into a fresh topic of 1, 8 or 16 partitions, keyed and keyless; the module runs as the app runs it, with a temporary SQLite file) and split latency (300 two-way splits timed from the `SplitPartition` command to its return, when the children are active, with no traffic and with a producer publishing the whole time). The split latency mode writes `BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.SplitLatency-report-github.md`. The publish run takes about 20 seconds, the split latency run about 30.

The throughput run takes under a minute, the latency run about 20 seconds. Results from one run on the author's laptop (Intel Core Ultra 9 185H, Windows 11, .NET 10.0.15; laptop runs are noisy, append throughput varied by up to 2x between runs):

| Operation | Batch size 1 | Batch size 10 | Batch size 100 |
| -- | --: | --: | --: |
| Append, records/s (fsync left to the OS) | 4.5 million | 4.8 million | 5.9 million |
| Append, payload MB/s | 488 | 523 | 635 |
| Sequential read, records/s | 17.0 million | 5.7 million | 6.9 million |
| Read at a random offset (one batch) | 0.65 µs | 0.91 µs | 3.9 µs |
| Append latency p50 / p99, fsync left to the OS | 0.1 / 1.1 µs | 0.7 / 2.2 µs | 7.6 / 136 µs |
| Append latency p50 / p99, fsync before acknowledgement | 1.4 / 1.6 ms | | 1.6 / 2.3 ms |

| Compaction of 100,000 records (batches of 10, 4 MiB segments) | Time | Records/s |
| -- | --: | --: |
| 128 MiB key map, one pass | 99 ms | 1,014,000 |
| 256 KiB key map, 17 passes | 914 ms (noisy: median 640 ms) | 109,000 |

MSG 2, one run on the same laptop (2026-12-06; short runs of 3 iterations, so the error bars are wide):

| Publish 100,000 records | 1 partition | 8 partitions | 16 partitions |
| -- | --: | --: | --: |
| Keyed, records/s | 1.38 million | 2.59 million | 2.45 million |
| Keyless (sticky partitioner), records/s | 3.49 million | 4.64 million | 4.12 million |

| Split latency (2-way, command to children active) | p50 | p99 | max |
| -- | --: | --: | --: |
| No traffic | 17.0 ms | 24.6 ms | 221 ms |
| Producer publishing throughout (59,000 records during the 300 splits) | 55.3 ms | 486 ms | 571 ms |

MSG 3 adds the exchanges: routing throughput per exchange type (1,000 messages of an 8-byte key and a 100-byte value through an exchange with 100 bindings, one matching each message; fanout has one binding; the full path of routing, the store-once append and the pointer), a topic-exchange lookup through the trie against a naive scan of 10,000 binding patterns, and fan-out cost (200 messages of 1 KiB to 1, 5 or 20 queues, stored once against one copy per queue). The `store-once-bytes` mode prints the bytes written per message, store once against copies, for 100 B, 1 KiB and 10 KiB values and 1, 5 or 20 queues, and writes `BenchmarkDotNet.Artifacts/results/StoreOnceBytes-report-github.md`. One run on the same laptop (2026-12-06, short runs):

| Publish 1,000 messages through an exchange | direct | topic | headers | fanout | consistent-hash |
| -- | --: | --: | --: | --: | --: |
| Time | 2.08 ms | 2.02 ms | 5.78 ms | 1.70 ms | 1.90 ms |
| Messages/s | 481,000 | 495,000 | 173,000 | 590,000 | 526,000 |

| Topic exchange, 10,000 bindings | Time per lookup | Allocated |
| -- | --: | --: |
| Naive scan of every pattern | 674 µs | 3.2 MB |
| Trie | 0.39 µs | 1 KB |

| Fan-out of 200 messages of 1 KiB | 1 queue | 5 queues | 20 queues |
| -- | --: | --: | --: |
| One copy per queue | 367 µs | 1,648 µs | 3,996 µs |
| Store once (message + pointers) | 550 µs | 1,113 µs | 3,140 µs |

| Bytes written per message (1 KiB value) | 1 queue | 5 queues | 20 queues |
| -- | --: | --: | --: |
| Store once (exchange log + 101-byte pointer batches) | 1,252 | 1,722 | 3,477 |
| One copy per queue | 1,102 | 5,510 | 22,040 |
| Saved | −14% | 69% | 84% |

Store once costs more than a copy for a single queue (the routing-key and manifest records and the pointer), already saves at 2 queues for 1 KiB messages (1,353 bytes against 2,204, from the same numbers), and saves 79% at 5 queues and 94% at 20 for 10 KiB messages.

MSG 4 adds the consumer groups (the `groups` mode, real time, about 15 seconds; it writes `BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.GroupBenchmarks-report-github.md`): acks per second (100,000 messages in one partition, leased 1,000 at a time, acked one per call in sequence, one per call from 1,000 concurrent callers, or 100 per call; each ack returns once its snapshot is in `__consumer_offsets`), key-parallel against partition-serial throughput with one slow key (one partition of 999 fast keys and one slow key, 10 messages each; a slow message takes 100 ms, a fast one no time; partition-serial reads in offset order and handles one message at a time), and rebalance pause (a member consumes 4 partitions under a steady producer while a second member joins and leaves 50 times). One run on the same laptop (2026-12-06):

| Acks | Seconds for 100,000 | Acks/s | Appends to `__consumer_offsets` |
| -- | --: | --: | --: |
| One per call, in sequence | 1.55 | 64,636 | 100,000 |
| One per call, 1,000 concurrent callers (group commit) | 0.51 | 196,647 | 22,724 |
| 100 per call | 0.11 | 931,136 | 1,000 |

| One slow key among 999 fast keys (10,000 messages) | Fast keys done | All done |
| -- | --: | --: |
| Key-parallel (consumer group) | 23 ms | 1,230 ms |
| Partition-serial (one at a time, offset order) | 1,111 ms | 1,119 ms |

| Rebalance (50 joins and leaves, 100 moved partitions) | p50 | p99 | max |
| -- | --: | --: | --: |
| Moved partition pause, revocation to handover (1 ms clock) | 0 ms | 1 ms | 1 ms |
| Kept partitions, longest gap between deliveries | | | 33.1 ms |

Both consumers in the slow-key case end after the slow key's 10 messages (about 1 s); the group finishes the other 9,990 messages in 23 ms instead of waiting behind the slow key. A kept partition's longest gap is the consumer loop and the thread pool, not a pause: kept partitions are never revoked.

MSG 5 adds poison isolation (the `dead-letters` mode, real time, about 40 seconds; it writes `BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.DeadLetterBenchmarks-report-github.md`): healthy-key throughput with and without one poisoned key (one partition, 1,000 keys × 100 messages; the poisoned key's first message fails every attempt of the default policy, 5 attempts with 1 s backoff doubling and full jitter), the dead-letter append rate (1,000 keys each give up their first message with a policy of 1 attempt, one nack after another; each nack returns once its letter is fsynced to the DLQ, audited in SQLite and the source acked), and redrive throughput (those 1,000 letters redriven at once and processed; each ack audits the completion, resolves the letter and resumes its key's held message). One run on the same laptop (2026-12-07):

| Run | Healthy messages | Healthy keys done | Healthy messages/s | Poisoned key |
| -- | --: | --: | --: | -- |
| No poison | 99,900 | 99 ms | 1,007,783 | none |
| One poisoned key | 99,900 | 128 ms | 777,903 | dead-lettered after 5 attempts at 7.2 s; 99 messages held |

| Dead letters | Letters | Seconds | Letters/s | Mean per letter |
| -- | --: | --: | --: | --: |
| Appended (nack to fsynced, audited letter) | 1,000 | 20.60 | 49 | 20.60 ms |
| Redriven and processed (each resumes its key's held message) | 1,000 | 7.79 | 128 | 7.79 ms |

The healthy keys finish in 128 ms with a poisoned key among them, not after its 7 seconds of retries. A dead letter costs about 20 ms: an fsync of the DLQ, a SQLite transaction for the audit and a snapshot in `__consumer_offsets`, in sequence, before the nack returns.

MSG 6 adds two (one run each on the same laptop, 2026-12-06). The rewind-to-a-time lookup (`--filter "*TimeLookup*"`, BenchmarkDotNet, ShortRun) finds the first offset stamped at or after a time in one partition through the time index:

| Log records | Mean lookup | Allocated |
| --: | --: | --: |
| 10,000 | 630 ns | 2.7 KB |
| 100,000 | 868 ns | 2.7 KB |
| 1,000,000 | 1,201 ns | 2.7 KB |

Replay and shadows (the `replay` mode, real time, a few seconds; it writes `BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.ReplayBenchmarks-report-github.md`): 4 partitions, 1,000 keys × 100 messages. Replay throughput is a group processing them all, then rewound to earliest with the `RewindGroup` command and processing them all again. Shadow overhead is the live group's throughput with no shadow, with a shadow but no shadow member (so each live message also records a result, one publish each), and with a shadow member consuming at the same time:

| Replay | Messages | Seconds | Messages/s |
| -- | --: | --: | --: |
| First pass | 100,000 | 0.09 | 1,150,617 |
| Replay from earliest (rewind command included) | 100,000 | 0.18 | 557,813 |

| Live group | Messages | Seconds | Live messages/s |
| -- | --: | --: | --: |
| No shadow | 100,000 | 0.15 | 676,786 |
| With a shadow, no shadow member (live results only) | 100,000 | 0.50 | 198,200 |
| With a shadow consuming at the same time | 100,000 | 0.63 | 158,800 |

The time lookup grows with the log's size only through the index search: 100 times more records cost about twice the time. Most of a shadow's cost to the live group is recording a result per message (one append to the result topic each); the shadow's own consumption adds the rest.

MSG 7 adds delayed, TTL and priority messages (the `scheduling` mode, real time, about two minutes; it writes `BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.SchedulingBenchmarks-report-github.md`). Release: 10,000 messages for a topic or a queue (4 partitions) all due at the same instant, 20 s ahead; the broker is restarted before they are due, so its startup rebuild indexes them and its timer wakes the release. "Late" is each released message's append timestamp minus the due time. Rebuild: the startup time to rebuild the time index from the delay log with 1,000, 10,000 or 100,000 messages waiting. Group drain: a consumer group draining 100,000 messages over 1,000 keys from one partition, polling up to 10,000 at a time, from a queue with and without lanes (1 in 4 high, 1 in 4 low), and from a topic with and without an expiry on every message (none expired). The waiting messages are written to the delay log in batches, so the setup does not pay one fsync per schedule. One run on the same laptop (2026-12-07):

| Release (all due at once) | Messages | Seconds to release all | Messages/s | Late min | Late p50 | Late p99 | Late max |
| -- | --: | --: | --: | --: | --: | --: | --: |
| To a topic (4 partitions) | 10,000 | 0.79 | 12,723 | 80 ms | 430 ms | 763 ms | 763 ms |
| To a queue (4 partitions, through the default exchange) | 10,000 | 0.66 | 15,060 | 67 ms | 359 ms | 647 ms | 647 ms |

| Delay-log rebuild at startup | Waiting messages | Rebuild | Per message |
| -- | --: | --: | --: |
| After a restart | 1,000 | 13 ms | 12.6 µs |
| After a restart | 10,000 | 117 ms | 11.7 µs |
| After a restart | 100,000 | 1,099 ms | 11.0 µs |

| Group drain | Messages | Seconds | Messages/s |
| -- | --: | --: | --: |
| Queue without lanes | 100,000 | 0.22 | 453,096 |
| Queue with 3 lanes (4:2:1) | 100,000 | 0.23 | 439,949 |
| Topic without TTL | 100,000 | 0.10 | 993,647 |
| Topic where every message has an expiry (none expired) | 100,000 | 0.17 | 578,941 |

A release is a batch of up to 512: the intents (one append to the delay log, fsynced), the publish, then the tombstones (one more fsynced append), so 10,000 due at once go out in 20 batches, in 0.79 s to a topic and 0.66 s to a queue in this run. The first message was appended 80 ms (topic) and 67 ms (queue) after its due time, the last 763 ms and 647 ms after; how those milliseconds split between the timer, the intents' fsync and the publish was not measured. The rebuild took 12.6, 11.7 and 11.0 µs per waiting message at 1,000, 10,000 and 100,000 messages. Lanes made the queue drain about 3% slower (439,949 against 453,096 messages/s). An expiry on every message made the topic drain about 42% slower (578,941 against 993,647 messages/s); the cause was not profiled. Each record then carries a 16-character header name and an 8-byte value more, and the group reads the expiry when it buffers each message (`Groups/GroupRuntime.cs:1074-1080`) and checks it before each delivery (line 1021).

MSG 8 adds request/reply (the `request-reply` mode, real time, under a minute; it writes `BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.RequestReplyBenchmarks-report-github.md`). Round trip: N requests sent at once from three requester instances to a 4-partition topic and answered by three members of one responder group (each polls up to 100, replies to each request and acks the batch); latency is from each send to its reply, after one warm-up round trip per instance that creates its inbox. Each reply is appended to the caller's inbox with an fsync, then the inbox's read position is written to `__consumer_offsets` before the reply call returns. Timeout accuracy: 1,000 requests nobody answers, with timeouts from 10 to 200 ms on the real clock; "late" is when each caller's TimedOut arrived minus its deadline. Codec: one million encodes and decodes of a request of a 9-character string and an int. One run on the same laptop (2026-12-07):

| Round trip (3 instances, 4 partitions, 3 responders) | Requests at once | Seconds | Requests/s | p50 | p99 | max |
| -- | --: | --: | --: | --: | --: | --: |
| One request | 1 | 0.02 | 54 | 17.1 ms | 17.1 ms | 17.1 ms |
| 100 at once | 100 | 0.25 | 393 | 129.5 ms | 249.7 ms | 252.4 ms |
| 1,000 at once | 1,000 | 1.86 | 537 | 730.7 ms | 1,823.5 ms | 1,848.9 ms |
| 5,000 at once | 5,000 | 8.17 | 612 | 3,603.3 ms | 8,015.5 ms | 8,085.0 ms |

| Timeout accuracy | Requests | Timeouts | Late p50 | Late p99 | Late max |
| -- | --: | -- | --: | --: | --: |
| No responder, real clock | 1,000 | 10 to 200 ms | 7.4 ms | 17.6 ms | 17.6 ms |

| Codec | Operations | Encode | Decode | Bytes |
| -- | --: | --: | --: | --: |
| `bench.query` v1 | 1,000,000 | 74 ns | 73 ns | 26 |

Throughput was 537 requests/s with 1,000 requests at once and 612 with 5,000, so latency grew with the number of requests waiting (p50 730.7 ms at 1,000 at once, 3,603.3 ms at 5,000). Each reply is one append to the caller's inbox with an fsync before it returns, plus one write of the inbox's read position to `__consumer_offsets` (concurrent writes share one append), and each batch is acked with one more; which of these limits the rate was not measured. Timeouts end on a timer of the broker's `TimeProvider`; on the real clock the median caller got its TimedOut 7.4 ms after its deadline and the slowest 17.6 ms after, with 1,000 timers due within 200 ms of each other; what makes up that delay was not measured. The demos and tests use a fake or simulated clock, where a timeout ends exactly at its deadline.

MSG 9 adds two modes for the transactional outbox and inbox (real time; logs and databases go to temporary directories and are deleted afterwards):

- `outbox` measures the hardware floor on the same disk (a 4 KiB write plus `FileStream.Flush(true)`, and a 1-row SQLite commit), then the whole path from the business write to the handler: events/s at saturation (8 concurrent writers) and commit-to-handled p50 and p99 at a fixed rate below saturation, in SQLite's WAL journal mode and in the app's DELETE journal mode, both at `synchronous=FULL`. Five runs of each, after 200 warmup events. It writes `BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.OutboxEndToEnd-report-github.md` and `...OutboxEndToEnd-runs.csv` (`benchmarks/Crossdock.Messaging.Benchmarks/OutboxEndToEnd.cs:8-38`). `outbox smoke` runs each part once, small, to check the harness; its numbers are not results.
- `outbox-bdn` runs BenchmarkDotNet on the outbox write against a plain `SaveChanges` of the same row, and on the cost of a duplicate skip, in both journal modes (`OutboxWriteBenchmarks`, `OutboxDuplicateSkipBenchmarks`).

Results are in the JAM-164 proof (docs/proof/JAM-164.md, Performance).

`benchmarks/Crossdock.Messaging.Competitors` is the starting point of a comparison of the outbox and inbox with Wolverine 6.67.1, MassTransit 8.5.12 and Brighter 10.8.2. Under rule 17 that comparison is a tech-debt ticket, not part of MSG 9's results. The project is benchmark-only: it never ships, nothing in `src/` references it, and it is not in `Crossdock.slnx`, so `dotnet build` and CI neither restore nor build it. Build and run it by hand; its README (`benchmarks/Crossdock.Messaging.Competitors/README.md`) lists the commands (`floor`, `e2e`, `overhead`, `pragma-scan`, `wolverine-codegen`), their options and what is done and not done. For example:

```
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Competitors -- floor 2000 5
```

### Messaging demo

`demos/Crossdock.Messaging.Demo` shows the storage engine at work, narrated step by step in color:

- **crash-recovery:** a writer process appends to a log and is killed mid-stream; the tail of the active segment is then torn by hand, as a power loss during a write would leave it. The writer starts again: recovery truncates the torn bytes and resumes after the last whole batch, and every acknowledged record is read back.
- **compaction:** a compacted log with several versions of each key and one tombstone, shown segment by segment before compaction, after it (one record per key) and after `delete.retention.ms` (the tombstone gone).
- **hash-ranges** (MSG 2): a topic of 8 partitions drawn as a strip over the hash space and one bar per partition, with message counts growing as 20 rounds of 1,000 keys flow in, then where some keys went (`xxHash64` and the partition whose range holds it).
- **live-split:** a producer and a consumer run the whole time while each of the 8 partitions is split in two: the parents sealed at their final end offsets, the 16 children appearing, then the lineage as a tree and the check: 0 out of order, 0 lost, 0 duplicated.
- **merge:** the same, from 16 partitions back to 8 by merging adjacent pairs.
- **per-key-order:** 100,000 messages over 1,000 keys and 8 partitions, read back with the topic reader and checked per key.
- **autoscale:** the partition auto-scaler with its default settings, on a simulated clock (each step publishes one second of traffic, moves the clock 1 s and runs one evaluation; about 20 simulated minutes in under a minute). Every decision is printed from the decision log with the measured rates, the limits and the reason: a split at the load-weighted median after 60 s over 1,000 msg/s (against the middle of the range), a re-split blocked by the 5-minute cooldown and done once it ends, a split declined for a hot key at 25% or more of the samples, a 4-way split at 4x the limit next to a topic with auto-scaling off under the same load (no decisions, no change), and quiet neighbours merged after 10 minutes under 25%.

- **exchange-types** (MSG 3): one exchange of each type (direct, topic, headers, fanout, consistent-hash) with its queues and bindings, then a table of messages, their routing keys or headers, and the queues each reached (including `*` and `#` cases and unmatched messages), then 4,000 keys through the consistent-hash exchange with weights 100 : 100 : 200 and the shares each queue got.
- **runtime-binding:** a producer publishes to a topic exchange while a second queue is bound mid-stream, with no restart; every message published after the bind returned reaches the new queue.
- **store-once:** 1,000 messages of 1 KiB fanned out to 5 queues: the three records of one delivery in the exchange log, a 25-byte pointer in a queue decoded byte by byte, and the bytes written against copying each message into 5 topics.
- **replay:** a queue read, replayed from offset 0 by a new reader, and replayed again after a restart: the same messages at the same offsets.
- **unroutable:** a message no binding matches (a typed `Unroutable` error, nothing stored), the same caught by an alternate exchange, and the default exchange delivering by queue name.
- **exchange-tree:** a topic exchange feeding a fanout and a direct exchange, messages flowing down the tree, a queue reached by two paths getting a message once, and a bind that would close a cycle refused.

- **head-of-line** (MSG 4): one partition with 1,000 keys of 5 messages each; key-0000 takes 5 s per message, the others no time. A live view on a simulated clock (100 ms ticks) shows the 999 fast keys finishing at 0.4 s while the slow key crawls to 25 s, against 25 s for the fast keys if read one at a time, and checks every key's order.
- **member-kill:** two members share a topic; one leases its messages, acks two in three and goes silent, and after the 45 s session timeout (simulated) the other gets exactly its unacked messages. Then a member process is killed mid-batch for real, and the broker restarted on the same files redelivers exactly the unacked messages: counts shown, 0 duplicates of acked ones.
- **rebalance:** one member consumes 6 partitions with a steady producer (each message takes 300 ms, simulated); a second member joins; a live view of each partition's owner, state and processed count shows the 3 moved partitions pausing briefly while the 3 kept ones keep counting.
- **split-consume:** a partition splits while its owner has messages leased; the children wait, marked "waiting for its parent", until the parent is fully acked, then go to the parent's owner; 800 messages, every key in order.
- **lag-split:** a topic gets 150 msg/s while its group handles 30 msg/s; each simulated second shows the lag, its growth and the ratio to the 100 msg/s limit, until the auto-scaler splits the partition for `LagAboveLimit` and prints the decision with its numbers.

- **poison** (MSG 5): one partition of 101 keys, 5 messages each; key-0000's first message fails every time. A live view on a simulated clock shows the 100 healthy keys done at 0.4 s while the poisoned message is retried after each backoff (full jitter: a random wait from 0 to 1, 2, 4 and 8 s), then dead-lettered after attempt 5, with key-0000 parked and its 4 later messages waiting.
- **parked:** the dead letter in `__dlq.pickers.orders` with its reserved headers, the parked key's held messages, the other keys done, and the group's lag counting the held messages.
- **restart:** a message fails twice, the broker stops and starts on the same files, and the next delivery is attempt 3; after a second restart the key is still parked and there is one dead letter, not two.
- **redrive:** after the handler is fixed, the operator redrives the key's letter: key-0000:0 comes from the DLQ, then :1 to :4 from the source in their original order, once each, and the letter is Resolved.
- **filters:** six keys dead-lettered with two reasons, listed by key, by time range and by reason; the timeouts redriven, one key released and its letter discarded, and the audit trail with every action and its actor.

- **rewind-time** (MSG 6): 20 keys a minute for 5 minutes in 2 partitions, all processed, then two stragglers written late but stamped before 09:03 by their producer. The group is rewound to 09:03:00 (each partition's committed offset, new offset and stragglers skipped shown): exactly the 40 messages stamped at or after 09:03 are processed again, and the stragglers are not.
- **rewind-split:** one partition of 100 keys, processed, split into two children, 200 more messages processed from them, then a rewind to earliest: the parent and both children reset, the parent's 200 messages processed first, then the children's 200, every key in order.
- **start-position:** a topic with 10,000 messages over 10 minutes; three new groups subscribe at earliest (reads 10,000), latest (reads none of them) and 09:07 (reads the last 3,000), then each reads the next round of 1,000.
- **shadow:** a live group "pricing" and its shadow "pricing-v2" process 200 orders; the shadow's deliveries are flagged, so it writes no order rows; its publish to "shipments" and its rewind of the live group are refused; the comparison shows 199 matches and one mismatch with both values (v2's rounding bug); then the promotion waits for the live group's last 8 leases, and v2 takes the name and v1's offsets: nothing redelivered, new orders processed and published.
- **replay-audit:** a rewind that supersedes a dead letter (ops:alice), a group subscribed from a time (ops:bob), a shadow created, compared and promoted (ops:carol), then the audit trail from `messaging_group_actions` with each action's details, and the dead-letter audit with DEAD_LETTERED and SUPERSEDED.

- **schedule** (MSG 7): three shipments scheduled for a topic, due at ticks 30, 75 and 100 of a simulated clock (one tick is one minute). A live view moves the clock a tick at a time while the group polls; at tick 50 the broker is stopped and started on the same files, and the delay log is read back with 2 messages waiting. Each message is delivered at its tick, not before, and nothing is lost or delivered twice.
- **cancel:** three shipments scheduled for tick 20 by `demo:planner`, listed; `demo:ops` cancels one (a second cancel is refused with `AlreadyCancelled`); after a restart the list shows two; at tick 20 only those two are delivered, cancelling a released one is refused with `AlreadyReleased`, and the inspect and the audit show who scheduled and who cancelled.
- **ttl:** a queue with a 10-minute TTL; one message carries its own 2-minute TTL (the shorter wins). The consumer polls at tick 3: two messages delivered, the 2-minute one not. Two more wait past the queue's TTL and are not delivered at tick 15. The group's dead-letter queue lists the three with reason EXPIRED and 1 attempt, and no key is parked.
- **priority:** a queue with lanes 4:2:1 and a backlog of 70 messages in each lane; one consumer takes them one at a time, and a live view shows each lane's count and the order served (high in red, normal in white, low in cyan). Every 7 deliveries are 4 high, 2 normal and 1 low while all lanes have a backlog; high is done at delivery 122, low got 17 meanwhile and never waited more than 6 in a row.

- **rpc** (MSG 8): a queue "price-checks" (4 partitions), a consumer group "pricing" with 3 responders and 3 requester instances (web-1 to web-3). 1,000 callers each send a price check at once (timeout 2 minutes), with their correlation ids and reply-to inboxes shown; a live view shows each instance's replies arriving (334, 333 and 333) and how many each responder answered (the split varies: the requests have no key, so MSG 2's sticky partitioner places them, and a responder can get none); every caller checks its reply against its own request: 1,000 distinct correlation ids, nothing late or unmatched, and 0 audit rows.
- **rpc-timeout:** on a simulated clock (one tick is one minute), a caller asks "stock-checks" with a 2-minute timeout, and the responder takes the request at once but is slow. At tick 001 09:01:59.999 the caller is still waiting; at tick 002 09:02:00.000 it gets `Result.Failure(TimedOut)` (a value, not an exception). At tick 003 the responder replies anyway: the reply is appended but not delivered, and the audit shows the request's TIMED_OUT end (by `system`) and the late reply (TIMED_OUT, replied by `svc:stock-1`).
- **rpc-cancel:** three callers ask "pick-checks" (timeout 5 minutes) while the responders are busy. At tick 001 `demo:web-user` cancels SKU-0102: `CancelAsync` returns true and the caller's result is `Cancelled`. At tick 002 a responder joins and polls: only SKU-0101 and SKU-0103 are delivered, and the audit shows the skip (by `system`) and the CANCELLED end (by `demo:web-user`).

- **outbox-restart** (MSG 9): two test-only modules, "orders" (its own SQLite file, `orders.db`) and "warehouse" (`warehouse.db`), with the warehouse's handler on the queue `warehouse.reserve-stock`. The orders module places an order (SKU-0042 x5) and raises OrderPlaced in the same transaction; the rows `orders_orders` and `orders_outbox_messages` are shown. The dispatcher picks the event up and the app stops before it publishes: 1 outbox row waiting, 0 reserved. After the app starts again on the same files, the event is delivered once: reserved 5, outbox rows 0, inbox rows 1.
- **outbox-duplicate:** an order (SKU-0007 x3) is handled; then the broker gets the very same event again, with the same message id, as a crash between the publish and the delete of the outbox row would cause. The second delivery is skipped by the inbox: two deliveries, one effect, reserved 3 (not 6), 1 inbox row.
- **outbox-poison:** on a simulated clock, two orders: SKU-0666, for which the warehouse has no bin, and SKU-0001. The handler fails on SKU-0666 at attempts 1 to 5, each failure rolled back; then the event is in the dead-letter queue of `warehouse.reserve-stock` with reason NACK, 5 attempts and the handler's error as its detail, nothing reserved for SKU-0666, and SKU-0001 reserved 4.
- **outbox-rollback:** order A (SKU-0100 x2) and its event are saved inside a transaction that then rolls back: 0 orders and 0 outbox rows, and a dispatcher pass publishes 0. Order B (SKU-0200 x1) is committed, published and handled.

`partitions` runs the five MSG 2 scenarios, `exchanges` the six MSG 3 scenarios, `groups` the five MSG 4 scenarios, `dead-letters` the five MSG 5 scenarios, `reprocessing` the five MSG 6 scenarios, `scheduling` the four MSG 7 scenarios, `request-reply` the three MSG 8 scenarios, `outbox` the four MSG 9 scenarios; `all` (the default) runs all thirty-nine.

```
dotnet run --project demos/Crossdock.Messaging.Demo -- all
dotnet run --project demos/Crossdock.Messaging.Demo -- crash-recovery --pace 0.5
dotnet run --project demos/Crossdock.Messaging.Demo -- compaction --no-color
dotnet run --project demos/Crossdock.Messaging.Demo -- partitions
dotnet run --project demos/Crossdock.Messaging.Demo -- live-split --pace 0
dotnet run --project demos/Crossdock.Messaging.Demo -- exchanges
dotnet run --project demos/Crossdock.Messaging.Demo -- store-once
dotnet run --project demos/Crossdock.Messaging.Demo -- groups
dotnet run --project demos/Crossdock.Messaging.Demo -- head-of-line
dotnet run --project demos/Crossdock.Messaging.Demo -- dead-letters
dotnet run --project demos/Crossdock.Messaging.Demo -- poison
dotnet run --project demos/Crossdock.Messaging.Demo -- reprocessing
dotnet run --project demos/Crossdock.Messaging.Demo -- shadow
dotnet run --project demos/Crossdock.Messaging.Demo -- scheduling
dotnet run --project demos/Crossdock.Messaging.Demo -- priority
dotnet run --project demos/Crossdock.Messaging.Demo -- request-reply
dotnet run --project demos/Crossdock.Messaging.Demo -- rpc-timeout
dotnet run --project demos/Crossdock.Messaging.Demo -- outbox
dotnet run --project demos/Crossdock.Messaging.Demo -- outbox-duplicate
```

`--pace` scales the pauses between steps (0 for none). Logs and the demo's SQLite file go to temporary folders and are deleted afterwards. The demo takes about five minutes at the default pace. In color, the partition view is redrawn in place; with `--no-color` each view is printed once, when it is final. The hash-range and per-key-order scenarios print the same numbers on every run, and the autoscale scenario the same times and rates (its split points and sampled shares vary a little, since the key samples are random); the live ones depend on timing (how many messages flow), but their checks do not.

### Visual demos (terminal recordings)

`tools/Crossdock.TermRecord` records terminal sessions for the proof of done. `record` runs each `--command` in turn (directly, no shell), shows it typed after a prompt, and captures its output with timing and colors. It writes an animated SVG (text stays text; plays as an image on GitHub) and a PNG of the last frame (for Linear). `render` draws files as one still picture: `--in` takes text with escape sequences, `--markdown` takes a benchmark report in GitHub Markdown (BenchmarkDotNet's `*-report-github.md`, or the append latency report) and draws its tables aligned, with the shared environment lines shown once.

Each command runs in a pseudo-terminal of the recording's size, so it sees a real terminal and keeps its colors and layout: on Windows a pseudoconsole (ConPTY, Windows 10 1809 or later), on Linux a pty (glibc). Elsewhere output is read from pipes, and the recorder sets the variables that ask programs to keep their colors (`DOTNET_SYSTEM_CONSOLE_ALLOW_ANSI_COLOR_REDIRECTION`, `FORCE_COLOR`, `CLICOLOR_FORCE`, `TERM`); through pipes, a program that colors only a real terminal (the `dotnet test` console logger is one) is recorded without colors. The recorder prints which it used. It also shortens pauses longer than 2 seconds (`--max-idle`) and shows the home directory as `~`, also inside lines the pseudoconsole wrapped and across output chunks (`tools/Crossdock.TermRecord/Recording/OutputReplacements.cs`).

The PNG is drawn with the X11 misc-fixed 9x18 bitmap font (public domain, from Markus Kuhn's ucs-fonts), embedded in the tool; see `tools/Crossdock.TermRecord/Fonts/NOTICE.txt`.

`chart csv` (JAM-942) draws a horizontal bar chart from any CSV, with a 99% confidence-interval whisker on each bar, as an SVG (with a tooltip per bar) and a PNG in the same window style. Its input is CSV with the header `panel,label,group,value,low,high`; panels and bars keep their file order. Each `--group` takes the next color of a categorical palette validated for color-vision deficiencies against the window's background (at most three), and each `--neutral` group is drawn gray:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- chart csv --out <path> --csv <file> --unit "M lookups/s" --title "<title>" --group "candidates (ours)" --group rivals --group "proven (ours)" --neutral limit
```

The JAM-156 media were made with these commands, from the repo root, after `dotnet build` and the two benchmark runs above (`render --markdown` reads their reports from `BenchmarkDotNet.Artifacts/results/`):

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-156/crash-recovery --title "Crossdock MSG 1: crash recovery" --cols 116 --rows 36 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- crash-recovery"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-156/compaction --title "Crossdock MSG 1: compaction" --cols 116 --rows 36 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- compaction"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-156/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-156/benchmarks --title "Crossdock MSG 1: benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.AppendBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.ReadBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.CompactionBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.AppendLatency-report-github.md
```

The JAM-157 media were made the same way, after `dotnet build` and the two MSG 2 benchmark runs above:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-157/hash-ranges --title "Crossdock MSG 2: hash-range partitions" --cols 120 --rows 44 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- hash-ranges"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-157/live-split --title "Crossdock MSG 2: live split 8 to 16" --cols 120 --rows 44 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- live-split"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-157/merge --title "Crossdock MSG 2: live merge 16 to 8" --cols 120 --rows 44 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- merge"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-157/autoscale --title "Crossdock MSG 2: partition auto-scaler" --cols 150 --rows 48 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- autoscale"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-157/per-key-order --title "Crossdock MSG 2: per-key order" --cols 120 --rows 44 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- per-key-order"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-157/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-157/benchmarks --title "Crossdock MSG 2: benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.PublishBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.SplitLatency-report-github.md
```

The JAM-158 media were made the same way, after `dotnet build` and the MSG 3 benchmark runs above:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-158/exchange-types --title "Crossdock MSG 3: the five exchange types" --cols 120 --rows 48 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- exchange-types"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-158/runtime-binding --title "Crossdock MSG 3: binding a queue at runtime" --cols 120 --rows 30 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- runtime-binding"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-158/store-once --title "Crossdock MSG 3: store once, fan out by pointer" --cols 120 --rows 36 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- store-once"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-158/replay --title "Crossdock MSG 3: replay a queue" --cols 120 --rows 44 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- replay"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-158/unroutable --title "Crossdock MSG 3: unroutable messages" --cols 150 --rows 30 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- unroutable"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-158/exchange-tree --title "Crossdock MSG 3: exchange-to-exchange routing" --cols 120 --rows 32 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- exchange-tree"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-158/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-158/benchmarks --title "Crossdock MSG 3: benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.ExchangePublishBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.TopicTrieBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.FanOutBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/StoreOnceBytes-report-github.md
```

The JAM-159 media were made the same way, after `dotnet build` and the MSG 4 benchmark run above:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-159/head-of-line --title "Crossdock MSG 4: one slow key, 999 fast keys" --cols 120 --rows 26 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- head-of-line"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-159/member-kill --title "Crossdock MSG 4: kill a member mid-batch" --cols 120 --rows 46 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- member-kill"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-159/rebalance --title "Crossdock MSG 4: cooperative rebalance" --cols 120 --rows 34 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- rebalance"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-159/split-consume --title "Crossdock MSG 4: split while consuming" --cols 120 --rows 34 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- split-consume"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-159/lag-split --title "Crossdock MSG 4: consumer lag splits a partition" --cols 120 --rows 26 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- lag-split"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-159/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-159/benchmarks --title "Crossdock MSG 4: benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.GroupBenchmarks-report-github.md
```

The JAM-160 media were made the same way, after `dotnet build` and the MSG 5 benchmark run above:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-160/poison --title "Crossdock MSG 5: a poisoned key among 100 healthy keys" --cols 120 --rows 26 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- poison"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-160/parked --title "Crossdock MSG 5: the dead letter and the parked key" --cols 120 --rows 36 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- parked"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-160/restart --title "Crossdock MSG 5: a restart mid-retry keeps attempts and the park" --cols 120 --rows 30 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- restart"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-160/redrive --title "Crossdock MSG 5: redrive after the fix" --cols 120 --rows 30 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- redrive"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-160/filters --title "Crossdock MSG 5: filters, release, discard and the audit trail" --cols 120 --rows 46 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- filters"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-160/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-160/benchmarks --title "Crossdock MSG 5: benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.DeadLetterBenchmarks-report-github.md
```

The JAM-161 media were made the same way, after `dotnet build` and the two MSG 6 benchmark runs above:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-161/rewind-time --title "Crossdock MSG 6: rewind a group to a time, stragglers skipped" --cols 120 --rows 34 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- rewind-time"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-161/rewind-split --title "Crossdock MSG 6: rewind across a split, per-key order kept" --cols 120 --rows 26 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- rewind-split"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-161/start-position --title "Crossdock MSG 6: a new subscriber starts at earliest, latest or a time" --cols 120 --rows 26 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- start-position"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-161/shadow --title "Crossdock MSG 6: a shadow group compared, isolated and promoted" --cols 120 --rows 36 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- shadow"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-161/replay-audit --title "Crossdock MSG 6: the replay audit trail" --cols 120 --rows 29 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- replay-audit"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-161/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-161/benchmarks --title "Crossdock MSG 6: benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.ReplayBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.TimeLookupBenchmarks-report-github.md
```

The JAM-162 media were made the same way, after `dotnet build` and the MSG 7 benchmark run above:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-162/schedule --title "Crossdock MSG 7: due at tick 100, delivered at tick 100, through a restart" --cols 120 --rows 30 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- schedule"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-162/cancel --title "Crossdock MSG 7: a cancelled message is never delivered" --cols 150 --rows 38 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- cancel"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-162/ttl --title "Crossdock MSG 7: expired messages are dead-lettered with reason EXPIRED" --cols 120 --rows 30 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- ttl"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-162/priority --title "Crossdock MSG 7: priority lanes 4:2:1" --cols 130 --rows 20 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- priority"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-162/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-162/benchmarks --title "Crossdock MSG 7: benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.SchedulingBenchmarks-report-github.md
```

The JAM-728 (DB 1) media were made the same way, after `dotnet build tools/Crossdock.TermRecord` and `cargo build --workspace --all-targets --locked` in `crossdb/`. The Miri recording runs in a scratch copy of `crossdb/` in which `crates/crossdb-prims/src/lib.rs` has a deliberately wrong `unsafe` read (`*v.as_ptr().add(v.len())`) under a `SAFETY:` comment and one unit test, and `../prims/lib.rs` holds the correct version; `<scratch>` is that copy's folder:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-728/gates --title "Crossdock DB 1: the CrossDB build gates" --cols 150 --rows 46 --cwd crossdb --command "cargo run -q -p crossdb-gates-demo"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-728/tests --title "Crossdock DB 1: CrossDB gates, lints and tests" --cols 150 --rows 40 --cwd crossdb --command "cargo run -q -p crossdb-policy -- check" --command "cargo clippy -q --workspace --all-targets --locked -- -D warnings" --command "cargo fmt --all --check" --command "cargo run -q -p crossdb-testreport -- run --title \"CrossDB tests (local)\" -- cargo test --workspace --locked"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-728/miri --title "Crossdock DB 1: Miri catches an out-of-bounds read under a SAFETY comment" --cols 200 --rows 34 --cwd <scratch> --allow-failure --command "git diff --no-index --no-color ../prims/lib.rs crates/crossdb-prims/src/lib.rs" --command "cargo +nightly-2026-12-06 miri test -p crossdb-prims --lib"
```

The JAM-737 (DB 10) media were made the same way, from PowerShell on Windows, after `dotnet build tools/Crossdock.TermRecord`, with `cargo` on the `PATH`. `format-bench-run3-fused.md` was written by `cargo run -q -r -p crossdb-bench -- format --cpu 0 --summary <file>`.

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-737/format-demo --title "Crossdock DB 10: formats are forever (rule 14)" --cols 190 --rows 52 --cwd crossdb --command "cargo run -q --release -p crossdb-format-demo --locked"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-737/format-bench --title "Crossdock DB 10: page header check against the CRC32C limit (run 3, Windows, cpu 0)" --markdown docs/proof/media/JAM-737/format-bench-run3-fused.md
```

The JAM-947 (DB 24a) media were made the same way, from PowerShell on Windows, after `dotnet build tools/Crossdock.TermRecord`, with `cargo` on the `PATH`:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-947/unicode-demo --title "Crossdock DB 24a: Unicode 18 case rules, segmentation and collation names" --cols 215 --rows 62 --cwd crossdb --command "cargo run -q --release -p crossdb-unicode-demo --locked"
```

The JAM-750 (DB 23) media were made the same way, from PowerShell on Windows, after `dotnet build tools/Crossdock.TermRecord` and `cargo build --release -p crossdb-types-demo`, with `cargo` on the `PATH`:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-750/types-demo --title "Crossdock DB 23: types, row-record/1 and row-key/1" --cols 160 --rows 62 --cwd crossdb --command "cargo run -q --release -p crossdb-types-demo --locked"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-750/encode-interactive --title "Crossdock DB 23: encode any value interactively" --cols 160 --rows 50 --cwd crossdb --command "cargo run -q --release -p crossdb-types-demo --locked -- encode DECIMAL(10,2) -1.5" --command "cargo run -q --release -p crossdb-types-demo --locked -- encode ""TEXT ARRAY"" ""ARRAY['a', NULL]""" --command "cargo run -q --release -p crossdb-types-demo --locked -- encode ""TIMESTAMP WITH TIME ZONE"" 2026-12-09T10:00:00Z" --command "cargo run -q --release -p crossdb-types-demo --locked -- encode INT8 128" --command "cargo run -q --release -p crossdb-types-demo --locked -- zone Europe/London ""2026-03-29 01:30:00"""
```

The JAM-668 (ARCH 1) media were made the same way, from Git Bash on Windows, after `dotnet build tools/Crossdock.TermRecord`, with `cargo` on the `PATH`. `demo` is the whole demo; the five short recordings are one step each, for the LinkedIn carousel:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-668/demo --title "Crossdock ARCH 1: arch-fitness" --cols 150 --rows 64 --cwd arch --command "cargo run -q --release -p arch-fitness-demo -- all"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-668/<step> --title "Crossdock ARCH 1: arch-fitness (<step>)" --cols 150 --rows 10 --cwd arch --command "cargo run -q --release -p arch-fitness-demo -- <step>"
```

with `<step>` each of `green`, `undeclared`, `removed`, `cycle` and `tier`.

The JAM-1031 (ARCH 7a) media were made the same way, from PowerShell on Windows, after `dotnet build tools/Crossdock.TermRecord` and `cargo build --release -p arch-idlgen-demo` in `arch/`, with `cargo` on the `PATH`. `demo` is the whole demo; `generate`, `broken` and `hand-edit` are one step each:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-1031/demo --title "Crossdock ARCH 7a: contract IDL to C# and Rust" --cols 160 --rows 72 --cwd arch --command "cargo run -q --release -p arch-idlgen-demo -- all"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-1031/<step> --title "Crossdock ARCH 7a (<step>)" --cols 160 --rows 40 --cwd arch --command "cargo run -q --release -p arch-idlgen-demo -- <step>"
```

The JAM-958 (ORM 1) media were made the same way, from PowerShell on Windows, after `dotnet build tools/Crossdock.TermRecord` and `cargo build --release -p orm-gates-demo --locked` in `orm/`, with `cargo` on the `PATH`. `demo` is the whole demo; `registry` and `unsafe` are one step each:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-958/demo --title "Crossdock ORM 1: the orm/ workspace's gates" --cols 200 --rows 30 --cwd orm --command "cargo run -q --release -p orm-gates-demo --locked -- all"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-958/<step> --title "Crossdock ORM 1: the orm/ gates (<step>)" --cols 200 --rows 9 --cwd orm --command "cargo run -q --release -p orm-gates-demo --locked -- <step>"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-958/ci --title "Crossdock ORM 1: CI on PR #37 (ORM on x86_64 Linux, aarch64 Linux and Windows)" --cols 110 --rows 28 --command "gh run view 48435544057"
```

The JAM-959 (ORM 2) media were made the same way, from PowerShell on Windows, after `dotnet build tools/Crossdock.TermRecord` and `cargo build --release -p orm-schema-demo --locked` in `orm/`, with `cargo` on the `PATH`. `demo` is the whole demo, `errors` and `round-trip` are one step each, and `check` runs `check` on a valid and an invalid golden file (it ends with exit code 1, from the invalid one):

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-959/demo --title "Crossdock ORM 2: the schema language (parse, located errors, round trip)" --cols 120 --rows 116 --cwd orm --command "cargo run -q --release -p orm-schema-demo --locked -- all"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-959/errors --title "Crossdock ORM 2: broken schema files refused at their line and column" --cols 120 --rows 32 --cwd orm --command "cargo run -q --release -p orm-schema-demo --locked -- errors"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-959/round-trip --title "Crossdock ORM 2: parse(print(x)) == x" --cols 120 --rows 44 --cwd orm --command "cargo run -q --release -p orm-schema-demo --locked -- round-trip"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-959/check --title "Crossdock ORM 2: check <file>, interactive" --cols 120 --rows 26 --cwd orm --command "cargo run -q --release -p orm-schema-demo --locked -- check crates/orm-schema/golden/orm-schema/v1/every-policy.cxs" --command "cargo run -q --release -p orm-schema-demo --locked -- check crates/orm-schema/golden/orm-schema/v1/bad-missing-reason-nullable.cxs"
```

The JAM-731 (DB 4) media were made the same way, from PowerShell on Windows, after `dotnet build tools/Crossdock.TermRecord` and `dotnet build tests/Crossdock.Messaging.Tests`, with `cargo` on the `PATH`. The Linux recording runs the demo built in WSL2 (Ubuntu 24.04) by `cargo build --release -p crossdb-prims-demo`, copied with `crossdb/vectors/hashes-v1.txt` to the home folder. The rivals picture renders `rivals-run1.md`, written by `run.sh --summary`. The CI recording reads CI run 48072589402 with `gh`, through a PowerShell filter saved as `crossdb/target/ci-prims.ps1` (not committed), whose content is in the JAM-731 proof of done.

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-731/vectors --title "Crossdock DB 4: published and shared vectors (.NET writes, Rust and .NET check)" --cols 150 --rows 40 --command "dotnet test tests/Crossdock.Messaging.Tests --no-build --filter FullyQualifiedName~SharedVector --logger console;verbosity=normal" --command "cargo test --release -q -p crossdb-prims --lib --manifest-path crossdb/Cargo.toml --locked -- published_vectors authors_vectors authors_reference shared_vector_file splitmix64 --format pretty"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-731/prims-windows --title "Crossdock DB 4: the primitives demo on Windows (x86_64, AVX2)" --cols 200 --rows 96 --cwd crossdb --command "cargo run -q --release -p crossdb-prims-demo --locked"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-731/prims-linux --title "Crossdock DB 4: the primitives demo on Linux (WSL2, x86_64, AVX2)" --cols 200 --rows 96 --command "wsl -d Ubuntu-24.04 --cd ~ -- ./crossdb-prims-demo --vectors hashes-v1.txt"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-731/rivals --title "Crossdock DB 4: CrossDB against the fastest rival (shipped build, run 1 of 3, WSL2, Core Ultra 9 185H)" --markdown docs/proof/media/JAM-731/rivals-run1.md
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-731/ci --title "Crossdock DB 4: CI - dispatch, shared vectors and 10^8-input differential tests on three runners" --cols 130 --rows 104 --command "gh run view 48072589402" --command "pwsh -NoProfile -File crossdb/target/ci-prims.ps1 147499255699 <pattern>" --command "pwsh -NoProfile -File crossdb/target/ci-prims.ps1 147499255699 -Summary" --command "pwsh -NoProfile -File crossdb/target/ci-prims.ps1 147499254702 <pattern>" --command "pwsh -NoProfile -File crossdb/target/ci-prims.ps1 147499254702 -Summary" --command "pwsh -NoProfile -File crossdb/target/ci-prims.ps1 147499255097 -Summary"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-731/tests --title "Crossdock DB 4: CrossDB gates, lints and tests (Windows)" --cols 160 --rows 70 --cwd crossdb --command "cargo run -q -p crossdb-policy -- check" --command "cargo clippy -q --workspace --all-targets --all-features --locked -- -D warnings" --command "cargo fmt --all --check" --command "cargo run -q -p crossdb-testreport -- run --title \"CrossDB tests (local, Windows)\" -- cargo test --workspace --all-features --locked"
```

`<pattern>` has no spaces, because TermRecord splits a command at spaces: `^\s\s(arch|features|tiers)\s{2,}|^\s\s(crc32c|xxh3_long|compare|between|select|filter|gather|prefix_sum_int|fastlanes_pack|fastlanes_unpack|seq_unpack|prefix_sum_float)\s{2,}\S+$|^\s\sOK\s\s|^Image:`.

The JAM-730 (DB 3) media were made the same way, from Git Bash on Windows, after `dotnet build tools/Crossdock.TermRecord`, with `cargo` on the `PATH`; the Linux recording runs the demo binary built in WSL2 (Ubuntu 24.04, with the Ubuntu `fio` package) by `cargo build --release -p crossdb-runtime-demo`. The CI recording reads CI run 47917318099 with `gh`, through a small PowerShell filter saved as `crossdb/target/ci-runtime.ps1` (not committed), whose content is in the JAM-730 proof of done.

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-730/runtime-windows --title "Crossdock DB 3: the runtime on Windows (IOCP)" --cols 240 --rows 62 --cwd crossdb --command "cargo run -q --release -p crossdb-runtime-demo -- --work target/runtime-demo --runtime 5"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-730/runtime-linux --title "Crossdock DB 3: the runtime on Linux (io_uring, WSL2) against fio" --cols 240 --rows 60 --command "wsl -d Ubuntu-24.04 --cd ~ -- ./crossdb-target/release/crossdb-runtime-demo --work /tmp/rtdemo --runtime 5"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-730/ci-gate --title "Crossdock DB 3: CI - the fio gate on three runners and byte-identical traces" --cols 150 --rows 52 --command "gh run view 47917318099" --command "pwsh -NoProfile -File crossdb/target/ci-runtime.ps1 146970949090 <pattern>" --command "pwsh -NoProfile -File crossdb/target/ci-runtime.ps1 146970948520 <pattern>" --command "pwsh -NoProfile -File crossdb/target/ci-runtime.ps1 146970949155 <pattern>" --command "pwsh -NoProfile -File crossdb/target/ci-runtime.ps1 146974375142 \"^(same|DIFF) .*cdbtrace$\""
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-730/tests --title "Crossdock DB 3: CrossDB gates, lints and tests (Windows)" --cols 160 --rows 60 --cwd crossdb --command "cargo run -q -p crossdb-policy -- check" --command "cargo clippy -q --workspace --all-targets --all-features --locked -- -D warnings" --command "cargo fmt --all --check" --command "cargo run -q -p crossdb-testreport -- run --title \"CrossDB tests (local, Windows)\" -- cargo test --workspace --all-features --locked"
```

`<pattern>` is `fio package|^fio version|^crossdb reactor|^gate=randread|^Image:`.

The JAM-729 (DB 2) media were made the same way on Windows, from PowerShell, after `dotnet build tools/Crossdock.TermRecord` and `cargo build --workspace --all-targets --all-features --locked` in `crossdb/`. The network share is the machine's own administrative share: create `C:\crossdb-demo` first (reaching `\localhost\C$` needs an administrator account). The CI recording reads CI run 47883904724 with `gh`, through a small PowerShell filter saved as `crossdb/target/ci-network.ps1` (not committed; `target/` is ignored), whose content is in the JAM-729 proof of done.

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-729/durability --title "Crossdock DB 2: the durability self-test and flush failures" --cols 240 --rows 68 --cwd crossdb --command "cargo run -q -p crossdb-durability-demo -- --work target/durability-demo --network \localhost\C$\crossdb-demo --network-label \localhost\C$\crossdb-demo"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-729/tests --title "Crossdock DB 2: CrossDB gates, lints and tests (Windows)" --cols 160 --rows 44 --cwd crossdb --command "cargo run -q -p crossdb-policy -- check" --command "cargo run -q -p crossdb-policy -- unsafe-crates" --command "cargo clippy -q --workspace --all-targets --all-features --locked -- -D warnings" --command "cargo fmt --all --check" --command "cargo run -q -p crossdb-testreport -- run --title `"CrossDB tests (local, Windows)`" -- cargo test --workspace --all-features --locked"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-729/ci-network --title "Crossdock DB 2: CI on Linux x86_64 and Arm refuses a real NFS mount" --cols 150 --rows 34 --cwd crossdb --command "gh run view 47883904724" --command "pwsh -NoProfile -File target/ci-network.ps1 146855675896" --command "pwsh -NoProfile -File target/ci-network.ps1 146855675261"
```

The JAM-163 media were made the same way, after `dotnet build` and the MSG 8 benchmark run above:

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-163/rpc --title "Crossdock MSG 8: 1,000 callers at once, each gets its own reply" --cols 130 --rows 34 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- rpc"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-163/rpc-timeout --title "Crossdock MSG 8: a typed timeout at exactly the set time, and the late reply recorded" --cols 120 --rows 30 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- rpc-timeout"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-163/rpc-cancel --title "Crossdock MSG 8: a cancelled request never reaches a responder" --cols 120 --rows 30 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- rpc-cancel"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-163/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-163/benchmarks --title "Crossdock MSG 8: request/reply benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.RequestReplyBenchmarks-report-github.md
```

The JAM-164 media were made the same way, after `dotnet build` and the MSG 9 benchmark runs above (`outbox`, then `outbox-bdn`):

```
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-164/outbox-restart --title "Crossdock MSG 9: an event committed before a stop is delivered after the restart" --cols 120 --rows 22 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- outbox-restart"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-164/outbox-duplicate --title "Crossdock MSG 9: the same event delivered twice has its effect once" --cols 120 --rows 18 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- outbox-duplicate"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-164/outbox-poison --title "Crossdock MSG 9: a handler that fails 5 times puts the event in its dead-letter queue" --cols 130 --rows 24 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- outbox-poison"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-164/outbox-rollback --title "Crossdock MSG 9: a rolled-back transaction publishes nothing" --cols 124 --rows 18 --command "dotnet run --project demos/Crossdock.Messaging.Demo --no-build -- outbox-rollback"
dotnet run --project tools/Crossdock.TermRecord --no-build -- record --out docs/proof/media/JAM-164/tests --title "Crossdock: all test projects" --cols 140 --rows 40 --command "dotnet test tests/Crossdock.Tests --no-build" --command "dotnet test tests/Crossdock.Pim.Tests --no-build" --command "dotnet test tests/Crossdock.PostMerge.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Tests --no-build" --command "dotnet test tests/Crossdock.TermRecord.Tests --no-build" --command "dotnet test tests/Crossdock.Messaging.Demo.Tests --no-build"
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-164/benchmarks --title "Crossdock MSG 9: outbox end-to-end benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.OutboxEndToEnd-report-github.md
dotnet run --project tools/Crossdock.TermRecord --no-build -- render --out docs/proof/media/JAM-164/benchmarks-bdn --title "Crossdock MSG 9: outbox BenchmarkDotNet benchmarks" --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.OutboxWriteBenchmarks-report-github.md --markdown BenchmarkDotNet.Artifacts/results/Crossdock.Messaging.Benchmarks.OutboxDuplicateSkipBenchmarks-report-github.md
```

## Repository automation

On a merged PR, `.github/workflows/post-merge.yml` publishes this wiki from `docs/wiki/` and wraps up the Linear ticket. In the Linear proof document it turns links relative to `docs/proof/` into links to the merge commit on GitHub (`tools/Crossdock.PostMerge/ProofLinks.cs`). Absolute URLs, in-page anchors and site paths are left as they are, in every form: `[text](url)`, `[text](<url>)` (the form Linear stores), images, autolinks and bare URLs. So a proof links to a wiki page by its full URL, `https://github.com/JesterXane/crossdock/wiki/<Page>`. It needs one repo secret:

| Secret | What it is |
| -- | -- |
| `LINEAR_API_KEY` | A Linear personal API key (Linear → Settings → Security & access → Personal API keys) |

Preview the wiki output locally:

```
REPO_URL=https://github.com/JesterXane/crossdock LINEAR_ISSUE_BASE_URL=https://linear.app/jgodowns/issue \
  dotnet run --project tools/Crossdock.PostMerge -- publish-wiki --repo-root . --wiki-dir <path to a wiki clone>
```

## Deploy

_Planned: a provider-neutral Linux machine, rented or owned, deployed with our own deployer over SSH as a systemd service behind our own reverse proxy with TLS (JAM-40). No cloud provider services are used. ARCH 58 and 59 replace the deployer with our own orchestrator and process runner._
