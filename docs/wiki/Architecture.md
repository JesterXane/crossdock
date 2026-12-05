# Architecture

_Last updated: 2026-12-05, after JAM-48._

## Shape: a modular monolith

Crossdock is one deployable app made of separate modules. Each business area is its own class library. The modules are combined in one ASP.NET Core host.

```
Crossdock.App  (ASP.NET Core host)
 ├── Crossdock.Orders      ─┐
 ├── Crossdock.Warehouse    │
 ├── Crossdock.Billing      ├──► Crossdock.Contracts
 ├── Crossdock.Partners     │
 └── Crossdock.Simulation  ─┘
```

| Project | Path | Role |
| -- | -- | -- |
| `Crossdock.App` | `src/Crossdock.App` | Host. Wires the modules together. |
| `Crossdock.Contracts` | `src/Crossdock.Contracts` | Shared commands, events and DTOs |
| `Crossdock.Orders` | `src/Modules/Crossdock.Orders` | Orders module |
| `Crossdock.Warehouse` | `src/Modules/Crossdock.Warehouse` | Warehouse module |
| `Crossdock.Billing` | `src/Modules/Crossdock.Billing` | Billing module |
| `Crossdock.Partners` | `src/Modules/Crossdock.Partners` | Trading partners module |
| `Crossdock.Simulation` | `src/Modules/Crossdock.Simulation` | Simulation module |
| `Crossdock.Tests` | `tests/Crossdock.Tests` | xUnit tests for the app |
| `Crossdock.PostMerge` | `tools/Crossdock.PostMerge` | Delivery tooling, not part of the app. See below. |
| `Crossdock.PostMerge.Tests` | `tests/Crossdock.PostMerge.Tests` | xUnit tests for the tooling |

All module projects are empty so far. They hold structure only.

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

1. **Modules reference `Contracts` only.** A module never references another module. `ModuleBoundaryTests` enforces this: it reads every module's `.csproj` and fails if it finds a `ProjectReference` to anything but `Crossdock.Contracts`.
2. **Every feature ships with a test.**
3. **Model calls live in one module.** The model never changes data directly. It creates a proposal. The proposal goes through the same validation as a human command, and a human approves it. That module is named when the agent work starts; until then, no code calls a model.
4. **Event handlers are idempotent.**

## Built so far

- Solution layout and module boundaries (JAM-6)
- PR gate on `main` (JAM-45)
- Post-merge automation and Linear status flow (JAM-46)
- CI on every push and PR, required on `main`; warnings are errors (JAM-7)
- Rules file for coding agents (`CLAUDE.md`), tested on a fresh agent (JAM-8)

## Planned (not built yet)

- Outbox event bus connecting the modules (JAM-20)
- EF Core on SQLite for persistence
- MCP server exposing read tools and proposal-creating action tools (milestone 2)
- Agent loop, exception desk and scorecard (milestone 3)
- TypeScript canvas front end for the live warehouse view (JAM-21)
- Hosting on Azure Container Apps (JAM-40)
