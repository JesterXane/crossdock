# CrossDB Architecture

_Last updated: 2026-12-14, during JAM-1057 (DB 46b and DB 167a): the SQL/JSON path engine removed (decision 25by)._

CrossDB is Crossdock's own multi-model database engine, written in Rust with the standard library only. **Most of the engine is planned.** What exists today is the workspace it will be built in, the toolchain pin, the layered crate structure (mostly empty shells), the build gates that keep it std-only, layered and honest about `unsafe`, and its CI (DB 1); and the bottom of the platform layer (DB 2): hand-written OS bindings, CRC32C, and the durability self-test that every open of a data directory runs; and the async runtime (DB 3): a thread-per-core executor with io_uring, IOCP and blocking-pool reactors, and a deterministic simulated runtime behind the same trait; and the primitives every later crate uses (DB 4): checksums, hashes, SIMD column kernels, varints, bit packing, bitsets, an arena and epoch-based memory reclamation; and the first part of its Unicode layer (DB 24a): pinned Unicode 18.0.0 and CLDR 49 data, generated property tables, case mapping and folding, UAX 29 segmentation, and collation names and versions. This page describes that as built, and marks everything else as planned.

For the code, see the [CrossDB Code Guide](CrossDB-Code-Guide). To build and test it, see [Setup and Run](Setup-and-Run#crossdb).

## Where it lives

`crossdb/` in the Crossdock repository, next to the .NET solution. It is a Cargo workspace: many crates built together, with one `Cargo.lock` and one `target/` output folder ([Cargo workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html)).

| Path | What it is |
| -- | -- |
| `crossdb/Cargo.toml` | The workspace root: a virtual manifest (no package of its own), `resolver = "3"`, members `crates/*`, `testing/*`, `tools/*`, `demos/*`, and the keys every member inherits (`[workspace.package]`: version, edition 2024, `rust-version`, licence file, `publish = false`). |
| `crossdb/rust-toolchain.toml` | Pins Rust **1.100.1** with the `clippy` and `rustfmt` components and the `minimal` profile, as `global.json` pins the .NET SDK. rustup reads it whenever a cargo or rustc command runs inside `crossdb/` ([rustup overrides](https://rust-lang.github.io/rustup/overrides.html)). |
| `crossdb/.cargo/config.toml` | `rustflags = ["-D", "warnings"]`: warnings are errors in every build, as `Directory.Build.props` makes them for .NET. |
| `crossdb/Cargo.lock` | Committed. It lists only the workspace's own crates. CI builds with `--locked`. |
| `crossdb/crates/` | The 34 engine crates. |
| `crossdb/testing/` | The 13 test crates. |
| `crossdb/tools/` | Tools that never ship: `crossdb-policy` and `crossdb-testreport` (CI), `crossdb-ucdgen`, the Unicode table generator (DB 24a), and `crossdb-tzgen`, the time zone table generator (DB 23). |
| `crossdb/data/` | Pinned standards data: Unicode 18.0.0 and CLDR 49 files, the IANA time zone database 2026f, with their checksums and licences in `crossdb/data/README.md`. Files over 1 MB are in Git LFS. |
| `crossdb/demos/` | Demo programs for visual demos: `crossdb-gates-demo` (DB 1), `crossdb-durability-demo` (DB 2), `crossdb-runtime-demo` (DB 3), `crossdb-prims-demo` (DB 4), `crossdb-fuzz-demo` (DB 6), `crossdb-format-demo` (DB 10), `crossdb-unicode-demo` (DB 24a), `crossdb-types-demo` (DB 23), `crossdb-bench-demo` (DB 9), `crossdb-crossql-demo` (DB 167), `crossdb-lock-demo` (DB 17a), `crossdb-diag-demo` (DB 11), `crossdb-parse-demo` (DB 35), `crossdb-bind-demo` (DB 36), `crossdb-ir-demo` (DB 37), `crossdb-plan-demo` (DB 46), `crossdb-page-demo` (DB 13), `crossdb-wal-demo` (DB 16), `crossdb-recovery-demo` (DB 17), `crossdb-txn-demo` (DB 28a), `crossdb-buffer-demo` (DB 14), `crossdb-mvcc-demo` (DB 28), and `crossdb-btree-demo`, `crossdb-placement-demo`, `crossdb-doc-demo` and `crossdb-graph-demo` (DB 18), with `crossdb-demo-shell`, the CrossQL shell the last two share. |

## Layers

Every crate declares its layer in its own `Cargo.toml`:

```toml
[package.metadata.crossdb]
layer = "storage"
```

Cargo ignores `package.metadata` and leaves it to tools ([the metadata table](https://doc.rust-lang.org/cargo/reference/manifest.html#the-metadata-table)); `crossdb-policy` reads it.

| Rank | Layer | Crates (empty shells unless marked built) | Planned in |
| -- | -- | -- | -- |
| 0 | platform | `crossdb-sys` (built, DB 2), `crossdb-rt`, `crossdb-prims` (built: CRC32C in DB 2, the generators and the SPSC ring in DB 3, the rest in DB 4), `crossdb-io` (file I/O and the durability self-test built, DB 2), `crossdb-crypto`, `crossdb-tls`, `crossdb-compress`, `crossdb-unicode` (case mapping, segmentation and collation names built, DB 24a; identifier classes built, DB 24b), `crossdb-types` (built, DB 23: types, values, `row-record/1`, `row-key/1`), `crossdb-diag` (built, DB 11) | DB 2, DB 3, DB 4, DB 102, DB 53, DB 79, DB 24, DB 23 |
| 1 | storage | `crossdb-buffer` (built, DB 14), `crossdb-page` (built, DB 13), `crossdb-wal` (built, DB 16), `crossdb-recovery` (built, DB 17), `crossdb-access`; `crossdb-diag-store` (built, DB 11) | DB 13 to DB 20 |
| 2 | transactions | `crossdb-txn`, `crossdb-lock`, `crossdb-mvcc`, `crossdb-table` (built, DB 18: tables, secondary and filtered indexes) | `crossdb-txn`: single-writer transactions, built (DB 28a); `crossdb-mvcc`: the version store, built (DB 28); locks (DB 30) planned |
| 3 | catalog | `crossdb-catalog` (built, DB 36: the read-only `Catalog` interface and the in-memory catalog; DB 25 adds the durable one) | DB 25 |
| 4 | query | `crossdb-crossql` (built, DB 35), `crossdb-bind` (built, DB 36), `crossdb-ir` and `crossdb-lower` (built, DB 37), `crossdb-opt` (access paths and `EXPLAIN` built, DB 46), `crossdb-exec` (the executor built, DB 41; filtered-index predicates, DB 18), `crossdb-jit` | DB 35 to DB 43, DB 68, DB 167 |
| 5 | autonomy | `crossdb-tune` | DB 88 onwards |
| 6 | distribution | `crossdb-raft`, `crossdb-cluster`, `crossdb-dfs`, `crossdb-batch` | DB 115, DB 122, DB 127, DB 130 |
| 7 | interfaces | `crossdb-wire`, `crossdb-server` (binary), `crossdb-ffi` (built, DB 27: embedded mode, the C ABI), `crossdb-cli` (binary) | DB 51, DB 52, DB 137 |
| – | test | `crossdb-sim`, `crossdb-jepsen`, `crossdb-certify`; `crossdb-probe` (built, DB 2), `crossdb-bench` (built, DB 3 and DB 9), `crossdb-fuzz`, `crossdb-logic` and `crossdb-md5` (built, DB 6), `crossdb-bench-format` (built, DB 9), `crossdb-golden` (built, DB 10), `crossdb-unicode-tables` (built, spike JAM-942: the table design prototypes), `crossdb-crossql-corpus` (built, DB 167), `crossdb-abigen` and `crossdb-abi-conformance` (built, DB 27) | DB 5, DB 8, DB 12 |
| – | tool | `crossdb-policy`, `crossdb-testreport`, `crossdb-ucdgen`, `crossdb-tzgen`, `crossdb-errgen` | built (DB 1, DB 11, DB 23, DB 24a) |
| – | demo | `crossdb-gates-demo`, `crossdb-durability-demo`, `crossdb-runtime-demo`, `crossdb-prims-demo`, `crossdb-fuzz-demo`, `crossdb-format-demo`, `crossdb-unicode-demo`, `crossdb-types-demo`, `crossdb-bench-demo`, `crossdb-crossql-demo`, `crossdb-lock-demo`, `crossdb-diag-demo`, `crossdb-parse-demo`, `crossdb-bind-demo`, `crossdb-ir-demo`, `crossdb-page-demo`, `crossdb-wal-demo`, `crossdb-recovery-demo`, `crossdb-txn-demo`, `crossdb-buffer-demo`, `crossdb-mvcc-demo`, `crossdb-plan-demo`, `crossdb-btree-demo`, `crossdb-placement-demo`, `crossdb-demo-shell`, `crossdb-doc-demo`, `crossdb-graph-demo` | built (DB 1 to DB 4, DB 6, DB 9, DB 10, DB 11, DB 13, DB 14, DB 16, DB 17, DB 17a, DB 18, DB 23, DB 24a, DB 28, DB 28a, DB 35, DB 36, DB 37, DB 46, DB 167) |

The rules (`crossdb/tools/crossdb-policy/src/layering.rs`, `Layer::may_depend_on`):

- An **engine** crate may depend on crates in its **own layer or a lower one**, never a higher one, and never on test, tool or demo crates. Same-layer dependencies are allowed; Cargo itself rejects cycles.
- A **test** crate may depend on any engine crate and on other test crates.
- A **tool** crate may depend on other tools only, never on the engine.
- A **demo** crate may depend on anything.

These are the built-in layers of `crossdb/`. Since ARCH 1 (JAM-668) another workspace can run the same gates with its own settings, in its root `Cargo.toml` (`crossdb/tools/crossdb-policy/src/workspace.rs`):

- `[workspace.metadata.policy] layers = [...]`, lowest first, with each crate declaring `[package.metadata.policy] layer`. `test`, `tool` and `demo` stay built in. An empty list (`layers = []`) leaves only those three, as `orm/` starts (JAM-958). With no list, `crossdb/`'s engine layers and `[package.metadata.crossdb]` key are the default.
- `path-workspaces = ["../crossdb"]`: a path dependency may go into a member of a listed workspace, and the std-only gate checks that workspace too. Layering applies within a workspace only.
- `fuzz-targets`: the folder of the workspace's fuzz targets.

`arch/` uses all three. `workspace::load_alone` loads one workspace without its `path-workspaces` siblings, for `arch-fitness`, which needs only that workspace's manifests. The module boundaries of the C# app are checked by `arch-fitness` ([Architecture](Architecture#service-catalog-and-fitness-functions-arch-1)).

## The build gates

`crossdb-policy check` runs three gates. Each finding names the file, the line and the rule, with a message that says what to do. In CI it also prints GitHub error annotations, so the finding shows on the PR's diff.

1. **std-only (rule 12).** Every dependency, in every dependency table (`[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`, and their `[target.'cfg(...)'.*]` forms), must be `{ path = "..." }` to a member of the workspace, directly or through `[workspace.dependencies]`. A version string, a `git`/`registry`/`branch`/`tag`/`rev` key, or a path outside the workspace fails. So do `[patch]`, `[replace]`, and `[source]`/`[registries]` in `.cargo/config.toml`. `Cargo.lock` must exist, and every package in it must be a workspace member with no `source` line.
2. **Crate layering.** Every member declares a known layer, and every dependency follows the rules above.
3. **`unsafe` (rule 15).** A source scan of every `.rs` file:

   | Form | Needs |
   | -- | -- |
   | `unsafe { ... }`, `unsafe impl`, `unsafe extern "C" { ... }`, `#[unsafe(...)]` | a `// SAFETY:` comment directly above (attribute lines may sit in between) |
   | `unsafe fn`, `unsafe trait` | a `# Safety` section in its doc comment |
   | any other use of `unsafe` | fails as an unrecognized form |

   A crate with no `unsafe` at all must declare `#![forbid(unsafe_code)]` in every crate root, so the compiler keeps it that way ([lint levels](https://doc.rust-lang.org/rustc/lints/levels.html)). Every crate does today except the two that use `unsafe` since DB 2: `crossdb-prims` (the hardware CRC32C path) and `crossdb-sys` (the OS bindings).

A fourth gate, **formats (rule 14, DB 10)**, is its own command, `crossdb-policy formats`, described under [Formats (DB 10)](#formats-db-10).

The gates fail closed: a manifest the policy tool's TOML reader cannot fully parse, a `Cargo.toml` under `crossdb/` that is not a workspace member, or an unsupported `workspace.members` pattern is itself a finding.

## The platform layer (DB 2)

DB 2 built the bottom of the engine: the only code that talks to the operating system, and the check that the storage under a data directory really keeps what it is told to keep. The code is described file by file in the [CrossDB Code Guide](CrossDB-Code-Guide#db-2-platform-layer-os-bindings-and-the-durability-self-test).

### Supported targets

`crossdb-sys` compiles for x86_64 and aarch64 Linux with glibc, and x86_64 Windows. Any other target stops the build with a `compile_error!` (`crossdb/crates/crossdb-sys/src/lib.rs`). CI runs every test natively on all three.

### `crossdb-sys`: hand-written OS bindings

No binding crate is used (rule 12). Each OS function is declared by hand in a private module, `linux.rs` (`extern "C"`, glibc symbols, which `std` already links) or `windows.rs` (`extern "system"`, linked from `kernel32.dll` and `bcrypt.dll` with `raw-dylib`, so no import library from the Windows SDK is needed: [external blocks](https://doc.rust-lang.org/reference/items/external-blocks.html#dylib-versus-raw-dylib)). Constants and struct layouts come from the Linux UAPI headers and the Win32 documentation; tests check struct sizes and offsets, and check the values the documentation does not print against the running OS. Everything public is safe to call.

| Need | Linux | Windows |
| -- | -- | -- |
| Open, optionally bypassing the page cache | `open64` with `O_DIRECT`, `O_DSYNC` ([open(2)](https://man7.org/linux/man-pages/man2/open.2.html)) | `CreateFileW` with `FILE_FLAG_NO_BUFFERING`, `FILE_FLAG_WRITE_THROUGH`, optionally `FILE_FLAG_OVERLAPPED` ([CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)) |
| Positional read and write | `pread64`, `pwrite64` | `ReadFile`, `WriteFile` with an `OVERLAPPED` offset; `GetOverlappedResult` and an event per call on an overlapped handle |
| Flush | `fdatasync`, `fsync`; a directory with `fsync` on an `O_DIRECTORY` descriptor | `FlushFileBuffers`, on a directory through a `FILE_FLAG_BACKUP_SEMANTICS` handle |
| Preallocate, resize | `fallocate64` (mode 0), `ftruncate64` | `SetFileInformationByHandle` (`FileAllocationInfo`, `FileEndOfFileInfo`) |
| Direct-I/O alignment | `statx` with `STATX_DIOALIGN` ([statx(2)](https://man7.org/linux/man-pages/man2/statx.2.html)) | `GetFileInformationByHandleEx` (`FILE_STORAGE_INFO`) and `IOCTL_STORAGE_QUERY_PROPERTY` (`StorageAccessAlignmentProperty`) on the volume |
| File system type | `fstatfs64`: the `f_type` magic number ([statfs(2)](https://man7.org/linux/man-pages/man2/statfs.2.html)) | `GetVolumeInformationByHandleW` (name), `GetFinalPathNameByHandleW` (UNC path), `GetVolumePathNameW` and `GetDriveTypeW` (`DRIVE_REMOTE`, `DRIVE_RAMDISK`) |
| Memory | `mmap64`, `munmap`, `madvise`, `mprotect` | `VirtualAlloc`, `VirtualFree` |
| Random bytes | `getrandom` ([getrandom(2)](https://man7.org/linux/man-pages/man2/getrandom.2.html)) | `BCryptGenRandom` with the system-preferred RNG |

`AlignedBuf` (heap memory at a chosen alignment, through `std::alloc`) and `Mapping` (anonymous memory from the OS) hold the memory that direct I/O needs. File descriptors and handles are closed by `std`'s `OwnedFd` and `OwnedHandle`.

### CRC32C

`crossdb_prims::crc32c` computes CRC32C (the Castagnoli polynomial, used by iSCSI, [RFC 3720](https://www.rfc-editor.org/rfc/rfc3720)) with the SSE4.2 `crc32` instruction on x86_64 or the ARMv8 CRC32C instructions on aarch64, chosen at run time after feature detection ([is_x86_feature_detected](https://doc.rust-lang.org/std/arch/macro.is_x86_feature_detected.html)), and with a table-driven slicing-by-8 loop otherwise. Tests check both paths against the RFC 3720 appendix B.4 vectors and against a bit-by-bit reference at every length up to 290 bytes and every start offset 0 to 7.

### The durability self-test and flush failures

Every open of a data directory (`crossdb_io::Storage::open`) runs the self-test first (`crossdb/crates/crossdb-io/src/selftest.rs`). It creates a probe file with a random name, then:

1. reads the file system type and every network signal, and fails on **network** storage (Linux NFS or SMB/CIFS magic; Windows UNC path, `DRIVE_REMOTE` or an `NFS` file-system name), **volatile** storage (tmpfs, ramfs, a RAM disk) and **FUSE**;
2. reopens the probe with **direct I/O**; failing to is a failure;
3. finds the **alignment**: what the OS reports (`statx`, or `FILE_STORAGE_INFO`), verified by a real aligned transfer, or, when the OS reports nothing, the first of 512, 1024, 2048 and 4096 bytes that works; it also records whether a read at half the alignment is rejected, which shows the OS enforces it;
4. **preallocates** the probe; an error (for example `EOPNOTSUPP` from `fallocate`) is a failure;
5. writes **16 pages of random bytes** (a page is the alignment, at least 4096 bytes), each from an aligned buffer at an aligned offset, **flushes** the file and the directory, **reads them back** with direct I/O and compares;
6. deletes the probe and flushes the directory again.

It never stops at the first failure, so the report lists every problem. An SMB share on Windows reports the server's own file-system name (`NTFS` in a local run against `\\localhost\C$`), so the UNC path and `DRIVE_REMOTE` are what identify it.

**Refuse or warn.** By default (`DurabilityPolicy::Refuse`) a failed self-test means the directory does not open. `DurabilityPolicy::Warn` opens it anyway and emits the failure as an event on every open. The policy is an open option only: no environment variable or configuration file can change it.

**A failed flush is never retried.** After `fsync` reports an error, Linux may already have dropped the dirty pages, so a retry can succeed with the data gone ([fsync(2)](https://man7.org/linux/man-pages/man2/fsync.2.html); PostgreSQL's analysis at [Fsync Errors](https://wiki.postgresql.org/wiki/Fsync_Errors)). What happens instead depends on the mode:

| Mode | On a failed flush | Then |
| -- | -- | -- |
| `Mode::Server` | emit `flush.failed` with `action=abort`, then `std::process::abort()` | the restart opens the directory (self-test) and recovery decides what survived |
| `Mode::Embedded` | emit `flush.failed` with `action=poison`; the instance is poisoned | every later call on the instance or its files fails with `Poisoned` (and emits `instance.poisoned`) until the directory is opened again, which runs recovery |

The test-only [probe journal](CrossDB-Probe-Journal-Format) proves this end to end: after an injected flush failure, in both modes, recovery keeps every acknowledged record and no torn one.

Since DB 18 (decision 99) the transaction engine checks the instance too. Its page cache publishes a commit's pages before the commit's log flush, so after a failed flush the pages in memory may hold a commit that is not durable. Once the instance is poisoned, `Engine::begin_write` and every read transaction's `ReadTxn::pages` return the same `Poisoned` error through `Storage::check` (`crossdb/crates/crossdb-txn/src/engine.rs`, `Engine::healthy`). The test `a_poisoned_engine_refuses_reads_and_writes_until_it_is_reopened` (`crossdb/crates/crossdb-table/tests/engine.rs`) and the durability demo's parts 3c and 3d prove this on a table: the poisoned engine refuses both the next commit and any read, and after a reopen every acknowledged order is back.

### The data-directory lock (DB 17a)

Only one open `Storage` at a time holds a data directory, so two processes can never write the same files (`crossdb/crates/crossdb-io/src/storage.rs`). Once the self-test lets the directory open, `Storage::open` takes an exclusive lock on one byte, at offset 2^62, of `crossdb.lock` in the directory's root (`crossdb_sys::lock`):

| OS | Lock | Released |
| -- | -- | -- |
| Linux | an open file description lock, `fcntl(F_OFD_SETLK)` with `F_WRLCK` ([fcntl(2)](https://man7.org/linux/man-pages/man2/fcntl.2.html), Linux 3.15 and later). It belongs to the open file, so a second open conflicts even in the same process, and closing another descriptor of the file does not release it | when the last descriptor of that open file closes, including at process exit or kill |
| Windows | `LockFileEx` with `LOCKFILE_EXCLUSIVE_LOCK \| LOCKFILE_FAIL_IMMEDIATELY` ([LockFileEx](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex)). Windows byte-range locks are mandatory, so the locked byte lies past any data and other processes can still read the record. The file is shared for reading and writing but not deleting | by `UnlockFileEx` when the `Storage` is dropped; at exit or kill by the OS, which Microsoft says happens after a delay that depends on system resources |

Locking past the end of a file is allowed on both systems, so the file never grows. The lock is held until the last clone of the `Storage` (and every file opened from it) is dropped.

The holder then writes a [holder record](CrossDB-Lock-Holder-Format) into the file: its PID, host name, mode, CrossDB version and start time. A second open, from any process (or from the same process), is refused with `OpenError::InUse { holder }`, whose message names the holder: `in use by PID 4120 on db1 (embedded, crossdb 0.1.0, since 2026-12-09T14:02:11Z)`. `holder` is `None` when the record is missing or does not decode. **Only the OS lock decides**: a record left by a killed holder never blocks the next open, which replaces it.

The self-test runs before the lock (approved by the user on 2026-12-09), so network, volatile or FUSE storage is refused for its real reason, not for a lock the storage cannot provide. The self-test's probe file has a unique name, so two processes opening at once cannot collide before the lock decides. CrossDB never deletes `crossdb.lock`.

Tested on Linux and Windows across real processes (`crates/crossdb-io/tests/lock.rs`): a second process is refused and told the holder's PID, host, mode and version; the directory opens at once after the holder is killed or exits; a stale or unreadable record never decides. DB 27 maps `InUse` to the C ABI's "in use" status.

### Events (rule 8)

The platform reports through typed events (`crossdb_sys::events::Event`) sent to an `EventSink`, not through log strings. The names were approved by the user on 2026-12-07; DB 11 (JAM-738) adds the exporter.

| Event | When |
| -- | -- |
| `storage.detected` | the self-test learned the file system (`fs`, `fs_name`, `remote`, `volatile`, `remote_signals`) |
| `storage.alignment` | the alignment was determined (`memory_align`, `offset_align`, sector sizes, `source`: `statx`, `storage-info` or `trial`, `half_rejected`) |
| `selftest.passed` | the self-test passed (`pages`, `page_size`, `micros`) |
| `storage.in_use` | `Storage::open` refused a directory another open file holds (DB 17a): `pid`, `host`, `mode`, `version` and `since` from the holder record, or `holder=unreadable` |
| `selftest.failed` | it failed (`problems`, `detail`, `action`: `refused` or `warned`) |
| `recovery.started` | recovery began (DB 17): `checkpoint` (the checkpoint record's LSN, 0 for none) and `start` (where analysis reads from) |
| `recovery.loser_undone` | recovery rolled back one transaction that had not committed (DB 17): `txn`, `clrs` (the CLRs this run wrote for it) and `abort_lsn` |
| `recovery.finished` | redo and undo are done (DB 17): `losers`, `records_redone`, `pages_redone`, `log_bytes` and `duration_us` |
| `checkpoint.taken` | a checkpoint was written (DB 17): `lsn`, `begin`, `trigger` (`time`, `log`, `shutdown`, `recovery` or `request`), `txns` and `pages` |
| `txn.commit` | a write transaction committed (DB 28a): `txn`, `lsn` (its commit record; 0 when it changed nothing), `pages` (published) and `durability` (`durable` or `relaxed`) |
| `txn.rollback` | a write transaction rolled back, on request or when dropped uncommitted (DB 28a): `txn`, `clrs` and `abort_lsn` (0 when it changed nothing) |
| `txn.busy` | a write transaction gave up waiting for the writer's turn (DB 28a, WARN): `waited_ms` |
| `txn.snapshot_too_old` | a read transaction passed the snapshot age limit and its snapshot was released (DB 28a, WARN): `age_ms` and `limit_ms` |
| `txn.version_store_large` | the version store's bytes (row undo plus page copies) passed its limit, 25% of the buffer budget; once per crossing (DB 28, WARN): `bytes`, `limit` and `oldest_age_ms` (the oldest pinned snapshot's age) |
| `mvcc.pruned` | the pruner freed row versions no pinned snapshot reads (DB 28): `versions` and `bytes` |
| `btree.online_build_done` | an online index build finished and the index is ready (DB 18): `index` (object ID), `entries`, `rounds` (catch-up rounds, the final one included) and `ms` |
| `btree.online_build_abandoned` | an online index build did not finish and its pages were freed: it failed, or the engine found it unfinished when it opened (DB 18, WARN): `index` and `pages` |
| `graph.csr_rebuilt` | the scheduler rebuilt a CSR region of an adjacency index with its delta merged in (DB 18): `edge_table`, `direction` (`out` or `in`), `first` and `last` (the region's source UIDs), `pages_written`, `pages_freed` and `delta_merged` |
| `buffer.spill` | a write transaction's private pages first spilled to a spill file (DB 14): `txn`, `class` and `file` |
| `buffer.full` | a page could not be loaded because every frame the pool could evict is pinned; the load fails with `OutOfMemory` (DB 14, WARN): `needed`, `budget` and `pinned` (bytes) |
| `flush.failed` | a flush failed (`path`, `error`, `os_code`, `action`: `abort` or `poison`) |
| `instance.poisoned` | a call was refused because the instance is poisoned (`reason`) |

Each event has a stable `key=value` line form (`Event::kv_line`). Sinks today: `NoopSink`, `RecordingSink` (tests), `WriterSink` (one line per event, for example to stderr) and, since DB 11, `crossdb_sys::diag::TelemetrySink`, which hands each event to the [telemetry hub](#errors-diagnostics-and-telemetry-db-11) at its severity (`Event::severity`: failures and `storage.in_use` are ERROR; a skipped runtime registration, `txn.busy`, `txn.snapshot_too_old`, `txn.version_store_large` and `buffer.full` WARN; the rest INFO). Through the console exporter's key=value style its lines are byte-identical to `Event::kv_line` (test `console_lines_through_telemetry_are_byte_identical_to_kv_line`).

### Fault injection

`crossdb_sys::fault` has the `FileIo` trait (the file calls the layers above use), `FaultyFile`, which wraps any `FileIo` and fails the calls its rules match, and, behind the Cargo feature `fault-injection`, a hook in the real calls of `DirectFile` that consults process-wide rules (`fault::inject`). Tests and the demo turn the feature on; a build that does not ask for it has no hook at all.

## The runtime (DB 3)

`crossdb-rt` (layer `platform`) is CrossDB's own async runtime. Everything that does I/O in CrossDB is written once against the `crossdb_rt::Runtime` trait (`crossdb/crates/crossdb-rt/src/lib.rs`), which two runtimes implement:

| Runtime | What it is | Used for |
| -- | -- | -- |
| `RealRuntime` | One OS thread per core, pinned, each running its own tasks over its own reactor | the engine, the benchmark and the shared I/O tests |
| `SimRuntime` | One thread, virtual time, in-memory files and TCP, every choice drawn from one seeded generator | deterministic simulation (DB 5 drives it); the golden traces |

The trait covers spawning (`spawn`, `submit_to` another core), time (`now`, `sleep`), randomness (`random_u64`), positional file I/O (`read_at`, `write_at`, `write_at_and_sync`, `sync`) and TCP (`listen`, `accept`, `connect`, `send`, `recv`), plus `metrics`. I/O methods take an owned buffer and return it with the result (`(io::Result<usize>, Buf)`): the kernel may still be using the memory after the caller has stopped waiting, so the caller never lends it.

### Executor: thread-per-core

- `RealRuntime::block_on` starts one thread per configured core and pins it (`crossdb_sys::thread`). Each core has its own run queue, timer wheel, operation table and reactor. Tasks are not `Send` and never move between cores; cores share no task state.
- Cores talk only through messages: a bounded lock-free single-producer single-consumer ring per ordered pair of cores (`crossdb_prims::spsc`), with a per-sender overflow queue when a ring is full. `submit_to(core, f)` runs `f` on that core and returns a handle to its result.
- A waker that fires on another thread (a fallback worker, another core) pushes the task id into the owning core's inbox and nudges the core awake: an eventfd write on io_uring, a posted completion packet on IOCP, `Thread::unpark` on the fallback.
- Each turn of the loop: take messages, poll up to `poll_budget` (128) ready tasks, fire due timers, then wait in the reactor (not at all if work is ready, else until the next timer).

### Reactors

At start-up the runtime probes and picks one per process, and emits the choice as events (`runtime.probe`, `runtime.reactor`). `ReactorChoice::Fallback` forces the fallback; forcing an interface the OS lacks is an error.

| Reactor | Where | How |
| -- | -- | -- |
| io_uring | Linux 6.1 or later | Our own bindings over the raw `io_uring_setup`, `io_uring_enter` and `io_uring_register` system calls, with `IORING_SETUP_SINGLE_ISSUER` (Linux 6.0) and `IORING_SETUP_DEFER_TASKRUN` (Linux 6.1, which requires the first) ([io_uring_setup(2)](https://man7.org/linux/man-pages/man2/io_uring_setup.2.html)). The probe checks the kernel and the opcodes the runtime needs. A per-core pool of registered buffers (default 32 of 16 KiB) is used with `READ_FIXED`/`WRITE_FIXED`; files are registered in a sparse file table on open. A write-then-flush is one linked chain (`WRITE` with `IOSQE_IO_LINK`, then `FSYNC`): the flush is not started before the write completes, and an error in the write cancels it ([io_uring_enter(2)](https://man7.org/linux/man-pages/man2/io_uring_enter.2.html)). A dropped operation is cancelled with `ASYNC_CANCEL`, and its buffer is kept until the kernel's completion arrives. |
| IOCP | Windows | Files and sockets are opened overlapped and associated with the core's completion port; completions are taken 64 at a time with `GetQueuedCompletionStatusEx`. `FlushFileBuffers` takes no `OVERLAPPED` parameter ([FlushFileBuffers](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers)), so a write-then-flush is the write, then the flush on a helper thread that posts its result to the port with `PostQueuedCompletionStatus`. Sockets use `AcceptEx` and `ConnectEx`. |
| Fallback | Everywhere | A per-core pool of up to 32 blocking worker threads (started on demand) running the same operations with blocking calls, and posting each result back to the core. For kernels without io_uring or sandboxes whose seccomp profile blocks it. On Windows it opens files overlapped too: without `FILE_FLAG_OVERLAPPED`, "I/O operations are serialized" on the handle ([CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)), which held 32 workers to one read at a time. |

One I/O test suite (`crossdb/crates/crossdb-rt/tests/runtime_suite.rs`) runs on every reactor the OS has: io_uring and the fallback on Linux, IOCP and the fallback on Windows.

### Timers and cancellation

Each core has a hierarchical timing wheel (`crossdb/crates/crossdb-rt/src/wheel.rs`, after G. Varghese and T. Lauck, "Hashed and hierarchical timing wheels", SOSP 1987, [doi:10.1145/37499.37504](https://doi.org/10.1145/37499.37504)): 1 ms ticks, 6 levels of 64 slots by default, all configurable. A timer is placed in the level of the highest base-64 digit in which its deadline differs from the current tick, and is placed again, one level lower, when its slot comes round. Dropping a future cancels what it was waiting on: its timer is removed, its I/O operation is cancelled in the kernel.

### Deterministic mode

`SimRuntime::run(config, workload)` runs a workload on simulated cores in one thread. A `BTreeMap` keyed by (virtual time, sequence number) holds every pending event; when no task is ready, time jumps to the next event, so an hour of simulated sleep takes no real time. Which ready task runs next, and how long each simulated file, network and message operation takes, are drawn from one xoshiro256** generator seeded through SplitMix64 (`crossdb_prims::rng`), as the generators' authors suggest ([prng.di.unimi.it](https://prng.di.unimi.it/)). A run that has live tasks, none ready and no event pending stops with `SimError::Deadlock`; a runaway loop stops at `max_polls`.

Every scheduling choice, timer and operation is written to the **runtime trace**, a rule 14 format: see [CrossDB Runtime Trace Format](CrossDB-Runtime-Trace-Format). The same seed gives the same trace, byte for byte, on every OS and CPU; golden traces for fixed seeds are committed and checked in CI on all three legs.

### Observability (rule 8)

Per core: queue depth, tasks spawned and completed, polls, poll time, operations submitted and completed, I/O latency (submit to completion), and messages sent and received. Counters are atomics; poll time and I/O latency are 64-bucket log2 histograms. `Runtime::metrics()` returns a snapshot of every core plus a merged total, and `MetricsSnapshot::kv_lines` prints them as `key=value` lines. The probe, the reactor choice and any registration that was skipped (`runtime.registration_skipped`) are events through DB 2's `EventSink`.

### The random-read gate

`crossdb/testing/crossdb-bench` measures 4 KiB direct random reads with one pinned core and 32 reads in flight, then runs fio with the same job (`randread`, `direct=1`, `iodepth=32`, `numjobs=1`, a 1 GiB file, 30 s after a 5 s ramp; engine `io_uring` on Linux, `windowsaio` on Windows) on the same runner. CrossDB must reach at least 80% of fio's IOPS. fio is a test-only reference tool (CLAUDE.md rule 12). Since DB 9 the gate runs in the nightly benchmarks, as 9 paired runs judged with a rank-sum test (see [the benchmark harness](#the-benchmark-harness-and-regression-gate-db-9)), not on every push.

## The primitives (DB 4)

`crossdb/crates/crossdb-prims` holds the building blocks every later crate uses. Each byte format they define (checksums, hashes, varints, bit-packing layouts) has a format ID and is specified on [CrossDB Storage Format](CrossDB-Storage-Format) (rule 14). The code is walked through in the [Code Guide](CrossDB-Code-Guide#db-4-primitives-hashing-simd-varints-memory-reclamation).

| Module | What it is | Tested against |
| -- | -- | -- |
| `crc32c` | CRC-32C (`crc32c/1`). Hardware paths, fastest first: 256-bit carry-less folding (VPCLMULQDQ) fused with three `crc32` instruction chains; the same with 128-bit folding (PCLMULQDQ); three `crc32` chains joined by a carry-less multiply; one chain; the ARMv8 CRC32C instructions; a slicing-by-8 table | RFC 3720 appendix B.4 vectors; Crossdock.Messaging's CRC32C (shared vector file); every path against the software path at every length to 20,000 bytes |
| `xxhash` | XXH64 (`xxh64/1`), XXH3-64 and XXH3-128 (`xxh3-64/1`, `xxh3-128/1`), seeded, one-shot and streaming. The long-input loop runs on AVX2 or SSE2 vectors | .NET `System.IO.Hashing` (`XxHash64`, `XxHash3`, `XxHash128`) on the shared vector file |
| `siphash` | SipHash-c-d (`siphash-c-d/1`), 64- and 128-bit output; CrossDB uses SipHash-1-3 for hash tables keyed by user data; `RandomSipState` keys it from the OS random source | the authors' published SipHash-2-4 vectors; SipHash-1-3 output of the authors' reference C code |
| `varint` | LEB128 (`leb128/1`) and zigzag (`zigzag/1`), canonical encodings only; one-value and batch encode and decode | .NET `BinaryWriter.Write7BitEncodedInt64` (shared vector file); a byte-at-a-time reference on random and corrupted inputs |
| `bitpack` | The FastLanes 1024-value interleaved layout (`fastlanes-pack/1`) and its transpose (`fastlanes-transpose/1`), and the sequential Parquet-order layout (`seq-pack/1`); one branch-free kernel per bit width | golden files from the FastLanes authors' kernels; round trips at every width |
| `simd` | Compare (six operators and BETWEEN, against a constant or a column, IEEE or total float order) to bitmasks; bitmask to selection vector; filters that chain on selection vectors; gather (checked and unchecked); prefix sums. Element types: 8- to 64-bit integers, `f32`, `f64` | every tier against the scalar tier: a sample in every test run, 10^8 inputs per kernel, type and tier in CI |
| `bitset` | Fixed-length bitset in `u64` words (the bitmask layout of `simd`); `RankSelect`, a rank9 index (Vigna, 2008) with select hints | scanning rank and select |
| `arena` | A bump arena in growing chunks; values with destructors are dropped at reset or drop; reset keeps the chunks | Miri; drop-order and alignment tests |
| `epoch` | Epoch-based reclamation (Fraser, 2004): pinned guards, retired objects freed two epochs later | Miri; a pinned reader blocking reclamation; concurrent readers and writers never reading freed memory |
| `libm` (DB 18) | `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `exp`, `ln`, `log10` and `pow` on `f64`, on the algorithms of Sun's fdlibm 5.3 ([netlib.org/fdlibm](https://www.netlib.org/fdlibm/)): the same argument reduction (Payne–Hanek above 2^20 π/2), approximations and coefficients. Only IEEE 754 basic operations, `sqrt` and `floor`, and never a fused multiply-add, so each result is the same bits on every platform; `f64::sin` and its kin call the platform's C library, whose results differ between platforms (JAM-745 decision 104). `crossdb-exec`'s `SIN`, `COS`, `TAN`, `ASIN`, `ACOS`, `ATAN`, `ATAN2`, `EXP`, `LN`, `LOG`, `LOG10` and `POWER` call it (decision 195) | every special case of C11 Annex F (F.10) bit for bit; all 2,258 round-to-nearest vectors of libc-test's `sanity`, `special` and `ucb` sets (`crossdb/data/libc-test/`) within 1 ulp of the exact value; the platform's functions on 1,000,000 seeded inputs each, within 1 ulp, where a `log10` disagreement over 1 ulp (glibc's own error) is judged against log10 computed exactly with 256-bit fixed point (`crates/crossdb-prims/tests/libm.rs`) |

### SIMD tiers and measured dispatch

CrossDB requires only plain x86-64 (or aarch64). SSE4.2, AVX2 and AVX-512 are detected at run time on x86-64 ([is_x86_feature_detected](https://doc.rust-lang.org/std/arch/macro.is_x86_feature_detected.html)); NEON is part of aarch64 and always used. Every kernel has a scalar tier, which runs anywhere, runs under Miri, and is the reference the other tiers are tested against. Kernels use stable `std::arch` intrinsics; `std::simd` is nightly-only and not used.

The widest tier is not always the fastest, so each kernel family runs on the tier **measured** fastest on the machine (`crates/crossdb-prims/src/simd/calibrate.rs`). On first use, every available tier of every family runs a small L1-resident workload in interleaved rounds, and the tier with the lowest time wins (about 5 ms, once per process). Results never depend on the tier, so the choice changes only speed.

CrossDB ships one build for the baseline CPU, so only code inside a function compiled with `#[target_feature]` uses the faster instructions. Every hot loop therefore runs in such a function, chosen at run time: the SIMD kernels per tier, the CRC32C helpers, the gather's row-number check (AVX2 or SSE4.1), rank and select (POPCNT, BMI1, BMI2) and the varint batch functions (AVX2). Benchmarks against rivals use this same build ([CrossDB Code Guide](CrossDB-Code-Guide#full-speed-in-the-shipped-build)).

### Observability (rule 8)

`crossdb_prims::simd::dispatch_report()` lists the CPU features found and missing, the tiers available and the path each primitive uses. The runtime emits it at start as the typed `prims.dispatch` event, after `runtime.probe` (`crates/crossdb-rt/src/real.rs`), for example:

```
event=prims.dispatch arch=x86_64 features=sse4.2,popcnt,avx2,bmi1,bmi2 missing=avx512f,avx512bw,avx512vl tiers=scalar,sse4.2,avx2 kernels=crc32c:sse4.2+vpclmulqdq,xxh3_long:avx2,compare:avx2,...
```

### Benchmarks (rule 17)

`crossdb-bench prims` measures every hot path against its hardware limit (L1 to DRAM read bandwidth, the `crc32` instruction's throughput, a cross-core ping-pong). `benchmarks/crossdb-rivals` (outside the workspace, test-only, never shipped) runs the same cases against the approved rivals in one process, after checking that every rival returns the same output. The results and gaps are in the JAM-731 proof of done.

## Testing: fuzzing, property tests and logic oracles (DB 6)

DB 6 (JAM-733) built rule 13's fuzz gate and the machinery behind it, std-only. All of it is test code and never ships.

| Piece | Where | What it does |
| -- | -- | -- |
| Coverage-guided fuzzer | `crossdb/testing/crossdb-fuzz` (library: the engine; binary: the targets) | A mutation fuzzer. Coverage comes from rustc's built-in SanitizerCoverage pass (inline 8-bit counters and a PC table), turned on by a rustc wrapper (`src/wrapper.rs`) for the targets and the crates whose names start with an instrumented prefix, never for the engine library. Mutation: byte mutators, a dictionary, splicing, and each target's format layout (`mutate::Layout`). Scheduling: the Entropic power schedule (`src/schedule.rs`). Linux only: on Windows MSVC the counters do not link (`__start___sancov_cntrs`), so Windows replays the corpus and regressions as tests. |
| Supervisor | `src/supervise.rs` | One child process per job runs the target in a loop and catches panics. The parent reads a slot file both map (`crossdb_sys::SharedFileMapping`) and records aborts, stack overflows, timeouts (5 s per input) and `oom` (a counting allocator caps the live heap at 2 GiB). The first crash stops the run; it is shrunk, saved under `regressions/<target>/` and named by content hash. |
| Shrinker | `src/shrink.rs`, `supervise::shrink_repairing` | Deletes chunks of halving size, then lowers bytes. With a layout, every candidate's checksums are recomputed first, and a length marked `FieldKind::LenOf` is lowered in the same step as bytes are deleted from the field it measures. |
| Property tests | `src/prop.rs`, `src/choice.rs` | Hypothesis-style: generators read one stream of choices, and shrinking works on that stream. `CROSSDB_PROP_CASES`, `CROSSDB_PROP_SEED` and `CROSSDB_PROP_REPLAY` (a hex buffer from a failure report) control a run. DB 4's randomized and differential tests run on it. |
| Targets | `src/targets/` | `hashes`, `varint`, `bitpack`, `runtime-trace`, `probe-journal`, `md5`, `bench-result` and `bench-accepts` (DB 9's result files: no panic, and an accepted file writes back to text that parses to the same value), and `planted`, a checksummed TLV sample parser with a planted crash. Every format in `crossdb/formats.txt` names one; `crossdb-policy` fails CI when a named target is missing (the folder is `[workspace.metadata.policy] fuzz-targets`, default `testing/crossdb-fuzz/src/targets`). A format may instead name `pending:JAM-N`, the machinery ticket that will add its target (decision AL): the per-PR gate accepts and lists it, and `crossdb-policy formats --release`, run nightly in `crossdb-fuzz-nightly.yml` and before the MVP is declared done, fails while any format is pending. |
| Corpus and regressions | `crossdb-fuzz/corpus/<target>/`, `crossdb-fuzz/regressions/<target>/` | Committed. `cargo test` replays both on every OS. The first real find: `probe-journal` crashed recovery with a multi-exabyte allocation after 394 executions (fixed in `crossdb-probe`, kept as a regression). |
| Logic oracles | `crossdb/testing/crossdb-logic` | SQLancer's three methods, reimplemented: TLP, NoREC and PQS (`src/oracle.rs`), over generated SQL (`src/generate.rs`). They run against a tiny engine (`src/tiny.rs`) with three switchable planted bugs, one per oracle, and against SQLite and PostgreSQL. Their nightly runs against CrossDB start once its query engine exists (DB 35 to DB 42). |
| Reference oracles | `src/sqlite.rs`, `src/postgres.rs` | SQLite as one long-running `sqlite3` process, built from the pinned amalgamation (`crossdb-oracles sqlite`). PostgreSQL through our own wire protocol v3 client (simple query, `trust` login only). |
| sqllogictest | `src/slt.rs`, `data/sqllogictest/` | SQLite's `select1`–`select5` and 12 `evidence/` scripts, pinned to one check-in and kept in Git LFS with `SHA1SUMS`. Every script runs on SQLite and on PostgreSQL. Results hashed with MD5 are checked with `crossdb-md5` (RFC 1321). Records that fail for a known reason (SQLite dialect on PostgreSQL) are on a reviewed list in `tests/slt.rs`, keyed by engine, script and line; a stale entry fails the test. |
| Benchmarks | `crossdb-bench/src/suites/fuzz.rs` | The `fuzz` suite on DB 9's harness (rule 17): executions per second of the in-process loop on each real target, bounded by the same loop on an empty target; the coverage-map scan (AVX2 and 64-bit word paths) bounded by a plain read of the same bytes; shrink steps per second bounded by the same shrink replaying recorded answers. crossdb-bench compiles `src/targets/` into itself (`#[path]`), so it measures the targets the nightly fuzzes; `LOOP_EXCLUDED` leaves out `planted` and differential targets that call a reference implementation. It is an ordinary build, so only the software counters exist. Optimizing these paths is deferred to the project's final phase (CLAUDE.md rule 20). |
| Demo | `crossdb/demos/crossdb-fuzz-demo` | The planted crash found and shrunk (blind input finds nothing in the same time), a property shrinking to its smallest case, TLP catching a planted logic bug. |

Rule 8 events: `fuzz.progress`, `fuzz.new_input`, `fuzz.crash`, `logic.mismatch` and `prop.failed`, typed variants of `crossdb_sys::events::Event`.

### Reproducing a crash

From `crossdb/`, on Linux:

```
cargo run -p crossdb-fuzz -- list                                    # the targets
cargo run -p crossdb-fuzz -- run <target> [--seconds N] [--jobs N] [--seed N]
cargo run -p crossdb-fuzz -- replay <target> [path ...]              # corpus and regressions, or the files given
cargo run -p crossdb-fuzz -- shrink <target> <file>
cargo run -p crossdb-fuzz -- minimize <target>                       # keeps the smallest inputs that still reach every feature the corpus reaches
```

A crash prints `crossdb-fuzz: crash kind=.. at=.. input=N bytes shrunk=M bytes saved=PATH`. Commit the saved file with the fix: `cargo test` then replays it on every OS. A failing property prints its `CROSSDB_PROP_REPLAY=<hex>` line; set it and rerun the test to replay that case alone.

`crossdb_fuzz::cli::main_for(&Tool { package, bin, dir, instrument }, targets)` runs the same command line for another workspace's fuzz binary, with its own folders and instrumented prefixes (used by ARCH's fuzzer).

## Formats (DB 10)

Rule 14 says formats are forever. DB 10 (JAM-737) made that checkable. The policy itself (versions, prefixes, byte conventions, checksums, write epochs, golden files, decoders) is on [CrossDB Storage Format, "Format policy"](CrossDB-Storage-Format#format-policy). The code that carries it:

| Piece | Where | What it does |
| -- | -- | -- |
| Format registry | `crossdb/formats.txt` | One line per format version: crate, wiki page, golden directory, source files and fuzz target. 28 format versions are registered. |
| Framing module | `crossdb-prims::format` (`crates/crossdb-prims/src/format.rs`) | The 32-byte file prefix and 16-byte page prefix, checksum slots (`crc32c/1` or `xxh3-64/1`), `VersionTable` dispatch, the write-epoch table (`EPOCHS`), `access` (read-write or read-only until finalized), and per-thread counters of reads, writes and upgrades per format version (`count`, `stats`). Every rejection names the byte offset and the field. |
| Golden harness | `crossdb/testing/crossdb-golden` | Walks the registry, checks every golden directory's `DIGESTS` and decodes every golden file with its format's decoder. It fails if a registered version has no check, or a check has no registry line. |
| Format gate | `crossdb-policy formats` (`tools/crossdb-policy/src/formats.rs`) | The static checks (registry fields, wiki page and anchor, golden directory, `DIGESTS`, orphan golden files). With `--base <commit>` it also compares with that commit through `git`: committed golden files are frozen, and a change to a format's source files needs its wiki page and golden directory, or a `Format-unchanged: <id>/<version> <reason>` commit trailer. |
| Benchmark | `crossdb-bench format` | The page header check against the CRC32C of the same bytes, at 4 KiB to 64 KiB, with a 99% interval for the overhead. |
| Demo | `crossdb/demos/crossdb-format-demo` | The registry and golden corpus passing, with the counters; a broken decoder caught; an edited golden file rejected. |

`PagePrefix::read` (the check every page read will run) is a fast path: it reads the prefix as two words, checks every field with one combined branch, then compares the checksum. A page that fails goes to `PagePrefix::read_reference`, the field-by-field reader, which builds the error. The test `the_fast_page_read_agrees_with_the_reference` checks that both readers give the same result on 20,000 random and damaged pages. Its measured cost is in the JAM-737 proof of done. The remaining gap at 4–16 KiB is tech-debt ticket JAM-941.

The pull request template (`.github/pull_request_template.md`) holds the format-change checklist. The wire protocol's version rules are on [CrossDB Wire Protocol](CrossDB-Wire-Protocol); the protocol itself is planned (DB 51).

## The benchmark harness and regression gate (DB 9)

Every CrossDB benchmark suite runs on one harness, `crossdb/testing/crossdb-bench/src/harness/`, and every run is judged against the earlier runs of the same machine. The code is walked through in the [Code Guide](CrossDB-Code-Guide#db-9-the-benchmark-harness-and-regression-gate).

- **Machine class.** A run records the hardware fingerprint (CPU model, cores, threads, memory, disk, OS, architecture, OS build, rustc, microcode) and the machine's state before and after (governor, turbo, power plan, CPU busy fraction). The class is the OS, architecture, cores, threads and memory, then the first 8 hex digits of the XXH64 of the CPU model, cores, threads, memory, disk, OS and architecture, for example `windows-x86_64-16c22t-64g-4fb17ea9` (`harness/machine.rs`, `Fingerprint::class`). Runs are only ever compared within one class. A run is noisy when the CPU was more than 10% busy before or after it, or the governor, turbo or power plan changed: it is stored, but neither judged nor used as a baseline.
- **Clock.** The harness measures `Instant` and the CPU's counter (read cost, resolution, and for the counter its rate and calibration spread) and times with the faster usable one. The cost of timing nothing is subtracted from every measurement.
- **Benchmarks.** A throughput benchmark times a calibrated batch of about 1 ms per round and records nanoseconds per operation. A latency benchmark times single operations, and is refused if the operation is shorter than 10 times the clock's read cost or resolution. A macro benchmark (the `Driver` trait) runs a workload of many concurrent clients in a closed or open loop and records per-request latency. Each benchmark warms up until its round times are steady (the last 5 within 2% of their median, at least 200 ms, at most 5 s; a macro benchmark's last five 100 ms windows within 5%); one that hits the cap is marked not steady.
- **Rounds.** 528 rounds; every round runs every benchmark once, in an order shuffled with a recorded seed, so slow drift spreads over all of them. Medians and p99s come with exact 99% confidence intervals from order statistics.
- **Result files.** Each run is one text file in the rule 14 format [CrossDB Bench Result Format](CrossDB-Bench-Result-Format) (`bench-result/1`), stored per class on the orphan branch `bench-results`. Decisions on flagged runs go in each class's `accepts.txt` (`bench-accepts/1`). The Rust crate `crossdb-bench-format` and the C# library `tools/Crossdock.BenchFormat` both read them, with the same rejections.
- **Verdicts.** A benchmark's baseline is the last 7 accepted runs of its class (at least 3, else `no-baseline`). It is a `regression` when its median is more than 5% above the pooled baseline median **and** a one-sided permutation test (9,999 permutations) gives p ≤ 0.01; `watch` when only the first holds; `faster` the other way; `pass` otherwise.
- **Paired fio gate.** `crossdb-bench run --fio <path>` adds 9 pairs of fio and CrossDB 4 KiB random-read runs, each pair's order drawn from the seed. It fails only when CrossDB's median IOPS is below 80% of fio's **and** an exact one-sided Wilcoxon–Mann–Whitney rank-sum test ([Mann and Whitney 1947](https://doi.org/10.1214/aoms/1177730491)) gives p ≤ 0.01. The result is a `gate` record in the run file.
- **Planted slowdowns.** `--plant <benchmark>=10%` makes the runner spin inside the timed region for 10% of the operation's warm-up median, so the regression gate can be shown to catch a real slowdown. A planted run never becomes a baseline.
- **The nightly** (`crossdb-bench.yml`, 04:17 UTC, below) runs every suite on each runner, stores the run files, and fails on a regression or a failed gate. Its last job turns Linear decisions into accept records and opens or updates one ticket per flagged benchmark ("DB perf: regression in <benchmark> on <class>"), with a run-history chart drawn by `tools/Crossdock.TermRecord`. A ticket closed as Done with the label "Accepted regression" accepts the slower numbers; Canceled means not a regression; plain Done means it was fixed in code.
- **Failed nights.** Both nightly workflows run only on their schedule and by hand, so they don't hold runners during the day. When a scheduled run fails for any other reason than a regression or a failed gate, its last job files it in Linear (`Crossdock.PostMerge nightly-failure`): one open ticket per workflow, "DB nightly failed: <workflow>", under JAM-725, with one comment per failed run listing its failed jobs and steps.

## Unicode (DB 24a)

`crossdb/crates/crossdb-unicode` handles text the way the Unicode standards define it. DB 24a (JAM-947) built the parts that need no spike. DB 24 (JAM-751) added normalization, the Unicode Collation Algorithm with the CLDR root and tailorings, the `uca-sortkey/1` sort keys, collated `TEXT` keys in `crossdb-types`, and the telemetry. As an MVP ticket (rule 22) it builds each standard's proven design; spikes JAM-943 and JAM-944 run after the MVP, and if one wins, switching is a ticket the user approves. The code is walked through in the [Code Guide](CrossDB-Code-Guide#db-24a-unicode-data-case-segmentation-and-collation-names).

| Piece | Where | What it does | Tested against |
| -- | -- | -- | -- |
| Pinned data | `crossdb/data/unicode/18.0.0/`, `crossdb/data/cldr/49/` | The UCD, UCA and CLDR files the code is generated from and tested against, each with its SHA-256 in `crossdb/data/README.md` | the checksums |
| Table generator | `crossdb/tools/crossdb-ucdgen` | Parses the pinned files and writes `crates/crossdb-unicode/src/generated/`: property range tables, case tables, the shipped CLDR tailorings, and the CLDR locale data that collation names are resolved with (valid regions, region aliases, likely regions, parent locales, `-u-` types and value aliases). `generate` writes the files; `check` regenerates them in memory and fails if a committed file differs. It stops on anything it does not understand: a UCD that is not final, an unknown casing context, a tailoring rule it cannot parse | parser unit tests; every shipped tailoring parsed |
| Property lookups | `src/table.rs` | Binary search over sorted ranges. Not a performance claim. Spike JAM-942 chose the combined record; adopting it is optimization work, which rule 20 defers to the end of the project | unit tests |
| Case | `src/case.rs` | `to_lowercase`, `to_uppercase`, `to_titlecase` with the full and conditional mappings of SpecialCasing.txt (Final_Sigma, After_Soft_Dotted, More_Above, Before_Dot, After_I; Turkish, Azerbaijani, Lithuanian); `fold` (full, simple, Turkic) | every line of CaseFolding.txt and every simple mapping in UnicodeData.txt |
| Segmentation | `src/segment.rs` | UAX 29 grapheme cluster, word and sentence boundaries, as byte offsets | every line of the Unicode 18.0.0 GraphemeBreakTest (853), WordBreakTest (1,944) and SentenceBreakTest (512); linear time on 200,000-character adversarial inputs (`tests/segmentation_scaling.rs`) |
| Collation names | `src/collation/` | BCP 47 names (`de-AT-u-co-phonebk-ks-level1`) and SQL Server names (`Finnish_Swedish_100_CS_AS_KS`) resolved to a base order and settings; content-hash versions; `affected()`, the indexes to rebuild. The accepted names are on [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference#collations) | unit tests per rule and rejection |
| Identifier classes (DB 24b, JAM-1020) | `src/ident.rs` | `is_id_start`, `is_id_continue`, `is_xid_start`, `is_xid_continue` and `is_pc`: the [UAX #31](https://www.unicode.org/reports/tr31/) classes ID_Start, ID_Continue, XID_Start and XID_Continue (from DerivedCoreProperties.txt) and General_Category Pc (from UnicodeData.txt). The ID classes serve CrossQL's identifier rule `[\p{ID_Start}\p{Pc}] [\p{ID_Continue}]*` ([CrossQL Reference](CrossDB-CrossQL-Reference)); the XID classes are UAX #31's default (UAX31-R1-1): the ID classes modified so identifiers stay closed under NFKC (UAX #31 section 5.1). Generated by `crossdb-ucdgen` into `generated/props.rs` (`ID_START`, `ID_CONTINUE`, `XID_START`, `XID_CONTINUE`, `CONNECTOR_PUNCTUATION`) and looked up through `src/table.rs` like the other properties. The CrossQL lexer that calls them is planned (DB 35) | every code point from U+0000 to U+10FFFF against DerivedCoreProperties.txt and UnicodeData.txt (`tests/ident_data.rs`) |
| Normalization (DB 24) | `src/normalize.rs` | `normalize` (NFD, NFC, NFKD, NFKC) and `is_normalized`, by UAX #15's algorithm: full decomposition, the canonical ordering algorithm, then canonical composition. Hangul syllables are decomposed and composed arithmetically (the Unicode Standard, section 3.12) | every line of NormalizationTest.txt, and every code point not in its part 1 unchanged by all four forms (`tests/normalization_conformance.rs`) |
| Collation elements and sort keys (DB 24) | `src/collation/key.rs`; tables built by `tools/crossdb-ucdgen/src/uca.rs` into `generated/uca.rs` | `Collation::sort_key` and `Collation::compare`: UTS #10's steps S1 to S3 (NFD, longest match with discontiguous contractions, implicit weights, variable weighting, then the key level by level) over the DUCET or CLDR root and 13 CLDR tailorings compiled at build time. Strength, `ka-shifted`, `kc`, `kf`, `kn` and the SQL Server flags apply. The byte layout is `uca-sortkey/1` ([CrossDB Sort Key Format](CrossDB-Sort-Key-Format)) | the four UCA and CLDR CollationTest files with both variable weightings; every relation of each tailoring's CLDR rules; 215 relations from ICU 79.1's `collationtest.txt`; the golden files |
| Collated keys (DB 24) | `crossdb/crates/crossdb-types/src/key.rs` | A `KeyColumn` with a collation writes its `TEXT` value's sort key into `row-key/1`, escaped as `TEXT` is, so key bytes sort as the collation; `sql_eq_collated` and `sql_cmp_collated` compare values under it | `collated_text_keys` |
| Versions (DB 24) | `src/collation/version.rs` | Version format 2: XXH3-128 over the Unicode and CLDR versions, the sort-key format, the base, the tailoring's rules, the settings, and digests of the generated root and tailoring tables. `affected()` lists the indexes to rebuild | unit tests |
| Telemetry (DB 24) | `src/collation/telemetry.rs`; events in `crossdb-sys` | `unicode.tables` (INFO), `collation.versions` (INFO) and `collation.index_stale` (WARN), sent through an `EventSink` to DB 11's exporters. The catalog (DB 25) emits them when it opens | unit tests; the demo's scene 10 |
| Demo | `crossdb/demos/crossdb-unicode-demo` | Case rules, segmentation with the break-test counts, collation names, version flagging, identifiers (DB 24b); equality and normalization, language order, sort keys with the conformance files, collated row keys and telemetry (DB 24); `--scene N` and `--repl`. CI runs it | its own tests |
| Table design prototypes (spike JAM-942) | `crossdb/testing/crossdb-unicode-tables` | The candidate layouts for code-point property lookups (CodePointTrie fast and small, a tuned multi-stage table, a block cache, a UTF-8-driven table, one 12-byte record per code point, SIMD gather batches), behind one interface, and the seeded CLDR-exemplar corpus they are timed on. Test-only. The [spike report](https://github.com/JesterXane/crossdock/blob/main/docs/spikes/unicode-tables.md) chose the combined record (adopted by the user on 2026-12-09); DB 24 builds the shipped tables on it | every design against the property tables for all 1,114,112 code points (`tests/differential.rs`) |

Rule 19 applies to all of it (Unicode). Met: the official conformance files, in every CI run; for DB 24a, an independent review, recorded in the JAM-947 proof with its findings and fixes. Not met yet: nightly fuzzing (JAM-948, which also covers `uca-sortkey/1`'s fuzz target), and for DB 24's code the ICU4C differential tests and the independent review. Rule 22 makes these machinery that gates the MVP's release, not DB 24's PR (approved by the user on 2026-12-10).

## Types and record encoding (DB 23)

`crossdb/crates/crossdb-types` defines every CrossDB type, its values and their bytes. The formats are on [CrossDB Storage Format](CrossDB-Storage-Format#values-and-types-db-23); the type names on [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference#types-and-conversions). DB 23 is JAM-750.

| Piece | Where | What it does | Tested against |
| -- | -- | -- | -- |
| Types | `src/ty.rs` | The 40 type codes, type descriptors, canonical names and every alias (`BIGINT`, `NUMERIC(12,2)`, `FLOAT(113)`, `LIST<INT>`) | descriptor and name round trips for every type |
| Values | `src/value.rs` | One `Value` per type; `check` against a type (a `DECIMAL`'s scale and precision, element and field types); canonical text both ways | text round trips and rejections |
| Exact numbers | `src/num/` | `INT256`/`UINT256`; `DECIMAL(38)` (an `i128` coefficient and a scale) whose arithmetic is exact or fails, with five rounding modes; one software IEEE 754 core for binary16, 32, 64, 128 and 256, with all five rounding directions, shortest text, exact hexadecimal and NaN text | the core run at binary32 and binary64 against the hardware on seeded random operands (add, sub, mul, div, sqrt, fma, conversions, parse); all 65,536 binary16 patterns |
| Times | `src/time/` | `DATE` to `INTERVAL` in 100 ns ticks, years 0001–9999, canonical text; zone lookups and local-time conversion with Temporal's gap and overlap policies | every date 0001–9999 against a day count; known transitions from the pinned data's own Rule and Zone lines |
| Time zone tables | `crossdb/tools/crossdb-tzgen` | Compiles the pinned IANA tzdata 2026f into `src/time/generated_tz.rs` (345 zones, 253 links; explicit transitions, then each zone's yearly rules through 9999). `generate` writes it; `check` (in CI) fails if the committed file differs | parser tests; the yearly rules reproduce 40 more years of explicit transitions on every run |
| UUID | `src/uuid.rs` | UUIDv7 with RFC 9562's method 1 (a 12-bit counter), through a time and randomness source: the wall clock and the OS, or a seeded source for tests and simulation | strictly increasing through a stalled and backward clock and counter overflow |
| Documents, hierarchies | `src/document.rs`, `src/hierarchy.rs`, `src/ordint.rs` | RFC 8259 JSON parsed into a canonical tagged tree; ORDPATH labels stored as `ord-int` components | canonical bytes, rejections, order |
| `row-record/1` | `src/record.rs` | FixedVar rows: null bitmap, aligned fixed slots, an offset array, variable data; element blocks for arrays, `RECORD` and `PATH`; nested rows | layout byte for byte; every malformed record named by offset and field; golden files |
| `row-key/1` | `src/key.rs` | Order-preserving keys: marker bytes, `DESC` inversion, escaped text, decimal digit pairs, composites; `sql_eq` and `sql_cmp` | order for every type; golden files |
| Golden files | `golden/row-record/v1`, `golden/row-key/v1`, `src/vectors.rs` | Text vector files: each value and its exact bytes. Read by `crossdb-golden`, by `tests/golden.rs` and by the .NET tests (`tests/Crossdock.Tests/Types`) | both ways in Rust; the .NET value types against the same text and bytes |
| Demo | `crossdb/demos/crossdb-types-demo` | Six steps, plus `encode <type> <value>` and `zone <zone> <local time>` | its own tests |

The .NET side has value types where .NET has no equivalent, in `src/Crossdock.Infrastructure/Types`: `ExactDecimal`, `Int256`, `UInt256`, `Float128`, `Float256`, `TimeWithTimeZone`, `IntervalYearToMonth` and `Hierarchy`.

Rule 19 applies (numbers, dates and times, parsers). Met: official data (the pinned tzdata), hardware differential tests for the float core, golden files. Not met yet, so DB 23 is gated before the MVP release (rule 22): nightly fuzzing of the parsers and decoders (JAM-1013), Berkeley TestFloat vectors, and an independent review.

## CrossQL 1: the specification (DB 167)

CrossQL is CrossDB's query language. DB 167 (JAM-894) wrote its specification, [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference), and the tools that keep the specification honest. DB 35 built the parser (next section). The binder and executor don't exist yet: DB 36, DB 37 and DB 167a build them against this specification and must pass its corpus.

| Piece | Where | What it does | Tested against |
| -- | -- | -- | -- |
| Grammar | `crossdb/crates/crossdb-crossql/grammar/crossql-1.ebnf` | The single source of CrossQL 1's syntax, in W3C EBNF with a few documented extensions | `check-grammar` |
| Error catalogue | `crossdb/crates/crossdb-crossql/grammar/errors-1.txt` | Every CrossQL error code with its SQLSTATE, stage and model | its reader's tests; `check-corpus` |
| Grammar checker | `crossdb/testing/crossdb-crossql-corpus` (`check-grammar`) | Checks the grammar is LL(1) apart from its listed exceptions (strong LL(K) for those), that every rule is defined and reachable, and that no reserved word could be a name; then runs every corpus query through a grammar-driven lexer and recognizer | unit tests on small grammars |
| Corpus checker | same crate (`check-corpus`) | Reads and writes the [corpus format](CrossDB-CrossQL-Corpus-Format), and checks file names, ids, references, the spec anchors on the reference page and the error codes | unit tests; round trip on every file |
| Page renderer | same crate (`render-grammar`) | Writes the grammar, its exceptions, the reserved words and the error catalogue into the reference page; `--check` fails when the page differs | unit tests |
| Demo | `crossdb/demos/crossdb-crossql-demo` | The three gates passing, then three breakages made in memory and caught: an LL(1) conflict, a reject case with a wrong error code, the page out of sync | its own tests (release, `--ignored`) |

The crate is in the `test` layer and never ships. The recognizer is a reference for the grammar, not a parser: it builds no tree, and only says whether the tokens fit and where they stop fitting.

## CrossQL parser (DB 35)

DB 35 (JAM-762) built the engine's reader for CrossQL 1 in `crossdb-crossql`, a `query`-layer crate. How it reads text is in the reference page's [Parser](CrossDB-CrossQL-Reference#parser) section, and its code in the [Code Guide](CrossDB-Code-Guide#db-35-the-crossql-parser).

| Piece | Where | What it does | Tested against |
| -- | -- | -- | -- |
| Lexer | `crossdb/crates/crossdb-crossql/src/lex.rs` | One pass over a script: dialect headers, the GQL lexical rules, UAX 31 identifiers (`crossdb_unicode::ident`), and whether each token touches the one before it | unit tests; `check-parser` |
| Parser | `src/parse/` | Recursive descent over all of CrossQL 1, in both dialects; a typed tree with a span on every node, one arena per statement; errors with SQLSTATE, code, span, expected set, suggestions and recovery; at most 256 nesting levels (`CQ-SYN-0007`) | `tests/parse.rs`, the 50 mistakes, `tests/depth.rs`; `check-parser` |
| Metrics | `src/metrics.rs`, `src/hll.rs` | `parse_observed`: the parse time by `construct` (JAM-1057 decision 25cp), statements per script, errors by code, statements and estimated distinct fingerprints (one sketch, JAM-1057 decision 25ay), in a DB 11 metrics registry (the list is on the reference page's [Parser](CrossDB-CrossQL-Reference#parser) section) | `tests/metrics.rs`; the demo's scene 5 |
| Printer and fingerprints | `src/print.rs`, `src/fingerprint.rs` | Canonical text; masked text and its XXH3-64 for the Query Store (DB 44, planned) | `tests/print.rs`; the round trip in `check-parser` |
| `check-parser` | `crossdb/testing/crossdb-crossql-corpus` | Every corpus setup and case through the parser: valid queries parse and print back to the same tree; lex and parse error cases get their code and span | CI, `crossdb.yml` |
| Demo | `crossdb/demos/crossdb-parse-demo` | Five scenes (a multi-model query's tree, fingerprints, a script of mistakes, the corpus, the parse metrics) and a REPL with `\metrics` | its own tests, including the REPL through stdin |

Code that calls the parser runs it on a thread with at least 4 MiB of stack, which the 256-level limit needs.

## CrossQL binder (DB 36)

DB 36 (JAM-763) built semantic analysis for CrossQL 1: `crossdb-bind`, a `query`-layer crate, turns one parsed statement and a catalog into a bound tree. Every name is resolved to a catalog object, a column or a graph element; every expression has a type, nullability and collation; every function call has its overload; and the statement lists the privileges it needs. The rules it applies are on the reference page: [Types and conversions](CrossDB-CrossQL-Reference#types-and-conversions), [Name resolution](CrossDB-CrossQL-Reference#name-resolution), [Functions](CrossDB-CrossQL-Reference#functions) and [Binder rules](CrossDB-CrossQL-Reference#binder-rules).

| Piece | Where | What it does | Tested against |
| -- | -- | -- | -- |
| Catalog interface | `crossdb/crates/crossdb-catalog` | The read-only `Catalog` trait (tables, columns, keys, indexes, property graphs, rule 5 declarations), names and identifiers with case folding, and `MemoryCatalog`; DB 25 adds the durable catalog, ORM 4 implements the trait from its compiled schema | unit tests |
| Binder | `crossdb/crates/crossdb-bind/src/binder/` | Scopes and name resolution (`mod.rs`), expressions, casts, collations and calls (`expr.rs`), queries, joins and grouping (`query.rs`), pipe steps (`pipe.rs`), graph patterns and GQL (`graph.rs`), data change and DDL (`stmt.rs`) | `check-binder`; the demo's scenes |
| Bound tree | `src/bound.rs` | Relations and expressions in one arena per statement, each with its span; result columns, parameters with their types, privileges, and the schema change a DDL statement makes | `check-binder` |
| Type, collation and function rules | `src/types.rs`, `src/collation.rs`, `src/functions.rs` | Common types and implicit conversions, literal types, SQL Server's decimal precision and scale, `SUM` and `AVG` results; ISO SQL collation derivation; overload resolution over the table generated from `grammar/functions-1.txt` (`src/functions_table.rs`) | unit tests; `gen-functions --check` |
| Authorizer and metrics | `src/auth.rs`, `src/metrics.rs` | The `Authorizer` hook (`CQ-AUTH-0001`, allow-all until DB 103); `bind_observed`: `crossql.bind.duration` by `construct` (JAM-1057 decision 25cp) and `crossql.bind.errors` by code, SQLSTATE and model, in a DB 11 metrics registry | unit tests; the demo's scene 5 |
| Scripts | `src/script.rs`, `src/apply.rs` | Binds a script's statements in order, applying each schema change to a `MemoryCatalog` | the corpus setups |
| `check-binder` | `crossdb/testing/crossdb-crossql-corpus/src/binder.rs` | Every corpus case through the binder: bind errors get their code and exact span; other cases bind, with their expected result columns. Two frozen cases whose expectation is wrong are listed as overrides, and their corrected cases are in `expr-02.cqc` and `ddl-03.cqc` | CI, `crossdb.yml` |
| Demo | `crossdb/demos/crossdb-bind-demo` | Five scenes (a multi-model query bound, expression types, a script of mistakes, the corpus, the authorizer and the bind metrics) and a REPL with `\metrics` | its own tests, including the REPL through stdin |

## The logical IR (DB 37)

DB 37 (JAM-764) builds the IR that every CrossQL statement lowers to, in `crossdb-ir`, a `query`-layer crate that depends only on `crossdb-types`. Its text form is [crossdb-ir-text/1](CrossDB-IR-Text-Format). `crossdb-lower`, also a `query`-layer crate, lowers each DB 36 bound statement to one IR, by the rules in [Lowering](CrossDB-IR-Text-Format#lowering).

| Piece | Where | What it does | Tested by |
| -- | -- | -- | -- |
| Arena | `crossdb/crates/crossdb-ir/src/ir.rs` | One statement's nodes, expressions, columns and parameters, addressed by `u32` ids (`%n`, `#n`, `$p`). `add_expr` checks argument types and a nesting limit of 256 (`IrError::TooDeep`); `add_node` checks arity, fields and that each column is defined once, then derives the node's properties | `tests/ir.rs` |
| Operators | `src/op.rs` | The 52 operators in five groups (relational; graph; documents, hierarchies, search and time series; data change; schema, transactions and sessions), listed in the [operator catalogue](CrossDB-IR-Text-Format#operator-catalogue) | the golden files |
| Expressions | `src/expr.rs` | Columns, parameters, typed literals, calls of the 72 built-in functions or of a named function (`fn.<name>`), casts, collations, `navigate` and `has` with structured paths, and `@`. Each function's `signature` lists its value and modifier slots (words, names, types, option groups), and `Func::check_args` checks a call against it (decision 27) | the golden files; `tests/text.rs` |
| Graph patterns and changes | `src/graph.rs` | `Match`'s structured path patterns in GQL's notation (decision 30) and `GraphChange`'s items (decision 28). A pattern element or an inserted element that names a column of the node's input refers to it; any other defines a column (`Ir::defined_cols`) | the golden files; `tests/text.rs` |
| Properties | `src/props.rs`, `Ir::derive` in `src/ir.rs` | Derived when a node is added (decision 7), never stored as facts: see below | the golden files' property lines; `tests/ir.rs` |
| Text format | `src/text/` | The canonical writer (post-order numbering from the return line), the reader with located errors, and `read_canonical` | `tests/text.rs`; `crossdb-golden` |
| Lowering: queries | `crossdb/crates/crossdb-lower/src/rel.rs`, `src/expr.rs`, `src/steps.rs` | Each bound relation lowers once (`Lowerer::rel`), so a `WITH` query is shared; expressions, literals and subqueries (`Apply`); the relational operators, recursive `WITH` with `SEARCH` and `CYCLE`, and the pipe steps (decisions 21 and 39–54) | `crossdb-lower/tests/lower.rs`; `check-lower` |
| Lowering: graphs and data change | `src/graph.rs`, `src/change.rs` | `Match` with its structured pattern, `GraphChange`; `Insert`, `Update`, `Delete`, `Merge` and `Truncate` over the target's `Scan` | the same |
| Lowering: schema, transactions and sessions | `src/schema.rs` | The DDL operators with the clause text the binder recorded (decision 55), `AlterPropertyGraph` (56), `Transaction`, and one `Session` per item, with `SET TABLE`'s query as its input (57) | the same |
| Lowering metrics (rule 8) | `src/metrics.rs` | `lower_observed`: `crossql.lower.duration`, `crossql.lower.nodes` and `crossql.lower.columns` histograms by `kind` and `model` (the model families the IR uses, decision 58), the duration also by `construct` (JAM-1057 decision 25cp), and `crossql.lower.errors` by `code`, `sqlstate` and `kind`, in a DB 11 metrics registry | `tests/metrics.rs` |
| Demo | `crossdb/demos/crossdb-ir-demo` | Five scenes (a multi-model query lowered to one IR, pipe queries that print as their nested SQL, the golden IR for every operator read back, the corpus through lowering, the lowering metrics) and a REPL that binds and lowers what you type, with `\metrics` | its own tests, including the REPL through stdin |
| `check-lower` | `crossdb/testing/crossdb-crossql-corpus/src/lower.rs` | Every corpus case that binds is lowered, and its IR text must read back canonically; a case that expects a lowering error gets its code. CI runs it | CI |

### Property derivation

Each node has these properties. The rules are in `Ir::derive` and `Ir::nonnull` (`crossdb/crates/crossdb-ir/src/ir.rs`).

- **Keys** are minimal: after each rule, `props::normalize` drops keys that are supersets of others and reduces each key through the functional-dependency closure. The empty key `()` means at most one row, and caps the cardinality at 1. `Scan` takes the catalog's keys and its row id; `Values` with at most one row has `()`; `Aggregate` is keyed by its group columns (plus the grouping column with grouping sets); `Distinct` by its `on` columns or all outputs; a join by each pair of keys, and by one side's keys alone when the predicate's equalities cover a key of the other side (inner, and the preserved side of an outer join); a tree traversal by each input key plus the output position; `Unnest` with ordinality by each input key plus the ordinality column.
- **Functional dependencies** not implied by a key: from the catalog (`Scan`); from equalities in a filter or join predicate (`#a = #b` both ways; a column equal to a constant or parameter depends on nothing); from each computed column to the columns it reads (`Project`); from group columns to aggregates; from a source column to `DocNavigate`'s and `TimeBucket`'s output; from a tree traversal's two positions to its depth. `GapFill` keeps none.
- **Order**: set by `Sort`, kept by operators that pass rows through in order, and cut to the prefix that is still in the outputs.
- **Cardinality** is a proven range `min..max` (decision 8): `Values` gives its row count; a filter lowers the minimum to 0; a literal `Limit` caps the maximum, or with `ties` only lowers the minimum; `Aggregate` without groups gives exactly 1; joins multiply; an `Insert` outputs as many rows as its input; data change without `RETURNING`, and the schema, transaction and session operators, have `0..0`.
- **Nonnull** (decision 25): a column's declared nullability holds where a node defines it. Above that, a column passed through keeps its input's fact, except on the padded side of an outer join or a left `Apply`, for a group column a grouping set leaves out, and through `GapFill` (only the bucket and partition columns stay). A filter, or the predicate of an inner or semi join, adds the columns whose direct comparison or `is_not_null` test rejects nulls.
- **Provenance** (decision 16): the base tables each output column may come from, kept while the column passes through; **row ids**: the tables whose row-id column is still an output.
- **Outer columns**: the columns a subtree uses that no node in it produces. An `Apply` must list exactly its inner side's references to its outer side as `params`, and a returned node may have none.

## Filtered indexes (DB 18)

A filtered index's predicate is a DB 37 IR expression, evaluated by DB 41's expression evaluator in `crossdb-exec` ([Execution](#execution-db-41)). DB 18 first built its own evaluator in a `crossdb-eval` crate; once DB 41 merged, that crate was removed and the filter moved into `crossdb-exec` (DB 18 decisions 121 and 196).

`IrFilter::new(ir, predicate, columns, text)` (`crossdb/crates/crossdb-exec/src/filter.rs`) compiles the predicate once, with each IR column mapped to its position in the table's rows, and wraps it as the `RowFilter` that `crossdb-table` calls on every insert, update and delete (decision 103). It refuses, when it is made:

- a predicate that is not `BOOLEAN`;
- parameters, and columns the table doesn't bind;
- anything non-deterministic (`CURRENT_*`, `LOCAL*`);
- rule 19 code, which does not ship until DB 18a (decision 107): a comparison or `COLLATE` in a non-binary collation, `LIKE`, `SIMILAR` and `LIKE_REGEX`, dates and times (their casts, comparisons, arithmetic, `EXTRACT`, `OVERLAPS`, `AT TIME ZONE`), `SUBSTRING`, `TRIM`, `OVERLAY`, and the Unicode text functions of `grammar/functions-1.txt`;
- whatever the evaluator can't compile, with the evaluator's own error.

The SQL/JSON functions, JSON parsing and document paths are allowed (decision 197). The elementary functions (`SIN`, `COS`, `TAN`, `ASIN`, `ACOS`, `ATAN`, `ATAN2`, `EXP`, `LN`, `LOG`, `LOG10`, `POWER`) are `crossdb-prims`' libm, built on fdlibm's algorithms, so a filter gives the same bits on every platform (decisions 104 and 195); Rust's own `f64` methods document their precision as non-deterministic ([`f64`](https://doc.rust-lang.org/std/primitive.f64.html), "Unspecified precision").

A row is in the index when the predicate is TRUE; FALSE and unknown leave it out, as `WHERE` does. An evaluation error fails the write with its SQLSTATE (decision 106): `FilterError` maps the evaluator's error to the engine code with the same SQLSTATE in [CrossDB-Error-Codes](CrossDB-Error-Codes), with the CrossQL catalogue code as its `cq` field. DB 18 added the codes the SQL/JSON and string-length errors needed (decision 198). A syntax-class SQLSTATE (a SQL/JSON path text that doesn't parse, found when the filter is compiled) is reported as `CrossQlError`. The tests in `crossdb/crates/crossdb-exec/tests/filter.rs` prove this, `a_filtered_index_is_kept_by_an_ir_predicate` on a real data directory.

## Path indexes (DB 18)

A path index keys a B+tree on the values a `NAVIGATE` path finds in a document, one entry per value (DB 18 decision 45; JAM-1057 decisions 250 and 25dh), so `ON orders (doc NAVIGATE lines[*].sku AS TEXT)` finds every order with a given SKU.

- **The hook.** `crossdb-table` declares a `KeyValues` trait (`crossdb/crates/crossdb-table/src/def.rs`) that turns a row into tuples of values for the key columns the index's path part spans, with their types and its text; `crossdb-exec` implements it as `PathValues` (one column) and `InvertedValues` (two) in `crossdb/crates/crossdb-exec/src/pathkey.rs`, the same split as `RowFilter` and `IrFilter` (decisions 199 and 208). An `IndexDef` holds at most one path part, a `PathKey` with its position among the column parts and a `PartOrder` (order, null order and an optional collation for a `TEXT` column) per key column (decision 200).
- **The column.** The path reads a `DOCUMENT` or `JSON` column; a text value is parsed as JSON first. The path is evaluated by `NAVIGATE`'s own code (`crossdb/crates/crossdb-exec/src/eval/expr.rs`, `navigate`), always in lax mode (decision 25dh). Its steps are member steps, `.*`, `[*]` and literal subscripts.
- **Values.** Each item is converted to the index's type as `NAVIGATE … AS type` converts one item. An item the type can't hold fails the write with its SQLSTATE, as a filter error does (`TableError::Path`, decision 201). A NULL document, a path that finds nothing and JSON `null` items give no entry (decision 202).
- **Entries.** A row gets one entry per distinct value it holds, however often the value repeats in the document (decision 203). A non-unique index appends the row's UID to each key; a unique one is checked across rows, so two rows can't share a value but one row may repeat it (decision 204).
- **Maintenance.** An update deletes the keys the row no longer has, rewrites those whose stored values changed and inserts the new ones, and the unique check looks at new keys only (`crossdb/crates/crossdb-table/src/table.rs`, `entries_of`, `taken` and `apply`). `add_index` and the online build use the same entries.

The tests in `crossdb/crates/crossdb-exec/tests/pathkey.rs` prove this on a real data directory: distinct values, no entry, an update and a delete, conversion errors and their SQLSTATEs, unique values across rows, a path part after a column part built by `add_index`, and an online build that follows writes made during it.

## Inverted indexes (DB 18)

An inverted index keys a B+tree on every leaf of a document as `(path, value, UID)` (DB 18 decision 58), so one index answers equality and range lookups on any path. It is a path index whose path part spans two key columns, `path TEXT` and `value ANY`, from `InvertedValues` (`crossdb/crates/crossdb-exec/src/pathkey.rs`), and it uses the path index's maintenance ([Path indexes](#path-indexes-db-18)).

- **Paths.** A SQL/JSON path with array positions collapsed (decision 205): `$`, `.name` for a member whose name is an identifier (an ASCII letter, `_` or `$`, then ASCII letters, digits, `_` or `$`), `."name"` with the name as a JSON string otherwise, and `[*]` for an array element. So both SKUs of `{"lines":[{"sku":"A"},{"sku":"B"}]}` are under `$.lines[*].sku`.
- **Leaves.** Scalars, empty arrays and empty objects (decision 206), so every non-NULL document has an entry. A NULL document has none.
- **Values.** `ANY` (decision 207): a string is `TEXT`, a number `DECIMAL(38, s)` (`FLOAT64` past 38 digits, as SQL/JSON converts it), `true` and `false` `BOOLEAN`, `null` a NULL, an empty array an empty `INT64 ARRAY` and an empty object an empty `ROW`. [`row-key/2`](CrossDB-Storage-Format#row-key2) sorts every `DECIMAL` in an `ANY` column by value (decision 209), so a number range on one path is one range of keys, and 10 and 10.00 are one value.
- **Entries.** One per distinct `(path, value)` per row (decision 203). The path alone is a key prefix, so a lookup on it finds every row that has a leaf there.

The tests in `crossdb/crates/crossdb-exec/tests/inverted.rs` prove this: the leaves of a document, and on a real data directory lookups by path and value, by path alone, number ranges across scales, an update and a delete.

## ECMA-262 regular expressions (DB 18)

JSON Schema's `pattern` keyword uses ECMA-262 regular expressions, so CrossDB has its own engine for them, `crossdb/crates/crossdb-exec/src/regex/ecma.rs` (DB 18 decisions 213 and 218 to 222). [JSON Schema validation](#json-schema-validation-db-18) uses it for `pattern` and `patternProperties`.

- **Language.** ECMA-262 2026, section 22.2 (<https://tc39.es/ecma262/2026/#sec-regexp-regular-expression-objects>), in Unicode mode (the `u` flag; decision 219): characters are code points, `\p{…}` property escapes are allowed and Annex B's extensions are not. A pattern matches if it matches any part of the text. No flags are set; the modifier groups `(?ims-ims:…)` set `i`, `m` and `s` inside a group. Case-insensitive matching uses simple case folding, as section 22.2.2.7.3 specifies for Unicode mode. Property escapes read `crossdb_unicode::ecma` (Unicode 18.0.0, generated by `crossdb-ucdgen`).
- **Two matchers** (decision 218). A pattern without back-references or lookaround lowers to the shared regex IR and runs on DB 41's linear-time automata (the lazy DFA, or the Pike VM when the DFA is busy); `\b`, `\B` and multiline `^` and `$` are automaton assertions. Any other pattern runs on a backtracking VM that follows section 22.2.2: ordered alternation, greedy and lazy quantifiers, groups reset on each iteration, the empty-iteration check, back-references (also to duplicate group names), and atomic lookahead and lookbehind (which matches right to left).
- **Limits.** A match on the backtracker may take at most 1,000,000 steps (`STEP_BUDGET`, decision 222); running out is `CQ-RUN-0021` (SQLSTATE 54001), not a hang. Patterns may nest at most 256 levels deep (`MAX_DEPTH`). A pattern ECMA-262 rejects is `CQ-RUN-0006` (SQLSTATE 2201B).

Tests: `crossdb/crates/crossdb-exec/tests/ecma_regex.rs` covers the engine's semantics, flags, syntax errors and limits. `crossdb/crates/crossdb-exec/tests/test262.rs` runs the pinned test262 RegExp tests whose meaning can be read without a JavaScript engine (decision 215): every parse-negative test in `u` mode is refused, single-line `test`/`exec` assertions hold, and every generated property escape test matches. test262's property data is Unicode 17.0.0, so a difference is allowed only at a code point whose property value changed in 18.0.0, worked out from the pinned files of both versions (decision 221).

## JSON Schema validation (DB 18)

`crossdb/crates/crossdb-exec/src/jsonschema/` validates documents against JSON Schema Draft 2020-12 (Core: <https://json-schema.org/draft/2020-12/json-schema-core>; Validation: <https://json-schema.org/draft/2020-12/json-schema-validation>; DB 18 decisions 210 to 217, 224 and 225). CrossQL reaches it through `CREATE JSON SCHEMA`, a column's `JSON SCHEMA '<$id>'` constraint, `DROP JSON SCHEMA` and `JSON_SCHEMA_VALID` ([CrossQL Reference, JSON Schemas](CrossDB-CrossQL-Reference#json-schemas); decisions 226 to 231).

- **Schemas and references** (decision 211). `Schema::compile` takes a schema and a `Registry`. The registry holds the nine 2020-12 meta-schemas, which are embedded from `crossdb/data/json-schema/2020-12/` (decision 224; their BSD 3-clause notice is in `crossdb/NOTICE`), plus any schemas added under an absolute URI. `$ref` and `$dynamicRef` resolve by RFC 3986 (`uri.rs`) to JSON Pointer fragments, `$anchor`, `$dynamicAnchor` and embedded `$id` resources. Nothing is fetched over a network.
- **Dialect.** `$schema` picks the meta-schema, the 2020-12 one by default. A custom meta-schema's `$vocabulary` turns the core, applicator, unevaluated and validation vocabularies on or off. An unknown vocabulary it requires is refused; an optional one is ignored.
- **Keywords.** All of 2020-12's applicator, unevaluated and validation keywords. `unevaluatedProperties` and `unevaluatedItems` use the annotations of the subschemas that passed. `format` (decision 212), the content keywords and the meta-data keywords are annotations only. `pattern` and `patternProperties` run on the [ECMA-262 engine](#ecma-262-regular-expressions-db-18).
- **Numbers** are the document's exact decimals (`number.rs`), so `multipleOf: 0.01` holds for 19.99, and integers past 2^53 compare exactly. `1.0` is an integer.
- **Results** (decision 216). `validate` gives `None`, or the first failure with its `keywordLocation` (through every reference followed) and `instanceLocation`, as JSON Pointers. `check` turns a failure into `CQ-DML-0009` (23514, decision 223).
- **Invalid schemas** (decision 225). Compiling checks the schema against its meta-schema. A schema that fails it, names an unknown `$schema` or reference, or makes evaluation loop on the same value is refused with `CQ-DDL-0006` (42P17).
- **Column constraint** (decision 210). `crossdb-table`'s `ColumnDef::with_check` takes any `ColumnCheck`; `Table::check_row` runs it on every non-NULL value before an insert or update changes anything, and a refusal is `TableError::Check`, naming the column. `jsonschema::SchemaCheck` is the JSON Schema one, for `DOCUMENT` and `JSON` columns: a failure keeps the code `JsonSchemaViolation` (CQ-DML-0009), not the `CheckViolation` its SQLSTATE would map to. Two column definitions are equal when their checks' canonical texts are. The check is not stored in the catalog yet: the table's creator passes it, as for a path index.
- **Catalog registry** (decisions 217, 226 and 229). `crossdb-catalog`'s `JsonSchema` (`$id` and text) and `Column::json_schema` hold what the DDL declares. The catalog sits below the query layer, so it checks a new schema through its `JsonSchemaCompiler` trait, which `jsonschema::CatalogCompiler` implements (`MemoryCatalog::with_json_schema_compiler`); a catalog without one refuses every schema. `drop_json_schema` refuses while a column declares the schema. The binder checks the column constraint's type and `$id`; `apply::code_of` gives each catalog refusal its code (decision 230).
- **Statements.** The data change rules (`dml::TableRules`) compile each column's schema from the registered ones (`TableSink::json_schemas`) and check every inserted and updated row. `JSON_SCHEMA_VALID` resolves a `$id` and `$ref`s through `Env::json_schemas`. The IR has `CreateJsonSchema` and `DropJsonSchema` ([IR Text Format](CrossDB-IR-Text-Format#schema-transactions-and-sessions)).
- **Document vectors** (decision 231). The executor's vectors hold `DOCUMENT` and `JSON` values as their Storage-Format variable-width bytes, as the C ABI carries them (`Physical::Variable`), so documents flow through queries and data changes.

Tests: `crossdb/crates/crossdb-exec/tests/json_schema_suite.rs` runs every JSON-Schema-Test-Suite case compatible with 2020-12 (the suite's `isCompatible` algorithm), each with its `externalSchemas`. It skips the cases and optional files that assert `format` or content, the cross-draft file and the pre-2019 `dependencies` file. All 470 cases and their 1,493 tests pass. The runner first checks every pinned file against `SHA256SUMS`. `tests/schema_check.rs` runs the column constraint on a real data directory: matching inserts and updates pass, NULL isn't checked, and a failing insert or update returns `JsonSchemaViolation` and leaves the row as it was. `tests/json_schema_sql.rs` runs the DDL, the column constraint and `JSON_SCHEMA_VALID` through the parser, binder, lowering, planner and executor, with every refusal's code.

## Access paths and EXPLAIN (DB 46)

DB 46 (JAM-773) builds the first planner in `crossdb-opt`, a `query`-layer crate: for each table a statement's IR reads, it picks an access path from the catalog's indexes and keys, and checks it against the session's scan policy. The rules are in the CrossQL Reference, [Plans and EXPLAIN](CrossDB-CrossQL-Reference#plans-and-explain). `EXPLAIN` returns the plan as [crossdb-plan/1](CrossDB-Plan-Format) rows. DB 41 runs these plans ([Execution](#execution-db-41)).

| Piece | Where | What it does | Tested by |
| -- | -- | -- | -- |
| Plan | `crossdb/crates/crossdb-opt/src/plan.rs` | The physical plan over the IR: a node per IR node (copied per use when the IR shares one), with `Scan`'s access (`full-scan`, `index-seek`, `index-range`), `IndexNestedLoopJoin` and `ElementScan` | `tests/plan.rs` |
| Access choice | `src/access.rs` | The candidates (indexes in creation order, then the primary key, then the unique keys); the conjuncts that use an index prefix by equality, then one range; the best candidate by matched columns, equalities and uniqueness; the scan check (`indexed`, `not-checked`, `exempt`, `refused`) and exempt paths | `tests/plan.rs` |
| Builder | `src/build.rs` | Walks the IR from the root, passing conjuncts down to the reads they restrict and stopping at barriers; picks a join's inner side; plans a `Match`'s element tables; caps the plan at 1,000,000 nodes (`CQ-PLAN-0002`); `Plan::refusal` gives `CQ-PLAN-0001`, naming the table | `tests/plan.rs`; the node cap's unit test |
| Rows | `src/rows.rs` | The plan as `crossdb-plan/1` rows in pre-order, and their COPY text form: `write_rows`, and `read_rows` with located errors | `tests/rows.rs`; `tests/golden.rs`; `crossdb-golden` |
| Statements | `src/explain.rs` | `plan_statement`: an `EXPLAIN` gives its rows whatever the policy; any other statement is refused under `SCAN POLICY FORBID` if a read is refused | `tests/plan.rs` |
| Planning metrics (rule 8) | `src/metrics.rs` | `plan_observed`: `crossql.plan.duration` by statement kind and `construct` (JAM-1057 decision 25cp), `crossql.plan.refused` by table, `crossql.plan.exempt` by table and path, and `crossql.plan.explain`, in a DB 11 metrics registry | `tests/metrics.rs` |
| Grammar and binder | `crossdb-crossql`, `crossdb-bind` | `EXPLAIN`, `SET SESSION SCAN POLICY FORBID \| ALLOW` (the session's `ScanPolicy`, `Forbid` by default) and `PATH … ALLOW SCAN 'reason'` (the catalog's `QueryPath`) | the corpus file `plan-01.cqc` |
| Declared paths of a module | `orm/testing/orm-plan-paths` | Compiles `messaging.cxs`, binds its DDL and plans every declared path's lookup under `FORBID`: each is an index access | its own tests |
| Demo | `crossdb/demos/crossdb-plan-demo` | Five scenes (`EXPLAIN` of a join and a `MATCH` as rows and a tree, `FORBID` refusing a scan until an index exists, an exempt path, a DDL script's declared paths, the planning metrics) and a REPL with `\rows` and `\metrics` | its own tests, including the REPL through stdin |

The planner is rule-based: it keeps no statistics, so `estimate_rows` is null (DB 46a, planned), and `EXPLAIN ANALYZE` is `CQ-PLAN-0003` until DB 46b. Its performance work is deferred to the final phase (rule 20).

## Execution (DB 41)

DB 41 (JAM-768) builds the executor in `crossdb-exec`, a `query`-layer crate. It runs DB 46's physical plan on all cores, a batch of values at a time, under a memory grant, and spills to disk when the grant runs out. The design follows vectorized execution (Boncz, Zukowski and Nes, "MonetDB/X100: Hyper-Pipelining Query Execution", CIDR 2005) and morsel-driven parallelism (Leis, Boncz, Kemper and Neumann, "Morsel-Driven Parallelism: A NUMA-Aware Query Evaluation Framework for the Many-Core Age", SIGMOD 2014) (DB 41 decisions 2, 6 and 17).

- **Vectors.** A batch holds up to 2,048 rows (`VECTOR_SIZE`, decision 3): one vector per column in DB 27's C ABI layout (one buffer per column, validity as a `u64`-word bitmask), plus an optional `u32` selection vector of the rows still live, so a filter copies nothing. Strings and every type without a fixed native form are 16-byte views: the length and 12 bytes inline, or a 4-byte prefix and an offset into a data buffer (decisions 4 and 26). `NODE` and `EDGE` values are indexes into a per-batch element table.
- **Pipelines.** Each plan node becomes a flow: a source of morsels, then streaming steps (filter, project) applied to each batch. A pipeline breaker (hash join, hash aggregation, sort, top-N, limit, window, `MATCH_RECOGNIZE`, the result) runs its input into a sink: one task per worker, each taking morsels of 32,768 rows (`MORSEL_ROWS`) from a shared dispenser, so a worker that finishes early takes the next one.
- **Expressions** compile once per query into typed kernels over whole vectors (decision 17), covering every IR built-in and every function and aggregate in the catalogue (decisions 24 and 25), with linear-time regex engines for `LIKE_REGEX` and `SIMILAR TO` (decisions 28 to 31). DB 41's SQL/JSON path engine was removed by JAM-1057 (decision 25by), since CrossQL reads documents with `NAVIGATE`: the IR's `json_value`, `json_query` and `json_exists` still read but refuse to run with `CQ-EXEC-0003`.
- **Memory.** A query's broker hands each operator, on each worker, a grant reserved from the shared budget: the buffer pool's (`BufferPool::reserve` and `release`, so pages and query memory share one budget) or a fixed budget in tests and the demo (decision 8). A grant reserves at most 256 KiB, and at most an eighth of the query's limit, at a time (decision 61).
- **Spilling.** The hash join and the hash aggregation split their rows into radix partitions by hash bits and spill whole partitions, which are processed later and split again if they still don't fit (decision 18). The sort spills sorted runs with memcmp-comparable keys and merges them with a loser tree, in passes (decision 19). Materialized rows, windows and `MATCH_RECOGNIZE` partitions spill through the same files. The files are [`exec-spill/1`](CrossDB-Storage-Format#executor-spill-file-exec-spill1), in DB 14's `spill/` directory, deleted when the query ends however it ends.
- **Cancellation and progress.** One token per query, checked before each morsel and inside long loops; a deadline sets the same token. A cancelled query returns `CQ-EXEC-0001` (57014), and its grants and spill files are freed (decision 9). A progress handle lists the pipelines with their morsels done, total morsels and rows (decision 11).

| Piece | Where | What it does | Tested by |
| -- | -- | -- | -- |
| Vectors and batches | `crossdb/crates/crossdb-exec/src/vector.rs` | Vectors, validity bitmasks, string views, element tables, selection vectors and the batch builder | its unit tests |
| Table sources | `src/source.rs` | The read-only `TableSource` trait (morsels, index seeks and ranges) and `MemTable`, the in-memory tables with sorted indexes | its unit tests; `tests/run.rs` |
| Expressions | `src/eval/`, `src/regex/` | The kernels; the XQuery and SIMILAR regex engines (a Pike VM and a lazy DFA) | `tests/eval.rs`; their unit tests |
| Scheduling | `src/sched.rs`, `src/pipeline.rs` | The morsel dispenser; `RtWorkers` (one task per core of DB 3's runtime) and `ThreadWorkers`; flows, sinks and materialized rows | `tests/run.rs` (`runs_on_the_runtime_cores_with_progress`) |
| Grants | `src/grant.rs` | The query broker and per-operator grants | its unit tests; every spill test |
| Hash join, hash aggregation, sort | `src/join.rs`, `src/hashagg.rs`, `src/sort.rs`, `src/keys.rs` | The radix-partitioned join (every join kind) and aggregation, the external sort and top-N; equality and sort keys | `tests/run.rs`, which forces each spill path with a small grant |
| Window, `MATCH_RECOGNIZE` | `src/window.rs`, `src/mr.rs` | Window functions and frames (PostgreSQL's rules); row pattern matching with a Pike VM in preference order (decision 58) | `tests/run.rs` |
| Spill files | `src/spill.rs`, `src/golden.rs` | `exec-spill/1`'s writer and reader; the golden examples | its unit tests; `tests/golden.rs`; `crossdb-golden` |
| Lowering and running | `src/exec.rs` | DB 46's plan, node by node, into flows; index nested-loop joins and `Apply` per outer row; `CQ-EXEC-0003` for an operator not built yet | `tests/run.rs` |
| Cancellation, progress, metrics (rule 8) | `src/cancel.rs`, `src/progress.rs`, `src/metrics.rs` | The token and deadlines; per-pipeline progress and per-operator statistics; `execute_observed`'s `crossql.exec.*` metrics in a DB 11 registry (duration, rows, batches, morsels, spill bytes and files, grant peak, cancels, errors) | `tests/run.rs` |
| Demo | `crossdb/demos/crossdb-exec-demo` | Four scenes (every operator on all cores, the spills, live progress, cancellation) and a REPL with `\memory`, `\workers` and `\timeout` | its own tests |

Not built yet (each `CQ-EXEC-0003`): graph `MATCH` reads and `INITIAL` and `SEEK` in `MATCH_RECOGNIZE`. DB 42 (below) built the rest of the operators. Also deferred: NUMA placement, TPC-H and core scaling (a Machinery ticket); the spill files' crash harness and fuzz target (JAM-1069), until the MVP ships. Performance work is deferred to the final phase (rule 20).

## Core operators (DB 42)

DB 42 (JAM-769) completes the executor's operators, adds data changes, and runs CrossDB under the logic oracles and the sqllogictest scripts.

- **Merge join and sorted aggregation** (decisions 1 and 17). The planner tracks the order each node delivers (wiki CrossDB-CrossQL-Reference, "Access paths") and picks a `MergeJoin` or `SortedAggregate` when the inputs are already ordered, reading a table as an `index-scan` where that gives the order. The merge join compares keys as `row-key/1` sort-key bytes and runs every join kind.
- **Grouping sets, `DISTINCT ON`, `WITH TIES` and mark joins** (decisions 4, 14 and 15). `GROUPING SETS`, `ROLLUP` and `CUBE` run one aggregation per set, with `GROUPING()` read from a bitmask column; a mark `Apply` gives `IN`, `NOT IN` and `EXISTS` as three-valued `BOOLEAN` values.
- **Segment trees** (decision 1). A window aggregate over a sliding frame whose function merges exactly (`AggDef::merges_exactly` in `src/agg.rs`: `COUNT`, `MIN`, `MAX`, `ANY_VALUE`, `BOOL_AND`, `EVERY`, `BOOL_OR`, and `SUM` and `AVG` of exact numbers) is read from a segment tree, `O(log n)` per row; the others add each frame's rows one by one.
- **Data changes** (decisions 8, 9 and 18 to 20). `INSERT`, `UPDATE`, `DELETE` and `MERGE` write through the `TableSink` trait. `TableRules` (`src/dml.rs`) completes each new row with identity values, defaults and generated columns and checks `NOT NULL` and `CHECK`; the executor hands the sink all of a statement's changes to a table at once, and the sink checks primary, unique and foreign keys against the table as the changes would leave it, before writing anything. A failing statement changes nothing. `returning(…)` in the IR returns the rows as written.
- **Join planning** (decisions 25 and 26). Conjuncts that name only one table's columns are applied as that table is read, and chains of inner and cross joins are ordered greedily on their equalities (wiki CrossDB-CrossQL-Reference, "Access paths").
- **Metrics** (decision 24). Each operator also reports rows out, hash-table entries, build and probe time, sort and merge runs and segment trees; each statement reports rows written by change and constraint violations by SQLSTATE.
- **Testing** (decisions 3, 5, 6 and 23). `crossdb-logic` runs CrossDB as an engine (`src/crossdb.rs`) under TLP, NoREC and PQS and differentially against SQLite and PostgreSQL. Since JAM-1057 (decision 11) that engine sends every statement through crossdb-ffi's C ABI exports, using the corpus crate's in-process driver (`crossdb-crossql-corpus`'s `run::Db`), so the oracles test the same path a C or C# caller takes. It ran the 17 applicable SQLite sqllogictest scripts on CrossDB too, until CrossQL became pipe only (JAM-1057 decision 25bq: they still run on SQLite and PostgreSQL, with every known mismatch listed and explained in `tests/slt.rs`), and it runs its own corpus of seven scripts (`corpus/`), in pipe CrossQL on CrossDB only since JAM-1057 (decision 25bo). Since decision 25f its records are paired texts: a `statement` or `query` record may hold, after its CrossQL text, a line `==== sql` and then the SQL text of the same statement. CrossDB runs the CrossQL text; SQLite and PostgreSQL run the SQL text; every engine must meet the one expected result (a statement's `ok` or `error`, a query's values or hash). A record without a `==== sql` section runs on CrossDB only and is skipped by the SQL engines, and `skipif` and `onlyif` (engine names `crossdb`, `sqlite`, `postgresql`) still apply. The section ends where the text ends: at a blank line for a statement, at `----` for a query. `==== sql` is our own extension of SQLite's script format (`src/slt.rs`); SQLite's own scripts never contain it. `tests/corpus.rs` runs the scripts on all three engines, skipping SQLite and PostgreSQL when they are not present (failing instead under `CROSSDB_ORACLES_REQUIRED=1` and `CROSSDB_PG_REQUIRED=1`).

| Piece | Where | What it does | Tested by |
| -- | -- | -- | -- |
| Order and physical joins | `crossdb/crates/crossdb-opt/src/build.rs` | Delivered orders, merge-join pairings, sorted aggregation, scan filters, join chains | crossdb-opt's tests and golden plans |
| Merge join, sorted aggregation | `crossdb/crates/crossdb-exec/src/mergejoin.rs`, `src/sortagg.rs` | The two streaming operators | `tests/run.rs` |
| Grouping sets, mark Apply, `DISTINCT ON` | `src/exec.rs` | Run in the plan's lowering | `tests/run.rs` |
| Segment trees | `src/window.rs` | Sliding frames read from a tree | `tests/run.rs` |
| Data changes | `src/dml.rs`, `src/source.rs` (`TableSink`), `src/exec.rs` | Row completion, checks, keys, `MERGE`, `RETURNING` | `tests/run.rs` |
| CrossDB under test | `crossdb/testing/crossdb-logic/src/crossdb.rs`, `tests/` | The oracles, the differential runs, the SQLite scripts and the corpus | its own tests |
| Demo | `crossdb/demos/crossdb-operators-demo` | Six scenes and a REPL | its own tests |

## Errors, diagnostics and telemetry (DB 11)

DB 11 (JAM-738) gives the engine one error model and its own telemetry, std-only. Two crates carry it, so every engine crate can use it without a cycle:

| Piece | Where | What it does |
| -- | -- | -- |
| Code registry | `crossdb/errors.txt` | Every error code: a PascalCase name, a SQLSTATE (class and subclass, as in PostgreSQL's [error codes appendix](https://www.postgresql.org/docs/current/errcodes-appendix.html)), whether it is transient, the ticket and a description. The list is on [CrossDB Error Codes](CrossDB-Error-Codes). |
| Generator | `crossdb/tools/crossdb-errgen` | `generate` writes the Rust table (`crossdb-diag/src/codes.rs`), the C# table (`CrossDbCodes.g.cs`) and the wiki page. `check` fails if they differ from the registry; `check --base <commit>` also fails if a name was removed, renamed or reused, or its SQLSTATE or transient flag changed. A retired name keeps a `retired <Name> <JAM-N>` line. |
| Error model | `crossdb-diag::error` | `Error` (a `Code`, a message, `key=value` fields, an optional source and trace context; displayed as `<Name> (<SQLSTATE>): <message> [k=v ...]`) and the `Diagnostic` trait, which each crate's error enums implement to give their registry code and fields. `io_code` maps an `std::io::Error` (disk full, out of memory, otherwise `IoError`). |
| Trace context | `crossdb-diag::trace` | [W3C Trace Context](https://www.w3.org/TR/trace-context/) `traceparent` parse and format, with its rules for future versions. A context is passed explicitly into every entry point; there is no thread-local current span. |
| Metrics | `crossdb-diag::metrics` | Counters, gauges and base-2 exponential histograms (the [OpenTelemetry exponential histogram](https://opentelemetry.io/docs/specs/otel/metrics/data-model/#exponentialhistogram) bucketing, scale up to 5), sharded per core and summed at snapshot time. Explicit-bucket points and snapshot-time sources (`MetricsRegistry::add_source`) carry metrics that other crates keep themselves. |
| Telemetry hub | `crossdb-diag::telemetry` | Log records and finished spans in bounded buffers (`Config::max_logs`, `max_spans`, 4096 each by default); records beyond them are dropped and counted. Exporters get each batch at `flush` (or after every record with `flush_each_record`), and each exporter's health (batches exported and failed, last error) is kept. |
| OTLP | `crossdb-diag::otlp` | A hand-written protobuf encoder and decoder of the [OTLP](https://opentelemetry.io/docs/specs/otlp/) logs, traces and metrics requests (opentelemetry-proto v1.12.0). On Linux CI, `protoc --decode` reads its bytes with the pinned `.proto` files (test `otlp_protoc`). |
| Console exporter | `crossdb-diag::console` | `key=value` lines (`Style::KeyValue`) or a readable layout (`Style::Pretty`), with optional metric lines. |
| Quarantine log | `crossdb-diag-store::quarantine` | The append-only log of quarantined units (`quarantine.cdbq`, format [`quarantine-log/1`](CrossDB-Quarantine-Log-Format)). Opening it cuts a torn tail and reports `quarantine.log_cut`; a release names a reason and is logged too. DB 13's `PageStore` records here each page that fails its checksum or ID check and that the doublewrite file cannot repair (see [Pages (DB 13)](#pages-db-13)). |
| OTLP file exporter | `crossdb-diag-store::otlp_file` | Writes each batch as one record of an OTLP file ([`otlp-file/1`](CrossDB-OTLP-File-Format)), synced, rotated at 64 MiB and keeping the newest 8 files by default. |
| `crossdb-diag` tool | `crossdb-diag-store/src/main.rs` | `dump <path>` (a quarantine log, an OTLP file or a directory of them), `quarantine list <dir>` (reads only, so it is safe while an engine runs), `quarantine release <dir> <file> <unit> <reason>`. A release first opens the directory with `crossdb_io::Storage::open`, which takes DB 17a's data-directory lock, so it is refused with `DirectoryInUse` while an engine has the directory open (user decision, 2026-12-09); a running engine releases through its own API (DB 13). |
| .NET | `src/Crossdock.Infrastructure` (`CrossDbException`, `CrossDbCodes.g.cs`) | `CrossDbException.Create` picks one exception subclass per SQLSTATE class (for example `CrossDbSerializationException` for class 40) from the generated table, with `SqlState` and `IsTransient`; the C ABI that will carry codes to .NET is DB 27. |

The platform crates implement `Diagnostic` for their errors in their own `diag` modules: `crossdb-sys` (`StorageProblem`, `AlignError`, Linux `PushError`), `crossdb-prims` (`FormatError` and the kernel errors; `register_format_metrics` exports the per-format counters), `crossdb-io` (`OpenError`: `InUse` is `DirectoryInUse` with a `holder` field) and `crossdb-rt` (`JoinError`, the trace reader's errors, `SimError`; `otlp_points` exports the per-core runtime metrics as `runtime.core.*`, with the runtime's log2 histograms as explicit-bucket histograms whose bounds are `2^(i+1) - 1`, exact for integer nanoseconds). Nothing is added to the runtime's scheduling loop: its counters are read when a snapshot is taken.

The demo is `crossdb/demos/crossdb-diag-demo` ([Setup and Run](Setup-and-Run#errors-and-telemetry-demo-db-11)).

## Pages (DB 13)

DB 13 (JAM-740) built the first storage-layer crate, `crossdb-page`. The byte layouts are on [CrossDB Storage Format, "Pages (DB 13)"](CrossDB-Storage-Format#pages-db-13). The code:

| Piece | Where | What it does |
| -- | -- | -- |
| Page IDs and the common header | `crates/crossdb-page/src/header.rs` | A `PageId` is a size class (12 to 31: 4 KiB to 2 GiB) and an index. Every page starts with the 72-byte header: DB 10's page prefix with an `xxh3-64/1` checksum, the LSN, the page ID, the class, flags and 32 bytes for encryption's nonce and tag. `read_header` checks it on every read: an all-zero page was never written; a page whose ID differs is a misdirected write. |
| `ROW` pages | `crates/crossdb-page/src/row.rs` | `RowPage`: a slot directory growing up from byte 88, tuples growing down from the end. Each tuple has an 8-byte header with one MVCC flag bit (has older versions) and a `u8` record version. `RowPage::open` checks every rule of the format; inserts reuse dead slots and compact the page before refusing. |
| Data files | `crates/crossdb-page/src/data_file.rs` | `crossdb.data.<n>`: one file per size class, a 4 KiB header (magic `CDBDATA1`), then page `i` at `4096 + i × 2^n`. |
| Doublewrite file | `crates/crossdb-page/src/doublewrite.rs` | `crossdb.dwb`: a ring of 4096-aligned batches of page images, each with an `xxh3-64/1` checksum and a sequence number. `scan` finds every intact batch and the newest image of each page. |
| Page store | `crates/crossdb-page/src/store.rs` | `PageStore::write` appends one batch and flushes it, then writes each page in place and flushes. `PageStore::open` runs recovery first: a page in the ring whose copy in place fails its checks is restored. A read that finds a page failing its checksum or ID check later restores it the same way, from the newest image of it in the ring. |
| Quarantine | `crates/crossdb-page/src/store.rs` | A damaged page with no image in the ring is recorded in DB 11's quarantine log (`quarantine.cdbq`; file `crossdb.data.<n>`, unit the page index). Its reads return `PageQuarantined` without reading the disk, and writes to it are refused, until `PageStore::release(page, reason)` releases it. With the engine stopped, `crossdb-diag quarantine release` does the same; it refuses while the directory's lock is held. |
| Events, errors and metrics | `crates/crossdb-page/src/store.rs`, `src/error.rs` | Events through the `Storage`'s sink: `page.checksum_failed` (ERROR), `page.torn_detected` (WARN), `page.torn_repaired` (INFO), `page.quarantined` (ERROR), `page.released` (INFO). `PageError` implements `Diagnostic`, with the codes `PageChecksumMismatch`, `PageMisdirected`, `PageNeverWritten` and `PageQuarantined`. With a telemetry hub passed to `PageStore::open`, a metrics source reports the gauge `crossdb.page.allocated` (pages each data file holds) and the counter `crossdb.page.writes` (pages written in place), each with a `class` attribute. |
| Demo | `crossdb/demos/crossdb-page-demo` | 64 KiB, 1 MiB and 64 MiB pages round trip; a flipped byte with no copy is quarantined, refused, then released; a misdirected write is repaired by the read; a torn write is repaired on reopen; the page metrics. |

Writes are buffered with explicit flushes. Direct I/O, and benchmarks of every path, are deferred to the final phase (rule 20; JAM-1022 holds the fuzz targets and benchmarks).

## Write-ahead log (DB 16)

DB 16 (JAM-743) built `crossdb-wal`: the write-ahead log, with group commit. The byte layouts are on [CrossDB Storage Format, "Write-ahead log (DB 16)"](CrossDB-Storage-Format#write-ahead-log-db-16). The log is one endless stream of bytes; a record's LSN is its byte offset in it. The stream is cut into segment files of 64 MiB (the size is a power of two of at least 64 KiB, set when the log is created). The code:

| Piece | Where | What it does |
| -- | -- | -- |
| Formats | `crates/crossdb-wal/src/format.rs` | `wal-segment/1`: a segment's 4096-byte header (magic `CDBWAL01`: start LSN, size, log ID), then batches. A batch is 4096-aligned and zero-padded, with a 40-byte header: an `xxh3-64/1` checksum, its LSN, its length, the previous batch's checksum (a chain) and its record count. Records have a 32-byte header (kind, version, length, transaction ID, previous LSN of the same transaction). Kinds: change, commit, abort and CLR (a compensation record with its undo-next LSN). A change carries one `ROW` page operation (format, insert, delete, replace) with the old and new tuples. `wal-control/1`: `wal/crossdb.walctl` (magic `CDBWCTL1`): the log ID, the segment size, the scan start and up to 64 retention holds. Every decoder returns the field and its byte offset, and never panics. |
| The log | `crates/crossdb-wal/src/wal.rs` | `Wal::open` creates the log in `wal/`, or reads the control file, checks every segment's header, scans the batches from the scan start and cuts the log at the first batch that is not accepted (a torn tail, or a recycled segment's old bytes), zeroing the rest of that segment. `append`, `commit` and `abort` add records to the open batch. A durable `commit` returns once its record is flushed. |
| Group commit | `wal.rs`, `Inner::flush_past` | The first caller that needs a flush becomes the leader: it seals the open batch, writes it into its segments and flushes them, while new records go into the next batch. Callers whose LSN that flush covers return when it ends; the others wait and one of them leads the next flush. |
| Relaxed commits | `wal.rs`, `Inner::relaxed_flusher` | `Durability::Relaxed` returns at once. The thread `crossdb-wal-relaxed` flushes the open batch every `relaxed_delay` (200 ms by default), unless a durable commit's flush took it first. A crash in between loses the commit. |
| Segments | `wal.rs` | The next segment is created before the current one fills. A segment behind the scan start and every hold is recycled: renamed to a future segment's name, its header rewritten. At most 2 segments are kept ahead of the one being written; the rest are deleted. |
| Retention holds | `wal.rs`, `set_hold`, `move_hold`, `release_hold` | A named hold keeps the log from its LSN (a CDC consumer, a backup, a replica). Setting and releasing one rewrite the control file. When a hold keeps more than `hold_blocking_segments` segments (16 by default), `wal.hold_blocking` (WARN) is emitted once, until the count falls back under the limit. The archive hook is told of each segment once it is complete. |
| Reading | `wal.rs`, `reader`, `read_at` | `reader(from)` returns the records in order from a batch's LSN, checking each batch. `read_at(lsn)` reads one record directly, as undo does along a transaction's previous-LSN chain. |
| The WAL rule | `crates/crossdb-page/src/log.rs`, `store.rs` (`keep_wal_rule`) | `PageStore::open` takes the log as a `LogFlush`. Before a page is written in place, the log is flushed past the page's LSN. A store with no log refuses a page with an LSN above 0 (`PageLogMissing`). |
| Events, errors and metrics | `wal.rs`, `src/error.rs`, `crates/crossdb-sys/src/events.rs` | Events: `wal.segment_recycled`, `wal.hold_set`, `wal.hold_released` (INFO) and `wal.hold_blocking` (WARN). `WalError` implements `Diagnostic`, with the codes `WalHoldLimitReached` (54000), `WalHoldUnknown` (55000), `WalForeignSegment` and `WalControlMissing` (XX001), plus `PageLogMissing` (XX000) in `crossdb-page`. With a telemetry hub, the metrics `crossdb.wal.commits` (by durability), `crossdb.wal.flushes`, `crossdb.wal.bytes`, `crossdb.wal.segments`, `crossdb.wal.holds`, `crossdb.wal.flushed_lsn` and the histograms `crossdb.wal.commit.duration` and `crossdb.wal.group.size`. |
| Golden files | `crates/crossdb-wal/golden/`, `src/golden.rs` | Two 64 KiB segments with every record kind and `ROW` operation and a batch spanning both; two control files. Read by `crossdb-golden` and by `tests/golden.rs`, which also checks the writer still writes them. |
| Demo | `crossdb/demos/crossdb-wal-demo` | Group commit across eight threads, the WAL rule, a relaxed commit flushed by the timer, a torn tail cut on reopen, a hold kept then released, the WAL metrics; `commit`, `dump`, `tear`, `hold` and `release` by hand. |

Checkpoints, redo and undo came with DB 17 (below). The decoders' fuzz targets and the benchmarks are deferred (rules 20 and 22; JAM-1034).

## Recovery and checkpoints (DB 17)

DB 17 (JAM-744) built `crossdb-recovery`: ARIES recovery (analysis, redo, undo) and fuzzy checkpoints, on the log of DB 16 and the pages of DB 13. The byte layouts are on [CrossDB Storage Format, "Checkpoint records (DB 17)"](CrossDB-Storage-Format#checkpoint-records-db-17). The code:

| Piece | Where | What it does |
| -- | -- | -- |
| Checkpoint formats | `crates/crossdb-wal/src/format.rs`, `wal.rs` | `wal-segment/2`: the version 1 layout, whose records may also be checkpoint records (kind 5: the begin LSN, the active transactions and the dirty page table). `wal-control/2`: the control file with the latest checkpoint's LSN. Every segment created or recycled is version 2; version 1 files are still read. `Wal::checkpoint_begin` returns the open batch's LSN, or `None` while the log's end is in a version 1 segment. `Wal::write_checkpoint` appends the record in its own transaction-less slot, flushes it, then names it in the control file. `Wal::open` checks that the control file's checkpoint is a valid checkpoint record (`CheckpointMissing` otherwise). |
| Retention | `wal.rs` (`keeps`) | A segment is kept while the latest checkpoint needs it: the oldest of its begin LSN, its dirty pages' recovery LSNs and its active transactions' first LSNs. |
| The checkpoint source | `crates/crossdb-page/src/checkpoint.rs` | `CheckpointSource::capture` returns the active transactions (`ActiveTxn`) and the dirty pages with their recovery LSNs, as one consistent `Capture`. `PageCache` implements it, with the dirty pages from DB 14's buffer pool. |
| Page cache | `crates/crossdb-recovery/src/cache.rs` | `PageCache`, the stand-in for DB 14 (decision 3): under one lock, `change` appends the record, applies it to the page in memory, marks the page dirty with the record's batch LSN and updates the transaction table; `capture` takes the same lock. `commit` and `rollback` end a transaction; `flush` writes the dirty pages through the page store, which keeps the WAL rule. Since DB 14 the page bytes are in the buffer pool, which evicts under a byte budget ([Buffer manager](#buffer-manager-db-14)). |
| Checkpointer | `crates/crossdb-recovery/src/checkpoint.rs` | `Checkpointer::start` runs the thread `crossdb-checkpointer`, which takes a checkpoint every `interval` (5 minutes by default) or after `log_bytes` of log (1 GiB by default), whichever comes first. `take(Trigger)` takes one now, for example `Trigger::Shutdown` before a clean shutdown. A checkpoint deferred because the log's end is still in a version 1 segment returns `Ok(None)`. |
| Recovery | `crates/crossdb-recovery/src/recover.rs` | `recover(wal, cache, telemetry)`: analysis reads from the latest checkpoint's begin LSN (or the scan start), seeded with its tables; redo reads from the lowest recovery LSN and applies a change or CLR when the page's LSN is below the record's LSN; undo rolls back every loser together, newest record first, writing a CLR per change and then an abort record. A checkpoint ends recovery. `rollback` undoes one live transaction the same way. Undoing a page format writes no CLR. `RecoveryReport` returns the LSNs, the winners, the losers (`Undone`), the counts, the phase times and the checkpoint. |
| Events, errors and metrics | `recover.rs`, `checkpoint.rs`, `src/stats.rs`, `src/error.rs` | Events: `recovery.started`, `recovery.loser_undone`, `recovery.finished` and `checkpoint.taken` (INFO). `RecoveryError` implements `Diagnostic`: the log's and the pages' own codes, `RecoveryLogGap` (XX001) when recovery needs log that is no longer kept, `FormatFieldInvalid` when a logged change does not apply to its page, and `CheckpointMissing` (XX001) from the log. With a telemetry hub: the histogram `crossdb.recovery.phase.duration` (by `phase`: analysis, redo, undo), the counters `crossdb.recovery.log_bytes`, `crossdb.recovery.pages_redone` and `crossdb.recovery.txns_undone`, the counter `crossdb.checkpoint.count` (by `trigger`), the gauge `crossdb.checkpoint.lsn` and the histogram `crossdb.checkpoint.duration`. |
| Tests | `crates/crossdb-recovery/tests/` | `recovery.rs`: a new directory, committed changes redone and a loser undone, pages already written not redone, a live rollback with CLRs, a change that does not apply refused, a fuzzy checkpoint with an older loser, a log gap, the checkpointer by time and by log size, and the metrics. `kill.rs`: a child process killed after a commit, mid-batch, during a checkpoint, during the undo of a loser of 12,000 changes and during a second redo of 12,001 commits, then reopened: no acknowledged commit is lost. `crossdb-wal/tests/checkpoint.rs`: the checkpoint record, the control file, the retention floor and a version 1 log. |
| Demo | `crossdb/demos/crossdb-recovery-demo` | A child process commits orders, leaves a loser open, takes a checkpoint while commits go on and is killed; recovery's three phases; every acknowledged order read back and the loser's rows gone; the metrics and the segments the new checkpoint freed. `write`, `kill-during`, `checkpoint`, `recover` and `dump` by hand. |

Recovery runs at open, before anything else uses the log and the pages; since DB 14 it reads and writes pages through the buffer pool. The crash harness, simulation and fuzzing of the new formats are deferred until the MVP ships (rules 13 and 22; JAM-1035), as are the benchmarks (rule 20).

## Single-writer transactions (DB 28a)

DB 28a (JAM-1004) built `crossdb-txn`: one write transaction at a time, with read transactions alongside it, each on a snapshot of the latest commit when it began. It adds no on-disk format: the log records, checkpoints and pages are DB 16's and DB 17's. The code:

| Piece | Where | What it does |
| -- | -- | -- |
| Committed page versions | `crates/crossdb-recovery/src/cache.rs` | `PageCache` keeps each page's committed versions, each tagged with the commit sequence number that published it. The one writer (`begin_private`) changes private copies (no-steal), which only it sees (`page_for`). Its commit appends the commit record and publishes every private page as the versions of a new sequence number, under one lock. A reader pins a sequence number (`pin`) and reads, per page, the newest version at or below it (`page_at`); a version is dropped once no pin can see it (`unpin`). A rollback writes the CLRs to the private copies, then drops them. `flush` writes only committed versions; `capture` lists the private pages too, with the batch LSN of the writer's first change, so redo replays the writer's records before undo removes them. Without a writer, a change is applied in place, as recovery does. |
| Engine | `crates/crossdb-txn/src/engine.rs` | `Engine::open(storage, telemetry, EngineOptions)` opens the log and the page store, recovers (DB 17) and starts the checkpointer. `begin_read` returns a `ReadTxn` (`page`, `rows`); `begin_write` returns a `WriteTxn` (`format`, `insert`, `replace`, `delete`, `page`, `rows`, `commit`, `commit_with`, `rollback`), whose ID is the log's next LSN + 1. Dropping an uncommitted `WriteTxn` rolls it back. `format` refuses a page that exists. `close` writes the committed pages and takes the shutdown checkpoint. Since DB 18 (decision 86) both transactions hand the access methods their pages (`ReadTxn::pages`, `WriteTxn::pages`) and `WriteTxn::new_uid` hands out record UIDs; rows live in tables (`crossdb-table`), and the `ROW` page methods by page and slot moved to `engine/rows.rs`, compiled for the crate's own tests only. A poisoned instance refuses both transactions (decision 99). |
| Writer queue | `crates/crossdb-txn/src/queue.rs` | One writer at a time; the others wait first in, first out until `writer_wait` (5 seconds by default), then fail with `WriterBusy`. DB 30 replaces it with locks in `crossdb-lock` (planned). |
| Snapshot age limit | `engine.rs` | A read transaction older than `snapshot_age` (15 minutes by default) fails its next read with `SnapshotTooOld`, and its snapshot is released; each begin and commit also releases the snapshots of idle readers past the limit. |
| Events, errors and metrics | `engine.rs`, `src/stats.rs`, `src/error.rs` | Events: `txn.commit`, `txn.rollback` (INFO), `txn.busy` and `txn.snapshot_too_old` (WARN). `TxnError` implements `Diagnostic`, with the codes `WriterBusy` (55P03) and `SnapshotTooOld` (72000, class 72, `CrossDbSnapshotException` in .NET), both transient. With a telemetry hub: the counters `crossdb.txn.commits`, `crossdb.txn.rollbacks`, `crossdb.txn.busy` and `crossdb.txn.snapshot_too_old`, and the gauge `crossdb.txn.readers`. |
| Tests | `crates/crossdb-txn/tests/txn.rs`, `crates/crossdb-recovery/tests/recovery.rs` | A commit survives a clean restart and a crash; a rollback leaves the committed page's content unchanged (its page LSN moves to the abort record, DB 14 decision 19), also after a crash; a rollback that spans a checkpoint survives a clean restart and a crash; a dropped writer rolls back; a reader keeps its snapshot and old versions are dropped; readers on four threads never see a partial commit; the writer queue's deadline and order; the age limit; transaction IDs across restarts; empty transactions; `format` on an existing page; a page formatted by a rolled-back transaction; a checkpoint with private pages, then a crash; a relaxed commit; and `PageCache`'s versions and pins. |
| Demo | `crossdb/demos/crossdb-txn-demo` | A commit that survives a restart and a crash, a rollback that leaves no trace, a reader that keeps its snapshot while the writer commits, and a second writer that times out with `WriterBusy`. `shell <dir>` and `rows <dir>` by hand. |

DB 28 added multi-version reads from row undo (below); the writer is still one at a time. The benchmarks are deferred to the final phase (rule 20).

## Buffer manager (DB 14)

DB 14 (JAM-741) built `crossdb-buffer`: a classic buffer pool, as in PostgreSQL's shared buffers, that keeps pages in memory under a byte budget, so CrossDB works on data larger than memory. `PageCache` (DB 17, DB 28a) keeps what names the pages (each page's committed versions, the writer's private pages, the pins and the transaction table) and stores every page's bytes in the pool. Its one on-disk format, the spill file `spill/1`, is on [CrossDB Storage Format, "Spill files (DB 14)"](CrossDB-Storage-Format#spill-files-db-14). The code:

| Part | Where | What it does |
| -- | -- | -- |
| Frames and the page table | `crates/crossdb-buffer/src/pool.rs` | A frame holds one version of one page, named by a `Key`: a committed version (`Slot::Committed(seq)`) or the writer's private copy (`Slot::Private(txn)`). Every resident frame of every size class counts against `BufferOptions::budget` (128 MiB by default). One mutex guards the table (decision 9). |
| Pinned guards | `pool.rs`, `PageRef` | `get` returns a `PageRef`, a shared reference to the frame's bytes; the frame is pinned while one is alive and never evicted (decision 8). A change makes a new buffer, so a guard's bytes never change. |
| Misses | `pool.rs`, `BufferPool::get` | A miss reserves room, marks the frame loading and reads from the data file or the spill file with the mutex released; another reader of the same frame waits (a stall), others go on. When no frame can be evicted, the load fails with `OutOfMemory` (53200) and the `buffer.full` event. |
| Eviction | `pool.rs`, `victim`, `evict` | Clock-sweep (PostgreSQL's policy): a hit raises a frame's usage count (at most 5); the hand lowers each count it passes and evicts the first unpinned frame at 0. A clean current version is dropped; a dirty one is written back first; an old version or a private page is written to its spill file (no-steal), unless a spill slot already holds those bytes. |
| Write-back and the WAL rule | `pool.rs`, `write_back` | Dirty current versions are written through DB 13's `PageStore::write`, which flushes the log past the pages' LSNs before writing (`LogFlush`). Writing into the pool never fails for room: with nothing to evict, a private page goes straight to its spill file and a current version straight to its data file. |
| Background writer | `pool.rs`, `start_writer`, `write_down` | The thread `crossdb-bgwriter` wakes when dirty pages pass `dirty_start` (10% of the budget) and at least every `writer_period` (1 second), and writes the dirty pages with the lowest recovery LSNs, 16 at a time, until they are under `dirty_stop` (5%). `Engine::close` stops it (decision 12). |
| Prefetch (DB 18) | `crates/crossdb-buffer/src/prefetch.rs`, `pool.rs` | `start_prefetcher` (called by `Engine::open`) starts the thread `crossdb-prefetch`, which runs a one-core `crossdb-rt` runtime: io_uring on Linux, I/O completion ports on Windows, or crossdb-rt's blocking fallback (DB 18 decisions 30 and 74). `prefetch(keys)` reserves room for each current version that is not resident, marks it loading and queues it, then returns. The runtime reads every queued page at once, checks it as a normal read does and installs it unpinned; a reader that asks meanwhile waits for that read. A short, failed or damaged read, or one cancelled by `stop_prefetcher`, gives the frame back, and the next normal read loads it (repairing or quarantining it as DB 13 does). `PageCache::prefetch_at` and `prefetch_for` name the versions a pin or a transaction would read. |
| Versions and publishing | `pool.rs`, `publish`, `remove`, `end_txn` | `publish` turns the writer's private copy into the page's new current version, dirty from the lower of its own and the old version's recovery LSNs; the old version is kept as an old version only if a reader's pin can see it. `end_txn` drops a transaction's private pages and deletes its spill files. |
| Query memory (DB 41) | `crates/crossdb-buffer/src/pool.rs` | `BufferPool::reserve(bytes)` evicts unpinned frames as a load does, then counts the bytes as used, so pages and the executor's memory grants share one budget; it fails with `OutOfMemory` when pinned pages leave no room, and the operator spills instead. `release(bytes)` returns them. `PoolStats::reserved_bytes` counts them, outside `bytes_used` (DB 41 decision 8). |
| Spill files | `crates/crossdb-buffer/src/spill.rs` | `spill/txn-<t>.<n>` (a transaction's private pages) and `spill/versions.<n>` (old versions), one per size class: a 4 KiB header, then slots of one page each, sealed. Free slots are reused. `spill/` is emptied when the pool opens and closes (decision 11). |
| `PageCache` on the pool | `crates/crossdb-recovery/src/cache.rs` | Reads name the version under the cache's lock, then read it from the pool with the lock released. Changes, commits, rollbacks, redo and `capture` hold the cache's lock, so a checkpoint still sees each change whole; `capture` takes the dirty pages from the pool. |
| Engine | `crates/crossdb-txn/src/engine.rs` | `EngineOptions::buffer` holds the budget and the ratios. `open` builds the pool, recovers through it and starts the background writer and the prefetch thread (DB 18 decision 74); `close` stops it, writes the dirty pages, takes the shutdown checkpoint and empties `spill/`. `ReadTxn::page` and `WriteTxn::page` return `PageRef` guards. |
| Errors, events and metrics | `src/error.rs`, `src/stats.rs` | `BufferError` implements `Diagnostic` (`OutOfMemory`, 53200, not transient). Events: `buffer.spill` (INFO) and `buffer.full` (WARN). With a telemetry hub: the counters `crossdb.buffer.hits`, `.misses`, `.evictions`, `.writebacks`, `.spills` and `.stalls`, the prefetch counters `crossdb.buffer.prefetch.issued`, `.used`, `.unused` and `.failed` (DB 18), and the gauges `crossdb.buffer.bytes_used`, `.budget`, `.dirty_bytes`, `.spilled_bytes` and `.reserved_bytes` (DB 41). |
| Tests | `crates/crossdb-buffer/tests/`, `crates/crossdb-txn/tests/buffer.rs` | 40 dirty pages through a 4-page budget, written back and read again; no page reaches its data file before write-back, and only after the log is flushed past its LSN; private pages spill and read back; a spilled private page published; an old version spilled for a reader; `OutOfMemory` when every frame is pinned; writing bypasses a full pool; `write_down` and the background writer; one load for 8 concurrent readers; `spill/` emptied; `spill/1` golden files. Through the engine with a 4-page budget: a 40-page transaction across a restart and a crash, a reader's snapshot through a commit larger than the budget, and a rollback of a spilled transaction. |
| Demo | `crossdb/demos/crossdb-buffer-demo` | A data set 10× the budget read back, the background writer at the dirty ratio with the log flushed first, a writer larger than the budget spilling while a reader keeps its old versions, and `OutOfMemory` with every frame pinned. `shell <dir> [pages]` by hand. |

Scan resistance, executor memory grants and the benchmarks are deferred to the final phase (rule 20; JAM-1044). Scan prefetch was built in DB 18 (JAM-745, decision 30). The swizzling and vmcache spike, simulation and the `spill/1` fuzz target are DB 14a (JAM-1043), after the MVP ships. Latches for concurrent page access are DB 15 (planned).

## Multi-version reads (DB 28)

DB 28 (JAM-755) built `crossdb-mvcc`, the version store. DB 28a kept a whole old copy of every page a commit changed while a snapshot still needed it; DB 28 keeps **row undo** instead, the before-images of the changed rows, as in HyPer, and keeps a page copy only where row undo would be larger: when the page did not exist before the commit, or when the commit's records for the page would pass half the page (`MvccOptions::copy_percent`, 50). The choice is made when a commit publishes a page, and only when a pinned snapshot still needs the page's old version. Row versions live in memory and are never logged (DB 28 decision 8); their layout, `version-record/1`, is on [CrossDB Storage Format, "Version records (DB 28)"](CrossDB-Storage-Format#version-records-db-28). DB 18 (JAM-745) extends row undo to `BTREE` nodes: an entry's versions are named by its whole key, a commit keeps row undo for a node while it leaves the node's shape (fences, siblings, first child, level and kind) unchanged and a page copy otherwise, and the records' layout becomes `version-record/2`, a superset of version 1 (DB 18 decisions 91 and 93 to 95; `crates/crossdb-recovery/src/btree_undo.rs`). The code:

| Piece | Where | What it does |
| -- | -- | -- |
| The hook | `crates/crossdb-recovery/src/versions.rs` | `VersionStore`, the trait `PageCache` calls (storage layer) and `crossdb-mvcc` implements (transactions layer): `keep` a commit's records, `before` and `before_all` for a snapshot, `collect` when pins change, and the page-copy accounting. |
| Hybrid publish and reads | `crates/crossdb-recovery/src/cache.rs` | `publish` diffs the old and new page by slot (`changed_slots`), keeps row undo or the old page, and marks the live slots that have versions with the has-older-versions flag. `row_at` and `rows_at` read a snapshot's rows: a live tuple with the flag clear is read from the page directly; otherwise the oldest record above the snapshot fills it. `page_at` rebuilds a whole old page. Inline GC drops records and copies at or below the oldest pin. |
| The flag on load | `crates/crossdb-buffer/src/pool.rs` | `read_data` clears the has-older-versions flag on every tuple of a page read from its data file: the versions do not survive a restart. `apply` (`crates/crossdb-recovery/src/apply.rs`) compares old images with the flag masked. |
| The store | `crates/crossdb-mvcc/src/store.rs` | `Mvcc`: per page and slot, a chain of versions, oldest first. The background pruner (`start_pruner`, thread `crossdb-mvcc-pruner`) frees the versions no pinned snapshot reads, including those between two snapshots; it wakes when a chain passes `prune_chain` (8) and every `prune_every` (1 s). `prune` runs it by hand. The size alert fires `txn.version_store_large` once each time the bytes pass `alert_bytes`. |
| The record | `crates/crossdb-mvcc/src/record.rs`, `src/golden.rs` | `VersionRecord::encode` and `decode` for `version-record/2` (which reads every version 1 record), with golden files under `crates/crossdb-mvcc/golden/version-record/v1/` and `v2/`. |
| Engine | `crates/crossdb-txn/src/engine.rs` | `Engine::open` builds the store with `EngineOptions::mvcc`, sets its alert to 25% of the buffer budget, hands it to the cache and starts the pruner; `close` and drop stop it. `ReadTxn::rows` and the new `ReadTxn::row` read through the store; `Engine::mvcc` exposes it. The engine clears the flag in every tuple it logs or returns. |
| Events and metrics | `crates/crossdb-sys/src/events.rs`, `crates/crossdb-mvcc/src/stats.rs` | Events `txn.version_store_large` (WARN) and `mvcc.pruned` (INFO). With a telemetry hub: the gauges `crossdb.mvcc.store_bytes` and `crossdb.mvcc.oldest_snapshot_age`, the histogram `crossdb.mvcc.chain_length`, and the counters `crossdb.mvcc.gc.freed_versions`, `crossdb.mvcc.gc.freed_bytes`, `crossdb.mvcc.prune.freed_versions`, `crossdb.mvcc.prune.freed_bytes`, `crossdb.mvcc.page_copies`, `crossdb.mvcc.row_undo` and `crossdb.mvcc.store_large`. |
| Tests | `crates/crossdb-txn/tests/mvcc.rs`, `crates/crossdb-mvcc/` | Snapshots at several commits read their own rows, one by one and as whole pages; a change over half the page and a new page take page copies; row undo fills the gaps between copies; the pruner removes versions between snapshots, by hand and when a chain grows long; the size alert fires once per crossing; the flag never reaches disk or callers; a crash with row versions held recovers every commit; record round trips, damaged records and golden files. |
| Demo | `crossdb/demos/crossdb-mvcc-demo` | Snapshots at several commits, the store growing to its size alert, `SnapshotTooOld`, GC as snapshots end, and row undo against page copies with the pruner. `shell <dir>` by hand. |

The machinery (simulation, crash harness, fuzzing of `version-record/1`, benchmarks) is deferred to DB 28m (JAM-1054), and the optimization to the final phase (rule 20, JAM-1055).

## Online index builds and B+tree telemetry (DB 18)

DB 18 (JAM-745, in progress) adds secondary indexes that are built while writes go on, and counters for every B+tree. The rest of DB 18's B+tree, table and multi-model work is described on this page when its PR is ready.

**Online builds** (decisions 25 and 122 to 126). `OnlineBuild` runs in four steps:

1. **Start.** One short system transaction allocates the index's first leaf and registers it in the object directory as kind 4, Building ([CrossDB Storage Format, "Leaf kinds"](CrossDB-Storage-Format#leaf-kinds)). The log is held (`online-build-<id>`) and a read snapshot S is pinned. The rows as of S are scanned and their index entries sorted, without the writer.
2. **Load.** `BulkLoader` writes the leaves in chunks (`OnlineOptions::chunk_entries`, 4096), each its own short write transaction. After each chunk the leaves written so far are one valid chain. One more transaction builds the inner levels. Each leaf is filled to `FILLFACTOR` (90% by default) of its space as stored, after prefix truncation (decision 274): an entry is sized under the prefix the leaf's low fence shares with every key so far, including the next one, so the leaf's real prefix is never shorter. The last leaf has no high fence and so no prefix; when its entries do not fit without one, as many as fit stay in a leaf with a high fence and the rest start a new last leaf.
3. **Catch up.** Each round pins a newer snapshot and runs `Btree::diff` on the primary tree. A leaf with the same page and page LSN in both snapshots is the same bytes, so it is skipped. The rows of the other leaves are compared, and each difference becomes index deletes and inserts. The rounds stop after one finds at most `final_round_leaves` (64) changed leaves, or after `max_rounds` (8).
4. **Finish.** The last round runs inside one write transaction against the latest commit. That transaction also marks the object Secondary.

The table's other handles never write the new index. A failure frees its pages and removes it (`OnlineBuild::abandon`, also on drop). After a crash, `Engine::open` frees every Building object's pages in one transaction and releases its hold. `Table::add_index_online` runs every step.

**Telemetry** (decisions 59 and 127 to 129). The engine owns one `BtreeStats` (`crates/crossdb-access/src/stats.rs`). The page views it hands out (`ReadTxn::pages`, `WriteTxn::pages`) carry it, so the tree code counts where each operation happens.

With a telemetry hub, it reports:

- the counters `crossdb.btree.lookups`, `.scans`, `.inserts`, `.updates`, `.deletes`, `.splits`, `.merges`, `.root_splits`, `.bulk_loaded_entries`, `.online_builds.done` and `.online_builds.abandoned`;
- the histogram `crossdb.btree.scan_entries`.

These count every B+tree, the object directory included. Prefetch is counted by the buffer pool (`crossdb.buffer.prefetch.*`). `crossdb_access::index_stats(pages, id)` is the `crossdb.index_stats` call. It returns one index's shape from a walk at the view's snapshot (height, leaf and inner nodes, entries, bytes, leaf fill) and its operation counts since the engine opened. The counts live in memory only, keyed by root page.

| Piece | Where |
| -- | -- |
| Chunked loads, page freeing, snapshot diff | `crates/crossdb-access/src/bulk.rs`, `src/tree.rs` (`pages`, `free_pages`), `src/diff.rs` |
| Building objects | `crates/crossdb-access/src/directory.rs` (`ObjectKind::Building`, `register`, `set`); `crates/crossdb-txn/src/engine.rs` (`drop_abandoned_builds`) |
| The build | `crates/crossdb-table/src/table/online.rs` |
| Counters | `crates/crossdb-access/src/stats.rs`, `src/pages.rs` (`Pages::stats`) |
| Tests | `crates/crossdb-access/tests/locator.rs` (a chunked load matches one load and frees every page); `tests/btree.rs` (a diff matches a reference); `crates/crossdb-table/tests/online.rs`: writes between every step and from another thread, each build compared with an offline `add_index` at the same commit; a unique repeat; a crash mid-build; the metrics and `index_stats` |

## Compressed leaves (DB 18)

DB 18 (JAM-745, in progress) compresses cold B+tree leaves. The page layout is on [CrossDB Storage Format, "Compressed leaves"](CrossDB-Storage-Format#compressed-leaves). The codec is `lz4-block/1`, implemented in `crossdb-compress` (decisions 41 and 130 to 133).

**What a compressed leaf is** (decision 134). A leaf with codec 1 stands for a virtual uncompressed leaf of up to four pages, stored as one LZ4 block. Changes made after compression are kept as **deltas** after the block (decision 42). A put inserts or replaces an entry; a delete removes one. Readers decode the leaf: they decompress the block and apply the deltas (`BtreePage::decoded`, `crates/crossdb-page/src/btree/compressed.rs`). Nothing caches the decoded leaf yet. That is optimization, deferred under rule 20.

**Compressing** (decisions 137 and 138). `Btree::compress_leaves(w, key, max)` takes the run of up to `max` adjacent uncompressed leaves under one parent, starting at the leaf that holds `key`. It packs their entries into compressed leaves, left to right. Each compressed leaf takes as many entries as fit, with 1/8 of its page kept free for deltas. The run is replaced only when that uses fewer pages. The compressed leaves reuse the run's first pages, the rest are freed, and the parent's separators are replaced. Until the scheduler (decision 39) exists, callers choose the runs.

**Writing to a compressed leaf** (decisions 135, 136 and 139). An insert, update or delete appends a delta (WAL operation 6) when the leaf has room. Otherwise the writer first expands the leaf back into uncompressed leaves: as few as its entries need, the entries shared evenly by bytes, with their separators inserted into the parent. Then it does the write as usual. A compressed leaf never triggers a merge, and an uncompressed leaf never merges with a compressed neighbour. A delete that would remove a compressed leaf's last entry expands it first, so the leaf is freed like an empty uncompressed one.

**Empty leaves** (decision 140). When deletes empty an uncompressed leaf whose only neighbours are compressed, the leaf is freed. Its neighbour is rebuilt as one compressed leaf with the wider fences and the same entries, deltas folded in. When that no longer fits, the neighbour is expanded and the empty leaf merged as usual.

**Logging and recovery.** Compression, expansion and rebuilding are rewrites (operation 5). A rollback undoes a delta with operation 7, which removes it again. Row undo keeps whole page images for compressed leaves (decision 94).

| Piece | Where |
| -- | -- |
| The page: check, decode, deltas, build | `crates/crossdb-page/src/btree/compressed.rs` |
| WAL operations 6 and 7 | `crates/crossdb-wal/src/format.rs`; redo and undo in `crates/crossdb-recovery/src/apply.rs` |
| The tree: reads, writes, expansion, `compress_leaves` | `crates/crossdb-access/src/tree.rs` (`Contents`, `expand`, `drop_empty_leaf`, `compress_leaves`), `src/scan.rs`, `src/diff.rs`, `src/stats.rs` (`IndexStats::compressed_leaves`) |
| Tests | `crates/crossdb-page/src/btree/compressed.rs` (every page rule, deltas and their undo); `crates/crossdb-access/tests/compressed.rs` (reads and scans, a random mix of writes against a reference map, the empty-leaf rule, a primary tree's Locator, rollback, crash recovery) |

## Co-access trees and placement groups (DB 18)

DB 18 (JAM-745, in progress) lets related tables share one primary tree, so a record is stored beside the record it belongs with, whatever table each is in. The entry layout is leaf kind 3 on [CrossDB Storage Format, "Leaf kinds"](CrossDB-Storage-Format#leaf-kinds): an 8-byte coordinate as the key, then the table ID, the UID and the row's `row-record/1` body (decision 35). The coordinates are the tree's own: they are not values in the data.

**Coordinates** (decisions 143 and 144). `CoAccessTree::insert_after(w, after, table, uid, body)` places a record:

- **With `after` given:** the record takes the midpoint of the gap after the record at `after`.
- **With no `after`:** the record goes 2^32 after the tree's last coordinate.
- **Near the end of the space:** a record after the last one halves the gap to the end. `u64::MAX` is the Locator's hole and is never a coordinate.

Every write keeps the record's Locator entry equal to its coordinate.

**Relabeling** (decisions 32, 145 and 146). When the gap after a record is used up, the engine relabels:

- It looks at aligned blocks of 2^i coordinates around the record, for i from 1 to 64.
- It takes the smallest block whose density, counting the new record, is at most τ_i = (128 − i) / 128. That threshold is 1 for the smallest block and 1/2 for the whole space, linear between.
- It spreads the block's records evenly, leaving a free coordinate right after the record. This follows Bender et al., ESA 2002.
- A relabel caused by a user's insert is logged in that writer's transaction and rolls back with it.

**Rekey** (decision 149). `Btree::rekey(w, lo, hi, keys)` gives the keys in `[lo, hi)` new, still increasing values in place. One map is applied to every copy of a value: each node whose range meets `[lo, hi)` is rewritten, top level first, with its keys, separators and fences mapped. A separator or fence that still lies between its neighbouring keys' new values keeps its bytes; any other one becomes the shortest separator between them. So records keep their leaves. Two cases need more work:

- **A node that no longer fits** is split as on an insert. This happens because a shorter common fence prefix lengthens every stored suffix. It never happens in a co-access tree, whose 8-byte keys take 8 bytes in a node whatever prefix they share.
- **Compressed leaves in the range** are expanded first.

**Placement groups** (decisions 55, 141, 142 and 150 to 152). `PlacementGroup::create(w, node_class)` registers a co-access tree (object kind 3). Tables join through `Table::create_placed` or `Table::open_placed`.

- **The hidden primary-key index:** a placed table has no primary tree of its own. It has a hidden unique index on its primary key, key → UID, and that index's object ID is the table's ID, the `u32` its records carry. Lookups and scans by key go key → UID → Locator → coordinate.
- **The placement parent:** a table may declare one: the columns that hold the primary key of a row of another member, checked against that key's types.
- **The member map:** the group keeps its members' row layouts and parent links in a shared, locked map, so a member opened again joins again. Parents are opened first.
- **Updates** keep a row's coordinate, even when its parent columns change.

**Where a new row goes** (decisions 143, 147 and 151).

- **After its parent's last descendant.** The walk from the parent's coordinate goes forward past every record whose own parent is the parent, or a record already walked past, at any depth. So an order, its lines and each line's notes stay contiguous, in insert order.
- **After a hinted record.** `Table::insert_near(w, row, uid)` places the row after the last descendant of record `uid` instead.
- **At the end.** A row with no parent, a NULL parent column, or a parent or hint that names no record is appended.

The CrossQL syntax is planned: `CREATE PLACEMENT GROUP` and `WITH (PLACEMENT = g, PLACEMENT PARENT = t (columns))` (decision 148) come once DB 18's query-language part is built on Lane B's code (decision 10).

| Piece | Where |
| -- | -- |
| Rekey | `crates/crossdb-access/src/tree.rs` (`Btree::rekey`, `Rekey`) |
| Coordinates, relabeling, the Locator | `crates/crossdb-access/src/coaccess.rs` (`CoAccessTree`) |
| Groups, members, the walk | `crates/crossdb-table/src/placement.rs` |
| Placed tables | `crates/crossdb-table/src/table.rs` (`create_placed`, `open_placed`, `insert_near`, the `*_placed` methods) |
| Tests | `crates/crossdb-access/tests/coaccess.rs` (strides and midpoints, the end of the space, repeated inserts that relabel, records keeping their leaves, splits on overflow, refused rekeys, a random reference order, rollback, crash recovery); `crates/crossdb-table/tests/placement.rs` (three-level layout, reads by UID and key, hints and appends, updates and deletes, rollback, many children, restart, refused parents, an online index build) |

### The co-access tracker (DB 18)

The tracker learns which leaves are read together (decisions 36 and 153 to 157).

**Sampling and traces.** `Tracker` (`crates/crossdb-table/src/track.rs`) is installed on an engine with `Engine::set_trace_sink`. It samples 1 in `sample_every` transactions (default 64). A sampled read or write transaction's page view carries a `Trace` (`crates/crossdb-access/src/trace.rs`), which notes:

- each B+tree leaf the transaction's reads reach: a lookup's leaf, and each leaf a scan steps into;
- each record UID it reads from a co-access tree.

The engine's own reads are not the transaction's. Table writes, gap searches, relabels and placement walks read through a `Quiet` view, which notes nothing. When the transaction ends, committed, rolled back or dropped, its trace goes to the tracker.

**Summaries.** The tracker keeps two Space-Saving summaries (Metwally, Agrawal and El Abbadi, ICDT 2005), each of `capacity` counters (default 4,096):

- **Leaf pairs:** consecutive distinct leaves in a trace form a pair. A pair is unordered, kept smaller page ID first.
- **Records:** each record's reads, and how many of them came in a transaction that also read another leaf. A record's drift is the second count divided by the first. A record outside the summary has no drift.

A key the summary does not hold replaces the counter with the smallest count, ties broken by the smallest key, so the summaries are deterministic. Every `age_every` sampled transactions (default 10,000) every count is halved: no clock is involved. The summaries live in memory only, and a restart starts them afresh.

| Piece | Where |
| -- | -- |
| Traces, `TraceSink`, the `Quiet` views | `crates/crossdb-access/src/trace.rs`, `src/pages.rs`; leaf notes in `src/tree.rs` (`note_leaf`) and `src/scan.rs`; record notes in `src/coaccess.rs` |
| Sampling and handing traces over | `crates/crossdb-txn/src/engine.rs` (`set_trace_sink`, `ReadTxn`, `WriteTxn`) |
| Summaries | `crates/crossdb-table/src/track.rs` (`Tracker`, `SpaceSaving`) |
| Tests | `crates/crossdb-table/src/track.rs` (error bounds, unordered pairs, drift, sampling, aging); `crates/crossdb-table/tests/placement.rs` (sampled reads counted, a writer's own reads not, removing the sink) |

### Placement ordering (DB 18)

A re-placement moves records that are read together into the same leaves (decisions 37 and 158 to 161). `PlacementGroup::replace_region` (`crates/crossdb-table/src/placement.rs`) re-places one region of a group's co-access tree in one system transaction (its own write transaction, committed at the end).

1. **Region.** The region is the run of up to `max_leaves` leaves (default 256) that starts at the leaf holding a start coordinate. `CoAccessTree::region` follows the leaves' right links.
2. **Edges.** Each region record is a vertex. There are two kinds of edge:
   - each placement-parent link between two records of the region, with weight 1;
   - for each leaf pair the tracker holds with count c, an edge of weight c between every drifting record of one leaf and every drifting record of the other. A record is drifting when the tracker's record summary holds it with at least one read that came with another leaf.

   Without a tracker only the parent links count.
3. **Order.** Multilevel recursive bisection (`crates/crossdb-table/src/bisect.rs`), after Karypis and Kumar, "A Fast and High Quality Multilevel Scheme for Partitioning Irregular Graphs" (SIAM J. Sci. Comput. 20(1), 1998), orders the vertices (decisions 275 to 277; they amend decision 160, which used the log-gap cost of Dhulipala et al., KDD 2016):
   - Each set is split in two halves that minimise the weighted edge cut between them, then each half is split the same way. The nested halves keep related parts near each other.
   - **Coarsening.** Heavy-edge matching: each pass visits the vertices in a seeded random order (xorshift64*) and matches each unmatched vertex with its unmatched neighbour on the heaviest edge, so long as the merged vertex weighs at most one part, so that a cluster always fits one leaf. Matched pairs become one vertex, with their weights summed and their edges merged. Passes stop at 64 vertices or fewer, or when a pass shrinks the graph by less than 5%.
   - **Initial split.** Greedy graph growing on the coarsest graph from 4 seeded start vertices: a half grows by the vertex whose move lowers the cut most, until it holds half the weight. Each try is refined, and the lowest cut is kept.
   - **Refinement.** The split is projected to each finer graph in turn, back up to the records, and refined with Fiduccia-Mattheyses passes, at most `iterations` per level (default 20). In a pass, the vertex whose move lowers the cut most, among those whose move keeps the balance, moves and is locked. After the pass, the moves are rolled back to the prefix with the lowest cut. A pass that lowers nothing ends the level.
   - **Balance.** Each half holds at most half the weight plus 3%, or plus the heaviest coarsest vertex if that is more, and never all of it.
   - A part stops splitting when it holds at most the records one leaf takes at `fill_percent`, by their mean size. A set that no edge joins is cut into such parts in its input order.
   - The result depends only on the input and the seed.
4. **Rewrite.** `CoAccessTree::rearrange` (`crates/crossdb-access/src/coaccess.rs`) checks that the new order lists exactly the records in the region's coordinate range. It then gives them new coordinates, spread evenly over the free range between the records just outside the region: the j-th of n gets `lo + (2j + 1)·(hi − lo) / 2n`. `Btree::replace_range` (`crates/crossdb-access/src/tree.rs`) deletes the old entries. Then each leaf that still holds part of the range takes the new entries inside its fences (a leaf can keep entries of its own past the range's end, and so start inside it), packed into fresh leaves at `fill_percent` (default 90) of their space as stored, sized as the bulk loader sizes them (decision 274). A new leaf starts at each part, so the records of one part share a leaf. A new leaf also starts where the range's entries start and end in each such leaf, so a boundary leaf's own entries outside the range keep leaves of their own. Each record's Locator entry moves to its new coordinate.

Lookups by key still find every record, through UID and then Locator. Secondary indexes hold UIDs, not coordinates, so they do not change. `Replaced::next` is the coordinate where the next region starts.

| Piece | Where |
| -- | -- |
| Bisection | `crates/crossdb-table/src/bisect.rs` (`bisect`, `BisectOptions`) |
| Region, rewrite | `crates/crossdb-access/src/coaccess.rs` (`region`, `rearrange`); `src/tree.rs` (`replace_range`, `replace_leaf`, `fit_chunks`) |
| Re-placement | `crates/crossdb-table/src/placement.rs` (`replace_region`, `PlaceOptions`, `Replaced`) |
| Tests | `crates/crossdb-table/src/bisect.rs` (interleaved clusters come out together, deterministic; a heavy pair shares a part beside a large star; heavy pairs of families far apart share a part, with no part over its size; no edges keep the order); `crates/crossdb-access/tests/coaccess.rs` (regions, a reversed range, each break starts a leaf, refusals, rollback); `crates/crossdb-access/tests/btree.rs` (a range that ends inside a leaf, a root leaf replaced by many leaves); `crates/crossdb-table/tests/placement.rs` (two orders read together end up in one leaf, every row is still found by key and index, a capped region and the next one) |

### Forecasts (DB 18)

The forecaster predicts each active leaf's write and read rates, for the scheduler (decisions 38 and 162 to 167). `Forecaster` (`crates/crossdb-table/src/forecast.rs`) is installed on an engine with `Engine::set_write_sink`.

**Counting writes.** While a write sink is installed, every write transaction's page view carries a `Writes` (`crates/crossdb-access/src/writes.rs`). On each insert, update and delete, the tree code notes the leaf it lands in, with the bytes added or freed there: the entry's size before prefix truncation, so an estimate. The `Quiet` views still note writes, since a write fills its leaf whoever makes it. Entries a re-placement moves are not noted. On commit, the engine hands the counts to the sink. A rolled-back transaction's counts are dropped, since its writes never happened.

**Counting reads.** A tracker made with `Tracker::with_forecaster` also hands each sampled transaction's leaves to the forecaster. Each leaf counts `sample_every` times.

**Periods.** A period ends every `period_commits` committed write transactions (default 1,000). No clock is involved. At the end of a period, each forecast leaf's four rates (inserts, deletes, net bytes and reads) take that period's counts, or zero, by Holt's linear trend method (Holt 1957, reprinted in the International Journal of Forecasting 20(1), 2004):

- forecast `f = ℓ + b`;
- error `e ← α|x − f| + (1 − α)e`;
- level `ℓ' = αx + (1 − α)f`;
- trend `b ← β(ℓ' − ℓ) + (1 − β)b`.

A rate starts with its first count as the level and no trend. The defaults are α = 0.3 and β = 0.1.

**Leaves.** A leaf enters at the end of the first period in which it was written or read, while fewer than `capacity` leaves are forecast (default 65,536). A leaf that finds the map full waits for room. A leaf leaves after `idle_periods` periods in a row with no activity (default 8). `memory_bytes` counts the forecasts for the memory cap.

**Time to full.** A leaf's room (`leaf_room`: the reclaimable bytes, or a compressed leaf's free delta area) divided by its forecast net bytes per period. A leaf not forecast to grow never fills.

| Piece | Where |
| -- | -- |
| Write notes, `WriteSink`, `leaf_room` | `crates/crossdb-access/src/writes.rs`, `src/pages.rs`; notes in `src/tree.rs` (`note_write` in `insert`, `update` and `delete`) |
| Handing counts over on commit | `crates/crossdb-txn/src/engine.rs` (`set_write_sink`, `WriteTxn::commit_with`) |
| Forecasts | `crates/crossdb-table/src/forecast.rs` (`Forecaster`, `Holt`, `LeafForecast`); reads from `src/track.rs` (`Tracker::with_forecaster`) |
| Tests | `crates/crossdb-access/src/writes.rs` (counts per leaf); `crates/crossdb-table/src/forecast.rs` (a linear trend is followed and its error shrinks, a constant, periods by commit count, capacity, idle leaves, a shrinking leaf); `crates/crossdb-table/tests/placement.rs` (committed writes counted and rolled-back ones not, time to full, sampled reads) |

### The scheduler (DB 18)

The scheduler turns the forecasts and the tracker into physical changes (decisions 39 and 168 to 175). `Scheduler` (`crates/crossdb-table/src/schedule.rs`) plans due jobs and runs each step in a system transaction of its own. `Scheduler::start` runs it on a thread named `crossdb-scheduler`.

**Jobs.**

- **Pre-split.** An uncompressed leaf whose `(room − net-bytes error) / forecast net bytes` is under `presplit_periods` (default 2) is split at its byte midpoint, as an insert would split it (`Btree::presplit`).
- **Change-buffer merge.** A compressed leaf whose free delta bytes divided by `(forecast inserts + deletes) × mean entry bytes` is under `merge_periods` (default 2) is merged (`Btree::merge_deltas`). Its entries, with the deltas applied, are compressed again into the same page with 1/8 kept free. When they no longer fit one leaf, it is expanded and the leaves that makes are compressed again as a run.
- **Cold-leaf sweep.** Each step looks at `sweep_leaves` leaves (default 64) of one tree, from where the last step stopped (`Btree::leaves_from`). It compresses the first run of at least two uncompressed, non-empty leaves that the forecasts do not hold, up to `compress_run` leaves (default 8). The sweep moves on tree by tree, in object-directory order.
- **CSR rebuild.** A region of an adjacency index added with `add_adjacency` is rebuilt when its delta entries reach `csr_delta_ratio` (default 0.125) of the neighbours its CSR pages hold, and at least `csr_delta_min` (default 64) (decision 239; `Adjacency::regions_due`). A region is one CSR page's sources, or the sources between two pages, which hold no neighbours and so are due at the floor. The step runs `Adjacency::rebuild_range`, emits `graph.csr_rebuilt`, and is journaled with reason `csr-delta` and nothing to undo (the pages hold the same edges). `Scheduler::with_telemetry` also counts `crossdb.graph.csr_rebuilds` and `crossdb.graph.csr_delta_merged`.
- **Re-placement.** The record with the highest tracker drift of at least `drift` (default 0.5), seen at least `drift_reads` times (default 8), starts a region of a placement group added with `add_group`. At most one runs per wake. The tracker then forgets the region's records and leaves (`Tracker::forget`).

**Order.** Each job's urgency is in periods, and the lowest runs first. The sweep, CSR rebuilds and re-placement have a fixed low priority. Ties go to the kind (pre-split, merge, CSR rebuild, re-place, sweep), then the page (for a CSR rebuild, the region's first source).

**Wakeups.** The thread waits on the forecaster (`Forecaster::wait_period`). It wakes at each period's end, or after `idle_timer` (default 10 seconds) with none.

**Budget.** A token bucket (`TokenBucket`) holds seconds of work. It refills at `cpu_share` (default 0.10) of the monotonic time passed, up to `burst` (default 100 ms). Each step's monotonic elapsed time is charged against it. Rust's standard library has no per-thread CPU-time clock, so a step's elapsed time stands in for its CPU time. That is an upper bound when the step does not wait.

**The writer.** A step begins an ordinary write transaction, so it waits its turn in the writer queue, and a user writer waits behind at most the one step running. A step's transaction is `WriteTxn::uncounted`: its writes and commit do not reach the forecaster, so the scheduler's own work ends no period. A step that fails, for example on a busy writer, is skipped and counted in `failures`.

| Piece | Where |
| -- | -- |
| Leaf jobs | `crates/crossdb-access/src/tree.rs` (`presplit`, `merge_deltas`, `leaves_from`, `leaf_info`, `fill_limit`) |
| Plan, steps, bucket, thread | `crates/crossdb-table/src/schedule.rs` |
| Uncounted transactions, period waits | `crates/crossdb-txn/src/engine.rs` (`WriteTxn::uncounted`); `crates/crossdb-table/src/forecast.rs` (`wait_period`, `wake`) |
| Tests | `crates/crossdb-table/src/schedule.rs` (the bucket's refill, debt and cap); `crates/crossdb-table/tests/schedule.rs` (a pre-split, a merge, the sweep skipping forecast leaves, an empty bucket, a re-placement and its forgetting, the thread's idle wakeup and stop) |

### The decision journal (DB 18)

Every change the scheduler makes is journaled and can be undone, as rule 16 asks (decisions 40 and 176 to 180). `Journal` (`crates/crossdb-table/src/journal.rs`) is a ring of the last `capacity` entries (default 4,096) held in memory by the `Scheduler`. IDs count up from 1 and are never reused; when the ring is full, the oldest entry drops out.

**Entries.** A step that changed something records an entry; a step that changed nothing records none. Each entry holds its ID, its kind (`presplit`, `merge_deltas`, `compress`, `replace`, `undo` or `switch`), the pages it changed, the records it moved, a reason code, the job's urgency, the rate that made it due and that rate's error, its commit LSN, the entry an undo reverses, and the entry's inverse. Each entry is emitted as a `crossdb.decisions` event (`Event::Decision`, `crates/crossdb-sys/src/events.rs`) through the storage's event sink.

**Undo.** `Scheduler::undo(id)` runs the entry's inverse in a system transaction of its own (`WriteTxn::uncounted`), records an `undo` entry naming it, and marks it undone.

| Kind | Inverse |
| -- | -- |
| Pre-split | Merge the leaf with its right sibling (`Btree::merge_with_right`): both under the same parent, both uncompressed, and the two fit in one leaf. |
| Compress | Expand each leaf the step compressed (`Btree::expand_leaf`). |
| Change-buffer merge | Nothing: the merge keeps the same entries in the same page. |
| Re-place | Put each record back at its old coordinate (`CoAccessTree::restore`): the records must all still exist, hold their range alone, and their old coordinates must fit between the range's neighbours. Leaves are packed at 90% fill. |

The outcome is `Undone`, `NothingToUndo`, `AlreadyUndone`, `NoLongerApplies` (the layout has changed since, so nothing was changed) or `NotUndoable` (the entry has left the ring, or is an undo or a switch).

**The switch.** `EngineOptions::scheduler` (default true) sets whether a scheduler starts switched on. `Scheduler::set_enabled` switches it off or on at run time and journals the change. While it is off, `run_due` plans and runs nothing.

| Piece | Where |
| -- | -- |
| Ring, entries, event | `crates/crossdb-table/src/journal.rs` |
| Journaling, undo, switch | `crates/crossdb-table/src/schedule.rs` (`run`, `undo`, `set_enabled`) |
| Inverses | `crates/crossdb-access/src/tree.rs` (`merge_with_right`, `expand_leaf`); `crates/crossdb-access/src/coaccess.rs` (`restore`) |
| Tests | `crates/crossdb-table/src/journal.rs` (IDs and the ring); `crates/crossdb-table/tests/journal.rs` (a pre-split journaled, emitted and merged back; a sweep step expanded; a merge with nothing to undo; a re-placement restored; the switch; an entry gone from the ring) |

### The memory cap and fallback splits (DB 18)

**The cap.** The predictive tree's extra structures may take at most `EngineOptions::extra_cap` (default 0.25) times the data size (decisions 15 and 181 to 187). `Scheduler::usage` measures both:

- **Data size:** every allocated table and index page. It is the sum of the `ALLOC` pages' allocated counts times the page size (`crossdb_access::allocated`), minus the `ALLOC` pages themselves, the Locator's pages and the anchor. Only classes 12 to 16 are read, the classes pages are allocated from today.
- **Extra structures:** the Locator's pages (`crossdb_access::locator_bytes`, found by walking the Locator from the anchor), change-buffer bytes, and the `memory_bytes` of the tracker, the forecasts and the decision journal.
- **Change-buffer bytes** come from the cold sweep. As it passes a tree's leaves, it adds up each compressed leaf's delta bytes (`LeafInfo::deltas`). At the end of each pass it keeps the tree's total, so the figure is at most one full pass old.

`Scheduler::check_cap` runs at every wake, before planning. If usage is over the cap:

1. The tracker ages at once (`Tracker::age`).
2. If usage is still over, the tracker halves its capacity, keeping its most frequent pairs and records (`Tracker::shrink`).
3. Re-placement waits until a check finds usage under the cap. Pre-splits, merges and the sweep keep running.

Under the cap, the tracker's capacity doubles back towards its option (`Tracker::grow`). `Scheduler::with_telemetry` reports the gauges `crossdb.place.data_bytes`, `crossdb.place.extra_bytes`, `crossdb.place.over_cap` and `crossdb.place.fallbacks_per_million`.

**Fallback splits.** Every leaf split under a write is noted in the transaction's write counts (`Write::Split`). Writes inside scheduler steps are not counted. The scheduler shares its switch with the forecaster (`Forecaster::attach`). While the switch is on, each committed transaction's writes are counted, and each leaf that split is a fallback: a split the forecasts did not pre-empt. Each fallback emits a `btree.split_fallback` event (`Event::BtreeSplitFallback`) with the leaf, its tree, its split count, whether the leaf was forecast, and the engine-wide rate in fallbacks per million counted writes (`Forecaster::fallbacks_per_million`).

| Piece | Where |
| -- | -- |
| Page accounting | `crates/crossdb-access/src/usage.rs` |
| Usage, cap check, gauges | `crates/crossdb-table/src/schedule.rs` (`usage`, `check_cap`, `with_telemetry`) |
| Tracker cut back | `crates/crossdb-table/src/track.rs` (`age`, `shrink`, `grow`) |
| Fallback counting | `crates/crossdb-access/src/tree.rs` (`split`); `crates/crossdb-table/src/forecast.rs` (`attach`, `fallbacks_per_million`) |
| Tests | `crates/crossdb-table/tests/cap.rs` (usage, the cut back and re-placement waiting, growing back, change-buffer bytes, fallback events on and off) |

### Property graphs (DB 18)

A property graph's edge tables each get two adjacency indexes, out (source node to destination node) and in (destination to source), in `CSR` pages plus a delta (wiki CrossDB-Storage-Format, "CSR pages"; decisions 49, 56, 57 and 232 to 234). `Graph` (`crates/crossdb-table/src/graph.rs`) keeps them in step with the edge tables.

- **Endpoints.** An `EdgeSpec` names the edge table and its two `Endpoint`s: the node table, and the edge table's columns that hold the node's primary key, in key order, with the same types. An index entry is (node UID, (other node UID, edge UID)). A row keeps its UID for life, so node updates do not touch the indexes.
- **Create and drop** (decision 234). `Graph::create` resolves every edge the tables already hold, then creates the indexes (four objects per edge table, kinds 5 and 6) and packs the edges into CSR pages, in the writer's transaction. `Graph::drop` frees every page and removes the objects; the tables stay. `Graph::open` takes the object IDs (`AdjacencyIds`).
- **Edge writes.** `insert_edge`, `update_edge` and `delete_edge` change the edge table and both indexes in one transaction. An update that changes an endpoint moves the edge in both indexes.
- **Refusals** (decisions 237 and 238). An endpoint holding a NULL is refused with `NotNullViolation`, and one naming no node with `ForeignKeyViolation`, as is `delete_node` or a primary-key change through `update_node` while an edge names the node. Every check runs before the first change.
- **Reads.** `expand` returns a node's neighbours through one edge table in one direction, delta merged, as the transaction sees them. `expand_rows` returns each edge row with the node at its other end. `with_telemetry` counts `crossdb.graph.expands`, `crossdb.graph.neighbours` and `crossdb.graph.edge_writes`.
- **Rebuilds.** Later writes go to the delta, and the scheduler rebuilds regions whose delta has grown (above). `Graph::rebuild` rebuilds one edge table's indexes whole.

Tests: `crates/crossdb-access/tests/adjacency.rs` (the index itself) and `crates/crossdb-table/tests/graph.rs` (building from existing edges and refusing dangling ones, edge writes and refusals, reopening after a restart and a rollback, the scheduler's rebuild at the floor and at 1/8, a random workload against a model, dropping).

#### Graph `MATCH` execution (DB 18)

The executor runs every graph pattern the binder accepts, and the IR's `Expand` and `PathSearch` (decisions 235 and 240 to 249). Nothing in a graph `MATCH` is `CQ-EXEC-0003` any more.

| Part | Where | What it does |
| -- | -- | -- |
| Graph definitions | `crates/crossdb-opt/src/build.rs` (`keep_graph`), `crates/crossdb-opt/src/plan.rs` (`PlanGraph`) | The planner copies each graph a plan reads, with its catalog graph ID (`Catalog::graph_id`), into the plan (decision 245). Each `ElementScan` also records its path pattern, whether it reads the path's first element, and whether the path is read from its last element. |
| Elements | `crates/crossdb-exec/src/graph/mod.rs` (`PlanGraphs`) | A `NODE` or `EDGE` value is (graph ID, element table ID, `row-key/1` bytes of its key), the element table ID being its position in the graph, vertex tables first (decision 243). `PlanGraphs` turns values into rows and back through key reads, caches the rows it has read, and is the evaluator's `GraphInfo`, so `member(#v, 'p')` reads a property. |
| Adjacency | `crates/crossdb-exec/src/source.rs` (`TableSource::adjacency`, `TableSource::rows`) | A table source gives an edge table's (other node, edge) pairs for a node in one direction, sorted (decision 242), and rows by row ID (decision 244). A source with no adjacency returns `None`, and the search reads the endpoint columns instead. `MemTable` keeps both maps as edges are written; `MemTables::add_graph` sets them up. |
| Automaton | `crates/crossdb-exec/src/graph/nfa.rs` | Compiles a path pattern into node checks, edge steps and markers (decision 241). Quantifiers keep a counter (`Enter`, `Iter`, `Next`, `Leave`) rather than being unrolled; parenthesized paths are between `Open` and `Close`; multiset alternatives leave a `Mark`. Compiled reversed, it reads the pattern from its last element. |
| Search | `crates/crossdb-exec/src/graph/search.rs` | Breadth-first by path length from each start node, so matches come shortest first. The path pattern's mode, DIFFERENT EDGES and each open parenthesized path's mode prune as the path grows. An iteration of an unbounded quantifier that moved along no edge may not repeat past the minimum. Matches with the same path, named bindings and multiset alternatives are one match; then the selection keeps, per pair of end nodes, what the prefix asks for. |
| Walk limit | same file (`Limit`, `Key`) | With no mode that prunes (`REPEATABLE ELEMENTS`, `WALK`) and a selective prefix, walks may repeat without end. The search then keeps, per walk state that decides what can follow (automaton state, node, counters capped at an unbounded quantifier's minimum, singleton bindings, open parentheses' bindings and restrictive scopes, multiset alternatives), only as many walks as the selection can use: `k` for `ANY k` and `SHORTEST k`, the first length for `ALL SHORTEST`, the first `k` lengths for `SHORTEST k GROUPS`. |
| Graph patterns | `crates/crossdb-exec/src/graph/run.rs` (`MatchPlan`) | Per input row: each path pattern's matches, made distinct, selected by its prefix and then by `KEEP`; the join of the path patterns, where a shared singleton variable binds one element and, under DIFFERENT EDGES, no edge is in two of them; then the graph pattern's `WHERE` (decision 248). A filter that names another path pattern's variables waits for the join. `OPTIONAL` gives the input row with NULLs when nothing matches. |
| Operators | `crates/crossdb-exec/src/exec/graph.rs` | `Match`: the start nodes are what each path pattern's start scans read, with their seeks evaluated against the input row (an edge scan gives both ends); a variable of the input binds the element the input row holds. Output: the input's columns, each element variable (a group variable as an array of its bindings), each path variable as a `PATH`. `Expand` follows one edge; `PathSearch` runs a fixed automaton. A NULL or negative path count is `CQ-RUN-0022` (decision 249). |

Two binder rules came with it (crossdb-bind): an unbounded quantifier outside a selective or restrictive path pattern is `CQ-GRAPH-0009` (decision 246), and inside a quantifier an element's or parenthesized path's `WHERE` sees the iteration's variables as single elements. A variable that repeats one of the input's now refers to the input's column, as the IR text format says.

Tests: `crates/crossdb-exec/tests/graph.rs` (each direction, filters, bounded and unbounded quantifiers, every path mode, every selective prefix with and without the walk limit, `KEEP`, union and multiset alternation, joined path patterns under both match modes, `OPTIONAL`, group variables, a reversed read, the same answers without an adjacency index, `Expand`, `PathSearch`, and `CQ-RUN-0022`), and the corpus file `match-03.cqc` (`CQ-GRAPH-0009`).

#### Graph writes (JAM-1057)

`ADD NODE`, `CONNECT`, `CHANGE`, `DISCONNECT` and `REMOVE NODE` run as the IR's `Insert`, `Update` and `Delete` on the mapped tables, which crossdb-lower builds (decision 25bj); JAM-1057 decision 25dn built the rest.

| Part | Where | What it does |
| -- | -- | -- |
| Graphs named by writes | `crates/crossdb-opt/src/build.rs` (`plan_limited`, `keep_graph`) | The plan also keeps a graph that only an `element('graph', 'table', k1, …)` call names, as `ADD NODE` does with no graph step before it. `PlanGraph::columns` holds each element table's column names. |
| `element` and `element_key` | `crates/crossdb-exec/src/eval/expr.rs` (`strict_call`), `crates/crossdb-exec/src/graph/mod.rs` (`GraphInfo for PlanGraphs`) | `element` encodes the key values as the element's `row-key/1` bytes, so a new node or edge is the same value a later `MATCH` reads. `element_key` decodes one key column back, or gives NULL for an element of another table; `CONNECT` and the join of `CHANGE`, `DISCONNECT` and `REMOVE NODE` use it. |
| Changed rows | `crates/crossdb-exec/src/exec.rs` (`set_affected`) | Each change node adds its rows, so a chain of graph writes, or a write on a label mapped by several tables, reports every row it changed as one change (decision 25t). |

Tests: `crates/crossdb-exec/tests/graph.rs` (`graph_writes_change_the_mapped_tables`, `a_chain_of_graph_writes_is_one_change`), `crates/crossdb-ffi/tests/unbuilt.rs` and the corpus case `gql-insert-set-remove-delete`.

### Stored documents (DB 18)

`DOCUMENT` and `JSON` columns are stored in `row-record/2` records (wiki CrossDB-Storage-Format, "row-record/2"; decisions 188, 191 and 194). A value that does not fit in its row is written once to a chain of `DOC` pages (`page-doc/1`) in the table's node size class (decisions 44, 189 and 192).

| Part | Where | What it does |
| -- | -- | -- |
| Records | `crates/crossdb-types/src/record.rs:63` (`encode_stored`), `:428` (`decode_stored`) | The encoder keeps every value inline when the record fits the longest record it is given. Otherwise it moves the largest top-level `DOCUMENT` or `JSON` value to overflow, one at a time, until the record fits (decision 194). The decoder reads each overflowed value through a callback, which checks its length and `crc32c/1`. |
| Chains | `crates/crossdb-access/src/doc.rs:15` (`write`), `:121` (`read`), `:132` (`free`) | Allocates and formats one page per chunk; every page is newly allocated and formatted (decision 193). Reading follows `next` and checks every link: page type, class, first page, sequence, full chunks and total length. Freeing clears each page's `ALLOC` bit. Every step is logged in the caller's transaction, so it commits and rolls back with it. |
| Tables | `crates/crossdb-table/src/stored.rs:16` (`max_record`), `:39` (`encode`), `:69` (`decode`), `:117` (`free`) | Gives the encoder the longest record the table's tree can hold after the entry's key and fixed bytes (for a placed table, the co-access entry's 8-byte coordinate and 16 fixed bytes). Reads chains on every get and scan, and refuses a chain outside the table's node class. |

An insert probes with no writer (the record names page 0) for its unique and size checks, then writes the chains. An update reads the old row's chains as it decodes it, checks the new row, then writes the new chains and frees the old ones. A delete frees the row's chains. A rolled-back write leaves no chain allocated and the old chain in place (`crates/crossdb-table/tests/documents.rs`). Recovery redoes `DOC` format and rewrite records and undoes a rewrite (`crates/crossdb-recovery/src/apply.rs`).

### Key-value tables (DB 18)

A table created `WITH (MODEL = KEY_VALUE)` (wiki CrossDB-CrossQL-Reference, "Key-value tables") is stored as one B+tree of leaf kind 7 and object kind 7 (wiki CrossDB-Storage-Format; decisions 236 and 251). An entry's key is the primary key's `row-key/1` bytes, and its value is the whole row's `row-record/2` body. There is no UID and no Locator entry. Documents that don't fit overflow to `DOC` chains, as in any table.

| Part | Where | What it does |
| -- | -- | -- |
| Leaf kind | `crates/crossdb-page/src/btree.rs:119` (`LeafKind::KeyValue`), `crates/crossdb-access/src/directory.rs` (`ObjectKind::KeyValue`) | Kind 7: a variable-length key and no fixed part. Golden file `key-value-leaf-4k.page`. |
| Storage | `crates/crossdb-table/src/kv.rs` (`KvTable`, `KvScan`) | `get`, `insert` (refuses a present key with `Unique`), `put` (inserts or replaces, and returns whether it replaced), `delete` and `scan` over a key range, forward or backward. A write checks the row (`NOT NULL`, types), probes its size before any chain is written, and frees the old row's chains on replace and delete. |
| DDL | `crates/crossdb-bind/src/binder/stmt.rs:834` (`table_options`), `:870` (`not_key_value`), `:883` (`check_key_value`) | Reads the table options and refuses what a key-value table can't have (decision 252): no primary key, a unique or business key beyond the primary key, an index, and vertex or edge use (`CQ-DDL-0010`); an unknown option or model, or a repeated option (`CQ-DDL-0011`). `ALTER TABLE` is checked again. |
| Catalog and IR | `crates/crossdb-catalog/src/object.rs` (`TableModel`), `crates/crossdb-ir/src/op.rs` (`CreateTable.model`) | The catalog records the model; the IR's `CreateTable` prints `model(key-value)` (golden file `ddl-17.cxir`). |

**Wide-column tables** (decisions 54 and 257 to 268) use the same storage: the key is (row key columns, qualifier, version `DESC`), so one (row key, qualifier)'s cells are contiguous, newest first. `KvTable::insert_cell` (`crates/crossdb-table/src/kv.rs`) inserts a cell and, with `MAX_VERSIONS`, deletes the oldest cells beyond that many in the same transaction; the executor's in-memory tables trim the same way (`crates/crossdb-exec/src/source.rs`, `MemTables::apply`). The binder checks the shape (`check_key_value`) and rewrites `|> VERSIONS n` as a `ROW_NUMBER()` window, a filter and a projection, under a `LIMIT` that raises `CQ-RUN-0016` for a negative count (`crates/crossdb-bind/src/binder/pipe.rs`, `versions`). Tests: `crates/crossdb-exec/tests/wide_column.rs`, `crates/crossdb-table/tests/kv.rs` and the corpus file `ddl-05.cqc`.

A get or a key range plans as the primary key's index seek or range (`crates/crossdb-exec/tests/key_value.rs`). Tests: `crates/crossdb-table/tests/kv.rs` (a random workload against a model through rollbacks and a crash, key ranges both ways, a collated key, `DOC` chains freed, row checks, kinds not confused) and the corpus file `ddl-04.cqc`. A put statement waits for Lane B's `UPSERT` (planned).

## Embedded mode: the C ABI (DB 27)

CrossDB runs inside a host process through one shared library built from `crates/crossdb-ffi`: `libcrossdb.so` on Linux and `crossdb.dll` on Windows. Its interface is `c-abi/1`, specified in full on [CrossDB-C-ABI](CrossDB-C-ABI). This section shows how the code is laid out.

- **One declaration, three outputs.** `crates/crossdb-ffi/abi/crossdb.abi` declares every constant, handle, struct and export. `testing/crossdb-abigen` generates the C header `include/crossdb.h`, the Rust `src/abi.rs` (with compile-time checks that each export's signature matches its declaration) and the C# `src/Crossdock.CrossDb.Native/CrossDbNative.g.cs`. `crossdb-abigen check` fails CI when a generated file is stale.
- **Exports** (`src/exports.rs`). Each export runs its body under `catch_unwind` (`guard`, `exports.rs:34`), because a panic that unwinds out of an `extern "C"` function aborts the process. A connection's calls go through `conn_call` (`exports.rs:211`), which applies the misuse flag (two threads on one handle get `CROSSDB_MISUSE`) and the poisoning rules: a panic in a connection's own code poisons only that connection, and a panic while holding the shared-code guard poisons the database (`handles.rs:179`). Draining calls (poll, wait and the reply calls) still work on a poisoned handle (decision 45).
- **Opening** (`crossdb_open`, `exports.rs:432`) checks the caller's ABI version, takes the DB 17a directory lock (a second opener gets `CROSSDB_IN_USE` with the holder's record in the error fields) and runs DB 17's recovery. Closing runs the shutdown checkpoint.
- **Two ways to run a statement.** `crossdb_execute` and `crossdb_fetch` run it on the calling thread. `crossdb_submit` hands it to the library's worker threads (`queue.rs:131`). Its completion goes to the connection's `CompletionQueue` (`queue.rs:47`), which the caller drains with `crossdb_poll`, after `crossdb_wait` or after its OS wait handle fires: an eventfd on Linux and an event on Windows (`crossdb-sys/src/signal.rs`).
- **Results** are columnar batches (`src/batch.rs`): a validity bitmask per column, fixed-width slots, variable-width data with offsets, node and edge tables for graph values, and value handles for values above `CROSSDB_INLINE_LIMIT`. `crossdb_value_text` gives any value's DB 23 canonical text.
- **Statements** are CrossQL, bound and planned by DB 36 and DB 46 against the database's in-memory catalog (`src/crossql.rs`), or the built-in commands (`src/command.rs`), which exercise every part of the ABI before CrossQL executes.
- **Metrics** (rule 8, `src/metrics.rs`) are process-wide relaxed atomics, which `crossdb_metrics` returns as one line.

**Conformance.** One set of cases, `testing/crossdb-crossql-corpus/golden/crossql-corpus/v2/abi-01.cqc`, runs through a C driver (`testing/crossdb-abi-conformance/driver/conformance.c`, compiled with GCC or MSVC under strict warnings) and through a C# driver (`src/Crossdock.CrossDb.Native/ConformanceDriver.cs`), each in both modes. The Rust crate `crossdb-abi-conformance` plans each driver's step script and compares its transcript. Lifecycle checks that a case can't express are in `crates/crossdb-ffi/tests/lifecycle.rs`. The visual demo is `demos/crossdb-ffi-demo`, with an interactive `shell`.

## CI

```
ci.yml  (every PR into main and every push to main, once per push; the three jobs below start together)
  .NET: secret scan -> restore, build, test, coverage
  ARCH  (uses arch.yml): gates, build, clippy, fmt, tests, fitness functions on Linux and Windows
  CrossDB  (uses crossdb.yml, a reusable workflow)
    CrossDB (ubuntu-latest)     ┐  each: fetch crossdb/data LFS files (cached) -> install pinned toolchain
    CrossDB (ubuntu-24.04-arm)  │        -> policy gates (rustc only) -> format gate -> build --locked
                                │        --all-features -> Unicode tables match the pinned data -> clippy (with and without
    CrossDB (windows-latest)    ┘           fault injection) -> fmt --check -> network storage (NFS or SMB
                                            loopback) -> tests + run summary -> SIMD differential tests
                                            (10^8 inputs) -> primitives demo -> demo against the share
                                            -> deterministic traces of the golden workloads (uploaded)
    CrossDB traces agree across OSes  (needs the three legs): every leg's traces equal the golden files
  Build and test  (needs: .NET, CrossDB, ARCH; the single required check)
    ".NET result", "CrossDB result", "ARCH result": fails unless each succeeded
crossdb-nightly.yml  (03:17 UTC daily and on demand; never on a push, JAM-1001)
  Miri on the crates that use unsafe (crossdb-prims, crossdb-sys), then again with SSE4.2 enabled
  report-failure: a failed scheduled run -> its Linear ticket ("DB nightly failed: CrossDB nightly")
crossdb-bench.yml  (04:17 UTC daily and on demand; never on a push, JAM-1001)
  plan:  the runners: Linux x86_64, Linux aarch64, Windows, and the self-hosted runner when
         the variable CROSSDB_BENCH_SELF_HOSTED is 'true'
  bench (one per runner): read bench-results -> crossdb-bench run --fio -> run summary -> upload the run file
         -> timing tests -> runtime demo (random reads against fio) -> fail on a regression or a failed gate
  store: Linear decisions -> accept records -> commit and push bench-results -> open or update tickets
  demo (manual runs only): record crossdb-bench-demo with TermRecord -> charts -> upload the artifact
  report-failure: a scheduled run that failed other than at a Verdict step -> its Linear ticket
                  ("DB nightly failed: CrossDB benchmarks")
crossdb-fuzz-nightly.yml  (02:41 UTC daily and on demand; never on a push, JAM-1001)
  one job per fuzz target, 10 minutes each, the corpus carried between nights in the Actions cache
  release-gate: crossdb-policy formats --release, which fails while a format's fuzz target is pending:JAM-N
                (not in report-failure's needs: it fails in Actions without filing a ticket each night)
  report-failure: a failed scheduled run -> its Linear ticket ("DB nightly failed: CrossDB fuzz nightly")
```

- **Pinned toolchain.** `rustup-init` 1.29.3 is downloaded from `static.rust-lang.org/rustup/archive/`, checked against its published SHA-256, and installs the version in `rust-toolchain.toml`. No third-party action and no unpinned installer script runs.
- **Gates before cargo.** CI compiles `crossdb-policy` with `rustc` alone and runs it before any cargo command. A cargo-built checker would come too late: cargo resolves, and would try to download, an external crate before building anything.
- **Warnings are errors:** `RUSTFLAGS=-D warnings`, `cargo clippy -- -D warnings`, and `cargo fmt --all --check`.
- **One required check.** "Build and test" `needs:` the .NET, CrossDB and ARCH jobs, which run in parallel (JAM-1001), so branch protection did not change. GitHub reports a job that is skipped (for example because a job it needs failed) as "Success", and that does not block a merge even for a required check ([GitHub docs](https://docs.github.com/en/actions/writing-workflows/choosing-when-your-workflow-runs/using-conditions-to-control-job-execution)). So "Build and test" runs `if: ${{ !cancelled() }}`, and fails if any of the three results is not `success`.
- **Test results and durations (rule 8).** `crossdb-testreport` runs `cargo test --workspace --locked`, streams the output, and writes a table per test binary (passed, failed, ignored, time) and the failed test names to the run summary. The full log is uploaded as the `crossdb-test-log-<os>` artifact. Stable Rust's test runner prints text only: its JSON output and `--report-time` need `-Z unstable-options` ([libtest](https://doc.rust-lang.org/rustc/tests/index.html)), so the tool reads the text.
- **Three legs.** x86_64 Linux (`ubuntu-latest`), aarch64 Linux (`ubuntu-24.04-arm`, added by DB 2) and x86_64 Windows (`windows-latest`): the targets `crossdb-sys` supports, each running every test natively.
- **Network storage on the runner.** Linux legs install `nfs-kernel-server` (a CrossDB test-only tool, CLAUDE.md rule 12), export a folder to `127.0.0.1` and mount it back over NFS; the Windows leg shares a folder with `New-SmbShare` and uses `\\localhost\crossdb`. `CROSSDB_REQUIRE_NETWORK_TESTS=1` makes `network_storage_is_refused` fail rather than skip if the share is missing. The leg then runs `crossdb-durability-demo` against it, so the refusal is in the log.
- **Miri (rule 15).** [Miri](https://github.com/rust-lang/miri) is the Rust project's undefined-behaviour detector. It runs nightly on a nightly toolchain pinned by date (`nightly-2026-12-06`), on the crates `crossdb-policy unsafe-crates` lists: `crossdb-prims` and `crossdb-sys` since DB 2, and `crossdb-prims-demo` since DB 4 (it retires raw pointers as a lock-free structure does). It runs twice: once as is, and once with `RUSTFLAGS="-C target-feature=+sse4.2"`, because Miri reports a CPU feature as present only when the code is compiled with it, and the hardware CRC32C path is only taken when SSE4.2 is present. Miri cannot call foreign functions, so tests that call the OS are compiled out (`#![cfg(not(miri))]`) or ignored (`#[cfg_attr(miri, ignore)]`) under it; the pure code (`AlignedBuf`, file-system classification, events, fault rules, CRC32C) is what it checks.
- **fio (DB 3).** Each nightly benchmark leg installs fio: the Ubuntu package on Linux (its version is logged), and on Windows the official fio 3.43 MSI from the axboe/fio GitHub release, checked against its SHA-256 before it is installed. The random-read gate moved to the nightly benchmarks in DB 9, run with the harness's statistics; a failure opens a ticket instead of blocking a pull request. The runtime demo, with its random reads against fio, followed it in JAM-1001: the per-PR check runs no benchmark.
- **Nightly benchmarks (DB 9).** `crossdb-bench.yml`, above. Only its `store` job may write to the repository, and only to the `bench-results` branch; the `LINEAR_API_KEY` secret is used there alone. If Linear fails, the results are still pushed and the job fails at its last step. Each leg then runs crossdb-bench's ignored tests alone (`--ignored --test-threads=1`): the harness's timing targets, the macro warm-up test, and the direct-I/O tests of the random-read driver, DB 3's random read and the paired gate. They need a quiet machine, so the per-PR tests skip them.
- **Cross-OS traces (DB 3).** Each leg runs `crossdb-runtime-demo traces --out` and uploads the traces it made as the `crossdb-traces-<os>` artifact. The job "CrossDB traces agree across OSes" downloads all three and compares every file with the committed golden file, byte for byte.
- **SIMD differential tests (DB 4).** Each leg runs `cargo test --release -p crossdb-prims --test differential -- --ignored`: 10^8 random inputs per kernel, element type and tier the runner has, each compared with the scalar tier. The counts, seeds and tiers go to the run summary. The normal test run checks a smaller sample on every tier. Then `crossdb-prims-demo` prints the runner's CPU features and the tier each kernel family uses, checks the shared vector file and runs the epoch-reclamation check.
- **Format gate (DB 10).** After the policy gates, each leg runs the rustc-built `crossdb-policy formats --github crossdb/`. On a pull request it first fetches the base commit (depth 1) and deepens the head by the PR's commit count, then passes `--base <base sha>`, so it compares with the base and reads the branch's commit trailers. Checkout stays at depth 1. On a push it runs the static checks only; the pull request is the merge gate.
- **Unicode data and tables (DB 24a).** Before anything else, each leg lists the Git LFS objects under `crossdb/data/`, restores them from the Actions cache (keyed by a SHA-256 of their object IDs), runs `git lfs pull --include="crossdb/data/**"` and fails if any file is still a pointer. Only that folder's LFS files are fetched; proof media are not. After the build, `cargo run -p crossdb-ucdgen -- check` fails if the committed tables differ from what the pinned data generates. The conformance tests run in the normal test step.
- **Reference oracles and sqllogictest (DB 6).** Before the tests, each leg restores the sqllogictest scripts from the Actions cache (keyed by the hash of their `SHA1SUMS`), runs `git lfs pull --include` for that folder only on a miss, and checks them with `sha1sum --check --strict`. It builds the pinned `sqlite3` (`crossdb-oracles sqlite`) and sets `CROSSDB_ORACLES_REQUIRED=1`, so a missing oracle, script or `openssl` fails the tests instead of skipping them. The two Linux legs install PostgreSQL 19.0 from apt.postgresql.org, pinned to one exact package per Ubuntu release (`19.0-2.pgdg24.04+1` on 24.04, `19.0-2.pgdg26.04+1` on 26.04; any other release fails), with the repository key checked by fingerprint, start it on 127.0.0.1:5439 with `trust` login, and set `CROSSDB_PG_REQUIRED=1`. After the tests, each leg runs `crossdb-md5`'s test past 2^32 bits against `openssl dgst -md5` in a release build.
- **Nightly fuzzing (DB 6).** `crossdb-fuzz-nightly.yml` lists the targets, then runs one job per target: `run <target> --seconds 600 --jobs $(nproc) --seed $GITHUB_RUN_ID` (the planted target expects its crash). Each night's corpus is saved to the Actions cache and restored the next night. A crash fails the job and uploads the saved input and the logs. A failed scheduled run also files "DB nightly failed: CrossDB fuzz nightly" in Linear, through the same `report-failure` job as DB 9's nightlies.
- **Error codes (DB 11).** Each leg runs `crossdb-errgen check`, with `--base <base sha>` on a pull request: the generated Rust, C# and wiki tables must equal what `crossdb/errors.txt` gives, and no code may be renamed, removed, reused or changed.
- **OTLP reference (DB 11).** Each Linux leg installs `protobuf-compiler` and clones opentelemetry-proto at tag v1.12.0 (both CrossDB test-only tools, rule 12), then runs `otlp_protoc` with `CROSSDB_REQUIRE_PROTOC=1`, so the test fails rather than skips if `protoc` is missing.
- **Gitleaks** already scans the full history, `crossdb/` included.

## Planned (not built yet)

Everything else that makes CrossDB a database: storage, transactions, the catalog, CrossQL, distribution, the server, and the .NET provider (DB 54). The ORM epic (JAM-956) replaces EF Core, so the EF Core provider (DB 55) was canceled. How DB 27's C ABI moves requests and completions between a caller and an engine core was measured by spike JAM-951. DB 27 built the proven design: a completion queue drained through poll and wait exports (rule 22, MVP first; see [Embedded mode: the C ABI](#embedded-mode-the-c-abi-db-27)). Shared-memory submission and completion rings with adaptive spin-then-park won the spike's local run, whose numbers are not verified; they are a post-MVP candidate, re-measured on GitHub and decided in the final-phase ticket JAM-997 (rule 20). The spike's test-only code is `testing/crossdb-ffi-spike` and `benchmarks/Crossdock.CrossDb.Transport.Spike` ([report](https://github.com/JesterXane/crossdock/blob/main/docs/spikes/ffi-async-transport.md)). The rest of rule 13's correctness machinery (deterministic simulation, the crash harness, TLA+ specs) arrives in DB 5, DB 7, DB 8 and DB 17; fuzzing is built (DB 6). The first format specifications (rule 14) are the test-only [probe journal](CrossDB-Probe-Journal-Format) (DB 2) and the [runtime trace](CrossDB-Runtime-Trace-Format) (DB 3); DB 10 added the format policy, the registry and its gate; the engine's own storage formats follow, from the page format (DB 13) on.
