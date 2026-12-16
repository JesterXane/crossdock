# CLAUDE.md

Guidance for coding agents working in this repo. Procedures, and rules for one part of the repo, live where they load only when needed:

| File | Loads | Holds |
| -- | -- | -- |
| `.claude/skills/design-round/SKILL.md` | At every design round | Rule 17's steps and rule 18's spike procedure |
| `.claude/skills/ticket-wrap-up/SKILL.md` | At the end of every ticket | Proof of done, wiki, end-of-ticket order, post-merge automation |
| `.claude/rules/crossdb.md` | When you touch CrossDB files | CrossDB layout, cargo commands, rules 13–16 in full |
| `.claude/rules/wiki.md` | When you touch `docs/wiki/` files | The wiki's rules and page list |
| `.claude/rules/dependencies.md` | When you touch project, Cargo, workflow or tool files | Read `docs/allowed-dependencies.md` (rule 12) |

## Project

Crossdock is a simulated distributor that runs order to cash. Orders come in from trading partners, the warehouse picks and ships them, invoices go out and payments come back. AI agents investigate exceptions and propose fixes. A human approves each fix. A scorecard shows how often the agent is right.

It is a public portfolio project. Use no client code, data or names.

## Commands

```
dotnet build                                                   # warnings are errors (Directory.Build.props)
dotnet test
dotnet test --filter "FullyQualifiedName~NormalizationTests"   # one test class or method
cd arch && cargo build -p arch-topology-cli -p arch-router && target/debug/arch-topology up ../topology/full-split.cxt --root ..   # every module host and arch-router (after dotnet build)
dotnet tool restore                                            # ReportGenerator and dotnet-ef
dotnet test -c Release --collect "XPlat Code Coverage" --results-directory TestResults
dotnet reportgenerator -reports:"TestResults/**/coverage.cobertura.xml" -targetdir:CoverageReport -reporttypes:"MarkdownSummaryGithub;Cobertura"
dotnet run -c Release --project benchmarks/Crossdock.Pim.Benchmarks -- --filter "*"
dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- --filter "*"
dotnet run --project tools/Crossdock.TermRecord -- record --out <path> --title "<title>" --command "<command line>"
git lfs install                                                # once per machine, to fetch docs/proof/media/
```

The CrossDB, ARCH and ORM cargo commands, including `arch-fitness` (rule 1), are in `.claude/rules/crossdb.md`. The wiki Setup-and-Run page has the rest: benchmark subcommands, demos, migrations and TermRecord's `render`.

## Stack

- C# and .NET 10: one ASP.NET Core executable per module (`src/Hosts`), each its own process behind `arch-router`, placed by the topology manifest (rule 9, ARCH 9).
- Data access: our own ORM (epic JAM-956), with a Rust core in `orm/` and a C# wrapper, on CrossDB only. It replaces EF Core on SQLite, which runs the app until ORM 12 (JAM-969) ports PIM and Messaging; SQLite then stays only as a test-only oracle.
- Hosting: provider-neutral Linux machines, rented or owned, with no cloud provider's services. Planned: JAM-40 deploys with a minimal deployer of our own (SSH, a systemd service and our own reverse proxy with TLS); JAM-726 and JAM-727 replace it with our own orchestrator and process runner.
- CrossDB (in progress): Crossdock's own multi-model database engine, in Rust with the standard library only, in `crossdb/`. It runs embedded in the app or as its own server. Planned: it replaces SQLite and the storage engines of Messaging, OBS and PLN.
- Planned: a TypeScript canvas front end. Its toolchain is chosen, and added to rule 12, when it is built.
- Planned (the agent module, rule 3): MCP and the Claude API. Whether to use the official MCP C# SDK or our own implementation is decided in that ticket, under rule 12.

## Layout

Solution: `Crossdock.slnx`. SDK pinned in `global.json`.

- `src/Hosts/Crossdock.{Pim,Messaging,Orders,Warehouse,Billing,Partners,Simulation}.Host`: one executable per module (ARCH 9, JAM-676), `kind: host` with one service. Each reads its unit's plan from the topology manifest and listens with HTTP/2 prior knowledge only on its address; the shared startup is `Crossdock.Infrastructure`'s `Hosting/ModuleHost.cs`.
- `topology/`: the topology manifests (`*.cxt`, wiki ARCH-Topology-Format; ARCH 9): `full-split.cxt`, every module in its own process on localhost, and `invalid/`, the demo's refused manifests. `arch-topology up` writes `topology/data/` and `topology/logs/` (git-ignored).
- `src/Crossdock.Topology`: a host's plan from the manifest, read through the Rust library `arch-topology-ffi` (`topology-ffi/1`, wiki ARCH-Topology-FFI-Format), which its build makes with cargo and copies next to every project that references it. Tests: `tests/Crossdock.Topology.Tests` (trait `Topology=full-split`: the cross-process call, run under `arch-topology up`).
- `src/Modules/Crossdock.{Orders,Warehouse,Billing,Partners,Simulation,Pim,Messaging}`: one class library per module. `Crossdock.Pim` is the product information management module. `Crossdock.Messaging` is the message broker: its segmented log storage engine (files on disk) and its topic metadata tables.
- `src/Crossdock.Kernel`: the Kernel, the few types every context shares: `Result<T, TError>` and the contract attributes (hand-written), plus `Error<C>`, `Page<T>`, `Money`, `Quantity` and `IdempotencyKey`, generated from `contracts/kernel.cxi`.
- `src/Crossdock.{Context}.Contracts`: one contract package per context, generated from `contracts/<context>.cxi` by `arch-idlgen`, for example `src/Crossdock.Pim.Contracts` (`IItemCatalog` and its records). A context gets its package with its first published type.
- `src/Crossdock.{Context}.Contracts.Wire` and `src/Crossdock.Kernel.Wire`: each contract package's wire package, generated with it by `arch-idlgen` (ARCH 7): its cxw and JSON codecs, a client and a dispatch per service, on `Crossdock.Rpc`.
- `src/Crossdock.Rpc`: the internal RPC protocol in C# (ARCH 7, wiki ARCH-RPC-Format): the cxw codec, the JSON debug mode, the client channel and the ASP.NET Core endpoints; since ARCH 8, the binding table `RpcBindings`, the in-process adapter's runtime, the minimum budget and the actor link `IRpcActorLink`. Its Rust twin is `arch/crates/arch-wire` and `arch/crates/arch-rpc`.
- `src/Crossdock.Resilience`: the resilience pipeline in C# (ARCH 13, wiki ARCH-Resilience-Policy-Format), the twin of `arch/crates/arch-resilience`: the policies generated from `contracts/policies.cxr` (`Policies.g.cs`), the sans-IO `ResiliencePipeline`, Xoshiro256** and the shared backoff and jitter, and `ResilienceDependency`, which runs it on real time with the meter `Crossdock.Resilience`. Transport-neutral; `Crossdock.Rpc` (`ResilientRpcChannel`), `Crossdock.Eventing` (the outbox publish) and `Crossdock.Messaging` (MSG 5's backoff) use it. Tests: `tests/Crossdock.Resilience.Tests` (the shared vectors).
- `src/Crossdock.Rpc.Native`: the native-library binding (ARCH 8, wiki ARCH-RPC-FFI-Format): `NativeRpcChannel`, an `IRpcChannel` over a Rust service library's `rpc-ffi/1` exports. Tests: `tests/Crossdock.Rpc.Native.Tests` (`Toolchain=Rust`).
- `src/Crossdock.Rpc.Analyzers`: the chatty-interface Roslyn analyzer (ARCH 8): CXRPC001, a generated contract call inside a loop, and CXRPC002, a suppression without a reason. The root `Directory.Build.props` adds it to every C# project except itself and its tests (`tests/Crossdock.Rpc.Analyzers.Tests`).
- `src/Crossdock.Wire`: the bus contracts, hand-written: `IWireMessage` and `[WireField]`, the event contracts (`Crossdock.Wire.Events`) and the request/reply contracts (`Crossdock.Wire.Requests`).
- `contracts/`: the contract IDL sources (`*.cxi`, wiki ARCH-Contract-IDL-Format), their snapshots (`*.api`, and the C# surfaces `*.cs.api`) and `kernel.changes`; and the resilience policy catalog `policies.cxr` (ARCH 13, wiki ARCH-Resilience-Policy-Format). The generated Rust crates go in `arch/contracts/`.
- `src/Crossdock.Infrastructure`: cross-cutting technical code shared by modules.
- `src/Crossdock.Orm`: the ORM's C# side. Since ORM 6 (JAM-963), the runtime generated C# uses: views over DB 27's batches, entities with dirty bits, typed handles, the executor interface and an in-memory executor. The executor on CrossDB is planned (ORM 9). Tests: `tests/Crossdock.Orm.Tests`, and `tests/Crossdock.Orm.Generated.Tests` (code generated through the MSBuild target; needs Rust). Demo: `demos/Crossdock.Orm.Demo`.
- `src/Crossdock.Eventing`: the transactional outbox and inbox that carry events between modules, and the wire codec's attribute reader (`WireMessages`).
- `tests/Crossdock.Tests`: xUnit tests for the app and the global rules. The normalization, query-plan, no-database-code and change-log tests scan every module's DbContext.
- `tests/Crossdock.ContractIdl.Tests`: the contract packages' .NET tests: the golden generated C# compiles, the C# surface snapshots (`CROSSDOCK_SNAPSHOT_WRITE=1` rewrites them) and the Kernel's allowed type list.
- `tests/Crossdock.Rpc.Tests`: `Crossdock.Rpc`'s tests: the `rpc/v1` golden files, the transport over Kestrel, and the cross-language tests against the Rust demo (`[Trait("Toolchain", "Rust")]`, which the .NET CI job leaves out and the ARCH job runs).
- `tests/Crossdock.{Module}.Tests`: one test project per module, for example `tests/Crossdock.Pim.Tests` and `tests/Crossdock.Messaging.Tests`.
- `benchmarks/`: BenchmarkDotNet projects (`Crossdock.Pim.Benchmarks`, `Crossdock.Messaging.Benchmarks`), run by hand, not in CI.
- `tools/Crossdock.PostMerge`: post-merge automation (not part of the app). Tests: `tests/Crossdock.PostMerge.Tests`.
- `tools/Crossdock.TermRecord`: terminal recorder for visual demos (not part of the app). It runs commands and writes an animated SVG and a PNG of the last frame. Tests: `tests/Crossdock.TermRecord.Tests`.
- `demos/`: console apps that demonstrate a ticket's work, step by step, for its visual demo (not part of the app), for example `demos/Crossdock.Messaging.Demo` (tests: `tests/Crossdock.Messaging.Demo.Tests`) and `demos/Crossdock.Rpc.Demo`, the C# side of ARCH 7's demo and ARCH 8's `location` demo (tests: `tests/Crossdock.Rpc.Demo.Tests`).
- `docs/proof/`: one proof-of-done document per ticket. A ticket's visual demo files go in `docs/proof/media/JAM-N/`, stored in Git LFS (`.gitattributes`).
- `docs/wiki/`: source of the GitHub wiki pages.
- `docs/allowed-dependencies.md`: rule 12's allowlist. `docs/spikes/`: rule 18's spike list (`README.md`) and spike reports.
- `.github/workflows/`: GitHub Actions workflows, pinned to commit SHAs with the version in a comment. `ci.yml` runs on every PR and every push to `main`: its .NET job scans the full history for secrets (Gitleaks), then builds and tests; it calls `crossdb.yml` and `arch.yml` in parallel; **Build and test** needs all three. It runs no benchmark; those run in the nightly workflows. `post-merge.yml` does the wrap-up.
- `Directory.Build.props`: repo-wide build settings (warnings as errors), and the CXRPC001 analyzer reference (ARCH 8).
- `Directory.Build.targets`: the ORM's MSBuild target (ORM 6). A project that lists `OrmSchema` items (`Crossdock.Pim`, `Crossdock.Messaging`) gets their C# generated before compile, so building it needs Rust (wiki Setup-and-Run). Written inline: `arch-fitness` refuses `Import` and CDATA.
- `.config/dotnet-tools.json`: local .NET tools (ReportGenerator for coverage, `dotnet-ef` for migrations).
- `crossdb/`: the CrossDB engine, a Cargo workspace. Its layout is in `.claude/rules/crossdb.md`.
- `arch/`: the ARCH Cargo workspace (Rust, standard library only, the same pinned toolchain as `crossdb/`). Its layout and commands are in `.claude/rules/crossdb.md`. `arch/tools/arch-fitness` checks rule 1 and the service catalog, and generates the wiki Context Map, Services and Problem Types pages. `arch/crates/arch-wire` and `arch/crates/arch-rpc` are the internal RPC protocol (ARCH 7, wiki ARCH-RPC-Format): the cxw codec and call model, and the gRPC-style HTTP/2 transport. `arch/crates/arch-rpc-ffi` is its C ABI for loading a Rust service into another process (ARCH 8, `rpc-ffi/1`), and `arch/tools/arch-chatty` fails CI on a loop over a generated client method (ARCH 8). `arch/crates/arch-chassis` is the service chassis for Rust services (ARCH 4): HTTP/1.1 and HTTP/2 on one port (`arch-http`), JSON (`arch-json`), routing, problem details, health, the clock and the startup descriptor check. `arch/tools/arch-scaffold` creates a new Rust service on the golden path in `arch/services/<name>` (`arch-scaffold new <name>`) and reports how an existing one has drifted from the template (`arch-scaffold drift <name>`); each service runs the rule test kit `arch/testing/arch-rulekit` (rules 1, 5 and 6 and query plans) and declares its problem types in `problems.cxp` (`arch/crates/arch-problems`, wiki ARCH-Problem-Catalog-Format) (ARCH 5). CI: `arch.yml` (x86_64 and aarch64 Linux, Windows), which **Build and test** needs, and `arch-nightly.yml` (long fuzz runs).
- `service.cxd` files: every project under `src/` has a service descriptor next to it (wiki ARCH-Service-Descriptor-Format): its name, kind, owner and the libraries it uses; a service also declares its context, tier, stores, the contracts it publishes and consumes, and SLOs. `arch-fitness` checks them against the project files.
- `orm/`: the ORM Cargo workspace (Rust, standard library only, the same pinned toolchain as `crossdb/`), since ORM 1 (JAM-958). It depends on CrossDB crates by path. `orm/testing/orm-gates` proves its gates refuse a crate dependency and an unjustified `unsafe` block. `orm/crates/orm-schema` reads and prints the schema language (`.cxs` files, wiki ORM-Schema-Format). `orm/crates/orm-compile` checks schema files against rules 5 and 6 and emits their CrossQL DDL; `orm/crates/orm-query` checks their CHECK, query and policy texts with CrossDB's binder and planner and gives each declared query a typed signature; `orm/crates/orm-codegen` generates Rust from them (wiki ORM-Rust-Output) against `orm/crates/orm-runtime`, and C# (wiki ORM-CSharp-Output) against `src/Crossdock.Orm`; `orm/tools/orm-codegen-cli` runs the C# generator for the MSBuild target; the modules' schema files are `src/Modules/Crossdock.{Pim,Messaging}/*.cxs`. CI: `orm.yml` (x86_64 and aarch64 Linux, Windows), which **Build and test** needs.
- `msg/` (planned): the Rust MSG broker, its own Cargo workspace on the same pinned toolchain, with its own CI job reusing `crossdb-policy`'s gates. MSG depends on CrossDB crates by path. Until the rewrite (JAM-910) lands, the C# broker stays in `src/Modules/Crossdock.Messaging`.
- `.claude/`: the skills and path-scoped rules in the table at the top.

## Rules

Tags: **[CI]** a test or CI gate fails when the rule is broken. **[process]** the agent and the user check it. **[goal]** an aim that is measured and reported.

1. **Services own their boundaries.** [CI: `arch-fitness`] A service references only the Kernel, the Chassis, its own contracts and other contexts' contract packages, never another context's implementation, database or internals. Every dependency is declared in its descriptor, and the build fails on any undeclared or cyclic dependency.
   - Until ARCH 4 folds them into the Chassis, `Crossdock.Infrastructure`, `Crossdock.Eventing` and `Crossdock.Wire` count as Chassis libraries. They hold no business logic.
   - Chassis libraries may also use the service registry's contract and wire packages (`registry-contracts`, `registry-wire`), and no other context's: discovery is part of the platform. (Approved 2026-12-16 in ARCH 11, JAM-678 decision 49.)
   - The Kernel (`Crossdock.Kernel`) holds only the few types every context shares, and may not grow business types (a test). A Kernel change needs a reason in `contracts/kernel.changes`.
   - Each context's contract package (`Crossdock.<Context>.Contracts`) is generated from `contracts/<context>.cxi` and versioned; a change without the right version bump fails `arch-idlgen check`.
   - By descriptor kind: a `service` uses the Kernel, libraries, contract packages and their wire packages; a `contracts` package uses the Kernel and other contract packages; a `library` uses the Kernel and other libraries; a `wire` package (ARCH 7) uses the Kernel, libraries, contract packages and other wire packages; the Kernel's wire package (`kernel-wire`) uses the Kernel and libraries; the Kernel uses nothing.
   - MSG and ARCH are Rust, outside the C# module graph; C# modules reach them only through their client in Wire and Eventing.
   - Each project declares the projects it uses in its `service.cxd`; `arch-fitness` fails if the declaration and the project file differ, or if either breaks this rule.

   1a. **The Kernel stays tiny and has no business logic.** [process] The Chassis holds technical code only. Shared business logic is not allowed; duplication across contexts is allowed only where the models differ. (Approved 2026-12-07; added in ARCH 4, JAM-671.) The Rust service chassis is `arch/crates/arch-chassis`.
2. **Every feature ships with a test.** [process]
3. **Model calls live in one module.** [process] The model never changes data directly. It creates a proposal. The proposal goes through the same validation as a human command, and a human approves it. That module does not exist yet; it is named when the agent work starts. Until then, add no model calls anywhere.
4. **Every handler of an event, command or RPC write is idempotent by key, and the key propagates.** [process] Handling the same event, command or write twice has no extra effect. A command's key is the Kernel's `IdempotencyKey` (IDL `@command`). ARCH 17 builds the cross-hop machinery.
5. **Every relational table is normalized.** [CI: `NormalizationTests`, `DeclaredQueryPathPlanTests`] This applies to every module and to event payloads (no serialized blobs, no JSON columns).
   - Every table is in **BCNF** at least: every determinant is a candidate key. That covers 1NF, 2NF and 3NF.
   - A table with multi-valued or join dependencies is also in **4NF and 5NF**.
   - Optional facts go in their own subtype tables, not nullable columns. A nullable column needs a written reason.
   - Every foreign key, business key and declared query path has an index, and no API query does a full table scan.
   - The broker's file-based segment logs (Crossdock.Messaging) are not relational tables, so the table rules don't apply to them. Broker metadata tables still follow rule 5.
   - On CrossDB:
     - the declarations (functional dependencies, business keys, query paths, nullable and atomic reasons) are also stored in the engine catalog and checked at DDL time; a migration that breaks BCNF fails;
     - API queries run with full scans forbidden; a full scan is an error, not just a test failure;
     - documents are served through duality views over normalized tables. A raw document column is allowed only for a payload kept verbatim as received (for example an inbound EDI file), with a written reason, like a nullable column;
     - columnar, time-series, log-structured and file-based storage are physical layouts of normalized tables, not exemptions. Only CrossDB FS files and external tables follow the broker-log exemption;
     - engine-maintained hierarchy paths are indexes, not stored facts.
   - How it's checked: an automated model test on the ORM schema (keys, 1NF structure, declared functional dependencies, nullables, indexes); a query-plan test; functional-dependency notes in the ticket's proof; the wiki Data-Model page.
6. **No database code, under any circumstances.** [CI: `NoDatabaseCodeTests`] That means no stored procedures, triggers, views, user-defined functions or any other user code stored in or executed by the database. The database holds tables, keys, constraints, indexes and **declarative engine policies** only. Business logic lives in C#. CrossDB's own engine code (in `crossdb/`) is not database code.
   - Declarative engine policies are a closed list, each generated from the ORM schema and reviewed in migrations: partitioning; retention and downsampling; row-level security predicates in the restricted predicate language; masking; duality mappings; property-graph mappings; incremental projections in restricted declarative CrossQL; change-data-capture publications.
7. **Change tracking is always on.** [CI: `ChangeLogRuleTests`] Every insert, update and delete in every module is written to normalized change-log tables. Each entry records the table, the row key, the column, the old and new values, who made the change, when, and a correlation ID.
   - CrossDB's engine writes them natively when the ORM commits a unit of work (`.claude/rules/crossdb.md`); triggers stay banned (rule 6). A parity test proves the rows match those the application-level change log wrote before the ORM.
   - Branch writes are change-logged per branch, and personal-data columns as ciphertext under crypto-shredding. Seed data inserted by a migration is recorded by the committed migration itself; change tracking covers every change from startup on.
   - The broker's file-based logs, including internal topics such as consumer offsets, are immutable records of their own history and are not change-logged; broker metadata tables are.
   - Row changes to a CrossDB temporary table (`CREATE TEMPORARY TABLE`, CrossQL 1) are session scratch data that never become shared state, and are not change-logged; creating and dropping the table are.
8. Reserved: rule 8 (every module is observable) is approved and added by JAM-583 (OBS 3), which builds it.
9. **Every service runs as its own process.** [process until ARCH 10] There is no monolith mode. Each module and each Rust service is its own executable and process, placed by the topology manifest (`topology/*.cxt`, ARCH 9). Cross-context calls use generated clients only, over rpc/1 between processes; the in-process adapters (ARCH 8) are for tests only. Public HTTP traffic enters through arch-router. (Approved 2026-12-07; changed 2026-12-14 in ARCH 9, JAM-676: monolith mode dropped.) The wiki page Deployment-Modes describes the topology.
10. **Every remote call has a deadline, a resilience policy and a declared fallback, or a written reason for none.** [CI: `arch-fitness`, for declared calls; runtime: ARCH 13 and ARCH 15] Commands prefer async messages; synchronous calls need a reason in the descriptor. A `sync` consume in a `service.cxd` must give its `reason`, `deadline`, `policy` and `fallback` or `no-fallback`, or the descriptor does not parse.
11. **Contracts are tested from the consumer side.** [process until ARCH 35] Every consumer has contract tests, providers verify them in CI, and a release that fails can-i-deploy is blocked. (Approved 2026-12-07; added in ARCH 5, JAM-672.) The scaffolder's sample consumer contract test (ARCH 5) is the first; ARCH 35 builds the contract broker and the can-i-deploy gate.
12. **Build from scratch.** [process; CI for CrossDB: `crossdb-policy`] Everything that ships (the app, its modules, demos and the CrossDB engine) uses no third-party open-source library or tool. YARP, gRPC libraries and Polly are not allowed; we build their equivalents. The allowed platform, build/test/CI tools and data are listed in `docs/allowed-dependencies.md`; read it before proposing or adding any dependency. Adding anything to it needs the user's approval.
13. to 16. **Rust rules (CrossDB, MSG and ARCH)**, in full in `.claude/rules/crossdb.md`: 13 correctness gates (deterministic simulation, crash harness, fuzzing) before anything that stores, replicates or recovers data ships; 14 formats are forever (specified on the wiki first, versioned, golden files); 15 every `unsafe` block is justified [CI: `crossdb-policy`]; 16 self-tuning is logged and reversible, and logical changes are proposals a human approves.
17. **Performance is a feature.** [goal] For what each ticket builds, Crossdock aims to be measurably faster than the fastest product on the market, and as close as possible to the hardware's limit. Every hot path gets a benchmark against its measured hardware limit. Every design round runs the `design-round` skill: Design, Measure, Limit, Report, Tech debt, Invent, Stack check and Epic stack prediction. Every claim follows the Accuracy rule.
18. **Novel-solution spikes.** [process] Under rule 12 nothing that ships uses a third-party library, so the choice for a component is never "library or custom". It is a choice between our own from-scratch implementation of the best proven design (the **proven design**) and a new design of our own. Where rule 12's allowed platform already provides the component (the .NET shared framework, EF Core), that is a third option, measured as a baseline like the proven design. For components on the spike list (`docs/spikes/README.md`; the user approves every addition), no design is adopted until a spike has run. A spike is how rule 17's Invent and Measure steps are done for these components; its procedure is in the `design-round` skill.
    - **Decision rule.** A new design is recommended only if, with all correctness tests passing, it beats the proven design by at least 10% on the component's primary metric (named in the spike ticket and approved by the user) **and** the 99% confidence intervals across repeated runs don't overlap. Otherwise the recommendation is the proven design, and the report is kept. The user decides either way, and the decision is recorded in the proof's Decisions section. Speedups are measured, never estimated.
19. **Higher bar for security- and correctness-critical code.** [process] This covers cryptography, authentication, TLS, parsers for untrusted input (for example inbound EDI files, the HTTP side of our reverse proxy, the wire codec, CrossDB's wire protocol and CrossQL), all code that handles dates, times, clocks or durations, and Unicode. Because rule 12 makes custom code the default, this bar applies to all code in these areas, not only to spikes. Benchmarks and differential tests are not enough. Such code ships only if:
    - it implements a proven design or published standard. We never invent cryptographic primitives or protocols. A spike may change how a standard is implemented, never what it accepts or produces;
    - it passes the standard's official conformance or test-vector suites (for example the NIST and Wycheproof vectors on rule 12's list). Where no official suite exists, the report says so and the user decides;
    - it is fuzzed continuously, in a nightly workflow: against a reference implementation on rule 12's test-only list where one exists; for our own formats and code with no reference, for robustness (no crash or hang, bounded memory, every input rejected or round-tripped), plus rule 14's golden files;
    - security-sensitive code is constant-time where required, and is reviewed before shipping. The review is by an independent agent (a fresh context, given the code and not our conclusions), recorded in the proof, then approved by the user at merge. The proof states that this is not a professional security audit.

    The spike report or the proof states which conditions are met. If any is unmet:
    - in the app, use what the .NET shared framework provides (for example `System.Security.Cryptography`, `SslStream`, `TimeZoneInfo`, `string.Normalize`), which rule 12 allows;
    - in Rust code, the Rust standard library provides none of these, so the feature does not ship until every condition is met. There is no rule 12 exception.

    Code shipped before this rule is brought up to it by tech-debt tickets: the wire codec, the broker clock, TTL and scheduling, the segment-log readers, and JAM-164's code (the rule arrives in JAM-164's own PR). All code from the next ticket on meets it in full.
20. **Optimize at the end of the project.** [process] (2026-12-09) Optimization for performance, speed and bottlenecks is done at the end of the Crossdock project, not while functionality is built. Where rule 17 or the `design-round` skill would have a ticket do optimization work, defer it. As each piece of functionality is created, create a Linear ticket that plans its optimization for that final phase.
21. **Miri runs nightly on GitHub only.** [process] (2026-12-09) Skip Miri during development. It runs only in the nightly GitHub workflow (`crossdb-nightly.yml`), never locally, so it does not slow development.
22. **CrossDB MVP first; MVP and machinery are separate.** [process] (2026-12-09, approved by the user)
    - **The MVP:** CrossDB embedded in the app with one writer at a time and readers alongside it, plus server mode. The app reaches it through our own ORM (ORM 1–12). It is done when PIM and Messaging run on it, packaged (DB 60) and cut over (DB 163–165), with SQLite retired. Linear label **MVP** marks its tickets; the list is in the Linear document "CrossDB MVP (2026-12-09)".
    - **Machinery** (Linear label **Machinery**) is everything else a lane does: simulation, fuzzing, TLA+, Jepsen-style and certification work (DB 5–8, DB 12), the crash harness, benchmarks, rule 18 spikes, Miri, performance tickets and polish.
    - **Everything that isn't MVP waits until the MVP ships** (2026-12-10). That covers machinery and every other non-MVP ticket. Such tickets stay in Backlog with a "deferred until the MVP ships" note; work already started on one stops, and its branch and PR are kept unmerged. The rule 13 and rule 19 gates (simulation, crash harness, fuzzing, certification) run after the MVP ships, not before.
    - **Four lanes** (2026-12-10). Lane A (`crossdb-dc`): storage and transactions (DB 13–18, DB 28a, DB 25, DB 26). Lane B (`crossdb-query`): query and types (DB 35, 36, 37, 41, 42, 46, 167a, DB 24). Lane C (`crossdock-arch`): the ORM (ORM 3–12, Platform 5). Lane D (`crossdb-providers`): server, providers and cutover (DB 27, 54, 56–60, 51, 52, 118, 120, 163–165, and ARCH 2–59, including the `arch/` workspace). Each lane works its MVP tickets in its own session and raises design questions to the user under the Design decisions section.
    - **No general-purpose, fork or background subagents in any lane.** A lane may use the read-only Explore agent for searches.
    - **Spikes:** an MVP ticket builds rule 18's proven design. Any spike waits until after the MVP ships; if it wins under rule 18's decision rule, switching is a ticket the user approves.
    - **MVP PRs** hold only the MVP code, the build, its tests, its demo and a short proof. No benchmarks, fuzz targets, Miri, simulation, spikes, performance work or long proof sections.
    - **An MVP ticket's Done when** always ends with: the ticket's scope works and a demo proves it. Where the scope has interactive parts, the demo includes them, and the proof documents how to test them interactively. Bugs are kept to a minimum: the ticket's tests cover its scope.

## Design decisions

- **Never make a design choice alone.** Ask follow-up questions before every design decision. Make no assumptions and do not guess in any area: naming, layout, libraries, patterns, data model, formats, wording or process. If something is unclear, ask. Facts you can check in the repo or the docs are checked, not asked.
- **Ignore effort when designing.** Choose for performance, quality, scalability and modularity, however complex the solution is. Never pick an option because it is less work.
- Record each decision, and who approved it, in the ticket's proof-of-done document.

## Accuracy

Everything written for a ticket is accurate by the standards of the IT field, with no assumptions or guesses. That covers the Learn sections, the whole proof (including its Technical learning and the LinkedIn draft post), the wiki, and every rule 17 claim.

- Every factual claim about a tool, standard, protocol or library cites an official source: its documentation, specification or paper.
- Every comparison ("faster than", "better than", "unlike Kafka") is quantified. It is backed by a measurement in this repo (a benchmark or test, with its numbers and how it was run) or by a cited published figure. A comparison that can't be backed is not made.
- Every claim about this repo's code points to the code (`file:line`) or to the test that proves it.
- Anything that can't be verified is left out, or clearly marked as not verified.

## Definition of done

- `dotnet build` passes with no warnings, and `dotnet test` passes.
- When `crossdb/`, `arch/` or `orm/` changes, the cargo commands in `.claude/rules/crossdb.md` pass. CI runs them on every push anyway.
- When a project under `src/` is added or its references change, its `service.cxd` is updated, `arch-fitness check` passes, and the regenerated Context Map and Services pages are committed (`arch-fitness pages`).
- The required CI check **Build and test** is green on the PR. CI runs on Linux, so code and tests must work there and not only on Windows.
- The acceptance suite is green on the topology; for tier-1 services, a chaos experiment passes and the readiness scorecard is green. These checks arrive in ARCH 10, ARCH 45 and ARCH 49; until then this item does not apply. (Approved 2026-12-07; added in ARCH 5, JAM-672.)
- The Linear issue's "Done when" is met.
- The `ticket-wrap-up` skill has run. Its proof of done is complete: documented proof always, plus a visual demo where applicable.

## Work tracking

Work is tracked in Linear, in the Crossdock project (team key `JAM`). Issue titles start with a step number. Work them in order.

Since 2026-12-08 the order is MSG 9, the stack review, the CrossDB-first set, "MSG on CrossDB" (JAM-910), then MSG 10, so Messaging is built and benchmarked on CrossDB, not SQLite (Linear document "CrossDB-first work order (2026-12-08)"; Linear's "Blocked by" relations enforce it).

- Work that isn't covered by a ticket gets a Linear ticket first.
- **Every changeset gets its own branch for its ticket, created from the latest `main`:** run `git fetch origin`, then `git checkout -b <issue git branch name> origin/main`. Never start from a stale local `main` or from another ticket's branch.
- Branch names use the issue's git branch name, for example `jamesgodowns21/jam-6-...`. The ticket key in the branch name is how automation finds the ticket. Commit messages start with the issue key.
- A follow-up fix to a ticket that is already merged but not yet Done gets a new branch containing the same key, for example `jamesgodowns21/jam-46-fix-...`. Its merge re-runs that ticket's wrap-up.
- Tick each step in the issue description as it is done.
- **Tickets with no repo changes** (for example the LinkedIn ticket JAM-9) take a Linear-only path: no branch, no PR, no commit, and the proof goes in Linear only (see the `ticket-wrap-up` skill). If one turns out to need any repo change, it takes the normal path instead.

### Status flow

| Event | Status | Moved by |
| -- | -- | -- |
| Ticket branch created from `origin/main` (or, with no repo changes, work starts) | In Progress | The agent, through Linear |
| PR opened / review requested | In Review | Linear GitHub automation (Team settings > Issues > Rules > Pull request and commit automations) |
| PR merged by the user | Wrap-up runs, then **Done** | `.github/workflows/post-merge.yml` |
| Ticket with no repo changes finished | **Done** | The user. Never the agent. |

The agent sets only In Progress by hand, never In Review or Done. Linear has no "branch pushed" trigger, so the agent sets it at branch creation. Linear's own "on merge" automation is set to **No action**, so a ticket never reaches Done before its wrap-up has finished. If the workflow fails, the ticket stays in In Review. Fix the cause and re-run the workflow; every step is safe to repeat.

### Pull requests (required for every merge to `main`)

- Never commit or push to `main` directly. Branch protection rejects it, admins included.
- Every ticket reaches `main` through a pull request. Its title starts with `JAM-N:`, and its body links the Linear issue and the proof-of-done document. The squash commit takes the PR title, and the Progress Log finds each ticket's commit by that prefix.
- A PR can merge only when the required check **Build and test** (`.github/workflows/ci.yml`) is green **and** the branch is up to date with `main`. If `main` moves while a PR is open, GitHub blocks the merge until the branch is updated; ask the user how to update it.
- **The agent never merges a PR.** The user reviews it and merges it on GitHub. That merge is the approval. GitHub does not let you approve your own PR, so required approvals are 0.
- Merge method: **squash merge only**.
- The end-of-ticket order (proof, wiki, PR, Linear proof document, then the user's merge) is in the `ticket-wrap-up` skill.
