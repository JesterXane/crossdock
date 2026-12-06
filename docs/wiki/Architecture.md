# Architecture

_Last updated: 2026-12-05, after JAM-11._

## Shape: a modular monolith

Crossdock is one deployable app made of separate modules. Each business area is its own class library. The modules are combined in one ASP.NET Core host.

```
Crossdock.App  (ASP.NET Core host)
 ├── Crossdock.Orders      ─┐
 ├── Crossdock.Warehouse    │
 ├── Crossdock.Billing      ├──► Crossdock.Contracts
 ├── Crossdock.Partners     │
 ├── Crossdock.Simulation   ├──► Crossdock.Infrastructure
 └── Crossdock.Pim         ─┘
```

| Project | Path | Role |
| -- | -- | -- |
| `Crossdock.App` | `src/Crossdock.App` | Host. Wires the modules together, turns every error into Problem Details and serves the OpenAPI document. |
| `Crossdock.Contracts` | `src/Crossdock.Contracts` | Shared commands, events, DTOs and the `Result<T, TError>` type |
| `Crossdock.Infrastructure` | `src/Crossdock.Infrastructure` | Cross-cutting technical code: change log, UUIDv7 keys, normalization annotations. No business logic. |
| `Crossdock.Pim` | `src/Modules/Crossdock.Pim` | Product information management: items, units of measure, pack levels, GTINs, conversions |
| `Crossdock.Orders` | `src/Modules/Crossdock.Orders` | Orders module (empty) |
| `Crossdock.Warehouse` | `src/Modules/Crossdock.Warehouse` | Warehouse module (empty) |
| `Crossdock.Billing` | `src/Modules/Crossdock.Billing` | Billing module (empty) |
| `Crossdock.Partners` | `src/Modules/Crossdock.Partners` | Trading partners module (empty) |
| `Crossdock.Simulation` | `src/Modules/Crossdock.Simulation` | Simulation module (empty) |
| `Crossdock.Tests` | `tests/Crossdock.Tests` | Tests for the app and the global rules (module boundaries, normalization, query paths, no database code, change log) |
| `Crossdock.Pim.Tests` | `tests/Crossdock.Pim.Tests` | PIM unit and integration tests, including the API query-plan test |
| `Crossdock.Pim.Benchmarks` | `benchmarks/Crossdock.Pim.Benchmarks` | BenchmarkDotNet: the PIM queries against 1,000,000 items. Run by hand, not in CI. |
| `Crossdock.PostMerge` | `tools/Crossdock.PostMerge` | Delivery tooling, not part of the app. See below. |
| `Crossdock.PostMerge.Tests` | `tests/Crossdock.PostMerge.Tests` | xUnit tests for the tooling |

## How a module plugs in

A module exposes two extension methods and nothing else. For PIM, `Program.cs` calls:

- `builder.Services.AddPimModule(builder.Configuration)`: registers the PIM `DbContext`, the change-log interceptor, `IItemCatalog` and a hosted service that applies the migrations at startup.
- `app.MapPimEndpoints()`: maps the HTTP API under `/api/pim/v1`.

Other modules use PIM through `IItemCatalog` in `Crossdock.Contracts`, never through its database. Expected failures come back as `Result<T, TError>` with a typed error, not as exceptions.

## Data

Each module owns its own SQLite tables, prefixed with its name (`pim_`), its own `DbContext` and its own migrations history table (`pim___EFMigrationsHistory`). The connection string is `ConnectionStrings:Crossdock`; a relative file path is resolved against the app's content root. On startup a hosted service applies pending migrations before the server accepts requests.

Every table is described, with its keys and functional dependencies, on the [Data Model](Data-Model) page.

### Change tracking

`ChangeLogInterceptor` (an EF Core `SaveChanges` interceptor in `Crossdock.Infrastructure`) turns every insert, update and delete into rows in the module's change-log tables. It adds them to the same `SaveChanges`, so they commit or roll back with the data. Each change set records the actor and a correlation ID from the scoped `IActorContext`. Saving without an actor is a programming error and throws. Every module `DbContext` derives from `ChangeLoggedDbContext`, which maps the change-log tables and refuses to save if the interceptor is missing.

Seed data inserted by a migration is not in the change log: the committed migration is its record. Change tracking covers every change the running app makes, from startup on.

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

## Rules

1. **Modules reference `Contracts` and `Infrastructure` only.** A module never references another module. `ModuleBoundaryTests` reads every module's `.csproj` and fails on any other `ProjectReference`. It also checks that `Crossdock.Infrastructure` references no project.
2. **Every feature ships with a test.**
3. **Model calls live in one module.** The model never changes data directly. It creates a proposal. The proposal goes through the same validation as a human command, and a human approves it. That module is named when the agent work starts; until then, no code calls a model.
4. **Event handlers are idempotent.**
5. **Every relational table is normalized** (BCNF at least; optional facts in subtype tables; every foreign key, business key and query path indexed). Checked by `NormalizationTests` and `DeclaredQueryPathPlanTests` for every module's `DbContext`, by each module's API query-plan test, and documented on the [Data Model](Data-Model) page.
6. **No database code**: no stored procedures, triggers, views or user-defined functions. `NoDatabaseCodeTests` scans every module's migration and create scripts, its EF model and the source code.
7. **Change tracking is always on**, through the EF Core interceptor described above, from startup on; migration seed data is recorded by the committed migration itself. `ChangeLogRuleTests` checks that every module `DbContext` maps the change log.

## Built so far

- Solution layout and module boundaries (JAM-6)
- PR gate on `main` (JAM-45)
- Post-merge automation and Linear status flow (JAM-46)
- CI on every push and PR, required on `main`; warnings are errors (JAM-7)
- Rules file for coding agents (`CLAUDE.md`), tested on a fresh agent (JAM-8)
- User secrets for the Claude API key and a CI secret scan (JAM-10)
- PIM foundation: EF Core on SQLite, 20 seeded items with units of measure, pack levels and GTINs, unit conversion, the `/api/pim/v1` API, the change log and the normalization, query-plan and no-database-code checks (JAM-11)

## Planned (not built yet)

- Outbox event bus connecting the modules (JAM-20)
- MCP server exposing read tools and proposal-creating action tools (milestone 2)
- Agent loop, exception desk and scorecard (milestone 3)
- TypeScript canvas front end for the live warehouse view (JAM-21)
- Hosting on Azure Container Apps (JAM-40)
