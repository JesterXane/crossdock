# CrossDB Code Guide

_Last updated: 2026-12-07, after JAM-729 (DB 2)._

This page teaches the code in `crossdb/`, the Rust workspace of CrossDB, Crossdock's own database engine. It is written so you can read the code, change it by hand and explain it. It grows ticket by ticket: each DB ticket adds its chapter. For the design as built see [CrossDB Architecture](CrossDB-Architecture); to build and test, see [Setup and Run](Setup-and-Run#crossdb).

Paths are relative to `crossdb/` unless they start with `.github/` or `docs/`.

## Workspace overview

```
crossdb/
  Cargo.toml              workspace root (virtual manifest): members, [workspace.package]
  Cargo.lock              committed; only workspace crates
  rust-toolchain.toml     Rust 1.100.1 + clippy + rustfmt
  .cargo/config.toml      -D warnings for every build
  crates/crossdb-*        31 engine crates, each with a layer; crossdb-sys, crossdb-prims (CRC32C) and
                          crossdb-io are built (DB 2), the rest are empty shells
  testing/crossdb-*       6 test crates; crossdb-probe is built (DB 2), the rest are empty shells
  tools/crossdb-policy    the std-only, layering and unsafe gates (built)
  tools/crossdb-testreport  test results and durations for the CI run summary (built)
  demos/crossdb-gates-demo  the DB 1 visual demo (built)
  demos/crossdb-durability-demo  the DB 2 visual demo (built)
```

The engine crates not yet built are empty: each `src/lib.rs` is a doc comment and `#![forbid(unsafe_code)]`. The two interface binaries, `crossdb-server` and `crossdb-cli`, also have a `src/main.rs` with an empty `main`.

## DB 1: workspace, toolchain and CI

### 1. Code map and flow

#### Where to start reading

| Read | Why |
| -- | -- |
| `Cargo.toml` (workspace) | the members, the shared package keys, the layer rules in the header comment |
| `crates/crossdb-page/Cargo.toml` | what every crate manifest looks like: inherited keys and `[package.metadata.crossdb] layer` |
| `tools/crossdb-policy/src/lib.rs:29` | `check`: the entry point that loads the workspace and runs the three gates |
| `tools/crossdb-policy/src/workspace.rs:114` | `load`: reads the root manifest, expands members, reads each member, finds stray crates, reads `Cargo.lock` |
| `tools/crossdb-policy/src/stdonly.rs:16` | the std-only gate |
| `tools/crossdb-policy/src/layering.rs:49` | `Layer::may_depend_on`: the whole layering rule in one `match` |
| `tools/crossdb-policy/src/safety.rs:227` | `find_unsafe`: classifies each `unsafe` keyword |
| `tools/crossdb-policy/tests/gates.rs` | 25 tests: the real workspace passes, and each broken rule fails with its message |
| `.github/workflows/crossdb.yml` | the CI legs |
| `.github/workflows/ci.yml` | how "Build and test" needs CrossDB and fails if CrossDB did not succeed |

#### Flow 1: CI on a pull request

1. `ci.yml` starts two jobs. `crossdb` calls the reusable workflow `crossdb.yml`. `build-and-test` waits for it (`needs: crossdb`) and runs unless the run is cancelled.
2. Each CrossDB leg (Linux and Windows) installs the pinned toolchain: download `rustup-init` 1.29.3, `sha256sum --check`, install the channel read from `rust-toolchain.toml`.
3. **Policy gates** step: `rustc` compiles `tools/crossdb-policy/src/lib.rs` into an rlib, then `src/main.rs` against it, and runs `crossdb-policy check --github crossdb/`. Exit code 1 on any finding stops the leg before cargo runs.
4. `cargo build --workspace --all-targets --locked`, then clippy and `cargo fmt --check`.
5. **Test** step: `target/debug/crossdb-testreport run ... -- cargo test --workspace --locked` streams the output, appends the summary to `$GITHUB_STEP_SUMMARY`, writes the log, and returns cargo's exit code.
6. Back in `build-and-test`: the secret scan and the .NET build and tests run; the last step, **CrossDB result**, fails the required check unless `needs.crossdb.result == 'success'`.

#### Flow 2: one `crossdb-policy check`

1. `cli::run` (`src/cli.rs:16`) parses `--root` and `--github` and calls `crate::check`.
2. `workspace::load` (`src/workspace.rs:114`) parses `Cargo.toml` with the crate's own TOML reader (`src/toml.rs:101`), requires a virtual manifest, expands `members` (`folder` or `folder/*` only, `src/workspace.rs:260`), parses every member's manifest, reads its layer and collects its dependencies from every dependency table (`src/workspace.rs:342`), reports any `Cargo.toml` that is not a member (`src/workspace.rs:311`), and reads `Cargo.lock` and `.cargo/config.toml`.
3. `stdonly::check` (`src/stdonly.rs:16`) checks each dependency (`check_dependency`, line 60), the root's `[workspace.dependencies]`, `[patch]` and `[replace]` (`check_root`, line 104), every `Cargo.lock` package (`check_lock`, line 146) and `.cargo/config.toml` (line 189).
4. `layering::check` (`src/layering.rs:130`) resolves each path dependency to the member it points at (`target`, line 75) and asks `may_depend_on`.
5. `safety::check` (`src/safety.rs:461`) scans every `.rs` file of every member; a member with no `unsafe` must have `#![forbid(unsafe_code)]` in each crate root (`crate_roots`, line 391).
6. `cli::run` prints `FAIL [rule] file:line: message` per finding, the annotations if asked, and the OK or count line; exit code 0 or 1.

#### Flow 3: one `unsafe` keyword

`find_unsafe` (`src/safety.rs:227`) lexes the file (`lex`, line 64: comments, strings, raw strings, byte strings, character literals and lifetimes are skipped, so `"unsafe {"` in a string is never code). For each `unsafe` identifier it looks at the next tokens: `{` → block; `impl` → impl; `fn` → fn; `trait` → trait; `extern` then optional ABI string then `{` → extern block, or `fn` → fn; `(` right after `[` → attribute; anything else → unknown. `check_source` (line 312) then reads the comment lines directly above (`comments_above`, line 278, skipping attribute lines) and requires `// SAFETY:` or `/// # Safety`.

### 2. Designs and why

#### One workspace with a layer per crate

- **Problem:** a database engine of ~170 tickets must stay modular: lower layers (OS bindings, storage) must never call upper ones (query, server).
- **Design:** one crate per component, grouped in 8 ranked layers, declared in each crate's own manifest (`[package.metadata.crossdb]`).
- **Rejected:** only the platform layer now (each later ticket adds its crates): the layering test would check almost nothing until DB 13. One crate per layer: later splits are churn. A central `layers.toml`: a second file to keep in sync; a crate's layer sits best next to its name.
- **Trade-off:** 36 empty crates compile now (about 4 s for the whole workspace, measured locally on the first build) and appear in the test summary as binaries with no tests.

#### Same-layer dependencies are allowed

`tls` needs `crypto`; both are platform. Strictly-lower-only would force artificial layers. Cargo already rejects dependency cycles, so allowing equal ranks cannot create a cycle.

#### A std-only TOML reader that fails closed

- **Problem:** the gates read Cargo manifests and `Cargo.lock`, but rule 12 allows no `toml` crate.
- **Design:** `src/toml.rs` reads the TOML 1.0 subset Cargo files use and **errors on anything else** (dates, for example). An error is a finding, so a manifest the gate cannot read never passes.
- **Trade-off:** about 900 lines with tests, and a TOML feature a future manifest needs must be added to the reader first.

#### Gates before cargo, compiled with rustc alone

- **Problem:** if the checker were built by cargo, cargo would resolve the workspace first, and an external crate would mean a network fetch (or a `--locked` error) before the checker could say "rule 12".
- **Design:** `crossdb-policy` has no dependencies, so `rustc` compiles it directly (`.github/workflows/crossdb.yml`, "Policy gates" step).
- **The same code** also runs inside `cargo test` (`tests/gates.rs`), so a developer sees the gates locally.

#### A path dependency must point at a member

A `path` dependency to a folder outside the workspace (a vendored copy of a crate, for example) would bypass rule 12, so a path must resolve to a workspace member (`resolve_path`, `src/stdonly.rs:38`).

#### A source scan for `unsafe`, not a compiler pass

- **Design:** a small lexer and a token classifier, plus `#![forbid(unsafe_code)]` in every crate that has no `unsafe`.
- **Why `forbid`:** the compiler then guarantees "no unsafe" in every crate that does not opt out (at DB 1, 38 of 39 crates; since DB 2, all but `crossdb-prims` and `crossdb-sys`); `forbid` cannot be lowered by a later `allow` ([lint levels](https://doc.rust-lang.org/rustc/lints/levels.html)).
- **Rejected:** clippy's `undocumented_unsafe_blocks` alone: it is not run before cargo, and the approved rule also covers `# Safety` docs and the forbid requirement.
- **Limits, known:** the scan is lexical. It requires the comment on the lines directly above the line holding `unsafe` (a blank line breaks it); a multi-line attribute between the comment and the item ends the search, so that case fails (the safe direction); `unsafe` that exists only after macro expansion is not seen by the scan.

#### Unknown `unsafe` forms fail

Anything the classifier does not know (for example `unsafe static` in an extern block) fails with "extend crossdb-policy". New forms are added on purpose, with a test, instead of slipping through.

#### Required check unchanged

"Build and test" stays the only required check. Because GitHub reports a job skipped by a failed `needs:` as "Success" ([docs](https://docs.github.com/en/actions/writing-workflows/choosing-when-your-workflow-runs/using-conditions-to-control-job-execution)), the job runs `if: ${{ !cancelled() }}` and checks `needs.crossdb.result` in its last step.

#### A text-parsing test reporter

Stable libtest prints text; JSON and per-test times need `-Z unstable-options` ([libtest](https://doc.rust-lang.org/rustc/tests/index.html)). `crossdb-testreport` joins the child's stdout and stderr into one `std::io::pipe` (stable since 1.87, [docs](https://doc.rust-lang.org/std/io/fn.pipe.html)) so the "Running" lines and results keep their order, strips ANSI colour codes, and reads the `Running`, `Doc-tests`, `test ... FAILED`, `failures:` and `test result:` lines. Durations are per test binary.

### 3. Stack concepts

- **Crate and package.** "A crate is the smallest amount of code that the Rust compiler considers at a time"; a package is a bundle of one or more crates with a `Cargo.toml` that describes how to build them ([The Rust Book, ch. 7.1](https://doc.rust-lang.org/book/ch07-01-packages-and-crates.html)). A package is like a .NET project.
- **Workspace.** Packages built together with one `Cargo.lock` and one `target/` ([workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html)). A *virtual manifest* is a root `Cargo.toml` with `[workspace]` and no `[package]`. `[workspace.package]` holds keys members inherit with `key.workspace = true`.
- **Edition 2024 and resolver 3.** An edition is a set of language changes a crate opts into. Edition 2024 requires `unsafe extern` blocks and `#[unsafe(no_mangle)]`-style attributes, and warns on unsafe operations inside `unsafe fn` without an `unsafe` block ([unsafe extern](https://doc.rust-lang.org/edition-guide/rust-2024/unsafe-extern.html), [unsafe attributes](https://doc.rust-lang.org/edition-guide/rust-2024/unsafe-attributes.html), [unsafe_op_in_unsafe_fn](https://doc.rust-lang.org/edition-guide/rust-2024/unsafe-op-in-unsafe-fn.html)). Edition 2024 shipped in Rust 1.85.0 ([edition guide](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)). Resolver 3 is the default for edition 2024 and must be set explicitly in a virtual workspace ([resolver](https://doc.rust-lang.org/cargo/reference/resolver.html)).
- **`Cargo.lock` and `--locked`.** The lock file records the exact resolved packages; `--locked` makes Cargo fail if it would have to change it ([cargo build](https://doc.rust-lang.org/cargo/commands/cargo-build.html)).
- **rustup and `rust-toolchain.toml`.** rustup installs toolchains; the file pins one for a directory ([overrides](https://rust-lang.github.io/rustup/overrides.html)). `cargo +nightly-2026-12-06 ...` overrides it for one command.
- **`unsafe`.** Lets code do five things the compiler cannot check, such as dereferencing raw pointers and calling foreign functions ([The Rust Book, ch. 20.1](https://doc.rust-lang.org/book/ch20-01-unsafe-rust.html)). The programmer promises soundness; the `SAFETY:` comment is that promise in writing.
- **Miri.** An interpreter for Rust's mid-level IR that detects undefined behaviour such as out-of-bounds reads ([Miri](https://github.com/rust-lang/miri)). It needs a nightly toolchain with the `miri` and `rust-src` components.
- **Clippy and rustfmt.** Clippy is "a collection of lints to catch common mistakes" ([Clippy](https://doc.rust-lang.org/clippy/)); rustfmt formats code, and `--check` exits with an error if a file is not formatted ([rustfmt](https://github.com/rust-lang/rustfmt)).
- **GitHub Actions.** Reusable workflows (`on: workflow_call`, called with `uses:`; [docs](https://docs.github.com/en/actions/sharing-automations/reusing-workflows)); `$GITHUB_STEP_SUMMARY`, `$GITHUB_PATH` and `::error` annotations ([workflow commands](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands)); scheduled workflows run on the default branch's latest commit ([events](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows)).

### 4. Change it yourself

#### A. Add a crate

1. Create `crates/crossdb-foo/Cargo.toml` by copying an existing shell; set `name`, `description` and `layer`.
2. Create `src/lib.rs` with a doc comment and `#![forbid(unsafe_code)]`.
3. Run `cargo build` (it adds the crate to `Cargo.lock`; commit the lock file), then `cargo run -p crossdb-policy -- check` and `cargo test --workspace`.
4. Update `the_real_workspace_passes_every_gate` in `tools/crossdb-policy/tests/gates.rs` (it asserts the crate count: 41 since DB 2) and the tables on [CrossDB Architecture](CrossDB-Architecture).
- **Breaks if:** you forget the layer (`[layering] ... declares no layer`) or the forbid line (`[unsafe] ... must declare #![forbid(unsafe_code)]`).

#### B. Add a dependency between crates

Add `crossdb-prims = { path = "../crossdb-prims" }` under `[dependencies]` of the dependent crate. It passes if the target's layer is the same or lower. A version string (`= "1.0"`) fails the std-only gate.

#### C. Write the first `unsafe` in a crate (as DB 2 did in `crossdb-prims` and `crossdb-sys`)

1. Remove `#![forbid(unsafe_code)]` from that crate's roots.
2. Put `// SAFETY: <why this is sound>` on the line(s) directly above the block; give each `unsafe fn` a `/// # Safety` doc section.
3. Add tests that exercise the block; the nightly Miri run picks the crate up automatically (`crossdb-policy unsafe-crates`). Run it locally with `cargo +nightly-2026-12-06 miri test -p <crate>`.

#### D. Bump the Rust version

Change `channel` in `rust-toolchain.toml` and `rust-version` in the workspace `Cargo.toml`; run clippy (new lints may fire). CI reads the channel from the file. To bump rustup itself, change `RUSTUP_VERSION` and both SHA-256 values in `crossdb.yml` (and the Linux one in `crossdb-nightly.yml`) from `https://static.rust-lang.org/rustup/archive/<version>/<target>/rustup-init[.exe].sha256`.

#### E. Teach the scan a new `unsafe` form

Add the case in `find_unsafe` (`src/safety.rs:227`), the rule in `check_source`, and a line to `classifies_every_form` and to the table at the top of `safety.rs` and on [CrossDB Architecture](CrossDB-Architecture).

### 5. Explain it

#### 2-minute version

CrossDB is the database engine Crossdock will build from scratch in Rust, with no third-party code at all. Before writing any engine code, DB 1 built the guard rails. The code lives in one Cargo workspace with the Rust version pinned. It is split into 36 crates in 8 ranked layers, from OS bindings up to the server, and a lower layer may never depend on a higher one. A small tool, written with only the standard library, checks three rules on every pull request before cargo even runs: no external crates anywhere (not in a manifest, not in the lock file), no layer violations, and no `unsafe` code without a written `SAFETY:` justification. Its messages point at the exact file and line. CI builds and tests on Linux and Windows with warnings as errors, posts a test report to the run summary, and runs Miri, Rust's undefined-behaviour detector, every night on any crate that uses `unsafe`. The demo shows each rule catching a bad change.

#### 10-minute version

Add to the 2-minute version:

1. **Why gates first:** rules 12 and 15 only matter if a machine enforces them from the first line of engine code. Retrofitting a no-dependency rule after crates have crept in is much harder.
2. **Why before cargo:** cargo resolves dependencies before it builds; a checker built by cargo can't run before an external crate is fetched. Compiling the checker with `rustc` alone avoids that, and the checker has no dependencies, by its own rule.
3. **Why a hand-written TOML reader:** rule 12 again. It fails closed: anything it can't parse is a failure, never a pass.
4. **How layering is enforced:** each crate carries its layer in Cargo's tool metadata table; the check resolves each path dependency to the crate it points at and compares ranks. Test crates may use any layer; tools may never touch the engine; the engine may never touch tools or tests.
5. **How `unsafe` is policed:** a lexer skips comments and strings, finds each `unsafe` keyword, classifies its form, and demands the right justification. Crates without `unsafe` must `forbid` it, so the compiler enforces "none" and the scan only has to look at the few crates that opt out. Miri then checks those crates at runtime, nightly.
6. **The required-check trap:** GitHub treats a job skipped because its dependency failed as "Success", even for a required check. "Build and test" therefore always runs and fails itself if CrossDB failed.
7. **Observability:** stable Rust has no machine-readable test output, so a small tool parses the text and writes a Markdown table of results and durations per test binary to the run summary.

### 6. Q&A drill

1. **Why not use the `toml` crate or `cargo metadata`?** The `toml` crate is a crate, banned by rule 12. `cargo metadata` resolves dependencies first, which is what the gate must prevent; the gate also needs line numbers for its messages.
2. **Can a PR sneak in a crate through a `path` dependency?** No: a path must resolve to a workspace member, and every `Cargo.toml` under `crossdb/` must be a member, so vendored code would itself be a checked member.
3. **What if someone edits `Cargo.lock` only?** Any package with a `source`, or not a member, fails; and `--locked` fails if the lock disagrees with the manifests.
4. **Why allow same-layer dependencies?** Real components share a layer (TLS uses crypto). Cargo rejects cycles, so equal ranks cannot form one.
5. **How do you know the gates work?** `tests/gates.rs` breaks each rule in a scratch copy of the real workspace and asserts the exact finding (file, line, message); the gates demo shows the same in a recording.
6. **What does the `unsafe` scan miss?** It reads source text, so `unsafe` that exists only after macro expansion is not seen. A comment separated from the item by a multi-line attribute is a false failure, not a miss. Miri, not the scan, is what checks that justified `unsafe` is actually sound.
7. **Why is Miri nightly and not on every PR?** It needs a nightly toolchain and is far slower than native tests; the pinned date keeps it reproducible. At DB 1 no crate used `unsafe`, so it had nothing to run; since DB 2 it tests `crossdb-prims` and `crossdb-sys`.
8. **Why a pinned `rustup-init` with a checksum instead of `sh.rustup.rs`?** The script always serves the latest installer, so it is not pinned; the archive URL plus SHA-256 is, like Gitleaks in `ci.yml`.
9. **Why does Windows matter?** DB 2 and DB 3 will have Win32 and IOCP code paths; the Windows leg proves the workspace and tools work there (it already caught a CRLF bug in the test helper `Scratch::replace`).

### 7. Glossary

- **Cargo workspace:** a set of Rust packages built together with one lock file and one output folder.
- **Crate:** Rust's unit of compilation; a library or a binary.
- **Virtual manifest:** a workspace root `Cargo.toml` with no package of its own.
- **Layer:** a crate's rank in the engine design; dependencies may only point to the same rank or lower.
- **std-only:** depending on nothing but Rust's standard library (rule 12).
- **Registry:** a package index such as crates.io; a `source = "registry+..."` line in `Cargo.lock` marks a downloaded package.
- **Fail closed:** treat anything you cannot verify as a failure.
- **`unsafe` block:** code where the programmer, not the compiler, guarantees memory safety.
- **`SAFETY:` comment:** the written argument that an `unsafe` use is sound.
- **`# Safety` section:** the doc section that states what a caller of an `unsafe fn` must guarantee.
- **`forbid(unsafe_code)`:** a crate attribute that makes any `unsafe` a compile error that cannot be re-allowed.
- **Miri:** the Rust project's interpreter that detects undefined behaviour.
- **Undefined behaviour:** an operation the language gives no meaning to, such as reading past an allocation.
- **Clippy / rustfmt:** the Rust project's linter and formatter.
- **Reusable workflow:** a GitHub Actions workflow called from another with `uses:`.
- **Required check:** a status check branch protection demands before a merge.
- **Run summary:** the Markdown page of a workflow run, written through `$GITHUB_STEP_SUMMARY`.
- **libtest:** Rust's built-in test runner.

### 8. Exercises (with answers)

1. **Run the gates.** From `crossdb/`: `cargo run -p crossdb-policy -- check`. *Answer:* `crossdb-policy: OK. 41 crates and 74 Rust source files pass ...` (39 crates and 55 files at DB 1).
2. **Break the layering.** Add `crossdb-exec = { path = "../crossdb-exec" }` under `[dependencies]` in `crates/crossdb-page/Cargo.toml` and rerun. *Answer:* `FAIL [layering] crates/crossdb-page/Cargo.toml:<line>: crossdb-page (storage, layer 1) depends on crossdb-exec (query, layer 4) ...`, exit code 1. Revert.
3. **Make it legal.** Point `crossdb-exec` at `crossdb-page` instead (query depending on storage). *Answer:* the gates pass (but `cargo build` updates `Cargo.lock`; revert both).
4. **Add a crate from crates.io.** Add `serde = "1.0"` under `[dependencies]` in any crate. Then run the gate the way CI does, without cargo (`cargo run` would first try to resolve and download `serde`):
   ```
   rustc --edition 2024 --crate-type lib --crate-name crossdb_policy tools/crossdb-policy/src/lib.rs --out-dir target/policy
   rustc --edition 2024 --crate-type bin --crate-name crossdb_policy tools/crossdb-policy/src/main.rs --extern crossdb_policy=target/policy/libcrossdb_policy.rlib -o target/policy/crossdb-policy
   target/policy/crossdb-policy check
   ```
   *Answer:* `FAIL [std-only] ...: [dependencies] serde is not allowed: it is the registry version "1.0", which Cargo would download from crates.io. Rule 12 ...`. Revert.
5. **Unsafe without a reason.** In `crates/crossdb-page/src/lib.rs`, remove the forbid line and add `pub fn first(v: &[u8]) -> u8 { unsafe { *v.as_ptr() } }`. *Answer:* a `[unsafe]` finding saying the `unsafe` block has no `// SAFETY:` comment directly above it. Add the comment above the line: the gate passes, and `cargo run -p crossdb-policy -- unsafe-crates` prints `crossdb-page` along with `crossdb-prims` and `crossdb-sys`, the two crates that have used `unsafe` since DB 2.
6. **Watch a test fail.** In `demos/crossdb-gates-demo/tests/demo.rs`, change `"crossdb-page".to_string()` to another name and run `cargo test -p crossdb-gates-demo`. *Answer:* `the_justified_block_is_listed_for_miri` fails. Revert.
7. **See the report.** `cargo run -p crossdb-testreport -- run -- cargo test --workspace`. *Answer:* the output streams, then a Markdown table with one row per test binary that has tests.

## DB 2: platform layer, OS bindings and the durability self-test

DB 2 (JAM-729) built the bottom of the engine: the code that talks to the operating system (`crossdb-sys`), CRC32C (`crossdb-prims`), the durability self-test and flush-failure handling (`crossdb-io`), the test-only probe journal that proves recovery (`crossdb-probe`), and the demo (`crossdb-durability-demo`). The design as built is on [CrossDB Architecture](CrossDB-Architecture#the-platform-layer-db-2); the journal's bytes are on [CrossDB Probe Journal Format](CrossDB-Probe-Journal-Format).

### 1. Code map and flow

#### Where to start reading

| Read | For |
| -- | -- |
| `crates/crossdb-sys/src/lib.rs` | the public surface, the supported targets (`compile_error!` at line 31), and why flushes are never retried |
| `crates/crossdb-sys/src/file.rs` | `DirectFile` and `OpenOptions`: the safe API every layer above uses; `sync_dir` (line 182) |
| `crates/crossdb-sys/src/linux.rs`, `windows.rs` | the hand-written declarations (`unsafe extern` at `linux.rs:108`, `windows.rs:116` and `:206`), then the safe wrappers, then the "glue for `crate::file`" functions at the bottom |
| `crates/crossdb-sys/src/fault.rs` | the `FileIo` trait (line 156), `FaultyFile` (line 210) and the feature hook (`hook`, lines 334 to 347) |
| `crates/crossdb-sys/src/events.rs` | `Event` (line 114), its `key=value` form (`kv_line`, line 260) and the sinks |
| `crates/crossdb-io/src/selftest.rs` | the self-test: `run` (line 176), `probe` (line 192), `exercise` (line 239) |
| `crates/crossdb-io/src/storage.rs` | `Storage::open` (line 165), `flush_failed` (line 242), `DurableFile` (line 303) |
| `crates/crossdb-prims/src/crc32c.rs` | the dispatcher `append` (line 22), the software path (line 41), the SSE4.2 path (line 113) |
| `testing/crossdb-probe/src/lib.rs` | `Journal::append` (line 270) and `Journal::recover` (line 206) |
| `crates/crossdb-io/tests/storage.rs`, `testing/crossdb-probe/tests/recovery.rs` | the end-to-end proofs, including the two child-process abort tests |

#### Flow 1: opening a data directory

1. `Storage::open(dir, options, sink)` (`crates/crossdb-io/src/storage.rs:165`) checks that `dir` is a directory, then calls `selftest::run` (`selftest.rs:176`).
2. `probe` (`selftest.rs:192`) makes a random name (`.crossdb-selftest-<pid>-<16 hex digits>`), creates the file **buffered**, and asks `DirectFile::fs_info` for the file system. On Linux that is `fstatfs64`'s `f_type` (`linux.rs:259`); on Windows the file-system name, the final path (UNC or not) and the drive type (`windows.rs:579`). `fs_problems` (`selftest.rs:86`) turns network, volatile and FUSE storage into problems.
3. It reopens the probe with `direct(true)`. `exercise` (`selftest.rs:239`) determines the alignment (`determine_alignment`, line 137): the OS's answer if it gave one, verified by a real aligned write (line 167); otherwise the first of `TRIAL_ALIGNMENTS` (line 34) that works. `half_rejected` (line 125) tries a read at half the offset alignment.
4. It preallocates 16 pages, writes them one aligned page at a time from an `AlignedBuf`, calls `sync_data` and `sync_dir`, reads every page back with direct I/O and compares.
5. Back in `probe`, it deletes the file and flushes the directory again.
6. `Storage::open` emits the events (`emit_report`, `storage.rs:264`) and, if there were problems and the policy is `Refuse`, returns `OpenError::Refused` (line 179).

#### Flow 2: a flush that fails

1. Code above calls `DurableFile::sync_data` (`storage.rs:333`). It first checks the instance's health (`health`, line 309): a poisoned instance fails here, and emits `instance.poisoned`.
2. The wrapped file's `sync_data` runs. For a `DirectFile` (`file.rs:151`) that is the fault hook (`fault::hook`; a no-op function unless the `fault-injection` feature is on), then `os::sync_data`: `fdatasync` (`linux.rs:219`) or `FlushFileBuffers` (`windows.rs:625` and `:355`). Neither is retried, not even on `EINTR`.
3. On an error, `Storage::flush_failed` (`storage.rs:242`) emits `flush.failed`, then either calls `std::process::abort()` (server, line 254) or poisons the instance (embedded, line 257) and returns a `Poisoned` error.

#### Flow 3: one CRC32C

`crc32c(data)` calls `append(0, data)` (`crc32c.rs:22`), which tries `append_hardware`. On x86_64, `hardware::append` (line 103) checks `is_x86_feature_detected!("sse4.2")` and, if present, calls `append_sse42` (line 113), a function compiled with `#[target_feature(enable = "sse4.2")]` that feeds 8 bytes at a time to `_mm_crc32_u64`. If the CPU lacks the instruction, `append_software` (line 41) uses eight 256-entry tables built at compile time by a `const fn` (line 65) to fold 8 bytes per step.

#### Flow 4: recovery

`Journal::recover` (`testing/crossdb-probe/src/lib.rs:206`) checks the header, takes the newest valid marker of the two slots (line 224), checks every committed record, and cuts and flushes the tail (line 249). See the [format page](CrossDB-Probe-Journal-Format#protocol).

### 2. Designs and why

Every decision below was weighed with the user and approved on 2026-12-07; the options are in the proof of done for JAM-729.

#### Hand-written bindings, raw FFI private

- **Design:** each OS call is declared by hand in `linux.rs` or `windows.rs`; those modules are private, and the public API is safe types (`DirectFile`, `AlignedBuf`, `Mapping`, `sync_dir`, `random_bytes`).
- **Why:** rule 12 bans binding crates, and keeping `unsafe` in two files makes every `SAFETY:` argument local.
- **Rejected:** going through `std::fs::File` where it covers a call. `std` gives no `O_DIRECT`, no `statx`, no `FILE_STORAGE_INFO`, and no control of the Windows handle mode, so the platform would be split across two styles.
- **Linux:** glibc symbols (`open64`, `pread64`, ...), which `std` already links. **Windows:** `raw-dylib` linking, so the build needs no import libraries.

#### Linux constants by architecture

`O_DIRECT` and `O_DIRECTORY` differ between x86_64 (`0o40000`, `0o200000`) and aarch64 (`0o200000`, `0o40000`): arm64's `fcntl.h` defines its own values before including the generic header. `linux.rs:25` to `32` pick per `target_arch`. The test `a_misaligned_direct_transfer_is_rejected` proves on each CI leg that `O_DIRECT` really is in effect: a misaligned read must fail with `EINVAL`.

#### Alignment: ask, then verify

- **Design:** take the OS's answer (`statx` with `STATX_DIOALIGN`; `FILE_STORAGE_INFO` and the volume's alignment descriptor), then prove it with a real transfer; when the OS says nothing, try 512, 1024, 2048 and 4096 bytes.
- **Why:** an OS answer can be missing (older kernels, file systems that do not fill `STATX_DIOALIGN`) or wrong for a particular stack; a real transfer is the only proof.
- **On Windows:** offsets and sizes use `LogicalBytesPerSector`; buffer addresses use the larger of `PhysicalBytesPerSectorForAtomicity` and the descriptor's `BytesPerPhysicalSector`, because the [File Buffering](https://learn.microsoft.com/en-us/windows/win32/fileio/file-buffering) page says sizes and offsets must be sector multiples and buffer addresses should be physical-sector aligned.

#### Every open runs the self-test, and a failure refuses

- **Design:** `Storage::open` always runs it; `DurabilityPolicy::Refuse` is the default; `Warn` is an open option only.
- **Why:** storage can change under a data directory between runs (a remount, a move to a share). An environment variable or config file that silently disables the check is exactly the failure the check exists for.

#### Never retry a flush; abort or poison

- **Design:** `flush_failed` never calls the flush again. Server mode aborts; embedded mode poisons the instance until reopen.
- **Why:** after an `fsync` error, Linux may already have marked the dirty pages clean, so a retry can report success with the data gone ([fsync(2)](https://man7.org/linux/man-pages/man2/fsync.2.html); [PostgreSQL Fsync Errors](https://wiki.postgresql.org/wiki/Fsync_Errors)). Only recovery, from what is actually on disk, can say what survived.
- **Why two behaviours:** a server process can restart; a host application embedding the engine must not be killed by it.

#### A test-only journal to prove recovery

- **Design:** `crossdb-probe`, in the `test` layer, with its own format (rule 14) and golden files.
- **Why:** the real WAL comes later. Rule 13's gates apply to data the product stores; this crate never ships. The format is still specified, versioned and pinned by golden files, so the habit starts with the first format.

#### Two ways to inject faults

- **`FaultyFile`**, a wrapper around any `FileIo`: always compiled; unit tests use it.
- **The `fault-injection` feature**, a hook inside `DirectFile`'s real calls: reaches code that opens its own files (the self-test) and a child process that must abort. Without the feature the hook is an empty `#[inline(always)]` function (`fault.rs:345`).

#### Typed events and sinks

Events are an enum with fixed field names, not format strings, so DB 11's exporter (JAM-738) can map them without parsing text. The dotted names were approved by the user.

### 3. Stack concepts

- **FFI and `unsafe extern`.** An `extern` block declares functions implemented outside Rust; in edition 2024 the block itself must be written `unsafe extern`, because the declaration is a promise the compiler cannot check ([unsafe extern blocks](https://doc.rust-lang.org/edition-guide/rust-2024/unsafe-extern.html)). Calling a declared function is `unsafe`. `open` is variadic in C (`...`), and Rust can declare and call variadic foreign functions ([external blocks: variadic functions](https://doc.rust-lang.org/reference/items/external-blocks.html#variadic-functions)).
- **`raw-dylib`.** `#[link(name = "kernel32", kind = "raw-dylib")]` makes the compiler generate the import table itself instead of reading an import library ([dylib versus raw-dylib](https://doc.rust-lang.org/reference/items/external-blocks.html#dylib-versus-raw-dylib)).
- **`#[repr(C)]` and `offset_of!`.** `repr(C)` lays a struct out like C does ([type layout](https://doc.rust-lang.org/reference/type-layout.html#the-c-representation)); `std::mem::offset_of!` gives a field's byte offset ([docs](https://doc.rust-lang.org/std/mem/macro.offset_of.html)). The layout tests (`statx_has_the_uapi_layout`, `layouts_match_the_documented_structures`) assert sizes and offsets against the kernel and Win32 definitions.
- **I/O safety: `OwnedFd` and `OwnedHandle`.** Types that own a file descriptor or handle and close it on drop ([std::os::fd](https://doc.rust-lang.org/std/os/fd/index.html), [std::os::windows::io](https://doc.rust-lang.org/std/os/windows/io/index.html)). `from_raw_fd` is `unsafe` because the caller promises nobody else owns the descriptor.
- **`std::alloc`.** `Layout::from_size_align` describes size and alignment; `alloc_zeroed` and `dealloc` take and return memory under that layout ([std::alloc](https://doc.rust-lang.org/std/alloc/index.html)). `AlignedBuf` is a `Box<[u8]>` with a chosen alignment.
- **`Deref` and `Send`/`Sync`.** `AlignedBuf` and `Mapping` dereference to `[u8]`, so slices work on them; raw pointers are neither `Send` nor `Sync`, so the types implement both with `unsafe impl` and a written reason ([Send and Sync](https://doc.rust-lang.org/nomicon/send-and-sync.html)).
- **`#[target_feature]` and run-time detection.** A function compiled with `#[target_feature(enable = "sse4.2")]` may use those instructions; calling it from code without the feature is `unsafe`, and `is_x86_feature_detected!` / `is_aarch64_feature_detected!` check the CPU at run time ([the target_feature attribute](https://doc.rust-lang.org/reference/attributes/codegen.html#the-target_feature-attribute), [is_x86_feature_detected](https://doc.rust-lang.org/std/arch/macro.is_x86_feature_detected.html)).
- **`cfg` and `compile_error!`.** Conditional compilation selects the Linux or Windows module and the per-architecture constants; `compile_error!` stops a build for an unsupported target ([conditional compilation](https://doc.rust-lang.org/reference/conditional-compilation.html)).
- **Cargo features.** `[features] fault-injection = []` compiles extra code only when asked; Cargo unifies features across the packages it builds together, so a workspace-wide test build has the hook on ([features](https://doc.rust-lang.org/cargo/reference/features.html)). CI's "Clippy without fault injection" step builds the platform crates alone, with the feature off.
- **Direct I/O.** `O_DIRECT` asks Linux to transfer between the buffer and the device, bypassing the page cache, with alignment restrictions ([open(2)](https://man7.org/linux/man-pages/man2/open.2.html)); `FILE_FLAG_NO_BUFFERING` is the Windows counterpart ([File Buffering](https://learn.microsoft.com/en-us/windows/win32/fileio/file-buffering)).
- **`fdatasync`, `fsync` and directories.** `fdatasync` flushes the data and the metadata needed to read it back; `fsync` flushes all metadata too. Neither makes the directory entry durable: that needs an `fsync` on the directory ([fsync(2)](https://man7.org/linux/man-pages/man2/fsync.2.html)).
- **Overlapped I/O.** A Windows handle opened with `FILE_FLAG_OVERLAPPED` lets `ReadFile`/`WriteFile` return `ERROR_IO_PENDING`; `GetOverlappedResult` with `bWait = TRUE` waits for completion ([Synchronous and Asynchronous I/O](https://learn.microsoft.com/en-us/windows/win32/fileio/synchronous-and-asynchronous-i-o)). The `OVERLAPPED` also carries the file offset, on synchronous handles too, which is how positional I/O works on Windows.
- **`std::process::abort`.** Ends the process at once, without unwinding or running destructors ([docs](https://doc.rust-lang.org/std/process/fn.abort.html)). The Linux tests assert the child died of signal 6 (`SIGABRT`); on Windows the child's exit code in the tests was `0xC0000409`.
- **Miri's limit.** Miri cannot call foreign functions ("can't call foreign function"), so OS-calling tests are `#![cfg(not(miri))]` or `#[cfg_attr(miri, ignore)]`, and Miri checks the pure `unsafe`: `AlignedBuf`, the CRC32C paths, events and fault rules.

### 4. Change it yourself

#### A. Add an OS call

1. Declare it in the `unsafe extern` block of `linux.rs` and/or `windows.rs`, copying the prototype from the man page or learn.microsoft.com; extend the block's `// SAFETY:` comment if a new type mapping is involved.
2. Add a safe wrapper method on the module's `File` (or a free function), with a `// SAFETY:` comment directly above each `unsafe` block.
3. Expose it through `file.rs` (a `DirectFile` method calling `os::...`) and add a fault `Op` if it can fail in an interesting way.
4. Add an OS test in `crates/crossdb-sys/tests/os.rs`; check every target: `cargo clippy -p crossdb-sys --all-targets --target x86_64-unknown-linux-gnu`, the same with `aarch64-unknown-linux-gnu`, and natively.
- **Breaks if:** the `SAFETY:` comment is not directly above the line holding `unsafe` (`crossdb-policy check` fails; note that `cargo fmt` may move the `unsafe` to a new line, so check after formatting), or a constant differs by architecture and you declare one value.

#### B. Add a check to the self-test

1. Add a `StorageProblem` variant with a `code` and a `describe` text (`events.rs:37`).
2. Detect it in `probe` or `exercise` (`selftest.rs`), pushing the problem rather than returning early, so the report stays complete.
3. Test it in `crates/crossdb-io/tests/storage.rs`, using `fault::inject(...).under(&dir)` if it needs a failure.

#### C. Make another call never-retried

Follow `DurableFile::sync_data` (`storage.rs:333`): check health first, then `map_err(|e| self.storage.flush_failed(path, e))`.

#### D. Change the probe journal

Never change version 1's bytes. Write version 2 (a new `VERSION`, a reader that accepts both), keep `golden/v1/` and its test, and add `golden/v2/`. Update [the format page](CrossDB-Probe-Journal-Format) first (rule 14).

### 5. Explain it

#### 2-minute version

A database is only as durable as the storage under it. DB 2 is the layer of CrossDB that talks to the operating system, written by hand with no libraries, for Linux on Intel and Arm and for Windows. Every time a data directory opens, the engine tests the storage for real: it refuses network shares and memory-backed file systems, proves that direct I/O works and finds the alignment it needs, writes 16 pages of random data, flushes them, reads them back and compares. If anything fails, the directory does not open, unless the operator explicitly asks for a warning instead. When a flush fails later, the engine never retries it, because the OS may already have thrown the data away; a server stops, an embedded engine refuses every further call until it is reopened. A small checksummed journal, used only in tests, proves that after such a failure every acknowledged record survives and no half-written one does. CI tests all of it on Linux x86 and Arm and on Windows, including against real NFS and SMB shares created on the runner.

#### 10-minute version

Add to the 2-minute version:

1. **The bindings.** Fourteen Linux calls and seventeen Windows calls (sixteen in kernel32, `BCryptGenRandom` in bcrypt), declared by hand from the man pages and Win32 docs, in two private files; everything public is safe. Struct layouts are tested against the kernel and Windows definitions; values Microsoft does not print, like the storage IOCTL code, are tested against the running system.
2. **Why direct I/O and alignment matter:** the engine will manage its own cache; going through the OS cache would double-buffer and hide when data really reached the device. Direct I/O has alignment rules that vary by device and file system, so the engine asks the OS and then proves the answer.
3. **Network storage:** detected by the file-system magic number on Linux, and on Windows by the UNC path and the drive type, because an SMB share reports the server's own file system (NTFS).
4. **fsyncgate:** PostgreSQL learned in 2018 that retrying `fsync` after an error can lose data silently. CrossDB treats a flush error as final: abort or poison, then recover from disk.
5. **Recovery proof:** the probe journal flushes records, then flips between two checksummed commit markers. Recovery takes the newest valid marker and cuts everything after it. Tests inject a flush failure in the real call path, in-process (poison) and in a child process (abort), and check every acknowledged record is back.
6. **Observability:** every finding is a typed event with a stable `key=value` form.
7. **Safety:** `unsafe` lives in two crates; each use has a written `SAFETY:` argument; Miri checks the pure parts nightly, twice, once with SSE4.2 on so the hardware CRC path is interpreted too.

### 6. Q&A drill

1. **Why not use `std::fs::File` with `custom_flags(O_DIRECT)`?** That covers opening, but not `statx` alignment, `fstatfs`, `fallocate`, `FILE_STORAGE_INFO`, overlapped handles or the volume IOCTL. One hand-written layer keeps every OS detail, and every `SAFETY:` argument, in one place.
2. **What if the kernel is older than 6.1 (no `STATX_DIOALIGN`)?** `statx` returns without that bit in `stx_mask`, the hint has no values, and the self-test finds the alignment by trial (`source=trial`).
3. **Why is NFS refused, not just warned about?** Flush and locking semantics depend on the server and mount options; the engine cannot prove a flush reached stable storage. Warn mode exists for operators who accept that, and it emits an event on every open.
4. **How do you know `O_DIRECT` is really applied?** A misaligned read must fail with `EINVAL` (Linux) or `ERROR_INVALID_PARAMETER` (Windows); tests check this on every CI leg, and the self-test records `half_rejected`.
5. **Why does the self-test write 16 pages, not one?** More than one page exercises several aligned offsets and a multi-page flush. 16 pages of 4 KiB is 64 KiB, small enough to run on every open (each self-test took between 13 and 61 ms on the local NTFS disk in the two demo runs made for the JAM-729 proof; the `micros` field of `selftest.passed` reports it).
6. **Why abort a server instead of poisoning it?** A restart runs recovery from disk, which is the one state that can be trusted after a failed flush; a poisoned server would sit unable to serve until someone restarted it anyway.
7. **Can a retry ever be right?** Not for a flush whose error was reported: the dirty pages may already be gone. CrossDB's rule is that only recovery decides.
8. **How is the abort tested without killing the test runner?** The test re-runs its own test binary as a child process with an environment variable, the child aborts, and the parent checks the exit status and the `flush.failed action=abort` line on stderr, then recovers.
9. **What does Miri check here?** The `unsafe` that does not call the OS: `AlignedBuf`'s allocation and slices, the CRC paths (the second run with `+sse4.2` makes Miri interpret `_mm_crc32_u64`), events and fault rules. OS calls are tested natively instead.
10. **What if two tests inject faults at once?** Global rules are scoped with `Rule::under(dir)` to each test's own directory, and the guard removes the rule when it drops.

### 7. Glossary

- **Direct I/O:** reads and writes that bypass the OS page cache (`O_DIRECT`, `FILE_FLAG_NO_BUFFERING`).
- **Alignment:** the multiple that buffer addresses, file offsets and lengths must be for direct I/O.
- **Logical / physical sector:** the device's addressing unit / the unit it writes atomically.
- **`fdatasync` / `fsync` / `FlushFileBuffers`:** calls that make written data durable.
- **Directory fsync:** flushing a directory so that a created, renamed or deleted entry survives a crash.
- **Preallocation:** reserving disk blocks ahead of writes (`fallocate`, `FileAllocationInfo`).
- **UNC path:** a Windows network path, `\\server\share\...`; `\\?\UNC\...` in final-path form.
- **`f_type` magic:** the number `fstatfs` returns to identify a Linux file system.
- **tmpfs / ramfs:** Linux file systems held in memory.
- **FUSE:** file systems implemented by a user-space program.
- **Self-test:** the probe that runs on every open of a data directory.
- **Refuse / Warn:** the durability policies: do not open, or open and emit a warning event.
- **Server / Embedded mode:** a standalone process / the engine inside a host application.
- **Poisoned instance:** an embedded instance that refuses every call after a failed flush, until reopened.
- **Acknowledged record:** one whose append returned success; recovery must return it.
- **Torn write:** a write that reached disk only partly.
- **Generation:** the probe journal's commit counter; it alternates between two marker slots.
- **Golden file:** a stored file of a format version that every later reader must still read (rule 14).
- **CRC32C:** a 32-bit checksum with the Castagnoli polynomial, with CPU instructions on x86_64 and Arm.
- **Slicing-by-8:** a table-driven CRC method that folds 8 bytes per step with 8 lookup tables.
- **FFI:** foreign function interface, calling code written in another language.
- **`raw-dylib`:** linking a Windows DLL without an import library.
- **Overlapped I/O:** Windows asynchronous I/O on a handle opened with `FILE_FLAG_OVERLAPPED`.
- **Fault injection:** making chosen calls fail on purpose to test error handling.
- **Event sink:** where typed events go (`NoopSink`, `RecordingSink`, `WriterSink`).

### 8. Exercises (with answers)

1. **Run the demo.** From `crossdb/`: `cargo run -p crossdb-durability-demo`. *Answer:* part 1 ends `PASS: 16 pages of 4096 bytes written, flushed and read back identical in <n> ms` (4096 is the probe page on a disk whose alignment is 4096 or less); parts 3a and 3b end `no acknowledged record lost, no torn record kept`; the last line is `Every part behaved as expected.` Part 2 is skipped unless you pass `--network <dir>`.
2. **See your disk's alignment.** `cargo test -p crossdb-sys --test os the_build_directory -- --nocapture`. *Answer:* a line `fs=FsInfo { ... } hint=AlignmentHint { ... }`. On the Windows machine this guide was written on: NTFS, every value 512, `source: StorageInfo`. On Linux, `source: Statx` when the kernel and file system report `STATX_DIOALIGN`.
3. **Retry a flush and watch the proof fail.** In `crates/crossdb-io/src/storage.rs`, in `DurableFile::sync_data`, add `.or_else(|_| self.file.sync_data())` after `.sync_data()`, then run `cargo test -p crossdb-io`. *Answer:* `an_embedded_flush_failure_poisons_the_instance_until_reopened` fails: the fault fails only the second flush, so the retry "succeeds" and the instance is never poisoned. That is fsyncgate in miniature. Revert.
4. **Move the records and break the golden files.** In `testing/crossdb-probe/src/lib.rs`, change `RECORDS_START` from 192 to 256 and run `cargo test -p crossdb-probe`. *Answer:* `version_1_golden_files_recover_exactly` fails with `CommittedRecordDamaged { seq: 0, reason: "out of sequence" }`: the reader now looks for record 0 where version 1 put record 1. Golden files are what stop a format from drifting. Revert.
5. **Break a CRC vector.** In `crates/crossdb-prims/src/crc32c.rs`, change `0xE306_9283` to `0xE306_9284` and run `cargo test -p crossdb-prims`. *Answer:* the three vector tests fail on `"123456789"` (software, dispatcher, and hardware where present). Revert.
6. **Run Miri both ways.** `cargo +nightly-2026-12-06 miri test -p crossdb-prims`, then the same with `RUSTFLAGS="-C target-feature=+sse4.2"` on x86_64. *Answer:* 5 tests pass both times. The first run has no hardware path (`hardware_available()` is false under Miri), the second interprets the SSE4.2 instructions.
7. **Refuse a share on Windows.** If you can reach the administrative share of your own machine, run `cargo test -p crossdb-io --test storage network -- --nocapture` with `CROSSDB_TEST_NETWORK_DIR` set to a folder under `\\localhost\C$\...` (in PowerShell: `$env:CROSSDB_TEST_NETWORK_DIR = '\\localhost\C$\...'`). *Answer:* the test passes and prints `event=selftest.failed ... problems=network-file-system,...`, with `remote_signals="UNC path,DRIVE_REMOTE"` on `storage.detected`, while `fs_name=NTFS`.
