# CrossDB Code Guide

_Last updated: 2026-12-11, during JAM-744 (DB 17, recovery and checkpoints)._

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
                          crossdb-io are built (DB 2), crossdb-rt (the runtime) by DB 3, the rest of
                          crossdb-prims (hashes, SIMD, varints, bit packing, bitsets, arena, epochs) by
                          DB 4; crossdb-prims::format (file and page prefixes, epochs, counters) by
                          DB 10; crossdb-unicode (case, segmentation, collation names) by DB 24a,
                          normalization, collation and sort keys by DB 24;
                          the rest are empty shells
  testing/crossdb-*       11 test crates; crossdb-probe (DB 2), crossdb-bench (the random-read gate,
                          DB 3; the primitive benchmarks, DB 4; the header check, DB 10; the
                          harness, DB 9; the fuzz suite, DB 6), crossdb-bench-format (the result
                          files, DB 9), crossdb-golden (the golden-file harness, DB 10),
                          crossdb-unicode-tables (the table design prototypes, spike JAM-942),
                          crossdb-fuzz (the fuzzer, its targets and the property helper, DB 6),
                          crossdb-logic (TLP, NoREC, PQS, SQLite, PostgreSQL, sqllogictest, DB 6)
                          and crossdb-md5 (RFC 1321, DB 6) are built, the rest are empty shells
  formats.txt             the format registry (DB 10)
  data/                   pinned Unicode 18.0.0 and CLDR 49 files, checksums in data/README.md (DB 24a)
  vectors/hashes-v1.txt   the shared hash and varint vectors, written by .NET, read by Rust and .NET (DB 4)
  tools/crossdb-policy    the std-only, layering and unsafe gates, and the format gate (DB 10) (built)
  tools/crossdb-testreport  test results and durations for the CI run summary (built)
  tools/crossdb-ucdgen    generates crossdb-unicode's tables from data/, and checks them (DB 24a) (built)
  demos/crossdb-gates-demo  the DB 1 visual demo (built)
  demos/crossdb-durability-demo  the DB 2 visual demo (built)
  demos/crossdb-runtime-demo  the DB 3 visual demo (built)
  demos/crossdb-prims-demo  the DB 4 visual demo (built)
  demos/crossdb-format-demo  the DB 10 visual demo (built)
  demos/crossdb-unicode-demo  the DB 24a visual demo (built)
  demos/crossdb-bench-demo  the DB 9 visual demo (built)
  demos/crossdb-fuzz-demo  the DB 6 visual demo (built)
  demos/crossdb-lock-demo  the DB 17a visual demo (built)
  demos/crossdb-parse-demo  the DB 35 visual demo: four scenes and a REPL (built)
  demos/crossdb-bind-demo  the DB 36 visual demo: five scenes and a REPL (built)
  demos/crossdb-page-demo  the DB 13 visual demo (built)
  demos/crossdb-wal-demo  the DB 16 visual demo (built)
  demos/crossdb-recovery-demo  the DB 17 visual demo (built)
```

Outside the workspace, `benchmarks/crossdb-rivals/` (DB 4) times CrossDB against the approved rival libraries, and `benchmarks/crossdb-unicode-rivals/` (spike JAM-942) times the Unicode table designs against ICU4C and ICU4X (both test-only, never shipped).

The engine crates not yet built are empty: each `src/lib.rs` is a doc comment and `#![forbid(unsafe_code)]`. The two interface binaries, `crossdb-server` and `crossdb-cli`, also have a `src/main.rs` with an empty `main`.

## DB 1: workspace, toolchain and CI

### 1. Code map and flow

#### Where to start reading

| Read | Why |
| -- | -- |
| `Cargo.toml` (workspace) | the members, the shared package keys, the layer rules in the header comment |
| `crates/crossdb-buffer/Cargo.toml` | what every crate manifest looks like: inherited keys and `[package.metadata.crossdb] layer` |
| `tools/crossdb-policy/src/lib.rs:29` | `check`: the entry point that loads the workspace and runs the three gates |
| `tools/crossdb-policy/src/workspace.rs:114` | `load`: reads the root manifest, expands members, reads each member, finds stray crates, reads `Cargo.lock` |
| `tools/crossdb-policy/src/stdonly.rs:16` | the std-only gate |
| `tools/crossdb-policy/src/layering.rs:49` | `Layer::may_depend_on`: the whole layering rule in one `match` |
| `tools/crossdb-policy/src/safety.rs:227` | `find_unsafe`: classifies each `unsafe` keyword |
| `tools/crossdb-policy/tests/gates.rs` | 25 tests: the real workspace passes, and each broken rule fails with its message |
| `.github/workflows/crossdb.yml` | the CI legs |
| `.github/workflows/ci.yml` | how "Build and test" needs the .NET, CrossDB and ARCH jobs and fails unless each succeeded |

#### Flow 1: CI on a pull request

1. `ci.yml` starts three jobs at once: `dotnet`, `crossdb` (the reusable workflow `crossdb.yml`) and `arch` (`arch.yml`). Since JAM-1001 it runs on pull requests and on pushes to `main`, once per push. `build-and-test` waits for all three (`needs: [dotnet, crossdb, arch]`) and runs unless the run is cancelled.
2. Each CrossDB leg (Linux and Windows) installs the pinned toolchain: download `rustup-init` 1.29.3, `sha256sum --check`, install the channel read from `rust-toolchain.toml`.
3. **Policy gates** step: `rustc` compiles `tools/crossdb-policy/src/lib.rs` into an rlib, then `src/main.rs` against it, and runs `crossdb-policy check --github crossdb/`. Exit code 1 on any finding stops the leg before cargo runs.
4. `cargo build --workspace --all-targets --locked`, then clippy and `cargo fmt --check`.
5. **Test** step: `target/debug/crossdb-testreport run ... -- cargo test --workspace --locked` streams the output, appends the summary to `$GITHUB_STEP_SUMMARY`, writes the log, and returns cargo's exit code.
6. Meanwhile the `dotnet` job runs the secret scan and the .NET build and tests. Then `build-and-test` runs three short steps, **.NET result**, **CrossDB result** and **ARCH result**; each fails the required check unless its job's result is `success`.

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

Never change version 1's bytes. Write version 2 (a new `VERSION`, a reader that accepts both), keep `golden/probe-journal/v1/` and its test, and add `golden/probe-journal/v2/`. Update [the format page](CrossDB-Probe-Journal-Format) first (rule 14).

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

## DB 3: the async runtime (io_uring, IOCP, thread-per-core and deterministic simulation)

DB 3 (JAM-730) built `crates/crossdb-rt`, the runtime every later CrossDB layer runs on; the completion-I/O bindings it needs in `crates/crossdb-sys` (`uring/`, `iocp.rs`, `net/`, `thread.rs`, `iobuf.rs`); the seeded generator and the SPSC ring in `crates/crossdb-prims`; the random-read benchmark and fio gate in `testing/crossdb-bench`; and the demo in `demos/crossdb-runtime-demo`.

### 1. Code map and flow

#### Where to start reading

| Read | Why |
| -- | -- |
| `crates/crossdb-rt/src/lib.rs:48` | The `Runtime` trait: everything a CrossDB component may ask of a runtime. |
| `crates/crossdb-rt/src/sim/workloads.rs` | Two workloads written once against the trait and run on every runtime. The best "how do I use it" example. |
| `crates/crossdb-rt/src/real.rs:516` (`block_on`) and `:720` (`run`) | How the real runtime starts its cores and what each core does in a loop. |
| `crates/crossdb-rt/src/reactor/mod.rs:40` (`IoOp`) and `:150` (`trait Reactor`) | The boundary between the executor and the three reactors. |
| `crates/crossdb-rt/src/reactor/uring.rs`, `iocp.rs`, `fallback.rs` | One reactor each. |
| `crates/crossdb-rt/src/task.rs:30` (`WakeQueue`) | How a waker on another thread reaches a sleeping core. |
| `crates/crossdb-rt/src/sim/mod.rs:771` (`run_loop`) | The deterministic scheduler. |
| `crates/crossdb-rt/src/trace.rs` and [CrossDB Runtime Trace Format](CrossDB-Runtime-Trace-Format) | The record of a simulated run. |
| `crates/crossdb-rt/src/wheel.rs:157` (`insert`) and `:294` (`advance`) | The timing wheel. |

#### Flow 1: one `read_at` on the real runtime

1. A task calls `rt.read_at(&file, buf, offset)` (`real.rs`, the `Runtime` impl from `:1158`). It returns an `IoFuture` (`real.rs:993`) holding the `IoOp::Read`. Nothing is submitted yet.
2. The first poll (`real.rs:1011`) calls `CoreCtx::submit` (`real.rs:955`): it takes an operation id in the core's `OpTable`, records the task's waker, and passes the op to the reactor.
3. io_uring (`reactor/uring.rs:398`): the op becomes an SQE: `READ_FIXED` if the buffer came from the registered pool, plus the fixed-file index if the file is in the file table. The buffer is moved into the reactor's `tokens` map, so it stays alive until the kernel answers. IOCP (`reactor/iocp.rs:162`): an overlapped `ReadFile` on the port-associated handle. Fallback (`reactor/fallback.rs`): a job on the pool's queue; a worker thread runs a blocking read.
4. The core's loop (`real.rs:720`) eventually waits in the reactor. Completions come back as `IoCompletion { id, result, buf }`; `CoreCtx::complete` (`real.rs:962`) stores the result and buffer in the op slot and wakes the task.
5. The task is polled again; `IoFuture` takes `(result, buf)` out of the slot and returns them.

If the task drops the future before step 4 (`real.rs:1045`), the slot is marked abandoned and the reactor is asked to cancel (`ASYNC_CANCEL`, `CancelIoEx`, or the worker's cancel flag). The buffer is only released when the completion arrives.

#### Flow 2: a wake from another thread

A fallback worker finishes a read, or core 2 sends core 0 a message. The sender publishes the work (a ring entry, or a task id in core 0's inbox, `task.rs:47`), then calls `WakeQueue::notify` (`task.rs:55`): a `SeqCst` fence, then `parked.swap(false)`. If core 0 had marked itself parked (`task.rs:70`), the sender nudges it: writes its eventfd (io_uring keeps a read of it armed), posts a completion packet (IOCP), or `Thread::unpark` (fallback). Core 0, before blocking, set `parked`, fenced, and re-checked every source of work (`real.rs:750`ff). The two fences guarantee that at least one side sees the other: either core 0 sees the work, or the sender sees `parked` and nudges.

#### Flow 3: one step of the simulator

`SimRuntime::run` (`sim/mod.rs:666`) calls `run_loop` (`:771`), which repeats: if an event is due at the current virtual time (an I/O completion, a timer, a message), process it; else, if tasks are ready, draw an index in the ready list from the seeded generator (`:809`), poll that task, and charge a seeded poll cost; else jump virtual time to the next event; else, with live tasks and nothing pending, stop with `SimError::Deadlock` (`:825`). Every step is appended to the trace.

### 2. Designs and why

#### One trait, two runtimes (the seam)

*Problem:* DB 5's simulation testing must run the real engine code under a seeded scheduler. *Design:* engine code is generic over `R: Runtime`; `RealRuntime` and `SimRuntime` both implement it, and both are always compiled. *Rejected:* a Cargo feature that swaps the implementation (two builds, and a feature can be forgotten); a global runtime (cannot run two simulations side by side). *Trade-off:* engine code carries a type parameter.

#### Owned buffers in, buffers out

*Problem:* with completion-based I/O the kernel writes into the buffer after submission; if a caller lent a `&mut [u8]` and dropped the future, the kernel would write into freed memory. *Design:* every I/O method takes `Buf` by value and returns it with the result; a cancelled operation keeps its buffer in the reactor until the completion arrives. *Rejected:* borrowed buffers (unsound with cancellation) and copying through an internal buffer (an extra copy per I/O).

#### Thread-per-core, `!Send` tasks, messages between cores

*Problem:* shared run queues and work stealing need atomics and locks on every task switch, and move a task's data between CPU caches. *Design:* Seastar's shared-nothing model, which "runs one application thread per core, and depends on explicit message passing" ([seastar.io/shared-nothing](https://seastar.io/shared-nothing/)): one pinned thread per core, tasks that never move, and an SPSC ring per ordered pair of cores. *Trade-off:* an unbalanced load is not rebalanced automatically; work is placed by sending it to a core (`submit_to`).

#### The overflow queue and the overflow wake

A full ring would make a sender either block (a deadlock if two cores fill each other's rings) or drop a message. Instead, the sender keeps the message in a local overflow queue and flushes it when the ring has room (`Producer::has_room`). A receiver that drains a ring notifies the sender, and a parked core treats "my overflow can flush" as work (`real.rs`, `overflow_can_flush`). Without that, `many_messages_overflow_the_rings_and_all_arrive` hung: both cores parked with full overflow queues.

#### Three reactors behind one trait

io_uring and IOCP are both completion-based (submit, then collect results), so one `Reactor` trait fits both and the fallback. The probe picks at start-up and reports the result as events; a forced choice the OS lacks is an error, not a silent fallback.

#### Linked write-then-flush

A durable write is a write followed by a flush. On io_uring the two are one linked chain: "That next SQE will not be started before the previous request completes", and an error breaks the chain ([io_uring_enter(2)](https://man7.org/linux/man-pages/man2/io_uring_enter.2.html)). Windows has no linked operations and `FlushFileBuffers` takes no `OVERLAPPED` parameter ([FlushFileBuffers](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers)), so the IOCP reactor runs the flush on a helper thread after the write completes and posts the result to the port.

#### Registered buffers and files

`io_uring_register(2)` lets a ring pin buffers once, used with `IORING_OP_READ_FIXED`/`WRITE_FIXED`, and a file table that "may be sparse" (entries set to -1) ([io_uring_register(2)](https://man7.org/linux/man-pages/man2/io_uring_register.2.html)). Each core registers a pool (default 32 × 16 KiB) and a sparse table (1024 slots) and fills a slot on open. If the kernel refuses (for example a low locked-memory limit), the runtime emits `runtime.registration_skipped` and uses plain ops.

#### Overlapped handles for the Windows fallback

Found by the benchmark: the fallback read at 12k IOPS on Windows against 274k after the change. `CreateFileW` says that without `FILE_FLAG_OVERLAPPED` "I/O operations are serialized" ([CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)), so 32 workers sharing one synchronous handle read one at a time. `crossdb_sys`'s blocking calls on an overlapped handle wait on their own event, so every Windows reactor now opens files overlapped (`real.rs`, `open`).

#### A hierarchical timing wheel

A heap costs O(log n) per insert; a wheel costs O(1). Level *k* has 64 slots of 64^*k* ticks each. A timer goes in the level of the highest base-64 digit in which its deadline differs from the current tick, in the slot given by that digit, and is placed again (one level lower or due) when that slot comes round (`wheel.rs`, `place`), after Varghese and Lauck ([doi:10.1145/37499.37504](https://doi.org/10.1145/37499.37504)). With 1 ms ticks, 6 levels cover 64^6 ms (about 2.2 years); a later deadline is placed at the end of that range and placed again from there.

#### The simulator: an ordered event map and a seeded pick

`BTreeMap<(time, seq), Event>` gives "the earliest event, ties broken by insertion order" without a hash or pointer anywhere in the order, which is what makes the same seed produce the same run on every OS. Only two things are random, and both come from the one generator: which ready task runs, and how long each simulated operation takes.

#### Two trace forms

The binary trace (fixed 32-byte records with their own CRC32C) is the stored golden form; the text rendering is committed beside it so a reader can diff two runs with any text tool. The user chose both on 2026-12-07. The binary digest leaves the checksum fields out: a CRC over a block followed by its own CRC ends in a constant register value, so a whole-file CRC would only reflect the length (`trace.rs`, `a_whole_file_crc_would_only_see_the_length`).

### 3. Stack concepts

- **`Future`, `Poll` and `Waker`.** A future is polled; `Poll::Pending` means "wake me later", and the executor polls again after the waker is called. The runtime's waker is the std `Wake` trait, "the implementation of waking a task on an executor" ([std::task::Wake](https://doc.rust-lang.org/std/task/trait.Wake.html)).
- **`impl Future` in trait methods (RPITIT).** The `Runtime` trait's I/O methods return `impl Future<Output = …> + 'static`, stable since Rust 1.75 ([announcement](https://blog.rust-lang.org/2023/12/21/async-fn-rpit-in-traits/)).
- **Scoped threads.** `block_on` starts the core threads in `std::thread::scope`, so they can borrow the configuration and are all joined before it returns ([std::thread::scope](https://doc.rust-lang.org/std/thread/fn.scope.html)).
- **Park and unpark.** "unpark followed by park will result in the second call returning immediately" ([std::thread::park](https://doc.rust-lang.org/std/thread/fn.park.html)), so the fallback's nudge cannot be lost; `park` can also return spuriously, so the loop always re-checks.
- **Atomics and fences.** `SeqCst` fences on both sides of the parked flag (`task.rs:55`, `:70`) make the "publish, then check" handshake of Flow 2 safe.
- **io_uring.** `IORING_SETUP_SINGLE_ISSUER` (Linux 6.0) and `IORING_SETUP_DEFER_TASKRUN` (6.1, which "requires the IORING_SETUP_SINGLE_ISSUER flag") are why 6.1 is the minimum ([io_uring_setup(2)](https://man7.org/linux/man-pages/man2/io_uring_setup.2.html)). `IORING_OP_ASYNC_CANCEL` cancels by `user_data` ([io_uring_enter(2)](https://man7.org/linux/man-pages/man2/io_uring_enter.2.html)). The probe uses `IORING_REGISTER_PROBE` ([io_uring_register(2)](https://man7.org/linux/man-pages/man2/io_uring_register.2.html)).
- **eventfd.** Writing "adds the 8-byte integer value … to the counter"; reading resets it to zero ([eventfd(2)](https://man7.org/linux/man-pages/man2/eventfd.2.html)). A read kept armed in the ring turns a write from another thread into a completion.
- **IOCP.** `GetQueuedCompletionStatusEx` "retrieves multiple completion port entries simultaneously" ([docs](https://learn.microsoft.com/en-us/windows/win32/api/ioapiset/nf-ioapiset-getqueuedcompletionstatusex)); `PostQueuedCompletionStatus` queues a packet of our own ([I/O Completion Ports](https://learn.microsoft.com/en-us/windows/win32/fileio/i-o-completion-ports)). `AcceptEx` and `ConnectEx` are obtained at run time through `WSAIoctl` ([AcceptEx](https://learn.microsoft.com/en-us/windows/win32/api/mswsock/nf-mswsock-acceptex), [ConnectEx](https://learn.microsoft.com/en-us/windows/win32/api/mswsock/nc-mswsock-lpfn_connectex)).
- **xoshiro256\*\* and SplitMix64.** The authors "suggest to use SplitMix to initialize the state of a generator starting from a 64-bit seed" ([prng.di.unimi.it](https://prng.di.unimi.it/)).
- **fio.** The gate parses fio's terse output version 3, whose fields begin `terse_version_3;fio_version;jobname;groupid;error;read_kb;read_bandwidth_kb;read_iops;read_runtime_ms` ([fio documentation, "Terse output"](https://fio.readthedocs.io/en/latest/fio_doc.html)); `windowsaio` is "Windows native asynchronous I/O".

### 4. Change it yourself

#### A. Add an I/O operation (say, `truncate`)

1. Add a method to the `Runtime` trait (`crates/crossdb-rt/src/lib.rs`).
2. Add an `IoOp` variant and its trace `kind_code` (`reactor/mod.rs`); the code is a new number, which the [trace format](CrossDB-Runtime-Trace-Format) must list before it is written (rule 14).
3. Implement it in each reactor: an SQE in `uring.rs` (with a `crossdb-sys` binding and its opcode in the probe), a call in `iocp.rs` (on the helper thread if the Windows call takes no `OVERLAPPED` parameter), a blocking call in `fallback.rs`.
4. Implement it in `SimRuntime` (`sim/mod.rs`) with a seeded latency.
5. Add a case to `sim/workloads.rs` or `tests/runtime_suite.rs`. Adding it to a golden workload changes its trace: that needs new golden files, not edited ones.
6. Run `cargo test -p crossdb-rt` on Windows and Linux.

#### B. Change a default (ring size, pool size, wheel)

`RuntimeConfig::default` (`real.rs:95`), `SimConfig::default` (`sim/mod.rs`), `WheelConfig::default` (`wheel.rs`). The simulator's defaults are part of the golden traces: change one and `trace_golden` fails. That is intended.

#### C. Add a metric

Add an atomic or a `Histogram` to `CoreMetrics` (`metrics.rs`), to `CoreSnapshot`, to `MetricsSnapshot::total` and `kv_lines`, then update it where it happens (`real.rs`, and `sim/mod.rs` so both runtimes report it). Extend the metrics test in `metrics.rs`.

#### D. Make another golden trace

Add `(name, seed, cores)` to `GOLDEN` (`sim/workloads.rs`), then run `CROSSDB_WRITE_GOLDEN=1 cargo test -p crossdb-rt --test trace_golden` once. It writes the two new files and the new `DIGESTS` lines and never overwrites existing files. Commit them, and check that Linux makes the same bytes (`crossdb-runtime-demo digests` on both).

### 5. Explain it

#### 2-minute version

CrossDB has its own async runtime, written with the Rust standard library only. Each CPU core gets one pinned thread with its own tasks, timers and I/O queue; cores never share tasks and talk only through message rings. On Linux it does I/O through io_uring, a pair of rings shared with the kernel; on Windows through I/O completion ports; and where neither works, through a pool of blocking threads. Every operation takes ownership of its buffer and gives it back, so cancelling is always safe. On the CI runners, its random reads must reach at least 80% of fio's on the same job; in WSL2 on the development machine it reached 99%. The same code also runs on a simulated runtime: one thread, virtual time, and one random seed deciding every scheduling choice. Run a seed twice, on Windows or Linux, and you get the same trace byte for byte. That is what later simulation testing builds on.

#### 10-minute version

Add to the 2-minute version:

1. **The trait seam.** Engine code is generic over `Runtime`; the real and simulated runtimes are both always compiled, so a simulation runs the exact engine code.
2. **The core loop** (`real.rs:720`): messages, up to 128 polls, due timers, then one wait in the reactor whose timeout is zero if anything is ready, otherwise the next timer.
3. **Waking a sleeping core** safely from another thread: publish, fence, check the parked flag; nudge through the reactor's own wake path.
4. **io_uring details:** single-issuer rings with deferred task running, registered buffers and files, linked write-then-flush, cancellation by `user_data`, and a probe that reports the kernel and opcodes as an event.
5. **IOCP details:** batched dequeues, a helper thread for the flush, `AcceptEx`/`ConnectEx`, and the Windows serialization of synchronous handles that the benchmark exposed.
6. **The simulator:** an ordered event map, two seeded choices (which task, how long), deadlock and runaway detection, and the trace with its golden files on three CI legs.

### 6. Q&A drill

- **Why thread-per-core instead of a work-stealing pool?** No locks or atomics on the task path and no cache migration; the cost is no automatic load balancing. Work is placed with `submit_to`.
- **How do you make cancellation safe with io_uring?** The future owns nothing the kernel uses: the buffer moves into the reactor at submission. Dropping the future submits `ASYNC_CANCEL` and the buffer is freed only when the (cancelled or finished) completion arrives.
- **What stops a lost wake-up?** The `SeqCst` fence handshake in `WakeQueue` (`task.rs:55`, `:70`) and the core re-checking every source of work after marking itself parked.
- **Why is 6.1 the minimum kernel?** `IORING_SETUP_DEFER_TASKRUN` arrived in 6.1 and requires `SINGLE_ISSUER` (6.0). Older kernels get the fallback.
- **How is the benchmark fair to fio?** Same file, same job (4 KiB `randread`, `direct=1`, depth 32, one job), same runner, back to back, fio first. Our side uses one pinned core, as fio uses one job.
- **Why are traces identical across OSes?** Nothing OS-dependent enters them: virtual time, task and op numbers, portable error codes, and an ordered map. CI checks the three legs' files against the golden files.
- **What did the benchmark teach you?** That the Windows fallback was serialized by synchronous handles (12k to 274k IOPS once opened overlapped).
- **What would you do next?** DB 5 drives the simulator with fault injection; DB 9 grows the benchmark harness.

### 7. Glossary

- **Reactor:** the part of the runtime that submits I/O to the OS and collects completions.
- **Executor:** the part that keeps tasks and polls them.
- **io_uring:** Linux's interface of two rings shared with the kernel: submission queue entries (SQEs) in, completion queue entries (CQEs) out.
- **IOCP (I/O completion port):** Windows' queue of completion packets for overlapped I/O.
- **Overlapped I/O:** Windows' asynchronous I/O on a handle opened with `FILE_FLAG_OVERLAPPED`.
- **Registered (fixed) buffer / file:** memory or a file descriptor registered with the ring once, then referred to by index.
- **Linked SQE:** an SQE marked `IOSQE_IO_LINK`, so the next one starts only after it completes.
- **Thread-per-core:** one pinned thread per CPU core, with no sharing of tasks between them.
- **SPSC ring:** a bounded queue with exactly one producer and one consumer, needing no locks.
- **Nudge:** the reactor-specific way to wake a parked core (eventfd write, posted packet, unpark).
- **Timing wheel:** an array of time slots; hierarchical wheels stack coarser wheels for longer timers.
- **Deterministic simulation:** running the program with simulated time, I/O and scheduling driven by one seed, so a run can be replayed exactly.
- **Golden trace:** a committed trace that every later version must reproduce and read.
- **Digest:** the length and CRC32C that identify a trace.
- **fio:** the Flexible I/O tester, the reference tool for the benchmark gate.
- **IOPS:** I/O operations completed per second.

### 8. Exercises (with answers)

1. **Run the demo.** `cargo run --release -p crossdb-runtime-demo -- --runtime 3`. *Answer:* four parts pass; on Windows without fio, part 2 says fio is not installed and still passes.
2. **Break determinism.** In `crates/crossdb-rt/src/sim/mod.rs`, change the default `poll_cost` from `(1_000, 10_000)` to `(1_000, 10_001)` and run `cargo test -p crossdb-rt --test trace_golden`. *Answer:* `timers-seed1-cores1.cdbtrace: this build schedules differently from the golden trace (trace v1 len=1824 crc32c=24e2efaa vs trace v1 len=1824 crc32c=4bce0f8f)`. Same length, different bytes: only timings moved. Revert.
3. **Take the scheduler's choice away.** In `run_loop` (`sim/mod.rs:809`), replace the drawn index with `{ let _ = self.rng.borrow_mut().below(len as u64); 0 }`. Run `cargo test -p crossdb-rt --test sim`, then `--test trace_golden`. *Answer:* `tests/sim.rs` still passes (the seeded latencies still separate the seeds), but the golden test fails (`len=1792`, a different schedule). Only the golden files catch it. Revert.
4. **See the Windows serialization.** In `real.rs`, `open`, set `options.windows_io = crossdb_sys::WindowsIo::Synchronous;` for the fallback, then `cargo run --release -p crossdb-bench -- randread --file <path> --reactor fallback --ramp 2 --runtime 10`. *Answer:* on the development machine 12,071 IOPS against 274,141 with overlapped handles. Revert.
5. **Compare digests across OSes.** Run `cargo run -q -p crossdb-runtime-demo -- digests` on Windows and in Linux. *Answer:* the same six lines on both, equal to `crates/crossdb-rt/golden/runtime-trace/v1/DIGESTS`.
6. **Watch the gate.** With fio installed on Linux: `cargo run --release -p crossdb-bench -- gate --file <path> --ramp 2 --runtime 10`. *Answer:* a `gate=randread … result=pass` line; in WSL2 on the development machine the ratio was 0.917 (116,823 vs 127,381 IOPS).


## DB 4: primitives (hashing, SIMD, varints, memory reclamation)

DB 4 (JAM-731) built the rest of `crates/crossdb-prims`: the building blocks every later crate uses. It adds checksums and hashes (`crc32c`, `xxhash`, `siphash`), SIMD column kernels with run-time dispatch (`simd/`), bit packing (`bitpack/`), varints (`varint`), bitsets with a rank/select index (`bitset`), a bump arena (`arena`) and epoch-based memory reclamation (`epoch`). It also adds the `prims.dispatch` event in `crates/crossdb-sys/src/events.rs`, the `prims` benchmarks in `testing/crossdb-bench/src/prims.rs`, the 10^8-input differential tests in `crates/crossdb-prims/tests/differential.rs`, the demo in `demos/crossdb-prims-demo`, and, outside the workspace, the rival harness `benchmarks/crossdb-rivals`. The byte formats are on [CrossDB Storage Format](CrossDB-Storage-Format); the design as built is on [CrossDB Architecture](CrossDB-Architecture#the-primitives-db-4).

Paths below are relative to `crossdb/crates/crossdb-prims/` unless they say otherwise.

### 1. Code map and flow

#### Where to start reading

| Read | Why |
| -- | -- |
| `src/lib.rs` | The module list and what each one is. |
| `src/simd/mod.rs:42` (`Tier`) and `:281` (`dispatch_report`) | The tiers (scalar, SSE4.2, AVX2, AVX-512, NEON) and the report the runtime emits as `prims.dispatch`. |
| `src/simd/calibrate.rs:106` (`measure`) | How each kernel family's tier is chosen by timing. |
| `src/simd/compare.rs:21` (`compare_const`) | The shape of every public kernel: a dispatched function and a `_with(tier, …)` twin that tests and benchmarks call. |
| `src/simd/select.rs:58` (`select_with`) and `:151` (`filter`) | Bitmask to selection vector, and filters that chain on selection vectors. |
| `src/simd/x86.rs`, `src/simd/arm.rs` | The hand-written `std::arch` kernels, one module per tier. |
| `src/bitpack/fastlanes.rs:138` (`unpack_kernel`) and `:435` (`tiered!`) | One branch-free kernel per bit width, compiled once per tier with `#[target_feature]`. |
| `src/crc32c.rs:145` (`append_sse42`) | The choice among the CRC32C paths. |
| `src/xxhash.rs:860` (`xxh3_64`) and `:798` (`long_acc`) | XXH3's length bands and the vectorized long-input loop. |
| `src/varint.rs:176` (`decode`) and `:232` (`decode_batch`) | LEB128 decoding, one value and many at once. |
| `src/bitset.rs:375` (`RankSelect`) and `:474` (`select`) | The rank9 index. |
| `src/epoch.rs:217` (`pin`), `:308` (`retire`), `:84` (`try_advance`) | Epoch-based reclamation. |
| `src/arena.rs:104` (`bump`) | The arena's fast path. |
| `tests/differential.rs` | Every tier against the scalar tier on random inputs. |

#### Flow 1: one filter call

`filter_const(col, sel, Op::Ge, c, order, &mut out)` (`src/simd/select.rs:92`):

1. `tier_for(Kernel::Filter)` (`src/simd/calibrate.rs:102`) returns the tier measured fastest. The first call in the process runs `measure()` once (a `OnceLock`); every later call is a load.
2. `filter` (`select.rs:151`) checks every row number in `sel` against `col.len()` once, then works in batches of 1,024 rows (`BATCH`, `:147`).
3. Per batch: `T::gather_on` copies the selected values into a stack buffer (the AVX2 tier uses `vpgatherdd` for 4-byte values); the comparison kernel writes one bit per row into a `u64` mask; `compress_block` turns each 64-bit mask word into the passing row numbers.
4. `compress_block` (`select.rs:32`) calls the tier's `compress` (`src/simd/dispatch.rs:39`). On AVX2 a 256-entry table (`src/simd/luts.rs`, `LUT8`) gives, for each mask byte, the positions of its set bits; one shuffle writes up to 8 row numbers. On AVX-512, `vpcompressd` does it in one instruction. Whole vectors are stored, so the output has `SLACK` (16) spare slots reserved.

#### Flow 2: one CRC32C of 1 MiB

`crc32c(data)` (`src/crc32c.rs:28`) calls `append(0, data)`. On x86_64 `hardware::append` (`:135`) runs `append_sse42` (`:145`), compiled with SSE4.2 and PCLMULQDQ:

1. Below 3 x 32 bytes, one chain of `crc32 r64` instructions.
2. With AVX2 and VPCLMULQDQ (`wide()`, `:197`): `streams_wide` (`:272`) runs `fused_wide` (`:368`). Each iteration takes 200 bytes: 128 bytes into four 256-bit lanes folded forward with `_mm256_clmulepi64_epi128` (two 64-bit carry-less multiplies per instruction), and 3 x 24 bytes into three `crc32` chains. Both units work at once.
3. At the end of a superblock the lanes are reduced to one 32-bit CRC (`reduce_wide`, `:323`), and the four partial CRCs are joined: each is shifted forward by the length that follows it (`shift`, `:224`: a carry-less multiply by `x^k mod P`, then one `crc32`), and XORed.
4. What is left goes through smaller steps (`fold_rows_wide`, then 128-byte and 32-byte three-chain blocks, then one chain).

#### Flow 3: one retire and its free

1. A writer swaps a node out of an `AtomicPtr` while pinned (`handle.pin()`, `src/epoch.rs:217`: store the global epoch in the handle's slot with the pinned bit, then a `SeqCst` fence).
2. `guard.retire(old)` (`:308`) pushes the pointer and its drop function into the handle's local bag. Nothing is freed yet.
3. When the guard drops (unpin), every 128th unpin (`COLLECT_EVERY`) or once the bag holds 64 objects (`BAG_SIZE`), or when the caller calls `collect()` (`:249`), the bag is sealed with the current global epoch (`seal`, `:259`), and `try_advance` (`:84`) tries to move the epoch from `e` to `e + 1`: it fails if any pinned participant recorded another epoch.
4. `free_expired` frees every bag tagged `t` once the epoch is at least `t + 2`: every reader that could still see the node was pinned at `t` or earlier and has unpinned since.

### 2. Designs and why

#### Hand-written intrinsics for kernels, one generic kernel for unpacking

*Problem:* every SIMD kernel needs a version per instruction set, tested against a reference. *Design (approved by the user on 2026-12-07):* compare, BETWEEN, bitmask to selection, gather and integer prefix sums are written by hand with `std::arch` intrinsics per tier (`src/simd/x86.rs`, `src/simd/arm.rs`); the FastLanes and sequential unpack kernels are plain Rust written so the compiler vectorizes them, compiled once per tier with `#[target_feature(enable = "…")]` (`src/bitpack/fastlanes.rs:435`), the method the FastLanes paper measures ([Afroozeh and Boncz, PVLDB 16(9), 2023](https://www.vldb.org/pvldb/vol16/p2132-afroozeh.pdf)). *Rejected:* `std::simd`, which needs a nightly compiler ([portable_simd tracking issue](https://github.com/rust-lang/rust/issues/86656)); auto-vectorization everywhere, because a compare-to-bitmask loop does not reliably become `movemask`. *Trade-off:* more code per tier, all of it covered by the differential tests.

#### Measured dispatch

*Problem:* the widest instruction set is not always the fastest; on the development machine the AVX2 gather of `u64` rows in L1 took 380.6 ns against 349.2 ns on SSE4.2, while for `u32` rows AVX2 was faster (273.4 against 345.9 ns; `docs/proof/media/JAM-731/prims-bench.md`). *Design:* `measure()` (`src/simd/calibrate.rs:106`) times every tier of every family on a cache-resident workload, interleaving tiers round by round (7 rounds, each sample about 20 µs), and keeps the lowest minimum. *Rejected:* a fixed "widest wins" rule. *Trade-off:* about 5 ms once per process, and close tiers can be chosen differently from run to run (tech-debt ticket JAM-930).

#### Full speed in the shipped build

*Problem:* CrossDB ships one build for the baseline x86-64 CPU (approved 2026-12-07), which has SSE2 only: no POPCNT, no `pmaxud`, no AVX2. Code that is not inside a `#[target_feature]` function is compiled for that CPU. Benchmarks built with `-C target-cpu=native` hide the difference. Measured with `crossdb-bench prims` built both ways: CRC32C of 1 MiB took 37.3 µs instead of 11.9 µs (closures in plain helpers, see Stack concepts), the checked gather of 4,096 rows in L1 541 ns instead of 269 ns (the row-number check ran one row at a time), rank 2,337 ns instead of 1,610 ns per 1,024 queries (software popcount). *Design:* every hot loop runs inside a function compiled with the features it needs, chosen at run time: the CRC32C helpers carry their own features (`src/crc32c.rs`), the gather's row check runs an AVX2 or SSE4.1 copy (`max_row`, `src/simd/gather.rs`), rank and select a POPCNT/BMI1/BMI2 copy (`fast_bits`, `src/bitset.rs`), and the varint batch functions an AVX2 copy (`fast_batch`, `src/varint.rs`). The pattern is one `#[inline(always)]` body and thin wrappers with `#[target_feature]`, so the compiler generates one copy per feature set. The rival harness builds CrossDB for the baseline CPU, as it ships. *Rejected:* shipping an `x86-64-v3` build (it would not run on CPUs without AVX2, against the approved baseline). *Trade-off:* a feature check per call (a cached load); for single rank queries it still costs about 1.2x against a native build (tech-debt ticket JAM-926).

#### The fused CRC32C superblock

*Problem:* the `crc32` instruction has a latency of 3 cycles and a throughput of 1 per cycle ([uops.info](https://uops.info/table.html), `CRC32 (R64, R64)`), so one chain uses a third of it; folding with carry-less multiplies uses a different execution port. *Design:* each superblock feeds both at once (Flow 2), the approach of corsix's fast-crc32 generator ([github.com/corsix/fast-crc32](https://github.com/corsix/fast-crc32)), with a variant chosen by a sweep on this machine (`benchmarks/crossdb-rivals/crc32-variant.txt`). *Rejected:* chains only (bounded by the CRC unit), folding only (bounded by the multiplier). *Trade-off:* a fixed cost for the final combine, so short inputs take simpler paths (tech-debt ticket JAM-920).

#### A compiler guard in XXH64

*Problem:* LLVM vectorized XXH64's four independent lanes into AVX2 code, which emulates the 64-bit multiply with three `vpmuludq`, and ran at about 0.54x of the xxHash library on 1 MiB. *Design:* an empty inline `asm!` that takes each lane as an `inout` register (`scalar_guard`, `src/xxhash.rs:76`), so the compiler keeps the lanes scalar; xxHash does the same with `XXH_COMPILER_GUARD` ([xxhash.h](https://github.com/Cyan4973/xxHash/blob/dev/xxhash.h)). Under Miri the guard is compiled out. *Trade-off:* an `asm!` block, which the `unsafe` policy treats like any other unsafe code (a `SAFETY:` comment).

#### rank9 with select hints

*Problem:* rank and select over large bitsets in constant or near-constant time with a small index. *Design:* Vigna's rank9 ([Vigna, "Broadword Implementation of Rank/Select Queries", WEA 2008](https://vigna.di.unimi.it/papers.php#VigBIRSQ)): per 512-bit block, the ones before the block and seven 9-bit counts packed in one `u64`, so rank is one index read and one popcount (`rank_in`, `src/bitset.rs:458`). Select uses a hint every 512 ones, a binary search over the blocks, the broadword comparison `uleq_step_9` (`:363`) to find the word, and `pdep`+`tzcnt` to find the bit when BMI2 is present (`select_in_word_bmi2`, `:302`). *Rejected:* scanning select (linear). *Trade-off:* 25% index overhead (128 bits per 512); select is slower than sux's direct inventory on large bitsets (tech-debt ticket JAM-926).

#### Epochs tagged per bag

*Problem:* free a node only when no thread can still read it, without reference counting on every read. *Design:* Fraser's epoch-based reclamation ([Fraser, *Practical lock-freedom*, UCAM-CL-TR-579, 2004, §5.2.3](https://www.cl.cam.ac.uk/techreports/UCAM-CL-TR-579.pdf)), with each sealed bag tagged by its epoch instead of three global limbo lists (the same rule, written for per-thread bags; module doc, `src/epoch.rs:1`). *Rejected:* hazard pointers (a store and fence per pointer read). *Trade-off:* a thread that stays pinned stops all reclamation.

#### An arena that runs destructors

*Problem:* many short-lived values per query, freed together. *Design:* bump allocation in chunks that at least double (`src/arena.rs:130`); values that need dropping (`std::mem::needs_drop::<T>()`, a compile-time constant, `:173`) are recorded and dropped newest first at reset; `reset` takes `&mut self`, so the borrow checker proves no reference survives. *Rejected:* bumpalo's model (no destructors), which would leak values that own heap memory. *Trade-off:* 0.33–0.34x of bumpalo's speed today (tech-debt ticket JAM-928).

### 3. Stack concepts

- **`std::arch` and `#[target_feature]`.** Intrinsics map one to one to CPU instructions. A function marked `#[target_feature(enable = "avx2")]` may use them, and calling it is `unsafe` unless the caller has the same features, because running it on a CPU without them is undefined behaviour ([target_feature](https://doc.rust-lang.org/reference/attributes/codegen.html#the-target_feature-attribute)). Closures defined inside such a function inherit its features. A plain helper does not: a closure defined in an `#[inline(always)]` helper without the attribute is compiled for the baseline CPU, so the intrinsics it calls become real function calls. Give each helper its own `#[target_feature]` and `#[inline]` instead; since Rust 1.86 a safe function can carry `#[target_feature]` and calling it from a function with the same features needs no `unsafe` ([Rust 1.86.0 release notes](https://blog.rust-lang.org/2025/04/03/Rust-1.86.0/), [RFC 2396](https://rust-lang.github.io/rfcs/2396-target-feature-1.1.html)), and since Rust 1.87 the intrinsics that take no pointers are safe inside such a function ([Rust 1.87.0 release notes](https://blog.rust-lang.org/2025/05/15/Rust-1.87.0/)); loads and stores through pointers stay `unsafe`. A function with more features can inline a function with fewer, never the reverse.
- **Run-time detection.** `is_x86_feature_detected!("avx2")` reads CPUID once and caches it ([std docs](https://doc.rust-lang.org/std/arch/macro.is_x86_feature_detected.html)); on aarch64, NEON is part of the base target.
- **Const generics.** `unpack_kernel::<T, W>` is one function per width `W`; the `by_width!` macro (`src/bitpack/fastlanes.rs:167`) turns a run-time width into a call to the right instance, so shifts and masks are constants ([const generics](https://doc.rust-lang.org/reference/items/generics.html#const-generics)).
- **`Cell` and interior mutability.** The arena allocates through `&self` by keeping its bump pointer in `Cell`s; that is why it is not `Sync` ([Cell](https://doc.rust-lang.org/std/cell/struct.Cell.html)).
- **Memory ordering.** Epoch pinning and advancing each issue a `SeqCst` fence; of two `SeqCst` fences one comes first in a single total order, so one side sees the other ([fence](https://doc.rust-lang.org/std/sync/atomic/fn.fence.html)).
- **Inline assembly.** `asm!` with `options(pure, nomem, nostack)` tells the compiler the block reads and writes only its operands ([asm!](https://doc.rust-lang.org/reference/inline-assembly.html)).
- **Miri.** Interprets the scalar tier of everything and the SSE4.2 paths when compiled with that feature; it reports out-of-bounds and use-after-free ([Miri](https://github.com/rust-lang/miri)). Calibration is skipped under Miri (`cfg!(miri)`), so every family uses the scalar tier.

### 4. Change it yourself

#### A. Add a comparison operator

1. Add the variant to `Op` (`src/simd/element.rs:19`) and to `ALL_OPS` (`:28`), and its meaning to `scalar_cmp` (`:254`).
2. Add it to the per-tier kernels in `src/simd/x86.rs` and `src/simd/arm.rs` (search for `Op::Ge`).
3. Run `cargo test -p crossdb-prims`: every tier is compared with `scalar_cmp` for every operator and type. Then `cargo test --release -p crossdb-prims --test differential -- --ignored` for the 10^8 inputs.

#### B. Add a tier to a kernel family

1. Write the kernel in the tier's module with `#[target_feature]`.
2. Route it in `src/simd/dispatch.rs`.
3. The calibration picks it up through `Tier::available()`; check the choice with `cargo run -p crossdb-prims-demo`.

#### C. Change a format

Do not. A format ID (`crc32c/1`, `fastlanes-pack/1`, …) never changes; a change is a new version on [CrossDB Storage Format](CrossDB-Storage-Format) (rule 14), and the golden files of the old one must still read.

#### D. Compare with a rival

Add a case in `benchmarks/crossdb-rivals/src/main.rs` that first asserts the rival's output equals CrossDB's, then times both; run `bash benchmarks/crossdb-rivals/run.sh --only <group>` in Linux. A new rival needs the user's approval (rule 12). Since JAM-999 the harness times each group as one suite on DB 9's runner (`harness::runner::run`): `run` in `benchmarks/crossdb-rivals/src/main.rs` turns the group's cases into benchmarks with `Case::into_benchmark`, keeps each case's group, tier and size in a list beside the suite, and pairs them with the results in order; `Sample::line` prints DB 4's `bench:` line plus `steady=` and `warmup_ms=`. The rounds stay DB 4's (11 of about 4 ms; 5 of 1 ms with `--quick`), set in `main`'s `runner::Config`.

### 5. Explain it

#### 2-minute version

Every database spends its time on a few small operations: checksumming pages, hashing keys, comparing a column with a constant, decoding packed integers, and freeing memory safely between threads. DB 4 built those for CrossDB in Rust's standard library only. Each SIMD kernel exists in up to five versions (plain code, SSE4.2, AVX2, AVX-512, ARM NEON), and at start-up CrossDB times them on the actual machine and keeps the fastest. The plain version is the reference: in CI, 10^8 random inputs per kernel check every other version against it. Hashes match .NET's `System.IO.Hashing` on a shared file of vectors, so the broker and the database route the same key the same way. Against the fastest libraries on the same laptop, CRC32C is 1.16–1.22x faster than Intel ISA-L on 4 KiB and 1 MiB, and bitmask-to-selection is 2.14–2.30x faster than Google Highway in L1 and L2 (3 runs of the shipped build); the gaps that remain have their own tickets.

#### 10-minute version

Add to the above: why measured dispatch beats "widest wins" (the AVX2 gather case); how the CRC superblock keeps two execution units busy; why XXH64 needed a compiler guard; how rank9 packs seven counts into one word; why an epoch needs to advance twice before a free; and how the benchmark harness checks that every rival returns the same answer before timing it, so a faster number can never come from doing less work.

### 6. Q&A drill

1. **Why keep a scalar tier when every x86-64 CPU sold today has SSE4.2?** It is the reference for the differential tests, it runs under Miri, and the baseline is plain x86-64 (approved 2026-12-07).
2. **Why not trust `is_x86_feature_detected!` alone to pick the tier?** It says what the CPU can run, not what is fastest: on this machine the AVX2 gather of `u64` rows in L1 measured slower than SSE4.2 (380.6 against 349.2 ns), though for `u32` rows it was faster.
3. **How do you know the SIMD versions are right?** `tests/differential.rs` compares every tier with the scalar tier: a sample in every test run, 10^8 inputs per kernel, type and tier in CI.
4. **What stops XXH3 drifting from .NET?** The shared vector file `crossdb/vectors/hashes-v1.txt`, written by a .NET test and read by both the Rust and .NET tests.
5. **Why SipHash-1-3 and not XXH3 for hash tables?** SipHash is keyed: without the key, an attacker cannot build many keys that collide.
6. **What happens if a reader stays pinned forever?** The epoch cannot pass the reader's epoch plus one, so nothing retired after it is freed; memory grows. That is the scheme's known weakness.
7. **Why are FastLanes vectors always 1,024 values?** So one branch-free kernel handles every vector; the last one is padded with zeros and the containing format stores the row count.
8. **How did you show CrossDB is faster than ISA-L?** Same machine, same process, outputs checked equal, interleaved rounds, 3 full runs; numbers are in the JAM-731 proof's Performance section.
9. **Why did the benchmark against the rivals change during the ticket?** The first runs built CrossDB with `-C target-cpu=native`, which is not the build that ships. Built for the baseline CPU, CRC32C was 3.3x slower at 1 MiB because closures in helper functions did not inherit the CPU features. The fix gave every hot loop a function compiled with its features, chosen at run time, and the harness now builds CrossDB as it ships.

### 7. Glossary

- **Tier:** one instruction-set version of a kernel (scalar, SSE4.2, AVX2, AVX-512, NEON).
- **Measured dispatch (calibration):** choosing each kernel family's tier by timing at first use.
- **Bitmask:** one bit per row in `u64` words; bit `i` is bit `i % 64` of word `i / 64`.
- **Selection vector:** the `u32` row numbers that are still selected.
- **Gather:** reading values at given row numbers.
- **Prefix sum:** each output is the sum of the inputs up to it (inclusive) or before it (exclusive).
- **Carry-less multiply (CLMUL):** multiplication of polynomials over GF(2); used to move a CRC forward over bytes without reading them.
- **Folding:** combining 128 or 256 bits of CRC state with the next input through a carry-less multiply.
- **LEB128 / varint:** 7 data bits per byte, high bit set when more bytes follow.
- **Zigzag:** maps signed integers to unsigned ones so small magnitudes stay small (0, −1, 1, −2 → 0, 1, 2, 3).
- **FastLanes:** a layout of 1,024 bit-packed values in which every SIMD lane decodes its own values with the same shifts.
- **Rank / select:** ones before a position / position of the k-th one.
- **rank9:** Vigna's rank index with seven 9-bit counts per 512-bit block.
- **Epoch / pin / retire:** the global counter; marking a thread as reading; handing an unlinked node over for a later free.
- **Arena:** an allocator that bumps a pointer and frees everything at reset.
- **Baseline build:** the one build CrossDB ships for x86-64, for the plain x86-64 CPU (SSE2); faster instructions are used only inside functions compiled with `#[target_feature]` and chosen at run time.
- **Rival harness:** `benchmarks/crossdb-rivals`, the test-only program that times CrossDB and the approved rivals in one process.

### 8. Exercises (with answers)

1. **Break a CRC32C constant.** In `src/crc32c.rs`, change `const TINY_K1: u32 = shift_constant(TINY);` to `shift_constant(TINY + 1)` and run `cargo test -p crossdb-prims --lib crc32c` from `crossdb/`. Which tests fail, and at which length does the first one fail?
   *Answer:* three fail: `hardware_matches_software_at_every_length_up_to_20000` (first at `len=96`), `both_paths_match_the_bitwise_reference_at_every_length_and_alignment` and `every_crc32c_line_of_the_shared_vector_file_matches_dotnet`. 96 bytes (3 x 32) is the shortest input that takes the three-chain path, whose 32-byte blocks are joined with `TINY_K1`; shorter inputs use one chain and still pass. Undo the change.
2. **Read the per-tier rows.** Open `docs/proof/media/JAM-731/rivals-run1.md` and find `fastlanes u32 w=21`, L1. Which CrossDB tier is fastest, and which tier did the measured dispatch choose in that run (the `prims.dispatch` line at the top of `rivals-run1.txt`)?
   *Answer:* `crossdb@avx2` at 821.5 ns, against 2,444.6 ns for scalar and 3,148.3 ns for SSE4.2; the dispatch line says `fastlanes_unpack:avx2`, so the unlabelled row (848.7 ns) ran on AVX2. The authors' kernel took 695.8 ns, so CrossDB is 0.82x there (tech-debt ticket JAM-929).
3. **Decode a non-canonical varint.** Write a test that prints `varint::decode(&[0x80, 0x00])` and `varint::decode(&[0x80, 0x01])`.
   *Answer:* `Err(NonCanonical { offset: 1 })` and `Ok((128, 2))`. `0x80 0x00` would mean 0 in two bytes, but 0 has the one-byte encoding `0x00`, so the redundant zero group at offset 1 is rejected: every value has exactly one encoding. `decode_batch` reports the offset in the whole input: after a valid first value `0x05`, the same two bytes give `NonCanonical { offset: 2 }`.
4. **Free too early.** In `src/epoch.rs`, `free_expired`, change `if tag + 2 <= epoch` to `if tag + 1 <= epoch` and run `cargo test -p crossdb-prims --lib epoch`. What fails, and why?
   *Answer:* `a_pinned_reader_blocks_reclamation_until_it_unpins` fails its count assertion. A bag sealed at epoch `t` may hold a node that a reader pinned at `t` still sees; the epoch can reach `t + 1` while that reader is pinned (it was pinned at `t`, and the epoch only waits for readers pinned at an older epoch), so freeing at `t + 1` frees a node that may still be read. Two epochs guarantee every reader of epoch `t` has unpinned. Undo the change.
5. **See the cost of the baseline build.** From `crossdb/`, run `cargo run --release -p crossdb-bench -- prims --cpu 0 --only bitset`, then the same with `RUSTFLAGS="-C target-cpu=native"` and `CARGO_TARGET_DIR=target-native` (on Linux, or in WSL). Compare `rank (1024 random queries)` at 64 Kib.
   *Answer:* on the development machine 2,221 ns against 1,870 ns (1.19x). Both builds use POPCNT for the popcount itself (the baseline build switches to a POPCNT copy at run time, `fast_bits` in `src/bitset.rs`); the difference is the per-call check and call, which the native build does not need because it inlines everything. Tech-debt ticket JAM-926 proposes choosing the function once per index.

## DB 6: fuzzing, property tests and logic oracles

DB 6 (JAM-733) built the testing machinery rule 13 needs: a coverage-guided fuzzer, a fuzz target for every registered format with a CI gate, a property-test helper, SQLancer's three logic oracles, SQLite and PostgreSQL as reference engines, SQLite's sqllogictest scripts, and an MD5 for checking them. All of it is Rust's standard library only, and none of it ships in the engine.

### 1. Code map and flow

#### Where to start reading

| File | What it holds |
| -- | -- |
| `crossdb/testing/crossdb-fuzz/src/engine.rs` | The in-process fuzz loop. Start with `Fuzzer::run` (`engine.rs:250`), then `exec` (`engine.rs:140`) and `learn` (`engine.rs:160`). |
| `crossdb/testing/crossdb-fuzz/src/coverage.rs` | The counter map: the software counters (`soft_hit`, `coverage.rs:34`), AFL's buckets (`bucket`, `coverage.rs:86`), features, and `CounterMap::collect` (`coverage.rs:195`), which scans the compiler's counters through `scan_slice` (`coverage.rs:364`). |
| `crossdb/testing/crossdb-fuzz/src/schedule.rs` | The Entropic power schedule: rare features, each seed's energy, `Entropic::choose` (`schedule.rs:247`). |
| `crossdb/testing/crossdb-fuzz/src/mutate.rs` | Byte mutators, the dictionary, splicing, and the format-aware layout (`FieldKind`, `mutate.rs:39`; `Mutator::mutate`, `mutate.rs:104`). |
| `crossdb/testing/crossdb-fuzz/src/supervise.rs` | The parent: one child per job, the shared slot file, crash kinds, timeouts, shrinking with repair (`supervise`, `supervise.rs:401`; `shrink_repairing`, `supervise.rs:519`; `replay`, `supervise.rs:746`). |
| `crossdb/testing/crossdb-fuzz/src/wrapper.rs` | The rustc wrapper that adds the SanitizerCoverage flags to the crates under test only (`extra_flags`, `wrapper.rs:30`). |
| `crossdb/testing/crossdb-fuzz/src/alloc.rs` | The counting allocator and its live-heap cap (`LIMIT`, `alloc.rs:17`). |
| `crossdb/testing/crossdb-fuzz/src/cli.rs` | `list`, `run`, `replay`, `minimize`, `shrink`; `main_for(&Tool, targets)` (`cli.rs:180`), reused by other workspaces. |
| `crossdb/testing/crossdb-fuzz/src/choice.rs`, `shrink.rs`, `prop.rs` | The property helper: the choice stream (`Choices`, `choice.rs:46`), the shrinker (`shrink`, `shrink.rs:192`) and the runner (`check`, `prop.rs:144`). |
| `crossdb/testing/crossdb-fuzz/src/targets/` | One file per target, listed in `ALL` (`targets/mod.rs:18`); `planted.rs` holds the planted crash (`planted.rs:78`). |
| `crossdb/testing/crossdb-logic/src/oracle.rs` | TLP (`oracle.rs:173`), NoREC (`oracle.rs:344`) and PQS (`oracle.rs:382`). |
| `crossdb/testing/crossdb-logic/src/tiny.rs` | The tiny engine and its three switchable bugs (`Bugs`, `tiny.rs:28`). |
| `crossdb/testing/crossdb-logic/src/sqlite.rs`, `postgres.rs`, `slt.rs` | The reference engines (`Sqlite`, `sqlite.rs:151`; `Postgres::connect`, `postgres.rs:270`) and the sqllogictest reader (`parse`, `slt.rs:108`). |
| `crossdb/testing/crossdb-md5/src/lib.rs` | RFC 1321 MD5 (`digest`, `lib.rs:197`). |
| `crossdb/tools/crossdb-policy/src/formats.rs` | Rule 13's fuzz gate (`check_fuzz_targets`, `formats.rs:577`). |
| `crossdb/testing/crossdb-bench/src/suites/fuzz.rs` | The fuzzer's benchmarks. |
| `.github/workflows/crossdb-fuzz-nightly.yml` | The nightly: one 10-minute job per target. |

#### Flow 1: one fuzz campaign, `cargo run -p crossdb-fuzz -- run <target>` on Linux

1. The CLI builds the fuzz binary with `cargo build --release`, debug assertions and overflow checks on, and `RUSTC_WRAPPER` set to itself (`cli.rs:281`).
2. In wrapper mode it adds `--cfg fuzzing`, `-C passes=sancov-module` and the inline 8-bit counter options to the crates under test: those whose names start with `crossdb_`, including the fuzz binary that holds the targets. The `crossdb-fuzz` library gets `--cfg fuzzing` only, so the engine's own loop never counts as coverage (decision I; `wrapper.rs:1`).
3. `supervise` starts one child per job. Each child shares a mapped slot file with the parent, where it writes the input it is about to run.
4. Each child runs `Fuzzer::run`:
   1. It replays the corpus folder and the target's seeds.
   2. In a loop, it picks an input by Entropic energy and mutates a copy.
   3. `exec` clears the counters, runs the target under `catch_unwind`, and collects the counters into features: counter index × AFL hit-count bucket.
   4. An input with a new feature is kept and saved to the corpus folder (`fuzz.new_input`).
5. A crash ends the campaign. The child copied the input into its slot before running it, so the parent always has it. The crash kind (`supervise.rs:1`):
   - `panic`: the child's panic hook wrote the message and location into the slot;
   - `oom`: the counting allocator marked the slot before aborting at the 2 GiB cap;
   - `timeout`: the slot's heartbeat did not move for 5 s, so the parent killed the child;
   - `abort`: the child died any other way (abort, stack overflow, a fatal signal).
6. The parent shrinks the input with `shrink_repairing`, which fixes each candidate's checksum and length fields from the target's layout. It keeps only candidates that fail the same way (same kind; for a panic, the same location). It saves the result in `regressions/<target>/` and prints `crash kind=... at=file:line:col`.

#### Flow 2: one property test

1. `prop::check("name", |c| { ... })` makes a `Choices` stream from the test's seed (`seed_of`, `prop.rs:208`: the XXH3 hash of the name, or `CROSSDB_PROP_SEED`).
2. The test draws its values from the stream (`c.u64()`, `c.list(...)`, `c.int_in(...)`), so every value is a function of the bytes it read.
3. On a failure, `shrink` tries smaller streams, in the passes of Hypothesis's reducer: delete spans, delete blocks, zero blocks, then lower each block's integer value by binary search (`shrink.rs:1`). It keeps any candidate that still fails and is shortlex smaller (shorter, then smaller byte by byte), and repeats until a round changes nothing.
4. The report prints the smallest case and `CROSSDB_PROP_REPLAY=<hex>`. With that variable set, the test replays exactly that stream (`prop.failed` event).

#### Flow 3: one TLP check

1. `generate` builds a random schema and rows and inserts them into the engine.
2. `tlp` (`oracle.rs:173`) draws a query Q and a predicate p.
3. It runs Q, then Q with `WHERE p`, `WHERE NOT p` and `WHERE p IS NULL`.
4. The union of the three results must equal Q's result as a multiset. If not, it reports a `logic.mismatch` with all the statements, and the property helper shrinks them.

NoREC checks that the number of rows `WHERE p` keeps equals the number of rows for which `p` evaluates to true, computed without a `WHERE` the engine could optimize. PQS picks pivot rows, builds a predicate that is true for them, and checks that the query returns them.

### 2. Designs and why

#### Our own coverage, from the compiler's counters

LLVM's SanitizerCoverage pass can put an 8-bit counter on every edge and tell the program where the counters are (`__sanitizer_cov_8bit_counters_init`). rustc runs it with `-C passes` and `-C llvm-args`, so no C++ runtime is linked; libFuzzer is not used (rule 12). The cost: those flags are not covered by rustc's stability guarantees, and the counter section does not link on Windows MSVC. Coverage fuzzing is therefore Linux-only, and Windows replays the corpora as ordinary tests (decision 1).

#### Features: counter × bucket

A counter going from 0 to 1 hits and from 1 to 3 hits is new behaviour (a loop ran more). AFL's buckets (1, 2, 3, 4–7, 8–15, 16–31, 32–127, 128+) turn counts into a few classes, so loop counts matter without every count being new.

#### Entropic scheduling

Uniform choice spends most time on inputs that already explored their neighbourhood. Entropic gives each input an energy based on how much information its rare features still yield, and picks by energy. It is the published schedule built into libFuzzer (Böhme, Manès and Cha, ESEC/FSE 2020).

#### Format-aware mutation and shrinking

A byte mutator almost always breaks a CRC, so the parser rejects the input at its first check and the deep code is never reached. Each target can declare a layout: magic, checksum, length-of, fields. The mutator then recomputes the checksum and keeps lengths consistent, and the shrinker repairs each candidate the same way. `FieldKind::LenOf` lets the shrinker delete bytes of a value and fix its length field (decision AF).

#### A supervising parent

`catch_unwind` catches panics only. An abort, a stack overflow or an out-of-memory error ends the process. So the target runs in a child, and the parent learns the input from a shared slot file the child writes before each run (decision H).

#### Property tests on a byte stream

Shrinking generated values directly needs a shrinker per type. Instead, every value is generated from one stream of choices, and the stream is shrunk: any generator gets shrinking for free, and a shrunk stream always decodes to a valid value. The design follows the Hypothesis reducer (MacIver and Donaldson, ECOOP 2020); only that paper's title, authors and venue were checked, not its text. The same stream type, `Choices`, also turns fuzzer bytes into typed inputs.

#### Oracles that need no second engine

Differential testing needs a second engine that agrees on semantics, which SQL dialects rarely do exactly. TLP, NoREC and PQS each compare an engine with itself. They will work on CrossDB alone, and SQLite and PostgreSQL serve to prove the oracles raise no false alarms (decision 8).

#### The fuzz gate

`crossdb-policy formats` reads each format's fuzz-target field in `formats.txt` and fails if the target has no file in `src/targets/` or no entry in `ALL`. There is no opt-out (decision 4): a format cannot merge without its fuzz target.

### 3. Stack concepts

- **`std::panic::catch_unwind`** catches a panic that unwinds; it cannot catch an abort. [Documentation](https://doc.rust-lang.org/std/panic/fn.catch_unwind.html).
- **`#[global_allocator]` and `GlobalAlloc`** replace the allocator for the whole program; the fuzzer's counts live bytes and refuses past the cap. [Documentation](https://doc.rust-lang.org/std/alloc/trait.GlobalAlloc.html).
- **Conditional compilation (`cfg(fuzzing)`)**: code compiled only in fuzz builds. [The Rust Reference](https://doc.rust-lang.org/reference/conditional-compilation.html).
- **rustc codegen options** `-C passes` and `-C llvm-args`. [rustc book](https://doc.rust-lang.org/rustc/codegen-options/index.html).
- **`RUSTC_WRAPPER`**: Cargo runs `<wrapper> <rustc> <args>` for every crate, so the wrapper can add flags per crate. [Cargo configuration, `build.rustc-wrapper`](https://doc.rust-lang.org/cargo/reference/config.html#buildrustc-wrapper).
- **SanitizerCoverage**: inline 8-bit counters and the init callback. [Clang documentation](https://clang.llvm.org/docs/SanitizerCoverage.html).
- **`#[path]`**: compile a module from another file path; crossdb-bench uses it to compile the real targets. [The Rust Reference](https://doc.rust-lang.org/reference/items/modules.html#the-path-attribute).
- **PostgreSQL's frontend/backend protocol 3.0**, simple query flow. [PostgreSQL documentation](https://www.postgresql.org/docs/current/protocol-flow.html).

### 4. Change it yourself

#### A. Add a fuzz target for a new format

1. Register the format in `crossdb/formats.txt` with its fuzz-target name (rule 14).
2. Add `crossdb/testing/crossdb-fuzz/src/targets/<name>.rs` with a `Target`: a `run` function that parses the input and must not panic, `seeds` (the golden files), `max_len` and, if the format has checksums or lengths, a layout.
3. Add it to `ALL` in `targets/mod.rs`.
4. Run `cargo run -p crossdb-policy -- formats --base origin/main` and `cargo test -p crossdb-fuzz`.
5. On Linux, run `cargo run --release -p crossdb-fuzz -- run <name> --duration 300 --jobs 8`, then `minimize`, and commit `corpus/<name>/`. The nightly picks it up from `list`.

#### B. Write a property test

In any crate with `crossdb-fuzz` as a dev-dependency:

```rust
crossdb_fuzz::prop::check("varint.round-trips", |c| {
    let v = c.u64();
    let mut buf = Vec::new();
    encode(v, &mut buf);
    assert_eq!(decode(&buf).unwrap().0, v);
});
```

On a failure, rerun with the printed `CROSSDB_PROP_REPLAY` value to get exactly that case.

#### C. Reproduce a crash from the nightly

Download the job's artifact, then run `cargo run -p crossdb-fuzz -- replay <target> <file>` from `crossdb/`. It runs on any OS. Fix the bug and commit the file to `regressions/<target>/`, where `cargo test` replays it from then on.

### 5. Explain it

#### 2-minute version

Hand-written tests only check what someone thought of. A fuzzer writes millions of inputs instead. The compiler puts a counter on every branch, and inputs that reach new branches are kept and mutated further. Every CrossDB file format must have a fuzz target, CI enforces it, and each target runs 10 minutes every night. A crash is shrunk to its smallest form and becomes a regression test. For SQL, three published methods (TLP, NoREC, PQS) find wrong answers by comparing the engine with itself, checked today on SQLite and PostgreSQL. All of it is in Rust's standard library. On its first night it found an overflow in CrossDB's durability journal.

#### 10-minute version

Add to the 2-minute version:

- **Coverage:** LLVM's SanitizerCoverage counters, added by rustc flags through our own wrapper, Linux only. Features are counter × AFL hit-count bucket.
- **Scheduling:** Entropic, which favours inputs whose rare features still teach something.
- **Structure:** each target's layout lets mutation keep checksums and lengths valid, so deep code is reached.
- **Robustness:** a supervising parent catches aborts, stack overflows, 5 s timeouts and a 2 GiB heap cap.
- **Property tests:** one stream of choices, shrunk as bytes, with a replay string.
- **The proof:** blind random input missed the planted crash in 1.87 million tries; the guided fuzzer found it.
- **Benchmarks:** the empty loop costs 1.12 µs per execution, measured, with optimization deferred to the project's end (JAM-1002).

### 6. Q&A drill

1. **Why not libFuzzer or cargo-fuzz?** Rule 12: nothing third-party. libFuzzer is a C++ runtime; we use only the compiler's instrumentation pass, which is part of the pinned toolchain.
2. **Why does fuzzing need Linux?** On Windows MSVC the instrumented build fails to link: the symbol `__start___sancov_cntrs`, the start of the counter section, is not defined (decision 1). Windows still replays every corpus and regression as tests.
3. **How do you know guidance helps?** `guidance_finds_the_staircase_bug_and_blind_mutation_does_not` (`engine.rs:405`), and the demo's blind-versus-guided scene.
4. **What happens when the target aborts?** The child dies. The input is already in its slot file, and the slot's state says no panic or out-of-memory was recorded, so the parent calls it `abort` and shrinks it in a fresh child per attempt.
5. **Why are the targets compiled into crossdb-bench with `#[path]`?** The targets must be in the fuzz binary, not the library, to be instrumented (decision I). The benchmarks still need the real code (decision AH).
6. **How do you know the oracles find real bugs?** Each finds its planted bug in the tiny engine (`tlp_finds_not_unknown_is_true` and the other two), and finds nothing on SQLite and PostgreSQL.
7. **Why MD5, of all things?** sqllogictest's hash-threshold records store an MD5 of the results. It is test-only and never used for security; rule 19 still applied because it parses input.

### 7. Glossary

- **Fuzz target:** a function that takes bytes and must not crash, plus its seeds and layout.
- **Corpus:** inputs that each reached some new coverage, kept to mutate later.
- **Regression input:** a shrunk crash, replayed by `cargo test` forever.
- **Feature:** a counter index combined with its hit-count bucket.
- **Edge:** a branch from one basic block to another; SanitizerCoverage counts each.
- **Energy:** how often the schedule picks an input.
- **Shrinking:** making a failing input smaller while it still fails.
- **Shortlex:** order by length first, then byte by byte; the shrinker's notion of smaller.
- **Choice stream:** the bytes a property test's generators read from.
- **TLP (ternary logic partitioning):** a query must equal the union of its `p`, `NOT p` and `p IS NULL` parts.
- **NoREC:** an optimized query must agree with an unoptimizable rewrite.
- **PQS (pivoted query synthesis):** a predicate built to be true for a chosen row must return that row.
- **sqllogictest:** SQLite's script format of statements and expected results.

### 8. Exercises (with answers)

1. **Replay the planted crash.** From `crossdb/`: `cargo run -p crossdb-fuzz -- replay planted testing/crossdb-fuzz/regressions/planted/4fbcf2a79158c59e`.
   *Answer:* it prints `crashes: kind=panic at=testing/crossdb-fuzz/src/targets/planted.rs:80:27 index out of bounds: the len is 4 but the index is 4` and exits 1. The file is 31 bytes: `PTLV`, the version, records `0x10`, `0x20` and a `0x30` record of length 4, then the CRC.
2. **Change a bucket.** In `coverage.rs`, `bucket`, change `3 => 4` to `3 => 2` and run `cargo test -p crossdb-fuzz --lib buckets_follow_afl`.
   *Answer:* it fails with `count 3`, because 2 and 3 hits would share a bucket and a loop running once more would no longer count as new. Undo the change.
3. **Run the oracles against their planted bugs.** `cargo test -p crossdb-logic --test oracles`.
   *Answer:* 4 tests pass: each oracle finds its planted bug within 20,000 cases, and all three pass on the correct engine. Switch off the check in `tiny.rs:467` (`Truth::Unknown if self.bugs.not_null_true`) and `tlp_finds_not_unknown_is_true` fails with "the planted bug was not found".
4. **See the gate fail.** In `crossdb/formats.txt`, change the last field of the `leb128 1` line from `varint` to `no-such-target` and run `cargo run -p crossdb-policy -- formats --base origin/main`.
   *Answer:* it exits 1 with `FAIL [fuzz] formats.txt:21: leb128/1: fuzz target 'no-such-target' has no file testing/crossdb-fuzz/src/targets/no_such_target.rs. Add the target before the format ships (rule 13).` Undo the change.

## DB 9: the benchmark harness and regression gate

DB 9 (JAM-736) built the harness that every CrossDB benchmark runs on, the result files it writes, and the nightly that judges each run against the earlier runs of the same machine. Rust measures; C# reads the files, draws the charts and talks to Linear, because Rust's standard library has no TLS (decision 12a).

### 1. Code map and flow

#### Where to start reading

| File | What it holds |
| -- | -- |
| `crossdb/testing/crossdb-bench/src/harness/runner.rs` | Benchmarks, suites, warm-up, shuffled rounds, overhead subtraction, planting. Start with the module comment, then `run` (`runner.rs:384`). |
| `crossdb/testing/crossdb-bench/src/harness/clock.rs` | `Instant` and the CPU counter, measured and chosen (`choose`, `clock.rs:175`). |
| `crossdb/crates/crossdb-sys/src/clock.rs` | The counter read itself: `RDTSC` between `LFENCE`s on x86_64, `ISB` then `CNTVCT_EL0` on aarch64 (`clock.rs:24`). |
| `crossdb/testing/crossdb-bench/src/harness/stats.rs` | Quantiles, exact order-statistic intervals (`quantile_interval`, `stats.rs:86`), the permutation test (`stats.rs:151`), the exact rank-sum test (`stats.rs:198`). |
| `crossdb/testing/crossdb-bench/src/harness/machine.rs` | The fingerprint and class (`Fingerprint::collect`, `machine.rs:186`; `class`, `machine.rs:221`), and the noisy check (`MachineState::noisy`, `machine.rs:325`). |
| `crossdb/testing/crossdb-bench/src/harness/compare.rs` | The trailing baseline (`baseline`, `compare.rs:81`) and the verdict (`judge`, `compare.rs:123`). |
| `crossdb/testing/crossdb-bench/src/harness/driver.rs` | Macro benchmarks: workloads, closed and open loops, the `Recorder` (`driver.rs:228`). |
| `crossdb/testing/crossdb-bench/src/session.rs` | One whole run: pin, priority, state, clock, suites, file, comparison (`execute`, `session.rs:116`). |
| `crossdb/testing/crossdb-bench/src/gate.rs` | The paired fio gate (`paired_verdict`, `gate.rs:254`). |
| `crossdb/testing/crossdb-bench/src/suites/` | The suites: `harness`, `prims`, `format`, `randread`. |
| `crossdb/testing/crossdb-bench-format/src/lib.rs` | `bench-result/1` and `bench-accepts/1`: records, strict parser, writer (`RunFile::parse`, `lib.rs:895`). |
| `crossdb/demos/crossdb-bench-demo/` | The visual demo. |
| `tools/Crossdock.BenchFormat/` | The C# reader of both formats (`RunFile.Parse`, `RunFile.cs:60`; strict UTF-8 in `Syntax.Decode`, `Syntax.cs:50`). |
| `tools/Crossdock.TermRecord/Charts/` | The history and bars charts (`BenchCharts.History`, `BenchCharts.cs:70`; `Bars`, `BenchCharts.cs:82`). |
| `tools/Crossdock.PostMerge/BenchTriage.cs`, `NightlyFailure.cs` | Linear: accept records, regression tickets, failed nights. |
| `.github/workflows/crossdb-bench.yml` | The nightly benchmarks and the demo job. |

#### Flow 1: one run, `crossdb-bench run --results <tree>`

1. `run_main` (`crossdb-bench/src/main.rs:420`) parses the flags into `session::Options` and the suite list.
2. `session::execute` (`session.rs:116`) pins the thread to CPU 0, raises the priority, reads the fingerprint and the machine state, and chooses the clock.
3. `runner::run` (`runner.rs:384`) measures the cost of timing nothing (`timing_overhead`, `runner.rs:372`), warms up each benchmark until its round means agree, then runs 528 rounds, shuffling the benchmarks' order in each round with the recorded seed. Each round's time, minus the overhead, divided by the batch size, is one sample.
4. Each benchmark's samples become a median and a p99, each with an exact 99% interval.
5. `session::execute` reads the machine state again; a machine more than 10% busy before or after makes the run noisy.
6. `results::run_file` (`results.rs:89`) builds the `RunFile`. With `--fio`, the paired gate's record is added.
7. With `--results`, the class's earlier runs and its `accepts.txt` are loaded, `compare::compare` gives each benchmark a verdict, and the file is written once (`create_new`: a stored run is never overwritten).
8. `metric_lines` (`session.rs:170`) prints one `metric=bench.result` line per benchmark and one `event=bench.verdict` line per verdict (rule 8, decision 16).

#### Flow 2: the nightly

1. At 04:17 UTC, `crossdb-bench.yml` plans the runners (the self-hosted leg only when `CROSSDB_BENCH_SELF_HOSTED` is `true`).
2. Each leg checks out the `bench-results` branch read-only, runs every suite with `--results`, and uploads its new run file. Its last step, "Verdict", fails the leg on a regression or a failed gate.
3. The store job, the only one with `contents: write`, runs `bench-decisions` (closed Linear tickets become accept records), commits every new run file in one commit, pushes, then runs `bench-triage` (each flagged benchmark opens or comments on its ticket, with a chart).
4. If the scheduled run failed for any other reason, `report-failure` files it as "DB nightly failed: CrossDB benchmarks", to be looked at the next day.

#### Flow 3: accepting a regression

A flagged benchmark gets the ticket "DB perf: regression in <benchmark> on <class>". The comment ends with a marker line, `` `bench-triage run=<id> class=<class> name=<benchmark>` ``. Closing the ticket as Done with the label "Accepted regression" makes the next nightly append an `accept` record for each marked run to the class's `accepts.txt`. From then on, `compare::baseline` counts those runs as accepted and restarts the window from them. Canceled means "not a regression"; plain Done means it was fixed in code, so the flagged run stays out of the baseline.

### 2. Designs and why

#### Two kinds of benchmark

A throughput benchmark times a batch calibrated to about 1 ms and divides by the batch size, so even a 5 ns operation is measured far above the clock's resolution. A latency benchmark times each operation alone, which is what p99 latency means, but only when the operation is at least 10 times longer than the clock's read cost or resolution. Shorter ones are refused with a reason, not measured wrongly. The alternative, one kind for everything, either hides tail latency or measures the clock.

#### Exact intervals, no bootstrap

The median's and p99's 99% intervals come from order statistics: the number of samples below the true quantile is binomial, so two ranks bracket it with a known probability (`quantile_interval`). This holds for any distribution, which matters because timings are skewed and heavy-tailed. A bootstrap interval is approximate and needs resampling. The run has 528 rounds because that is the fewest samples for which p99 has a 99% interval (`min_samples(0.99, 0.99, …) == 528`, a unit test in `stats.rs`).

#### Shuffled rounds instead of one benchmark at a time

Running benchmark A for a minute and then B lets a slow drift (heat, a background job) land on one of them. Every round runs every benchmark once, in a freshly shuffled order, so drift spreads over all of them and no benchmark always follows the same neighbour.

#### The verdict: size and significance

A regression must be both large (median more than 5% slower than the pooled baseline median) and significant (a one-sided permutation test, p ≤ 0.01). Size alone flags noise on a shared runner; significance alone flags 0.3% changes nobody cares about. Large but not significant is `watch`. A noisy run is stored but not judged.

#### Planted slowdowns

`--plant <benchmark>=10%` spins inside the timed region for 10% of the operation's warm-up median. The slowdown is real work, measured like any other, so the demo shows the gate catching an actual 10% slowdown. A planted run never becomes part of a baseline.

#### Results on an orphan branch

Run files live on `bench-results`, a branch with no shared history with `main`, one folder per class. Storing them there keeps `main` small, gives every run a commit, and lets the nightly read the baseline with a plain checkout. One job pushes, so legs never race.

#### A class from hardware only

The class is the OS, architecture, physical and logical cores, memory, and a hash of the CPU and disk models. Kernel build, rustc and microcode are recorded but not in the class, so a routine OS update doesn't start a new baseline. The logical core count comes from `crossdb_sys::machine::logical_cores`, not `std::thread::available_parallelism`, because the harness pins its thread first and the standard library then counts one CPU on Linux (decision 50).

#### Performance cores (JAM-1000)

`crossdb_sys::machine::performance_cores` (`crossdb/crates/crossdb-sys/src/machine.rs:67`) returns one logical CPU per physical core of the fastest core type, the lowest-numbered of each core, in the form `crossdb_sys::thread::pin_current_thread` takes. Benchmarks that need each thread on its own fast core (the MVCC spike, JAM-954) pin to these. Each OS lists its CPUs with a rank (`imp::cpus`), and one shared function keeps the highest rank and one CPU per core (`fastest_one_per_core`, `machine.rs:120`). `performance_core_cpus` (`machine.rs:83`) returns every logical CPU of those cores instead, both SMT siblings of each two-thread performance core, sorted (`fastest_all`, `machine.rs:112`; requested by Lane 4 for the JAM-954 spike, decision 5):

- **Windows:** the rank is the core's `EfficiencyClass` from `GetLogicalProcessorInformationEx(RelationProcessorCore)`; a higher class is a faster core ([PROCESSOR_RELATIONSHIP](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-processor_relationship)). Only cores in the calling thread's processor group (`GetThreadGroupAffinity`) are returned, because `pin_current_thread` names a CPU within that group (decision 1). The record parser (`parse_core_records`, `machine.rs:174`) is shared with `physical_cores` and `logical_cores`.
- **Linux:** on hybrid Intel, membership of `/sys/bus/event_source/devices/cpu_core/cpus`, the performance cores' PMU ([intel-hybrid.txt](https://github.com/torvalds/linux/blob/master/tools/perf/Documentation/intel-hybrid.txt)); else `cpu_capacity` when every CPU has one (Arm big.LITTLE and similar, [sysfs-devices-system-cpu](https://www.kernel.org/doc/Documentation/ABI/testing/sysfs-devices-system-cpu)); else one rank for all (decision 2). Cores are (`physical_package_id`, `core_id`) pairs.

On the development laptop (Core Ultra 9 185H) Windows returns `[0, 10, 12, 14, 16, 18]`: its six two-thread cores have class 1, and its ten single-thread cores class 0. WSL2 shows no hybrid information, so it returns one CPU per virtual core.

### 3. Stack concepts

- **`std::hint::black_box`** keeps the compiler from deleting a benchmark's work whose result is unused. [Documentation](https://doc.rust-lang.org/std/hint/fn.black_box.html).
- **Inline assembly (`asm!`)** reads the CPU counter, since `std` has no API for it; each `unsafe` block carries a `SAFETY` comment (rule 15). [The Rust Reference: inline assembly](https://doc.rust-lang.org/reference/inline-assembly.html).
- **`std::time::Instant`** is the fallback clock: monotonic, with an OS-dependent resolution. [Documentation](https://doc.rust-lang.org/std/time/struct.Instant.html).
- **`std::thread::available_parallelism`** estimates the parallelism the calling program can use; its documentation lists affinity masks and cgroup quotas among what it takes into account on Linux, which is why the class doesn't use it. [Documentation](https://doc.rust-lang.org/std/thread/fn.available_parallelism.html).
- **Trait objects (`Box<dyn FnMut(u64)>`)** let a suite hold benchmarks with different bodies in one list, at the price of an indirect call per round. [The Rust Book, chapter 18.2](https://doc.rust-lang.org/book/ch18-02-trait-objects.html).
- **`System.Text.UTF8Encoding(false, true)`** in C#: no byte order mark, and throws on invalid bytes, so the C# reader rejects what the Rust reader rejects. [Documentation](https://learn.microsoft.com/dotnet/api/system.text.utf8encoding.-ctor).
- **GitHub Actions job conditions:** `needs.<job>.result`, `always()` and `contains(needs.*.result, 'failure')` decide when the store and failure jobs run. [Expressions](https://docs.github.com/actions/reference/workflows-and-actions/expressions).

### 4. Change it yourself

#### A. Add a benchmark to a suite

1. Open the suite, for example `crossdb/testing/crossdb-bench/src/suites/format.rs`.
2. Add `Benchmark::throughput("name", elements, bytes, move |n| { for _ in 0..n { black_box(work()); } })`, or `Benchmark::latency` for one operation per sample. Add `.bounded_by("<limit benchmark>")` if a hardware-limit benchmark bounds it.
3. Run `cargo run --release -p crossdb-bench -- run --suite format --quick` from `crossdb/` and read its line.
4. The new name has no baseline: its verdict is `no-baseline` until three accepted nightly runs exist.

#### B. Change the regression threshold for one benchmark

`CompareConfig::thresholds` (`compare.rs:35`) maps a benchmark's full name (`suite/name`) to its own threshold; any benchmark not in it uses `threshold`, 5%. Add an entry in `CompareConfig::default` (`compare.rs:41`), run `cargo test -p crossdb-bench --lib compare`, and record the decision in the ticket's proof, since the threshold is a design decision (decision 11).

#### C. Add a field to the result file

The format is a rule 14 format: the field goes on the wiki page [CrossDB Bench Result Format](CrossDB-Bench-Result-Format) first, then into a new version (`bench-result/2`), with new golden files. Both readers change: `crossdb-bench-format/src/lib.rs` and `tools/Crossdock.BenchFormat/`. `crossdb-policy formats` fails if a golden file changes without a new version.

### 5. Explain it

#### 2-minute version

Benchmarks lie easily: the machine is busy, the CPU warms up, the clock costs time itself. DB 9 is the harness every CrossDB benchmark uses. It picks the cheapest clock the machine has, subtracts what timing itself costs, warms each benchmark up until it's stable, and then runs 528 rounds in a shuffled order so drift is shared. Each result comes with an exact 99% confidence interval. Every night, GitHub runs all the suites on three kinds of machine and compares each result with the last seven good runs of the same machine class. A slowdown of more than 5% that is also statistically significant opens a Linear ticket with a chart. On a fresh GitHub VM, two runs agreed within 1.65%, and a planted 10% slowdown was caught with p = 0.0001.

#### 10-minute version

Add to the 2-minute version:

- **Two kinds of measurement.** Throughput benchmarks time 1 ms batches, latency benchmarks time single operations, and a latency benchmark too short for the clock is refused.
- **Machine classes.** Results are compared only within a class, built from the hardware, so a laptop never judges a server.
- **The noisy rule.** A machine more than 10% busy before or after the run makes it noisy, and noisy runs aren't judged.
- **Storage and decisions.** Run files are plain text in a versioned format, stored on an orphan branch. Decisions on flagged runs come back from Linear as accept records, so accepting a slowdown is one ticket state change and is auditable.
- **The fio gate.** CrossDB's 4 KiB random reads run in 9 pairs with fio, the reference I/O tool, and must reach 80% of fio's speed, judged by an exact rank-sum test.
- **Failures.** A night that fails for any other reason files its own ticket.

### 6. Q&A drill

1. **Why not Criterion.rs?** Rule 12: nothing third-party ships, and the harness is our own code. A comparison with Criterion.rs and Google Benchmark is JAM-974.
2. **Why 528 rounds?** It's the smallest sample size for which the p99 has an exact 99% interval from order statistics; fewer would leave p99's interval undefined.
3. **Why the median and not the mean?** A few interrupted rounds can move the mean a lot and the median hardly at all; exact intervals exist for any quantile.
4. **How do you know the significance test doesn't cry wolf?** `the_permutation_test_rarely_flags_no_change` simulates runs with no change and checks the false-alarm rate; `the_permutation_test_flags_a_ten_percent_slowdown` checks that it catches the planted case.
5. **What stops a slow drift from becoming the baseline?** Only accepted runs enter the baseline, and the threshold is compared with the pooled median of the last 7. A drift of a few percent per night would show as `watch`, then `regression` once it passes 5%. Not tested over many nights yet.
6. **What if the runner is a noisy shared VM?** Its class's runs are noisier, so fewer reach significance, and machines that are busy before or after a run are marked noisy. The self-hosted runner, once registered, is the authoritative gate (decision 9).
7. **What was wrong with the first VM recording?** The harness pins its thread before reading the fingerprint, and `available_parallelism` then counts one CPU on Linux, so the class said `2c1t` on a 2-core, 4-thread VM. The class now uses the OS's count of hardware threads.

### 7. Glossary

- **Machine class:** the hardware key results are compared within, for example `linux-x86_64-2c4t-16g-f6d020d8`.
- **Trailing baseline:** the last 7 accepted runs of the class for one benchmark.
- **Round:** one pass over every benchmark of the run, in a shuffled order.
- **Overhead:** the measured cost of timing nothing, subtracted from every sample.
- **Limit benchmark:** a benchmark of the hardware limit (for example CRC32C alone over the same bytes) that bounds another; charts show the ratio.
- **Verdict:** `pass`, `watch`, `regression`, `faster`, `noisy` or `no-baseline`.
- **Planted slowdown:** extra spinning inside the timed region, to prove the gate catches it.
- **Accept record:** a line in `accepts.txt` saying a flagged run was accepted or was not a regression, with its ticket.
- **Order statistic:** the k-th smallest sample; exact quantile intervals are pairs of them.
- **Permutation test:** shuffles the pooled samples many times to see how often a difference this large happens by chance.
- **Wilcoxon–Mann–Whitney rank-sum test:** compares two groups by the ranks of their values; used for the fio gate's 9 pairs.

### 8. Exercises (with answers)

1. **Run the harness suite and read the overhead.** From `crossdb/`: `cargo run --release -p crossdb-bench -- run --suite harness`. *Answer:* the `run` line shows `overhead_ns`; `harness/timed empty batch` against `harness/clock read pair` is the harness's own cost against its limit (on the dev desktop, 33.9 ns against 30.6 ns; JAM-977).
2. **Make a planted slowdown that isn't flagged.** Run `crossdb-bench run --suite format --results <dir>` four times, then once more with `--plant "format/check + match [hw, 4KiB]=3%"`. *Answer:* 3% is below the 5% threshold, so that benchmark's verdict is `pass` (a quiet machine is needed; a busy one gives `noisy`).
3. **Break the parser on purpose.** In a copy of a golden run file, change `crossdb-bench-result 1` to `crossdb-bench-result 2` and parse it with `RunFile::parse`. *Answer:* it's rejected on line 1, because version 2 doesn't exist.
4. **Watch the class change.** In `machine.rs`, replace `logical_cores()` with `std::thread::available_parallelism()` and run `cargo test -p crossdb-sys pinning_the_thread`. *Answer:* that test still passes, since it tests `crossdb-sys`; but on Linux `crossdb-bench run` prints a class with `1t`, as the first VM recording did.

## DB 10: format and protocol specification policy

DB 10 (JAM-737) made rule 14 ("formats are forever") checkable:
- **the policy**, on [CrossDB Storage Format, "Format policy"](CrossDB-Storage-Format#format-policy);
- **a registry** of every format version, `formats.txt`;
- **the shared framing code** every file and page will use, `crates/crossdb-prims/src/format.rs`;
- **a golden-file harness**, `testing/crossdb-golden`;
- **a format gate** in the policy tool, `tools/crossdb-policy/src/formats.rs`;
- **a benchmark**, `testing/crossdb-bench/src/format.rs`;
- **a demo**, `demos/crossdb-format-demo`.

The design as built is on [CrossDB Architecture](CrossDB-Architecture#formats-db-10). The wire protocol's rules are on [CrossDB Wire Protocol](CrossDB-Wire-Protocol) (planned, DB 51).

### 1. Code map and flow

#### Where to start reading

| Read | Why |
| -- | -- |
| `formats.txt` | The registry: one line per format version, seven fields, documented in its header. |
| `crates/crossdb-prims/src/format.rs:368` (`PagePrefix::read`) and `:376` (`read_fast`) | The check every page read runs: the fast path and its fallback. |
| `crates/crossdb-prims/src/format.rs:413` (`read_reference`) | The field-by-field reader that names the first problem's offset and field. |
| `crates/crossdb-prims/src/format.rs:172` (`Checksum::compute`) and `:195` (`verify`) | The checksum over a unit with its 8-byte slot left out. |
| `crates/crossdb-prims/src/format.rs:476` (`VersionTable::decode`) | Version dispatch: entry `v - 1` decodes version `v`. |
| `crates/crossdb-prims/src/format.rs:526` (`EPOCHS`), `:548` (`writable_version`), `:564` (`access`) | Write epochs, and whether a binary may write a file, only read it, or must refuse it. |
| `crates/crossdb-prims/src/format.rs:667` (`count`) and `:701` (`stats`) | The per-thread counters of reads, writes and upgrades per format version. |
| `testing/crossdb-golden/src/lib.rs:710` (`check_all_with`) and `:637` (`GOLDEN`) | The harness: walk the registry, check `DIGESTS`, run each format's check. |
| `tools/crossdb-policy/src/formats.rs:492` (`check`) | The static checks of the registry and the golden directories. |
| `tools/crossdb-policy/src/formats.rs:696` (`check_changes`) | The comparison with a base commit: frozen golden files, source changes, trailers. |
| `.github/workflows/crossdb.yml`, step "Format gate (rule 14)" | How CI fetches the base commit and runs the gate. |

#### Flow 1: reading one page

`PagePrefix::read(bytes, Checksum::Crc32c, base)` (`format.rs:368`):

1. `read_fast` (`:376`) takes the first 16 bytes as two `u64` words: the checksum slot, and `page_type | version << 16 | page_len << 32`.
2. It computes every field check as a `bool` and joins them with `|`: version 0, `page_len` below 16, not a multiple of 8, or longer than `bytes`. `|` on `bool` does not short-circuit, so this is one branch.
3. It computes the CRC32C of the page from byte 8 on. When `bytes` is exactly the page, the length comes from the slice, not from the loaded `page_len`. It then compares the result with the slot. A `crc32c/1` slot whose high half is not zero never equals the zero-extended CRC, so that check needs no extra branch.
4. If anything failed, `read` calls `read_reference` (`:413`, `#[cold]`, `#[inline(never)]`). It checks the fields one at a time and returns the first problem as a `FormatError` with the offset (`base` plus the position) and the field name.
5. The caller passes `prefix.version` to its page type's `VersionTable::decode` (`:476`), or `match`es on it.

#### Flow 2: the format gate on a pull request

1. CI's "Format gate (rule 14)" step fetches the PR's base commit at depth 1, deepens the head by the PR's commit count, and runs `crossdb-policy formats --base <base sha> --github crossdb/`.
2. `run` (`formats.rs:813`) loads the workspace, reads `formats.txt` and runs `check` (`:492`):
   - every field is valid, the crate is a member, and the wiki page and its anchor exist;
   - the golden directory exists and its `DIGESTS` lists every file with the right length and XXH64 (`check_digests`, `:344`);
   - no golden file sits outside a registered directory.
3. `Git::locate` (`:632`) asks git for the repository root and the workspace's path in it (`crossdb/`). `check_changes` (`:696`) then reads `git diff --name-status -z -M <base> HEAD` (`parse_name_status`, `:569`):
   - a modified or deleted golden file fails;
   - a golden file moved without changing its bytes (`R100`) passes;
   - a `DIGESTS` file that only grew at its end passes (`digests_grew`, `:686`);
   - a change to a format's source files fails unless the same diff touches its wiki page and golden directory, or a commit since the base has the trailer `Format-unchanged: <id>/<version> <reason>` (`trailers`, `:670`).
4. Each finding prints a GitHub annotation on the PR's diff, and the step fails.

#### Flow 3: the golden harness

`check_all` (`testing/crossdb-golden/src/lib.rs`) reads the registry. For each format version it finds the entry in `GOLDEN` with the same ID and version, runs `check_digests` on the directory, then the format's check:
- hash and varint lines of the shared vector file, recomputed;
- the SipHash reference files;
- the zigzag, FastLanes and sequential bit-packing files, decoded and compared with the values that made them;
- the runtime traces, decoded and rendered back to their `.txt`;
- the probe journals, recovered from a copy.

A registered version with no check, or a check with no registry line, fails.

### 2. Designs and why

All of these were approved by the user on 2026-12-08. The decision numbers refer to `docs/proof/JAM-737.md`.

#### Versions at three levels, write epochs and finalize

*Problem:* a database file outlives the binary that wrote it, and an upgrade must be safe to roll back.

*Design:* file, page and record versions (decision 2).
- A file's header holds its **write epoch** (4d): the set of versions it may be written in.
- A new binary keeps writing the previous epoch's versions until an operator runs a logged **finalize**. Until then, the previous release can still open the file (3).
- After finalize, units are upgraded as they are written. A background rewriter does the rest (4, 4b). It is specified now and built in DB 17 (4c).

*Rejected:* one version per file, where every page change would have to rewrite the whole file.

*Trade-off:* every reader must keep every old version's decoder forever. Golden files enforce that.

#### One checksum slot at a fixed offset

*Problem:* every unit must detect corruption, and the code that checks it should be shared.

*Design:* an 8-byte slot at a fixed offset (5b).
- `crc32c/1` goes in the low half, with zeros above. A format may use `xxh3-64/1` instead, with a written reason (5c).
- The checksum covers every other byte of the unit, computed with the slot left out (`compute`, `format.rs:172`).

*Rejected:* a trailer checksum at the end of the unit, whose position depends on the unit's length.

*Trade-off:* 4 unused bytes in each CRC32C slot.

#### The fast path and the reference reader

*Problem:* the header check runs on every page read. The approved target is no measurable cost beyond the CRC32C itself (14).

*Design:* `read_fast` does one combined branch and the checksum comparison. `read_reference` is called only for a page that fails, and builds the exact error. The test `the_fast_page_read_agrees_with_the_reference` (`format.rs:733`) checks both on 20,000 random and damaged pages.

*Measured:* with `crossdb-bench format` (runs 4–10 of the final code, Windows, CPU 0), the median overhead over the CRC32C of a 4 KiB page was 1.76–5.13 ns through the reference reader and 0.70–6.33 ns through the fast path; the fast path was lower in 6 of the 7 runs. It is still measurable at 4–16 KiB (decision 24, tech-debt ticket JAM-941). The runs are in `docs/proof/media/JAM-737/`.

*Rejected:* one reader that builds rich errors inline. At 4 KiB it was the slower of the two in 6 of the 7 runs of the final code (runs 4–10); run 4 was the exception.

*Trade-off:* two readers to keep in step, which the differential test enforces.

#### `match` and a table of decoders

*Problem:* dispatch from a version to its decoder (14b).

*Design:* both are available. `VersionTable` (`format.rs:476`) is a static slice of `fn` pointers; a caller may also `match` on the version. Both are benchmarked. At 4 KiB in run 3 their overheads over the CRC32C were 2.51 and 2.82 ns, and their 99% intervals overlap (`format-bench-run3-fused.md`). This benchmark does not separate them, so both are kept.

#### Per-thread counters

*Problem:* count reads, writes and upgrades per format version (11) at no measurable cost.

*Design:* each thread owns a block of `AtomicU64` counters and is their only writer. `count` (`format.rs:667`) does a load and a store with no locked instruction. `stats` (`:701`) sums every block, including blocks of threads that have exited.

*Measured:* one `count` took 1.52–1.79 ns (median) in the benchmark runs.

*Rejected:* a shared `fetch_add`, which needs a locked instruction and contends between cores.

#### Golden files frozen in git

*Problem:* "every later version must read every released version's golden files" needs files that cannot change (6, 7).

*Design:* each golden directory has a `DIGESTS` file of whole-file XXH64 lines (23), and `crossdb-policy formats --base` checks git history against it (8). A whole-file CRC32C was rejected because of the CRC residue property. The test `a_whole_file_crc32c_cannot_see_changes_to_self_checksummed_blocks` (`testing/crossdb-golden/tests/golden.rs`) shows two different files with the same whole-file CRC32C.

*Rejected:* digests alone, without git. They would catch a changed file, but not a deleted directory or a changed `DIGESTS` file.

### 3. Stack concepts

- **`#[cold]` and `#[inline(never)]`.** `#[cold]` hints that a function is unlikely to be called. Together with `#[inline(never)]`, it keeps the error-building code out of the inlined fast path ([codegen attributes](https://doc.rust-lang.org/reference/attributes/codegen.html)).
- **Non-short-circuit `|` on `bool`.** `a | b` evaluates both operands, unlike `a || b`. The compiler can then join the checks into a single branch ([operator expressions](https://doc.rust-lang.org/reference/expressions/operator-expr.html#arithmetic-and-logical-binary-operators)).
- **`slice::first_chunk`.** Returns `Option<&[T; N]>`: the first `N` elements as an array reference, or `None` if the slice is shorter ([std docs](https://doc.rust-lang.org/std/primitive.slice.html#method.first_chunk)).
- **`thread_local!` with `Arc` blocks.** Each thread's counter block is created on its first use and registered in a global list, which keeps it after the thread exits ([thread_local!](https://doc.rust-lang.org/std/macro.thread_local.html)).
- **`git diff --name-status -z -M`.** Lists changed paths separated by NUL bytes, with a status letter. Renames are reported as `R<score>`, where `R100` means the content is identical ([git diff](https://git-scm.com/docs/git-diff)).
- **Commit trailers.** `Key: value` lines at the end of a commit message ([git interpret-trailers](https://git-scm.com/docs/git-interpret-trailers)). `crossdb-policy` reads `Format-unchanged:` lines from `git log --format=%B <base>..HEAD`.

### 4. Change it yourself

#### A. Add a new version of a format

1. Write the new version's section on its wiki page first (rule 14).
2. Add a line to `formats.txt`, add an epoch to `EPOCHS` in `crates/crossdb-prims/src/format.rs`, and add the new ID to `FORMATS` if the format is new.
3. Write the golden files into `<crate>/golden/<id>/v<N>/`, then run `cargo run -p crossdb-policy -- formats --write-digests` from `crossdb/`. It only appends lines.
4. Add the version's check to `GOLDEN` in `testing/crossdb-golden/src/lib.rs`.
5. Run `cargo run -p crossdb-policy -- formats --base origin/main` and `cargo test -p crossdb-golden`.

#### B. Change a format's source without changing its bytes

For example, rename a variable in `crates/crossdb-prims/src/varint.rs`. Add this trailer to a commit on the branch:

```
Format-unchanged: leb128/1 variable rename
Format-unchanged: zigzag/1 variable rename
```

Without the trailers, `crossdb-policy formats --base origin/main` fails with one finding per format whose source changed.

### 5. Explain it

#### 2-minute version

A database's files outlive its code, so CrossDB never changes a byte format in place. A change makes a new version, and every binary must still read every old one. DB 10 turned that rule into checks a machine runs:
- every format version is listed in a registry, with its specification page and a frozen set of golden files;
- a test decodes every golden file on every build;
- CI rejects a pull request that edits a committed golden file, or changes a format's code without touching its specification and golden files.

Files carry a write epoch, so a new release can be rolled back until an operator finalizes the upgrade. The header check every page read will run was measured against the CRC32C it contains. From 32 KiB up it is within noise in most runs; at 4–16 KiB a gap of about 2–3 ns remains, with its own ticket.

#### 10-minute version

Add to the above:
- why a whole-file CRC can't be the golden digest (the residue property);
- how the gate tells a moved file from a changed one (`R100`);
- why there are two page readers and how the differential test keeps them equal;
- how the benchmark gets a 99% interval without assuming a distribution, using order statistics of paired differences;
- why the rewriter's "undo" means pausing it rather than reversing pages.

### 6. Q&A drill

1. **Why not let a new binary write its newest format right away?** A rollback to the previous release would then find pages it can't read. Writing the previous epoch's versions until finalize keeps a one-release rollback safe.
2. **What does finalize change on disk?** The file header's write epoch, and from DB 16 on a WAL record of it. Old pages stay as they are until they are written again or the rewriter reaches them.
3. **Why XXH64 for `DIGESTS` and CRC32C in pages?** In a page, CRC32C is the default because it detects corruption and has a hardware instruction. A whole-file CRC over self-checksummed blocks depends only on the block lengths, so the golden digest uses XXH64.
4. **How does the gate know a golden file was only moved?** `git diff -M` reports `R100` for a rename with identical content. Any other status on a golden file fails.
5. **What stops someone from editing a `DIGESTS` file to match an edited golden file?** `DIGESTS` is itself under the frozen-file check. It may only grow at its end, and the edited golden file fails on its own.
6. **How is the fast page reader proven correct?** It returns the same result as the reference reader on 20,000 random and damaged pages, through both checksum algorithms. On any failure it calls the reference, so errors come from one place.
7. **Why order statistics for the benchmark interval?** They need no assumption about the distribution of timing noise, which is skewed by interrupts and frequency changes. Only independence of the rounds is assumed.

### 7. Glossary

- **Format ID / version:** `<id>/<version>`, for example `seq-pack/1`. It names a byte layout that never changes.
- **Registry:** `crossdb/formats.txt`, one line per format version.
- **Golden directory / golden file:** the frozen sample files of a format version, which every later binary must read.
- **`DIGESTS`:** the list of a golden directory's files, each with its length and whole-file XXH64.
- **Write epoch:** a numbered set of writable versions, one per format; each file records its own.
- **Finalize:** the logged operator command that raises a file's write epoch to the binary's own.
- **Upgrade-on-write:** writing a unit in the new epoch's version when it is written anyway.
- **File prefix / page prefix:** the shared first 32 bytes of every file and first 16 bytes of every page.
- **Checksum slot:** the 8 bytes in a prefix that hold the unit's checksum.
- **`Format-unchanged:` trailer:** a commit-message line that declares a source change leaves a format's bytes unchanged.
- **Residue property (CRC):** a block followed by its own CRC always leaves the CRC register in the same state.

### 8. Exercises (with answers)

1. **Edit a golden file.** From `crossdb/`, change the last character of the first line of `crates/crossdb-prims/golden/zigzag/v1/zigzag.txt` from `f` to `e`, then run `cargo run -q -p crossdb-policy -- formats`. What does it report?
   *Answer:* one finding, `crates/crossdb-prims/golden/zigzag/v1/DIGESTS:2: zigzag.txt is len=9768 xxh64=<new digest>, DIGESTS says len=9768 xxh64=4588365c336b0914: a golden file was changed`. With `--base origin/main` after a commit, it also reports `a committed golden file was changed since ...` (the demo's part 3). Undo the change.
2. **Break a decoder on purpose.** Read the test `a_broken_seq_pack_decoder_names_file_offset_and_field` in `testing/crossdb-golden/tests/golden.rs`. Why is the offset the start of the 5-bit run plus `7 * 5 / 8`?
   *Answer:* value `j` of a `W`-bit run starts at bit `j·W` of the run, so its first byte is at `j·W / 8`. For value 7 of the 5-bit run that is byte 4 of the run, which starts after the runs of widths 0 to 4. The demo prints offset 1254.
3. **Read an interval.** With 11 rounds, which order statistics give a 99% interval for the median of the differences, and what is its exact coverage?
   *Answer:* only the minimum and maximum: `1 - 2 × P(Binomial(11, 1/2) ≤ 0) = 1 - 2/2048 = 0.99902`. The next pair gives 0.98828, below 99%. That is why `crossdb-bench format` runs 31 rounds, where the 8th and 24th values give 0.99667 (test `the_interval_has_the_coverage_it_reports`).

## DB 17a: the data-directory lock

DB 17a (JAM-953) makes a data directory belong to one open `Storage` at a time. A second open, from another process or the same one, is refused with an error that names the holder. This is an MVP ticket under rule 22, so this chapter is short. The fuzz target, the rule 19 review and the cost measurement are machinery (JAM-1012).

### 1. Code map and flow

Start at `Storage::open` (`crates/crossdb-io/src/storage.rs`). After the self-test passes (or `Warn` lets it through), it calls `take_lock` (`storage.rs:292`):

1. `open_lock_file` (`storage.rs:332`) opens `<dir>/crossdb.lock` (`LOCK_FILE`, `storage.rs:25`) for reading and writing, creating it if needed. On Windows the share mode allows other readers and writers but not deletion.
2. `crossdb_sys::lock::try_lock` (`crates/crossdb-sys/src/lock.rs:42`) tries once to lock byte `LOCK_BYTE` (2^62, `lock.rs:22`):
   - Linux: `ofd_lock_byte` (`crates/crossdb-sys/src/linux.rs:377`), `fcntl(F_OFD_SETLK)` with a `struct flock`;
   - Windows: `lock_byte` (`crates/crossdb-sys/src/windows.rs:551`), `LockFileEx`. `FileLock`'s `Drop` (`lock.rs:57`) calls `unlock_byte` before the handle closes.
3. **Locked:** the holder writes its `HolderRecord` (`crates/crossdb-io/src/holder.rs`, `encode` at line 101) with `write_record` (`storage.rs:347`). The `FileLock` is kept in `Storage`'s shared `Inner`, so the lock lives until the last clone, and every `DurableFile` made from it, is dropped.
4. **Held:** `read_record` (`storage.rs:355`) reads at most 569 bytes and decodes them (`decode`, `holder.rs:126`). `take_lock` emits `storage.in_use` and returns `OpenError::InUse { holder }` (`storage.rs:325`), where `holder` is `None` if the record does not decode.

The start time is shown by `utc_civil` (`holder.rs:310`), built on Hinnant's `civil_from_days` (`holder.rs:294`).

### 2. Designs and why

- **The OS lock decides; the record only names.** A lock dies with its holder, even on `kill -9`; a file does not. So a stale record never blocks an open, and a record that doesn't decode only loses the holder's name. Rejected: a PID file checked for a live process, because PIDs are reused and a check-then-create sequence races.
- **OFD locks on Linux, not `F_SETLK` or `flock`.** `F_SETLK` locks belong to the process, and closing *any* descriptor of the file drops them ([fcntl(2)](https://man7.org/linux/man-pages/man2/fcntl.2.html)), so an unrelated `open`/`close` of `crossdb.lock` elsewhere in the process would silently unlock the directory. OFD locks belong to the open file, which is also what makes a second `Storage::open` in the same process conflict. The user chose OFD over `flock` (decision 1).
- **One byte far past the data, on Windows.** `LockFileEx` locks are mandatory, so locking the record itself would stop a refused process from reading who holds it. Locking byte 2^62 leaves the record readable. Rejected: opening with no sharing, like the broker's `.lock`, because nobody else could read the record then.
- **Self-test first, then the lock** (decision 9). Storage the self-test refuses (NFS, SMB, tmpfs, FUSE) is refused for that reason, never for a lock the server cannot provide.
- **The record is a rule 14 format** in DB 10's framing: magic `CDBLOCK1`, `crc32c/1`, fixed fields, then two length-prefixed texts ([CrossDB Lock Holder Format](CrossDB-Lock-Holder-Format)).

### 3. Change it yourself

- **Add a field to the record.** That is a new format version: write `lock-holder/2` on the wiki page first, add a decoder for version 2 next to version 1 (version 1's golden files must still decode), put the new version in a new write epoch in `crossdb-prims::format::EPOCHS`, add golden files under `golden/lock-holder/v2`, and register the version in `formats.txt`. Run `cargo run -p crossdb-policy -- formats` and `cargo test -p crossdb-io -p crossdb-golden`.
- **Change what the refusal says.** Edit `HolderRecord`'s `Display` (`holder.rs`) and `OpenError`'s `Display` (`storage.rs`). The tests that compare text are in `holder.rs` and `tests/lock.rs`.

### 4. Explain it

*Two minutes.* "A CrossDB data directory can only be open in one process at a time. Opening it takes an operating-system lock on a file in the directory, and the OS drops that lock the moment the process ends, even if it crashes. The process that gets the lock writes a small checksummed record saying who it is, so a second process gets a useful error: 'in use by PID 4120 on db1, embedded, since 14:02 UTC'. That record is only a label: if the holder is killed, its record is still in the file, but the lock is gone, so the next open succeeds at once and overwrites it."

### 5. Exercises

1. **Run it by hand.** In one terminal, from `crossdb/`, run `cargo run -p crossdb-lock-demo -- hold ../lockdir`. In a second, run `cargo run -p crossdb-lock-demo -- open ../lockdir`. *Answer:* the second prints `refused: in use by PID … (embedded, …)`. Press Enter in the first terminal and run `open` again: it prints `opened`.
2. **Kill instead of exit.** Repeat exercise 1, but close the first terminal window (or `kill -9` the process) instead of pressing Enter. *Answer:* `open` succeeds at once, and `crossdb.lock` now holds the new process's PID.
3. **See the stale record ignored.** While nothing holds `../lockdir`, run `cargo test -p crossdb-io --test lock a_stale_or_unreadable_record_never_decides` and read the test. *Answer:* a record naming PID 1, and then plain garbage, both get replaced on open.

## DB 23: types, values, row-record/1 and row-key/1

DB 23 (JAM-750) gives CrossDB its type system: every type, its values and their bytes. It is an MVP ticket (rule 22): the storage engine (DB 13 onward), the catalog (DB 22) and the ORM store and index rows through it. The formats are specified on [CrossDB Storage Format](CrossDB-Storage-Format#values-and-types-db-23).

### 1. Code map and flow

All paths are under `crossdb/crates/crossdb-types/src/`.

- **A type name to a type.** `Type::parse` (`ty.rs:352`) tokenizes the name and resolves every alias (`BIGINT` → `INT64`, `NUMERIC(12,2)` → `DECIMAL(12, 2)`, `LIST<INT>` → `INT32 ARRAY`). `Type::descriptor` writes the code byte and parameters; `Type::decode_descriptor` (`ty.rs:185`) reads them back, refusing reserved codes and nesting deeper than 64.
- **Text to a value.** `Value::parse` (`value.rs:422`) reads a scalar's bare text with the scalar's own parser (`Decimal::parse`, `Date::parse`, ...) and a composite through a small cursor (`value.rs:906`). `Value::check` (`value.rs:155`) is the type check every encoder runs first: a `DECIMAL` at the column's scale and within its precision, the right element and field types.
- **A row to bytes.** `record::encode` (`record.rs:20`) checks each value, writes the 8-byte header and calls `write_body` (`record.rs:73`): the null bitmap, each fixed-width column at its aligned slot, the offset array, the variable data, zero padding to 8. Composites recurse through `write_variable` (`record.rs:187`): an array is an element block, which is the same body with m columns of one type.
- **Bytes back to a row.** `record::decode` (`record.rs:251`) walks the same layout in `Dec::body` (`record.rs:326`) and rejects every byte that is not where the format puts it, naming the offset and the field.
- **Values to a key.** `key::encode` (`key.rs:46`) writes each column's marker and `value_key` (`key.rs:178`); a `DESC` column's bytes are inverted. `escape` (`key.rs:105`), `float_key` (`key.rs:122`) and `decimal_key` (`key.rs:133`) are the three tricks that make bytes sort like values. `key::decode` (`key.rs:270`) reverses it, given the columns' types.
- **Times and zones.** `time/mod.rs` holds the tick-based types and their text; `time/tz.rs` looks zones up in the generated tables (`generated_tz.rs`, written by `crossdb/tools/crossdb-tzgen`). `Zone::local_to_utc` (`tz.rs:257`) applies the gap and overlap policy.

### 2. Designs and why

- **Tick-based times (.NET's model).** Every time is 100 ns ticks, so a value moves to and from .NET's `DateTime`, `DateOnly`, `TimeOnly` and `TimeSpan` with no conversion. PostgreSQL uses microseconds since 2000; that would lose .NET's last digit.
- **A key encoding separate from the record.** The record is for reading a row fast (fixed offsets, little-endian, aligned); the key is for comparing with `memcmp` (big-endian, sign flipped, escaped). One format can't do both, so CockroachDB's approach was taken for keys and SQL Server's FixedVar layout for rows.
- **Equality is key equality.** `DECIMAL` 1.0 and 1.00 have one key, every NaN has one key, and two time-zoned values at the same instant have one key. So "equal" means the same thing in an index, a join and `=`.
- **Exact or fail.** `DECIMAL` arithmetic never rounds silently (`checked_mul`, `decimal.rs:342`, drops only zero digits); rounding happens only in `rescale` (`decimal.rs:202`) with a named mode.
- **One float core for five widths.** `num/soft.rs` is generic over exponent and fraction width, so the same code that does binary128 and binary256 is tested against the CPU's own binary32 and binary64 arithmetic.
- **A UUIDv7 source trait.** The runtime has no wall clock (deterministic simulation needs control of time), so `UuidV7Generator` takes a `UuidSource`: the real clock and OS random bytes, or a seeded source.
- **Rejected:** a self-describing record (each value tagged with its type): the schema already knows the types, and tags would cost bytes on every row.

### 3. Stack concepts

- **Order-preserving encodings.** A big-endian unsigned integer's bytes compare like the number; flipping the sign bit does the same for two's complement; inverting a negative float's bits and flipping a positive one's sign bit does it for IEEE 754 ([IEEE 754-2019](https://standards.ieee.org/ieee/754/6210/), section 5.10's totalOrder is the same idea).
- **Prefix-free byte strings.** Text can contain `00`, so it is written with `00` → `00 FF` and ended by `00 01`: no encoded string is a prefix of another, so a key column always ends where the next begins ([CockroachDB `encoding.go`](https://github.com/cockroachdb/cockroach/blob/master/pkg/util/encoding/encoding.go)).
- **IEEE 754 rounding attributes.** roundTiesToEven, roundTiesToAway, roundTowardZero, roundTowardPositive and roundTowardNegative (IEEE 754-2019, section 4.3); .NET names the same five `MidpointRounding` members ([MidpointRounding](https://learn.microsoft.com/en-us/dotnet/api/system.midpointrounding)).
- **The IANA time zone database.** Rule, Zone and Link lines compiled by `zic` into transitions ([zic(8)](https://man7.org/linux/man-pages/man8/zic.8.html)); `crossdb-tzgen` does the same compilation in Rust.

### 4. Change it yourself

- **Add a type alias.** Add it to `NameParser::base` in `ty.rs` and a case to `aliases_resolve_to_canonical_types`; update the CrossQL Reference type table. Nothing stored changes.
- **Load a new tzdata release.** Add `crossdb/data/tz/<release>/` with its checksum in `crossdb/data/README.md`, point `crossdb-tzgen` at it, run `cargo run -p crossdb-tzgen -- generate`, then `cargo test -p crossdb-types --test time_zones`. Stored values don't change: they hold offsets, not zone names.
- **Change a byte of `row-record/1` or `row-key/1`.** Don't: rule 14. `tests/golden.rs` fails, and `crossdb-policy formats` fails on a changed source file without a new format version. A change is `row-record/2`, with a new golden directory.

### 5. Explain it

**2 minutes.** A database has to store numbers, text, dates and more, compare them and sort them. DB 23 defines every CrossDB type and two byte formats. The record format lays a row out like SQL Server does: a bitmap of NULLs, fixed-size values at fixed positions, then the variable-size ones. The key format makes index keys whose raw bytes sort exactly like the values, so a B-tree can compare keys with a plain byte comparison. Decimals are exact to 38 digits, floats go up to 256 bits in software, times use .NET's 100-nanosecond ticks, and time zones come from the IANA database compiled into the engine. Golden files pin every byte, and the .NET side checks itself against the same files.

**10 minutes.** Add: why the key and record formats are separate; how `DESC` is one XOR; how a decimal key writes the exponent first then the digits two per byte, so magnitude and digits both sort; why NaN sorts after infinity; how a gap in local time is resolved under Temporal's four policies; how UUIDv7's counter keeps values increasing when the clock goes back.

### 6. Q&A drill

- *Why can't a `JSON` column be a key?* Its text has no meaningful order; `DOCUMENT` equality is defined on the CrossQL page, but neither has a key encoding.
- *What happens to a `TIMESTAMP WITH TIME ZONE` offset in an index?* It is dropped: the key holds the instant only, so 10:00+01:00 and 09:00Z are one key; the record keeps the offset.
- *How is `-0.0` stored?* The record keeps every bit (−0, NaN payloads); the key makes it +0.
- *Why ticks, not microseconds?* To round-trip .NET values exactly.

### 7. Glossary

- **Canonical text:** the one text each value is written as.
- **Descriptor:** a type's bytes: its code and parameters.
- **Element block:** m values of one type laid out like a row's body.
- **FixedVar:** the record layout: fixed-width columns first, then variable-width ones through an offset array.
- **`ord-int`:** CrossDB's order-preserving code for a signed 64-bit integer.
- **ORDPATH:** a hierarchy label whose components sort depth-first.
- **Tick:** 100 nanoseconds.

### 8. Exercises (with answers)

1. Run `cargo run -q -p crossdb-types-demo -- encode "DECIMAL(10,2)" -1.5` and read the key. *Answer: `01 14 7e fe ef ff`: marker, negative tag, then the inverted exponent and digits.*
2. Encode `TEXT` `'a'` ascending and descending. Why is the descending key `fe 9e ff fe`? *Answer: every byte of `01 61 00 01` inverted.*
3. Change `escape` (`key.rs:105`) so it no longer writes `00 FF` after a `00` byte and run `cargo test -p crossdb-types`. *Answer: `keys_sort_in_value_order` fails on `TEXT` values containing NUL, and the golden test fails.*

## DB 24a: Unicode data, case, segmentation and collation names

JAM-947 split this work out of DB 24 (JAM-751) so the DB 24 spikes can start from `main`. It adds three things:
- the pinned Unicode 18.0.0 and CLDR 49 data;
- a generator that turns that data into Rust tables;
- the parts of `crossdb-unicode` that no spike decides: case mapping and folding, UAX 29 segmentation, and collation names, settings and versions.

Normalization, collation elements and sort keys came in DB 24 (the next chapter), as the proven designs; the spikes run after the MVP (rule 22).

### 1. Code map and flow

```
crossdb/data/unicode/18.0.0/        pinned UCD and UCA files (large ones in Git LFS)
crossdb/data/cldr/49/               pinned CLDR files: collation rules, parent locales, bcp47 keys, region validity,
                                    region aliases, likely subtags
crossdb/data/README.md              source, size and SHA-256 of every file; licences
        │  read by
        ▼
tools/crossdb-ucdgen/               (layer "tool": never shipped, depends on nothing in the engine)
  src/main.rs        generate | check
  src/ucd.rs         UCD text parsers: records, code points, ranges, RangeMap, UnicodeData, SpecialCasing, CaseFolding
  src/rules.rs       CLDR tailoring-rule parser (UTS 35 Part 5)
  src/cldr.rs        CLDR XML reader, locale inheritance, the shipped collations and their settings
  src/locale.rs      regions, region aliases, likely regions, parent locales, -u- types and value aliases
  src/emit.rs        writes Rust source
        │  writes
        ▼
crates/crossdb-unicode/src/generated/   mod.rs, props.rs, case.rs, collation.rs, locale.rs   (committed; CI checks them)
        │  used by
        ▼
crates/crossdb-unicode/src/
  table.rs           lookups in the generated tables (binary search)
  case.rs            to_lowercase / to_uppercase / to_titlecase / fold
  segment.rs         grapheme_boundaries / word_boundaries / sentence_boundaries
  ident.rs           is_id_start / is_id_continue / is_xid_start / is_xid_continue / is_pc (UAX 31, DB 24b)
  collation/mod.rs   Collation, Settings, Base, SqlSensitivity, Collation::resolve
  collation/bcp47.rs BCP 47 names
  collation/sqlserver.rs  SQL Server names
  collation/version.rs    CollationVersion, affected()
demos/crossdb-unicode-demo/             the visual demo
```

**Start reading** at `tools/crossdb-ucdgen/src/main.rs`, then `emit.rs` `generate` (`tools/crossdb-ucdgen/src/emit.rs:33`), then one generated file, for example `crates/crossdb-unicode/src/generated/collation.rs`.

**Flow 1: the tables.**
1. `cargo run -p crossdb-ucdgen -- generate` calls `emit::generate`. It first checks that the UCD ReadMe says "final data files for version 18.0.0", so a draft UCD can't slip in.
2. Each output file is built from the parsed data:
   - `props.rs`: the segmentation and casing properties as `(first, last, value)` ranges, and (DB 24b) the identifier classes `ID_START`, `ID_CONTINUE`, `XID_START`, `XID_CONTINUE` and `CONNECTOR_PUNCTUATION` as `(first, last)` ranges;
   - `case.rs`: the simple, special and conditional mappings and the three fold tables;
   - `collation.rs`: the shipped CLDR tailorings;
   - `locale.rs`: the valid regions, region aliases, likely regions and parent locales, the `co` types with their CLDR names, the value aliases, and the types each shipped locale has in CLDR.
3. `check` mode builds the same text in memory and compares it with the committed files, converting CRLF to LF first, because a Windows checkout may have CRLF. CI runs `check` on every push.

**Flow 2: lowercasing a string** (`crates/crossdb-unicode/src/case.rs`).
1. `to_lowercase(s, language)` calls `map`, which collects the characters into a `Vec<char>`. The conditional rules look both forward and back, so they need random access.
2. For each character, `push_mapped` (`case.rs:126`) tries three sources in order:
   1. the conditional mappings of SpecialCasing.txt, where the language matches and the context test `in_context` (`case.rs:57`) is true, or false for a negated rule;
   2. the unconditional special mappings, for example ß → "ss";
   3. the simple mapping of UnicodeData.txt.
3. `in_context` implements the contexts of Table 3-17 of the Unicode Standard: Final_Sigma, After_Soft_Dotted, More_Above, Before_Dot and After_I.

**Flow 3: word boundaries** (`crates/crossdb-unicode/src/segment.rs`).
1. `word_boundaries` gets each character's Word_Break value from the table.
2. `kept` (`segment.rs:126`) applies rule WB4: Extend, Format and ZWJ characters attach to the character before them, except after CR, LF or Newline.
3. The rules WB3 to WB999 then run in order at each position between kept characters. The first rule that matches decides break (÷) or no break (×).
4. Graphemes and sentences work the same way. Sentences have their own ignore rule (SB5).
5. Every context a rule looks at is computed in one pass before the loop, so each position costs O(1):
   - `ri_runs` counts the regional indicators ending at each position (GB12/GB13, WB15/WB16);
   - for sentences, `close`, `close_sp` and `close_sp_para` give the `SATerm Close* Sp* ParaSep?` contexts, and `next_stop` gives SB8's look-ahead.

   The first version rescanned these runs at every position. That made a period followed by 40,001 spaces take 1.72 s, which is quadratic; the independent review found it. `tests/segmentation_scaling.rs` now checks 200,000-character inputs.

**Flow 4: resolving a collation name** (`crates/crossdb-unicode/src/collation/`).
1. `Collation::resolve` (`collation/mod.rs:107`) first tries `sqlserver::parse`. It returns `None` unless the name starts with a known designator followed by `_`. Otherwise `bcp47::parse` (`collation/bcp47.rs:145`) handles the name.
2. `bcp47::parse` splits the name into subtags and reads the language, the optional region and the `-u-` keys. It rejects anything unsupported, with a reason.
   - The region goes through `canonical_region`: it is replaced if it is an alias, then checked against the valid regions.
   - Each key's value goes through the value aliases (`ks-primary` becomes `ks-level1`).
3. It picks the base order: DUCET, CLDR root, or a tailoring from `TAILORINGS`.
   - `shipped_locale` walks from `language_REGION` up the parent locales to the first locale CrossDB ships.
   - If that locale has the requested `co` type, it is used. If CLDR has the type for it but CrossDB doesn't ship it, the name is rejected. Otherwise the type falls back to `standard` (UTS 35 Part 5).
   - It then applies the settings: defaults, then the tailoring's own settings, then the keys in the name.
4. `Collation::version` hashes a canonical encoding of everything the order depends on (`collation/version.rs:38`).
5. `affected` (`version.rs:112`) resolves each recorded index's name again and compares the versions.

**Flow 5: identifier classes** (DB 24b, JAM-1020; `crates/crossdb-unicode/src/ident.rs`). CrossQL's identifier rule is `[\p{ID_Start}\p{Pc}] [\p{ID_Continue}]*` (`crates/crossdb-crossql/grammar/crossql-1.ebnf`): [UAX #31](https://www.unicode.org/reports/tr31/)'s default identifier syntax (UAX31-D1), with connector punctuation such as `_` added to Start, as UAX #31 section 2.4 lets a profile do.
1. `emit.rs` `props_file` reads `ID_Start` and `ID_Continue` from DerivedCoreProperties.txt with `ucd::property_file`, the same way it reads `Cased`. The file's comments give their derivation: ID_Start is `Lu + Ll + Lt + Lm + Lo + Nl + Other_ID_Start - Pattern_Syntax - Pattern_White_Space`; ID_Continue is ID_Start plus `Mn + Mc + Nd + Pc + Other_ID_Continue`, minus the same two. It reads `XID_Start` and `XID_Continue` the same way. UAX #31's default identifiers (UAX31-R1-1) use these: the ID classes modified for closure under NFKC (section 5.1), so a few characters whose compatibility decompositions would break an identifier are left out. For example U+037A GREEK YPOGEGRAMMENI is ID_Start but neither XID property, and U+0E33 THAI CHARACTER SARA AM is ID_Start but only XID_Continue. CrossQL 1's grammar names the ID classes; both pairs are provided.
2. In the same pass over UnicodeData.txt that collects the combining classes, it keeps the rows whose General_Category (field 2, `UnicodeDataRow::general_category` in `ucd.rs`) is `Pc`. Code points the file doesn't list are `Cn`, so they never have `Pc` (UAX 44, section 5.7.1). Unicode 18.0.0 has ten: U+005F, U+203F, U+2040, U+2054, U+FE33, U+FE34, U+FE4D to U+FE4F and U+FF3F.
3. `is_id_start`, `is_id_continue`, `is_xid_start`, `is_xid_continue` and `is_pc` call `table::id_start`, `id_continue`, `xid_start`, `xid_continue` and `connector_punctuation`: binary search over the ranges, like every other property here.
4. `tests/ident_data.rs` parses the two UCD files on its own and compares the five functions with them for every code point from U+0000 to U+10FFFF. A surrogate isn't a Rust `char`, so it can't be passed to the functions; for the 2,048 surrogates the test checks that the UCD gives none of them the property. It also checks each count against the file's `# Total code points` line: 158,739 for ID_Start, 162,100 for ID_Continue, 158,716 for XID_Start and 162,081 for XID_Continue.

The lexer that calls these (DB 35, JAM-762) is planned.

### 2. Designs and why

- **Generated tables, committed, checked in CI.**
  - Approved in the design round. The alternative was a `build.rs` that parses the UCD at compile time. That would make every build read the large LFS files and run the parser.
  - Committed tables keep builds fast and make every change to the data show up as a diff in review.
  - The `check` step is what keeps the committed tables honest: a hand edit or a stale table fails CI.
- **The generator stops on anything unknown.** An unknown casing context, a tailoring rule it can't parse, or a UCD that isn't final each stops it with an error. A Unicode upgrade then fails loudly instead of being silently misread. The cost is that each upgrade may need generator work, which is the intent.
- **Binary search over ranges.**
  - It is simple and obviously correct, and it is the reference the spike's candidates are tested against.
  - The faster layouts (two-stage tables, tries, perfect hashing) are spike JAM-942's job (rule 18). So `table.rs` is the one place the layout will change; callers use `table::gcb(c)` and friends.
- **Segmentation as ordered rules.**
  - Each `*_break` function is the UAX 29 rule list, top to bottom, with the rule number in a comment. That makes it easy to check against the standard.
  - The alternative, a precomputed state machine (as ICU does), is faster but much harder to review. That is a candidate for the performance work, not a correctness question.
  - The ignore rules (WB4, SB5) are done once up front, with `kept`, instead of inside every rule.
- **Case mapping in three tiers** (conditional, then special, then simple). This is the order the Unicode Standard's default case algorithms (section 3.13) imply: SpecialCasing entries override the simple mappings, and conditional entries apply only when their language and context match.
- **Collation names resolve to data, not strings.** `Collation` holds a base order, a `Settings` value and, for SQL Server names, a `SqlSensitivity`. The canonical name is kept for display. Anything that compares collations uses the version.
- **Exact SQL Server flags** (user decision). SQL Server distinguishes case, accent, kana, width and variation selectors independently. UCA strengths are a ladder, where each level includes all the levels above it, so they can't express `CS_AS` without `WS`. CrossDB therefore keeps the flags as they are and leaves their weight-level meaning to spike JAM-944. The rejected alternative was mapping to the nearest UCA strength and documenting the differences.
- **Versions are content hashes** (user decision).
  - The hash covers what the order depends on, not the name. So `nb` and `no`, or `de` and `und`, have the same version.
  - A hash of the name would trigger rebuilds when nothing changed, and would miss a change in the data under an unchanged name.
  - Inputs are length-prefixed (`field`, `version.rs:32`), so two different inputs can't concatenate to the same bytes.
- **CLDR inheritance in the generator, not at run time.** The generator walks parent locales (nb → no) and truncation (de_AT → de) once, and emits each shipped collation already resolved. At run time, a region with no data of its own falls back to its language with one table lookup.
- **Rejections read the data.** `fr-CA` is rejected because the generator finds `[backwards 2]` in the pinned `fr_CA.xml`, not because a list names it. If CLDR adds a setting CrossDB doesn't support to another locale, it is rejected the same way.
- **Regions, type fallback and aliases follow UTS 35** (user decisions, 2026-12-09, after the independent review).
  - Regions are canonicalized and validated with CLDR's own data, and inherit through `parentLocales`.
  - A missing `co` type falls back to `standard`.
  - LDML aliases map to their canonical value.
  - All of this data is generated, so a CLDR upgrade changes it with no hand edits.
- **SQL Server extensions** (user decision, 2026-12-09). Flag combinations that SQL Server rejects, such as `_VSS` on a non-Japanese designator, are accepted and documented rather than rejected.
- **Linear-time segmentation.** Each rule's context is precomputed in one pass, rather than rescanned at every position. The rules still read as UAX 29's list; only the context lookups changed.

### 3. Stack concepts

- **Generated code and `#[rustfmt::skip]`.** The generated module is excluded from `cargo fmt` (`crates/crossdb-unicode/src/lib.rs`), so its layout is exactly what the generator writes and `check` can compare it byte for byte ([rustfmt attributes](https://rust-lang.github.io/rustfmt/?version=v1&search=#skip)).
- **`&'static` tables.** The tables are `const` slices such as `&[(u32, u32, Gcb)]`. They live in the binary's read-only data, with no allocation and no start-up cost ([const items](https://doc.rust-lang.org/reference/items/constant-items.html)).
- **`char` and UTF-8.** A Rust `char` is a Unicode scalar value (any code point except surrogates), and `str` is always valid UTF-8 ([char](https://doc.rust-lang.org/std/primitive.char.html), [str](https://doc.rust-lang.org/std/primitive.str.html)). Boundaries are byte offsets from `char_indices`, so slicing at them can never split a character.
- **`slice::binary_search_by`** returns `Ok(index)` or `Err(insertion point)`. `table::ranged` uses a comparator that says "Equal" when the code point is inside a range ([binary_search_by](https://doc.rust-lang.org/std/primitive.slice.html#method.binary_search_by)).
- **Let chains** (`if let ... && ...`), stable since Rust 1.88 in edition 2024, are used in the CLDR reader ([let chains](https://doc.rust-lang.org/edition-guide/rust-2024/let-chains.html)).
- **Git LFS.** Large data files are stored as small pointer files in Git, and the content is fetched separately ([Git LFS](https://git-lfs.com/)). `git lfs ls-files` marks a file `*` when its content is present and `-` when only the pointer is ([git-lfs-ls-files](https://github.com/git-lfs/git-lfs/blob/main/docs/man/git-lfs-ls-files.adoc)).
- **XXH3-128**: the 128-bit XXH3 hash from `crossdb-prims` (DB 4), used here for collation versions.

### 4. Change it yourself

**Upgrade Unicode** (for example to 19.0.0):
1. Add `crossdb/data/unicode/19.0.0/` with the same files, and add their rows (size, SHA-256) to `crossdb/data/README.md`.
2. Change `UNICODE_VERSION` in `tools/crossdb-ucdgen/src/main.rs:22`.
3. Run `cargo run -p crossdb-ucdgen -- generate`. If it stops, for example on a new casing context, extend the generator: in that case `CASE_CONTEXTS` in `emit.rs:15`, `CaseContext`, and `in_context` in `case.rs:57`.
4. Run `cargo test -p crossdb-unicode`. The conformance tests read the new files through `UNICODE_VERSION`.
5. Collation versions change, because the Unicode version is part of the hash. That is intended: indexes built under the old tables are flagged for rebuild.

**Ship another language**, for example Finnish:
1. Pin `common/collation/fi.xml` (and any parent it needs), and add its README row.
2. Add `"fi"` to `LOCALES` in `tools/crossdb-ucdgen/src/cldr.rs:16` and to `LANGUAGES` in `collation/bcp47.rs:90`. Regenerate.
3. Add a test in `bcp47.rs` and a row on the wiki's SQL Reference.
4. If its rules use a setting the generator doesn't map, the generator marks it unsupported, and the name is rejected with the reason.

**Add a SQL Server designator:** add a row to `DESIGNATORS` (`collation/sqlserver.rs:35`) that points at a shipped CLDR collation, and add a test. What can break: a designator that is a prefix of another. `parse` takes the longest match, so add a test with both.

**Support a new `-u-` key**, for example `kr` (reordering): add a field to `Settings`, handle the key in `apply` (`bcp47.rs:93`), remove it from the rejection list in `parse`, add it to `encode` in `version.rs` (or two different orders would share a version), and map the rule setting in `cldr.rs` `bcp47`.

### 5. Explain it

**Two minutes.** CrossDB has to sort and compare text the way people expect in each language: Swedish puts å, ä and ö after z, German phonebooks sort ä as "ae", and Turkish has two different letter i's. The rules come from the Unicode Consortium as data files. I pinned the exact versions (Unicode 18 and CLDR 49) and wrote a generator that turns them into Rust tables. CI checks that the tables match the data. On top of the tables I built case mapping, splitting text into characters, words and sentences, and collation names. Each piece passes the official Unicode test files line for line, about 3,300 break tests plus every case-folding and case-mapping entry. Users name a collation in standard BCP 47 form or with a SQL Server name. Each collation has a version that is a hash of everything its order depends on, so when the data changes, the database knows exactly which indexes to rebuild.

**Ten minutes.** Add:
- why the tables are generated and checked, not hand-written or built at compile time;
- how UAX 29's rules work, including the ignore rules (WB4) and the regional-indicator and emoji rules (GB11 to GB13);
- why Turkish and Lithuanian need language-specific case rules, and how the Final_Sigma context works;
- how CLDR inheritance turns `nb` into `no` and `de-AT` into `de`;
- why SQL Server's flags can't map to UCA strengths, and the decision to keep them exact;
- why versions hash the content rather than the name;
- what is still to come: normalization, sort keys and the spike-chosen table layout, and the open rule 19 item (nightly fuzzing, JAM-948).

### 6. Q&A drill

- **Why not use ICU?** Rule 12: nothing that ships uses a third-party library. ICU4C is on the test-only list, as the reference for differential fuzzing (JAM-948) and the spikes' rival.
- **How do you know segmentation is right?** Every line of the Unicode 18.0.0 GraphemeBreakTest, WordBreakTest and SentenceBreakTest passes in CI (`tests/segmentation_conformance.rs`), plus an independent review recorded in the JAM-947 proof.
- **What does `to_lowercase("ΟΔΟΣ")` return, and why?** "οδος", ending in final sigma "ς". Σ maps to ς when it ends a word: a cased letter comes before it (skipping case-ignorable characters), and none comes after (SpecialCasing.txt, Final_Sigma).
- **What does `de-DD` resolve to?** `de-DE`. DD (East Germany) is a deprecated region whose CLDR alias is DE. The canonical name uses DE, and the order is German's.
- **Why is `fr-CA` rejected?** CLDR's `fr_CA` collation sets `[backwards 2]` (French accent ordering from the end of the word). CrossDB does not support backwards secondary weights, which was a design-round decision. The generator reads that from the data.
- **Two names, same order: same version?** Yes. The version hashes the order's inputs, not the name. `nb` and `no` share a version.
- **What happens to an index when CLDR is upgraded?** Its collation's version changes, so `affected()` lists it, and it is rebuilt on request. Automatic rebuild is JAM-946.
- **Is the binary search fast enough?** That isn't claimed. Spike JAM-942 measures layouts against ICU4C. Until then nothing here is a performance claim.

### 7. Glossary

- **UCD:** the Unicode Character Database, the data files that define every code point's properties.
- **CLDR:** the Unicode Common Locale Data Repository, locale data that includes each language's collation rules.
- **UCA / DUCET:** the Unicode Collation Algorithm (UTS 10) and its Default Unicode Collation Element Table.
- **Tailoring:** a language's changes to the root order, written in CLDR rule syntax, for example `&Z<å<ä<ö`.
- **Grapheme cluster:** what a reader sees as one character, possibly several code points (é as e + U+0301, a family emoji).
- **Case folding:** mapping text to a form where case differences vanish, for caseless matching. It is not the same as lowercasing.
- **Conditional mapping:** a case mapping that applies only in a language or context (Turkish I → ı).
- **BCP 47:** the IETF standard for language tags. UTS 35 adds the `-u-` extension with collation keys.
- **Canonical form:** the single spelling a name is normalized to, so equal names compare equal.
- **Collation version:** a hash identifying an order; it changes exactly when the order can change.
- **Git LFS:** Git Large File Storage: large files kept outside the normal Git objects.

### 8. Exercises (with answers)

1. **Run the demo:** `cargo run -q -p crossdb-unicode-demo` from `crossdb/`. Find the row where `DİYARBAKIR` lowercases differently by language. *Answer:* the default lowercase keeps the dot as U+0307 (`di̇yarbakir`), and Turkish gives `diyarbakır`.
2. **Break a table:** change one number in `generated/props.rs` and run `cargo run -p crossdb-ucdgen -- check`. *Answer:* it fails, naming `props.rs`. Run `generate` to restore it, or `git checkout` the file.
3. **Break a segmentation rule:** comment out GB9c's block in `segment.rs` and run `cargo test -p crossdb-unicode --test segmentation_conformance`. *Answer:* the grapheme test fails on the Indic conjunct lines (InCB Linker and Consonant), and the failure message shows each failing line.
4. **Resolve names:** in a test, resolve `"de-at-u-co-phonebk"` and `"German_PhoneBook_100_CI_AS"`. Are their versions equal? *Answer:* no. The first uses `de_AT`'s phonebook rules, and the second uses `de`'s, with SQL flags.
5. **Fallback or rejection:** why does `sv-u-co-phonebk` resolve, while `es-u-co-trad` fails? *Answer:* Swedish has no phonebook collation in CLDR, even by inheritance, so the type falls back to Swedish standard (UTS 35 Part 5). Spanish does have a traditional collation in CLDR, but CrossDB doesn't ship it, so the error is "co-trad is in CLDR for es but is not shipped".
6. **Make it quadratic:** in `segment.rs`, replace `ri[i - 1] % 2 == 1` in GB12/GB13 with a backward count of the run, and run `cargo test -p crossdb-unicode --test segmentation_scaling`. *Answer:* the regional-indicator test slows down sharply (and can exceed its 20-second bound), while the conformance tests still pass. That is why the scaling test exists.

## JAM-996: the C ABI transport spike's GitHub Actions workflow

Benchmarks run on GitHub-hosted runners, not on the dev machine. This chapter teaches the workflow that runs spike JAM-951's harness there. The harness itself is taught in JAM-951's chapter, when it merges.

### Code map and flow

One file: `.github/workflows/crossdb-transport-spike.yml`. It runs code that lives on JAM-951's branch until JAM-951 merges: the harness `benchmarks/Crossdock.CrossDb.Transport.Spike` (`Program.cs` commands `info`, `check`, `run`, `merge`, `demo`) and the Rust library `crossdb/testing/crossdb-ffi-spike`.

One dispatch flows like this:

1. **plan** (`crossdb-transport-spike.yml:68`) reads the `runners` and `shapes` inputs from environment variables (`:78`), checks each shape against `^[0-9]+x[0-9]+$`, and prints a JSON list of `{label, image, shape}` objects to the job output `jobs`.
2. **measure** (`:100`) expands that list into its matrix with `fromJSON` (`:109`), so each object becomes one job on its `image`. Each job installs the pinned Rust toolchain, then runs `dotnet build` on the harness. The harness's MSBuild target `BuildCrossDbFfiSpike` runs `cargo build -p crossdb-ffi-spike --release --locked` and copies the library beside the program. Then `info`, `check` and `run --scenarios <shape> --label <runner>` run, and `summary.md`, `runs.csv` and `meta.txt` are uploaded as `spike-<runner>-<shape>`.
3. **merge** (`:178`) runs after every measure job, even failed ones (`if: always() && … != 'cancelled'`). It downloads every `spike-*` artifact, builds the harness with `-p:CrossDbSpikeSkipNative=true` (no cargo: `merge` reads only CSV and text, `:204`), and records `merge` with TermRecord (`:210`). `merge` groups the jobs by `label`, re-bootstraps each design's intervals from `runs.csv`, and writes one report per runner. It puts each shape's machine facts above its table, because each shape ran on its own VM.
4. **demo** (`:227`) builds everything on `windows-latest` and records the harness's short `demo` with TermRecord.

### Designs and why

- **One job per runner × shape.** Rule 18 compares designs against each other within one shape, so every design of a shape runs interleaved in one job, on one VM. A job may run for at most 6 hours on a GitHub-hosted runner (GitHub Actions usage limits); one shape per job keeps each job well inside that (`timeout-minutes: 355`, `:105`). Rejected: one job per runner, where one timeout loses the whole runner's results.
- **A plan job builds the matrix.** A static matrix can't be filtered by an input. With a computed matrix, a dispatch can run one shape or one runner (for example `-f shapes=1x1 -f runners=windows-x86_64`).
- **Inputs go through `env:`, never pasted into `run:` scripts.** A value pasted into a script with `${{ }}` becomes part of the script's text. GitHub's security hardening guide recommends an intermediate environment variable instead.
- **Manual dispatch only.** A full run is 18 jobs of up to several hours each, so it never runs on a push. Rejected: running it on push or nightly (user decision 3).
- **The workflow file ships before the code it runs.** GitHub only offers a `workflow_dispatch` workflow when its file is on the default branch. `gh workflow run --ref <branch>` then runs the workflow file and the code of that branch.

### Stack concepts

- **`workflow_dispatch` and inputs**: a manual trigger with typed inputs, read as `inputs.<name>` (docs.github.com, "Events that trigger workflows").
- **Job outputs and `fromJSON`**: a step writes `name=value` to `$GITHUB_OUTPUT`; a later job reads it through `needs.<job>.outputs`, and `fromJSON` turns a JSON string into a matrix (docs.github.com, "Using a matrix for your jobs").
- **Artifacts**: `actions/upload-artifact` and `actions/download-artifact` pass files between jobs. `pattern: spike-*` downloads every matching artifact, each into its own folder.
- **`$GITHUB_STEP_SUMMARY`**: Markdown appended to it shows on the run's summary page.
- **MSBuild conditions**: `Condition="'$(CrossDbSpikeSkipNative)' != 'true'"` on a target skips it when the property is set on the command line with `-p:`.

### Change it yourself

- **Add a runner** (for example a self-hosted one): add a `case` line in the plan job mapping a label to its `runs-on` image, and a rustup-init SHA-256 if it is a new host type.
- **Add a shape**: no workflow change. Pass it in `shapes`; `merge` orders the known shapes first.
- **Change the run size for a quick check**: `gh workflow run crossdb-transport-spike.yml --ref <branch> -f runs=5 -f ops=100000 -f shapes=1x1`. Numbers from a run that small are not used for a decision.
- **What can break**: a step that pastes an input into a script (use `env:`); an action not pinned to a full commit SHA; a measure job that runs past 6 hours, which GitHub cancels.

### Explain it

- **2 minutes.** Our benchmark numbers have to come from a quiet machine, and the dev machine isn't one: several coding agents build there at once. So the transport spike runs on GitHub's hosted runners instead. One workflow fans out into 18 jobs: three kinds of machine (Linux on Intel or AMD, Linux on Arm, Windows) times six workload shapes. Each job compares every design for its shape on one machine, then a final job combines them into one report per machine, with each machine's hardware limit beside its numbers.
- **10 minutes.** Add: why designs are compared only within a job (each job gets a different VM, so numbers from different jobs aren't comparable); the 6-hour job limit and how the split stays inside it; how the plan job makes the matrix from inputs; why inputs pass through environment variables; and the chicken-and-egg problem of `workflow_dispatch`, solved by shipping the workflow first.

### Q&A drill

- **Q: Hosted runners are shared VMs. Aren't their numbers noisy too?** A: Yes, they can be. Two things limit it: every design of a shape is interleaved in the same job, and the intervals come from 30 runs. Rule 18 needs the 99% intervals not to overlap, so noise shows up as wide intervals, not as a false win.
- **Q: Why not one job that runs everything?** A: One timeout or runner failure would lose everything, and a full run may not fit in 6 hours.
- **Q: How does the merge job get each runner's CPU?** A: Each measure job writes `meta.txt` (CPU name, logical processors, counter rate, stamp cost, ping-pong limit, commit, run URL), and `merge` prints it above each table.

### Glossary

- **Runner**: the VM GitHub starts for one job. **Leg**: one kind of runner in the matrix. **Shape**: entries in flight × statements per entry. **Artifact**: files a job uploads to its workflow run. **Dispatch**: a manual start of a workflow.

### Exercises

1. Read the plan job and work out the `jobs` output for `runners=windows-x86_64` and `shapes=1x1,64x64`. *Answer:* two objects, both `windows-x86_64` on `windows-latest`, with shapes `1x1` and `64x64`.
2. Run `merge` locally over a folder holding one `runs.csv` and one `meta.txt` (see the JAM-951 harness). *Answer:* it prints one report, named after `label`.
3. Remove `-p:CrossDbSpikeSkipNative=true` from the merge job. What changes? *Answer:* the merge job would need cargo, which it doesn't install, so its build fails.

## DB 167: CrossQL 1, the grammar and its conformance corpus

JAM-894 wrote CrossQL 1's specification: the wiki page [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference). It also wrote the tools that keep the specification honest. No engine code reads CrossQL yet: DB 35, 36, 37 and DB 167a build the parser, binder and executor against this specification. Everything here is in the `test` and `demo` layers and never ships.

Four artefacts check each other:

- the **grammar file** `crates/crossdb-crossql/grammar/crossql-1.ebnf`;
- the **error catalogue** `crates/crossdb-crossql/grammar/errors-1.txt`;
- the **corpus**, 16 `.cqc` files in `testing/crossdb-crossql-corpus/golden/crossql-corpus/v1/`;
- the **reference page**, whose grammar, exceptions, reserved-word and error-catalogue sections are generated from the first two.

### 1. Code map and flow

```
crates/crossdb-crossql/grammar/crossql-1.ebnf   the grammar: 272 rules, W3C EBNF plus /*@ ... */ directives
crates/crossdb-crossql/grammar/errors-1.txt     the error catalogue: code, SQLSTATE, stage, model, message
testing/crossdb-crossql-corpus/
  src/ebnf.rs        reads the grammar file into rules, exceptions and directives
  src/analysis.rs    nullable / FIRST / FOLLOW, LL(1) decisions, K-token exceptions, conflicts
  src/keywords.rs    which keywords may also be names (NonReservedWord), and the check that the list is maximal
  src/lex.rs         a lexer driven by the grammar's lexical rules (longest match, keywords, "touching" tokens)
  src/script.rs      lexes a whole script statement by statement, switching dialect on DIALECT / SET SESSION DIALECT
  src/recognize.rs   a recognizer: is this token sequence a sentence of the grammar, and where does it stop being one
  src/corpus.rs      reads and writes crossql-corpus/1 (cases, setups, spans, expected results)
  src/value.rs       the canonical value notation of expected rows; src/json.rs validates DOCUMENT texts
  src/catalogue.rs   reads errors-1.txt; src/anchors.rs computes GitHub heading anchors
  src/check.rs       the corpus checks: structure (ids, references, anchors, codes) and the run through the grammar
  src/render.rs      writes the generated regions of the reference page
  src/gates.rs       the three CI gates on text in memory: grammar, corpus, page
  src/main.rs        the binary: check-grammar, check-corpus, render-grammar [--check], and the why-* aids
demos/crossdb-crossql-demo/   the visual demo: the gates pass, then three breakages made in memory are caught
```

**Start reading at** `gates::grammar` (`testing/crossdb-crossql-corpus/src/gates.rs:40`). One `check-grammar` run goes like this:

1. `ebnf::parse` (`src/ebnf.rs:494`) reads the grammar. Rules whose names start with a capital and are listed as token rules are lexical; the rest are syntactic. Directive comments `/*@ ... */` carry the token order, the `gql` lexer mode, the `prefer-names` order and the `llK` exceptions (grammar lines 18–38).
2. `analysis::analyse` (`src/analysis.rs:374`) compiles the syntactic rules into an arena of nodes and computes nullable, FIRST and FOLLOW for each. At every choice point (an alternation, `?`, `*`, `+`) it computes each branch's predict set (`predict1`, `src/analysis.rs:829`). Disjoint sets give an LL(1) decision. Overlapping sets are a conflict, allowed only inside a rule named by an `llK` exception, and only if K tokens decide it. An exception that covers nothing, or asks for more tokens than it needs, is itself an error, so the list can't go stale.
3. `keywords::check` (`src/keywords.rs:134`) checks the reserved-word split. Every word in `NonReservedWord` must keep the grammar clean, and freeing any other keyword must add a conflict.
4. `Lexer::new` (`src/lex.rs:143`) builds a lexer from the lexical rules. `Cursor::next` (`src/lex.rs:269`) takes the longest match at each position and turns keyword-shaped identifiers into keywords. It records whether each token touches the one before it, which is how graph arrows such as `-[`, `]->` and `<-` are recognised without lexing `a<-1` as an arrow.
5. `check::against_grammar` (`src/check.rs:200`) runs every setup and case. `script::lex` (`src/script.rs:78`) lexes each statement in its dialect, and `recognize::recognize` (`src/recognize.rs:181`) runs the tokens through the decisions from step 2. `check::case` (`src/check.rs:246`) applies the expected outcome:
   - `expect valid` must be accepted;
   - a lex error must stop the lexer exactly at the span's start;
   - a parse error must stop the recognizer exactly there;
   - a bind or run error needs a query the grammar accepts, since those errors happen later.

`check-corpus` is `gates::corpus` (`src/gates.rs:73`) → `check::structure` (`src/check.rs:92`). It checks:
- file names and the 17 families;
- unique ids;
- that `given` names a setup anywhere in the corpus;
- that `equiv` names an earlier valid case;
- that every `spec` anchor is a heading on the wiki page;
- that every code is in the catalogue with the case's SQLSTATE.

`check::load` (`src/check.rs:53`) refuses a file that doesn't write back to the same bytes.

`render-grammar --check` is `gates::page` (`src/gates.rs:94`) → `render::regions` and `render::apply` (`src/render.rs:161`, `:175`). It replaces each `<!-- crossql:begin NAME -->` … `<!-- crossql:end NAME -->` region of the page and compares the result with the page.

The format registry knows the corpus too. `formats.txt` has the line `crossql-corpus 1`, `crates/crossdb-prims/src/format.rs` lists it in `FORMATS` and epoch 1, and `crossdb-golden`'s `check_crossql_corpus` (`testing/crossdb-golden/src/lib.rs:591`) requires every file to read and write back to the same bytes.

### 2. Designs and why

- **One grammar file, everything generated from it.** The wiki's grammar sections are rendered from `crossql-1.ebnf`, and CI fails when they differ. The rejected alternative, a grammar written by hand on the wiki, drifts from what the checker verifies. The cost is a renderer and region markers on the page.
- **LL(1) with listed, mechanically checked exceptions.** A recursive-descent parser can then decide every production from the next token, or from 2 or 3 tokens at the 17 listed places, with no backtracking. That is rule 17's performance decision for the language: it keeps parsing linear in the query's length. The alternatives were an LR grammar for a generated parser, or a looser grammar with backtracking. Both make the language easier to write and harder to parse fast and predictably. The cost is that some words must be reserved and some syntax was bent, for example the typed path `NAVIGATE p AS TEXT` instead of `RETURNING`, which clashed with the JSON constructors.
- **The largest non-reserved word list the grammar allows.** `keywords::compute` (`src/keywords.rs:104`) tries each keyword as a name, in `prefer-names` order first. Each word that adds no conflict is freed. Adding a name can only add conflicts, so one pass gives a list no word can be added to. The order decides which of two competing words wins (freeing `LEVEL` needs `OF` reserved).
- **A recognizer, not a parser.** The corpus needs to know only whether a query is a sentence and where it stops being one. Building trees would mean designing DB 35's AST in a test crate. Strong LL(1) never consumes a token that can't continue a sentence, so the first token the recognizer rejects is a well-defined error position: the span start every parse-error case records.
- **The lexer is driven by the grammar.** The lexical rules are interpreted with memoised end positions per rule and position, so the grammar file is also the lexer's specification. The engine's lexer (DB 35) will be hand-written. Until then, this one serves as its differential oracle.
- **The corpus is a rule 14 format and its own golden files.** The cases are frozen by the same `crossdb-policy formats --base` gate as every golden file, so a merged case can never change, and new cases go in new files. The reader is strict: every accepted file is in canonical form, so `write(read(f)) == f`. That property is what the golden check and the fuzz target test.
- **The gates work on text in memory.** `gates.rs` takes strings, not paths. That lets the demo break copies of the grammar, a case and the catalogue without touching the checkout, and it lets the binary stay a thin layer over file reading.
- **Errors carry SQLSTATE plus a stable CrossQL code.** SQLSTATE (from PostgreSQL's Appendix A) keeps drivers working. The code (`CQ-PIPE-0004`) is what the corpus asserts, and DB 11 builds on it. Each code carries its stage (lex, parse, bind, run), and the checker uses the stage to decide what to verify.

### 3. Stack concepts

- **FIRST, FOLLOW and LL(1).** FIRST(α) is the set of tokens a string derived from α can start with. FOLLOW(A) is the set of tokens that can come right after A. A choice is LL(1) when the branches' predict sets (FIRST, plus FOLLOW for a branch that can be empty) are disjoint. Source: Aho, Lam, Sethi and Ullman, *Compilers: Principles, Techniques, and Tools*, 2nd ed., section 4.4 "Top-Down Parsing" (book, not linked).
- **W3C EBNF.** The notation of the XML 1.0 specification, section 6: `::=`, `|`, `?`, `*`, `+`, `[...]` classes and `A - B` difference (https://www.w3.org/TR/xml/#sec-notation). The CrossQL extensions are documented on the reference page, "Grammar notation".
- **Rust `if let` chains.** `if let P = e && cond && let Q = f { ... }`, stable in edition 2024. They're used in the case reader and the demo (https://doc.rust-lang.org/reference/expressions/if-expr.html).
- **`#[ignore]` tests.** The demo's tests run the whole analysis and corpus, which takes minutes in a debug build. They are marked `#[ignore = "..."]` and CI runs them with `cargo test --release ... -- --ignored` (https://doc.rust-lang.org/reference/attributes/testing.html#the-ignore-attribute).
- **`std::sync::OnceLock`.** The pinned Unicode properties are loaded once per process (`Props::pinned`, `src/lex.rs:76`) (https://doc.rust-lang.org/std/sync/struct.OnceLock.html).
- **Git attributes.** Golden files are `binary` (no line-ending conversion, no text diff). For the corpus files, a later `diff` line turns text diffs back on, while `text` stays unset (https://git-scm.com/docs/gitattributes).
- **GitHub heading anchors.** A `spec Page#anchor` line is checked against the anchors GitHub generates from the page's headings: lower-cased, punctuation dropped, spaces to `-` (https://docs.github.com/en/get-started/writing-on-github/getting-started-with-writing-and-formatting-on-github/basic-writing-and-formatting-syntax#section-links). `src/anchors.rs` gives up (returns no anchor) on headings with an underscore or a non-ASCII letter, rather than guess.

### 4. Change it yourself

**Add syntax to CrossQL.**
1. Edit `crossql-1.ebnf`.
2. Run `cargo run --release -p crossdb-crossql-corpus -- check-grammar` from `crossdb/`.
3. If it reports a conflict, `why-conflict RULE` shows the token sequences that predict more than one branch, and `why-follow RULE TOKEN` shows where a token enters a FOLLOW set. Reshape the rule, or, only if K tokens truly decide it, add an `/*@ llK Rule: reason */` line and explain it on the page.
4. If a keyword is new, run `keywords` and paste its `NonReservedWord` rule into the grammar.
5. Run `render-grammar` to regenerate the page, and add cases in a **new** corpus file (`<family>-02.cqc`). Merged files are frozen.

What can break: an existing case's error span (the recognizer now stops elsewhere), or a word that becomes reserved and breaks a case that used it as a name.

**Add an error code.**
1. Add a line to `errors-1.txt` (`code SQLSTATE stage model message`) and run `render-grammar`.
2. A case that uses the code must have the catalogue's SQLSTATE. If its stage is lex or parse, the span must start exactly where the lexer or recognizer stops.

**Change the corpus format.** You can't change version 1. Write the change on the CrossDB-CrossQL-Corpus-Format page first, then make version 2: a new golden directory, a new `formats.txt` line, and the `FORMATS`/`EPOCHS` and `crossdb-golden` entries (rule 14).

### 5. Explain it

**2 minutes.** CrossDB has one query language, CrossQL. It's SQL, plus Google-style pipe steps, GQL graph patterns, document paths and hierarchy steps, all in one query that returns one table of typed values. Before writing any parser, we wrote the language down. The grammar is one file a program can check: it proves you can parse CrossQL reading one token ahead, apart from 17 listed spots that need two or three. About 230 test cases say exactly which queries are valid, which are errors, where the error is, and which queries must mean the same thing. A checker runs every case through the grammar, and CI fails if the grammar, the tests or the wiki page disagree. The parser we build later has to pass the same cases.

**10 minutes.** Add these points:
- **Why LL(1) is a performance decision.** Recursive descent is linear time with no backtracking.
- **How the checker finds conflicts.** Predict sets per branch, K-token lookahead only where an exception allows it, and exceptions that must be exactly as wide as needed.
- **How reserved words are chosen.** A maximal set of keywords that still work as names.
- **The recognizer and error positions.** The first token that can't continue a sentence is a well-defined error position, so parse-error spans can be tested before any parser exists.
- **The result model.** One relation whose cells can be DOCUMENT, NODE, EDGE or PATH values, carrying their graph and labels in the column type.
- **How rule 14 freezes the corpus.** It's a registered format with golden files, a golden check and a fuzz target.

### 6. Q&A drill

- *Why not just use a parser generator?* Rule 12 rules out third-party tools in what ships, and an LL(1) grammar maps directly onto a hand-written recursive-descent parser, which is easy to profile and gives precise errors. The grammar file stays the single specification either way.
- *How do you know the 17 exceptions are needed and enough?* The checker fails on any conflict outside an exception, on an exception that covers no conflict, and on an exception whose K is larger than its conflicts need.
- *What does "strong" LL(K) mean here?* Past the end of the rule that holds the decision, lookahead uses the rule's global FOLLOW (every place the rule is referenced), not the follow of the one place it was reached from. That is simpler, and it errs towards reporting conflicts.
- *Why is `a<-1` not a graph arrow?* The lexer emits `<` and `-` separately and records that they touch. Only graph-pattern rules require touching pieces; in an expression they are `<` and unary minus.
- *How can a test check a bind error with no binder?* It can't check the error itself yet. It checks that the query parses, since a bind error happens after parsing. DB 36 checks the code.
- *What stops someone from editing a merged test case?* The format gate compares golden files with the base commit and rejects any change.

### 7. Glossary

- **CrossQL 1:** the first version of CrossDB's query language, with a compatibility promise (only additions until a new major version).
- **Choice point:** a place in the grammar where the parser picks one of several branches.
- **Predict set:** the tokens that select a branch at a choice point.
- **Conflict:** a choice point whose branches' predict sets overlap.
- **`llK` exception:** a directive allowing a conflict in one rule because K tokens decide it.
- **Reserved word:** a keyword that can't be an unquoted name.
- **Non-reserved word:** a keyword that can also be a name (`TYPE`, `LEVEL`, `FIRST`...).
- **Touching:** a token with no whitespace or comment before it. Graph arrows need touching pieces.
- **Dialect:** the lexing rules a statement uses: CROSSQL 1, GQL, or TSQL (planned, DB 50).
- **Case / setup:** a corpus entry with an expected outcome, or the schema and data statements cases depend on (`given`).
- **Span:** `line:col-line:col` of an error in the query text. It's empty only at the end of input.
- **Stage:** when an error is raised: lex, parse, bind or run.
- **Equivalence pair:** two cases (`equiv`) that must return the same result, such as a pipe query and its SQL form.
- **Generated region:** a part of the reference page between `crossql:begin` and `crossql:end` markers, written by `render-grammar`.

### 8. Exercises (with answers)

1. *Run the gates and the demo.* From `crossdb/`: `cargo run --release -p crossdb-crossql-corpus -- check-grammar`, then `check-corpus`, then `cargo run --release -p crossdb-crossql-demo`. **Answer:** 272 rules, 27 conflicts covered by exceptions, 237 queries; 232 cases in 16 files; the demo's five parts all pass.
2. *Make a conflict.* In `crossql-1.ebnf` change `SetQuantifier ::= 'ALL' | 'DISTINCT'` to add `| 'DISTINCT' 'ON' '(' Expr ')'`, and run `check-grammar`. **Answer:** "SetQuantifier: alternatives conflict on DISTINCT (branches 2, 3)". Revert it.
3. *Free a word.* Run `why-reserved MATCH`. **Answer:** it lists the conflicts that would appear if `MATCH` could be a name, for example `Primary: alternatives conflict on MATCH (branches 1, 2)` and `SchemaPath: optional conflict on MATCH`. A name and a construct that starts with `MATCH` would both start there.
4. *Break a span.* In a scratch copy of `error-01.cqc`, change `1:15-1:20` to `1:14-1:20` and point a test at it. **Answer:** "the recognizer stops at 1:15, not at the span's start 1:14". Don't edit the committed file: the format gate rejects edits to golden files.
5. *Read a decision.* Find `/*@ ll2 Unary: ... */` in the grammar and explain why `LEVEL OF x` needs 2 tokens. **Answer:** `LEVEL` is also a valid column name, so only the `OF` after it tells the hierarchy level apart from a column named `level`.

## DB 24: normalization, collation and sort keys

DB 24 (JAM-751) completes `crossdb-unicode`. It adds normalization (UAX #15), the Unicode Collation Algorithm (UTS #10) with the DUCET and CLDR roots and 13 compiled CLDR tailoring tables, the `uca-sortkey/1` sort-key format, collated `TEXT` keys in `crossdb-types`, collation version format 2 and three telemetry events. It is an MVP ticket (rule 22): each part is the standard's proven design, and the spikes, fuzzing, ICU4C differential tests and the independent review come after the MVP.

### 1. Code map and flow

Start with the format, then follow one call.

- **The format:** `docs/wiki/CrossDB-Sort-Key-Format.md`. It defines every byte, so read it before the code.
- **Build time:** `tools/crossdb-ucdgen/src/uca.rs` reads `allkeys.txt` (DUCET) and `allkeys_CLDR.txt` (CLDR root) with `parse_allkeys` (`uca.rs:36`), gives every distinct primary its 2-byte slot and every secondary and tertiary its slot (`encoding`, `uca.rs:170`), and finds the last variable primary of each root (`last_variable`, `uca.rs:283`). The `Builder` (`uca.rs:374`) compiles each tailoring's CLDR rules: `apply` (`uca.rs:536`) walks the rules, `after` and `before_primary` (`uca.rs:460`, `uca.rs:479`) place a new weight in the gap after or before an anchor, and `case_bits` (`uca.rs:502`) gives tailored strings their case. `uca_file` (`uca.rs:731`) writes everything to `crates/crossdb-unicode/src/generated/uca.rs`, in the format's bytes.
- **One comparison:** `Collation::compare` (`crates/crossdb-unicode/src/collation/key.rs:624`) compares two sort keys. `Collation::sort_key` (`key.rs:473`):
  1. returns `None` for a code point collation, whose order is the UTF-8 bytes;
  2. builds a `Plan` from the settings (`plan`, `key.rs:289`): which levels to write, and for SQL Server names whether to fold case, width or kana first;
  3. applies the folds, then calls `key_of` (`key.rs:506`).
- `key_of` follows UTS #10's steps. S1: `nfd_code_points` (`crates/crossdb-unicode/src/normalize.rs:106`). S2: `Source::elements` (`key.rs:171`) finds the longest match in the tailoring's table, then the root's, extends it with unblocked non-starters (discontiguous matching), gives unmapped code points implicit weights (`implicit`, `key.rs:120`), and with `kn` turns each run of digits into one element (`numeric`, `key.rs:234`). Variable weighting: `weigh` (`key.rs:410`). S3: the levels are appended in order, L1, then `01` and L2 (compressed by `push_compressed`, `key.rs:352`), the case level, L3, L4, the identical level (`push_code_point`, `key.rs:379`).
- **Normalization:** `normalize` (`normalize.rs:173`): `decompose` (`normalize.rs:94`) applies the full decompositions and `reorder` (`normalize.rs:78`) the canonical ordering algorithm; for NFC and NFKC, `compose` (`normalize.rs:146`) applies canonical composition. Hangul is arithmetic (`normalize.rs:37`).
- **Keys:** `crates/crossdb-types/src/key.rs`. A `KeyColumn` with a collation (`key.rs:37`) encodes a `TEXT` value as its sort key (`key.rs:75`), and `decode` gives it back as `Value::Binary` (`key.rs:350`), because the text can't be recovered from a sort key. `sql_cmp_collated` (`key.rs:114`) compares under a collation.
- **Versions:** `encode` (`crates/crossdb-unicode/src/collation/version.rs:140`) is the hash input; `root_digest` and `tailoring_digest` (`version.rs:82`, `version.rs:113`) hash the generated tables once each; `affected` (`version.rs:225`) lists the indexes to rebuild.
- **Telemetry:** `crates/crossdb-unicode/src/collation/telemetry.rs`: `events` (`telemetry.rs:86`) builds `unicode.tables`, `collation.versions` and one `collation.index_stale` per stale index. The variants live in `crates/crossdb-sys/src/events.rs`, with their severities in `crates/crossdb-sys/src/diag.rs`.
- **Demo:** `demos/crossdb-unicode-demo/src/db24.rs` (scenes 6 to 10 and the REPL) and `src/main.rs`.

### 2. Designs and why

- **Sort keys, not pairwise comparison.** A key is computed once per value and stored in the index; comparing two keys is a byte comparison (`memcmp` order), so B-tree code needs no collation logic. The cost is key size. UTS #10 section 9 describes the compression techniques used to keep keys short; ICU's own byte layout is not published, so the format cites UTS #10 and documents its own byte values (user decision).
- **Weights in the format's bytes, at build time.** The generator writes every weight already encoded, and compiles the tailorings to tables, so the engine holds no rule parser and does no weight arithmetic at run time. The alternative, parsing CLDR rules at startup, would ship a parser for a complex syntax inside the engine.
- **Gaps for tailorings.** Root primaries take every other 2-byte slot, so the odd slot after each one is free for tailored primaries (`[lead, odd, k]`). The build counts how many weights each gap needs and fails if one overflows, so a bad tailoring can never produce a wrong order silently.
- **Run-length compression of common weights.** Most secondaries and tertiaries are the common weight. A run of them is one byte whose value also records whether a higher or a lower weight follows, which keeps byte order equal to weight order (UTS #10 section 9.1.4).
- **No byte 0x00, and 0x01 only between levels.** `row-key/1` ends a `TEXT` value with `00 01`, so a sort key with no zero byte never needs escaping, and a separator that is lower than every weight makes a shorter level sort first.
- **SQL Server flags as a plan, not as new weights.** `_CI` folds case before the algorithm runs (simple case folding: Czech's tailored `ch <<< CH` showed that filtering tertiary weights can't do it), `_KS`/`_WS` decide whether L3 is written, and `_CS` alone adds a case level. Rejected: one strength per name (it can't express case-sensitive but width-insensitive).
- **Versions hash what the bytes depend on.** Format 2 adds the key format and the generated tables to the hash, so a generator fix changes the version even when the Unicode and CLDR versions don't (user decision). Equal tables give equal versions, so `nb` and `no`, and `de`, `fr` and `und`, share one.
- **Telemetry as typed events.** The events are `crossdb-sys` variants, so they reach every DB 11 exporter through the same `EventSink` as the storage and page events, and the catalog (DB 25) only has to call `events` when it opens.

### 3. Stack concepts

- **`std::sync::OnceLock`** computes a value once, on first use, thread-safely; the table digests and the root's longest contraction use it ([docs](https://doc.rust-lang.org/std/sync/struct.OnceLock.html)).
- **Slices of tuples as tables.** The generated tables are `&'static [(u32, u32)]` sorted by key, searched with `binary_search_by` ([docs](https://doc.rust-lang.org/std/primitive.slice.html#method.binary_search_by)). They are compiled into the binary's read-only data, with no allocation at start-up.
- **`Ord` for `Vec<u8>`** is lexicographic ([docs](https://doc.rust-lang.org/std/cmp/trait.Ord.html#lexicographical-comparison)), which is exactly sort-key order, so `compare` is `a.cmp(&b)` on two keys.
- **`std::io::IsTerminal`** tells the REPL whether its input is a terminal, so piped input is echoed for the recording ([docs](https://doc.rust-lang.org/std/io/trait.IsTerminal.html)).
- **The standards:** [UTS #10](https://www.unicode.org/reports/tr10/) (the algorithm, the DUCET and section 9's implementation notes), [UTS #35 Part 5](https://www.unicode.org/reports/tr35/tr35-collation.html) (the CLDR root, the rule syntax, the `-u-k*` settings and case parameters), [UAX #15](https://www.unicode.org/reports/tr15/) (normalization).

### 4. Change it yourself

- **Ship a new tailoring** (for example `fi`). Only the shipped locales' CLDR 49 collation files are pinned (`data/cldr/49/common/collation/`), so first pin `fi.xml` from the same CLDR release, with its SHA-256 in `data/README.md` (adding a language is a design decision for the user). Add the locale to `LOCALES` (`tools/crossdb-ucdgen/src/cldr.rs:17`), run `cargo run -p crossdb-ucdgen -- generate`, add its canonical name to `SHIPPED` (`telemetry.rs`), and add expected orders to `tests/collation_tailoring.rs`. The rule-derived test checks every relation of the new rules. What can break: a rule the compiler rejects (logical resets, prefixes, `[before 2]`); the generator stops and names it.
- **Add a SQL Server flag.** Extend `SqlSensitivity` (`collation/mod.rs`) and the name parser (`collation/sqlserver.rs`), then `plan` (`key.rs:289`). Any change to the bytes written for an existing name is a format change: it needs `uca-sortkey/2` with new golden files (rule 14), and the version hash changes.
- **Change a weight or the generator.** `cargo run -p crossdb-ucdgen -- check` fails until you regenerate. Then `cargo test -p crossdb-unicode --test golden` fails, because the golden keys are frozen: a byte change is a new format version.

### 5. Explain it

**In 2 minutes.** Sorting text correctly depends on the language: Swedish puts "ö" after "z", German sorts it with "o". The Unicode Collation Algorithm turns each string into a sort key: first the base letters, then the accents, then case, each level separated by a marker byte. Comparing two strings is comparing their keys byte by byte, so a database index can store keys and never think about language again. I generate the weight tables at build time from Unicode's and CLDR's published data, compress the keys as UTS #10 suggests, and test them against the official conformance files: about 845,000 lines in order, plus every rule of each tailoring and ICU's test cases. Each collation has a version hash; if the tables change, every index built on the old ones is flagged for rebuild and reported through telemetry.

**In 10 minutes,** add: normalization first (so "é" and "e" plus an accent are equal), the steps S1 to S3, why there are no zero bytes (key framing), how tailorings get room (gaps after every root primary), how run-length compression keeps order (the byte also tells whether a higher or lower weight follows), how SQL Server's five independent flags map to a plan, and why the version hashes the generated tables, not only the Unicode version (PostgreSQL's glibc 2.28 incident is the cautionary tale: a library update changed sort order and left indexes silently wrong).

### 6. Q&A drill

- *Why not compare strings directly with the collation?* You can (`compare` does, through keys), but an index needs a stored order. Storing sort keys makes index comparison a byte comparison.
- *How do you know the keys are right?* The four official CollationTest files (DUCET and CLDR root, non-ignorable and shifted) must come out in order, every relation in each tailoring's own rules must hold, 215 cases from ICU 79.1's `collationtest.txt` pass, and golden files freeze the bytes.
- *What happens when Unicode 19 comes out?* The tables are regenerated, the versions change, and every collated index is listed by `affected` and reported as `collation.index_stale`. Rebuilds run on request now; automatic rebuild is JAM-946.
- *Why can't you get the text back from the key?* The key drops information (for example case under `_CI`), so a collated key column decodes to the key's bytes, and the row keeps the text.
- *What isn't supported?* Backwards secondary weights (`fr-CA`), and in the tailoring compiler logical resets, prefixes, `[before 2]`, `[before 3]` and quaternary relations; such a collation is rejected with the reason.

### 7. Glossary

- **Collation element:** a triple of weights (primary, secondary, tertiary) for one character or contraction.
- **Primary, secondary, tertiary (L1, L2, L3):** base letter, accent, case and variant differences.
- **Contraction:** several characters weighed as one, such as Czech `ch`.
- **Expansion:** one character weighed as several elements, such as German phonebook `ü` as `ue`.
- **Implicit weight:** a weight computed by formula for characters the table doesn't list (Han, unassigned).
- **Variable weighting (`ka-shifted`):** spaces and punctuation are ignored at L1 to L3 and compared at L4.
- **Tailoring:** a language's changes to the root order, written in CLDR's rule syntax.
- **Common weight:** the most frequent secondary or tertiary weight; runs of it are compressed.
- **Collation version:** a hash identifying an order; it changes exactly when keys can change.
- **NFC, NFD, NFKC, NFKD:** UAX #15's normalization forms: composed or decomposed, canonical or compatibility.

### 8. Exercises (with answers)

1. *Run scene 7.* From `crossdb/`: `cargo run --release -p crossdb-unicode-demo -- --scene 7`. **Answer:** six languages, each line `ok`; `sv` puts `zon` before `år`, `äng` and `öl`.
2. *Use the REPL.* `cargo run --release -p crossdb-unicode-demo -- --repl`, type `zon år`, then `:c sv`, then `zon år` again. **Answer:** `order: år < zon`, then `order: zon < år`.
3. *Read a key.* In the REPL (`und`), type `a`. **Answer:** `key=48.94 01 06 01 06`: the 2-byte primary `48 94`, then `01` and `06` (a run of one common secondary, at the end), then `01` and `06` (the same for the tertiary).
4. *See case-insensitivity.* `:c Latin1_General_CI_AS`, then `Apple apple`. **Answer:** `order: Apple = apple`: their keys are equal, so a unique index on that column would reject the second.
5. *Break an expectation.* In `demos/crossdb-unicode-demo/src/db24.rs`, change the last element of the `("\u{FB01}le", "file", "und-u-ks-level2", true)` row to `false` and run `cargo test -p crossdb-unicode-demo`. **Answer:** `equality_rows_match_the_standard` fails: the ligature differs only at L3, which level 2 ignores. Revert it.
6. *Watch telemetry.* `cargo run --release -p crossdb-unicode-demo -- --scene 10`. **Answer:** `unicode.tables`, `collation.versions`, then `collation.index_stale` for index 2 (`version-changed`) and index 5 (`no-longer-resolves`: `fr-CA` is not supported).

## DB 35: the CrossQL parser

JAM-762 built the engine's reader for CrossQL 1: a hand-written lexer, a recursive-descent parser, a typed tree with a span on every node, errors with recovery and suggestions, a printer, statement fingerprints, and parse metrics exported through DB 11's telemetry. Its specification is [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference); the sections [Lex and parse errors](CrossDB-CrossQL-Reference#lex-and-parse-errors) and [Parser](CrossDB-CrossQL-Reference#parser) describe what this chapter's code does.

### 1. Code map and flow

```
crates/crossdb-crossql/src/
  lex.rs           the lexer: one pass, dialect headers, GQL rules, "touching" flags
  keywords_table.rs  the 371 keywords and which 235 are reserved (generated; tests/keywords.rs checks it)
  ast.rs           the typed tree: one arena per statement, Id<T> handles, a Span per node
  parse/mod.rs     the Parser: tokens, expected sets, errors, recovery, the nesting limit, script()
  parse/query.rs   SELECT, set operations, FROM, joins, ORDER BY / LIMIT / OFFSET / FETCH
  parse/pipe.rs    pipe steps and MATCH_RECOGNIZE row patterns
  parse/expr.rs    expressions by precedence, CASE, CAST, subqueries
  parse/graph.rs   graph patterns: paths, arrows, labels, quantifiers (GQL and SQL/PGQ)
  parse/gql.rs     GQL statements and procedure bodies
  parse/json.rs    the SQL/JSON functions and JSON_TABLE
  parse/ddl.rs     schema statements, data change, transactions and sessions
  parse/types.rs   data types
  error.rs         Code (the parse catalogue codes), Diagnostic and its rendering
  suggest.rs       "did you mean" and the curated hints
  print.rs         canonical and masked text
  fingerprint.rs   the masked text, its dialect and its XXH3-64
  metrics.rs       ParseMetrics and parse_observed: the parse metrics on DB 11's registry
  hll.rs           the HyperLogLog sketch behind crossql.parse.fingerprints.distinct
testing/crossdb-crossql-corpus/src/parser.rs   check-parser: the corpus through the parser, with the round trip
demos/crossdb-parse-demo/                      the visual demo: five scenes and a REPL
```

**Start reading at** `parse::parse` (`crates/crossdb-crossql/src/parse/mod.rs:70`). One call goes like this:

1. `lex_script` (`src/lex.rs:46`) lexes the whole script. It reads each statement's `DIALECT` header and `SET SESSION DIALECT`, and lexes GQL statements by the GQL rules. Identifier characters come from `crossdb_unicode::ident` (`src/lex.rs:15`). Each token records whether it touches the one before it. A character that starts no token becomes a `Tok::Error` token, so lexing never stops.
2. `parse` turns each error token into a lex diagnostic. Then `Parser::script` (`src/parse/mod.rs:786`) parses statement by statement. Before each one it resets the nesting depth and the `too_deep` flag.
3. `Parser::statement` (`src/parse/mod.rs:936`) picks the statement from its first token and calls down through the rule functions. Each function records what it would have accepted (`note`, `src/parse/mod.rs:283`) before it fails, so an error can list the expected set. Nodes go into the statement's arena with `Ast::push` (`src/ast.rs:105`), which takes the node and its span.
4. On an error, `fail` (`src/parse/mod.rs:603`) builds the diagnostic from the expected set. `resolve_candidates` (`src/parse/mod.rs:878`) applies the `CQ-SYN-0004` rules: it re-parses the statement with the reserved word read as a name and keeps that run's diagnostics if the word helped. Recovery then skips to the next clause (`recover_clause`, `src/parse/mod.rs:774`), pipe step or statement (`skip_to`, `src/parse/mod.rs:750`).
5. Back in `parse`, lex errors come first, the list is capped at `MAX_ERRORS` (20, `src/parse/mod.rs:29`), and `suggest::hint` (`src/suggest.rs:205`) adds the curated hints.

Printing is `print::statement` and `print::masked` (`src/print.rs:23`, `:30`). A fingerprint is `fingerprint::of` (`src/fingerprint.rs:27`): the masked text, the statement's dialect, and `xxh3_64(text, 0)`.

**Parse metrics.** `parse_observed` (`src/metrics.rs:195`) takes an `Instant` (`:201`), calls `parse`, fingerprints each statement, and hands all of it to `ParseMetrics::record` (`:169`). Recording is relaxed atomic adds: two DB 11 histograms (duration and statements per script), and this shard's block of counters (`Cells`, `:73`), one per error code and per dialect, plus `Hll::add` (`src/hll.rs:34`) on the dialect's sketch. Nothing is formatted while parsing. `ParseMetrics::new` (`:142`) registers the histograms and adds a snapshot source (`:160`). When DB 11 takes a snapshot, `Shared::points` (`:96`) sums the shards, emits the non-zero error and statement series with their attributes, and reads each sketch's estimate (`src/hll.rs:47`).

`check-parser` is `parser::against_parser` (`testing/crossdb-crossql-corpus/src/parser.rs:85`). For an accepted query, `round_trip` (`:58`) prints it, parses the print, compares the two trees' `Debug` output with spans removed (`without_spans`, `:40`), and checks that printing again gives the same text.

### 2. Designs and why

- **Hand-written recursive descent.** The grammar is LL(1) apart from 17 listed exceptions (DB 167), so each rule becomes a function that decides from the next token, or two or three at the exceptions. There is no backtracking, apart from the one re-parse `CQ-SYN-0004` does after an error. The alternative, a generated parser, is ruled out by rule 12 and gives poorer errors. Rule 22 also says an MVP ticket builds the proven design; spike JAM-972 measures alternatives later.
- **One arena per statement, typed handles.** Nodes of each kind live in a `Vec` and are referred to by `Id<T>`, a typed index. Building a tree is pushes, with no allocation per node, and an `Id<Expr>` can't be passed where an `Id<Query>` belongs. The alternative, `Box` per node, allocates per node and frees per node.
- **Spans on every node.** The diagnostics, the demo's tree and later the binder (DB 36) point at the exact text. A span is two byte offsets; `line:column` is computed only when an error is shown.
- **Recover and report all, capped.** One run reports every independent mistake in a script, as compilers do. The cap (20) and "one error per token" keep a badly broken script from flooding the output. A bracket opened before the failure isn't reported again when it closes (`open_brackets`, `src/parse/mod.rs:861`).
- **Three layers of help.** The expected set (always), keyword typos by optimal string alignment distance (`suggest::distance`, `src/suggest.rs:51`), and curated hints for known habits from other SQL dialects and for graph arrows (`suggest.rs`). The 50 mistakes from the design round are snapshot tests.
- **A nesting limit, not a bigger stack only.** Recursion depth follows the input, so without a limit a statement of 100,000 `(` would overflow the stack and abort the process. `nest` (`src/parse/mod.rs:726`) counts levels and reports `CQ-SYN-0007` past `MAX_DEPTH` (256, `:37`). The user chose 256 levels and a 4 MiB stack over 64 levels (decision recorded in the proof).
- **Parse metrics beside `parse`, not inside it.** `parse` stays a pure function of its text, so tests, the corpus gate and the binder call it with no registry. `parse_observed` is the wrapper the engine's entry points will use. Other designs weighed: `parse` taking a `&Telemetry`, or every caller recording for itself (user decision 17).
- **Attribute series kept here, emitted by a source.** DB 11's registry instruments have no attributes, and its `Counter` can only be created by the registry. So the per-code and per-dialect counts are this crate's own per-shard atomics in 128-byte blocks (as DB 11's counters are), and a snapshot source turns them into points with `code`, `sqlstate` or `dialect` attributes.
- **HyperLogLog for distinct shapes.** An exact set of fingerprints grows with every new shape; a 4096-register sketch is 4 KiB per dialect, whatever the workload, with about 1.6% standard error. The estimator is Ertl's improved raw estimator, which needs no empirical bias table (the user chose it over Flajolet 2007's, decision 21).
- **Fingerprints from the tree, not from the text.** Printing the tree in mask mode makes spacing, comments, keyword case and optional words (`INNER`, `AS`) irrelevant, which a text-level scrubber can't do reliably. The round trip in `check-parser` is what makes the printer trustworthy.

### 3. Stack concepts

- **Recursive descent and LL(1).** One function per grammar rule, choosing a branch from the next token. Source: Aho, Lam, Sethi and Ullman, *Compilers: Principles, Techniques, and Tools*, 2nd ed., section 4.4 (book, not linked).
- **Optimal string alignment distance.** Levenshtein distance plus the swap of two adjacent characters, each pair swapped at most once. It is the restricted form of Damerau-Levenshtein distance. Source: Damerau, "A technique for computer detection and correction of spelling errors", *Communications of the ACM* 7(3), 1964 (https://doi.org/10.1145/363958.363994).
- **Thread stack size.** Rust's `std::thread::Builder::stack_size` sets a spawned thread's stack (https://doc.rust-lang.org/std/thread/struct.Builder.html#method.stack_size). The demo and `tests/depth.rs` run the parser on a 4 MiB thread.
- **XXH3-64.** A 64-bit non-cryptographic hash (https://github.com/Cyan4973/xxHash/blob/dev/doc/xxhash_spec.md), here `crossdb_prims::xxhash` from DB 4. It identifies a statement shape; it is not a security boundary.
- **Default case folding.** The Unicode Standard, chapter 3, section 3.13 (https://www.unicode.org/versions/latest/core-spec/chapter-3/#G33992), `crossdb_unicode` from DB 24a. Fingerprints fold unquoted names with it, because unquoted names are case-insensitive.
- **HyperLogLog.** Hash each item, use the first `p` bits to pick one of `2^p` registers, and keep in that register the largest position of the first 1 bit among the other bits. Many distinct items make long runs of 0s likely, so the registers estimate the count. Sources: Flajolet, Fusy, Gandouet and Meunier, "HyperLogLog" (2007, https://algo.inria.fr/flajolet/Publications/FlFuGaMe07.pdf); Ertl, "New cardinality estimation algorithms for HyperLogLog sketches" (2017, https://arxiv.org/abs/1702.01284), whose equation 32 `hll.rs` implements.
- **Exponential histograms.** DB 11's histograms use OpenTelemetry's base-2 exponential buckets (https://opentelemetry.io/docs/specs/otel/metrics/data-model/#exponentialhistogram). At scale 3 each power of two is split into 8 buckets, so each bucket is about 9% wide, and every statement count from 1 to 14 has its own bucket.
- **SQLSTATE.** Class `42` is syntax errors and access rule violations, `42601` a syntax error and `54001` "statement too complex", as PostgreSQL lists them (https://www.postgresql.org/docs/current/errcodes-appendix.html).

### 4. Change it yourself

**Add syntax.** Change the grammar first (DB 167's chapter, "Add syntax to CrossQL"), then:
1. Add the node or variant to `ast.rs`, and its kind to the demo's `kind()` in `demos/crossdb-parse-demo/src/lib.rs`.
2. Parse it in the matching `parse/*.rs` file. If it nests (brackets, a recursive rule), wrap the recursive call in `self.nest(|p| ...)`.
3. Print it in `print.rs`, in both modes. Run `cargo run -p crossdb-crossql-corpus -- check-parser`: the round trip fails if the printer and parser disagree.
4. Add corpus cases in a new corpus file, and a test in `tests/`.

What can break: the round trip (a printed form that parses differently), `tests/depth.rs` (a new recursion without `nest`), or an existing error span.

A worked example is rule 5's declarations (ORM 3, JAM-960):
- **Grammar.** Lane C added `Rule5Declaration` and the `NULLABLE`/`ATOMIC REASON` column options to the grammar, with seven new non-reserved words. `UPDATE_KEYWORDS=1 cargo test -p crossdb-crossql --test keywords` then regenerated `src/keywords_table.rs`.
- **Tree.** The tree gained `TableConstraintKind::Rule5(Rule5Declaration)` and `ColumnOption::Reason { kind, text }` in `src/ast.rs`.
- **Parser.** `Parser::rule5_rest` and `Parser::dependency_arrow` in `src/parse/ddl.rs` do the parsing. `starts_table_constraint` looks two tokens ahead for `BUSINESS KEY`, `FUNCTIONAL DEPENDENCY` and `MULTIVALUED DEPENDENCY`, so a column named `business` still parses. A spaced `- >` gets `CQ-SYN-0003`, through `eat_touch_in`, with a message that names a dependency arrow.
- **Printer.** `Printer::rule5` in `src/print.rs` prints the declarations. A reason masks to `?` in a fingerprint, like any literal.
- **Tests.** `tests/rule5.rs`. The expected set of a trailing-comma mistake grew by the five new constraint words, so `tests/snapshots/mistakes.txt` changed too.

**Add a curated hint.** Add a function to `suggest.rs` beside `dialect_habits` (`src/suggest.rs:488`) and call it from `hint`. Add the mistake and its expected message to the mistakes tests.

**Add a parse metric.** In `metrics.rs`, register an instrument in `ParseMetrics::new` and record it in `record`. A metric without attributes can be a DB 11 instrument; one with attributes goes in `Cells` and `Shared::points`. Add it to the table on the reference page and a check to `tests/metrics.rs`. What can break: the demo's scene 5 and `tests/metrics.rs`, which compare every series with what the parser returned.

**Add a parse error code.** Add the line to `grammar/errors-1.txt`, a `Code` variant to `error.rs` (with `ALL`, `sqlstate` and the message), and run `render-grammar`.

### 5. Explain it

**2 minutes.** CrossDB's query language mixes SQL, graph patterns and document paths. This ticket wrote the program that reads it. It's a hand-written parser: one function per grammar rule, reading one token ahead, so it never backtracks. It builds a tree where every node knows exactly which characters it came from. When the query is wrong, it says where, with a standard SQLSTATE and our own code, lists what it expected, suggests a fix for typos and common habits from other databases, and carries on to report the next mistake too. It also prints a "fingerprint" of each query, with the values taken out, so the same query with different values counts as one. A wrapper records metrics as it parses: time per script, errors by code, statements, and an estimate of how many distinct query shapes it has seen, exported through the engine's telemetry. Every one of the 237 corpus queries goes through it in CI, and each is printed and parsed again to prove the printer is right.

**10 minutes.** Add these points:
- **The arena tree.** Typed indexes, spans as byte offsets, and why that's cheap.
- **How errors are chosen.** The expected set, the reserved-word rule and its re-parse, recovery points and the cap.
- **The nesting limit.** Why a parser fed by users needs one, and how 256 and 4 MiB were measured and chosen.
- **The fingerprint.** What is masked, what keeps its case (JSON keys), and why the dialect is kept beside the hash.
- **The round trip.** Why it's the printer's proof.
- **The metrics.** Why `parse` stays pure, how the per-shard counters avoid shared cache lines, and how a HyperLogLog counts distinct shapes in 4 KiB.

### 6. Q&A drill

- *Why not report only the first error?* A script often has several independent mistakes; reporting them together saves round trips. The first is still marked as the primary one, and later errors are capped so a cascade can't drown it.
- *How do you avoid cascades after an error?* Recovery skips to a clause, pipe step or statement boundary, reports at most one error per token, and doesn't re-report a bracket the failed statement opened.
- *Why is `SELECT a FROM t WHERE` not "reserved word" but "unexpected end"?* Reading `WHERE` as a name would not let the parser go on, so `CQ-SYN-0004` would mislead. The rule is on the reference page.
- *What happens with a 100,000-deep expression?* One `CQ-SYN-0007` at the token that would be level 257, and the rest of the statement is skipped; `tests/depth.rs` checks this.
- *Does `IN (1)` fingerprint like `IN (1, 2, 3)`?* Yes: a list of constants is `?...` whatever its length, including one constant. `IN (c)` with a column stays as it is.
- *Why estimate distinct shapes instead of counting them?* An exact set grows with every new shape, so its memory follows the workload. A 4096-register HyperLogLog stays at 4 KiB per dialect with about 1.6% standard error. The demo's scene 5 shows its estimate against the exact count.
- *Does recording slow the parser?* It's a few relaxed atomic adds per script, on this shard's own cache lines, plus one byte `fetch_max` per statement. The fingerprinting it needs is the main extra work, and the caller would need the fingerprints anyway, so `parse_observed` returns them. Measuring that cost is deferred to the end of the project (rule 20).
- *Is the fingerprint secure?* No. XXH3 is not cryptographic; the fingerprint groups statements, it doesn't authenticate them.

### 7. Glossary

- **Token:** one lexical unit: a keyword, name, literal, operator or punctuation, with its span.
- **Span:** start and end byte offsets in the script text.
- **Arena:** one vector per node kind holding a statement's nodes; nodes refer to each other by index.
- **Expected set:** what the grammar would have accepted where the parser stopped.
- **Recovery point:** a token where the parser starts again after an error.
- **Primary error:** the first diagnostic of a script.
- **Canonical text:** the tree printed back as CrossQL in one fixed spelling.
- **Masked text:** canonical text with values replaced by `?` and constant lists by `?...`.
- **Fingerprint:** the masked text, its dialect and its XXH3-64 hash.
- **Round trip:** parse, print, parse again, and compare the trees.
- **Nesting level:** one entry into a construct that can contain itself; the parser allows 256.
- **HyperLogLog:** a fixed-size sketch that estimates how many distinct hashes it has seen.
- **Register:** one byte of the sketch; it keeps the longest run of leading zeros (plus one) of the hashes that chose it.
- **Snapshot source:** a function DB 11's registry calls at each snapshot, to add metrics kept outside the registry.
- **Shard:** one copy of a counter, written by one core and summed at snapshot time.

### 8. Exercises (with answers)

1. *Run the demo.* From `crossdb/`: `cargo run --release -p crossdb-parse-demo`. **Answer:** five scenes, then "All five scenes behaved as they should."
2. *Use the REPL.* `cargo run --release -p crossdb-parse-demo -- --repl`, then type `SELECT id FORM orders;`. **Answer:** `CQ-SYN-0001` at `orders` (1:16), because `FORM` was read as an alias of `id`. It carries "did you mean ORDER?" for `orders` itself, and the hint "FORM was read as an alias; did you mean FROM?". Type `\gql` and `MATCH (a)-[e]->(b) RETURN b;` to see a GQL tree; `\q` quits.
3. *Same shape, same fingerprint.* In the REPL, enter `SELECT * FROM t WHERE id IN (1, 2)` and `select * from T where ID in (7)`. **Answer:** the same masked text `SELECT * FROM t WHERE id IN (?...)` and the same hash.
4. *Break the printer.* In `print.rs`, in the `Expr::Between` arm (`src/print.rs:2898`), print `NOT BETWEEN` where it prints `BETWEEN`, and run `cargo run -p crossdb-crossql-corpus -- check-parser`. **Answer:** the round trip fails on the corpus queries that use `BETWEEN`. Revert it.
5. *Remove a nesting guard.* Replace `self.nest(|p| p.or_expr_inner(cast))` in `parse/expr.rs` with a direct call and run `cargo test -p crossdb-crossql --test depth`. **Answer:** `the_limit_is_exact_and_the_next_statement_still_parses` and `every_construct_parses_to_the_limit_and_no_deeper` fail, then the test process overflows its stack (on Windows, exit code `0xc00000fd`, `STATUS_STACK_OVERFLOW`). Revert it.
6. *Watch the metrics.* In the REPL, enter `SELECT 1;`, `SELECT 2;` and `SELECT FROM;`, then `\metrics`. **Answer:** `crossql.parse.duration count=3`; `crossql.parse.statements count=3 sum=2`; `crossql.parse.errors code=CQ-SYN-0001 sqlstate=42601 value=2` (`SELECT FROM` reports two errors: no select list, and no table after `FROM`); `crossql.parse.fingerprints dialect="CROSSQL 1" value=2`; and `crossql.parse.fingerprints.distinct dialect="CROSSQL 1" value=1`, because `SELECT 1` and `SELECT 2` have one shape.
7. *Break the error count.* In `ParseMetrics::record` (`src/metrics.rs:169`), make the error loop add 2 instead of 1 (`fetch_add(2, Ordering::Relaxed)`), and run `cargo test -p crossdb-crossql --test metrics` and `cargo run -p crossdb-parse-demo -- --scene 5`. **Answer:** `every_series_matches_what_parse_reported` fails (the other four tests pass), and scene 5 prints `FAIL crossql.parse.errors equals the diagnostics returned, code by code` and exits 1 with "A scene did not behave as it should." (Deleting the loop instead doesn't compile: `code_index` becomes unused, and warnings are errors.) Revert it.

## JAM-951 (spike): the C ABI async transport

Spike JAM-951 decides how DB 27's C ABI moves requests from a caller in the same process to an engine core, and completions back. Its code never ships: the Rust side is the test crate `testing/crossdb-ffi-spike` and the .NET side is `benchmarks/Crossdock.CrossDb.Transport.Spike` (outside `crossdb/`). The measurements (from the dev machine, not verified) and the decision (DB 27 builds the proven design under rule 22; candidate 2, the rings, is a post-MVP candidate decided in JAM-997 under rule 20) are in the spike report, [`docs/spikes/ffi-async-transport.md`](https://github.com/JesterXane/crossdock/blob/main/docs/spikes/ffi-async-transport.md).

### 1. Code map and flow

#### Where to start reading

| File | What it holds |
| -- | -- |
| `testing/crossdb-ffi-spike/src/lib.rs` | The table of designs and where each lives |
| `src/engine.rs` | The simulated engine core: `EngineSide` (the trait every transport implements), `SpinBudget`, and the loop `run` |
| `src/wake.rs` | Sleeping and waking: `park` and `unpark`, the same for every design |
| `src/mem.rs` | The shared block (`Shared`), 128-byte `Line`s, and the 32-byte completion `Cqe` |
| `src/queue.rs` | The proven design (queue exports) and the platform option (callbacks) |
| `src/rings.rs` | Candidates 1 and 2: the submission and completion rings, with their layout and protocol in the module docs |
| `src/inplace.rs` | Candidate 3: in-place completion slots |
| `src/topology.rs` | Which logical processors share a core (candidate 4) |
| `src/clock.rs` | The CPU counter used for per-operation stamps |
| `src/rivals.rs` | io_uring and IOCP rivals through `crossdb-sys` |
| `src/ffi.rs` | The C interface: every export, each wrapped in `catch_unwind` |
| `tests/exactly_once.rs` | The correctness tests, also run under Miri in the nightly GitHub workflow |
| `benchmarks/Crossdock.CrossDb.Transport.Spike/Transports.cs` | The .NET side of each protocol |
| `…/Bench.cs`, `Stats.cs`, `Program.cs` | The harness: placement, the run loop, the bootstrap, the report |

#### Flow: one round trip on the rings (candidate 2)

1. **Submit (.NET).** `RingTransport.Submit` (`Transports.cs`) checks for room against `sq_head`, then writes one 32-byte entry per statement into the submission ring and copies each payload into its slot. It publishes them all with one release store of `sq_tail`. Then a full fence and a read of `engine_sleeping`: only if the engine is asleep does it call `spike_ring_doorbell`, which unparks the engine thread.
2. **Take (engine).** `RingEngine::take` (`src/rings.rs`) acquire-loads `sq_tail`, reads every new entry, computes each statement's result, and release-stores `sq_head`.
3. **Complete (engine).** `RingEngine::complete` writes one completion per statement and release-stores `cq_tail`. Then a full fence and a read of `caller_waiting`: it unparks the caller only if the caller is asleep.
4. **Wait (.NET).** `RingTransport.Wait` reads `cq_tail`. If nothing is there, it spins up to its adaptive budget, then calls `spike_ring_wait`, which parks the thread until the completion ring is not empty. It copies the completions out and release-stores `cq_head`.

With both sides hot, a round trip makes no function call into Rust at all: it is stores and loads on shared memory.

#### Flow: the proven design

`spike_q_submit` copies the statements into a `crossdb_prims::spsc` queue and wakes the engine if it sleeps. The engine pushes completions into a second queue. `spike_q_poll` copies them out, or `spike_q_wait` blocks until one arrives. Every request and every result is a call.

### 2. Designs and why

#### One engine loop for every design

Every transport implements `EngineSide` (`take`, `complete`, `has_work`, `prepare_sleep`, `finish_sleep`), and one loop drives them all (`engine.rs`, `run`). Differences in the measurements then come from the transports, not from different engine loops. The spike deliberately does not use `crossdb-rt` itself, so nothing else runs on the core.

#### The sleeping flag and the fence (the Dekker pattern)

Before parking, a side stores 1 into its "sleeping" flag, issues a `SeqCst` fence, and checks for work once more. The other side publishes, fences, then reads the flag. With a fence on both sides, at least one of them sees the other's write, so a sleeper is never left asleep with work pending. When the flag is 0, the doorbell (a system call) is skipped. That is the common case under load. io_uring's SQ-poll mode uses the same idea with `IORING_SQ_NEED_WAKEUP`.

#### Adaptive spinning

`SpinBudget` spins for twice an exponentially weighted mean of recent idle gaps (weight 1/8), capped. A partner that answers quickly keeps the side spinning; a long pause stops the spinning. Gaps above the cap count as the cap, so one long pause cannot switch spinning off for good. glibc's adaptive mutex uses the same formula for locks.

#### In-place slots need more than three states

FlexSC's syscall pages use free, submitted, busy and done. Our slots add `FOLLOWER` for the second and later statements of an entry, and `TAKEN` for an entry the engine holds. Without `TAKEN`, an engine that holds entries (to complete them out of order) can lap the array and take a held entry twice. The exactly-once tests caught exactly that in the first version.

#### Engine-owned shared memory, read by layout

The Rust side allocates each block (`mem.rs`, `Shared`) and writes a header with a magic number, a version and the offsets. The .NET side reads the header to find everything else and refuses an unknown layout. One allocation, aligned to 128 bytes, and every counter on its own 128-byte line, so two counters never share a cache line or an adjacent-line prefetch pair.

#### A panic never crosses the boundary

Every export runs inside `catch_unwind` (`ffi.rs`, `guard`) and returns an error code instead. Unwinding out of an `extern "C"` function aborts the process.

#### The CPU counter, not `Stopwatch`

On Windows, `Stopwatch` ticks every 100 ns, coarser than the differences being measured. `spike_ticks` reads RDTSC (x86_64) or `CNTVCT_EL0` (aarch64). The harness calibrates its rate against `Stopwatch` and reports what one stamp costs.

### 3. Stack concepts

- **`LibraryImport` and source-generated P/Invoke.** .NET generates the marshalling code at compile time. Every argument here is blittable (integers and pointers), so a call is a direct native call. [Docs](https://learn.microsoft.com/en-us/dotnet/standard/native-interop/pinvoke-source-generation).
- **`SuppressGCTransition`.** It skips the switch from cooperative to preemptive GC mode on a call. It is allowed only for functions that run for under 1 µs, never block, never call back, never throw and do not touch locks or other concurrency primitives. That is why `spike_q_submit`, which may wake the engine, does not carry it. [Docs](https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.suppressgctransitionattribute).
- **`UnmanagedCallersOnly` and `delegate* unmanaged`.** These let native code call a static C# method through a plain function pointer, which is how the callbacks design delivers completions. [Docs](https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.unmanagedcallersonlyattribute).
- **`Volatile.Read` and `Volatile.Write`, `Interlocked.MemoryBarrier`.** These are the .NET counterparts of Rust's Acquire loads, Release stores and `fence(SeqCst)`. Both sides must use matching orderings on the same shared memory.
- **`std::thread::park` and `unpark`.** Each thread has a token, so an `unpark` that comes before the `park` is not lost. `park` may return spuriously, so every park sits in a loop that re-checks its condition. [Docs](https://doc.rust-lang.org/std/thread/fn.park.html).
- **SMT (Hyper-Threading).** Two hardware threads on one core share its L1 data cache, so a cache line moves between them without leaving the core.
- **Percentile bootstrap.** Resample the 30 per-run values with replacement 10,000 times, take each resample's median, and read the 0.5th and 99.5th percentiles: a 99% interval with no assumption about the distribution's shape.

### 4. Change it yourself

#### A. Add a design

1. Implement `EngineSide` for its engine side in a new module under `src/`, and add a Rust caller with the same protocol.
2. Add `create`, `base` or submit, wait and `destroy` exports to `ffi.rs`, each inside `guard`.
3. Add a case to `tests/exactly_once.rs`, then run `cargo test -p crossdb-ffi-spike`. Miri covers it in the nightly GitHub workflow (rule 21: never locally).
4. Add its .NET side to `Transports.cs`, a row to `Designs.All` (`Bench.cs`), and a case to `Check.cs`. Then run `-- check`.

#### B. Change a ring's size or layout

The layout lives in two places: the Rust module docs and constants (`rings.rs`, `inplace.rs`) and the .NET constants (`Transports.cs`). Change both, then bump the version field on both sides so a mismatch is refused, not misread.

#### C. Run a quick measurement

`dotnet run -c Release --project benchmarks/Crossdock.CrossDb.Transport.Spike -- run --runs 3 --ops 100000 --scenarios 1x1`, or `-- demo`.

### 5. Explain it

#### 2-minute version

A .NET program calls CrossDB through a C interface. The question was how requests and results should cross that boundary. The usual way, as in PostgreSQL's libpq, is a function call for each request and each result. The alternative is shared memory: the caller writes requests into a ring the engine reads, and the engine writes results into a ring the caller reads, as Linux's io_uring does with the kernel. Then, while both sides are busy, a round trip involves no function call at all, only memory both can see. The spike built the conventional design, four new ones and five rivals behind one interface. It checked each for exactly-once delivery under random delays and reordering, in Rust (also under Miri) and in .NET, and timed millions of round trips from .NET with the CPU's own clock. The report holds the numbers, the 99% intervals and the decision. The numbers came from a shared dev machine, so they are not verified. The first version of the engine's C interface builds the conventional design; the rings are reconsidered with GitHub measurements at the end of the project.

#### 10-minute version

Add to the 2-minute version:

1. **Why sleeping matters.** Spinning is fastest but burns a core. Sleeping saves the core but costs a wake-up through the OS. The adaptive budget spins only as long as the partner usually takes to answer.
2. **Why the doorbell is usually free.** Each side announces when it sleeps. The other side only makes the wake-up call when that flag is set, and a fence on both sides guarantees nobody is missed.
3. **In-place completion.** The result goes back into the request's own slot, an idea from FlexSC (OSDI 2010). The question is whether that saves cache-line traffic.
4. **Sibling hardware threads.** Two hardware threads of one core share its L1 cache, so the hand-off never leaves the core. The cost is that they also share the core's execution units.
5. **How it was measured fairly.** Every design ran in every round in a shuffled order, 30 times. Every result was checked. The figures are medians with bootstrap intervals, and the decision rule is fixed in advance.

### 6. Q&A drill

1. **Why not just use callbacks?** A callback runs on the engine thread, so the caller still needs a queue and a wake-up to learn about it; it moves the problem rather than solving it. It also puts managed code on an engine core.
2. **Why `SeqCst` fences and not just Acquire/Release?** The sleep handshake needs a store followed by a load of a different location on each side (store "sleeping", load the ring; store the ring, load "sleeping"). Release/Acquire does not order a store before a later load. A full fence does.
3. **What stops the completion ring from overflowing?** The caller keeps at most as many statements outstanding as the ring holds, and the rings are the same size. The engine also waits for room if a caller breaks the rule.
4. **How do you know the .NET side follows the protocol?** `-- check` runs it under the same reordering and delay settings as the Rust tests, verifying every result and that each statement completes exactly once.
5. **Why is the stamp an FFI call?** .NET has no RDTSC intrinsic. The call costs a few nanoseconds, is the same for every design, and is reported.

### 7. Glossary

- **Doorbell:** the call that wakes a sleeping engine thread.
- **Entry:** one submission of 1 to 64 statements, completed as a unit.
- **SQ / CQ:** submission queue / completion queue (ring buffers).
- **In flight:** entries submitted and not yet completed.
- **Spin-then-park:** spin for a while, then sleep.
- **SMT sibling:** the other hardware thread of the same physical core.
- **Invariant TSC:** a time-stamp counter that runs at a constant rate in every power state.
- **Percentile bootstrap:** a confidence interval made by resampling the data.

### 8. Exercises (with answers)

1. **Run `-- info`. What is the round-trip hardware limit between cores, and between sibling threads?** It is printed as twice the one-way ping-pong. The sibling figure is lower because the line stays inside one core.
2. **In `RingEngine::prepare_sleep` (`src/rings.rs`), delete the `fence(Ordering::SeqCst)` and push to a branch, then start `crossdb-nightly.yml` on it (rule 21: Miri never runs locally). What can happen?** Miri may find the lost wake-up. The engine sleeps with an entry pending, and the test hangs until Miri reports a deadlock.
3. **Make `InPlaceEngine::take` skip its `TAKEN` store and run `cargo test -p crossdb-ffi-spike --release`. Which test fails, and why?** `in_place_completion`. With hold 8, the cursor laps the array and takes held entries again: a completion arrives twice, or the loop never ends.

## DB 36: the CrossQL binder

JAM-763 built semantic analysis for CrossQL 1: the binder takes one parsed statement and a catalog, and returns a bound tree in which every name is resolved, every expression is typed, every function call has its overload and the privileges the statement needs are listed. It also built the catalog interface it reads (`crossdb-catalog`). Its specification is [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference): [Types and conversions](CrossDB-CrossQL-Reference#types-and-conversions), [Name resolution](CrossDB-CrossQL-Reference#name-resolution), [Functions](CrossDB-CrossQL-Reference#functions) and [Binder rules](CrossDB-CrossQL-Reference#binder-rules).

### 1. Code map and flow

```
crates/crossdb-catalog/src/
  lib.rs           the read-only Catalog trait: table, index, graph, indexes_on
  name.rs          Ident (regular names fold case, delimited names don't) and Name (dotted parts)
  object.rs        Table, Column, Index, PropertyGraph and the rule 5 declarations
  memory.rs        MemoryCatalog: the in-memory catalog the corpus, the demo and the tests use
crates/crossdb-bind/src/
  binder/mod.rs    Binder, scopes and entries, bind_statement, the statement dispatch
  binder/rules.rs  rules about the text, checked before binding (CQ-SYN-0005, CQ-SYN-0006)
  binder/expr.rs   expressions: literals, columns, casts, coercion, collations, calls, windows
  binder/query.rs  WITH, set operations, VALUES, SELECT, grouping, ORDER BY, FROM and joins
  binder/pipe.rs   pipe steps, each reading only its input's columns
  binder/graph.rs  MATCH, GRAPH_TABLE and GQL statements
  binder/stmt.rs   INSERT, UPDATE, DELETE, MERGE, and every schema statement
  bound.rs         the bound tree: relations, expressions, columns, privileges, Ddl
  types.rs         common types, implicit conversions, literal types, decimal and SUM/AVG rules
  collation.rs     collation names and the ISO SQL derivation (explicit, implicit, none)
  functions.rs     overload resolution; functions_table.rs is generated from grammar/functions-1.txt
  auth.rs          the Authorizer trait and CQ-AUTH-0001
  metrics.rs       BindMetrics and bind_observed
  script.rs, apply.rs  a script bound in order, each schema change applied to a MemoryCatalog
  print.rs         the bound tree as text, for the REPL
testing/crossdb-crossql-corpus/src/binder.rs     check-binder: the corpus through the binder
testing/crossdb-crossql-corpus/src/functions.rs  gen-functions: functions-1.txt to Rust and to the wiki
demos/crossdb-bind-demo/                         the visual demo: five scenes and a REPL
```

**Start reading at** `bind_statement` (`crates/crossdb-bind/src/binder/mod.rs:354`). One call goes like this:

1. `rules::check` (`src/binder/rules.rs:116`) walks the parsed tree for the rules about the text itself.
2. A `Binder` is made with one empty scope, and `statement` (`src/binder/mod.rs:453`) picks the statement kind and calls down: `select_body` (`src/binder/query.rs:862`), `pipes` (`src/binder/pipe.rs:18`), `match_rel` (`src/binder/graph.rs:109`), `insert` (`src/binder/stmt.rs:100`), `create_table` (`src/binder/stmt.rs:789`) and so on.
3. A name is looked up by `lookup` (`src/binder/expr.rs:244`) from the innermost scope out. The distance in scopes becomes the column reference's `levels`, so a correlated reference knows how many queries out its column is. A pipe step binds in `pipe_scope` (`src/binder/mod.rs:221`), which holds only its input's columns, so a dropped column is `CQ-PIPE-0002` (`unknown_column`, `src/binder/expr.rs:289`).
4. Operands meet in `unify` (`src/binder/expr.rs:121`): `types::common` (`src/types.rs:255`) finds their common type, `coerce` (`src/binder/expr.rs:68`) adds implicit casts, and `collate` (`src/binder/expr.rs:146`) derives the collation or reports `CQ-COLL-0001` and `CQ-COLL-0002`. A function call goes through `call` (`src/binder/expr.rs:1586`) and `functions::resolve` (`src/functions.rs:206`).
5. In a grouped query, `regroup` (`src/binder/query.rs:1143`) rewrites each output over the aggregate relation: a grouping key or an aggregate becomes a column of it, anything else on a row of the input is `CQ-QRY-0001`. Keys are matched structurally by `same` (`src/binder/query.rs:1079`).
6. Back in `bind_statement`, parameters that met no context are given their caller's type or reported as `CQ-TYPE-0002`, and the result relations, parameters and privileges are collected into the `Statement`.

`bind_script` (`src/script.rs:46`) parses a script, binds each statement, checks it with `authorize` (`src/auth.rs:50`) and applies each schema change with `apply` (`src/apply.rs:9`), so the next statement sees it. `check-binder` is `against_binder` (`testing/crossdb-crossql-corpus/src/binder.rs:244`).

### 2. Designs and why

- **A new bound tree, not annotations on the AST** (user decision 8). The binder's output is what the planner reads; it has resolved columns and types, where the AST has names. Keeping it in its own arena keeps the parser's tree unchanged and lets one parse be bound against different catalogs.
- **A catalog trait** (decisions 5 and 6). The binder reads `&dyn Catalog`, so the in-memory catalog, DB 25's durable catalog and ORM 4's compiled schema all serve it. It never writes: schema changes come back as `Ddl` values for the caller to apply.
- **Scopes as a stack of entries.** Each entry is a column the query can name: its name, its range variable, the relation that produces it and its position there. `SELECT`, `FROM` alone and each pipe step push a scope; a subquery binds inside the current stack, so correlation is a lookup that goes further out.
- **Grouping by rewriting.** The SELECT list is bound once over the input rows, then rewritten over the aggregate relation (`regroup`). That one rewrite finds every ungrouped column, wherever it sits in an expression, and gives the planner outputs that already read the grouped rows.
- **Functions from a text file** (decisions 11 and 23). `grammar/functions-1.txt` lists each overload with its kind, parameters, result and source. `gen-functions` writes the Rust table and `render-grammar` the wiki table, and CI fails if either differs, so the code, the reference page and the file can't drift.
- **Types from published rules** (decisions 14, 15, 22 and 25). Mixed numbers follow DuckDB's implicit casts, decimals SQL Server's precision and scale formulas with the 38-digit cap, and numeric literals PostgreSQL's types.
- **Privileges listed, then checked** (decision 12). The binder lists what a statement reads and writes, column by column; an `Authorizer` decides. Until DB 103 adds roles, sessions use `AllowAll`.
- **The corpus as the binder's test** (decision 10). The conformance corpus already holds the bind errors with their exact spans, so `check-binder` turns 230 of its cases into binder tests. Golden files are frozen (rule 14), so two cases whose expectation was wrong are overrides in `check-binder`, and new files hold the corrected cases (decisions 31 and 32), plus cases for the bind codes that had none.

### 3. Stack concepts

- **Name resolution and correlation.** A column reference resolves to the nearest enclosing query that has the name; one that resolves outside its own query is a correlated (outer) reference. Source: ISO/IEC 9075-2, "Identifier chain" (not freely available; not verified against the text). PostgreSQL documents the same behaviour for subqueries (https://www.postgresql.org/docs/current/functions-subquery.html).
- **Collation derivation.** Each character expression has a collation and a derivation: explicit (`COLLATE`), implicit (from a column) or none. Two different explicit collations are an error; two different implicit ones give none, which is an error where a collation is needed. PostgreSQL implements the standard's rule (https://www.postgresql.org/docs/current/collation.html, "Collation Concepts").
- **Decimal precision and scale.** SQL Server's table gives each operator's result precision and scale, and how they are cut when they pass 38 digits (https://learn.microsoft.com/en-us/sql/t-sql/data-types/precision-scale-and-length-transact-sql).
- **Implicit casts.** DuckDB's rules for which numeric types convert to which without a `CAST` (https://duckdb.org/docs/stable/sql/data_types/typecasting).
- **Untyped literals and parameters.** PostgreSQL gives an untyped literal the type its context needs, and infers parameter types from context unless the client gives them (https://www.postgresql.org/docs/current/typeconv-overview.html; https://www.postgresql.org/docs/current/protocol-message-formats.html, "Parse").
- **SQLSTATE.** `42P01` undefined table, `42703` undefined column, `42804` datatype mismatch, `42803` grouping error, `42501` insufficient privilege, as PostgreSQL lists them (https://www.postgresql.org/docs/current/errcodes-appendix.html).

### 4. Change it yourself

**Add a built-in function.**
1. Add a line to `crates/crossdb-crossql/grammar/functions-1.txt`, sorted by name, with its source.
2. Run `cargo run --release -p crossdb-crossql-corpus -- gen-functions` and `render-grammar` from `crossdb/`.
3. Add a corpus case that uses it, in a new corpus file, and run `check-binder`.

**Add a bind error.** Add the code to `grammar/errors-1.txt` and run `crossdb-errgen` (DB 11's chapter), report it from the binder with `self.err(Code::..., span, message)`, and add a corpus case with its exact span.

**Bind against your own catalog.** Implement `crossdb_catalog::Catalog` for your schema (four methods) and call `bind_statement` with it. `MemoryCatalog` (`crates/crossdb-catalog/src/memory.rs`) is the example.

### 5. Explain it

**2 minutes.** After the parser has read a query, the binder works out what it means. It looks every name up in the catalog: tables, columns, graph labels and properties. It works out each expression's type, whether it can be null and which collation it compares with. It picks each function's overload, checks grouping, and lists the privileges the query needs. A mistake is reported with a standard SQLSTATE, our own code and the exact place in the text. The output is a tree the planner can run without looking anything up again. CI runs 230 cases of the conformance corpus through it, each with its expected error and span, or its expected result columns.

**10 minutes.** Add these points:
- **Scopes.** Why `levels` is enough to describe correlation, and why a pipe step sees only its input.
- **Grouping.** How one rewrite over the aggregate relation finds every ungrouped column.
- **Types.** Which published rules the numbers follow, and why an untyped parameter is an error and not `TEXT`.
- **Collations.** Explicit, implicit and none, and when a comparison has no collation.
- **The function file.** One source for the code, the wiki and CI.
- **The catalog trait.** How the same binder serves the in-memory catalog, DB 25 and the ORM.

### 6. Q&A drill

- *Why not resolve names during parsing?* The parser has no catalog and shouldn't need one; keeping it a pure function of the text lets tools, the corpus gate and fingerprints use it alone.
- *What does `levels` mean on a column reference?* How many scopes out the column was found: 0 is the current query, 1 the one around it. The executor uses it to find the outer row.
- *Why is `SELECT $1 AS x` an error?* Nothing tells the binder the parameter's type, and guessing `TEXT` would hide a mistake. The caller can give the type (decision 26).
- *What happens with `ORDER BY d` when `d` is a `DOCUMENT` output column?* `CQ-TYPE-0001` at the `ORDER BY` key, because documents aren't ordered.
- *Can a window function read an ungrouped column in a query with aggregates?* No: the window runs over the grouped rows, so it can read grouping keys and aggregates only (`CQ-QRY-0001`). That's ISO SQL; decision 31 corrected the one frozen case that expected otherwise.
- *Does the binder change the catalog?* No. It returns a `Ddl` value; `bind_script` and the REPL apply it to a `MemoryCatalog`, and DB 25 will apply it in a transaction.

### 7. Glossary

- **Binder:** the pass that resolves names and types in a parsed statement.
- **Bound tree:** the binder's output: relations and expressions with resolved columns, types and spans.
- **Scope:** the set of columns a part of a query can name.
- **Entry:** one column in a scope, with its name, range variable and producing relation.
- **Range variable:** a table alias or graph variable that qualifies column names (`o` in `o.id`).
- **Correlated reference:** a column reference that resolves in an enclosing query.
- **Overload:** one signature of a built-in function.
- **Derivation:** where an expression's collation comes from: explicit, implicit or none.
- **Privilege:** an action on an object, and for a column privilege, the columns.
- **Override:** a frozen corpus case whose expectation `check-binder` replaces, with a written reason.

### 8. Exercises (with answers)

1. *Run the demo.* From `crossdb/`: `cargo run --release -p crossdb-bind-demo`. **Answer:** five scenes, then "All five scenes behaved as they should."
2. *Use the REPL.* `cargo run --release -p crossdb-bind-demo -- --repl`, then type `SELECT customer_id, COUNT(*) AS n FROM customer_orders;`. **Answer:** `CQ-QRY-0001 (42803) at 1:8-1:19: customer_id must be in GROUP BY or used in an aggregate function`. Add `GROUP BY customer_id` and it binds, with `result 1: customer_id TEXT NOT NULL, n INT64 NOT NULL`.
3. *Break the decimal rule.* In `decimal_arithmetic` (`crates/crossdb-bind/src/types.rs:338`), make addition's precision one larger, and run `cargo test -p crossdb-bind sql_server_decimal_rules` and `cargo run --release -p crossdb-bind-demo -- --scene 2`. **Answer:** the test fails, and scene 2 prints `FAIL` for `total + 1.5` with `DECIMAL(12, 2)`. Revert it.
4. *Break a pipe scope.* In `pipe_scope` (`src/binder/mod.rs:221`), set `pipe: false`, and run `cargo run --release -p crossdb-crossql-corpus -- check-binder`. **Answer:** `pipe-01.cqc:336: case pipe-only-immediate-input: expected CQ-PIPE-0002 at 3:10-3:16, got CQ-NAME-0002`: a column the previous step dropped is now reported as an unknown name instead of a pipe error. Revert it.

## DB 11: errors, diagnostics and telemetry

DB 11 (JAM-738) is an MVP ticket (rule 22), so this section is short. The design is on [CrossDB Architecture](CrossDB-Architecture#errors-diagnostics-and-telemetry-db-11).

### 1. Code map and flow

Start with `crossdb/errors.txt`: every code the engine can return. `crossdb-errgen` (`tools/crossdb-errgen/src/lib.rs:112`, `parse`) reads it and writes `crates/crossdb-diag/src/codes.rs` (the `Code` enum), the C# table and the wiki page.

One damaged page, as the demo's `read_page` (`demos/crossdb-diag-demo/src/lib.rs:57`) shows:

1. `PagePrefix::read` returns a `FormatError` with the offset and the field.
2. The caller builds an `Error` (`crates/crossdb-diag/src/error.rs:111`) with `Code::PageChecksumMismatch` and `key=value` fields. A crate's own error enum gets its code from the `Diagnostic` trait (`error.rs:100`) through `Error::from_diagnostic` (`error.rs:133`).
3. `Telemetry::error` (`crates/crossdb-diag/src/telemetry.rs:325`) records it as an ERROR log record, with the trace context if there is one.
4. `QuarantineLog::quarantine` (`crates/crossdb-diag-store/src/quarantine.rs:243`) appends a record and syncs it. Later reads ask `is_quarantined` first.

In the engine, DB 13's `PageStore::read` (`crates/crossdb-page/src/store.rs`) runs this flow for a page that fails its checksum or its ID check (a misdirected write): it first repairs the page from the doublewrite file when that holds an image of it, and quarantines it only when it does not.

One traced request:

1. `TraceContext::parse` (`crates/crossdb-diag/src/trace.rs:92`) reads the caller's `traceparent`.
2. `Telemetry::span` (`telemetry.rs:369`) starts a span under it, and `child` (`trace.rs:147`) gives each nested span a new span id in the same trace.
3. A dropped `Span` guard puts the finished span in the bounded buffer.
4. `Telemetry::flush` (`telemetry.rs:435`) takes the buffered logs and spans plus a metrics snapshot and hands one `Batch` to each exporter.
5. The OTLP file exporter (`crates/crossdb-diag-store/src/otlp_file.rs:321`) encodes the batch with `crossdb_diag::otlp` and appends a record.

### 2. Designs and why

- **A registry file, generated tables.** The Rust, C# and wiki tables can't drift, and `check --base` makes a code's name and SQLSTATE permanent (they are part of the client API). The rejected alternative was codes declared in Rust, with no cross-language check.
- **SQLSTATE classes.** Clients and tools already understand the five-character SQLSTATE (class plus subclass). The .NET side maps a class to an exception subclass.
- **Explicit trace context.** Each call takes `Option<&TraceContext>`. A thread-local "current span" would be wrong on a thread-per-core runtime, where one thread runs many tasks.
- **Bounded buffers that drop and count.** The engine never waits for an exporter. Lost records show up in `Telemetry::health`.
- **Sharded metrics.** Each core adds to its own shard, and the shards are summed only when a snapshot is taken.
- **Exponential histograms.** `bucket_index` (`crates/crossdb-diag/src/metrics.rs:90`) maps powers of two exactly, so a value never lands in the wrong bucket because of `f64` rounding at a boundary. Other values may land one bucket off when within one `f64` rounding step of a boundary, as its comment says.
- **Hand-written OTLP.** Rule 12 rules out a protobuf library. The `protoc` test checks our bytes against the specification's own `.proto` files.
- **Two crates.** `crossdb-diag` (platform) has no workspace dependencies, so even `crossdb-sys` can use it. Anything that writes files goes in `crossdb-diag-store` (storage), because it needs the file prefix and durable appends.

### 3. Stack concepts

- **Traits as an interface to many enums.** `Diagnostic` is implemented per error type in each crate's `diag` module. The match in each implementation is exhaustive, so a new variant doesn't compile until it has a code ([The Rust Book, chapter 6.2](https://doc.rust-lang.org/book/ch06-02-match.html)).
- **Atomics for counters.** Counter shards are `AtomicU64` with relaxed ordering: only the sum matters, not the order between cores ([`std::sync::atomic`](https://doc.rust-lang.org/std/sync/atomic/)).
- **Protobuf wire format.** Varints, length-delimited fields and packed repeated fields ([Protocol Buffers encoding](https://protobuf.dev/programming-guides/encoding/)).

### 4. Change it yourself

- **Add an error code:**
  1. Add a line to `crossdb/errors.txt`.
  2. Run `cargo run -p crossdb-errgen -- generate`.
  3. Use `Code::<Name>`.
  4. Commit the three generated files.

  CI fails if you forget step 2.
- **Retire a code:** replace its line with `retired <Name> <JAM-N>`. Deleting the line fails `check --base`.
- **Map a new error variant:** add an arm to its `Diagnostic::code` match. The compiler lists every match you missed.
- **Add a metric:** use `t.metrics().counter(name, unit, description)` and `.add(core, n)`. For a value another crate already keeps, register a snapshot-time source with `MetricsRegistry::add_source` (`metrics.rs:358`) instead.

### 5. Explain it

**2 minutes:** "Every error CrossDB returns has a stable name and a SQL-standard code, generated from one file into Rust, C# and the docs, and CI won't let a code be renamed. Errors, logs, traces and metrics all go through one small telemetry hub, written from scratch, that exports to the console or to OTLP files any OpenTelemetry tool can read. A damaged page is reported with its file, page and checksums, then repaired from the doublewrite file or, with no copy there, quarantined so it is never served again."

**10 minutes:** walk through the two flows above, then the trade-offs: dropping records rather than blocking, explicit trace context on a thread-per-core runtime, and checking the hand-written protobuf encoder with Google's `protoc`.

### 6. Q&A drill

- *Why not use the `tracing` or `opentelemetry` crates?* Rule 12: no third-party crates. The `protoc` test checks our output against the specification instead.
- *What happens when an exporter is slow?* Records past the buffer limit are dropped and counted; the engine never waits.
- *Can a code's SQLSTATE change?* No. `crossdb-errgen check --base` fails the PR.

### 7. Glossary

- **SQLSTATE:** the five-character status code of the SQL standard. Its first two characters are the class.
- **OTLP:** the OpenTelemetry Protocol, used for logs, traces and metrics.
- **Trace context:** a trace id and a parent span id, passed between services in the W3C `traceparent` header.
- **Quarantine:** a unit, such as a page, that failed its check and is refused from then on, until an operator releases it.

### 8. Exercises (with answers)

1. Run `cargo run -p crossdb-diag-demo -- --dir <scratch>`, then `cargo run -p crossdb-diag-store -- quarantine release <scratch>/scene-1 orders.cdb 2 test` twice. *The second release fails with `UnitNotQuarantined (55000)` and exits 1.*
2. Rename a code in `errors.txt` and run `cargo run -p crossdb-errgen -- check --base HEAD`. *It reports that the old name was removed or renamed.*
3. Delete the `Event::DirectoryInUse` arm of `Event::severity` in `crates/crossdb-sys/src/diag.rs`. *`cargo build` fails with a non-exhaustive match error.*

## DB 13: pages, data files and the doublewrite file

DB 13 (JAM-740) is an MVP ticket (rule 22), so this section is short. The byte layouts are on [CrossDB Storage Format, "Pages (DB 13)"](CrossDB-Storage-Format#pages-db-13); the pieces are on [CrossDB Architecture](CrossDB-Architecture#pages-db-13).

### 1. Code map and flow

Start with `crates/crossdb-page/src/header.rs`: `PageId` (`:50`, `new`) packs a size class and an index; `offset` (`:82`) is where the page lives in its data file. `write_header` (`:137`) and `seal` (`:154`) build a page's 72-byte header; `read_header` (`:204`) checks it.

One write, `PageStore::write` (`crates/crossdb-page/src/store.rs:526`):

1. It takes the ring's lock and checks each page with `ids` (`:467`): a sealed page with a valid ID that is not quarantined.
2. `write_batch` (`:490`) encodes one batch (`doublewrite::encode_batch`, `doublewrite.rs:124`), appends it to the ring of `crossdb.dwb` and flushes it.
3. Each page is written in place (`write_in_place`, `:452`) and the data files are flushed (`flush`, `:459`). Only then is the ring's lock released.

One read, `PageStore::read` (`:349`):

1. A quarantined page is refused at once, without reading the disk.
2. `read_in_place` (`:360`) reads the page and checks it with `read_header`.
3. A page that fails its checksum or ID check goes to `repair_or_quarantine` (`:385`). It takes the ring's lock, reads the page again (a write may have just fixed it), scans the ring (`doublewrite::scan`, `doublewrite.rs:317`) and rewrites the page from its newest image there. With no image, it records the page in DB 11's quarantine log.

Opening, `PageStore::open` (`:185`), runs `recover` (`:272`) before any read: every page in the ring whose copy in place fails its checks is restored from its newest image.

### 2. Designs and why

- **A doublewrite file.** A crash during an in-place write can leave a page half old and half new (a torn page). Its checksum catches that, but cannot undo it. A full copy of each page is written and flushed to `crossdb.dwb` first, so a torn page always has an intact copy. MySQL's InnoDB uses the same idea ([doublewrite buffer](https://dev.mysql.com/doc/refman/8.4/en/innodb-doublewrite-buffer.html)). The rejected alternative was full-page images in the WAL (PostgreSQL's [`full_page_writes`](https://www.postgresql.org/docs/current/runtime-config-wal.html#GUC-FULL-PAGE-WRITES)), since DB 16's WAL did not exist yet.
- **The page ID in every page.** A page written to the wrong place still has a valid checksum. Only the stored ID shows it is in the wrong place (`PageError::Misdirected`).
- **One lock from batch to flush.** The ring wraps and grows. If a later batch could overwrite an earlier one before that one's pages were flushed in place, a crash could leave a torn page with no copy. Holding the ring's lock for the whole write rules that out.
- **Create, flush, rename.** A data file or the doublewrite file is written as `<name>.new`, flushed and renamed over `<name>` (`create`, `store.rs:123`), so a crash never leaves a file with a torn header.
- **Repair on read, else quarantine** (decision 25). Every write goes through the ring, so the ring's newest image of a page is the page's last write. A damaged page with no image cannot be trusted, so it is set aside instead of being served.
- **Telemetry without a handle in the hot path.** Events go through the `Storage`'s event sink. The metrics are atomics that a registry source reads only when a snapshot is taken (`Stats::points`, `store.rs:72`).

### 3. Stack concepts

- **`Mutex` guards as scopes.** The ring's lock is a `MutexGuard` held across the whole write. It is released when it goes out of scope, or explicitly with `drop` ([`std::sync::Mutex`](https://doc.rust-lang.org/std/sync/struct.Mutex.html)).
- **Atomic counters.** `fetch_add` and `fetch_max` with `Ordering::Relaxed`: only the values matter, not their order relative to other memory ([`AtomicU64`](https://doc.rust-lang.org/std/sync/atomic/struct.AtomicU64.html)).
- **Renaming over a file.** `std::fs::rename` replaces the target if it exists ([`std::fs::rename`](https://doc.rust-lang.org/std/fs/fn.rename.html)); `Storage::rename` then flushes the directory so the rename itself survives a crash.

### 4. Change it yourself

- **Add a page type:** give it an ID in `PageType` (`header.rs`), write its body checks like `row.rs`'s `check_body` (`:301`), specify its layout on the Storage Format wiki page first (rule 14), and add golden files.
- **Change the default ring size:** `doublewrite::DEFAULT_RING`. A larger batch still grows the ring by itself.
- **Add a page event:** add a variant to `Event` (`crates/crossdb-sys/src/events.rs`), its name and fields, its severity in `diag.rs` (the match is exhaustive, so it won't compile until you choose), and an entry in the console test's `events()`.

### 5. Explain it

**2 minutes:** "Each page is a power-of-two size, from 4 KiB to 2 GiB, and starts with a checked header that names the page. Every read checks the checksum and the name, so a flipped bit or a page written to the wrong place is caught. Every write first goes to a doublewrite file and is flushed, then to its place. So if the machine dies mid-write, the next open repairs the page from the copy. A damaged page with no copy is quarantined, and is never served until an operator releases it."

**10 minutes:** walk through the write and read flows above, then the trade-offs: two flushes per write in exchange for torn-page repair, why the ID check is needed beyond the checksum, and why the ring's lock covers the whole write.

### 6. Q&A drill

- *Why not rely on the checksum alone?* It detects a torn page but cannot repair it, and it passes a whole page written to the wrong place.
- *What does a write cost?* Two flushes: the batch, then the data files. Benchmarks are deferred until after the MVP (rules 20 and 22).
- *Can recovery restore an older version over a newer one?* No. A page that passes its checks in place is never replaced, and the ring keeps the image with the highest sequence.

### 7. Glossary

- **Size class:** n in 2^n bytes, 12 to 31; one data file per class, `crossdb.data.<n>`.
- **Torn page:** a page only partly written when a crash hit.
- **Misdirected write:** a whole, valid page written at the wrong offset.
- **Ring:** the doublewrite file's area of batches; writing wraps to its start when the next batch does not fit before its end.

### 8. Exercises (with answers)

1. Run `cargo run -p crossdb-page-demo`. *Step 3 prints `problem=misdirected found=16:0`, then `page.torn_repaired`, and the read succeeds.*
2. In `PageStore::read` (`store.rs:349`), return the error instead of calling `repair_or_quarantine`, then run `cargo test -p crossdb-page --test store`. *`a_damaged_page_with_a_copy_in_the_ring_is_repaired_by_the_read` fails.*
3. Remove the quarantine check in `ids` (`store.rs:467`) and run the same tests. *`a_damaged_page_with_no_copy_is_quarantined_until_released` fails: the write is no longer refused.*

## DB 16: the write-ahead log and group commit

DB 16 (JAM-743) is an MVP ticket (rule 22), so this section is short. The byte layouts are on [CrossDB Storage Format, "Write-ahead log (DB 16)"](CrossDB-Storage-Format#write-ahead-log-db-16); the pieces are on [CrossDB Architecture](CrossDB-Architecture#write-ahead-log-db-16).

### 1. Code map and flow

Start with `crates/crossdb-wal/src/format.rs`: `encode_record` (`:443`) and `decode_record` (`:746`) are one record; `seal_batch` (`:867`) and `check_batch` (`:940`) are one batch; `encode_control` (`:1026`) and `decode_control` (`:1071`) are the control file.

One durable commit, `Wal::commit` (`crates/crossdb-wal/src/wal.rs:633`):

1. `Inner::append` (`:1180`) checks the record, takes the state lock, encodes the commit record onto the open batch and returns its LSN: the open batch's LSN plus the bytes before it.
2. `Inner::flush_past` (`:1276`) waits until the flushed LSN is past that LSN. If another thread is flushing, it waits on the condition variable. Otherwise it leads: it seals the open batch with the previous batch's checksum, starts a new open batch and releases the lock, so other threads keep appending.
3. `write_batch` (`:1347`) writes the batch into its segment, or into two when it crosses a segment's end, and flushes each one. The leader then sets the flushed LSN and wakes every waiter; those it covered return.
4. `after_flush` (`:1372`) tells the archive hook of each completed segment. When the batch is the first in a new segment, it moves the scan start (`write_control`, `:1142`), recycles what no hold keeps (`recycle`, `:1062`) and checks the holds against the blocking limit (`check_blocking`, `:1103`). Then it makes sure the next segment exists.

Opening, `Wal::open` (`:346`), finds the segments and the control file, checks every segment header, then `recover` (`:775`) reads the batches from the scan start, cuts the log at the first one not accepted and zeroes the rest of its segment.

The WAL rule is in `crossdb-page`: `PageStore::keep_wal_rule` (`crates/crossdb-page/src/store.rs:498`) runs before the doublewrite batch of every write and asks the log (`LogFlush`, `crates/crossdb-page/src/log.rs`) to flush past the highest page LSN.

### 2. Designs and why

- **Write-ahead logging.** A change is logged, and the log flushed, before the page it changes is written in place, so after a crash the log can redo what the pages lack and undo what they hold of transactions that did not commit. This is the WAL protocol of ARIES (Mohan et al., "ARIES: A Transaction Recovery Method Supporting Fine-Granularity Locking and Partial Rollbacks Using Write-Ahead Logging", ACM TODS 17(1), 1992, [doi:10.1145/128765.128770](https://doi.org/10.1145/128765.128770)). Redo and undo came with DB 17 ([its chapter](#db-17-recovery-and-checkpoints)).
- **The LSN is the byte offset.** A record is found from its LSN by arithmetic (segment, then offset), with no index. Batches start on 4096-byte boundaries so a batch is written in whole blocks.
- **Group commit with a leader.** One flush makes every commit in the batch durable, so many threads committing at once share flushes (the demo's step 1 shows the count). The leader releases the lock before it writes, so the next batch fills while this one is flushed.
- **A checksum chain.** Each batch names the previous batch's checksum. The old bytes left in a recycled segment, or a batch torn by a crash, cannot pass as the next batch: the scan stops there.
- **Relaxed commits.** Like PostgreSQL's `synchronous_commit = off` ([Asynchronous Commit](https://www.postgresql.org/docs/current/wal-async-commit.html)), a relaxed commit returns before its record is flushed, and a timer (PostgreSQL's `wal_writer_delay`, 200 ms by default, [WAL configuration](https://www.postgresql.org/docs/current/runtime-config-wal.html)) flushes it later. Crossdock's modules use durable commits only.
- **Recycling segments.** A segment no longer needed is renamed and its header rewritten instead of deleting it and creating a new one, so the log does not allocate a file while commits wait.

### 3. Stack concepts

- **`Condvar`.** Waiters sleep on a condition variable with the state lock released, and the leader wakes them all with `notify_all` after a flush. A woken thread checks its condition again, since wakeups can be spurious ([`std::sync::Condvar`](https://doc.rust-lang.org/std/sync/struct.Condvar.html)).
- **`wait_timeout` for the timer.** The relaxed thread waits on a condition variable with a timeout, so `Drop` can stop it at once instead of waiting out a sleep ([`Condvar::wait_timeout`](https://doc.rust-lang.org/std/sync/struct.Condvar.html#method.wait_timeout)).
- **Trait objects across crates.** `crossdb-page` cannot depend on `crossdb-wal` (the WAL depends on the page crate's tuple checks), so the store takes an `Arc<dyn LogFlush>` and `Wal` implements it.

### 4. Change it yourself

- **Add a record kind:** kinds 1 to 5 are taken (5 is DB 17's checkpoint). Specify its body on the Storage Format page first (rule 14), add a `RecordBody` variant, its encoding in `encode_record` and its checks in `decode_record`, and add it to the golden example (`src/golden.rs`) as a new format version.
- **Change a default:** `WalOptions::default` (`wal.rs:71`): the segment size, the relaxed delay and the blocking limit.
- **Add a WAL event:** as for a page event: a variant in `crates/crossdb-sys/src/events.rs`, its severity in `diag.rs` and an entry in the console test's `events()`.

### 5. Explain it

**2 minutes:** "Every change is written to a log, and the log is flushed to disk before the changed page is. A commit is durable once its record is flushed. Many threads commit at once, so the first one that needs a flush writes everybody's records in one go, and the rest just wait for it. The log is split into 64 MiB files; old ones are reused once nothing needs them, and a reader such as a backup can hold them until it is done. If the machine dies in the middle of a write, the next open finds where the good log ends and cuts there."

**10 minutes:** walk through the commit flow above, then the trade-offs: how group commit trades a little latency for far fewer flushes, why the checksum chain makes the end of the log unambiguous, and why a hold that never moves is a warning, not an error.

### 6. Q&A drill

- *What does a durable commit cost?* One flush of its batch, shared with every commit in the same batch. Benchmarks are deferred until after the MVP (rules 20 and 22).
- *Can a crash lose a durable commit?* No: `commit` returns only after the flush that covers its record. A relaxed commit can be lost.
- *What stops a segment from being recycled?* The scan start, every retention hold and, from DB 17, what the latest checkpoint keeps.

### 7. Glossary

- **LSN:** log sequence number, the byte offset of a record in the log's stream.
- **Batch:** the unit the log writes and flushes: a header and the records of one group commit, padded to 4096 bytes.
- **Scan start:** where opening starts reading; a batch's LSN, kept in the control file.
- **Retention hold:** a named LSN before which the log must not be recycled.
- **CLR:** a compensation log record, logged when a change is undone; its undo-next LSN says what to undo next.

### 8. Exercises (with answers)

1. Run `cargo run -p crossdb-wal-demo`. *Step 1 prints 200 commits made durable in far fewer flushes.*
2. In `PageStore::keep_wal_rule` (`crates/crossdb-page/src/store.rs:498`), return `Ok(())` at once, then run `cargo test -p crossdb-wal --test wal the_wal_rule`. *The test fails: "the page write flushed the log first".*
3. In `Inner::release_hold` (`wal.rs:1482`), remove the call to `recycle`, then run `cargo test -p crossdb-wal --test wal a_hold_keeps`. *The test fails: after the release every segment is still there, so the segment count does not drop.*

## DB 17: recovery and checkpoints

DB 17 (JAM-744) makes a crash lose nothing that was acknowledged. After a crash, recovery replays the log of DB 16 onto the pages of DB 13: it redoes what the pages lack and undoes what transactions that never committed left behind. Checkpoints bound how much log recovery reads. This is an MVP ticket under rule 22, so this chapter is short. The crash harness, simulation and the fuzz targets of the new formats wait for JAM-1035; the benchmarks wait for the final phase (rule 20).

### 1. Code map and flow

Start with `crates/crossdb-recovery/src/recover.rs`: `recover` (`:147`) is the whole algorithm in three loops.

1. **Analysis.** `Wal::latest_checkpoint` (`crates/crossdb-wal/src/wal.rs:617`) returns the checkpoint the control file names. Its active transactions and dirty pages seed two tables. The loop reads from the checkpoint's begin LSN (or the scan start when there is none): a commit or abort removes the transaction, a change or CLR adds or updates it, and a page seen for the first time is dirty from that record's batch LSN (`LogReader::batch`, `wal.rs:1574`).
2. **Redo.** It reads from the lowest recovery LSN and hands each change or CLR whose page is dirty to `PageCache::redo` (`crates/crossdb-recovery/src/cache.rs:481`), which applies it only when the page's LSN is below the record's LSN, and sets the page's LSN to it.
3. **Undo.** Every loser goes into one max-heap keyed by its undo-next LSN. Each step (`undo_step`, `recover.rs:79`) reads one record with `Wal::read_at`, applies its inverse (`apply::inverse`, `apply.rs:48`) and logs a CLR (`PageCache::compensate`, `cache.rs:516`). A transaction whose undo-next reaches 0 gets its abort record (`PageCache::abort`, `cache.rs:559`).
4. A checkpoint ends recovery (`checkpoint::take`, `checkpoint.rs:87`), so the next crash starts from here.

A checkpoint: `take` asks the log for the begin LSN (`Wal::checkpoint_begin`, `wal.rs:599`), captures the two tables (`PageCache::capture`, `cache.rs:601`, through `CheckpointSource` in `crates/crossdb-page/src/checkpoint.rs`), and writes them (`Wal::write_checkpoint`, `wal.rs:607`): append, flush, then the control file. `Checkpointer::run` (`checkpoint.rs:174`) does the same from a thread, by time or by log size.

A live change: `PageCache::change` (`cache.rs:304`) appends the record, applies it, marks the page dirty and updates the transaction table under one lock. `PageCache::rollback` (`cache.rs:432`) runs undo for one transaction.

### 2. Designs and why

- **ARIES.** Analysis, then redo of all history (winners and losers alike), then undo of the losers, with a compensation log record (CLR) for each undone change (Mohan et al., "ARIES", ACM TODS 17(1), 1992, [doi:10.1145/128765.128770](https://doi.org/10.1145/128765.128770)). Redoing everything first puts every page back exactly as it was at the crash, so undo works on a known state.
- **CLRs make undo restartable.** A CLR's undo-next LSN points past the change it undid. If recovery itself crashes, the next run redoes the CLRs and continues from there; no change is undone twice. `kill.rs` kills a recovery during undo to prove it.
- **Fuzzy checkpoints.** Transactions keep running while a checkpoint is taken. The begin LSN is noted first, so anything logged after it is read again by analysis; the tables are captured under the cache's lock, so each change is in them whole or not at all.
- **Batch LSNs where reading starts** (decision 18). A checkpoint's begin LSN and every recovery LSN are batch LSNs, because the log can only be read, checked, from the start of a batch. A page's own LSN stays the LSN of the last record applied to it, so redo still decides record by record; the few records before the change that a batch start adds are skipped by that check.
- **The page cache is a stand-in.** `PageCache` never evicts. It is the smallest thing that keeps the WAL rule and gives checkpoints a consistent capture; DB 14's buffer manager replaces it (decision 3).

### 3. Stack concepts

- **`BinaryHeap` for global undo.** Rust's [`BinaryHeap`](https://doc.rust-lang.org/std/collections/struct.BinaryHeap.html) is a max-heap, so popping `(undo_next, txn)` always undoes the newest record of any loser next: the log is read backwards once, not once per loser.
- **Killing a child process.** `kill.rs` re-runs its own test binary as a child (`--exact child --ignored`) and kills it with [`Child::kill`](https://doc.rust-lang.org/std/process/struct.Child.html#method.kill) (`SIGKILL` on Unix), so no destructor or flush runs: as close to a power cut as a process can get without a VM.
- **A trait to cross a layer.** `crossdb-page` holds `CheckpointSource`, so the checkpointer works with any page cache, and DB 14 can implement it without depending on `crossdb-recovery`.

### 4. Change it yourself

- **Change the checkpoint defaults:** `CheckpointOptions::default` (`checkpoint.rs`): 5 minutes and 1 GiB, after PostgreSQL's `checkpoint_timeout` and `max_wal_size`.
- **Add a page operation:** add the change to `apply` and its inverse to `inverse` (`apply.rs`); give it a golden example as a new `wal-segment` version (rule 14).
- **Add a recovery metric:** a field in `Stats` (`stats.rs`), registered in `stats`, updated from `recover`.

### 5. Explain it

**2 minutes:** "The log has every change. After a crash we read it from the last checkpoint: first to learn which transactions were still open and which pages might be stale, then to replay every change the pages missed, then to roll back the open transactions, logging each rollback step so a second crash can pick up where we stopped. A checkpoint every few minutes notes what was open and what was dirty, so recovery reads minutes of log, not all of it."

**10 minutes:** walk through the three loops of `recover`, then the fuzzy checkpoint: why the begin LSN comes first, why the capture takes the cache's lock, and why the control file is written only after the checkpoint record is flushed.

### 6. Q&A drill

- *Can a crash lose an acknowledged commit?* No: `kill.rs` kills a writer after commits, mid-batch, during a checkpoint, during undo and during redo, and every acknowledged commit is read back.
- *What if recovery crashes?* The next recovery redoes its CLRs and carries on: `kill.rs` checks that the CLRs of both runs add up to the loser's 12,000 changes.
- *How much log does recovery read?* From the oldest of the checkpoint's begin LSN and its lowest recovery LSN to the end, plus, for undo, back to the oldest loser's first record.

### 7. Glossary

- **Winner / loser:** a transaction with / without a commit record in the log at the crash.
- **Recovery LSN:** for a dirty page, the batch LSN of its first change since it was last written; redo starts at the lowest.
- **Begin LSN:** where a checkpoint's analysis starts: the log's open batch when the checkpoint began.
- **Undo-next LSN:** the next record of a transaction to undo; 0 when nothing is left.

### 8. Exercises (with answers)

1. Run `cargo run -p crossdb-recovery-demo`. *Step 2 prints the loser's CLRs; step 3 reads back every acknowledged order.*
2. In `PageCache::redo` (`cache.rs:481`), remove the `page_lsn(current) >= lsn` check (`cache.rs:499`), then run `cargo test -p crossdb-recovery --test recovery pages_written_before`. *The test fails: a page already written is redone.*
3. In `recover`, skip `cache.abort(txn)`, then run `cargo test -p crossdb-recovery --test recovery committed_changes`. *The test fails: the loser has no abort record, so it is a loser again at the next open.*

## DB 28a: single-writer transactions

DB 28a (JAM-1004) puts transactions on top of DB 17's page cache: one writer at a time, readers alongside it, each reader on a snapshot of the latest commit when it began. It adds no on-disk format. This is an MVP ticket under rule 22, so this chapter is short; the benchmarks wait for the final phase (rule 20). DB 28 (below) replaced its whole-page old versions with row undo.

### 1. Code map and flow

Start with `crates/crossdb-txn/src/engine.rs`, then the versions in `crates/crossdb-recovery/src/cache.rs`.

1. **Open.** `Engine::open` (`engine.rs:144`) opens the log and the page store, runs DB 17's `recover`, and starts the checkpointer.
2. **A write.** `Engine::begin_write` (`engine.rs:294`) takes the writer's turn from `WriterQueue::acquire` (`queue.rs:40`), picks the ID (the log's next LSN + 1) and registers the writer with `PageCache::begin_private` (`cache.rs:270`). `WriteTxn::insert` (`engine.rs:429`) reads the page as the writer sees it, picks the lowest dead slot or a new one, and calls `PageCache::change` (`cache.rs:320`). `PageCache::logged` (`cache.rs:349`) applies the change to the writer's private copy of the page, appends the record, and keeps the copy with the batch LSN of the writer's first change to that page.
3. **A commit.** `WriteTxn::commit_with` (`engine.rs:479`) calls `PageCache::commit_pages` (`cache.rs:404`), which, under the cache's lock, appends the commit record, increments the commit sequence number and publishes every private page as a new version (`PageCache::publish`, `cache.rs:245`; since DB 14 the versions are in the buffer pool). Then, for a durable commit, it waits for the flush.
4. **A read.** `Engine::begin_read` (`engine.rs:224`) pins the current sequence number (`PageCache::pin`, `cache.rs:178`). `ReadTxn::page` checks the age limit (`ReadTxn::check`, `engine.rs:353`), then reads with `PageCache::page_at` (`cache.rs:198`): per page, the newest version at or below the pin. Dropping the `ReadTxn` unpins (`cache.rs:186`), and `PageCache::collect` (`cache.rs:222`) drops the versions nothing can see any more.
5. **A rollback.** `WriteTxn::rollback` or `Drop` (`engine.rs:558`) runs `WriteTxn::undo` (`engine.rs:529`): DB 17's `rollback` writes a CLR per change to the private copies, then `PageCache::abort` (`cache.rs:553`) writes the abort record and drops the copies. Since DB 14 (decision 19) it also gives each page it dropped a copy of the abort record's LSN, on the unchanged current version, and marks it dirty from the writer's recovery LSN. Without that, a checkpoint taken after a mid-transaction log flush could begin after the changes but before their CLRs, and restart would redo CLRs on pages that never held the changes (`a_rollback_that_spans_a_checkpoint_survives_a_clean_restart_and_a_crash`).
6. **A checkpoint** captures the committed dirty pages and the writer's private pages (`cache.rs:601`).

### 2. Designs and why

- **Committed page versions, no-steal** (decision 4). The writer never changes a page anyone else can see: it changes a copy. Readers therefore never see a partial write and never wait. The rejected options were SQLite-style page versions kept in the WAL and an LMDB-style copy-on-write B+tree. Both change how pages reach disk; this design keeps DB 16's and DB 17's on-disk formats as they are.
- **One lock publishes a whole commit.** The commit record and the new versions appear under the same lock, and a reader's pin is a single number. So a snapshot holds either all of a commit's pages or none of them. `readers_on_other_threads_never_see_a_partial_commit` checks this on four threads.
- **Rollback still writes CLRs.** Dropping the copies would be enough in memory. But recovery repeats history: it redoes the writer's records from the log, so it needs the CLRs and the abort record to undo them again (DB 17 decision 9).
- **Private pages are in the checkpoint** (decision 15). Say a checkpoint begins after the writer's first change and leaves the private page out. Redo would then skip that change, and undo would try to remove a row that is not on the page. `a_checkpoint_lists_the_writers_private_pages_and_recovery_undoes_them` covers this.
- **IDs from the log's end** (decision 14). With one writer, every transaction that logs anything moves the log forward, so the next LSN + 1 is always new. That holds across restarts too, with no counter stored anywhere. Two transactions that log nothing can share an ID, but such a transaction never reaches the log.
- **Borrowed transactions.** `ReadTxn<'e>` and `WriteTxn<'e>` borrow the `Engine`, so `close(self)` cannot compile while one is still alive.

### 3. Stack concepts

- **`Arc<Vec<u8>>` versions.** A published version is shared, never changed. Readers clone the `Arc` instead of the bytes (since DB 14, inside the buffer pool's `PageRef`) ([`Arc`](https://doc.rust-lang.org/std/sync/struct.Arc.html)).
- **`Condvar::wait_timeout` for the queue.** Each waiter sleeps on one [`Condvar`](https://doc.rust-lang.org/std/sync/struct.Condvar.html) with what is left of its deadline. It goes only when its ticket is at the front of the `VecDeque` and nobody holds the turn. A waiter that times out leaves the queue and wakes the others, so the next in line can go.
- **`Drop` for rollback.** [`Drop`](https://doc.rust-lang.org/std/ops/trait.Drop.html) runs when a `WriteTxn` goes out of scope, so an early return or a `?` rolls the transaction back and frees the writer's turn.
- **Lifetimes as a shutdown check.** `close(self)` takes the engine by value, and the borrow checker refuses that while a borrowed transaction exists ([The Rust Book, ch. 10.3](https://doc.rust-lang.org/book/ch10-03-lifetime-syntax.html)).

### 4. Change it yourself

- **Change the defaults:** `EngineOptions::default` (`engine.rs`): `writer_wait` 5 seconds, `snapshot_age` 15 minutes.
- **Add a row operation:** add the method to `WriteTxn` with the `RowOp` it logs. A new `RowOp` needs `apply` and `inverse` (`crossdb-recovery/src/apply.rs`) and a new `wal-segment` version (rule 14).
- **Add a transaction metric:** a field in `Stats` (`crossdb-txn/src/stats.rs`), updated in `engine.rs`.

### 5. Explain it

**2 minutes:** "One writer at a time. The writer changes private copies of pages, so nobody else sees half a transaction. Commit writes the commit record and swaps in all the new page versions at once. A reader remembers which commit was latest when it started and keeps reading those versions, however many commits come after. Rollback logs its undo steps, so a crash replays it correctly. A second writer waits its turn for up to 5 seconds, then gets a retryable WriterBusy error."

**10 minutes:** walk through `logged`, `commit_pages` and `page_at`. Then explain why the CLRs stay, why the checkpoint lists private pages, and how old versions are dropped once the oldest pin moves on.

### 6. Q&A drill

- *Can a reader see half a commit?* No. A commit's pages are published under one lock as one sequence number, and a reader sees per page the newest version at or below its pin.
- *Why not just drop the copies on rollback?* Recovery would redo the writer's logged changes after a crash, and without CLRs it could not tell they were undone.
- *What holds memory?* Old versions, while a reader pins them. The age limit (15 minutes) bounds that, and each commit releases idle readers past it.

### 7. Glossary

- **Commit sequence number:** counts published commits; a reader's snapshot is one of them.
- **Pin:** a reader's hold on a sequence number, so the versions it can see are kept.
- **Private copy:** the writer's copy of a page, which only it sees until its commit.
- **No-steal:** uncommitted changes are never written to the data files.

### 8. Exercises (with answers)

1. Run `cargo run -p crossdb-txn-demo -- shell ../tdir`, then type `begin`, `insert hi`, `snap`, `commit`, `read 0`, `read` and `quit`. *Snapshot 0 shows no rows; a new reader shows `hi`.*
2. In `PageCache::collect` (`cache.rs:222`), use `inner.seq` instead of the oldest pin, then run `cargo test -p crossdb-txn --test txn a_reader_keeps`. *The test fails: an old reader's version is dropped while it still reads.*
3. In `PageCache::capture` (`cache.rs:601`), skip the writer's pages, then run `cargo test -p crossdb-txn --test txn a_checkpoint_lists`. *The test fails on the capture's page list.*

## DB 14: the buffer manager

DB 14 (JAM-741) puts a buffer pool under DB 28a's page versions, so CrossDB works on data larger than memory. Pages are kept under a byte budget and evicted when it is full. The writer's private pages, and the old versions readers still need, spill to scratch files instead of failing. This is an MVP ticket under rule 22, so this chapter is short; the benchmarks and the spike wait (JAM-1044, JAM-1043).

### 1. Code map and flow

Start with `crates/crossdb-buffer/src/pool.rs`, then see how `crates/crossdb-recovery/src/cache.rs` uses it.

1. **Open.** `Engine::open` builds the pool (`engine.rs:157`; `BufferPool::new`, `pool.rs:246`), which empties `spill/`. It then recovers through the pool and starts the background writer (`engine.rs:160`; `pool.rs:932`).
2. **A read.** `PageCache::page_at` (`cache.rs:198`) names the version under the cache's lock (`Inner::at`, `cache.rs:73`), then reads it with `PageCache::read` (`cache.rs:134`) after releasing that lock.
   - `BufferPool::get` (`pool.rs:565`) returns a `PageRef` on a hit.
   - On a miss it makes room (`make_room`, `pool.rs:402`) and marks the frame loading. It reads the data file or spill slot with the pool's mutex released, then installs the bytes (`install`, `pool.rs:351`).
3. **Eviction.** `make_room` asks `victim` (`pool.rs:380`), the clock-sweep, for a frame. `evict` (`pool.rs:507`) then writes it back (`write_back`, `pool.rs:482`), spills it (`spill`, `pool.rs:451`) or just drops it.
4. **A change.** `PageCache::logged` (`cache.rs:349`) reads the page, applies the change and appends the record. It stores the result with `BufferPool::set` (`pool.rs:653`): as a private copy for the writer, else as the current version, dirty from the record's batch.
5. **A commit.** `PageCache::commit_pages` (`cache.rs:404`) publishes each private page with `PageCache::publish` (`cache.rs:245`).
   - That calls `BufferPool::publish` (`pool.rs:717`), which keeps the old version only if a pin can see it.
   - Then `end_txn` (`pool.rs:840`) deletes the transaction's spill files.
6. **Background writing.** Past `dirty_start`, `nudge` (`pool.rs:321`) wakes the writer thread. `write_down` (`pool.rs:895`) writes the oldest dirty pages until they are under `dirty_stop`.
7. **Close.** `Engine::close` (`engine.rs:319`) stops the writer, flushes and takes the shutdown checkpoint. It then calls `BufferPool::close` (`pool.rs:987`), which empties `spill/`. An engine dropped without `close` (a crash in the tests) stops and joins the writer in `Drop for Engine` (`engine.rs:328`, decision 20), so the data directory's lock is released when the drop returns.

### 2. Designs and why

- **A classic pool** (decision 1). A table maps (page, version) to a frame, as in PostgreSQL's shared buffers. The alternatives were pointer swizzling (LeanStore) and virtual-memory translation (vmcache). Both need `unsafe`, and the DB 14a spike measures them after the MVP ships.
- **Clock-sweep** (decision 3) approximates least-recently-used without moving entries on every hit: a hit only raises a small counter.
- **Guards, not copies** (decision 8).
  - A `PageRef` is an `Arc` of the frame's bytes, and the frame is pinned while `Arc::strong_count` is above 1.
  - So the pool needs no explicit unpin call, and a guard dropped on any path unpins.
- **Load outside the lock** (decision 9).
  - A miss reserves its room first, so the budget holds even while the read is in flight.
  - A second reader of the same frame waits on a condition variable instead of reading the page twice.
- **Spilling instead of stealing** (decisions 5 and 6).
  - Under no-steal, a private page cannot go to its data file, and old versions are not in the data file at all.
  - So both go to `spill/` files. Nothing reads these after a crash: the WAL has everything recovery needs.
- **The WAL rule stays in one place.** The pool writes only through `PageStore::write`, which already flushes the log past the pages' LSNs (DB 13, DB 16).
- **Writing never fails for room.**
  - A change is already logged when it reaches the pool, so failing then would leave the log and memory disagreeing.
  - With nothing to evict, `bypass` (`pool.rs:696`) writes the page to its spill file or data file instead.

### 3. Stack concepts

- **`Arc::strong_count` as a pin count** ([`Arc`](https://doc.rust-lang.org/std/sync/struct.Arc.html)). The pool holds one reference, and each guard adds one.
- **`Condvar`** ([docs](https://doc.rust-lang.org/std/sync/struct.Condvar.html)).
  - Readers wait on `loaded` while another thread reads a frame in.
  - The background writer waits on its signal with `wait_timeout`, so it also wakes once every period.
- **`Weak`** ([docs](https://doc.rust-lang.org/std/sync/struct.Weak.html)). The writer thread holds a weak reference, so it does not keep the pool alive, and dropping the pool stops it.
- **Positional I/O on a shared file.** `DurableFile` reads take `&self` and an offset, so a spill slot can be read through an `Arc` handle with no lock held.

### 4. Change it yourself

- **Change the defaults:** `BufferOptions::default` (`pool.rs`): budget 128 MiB, ratios 10% and 5%, period 1 second. The engine passes them in through `EngineOptions::buffer`.
- **Change the replacement policy:** edit `victim` (`pool.rs:380`) only. Then run `cargo test -p crossdb-buffer` and `cargo test -p crossdb-txn --test buffer`.
- **Change the spill layout:** never in place, because `spill/1` is a registered format (rule 14). A new layout is `spill/2`, with its own wiki section and golden files, and a reader that still reads version 1.

### 5. Explain it

**2 minutes:** "The database keeps pages in a fixed amount of memory. When memory is full, a clock hand goes round the pages and evicts one nobody used recently. A changed page is written back first, and only after the log describing the change is on disk. A transaction too big for memory, and old page versions a long-running reader still needs, go to scratch files instead of failing. Readers hold guards, so a page in use is never evicted; if every page is in use, the read fails with an out-of-memory error."

**10 minutes:** walk through `get`, `make_room`, `victim` and `evict`. Then show `publish` and when it keeps the old version. End with the background writer and the WAL rule.

### 6. Q&A drill

- *Can a page reach disk before its log record?* No. Every write goes through `PageStore::write`, which flushes the log past the page's LSN first. `a_dirty_page_reaches_its_data_file_only_on_write_back_and_only_after_its_log_records` checks it.
- *What happens to spill files after a crash?* Nothing reads them: recovery rebuilds from the log, and the next open empties `spill/`.
- *Why is `OutOfMemory` not transient?* It is the existing code 53200, which the user approved as not transient (decision 13). It means the budget is too small for the pages held at once.

### 7. Glossary

- **Frame:** one page version held in memory.
- **Pin:** a live `PageRef` on a frame. A pinned frame is not evicted.
- **Dirty page:** a current version changed since it was last written. Its recovery LSN is the batch of its first such change.
- **Spill file:** a scratch file in `spill/` for private pages or old versions.
- **Dirty ratio:** dirty bytes as a share of the budget. It triggers the background writer.

### 8. Exercises (with answers)

1. Run `cargo run -p crossdb-buffer-demo -- shell ../bdir 2`, then type `write 6 a`, `snap`, `hold 6 b`, `spill`, `commit`, `snapread 0 3` and `quit`. *`spill` lists a `txn-` file, and snapshot 0 still shows `["a"]`.*
2. In `victim` (`pool.rs:380`), remove the `f.pinned()` check, then run `cargo test -p crossdb-buffer --test pool a_read_fails`. *The test fails: a pinned frame is evicted and the read succeeds.*
3. In `PageCache::publish` (`cache.rs:245`), set `keep_old` to `false`, then run `cargo test -p crossdb-txn --test buffer a_reader_keeps`. *The test fails: the reader's old version is gone.*

## DB 28: multi-version reads

DB 28 (JAM-755) keeps the row versions old snapshots read, instead of a whole old copy of every changed page. A commit keeps **row undo** (the before-images of the rows it changed) or, where that would be larger, a **page copy**. The writer is still one at a time. This is an MVP ticket under rule 22, so this chapter is short; the machinery waits for DB 28m (JAM-1054) and the optimization for the final phase (JAM-1055).

### 1. Code map and flow

Start with the trait `VersionStore` (`crates/crossdb-recovery/src/versions.rs:22`), then `PageCache::publish` (`crates/crossdb-recovery/src/cache.rs:416`), then `Mvcc` (`crates/crossdb-mvcc/src/store.rs`).

1. **Open.** `Engine::open` builds `Mvcc` with the alert at 25% of the buffer budget (`engine.rs:174`), gives it to the cache with `PageCache::set_versions` (`cache.rs:170`) before recovery, and starts the pruner (`Mvcc::start_pruner`, `store.rs:284`).
2. **A commit publishes a page.** `publish` (`cache.rs:416`) first asks whether any pin still needs the old current version: a pin at or after the newest kept copy's `until`. If one does and the old page existed, it diffs the slots (`changed_slots`, `cache.rs:816`) and sums the records' sizes. At or under half the page, it hands the records to `Mvcc::keep` (`store.rs:351`), notes the commit in `row_commits`, and sets the has-older-versions flag on the live slots that now have a chain. Over half, or for a new page, it keeps the old page as a copy, as DB 28a did.
3. **A snapshot reads.** `ReadTxn::rows` and `ReadTxn::row` (`engine.rs:403`, `engine.rs:416`) call `PageCache::rows_at` and `row_at` (`cache.rs:313`, `cache.rs:339`). `read_at` (`cache.rs:262`) names the base: the oldest page version whose `until` is above the snapshot. A live tuple with its flag clear is read straight from the base. Otherwise the store's oldest record with `seq` above the snapshot and below the base's next commit fills the slot (`VersionStore::before`). `page_at` (`cache.rs:282`) rebuilds a whole page the same way.
4. **Inline GC.** Each `pin` and `unpin` (`cache.rs:238`) runs `collect` (`cache.rs:382`): copies whose `until` is at or below the oldest pin go, and the store drops records whose `seq` is at or below it (`Mvcc::collect`, `store.rs:419`).
5. **The pruner.** `prune_chain` (`store.rs:111`) keeps version `j` only if a pin lies in `[seq of version j-1, seq of version j)`: the snapshots that read exactly that version. The pruner thread runs it when a chain passes 8 versions and every second; `Mvcc::prune` (`store.rs:202`) runs it by hand and emits `mvcc.pruned`.
6. **The size alert.** `gauges` (`store.rs:258`) runs after every change in size. Past `alert_bytes` it emits `txn.version_store_large` once, and again only after the store has dropped back under the limit.
7. **Restart.** Versions live in memory, so a restart starts with none. `read_data` (`crates/crossdb-buffer/src/pool.rs:235`) clears the flag on every tuple a page brings from its data file.

### 2. Designs and why

- **Row undo by default** (decision 7): before-images kept apart from the table, as in HyPer ([Neumann, Mühlbauer and Kemper, SIGMOD 2015](https://db.in.tum.de/~muehlbau/papers/mvcc.pdf)), so a small change keeps a few bytes, not a 64 KiB page. The alternative of writing new versions into the table, as PostgreSQL does, needs [VACUUM](https://www.postgresql.org/docs/current/routine-vacuuming.html) to reclaim the old ones.
- **A page copy when it is smaller** (decision 11). A new page has no rows to undo, and a change of over half the page would keep more bytes as records than as a copy.
- **Only when needed.** Nothing is kept for a commit that no pinned snapshot can see, so a database with no long readers keeps no versions.
- **A hook across the layers** (decision 15). `crossdb-recovery` is in the storage layer and cannot depend on `crossdb-mvcc` (transactions layer), so the cache calls a trait it owns, as DB 17 did with `CheckpointSource`.
- **Not logged** (decision 8). Row versions serve snapshots that a crash ends anyway, so logging them would only slow commits. The flag is therefore a hint: it is cleared on load, masked in old-image checks (`same_tuple`, `crates/crossdb-recovery/src/apply.rs:21`) and removed from every tuple the engine logs or returns (`clear_version_flag`, `apply.rs:11`).
- **A fixed record now** (decision 17). `version-record/1` is the layout DB 32 will persist, so it is specified, has golden files and goes through the format gate already.

### 3. Stack concepts

- **`OnceLock`** ([docs](https://doc.rust-lang.org/std/sync/struct.OnceLock.html)). The cache's version store is set once, after the cache is built and before any reader, without a lock on every read.
- **Trait objects** ([`dyn`](https://doc.rust-lang.org/std/keyword.dyn.html)). `Arc<dyn VersionStore>` lets the storage layer call code from a higher layer it cannot name.
- **`Condvar::wait_timeout_while`** ([docs](https://doc.rust-lang.org/std/sync/struct.Condvar.html#method.wait_timeout_while)). The pruner sleeps until a long chain or a stop is signalled, or the period passes.
- **`Weak`** ([docs](https://doc.rust-lang.org/std/sync/struct.Weak.html)). The pruner thread upgrades a weak reference each round, so it does not keep the store alive.
- **`BTreeMap::range`** ([docs](https://doc.rust-lang.org/std/collections/struct.BTreeMap.html#method.range)). "Is any pin at or after `covered`?" is one range lookup.

### 4. Change it yourself

- **Change the page-copy threshold:** `MvccOptions::copy_percent` (default 50), through `EngineOptions::mvcc`. 0 keeps a page copy for every change, as DB 28a did (`crates/crossdb-txn/tests/buffer.rs` uses that). Run `cargo test -p crossdb-txn`.
- **Change the pruner's triggers:** `prune_chain` and `prune_every`. Run `cargo test -p crossdb-txn --test mvcc`.
- **Change the record layout:** never in place: `version-record/1` is registered (rule 14). A new layout is `version-record/2`, with its own wiki section and golden files.

### 5. Explain it

**2 minutes:** "A reader sees the database as it was when it started. When the writer changes a row while a reader still needs the old one, the engine keeps the old row in memory, tagged with the commit that replaced it. A reader that finds a newer row walks back to the version it should see. If a commit changes most of a page, keeping the old page is cheaper, so it does that instead. Old versions are dropped as soon as no reader can see them, and a background pruner also drops versions between two readers that neither one needs."

**10 minutes:** walk through `publish` and its two choices, then `read_at` and `row_at`, then `collect` and `prune_chain`, and end with the size alert and why nothing here is logged.

### 6. Q&A drill

- *What does a crash lose?* Only the versions, which only the snapshots the crash ended could read. Every commit is in the WAL. `a_crash_with_row_versions_held_recovers_every_commit` checks it.
- *Why is the flag never trusted after a restart?* It is not logged, so a page written while it was set would carry a stale hint. `read_data` clears it, and `the_has_older_versions_flag_is_a_hint_that_never_reaches_disk_or_callers` checks that.
- *Which versions does the pruner keep?* For each slot, exactly those some pinned snapshot reads (`the_pruner_removes_versions_between_snapshots`).

### 7. Glossary

- **Row undo:** the before-images of the rows a commit changed, kept for older snapshots.
- **Page copy:** a whole old version of a page, kept instead of row undo.
- **Chain:** the versions of one slot, oldest commit first.
- **Pin:** the commit sequence number a snapshot reads at.
- **Inline GC:** freeing versions at or below the oldest pin when pins change.
- **Pruner:** the thread that frees versions no pin reads, including those between pins.
- **Has-older-versions flag:** bit 0 of a tuple's flags; a hint that the slot has a chain.

### 8. Exercises (with answers)

1. Run `cargo run -p crossdb-mvcc-demo -- shell ../mdir`, then type `begin`, `insert a1`, `commit`, `snap`, `begin`, `replace 0 a2`, `commit`, `chain 0`, `read 0`, `read` and `quit`. *`chain 0` shows one version (a1), snapshot 0 reads a1 and a new reader reads a2.*
2. In `publish` (`cache.rs:416`), add `&& false` to the condition `undo <= st.copy_threshold(id.size())`, then run `cargo test -p crossdb-txn --test mvcc snapshots_at`. *The test fails: every commit keeps a page copy, so the page has 4 versions where the test expects 1.*
3. In `prune_chain` (`store.rs:111`), change `*p < v.seq` to `*p <= v.seq`, then run `cargo test -p crossdb-txn --test mvcc the_pruner`. *The test fails: the pruner frees 8 versions, not 9, because it keeps the newest one for the new snapshot, which reads the page itself.*

## DB 27: embedded mode, the C ABI

DB 27 (JAM-754) lets a program run CrossDB inside its own process through one shared library, `libcrossdb.so` or `crossdb.dll`, and its C interface `c-abi/1` ([CrossDB-C-ABI](CrossDB-C-ABI)). C and C# call the same exports. This is an MVP ticket under rule 22, so this chapter is short; the benchmarks and fuzz targets wait for DB 27m (JAM-1011).

### 1. Code map and flow

Start with the declaration file `crates/crossdb-ffi/abi/crossdb.abi`, then `crates/crossdb-ffi/src/exports.rs`, then `src/statement.rs`.

1. **Declare.** Every constant, handle, struct and export is declared once in `crossdb.abi`. `testing/crossdb-abigen` generates `include/crossdb.h`, `src/abi.rs` and `src/Crossdock.CrossDb.Native/CrossDbNative.g.cs` from it.
2. **Open.** `crossdb_open` (`exports.rs:432`) checks the caller's version (major equal, minor not newer), takes the DB 17a directory lock and runs recovery. A failed open still writes a handle, so the caller can read `crossdb_db_error` and then free it with `crossdb_close` (`exports.rs:468`).
3. **Every call** runs under `guard` (`exports.rs:34`), which catches a panic and returns `CROSSDB_PANIC`. A connection call goes through `conn_call` (`exports.rs:211`): it takes the handle's in-use flag (a second thread gets `CROSSDB_MISUSE`), refuses poisoned handles unless the call is `Access::Free` or `Access::Drain` (`exports.rs:194`), and stores the outcome in the connection's error record.
4. **Prepare and bind.** `crossdb_prepare` (`exports.rs:708`) calls `statement::prepare` (`statement.rs:59`). That function parses a built-in command (`command.rs:53`) or parses, binds and plans CrossQL (`crossql.rs:60`). `crossdb_bind` (`exports.rs:794`) decodes `row-record/1` value bytes, and `crossdb_bind_text` reads canonical text (`value.rs`).
5. **Run.** `crossdb_execute` (`exports.rs:889`) runs `statement::run` (`statement.rs:80`) on the calling thread. `crossdb_fetch` (`exports.rs:922`) hands out its batches. `crossdb_submit` (`exports.rs:1011`) sends the same work to the worker threads (`Workers::submit`, `queue.rs:168`). The finished `Done` goes to the connection's `CompletionQueue::push` (`queue.rs:70`), which sets the wait handle. `crossdb_wait` (`exports.rs:1185`) and `crossdb_poll` (`exports.rs:1123`) take completions oldest first (`queue.rs:83`, `queue.rs:96`).
6. **Read.** `batch::build` (`batch.rs:293`) lays results out in columns. `crossdb_batch_info` (`exports.rs:1371`) returns the header, and `crossdb_value_text` (`exports.rs:1449`) gives a value's canonical text.

### 2. Designs and why

- **One declaration file** (decisions 13 and 32), so the C header, the Rust signatures and the C# declarations can't drift apart. `abi.rs` checks at compile time that each export matches its declaration, the C# `Layout()` test checks struct offsets in the running .NET, and `crossdb-abigen check` fails CI on a stale file.
- **A completion queue drained by poll and wait**, the proven design from spike JAM-951. Shared-memory rings are a post-MVP candidate (JAM-997, rule 20).
- **Panics stop at the boundary.** A panic that unwinds out of an `extern "C"` function aborts the process ([The Rustonomicon, "FFI and unwinding"](https://doc.rust-lang.org/nomicon/ffi.html#ffi-and-unwinding)), so every export catches it. A panic in a connection's own code poisons only that connection. A panic in shared code poisons the database, because shared state may be half-changed.
- **Drain still works on a poisoned handle** (decision 45), so the completion that reports a panic can still be collected.
- **One language-neutral conformance suite** (decisions 16 and 42). A Rust crate plans each driver's steps and compares each transcript, so the C and C# drivers only exercise the ABI and can't disagree about what a case means.

### 3. Stack concepts

- **`extern "C"` and `#[unsafe(no_mangle)]`** ([Rust Reference, external blocks and ABI](https://doc.rust-lang.org/reference/items/functions.html#extern-function-qualifier)): a Rust function with the C calling convention and an unmangled name.
- **`catch_unwind`** ([docs](https://doc.rust-lang.org/std/panic/fn.catch_unwind.html)): turns a panic into a value at the boundary.
- **`cdylib` and `rlib`** ([Cargo targets](https://doc.rust-lang.org/cargo/reference/cargo-targets.html#the-crate-type-field)): the crate builds both the shared library C and .NET load and a Rust library its tests and demo link.
- **`LibraryImport`** ([docs](https://learn.microsoft.com/en-us/dotnet/standard/native-interop/pinvoke-source-generation)): .NET's source-generated P/Invoke, used by `CrossDbNative.g.cs`. **`NativeLibrary.SetDllImportResolver`** ([docs](https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.nativelibrary.setdllimportresolver)) lets the test load the library from Cargo's target directory.
- **`eventfd`** ([eventfd(2)](https://man7.org/linux/man-pages/man2/eventfd.2.html)) and Windows events ([CreateEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createeventw)): the wait handle a caller can put in its own event loop.

### 4. Change it yourself

- **Add an export:** declare it in `crossdb.abi` with `since 1.1` and raise the minor version, run `cargo run -p crossdb-abigen -- generate`, write it in `exports.rs` under `guard` and `conn_call`, add a conformance case or a lifecycle test, and add a `crossdb-1.1.abi` snapshot to `golden/c-abi/v1/`. The golden check refuses any change to a 1.0 declaration.
- **Add a built-in command:** `command.rs` (`parse` and `run`) and the table on CrossDB-C-ABI. Run `cargo test -p crossdb-ffi`.
- **Add a conformance case:** append it to `testing/crossdb-crossql-corpus/golden/crossql-corpus/v2/abi-01.cqc`, update `DIGESTS`, then run `cargo test -p crossdb-abi-conformance` and the C# test.

### 5. Explain it

**2 minutes:** "CrossDB can run inside another program as a shared library. The program opens a data directory, opens connections and runs statements, either on its own thread or by submitting them and collecting the completions later, which suits an async runtime like .NET's. Results come back as columns the program reads in place. If the engine panics, the panic is caught at the boundary: the connection, or the whole database if shared state was involved, refuses further work until it is freed, but the program keeps running. The same test cases run from C and from C# to prove both see the same behavior."

**10 minutes:** walk from `crossdb.abi` through the generator, then `crossdb_open`, `guard` and `conn_call`, then the two ways to run a statement, then a batch's layout, then poisoning and why draining still works, and end with the conformance protocol.

### 6. Q&A drill

- *Why does every export catch panics?* An unwinding panic out of an `extern "C"` function aborts the host process. `a_panic_in_shared_code_poisons_the_database` (`tests/lifecycle.rs`) shows the caller gets `CROSSDB_PANIC` and keeps running.
- *What stops two threads using one connection?* The in-use flag in `conn_call`. `misuse_is_refused_and_counted` runs a 2-second `sleep` on one thread and calls from another.
- *How do you know C and C# agree?* Both drivers run the 15 `abi` cases in both modes, and one Rust comparer checks both transcripts (`tests/c_driver.rs`, `ConformanceTests`).

### 7. Glossary

- **Handle:** an opaque pointer to a database, connection, statement, reply or batch.
- **Poisoned:** a handle that refuses work after a panic, until it is freed.
- **Completion queue:** where submitted statements' results wait to be polled.
- **Wait handle:** an OS object that is signalled while the queue holds a completion.
- **Batch:** a block of result rows, laid out by column.
- **Value handle:** how a value above `CROSSDB_INLINE_LIMIT` is fetched separately.
- **Step script / transcript:** what the conformance crate sends a driver, and what the driver prints back.

### 8. Exercises (with answers)

1. Run `cargo run -p crossdb-ffi-demo -- shell`, then type `roundtrip INT128 -5`, `cmd generate 5 2`, `conn c1`, `cmd panic`, `cmd generate 1`, `conn main`, `cmd generate 2`, `status` and `quit`. *Five rows come back in 3 batches; c1 gets `CROSSDB_PANIC`, then `CROSSDB_POISONED`; main still returns two rows; `status` shows c1 poisoned and `panics=1` in the metrics line.*
2. In `crossdb_poll` (`exports.rs:1174`), change `Access::Drain` to `Access::Normal`, then run `cargo test -p crossdb-abi-conformance --test c_driver`. *The queue-mode run fails: the C driver stops with "crossdb_poll gave no completion after crossdb_wait", because the poisoned connection refuses the poll that would collect its own panic. Revert.*
