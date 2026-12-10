# ORM Code Guide

Crossdock's own object-relational mapper (epic JAM-956) replaces EF Core. It has a Rust core in the `orm/` Cargo workspace and a planned C# wrapper, `src/Crossdock.Orm` (ORM 9). This guide teaches its code, one chapter per ORM ticket. Planned parts are marked planned; see [Architecture](Architecture#languages) and [Tech Stack Review](Tech-Stack-Review#the-orm-epic).

## ORM 1: the workspace, its CI job and its gates (JAM-958)

ORM 1 builds no ORM code yet. It builds the place the ORM's Rust code lives, and proves the rules on that place hold before any real crate arrives.

### Code map and flow

| File | What it is |
| -- | -- |
| `orm/Cargo.toml` | The workspace root: members `testing/*` and `demos/*`, the shared package settings, and `[workspace.metadata.policy]` with `layers = []` and `path-workspaces = ["../crossdb"]`. |
| `orm/rust-toolchain.toml` | Pins Rust 1.100.1, the same toolchain as `crossdb/` and `arch/`. |
| `orm/formats.txt` | The rule 14 format registry, empty until ORM 2 registers the schema language. |
| `orm/testing/orm-gates/src/lib.rs` | `orm_root` (line 13), the probe sources (lines 18–28) and `orm_with_probe` (line 33), which builds a throwaway workspace from `orm/`'s own root `Cargo.toml`. |
| `orm/testing/orm-gates/tests/gates.rs` | Five tests: the real workspace passes (line 19); the clean copy passes (line 26); a crates.io dependency is refused (line 33); an unjustified `unsafe` block is refused (line 46); the justified block passes (line 58). |
| `orm/demos/orm-gates-demo/src/main.rs` | The visual demo: `step` (line 39) runs one of `green`, `registry`, `unsafe`, `justified` and says whether the gates did what it expects. |
| `.github/workflows/orm.yml` | The CI job: on `ubuntu-latest`, `ubuntu-24.04-arm` and `windows-latest`, it installs the pinned toolchain with a checksum-verified `rustup-init`, builds `crossdb-policy` with `rustc`, and runs the policy and format gates, build, clippy, fmt and tests. |
| `.github/workflows/ci.yml` | Calls `orm.yml` as the job `orm` (line 34); **Build and test** needs it (line 44). |
| `crossdb/tools/crossdb-policy/src/workspace.rs` | Since ORM 1 an empty `layers` list is accepted (line 244): only the built-in `test`, `tool` and `demo` layers then exist. Test: `an_empty_layer_list_allows_only_the_built_in_layers` (`crossdb/tools/crossdb-policy/tests/policy_settings.rs:279`). |

**Where to start reading:** `orm/testing/orm-gates/tests/gates.rs`, then `orm_with_probe` in the library.

**The flow of one gate test.** `a_crates_io_dependency_is_refused` calls `orm_with_probe` with a manifest line `serde = "1.0"`. That writes, in a new temp folder: `orm/Cargo.toml` (the real root with its `members` line replaced by `["probe"]`), a lock file, a `probe` crate in layer `test`, and an empty `crossdb/` workspace, because the real root names `../crossdb` in `path-workspaces`. The test then calls `crossdb_policy::check` on the copy and asserts a `Rule::StdOnly` finding names `probe/Cargo.toml`, `serde` and "Rule 12". The `Scratch` value deletes the folder when it is dropped. Because the copy reuses `orm/`'s real root, a change there that weakened the gates would make the test fail.

### Designs and why

- **A gate-proof test crate as the first member** (decision 2). A workspace with no members would pass every gate trivially, so the proof would prove nothing. The probe crates are written outside the repository, so the repository never holds a crate that breaks a rule.
- **Copying the real root, not a hand-written one.** The breaches are tested against `orm/`'s actual policy settings. A hand-written root could drift from the real one.
- **`layers = []`** (decisions 3 and 7). `crossdb-policy` used to refuse an empty list. ORM 1 changed it to mean "only the built-in layers", so `orm/` declares no layer until a ticket creates a crate that needs one.
- **The demo shares the tests' builder** (decision 9), so the recording shows exactly what the tests check.
- **Rejected:** checking the gates only by hand in the proof (nothing would stop a later regression); a probe crate committed under `orm/` and excluded from the gates (it would weaken the gate it is meant to prove).

### Stack concepts

- **Cargo workspaces** share one lock file and one output directory across crates; `[workspace.package]` lets members inherit fields such as `edition` ([The Cargo Book: Workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html)). `[workspace.metadata]` is ignored by Cargo and free for tools, which is where `crossdb-policy` reads its settings ([The Cargo Book: the metadata table](https://doc.rust-lang.org/cargo/reference/workspaces.html#the-metadata-table)).
- **`rust-toolchain.toml`** makes `rustup` use the named toolchain in that directory ([rustup book: Overrides](https://rust-lang.github.io/rustup/overrides.html#the-toolchain-file)).
- **`#![forbid(unsafe_code)]`** makes any `unsafe` in the crate a compile error that inner attributes cannot relax ([rustc book: Lint levels](https://doc.rust-lang.org/rustc/lints/levels.html#forbid)). `crossdb-policy` requires it in every crate with no `unsafe`.
- **Reusable workflows** (`workflow_call`) let `ci.yml` call `orm.yml` as one job ([GitHub Docs: Reusing workflows](https://docs.github.com/en/actions/using-workflows/reusing-workflows)).

### Change it yourself

- **Add the first real crate (ORM 2 on).** Add its layer to `layers` in `orm/Cargo.toml`, create the crate under `crates/` with `[package.metadata.policy] layer = "<layer>"` and `#![forbid(unsafe_code)]`, add `"crates/*"` to `members`, and run the commands on [Setup and Run](Setup-and-Run#orm). If you forget the layer, `crossdb-policy check` fails with a layering finding.
- **Prove a new gate.** Add a probe source to `orm-gates/src/lib.rs`, a test in `tests/gates.rs` and, if it belongs in the recording, a step in the demo.

### Explain it

**2 minutes.** Crossdock is replacing EF Core with its own ORM. Before writing any ORM code, I set up its Rust workspace with the same rules as the database: the standard library only, and a written reason for every `unsafe` block. CI enforces those rules on three platforms. To prove CI really enforces them, a test crate builds throwaway copies of the workspace with one breach each and checks that the gate refuses it.

**10 minutes.** Add: why the copies reuse the real root `Cargo.toml`; why the policy tool had to learn that an empty layer list is valid; how the CI job pins the toolchain and verifies `rustup-init` by checksum; and how CLAUDE.md's rules 5 to 7 now describe checks on the ORM schema, which ORM 11 and 12 bring the code to.

### Q&A drill

- **Why test the gate at all?** A gate that silently stops matching would let a crate dependency in unnoticed. The tests fail if the gate stops refusing either breach.
- **Why not commit a broken crate and expect CI to fail?** Then `main` would always fail. Throwaway copies keep the repository clean.
- **What does `path-workspaces = ["../crossdb"]` allow?** Path dependencies into `crossdb/` crates, which the std-only gate then checks too.

### Glossary

- **Gate:** a check that fails CI when a rule is broken.
- **Layer:** the rank `crossdb-policy` gives a crate; a crate may depend only on its own or lower layers.
- **Probe crate:** the one-crate member written into a throwaway workspace by `orm_with_probe`.
- **Format registry:** `formats.txt`, the list of format versions the rule 14 gate checks.

### Exercises

1. Run `cargo run -q -p orm-gates-demo -- unsafe` from `orm/`. **Answer:** one `FAIL [unsafe] probe/src/lib.rs:4` line and "refused, as expected".
2. In `JUSTIFIED_LIB`, delete the `// SAFETY:` line and run `cargo test -p orm-gates`. **Answer:** `the_same_block_with_its_safety_comment_passes` fails.
3. Change `layers = []` to `layers = ["core"]` in `orm/Cargo.toml` and run the policy check. **Answer:** it still passes (no crate uses `core`); a crate declaring an undeclared layer would fail.
