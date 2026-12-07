# CrossDB Architecture

_Last updated: 2026-12-07, after JAM-728 (DB 1)._

CrossDB is Crossdock's own multi-model database engine, written in Rust with the standard library only. **The engine is planned.** What exists today (DB 1) is the workspace it will be built in, the toolchain pin, the layered crate structure as empty shells, the build gates that keep it std-only, layered and honest about `unsafe`, and its CI. This page describes that as built, and marks everything else as planned.

For the code, see the [CrossDB Code Guide](CrossDB-Code-Guide). To build and test it, see [Setup and Run](Setup-and-Run#crossdb).

## Where it lives

`crossdb/` in the Crossdock repository, next to the .NET solution. It is a Cargo workspace: many crates built together, with one `Cargo.lock` and one `target/` output folder ([Cargo workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html)).

| Path | What it is |
| -- | -- |
| `crossdb/Cargo.toml` | The workspace root: a virtual manifest (no package of its own), `resolver = "3"`, members `crates/*`, `testing/*`, `tools/*`, `demos/*`, and the keys every member inherits (`[workspace.package]`: version, edition 2024, `rust-version`, licence file, `publish = false`). |
| `crossdb/rust-toolchain.toml` | Pins Rust **1.100.1** with the `clippy` and `rustfmt` components and the `minimal` profile, as `global.json` pins the .NET SDK. rustup reads it whenever a cargo or rustc command runs inside `crossdb/` ([rustup overrides](https://rust-lang.github.io/rustup/overrides.html)). |
| `crossdb/.cargo/config.toml` | `rustflags = ["-D", "warnings"]`: warnings are errors in every build, as `Directory.Build.props` makes them for .NET. |
| `crossdb/Cargo.lock` | Committed. It lists only the workspace's own crates. CI builds with `--locked`. |
| `crossdb/crates/` | The 31 engine crates. |
| `crossdb/testing/` | The 5 test crates. |
| `crossdb/tools/` | CI tools that never ship: `crossdb-policy` and `crossdb-testreport`. |
| `crossdb/demos/` | Demo programs for visual demos: `crossdb-gates-demo`. |

## Layers

Every crate declares its layer in its own `Cargo.toml`:

```toml
[package.metadata.crossdb]
layer = "storage"
```

Cargo ignores `package.metadata` and leaves it to tools ([the metadata table](https://doc.rust-lang.org/cargo/reference/manifest.html#the-metadata-table)); `crossdb-policy` reads it.

| Rank | Layer | Crates (all empty shells today) | Planned in |
| -- | -- | -- | -- |
| 0 | platform | `crossdb-sys`, `crossdb-rt`, `crossdb-prims`, `crossdb-io`, `crossdb-crypto`, `crossdb-tls`, `crossdb-compress`, `crossdb-unicode` | DB 2, DB 3, DB 4, DB 102, DB 53, DB 79, DB 24 |
| 1 | storage | `crossdb-buffer`, `crossdb-page`, `crossdb-wal`, `crossdb-recovery`, `crossdb-access` | DB 13 to DB 20 |
| 2 | transactions | `crossdb-txn`, `crossdb-lock`, `crossdb-mvcc` | DB 28, DB 30 |
| 3 | catalog | `crossdb-catalog` | DB 25 |
| 4 | query | `crossdb-crossql`, `crossdb-ir`, `crossdb-opt`, `crossdb-exec`, `crossdb-jit` | DB 35 to DB 43, DB 68, DB 167 |
| 5 | autonomy | `crossdb-tune` | DB 88 onwards |
| 6 | distribution | `crossdb-raft`, `crossdb-cluster`, `crossdb-dfs`, `crossdb-batch` | DB 115, DB 122, DB 127, DB 130 |
| 7 | interfaces | `crossdb-wire`, `crossdb-server` (binary), `crossdb-ffi`, `crossdb-cli` (binary) | DB 51, DB 52, DB 27, DB 137 |
| – | test | `crossdb-sim`, `crossdb-fuzz`, `crossdb-jepsen`, `crossdb-certify`, `crossdb-bench` | DB 5, DB 6, DB 8, DB 12, DB 9 |
| – | tool | `crossdb-policy`, `crossdb-testreport` | built (DB 1) |
| – | demo | `crossdb-gates-demo` | built (DB 1) |

The rules (`crossdb/tools/crossdb-policy/src/layering.rs`, `Layer::may_depend_on`):

- An **engine** crate may depend on crates in its **own layer or a lower one**, never a higher one, and never on test, tool or demo crates. Same-layer dependencies are allowed; Cargo itself rejects cycles.
- A **test** crate may depend on any engine crate and on other test crates.
- A **tool** crate may depend on other tools only, never on the engine.
- A **demo** crate may depend on anything.

This is the CrossDB counterpart of the .NET `ModuleBoundaryTests`; it does not replace it.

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

   A crate with no `unsafe` at all must declare `#![forbid(unsafe_code)]` in every crate root, so the compiler keeps it that way ([lint levels](https://doc.rust-lang.org/rustc/lints/levels.html)). Every crate does today.

The gates fail closed: a manifest the policy tool's TOML reader cannot fully parse, a `Cargo.toml` under `crossdb/` that is not a workspace member, or an unsupported `workspace.members` pattern is itself a finding.

## CI

```
ci.yml
  CrossDB  (uses crossdb.yml, a reusable workflow)
    CrossDB (ubuntu-latest)  ┐  each: install pinned toolchain -> policy gates (rustc only)
    CrossDB (windows-latest) ┘        -> build --locked -> clippy -> fmt --check -> tests + run summary
  Build and test  (needs: CrossDB; the single required check)
    secret scan -> .NET restore, build, test, coverage -> "CrossDB result": fails unless CrossDB succeeded
crossdb-nightly.yml  (03:17 UTC daily, on demand, and on pushes that change it or crossdb-policy)
  Miri on the crates that use unsafe (none yet)
```

- **Pinned toolchain.** `rustup-init` 1.29.3 is downloaded from `static.rust-lang.org/rustup/archive/`, checked against its published SHA-256, and installs the version in `rust-toolchain.toml`. No third-party action and no unpinned installer script runs.
- **Gates before cargo.** CI compiles `crossdb-policy` with `rustc` alone and runs it before any cargo command. A cargo-built checker would come too late: cargo resolves, and would try to download, an external crate before building anything.
- **Warnings are errors:** `RUSTFLAGS=-D warnings`, `cargo clippy -- -D warnings`, and `cargo fmt --all --check`.
- **One required check.** "Build and test" `needs:` the CrossDB job, so branch protection did not change. GitHub reports a job that is skipped (for example because a job it needs failed) as "Success", and that does not block a merge even for a required check ([GitHub docs](https://docs.github.com/en/actions/writing-workflows/choosing-when-your-workflow-runs/using-conditions-to-control-job-execution)). So "Build and test" runs `if: ${{ !cancelled() }}`, and its last step fails it if CrossDB's result is not `success`.
- **Test results and durations (rule 8).** `crossdb-testreport` runs `cargo test --workspace --locked`, streams the output, and writes a table per test binary (passed, failed, ignored, time) and the failed test names to the run summary. The full log is uploaded as the `crossdb-test-log-<os>` artifact. Stable Rust's test runner prints text only: its JSON output and `--report-time` need `-Z unstable-options` ([libtest](https://doc.rust-lang.org/rustc/tests/index.html)), so the tool reads the text.
- **Miri (rule 15).** [Miri](https://github.com/rust-lang/miri) is the Rust project's undefined-behaviour detector. It runs nightly on a nightly toolchain pinned by date (`nightly-2026-12-06`), on the crates `crossdb-policy unsafe-crates` lists. Today that list is empty, so the run says so and passes.
- **Gitleaks** already scans the full history, `crossdb/` included.

## Planned (not built yet)

Everything that makes CrossDB a database: the platform layer and the durability self-test (DB 2), the async runtime (DB 3), storage, transactions, the catalog, CrossQL, distribution, the server and the embedded C ABI, and the .NET ADO.NET and EF Core providers (DB 54, DB 55). The correctness machinery of rule 13 (deterministic simulation, fuzzing, the crash harness, TLA+ specs) arrives in DB 5 to DB 8 and DB 17. Format specifications (rule 14) start with DB 10.
