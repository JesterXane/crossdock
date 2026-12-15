---
paths:
  - "crossdb/**"
  - "msg/**"
  - "arch/**"
  - "orm/**"
  - ".github/workflows/crossdb*.yml"
  - ".github/workflows/arch*.yml"
  - ".github/workflows/orm*.yml"
  - "docs/wiki/CrossDB-*.md"
  - "docs/wiki/*-Format.md"
  - "**/*.tla"
---

# CrossDB

CrossDB is Crossdock's own multi-model database engine, written in Rust with the standard library only (no external crates), in `crossdb/`. It runs embedded in the app or as its own server. Its allowed test-only tools are in the CrossDB section of `docs/allowed-dependencies.md` (rule 12).

## Layout

`crossdb/` is a Cargo workspace (`crossdb/Cargo.toml`) using the standard library only. `crossdb/rust-toolchain.toml` pins the Rust version, as `global.json` pins the SDK. The crates follow a layered design; crates whose features aren't built yet are placeholders.

- `crossdb/crates/crossdb-*`: engine crates. Each declares its layer in `[package.metadata.crossdb] layer` (platform < storage < transactions < catalog < query < autonomy < distribution < interfaces) and depends only on its own or lower layers.
- `crossdb/testing/`: test crates (simulation, fuzzing, Jepsen, certification, benchmarks). They may depend on any engine layer.
- `crossdb/tools/`: CI tools that never ship.
  - `crossdb-policy`: the std-only, crate-layering and `unsafe` gates, the counterpart of `arch-fitness`'s rule 1 check; and the format gate (`formats`, rule 14, DB 10).
  - `crossdb-testreport`: test results and durations for the run summary.
- `crossdb/demos/`: demo programs for visual demos, for example `crossdb-gates-demo`.
- CI:
  - `.github/workflows/crossdb.yml` runs on Linux (x86_64 and aarch64) and Windows. It is called from `ci.yml` on every push and PR, and "Build and test" needs it.
  - `.github/workflows/crossdb-nightly.yml` runs Miri.

## Commands

Run from `crossdb/`. Warnings are errors through `crossdb/.cargo/config.toml`. These are the checks CI runs (`crossdb.yml`). CI differs in three ways: it compiles `crossdb-policy` with `rustc` alone, so cargo can't download a crate first; it runs `crossdb-testreport` with summary and log options; and it also runs `crossdb-durability-demo`. When `crossdb/` changes, they must all pass locally before the PR (Definition of done).

```
cargo run -p crossdb-policy -- check
cargo run -p crossdb-policy -- formats --base origin/main
cargo build --workspace --all-targets --all-features --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy -p crossdb-prims -p crossdb-sys -p crossdb-io --lib --locked -- -D warnings   # without fault injection
cargo fmt --all --check
cargo run -p crossdb-testreport -- run -- cargo test --workspace --all-features --locked
```

On x86_64 Linux, CI also checks the static musl build (ARCH 59, JAM-727; add the target once with `rustup target add x86_64-unknown-linux-musl`):

```
cargo clippy -p crossdb-sys -p crossdb-server --all-targets --locked --target x86_64-unknown-linux-musl -- -D warnings
cargo test -p crossdb-sys --locked --target x86_64-unknown-linux-musl
cargo build -p crossdb-server --release --locked --target x86_64-unknown-linux-musl
```

For the demos, the benchmark gate and Miri, see the wiki Setup-and-Run page. Never run Miri locally (rule 21); it runs nightly on GitHub.

## arch/

`arch/` is the ARCH Cargo workspace, laid out like `crossdb/` (same pinned toolchain, warnings as errors, `crates/`, `testing/`, `tools/`, `demos/`). Its root `Cargo.toml` sets `crossdb-policy`'s per-workspace settings in `[workspace.metadata.policy]`: its own `layers` (contract < foundation < model < catalog < runtime < service < checks < node; each crate declares `[package.metadata.policy] layer`), `fuzz-targets`, and `path-workspaces = ["../crossdb", "../orm"]`, which allows path dependencies into `crossdb/` and `orm/` and runs the std-only gate over them too. `[workspace.metadata.arch] deployable-layers` lists the layers whose packages need a `service.cxd`; `arch/` lists `service` (ARCH 5), and `crossdb/` lists `interfaces` (JAM-727), so `crossdb-server`, `-wire`, `-ffi` and `-cli` have descriptors and `arch-fitness` checks them.

- `crates/decl-lex` (foundation): the shared lexer of the declaration formats.
- `crates/arch-catalog-model` (model): the `ServiceDescriptor` model (named `arch-chassis` until ARCH 4).
- `crates/arch-json` (foundation): JSON (RFC 8259): a strict parser with depth and size limits, and a canonical writer.
- `crates/arch-http` (foundation): our own HTTP/1.1 and HTTP/2 (with HPACK) server on crossdb-rt, one port for both, streamed bodies, response trailers (ARCH 7), a minimal HTTP/1.1 client for tests and demos, and an HTTP/2 client (ARCH 7).
- `crates/arch-wire` (foundation): the message layer of the internal RPC protocol (ARCH 7, JAM-674; format `rpc/1`, wiki ARCH-RPC-Format): the cxw codec values for every IDL type and their JSON mapping, gRPC's framing, status codes and `grpc-timeout`, the metadata fields, the call context with deadline and cancellation, the `Channel`, `Call` and `Service` traits and an in-memory channel. Golden files in `golden/rpc/v1/`.
- `crates/arch-rpc` (runtime): the RPC transport on `arch-http`'s HTTP/2 (ARCH 7): `RpcServer` (binary and JSON debug modes, deadlines, cancellation on reset), which the chassis mounts with `Setup::rpc`, and the client `RpcChannel`.
- `crates/arch-rpc-ffi` (runtime): the RPC channel C ABI (ARCH 8, JAM-675; format `rpc-ffi/1`, wiki ARCH-RPC-FFI-Format), generic over `arch_wire::Service`: the host, call handles, the completion queue and the `export!` macro a service's cdylib calls. Declared in `abi/archrpc.abi`; `crossdb-abigen` (profile `archrpc`) writes `archrpc.h`, its Rust `abi.rs` and `src/Crossdock.Rpc.Native/ArchRpcNative.g.cs`.
- `crates/arch-policy` (catalog): the resilience policy catalog (`contracts/policies.cxr`, format `resilience-policy/1`, wiki ARCH-Resilience-Policy-Format; ARCH 13, JAM-680): parser, checks and the Rust and C# generators, with golden files.
- `tools/arch-policygen` (checks): `generate --root ..` writes `src/Crossdock.Resilience/Policies.g.cs`, `crates/arch-resilience/src/policies.rs` and `tests/Crossdock.Resilience.Tests/VectorPolicies.g.cs` from the catalogs; `check` fails when they are stale.
- `crates/arch-resilience` (runtime): the resilience pipeline (ARCH 13): the sans-IO `Pipeline` (deadline, bulkhead, breaker, retries under a retry budget, attempt timeout), `ResilientChannel` around any `arch_wire::Channel`, the tagged counters, and the shared vectors (`resilience-vectors/1`) in `golden/resilience-vectors/v1/`, which the C# twin `src/Crossdock.Resilience` replays too.
- `demos/arch-resilience-demo` (demo): ARCH 13's visual demo (`--scene 1-5|all`); scene 5 needs `dotnet`. CI runs it on Linux.
- `crates/arch-chassis` (runtime): the service chassis (ARCH 4, JAM-671): the `ServiceModule` trait, routes, problem details, `/health/live`, `/health/ready`, `/service/descriptor`, the clock, the telemetry registration point, the startup descriptor check and graceful shutdown. Format `chassis-http/1` (wiki ARCH-Chassis-HTTP-Format), with golden files.
- `crates/arch-descriptor` (catalog): the `service.cxd` parser (formats 1 and 3, wiki ARCH-Service-Descriptor-Format), with golden files.
- `crates/arch-artifact` (catalog): the signed artifact format (wiki ARCH-Artifact-Format), the content-addressed store, and the `arch-artifact` binary (`keygen`, `build`, `show`, `verify`).
- `crates/arch-msbuild` (catalog): reads `.csproj` project references through an XML subset reader that fails closed.
- `tools/arch-run` (node): the process runner (ARCH 59) and its local API (format 1, wiki ARCH-Run-API-Format), with golden files. Node infrastructure started by systemd, so it has no `service.cxd`.
- `crates/arch-topology` (catalog): the topology manifest (`topology/*.cxt`, format `topology/1`, wiki ARCH-Topology-Format; ARCH 9, JAM-676): reader, manifest checks, descriptor checks and the `plan/1` text a host starts from, with golden files (`ARCH_GOLDEN_WRITE=1 cargo test -p arch-topology` writes missing expected files for review).
- `crates/arch-topology-ffi` (runtime): `topology-ffi/1` (wiki ARCH-Topology-FFI-Format), the C ABI through which the C# hosts read their plan; declared in `abi/archtopo.abi`, from which `crossdb-abigen` (profile `archtopo`) writes `archtopo.h`, its `abi.rs` and `src/Crossdock.Topology/ArchTopoNative.g.cs`.
- `tools/arch-topology` (checks, package `arch-topology-cli`): `arch-topology check <manifest>`, `plan <manifest> --unit <u>` and `up <manifest> [--configuration] [--timeout] [-- <command>]`, which starts every unit's host and arch-router on localhost and stops them on Ctrl+C or when the command exits.
- `tools/arch-router` (node): the front router (ARCH 9): HTTP/1.1 and h2c in, longest-prefix routes from the manifest, h2c to each unit, `Forwarded` (RFC 7239), 404 and 502 problem details. Node infrastructure like arch-run, so it has no `service.cxd`.
- `demos/arch-topology-demo` (demo): ARCH 9's visual demo (`--scene 1-4|all`); needs the hosts built (`dotnet build`). CI runs it on Linux.
- `tools/arch-chatty` (checks): the Rust chatty-interface check (ARCH 8): calls to a generated client method that is not `@batch`, awaited or collected inside a loop or iterator closure, in crates that depend on a wire crate. `// arch-chatty: allow <reason>` allows one.
- `tools/arch-fitness` (checks): the fitness functions (rule 1, the catalog checks, since ARCH 5 the problem catalog checks, and since ARCH 9 the checks of every `topology/*.cxt`; a path dependency on `arch/contracts/<pkg>` counts as the contract package `<pkg>-contracts`) and the generated Context Map, Services and Problem Types pages.
- `crates/arch-problems` (catalog): the problem catalog format (`problems.cxp`, `problem-catalog/1`, wiki ARCH-Problem-Catalog-Format; ARCH 5, JAM-672): parser, checks and the Rust generator, with golden files. A service's `build.rs` calls `arch_problems::build()`, which writes `OUT_DIR/problems.rs`.
- `tools/arch-scaffold` (checks): the golden-path service template (ARCH 5). `arch-scaffold new <name> [--context] [--owner] [--tier] [--port] --root ..` writes `arch/services/<name>` and `contracts/<name>.cxi`, generates the contract package, joins the workspace and `Crossdock.slnx`, writes the snapshots and regenerates the wiki pages; a failed run rolls back. `arch-scaffold drift <name> --root ..` diffs a service against the current template (exit 1 on drift). The template is in `template/service/`; its rendered snapshot for `foo` is in `snapshots/` (`ARCH_SNAPSHOT_WRITE=1 cargo test -p arch-scaffold` rewrites it).
- `testing/arch-rulekit` (test): the rule test kit every scaffolded service runs from `tests/rules.rs`: rule 5 (normalization), rule 6 (no database code) and query plans through `orm-compile`, `orm-query` and `orm-plan-paths`, and rule 1 (boundaries) through `arch-fitness`.
- `services/*` (service): the Rust services made by `arch-scaffold`. Each has a `service.cxd`, a `problems.cxp`, one `<store>.cxs` per relational store and its rule and contract tests. None is committed yet; CI scaffolds `foo` on a worktree and runs every gate on it.
- `testing/arch-fuzz` (test): fuzz targets, driven by `cargo test` and nightly by `.github/workflows/arch-nightly.yml`.
- `crates/arch-idl` (catalog): the contract IDL (`.cxi`, formats 1, 2 (streams, ARCH 7) and 3 (`@batch`, ARCH 8), wiki ARCH-Contract-IDL-Format): parser, checks, the snapshot printer and the version-bump grader (`api`), with golden files.
- `tools/arch-idlgen` (checks): generates each `contracts/<package>.cxi` into its C# project and Rust crate; `snapshot` writes `contracts/<package>.api`; `check` fails on stale generated files, a missing snapshot, a wrong version bump or a Kernel version without a `kernel.changes` block.
- `contracts/*` (contract and foundation): the Rust crates generated from `../contracts/*.cxi`: the contract crates (`contract-kernel`, `contract-pim`) and, since ARCH 7, their wire crates (`kernel-wire`, `pim-wire`, crate names `contract-<package>-wire`) with the codecs, clients and dispatch. `arch-idlgen` also writes the C# wire projects `src/Crossdock.<Ctx>.Contracts.Wire` and `src/Crossdock.Kernel.Wire` (descriptor kinds `wire` and `kernel-wire`). Never edit them by hand.
- `testing/arch-idl-compile`, `arch-idl-compile-base`, `arch-idl-compile-kernel` (test): compile the golden generated Rust.
- `testing/arch-wire-compile`, `arch-wire-compile-sample`, `arch-wire-compile-kernel`, `arch-wire-compile-kernel-wire` (test): compile the wire code generated from the `rpc/v1` golden `sample.cxi` and `kernel.cxi` (from the snapshots in `tools/arch-idlgen/snapshots/wire/`) and run every `rpc/v1` golden file through it. `arch-wire-compile-sample-next` and `arch-wire-compile-next` do the same for `sample-next.cxi` (sample 1.1.0), the newer side of `arch-rpc-demo`'s v1 and v2 scene.
- `testing/arch-wire-ref` (test): the model-driven reference codec that checks the `rpc/v1` golden files and reads and prints their value notation.
- `testing/arch-bench` (test): benchmarks, run on GitHub only.
- `demos/arch-fitness-demo`, `arch-idlgen-demo`, `arch-contracts-demo`, `arch-run-demo`, `arch-chassis-demo`, `arch-scaffold-demo`, `arch-rpc-demo` (demo): the visual demos of ARCH 1, ARCH 7a, ARCH 2, ARCH 59 (its .NET artifact is the PIM host since ARCH 9), ARCH 4, ARCH 5 and ARCH 7. `arch-rpc-demo` also has `serve` and `call` modes; its scene 6 needs the C# demo `demos/Crossdock.Rpc.Demo` built. `arch-rpc-demo-native` and `arch-rpc-demo-sample-native` (demo) are the `rpc-ffi/1` libraries of PIM's demo `ItemCatalog` and the golden sample, which ARCH 8's C# tests and `location` demo load.

Run from `arch/`. These are the checks `.github/workflows/arch.yml` runs (CI compiles `crossdb-policy` with `rustc` alone; on x86_64 Linux it also runs scenes 1 to 4 of `arch-contracts-demo`, with .NET; on Linux it builds `demos/Crossdock.Rpc.Demo`, runs `arch-rpc-demo --scene all`, ARCH 8's `location --scene all` and the C# tests marked `Toolchain=Rust`; builds the module hosts and runs `arch-topology-demo --scene all` (ARCH 9); runs `arch-resilience-demo --scene all` (ARCH 13); and scaffolds `foo` on a clean worktree and runs these checks and `arch-scaffold drift foo` there):

```
cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- check --root ../arch
cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- formats --root ../arch
cargo build --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
cargo test --workspace --locked
cargo run -p arch-fitness -- check --root ..
cargo run -p arch-fitness -- pages --root .. --check    # without --check, rewrites the two wiki pages
cargo run -p arch-idlgen -- check --root ..             # `generate` and `snapshot` write the packages and snapshots
cargo run -p arch-chatty -- check --root ..             # CI adds --github
cargo run -p arch-policygen -- check --root ..          # `generate` rewrites the generated policies
```

## orm/

`orm/` is the ORM Cargo workspace (ORM 1, JAM-958; epic JAM-956), laid out like `arch/`: same pinned toolchain, warnings as errors, `path-workspaces = ["../crossdb"]`. Its `layers` list started empty (only the built-in `test`, `tool` and `demo` layers); each ORM ticket adds the layer of the crate it creates. Layers so far, lowest first: `runtime` (ORM 5), `syntax` (ORM 2), `compile` (ORM 3), `query` (ORM 4), `codegen` (ORM 5) and `cli` (ORM 6). Workspace members include `tools/*`. Its format registry, `orm/formats.txt`, holds `orm-schema/1` (ORM 2), `orm-compile/1` (ORM 3) and `orm-query/1` (ORM 4).

- `testing/orm-gates` (test): proves the gates on `orm/`. The real workspace passes; throwaway workspaces on `orm/`'s own root `Cargo.toml` with a crates.io dependency (rule 12) or an `unsafe` block without `// SAFETY:` (rule 15) are refused.
- `demos/orm-gates-demo` (demo): ORM 1's visual demo of the same steps, built on `orm-gates`' library.
- `crates/orm-schema` (syntax): the schema language's lexer, parser, checks and canonical printer (format 1, wiki ORM-Schema-Format), with golden files. `ORM_GOLDEN_WRITE=1 cargo test -p orm-schema` writes missing expected files for review.
- `demos/orm-schema-demo` (demo): ORM 2's visual demo (parse, located errors, round trip) and `check <file.cxs>`.
- `crates/orm-compile` (compile): the schema compiler: rule 5 and rule 6 checks, the intermediate model and the CrossQL DDL (wiki ORM-Schema-Format, "Compilation"), with golden files. `ORM_GOLDEN_WRITE=1 cargo test -p orm-compile` writes missing expected files for review.
- `demos/orm-compile-demo` (demo): ORM 3's visual demo (the modules compiled, one refusal per check, the DDL) and `check <file.cxs> [--ddl]`.
- `crates/orm-query` (query): the declared-query checker (ORM 4, JAM-961): every CHECK, declared query and policy text bound with CrossDB's parser, binder and planner (`SCAN POLICY FORBID`), typed signatures (format `orm-query/1`, wiki ORM-Schema-Format, "Query checking") and the dynamic builder, with golden files. It runs on a thread with at least 4 MiB of stack (CrossDB's parser needs it). `ORM_GOLDEN_WRITE=1 cargo test -p orm-query` writes missing expected files for review.
- `demos/orm-query-demo` (demo): ORM 4's visual demo (signatures, located errors, restricted policy languages, the module files, the dynamic builder) and `check <file.cxs>`.
- `crates/orm-runtime` (runtime): what generated Rust uses (ORM 5, JAM-962; wiki ORM-Rust-Output): `BatchRef` over DB 41's batch layout and its `check`, the dirty bits and exact equality, the typed handles, the `Execute` trait, and an in-memory executor (`mem`) for tests and demos.
- `crates/orm-codegen` (codegen): generates Rust from a checked schema file, in rustfmt's layout; `build(schema)` is what a crate's `build.rs` calls. Since ORM 6 (JAM-963) it also generates C# (`csharp.rs`, wiki ORM-CSharp-Output; `generate_csharp_file`), with `.cs` snapshots beside the `.rs` ones and the `csharp-name` refusals in `tests/csharp_refusals.rs`. Its snapshots are in `snapshots/` (not `golden/`: generated code is not a registered format). `ORM_SNAPSHOT_WRITE=1 cargo test -p orm-codegen` rewrites them for review; the snapshot test also runs `rustfmt --check` on each.
- `testing/orm-codegen-compile` (test): generates the six snapshot schemas in `build.rs` and includes them, so clippy covers generated code; its tests run the generated code on the in-memory executor and drive the dynamic builder with generated handles.
- `demos/orm-codegen-demo` (demo): ORM 5's visual demo (generated code, dirty bits, views, query functions, the module files) and `generate <file.cxs>`; its `scenes` test runs every scene.
- `tools/orm-codegen-cli` (cli): `csharp <schema.cxs> --out <dir> --namespace <ns>`, which the MSBuild target in the root `Directory.Build.targets` runs through `cargo run --release` for every `OrmSchema` item (ORM 6). Exit codes: 0 written, 1 refused (canonical MSBuild errors on stderr), 2 usage or I/O.
- `testing/orm-plan-paths` (test): DB 46's (JAM-773) query-path test. It compiles `messaging.cxs`, binds its DDL into a CrossDB catalog and plans each declared path's lookup under `SCAN POLICY FORBID`: every one is an index access, and removing a path's index makes its lookup a refused full scan (`CQ-PLAN-0001`).

Run from `orm/`. These are the checks `.github/workflows/orm.yml` runs on x86_64 Linux, aarch64 Linux and Windows (it then also runs `dotnet test` on `tests/Crossdock.Orm.Generated.Tests` and `tests/Crossdock.Orm.Demo.Tests`, the .NET tests that need Rust):

```
cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- check --root ../orm
cargo run --manifest-path ../crossdb/Cargo.toml -p crossdb-policy -- formats --root ../orm
cargo build --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
cargo test --workspace --locked
```

On Linux, CI also lints the workspace for the static musl target: `cargo clippy --workspace --all-targets --locked --target x86_64-unknown-linux-musl -- -D warnings`.

## Rules

Rules 13 to 16 apply to all Rust code: CrossDB (`crossdb/`), the MSG broker (`msg/`), the ARCH services (`arch/`) and the ORM's core (`orm/`, since JAM-958) (JAM-940, 2026-12-08). Where they say "CrossDB", read the Rust component the change touches.

13. **CrossDB correctness gates.** [process] No CrossDB feature that stores, replicates or recovers data ships unless it passes:
    - deterministic simulation within the seed budget;
    - the crash harness;
    - fuzzing of every new format.

    A change to a durability or consensus protocol updates its TLA+ spec in the same PR.

    For CrossDB MVP tickets (CLAUDE.md rule 22): MVP PRs merge with their unit tests and demo. The user decided on 2026-12-10 that these gates, and the machinery that runs them (DB 5–8, DB 12), are deferred until after the MVP ships. Until then they block nothing.
14. **Formats are forever.** [CI: `crossdb-policy formats`, `crossdb-golden`; process] Every CrossDB on-disk and wire format:
    - is specified on the wiki (a `<Name>-Format` page, or its section of CrossDB-Storage-Format) before it is written;
    - is registered in `crossdb/formats.txt` and follows the format policy on the wiki page CrossDB-Storage-Format;
    - is versioned;
    - is covered by golden files that every later version must read.
15. **`unsafe` is justified.** [CI: `crossdb-policy`] Every Rust `unsafe` block has a `SAFETY:` comment and is covered by tests, and by Miri where possible.
16. **Self-tuning is logged and reversible.** [process] Every automatic physical change CrossDB makes is recorded in its decision log and can be undone. Every logical change (schema, or indexes in the EF model) is a proposal a human approves, as in rule 3.

CLAUDE.md rules 20, 21 and 22 (2026-12-09) also apply to all Rust code here. Rule 22 (MVP first; MVP and machinery are separate) is in full in CLAUDE.md.

20. **Optimize at the end of the project.** [process] Optimization for performance, speed and bottlenecks in CrossDB, MSG and ARCH is done at the end of the Crossdock project, not while functionality is built. Where rule 17 or the `design-round` skill would have a ticket do optimization work, defer it. As each piece of functionality is created, create a Linear ticket that plans its optimization for that final phase.
21. **Miri runs nightly on GitHub only.** [process] Skip Miri during development. It runs only in `.github/workflows/crossdb-nightly.yml`, never locally, so it does not slow development. Rule 15's Miri coverage is checked there.

## Rule 7 on CrossDB

On CrossDB the engine writes the change log natively, in the same transaction, from the session's actor and correlation ID. It must produce the same rows as the EF Core interceptor; a parity test proves it.
