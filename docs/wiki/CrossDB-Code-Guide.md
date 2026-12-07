# CrossDB Code Guide

_Last updated: 2026-12-07, after JAM-728 (DB 1)._

This page teaches the code in `crossdb/`, the Rust workspace of CrossDB, Crossdock's own database engine. It is written so you can read the code, change it by hand and explain it. It grows ticket by ticket: each DB ticket adds its chapter. For the design as built see [CrossDB Architecture](CrossDB-Architecture); to build and test, see [Setup and Run](Setup-and-Run#crossdb).

Paths are relative to `crossdb/` unless they start with `.github/` or `docs/`.

## Workspace overview

```
crossdb/
  Cargo.toml              workspace root (virtual manifest): members, [workspace.package]
  Cargo.lock              committed; only workspace crates
  rust-toolchain.toml     Rust 1.100.1 + clippy + rustfmt
  .cargo/config.toml      -D warnings for every build
  crates/crossdb-*        31 engine crates, empty shells, each with a layer
  testing/crossdb-*       5 test crates, empty shells
  tools/crossdb-policy    the std-only, layering and unsafe gates (built)
  tools/crossdb-testreport  test results and durations for the CI run summary (built)
  demos/crossdb-gates-demo  the DB 1 visual demo (built)
```

Engine crates are empty: each `src/lib.rs` is a doc comment and `#![forbid(unsafe_code)]`. The two interface binaries, `crossdb-server` and `crossdb-cli`, also have a `src/main.rs` with an empty `main`.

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
- **Why `forbid`:** the compiler then guarantees "no unsafe" for 38 of 39 crates; `forbid` cannot be lowered by a later `allow` ([lint levels](https://doc.rust-lang.org/rustc/lints/levels.html)).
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
4. Update `the_real_workspace_passes_every_gate` in `tools/crossdb-policy/tests/gates.rs` (it asserts 39 crates) and the tables on [CrossDB Architecture](CrossDB-Architecture).
- **Breaks if:** you forget the layer (`[layering] ... declares no layer`) or the forbid line (`[unsafe] ... must declare #![forbid(unsafe_code)]`).

#### B. Add a dependency between crates

Add `crossdb-prims = { path = "../crossdb-prims" }` under `[dependencies]` of the dependent crate. It passes if the target's layer is the same or lower. A version string (`= "1.0"`) fails the std-only gate.

#### C. Write the first `unsafe` (DB 2 will)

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
7. **Why is Miri nightly and not on every PR?** It needs a nightly toolchain and is far slower than native tests; the pinned date keeps it reproducible. Today no crate uses `unsafe`, so it has nothing to run.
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

1. **Run the gates.** From `crossdb/`: `cargo run -p crossdb-policy -- check`. *Answer:* `crossdb-policy: OK. 39 crates and 55 Rust source files pass ...`.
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
