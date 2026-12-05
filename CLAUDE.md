# CLAUDE.md

Guidance for coding agents working in this repo.

## Project

Crossdock is a simulated distributor that runs order to cash. Orders come in from trading partners, the warehouse picks and ships them, invoices go out and payments come back. AI agents investigate exceptions and propose fixes. A human approves each fix. A scorecard shows how often the agent is right.

It is a public portfolio project. Use no client code, data or names.

## Stack

- C# and .NET 10, one deployable app (`Crossdock.App`, ASP.NET Core) with separate modules
- EF Core on SQLite
- TypeScript canvas front end
- Official MCP C# SDK and the Claude API
- Hosting: Azure Container Apps

## Layout

Solution: `Crossdock.slnx`. SDK pinned in `global.json`.

- `src/Crossdock.App`: the host. It wires the modules together.
- `src/Modules/Crossdock.{Orders,Warehouse,Billing,Partners,Simulation}`: one class library per module
- `src/Crossdock.Contracts`: shared commands, events and DTOs
- `tests/Crossdock.Tests`: one xUnit project. `ModuleBoundaryTests` fails the build if a module references anything but `Contracts`.

## Rules

1. **Modules reference `Contracts` only.** A module never references another module. Modules talk through contracts and the outbox event bus.
2. **Every feature ships with a test.**
3. **Model calls live in one module.** The model never changes data directly. It creates a proposal. The proposal goes through the same validation as a human command, and a human approves it.
4. **Event handlers are idempotent.** Handling the same event twice has no extra effect.

## Definition of done

- `dotnet build` passes.
- `dotnet test` passes.
- The Linear issue's "Done when" is met.

## Work tracking

Work is tracked in Linear, in the Crossdock project (team key `JAM`). Issue titles start with a step number. Work them in order.

- Move the issue to In Progress when work starts.
- Tick each step in the issue description as it is done.
- When "Done when" is verified, leave a short comment saying what was done and how it was checked, then move the issue to Done.
- Branch names use the issue's git branch name, for example `jamesgodowns21/jam-6-...`. Commit messages reference the issue key.

## Commands

```
dotnet build
dotnet test
```
