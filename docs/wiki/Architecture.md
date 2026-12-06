# Architecture

_Last updated: 2026-12-05, after JAM-156 (MSG 1)._

## Shape: a modular monolith

Crossdock is one deployable app made of separate modules. Each business area is its own class library. The modules are combined in one ASP.NET Core host.

```
Crossdock.App  (ASP.NET Core host)
 ├── Crossdock.Orders      ─┐
 ├── Crossdock.Warehouse    │
 ├── Crossdock.Billing      ├──► Crossdock.Contracts
 ├── Crossdock.Partners     │
 ├── Crossdock.Simulation   ├──► Crossdock.Infrastructure
 ├── Crossdock.Pim          │
 └── Crossdock.Messaging   ─┘
```

| Project | Path | Role |
| -- | -- | -- |
| `Crossdock.App` | `src/Crossdock.App` | Host. Wires the modules together, turns every error into Problem Details and serves the OpenAPI document. |
| `Crossdock.Contracts` | `src/Crossdock.Contracts` | Shared commands, events, DTOs and the `Result<T, TError>` type |
| `Crossdock.Infrastructure` | `src/Crossdock.Infrastructure` | Cross-cutting technical code: change log, UUIDv7 keys, normalization annotations. No business logic. |
| `Crossdock.Pim` | `src/Modules/Crossdock.Pim` | Product information management: items, units of measure, pack levels, GTINs, conversions |
| `Crossdock.Messaging` | `src/Modules/Crossdock.Messaging` | Message broker. So far: the segmented log storage engine for one partition (files on disk) and the topic metadata tables. See [Messaging Storage Format](Messaging-Storage-Format). |
| `Crossdock.Orders` | `src/Modules/Crossdock.Orders` | Orders module (empty) |
| `Crossdock.Warehouse` | `src/Modules/Crossdock.Warehouse` | Warehouse module (empty) |
| `Crossdock.Billing` | `src/Modules/Crossdock.Billing` | Billing module (empty) |
| `Crossdock.Partners` | `src/Modules/Crossdock.Partners` | Trading partners module (empty) |
| `Crossdock.Simulation` | `src/Modules/Crossdock.Simulation` | Simulation module (empty) |
| `Crossdock.Tests` | `tests/Crossdock.Tests` | Tests for the app and the global rules (module boundaries, normalization, query paths, no database code, change log) |
| `Crossdock.Pim.Tests` | `tests/Crossdock.Pim.Tests` | PIM unit and integration tests, including the API query-plan test |
| `Crossdock.Messaging.Tests` | `tests/Crossdock.Messaging.Tests` | Storage engine tests (CRC32C vectors, batch format, append and read, index use, recovery, the 1,000,000-record kill test, retention, compaction, including multi-pass compaction with a bounded key map) and the topic metadata tests |
| `Crossdock.Pim.Benchmarks` | `benchmarks/Crossdock.Pim.Benchmarks` | BenchmarkDotNet: the PIM queries against 1,000,000 items. Run by hand, not in CI. |
| `Crossdock.Messaging.Benchmarks` | `benchmarks/Crossdock.Messaging.Benchmarks` | BenchmarkDotNet: append and read throughput, plus an append latency harness. Run by hand, not in CI. |
| `Crossdock.PostMerge` | `tools/Crossdock.PostMerge` | Delivery tooling, not part of the app. See below. |
| `Crossdock.PostMerge.Tests` | `tests/Crossdock.PostMerge.Tests` | xUnit tests for the tooling |
| `Crossdock.TermRecord` | `tools/Crossdock.TermRecord` | Terminal recorder for visual demos: runs commands in a pseudo-terminal (ConPTY on Windows, a pty on Linux, pipes elsewhere) and writes an animated SVG and a last-frame PNG (drawn with an embedded public-domain bitmap font); also draws benchmark reports. Not part of the app. |
| `Crossdock.TermRecord.Tests` | `tests/Crossdock.TermRecord.Tests` | Escape-sequence parsing, the screen model, timing, SVG and PNG output, the BDF font reader, pseudo-terminal capture (on the OS the tests run on) and benchmark report rendering |
| `Crossdock.Messaging.Demo` | `demos/Crossdock.Messaging.Demo` | Narrated demo of the storage engine: crash recovery and compaction. Not part of the app. |
| `Crossdock.Messaging.Demo.Tests` | `tests/Crossdock.Messaging.Demo.Tests` | Runs both demo scenarios and checks what they show |

## How a module plugs in

A module exposes two extension methods and nothing else. For PIM, `Program.cs` calls:

- `builder.Services.AddPimModule(builder.Configuration)`: registers the PIM `DbContext`, the change-log interceptor, `IItemCatalog` and a hosted service that applies the migrations at startup.
- `app.MapPimEndpoints()`: maps the HTTP API under `/api/pim/v1`.

The Messaging module has one entry point, `builder.Services.AddMessagingModule(builder.Configuration)`. It registers the messaging `DbContext`, the internal topic registry, the log data directory (`Messaging:DataDirectory`, default `data/messaging` under the content root), the compaction memory budget (`Messaging:Cleaner:OffsetMapBytes`, default 128 MiB; the cleaner itself is not started yet because no logs are opened) and a hosted service that applies its migrations and creates the data directory at startup. It has no HTTP endpoints yet and nothing in `Crossdock.Contracts`.

Other modules use PIM through `IItemCatalog` in `Crossdock.Contracts`, never through its database. Expected failures come back as `Result<T, TError>` with a typed error, not as exceptions.

## Data

Each module owns its own SQLite tables, prefixed with its name (`pim_`, `messaging_`), its own `DbContext` and its own migrations history table (`pim___EFMigrationsHistory`, `messaging___EFMigrationsHistory`). The connection string is `ConnectionStrings:Crossdock`; a relative file path is resolved against the app's content root. On startup a hosted service applies pending migrations before the server accepts requests.

Every table is described, with its keys and functional dependencies, on the [Data Model](Data-Model) page.

### Change tracking

`ChangeLogInterceptor` (an EF Core `SaveChanges` interceptor in `Crossdock.Infrastructure`) turns every insert, update and delete into rows in the module's change-log tables. It adds them to the same `SaveChanges`, so they commit or roll back with the data. Each change set records the actor and a correlation ID from the scoped `IActorContext`. Saving without an actor is a programming error and throws. Every module `DbContext` derives from `ChangeLoggedDbContext`, which maps the change-log tables and refuses to save if the interceptor is missing.

Seed data inserted by a migration is not in the change log: the committed migration is its record. Change tracking covers every change the running app makes, from startup on.

### Messaging storage engine

The broker's messages are not in SQLite. Each partition is a log of segment files on disk (`PartitionLog`, internal to `Crossdock.Messaging`):

- **Segments.** Record batches in Kafka's RecordBatch v2 format, each with a CRC32C. The last segment is active and receives appends; the others are closed and read-only. Each segment has a sparse offset index and a time index.
- **Memory-mapped I/O.** A new segment is preallocated at `segment.bytes` and mapped once. The single writer encodes each batch straight into the map, then publishes the new log end with a volatile write. Readers never read past it, so they need no lock. A roll flushes, unmaps, truncates the file to its data and maps it again read-only.
- **Recovery.** A clean close leaves a marker. Without it, the active segment is validated batch by batch from the start; the first bad or all-zero batch ends the log, and the rest is zeroed. Damaged or missing index files are rebuilt.
- **Cleanup.** Retention deletes whole closed segments by age or total size. Compaction (a background cleaner) rewrites closed segments to keep the latest record per key, keeps tombstones for `delete.retention.ms`, and swaps the new segments in atomically. Offsets never change. Its memory is bounded: one fixed-size key map per broker (SHA-256 key hashes and offsets, `Messaging:Cleaner:OffsetMapBytes`, default 128 MiB), and a log with more keys than fit is compacted in several passes.

The topic metadata lives in the `messaging_` tables (see [Data Model](Data-Model)). The byte layouts, recovery steps and policies are on the [Messaging Storage Format](Messaging-Storage-Format) page.

### Error responses

Every error the app returns, from any module, is RFC 9457 Problem Details with a `code` extension and a `traceId`. Modules set their own codes (for example `ItemNotFound`). The host (`ErrorResponses` in `Crossdock.App`) adds a code to anything else: `RouteNotFound` for an unmatched route (404), `InternalError` for an unhandled exception (500), and `BadRequest`, `MethodNotAllowed` and similar for other statuses. A 500 never carries the exception message or a stack trace.

## Delivery workflow

Every change reaches `main` through a pull request that the owner merges. `main` is protected, admins included, and merges are squash only. Linear ticket status follows the PR:

```
branch created ─► In Progress       (set by the agent; Linear has no push trigger)
every push    ──► CI: Build and test (required on main; branch must be up to date)
PR opened     ──► In Review          (Linear GitHub automation)
PR merged     ──► post-merge.yml ──► publish wiki ──► finalize Linear proof doc
                                 ──► re-upload proof file ──► comment ──► Done
```

Tickets that change nothing in the repo, such as LinkedIn work, skip the branch and the PR. Their proof of done lives in Linear only, the owner moves them to Done, and they don't appear in the Progress Log.

`tools/Crossdock.PostMerge` does the wrap-up. Its parts:

- **TicketKey:** reads the ticket key from the branch name or the PR title.
- **ProofDocument:** parses the front matter of the proof docs.
- **ProgressLog:** generates the Progress Log from the proof docs and the squash commits on `main`.
- **WikiPublisher:** copies `docs/wiki/` into the wiki repo, adding and updating pages but never deleting them.
- **WrapUp:** runs the Linear steps over `ILinearApi`.

Each step is idempotent, and Done is always last. If any step fails, the ticket stays in In Review.

Each ticket's proof of done also carries a visual demo where one can be made. Terminal demos are recorded with `tools/Crossdock.TermRecord`, which runs the commands and writes an animated SVG and a last-frame PNG; ticket demos that need code of their own live in `demos/` and reach module internals the way tests do (`InternalsVisibleTo`). The media go in `docs/proof/media/JAM-N/`, stored in Git LFS. Every proof also has a "How to read the proof" section, a guide to each attachment and where its key moment is. It also has a "LinkedIn demo" section with a hook, the key result, the media to post and a draft post.

## Rules

1. **Modules reference `Contracts` and `Infrastructure` only.** A module never references another module. `ModuleBoundaryTests` reads every module's `.csproj` and fails on any other `ProjectReference`. It also checks that `Crossdock.Infrastructure` references no project.
2. **Every feature ships with a test.**
3. **Model calls live in one module.** The model never changes data directly. It creates a proposal. The proposal goes through the same validation as a human command, and a human approves it. That module is named when the agent work starts; until then, no code calls a model.
4. **Event handlers are idempotent.**
5. **Every relational table is normalized** (BCNF at least; optional facts in subtype tables; every foreign key, business key and query path indexed). Checked by `NormalizationTests` and `DeclaredQueryPathPlanTests` for every module's `DbContext`, by each module's API query-plan test, and documented on the [Data Model](Data-Model) page. The broker's file-based segment logs are not relational tables, so these rules don't apply to them; the broker's metadata tables follow them.
6. **No database code**: no stored procedures, triggers, views or user-defined functions. `NoDatabaseCodeTests` scans every module's migration and create scripts, its EF model and the source code.
7. **Change tracking is always on**, through the EF Core interceptor described above, from startup on; migration seed data is recorded by the committed migration itself. `ChangeLogRuleTests` checks that every module `DbContext` maps the change log. The broker's file-based logs are immutable records of their own history and are not change-logged; its metadata tables are.

## Built so far

- Solution layout and module boundaries (JAM-6)
- PR gate on `main` (JAM-45)
- Post-merge automation and Linear status flow (JAM-46)
- CI on every push and PR, required on `main`; warnings are errors (JAM-7)
- Rules file for coding agents (`CLAUDE.md`), tested on a fresh agent (JAM-8)
- User secrets for the Claude API key and a CI secret scan (JAM-10)
- PIM foundation: EF Core on SQLite, 20 seeded items with units of measure, pack levels and GTINs, unit conversion, the `/api/pim/v1` API, the change log and the normalization, query-plan and no-database-code checks (JAM-11)
- Messaging MSG 1: the segmented log storage engine for one partition (memory-mapped segments, Kafka v2 record batches with CRC32C, sparse offset and time indexes, crash recovery, retention, compaction with a bounded key map and a background cleaner, fsync policies OS, ACK and PERIODIC) and the topic metadata tables (JAM-156)

## Planned (not built yet)

- Messaging: topics and partitions on top of the storage engine (MSG 2), consumer groups and the offsets topic (MSG 4, MSG 16), replication (MSG 12), a Kafka-protocol endpoint (MSG 19)
- Outbox event bus connecting the modules (JAM-20)
- MCP server exposing read tools and proposal-creating action tools (milestone 2)
- Agent loop, exception desk and scorecard (milestone 3)
- TypeScript canvas front end for the live warehouse view (JAM-21)
- Hosting on Azure Container Apps (JAM-40)
